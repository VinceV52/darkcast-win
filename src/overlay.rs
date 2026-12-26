use std::ffi::c_void;
use std::mem::size_of;
use std::ptr::{copy_nonoverlapping, null_mut};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CAPTUREBLT, CreateCompatibleDC,
    CreateDIBSection, CreateFontW, CreatePen, CreateSolidBrush, DIB_RGB_COLORS, DT_CENTER,
    DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint, FONT_CHARSET,
    FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FONT_QUALITY, FillRect, GetDC, HBITMAP, HBRUSH,
    HDC, HGDIOBJ, InvalidateRect, PAINTSTRUCT, PS_SOLID, ReleaseDC, RoundRect, SRCCOPY,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, ReleaseCapture, SetCapture, SetFocus, UnregisterHotKey, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, HWND_MESSAGE, HWND_TOPMOST, IDC_CROSS, LoadCursorW, MSG,
    PostMessageW, PostQuitMessage, RegisterClassW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_SHOW, SWP_NOMOVE, SWP_NOSIZE, SetCursor,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CAPTURECHANGED, WM_DESTROY, WM_ERASEBKGND, WM_HOTKEY,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN,
    WM_SETCURSOR, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use crate::config::HotkeySpec;
use crate::win32;

const WM_SHUTDOWN_MODULE_HOTKEY: u32 = WM_APP + 41;
const WM_UPDATE_MODULE_HOTKEY: u32 = WM_APP + 42;

static OVERLAY_ACTIVE: AtomicBool = AtomicBool::new(false);

/// RAII guard preventing overlapping fullscreen overlays and automatically trimming the process
/// working set (`SetProcessWorkingSetSize`) once the capture flow exits and drops all buffers.
pub struct OverlayGuard;

impl Drop for OverlayGuard {
    fn drop(&mut self) {
        OVERLAY_ACTIVE.store(false, Ordering::SeqCst);
        win32::trim_working_set();
    }
}

/// Acquires exclusive ownership of the fullscreen capture overlay. Returns `None` if another
/// capture/picker/OCR overlay is currently active.
pub fn try_acquire_overlay() -> Option<OverlayGuard> {
    OVERLAY_ACTIVE
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .ok()
        .map(|_| OverlayGuard)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Full virtual desktop freeze-frame captured in top-down 32-bit BGRA (opaque alpha = 255).
pub struct CapturedDesktop {
    pub vx: i32,
    pub vy: i32,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl CapturedDesktop {
    /// Safely samples the RGB triple at overlay-local pixel `(x, y)` (clamped to bounds).
    pub fn pixel_rgb(&self, x: i32, y: i32) -> (u8, u8, u8) {
        if self.width == 0 || self.height == 0 {
            return (0, 0, 0);
        }
        let cx = x.clamp(0, self.width as i32 - 1) as usize;
        let cy = y.clamp(0, self.height as i32 - 1) as usize;
        let off = (cy * self.width as usize + cx) * 4;
        if off + 2 < self.bgra.len() {
            (self.bgra[off + 2], self.bgra[off + 1], self.bgra[off])
        } else {
            (0, 0, 0)
        }
    }
}

/// Cropped screen region returned by [`capture_region_interactive`].
/// Stored as top-down 32-bit BGRA (opaque alpha = 255) for zero-copy Win32 `CF_DIB` and WinRT
/// `BitmapPixelFormat::Bgra8` interoperability.
#[derive(Debug, Clone)]
pub struct CroppedRgbaImage {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl CroppedRgbaImage {
    pub fn crop_from_bgra(full_bgra: &[u8], full_w: u32, rect: PixelRect) -> Self {
        let src_stride = (full_w as usize) * 4;
        let dst_stride = (rect.w as usize) * 4;
        let mut bgra = vec![0u8; dst_stride * (rect.h as usize)];
        for row in 0..(rect.h as usize) {
            let src_off = ((rect.y as usize) + row) * src_stride + (rect.x as usize) * 4;
            let dst_off = row * dst_stride;
            bgra[dst_off..dst_off + dst_stride]
                .copy_from_slice(&full_bgra[src_off..src_off + dst_stride]);
        }
        Self {
            width: rect.w,
            height: rect.h,
            bgra,
        }
    }

    /// Converts the cropped BGRA pixels to tightly packed RGB8 (for PNG/JPG/WebP encoding).
    pub fn to_rgb(&self) -> Vec<u8> {
        let px_count = self.bgra.len() / 4;
        let mut rgb = Vec::with_capacity(px_count * 3);
        for px in self.bgra.as_chunks::<4>().0 {
            rgb.push(px[2]);
            rgb.push(px[1]);
            rgb.push(px[0]);
        }
        rgb
    }
}

/// Captures the full Windows virtual desktop (all monitors) into an in-memory top-down BGRA buffer.
pub fn capture_virtual_desktop() -> Option<CapturedDesktop> {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if vw <= 0 || vh <= 0 {
            return None;
        }
        let width = vw as u32;
        let height = vh as u32;

        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            ReleaseDC(None, screen_dc);
            return None;
        }

        let bmi = make_top_down_bmi(width, height);
        let mut bits: *mut c_void = null_mut();
        let Ok(dib) = CreateDIBSection(
            Some(screen_dc),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        ) else {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return None;
        };

        if dib.is_invalid() || bits.is_null() {
            if !dib.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(dib.0));
            }
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return None;
        }

        let old = SelectObject(mem_dc, HGDIOBJ(dib.0));
        let blt_ok = BitBlt(
            mem_dc,
            0,
            0,
            vw,
            vh,
            Some(screen_dc),
            vx,
            vy,
            SRCCOPY | CAPTUREBLT,
        )
        .is_ok();

        let byte_len = (width as usize) * (height as usize) * 4;
        let mut bgra = Vec::new();
        if blt_ok {
            bgra.resize(byte_len, 0);
            copy_nonoverlapping(bits.cast::<u8>(), bgra.as_mut_ptr(), byte_len);
            for px in bgra.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
        }

        SelectObject(mem_dc, old);
        let _ = DeleteObject(HGDIOBJ(dib.0));
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);

        if blt_ok {
            Some(CapturedDesktop {
                vx,
                vy,
                width,
                height,
                bgra,
            })
        } else {
            None
        }
    }
}

