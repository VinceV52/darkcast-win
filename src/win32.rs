use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{copy_nonoverlapping, null_mut};
use std::sync::{Mutex, OnceLock};

use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError, GlobalFree, HANDLE,
    HGLOBAL, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_TRANSITIONS_FORCEDISABLED,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, GetDC, GetMonitorInfoW, HGDIOBJ, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, ReleaseDC,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
};
use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
    RegCreateKeyW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{
    AttachThreadInput, CreateMutexW, GetCurrentProcess, GetCurrentThreadId,
    SetProcessWorkingSetSize,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_CONTROL,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, CallWindowProcW, CreateIconIndirect,
    DefWindowProcW, FindWindowW, GCLP_HBRBACKGROUND, GWL_EXSTYLE, GWLP_WNDPROC, GetCursorPos,
    GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, HICON, HWND_BOTTOM, HWND_BROADCAST, HWND_TOPMOST, ICONINFO,
    IsWindow, PostMessageW, RegisterWindowMessageW, SET_WINDOW_POS_FLAGS, SM_CXSCREEN,
    SM_CYSCREEN, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SetClassLongPtrW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, WM_ERASEBKGND,
    WM_NCCALCSIZE, WM_NCDESTROY, WNDPROC, WS_EX_APPWINDOW, WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_EX_WINDOWEDGE,
};
use windows::core::{BOOL, PCWSTR, w};

/// Off-screen staging coordinates used for 1–2 frame OpenGL swapchain warmup without `DWMWA_CLOAK`.
pub const OFFSCREEN_POS_PX: i32 = -32000;
pub const OFFSCREEN_POS_LOGICAL: f32 = -32000.0;

const EMBEDDED_ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

/// Named Win32 mutex ensuring only a single Darkcast instance runs per user session.
pub const SINGLE_INSTANCE_MUTEX_NAME: windows::core::PCWSTR =
    w!("Local\\Darkcast_SingleInstance_Mutex");

/// Registered Win32 message posted by a duplicate launch to wake the running Darkcast instance.
pub const WAKE_EXISTING_MSG_NAME: windows::core::PCWSTR = w!("Darkcast_Wake_Existing");

/// Hidden tray/hotkey host window class name used to target an existing Darkcast instance.
pub const TRAY_HOST_CLASS_NAME: windows::core::PCWSTR = w!("DarkcastTrayHostClass");

/// RAII handle holding the process-lifetime single-instance Win32 mutex.
pub struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Attempts to acquire `Local\Darkcast_SingleInstance_Mutex`.
/// Returns `Some(guard)` if this is the primary instance, or `None` if Darkcast is already running.
pub fn acquire_single_instance_guard() -> Option<SingleInstanceGuard> {
    unsafe {
        let Ok(handle) = CreateMutexW(None, false, SINGLE_INSTANCE_MUTEX_NAME) else {
            return Some(SingleInstanceGuard(HANDLE::default()));
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return None;
        }
        Some(SingleInstanceGuard(handle))
    }
}

/// Wakes an already-running Darkcast instance via the registered `Darkcast_Wake_Existing` message
/// (granting foreground permission to its PID first so the palette opens cleanly on top).
pub fn signal_existing_instance_wake() {
    unsafe {
        let wake_msg = RegisterWindowMessageW(WAKE_EXISTING_MSG_NAME);
        if wake_msg == 0 {
            return;
        }

        if let Ok(existing_hwnd) = FindWindowW(TRAY_HOST_CLASS_NAME, None)
            && !existing_hwnd.0.is_null()
        {
            let mut pid = 0u32;
            GetWindowThreadProcessId(existing_hwnd, Some(&mut pid));
            if pid != 0 {
                let _ = AllowSetForegroundWindow(pid);
            }
            let _ = PostMessageW(Some(existing_hwnd), wake_msg, WPARAM(0), LPARAM(0));
            return;
        }

        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let _ = PostMessageW(Some(HWND_BROADCAST), wake_msg, WPARAM(0), LPARAM(0));
    }
}

/// Decodes the embedded `assets/icon.png` into a compact 64x64 `egui::IconData` for the
/// `eframe` viewport and immediately drops the full decoded image buffer.
pub fn load_app_viewport_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory_with_format(EMBEDDED_ICON_PNG, image::ImageFormat::Png).ok()?;
    let resized = img
        .resize_exact(64, 64, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    drop(img);
    Some(egui::IconData {
        rgba: resized.into_raw(),
        width: 64,
        height: 64,
    })
}

