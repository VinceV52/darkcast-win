use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use eframe::egui;
use eframe::egui::epaint::{Mesh, Vertex};

use crate::app::PaletteTheme;
use crate::surface::paint_blood_drop;
use crate::win32;

const TOUR_WINDOW_TITLE: &str = "Darkcast Welcome";
pub const TOUR_WIDTH: f32 = 720.0;
pub const TOUR_HEIGHT: f32 = 460.0;
pub const TOUR_CORNER_RADIUS: f32 = 18.0;
const SLIDE_TRANSITION_SECS: f32 = 0.18;

pub const SLIDE_COUNT: usize = 4;

struct SlideSpec {
    step_label: &'static str,
    title: &'static str,
    subtitle: &'static str,
}

const SLIDES: [SlideSpec; SLIDE_COUNT] = [
    SlideSpec {
        step_label: "01 / 04",
        title: "Meet Darkcast",
        subtitle: "Press Alt + Space anywhere to wake Darkcast. Search apps, games, and aliases instantly—built in native Rust, 100% local with zero tracking.",
    },
    SlideSpec {
        step_label: "02 / 04",
        title: "Modular Design",
        subtitle: "Every extra tool is off by default and uses 0 MB until you enable it. Turn on File Search, Clipboard History, Screenshots, OCR, Process Killer, and Audio Switcher in Ctrl + ,.",
    },
    SlideSpec {
        step_label: "03 / 04",
        title: "Slash Commands & Smart Converter",
        subtitle: "Type / to jump into Command Mode (/f, /kill, /cb, /calc), or just type natural math and global time conversions (20% of 150, 8 pm to japan) right in the bar.",
    },
    SlideSpec {
        step_label: "04 / 04",
        title: "Built for the Keyboard",
        subtitle: "Navigate results with Up/Down, reveal files with Ctrl + Enter, and configure all of Settings without touching your mouse. You're ready.",
    },
];

struct SharedTourState {
    slide: usize,
    slide_changed_at: Instant,
}

struct TourRuntime {
    viewport_id: egui::ViewportId,
    state: Arc<Mutex<SharedTourState>>,
    layout: win32::ActiveMonitorLayout,
    /// One-shot flag: true once `GWL_STYLE`, `DWMWA_CLOAK=1`, `SetWindowPos`, and cloaked `ShowWindow` have run.
    positioned: bool,
    positioned_at: Option<Instant>,
    /// Set by caller when `elapsed >= 3.15s` (or immediately when opening without startup anim).
    reveal_requested: bool,
    /// One-shot flag: true once `DWMWA_CLOAK=0` + `SetForegroundWindow` have run.
    revealed: bool,
    revealed_shared: Arc<AtomicBool>,
    painted_frames: Arc<AtomicU8>,
    closed: Arc<AtomicBool>,
}

/// Outcome returned by `WelcomeTour::tick` to coordinate the frame-exact handoff and config save.
#[derive(Debug, Clone, Copy, Default)]
pub struct WelcomeTourTick {
    /// True on the exact frame the Welcome Tour uncloaks in-place (overlay can now be destroyed).
    pub uncloaked_in_place: bool,
    /// True on the frame the user skips or completes the tour (`onboarding_completed = true`).
    pub completed: bool,
}

/// Manages the optional first-run Welcome Tour secondary viewport with strict zero-RAM teardown:
/// - Holds `None` when closed (zero viewport, zero GL surface, zero heap allocations).
/// - Destroys the viewport immediately on Skip / Get Started and trims working-set memory via
///   `SetProcessWorkingSetSize`.
#[derive(Default)]
pub struct WelcomeTour {
    active: Option<TourRuntime>,
    generation: u64,
    pending_trim_frames: u8,
}

impl WelcomeTour {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Stages the Welcome Tour viewport **hidden** (`with_visible(false)`) and pre-positioned via
    /// Win32 `SetWindowPos` at the exact physical center of `layout.rcWork` while the startup
    /// animation runs, ready for zero-jump reveal at `elapsed >= 3.15s`.
    pub fn stage_hidden(&mut self, ctx: &egui::Context, layout: win32::ActiveMonitorLayout) {
        self.spawn_internal(ctx, layout, false);
    }

