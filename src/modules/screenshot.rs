use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::{ExtendedColorType, ImageEncoder};

use crate::config::{ScreenshotConfig, ScreenshotFormat};
use crate::icons::expand_env_vars;
use crate::modules::{
    LauncherModule, ModuleAction, ModuleDescriptor, ModuleResult, ModuleResultKind,
};
use crate::overlay::{
    CroppedRgbaImage, ModuleHotkeyHandle, ModuleHotkeyRuntime, capture_region_interactive,
    try_acquire_overlay,
};
use crate::win32;

const HOTKEY_ID_SCREENSHOT: i32 = 301;

struct ScreenshotHostState {
    config: ScreenshotConfig,
    active_hotkey: Option<ModuleHotkeyHandle>,
}

static HOST_STATE: OnceLock<Mutex<ScreenshotHostState>> = OnceLock::new();

fn host_mutex() -> &'static Mutex<ScreenshotHostState> {
    HOST_STATE.get_or_init(|| {
        Mutex::new(ScreenshotHostState {
            config: ScreenshotConfig::default(),
            active_hotkey: None,
        })
    })
}

/// Supplies `[screenshot]` config to the host slot without spawning threads or registering hotkeys.
pub fn configure_host(config: ScreenshotConfig) {
    if let Ok(mut guard) = host_mutex().lock() {
        guard.config = config;
    }
}

/// Updates `[screenshot]` settings live; dynamically rebinds the global hotkey if `rebind_hotkey` is true.
pub fn update_live_config(
    new_config: ScreenshotConfig,
    rebind_hotkey: bool,
) -> Result<(), String> {
    let active = {
        let Ok(mut guard) = host_mutex().lock() else {
            return Err("screenshot host lock poisoned".to_string());
        };
        guard.config = new_config.clone();
        guard.active_hotkey.clone()
    };

    if rebind_hotkey && let Some(handle) = active {
        return handle.update_hotkey(new_config.hotkey);
    }
    Ok(())
}

fn current_config() -> ScreenshotConfig {
    host_mutex()
        .lock()
        .map(|g| g.config.clone())
        .unwrap_or_default()
}

fn on_hotkey_pressed() {
    trigger_capture(0);
}

/// Pluggable Region Screenshot module (`default_enabled: false`, zero RAM & zero hotkeys when off).
pub struct ScreenshotModule {
    runtime: Option<ModuleHotkeyRuntime>,
}

