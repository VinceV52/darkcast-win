use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleDC, CreatePen, CreateSolidBrush, DT_LEFT, DT_SINGLELINE,
    DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetDC, HBITMAP, HBRUSH,
    HDC, HGDIOBJ, InvalidateRect, PAINTSTRUCT, PS_SOLID, ReleaseDC, RoundRect, SRCCOPY,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetCursorPos,
    GetMessageW, GetWindowLongPtrW, HWND_TOPMOST, IDC_CROSS, LoadCursorW, MSG, PostQuitMessage,
    RegisterClassW, SW_SHOW, SWP_NOMOVE, SWP_NOSIZE, SetCursor, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, WM_DESTROY, WM_ERASEBKGND,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN, WM_SETCURSOR, WNDCLASSW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::w;

use crate::config::{ColorFormat, ColorPickerConfig};
use crate::modules::{
    LauncherModule, ModuleAction, ModuleDescriptor, ModuleResult, ModuleResultKind,
};
use crate::overlay::{
    CapturedDesktop, ModuleHotkeyHandle, ModuleHotkeyRuntime, capture_virtual_desktop,
    create_dib_from_bgra, create_ui_font, lparam_xy, try_acquire_overlay,
};
use crate::win32;

const HOTKEY_ID_COLOR_PICKER: i32 = 302;

// 9x9 magnifying loupe grid (each desktop pixel drawn as 14x14 px).
const LOUPE_GRID: i32 = 9;
const LOUPE_HALF: i32 = LOUPE_GRID / 2; // 4
const LOUPE_CELL: i32 = 14;
const LOUPE_SIZE: i32 = LOUPE_GRID * LOUPE_CELL; // 126 px

struct ColorPickerHostState {
    config: ColorPickerConfig,
    active_hotkey: Option<ModuleHotkeyHandle>,
}

static HOST_STATE: OnceLock<Mutex<ColorPickerHostState>> = OnceLock::new();

fn host_mutex() -> &'static Mutex<ColorPickerHostState> {
    HOST_STATE.get_or_init(|| {
        Mutex::new(ColorPickerHostState {
            config: ColorPickerConfig::default(),
            active_hotkey: None,
        })
    })
}

pub fn configure_host(config: ColorPickerConfig) {
    if let Ok(mut guard) = host_mutex().lock() {
        guard.config = config;
    }
}

pub fn update_live_config(
    new_config: ColorPickerConfig,
    rebind_hotkey: bool,
) -> Result<(), String> {
    let active = {
        let Ok(mut guard) = host_mutex().lock() else {
            return Err("color_picker host lock poisoned".to_string());
        };
        guard.config = new_config.clone();
        guard.active_hotkey.clone()
    };

    if rebind_hotkey && let Some(handle) = active {
        return handle.update_hotkey(new_config.hotkey);
    }
    Ok(())
}

fn current_config() -> ColorPickerConfig {
    host_mutex()
        .lock()
        .map(|g| g.config.clone())
        .unwrap_or_default()
}

fn on_hotkey_pressed() {
    trigger_pick(0);
}

/// Pluggable Color Picker module (`default_enabled: false`, zero RAM & zero hotkeys when off).
pub struct ColorPickerModule {
    runtime: Option<ModuleHotkeyRuntime>,
}

impl ColorPickerModule {
    pub const DESCRIPTOR: ModuleDescriptor = ModuleDescriptor {
        id: "color_picker",
        name: "Color Picker",
        description: "Sample any pixel color on screen with a magnifying loupe",
        slash_command: Some("color"),
        default_enabled: false,
        immediate_slash: true,
        constructor: Self::build,
    };

    pub fn new() -> Self {
        Self { runtime: None }
    }

    fn build() -> Box<dyn LauncherModule> {
        Box::new(Self::new())
    }
}

impl Drop for ColorPickerModule {
    fn drop(&mut self) {
        self.on_disable();
    }
}