    /// Opens the Welcome Tour immediately on the active cursor monitor (still staging hidden +
    /// cloaked -> Win32 `SetWindowPos` -> `ShowWindow` -> uncloak so it never jumps from a corner).
    pub fn open(&mut self, ctx: &egui::Context) {
        let layout = win32::active_cursor_monitor_layout();
        self.spawn_internal(ctx, layout, true);
    }

    /// Triggers in-place Win32 reveal of a previously staged hidden Welcome Tour window.
    pub fn reveal(&mut self, ctx: &egui::Context) {
        if let Some(active) = &mut self.active {
            active.reveal_requested = true;
            ctx.request_repaint();
        }
    }

    fn spawn_internal(
        &mut self,
        ctx: &egui::Context,
        layout: win32::ActiveMonitorLayout,
        reveal_immediately: bool,
    ) {
        if let Some(prev) = self.active.take() {
            prev.closed.store(true, Ordering::Release);
            ctx.send_viewport_cmd_to(prev.viewport_id, egui::ViewportCommand::Close);
        }

        self.generation = self.generation.wrapping_add(1);
        self.pending_trim_frames = 0;

        let viewport_id = egui::ViewportId::from_hash_of(("darkcast_welcome_tour", self.generation));
        let state = Arc::new(Mutex::new(SharedTourState {
            slide: 0,
            slide_changed_at: Instant::now(),
        }));

        self.active = Some(TourRuntime {
            viewport_id,
            state,
            layout,
            positioned: false,
            positioned_at: None,
            reveal_requested: reveal_immediately,
            revealed: false,
            revealed_shared: Arc::new(AtomicBool::new(false)),
            painted_frames: Arc::new(AtomicU8::new(0)),
            closed: Arc::new(AtomicBool::new(false)),
        });

        ctx.request_repaint();
    }

