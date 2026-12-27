use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::mpsc::Sender;
use std::thread;

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as NucleoConfig, Matcher, Utf32Str};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonPrograms, FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    SLGP_RAWPATH, ShellLink,
};
use windows::core::{Interface, PCWSTR};

use crate::config::LauncherConfig;
use crate::icons::expand_env_vars;
use crate::win32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Application,
    Executable,
}

impl EntryKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Application => "Application",
            Self::Executable => "Executable",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppEntry {
    pub name: String,
    pub name_lower: String,
    /// File path on disk (`.lnk`, `.url`, or `.exe`) used for icon extraction and default launch.
    pub path: PathBuf,
    /// Optional explicit launch URI (e.g. `steam://rungameid/...`) parsed from a `.url` shortcut.
    pub launch_target: Option<String>,
    pub subtitle: String,
    pub kind: EntryKind,
}

/// Parsed fields from a Windows `.url` (`[InternetShortcut]`) INI file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlShortcut {
    pub url: String,
    pub icon_file: Option<PathBuf>,
    pub icon_index: i32,
}

/// Parses a Windows `.url` INI file (UTF-8 or UTF-16LE/lossy ANSI) for `URL=`, `IconFile=`, and `IconIndex=`.
pub fn parse_url_shortcut(path: &Path) -> Option<UrlShortcut> {
    let bytes = fs::read(path).ok()?;
    let text = decode_ini_bytes(&bytes);
    parse_url_shortcut_str(&text)
}

pub fn parse_url_shortcut_str(text: &str) -> Option<UrlShortcut> {
    let mut url: Option<String> = None;
    let mut icon_file: Option<PathBuf> = None;
    let mut icon_index: i32 = 0;

    for raw_line in text.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('[') || line.starts_with(';') || line.starts_with('#')
        {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key_lower = key.trim().to_ascii_lowercase();
        let val_trimmed = val.trim().trim_matches('"');
        match key_lower.as_str() {
            "url" if !val_trimmed.is_empty() => {
                url = Some(val_trimmed.to_string());
            }
            "iconfile" if !val_trimmed.is_empty() => {
                let expanded = expand_env_vars(val_trimmed);
                if !expanded.is_empty() {
                    icon_file = Some(PathBuf::from(expanded));
                }
            }
            "iconindex" => {
                if let Ok(parsed) = val_trimmed.parse::<i32>() {
                    icon_index = parsed;
                }
            }
            _ => {}
        }
    }

    Some(UrlShortcut {
        url: url?,
        icon_file,
        icon_index,
    })
}