/// Decodes the embedded `assets/icon.png` into a crisp 32x32 32-bit BGRA Win32 `HICON` for the
/// system tray (and drops the temporary decoded image and bitmaps immediately).
/// Caller owns the returned `HICON` and must free it with `DestroyIcon` on shutdown.
pub fn create_tray_hicon() -> Option<HICON> {
    let img = image::load_from_memory_with_format(EMBEDDED_ICON_PNG, image::ImageFormat::Png).ok()?;
    let rgba = img
        .resize_exact(32, 32, image::imageops::FilterType::Lanczos3)
        .to_rgba8();
    drop(img);

    let width = rgba.width();
    let height = rgba.height();
    let raw = rgba.into_raw();

    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32), // Top-down 32-bit BGRA
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let screen_dc = GetDC(None);
        let mut bits: *mut c_void = null_mut();
        let color_bmp = CreateDIBSection(
            Some(screen_dc),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            None,
            0,
        )
        .ok();
        ReleaseDC(None, screen_dc);

        let color_bmp = color_bmp?;
        if color_bmp.is_invalid() || bits.is_null() {
            if !color_bmp.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(color_bmp.0));
            }
            return None;
        }

        let dst = std::slice::from_raw_parts_mut(bits.cast::<u8>(), raw.len());
        for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(raw.as_chunks::<4>().0) {
            d[0] = s[2]; // B
            d[1] = s[1]; // G
            d[2] = s[0]; // R
            d[3] = s[3]; // A
        }
        drop(raw);

        // 1-bit monochrome mask (all zeroes => full alpha channel from the 32-bit color bitmap).
        let mask_bytes = vec![0u8; ((width as usize).div_ceil(8) * (height as usize)).max(4)];
        let mask_bmp = CreateBitmap(
            width as i32,
            height as i32,
            1,
            1,
            Some(mask_bytes.as_ptr().cast()),
        );
        drop(mask_bytes);

        let icon_info = ICONINFO {
            fIcon: BOOL(1),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let hicon = CreateIconIndirect(&icon_info).ok();

        let _ = DeleteObject(HGDIOBJ(color_bmp.0));
        if !mask_bmp.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(mask_bmp.0));
        }

        hicon.filter(|h| !h.is_invalid())
    }
}

/// Converts a Rust string slice to a null-terminated UTF-16 vector.
pub fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Converts a filesystem path to a null-terminated UTF-16 vector.
pub fn path_to_wide_null(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Extracts the Win32 `HWND` as a raw `isize` from any `HasWindowHandle` (such as `eframe::Frame`
/// or `eframe::CreationContext`).
pub fn extract_hwnd(source: &impl HasWindowHandle) -> Option<isize> {
    let handle = source.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    }
}

/// Physical & DPI geometry of the active monitor resolved via
/// `GetCursorPos` -> `MonitorFromPoint(..., MONITOR_DEFAULTTONEAREST)` -> `GetMonitorInfoW` -> `GetDpiForMonitor`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActiveMonitorLayout {
    pub monitor_left: i32,
    pub monitor_top: i32,
    pub monitor_w: i32,
    pub monitor_h: i32,
    pub work_left: i32,
    pub work_top: i32,
    pub work_right: i32,
    pub work_bottom: i32,
    pub dpi_scale: f32,
}

impl ActiveMonitorLayout {
    /// Exact physical center of the active monitor's work area (`rcWork`).
    pub fn work_center_px(&self) -> (i32, i32) {
        (
            (self.work_left + self.work_right) / 2,
            (self.work_top + self.work_bottom) / 2,
        )
    }

    /// Physical `(x, y, w, h)` for a centered window of logical size `(logical_w, logical_h)`
    /// strictly centered inside `rcWork`.
    pub fn centered_modal_rect_px(&self, logical_w: f32, logical_h: f32) -> (i32, i32, i32, i32) {
        let phys_w = (logical_w * self.dpi_scale).round() as i32;
        let phys_h = (logical_h * self.dpi_scale).round() as i32;
        let (cx, cy) = self.work_center_px();
        (cx - phys_w / 2, cy - phys_h / 2, phys_w, phys_h)
    }

    /// Returns `true` if physical screen coordinates `(px, py)` fall inside the centered
    /// `(logical_w, logical_h)` modal card rect inside `rcWork`.
    pub fn point_in_centered_modal_px(
        &self,
        px: i32,
        py: i32,
        logical_w: f32,
        logical_h: f32,
    ) -> bool {
        let (x, y, w, h) = self.centered_modal_rect_px(logical_w, logical_h);
        px >= x && px < x + w && py >= y && py < y + h
    }

    /// Logical center of `rcWork` relative to the fullscreen overlay's `(monitor_left, monitor_top)`
    /// origin, scaled by `pixels_per_point` so the overlay's deep-drop and 720x460 liquid morph
    /// align pixel-for-pixel with the centered Win32 `HWND`.
    pub fn overlay_work_center_logical(&self, pixels_per_point: f32) -> egui::Pos2 {
        let ppp = pixels_per_point.max(0.5);
        let (cx_px, cy_px) = self.work_center_px();
        egui::pos2(
            (cx_px - self.monitor_left) as f32 / ppp,
            (cy_px - self.monitor_top) as f32 / ppp,
        )
    }

    /// Physical overlay height strictly 1px shorter than `rcMonitor.height` (`monitor_h - 1`),
    /// permanently disqualifying the borderless OpenGL viewport from Windows DWM / NVIDIA
    /// Direct Flip & Fullscreen Exclusive promotion when focused for the Welcome Tour.
    pub fn overlay_height_px(&self) -> i32 {
        (self.monitor_h - 1).max(240)
    }

    /// Logical dimensions `(width, height)` of the overlay, floored on height so DPI scaling
    /// can never round back up to full `rcMonitor.height`.
    pub fn overlay_size_logical(&self, pixels_per_point: f32) -> (f32, f32) {
        let ppp = pixels_per_point.max(0.5);
        (
            (self.monitor_w as f32 / ppp).max(320.0),
            ((self.overlay_height_px() as f32) / ppp).floor().max(240.0),
        )
    }
}

