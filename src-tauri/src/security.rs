use reqwest::header::{HeaderValue, HeaderMap};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use subtle::ConstantTimeEq;
use url::Url;

pub const ALLOWED_MEDIA_EXTENSIONS: &[&str] = &[
    "ts", "mp4", "mkv", "avi", "mov", "m4v", "webm", "flv", "m3u8",
];

pub const ALLOWED_SUBTITLE_EXTENSIONS: &[&str] = &["srt", "ass", "ssa", "vtt", "sub", "idx"];

pub const ALLOWED_M3U_EXTENSIONS: &[&str] = &["m3u", "m3u8"];

pub const MAX_PLAYLIST_BYTES: usize = 100 * 1024 * 1024;
pub const MAX_API_JSON_BYTES: usize = 50 * 1024 * 1024;
pub const MAX_HLS_MANIFEST_BYTES: usize = 2 * 1024 * 1024;

/// Reads an HTTP response body into memory while strictly enforcing `max_bytes`.
/// Rejects upfront if `Content-Length` exceeds the cap and aborts incrementally
/// while streaming chunks so missing or spoofed `Content-Length` cannot OOM the app.
pub async fn read_response_bytes_limited(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if let Some(len) = resp.content_length() {
        if len > max_bytes as u64 {
            return Err(format!(
                "Response body too large ({len} bytes exceeds limit of {max_bytes} bytes)."
            ));
        }
    }

    let initial_cap = resp
        .content_length()
        .map(|l| (l as usize).min(max_bytes).min(1024 * 1024))
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(initial_cap);

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Failed reading response body: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!(
                "Response body exceeded maximum allowed size of {max_bytes} bytes."
            ));
        }
        buf.extend_from_slice(&chunk);
    }

    Ok(buf)
}

/// Reads an HTTP response body as lossy UTF-8 text with a hard byte limit.
pub async fn read_response_text_limited(
    resp: reqwest::Response,
    max_bytes: usize,
) -> Result<String, String> {
    let bytes = read_response_bytes_limited(resp, max_bytes).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Generates a 256-bit cryptographically secure random hex string (64 chars).
/// Fails hard if the OS CSPRNG is unavailable — never falls back to a constant.
pub fn generate_random_hex_256() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|e| format!("Failed to generate cryptographically secure random token: {e}"))?;
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

/// Constant-time string equality check using `subtle::ConstantTimeEq`.
/// Note: rejects length mismatches immediately without leaking byte content.
pub fn ct_eq_str(a: &str, b: &str) -> bool {
    let a_bytes = a.as_bytes();
    let b_bytes = b.as_bytes();
    if a_bytes.len() != b_bytes.len() {
        return false;
    }
    bool::from(a_bytes.ct_eq(b_bytes))
}

/// Builds a Reqwest client with explicit TLS verification and redirect policy.
pub fn build_http_client(
    allow_insecure_tls: bool,
    follow_redirects: bool,
) -> Result<reqwest::Client, String> {
    let redirect_policy = if follow_redirects {
        reqwest::redirect::Policy::limited(10)
    } else {
        reqwest::redirect::Policy::none()
    };

    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .redirect(redirect_policy)
        .tcp_nodelay(true)
        .pool_max_idle_per_host(6);

    if allow_insecure_tls {
        builder = builder.danger_accept_invalid_certs(true);
    }

    builder
        .build()
        .map_err(|e| format!("Failed to construct HTTP client: {e}"))
}

/// Returns a validated `Access-Control-Allow-Origin` header value strictly matching
/// Tauri WebView origins (plus Vite dev server under debug builds only).
pub fn cors_origin_header(req_headers: &HeaderMap) -> Option<HeaderValue> {
    let origin = req_headers.get(reqwest::header::ORIGIN)?.to_str().ok()?.trim();
    let lower = origin.to_ascii_lowercase();
    let allowed = matches!(
        lower.as_str(),
        "tauri://localhost" | "http://tauri.localhost" | "https://tauri.localhost"
    ) || (cfg!(debug_assertions) && lower == "http://localhost:1420");

    if allowed {
        HeaderValue::from_str(origin).ok()
    } else {
        None
    }
}

/// Returns true if an IP address belongs to loopback, unspecified, link-local,
/// multicast, broadcast, or RFC1918/ULA private ranges.
pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    }
}