impl LauncherModule for ColorPickerModule {
    fn on_enable(&mut self) {
        if self.runtime.is_none() {
            let cfg = current_config();
            let (rt, handle) = ModuleHotkeyRuntime::start(
                "darkcast-colorpicker-hotkey",
                HOTKEY_ID_COLOR_PICKER,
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
    }

    fn query(&self, _input: &str, is_slash_mode: bool) -> Vec<ModuleResult> {
        if !is_slash_mode {
            return Vec::new();
        }
        let cfg = current_config();
        vec![ModuleResult {
            module_id: Self::DESCRIPTOR.id,
            action_id: "capture".to_string(),
            title: "Pick Screen Color".to_string(),
            subtitle: format!(
                "Inspect pixels with 9×9 loupe · Copies {} value to clipboard",
                cfg.format.label()
            ),
            badge: "Color".to_string(),
            kind: ModuleResultKind::Standard,
            preview: None,
            score: 100_000,
        }]
    }

    fn execute(&mut self, action_id: &str) -> ModuleAction {
        if action_id == "capture" {
            // Wait ~120ms so Darkcast finishes hiding before freezing the screen.
            trigger_pick(120);
            ModuleAction::Hide
        } else {
            ModuleAction::None
        }
    }
}

/// Formats an `(r, g, b)` pixel triple as HEX (`#C8102E`), RGB (`rgb(200, 16, 46)`), or HSL.
pub fn format_color(r: u8, g: u8, b: u8, format: ColorFormat) -> String {
    match format {
        ColorFormat::Hex => format!("#{r:02X}{g:02X}{b:02X}"),
        ColorFormat::Rgb => format!("rgb({r}, {g}, {b})"),
        ColorFormat::Hsl => {
            let (h, s, l) = rgb_to_hsl(r, g, b);
            format!("hsl({h}, {s}%, {l}%)")
        }
    }
}

fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (u16, u8, u8) {
    let rf = f32::from(r) / 255.0;
    let gf = f32::from(g) / 255.0;
    let bf = f32::from(b) / 255.0;

    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;
    let l = (max + min) * 0.5;

    let (h, s) = if delta <= 1e-6 {
        (0.0, 0.0)
    } else {
        let s = delta / (1.0 - (2.0 * l - 1.0).abs());
        let mut h = if (max - rf).abs() <= 1e-6 {
            ((gf - bf) / delta) % 6.0
        } else if (max - gf).abs() <= 1e-6 {
            ((bf - rf) / delta) + 2.0
        } else {
            ((rf - gf) / delta) + 4.0
        };
        h *= 60.0;
        if h < 0.0 {
            h += 360.0;
        }
        (h, s)
    };

    let h_deg = (h.round() as i32).rem_euclid(360) as u16;
    let s_pct = (s * 100.0).round().clamp(0.0, 100.0) as u8;
    let l_pct = (l * 100.0).round().clamp(0.0, 100.0) as u8;
    (h_deg, s_pct, l_pct)
}

fn rgb_to_colorref(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16))
}

/// Spawns a transient thread for freeze-frame color picking with a magnifying loupe.
pub fn trigger_pick(delay_ms: u64) {
    let Some(guard) = try_acquire_overlay() else {
        return;
    };

    let cfg = current_config();
    let _ = thread::Builder::new()
        .name("darkcast-color-picker".to_string())
        .spawn(move || {
            let _overlay_guard = guard;
            if delay_ms > 0 {
                thread::sleep(Duration::from_millis(delay_ms));
            }
            run_color_picker_flow(&cfg);
        });
}

fn run_color_picker_flow(config: &ColorPickerConfig) {
    let Some(desktop) = capture_virtual_desktop() else {
        return;
    };

    let picked = run_loupe_overlay(&desktop, config.format);
    drop(desktop);

    if let Some((r, g, b)) = picked {
        let formatted = format_color(r, g, b, config.format);
        let _ = win32::set_clipboard_text(&formatted);
    }
}

struct LoupeOverlayState<'a> {
    desktop: &'a CapturedDesktop,
    format: ColorFormat,
    width: i32,
    height: i32,
    orig_dc: HDC,
    orig_bmp: HBITMAP,
    orig_old: HGDIOBJ,
    back_dc: HDC,
    back_bmp: HBITMAP,
    back_old: HGDIOBJ,
    obsidian_brush: HBRUSH,
    grid_brush: HBRUSH,
    crimson_brush: HBRUSH,
    white_brush: HBRUSH,
    crimson_pen: HGDIOBJ,
    mono_font: HGDIOBJ,
    cur_x: i32,
    cur_y: i32,
    result: Option<(u8, u8, u8)>,
}

