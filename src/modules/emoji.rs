use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};

use eframe::egui;
use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as NucleoConfig, Matcher, Utf32Str};
use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

use crate::config::EmojiConfig;
use crate::hotkey::AppEvent;
use crate::modules::{
    LauncherModule, ModuleAction, ModuleDescriptor, ModuleResult, ModuleResultKind,
};
use crate::overlay::{ModuleHotkeyHandle, ModuleHotkeyRuntime};

const HOTKEY_ID_EMOJI: i32 = 304;
const MAX_EMOJI_RESULTS: usize = 24;

const POPULAR_SHORTCODES: &[&str] = &[
    "fire",
    "skull",
    "white_check_mark",
    "joy",
    "thumbsup",
    "heart",
    "rocket",
    "sparkles",
    "tada",
    "eyes",
    "100",
    "thinking",
    "sunglasses",
    "pray",
    "zap",
    "sob",
];

struct EmojiHostState {
    config: EmojiConfig,
    ctx: Option<egui::Context>,
    event_tx: Option<Sender<AppEvent>>,
    active_hotkey: Option<ModuleHotkeyHandle>,
    font_installed: bool,
}

static HOST_STATE: OnceLock<Mutex<EmojiHostState>> = OnceLock::new();

fn host_mutex() -> &'static Mutex<EmojiHostState> {
    HOST_STATE.get_or_init(|| {
        Mutex::new(EmojiHostState {
            config: EmojiConfig::default(),
            ctx: None,
            event_tx: None,
            active_hotkey: None,
            font_installed: false,
        })
    })
}

/// Supplies lightweight host handles for lazy `EmojiModule` construction (zero RAM when off).
pub fn configure_host(config: EmojiConfig, ctx: egui::Context, event_tx: Sender<AppEvent>) {
    if let Ok(mut guard) = host_mutex().lock() {
        guard.config = config;
        guard.ctx = Some(ctx);
        guard.event_tx = Some(event_tx);
    }
}

/// Updates `[emoji]` settings live; dynamically rebinds the global hotkey when `rebind_hotkey` is true.
pub fn update_live_config(new_config: EmojiConfig, rebind_hotkey: bool) -> Result<(), String> {
    let active = {
        let Ok(mut guard) = host_mutex().lock() else {
            return Err("emoji host lock poisoned".to_string());
        };
        guard.config = new_config.clone();
        guard.active_hotkey.clone()
    };

    if rebind_hotkey && let Some(handle) = active {
        return handle.update_hotkey(new_config.hotkey);
    }
    Ok(())
}

fn current_config() -> EmojiConfig {
    host_mutex()
        .lock()
        .map(|g| g.config.clone())
        .unwrap_or_default()
}

fn on_hotkey_pressed() {
    let (tx, ctx) = {
        let Ok(guard) = host_mutex().lock() else {
            return;
        };
        (guard.event_tx.clone(), guard.ctx.clone())
    };

    if let (Some(tx), Some(ctx)) = (tx, ctx) {
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
        }
        let _ = tx.send(AppEvent::OpenEmoji);
        ctx.request_repaint();
    }
}

/// Lazily loads Windows' native Segoe UI Emoji (`%SystemRoot%\Fonts\seguiemj.ttf`) as a fallback
/// font in `egui::FontDefinitions` only when Emoji Picker is enabled.
fn install_emoji_font_fallback() {
    let ctx = {
        let Ok(mut guard) = host_mutex().lock() else {
            return;
        };
        if guard.font_installed {
            return;
        }
        let Some(ctx) = guard.ctx.clone() else {
            return;
        };
        guard.font_installed = true;
        ctx
    };

    let Some(font_path) = segoe_emoji_font_path() else {
        return;
    };
    let Ok(bytes) = std::fs::read(&font_path) else {
        return;
    };

    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "segoe_ui_emoji".to_string(),
        Arc::new(egui::FontData::from_owned(bytes)),
    );
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .push("segoe_ui_emoji".to_string());
    fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default()
        .push("segoe_ui_emoji".to_string());
    ctx.set_fonts(fonts);
}

/// Drops the ~12.9 MB Segoe UI Emoji font fallback when Emoji Picker is disabled so idle RAM returns
/// to baseline.
fn uninstall_emoji_font_fallback() {
    let ctx = {
        let Ok(mut guard) = host_mutex().lock() else {
            return;
        };
        if !guard.font_installed {
            return;
        }
        guard.font_installed = false;
        guard.ctx.clone()
    };

    if let Some(ctx) = ctx {
        ctx.set_fonts(egui::FontDefinitions::default());
    }
}

