# Stalker Pulse

A lightweight, **100% free and open-source** desktop IPTV client built for **Stalker** and **Ministra** middleware portals. Engineered with **Tauri v2**, **Rust**, and **Svelte 5**, Stalker Pulse delivers native desktop performance and an ultra-low memory footprint with zero paywalls, subscriptions, or ads.

![Tauri v2](https://img.shields.io/badge/Tauri-v2-24C8D8?logo=tauri&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-Backend-000000?logo=rust&logoColor=white)
![Svelte 5](https://img.shields.io/badge/Svelte-5-FF3E00?logo=svelte&logoColor=white)
![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)

---

## Features

- **100% Free & Zero Paywalls:** Every feature is permanently unlocked—no pro tiers, license keys, or hidden limits.
- **Ultra-Low RAM Footprint:** Built on Rust and your OS's native WebView rather than bloated Chromium/Electron wrappers.
- **Complete Stalker / Ministra Support:** Handles full STB `handshake`, `get_profile` device registration, MAC authentication, and single-use stream token resolution.
- **Live TV, VOD & Series:** Browse categories, full series seasons, and episode lists with fast search across all media types.
- **Electronic Program Guide (EPG):** View channel schedules and program details cleanly.
- **Reliable External Playback (VLC & `mpv`):** Includes a built-in `127.0.0.1` header-injecting Rust stream relay so external players receive proper MAG headers and HLS segment rewrites without dropping connections.
- **Multi-Portal Management:** Save, switch, and manage multiple portal profiles locally.

---

## Installation

### Download Pre-Built Installers
1. Go to the [**Releases**](https://github.com/MalekLangar/stalker-pulse/releases) page.
2. Download the installer for your operating system:
   - **Windows:** `.msi` or `-setup.exe`
   - **macOS:** `.dmg`
   - **Linux:** `.AppImage` or `.deb`
3. Install [**VLC**](https://www.videolan.org/) or [**mpv**](https://mpv.io/) on your system for external stream playback.

---

## Development & Building from Source

### Prerequisites
- [Node.js](https://nodejs.org/) (v18 or newer)
- [Rust & Cargo](https://rustup.rs/)
- Platform prerequisites for [Tauri v2](https://v2.tauri.app/start/prerequisites/)

### Run in Development Mode
```bash
git clone [https://github.com/](https://github.com/)MalekLangar/stalker-pulse.git
cd stalker-pulse
npm install
npm run tauri dev