impl Drop for LoupeOverlayState<'_> {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.orig_dc, self.orig_old);
            SelectObject(self.back_dc, self.back_old);
            let _ = DeleteObject(HGDIOBJ(self.orig_bmp.0));
            let _ = DeleteObject(HGDIOBJ(self.back_bmp.0));
            let _ = DeleteDC(self.orig_dc);
            let _ = DeleteDC(self.back_dc);
            let _ = DeleteObject(HGDIOBJ(self.obsidian_brush.0));
            let _ = DeleteObject(HGDIOBJ(self.grid_brush.0));
            let _ = DeleteObject(HGDIOBJ(self.crimson_brush.0));
            let _ = DeleteObject(HGDIOBJ(self.white_brush.0));
            let _ = DeleteObject(self.crimson_pen);
            let _ = DeleteObject(self.mono_font);
        }
    }
}

fn run_loupe_overlay(desktop: &CapturedDesktop, format: ColorFormat) -> Option<(u8, u8, u8)> {
    unsafe {
        let Ok(hmodule) = GetModuleHandleW(None) else {
            return None;
        };

        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }

        let orig_dc = CreateCompatibleDC(Some(screen_dc));
        let back_dc = CreateCompatibleDC(Some(screen_dc));
        let orig_bmp =
            create_dib_from_bgra(screen_dc, desktop.width, desktop.height, &desktop.bgra, None);
        let back_bmp =
            create_dib_from_bgra(screen_dc, desktop.width, desktop.height, &desktop.bgra, None);
        ReleaseDC(None, screen_dc);

        let (Some(orig_bmp), Some(back_bmp)) = (orig_bmp, back_bmp) else {
            if !orig_dc.is_invalid() {
                let _ = DeleteDC(orig_dc);
            }
            if !back_dc.is_invalid() {
                let _ = DeleteDC(back_dc);
            }
            return None;
        };

        let orig_old = SelectObject(orig_dc, HGDIOBJ(orig_bmp.0));
        let back_old = SelectObject(back_dc, HGDIOBJ(back_bmp.0));

        let crimson = COLORREF(0x003C_14DC);
        let obsidian = COLORREF(0x0018_1212);
        let grid_col = COLORREF(0x0026_2222);
        let white_col = COLORREF(0x00FF_FFFF);

        let obsidian_brush = CreateSolidBrush(obsidian);
        let grid_brush = CreateSolidBrush(grid_col);
        let crimson_brush = CreateSolidBrush(crimson);
        let white_brush = CreateSolidBrush(white_col);
        let crimson_pen = HGDIOBJ(CreatePen(PS_SOLID, 1, crimson).0);
        let mono_font = create_ui_font(-14, 600, w!("Consolas"));

        let mut pt = POINT::default();
        let (init_x, init_y) = if GetCursorPos(&mut pt).is_ok() {
            (
                (pt.x - desktop.vx).clamp(0, desktop.width as i32 - 1),
                (pt.y - desktop.vy).clamp(0, desktop.height as i32 - 1),
            )
        } else {
            (desktop.width as i32 / 2, desktop.height as i32 / 2)
        };

        let class_name = w!("DarkcastColorPickerOverlayClass");
        let wnd_class = WNDCLASSW {
            lpfnWndProc: Some(loupe_wnd_proc),
            hInstance: hmodule.into(),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wnd_class);

        let state = Box::new(LoupeOverlayState {
            desktop,
            format,
            width: desktop.width as i32,
            height: desktop.height as i32,
            orig_dc,
            orig_bmp,
            orig_old,
            back_dc,
            back_bmp,
            back_old,
            obsidian_brush,
            grid_brush,
            crimson_brush,
            white_brush,
            crimson_pen,
            mono_font,
            cur_x: init_x,
            cur_y: init_y,
            result: None,
        });

        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class_name,
            w!("Darkcast Color Picker"),
            WS_POPUP | WS_VISIBLE,
            desktop.vx,
            desktop.vy,
            desktop.width as i32,
            desktop.height as i32,
            None,
            None,
            Some(hmodule.into()),
            None,
        ) else {
            return None;
        };

        let state_ptr = Box::into_raw(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            desktop.vx,
            desktop.vy,
            desktop.width as i32,
            desktop.height as i32,
            SWP_NOMOVE | SWP_NOSIZE,
        );
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        let _ = InvalidateRect(Some(hwnd), None, false);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let owned_state = Box::from_raw(state_ptr);
        owned_state.result
    }
}