fn segoe_emoji_font_path() -> Option<PathBuf> {
    let root = std::env::var_os("SystemRoot")?;
    let path = PathBuf::from(root).join("Fonts").join("seguiemj.ttf");
    path.is_file().then_some(path)
}

struct EmojiMatcherState {
    matcher: Matcher,
    buf: Vec<char>,
}

/// Pluggable Emoji Picker module (`default_enabled: false`, zero RAM & zero hotkeys when off).
pub struct EmojiModule {
    runtime: Option<ModuleHotkeyRuntime>,
    matcher: Mutex<EmojiMatcherState>,
}

impl EmojiModule {
    pub const DESCRIPTOR: ModuleDescriptor = ModuleDescriptor {
        id: "emoji",
        name: "Emoji Picker",
        description: "Instant fuzzy-search emoji picker with hotkey and auto-paste",
        slash_command: Some("emoji"),
        default_enabled: false,
        immediate_slash: false,
        constructor: Self::build,
    };

    pub fn new() -> Self {
        Self {
            runtime: None,
            matcher: Mutex::new(EmojiMatcherState {
                matcher: Matcher::new(NucleoConfig::DEFAULT),
                buf: Vec::with_capacity(128),
            }),
        }
    }

    fn build() -> Box<dyn LauncherModule> {
        Box::new(Self::new())
    }
}

impl Drop for EmojiModule {
    fn drop(&mut self) {
        self.on_disable();
    }
}

impl LauncherModule for EmojiModule {
    fn on_enable(&mut self) {
        install_emoji_font_fallback();
        if self.runtime.is_none() {
            let cfg = current_config();
            let (rt, handle) = ModuleHotkeyRuntime::start(
                "darkcast-emoji-hotkey",
                HOTKEY_ID_EMOJI,
                cfg.hotkey,
                on_hotkey_pressed,
            );
            if let Ok(mut guard) = host_mutex().lock() {
                guard.active_hotkey = Some(handle);
            }
            self.runtime = Some(rt);
        }
    }

    fn on_disable(&mut self) {
        if let Ok(mut guard) = host_mutex().lock() {
            guard.active_hotkey = None;
        }
        self.runtime = None;
        uninstall_emoji_font_fallback();
    }