/// Captures a freeze-frame of the virtual desktop, opens the fullscreen crimson-bordered region
/// selection overlay, and returns the cropped image (dropping the full desktop buffer immediately).
pub fn capture_region_interactive(hint_text: &str) -> Option<CroppedRgbaImage> {
    let desktop = capture_virtual_desktop()?;
    let selection = run_region_selection_overlay(&desktop, hint_text);
    let rect = selection?;
    let cropped = CroppedRgbaImage::crop_from_bgra(&desktop.bgra, desktop.width, rect);
    drop(desktop);
    Some(cropped)
}

pub fn make_top_down_bmi(width: u32, height: u32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

pub unsafe fn create_dib_from_bgra(
    ref_dc: HDC,
    width: u32,
    height: u32,
    src_bgra: &[u8],
    dim_factor_256: Option<u16>,
) -> Option<HBITMAP> {
    let bmi = make_top_down_bmi(width, height);
    let mut bits: *mut c_void = null_mut();
    let dib =
        unsafe { CreateDIBSection(Some(ref_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()? };
    if dib.is_invalid() || bits.is_null() {
        if !dib.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(dib.0));
            }
        }
        return None;
    }

    let len = (width as usize) * (height as usize) * 4;
    let dst = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), len) };
    if let Some(scale) = dim_factor_256 {
        for (d, s) in dst
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(src_bgra.as_chunks::<4>().0)
        {
            d[0] = ((u16::from(s[0]) * scale) >> 8) as u8;
            d[1] = ((u16::from(s[1]) * scale) >> 8) as u8;
            d[2] = ((u16::from(s[2]) * scale) >> 8) as u8;
            d[3] = 255;
        }
    } else {
        dst.copy_from_slice(&src_bgra[..len]);
    }

    Some(dib)
}