fn decode_ini_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) && bytes.len() >= 4 {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Returns `true` for game/app launcher URI protocols while rejecting generic `http://`/`https://` help links.
pub fn is_allowed_url_protocol(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    const ALLOWED_PROTOCOLS: &[&str] = &[
        "steam://",
        "com.epicgames.launcher://",
        "uplay://",
        "uplaylaunch://",
        "battlenet://",
        "origin://",
        "origin2://",
        "ea://",
        "eadm://",
        "gog://",
        "goggalaxy://",
        "riotclient://",
        "itch://",
        "playnite://",
        "heroic://",
        "minecraft://",
        "xbox://",
    ];
    ALLOWED_PROTOCOLS.iter().any(|p| lower.starts_with(p))
}

/// Reusable COM helper for resolving `.lnk` shortcut targets on the indexer thread.
struct LnkResolver {
    shell_link: IShellLinkW,
    persist_file: IPersistFile,
}

impl LnkResolver {
    fn new() -> Option<Self> {
        unsafe {
            let shell_link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
            let persist_file: IPersistFile = shell_link.cast().ok()?;
            Some(Self {
                shell_link,
                persist_file,
            })
        }
    }

    fn resolve_target(&self, lnk_path: &Path) -> Option<String> {
        let wide = win32::path_to_wide_null(lnk_path);
        unsafe {
            self.persist_file
                .Load(PCWSTR::from_raw(wide.as_ptr()), STGM_READ)
                .ok()?;
            let mut buf = [0u16; 520];
            self.shell_link
                .GetPath(&mut buf, null_mut(), SLGP_RAWPATH.0 as u32)
                .ok()?;
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            if len == 0 {
                return None;
            }
            Some(String::from_utf16_lossy(&buf[..len]))
        }
    }
}

/// Spawns a one-shot background thread to index Start Menu shortcuts (`.lnk` + game `.url`),
/// user-configured portable scan folders, and opt-in `PATH` executables.
pub fn spawn_indexer(
    config: LauncherConfig,
    custom_scan_dirs: Vec<String>,
    tx: Sender<Vec<AppEntry>>,
    ctx: egui::Context,
) {
    let _ = thread::Builder::new()
        .name("darkcast-indexer".to_string())
        .spawn(move || {
            let entries = index_installed_apps(&config, &custom_scan_dirs);
            let _ = tx.send(entries);
            ctx.request_repaint();
        });
}

pub fn index_installed_apps(
    config: &LauncherConfig,
    custom_scan_dirs: &[String],
) -> Vec<AppEntry> {
    let mut entries = Vec::with_capacity(128);
    let mut seen_names: HashSet<String> = HashSet::with_capacity(128);

    if config.index_start_menu {
        unsafe {
            let com_init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let resolver = LnkResolver::new();

            if let Some(user_programs) = user_start_menu_dir() {
                scan_start_menu_dir(
                    &user_programs,
                    &user_programs,
                    0,
                    config.exclude_uninstallers,
                    resolver.as_ref(),
                    &mut seen_names,
                    &mut entries,
                );
            }

            if let Some(common_programs) = system_start_menu_dir() {
                scan_start_menu_dir(
                    &common_programs,
                    &common_programs,
                    0,
                    config.exclude_uninstallers,
                    resolver.as_ref(),
                    &mut seen_names,
                    &mut entries,
                );
            }

            drop(resolver);
            if com_init.is_ok() {
                CoUninitialize();
            }
        }
    }

    for raw_dir in custom_scan_dirs {
        let expanded = expand_env_vars(raw_dir.trim().trim_matches('"'));
        let root = PathBuf::from(expanded);
        if root.is_dir() {
            scan_custom_portable_dir(&root, &root, 0, &mut seen_names, &mut entries);
        }
    }

    if config.index_path_executables {
        scan_path_executables(&mut seen_names, &mut entries);
    }

    entries.sort_by(|a, b| {
        let kind_ord = kind_rank(b.kind).cmp(&kind_rank(a.kind));
        kind_ord.then_with(|| a.name_lower.cmp(&b.name_lower))
    });

    entries
}

fn kind_rank(kind: EntryKind) -> u8 {
    match kind {
        EntryKind::Application => 2,
        EntryKind::Executable => 1,
    }
}

fn known_folder_path(folder_id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe {
        let raw = SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None).ok()?;
        let path_str = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0.cast()));
        path_str.map(PathBuf::from)
    }
}

fn user_start_menu_dir() -> Option<PathBuf> {
    known_folder_path(&FOLDERID_Programs).or_else(|| {
        env::var_os("APPDATA")
            .map(|p| PathBuf::from(p).join(r"Microsoft\Windows\Start Menu\Programs"))
    })
}

fn system_start_menu_dir() -> Option<PathBuf> {
    known_folder_path(&FOLDERID_CommonPrograms).or_else(|| {
        env::var_os("ProgramData")
            .map(|p| PathBuf::from(p).join(r"Microsoft\Windows\Start Menu\Programs"))
    })
}

