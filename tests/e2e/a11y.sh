#!/usr/bin/env bash
# End-to-end test of Swoop's element lists (AT-SPI) and grounding model, on a
# virtual X11 display with its own D-Bus session and accessibility bus.
#
# A GTK app exposes named widgets. The simulated model clicks them by element
# number, tries to type a password the person never gave (Swoop must ask), and
# points at a button by description, resolved by a simulated grounding model.
#
#   tests/e2e/a11y.sh   # needs: Xvfb, openbox, dbus, at-spi2-core, python3-gi
#                       # (GTK 3 and Atspi typelibs), python3 with Pillow, cargo
set -euo pipefail

# Everything runs inside a private D-Bus session, so the accessibility bus is ours.
if [ -z "${SWOOP_A11Y_SESSION:-}" ]; then
  SWOOP_A11Y_SESSION=1 exec dbus-run-session -- "$0" "$@"
fi

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
WORK="$(mktemp -d)"
PY="${PYTHON:-python3}"
DISPLAY_NUM="${DISPLAY_NUM:-:96}"
PORT="${PORT:-8767}"
SWOOP="$ROOT/target/debug/swoop"
PIDS=()

cleanup() {
  exec 3>&- 2>/dev/null || true
  for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
  wait 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT

fail() {
  echo "FAIL: $*"
  echo "--- app log"; cat "$WORK/app.log" 2>/dev/null
  echo "--- swoop log"; cat "$WORK/swoop.log" 2>/dev/null
  echo "--- requests"; cat "$WORK/requests.jsonl" 2>/dev/null
  exit 1
}

(cd "$ROOT" && cargo build -q -p swoop-cli)

Xvfb "$DISPLAY_NUM" -screen 0 1920x1080x24 -nolisten tcp >/dev/null 2>&1 &
PIDS+=($!)
export DISPLAY="$DISPLAY_NUM"
for _ in $(seq 50); do xdpyinfo >/dev/null 2>&1 && break; sleep 0.1; done
openbox >/dev/null 2>&1 &
PIDS+=($!)

"$PY" "$ROOT/tests/e2e/mock_model.py" --port "$PORT" --scenario elements --log "$WORK/requests.jsonl" &
PIDS+=($!)
for _ in $(seq 50); do (echo > /dev/tcp/127.0.0.1/$PORT) 2>/dev/null && break; sleep 0.1; done

mkfifo "$WORK/app.in"
exec 3<>"$WORK/app.in"
"$PY" "$ROOT/bench/apps/a11y_app.py" <&3 >"$WORK/app.log" 2>"$WORK/app.err" &
PIDS+=($!)
for _ in $(seq 100); do grep -q ready "$WORK/app.log" 2>/dev/null && break; sleep 0.1; done
grep -q ready "$WORK/app.log" || fail "the GTK app did not start"

swoop() {
  SWOOP_PROVIDER=custom SWOOP_BASE_URL="http://127.0.0.1:$PORT/v1" SWOOP_MODEL=mock \
    XDG_CONFIG_HOME="$WORK/config" XDG_DATA_HOME="$WORK/data" NO_COLOR=1 "$SWOOP" --speed 3000 "$@"
}

app_says() { # wait for a line in the app's log
  for _ in $(seq 50); do grep -q "$1" "$WORK/app.log" && return 0; sleep 0.1; done
  return 1
}

# ---------------------------------------------------------------------------
echo "== 1. the model clicks a button by its element number"
swoop --timings 'press "Save"' </dev/null >"$WORK/swoop.log" 2>&1 || fail "swoop exited with an error"
app_says "clicked Save" || fail "Save was not clicked"
python3 - "$WORK/requests.jsonl" <<'EOF' || fail "request checks"
import json, sys
reqs = [json.loads(l) for l in open(sys.argv[1])]
first = reqs[0]
assert first["calls"][0][0] == "click" and "element" in first["calls"][0][1], first["calls"]
print("   clicked element", first["calls"][0][1]["element"], "of the list sent with the screenshot")
EOF
grep -q "a11y" "$WORK/swoop.log" || fail "the trace does not show reading the elements"
grep "stages (ms):" "$WORK/swoop.log" | sed 's/^/   /'
echo "PASS 1"

# ---------------------------------------------------------------------------
echo "== 2. typing a password the person never gave needs their OK"
: > "$WORK/requests.jsonl"
mkfifo "$WORK/swoop.in"
SWOOP_CONFIRM=ask swoop 'log in as "Ana"' <"$WORK/swoop.in" >"$WORK/swoop.log" 2>&1 &
SW=$!
exec 4>"$WORK/swoop.in"
for _ in $(seq 100); do grep -q "types into a password field" "$WORK/swoop.log" && break; sleep 0.1; done
grep -q "types into a password field" "$WORK/swoop.log" || fail "no confirmation before typing into the password field"
echo n >&4
wait "$SW" || true
exec 4>&-
echo "text? Name" >&3
echo "text? Password" >&3
app_says 'text Name "Ana"' || fail "the name was not typed"
app_says 'text Password 0' || fail "the password was typed although the person declined"
echo "   asked before typing into the password field; declined, so nothing was typed there"
echo "PASS 2"

# ---------------------------------------------------------------------------
echo "== 3. a grounding model turns \"the Send button\" into a click"
: > "$WORK/requests.jsonl"
SWOOP_GROUNDER=custom SWOOP_GROUNDER_URL="http://127.0.0.1:$PORT/v1" SWOOP_GROUNDER_MODEL=mock-grounder \
  swoop --timings 'find "Send"' </dev/null >"$WORK/swoop.log" 2>&1 || fail "swoop exited with an error"
app_says "clicked Send" || fail "Send was not clicked"
grep -q '"grounder"' "$WORK/requests.jsonl" || fail "the grounding model was not asked"
grep -q "ground" "$WORK/swoop.log" || fail "the trace does not show the grounding model"
echo "   $(grep -o '"grounder": "[^"]*"' "$WORK/requests.jsonl")"
grep "stages (ms):" "$WORK/swoop.log" | sed 's/^/   /'
echo "PASS 3"

echo "ALL A11Y TESTS PASSED"