/// Queries the active monitor under the mouse cursor via Win32 `GetCursorPos`,
/// `MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST)`, `GetMonitorInfoW`, and `GetDpiForMonitor`.
pub fn active_cursor_monitor_layout() -> ActiveMonitorLayout {
    unsafe {
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let mut dpi_x = 96u32;
            let mut dpi_y = 96u32;
            let dpi_scale =
                if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
                    && dpi_x >= 48
                {
                    dpi_x as f32 / 96.0
                } else {
                    1.0
                };
            let mon = info.rcMonitor;
            let work = info.rcWork;
            return ActiveMonitorLayout {
                monitor_left: mon.left,
                monitor_top: mon.top,
                monitor_w: (mon.right - mon.left).max(640),
                monitor_h: (mon.bottom - mon.top).max(480),
                work_left: work.left,
                work_top: work.top,
                work_right: work.right,
                work_bottom: work.bottom,
                dpi_scale,
            };
        }

        let w = GetSystemMetrics(SM_CXSCREEN).max(640);
        let h = GetSystemMetrics(SM_CYSCREEN).max(480);
        ActiveMonitorLayout {
            monitor_left: 0,
            monitor_top: 0,
            monitor_w: w,
            monitor_h: h,
            work_left: 0,
            work_top: 0,
            work_right: w,
            work_bottom: h,
            dpi_scale: 1.0,
        }
    }
}

/// Locates a window belonging to the current process by its exact title.
fn find_owned_window_by_title(title: &str) -> Option<HWND> {
    let wide_title = to_wide_null(title);
    unsafe {
        let hwnd = FindWindowW(None, PCWSTR::from_raw(wide_title.as_ptr())).ok()?;
        if hwnd.0.is_null() {
            return None;
        }
        let mut owner_pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut owner_pid));
        (owner_pid == std::process::id()).then_some(hwnd)
    }
}

fn zero_nc_wndproc_map() -> &'static Mutex<HashMap<isize, isize>> {
    static MAP: OnceLock<Mutex<HashMap<isize, isize>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Installs an idempotent per-HWND `WM_NCCALCSIZE` subclass overriding `winit`'s `rgrc[0].top += 1`
/// undecorated-shadow hack, eliminating the 1–2px white top border hairline on Windows 11 across
/// the palette, fullscreen startup overlay, and Welcome Tour viewports.
unsafe fn install_zero_nc_subclass(hwnd: HWND) {
    let key = hwnd.0 as isize;
    let Ok(mut map) = zero_nc_wndproc_map().lock() else {
        return;
    };
    if map.contains_key(&key) {
        return;
    }
    let hook_ptr = zero_nc_wndproc as *const () as isize;
    unsafe {
        let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, hook_ptr);
        if prev != 0 && prev != hook_ptr {
            map.insert(key, prev);
        }
    }
}

unsafe extern "system" fn zero_nc_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_ERASEBKGND {
        // Suppress Windows' default GDI background erase so transparent/obsidian windows never flash white.
        return LRESULT(1);
    }
    if msg == WM_NCCALCSIZE && wparam.0 != 0 {
        // Treat 100% of the window rectangle as client area (0px top/side/bottom non-client strip).
        return LRESULT(0);
    }
    let key = hwnd.0 as isize;
    let orig = if msg == WM_NCDESTROY {
        zero_nc_wndproc_map()
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&key))
            .unwrap_or(0)
    } else {
        zero_nc_wndproc_map()
            .lock()
            .ok()
            .and_then(|map| map.get(&key).copied())
            .unwrap_or(0)
    };
    if orig != 0 {
        let orig_proc: WNDPROC = unsafe { std::mem::transmute(orig) };
        unsafe { CallWindowProcW(orig_proc, hwnd, msg, wparam, lparam) }
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

/// Applies borderless DWM attributes, nullifies the class background brush (`GCLP_HBRBACKGROUND = 0`),
/// and installs the `WM_ERASEBKGND` / `WM_NCCALCSIZE` subclass — without modifying `GWL_STYLE`,
/// calling `SWP_FRAMECHANGED`, or using `DWMWA_CLOAK`.
unsafe fn apply_zero_border_without_style_edits(hwnd: HWND) {
    unsafe {
        let _ = SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, 0);
        install_zero_nc_subclass(hwnd);
        apply_dwm_borderless_attributes(hwnd);
    }
}

/// Clears the shared Win32 window class background brush to `NULL` (`GCLP_HBRBACKGROUND = 0`),
/// installs the `WM_ERASEBKGND` / `WM_NCCALCSIZE` subclass, and applies borderless DWM attributes
/// + `DWMWA_TRANSITIONS_FORCEDISABLED = 1` before frame 0.
pub fn clear_class_background_brush(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        apply_zero_border_without_style_edits(hwnd);
    }
}

/// Configures the fullscreen startup overlay while it warms up off-screen at `(-32000, -32000)`:
/// sets click-through extended styles (`WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW |
/// WS_EX_NOACTIVATE`), applies borderless DWM attributes, and sizes it to the active monitor's
/// physical dimensions off-screen — without `DWMWA_CLOAK`, `GWL_STYLE` edits, or `SWP_FRAMECHANGED`.
pub fn prepare_offscreen_overlay(title: &str, layout: &ActiveMonitorLayout) -> bool {
    let Some(hwnd) = find_owned_window_by_title(title) else {
        return false;
    };
    unsafe {
        apply_zero_border_without_style_edits(hwnd);

        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let updated_ex = (ex_style
            & !(WS_EX_APPWINDOW.0
                | WS_EX_WINDOWEDGE.0
                | WS_EX_CLIENTEDGE.0
                | WS_EX_DLGMODALFRAME.0))
            | WS_EX_TRANSPARENT.0
            | WS_EX_LAYERED.0
            | WS_EX_TOPMOST.0
            | WS_EX_TOOLWINDOW.0
            | WS_EX_NOACTIVATE.0;
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, updated_ex as isize);

        let _ = SetWindowPos(
            hwnd,
            None,
            OFFSCREEN_POS_PX,
            OFFSCREEN_POS_PX,
            layout.monitor_w,
            layout.overlay_height_px(),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        apply_dwm_borderless_attributes(hwnd);
        true
    }
}

