use std::mem::size_of;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as NucleoConfig, Matcher, Utf32Str};
use windows::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    PROCESS_VM_READ, TerminateProcess,
};

use crate::modules::{
    LauncherModule, ModuleAction, ModuleDescriptor, ModuleResult, ModuleResultKind,
};

const SNAPSHOT_TTL: Duration = Duration::from_millis(1500);
const MAX_RESULTS: usize = 25;

/// Critical Windows OS processes + Darkcast itself that must never be listed or killed.
const PROTECTED_PROCESS_NAMES: &[&str] = &[
    "system",
    "idle",
    "[system process]",
    "system idle process",
    "registry",
    "memory compression",
    "secure system",
    "smss.exe",
    "csrss.exe",
    "wininit.exe",
    "services.exe",
    "lsass.exe",
    "svchost.exe",
    "dwm.exe",
    "winlogon.exe",
    "darkcast.exe",
];

#[derive(Debug, Clone)]
pub struct ProcessEntry {
    pub pid: u32,
    pub name: String,
    pub working_set_bytes: u64,
}

impl ProcessEntry {
    pub fn ram_mb(&self) -> u64 {
        self.working_set_bytes / (1024 * 1024)
    }
}

struct ProcessCacheState {
    captured_at: Option<Instant>,
    entries: Vec<ProcessEntry>,
    matcher: Matcher,
    buf: Vec<char>,
}

/// Pluggable Instant Process Killer (`default_enabled: false`, zero background polling).
pub struct ProcessKillerModule {
    state: Mutex<ProcessCacheState>,
}

impl ProcessKillerModule {
    pub const DESCRIPTOR: ModuleDescriptor = ModuleDescriptor {
        id: "process_killer",
        name: "Process Killer",
        description: "Fuzzy-search running processes by RAM usage and terminate them instantly",
        slash_command: Some("kill"),
        default_enabled: false,
        immediate_slash: false,
        constructor: Self::build,
    };

    pub fn new() -> Self {
        Self {
            state: Mutex::new(ProcessCacheState {
                captured_at: None,
                entries: Vec::new(),
                matcher: Matcher::new(NucleoConfig::DEFAULT),
                buf: Vec::with_capacity(128),
            }),
        }
    }

    fn build() -> Box<dyn LauncherModule> {
        Box::new(Self::new())
    }

    fn clear_cache(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.captured_at = None;
            guard.entries.clear();
            guard.entries.shrink_to_fit();
        }
    }
}

impl LauncherModule for ProcessKillerModule {
    fn on_disable(&mut self) {
        self.clear_cache();
    }

    fn on_palette_hide(&mut self) {
        self.clear_cache();
    }

    fn query(&self, input: &str, is_slash_mode: bool) -> Vec<ModuleResult> {
        if !is_slash_mode {
            return Vec::new();
        }

        let Ok(mut state) = self.state.lock() else {
            return Vec::new();
        };

        // Refresh on-demand snapshot only when empty or older than SNAPSHOT_TTL (~1.5s).
        let stale = state
            .captured_at
            .is_none_or(|t| t.elapsed() >= SNAPSHOT_TTL);
        if stale {
            state.entries = snapshot_running_processes();
            state.captured_at = Some(Instant::now());
        }

        let needle = input.trim();
        let ProcessCacheState {
            entries,
            matcher,
            buf,
            ..
        } = &mut *state;

        if needle.is_empty() {
            return entries
                .iter()
                .take(MAX_RESULTS)
                .enumerate()
                .map(|(idx, p)| process_to_result(p, 100_000 - idx as i64))
                .collect();
        }

        let pattern = Pattern::parse(needle, CaseMatching::Ignore, Normalization::Smart);
        let mut matched: Vec<(&ProcessEntry, u32)> = Vec::new();

        for proc in entries.iter() {
            buf.clear();
            let hay = Utf32Str::new(&proc.name, buf);
            let name_score = pattern.score(hay, matcher);
            let score = match name_score {
                Some(s) => s,
                None => {
                    let pid_str = proc.pid.to_string();
                    if pid_str.contains(needle) {
                        1
                    } else {
                        continue;
                    }
                }
            };
            matched.push((proc, score));
        }

        // Always sort matching processes by highest RAM usage first (tie-break by fuzzy score, then name).
        matched.sort_by(|(pa, sa), (pb, sb)| {
            pb.working_set_bytes
                .cmp(&pa.working_set_bytes)
                .then_with(|| sb.cmp(sa))
                .then_with(|| pa.name.cmp(&pb.name))
        });

        matched
            .into_iter()
            .take(MAX_RESULTS)
            .enumerate()
            .map(|(idx, (p, _))| process_to_result(p, 100_000 - idx as i64))
            .collect()
    }

    fn execute(&mut self, action_id: &str) -> ModuleAction {
        let Ok(pid) = action_id.parse::<u32>() else {
            return ModuleAction::None;
        };

        if pid == 0 || pid == 4 || pid == std::process::id() {
            return ModuleAction::None;
        }

        let _ = terminate_pid(pid);
        self.clear_cache();
        ModuleAction::HideAndTrim
    }
}

