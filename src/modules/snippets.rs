use std::sync::{Mutex, OnceLock};

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as NucleoConfig, Matcher, Utf32Str};

use crate::config::SnippetEntry;
use crate::modules::{
    LauncherModule, ModuleAction, ModuleDescriptor, ModuleResult, ModuleResultKind,
};

static HOST_SNIPPETS: OnceLock<Mutex<Vec<SnippetEntry>>> = OnceLock::new();

fn host_mutex() -> &'static Mutex<Vec<SnippetEntry>> {
    HOST_SNIPPETS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Supplies saved `[[snippets]]` entries to the host slot (zero threads or background work).
pub fn configure_host(snippets: Vec<SnippetEntry>) {
    if let Ok(mut guard) = host_mutex().lock() {
        *guard = snippets;
    }
}

fn current_snippets() -> Vec<SnippetEntry> {
    host_mutex()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

struct SnippetMatcherState {
    matcher: Matcher,
    buf: Vec<char>,
}

/// Pluggable Text Snippets module (`default_enabled: false`, `/snip` slash command).
pub struct SnippetsModule {
    matcher: Mutex<SnippetMatcherState>,
}

impl SnippetsModule {
    pub const DESCRIPTOR: ModuleDescriptor = ModuleDescriptor {
        id: "snippets",
        name: "Text Snippets",
        description: "Save and paste reusable text blocks, templates, and commands",
        slash_command: Some("snip"),
        default_enabled: false,
        immediate_slash: false,
        constructor: Self::build,
    };

    pub fn new() -> Self {
        Self {
            matcher: Mutex::new(SnippetMatcherState {
                matcher: Matcher::new(NucleoConfig::DEFAULT),
                buf: Vec::with_capacity(128),
            }),
        }
    }

    fn build() -> Box<dyn LauncherModule> {
        Box::new(Self::new())
    }
}

impl LauncherModule for SnippetsModule {
    fn query(&self, input: &str, is_slash_mode: bool) -> Vec<ModuleResult> {
        if !is_slash_mode {
            return Vec::new();
        }

        let snippets = current_snippets();
        if snippets.is_empty() {
            return Vec::new();
        }

        let needle = input.trim();
        if needle.is_empty() {
            return snippets
                .into_iter()
                .enumerate()
                .map(|(idx, s)| snippet_to_result(s, 50_000 - idx as i64))
                .collect();
        }

        let Ok(mut state) = self.matcher.lock() else {
            return Vec::new();
        };
        let SnippetMatcherState { matcher, buf } = &mut *state;
        let pattern = Pattern::parse(needle, CaseMatching::Ignore, Normalization::Smart);
        let needle_lower = needle.to_ascii_lowercase();

        let mut scored: Vec<(i64, SnippetEntry)> = Vec::new();
        for snippet in snippets {
            let mut best: Option<i64> = None;

            let kw = snippet.keyword.trim();
            if !kw.is_empty() {
                let kw_lower = kw.to_ascii_lowercase();
                if kw_lower == needle_lower {
                    best = Some(20_000);
                } else {
                    buf.clear();
                    let hay = Utf32Str::new(kw, buf);
                    if let Some(s) = pattern.score(hay, matcher) {
                        let bonus = if kw_lower.starts_with(&needle_lower) {
                            5_000
                        } else {
                            1_500
                        };
                        best = Some(i64::from(s) + bonus);
                    }
                }
            }

            buf.clear();
            let name_hay = Utf32Str::new(&snippet.name, buf);
            if let Some(s) = pattern.score(name_hay, matcher) {
                let name_lower = snippet.name.to_ascii_lowercase();
                let bonus = if name_lower == needle_lower {
                    15_000
                } else if name_lower.starts_with(&needle_lower) {
                    3_000
                } else {
                    0
                };
                let val = i64::from(s) + bonus;
                best = Some(best.map_or(val, |b| b.max(val)));
            }

            if best.is_none() {
                buf.clear();
                let content_hay = Utf32Str::new(&snippet.content, buf);
                if let Some(s) = pattern.score(content_hay, matcher) {
                    best = Some(i64::from(s) / 3);
                }
            }

            if let Some(score) = best {
                scored.push((score, snippet));
            }
        }

        scored.sort_by(|(sa, a), (sb, b)| sb.cmp(sa).then_with(|| a.name.cmp(&b.name)));
        scored
            .into_iter()
            .map(|(score, s)| snippet_to_result(s, score))
            .collect()
    }

    fn execute(&mut self, action_id: &str) -> ModuleAction {
        if action_id.is_empty() {
            ModuleAction::None
        } else {
            ModuleAction::CopyAndHide(action_id.to_string())
        }
    }
}

fn snippet_to_result(snippet: SnippetEntry, score: i64) -> ModuleResult {
    let first_line = snippet
        .content
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let preview_line: String = if first_line.chars().count() > 72 {
        format!("{}…", first_line.chars().take(72).collect::<String>())
    } else {
        first_line.to_string()
    };

    let subtitle = if snippet.keyword.trim().is_empty() {
        preview_line
    } else {
        format!("{}  ·  {}", snippet.keyword.trim(), preview_line)
    };

    let is_multiline = snippet.content.lines().count() > 1 || snippet.content.chars().count() > 80;
    let preview = is_multiline.then(|| snippet.content.clone());

    ModuleResult {
        module_id: SnippetsModule::DESCRIPTOR.id,
        action_id: snippet.content,
        title: snippet.name,
        subtitle,
        badge: "Snippet".to_string(),
        kind: ModuleResultKind::Standard,
        preview,
        score,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{CommandRoute, CommandRouter};
    use crate::config::Config;
    use crate::modules::ModuleRegistry;

    #[test]
    fn snippets_module_is_disabled_by_default_and_hidden_from_commands() {
        let cfg = Config::default();
        let mut reg = ModuleRegistry::new();
        reg.register(SnippetsModule::DESCRIPTOR, &cfg);

        assert!(!reg.is_enabled("snippets"));
        assert!(reg.query_slash("snip", "").is_none());

        let mut router = CommandRouter::new();
        let CommandRoute::Picker(items) = router.route("/", &reg) else {
            panic!("bare `/` should return Picker");
        };
        assert!(!items.iter().any(|c| c.slash == "/snip"));
    }

    #[test]
    fn snippets_fuzzy_match_preview_and_copy() {
        configure_host(vec![
            SnippetEntry {
                name: "Docker Compose Up".to_string(),
                keyword: "dcu".to_string(),
                content: "docker compose up -d --build".to_string(),
            },
            SnippetEntry {
                name: "Bug Report Template".to_string(),
                keyword: "bug".to_string(),
                content: "## Steps\n1. Open app\n2. Reproduce".to_string(),
            },
        ]);

        let mut module = SnippetsModule::new();
        let hits = module.query("dcu", true);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "Docker Compose Up");
        assert!(hits[0].subtitle.contains("docker compose up -d --build"));
        assert_eq!(
            module.execute(&hits[0].action_id),
            ModuleAction::CopyAndHide("docker compose up -d --build".to_string())
        );

        let bug_hits = module.query("bug", true);
        assert_eq!(bug_hits.len(), 1);
        assert!(bug_hits[0].preview.is_some());
    }
}
