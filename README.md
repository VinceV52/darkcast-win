# Darkcast

An ultra-lightweight, native Windows command palette and productivity launcher built in Rust (`eframe`/`egui` + Win32/WinRT).

Designed for speed, zero Electron bloat, and a strict **under-50 MB RAM** footprint (typically ~16–43 MB idle) with an **always-off-by-default** modular architecture—disabled modules are never instantiated, register zero hotkeys, and consume **0 MB of RAM**.

Before you ask, yes this was made with AI assistance to accelerate coding. It is open source so fork it, audit it, do what you want it with it, I just had a specific need and was tired of Raycast, PowerToys Run and Command Palette for being bloated, sluggish and/or paid apps.

<!-- Add your screenshot or GIF here -->
<!-- ![Darkcast Screenshot](assets/screenshot.png) -->

---

## Core Features

- **Native & Lightweight:** Single self-contained Rust binary with aggressive working-set trimming (`SetProcessWorkingSetSize`) and `DWMWA_CLOAK` wake handling for zero screen flash.
- **Neo-Glass UI:** Clean dark obsidian-and-crimson aesthetic with a smooth entrance animation and in-palette Settings (`Ctrl + ,`).
- **Smart App & Game Indexing:** Indexes Start Menu `.lnk` apps (with arrow-free resolved icons), Steam/Epic `.url` game shortcuts, and custom portable/extract-and-run game folders.
- **Aliases:** Create instant shortcuts for apps, folders, or URLs—automatically pulling the target app's real icon.
- **`/commands` Router:** Press `/` for Tab-completable system commands (`/settings`, `/modules`, `/reload`, `/quit`) and active module commands.

---

## Modular Utilities (Zero RAM When Disabled)

Every module below can be toggled on or off in **Settings → Modules**. Toggling a module off immediately unregisters its hotkeys, shuts down any listeners, and drops it from memory.

### Productivity & Clipboard
- **Inline Calculator & Smart Converter:** Passive math evaluation plus offline unit conversions (`75f to c`, `2.5gb to mb`, `6ft to cm`) and timezone math (`3pm est to cst`).
- **Clipboard History (`/cb`):** Lightweight local clipboard manager with instant search and paste.
- **Emoji Picker (`/emoji`, `Alt + Shift + E`):** Offline fuzzy-search emoji picker using native Windows Segoe UI Emoji rendering with optional auto-paste on `Enter`.
- **Web Search Bangs (`!g`, `!yt`, `!gh`, `!w`, `!ddg`, `!r`):** Direct browser search shortcuts with customizable triggers in `config.toml`.
- **Text Snippets (`/snip`):** Store, fuzzy-search, and copy reusable text blocks, templates, and commands.

### Screen Capture Suite (ShareX-Lite)
- **Region Screenshot (`/ss`, `Alt + Shift + S`):** Freeze-frame selection overlay with customizable save folder, hotkey, and PNG/JPG/WebP output—saves to disk and copies to clipboard.
- **Color Picker (`/color`, `Alt + Shift + C`):** Magnifying pixel loupe with one-click Hex, RGB, or HSL clipboard copy.
- **Native Windows OCR (`/ocr`, `Alt + Shift + O`):** Offline screen-region text extraction powered by Windows' built-in WinRT `OcrEngine` (zero bundled models).

### Native Win32 System Control
- **Instant Process Killer (`/kill`):** On-demand running process list sorted by RAM usage with one-keystroke termination and a built-in critical Windows process safety filter.
- **Audio Device Switcher (`/audio`):** Switch default Windows playback endpoints directly from the palette via Windows Core Audio.

---

## Installation

Download the latest release from the [**Releases**](https://github.com/VinceV52/darkcast-win/releases) page:

1. **Per-User Installer (Recommended):** Run `Darkcast-Setup-v1.3.0.exe` to install cleanly to `%LOCALAPPDATA%\Programs\Darkcast` with no Admin/UAC prompt, optional Windows startup, and clean uninstallation via Windows Installed Apps.
2. **Portable Executable:** Download `Darkcast.exe` and run it from anywhere—no installation required. Configuration is stored automatically in `%APPDATA%\Darkcast\config.toml`.

---

## Building from Source

### Prerequisites
- Windows 10/11
- [Rust toolchain](https://rustup.rs/) (MSVC target)
- *(Optional)* [Inno Setup 6](https://jrsoftware.org/isinfo.php) if building the installer

### Compile the Binary
```powershell
git clone [https://github.com/VinceV52/darkcast-win.git](https://github.com/VinceV52/darkcast-win.git)
cd darkcast-win
cargo build --release
```
## Credits & Inspiration

Inspired by the minimalist UX and anti-bloat philosophy of macOS's [Tinycast](https://tinycast.dev).
UX and anti-bloat philosophy inspired by macOS's [Tinycast](https://tinycast.dev).

## License

`tinycast-win` is free software licensed under the **GNU Affero General Public License v3.0 (AGPL-3.0-only)**. See [LICENSE](LICENSE) for the full license text.
Darkcast is free software licensed under the **GNU Affero General Public License v3.0 (AGPL-3.0-only)**. See [LICENSE](LICENSE) for the full license text.
