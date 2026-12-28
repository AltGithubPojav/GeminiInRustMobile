# ✨ GeminiInRust

<img width="2688" height="1512" alt="GeminiInRust" src="https://github.com/user-attachments/assets/cdc5d322-b5bd-4a33-ab29-74aa6e942ed7" />

A fast, lightweight, privacy-focused **Google Gemini** desktop client for Windows, built with **Rust** and **WebView2**.

[![Release](https://img.shields.io/github/v/release/MICA-IR/GeminiInRust?style=flat-square)](https://github.com/MICA-IR/GeminiInRust/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg?style=flat-square)](LICENSE)
[![Platform](https://img.shields.io/badge/Platform-Windows%20x64-0078D6?style=flat-square)](https://github.com/MICA-IR/GeminiInRust/releases)
[![VirusTotal](https://img.shields.io/badge/VirusTotal-Scan_Report-394EFF?style=flat-square&logo=virustotal&logoColor=white)]([https://www.virustotal.com/gui/file/dd25b9dd58c9c09dab1bfae202e0ec056f01bc69664b364bde2adae71815ee04](https://www.virustotal.com/gui/file/cbbd4d4d60efa832722852456d41e7c40fa586c9d9968e22eef695715ff8a578))

---

## 🔒 Why GeminiInRust?

Most desktop AI wrappers ship a bloated Electron bundle that eats hundreds of megabytes of RAM and leaves unencrypted session files on disk. **GeminiInRust** is engineered from the ground up in Rust for minimal overhead and strict privacy:

- **DPAPI-Encrypted Local Storage:** Chat history (`conversations.bin`) is encrypted at rest using Windows DPAPI tied to your local user account.
- **RAM-Only Cookie Vault:** Session cookies live strictly in memory and are wiped with `zeroize` on exit.
- **Zero Disk Trace Mode:** Optional mode to prevent local history and cache writes.
- **Capture Protection:** Uses `WDA_EXCLUDEFROMCAPTURE` to shield your chats from unwanted screen capture.
- **Hardened WebView2:** Strict TLS 1.2+ HTTPS enforcement, IPC origin validation, and stripped browser telemetry.

## 📊 Memory Footprint (Official vs. Unofficial)

Task Manager comparison running side-by-side under the same workload:

### 🔴 Official Gemini Desktop Client (`Gemini.exe`)
*Uses ~650 MB RAM and 5.3% CPU:*

<img width="1071" height="50" alt="Official Gemini Client Task Manager" src="https://github.com/user-attachments/assets/58123e5c-7f30-4ccd-a532-491a62d59a55" />

### 🟢 My Unofficial Gemini Client — GeminiInRust (`gemini-desktop.exe`)
*Uses ~335 MB RAM and 0% CPU (~48% less memory):*

<img width="1092" height="33" alt="GeminiInRust Unofficial Client Task Manager" src="https://github.com/user-attachments/assets/bf7d3a9d-35a0-4280-be93-3ddefc33d1d3" />

## ⚡ Key Features

- **Global Hotkey (`Alt+Space`):** Summon or hide Gemini from anywhere on Windows and jump straight into the composer. Includes automatic conflict detection and protection against Windows reserved shortcuts.
- **Multi-Language Support:** Instant live switching between **English**, **Turkish (Türkçe)**, and **Russian (Русский)** with automatic Windows locale detection.
- **System Tray Integration:** Stays quietly in the background with quick tray controls.
- **Lightweight Native UI:** Fast startup, low memory footprint, and zero Electron bloat.

## 📥 Download & Run

1. Go to the [**Releases**](https://github.com/MICA-IR/GeminiInRust/releases) page.
2. Download `gemini-desktop-windows-x64.zip` (verify with `SHA256SUMS.txt` or inspect the [VirusTotal Scan Report](https://www.virustotal.com/gui/file/dd25b9dd58c9c09dab1bfae202e0ec056f01bc69664b364bde2adae71815ee04)).
3. Extract the archive and run `gemini-desktop.exe`.

> **Requirement:** Windows 10/11 (64-bit) with [Microsoft Edge WebView2 Runtime](https://developer.microsoft.com/en-us/microsoft-edge/webview2/) (pre-installed on most modern Windows systems).

## 🛠️ Build from Source

```bash
git clone https://github.com/MICA-IR/GeminiInRust.git
cd GeminiInRust
cargo build --release
```

---

*Built with assistance from Google Gemini & Antigravity.*
