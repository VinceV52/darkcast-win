use std::cmp::Ordering as CmpOrdering;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use directories::UserDirs;
use eframe::egui;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as NucleoConfig, Matcher, Utf32Str};
use walkdir::WalkDir;

use crate::config::{FileSearchConfig, expand_search_dir_path};
use crate::modules::{
    LauncherModule, ModuleAction, ModuleDescriptor, ModuleResult, ModuleResultKind,
};
use crate::win32;

const MAX_RESULTS: usize = 15;
const LIVE_PROGRESS_STRIDE: usize = 256;
const IDLE_EVICTION_TTL: Duration = Duration::from_secs(5 * 60);

/// Prefix for `execute()` action IDs requesting File Explorer reveal (`Ctrl + Enter`).
pub const ACTION_REVEAL_PREFIX: &str = "reveal:";
/// Prefix for `execute()` action IDs requesting clipboard path copy (`Ctrl + C`).
pub const ACTION_COPY_PREFIX: &str = "copy:";

static INDEXED_FILE_COUNT: AtomicUsize = AtomicUsize::new(0);
static IS_SCANNING: AtomicBool = AtomicBool::new(false);
static IS_LOADED: AtomicBool = AtomicBool::new(false);
static INDEX_GENERATION: AtomicU64 = AtomicU64::new(0);

struct FileSearchHostContext {
    config: FileSearchConfig,
    ctx: Option<egui::Context>,
}

static HOST_CONTEXT: OnceLock<Mutex<FileSearchHostContext>> = OnceLock::new();

fn host_mutex() -> &'static Mutex<FileSearchHostContext> {
    HOST_CONTEXT.get_or_init(|| {
        Mutex::new(FileSearchHostContext {
            config: FileSearchConfig::default(),
            ctx: None,
        })
    })
}

/// Supplies `[file_search]` config and `egui::Context` to the host slot without spawning threads
/// or allocating any index memory (zero RAM while disabled or idle).
pub fn configure_host(config: FileSearchConfig, ctx: egui::Context) {
    if let Ok(mut guard) = host_mutex().lock() {
        guard.config = config;
        guard.ctx = Some(ctx);
    }
}

fn current_host() -> (FileSearchConfig, Option<egui::Context>) {
    if let Ok(guard) = host_mutex().lock() {
        return (guard.config.clone(), guard.ctx.clone());
    }
    (FileSearchConfig::default(), None)
}

/// Returns the current count of indexed files/folders (0 while disabled, unloaded, or evicted).
pub fn indexed_file_count() -> usize {
    INDEXED_FILE_COUNT.load(Ordering::Relaxed)
}

/// Returns `true` while a background folder scan is currently in flight.
pub fn is_indexing() -> bool {
    IS_SCANNING.load(Ordering::Relaxed)
}

/// Returns `true` when the in-memory file index is currently populated.
pub fn is_loaded() -> bool {
    IS_LOADED.load(Ordering::Relaxed)
}

/// Monotonic generation counter bumped whenever the in-memory index finishes updating or clears.
pub fn index_generation() -> u64 {
    INDEX_GENERATION.load(Ordering::Acquire)
}

/// Compact in-memory file/folder index entry (no duplicate lowercase string allocation).
#[derive(Debug, Clone)]
pub struct FileEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
}

struct FileMatcherState {
    matcher: Matcher,
    buf: Vec<char>,
    lower_buf: String,
}

struct ScanController {
    loaded: bool,
    scanning: bool,
    disabled: bool,
    last_used: Option<Instant>,
    scan_cancel: Option<Arc<AtomicBool>>,
    scan_thread: Option<JoinHandle<()>>,
}

/// Pluggable Scoped File Search module (`default_enabled: false`, `/f` slash command).
///
/// Memory-optimized Zero-RAM Lifecycle:
/// - Never constructed when disabled (`default_enabled: false`).
/// - `on_enable()` does NOT scan folders at startup; the index stays `Vec::new()` (0 MB) until
///   the user first invokes `/f`.
/// - First `/f` spawns a single background thread to walk configured `search_dirs` with pruned
///   `walkdir` traversal, shrinks the `Vec<FileEntry>` to fit, and calls `SetProcessWorkingSetSize`
///   to immediately release temporary scan allocations back to Windows.
/// - Tracks `last_used` on every `/f` query and automatically evicts the index (`Vec::new()` +
///   `shrink_to_fit()` + `SetProcessWorkingSetSize`) after 5 minutes of inactivity (both via a
///   zero-CPU `Condvar::wait_timeout` on the worker thread and on `on_palette_hide()`).
/// - `on_disable()` cancels any in-flight scan/watcher, drops the index, and trims working set.
pub struct FileSearchModule {
    index: Arc<RwLock<Vec<FileEntry>>>,
    home_dir: Option<PathBuf>,
    controller: Arc<Mutex<ScanController>>,
    wake_cv: Arc<Condvar>,
    idle_ttl: Duration,
    matcher: Mutex<FileMatcherState>,
}

