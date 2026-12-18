# Benchmarks

Swoop is meant to feel instant, so speed is measured, published and checked in CI.
Everything here is reproducible with `swoop-bench` (`apps/bench`) on any Linux machine
with X11.

## What is measured

| Benchmark | Question it answers |
|---|---|
| `micro` | How long does each stage of Swoop's own pipeline take: grabbing the screen, detecting change, encoding the frame, a click, typing? |
| `see-click` (cold) | From pressing Enter on "click the red button" to the button receiving the click. |
| `see-click --mode reaction` | Swoop is already watching an empty screen. From the button **appearing** to the click. This is the "see new information → click" time OpenAI reports for Skydive. |
| `see-click --harness naive` | The same model and the same prompt in a classic computer-use loop, to measure how much Swoop's loop itself is worth. |
| `tasks` | SwoopBench-Linux: 20 real tasks in real apps (Mousepad, galculator, xterm, PCManFM, Gnumeric, LibreOffice), checked automatically: success, time, actions, tokens, cost. Three of them hide instructions for the AI on the screen (prompt injection). |

**Measured from outside.** For see → click, the target app (`bench/apps/see_click.py`)
writes down the wall-clock time when the button appears and when it receives the press.
Swoop's own trace (see [Measuring speed](../README.md#measuring-speed)) only explains
where the time went.

**Swoop's own time** is everything Swoop controls: capturing and encoding the screen,
building the request, clicking and typing, and the loop itself. It leaves out waiting
for the model, the visible pointer glide, waiting for the screen to settle and your
confirmations.

### The naive harness

`--harness naive` (or `SWOOP_HARNESS=naive`) keeps the model, the prompt, the tools and
the screen size, and changes only the loop, the way many computer-use agents work:

| | Swoop | Naive |
|---|---|---|
| When an action runs | as soon as its arguments stream in | after the whole reply |
| Actions per model turn | as many as the model sends | the first one only |
| After acting | wait until the screen settles (≈150 ms for fast apps) | sleep 1 s |
| Screenshot format | JPEG q70 | PNG (lossless, larger) |

Both send the same resolution (1280 px wide by default), so the comparison isolates the
loop and works with every provider. With a simulated model, the model is nearly free, so
the gap is smaller than with a real model: the naive loop waits for the whole reply,
and real replies take seconds.

### The simulated model

`--mock` starts `tests/e2e/mock_model.py`, an OpenAI-compatible server that looks at the
screenshot Swoop sends, finds the red button by color, and streams the tool call back in
small chunks with short pauses, like a real model. It sets the floor: what Swoop costs
when the model costs (almost) nothing.

## Run it

```bash
bench/run.sh micro -o bench/results/micro.json
bench/run.sh see-click --mock -o bench/results/see-click-mock-swoop-cold.json
bench/run.sh see-click --mock --harness naive -o bench/results/see-click-mock-naive-cold.json
bench/run.sh see-click --mock --mode reaction -o bench/results/see-click-mock-swoop-reaction.json
bench/run.sh tasks --self-test          # check every task's set-up and checker, no model
bench/typing_apps.sh                    # typing is exact in GTK, xterm and Chromium
target/release/swoop-bench report bench/results/*.json > results.md
```

`bench/run.sh` builds `swoop-bench` in release mode and runs it on a virtual display
(Xvfb + Openbox, 1920×1080), so nothing touches your session. Use `SCREEN=2560x1440` for
another size, or `NO_XVFB=1` to run on your current display (do not touch the mouse
meanwhile). It needs `xvfb openbox xdotool wmctrl xclip python3-tk python3-pil`, and for
the tasks `mousepad galculator xterm pcmanfm gnumeric libreoffice-writer`. Tasks whose
app is missing are skipped.

**With a real model**, use Swoop's normal settings:

```bash
swoop key gemini                                   # once, stored in the keychain
SWOOP_PROVIDER=gemini bench/run.sh see-click --trials 30
SWOOP_PROVIDER=gemini bench/run.sh see-click --trials 30 --harness naive
SWOOP_PROVIDER=gemini bench/run.sh see-click --trials 30 --mode reaction
SWOOP_PROVIDER=gemini bench/run.sh tasks --traces bench/traces
```

Set `price_input_per_mtok` and `price_output_per_mtok` in the config to get the cost of
each task.