pub fn lparam_xy(lparam: LPARAM) -> (i32, i32) {
    let raw = lparam.0 as u32;
    let x = (raw & 0xFFFF) as i16 as i32;
    let y = ((raw >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

pub unsafe fn create_ui_font(height_px: i32, weight: i32, face: PCWSTR) -> HGDIOBJ {
    unsafe {
        HGDIOBJ(
            CreateFontW(
                height_px,
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                FONT_CHARSET(0),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                FONT_QUALITY(5), // CLEARTYPE_QUALITY
                0,
                face,
            )
            .0,
        )
    }
}

struct RegionOverlayState {
    width: i32,
    height: i32,
    hint_text: String,
    orig_dc: HDC,
    orig_bmp: HBITMAP,
    orig_old: HGDIOBJ,
    dim_dc: HDC,
    dim_bmp: HBITMAP,
    dim_old: HGDIOBJ,
    back_dc: HDC,
    back_bmp: HBITMAP,
    back_old: HGDIOBJ,
    border_brush: HBRUSH,
    pill_fill_brush: HBRUSH,
    pill_border_pen: HGDIOBJ,
    pill_font: HGDIOBJ,
    dragging: bool,
    start_x: i32,
    start_y: i32,
    cur_x: i32,
    cur_y: i32,
    result: Option<PixelRect>,
}

impl RegionOverlayState {
    fn normalized_selection(&self) -> Option<PixelRect> {
        if !self.dragging {
            return None;
        }
        let x0 = self.start_x.min(self.cur_x).clamp(0, self.width);
        let y0 = self.start_y.min(self.cur_y).clamp(0, self.height);
        let x1 = self.start_x.max(self.cur_x).clamp(0, self.width);
        let y1 = self.start_y.max(self.cur_y).clamp(0, self.height);
        let w = x1 - x0;
        let h = y1 - y0;
        if w < 2 || h < 2 {
            return None;
        }
        Some(PixelRect {
            x: x0 as u32,
            y: y0 as u32,
            w: w as u32,
            h: h as u32,
        })
    }
}

impl Drop for RegionOverlayState {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.orig_dc, self.orig_old);
            SelectObject(self.dim_dc, self.dim_old);
            SelectObject(self.back_dc, self.back_old);
            let _ = DeleteObject(HGDIOBJ(self.orig_bmp.0));
            let _ = DeleteObject(HGDIOBJ(self.dim_bmp.0));
            let _ = DeleteObject(HGDIOBJ(self.back_bmp.0));
            let _ = DeleteDC(self.orig_dc);
            let _ = DeleteDC(self.dim_dc);
            let _ = DeleteDC(self.back_dc);
            let _ = DeleteObject(HGDIOBJ(self.border_brush.0));
            let _ = DeleteObject(HGDIOBJ(self.pill_fill_brush.0));
            let _ = DeleteObject(self.pill_border_pen);
            let _ = DeleteObject(self.pill_font);
        }
    }
}