/// One-shot snap after the startup overlay's 2-frame off-screen warmup: moves the already-warmed
/// transparent overlay onto the active monitor at `monitor_w × (monitor_h - 1)` via
/// `SetWindowPos`, strictly disqualifying it from Fullscreen Exclusive / Direct Flip promotion.
pub fn snap_overlay_to_monitor(title: &str, layout: &ActiveMonitorLayout) -> bool {
    let Some(hwnd) = find_owned_window_by_title(title) else {
        return false;
    };
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            layout.monitor_left,
            layout.monitor_top,
            layout.monitor_w,
            layout.overlay_height_px(),
            SWP_NOACTIVATE,
        );
        apply_dwm_borderless_attributes(hwnd);
        true
    }
}

/// Returns the current physical screen cursor coordinates `(x, y)` via Win32 `GetCursorPos`.
/// Works reliably even while `MousePassthrough(true)` is active (when `egui` receives no pointer events).
pub fn cursor_pos_px() -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    unsafe { GetCursorPos(&mut pt).ok()? };
    Some((pt.x, pt.y))
}

/// Transitions the already-open startup overlay into interactive Welcome Tour mode in-place
/// (zero new viewport creation): clears `WS_EX_NOACTIVATE`, preserves or clears click-through
/// according to `passthrough`, keeps `WS_EX_TOOLWINDOW | WS_EX_TOPMOST`, re-asserts borderless
/// DWM attributes, and grants foreground focus for immediate keyboard navigation.
pub fn activate_overlay_for_tour(title: &str, passthrough: bool) -> bool {
    let Some(hwnd) = find_owned_window_by_title(title) else {
        return false;
    };
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let mut updated_ex = (ex_style
            & !(WS_EX_NOACTIVATE.0
                | WS_EX_APPWINDOW.0
                | WS_EX_WINDOWEDGE.0
                | WS_EX_CLIENTEDGE.0
                | WS_EX_DLGMODALFRAME.0))
            | WS_EX_TOPMOST.0
            | WS_EX_TOOLWINDOW.0;
        if passthrough {
            updated_ex |= WS_EX_TRANSPARENT.0 | WS_EX_LAYERED.0;
        } else {
            updated_ex &= !WS_EX_TRANSPARENT.0;
        }
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, updated_ex as isize);

        apply_dwm_borderless_attributes(hwnd);

        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let fg_hwnd = GetForegroundWindow();
        let fg_thread = if !fg_hwnd.0.is_null() {
            GetWindowThreadProcessId(fg_hwnd, None)
        } else {
            0
        };
        let cur_thread = GetCurrentThreadId();
        let attached = fg_thread != 0
            && fg_thread != cur_thread
            && AttachThreadInput(cur_thread, fg_thread, true).as_bool();

        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);

        if attached {
            let _ = AttachThreadInput(cur_thread, fg_thread, false);
        }
        true
    }
}

/// Configures a secondary modal (e.g. standalone Welcome Tour when startup animation is disabled)
/// `(-32000, -32000)`: hides it from Alt-Tab/taskbar (`WS_EX_TOOLWINDOW`), applies borderless DWM
/// attributes, and locks its physical modal dimensions off-screen — without `DWMWA_CLOAK`,
/// `GWL_STYLE` edits, or `SWP_FRAMECHANGED`.
pub fn prepare_offscreen_modal(
    title: &str,
    layout: &ActiveMonitorLayout,
    width_logical: f32,
    height_logical: f32,
) -> bool {
    let Some(hwnd) = find_owned_window_by_title(title) else {
        return false;
    };
    let (_, _, phys_w, phys_h) = layout.centered_modal_rect_px(width_logical, height_logical);
    unsafe {
        apply_zero_border_without_style_edits(hwnd);

        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let updated_ex = (ex_style
            & !(WS_EX_APPWINDOW.0
                | WS_EX_WINDOWEDGE.0
                | WS_EX_CLIENTEDGE.0
                | WS_EX_DLGMODALFRAME.0))
            | WS_EX_TOPMOST.0
            | WS_EX_TOOLWINDOW.0;
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, updated_ex as isize);

        let _ = SetWindowPos(
            hwnd,
            None,
            OFFSCREEN_POS_PX,
            OFFSCREEN_POS_PX,
            phys_w,
            phys_h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        apply_dwm_borderless_attributes(hwnd);
        true
    }
}

/// One-shot snap & focus after the Welcome Tour's 2-frame off-screen warmup: moves the already-
/// painted `#0A0A0D` modal dead-center inside `rcWork` and grants foreground focus.
pub fn snap_and_focus_modal(
    title: &str,
    layout: &ActiveMonitorLayout,
    width_logical: f32,
    height_logical: f32,
) -> bool {
    let Some(hwnd) = find_owned_window_by_title(title) else {
        return false;
    };
    let (x, y, phys_w, phys_h) = layout.centered_modal_rect_px(width_logical, height_logical);
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            phys_w,
            phys_h,
            SET_WINDOW_POS_FLAGS(0),
        );
        apply_dwm_borderless_attributes(hwnd);
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        true
    }
}