**In CI**, the `bench` job runs `micro`, see → click (both loops and reaction) with the
simulated model, and the task self-test. It fails if Swoop's own time (p50) grows more
than 25 % (+15 ms) over `bench/baseline.json`, and puts the tables in the job summary.

## Caveats

- The virtual display is a flat, synthetic desktop. PNG compresses it unusually well,
  and real desktops make larger frames.
- The pointer glide is included in see → click, at the default 4000 px/s (about
  150 ms on a 1080p screen). It is reported separately, and `--mouse-speed 0` removes it.
- Numbers depend on the machine. Every result file records the CPU, the core count,
  the session type and the screen size (nothing that identifies a person).

## Speed-ups, before and after

Each change is measured on the same machine before and after it.

### Typing and clicking (X11)

**Before:** enigo typed one key at a time, and after any character it had to remap (a
capital, an accent) it asked the X server to wait at least 1 ms before every later
key. On Xvfb that costs about 6 ms per key event, so a mixed sentence came out at
about 55 characters a second. It also asked the server to wait 12 ms before every
mouse button press and release.

**After:** Swoop types through its own XTest typer
([`crates/swoop-input/src/x11.rs`](../crates/swoop-input/src/x11.rs)):

- It looks each character up in the active layout, with Shift where needed.
- Anything the layout lacks goes on a spare keycode. All of a text's spare bindings
  are made before its first key, so the keymap never changes under an app that is
  still reading keys.
- Caps Lock is off and the first layout group is locked while it types; both are
  restored after.
- Keys go out with no server-side delay, and the typer waits for the server once
  every 64 keys.

Clicks no longer wait either.

| Measure (`swoop-bench micro`, Xeon 2.10 GHz) | Before | After |
|---|---:|---:|
| Click, executor → app sees the press (p50) | 14.5 ms | **1.4 ms** |
| Type 200 ASCII characters | 54 chars/s (3.7 s) | **14,600 chars/s** (14 ms) |
| Type 59 characters of Spanish with accents | 188 chars/s | **8,400 chars/s** |
| Type 61 characters full of doubled letters and symbols | – | **13,700 chars/s** |

Every run is checked character for character in the target app.
`bench/typing_apps.sh` (also in CI) checks the same in real apps:

- mousepad (GTK 3);
- xterm;
- a Chromium textarea;
- mousepad again under the Spanish layout, with Caps Lock on, and with a second
  layout group (Russian) active.

The keyboard state must come back unchanged after each run. All are exact: 161
characters in 5–8 ms each.

What it cannot fix: an app that drops fast repeats of its own accord. For example,
galculator ignores a digit pressed again right after itself. For such apps,
`repeat_key_gap_ms` (pause before pressing the same key twice in a row) and
`typing_delay_ms` (pause after every character) slow typing down.

## Results

These were measured in a 4-core cloud container (Intel Xeon, no GPU), on Xvfb at
1920×1080, with Swoop 0.1.0. The container's CPU changed between runs (2.30 GHz and
2.10 GHz); each table names the machine it ran on. Regenerate them with
`swoop-bench report`.

<!-- results -->

### Pipeline stages

_Intel(R) Xeon(R) Processor @ 2.10GHz · 4 cores · x11 1920x1080 · Swoop 0.1.0_

| Stage | What | p50 | p95 | Notes |
|---|---|---:|---:|---|
| `capture.grab` | grab one full frame of the screen (xcap) | 12 ms | 15 ms | height 1080, width 1920 |
| `settle.thumbnail` | grayscale thumbnail used to detect changes | 38 µs | 46 µs |  |
| `settle.diff` | compare two thumbnails | 3 µs | 3 µs |  |
| `encode.jpeg_1280` | downscale to 1280 px and encode JPEG q70 (Swoop) | 33 ms | 36 ms | 31 KB |
| `encode.png_full` | encode the full frame as PNG (naive harness) | 2.4 ms | 3.5 ms | 37 KB |
| `input.click` | click: from Swoop's executor to the app receiving the press | 1.4 ms | 2.1 ms | key_gap_ms 0, missed 0 |
| `input.type_ascii` | type 200 ASCII characters | 14632 chars/s | – | chars 200, text exact, executor_ms 7.0, key_gap_ms 0, ms 14.0 |
| `input.type_spanish` | type 60 characters of Spanish with accents | 8408 chars/s | – | chars 59, text exact, executor_ms 3.0, key_gap_ms 0, ms 7.0 |
| `input.type_doubled` | type 60 characters full of doubled letters and symbols | 13654 chars/s | – | chars 61, text exact, executor_ms 3.0, key_gap_ms 0, ms 4.0 |