    fn query(&self, input: &str, is_slash_mode: bool) -> Vec<ModuleResult> {
        if !is_slash_mode {
            return Vec::new();
        }

        let needle = input.trim();
        let cfg = current_config();
        let action_hint = if cfg.auto_paste {
            "Enter to auto-paste"
        } else {
            "Enter to copy"
        };

        if needle.is_empty() {
            return POPULAR_SHORTCODES
                .iter()
                .enumerate()
                .filter_map(|(idx, sc)| {
                    let e = emojis::get_by_shortcode(sc)?;
                    Some(emoji_to_result(e, 50_000 - idx as i64, action_hint))
                })
                .collect();
        }

        let Ok(mut state) = self.matcher.lock() else {
            return Vec::new();
        };
        let EmojiMatcherState { matcher, buf } = &mut *state;
        let pattern = Pattern::parse(needle, CaseMatching::Ignore, Normalization::Smart);
        let needle_lower = needle.to_ascii_lowercase();

        let mut scored: Vec<(i64, &'static emojis::Emoji)> = Vec::new();

        for emoji in emojis::iter() {
            let mut best: Option<i64> = None;

            for sc in emoji.shortcodes() {
                let sc_lower = sc.to_ascii_lowercase();
                if sc_lower == needle_lower {
                    best = Some(best.map_or(20_000, |b| b.max(20_000)));
                    continue;
                }
                buf.clear();
                let hay = Utf32Str::new(sc, buf);
                if let Some(s) = pattern.score(hay, matcher) {
                    let bonus = if sc_lower.starts_with(&needle_lower) {
                        5_000
                    } else {
                        1_000
                    };
                    let val = i64::from(s) + bonus;
                    best = Some(best.map_or(val, |b| b.max(val)));
                }
            }

            let name = emoji.name();
            buf.clear();
            let name_hay = Utf32Str::new(name, buf);
            if let Some(s) = pattern.score(name_hay, matcher) {
                let name_lower = name.to_ascii_lowercase();
                let bonus = if name_lower == needle_lower {
                    15_000
                } else if name_lower.split_whitespace().any(|w| w == needle_lower) {
                    3_500
                } else if name_lower.starts_with(&needle_lower) {
                    2_000
                } else {
                    0
                };
                let val = i64::from(s) + bonus;
                best = Some(best.map_or(val, |b| b.max(val)));
            }

            // Friendly keyword synonyms not always present verbatim in Unicode names.
            if let Some(syn_bonus) = synonym_bonus(&needle_lower, emoji) {
                best = Some(best.map_or(syn_bonus, |b| b.max(syn_bonus)));
            }

            if let Some(score) = best {
                scored.push((score, emoji));
            }
        }

        scored.sort_by(|(sa, ea), (sb, eb)| sb.cmp(sa).then_with(|| ea.name().cmp(eb.name())));

        scored
            .into_iter()
            .take(MAX_EMOJI_RESULTS)
            .map(|(score, e)| emoji_to_result(e, score, action_hint))
            .collect()
    }

    fn execute(&mut self, action_id: &str) -> ModuleAction {
        if action_id.is_empty() {
            return ModuleAction::None;
        }
        let cfg = current_config();
        if cfg.auto_paste {
            ModuleAction::CopyPasteAndHide(action_id.to_string())
        } else {
            ModuleAction::CopyAndHide(action_id.to_string())
        }
    }
}

fn synonym_bonus(needle_lower: &str, emoji: &emojis::Emoji) -> Option<i64> {
    let sc = emoji.shortcode()?;
    let matched = match needle_lower {
        "laugh" | "lol" | "haha" => matches!(sc, "joy" | "rofl" | "laughing" | "grin"),
        "check" | "done" | "ok" => matches!(sc, "white_check_mark" | "heavy_check_mark" | "ballot_box_with_check"),
        "cry" | "sad" => matches!(sc, "sob" | "cry" | "crying_cat_face"),
        "cool" => matches!(sc, "sunglasses" | "cool"),
        "love" => matches!(sc, "heart" | "heart_eyes" | "smiling_face_with_three_hearts"),
        "party" | "congrats" => matches!(sc, "tada" | "partying_face" | "confetti_ball"),
        _ => false,
    };
    matched.then_some(8_000)
}

fn emoji_to_result(emoji: &emojis::Emoji, score: i64, action_hint: &str) -> ModuleResult {
    let shortcodes: Vec<String> = emoji.shortcodes().take(3).map(|s| format!(":{s}:")).collect();
    let subtitle = if shortcodes.is_empty() {
        action_hint.to_string()
    } else {
        format!("{}  ·  {action_hint}", shortcodes.join(" "))
    };
    ModuleResult {
        module_id: EmojiModule::DESCRIPTOR.id,
        action_id: emoji.as_str().to_string(),
        title: format!("{}   {}", emoji.as_str(), emoji.name()),
        subtitle,
        badge: "Emoji".to_string(),
        kind: ModuleResultKind::Standard,
        preview: None,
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
    fn emoji_module_is_disabled_by_default_and_hidden_from_commands() {
        let cfg = Config::default();
        let mut reg = ModuleRegistry::new();
        reg.register(EmojiModule::DESCRIPTOR, &cfg);

        assert!(!reg.is_enabled("emoji"));
        assert!(reg.query_slash("emoji", "fire").is_none());

        let mut router = CommandRouter::new();
        let CommandRoute::Picker(items) = router.route("/", &reg) else {
            panic!("bare `/` should return Picker");
        };
        assert!(!items.iter().any(|c| c.slash == "/emoji"));
    }

    #[test]
    fn emoji_fuzzy_search_finds_common_keywords_and_respects_auto_paste() {
        let mut module = EmojiModule::new();
        let fire = module.query("fire", true);
        assert!(!fire.is_empty());
        assert_eq!(fire[0].action_id, "🔥");

        let skull = module.query("skull", true);
        assert!(skull.iter().any(|r| r.action_id == "💀"));

        let check = module.query("check", true);
        assert!(check.iter().any(|r| r.action_id == "✅"));

        let laugh = module.query("laugh", true);
        assert!(laugh.iter().any(|r| r.action_id == "😂" || r.action_id == "🤣"));

        // Default auto_paste = true -> CopyPasteAndHide
        assert_eq!(
            module.execute("🔥"),
            ModuleAction::CopyPasteAndHide("🔥".to_string())
        );
    }
}