    /// Drives the Welcome Tour viewport with a strict one-shot Cloak-Paint-Uncloak lifecycle:
    /// 1. Creates hidden (`with_visible(false)`, `with_decorations(false)`, `with_transparent(true)`, `with_resizable(false)`).
    /// 2. Once `HWND` exists (`!positioned`), strips all legacy frame/caption/sysmenu bits,
    ///    cloaks (`DWMWA_CLOAK=1`), disables DWM transitions, locks exact physical `rcWork`
    ///    center via a single `SetWindowPos`, and calls `ShowWindow(SW_SHOWNOACTIVATE)` once so
    ///    `egui` paints its first obsidian frame cleanly into the cloaked swapchain.
    /// 3. Once `painted_frames >= 1` and `reveal_requested` (`elapsed >= 3.15s`), uncloaks in one
    ///    shot (`DWMWA_CLOAK=0` + `SetForegroundWindow`) and signals `uncloaked_in_place = true`
    ///    so the startup overlay is destroyed immediately.
    pub fn tick(&mut self, ctx: &egui::Context) -> WelcomeTourTick {
        let mut out = WelcomeTourTick::default();

        if let Some(active) = &self.active
            && active.closed.load(Ordering::Acquire)
        {
            // Dropping `self.active` stops calling `show_viewport_deferred` on this frame, so
            // `eframe` destroys the child window & GL surface immediately.
            self.active = None;
            self.pending_trim_frames = 2;
            ctx.request_repaint();
            out.completed = true;
            return out;
        }

        if self.pending_trim_frames > 0 {
            self.pending_trim_frames -= 1;
            if self.pending_trim_frames == 0 {
                win32::trim_working_set();
            } else {
                ctx.request_repaint();
            }
        }

        let Some(active) = &mut self.active else {
            return out;
        };

        // Step 1 (one-shot): strip legacy frame bits, cloak, lock exact physical 720x460 center,
        // and show while cloaked so `egui` paints frame 1 cleanly into the swapchain.
        if !active.positioned {
            if win32::prepare_and_show_cloaked_modal(
                TOUR_WINDOW_TITLE,
                &active.layout,
                TOUR_WIDTH,
                TOUR_HEIGHT,
            ) {
                active.positioned = true;
                active.positioned_at = Some(Instant::now());
                ctx.request_repaint_of(active.viewport_id);
            } else {
                ctx.request_repaint();
            }
        }

        // Step 2 (one-shot): once the first GPU frame is painted and `elapsed >= 3.15s`, uncloak
        // cleanly in-place, focus the window, and signal the startup overlay to tear down.
        if active.positioned && active.reveal_requested && !active.revealed {
            let has_painted = active.painted_frames.load(Ordering::Acquire) >= 1;
            let paint_fallback = active
                .positioned_at
                .is_some_and(|t| t.elapsed().as_millis() >= 200);
            if has_painted || paint_fallback {
                if win32::uncloak_and_focus_modal(TOUR_WINDOW_TITLE) {
                    active.revealed = true;
                    active.revealed_shared.store(true, Ordering::Release);
                    out.uncloaked_in_place = true;
                    ctx.request_repaint_of(active.viewport_id);
                }
            } else {
                ctx.request_repaint_of(active.viewport_id);
                ctx.request_repaint();
            }
        }

        let (phys_x, phys_y, _, _) = active.layout.centered_modal_rect_px(TOUR_WIDTH, TOUR_HEIGHT);
        let init_pos_logical = egui::pos2(
            phys_x as f32 / active.layout.dpi_scale.max(0.5),
            phys_y as f32 / active.layout.dpi_scale.max(0.5),
        );

        let mut builder = egui::ViewportBuilder::default()
            .with_title(TOUR_WINDOW_TITLE)
            .with_position(init_pos_logical)
            .with_inner_size([TOUR_WIDTH, TOUR_HEIGHT])
            .with_decorations(false)
            .with_transparent(true)
            .with_has_shadow(false)
            .with_always_on_top()
            .with_resizable(false)
            .with_taskbar(false)
            .with_visible(false)
            .with_active(false);

        if let Some(icon) = win32::load_app_viewport_icon() {
            builder = builder.with_icon(icon);
        }

        let state = Arc::clone(&active.state);
        let painted_frames = Arc::clone(&active.painted_frames);
        let revealed_shared = Arc::clone(&active.revealed_shared);
        let closed = Arc::clone(&active.closed);

        ctx.show_viewport_deferred(active.viewport_id, builder, move |ui, _class| {
            let vctx = ui.ctx().clone();

            if vctx.input(|i| i.viewport().close_requested()) {
                finish_tour(&vctx, &closed);
                return;
            }

            // Track that the first obsidian GPU frame has been painted into the cloaked swapchain.
            let prev_frames = painted_frames.load(Ordering::Acquire);
            if prev_frames < 2 {
                painted_frames.store(prev_frames + 1, Ordering::Release);
                vctx.request_repaint_of(egui::ViewportId::ROOT);
            }

            // Keyboard control: active only once uncloaked so keys during startup animation don't skip.
            let mut key_next = false;
            let mut key_prev = false;
            let mut key_skip = false;
            if revealed_shared.load(Ordering::Acquire) {
                vctx.input_mut(|i| {
                    if i.consume_key(egui::Modifiers::NONE, egui::Key::Escape) {
                        key_skip = true;
                    } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight)
                        || i.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                        || i.consume_key(egui::Modifiers::NONE, egui::Key::Space)
                    {
                        key_next = true;
                    } else if i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft) {
                        key_prev = true;
                    }
                });
            }

            if key_skip {
                finish_tour(&vctx, &closed);
                return;
            }

            let mut cur_slide = {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                if key_next {
                    if let Some(next) = next_slide_index(guard.slide) {
                        guard.slide = next;
                        guard.slide_changed_at = Instant::now();
                    } else {
                        drop(guard);
                        finish_tour(&vctx, &closed);
                        return;
                    }
                } else if key_prev {
                    let prev = prev_slide_index(guard.slide);
                    if prev != guard.slide {
                        guard.slide = prev;
                        guard.slide_changed_at = Instant::now();
                    }
                }
                guard.slide
            };

            let transition_alpha = {
                let guard = state.lock().unwrap_or_else(|e| e.into_inner());
                let t = (guard.slide_changed_at.elapsed().as_secs_f32() / SLIDE_TRANSITION_SECS)
                    .clamp(0.0, 1.0);
                if t < 1.0 {
                    vctx.request_repaint();
                }
                // Ease-out cubic for silky crossfade
                let inv = 1.0 - t;
                1.0 - inv * inv * inv
            };

            let mut request_skip = false;
            let mut request_next = false;
            let mut request_back = false;
            let mut jump_to_slide: Option<usize> = None;

            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    let rect = ui.max_rect().shrink(2.0);
                    paint_tour_backdrop(ui.painter(), rect);

                    // Top bar (draggable) + Center stage + Bottom bar
                    let inner = rect.shrink2(egui::vec2(28.0, 22.0));
                    let mut root_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(inner)
                            .layout(egui::Layout::top_down(egui::Align::LEFT)),
                    );

