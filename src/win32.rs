use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{copy_nonoverlapping, null_mut};

use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, GlobalFree, HANDLE, HGLOBAL, HWND, POINT};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMNCRENDERINGPOLICY, DWMNCRP_DISABLED, DWMWA_BORDER_COLOR,
    DWMWA_CLOAK, DWMWA_COLOR_NONE, DWMWA_NCRENDERING_POLICY, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, GetDC, GetMonitorInfoW, HGDIOBJ, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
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
    AttachThreadInput, GetCurrentProcess, GetCurrentThreadId, SetProcessWorkingSetSize,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_CONTROL,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, CreateIconIndirect, GCLP_HBRBACKGROUND,
    GWL_EXSTYLE, GWL_STYLE, GetCursorPos, GetForegroundWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, HICON, HWND_TOPMOST, ICONINFO, SW_HIDE, SW_SHOW, SW_SHOWNORMAL,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetClassLongPtrW,
    SetForegroundWindow, SetWindowLongW, SetWindowPos, ShowWindow, WS_BORDER, WS_CAPTION,
    WS_DLGFRAME, WS_EX_APPWINDOW, WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME, WS_EX_TOOLWINDOW,
    WS_EX_WINDOWEDGE, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_THICKFRAME, WS_VISIBLE,
};
use windows::core::{BOOL, PCWSTR, w};

const EMBEDDED_ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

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

/// Extracts the Win32 `HWND` as a raw `isize` from an `eframe::Frame`.
pub fn extract_hwnd(frame: &eframe::Frame) -> Option<isize> {
    let handle = frame.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    }
}

/// Applies frameless transparent palette styles at startup: nullifies the GDI class background
/// brush (`GCLP_HBRBACKGROUND = 0`) so `WM_ERASEBKGND` never flashes solid pixels, strips all
/// Win32 frame/border flags, disables DWM non-client rendering/shadows, and hides the window from
/// Alt-Tab and the taskbar.
pub fn configure_palette_window(hwnd_raw: isize) {
    if hwnd_raw != 0 {
        let hwnd = HWND(hwnd_raw as *mut c_void);
        unsafe {
            let _ = SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, 0);
        }
    }
    apply_borderless_popup_style(hwnd_raw, false);
}

/// Sets or clears `DWMWA_CLOAK` (attribute 13) on the palette window.
/// Cloaking keeps the HWND completely invisible to DWM compositing while `eframe`/`glow` presents
/// fresh transparent swapchain frames on wake, eliminating any stale-frame or GDI flash.
pub fn set_window_cloaked(hwnd_raw: isize, cloaked: bool) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);
    let value: BOOL = BOOL(if cloaked { 1 } else { 0 });
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            (&raw const value).cast(),
            size_of::<BOOL>() as u32,
        );
    }
}

/// Re-applies `WS_POPUP | WS_VISIBLE`, strips any overlapped/border flags winit may re-add on show,
/// disables DWM non-client rendering, and flushes frame metrics with `SWP_FRAMECHANGED`.
pub fn enforce_visible_borderless_style(hwnd_raw: isize) {
    apply_borderless_popup_style(hwnd_raw, true);
}

fn apply_borderless_popup_style(hwnd_raw: isize, make_visible: bool) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);

    unsafe {
        // Strip all overlapped/caption/border/sizing frame flags and force WS_POPUP.
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let mut updated_style = (style
            & !(WS_CAPTION.0
                | WS_THICKFRAME.0
                | WS_BORDER.0
                | WS_DLGFRAME.0
                | WS_OVERLAPPEDWINDOW.0))
            | WS_POPUP.0;
        if make_visible {
            updated_style |= WS_VISIBLE.0;
        }
        let _ = SetWindowLongW(hwnd, GWL_STYLE, updated_style as i32);

        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let updated_ex = (ex_style
            & !(WS_EX_APPWINDOW.0
                | WS_EX_WINDOWEDGE.0
                | WS_EX_CLIENTEDGE.0
                | WS_EX_DLGMODALFRAME.0))
            | WS_EX_TOOLWINDOW.0;
        let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, updated_ex as i32);

        apply_dwm_borderless_attributes(hwnd);

        // Flush cached non-client window styles immediately so Windows drops any border/shadow.
        let flags = if make_visible {
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED
        } else {
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED
        };
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, flags);
    }
}

unsafe fn apply_dwm_borderless_attributes(hwnd: HWND) {
    unsafe {
        // Completely disable DWM non-client rendering (kills Windows 11's faint drop shadow & 1px frame).
        let ncrp: DWMNCRENDERINGPOLICY = DWMNCRP_DISABLED;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_NCRENDERING_POLICY,
            (&raw const ncrp).cast(),
            size_of::<DWMNCRENDERINGPOLICY>() as u32,
        );

        let dark: BOOL = BOOL(1);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast(),
            size_of::<BOOL>() as u32,
        );

        // Kill Windows 11's 1px DWM frame border on transparent windows.
        let border_none: u32 = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&raw const border_none).cast(),
            size_of::<u32>() as u32,
        );

        // Prevent DWM from applying outer rounding or window shadow to the invisible canvas.
        let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corner).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
    }
}

/// Centers the transparent palette canvas horizontally and anchors it to the top edge (`y = 0`)
/// of the active monitor under the cursor so the water-drop entrance can fall from the top edge.
pub fn position_top_center_on_cursor_monitor(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);

    unsafe {
        let mut cursor = POINT::default();
        if GetCursorPos(&mut cursor).is_err() {
            return;
        }
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return;
        }

        let mut rect = Default::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return;
        }

        let win_w = rect.right - rect.left;
        let work = info.rcWork;
        let work_w = work.right - work.left;

        let target_x = work.left + (work_w - win_w) / 2;
        let target_y = work.top;

        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            target_x,
            target_y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Shows the palette window and reliably brings it to the foreground across Windows focus locks.
pub fn show_and_focus_window(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);

    unsafe {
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

        // Apply WS_POPUP + DWMNCRP_DISABLED while still hidden so ShowWindow never flashes
        // a non-client frame or background erase on wake.
        apply_borderless_popup_style(hwnd_raw, false);

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOSIZE | SWP_NOMOVE,
        );
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);

        if attached {
            let _ = AttachThreadInput(cur_thread, fg_thread, false);
        }
    }
}

/// Immediately hides the palette window without closing the application.
pub fn hide_window(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = HWND(hwnd_raw as *mut c_void);
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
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
