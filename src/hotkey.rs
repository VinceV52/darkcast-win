use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, AppendMenuW, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, GWLP_USERDATA,
    GetCursorPos, GetMessageW, GetWindowLongPtrW, HICON, IDI_APPLICATION, LoadIconW, MF_SEPARATOR,
    MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SetForegroundWindow, SetWindowLongPtrW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TrackPopupMenu,
    TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_COMMAND, WM_DESTROY, WM_HOTKEY,
    WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW,
};
use windows::core::{PCWSTR, w};

use crate::config::{Config, HotkeySpec};
use crate::win32;

const WM_TRAYICON: u32 = WM_APP + 1;
const WM_SHUTDOWN_HOST: u32 = WM_APP + 2;
const WM_RELOAD_HOTKEYS: u32 = WM_APP + 3;

const HOTKEY_ID_TOGGLE: i32 = 1;
const HOTKEY_ID_CLIPBOARD: i32 = 2;

const TRAY_UID: u32 = 1;
const MENU_SHOW: usize = 1001;
const MENU_CLIPBOARD: usize = 1002;
const MENU_SETTINGS: usize = 1003;
const MENU_REINDEX: usize = 1004;
const MENU_OPEN_CONFIG: usize = 1005;
const MENU_QUIT: usize = 1006;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppEvent {
    TogglePalette,
    ShowPalette,
    OpenClipboard,
    OpenEmoji,
    OpenSettings,
    ReindexApps,
    OpenConfig,
    Quit,
}

struct HotkeyUpdateRequest {
    primary: HotkeySpec,
    primary_label: String,
    clipboard: Option<HotkeySpec>,
    clipboard_enabled: bool,
    reply_tx: Sender<Result<(), String>>,
}

struct HostState {
    tx: Sender<AppEvent>,
    ctx: egui::Context,
    update_rx: Receiver<HotkeyUpdateRequest>,
    primary_hotkey: HotkeySpec,
    primary_label: String,
    clipboard_hotkey: Option<HotkeySpec>,
    clipboard_enabled: bool,
    taskbar_created_msg: u32,
    wake_existing_msg: u32,
    tray_icon: Option<HICON>,
}

pub struct HotkeyTrayHost {
    host_hwnd: Arc<AtomicIsize>,
    update_tx: Mutex<Sender<HotkeyUpdateRequest>>,
    thread: Option<JoinHandle<()>>,
}

impl HotkeyTrayHost {
    pub fn start(config: &Config, tx: Sender<AppEvent>, ctx: egui::Context) -> Self {
        let primary_hotkey = HotkeySpec::parse(&config.general.hotkey)
            .unwrap_or_else(|_| HotkeySpec::parse("Alt+Space").expect("valid fallback hotkey"));
        let primary_label = config.general.hotkey.clone();

        // Strictly respect modularity: only register the secondary clipboard hotkey if the module is enabled.
        let clipboard_enabled = config.modules.clipboard.enabled;
        let clipboard_hotkey = if clipboard_enabled && !config.modules.clipboard.hotkey.trim().is_empty()
        {
            HotkeySpec::parse(&config.modules.clipboard.hotkey).ok()
        } else {
            None
        };

        let (update_tx, update_rx) = mpsc::channel();
        let host_hwnd = Arc::new(AtomicIsize::new(0));
        let host_hwnd_thread = Arc::clone(&host_hwnd);

        let thread = thread::Builder::new()
            .name("darkcast-tray-hotkey".to_string())
            .spawn(move || {
                run_win32_host(
                    primary_hotkey,
                    primary_label,
                    clipboard_hotkey,
                    clipboard_enabled,
                    tx,
                    ctx,
                    update_rx,
                    host_hwnd_thread,
                );
            })
            .ok();

        Self {
            host_hwnd,
            update_tx: Mutex::new(update_tx),
            thread,
        }
    }

    /// Dynamically unregisters old Win32 global hotkeys and registers updated ones on the fly.
    /// Rolls back to previous working shortcuts if Windows rejects a conflicting hotkey.
    pub fn update_hotkeys(
        &self,
        primary_str: &str,
        clipboard_str: &str,
        clipboard_enabled: bool,
    ) -> Result<(), String> {
        let primary = HotkeySpec::parse(primary_str)?;
        let clipboard = if clipboard_enabled && !clipboard_str.trim().is_empty() {
            Some(HotkeySpec::parse(clipboard_str)?)
        } else {
            None
        };

        if let Some(cb) = clipboard
            && cb == primary
        {
            return Err("Toggle Launcher and Clipboard History cannot use the same shortcut.".to_string());
        }

        let raw_hwnd = self.host_hwnd.load(Ordering::Acquire);
        if raw_hwnd == 0 {
            return Err("Win32 hotkey host is not initialized yet.".to_string());
        }

        let (reply_tx, reply_rx) = mpsc::channel();
        let req = HotkeyUpdateRequest {
            primary,
            primary_label: primary_str.to_string(),
            clipboard,
            clipboard_enabled,
            reply_tx,
        };

        self.update_tx
            .lock()
            .map_err(|_| "hotkey channel poisoned".to_string())?
            .send(req)
            .map_err(|_| "hotkey host thread is not running".to_string())?;

        let hwnd = HWND(raw_hwnd as *mut c_void);
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_RELOAD_HOTKEYS, WPARAM(0), LPARAM(0));
        }

        reply_rx
            .recv_timeout(Duration::from_millis(600))
            .map_err(|_| "timed out waiting for Windows hotkey registration".to_string())?
    }
}

