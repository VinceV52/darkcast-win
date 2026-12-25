use std::collections::HashMap;
use std::env;
use std::ffi::c_void;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, SelectObject,
};
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::{
    ExtractIconExW, IShellLinkW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW,
    SLGP_RAWPATH, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx, HICON};
use windows::core::{Interface, PCWSTR};

use crate::win32;

pub const ICON_SIZE: usize = 32;
const MAX_CACHED_ICONS: usize = 128;

pub struct DecodedIcon {
    pub width: usize,
    pub height: usize,
    pub rgba_premultiplied: Vec<u8>,
}

enum IconState {
    Pending,
    Ready(egui::TextureHandle),
    Failed,
}

struct CacheEntry {
    state: IconState,
    last_used: u64,
}

/// Reusable COM helper living on the icon worker thread to resolve `.lnk` icon sources
/// without baking in the Windows shortcut arrow overlay.
struct LnkIconResolver {
    shell_link: IShellLinkW,
    persist_file: IPersistFile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedLnkIconSource {
    /// Explicit `IconLocation` path + icon index, if declared by the shortcut.
    icon_location: Option<(PathBuf, i32)>,
    /// Resolved target executable/file/folder path, if available.
    target_path: Option<PathBuf>,
}

impl LnkIconResolver {
    fn new() -> Option<Self> {
        unsafe {
            let shell_link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
            let persist_file: IPersistFile = shell_link.cast().ok()?;
            Some(Self {
                shell_link,
                persist_file,
            })
        }
    }

    fn resolve(&self, lnk_path: &Path) -> Option<ResolvedLnkIconSource> {
        let wide = win32::path_to_wide_null(lnk_path);
        unsafe {
            self.persist_file
                .Load(PCWSTR::from_raw(wide.as_ptr()), STGM_READ)
                .ok()?;

            // 1. Check explicit IconLocation (commonly set by Steam, Electron, and custom apps).
            let mut icon_buf = [0u16; 520];
            let mut icon_idx: i32 = 0;
            let icon_location = if self
                .shell_link
                .GetIconLocation(&mut icon_buf, &mut icon_idx)
                .is_ok()
            {
                let raw = utf16_slice_to_string(&icon_buf);
                let expanded = expand_env_vars(raw.trim());
                if !expanded.is_empty() {
                    Some((PathBuf::from(expanded), icon_idx))
                } else {
                    None
                }
            } else {
                None
            };

            // 2. Resolve the shortcut's target path (try standard path first, then raw path).
            let mut target_buf = [0u16; 520];
            let mut raw_target = String::new();
            if self
                .shell_link
                .GetPath(&mut target_buf, null_mut(), 0)
                .is_ok()
            {
                raw_target = utf16_slice_to_string(&target_buf);
            }
            if raw_target.trim().is_empty()
                && self
                    .shell_link
                    .GetPath(&mut target_buf, null_mut(), SLGP_RAWPATH.0 as u32)
                    .is_ok()
            {
                raw_target = utf16_slice_to_string(&target_buf);
            }

            let target_path = {
                let expanded = expand_env_vars(raw_target.trim());
                if !expanded.is_empty() {
                    Some(PathBuf::from(expanded))
                } else {
                    None
                }
            };

            Some(ResolvedLnkIconSource {
                icon_location,
                target_path,
            })
        }
    }
}

/// Asynchronous, bounded-memory Windows application icon extractor and `egui` texture cache.
pub struct IconCache {
    request_tx: Option<Sender<PathBuf>>,
    result_rx: Receiver<(PathBuf, Option<DecodedIcon>)>,
    entries: HashMap<PathBuf, CacheEntry>,
    tick: u64,
    worker: Option<JoinHandle<()>>,
}

impl IconCache {
    pub fn new(ctx: egui::Context) -> Self {
        let (request_tx, request_rx) = mpsc::channel::<PathBuf>();
        let (result_tx, result_rx) = mpsc::channel::<(PathBuf, Option<DecodedIcon>)>();

        let worker = thread::Builder::new()
            .name("tinycast-icons".to_string())
            .spawn(move || {
                unsafe {
                    let com_init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                    let resolver = LnkIconResolver::new();
                    while let Ok(path) = request_rx.recv() {
                        let decoded = extract_icon_rgba_with_resolver(&path, resolver.as_ref());
                        if result_tx.send((path, decoded)).is_err() {
                            break;
                        }
                        ctx.request_repaint();
                    }
                    drop(resolver);
                    if com_init.is_ok() {
                        CoUninitialize();
                    }
                }
            })
            .ok();

        Self {
            request_tx: Some(request_tx),
            result_rx,
            entries: HashMap::with_capacity(64),
            tick: 0,
            worker,
        }
    }

