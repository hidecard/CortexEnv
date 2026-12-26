# CortexEnv desktop app (Tauri 2)

Phase 30 (TODO 405). A native shell around the existing web UI and
the local engine lifecycle — no second UI implementation.

## How it fits together

- The window hosts the built web frontend (`web/dist`, produced by
  `beforeBuildCommand`; `tauri dev` uses the Vite dev server).
- The UI talks to the local API as in a browser: on the login
  screen set the API base URL to the local engine
  (`http://127.0.0.1:8080` by default). The API grants CORS to the
  Tauri webview origins only (`tauri://localhost`,
  `http(s)://tauri.localhost`); other browser origins still get no
  CORS grant.
- Engine lifecycle commands (`engine_start`, `engine_stop`,
  `engine_status`) shell out to the installed `cortexenv` CLI
  (`cortexenv local start|stop|status`), so pidfile, log, and
  graceful-drain behavior stay single-sourced in the CLI.
  Resolution: `CORTEXENV_BIN`, then a sibling of the desktop
  executable, then PATH. Data directory: `CORTEXENV_DATA_DIR`,
  else the per-user app-data directory
  (`%APPDATA%\CortexEnv`, `~/Library/Application Support/CortexEnv`,
  `~/.local/share/cortexenv`).

## Build

Prerequisites per platform (Tauri 2): Rust stable, Node, and the
platform webview stack — WebView2 (Windows), WKWebView (macOS,
built in), `webkit2gtk-4.1` + `libsoup-3.0` dev packages (Linux).

```sh
cd desktop
npm install          # @tauri-apps/cli
npm run dev          # tauri dev (Vite + native window)
npm run build        # tauri build (installers under src-tauri/target/release/bundle)
```

The crate is excluded from the root Cargo workspace on purpose:
workspace CI and the sandbox VM lack the webview libraries, and
`cargo test --workspace` must not try to build the shell.

## Verification status

Scaffold, config, and the API-side CORS grant are in tree and
validated (`scripts/validate-desktop.py`: JSON/TOML validity,
config fields, referenced paths, CSP connect sources). The native
build itself is **unverified** — it has not been compiled or run
on Windows/macOS/Linux desktop yet, and bundles are unsigned
(release signing stays owner-gated, TODO 270).
