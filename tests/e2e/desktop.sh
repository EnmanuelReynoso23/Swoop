#!/usr/bin/env bash
# End-to-end test of the desktop app on a virtual X11 display (Linux).
#
# Types into Swoop's command bar like a person would, then checks that the agent
# really clicked and typed in another app, that the same shortcut stops a running
# task, and that the overlay clears itself afterwards.
#
#   tests/e2e/desktop.sh                # small status window (no compositor)
#   OVERLAY=full tests/e2e/desktop.sh   # see-through overlay over the whole screen
#
# Needs: Xvfb, xdotool, ImageMagick, python3 with tkinter + Pillow, node, cargo, and
# xcompmgr for OVERLAY=full.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
WORK="$(mktemp -d)"
PY="${PYTHON:-python3}"
DISPLAY_NUM="${DISPLAY_NUM:-:96}"
PORT="${PORT:-8795}"
SHOTS="${SHOTS:-$WORK/shots}"
APP_BIN="$ROOT/target/debug/swoop-desktop"
PIDS=()
mkdir -p "$SHOTS"

cleanup() {
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
  [ -n "${KEEP:-}" ] || rm -rf "$WORK"
}
trap cleanup EXIT
fail() {
  echo "FAIL: $*"
  echo "--- target app"; cat "$WORK/app.log" 2>/dev/null || true
  echo "--- swoop desktop ($(wc -l <"$WORK/desktop.log" 2>/dev/null || echo 0) lines)"
  grep -v 'libEGL' "$WORK/desktop.log" | tail -40 || true
  echo "--- processes"; ps -eo pid,stat,etime,cmd | grep -i 'swoop-desktop\|Xvfb\|mock_model' | grep -v grep || true
  exit 1
}

(cd "$ROOT/apps/desktop" && { [ -d node_modules ] || npm ci --no-audit --no-fund; } && npm run --silent build >/dev/null)
(cd "$ROOT" && cargo build -q -p swoop-desktop --features custom-protocol)

Xvfb "$DISPLAY_NUM" -screen 0 1920x1080x24 -nolisten tcp >/dev/null 2>&1 &
PIDS+=($!)
export DISPLAY="$DISPLAY_NUM"
for _ in $(seq 50); do xdpyinfo >/dev/null 2>&1 && break; sleep 0.1; done
if [ "${OVERLAY:-}" = full ]; then
  xcompmgr >/dev/null 2>&1 &
  PIDS+=($!)
  sleep 0.5
fi

"$PY" "$ROOT/tests/e2e/mock_model.py" --port "$PORT" --scenario auto --log "$WORK/requests.jsonl" &
PIDS+=($!)

start_app() {
  : > "$WORK/app.log"
  [ -n "${APP:-}" ] && kill "$APP" 2>/dev/null || true
  "$PY" "$ROOT/tests/e2e/target_app.py" "$WORK/app.log" "$RANDOM" &
  APP=$!
  PIDS+=($APP)
  for _ in $(seq 50); do grep -q ready "$WORK/app.log" 2>/dev/null && break; sleep 0.1; done
  sleep 0.5
}

visible() { xdotool search --onlyvisible --name "$1" 2>/dev/null | head -1; }

ask() {
  [ -n "$(visible '^Swoop$')" ] || { xdotool key ctrl+shift+space; sleep 0.6; }
  local hud; hud="$(visible '^Swoop$')"
  [ -n "$hud" ] || fail "the command bar did not open"
  xdotool windowfocus --sync "$hud"; sleep 0.2
  xdotool type --delay 5 "$1"
  xdotool key Return
}

wait_for() { # file pattern seconds
  for _ in $(seq $(( $3 * 10 ))); do grep -q "$2" "$1" 2>/dev/null && return 0; sleep 0.1; done
  return 1
}

start_app
SWOOP_PROVIDER=custom SWOOP_BASE_URL="http://127.0.0.1:$PORT/v1" SWOOP_MODEL=mock \
  XDG_CONFIG_HOME="$WORK/config" SWOOP_LOG=info "$APP_BIN" >"$WORK/desktop.log" 2>&1 &
