use std::ffi::c_void;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::copy_nonoverlapping;

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, GlobalFree, HANDLE, HGLOBAL, HWND, POINT};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMNCRENDERINGPOLICY, DWMNCRP_DISABLED, DWMWA_BORDER_COLOR,
    DWMWA_CLOAK, DWMWA_COLOR_NONE, DWMWA_NCRENDERING_POLICY, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
    RegCreateKeyW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcess, GetCurrentThreadId, SetProcessWorkingSetSize,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, GCLP_HBRBACKGROUND, GWL_EXSTYLE,
    GWL_STYLE, GetCursorPos, GetForegroundWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, HWND_TOPMOST, SW_HIDE, SW_SHOW, SW_SHOWNORMAL, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetClassLongPtrW, SetForegroundWindow,
    SetWindowLongW, SetWindowPos, ShowWindow, WS_BORDER, WS_CAPTION, WS_DLGFRAME, WS_EX_APPWINDOW,
    WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME, WS_EX_TOOLWINDOW, WS_EX_WINDOWEDGE, WS_OVERLAPPEDWINDOW,
    WS_POPUP, WS_THICKFRAME, WS_VISIBLE,
};
use windows::core::{BOOL, PCWSTR, w};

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
