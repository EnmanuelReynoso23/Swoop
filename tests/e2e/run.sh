#!/usr/bin/env bash
# End-to-end test on a virtual X11 display (Linux).
#
# Real screen capture, real mouse and keyboard, real HTTP streaming. Only the model
# is simulated: it looks at the actual screenshot to find its targets by color.
#
#   tests/e2e/run.sh            # needs: Xvfb, python3 with tkinter + Pillow, cargo
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
WORK="$(mktemp -d)"
PY="${PYTHON:-python3}"
DISPLAY_NUM="${DISPLAY_NUM:-:99}"
PORT="${PORT:-8765}"
SWOOP="$ROOT/target/debug/swoop"
PIDS=()

cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
  rm -rf "$WORK"
}
trap cleanup EXIT

fail() { echo "FAIL: $*"; echo "--- app log"; cat "$WORK/app.log" 2>/dev/null; echo "--- swoop log"; cat "$WORK/swoop.log" 2>/dev/null; exit 1; }

(cd "$ROOT" && cargo build -q -p swoop-cli)

Xvfb "$DISPLAY_NUM" -screen 0 1920x1080x24 -nolisten tcp >/dev/null 2>&1 &
PIDS+=($!)
export DISPLAY="$DISPLAY_NUM"
for _ in $(seq 50); do xdpyinfo >/dev/null 2>&1 && break; sleep 0.1; done

start_mock() {
  "$PY" "$ROOT/tests/e2e/mock_model.py" --port "$PORT" --scenario "$1" --log "$WORK/requests.jsonl" &
  MOCK=$!
  PIDS+=($MOCK)
  for _ in $(seq 50); do (echo > /dev/tcp/127.0.0.1/$PORT) 2>/dev/null && break; sleep 0.1; done
}

swoop() {
  SWOOP_PROVIDER=custom SWOOP_BASE_URL="http://127.0.0.1:$PORT/v1" SWOOP_MODEL=mock \
    XDG_CONFIG_HOME="$WORK/config" XDG_DATA_HOME="$WORK/data" NO_COLOR=1 "$SWOOP" --speed 3000 "$@"
}

start_app() {
  : > "$WORK/app.log"
  [ -n "${APP:-}" ] && kill "$APP" 2>/dev/null || true
  "$PY" "$ROOT/tests/e2e/target_app.py" "$WORK/app.log" "$RANDOM" &
  APP=$!
  PIDS+=($APP)
  for _ in $(seq 50); do grep -q ready "$WORK/app.log" 2>/dev/null && break; sleep 0.1; done
  sleep 0.5
}

# ---------------------------------------------------------------------------
echo "== 1. see → click → type: the model finds a randomly placed button in the real screenshot"
start_app
start_mock click_and_type

START=$(date +%s.%N)
swoop --timings --trace "press the red button, then type hola mundo in the yellow field" </dev/null >"$WORK/swoop.log" 2>&1 || fail "swoop exited with an error"
END=$(date +%s.%N)