                    // --- TOP BAR ---
                    let top_bar_resp = root_ui.horizontal(|ui| {
                        ui.set_height(34.0);
                        // Darkcast emblem + wordmark
                        let (drop_rect, _) =
                            ui.allocate_exact_size(egui::vec2(18.0, 24.0), egui::Sense::hover());
                        paint_blood_drop(ui.painter(), drop_rect, 0.96);
                        ui.add_space(6.0);
                        ui.label(
                            egui::RichText::new("Darkcast")
                                .size(15.5)
                                .strong()
                                .color(PaletteTheme::TEXT_PRIMARY),
                        );
                        ui.add_space(6.0);
                        egui::Frame::NONE
                            .fill(egui::Color32::from_rgba_unmultiplied_const(200, 16, 46, 36))
                            .stroke(egui::Stroke::new(
                                1.0,
                                egui::Color32::from_rgba_unmultiplied_const(230, 48, 72, 82),
                            ))
                            .corner_radius(egui::CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(6, 2))
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new(concat!("v", env!("CARGO_PKG_VERSION")))
                                        .font(egui::FontId::monospace(10.0))
                                        .color(egui::Color32::from_rgb(245, 215, 220)),
                                );
                            });

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let skip_btn = ui.add(
                                egui::Button::new(
                                    egui::RichText::new("Skip")
                                        .size(12.0)
                                        .color(PaletteTheme::TEXT_SECONDARY),
                                )
                                .fill(egui::Color32::from_rgba_unmultiplied_const(
                                    255, 255, 255, 10,
                                ))
                                .stroke(egui::Stroke::new(
                                    1.0,
                                    egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 30),
                                ))
                                .corner_radius(egui::CornerRadius::same(8))
                                .min_size(egui::vec2(58.0, 28.0)),
                            );
                            if skip_btn.clicked() {
                                request_skip = true;
                            }
                        });
                    });

                    // Allow dragging the borderless window by its top header strip.
                    let drag_rect = egui::Rect::from_min_max(
                        top_bar_resp.response.rect.min,
                        egui::pos2(
                            top_bar_resp.response.rect.max.x - 76.0,
                            top_bar_resp.response.rect.max.y,
                        ),
                    );
                    if root_ui
                        .interact(
                            drag_rect,
                            egui::Id::unique("tour_title_drag"),
                            egui::Sense::drag(),
                        )
                        .drag_started()
                    {
                        vctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }

                    // --- CENTER STAGE ---
                    let bottom_bar_h = 54.0;
                    let stage_h = (root_ui.available_height() - bottom_bar_h).max(120.0);
                    let stage_rect = egui::Rect::from_min_size(
                        root_ui.cursor().min,
                        egui::vec2(root_ui.available_width(), stage_h),
                    );
                    root_ui.advance_cursor_after_rect(stage_rect);

                    let slide = &SLIDES[cur_slide];
                    let slide_offset_y = (1.0 - transition_alpha) * 6.0;
                    let animated_stage_rect = stage_rect.translate(egui::vec2(0.0, slide_offset_y));

                    let mut stage_ui = root_ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(animated_stage_rect)
                            .layout(egui::Layout::top_down(egui::Align::Center)),
                    );
                    stage_ui.set_opacity(transition_alpha);

                    stage_ui.add_space(22.0);

                    // Step eyebrow badge
                    egui::Frame::NONE
                        .fill(egui::Color32::from_rgba_unmultiplied_const(200, 16, 46, 32))
                        .stroke(egui::Stroke::new(
                            1.0,
                            egui::Color32::from_rgba_unmultiplied_const(230, 48, 72, 76),
                        ))
                        .corner_radius(egui::CornerRadius::same(10))
                        .inner_margin(egui::Margin::symmetric(10, 3))
                        .show(&mut stage_ui, |ui| {
                            ui.label(
                                egui::RichText::new(slide.step_label)
                                    .font(egui::FontId::monospace(10.5))
                                    .color(egui::Color32::from_rgb(245, 198, 206)),
                            );
                        });

                    stage_ui.add_space(16.0);

                    // Crisp Segoe UI Variable headline
                    stage_ui.label(
                        egui::RichText::new(slide.title)
                            .size(27.0)
                            .strong()
                            .color(PaletteTheme::TEXT_PRIMARY),
                    );

                    stage_ui.add_space(12.0);

                    // Concise centered subtitle (constrained width for optimal readability)
                    stage_ui.allocate_ui_with_layout(
                        egui::vec2(530.0, 68.0),
                        egui::Layout::top_down(egui::Align::Center),
                        |ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(slide.subtitle)
                                        .size(14.5)
                                        .color(PaletteTheme::TEXT_SECONDARY),
                                )
                                .wrap(),
                            );
                        },
                    );

                    stage_ui.add_space(22.0);

                    // Slide-specific visual hint / keycap showcase card
                    render_slide_visual_hint(&mut stage_ui, cur_slide);

                    // --- BOTTOM BAR ---
                    let bottom_rect = egui::Rect::from_min_size(
                        root_ui.cursor().min,
                        egui::vec2(root_ui.available_width(), bottom_bar_h),
                    );
                    let mut bottom_ui = root_ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(bottom_rect)
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    );

                    // Subtle top hairline separating stage from controls
                    bottom_ui.painter().hline(
                        bottom_rect.x_range(),
                        bottom_rect.top(),
                        egui::Stroke::new(
                            1.0,
                            egui::Color32::from_rgba_unmultiplied_const(230, 25, 46, 36),
                        ),
                    );

                    // Left slot: subtle Back button on slides 2–4 (reserved width keeps dots centered)
                    let side_slot_w = 132.0;
                    bottom_ui.allocate_ui_with_layout(
                        egui::vec2(side_slot_w, 36.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            if cur_slide > 0 {
                                let back_btn = ui.add(
                                    egui::Button::new(
                                        egui::RichText::new("← Back")
                                            .size(13.0)
                                            .color(PaletteTheme::TEXT_SECONDARY),
                                    )
                                    .fill(egui::Color32::TRANSPARENT)
                                    .stroke(egui::Stroke::NONE)
                                    .corner_radius(egui::CornerRadius::same(8))
                                    .min_size(egui::vec2(66.0, 32.0)),
                                );
                                if back_btn.clicked() {
                                    request_back = true;
                                }
                            }
                        },
                    );

                    // Center slot: pagination dots (active dot stretches into a crimson pill)
                    let center_w = (bottom_rect.width() - side_slot_w * 2.0).max(80.0);
                    bottom_ui.allocate_ui_with_layout(
                        egui::vec2(center_w, 36.0),
                        egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                        |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 7.0;
                                for idx in 0..SLIDE_COUNT {
                                    let is_active = idx == cur_slide;
                                    let size = if is_active {
                                        egui::vec2(24.0, 7.0)
                                    } else {
                                        egui::vec2(7.0, 7.0)
                                    };
                                    let (dot_rect, dot_resp) =
                                        ui.allocate_exact_size(size, egui::Sense::click());
                                    let fill = if is_active {
                                        PaletteTheme::ACCENT
                                    } else if dot_resp.hovered() {
                                        egui::Color32::from_rgba_unmultiplied_const(
                                            255, 255, 255, 110,
                                        )
                                    } else {
                                        egui::Color32::from_rgba_unmultiplied_const(
                                            255, 255, 255, 48,
                                        )
                                    };
                                    ui.painter().rect_filled(
                                        dot_rect,
                                        egui::CornerRadius::same(4),
                                        fill,
                                    );
                                    if dot_resp.clicked() && idx != cur_slide {
                                        jump_to_slide = Some(idx);
                                    }
                                }
                            });
                        },
                    );

                    // Right slot: primary crimson Next / Get Started button
                    bottom_ui.allocate_ui_with_layout(
                        egui::vec2(side_slot_w, 36.0),
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            let is_last = cur_slide + 1 >= SLIDE_COUNT;
                            let cta_label = if is_last { "Get Started" } else { "Next →" };
                            let cta_btn = ui.add(
                                egui::Button::new(
                                    egui::RichText::new(cta_label)
                                        .size(13.0)
                                        .strong()
                                        .color(egui::Color32::WHITE),
                                )
                                .fill(PaletteTheme::ACCENT)
                                .stroke(egui::Stroke::new(
                                    1.0,
                                    egui::Color32::from_rgba_unmultiplied_const(
                                        255, 130, 146, 110,
                                    ),
                                ))
                                .corner_radius(egui::CornerRadius::same(10))
                                .min_size(egui::vec2(108.0, 34.0)),
                            );
                            if cta_btn.clicked() {
                                request_next = true;
                            }
                        },
                    );
                });

            if request_skip {
                finish_tour(&vctx, &closed);
                return;
            }
            if request_next {
                if let Some(next) = next_slide_index(cur_slide) {
                    cur_slide = next;
                    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                    guard.slide = cur_slide;
                    guard.slide_changed_at = Instant::now();
                    vctx.request_repaint();
                } else {
                    finish_tour(&vctx, &closed);
                }
            } else if request_back {
                let prev = prev_slide_index(cur_slide);
                if prev != cur_slide {
                    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                    guard.slide = prev;
                    guard.slide_changed_at = Instant::now();
                    vctx.request_repaint();
                }
            } else if let Some(target) = jump_to_slide {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard.slide = target.min(SLIDE_COUNT - 1);
                guard.slide_changed_at = Instant::now();
                vctx.request_repaint();
            }
        });

        out
    }
}

