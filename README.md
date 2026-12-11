<div align="center">

# Stalker Pulse

**A fast, modern, open-source IPTV desktop client built with Tauri v2, Rust, and Svelte 5.**

[![Latest Release](https://img.shields.io/github/v/release/MalekLangar/stalker-pulse?style=flat-square&color=blue)](https://github.com/MalekLangar/stalker-pulse/releases/latest)
[![Platform](https://img.shields.io/badge/platform-Windows%20x64-0078D6?style=flat-square&logo=windows)](https://github.com/MalekLangar/stalker-pulse/releases/latest)
[![Built with Tauri v2](https://img.shields.io/badge/Tauri-v2-24C8D8?style=flat-square&logo=tauri)](https://v2.tauri.app/)
[![Svelte 5](https://img.shields.io/badge/Svelte-5-FF3E00?style=flat-square&logo=svelte)](https://svelte.dev/)
[![Rust](https://img.shields.io/badge/Rust-Backend-000000?style=flat-square&logo=rust)](https://www.rust-lang.org/)

</div>

---

## Overview

**Stalker Pulse** is a lightweight, zero-paywall desktop IPTV player designed for speed, reliability, and power-user control. Powered by a local Rust stream relay and a reactive Svelte 5 interface, it seamlessly connects to **Stalker / Ministra portals**, **Xtream Codes APIs**, and **M3U / M3U8 playlists** while offloading video decoding to hardware-accelerated external players like **VLC** and **mpv**.

---

## Features

### Multi-Source & Content Browsing
* **Multi-Provider Support:** Add, manage, and switch effortlessly between **Stalker / Ministra** portals (MAC authentication), **Xtream Codes API** accounts, and remote or local **M3U / M3U8** playlists.
* **Live TV, VOD & Series:** Browse categorized live channels, movies, and multi-season TV series with instant search and filtering.
* **EPG & Catch-Up / TV Archive:** View live Electronic Program Guide schedules and replay previously aired programs directly from the guide on supported Stalker and Xtream channels.

### Playback, DVR & Progress Tracking
* **Local Rust Stream Relay:** Proxies streams locally over `127.0.0.1` to inject required portal authentication headers, cookies, and tokens transparently for external players.
* **External Player Integration:** Launch streams with one click in **VLC** or **mpv** for smooth hardware-accelerated playback.
* **One-Click DVR Recording:** Record live TV broadcasts directly to `.ts` files through the Rust relay with a live duration timer, real-time file size counter, and a built-in **Recordings Manager**.
* **Continue Watching & Episode Tracking:** Automatically track playback progress on VOD movies and Series episodes, display watched badges, and jump straight to the next episode.

### Organization, Diagnostics & Updates
* **Favorites, Category Manager & Parental PIN:** Pin favorite channels, movies, and shows; hide or reorder cluttered categories; and lock restricted categories behind a 4-digit PIN.
* **Portal Health & Account Drawer:** Inspect subscription expiration dates, active/max connection limits, and run a one-click connection and player diagnostic check.
* **In-App Auto-Updater:** Check for, download, and install cryptographically signed updates directly inside the application.

---

## Installation

### 1. Download Stalker Pulse
1. Go to the [Releases](https://github.com/MalekLangar/stalker-iptv-player/releases) page.
2. Under the latest version, download the Windows installer (`StalkerPulse_1.1.0_x64_en-US.msi`).
3. Run the `.msi` installer to install Stalker Pulse.

> **Windows SmartScreen Notice:** Because this open-source release is not signed with a commercial EV code-signing certificate, Windows SmartScreen may display an *"Unknown publisher"* prompt. Click **More info → Run anyway** to proceed.

### 2. Install an External Media Player
Stalker Pulse uses external desktop players for reliable codec and hardware decoding support. Ensure at least one of the following is installed:
* [VLC Media Player](https://www.videolan.org/) *(Recommended)*
* [mpv](https://mpv.io/)

---

## Architecture

```text
┌─────────────────────┐      Tauri IPC       ┌───────────────────────────────┐
│   Svelte 5 Frontend │ ◄──────────────────► │        Rust Core Backend      │
│  (UI, EPG, State)   │                      │  • Stalker / Xtream / M3U API │
└─────────────────────┘                      │  • Local HTTP Relay (127.0.0.1)│
                                             │  • DVR .ts Stream Writer      │
                                             └──────────────┬────────────────┘
                                                            │ Local Stream URL
                                                            ▼
                                             ┌───────────────────────────────┐
                                             │      VLC / mpv Player         │
                                             └───────────────────────────────┘
```

* **Frontend (`src/`):** Svelte 5 + TypeScript for responsive navigation, EPG rendering, category management, and watch history.
* **Backend (`src-tauri/`):** Rust + Tauri v2 handling portal handshakes, token renewal, local stream proxying, DVR file writing, and native OS integration.

---

## Building from Source

### Prerequisites
* [Node.js](https://nodejs.org/) (v18 or newer)
* [Rust](https://www.rust-lang.org/tools/install) (latest stable toolchain)
* [Tauri v2 Windows Prerequisites](https://v2.tauri.app/start/prerequisites/) (Microsoft C++ Build Tools & WebView2)

### Development & Production Build
```bash
# Clone the repository
git clone [https://github.com/MalekLangar/stalker-pulse.git](https://github.com/MalekLangar/stalker-pulse.git)
cd stalker-pulse

# Install frontend dependencies
npm install

# Run in development mode
npm run tauri dev

# Build production Windows .msi installer
npm run tauri build
```

The compiled installer is generated at `src-tauri/target/release/bundle/msi/`.

---

## Roadmap

* [ ] **Multi-View / Sports Wall:** Tile 2 to 4 simultaneous borderless VLC/`mpv` windows in a grid.
* [ ] **Scheduled EPG Recordings & `.mp4` Remux:** Schedule future recordings from the EPG with optional `ffmpeg` remuxing.
* [ ] **Stream Watchdog & Failover:** Automatic stream freeze recovery and backup channel switching.
* [ ] **Global Command Palette (`Ctrl+K`):** Unified fuzzy search across Live TV, VOD, Series, and EPG schedules across all sources.
* [ ] **TMDB Enrichment & Subtitles:** Automatic movie/series metadata, trailers, and `.srt` subtitle loading.
* [ ] **Encrypted Configuration Backup:** Portable export/import of portals, favorites, categories, and settings.

---

## Disclaimer

**Bring Your Own Content (BYOC):** Stalker Pulse is strictly a standalone media player client. It does **not** provide, host, sell, or promote any IPTV subscriptions, streams, playlists, or portal credentials. Users are solely responsible for ensuring they have the legal right to access any content they load into the application.

## License

Copyright © 2026 **Malek Langar**. All rights reserved.

Stalker Pulse is **free for private, personal, non-commercial use only**. Commercial use, redistribution, rebranding, or monetization of this software or its source code is strictly prohibited without a commercial license from the author. See the [LICENSE](LICENSE) file for full terms.