unsafe fn paint_loupe_overlay(hwnd: HWND, state: &LoupeOverlayState<'_>) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let paint_dc = BeginPaint(hwnd, &mut ps);
        if paint_dc.is_invalid() {
            return;
        }

        // 1. Copy crisp full-brightness frozen desktop into backbuffer.
        let _ = BitBlt(
            state.back_dc,
            0,
            0,
            state.width,
            state.height,
            Some(state.orig_dc),
            0,
            0,
            SRCCOPY,
        );

        // 2. Compute loupe + Neo-Glass swatch pill position near cursor (flipping near edges).
        let (r, g, b) = state.desktop.pixel_rgb(state.cur_x, state.cur_y);
        let label = format_color(r, g, b, state.format);

        let pad = 6;
        let frame_w = LOUPE_SIZE + pad * 2;
        let pill_w = ((label.chars().count() as i32) * 8 + 44).max(frame_w);
        let pill_h = 30;
        let gap = 6;
        let total_w = pill_w;
        let total_h = frame_w + gap + pill_h;

        let mut ox = state.cur_x + 22;
        let mut oy = state.cur_y + 22;
        if ox + total_w + 10 > state.width {
            ox = (state.cur_x - total_w - 22).max(10);
        }
        if oy + total_h + 10 > state.height {
            oy = (state.cur_y - total_h - 22).max(10);
        }

        // Outer obsidian card with 1px crimson border for the 9x9 loupe.
        let old_brush = SelectObject(state.back_dc, HGDIOBJ(state.obsidian_brush.0));
        let old_pen = SelectObject(state.back_dc, state.crimson_pen);
        let _ = RoundRect(state.back_dc, ox, oy, ox + frame_w, oy + frame_w, 12, 12);

        let gx0 = ox + pad;
        let gy0 = oy + pad;

        // Fill 9x9 pixel cells with sampled RGB colors.
        for dy in -LOUPE_HALF..=LOUPE_HALF {
            for dx in -LOUPE_HALF..=LOUPE_HALF {
                let (pr, pg, pb) = state.desktop.pixel_rgb(state.cur_x + dx, state.cur_y + dy);
                let cell_brush = CreateSolidBrush(rgb_to_colorref(pr, pg, pb));
                let cx = gx0 + (dx + LOUPE_HALF) * LOUPE_CELL;
                let cy = gy0 + (dy + LOUPE_HALF) * LOUPE_CELL;
                let cell_rc = RECT {
                    left: cx,
                    top: cy,
                    right: cx + LOUPE_CELL - 1,
                    bottom: cy + LOUPE_CELL - 1,
                };
                FillRect(state.back_dc, &cell_rc, cell_brush);
                let _ = DeleteObject(HGDIOBJ(cell_brush.0));
            }
        }

        // Crisp 1px outer frame around grid.
        let grid_top = RECT {
            left: gx0 - 1,
            top: gy0 - 1,
            right: gx0 + LOUPE_SIZE,
            bottom: gy0,
        };
        let grid_bot = RECT {
            left: gx0 - 1,
            top: gy0 + LOUPE_SIZE - 1,
            right: gx0 + LOUPE_SIZE,
            bottom: gy0 + LOUPE_SIZE,
        };
        FillRect(state.back_dc, &grid_top, state.grid_brush);
        FillRect(state.back_dc, &grid_bot, state.grid_brush);

        // Highlight exact center pixel (4, 4) with a bold crimson + white crosshair box.
        let cx = gx0 + LOUPE_HALF * LOUPE_CELL;
        let cy = gy0 + LOUPE_HALF * LOUPE_CELL;
        draw_rect_border(state.back_dc, cx - 2, cy - 2, LOUPE_CELL + 3, LOUPE_CELL + 3, 2, state.crimson_brush);
        draw_rect_border(state.back_dc, cx, cy, LOUPE_CELL - 1, LOUPE_CELL - 1, 1, state.white_brush);

        // 3. Compact Neo-Glass pill below the loupe showing color swatch + formatted value.
        let py = oy + frame_w + gap;
        let _ = RoundRect(state.back_dc, ox, py, ox + pill_w, py + pill_h, 10, 10);

        let sw_x = ox + 8;
        let sw_y = py + (pill_h - 16) / 2;
        let swatch_brush = CreateSolidBrush(rgb_to_colorref(r, g, b));
        let swatch_rc = RECT {
            left: sw_x,
            top: sw_y,
            right: sw_x + 16,
            bottom: sw_y + 16,
        };
        FillRect(state.back_dc, &swatch_rc, swatch_brush);
        let _ = DeleteObject(HGDIOBJ(swatch_brush.0));
        draw_rect_border(state.back_dc, sw_x - 1, sw_y - 1, 18, 18, 1, state.white_brush);

        let old_font = SelectObject(state.back_dc, state.mono_font);
        SetBkMode(state.back_dc, TRANSPARENT);
        SetTextColor(state.back_dc, COLORREF(0x00F8_F5F5));
        let mut wide: Vec<u16> = label.encode_utf16().collect();
        let mut text_rc = RECT {
            left: sw_x + 24,
            top: py,
            right: ox + pill_w - 8,
            bottom: py + pill_h,
        };
        let _ = DrawTextW(
            state.back_dc,
            &mut wide,
            &mut text_rc,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );

        SelectObject(state.back_dc, old_font);
        SelectObject(state.back_dc, old_pen);
        SelectObject(state.back_dc, old_brush);

        // 4. Atomic single blit to screen.
        let _ = BitBlt(
            paint_dc,
            0,
            0,
            state.width,
            state.height,
            Some(state.back_dc),
            0,
            0,
            SRCCOPY,
        );

        let _ = EndPaint(hwnd, &ps);
    }
}

