use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use eframe::egui::epaint::{Mesh, Vertex};

use crate::onboarding::{
    TOUR_CORNER_RADIUS, TOUR_HEIGHT, TOUR_WIDTH, TourCardState, paint_tour_backdrop_with_alpha,
    render_tour_card_ui,
};
use crate::surface::paint_blood_drop;
use crate::win32;

const OVERLAY_WINDOW_TITLE: &str = "DarkcastStartupAnimOverlay";

/// Phase choreography timings (seconds).
/// Phases overlap continuously so velocity never stalls between transitions.
pub const MIST_END: f32 = 1.05;
pub const CRAWL_START: f32 = 0.80;
pub const CONVERGE_START: f32 = 1.95;
pub const TOTAL_DURATION_SECS: f32 = 2.65;

/// Optional first-run Welcome Tour morph extension (`2.65s – 3.15s`):
/// - `2.65s – 2.83s`: Deep Drop straight down `screen_center.x` to `screen_center.y`
/// - `2.83s – 3.15s`: Symmetrical center-outward liquid expansion to `720x460` card
pub const DEEP_DROP_START: f32 = 2.65;
pub const DEEP_DROP_END: f32 = 2.83;
pub const MORPH_OVERSHOOT_PEAK: f32 = 3.01;
pub const MORPH_END: f32 = 3.15;
const MORPH_OVERSHOOT_FACTOR: f32 = 1.06;
const MORPH_START_SIZE: f32 = 18.0;
const MORPH_PERIMETER_SAMPLES: usize = 96;

const MIST_COLS: usize = 36;
const MIST_ROWS: usize = 12;
const STREAM_SAMPLES: usize = 192;
const PULSE_SEGMENTS: usize = 48;

struct SharedAnimState {
    started_at: Mutex<Option<Instant>>,
    win32_styled: AtomicBool,
    warmup_frames: AtomicU8,
    snapped_on_screen: AtomicBool,
    morph_to_welcome: bool,
    layout: win32::ActiveMonitorLayout,
    tour_active: AtomicBool,
    last_passthrough: AtomicBool,
    prev_foreground_hwnd: AtomicIsize,
    tour_state: Mutex<TourCardState>,
    tour_completed: AtomicBool,
    finished: AtomicBool,
}

struct ActivePlayback {
    viewport_id: egui::ViewportId,
    state: Arc<SharedAnimState>,
    layout: win32::ActiveMonitorLayout,
}

/// Outcome returned by `StartupAnimation::tick`.
#[derive(Debug, Clone, Copy, Default)]
pub struct StartupAnimTick {
    /// True on the frame the user skips or completes the embedded Welcome Tour.
    pub tour_completed: bool,
}

/// Manages the optional one-shot click-through fullscreen startup animation overlay.
///
/// Strict Zero-RAM Teardown:
/// - Holds `None` when idle (zero viewport, zero GL surface, zero heap allocations).
/// - Spawns a transparent click-through deferred viewport only while active (~1.45s).
/// - Closes/destroys the viewport immediately on completion and trims the process working set
///   via `SetProcessWorkingSetSize`.
#[derive(Default)]
pub struct StartupAnimation {
    active: Option<ActivePlayback>,
    generation: u64,
    pending_trim_frames: u8,
}

impl StartupAnimation {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Triggers (or restarts) the standard 2.65s 3-phase startup animation overlay on the active monitor.
    pub fn trigger(&mut self, ctx: &egui::Context) {
        let layout = win32::active_cursor_monitor_layout();
        self.trigger_internal(ctx, layout, false, None);
    }

    /// Triggers the first-run / replay 3.15s startup animation locked to `layout`'s Win32 `rcWork`
    /// center: droplet drops straight down `work_center.x`, morphs symmetrically outward into the
    /// centered `720x460` Welcome Tour card, and seamlessly transitions the **same** viewport into
    /// interactive Welcome Tour mode with zero second window creation.
    pub fn trigger_with_welcome_morph(
        &mut self,
        ctx: &egui::Context,
        layout: win32::ActiveMonitorLayout,
        prev_foreground_hwnd: Option<isize>,
    ) {
        self.trigger_internal(ctx, layout, true, prev_foreground_hwnd);
    }

    fn trigger_internal(
        &mut self,
        ctx: &egui::Context,
        layout: win32::ActiveMonitorLayout,
        morph_to_welcome: bool,
        prev_foreground_hwnd: Option<isize>,
    ) {
        if let Some(prev) = self.active.take() {
            prev.state.finished.store(true, Ordering::Release);
            ctx.send_viewport_cmd_to(prev.viewport_id, egui::ViewportCommand::Close);
        }

        self.generation = self.generation.wrapping_add(1);
        self.pending_trim_frames = 0;

        let initial_prev_fg = prev_foreground_hwnd
            .or_else(win32::get_external_foreground_window)
            .unwrap_or(0);

        let viewport_id = egui::ViewportId::from_hash_of(("darkcast_startup_anim", self.generation));
        let state = Arc::new(SharedAnimState {
            started_at: Mutex::new(None),
            win32_styled: AtomicBool::new(false),
            warmup_frames: AtomicU8::new(0),
            snapped_on_screen: AtomicBool::new(false),
            morph_to_welcome,
            layout,
            tour_active: AtomicBool::new(false),
            last_passthrough: AtomicBool::new(true),
            prev_foreground_hwnd: AtomicIsize::new(initial_prev_fg),
            tour_state: Mutex::new(TourCardState::new()),
            tour_completed: AtomicBool::new(false),
            finished: AtomicBool::new(false),
        });

        self.active = Some(ActivePlayback {
            viewport_id,
            state,
            layout,
        });

        ctx.request_repaint();
    }