/// Configures the main palette window at startup while parked off-screen at `(-32000, -32000)`:
/// clears the class background brush, installs the `WM_ERASEBKGND`/`WM_NCCALCSIZE` subclass,
/// hides it from Alt-Tab/taskbar (`WS_EX_TOOLWINDOW`), and applies borderless DWM attributes
/// without editing `GWL_STYLE`, calling `SWP_FRAMECHANGED`, or using `DWMWA_CLOAK`.
pub fn configure_palette_window(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        apply_zero_border_without_style_edits(hwnd);

        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let updated_ex = (ex_style
            & !(WS_EX_APPWINDOW.0
                | WS_EX_WINDOWEDGE.0
                | WS_EX_CLIENTEDGE.0
                | WS_EX_DLGMODALFRAME.0))
            | WS_EX_TOOLWINDOW.0;
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, updated_ex as isize);

        apply_dwm_borderless_attributes(hwnd);
    }
}

/// Parks the palette window off-screen at `(-32000, -32000)` behind other windows while keeping
/// its OpenGL surface warm and alive (preventing MPO/swapchain flashes on subsequent wakes).
pub fn park_window_offscreen(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_BOTTOM),
            OFFSCREEN_POS_PX,
            OFFSCREEN_POS_PX,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// Captures the currently focused window belonging to another process (e.g. a running game or
/// app) so Darkcast can restore keyboard focus cleanly when parking back off-screen.
pub fn get_external_foreground_window() -> Option<isize> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        (pid != 0 && pid != std::process::id()).then_some(fg.0 as isize)
    }
}

/// Returns foreground focus to a previously active external window (if still alive) right after
/// Darkcast parks off-screen.
pub fn restore_foreground_window(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

unsafe fn apply_dwm_borderless_attributes(hwnd: HWND) {
    unsafe {
        // Kill Windows 11's 1px DWM frame border (attribute 34 = DWMWA_COLOR_NONE / 0xFFFFFFFE).
        // NOTE: Do NOT set `DWMNCRP_DISABLED` while leaving `GWL_STYLE` untouched, as disabling
        // DWM non-client rendering causes Windows to fall back to a legacy Vista Basic border.
        let border_none: u32 = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&raw const border_none).cast(),
            size_of::<u32>() as u32,
        );

        // Prevent DWM from applying outer corner rounding (attribute 33 = DWMWCP_DONOTROUND / 1).
        let corner: u32 = DWMWCP_DONOTROUND.0 as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corner).cast(),
            size_of::<u32>() as u32,
        );

        // Disable DWM open/close/show transition animations (attribute 3 = 1).
        let disable_transitions: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&raw const disable_transitions).cast(),
            size_of::<u32>() as u32,
        );

        let dark: BOOL = BOOL(1);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast(),
            size_of::<BOOL>() as u32,
        );
    }
}

/// Snaps the already-warmed transparent palette window onto the active cursor monitor's upper
/// ~22.5% sweet spot (DPI-scaled) and reliably grants foreground focus across fullscreen/borderless
/// games and GPU-accelerated apps — without editing `GWL_STYLE` or calling `SWP_FRAMECHANGED`.
pub fn snap_and_focus_palette_on_cursor_monitor(
    hwnd_raw: isize,
    canvas_w_logical: f32,
    canvas_h_logical: f32,
    bar_center_offset_logical: f32,
) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);

    unsafe {
        let mut cursor = POINT::default();
        if GetCursorPos(&mut cursor).is_err() {
            return;
        }
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return;
        }

        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let dpi_scale = if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
            && dpi_x >= 48
        {
            dpi_x as f32 / 96.0
        } else {
            1.0
        };

        let mut rect = Default::default();
        let (fallback_w, fallback_h) = if GetWindowRect(hwnd, &mut rect).is_ok() {
            (rect.right - rect.left, rect.bottom - rect.top)
        } else {
            (
                (canvas_w_logical * dpi_scale).round() as i32,
                (canvas_h_logical * dpi_scale).round() as i32,
            )
        };

        let phys_w = if canvas_w_logical > 0.0 {
            (canvas_w_logical * dpi_scale).round() as i32
        } else {
            fallback_w
        };
        let phys_h = if canvas_h_logical > 0.0 {
            (canvas_h_logical * dpi_scale).round() as i32
        } else {
            fallback_h
        };

        let work = info.rcWork;
        let (target_x, target_y) = compute_monitor_upper_third_origin(
            work.left,
            work.top,
            work.right,
            work.bottom,
            phys_w,
            phys_h,
            (bar_center_offset_logical * dpi_scale).round() as i32,
        );

        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let fg_hwnd = GetForegroundWindow();
        let fg_thread = if !fg_hwnd.0.is_null() {
            GetWindowThreadProcessId(fg_hwnd, None)
        } else {
            0
        };
        let cur_thread = GetCurrentThreadId();
        let attached = fg_thread != 0
            && fg_thread != cur_thread
            && AttachThreadInput(cur_thread, fg_thread, true).as_bool();

        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            target_x,
            target_y,
            phys_w,
            phys_h,
            SWP_SHOWWINDOW,
        );
        apply_dwm_borderless_attributes(hwnd);
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);

        if attached {
            let _ = AttachThreadInput(cur_thread, fg_thread, false);
        }
    }
}