grep -q "clicked" "$WORK/app.log" || fail "the button was not clicked"
grep -q "typed:hola mundo" "$WORK/app.log" || fail "the text was not typed"
grep -q "button pressed and text entered" "$WORK/swoop.log" || fail "the model did not see the result"
python3 - "$WORK/requests.jsonl" <<'EOF' || fail "request checks"
import json, sys
reqs = [json.loads(l) for l in open(sys.argv[1])]
assert len(reqs) == 2, reqs
assert reqs[0]["image_size"] == [1280, 720], reqs[0]["image_size"]
assert "click" in reqs[0]["tools"] and "annotate" in reqs[0]["tools"]
assert all(r["images"] <= 2 for r in reqs)
print("   requests ok:", [r["image_size"] for r in reqs])
EOF
echo "   app log:"; sed 's/^/     /' "$WORK/app.log"
printf "   task took %.2fs (2 model turns, 4 actions)\n" "$(echo "$END - $START" | bc)"
# Every task reports where its time went, and the trace never holds typed text.
grep -q "⏱  .* · 2 turns · 4 actions · model .* · Swoop .* tokens" "$WORK/swoop.log" || fail "no timing summary"
grep -q "stages (ms):" "$WORK/swoop.log" || fail "no --timings table"
grep "⏱" "$WORK/swoop.log" | sed 's/^/   /'
TRACE="$(ls "$WORK"/data/swoop/traces/*.json 2>/dev/null | head -1)"
[ -n "$TRACE" ] || fail "no trace file saved"
! grep -q "hola mundo" "$TRACE" || fail "the trace contains typed text"
swoop trace "$TRACE" --chrome "$WORK/chrome.json" >/dev/null || fail "swoop trace failed"
python3 - "$TRACE" "$WORK/chrome.json" <<'EOF' || fail "trace checks"
import json, sys
t = json.load(open(sys.argv[1]))
assert t["outcome"] == "completed" and len(t["turns"]) == 2, t["outcome"]
assert t["usage"]["input_tokens"] > 0 and t["usage"]["cache_read_tokens"] == 2000, t["usage"]
stages = {s["stage"] for s in t["spans"]}
assert {"capture", "request", "model", "pointer", "input", "settle"} <= stages, stages
assert t["turns"][0]["images"] == 1 and t["turns"][0]["image_bytes"] > 10000, t["turns"][0]
chrome = json.load(open(sys.argv[2]))
assert len(chrome["traceEvents"]) > 10
print("   trace ok:", {k: round(v) for k, v in sorted(
    {s: sum(x["dur_ms"] for x in t["spans"] if x["stage"] == s) for s in stages}.items())})
EOF
kill "$MOCK"; wait "$MOCK" 2>/dev/null || true
echo "PASS 1"

# ---------------------------------------------------------------------------
echo "== 2. Esc Esc stops a running task immediately"
: > "$WORK/requests.jsonl"
PORT=$((PORT + 1))
start_mock long_wait
swoop "wait" </dev/null >"$WORK/swoop.log" 2>&1 &
SW=$!
sleep 2
T0=$(date +%s.%N)
# Press like a person does (~80 ms per key): the monitor polls the keyboard every 10 ms.
press_esc() { xdotool keydown Escape; sleep 0.08; xdotool keyup Escape; }
press_esc; sleep 0.15; press_esc
if wait "$SW"; then fail "swoop should report the task as stopped"; fi
T1=$(date +%s.%N)
grep -q "stopped" "$WORK/swoop.log" || fail "no stop message"
printf "   stopped %.2fs after Esc Esc\n" "$(echo "$T1 - $T0" | bc)"
kill "$MOCK"; wait "$MOCK" 2>/dev/null || true
echo "PASS 2"

# ---------------------------------------------------------------------------
echo "== 3. moving the mouse takes over; the agent resumes after 2 s of quiet"
start_app
PORT=$((PORT + 1))
start_mock takeover
swoop "click the red button" </dev/null >"$WORK/swoop.log" 2>&1 &
SW=$!
sleep 0.8
xdotool mousemove 300 300; sleep 0.05; xdotool mousemove 600 500; sleep 0.05; xdotool mousemove 900 700
MOVED=$(date +%s.%N)
wait "$SW" || fail "swoop exited with an error"
grep -q "clicked" "$WORK/app.log" || fail "the button was not clicked after resuming"
CLICKED=$(awk '/clicked/ {print $1}' "$WORK/app.log")
GAP=$(echo "$CLICKED - $MOVED" | bc)
[ "$(echo "$GAP >= 1.9" | bc)" = 1 ] || fail "the agent acted ${GAP}s after the person moved the mouse (expected >= 2s)"
grep -qi "paused\|took over\|control" "$WORK/swoop.log" || fail "no takeover message"
printf "   agent waited %.2fs after the last mouse movement, then clicked\n" "$GAP"
echo "PASS 3"

echo "ALL E2E TESTS PASSED"
