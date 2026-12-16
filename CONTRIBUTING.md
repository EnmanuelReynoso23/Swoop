# Contributing to Swoop

Thanks for helping. Swoop is meant to be useful to everyone, everywhere, so bug
reports from real machines (especially macOS and Windows), new languages and small
fixes are as valuable as big features.

## Set up

- [Rust](https://rustup.rs) 1.85 or newer.
- [Node.js](https://nodejs.org) 20 or newer, for the desktop app.
- Linux only: the system libraries listed in the [README](README.md#get-started).
- For the end-to-end tests (Linux): `xvfb x11-utils xdotool imagemagick xcompmgr`
  and Python 3 with `tkinter` and `Pillow`.

```bash
cargo test                       # all unit tests
cargo run -p swoop-cli -- doctor
cd apps/desktop && npm install && npm run tauri dev
```

`cargo build` at the root builds everything except the desktop app, which needs its
web frontend built first (`npm run build` in `apps/desktop`).

## Before you open a pull request

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test
(cd apps/desktop && npm run build)
tests/e2e/run.sh && tests/e2e/desktop.sh      # if you changed capture, input or the app
```

Read [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) first if you're changing the agent
loop.

## Guidelines

- **Keep the user in control.** Anything that makes Swoop act must stay stoppable
  (race it against `Control::cancelled()`), and must go through the safety policy.
- **Never store secrets or screenshots on disk.** Keys go to the keychain; frames stay
  in memory.
- **Test what you change.** The scripted provider and fake screen in
  `swoop_core::testing` make agent behavior easy to test without a display.
- **Write for people.** Messages users see should say what happened and what to do
  next, in plain words.

## Common contributions

- **A new provider:** if it speaks the OpenAI or Anthropic format, add a preset in
  `crates/swoop-providers/src/presets.rs`. Otherwise add a module implementing
  `swoop_core::Provider`, and parse its stream so tool calls are emitted as soon as
  each one is complete.
- **A new language for the app:** copy the `en` block in `apps/desktop/src/i18n.ts`.
- **A safety rule:** add it to `crates/swoop-safety/src/lib.rs` with a test, both for
  what it catches and for something harmless it must not catch.

## License

By contributing you agree that your work is dual-licensed under MIT or Apache 2.0, like
the rest of Swoop.
