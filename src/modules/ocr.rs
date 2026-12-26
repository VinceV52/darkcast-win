use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

use crate::config::OcrConfig;
use crate::modules::{
    LauncherModule, ModuleAction, ModuleDescriptor, ModuleResult, ModuleResultKind,
};
use crate::overlay::{
    CroppedRgbaImage, ModuleHotkeyHandle, ModuleHotkeyRuntime, capture_region_interactive,
    try_acquire_overlay,
};
use crate::win32;

const HOTKEY_ID_OCR: i32 = 303;

struct OcrHostState {
    config: OcrConfig,
    active_hotkey: Option<ModuleHotkeyHandle>,
}

static HOST_STATE: OnceLock<Mutex<OcrHostState>> = OnceLock::new();

fn host_mutex() -> &'static Mutex<OcrHostState> {
    HOST_STATE.get_or_init(|| {
        Mutex::new(OcrHostState {
            config: OcrConfig::default(),
            active_hotkey: None,
        })
    })
}

pub fn configure_host(config: OcrConfig) {
    if let Ok(mut guard) = host_mutex().lock() {
        guard.config = config;
    }
}

pub fn update_live_config(new_config: OcrConfig, rebind_hotkey: bool) -> Result<(), String> {
    let active = {
        let Ok(mut guard) = host_mutex().lock() else {
            return Err("ocr host lock poisoned".to_string());
        };
        guard.config = new_config.clone();
        guard.active_hotkey.clone()
    };

    if rebind_hotkey && let Some(handle) = active {
        return handle.update_hotkey(new_config.hotkey);
    }
    Ok(())
}

fn current_config() -> OcrConfig {
    host_mutex()
        .lock()
        .map(|g| g.config.clone())
        .unwrap_or_default()
}

fn on_hotkey_pressed() {
    trigger_ocr(0);
}

/// Pluggable Native Windows OCR module (`default_enabled: false`, zero RAM & zero hotkeys when off).
pub struct OcrModule {
    runtime: Option<ModuleHotkeyRuntime>,
}

impl OcrModule {
    pub const DESCRIPTOR: ModuleDescriptor = ModuleDescriptor {
        id: "ocr",
        name: "Screen OCR",
        description: "Extract text from any screen region using native Windows OCR",
        slash_command: Some("ocr"),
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

impl Drop for OcrModule {
    fn drop(&mut self) {
        self.on_disable();
    }
}

impl LauncherModule for OcrModule {
    fn on_enable(&mut self) {
        if self.runtime.is_none() {
            let cfg = current_config();
            let (rt, handle) = ModuleHotkeyRuntime::start(
                "darkcast-ocr-hotkey",
                HOTKEY_ID_OCR,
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
        vec![ModuleResult {
            module_id: Self::DESCRIPTOR.id,
            action_id: "capture".to_string(),
            title: "Extract Screen Text (OCR)".to_string(),
            subtitle: "Drag to select text · Native Windows OCR copies result to clipboard"
                .to_string(),
            badge: "OCR".to_string(),
            kind: ModuleResultKind::Standard,
            preview: None,
            score: 100_000,
        }]
    }

    fn execute(&mut self, action_id: &str) -> ModuleAction {
        if action_id == "capture" {
            // Wait ~120ms so Darkcast finishes cloaking and hiding before capturing the desktop.
            trigger_ocr(120);
            ModuleAction::Hide
        } else {
            ModuleAction::None
        }
    }
}

/// Spawns a transient thread to select a screen region, run native Windows OCR, and copy text.
pub fn trigger_ocr(delay_ms: u64) {
    let Some(guard) = try_acquire_overlay() else {
        return;
    };

    let _ = thread::Builder::new()
        .name("darkcast-ocr-capture".to_string())
        .spawn(move || {
            let _overlay_guard = guard;
            if delay_ms > 0 {
                thread::sleep(Duration::from_millis(delay_ms));
            }
            run_ocr_flow();
        });
}

fn run_ocr_flow() {
    let Some(cropped) = capture_region_interactive(
        "Drag to select text for OCR  ·  Esc or Right-Click to cancel",
    ) else {
        return;
    };

    if let Ok(text) = recognize_bgra_text(&cropped) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            let _ = win32::set_clipboard_text(trimmed);
        }
    }
}

/// Runs native WinRT `Windows::Media::Ocr::OcrEngine` on a cropped top-down 32-bit BGRA image.
pub fn recognize_bgra_text(image: &CroppedRgbaImage) -> Result<String, String> {
    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(2600);
    if image.width < 2 || image.height < 2 || image.width > max_dim || image.height > max_dim {
        return Err("image dimensions outside Windows OCR limits".to_string());
    }

    let expected_len = (image.width as usize) * (image.height as usize) * 4;
    if image.bgra.len() < expected_len {
        return Err("invalid BGRA buffer length".to_string());
    }

    let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }
    let _com_guard = ComGuard(com_hr.is_ok());

    let engine = create_ocr_engine()?;

    let writer = DataWriter::new().map_err(|e| format!("DataWriter::new failed: {e}"))?;
    writer
        .WriteBytes(&image.bgra[..expected_len])
        .map_err(|e| format!("DataWriter::WriteBytes failed: {e}"))?;
    let buffer = writer
        .DetachBuffer()
        .map_err(|e| format!("DataWriter::DetachBuffer failed: {e}"))?;

    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        image.width as i32,
        image.height as i32,
    )
    .map_err(|e| format!("SoftwareBitmap::CreateCopyFromBuffer failed: {e}"))?;

