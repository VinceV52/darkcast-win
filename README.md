# Darkcast

An ultra-lightweight, native Windows command palette and productivity launcher built in Rust (`eframe`/`egui` + Win32/WinRT).

Designed for speed, **100% local privacy (zero telemetry, no accounts, no tracking)**, zero Electron bloat, and a strict **under-50 MB RAM** ceiling—trimming down to **~1.7 MB at true idle** (~7–22 MB active) with an **always-off-by-default** modular architecture. Disabled modules are never instantiated, register zero hotkeys, and consume **0 MB of RAM**.

Before you ask, yes this was made with AI assistance to accelerate coding. It is open source so fork it, audit it, do what you want with it—I just had a specific need and was tired of Raycast, PowerToys Run, and Command Palette for being bloated, sluggish, and/or paid apps.

<!-- Add your screenshot or GIF here -->
<!-- ![Darkcast Screenshot](assets/screenshot.png) -->

---

## Core Features

- **Native & Ultra-Lightweight:** Single self-contained Rust binary using `SetProcessWorkingSetSize` working-set trimming (~1.7 MB true idle), `DWMWA_CLOAK` zero-flicker wake handling, and a Win32 Named Mutex single-instance guard.
- **100% Local & Zero Telemetry:** No accounts, no cloud sync, no analytics, and zero background network calls. All config, frecency, and clipboard data stays strictly on your machine.
- **Neo-Glass Liquid UI:** Obsidian-and-crimson aesthetic with native Windows typography (**Segoe UI Variable** & **Cascadia Mono**), an organic droplet-to-bar wake animation (zero input lag), an optional startup animation, and a keyboard-navigable **Welcome Tour**.
- **Active-Monitor Spawning & Local Frecency:** Automatically spawns on whichever monitor your cursor is on (`MonitorFromPoint`), and learns your most-used apps and commands so they bubble to `#1` after 1–2 keystrokes.
- **Smart App & Game Indexing:** Indexes Start Menu `.lnk` apps (with arrow-free resolved icons), Steam/Epic `.url` game shortcuts, and custom portable/extract-and-run game folders.
- **Aliases:** Create instant shortcuts for apps, folders, or URLs—automatically pulling the target app's real icon.
- **Integrated Command Pills & Keyboard-First UX:** Type `/` or any module trigger (`/f`, `/calc`, `/cb`, `/kill`, `/ocr`) to lock into a sleek rounded command pill with dynamic footer shortcut hints, `"Copied!"` micro-feedback, and full keyboard navigation across **Settings (`Ctrl + ,`)**.

---

## Modular Utilities (Zero RAM When Disabled)

Every module below can be toggled on or off in **Settings → Modules**. Toggling a module off immediately unregisters its hotkeys, shuts down any listeners, and drops it from memory.

### Search, Productivity & Clipboard
- **Scoped File Search (`/f`):** Fast, on-demand local file search with `Open [Enter]`, `Reveal in Explorer [Ctrl + Enter]`, and `Copy Path [Ctrl + C]`.
- **Inline Calculator & Smart Converter (`/calc`):** Passive math evaluation, offline unit conversions (`75f to c`, `2.5gb to mb`, `6ft to cm`), and offline global timezone conversions across **195+ countries** with automatic DST (`9 pm cst to germany`, `5 am to uk`, `8 pm to singapore`, `time in japan`).
- **Clipboard History (`/cb`):** Lightweight local clipboard manager with instant search and paste.
- **Emoji Picker (`/emoji`, `Alt + Shift + E`):** Offline fuzzy-search emoji picker using native Windows Segoe UI Emoji rendering with optional auto-paste on `Enter`.
- **Web Search Bangs (`!g`, `!yt`, `!gh`, `!w`, `!ddg`, `!r`):** Direct browser search shortcuts with customizable triggers in `config.toml`.
- **Text Snippets (`/snip`):** Store, fuzzy-search, and copy reusable text blocks, templates, and commands.

### Screen Capture Suite (ShareX-Lite)
- **Region Screenshot (`/ss`, `Alt + Shift + S`):** Freeze-frame selection overlay with customizable save folder, hotkey, and PNG/JPG/WebP output—saves to disk and copies to clipboard.
- **Color Picker (`/color`, `Alt + Shift + C`):** Magnifying pixel loupe with one-click Hex, RGB, or HSL clipboard copy.
- **Native Windows OCR / Text Grab (`/ocr`, `Alt + Shift + O`):** Offline screen-region text extraction powered by Windows' built-in WinRT `OcrEngine` (zero bundled models).

### Native Win32 System Control
- **Instant Process Killer (`/kill`):** On-demand running process list sorted by RAM usage with one-keystroke termination and a built-in critical Windows process safety filter.
- **Audio Device Switcher (`/audio`):** Switch default Windows playback endpoints directly from the palette via Windows Core Audio.

---

## Installation

Download the latest release from the [**Releases**](https://github.com/VinceV52/darkcast-win/releases) page:

1. **Per-User Installer (Recommended):** Run `Darkcast-Setup-v1.4.0.exe` to install cleanly to `%LOCALAPPDATA%\Programs\Darkcast` with no Admin/UAC prompt, optional Windows startup, and clean uninstallation via Windows Installed Apps.
2. **Portable Executable:** Download `Darkcast.exe` and run it from anywhere—no installation required. Configuration is stored automatically in `%APPDATA%\Darkcast\config.toml`.

---

## Building from Source

### Prerequisites
- Windows 10/11
- [Rust toolchain](https://rustup.rs/) (MSVC target)
- *(Optional)* [Inno Setup 6](https://jrsoftware.org/isinfo.php) (6.7+ recommended for dark-mode installer styling)

### Compile the Binary
```powershell
git clone [https://github.com/VinceV52/darkcast-win.git](https://github.com/VinceV52/darkcast-win.git)
cd darkcast-win
cargo build --release```

Credits & Inspiration
UX and anti-bloat philosophy inspired by macOS's Tinycast.

License
Darkcast is free software licensed under the GNU Affero General Public License v3.0 (AGPL-3.0-only). See LICENSE for the full license text.