fn is_blocked_ipv4(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    v4.is_loopback()
        || v4.is_unspecified()
        || octets[0] == 0 // 0.0.0.0/8 ("this host on this network")
        || v4.is_link_local() // 169.254.0.0/16
        || v4.is_multicast() // 224.0.0.0/4
        || v4.is_private() // 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16
        || v4.is_broadcast() // 255.255.255.255
}

fn is_blocked_ipv6(v6: Ipv6Addr) -> bool {
    if let Some(mapped) = v6.to_ipv4_mapped() {
        return is_blocked_ipv4(mapped);
    }
    let seg0 = v6.segments()[0];
    let is_ula = (seg0 & 0xfe00) == 0xfc00; // fc00::/7
    let is_link_local = (seg0 & 0xffc0) == 0xfe80; // fe80::/10
    v6.is_loopback()
        || v6.is_unspecified()
        || v6.is_multicast()
        || is_ula
        || is_link_local
}

/// Extracts a normalized lowercase hostname from either a full URL or bare host string.
pub fn extract_host_lower(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let with_scheme = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    Url::parse(&with_scheme)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.trim_matches(['[', ']']).to_ascii_lowercase()))
}

/// Returns `(scheme, host_lower, port_or_default)` for origin comparisons.
pub fn url_origin(url_str: &str) -> Option<(String, String, u16)> {
    let parsed = Url::parse(url_str.trim()).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    let host = parsed.host_str()?.trim_matches(['[', ']']).to_ascii_lowercase();
    let port = parsed.port_or_known_default()?;
    Some((scheme, host, port))
}

/// Validates a target upstream URL before fetching or following a redirect hop:
/// - Must parse as `http://` or `https://` with a non-empty host.
/// - Allows private/loopback IPs ONLY if the host explicitly matches `portal_base_host`.
/// - Otherwise resolves the host via DNS and rejects any loopback, unspecified,
///   link-local, multicast, broadcast, or private RFC1918/ULA address.
pub async fn validate_upstream_url(
    url_str: &str,
    portal_base_host: &str,
) -> Result<Url, String> {
    let trimmed = url_str.trim();
    if trimmed.is_empty() {
        return Err("Upstream URL cannot be empty.".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("Upstream URL must not start with '-'.".to_string());
    }

    let parsed = Url::parse(trimmed).map_err(|e| format!("Invalid upstream URL: {e}"))?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(format!(
            "Disallowed URL scheme '{scheme}'. Only http and https are permitted."
        ));
    }

    let raw_host = parsed
        .host_str()
        .ok_or_else(|| "Upstream URL is missing a host.".to_string())?;
    let host_clean = raw_host.trim_matches(['[', ']']);
    let host_lower = host_clean.to_ascii_lowercase();

    // Explicitly permit the user-configured portal host even if it is on a LAN/loopback address.
    if let Some(portal_host) = extract_host_lower(portal_base_host) {
        if !portal_host.is_empty() && host_lower == portal_host {
            return Ok(parsed);
        }
    }

    if host_lower == "localhost" || host_lower.ends_with(".localhost") {
        return Err("Upstream host resolves to a blocked loopback address.".to_string());
    }

    if let Ok(ip) = host_clean.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(format!(
                "Blocked upstream IP address ({ip}) outside configured portal host."
            ));
        }
        return Ok(parsed);
    }

    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| "Unable to determine upstream port.".to_string())?;

    let addrs = tokio::net::lookup_host((host_clean, port))
        .await
        .map_err(|e| format!("DNS resolution failed for upstream host '{host_clean}': {e}"))?;

    let mut resolved_any = false;
    for addr in addrs {
        resolved_any = true;
        if is_blocked_ip(addr.ip()) {
            return Err(format!(
                "Upstream host '{host_clean}' resolved to a blocked address ({}).",
                addr.ip()
            ));
        }
    }

    if !resolved_any {
        return Err(format!("DNS resolution returned no addresses for '{host_clean}'."));
    }

    Ok(parsed)
}

/// Validates a remote HTTP/HTTPS URL string (for players/downloads).
pub fn validate_remote_http_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL cannot be empty.".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("URL must not start with '-'.".to_string());
    }
    let parsed = Url::parse(trimmed).map_err(|e| format!("Invalid URL: {e}"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(format!(
            "Unsupported URL scheme '{}'. Only http:// and https:// are allowed.",
            parsed.scheme()
        ));
    }
    if parsed.host_str().is_none() {
        return Err("URL is missing a hostname.".to_string());
    }
    Ok(trimmed.to_string())
}

