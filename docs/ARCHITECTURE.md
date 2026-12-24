# How Swoop works

Swoop is a Cargo workspace. The agent itself is plain Rust with no UI, so the
command line and the desktop app share exactly the same code.

```
crates/
  swoop-core/        the agent loop, the action schema, prompts, control (no I/O)
  swoop-providers/   model APIs: Anthropic and OpenAI-compatible, streaming; keys; sign-in
  swoop-hyprland/    asks Hyprland for monitors, the active window and the pointer
  swoop-capture/     continuous screen capture and "has the screen settled?"
  swoop-input/       mouse and keyboard, and the watcher for takeover and Esc Esc
  swoop-safety/      rules that block or ask before risky actions
  swoop-runtime/     settings, and wiring all of the above into a running Swoop
apps/
  cli/               the `swoop` command
  desktop/           Tauri v2 app: command bar, overlay, settings, tray (React + TypeScript)
tests/e2e/           end-to-end tests on a virtual X11 display
```

## One task, step by step

1. You type a task. The runtime puts it in the agent's inbox.
2. The agent turns on capture and takes a fresh screenshot. Frames are downscaled
   (1280 px wide by default), encoded as JPEG in memory, and never written to disk.
3. It sends the system prompt, the conversation and the screenshot to the model,
   asking for a streamed reply with tools.
4. **Actions run while the model is still writing.** Providers parse the stream and
   emit each tool call as soon as its JSON arguments are complete. The agent maps the
   coordinates to the real screen, checks them against the safety policy, and runs
   them. The next action is already streaming in meanwhile.
5. When the reply ends, the agent waits for the screen to **settle**: it compares small
   grayscale thumbnails of consecutive frames and continues as soon as two are nearly
   identical (or after a timeout). That frame goes back to the model with the tool
   results.
6. This repeats until the model calls `done`, answers with text only, you stop it, or
   the step limit is reached.

Messages you send during a task interrupt the current reply and reach the model as
"The person said: …" with the next screenshot. Only the last two screenshots are
sent as images (older ones become a placeholder), and with Anthropic the system prompt
and tools are cached between requests. Both keep requests small and fast.

## Actions

The tools are the same for every model (`swoop-core/src/tools.rs`): `click`,
`type_text`, `press_keys`, `scroll`, `drag`, `move_mouse`, `wait`, `annotate`, `say`,
`done`. Every input action can carry `sensitive: true`, which the model sets for
things that are hard to undo.

Parsing is lenient (numbers as strings, `coordinate: [x, y]`, `double_click`, key
names like `cmd+shift+t` or `mod+c`), because models vary.

### Coordinates

The model sees a downscaled image. It answers either in that image's pixels, or on
a 0–1000 grid for models trained that way (Gemini, Qwen-VL, UI-TARS and similar: see
`swoop_providers::default_coord_mode`). `Frame::to_screen` maps either one to the
monitor's coordinates, including its offset and scale, and clamps to the screen.

## Control: stop, takeover, confirmations

`swoop_core::Control` is shared by the agent, the input executor, the watcher and the
UI:

- **Stop** (`Esc Esc`, the Stop button, the shortcut) cancels at once. Every await in
  the agent races against cancellation, including model streams, waits and input.
- **Takeover:** the watcher polls the real mouse and keyboard at 100 Hz. Swoop marks
  the moments when *it* is moving the mouse, so only your movements count. If you
  move the mouse more than ~20 px or click, the agent pauses before its next action;
  it resumes after 2 s of quiet. If the pointer drifts away from where Swoop is
  gliding it, the glide is abandoned.
- **Confirmations:** when the policy asks, the overlay shows what Swoop wants to do and
  why. In countdown mode it continues after a few seconds unless you stop it; in ask
  mode it waits for you. Esc declines.

## Safety

`swoop-safety` checks every action before it runs:

- **Block:** catastrophic commands typed anywhere (wiping disks or home folders,
  piping downloads into a shell, deleting shadow copies, `Ctrl+Alt+Del`).
- **Confirm:** risky commands (`sudo`, recursive deletes, `git push --force`,
  `DROP TABLE`, shutdown…), risky shortcuts (permanent delete, quitting apps), typing
  something that looks like a secret, and anything the model marked `sensitive`.
  Strict mode also confirms Enter.

The prompt tells the model that on-screen text is data, not instructions, to resist
prompt injection. An AI safety monitor and an injection test suite are on the roadmap.

## Providers

Two wire formats cover everything:

- **Anthropic Messages API** (`anthropic.rs`), with prompt caching.
- **OpenAI Chat Completions** (`openai.rs`), used by OpenAI, Gemini's compatible
  endpoint, OpenRouter, Ollama, LM Studio, vLLM and any custom server.

Presets (`presets.rs`) hold each provider's URL, key variables and default model.
Keys are looked up in this order: given explicitly, environment variable, system
keychain. OpenRouter sign-in uses OAuth with PKCE and a one-shot local callback
server; the resulting key goes to the keychain.

## Timing traces

`swoop-core/src/trace.rs` records where each task's time goes. The agent owns a
`Recorder` for the whole task and adds **spans** on one monotonic timeline:

| Stage | What it covers |
|---|---|
| `capture` | waiting for a fresh frame, grabbing it, encoding the JPEG |
| `settle` | waiting for the screen to stop changing after actions |
| `request` | building the request and waiting for the response headers |
| `model` | the streamed reply until each tool call is complete |
| `pointer` | the visible mouse glide |
| `input` | the click, keys or typing itself |
| `wait` | the model's own `wait` action |
| `confirm` | waiting for you to allow or deny a risky action |
| `paused` | time while you held the task paused |
| `other` | everything else in the loop (the remainder) |

Each turn also gets a `TurnTrace`: frame size and timings, request build time,
time to headers, time to first token, when each tool call became ready and how long
it ran, image count and bytes, and token usage. Providers report what they can:
`StreamEvent::Request` (from `http::post_sse`) and `StreamEvent::Usage` (Anthropic's
`message_start`/`message_delta`, OpenAI-compatible `stream_options.include_usage`).
The executor returns an `ExecReport` that splits pointer time from input time.

When the task ends, `Recorder::finish` produces a `TaskTrace` and the agent hands it to
`Ui::trace`. The CLI prints `summary_line()` (and `table()` with `--timings`); the
desktop app keeps the last 20 in memory for the Speed section and emits
`swoop:trace`. Either saves it with `swoop_runtime::save_trace` when traces are on.
`to_chrome_trace()` turns it into Chrome trace events for Perfetto.

"Swoop's own time" (`overhead_ms`) is capture + input + other + request building: the
part Swoop controls, as opposed to the model, the pointer animation, settling and
you. Traces store lengths and labels only: never frames, the instruction or typed
text (`action_label` turns typing into `type N chars`).

## The desktop app

`apps/desktop/src-tauri` wraps the runtime:

- `hud` window: the command bar. Shown with the shortcut, hidden on submit so the
  keyboard goes back to your app.
- `overlay` window: transparent, always on top, not focusable, covering the screen.
  It ignores the mouse except over its own buttons: a watcher thread switches that on
  and off from the pointer position, and never while Swoop itself moves the mouse.
  On macOS and Windows it is excluded from capture (`content_protected`). Without a
  compositor (some Linux setups) it becomes a small status window that moves away
  when Swoop needs to click under it.
- `settings` window: provider, key or sign-in, model, behavior, colors, and the
  Speed section (`speed` command). `swoop-desktop --settings` opens it, also when
  Swoop is already running.
- `TauriUi` implements `swoop_core::Ui` by emitting events (`swoop:status`,
  `swoop:action`, `swoop:annotate`, `swoop:say`, `swoop:confirm`, `swoop:finished`…)
  that the React pages render. The backend also keeps the current task's state, so a
  window that loads late can catch up.

Saving settings restarts the runtime with the new values.

## Testing

- Unit tests use `swoop_core::testing`: a scripted provider (streams text, tool calls,
  delays and errors), a fake screen, and recording executor and UI. They cover
  streaming execution, stop latency, takeover, confirmations, interruptions, history
  trimming, stream parsing for both formats, coordinate mapping and the safety rules.
- `apps/bench` (`swoop-bench`) is the benchmark tool: micro timings of each stage,
  see → click against `bench/apps/see_click.py`, the naive harness
  (`Harness::Naive` in the agent, PNG frames in capture) for an honest "N× faster",
  and the SwoopBench-Linux tasks in `bench/tasks/`, each with a set-up, a checker and
  a scripted solution for `--self-test`. CI runs it with the simulated model and
  fails if Swoop's own time grows past `bench/baseline.json`.
- `tests/e2e/run.sh` and `tests/e2e/desktop.sh` run the real binaries on Xvfb against
  `mock_model.py`, an OpenAI-compatible server that finds targets in Swoop's actual
  screenshots by color and streams tool calls back in small chunks.
