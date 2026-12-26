use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use eframe::egui;

use crate::commands::{CommandPaletteItem, CommandRoute, CommandRouter};
use crate::config::{AliasEntry, Config};
use crate::hotkey::{AppEvent, HotkeyTrayHost};
use crate::icons::IconCache;
use crate::indexer::{AppEntry, AppMatcher, EntryKind, spawn_indexer};
use crate::modules::audio_switcher::AudioSwitcherModule;
use crate::modules::bangs::BangsModule;
use crate::modules::calc::CalculatorModule;
use crate::modules::clipboard::ClipboardModule;
use crate::modules::color_picker::ColorPickerModule;
use crate::modules::emoji::EmojiModule;
use crate::modules::ocr::OcrModule;
use crate::modules::process_killer::ProcessKillerModule;
use crate::modules::screenshot::ScreenshotModule;
use crate::modules::snippets::SnippetsModule;
use crate::modules::{ModuleAction, ModuleRegistry, ModuleResult, ModuleResultKind};
use crate::settings::{SettingsActions, SettingsState, SettingsTab};
use crate::surface::{SurfaceTextures, paint_blood_drop};
use crate::win32;

const FOCUS_LOSS_GRACE: Duration = Duration::from_millis(250);

// Top-of-screen "water drop" entrance animation timings & geometry (logical px).
const DROP_PHASE_SECS: f32 = 0.180;
const EXPAND_PHASE_SECS: f32 = 0.260;
const ENTRANCE_TOTAL_SECS: f32 = DROP_PHASE_SECS + EXPAND_PHASE_SECS; // 440ms total
const DROP_REST_Y: f32 = 140.0;
const SEARCH_BAR_WIDTH: f32 = 640.0;
const SEARCH_BAR_HEIGHT: f32 = 54.0;
const PILL_CORNER_RADIUS: f32 = 27.0;
const RESULTS_GAP: f32 = 8.0;
const RESULTS_CORNER_RADIUS: f32 = 18.0;
const SEARCH_H_PADDING: f32 = 22.0;
const SEARCH_FONT_SIZE: f32 = 17.0;
const DROPLET_WIDTH: f32 = 34.0;
const DROPLET_HEIGHT: f32 = 48.0;
const MAX_DRAWER_HEIGHT: f32 = 380.0;
const SETTINGS_DRAWER_HEIGHT: f32 = 356.0;
const DRAWER_EXPANSION_SPEED: f32 = 26.0;

/// Palette visual tokens harmonized with Neo-Glass smoked obsidian and deep crimson accents.
pub struct PaletteTheme;

impl PaletteTheme {
    pub const ROW_SELECTED: egui::Color32 =
        egui::Color32::from_rgba_unmultiplied_const(220, 36, 62, 46);
    pub const ROW_SELECTED_STROKE: egui::Color32 =
        egui::Color32::from_rgba_unmultiplied_const(230, 48, 72, 72);
    pub const ROW_HOVER: egui::Color32 =
        egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 15);
    pub const CARD_FILL: egui::Color32 =
        egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 12);
    pub const CARD_STROKE: egui::Color32 =
        egui::Color32::from_rgba_unmultiplied_const(230, 25, 46, 56);
    pub const SEPARATOR: egui::Color32 =
        egui::Color32::from_rgba_unmultiplied_const(230, 25, 46, 44);
    pub const CONTROL_SURFACE: egui::Color32 =
        egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 24);
    pub const FALLBACK_ICON_BG: egui::Color32 =
        egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 18);
    pub const FALLBACK_ICON_STROKE: egui::Color32 =
        egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 32);
    pub const TEXT_PRIMARY: egui::Color32 = egui::Color32::from_rgb(248, 249, 252);
    pub const TEXT_SECONDARY: egui::Color32 = egui::Color32::from_rgb(188, 191, 204);
    pub const TEXT_TERTIARY: egui::Color32 = egui::Color32::from_rgb(136, 138, 152);
    pub const TEXT_SUBTITLE_SELECTED: egui::Color32 = egui::Color32::from_rgb(206, 198, 206);
    pub const ACCENT: egui::Color32 = egui::Color32::from_rgb(230, 25, 46);
    pub const CALC_ACCENT: egui::Color32 = egui::Color32::from_rgb(52, 211, 153);
    pub const CLIP_ACCENT: egui::Color32 = egui::Color32::from_rgb(230, 57, 78);
}

#[derive(Debug, Clone)]
enum LauncherItem {
    Module(ModuleResult),
    Alias(AliasEntry),
    BuiltinSettings,
    App(usize),
}

#[derive(Debug, Clone)]
enum ActiveView {
    Compact,
    Settings,
    CommandPicker(Vec<CommandPaletteItem>),
    ModuleResults {
        header: String,
        badge_pill: String,
        empty_message: String,
        results: Vec<ModuleResult>,
    },
    Launcher(Vec<LauncherItem>),
}

#[derive(Debug, Clone, Copy)]
struct EntrancePose {
    rect: egui::Rect,
    corner_radius: f32,
    morph_t: f32,
    content_alpha: f32,
    animating: bool,
}

