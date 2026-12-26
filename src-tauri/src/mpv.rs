use crate::catalog_db::{CatalogDb, PassiveProbeSnapshot};
use crate::downloads::DownloadManager;
use crate::security::{
    validate_remote_http_url, validate_subtitle_path, validate_tracked_local_media_path,
};
use crate::stalker::MAG_USER_AGENT;
use crate::state::AppState;
use libloading::Library;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde::{Deserialize, Serialize};
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::{watch, RwLock};
use url::Url;

const MPV_FORMAT_FLAG: c_int = 3;
const MPV_FORMAT_INT64: c_int = 4;
const MPV_FORMAT_DOUBLE: c_int = 5;

const MPV_EVENT_SHUTDOWN: c_int = 1;
const MPV_EVENT_FILE_LOADED: c_int = 8;
const MPV_EVENT_PLAYBACK_RESTART: c_int = 21;

#[repr(C)]
struct MpvHandle {
    _private: [u8; 0],
}

#[repr(C)]
struct MpvEvent {
    event_id: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct MpvBounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MpvTrack {
    pub id: i64,
    pub track_type: String,
    pub title: Option<String>,
    pub lang: Option<String>,
    pub codec: Option<String>,
    pub selected: bool,
    pub is_default: bool,
    pub external: bool,
}

pub const AUDIO_NORM_FILTER_LABEL: &str = "sp_norm";
pub const AUDIO_VOLUME_OFFSET_MIN: i32 = -30;
pub const AUDIO_VOLUME_OFFSET_MAX: i32 = 50;
pub const MPV_VOLUME_MAX: i64 = 150;

pub fn validate_audio_norm_preset(preset: &str) -> Result<&'static str, String> {
    match preset.trim() {
        "off" => Ok("off"),
        "night" => Ok("night"),
        "dialogue" => Ok("dialogue"),
        "loudnorm" => Ok("loudnorm"),
        other => Err(format!(
            "Invalid audio normalization preset '{other}': expected 'off', 'night', 'dialogue', or 'loudnorm'"
        )),
    }
}

pub fn resolve_audio_norm_preset(
    global_preset: &str,
    channel_override: Option<&str>,
) -> &'static str {
    if let Some(ov) = channel_override {
        if let Ok(valid) = validate_audio_norm_preset(ov) {
            return valid;
        }
    }
    validate_audio_norm_preset(global_preset).unwrap_or("off")
}

pub fn compute_effective_volume(base_volume: f64, channel_offset: i32) -> f64 {
    let base = if base_volume.is_finite() {
        base_volume.clamp(0.0, 100.0)
    } else {
        100.0
    };
    let offset = channel_offset.clamp(AUDIO_VOLUME_OFFSET_MIN, AUDIO_VOLUME_OFFSET_MAX) as f64;
    (base + offset).clamp(0.0, MPV_VOLUME_MAX as f64)
}

/// Builds the exact `libmpv` `af` command directive using the named label `@sp_norm`
/// so toggling or switching presets never wipes unrelated audio filters.
pub fn build_audio_norm_af_command(preset: &str) -> Result<Vec<String>, String> {
    let valid = validate_audio_norm_preset(preset)?;
    let label = format!("@{AUDIO_NORM_FILTER_LABEL}");
    let args = match valid {
        "off" => vec!["af".to_string(), "remove".to_string(), label],
        "night" => vec![
            "af".to_string(),
            "add".to_string(),
            format!("{label}:lavfi=[dynaudnorm=f=150:g=15:p=0.95]"),
        ],
        "dialogue" => vec![
            "af".to_string(),
            "add".to_string(),
            format!("{label}:lavfi=[speechnorm]"),
        ],
        "loudnorm" => vec![
            "af".to_string(),
            "add".to_string(),
            format!("{label}:lavfi=[loudnorm=I=-16:TP=-1.5:LRA=11]"),
        ],
        _ => unreachable!(),
    };
    Ok(args)
}

#[derive(Debug, Clone)]
struct AudioRuntimeState {
    base_volume: f64,
    channel_volume_offset: i32,
    audio_norm_preset: String,
    audio_normalize_downmix: bool,
    audio_norm_warning: Option<String>,
    active_canonical_id: Option<String>,
    active_norm_override: Option<String>,
}