impl FileSearchModule {
    pub const DESCRIPTOR: ModuleDescriptor = ModuleDescriptor {
        id: "file_search",
        name: "File Search",
        description: "Fast, scoped fuzzy search across your personal folders",
        slash_command: Some("f"),
        default_enabled: false,
        immediate_slash: false,
        constructor: Self::build,
    };

    pub fn new() -> Self {
        Self::with_idle_ttl(IDLE_EVICTION_TTL)
    }

    fn with_idle_ttl(idle_ttl: Duration) -> Self {
        let home_dir = UserDirs::new().map(|u| u.home_dir().to_path_buf());
        Self {
            index: Arc::new(RwLock::new(Vec::new())),
            home_dir,
            controller: Arc::new(Mutex::new(ScanController {
                loaded: false,
                scanning: false,
                disabled: false,
                last_used: None,
                scan_cancel: None,
                scan_thread: None,
            })),
            wake_cv: Arc::new(Condvar::new()),
            idle_ttl,
            matcher: Mutex::new(FileMatcherState {
                matcher: Matcher::new(NucleoConfig::DEFAULT),
                buf: Vec::with_capacity(128),
                lower_buf: String::with_capacity(128),
            }),
        }
    }

    fn build() -> Box<dyn LauncherModule> {
        Box::new(Self::new())
    }

    fn cancel_and_join_worker(&self) {
        let (old_cancel, old_handle) = {
            let mut ctrl = self.controller.lock().unwrap_or_else(|e| e.into_inner());
            ctrl.scanning = false;
            (ctrl.scan_cancel.take(), ctrl.scan_thread.take())
        };
        if let Some(cancel) = old_cancel {
            cancel.store(true, Ordering::SeqCst);
        }
        self.wake_cv.notify_all();
        if let Some(handle) = old_handle {
            let _ = handle.join();
        }
    }

    fn start_background_scan(&self, config: FileSearchConfig, ctx: Option<egui::Context>) {
        self.cancel_and_join_worker();

        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_worker = Arc::clone(&cancel);
        let index_worker = Arc::clone(&self.index);
        let controller_worker = Arc::clone(&self.controller);
        let wake_cv_worker = Arc::clone(&self.wake_cv);
        let idle_ttl = self.idle_ttl;

        {
            let mut ctrl = self.controller.lock().unwrap_or_else(|e| e.into_inner());
            if ctrl.disabled {
                return;
            }
            ctrl.scanning = true;
            ctrl.last_used.get_or_insert_with(Instant::now);
            ctrl.scan_cancel = Some(cancel);
        }

        IS_SCANNING.store(true, Ordering::Relaxed);
        if let Some(c) = &ctx {
            c.request_repaint();
        }

        let handle = thread::Builder::new()
            .name("darkcast-file-search".to_string())
            .spawn(move || {
                let mut entries =
                    walk_scoped_dirs(&config, &cancel_worker, Some(&INDEXED_FILE_COUNT));
                if cancel_worker.load(Ordering::Acquire) {
                    drop(entries);
                    return;
                }

                entries.shrink_to_fit();
                let count = entries.len();

                if let Ok(mut guard) = index_worker.write() {
                    let old = std::mem::replace(&mut *guard, entries);
                    drop(old);
                }

                {
                    let mut ctrl = controller_worker.lock().unwrap_or_else(|e| e.into_inner());
                    if cancel_worker.load(Ordering::Acquire) || ctrl.disabled {
                        drop(ctrl);
                        clear_index_and_trim(&index_worker, ctx.as_ref());
                        return;
                    }
                    ctrl.loaded = true;
                    ctrl.scanning = false;
                    ctrl.last_used.get_or_insert_with(Instant::now);
                }

                INDEXED_FILE_COUNT.store(count, Ordering::Relaxed);
                IS_LOADED.store(true, Ordering::Relaxed);
                IS_SCANNING.store(false, Ordering::Relaxed);
                INDEX_GENERATION.fetch_add(1, Ordering::Release);

                // Release temporary walkdir/dedup allocator memory back to Windows immediately.
                win32::trim_working_set();

                if let Some(c) = &ctx {
                    c.request_repaint();
                }

                // Nothing to evict if the configured folders yielded zero entries.
                if count == 0 {
                    return;
                }

                // Transition this single worker thread into a zero-CPU kernel wait until either
                // `idle_ttl` passes without `/f` queries or we are cancelled/disabled/reloaded.
                loop {
                    let mut ctrl = controller_worker.lock().unwrap_or_else(|e| e.into_inner());
                    if cancel_worker.load(Ordering::Acquire) || ctrl.disabled || !ctrl.loaded {
                        break;
                    }
                    let elapsed = ctrl.last_used.map_or(idle_ttl, |t| t.elapsed());
                    if elapsed >= idle_ttl {
                        ctrl.loaded = false;
                        ctrl.last_used = None;
                        drop(ctrl);
                        clear_index_and_trim(&index_worker, ctx.as_ref());
                        break;
                    }
                    let remaining = idle_ttl.saturating_sub(elapsed);
                    let (guard, _) = wake_cv_worker
                        .wait_timeout(ctrl, remaining)
                        .unwrap_or_else(|e| e.into_inner());
                    drop(guard);
                }
            })
            .ok();

        let mut ctrl = self.controller.lock().unwrap_or_else(|e| e.into_inner());
        if handle.is_some() {
            ctrl.scan_thread = handle;
        } else {
            ctrl.scanning = false;
            ctrl.scan_cancel = None;
            IS_SCANNING.store(false, Ordering::Relaxed);
        }
    }

