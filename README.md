<p align="center">
  <img src="apps/desktop/src-tauri/icons/128x128.png" width="96" alt="Swoop logo">
</p>

<h1 align="center">Swoop</h1>

<p align="center">
  <b>Tell your computer what to do, and watch it happen.</b><br>
  An open-source, real-time computer-use agent for Windows, macOS and Linux.<br>
  Works with any AI model, in the cloud or running on your own computer.
</p>

<p align="center"><a href="README.es.md">Leer en español</a></p>

---

Swoop sees your screen, moves your mouse and types on your keyboard to get things
done, while you watch. Press a shortcut, type what you want ("rename these files by
date", "find the cheapest flight to Lima next Friday", "show me where the export
setting is"), and Swoop starts acting right away. You can correct it mid-task, take
over by moving the mouse, or stop it instantly.

Closed agents like this exist, but they run on one operating system, need one paid
plan and are blocked in some countries. Swoop is free software for everyone: every
platform, every model, no region locks.

## What it does today

- **Command bar** on a global shortcut (`Ctrl+Shift+Space`, `⌘⇧Space` on macOS). The
  same shortcut stops Swoop while it works.
- **Acts as the model writes.** Each action runs the moment the model finishes
  writing it, not after the whole reply. Several actions per turn (click, type,
  Enter) are encouraged.
- **Continuous screen capture** in memory. After acting, Swoop waits until the screen
  *settles* (two near-identical frames) instead of sleeping a fixed time, so fast
  apps stay fast and slow apps get the time they need.
- **Live overlay** that shows where Swoop is about to click, circles, arrows, boxes and
  notes it draws to teach you, what it says, and a Stop button. Colors are yours to
  choose. It lets your clicks through, and on macOS and Windows it is hidden from
  screen capture so the model never sees it.
- **You are in charge.** Move the mouse and Swoop pauses at once; it resumes when you
  stop. `Esc Esc`, the Stop button or the shortcut stop it.
- **Safety first.** Destructive commands (`rm -rf /`, `curl … | sh`, formatting disks)
  are blocked. Risky ones, and anything the model flags as hard to undo (sending,
  paying, deleting), get a countdown you can cancel, or wait for your approval.
  Text on screen is treated as data, never as instructions.
- **Private.** Screenshots stay in memory and are never written to disk. API keys
  live in your system keychain, never in a config file. Run a local model and nothing
  leaves your computer.
- **Any model.** Claude, GPT, Gemini, everything on OpenRouter, and local models with
  Ollama, LM Studio or vLLM.
- **Clicks elements, not just pixels** (Linux). With each screenshot the model gets a
  numbered list of the buttons, fields and links on screen, read from the
  accessibility tree (AT-SPI) in 2–4 ms, and can click `element: 12` exactly. Typing
  into a password field the person did not ask for waits for their OK. An optional
  small local model on your GPU can find what the list misses
  ([docs/grounder.md](docs/grounder.md)).

## Connect an AI

| Provider | How to connect | Default model |
| --- | --- | --- |
| `anthropic` (Claude) | API key | `claude-sonnet-5-5` |
| `openai` | API key | `gpt-6.1-terra` |
| `gemini` | API key (free tier in Google AI Studio) | `gemini-3.8-flash` |
| `openrouter` | **Sign in with your OpenRouter account** (OAuth) or API key: one account for Claude, GPT, Gemini, Llama, Qwen… | choose one |
| `ollama` | Nothing: local and free | `qwen3-vl:8b` |
| `lmstudio`, `vllm`, `custom` | Any OpenAI-compatible server | choose one |

**Use Claude with your own Claude account (no API key): Swoop as an MCP server.**
Claude Code or Claude Desktop is the brain; Swoop gives it eyes and hands:

```bash
claude mcp add swoop -- ~/.local/bin/swoop mcp
```

Tools: `screenshot` (the image plus the numbered element list), `zoom` (part of the
screen at full resolution, for small text), `click` (by `element` number or x/y),
`type_text`, `press_keys`, `scroll`, `drag`, `move_mouse`, `wait`, and `batch` (several
of those in one call, the screen once at the end: fewer round trips). Every action
returns the screen as it is afterwards. It speaks MCP 2026-07-28 (stateless, with
`server/discover`) and the earlier versions. Swoop's safety policy still
applies: blocked actions never run, and actions it wants reviewed come back asking
Claude to get your OK in the chat first. Esc twice stops it. In Claude Desktop, add
`{"mcpServers": {"swoop": {"command": "/home/you/.local/bin/swoop", "args": ["mcp"]}}}`
to its MCP config.

Swoop only uses each company's official sign-in methods. "Sign in with ChatGPT" and
signing in with Google are planned once they can be offered within those companies'
terms. Claude is used with an API key or through OpenRouter: Anthropic does not
allow subscription logins in third-party apps.

## Get started

**Linux, in one command** (Debian/Ubuntu, Fedora, Arch). It installs what is
missing, builds the `swoop` command and the desktop app, installs both, and runs
`swoop doctor`:

```bash
scripts/install-linux.sh            # add --cli-only for just the command
```

Ready-made packages (`.deb`, AppImage and the `swoop` command) are built on every
push: open **Actions › Linux packages** and download `swoop-linux-x86_64`. En
español: [docs/es/linux.md](docs/es/linux.md).

To build by hand, or on macOS and Windows, you need [Rust](https://rustup.rs)
1.85+ and, for the desktop app, [Node.js](https://nodejs.org) 20.19+.

**Linux** also needs a few system libraries (Debian/Ubuntu names):

```bash
sudo apt install pkg-config clang libclang-dev libssl-dev libdbus-1-dev \
  libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev \
  libxdo-dev libxtst-dev libxi-dev libxrandr-dev libxcb1-dev libxcb-randr0-dev libxcb-shm0-dev \
  libpipewire-0.3-dev libgbm-dev libegl-dev
```

### Desktop app

```bash
cd apps/desktop
npm install
npm run tauri dev        # or: npm run tauri build  (creates an installer)
```

On first launch Swoop opens its settings so you can connect an AI. After that, press
the shortcut, type, press Enter.

### Command line

```bash
cargo build --release -p swoop-cli
./target/release/swoop key anthropic                 # store a key in the keychain
./target/release/swoop doctor                        # check capture, input, model
./target/release/swoop "open the calculator and compute 17% of 2380"
./target/release/swoop -p ollama                     # interactive, with a local model
./target/release/swoop login openrouter              # sign in instead of a key
./target/release/swoop --dry-run "tidy my desktop"   # see the plan, touch nothing
```

Settings live in a `config.toml` (`swoop config` shows where). Environment variables
override it: `SWOOP_PROVIDER`, `SWOOP_MODEL`, `SWOOP_BASE_URL`, `SWOOP_LANGUAGE`,
`SWOOP_SAFETY`, `SWOOP_CONFIRM`, `SWOOP_MOUSE_SPEED`.

## Platform notes

- **macOS:** allow Swoop in *System Settings › Privacy & Security* under **Screen
  Recording** and **Accessibility**.
- **Windows:** Windows does not let a normal app control apps running as
  administrator. Run Swoop as administrator for those.
- **Linux:** X11 works fully, and so does **Hyprland** on Wayland (it needs `grim`
  and your user in the `input` group; see [below](#hyprland)). On other Wayland
  desktops Swoop only controls XWayland windows. The overlay cannot be hidden from screen capture on Linux, so
  the model is told to ignore Swoop's own panel. Without a compositing window
  manager, the overlay becomes a small status window.

### Hyprland

Swoop captures with `grim`, moves the pointer and types through the compositor's
virtual pointer and keyboard, and reads `/dev/input` so that moving the mouse or
pressing Esc twice still stops it (it looks only at Esc and the mouse buttons).
Chromium and Chrome list a page's elements only when started with
`--force-renderer-accessibility=form-controls`.

### Signing in without showing the password

`swoop mcp` can have your password manager type a login, so the model never sees it.
Set the command in `config.toml` and the `fill_secret` tool appears:

```toml
secret_command = ["my-vault", "type", "{entry}", "{field}", "--at", "{x},{y}"]
```

`{field}` is `username`, `password`, `new_password` or `code`, and `{x},{y}` is the field on the
screen. The command types the secret itself. It must check that the page belongs to
the entry, and never print the secret: its last error line is shown to the model.
[`contrib/boveda`](contrib/boveda) is a ready-made one over KeePassXC, for Hyprland and
Chrome, that can also change passwords.

## Status

This is the first version (phase 1 of the [roadmap](#roadmap)). The agent loop,
providers, safety rules, CLI and desktop app are tested on Linux, including
end-to-end tests that type into the real command bar and check that another app was
really clicked. macOS and Windows build in CI but have not yet been tried on real
machines: reports are very welcome.

## Testing

```bash
cargo test                                  # 70+ unit tests, no screen needed
tests/e2e/run.sh                            # CLI on a virtual screen (Linux, Xvfb)
tests/e2e/desktop.sh                        # desktop app on a virtual screen
tests/e2e/a11y.sh                           # element lists, password fields, grounder
OVERLAY=full tests/e2e/desktop.sh           # same, with the see-through overlay
```

The end-to-end tests start a virtual display, an app with a button at a random
position, and a stand-in model that really looks at Swoop's screenshots to find it.

## Measuring speed

Swoop times every task: each screenshot, each model reply, each pointer move and
each wait for the screen to settle. It keeps the token counts the model reports
too.

```bash
swoop --timings "open the calculator"   # summary line plus a table of every stage
swoop --trace "open the calculator"     # also save the trace as a file
swoop trace                             # show the newest saved trace
swoop trace --chrome task.json          # export it; open task.json at ui.perfetto.dev
```

Every task ends with a line like this:

```
⏱  1.0 s · 2 turns · 4 actions · model 227 ms · settle 245 ms · pointer 448 ms · Swoop 113 ms · 6.1k tokens
```

The **Swoop** figure is Swoop's own overhead: screen capture, JPEG encoding, request
building, clicks and typing, and the rest of the loop. Waiting for the model, the
pointer glide, the settle wait and your confirmations are counted separately.

- **Desktop app:** the pill says how long each task took ("Done · 1.0 s"). The
  **Speed** section in Settings (`swoop-desktop --settings`) shows the last 20
  tasks: p50 and p95 time, time to the first action, Swoop's own time, and a bar per
  task split into stages.
- **Saved traces** are off by default. Turn them on with `--trace`, `traces = true` in
  the config, `SWOOP_TRACES=1` or the checkbox in Settings. They go to
  `~/.local/share/swoop/traces` (the newest 300 are kept).
- **Privacy:** a trace holds times, sizes, token counts and a short label for each
  action (`click (640, 360)`, `type 11 chars`). It never holds screenshots, your
  instruction or the text Swoop typed.
- **Cost:** model prices change often, so Swoop ships no price table. Set
  `price_input_per_mtok` and `price_output_per_mtok` (and optionally
  `price_cached_per_mtok`), in US$ per million tokens, in the config or in Settings,
  and each trace adds what the task cost.

## Benchmarks

`swoop-bench` measures Swoop on a real X11 screen, from outside: a target app records
when a button appeared and when it was pressed.

```bash
bench/run.sh micro                              # capture, encoding, click, typing
bench/run.sh see-click --mock                   # see → click with a simulated model
bench/run.sh see-click --mock --harness naive   # the same model in a classic loop
bench/run.sh see-click --mode reaction          # new thing on screen → click, your model
bench/run.sh tasks                              # SwoopBench-Linux: 20 tasks in real apps
bench/run.sh micro --a11y                       # also time the accessibility tree
bench/run.sh ground --mock                      # how often a grounder hits the element
```

`bench/run.sh` starts a virtual display, so the benchmarks never touch your own
session. Results, method and caveats are in [docs/benchmarks.md](docs/benchmarks.md).

## Roadmap

1. **Works end to end** (this release): text commands, streaming actions, overlay,
   takeover, confirmations, safety rules, keychain, OpenRouter sign-in.
2. **Voice and teaching:** talk to Swoop with live transcription and barge-in, richer
   "show me how" mode, permission onboarding, more sign-in options.
3. **Speed:** accessibility-tree grounding (click elements, not pixels; done on
   Linux), a local grounding model (done), changed-region crops, realtime voice+video models, a public see-to-click latency benchmark.
4. **For everyone:** an AI safety monitor and prompt-injection test suite, OSWorld
   results, signed installers with auto-update, more languages.

## Contributing

Contributions of every size are welcome. Start with [CONTRIBUTING.md](CONTRIBUTING.md)
and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), at your
option.