impl ScreenshotModule {
    pub const DESCRIPTOR: ModuleDescriptor = ModuleDescriptor {
        id: "screenshot",
        name: "Region Screenshot",
        description: "Capture a screen region to disk and clipboard",
        slash_command: Some("ss"),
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

impl Drop for ScreenshotModule {
    fn drop(&mut self) {
        self.on_disable();
    }
}

impl LauncherModule for ScreenshotModule {
    fn on_enable(&mut self) {
        if self.runtime.is_none() {
            let cfg = current_config();
            let (rt, handle) = ModuleHotkeyRuntime::start(
                "darkcast-screenshot-hotkey",
                HOTKEY_ID_SCREENSHOT,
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
            title: "Capture Screen Region".to_string(),
            subtitle: format!(
                "Freeze screen, drag to select · Saves {} to {}",
                cfg.format.label(),
                cfg.save_dir
            ),
            badge: "Screenshot".to_string(),
            kind: ModuleResultKind::Standard,
            preview: None,
            score: 100_000,
        }]
    }

    fn execute(&mut self, action_id: &str) -> ModuleAction {
        if action_id == "capture" {
            // Wait ~120ms so Darkcast finishes cloaking and hiding before capturing the desktop.
            trigger_capture(120);
            ModuleAction::Hide
        } else {
            ModuleAction::None
        }
    }
}

/// Spawns a transient thread using the shared `overlay.rs` region selector to capture, save, and copy.
pub fn trigger_capture(delay_ms: u64) {
    let Some(guard) = try_acquire_overlay() else {
        return;
    };

    let cfg = current_config();
    let _ = thread::Builder::new()
        .name("darkcast-screenshot-capture".to_string())
        .spawn(move || {
            let _overlay_guard = guard;
            if delay_ms > 0 {
                thread::sleep(Duration::from_millis(delay_ms));
            }
            run_capture_flow(&cfg);
        });
}

fn run_capture_flow(config: &ScreenshotConfig) {
    let Some(cropped) = capture_region_interactive(
        "Drag to select region  ·  Esc or Right-Click to cancel",
    ) else {
        return;
    };

    // 1. Copy cropped BGRA directly to Windows clipboard as CF_DIB.
    let _ = win32::set_clipboard_dib_bgra(cropped.width, cropped.height, &cropped.bgra);

    // 2. Encode & save to configured directory in PNG, JPG, or WebP.
    let expanded_dir = expand_env_vars(config.save_dir.trim());
    let save_dir = if expanded_dir.is_empty() {
        PathBuf::from(ScreenshotConfig::default_save_dir())
    } else {
        PathBuf::from(expanded_dir)
    };
    let _ = save_screenshot(&save_dir, config.format, &cropped);
}

fn build_output_path(save_dir: &Path, format: ScreenshotFormat, timestamp: &str) -> PathBuf {
    let ext = format.extension();
    let base = save_dir.join(format!("Darkcast_{timestamp}.{ext}"));
    if !base.exists() {
        return base;
    }
    for n in 1..1000 {
        let candidate = save_dir.join(format!("Darkcast_{timestamp}_{n}.{ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    base
}

fn save_screenshot(
    save_dir: &Path,
    format: ScreenshotFormat,
    cropped: &CroppedRgbaImage,
) -> Result<PathBuf, String> {
    fs::create_dir_all(save_dir).map_err(|e| format!("failed to create save_dir: {e}"))?;
    let timestamp = win32::local_timestamp_filename_part();
    let path = build_output_path(save_dir, format, &timestamp);
    encode_cropped_to_file(&path, format, cropped)?;
    Ok(path)
}

fn encode_cropped_to_file(
    path: &Path,
    format: ScreenshotFormat,
    cropped: &CroppedRgbaImage,
) -> Result<(), String> {
    let rgb = cropped.to_rgb();
    let file = File::create(path).map_err(|e| format!("failed to create file: {e}"))?;
    let writer = BufWriter::new(file);

    match format {
        ScreenshotFormat::Png => PngEncoder::new(writer)
            .write_image(&rgb, cropped.width, cropped.height, ExtendedColorType::Rgb8)
            .map_err(|e| format!("PNG encode failed: {e}")),
        ScreenshotFormat::Jpg => JpegEncoder::new_with_quality(writer, 92)
            .write_image(&rgb, cropped.width, cropped.height, ExtendedColorType::Rgb8)
            .map_err(|e| format!("JPG encode failed: {e}")),
        ScreenshotFormat::Webp => WebPEncoder::new_lossless(writer)
            .write_image(&rgb, cropped.width, cropped.height, ExtendedColorType::Rgb8)
            .map_err(|e| format!("WebP encode failed: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{CommandRoute, CommandRouter};
    use crate::config::Config;
    use crate::modules::ModuleRegistry;
    use crate::overlay::PixelRect;

    #[test]
    fn crop_and_encode_png_jpg_webp_formats() {
        let mut full = vec![0u8; 4 * 4 * 4];
        for y in 0..4usize {
            for x in 0..4usize {
                let off = (y * 4 + x) * 4;
                full[off] = if x >= 2 && y >= 2 { 46 } else { 20 };
                full[off + 1] = if x >= 2 && y >= 2 { 16 } else { 20 };
                full[off + 2] = if x >= 2 && y >= 2 { 200 } else { 20 };
                full[off + 3] = 255;
            }
        }

        let cropped =
            CroppedRgbaImage::crop_from_bgra(&full, 4, PixelRect { x: 2, y: 2, w: 2, h: 2 });
        assert_eq!(cropped.bgra.len(), 2 * 2 * 4);
        assert_eq!(&cropped.bgra[0..4], &[46, 16, 200, 255]);

        let dir = std::env::temp_dir().join(format!("darkcast_ss_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let png_path = dir.join("test.png");
        encode_cropped_to_file(&png_path, ScreenshotFormat::Png, &cropped).unwrap();
        let png_bytes = fs::read(&png_path).unwrap();
        assert_eq!(&png_bytes[0..4], &[0x89, b'P', b'N', b'G']);

        let jpg_path = dir.join("test.jpg");
        encode_cropped_to_file(&jpg_path, ScreenshotFormat::Jpg, &cropped).unwrap();
        let jpg_bytes = fs::read(&jpg_path).unwrap();
        assert_eq!(&jpg_bytes[0..3], &[0xFF, 0xD8, 0xFF]);

        let webp_path = dir.join("test.webp");
        encode_cropped_to_file(&webp_path, ScreenshotFormat::Webp, &cropped).unwrap();
        let webp_bytes = fs::read(&webp_path).unwrap();
        assert_eq!(&webp_bytes[0..4], b"RIFF");
        assert_eq!(&webp_bytes[8..12], b"WEBP");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn screenshot_module_is_disabled_by_default_and_hidden_from_commands() {
        let cfg = Config::default();
        let mut reg = ModuleRegistry::new();
        reg.register(ScreenshotModule::DESCRIPTOR, &cfg);

        assert!(!reg.is_enabled("screenshot"));
        assert!(reg.query_slash("ss", "").is_none());

        let mut router = CommandRouter::new();
        let CommandRoute::Picker(items) = router.route("/", &reg) else {
            panic!("bare `/` should return Picker");
        };
        assert!(!items.iter().any(|c| c.slash == "/ss"));
    }
}
