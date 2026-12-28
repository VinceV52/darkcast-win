use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use eframe::egui;
use eframe::egui::epaint::{Mesh, Vertex};

use crate::commands::{CommandPaletteItem, CommandRoute, CommandRouter};
use crate::config::{AliasEntry, Config};
use crate::frecency::FrecencyStore;
use crate::hotkey::{AppEvent, HotkeyTrayHost};
use crate::icons::IconCache;
use crate::indexer::{AppEntry, AppMatcher, EntryKind, spawn_indexer};
use crate::modules::audio_switcher::AudioSwitcherModule;
use crate::modules::bangs::BangsModule;
use crate::modules::calc::CalculatorModule;
use crate::modules::clipboard::ClipboardModule;
use crate::modules::color_picker::ColorPickerModule;
use crate::modules::emoji::EmojiModule;
use crate::modules::file_search::{ACTION_COPY_PREFIX, ACTION_REVEAL_PREFIX, FileSearchModule};
use crate::modules::ocr::OcrModule;
use crate::modules::process_killer::ProcessKillerModule;
use crate::modules::screenshot::ScreenshotModule;
use crate::modules::snippets::SnippetsModule;
use crate::modules::{ModuleAction, ModuleRegistry, ModuleResult, ModuleResultKind};
use crate::onboarding::WelcomeTour;
use crate::settings::{SettingsActions, SettingsState, SettingsTab};
use crate::startup_anim::StartupAnimation;
use crate::surface::{SurfaceTextures, paint_blood_drop};
use crate::win32;

const FOCUS_LOSS_GRACE: Duration = Duration::from_millis(250);
const COPY_FLASH_DURATION: Duration = Duration::from_millis(120);

// Top-of-screen 3-stage organic liquid wake morph timings & geometry (420ms total, logical px).
const ENTRANCE_TOTAL_SECS: f32 = 0.420;
const STAGE1_DROP_END: f32 = 0.28;
const STAGE2_SPREAD_END: f32 = 0.68;
const LIQUID_SPREAD_HEIGHT: f32 = 15.0;
const LIQUID_OVERSHOOT_FACTOR: f32 = 1.12;
const MICRO_DROP_START: f32 = 0.50;
const MICRO_DROP_END: f32 = 0.72;
const DROP_REST_Y: f32 = 140.0;
const SEARCH_BAR_WIDTH: f32 = 640.0;
const SEARCH_BAR_HEIGHT: f32 = 54.0;
const PILL_CORNER_RADIUS: f32 = 27.0;
const RESULTS_GAP: f32 = 8.0;
const RESULTS_CORNER_RADIUS: f32 = 18.0;
const SEARCH_H_PADDING: f32 = 22.0;
const SEARCH_FONT_SIZE: f32 = 16.5;
const CAP_INSET: f32 = 1.0;
const CAP_LEFT_PADDING: f32 = 16.0;
const CAP_RIGHT_PADDING: f32 = 16.0;
const CAP_TEXT_GAP: f32 = 12.0;
const CAP_FONT_SIZE: f32 = 13.0;
const CAP_CORNER_SEGMENTS: usize = 16;
const DROPLET_WIDTH: f32 = 32.0;
const DROPLET_HEIGHT: f32 = 44.0;
const DROPLET_IMPACT_WIDTH: f32 = 26.0;
const DROPLET_IMPACT_HEIGHT: f32 = 60.0;
const LIQUID_RIBBON_COLS: usize = 64;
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

#[derive(Debug, Clone, Copy)]
struct CopyFlashState {
    row_index: usize,
    started_at: Instant,
    auto_paste: bool,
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
    drop_alpha: f32,
    liquid_alpha: f32,
    glass_alpha: f32,
    ripple_amp: f32,
    spread_energy: f32,
    micro_detach: f32,
    content_alpha: f32,
    progress: f32,
    elapsed_secs: f32,
    animating: bool,
}