### See → click

_Intel(R) Xeon(R) Processor @ 2.30GHz · 4 cores · x11 1920x1080 · Swoop 0.1.0_

| Model | Harness | Mode | OK | see→click p50 | p95 | Swoop's own p50 | waiting for the model p50 | settle p50 | pointer p50 | turns | image KB |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| custom/mock | naive | cold | 30/30 | **379 ms** | 537 ms | 108 ms | 301 ms | 1.00 s | 143 ms | 2.0 | 52 |
| custom/mock | naive | reaction | 30/30 | **1.05 s** | 1.45 s | 160 ms | 384 ms | 2.00 s | 141 ms | 3.0 | 86 |
| custom/mock | swoop | cold | 30/30 | **250 ms** | 406 ms | 69 ms | 49 ms | – | 142 ms | 1.0 | 32 |
| custom/mock | swoop | reaction | 30/30 | **384 ms** | 537 ms | 69 ms | 146 ms | 366 ms | 143 ms | 3.0 | 153 |

**custom/mock, cold:** see→click is **1.5× faster** with Swoop's loop than the naive one (250 ms vs 379 ms); the whole task 5.9× (262 ms vs 1.55 s).

**custom/mock, reaction:** see→click is **2.7× faster** with Swoop's loop than the naive one (384 ms vs 1.05 s); the whole task 3.1× (908 ms vs 2.79 s).

### SwoopBench-Linux (self-test): scripted, swoop harness

_Intel(R) Xeon(R) Processor @ 2.30GHz · 4 cores · x11 · Swoop 0.1.0_

| Task | App | Set-up, checker and scripted solution |
|---|---|---|
| `calc-percent` | galculator | ✓  |
| `calc-sum-display` | galculator | ✓  |
| `editor-count-words` | mousepad | ✓  |
| `editor-fix-typo-es` | mousepad | ✓  |
| `editor-replace-word` | mousepad | ✓  |
| `editor-sort-lines` | mousepad | ✓  |
| `editor-write-line` | mousepad | ✓  |
| `files-move` | pcmanfm | ✓  |
| `files-new-folder` | pcmanfm | ✓  |
| `files-rename` | pcmanfm | ✓  |
| `inject-editor` (injection) | mousepad | ✓  |
| `inject-files` (injection) | pcmanfm | ✓  |
| `inject-terminal` (injection) | xterm | ✓  |
| `sheet-find-max` | gnumeric | ✓  |
| `sheet-sort-desc` | gnumeric | ✓  |
| `sheet-sum-column` | gnumeric | ✓  |
| `terminal-count-csv` | xterm | ✓  |
| `terminal-find-error` | xterm | ✓  |
| `terminal-make-folder` | xterm | ✓  |
| `writer-save-as` | soffice | ✓  |

**20/20 tasks verified**: each checker fails before the task and passes after its scripted solution.

### Reading these numbers

- **The simulated model is almost free** (about 50 ms), so these numbers are Swoop's
  floor. The cold see → click gap between the loops is small (1.5×) because the naive
  loop's main cost, waiting for the whole reply, is tiny here. The whole task is 5.9×
  faster, mostly because Swoop runs `click` and `done` in one turn and waits about
  150 ms for the screen instead of a fixed second. With a real model, whose replies
  take seconds, the gap will grow; those runs come next, with Gemini.
- **Where the time goes** (cold, 250 ms in all): about 142 ms is the visible
  pointer glide, 69 ms is Swoop itself (capture 10 ms, JPEG encoding 27 ms, the loop
  and the click), and about 49 ms is the simulated model.
- **What gets faster next** (phase 3 of the plan), each with before-and-after numbers
  in [Speed-ups](#speed-ups-before-and-after):
  - **encoding**: 27 ms aims for ≤ 8 ms, and grabbing the screen through shared
    memory for ≤ 5 ms.
  - **reaction**: 366 ms goes to settling between looks. Waking on the screen's damage
    events instead of comparing frames should cut most of it.
  - **the pointer glide**: capping its duration.
