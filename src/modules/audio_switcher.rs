use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config as NucleoConfig, Matcher, Utf32Str};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, ERole, IMMDeviceEnumerator, MMDeviceEnumerator, eCommunications, eConsole,
    eMultimedia, eRender,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::core::{GUID, HRESULT, IUnknown, Interface, PCWSTR, PWSTR};

use crate::modules::{
    LauncherModule, ModuleAction, ModuleDescriptor, ModuleResult, ModuleResultKind,
};
use crate::win32;

const DEVICE_CACHE_TTL: Duration = Duration::from_secs(2);

/// Undocumented Windows `PolicyConfigClient` CLSID (`{870af99c-171d-4f9e-af0d-e63df40c2bc9}`).
const CLSID_POLICY_CONFIG_CLIENT: GUID = GUID::from_u128(0x870a_f99c_171d_4f9e_af0d_e63d_f40c_2bc9);
/// Undocumented Windows `IPolicyConfig` IID (`{f8679f50-850a-41cf-9c72-430f290290c8}`).
const IID_IPOLICY_CONFIG: GUID = GUID::from_u128(0xf867_9f50_850a_41cf_9c72_430f_2902_90c8);

/// Minimal COM vtable matching `IPolicyConfig` (Win7/Win8/Win10/Win11).
/// Slot order:
///   0..2: IUnknown (QueryInterface, AddRef, Release)
///   3..12: GetMixFormat, GetDeviceFormat, ResetDeviceFormat, SetDeviceFormat,
///          GetProcessingPeriod, SetProcessingPeriod, GetShareMode, SetShareMode,
///          GetPropertyValue, SetPropertyValue
///   13: SetDefaultEndpoint(PCWSTR wszDeviceId, ERole eRole) -> HRESULT
#[repr(C)]
struct IPolicyConfigVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    _get_mix_format: *const c_void,
    _get_device_format: *const c_void,
    _reset_device_format: *const c_void,
    _set_device_format: *const c_void,
    _get_processing_period: *const c_void,
    _set_processing_period: *const c_void,
    _get_share_mode: *const c_void,
    _set_share_mode: *const c_void,
    _get_property_value: *const c_void,
    _set_property_value: *const c_void,
    set_default_endpoint: unsafe extern "system" fn(*mut c_void, PCWSTR, ERole) -> HRESULT,
    _set_endpoint_visibility: *const c_void,
}

#[repr(C)]
struct RawPolicyConfig {
    vtbl: *const IPolicyConfigVtbl,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPlaybackDevice {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

struct AudioCacheState {
    captured_at: Option<Instant>,
    devices: Vec<AudioPlaybackDevice>,
    matcher: Matcher,
    buf: Vec<char>,
}

/// Pluggable Audio Device Switcher (`default_enabled: false`, zero COM resources held when idle).
pub struct AudioSwitcherModule {
    state: Mutex<AudioCacheState>,
}

impl AudioSwitcherModule {
    pub const DESCRIPTOR: ModuleDescriptor = ModuleDescriptor {
        id: "audio_switcher",
        name: "Audio Device Switcher",
        description: "Switch default Windows playback audio devices from the palette",
        slash_command: Some("audio"),
        default_enabled: false,
        immediate_slash: false,
        constructor: Self::build,
    };

    pub fn new() -> Self {
        Self {
            state: Mutex::new(AudioCacheState {
                captured_at: None,
                devices: Vec::new(),
                matcher: Matcher::new(NucleoConfig::DEFAULT),
                buf: Vec::with_capacity(128),
            }),
        }
    }

    fn build() -> Box<dyn LauncherModule> {
        Box::new(Self::new())
    }

    fn clear_cache(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.captured_at = None;
            guard.devices.clear();
            guard.devices.shrink_to_fit();
        }
    }
}

impl LauncherModule for AudioSwitcherModule {
    fn on_disable(&mut self) {
        self.clear_cache();
    }

