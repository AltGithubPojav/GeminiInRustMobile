<div align="center">

<!-- İstersen az önce oluşturduğumuz Gemini In Rust banner'ını bu satırın altına sürükleyip bırakabilirsin -->

# ✨ GeminiInRust 🦀

**Ultra-lightweight, native Windows desktop client for Google Gemini — zero Electron bloat, custom `wgpu` shaders, and strict 0 FPS `IdleSleep`.**

[![Latest Release](https://img.shields.io/github/v/release/MICA-IR/GeminiInRust?style=for-the-badge&logo=github&color=4E8CFF)](https://github.com/MICA-IR/GeminiInRust/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/MICA-IR/GeminiInRust/total?style=for-the-badge&color=2EA043)](https://github.com/MICA-IR/GeminiInRust/releases)
[![Built with Rust](https://img.shields.io/badge/Rust-Native-orange?style=for-the-badge&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![GPU](https://img.shields.io/badge/Renderer-wgpu%20%2B%20egui-7B61FF?style=for-the-badge)](https://wgpu.rs/)
[![Platform](https://img.shields.io/badge/Windows-10%20%2F%2011-0078D6?style=for-the-badge&logo=windows&logoColor=white)](#installation)

<br />

<img width="2688" height="1512" alt="GeminiInRust" src="https://github.com/user-attachments/assets/41e841f0-b807-4ad1-abe8-e4f333c3ec86" />

</div>

---

## 🚀 Why GeminiInRust?

Most desktop wrappers ship an entire Chromium instance just to render a chat box, chewing through hundreds of megabytes of RAM even while sitting idle. **GeminiInRust** pairs a native **Rust + `wgpu` GPU frontend** with a hidden, sandboxed **WebView2** bridge—giving you 144Hz+ fluid physics, instant startup, and **~0% GPU / 0 FPS** idle discipline without sacrificing real `gemini.google.com` compatibility.

---

## 📊 Before & After (Resource Usage)

**Measured footprint:** **~490 MB** RAM during active streaming, automatically dropping to **~160 MB** (under 200 MB) with **0% CPU** and **0 FPS / ~0% GPU** after **45 seconds** of inactivity via WebView2 `TrySuspend` (`ICoreWebView2_3`), `LOW` memory target (`ICoreWebView2_19`), and native Rust `IdleSleep`.

**Before — Browser / Heavy Wrapper:**

<img width="963" height="42" alt="Before - Browser RAM Usage" src="https://github.com/user-attachments/assets/8cb6d869-c758-4ac1-9062-531c1f73d1b2" />

**After — GeminiInRust (Native Rust & `wgpu`):**

<img width="927" height="35" alt="After - GeminiInRust RAM Usage" src="https://github.com/user-attachments/assets/52251621-74dc-428d-a219-a76ad2191f38" />

---

## ⚡ Key Features & Motion Physics ✨

- **GPU-Accelerated `LumaVeil` Shaders (`src/ui/luma_veil.rs`):** Custom WGSL fragment shader rendering a vibrant 6-stop C² iridescent Gemini aurora across the composer halo, welcome glow, header ribbon, and thinking pill—with analytic anti-aliasing and zero-banding dithering.
- **Strict 0 FPS `IdleSleep`:** The moment animations settle and you stop interacting, the renderer halts completely (**0 FPS / ~0% GPU**), waking instantaneously on input or incoming tokens.
- **iMessage-Style Spring Physics (`BubbleSpringField`):** Damped harmonic oscillator physics on visible chat bubbles delivering tactile scroll inertia, smooth rebound, new-message overshoot ripples, and strict non-overlap guards.
- **3-Stage Chat Choreography & Decelerating Auto-Scroll:** Smooth Welcome-to-Chat composer glides, staggered viewport message reveals, cross-fading titles, and quintic ease-out auto-scrolling that yields the instant you touch the mouse wheel.
- **Sentence-by-Sentence Smooth Streaming (`StreamFadeBuffer`):** No harsh terminal/typewriter text popping—incoming Gemini responses fade in smoothly sentence by sentence with zero markdown layout jitter.
- **Resilient Multi-Photo Engine (`media_loader.rs` + `attachment.rs`):** Multi-file picker, `Ctrl+V` clipboard paste, and drag-and-drop with an isolated per-photo state machine (`Queued -> Loading -> Ready | Failed`), automated native Rust HTTP fallback (`reqwest` + Windows SChannel TLS), exponential backoff auto-retry, deterministic grid layouts, and a native zoomable Lightbox.

---

## 🏗️ Architecture & Privacy 🛡️

### Hybrid Native UI + Headless WebView2
- **Native GPU Frontend (`eframe` / `egui` + `wgpu`):** Renders Material Design 3 dark/light themes, crisp Windows typography, collapsible sidebar, streaming markdown/syntax-highlighted code blocks, and native Lightbox at up to 144Hz+.
- **Headless WebView2 Bridge (`src/backend/webview_bridge.rs`):** Runs on a dedicated Windows STA thread inside an isolated profile. Stays hidden (`SW_HIDE`, `SetIsVisible(false)`) during normal use, opens only when Google sign-in is required, syncs cookies in memory only, and terminates cleanly via a Windows Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) leaving **zero orphan `msedgewebview2.exe` processes**.

### Isolated Local Storage
All runtime data stays strictly contained under `%LOCALAPPDATA%\gemini-desktop\`:

| Path | Purpose |
| :--- | :--- |
| `webview2\` | Isolated WebView2 user data folder |
| `cache\media\` | Hashed media cache (URLs/query params are never used as filenames) |
| `config\settings.json` | UI & `LumaVeil` preferences |
| `history\conversations.json` | Local conversation index cache |
| `logs\` | Optional scrubbed diagnostics (`GEMINI_DESKTOP_DEBUG=1`), sanitized via `src/utils/privacy.rs` |

---

## 📦 Installation

1. Download the latest `GeminiInRust-v*.zip` from the [**Releases**](https://github.com/MICA-IR/GeminiInRust/releases/latest) page.
2. Extract `gemini-desktop.exe` and `WebView2Loader.dll` into the same folder.
3. Run `gemini-desktop.exe` and sign in to your Google account when prompted.

> **Security & False-Positive Note:** Because this is a free, open-source, unsigned Rust binary, Windows SmartScreen or Microsoft Defender may occasionally flag it with a generic ML heuristic (`Wacatac.B!ml`). Every release includes a verified **SHA256 checksum** and a **VirusTotal report**—or you can inspect the code and compile it yourself below.

---

## 🛠️ Build from Source

Requires the [Rust toolchain](https://rustup.rs/) on Windows 10/11 (with WebView2 Runtime, pre-installed on Windows 11).

```powershell
git clone [https://github.com/MICA-IR/GeminiInRust.git](https://github.com/MICA-IR/GeminiInRust.git)
cd GeminiInRust

# Verify & test
cargo check --all-targets
cargo clippy --all-targets -- -D warnings
cargo test

# Build optimized release binary
cargo build --release
.\target\release\gemini-desktop.exe