fn finish_tour(vctx: &egui::Context, closed: &AtomicBool) {
    if !closed.swap(true, Ordering::AcqRel) {
        vctx.send_viewport_cmd(egui::ViewportCommand::Close);
        vctx.request_repaint_of(egui::ViewportId::ROOT);
    }
}

pub fn next_slide_index(current: usize) -> Option<usize> {
    if current + 1 < SLIDE_COUNT {
        Some(current + 1)
    } else {
        None
    }
}

pub fn prev_slide_index(current: usize) -> usize {
    current.saturating_sub(1)
}

/// Paints the dark obsidian (`#0A0A0D`) rounded window shell, subtle `1px` crimson border,
/// faint top glass sheen, and a soft procedural radial crimson ambient glow behind center stage.
pub fn paint_tour_backdrop(painter: &egui::Painter, rect: egui::Rect) {
    paint_tour_backdrop_with_alpha(painter, rect, TOUR_CORNER_RADIUS, 1.0);
}

/// Alpha- and corner-radius-parameterized obsidian Welcome Tour backdrop shared by both the
/// live Welcome Tour viewport and the startup animation's center-outward morph handoff.
pub fn paint_tour_backdrop_with_alpha(
    painter: &egui::Painter,
    rect: egui::Rect,
    corner_radius: f32,
    opacity: f32,
) {
    let alpha = opacity.clamp(0.0, 1.0);
    if alpha <= 0.004 || rect.width() < 4.0 || rect.height() < 4.0 {
        return;
    }
    let r = corner_radius
        .min(rect.width() * 0.5)
        .min(rect.height() * 0.5)
        .max(0.0);
    let rounding = egui::CornerRadius::same(r.round().clamp(0.0, 255.0) as u8);

    // Base obsidian fill (#0A0A0D)
    let bg_a = (255.0 * alpha).round().clamp(0.0, 255.0) as u8;
    painter.rect_filled(
        rect,
        rounding,
        egui::Color32::from_rgba_unmultiplied(10, 10, 13, bg_a),
    );

    // Soft radial crimson ambient glow centered behind the headline & visual block.
    let glow_center = egui::pos2(rect.center().x, rect.top() + rect.height() * 0.44);
    paint_radial_crimson_glow(
        painter,
        glow_center,
        rect.width() * 0.42,
        rect.height() * 0.36,
        alpha,
    );

    // Subtle top edge glass specular highlight
    if rect.width() > r * 2.0 + 4.0 {
        let top_y = rect.top() + 1.0;
        let spec_a = (24.0 * alpha).round().clamp(0.0, 255.0) as u8;
        painter.line_segment(
            [
                egui::pos2(rect.left() + r, top_y),
                egui::pos2(rect.right() - r, top_y),
            ],
            egui::Stroke::new(
                1.0,
                egui::Color32::from_rgba_unmultiplied(255, 255, 255, spec_a),
            ),
        );
    }

    // Refined 1px crimson outer border
    let border_a = (128.0 * alpha).round().clamp(0.0, 255.0) as u8;
    painter.rect_stroke(
        rect,
        rounding,
        egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied(200, 16, 46, border_a),
        ),
        egui::StrokeKind::Inside,
    );
}