fn evaluate_entrance(elapsed_secs: f32, canvas_width: f32, target_bar_width: f32) -> EntrancePose {
    let center_x = canvas_width * 0.5;
    let rest_center_y = DROP_REST_Y + SEARCH_BAR_HEIGHT * 0.5;

    if elapsed_secs <= DROP_PHASE_SECS {
        let p1 = (elapsed_secs / DROP_PHASE_SECS).clamp(0.0, 1.0);
        let y_t = p1 * p1;
        let w = lerp(DROPLET_WIDTH, DROPLET_WIDTH - 2.0, p1);
        let h = lerp(DROPLET_HEIGHT, DROPLET_HEIGHT + 5.0, p1);
        let start_center_y = h * 0.35;
        let center_y = lerp(start_center_y, rest_center_y, y_t);

        let rect = egui::Rect::from_center_size(egui::pos2(center_x, center_y), egui::vec2(w, h));
        return EntrancePose {
            rect,
            corner_radius: w * 0.5,
            morph_t: 0.0,
            content_alpha: 0.0,
            animating: true,
        };
    }

    if elapsed_secs < ENTRANCE_TOTAL_SECS {
        let p2 = ((elapsed_secs - DROP_PHASE_SECS) / EXPAND_PHASE_SECS).clamp(0.0, 1.0);
        let w_t = ease_out_back(p2);
        let h_t = ease_out_cubic(p2);

        let max_safe_w = (canvas_width - 12.0).max(target_bar_width);
        let w = lerp(DROPLET_WIDTH - 2.0, target_bar_width, w_t)
            .clamp(DROPLET_WIDTH - 2.0, max_safe_w);
        let h = lerp(DROPLET_HEIGHT + 5.0, SEARCH_BAR_HEIGHT, h_t);
        let radius = lerp((DROPLET_WIDTH - 2.0) * 0.5, SEARCH_BAR_HEIGHT * 0.5, h_t)
            .min(w * 0.5)
            .min(h * 0.5);
        let morph_t = smoothstep(0.0, 0.45, p2);
        let content_alpha = smoothstep(0.32, 1.0, p2);

        let rect =
            egui::Rect::from_center_size(egui::pos2(center_x, rest_center_y), egui::vec2(w, h));
        return EntrancePose {
            rect,
            corner_radius: radius,
            morph_t,
            content_alpha,
            animating: true,
        };
    }

    let rect = egui::Rect::from_center_size(
        egui::pos2(center_x, rest_center_y),
        egui::vec2(target_bar_width, SEARCH_BAR_HEIGHT),
    );
    EntrancePose {
        rect,
        corner_radius: PILL_CORNER_RADIUS,
        morph_t: 1.0,
        content_alpha: 1.0,
        animating: false,
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t;
    1.0 - inv * inv * inv
}

fn ease_out_back(t: f32) -> f32 {
    const C1: f32 = 1.15;
    const C3: f32 = C1 + 1.0;
    let x = t - 1.0;
    1.0 + C3 * x * x * x + C1 * x * x
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

pub struct DarkcastApp {
    config: Config,
    event_rx: Receiver<AppEvent>,
    hotkey_host: HotkeyTrayHost,
    index_tx: Sender<Vec<AppEntry>>,
    index_rx: Receiver<Vec<AppEntry>>,
    apps: Vec<AppEntry>,
    indexing: bool,
    matcher: AppMatcher,
    icon_cache: IconCache,
    surfaces: SurfaceTextures,
    modules: ModuleRegistry,
    command_router: CommandRouter,
    active_view: ActiveView,
    settings_open: bool,
    settings_state: SettingsState,
    selected_index: usize,
    scroll_to_selection: bool,
    hwnd: Option<isize>,
    visible: bool,
    pending_hide_frames: u8,
    frames_until_uncloak: u8,
    pending_working_set_trim: bool,
    pending_auto_paste: bool,
    should_exit: bool,
    request_search_focus: bool,
    move_search_cursor_end: bool,
    needs_style_flush: bool,
    shown_at: Option<Instant>,
    anim_started_at: Option<Instant>,
    seen_focus_since_show: bool,
    drawer_height: f32,
    last_anim_tick: Option<Instant>,
    query: String,
    search_id: egui::Id,
}

impl DarkcastApp {
    pub fn new(cc: &eframe::CreationContext<'_>, mut config: Config) -> Self {
        configure_visuals(&cc.egui_ctx);
        win32::migrate_legacy_start_at_login();
        config.general.start_at_login = win32::is_start_at_login_enabled();

        let (event_tx, event_rx) = mpsc::channel();
        let hotkey_host = HotkeyTrayHost::start(&config, event_tx.clone(), cc.egui_ctx.clone());

        let (index_tx, index_rx) = mpsc::channel();
        spawn_indexer(
            config.launcher.clone(),
            config.custom_scan_dirs.clone(),
            index_tx.clone(),
            cc.egui_ctx.clone(),
        );

        let icon_cache = IconCache::new(cc.egui_ctx.clone());
        let surfaces = SurfaceTextures::new(&cc.egui_ctx);

        // Configure lightweight host handles for lazy module construction (zero RAM when off).
        crate::modules::clipboard::configure_host(
            config.modules.clipboard.clone(),
            cc.egui_ctx.clone(),
        );
        crate::modules::screenshot::configure_host(config.screenshot.clone());
        crate::modules::color_picker::configure_host(config.color_picker.clone());
        crate::modules::ocr::configure_host(config.ocr.clone());
        crate::modules::emoji::configure_host(
            config.emoji.clone(),
            cc.egui_ctx.clone(),
            event_tx,
        );
        crate::modules::bangs::configure_host(config.bangs.clone());
        crate::modules::snippets::configure_host(config.snippets.clone());

        // Register all pluggable module descriptors; disabled modules stay `None` (zero RAM).
        let mut modules = ModuleRegistry::new();
        modules.register(CalculatorModule::DESCRIPTOR, &config);
        modules.register(ClipboardModule::DESCRIPTOR, &config);
        modules.register(ScreenshotModule::DESCRIPTOR, &config);
        modules.register(ColorPickerModule::DESCRIPTOR, &config);
        modules.register(OcrModule::DESCRIPTOR, &config);
        modules.register(EmojiModule::DESCRIPTOR, &config);
        modules.register(BangsModule::DESCRIPTOR, &config);
        modules.register(SnippetsModule::DESCRIPTOR, &config);
        modules.register(ProcessKillerModule::DESCRIPTOR, &config);
        modules.register(AudioSwitcherModule::DESCRIPTOR, &config);

        Self {
            config,
            event_rx,
            hotkey_host,
            index_tx,
            index_rx,
            apps: Vec::new(),
            indexing: true,
            matcher: AppMatcher::new(),
            icon_cache,
            surfaces,
            modules,
            command_router: CommandRouter::new(),
            active_view: ActiveView::Compact,
            settings_open: false,
            settings_state: SettingsState::default(),
            selected_index: 0,
            scroll_to_selection: false,
            hwnd: None,
            visible: false,
            pending_hide_frames: 0,
            frames_until_uncloak: 0,
            pending_working_set_trim: false,
            pending_auto_paste: false,
            should_exit: false,
            request_search_focus: false,
            move_search_cursor_end: false,
            needs_style_flush: false,
            shown_at: None,
            anim_started_at: None,
            seen_focus_since_show: false,
            drawer_height: 0.0,
            last_anim_tick: None,
            query: String::new(),
            search_id: egui::Id::unique("darkcast_search_input"),
        }
    }

    fn total_result_count(&self) -> usize {
        match &self.active_view {
            ActiveView::Compact | ActiveView::Settings => 0,
            ActiveView::CommandPicker(items) => items.len(),
            ActiveView::ModuleResults { results, .. } => results.len(),
            ActiveView::Launcher(items) => items.len(),
        }
    }

    fn is_expanded(&self) -> bool {
        !matches!(self.active_view, ActiveView::Compact)
    }

    fn open_settings_tab(&mut self, ctx: &egui::Context, tab: SettingsTab) {
        self.settings_open = true;
        self.settings_state.active_tab = tab;
        self.settings_state.reset_transient();
        self.config.general.start_at_login = win32::is_start_at_login_enabled();
        self.query.clear();
        self.selected_index = 0;
        self.active_view = ActiveView::Settings;
        self.last_anim_tick = Some(Instant::now());
        ctx.request_repaint();
    }

    fn close_settings_to_search(&mut self, ctx: &egui::Context) {
        self.settings_open = false;
        self.settings_state.reset_transient();
        self.query.clear();
        self.selected_index = 0;
        self.request_search_focus = true;
        self.refresh_results();
        self.last_anim_tick = Some(Instant::now());
        ctx.request_repaint();
    }

    fn compute_target_drawer_height(&self, has_preview: bool) -> f32 {
        const PADDING_AND_FOOTER: f32 = 58.0;
        const SECTION_HEADER_H: f32 = 22.0;

        match &self.active_view {
            ActiveView::Compact => 0.0,
            ActiveView::Settings => SETTINGS_DRAWER_HEIGHT,
            ActiveView::CommandPicker(items) => {
                let list_h = if items.is_empty() {
                    64.0
                } else {
                    SECTION_HEADER_H + items.len() as f32 * 40.0
                };
                (PADDING_AND_FOOTER + list_h).min(MAX_DRAWER_HEIGHT)
            }
            ActiveView::ModuleResults { results, .. } => {
                let mut h = if results.is_empty() {
                    64.0
                } else {
                    let has_calc = results
                        .iter()
                        .any(|r| matches!(r.kind, ModuleResultKind::Calculator { .. }));
                    let std_count = results.len() - usize::from(has_calc);
                    let mut acc = 0.0;
                    if has_calc {
                        acc += SECTION_HEADER_H + 64.0;
                    }
                    if std_count > 0 {
                        acc += SECTION_HEADER_H + std_count as f32 * 40.0;
                    }
                    acc
                };
                if has_preview {
                    h += 72.0;
                }
                (PADDING_AND_FOOTER + h).min(MAX_DRAWER_HEIGHT)
            }
            ActiveView::Launcher(items) => {
                let app_row_h = if self.config.general.show_app_location {
                    44.0
                } else {
                    36.0
                };
                let h = if items.is_empty() {
                    64.0
                } else {
                    let has_calc = items.iter().any(|i| {
                        matches!(
                            i,
                            LauncherItem::Module(ModuleResult {
                                kind: ModuleResultKind::Calculator { .. },
                                ..
                            })
                        )
                    });
                    let other_count = items.len() - usize::from(has_calc);
                    let mut acc = 0.0;
                    if has_calc {
                        acc += SECTION_HEADER_H + 64.0;
                        if other_count > 0 {
                            acc += 8.0;
                        }
                    }
                    if other_count > 0 {
                        acc += SECTION_HEADER_H + other_count as f32 * app_row_h;
                    }
                    acc
                };
                (PADDING_AND_FOOTER + h).min(MAX_DRAWER_HEIGHT)
            }
        }
    }

    fn refresh_results(&mut self) {
        if self.settings_open {
            self.active_view = ActiveView::Settings;
            self.selected_index = 0;
            return;
        }

        if self.query.is_empty() {
            self.active_view = ActiveView::Compact;
            self.selected_index = 0;
            return;
        }

        // 1. `/commands` Router Mode
        if self.query.starts_with('/') {
            match self.command_router.route(&self.query, &self.modules) {
                CommandRoute::Picker(items) => {
                    self.active_view = ActiveView::CommandPicker(items);
                }
                CommandRoute::ActiveModule {
                    command,
                    module_name,
                    results,
                } => {
                    let empty_message = if command.eq_ignore_ascii_case("/cb") {
                        "No matching clipboard entries".to_string()
                    } else if command.eq_ignore_ascii_case("/calc") {
                        "Type a math expression or conversion (e.g. /calc 75f to c)".to_string()
                    } else if command.eq_ignore_ascii_case("/emoji") {
                        "No matching emojis".to_string()
                    } else if command.eq_ignore_ascii_case("/snip") {
                        "No saved snippets — add some in Settings → Modules".to_string()
                    } else if command.eq_ignore_ascii_case("/kill") {
                        "No matching user processes".to_string()
                    } else if command.eq_ignore_ascii_case("/audio") {
                        "No active playback audio devices found".to_string()
                    } else {
                        format!("No results for {command}")
                    };
                    self.active_view = ActiveView::ModuleResults {
                        header: module_name,
                        badge_pill: command.trim_start_matches('/').to_ascii_uppercase(),
                        empty_message,
                        results,
                    };
                }
            }
            self.clamp_selection();
            return;
        }

        // 2. Quick `cb ` prefix alias routed directly through ClipboardModule
        if self.modules.is_enabled("clipboard")
            && self.query.starts_with(&self.config.modules.clipboard.prefix)
        {
            let rest = self
                .query
                .strip_prefix(&self.config.modules.clipboard.prefix)
                .unwrap_or("");
            let results = self.modules.query_slash("cb", rest).unwrap_or_default();
            let empty_message = if rest.trim().is_empty() {
                "Clipboard history is empty".to_string()
            } else {
                "No matching clipboard entries".to_string()
            };
            self.active_view = ActiveView::ModuleResults {
                header: "Clipboard History".to_string(),
                badge_pill: "CB".to_string(),
                empty_message,
                results,
            };
            self.clamp_selection();
            return;
        }

        // 3. Standard Launcher Search: passive module hits -> custom aliases -> Settings hint -> apps
        let trimmed = self.query.trim();
        let mut items: Vec<LauncherItem> = Vec::new();
        if !trimmed.is_empty() {
            let lower = trimmed.to_ascii_lowercase();

            // Passive modules (e.g. Inline Calculator)
            for mod_res in self.modules.query_passive(trimmed) {
                items.push(LauncherItem::Module(mod_res));
            }

            // Custom Aliases (exact -> prefix -> contains)
            let mut exact_aliases = Vec::new();
            let mut prefix_aliases = Vec::new();
            let mut other_aliases = Vec::new();
            for alias in &self.config.aliases {
                let kw = alias.keyword.to_ascii_lowercase();
                let lbl = alias.label.to_ascii_lowercase();
                if kw == lower {
                    exact_aliases.push(alias.clone());
                } else if kw.starts_with(&lower) {
                    prefix_aliases.push(alias.clone());
                } else if (!lbl.is_empty() && lbl.contains(&lower)) || kw.contains(&lower) {
                    other_aliases.push(alias.clone());
                }
            }
            for a in exact_aliases
                .into_iter()
                .chain(prefix_aliases)
                .chain(other_aliases)
            {
                items.push(LauncherItem::Alias(a));
            }

            // Built-in "Settings" hint when typing "set".."settings"
            if lower.len() >= 3 && "settings".starts_with(&lower) {
                items.push(LauncherItem::BuiltinSettings);
            }

            // Installed applications (excluding user-hidden entries)
            let hidden_apps = &self.config.hidden_apps;
            let matched_apps =
                self.matcher
                    .search(&self.apps, trimmed, self.config.general.max_results, |e| {
                        hidden_apps
                            .iter()
                            .any(|h| h.eq_ignore_ascii_case(&e.name))
                    });
            for idx in matched_apps {
                items.push(LauncherItem::App(idx));
            }
        }

        self.active_view = ActiveView::Launcher(items);
        self.clamp_selection();
    }

    fn clamp_selection(&mut self) {
        let total = self.total_result_count();
        if total == 0 {
            self.selected_index = 0;
        } else if self.selected_index >= total {
            self.selected_index = total - 1;
        }
    }

    fn show_palette(&mut self, ctx: &egui::Context, initial_query: Option<String>, open_settings: bool) {
        let was_hidden = !self.visible || self.pending_hide_frames > 0;

        // 1. Cloak via DWMWA_CLOAK before showing so Windows never flashes a stale swapchain
        //    or GDI background frame on wake.
        if was_hidden && let Some(hwnd) = self.hwnd {
            win32::set_window_cloaked(hwnd, true);
        }

        // 2. Reset search input, animation progress (0.0), and palette state before waking.
        self.visible = true;
        self.pending_hide_frames = 0;
        self.frames_until_uncloak = if was_hidden { 2 } else { 0 };
        self.shown_at = Some(Instant::now());
        self.anim_started_at = None;
        self.seen_focus_since_show = false;
        self.request_search_focus = !open_settings;
        self.move_search_cursor_end = false;
        self.needs_style_flush = true;
        self.drawer_height = 0.0;
        self.last_anim_tick = Some(Instant::now());
        self.settings_open = open_settings;
        self.query = initial_query.unwrap_or_default();
        if open_settings {
            self.settings_state.active_tab = SettingsTab::General;
            self.settings_state.reset_transient();
            self.config.general.start_at_login = win32::is_start_at_login_enabled();
        }
        self.selected_index = 0;
        self.scroll_to_selection = true;
        self.refresh_results();

        // 3. Position, make visible, and focus while still cloaked; ui() will uncloak once
        //    fresh transparent frames have been presented to the GPU swapchain.
        if let Some(hwnd) = self.hwnd {
            win32::position_top_center_on_cursor_monitor(hwnd);
            win32::show_and_focus_window(hwnd);
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }

    fn hide_palette(&mut self, ctx: &egui::Context) {
        if !self.visible || self.pending_hide_frames > 0 {
            return;
        }
        self.pending_hide_frames = 2;
        self.frames_until_uncloak = 0;
        self.shown_at = None;
        self.anim_started_at = None;
        self.seen_focus_since_show = false;
        self.request_search_focus = false;
        self.needs_style_flush = false;
        self.settings_open = false;
        self.settings_state.reset_transient();
        self.drawer_height = 0.0;
        self.last_anim_tick = None;
        self.query.clear();
        self.active_view = ActiveView::Compact;
        self.selected_index = 0;
        ctx.request_repaint();
    }

    fn finalize_hide(&mut self, ctx: &egui::Context) {
        self.visible = false;
        self.pending_hide_frames = 0;
        self.frames_until_uncloak = 0;
        if let Some(hwnd) = self.hwnd {
            win32::set_window_cloaked(hwnd, true);
            win32::hide_window(hwnd);
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        self.modules.notify_palette_hide();

        // Simulate Ctrl+V strictly after hide_window returns foreground focus to the previous app.
        if self.pending_auto_paste {
            self.pending_auto_paste = false;
            win32::simulate_paste_after_delay(60);
        }

        // Only trim working-set pages after the window is hidden, never during wake.
        if self.pending_working_set_trim {
            self.pending_working_set_trim = false;
            win32::trim_working_set();
        }
    }

    fn toggle_palette(&mut self, ctx: &egui::Context) {
        if self.visible && self.pending_hide_frames == 0 {
            self.hide_palette(ctx);
        } else {
            self.show_palette(ctx, None, false);
        }
    }

    fn perform_module_action(&mut self, ctx: &egui::Context, action: ModuleAction) {
        match action {
            ModuleAction::None => {}
            ModuleAction::Hide => self.hide_palette(ctx),
            ModuleAction::HideAndTrim => {
                self.pending_working_set_trim = true;
                self.hide_palette(ctx);
            }
            ModuleAction::CopyAndHide(text) => {
                let _ = win32::set_clipboard_text(&text);
                self.hide_palette(ctx);
            }
            ModuleAction::CopyPasteAndHide(text) => {
                let _ = win32::set_clipboard_text(&text);
                self.pending_auto_paste = true;
                self.hide_palette(ctx);
            }
            ModuleAction::OpenSettingsTab(tab) => {
                self.open_settings_tab(ctx, tab);
            }
            ModuleAction::SetQuery(new_query) => {
                self.query = new_query;
                self.selected_index = 0;
                self.request_search_focus = true;
                self.move_search_cursor_end = true;
                self.refresh_results();
                self.last_anim_tick = Some(Instant::now());
                ctx.request_repaint();
            }
            ModuleAction::TriggerModule {
                module_id,
                action_id,
            } => {
                let next = self.modules.execute(module_id, &action_id);
                if !matches!(next, ModuleAction::TriggerModule { .. }) {
                    self.perform_module_action(ctx, next);
                }
            }
            ModuleAction::ReloadIndex => {
                self.trigger_reindex(ctx);
                self.hide_palette(ctx);
            }
            ModuleAction::Quit => {
                self.should_exit = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    fn trigger_reindex(&mut self, ctx: &egui::Context) {
        self.indexing = true;
        spawn_indexer(
            self.config.launcher.clone(),
            self.config.custom_scan_dirs.clone(),
            self.index_tx.clone(),
            ctx.clone(),
        );
    }

    fn activate_selected(&mut self, ctx: &egui::Context) {
        let view_snapshot = self.active_view.clone();
        match view_snapshot {
            ActiveView::Compact | ActiveView::Settings => {}
            ActiveView::CommandPicker(items) => {
                if let Some(cmd) = items.get(self.selected_index) {
                    self.perform_module_action(ctx, cmd.action.clone());
                }
            }
            ActiveView::ModuleResults { results, .. } => {
                if let Some(res) = results.get(self.selected_index) {
                    let action = self.modules.execute(res.module_id, &res.action_id);
                    self.perform_module_action(ctx, action);
                }
            }
            ActiveView::Launcher(items) => {
                let Some(item) = items.get(self.selected_index) else {
                    return;
                };
                match item {
                    LauncherItem::Module(res) => {
                        let action = self.modules.execute(res.module_id, &res.action_id);
                        self.perform_module_action(ctx, action);
                    }
                    LauncherItem::Alias(alias) => {
                        let target = alias.target.clone();
                        self.hide_palette(ctx);
                        let _ = win32::shell_execute_target(&target);
                    }
                    LauncherItem::BuiltinSettings => {
                        self.open_settings_tab(ctx, SettingsTab::General);
                    }
                    LauncherItem::App(app_idx) => {
                        if let Some(entry) = self.apps.get(*app_idx) {
                            let launch_target = entry.launch_target.clone();
                            let path = entry.path.clone();
                            self.hide_palette(ctx);
                            if let Some(url) = launch_target {
                                let _ = win32::shell_execute_target(&url);
                            } else {
                                let _ = win32::shell_execute_open(&path);
                            }
                        }
                    }
                }
            }
        }
    }

    fn apply_settings_actions(&mut self, ctx: &egui::Context, actions: SettingsActions) {
        let mut should_save = actions.config_changed;

        if let Some(enabled) = actions.start_at_login_toggled {
            match win32::set_start_at_login(enabled) {
                Ok(()) => {
                    self.config.general.start_at_login = enabled;
                    self.settings_state.startup_error = None;
                    should_save = true;
                }
                Err(err) => {
                    self.settings_state.startup_error = Some(err);
                }
            }
        }

        if let Some((module_id, enabled)) = actions.module_toggled {
            self.config.modules.set_enabled(module_id, enabled);
            match module_id {
                "screenshot" => {
                    crate::modules::screenshot::configure_host(self.config.screenshot.clone());
                    self.settings_state.screenshot_hotkey_error = None;
                    self.settings_state.screenshot_hotkey_status = None;
                }
                "color_picker" => {
                    crate::modules::color_picker::configure_host(self.config.color_picker.clone());
                    self.settings_state.color_picker_hotkey_error = None;
                    self.settings_state.color_picker_hotkey_status = None;
                }
                "ocr" => {
                    crate::modules::ocr::configure_host(self.config.ocr.clone());
                    self.settings_state.ocr_hotkey_error = None;
                    self.settings_state.ocr_hotkey_status = None;
                }
                "emoji" => {
                    self.settings_state.emoji_hotkey_error = None;
                    self.settings_state.emoji_hotkey_status = None;
                }
                "bangs" => {
                    crate::modules::bangs::configure_host(self.config.bangs.clone());
                }
                "snippets" => {
                    crate::modules::snippets::configure_host(self.config.snippets.clone());
                }
                _ => {}
            }
            self.modules.set_enabled(module_id, enabled);
            if !enabled {
                self.pending_working_set_trim = true;
            }

            if module_id == "clipboard"
                && let Err(err) = self.hotkey_host.update_hotkeys(
                    &self.config.general.hotkey,
                    &self.config.modules.clipboard.hotkey,
                    enabled,
                )
            {
                self.settings_state.hotkey_error = Some(err);
            }
            should_save = true;
        }

        if actions.screenshot_config_changed {
            let _ = crate::modules::screenshot::update_live_config(
                self.config.screenshot.clone(),
                false,
            );
            should_save = true;
        }

        if let Some(new_ss_hotkey) = actions.screenshot_hotkey_changed {
            let mut candidate = self.config.screenshot.clone();
            candidate.hotkey = new_ss_hotkey.clone();
            match crate::modules::screenshot::update_live_config(candidate, true) {
                Ok(()) => {
                    self.config.screenshot.hotkey = new_ss_hotkey;
                    self.settings_state.screenshot_hotkey_error = None;
                    self.settings_state.screenshot_hotkey_status =
                        Some("Screenshot shortcut saved and active.".to_string());
                    should_save = true;
                }
                Err(err) => {
                    crate::modules::screenshot::configure_host(self.config.screenshot.clone());
                    self.settings_state.screenshot_hotkey_status = None;
                    self.settings_state.screenshot_hotkey_error = Some(err);
                }
            }
        }

        if actions.color_picker_config_changed {
            let _ = crate::modules::color_picker::update_live_config(
                self.config.color_picker.clone(),
                false,
            );
            should_save = true;
        }

        if let Some(new_cp_hotkey) = actions.color_picker_hotkey_changed {
            let mut candidate = self.config.color_picker.clone();
            candidate.hotkey = new_cp_hotkey.clone();
            match crate::modules::color_picker::update_live_config(candidate, true) {
                Ok(()) => {
                    self.config.color_picker.hotkey = new_cp_hotkey;
                    self.settings_state.color_picker_hotkey_error = None;
                    self.settings_state.color_picker_hotkey_status =
                        Some("Color Picker shortcut saved and active.".to_string());
                    should_save = true;
                }
                Err(err) => {
                    crate::modules::color_picker::configure_host(self.config.color_picker.clone());
                    self.settings_state.color_picker_hotkey_status = None;
                    self.settings_state.color_picker_hotkey_error = Some(err);
                }
            }
        }

        if let Some(new_ocr_hotkey) = actions.ocr_hotkey_changed {
            let mut candidate = self.config.ocr.clone();
            candidate.hotkey = new_ocr_hotkey.clone();
            match crate::modules::ocr::update_live_config(candidate, true) {
                Ok(()) => {
                    self.config.ocr.hotkey = new_ocr_hotkey;
                    self.settings_state.ocr_hotkey_error = None;
                    self.settings_state.ocr_hotkey_status =
                        Some("OCR shortcut saved and active.".to_string());
                    should_save = true;
                }
                Err(err) => {
                    crate::modules::ocr::configure_host(self.config.ocr.clone());
                    self.settings_state.ocr_hotkey_status = None;
                    self.settings_state.ocr_hotkey_error = Some(err);
                }
            }
        }

        if actions.emoji_config_changed {
            let _ = crate::modules::emoji::update_live_config(self.config.emoji.clone(), false);
            should_save = true;
        }

        if let Some(new_emoji_hotkey) = actions.emoji_hotkey_changed {
            let mut candidate = self.config.emoji.clone();
            candidate.hotkey = new_emoji_hotkey.clone();
            match crate::modules::emoji::update_live_config(candidate, true) {
                Ok(()) => {
                    self.config.emoji.hotkey = new_emoji_hotkey;
                    self.settings_state.emoji_hotkey_error = None;
                    self.settings_state.emoji_hotkey_status =
                        Some("Emoji shortcut saved and active.".to_string());
                    should_save = true;
                }
                Err(err) => {
                    let _ = crate::modules::emoji::update_live_config(
                        self.config.emoji.clone(),
                        false,
                    );
                    self.settings_state.emoji_hotkey_status = None;
                    self.settings_state.emoji_hotkey_error = Some(err);
                }
            }
        }

        if actions.bangs_config_changed {
            crate::modules::bangs::configure_host(self.config.bangs.clone());
            should_save = true;
        }

        if actions.snippets_config_changed {
            crate::modules::snippets::configure_host(self.config.snippets.clone());
            should_save = true;
        }

        if let Some((new_primary, new_clipboard)) = actions.hotkeys_changed {
            match self.hotkey_host.update_hotkeys(
                &new_primary,
                &new_clipboard,
                self.modules.is_enabled("clipboard"),
            ) {
                Ok(()) => {
                    self.config.general.hotkey = new_primary;
                    self.config.modules.clipboard.hotkey = new_clipboard;
                    self.settings_state.hotkey_error = None;
                    self.settings_state.hotkey_status = Some("Shortcut saved and active.".to_string());
                    should_save = true;
                }
                Err(err) => {
                    self.settings_state.hotkey_status = None;
                    self.settings_state.hotkey_error = Some(err);
                }
            }
        }

        if should_save {
            let _ = self.config.save();
        }

        if actions.reindex_requested {
            self.trigger_reindex(ctx);
        }

        if actions.close_settings {
            self.close_settings_to_search(ctx);
        }
    }

    fn poll_background_channels(&mut self, ctx: &egui::Context) {
        let mut index_updated = false;
        while let Ok(entries) = self.index_rx.try_recv() {
            self.apps = entries;
            self.indexing = false;
            index_updated = true;
        }
        if index_updated && matches!(self.active_view, ActiveView::Launcher(_)) {
            self.refresh_results();
        }

        while let Ok(event) = self.event_rx.try_recv() {
            match event {
                AppEvent::TogglePalette => self.toggle_palette(ctx),
                AppEvent::ShowPalette => self.show_palette(ctx, None, false),
                AppEvent::OpenSettings => self.show_palette(ctx, None, true),
                AppEvent::OpenClipboard => {
                    if self.modules.is_enabled("clipboard") {
                        let already_cb = self.visible
                            && self.pending_hide_frames == 0
                            && (self.query.starts_with("/cb ")
                                || self.query.starts_with(&self.config.modules.clipboard.prefix));
                        if already_cb {
                            self.hide_palette(ctx);
                        } else {
                            self.show_palette(ctx, Some("/cb ".to_string()), false);
                        }
                    }
                }
                AppEvent::OpenEmoji => {
                    if self.modules.is_enabled("emoji") {
                        let already_emoji = self.visible
                            && self.pending_hide_frames == 0
                            && self.query.starts_with("/emoji ");
                        if already_emoji {
                            self.hide_palette(ctx);
                        } else {
                            self.show_palette(ctx, Some("/emoji ".to_string()), false);
                        }
                    }
                }
                AppEvent::ReindexApps => self.trigger_reindex(ctx),
                AppEvent::OpenConfig => {
                    let _ = win32::shell_execute_open(&Config::config_path());
                }
                AppEvent::Quit => {
                    self.should_exit = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn handle_keyboard(&mut self, ctx: &egui::Context) -> bool {
        if (self.settings_open && self.settings_state.recording.is_some())
            || egui::Popup::is_any_open(ctx)
        {
            return false;
        }

        let mut open_settings_shortcut = false;
        let mut escape_pressed = false;
        let mut move_delta: isize = 0;
        let mut tab_autocomplete = false;
        let mut activate = false;

        let navigable = !self.settings_open && self.is_expanded();
        let in_command_picker = matches!(self.active_view, ActiveView::CommandPicker(_));

        ctx.input_mut(|i| {
            if i.consume_key(egui::Modifiers::CTRL, egui::Key::Comma) {
                open_settings_shortcut = true;
                return;
            }
            if i.consume_key(egui::Modifiers::NONE, egui::Key::Escape) {
                escape_pressed = true;
                return;
            }
            if navigable {
                if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown)
                    || i.consume_key(egui::Modifiers::CTRL, egui::Key::N)
                {
                    move_delta += 1;
                }
                if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp)
                    || i.consume_key(egui::Modifiers::CTRL, egui::Key::P)
                {
                    move_delta -= 1;
                }
                if in_command_picker && i.consume_key(egui::Modifiers::NONE, egui::Key::Tab) {
                    tab_autocomplete = true;
                }
                if i.consume_key(egui::Modifiers::NONE, egui::Key::Enter) {
                    activate = true;
                }
            }
        });

        if open_settings_shortcut {
            if self.settings_open {
                self.close_settings_to_search(ctx);
            } else {
                self.open_settings_tab(ctx, SettingsTab::General);
            }
            return false;
        }

        if escape_pressed {
            if self.settings_open {
                self.close_settings_to_search(ctx);
                return false;
            }
            self.hide_palette(ctx);
            return true;
        }

        if tab_autocomplete
            && let ActiveView::CommandPicker(items) = &self.active_view
            && let Some(cmd) = items.get(self.selected_index)
        {
            self.query = cmd.autocomplete_text();
            self.selected_index = 0;
            self.scroll_to_selection = true;
            self.request_search_focus = true;
            self.move_search_cursor_end = true;
            self.refresh_results();
            self.last_anim_tick = Some(Instant::now());
            ctx.request_repaint();
            return false;
        }

        let count = self.total_result_count();
        if move_delta != 0 && count > 0 {
            let next = (self.selected_index as isize + move_delta).rem_euclid(count as isize);
            self.selected_index = next as usize;
            self.scroll_to_selection = true;
        }

        if activate {
            self.activate_selected(ctx);
            return true;
        }

        false
    }

    fn primary_action_label(&self) -> Option<&'static str> {
        match &self.active_view {
            ActiveView::Compact | ActiveView::Settings => None,
            ActiveView::CommandPicker(items) => {
                (!items.is_empty()).then_some("Run Command")
            }
            ActiveView::ModuleResults { results, .. } => match results.get(self.selected_index) {
                Some(r) if matches!(r.kind, ModuleResultKind::Calculator { .. }) => {
                    Some("Copy Result")
                }
                Some(r) if r.module_id == "clipboard" => Some("Copy Entry"),
                Some(r) if r.module_id == "emoji" => Some(if self.config.emoji.auto_paste {
                    "Paste Emoji"
                } else {
                    "Copy Emoji"
                }),
                Some(r) if r.module_id == "snippets" => Some("Copy Snippet"),
                Some(r) if r.module_id == "process_killer" => Some("Terminate Process"),
                Some(r) if r.module_id == "audio_switcher" => Some("Switch Output"),
                Some(_) => Some("Run"),
                None => None,
            },
            ActiveView::Launcher(items) => match items.get(self.selected_index) {
                Some(LauncherItem::Module(r))
                    if matches!(r.kind, ModuleResultKind::Calculator { .. }) =>
                {
                    Some("Copy Result")
                }
                Some(LauncherItem::Module(r)) if r.module_id == "bangs" => Some("Open Search"),
                Some(LauncherItem::Module(_)) => Some("Run"),
                Some(LauncherItem::Alias(_)) => Some("Open Alias"),
                Some(LauncherItem::BuiltinSettings) => Some("Open Settings"),
                Some(LauncherItem::App(_)) => Some("Open Application"),
                None => None,
            },
        }
    }

    fn selected_preview(&self) -> Option<String> {
        match &self.active_view {
            ActiveView::ModuleResults { results, .. } => results
                .get(self.selected_index)
                .and_then(|r| r.preview.clone()),
            _ => None,
        }
    }
}

impl eframe::App for DarkcastApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        egui::Rgba::TRANSPARENT.to_array()
    }

    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if self.hwnd.is_none()
            && let Some(hwnd) = win32::extract_hwnd(frame)
        {
            win32::configure_palette_window(hwnd);
            win32::position_top_center_on_cursor_monitor(hwnd);
            if !self.visible {
                win32::set_window_cloaked(hwnd, true);
                win32::hide_window(hwnd);
            }
            self.hwnd = Some(hwnd);
        }

        if ctx.input(|i| i.viewport().close_requested()) && !self.should_exit {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.hide_palette(ctx);
        }

        self.poll_background_channels(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        if !self.visible {
            return;
        }

        if self.pending_hide_frames > 0 {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |_ui| {});
            self.pending_hide_frames -= 1;
            if self.pending_hide_frames == 0 {
                self.finalize_hide(&ctx);
            } else {
                ctx.request_repaint();
            }
            return;
        }

        if self.needs_style_flush {
            if let Some(hwnd) = self.hwnd {
                win32::enforce_visible_borderless_style(hwnd);
            }
            self.needs_style_flush = false;
        }

        // Wait until fresh clean transparent frames have been presented to the GPU swapchain
        // before uncloaking the window via DWMWA_CLOAK = FALSE.
        if self.frames_until_uncloak > 0 {
            self.frames_until_uncloak -= 1;
            if self.frames_until_uncloak == 0 {
                if let Some(hwnd) = self.hwnd {
                    win32::set_window_cloaked(hwnd, false);
                }
            } else {
                ctx.request_repaint();
            }
        }

        self.icon_cache.poll(&ctx);

        // Keep active module view live-synced (e.g. if a new clipboard entry arrives while `/cb ` is open).
        if matches!(self.active_view, ActiveView::ModuleResults { .. }) {
            self.refresh_results();
        }

        let focused = ctx.input(|i| i.viewport().focused);
        if focused == Some(true) {
            self.seen_focus_since_show = true;
        } else if focused == Some(false) {
            let grace_elapsed = self
                .shown_at
                .is_some_and(|t| t.elapsed() >= FOCUS_LOSS_GRACE);
            if self.seen_focus_since_show || grace_elapsed {
                self.hide_palette(&ctx);
                return;
            }
        }

        if self.handle_keyboard(&ctx) {
            return;
        }

        let selected_preview = self.selected_preview();
        let now = Instant::now();
        let dt = self
            .last_anim_tick
            .map_or(1.0 / 60.0, |prev| prev.elapsed().as_secs_f32())
            .clamp(0.001, 0.05);

        let anim_start = *self.anim_started_at.get_or_insert(now);
        let entrance_elapsed = anim_start.elapsed().as_secs_f32();

        let mut clicked_row: Option<usize> = None;
        let mut clicked_outside = false;
        let mut settings_actions: Option<SettingsActions> = None;
        let mut context_add_alias: Option<(String, String)> = None;
        let mut context_hide_app: Option<String> = None;

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                let canvas_rect = ui.max_rect();
                let target_bar_width = SEARCH_BAR_WIDTH.min(canvas_rect.width() - 28.0).max(400.0);
                let pose =
                    evaluate_entrance(entrance_elapsed, canvas_rect.width(), target_bar_width);

                let target_drawer_h = if pose.animating && entrance_elapsed < DROP_PHASE_SECS + 0.12
                {
                    0.0
                } else {
                    self.compute_target_drawer_height(selected_preview.is_some())
                };

                let drawer_delta = (target_drawer_h - self.drawer_height).abs();
                let drawer_animating = if drawer_delta >= 0.5 {
                    let factor = 1.0 - (-dt * DRAWER_EXPANSION_SPEED).exp();
                    self.drawer_height = lerp(self.drawer_height, target_drawer_h, factor);
                    true
                } else {
                    self.drawer_height = target_drawer_h;
                    false
                };

                let is_animating = pose.animating || drawer_animating;
                if is_animating {
                    self.last_anim_tick = Some(now);
                    ctx.request_repaint();
                } else {
                    self.last_anim_tick = None;
                }

                let results_panel_rect = if self.drawer_height > 2.0 {
                    Some(egui::Rect::from_min_size(
                        egui::pos2(pose.rect.left(), pose.rect.bottom() + RESULTS_GAP),
                        egui::vec2(pose.rect.width(), self.drawer_height),
                    ))
                } else {
                    None
                };
                let visible_hit_rect = match results_panel_rect {
                    Some(panel) => pose.rect.union(panel),
                    None => pose.rect,
                };

                let any_popup_open = egui::Popup::is_any_open(&ctx);
                clicked_outside = !any_popup_open
                    && ctx.input(|i| {
                        i.pointer.any_pressed()
                            && i.pointer
                                .interact_pos()
                                .is_some_and(|pos| !visible_hit_rect.contains(pos))
                    });
                if clicked_outside {
                    return;
                }

                // Paint blood-drop -> Neo-Glass stadium pill
                let pill_radius = if pose.animating {
                    pose.corner_radius
                } else {
                    PILL_CORNER_RADIUS
                };
                if pose.morph_t < 0.999 {
                    let drop_alpha = 1.0 - smoothstep(0.05, 0.55, pose.morph_t);
                    let pill_alpha = smoothstep(0.0, 0.45, pose.morph_t);
                    if pill_alpha > 0.01 {
                        self.surfaces.paint_neo_glass_rect(
                            ui.painter(),
                            pose.rect,
                            pill_radius,
                            pill_alpha,
                        );
                    }
                    if drop_alpha > 0.01 {
                        let drop_rect = egui::Rect::from_center_size(
                            pose.rect.center(),
                            egui::vec2(
                                lerp(pose.rect.width(), pose.rect.width().min(72.0), 0.35),
                                pose.rect.height(),
                            ),
                        );
                        paint_blood_drop(ui.painter(), drop_rect, drop_alpha);
                    }
                } else {
                    self.surfaces
                        .paint_neo_glass_rect(ui.painter(), pose.rect, pill_radius, 1.0);
                }

                // Vertically centered search bar contents
                let rest_bar_rect = egui::Rect::from_center_size(
                    egui::pos2(
                        canvas_rect.width() * 0.5,
                        DROP_REST_Y + SEARCH_BAR_HEIGHT * 0.5,
                    ),
                    egui::vec2(target_bar_width, SEARCH_BAR_HEIGHT),
                );
                let active_bar_rect = if pose.content_alpha > 0.01 && pose.rect.width() > 80.0 {
                    pose.rect
                } else {
                    rest_bar_rect
                };
                let search_inner_rect = egui::Rect::from_center_size(
                    active_bar_rect.center(),
                    egui::vec2(
                        (active_bar_rect.width() - SEARCH_H_PADDING * 2.0).max(20.0),
                        24.0,
                    ),
                );
                let clicked_pill_body = !self.settings_open
                    && ctx.input(|i| {
                        i.pointer.primary_pressed()
                            && i.pointer
                                .interact_pos()
                                .is_some_and(|pos| active_bar_rect.contains(pos))
                    });
                {
                    let mut search_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(search_inner_rect)
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    );
                    search_ui.spacing_mut().item_spacing.y = 0.0;
                    if pose.content_alpha <= 0.01 {
                        search_ui.set_clip_rect(egui::Rect::NOTHING);
                        search_ui.set_opacity(0.0);
                    } else {
                        search_ui.set_clip_rect(pose.rect.shrink(4.0));
                        if pose.content_alpha < 1.0 {
                            search_ui.set_opacity(pose.content_alpha);
                        }
                    }

                    match &self.active_view {
                        ActiveView::Settings => {
                            render_header_badge(&mut search_ui, "CFG", PaletteTheme::ACCENT);
                        }
                        ActiveView::CommandPicker(_) => {
                            render_header_badge(&mut search_ui, "CMD", PaletteTheme::ACCENT);
                        }
                        ActiveView::ModuleResults { badge_pill, .. } => {
                            render_header_badge(&mut search_ui, badge_pill, PaletteTheme::CLIP_ACCENT);
                        }
                        ActiveView::Compact | ActiveView::Launcher(_) => {
                            search_ui.label(
                                egui::RichText::new(">")
                                    .size(SEARCH_FONT_SIZE)
                                    .strong()
                                    .color(PaletteTheme::ACCENT),
                            );
                        }
                    }
                    search_ui.add_space(10.0);

                    if self.settings_open {
                        search_ui.label(
                            egui::RichText::new("Settings")
                                .size(SEARCH_FONT_SIZE)
                                .strong()
                                .color(PaletteTheme::TEXT_PRIMARY),
                        );
                        search_ui.with_layout(
                            egui::Layout::right_to_left(egui::Align::Center),
                            |ui| {
                                ui.label(
                                    egui::RichText::new("Ctrl+,")
                                        .size(11.5)
                                        .monospace()
                                        .color(PaletteTheme::TEXT_TERTIARY),
                                );
                            },
                        );
                    } else {
                        let avail_w = search_ui.available_width().max(20.0);
                        let resp = search_ui.add_sized(
                            [avail_w, 24.0],
                            egui::TextEdit::singleline(&mut self.query)
                                .id(self.search_id)
                                .frame(egui::Frame::NONE)
                                .margin(egui::vec2(0.0, 0.0))
                                .align(egui::Align2::LEFT_CENTER)
                                .desired_width(avail_w)
                                .font(egui::FontId::proportional(SEARCH_FONT_SIZE))
                                .text_color(PaletteTheme::TEXT_PRIMARY)
                                .hint_text(
                                    egui::RichText::new("Search apps, math, or /commands...")
                                        .color(PaletteTheme::TEXT_TERTIARY),
                                ),
                        );

                        if resp.changed() {
                            self.selected_index = 0;
                            self.scroll_to_selection = true;
                            self.refresh_results();
                            self.last_anim_tick = Some(now);
                            ctx.request_repaint();
                        }

                        if self.request_search_focus || clicked_pill_body {
                            resp.request_focus();
                            if resp.has_focus() {
                                self.request_search_focus = false;
                            }
                        }

                        if self.move_search_cursor_end {
                            if let Some(mut state) =
                                egui::TextEdit::load_state(&ctx, self.search_id)
                            {
                                let end = self.query.chars().count();
                                let ccursor = egui::text::CCursor::new(end);
                                state.cursor.set_char_range(Some(
                                    egui::text::CCursorRange::one(ccursor),
                                ));
                                state.store(&ctx, self.search_id);
                            }
                            self.move_search_cursor_end = false;
                        }
                    }
                }

                // Expanded Neo-Glass Card (Settings, Command Mode, Module Results, or Launcher)
                if let Some(drawer_rect) = results_panel_rect {
                    let drawer_alpha = smoothstep(0.0, 28.0, self.drawer_height);

                    self.surfaces.paint_neo_glass_rect(
                        ui.painter(),
                        drawer_rect,
                        RESULTS_CORNER_RADIUS,
                        drawer_alpha,
                    );

                    let content_rect = drawer_rect.shrink2(egui::vec2(14.0, 10.0));
                    if content_rect.height() > 8.0 && content_rect.width() > 40.0 {
                        let mut drawer_ui = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(content_rect)
                                .layout(egui::Layout::top_down(egui::Align::LEFT)),
                        );
                        drawer_ui.set_clip_rect(drawer_rect.shrink(2.0));
                        if drawer_alpha < 1.0 {
                            drawer_ui.set_opacity(drawer_alpha);
                        }

                        if self.settings_open {
                            let statuses = self.modules.statuses();
                            settings_actions = Some(self.settings_state.render(
                                &mut drawer_ui,
                                &ctx,
                                &mut self.config,
                                &statuses,
                            ));
                        } else {
                            let preview_height = if selected_preview.is_some() { 70.0 } else { 0.0 };
                            let footer_height = 34.0;
                            let list_height =
                                (drawer_ui.available_height() - footer_height - preview_height)
                                    .max(0.0);

                            if list_height > 4.0 {
                                let show_location = self.config.general.show_app_location;
                                let view_clone = self.active_view.clone();

                                egui::ScrollArea::vertical()
                                    .id_salt("palette_results_scroll")
                                    .max_height(list_height)
                                    .auto_shrink([false, false])
                                    .show(&mut drawer_ui, |ui| match view_clone {
                                        ActiveView::CommandPicker(items) => {
                                            if items.is_empty() {
                                                render_empty_state(ui, "No matching commands");
                                            } else {
                                                render_section_header(ui, "Commands");
                                                for (idx, cmd) in items.iter().enumerate() {
                                                    let is_selected = idx == self.selected_index;
                                                    let resp =
                                                        render_command_row(ui, cmd, is_selected);
                                                    if is_selected && self.scroll_to_selection {
                                                        resp.scroll_to_me(Some(egui::Align::Center));
                                                        self.scroll_to_selection = false;
                                                    }
                                                    if resp.clicked() {
                                                        clicked_row = Some(idx);
                                                    }
                                                }
                                            }
                                        }
                                        ActiveView::ModuleResults {
                                            header,
                                            empty_message,
                                            results,
                                            ..
                                        } => {
                                            if results.is_empty() {
                                                render_empty_state(ui, &empty_message);
                                            } else {
                                                render_section_header(ui, &header);
                                                for (idx, res) in results.iter().enumerate() {
                                                    let is_selected = idx == self.selected_index;
                                                    let resp =
                                                        render_module_result_row(ui, res, is_selected);
                                                    if is_selected && self.scroll_to_selection {
                                                        resp.scroll_to_me(Some(egui::Align::Center));
                                                        self.scroll_to_selection = false;
                                                    }
                                                    if resp.clicked() {
                                                        clicked_row = Some(idx);
                                                    }
                                                }
                                            }
                                        }
                                        ActiveView::Launcher(items) => {
                                            if items.is_empty() {
                                                let msg = if self.indexing {
                                                    "Indexing installed applications..."
                                                } else {
                                                    "No matching results"
                                                };
                                                render_empty_state(ui, msg);
                                            } else {
                                                let mut rendered_results_header = false;
                                                for (row_idx, item) in items.iter().enumerate() {
                                                    let is_selected =
                                                        row_idx == self.selected_index;
                                                    let resp = match item {
                                                        LauncherItem::Module(res) => {
                                                            if matches!(
                                                                res.kind,
                                                                ModuleResultKind::Calculator { .. }
                                                            ) {
                                                                render_section_header(
                                                                    ui,
                                                                    "Calculator",
                                                                );
                                                                let r = render_module_result_row(
                                                                    ui,
                                                                    res,
                                                                    is_selected,
                                                                );
                                                                if row_idx + 1 < items.len() {
                                                                    ui.add_space(6.0);
                                                                }
                                                                r
                                                            } else {
                                                                if !rendered_results_header {
                                                                    render_section_header(
                                                                        ui, "Results",
                                                                    );
                                                                    rendered_results_header = true;
                                                                }
                                                                render_module_result_row(
                                                                    ui,
                                                                    res,
                                                                    is_selected,
                                                                )
                                                            }
                                                        }
                                                        LauncherItem::Alias(alias) => {
                                                            if !rendered_results_header {
                                                                render_section_header(
                                                                    ui, "Results",
                                                                );
                                                                rendered_results_header = true;
                                                            }
                                                            let is_url = is_web_url(&alias.target);
                                                            let icon_tex = if is_url {
                                                                None
                                                            } else {
                                                                let cleaned = alias
                                                                    .target
                                                                    .trim()
                                                                    .trim_matches('"');
                                                                let expanded =
                                                                    crate::icons::expand_env_vars(
                                                                        cleaned,
                                                                    );
                                                                self.icon_cache.get_or_request(
                                                                    Path::new(&expanded),
                                                                )
                                                            };
                                                            render_alias_row(
                                                                ui,
                                                                alias,
                                                                icon_tex,
                                                                is_url,
                                                                show_location,
                                                                is_selected,
                                                            )
                                                        }
                                                        LauncherItem::BuiltinSettings => {
                                                            if !rendered_results_header {
                                                                render_section_header(
                                                                    ui, "Results",
                                                                );
                                                                rendered_results_header = true;
                                                            }
                                                            render_settings_command_row(
                                                                ui,
                                                                show_location,
                                                                is_selected,
                                                            )
                                                        }
                                                        LauncherItem::App(app_idx) => {
                                                            if !rendered_results_header {
                                                                render_section_header(
                                                                    ui, "Results",
                                                                );
                                                                rendered_results_header = true;
                                                            }
                                                            let entry = &self.apps[*app_idx];
                                                            let icon_tex = self
                                                                .icon_cache
                                                                .get_or_request(&entry.path);
                                                            let resp = render_app_row(
                                                                ui,
                                                                entry,
                                                                icon_tex,
                                                                show_location,
                                                                is_selected,
                                                            );
                                                            let entry_name = entry.name.clone();
                                                            let entry_target =
                                                                entry.path.display().to_string();
                                                            resp.context_menu(|ui| {
                                                                ui.set_min_width(155.0);
                                                                if ui
                                                                    .button(
                                                                        egui::RichText::new(
                                                                            "Add Alias...",
                                                                        )
                                                                        .size(12.5)
                                                                        .color(
                                                                            PaletteTheme::TEXT_PRIMARY,
                                                                        ),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    context_add_alias = Some((
                                                                        entry_name.clone(),
                                                                        entry_target.clone(),
                                                                    ));
                                                                    ui.close();
                                                                }
                                                                if ui
                                                                    .button(
                                                                        egui::RichText::new(
                                                                            "Hide from Search",
                                                                        )
                                                                        .size(12.5)
                                                                        .color(
                                                                            egui::Color32::from_rgb(
                                                                                252, 165, 165,
                                                                            ),
                                                                        ),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    context_hide_app =
                                                                        Some(entry_name.clone());
                                                                    ui.close();
                                                                }
                                                            });
                                                            resp
                                                        }
                                                    };

                                                    if is_selected && self.scroll_to_selection {
                                                        resp.scroll_to_me(Some(egui::Align::Center));
                                                        self.scroll_to_selection = false;
                                                    }
                                                    if resp.clicked() {
                                                        clicked_row = Some(row_idx);
                                                    }
                                                }
                                            }
                                        }
                                        ActiveView::Compact | ActiveView::Settings => {}
                                    });
                            }

                            if let Some(preview_text) = selected_preview
                                && drawer_ui.available_height() > footer_height + 24.0
                            {
                                drawer_ui.add_space(6.0);
                                egui::Frame::NONE
                                    .fill(PaletteTheme::CARD_FILL)
                                    .stroke(egui::Stroke::new(1.0, PaletteTheme::CARD_STROKE))
                                    .corner_radius(egui::CornerRadius::same(8))
                                    .inner_margin(egui::Margin::symmetric(10, 6))
                                    .show(&mut drawer_ui, |ui| {
                                        egui::ScrollArea::vertical()
                                            .id_salt("clip_preview_scroll")
                                            .max_height(46.0)
                                            .show(ui, |ui| {
                                                let snippet: String =
                                                    preview_text.chars().take(600).collect();
                                                ui.label(
                                                    egui::RichText::new(snippet)
                                                        .size(11.5)
                                                        .monospace()
                                                        .color(PaletteTheme::TEXT_SECONDARY),
                                                );
                                            });
                                    });
                            }

                            if drawer_ui.available_height() >= 24.0 {
                                drawer_ui.add_space(4.0);
                                drawer_ui.painter().hline(
                                    drawer_ui.available_rect_before_wrap().x_range(),
                                    drawer_ui.cursor().top(),
                                    egui::Stroke::new(1.0, PaletteTheme::SEPARATOR),
                                );
                                drawer_ui.add_space(6.0);

                                drawer_ui.horizontal(|ui| {
                                    ui.add_space(4.0);
                                    let count = self.total_result_count();
                                    let status_text = match &self.active_view {
                                        ActiveView::CommandPicker(_) => {
                                            format!("{count} commands")
                                        }
                                        ActiveView::ModuleResults { header, .. } => {
                                            format!("{count} items · {header}")
                                        }
                                        _ => format!("{count} matches  ·  /commands  ·  Ctrl+,"),
                                    };
                                    ui.label(
                                        egui::RichText::new(status_text)
                                            .size(11.5)
                                            .color(PaletteTheme::TEXT_TERTIARY),
                                    );

                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.add_space(2.0);
                                            render_keycap(ui, "Esc");
                                            ui.label(
                                                egui::RichText::new("Hide")
                                                    .size(11.5)
                                                    .color(PaletteTheme::TEXT_TERTIARY),
                                            );

                                            if let Some(action) = self.primary_action_label() {
                                                ui.add_space(10.0);
                                                render_keycap(ui, "Enter");
                                                ui.label(
                                                    egui::RichText::new(action)
                                                        .size(11.5)
                                                        .color(PaletteTheme::TEXT_SECONDARY),
                                                );
                                            }

                                            if matches!(
                                                self.active_view,
                                                ActiveView::CommandPicker(_)
                                            ) && count > 0
                                            {
                                                ui.add_space(10.0);
                                                render_keycap(ui, "Tab");
                                                ui.label(
                                                    egui::RichText::new("Autocomplete")
                                                        .size(11.5)
                                                        .color(PaletteTheme::TEXT_TERTIARY),
                                                );
                                            }
                                        },
                                    );
                                });
                            }
                        }
                    }
                }
            });

        if clicked_outside {
            self.hide_palette(&ctx);
            return;
        }

        if let Some((label, target)) = context_add_alias {
            self.open_settings_tab(&ctx, SettingsTab::Aliases);
            self.settings_state.begin_alias_for_app(label, target);
            return;
        }

        if let Some(app_name) = context_hide_app {
            if self.config.hide_app(&app_name) {
                let _ = self.config.save();
                self.refresh_results();
                self.last_anim_tick = Some(now);
                ctx.request_repaint();
            }
            return;
        }

        if let Some(actions) = settings_actions {
            self.apply_settings_actions(&ctx, actions);
        }

        if let Some(row_idx) = clicked_row {
            self.selected_index = row_idx;
            self.activate_selected(&ctx);
        }
    }
}