    /// Uploads any newly extracted icons as GPU textures and enforces the LRU cache cap.
    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Ok((path, decoded)) = self.result_rx.try_recv() {
            self.tick = self.tick.wrapping_add(1);
            let state = match decoded {
                Some(icon) => {
                    let image = egui::ColorImage::from_rgba_premultiplied(
                        [icon.width, icon.height],
                        &icon.rgba_premultiplied,
                    );
                    let tex_name = format!("app-icon:{}", path.display());
                    let handle = ctx.load_texture(tex_name, image, egui::TextureOptions::LINEAR);
                    IconState::Ready(handle)
                }
                None => IconState::Failed,
            };

            self.entries.insert(
                path,
                CacheEntry {
                    state,
                    last_used: self.tick,
                },
            );
        }

        self.evict_if_needed();
    }

    /// Returns a cached texture ID for `path`, or queues an asynchronous extraction on first sight.
    pub fn get_or_request(&mut self, path: &Path) -> Option<egui::TextureId> {
        self.tick = self.tick.wrapping_add(1);
        let now = self.tick;

        if let Some(entry) = self.entries.get_mut(path) {
            entry.last_used = now;
            return match &entry.state {
                IconState::Ready(handle) => Some(handle.id()),
                IconState::Pending | IconState::Failed => None,
            };
        }

        let owned = path.to_path_buf();
        self.entries.insert(
            owned.clone(),
            CacheEntry {
                state: IconState::Pending,
                last_used: now,
            },
        );
        if let Some(tx) = &self.request_tx {
            let _ = tx.send(owned);
        }
        None
    }

    fn evict_if_needed(&mut self) {
        while self.entries.len() > MAX_CACHED_ICONS {
            let oldest = self
                .entries
                .iter()
                .filter(|(_, e)| !matches!(e.state, IconState::Pending))
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone());

            if let Some(key) = oldest {
                self.entries.remove(&key);
            } else {
                break;
            }
        }
    }
}

impl Drop for IconCache {
    fn drop(&mut self) {
        self.request_tx.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

/// Extracts an arrow-free 32x32 premultiplied RGBA icon for any `.lnk`, `.exe`, `.ico`, file, or folder.
#[cfg(test)]
pub fn extract_icon_rgba(path: &Path) -> Option<DecodedIcon> {
    unsafe {
        let com_init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let resolver = LnkIconResolver::new();
        let res = extract_icon_rgba_with_resolver(path, resolver.as_ref());
        drop(resolver);
        if com_init.is_ok() {
            CoUninitialize();
        }
        res
    }
}

fn extract_icon_rgba_with_resolver(
    path: &Path,
    resolver: Option<&LnkIconResolver>,
) -> Option<DecodedIcon> {
    let hicon = resolve_hicon_arrow_free(path, resolver)?;

    let result = hicon_to_rgba_premultiplied(hicon, ICON_SIZE);
    unsafe {
        let _ = DestroyIcon(hicon);
    }

    result.map(|rgba_premultiplied| DecodedIcon {
        width: ICON_SIZE,
        height: ICON_SIZE,
        rgba_premultiplied,
    })
}

/// Resolves an `HICON` avoiding the Windows shortcut arrow overlay:
/// 1. For `.url`: extract directly from the INI's `IconFile=` + `IconIndex=` (Steam/Epic game icons).
/// 2. For `.lnk`: extract from explicit `IconLocation` first, then from the resolved target `.exe`/file/folder.
/// 3. Only fall back to `SHGetFileInfoW` on the shortcut file itself if resolution fails.
fn resolve_hicon_arrow_free(path: &Path, resolver: Option<&LnkIconResolver>) -> Option<HICON> {
    let ext_lower = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);

    if ext_lower.as_deref() == Some("url") {
        if let Some(parsed) = crate::indexer::parse_url_shortcut(path)
            && let Some(icon_path) = parsed.icon_file
            && icon_path.exists()
        {
            let wide_icon = win32::path_to_wide_null(&icon_path);
            if let Some(h) = extract_hicon_by_index(&wide_icon, parsed.icon_index) {
                return Some(h);
            }
            if parsed.icon_index == 0
                && let Some(h) = extract_hicon_shgetfileinfo(&wide_icon)
            {
                return Some(h);
            }
        }
        let wide_url = win32::path_to_wide_null(path);
        return extract_hicon_shgetfileinfo(&wide_url);
    }

    if ext_lower.as_deref() == Some("lnk") {
        if let Some(res) = resolver
            && let Some(resolved) = res.resolve(path)
        {
            // Step 1: Explicit IconLocation (.ico / .exe / .dll + index).
            if let Some((icon_path, icon_index)) = &resolved.icon_location
                && icon_path.exists()
            {
                let wide_icon = win32::path_to_wide_null(icon_path);
                if let Some(h) = extract_hicon_by_index(&wide_icon, *icon_index) {
                    return Some(h);
                }
                if *icon_index == 0
                    && let Some(h) = extract_hicon_shgetfileinfo(&wide_icon)
                {
                    return Some(h);
                }
            }

            // Step 2: Resolved target .exe / file / folder (never a .lnk -> zero shortcut arrow).
            if let Some(target_path) = &resolved.target_path
                && target_path.exists()
                && let Some(h) = extract_hicon_direct_target(target_path)
            {
                return Some(h);
            }
        }

        // Step 3: Last-resort fallback for UWP / shell-only shortcuts without a file target.
        let wide_lnk = win32::path_to_wide_null(path);
        return extract_hicon_shgetfileinfo(&wide_lnk);
    }

    // Non-.lnk target (local .exe, .ico, folder, or document — e.g. from aliases or PATH).
    extract_hicon_direct_target(path)
}

fn extract_hicon_direct_target(target: &Path) -> Option<HICON> {
    let wide = win32::path_to_wide_null(target);
    let ext = target
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);