impl Default for AudioRuntimeState {
    fn default() -> Self {
        Self {
            base_volume: 100.0,
            channel_volume_offset: 0,
            audio_norm_preset: "off".to_string(),
            audio_normalize_downmix: false,
            audio_norm_warning: None,
            active_canonical_id: None,
            active_norm_override: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MpvPlaybackState {
    pub available: bool,
    pub active: bool,
    pub paused: bool,
    pub buffering: bool,
    pub eof_reached: bool,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub volume: f64,
    #[serde(default = "default_base_volume")]
    pub base_volume: f64,
    #[serde(default)]
    pub channel_volume_offset: i32,
    #[serde(default = "default_norm_preset")]
    pub audio_norm_preset: String,
    #[serde(default)]
    pub audio_normalize_downmix: bool,
    #[serde(default)]
    pub audio_norm_warning: Option<String>,
    pub audio_track_id: Option<i64>,
    pub subtitle_track_id: Option<i64>,
    pub audio_tracks: Vec<MpvTrack>,
    pub subtitle_tracks: Vec<MpvTrack>,
    pub video_width: Option<i64>,
    pub video_height: Option<i64>,
    pub hwdec_current: Option<String>,
    pub error: Option<String>,
}

fn default_base_volume() -> f64 {
    100.0
}

fn default_norm_preset() -> String {
    "off".to_string()
}

impl Default for MpvPlaybackState {
    fn default() -> Self {
        Self {
            available: false,
            active: false,
            paused: false,
            buffering: false,
            eof_reached: false,
            position_secs: 0.0,
            duration_secs: 0.0,
            volume: 100.0,
            base_volume: 100.0,
            channel_volume_offset: 0,
            audio_norm_preset: "off".to_string(),
            audio_normalize_downmix: false,
            audio_norm_warning: None,
            audio_track_id: None,
            subtitle_track_id: None,
            audio_tracks: Vec::new(),
            subtitle_tracks: Vec::new(),
            video_width: None,
            video_height: None,
            hwdec_current: None,
            error: None,
        }
    }
}

type FnMpvCreate = unsafe extern "C" fn() -> *mut MpvHandle;
type FnMpvInitialize = unsafe extern "C" fn(*mut MpvHandle) -> c_int;
type FnMpvTerminateDestroy = unsafe extern "C" fn(*mut MpvHandle);
type FnMpvSetOptionString = unsafe extern "C" fn(*mut MpvHandle, *const c_char, *const c_char) -> c_int;
type FnMpvSetOption = unsafe extern "C" fn(*mut MpvHandle, *const c_char, c_int, *mut c_void) -> c_int;
type FnMpvSetPropertyString =
    unsafe extern "C" fn(*mut MpvHandle, *const c_char, *const c_char) -> c_int;
type FnMpvSetProperty =
    unsafe extern "C" fn(*mut MpvHandle, *const c_char, c_int, *mut c_void) -> c_int;
type FnMpvGetProperty =
    unsafe extern "C" fn(*mut MpvHandle, *const c_char, c_int, *mut c_void) -> c_int;
type FnMpvGetPropertyString = unsafe extern "C" fn(*mut MpvHandle, *const c_char) -> *mut c_char;
type FnMpvCommand = unsafe extern "C" fn(*mut MpvHandle, *const *const c_char) -> c_int;
type FnMpvWaitEvent = unsafe extern "C" fn(*mut MpvHandle, f64) -> *mut MpvEvent;
type FnMpvFree = unsafe extern "C" fn(*mut c_void);
type FnMpvErrorString = unsafe extern "C" fn(c_int) -> *const c_char;

struct LibMpvApi {
    _library: Library,
    mpv_create: FnMpvCreate,
    mpv_initialize: FnMpvInitialize,
    mpv_terminate_destroy: FnMpvTerminateDestroy,
    mpv_set_option_string: FnMpvSetOptionString,
    mpv_set_option: FnMpvSetOption,
    mpv_set_property_string: FnMpvSetPropertyString,
    mpv_set_property: FnMpvSetProperty,
    mpv_get_property: FnMpvGetProperty,
    mpv_get_property_string: FnMpvGetPropertyString,
    mpv_command: FnMpvCommand,
    mpv_wait_event: FnMpvWaitEvent,
    mpv_free: FnMpvFree,
    mpv_error_string: FnMpvErrorString,
}

// Function pointers come from the loaded `Library` kept alive inside `LibMpvApi`.
unsafe impl Send for LibMpvApi {}
unsafe impl Sync for LibMpvApi {}

impl LibMpvApi {
    fn candidate_library_paths() -> Vec<PathBuf> {
        let mut candidates = Vec::new();

        #[cfg(target_os = "windows")]
        {
            if let Ok(exe_path) = std::env::current_exe() {
                if let Some(dir) = exe_path.parent() {
                    candidates.push(dir.join("libmpv-2.dll"));
                    candidates.push(dir.join("mpv-2.dll"));
                    candidates.push(dir.join("resources").join("libmpv-2.dll"));
                }
            }
            // In debug/dev builds only, allow loading the local repo DLL safely via absolute manifest path.
            #[cfg(debug_assertions)]
            {
                candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("libmpv-2.dll"));
            }
            candidates.push(PathBuf::from(r"C:\Program Files\mpv\libmpv-2.dll"));
            candidates.push(PathBuf::from(r"C:\Program Files (x86)\mpv\libmpv-2.dll"));
            candidates.push(PathBuf::from(r"C:\mpv\libmpv-2.dll"));
        }

        #[cfg(target_os = "macos")]
        {
            if let Ok(exe_path) = std::env::current_exe() {
                if let Some(dir) = exe_path.parent() {
                    candidates.push(dir.join("libmpv.2.dylib"));
                    candidates.push(dir.join("libmpv.dylib"));
                    candidates.push(dir.join("../Frameworks/libmpv.2.dylib"));
                }
            }
            candidates.push(PathBuf::from("/opt/homebrew/lib/libmpv.2.dylib"));
            candidates.push(PathBuf::from("/usr/local/lib/libmpv.2.dylib"));
        }

        #[cfg(target_os = "linux")]
        {
            if let Ok(exe_path) = std::env::current_exe() {
                if let Some(dir) = exe_path.parent() {
                    candidates.push(dir.join("libmpv.so.2"));
                    candidates.push(dir.join("libmpv.so"));
                }
            }
            candidates.push(PathBuf::from("/usr/lib/x86_64-linux-gnu/libmpv.so.2"));
            candidates.push(PathBuf::from("/usr/lib64/libmpv.so.2"));
            candidates.push(PathBuf::from("/usr/lib/libmpv.so.2"));
            candidates.push(PathBuf::from("/usr/local/lib/libmpv.so.2"));
        }

        candidates
    }

    fn load() -> Result<Arc<Self>, String> {
        let mut last_err = String::new();
        let mut loaded_lib: Option<Library> = None;

        for path in Self::candidate_library_paths() {
            match unsafe { Library::new(&path) } {
                Ok(lib) => {
                    loaded_lib = Some(lib);
                    break;
                }
                Err(err) => {
                    last_err = err.to_string();
                }
            }
        }

        let lib = loaded_lib.ok_or_else(|| {
            #[cfg(target_os = "windows")]
            {
                format!(
                    "libmpv-2.dll not found ({last_err}). Place libmpv-2.dll alongside stalker-pulse.exe or add it to PATH to enable embedded MPV playback."
                )
            }
            #[cfg(not(target_os = "windows"))]
            {
                format!(
                    "libmpv shared library not found ({last_err}). Install libmpv to enable embedded MPV playback."
                )
            }
        })?;

        unsafe {
            let mpv_create = *lib
                .get::<FnMpvCreate>(b"mpv_create\0")
                .map_err(|e| format!("Failed to resolve mpv_create: {e}"))?;
            let mpv_initialize = *lib
                .get::<FnMpvInitialize>(b"mpv_initialize\0")
                .map_err(|e| format!("Failed to resolve mpv_initialize: {e}"))?;
            let mpv_terminate_destroy = *lib
                .get::<FnMpvTerminateDestroy>(b"mpv_terminate_destroy\0")
                .map_err(|e| format!("Failed to resolve mpv_terminate_destroy: {e}"))?;
            let mpv_set_option_string = *lib
                .get::<FnMpvSetOptionString>(b"mpv_set_option_string\0")
                .map_err(|e| format!("Failed to resolve mpv_set_option_string: {e}"))?;
            let mpv_set_option = *lib
                .get::<FnMpvSetOption>(b"mpv_set_option\0")
                .map_err(|e| format!("Failed to resolve mpv_set_option: {e}"))?;
            let mpv_set_property_string = *lib
                .get::<FnMpvSetPropertyString>(b"mpv_set_property_string\0")
                .map_err(|e| format!("Failed to resolve mpv_set_property_string: {e}"))?;
            let mpv_set_property = *lib
                .get::<FnMpvSetProperty>(b"mpv_set_property\0")
                .map_err(|e| format!("Failed to resolve mpv_set_property: {e}"))?;
            let mpv_get_property = *lib
                .get::<FnMpvGetProperty>(b"mpv_get_property\0")
                .map_err(|e| format!("Failed to resolve mpv_get_property: {e}"))?;
            let mpv_get_property_string = *lib
                .get::<FnMpvGetPropertyString>(b"mpv_get_property_string\0")
                .map_err(|e| format!("Failed to resolve mpv_get_property_string: {e}"))?;
            let mpv_command = *lib
                .get::<FnMpvCommand>(b"mpv_command\0")
                .map_err(|e| format!("Failed to resolve mpv_command: {e}"))?;
            let mpv_wait_event = *lib
                .get::<FnMpvWaitEvent>(b"mpv_wait_event\0")
                .map_err(|e| format!("Failed to resolve mpv_wait_event: {e}"))?;
            let mpv_free = *lib
                .get::<FnMpvFree>(b"mpv_free\0")
                .map_err(|e| format!("Failed to resolve mpv_free: {e}"))?;
            let mpv_error_string = *lib
                .get::<FnMpvErrorString>(b"mpv_error_string\0")
                .map_err(|e| format!("Failed to resolve mpv_error_string: {e}"))?;

            Ok(Arc::new(Self {
                _library: lib,
                mpv_create,
                mpv_initialize,
                mpv_terminate_destroy,
                mpv_set_option_string,
                mpv_set_option,
                mpv_set_property_string,
                mpv_set_property,
                mpv_get_property,
                mpv_get_property_string,
                mpv_command,
                mpv_wait_event,
                mpv_free,
                mpv_error_string,
            }))
        }
    }

    fn error_message(&self, code: c_int) -> String {
        unsafe {
            let ptr = (self.mpv_error_string)(code);
            if ptr.is_null() {
                format!("mpv error {code}")
            } else {
                CStr::from_ptr(ptr).to_string_lossy().into_owned()
            }
        }
    }
}

struct MpvInstance {
    api: Arc<LibMpvApi>,
    handle: *mut MpvHandle,
    alive: AtomicBool,
}

// `mpv_handle` is explicitly thread-safe in libmpv for concurrent API calls.
unsafe impl Send for MpvInstance {}
unsafe impl Sync for MpvInstance {}

impl Drop for MpvInstance {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
        if !self.handle.is_null() {
            unsafe {
                (self.api.mpv_terminate_destroy)(self.handle);
            }
            self.handle = ptr::null_mut();
        }
    }
}

const PASSIVE_PROBE_MIN_ADVANCING_SECS: f64 = 5.0;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProbeTarget {
    provider_id: String,
    remote_id: String,
}

#[derive(Debug, Default)]
struct PassiveProbeTracker {
    target: Option<ProbeTarget>,
    advancing_started_at: Option<Instant>,
    last_pos_secs: f64,
    last_advance_at: Option<Instant>,
    emitted: bool,
}

impl PassiveProbeTracker {
    fn reset(&mut self, target: Option<ProbeTarget>) {
        self.target = target;
        self.advancing_started_at = None;
        self.last_pos_secs = 0.0;
        self.last_advance_at = None;
        self.emitted = false;
    }

