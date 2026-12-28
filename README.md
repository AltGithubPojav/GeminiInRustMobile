# `gemini-desktop`

Ultra-lightweight, native Windows desktop client for **Google Gemini** (`gemini.google.com`) built in **Rust** with a **Hybrid Native UI + Headless WebView2** architecture.

## Architecture

- **Native GPU Frontend (`eframe` / `egui` + `wgpu`)**: Renders the entire interface natively at up to 144Hz+—Material Design 3 dark/light themes, crisp Windows system typography, collapsible sidebar, streaming markdown/code renderer, multi-photo composer, and native zoomable Lightbox.
- **Headless / Bridged `WebView2` Backend (`src/backend/webview_bridge.rs`)**: Runs on a dedicated Windows STA thread inside an isolated `%LOCALAPPDATA%\gemini-desktop\webview2` profile. Stays hidden (`SW_HIDE`, `SetIsVisible(false)`) during normal use, opens only when Google sign-in is required/requested, syncs cookies in memory only, and shuts down cleanly with a Windows Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) so zero orphan `msedgewebview2.exe` processes remain.
- **GPU-Accelerated `LumaVeil` (`src/ui/luma_veil.rs`)**: Custom WGSL fragment shader rendering flowing Gemini iridescent aurora waves on the composer halo, header ribbon, and thinking pill—strictly sleeping to **0 FPS / ~0% GPU** when idle.
- **Resilient Multi-Photo Engine (`src/backend/media_loader.rs` + `src/state/attachment.rs`)**: Supports multi-file picker, `Ctrl+V` clipboard paste, and drag-and-drop. Each photo runs in an isolated state machine (`Queued -> Loading -> Ready | Failed`) with primary WebView2 fetch, automated native Rust HTTP fallback (`reqwest` + Windows SChannel TLS), exponential backoff auto-retry (up to 3 attempts), manual one-click Retry, deterministic zero-overlap grid layouts, and a native Lightbox.

## Isolated Storage & Privacy

All runtime data is strictly isolated under `%LOCALAPPDATA%\gemini-desktop\`:

- `webview2\` — Isolated WebView2 user data folder
- `cache\media\` — Hashed media cache (URLs/query parameters never used as filenames)
- `config\settings.json` — UI & LumaVeil preferences
- `history\conversations.json` — Local conversation index cache
- `logs\` — Optional scrubbed diagnostics (`GEMINI_DESKTOP_DEBUG=1`), sanitized via `src/utils/privacy.rs`

## Build & Run

```powershell
cargo check --all-targets
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
.\target\release\gemini-desktop.exe
```

## Keyboard Shortcuts

- `Enter` / `Ctrl+Enter` — Send message (`Shift+Enter` for newline)
- `Ctrl+V` — Paste text or clipboard photo directly into the composer
- `Ctrl+B` — Collapse / expand conversation sidebar
- `Ctrl+N` — Start a new chat
- `Ctrl+,` — Open Settings
- `Esc` / `←` / `→` — Close or navigate inside the native Lightbox
