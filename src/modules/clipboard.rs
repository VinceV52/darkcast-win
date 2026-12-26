use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as NucleoConfig, Matcher, Utf32Str};
use rusqlite::{Connection, params};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetMessageW,
    GetWindowLongPtrW, HWND_MESSAGE, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    SetWindowLongPtrW, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLIPBOARDUPDATE,
    WM_DESTROY, WNDCLASSW,
};
use windows::core::w;

use crate::config::{ClipboardConfig, Config};
use crate::modules::{
    LauncherModule, ModuleAction, ModuleDescriptor, ModuleResult, ModuleResultKind,
};
use crate::win32;

const WM_SHUTDOWN_CLIPBOARD: u32 = WM_APP + 10;
const MAX_CLIP_BYTES: usize = 65_536;

struct ClipboardHostContext {
    config: ClipboardConfig,
    ctx: egui::Context,
}

static HOST_CONTEXT: OnceLock<Mutex<ClipboardHostContext>> = OnceLock::new();

/// Supplies the `egui::Context` and `ClipboardConfig` for lazy `ClipboardModule` construction.
/// Does NOT spawn threads or allocate storage; disabled clipboard stays strictly zero-RAM.
pub fn configure_host(config: ClipboardConfig, ctx: egui::Context) {
    if let Some(slot) = HOST_CONTEXT.get() {
        if let Ok(mut guard) = slot.lock() {
            guard.config = config;
            guard.ctx = ctx;
        }
    } else {
        let _ = HOST_CONTEXT.set(Mutex::new(ClipboardHostContext { config, ctx }));
    }
}

fn current_host() -> (ClipboardConfig, Option<egui::Context>) {
    if let Some(slot) = HOST_CONTEXT.get()
        && let Ok(guard) = slot.lock()
    {
        return (guard.config.clone(), Some(guard.ctx.clone()));
    }
    (ClipboardConfig::default(), None)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardEntry {
    pub text: String,
    pub preview: String,
    pub char_count: usize,
    pub line_count: usize,
    pub timestamp_secs: i64,
}

impl ClipboardEntry {
    pub fn new(text: String, timestamp_secs: i64) -> Self {
        let char_count = text.chars().count();
        let line_count = text.lines().count().max(1);
        let preview = build_preview(&text, 96);
        Self {
            text,
            preview,
            char_count,
            line_count,
            timestamp_secs,
        }
    }
}

fn build_preview(text: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(max_chars.min(text.len()) + 3);
    let mut prev_ws = false;
    let mut count = 0usize;

    for ch in text.trim().chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                if count >= max_chars {
                    out.push('…');
                    break;
                }
                out.push(' ');
                count += 1;
                prev_ws = true;
            }
        } else {
            if count >= max_chars {
                out.push('…');
                break;
            }
            out.push(ch);
            count += 1;
            prev_ws = false;
        }
    }
    out
}

fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn format_relative_age(timestamp_secs: i64) -> String {
    let now = unix_now_secs();
    let diff = (now - timestamp_secs).max(0);
    if diff < 60 {
        "just now".to_string()
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3600)
    } else {
        format!("{}d ago", diff / 86_400)
    }
}

/// In-memory clipboard history store with optional SQLite persistence.
pub struct ClipboardStore {
    entries: Vec<ClipboardEntry>,
    max_entries: usize,
    db: Option<Connection>,
}

impl ClipboardStore {
    pub fn open(max_entries: usize, db_path: Option<PathBuf>) -> Self {
        let mut entries = Vec::with_capacity(max_entries);
        let db = db_path.and_then(|path| init_sqlite(&path, max_entries, &mut entries));

        Self {
            entries,
            max_entries: max_entries.max(1),
            db,
        }
    }

    pub fn record(&mut self, text: String) -> bool {
        if text.trim().is_empty() || text.len() > MAX_CLIP_BYTES {
            return false;
        }

        let now = unix_now_secs();
        if self.entries.first().is_some_and(|e| e.text == text) {
            if let Some(first) = self.entries.first_mut() {
                first.timestamp_secs = now;
            }
            self.persist_upsert(&text, now);
            return false;
        }

        self.entries.retain(|e| e.text != text);
        self.entries.insert(0, ClipboardEntry::new(text.clone(), now));
        self.entries.truncate(self.max_entries);

        self.persist_upsert(&text, now);
        true
    }