    /// Returns `Some(target)` once advancing playback with `width > 0` has been sustained
    /// for ~5 seconds without stalling. Does not emit failures on drops/offline events.
    fn observe(
        &mut self,
        now: Instant,
        active: bool,
        paused: bool,
        buffering: bool,
        eof_reached: bool,
        position_secs: f64,
        video_width: Option<i64>,
    ) -> Option<ProbeTarget> {
        if self.emitted {
            return None;
        }
        let target = self.target.as_ref()?;
        let has_video = video_width.map(|w| w > 0).unwrap_or(false);
        if !active || paused || buffering || eof_reached || !has_video {
            return None;
        }

        let advanced = match self.advancing_started_at {
            None => {
                if position_secs.is_finite() && position_secs > 0.0 {
                    self.advancing_started_at = Some(now);
                    self.last_pos_secs = position_secs;
                    self.last_advance_at = Some(now);
                }
                false
            }
            Some(_) => {
                if position_secs.is_finite() && position_secs > self.last_pos_secs + 0.05 {
                    self.last_pos_secs = position_secs;
                    self.last_advance_at = Some(now);
                    true
                } else {
                    // If playback stalled for > 2.5s without advancing time-pos, reset timer.
                    if let Some(last) = self.last_advance_at {
                        if now.duration_since(last) > Duration::from_millis(2500) {
                            self.advancing_started_at = None;
                            self.last_advance_at = None;
                            self.last_pos_secs = position_secs.max(0.0);
                        }
                    }
                    false
                }
            }
        };

        if advanced {
            if let Some(started) = self.advancing_started_at {
                if now.duration_since(started).as_secs_f64() >= PASSIVE_PROBE_MIN_ADVANCING_SECS {
                    self.emitted = true;
                    return Some(target.clone());
                }
            }
        }
        None
    }
}

#[derive(Debug, Clone)]
struct MpvPassiveProbeReadout {
    width: i64,
    height: Option<i64>,
    fps: Option<f64>,
    video_codec: Option<String>,
    audio_codec: Option<String>,
    bitrate_bps: Option<i64>,
}

impl MpvInstance {
    fn check_rc(&self, rc: c_int, context: &str) -> Result<(), String> {
        if rc < 0 {
            Err(format!("{context}: {}", self.api.error_message(rc)))
        } else {
            Ok(())
        }
    }

    fn set_option_string(&self, name: &str, value: &str) -> Result<(), String> {
        let c_name = CString::new(name).map_err(|e| format!("Invalid option name {name}: {e}"))?;
        let c_val = CString::new(value).map_err(|e| format!("Invalid option value {name}: {e}"))?;
        let rc = unsafe { (self.api.mpv_set_option_string)(self.handle, c_name.as_ptr(), c_val.as_ptr()) };
        self.check_rc(rc, &format!("mpv_set_option_string({name})"))
    }

    fn set_option_i64(&self, name: &str, mut value: i64) -> Result<(), String> {
        let c_name = CString::new(name).map_err(|e| format!("Invalid option name {name}: {e}"))?;
        let rc = unsafe {
            (self.api.mpv_set_option)(
                self.handle,
                c_name.as_ptr(),
                MPV_FORMAT_INT64,
                (&mut value as *mut i64).cast::<c_void>(),
            )
        };
        self.check_rc(rc, &format!("mpv_set_option({name})"))
    }

    fn set_property_string(&self, name: &str, value: &str) -> Result<(), String> {
        let c_name = CString::new(name).map_err(|e| format!("Invalid property {name}: {e}"))?;
        let c_val = CString::new(value).map_err(|e| format!("Invalid value for {name}: {e}"))?;
        let rc =
            unsafe { (self.api.mpv_set_property_string)(self.handle, c_name.as_ptr(), c_val.as_ptr()) };
        self.check_rc(rc, &format!("mpv_set_property_string({name})"))
    }

    fn set_property_i64(&self, name: &str, mut value: i64) -> Result<(), String> {
        let c_name = CString::new(name).map_err(|e| format!("Invalid property {name}: {e}"))?;
        let rc = unsafe {
            (self.api.mpv_set_property)(
                self.handle,
                c_name.as_ptr(),
                MPV_FORMAT_INT64,
                (&mut value as *mut i64).cast::<c_void>(),
            )
        };
        self.check_rc(rc, &format!("mpv_set_property({name})"))
    }

    fn set_property_f64(&self, name: &str, mut value: f64) -> Result<(), String> {
        let c_name = CString::new(name).map_err(|e| format!("Invalid property {name}: {e}"))?;
        let rc = unsafe {
            (self.api.mpv_set_property)(
                self.handle,
                c_name.as_ptr(),
                MPV_FORMAT_DOUBLE,
                (&mut value as *mut f64).cast::<c_void>(),
            )
        };
        self.check_rc(rc, &format!("mpv_set_property({name})"))
    }

    fn set_property_flag(&self, name: &str, flag: bool) -> Result<(), String> {
        let c_name = CString::new(name).map_err(|e| format!("Invalid property {name}: {e}"))?;
        let mut val: c_int = if flag { 1 } else { 0 };
        let rc = unsafe {
            (self.api.mpv_set_property)(
                self.handle,
                c_name.as_ptr(),
                MPV_FORMAT_FLAG,
                (&mut val as *mut c_int).cast::<c_void>(),
            )
        };
        self.check_rc(rc, &format!("mpv_set_property({name})"))
    }

    fn get_property_f64(&self, name: &str) -> Option<f64> {
        let c_name = CString::new(name).ok()?;
        let mut out: f64 = 0.0;
        let rc = unsafe {
            (self.api.mpv_get_property)(
                self.handle,
                c_name.as_ptr(),
                MPV_FORMAT_DOUBLE,
                (&mut out as *mut f64).cast::<c_void>(),
            )
        };
        if rc >= 0 && out.is_finite() {
            Some(out)
        } else {
            None
        }
    }

    fn get_property_i64(&self, name: &str) -> Option<i64> {
        let c_name = CString::new(name).ok()?;
        let mut out: i64 = 0;
        let rc = unsafe {
            (self.api.mpv_get_property)(
                self.handle,
                c_name.as_ptr(),
                MPV_FORMAT_INT64,
                (&mut out as *mut i64).cast::<c_void>(),
            )
        };
        if rc >= 0 {
            Some(out)
        } else {
            None
        }
    }

    fn get_property_flag(&self, name: &str) -> Option<bool> {
        let c_name = CString::new(name).ok()?;
        let mut out: c_int = 0;
        let rc = unsafe {
            (self.api.mpv_get_property)(
                self.handle,
                c_name.as_ptr(),
                MPV_FORMAT_FLAG,
                (&mut out as *mut c_int).cast::<c_void>(),
            )
        };
        if rc >= 0 {
            Some(out != 0)
        } else {
            None
        }
    }

    fn get_property_string(&self, name: &str) -> Option<String> {
        let c_name = CString::new(name).ok()?;
        let ptr = unsafe { (self.api.mpv_get_property_string)(self.handle, c_name.as_ptr()) };
        if ptr.is_null() {
            return None;
        }
        let val = unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() };
        unsafe {
            (self.api.mpv_free)(ptr.cast::<c_void>());
        }
        Some(val)
    }

    fn command(&self, args: &[&str]) -> Result<(), String> {
        let c_args: Vec<CString> = args
            .iter()
            .map(|a| CString::new(*a).map_err(|e| format!("Invalid mpv command arg: {e}")))
            .collect::<Result<Vec<_>, _>>()?;
        let mut ptrs: Vec<*const c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
        ptrs.push(ptr::null());
        let rc = unsafe { (self.api.mpv_command)(self.handle, ptrs.as_ptr()) };
        self.check_rc(rc, &format!("mpv_command({})", args.first().copied().unwrap_or("")))
    }

    fn read_tracks(&self) -> (Vec<MpvTrack>, Vec<MpvTrack>) {
        let count = self.get_property_i64("track-list/count").unwrap_or(0).max(0);
        let mut audio_tracks = Vec::new();
        let mut subtitle_tracks = Vec::new();

        for i in 0..count {
            let Some(track_type) = self.get_property_string(&format!("track-list/{i}/type")) else {
                continue;
            };
            if track_type != "audio" && track_type != "sub" {
                continue;
            }
            let Some(id) = self.get_property_i64(&format!("track-list/{i}/id")) else {
                continue;
            };
            let track = MpvTrack {
                id,
                track_type: track_type.clone(),
                title: self
                    .get_property_string(&format!("track-list/{i}/title"))
                    .filter(|s| !s.is_empty()),
                lang: self
                    .get_property_string(&format!("track-list/{i}/lang"))
                    .filter(|s| !s.is_empty()),
                codec: self
                    .get_property_string(&format!("track-list/{i}/codec"))
                    .filter(|s| !s.is_empty()),
                selected: self
                    .get_property_flag(&format!("track-list/{i}/selected"))
                    .unwrap_or(false),
                is_default: self
                    .get_property_flag(&format!("track-list/{i}/default"))
                    .unwrap_or(false),
                external: self
                    .get_property_flag(&format!("track-list/{i}/external"))
                    .unwrap_or(false),
            };
            if track_type == "audio" {
                audio_tracks.push(track);
            } else {
                subtitle_tracks.push(track);
            }
        }

        (audio_tracks, subtitle_tracks)
    }