    /// Drives the deferred single-viewport overlay (both startup animation and, when
    /// `morph_to_welcome == true`, the embedded centered `720x460` Welcome Tour) and performs
    /// strict teardown + working-set trim (`SetProcessWorkingSetSize`) on completion.
    pub fn tick(&mut self, ctx: &egui::Context) -> StartupAnimTick {
        let mut out = StartupAnimTick::default();

        if let Some(active) = &self.active
            && active.state.finished.load(Ordering::Acquire)
        {
            out.tour_completed = active.state.tour_completed.load(Ordering::Acquire);
            // Dropping `self.active` stops emitting `show_viewport_deferred` on this frame, so
            // `eframe` immediately destroys the child window & GL surface via `remove_viewports_not_in`.
            self.active = None;
            self.pending_trim_frames = 2;
            ctx.request_repaint();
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

        let Some(active) = &self.active else {
            return out;
        };

        let (logical_w, logical_h) = active.layout.overlay_size_logical(active.layout.dpi_scale);

        // Spawn visible but initially off-screen at (-32000, -32000) so OpenGL/egui warms up
        // frames 0 and 1 off-screen with zero whole-screen flash and zero DWMWA_CLOAK stall.
        let builder = egui::ViewportBuilder::default()
            .with_title(OVERLAY_WINDOW_TITLE)
            .with_position(egui::pos2(
                win32::OFFSCREEN_POS_LOGICAL,
                win32::OFFSCREEN_POS_LOGICAL,
            ))
            .with_inner_size([logical_w, logical_h])
            .with_decorations(false)
            .with_transparent(true)
            .with_has_shadow(false)
            .with_always_on_top()
            .with_resizable(false)
            .with_taskbar(false)
            .with_active(false)
            .with_mouse_passthrough(true);

        let state = Arc::clone(&active.state);

        ctx.show_viewport_deferred(active.viewport_id, builder, move |ui, _class| {
            let vctx = ui.ctx().clone();

            if !state.win32_styled.load(Ordering::Acquire)
                && win32::prepare_offscreen_overlay(OVERLAY_WINDOW_TITLE, &state.layout)
            {
                state.win32_styled.store(true, Ordering::Release);
            }

            // Off-screen frame-0 & frame-1 swapchain warmup: clear both buffers to transparent
            // completely off-screen before snapping the overlay onto the active monitor on frame 2.
            let warmup = state.warmup_frames.load(Ordering::Acquire);
            if warmup < 2 {
                state.warmup_frames.store(warmup + 1, Ordering::Release);
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |_ui| {});
                vctx.request_repaint();
                return;
            }

            // Frame 2 (one-shot): snap the warmed transparent overlay onto exact monitor bounds
            // via `SetWindowPos` and start the animation timer from this exact frame.
            if !state.snapped_on_screen.load(Ordering::Acquire) {
                if win32::snap_overlay_to_monitor(OVERLAY_WINDOW_TITLE, &state.layout) {
                    state.snapped_on_screen.store(true, Ordering::Release);
                } else {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE)
                        .show(ui, |_ui| {});
                    vctx.request_repaint();
                    return;
                }
            }

            let elapsed = {
                let mut guard = state.started_at.lock().unwrap_or_else(|e| e.into_inner());
                let start = *guard.get_or_insert_with(Instant::now);
                start.elapsed().as_secs_f32()
            };

            if !state.morph_to_welcome && elapsed >= TOTAL_DURATION_SECS {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |_ui| {});
                if !state.finished.swap(true, Ordering::AcqRel) {
                    vctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    vctx.request_repaint_of(egui::ViewportId::ROOT);
                }
                return;
            }

            // Compute exact logical center strictly from Win32 `rcWork` + viewport DPI (never `ctx.screen_rect()`).
            let ppp = vctx.pixels_per_point().max(0.5);
            let work_center = state.layout.overlay_work_center_logical(ppp);

            if state.morph_to_welcome && elapsed >= MORPH_END {
                if vctx.input(|i| i.viewport().close_requested()) {
                    close_embedded_tour(&vctx, &state);
                    return;
                }

                // Dynamic Win32 physical cursor hit-test against the centered 720x460 card rect
                // (never relying on `egui` pointer state, which pauses while passthrough is true).
                let is_inside_card = win32::cursor_pos_px().is_some_and(|(px, py)| {
                    state
                        .layout
                        .point_in_centered_modal_px(px, py, TOUR_WIDTH, TOUR_HEIGHT)
                });
                let should_passthrough = !is_inside_card;

                // Single-viewport handoff: transition into interactive Welcome Tour mode with
                // immediate keyboard focus, while keeping clicks outside the card passed through.
                if !state.tour_active.swap(true, Ordering::AcqRel) {
                    if let Some(live_fg) = win32::get_external_foreground_window() {
                        state.prev_foreground_hwnd.store(live_fg, Ordering::Release);
                    }
                    win32::activate_overlay_for_tour(OVERLAY_WINDOW_TITLE, should_passthrough);
                    vctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    if should_passthrough != state.last_passthrough.load(Ordering::Acquire) {
                        vctx.send_viewport_cmd(egui::ViewportCommand::MousePassthrough(
                            should_passthrough,
                        ));
                        state
                            .last_passthrough
                            .store(should_passthrough, Ordering::Release);
                    }
                    let mut guard = state.tour_state.lock().unwrap_or_else(|e| e.into_inner());
                    *guard = TourCardState::new();
                } else if should_passthrough != state.last_passthrough.load(Ordering::Acquire) {
                    vctx.send_viewport_cmd(egui::ViewportCommand::MousePassthrough(
                        should_passthrough,
                    ));
                    state
                        .last_passthrough
                        .store(should_passthrough, Ordering::Release);
                }

                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ui, |_ui| {});

                let card_rect = egui::Rect::from_center_size(
                    work_center,
                    egui::vec2(TOUR_WIDTH, TOUR_HEIGHT),
                );
                let mut completed_now = false;
                egui::Area::new(egui::Id::unique("darkcast_welcome_tour_card"))
                    .fixed_pos(card_rect.min)
                    .order(egui::Order::Foreground)
                    .interactable(true)
                    .show(&vctx, |ui| {
                        let (allocated_rect, _) =
                            ui.allocate_exact_size(card_rect.size(), egui::Sense::hover());
                        let mut guard = state.tour_state.lock().unwrap_or_else(|e| e.into_inner());
                        completed_now =
                            render_tour_card_ui(&vctx, ui, allocated_rect, &mut guard, true, false);
                    });

                if completed_now {
                    close_embedded_tour(&vctx, &state);
                } else {
                    // Lightweight 16ms hit-test tick while the Welcome Tour is open so cursor
                    // entry/exit across the 720x460 card boundary flips passthrough instantly.
                    vctx.request_repaint_after(Duration::from_millis(16));
                }
                return;
            }

            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    let screen_rect = ui.max_rect();
                    paint_startup_animation_ex(
                        ui.painter(),
                        screen_rect,
                        work_center,
                        elapsed,
                        state.morph_to_welcome,
                    );
                });

            vctx.request_repaint();
        });

        out
    }
}

fn close_embedded_tour(vctx: &egui::Context, state: &SharedAnimState) {
    state.tour_completed.store(true, Ordering::Release);
    if !state.finished.swap(true, Ordering::AcqRel) {
        vctx.send_viewport_cmd(egui::ViewportCommand::Close);
        let prev_fg = state.prev_foreground_hwnd.swap(0, Ordering::AcqRel);
        if prev_fg != 0 {
            win32::restore_foreground_window(prev_fg);
        }
        vctx.request_repaint_of(egui::ViewportId::ROOT);
    }
}

/// Renders the full procedural startup animation (standard 2.65s or 3.15s Welcome Tour morph)
/// anchored to the exact Win32 `work_center` in logical points.
pub fn paint_startup_animation_ex(
    painter: &egui::Painter,
    screen_rect: egui::Rect,
    work_center: egui::Pos2,
    elapsed: f32,
    morph_to_welcome: bool,
) {
    let end_time = if morph_to_welcome {
        MORPH_END
    } else {
        TOTAL_DURATION_SECS
    };
    if elapsed < 0.0 || elapsed >= end_time || screen_rect.width() < 8.0 || screen_rect.height() < 8.0
    {
        return;
    }

    // Phase 1 (+ early Phase 2 condensation): lower-half translucent obsidian-crimson mist mesh.
    let (mist_h_frac, mist_alpha) = eval_mist_envelope(elapsed);
    if mist_h_frac > 0.002 && mist_alpha > 0.004 {
        paint_mist_vignette(painter, screen_rect, mist_h_frac, mist_alpha, elapsed);
    }

    // Phase 2 & early Phase 3: glossy obsidian-crimson liquid streams splitting at bottom-center,
    // crawling simultaneously up the left and right edges, and racing inward to top-center.
    if let Some(stream) = eval_stream_envelope(elapsed, screen_rect.width(), screen_rect.height()) {
        paint_perimeter_stream(painter, screen_rect, true, &stream, elapsed);
        paint_perimeter_stream(painter, screen_rect, false, &stream, elapsed);
    }

    // Phase 3: top-center droplet formation & pulse aligned strictly to `work_center.x`.
    if let Some(droplet) = eval_droplet_envelope_ex(elapsed, morph_to_welcome) {
        paint_top_center_droplet(painter, screen_rect, work_center.x, &droplet);
    }

    // Phase 4 (first-run / replay Welcome Tour morph): Deep Drop locked to `work_center.x`
    // (2.65s-2.83s) followed by symmetrical center-outward liquid expansion into the 720x460 card
    // centered strictly at `work_center` (2.83s-3.15s).
    if morph_to_welcome && elapsed >= DEEP_DROP_START {
        let pose = eval_welcome_morph(screen_rect, work_center, elapsed);
        paint_welcome_morph(painter, work_center, &pose, elapsed);
    }
}