fn render_header_badge(ui: &mut egui::Ui, text: &str, fill: egui::Color32) {
    egui::Frame::NONE
        .fill(fill)
        .corner_radius(egui::CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(text)
                    .size(10.5)
                    .strong()
                    .color(egui::Color32::WHITE),
            );
        });
}

fn render_section_header(ui: &mut egui::Ui, title: &str) {
    ui.horizontal(|ui| {
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(title)
                .size(11.5)
                .strong()
                .color(PaletteTheme::TEXT_TERTIARY),
        );
    });
    ui.add_space(4.0);
}

fn render_empty_state(ui: &mut egui::Ui, message: &str) {
    ui.add_space(20.0);
    ui.vertical_centered(|ui| {
        ui.label(
            egui::RichText::new(message)
                .size(14.0)
                .color(PaletteTheme::TEXT_TERTIARY),
        );
    });
}

fn render_command_row(
    ui: &mut egui::Ui,
    cmd: &CommandPaletteItem,
    is_selected: bool,
) -> egui::Response {
    let desired_size = egui::vec2(ui.available_width(), 38.0);
    let (rect, resp) = ui.allocate_exact_size(desired_size, egui::Sense::click());

    paint_row_background(ui.painter(), rect, is_selected, resp.hovered());

    // Slash glyph tile
    let icon_rect = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 10.0, rect.center().y - 11.0),
        egui::vec2(22.0, 22.0),
    );
    ui.painter().rect(
        icon_rect,
        egui::CornerRadius::same(6),
        egui::Color32::from_rgba_unmultiplied_const(200, 16, 46, 38),
        egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied_const(230, 48, 72, 92),
        ),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        icon_rect.center(),
        egui::Align2::CENTER_CENTER,
        "/",
        egui::FontId::monospace(12.5),
        PaletteTheme::ACCENT,
    );

    // Trailing subtle crimson Command / Module badge
    let badge_rect = paint_crimson_pill_badge(ui.painter(), rect, cmd.badge);

    // Command name (`/settings`) + short description
    let text_left = icon_rect.right() + 12.0;
    let slash_galley = ui.painter().layout_no_wrap(
        cmd.slash.clone(),
        egui::FontId::monospace(13.5),
        PaletteTheme::TEXT_PRIMARY,
    );
    let slash_w = slash_galley.size().x;
    ui.painter().galley(
        egui::pos2(text_left, rect.center().y - slash_galley.size().y / 2.0),
        slash_galley,
        PaletteTheme::TEXT_PRIMARY,
    );

    let desc_left = text_left + slash_w + 12.0;
    let max_desc_w = (badge_rect.left() - 12.0 - desc_left).max(20.0);
    let desc_col = if is_selected {
        PaletteTheme::TEXT_SUBTITLE_SELECTED
    } else {
        PaletteTheme::TEXT_TERTIARY
    };
    let desc_galley = ui.painter().layout(
        cmd.description.clone(),
        egui::FontId::proportional(12.0),
        desc_col,
        max_desc_w,
    );
    ui.painter().galley(
        egui::pos2(desc_left, rect.center().y - desc_galley.size().y / 2.0),
        desc_galley,
        desc_col,
    );

    resp
}

