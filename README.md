<div align="center">

# Stalker Pulse

**A fast, modern desktop IPTV client built with Tauri v2, Rust, and Svelte 5.**

[![Latest Release](https://img.shields.io/github/v/release/MalekLangar/stalker-iptv-player?style=flat-square&color=blue)](https://github.com/MalekLangar/stalker-iptv-player/releases/latest)
[![Platform](https://img.shields.io/badge/platform-Windows%20x64-0078D6?style=flat-square&logo=windows)](https://github.com/MalekLangar/stalker-iptv-player/releases/latest)
![Microsoft Store](https://img.shields.io/badge/Microsoft%20Store-Available-00A4EF?style=flat-square)
[![Built with Tauri v2](https://img.shields.io/badge/Tauri-v2-24C8D8?style=flat-square&logo=tauri)](https://v2.tauri.app/)
[![Svelte 5](https://img.shields.io/badge/Svelte-5-FF3E00?style=flat-square&logo=svelte)](https://svelte.dev/)
[![Rust](https://img.shields.io/badge/Rust-Backend-000000?style=flat-square&logo=rust)](https://www.rust-lang.org/)

</div>

---

## Overview

**Stalker Pulse** is a lightweight desktop IPTV player designed for speed, stream resilience, and power-user control. Powered by a local Rust stream relay, an embedded hardware-accelerated `libmpv` playback engine, and a reactive Svelte 5 interface, it connects seamlessly to **Stalker / Ministra portals**, **Xtream Codes APIs**, and **M3U / M3U8 playlists**—with offline VOD/Series downloads and one-click external **VLC** or **mpv** support.

---

## What's New in v1.2.1

- **Security Hardening:** Completed a 10-point security audit and applied targeted security remediations across the application.
- **Microsoft Store Distribution:** Stalker Pulse is now available on the Microsoft Store as a packaged `.msix` app with no Windows SmartScreen warnings.
- **Signed Release Pipeline:** Freshly signed Windows updater artifacts (`1.2.1`) and manifest (`latest.json`) for standalone GitHub installations.

---

## Features

### Multi-Source & Content Browsing
- **Multi-Provider Support:** Add, manage, and switch effortlessly between **Stalker / Ministra** portals (MAC authentication), **Xtream Codes API** accounts, and remote or local **M3U / M3U8** playlists.
- **Live TV, VOD & Series:** Browse categorized live channels, movies, and multi-season TV series with instant search and filtering.
- **EPG, Time-Shift & Catch-Up:** View live Electronic Program Guide schedules, adjust per-portal EPG time offsets (`-12h` to `+12h`), and replay previously aired programs directly from the guide on supported Stalker and Xtream channels.

### Native Playback, Resilience & Offline Downloads
- **Embedded `libmpv` Engine:** Hardware-accelerated video decoding (`D3D11VA`) rendered natively inside the main window with overlay transport controls, audio/subtitle track switching, external `.srt` subtitle loading, and automatic fallback to HTML5 or external **VLC** / **mpv**.
- **Stream Watchdog & Auto-Failover:** Automatic stream socket reconnection with exponential backoff, instant recovery when network connectivity returns, and a non-intrusive reconnecting overlay.
- **Offline VOD & Whole-Season Download Manager:** Download movies and full TV seasons for offline playback with a strict 1-at-a-time sequential queue (`Semaphore(1)`) that pauses automatically during active playback to protect single-connection IPTV accounts. Includes just-in-time Stalker token resolution, `.part` file `Range` resume, and batch **Pause All**, **Resume All**, and **Cancel Remaining** controls.
- **Local Rust Stream Relay:** Proxies streams locally over `127.0.0.1` to inject required portal authentication headers, MAC cookies, and tokens transparently.
- **One-Click DVR Recording:** Record live TV broadcasts directly to `.ts` files through the Rust relay with a live duration timer, real-time file size counter, and a built-in **Recordings & Downloads Manager**.
- **Continue Watching & Episode Tracking:** Automatically track playback progress on VOD movies and Series episodes, display watched badges, and resume directly from your saved timestamp.

### Security, Organization & Diagnostics
- **Hardened Security Baseline:** Audited and remediated across 10 targeted security checks.
- **Favorites, Category Manager & Parental PIN:** Pin favorite channels, movies, and shows; hide or reorder cluttered categories; and lock restricted categories behind a 4-digit PIN.
- **Portal Health & Account Drawer:** Inspect real subscription expiration dates, active/max connection limits, and run a one-click connection and player diagnostic check.
- **Cryptographically Signed Auto-Updater:** Standalone GitHub builds check for, download, and install signed updates directly inside the application.

---

## Installation

Choose **one** distribution channel below. Both include the full app, but they update independently.

### Option 1: Microsoft Store *(Recommended)*
- Open the **Microsoft Store** on Windows and search for **StalkerPulse IPTV**.
- Installs as a signed `.msix` package with **no SmartScreen warnings**.
- Updates are delivered automatically through the Microsoft Store (separate from the GitHub in-app updater).

### Option 2: GitHub Releases *(Standalone Installer)*
1. Go to the [Latest Release](https://github.com/MalekLangar/stalker-iptv-player/releases/latest) page.
2. Download the Windows installer (`StalkerPulse.IPTV_1.2.1_x64-setup.exe` or `.msi`) under **Assets**.
3. Run the installer to install or manually upgrade Stalker Pulse.

> **Windows SmartScreen Notice:** Because the standalone GitHub release is not signed with a commercial EV code-signing certificate, Windows SmartScreen may display an *"Unknown publisher"* prompt. Click **More info → Run anyway** to proceed.

### External Media Players *(Optional)*
Stalker Pulse includes a built-in hardware-accelerated `libmpv` player out of the box, and also supports launching streams in external desktop players if preferred:
- [VLC Media Player](https://www.videolan.org/)
- [mpv](https://mpv.io/)

---

## Architecture

- **Frontend (`src/`):** Svelte 5 + TypeScript handling responsive navigation, EPG rendering, category management, download queues, and watch history.
- **Core Backend (`src-tauri/`):** Rust + Tauri v2 managing portal handshakes, just-in-time token renewal, the `127.0.0.1` HTTP stream relay, `.ts` DVR recording, and the single-connection sequential download worker.
- **Playback Pipeline:** Borderless Win32 child surface running native `libmpv-2.dll` (`D3D11VA`) with WebView2 overlay controls and seamless fallback to HTML5 or external VLC/mpv.

---

## Building from Source

### Prerequisites
- [Node.js](https://nodejs.org/) (v20 or newer)
- [Rust](https://www.rust-lang.org/tools/install) (latest stable MSVC toolchain)
- [Tauri v2 Windows Prerequisites](https://v2.tauri.app/start/prerequisites/) (Microsoft C++ Build Tools & WebView2)
- **`libmpv-2.dll` (Windows x64):** Download the latest Windows x64 dev archive (`mpv-dev-x86_64-*.7z`) from [shinchiro/mpv-winbuild-cmake](https://github.com/shinchiro/mpv-winbuild-cmake/releases) and place `libmpv-2.dll` inside `src-tauri/` *(excluded from Git via `.gitignore`)*.

### Development & Production Build
```bash
# Clone the repository
git clone [https://github.com/MalekLangar/stalker-iptv-player.git](https://github.com/MalekLangar/stalker-iptv-player.git)
cd stalker-iptv-player

# Install frontend dependencies
npm install

# Run in development mode
npm run tauri dev

# Build production Windows installers (.exe and .msi)
npm run tauri build
```

Compiled installers are generated inside `src-tauri/target/release/bundle/`.

> **Note on Signed Builds:** Production builds with updater artifact signing enabled require `TAURI_SIGNING_PRIVATE_KEY` (and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` if encrypted) set in your terminal environment. For local personal builds, disable `bundle.createUpdaterArtifacts` in `src-tauri/tauri.conf.json`.

---

## Roadmap

- [x] **Embedded `libmpv` Built-In Player:** Native, hardware-accelerated video playback rendered directly inside the main window via `libmpv` with overlay controls and `.srt` subtitle support.
- [x] **Stream Watchdog & Auto-Failover:** Automatic stream freeze recovery and exponential-backoff reconnection.
- [x] **Offline VOD & Whole-Season Download Manager:** Sequential, connection-safe movie and season downloads with `.part` resume and batch queue controls.
- [x] **10-Point Security Audit & Hardening:** Completed security review and remediation pass shipped in `v1.2.1`.
- [x] **Microsoft Store (`.msix`) Release:** Published on the Microsoft Store with zero SmartScreen warnings.
- [ ] **Windows Package Manager (`winget`) Release:** Official `winget` manifest support.
- [ ] **Scheduled EPG Recordings & `.mp4` Remux:** Schedule future recordings from the EPG with optional `ffmpeg` remuxing.
- [ ] **Global Command Palette (`Ctrl+K`):** Unified fuzzy search across Live TV, VOD, Series, EPG schedules, and quick actions.
- [ ] **Multi-View / Sports Wall:** Tile 2 to 4 simultaneous streams in a grid.
- [ ] **TMDB Enrichment & Encrypted Configuration Backup:** Automatic movie/series metadata and portable export/import of portals, favorites, categories, and settings.

---

## Disclaimer

**Bring Your Own Content (BYOC):** Stalker Pulse is strictly a standalone media player client. It does **not** provide, host, sell, or promote any IPTV subscriptions, streams, playlists, or portal credentials. Users are solely responsible for ensuring they have the legal right to access any content they load into the application.

## License

Copyright © 2026 **Malek Langar**. All rights reserved.

Stalker Pulse is **free for private, personal, non-commercial use only**. Commercial use, redistribution, rebranding, or monetization of this software or its source code is strictly prohibited without a commercial license from the author. See the [LICENSE](LICENSE) file for full terms.

---

## Privacy Policy — StalkerPulse IPTV

**Last updated:** December 2026

StalkerPulse IPTV is designed with privacy in mind. All portal credentials, playlists, favorites, watch history, offline downloads, and DVR recordings are stored locally on your device and are never transmitted to the developer.

### Data Collection
- **Personal Information:** StalkerPulse IPTV does not collect, store, or share your name, email address, IP address, or IPTV portal credentials.
- **Streaming Connections:** Your device connects directly to the IPTV servers you configure.
- **Third-Party Advertising:** If banner advertisements are displayed, third-party ad providers may process basic non-personal technical data (such as device type, approximate region, and ad impressions) in accordance with their respective privacy policies.

### Contact
For privacy questions, open an issue at https://github.com/MalekLangar/stalker-iptv-player/issues.