/// Computes the top-left `(x, y)` physical pixel origin so a canvas of size `(phys_w, phys_h)`
/// whose search bar center sits `bar_center_offset_y` physical pixels below the canvas top lands
/// centered horizontally and cleanly in the upper ~22.5% sweet spot of the monitor's `rcWork`
/// (shifted upward by the exact droplet headroom, never double-scaled or clipped).
pub fn compute_monitor_upper_third_origin(
    work_left: i32,
    work_top: i32,
    work_right: i32,
    work_bottom: i32,
    phys_w: i32,
    phys_h: i32,
    bar_center_offset_y: i32,
) -> (i32, i32) {
    let work_w = (work_right - work_left).max(1);
    let work_h = (work_bottom - work_top).max(1);

    let target_x = work_left + (work_w - phys_w) / 2;
    let desired_bar_center_y = work_top + (work_h as f32 * 0.225).round() as i32;
    let max_y = (work_bottom - phys_h).max(work_top);
    let target_y = (desired_bar_center_y - bar_center_offset_y).clamp(work_top, max_y);

    (target_x, target_y)
}

/// Launches a file, shortcut (`.lnk`), executable, or document via Win32 `ShellExecuteW`.
pub fn shell_execute_open(path: &Path) -> Result<(), String> {
    let wide_path = path_to_wide_null(path);
    shell_execute_wide(&wide_path, &path.display().to_string())
}

/// Launches any string target (URL, local folder, file path, or command) via Win32 `ShellExecuteW`.
pub fn shell_execute_target(target: &str) -> Result<(), String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("empty target".to_string());
    }
    let wide = to_wide_null(trimmed);
    shell_execute_wide(&wide, trimmed)
}

/// Reveals a file or folder in Windows File Explorer (`explorer.exe /select,"<full_path>"`).
pub fn reveal_in_explorer(path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    let raw = path.to_string_lossy();
    let clean = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    if clean.is_empty() {
        return Err("empty path".to_string());
    }

    Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{clean}\""))
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("failed to launch explorer.exe: {e}"))
}

fn shell_execute_wide(wide: &[u16], display_label: &str) -> Result<(), String> {
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR::from_raw(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };

    if (result.0 as isize) > 32 {
        Ok(())
    } else {
        Err(format!(
            "ShellExecuteW failed with code {} for {}",
            result.0 as isize, display_label
        ))
    }
}

const RUN_SUBKEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE_NAME: PCWSTR = w!("Darkcast");
const LEGACY_RUN_VALUE_NAME: PCWSTR = w!("tinycast-win");

unsafe fn has_run_value(hkey: HKEY, value_name: PCWSTR) -> bool {
    let mut val_type = REG_VALUE_TYPE::default();
    let mut byte_len: u32 = 0;
    unsafe {
        RegQueryValueExW(
            hkey,
            value_name,
            None,
            Some(&mut val_type),
            None,
            Some(&mut byte_len),
        )
        .is_ok()
            && val_type == REG_SZ
            && byte_len > size_of::<u16>() as u32
    }
}

/// Checks whether `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Darkcast` exists.
pub fn is_start_at_login_enabled() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, Some(0), KEY_READ, &mut hkey).is_err() {
            return false;
        }
        let present = has_run_value(hkey, RUN_VALUE_NAME);
        let _ = RegCloseKey(hkey);
        present
    }
}

/// Migrates any legacy `HKCU\...\Run\tinycast-win` entry to `Darkcast` pointing at the current
/// `Darkcast.exe` binary and removes the old `tinycast-win` registry value.
pub fn migrate_legacy_start_at_login() {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            Some(0),
            KEY_READ | KEY_SET_VALUE,
            &mut hkey,
        )
        .is_err()
        {
            return;
        }

        let has_legacy = has_run_value(hkey, LEGACY_RUN_VALUE_NAME);
        let has_new = has_run_value(hkey, RUN_VALUE_NAME);
        if has_legacy {
            let _ = RegDeleteValueW(hkey, LEGACY_RUN_VALUE_NAME);
            if !has_new && let Ok(exe) = std::env::current_exe() {
                let quoted = format!("\"{}\"", exe.display());
                let wide = to_wide_null(&quoted);
                let bytes = std::slice::from_raw_parts(
                    wide.as_ptr().cast::<u8>(),
                    wide.len() * size_of::<u16>(),
                );
                let _ = RegSetValueExW(hkey, RUN_VALUE_NAME, Some(0), REG_SZ, Some(bytes));
            }
        }

        let _ = RegCloseKey(hkey);
    }
}