    fn persist_upsert(&self, text: &str, timestamp_secs: i64) {
        let Some(conn) = &self.db else {
            return;
        };

        let _ = conn.execute(
            "INSERT INTO clipboard_history (text, updated_at)
             VALUES (?1, ?2)
             ON CONFLICT(text) DO UPDATE SET updated_at = excluded.updated_at",
            params![text, timestamp_secs],
        );

        let _ = conn.execute(
            "DELETE FROM clipboard_history
             WHERE id NOT IN (
                 SELECT id FROM clipboard_history
                 ORDER BY updated_at DESC, id DESC
                 LIMIT ?1
             )",
            params![self.max_entries as i64],
        );
    }

    pub fn entries(&self) -> &[ClipboardEntry] {
        &self.entries
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

fn init_sqlite(
    path: &PathBuf,
    max_entries: usize,
    out_entries: &mut Vec<ClipboardEntry>,
) -> Option<Connection> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let conn = Connection::open(path).ok()?;
    let _ = conn.pragma_update(None, "journal_mode", "WAL");
    let _ = conn.pragma_update(None, "synchronous", "NORMAL");

    conn.execute(
        "CREATE TABLE IF NOT EXISTS clipboard_history (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            text TEXT NOT NULL UNIQUE,
            updated_at INTEGER NOT NULL
        )",
        [],
    )
    .ok()?;

    if let Ok(mut stmt) = conn.prepare(
        "SELECT text, updated_at FROM clipboard_history
         ORDER BY updated_at DESC, id DESC
         LIMIT ?1",
    ) && let Ok(rows) = stmt.query_map(params![max_entries as i64], |row| {
        let text: String = row.get(0)?;
        let updated_at: i64 = row.get(1)?;
        Ok(ClipboardEntry::new(text, updated_at))
    }) {
        for entry in rows.flatten() {
            out_entries.push(entry);
        }
    }

    Some(conn)
}

struct SharedClipboardState {
    store: Mutex<ClipboardStore>,
    ctx: Option<egui::Context>,
    writing_self: AtomicBool,
    last_self_seq: AtomicU32,
    shutdown_requested: AtomicBool,
}

struct ClipboardMatcher {
    matcher: Matcher,
    buf: Vec<char>,
}

/// Active Win32 clipboard listener & storage handle; dropped completely in `on_disable()`.
struct ClipboardRuntime {
    shared: Arc<SharedClipboardState>,
    listener_hwnd: Arc<AtomicIsize>,
    thread: Option<JoinHandle<()>>,
    matcher: Mutex<ClipboardMatcher>,
}

impl ClipboardRuntime {
    fn start(config: &ClipboardConfig, ctx: Option<egui::Context>) -> Self {
        let db_path = if config.persist_sqlite {
            Some(Config::clipboard_db_path())
        } else {
            None
        };

        let mut store = ClipboardStore::open(config.max_entries, db_path);
        if let Some(initial) = win32::get_clipboard_text() {
            store.record(initial);
        }

        let shared = Arc::new(SharedClipboardState {
            store: Mutex::new(store),
            ctx,
            writing_self: AtomicBool::new(false),
            last_self_seq: AtomicU32::new(0),
            shutdown_requested: AtomicBool::new(false),
        });

        let listener_hwnd = Arc::new(AtomicIsize::new(0));
        let shared_thread = Arc::clone(&shared);
        let hwnd_thread = Arc::clone(&listener_hwnd);

        let thread = thread::Builder::new()
            .name("darkcast-clipboard".to_string())
            .spawn(move || {
                run_clipboard_listener(shared_thread, hwnd_thread);
            })
            .ok();

        Self {
            shared,
            listener_hwnd,
            thread,
            matcher: Mutex::new(ClipboardMatcher {
                matcher: Matcher::new(NucleoConfig::DEFAULT),
                buf: Vec::with_capacity(256),
            }),
        }
    }

    fn search(&self, query: &str, limit: usize) -> Vec<ClipboardEntry> {
        let Ok(store) = self.shared.store.lock() else {
            return Vec::new();
        };
        let entries = store.entries();
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return entries.iter().take(limit).cloned().collect();
        }