fn scan_start_menu_dir(
    root: &Path,
    dir: &Path,
    depth: usize,
    exclude_clutter: bool,
    resolver: Option<&LnkResolver>,
    seen_names: &mut HashSet<String>,
    out: &mut Vec<AppEntry>,
) {
    const MAX_DEPTH: usize = 5;
    if depth > MAX_DEPTH {
        return;
    }

    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };

    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };

        if file_type.is_dir() {
            if exclude_clutter
                && let Some(dir_name) = path.file_name().and_then(|n| n.to_str())
                && is_clutter_folder(&dir_name.to_ascii_lowercase())
            {
                continue;
            }
            scan_start_menu_dir(
                root,
                &path,
                depth + 1,
                exclude_clutter,
                resolver,
                seen_names,
                out,
            );
            continue;
        }

        if !file_type.is_file() {
            continue;
        }

        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        let ext_lower = ext.to_ascii_lowercase();
        if !matches!(ext_lower.as_str(), "lnk" | "url" | "appref-ms") {
            continue;
        }

        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let name = stem.trim();
        if name.is_empty() {
            continue;
        }

        let name_lower = name.to_ascii_lowercase();
        if exclude_clutter && is_clutter_shortcut(&name_lower) {
            continue;
        }

        let mut launch_target: Option<String> = None;

        if ext_lower == "url" {
            // Only keep `.url` shortcuts pointing to game/app launcher protocols (Steam, Epic, etc.).
            let Some(parsed) = parse_url_shortcut(&path) else {
                continue;
            };
            if !is_allowed_url_protocol(&parsed.url) {
                continue;
            }
            launch_target = Some(parsed.url);
        } else if exclude_clutter
            && ext_lower == "lnk"
            && let Some(res) = resolver
            && let Some(target) = res.resolve_target(&path)
            && is_clutter_target(&target)
        {
            continue;
        }

        if !seen_names.insert(name_lower.clone()) {
            continue;
        }

        let subtitle = path
            .parent()
            .and_then(|p| p.strip_prefix(root).ok())
            .and_then(|rel| {
                let s = rel.to_string_lossy();
                if s.is_empty() {
                    None
                } else {
                    Some(format!("Start Menu › {}", s.replace('\\', " › ")))
                }
            })
            .unwrap_or_else(|| "Start Menu".to_string());

        out.push(AppEntry {
            name: name.to_string(),
            name_lower,
            path,
            launch_target,
            subtitle,
            kind: EntryKind::Application,
        });
    }
}

/// Scans a user-configured custom folder up to depth 2 (the folder itself [depth 0] and immediate
/// subfolders [depth 1]) for portable `.exe` apps/games while skipping installers & crash handlers.
fn scan_custom_portable_dir(
    root: &Path,
    dir: &Path,
    depth: usize,
    seen_names: &mut HashSet<String>,
    out: &mut Vec<AppEntry>,
) {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };

    let root_label = root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Custom");

    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };

        if file_type.is_dir() {
            // Walk only the root folder (depth 0) and immediate subfolders (depth 1).
            if depth == 0 {
                scan_custom_portable_dir(root, &path, 1, seen_names, out);
            }
            continue;
        }

        if !file_type.is_file() {
            continue;
        }

        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            continue;
        };
        if !ext.eq_ignore_ascii_case("exe") {
            continue;
        }

        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if is_junk_portable_exe(&file_name.to_ascii_lowercase()) {
            continue;
        }

        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let name = stem.trim();
        if name.is_empty() {
            continue;
        }

        let name_lower = name.to_ascii_lowercase();
        if !seen_names.insert(name_lower.clone()) {
            continue;
        }

        let subtitle = path
            .parent()
            .and_then(|p| p.strip_prefix(root).ok())
            .and_then(|rel| {
                let s = rel.to_string_lossy();
                if s.is_empty() {
                    None
                } else {
                    Some(format!("{root_label} › {}", s.replace('\\', " › ")))
                }
            })
            .unwrap_or_else(|| root_label.to_string());

        out.push(AppEntry {
            name: name.to_string(),
            name_lower,
            path,
            launch_target: None,
            subtitle,
            kind: EntryKind::Application,
        });
    }
}

/// Filters common helper, crash handler, redistributable, and updater executables inside portable game folders.
pub fn is_junk_portable_exe(file_name_lower: &str) -> bool {
    file_name_lower.starts_with("unins")
        || file_name_lower.starts_with("uninstall")
        || file_name_lower.contains("crashhandler")
        || file_name_lower.contains("crashreport")
        || file_name_lower.starts_with("vc_redist")
        || file_name_lower.starts_with("vcredist")
        || file_name_lower.starts_with("dxsetup")
        || file_name_lower.contains("prereq")
        || file_name_lower == "notification_helper.exe"
        || file_name_lower.starts_with("update")
}

fn scan_path_executables(seen_names: &mut HashSet<String>, out: &mut Vec<AppEntry>) {
    let Some(path_var) = env::var_os("PATH") else {
        return;
    };

    let mut visited_dirs: HashSet<String> = HashSet::new();

    for dir in env::split_paths(&path_var) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let dir_key = dir.to_string_lossy().to_ascii_lowercase();
        if !visited_dirs.insert(dir_key) {
            continue;
        }

        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };

        let folder_label = dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| format!("PATH › {n}"))
            .unwrap_or_else(|| "PATH".to_string());

        for entry in read_dir.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_file() {
                continue;
            }

            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            if !ext.eq_ignore_ascii_case("exe") {
                continue;
            }

            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let name = stem.trim();
            if name.is_empty() {
                continue;
            }

            let name_lower = name.to_ascii_lowercase();
            if !seen_names.insert(name_lower.clone()) {
                continue;
            }

            out.push(AppEntry {
                name: name.to_string(),
                name_lower,
                path,
                launch_target: None,
                subtitle: folder_label.clone(),
                kind: EntryKind::Executable,
            });
        }
    }
}

