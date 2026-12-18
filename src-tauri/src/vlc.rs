use crate::security::{redact_url_for_log, validate_remote_http_url, validate_vlc_custom_path};
use crate::stalker::MAG_USER_AGENT;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn detect_vlc_executable() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        let candidates = [
            r"C:\Program Files\VideoLAN\VLC\vlc.exe",
            r"C:\Program Files (x86)\VideoLAN\VLC\vlc.exe",
        ];
        for path in candidates {
            if Path::new(path).exists() {
                return Some(path.to_string());
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        let candidates = [
            "/Applications/VLC.app/Contents/MacOS/VLC",
            "/usr/local/bin/vlc",
            "/opt/homebrew/bin/vlc",
        ];
        for path in candidates {
            if Path::new(path).exists() {
                return Some(path.to_string());
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            let user_app = format!("{home}/Applications/VLC.app/Contents/MacOS/VLC");
            if Path::new(&user_app).exists() {
                return Some(user_app);
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        let candidates = [
            "/usr/bin/vlc",
            "/usr/local/bin/vlc",
            "/snap/bin/vlc",
            "/var/lib/flatpak/exports/bin/org.videolan.VLC",
        ];
        for path in candidates {
            if Path::new(path).exists() {
                return Some(path.to_string());
            }
        }
    }

    which::which("vlc")
        .ok()
        .map(|p: PathBuf| p.to_string_lossy().to_string())
}

pub fn detect_mpv_executable() -> Option<String> {
    #[cfg(target_os = "windows")]
    {
        let candidates = [
            r"C:\Program Files\mpv\mpv.exe",
            r"C:\Program Files (x86)\mpv\mpv.exe",
            r"C:\mpv\mpv.exe",
        ];
        for path in candidates {
            if Path::new(path).exists() {
                return Some(path.to_string());
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let candidates = [
            "/Applications/mpv.app/Contents/MacOS/mpv",
            "/opt/homebrew/bin/mpv",
            "/usr/local/bin/mpv",
        ];
        for path in candidates {
            if Path::new(path).exists() {
                return Some(path.to_string());
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        for path in ["/usr/bin/mpv", "/usr/local/bin/mpv"] {
            if Path::new(path).exists() {
                return Some(path.to_string());
            }
        }
    }
    which::which("mpv")
        .ok()
        .map(|p: PathBuf| p.to_string_lossy().to_string())
}

pub fn resolve_vlc_path(custom_path: Option<&str>) -> Option<String> {
    if let Some(custom) = custom_path {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            if let Ok(canon) = validate_vlc_custom_path(trimmed) {
                return Some(canon.to_string_lossy().to_string());
            }
        }
    }
    detect_vlc_executable()
}

pub fn normalize_portal_referer(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.ends_with("/c") {
        return format!("{trimmed}/");
    }
    if trimmed.ends_with(".php") || trimmed.ends_with(".html") || trimmed.ends_with(".htm") {
        let base_dir = trimmed
            .rsplit_once('/')
            .map(|(b, _)| b)
            .unwrap_or(trimmed);
        let base_dir = base_dir.strip_suffix("/server").unwrap_or(base_dir);
        return format!("{}/c/", base_dir.trim_end_matches('/'));
    }
    format!("{trimmed}/c/")
}

fn validate_player_target(target: &str) -> Result<String, String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("Player target cannot be empty.".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("Player target must not start with '-'.".to_string());
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return validate_remote_http_url(trimmed);
    }
    if trimmed.contains("://") {
        return Err("Unsupported media URL scheme. Only http:// and https:// are allowed.".to_string());
    }
    let canon = std::fs::canonicalize(trimmed)
        .map_err(|_| "Local media file does not exist or cannot be accessed.".to_string())?;
    if !canon.is_file() {
        return Err("Local media target must be a regular file.".to_string());
    }
    if !crate::security::has_allowed_extension(&canon, crate::security::ALLOWED_MEDIA_EXTENSIONS) {
        return Err("Unsupported local media file extension.".to_string());
    }
    Ok(canon.to_string_lossy().to_string())
}

pub fn spawn_vlc_detached(
    vlc_bin: &str,
    stream_url: &str,
    referer_url: &str,
    title: &str,
    start_time_secs: Option<u64>,
) -> Result<(), String> {
    let safe_target = validate_player_target(stream_url)?;
    let sanitized_title = title.replace(['\n', '\r'], " ").trim().to_string();
    let normalized_referer = normalize_portal_referer(referer_url);
    let mut cmd = Command::new(vlc_bin);
    let mut args = vec![format!("--http-user-agent={MAG_USER_AGENT}")];
    if !normalized_referer.is_empty() {
        args.push(format!("--http-referrer={normalized_referer}"));
    }
    args.push("--http-reconnect".to_string());
    if let Some(secs) = start_time_secs.filter(|&s| s > 5) {
        args.push(format!("--start-time={secs}"));
    }
    if !sanitized_title.is_empty() {
        args.push(format!("--meta-title={sanitized_title}"));
    }
    args.push("--".to_string());
    args.push(safe_target.clone());

    #[cfg(debug_assertions)]
    eprintln!(
        "[vlc spawn] bin={vlc_bin:?} target={}",
        redact_url_for_log(&safe_target)
    );

    for arg in &args {
        cmd.arg(arg);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        const DETACHED_PROCESS: u32 = 0x00000008;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);
    }

    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to launch VLC ({vlc_bin}): {e}"))
}

pub fn spawn_mpv_detached(
    mpv_bin: &str,
    stream_url: &str,
    referer_url: &str,
    title: &str,
    start_time_secs: Option<u64>,
) -> Result<(), String> {
    let safe_target = validate_player_target(stream_url)?;
    let sanitized_title = title.replace(['\n', '\r'], " ").trim().to_string();
    let normalized_referer = normalize_portal_referer(referer_url);
    let mut cmd = Command::new(mpv_bin);
    let mut args = vec![
        "--hwdec=auto-safe".to_string(),
        format!("--user-agent={MAG_USER_AGENT}"),
    ];
    if !normalized_referer.is_empty() {
        args.push(format!("--referrer={normalized_referer}"));
    }
    if let Some(secs) = start_time_secs.filter(|&s| s > 5) {
        args.push(format!("--start={secs}"));
    }
    if !sanitized_title.is_empty() {
        args.push(format!("--force-media-title={sanitized_title}"));
    }
    args.push("--".to_string());
    args.push(safe_target);

    for arg in &args {
        cmd.arg(arg);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;
        const DETACHED_PROCESS: u32 = 0x00000008;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS);
    }

    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to launch MPV ({mpv_bin}): {e}"))
}