fn run_region_selection_overlay(desktop: &CapturedDesktop, hint_text: &str) -> Option<PixelRect> {
    unsafe {
        let Ok(hmodule) = GetModuleHandleW(None) else {
            return None;
        };

        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }

        let orig_dc = CreateCompatibleDC(Some(screen_dc));
        let dim_dc = CreateCompatibleDC(Some(screen_dc));
        let back_dc = CreateCompatibleDC(Some(screen_dc));
        let orig_bmp =
            create_dib_from_bgra(screen_dc, desktop.width, desktop.height, &desktop.bgra, None);
        let dim_bmp = create_dib_from_bgra(
            screen_dc,
            desktop.width,
            desktop.height,
            &desktop.bgra,
            Some(112),
        );
        let back_bmp = create_dib_from_bgra(
            screen_dc,
            desktop.width,
            desktop.height,
            &desktop.bgra,
            Some(112),
        );
        ReleaseDC(None, screen_dc);

        let (Some(orig_bmp), Some(dim_bmp), Some(back_bmp)) = (orig_bmp, dim_bmp, back_bmp) else {
            if !orig_dc.is_invalid() {
                let _ = DeleteDC(orig_dc);
            }
            if !dim_dc.is_invalid() {
                let _ = DeleteDC(dim_dc);
            }
            if !back_dc.is_invalid() {
                let _ = DeleteDC(back_dc);
            }
            return None;
        };

        let orig_old = SelectObject(orig_dc, HGDIOBJ(orig_bmp.0));
        let dim_old = SelectObject(dim_dc, HGDIOBJ(dim_bmp.0));
        let back_old = SelectObject(back_dc, HGDIOBJ(back_bmp.0));

        // Neo-Glass crimson border (#DC143C -> Win32 COLORREF 0x00BBGGRR = 0x003C14DC)
        let crimson = COLORREF(0x003C_14DC);
        let obsidian = COLORREF(0x0018_1212);
        let border_brush = CreateSolidBrush(crimson);
        let pill_fill_brush = CreateSolidBrush(obsidian);
        let pill_border_pen = HGDIOBJ(CreatePen(PS_SOLID, 1, crimson).0);
        let pill_font = create_ui_font(-14, 600, w!("Segoe UI"));

        let class_name = w!("DarkcastRegionOverlayClass");
        let wnd_class = WNDCLASSW {
            lpfnWndProc: Some(region_overlay_wnd_proc),
            hInstance: hmodule.into(),
            hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wnd_class);

        let state = Box::new(RegionOverlayState {
            width: desktop.width as i32,
            height: desktop.height as i32,
            hint_text: hint_text.to_string(),
            orig_dc,
            orig_bmp,
            orig_old,
            dim_dc,
            dim_bmp,
            dim_old,
            back_dc,
            back_bmp,
            back_old,
            border_brush,
            pill_fill_brush,
            pill_border_pen,
            pill_font,
            dragging: false,
            start_x: 0,
            start_y: 0,
            cur_x: 0,
            cur_y: 0,
            result: None,
        });

        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class_name,
            w!("Darkcast Region Select"),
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

unsafe fn paint_region_overlay(hwnd: HWND, state: &RegionOverlayState) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let paint_dc = BeginPaint(hwnd, &mut ps);
        if paint_dc.is_invalid() {
            return;
        }

        let _ = BitBlt(
            state.back_dc,
            0,
            0,
            state.width,
            state.height,
            Some(state.dim_dc),
            0,
            0,
            SRCCOPY,
        );

        if let Some(sel) = state.normalized_selection() {
            let x = sel.x as i32;
            let y = sel.y as i32;
            let w = sel.w as i32;
            let h = sel.h as i32;

            let _ = BitBlt(state.back_dc, x, y, w, h, Some(state.orig_dc), x, y, SRCCOPY);

            let top = RECT {
                left: (x - 2).max(0),
                top: (y - 2).max(0),
                right: (x + w + 2).min(state.width),
                bottom: y,
            };
            let bottom = RECT {
                left: (x - 2).max(0),
                top: y + h,
                right: (x + w + 2).min(state.width),
                bottom: (y + h + 2).min(state.height),
            };
            let left = RECT {
                left: (x - 2).max(0),
                top: y,
                right: x,
                bottom: y + h,
            };
            let right = RECT {
                left: x + w,
                top: y,
                right: (x + w + 2).min(state.width),
                bottom: y + h,
            };
            FillRect(state.back_dc, &top, state.border_brush);
            FillRect(state.back_dc, &bottom, state.border_brush);
            FillRect(state.back_dc, &left, state.border_brush);
            FillRect(state.back_dc, &right, state.border_brush);

            let label = format!("{} × {}", sel.w, sel.h);
            let pill_w = (label.chars().count() as i32 * 8 + 20).max(76);
            let pill_h = 26;
            let mut px = state.cur_x + 14;
            let mut py = state.cur_y + 16;
            if px + pill_w + 8 > state.width {
                px = (state.cur_x - pill_w - 14).max(8);
            }
            if py + pill_h + 8 > state.height {
                py = (state.cur_y - pill_h - 14).max(8);
            }

            paint_text_pill(
                state.back_dc,
                state.pill_fill_brush,
                state.pill_border_pen,
                state.pill_font,
                px,
                py,
                pill_w,
                pill_h,
                &label,
            );
        } else {
            let pill_w = ((state.hint_text.chars().count() as i32) * 7 + 36).clamp(260, 460);
            let pill_h = 30;
            let px = (state.width - pill_w) / 2;
            let py = 22;
            paint_text_pill(
                state.back_dc,
                state.pill_fill_brush,
                state.pill_border_pen,
                state.pill_font,
                px.max(8),
                py,
                pill_w,
                pill_h,
                &state.hint_text,
            );
        }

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

#[allow(clippy::too_many_arguments)]
pub unsafe fn paint_text_pill(
    dc: HDC,
    fill_brush: HBRUSH,
    border_pen: HGDIOBJ,
    font: HGDIOBJ,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    text: &str,
) {
    unsafe {
        let old_brush = SelectObject(dc, HGDIOBJ(fill_brush.0));
        let old_pen = SelectObject(dc, border_pen);
        let old_font = SelectObject(dc, font);

        let _ = RoundRect(dc, x, y, x + w, y + h, 10, 10);
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00F8_F5F5));

        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut text_rect = RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        };
        let _ = DrawTextW(
            dc,
            &mut wide,
            &mut text_rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );

        SelectObject(dc, old_font);
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
    }
}