PIDS+=($!)
wait_for "$WORK/desktop.log" "Swoop ready" 45 || fail "the app did not start"
sleep 1.5
[ -n "$(visible '^Swoop$')" ] || fail "the command bar should open at start"
import -window root "$SHOTS/1-command-bar.png"

# ---------------------------------------------------------------------------
echo "== 1. a task typed into the command bar runs in another app"
ask "press the red button then type hola mundo in the yellow field"
sleep 0.4
import -window root "$SHOTS/2-working.png"
wait_for "$WORK/app.log" "typed:hola mundo" 15 || fail "the agent did not click and type"
grep -q clicked "$WORK/app.log" || fail "the button was not clicked"
[ -z "$(visible '^Swoop$')" ] || fail "the command bar should hide while Swoop works"
sleep 4
[ -z "$(visible 'Swoop overlay')" ] || fail "the overlay should clear itself after the task"
echo "PASS 1"

# ---------------------------------------------------------------------------
echo "== 2. a second task in the same session, opened with the shortcut"
start_app
ask "press the red button then type hola mundo in the yellow field"
wait_for "$WORK/app.log" "typed:hola mundo" 15 || fail "the second task did not run"
echo "PASS 2"

# ---------------------------------------------------------------------------
echo "== 3. the same shortcut stops a running task"
sleep 3
ask "wait for the download to finish"
sleep 1.5
[ -n "$(visible 'Swoop overlay')" ] || fail "the overlay should show while Swoop works"
import -window root "$SHOTS/3-waiting.png"
T0=$(date +%s.%N)
xdotool key ctrl+shift+space
wait_for "$WORK/desktop.log" "task finished: Cancelled" 5 || fail "the task did not stop"
printf "   stopped %.2fs after the shortcut\n" "$(echo "$(date +%s.%N) - $T0" | bc)"
sleep 0.3
import -window root "$SHOTS/4-stopped.png"
[ -z "$(visible '^Swoop$')" ] || fail "while busy, the shortcut must stop Swoop, not open the bar"
sleep 3.2
[ -z "$(visible 'Swoop overlay')" ] || fail "the overlay should clear after stopping"
python3 - "$WORK/requests.jsonl" <<'PY' || fail "a stopped task must not continue"
import json, sys
reqs = [json.loads(l) for l in open(sys.argv[1])]
last = reqs[-1]["calls"]
assert last and last[0][0] == "wait", last
print("   model requests:", len(reqs))
PY
echo "PASS 3"

# ---------------------------------------------------------------------------
if [ "${OVERLAY:-}" = full ]; then
  echo "== 4. clicks go through the overlay, except on its Stop button"
  sleep 3
  ask "wait for the upload"
  sleep 1.5
  import -window root "$WORK/stop.png"
  STOP=$("$PY" - "$WORK/stop.png" <<'PY'
import sys
from PIL import Image
img = Image.open(sys.argv[1]).convert("RGB")
w, _ = img.size
px = img.load()
pts = [(x, y) for y in range(0, 260, 2) for x in range(0, w, 2)
       if px[x, y][0] > 200 and px[x, y][1] < 90 and px[x, y][2] < 90]
assert len(pts) > 30, "no Stop button on screen"
print(round(sum(p[0] for p in pts) / len(pts)), round(sum(p[1] for p in pts) / len(pts)))
PY
) || fail "could not find the Stop button"
  echo "   Stop button at $STOP"
  xdotool mousemove $STOP; sleep 0.4; xdotool click 1
  for _ in $(seq 50); do [ "$(grep -c 'task finished: Cancelled' "$WORK/desktop.log")" -ge 2 ] && break; sleep 0.1; done
  [ "$(grep -c 'task finished: Cancelled' "$WORK/desktop.log")" -ge 2 ] || fail "clicking Stop on the overlay did not stop the task"
  echo "PASS 4"
fi

echo "screenshots: $SHOTS"
echo "ALL DESKTOP E2E TESTS PASSED"