fn paint_radial_crimson_glow(
    painter: &egui::Painter,
    center: egui::Pos2,
    rx: f32,
    ry: f32,
    alpha: f32,
) {
    const SEGS: usize = 48;
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(1 + SEGS * 2);
    mesh.indices.reserve(SEGS * 9);

    let c_a = (52.0 * alpha).round().clamp(0.0, 255.0) as u8;
    let m_a = (22.0 * alpha).round().clamp(0.0, 255.0) as u8;

    mesh.vertices.push(Vertex {
        pos: center,
        uv: egui::Pos2::ZERO,
        color: egui::Color32::from_rgba_unmultiplied(200, 16, 46, c_a),
    });

    for i in 0..SEGS {
        let ang = TAU * (i as f32) / (SEGS as f32);
        mesh.vertices.push(Vertex {
            pos: egui::pos2(center.x + ang.cos() * rx * 0.48, center.y + ang.sin() * ry * 0.48),
            uv: egui::Pos2::ZERO,
            color: egui::Color32::from_rgba_unmultiplied(180, 14, 42, m_a),
        });
    }

    for i in 0..SEGS {
        let ang = TAU * (i as f32) / (SEGS as f32);
        mesh.vertices.push(Vertex {
            pos: egui::pos2(center.x + ang.cos() * rx, center.y + ang.sin() * ry),
            uv: egui::Pos2::ZERO,
            color: egui::Color32::from_rgba_unmultiplied(10, 10, 13, 0),
        });
    }

    let segs_u32 = SEGS as u32;
    let inner_start = 1u32;
    let outer_start = 1u32 + segs_u32;
    for i in 0..segs_u32 {
        let next = (i + 1) % segs_u32;
        mesh.indices
            .extend_from_slice(&[0, inner_start + i, inner_start + next]);
        mesh.indices.extend_from_slice(&[
            inner_start + i,
            outer_start + i,
            outer_start + next,
            inner_start + i,
            outer_start + next,
            inner_start + next,
        ]);
    }
    painter.add(egui::Shape::mesh(mesh));
}