    fn read_passive_probe(&self) -> Option<MpvPassiveProbeReadout> {
        let width = self.get_property_i64("video-params/w").filter(|&w| w > 0)?;
        let height = self.get_property_i64("video-params/h").filter(|&h| h > 0);
        let fps = self
            .get_property_f64("estimated-vf-fps")
            .filter(|f| f.is_finite() && *f > 0.0);
        let video_codec = self
            .get_property_string("video-codec")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let audio_codec = self
            .get_property_string("audio-codec")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let video_br = self
            .get_property_f64("video-bitrate")
            .filter(|b| b.is_finite() && *b > 0.0);
        let audio_br = self
            .get_property_f64("audio-bitrate")
            .filter(|b| b.is_finite() && *b > 0.0);
        let bitrate_bps = match (video_br, audio_br) {
            (Some(v), Some(a)) => Some((v + a).round() as i64),
            (Some(v), None) => Some(v.round() as i64),
            (None, Some(a)) => Some(a.round() as i64),
            (None, None) => None,
        };
        Some(MpvPassiveProbeReadout {
            width,
            height,
            fps,
            video_codec,
            audio_codec,
            bitrate_bps,
        })
    }

    fn apply_audio_norm_filter(&self, preset: &str) -> Option<String> {
        let valid = match validate_audio_norm_preset(preset) {
            Ok(p) => p,
            Err(err) => {
                eprintln!("[mpv] {err}");
                return Some(err);
            }
        };

        // Always remove our named label first so switching presets is idempotent
        // and unrelated audio filters remain untouched.
        let remove_label = format!("@{AUDIO_NORM_FILTER_LABEL}");
        let _ = self.command(&["af", "remove", &remove_label]);

        if valid == "off" {
            return None;
        }

        let cmd = match build_audio_norm_af_command(valid) {
            Ok(c) => c,
            Err(err) => {
                eprintln!("[mpv] {err}");
                return Some(err);
            }
        };
        let refs: Vec<&str> = cmd.iter().map(String::as_str).collect();
        if let Err(err) = self.command(&refs) {
            let warning = format!(
                "Audio normalization preset '{valid}' was rejected by this system's libmpv build ({err}). Playback continues without normalization."
            );
            eprintln!("[mpv] {warning}");
            return Some(warning);
        }
        None
    }

    fn apply_audio_runtime(
        &self,
        preset: &str,
        normalize_downmix: bool,
        base_volume: f64,
        channel_offset: i32,
    ) -> Option<String> {
        let downmix_val = if normalize_downmix { "yes" } else { "no" };
        if let Err(err) = self.set_property_string("audio-normalize-downmix", downmix_val) {
            eprintln!("[mpv] Failed to set audio-normalize-downmix={downmix_val}: {err}");
        }
        let warning = self.apply_audio_norm_filter(preset);
        let effective = compute_effective_volume(base_volume, channel_offset);
        if let Err(err) = self.set_property_f64("volume", effective) {
            eprintln!("[mpv] Failed to set effective volume={effective}: {err}");
        }
        warning
    }

    fn snapshot_state(&self) -> MpvPlaybackState {
        let idle = self.get_property_flag("idle-active").unwrap_or(true);
        let eof_reached = self.get_property_flag("eof-reached").unwrap_or(false);
        let paused = self.get_property_flag("pause").unwrap_or(false);
        let buffering = self.get_property_flag("paused-for-cache").unwrap_or(false);
        let position_secs = self.get_property_f64("time-pos").unwrap_or(0.0).max(0.0);
        let duration_secs = self.get_property_f64("duration").unwrap_or(0.0).max(0.0);
        let volume = self.get_property_f64("volume").unwrap_or(100.0);
        let audio_track_id = self.get_property_i64("aid");
        let subtitle_track_id = self.get_property_i64("sid");
        let video_width = self.get_property_i64("width");
        let video_height = self.get_property_i64("height");
        let hwdec_current = self
            .get_property_string("hwdec-current")
            .filter(|s| !s.is_empty() && s != "no");
        let (audio_tracks, subtitle_tracks) = if !idle {
            self.read_tracks()
        } else {
            (Vec::new(), Vec::new())
        };

        MpvPlaybackState {
            available: true,
            active: !idle,
            paused,
            buffering,
            eof_reached,
            position_secs,
            duration_secs,
            volume,
            base_volume: volume.clamp(0.0, 100.0),
            channel_volume_offset: 0,
            audio_norm_preset: "off".to_string(),
            audio_normalize_downmix: false,
            audio_norm_warning: None,
            audio_track_id,
            subtitle_track_id,
            audio_tracks,
            subtitle_tracks,
            video_width,
            video_height,
            hwdec_current,
            error: None,
        }
    }
}

pub struct MpvManager {
    instance: Mutex<Option<Arc<MpvInstance>>>,
    latest_state: Arc<RwLock<MpvPlaybackState>>,
    audio_runtime: Arc<Mutex<AudioRuntimeState>>,
    pending_resume_secs: Arc<Mutex<Option<f64>>>,
    probe_tracker: Arc<Mutex<PassiveProbeTracker>>,
    catalog_db: Arc<Mutex<Option<CatalogDb>>>,
    playback_active_tx: watch::Sender<bool>,
    child_hwnd: AtomicIsize,
    bounds: Mutex<Option<MpvBounds>>,
    visible: AtomicBool,
}

impl Default for MpvManager {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for MpvManager {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.instance.lock() {
            if let Some(inst) = guard.take() {
                inst.alive.store(false, Ordering::SeqCst);
            }
        }
    }
}

impl MpvManager {
    pub fn new() -> Self {
        let (playback_active_tx, _) = watch::channel(false);
        Self {
            instance: Mutex::new(None),
            latest_state: Arc::new(RwLock::new(MpvPlaybackState::default())),
            audio_runtime: Arc::new(Mutex::new(AudioRuntimeState::default())),
            pending_resume_secs: Arc::new(Mutex::new(None)),
            probe_tracker: Arc::new(Mutex::new(PassiveProbeTracker::default())),
            catalog_db: Arc::new(Mutex::new(None)),
            playback_active_tx,
            child_hwnd: AtomicIsize::new(0),
            bounds: Mutex::new(None),
            visible: AtomicBool::new(false),
        }
    }

    fn enrich_snapshot(&self, snapshot: &mut MpvPlaybackState) {
        if let Ok(audio) = self.audio_runtime.lock() {
            snapshot.base_volume = audio.base_volume;
            snapshot.channel_volume_offset = audio.channel_volume_offset;
            snapshot.audio_norm_preset = audio.audio_norm_preset.clone();
            snapshot.audio_normalize_downmix = audio.audio_normalize_downmix;
            snapshot.audio_norm_warning = audio.audio_norm_warning.clone();
        }
    }

    pub fn active_canonical_id(&self) -> Option<String> {
        self.audio_runtime
            .lock()
            .ok()
            .and_then(|g| g.active_canonical_id.clone())
    }

    pub async fn apply_channel_audio_live(
        &self,
        app: &AppHandle,
        canonical_id: &str,
        global_preset: &str,
        normalize_downmix: bool,
        volume_offset: i32,
        norm_override: Option<&str>,
    ) {
        let matches_active = self
            .audio_runtime
            .lock()
            .ok()
            .and_then(|g| g.active_canonical_id.clone())
            .as_deref()
            == Some(canonical_id);
        if !matches_active {
            return;
        }
        let resolved_preset = resolve_audio_norm_preset(global_preset, norm_override);
        let base_volume = {
            if let Ok(mut audio) = self.audio_runtime.lock() {
                audio.channel_volume_offset =
                    volume_offset.clamp(AUDIO_VOLUME_OFFSET_MIN, AUDIO_VOLUME_OFFSET_MAX);
                audio.audio_norm_preset = resolved_preset.to_string();
                audio.active_norm_override = norm_override.map(str::to_string);
                audio.audio_normalize_downmix = normalize_downmix;
                audio.base_volume
            } else {
                100.0
            }
        };
        if let Ok(instance) = self.get_active_instance() {
            let warning = instance.apply_audio_runtime(
                resolved_preset,
                normalize_downmix,
                base_volume,
                volume_offset,
            );
            if let Ok(mut audio) = self.audio_runtime.lock() {
                audio.audio_norm_warning = warning;
            }
            let _ = sync_and_emit_state(app, self, &instance).await;
        }
    }

    pub async fn refresh_global_audio_live(
        &self,
        app: &AppHandle,
        global_preset: &str,
        normalize_downmix: bool,
    ) {
        let (base_volume, channel_offset, norm_override) = {
            if let Ok(mut audio) = self.audio_runtime.lock() {
                audio.audio_normalize_downmix = normalize_downmix;
                let resolved =
                    resolve_audio_norm_preset(global_preset, audio.active_norm_override.as_deref());
                audio.audio_norm_preset = resolved.to_string();
                (
                    audio.base_volume,
                    audio.channel_volume_offset,
                    audio.active_norm_override.clone(),
                )
            } else {
                return;
            }
        };
        let resolved = resolve_audio_norm_preset(global_preset, norm_override.as_deref());
        if let Ok(instance) = self.get_active_instance() {
            let warning = instance.apply_audio_runtime(
                resolved,
                normalize_downmix,
                base_volume,
                channel_offset,
            );
            if let Ok(mut audio) = self.audio_runtime.lock() {
                audio.audio_norm_warning = warning;
            }
            let _ = sync_and_emit_state(app, self, &instance).await;
        }
    }