fn render_module_result_row(
    ui: &mut egui::Ui,
    res: &ModuleResult,
    is_selected: bool,
) -> egui::Response {
    if let ModuleResultKind::Calculator { expression } = &res.kind {
        return render_calc_card(ui, expression, &res.title, is_selected);
    }

    let desired_size = egui::vec2(ui.available_width(), 38.0);
    let (rect, resp) = ui.allocate_exact_size(desired_size, egui::Sense::click());

    paint_row_background(ui.painter(), rect, is_selected, resp.hovered());

    let badge_rect = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 10.0, rect.center().y - 10.0),
        egui::vec2(26.0, 20.0),
    );
    ui.painter().rect_filled(
        badge_rect,
        egui::CornerRadius::same(6),
        PaletteTheme::CONTROL_SURFACE,
    );
    let glyph = if res.module_id == "clipboard" { "T" } else { "*" };
    ui.painter().text(
        badge_rect.center(),
        egui::Align2::CENTER_CENTER,
        glyph,
        egui::FontId::proportional(11.0),
        PaletteTheme::CLIP_ACCENT,
    );

    let meta_color = if is_selected {
        PaletteTheme::TEXT_SUBTITLE_SELECTED
    } else {
        PaletteTheme::TEXT_TERTIARY
    };

    let right_margin = rect.right() - 12.0;
    let meta_galley = ui.painter().layout_no_wrap(
        res.subtitle.clone(),
        egui::FontId::proportional(11.0),
        meta_color,
    );
    let meta_w = meta_galley.size().x;
    ui.painter().galley(
        egui::pos2(
            right_margin - meta_w,
            rect.center().y - meta_galley.size().y / 2.0,
        ),
        meta_galley,
        meta_color,
    );

    let text_left = badge_rect.right() + 10.0;
    let max_text_width = (right_margin - meta_w - 14.0 - text_left).max(40.0);
    let preview_galley = ui.painter().layout(
        res.title.clone(),
        egui::FontId::proportional(13.5),
        PaletteTheme::TEXT_PRIMARY,
        max_text_width,
    );
    ui.painter().galley(
        egui::pos2(
            text_left,
            rect.center().y - preview_galley.size().y / 2.0,
        ),
        preview_galley,
        PaletteTheme::TEXT_PRIMARY,
    );

    resp
}