impl Drop for HotkeyTrayHost {
    fn drop(&mut self) {
        let raw = self.host_hwnd.load(Ordering::Acquire);
        if raw != 0 {
            let hwnd = HWND(raw as *mut c_void);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_SHUTDOWN_HOST, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_win32_host(
    primary_hotkey: HotkeySpec,
    primary_label: String,
    clipboard_hotkey: Option<HotkeySpec>,
    clipboard_enabled: bool,
    tx: Sender<AppEvent>,
    ctx: egui::Context,
    update_rx: Receiver<HotkeyUpdateRequest>,
    host_hwnd_slot: Arc<AtomicIsize>,
) {
    unsafe {
        let Ok(hmodule) = GetModuleHandleW(None) else {
            return;
        };

        let class_name = win32::TRAY_HOST_CLASS_NAME;
        let wnd_class = WNDCLASSW {
            lpfnWndProc: Some(host_wnd_proc),
            hInstance: hmodule.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wnd_class);

        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("Darkcast host"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hmodule.into()),
            None,
        ) else {
            return;
        };

        let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));
        let wake_existing_msg = RegisterWindowMessageW(win32::WAKE_EXISTING_MSG_NAME);
        let tray_icon = win32::create_tray_hicon();
        let state = Box::new(HostState {
            tx,
            ctx,
            update_rx,
            primary_hotkey,
            primary_label: primary_label.clone(),
            clipboard_hotkey,
            clipboard_enabled,
            taskbar_created_msg,
            wake_existing_msg,
            tray_icon,
        });
        let state_ptr = Box::into_raw(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        host_hwnd_slot.store(hwnd.0 as isize, Ordering::Release);

        let _ = RegisterHotKey(
            Some(hwnd),
            HOTKEY_ID_TOGGLE,
            primary_hotkey.modifiers,
            primary_hotkey.vk,
        );

        if let Some(cb_hk) = clipboard_hotkey {
            let _ = RegisterHotKey(Some(hwnd), HOTKEY_ID_CLIPBOARD, cb_hk.modifiers, cb_hk.vk);
        }

        add_or_update_tray_icon(hwnd, tray_icon, &primary_label, true);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID_TOGGLE);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID_CLIPBOARD);
        remove_tray_icon(hwnd);
        if let Some(icon) = tray_icon {
            let _ = DestroyIcon(icon);
        }

        host_hwnd_slot.store(0, Ordering::Release);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(state_ptr));
    }
}

unsafe fn apply_hotkey_update(hwnd: HWND, state: &mut HostState, req: HotkeyUpdateRequest) {
    let old_primary = state.primary_hotkey;
    let old_clipboard = state.clipboard_hotkey;

    let result: Result<(), String> = (|| {
        // 1. Update primary toggle hotkey if changed.
        if req.primary != old_primary {
            unsafe {
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID_TOGGLE);
                if RegisterHotKey(
                    Some(hwnd),
                    HOTKEY_ID_TOGGLE,
                    req.primary.modifiers,
                    req.primary.vk,
                )
                .is_err()
                {
                    let _ = RegisterHotKey(
                        Some(hwnd),
                        HOTKEY_ID_TOGGLE,
                        old_primary.modifiers,
                        old_primary.vk,
                    );
                    return Err(format!(
                        "Windows rejected '{}': another application already owns this shortcut.",
                        req.primary_label
                    ));
                }
            }
            state.primary_hotkey = req.primary;
        }

        // 2. Update secondary clipboard hotkey (unregister when disabled or cleared).
        let target_cb = if req.clipboard_enabled {
            req.clipboard
        } else {
            None
        };
        if target_cb != old_clipboard {
            unsafe {
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY_ID_CLIPBOARD);
                if let Some(cb_spec) = target_cb
                    && RegisterHotKey(
                        Some(hwnd),
                        HOTKEY_ID_CLIPBOARD,
                        cb_spec.modifiers,
                        cb_spec.vk,
                    )
                    .is_err()
                {
                    if let Some(prev_cb) = old_clipboard {
                        let _ = RegisterHotKey(
                            Some(hwnd),
                            HOTKEY_ID_CLIPBOARD,
                            prev_cb.modifiers,
                            prev_cb.vk,
                        );
                    }
                    return Err(
                        "Windows rejected the Clipboard shortcut: another application already owns it."
                            .to_string(),
                    );
                }
            }
            state.clipboard_hotkey = target_cb;
        }

        state.clipboard_enabled = req.clipboard_enabled;
        if state.primary_label != req.primary_label {
            state.primary_label = req.primary_label;
            unsafe {
                add_or_update_tray_icon(hwnd, state.tray_icon, &state.primary_label, false);
            }
        }

        Ok(())
    })();

    let _ = req.reply_tx.send(result);
}