    fn on_palette_hide(&mut self) {
        self.clear_cache();
    }

    fn query(&self, input: &str, is_slash_mode: bool) -> Vec<ModuleResult> {
        if !is_slash_mode {
            return Vec::new();
        }

        let Ok(mut state) = self.state.lock() else {
            return Vec::new();
        };

        let stale = state
            .captured_at
            .is_none_or(|t| t.elapsed() >= DEVICE_CACHE_TTL);
        if stale {
            state.devices = enumerate_playback_devices();
            state.captured_at = Some(Instant::now());
        }

        let needle = input.trim();
        let AudioCacheState {
            devices,
            matcher,
            buf,
            ..
        } = &mut *state;

        if needle.is_empty() {
            return devices
                .iter()
                .enumerate()
                .map(|(idx, d)| device_to_result(d, 100_000 - idx as i64))
                .collect();
        }

        let pattern = Pattern::parse(needle, CaseMatching::Ignore, Normalization::Smart);
        let needle_lower = needle.to_ascii_lowercase();
        let mut scored: Vec<(i64, &AudioPlaybackDevice)> = Vec::new();

        for dev in devices.iter() {
            buf.clear();
            let hay = Utf32Str::new(&dev.name, buf);
            if let Some(s) = pattern.score(hay, matcher) {
                let mut total = i64::from(s);
                let lower = dev.name.to_ascii_lowercase();
                if lower.starts_with(&needle_lower) {
                    total += 2_000;
                }
                if dev.is_default {
                    total += 500;
                }
                scored.push((total, dev));
            }
        }

        scored.sort_by(|(sa, a), (sb, b)| sb.cmp(sa).then_with(|| a.name.cmp(&b.name)));
        scored
            .into_iter()
            .map(|(score, d)| device_to_result(d, score))
            .collect()
    }

    fn execute(&mut self, action_id: &str) -> ModuleAction {
        if action_id.is_empty() {
            return ModuleAction::None;
        }
        let _ = set_default_playback_device(action_id);
        self.clear_cache();
        ModuleAction::HideAndTrim
    }
}

fn device_to_result(dev: &AudioPlaybackDevice, score: i64) -> ModuleResult {
    let (subtitle, badge) = if dev.is_default {
        ("Current default playback device".to_string(), "Active")
    } else {
        ("Press Enter to set as default output".to_string(), "Audio")
    };

    ModuleResult {
        module_id: AudioSwitcherModule::DESCRIPTOR.id,
        action_id: dev.id.clone(),
        title: dev.name.clone(),
        subtitle,
        badge: badge.to_string(),
        kind: ModuleResultKind::Standard,
        preview: None,
        score,
    }
}

struct ScopedCom(bool);

impl ScopedCom {
    fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        // Only call CoUninitialize if this call actually initialized COM (S_OK or S_FALSE).
        Self(hr.is_ok())
    }
}

impl Drop for ScopedCom {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

unsafe fn pwstr_to_string_and_free(pwstr: PWSTR) -> Option<String> {
    if pwstr.0.is_null() {
        return None;
    }
    let s = unsafe { pwstr.to_string().ok() };
    unsafe {
        CoTaskMemFree(Some(pwstr.0.cast()));
    }
    s
}

/// Enumerates all active Windows playback (`eRender`) audio endpoints via Core Audio COM,
/// immediately releasing all COM objects before returning.
pub fn enumerate_playback_devices() -> Vec<AudioPlaybackDevice> {
    let _com = ScopedCom::init();
    let mut devices = Vec::new();

    unsafe {
        let Ok(enumerator): windows::core::Result<IMMDeviceEnumerator> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return devices;
        };

        let default_id = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .ok()
            .and_then(|dev| dev.GetId().ok())
            .and_then(|pw| pwstr_to_string_and_free(pw));

        let Ok(collection) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
            return devices;
        };

