pub mod audio_switcher;
pub mod bangs;
pub mod calc;
pub mod clipboard;
pub mod color_picker;
pub mod emoji;
pub mod file_search;
pub mod ocr;
pub mod process_killer;
pub mod screenshot;
pub mod snippets;

use crate::config::Config;
use crate::settings::SettingsTab;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleResultKind {
    Standard,
    Calculator { expression: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleResult {
    pub module_id: &'static str,
    pub action_id: String,
    pub title: String,
    pub subtitle: String,
    pub badge: String,
    pub kind: ModuleResultKind,
    pub preview: Option<String>,
    pub score: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModuleAction {
    Hide,
    HideAndTrim,
    CopyAndHide(String),
    CopyPasteAndHide(String),
    OpenSettingsTab(SettingsTab),
    ActivateCommand(String),
    SetQuery(String),
    TriggerModule {
        module_id: &'static str,
        action_id: String,
    },
    ReloadIndex,
    Quit,
    None,
}

/// Pluggable launcher module interface.
///
/// Modules are lazily constructed via [`ModuleDescriptor::constructor`] only when enabled.
/// When disabled, `on_disable()` runs and the boxed instance is immediately dropped so disabled
/// modules hold zero threads, zero Win32 hooks, and zero heap memory.
pub trait LauncherModule {
    fn on_enable(&mut self) {}
    fn on_disable(&mut self) {}
    /// Called when the palette hides so modules with short-lived on-demand caches (like process
    /// snapshots or audio endpoint lists) can immediately drop transient memory.
    fn on_palette_hide(&mut self) {}
    /// Called when the user triggers `/reload` or refreshes module configuration so enabled
    /// modules with background indexes can refresh without blocking the UI.
    fn on_reload(&mut self) {}

    fn query(&self, input: &str, is_slash_mode: bool) -> Vec<ModuleResult>;
    fn execute(&mut self, action_id: &str) -> ModuleAction;
}

/// Lightweight static metadata and lazy factory function for a pluggable module.
#[derive(Clone, Copy)]
pub struct ModuleDescriptor {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub slash_command: Option<&'static str>,
    pub default_enabled: bool,
    /// If true, activating `/<cmd>` in Command Mode executes `"capture"` immediately instead of
    /// filling `/<cmd> ` for additional query arguments.
    pub immediate_slash: bool,
    pub constructor: fn() -> Box<dyn LauncherModule>,
}

/// Read-only status snapshot used by Settings -> Modules and the `/commands` router.
#[derive(Clone, Copy)]
pub struct ModuleStatus {
    pub descriptor: ModuleDescriptor,
    pub enabled: bool,
}

struct ModuleEntry {
    descriptor: ModuleDescriptor,
    instance: Option<Box<dyn LauncherModule>>,
}

/// Owns all registered module descriptors and lazily instantiates only enabled modules.
///
/// Strict Zero-RAM Rule:
/// - Disabled modules remain `instance: None` (never constructed on startup).
/// - Toggling a module OFF invokes `on_disable()`, drops `instance` (`None`), and trims the
///   process working set via `SetProcessWorkingSetSize`.
/// - Toggling a module ON calls `constructor()` followed by `on_enable()`.
pub struct ModuleRegistry {
    entries: Vec<ModuleEntry>,
}

impl Default for ModuleRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ModuleRegistry {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Registers a module descriptor. Only calls `constructor()` and `on_enable()` if the module
    /// is enabled in `config`; disabled modules stay `None`.
    pub fn register(&mut self, descriptor: ModuleDescriptor, config: &Config) {
        let enabled = config
            .modules
            .is_enabled(descriptor.id, descriptor.default_enabled);
        let instance = if enabled {
            let mut module = (descriptor.constructor)();
            module.on_enable();
            Some(module)
        } else {
            None
        };
        self.entries.push(ModuleEntry {
            descriptor,
            instance,
        });
    }

    pub fn is_enabled(&self, id: &str) -> bool {
        self.entries
            .iter()
            .find(|e| e.descriptor.id == id)
            .is_some_and(|e| e.instance.is_some())
    }

    /// Dynamically toggles a module ON (lazy construct + `on_enable`) or OFF (`on_disable` + drop).
    /// Callers defer `win32::trim_working_set()` until after the palette window is hidden so
    /// working-set trimming never interferes with active rendering or wake transitions.
    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> bool {
        let Some(entry) = self.entries.iter_mut().find(|e| e.descriptor.id == id) else {
            return false;
        };
        let currently_enabled = entry.instance.is_some();
        if currently_enabled == enabled {
            return false;
        }

        if enabled {
            let mut module = (entry.descriptor.constructor)();
            module.on_enable();
            entry.instance = Some(module);
        } else if let Some(mut module) = entry.instance.take() {
            module.on_disable();
            drop(module);
        }
        true
    }

    pub fn statuses(&self) -> Vec<ModuleStatus> {
        self.entries
            .iter()
            .map(|e| ModuleStatus {
                descriptor: e.descriptor,
                enabled: e.instance.is_some(),
            })
            .collect()
    }

    /// Queries all enabled (instantiated) modules passively against a normal search input.
    pub fn query_passive(&self, input: &str) -> Vec<ModuleResult> {
        let mut results = Vec::new();
        for entry in &self.entries {
            if let Some(module) = &entry.instance {
                results.extend(module.query(input, false));
            }
        }
        results.sort_by_key(|a| std::cmp::Reverse(a.score));
        results
    }

    /// Returns the canonical slash command (without leading `/`) for any enabled module matching
    /// `slash_cmd` case-insensitively.
    pub fn resolve_active_slash_command(&self, slash_cmd: &str) -> Option<&'static str> {
        let entry = self.entries.iter().find(|e| {
            e.instance.is_some()
                && e.descriptor
                    .slash_command
                    .is_some_and(|c| c.eq_ignore_ascii_case(slash_cmd))
        })?;
        entry.descriptor.slash_command
    }

    /// Returns the display name of an enabled module matching `slash_cmd` (without leading `/`).
    pub fn module_name_for_slash(&self, slash_cmd: &str) -> Option<&'static str> {
        self.entries
            .iter()
            .find(|e| {
                e.instance.is_some()
                    && e.descriptor
                        .slash_command
                        .is_some_and(|c| c.eq_ignore_ascii_case(slash_cmd))
            })
            .map(|e| e.descriptor.name)
    }

    /// Queries a specific enabled module matching `slash_cmd` (without leading `/`).
    pub fn query_slash(&self, slash_cmd: &str, args: &str) -> Option<Vec<ModuleResult>> {
        let cmd_lower = slash_cmd.to_ascii_lowercase();
        let entry = self.entries.iter().find(|e| {
            e.instance.is_some()
                && e.descriptor
                    .slash_command
                    .is_some_and(|c| c.eq_ignore_ascii_case(&cmd_lower))
        })?;
        let module = entry.instance.as_ref()?;
        Some(module.query(args, true))
    }

    pub fn execute(&mut self, module_id: &str, action_id: &str) -> ModuleAction {
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|e| e.descriptor.id == module_id)
        else {
            return ModuleAction::None;
        };
        let Some(module) = entry.instance.as_mut() else {
            return ModuleAction::None;
        };
        module.execute(action_id)
    }

    /// Notifies all currently enabled modules that the palette has hidden so they can release any
    /// transient query snapshots immediately.
    pub fn notify_palette_hide(&mut self) {
        for entry in &mut self.entries {
            if let Some(module) = entry.instance.as_mut() {
                module.on_palette_hide();
            }
        }
    }

    /// Notifies all currently enabled modules of a `/reload` request.
    pub fn notify_reload(&mut self) {
        for entry in &mut self.entries {
            if let Some(module) = entry.instance.as_mut() {
                module.on_reload();
            }
        }
    }

    /// Notifies a single enabled module (by id) to reload its state/index.
    pub fn notify_reload_module(&mut self, id: &str) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.descriptor.id == id)
            && let Some(module) = entry.instance.as_mut()
        {
            module.on_reload();
        }
    }
}