unsafe fn add_or_update_tray_icon(
    hwnd: HWND,
    custom_icon: Option<HICON>,
    hotkey_label: &str,
    add: bool,
) {
    let icon = custom_icon
        .unwrap_or_else(|| unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() });
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAYICON,
        hIcon: icon,
        ..Default::default()
    };

    let tip_text = format!("Darkcast ({hotkey_label})");
    let tip: Vec<u16> = tip_text.encode_utf16().collect();
    let copy_len = tip.len().min(nid.szTip.len() - 1);
    nid.szTip[..copy_len].copy_from_slice(&tip[..copy_len]);

    unsafe {
        let _ = Shell_NotifyIconW(if add { NIM_ADD } else { NIM_MODIFY }, &nid);
    }
}

unsafe fn remove_tray_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

unsafe fn show_tray_menu(hwnd: HWND, clipboard_enabled: bool) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };

        let _ = AppendMenuW(menu, MF_STRING, MENU_SHOW, w!("Show Palette"));
        if clipboard_enabled {
            let _ = AppendMenuW(menu, MF_STRING, MENU_CLIPBOARD, w!("Clipboard History"));
        }
        let _ = AppendMenuW(menu, MF_STRING, MENU_SETTINGS, w!("Settings..."));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, MENU_REINDEX, w!("Re-index Apps"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN_CONFIG, w!("Open Config File"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("Quit Darkcast"));

        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() {
            let _ = SetForegroundWindow(hwnd);
            let _ = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                Some(0),
                hwnd,
                None,
            );
        }

        let _ = DestroyMenu(menu);
    }
}

fn dispatch_event(state: &HostState, event: AppEvent) {
    // Grant foreground activation rights from the hotkey/tray thread so the UI window can take focus.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let _ = state.tx.send(event);
    state.ctx.request_repaint();
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HostState };

    if !state_ptr.is_null() {
        let state = unsafe { &mut *state_ptr };

        if state.taskbar_created_msg != 0 && msg == state.taskbar_created_msg {
            let label = state.primary_label.clone();
            let icon = state.tray_icon;
            unsafe {
                add_or_update_tray_icon(hwnd, icon, &label, true);
            }
            return LRESULT(0);
        }

        if state.wake_existing_msg != 0 && msg == state.wake_existing_msg {
            dispatch_event(state, AppEvent::ShowPalette);
            return LRESULT(0);
        }

        match msg {
            WM_HOTKEY => {
                match wparam.0 as i32 {
                    HOTKEY_ID_TOGGLE => dispatch_event(state, AppEvent::TogglePalette),
                    HOTKEY_ID_CLIPBOARD if state.clipboard_enabled => {
                        dispatch_event(state, AppEvent::OpenClipboard);
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_RELOAD_HOTKEYS => {
                while let Ok(req) = state.update_rx.try_recv() {
                    unsafe {
                        apply_hotkey_update(hwnd, state, req);
                    }
                }
                return LRESULT(0);
            }
            WM_TRAYICON => {
                let mouse_msg = (lparam.0 & 0xFFFF) as u32;
                match mouse_msg {
                    WM_LBUTTONUP => dispatch_event(state, AppEvent::TogglePalette),
                    WM_RBUTTONUP => unsafe {
                        show_tray_menu(hwnd, state.clipboard_enabled);
                    },
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_COMMAND => {
                let cmd = wparam.0 & 0xFFFF;
                match cmd {
                    MENU_SHOW => dispatch_event(state, AppEvent::ShowPalette),
                    MENU_CLIPBOARD if state.clipboard_enabled => {
                        dispatch_event(state, AppEvent::OpenClipboard);
                    }
                    MENU_SETTINGS => dispatch_event(state, AppEvent::OpenSettings),
                    MENU_REINDEX => dispatch_event(state, AppEvent::ReindexApps),
                    MENU_OPEN_CONFIG => dispatch_event(state, AppEvent::OpenConfig),
                    MENU_QUIT => dispatch_event(state, AppEvent::Quit),
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_SHUTDOWN_HOST => {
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