unsafe fn draw_rect_border(dc: HDC, x: i32, y: i32, w: i32, h: i32, t: i32, brush: HBRUSH) {
    unsafe {
        let top = RECT { left: x, top: y, right: x + w, bottom: y + t };
        let bottom = RECT { left: x, top: y + h - t, right: x + w, bottom: y + h };
        let left = RECT { left: x, top: y, right: x + t, bottom: y + h };
        let right = RECT { left: x + w - t, top: y, right: x + w, bottom: y + h };
        FillRect(dc, &top, brush);
        FillRect(dc, &bottom, brush);
        FillRect(dc, &left, brush);
        FillRect(dc, &right, brush);
    }
}

unsafe extern "system" fn loupe_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut LoupeOverlayState<'_> };
    if !state_ptr.is_null() {
        let state = unsafe { &mut *state_ptr };
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_SETCURSOR => {
                unsafe {
                    if let Ok(cross) = LoadCursorW(None, IDC_CROSS) {
                        SetCursor(Some(cross));
                    }
                }
                return LRESULT(1);
            }
            WM_MOUSEMOVE => {
                let (x, y) = lparam_xy(lparam);
                state.cur_x = x;
                state.cur_y = y;
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                let (x, y) = lparam_xy(lparam);
                state.cur_x = x;
                state.cur_y = y;
                state.result = Some(state.desktop.pixel_rgb(x, y));
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            }
            WM_RBUTTONDOWN => {
                state.result = None;
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                if wparam.0 as u16 == VK_ESCAPE.0 {
                    state.result = None;
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    return LRESULT(0);
                }
            }
            WM_PAINT => {
                unsafe {
                    paint_loupe_overlay(hwnd, state);
                }
                return LRESULT(0);
            }
            WM_DESTROY => {
                unsafe {
                    PostQuitMessage(0);
                }
                return LRESULT(0);
            }
            _ => {}
        }
    }

    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{CommandRoute, CommandRouter};
    use crate::config::Config;
    use crate::modules::ModuleRegistry;

    #[test]
    fn formats_hex_rgb_and_hsl_accurately() {
        assert_eq!(format_color(200, 16, 46, ColorFormat::Hex), "#C8102E");
        assert_eq!(
            format_color(200, 16, 46, ColorFormat::Rgb),
            "rgb(200, 16, 46)"
        );
        assert_eq!(
            format_color(200, 16, 46, ColorFormat::Hsl),
            "hsl(350, 85%, 42%)"
        );
        assert_eq!(format_color(0, 0, 0, ColorFormat::Hsl), "hsl(0, 0%, 0%)");
        assert_eq!(
            format_color(255, 255, 255, ColorFormat::Hsl),
            "hsl(0, 0%, 100%)"
        );
        assert_eq!(
            format_color(0, 255, 0, ColorFormat::Hsl),
            "hsl(120, 100%, 50%)"
        );
    }

    #[test]
    fn color_picker_is_disabled_by_default_and_hidden_from_commands() {
        let cfg = Config::default();
        let mut reg = ModuleRegistry::new();
        reg.register(ColorPickerModule::DESCRIPTOR, &cfg);

        assert!(!reg.is_enabled("color_picker"));
        assert!(reg.query_slash("color", "").is_none());

        let mut router = CommandRouter::new();
        let CommandRoute::Picker(items) = router.route("/", &reg) else {
            panic!("bare `/` should return Picker");
        };
        assert!(!items.iter().any(|c| c.slash == "/color"));
    }
}