    if matches!(ext.as_deref(), Some("exe" | "ico" | "dll"))
        && let Some(h) = extract_hicon_by_index(&wide, 0)
    {
        return Some(h);
    }

    extract_hicon_shgetfileinfo(&wide)
}

fn extract_hicon_by_index(wide_path: &[u16], icon_index: i32) -> Option<HICON> {
    let mut large = HICON::default();
    let count = unsafe {
        ExtractIconExW(
            PCWSTR::from_raw(wide_path.as_ptr()),
            icon_index,
            Some(&mut large),
            None,
            1,
        )
    };
    if count > 0 && !large.is_invalid() {
        Some(large)
    } else {
        None
    }
}

fn extract_hicon_shgetfileinfo(wide_path: &[u16]) -> Option<HICON> {
    let mut sfi = SHFILEINFOW::default();
    let res = unsafe {
        SHGetFileInfoW(
            PCWSTR::from_raw(wide_path.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut sfi),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    if res != 0 && !sfi.hIcon.is_invalid() {
        Some(sfi.hIcon)
    } else {
        None
    }
}

fn utf16_slice_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Expands `%ENV_VAR%` tokens commonly found in Windows `.lnk` `IconLocation` and target paths.
pub fn expand_env_vars(input: &str) -> String {
    if !input.contains('%') {
        return input.to_string();
    }

    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];
        if let Some(end) = after_start.find('%') {
            let var_name = &after_start[..end];
            if !var_name.is_empty()
                && let Ok(val) = env::var(var_name)
            {
                out.push_str(&val);
            } else {
                out.push('%');
                out.push_str(var_name);
                out.push('%');
            }
            rest = &after_start[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

fn hicon_to_rgba_premultiplied(hicon: HICON, size: usize) -> Option<Vec<u8>> {
    let black_bgra = render_hicon_on_fill(hicon, size, 0x0000_0000)?;

    let has_native_alpha = black_bgra.as_chunks::<4>().0.iter().any(|px| px[3] != 0);
    let rgba = if has_native_alpha {
        convert_premultiplied_bgra_to_rgba(&black_bgra)
    } else {
        let white_bgra = render_hicon_on_fill(hicon, size, 0xFFFF_FFFF)?;
        recover_premultiplied_from_two_pass(&black_bgra, &white_bgra)
    };

    if rgba.as_chunks::<4>().0.iter().any(|px| px[3] != 0) {
        Some(rgba)
    } else {
        None
    }
}

fn render_hicon_on_fill(hicon: HICON, size: usize, fill_bgra: u32) -> Option<Vec<u8>> {
    unsafe {
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return None;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                biHeight: -(size as i32), // Top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut c_void = null_mut();
        let Ok(hbm) = CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(hdc);
            return None;
        };

        if bits.is_null() {
            let _ = DeleteObject(hbm.into());
            let _ = DeleteDC(hdc);
            return None;
        }

        let old_obj = SelectObject(hdc, hbm.into());
        let pixel_count = size * size;
        let pixel_slice = std::slice::from_raw_parts_mut(bits.cast::<u32>(), pixel_count);
        pixel_slice.fill(fill_bgra);

        let drawn = DrawIconEx(
            hdc,
            0,
            0,
            hicon,
            size as i32,
            size as i32,
            0,
            None,
            DI_NORMAL,
        )
        .is_ok();

        let out = if drawn {
            let bytes = std::slice::from_raw_parts(bits.cast::<u8>(), pixel_count * 4);
            Some(bytes.to_vec())
        } else {
            None
        };

        let _ = SelectObject(hdc, old_obj);
        let _ = DeleteObject(hbm.into());
        let _ = DeleteDC(hdc);

        out
    }
}

fn convert_premultiplied_bgra_to_rgba(bgra: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(bgra.len());
    for px in bgra.as_chunks::<4>().0 {
        let a = px[3];
        let r = px[2].min(a);
        let g = px[1].min(a);
        let b = px[0].min(a);
        rgba.extend_from_slice(&[r, g, b, a]);
    }
    rgba
}

fn recover_premultiplied_from_two_pass(black_bgra: &[u8], white_bgra: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(black_bgra.len());
    for (b_px, w_px) in black_bgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(white_bgra.as_chunks::<4>().0)
    {
        let diff_b = i32::from(w_px[0]) - i32::from(b_px[0]);
        let diff_g = i32::from(w_px[1]) - i32::from(b_px[1]);
        let diff_r = i32::from(w_px[2]) - i32::from(b_px[2]);
        let inv_alpha = ((diff_r + diff_g + diff_b + 1) / 3).clamp(0, 255);
        let a = (255 - inv_alpha) as u8;
        let r = b_px[2].min(a);
        let g = b_px[1].min(a);
        let b = b_px[0].min(a);
        rgba.extend_from_slice(&[r, g, b, a]);
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_windows_env_vars_in_icon_locations() {
        let expanded = expand_env_vars(r"%SystemRoot%\System32\shell32.dll");
        assert!(!expanded.contains("%SystemRoot%"));
        assert!(expanded.to_ascii_lowercase().ends_with(r"\system32\shell32.dll"));

        assert_eq!(expand_env_vars(r"C:\Apps\plain.ico"), r"C:\Apps\plain.ico");
    }

    #[test]
    fn two_pass_recovery_handles_transparent_opaque_and_semi_transparent() {
        let black = [
            0, 0, 0, 0, // transparent
            0, 0, 200, 0, // opaque red
            128, 128, 128, 0, // 50% white
        ];
        let white = [
            255, 255, 255, 255, // transparent
            0, 0, 200, 255, // opaque red
            255, 255, 255, 255, // 50% white
        ];

        let out = recover_premultiplied_from_two_pass(&black, &white);
        assert_eq!(&out[0..4], &[0, 0, 0, 0]);
        assert_eq!(&out[4..8], &[200, 0, 0, 255]);
        assert_eq!(&out[8..12], &[128, 128, 128, 128]);
    }

    #[test]
    fn extracts_windows_system_exe_and_folder_icons() {
        let Some(system_root) = std::env::var_os("SystemRoot").map(PathBuf::from) else {
            return;
        };

        let explorer = system_root.join("explorer.exe");
        if explorer.exists() {
            let icon = extract_icon_rgba(&explorer).expect("explorer.exe should yield an icon");
            assert_eq!(icon.width, ICON_SIZE);
            assert_eq!(icon.height, ICON_SIZE);
            assert!(
                icon.rgba_premultiplied
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p[3] > 0)
            );
        }

        if system_root.exists() {
            let folder_icon =
                extract_icon_rgba(&system_root).expect("folder should yield an icon");
            assert!(
                folder_icon
                    .rgba_premultiplied
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p[3] > 0)
            );
        }
    }
}