        let count = collection.GetCount().unwrap_or(0);
        for idx in 0..count {
            let Ok(device) = collection.Item(idx) else {
                continue;
            };
            let Some(id) = device
                .GetId()
                .ok()
                .and_then(|pw| pwstr_to_string_and_free(pw))
            else {
                continue;
            };

            let friendly_name = device
                .OpenPropertyStore(STGM_READ)
                .ok()
                .and_then(|store| {
                    let mut prop = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
                    let text = prop.to_string();
                    let _ = PropVariantClear(&mut prop);
                    let trimmed = text.trim().to_string();
                    (!trimmed.is_empty()).then_some(trimmed)
                })
                .unwrap_or_else(|| format!("Playback Device {}", idx + 1));

            let is_default = default_id.as_deref() == Some(id.as_str());
            devices.push(AudioPlaybackDevice {
                id,
                name: friendly_name,
                is_default,
            });
        }
    }

    // Put the currently active default output at the top, then sort alphabetically.
    devices.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
    devices
}

/// Switches Windows' default playback device across `eConsole`, `eMultimedia`, and `eCommunications`
/// using the `IPolicyConfig` COM interface.
pub fn set_default_playback_device(device_id: &str) -> Result<(), String> {
    let _com = ScopedCom::init();
    let wide_id = win32::to_wide_null(device_id);
    let pcwstr = PCWSTR::from_raw(wide_id.as_ptr());

    unsafe {
        let unknown: IUnknown = CoCreateInstance(&CLSID_POLICY_CONFIG_CLIENT, None, CLSCTX_ALL)
            .map_err(|e| format!("CoCreateInstance(PolicyConfigClient) failed: {e}"))?;

        let mut raw_ptr: *mut c_void = null_mut();
        let qi_hr = (unknown.vtable().QueryInterface)(
            unknown.as_raw(),
            &IID_IPOLICY_CONFIG,
            &mut raw_ptr,
        );
        if qi_hr.is_err() || raw_ptr.is_null() {
            return Err(format!("QueryInterface(IPolicyConfig) failed: {qi_hr:?}"));
        }

        struct PolicyConfigGuard(*mut RawPolicyConfig);
        impl Drop for PolicyConfigGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe {
                        let vtbl = (*self.0).vtbl;
                        ((*vtbl).release)(self.0.cast());
                    }
                }
            }
        }

        let guard = PolicyConfigGuard(raw_ptr.cast::<RawPolicyConfig>());
        let vtbl = (*guard.0).vtbl;

        for role in [eConsole, eMultimedia, eCommunications] {
            let hr = ((*vtbl).set_default_endpoint)(guard.0.cast(), pcwstr, role);
            if hr.is_err() {
                return Err(format!("SetDefaultEndpoint({role:?}) failed: {hr:?}"));
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{CommandRoute, CommandRouter};
    use crate::config::Config;
    use crate::modules::ModuleRegistry;

    #[test]
    fn audio_switcher_is_disabled_by_default_and_hidden_from_commands() {
        let cfg = Config::default();
        let mut reg = ModuleRegistry::new();
        reg.register(AudioSwitcherModule::DESCRIPTOR, &cfg);

        assert!(!reg.is_enabled("audio_switcher"));
        assert!(reg.query_slash("audio", "").is_none());

        let mut router = CommandRouter::new();
        let CommandRoute::Picker(items) = router.route("/", &reg) else {
            panic!("bare `/` should return Picker");
        };
        assert!(!items.iter().any(|c| c.slash == "/audio"));
    }

    #[test]
    fn core_audio_enumeration_executes_without_panicking() {
        let devices = enumerate_playback_devices();
        // On desktop systems with speakers/headphones, at most one device should be marked default.
        let default_count = devices.iter().filter(|d| d.is_default).count();
        assert!(default_count <= 1);
        for d in &devices {
            assert!(!d.id.is_empty());
            assert!(!d.name.is_empty());
        }
    }
}