    pub fn is_playback_active(&self) -> bool {
        *self.playback_active_tx.borrow()
    }

    pub fn subscribe_playback_active(&self) -> watch::Receiver<bool> {
        self.playback_active_tx.subscribe()
    }

    async fn ensure_initialized(&self, app: &AppHandle) -> Result<Arc<MpvInstance>, String> {
        {
            let guard = self.instance.lock().map_err(|_| "MPV mutex poisoned")?;
            if let Some(existing) = guard.as_ref() {
                if existing.alive.load(Ordering::Relaxed) {
                    return Ok(Arc::clone(existing));
                }
            }
        }

        let api = match LibMpvApi::load() {
            Ok(api) => api,
            Err(err) => {
                let mut state = self.latest_state.write().await;
                state.available = false;
                state.active = false;
                state.error = Some(err.clone());
                return Err(err);
            }
        };

        let wid = self.ensure_embed_window(app).await?;

        let handle = unsafe { (api.mpv_create)() };
        if handle.is_null() {
            return Err("mpv_create returned null".to_string());
        }

        let instance = Arc::new(MpvInstance {
            api,
            handle,
            alive: AtomicBool::new(true),
        });

        if let Some(wid_val) = wid {
            instance.set_option_i64("wid", wid_val)?;
        }

        instance.set_option_string("hwdec", "auto-safe")?;
        instance.set_option_string("vo", "gpu")?;
        instance.set_option_string("keep-open", "yes")?;
        instance.set_option_string("osc", "no")?;
        instance.set_option_string("osd-level", "0")?;
        instance.set_option_string("input-default-bindings", "no")?;
        instance.set_option_string("input-vo-keyboard", "no")?;
        instance.set_option_string("network-timeout", "10")?;
        instance.set_option_string(
            "demuxer-lavf-o",
            "reconnect=1,reconnect_streamed=1,reconnect_delay_max=5,rw_timeout=10000000",
        )?;
        instance.set_option_string("cache", "yes")?;
        instance.set_option_string("demuxer-max-bytes", "64MiB")?;
        instance.set_option_string("demuxer-max-back-bytes", "16MiB")?;
        instance.set_option_string("volume-max", &MPV_VOLUME_MAX.to_string())?;
        instance.set_option_string("user-agent", MAG_USER_AGENT)?;

        let init_rc = unsafe { (instance.api.mpv_initialize)(instance.handle) };
        instance.check_rc(init_rc, "mpv_initialize")?;

        {
            let mut state = self.latest_state.write().await;
            state.available = true;
            state.error = None;
        }

        {
            let mut guard = self.instance.lock().map_err(|_| "MPV mutex poisoned")?;
            *guard = Some(Arc::clone(&instance));
        }

        self.spawn_event_loop(app.clone(), Arc::clone(&instance));

        Ok(instance)
    }

    fn get_active_instance(&self) -> Result<Arc<MpvInstance>, String> {
        let guard = self.instance.lock().map_err(|_| "MPV mutex poisoned")?;
        guard
            .as_ref()
            .filter(|inst| inst.alive.load(Ordering::Relaxed))
            .cloned()
            .ok_or_else(|| "MPV player is not initialized".to_string())
    }

    fn spawn_event_loop(&self, app: AppHandle, instance: Arc<MpvInstance>) {
        let state_store = Arc::clone(&self.latest_state);
        let audio_runtime = Arc::clone(&self.audio_runtime);
        let pending_resume = Arc::clone(&self.pending_resume_secs);
        let probe_tracker = Arc::clone(&self.probe_tracker);
        let catalog_db_slot = Arc::clone(&self.catalog_db);
        let playback_tx = self.playback_active_tx.clone();
        let _ = std::thread::Builder::new()
            .name("mpv-event-loop".to_string())
            .spawn(move || {
                let mut was_active = false;
                while instance.alive.load(Ordering::Relaxed) {
                    let mut file_loaded_evt = false;
                    let mut playback_restart_evt = false;
                    let event_ptr = unsafe { (instance.api.mpv_wait_event)(instance.handle, 0.25) };
                    if !event_ptr.is_null() {
                        let event_id = unsafe { (*event_ptr).event_id };
                        if event_id == MPV_EVENT_SHUTDOWN {
                            instance.alive.store(false, Ordering::SeqCst);
                            break;
                        }
                        if event_id == MPV_EVENT_FILE_LOADED {
                            file_loaded_evt = true;
                        }
                        if event_id == MPV_EVENT_PLAYBACK_RESTART {
                            playback_restart_evt = true;
                        }
                    }

                    let mut snapshot = instance.snapshot_state();
                    if let Ok(audio) = audio_runtime.lock() {
                        snapshot.base_volume = audio.base_volume;
                        snapshot.channel_volume_offset = audio.channel_volume_offset;
                        snapshot.audio_norm_preset = audio.audio_norm_preset.clone();
                        snapshot.audio_normalize_downmix = audio.audio_normalize_downmix;
                        snapshot.audio_norm_warning = audio.audio_norm_warning.clone();
                    }

                    // Apply pending resume seek once file-loaded / playback-restart or stream duration is ready
                    if snapshot.active
                        && (file_loaded_evt || playback_restart_evt || snapshot.duration_secs > 0.0)
                    {
                        let maybe_target = pending_resume.lock().ok().and_then(|g| *g);
                        if let Some(target_secs) = maybe_target {
                            if snapshot.duration_secs <= 0.0
                                || target_secs < snapshot.duration_secs - 2.0
                            {
                                if (snapshot.position_secs - target_secs).abs() <= 3.0 {
                                    if let Ok(mut g) = pending_resume.lock() {
                                        *g = None;
                                    }
                                } else if instance
                                    .command(&["seek", &format!("{target_secs:.3}"), "absolute"])
                                    .is_ok()
                                {
                                    if let Ok(mut g) = pending_resume.lock() {
                                        *g = None;
                                    }
                                    snapshot = instance.snapshot_state();
                                }
                            } else if let Ok(mut g) = pending_resume.lock() {
                                *g = None;
                            }
                        }
                    }

                    let is_active = snapshot.active;
                    let _ = playback_tx.send(is_active);

                    if is_active {
                        let ready_target = probe_tracker.lock().ok().and_then(|mut tracker| {
                            tracker.observe(
                                Instant::now(),
                                snapshot.active,
                                snapshot.paused,
                                snapshot.buffering,
                                snapshot.eof_reached,
                                snapshot.position_secs,
                                snapshot.video_width,
                            )
                        });
                        if let Some(target) = ready_target {
                            if let (Some(db), Some(readout)) = (
                                catalog_db_slot.lock().ok().and_then(|g| g.clone()),
                                instance.read_passive_probe(),
                            ) {
                                let app_emit = app.clone();
                                let snapshot_probe = PassiveProbeSnapshot {
                                    provider_id: target.provider_id,
                                    remote_id: target.remote_id,
                                    width: readout.width,
                                    height: readout.height,
                                    fps: readout.fps,
                                    video_codec: readout.video_codec,
                                    audio_codec: readout.audio_codec,
                                    bitrate_bps: readout.bitrate_bps,
                                };
                                tauri::async_runtime::spawn(async move {
                                    if let Ok(Some(saved)) =
                                        db.record_mpv_passive_telemetry(snapshot_probe).await
                                    {
                                        let _ = app_emit.emit("catalog://telemetry-updated", &saved);
                                    }
                                });
                            }
                        }
                    }

                    if let Ok(mut guard) = state_store.try_write() {
                        *guard = snapshot.clone();
                    }

                    if is_active || was_active || file_loaded_evt {
                        let _ = app.emit("mpv://state", &snapshot);
                    }
                    was_active = is_active;
                }
            });
    }

