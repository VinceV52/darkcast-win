# Darkcast 

An ultra-lightweight, native Windows command palette launcher written in Rust. Designed for instant keyboard-driven launching with **~45 MB idle RAM**, **0% idle CPU**, **<50 ms wake time**, and **zero Electron, WebView, telemetry, or AI bloat**.

Before you ask, yes this was made with AI assistance to accelerate coding. It is open source so fork it, audit it, do what you want it with it, I just had a specific need and was tired of Raycast, PowerToys Run and Command Palette for being bloated, sluggish and/or paid apps.

## Preview

<!-- Replace with a screenshot or short demo GIF -->
> _Screenshot / GIF preview coming soon._

## Key Features

- **Neo-Glass UI & Water-Drop Entrance:** Borderless smoked-obsidian rounded stadium search pill with subtle crimson accents and a fluid two-phase top-of-screen water-drop entrance animation. Opens compact (search bar only) and smoothly expands results downward only when you type.
- **Arrow-Free App & Game Indexing:** Asynchronously indexes Start Menu applications (`.lnk`), game launcher shortcuts (`.url` for Steam, Epic, Ubisoft, Battle.net, GOG, itch.io, etc.), custom portable scan folders (depth-2 `.exe` walking), and opt-in `PATH` executables—automatically filtering uninstallers and system service clutter and rendering crisp, shortcut-arrow-free Windows icons.
- **Custom Aliases & Quick Context Actions:** Create aliases for URLs, local folders, files, or apps (`keyword` → target) with real target logos. Right-click any search result to **Add Alias...** or **Hide from Search**.
- **Zero-RAM-When-Disabled Pluggable Modules:** Modules are registered via static descriptors and lazily constructed only when enabled. Disabling a module in Settings immediately runs `on_disable()`, drops the module instance (shutting down background threads/Win32 hooks/SQLite handles), saves `config.toml`, and trims the process working set via `SetProcessWorkingSetSize`.
- **Inline Calculator (`/calc`):** Offline math, percentage, base, and unit evaluation powered by `fend-core` (timeout-guarded). Works passively in the search bar (e.g., `145 * 1.08`, `10 km to miles`) or explicitly via `/calc <expr>`; press `Enter` to copy and hide.
- **Clipboard History (`/cb`):** Passive Win32 `AddClipboardFormatListener` background watcher (zero polling) with optional local SQLite persistence (`%APPDATA%\Darkcast\clipboard.db`). Searchable via `/cb`, `cb `, or a dedicated global hotkey (`Alt + Shift + V`).
- **`/commands` Router & `Tab` Autocomplete:** Type `/` to enter Command Mode (`/settings`, `/modules`, `/aliases`, `/hotkeys`, `/reload`, `/quit`, plus enabled module slash commands). Disabled modules never appear in Command Mode. Press `Tab` to autocomplete the highlighted command and `Enter` to run it.
- **In-Palette Settings (`Ctrl + ,`):** Configure **Start at Login** (clean `HKCU\...\Run\Darkcast` key, zero UAC), subtitle density, custom scan folders, hidden apps, aliases, live Win32 global hotkey recording, and module toggles directly inside the palette—auto-saved to `%APPDATA%\Darkcast\config.toml`.

## Keyboard Shortcuts & Commands

| Input / Shortcut | Action |
| --- | --- |
| `Alt + Space` | Toggle Darkcast palette (configurable) |
| `Alt + Shift + V` | Open Clipboard History directly when enabled (configurable) |
| `Ctrl + ,` | Open in-palette Settings |
| `Up` / `Down` or `Ctrl + P` / `Ctrl + N` | Navigate results |
| `Tab` (in `/` Command Mode) | Autocomplete the highlighted command |
| `Enter` | Run command, launch app/alias, copy calculation, or restore clipboard item |
| `Right-Click` on an app row | Add Alias or Hide from Search |
| `Esc` | Exit Settings or hide palette to system tray |
| `/` | Open Command Mode (`/settings`, `/modules`, `/aliases`, `/hotkeys`, `/reload`, `/quit`, `/calc`, `/cb`) |

## Building from Source

Requires Windows 10/11 and Rust (`1.85+`, Edition 2024) with the MSVC toolchain:

```powershell
git clone https://github.com/YOUR_USERNAME/darkcast.git
cd darkcast
cargo build --release
```

The standalone release binary is written to:

```text
target\release\Darkcast.exe
```

On first launch, Darkcast starts silently in the Windows system tray and stores its configuration at `%APPDATA%\Darkcast\config.toml` (automatically migrating any legacy `config.toml` and `HKCU\...\Run` entry if upgrading from v1.0.0).

## Credits & Inspiration

UX and anti-bloat philosophy inspired by macOS's [Tinycast](https://tinycast.dev).

## License

Darkcast is free software licensed under the **GNU Affero General Public License v3.0 (AGPL-3.0-only)**. See [LICENSE](LICENSE) for the full license text.