pub fn has_allowed_extension(path: &Path, allowed: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|ext| allowed.iter().any(|a| ext.eq_ignore_ascii_case(a)))
        .unwrap_or(false)
}

/// Validates that a local media file exists, is a regular file, does not start with '-',
/// has an allowed media extension, resides inside one of `allowed_dirs`, AND matches
/// a tracked entry in `tracked_paths`.
pub fn validate_tracked_local_media_path(
    raw: &str,
    allowed_dirs: &[PathBuf],
    tracked_paths: &[PathBuf],
) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Media file path cannot be empty.".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("Invalid media file path.".to_string());
    }

    let canon = std::fs::canonicalize(trimmed)
        .map_err(|_| "Media file does not exist or cannot be accessed.".to_string())?;
    if !canon.is_file() {
        return Err("Media target must be a regular file.".to_string());
    }
    if !has_allowed_extension(&canon, ALLOWED_MEDIA_EXTENSIONS) {
        return Err("Unsupported media file extension.".to_string());
    }

    let in_allowed_dir = allowed_dirs.iter().any(|dir| {
        std::fs::canonicalize(dir)
            .map(|cdir| canon.starts_with(&cdir))
            .unwrap_or(false)
    });
    if !in_allowed_dir {
        return Err("Media file must reside inside the configured recordings or downloads directory.".to_string());
    }

    let is_tracked = tracked_paths.iter().any(|tp| {
        std::fs::canonicalize(tp)
            .map(|ctp| ctp == canon)
            .unwrap_or(false)
    });
    if !is_tracked {
        return Err("Media file does not match any tracked recording or download.".to_string());
    }

    Ok(canon)
}

/// Validates a local subtitle file path: no leading '-', canonicalized regular file,
/// and allowed subtitle extension.
pub fn validate_subtitle_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Subtitle path cannot be empty.".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("Invalid subtitle path.".to_string());
    }
    let canon = std::fs::canonicalize(trimmed)
        .map_err(|_| "Subtitle file does not exist or cannot be accessed.".to_string())?;
    if !canon.is_file() {
        return Err("Subtitle path must point to a regular file.".to_string());
    }
    if !has_allowed_extension(&canon, ALLOWED_SUBTITLE_EXTENSIONS) {
        return Err("Unsupported subtitle extension. Allowed: .srt, .ass, .ssa, .vtt, .sub, .idx.".to_string());
    }
    Ok(canon)
}

/// Validates a custom VLC executable path: canonicalized existing regular file
/// whose filename is `vlc.exe` on Windows or `vlc`/`VLC` on Unix/macOS.
pub fn validate_vlc_custom_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("VLC executable path cannot be empty.".to_string());
    }
    let canon = std::fs::canonicalize(trimmed)
        .map_err(|_| "Configured VLC executable path does not exist.".to_string())?;
    if !canon.is_file() {
        return Err("Configured VLC path must be a regular file.".to_string());
    }
    let file_name = canon
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "Invalid VLC executable filename.".to_string())?;

    #[cfg(target_os = "windows")]
    let valid_name = file_name.eq_ignore_ascii_case("vlc.exe");
    #[cfg(not(target_os = "windows"))]
    let valid_name = file_name.eq_ignore_ascii_case("vlc");

    if !valid_name {
        #[cfg(target_os = "windows")]
        return Err("Custom VLC path must point to vlc.exe.".to_string());
        #[cfg(not(target_os = "windows"))]
        return Err("Custom VLC path must point to the vlc executable.".to_string());
    }
    Ok(canon)
}

/// Returns true if a path contains any `..` parent traversal segment.
pub fn contains_parent_dir(path: &Path) -> bool {
    path.components().any(|c| matches!(c, Component::ParentDir))
}