unsafe extern "system" fn region_overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut RegionOverlayState };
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
            WM_LBUTTONDOWN => {
                let (x, y) = lparam_xy(lparam);
                state.dragging = true;
                state.start_x = x;
                state.start_y = y;
                state.cur_x = x;
                state.cur_y = y;
                unsafe {
                    SetCapture(hwnd);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                if state.dragging {
                    let (x, y) = lparam_xy(lparam);
                    state.cur_x = x;
                    state.cur_y = y;
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                if state.dragging {
                    let (x, y) = lparam_xy(lparam);
                    state.cur_x = x;
                    state.cur_y = y;
                    state.result = state.normalized_selection();
                    state.dragging = false;
                    unsafe {
                        let _ = ReleaseCapture();
                        let _ = DestroyWindow(hwnd);
                    }
                }
                return LRESULT(0);
            }
            WM_RBUTTONDOWN => {
                state.result = None;
                state.dragging = false;
                unsafe {
                    let _ = ReleaseCapture();
                    let _ = DestroyWindow(hwnd);
                }
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                if wparam.0 as u16 == VK_ESCAPE.0 {
                    state.result = None;
                    state.dragging = false;
                    unsafe {
                        let _ = ReleaseCapture();
                        let _ = DestroyWindow(hwnd);
                    }
                    return LRESULT(0);
                }
            }
            WM_CAPTURECHANGED => {
                if state.dragging {
                    state.dragging = false;
                }
                return LRESULT(0);
            }
            WM_PAINT => {
                unsafe {
                    paint_region_overlay(hwnd, state);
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

// ============================================================================
// Reusable Passive Win32 Hotkey Runtime for Pluggable Modules
// ============================================================================

struct HotkeyUpdateRequest {
    new_hotkey: String,
    reply_tx: mpsc::SyncSender<Result<(), String>>,
}

#[derive(Clone)]
pub struct ModuleHotkeyHandle {
    hwnd: Arc<AtomicIsize>,
    update_tx: mpsc::Sender<HotkeyUpdateRequest>,
}

impl ModuleHotkeyHandle {
    /// Dynamically unregisters the active module hotkey and registers `new_hotkey` (rolling back
    /// on Win32 conflict). Passing an empty string clears the binding cleanly.
    pub fn update_hotkey(&self, new_hotkey: String) -> Result<(), String> {
        let raw = self.hwnd.load(Ordering::Acquire);
        if raw == 0 {
            return Ok(());
        }
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let _ = self.update_tx.send(HotkeyUpdateRequest {
            new_hotkey,
            reply_tx,
        });
        unsafe {
            let _ = PostMessageW(
                Some(HWND(raw as *mut c_void)),
                WM_UPDATE_MODULE_HOTKEY,
                WPARAM(0),
                LPARAM(0),
            );
        }
        reply_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or_else(|_| Err("Timed out updating module hotkey.".to_string()))
    }
}

/// Passive Win32 `HWND_MESSAGE` hotkey listener created strictly in `on_enable()` and destroyed
/// cleanly (calling `UnregisterHotKey` + joining the thread) on `Drop` / `on_disable()`.
pub struct ModuleHotkeyRuntime {
    hwnd_slot: Arc<AtomicIsize>,
    shutdown_requested: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ModuleHotkeyRuntime {
    pub fn start(
        thread_name: &'static str,
        hotkey_id: i32,
        initial_hotkey: String,
        on_trigger: fn(),
    ) -> (Self, ModuleHotkeyHandle) {
        let hwnd_slot = Arc::new(AtomicIsize::new(0));
        let shutdown_requested = Arc::new(AtomicBool::new(false));
        let (update_tx, update_rx) = mpsc::channel();

        let handle = ModuleHotkeyHandle {
            hwnd: Arc::clone(&hwnd_slot),
            update_tx,
        };

        let hwnd_thread = Arc::clone(&hwnd_slot);
        let shutdown_thread = Arc::clone(&shutdown_requested);
        let thread = thread::Builder::new()
            .name(thread_name.to_string())
            .spawn(move || {
                run_module_hotkey_listener(
                    hotkey_id,
                    initial_hotkey,
                    on_trigger,
                    hwnd_thread,
                    shutdown_thread,
                    update_rx,
                );
            })
            .ok();

        (
            Self {
                hwnd_slot,
                shutdown_requested,
                thread,
            },
            handle,
        )
    }
}

impl Drop for ModuleHotkeyRuntime {
    fn drop(&mut self) {
        self.shutdown_requested.store(true, Ordering::SeqCst);
        let raw = self.hwnd_slot.load(Ordering::Acquire);
        if raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(raw as *mut c_void)),
                    WM_SHUTDOWN_MODULE_HOTKEY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct HotkeyWindowState {
    hotkey_id: i32,
    active_spec: Option<HotkeySpec>,
    on_trigger: fn(),
    update_rx: mpsc::Receiver<HotkeyUpdateRequest>,
}

fn run_module_hotkey_listener(
    hotkey_id: i32,
    initial_hotkey: String,
    on_trigger: fn(),
    hwnd_slot: Arc<AtomicIsize>,
    shutdown_requested: Arc<AtomicBool>,
    update_rx: mpsc::Receiver<HotkeyUpdateRequest>,
) {
    unsafe {
        let Ok(hmodule) = GetModuleHandleW(None) else {
            return;
        };

        let class_name = w!("DarkcastModuleHotkeyClass");
        let wnd_class = WNDCLASSW {
            lpfnWndProc: Some(module_hotkey_wnd_proc),
            hInstance: hmodule.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wnd_class);

        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("Darkcast module hotkey"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hmodule.into()),
            None,
        ) else {
            return;
        };

        let initial_spec = if initial_hotkey.trim().is_empty() {
            None
        } else {
            HotkeySpec::parse(&initial_hotkey)
                .ok()
                .filter(|spec| {
                    RegisterHotKey(Some(hwnd), hotkey_id, spec.modifiers, spec.vk).is_ok()
                })
        };

        let state = Box::new(HotkeyWindowState {
            hotkey_id,
            active_spec: initial_spec,
            on_trigger,
            update_rx,
        });
        let state_ptr = Box::into_raw(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        hwnd_slot.store(hwnd.0 as isize, Ordering::Release);

        if !shutdown_requested.load(Ordering::SeqCst) {
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        } else {
            let _ = DestroyWindow(hwnd);
        }

        let _ = UnregisterHotKey(Some(hwnd), hotkey_id);
        hwnd_slot.store(0, Ordering::Release);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(state_ptr));
    }
}

unsafe extern "system" fn module_hotkey_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HotkeyWindowState };
    if !state_ptr.is_null() {
        let state = unsafe { &mut *state_ptr };
        match msg {
            WM_HOTKEY => {
                if wparam.0 as i32 == state.hotkey_id {
                    (state.on_trigger)();
                }
                return LRESULT(0);
            }
            WM_UPDATE_MODULE_HOTKEY => {
                while let Ok(req) = state.update_rx.try_recv() {
                    let trimmed = req.new_hotkey.trim();
                    let result = if trimmed.is_empty() {
                        if state.active_spec.is_some() {
                            unsafe {
                                let _ = UnregisterHotKey(Some(hwnd), state.hotkey_id);
                            }
                            state.active_spec = None;
                        }
                        Ok(())
                    } else {
                        match HotkeySpec::parse(trimmed) {
                            Err(e) => Err(e),
                            Ok(new_spec) => {
                                let prev = state.active_spec;
                                if prev.is_some() {
                                    unsafe {
                                        let _ = UnregisterHotKey(Some(hwnd), state.hotkey_id);
                                    }
                                }
                                let reg = unsafe {
                                    RegisterHotKey(
                                        Some(hwnd),
                                        state.hotkey_id,
                                        new_spec.modifiers,
                                        new_spec.vk,
                                    )
                                };
                                if reg.is_ok() {
                                    state.active_spec = Some(new_spec);
                                    Ok(())
                                } else {
                                    if let Some(old_spec) = prev {
                                        unsafe {
                                            let _ = RegisterHotKey(
                                                Some(hwnd),
                                                state.hotkey_id,
                                                old_spec.modifiers,
                                                old_spec.vk,
                                            );
                                        }
                                    }
                                    Err(format!(
                                        "Shortcut '{trimmed}' is already in use by another application."
                                    ))
                                }
                            }
                        }
                    };
                    let _ = req.reply_tx.send(result);
                }
                return LRESULT(0);
            }
            WM_SHUTDOWN_MODULE_HOTKEY => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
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