    async fn ensure_embed_window(&self, app: &AppHandle) -> Result<Option<i64>, String> {
        #[cfg(target_os = "windows")]
        {
            let existing = self.child_hwnd.load(Ordering::SeqCst);
            if existing != 0 {
                return Ok(Some(existing as i64));
            }

            let window = app
                .get_webview_window("main")
                .ok_or_else(|| "Main application window not found".to_string())?;
            let raw_handle = window
                .window_handle()
                .map_err(|e| format!("Failed to obtain window handle: {e}"))?;
            let parent_hwnd_val: isize = match raw_handle.as_raw() {
                RawWindowHandle::Win32(h) => h.hwnd.get(),
                _ => return Err("Unsupported window handle type on Windows".to_string()),
            };

            let initial_bounds = self
                .bounds
                .lock()
                .ok()
                .and_then(|b| *b);

            let (tx, rx) = std::sync::mpsc::channel::<Result<isize, String>>();
            app.run_on_main_thread(move || {
                let res = unsafe { win32_embed::create_child_hwnd(parent_hwnd_val, initial_bounds) };
                let _ = tx.send(res);
            })
            .map_err(|e| format!("Failed to dispatch MPV embed creation to main thread: {e}"))?;

            let child = rx
                .recv()
                .map_err(|e| format!("MPV embed channel failed: {e}"))??;
            self.child_hwnd.store(child, Ordering::SeqCst);
            Ok(Some(child as i64))
        }

        #[cfg(not(target_os = "windows"))]
        {
            let window = app
                .get_webview_window("main")
                .ok_or_else(|| "Main application window not found".to_string())?;
            let raw_handle = window
                .window_handle()
                .map_err(|e| format!("Failed to obtain window handle: {e}"))?;
            let wid = match raw_handle.as_raw() {
                RawWindowHandle::Xlib(h) => Some(h.window as i64),
                RawWindowHandle::AppKit(h) => Some(h.ns_view.as_ptr() as i64),
                _ => None,
            };
            Ok(wid)
        }
    }

    fn apply_window_bounds(&self, app: &AppHandle, bounds: MpvBounds, show: bool) -> Result<(), String> {
        #[cfg(target_os = "windows")]
        {
            let hwnd_val = self.child_hwnd.load(Ordering::SeqCst);
            if hwnd_val == 0 {
                return Ok(());
            }
            app.run_on_main_thread(move || unsafe {
                win32_embed::set_child_bounds(hwnd_val, bounds, show);
            })
            .map_err(|e| format!("Failed to update MPV bounds: {e}"))?;
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = (app, bounds, show);
        }
        Ok(())
    }

    fn apply_window_visibility(&self, app: &AppHandle, visible: bool) -> Result<(), String> {
        self.visible.store(visible, Ordering::SeqCst);
        #[cfg(target_os = "windows")]
        {
            let hwnd_val = self.child_hwnd.load(Ordering::SeqCst);
            if hwnd_val == 0 {
                return Ok(());
            }
            let bounds = self.bounds.lock().ok().and_then(|b| *b);
            app.run_on_main_thread(move || unsafe {
                win32_embed::set_child_visible(hwnd_val, visible, bounds);
            })
            .map_err(|e| format!("Failed to update MPV visibility: {e}"))?;
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = app;
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
mod win32_embed {
    use super::{MpvBounds, Once};
    use std::ffi::c_void;
    use std::ptr;
    use windows_sys::Win32::Foundation::{HWND, RECT};
    use windows_sys::Win32::Graphics::Gdi::{GetStockObject, BLACK_BRUSH};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, GetClientRect, RegisterClassW, SetWindowPos, ShowWindow,
        HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE,
        SW_SHOWNOACTIVATE, WNDCLASSW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
    };

    static REGISTER_CLASS: Once = Once::new();

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub unsafe fn create_child_hwnd(
        parent_hwnd_val: isize,
        initial_bounds: Option<MpvBounds>,
    ) -> Result<isize, String> {
        let parent_hwnd: HWND = parent_hwnd_val as *mut c_void;
        let class_name = to_wide("StalkerPulseMpvHost");
        let hinstance = GetModuleHandleW(ptr::null());

        REGISTER_CLASS.call_once(|| {
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(DefWindowProcW);
            wc.hInstance = hinstance;
            wc.hbrBackground = GetStockObject(BLACK_BRUSH);
            wc.lpszClassName = class_name.as_ptr();
            RegisterClassW(&wc);
        });

        let bounds = if let Some(b) = initial_bounds {
            b
        } else {
            let mut rect: RECT = std::mem::zeroed();
            if GetClientRect(parent_hwnd, &mut rect) != 0 {
                MpvBounds {
                    x: 0,
                    y: 0,
                    width: (rect.right - rect.left).max(1),
                    height: (rect.bottom - rect.top).max(1),
                }
            } else {
                MpvBounds {
                    x: 0,
                    y: 0,
                    width: 640,
                    height: 360,
                }
            }
        };

        let title = to_wide("StalkerPulse MPV Surface");
        let child = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
            bounds.x,
            bounds.y,
            bounds.width.max(1),
            bounds.height.max(1),
            parent_hwnd,
            ptr::null_mut(),
            hinstance,
            ptr::null(),
        );

        if child.is_null() {
            return Err("CreateWindowExW failed for embedded MPV surface".to_string());
        }

        Ok(child as isize)
    }

    pub unsafe fn set_child_bounds(hwnd_val: isize, bounds: MpvBounds, show: bool) {
        let hwnd: HWND = hwnd_val as *mut c_void;
        let mut flags = SWP_NOACTIVATE;
        if show {
            flags |= SWP_SHOWWINDOW;
        }
        SetWindowPos(
            hwnd,
            HWND_TOP,
            bounds.x,
            bounds.y,
            bounds.width.max(1),
            bounds.height.max(1),
            flags,
        );
    }

    pub unsafe fn set_child_visible(hwnd_val: isize, visible: bool, bounds: Option<MpvBounds>) {
        let hwnd: HWND = hwnd_val as *mut c_void;
        if visible {
            if let Some(b) = bounds {
                SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    b.x,
                    b.y,
                    b.width.max(1),
                    b.height.max(1),
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            } else {
                SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        } else {
            ShowWindow(hwnd, SW_HIDE);
        }
    }
}

async fn sync_and_emit_state(
    app: &AppHandle,
    mpv: &MpvManager,
    instance: &MpvInstance,
) -> MpvPlaybackState {
    let mut snapshot = instance.snapshot_state();
    mpv.enrich_snapshot(&mut snapshot);
    {
        let mut guard = mpv.latest_state.write().await;
        *guard = snapshot.clone();
    }
    let _ = app.emit("mpv://state", &snapshot);
    snapshot
}

async fn resolve_and_apply_audio_for_playback(
    state: &AppState,
    mpv: &MpvManager,
    instance: &MpvInstance,
    canonical_id: Option<&str>,
) {
    let (global_preset, normalize_downmix) = {
        let store = state.store.read().await;
        (
            store.settings.audio_norm_preset.clone(),
            store.settings.audio_normalize_downmix,
        )
    };
    let channel_prefs = match canonical_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(cid) => state
            .catalog_db
            .get_channel_audio_prefs(cid.to_string())
            .await
            .unwrap_or_default(),
        None => crate::models::ChannelAudioPrefs::default(),
    };
    let resolved_preset =
        resolve_audio_norm_preset(&global_preset, channel_prefs.norm_override.as_deref());
    let base_volume = mpv
        .audio_runtime
        .lock()
        .ok()
        .map(|g| g.base_volume)
        .unwrap_or(100.0);
    let warning = instance.apply_audio_runtime(
        resolved_preset,
        normalize_downmix,
        base_volume,
        channel_prefs.volume_offset,
    );
    if let Ok(mut audio) = mpv.audio_runtime.lock() {
        audio.channel_volume_offset = channel_prefs.volume_offset;
        audio.audio_norm_preset = resolved_preset.to_string();
        audio.audio_normalize_downmix = normalize_downmix;
        audio.audio_norm_warning = warning;
        audio.active_canonical_id = canonical_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        audio.active_norm_override = channel_prefs.norm_override;
    }
}

#[tauri::command]
pub async fn mpv_play(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    downloads: State<'_, Arc<DownloadManager>>,
    mpv: State<'_, Arc<MpvManager>>,
    url: String,
    start_secs: Option<f64>,
    bounds: Option<MpvBounds>,
    canonical_id: Option<String>,
) -> Result<MpvPlaybackState, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("Stream URL cannot be empty".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("Stream target must not start with '-'".to_string());
    }