fn is_clutter_folder(dir_lower: &str) -> bool {
    matches!(
        dir_lower,
        "administrative tools" | "windows administrative tools" | "startup" | "maintenance"
    )
}

/// Filters Start Menu shortcut names that represent uninstallers, docs, help pages, or website links.
pub fn is_clutter_shortcut(name_lower: &str) -> bool {
    const NOISE_KEYWORDS: &[&str] = &[
        "uninstall",
        "unins0",
        "remove",
        "help",
        "manual",
        "documentation",
        "readme",
        "license",
        "website",
        "release notes",
        "changelog",
    ];
    NOISE_KEYWORDS.iter().any(|kw| name_lower.contains(kw))
}

/// Filters `.lnk` resolved target paths pointing to installers/uninstallers, helper shells,
/// or background Windows System32/SysWOW64 services (preserving explicitly whitelisted user tools).
pub fn is_clutter_target(target: &str) -> bool {
    let norm = target.trim().replace('/', "\\").to_ascii_lowercase();
    if norm.is_empty() {
        return false;
    }

    let file_name = norm.rsplit('\\').next().unwrap_or(&norm);

    if matches!(
        file_name,
        "msiexec.exe"
            | "cmd.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "wscript.exe"
            | "cscript.exe"
            | "rundll32.exe"
            | "regsvr32.exe"
            | "hh.exe"
            | "mshta.exe"
            | "uninstall.exe"
            | "uninst.exe"
            | "unins000.exe"
            | "unins001.exe"
    ) || file_name.starts_with("unins")
        || file_name.ends_with(".chm")
        || file_name.ends_with(".hlp")
        || file_name.ends_with(".txt")
        || file_name.ends_with(".pdf")
        || file_name.ends_with(".html")
        || file_name.ends_with(".htm")
        || file_name.ends_with(".url")
    {
        return true;
    }

    let in_system_dir = norm.contains("\\windows\\system32\\")
        || norm.contains("\\windows\\syswow64\\")
        || norm.contains("%windir%\\system32\\")
        || norm.contains("%systemroot%\\system32\\");

    if in_system_dir {
        const WHITELISTED_SYSTEM_APPS: &[&str] = &[
            "notepad.exe",
            "taskmgr.exe",
            "calc.exe",
            "mspaint.exe",
            "snippingtool.exe",
            "mstsc.exe",
            "control.exe",
            "wt.exe",
            "magnify.exe",
            "charmap.exe",
            "osk.exe",
            "sndvol.exe",
            "winver.exe",
            "resmon.exe",
            "perfmon.exe",
        ];
        return !WHITELISTED_SYSTEM_APPS.contains(&file_name);
    }

    false
}

/// Reusable fuzzy searcher backed by `nucleo-matcher`.
pub struct AppMatcher {
    matcher: Matcher,
    buf: Vec<char>,
}

impl Default for AppMatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl AppMatcher {
    pub fn new() -> Self {
        Self {
            matcher: Matcher::new(NucleoConfig::DEFAULT),
            buf: Vec::with_capacity(128),
        }
    }

    #[cfg(test)]
    pub fn search(
        &mut self,
        entries: &[AppEntry],
        query: &str,
        limit: usize,
        is_hidden: impl Fn(&AppEntry) -> bool,
    ) -> Vec<usize> {
        self.search_with_frecency(entries, query, limit, is_hidden, |_| 0)
    }