fn render_calc_card(
    ui: &mut egui::Ui,
    expression: &str,
    display: &str,
    is_selected: bool,
) -> egui::Response {
    let desired_size = egui::vec2(ui.available_width(), 64.0);
    let (rect, resp) = ui.allocate_exact_size(desired_size, egui::Sense::click());

    let fill = if is_selected {
        PaletteTheme::ROW_SELECTED
    } else if resp.hovered() {
        PaletteTheme::ROW_HOVER
    } else {
        PaletteTheme::CARD_FILL
    };

    let stroke = if is_selected {
        egui::Stroke::new(1.0, PaletteTheme::CALC_ACCENT)
    } else {
        egui::Stroke::new(1.0, PaletteTheme::CARD_STROKE)
    };

    ui.painter().rect(
        rect,
        egui::CornerRadius::same(12),
        fill,
        stroke,
        egui::StrokeKind::Inside,
    );

    let mid_x = rect.left() + rect.width() * 0.46;

    let expr_galley = ui.painter().layout(
        expression.to_string(),
        egui::FontId::proportional(15.0),
        PaletteTheme::TEXT_SECONDARY,
        (mid_x - rect.left() - 28.0).max(60.0),
    );
    ui.painter().galley(
        egui::pos2(
            rect.left() + 16.0,
            rect.center().y - expr_galley.size().y / 2.0,
        ),
        expr_galley,
        PaletteTheme::TEXT_SECONDARY,
    );

    ui.painter().text(
        egui::pos2(mid_x, rect.center().y),
        egui::Align2::CENTER_CENTER,
        "=",
        egui::FontId::proportional(16.0),
        PaletteTheme::TEXT_TERTIARY,
    );

    let result_left = mid_x + 20.0;
    let max_res_w = (rect.right() - result_left - 16.0).max(60.0);
    let result_galley = ui.painter().layout(
        display.to_string(),
        egui::FontId::proportional(22.0),
        PaletteTheme::CALC_ACCENT,
        max_res_w,
    );
    ui.painter().galley(
        egui::pos2(
            rect.right() - 16.0 - result_galley.size().x,
            rect.center().y - result_galley.size().y / 2.0,
        ),
        result_galley,
        PaletteTheme::CALC_ACCENT,
    );

    resp
}

