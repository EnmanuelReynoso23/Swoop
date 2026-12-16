# Swoop desktop

The desktop app: a command bar on a global shortcut, a live overlay, settings and a
tray icon, around the same runtime as the `swoop` command.

```bash
npm install
npm run tauri dev      # run with hot reload
npm run tauri build    # build an installer for this platform
```

- `src/` — the web pages (React + TypeScript): `hud.tsx` (command bar), `overlay.tsx`,
  `settings.tsx`, plus `api.ts` (calls and types shared with Rust) and `i18n.ts`.
- `src-tauri/` — the Rust side: windows, tray, shortcut, and the commands the pages
  call (`src/commands.rs`).

To build the app with plain cargo, build the web pages first:

```bash
npm run build
cargo build -p swoop-desktop --features custom-protocol
```

See [docs/ARCHITECTURE.md](../../docs/ARCHITECTURE.md) for how the windows work.