    pub fn search_with_frecency(
        &mut self,
        entries: &[AppEntry],
        query: &str,
        limit: usize,
        is_hidden: impl Fn(&AppEntry) -> bool,
        frecency_boost: impl Fn(&AppEntry) -> i64,
    ) -> Vec<usize> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return entries
                .iter()
                .enumerate()
                .filter(|(_, e)| !is_hidden(e))
                .take(limit)
                .map(|(i, _)| i)
                .collect();
        }

        let pattern = Pattern::parse(trimmed, CaseMatching::Smart, Normalization::Smart);
        let query_lower = trimmed.to_ascii_lowercase();

        let mut scored: Vec<(i64, usize)> = Vec::new();
        for (idx, entry) in entries.iter().enumerate() {
            if is_hidden(entry) {
                continue;
            }

            self.buf.clear();
            let haystack = Utf32Str::new(&entry.name, &mut self.buf);
            let name_score = pattern.score(haystack, &mut self.matcher);

            let base_score = match name_score {
                Some(s) => i64::from(s),
                None => {
                    self.buf.clear();
                    let sub_haystack = Utf32Str::new(&entry.subtitle, &mut self.buf);
                    match pattern.score(sub_haystack, &mut self.matcher) {
                        Some(s) => i64::from(s) / 3,
                        None => continue,
                    }
                }
            };

            let mut total = base_score + frecency_boost(entry);
            if entry.name_lower == query_lower {
                total += 10_000;
            } else if entry.name_lower.starts_with(&query_lower) {
                total += 2_000;
            }
            if entry.kind == EntryKind::Application {
                total += 500;
            }

            scored.push((total, idx));
        }

        scored.sort_by(|(score_a, idx_a), (score_b, idx_b)| {
            score_b
                .cmp(score_a)
                .then_with(|| entries[*idx_a].name_lower.cmp(&entries[*idx_b].name_lower))
        });

        scored.into_iter().take(limit).map(|(_, idx)| idx).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(name: &str, kind: EntryKind) -> AppEntry {
        AppEntry {
            name: name.to_string(),
            name_lower: name.to_ascii_lowercase(),
            path: PathBuf::from(format!("C:\\Apps\\{name}.lnk")),
            launch_target: None,
            subtitle: "Start Menu".to_string(),
            kind,
        }
    }

    #[test]
    fn parses_steam_and_epic_url_shortcuts_and_filters_http() {
        let steam_ini = "[InternetShortcut]\r\nURL=steam://rungameid/1091500\r\nIconFile=C:\\Steam\\games\\cp2077.ico\r\nIconIndex=0\r\n";
        let parsed = parse_url_shortcut_str(steam_ini).expect("Steam .url should parse");
        assert_eq!(parsed.url, "steam://rungameid/1091500");
        assert_eq!(
            parsed.icon_file,
            Some(PathBuf::from(r"C:\Steam\games\cp2077.ico"))
        );
        assert_eq!(parsed.icon_index, 0);
        assert!(is_allowed_url_protocol(&parsed.url));

        assert!(is_allowed_url_protocol(
            "com.epicgames.launcher://apps/fn?action=launch"
        ));
        assert!(is_allowed_url_protocol("uplay://launch/1234/0"));
        assert!(is_allowed_url_protocol("battlenet://Pro"));
        assert!(!is_allowed_url_protocol("https://example.com/help"));
        assert!(!is_allowed_url_protocol("http://vendor.com/support"));
    }

    #[test]
    fn portable_exe_filter_skips_junk_and_keeps_games() {
        assert!(is_junk_portable_exe("unins000.exe"));
        assert!(is_junk_portable_exe("uninstall.exe"));
        assert!(is_junk_portable_exe("unitycrashhandler64.exe"));
        assert!(is_junk_portable_exe("crashreportclient.exe"));
        assert!(is_junk_portable_exe("vc_redist.x64.exe"));
        assert!(is_junk_portable_exe("dxsetup.exe"));
        assert!(is_junk_portable_exe("ue4prereqsetup_x64.exe"));
        assert!(is_junk_portable_exe("notification_helper.exe"));
        assert!(is_junk_portable_exe("updater.exe"));

        assert!(!is_junk_portable_exe("hades.exe"));
        assert!(!is_junk_portable_exe("balatro.exe"));
        assert!(!is_junk_portable_exe("hollow_knight.exe"));
    }

    #[test]
    fn custom_scan_walks_depth_2_only_and_filters_junk() {
        let root = std::env::temp_dir().join(format!(
            "darkcast_portable_scan_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let sub = root.join("CoolGame");
        let deep = sub.join("Engine").join("Binaries");
        fs::create_dir_all(&deep).unwrap();

        fs::write(root.join("RootTool.exe"), b"").unwrap();
        fs::write(sub.join("CoolGame.exe"), b"").unwrap();
        fs::write(sub.join("UnityCrashHandler64.exe"), b"").unwrap();
        fs::write(sub.join("unins000.exe"), b"").unwrap();
        fs::write(deep.join("DeepHelper.exe"), b"").unwrap();

        let mut seen = HashSet::new();
        let mut out = Vec::new();
        scan_custom_portable_dir(&root, &root, 0, &mut seen, &mut out);

        let names: Vec<&str> = out.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"RootTool"));
        assert!(names.contains(&"CoolGame"));
        assert!(!names.contains(&"UnityCrashHandler64"));
        assert!(!names.contains(&"unins000"));
        assert!(!names.contains(&"DeepHelper"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clutter_name_filter_skips_noise_and_keeps_real_apps() {
        assert!(is_clutter_shortcut("uninstall firefox"));
        assert!(is_clutter_shortcut("remove obs studio"));
        assert!(is_clutter_shortcut("python 3.12 manual"));
        assert!(is_clutter_shortcut("git release notes"));
        assert!(is_clutter_shortcut("get help"));
        assert!(is_clutter_shortcut("visit project website"));
        assert!(is_clutter_shortcut("license agreement"));
        assert!(!is_clutter_shortcut("visual studio code"));
        assert!(!is_clutter_shortcut("notepad"));
        assert!(!is_clutter_shortcut("obs studio"));
    }

    #[test]
    fn clutter_target_filter_blocks_services_and_keeps_whitelisted_system_tools() {
        assert!(is_clutter_target(r"C:\Windows\System32\msiexec.exe"));
        assert!(is_clutter_target(r"C:\Program Files\Foo\unins000.exe"));
        assert!(is_clutter_target(r"C:\Windows\System32\cmd.exe"));
        assert!(is_clutter_target(
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
        ));
        assert!(is_clutter_target(r"C:\Windows\System32\svchost.exe"));
        assert!(is_clutter_target(r"C:\Windows\System32\mmc.exe"));

        assert!(!is_clutter_target(r"C:\Windows\System32\notepad.exe"));
        assert!(!is_clutter_target(r"C:\Windows\System32\Taskmgr.exe"));
        assert!(!is_clutter_target(r"C:\Windows\System32\mstsc.exe"));
        assert!(!is_clutter_target(
            r"C:\Program Files\OBS Studio\bin\64bit\obs64.exe"
        ));
    }

    #[test]
    fn fuzzy_matcher_ranks_exact_apps_and_respects_hidden_predicate() {
        let entries = vec![
            sample_entry("code", EntryKind::Executable),
            sample_entry("Visual Studio Code", EntryKind::Application),
            sample_entry("Code", EntryKind::Application),
            sample_entry("Notepad", EntryKind::Application),
        ];

        let mut matcher = AppMatcher::new();
        let results = matcher.search(&entries, "code", 10, |_| false);
        assert_eq!(results.len(), 3);
        assert_eq!(entries[results[0]].name, "Code");
        assert_eq!(entries[results[0]].kind, EntryKind::Application);
        assert_eq!(entries[results[1]].name, "code");
        assert_eq!(entries[results[1]].kind, EntryKind::Executable);
        assert_eq!(entries[results[2]].name, "Visual Studio Code");

        let filtered = matcher.search(&entries, "code", 10, |e| e.name == "Code");
        assert_eq!(filtered.len(), 2);
        assert!(filtered.iter().all(|&i| entries[i].name != "Code"));
    }

    #[test]
    fn frecency_boost_floats_frequent_app_to_first_on_short_prefix() {
        let entries = vec![
            sample_entry("Calculator", EntryKind::Application),
            sample_entry("Chrome", EntryKind::Application),
            sample_entry("Code", EntryKind::Application),
        ];
        let mut matcher = AppMatcher::new();

        // Without frecency, alphabetical tie-break puts Calculator first for "c".
        let baseline = matcher.search(&entries, "c", 5, |_| false);
        assert_eq!(entries[baseline[0]].name, "Calculator");

        // With frecency boost on Chrome, "c" floats Chrome to #1 immediately.
        let boosted = matcher.search_with_frecency(
            &entries,
            "c",
            5,
            |_| false,
            |e| if e.name == "Chrome" { 2_400 } else { 0 },
        );
        assert_eq!(entries[boosted[0]].name, "Chrome");

        // Explicit exact match ("code") still beats Chrome's frecency boost.
        let exact = matcher.search_with_frecency(
            &entries,
            "code",
            5,
            |_| false,
            |e| if e.name == "Chrome" { 8_000 } else { 0 },
        );
        assert_eq!(entries[exact[0]].name, "Code");
    }
}