/// Validates a local M3U playlist file path: no leading '-', canonicalized regular file,
/// and `.m3u` / `.m3u8` extension (case-insensitive).
pub fn validate_local_m3u_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Local M3U path cannot be empty.".to_string());
    }
    if trimmed.starts_with('-') {
        return Err("Invalid local M3U path.".to_string());
    }
    let canon = std::fs::canonicalize(trimmed)
        .map_err(|_| "Local M3U file does not exist or cannot be accessed.".to_string())?;
    if !canon.is_file() {
        return Err("Local M3U path must point to a regular file.".to_string());
    }
    if !has_allowed_extension(&canon, ALLOWED_M3U_EXTENSIONS) {
        return Err("Local M3U file must have a .m3u or .m3u8 extension.".to_string());
    }
    Ok(canon)
}

fn is_forbidden_system_dir(canon_path: &Path) -> bool {
    // Reject filesystem roots (e.g. `/` or `C:\`).
    if canon_path.parent().is_none() {
        return true;
    }

    #[cfg(target_os = "windows")]
    {
        let normalized = canon_path
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_ascii_lowercase();
        let mut forbidden: Vec<String> = vec![
            r"c:\windows".to_string(),
            r"c:\program files".to_string(),
            r"c:\program files (x86)".to_string(),
        ];
        for env_key in ["SystemRoot", "WINDIR", "ProgramFiles", "ProgramFiles(x86)"] {
            if let Ok(val) = std::env::var(env_key) {
                let low = val.trim().trim_end_matches('\\').to_ascii_lowercase();
                if !low.is_empty() && !forbidden.contains(&low) {
                    forbidden.push(low);
                }
            }
        }
        return forbidden.iter().any(|dir| {
            normalized == *dir || normalized.starts_with(&format!(r"{dir}\"))
        });
    }

    #[cfg(not(target_os = "windows"))]
    {
        let forbidden = [
            "/etc", "/usr", "/bin", "/sbin", "/System", "/Library", "/proc", "/sys", "/dev",
            "/boot", "/root",
        ];
        forbidden
            .iter()
            .any(|dir| canon_path == Path::new(dir) || canon_path.starts_with(Path::new(dir)))
    }
}

/// Validates a user-configured recordings/downloads base directory:
/// - Rejects `..` parent traversal segments.
/// - Requires an absolute path.
/// - Canonicalizes the nearest existing ancestor and rejects OS system roots/directories.
pub fn validate_recordings_dir(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Recordings directory cannot be empty.".to_string());
    }
    let path = Path::new(trimmed);
    if contains_parent_dir(path) {
        return Err("Recordings directory must not contain '..' traversal segments.".to_string());
    }
    if !path.is_absolute() {
        return Err("Recordings directory must be an absolute path.".to_string());
    }

    let mut ancestor = path;
    while !ancestor.exists() {
        match ancestor.parent() {
            Some(p) => ancestor = p,
            None => return Err("Recordings directory has no valid existing parent.".to_string()),
        }
    }

    let canon_ancestor = std::fs::canonicalize(ancestor)
        .map_err(|_| "Cannot access recordings directory location.".to_string())?;
    if !canon_ancestor.is_dir() {
        return Err("Recordings directory path must refer to a directory.".to_string());
    }

    let resolved = if path.exists() {
        canon_ancestor
    } else {
        let suffix = path
            .strip_prefix(ancestor)
            .map_err(|_| "Invalid recordings directory path.".to_string())?;
        canon_ancestor.join(suffix)
    };

    if is_forbidden_system_dir(&resolved) {
        return Err("Recordings directory cannot point to an OS root or system directory.".to_string());
    }

    Ok(resolved)
}

fn is_sensitive_query_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    matches!(
        k.as_str(),
        "token"
            | "pass"
            | "password"
            | "pwd"
            | "mac"
            | "sig"
            | "signature"
            | "key"
            | "secret"
            | "auth"
            | "username"
            | "user"
            | "device_id"
            | "device_id2"
            | "sn"
    ) || k.contains("token")
        || k.contains("pass")
        || k.contains("secret")
        || k.contains("sig")
}