    /// Evicts the in-memory index immediately if populated and idle for at least `self.idle_ttl`.
    fn evict_if_idle(&self) -> bool {
        let should_evict = {
            let mut ctrl = self.controller.lock().unwrap_or_else(|e| e.into_inner());
            if ctrl.loaded
                && !ctrl.scanning
                && ctrl
                    .last_used
                    .is_some_and(|t| t.elapsed() >= self.idle_ttl)
            {
                ctrl.loaded = false;
                ctrl.last_used = None;
                true
            } else {
                false
            }
        };

        if should_evict {
            self.wake_cv.notify_all();
            let (_, ctx) = current_host();
            clear_index_and_trim(&self.index, ctx.as_ref());
        }
        should_evict
    }
}

fn clear_index_and_trim(index: &RwLock<Vec<FileEntry>>, ctx: Option<&egui::Context>) {
    if let Ok(mut guard) = index.write() {
        let old = std::mem::take(&mut *guard);
        guard.shrink_to_fit();
        drop(old);
    }
    INDEXED_FILE_COUNT.store(0, Ordering::Relaxed);
    IS_LOADED.store(false, Ordering::Relaxed);
    IS_SCANNING.store(false, Ordering::Relaxed);
    INDEX_GENERATION.fetch_add(1, Ordering::Release);
    win32::trim_working_set();
    if let Some(c) = ctx {
        c.request_repaint();
    }
}

impl Drop for FileSearchModule {
    fn drop(&mut self) {
        let already_disabled = self
            .controller
            .lock()
            .map(|c| c.disabled)
            .unwrap_or(false);
        if !already_disabled {
            self.on_disable();
        }
    }
}

impl LauncherModule for FileSearchModule {
    fn on_enable(&mut self) {
        // Zero startup overhead: stay completely empty (0 MB, zero threads) until first `/f`.
        let mut ctrl = self.controller.lock().unwrap_or_else(|e| e.into_inner());
        ctrl.disabled = false;
        ctrl.loaded = false;
        ctrl.scanning = false;
        ctrl.last_used = None;
        INDEXED_FILE_COUNT.store(0, Ordering::Relaxed);
        IS_LOADED.store(false, Ordering::Relaxed);
        IS_SCANNING.store(false, Ordering::Relaxed);
    }

    fn on_disable(&mut self) {
        {
            let mut ctrl = self.controller.lock().unwrap_or_else(|e| e.into_inner());
            ctrl.disabled = true;
            ctrl.loaded = false;
            ctrl.last_used = None;
        }
        self.cancel_and_join_worker();
        clear_index_and_trim(&self.index, None);
    }

    fn on_palette_hide(&mut self) {
        let _ = self.evict_if_idle();
    }

    fn on_reload(&mut self) {
        let should_reload = {
            let ctrl = self.controller.lock().unwrap_or_else(|e| e.into_inner());
            !ctrl.disabled && (ctrl.loaded || ctrl.scanning)
        };
        if !should_reload {
            return;
        }
        let (config, ctx) = current_host();
        self.start_background_scan(config, ctx);
    }