fn paint_crimson_pill_badge(painter: &egui::Painter, row_rect: egui::Rect, label: &str) -> egui::Rect {
    let right_margin = row_rect.right() - 12.0;
    let badge_galley = painter.layout_no_wrap(
        label.to_string(),
        egui::FontId::proportional(11.0),
        PaletteTheme::ACCENT,
    );
    let badge_w = badge_galley.size().x + 12.0;
    let badge_rect = egui::Rect::from_min_size(
        egui::pos2(right_margin - badge_w, row_rect.center().y - 9.5),
        egui::vec2(badge_w, 19.0),
    );
    painter.rect(
        badge_rect,
        egui::CornerRadius::same(5),
        egui::Color32::from_rgba_unmultiplied_const(200, 16, 46, 36),
        egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied_const(230, 48, 72, 84),
        ),
        egui::StrokeKind::Inside,
    );
    painter.galley(
        egui::pos2(
            badge_rect.left() + 6.0,
            badge_rect.center().y - badge_galley.size().y / 2.0,
        ),
        badge_galley,
        PaletteTheme::ACCENT,
    );
    badge_rect
}

fn is_web_url(target: &str) -> bool {
    let lower = target.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn render_alias_row(
    ui: &mut egui::Ui,
    alias: &AliasEntry,
    icon_tex: Option<egui::TextureId>,
    is_url: bool,
    show_subtitle: bool,
    is_selected: bool,
) -> egui::Response {
    let row_h = if show_subtitle { 42.0 } else { 34.0 };
    let desired_size = egui::vec2(ui.available_width(), row_h);
    let (rect, resp) = ui.allocate_exact_size(desired_size, egui::Sense::click());

    paint_row_background(ui.painter(), rect, is_selected, resp.hovered());

    let icon_size = if show_subtitle { 26.0 } else { 22.0 };
    let icon_rect = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 10.0, rect.center().y - icon_size * 0.5),
        egui::vec2(icon_size, icon_size),
    );
    if let Some(tex_id) = icon_tex {
        ui.painter().image(
            tex_id,
            icon_rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    } else if is_url {
        paint_web_globe_icon(ui.painter(), icon_rect);
    } else {
        ui.painter().rect(
            icon_rect,
            egui::CornerRadius::same(6),
            egui::Color32::from_rgba_unmultiplied_const(200, 16, 46, 54),
            egui::Stroke::new(
                1.0,
                egui::Color32::from_rgba_unmultiplied_const(230, 48, 72, 110),
            ),
            egui::StrokeKind::Inside,
        );
        ui.painter().text(
            icon_rect.center(),
            egui::Align2::CENTER_CENTER,
            "->",
            egui::FontId::monospace(10.0),
            PaletteTheme::TEXT_PRIMARY,
        );
    }

    let secondary_color = if is_selected {
        PaletteTheme::TEXT_SUBTITLE_SELECTED
    } else {
        PaletteTheme::TEXT_TERTIARY
    };

    let badge_rect = paint_crimson_pill_badge(ui.painter(), rect, "Alias");

    let text_left = icon_rect.right() + 12.0;
    let max_text_width = (badge_rect.left() - 12.0 - text_left).max(40.0);

    let title_text = if alias.label.trim().is_empty() {
        alias.keyword.clone()
    } else {
        format!("{}  ({})", alias.display_title(), alias.keyword)
    };
    let title_galley = ui.painter().layout(
        title_text,
        egui::FontId::proportional(14.0),
        PaletteTheme::TEXT_PRIMARY,
        max_text_width,
    );

    if show_subtitle {
        ui.painter().galley(
            egui::pos2(text_left, rect.top() + 5.0),
            title_galley,
            PaletteTheme::TEXT_PRIMARY,
        );
        let sub_galley = ui.painter().layout(
            alias.target.clone(),
            egui::FontId::proportional(11.0),
            secondary_color,
            max_text_width,
        );
        ui.painter().galley(
            egui::pos2(text_left, rect.top() + 23.0),
            sub_galley,
            secondary_color,
        );
    } else {
        ui.painter().galley(
            egui::pos2(text_left, rect.center().y - title_galley.size().y / 2.0),
            title_galley,
            PaletteTheme::TEXT_PRIMARY,
        );
    }

    resp
}