        let Ok(mut cm) = self.matcher.lock() else {
            return Vec::new();
        };
        let pattern = Pattern::parse(trimmed, CaseMatching::Smart, Normalization::Smart);
        let mut scored: Vec<(u32, usize)> = Vec::new();
        let ClipboardMatcher { matcher, buf } = &mut *cm;

        for (idx, entry) in entries.iter().enumerate() {
            buf.clear();
            let haystack = Utf32Str::new(&entry.text, buf);
            if let Some(score) = pattern.score(haystack, matcher) {
                scored.push((score, idx));
            }
        }

        scored.sort_by(|(sa, ia), (sb, ib)| sb.cmp(sa).then_with(|| ia.cmp(ib)));
        scored
            .into_iter()
            .take(limit)
            .map(|(_, idx)| entries[idx].clone())
            .collect()
    }

    fn copy_and_promote(&self, text: &str) -> Result<(), String> {
        self.shared.writing_self.store(true, Ordering::SeqCst);
        let result = win32::set_clipboard_text(text);
        if let Ok(seq) = result {
            self.shared.last_self_seq.store(seq, Ordering::SeqCst);
        }
        self.shared.writing_self.store(false, Ordering::SeqCst);

        if result.is_ok()
            && let Ok(mut store) = self.shared.store.lock()
        {
            store.record(text.to_string());
        }

        result.map(|_| ())
    }
}

impl Drop for ClipboardRuntime {
    fn drop(&mut self) {
        self.shared.shutdown_requested.store(true, Ordering::SeqCst);
        let raw = self.listener_hwnd.load(Ordering::Acquire);
        if raw != 0 {
            let hwnd = HWND(raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_SHUTDOWN_CLIPBOARD, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

/// Pluggable Clipboard History module implementing `LauncherModule`.
/// Lazily constructed only when enabled; disabling stops the Win32 listener thread and drops all
/// buffers and SQLite connections immediately.
pub struct ClipboardModule {
    config: ClipboardConfig,
    ctx: Option<egui::Context>,
    runtime: Option<ClipboardRuntime>,
}

impl ClipboardModule {
    pub const DESCRIPTOR: ModuleDescriptor = ModuleDescriptor {
        id: "clipboard",
        name: "Clipboard History",
        description: "Passively capture text copies (up to 50 entries) with instant fuzzy search. Disabling stops background monitoring and frees RAM immediately.",
        slash_command: Some("cb"),
        default_enabled: true,
        immediate_slash: false,
        constructor: Self::build,
    };

    pub fn new() -> Self {
        let (config, ctx) = current_host();
        Self {
            config,
            ctx,
            runtime: None,
        }
    }

    fn build() -> Box<dyn LauncherModule> {
        Box::new(Self::new())
    }
}

impl Drop for ClipboardModule {
    fn drop(&mut self) {
        self.on_disable();
    }
}

impl LauncherModule for ClipboardModule {
    fn on_enable(&mut self) {
        if self.runtime.is_none() {
            let (config, ctx) = current_host();
            self.config = config;
            self.ctx = ctx;
            self.runtime = Some(ClipboardRuntime::start(&self.config, self.ctx.clone()));
        }
    }

    fn on_disable(&mut self) {
        // Dropping ClipboardRuntime posts WM_SHUTDOWN_CLIPBOARD, joins the listener thread,
        // calls RemoveClipboardFormatListener, and closes SQLite.
        self.runtime = None;
    }

    fn query(&self, input: &str, is_slash_mode: bool) -> Vec<ModuleResult> {
        let Some(runtime) = &self.runtime else {
            return Vec::new();
        };

        let filter = if is_slash_mode {
            input
        } else if let Some(rest) = input.strip_prefix(&self.config.prefix) {
            rest
        } else {
            return Vec::new();
        };

        let entries = runtime.search(filter, self.config.max_entries);
        entries
            .into_iter()
            .enumerate()
            .map(|(idx, entry)| {
                let preview = if entry.line_count > 1 || entry.char_count > 96 {
                    Some(entry.text.clone())
                } else {
                    None
                };
                ModuleResult {
                    module_id: Self::DESCRIPTOR.id,
                    action_id: entry.text,
                    title: entry.preview,
                    subtitle: format!(
                        "{} chars · {}",
                        entry.char_count,
                        format_relative_age(entry.timestamp_secs)
                    ),
                    badge: "Clipboard".to_string(),
                    kind: ModuleResultKind::Standard,
                    preview,
                    score: 50_000 - idx as i64,
                }
            })
            .collect()
    }

    fn execute(&mut self, action_id: &str) -> ModuleAction {
        if let Some(runtime) = &self.runtime {
            let _ = runtime.copy_and_promote(action_id);
        }
        ModuleAction::Hide
    }
}

fn run_clipboard_listener(shared: Arc<SharedClipboardState>, hwnd_slot: Arc<AtomicIsize>) {
    unsafe {
        let Ok(hmodule) = GetModuleHandleW(None) else {
            return;
        };

        let class_name = w!("DarkcastClipboardListenerClass");
        let wnd_class = WNDCLASSW {
            lpfnWndProc: Some(clipboard_wnd_proc),
            hInstance: hmodule.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wnd_class);

        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("Darkcast clipboard"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hmodule.into()),
            None,
        ) else {
            return;
        };

        let state_ptr = Arc::into_raw(Arc::clone(&shared));
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        hwnd_slot.store(hwnd.0 as isize, Ordering::Release);

        let listener_added = AddClipboardFormatListener(hwnd).is_ok();

        if !shared.shutdown_requested.load(Ordering::SeqCst) {
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        } else {
            let _ = DestroyWindow(hwnd);
        }

        if listener_added {
            let _ = RemoveClipboardFormatListener(hwnd);
        }

        hwnd_slot.store(0, Ordering::Release);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Arc::from_raw(state_ptr));
    }
}

unsafe extern "system" fn clipboard_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state_ptr =
        unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const SharedClipboardState };

