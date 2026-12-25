# tinycast-win

An ultra-lightweight, native Windows command palette launcher written in Rust. Designed for instant keyboard-driven launching with **~45 MB idle RAM**, **0% idle CPU**, **<50 ms wake time**, and **zero Electron, WebView, telemetry, or AI bloat**.

## Preview

<!-- Replace with a screenshot or short demo GIF before tagging v1.0.0 -->
> _Screenshot / GIF preview coming soon._

## Key Features

- **Neo-Glass UI & Water-Drop Entrance:** Borderless smoked-obsidian rounded stadium search pill with subtle crimson accents and a fluid two-phase top-of-screen water-drop entrance animation. Opens compact (search bar only) and smoothly expands results downward only when you type.
- **Arrow-Free App & Game Indexing:** Asynchronously indexes Start Menu applications (`.lnk`), game launcher shortcuts (`.url` for Steam, Epic, Ubisoft, Battle.net, GOG, itch.io, etc.), custom portable scan folders (depth-2 `.exe` walking), and opt-in `PATH` executables—automatically filtering uninstallers and system service clutter and rendering crisp, shortcut-arrow-free Windows icons.
- **Custom Aliases & Quick Context Actions:** Create aliases for URLs, local folders, files, or apps (`keyword` → target) with real target logos. Right-click any search result to **Add Alias...** or **Hide from Search**.
- **Inline Calculator (`[modules.calculator]`):** Offline math, percentage, base, and unit evaluation powered by `fend-core` (timeout-guarded). Works passively in the search bar (e.g., `145 * 1.08`, `10 km to miles`) or explicitly via `/calc <expr>`; press `Enter` to copy and hide.
- **Clipboard History (`[modules.clipboard]`):** Passive Win32 `AddClipboardFormatListener` background watcher (zero polling) with optional local SQLite persistence (`%APPDATA%\tinycast-win\clipboard.db`). Searchable via `/cb`, `cb `, or a dedicated global hotkey (`Alt + Shift + V`).
- **`/commands` Router & Pluggable Modules:** Type `/` to enter Command Mode (`/settings`, `/modules`, `/aliases`, `/hotkeys`, `/reload`, `/quit`, plus enabled module commands). Modules implement `LauncherModule` with explicit `on_enable()` / `on_disable()` hooks so disabled modules spawn zero threads and allocate zero resources.
- **In-Palette Settings (`Ctrl + ,`):** Configure **Start at Login** (clean HKCU Run key, zero UAC), subtitle density, custom scan folders, hidden apps, aliases, live Win32 global hotkey recording, and module toggles directly inside the palette—auto-saved to `%APPDATA%\tinycast-win\config.toml`.

## Keyboard Shortcuts & Commands

| Input / Shortcut | Action |
| --- | --- |
| `Alt + Space` | Toggle command palette (configurable) |
| `Alt + Shift + V` | Open Clipboard History directly (configurable) |
| `Ctrl + ,` | Open in-palette Settings |
| `Up` / `Down` or `Ctrl + P` / `Ctrl + N` | Navigate results |
| `Enter` | Launch app/alias, copy calculation, or restore clipboard item |
| `Right-Click` on an app row | Add Alias or Hide from Search |
| `Esc` | Exit Settings / Command Mode, or hide palette to system tray |
| `/` | Open Command Mode (`/settings`, `/modules`, `/aliases`, `/hotkeys`, `/reload`, `/quit`, `/calc`, `/cb`) |

## Building from Source

Requires Windows 10/11 and Rust (`1.85+`, Edition 2024) with the MSVC toolchain:

```powershell
git clone https://github.com/YOUR_USERNAME/tinycast-win.git
cd tinycast-win
cargo build --release
```

The standalone release binary is written to:

```text
target\release\tinycast-win.exe
```

On first launch, `tinycast-win` starts silently in the Windows system tray and generates its default configuration at `%APPDATA%\tinycast-win\config.toml`.

## Credits & Inspiration

Inspired by the minimalist UX and anti-bloat philosophy of macOS's [Tinycast](https://tinycast.dev).

## License

`tinycast-win` is free software licensed under the **GNU Affero General Public License v3.0 (AGPL-3.0-only)**. See [LICENSE](LICENSE) for the full license text.