    let ocr_result = engine
        .RecognizeAsync(&bitmap)
        .map_err(|e| format!("OcrEngine::RecognizeAsync failed: {e}"))?
        .join()
        .map_err(|e| format!("OcrEngine async join failed: {e}"))?;

    // Join recognized lines with CRLF so multi-line text preserves structure on Windows.
    if let Ok(lines) = ocr_result.Lines() {
        let mut extracted = Vec::new();
        for line in lines {
            if let Ok(line_text) = line.Text() {
                let s = line_text.to_string();
                if !s.is_empty() {
                    extracted.push(s);
                }
            }
        }
        if !extracted.is_empty() {
            return Ok(extracted.join("\r\n"));
        }
    }

    ocr_result
        .Text()
        .map(|s| s.to_string())
        .map_err(|e| format!("OcrResult::Text failed: {e}"))
}

fn create_ocr_engine() -> Result<OcrEngine, String> {
    OcrEngine::TryCreateFromUserProfileLanguages()
        .map_err(|e| format!("Windows OCR engine unavailable for user profile languages: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{CommandRoute, CommandRouter};
    use crate::config::Config;
    use crate::modules::ModuleRegistry;

    #[test]
    fn ocr_module_is_disabled_by_default_and_hidden_from_commands() {
        let cfg = Config::default();
        let mut reg = ModuleRegistry::new();
        reg.register(OcrModule::DESCRIPTOR, &cfg);

        assert!(!reg.is_enabled("ocr"));
        assert!(reg.query_slash("ocr", "").is_none());

        let mut router = CommandRouter::new();
        let CommandRoute::Picker(items) = router.route("/", &reg) else {
            panic!("bare `/` should return Picker");
        };
        assert!(!items.iter().any(|c| c.slash == "/ocr"));
    }

    #[test]
    fn winrt_ocr_pipeline_runs_cleanly_on_blank_bitmap() {
        // 32x32 blank white BGRA image should run through WinRT OcrEngine without error
        // (on machines with at least one Windows OCR language installed) and return empty text.
        let blank = CroppedRgbaImage {
            width: 32,
            height: 32,
            bgra: vec![255u8; 32 * 32 * 4],
        };
        if let Ok(text) = recognize_bgra_text(&blank) {
            assert!(text.trim().is_empty());
        }
    }
}
