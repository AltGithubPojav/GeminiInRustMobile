# Security & Privacy Policy (`gemini-desktop`)

`gemini-desktop` is designed with a **local-first, zero-telemetry, defense-in-depth** architecture for Windows.

## 1. Where Data Lives (Strict Isolation)

All runtime data is isolated exclusively under `%LOCALAPPDATA%\gemini-desktop\`. Nothing is ever written into the project repository or alongside `gemini-desktop.exe`:

| Path | Protection & Purpose |
| --- | --- |
| `webview2\` | Isolated WebView2 User Data Folder. Persistent Google authentication cookies live exclusively inside WebView2's Windows DPAPI-encrypted profile. |
| `history\conversations.bin` | Local conversation cache encrypted at rest using **Win32 DPAPI** (`CryptProtectData`, user-scoped only — no `CRYPTPROTECT_LOCAL_MACHINE`). Any legacy plaintext `conversations.json` is migrated and deleted automatically on first boot. Can be disabled completely via **Zero-Disk-Trace Mode** in Settings. |
| `cache\media\` | Downloaded image thumbnails/media stored under hashed filenames (`img_<hash>.bin`); remote URLs and signed query tokens are never used as filenames. |
| `config\settings.json` | Non-sensitive UI preferences only (theme, typography scale, column width, tray/privacy toggles). Never stores cookies, tokens, or account credentials. |
| `logs\` | Disabled by default. Only severe panics write a redacted `crash.log` after passing through `src/utils/privacy.rs::scrub()`. |

## 2. RAM-Only Cookie Policy & Zeroization

- Native HTTP fallback cookies (`CookieVault`) exist **strictly in memory** and never implement `Serialize`/`Deserialize`.
- Every cookie value is wrapped in `SensitiveString`, which always prints `[REDACTED]` in `Debug`/`Display` and actively zeroes its heap buffer via `write_volatile` on `Drop`.
- On **Sign Out** or **Complete Exit**, `CookieVault` is wiped and shrunk, WebView2 cookies are deleted on sign-out, and sign-out also removes local encrypted history and media cache.

## 3. Network, TLS & Redirect Cookie Protection

- Zero third-party telemetry, analytics, crash reporting, or update pings.
- Native `reqwest` image fallback enforces **HTTPS-only** (`https_only(true)`) and **TLS 1.2+** (`min_tls_version(TLS_1_2)`).
- `Cookie` headers are sent exclusively to verified Google domains (`gemini.google.com`, `*.googleusercontent.com`, `*.google.com`, `*.gstatic.com`).
- A custom redirect policy (`redirect::Policy::custom`) aborts any redirect away from verified Google HTTPS domains so session cookies can never leak to third-party hosts.

## 4. WebView2 Hardening & Link Injection Protection

- Launches with privacy flags (`--disable-breakpad`, `--disable-crash-reporter`, `--no-pings`, `--disable-background-networking`, `--disable-component-update`, `--disable-sync`).
- Release builds disable DevTools, default context menus, browser accelerator keys, status bar, password autosave, and general autofill.
- `PermissionRequested` denies geolocation, camera, microphone, notifications, clipboard read, local fonts, and sensor requests by default (`COREWEBVIEW2_PERMISSION_STATE_DENY`).
- `WebMessageReceived` validates the message origin (`Source`) is strictly `https://gemini.google.com`.
- `NavigationStarting` restricts WebView2 navigation exclusively to Gemini and Google sign-in domains.
- Markdown external links only allow `https://` and `http://` schemes; `file://`, `javascript:`, `data:`, `vbscript:`, `ms-msdt:`, `cmd:`, `powershell:`, and local Windows paths are blocked.

## 5. Optional Capture Protection

- Settings includes **Hide from screen capture and recording** (`SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)`), making the window invisible to screen-capture and recording tools when enabled.