    fn query(&self, input: &str, is_slash_mode: bool) -> Vec<ModuleResult> {
        if !is_slash_mode {
            return Vec::new();
        }

        let (needs_scan, is_currently_scanning) = {
            let mut ctrl = self.controller.lock().unwrap_or_else(|e| e.into_inner());
            if ctrl.disabled {
                return Vec::new();
            }
            ctrl.last_used = Some(Instant::now());
            if !ctrl.loaded && !ctrl.scanning {
                (true, true)
            } else {
                (false, ctrl.scanning)
            }
        };

        if needs_scan {
            let (config, ctx) = current_host();
            self.start_background_scan(config, ctx);
        }

        let Ok(entries) = self.index.read() else {
            return Vec::new();
        };

        if entries.is_empty() {
            if is_currently_scanning || is_indexing() {
                let found = indexed_file_count();
                let subtitle = if found > 0 {
                    format!("Scanning personal folders ({found} items found so far)")
                } else {
                    "Scanning your personal folders in the background".to_string()
                };
                return vec![ModuleResult {
                    module_id: Self::DESCRIPTOR.id,
                    action_id: String::new(),
                    title: "Indexing folders...".to_string(),
                    subtitle,
                    badge: "Indexing".to_string(),
                    kind: ModuleResultKind::Standard,
                    preview: None,
                    score: 0,
                }];
            }
            return Vec::new();
        }

        let Ok(mut state) = self.matcher.lock() else {
            return Vec::new();
        };

        query_entries(&entries, input, self.home_dir.as_deref(), &mut state)
    }

    fn execute(&mut self, action_id: &str) -> ModuleAction {
        if let Some(path_str) = action_id.strip_prefix(ACTION_REVEAL_PREFIX) {
            if path_str.is_empty() {
                return ModuleAction::None;
            }
            let _ = win32::reveal_in_explorer(Path::new(path_str));
            return ModuleAction::Hide;
        }

        if let Some(path_str) = action_id.strip_prefix(ACTION_COPY_PREFIX) {
            if path_str.is_empty() {
                return ModuleAction::None;
            }
            return ModuleAction::CopyAndHide(path_str.to_string());
        }

        if action_id.is_empty() {
            return ModuleAction::None;
        }
        let _ = win32::shell_execute_open(Path::new(action_id));
        ModuleAction::Hide
    }
}

/// Walks all configured `search_dirs` using `walkdir` with early `filter_entry` pruning of
/// `excluded_dirs`, respecting `max_depth`, `max_files`, and the cooperative `cancel` flag.
pub fn walk_scoped_dirs(
    config: &FileSearchConfig,
    cancel: &AtomicBool,
    progress_counter: Option<&AtomicUsize>,
) -> Vec<FileEntry> {
    let excluded_lower: HashSet<String> = config
        .excluded_dirs
        .iter()
        .map(|d| d.trim().to_ascii_lowercase())
        .filter(|d| !d.is_empty())
        .collect();

    let max_depth = config.max_depth.max(1);
    let max_files = config.max_files;
    if max_files == 0 {
        return Vec::new();
    }

    let mut roots: Vec<PathBuf> = Vec::with_capacity(config.search_dirs.len());
    for raw in &config.search_dirs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let expanded = expand_search_dir_path(trimmed);
        if expanded.is_dir()
            && !roots
                .iter()
                .any(|r| r.to_string_lossy().eq_ignore_ascii_case(&expanded.to_string_lossy()))
        {
            roots.push(expanded);
        }
    }

    let mut entries = Vec::with_capacity(max_files.min(2048));
    let mut seen_paths: HashSet<String> = HashSet::new();
    let dedup_needed = roots.len() > 1;

    for root in roots {
        if cancel.load(Ordering::Relaxed) || entries.len() >= max_files {
            break;
        }

        let walker = WalkDir::new(&root)
            .max_depth(max_depth)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| {
                if cancel.load(Ordering::Relaxed) {
                    return false;
                }
                if entry.depth() == 0 {
                    return true;
                }
                if entry.file_type().is_dir()
                    && let Some(name) = entry.file_name().to_str()
                    && excluded_lower.contains(&name.to_ascii_lowercase())
                {
                    return false;
                }
                true
            });

        for item in walker {
            if cancel.load(Ordering::Relaxed) || entries.len() >= max_files {
                break;
            }
            let Ok(entry) = item else {
                continue;
            };
            if entry.depth() == 0 {
                continue;
            }

            let name = entry.file_name().to_string_lossy().into_owned();
            if name.is_empty() {
                continue;
            }

            let is_dir = entry.file_type().is_dir();
            let path = entry.into_path();

            if dedup_needed {
                let key = path.to_string_lossy().to_ascii_lowercase();
                if !seen_paths.insert(key) {
                    continue;
                }
            }

            entries.push(FileEntry { name, path, is_dir });

            if let Some(counter) = progress_counter
                && entries.len().is_multiple_of(LIVE_PROGRESS_STRIDE)
            {
                counter.store(entries.len(), Ordering::Relaxed);
            }
        }
    }

    drop(seen_paths);
    entries.shrink_to_fit();
    entries
}