    let lower = trimmed.to_ascii_lowercase();
    let validated_target = if lower.starts_with("http://") || lower.starts_with("https://") {
        validate_remote_http_url(trimmed)?
    } else if trimmed.contains("://") {
        return Err("Disallowed URL scheme. Only http:// and https:// streams are supported.".to_string());
    } else {
        let (rec_dir, tracked_recordings) = {
            let store = state.store.read().await;
            let rec_dir = store
                .settings
                .recordings_dir
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| state.default_recordings_dir.clone());
            let rec_paths: Vec<PathBuf> = store
                .recordings
                .iter()
                .map(|r| PathBuf::from(&r.file_path))
                .collect();
            (rec_dir, rec_paths)
        };
        let dl_dir = rec_dir.join("Downloads");
        let tracked_downloads: Vec<PathBuf> = downloads
            .items
            .lock()
            .await
            .iter()
            .map(|d| PathBuf::from(&d.file_path))
            .collect();
        let mut tracked = tracked_recordings;
        tracked.extend(tracked_downloads);
        let canon = validate_tracked_local_media_path(trimmed, &[rec_dir, dl_dir], &tracked)?;
        canon.to_string_lossy().to_string()
    };

    if let Some(b) = bounds {
        if let Ok(mut guard) = mpv.bounds.lock() {
            *guard = Some(b);
        }
    }

    let instance = mpv.ensure_initialized(&app).await?;

    if let Some(b) = bounds {
        mpv.visible.store(true, Ordering::SeqCst);
        mpv.apply_window_bounds(&app, b, true)?;
    } else {
        mpv.apply_window_visibility(&app, true)?;
    }

    let valid_start = start_secs.filter(|s| s.is_finite() && *s > 5.0);
    if let Ok(mut pending) = mpv.pending_resume_secs.lock() {
        *pending = valid_start;
    }

    // Resolve live channel target for passive probing from local proxy stream_registry.
    let probe_target = resolve_probe_target_from_url(&state, &validated_target).await;
    if let Ok(mut db_slot) = mpv.catalog_db.lock() {
        *db_slot = Some(state.catalog_db.clone());
    }
    if let Ok(mut tracker) = mpv.probe_tracker.lock() {
        tracker.reset(probe_target);
    }
    if let Some(start) = valid_start {
        let _ = instance.set_property_string("start", &format!("{start:.3}"));
    } else {
        let _ = instance.set_property_string("start", "none");
    }

    resolve_and_apply_audio_for_playback(&state, &mpv, &instance, canonical_id.as_deref()).await;

    instance.set_property_flag("pause", false)?;
    instance.command(&["loadfile", &validated_target, "replace"])?;
    let _ = instance.set_property_flag("pause", false);
    let _ = mpv.playback_active_tx.send(true);

    Ok(sync_and_emit_state(&app, &mpv, &instance).await)
}

#[tauri::command]
pub async fn mpv_switch_feed(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    mpv: State<'_, Arc<MpvManager>>,
    url: String,
    provider_id: Option<String>,
    remote_id: Option<String>,
    stop_first: Option<bool>,
    delay_ms: Option<u64>,
    canonical_id: Option<String>,
) -> Result<MpvPlaybackState, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("Stream URL cannot be empty".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("Stream target must not start with '-'".to_string());
    }
    let validated_target = validate_remote_http_url(trimmed)?;

    // Immediately cancel the previous feed's 5-second passive probe timer so telemetry
    // never writes to the old provider_channel_id while switching.
    if let Ok(mut tracker) = mpv.probe_tracker.lock() {
        tracker.reset(None);
    }
    if let Ok(mut pending) = mpv.pending_resume_secs.lock() {
        *pending = None;
    }

    let instance = mpv.ensure_initialized(&app).await?;
    mpv.apply_window_visibility(&app, true)?;

    // Same-provider switch: stop the old connection first and wait >= 400 ms so
    // single-connection IPTV accounts don't hit "Max connections reached".
    let requested_delay = delay_ms.unwrap_or(0);
    let should_stop = stop_first.unwrap_or(requested_delay > 0);
    if should_stop {
        let _ = instance.command(&["stop"]);
        let wait_ms = requested_delay.max(crate::failover_ranker::SAME_PROVIDER_SWITCH_DELAY_MS);
        tokio::time::sleep(Duration::from_millis(wait_ms)).await;
    } else if requested_delay > 0 {
        tokio::time::sleep(Duration::from_millis(requested_delay)).await;
    }

    let explicit_target = match (provider_id, remote_id) {
        (Some(pid), Some(rid)) if !pid.trim().is_empty() && !rid.trim().is_empty() => {
            Some(ProbeTarget {
                provider_id: pid.trim().to_string(),
                remote_id: rid.trim().to_string(),
            })
        }
        _ => None,
    };
    let probe_target = match explicit_target {
        Some(t) => Some(t),
        None => resolve_probe_target_from_url(&state, &validated_target).await,
    };

    if let Ok(mut db_slot) = mpv.catalog_db.lock() {
        *db_slot = Some(state.catalog_db.clone());
    }
    if let Ok(mut tracker) = mpv.probe_tracker.lock() {
        tracker.reset(probe_target);
    }

    let _ = instance.set_property_string("start", "none");
    let effective_canonical = canonical_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| mpv.active_canonical_id());
    resolve_and_apply_audio_for_playback(&state, &mpv, &instance, effective_canonical.as_deref())
        .await;
    let _ = instance.set_property_flag("pause", false);
    instance.command(&["loadfile", &validated_target, "replace"])?;
    let _ = instance.set_property_flag("pause", false);
    let _ = mpv.playback_active_tx.send(true);

    Ok(sync_and_emit_state(&app, &mpv, &instance).await)
}

#[tauri::command]
pub async fn mpv_pause_toggle(
    app: AppHandle,
    mpv: State<'_, Arc<MpvManager>>,
) -> Result<bool, String> {
    let instance = mpv.get_active_instance()?;
    let currently_paused = instance.get_property_flag("pause").unwrap_or(false);
    let next_paused = !currently_paused;
    instance.set_property_flag("pause", next_paused)?;

    sync_and_emit_state(&app, &mpv, &instance).await;
    Ok(next_paused)
}

#[tauri::command]
pub async fn mpv_seek(
    app: AppHandle,
    mpv: State<'_, Arc<MpvManager>>,
    seconds: f64,
    relative: Option<bool>,
) -> Result<(), String> {
    if !seconds.is_finite() {
        return Err("Seek target must be a finite number".to_string());
    }
    let instance = mpv.get_active_instance()?;
    let mode = if relative.unwrap_or(false) {
        "relative"
    } else {
        "absolute"
    };
    let target = format!("{seconds:.3}");
    instance.command(&["seek", &target, mode])?;

    sync_and_emit_state(&app, &mpv, &instance).await;
    Ok(())
}

#[tauri::command]
pub async fn mpv_set_volume(
    app: AppHandle,
    mpv: State<'_, Arc<MpvManager>>,
    level: f64,
) -> Result<f64, String> {
    if !level.is_finite() {
        return Err("Volume level must be a finite number".to_string());
    }
    let base_clamped = level.clamp(0.0, 100.0);
    let channel_offset = {
        if let Ok(mut audio) = mpv.audio_runtime.lock() {
            audio.base_volume = base_clamped;
            audio.channel_volume_offset
        } else {
            0
        }
    };
    let effective = compute_effective_volume(base_clamped, channel_offset);
    let instance = mpv.get_active_instance()?;
    instance.set_property_f64("volume", effective)?;

    sync_and_emit_state(&app, &mpv, &instance).await;
    Ok(base_clamped)
}

#[tauri::command]
pub async fn mpv_apply_audio_settings(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    mpv: State<'_, Arc<MpvManager>>,
    norm_preset: Option<String>,
    normalize_downmix: Option<bool>,
    volume_offset: Option<i32>,
) -> Result<MpvPlaybackState, String> {
    let (global_preset, global_downmix) = {
        let store = state.store.read().await;
        (
            store.settings.audio_norm_preset.clone(),
            store.settings.audio_normalize_downmix,
        )
    };
    let next_downmix = normalize_downmix.unwrap_or(global_downmix);
    let (effective_preset, next_offset, base_volume) = {
        let mut audio = mpv
            .audio_runtime
            .lock()
            .map_err(|_| "MPV audio mutex poisoned".to_string())?;
        let preset_str = match norm_preset.as_deref() {
            Some(p) => validate_audio_norm_preset(p)?.to_string(),
            None => resolve_audio_norm_preset(&global_preset, audio.active_norm_override.as_deref())
                .to_string(),
        };
        if let Some(off) = volume_offset {
            if !(AUDIO_VOLUME_OFFSET_MIN..=AUDIO_VOLUME_OFFSET_MAX).contains(&off) {
                return Err(format!(
                    "volume_offset {off} out of range: expected {AUDIO_VOLUME_OFFSET_MIN}..={AUDIO_VOLUME_OFFSET_MAX}"
                ));
            }
            audio.channel_volume_offset = off;
        }
        audio.audio_norm_preset = preset_str.clone();
        audio.audio_normalize_downmix = next_downmix;
        (preset_str, audio.channel_volume_offset, audio.base_volume)
    };

    if let Ok(instance) = mpv.get_active_instance() {
        let warning = instance.apply_audio_runtime(
            &effective_preset,
            next_downmix,
            base_volume,
            next_offset,
        );
        if let Ok(mut audio) = mpv.audio_runtime.lock() {
            audio.audio_norm_warning = warning;
        }
        return Ok(sync_and_emit_state(&app, &mpv, &instance).await);
    }

    let mut state_snap = mpv.latest_state.read().await.clone();
    mpv.enrich_snapshot(&mut state_snap);
    Ok(state_snap)
}