pub fn is_protected_process(pid: u32, exe_name: &str) -> bool {
    if pid == 0 || pid == 4 || pid == std::process::id() {
        return true;
    }
    let lower = exe_name.trim().to_ascii_lowercase();
    lower.is_empty() || PROTECTED_PROCESS_NAMES.contains(&lower.as_str())
}

fn process_to_result(proc: &ProcessEntry, score: i64) -> ModuleResult {
    let ram_mb = proc.ram_mb();
    let ram_label = if ram_mb == 0 && proc.working_set_bytes > 0 {
        "<1 MB".to_string()
    } else {
        format!("{ram_mb} MB")
    };

    ModuleResult {
        module_id: ProcessKillerModule::DESCRIPTOR.id,
        action_id: proc.pid.to_string(),
        title: proc.name.clone(),
        subtitle: format!("PID {} · {ram_label}", proc.pid),
        badge: "Kill".to_string(),
        kind: ModuleResultKind::Standard,
        preview: None,
        score,
    }
}

/// Enumerates running non-protected Windows processes on demand via `CreateToolhelp32Snapshot`
/// and `GetProcessMemoryInfo`, sorted by highest Working Set RAM first.
pub fn snapshot_running_processes() -> Vec<ProcessEntry> {
    let mut results = Vec::with_capacity(128);

    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return results;
        };
        if snapshot == INVALID_HANDLE_VALUE || snapshot.is_invalid() {
            return results;
        }

        let mut pe = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        if Process32FirstW(snapshot, &mut pe).is_ok() {
            loop {
                let len = pe
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(pe.szExeFile.len());
                let name = String::from_utf16_lossy(&pe.szExeFile[..len]);
                let pid = pe.th32ProcessID;

                if !is_protected_process(pid, &name) {
                    let working_set_bytes = query_process_working_set(pid);
                    results.push(ProcessEntry {
                        pid,
                        name,
                        working_set_bytes,
                    });
                }

                if Process32NextW(snapshot, &mut pe).is_err() {
                    break;
                }
            }
        }

        let _ = CloseHandle(snapshot);
    }

    results.sort_by(|a, b| {
        b.working_set_bytes
            .cmp(&a.working_set_bytes)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
    results
}

unsafe fn query_process_working_set(pid: u32) -> u64 {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            .or_else(|_| OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid));
        let Ok(handle) = handle else {
            return 0;
        };

        let mut pmc = PROCESS_MEMORY_COUNTERS {
            cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        let bytes = if GetProcessMemoryInfo(
            handle,
            &mut pmc,
            size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
        .is_ok()
        {
            pmc.WorkingSetSize as u64
        } else {
            0
        };

        let _ = CloseHandle(handle);
        bytes
    }
}

fn terminate_pid(pid: u32) -> Result<(), String> {
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, false, pid)
            .map_err(|e| format!("OpenProcess(PROCESS_TERMINATE) failed for PID {pid}: {e}"))?;
        let res = TerminateProcess(handle, 1)
            .map_err(|e| format!("TerminateProcess failed for PID {pid}: {e}"));
        let _ = CloseHandle(handle);
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{CommandRoute, CommandRouter};
    use crate::config::Config;
    use crate::modules::ModuleRegistry;

    #[test]
    fn process_killer_is_disabled_by_default_and_hidden_from_commands() {
        let cfg = Config::default();
        let mut reg = ModuleRegistry::new();
        reg.register(ProcessKillerModule::DESCRIPTOR, &cfg);

        assert!(!reg.is_enabled("process_killer"));
        assert!(reg.query_slash("kill", "").is_none());

        let mut router = CommandRouter::new();
        let CommandRoute::Picker(items) = router.route("/", &reg) else {
            panic!("bare `/` should return Picker");
        };
        assert!(!items.iter().any(|c| c.slash == "/kill"));
    }

    #[test]
    fn safety_filter_blocks_critical_os_processes_and_self() {
        assert!(is_protected_process(0, "Idle"));
        assert!(is_protected_process(4, "System"));
        assert!(is_protected_process(std::process::id(), "anything.exe"));
        assert!(is_protected_process(500, "csrss.exe"));
        assert!(is_protected_process(501, "LSASS.EXE"));
        assert!(is_protected_process(502, "svchost.exe"));
        assert!(is_protected_process(503, "dwm.exe"));
        assert!(is_protected_process(504, "Darkcast.exe"));
        assert!(is_protected_process(505, "winlogon.exe"));

        assert!(!is_protected_process(9999, "notepad.exe"));
        assert!(!is_protected_process(1234, "chrome.exe"));
    }

    #[test]
    fn live_process_snapshot_excludes_protected_and_sorts_by_ram_desc() {
        let procs = snapshot_running_processes();
        assert!(
            procs
                .iter()
                .all(|p| !is_protected_process(p.pid, &p.name))
        );
        for pair in procs.windows(2) {
            assert!(pair[0].working_set_bytes >= pair[1].working_set_bytes);
        }
    }
}