/// Zero-allocation case-insensitive ASCII comparison for deterministic tie-breaking.
fn cmp_name_ignore_case(a: &str, b: &str) -> CmpOrdering {
    for (ba, bb) in a.bytes().zip(b.bytes()) {
        let ord = ba.to_ascii_lowercase().cmp(&bb.to_ascii_lowercase());
        if ord != CmpOrdering::Equal {
            return ord;
        }
    }
    a.len().cmp(&b.len())
}

fn query_entries(
    entries: &[FileEntry],
    input: &str,
    home_dir: Option<&Path>,
    state: &mut FileMatcherState,
) -> Vec<ModuleResult> {
    let needle = input.trim();

    if needle.is_empty() {
        // Show the top ~15 shallowest/shortest-path entries when `/f ` has no query yet.
        let mut ranked: Vec<(usize, usize)> = entries
            .iter()
            .enumerate()
            .map(|(idx, e)| (e.path.as_os_str().len(), idx))
            .collect();
        if ranked.len() > MAX_RESULTS {
            ranked.select_nth_unstable_by(MAX_RESULTS, |(la, ia), (lb, ib)| {
                la.cmp(lb)
                    .then_with(|| cmp_name_ignore_case(&entries[*ia].name, &entries[*ib].name))
            });
            ranked.truncate(MAX_RESULTS);
        }
        ranked.sort_by(|(la, ia), (lb, ib)| {
            la.cmp(lb)
                .then_with(|| cmp_name_ignore_case(&entries[*ia].name, &entries[*ib].name))
        });

        return ranked
            .into_iter()
            .enumerate()
            .map(|(rank, (_, idx))| {
                entry_to_result(&entries[idx], home_dir, 50_000 - rank as i64)
            })
            .collect();
    }

    let needle_lower = needle.to_lowercase();
    let pattern = Pattern::parse(needle, CaseMatching::Ignore, Normalization::Smart);
    let FileMatcherState {
        matcher,
        buf,
        lower_buf,
    } = state;

    let mut scored: Vec<(i64, usize)> = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        buf.clear();
        let hay = Utf32Str::new(&entry.name, buf);
        let Some(fuzzy_score) = pattern.score(hay, matcher) else {
            continue;
        };

        let score = compute_match_score(entry, &needle_lower, fuzzy_score, lower_buf);
        scored.push((score, idx));
    }

    if scored.len() > MAX_RESULTS {
        scored.select_nth_unstable_by(MAX_RESULTS, |(sa, ia), (sb, ib)| {
            sb.cmp(sa)
                .then_with(|| {
                    entries[*ia]
                        .path
                        .as_os_str()
                        .len()
                        .cmp(&entries[*ib].path.as_os_str().len())
                })
                .then_with(|| cmp_name_ignore_case(&entries[*ia].name, &entries[*ib].name))
        });
        scored.truncate(MAX_RESULTS);
    }

    scored.sort_by(|(sa, ia), (sb, ib)| {
        sb.cmp(sa)
            .then_with(|| {
                entries[*ia]
                    .path
                    .as_os_str()
                    .len()
                    .cmp(&entries[*ib].path.as_os_str().len())
            })
            .then_with(|| cmp_name_ignore_case(&entries[*ia].name, &entries[*ib].name))
    });

    scored
        .into_iter()
        .map(|(score, idx)| entry_to_result(&entries[idx], home_dir, score))
        .collect()
}

/// Computes a composite ranking score on the fly using a reusable scratch buffer (zero per-entry
/// heap allocations), prioritizing exact matches, prefix matches, substrings, and shorter paths.
fn compute_match_score(
    entry: &FileEntry,
    needle_lower: &str,
    fuzzy_score: u32,
    lower_buf: &mut String,
) -> i64 {
    let mut total = i64::from(fuzzy_score) * 4;

    lower_buf.clear();
    if entry.name.is_ascii() {
        lower_buf.push_str(&entry.name);
        lower_buf.make_ascii_lowercase();
    } else {
        for ch in entry.name.chars() {
            for lc in ch.to_lowercase() {
                lower_buf.push(lc);
            }
        }
    }

    let name_lower = lower_buf.as_str();
    let stem_lower = if entry.is_dir {
        name_lower
    } else {
        name_lower
            .rsplit_once('.')
            .map(|(stem, _)| stem)
            .filter(|stem| !stem.is_empty())
            .unwrap_or(name_lower)
    };

    if name_lower == needle_lower || stem_lower == needle_lower {
        total += 50_000;
    } else if name_lower.starts_with(needle_lower) {
        total += 20_000;
    } else if name_lower.contains(needle_lower) {
        total += 5_000;
    }

    // Favor tighter filenames and shallower/shorter paths without overwhelming match tiers.
    let name_penalty = (entry.name.len() as i64 * 6).min(1_500);
    let path_penalty = (entry.path.as_os_str().len() as i64 * 3).min(2_500);
    total - name_penalty - path_penalty
}