/// Adds or removes the current executable under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Darkcast`
/// without requiring UAC elevation, and removes any lingering legacy `tinycast-win` value.
pub fn set_start_at_login(enabled: bool) -> Result<(), String> {
    unsafe {
        let mut hkey = HKEY::default();
        let open_err = RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, Some(0), KEY_SET_VALUE, &mut hkey);
        if open_err.is_err() {
            let create_err = RegCreateKeyW(HKEY_CURRENT_USER, RUN_SUBKEY, &mut hkey);
            if create_err.is_err() {
                return Err(format!("failed to open HKCU Run key: {create_err:?}"));
            }
        }

        // Always clean up any old `tinycast-win` Run entry.
        let _ = RegDeleteValueW(hkey, LEGACY_RUN_VALUE_NAME);

        let res = if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("failed to locate current executable: {e}"))?;
            let quoted = format!("\"{}\"", exe.display());
            let wide = to_wide_null(&quoted);
            let bytes = std::slice::from_raw_parts(
                wide.as_ptr().cast::<u8>(),
                wide.len() * size_of::<u16>(),
            );
            let set_err = RegSetValueExW(hkey, RUN_VALUE_NAME, Some(0), REG_SZ, Some(bytes));
            if set_err.is_ok() {
                Ok(())
            } else {
                Err(format!("failed to write HKCU Run value: {set_err:?}"))
            }
        } else {
            let del_err = RegDeleteValueW(hkey, RUN_VALUE_NAME);
            if del_err.is_ok() || del_err == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(format!("failed to remove HKCU Run value: {del_err:?}"))
            }
        };

        let _ = RegCloseKey(hkey);
        res
    }
}

/// Asks Windows to trim unused pages from the current process working set (e.g., right after
/// disabling and dropping a pluggable module).
pub fn trim_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

/// Simulates `Ctrl + V` via Win32 `SendInput` after a short delay (e.g. 60ms) so Windows has time
/// to restore foreground focus to the previously active application after Darkcast hides.
pub fn simulate_paste_after_delay(delay_ms: u64) {
    let _ = std::thread::Builder::new()
        .name("darkcast-auto-paste".to_string())
        .spawn(move || {
            if delay_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
            }
            let make_key = |vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: 0,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            let vk_v = VIRTUAL_KEY(u16::from(b'V'));
            let inputs = [
                make_key(VK_CONTROL, KEYBD_EVENT_FLAGS(0)),
                make_key(vk_v, KEYBD_EVENT_FLAGS(0)),
                make_key(vk_v, KEYEVENTF_KEYUP),
                make_key(VK_CONTROL, KEYEVENTF_KEYUP),
            ];
            unsafe {
                let _ = SendInput(&inputs, size_of::<INPUT>() as i32);
            }
        });
}

/// Returns a local timestamp string formatted as `YYYY-MM-DD_HH-MM-SS` using Win32 `GetLocalTime`.
pub fn local_timestamp_filename_part() -> String {
    let st = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02}_{:02}-{:02}-{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

/// Copies a top-down 32-bit BGRA image to the Windows clipboard as `CF_DIB` (bottom-up 32-bit
/// `BITMAPINFOHEADER` + pixels) so it can be pasted immediately into any Windows application.
pub fn set_clipboard_dib_bgra(width: u32, height: u32, top_down_bgra: &[u8]) -> Result<(), String> {
    let row_bytes = (width as usize).checked_mul(4).ok_or("image width overflow")?;
    let pixel_bytes = row_bytes
        .checked_mul(height as usize)
        .ok_or("image height overflow")?;
    if width == 0 || height == 0 || top_down_bgra.len() < pixel_bytes {
        return Err("invalid BGRA buffer dimensions".to_string());
    }

    let header_size = size_of::<BITMAPINFOHEADER>();
    let total_bytes = header_size
        .checked_add(pixel_bytes)
        .ok_or("clipboard DIB size overflow")?;

    let header = BITMAPINFOHEADER {
        biSize: header_size as u32,
        biWidth: width as i32,
        biHeight: height as i32, // Positive height => standard bottom-up DIB for maximum app compatibility.
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: pixel_bytes as u32,
        ..Default::default()
    };

    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        if !opened {
            return Err("failed to open Windows clipboard".to_string());
        }

        let res = (|| -> Result<(), String> {
            EmptyClipboard().map_err(|e| format!("EmptyClipboard failed: {e}"))?;
            let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, total_bytes)
                .map_err(|e| format!("GlobalAlloc failed: {e}"))?;

            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                let _ = GlobalFree(Some(hmem));
                return Err("GlobalLock returned null".to_string());
            }

            let dst = ptr.cast::<u8>();
            copy_nonoverlapping((&raw const header).cast::<u8>(), dst, header_size);

            // Write rows bottom-up (y = height - 1 down to 0) into the DIB payload.
            let dst_pixels = dst.add(header_size);
            for dst_y in 0..(height as usize) {
                let src_y = (height as usize - 1) - dst_y;
                let src_row = top_down_bgra.as_ptr().add(src_y * row_bytes);
                let dst_row = dst_pixels.add(dst_y * row_bytes);
                copy_nonoverlapping(src_row, dst_row, row_bytes);
            }

            let _ = GlobalUnlock(hmem);

            if let Err(e) = SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(hmem.0))) {
                let _ = GlobalFree(Some(hmem));
                return Err(format!("SetClipboardData(CF_DIB) failed: {e}"));
            }

            Ok(())
        })();

        let _ = CloseClipboard();
        res
    }
}

