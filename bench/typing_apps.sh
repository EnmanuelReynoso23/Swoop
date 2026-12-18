#!/usr/bin/env bash
# Check that Swoop types text exactly in real apps: a GTK editor, a terminal and
# a browser, on a virtual X11 display. Each app gets the same text, full of
# capitals, doubled letters, accents and symbols; the result is read back and
# compared byte for byte.
#
#   bench/typing_apps.sh
#
# Needs: Xvfb, openbox, xdotool, xclip, mousepad, xterm; Chromium is optional
# (CHROME=/path/to/chrome, default: Playwright's).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DISPLAY_NUM="${DISPLAY_NUM:-:96}"
WORK="$(mktemp -d)"
PIDS=()
cleanup() {
  # Never wait on the apps: one that ignores SIGTERM would hang the script.
  { for p in "${PIDS[@]}"; do kill "$p" || true; done; } 2>/dev/null
  sleep 0.5
  { for p in "${PIDS[@]}"; do kill -9 "$p" || true; done; } 2>/dev/null
  rm -rf "$WORK" 2>/dev/null || true
}
trap cleanup EXIT

(cd "$ROOT" && cargo build -q --release -p swoop-input --example type_text)
TYPE="$ROOT/target/release/examples/type_text"

Xvfb "$DISPLAY_NUM" -screen 0 1600x1000x24 -nolisten tcp >/dev/null 2>&1 &
PIDS+=($!)
export DISPLAY="$DISPLAY_NUM" LC_ALL=C.UTF-8 NO_AT_BRIDGE=1
for _ in $(seq 50); do xdpyinfo >/dev/null 2>&1 && break; sleep 0.1; done
openbox >/dev/null 2>&1 &
PIDS+=($!)
sleep 0.5

LINE1='Hello, Mississippi bookkeeper! 1100 llamas & 2 coffees (50% off) cost €9.99.'
LINE2='¿Qué tal, Ñandú? Él comió piñas: "quotes" '"'single'"' {braces} [x] <y> |z| ~/a_b\c ^=+;'
TEXT="$LINE1"$'\n'"$LINE2"
fails=0

# Wait for a window by name, focus it, and give it a moment.
focus() {
  local id="" t0=$SECONDS
  for _ in $(seq 300); do
    id=$(xdotool search --onlyvisible --name "$1" 2>/dev/null | head -1) || true
    [ -n "$id" ] && break
    sleep 0.1
  done
  if [ -z "$id" ]; then
    echo "  (no window named '$1' after $((SECONDS - t0)) s; windows:" \
      "$(for w in $(xdotool search --onlyvisible --name . 2>/dev/null); do printf '[%s] ' "$(xdotool getwindowname "$w")"; done))" >&2
    return
  fi
  xdotool windowactivate --sync "$id" 2>/dev/null || true
  for _ in $(seq 50); do
    [ "$(xdotool getactivewindow 2>/dev/null)" == "$id" ] && break
    sleep 0.1
  done
  sleep 1
}

active_window() { xdotool getactivewindow getwindowname 2>/dev/null || echo none; }

check() {
  local app="$1" got="$2" ms="$3"
  if [ "$got" == "$TEXT" ]; then
    printf '%-16s exact   (%s ms for %s chars)\n' "$app" "$ms" "${#TEXT}"
  else
    printf '%-16s WRONG\n  want: %q\n  got:  %q\n' "$app" "$TEXT" "$got"
    echo "  active window: $(active_window)"
    fails=$((fails + 1))
  fi
}

# Read the focused text back through the clipboard. xclip stays in the background
# to own the clipboard until the app copies: keep it off our stdout, or `$(...)`
# would wait for it forever when the app does not copy.
copy_all() {
  printf '' | xclip -selection clipboard >/dev/null 2>&1
  xdotool key --clearmodifiers ctrl+a ctrl+c
  sleep 0.5
  timeout 5 xclip -selection clipboard -o 2>/dev/null || true
}