fn entry_to_result(entry: &FileEntry, home_dir: Option<&Path>, score: i64) -> ModuleResult {
    ModuleResult {
        module_id: FileSearchModule::DESCRIPTOR.id,
        action_id: entry.path.to_string_lossy().into_owned(),
        title: entry.name.clone(),
        subtitle: format_parent_subtitle(&entry.path, home_dir),
        badge: format_badge(&entry.path, entry.is_dir),
        kind: ModuleResultKind::Standard,
        preview: None,
        score,
    }
}

/// Formats the parent directory path of `path`, replacing the user's home directory prefix with `~`.
pub fn format_parent_subtitle(path: &Path, home_dir: Option<&Path>) -> String {
    let parent = path.parent().unwrap_or(path);
    let parent_str = parent.to_string_lossy();
    shorten_home_prefix(&parent_str, home_dir)
}

/// Replaces a leading `home_dir` prefix in `path_str` with `~` (case-insensitive on Windows).
pub fn shorten_home_prefix(path_str: &str, home_dir: Option<&Path>) -> String {
    if let Some(home) = home_dir {
        let home_cow = home.to_string_lossy();
        let home_trimmed = home_cow.trim_end_matches(['\\', '/']);
        if !home_trimmed.is_empty() {
            if path_str.eq_ignore_ascii_case(home_trimmed) {
                return "~".to_string();
            }
            if path_str.len() > home_trimmed.len()
                && path_str.is_char_boundary(home_trimmed.len())
                && path_str[..home_trimmed.len()].eq_ignore_ascii_case(home_trimmed)
            {
                let rest = &path_str[home_trimmed.len()..];
                if rest.starts_with('\\') || rest.starts_with('/') {
                    return format!("~{rest}");
                }
            }
        }
    }
    path_str.to_string()
}