fn render_slide_visual_hint(ui: &mut egui::Ui, slide_idx: usize) {
    let hint_frame = egui::Frame::NONE
        .fill(egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 9))
        .stroke(egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied_const(230, 25, 46, 56),
        ))
        .corner_radius(egui::CornerRadius::same(12))
        .inner_margin(egui::Margin::symmetric(20, 14));

    ui.allocate_ui_with_layout(
        egui::vec2(620.0, 96.0),
        egui::Layout::top_down(egui::Align::Center),
        |ui| match slide_idx {
            0 => {
                // Slide 1 — Meet Darkcast: Alt + Space wake shortcut & ultra-light privacy badges
                let slide1_frame = hint_frame.inner_margin(egui::Margin::symmetric(16, 13));
                slide1_frame.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        render_tour_keycap(ui, "Alt");
                        ui.label(
                            egui::RichText::new("+")
                                .size(13.0)
                                .color(PaletteTheme::TEXT_TERTIARY),
                        );
                        render_tour_keycap(ui, "Space");
                        ui.add_space(4.0);
                        ui.label(
                            egui::RichText::new("·")
                                .size(14.0)
                                .color(PaletteTheme::TEXT_TERTIARY),
                        );
                        ui.add_space(4.0);
                        render_accent_chip(ui, "Native Rust");
                        render_accent_chip(ui, "< 50 MB RAM");
                        render_accent_chip(ui, "Zero Telemetry");
                    });
                });
            }
            1 => {
                // Slide 2 — Zero-RAM Modular Design: module pills + Ctrl+, Settings shortcut
                hint_frame.show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            for name in [
                                "File Search",
                                "Clipboard",
                                "Screenshots",
                                "OCR",
                                "Kill App",
                                "Audio",
                            ] {
                                render_subtle_chip(ui, name);
                            }
                        });
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(
                                egui::RichText::new("0 MB when OFF  ·  Configure in")
                                    .size(12.0)
                                    .color(PaletteTheme::TEXT_TERTIARY),
                            );
                            render_tour_keycap(ui, "Ctrl");
                            ui.label(
                                egui::RichText::new("+")
                                    .size(12.0)
                                    .color(PaletteTheme::TEXT_TERTIARY),
                            );
                            render_tour_keycap(ui, ",");
                        });
                    });
                });
            }
            2 => {
                // Slide 3 — Slash Commands & Smart Converter: slash chips + natural math/time examples
                hint_frame.show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            for cmd in ["/f", "/kill", "/cb", "/calc", "/emoji", "/snip"] {
                                render_accent_chip(ui, cmd);
                            }
                        });
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            ui.label(
                                egui::RichText::new("20% of 150")
                                    .font(egui::FontId::monospace(12.5))
                                    .color(PaletteTheme::TEXT_SECONDARY),
                            );
                            ui.label(
                                egui::RichText::new("= 30")
                                    .font(egui::FontId::monospace(12.5))
                                    .color(PaletteTheme::CALC_ACCENT),
                            );
                            ui.label(
                                egui::RichText::new("·")
                                    .size(13.0)
                                    .color(PaletteTheme::TEXT_TERTIARY),
                            );
                            ui.label(
                                egui::RichText::new("8 pm to japan")
                                    .font(egui::FontId::monospace(12.5))
                                    .color(PaletteTheme::TEXT_SECONDARY),
                            );
                            ui.label(
                                egui::RichText::new("→ JST (+1 day)")
                                    .font(egui::FontId::monospace(12.5))
                                    .color(PaletteTheme::CALC_ACCENT),
                            );
                        });
                    });
                });
            }
            _ => {
                // Slide 4 — Built for the Keyboard: keycap showcase + local-only privacy reassurance
                hint_frame.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        render_tour_keycap(ui, "↑ / ↓");
                        ui.label(
                            egui::RichText::new("Navigate")
                                .size(12.0)
                                .color(PaletteTheme::TEXT_SECONDARY),
                        );
                        ui.add_space(6.0);
                        render_tour_keycap(ui, "Ctrl+Enter");
                        ui.label(
                            egui::RichText::new("Reveal File")
                                .size(12.0)
                                .color(PaletteTheme::TEXT_SECONDARY),
                        );
                        ui.add_space(6.0);
                        render_tour_keycap(ui, "Ctrl+Tab");
                        ui.label(
                            egui::RichText::new("Settings Tabs")
                                .size(12.0)
                                .color(PaletteTheme::TEXT_SECONDARY),
                        );
                    });
                });
                ui.add_space(12.0);
                ui.label(
                    egui::RichText::new(
                        "All config, frecency, and clipboard data stay strictly on this device — no accounts, no cloud sync, no background network calls.",
                    )
                    .size(11.5)
                    .color(PaletteTheme::TEXT_TERTIARY),
                );
            }
        },
    );
}

