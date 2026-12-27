use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as NucleoConfig, Matcher, Utf32Str};

use crate::modules::{ModuleAction, ModuleRegistry, ModuleResult};
use crate::settings::SettingsTab;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandPaletteItem {
    pub slash: String,
    pub description: String,
    pub badge: &'static str,
    pub action: ModuleAction,
}

impl CommandPaletteItem {
    /// Text inserted into the search bar when the user presses `Tab` to autocomplete.
    pub fn autocomplete_text(&self) -> String {
        match &self.action {
            ModuleAction::ActivateCommand(cmd) => format!("/{cmd} "),
            ModuleAction::SetQuery(q) => q.clone(),
            _ => self.slash.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum CommandRoute {
    /// Filtered list of built-in system commands + enabled module slash commands.
    Picker(Vec<CommandPaletteItem>),
    /// Active slash command with arguments routed directly to an enabled `LauncherModule`.
    ActiveModule {
        command: String,
        module_name: String,
        results: Vec<ModuleResult>,
    },
}

struct BuiltinCommand {
    slash: &'static str,
    description: &'static str,
    action: ModuleAction,
}

const BUILTIN_COMMANDS: &[BuiltinCommand] = &[
    BuiltinCommand {
        slash: "/settings",
        description: "Open the in-palette Settings menu",
        action: ModuleAction::OpenSettingsTab(SettingsTab::General),
    },
    BuiltinCommand {
        slash: "/modules",
        description: "Jump straight to Settings → Modules",
        action: ModuleAction::OpenSettingsTab(SettingsTab::Modules),
    },
    BuiltinCommand {
        slash: "/aliases",
        description: "Manage custom shortcuts and aliases",
        action: ModuleAction::OpenSettingsTab(SettingsTab::Aliases),
    },
    BuiltinCommand {
        slash: "/hotkeys",
        description: "Configure global keyboard shortcuts",
        action: ModuleAction::OpenSettingsTab(SettingsTab::Hotkeys),
    },
    BuiltinCommand {
        slash: "/reload",
        description: "Re-index installed applications and scan folders",
        action: ModuleAction::ReloadIndex,
    },
    BuiltinCommand {
        slash: "/quit",
        description: "Quit Darkcast and exit the system tray",
        action: ModuleAction::Quit,
    },
];

/// Fuzzy `/commands` router combining built-in system commands and enabled module slash commands.
pub struct CommandRouter {
    matcher: Matcher,
    buf: Vec<char>,
}

impl Default for CommandRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandRouter {
    pub fn new() -> Self {
        Self {
            matcher: Matcher::new(NucleoConfig::DEFAULT),
            buf: Vec::with_capacity(128),
        }
    }

    /// Routes any query beginning with `/` into either an active module slash execution
    /// (`/<cmd> <args>`) or the fuzzy-filtered Command Mode picker.
    #[allow(dead_code)]
    pub fn route(&mut self, query: &str, modules: &ModuleRegistry) -> CommandRoute {
        self.route_with_frecency(query, modules, |_| 0)
    }

    pub fn route_with_frecency(
        &mut self,
        query: &str,
        modules: &ModuleRegistry,
        frecency_boost: impl Fn(&str) -> i64,
    ) -> CommandRoute {
        let rest = query.strip_prefix('/').unwrap_or(query);

        // If the user typed `/<cmd> <args>` matching an enabled module, hand off to that module.
        if let Some((raw_cmd, args)) = rest.split_once(' ') {
            let cmd = raw_cmd.trim();
            if !cmd.is_empty()
                && let Some(results) = modules.query_slash(cmd, args)
            {
                let module_name = modules
                    .statuses()
                    .into_iter()
                    .find(|s| {
                        s.enabled
                            && s.descriptor
                                .slash_command
                                .is_some_and(|c| c.eq_ignore_ascii_case(cmd))
                    })
                    .map(|s| s.descriptor.name.to_string())
                    .unwrap_or_else(|| format!("/{cmd}"));

                return CommandRoute::ActiveModule {
                    command: format!("/{cmd}"),
                    module_name,
                    results,
                };
            }
        }

        // Build unified catalog of built-in system commands + enabled module slash commands.
        let mut catalog: Vec<CommandPaletteItem> = BUILTIN_COMMANDS
            .iter()
            .map(|c| CommandPaletteItem {
                slash: c.slash.to_string(),
                description: c.description.to_string(),
                badge: "Command",
                action: c.action.clone(),
            })
            .collect();

        for status in modules.statuses() {
            if status.enabled
                && let Some(cmd) = status.descriptor.slash_command
            {
                let action = if status.descriptor.immediate_slash {
                    ModuleAction::TriggerModule {
                        module_id: status.descriptor.id,
                        action_id: "capture".to_string(),
                    }
                } else {
                    ModuleAction::ActivateCommand(cmd.to_string())
                };
                catalog.push(CommandPaletteItem {
                    slash: format!("/{cmd}"),
                    description: status.descriptor.description.to_string(),
                    badge: "Module",
                    action,
                });
            }
        }

        let needle = rest.trim();
        if needle.is_empty() {
            catalog.sort_by(|a, b| {
                frecency_boost(&b.slash)
                    .cmp(&frecency_boost(&a.slash))
            });
            return CommandRoute::Picker(catalog);
        }

        let pattern = Pattern::parse(needle, CaseMatching::Smart, Normalization::Smart);
        let needle_lower = needle.to_ascii_lowercase();

        let mut scored: Vec<(i64, usize)> = Vec::new();
        for (idx, item) in catalog.iter().enumerate() {
            let slash_body = item.slash.trim_start_matches('/');
            let slash_lower = slash_body.to_ascii_lowercase();

            self.buf.clear();
            let hay = Utf32Str::new(slash_body, &mut self.buf);
            let primary_score = pattern.score(hay, &mut self.matcher);

            let base = match primary_score {
                Some(s) => i64::from(s),
                None => {
                    self.buf.clear();
                    let desc_hay = Utf32Str::new(&item.description, &mut self.buf);
                    match pattern.score(desc_hay, &mut self.matcher) {
                        Some(s) => i64::from(s) / 3,
                        None => continue,
                    }
                }
            };

            let mut total = base + frecency_boost(&item.slash);
            if slash_lower == needle_lower {
                total += 10_000;
            } else if slash_lower.starts_with(&needle_lower) {
                total += 2_000;
            }
            scored.push((total, idx));
        }

        scored.sort_by(|(sa, ia), (sb, ib)| {
            sb.cmp(sa)
                .then_with(|| catalog[*ia].slash.cmp(&catalog[*ib].slash))
        });

        let filtered = scored
            .into_iter()
            .map(|(_, idx)| catalog[idx].clone())
            .collect();
        CommandRoute::Picker(filtered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::modules::calc::CalculatorModule;

    #[test]
    fn command_picker_lists_builtins_and_only_enabled_modules() {
        let mut cfg = Config::default();
        cfg.modules.calculator.enabled = true;

        let mut reg = ModuleRegistry::new();
        reg.register(CalculatorModule::DESCRIPTOR, &cfg);

        let mut router = CommandRouter::new();
        let CommandRoute::Picker(all) = router.route("/", &reg) else {
            panic!("bare `/` should open picker");
        };
        assert!(all.iter().any(|c| c.slash == "/settings"));
        assert!(all.iter().any(|c| c.slash == "/modules"));
        assert!(all.iter().any(|c| c.slash == "/calc"));
        let calc_item = all.iter().find(|c| c.slash == "/calc").unwrap();
        assert_eq!(
            calc_item.action,
            ModuleAction::ActivateCommand("calc".to_string())
        );
        assert_eq!(calc_item.autocomplete_text(), "/calc ");

        // Disable calculator -> `/calc` disappears from command picker.
        reg.set_enabled("calculator", false);
        let CommandRoute::Picker(after) = router.route("/", &reg) else {
            panic!("bare `/` should open picker");
        };
        assert!(!after.iter().any(|c| c.slash == "/calc"));
    }

    #[test]
    fn command_router_filters_and_routes_slash_arguments() {
        let cfg = Config::default();
        let mut reg = ModuleRegistry::new();
        reg.register(CalculatorModule::DESCRIPTOR, &cfg);

        let mut router = CommandRouter::new();
        let CommandRoute::Picker(mod_hits) = router.route("/mod", &reg) else {
            panic!("/mod should be picker");
        };
        assert_eq!(mod_hits[0].slash, "/modules");
        assert_eq!(mod_hits[0].autocomplete_text(), "/modules");
        assert_eq!(
            mod_hits[0].action,
            ModuleAction::OpenSettingsTab(SettingsTab::Modules)
        );

        let CommandRoute::ActiveModule { results, .. } = router.route("/calc 12 * 12", &reg) else {
            panic!("/calc 12 * 12 should route to CalculatorModule");
        };
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].action_id, "144");
    }
}