/// Formats the right-hand badge: uppercase file extension (e.g. `PDF`, `MD`, `ZIP`) or `Folder`.
pub fn format_badge(path: &Path, is_dir: bool) -> String {
    if is_dir {
        return "Folder".to_string();
    }
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let trimmed = ext.trim();
        if !trimmed.is_empty() {
            let upper = trimmed.to_ascii_uppercase();
            if upper.chars().count() > 8 {
                return upper.chars().take(8).collect();
            }
            return upper;
        }
    }
    "FILE".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{CommandRoute, CommandRouter};
    use crate::config::Config;
    use crate::modules::ModuleRegistry;
    use std::fs;
    use std::sync::Mutex as StdMutex;

    /// Serializes lifecycle tests that share module-level `HOST_CONTEXT` / global status atomics.
    static LIFECYCLE_TEST_LOCK: StdMutex<()> = StdMutex::new(());

    #[test]
    fn file_search_module_is_disabled_by_default_and_hidden_from_commands() {
        let cfg = Config::default();
        let mut reg = ModuleRegistry::new();
        reg.register(FileSearchModule::DESCRIPTOR, &cfg);

        assert!(!reg.is_enabled("file_search"));
        assert!(reg.query_slash("f", "readme").is_none());

        let mut router = CommandRouter::new();
        let CommandRoute::Picker(items) = router.route("/", &reg) else {
            panic!("bare `/` should return Picker");
        };
        assert!(!items.iter().any(|c| c.slash == "/f"));
    }

    #[test]
    fn walk_scoped_dirs_prunes_excluded_dirs_and_respects_depth_and_max_files() {
        let root = std::env::temp_dir().join(format!(
            "darkcast_file_search_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("docs\\nested")).unwrap();
        fs::create_dir_all(root.join("node_modules\\pkg")).unwrap();
        fs::create_dir_all(root.join("target\\debug")).unwrap();
        fs::create_dir_all(root.join(".git\\objects")).unwrap();
        fs::create_dir_all(root.join("a\\b\\c\\d")).unwrap();

        fs::write(root.join("notes.md"), b"hello").unwrap();
        fs::write(root.join("docs\\report.pdf"), b"pdf").unwrap();
        fs::write(root.join("docs\\nested\\archive.zip"), b"zip").unwrap();
        fs::write(root.join("node_modules\\pkg\\index.js"), b"js").unwrap();
        fs::write(root.join("target\\debug\\app.exe"), b"exe").unwrap();
        fs::write(root.join(".git\\objects\\blob"), b"git").unwrap();
        fs::write(root.join("a\\b\\c\\d\\too_deep.txt"), b"deep").unwrap();

        let cfg = FileSearchConfig {
            search_dirs: vec![root.to_string_lossy().to_string()],
            excluded_dirs: FileSearchConfig::DEFAULT_EXCLUDED_DIRS
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            max_depth: 3,
            max_files: 15_000,
        };

        let cancel = AtomicBool::new(false);
        let entries = walk_scoped_dirs(&cfg, &cancel, None);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();

        assert!(names.contains(&"notes.md"));
        assert!(names.contains(&"report.pdf"));
        assert!(names.contains(&"archive.zip"));
        assert!(names.contains(&"docs"));
        assert!(!names.contains(&"node_modules"));
        assert!(!names.contains(&"index.js"));
        assert!(!names.contains(&"target"));
        assert!(!names.contains(&"app.exe"));
        assert!(!names.contains(&".git"));
        assert!(!names.contains(&"blob"));
        assert!(!names.contains(&"too_deep.txt"));

        // Safety cap max_files
        let capped_cfg = FileSearchConfig {
            max_files: 3,
            ..cfg.clone()
        };
        let capped = walk_scoped_dirs(&capped_cfg, &cancel, None);
        assert_eq!(capped.len(), 3);

        // Pre-cancelled flag yields zero entries
        let pre_cancelled = AtomicBool::new(true);
        let empty = walk_scoped_dirs(&cfg, &pre_cancelled, None);
        assert!(empty.is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fuzzy_query_prioritizes_exact_prefix_shorter_paths_and_caps_results() {
        let home = PathBuf::from(r"C:\Users\Alice");
        let entries = vec![
            FileEntry {
                name: "my_deep_budget_notes.txt".to_string(),
                path: PathBuf::from(
                    r"C:\Users\Alice\Documents\Work\2026\Q4\my_deep_budget_notes.txt",
                ),
                is_dir: false,
            },
            FileEntry {
                name: "budget_2026.xlsx".to_string(),
                path: PathBuf::from(r"C:\Users\Alice\Documents\budget_2026.xlsx"),
                is_dir: false,
            },
            FileEntry {
                name: "budget.pdf".to_string(),
                path: PathBuf::from(r"C:\Users\Alice\Desktop\budget.pdf"),
                is_dir: false,
            },
            FileEntry {
                name: "Budget".to_string(),
                path: PathBuf::from(r"C:\Users\Alice\Documents\Archive\2025\Budget"),
                is_dir: true,
            },
        ];

        let mut state = FileMatcherState {
            matcher: Matcher::new(NucleoConfig::DEFAULT),
            buf: Vec::new(),
            lower_buf: String::new(),
        };

        let hits = query_entries(&entries, "budget", Some(&home), &mut state);
        assert_eq!(hits.len(), 4);
        assert_eq!(hits[0].title, "budget.pdf");
        assert_eq!(hits[0].subtitle, r"~\Desktop");
        assert_eq!(hits[0].badge, "PDF");

        assert_eq!(hits[1].title, "Budget");
        assert_eq!(hits[1].subtitle, r"~\Documents\Archive\2025");
        assert_eq!(hits[1].badge, "Folder");

        assert_eq!(hits[2].title, "budget_2026.xlsx");
        assert_eq!(hits[2].badge, "XLSX");

        assert_eq!(hits[3].title, "my_deep_budget_notes.txt");
    }

    #[test]
    fn subtitle_shortens_home_dir_and_respects_boundaries() {
        let home = Path::new(r"C:\Users\Alice");
        assert_eq!(
            format_parent_subtitle(Path::new(r"C:\Users\Alice\Desktop\doc.md"), Some(home)),
            r"~\Desktop"
        );
        assert_eq!(
            format_parent_subtitle(Path::new(r"c:\users\alice\note.txt"), Some(home)),
            "~"
        );
        assert_eq!(
            format_parent_subtitle(Path::new(r"C:\Users\Alice2\Desktop\doc.md"), Some(home)),
            r"C:\Users\Alice2\Desktop"
        );
        assert_eq!(format_badge(Path::new("notes.md"), false), "MD");
        assert_eq!(format_badge(Path::new("archive.zip"), false), "ZIP");
        assert_eq!(format_badge(Path::new("Projects"), true), "Folder");
    }

    #[test]
    fn execute_copy_action_returns_copy_and_hide() {
        let _guard = LIFECYCLE_TEST_LOCK.lock().unwrap();
        let mut module = FileSearchModule::new();
        assert_eq!(
            module.execute("copy:C:\\Users\\Alice\\Desktop\\demo.pdf"),
            ModuleAction::CopyAndHide(r"C:\Users\Alice\Desktop\demo.pdf".to_string())
        );
        assert_eq!(module.execute(""), ModuleAction::None);
        module.on_disable();
        assert_eq!(module.index.read().unwrap().len(), 0);
        assert_eq!(module.index.read().unwrap().capacity(), 0);
    }

    #[test]
    fn lazy_load_on_first_query_reload_only_when_loaded_and_disable_clears() {
        let _guard = LIFECYCLE_TEST_LOCK.lock().unwrap();
        let root = std::env::temp_dir().join(format!(
            "darkcast_file_search_lifecycle_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("alpha.md"), b"a").unwrap();

        let cfg = FileSearchConfig {
            search_dirs: vec![root.to_string_lossy().to_string()],
            excluded_dirs: vec!["node_modules".to_string()],
            max_depth: 4,
            max_files: 100,
        };
        if let Ok(mut guard) = host_mutex().lock() {
            guard.config = cfg;
            guard.ctx = None;
        }

        let mut app_cfg = Config::default();
        app_cfg.modules.set_enabled("file_search", false);
        let mut reg = ModuleRegistry::new();
        reg.register(FileSearchModule::DESCRIPTOR, &app_cfg);
        assert!(!reg.is_enabled("file_search"));

        // Enable -> zero startup scan; stays unloaded (0 files, not scanning).
        assert!(reg.set_enabled("file_search", true));
        assert!(!is_loaded());
        assert!(!is_indexing());
        assert_eq!(indexed_file_count(), 0);

        // /reload while unloaded must NOT trigger a scan.
        reg.notify_reload();
        assert!(!is_loaded());
        assert!(!is_indexing());
        assert_eq!(indexed_file_count(), 0);

        // First /f query lazily triggers background scan (may show Indexing status row first).
        let _first = reg.query_slash("f", "alpha").expect("module enabled");
        for _ in 0..100 {
            if is_loaded() && !is_indexing() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(is_loaded());
        let hits = reg.query_slash("f", "alpha").expect("module enabled");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "alpha.md");
        assert_eq!(hits[0].badge, "MD");

        // Add another file and trigger /reload -> refreshes because index IS loaded.
        fs::write(root.join("beta.pdf"), b"b").unwrap();
        let gen_before = index_generation();
        reg.notify_reload();
        for _ in 0..100 {
            if index_generation() > gen_before && !is_indexing() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let beta_hits = reg.query_slash("f", "beta").expect("module enabled");
        assert_eq!(beta_hits.len(), 1);
        assert_eq!(beta_hits[0].badge, "PDF");

        // Disable -> cancels watcher, clears & drops index, hides /f.
        assert!(reg.set_enabled("file_search", false));
        assert!(!reg.is_enabled("file_search"));
        assert!(reg.query_slash("f", "alpha").is_none());
        assert!(!is_loaded());
        assert_eq!(indexed_file_count(), 0);
        assert!(!is_indexing());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn idle_eviction_drops_index_and_reloads_on_next_query() {
        let _guard = LIFECYCLE_TEST_LOCK.lock().unwrap();
        let root = std::env::temp_dir().join(format!(
            "darkcast_file_search_evict_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("ephemeral.txt"), b"hi").unwrap();

        let cfg = FileSearchConfig {
            search_dirs: vec![root.to_string_lossy().to_string()],
            excluded_dirs: Vec::new(),
            max_depth: 4,
            max_files: 100,
        };
        if let Ok(mut guard) = host_mutex().lock() {
            guard.config = cfg;
            guard.ctx = None;
        }

        let mut module = FileSearchModule::with_idle_ttl(Duration::from_millis(80));
        module.on_enable();

        // Trigger lazy load via /f
        let _ = module.query("ephemeral", true);
        for _ in 0..100 {
            if is_loaded() && !is_indexing() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(is_loaded());
        assert_eq!(module.index.read().unwrap().len(), 1);

        // Wait past idle TTL -> auto-eviction clears and drops Vec<FileEntry>.
        for _ in 0..60 {
            if !is_loaded() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        assert!(!is_loaded());
        assert_eq!(indexed_file_count(), 0);
        assert_eq!(module.index.read().unwrap().len(), 0);
        assert_eq!(module.index.read().unwrap().capacity(), 0);

        // Subsequent /f seamlessly lazy-loads again.
        let _ = module.query("ephemeral", true);
        for _ in 0..100 {
            if is_loaded() && !is_indexing() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let hits = module.query("ephemeral", true);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "ephemeral.txt");

        module.on_disable();
        let _ = fs::remove_dir_all(&root);
    }
}
