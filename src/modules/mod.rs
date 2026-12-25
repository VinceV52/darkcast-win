pub mod calc;
pub mod clipboard;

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
    CopyAndHide(String),
    OpenSettingsTab(SettingsTab),
    SetQuery(String),
    ReloadIndex,
    Quit,
    None,
}

/// Read-only metadata snapshot for rendering Settings -> Modules and `/commands` dynamically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleDescriptor {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub slash_command: Option<&'static str>,
    pub enabled: bool,
}

/// Pluggable launcher module interface.
/// Disabled modules never have `on_enable()` called and must not spawn threads or hold resources.
pub trait LauncherModule {
    fn id(&self) -> &'static str;
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn slash_command(&self) -> Option<&'static str> {
        None
    }
    fn default_enabled(&self) -> bool {
        true
    }

    fn on_enable(&mut self) {}
    fn on_disable(&mut self) {}

    fn query(&self, input: &str, is_slash_mode: bool) -> Vec<ModuleResult>;
    fn execute(&mut self, action_id: &str) -> ModuleAction;
}

struct RegisteredModule {
    module: Box<dyn LauncherModule>,
    enabled: bool,
}

/// Owns all registered `LauncherModule` instances and manages their config-driven lifecycle.
pub struct ModuleRegistry {
    entries: Vec<RegisteredModule>,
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

    /// Registers a module and invokes `on_enable()` immediately only if enabled in `config`.
    pub fn register(&mut self, mut module: Box<dyn LauncherModule>, config: &Config) {
        let enabled = config
            .modules
            .is_enabled(module.id(), module.default_enabled());
        if enabled {
            module.on_enable();
        }
        self.entries.push(RegisteredModule { module, enabled });
    }

    pub fn is_enabled(&self, id: &str) -> bool {
        self.entries
            .iter()
            .find(|e| e.module.id() == id)
            .is_some_and(|e| e.enabled)
    }

    /// Dynamically enables or disables a module, calling `on_enable()` or `on_disable()`.
    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> bool {
        let Some(entry) = self.entries.iter_mut().find(|e| e.module.id() == id) else {
            return false;
        };
        if entry.enabled == enabled {
            return false;
        }
        entry.enabled = enabled;
        if enabled {
            entry.module.on_enable();
        } else {
            entry.module.on_disable();
        }
        true
    }

    pub fn descriptors(&self) -> Vec<ModuleDescriptor> {
        self.entries
            .iter()
            .map(|e| ModuleDescriptor {
                id: e.module.id(),
                name: e.module.name(),
                description: e.module.description(),
                slash_command: e.module.slash_command(),
                enabled: e.enabled,
            })
            .collect()
    }

    /// Queries all enabled modules passively against a normal search input (no leading `/`).
    pub fn query_passive(&self, input: &str) -> Vec<ModuleResult> {
        let mut results = Vec::new();
        for entry in &self.entries {
            if entry.enabled {
                results.extend(entry.module.query(input, false));
            }
        }
        results.sort_by_key(|a| std::cmp::Reverse(a.score));
        results
    }

    /// Queries a specific enabled module matching `slash_cmd` (without leading `/`).
    pub fn query_slash(&self, slash_cmd: &str, args: &str) -> Option<Vec<ModuleResult>> {
        let cmd_lower = slash_cmd.to_ascii_lowercase();
        let entry = self.entries.iter().find(|e| {
            e.enabled
                && e.module
                    .slash_command()
                    .is_some_and(|c| c.eq_ignore_ascii_case(&cmd_lower))
        })?;
        Some(entry.module.query(args, true))
    }

    pub fn execute(&mut self, module_id: &str, action_id: &str) -> ModuleAction {
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|e| e.enabled && e.module.id() == module_id)
        else {
            return ModuleAction::None;
        };
        entry.module.execute(action_id)
    }
}

impl Drop for ModuleRegistry {
    fn drop(&mut self) {
        for entry in &mut self.entries {
            if entry.enabled {
                entry.module.on_disable();
                entry.enabled = false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct DummyModule {
        enables: Arc<AtomicUsize>,
        disables: Arc<AtomicUsize>,
    }

    impl LauncherModule for DummyModule {
        fn id(&self) -> &'static str {
            "dummy"
        }
        fn name(&self) -> &'static str {
            "Dummy"
        }
        fn description(&self) -> &'static str {
            "Test module"
        }
        fn slash_command(&self) -> Option<&'static str> {
            Some("dm")
        }
        fn on_enable(&mut self) {
            self.enables.fetch_add(1, Ordering::SeqCst);
        }
        fn on_disable(&mut self) {
            self.disables.fetch_add(1, Ordering::SeqCst);
        }
        fn query(&self, input: &str, is_slash_mode: bool) -> Vec<ModuleResult> {
            if is_slash_mode {
                vec![ModuleResult {
                    module_id: self.id(),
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

    #[test]
    fn registry_enforces_lifecycle_hooks_and_disabled_isolation() {
        let enables = Arc::new(AtomicUsize::new(0));
        let disables = Arc::new(AtomicUsize::new(0));

        let mut cfg = Config::default();
        cfg.modules.set_enabled("dummy", false);

        let mut reg = ModuleRegistry::new();
        reg.register(
            Box::new(DummyModule {
                enables: Arc::clone(&enables),
                disables: Arc::clone(&disables),
            }),
            &cfg,
        );

        // Disabled at startup -> never calls on_enable and responds to no queries.
        assert_eq!(enables.load(Ordering::SeqCst), 0);
        assert!(reg.query_slash("dm", "hi").is_none());

        // Enabling dynamically calls on_enable and activates slash queries.
        assert!(reg.set_enabled("dummy", true));
        assert_eq!(enables.load(Ordering::SeqCst), 1);
        let hits = reg.query_slash("dm", "hello").expect("should respond");
        assert_eq!(hits.len(), 1);
        assert_eq!(
            reg.execute("dummy", &hits[0].action_id),
            ModuleAction::CopyAndHide("hello".to_string())
        );

        // Disabling dynamically calls on_disable and silences queries.
        assert!(reg.set_enabled("dummy", false));
        assert_eq!(disables.load(Ordering::SeqCst), 1);
        assert!(reg.query_slash("dm", "hello").is_none());
    }
}