    if !state_ptr.is_null() {
        let shared = unsafe { &*state_ptr };
        match msg {
            WM_CLIPBOARDUPDATE => {
                if !shared.writing_self.load(Ordering::SeqCst) {
                    let seq = win32::clipboard_sequence_number();
                    if seq != shared.last_self_seq.load(Ordering::SeqCst)
                        && let Some(text) = win32::get_clipboard_text()
                        && let Ok(mut store) = shared.store.lock()
                        && store.record(text)
                        && let Some(ctx) = &shared.ctx
                    {
                        ctx.request_repaint();
                    }
                }
                return LRESULT(0);
            }
            WM_SHUTDOWN_CLIPBOARD => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            }
            WM_DESTROY => {
                unsafe {
                    PostQuitMessage(0);
                }
                return LRESULT(0);
            }
            _ => {}
        }
    }

    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_deduplicates_promotes_and_caps_entries() {
        let mut store = ClipboardStore::open(3, None);
        assert!(store.record("alpha".to_string()));
        assert!(store.record("beta".to_string()));
        assert!(store.record("gamma".to_string()));
        assert_eq!(store.len(), 3);
        assert_eq!(store.entries()[0].text, "gamma");

        assert!(store.record("alpha".to_string()));
        assert_eq!(store.len(), 3);
        assert_eq!(store.entries()[0].text, "alpha");
        assert_eq!(store.entries()[1].text, "gamma");
        assert_eq!(store.entries()[2].text, "beta");

        assert!(store.record("delta".to_string()));
        assert_eq!(store.len(), 3);
        assert_eq!(store.entries()[0].text, "delta");
        assert!(store.entries().iter().all(|e| e.text != "beta"));

        assert!(!store.record("   \r\n  ".to_string()));
    }

    #[test]
    fn sqlite_store_persists_and_prunes_across_reopen() {
        let temp_path = std::env::temp_dir().join(format!(
            "darkcast_clip_test_{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&temp_path);

        {
            let mut store = ClipboardStore::open(2, Some(temp_path.clone()));
            store.record("first".to_string());
            store.record("second".to_string());
            store.record("third".to_string());
        }

        let reopened = ClipboardStore::open(2, Some(temp_path.clone()));
        assert_eq!(reopened.len(), 2);
        assert_eq!(reopened.entries()[0].text, "third");
        assert_eq!(reopened.entries()[1].text, "second");

        drop(reopened);
        let _ = std::fs::remove_file(&temp_path);
        let _ = std::fs::remove_file(temp_path.with_extension("db-wal"));
        let _ = std::fs::remove_file(temp_path.with_extension("db-shm"));
    }
}