fn render_settings_command_row(
    ui: &mut egui::Ui,
    show_subtitle: bool,
    is_selected: bool,
) -> egui::Response {
    let row_h = if show_subtitle { 42.0 } else { 34.0 };
    let desired_size = egui::vec2(ui.available_width(), row_h);
    let (rect, resp) = ui.allocate_exact_size(desired_size, egui::Sense::click());

    paint_row_background(ui.painter(), rect, is_selected, resp.hovered());

    let icon_rect = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 10.0, rect.center().y - 12.0),
        egui::vec2(24.0, 24.0),
    );
    ui.painter().rect(
        icon_rect,
        egui::CornerRadius::same(6),
        PaletteTheme::FALLBACK_ICON_BG,
        egui::Stroke::new(1.0, PaletteTheme::FALLBACK_ICON_STROKE),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        icon_rect.center(),
        egui::Align2::CENTER_CENTER,
        "CFG",
        egui::FontId::monospace(8.5),
        PaletteTheme::ACCENT,
    );

    let secondary_color = if is_selected {
        PaletteTheme::TEXT_SUBTITLE_SELECTED
    } else {
        PaletteTheme::TEXT_TERTIARY
    };

    let badge_rect = paint_crimson_pill_badge(ui.painter(), rect, "Command");

    let text_left = icon_rect.right() + 12.0;
    let max_text_width = (badge_rect.left() - 12.0 - text_left).max(40.0);

    let title_galley = ui.painter().layout(
        "Settings".to_string(),
        egui::FontId::proportional(14.0),
        PaletteTheme::TEXT_PRIMARY,
        max_text_width,
    );
    if show_subtitle {
        ui.painter().galley(
            egui::pos2(text_left, rect.top() + 5.0),
            title_galley,
            PaletteTheme::TEXT_PRIMARY,
        );
        let sub_galley = ui.painter().layout(
            "Configure general options, aliases, hotkeys, and modules (Ctrl+,)".to_string(),
            egui::FontId::proportional(11.0),
            secondary_color,
            max_text_width,
        );
        ui.painter().galley(
            egui::pos2(text_left, rect.top() + 23.0),
            sub_galley,
            secondary_color,
        );
    } else {
        ui.painter().galley(
            egui::pos2(text_left, rect.center().y - title_galley.size().y / 2.0),
            title_galley,
            PaletteTheme::TEXT_PRIMARY,
        );
    }

    resp
}

