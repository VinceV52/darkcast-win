use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use directories::{BaseDirs, UserDirs};
use serde::{Deserialize, Serialize};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN, VK_BACK, VK_DELETE,
    VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F2, VK_F3, VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9,
    VK_F10, VK_F11, VK_F12, VK_HOME, VK_INSERT, VK_LEFT, VK_NEXT, VK_OEM_1, VK_OEM_2, VK_OEM_3,
    VK_OEM_4, VK_OEM_5, VK_OEM_6, VK_OEM_7, VK_OEM_COMMA, VK_OEM_MINUS, VK_OEM_PERIOD, VK_OEM_PLUS,
    VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub general: GeneralConfig,
    pub launcher: LauncherConfig,
    pub modules: ModulesConfig,
    pub screenshot: ScreenshotConfig,
    pub color_picker: ColorPickerConfig,
    pub ocr: OcrConfig,
    pub emoji: EmojiConfig,
    pub bangs: BangsConfig,
    pub file_search: FileSearchConfig,
    pub snippets: Vec<SnippetEntry>,
    pub aliases: Vec<AliasEntry>,
    pub hidden_apps: Vec<String>,
    pub custom_scan_dirs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub hotkey: String,
    pub max_results: usize,
    pub window_width: f32,
    pub window_height: f32,
    pub start_at_login: bool,
    pub show_app_location: bool,
    pub startup_animation: bool,
    pub onboarding_completed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherConfig {
    pub index_start_menu: bool,
    pub index_path_executables: bool,
    pub exclude_uninstallers: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ModulesConfig {
    pub calculator: CalculatorConfig,
    pub clipboard: ClipboardConfig,
    /// Boolean enable/disable states for additional pluggable modules keyed by module id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, bool>,
}

impl ModulesConfig {
    pub fn is_enabled(&self, id: &str, default_enabled: bool) -> bool {
        match id {
            "calculator" => self.calculator.enabled,
            "clipboard" => self.clipboard.enabled,
            other => self.extra.get(other).copied().unwrap_or(default_enabled),
        }
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) {
        match id {
            "calculator" => self.calculator.enabled = enabled,
            "clipboard" => self.clipboard.enabled = enabled,
            other => {
                self.extra.insert(other.to_string(), enabled);
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CalculatorConfig {
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ClipboardConfig {
    pub enabled: bool,
    pub hotkey: String,
    pub prefix: String,
    pub max_entries: usize,
    pub persist_sqlite: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScreenshotFormat {
    #[default]
    Png,
    Jpg,
    Webp,
}

impl ScreenshotFormat {
    pub const ALL: [Self; 3] = [Self::Png, Self::Jpg, Self::Webp];

    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpg => "jpg",
            Self::Webp => "webp",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpg => "JPG",
            Self::Webp => "WebP",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScreenshotConfig {
    pub save_dir: String,
    pub format: ScreenshotFormat,
    pub hotkey: String,
}

impl ScreenshotConfig {
    pub fn default_save_dir() -> String {
        if let Some(user_dirs) = UserDirs::new()
            && let Some(pictures) = user_dirs.picture_dir()
        {
            return pictures.join("Darkcast").to_string_lossy().to_string();
        }
        Config::data_dir()
            .join("Screenshots")
            .to_string_lossy()
            .to_string()
    }
}

impl Default for ScreenshotConfig {
    fn default() -> Self {
        Self {
            save_dir: Self::default_save_dir(),
            format: ScreenshotFormat::Png,
            hotkey: "Alt+Shift+S".to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorFormat {
    #[default]
    Hex,
    Rgb,
    Hsl,
}

impl ColorFormat {
    pub const ALL: [Self; 3] = [Self::Hex, Self::Rgb, Self::Hsl];

    pub fn label(self) -> &'static str {
        match self {
            Self::Hex => "HEX",
            Self::Rgb => "RGB",
            Self::Hsl => "HSL",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColorPickerConfig {
    pub format: ColorFormat,
    pub hotkey: String,
}

impl Default for ColorPickerConfig {
    fn default() -> Self {
        Self {
            format: ColorFormat::Hex,
            hotkey: "Alt+Shift+C".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OcrConfig {
    pub hotkey: String,
}

impl Default for OcrConfig {
    fn default() -> Self {
        Self {
            hotkey: "Alt+Shift+O".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EmojiConfig {
    pub hotkey: String,
    pub auto_paste: bool,
}

impl Default for EmojiConfig {
    fn default() -> Self {
        Self {
            hotkey: "Alt+Shift+E".to_string(),
            auto_paste: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BangsConfig {
    /// Mapping of bang trigger (without leading `!`, e.g. `"yt"`) to URL template containing `{query}`.
    #[serde(flatten)]
    pub entries: BTreeMap<String, String>,
}

impl Default for BangsConfig {
    fn default() -> Self {
        let mut entries = BTreeMap::new();
        entries.insert(
            "g".to_string(),
            "https://www.google.com/search?q={query}".to_string(),
        );
        entries.insert(
            "yt".to_string(),
            "https://www.youtube.com/results?search_query={query}".to_string(),
        );
        entries.insert(
            "gh".to_string(),
            "https://github.com/search?q={query}".to_string(),
        );
        entries.insert(
            "w".to_string(),
            "https://en.wikipedia.org/w/index.php?search={query}".to_string(),
        );
        entries.insert(
            "ddg".to_string(),
            "https://duckduckgo.com/?q={query}".to_string(),
        );
        entries.insert(
            "r".to_string(),
            "https://www.reddit.com/search/?q={query}".to_string(),
        );
        Self { entries }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileSearchConfig {
    pub search_dirs: Vec<String>,
    pub excluded_dirs: Vec<String>,
    pub max_depth: usize,
    pub max_files: usize,
}

impl FileSearchConfig {
    pub const DEFAULT_EXCLUDED_DIRS: &'static [&'static str] = &[
        "node_modules",
        "target",
        ".git",
        "AppData",
        "$Recycle.Bin",
        ".venv",
        "dist",
        "build",
    ];
    pub const DEFAULT_MAX_DEPTH: usize = 4;
    pub const DEFAULT_MAX_FILES: usize = 15_000;

    /// Resolves the user's personal folders (`Desktop`, `Documents`, `Downloads`, `Pictures`)
    /// dynamically via `directories::UserDirs` (never hardcoded).
    pub fn default_search_dirs() -> Vec<String> {
        let mut dirs = Vec::with_capacity(4);
        if let Some(user_dirs) = UserDirs::new() {
            for candidate in [
                user_dirs.desktop_dir(),
                user_dirs.document_dir(),
                user_dirs.download_dir(),
                user_dirs.picture_dir(),
            ]
            .into_iter()
            .flatten()
            {
                let s = candidate.to_string_lossy().to_string();
                if !s.is_empty() && !dirs.iter().any(|d: &String| d.eq_ignore_ascii_case(&s)) {
                    dirs.push(s);
                }
            }
        }
        dirs
    }

    pub fn add_search_dir(&mut self, raw_dir: &str) -> Result<(), String> {
        let cleaned = raw_dir.trim().trim_matches('"').trim();
        if cleaned.is_empty() {
            return Err("Please enter a folder path (e.g. D:\\Projects).".to_string());
        }
        let expanded = expand_search_dir_path(cleaned);
        if !expanded.is_dir() {
            return Err(format!("Folder does not exist: {cleaned}"));
        }
        let canonical_str = expanded.to_string_lossy().to_string();
        if self.search_dirs.iter().any(|existing| {
            existing.eq_ignore_ascii_case(cleaned) || existing.eq_ignore_ascii_case(&canonical_str)
        }) {
            return Err("This folder is already in your File Search list.".to_string());
        }
        self.search_dirs.push(canonical_str);
        Ok(())
    }

    pub fn remove_search_dir(&mut self, dir: &str) -> bool {
        let before = self.search_dirs.len();
        self.search_dirs
            .retain(|existing| !existing.eq_ignore_ascii_case(dir));
        self.search_dirs.len() != before
    }
}

/// Expands `%ENV_VAR%` tokens and a leading `~` to a filesystem `PathBuf`.
pub fn expand_search_dir_path(raw: &str) -> PathBuf {
    let trimmed = raw.trim().trim_matches('"').trim();
    let expanded = crate::icons::expand_env_vars(trimmed);
    if let Some(rest) = expanded
        .strip_prefix("~/")
        .or_else(|| expanded.strip_prefix("~\\"))
        && let Some(user_dirs) = UserDirs::new()
    {
        return user_dirs.home_dir().join(rest);
    }
    if expanded == "~"
        && let Some(user_dirs) = UserDirs::new()
    {
        return user_dirs.home_dir().to_path_buf();
    }
    PathBuf::from(expanded)
}

impl Default for FileSearchConfig {
    fn default() -> Self {
        Self {
            search_dirs: Self::default_search_dirs(),
            excluded_dirs: Self::DEFAULT_EXCLUDED_DIRS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            max_depth: Self::DEFAULT_MAX_DEPTH,
            max_files: Self::DEFAULT_MAX_FILES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnippetEntry {
    pub name: String,
    pub keyword: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AliasEntry {
    pub keyword: String,
    pub target: String,
    #[serde(default)]
    pub label: String,
}

impl AliasEntry {
    pub fn display_title(&self) -> &str {
        if self.label.trim().is_empty() {
            self.keyword.trim()
        } else {
            self.label.trim()
        }
    }
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            hotkey: "Alt+Space".to_string(),
            max_results: 10,
            window_width: 680.0,
            window_height: 440.0,
            start_at_login: false,
            show_app_location: true,
            startup_animation: true,
            onboarding_completed: false,
        }
    }
}

impl Default for LauncherConfig {
    fn default() -> Self {
        Self {
            index_start_menu: true,
            index_path_executables: false,
            exclude_uninstallers: true,
        }
    }
}

impl Default for CalculatorConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl Default for ClipboardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            hotkey: "Alt+Shift+V".to_string(),
            prefix: "cb ".to_string(),
            max_entries: 50,
            persist_sqlite: true,
        }
    }
}

/// Parsed Win32 global hotkey specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeySpec {
    pub modifiers: HOT_KEY_MODIFIERS,
    pub vk: u32,
}

impl HotkeySpec {
    /// Parses a human-readable hotkey like `"Alt+Space"`, `"Ctrl+Shift+V"`, or `"Win+K"`.
    pub fn parse(input: &str) -> Result<Self, String> {
        let mut modifiers = MOD_NOREPEAT;
        let mut has_modifier = false;
        let mut key_token: Option<&str> = None;

        for raw in input.split('+') {
            let token = raw.trim();
            if token.is_empty() {
                continue;
            }
            match token.to_ascii_lowercase().as_str() {
                "alt" | "option" => {
                    modifiers |= MOD_ALT;
                    has_modifier = true;
                }
                "ctrl" | "control" => {
                    modifiers |= MOD_CONTROL;
                    has_modifier = true;
                }
                "shift" => {
                    modifiers |= MOD_SHIFT;
                    has_modifier = true;
                }
                "win" | "super" | "meta" | "cmd" => {
                    modifiers |= MOD_WIN;
                    has_modifier = true;
                }
                _ => {
                    if key_token.is_some() {
                        return Err(format!("multiple non-modifier keys in hotkey '{input}'"));
                    }
                    key_token = Some(token);
                }
            }
        }

        if !has_modifier {
            return Err(format!(
                "hotkey '{input}' must include a modifier (Alt, Ctrl, Shift, or Win)"
            ));
        }

        let key = key_token.ok_or_else(|| format!("missing key in hotkey '{input}'"))?;
        let vk = parse_virtual_key(key)
            .ok_or_else(|| format!("unsupported key '{key}' in hotkey '{input}'"))?;

        Ok(Self { modifiers, vk })
    }

    /// Formats a live `egui` modifier + key press into a canonical hotkey string like `"Alt+V"`.
    /// Returns `None` if no modifier is held or the key isn't supported for global shortcuts.
    pub fn format_from_egui(modifiers: egui::Modifiers, key: egui::Key) -> Option<String> {
        let mut parts: Vec<&'static str> = Vec::with_capacity(4);
        if modifiers.ctrl {
            parts.push("Ctrl");
        }
        if modifiers.alt {
            parts.push("Alt");
        }
        if modifiers.shift {
            parts.push("Shift");
        }
        if parts.is_empty() {
            return None;
        }

        let key_name = egui_key_to_token(key)?;
        parts.push(key_name);
        Some(parts.join("+"))
    }
}

fn egui_key_to_token(key: egui::Key) -> Option<&'static str> {
    use egui::Key;
    Some(match key {
        Key::Space => "Space",
        Key::Tab => "Tab",
        Key::Enter => "Enter",
        Key::Backspace => "Backspace",
        Key::Delete => "Delete",
        Key::Insert => "Insert",
        Key::Home => "Home",
        Key::End => "End",
        Key::PageUp => "PageUp",
        Key::PageDown => "PageDown",
        Key::ArrowUp => "Up",
        Key::ArrowDown => "Down",
        Key::ArrowLeft => "Left",
        Key::ArrowRight => "Right",
        Key::A => "A",
        Key::B => "B",
        Key::C => "C",
        Key::D => "D",
        Key::E => "E",
        Key::F => "F",
        Key::G => "G",
        Key::H => "H",
        Key::I => "I",
        Key::J => "J",
        Key::K => "K",
        Key::L => "L",
        Key::M => "M",
        Key::N => "N",
        Key::O => "O",
        Key::P => "P",
        Key::Q => "Q",
        Key::R => "R",
        Key::S => "S",
        Key::T => "T",
        Key::U => "U",
        Key::V => "V",
        Key::W => "W",
        Key::X => "X",
        Key::Y => "Y",
        Key::Z => "Z",
        Key::Num0 => "0",
        Key::Num1 => "1",
        Key::Num2 => "2",
        Key::Num3 => "3",
        Key::Num4 => "4",
        Key::Num5 => "5",
        Key::Num6 => "6",
        Key::Num7 => "7",
        Key::Num8 => "8",
        Key::Num9 => "9",
        Key::F1 => "F1",
        Key::F2 => "F2",
        Key::F3 => "F3",
        Key::F4 => "F4",
        Key::F5 => "F5",
        Key::F6 => "F6",
        Key::F7 => "F7",
        Key::F8 => "F8",
        Key::F9 => "F9",
        Key::F10 => "F10",
        Key::F11 => "F11",
        Key::F12 => "F12",
        Key::Semicolon => "Semicolon",
        Key::Slash => "Slash",
        Key::Backtick => "Grave",
        Key::OpenBracket => "LBracket",
        Key::Backslash => "Backslash",
        Key::CloseBracket => "RBracket",
        Key::Quote => "Quote",
        Key::Comma => "Comma",
        Key::Minus => "Minus",
        Key::Period => "Period",
        Key::Equals | Key::Plus => "Equals",
        _ => return None,
    })
}

fn parse_virtual_key(key: &str) -> Option<u32> {
    let upper = key.to_ascii_uppercase();
    if upper.len() == 1 {
        let b = upper.as_bytes()[0];
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            return Some(u32::from(b));
        }
    }

    let vk = match upper.as_str() {
        "SPACE" => VK_SPACE.0,
        "ENTER" | "RETURN" => VK_RETURN.0,
        "TAB" => VK_TAB.0,
        "ESC" | "ESCAPE" => VK_ESCAPE.0,
        "BACKSPACE" | "BACK" => VK_BACK.0,
        "DELETE" | "DEL" => VK_DELETE.0,
        "INSERT" | "INS" => VK_INSERT.0,
        "HOME" => VK_HOME.0,
        "END" => VK_END.0,
        "PAGEUP" | "PGUP" => VK_PRIOR.0,
        "PAGEDOWN" | "PGDN" => VK_NEXT.0,
        "UP" => VK_UP.0,
        "DOWN" => VK_DOWN.0,
        "LEFT" => VK_LEFT.0,
        "RIGHT" => VK_RIGHT.0,
        "F1" => VK_F1.0,
        "F2" => VK_F2.0,
        "F3" => VK_F3.0,
        "F4" => VK_F4.0,
        "F5" => VK_F5.0,
        "F6" => VK_F6.0,
        "F7" => VK_F7.0,
        "F8" => VK_F8.0,
        "F9" => VK_F9.0,
        "F10" => VK_F10.0,
        "F11" => VK_F11.0,
        "F12" => VK_F12.0,
        ";" | "SEMICOLON" => VK_OEM_1.0,
        "/" | "SLASH" => VK_OEM_2.0,
        "`" | "GRAVE" | "TILDE" => VK_OEM_3.0,
        "[" | "LBRACKET" => VK_OEM_4.0,
        "\\" | "BACKSLASH" => VK_OEM_5.0,
        "]" | "RBRACKET" => VK_OEM_6.0,
        "'" | "QUOTE" => VK_OEM_7.0,
        "," | "COMMA" => VK_OEM_COMMA.0,
        "-" | "MINUS" => VK_OEM_MINUS.0,
        "." | "PERIOD" => VK_OEM_PERIOD.0,
        "=" | "PLUS" | "EQUALS" => VK_OEM_PLUS.0,
        _ => return None,
    };

    Some(u32::from(vk))
}

impl Config {
    pub fn data_dir() -> PathBuf {
        if let Some(dirs) = BaseDirs::new() {
            dirs.config_dir().join("Darkcast")
        } else {
            PathBuf::from(".")
        }
    }

    pub fn legacy_data_dir() -> Option<PathBuf> {
        BaseDirs::new().map(|dirs| dirs.config_dir().join("tinycast-win"))
    }

    pub fn config_path() -> PathBuf {
        Self::data_dir().join("config.toml")
    }

    pub fn clipboard_db_path() -> PathBuf {
        Self::data_dir().join("clipboard.db")
    }

    /// Migrates `%APPDATA%\tinycast-win\config.toml` (and `clipboard.db`) to `%APPDATA%\Darkcast\`
    /// when the new directory does not yet have a configuration file.
    fn migrate_legacy_dir(legacy_dir: &std::path::Path, new_dir: &std::path::Path) -> bool {
        let new_cfg = new_dir.join("config.toml");
        if new_cfg.exists() {
            return false;
        }
        let legacy_cfg = legacy_dir.join("config.toml");
        if !legacy_cfg.is_file() {
            return false;
        }
        if fs::create_dir_all(new_dir).is_err() {
            return false;
        }
        if fs::copy(&legacy_cfg, &new_cfg).is_err() {
            return false;
        }
        // Preserve clipboard history database alongside config if present.
        let legacy_db = legacy_dir.join("clipboard.db");
        let new_db = new_dir.join("clipboard.db");
        if legacy_db.is_file() && !new_db.exists() {
            let _ = fs::copy(&legacy_db, &new_db);
        }
        true
    }

    /// Loads `config.toml`, migrating from legacy `%APPDATA%\tinycast-win` if present,
    /// or writes a commented default configuration file on first run.
    pub fn load_or_create() -> Self {
        let data_dir = Self::data_dir();
        if let Some(legacy_dir) = Self::legacy_data_dir() {
            let _ = Self::migrate_legacy_dir(&legacy_dir, &data_dir);
        }

        let path = Self::config_path();
        if let Ok(content) = fs::read_to_string(&path)
            && let Ok(mut cfg) = toml::from_str::<Config>(&content)
        {
            cfg.sanitize();
            return cfg;
        }

        let cfg = Self::default();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(&path, DEFAULT_CONFIG_TEMPLATE);
        cfg
    }

    /// Persists the current configuration immediately to `%APPDATA%\Darkcast\config.toml`.
    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::config_path())
    }

    pub fn save_to(&self, path: &PathBuf) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create config directory: {e}"))?;
        }
        let body = toml::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize config: {e}"))?;
        let content = format!("# Darkcast configuration (auto-saved)\n\n{body}");

        let tmp = path.with_extension("toml.tmp");
        if fs::write(&tmp, &content).is_ok() && fs::rename(&tmp, path).is_ok() {
            return Ok(());
        }
        let _ = fs::remove_file(&tmp);
        fs::write(path, content).map_err(|e| format!("failed to write config.toml: {e}"))
    }

    pub fn is_app_hidden(&self, name: &str) -> bool {
        self.hidden_apps
            .iter()
            .any(|h| h.eq_ignore_ascii_case(name))
    }

    pub fn hide_app(&mut self, name: &str) -> bool {
        let trimmed = name.trim();
        if trimmed.is_empty() || self.is_app_hidden(trimmed) {
            return false;
        }
        self.hidden_apps.push(trimmed.to_string());
        true
    }

    pub fn unhide_app(&mut self, name: &str) -> bool {
        let before = self.hidden_apps.len();
        self.hidden_apps.retain(|h| !h.eq_ignore_ascii_case(name));
        self.hidden_apps.len() != before
    }

    pub fn add_custom_scan_dir(&mut self, raw_dir: &str) -> Result<(), String> {
        let cleaned = raw_dir.trim().trim_matches('"').trim();
        if cleaned.is_empty() {
            return Err("Please enter a folder path (e.g. D:\\Games\\Portable).".to_string());
        }
        let expanded = crate::icons::expand_env_vars(cleaned);
        let path = PathBuf::from(&expanded);
        if !path.is_dir() {
            return Err(format!("Folder does not exist: {cleaned}"));
        }
        if self
            .custom_scan_dirs
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(cleaned))
        {
            return Err("This folder is already in your scan list.".to_string());
        }
        self.custom_scan_dirs.push(cleaned.to_string());
        Ok(())
    }

    pub fn remove_custom_scan_dir(&mut self, dir: &str) -> bool {
        let before = self.custom_scan_dirs.len();
        self.custom_scan_dirs
            .retain(|existing| !existing.eq_ignore_ascii_case(dir));
        self.custom_scan_dirs.len() != before
    }

    fn sanitize(&mut self) {
        self.general.max_results = self.general.max_results.clamp(3, 50);
        self.general.window_width = self.general.window_width.clamp(480.0, 1200.0);
        self.general.window_height = self.general.window_height.clamp(280.0, 800.0);
        self.modules.clipboard.max_entries = self.modules.clipboard.max_entries.clamp(5, 500);
        if self.modules.clipboard.prefix.is_empty() {
            self.modules.clipboard.prefix = "cb ".to_string();
        }
        if self.screenshot.save_dir.trim().is_empty() {
            self.screenshot.save_dir = ScreenshotConfig::default_save_dir();
        }
        self.aliases
            .retain(|a| !a.keyword.trim().is_empty() && !a.target.trim().is_empty());
        self.snippets
            .retain(|s| !s.name.trim().is_empty() && !s.content.is_empty());
        self.bangs
            .entries
            .retain(|k, v| !k.trim().is_empty() && !v.trim().is_empty());
        self.file_search.max_depth = self.file_search.max_depth.clamp(1, 32);
        self.file_search.max_files = self.file_search.max_files.clamp(100, 250_000);
        self.file_search.search_dirs.retain(|d| !d.trim().is_empty());
        self.file_search
            .excluded_dirs
            .retain(|d| !d.trim().is_empty());
        self.hidden_apps.retain(|h| !h.trim().is_empty());
        self.custom_scan_dirs.retain(|d| !d.trim().is_empty());
    }
}

const DEFAULT_CONFIG_TEMPLATE: &str = r#"# Darkcast configuration

[general]
hotkey = "Alt+Space"
max_results = 10
window_width = 680.0
window_height = 440.0
start_at_login = false
show_app_location = true
startup_animation = true
onboarding_completed = false

[launcher]
index_start_menu = true
index_path_executables = false
exclude_uninstallers = true

[modules.calculator]
enabled = true

[modules.clipboard]
enabled = true
hotkey = "Alt+Shift+V"
prefix = "cb "
max_entries = 50
persist_sqlite = true
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_hotkeys() {
        let primary = HotkeySpec::parse("Alt+Space").expect("Alt+Space should parse");
        assert_eq!(primary.modifiers, MOD_NOREPEAT | MOD_ALT);
        assert_eq!(primary.vk, u32::from(VK_SPACE.0));

        let secondary = HotkeySpec::parse("Alt+Shift+V").expect("Alt+Shift+V should parse");
        assert_eq!(secondary.modifiers, MOD_NOREPEAT | MOD_ALT | MOD_SHIFT);
        assert_eq!(secondary.vk, u32::from(b'V'));

        let ctrl_f2 = HotkeySpec::parse("Ctrl + F2").expect("Ctrl + F2 should parse");
        assert_eq!(ctrl_f2.modifiers, MOD_NOREPEAT | MOD_CONTROL);
        assert_eq!(ctrl_f2.vk, u32::from(VK_F2.0));
    }

    #[test]
    fn formats_egui_hotkey_combos_and_rejects_unmodified_keys() {
        let alt_v = HotkeySpec::format_from_egui(egui::Modifiers::ALT, egui::Key::V)
            .expect("Alt+V should format");
        assert_eq!(alt_v, "Alt+V");
        assert!(HotkeySpec::parse(&alt_v).is_ok());

        let bare = HotkeySpec::format_from_egui(egui::Modifiers::NONE, egui::Key::V);
        assert!(bare.is_none());
    }

    #[test]
    fn rejects_invalid_hotkeys() {
        assert!(HotkeySpec::parse("Alt+").is_err());
        assert!(HotkeySpec::parse("Space").is_err());
        assert!(HotkeySpec::parse("Alt+UnknownKey").is_err());
        assert!(HotkeySpec::parse("Alt+A+B").is_err());
    }

    #[test]
    fn default_template_and_aliases_round_trip() {
        let mut parsed: Config =
            toml::from_str(DEFAULT_CONFIG_TEMPLATE).expect("default template must be valid TOML");
        assert_eq!(parsed.general.hotkey, "Alt+Space");
        assert!(parsed.general.show_app_location);
        assert!(parsed.general.startup_animation);
        assert!(!parsed.general.onboarding_completed);
        assert!(!parsed.general.start_at_login);
        assert!(parsed.modules.calculator.enabled);
        assert!(parsed.modules.clipboard.enabled);
        assert!(!parsed.launcher.index_path_executables);

        parsed.aliases.push(AliasEntry {
            keyword: "gh".to_string(),
            target: "https://github.com".to_string(),
            label: "GitHub".to_string(),
        });
        assert!(parsed.hide_app("Unwanted App"));
        assert!(!parsed.hide_app("unwanted app"));
        parsed.custom_scan_dirs.push(r"D:\Games\Portable".to_string());

        let tmp = std::env::temp_dir().join(format!("darkcast_cfg_test_{}.toml", std::process::id()));
        parsed.save_to(&tmp).expect("save_to should succeed");
        let reloaded: Config =
            toml::from_str(&fs::read_to_string(&tmp).unwrap()).expect("saved TOML must parse");
        let _ = fs::remove_file(&tmp);

        assert_eq!(reloaded.aliases.len(), 1);
        assert_eq!(reloaded.aliases[0].keyword, "gh");
        assert_eq!(reloaded.aliases[0].target, "https://github.com");
        assert_eq!(reloaded.aliases[0].label, "GitHub");
        assert!(reloaded.is_app_hidden("Unwanted App"));
        assert_eq!(reloaded.custom_scan_dirs, vec![r"D:\Games\Portable"]);
    }

    #[test]
    fn migrates_legacy_config_and_clipboard_db_when_new_path_missing() {
        let root = std::env::temp_dir().join(format!(
            "darkcast_migration_test_{}",
            std::process::id()
        ));
        let legacy = root.join("tinycast-win");
        let new_dir = root.join("Darkcast");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&legacy).unwrap();

        let mut old_cfg = Config::default();
        old_cfg.aliases.push(AliasEntry {
            keyword: "gh".to_string(),
            target: "https://github.com".to_string(),
            label: "GitHub".to_string(),
        });
        old_cfg.save_to(&legacy.join("config.toml")).unwrap();
        fs::write(legacy.join("clipboard.db"), b"dummy-db").unwrap();

        assert!(Config::migrate_legacy_dir(&legacy, &new_dir));
        let migrated_raw = fs::read_to_string(new_dir.join("config.toml")).unwrap();
        let migrated: Config = toml::from_str(&migrated_raw).unwrap();
        assert_eq!(migrated.aliases.len(), 1);
        assert_eq!(migrated.aliases[0].keyword, "gh");
        assert!(new_dir.join("clipboard.db").is_file());

        // Second run must NOT overwrite existing Darkcast config.
        assert!(!Config::migrate_legacy_dir(&legacy, &new_dir));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn file_search_config_defaults_and_round_trip() {
        let cfg = FileSearchConfig::default();
        assert_eq!(cfg.max_depth, 4);
        assert_eq!(cfg.max_files, 15_000);
        assert_eq!(
            cfg.excluded_dirs,
            vec![
                "node_modules",
                "target",
                ".git",
                "AppData",
                "$Recycle.Bin",
                ".venv",
                "dist",
                "build"
            ]
        );
        assert!(
            !cfg.search_dirs.is_empty(),
            "UserDirs should resolve at least one personal folder on Windows"
        );

        let full = Config::default();
        assert!(!full.modules.is_enabled("file_search", false));
        let serialized = toml::to_string_pretty(&full).expect("config should serialize");
        assert!(serialized.contains("[file_search]"));
        let reparsed: Config = toml::from_str(&serialized).expect("config should reparse");
        assert_eq!(reparsed.file_search, full.file_search);
    }
}