fn render_tour_keycap(ui: &mut egui::Ui, text: &str) {
    egui::Frame::NONE
        .fill(egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 22))
        .stroke(egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 42),
        ))
        .corner_radius(egui::CornerRadius::same(6))
        .inner_margin(egui::Margin::symmetric(9, 4))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(text)
                    .font(egui::FontId::monospace(12.0))
                    .color(PaletteTheme::TEXT_PRIMARY),
            );
        });
}

fn render_accent_chip(ui: &mut egui::Ui, text: &str) {
    egui::Frame::NONE
        .fill(egui::Color32::from_rgba_unmultiplied_const(200, 16, 46, 38))
        .stroke(egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied_const(230, 48, 72, 86),
        ))
        .corner_radius(egui::CornerRadius::same(7))
        .inner_margin(egui::Margin::symmetric(9, 4))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(text)
                    .font(egui::FontId::monospace(11.5))
                    .color(egui::Color32::from_rgb(248, 224, 228)),
            );
        });
}

fn render_subtle_chip(ui: &mut egui::Ui, text: &str) {
    egui::Frame::NONE
        .fill(egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 14))
        .stroke(egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied_const(255, 255, 255, 26),
        ))
        .corner_radius(egui::CornerRadius::same(7))
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(text)
                    .size(11.5)
                    .color(PaletteTheme::TEXT_SECONDARY),
            );
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tour_has_four_slides_with_expected_navigation_bounds() {
        assert_eq!(SLIDES.len(), 4);
        assert_eq!(SLIDES[0].title, "Meet Darkcast");
        assert_eq!(SLIDES[1].title, "Modular Design");
        assert_eq!(SLIDES[2].title, "Slash Commands & Smart Converter");
        assert_eq!(SLIDES[3].title, "Built for the Keyboard");

        assert_eq!(next_slide_index(0), Some(1));
        assert_eq!(next_slide_index(1), Some(2));
        assert_eq!(next_slide_index(2), Some(3));
        assert_eq!(next_slide_index(3), None);

        assert_eq!(prev_slide_index(0), 0);
        assert_eq!(prev_slide_index(1), 0);
        assert_eq!(prev_slide_index(3), 2);
    }
}
