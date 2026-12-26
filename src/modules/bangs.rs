use std::sync::{Mutex, OnceLock};

use crate::config::BangsConfig;
use crate::modules::{
    LauncherModule, ModuleAction, ModuleDescriptor, ModuleResult, ModuleResultKind,
};
use crate::win32;

static HOST_CONFIG: OnceLock<Mutex<BangsConfig>> = OnceLock::new();

fn host_mutex() -> &'static Mutex<BangsConfig> {
    HOST_CONFIG.get_or_init(|| Mutex::new(BangsConfig::default()))
}

/// Supplies `[bangs]` configuration to the host slot without allocating background resources.
pub fn configure_host(config: BangsConfig) {
    if let Ok(mut guard) = host_mutex().lock() {
        *guard = config;
    }
}

fn current_config() -> BangsConfig {
    host_mutex()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

/// Pluggable Web Search Bangs module (`default_enabled: false`, passive `!` prefix trigger).
pub struct BangsModule;

impl BangsModule {
    pub const DESCRIPTOR: ModuleDescriptor = ModuleDescriptor {
        id: "bangs",
        name: "Web Search Bangs",
        description: "Launch direct site searches with !g, !yt, !gh, !w shortcuts",
        slash_command: None,
        default_enabled: false,
        immediate_slash: false,
        constructor: Self::build,
    };

    pub fn new() -> Self {
        Self
    }

    fn build() -> Box<dyn LauncherModule> {
        Box::new(Self::new())
    }
}

impl LauncherModule for BangsModule {
    fn query(&self, input: &str, is_slash_mode: bool) -> Vec<ModuleResult> {
        if is_slash_mode {
            return Vec::new();
        }
        let trimmed = input.trim_start();
        let Some(rest) = trimmed.strip_prefix('!') else {
            return Vec::new();
        };

        let cfg = current_config();

        // Full `!<trigger> <query>` form -> instant launch result at the top of the list.
        if let Some((raw_trigger, raw_query)) = rest.split_once(' ') {
            let trigger = raw_trigger.trim().to_ascii_lowercase();
            let query = raw_query.trim();
            if !trigger.is_empty()
                && !query.is_empty()
                && let Some(template) = find_bang_template(&cfg, &trigger)
            {
                let url = build_bang_url(template, query);
                let site = friendly_site_name(&trigger, template);
                return vec![ModuleResult {
                    module_id: Self::DESCRIPTOR.id,
                    action_id: format!("open:{url}"),
                    title: format!("Search {site} for \"{query}\""),
                    subtitle: url,
                    badge: "Bang".to_string(),
                    kind: ModuleResultKind::Standard,
                    preview: None,
                    score: 120_000,
                }];
            }
            return Vec::new();
        }

        // Partial `!` or `!<prefix>` discovery list -> pressing Enter fills `!<trigger> `.
        let prefix = rest.trim().to_ascii_lowercase();
        let mut results = Vec::new();
        for (idx, (trigger, template)) in cfg.entries.iter().enumerate() {
            let trig_lower = trigger.trim().trim_start_matches('!').to_ascii_lowercase();
            if !prefix.is_empty() && !trig_lower.starts_with(&prefix) {
                continue;
            }
            let site = friendly_site_name(&trig_lower, template);
            let score = if trig_lower == prefix {
                110_000
            } else {
                90_000 - idx as i64
            };
            results.push(ModuleResult {
                module_id: Self::DESCRIPTOR.id,
                action_id: format!("fill:!{trig_lower} "),
                title: format!("!{trig_lower}  —  Search {site}"),
                subtitle: format!("Type !{trig_lower} <query>  ·  {template}"),
                badge: "Bang".to_string(),
                kind: ModuleResultKind::Standard,
                preview: None,
                score,
            });
        }
        results
    }

    fn execute(&mut self, action_id: &str) -> ModuleAction {
        if let Some(url) = action_id.strip_prefix("open:") {
            let _ = win32::shell_execute_target(url);
            ModuleAction::Hide
        } else if let Some(prefix) = action_id.strip_prefix("fill:") {
            ModuleAction::SetQuery(prefix.to_string())
        } else {
            ModuleAction::None
        }
    }
}

fn find_bang_template<'a>(cfg: &'a BangsConfig, trigger_lower: &str) -> Option<&'a str> {
    cfg.entries.iter().find_map(|(k, v)| {
        let normalized = k.trim().trim_start_matches('!').to_ascii_lowercase();
        (normalized == trigger_lower).then_some(v.as_str())
    })
}

pub fn build_bang_url(template: &str, query: &str) -> String {
    let encoded = url_encode(query);
    if template.contains("{query}") {
        template.replace("{query}", &encoded)
    } else {
        format!("{template}{encoded}")
    }
}

/// RFC 3986 percent-encoding for URL query values (zero external crates).
pub fn url_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for byte in input.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            b' ' => out.push_str("%20"),
            b => {
                use std::fmt::Write;
                let _ = write!(&mut out, "%{b:02X}");
            }
        }
    }
    out
}

fn friendly_site_name(trigger: &str, template: &str) -> String {
    match trigger {
        "g" => return "Google".to_string(),
        "yt" => return "YouTube".to_string(),
        "gh" => return "GitHub".to_string(),
        "w" => return "Wikipedia".to_string(),
        "ddg" => return "DuckDuckGo".to_string(),
        "r" => return "Reddit".to_string(),
        _ => {}
    }

    let without_scheme = template
        .strip_prefix("https://")
        .or_else(|| template.strip_prefix("http://"))
        .unwrap_or(template);
    let host = without_scheme
        .split('/')
        .next()
        .unwrap_or(trigger)
        .strip_prefix("www.")
        .unwrap_or_else(|| without_scheme.split('/').next().unwrap_or(trigger));

    if host.is_empty() {
        format!("!{trigger}")
    } else {
        host.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::modules::ModuleRegistry;

    #[test]
    fn bangs_module_is_disabled_by_default() {
        let cfg = Config::default();
        let mut reg = ModuleRegistry::new();
        reg.register(BangsModule::DESCRIPTOR, &cfg);

        assert!(!reg.is_enabled("bangs"));
        assert!(reg.query_passive("!yt rust").is_empty());
    }

    #[test]
    fn url_encodes_and_builds_bang_queries() {
        assert_eq!(url_encode("rust & egui 100%"), "rust%20%26%20egui%20100%25");

        configure_host(BangsConfig::default());
        let module = BangsModule::new();

        let hits = module.query("!yt lofi beats", false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Search YouTube for \"lofi beats\"");
        assert_eq!(hits[0].badge, "Bang");
        assert_eq!(
            hits[0].action_id,
            "open:https://www.youtube.com/results?search_query=lofi%20beats"
        );

        let partial = module.query("!gh", false);
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0].action_id, "fill:!gh ");
    }
}
