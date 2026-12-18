#!/usr/bin/env bash
# Run swoop-bench on a virtual X11 display (Xvfb + Openbox), so the benchmarks can
# move the mouse and open apps without touching your own session.
#
#   bench/run.sh micro -o bench/results/micro.json
#   bench/run.sh see-click --mock -o bench/results/see-click-mock.json
#   bench/run.sh tasks --self-test
#
# Needs: Xvfb, openbox, xdotool, wmctrl, xclip, python3 with tkinter. Set
# SCREEN=2560x1440 for another size, or NO_XVFB=1 to use the current $DISPLAY.
# The accessibility benches (`micro --a11y`, `ground`) also need dbus,
# at-spi2-core and python3-gi with GTK 3; without a session bus this script
# starts one.
set -euo pipefail

if [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ] && command -v dbus-run-session >/dev/null; then
  exec dbus-run-session -- "$0" "$@"
fi

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SCREEN="${SCREEN:-1920x1080}"
DISPLAY_NUM="${DISPLAY_NUM:-:97}"
PIDS=()
cleanup() { for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done; }
trap cleanup EXIT

(cd "$ROOT" && cargo build -q --release -p swoop-bench)

if [ -z "${NO_XVFB:-}" ]; then
  Xvfb "$DISPLAY_NUM" -screen 0 "${SCREEN}x24" -nolisten tcp >/dev/null 2>&1 &
  PIDS+=($!)
  export DISPLAY="$DISPLAY_NUM"
  for _ in $(seq 50); do xdpyinfo >/dev/null 2>&1 && break; sleep 0.1; done
  if command -v openbox >/dev/null; then
    openbox >/dev/null 2>&1 &
    PIDS+=($!)
    sleep 0.5
  fi
  # A neutral background, like an empty desktop.
  xsetroot -solid '#3a3f4b' 2>/dev/null || true
fi

"$ROOT/target/release/swoop-bench" --root "$ROOT" "$@"