// ============================================================================
// Phase Envelopes & Easing Curves
// ============================================================================

fn ease_out_quad(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    1.0 - (1.0 - x) * (1.0 - x)
}

fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

fn ease_in_out_sine(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    0.5 * (1.0 - (PI * x).cos())
}

fn ease_in_out_cubic(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    if x < 0.5 {
        4.0 * x * x * x
    } else {
        1.0 - (-2.0 * x + 2.0).powi(3) * 0.5
    }
}

fn ease_out_quart(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    1.0 - (1.0 - x).powi(4)
}

fn ease_in_quad(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    x * x
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Returns `(height_fraction_of_screen, opacity)` for the overlapping Mist Vignette (`0.00s – 1.05s`).
/// Rises smoothly via `ease_out_quad` and begins condensing downward at `0.75s` while the bottom
/// liquid band is already forming (`0.80s+`).
fn eval_mist_envelope(elapsed: f32) -> (f32, f32) {
    if elapsed >= MIST_END + 0.10 {
        return (0.0, 0.0);
    }

    let h_frac = if elapsed <= 0.75 {
        lerp(0.0, 0.50, ease_out_quad(elapsed / 0.75))
    } else {
        let t = (elapsed - 0.75) / (MIST_END + 0.10 - 0.75);
        lerp(0.50, 0.0, ease_in_quad(t))
    };

    let fade_in = smoothstep(0.0, 0.16, elapsed);
    let fade_out = 1.0 - smoothstep(0.76, MIST_END + 0.08, elapsed);
    (h_frac, (fade_in * fade_out).clamp(0.0, 1.0))
}

#[derive(Debug, Clone, Copy)]
struct StreamEnvelope {
    tail_s: f32,
    head_s: f32,
    base_thickness: f32,
    alpha: f32,
}

/// Evaluates symmetric half-perimeter arc-length coordinates `[tail_s, head_s]` in `[0, W + H]`:
/// - `0`         : bottom-center `(W/2, H)`
/// - `W/2`       : bottom corner `(0, H)` / `(W, H)`
/// - `W/2 + H`   : top corner `(0, 0)` / `(W, 0)`
/// - `W + H`     : top-center `(W/2, 0)`
///
/// Uses single continuous `ease_in_out_sine` curves across the entire sweep (`0.80s -> 2.46s`)
/// with non-zero mid-velocity through every corner so the liquid never stalls between phases.
fn eval_stream_envelope(elapsed: f32, width: f32, height: f32) -> Option<StreamEnvelope> {
    if !(CRAWL_START..=2.48).contains(&elapsed) {
        return None;
    }

    let half_w = width * 0.5;
    let total_len = width + height;

    // Single uninterrupted continuous curve for the leading head (`0.80s -> 2.30s`):
    // sweeps from the condensing bottom band -> bottom corners -> up both sides -> top corners -> top-center.
    let head_t = ((elapsed - CRAWL_START) / (2.30 - CRAWL_START)).clamp(0.0, 1.0);
    let head_curve = lerp(head_t, ease_in_out_sine(head_t), 0.72);
    let head_s = lerp(half_w * 0.35, total_len, head_curve);

    // Single uninterrupted continuous curve for the draining tail (`0.96s -> 2.46s`):
    // holds gently at bottom-center while the band forms, then splits and trails smoothly into top-center.
    let tail_t = ((elapsed - 0.96) / (2.46 - 0.96)).clamp(0.0, 1.0);
    let tail_curve = ease_in_out_sine(tail_t);
    let tail_s = lerp(0.0, total_len, tail_curve);

    if head_s - tail_s <= 2.0 {
        return None;
    }

    let fade_in = smoothstep(CRAWL_START, 0.98, elapsed);
    let fade_out = 1.0 - smoothstep(2.30, 2.48, elapsed);
    let alpha = (fade_in * fade_out).clamp(0.0, 1.0);
    if alpha <= 0.004 {
        return None;
    }

    let base_thickness = lerp(
        7.0,
        8.6,
        smoothstep(CRAWL_START, 1.10, elapsed) * (1.0 - smoothstep(CONVERGE_START, 2.42, elapsed) * 0.22),
    );

    Some(StreamEnvelope {
        tail_s,
        head_s,
        base_thickness,
        alpha,
    })
}

#[derive(Debug, Clone, Copy)]
struct DropletEnvelope {
    alpha: f32,
    scale: f32,
    pulse_radius: f32,
    pulse_alpha: f32,
}

#[cfg(test)]
fn eval_droplet_envelope(elapsed: f32) -> Option<DropletEnvelope> {
    eval_droplet_envelope_ex(elapsed, false)
}

fn eval_droplet_envelope_ex(elapsed: f32, morph_to_welcome: bool) -> Option<DropletEnvelope> {
    if elapsed < 2.22 || elapsed >= TOTAL_DURATION_SECS {
        return None;
    }

    let form = ease_out_quart((elapsed - 2.22) / 0.14);
    // When morphing into the Welcome Tour, keep the perched droplet at full opacity up to `2.65s`
    // so it hands off seamlessly into the Deep Drop with zero blink.
    let fade = if morph_to_welcome {
        1.0
    } else {
        1.0 - ease_in_out_cubic((elapsed - 2.46) / (TOTAL_DURATION_SECS - 2.46))
    };
    let alpha = (form * fade).clamp(0.0, 1.0);

    // One crisp crimson pulse centered across `2.28s..2.58s`.
    let pulse_t = ((elapsed - 2.28) / 0.30).clamp(0.0, 1.0);
    let swell = (PI * ((elapsed - 2.26) / 0.20).clamp(0.0, 1.0)).sin();
    let scale = lerp(0.58, 1.0, form) + 0.14 * swell;

    let pulse_radius = lerp(14.0, 68.0, ease_out_quart(pulse_t));
    let pulse_alpha = if (2.28..=2.60).contains(&elapsed) {
        let p_in = smoothstep(0.0, 0.20, pulse_t);
        let p_out = 1.0 - ease_in_out_cubic(pulse_t);
        (p_in * p_out * 0.88).clamp(0.0, 1.0)
    } else {
        0.0
    };

    if alpha <= 0.004 && pulse_alpha <= 0.004 {
        return None;
    }

    Some(DropletEnvelope {
        alpha,
        scale,
        pulse_radius,
        pulse_alpha,
    })
}

#[derive(Debug, Clone, Copy)]
struct WelcomeMorphPose {
    is_deep_drop: bool,
    rect: egui::Rect,
    corner_radius: f32,
    liquid_alpha: f32,
    card_alpha: f32,
    ripple_amp: f32,
    micro_detach: f32,
}

/// Evaluates the strictly centered Startup-to-Welcome-Tour morph (`2.65s – 3.15s`):
/// - `2.65s – 2.83s`: Deep Drop straight down `screen_center.x` to `screen_center.y`
/// - `2.83s – 3.15s`: Symmetrical center-outward expansion via `Rect::from_center_size(screen_center, ...)`
///   from `(18, 18)` -> overshoot `(720 * 1.06, 460 * 1.06)` -> final `(720, 460)`.
fn eval_welcome_morph(
    screen_rect: egui::Rect,
    screen_center: egui::Pos2,
    elapsed: f32,
) -> WelcomeMorphPose {
    // 1. Deep Drop (`2.65s – 2.83s`): strictly locked to `screen_center.x`.
    if elapsed < DEEP_DROP_END {
        let t = ((elapsed - DEEP_DROP_START) / (DEEP_DROP_END - DEEP_DROP_START)).clamp(0.0, 1.0);
        let y_t = ease_in_quad(t);
        let start_y = screen_rect.top() + 21.0;
        let center_y = lerp(start_y, screen_center.y, y_t);
        let w = lerp(28.0, MORPH_START_SIZE, t);
        let h = if t < 0.82 {
            lerp(38.0, 52.0, t / 0.82)
        } else {
            lerp(52.0, MORPH_START_SIZE, (t - 0.82) / 0.18)
        };
        let rect = egui::Rect::from_center_size(
            egui::pos2(screen_center.x, center_y),
            egui::vec2(w, h),
        );
        return WelcomeMorphPose {
            is_deep_drop: true,
            rect,
            corner_radius: (w * 0.5).min(h * 0.5),
            liquid_alpha: 1.0,
            card_alpha: 0.0,
            ripple_amp: 0.0,
            micro_detach: 0.0,
        };
    }

    // 2. Symmetrical Center-Outward Liquid Morph (`2.83s – 3.15s`).
    let overshoot_size = egui::vec2(
        TOUR_WIDTH * MORPH_OVERSHOOT_FACTOR,
        TOUR_HEIGHT * MORPH_OVERSHOOT_FACTOR,
    );
    let final_size = egui::vec2(TOUR_WIDTH, TOUR_HEIGHT);

    if elapsed <= MORPH_OVERSHOOT_PEAK {
        let t = ((elapsed - DEEP_DROP_END) / (MORPH_OVERSHOOT_PEAK - DEEP_DROP_END)).clamp(0.0, 1.0);
        let e = ease_out_cubic(t);
        let current_size = egui::vec2(
            lerp(MORPH_START_SIZE, overshoot_size.x, e),
            lerp(MORPH_START_SIZE, overshoot_size.y, e),
        );
        let rect = egui::Rect::from_center_size(screen_center, current_size);
        let min_half = current_size.min_elem() * 0.5;
        let corner_radius = lerp(min_half, TOUR_CORNER_RADIUS, smoothstep(0.15, 0.90, t));
        let ripple_amp = 6.5 * (PI * t).sin().powf(0.8);
        let micro_detach = (PI * smoothstep(0.30, 1.0, t)).sin();
        let card_alpha = smoothstep(0.52, 1.0, t) * 0.55;

        return WelcomeMorphPose {
            is_deep_drop: false,
            rect,
            corner_radius,
            liquid_alpha: 1.0,
            card_alpha,
            ripple_amp,
            micro_detach,
        };
    }

    // Surface-tension condense from 1.06x overshoot back to exact 720x460 centered card.
    let t = ((elapsed - MORPH_OVERSHOOT_PEAK) / (MORPH_END - MORPH_OVERSHOOT_PEAK)).clamp(0.0, 1.0);
    let e = ease_out_cubic(t);
    let current_size = egui::vec2(
        lerp(overshoot_size.x, final_size.x, e),
        lerp(overshoot_size.y, final_size.y, e),
    );
    let rect = egui::Rect::from_center_size(screen_center, current_size);
    let ripple_amp = 6.5 * (1.0 - e).powi(2);
    let micro_detach = (1.0 - smoothstep(0.0, 0.55, t)).max(0.0);
    let card_alpha = lerp(0.55, 1.0, ease_out_quad(t));
    let liquid_alpha = (1.0 - ease_out_cubic(t)).clamp(0.0, 1.0);

    WelcomeMorphPose {
        is_deep_drop: false,
        rect,
        corner_radius: TOUR_CORNER_RADIUS,
        liquid_alpha,
        card_alpha,
        ripple_amp,
        micro_detach,
    }
}

fn paint_welcome_morph(
    painter: &egui::Painter,
    screen_center: egui::Pos2,
    pose: &WelcomeMorphPose,
    elapsed: f32,
) {
    if pose.is_deep_drop {
        paint_blood_drop(painter, pose.rect, 1.0);
        return;
    }

    // 1. Emerging Welcome Tour obsidian backdrop (matches live Welcome Tour card pixel-for-pixel).
    if pose.card_alpha > 0.01 {
        paint_tour_backdrop_with_alpha(
            painter,
            pose.rect.shrink(2.0),
            pose.corner_radius,
            pose.card_alpha,
        );
    }

    // 2. Symmetrical wave-modulated liquid ribbon radiating outward from `screen_center`.
    if pose.liquid_alpha > 0.01 {
        paint_symmetrical_liquid_card(painter, screen_center, pose, elapsed);
    }

    // 3. Symmetrical micro-droplets detaching radially from `screen_center` and snapping back in.
    if pose.micro_detach > 0.01 {
        paint_symmetrical_micro_droplets(painter, screen_center, pose);
    }
}

fn paint_symmetrical_liquid_card(
    painter: &egui::Painter,
    screen_center: egui::Pos2,
    pose: &WelcomeMorphPose,
    elapsed: f32,
) {
    let rect = pose.rect;
    let a = pose.liquid_alpha.clamp(0.0, 1.0);
    if a <= 0.005 || rect.width() < 4.0 || rect.height() < 4.0 {
        return;
    }

    let hw = rect.width() * 0.5;
    let hh = rect.height() * 0.5;
    let r = pose.corner_radius.min(hw).min(hh).max(1.0);
    let inner_hw = (hw - r).max(0.0);
    let inner_hh = (hh - r).max(0.0);
    let phase = elapsed * 16.0;

    // Sample rounded-rect perimeter symmetrically around `screen_center` by polar angle `theta`.
    let mut pts = Vec::with_capacity(MORPH_PERIMETER_SAMPLES);
    for i in 0..MORPH_PERIMETER_SAMPLES {
        let theta = TAU * (i as f32) / (MORPH_PERIMETER_SAMPLES as f32);
        let dir = egui::vec2(theta.cos(), theta.sin());

        // Exact ray intersection with a rounded rectangle centered at `screen_center`.
        let base_pt = ray_hit_centered_rounded_rect(screen_center, hw, hh, inner_hw, inner_hh, r, dir);

        // Even-symmetric harmonic wave modulation (`cos(4*theta)`, `cos(8*theta)`) so left/right
        // and top/bottom splash ripples radiate symmetrically from `screen_center`.
        let wave = ((4.0 * theta).cos() * 0.62 * phase.sin()
            + (8.0 * theta).cos() * 0.38 * (phase * 0.72 + 0.9).cos())
            * pose.ripple_amp;

        pts.push(base_pt + dir * wave);
    }

    // Soft outer crimson ambient glow halo around the wave-modulated perimeter.
    let glow_pad = 11.0;
    let glow_inner_a = (96.0 * a).round().clamp(0.0, 255.0) as u8;
    let glow_inner = egui::Color32::from_rgba_unmultiplied(220, 20, 46, glow_inner_a);
    let glow_outer = egui::Color32::from_rgba_unmultiplied(200, 16, 46, 0);

    let mut glow = Mesh::default();
    glow.vertices.reserve(MORPH_PERIMETER_SAMPLES * 2);
    glow.indices.reserve(MORPH_PERIMETER_SAMPLES * 6);
    for (i, &p) in pts.iter().enumerate() {
        let theta = TAU * (i as f32) / (MORPH_PERIMETER_SAMPLES as f32);
        let dir = egui::vec2(theta.cos(), theta.sin());
        glow.vertices.push(Vertex {
            pos: p,
            uv: egui::Pos2::ZERO,
            color: glow_inner,
        });
        glow.vertices.push(Vertex {
            pos: p + dir * glow_pad,
            uv: egui::Pos2::ZERO,
            color: glow_outer,
        });
    }
    let n = MORPH_PERIMETER_SAMPLES as u32;
    for i in 0..n {
        let next = (i + 1) % n;
        let a0 = i * 2;
        let a1 = i * 2 + 1;
        let b0 = next * 2;
        let b1 = next * 2 + 1;
        glow.indices.extend_from_slice(&[a0, b0, b1, a0, b1, a1]);
    }
    painter.add(egui::Shape::mesh(glow));

    // Obsidian-crimson liquid core fan from `screen_center` (fades out as solid Welcome card emerges).
    let core_weight = (a * (1.0 - pose.card_alpha * 0.85)).clamp(0.0, 1.0);
    if core_weight > 0.01 {
        let core_a = (242.0 * core_weight).round().clamp(0.0, 255.0) as u8;
        let center_col = egui::Color32::from_rgba_unmultiplied(10, 10, 13, core_a);
        let edge_col = egui::Color32::from_rgba_unmultiplied(64, 12, 24, core_a);

        let mut core = Mesh::default();
        core.vertices.reserve(MORPH_PERIMETER_SAMPLES + 1);
        core.indices.reserve(MORPH_PERIMETER_SAMPLES * 3);
        core.vertices.push(Vertex {
            pos: screen_center,
            uv: egui::Pos2::ZERO,
            color: center_col,
        });
        for &p in &pts {
            core.vertices.push(Vertex {
                pos: p,
                uv: egui::Pos2::ZERO,
                color: edge_col,
            });
        }
        for i in 0..n {
            let next = (i + 1) % n;
            core.indices.extend_from_slice(&[0, 1 + i, 1 + next]);
        }
        painter.add(egui::Shape::mesh(core));
    }

    // Crisp crimson liquid rim tracing the wave-modulated silhouette.
    let rim_a = (228.0 * a).round().clamp(0.0, 255.0) as u8;
    painter.add(egui::Shape::closed_line(
        pts,
        egui::Stroke::new(
            1.6,
            egui::Color32::from_rgba_unmultiplied(238, 34, 58, rim_a),
        ),
    ));
}

fn ray_hit_centered_rounded_rect(
    center: egui::Pos2,
    hw: f32,
    hh: f32,
    inner_hw: f32,
    inner_hh: f32,
    r: f32,
    dir: egui::Vec2,
) -> egui::Pos2 {
    let ax = dir.x.abs();
    let ay = dir.y.abs();
    let tx = if ax > 1e-5 { hw / ax } else { f32::MAX };
    let ty = if ay > 1e-5 { hh / ay } else { f32::MAX };
    let t_box = tx.min(ty);
    let mut lx = dir.x * t_box;
    let mut ly = dir.y * t_box;

    // Pull corners onto the circular arc of radius `r` around `(±inner_hw, ±inner_hh)`.
    if lx.abs() > inner_hw && ly.abs() > inner_hh && r > 0.5 {
        let cx = inner_hw.copysign(lx);
        let cy = inner_hh.copysign(ly);
        // Solve |(t * dir) - (cx, cy)|^2 = r^2 for the positive root `t`.
        let b = dir.x * cx + dir.y * cy;
        let c = cx * cx + cy * cy - r * r;
        let disc = (b * b - c).max(0.0);
        let t_arc = b + disc.sqrt();
        lx = dir.x * t_arc;
        ly = dir.y * t_arc;
    }

    egui::pos2(center.x + lx, center.y + ly)
}

fn paint_symmetrical_micro_droplets(
    painter: &egui::Painter,
    screen_center: egui::Pos2,
    pose: &WelcomeMorphPose,
) {
    let d = pose.micro_detach.clamp(0.0, 1.0);
    if d <= 0.01 {
        return;
    }

    let hw = pose.rect.width() * 0.5;
    let hh = pose.rect.height() * 0.5;
    let r = pose.corner_radius.min(hw).min(hh).max(1.0);
    let inner_hw = (hw - r).max(0.0);
    let inner_hh = (hh - r).max(0.0);

    // 8 symmetrical radial spray vectors around `screen_center` (cardinal + diagonal pairs).
    let angles = [
        0.0_f32,
        FRAC_PI_2 * 0.5,
        FRAC_PI_2,
        FRAC_PI_2 * 1.5,
        PI,
        PI + FRAC_PI_2 * 0.5,
        PI + FRAC_PI_2,
        PI + FRAC_PI_2 * 1.5,
    ];

    let alpha = smoothstep(0.0, 0.28, d);
    let core_a = (238.0 * alpha).round().clamp(0.0, 255.0) as u8;
    let rim_a = (224.0 * alpha).round().clamp(0.0, 255.0) as u8;

    for (idx, ang) in angles.iter().enumerate() {
        let dir = egui::vec2(ang.cos(), ang.sin());
        let edge_pt = ray_hit_centered_rounded_rect(screen_center, hw, hh, inner_hw, inner_hh, r, dir);
        let is_cardinal = idx % 2 == 0;
        let travel = if is_cardinal { 18.0 } else { 14.0 } * d;
        let bead_r = (if is_cardinal { 4.2 } else { 3.1 }) * (0.55 + 0.45 * d);
        let pos = edge_pt + dir * travel;

        // Subtle crimson surface-tension bridge while separating / pulling back in.
        if d < 0.72 {
            let bridge_a = ((1.0 - d / 0.72) * 125.0 * alpha).round().clamp(0.0, 255.0) as u8;
            painter.line_segment(
                [edge_pt - dir * 2.0, pos],
                egui::Stroke::new(
                    1.2,
                    egui::Color32::from_rgba_unmultiplied(230, 25, 46, bridge_a),
                ),
            );
        }

        painter.circle_filled(
            pos,
            bead_r + 3.0,
            egui::Color32::from_rgba_unmultiplied(220, 20, 46, (54.0 * alpha) as u8),
        );
        painter.circle(
            pos,
            bead_r,
            egui::Color32::from_rgba_unmultiplied(10, 10, 13, core_a),
            egui::Stroke::new(1.2, egui::Color32::from_rgba_unmultiplied(230, 25, 46, rim_a)),
        );
    }
}

// ============================================================================
// Procedural Mesh Painters
// ============================================================================

/// Phase 1: smooth vertex-colored lower-half obsidian + deep crimson mist vignette (zero banding).
fn paint_mist_vignette(
    painter: &egui::Painter,
    rect: egui::Rect,
    height_frac: f32,
    opacity: f32,
    elapsed: f32,
) {
    let w = rect.width();
    let h = rect.height();
    let base_mist_h = h * height_frac;

    let cols = MIST_COLS + 1;
    let rows = MIST_ROWS + 1;
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(cols * rows);
    mesh.indices.reserve(MIST_COLS * MIST_ROWS * 6);

    // Gentle crest undulation fades out as the mist condenses into the bottom band.
    let wave_amp = 16.0 * (1.0 - smoothstep(0.72, 1.05, elapsed));

    for row in 0..rows {
        let v = row as f32 / MIST_ROWS as f32; // 0 = upper mist crest, 1 = bottom bezel

        // Smooth nonlinear density ramp for natural atmospheric mist falloff.
        let density = v.powf(1.85);
        // Subtle crimson glow band in the upper-mid mist fading into pure obsidian (#0A0A0D) below.
        let crimson_band = (PI * v).sin().powf(1.4) * (1.0 - v * 0.45);

        for col in 0..cols {
            let u = col as f32 / MIST_COLS as f32;
            let edge_taper = (u * PI).sin();
            let crest_wave = ((u * PI * 3.0 + elapsed * 3.0).sin() * 0.68
                + (u * PI * 5.0 - elapsed * 1.9).sin() * 0.32)
                * wave_amp
                * edge_taper;

            // Vignette lifts slightly near left/right screen corners for depth.
            let corner_lift = ((u - 0.5).abs() * 2.0).powi(2) * base_mist_h * 0.14;
            let local_mist_h = (base_mist_h + crest_wave + corner_lift).max(2.0);

            let x = rect.left() + u * w;
            let y = rect.bottom() - local_mist_h * (1.0 - v);

            let edge_vignette = 1.0 + ((u - 0.5).abs() * 2.0).powi(2) * 0.22;
            let r = lerp(10.0, 185.0, crimson_band * 0.42).round().clamp(0.0, 255.0) as u8;
            let g = lerp(10.0, 16.0, crimson_band * 0.42).round().clamp(0.0, 255.0) as u8;
            let b = lerp(13.0, 44.0, crimson_band * 0.42).round().clamp(0.0, 255.0) as u8;

            // Peak ~215 alpha right at bottom edge; 0 at top crest -> zero hard edge or banding.
            let a = (density * 212.0 * edge_vignette * opacity)
                .round()
                .clamp(0.0, 232.0) as u8;

            mesh.vertices.push(Vertex {
                pos: egui::pos2(x, y),
                uv: egui::Pos2::ZERO,
                color: egui::Color32::from_rgba_unmultiplied(r, g, b, a),
            });
        }
    }

    for row in 0..MIST_ROWS {
        for col in 0..MIST_COLS {
            let r0 = (row * cols + col) as u32;
            let r1 = r0 + 1;
            let r2 = ((row + 1) * cols + col) as u32;
            let r3 = r2 + 1;
            mesh.indices.extend_from_slice(&[r0, r1, r3, r0, r3, r2]);
        }
    }

    painter.add(egui::Shape::mesh(mesh));
}

/// Samples a point and smooth inward normal along the symmetric half-perimeter path (`s ∈ [0, W + H]`),
/// smoothly rounding the two 90° monitor corners so the fluid ribbon wraps cleanly without spikes.
fn sample_half_perimeter(rect: egui::Rect, left_side: bool, s: f32) -> (egui::Pos2, egui::Vec2) {
    let w = rect.width();
    let h = rect.height();
    let half_w = w * 0.5;
    let total = w + h;
    let sc = s.clamp(0.0, total);
    let corner_blend = 22.0_f32.min(half_w * 0.25).min(h * 0.25);

    let (x_local, y_local, nx, ny) = if sc <= half_w {
        // Bottom half-edge: bottom-center -> bottom-left corner
        let d_corner = half_w - sc;
        let x = half_w - sc;
        let y = h;
        let (nx, ny) = if d_corner < corner_blend {
            let t = 1.0 - d_corner / corner_blend; // 0 -> 1 approaching corner
            let angle = t * (PI * 0.25);
            (angle.sin(), -angle.cos())
        } else {
            (0.0, -1.0)
        };
        (x, y, nx, ny)
    } else if sc <= half_w + h {
        // Left edge: bottom-left -> top-left corner
        let side_s = sc - half_w;
        let x = 0.0;
        let y = h - side_s;
        let (nx, ny) = if side_s < corner_blend {
            let t = side_s / corner_blend; // 0 at corner -> 1 away
            let angle = lerp(PI * 0.25, PI * 0.5, t);
            (angle.sin(), -angle.cos())
        } else if h - side_s < corner_blend {
            let t = 1.0 - (h - side_s) / corner_blend; // 0 -> 1 approaching top corner
            let angle = lerp(PI * 0.5, PI * 0.75, t);
            (angle.sin(), -angle.cos())
        } else {
            (1.0, 0.0)
        };
        (x, y, nx, ny)
    } else {
        // Top half-edge: top-left -> top-center
        let top_s = sc - (half_w + h);
        let x = top_s;
        let y = 0.0;
        let (nx, ny) = if top_s < corner_blend {
            let t = top_s / corner_blend;
            let angle = lerp(PI * 0.75, PI, t);
            (angle.sin(), -angle.cos())
        } else {
            (0.0, 1.0)
        };
        (x, y, nx, ny)
    };

    if left_side {
        (
            egui::pos2(rect.left() + x_local, rect.top() + y_local),
            egui::vec2(nx, ny),
        )
    } else {
        (
            egui::pos2(rect.right() - x_local, rect.top() + y_local),
            egui::vec2(-nx, ny),
        )
    }
}

/// Phase 2 & 3: renders one glossy obsidian-core + crimson-glow liquid stream along the bezel
/// with organic sine-wave inner-edge variation.
fn paint_perimeter_stream(
    painter: &egui::Painter,
    rect: egui::Rect,
    left_side: bool,
    stream: &StreamEnvelope,
    elapsed: f32,
) {
    let span = (stream.head_s - stream.tail_s).max(1.0);
    let count = STREAM_SAMPLES + 1;
    let mut mesh = Mesh::default();
    // 4 vertices per sample cross-section:
    //   0: bezel edge (obsidian core)
    //   1: inner core edge (obsidian + subtle crimson head warmth)
    //   2: crisp crimson rim (+1.8px)
    //   3: outer crimson ambient glow fade (+15px, alpha = 0)
    mesh.vertices.reserve(count * 4);
    mesh.indices.reserve(STREAM_SAMPLES * 3 * 6);

    let phase_offset = if left_side { 0.0 } else { 1.7 };

    for i in 0..count {
        let u = i as f32 / STREAM_SAMPLES as f32; // 0 = tail, 1 = leading head
        let s = lerp(stream.tail_s, stream.head_s, u);
        let (bezel_pos, normal) = sample_half_perimeter(rect, left_side, s);

        // Smooth fluid nose at leading head and tapering meniscus at draining tail.
        let tail_taper = if stream.tail_s <= 1.0 {
            1.0
        } else {
            smoothstep(0.0, 0.14, u)
        };
        let head_taper = (1.0 - smoothstep(0.88, 1.0, u)).sqrt().max(0.05);
        let taper = (tail_taper * head_taper).clamp(0.0, 1.0);

        // Subtle organic sine-wave fluid ripple driven by smooth continuous time phase (`elapsed * 4.5`).
        let ripple = ((s * 0.022 - elapsed * 4.5 + phase_offset).sin() * 1.9
            + (s * 0.048 + elapsed * 2.9 - phase_offset).sin() * 0.85)
            * taper;

        // Slightly fuller bead right behind the leading head tip.
        let head_swell = smoothstep(0.70, 0.92, u) * (1.0 - smoothstep(0.92, 1.0, u)) * 2.2;

        let core_w = ((stream.base_thickness + ripple + head_swell) * taper).max(0.8);
        let rim_w = core_w + 1.8 * taper;
        let glow_w = rim_w + (13.5 + 4.0 * smoothstep(0.65, 1.0, u)) * taper;

        let local_alpha = stream.alpha * tail_taper;
        let head_hot = smoothstep(0.74, 1.0, u);

        // 0: Bezel anchor — deep obsidian (#0A0A0D)
        let core_a = (244.0 * local_alpha).round().clamp(0.0, 255.0) as u8;
        let bezel_col = egui::Color32::from_rgba_unmultiplied(10, 10, 13, core_a);

        // 1: Inner core — dark obsidian warming slightly toward crimson near the leading head
        let c_r = lerp(12.0, 72.0, head_hot).round() as u8;
        let c_g = lerp(11.0, 12.0, head_hot).round() as u8;
        let c_b = lerp(16.0, 24.0, head_hot).round() as u8;
        let core_inner_col = egui::Color32::from_rgba_unmultiplied(c_r, c_g, c_b, core_a);

        // 2: Glossy crimson inner rim (#C8102E -> #E6192E at leading head)
        let r_r = lerp(200.0, 240.0, head_hot).round() as u8;
        let r_g = lerp(16.0, 32.0, head_hot).round() as u8;
        let r_b = lerp(46.0, 58.0, head_hot).round() as u8;
        let rim_a = (lerp(185.0, 238.0, head_hot) * local_alpha)
            .round()
            .clamp(0.0, 255.0) as u8;
        let rim_col = egui::Color32::from_rgba_unmultiplied(r_r, r_g, r_b, rim_a);

        // 3: Soft transparent outer glow falloff
        let glow_col = egui::Color32::from_rgba_unmultiplied(200, 16, 46, 0);

        mesh.vertices.push(Vertex {
            pos: bezel_pos,
            uv: egui::Pos2::ZERO,
            color: bezel_col,
        });
        mesh.vertices.push(Vertex {
            pos: bezel_pos + normal * core_w,
            uv: egui::Pos2::ZERO,
            color: core_inner_col,
        });
        mesh.vertices.push(Vertex {
            pos: bezel_pos + normal * rim_w,
            uv: egui::Pos2::ZERO,
            color: rim_col,
        });
        mesh.vertices.push(Vertex {
            pos: bezel_pos + normal * glow_w,
            uv: egui::Pos2::ZERO,
            color: glow_col,
        });
    }

    for i in 0..(STREAM_SAMPLES as u32) {
        let base0 = i * 4;
        let base1 = (i + 1) * 4;
        for strip in 0..3u32 {
            let a0 = base0 + strip;
            let b0 = base0 + strip + 1;
            let a1 = base1 + strip;
            let b1 = base1 + strip + 1;
            mesh.indices.extend_from_slice(&[a0, b0, b1, a0, b1, a1]);
        }
    }

    let _ = span;
    painter.add(egui::Shape::mesh(mesh));
}

/// Phase 3: perched obsidian-crimson droplet at the exact top-center bezel aligned to `center_x`.
fn paint_top_center_droplet(
    painter: &egui::Painter,
    rect: egui::Rect,
    center_x: f32,
    droplet: &DropletEnvelope,
) {
    let cx = center_x;
    let drop_w = 28.0 * droplet.scale;
    let drop_h = 38.0 * droplet.scale;
    // Anchor right at the top-center bezel where the launcher drop originates on Alt+Space.
    let drop_rect = egui::Rect::from_min_size(
        egui::pos2(cx - drop_w * 0.5, rect.top() + 2.0),
        egui::vec2(drop_w, drop_h),
    );
    let pulse_center = egui::pos2(cx, drop_rect.top() + drop_h * 0.52);

    // 1. Expanding radial crimson pulse halo (vertex-colored radial fan + ring, zero banding).
    if droplet.pulse_alpha > 0.004 {
        paint_crimson_pulse_halo(
            painter,
            pulse_center,
            droplet.pulse_radius,
            droplet.pulse_alpha,
        );
    }

    // 2. Compact top-edge meniscus bridge hugging the top bezel directly above the droplet.
    if droplet.alpha > 0.004 {
        let meniscus_w = 54.0 * droplet.scale;
        let meniscus_h = 5.5;
        let mut men = Mesh::default();
        let left_x = cx - meniscus_w * 0.5;
        let right_x = cx + meniscus_w * 0.5;
        let top_y = rect.top();
        let mid_a = (210.0 * droplet.alpha).round().clamp(0.0, 255.0) as u8;
        let edge_col = egui::Color32::from_rgba_unmultiplied(200, 16, 46, 0);
        let core_col = egui::Color32::from_rgba_unmultiplied(10, 10, 13, mid_a);
        let rim_col = egui::Color32::from_rgba_unmultiplied(
            230,
            25,
            46,
            (170.0 * droplet.alpha).round().clamp(0.0, 255.0) as u8,
        );

        men.vertices.push(Vertex {
            pos: egui::pos2(left_x, top_y),
            uv: egui::Pos2::ZERO,
            color: edge_col,
        });
        men.vertices.push(Vertex {
            pos: egui::pos2(cx, top_y),
            uv: egui::Pos2::ZERO,
            color: core_col,
        });
        men.vertices.push(Vertex {
            pos: egui::pos2(right_x, top_y),
            uv: egui::Pos2::ZERO,
            color: edge_col,
        });
        men.vertices.push(Vertex {
            pos: egui::pos2(cx, top_y + meniscus_h),
            uv: egui::Pos2::ZERO,
            color: rim_col,
        });
        men.indices.extend_from_slice(&[0, 1, 3, 1, 2, 3]);
        painter.add(egui::Shape::mesh(men));
    }

    // 3. Signature obsidian-core + crimson-rim liquid droplet/bead.
    if droplet.alpha > 0.004 {
        paint_blood_drop(painter, drop_rect, droplet.alpha);
    }
}

fn paint_crimson_pulse_halo(
    painter: &egui::Painter,
    center: egui::Pos2,
    radius: f32,
    alpha: f32,
) {
    let mut mesh = Mesh::default();
    let inner_r = (radius * 0.55).max(4.0);
    let peak_r = (radius * 0.78).max(inner_r + 2.0);
    let outer_r = radius.max(peak_r + 4.0);

    let center_a = (68.0 * alpha).round().clamp(0.0, 255.0) as u8;
    let peak_a = (135.0 * alpha).round().clamp(0.0, 255.0) as u8;

    let center_idx = mesh.vertices.len() as u32;
    mesh.vertices.push(Vertex {
        pos: center,
        uv: egui::Pos2::ZERO,
        color: egui::Color32::from_rgba_unmultiplied(230, 25, 46, center_a),
    });

    let ring0 = mesh.vertices.len() as u32;
    for i in 0..PULSE_SEGMENTS {
        let a = TAU * (i as f32) / (PULSE_SEGMENTS as f32);
        let dir = egui::vec2(a.cos(), a.sin());
        mesh.vertices.push(Vertex {
            pos: center + dir * inner_r,
            uv: egui::Pos2::ZERO,
            color: egui::Color32::from_rgba_unmultiplied(200, 16, 46, (center_a / 2).max(1)),
        });
    }

    let ring1 = mesh.vertices.len() as u32;
    for i in 0..PULSE_SEGMENTS {
        let a = TAU * (i as f32) / (PULSE_SEGMENTS as f32);
        let dir = egui::vec2(a.cos(), a.sin());
        mesh.vertices.push(Vertex {
            pos: center + dir * peak_r,
            uv: egui::Pos2::ZERO,
            color: egui::Color32::from_rgba_unmultiplied(230, 25, 46, peak_a),
        });
    }

    let ring2 = mesh.vertices.len() as u32;
    for i in 0..PULSE_SEGMENTS {
        let a = TAU * (i as f32) / (PULSE_SEGMENTS as f32);
        let dir = egui::vec2(a.cos(), a.sin());
        mesh.vertices.push(Vertex {
            pos: center + dir * outer_r,
            uv: egui::Pos2::ZERO,
            color: egui::Color32::from_rgba_unmultiplied(200, 16, 46, 0),
        });
    }

    let n = PULSE_SEGMENTS as u32;
    for i in 0..n {
        let next = (i + 1) % n;
        mesh.indices
            .extend_from_slice(&[center_idx, ring0 + i, ring0 + next]);

        let a0 = ring0 + i;
        let a1 = ring0 + next;
        let b0 = ring1 + i;
        let b1 = ring1 + next;
        mesh.indices.extend_from_slice(&[a0, b0, b1, a0, b1, a1]);

        let c0 = ring2 + i;
        let c1 = ring2 + next;
        mesh.indices.extend_from_slice(&[b0, c0, c1, b0, c1, b1]);
    }

    painter.add(egui::Shape::mesh(mesh));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easing_curves_are_bounded_and_monotonic() {
        assert!((ease_in_out_cubic(0.0) - 0.0).abs() < 1e-5);
        assert!((ease_in_out_cubic(0.5) - 0.5).abs() < 1e-5);
        assert!((ease_in_out_cubic(1.0) - 1.0).abs() < 1e-5);

        assert!((ease_out_quart(0.0) - 0.0).abs() < 1e-5);
        assert!(ease_out_quart(0.5) > 0.9);
        assert!((ease_out_quart(1.0) - 1.0).abs() < 1e-5);

        let mut prev = 0.0;
        for step in 1..=20 {
            let t = step as f32 / 20.0;
            let cur = ease_in_out_cubic(t);
            assert!(cur >= prev);
            prev = cur;
        }
    }

    #[test]
    fn choreography_phases_transition_continuously_without_stalls() {
        // Mist rises smoothly via ease_out_quad to ~50% height by 0.75s, then condenses while
        // the bottom liquid band is already forming at 0.80s (overlapping crossfade).
        let (h_peak, a_peak) = eval_mist_envelope(0.75);
        assert!((h_peak - 0.50).abs() < 0.02);
        assert!(a_peak > 0.95);

        let (h_overlap, a_overlap) = eval_mist_envelope(0.90);
        assert!(h_overlap < h_peak && a_overlap > 0.2);
        assert!(eval_stream_envelope(0.90, 1920.0, 1080.0).is_some());

        // Continuous non-stalling momentum check across the entire stream crawl (0.85s..2.25s):
        // verify head_s advances strictly and smoothly on every 50ms slice (zero mid-flight stalls).
        let w = 1920.0;
        let h = 1080.0;
        let mut prev_head = 0.0_f32;
        for step in 0..28 {
            let t = 0.85 + step as f32 * 0.05;
            let env = eval_stream_envelope(t, w, h).expect("stream active during sweep");
            let delta = env.head_s - prev_head;
            if step > 0 {
                assert!(
                    delta > 25.0,
                    "stream stalled at t={t:.2}s (delta={delta:.2}px)"
                );
            }
            prev_head = env.head_s;
        }
        let top_hit = eval_stream_envelope(2.30, w, h).expect("stream colliding at top-center");
        assert!((top_hit.head_s - (w + h)).abs() < 1.0);

        // Droplet perches, pulses once, and fades out completely by TOTAL_DURATION_SECS (2.65s).
        let pulse = eval_droplet_envelope(2.38).expect("droplet perched & pulsing");
        assert!(pulse.alpha > 0.8);
        assert!(pulse.pulse_alpha > 0.2);

        assert!(eval_droplet_envelope(TOTAL_DURATION_SECS).is_none());
        assert!(eval_stream_envelope(TOTAL_DURATION_SECS, w, h).is_none());
    }

    #[test]
    fn symmetric_half_perimeters_meet_at_exact_bottom_and_top_center() {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0));
        let total = rect.width() + rect.height();

        let (lb, _) = sample_half_perimeter(rect, true, 0.0);
        let (rb, _) = sample_half_perimeter(rect, false, 0.0);
        assert!((lb.x - 960.0).abs() < 0.01 && (lb.y - 1080.0).abs() < 0.01);
        assert!((rb.x - 960.0).abs() < 0.01 && (rb.y - 1080.0).abs() < 0.01);

        let (lt, _) = sample_half_perimeter(rect, true, total);
        let (rt, _) = sample_half_perimeter(rect, false, total);
        assert!((lt.x - 960.0).abs() < 0.01 && lt.y.abs() < 0.01);
        assert!((rt.x - 960.0).abs() < 0.01 && rt.y.abs() < 0.01);
    }

    #[test]
    fn welcome_morph_locks_drop_to_center_x_and_expands_symmetrically_to_720x460() {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0));
        let center = screen.center();

        // Deep Drop (2.65s..2.83s): X strictly locked to screen_center.x while falling to center.y.
        for step in 0..=6 {
            let t = lerp(DEEP_DROP_START, DEEP_DROP_END - 0.005, step as f32 / 6.0);
            let pose = eval_welcome_morph(screen, center, t);
            assert!(pose.is_deep_drop);
            assert!((pose.rect.center().x - center.x).abs() < 1e-3);
            assert!(pose.rect.center().y <= center.y + 1e-3);
        }

        // Peak Overshoot (3.01s): centered exactly at screen_center with 1.06x card dimensions.
        let peak = eval_welcome_morph(screen, center, MORPH_OVERSHOOT_PEAK);
        assert!(!peak.is_deep_drop);
        assert!((peak.rect.center().x - center.x).abs() < 1e-3);
        assert!((peak.rect.center().y - center.y).abs() < 1e-3);
        assert!((peak.rect.width() - TOUR_WIDTH * MORPH_OVERSHOOT_FACTOR).abs() < 0.5);
        assert!((peak.rect.height() - TOUR_HEIGHT * MORPH_OVERSHOOT_FACTOR).abs() < 0.5);

        // Final Settled (3.15s): centered exactly at screen_center with exact 720x460 dimensions.
        let settled = eval_welcome_morph(screen, center, MORPH_END);
        assert!(!settled.is_deep_drop);
        assert!((settled.rect.center().x - center.x).abs() < 1e-3);
        assert!((settled.rect.center().y - center.y).abs() < 1e-3);
        assert!((settled.rect.width() - TOUR_WIDTH).abs() < 0.01);
        assert!((settled.rect.height() - TOUR_HEIGHT).abs() < 0.01);
        assert_eq!(settled.card_alpha, 1.0);
        assert_eq!(settled.liquid_alpha, 0.0);
        assert_eq!(settled.micro_detach, 0.0);
    }
}