impl Drop for ModuleRegistry {
    fn drop(&mut self) {
        for entry in &mut self.entries {
            if let Some(mut module) = entry.instance.take() {
                module.on_disable();
                drop(module);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static CONSTRUCTED: AtomicUsize = AtomicUsize::new(0);
    static ENABLED: AtomicUsize = AtomicUsize::new(0);
    static DISABLED: AtomicUsize = AtomicUsize::new(0);
    static DROPPED: AtomicUsize = AtomicUsize::new(0);

    struct DummyModule;

    impl DummyModule {
        fn build() -> Box<dyn LauncherModule> {
            CONSTRUCTED.fetch_add(1, Ordering::SeqCst);
            Box::new(Self)
        }
    }

    impl Drop for DummyModule {
        fn drop(&mut self) {
            DROPPED.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl LauncherModule for DummyModule {
        fn on_enable(&mut self) {
            ENABLED.fetch_add(1, Ordering::SeqCst);
        }

        fn on_disable(&mut self) {
            DISABLED.fetch_add(1, Ordering::SeqCst);
        }

        fn query(&self, input: &str, is_slash_mode: bool) -> Vec<ModuleResult> {
            if is_slash_mode {
                vec![ModuleResult {
                    module_id: "dummy",
                    action_id: input.to_string(),
                    title: format!("Echo: {input}"),
                    subtitle: String::new(),
                    badge: "Dummy".to_string(),
                    kind: ModuleResultKind::Standard,
                    preview: None,
                    score: 100,
                }]
            } else {
                Vec::new()
            }
        }

        fn execute(&mut self, action_id: &str) -> ModuleAction {
            ModuleAction::CopyAndHide(action_id.to_string())
        }
    }

    const DUMMY_DESCRIPTOR: ModuleDescriptor = ModuleDescriptor {
        id: "dummy",
        name: "Dummy",
        description: "Test lazy module",
        slash_command: Some("dm"),
        default_enabled: true,
        immediate_slash: false,
        constructor: DummyModule::build,
    };

    #[test]
    fn registry_enforces_lazy_instantiation_and_zero_ram_drop() {
        CONSTRUCTED.store(0, Ordering::SeqCst);
        ENABLED.store(0, Ordering::SeqCst);
        DISABLED.store(0, Ordering::SeqCst);
        DROPPED.store(0, Ordering::SeqCst);

        let mut cfg = Config::default();
        cfg.modules.set_enabled("dummy", false);

        let mut reg = ModuleRegistry::new();
        reg.register(DUMMY_DESCRIPTOR, &cfg);

        // Disabled at startup -> constructor and on_enable must NEVER run.
        assert_eq!(CONSTRUCTED.load(Ordering::SeqCst), 0);
        assert_eq!(ENABLED.load(Ordering::SeqCst), 0);
        assert!(!reg.is_enabled("dummy"));
        assert!(reg.query_slash("dm", "hi").is_none());

        // Enabling dynamically constructs the instance and calls on_enable.
        assert!(reg.set_enabled("dummy", true));
        assert_eq!(CONSTRUCTED.load(Ordering::SeqCst), 1);
        assert_eq!(ENABLED.load(Ordering::SeqCst), 1);
        assert!(reg.is_enabled("dummy"));

        let hits = reg.query_slash("dm", "hello").expect("should respond");
        assert_eq!(hits.len(), 1);
        assert_eq!(
            reg.execute("dummy", &hits[0].action_id),
            ModuleAction::CopyAndHide("hello".to_string())
        );

        // Disabling dynamically calls on_disable AND immediately drops the instance (None).
        assert!(reg.set_enabled("dummy", false));
        assert_eq!(DISABLED.load(Ordering::SeqCst), 1);
        assert_eq!(DROPPED.load(Ordering::SeqCst), 1);
        assert!(!reg.is_enabled("dummy"));
        assert!(reg.query_slash("dm", "hello").is_none());
    }
}