fn render_app_row(
    ui: &mut egui::Ui,
    entry: &AppEntry,
    icon_tex: Option<egui::TextureId>,
    show_location: bool,
    is_selected: bool,
) -> egui::Response {
    let row_h = if show_location { 42.0 } else { 34.0 };
    let desired_size = egui::vec2(ui.available_width(), row_h);
    let (rect, resp) = ui.allocate_exact_size(desired_size, egui::Sense::click());

    paint_row_background(ui.painter(), rect, is_selected, resp.hovered());

    let icon_size = if show_location { 26.0 } else { 22.0 };
    let icon_rect = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 10.0, rect.center().y - icon_size * 0.5),
        egui::vec2(icon_size, icon_size),
    );
    if let Some(tex_id) = icon_tex {
        ui.painter().image(
            tex_id,
            icon_rect,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    } else {
        paint_monochrome_fallback_icon(ui.painter(), icon_rect, entry.kind);
    }

    let secondary_color = if is_selected {
        PaletteTheme::TEXT_SUBTITLE_SELECTED
    } else {
        PaletteTheme::TEXT_TERTIARY
    };

    let right_margin = rect.right() - 12.0;
    let kind_galley = ui.painter().layout_no_wrap(
        entry.kind.label().to_string(),
        egui::FontId::proportional(11.5),
        secondary_color,
    );
    let kind_width = kind_galley.size().x;
    ui.painter().galley(
        egui::pos2(
            right_margin - kind_width,
            rect.center().y - kind_galley.size().y / 2.0,
        ),
        kind_galley,
        secondary_color,
    );

    let text_left = icon_rect.right() + 12.0;
    let max_text_width = (right_margin - kind_width - 14.0 - text_left).max(40.0);

    let title_galley = ui.painter().layout(
        entry.name.clone(),
        egui::FontId::proportional(14.0),
        PaletteTheme::TEXT_PRIMARY,
        max_text_width,
    );

    if show_location {
        ui.painter().galley(
            egui::pos2(text_left, rect.top() + 5.0),
            title_galley,
            PaletteTheme::TEXT_PRIMARY,
        );

        let sub_galley = ui.painter().layout(
            entry.subtitle.clone(),
            egui::FontId::proportional(11.0),
            secondary_color,
            max_text_width,
        );
        ui.painter().galley(
            egui::pos2(text_left, rect.top() + 23.0),
            sub_galley,
            secondary_color,
        );
    } else {
        ui.painter().galley(
            egui::pos2(text_left, rect.center().y - title_galley.size().y / 2.0),
            title_galley,
            PaletteTheme::TEXT_PRIMARY,
        );
    }

    resp
}

fn paint_row_background(painter: &egui::Painter, rect: egui::Rect, is_selected: bool, hovered: bool) {
    if is_selected {
        painter.rect(
            rect,
            egui::CornerRadius::same(10),
            PaletteTheme::ROW_SELECTED,
            egui::Stroke::new(1.0, PaletteTheme::ROW_SELECTED_STROKE),
            egui::StrokeKind::Inside,
        );
    } else if hovered {
        painter.rect_filled(rect, egui::CornerRadius::same(10), PaletteTheme::ROW_HOVER);
    }
}

fn paint_web_globe_icon(painter: &egui::Painter, rect: egui::Rect) {
    painter.rect(
        rect,
        egui::CornerRadius::same(6),
        PaletteTheme::FALLBACK_ICON_BG,
        egui::Stroke::new(1.0, PaletteTheme::FALLBACK_ICON_STROKE),
        egui::StrokeKind::Inside,
    );

    let center = rect.center();
    let r = rect.width() * 0.30;
    let stroke = egui::Stroke::new(1.2, PaletteTheme::TEXT_SECONDARY);

    painter.circle_stroke(center, r, stroke);
    painter.line_segment(
        [
            egui::pos2(center.x - r, center.y),
            egui::pos2(center.x + r, center.y),
        ],
        stroke,
    );

    let mut left_arc = Vec::with_capacity(9);
    let mut right_arc = Vec::with_capacity(9);
    for i in 0..=8 {
        let t = -std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * (i as f32 / 8.0);
        let y = center.y + t.sin() * r;
        let dx = t.cos() * r * 0.48;
        left_arc.push(egui::pos2(center.x - dx, y));
        right_arc.push(egui::pos2(center.x + dx, y));
    }
    painter.add(egui::Shape::line(left_arc, stroke));
    painter.add(egui::Shape::line(right_arc, stroke));
}

fn paint_monochrome_fallback_icon(painter: &egui::Painter, rect: egui::Rect, kind: EntryKind) {
    painter.rect(
        rect,
        egui::CornerRadius::same(6),
        PaletteTheme::FALLBACK_ICON_BG,
        egui::Stroke::new(1.0, PaletteTheme::FALLBACK_ICON_STROKE),
        egui::StrokeKind::Inside,
    );

    let glyph = match kind {
        EntryKind::Application => "□",
        EntryKind::Executable => ">_",
    };
    let size = match kind {
        EntryKind::Application => 12.0,
        EntryKind::Executable => 9.5,
    };
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        glyph,
        egui::FontId::monospace(size),
        PaletteTheme::TEXT_SECONDARY,
    );
}

fn render_keycap(ui: &mut egui::Ui, label: &str) {
    egui::Frame::NONE
        .fill(PaletteTheme::CONTROL_SURFACE)
        .corner_radius(egui::CornerRadius::same(5))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(label)
                    .size(10.5)
                    .color(PaletteTheme::TEXT_SECONDARY),
            );
        });
}

fn configure_visuals(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = egui::Color32::TRANSPARENT;
    visuals.window_fill = egui::Color32::from_rgba_unmultiplied_const(16, 16, 22, 242);
    visuals.window_stroke = egui::Stroke::new(
        1.0,
        egui::Color32::from_rgba_unmultiplied_const(200, 16, 46, 115),
    );
    visuals.window_corner_radius = egui::CornerRadius::same(10);
    visuals.window_shadow = egui::Shadow::NONE;
    visuals.popup_shadow = egui::Shadow::NONE;
    visuals.widgets.hovered.bg_fill = PaletteTheme::ROW_SELECTED;
    visuals.widgets.active.bg_fill = PaletteTheme::ROW_SELECTED;
    visuals.override_text_color = Some(PaletteTheme::TEXT_PRIMARY);
    visuals.selection.bg_fill = egui::Color32::from_rgba_unmultiplied_const(230, 25, 46, 84);
    visuals.selection.stroke = egui::Stroke::new(1.0, PaletteTheme::ACCENT);
    ctx.set_visuals(visuals);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn water_drop_animation_phases_and_settlement() {
        assert!((ENTRANCE_TOTAL_SECS - 0.440).abs() < 1e-4);

        let start = evaluate_entrance(0.0, 680.0, SEARCH_BAR_WIDTH);
        assert!(start.animating);
        assert!((start.rect.width() - DROPLET_WIDTH).abs() < 0.01);
        assert!(start.rect.top() < 10.0);
        assert_eq!(start.content_alpha, 0.0);

        let impact = evaluate_entrance(DROP_PHASE_SECS, 680.0, SEARCH_BAR_WIDTH);
        assert!(impact.animating);
        assert!((impact.rect.center().y - (DROP_REST_Y + SEARCH_BAR_HEIGHT * 0.5)).abs() < 0.5);

        let mid_spring =
            evaluate_entrance(DROP_PHASE_SECS + EXPAND_PHASE_SECS * 0.72, 680.0, SEARCH_BAR_WIDTH);
        assert!(mid_spring.animating);
        assert!(mid_spring.rect.width() >= SEARCH_BAR_WIDTH);
        assert!(mid_spring.rect.width() <= 668.0);
        assert!(mid_spring.content_alpha > 0.0);

        let settled = evaluate_entrance(ENTRANCE_TOTAL_SECS + 0.01, 680.0, SEARCH_BAR_WIDTH);
        assert!(!settled.animating);
        assert!((settled.rect.width() - SEARCH_BAR_WIDTH).abs() < 0.01);
        assert!((settled.rect.height() - SEARCH_BAR_HEIGHT).abs() < 0.01);
        assert!((settled.rect.top() - DROP_REST_Y).abs() < 0.01);
        assert_eq!(settled.content_alpha, 1.0);
    }
}