# Type into mousepad on a new file and read the text back: sets ms, got and
# after (the keyboard state after typing). A slow first start on a CI runner can
# leave nothing at all (the keys went to no window): that gets one more try with
# a fresh window. Wrong text is never retried.
mousepad_case() {
  local file="$WORK/$1" pid
  for attempt in 1 2; do
    rm -f "$file"
    # A fresh profile each time, settings in memory: a mousepad that was killed
    # with unsaved text would otherwise offer to restore it on the next start.
    local home="$WORK/profile-$1-$attempt"
    mkdir -p "$home"
    XDG_CONFIG_HOME="$home/config" XDG_DATA_HOME="$home/data" XDG_CACHE_HOME="$home/cache" \
      XDG_STATE_HOME="$home/state" GSETTINGS_BACKEND=memory \
      mousepad --disable-server "$file" >/dev/null 2>&1 &
    pid=$!
    PIDS+=($pid)
    focus "$1"
    ms=$("$TYPE" "$TEXT")
    sleep 0.5
    after="$(python3 "$ROOT/bench/apps/xkb_state.py")"
    got="$(copy_all)"
    { kill "$pid" && wait "$pid"; } 2>/dev/null || true
    [ -n "$got" ] && return
    echo "  ($1: nothing came back, attempt $attempt; active window: $(active_window))" >&2
  done
}

# GTK 3: mousepad.
if command -v mousepad >/dev/null; then
  mousepad_case note.txt
  check mousepad "$got" "$ms"
fi

# The same editor under other keyboard states: a layout with dead keys and
# AltGr, Caps Lock on, and a second layout group active.
if command -v mousepad >/dev/null && command -v setxkbmap >/dev/null; then
  for state in es caps group2; do
    case "$state" in
      es) setxkbmap es; flags="--caps 0"; want="0 0" ;;
      caps) setxkbmap us; flags="--caps 1"; want="0 1" ;;
      group2) setxkbmap -layout us,ru; flags="--caps 0 --group 1"; want="1 0" ;;
    esac
    # shellcheck disable=SC2086
    have="$(python3 "$ROOT/bench/apps/xkb_state.py" $flags)"
    if [ "$have" != "$want" ]; then
      echo "mousepad/$state  could not set up the keyboard (group, caps: $have)"
      fails=$((fails + 1))
      continue
    fi
    mousepad_case "note-$state.txt"
    check "mousepad/$state" "$got" "$ms"
    if [ "$after" != "$want" ]; then
      echo "mousepad/$state  keyboard state not restored (group, caps: $after, was $want)"
      fails=$((fails + 1))
    fi
  done
  setxkbmap -layout us
  python3 "$ROOT/bench/apps/xkb_state.py" --caps 0 --group 0 >/dev/null
fi

# A terminal (Xlib): xterm running cat.
if command -v xterm >/dev/null; then
  xterm -u8 -T 'typing check' -e sh -c "cat > '$WORK/term.txt'" &
  PIDS+=($!)
  focus 'typing check'
  ms=$("$TYPE" "$TEXT"$'\n')
  sleep 0.5
  xdotool key ctrl+d
  sleep 0.5
  check xterm "$(cat "$WORK/term.txt")" "$ms"
fi

# A browser textarea (Chromium on X11).
CHROME="${CHROME:-$(ls /opt/pw-browsers/chromium-*/chrome-linux*/chrome 2>/dev/null | head -1)}"
if [ -n "$CHROME" ] && [ -x "$CHROME" ]; then
  "$CHROME" --no-sandbox --ozone-platform=x11 --user-data-dir="$WORK/chrome" \
    --no-first-run --no-default-browser-check --password-store=basic \
    --disable-gpu --disable-background-networking --disable-component-update \
    --app='data:text/html,<title>typing check page</title><textarea autofocus style="width:90vw;height:80vh"></textarea>' \
    >/dev/null 2>&1 &
  PIDS+=($!)
  focus 'typing check page'
  ms=$("$TYPE" "$TEXT")
  sleep 0.5
  check chromium "$(copy_all)" "$ms"
fi

[ "$fails" -eq 0 ] && echo "ALL EXACT" || { echo "$fails app(s) got the wrong text"; exit 1; }