fn evaluate_entrance(elapsed_secs: f32, canvas_width: f32, target_bar_width: f32) -> EntrancePose {
    let center_x = canvas_width * 0.5;
    let rest_center_y = DROP_REST_Y + SEARCH_BAR_HEIGHT * 0.5;
    let progress = (elapsed_secs / ENTRANCE_TOTAL_SECS).clamp(0.0, 1.0);

    let max_safe_w = (canvas_width - 14.0).max(target_bar_width);
    let overshoot_w = (target_bar_width * LIQUID_OVERSHOOT_FACTOR).min(max_safe_w);

    // Micro-droplet detachment curve (`0.50 -> 0.72`): breaks off past tips and snaps right back in.
    let micro_detach = if (MICRO_DROP_START..=MICRO_DROP_END).contains(&progress) {
        let mt = (progress - MICRO_DROP_START) / (MICRO_DROP_END - MICRO_DROP_START);
        (PI * mt).sin().powf(0.85)
    } else {
        0.0
    };

    // Stage 1 — Drop (0.00 – 0.28): gravity acceleration elongating into a sleek teardrop.
    if progress <= STAGE1_DROP_END {
        let t1 = (progress / STAGE1_DROP_END).clamp(0.0, 1.0);
        let y_t = t1 * t1; // ease_in_quad
        let w = lerp(DROPLET_WIDTH, DROPLET_IMPACT_WIDTH, t1);
        let h = lerp(DROPLET_HEIGHT, DROPLET_IMPACT_HEIGHT, t1);
        let start_center_y = h * 0.34;
        let center_y = lerp(start_center_y, rest_center_y, y_t);

        let rect = egui::Rect::from_center_size(egui::pos2(center_x, center_y), egui::vec2(w, h));
        return EntrancePose {
            rect,
            corner_radius: (w * 0.5).min(h * 0.5),
            drop_alpha: 1.0,
            liquid_alpha: 0.0,
            glass_alpha: 0.0,
            ripple_amp: 0.0,
            spread_energy: 0.0,
            micro_detach: 0.0,
            content_alpha: 0.0,
            progress,
            elapsed_secs,
            animating: true,
        };
    }

    // Stage 2 — Organic Liquid Splash/Spread (0.28 – 0.68): flattens and shoots outward into a
    // rippled multi-segment liquid ribbon overshooting to ~112% width with tip micro-droplets.
    if progress <= STAGE2_SPREAD_END {
        let t2 = ((progress - STAGE1_DROP_END) / (STAGE2_SPREAD_END - STAGE1_DROP_END))
            .clamp(0.0, 1.0);
        let w_t = ease_out_cubic(t2);
        let h_t = ease_out_quart(t2);

        let w = lerp(DROPLET_IMPACT_WIDTH, overshoot_w, w_t);
        let h = lerp(DROPLET_IMPACT_HEIGHT, LIQUID_SPREAD_HEIGHT, h_t);
        let radius = (h * 0.5).min(w * 0.5);

        let drop_alpha = 1.0 - smoothstep(0.0, 0.34, t2);
        let liquid_alpha = smoothstep(0.0, 0.24, t2);
        let ripple_amp = 4.6 * smoothstep(0.05, 0.42, t2);
        let spread_energy = (PI * t2).sin().powf(0.75);

        let rect =
            egui::Rect::from_center_size(egui::pos2(center_x, rest_center_y), egui::vec2(w, h));
        return EntrancePose {
            rect,
            corner_radius: radius,
            drop_alpha,
            liquid_alpha,
            glass_alpha: 0.0,
            ripple_amp,
            spread_energy,
            micro_detach,
            content_alpha: 0.0,
            progress,
            elapsed_secs,
            animating: true,
        };
    }

    // Stage 3 — Surface-Tension Condense (0.68 – 1.00): ripples damp harmonically to 0, width
    // pulls cleanly from 112% -> 100%, height expands to full search bar, text fades in 0.72 -> 1.00.
    if progress < 1.0 {
        let t3 = ((progress - STAGE2_SPREAD_END) / (1.0 - STAGE2_SPREAD_END)).clamp(0.0, 1.0);
        // Damped harmonic pull-back blended with ease_out_cubic for crisp surface-tension settlement.
        let harmonic = (-5.2 * t3).exp() * (t3 * PI * 2.2).cos();
        let w_t = (ease_out_cubic(t3) - harmonic * 0.04 * (1.0 - t3)).clamp(0.0, 1.02);
        let h_t = ease_out_cubic(t3);

        let w = lerp(overshoot_w, target_bar_width, w_t).clamp(target_bar_width * 0.992, max_safe_w);
        let h = lerp(LIQUID_SPREAD_HEIGHT, SEARCH_BAR_HEIGHT, h_t);
        let radius = (h * 0.5).min(w * 0.5);

        let ripple_amp = 4.6 * (-4.8 * t3).exp() * (1.0 - t3);
        let glass_alpha = smoothstep(0.08, 0.74, t3);
        let liquid_alpha = 1.0 - smoothstep(0.28, 0.96, t3);
        let content_alpha = smoothstep(0.72, 1.0, progress);

        let rect =
            egui::Rect::from_center_size(egui::pos2(center_x, rest_center_y), egui::vec2(w, h));
        return EntrancePose {
            rect,
            corner_radius: radius,
            drop_alpha: 0.0,
            liquid_alpha,
            glass_alpha,
            ripple_amp,
            spread_energy: (1.0 - t3).powi(2) * 0.4,
            micro_detach,
            content_alpha,
            progress,
            elapsed_secs,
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
        drop_alpha: 0.0,
        liquid_alpha: 0.0,
        glass_alpha: 1.0,
        ripple_amp: 0.0,
        spread_energy: 0.0,
        micro_detach: 0.0,
        content_alpha: 1.0,
        progress: 1.0,
        elapsed_secs,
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

fn ease_out_quart(t: f32) -> f32 {
    let inv = 1.0 - t;
    1.0 - inv * inv * inv * inv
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
    frecency: FrecencyStore,
    icon_cache: IconCache,
    surfaces: SurfaceTextures,
    startup_anim: StartupAnimation,
    welcome_tour: WelcomeTour,
    pending_first_run_onboarding: bool,
    modules: ModuleRegistry,
    command_router: CommandRouter,
    active_view: ActiveView,
    settings_open: bool,
    settings_state: SettingsState,
    selected_index: usize,
    scroll_to_selection: bool,
    hwnd: Option<isize>,
    prev_foreground_hwnd: Option<isize>,
    visible: bool,
    initial_park_confirmed: bool,
    pending_onscreen_snap: bool,
    warmup_frames: u8,
    pending_hide_frames: u8,
    pending_working_set_trim: bool,
    pending_auto_paste: bool,
    should_exit: bool,
    request_search_focus: bool,
    move_search_cursor_end: bool,
    shown_at: Option<Instant>,
    anim_started_at: Option<Instant>,
    seen_focus_since_show: bool,
    drawer_height: f32,
    last_anim_tick: Option<Instant>,
    last_file_search_gen: u64,
    copy_flash: Option<CopyFlashState>,
    active_command: Option<String>,
    query: String,
    search_id: egui::Id,
}

impl DarkcastApp {
    pub fn new(cc: &eframe::CreationContext<'_>, mut config: Config) -> Self {
        // Clear the shared Win32 window class background brush to NULL (`GCLP_HBRBACKGROUND = 0`)
        // and suppress `WM_ERASEBKGND` before frame 0 so neither the palette, startup overlay, nor
        // Welcome Tour ever flashes Windows' default white brush on launch (without cloaking).
        if let Some(hwnd) = win32::extract_hwnd(cc) {
            win32::clear_class_background_brush(hwnd);
        }

        configure_native_fonts(&cc.egui_ctx);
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
        let mut startup_anim = StartupAnimation::new();
        let welcome_tour = WelcomeTour::new();
        let pending_first_run_onboarding = !config.general.onboarding_completed;
        if config.general.startup_animation && pending_first_run_onboarding {
            let layout = win32::active_cursor_monitor_layout();
            // Single-viewport handoff: StartupAnimation renders the centered 720x460 Welcome Tour
            // directly inside the same overlay viewport at `elapsed >= 3.15s` (no second window).
            startup_anim.trigger_with_welcome_morph(
                &cc.egui_ctx,
                layout,
                win32::get_external_foreground_window(),
            );
        } else if config.general.startup_animation {
            startup_anim.trigger(&cc.egui_ctx);
        } else if pending_first_run_onboarding {
            cc.egui_ctx.request_repaint();
        }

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
        crate::modules::file_search::configure_host(
            config.file_search.clone(),
            cc.egui_ctx.clone(),
        );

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
        modules.register(FileSearchModule::DESCRIPTOR, &config);

        Self {
            config,
            event_rx,
            hotkey_host,
            index_tx,
            index_rx,
            apps: Vec::new(),
            indexing: true,
            matcher: AppMatcher::new(),
            frecency: FrecencyStore::load_default(),
            icon_cache,
            surfaces,
            startup_anim,
            welcome_tour,
            pending_first_run_onboarding,
            modules,
            command_router: CommandRouter::new(),
            active_view: ActiveView::Compact,
            settings_open: false,
            settings_state: SettingsState::default(),
            selected_index: 0,
            scroll_to_selection: false,
            hwnd: None,
            prev_foreground_hwnd: None,
            visible: false,
            initial_park_confirmed: false,
            pending_onscreen_snap: false,
            warmup_frames: 0,
            pending_hide_frames: 0,
            pending_working_set_trim: false,
            pending_auto_paste: false,
            should_exit: false,
            request_search_focus: false,
            move_search_cursor_end: false,
            shown_at: None,
            anim_started_at: None,
            seen_focus_since_show: false,
            drawer_height: 0.0,
            last_anim_tick: None,
            last_file_search_gen: 0,
            copy_flash: None,
            active_command: None,
            query: String::new(),
            search_id: egui::Id::unique("darkcast_search_input"),
        }
    }

    fn canvas_logical_size(&self) -> (f32, f32) {
        let w = (self.config.general.window_width + 120.0).max(780.0);
        let h = (self.config.general.window_height + 180.0).max(620.0);
        (w, h)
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
        self.settings_state.set_tab(tab);
        self.settings_state.reset_transient();
        self.config.general.start_at_login = win32::is_start_at_login_enabled();
        self.active_command = None;
        self.query.clear();
        self.selected_index = 0;
        self.active_view = ActiveView::Settings;
        self.last_anim_tick = Some(Instant::now());
        ctx.request_repaint();
    }

    fn close_settings_to_search(&mut self, ctx: &egui::Context) {
        self.settings_open = false;
        self.settings_state.reset_transient();
        self.active_command = None;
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
                        let row_h = if results.first().is_some_and(|r| r.module_id == "file_search")
                        {
                            46.0
                        } else {
                            40.0
                        };
                        acc += SECTION_HEADER_H + std_count as f32 * row_h;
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

    fn build_module_empty_message(&mut self, cmd: &str, args: &str) -> String {
        if cmd.eq_ignore_ascii_case("cb") {
            if args.trim().is_empty() {
                "Clipboard history is empty".to_string()
            } else {
                "No matching clipboard entries".to_string()
            }
        } else if cmd.eq_ignore_ascii_case("calc") {
            "Type a math expression or conversion (e.g. 75f to c)".to_string()
        } else if cmd.eq_ignore_ascii_case("emoji") {
            "No matching emojis".to_string()
        } else if cmd.eq_ignore_ascii_case("snip") {
            "No saved snippets — add some in Settings → Modules".to_string()
        } else if cmd.eq_ignore_ascii_case("kill") {
            "No matching user processes".to_string()
        } else if cmd.eq_ignore_ascii_case("audio") {
            "No active playback audio devices found".to_string()
        } else if cmd.eq_ignore_ascii_case("f") {
            self.last_file_search_gen = crate::modules::file_search::index_generation();
            if crate::modules::file_search::is_indexing() {
                "Indexing personal folders...".to_string()
            } else {
                "No matching files — check folders in Settings → Modules".to_string()
            }
        } else {
            format!("No results for {}", command_pill_label(cmd))
        }
    }

    fn activate_command_pill(&mut self, ctx: &egui::Context, cmd: String, initial_query: String) {
        self.frecency.record(FrecencyStore::command_id(&cmd));
        self.active_command = Some(cmd);
        self.query = initial_query;
        self.selected_index = 0;
        self.scroll_to_selection = true;
        self.request_search_focus = true;
        self.move_search_cursor_end = true;
        self.refresh_results();
        self.last_anim_tick = Some(Instant::now());
        ctx.request_repaint();
    }

    fn refresh_results(&mut self) {
        if self.settings_open {
            self.active_view = ActiveView::Settings;
            self.selected_index = 0;
            return;
        }

        let now_secs = FrecencyStore::now_unix_secs();

        // Promote typed/pasted `/<cmd> <args>` (or clipboard quick prefix) into an active command pill.
        if self.active_command.is_none()
            && let Some((cmd, rest)) = try_promote_command_query(
                &self.query,
                &self.modules,
                &self.config.modules.clipboard.prefix,
            )
        {
            self.frecency.record(FrecencyStore::command_id(&cmd));
            self.active_command = Some(cmd);
            self.query = rest;
            self.move_search_cursor_end = true;
            self.request_search_focus = true;
        }

        // 0. Active Command Pill Mode: route `query` directly to the active module without `/cmd `.
        if let Some(cmd) = self.active_command.clone() {
            if let Some(results) = self.modules.query_slash(&cmd, &self.query) {
                let header = self
                    .modules
                    .module_name_for_slash(&cmd)
                    .map(str::to_string)
                    .unwrap_or_else(|| command_pill_label(&cmd).to_string());
                let args_snapshot = self.query.clone();
                let empty_message = self.build_module_empty_message(&cmd, &args_snapshot);
                self.active_view = ActiveView::ModuleResults {
                    header,
                    badge_pill: command_pill_label(&cmd).to_string(),
                    empty_message,
                    results,
                };
                self.clamp_selection();
                return;
            }
            // Module is no longer enabled — exit pill cleanly.
            self.active_command = None;
        }

        if self.query.is_empty() {
            self.active_view = ActiveView::Compact;
            self.selected_index = 0;
            return;
        }

        // 1. `/commands` Router Mode
        if self.query.starts_with('/') {
            let frecency = &self.frecency;
            match self.command_router.route_with_frecency(
                &self.query,
                &self.modules,
                |slash| frecency.boost_for(&FrecencyStore::command_id(slash), now_secs),
            ) {
                CommandRoute::Picker(items) => {
                    self.active_view = ActiveView::CommandPicker(items);
                }
                CommandRoute::ActiveModule {
                    command,
                    module_name,
                    results,
                } => {
                    let bare_cmd = command.trim_start_matches('/');
                    let args = self
                        .query
                        .split_once(' ')
                        .map(|(_, rest)| rest)
                        .unwrap_or("")
                        .to_string();
                    let empty_message = self.build_module_empty_message(bare_cmd, &args);
                    self.active_view = ActiveView::ModuleResults {
                        header: module_name,
                        badge_pill: command_pill_label(bare_cmd).to_string(),
                        empty_message,
                        results,
                    };
                }
            }
            self.clamp_selection();
            return;
        }

        // 2. Standard Launcher Search: passive module hits -> custom aliases -> Settings hint -> apps
        let trimmed = self.query.trim();
        let mut items: Vec<LauncherItem> = Vec::new();
        if !trimmed.is_empty() {
            let lower = trimmed.to_ascii_lowercase();

            // Passive modules (e.g. Inline Calculator)
            for mod_res in self.modules.query_passive(trimmed) {
                items.push(LauncherItem::Module(mod_res));
            }

            // Custom Aliases (exact -> prefix -> contains, ranked by local frecency within each tier)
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
            let sort_aliases = |bucket: &mut Vec<AliasEntry>| {
                bucket.sort_by(|a, b| {
                    let ba = self
                        .frecency
                        .boost_for(&FrecencyStore::alias_id(&a.keyword), now_secs);
                    let bb = self
                        .frecency
                        .boost_for(&FrecencyStore::alias_id(&b.keyword), now_secs);
                    bb.cmp(&ba).then_with(|| a.keyword.cmp(&b.keyword))
                });
            };
            sort_aliases(&mut exact_aliases);
            sort_aliases(&mut prefix_aliases);
            sort_aliases(&mut other_aliases);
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

            // Installed applications (excluding user-hidden entries), boosted by local frecency
            let hidden_apps = &self.config.hidden_apps;
            let frecency = &self.frecency;
            let matched_apps = self.matcher.search_with_frecency(
                &self.apps,
                trimmed,
                self.config.general.max_results,
                |e| hidden_apps.iter().any(|h| h.eq_ignore_ascii_case(&e.name)),
                |e| frecency.boost_for(&FrecencyStore::app_id(&e.path), now_secs),
            );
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

    fn show_palette(
        &mut self,
        ctx: &egui::Context,
        initial_command: Option<String>,
        open_settings: bool,
    ) {
        let was_parked = !self.visible || self.pending_hide_frames > 0;
        if was_parked {
            self.prev_foreground_hwnd = win32::get_external_foreground_window();
        }

        // 1. Reset search input, animation progress (0.0), and palette state while still parked
        //    off-screen at (-32000, -32000). Paint 1 clean transparent warmup frame off-screen
        //    before snapping onto the active monitor so DWM never flashes over MPO games/apps.
        self.visible = true;
        self.initial_park_confirmed = true;
        self.pending_onscreen_snap = was_parked;
        self.warmup_frames = 0;
        self.pending_hide_frames = 0;
        self.shown_at = Some(Instant::now());
        self.anim_started_at = None;
        self.seen_focus_since_show = false;
        self.request_search_focus = !open_settings;
        self.move_search_cursor_end = false;
        self.drawer_height = 0.0;
        self.last_anim_tick = Some(Instant::now());
        self.settings_open = open_settings;
        self.copy_flash = None;
        self.active_command = if open_settings { None } else { initial_command };
        self.query.clear();
        if open_settings {
            self.settings_state.set_tab(SettingsTab::General);
            self.settings_state.reset_transient();
            self.config.general.start_at_login = win32::is_start_at_login_enabled();
        }
        self.selected_index = 0;
        self.scroll_to_selection = true;
        self.refresh_results();

        // If already on-screen, ensure focus immediately; if parked off-screen, ui() will paint
        // 1 clean transparent frame off-screen and then snap onto the cursor monitor in one shot.
        if !was_parked && let Some(hwnd) = self.hwnd {
            let (canvas_w, canvas_h) = self.canvas_logical_size();
            let bar_center_offset = DROP_REST_Y + SEARCH_BAR_HEIGHT * 0.5;
            win32::snap_and_focus_palette_on_cursor_monitor(
                hwnd,
                canvas_w,
                canvas_h,
                bar_center_offset,
            );
        }
        ctx.request_repaint();
    }

    fn hide_palette(&mut self, ctx: &egui::Context) {
        if !self.visible || self.pending_hide_frames > 0 {
            return;
        }
        self.pending_onscreen_snap = false;
        self.warmup_frames = 0;
        self.pending_hide_frames = 2;
        self.shown_at = None;
        self.anim_started_at = None;
        self.seen_focus_since_show = false;
        self.request_search_focus = false;
        self.settings_open = false;
        self.settings_state.reset_transient();
        self.drawer_height = 0.0;
        self.last_anim_tick = None;
        self.copy_flash = None;
        self.active_command = None;
        self.query.clear();
        self.active_view = ActiveView::Compact;
        self.selected_index = 0;
        ctx.request_repaint();
    }

    fn finalize_hide(&mut self, ctx: &egui::Context) {
        let _ = ctx;
        self.visible = false;
        self.pending_onscreen_snap = false;
        self.warmup_frames = 0;
        self.pending_hide_frames = 0;
        if let Some(hwnd) = self.hwnd {
            // Keep the OpenGL window alive and warm off-screen at (-32000, -32000) so waking
            // over fullscreen/borderless games or GPU apps never flashes an uninitialized surface.
            win32::park_window_offscreen(hwnd);
        }
        if let Some(prev) = self.prev_foreground_hwnd.take() {
            win32::restore_foreground_window(prev);
        }
        self.modules.notify_palette_hide();

        // Simulate Ctrl+V strictly after focus returns to the previous app.
        if self.pending_auto_paste {
            self.pending_auto_paste = false;
            win32::simulate_paste_after_delay(60);
        }

        // Only trim working-set pages after the window is parked off-screen, never during wake.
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
                self.copy_flash = Some(CopyFlashState {
                    row_index: self.selected_index,
                    started_at: Instant::now(),
                    auto_paste: false,
                });
                ctx.request_repaint();
            }
            ModuleAction::CopyPasteAndHide(text) => {
                let _ = win32::set_clipboard_text(&text);
                self.copy_flash = Some(CopyFlashState {
                    row_index: self.selected_index,
                    started_at: Instant::now(),
                    auto_paste: true,
                });
                ctx.request_repaint();
            }
            ModuleAction::OpenSettingsTab(tab) => {
                self.open_settings_tab(ctx, tab);
            }
            ModuleAction::ActivateCommand(cmd) => {
                self.activate_command_pill(ctx, cmd, String::new());
            }
            ModuleAction::SetQuery(new_query) => {
                self.active_command = None;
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
                self.modules.notify_reload();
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
                    self.frecency.record(FrecencyStore::command_id(&cmd.slash));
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
                        self.frecency.record(FrecencyStore::alias_id(&alias.keyword));
                        let target = alias.target.clone();
                        self.hide_palette(ctx);
                        let _ = win32::shell_execute_target(&target);
                    }
                    LauncherItem::BuiltinSettings => {
                        self.open_settings_tab(ctx, SettingsTab::General);
                    }
                    LauncherItem::App(app_idx) => {
                        if let Some(entry) = self.apps.get(*app_idx) {
                            self.frecency.record(FrecencyStore::app_id(&entry.path));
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
                "file_search" => {
                    crate::modules::file_search::configure_host(
                        self.config.file_search.clone(),
                        ctx.clone(),
                    );
                    self.settings_state.file_search_dir_error = None;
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

        if actions.file_search_config_changed {
            crate::modules::file_search::configure_host(
                self.config.file_search.clone(),
                ctx.clone(),
            );
            self.modules.notify_reload_module("file_search");
            should_save = true;
        } else if actions.file_search_reindex_requested {
            crate::modules::file_search::configure_host(
                self.config.file_search.clone(),
                ctx.clone(),
            );
            self.modules.notify_reload_module("file_search");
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

        if actions.preview_startup_animation {
            self.startup_anim.trigger(ctx);
        }

        if actions.replay_welcome_tour {
            let prev_fg = self.prev_foreground_hwnd;
            self.hide_palette(ctx);
            self.pending_first_run_onboarding = false;
            let layout = win32::active_cursor_monitor_layout();
            self.startup_anim
                .trigger_with_welcome_morph(ctx, layout, prev_fg);
            return;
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
                            && self.active_command.as_deref() == Some("cb");
                        if already_cb {
                            self.hide_palette(ctx);
                        } else {
                            self.show_palette(ctx, Some("cb".to_string()), false);
                        }
                    }
                }
                AppEvent::OpenEmoji => {
                    if self.modules.is_enabled("emoji") {
                        let already_emoji = self.visible
                            && self.pending_hide_frames == 0
                            && self.active_command.as_deref() == Some("emoji");
                        if already_emoji {
                            self.hide_palette(ctx);
                        } else {
                            self.show_palette(ctx, Some("emoji".to_string()), false);
                        }
                    }
                }
                AppEvent::ReindexApps => {
                    self.trigger_reindex(ctx);
                    self.modules.notify_reload();
                }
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

    fn selected_file_search_path(&self) -> Option<String> {
        if let ActiveView::ModuleResults { results, .. } = &self.active_view
            && let Some(res) = results.get(self.selected_index)
            && res.module_id == "file_search"
            && !res.action_id.is_empty()
        {
            return Some(res.action_id.clone());
        }
        None
    }

    fn handle_keyboard(&mut self, ctx: &egui::Context) -> bool {
        if (self.settings_open && self.settings_state.recording.is_some())
            || egui::Popup::is_any_open(ctx)
        {
            return false;
        }

        let mut open_settings_shortcut = false;
        let mut escape_pressed = false;
        let mut pop_active_command = false;
        let mut move_delta: isize = 0;
        let mut tab_autocomplete = false;
        let mut activate = false;
        let mut file_reveal = false;
        let mut file_copy_path = false;

        let navigable = !self.settings_open && self.is_expanded();
        let in_command_picker = matches!(self.active_view, ActiveView::CommandPicker(_));
        let has_file_selection = navigable && self.selected_file_search_path().is_some();
        let can_backspace_pop = !self.settings_open
            && should_pop_active_command_on_backspace(&self.active_command, &self.query);

        ctx.input_mut(|i| {
            if i.consume_key(egui::Modifiers::CTRL, egui::Key::Comma) {
                open_settings_shortcut = true;
                return;
            }
            // When Settings is open, delegate Esc (two-stage Edit -> Nav -> Close) and all
            // navigation keys to `SettingsState::render`.
            if !self.settings_open && i.consume_key(egui::Modifiers::NONE, egui::Key::Escape) {
                escape_pressed = true;
                return;
            }
            // Safe Backspace: only pop `active_command` when `query` is already empty before
            // `TextEdit` processes this frame, so deleting text inside a command never exits it.
            if can_backspace_pop && i.consume_key(egui::Modifiers::NONE, egui::Key::Backspace) {
                pop_active_command = true;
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
                if has_file_selection && i.consume_key(egui::Modifiers::CTRL, egui::Key::Enter) {
                    file_reveal = true;
                } else if has_file_selection && i.consume_key(egui::Modifiers::CTRL, egui::Key::C) {
                    i.events.retain(|e| !matches!(e, egui::Event::Copy));
                    file_copy_path = true;
                } else if i.consume_key(egui::Modifiers::NONE, egui::Key::Enter) {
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
            if handle_escape_command_state(&mut self.active_command, &mut self.query) {
                self.selected_index = 0;
                self.scroll_to_selection = true;
                self.request_search_focus = true;
                self.refresh_results();
                self.last_anim_tick = Some(Instant::now());
                ctx.request_repaint();
                return false;
            }
            self.hide_palette(ctx);
            return true;
        }

        if pop_active_command {
            self.active_command = None;
            self.selected_index = 0;
            self.scroll_to_selection = true;
            self.request_search_focus = true;
            self.refresh_results();
            self.last_anim_tick = Some(Instant::now());
            ctx.request_repaint();
            return false;
        }

        if tab_autocomplete
            && let ActiveView::CommandPicker(items) = &self.active_view
            && let Some(cmd) = items.get(self.selected_index).cloned()
        {
            if let ModuleAction::ActivateCommand(active_cmd) = cmd.action {
                self.activate_command_pill(ctx, active_cmd, String::new());
            } else {
                self.query = cmd.autocomplete_text();
                self.selected_index = 0;
                self.scroll_to_selection = true;
                self.request_search_focus = true;
                self.move_search_cursor_end = true;
                self.refresh_results();
                self.last_anim_tick = Some(Instant::now());
                ctx.request_repaint();
            }
            return false;
        }

        let count = self.total_result_count();
        if move_delta != 0 && count > 0 {
            let next = (self.selected_index as isize + move_delta).rem_euclid(count as isize);
            self.selected_index = next as usize;
            self.scroll_to_selection = true;
        }

        if file_reveal && let Some(path) = self.selected_file_search_path() {
            let action = self
                .modules
                .execute("file_search", &format!("{ACTION_REVEAL_PREFIX}{path}"));
            self.perform_module_action(ctx, action);
            return self.pending_hide_frames > 0 || !self.visible;
        }

        if file_copy_path && let Some(path) = self.selected_file_search_path() {
            let action = self
                .modules
                .execute("file_search", &format!("{ACTION_COPY_PREFIX}{path}"));
            self.perform_module_action(ctx, action);
            return self.pending_hide_frames > 0 || !self.visible;
        }

        if activate {
            self.activate_selected(ctx);
            return self.pending_hide_frames > 0 || !self.visible;
        }

        false
    }

    fn footer_hints(&self) -> Vec<(&'static str, &'static str)> {
        let mut hints = Vec::with_capacity(4);
        match &self.active_view {
            ActiveView::Compact | ActiveView::Settings => {}
            ActiveView::CommandPicker(items) => {
                if !items.is_empty() {
                    hints.push(("Autocomplete", "Tab"));
                    hints.push(("Run", "Enter"));
                }
                hints.push(("Hide", "Esc"));
            }
            ActiveView::ModuleResults { results, .. } => {
                let cmd = self.active_command.as_deref().unwrap_or("");
                let selected = results.get(self.selected_index);
                if cmd.eq_ignore_ascii_case("f") {
                    if selected.is_some_and(|r| !r.action_id.is_empty()) {
                        hints.push(("Open", "Enter"));
                        hints.push(("Reveal", "Ctrl+Enter"));
                        hints.push(("Copy Path", "Ctrl+C"));
                    }
                } else if cmd.eq_ignore_ascii_case("calc") {
                    if selected.is_some() {
                        hints.push(("Copy Result", "Enter"));
                    }
                } else if cmd.eq_ignore_ascii_case("cb") || cmd.eq_ignore_ascii_case("snip") {
                    if selected.is_some() {
                        hints.push(("Copy", "Enter"));
                    }
                } else if cmd.eq_ignore_ascii_case("kill") {
                    if selected.is_some() {
                        hints.push(("Terminate", "Enter"));
                    }
                } else if cmd.eq_ignore_ascii_case("audio") {
                    if selected.is_some() {
                        hints.push(("Set Default", "Enter"));
                    }
                } else if cmd.eq_ignore_ascii_case("emoji") {
                    if selected.is_some() {
                        hints.push((
                            if self.config.emoji.auto_paste {
                                "Paste"
                            } else {
                                "Copy"
                            },
                            "Enter",
                        ));
                    }
                } else if selected.is_some() {
                    hints.push(("Run", "Enter"));
                }

                hints.push((
                    if self.active_command.is_some() {
                        "Back"
                    } else {
                        "Hide"
                    },
                    "Esc",
                ));
            }
            ActiveView::Launcher(items) => {
                match items.get(self.selected_index) {
                    Some(LauncherItem::Module(r))
                        if matches!(r.kind, ModuleResultKind::Calculator { .. }) =>
                    {
                        hints.push(("Copy Result", "Enter"));
                    }
                    Some(LauncherItem::Module(r)) if r.module_id == "bangs" => {
                        hints.push(("Search", "Enter"));
                    }
                    Some(LauncherItem::BuiltinSettings) => {
                        hints.push(("Open Settings", "Enter"));
                    }
                    Some(_) => {
                        hints.push(("Launch", "Enter"));
                    }
                    None => {}
                }
                hints.push(("Settings", "Ctrl+,"));
                hints.push(("Hide", "Esc"));
            }
        }
        hints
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
            if !self.visible {
                win32::park_window_offscreen(hwnd);
                // Request 1 follow-up tick so frame 2 confirms off-screen parking after
                // `eframe`'s first-frame `post_rendering` calls `set_visible(true)`.
                ctx.request_repaint();
            }
            self.hwnd = Some(hwnd);
        } else if !self.visible
            && !self.initial_park_confirmed
            && let Some(hwnd) = self.hwnd
        {
            win32::configure_palette_window(hwnd);
            win32::park_window_offscreen(hwnd);
            self.initial_park_confirmed = true;
        }

        if ctx.input(|i| i.viewport().close_requested()) && !self.should_exit {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.hide_palette(ctx);
        }

        self.poll_background_channels(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        // Drive the single-viewport startup animation overlay (which seamlessly transitions into
        // the interactive centered `720x460` Welcome Tour at `elapsed >= 3.15s` with zero second
        // window creation), and persist `onboarding_completed = true` when the user finishes.
        let anim_tick = self.startup_anim.tick(&ctx);
        if anim_tick.tour_completed {
            self.pending_first_run_onboarding = false;
            if !self.config.general.onboarding_completed {
                self.config.general.onboarding_completed = true;
                let _ = self.config.save();
            }
        } else if self.pending_first_run_onboarding
            && !self.startup_anim.is_active()
            && !self.welcome_tour.is_active()
        {
            // Startup animation disabled on first run: open standalone Welcome Tour directly.
            self.pending_first_run_onboarding = false;
            self.welcome_tour.open(&ctx);
        }

        // Drive standalone fallback Welcome Tour (only active when startup animation is disabled).
        let tour_tick = self.welcome_tour.tick(&ctx);
        if tour_tick.completed && !self.config.general.onboarding_completed {
            self.config.general.onboarding_completed = true;
            let _ = self.config.save();
        }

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

        // Off-screen 1-frame transparent warmup before snapping onto the active monitor so DWM
        // never composites an uninitialized OpenGL frame when pulling a game out of MPO.
        if self.pending_onscreen_snap {
            if self.warmup_frames < 1 {
                self.warmup_frames += 1;
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |_ui| {});
                ctx.request_repaint();
                return;
            }
            if let Some(hwnd) = self.hwnd {
                let (canvas_w, canvas_h) = self.canvas_logical_size();
                let bar_center_offset = DROP_REST_Y + SEARCH_BAR_HEIGHT * 0.5;
                win32::snap_and_focus_palette_on_cursor_monitor(
                    hwnd,
                    canvas_w,
                    canvas_h,
                    bar_center_offset,
                );
            }
            self.pending_onscreen_snap = false;
            self.shown_at = Some(Instant::now());
            self.anim_started_at = Some(Instant::now());
        }

        // Complete any active 120ms "Copied!" micro-feedback flash before hiding the palette.
        if let Some(flash) = self.copy_flash {
            if flash.started_at.elapsed() >= COPY_FLASH_DURATION {
                self.copy_flash = None;
                if flash.auto_paste {
                    self.pending_auto_paste = true;
                }
                self.hide_palette(&ctx);
                return;
            }
            ctx.request_repaint();
        }

        self.icon_cache.poll(&ctx);

        // Keep active module view live-synced (e.g. if a new clipboard entry arrives while CB is open).
        // Pause live refreshes during the 120ms "Copied!" flash so the flashed row stays pinned.
        // For File Search (`/f`), only refresh while a lazy background scan is in flight or when
        // the index generation advances, avoiding redundant fuzzy matching every animation frame.
        if self.copy_flash.is_none()
            && matches!(self.active_view, ActiveView::ModuleResults { .. })
        {
            let is_file_search = self.active_command.as_deref() == Some("f");
            if is_file_search {
                if crate::modules::file_search::is_indexing() {
                    ctx.request_repaint_after(Duration::from_millis(120));
                    self.refresh_results();
                } else {
                    let current_gen = crate::modules::file_search::index_generation();
                    if current_gen != self.last_file_search_gen {
                        self.last_file_search_gen = current_gen;
                        self.refresh_results();
                    }
                }
            } else {
                self.refresh_results();
            }
        }

        let focused = ctx.input(|i| i.viewport().focused);
        if focused == Some(true) {
            self.seen_focus_since_show = true;
        } else if focused == Some(false)
            && !self.startup_anim.is_active()
            && !self.welcome_tour.is_active()
        {
            let grace_elapsed = self
                .shown_at
                .is_some_and(|t| t.elapsed() >= FOCUS_LOSS_GRACE);
            if self.seen_focus_since_show || grace_elapsed {
                self.hide_palette(&ctx);
                return;
            }
        }

        if self.copy_flash.is_none() && self.handle_keyboard(&ctx) {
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

                let target_drawer_h = if pose.animating && pose.progress < 0.78 {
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

                // Paint 3-stage organic fluid morph:
                // droplet -> rippled liquid ribbon + detached micro-droplets -> Neo-Glass pill
                let pill_radius = if pose.animating {
                    pose.corner_radius
                } else {
                    PILL_CORNER_RADIUS
                };
                if pose.glass_alpha > 0.01 {
                    self.surfaces.paint_neo_glass_rect(
                        ui.painter(),
                        pose.rect,
                        pill_radius,
                        pose.glass_alpha,
                    );
                }
                if pose.liquid_alpha > 0.01 {
                    paint_organic_liquid_ribbon(ui.painter(), &pose);
                }
                if pose.micro_detach > 0.01 {
                    paint_detached_micro_droplets(
                        ui.painter(),
                        pose.rect,
                        target_bar_width,
                        pose.micro_detach,
                    );
                }
                if pose.drop_alpha > 0.01 {
                    let drop_rect = if pose.progress <= STAGE1_DROP_END {
                        pose.rect
                    } else {
                        egui::Rect::from_center_size(
                            pose.rect.center(),
                            egui::vec2(
                                pose.rect.width().min(DROPLET_IMPACT_WIDTH * 2.2),
                                pose.rect.height().max(12.0),
                            ),
                        )
                    };
                    paint_blood_drop(ui.painter(), drop_rect, pose.drop_alpha);
                }

                // Vertically centered search bar contents (+ integrated flush left-cap when active)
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

                let active_cap_label = if self.settings_open {
                    None
                } else if let Some(cmd) = self.active_command.as_deref() {
                    Some(command_pill_label(cmd).to_string())
                } else if let ActiveView::ModuleResults { badge_pill, .. } = &self.active_view {
                    Some(badge_pill.clone())
                } else {
                    None
                };

                let cap_rect = if let Some(label) = active_cap_label.as_deref() {
                    if pose.content_alpha > 0.01 && active_bar_rect.width() > 80.0 {
                        Some(paint_integrated_command_cap(
                            ui.painter(),
                            active_bar_rect,
                            pill_radius,
                            label,
                            pose.content_alpha,
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                };

                let search_inner_rect = if let Some(cap) = cap_rect {
                    let text_left = cap.right() + CAP_TEXT_GAP;
                    let text_right =
                        (active_bar_rect.right() - SEARCH_H_PADDING).max(text_left + 20.0);
                    egui::Rect::from_min_max(
                        egui::pos2(text_left, active_bar_rect.center().y - 13.0),
                        egui::pos2(text_right, active_bar_rect.center().y + 13.0),
                    )
                } else {
                    egui::Rect::from_center_size(
                        active_bar_rect.center(),
                        egui::vec2(
                            (active_bar_rect.width() - SEARCH_H_PADDING * 2.0).max(20.0),
                            26.0,
                        ),
                    )
                };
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
                        search_ui.set_clip_rect(pose.rect.shrink(2.0));
                        if pose.content_alpha < 1.0 {
                            search_ui.set_opacity(pose.content_alpha);
                        }
                    }

                    if active_cap_label.is_none() {
                        if self.settings_open {
                            render_header_badge(&mut search_ui, "CFG", PaletteTheme::ACCENT);
                        } else {
                            match &self.active_view {
                                ActiveView::Settings => {
                                    render_header_badge(&mut search_ui, "CFG", PaletteTheme::ACCENT);
                                }
                                ActiveView::CommandPicker(_) => {
                                    render_header_badge(&mut search_ui, "CMD", PaletteTheme::ACCENT);
                                }
                                ActiveView::Compact
                                | ActiveView::Launcher(_)
                                | ActiveView::ModuleResults { .. } => {
                                    search_ui.label(
                                        egui::RichText::new(">")
                                            .size(SEARCH_FONT_SIZE)
                                            .strong()
                                            .color(PaletteTheme::ACCENT),
                                    );
                                }
                            }
                        }
                        search_ui.add_space(10.0);
                    }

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
                        let placeholder = match self.active_command.as_deref() {
                            Some(cmd) => command_placeholder_hint(cmd),
                            None => "Search apps, math, or /commands...",
                        };
                        let avail_w = search_ui.available_width().max(20.0);
                        let resp = search_ui.add_sized(
                            [avail_w, 26.0],
                            egui::TextEdit::singleline(&mut self.query)
                                .id(self.search_id)
                                .frame(egui::Frame::NONE)
                                .margin(egui::vec2(0.0, 0.0))
                                .align(egui::Align2::LEFT_CENTER)
                                .desired_width(avail_w)
                                .font(egui::FontId::proportional(SEARCH_FONT_SIZE))
                                .text_color(PaletteTheme::TEXT_PRIMARY)
                                .hint_text(
                                    egui::RichText::new(placeholder)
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
                                                let flash_info = self.copy_flash.map(|f| {
                                                    let t = (1.0
                                                        - f.started_at.elapsed().as_secs_f32()
                                                            / COPY_FLASH_DURATION.as_secs_f32())
                                                    .clamp(0.0, 1.0);
                                                    (f.row_index, t)
                                                });
                                                for (idx, res) in results.iter().enumerate() {
                                                    let is_selected = idx == self.selected_index;
                                                    let copied_flash = flash_info
                                                        .and_then(|(ri, t)| (ri == idx).then_some(t));
                                                    let resp = render_module_result_row(
                                                        ui,
                                                        res,
                                                        is_selected,
                                                        copied_flash,
                                                    );
                                                    if is_selected && self.scroll_to_selection {
                                                        resp.scroll_to_me(Some(egui::Align::Center));
                                                        self.scroll_to_selection = false;
                                                    }
                                                    if resp.clicked() && self.copy_flash.is_none() {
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
                                                let flash_info = self.copy_flash.map(|f| {
                                                    let t = (1.0
                                                        - f.started_at.elapsed().as_secs_f32()
                                                            / COPY_FLASH_DURATION.as_secs_f32())
                                                    .clamp(0.0, 1.0);
                                                    (f.row_index, t)
                                                });
                                                for (row_idx, item) in items.iter().enumerate() {
                                                    let is_selected =
                                                        row_idx == self.selected_index;
                                                    let copied_flash = flash_info.and_then(|(ri, t)| {
                                                        (ri == row_idx).then_some(t)
                                                    });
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
                                                                    copied_flash,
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
                                                                    copied_flash,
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
                                            if self.active_command.as_deref() == Some("f") {
                                                format!("{count} items")
                                            } else {
                                                format!("{count} items · {header}")
                                            }
                                        }
                                        _ => format!("{count} matches"),
                                    };
                                    ui.label(
                                        egui::RichText::new(status_text)
                                            .size(11.5)
                                            .color(PaletteTheme::TEXT_TERTIARY),
                                    );

                                    let hints = self.footer_hints();
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.add_space(2.0);
                                            for (rev_idx, (label, key)) in
                                                hints.iter().rev().enumerate()
                                            {
                                                if rev_idx > 0 {
                                                    ui.add_space(4.0);
                                                    ui.label(
                                                        egui::RichText::new("·")
                                                            .size(11.5)
                                                            .color(PaletteTheme::TEXT_TERTIARY),
                                                    );
                                                    ui.add_space(4.0);
                                                }
                                                let is_primary = rev_idx + 1 == hints.len()
                                                    && *key == "Enter";
                                                render_keycap(ui, key);
                                                ui.label(
                                                    egui::RichText::new(*label)
                                                        .size(11.5)
                                                        .color(if is_primary {
                                                            PaletteTheme::TEXT_SECONDARY
                                                        } else {
                                                            PaletteTheme::TEXT_TERTIARY
                                                        }),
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

        if self.copy_flash.is_none()
            && let Some(row_idx) = clicked_row
        {
            self.selected_index = row_idx;
            self.activate_selected(&ctx);
        }
    }
}

/// Paints a multi-segment organic liquid ribbon with asymmetric top/bottom sine-wave surface
/// ripples, subtle tip bulbs, crimson ambient glow, obsidian core, and liquid specular highlight.
fn paint_organic_liquid_ribbon(painter: &egui::Painter, pose: &EntrancePose) {
    let rect = pose.rect;
    let a = pose.liquid_alpha.clamp(0.0, 1.0);
    if a <= 0.005 || rect.width() < 4.0 || rect.height() < 2.0 {
        return;
    }

    let half_w = rect.width() * 0.5;
    let base_half_h = rect.height() * 0.5;
    let cx = rect.center().x;
    let cy = rect.center().y;
    let phase = pose.elapsed_secs * 19.0;

    let count = LIQUID_RIBBON_COLS + 1;
    let mut top_pts = Vec::with_capacity(count);
    let mut bot_pts = Vec::with_capacity(count);

    // Fraction of half-width reserved for each rounded liquid end-cap.
    let cap_u = (base_half_h / half_w.max(1.0)).clamp(0.03, 0.5);

    for i in 0..count {
        let f = i as f32 / LIQUID_RIBBON_COLS as f32;
        let u = f * 2.0 - 1.0; // -1.0 (left tip) .. +1.0 (right tip)
        let abs_u = u.abs();
        let x = cx + u * half_w;

        // Smooth rounded tip profile (semicircular capsule cap).
        let cap_scale = if abs_u > 1.0 - cap_u {
            let k = ((abs_u - (1.0 - cap_u)) / cap_u).clamp(0.0, 1.0);
            (1.0 - k * k).max(0.0).sqrt()
        } else {
            1.0
        };

        // Slight fluid mass pooling near the rushing left & right tips during Stage 2 splash.
        let tip_bulb = smoothstep(0.45, 0.88, abs_u)
            * (1.0 - smoothstep(0.88, 1.0, abs_u))
            * 3.4
            * pose.spread_energy;
        let center_pinch = (1.0 - abs_u * abs_u).max(0.0) * 1.8 * pose.spread_energy;

        // Asymmetric top & bottom surface ripples so the ribbon reads as live fluid, not a rigid pill.
        let ripple_env = (1.0 - abs_u.powi(4)).max(0.0) * cap_scale;
        let top_wave = ((u * 8.6 - phase * 1.15).sin() * 0.58
            + (u * 15.8 + phase * 0.82 + 0.85).sin() * 0.42)
            * pose.ripple_amp
            * ripple_env;
        let bot_wave = ((u * 7.4 + phase * 1.04 + 1.65).sin() * 0.56
            + (u * 14.3 - phase * 0.91 + 2.30).sin() * 0.44)
            * pose.ripple_amp
            * ripple_env;

        let local_top_h = ((base_half_h + tip_bulb - center_pinch) * cap_scale + top_wave).max(0.4);
        let local_bot_h = ((base_half_h + tip_bulb - center_pinch) * cap_scale + bot_wave).max(0.4);

        top_pts.push(egui::pos2(x, cy - local_top_h));
        bot_pts.push(egui::pos2(x, cy + local_bot_h));
    }

    // 1. Soft outer crimson ambient glow mesh wrapping top and bottom contours.
    let glow_pad = 9.5;
    let glow_inner_a = (108.0 * a).round().clamp(0.0, 255.0) as u8;
    let glow_inner = egui::Color32::from_rgba_unmultiplied(220, 20, 46, glow_inner_a);
    let glow_outer = egui::Color32::from_rgba_unmultiplied(200, 16, 46, 0);

    let mut glow_mesh = Mesh::default();
    glow_mesh.vertices.reserve(count * 4);
    glow_mesh.indices.reserve(LIQUID_RIBBON_COLS * 12);
    for i in 0..count {
        let u = (i as f32 / LIQUID_RIBBON_COLS as f32) * 2.0 - 1.0;
        let tip_x_pad = u * glow_pad * smoothstep(0.82, 1.0, u.abs());
        let tp = top_pts[i];
        let bp = bot_pts[i];
        glow_mesh.vertices.push(Vertex {
            pos: egui::pos2(tp.x + tip_x_pad, tp.y - glow_pad),
            uv: egui::Pos2::ZERO,
            color: glow_outer,
        });
        glow_mesh.vertices.push(Vertex {
            pos: tp,
            uv: egui::Pos2::ZERO,
            color: glow_inner,
        });
        glow_mesh.vertices.push(Vertex {
            pos: bp,
            uv: egui::Pos2::ZERO,
            color: glow_inner,
        });
        glow_mesh.vertices.push(Vertex {
            pos: egui::pos2(bp.x + tip_x_pad, bp.y + glow_pad),
            uv: egui::Pos2::ZERO,
            color: glow_outer,
        });
    }
    for i in 0..(LIQUID_RIBBON_COLS as u32) {
        let b0 = i * 4;
        let b1 = (i + 1) * 4;
        // Top glow band (0..1) and bottom glow band (2..3)
        glow_mesh
            .indices
            .extend_from_slice(&[b0, b0 + 1, b1 + 1, b0, b1 + 1, b1]);
        glow_mesh
            .indices
            .extend_from_slice(&[b0 + 2, b0 + 3, b1 + 3, b0 + 2, b1 + 3, b1 + 2]);
    }
    painter.add(egui::Shape::mesh(glow_mesh));

    // 2. Glossy dark obsidian core mesh (fades smoothly as Neo-Glass emerges in Stage 3).
    let body_weight = (a * (1.0 - pose.glass_alpha * 0.88)).clamp(0.0, 1.0);
    if body_weight > 0.01 {
        let mut core_mesh = Mesh::default();
        core_mesh.vertices.reserve(count * 3);
        core_mesh.indices.reserve(LIQUID_RIBBON_COLS * 12);
        let core_a = (244.0 * body_weight).round().clamp(0.0, 255.0) as u8;

        for i in 0..count {
            let u = (i as f32 / LIQUID_RIBBON_COLS as f32) * 2.0 - 1.0;
            let tip_warmth = smoothstep(0.60, 1.0, u.abs());
            let edge_r = lerp(18.0, 96.0, tip_warmth).round() as u8;
            let edge_g = lerp(10.0, 14.0, tip_warmth).round() as u8;
            let edge_b = lerp(16.0, 28.0, tip_warmth).round() as u8;

            let center_col = egui::Color32::from_rgba_unmultiplied(10, 10, 13, core_a);
            let edge_col = egui::Color32::from_rgba_unmultiplied(edge_r, edge_g, edge_b, core_a);
            let mid_y = (top_pts[i].y + bot_pts[i].y) * 0.5;

            core_mesh.vertices.push(Vertex {
                pos: top_pts[i],
                uv: egui::Pos2::ZERO,
                color: edge_col,
            });
            core_mesh.vertices.push(Vertex {
                pos: egui::pos2(top_pts[i].x, mid_y),
                uv: egui::Pos2::ZERO,
                color: center_col,
            });
            core_mesh.vertices.push(Vertex {
                pos: bot_pts[i],
                uv: egui::Pos2::ZERO,
                color: edge_col,
            });
        }
        for i in 0..(LIQUID_RIBBON_COLS as u32) {
            let b0 = i * 3;
            let b1 = (i + 1) * 3;
            core_mesh
                .indices
                .extend_from_slice(&[b0, b0 + 1, b1 + 1, b0, b1 + 1, b1]);
            core_mesh
                .indices
                .extend_from_slice(&[b0 + 1, b0 + 2, b1 + 2, b0 + 1, b1 + 2, b1 + 1]);
        }
        painter.add(egui::Shape::mesh(core_mesh));
    }

    // 3. Bright crimson surface-tension rim tracing both rippled edges cleanly.
    let rim_a = (232.0 * a).round().clamp(0.0, 255.0) as u8;
    let rim_stroke = egui::Stroke::new(
        1.6,
        egui::Color32::from_rgba_unmultiplied(238, 34, 58, rim_a),
    );
    let mut perimeter = Vec::with_capacity(count * 2);
    perimeter.extend_from_slice(&top_pts);
    perimeter.extend(bot_pts.iter().rev().copied());
    painter.add(egui::Shape::closed_line(perimeter, rim_stroke));

    // 4. Liquid top specular streak following the rippled upper contour.
    if body_weight > 0.05 {
        let spec_start = LIQUID_RIBBON_COLS / 7;
        let spec_end = LIQUID_RIBBON_COLS - spec_start;
        if spec_end > spec_start + 2 {
            let mut spec_pts = Vec::with_capacity(spec_end - spec_start + 1);
            for i in spec_start..=spec_end {
                let y = lerp(top_pts[i].y, bot_pts[i].y, 0.24);
                spec_pts.push(egui::pos2(top_pts[i].x, y));
            }
            let spec_a = (108.0 * body_weight).round().clamp(0.0, 255.0) as u8;
            painter.add(egui::Shape::line(
                spec_pts,
                egui::Stroke::new(
                    1.8,
                    egui::Color32::from_rgba_unmultiplied(255, 214, 222, spec_a),
                ),
            ));
        }
    }
}

/// Paints 3 tiny asymmetric crimson-obsidian micro-droplets on each side that briefly break off
/// past the left/right tips (~116% width) near peak overshoot (`0.50 – 0.72`) and snap back in.
fn paint_detached_micro_droplets(
    painter: &egui::Painter,
    ribbon_rect: egui::Rect,
    target_bar_width: f32,
    detach: f32,
) {
    let d = detach.clamp(0.0, 1.0);
    if d <= 0.01 {
        return;
    }

    let cx = ribbon_rect.center().x;
    let cy = ribbon_rect.center().y;
    let tip_left = ribbon_rect.left() + 3.0;
    let tip_right = ribbon_rect.right() - 3.0;
    let half_target = target_bar_width * 0.5;

    // (side_sign, peak_half_width_ratio, y_offset, rx, ry) — asymmetric for organic spray feel.
    let droplets: [(f32, f32, f32, f32, f32); 6] = [
        (-1.0, 1.168, -1.2, 5.2, 3.3),
        (-1.0, 1.150, -6.4, 2.9, 2.5),
        (-1.0, 1.158, 5.2, 2.3, 2.0),
        (1.0, 1.164, 1.0, 5.0, 3.2),
        (1.0, 1.154, -5.6, 2.6, 2.3),
        (1.0, 1.147, 6.0, 3.0, 2.5),
    ];

    for (side, peak_ratio, y_off, rx, ry) in droplets {
        let origin_x = if side < 0.0 { tip_left } else { tip_right };
        let peak_x = cx + side * (half_target * peak_ratio);
        let pos = egui::pos2(lerp(origin_x, peak_x, d), cy + y_off * d);

        let scale = (0.55 + 0.45 * d).clamp(0.0, 1.0);
        let alpha = smoothstep(0.0, 0.25, d);

        // Thin crimson surface-tension ligament while separating or snapping back into the tip.
        if d < 0.65 {
            let bridge_a = ((1.0 - d / 0.65) * 140.0 * alpha).round().clamp(0.0, 255.0) as u8;
            painter.line_segment(
                [egui::pos2(origin_x, cy + y_off * 0.25), pos],
                egui::Stroke::new(
                    1.2,
                    egui::Color32::from_rgba_unmultiplied(230, 25, 46, bridge_a),
                ),
            );
        }

        paint_micro_bead(painter, pos, rx * scale, ry * scale, alpha);
    }
}

fn paint_micro_bead(
    painter: &egui::Painter,
    center: egui::Pos2,
    rx: f32,
    ry: f32,
    alpha: f32,
) {
    const SEGS: usize = 16;
    if rx < 0.6 || ry < 0.6 || alpha <= 0.01 {
        return;
    }

    // Soft crimson glow halo
    let glow_a = (84.0 * alpha).round().clamp(0.0, 255.0) as u8;
    let mut glow = Mesh::default();
    glow.vertices.push(Vertex {
        pos: center,
        uv: egui::Pos2::ZERO,
        color: egui::Color32::from_rgba_unmultiplied(230, 25, 46, glow_a),
    });
    for i in 0..SEGS {
        let ang = TAU * (i as f32) / (SEGS as f32);
        glow.vertices.push(Vertex {
            pos: egui::pos2(
                center.x + ang.cos() * (rx + 4.5),
                center.y + ang.sin() * (ry + 4.5),
            ),
            uv: egui::Pos2::ZERO,
            color: egui::Color32::from_rgba_unmultiplied(200, 16, 46, 0),
        });
    }
    for i in 0..(SEGS as u32) {
        let next = (i + 1) % (SEGS as u32);
        glow.indices.extend_from_slice(&[0, 1 + i, 1 + next]);
    }
    painter.add(egui::Shape::mesh(glow));

    // Obsidian core -> glowing crimson rim elliptical bead
    let core_a = (242.0 * alpha).round().clamp(0.0, 255.0) as u8;
    let rim_a = (236.0 * alpha).round().clamp(0.0, 255.0) as u8;
    let mut bead = Mesh::default();
    bead.vertices.push(Vertex {
        pos: center,
        uv: egui::Pos2::ZERO,
        color: egui::Color32::from_rgba_unmultiplied(10, 10, 13, core_a),
    });
    for i in 0..SEGS {
        let ang = TAU * (i as f32) / (SEGS as f32);
        bead.vertices.push(Vertex {
            pos: egui::pos2(center.x + ang.cos() * rx, center.y + ang.sin() * ry),
            uv: egui::Pos2::ZERO,
            color: egui::Color32::from_rgba_unmultiplied(230, 25, 46, rim_a),
        });
    }
    for i in 0..(SEGS as u32) {
        let next = (i + 1) % (SEGS as u32);
        bead.indices.extend_from_slice(&[0, 1 + i, 1 + next]);
    }
    painter.add(egui::Shape::mesh(bead));

    // Tiny specular pinpoint
    let spec_a = (150.0 * alpha).round().clamp(0.0, 255.0) as u8;
    painter.circle_filled(
        egui::pos2(center.x - rx * 0.28, center.y - ry * 0.25),
        (ry * 0.26).clamp(0.6, 1.2),
        egui::Color32::from_rgba_unmultiplied(255, 224, 230, spec_a),
    );
}

fn command_pill_label(cmd: &str) -> &str {
    if cmd.eq_ignore_ascii_case("cb") {
        "Clipboard"
    } else if cmd.eq_ignore_ascii_case("kill") {
        "Kill App"
    } else if cmd.eq_ignore_ascii_case("f") {
        "File Search"
    } else if cmd.eq_ignore_ascii_case("calc") {
        "Converter"
    } else if cmd.eq_ignore_ascii_case("ocr") {
        "Text Grab"
    } else if cmd.eq_ignore_ascii_case("snip") {
        "Snippets"
    } else if cmd.eq_ignore_ascii_case("emoji") {
        "Emoji"
    } else if cmd.eq_ignore_ascii_case("audio") {
        "Audio"
    } else if cmd.eq_ignore_ascii_case("ss") {
        "Screenshot"
    } else if cmd.eq_ignore_ascii_case("color") {
        "Color Picker"
    } else {
        cmd
    }
}

fn command_placeholder_hint(cmd: &str) -> &'static str {
    if cmd.eq_ignore_ascii_case("calc") {
        "Type a math expression or conversion (e.g. 75f to c)"
    } else if cmd.eq_ignore_ascii_case("f") {
        "Search files and folders..."
    } else if cmd.eq_ignore_ascii_case("emoji") {
        "Search emojis..."
    } else if cmd.eq_ignore_ascii_case("snip") {
        "Search snippets..."
    } else if cmd.eq_ignore_ascii_case("cb") {
        "Search clipboard history..."
    } else if cmd.eq_ignore_ascii_case("kill") {
        "Filter processes by name or PID..."
    } else if cmd.eq_ignore_ascii_case("audio") {
        "Filter audio output devices..."
    } else if cmd.eq_ignore_ascii_case("ocr") {
        "Press Enter to extract screen text..."
    } else if cmd.eq_ignore_ascii_case("ss") {
        "Press Enter to capture a screen region..."
    } else if cmd.eq_ignore_ascii_case("color") {
        "Press Enter to pick a screen color..."
    } else {
        "Type to filter..."
    }
}

fn try_promote_command_query(
    query: &str,
    modules: &ModuleRegistry,
    clipboard_prefix: &str,
) -> Option<(String, String)> {
    if let Some(rest) = query.strip_prefix('/')
        && let Some((raw_cmd, args)) = rest.split_once(' ')
    {
        let cmd = raw_cmd.trim();
        if !cmd.is_empty()
            && let Some(canonical) = modules.resolve_active_slash_command(cmd)
        {
            return Some((canonical.to_string(), args.to_string()));
        }
    }

    if !clipboard_prefix.is_empty()
        && modules.is_enabled("clipboard")
        && let Some(rest) = query.strip_prefix(clipboard_prefix)
    {
        return Some(("cb".to_string(), rest.to_string()));
    }

    None
}

fn should_pop_active_command_on_backspace(active_command: &Option<String>, query: &str) -> bool {
    active_command.is_some() && query.is_empty()
}

fn handle_escape_command_state(active_command: &mut Option<String>, query: &mut String) -> bool {
    if active_command.is_some() {
        *active_command = None;
        query.clear();
        true
    } else {
        false
    }
}

/// Samples a clockwise convex full-pill perimeter (`NW = SW = NE = SE = radius`) along with each
/// vertex's exact analytical outward unit normal so both the horizontal crimson-glass gradient
/// fill and the 1px curved edge stroke stay pixel-exact with zero miter artifacts.
fn sample_pill_cap_perimeter(
    rect: egui::Rect,
    radius: f32,
    corner_segments: usize,
) -> Vec<(egui::Pos2, egui::Vec2)> {
    let r = radius
        .min(rect.height() * 0.5)
        .min(rect.width() * 0.5)
        .max(0.0);
    let segs = corner_segments.max(2);
    let mut pts = Vec::with_capacity(segs * 4 + 4);

    let push_unique = |pts: &mut Vec<(egui::Pos2, egui::Vec2)>, p: egui::Pos2, n: egui::Vec2| {
        if pts
            .last()
            .is_none_or(|(prev, _)| prev.distance_sq(p) > 1e-4)
        {
            pts.push((p, n));
        }
    };

    if r <= 0.1 {
        push_unique(&mut pts, egui::pos2(rect.right(), rect.top()), egui::vec2(0.0, -1.0));
        push_unique(&mut pts, egui::pos2(rect.right(), rect.bottom()), egui::vec2(1.0, 0.0));
        push_unique(&mut pts, egui::pos2(rect.left(), rect.bottom()), egui::vec2(0.0, 1.0));
        push_unique(&mut pts, egui::pos2(rect.left(), rect.top()), egui::vec2(-1.0, 0.0));
        return pts;
    }

    let corners = [
        // NE arc: top (-FRAC_PI_2) -> right (0.0)
        (egui::pos2(rect.right() - r, rect.top() + r), -FRAC_PI_2, 0.0),
        // SE arc: right (0.0) -> bottom (FRAC_PI_2)
        (egui::pos2(rect.right() - r, rect.bottom() - r), 0.0, FRAC_PI_2),
        // SW arc: bottom (FRAC_PI_2) -> left (PI)
        (egui::pos2(rect.left() + r, rect.bottom() - r), FRAC_PI_2, PI),
        // NW arc: left (PI) -> top (PI + FRAC_PI_2)
        (egui::pos2(rect.left() + r, rect.top() + r), PI, PI + FRAC_PI_2),
    ];

    for (center, start_ang, end_ang) in corners {
        for i in 0..=segs {
            let t = i as f32 / segs as f32;
            let ang = lerp(start_ang, end_ang, t);
            let normal = egui::vec2(ang.cos(), ang.sin());
            let pos = egui::pos2(center.x + normal.x * r, center.y + normal.y * r);
            push_unique(&mut pts, pos, normal);
        }
    }

    pts
}

/// Paints a full-height nested crimson-glass pill fused into the left end of the search bar
/// (`NW = SW = NE = SE = bar_radius - 1px`), with a smooth horizontal crimson-glass gradient,
/// a subtle 1.0px curved crimson stroke along its rounded right transition, and optically
/// centered `#F5E6E8` uppercase text.
fn paint_integrated_command_cap(
    painter: &egui::Painter,
    bar_rect: egui::Rect,
    bar_radius: f32,
    label: &str,
    opacity: f32,
) -> egui::Rect {
    let alpha = opacity.clamp(0.0, 1.0);
    let inner_left = bar_rect.left() + CAP_INSET;
    let inner_top = bar_rect.top() + CAP_INSET;
    let inner_bottom = bar_rect.bottom() - CAP_INSET;
    let cap_h = (inner_bottom - inner_top).max(2.0);
    let cap_radius = (bar_radius - CAP_INSET).clamp(0.0, cap_h * 0.5);

    let text_a = (255.0 * alpha).round().clamp(0.0, 255.0) as u8;
    let text_color = egui::Color32::from_rgba_unmultiplied(245, 230, 232, text_a);
    let galley = painter.layout_no_wrap(
        label.to_string(),
        egui::FontId::proportional(CAP_FONT_SIZE),
        text_color,
    );

    let min_w = (cap_radius * 2.0 + 4.0).max(48.0);
    let max_w = ((bar_rect.width() - CAP_INSET * 2.0) * 0.45).max(min_w);
    let cap_w = (CAP_LEFT_PADDING + galley.size().x + CAP_RIGHT_PADDING).clamp(min_w, max_w);
    let cap_rect = egui::Rect::from_min_max(
        egui::pos2(inner_left, inner_top),
        egui::pos2(inner_left + cap_w, inner_bottom),
    );

    if alpha <= 0.005 || cap_rect.width() < 2.0 || cap_rect.height() < 2.0 {
        return cap_rect;
    }

    // 1. Horizontal Neo-Glass crimson gradient mesh (`rgba(190,22,48,0.34)` -> `rgba(140,14,34,0.18)`).
    let perimeter = sample_pill_cap_perimeter(cap_rect, cap_radius, CAP_CORNER_SEGMENTS);
    let grad_color = |x: f32| -> egui::Color32 {
        let t = ((x - cap_rect.left()) / cap_rect.width().max(1.0)).clamp(0.0, 1.0);
        let r = lerp(190.0, 140.0, t).round() as u8;
        let g = lerp(22.0, 14.0, t).round() as u8;
        let b = lerp(48.0, 34.0, t).round() as u8;
        let a = (lerp(0.34, 0.18, t) * 255.0 * alpha)
            .round()
            .clamp(0.0, 255.0) as u8;
        egui::Color32::from_rgba_unmultiplied(r, g, b, a)
    };

    let center = cap_rect.center();
    let mut fill_mesh = Mesh::default();
    fill_mesh.vertices.reserve(perimeter.len() + 1);
    fill_mesh.indices.reserve(perimeter.len() * 3);
    fill_mesh.vertices.push(Vertex {
        pos: center,
        uv: egui::Pos2::ZERO,
        color: grad_color(center.x),
    });
    for &(p, _) in &perimeter {
        fill_mesh.vertices.push(Vertex {
            pos: p,
            uv: egui::Pos2::ZERO,
            color: grad_color(p.x),
        });
    }
    let n = perimeter.len() as u32;
    for i in 0..n {
        let next = (i + 1) % n;
        fill_mesh.indices.extend_from_slice(&[0, 1 + i, 1 + next]);
    }
    painter.add(egui::Shape::mesh(fill_mesh));

    // 2. Subtle 1.0px curved crimson edge stroke (`rgba(220, 45, 70, 0.35)` along the rounded
    //    right arc, tapering smoothly to zero along the left edge so it never doubles up on the
    //    outer search bar's border stroke).
    let mut rim_mesh = Mesh::default();
    rim_mesh.vertices.reserve(perimeter.len() * 2);
    rim_mesh.indices.reserve(perimeter.len() * 6);
    let fade_start_x = cap_rect.left() + cap_radius * 0.45;
    let fade_end_x = (cap_rect.right() - cap_radius * 0.65).max(fade_start_x + 1.0);
    for &(outer_p, normal) in &perimeter {
        let inner_p = outer_p - normal * 1.0;
        let right_weight = smoothstep(fade_start_x, fade_end_x, outer_p.x);
        let stroke_a = (0.35 * right_weight * 255.0 * alpha)
            .round()
            .clamp(0.0, 255.0) as u8;
        let col = egui::Color32::from_rgba_unmultiplied(220, 45, 70, stroke_a);
        rim_mesh.vertices.push(Vertex {
            pos: outer_p,
            uv: egui::Pos2::ZERO,
            color: col,
        });
        rim_mesh.vertices.push(Vertex {
            pos: inner_p,
            uv: egui::Pos2::ZERO,
            color: col,
        });
    }
    for i in 0..n {
        let next = (i + 1) % n;
        let a0 = i * 2;
        let a1 = i * 2 + 1;
        let b0 = next * 2;
        let b1 = next * 2 + 1;
        rim_mesh.indices.extend_from_slice(&[a0, b0, b1, a0, b1, a1]);
    }
    painter.add(egui::Shape::mesh(rim_mesh));

    // 3. Optically centered off-white (`#F5E6E8`) Title Case command label inside the full pill.
    let text_x = (cap_rect.center().x - galley.size().x * 0.5).round();
    let text_y = (cap_rect.center().y - galley.size().y * 0.5).round();
    painter.galley(egui::pos2(text_x, text_y), galley, text_color);

    cap_rect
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
    copied_flash: Option<f32>,
) -> egui::Response {
    if let ModuleResultKind::Calculator { expression } = &res.kind {
        return render_calc_card(ui, expression, &res.title, is_selected, copied_flash);
    }
    if res.module_id == "file_search" {
        return render_file_search_row(ui, res, is_selected, copied_flash);
    }

    let desired_size = egui::vec2(ui.available_width(), 38.0);
    let (rect, resp) = ui.allocate_exact_size(desired_size, egui::Sense::click());

    if let Some(intensity) = copied_flash {
        paint_copied_flash_row(ui.painter(), rect, intensity);
    } else {
        paint_row_background(ui.painter(), rect, is_selected, resp.hovered());
    }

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
        egui::FontId::monospace(11.0),
        PaletteTheme::CLIP_ACCENT,
    );

    let meta_color = if is_selected {
        PaletteTheme::TEXT_SUBTITLE_SELECTED
    } else {
        PaletteTheme::TEXT_TERTIARY
    };

    let right_margin = rect.right() - 12.0;
    let right_reserved_left = if copied_flash.is_some() {
        paint_copied_pill_badge(ui.painter(), rect).left()
    } else {
        let meta_galley = ui.painter().layout_no_wrap(
            res.subtitle.clone(),
            egui::FontId::proportional(11.5),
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
        right_margin - meta_w
    };

    let text_left = badge_rect.right() + 10.0;
    let max_text_width = (right_reserved_left - 14.0 - text_left).max(40.0);
    let preview_galley = ui.painter().layout(
        res.title.clone(),
        egui::FontId::proportional(14.0),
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

fn render_file_search_row(
    ui: &mut egui::Ui,
    res: &ModuleResult,
    is_selected: bool,
    copied_flash: Option<f32>,
) -> egui::Response {
    let desired_size = egui::vec2(ui.available_width(), 44.0);
    let is_status_row = res.action_id.is_empty();
    let sense = if is_status_row {
        egui::Sense::hover()
    } else {
        egui::Sense::click()
    };
    let (rect, resp) = ui.allocate_exact_size(desired_size, sense);

    if let Some(intensity) = copied_flash {
        paint_copied_flash_row(ui.painter(), rect, intensity);
    } else if !is_status_row {
        paint_row_background(ui.painter(), rect, is_selected, resp.hovered());
    }

    let is_folder = res.badge.eq_ignore_ascii_case("Folder");
    let icon_rect = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 10.0, rect.center().y - 12.0),
        egui::vec2(24.0, 24.0),
    );
    ui.painter().rect(
        icon_rect,
        egui::CornerRadius::same(6),
        if is_folder {
            egui::Color32::from_rgba_unmultiplied_const(200, 16, 46, 36)
        } else {
            PaletteTheme::FALLBACK_ICON_BG
        },
        egui::Stroke::new(
            1.0,
            if is_folder {
                egui::Color32::from_rgba_unmultiplied_const(230, 48, 72, 86)
            } else {
                PaletteTheme::FALLBACK_ICON_STROKE
            },
        ),
        egui::StrokeKind::Inside,
    );
    let icon_glyph = if is_status_row {
        "..."
    } else if is_folder {
        "DIR"
    } else {
        "DOC"
    };
    ui.painter().text(
        icon_rect.center(),
        egui::Align2::CENTER_CENTER,
        icon_glyph,
        egui::FontId::monospace(8.5),
        if is_folder {
            PaletteTheme::ACCENT
        } else {
            PaletteTheme::TEXT_SECONDARY
        },
    );

    let badge_rect = if copied_flash.is_some() {
        paint_copied_pill_badge(ui.painter(), rect)
    } else {
        paint_crimson_pill_badge(ui.painter(), rect, &res.badge)
    };

    let text_left = icon_rect.right() + 12.0;
    let max_text_width = (badge_rect.left() - 12.0 - text_left).max(40.0);

    let title_col = if is_status_row {
        PaletteTheme::TEXT_SECONDARY
    } else {
        PaletteTheme::TEXT_PRIMARY
    };
    let title_text = truncate_to_width(
        ui.painter(),
        &res.title,
        egui::FontId::proportional(13.5),
        max_text_width,
    );
    let title_galley = ui.painter().layout_no_wrap(
        title_text,
        egui::FontId::proportional(13.5),
        title_col,
    );
    ui.painter().galley(
        egui::pos2(text_left, rect.top() + 5.0),
        title_galley,
        title_col,
    );

    let sub_col = if is_selected && !is_status_row {
        PaletteTheme::TEXT_SUBTITLE_SELECTED
    } else {
        PaletteTheme::TEXT_TERTIARY
    };
    let sub_text = truncate_to_width(
        ui.painter(),
        &res.subtitle,
        egui::FontId::proportional(11.0),
        max_text_width,
    );
    let sub_galley = ui.painter().layout_no_wrap(
        sub_text,
        egui::FontId::proportional(11.0),
        sub_col,
    );
    ui.painter().galley(
        egui::pos2(text_left, rect.top() + 24.0),
        sub_galley,
        sub_col,
    );

    resp
}

fn truncate_to_width(
    painter: &egui::Painter,
    text: &str,
    font: egui::FontId,
    max_width: f32,
) -> String {
    let full = painter.layout_no_wrap(text.to_string(), font.clone(), PaletteTheme::TEXT_PRIMARY);
    if full.size().x <= max_width {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let mut candidate: String = chars[..mid].iter().collect();
        candidate.push('…');
        let g = painter.layout_no_wrap(candidate, font.clone(), PaletteTheme::TEXT_PRIMARY);
        if g.size().x <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = chars[..lo].iter().collect();
    out.push('…');
    out
}

fn render_calc_card(
    ui: &mut egui::Ui,
    expression: &str,
    display: &str,
    is_selected: bool,
    copied_flash: Option<f32>,
) -> egui::Response {
    let desired_size = egui::vec2(ui.available_width(), 64.0);
    let (rect, resp) = ui.allocate_exact_size(desired_size, egui::Sense::click());

    let fill = if let Some(intensity) = copied_flash {
        let a = (76.0 + 42.0 * intensity).round().clamp(0.0, 255.0) as u8;
        egui::Color32::from_rgba_unmultiplied(230, 25, 46, a)
    } else if is_selected {
        PaletteTheme::ROW_SELECTED
    } else if resp.hovered() {
        PaletteTheme::ROW_HOVER
    } else {
        PaletteTheme::CARD_FILL
    };

    let stroke = if copied_flash.is_some() {
        egui::Stroke::new(1.5, PaletteTheme::ACCENT)
    } else if is_selected {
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
        egui::FontId::monospace(14.5),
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
        egui::FontId::monospace(15.5),
        PaletteTheme::TEXT_TERTIARY,
    );

    let result_left = mid_x + 20.0;
    if copied_flash.is_some() {
        let badge_rect = paint_copied_pill_badge(ui.painter(), rect);
        let max_res_w = (badge_rect.left() - 10.0 - result_left).max(40.0);
        let result_galley = ui.painter().layout(
            display.to_string(),
            egui::FontId::monospace(20.0),
            PaletteTheme::TEXT_PRIMARY,
            max_res_w,
        );
        ui.painter().galley(
            egui::pos2(
                badge_rect.left() - 10.0 - result_galley.size().x,
                rect.center().y - result_galley.size().y / 2.0,
            ),
            result_galley,
            PaletteTheme::TEXT_PRIMARY,
        );
    } else {
        let max_res_w = (rect.right() - result_left - 16.0).max(60.0);
        let result_galley = ui.painter().layout(
            display.to_string(),
            egui::FontId::monospace(21.0),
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
    }

    resp
}

fn paint_copied_flash_row(painter: &egui::Painter, rect: egui::Rect, intensity: f32) {
    let fill_a = (72.0 + 44.0 * intensity).round().clamp(0.0, 255.0) as u8;
    let stroke_a = (160.0 + 80.0 * intensity).round().clamp(0.0, 255.0) as u8;
    painter.rect(
        rect,
        egui::CornerRadius::same(10),
        egui::Color32::from_rgba_unmultiplied(230, 25, 46, fill_a),
        egui::Stroke::new(
            1.2,
            egui::Color32::from_rgba_unmultiplied(255, 92, 112, stroke_a),
        ),
        egui::StrokeKind::Inside,
    );
}

fn paint_copied_pill_badge(painter: &egui::Painter, row_rect: egui::Rect) -> egui::Rect {
    let right_margin = row_rect.right() - 12.0;
    let badge_galley = painter.layout_no_wrap(
        "Copied!".to_string(),
        egui::FontId::monospace(10.5),
        egui::Color32::WHITE,
    );
    let badge_w = badge_galley.size().x + 14.0;
    let badge_rect = egui::Rect::from_min_size(
        egui::pos2(right_margin - badge_w, row_rect.center().y - 10.0),
        egui::vec2(badge_w, 20.0),
    );
    painter.rect(
        badge_rect,
        egui::CornerRadius::same(6),
        PaletteTheme::ACCENT,
        egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied_const(255, 160, 174, 150),
        ),
        egui::StrokeKind::Inside,
    );
    painter.galley(
        egui::pos2(
            badge_rect.center().x - badge_galley.size().x / 2.0,
            badge_rect.center().y - badge_galley.size().y / 2.0,
        ),
        badge_galley,
        egui::Color32::WHITE,
    );
    badge_rect
}

fn paint_crimson_pill_badge(painter: &egui::Painter, row_rect: egui::Rect, label: &str) -> egui::Rect {
    let right_margin = row_rect.right() - 12.0;
    let badge_galley = painter.layout_no_wrap(
        label.to_string(),
        egui::FontId::monospace(10.5),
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
                    .font(egui::FontId::monospace(10.5))
                    .color(PaletteTheme::TEXT_SECONDARY),
            );
        });
}

/// Loads native Windows typography directly from `%WINDIR%\Fonts` with zero bundled binary bloat:
/// - Proportional UI & Search: `SegUIVar.ttf` (fallback `segoeui.ttf`)
/// - Emoji preservation: `seguiemj.ttf` chained right after proportional UI font
/// - Monospace (keycaps, math, badges): `CascadiaMono.ttf` (fallback `consola.ttf`)
fn configure_native_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let windir = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"));
    let fonts_dir = windir.join("Fonts");

    let try_load = |candidates: &[&str]| -> Option<Vec<u8>> {
        for name in candidates {
            let path = fonts_dir.join(name);
            if let Ok(bytes) = std::fs::read(&path)
                && !bytes.is_empty()
            {
                return Some(bytes);
            }
        }
        None
    };

    let mut emoji_insert_idx = 0usize;
    if let Some(bytes) = try_load(&["SegUIVar.ttf", "segoeui.ttf"]) {
        fonts.font_data.insert(
            "win_segoe_ui".to_owned(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes)),
        );
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            family.insert(0, "win_segoe_ui".to_owned());
            emoji_insert_idx = 1;
        }
    }

    if let Some(bytes) = try_load(&["seguiemj.ttf"]) {
        fonts.font_data.insert(
            "win_segoe_emoji".to_owned(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes)),
        );
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            let idx = emoji_insert_idx.min(family.len());
            family.insert(idx, "win_segoe_emoji".to_owned());
        }
    }

    if let Some(bytes) = try_load(&["CascadiaMono.ttf", "consola.ttf"]) {
        fonts.font_data.insert(
            "win_cascadia_mono".to_owned(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes)),
        );
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
            family.insert(0, "win_cascadia_mono".to_owned());
        }
    }

    ctx.set_fonts(fonts);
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
        assert!((ENTRANCE_TOTAL_SECS - 0.420).abs() < 1e-4);

        let canvas_w = 780.0;
        let start = evaluate_entrance(0.0, canvas_w, SEARCH_BAR_WIDTH);
        assert!(start.animating);
        assert!((start.rect.width() - DROPLET_WIDTH).abs() < 0.01);
        assert!(start.rect.top() < 10.0);
        assert_eq!(start.drop_alpha, 1.0);
        assert_eq!(start.content_alpha, 0.0);
        assert_eq!(start.micro_detach, 0.0);

        // End of Stage 1 (0.28): droplet reaches vertical center, elongated into teardrop.
        let impact = evaluate_entrance(
            ENTRANCE_TOTAL_SECS * STAGE1_DROP_END,
            canvas_w,
            SEARCH_BAR_WIDTH,
        );
        assert!(impact.animating);
        assert!((impact.rect.center().y - (DROP_REST_Y + SEARCH_BAR_HEIGHT * 0.5)).abs() < 0.5);
        assert!(impact.rect.height() > DROPLET_HEIGHT);
        assert_eq!(impact.content_alpha, 0.0);

        // Peak micro-droplet detachment (~0.61) inside Stage 2 liquid spread.
        let splash = evaluate_entrance(ENTRANCE_TOTAL_SECS * 0.61, canvas_w, SEARCH_BAR_WIDTH);
        assert!(splash.animating);
        assert!(splash.micro_detach > 0.9);
        assert!(splash.ripple_amp > 3.0);
        assert_eq!(splash.content_alpha, 0.0);

        // End of Stage 2 (0.68): thin rippled liquid ribbon overshooting to ~112% width.
        let spread = evaluate_entrance(
            ENTRANCE_TOTAL_SECS * STAGE2_SPREAD_END,
            canvas_w,
            SEARCH_BAR_WIDTH,
        );
        assert!(spread.animating);
        assert!((spread.rect.width() - SEARCH_BAR_WIDTH * LIQUID_OVERSHOOT_FACTOR).abs() < 1.0);
        assert!((spread.rect.height() - LIQUID_SPREAD_HEIGHT).abs() < 0.5);
        assert!(spread.liquid_alpha > 0.9);
        assert_eq!(spread.content_alpha, 0.0);

        // Mid Stage 3 (0.86): ripples damping, width condensing back to 100%, text fading in.
        let condense = evaluate_entrance(ENTRANCE_TOTAL_SECS * 0.86, canvas_w, SEARCH_BAR_WIDTH);
        assert!(condense.animating);
        assert!(condense.rect.width() < spread.rect.width());
        assert!(condense.rect.height() > LIQUID_SPREAD_HEIGHT);
        assert!(condense.ripple_amp < spread.ripple_amp);
        assert!(condense.content_alpha > 0.0 && condense.content_alpha < 1.0);
        assert_eq!(condense.micro_detach, 0.0);

        // Settled (1.00): exact final bar size, full content visibility, zero ripple/micro-droplets.
        let settled = evaluate_entrance(ENTRANCE_TOTAL_SECS + 0.01, canvas_w, SEARCH_BAR_WIDTH);
        assert!(!settled.animating);
        assert!((settled.rect.width() - SEARCH_BAR_WIDTH).abs() < 0.01);
        assert!((settled.rect.height() - SEARCH_BAR_HEIGHT).abs() < 0.01);
        assert!((settled.rect.top() - DROP_REST_Y).abs() < 0.01);
        assert_eq!(settled.content_alpha, 1.0);
        assert_eq!(settled.liquid_alpha, 0.0);
        assert_eq!(settled.drop_alpha, 0.0);
        assert_eq!(settled.ripple_amp, 0.0);
        assert_eq!(settled.micro_detach, 0.0);
    }

    #[test]
    fn active_command_pill_labels_and_clean_hints() {
        assert_eq!(command_pill_label("cb"), "Clipboard");
        assert_eq!(command_pill_label("kill"), "Kill App");
        assert_eq!(command_pill_label("f"), "File Search");
        assert_eq!(command_pill_label("F"), "File Search");
        assert_eq!(command_pill_label("calc"), "Converter");
        assert_eq!(command_pill_label("ocr"), "Text Grab");
        assert_eq!(command_pill_label("snip"), "Snippets");
        assert_eq!(command_pill_label("emoji"), "Emoji");
        assert_eq!(command_pill_label("audio"), "Audio");
        assert_eq!(command_pill_label("ss"), "Screenshot");
        assert_eq!(command_pill_label("color"), "Color Picker");

        // Placeholders should never contain redundant `/cmd` prefixes.
        for cmd in [
            "calc", "f", "emoji", "kill", "audio", "snip", "cb", "ocr", "ss", "color",
        ] {
            let hint = command_placeholder_hint(cmd);
            assert!(
                !hint.contains(&format!("/{cmd}")),
                "placeholder for {cmd} should not include slash prefix: {hint}"
            );
        }
        assert!(command_placeholder_hint("calc").contains("75f to c"));
    }

    #[test]
    fn command_query_promotion_and_paste_preservation() {
        let mut cfg = Config::default();
        cfg.modules.set_enabled("calculator", true);
        cfg.modules.set_enabled("file_search", true);
        cfg.modules.set_enabled("process_killer", true);
        cfg.modules.set_enabled("audio_switcher", true);
        cfg.modules.set_enabled("snippets", true);

        let mut reg = ModuleRegistry::new();
        reg.register(CalculatorModule::DESCRIPTOR, &cfg);
        reg.register(FileSearchModule::DESCRIPTOR, &cfg);
        reg.register(ProcessKillerModule::DESCRIPTOR, &cfg);
        reg.register(AudioSwitcherModule::DESCRIPTOR, &cfg);
        reg.register(SnippetsModule::DESCRIPTOR, &cfg);
        reg.register(ScreenshotModule::DESCRIPTOR, &cfg);

        // Typing `/<cmd> ` locks the pill with an empty query.
        assert_eq!(
            try_promote_command_query("/calc ", &reg, "cb "),
            Some(("calc".to_string(), String::new()))
        );
        assert_eq!(
            try_promote_command_query("/f ", &reg, "cb "),
            Some(("f".to_string(), String::new()))
        );
        assert_eq!(
            try_promote_command_query("/kill ", &reg, "cb "),
            Some(("kill".to_string(), String::new()))
        );
        assert_eq!(
            try_promote_command_query("/audio ", &reg, "cb "),
            Some(("audio".to_string(), String::new()))
        );
        assert_eq!(
            try_promote_command_query("/snip ", &reg, "cb "),
            Some(("snip".to_string(), String::new()))
        );

        // Pasting `/calc 75f to c` locks the pill AND preserves trailing arguments.
        assert_eq!(
            try_promote_command_query("/calc 75f to c", &reg, "cb "),
            Some(("calc".to_string(), "75f to c".to_string()))
        );
        assert_eq!(
            try_promote_command_query("/F report.pdf", &reg, "cb "),
            Some(("f".to_string(), "report.pdf".to_string()))
        );

        // Incomplete slash command (no trailing space) stays in Command Mode picker.
        assert_eq!(try_promote_command_query("/calc", &reg, "cb "), None);

        // Disabled modules (e.g. screenshot/clipboard) are never promoted.
        assert_eq!(try_promote_command_query("/ss ", &reg, "cb "), None);
        assert_eq!(try_promote_command_query("/cb ", &reg, "cb "), None);
        assert_eq!(try_promote_command_query("cb hello", &reg, "cb "), None);
    }

    #[test]
    fn safe_backspace_and_two_stage_escape_behavior() {
        let mut active = Some("calc".to_string());
        let mut query = "75f to c".to_string();

        // Non-empty query: Backspace edits text and must NOT pop the active command.
        assert!(!should_pop_active_command_on_backspace(&active, &query));

        // Empty query: Backspace pops the active command cleanly.
        query.clear();
        assert!(should_pop_active_command_on_backspace(&active, &query));

        // Two-stage Esc: first Esc clears query and exits command (returns true = keep palette open).
        query = "50 times 4".to_string();
        assert!(handle_escape_command_state(&mut active, &mut query));
        assert_eq!(active, None);
        assert!(query.is_empty());

        // Second Esc with no active command returns false (= hide palette).
        assert!(!handle_escape_command_state(&mut active, &mut query));
    }

    #[test]
    fn pill_cap_perimeter_is_full_nested_capsule_with_rounded_left_and_right_ends() {
        let bar_rect = egui::Rect::from_min_size(
            egui::pos2(70.0, DROP_REST_Y),
            egui::vec2(SEARCH_BAR_WIDTH, SEARCH_BAR_HEIGHT),
        );
        let cap_rect = egui::Rect::from_min_max(
            egui::pos2(bar_rect.left() + CAP_INSET, bar_rect.top() + CAP_INSET),
            egui::pos2(bar_rect.left() + CAP_INSET + 72.0, bar_rect.bottom() - CAP_INSET),
        );
        let cap_r = PILL_CORNER_RADIUS - CAP_INSET;
        let pts = sample_pill_cap_perimeter(cap_rect, cap_r, CAP_CORNER_SEGMENTS);

        // No square right-edge corners — NE/SE are fully rounded to match the outer pill radius.
        assert!(!pts
            .iter()
            .any(|(p, _)| p.distance(egui::pos2(cap_rect.right(), cap_rect.top())) < 1.0));
        assert!(!pts
            .iter()
            .any(|(p, _)| p.distance(egui::pos2(cap_rect.right(), cap_rect.bottom())) < 1.0));

        // Every vertex stays strictly inside the 1px inset cap bounds and has a unit outward normal.
        for &(p, n) in &pts {
            assert!(p.x >= cap_rect.left() - 1e-3 && p.x <= cap_rect.right() + 1e-3);
            assert!(p.y >= cap_rect.top() - 1e-3 && p.y <= cap_rect.bottom() + 1e-3);
            assert!((n.length() - 1.0).abs() < 1e-3);
        }

        // Both left and right semicircular apices touch the cap edges at vertical center.
        let leftmost = pts.iter().map(|(p, _)| *p).min_by(|a, b| a.x.total_cmp(&b.x)).unwrap();
        let rightmost = pts.iter().map(|(p, _)| *p).max_by(|a, b| a.x.total_cmp(&b.x)).unwrap();
        assert!((leftmost.x - cap_rect.left()).abs() < 1e-3);
        assert!((leftmost.y - cap_rect.center().y).abs() < 1e-3);
        assert!((rightmost.x - cap_rect.right()).abs() < 1e-3);
        assert!((rightmost.y - cap_rect.center().y).abs() < 1e-3);
    }
}