#[tauri::command]
pub async fn mpv_set_audio_track(
    app: AppHandle,
    mpv: State<'_, Arc<MpvManager>>,
    id: i64,
) -> Result<(), String> {
    let instance = mpv.get_active_instance()?;
    if id <= 0 {
        instance.set_property_string("aid", "no")?;
    } else {
        instance.set_property_i64("aid", id)?;
    }

    sync_and_emit_state(&app, &mpv, &instance).await;
    Ok(())
}

#[tauri::command]
pub async fn mpv_set_subtitle_track(
    app: AppHandle,
    mpv: State<'_, Arc<MpvManager>>,
    id: i64,
) -> Result<(), String> {
    let instance = mpv.get_active_instance()?;
    if id <= 0 {
        instance.set_property_string("sid", "no")?;
    } else {
        instance.set_property_i64("sid", id)?;
    }

    sync_and_emit_state(&app, &mpv, &instance).await;
    Ok(())
}

#[tauri::command]
pub async fn mpv_load_subtitle(
    app: AppHandle,
    mpv: State<'_, Arc<MpvManager>>,
    path: String,
) -> Result<MpvPlaybackState, String> {
    let safe_path = validate_subtitle_path(&path)?;
    let safe_path_str = safe_path.to_string_lossy().to_string();
    let instance = mpv.get_active_instance()?;
    instance.command(&["sub-add", &safe_path_str, "select"])?;

    Ok(sync_and_emit_state(&app, &mpv, &instance).await)
}

#[tauri::command]
pub async fn mpv_stop(
    app: AppHandle,
    mpv: State<'_, Arc<MpvManager>>,
) -> Result<(), String> {
    let _ = mpv.apply_window_visibility(&app, false);
    let _ = mpv.playback_active_tx.send(false);
    if let Ok(mut tracker) = mpv.probe_tracker.lock() {
        tracker.reset(None);
    }
    if let Ok(instance) = mpv.get_active_instance() {
        let _ = instance.command(&["stop"]);
        let mut snapshot = instance.snapshot_state();
        snapshot.active = false;
        {
            let mut guard = mpv.latest_state.write().await;
            *guard = snapshot.clone();
        }
        let _ = app.emit("mpv://state", &snapshot);
    }
    Ok(())
}

#[tauri::command]
pub async fn mpv_get_state(mpv: State<'_, Arc<MpvManager>>) -> Result<MpvPlaybackState, String> {
    if let Ok(instance) = mpv.get_active_instance() {
        let mut snapshot = instance.snapshot_state();
        mpv.enrich_snapshot(&mut snapshot);
        let mut guard = mpv.latest_state.write().await;
        *guard = snapshot.clone();
        return Ok(snapshot);
    }

    // Check library availability without failing if not yet initialized
    match LibMpvApi::load() {
        Ok(_) => {
            let mut state = mpv.latest_state.read().await.clone();
            state.available = true;
            state.error = None;
            Ok(state)
        }
        Err(err) => {
            let mut state = mpv.latest_state.read().await.clone();
            state.available = false;
            state.active = false;
            state.error = Some(err);
            Ok(state)
        }
    }
}

#[tauri::command]
pub async fn mpv_set_bounds(
    app: AppHandle,
    mpv: State<'_, Arc<MpvManager>>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> Result<(), String> {
    let bounds = MpvBounds {
        x,
        y,
        width: width.max(1),
        height: height.max(1),
    };
    if let Ok(mut guard) = mpv.bounds.lock() {
        *guard = Some(bounds);
    }
    let show = mpv.visible.load(Ordering::SeqCst);
    mpv.apply_window_bounds(&app, bounds, show)
}

#[tauri::command]
pub async fn mpv_set_visible(
    app: AppHandle,
    mpv: State<'_, Arc<MpvManager>>,
    visible: bool,
) -> Result<(), String> {
    mpv.apply_window_visibility(&app, visible)
}

async fn resolve_probe_target_from_url(state: &AppState, url_str: &str) -> Option<ProbeTarget> {
    let parsed = Url::parse(url_str).ok()?;
    let stream_id = parsed
        .query_pairs()
        .find(|(k, _)| k == "stream_id")
        .map(|(_, v)| v.into_owned())?;
    let reg = state.stream_registry.read().await;
    let entry = reg.get(&stream_id)?;
    if !entry.is_live {
        return None;
    }
    let remote_id = entry.item_id.as_ref()?.clone();
    if entry.portal_id.is_empty() || remote_id.is_empty() {
        return None;
    }
    Some(ProbeTarget {
        provider_id: entry.portal_id.clone(),
        remote_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passive_probe_tracker_requires_5s_advancing_playback_with_width() {
        let mut tracker = PassiveProbeTracker::default();
        let target = ProbeTarget {
            provider_id: "p1".to_string(),
            remote_id: "ch1".to_string(),
        };
        tracker.reset(Some(target.clone()));
        let t0 = Instant::now();

        // Zero/missing width never triggers.
        assert!(tracker
            .observe(t0, true, false, false, false, 1.0, Some(0))
            .is_none());
        assert!(tracker
            .observe(t0 + Duration::from_secs(1), true, false, false, false, 2.0, None)
            .is_none());

        // Advancing with width > 0 starts timer at t+2s.
        assert!(tracker
            .observe(
                t0 + Duration::from_secs(2),
                true,
                false,
                false,
                false,
                2.0,
                Some(1920)
            )
            .is_none());
        // Not yet 5s elapsed.
        assert!(tracker
            .observe(
                t0 + Duration::from_secs(6),
                true,
                false,
                false,
                false,
                6.0,
                Some(1920)
            )
            .is_none());
        // Buffering/paused does not trigger.
        assert!(tracker
            .observe(
                t0 + Duration::from_secs(7),
                true,
                false,
                true,
                false,
                7.0,
                Some(1920)
            )
            .is_none());
        // 5s of advancing playback with width > 0 triggers exactly once.
        let hit = tracker.observe(
            t0 + Duration::from_secs(7),
            true,
            false,
            false,
            false,
            7.0,
            Some(1920),
        );
        assert_eq!(hit, Some(target));
        assert!(tracker
            .observe(
                t0 + Duration::from_secs(9),
                true,
                false,
                false,
                false,
                9.0,
                Some(1920)
            )
            .is_none());
    }

    #[test]
    fn audio_norm_filter_builder_uses_named_label_and_no_volnorm() {
        let off = build_audio_norm_af_command("off").unwrap();
        assert_eq!(off, vec!["af", "remove", "@sp_norm"]);

        let night = build_audio_norm_af_command("night").unwrap();
        assert_eq!(
            night,
            vec!["af", "add", "@sp_norm:lavfi=[dynaudnorm=f=150:g=15:p=0.95]"]
        );

        let dialogue = build_audio_norm_af_command("dialogue").unwrap();
        assert_eq!(dialogue, vec!["af", "add", "@sp_norm:lavfi=[speechnorm]"]);

        let loudnorm = build_audio_norm_af_command("loudnorm").unwrap();
        assert_eq!(
            loudnorm,
            vec!["af", "add", "@sp_norm:lavfi=[loudnorm=I=-16:TP=-1.5:LRA=11]"]
        );

        for directive in [off, night, dialogue, loudnorm] {
            let joined = directive.join(" ");
            assert!(joined.contains("@sp_norm"));
            assert!(!joined.contains("volnorm"));
        }

        assert!(build_audio_norm_af_command("volnorm").is_err());
        assert!(build_audio_norm_af_command("turbo").is_err());
    }

    #[test]
    fn effective_volume_clamps_properly() {
        assert_eq!(compute_effective_volume(100.0, 50), 150.0);
        assert_eq!(compute_effective_volume(10.0, -30), 0.0);
        assert_eq!(compute_effective_volume(80.0, 20), 100.0);
        assert_eq!(compute_effective_volume(80.0, -15), 65.0);
        assert_eq!(compute_effective_volume(120.0, 50), 150.0);
        assert_eq!(compute_effective_volume(50.0, 999), 100.0);
        assert_eq!(compute_effective_volume(50.0, -999), 20.0);
    }

    #[test]
    fn audio_norm_preset_resolution_prefers_override_and_falls_back() {
        assert_eq!(resolve_audio_norm_preset("night", None), "night");
        assert_eq!(resolve_audio_norm_preset("off", Some("dialogue")), "dialogue");
        assert_eq!(resolve_audio_norm_preset("loudnorm", Some("off")), "off");
        assert_eq!(resolve_audio_norm_preset("night", Some("invalid")), "night");
        assert_eq!(resolve_audio_norm_preset("invalid", None), "off");
    }
}