/// Redacts credentials from URLs prior to logging:
/// - Masks Xtream path credentials (`/live/<user>/<pass>/...`, `/movie/...`, `/series/...`, `/timeshift/...`).
/// - Replaces sensitive query parameter values with `***`.
pub fn redact_url_for_log(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let Ok(mut parsed) = Url::parse(trimmed) else {
        // Fallback for non-URL strings (e.g., local paths or malformed cmds)
        return trimmed
            .chars()
            .take(80)
            .collect::<String>()
            .replace('\n', " ");
    };

    let mut path_segments: Vec<String> = parsed
        .path()
        .split('/')
        .map(str::to_string)
        .collect();
    if path_segments.len() >= 4 {
        let first = path_segments[1].to_ascii_lowercase();
        if matches!(first.as_str(), "live" | "movie" | "series" | "timeshift") {
            path_segments[2] = "***".to_string();
            path_segments[3] = "***".to_string();
            parsed.set_path(&path_segments.join("/"));
        }
    }

    let pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .map(|(k, v)| {
            if is_sensitive_query_key(&k) {
                (k.into_owned(), "***".to_string())
            } else {
                (k.into_owned(), v.into_owned())
            }
        })
        .collect();

    if !pairs.is_empty() {
        let mut ser = parsed.query_pairs_mut();
        ser.clear();
        for (k, v) in pairs {
            ser.append_pair(&k, &v);
        }
    }

    parsed.to_string()
}

/// Formats an HTTP `HeaderMap` for debug logging with sensitive headers redacted.
pub fn redact_headers_for_log(headers: &HeaderMap) -> String {
    let mut parts = Vec::new();
    for (name, val) in headers {
        let low = name.as_str().to_ascii_lowercase();
        let display = if matches!(
            low.as_str(),
            "authorization"
                | "proxy-authorization"
                | "cookie"
                | "set-cookie"
                | "x-user-token"
                | "x-auth-token"
        ) {
            "<redacted>".to_string()
        } else {
            val.to_str().unwrap_or("<non-utf8>").to_string()
        };
        parts.push(format!("{name}: {display}"));
    }
    format!("{{{}}}", parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_random_token_and_ct_eq() {
        let t1 = generate_random_hex_256().expect("csprng");
        let t2 = generate_random_hex_256().expect("csprng");
        assert_eq!(t1.len(), 64);
        assert_ne!(t1, t2);
        assert!(ct_eq_str(&t1, &t1));
        assert!(!ct_eq_str(&t1, &t2));
        assert!(!ct_eq_str(&t1, "short"));
    }

    #[test]
    fn test_blocked_ips() {
        assert!(is_blocked_ip("127.0.0.1".parse().unwrap()));
        assert!(is_blocked_ip("0.0.0.0".parse().unwrap()));
        assert!(is_blocked_ip("0.1.2.3".parse().unwrap()));
        assert!(is_blocked_ip("169.254.169.254".parse().unwrap()));
        assert!(is_blocked_ip("10.0.0.5".parse().unwrap()));
        assert!(is_blocked_ip("172.16.5.1".parse().unwrap()));
        assert!(is_blocked_ip("192.168.1.10".parse().unwrap()));
        assert!(is_blocked_ip("224.0.0.1".parse().unwrap()));
        assert!(is_blocked_ip("::1".parse().unwrap()));
        assert!(is_blocked_ip("::".parse().unwrap()));
        assert!(is_blocked_ip("fe80::1".parse().unwrap()));
        assert!(is_blocked_ip("fc00::1".parse().unwrap()));
        assert!(is_blocked_ip("fd12::1".parse().unwrap()));
        assert!(is_blocked_ip("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!is_blocked_ip("8.8.8.8".parse().unwrap()));
        assert!(!is_blocked_ip("1.1.1.1".parse().unwrap()));
    }

    #[tokio::test]
    async fn test_validate_upstream_url() {
        assert!(validate_upstream_url("file:///etc/passwd", "http://portal.example.com").await.is_err());
        assert!(validate_upstream_url("http://127.0.0.1:8080/x", "http://portal.example.com").await.is_err());
        assert!(validate_upstream_url("http://169.254.169.254/latest", "http://portal.example.com").await.is_err());
        assert!(validate_upstream_url("http://192.168.1.10:8080/live/1.ts", "http://192.168.1.10:8080").await.is_ok());
        assert!(validate_upstream_url("http://8.8.8.8/live.ts", "http://portal.example.com").await.is_ok());
    }

    #[test]
    fn test_validate_remote_http_url() {
        assert!(validate_remote_http_url("https://example.com/a.m3u8").is_ok());
        assert!(validate_remote_http_url("http://example.com/a.ts").is_ok());
        assert!(validate_remote_http_url("--sout=#std").is_err());
        assert!(validate_remote_http_url("file:///tmp/a.mp4").is_err());
    }
}