/// Writes UTF-8 text to the Windows clipboard as `CF_UNICODETEXT` and returns the new clipboard sequence number.
pub fn set_clipboard_text(text: &str) -> Result<u32, String> {
    let wide = to_wide_null(text);
    let byte_len = wide.len() * size_of::<u16>();

    unsafe {
        // Retry briefly in case another app momentarily holds the clipboard lock.
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        if !opened {
            return Err("failed to open Windows clipboard".to_string());
        }

        let res = (|| -> Result<u32, String> {
            EmptyClipboard().map_err(|e| format!("EmptyClipboard failed: {e}"))?;
            let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, byte_len)
                .map_err(|e| format!("GlobalAlloc failed: {e}"))?;

            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                let _ = GlobalFree(Some(hmem));
                return Err("GlobalLock returned null".to_string());
            }

            copy_nonoverlapping(wide.as_ptr(), ptr.cast::<u16>(), wide.len());
            let _ = GlobalUnlock(hmem);

            if let Err(e) = SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hmem.0))) {
                let _ = GlobalFree(Some(hmem));
                return Err(format!("SetClipboardData failed: {e}"));
            }

            Ok(GetClipboardSequenceNumber())
        })();

        let _ = CloseClipboard();
        res
    }
}

/// Reads current `CF_UNICODETEXT` content from the Windows clipboard, if available.
pub fn get_clipboard_text() -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() {
            return None;
        }

        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if !opened {
            return None;
        }

        let result = (|| -> Option<String> {
            let handle = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
            let hmem = HGLOBAL(handle.0);
            let ptr = GlobalLock(hmem) as *const u16;
            if ptr.is_null() {
                return None;
            }

            let mut len = 0usize;
            const MAX_UNITS: usize = 65_536;
            while len < MAX_UNITS && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            let _ = GlobalUnlock(hmem);
            Some(text)
        })();

        let _ = CloseClipboard();
        result
    }
}

pub fn clipboard_sequence_number() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_upper_third_centers_on_secondary_and_high_dpi_monitors() {
        // Primary 1080p @ 100% (`work_h = 1040`, bar center offset = 140 + 27 = 167px)
        let (x1, y1) = compute_monitor_upper_third_origin(0, 0, 1920, 1040, 780, 620, 167);
        assert_eq!(x1, (1920 - 780) / 2);
        assert_eq!(y1 + 167, 234); // Search bar center sits cleanly at 22.5% of 1040

        // Secondary 1440p monitor positioned to the LEFT (negative coordinates) at 150% DPI
        let bar_center_150 = (167.0_f32 * 1.5).round() as i32;
        let (x2, y2) =
            compute_monitor_upper_third_origin(-2560, 0, 0, 1400, 1170, 930, bar_center_150);
        assert_eq!(x2, -2560 + (2560 - 1170) / 2);
        assert_eq!(y2 + bar_center_150, 315); // 22.5% of 1400

        // Compact 720p monitor: never clips past top or bottom work bounds
        let (_, y3) = compute_monitor_upper_third_origin(0, 0, 1280, 680, 780, 620, 167);
        assert!(y3 >= 0 && y3 + 620 <= 680);
    }

    #[test]
    fn active_monitor_layout_maps_rc_work_center_consistently_across_dpi_and_monitors() {
        // Secondary 1440p monitor to the left (`x = -2560..0`) with 40px taskbar at bottom & 125% DPI
        let layout = ActiveMonitorLayout {
            monitor_left: -2560,
            monitor_top: 0,
            monitor_w: 2560,
            monitor_h: 1440,
            work_left: -2560,
            work_top: 0,
            work_right: 0,
            work_bottom: 1400,
            dpi_scale: 1.25,
        };

        assert_eq!(layout.work_center_px(), (-1280, 700));
        let (mx, my, mw, mh) = layout.centered_modal_rect_px(720.0, 460.0);
        assert_eq!(mw, 900);
        assert_eq!(mh, 575);
        assert_eq!(mx + mw / 2, -1280);
        assert_eq!(my + mh / 2, 700);
        assert!(layout.point_in_centered_modal_px(-1280, 700, 720.0, 460.0));
        assert!(layout.point_in_centered_modal_px(mx, my, 720.0, 460.0));
        assert!(layout.point_in_centered_modal_px(mx + mw - 1, my + mh - 1, 720.0, 460.0));
        assert!(!layout.point_in_centered_modal_px(mx - 1, my, 720.0, 460.0));
        assert!(!layout.point_in_centered_modal_px(mx + mw, my, 720.0, 460.0));

        // Overlay logical work center multiplied back by DPI and added to monitor origin hits exact rcWork center
        let overlay_center = layout.overlay_work_center_logical(layout.dpi_scale);
        let reconstructed_x = layout.monitor_left + (overlay_center.x * layout.dpi_scale).round() as i32;
        let reconstructed_y = layout.monitor_top + (overlay_center.y * layout.dpi_scale).round() as i32;
        assert_eq!((reconstructed_x, reconstructed_y), (-1280, 700));

        // Overlay height must stay strictly below full monitor height across all DPI scales so
        // Windows DWM / NVIDIA drivers never promote it to Fullscreen Exclusive / Direct Flip.
        for &(w, h, dpi) in &[
            (1920, 1080, 1.0_f32),
            (2560, 1440, 1.25_f32),
            (3840, 2160, 1.5_f32),
            (3840, 2160, 1.75_f32),
            (3840, 2160, 2.0_f32),
        ] {
            let l = ActiveMonitorLayout {
                monitor_left: 0,
                monitor_top: 0,
                monitor_w: w,
                monitor_h: h,
                work_left: 0,
                work_top: 0,
                work_right: w,
                work_bottom: h - 40,
                dpi_scale: dpi,
            };
            assert!(l.overlay_height_px() < h);
            let (_, logical_h) = l.overlay_size_logical(dpi);
            assert!((logical_h * dpi).round() as i32 <= h - 1);
        }
    }
}
