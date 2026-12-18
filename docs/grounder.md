# Pointing precisely: element lists and a grounding model

A model that sees only pixels has to guess coordinates, and a small button is easy
to miss. Swoop gives it two more ways to point.

## Element lists (on by default, Linux)

With every screenshot Swoop sends the interactive elements of the active window,
read from the accessibility tree (AT-SPI), in the model's own coordinates:

```
Elements on screen (click one with `element`: its number; it is exact):
[1] button "Open" at (207,156) 93x32
[2] button "Save" at (319,156) 99x32
[5] text "Name" at (377,201) 213x27
[6] password text "Password" at (377,244) 213x27 focused password
```

The model then calls `click` with `element: 2` and Swoop clicks the exact center
of that button. Coordinates still work for anything not in the list (a canvas, an
image, an app without accessibility).

- **Cost:** reading the list takes 2–4 ms for a typical window
  (2.9 ms p50 for the GTK test app: `swoop-bench micro --a11y`). It runs at the same time as the screen
  capture, so the first look of a task waits for nothing extra. After actions it
  runs once the screen has settled, so the list matches the screenshot.
- **Size:** about 15–20 tokens per element. At most 150 elements are sent: buttons
  and fields first, then cells and list items. Older screenshots drop their list
  along with their image.
- **Privacy:** names come from the accessibility tree (a field's label, a
  button's text). A password field's content is never read. The list lives in
  memory with its screenshot and is never written to disk.
- **Password fields:** before typing, Swoop asks which element has the focus. If
  it is a password field and the text is not something you wrote in the
  conversation, Swoop asks you first.
- **Turning it off:** Settings › Read on-screen elements, `accessibility = false`
  in the config, or `SWOOP_ACCESSIBILITY=0`.

Swoop turns on the desktop's accessibility flag when it starts, as a screen reader
does: Chromium, Firefox and Electron apps only expose their elements once it is
on. GTK apps always do. Qt apps need `QT_LINUX_ACCESSIBILITY_ALWAYS_ON=1`.

## A grounding model (optional, your own GPU)

The main model can also describe what to click, and a small vision model finds it:

```json
{"name": "click", "arguments": {"target": "the blue Send button in the dialog"}}
```

The main model decides *what* to do; the grounding model, which is much
cheaper and faster, decides *where*. Any OpenAI-compatible server works.

### With Ollama (simplest)

```bash
ollama pull qwen3-vl:8b       # about 6 GB of VRAM at the default quantization
```

Then in Settings › Grounding model choose **Ollama**, or in the config:

```toml
grounder = "ollama"
grounder_model = "qwen3-vl:8b"   # the default
```

### With vLLM or llama.cpp server

```bash
vllm serve ByteDance-Seed/UI-TARS-1.5-7B --port 8000      # or any grounding model
```

```toml
grounder = "custom"
grounder_url = "http://localhost:8000/v1"
grounder_model = "ByteDance-Seed/UI-TARS-1.5-7B"
```

Swoop asks it: *"Find this on the screenshot: {target}. Answer with only the point
to click, as (x, y)"*. It reads `(x, y)`, `[x, y]`, `{"x":…,"y":…}`,
`<point>x y</point>`, `click(start_box='(x,y)')` or a box `[x1,y1,x2,y2]` (its
center). Models whose name says they answer on a 0–1000 grid (Qwen3-VL, UI-TARS,
Gemini…) are read that way; others in pixels of the image.

Each lookup shows up in the task's trace as the `ground` stage.

### Measure it on your machine

`swoop-bench ground` checks a grounding model against the truth from the
accessibility tree. It opens the GTK test app (`bench/apps/a11y_app.py`), takes one
1280 px screenshot the way Swoop sends it, and asks for every named button, field and
check box (`the "Save" button`). It counts how many answers land inside the
element's real box, with their latency. The screenshot stays in memory.

```bash
bench/run.sh ground --mock                                  # check the benchmark itself
SWOOP_GROUNDER=ollama bench/run.sh ground --rounds 3 -o bench/results/ground-qwen3-vl.json
SWOOP_GROUNDER=custom SWOOP_GROUNDER_URL=http://localhost:8000/v1 \
  SWOOP_GROUNDER_MODEL=ByteDance-Seed/UI-TARS-1.5-7B bench/run.sh ground --rounds 3
SWOOP_PROVIDER=gemini bench/run.sh ground --main-model     # the main model alone, for comparison
```

`--rounds` asks for each element several times (models are not always the same
twice), and `--width` changes the screenshot's width. `swoop-bench report` turns the
result files into a table.
