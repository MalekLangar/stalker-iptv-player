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
        if !trimmed.is_empty() && Path::new(trimmed).exists() {
            return Some(trimmed.to_string());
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

pub fn spawn_vlc_detached(
    vlc_bin: &str,
    stream_url: &str,
    referer_url: &str,
    title: &str,
    start_time_secs: Option<u64>,
) -> Result<(), String> {
    let sanitized_title = title.replace(['\n', '\r'], " ").trim().to_string();
    let normalized_referer = normalize_portal_referer(referer_url);
    let mut cmd = Command::new(vlc_bin);
    let mut args = vec![
        stream_url.to_string(),
        format!("--http-user-agent={MAG_USER_AGENT}"),
    ];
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

    eprintln!("[vlc spawn] bin={vlc_bin:?} args={args:?}");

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
    let sanitized_title = title.replace(['\n', '\r'], " ").trim().to_string();
    let normalized_referer = normalize_portal_referer(referer_url);
    let mut cmd = Command::new(mpv_bin);
    let mut args = vec![
        stream_url.to_string(),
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