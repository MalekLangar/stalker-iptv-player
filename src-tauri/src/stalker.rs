use crate::models::{
    AccountStatus, CategoryItem, ChannelEpgSummary, ChannelItem, ConnectionDiagnostic, EpgProgram,
    EpisodeItem, MediaItem, PagedChannelResponse, PagedMediaResponse, PortalProfile, RawEpgEvent,
    SeasonItem,
};
use crate::proxy::percent_encode_component;
use crate::security::{redact_url_for_log, read_response_text_limited, MAX_API_JSON_BYTES};
use crate::state::ActiveSession;
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, COOKIE, REFERER, USER_AGENT};
use serde_json::Value;
use std::collections::HashSet;
use std::time::Duration;
use thiserror::Error;
use url::Url;

pub const MAG_USER_AGENT: &str = "Mozilla/5.0 (QtEmbedded; U; Linux; C) AppleWebKit/533.3 (KHTML, like Gecko) MAG200 stbapp ver: 2 rev: 250 Safari/533.3";
pub const MAG_VER_STRING: &str = "ImageDescription: 0.2.18-r14-pub-250; ImageDate: Fri Jan 15 15:20:44 EET 2016; PORTAL version: 5.1.0; API Version: JS API version: 328; STB API version: 134; Player Engine version: 0x566";

#[derive(Debug, Error)]
pub enum StalkerError {
    #[error("Invalid MAC address format. Expected XX:XX:XX:XX:XX:XX")]
    InvalidMac,
    #[error("Invalid portal URL: {0}")]
    InvalidUrl(String),
    #[error("Portal unreachable or network error: {0}")]
    Network(String),
    #[error("Unexpected portal response: {0}")]
    ParseError(String),
}

pub fn validate_and_format_mac(mac: &str) -> Result<String, StalkerError> {
    let cleaned = mac.trim().to_uppercase();
    let parts: Vec<&str> = cleaned.split(':').collect();
    if parts.len() != 6
        || !parts
            .iter()
            .all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()))
    {
        return Err(StalkerError::InvalidMac);
    }
    Ok(cleaned)
}

pub fn normalize_stb_model(model: Option<&str>) -> String {
    match model.unwrap_or("MAG250").trim().to_uppercase().as_str() {
        "MAG254" => "MAG254".to_string(),
        "MAG322" => "MAG322".to_string(),
        _ => "MAG250".to_string(),
    }
}

pub fn build_candidate_endpoints(
    raw_url: &str,
) -> Result<(Vec<String>, String, String), StalkerError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(StalkerError::InvalidUrl("Portal URL cannot be empty".into()));
    }
    let with_scheme = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };

    let parsed = Url::parse(&with_scheme).map_err(|e| StalkerError::InvalidUrl(e.to_string()))?;
    let host_root = format!(
        "{}://{}{}",
        parsed.scheme(),
        parsed.host_str().unwrap_or_default(),
        parsed.port().map(|p| format!(":{p}")).unwrap_or_default()
    );

    let path = parsed.path().trim_end_matches('/');
    let mut candidates: Vec<String> = Vec::new();
    let mut push_unique = |url: String| {
        if !candidates.contains(&url) {
            candidates.push(url);
        }
    };

    if path.ends_with(".php") {
        let exact = format!("{host_root}{path}");
        let base_dir = exact
            .rsplit_once('/')
            .map(|(b, _)| b.to_string())
            .unwrap_or_else(|| host_root.clone());
        let base_dir = base_dir
            .strip_suffix("/server")
            .unwrap_or(&base_dir)
            .to_string();
        let referer = format!("{base_dir}/c/");

        push_unique(exact);
        push_unique(format!("{base_dir}/portal.php"));
        push_unique(format!("{base_dir}/server/load.php"));
        push_unique(format!("{host_root}/stalker_portal/server/load.php"));
        return Ok((candidates, referer, host_root));
    }

    let base_path = if let Some(stripped) = path.strip_suffix("/c") {
        stripped
    } else {
        path
    };
    let base_url = format!("{host_root}{base_path}");
    let referer = format!("{base_url}/c/");

    // Always test /portal.php first, then /server/load.php, then /stalker_portal/server/load.php
    push_unique(format!("{base_url}/portal.php"));
    push_unique(format!("{base_url}/server/load.php"));
    push_unique(format!("{host_root}/stalker_portal/server/load.php"));

    if !base_path.is_empty() {
        push_unique(format!("{host_root}/portal.php"));
        push_unique(format!("{host_root}/server/load.php"));
    }

    Ok((candidates, referer, host_root))
}

fn build_mag_headers(
    mac: &str,
    token: Option<&str>,
    referer: &str,
    stb_model: &str,
) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let cookie_val = format!("mac={mac}; stb_lang=en; timezone=UTC");
    if let Ok(v) = HeaderValue::from_str(&cookie_val) {
        headers.insert(COOKIE, v);
    }
    if let Ok(v) = HeaderValue::from_str(MAG_USER_AGENT) {
        headers.insert(USER_AGENT, v);
    }
    let x_ua = format!("Model: {stb_model}; Link: WiFi");
    if let Ok(v) = HeaderValue::from_str(&x_ua) {
        headers.insert("X-User-Agent", v);
    }
    if let Ok(v) = HeaderValue::from_str(referer) {
        headers.insert(REFERER, v);
    }
    headers.insert(ACCEPT, HeaderValue::from_static("*/*"));
    if let Some(tok) = token {
        if !tok.is_empty() {
            if let Ok(v) = HeaderValue::from_str(&format!("Bearer {tok}")) {
                headers.insert(AUTHORIZATION, v);
            }
        }
    }
    headers
}

fn format_raw_body(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        if let Ok(pretty) = serde_json::to_string_pretty(&val) {
            return truncate_diag(&pretty, 4000);
        }
    }
    truncate_diag(trimmed, 4000)
}

fn truncate_diag(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("\n... [truncated]");
        out
    }
}

pub async fn authenticate_portal(
    client: &reqwest::Client,
    portal: &PortalProfile,
) -> Result<(ActiveSession, AccountStatus), ConnectionDiagnostic> {
    let mac = validate_and_format_mac(&portal.mac_address).map_err(|e| ConnectionDiagnostic {
        category: "network".into(),
        summary: e.to_string(),
        endpoint_url: portal.portal_url.clone(),
        http_status: None,
        handshake_raw: None,
        profile_raw: None,
        server_status: None,
        expire_billing_date: None,
        server_msg: None,
    })?;

    let stb_model = normalize_stb_model(portal.stb_model.as_deref());
    let (candidates, referer, base_host) =
        build_candidate_endpoints(&portal.portal_url).map_err(|e| ConnectionDiagnostic {
            category: "network".into(),
            summary: e.to_string(),
            endpoint_url: portal.portal_url.clone(),
            http_status: None,
            handshake_raw: None,
            profile_raw: None,
            server_status: None,
            expire_billing_date: None,
            server_msg: None,
        })?;

    let mut working_endpoint: Option<String> = None;
    let mut token = String::new();
    let mut handshake_http_status: Option<u16> = None;
    let mut handshake_raw_body = String::new();

    let mut attempt_traces: Vec<String> = Vec::new();
    let mut last_http_status: Option<u16> = None;
    let mut any_http_200 = false;
    let mut last_endpoint = candidates
        .first()
        .cloned()
        .unwrap_or_else(|| portal.portal_url.clone());

    for endpoint in &candidates {
        last_endpoint = endpoint.clone();
        let headers = build_mag_headers(&mac, None, &referer, &stb_model);
        let resp = client
            .get(endpoint)
            .headers(headers)
            .timeout(Duration::from_secs(12))
            .query(&[
                ("type", "stb"),
                ("action", "handshake"),
                ("token", ""),
                ("JsHttpRequest", "1-xml"),
            ])
            .send()
            .await;

        match resp {
            Ok(r) => {
                let status_code = r.status().as_u16();
                last_http_status = Some(status_code);
                let body_text = read_response_text_limited(r, MAX_API_JSON_BYTES)
                    .await
                    .unwrap_or_default();

                if status_code == 200 {
                    any_http_200 = true;
                    if let Ok(json) = serde_json::from_str::<Value>(&body_text) {
                        if let Some(tok) = json
                            .get("js")
                            .and_then(|js| js.get("token"))
                            .and_then(|t| t.as_str())
                        {
                            if !tok.trim().is_empty() {
                                token = tok.trim().to_string();
                                working_endpoint = Some(endpoint.clone());
                                handshake_http_status = Some(status_code);
                                handshake_raw_body = format_raw_body(&body_text);
                                break;
                            }
                        }
                        attempt_traces.push(format!(
                            "GET {endpoint} -> HTTP 200 (JSON without token):\n{}",
                            format_raw_body(&body_text)
                        ));
                    } else {
                        attempt_traces.push(format!(
                            "GET {endpoint} -> HTTP 200 (Non-JSON HTML/text response):\n{}",
                            format_raw_body(&body_text)
                        ));
                    }
                } else {
                    attempt_traces.push(format!(
                        "GET {endpoint} -> HTTP {status_code}:\n{}",
                        format_raw_body(&body_text)
                    ));
                }
            }
            Err(e) => {
                last_http_status = None;
                attempt_traces.push(format!("GET {endpoint} -> Network error: {e}"));
            }
        }
    }

    let api_endpoint = match working_endpoint {
        Some(ep) => ep,
        None => {
            let combined_trace = attempt_traces.join("\n\n----------------------------------------\n\n");
            if any_http_200 {
                return Err(ConnectionDiagnostic {
                    category: "handshake".into(),
                    summary: "Handshake failed: portal responded with HTTP 200 but did not issue a session token (check endpoint or MAC authorization).".into(),
                    endpoint_url: last_endpoint,
                    http_status: last_http_status,
                    handshake_raw: Some(combined_trace),
                    profile_raw: None,
                    server_status: None,
                    expire_billing_date: None,
                    server_msg: None,
                });
            } else {
                let status_hint = last_http_status
                    .map(|c| format!("HTTP {c}"))
                    .unwrap_or_else(|| "Connection timeout / unreachable host".into());
                return Err(ConnectionDiagnostic {
                    category: "network".into(),
                    summary: format!(
                        "Portal endpoint unreachable ({status_hint}). Tested /portal.php, /server/load.php, and /stalker_portal/server/load.php."
                    ),
                    endpoint_url: last_endpoint,
                    http_status: last_http_status,
                    handshake_raw: Some(combined_trace),
                    profile_raw: None,
                    server_status: None,
                    expire_billing_date: None,
                    server_msg: None,
                });
            }
        }
    };

    // Build get_profile request with required MAG STB parameters + optional hardware IDs
    let headers = build_mag_headers(&mac, Some(&token), &referer, &stb_model);
    let sn_for_metrics = portal
        .sn
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("0000000000000");

    let metrics = serde_json::json!({
        "mac": mac,
        "sn": sn_for_metrics,
        "model": stb_model,
        "type": "STB",
        "uid": portal.device_id.as_deref().unwrap_or("")
    })
    .to_string();

    let mut profile_params: Vec<(&str, &str)> = vec![
        ("type", "stb"),
        ("action", "get_profile"),
        ("hd", "1"),
        ("num_banks", "2"),
        ("stb_type", stb_model.as_str()),
        ("ver", MAG_VER_STRING),
        ("auth_second_step", "1"),
        ("client_type", "STB"),
        ("image_version", "218"),
        ("video_out", "hdmi"),
        ("hw_version", "1.7-BD-00"),
        ("not_valid_token", "0"),
        ("metrics", metrics.as_str()),
        ("api_signature", "263"),
        ("JsHttpRequest", "1-xml"),
    ];

    if let Some(sn) = portal.sn.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        profile_params.push(("sn", sn));
    }
    if let Some(dev1) = portal
        .device_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        profile_params.push(("device_id", dev1));
    }
    if let Some(dev2) = portal
        .device_id2
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        profile_params.push(("device_id2", dev2));
    }
    if let Some(sig) = portal
        .signature
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        profile_params.push(("signature", sig));
    }

    let profile_resp = client
        .get(&api_endpoint)
        .headers(headers)
        .timeout(Duration::from_secs(15))
        .query(&profile_params)
        .send()
        .await
        .map_err(|e| ConnectionDiagnostic {
            category: "network".into(),
            summary: format!("Network error during get_profile: {e}"),
            endpoint_url: api_endpoint.clone(),
            http_status: None,
            handshake_raw: Some(handshake_raw_body.clone()),
            profile_raw: None,
            server_status: None,
            expire_billing_date: None,
            server_msg: None,
        })?;

    let profile_http_status = profile_resp.status().as_u16();
    let profile_text = read_response_text_limited(profile_resp, MAX_API_JSON_BYTES)
        .await
        .unwrap_or_default();
    let profile_raw_formatted = format_raw_body(&profile_text);

    let session = ActiveSession {
        portal_id: portal.id.clone(),
        provider_type: crate::models::ProviderType::Stalker,
        api_endpoint: api_endpoint.clone(),
        referer_url: referer,
        base_host,
        mac_address: mac,
        stb_model,
        token,
        username: None,
        password: None,
        m3u_source: None,
        xmltv_url: None,
        sn: portal
            .sn
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        device_id: portal
            .device_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        device_id2: portal
            .device_id2
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        signature: portal
            .signature
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        allow_insecure_tls: portal.allow_insecure_tls,
    };

    let parsed_profile = serde_json::from_str::<Value>(&profile_text).ok();
    let js_opt = parsed_profile.as_ref().and_then(|v| v.get("js"));

    let js_is_empty_or_false = match js_opt {
        None | Some(Value::Null) | Some(Value::Bool(false)) => true,
        Some(Value::Object(map)) => map.is_empty(),
        Some(Value::String(s)) => s.trim().is_empty() || s.trim() == "false",
        _ => false,
    };

    let (
        status_raw,
        blocked_raw,
        msg_str,
        error_str,
        mut expires_at,
        mut tariff_plan,
        max_connections,
        active_connections,
        timezone,
    ) = if let Some(js) = js_opt {
        let st = val_as_opt_string(js, "status");
        let bl = val_as_string(js, "blocked");
        let msg = val_as_string(js, "msg");
        let err = val_as_string(js, "error");
        let exp = extract_stalker_expiry(js);
        let tariff = val_as_opt_string(js, "tariff_plan_name")
            .or_else(|| val_as_opt_string(js, "tariff_id"));
        let max_conn = val_as_opt_string(js, "max_online")
            .or_else(|| val_as_opt_string(js, "max_connections"));
        let act_conn = val_as_opt_string(js, "active_connections")
            .or_else(|| val_as_opt_string(js, "online"));
        let tz = val_as_opt_string(js, "default_timezone")
            .or_else(|| val_as_opt_string(js, "timezone"));
        (st, bl, msg, err, exp, tariff, max_conn, act_conn, tz)
    } else {
        (
            None,
            String::new(),
            String::new(),
            String::new(),
            None,
            None,
            None,
            None,
            None,
        )
    };

    // Standard Stalker: status 0 = active, status 1 = blocked (or vice-versa on forks).
    // Only treat status == 2 or blocked == "1" as explicit status rejection.
    let is_blocked = blocked_raw == "1" || blocked_raw.eq_ignore_ascii_case("true");
    let is_status_2 = status_raw.as_deref() == Some("2");

    let msg_lower = msg_str.to_lowercase();
    let has_explicit_rejection_msg = !error_str.is_empty()
        || (!msg_str.is_empty()
            && (is_blocked
                || is_status_2
                || msg_lower.contains("block")
                || msg_lower.contains("expir")
                || msg_lower.contains("denied")
                || msg_lower.contains("unauthoriz")
                || msg_lower.contains("invalid mac")
                || msg_lower.contains("not active")));

    let profile_looks_rejected =
        js_is_empty_or_false || is_blocked || is_status_2 || has_explicit_rejection_msg;

    if profile_looks_rejected {
        // Fallback probe: if get_genres succeeds with valid channels/categories, still allow login
        if let Ok(cats) = fetch_live_categories(client, &session).await {
            if cats.len() > 1 {
                if let Ok(main_js) = stalker_get(
                    client,
                    &session,
                    &[("type", "account_info"), ("action", "get_main_info")],
                )
                .await
                {
                    expires_at = extract_stalker_expiry_from_both(js_opt, Some(&main_js));
                    if tariff_plan.is_none() {
                        tariff_plan = extract_tariff_plan(&main_js);
                    }
                }
                let account_status = AccountStatus {
                    valid: true,
                    status_label: "Active (Verified via ITV)".into(),
                    expires_at,
                    tariff_plan,
                    resolved_endpoint: api_endpoint,
                    max_connections,
                    active_connections,
                    timezone,
                    channel_count: None,
                    group_count: None,
                    http_status: Some(profile_http_status),
                };
                return Ok((session, account_status));
            }
        }

        let mut detail_parts = Vec::new();
        if let Some(ref st) = status_raw {
            detail_parts.push(format!("status={st}"));
        }
        if !blocked_raw.is_empty() {
            detail_parts.push(format!("blocked={blocked_raw}"));
        }
        if let Some(ref exp) = expires_at {
            detail_parts.push(format!("expires={exp}"));
        }
        if !msg_str.is_empty() {
            detail_parts.push(format!("msg=\"{msg_str}\""));
        } else if !error_str.is_empty() {
            detail_parts.push(format!("error=\"{error_str}\""));
        }

        let suffix = if detail_parts.is_empty() {
            "Empty or invalid profile response from portal.".to_string()
        } else {
            detail_parts.join(", ")
        };

        return Err(ConnectionDiagnostic {
            category: "profile".into(),
            summary: format!("Profile rejected / blocked / expired ({suffix})"),
            endpoint_url: api_endpoint,
            http_status: Some(profile_http_status).or(handshake_http_status),
            handshake_raw: Some(handshake_raw_body),
            profile_raw: Some(profile_raw_formatted),
            server_status: status_raw,
            expire_billing_date: expires_at,
            server_msg: if !msg_str.is_empty() {
                Some(msg_str)
            } else if !error_str.is_empty() {
                Some(error_str)
            } else {
                None
            },
        });
    }

    // Always query `get_main_info` alongside `get_profile` so we inspect every real
    // subscription expiration field across both Stalker/Ministra account endpoints.
    if let Ok(main_js) = stalker_get(
        client,
        &session,
        &[("type", "account_info"), ("action", "get_main_info")],
    )
    .await
    {
        expires_at = extract_stalker_expiry_from_both(js_opt, Some(&main_js));
        if tariff_plan.is_none() {
            tariff_plan = extract_tariff_plan(&main_js);
        }
    }

    let account_status = AccountStatus {
        valid: true,
        status_label: "Active".into(),
        expires_at,
        tariff_plan,
        resolved_endpoint: api_endpoint,
        max_connections,
        active_connections,
        timezone,
        channel_count: None,
        group_count: None,
        http_status: Some(profile_http_status),
    };

    Ok((session, account_status))
}

fn extract_tariff_plan(js: &Value) -> Option<String> {
    val_as_opt_string(js, "tariff_plan")
        .or_else(|| val_as_opt_string(js, "tariff_plan_name"))
        .or_else(|| val_as_opt_string(js, "tariff"))
        .or_else(|| val_as_opt_string(js, "tariff_id"))
}

fn parse_expiry_candidate(raw: &str, allow_small_unix: bool) -> Option<String> {
    let s = raw.trim();
    if s.is_empty()
        || s.eq_ignore_ascii_case("null")
        || s.eq_ignore_ascii_case("none")
        || s.eq_ignore_ascii_case("false")
        || s.eq_ignore_ascii_case("n/a")
        || s.eq_ignore_ascii_case("unlimited")
        || s == "-"
        || s == "0"
        || s == "-1"
        || s.starts_with("0000-00-00")
        || s.starts_with("1970-01-01")
    {
        return None;
    }

    // Numeric Unix timestamp (seconds or milliseconds)
    if s.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(mut ts) = s.parse::<i64>() {
            if ts <= 0 {
                return None;
            }
            if ts >= 10_000_000_000 {
                ts /= 1000;
            }
            if !allow_small_unix && ts < 1_000_000_000 {
                return None;
            }
            if let Some(dt) = DateTime::from_timestamp(ts, 0) {
                return Some(dt.format("%Y-%m-%d %H:%M:%S UTC").to_string());
            }
        }
        return None;
    }

    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&Utc).format("%Y-%m-%d %H:%M:%S UTC").to_string());
    }

    for fmt in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%d.%m.%Y %H:%M:%S",
        "%d.%m.%Y %H:%M",
        "%Y/%m/%d %H:%M:%S",
        "%d/%m/%Y %H:%M:%S",
        "%B %d, %Y %H:%M:%S",
        "%b %d, %Y %H:%M:%S",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Some(ndt.format("%Y-%m-%d %H:%M:%S UTC").to_string());
        }
    }

    for fmt in [
        "%Y-%m-%d",
        "%d.%m.%Y",
        "%Y/%m/%d",
        "%d/%m/%Y",
        "%B %d, %Y",
        "%b %d, %Y",
        "%d %B %Y",
        "%d %b %Y",
    ] {
        if let Ok(nd) = NaiveDate::parse_from_str(s, fmt) {
            return Some(nd.format("%Y-%m-%d").to_string());
        }
    }

    None
}

const EXPIRY_DATE_KEYS: [&str; 5] = [
    "expire_billing_date",
    "end_date",
    "expirydate",
    "tariff_expired_date",
    "expire_date",
];

pub fn extract_stalker_expiry(js: &Value) -> Option<String> {
    for key in EXPIRY_DATE_KEYS {
        if let Some(raw) = val_as_opt_string(js, key) {
            if let Some(formatted) = parse_expiry_candidate(&raw, true) {
                return Some(formatted);
            }
        }
    }
    if let Some(raw) = val_as_opt_string(js, "phone") {
        if let Some(formatted) = parse_expiry_candidate(&raw, false) {
            return Some(formatted);
        }
    }
    None
}

pub fn extract_stalker_expiry_from_both(
    profile_js: Option<&Value>,
    main_info_js: Option<&Value>,
) -> Option<String> {
    for key in EXPIRY_DATE_KEYS {
        if let Some(js) = profile_js {
            if let Some(raw) = val_as_opt_string(js, key) {
                if let Some(formatted) = parse_expiry_candidate(&raw, true) {
                    return Some(formatted);
                }
            }
        }
        if let Some(js) = main_info_js {
            if let Some(raw) = val_as_opt_string(js, key) {
                if let Some(formatted) = parse_expiry_candidate(&raw, true) {
                    return Some(formatted);
                }
            }
        }
    }

    for js in [main_info_js, profile_js].into_iter().flatten() {
        if let Some(raw) = val_as_opt_string(js, "phone") {
            if let Some(formatted) = parse_expiry_candidate(&raw, false) {
                return Some(formatted);
            }
        }
    }

    None
}

async fn stalker_get(
    client: &reqwest::Client,
    session: &ActiveSession,
    params: &[(&str, &str)],
) -> Result<Value, StalkerError> {
    let headers = build_mag_headers(
        &session.mac_address,
        Some(&session.token),
        &session.referer_url,
        &session.stb_model,
    );
    let mut query: Vec<(&str, &str)> = params.to_vec();
    query.push(("JsHttpRequest", "1-xml"));

    let resp = client
        .get(&session.api_endpoint)
        .headers(headers)
        .timeout(Duration::from_secs(15))
        .query(&query)
        .send()
        .await
        .map_err(|e| StalkerError::Network(e.to_string()))?;

    let text = read_response_text_limited(resp, MAX_API_JSON_BYTES)
        .await
        .map_err(StalkerError::Network)?;

    let json: Value = serde_json::from_str(&text)
        .map_err(|e| StalkerError::ParseError(format!("Invalid JSON: {e}")))?;

    Ok(json.get("js").cloned().unwrap_or(Value::Null))
}

pub async fn fetch_live_categories(
    client: &reqwest::Client,
    session: &ActiveSession,
) -> Result<Vec<CategoryItem>, StalkerError> {
    let js = stalker_get(client, session, &[("type", "itv"), ("action", "get_genres")]).await?;
    let mut seen = HashSet::new();
    seen.insert("*".to_string());
    let mut cats = vec![CategoryItem {
        id: "*".into(),
        title: "All Channels".into(),
        count: None,
    }];

    if let Some(arr) = js.as_array() {
        for item in arr {
            let id = val_as_string(item, "id");
            let title = val_as_string(item, "title");
            if !id.is_empty() && !title.is_empty() && seen.insert(id.clone()) {
                cats.push(CategoryItem {
                    id,
                    title,
                    count: None,
                });
            }
        }
    }
    Ok(cats)
}

/// Fetches a single page of Live TV channels using `genre=<category_id>` (never `category=`).
/// Returns `(page_response, needs_all_channels_search_fallback)`.
pub async fn fetch_live_channels_page(
    client: &reqwest::Client,
    session: &ActiveSession,
    category_id: &str,
    page: usize,
    search: &str,
) -> Result<(PagedChannelResponse, bool), StalkerError> {
    let genre = if category_id.trim().is_empty() {
        "*"
    } else {
        category_id.trim()
    };
    let needle = search.trim().to_lowercase();
    let start_page = page.max(1);

    let mut current_page = start_page;
    let mut total_items = 0usize;
    let mut page_size = 14usize;
    let mut collected: Vec<ChannelItem> = Vec::new();
    let mut search_fallback_needed = false;

    // Scan at most 4 pages per call if a portal ignores `genre=` and yields an empty filtered page.
    for _ in 0..4 {
        let p_str = current_page.to_string();
        let mut params = vec![
            ("type", "itv"),
            ("action", "get_ordered_list"),
            ("genre", genre),
            ("p", p_str.as_str()),
            ("sortby", "number"),
        ];
        if !needle.is_empty() {
            params.push(("search", search.trim()));
        }

        let js = stalker_get(client, session, &params).await?;
        total_items = val_as_usize(&js, "total_items");
        page_size = val_as_usize(&js, "max_page_items").max(14);

        let raw_arr = js.get("data").and_then(|d| d.as_array());
        let raw_pairs: Vec<(ChannelItem, String)> = raw_arr
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let ch = parse_single_channel(item, &session.base_host)?;
                        let o_name = val_as_string(item, "o_name");
                        Some((ch, o_name))
                    })
                    .collect()
            })
            .unwrap_or_default();

        if raw_pairs.is_empty() {
            if !needle.is_empty() {
                search_fallback_needed = true;
            }
            break;
        }

        let mut filtered = raw_pairs;
        let mut saw_genre_mismatch = false;

        if genre != "*" {
            saw_genre_mismatch = filtered
                .iter()
                .any(|(ch, _)| !ch.category_id.is_empty() && ch.category_id != genre);
            if saw_genre_mismatch {
                filtered.retain(|(ch, _)| ch.category_id == genre);
            }
        }

        if !needle.is_empty() {
            let search_mismatch = filtered.iter().any(|(ch, o_name)| {
                !ch.name.to_lowercase().contains(&needle)
                    && !o_name.to_lowercase().contains(&needle)
                    && !ch.number.to_lowercase().contains(&needle)
            });
            if search_mismatch {
                search_fallback_needed = true;
                filtered.retain(|(ch, o_name)| {
                    ch.name.to_lowercase().contains(&needle)
                        || o_name.to_lowercase().contains(&needle)
                        || ch.number.to_lowercase().contains(&needle)
                });
            }
        }

        collected.extend(filtered.into_iter().map(|(ch, _)| ch));

        let total_pages = total_items.div_ceil(page_size).max(1);
        if !needle.is_empty() && (search_fallback_needed || collected.is_empty()) {
            break;
        }
        if !collected.is_empty() || !saw_genre_mismatch || current_page >= total_pages {
            break;
        }
        current_page += 1;
    }

    Ok((
        PagedChannelResponse {
            page: current_page,
            total_items,
            page_size,
            items: collected,
            cancelled: false,
        },
        search_fallback_needed,
    ))
}

pub async fn fetch_all_channels_raw(
    client: &reqwest::Client,
    session: &ActiveSession,
) -> Result<Vec<ChannelItem>, StalkerError> {
    let js = stalker_get(
        client,
        session,
        &[("type", "itv"), ("action", "get_all_channels")],
    )
    .await?;

    Ok(js
        .get("data")
        .and_then(|d| d.as_array())
        .map(|arr| parse_channel_array(arr, &session.base_host))
        .unwrap_or_default())
}

fn extract_preferred_cmd(item: &Value) -> String {
    let cmds_url = item
        .get("cmds")
        .and_then(|c| c.as_array())
        .and_then(|arr| arr.first())
        .and_then(|first| val_as_opt_string(first, "url"));
    cmds_url
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| val_as_string(item, "cmd"))
}

fn parse_single_channel(item: &Value, base_host: &str) -> Option<ChannelItem> {
    let id = val_as_string(item, "id");
    let name = val_as_string(item, "name");
    if id.is_empty() || name.is_empty() {
        return None;
    }
    let number = val_as_string(item, "number");
    let category_id = val_as_string(item, "tv_genre_id");
    let cmd = extract_preferred_cmd(item);
    let logo = val_as_opt_string(item, "logo").map(|l| resolve_asset_url(&l, base_host));
    let enable_archive = val_as_i64(item, "enable_tv_archive") == 1
        || val_as_i64(item, "tv_archive") == 1
        || val_as_string(item, "enable_tv_archive").eq_ignore_ascii_case("true")
        || val_as_string(item, "tv_archive").eq_ignore_ascii_case("true");
    let archive_dur = {
        let dur = val_as_i64(item, "tv_archive_duration");
        if dur > 0 {
            Some(dur)
        } else if enable_archive {
            Some(168) // default 7 days (168 hours) if portal omits duration
        } else {
            None
        }
    };

    let epg_id = val_as_opt_string(item, "xmltv_id")
        .or_else(|| val_as_opt_string(item, "epg_id"))
        .filter(|s| !s.trim().is_empty());

    Some(ChannelItem {
        id,
        number,
        name,
        logo,
        category_id,
        cmd,
        has_archive: enable_archive,
        archive_duration_hours: archive_dur,
        canonical_id: None,
        epg_id,
        feed_count: 1,
        feeds: Vec::new(),
        best_resolution_label: None,
        best_is_fake_4k: false,
    })
}

fn parse_channel_array(arr: &[Value], base_host: &str) -> Vec<ChannelItem> {
    arr.iter()
        .filter_map(|item| parse_single_channel(item, base_host))
        .collect()
}

pub async fn fetch_short_epg(
    client: &reqwest::Client,
    session: &ActiveSession,
    channel_id: &str,
) -> Result<Vec<RawEpgEvent>, StalkerError> {
    let js = stalker_get(
        client,
        session,
        &[
            ("type", "itv"),
            ("action", "get_short_epg"),
            ("ch_id", channel_id),
            ("size", "15"),
        ],
    )
    .await?;

    let mut events = Vec::new();
    let items = js
        .as_array()
        .or_else(|| js.get("data").and_then(|d| d.as_array()));

    if let Some(arr) = items {
        for item in arr {
            if let Some(ev) = parse_epg_event(item, channel_id) {
                events.push(ev);
            }
        }
    }
    events.sort_by_key(|e| e.start_ts);
    Ok(events)
}

fn parse_epg_event(item: &Value, default_ch_id: &str) -> Option<RawEpgEvent> {
    let title = val_as_string(item, "name");
    if title.is_empty() {
        return None;
    }
    let id = val_as_string(item, "id");
    let ch_id = val_as_opt_string(item, "ch_id").unwrap_or_else(|| default_ch_id.to_string());
    let description = val_as_string(item, "descr");

    let mut start_ts = val_as_i64(item, "start_timestamp");
    let mut end_ts = val_as_i64(item, "stop_timestamp");

    if start_ts == 0 {
        start_ts = parse_stalker_datetime(&val_as_string(item, "time")).unwrap_or(0);
    }
    if end_ts == 0 {
        end_ts = parse_stalker_datetime(&val_as_string(item, "time_to")).unwrap_or_else(|| {
            let dur = val_as_i64(item, "duration");
            if start_ts > 0 && dur > 0 {
                start_ts + dur
            } else {
                0
            }
        });
    }

    if start_ts == 0 || end_ts <= start_ts {
        return None;
    }

    Some(RawEpgEvent {
        id: if id.is_empty() {
            format!("{ch_id}_{start_ts}")
        } else {
            id
        },
        channel_id: ch_id,
        title,
        description,
        start_ts,
        end_ts,
    })
}

fn parse_stalker_datetime(s: &str) -> Option<i64> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|ndt| ndt.and_utc().timestamp())
}

pub fn build_epg_summary(
    channel_id: &str,
    raw_events: &[RawEpgEvent],
    epg_offset_minutes: i32,
) -> ChannelEpgSummary {
    let now_utc = Utc::now().timestamp();
    let offset_secs = (epg_offset_minutes as i64) * 60;

    let mut shifted: Vec<EpgProgram> = raw_events
        .iter()
        .map(|ev| {
            let s_ts = ev.start_ts + offset_secs;
            let e_ts = ev.end_ts + offset_secs;
            let is_live = s_ts <= now_utc && now_utc < e_ts;
            let progress_percent = if is_live {
                let span = (e_ts - s_ts).max(1) as f64;
                (((now_utc - s_ts) as f64 / span) * 100.0).clamp(0.0, 100.0)
            } else if now_utc >= e_ts {
                100.0
            } else {
                0.0
            };

            EpgProgram {
                id: ev.id.clone(),
                channel_id: ev.channel_id.clone(),
                title: ev.title.clone(),
                description: ev.description.clone(),
                start_ts: s_ts,
                end_ts: e_ts,
                start_formatted: format_local_hhmm(s_ts),
                end_formatted: format_local_hhmm(e_ts),
                is_live,
                progress_percent,
            }
        })
        .collect();

    shifted.sort_by_key(|p| p.start_ts);

    let now_playing = shifted.iter().find(|p| p.is_live).cloned();
    let up_next: Vec<EpgProgram> = shifted
        .into_iter()
        .filter(|p| p.start_ts >= now_utc || p.is_live)
        .filter(|p| !p.is_live)
        .take(10)
        .collect();

    ChannelEpgSummary {
        channel_id: channel_id.to_string(),
        now_playing,
        up_next,
    }
}

fn format_local_hhmm(ts: i64) -> String {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|dt| dt.format("%H:%M").to_string())
        .unwrap_or_else(|| "--:--".into())
}

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hex_upper(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0F) as usize] as char);
    }
    s
}

struct Mag250Identity {
    sn: String,
    device_id: String,
    device_id2: String,
    signature: String,
    metrics: String,
}

fn derive_mag250_identity(session: &ActiveSession) -> Mag250Identity {
    let mac = session.mac_address.trim().to_uppercase();
    let sn = session
        .sn
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let hash = hex_upper(&sha256_bytes(format!("MAG250:sn:{mac}").as_bytes()));
            hash[..13].to_string()
        });
    let device_id = session
        .device_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| hex_upper(&sha256_bytes(format!("MAG250:device_id:{mac}").as_bytes())));
    let device_id2 = session
        .device_id2
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| hex_upper(&sha256_bytes(format!("MAG250:device_id2:{mac}").as_bytes())));
    let signature = session
        .signature
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| hex_upper(&sha256_bytes(format!("MAG250:signature:{mac}").as_bytes())));
    let metrics = serde_json::json!({
        "mac": mac,
        "sn": sn,
        "model": session.stb_model,
        "type": "STB",
        "uid": device_id
    })
    .to_string();

    Mag250Identity {
        sn,
        device_id,
        device_id2,
        signature,
        metrics,
    }
}

pub async fn refresh_portal_session(
    client: &reqwest::Client,
    session: &ActiveSession,
) -> Result<ActiveSession, StalkerError> {
    let hs_headers = build_mag_headers(
        &session.mac_address,
        None,
        &session.referer_url,
        &session.stb_model,
    );
    let hs_resp = client
        .get(&session.api_endpoint)
        .headers(hs_headers)
        .timeout(Duration::from_secs(12))
        .query(&[
            ("type", "stb"),
            ("action", "handshake"),
            ("token", ""),
            ("JsHttpRequest", "1-xml"),
        ])
        .send()
        .await
        .map_err(|e| StalkerError::Network(format!("Session refresh handshake failed: {e}")))?;

    let hs_text = read_response_text_limited(hs_resp, MAX_API_JSON_BYTES)
        .await
        .map_err(|e| StalkerError::Network(format!("Session refresh handshake read failed: {e}")))?;
    let hs_json: Value = serde_json::from_str(&hs_text)
        .map_err(|e| StalkerError::ParseError(format!("Session refresh handshake JSON error: {e}")))?;
    let new_token = hs_json
        .get("js")
        .and_then(|js| js.get("token"))
        .and_then(|t| t.as_str())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| StalkerError::ParseError("Session refresh did not return a token".into()))?
        .to_string();

    let id = derive_mag250_identity(session);
    let prof_headers = build_mag_headers(
        &session.mac_address,
        Some(&new_token),
        &session.referer_url,
        &session.stb_model,
    );

    let profile_params: [(&str, &str); 19] = [
        ("type", "stb"),
        ("action", "get_profile"),
        ("hd", "1"),
        ("num_banks", "2"),
        ("stb_type", session.stb_model.as_str()),
        ("ver", MAG_VER_STRING),
        ("auth_second_step", "1"),
        ("client_type", "STB"),
        ("image_version", "218"),
        ("video_out", "hdmi"),
        ("hw_version", "1.7-BD-00"),
        ("not_valid_token", "0"),
        ("metrics", id.metrics.as_str()),
        ("api_signature", "263"),
        ("sn", id.sn.as_str()),
        ("device_id", id.device_id.as_str()),
        ("device_id2", id.device_id2.as_str()),
        ("signature", id.signature.as_str()),
        ("JsHttpRequest", "1-xml"),
    ];

    let _ = client
        .get(&session.api_endpoint)
        .headers(prof_headers)
        .timeout(Duration::from_secs(15))
        .query(&profile_params)
        .send()
        .await
        .map_err(|e| StalkerError::Network(format!("Session refresh get_profile failed: {e}")))?;

    let mut refreshed = session.clone();
    refreshed.token = new_token;
    refreshed.sn = Some(id.sn);
    refreshed.device_id = Some(id.device_id);
    refreshed.device_id2 = Some(id.device_id2);
    refreshed.signature = Some(id.signature);
    Ok(refreshed)
}

pub fn build_create_link_url(
    api_endpoint: &str,
    media_type: &str,
    raw_cmd: &str,
    series_episode: Option<u32>,
) -> String {
    let sep = if api_endpoint.contains('?') { '&' } else { '?' };
    let mut url = format!(
        "{api_endpoint}{sep}type={}&action=create_link&cmd={}&forced_storage=undefined&disable_ad=0&download=0",
        percent_encode_component(media_type),
        percent_encode_component(raw_cmd.trim()),
    );
    if let Some(ep) = series_episode {
        url.push_str(&format!("&series={ep}"));
    }
    url.push_str("&JsHttpRequest=1-xml");
    url
}

pub fn is_localhost_url(url_str: &str) -> bool {
    let Ok(parsed) = Url::parse(url_str.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let lower = host.to_ascii_lowercase();
    matches!(lower.as_str(), "localhost" | "127.0.0.1" | "0.0.0.0" | "::1" | "[::1]")
}

fn extract_digits_after(haystack: &str, marker: &str) -> Option<String> {
    let mut search_from = 0;
    while let Some(pos) = haystack[search_from..].find(marker) {
        let start = search_from + pos + marker.len();
        let digits: String = haystack[start..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if !digits.is_empty() {
            return Some(digits);
        }
        search_from = start;
    }
    None
}

pub fn recover_empty_stream_param(
    resolved_url: &str,
    raw_cmd: &str,
    channel_id: Option<&str>,
) -> String {
    let needs_stream = resolved_url.contains("stream=&") || resolved_url.ends_with("stream=");
    if !needs_stream {
        return resolved_url.to_string();
    }

    let extracted_id = extract_digits_after(raw_cmd, "stream=")
        .or_else(|| extract_digits_after(raw_cmd, "/ch/"))
        .or_else(|| {
            channel_id
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
        });

    let Some(stream_id) = extracted_id else {
        return resolved_url.to_string();
    };

    if let Some(idx) = resolved_url.find("stream=&") {
        let split_at = idx + "stream=".len();
        return format!("{}{}{}", &resolved_url[..split_at], stream_id, &resolved_url[split_at..]);
    }
    if resolved_url.ends_with("stream=") {
        return format!("{resolved_url}{stream_id}");
    }
    resolved_url.to_string()
}

enum CreateLinkOutcome {
    Resolved(String),
    NeedsRefresh(String),
    Failed(StalkerError),
}

async fn resolve_stream_link_attempt(
    client: &reqwest::Client,
    session: &ActiveSession,
    media_type: &str,
    cmd: &str,
    channel_id: Option<&str>,
    series_episode: Option<u32>,
) -> CreateLinkOutcome {
    let request_url = build_create_link_url(&session.api_endpoint, media_type, cmd, series_episode);
    let headers = build_mag_headers(
        &session.mac_address,
        Some(&session.token),
        &session.referer_url,
        &session.stb_model,
    );

    let resp = match client
        .get(&request_url)
        .headers(headers)
        .timeout(Duration::from_secs(15))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            #[cfg(debug_assertions)]
            eprintln!(
                "[stalker create_link error] media_type={media_type} raw_cmd={} err={e}",
                redact_url_for_log(cmd)
            );
            return CreateLinkOutcome::Failed(StalkerError::Network(e.to_string()));
        }
    };

    let text = match read_response_text_limited(resp, MAX_API_JSON_BYTES).await {
        Ok(t) => t,
        Err(e) => {
            #[cfg(debug_assertions)]
            eprintln!(
                "[stalker create_link read_error] media_type={media_type} raw_cmd={} err={e}",
                redact_url_for_log(cmd)
            );
            return CreateLinkOutcome::Failed(StalkerError::Network(e));
        }
    };

    let json: Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            #[cfg(debug_assertions)]
            eprintln!(
                "[stalker create_link parse_error] media_type={media_type} raw_cmd={} err={e}",
                redact_url_for_log(cmd)
            );
            return CreateLinkOutcome::Failed(StalkerError::ParseError(format!(
                "Invalid create_link JSON: {e}"
            )));
        }
    };

    let js = json.get("js").cloned().unwrap_or(Value::Null);
    #[cfg(debug_assertions)]
    eprintln!(
        "[stalker create_link] media_type={media_type} raw_cmd={}",
        redact_url_for_log(cmd)
    );

    if js.is_null() || js.as_bool() == Some(false) {
        return CreateLinkOutcome::NeedsRefresh("create_link returned null/false".into());
    }

    let returned_cmd = if let Some(s) = js.as_str() {
        s.trim().to_string()
    } else {
        val_as_string(&js, "cmd")
    };

    let stripped = strip_ffmpeg_prefix(&returned_cmd);
    if stripped.is_empty() || stripped.eq_ignore_ascii_case("false") {
        return CreateLinkOutcome::NeedsRefresh("create_link returned empty/false cmd".into());
    }

    if is_localhost_url(&stripped) {
        return CreateLinkOutcome::NeedsRefresh(format!(
            "create_link returned unresolved localhost URL: {stripped}"
        ));
    }

    if is_playable_url(&stripped) {
        let final_url = recover_empty_stream_param(&stripped, cmd, channel_id);
        #[cfg(debug_assertions)]
        eprintln!(
            "[stalker resolved_url] url={}",
            redact_url_for_log(&final_url)
        );
        return CreateLinkOutcome::Resolved(final_url);
    }

    CreateLinkOutcome::NeedsRefresh(format!("create_link returned non-HTTP cmd: {stripped}"))
}

pub async fn resolve_stream_link(
    client: &reqwest::Client,
    session: &ActiveSession,
    media_type: &str,
    cmd: &str,
    channel_id: Option<&str>,
    series_episode: Option<u32>,
) -> Result<(String, Option<ActiveSession>), StalkerError> {
    match resolve_stream_link_attempt(client, session, media_type, cmd, channel_id, series_episode)
        .await
    {
        CreateLinkOutcome::Resolved(url) => Ok((url, None)),
        CreateLinkOutcome::NeedsRefresh(reason) => {
            #[cfg(debug_assertions)]
            eprintln!(
                "[stalker create_link refresh] reason={}; refreshing handshake + MAG250 get_profile",
                redact_url_for_log(&reason)
            );
            let refreshed = refresh_portal_session(client, session).await?;
            match resolve_stream_link_attempt(
                client,
                &refreshed,
                media_type,
                cmd,
                channel_id,
                series_episode,
            )
            .await
            {
                CreateLinkOutcome::Resolved(url) => Ok((url, Some(refreshed))),
                CreateLinkOutcome::NeedsRefresh(reason2) => Err(StalkerError::ParseError(format!(
                    "Portal failed to resolve stream URL after session refresh ({reason2})"
                ))),
                CreateLinkOutcome::Failed(e) => Err(e),
            }
        }
        CreateLinkOutcome::Failed(e) => Err(e),
    }
}

pub async fn resolve_archive_stream_link(
    client: &reqwest::Client,
    session: &ActiveSession,
    channel_id: &str,
    cmd: &str,
    start_ts: i64,
    end_ts: i64,
) -> Result<(String, Option<ActiveSession>), StalkerError> {
    let start_str = start_ts.to_string();
    let end_str = end_ts.to_string();
    let duration_mins = ((end_ts - start_ts).max(60) / 60).to_string();

    // Try type=tv_archive&action=create_link first
    if let Ok(js) = stalker_get(
        client,
        session,
        &[
            ("type", "tv_archive"),
            ("action", "create_link"),
            ("cmd", cmd),
            ("ch_id", channel_id),
            ("from", &start_str),
            ("to", &end_str),
            ("duration", &duration_mins),
        ],
    )
    .await
    {
        let raw_cmd = js
            .as_str()
            .map(|s| s.to_string())
            .unwrap_or_else(|| val_as_string(&js, "cmd"));
        let stripped = strip_ffmpeg_prefix(&raw_cmd);
        if is_playable_url(&stripped) && !is_localhost_url(&stripped) {
            return Ok((recover_empty_stream_param(&stripped, cmd, Some(channel_id)), None));
        }
    }

    // Fallback: type=itv&action=create_link with mark_archive=1
    if let Ok(js) = stalker_get(
        client,
        session,
        &[
            ("type", "itv"),
            ("action", "create_link"),
            ("cmd", cmd),
            ("mark_archive", "1"),
            ("from", &start_str),
            ("to", &end_str),
        ],
    )
    .await
    {
        let raw_cmd = js
            .as_str()
            .map(|s| s.to_string())
            .unwrap_or_else(|| val_as_string(&js, "cmd"));
        let stripped = strip_ffmpeg_prefix(&raw_cmd);
        if is_playable_url(&stripped) && !is_localhost_url(&stripped) {
            return Ok((recover_empty_stream_param(&stripped, cmd, Some(channel_id)), None));
        }
    }

    // Final fallback to standard resolve_stream_link
    resolve_stream_link(client, session, "itv", cmd, Some(channel_id), None).await
}

fn is_playable_url(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

pub fn strip_ffmpeg_prefix(raw: &str) -> String {
    let unescaped = raw.trim().replace(r"\/", "/");
    let mut current = unescaped.trim();
    const PREFIXES: [&str; 7] = [
        "ffmpeg",
        "ffrt",
        "ffrt2",
        "ffrt3",
        "ffrt4",
        "auto",
        "solution",
    ];
    loop {
        let mut stripped_any = false;
        let lower = current.to_ascii_lowercase();
        for prefix in PREFIXES {
            if let Some(rest) = lower.strip_prefix(prefix) {
                if rest.starts_with(char::is_whitespace) {
                    current = current[prefix.len()..].trim_start();
                    stripped_any = true;
                    break;
                }
            }
        }
        if !stripped_any {
            break;
        }
    }
    current.trim().to_string()
}

pub async fn fetch_media_categories(
    client: &reqwest::Client,
    session: &ActiveSession,
    media_type: &str,
) -> Result<Vec<CategoryItem>, StalkerError> {
    let js = stalker_get(
        client,
        session,
        &[("type", media_type), ("action", "get_categories")],
    )
    .await?;

    let mut seen = HashSet::new();
    seen.insert("*".to_string());
    let mut cats = vec![CategoryItem {
        id: "*".into(),
        title: "All Categories".into(),
        count: None,
    }];

    if let Some(arr) = js.as_array() {
        for item in arr {
            let id = val_as_string(item, "id");
            let title = val_as_string(item, "title");
            if !id.is_empty() && !title.is_empty() && seen.insert(id.clone()) {
                cats.push(CategoryItem {
                    id,
                    title,
                    count: None,
                });
            }
        }
    }
    Ok(cats)
}

pub async fn fetch_media_list(
    client: &reqwest::Client,
    session: &ActiveSession,
    media_type: &str,
    category_id: &str,
    page: usize,
    search: &str,
) -> Result<PagedMediaResponse, StalkerError> {
    let p_str = page.max(1).to_string();
    let cat = if category_id.trim().is_empty() {
        "*"
    } else {
        category_id.trim()
    };
    let is_series = media_type == "series";

    let js = stalker_get(
        client,
        session,
        &[
            ("type", media_type),
            ("action", "get_ordered_list"),
            ("category", cat),
            ("p", &p_str),
            ("sortby", "added"),
            ("search", search.trim()),
        ],
    )
    .await?;

    let total_items = val_as_usize(&js, "total_items");
    let page_size = val_as_usize(&js, "max_page_items").max(14);
    let mut items = Vec::new();

    if let Some(data) = js.get("data").and_then(|d| d.as_array()) {
        for item in data {
            let id = val_as_string(item, "id");
            let name = val_as_string(item, "name");
            if id.is_empty() || name.is_empty() {
                continue;
            }
            let poster = val_as_opt_string(item, "screenshot_uri")
                .or_else(|| val_as_opt_string(item, "pic"))
                .map(|p| resolve_asset_url(&p, &session.base_host));

            let rating = val_as_opt_string(item, "rating_imdb")
                .filter(|r| r != "0" && r != "0.0")
                .or_else(|| {
                    val_as_opt_string(item, "rating_kinopoisk").filter(|r| r != "0" && r != "0.0")
                });

            items.push(MediaItem {
                id,
                name,
                original_name: val_as_opt_string(item, "o_name"),
                description: val_as_string(item, "description"),
                poster,
                year: val_as_opt_string(item, "year").filter(|y| y != "0"),
                rating,
                genres: val_as_opt_string(item, "genres_str"),
                director: val_as_opt_string(item, "director"),
                actors: val_as_opt_string(item, "actors"),
                duration: val_as_opt_string(item, "time"),
                cmd: val_as_string(item, "cmd"),
                category_id: val_as_string(item, "category_id"),
                is_series,
            });
        }
    }

    if cat != "*" {
        let has_mismatch = items.iter().any(|m| {
            !m.category_id.is_empty()
                && !m.category_id.split(',').any(|part| part.trim() == cat)
        });
        if has_mismatch {
            items.retain(|m| m.category_id.split(',').any(|part| part.trim() == cat));
        }
    }

    let needle = search.trim().to_lowercase();
    if !needle.is_empty() {
        let has_search_mismatch = items.iter().any(|m| {
            !m.name.to_lowercase().contains(&needle)
                && !m
                    .original_name
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&needle)
        });
        if has_search_mismatch {
            items.retain(|m| {
                m.name.to_lowercase().contains(&needle)
                    || m.original_name
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&needle)
            });
        }
    }

    Ok(PagedMediaResponse {
        page: page.max(1),
        total_items,
        page_size,
        items,
        cancelled: false,
    })
}

fn js_is_empty_or_false(js: &Value) -> bool {
    match js {
        Value::Null | Value::Bool(false) => true,
        Value::String(s) => s.trim().is_empty() || s.trim().eq_ignore_ascii_case("false"),
        Value::Array(arr) => arr.is_empty(),
        Value::Object(map) => {
            if map.is_empty() {
                return true;
            }
            match map.get("data") {
                Some(Value::Array(arr)) => arr.is_empty(),
                Some(Value::Null) | Some(Value::Bool(false)) => true,
                _ => false,
            }
        }
        _ => false,
    }
}

fn first_item_keys_summary(data: &[Value]) -> String {
    data.first()
        .and_then(|v| v.as_object())
        .map(|obj| {
            let mut keys: Vec<&str> = obj.keys().map(|k| k.as_str()).collect();
            keys.sort_unstable();
            keys.join(", ")
        })
        .unwrap_or_else(|| "<non-object>".to_string())
}

fn extract_season_number_from_name(name: &str) -> Option<String> {
    let digits: String = name.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        Some(digits)
    }
}

fn parse_inline_series_numbers(item: &Value) -> Vec<u32> {
    let mut out = Vec::new();
    match item.get("series") {
        Some(Value::Array(arr)) => {
            for ep in arr {
                if let Some(n) = ep.as_u64() {
                    out.push(n as u32);
                } else if let Some(s) = ep.as_str() {
                    if let Ok(n) = s.trim().parse::<u32>() {
                        out.push(n);
                    }
                }
            }
        }
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.starts_with('[') {
                if let Ok(arr) = serde_json::from_str::<Vec<Value>>(trimmed) {
                    for ep in arr {
                        if let Some(n) = ep.as_u64() {
                            out.push(n as u32);
                        } else if let Some(es) = ep.as_str() {
                            if let Ok(n) = es.trim().parse::<u32>() {
                                out.push(n);
                            }
                        }
                    }
                }
            } else {
                for part in trimmed.split(',') {
                    if let Ok(n) = part.trim().parse::<u32>() {
                        out.push(n);
                    }
                }
            }
        }
        _ => {}
    }
    out
}

pub fn parse_seasons_from_js(
    js: &Value,
    base_host: &str,
    media_type: &str,
    offset_idx: usize,
) -> (Vec<SeasonItem>, usize, usize) {
    let total_items = val_as_usize(js, "total_items");
    let page_size = val_as_usize(js, "max_page_items").max(14);
    let mut seasons = Vec::new();

    if let Some(data) = js.get("data").and_then(|d| d.as_array()) {
        for (idx, item) in data.iter().enumerate() {
            let raw_id = val_as_string(item, "id");
            let name = val_as_string(item, "name");
            let season_number = val_as_opt_string(item, "season_number")
                .or_else(|| extract_season_number_from_name(&name))
                .unwrap_or_else(|| (offset_idx + idx + 1).to_string());
            let id = if raw_id.is_empty() {
                season_number.clone()
            } else {
                raw_id
            };
            let cmd = extract_preferred_cmd(item);
            let screenshot_uri = val_as_opt_string(item, "screenshot_uri")
                .or_else(|| val_as_opt_string(item, "pic"))
                .map(|p| resolve_asset_url(&p, base_host));
            let video_id = val_as_opt_string(item, "video_id")
                .or_else(|| val_as_opt_string(item, "movie_id"));
            let series = parse_inline_series_numbers(item);

            seasons.push(SeasonItem {
                id,
                name: if name.is_empty() {
                    format!("Season {season_number}")
                } else {
                    name
                },
                season_number,
                cmd,
                screenshot_uri,
                video_id,
                series,
                media_type: media_type.to_string(),
            });
        }
        if !data.is_empty() && seasons.is_empty() {
            #[cfg(debug_assertions)]
            eprintln!(
                "[series seasons parse_failed] media_type={media_type} first_item_keys=[{}]",
                first_item_keys_summary(data)
            );
        }
    }

    (seasons, total_items, page_size)
}

pub async fn fetch_series_seasons(
    client: &reqwest::Client,
    session: &ActiveSession,
    series_id: &str,
) -> Result<Vec<SeasonItem>, StalkerError> {
    let mut chosen_type = "series";
    let mut first_js = stalker_get(
        client,
        session,
        &[
            ("type", "series"),
            ("action", "get_ordered_list"),
            ("movie_id", series_id),
            ("season_id", "0"),
            ("episode_id", "0"),
            ("p", "1"),
        ],
    )
    .await;

    let need_vod_fallback = match &first_js {
        Ok(js) => js_is_empty_or_false(js),
        Err(_) => true,
    };

    if need_vod_fallback {
        if let Ok(vod_js) = stalker_get(
            client,
            session,
            &[
                ("type", "vod"),
                ("action", "get_ordered_list"),
                ("movie_id", series_id),
                ("season_id", "0"),
                ("episode_id", "0"),
                ("p", "1"),
            ],
        )
        .await
        {
            if !js_is_empty_or_false(&vod_js) {
                chosen_type = "vod";
                first_js = Ok(vod_js);
            }
        }
    }

    let js = first_js?;
    if js_is_empty_or_false(&js) {
        #[cfg(debug_assertions)]
        eprintln!("[series seasons empty] series_id={series_id} tried=series,vod");
        return Ok(Vec::new());
    }

    let (mut seasons, total_items, page_size) =
        parse_seasons_from_js(&js, &session.base_host, chosen_type, 0);

    let total_pages = total_items.div_ceil(page_size.max(1)).clamp(1, 50);
    for page in 2..=total_pages {
        if total_items > 0 && seasons.len() >= total_items {
            break;
        }
        let p_str = page.to_string();
        let next_js = stalker_get(
            client,
            session,
            &[
                ("type", chosen_type),
                ("action", "get_ordered_list"),
                ("movie_id", series_id),
                ("season_id", "0"),
                ("episode_id", "0"),
                ("p", &p_str),
            ],
        )
        .await?;
        let (batch, _, _) =
            parse_seasons_from_js(&next_js, &session.base_host, chosen_type, seasons.len());
        if batch.is_empty() {
            break;
        }
        seasons.extend(batch);
    }

    let has_inline = seasons.iter().any(|s| !s.series.is_empty());
    #[cfg(debug_assertions)]
    eprintln!(
        "[series seasons] series_id={series_id} type={chosen_type} count={} schema={}",
        seasons.len(),
        if has_inline { "SchemaA(inline)" } else { "SchemaB/C(nested)" }
    );
    Ok(seasons)
}

pub fn parse_episodes_from_js(
    js: &Value,
    series_id: &str,
    season: &SeasonItem,
    media_type: &str,
    offset_idx: usize,
) -> (Vec<EpisodeItem>, usize, usize) {
    let total_items = val_as_usize(js, "total_items");
    let page_size = val_as_usize(js, "max_page_items").max(14);
    let mut episodes = Vec::new();

    if let Some(data) = js.get("data").and_then(|d| d.as_array()) {
        for (idx, item) in data.iter().enumerate() {
            let id = val_as_string(item, "id");
            let cmd = extract_preferred_cmd(item);
            let is_episode = val_as_i64(item, "is_episode") == 1
                || item.get("is_episode").and_then(|v| v.as_bool()) == Some(true);
            if id.is_empty() && cmd.is_empty() {
                continue;
            }
            let ep_num = val_as_usize(item, "series_number")
                .max(val_as_usize(item, "episode_number"))
                .max(val_as_usize(item, "ep_number"))
                .max(offset_idx + idx + 1) as u32;
            let title = val_as_opt_string(item, "name")
                .or_else(|| val_as_opt_string(item, "title"))
                .unwrap_or_else(|| format!("Episode {ep_num}"));

            episodes.push(EpisodeItem {
                id: if id.is_empty() {
                    format!("{}_{}", season.id, ep_num)
                } else {
                    id
                },
                series_id: series_id.to_string(),
                season_id: season.id.clone(),
                episode_number: ep_num,
                title,
                cmd,
                is_episode,
                uses_inline_series: false,
                media_type: media_type.to_string(),
            });
        }
        if !data.is_empty() && episodes.is_empty() {
            #[cfg(debug_assertions)]
            eprintln!(
                "[series episodes parse_failed] series_id={series_id} season_id={} first_item_keys=[{}]",
                season.id,
                first_item_keys_summary(data)
            );
        }
    }

    (episodes, total_items, page_size)
}

pub fn build_inline_episodes(series_id: &str, season: &SeasonItem) -> Vec<EpisodeItem> {
    let mtype = if season.media_type.is_empty() {
        "series".to_string()
    } else {
        season.media_type.clone()
    };
    season
        .series
        .iter()
        .map(|&ep_num| EpisodeItem {
            id: format!("{}_{}", season.id, ep_num),
            series_id: series_id.to_string(),
            season_id: season.id.clone(),
            episode_number: ep_num,
            title: format!("Episode {ep_num}"),
            cmd: season.cmd.clone(),
            is_episode: false,
            uses_inline_series: true,
            media_type: mtype.clone(),
        })
        .collect()
}

pub async fn fetch_season_episodes(
    client: &reqwest::Client,
    session: &ActiveSession,
    series_id: &str,
    season: &SeasonItem,
) -> Result<Vec<EpisodeItem>, StalkerError> {
    // Schema A: inline `series` array on the season object
    if !season.series.is_empty() {
        let eps = build_inline_episodes(series_id, season);
        #[cfg(debug_assertions)]
        eprintln!(
            "[series episodes] series_id={series_id} season_id={} schema=SchemaA(inline) count={}",
            season.id,
            eps.len()
        );
        return Ok(eps);
    }

    // Schema B: nested 2-level API using whichever type succeeded for seasons
    let primary_type = if season.media_type.is_empty() {
        "series"
    } else {
        season.media_type.as_str()
    };
    let fallback_type = if primary_type == "series" {
        "vod"
    } else {
        "series"
    };

    let mut chosen_type = primary_type;
    let mut first_js = stalker_get(
        client,
        session,
        &[
            ("type", primary_type),
            ("action", "get_ordered_list"),
            ("movie_id", series_id),
            ("season_id", &season.id),
            ("episode_id", "0"),
            ("p", "1"),
        ],
    )
    .await;

    let need_fallback = match &first_js {
        Ok(js) => js_is_empty_or_false(js),
        Err(_) => true,
    };

    if need_fallback {
        if let Ok(alt_js) = stalker_get(
            client,
            session,
            &[
                ("type", fallback_type),
                ("action", "get_ordered_list"),
                ("movie_id", series_id),
                ("season_id", &season.id),
                ("episode_id", "0"),
                ("p", "1"),
            ],
        )
        .await
        {
            if !js_is_empty_or_false(&alt_js) {
                chosen_type = fallback_type;
                first_js = Ok(alt_js);
            }
        }
    }

    let js = first_js?;
    if js_is_empty_or_false(&js) {
        #[cfg(debug_assertions)]
        eprintln!(
            "[series episodes empty] series_id={series_id} season_id={}",
            season.id
        );
        return Ok(Vec::new());
    }

    let (mut episodes, total_items, page_size) =
        parse_episodes_from_js(&js, series_id, season, chosen_type, 0);

    let total_pages = total_items.div_ceil(page_size.max(1)).clamp(1, 50);
    for page in 2..=total_pages {
        if total_items > 0 && episodes.len() >= total_items {
            break;
        }
        let p_str = page.to_string();
        let next_js = stalker_get(
            client,
            session,
            &[
                ("type", chosen_type),
                ("action", "get_ordered_list"),
                ("movie_id", series_id),
                ("season_id", &season.id),
                ("episode_id", "0"),
                ("p", &p_str),
            ],
        )
        .await?;
        let (batch, _, _) =
            parse_episodes_from_js(&next_js, series_id, season, chosen_type, episodes.len());
        if batch.is_empty() {
            break;
        }
        episodes.extend(batch);
    }

    let schema_label = if episodes.iter().any(|e| e.is_episode || e.cmd.is_empty()) {
        "SchemaC(3-level)"
    } else {
        "SchemaB(2-level)"
    };
    #[cfg(debug_assertions)]
    eprintln!(
        "[series episodes] series_id={series_id} season_id={} type={chosen_type} schema={schema_label} count={}",
        season.id,
        episodes.len()
    );

    Ok(episodes)
}

/// Resolves an episode stream URL across Schema A, B, and C.
/// - Schema C: performs 3-level file lookup when `cmd` is empty or `is_episode == true`.
/// - Resolves via `type=vod&action=create_link` (retried with `type=series` if empty/false),
///   appending `&series=<episode_num>` only for Schema A.
pub async fn resolve_episode_stream_link(
    client: &reqwest::Client,
    session: &ActiveSession,
    episode: &EpisodeItem,
) -> Result<(String, Option<ActiveSession>), StalkerError> {
    let mut effective_cmd = episode.cmd.trim().to_string();

    // Schema C: 3-level file lookup when cmd is empty or is_episode == 1
    if effective_cmd.is_empty() || episode.is_episode {
        let primary_type = if episode.media_type.is_empty() {
            "series"
        } else {
            episode.media_type.as_str()
        };
        let fallback_type = if primary_type == "series" {
            "vod"
        } else {
            "series"
        };

        let mut lookup_js = stalker_get(
            client,
            session,
            &[
                ("type", primary_type),
                ("action", "get_ordered_list"),
                ("movie_id", &episode.series_id),
                ("season_id", &episode.season_id),
                ("episode_id", &episode.id),
                ("p", "1"),
            ],
        )
        .await;

        if lookup_js.as_ref().map(js_is_empty_or_false).unwrap_or(true) {
            if let Ok(alt_js) = stalker_get(
                client,
                session,
                &[
                    ("type", fallback_type),
                    ("action", "get_ordered_list"),
                    ("movie_id", &episode.series_id),
                    ("season_id", &episode.season_id),
                    ("episode_id", &episode.id),
                    ("p", "1"),
                ],
            )
            .await
            {
                if !js_is_empty_or_false(&alt_js) {
                    lookup_js = Ok(alt_js);
                }
            }
        }

        if let Ok(js) = lookup_js {
            if let Some(data) = js.get("data").and_then(|d| d.as_array()) {
                if let Some(first) = data.first() {
                    let file_cmd = extract_preferred_cmd(first);
                    if !file_cmd.is_empty() {
                        effective_cmd = file_cmd;
                    } else {
                        #[cfg(debug_assertions)]
                        eprintln!(
                            "[series SchemaC lookup_empty_cmd] episode_id={} first_item_keys=[{}]",
                            episode.id,
                            first_item_keys_summary(data)
                        );
                    }
                }
            }
        }
    }

    if effective_cmd.is_empty() {
        return Err(StalkerError::ParseError(
            "Episode has no playable cmd after 3-level lookup".into(),
        ));
    }

    let mut series_param = if episode.uses_inline_series {
        Some(episode.episode_number)
    } else {
        None
    };

    // Legacy Continue Watching entries may lack `uses_inline_series`; if the stored cmd is a
    // relative Stalker path (e.g. `/media/file_123.mpg`) with an episode number, try inline series if needed.
    let try_inline_fallback =
        series_param.is_none() && episode.episode_number > 0 && !effective_cmd.starts_with("http");

    // Try type=vod first, then retry once with type=series if empty/false/error
    match resolve_stream_link_attempt(
        client,
        session,
        "vod",
        &effective_cmd,
        Some(&episode.id),
        series_param,
    )
    .await
    {
        CreateLinkOutcome::Resolved(url) => return Ok((url, None)),
        CreateLinkOutcome::NeedsRefresh(_) | CreateLinkOutcome::Failed(_) => {}
    }

    match resolve_stream_link_attempt(
        client,
        session,
        "series",
        &effective_cmd,
        Some(&episode.id),
        series_param,
    )
    .await
    {
        CreateLinkOutcome::Resolved(url) => return Ok((url, None)),
        CreateLinkOutcome::NeedsRefresh(_) | CreateLinkOutcome::Failed(_) => {}
    }

    if try_inline_fallback {
        series_param = Some(episode.episode_number);
        if let CreateLinkOutcome::Resolved(url) = resolve_stream_link_attempt(
            client,
            session,
            "vod",
            &effective_cmd,
            Some(&episode.id),
            series_param,
        )
        .await
        {
            return Ok((url, None));
        }
    }

    let direct_fallback = strip_ffmpeg_prefix(&effective_cmd);
    if is_playable_url(&direct_fallback) && !is_localhost_url(&direct_fallback) {
        return Ok((direct_fallback, None));
    }

    #[cfg(debug_assertions)]
    eprintln!(
        "[series create_link refresh] episode_id={}; refreshing session",
        episode.id
    );
    let refreshed = refresh_portal_session(client, session).await?;
    match resolve_stream_link_attempt(
        client,
        &refreshed,
        "vod",
        &effective_cmd,
        Some(&episode.id),
        series_param,
    )
    .await
    {
        CreateLinkOutcome::Resolved(url) => return Ok((url, Some(refreshed))),
        _ => {
            if let CreateLinkOutcome::Resolved(url) = resolve_stream_link_attempt(
                client,
                &refreshed,
                "series",
                &effective_cmd,
                Some(&episode.id),
                series_param,
            )
            .await
            {
                return Ok((url, Some(refreshed)));
            }
        }
    }

    Err(StalkerError::ParseError(
        "Portal did not return a valid playable episode stream URL".into(),
    ))
}

fn resolve_asset_url(raw: &str, base_host: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else if trimmed.starts_with('/') {
        format!("{base_host}{trimmed}")
    } else {
        format!("{base_host}/{trimmed}")
    }
}

fn val_as_string(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn val_as_opt_string(v: &Value, key: &str) -> Option<String> {
    let s = val_as_string(v, key);
    if s.is_empty() || s == "null" {
        None
    } else {
        Some(s)
    }
}

fn val_as_i64(v: &Value, key: &str) -> i64 {
    match v.get(key) {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

fn val_as_usize(v: &Value, key: &str) -> usize {
    match v.get(key) {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0) as usize,
        Some(Value::String(s)) => s.trim().parse::<usize>().unwrap_or(0),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_create_link_query_percent_encoding_preserves_embedded_params() {
        let raw_cmd = "ffrt http://portal.example.com:8080/play/live.php?mac=00:1A:79:AA:BB:CC&stream=12345&extension=ts";
        let url = build_create_link_url("http://portal.example.com:8080/portal.php", "itv", raw_cmd, None);

        assert!(url.starts_with("http://portal.example.com:8080/portal.php?type=itv&action=create_link&cmd="));
        // Space after ffrt must be %20, and embedded ?, &, = must be percent-encoded so &stream=12345 is not truncated
        assert!(url.contains("cmd=ffrt%20http%3A%2F%2Fportal.example.com%3A8080%2Fplay%2Flive.php%3Fmac%3D00%3A1A%3A79%3AAA%3ABB%3ACC%26stream%3D12345%26extension%3Dts"));
        assert!(!url.contains("&stream=12345"));
        assert!(url.ends_with("&JsHttpRequest=1-xml"));
    }

    #[test]
    fn test_strip_ffmpeg_prefix_and_unescape_slashes() {
        assert_eq!(
            strip_ffmpeg_prefix(r"FFRT2 http:\/\/edge.example.com\/live\/123.ts"),
            "http://edge.example.com/live/123.ts"
        );
        assert_eq!(
            strip_ffmpeg_prefix("ffmpeg ffrt http://edge.example.com/stream.m3u8"),
            "http://edge.example.com/stream.m3u8"
        );
        assert_eq!(
            strip_ffmpeg_prefix("solution https://cdn.example.com/ch/99"),
            "https://cdn.example.com/ch/99"
        );
        assert_eq!(
            strip_ffmpeg_prefix("auto http://cdn.example.com/ch/100"),
            "http://cdn.example.com/ch/100"
        );
    }

    #[test]
    fn test_empty_stream_recovery_from_cmd_and_channel_id() {
        // Case 1: stream=12345 in original channel.cmd
        let resolved_mid = "http://portal.example.com/play/live.php?mac=00:1A:79:11:22:33&stream=&extension=ts&play_token=abc";
        let orig_cmd = "ffrt http://portal.example.com/play/live.php?mac=00:1A:79:11:22:33&stream=12345&extension=ts";
        assert_eq!(
            recover_empty_stream_param(resolved_mid, orig_cmd, Some("999")),
            "http://portal.example.com/play/live.php?mac=00:1A:79:11:22:33&stream=12345&extension=ts&play_token=abc"
        );

        // Case 2: /ch/67890 in original channel.cmd
        let resolved_end = "http://portal.example.com/play/live.php?mac=00:1A:79:11:22:33&stream=";
        let orig_ch = "ffrt http://localhost/ch/67890";
        assert_eq!(
            recover_empty_stream_param(resolved_end, orig_ch, Some("999")),
            "http://portal.example.com/play/live.php?mac=00:1A:79:11:22:33&stream=67890"
        );

        // Case 3: fallback to channel.id when original cmd has no numeric ID
        let orig_empty = "ffrt http://portal.example.com/play/live.php?stream=&extension=ts";
        assert_eq!(
            recover_empty_stream_param(resolved_mid, orig_empty, Some("5544")),
            "http://portal.example.com/play/live.php?mac=00:1A:79:11:22:33&stream=5544&extension=ts&play_token=abc"
        );
    }

    #[test]
    fn test_parse_single_channel_prefers_cmds_url() {
        let item = json!({
            "id": "42",
            "number": "101",
            "name": "News HD",
            "tv_genre_id": "5",
            "cmd": "ffrt http://localhost/ch/42",
            "cmds": [
                { "id": "1", "url": "ffrt http://portal.example.com/play/live.php?stream=4242&extension=ts" }
            ],
            "enable_tv_archive": 1
        });
        let ch = parse_single_channel(&item, "http://portal.example.com").expect("channel parsed");
        assert_eq!(
            ch.cmd,
            "ffrt http://portal.example.com/play/live.php?stream=4242&extension=ts"
        );
        assert!(ch.has_archive);
    }

    #[test]
    fn test_localhost_guard_detection() {
        assert!(is_localhost_url("http://localhost/ch/123"));
        assert!(is_localhost_url("http://127.0.0.1:8080/ch/123"));
        assert!(!is_localhost_url("http://edge.example.com/live/123.ts"));
    }

    #[test]
    fn test_series_parsing_inline_schema_a() {
        let js = json!({
            "total_items": 1,
            "max_page_items": 14,
            "data": [
                {
                    "id": "1001",
                    "name": "Season 1",
                    "season_number": "1",
                    "cmd": "/media/file_1001.mpg",
                    "screenshot_uri": "/poster/s1.jpg",
                    "video_id": "55",
                    "series": [1, 2, 3]
                }
            ]
        });

        let (seasons, total, _) = parse_seasons_from_js(&js, "http://portal.example.com", "series", 0);
        assert_eq!(total, 1);
        assert_eq!(seasons.len(), 1);
        let s = &seasons[0];
        assert_eq!(s.id, "1001");
        assert_eq!(s.name, "Season 1");
        assert_eq!(s.season_number, "1");
        assert_eq!(s.video_id.as_deref(), Some("55"));
        assert_eq!(
            s.screenshot_uri.as_deref(),
            Some("http://portal.example.com/poster/s1.jpg")
        );
        assert_eq!(s.series, vec![1, 2, 3]);

        let eps = build_inline_episodes("55", s);
        assert_eq!(eps.len(), 3);
        assert_eq!(eps[1].episode_number, 2);
        assert_eq!(eps[1].title, "Episode 2");
        assert!(eps[1].uses_inline_series);
        assert_eq!(eps[1].cmd, "/media/file_1001.mpg");

        let link_url = build_create_link_url(
            "http://portal.example.com/portal.php",
            "vod",
            &eps[1].cmd,
            Some(eps[1].episode_number),
        );
        assert!(link_url.contains("&series=2"));
    }

    #[test]
    fn test_series_parsing_nested_schema_b_and_c() {
        let seasons_js = json!({
            "total_items": 2,
            "max_page_items": 14,
            "data": [
                { "id": "201", "name": "Season 1", "season_number": "1", "cmd": "" },
                { "id": "202", "name": "Season 2", "season_number": "2", "cmd": "" }
            ]
        });
        let (seasons, _, _) =
            parse_seasons_from_js(&seasons_js, "http://portal.example.com", "vod", 0);
        assert_eq!(seasons.len(), 2);
        assert!(seasons[0].series.is_empty());
        assert_eq!(seasons[0].media_type, "vod");

        // Schema B: nested episodes with playable cmd
        let ep_js_b = json!({
            "total_items": 2,
            "max_page_items": 14,
            "data": [
                { "id": "301", "name": "Pilot", "series_number": 1, "cmd": "ffmpeg http://cdn.example.com/ep1.mkv" },
                { "id": "302", "name": "Episode Two", "series_number": 2, "cmd": "ffmpeg http://cdn.example.com/ep2.mkv" }
            ]
        });
        let (eps_b, _, _) = parse_episodes_from_js(&ep_js_b, "77", &seasons[0], "vod", 0);
        assert_eq!(eps_b.len(), 2);
        assert_eq!(eps_b[0].title, "Pilot");
        assert!(!eps_b[0].uses_inline_series);
        assert!(!eps_b[0].is_episode);

        // Schema C: 3-level episodes with is_episode == 1 and empty cmd
        let ep_js_c = json!({
            "total_items": 1,
            "max_page_items": 14,
            "data": [
                { "id": "401", "name": "Chapter 1", "episode_number": "1", "is_episode": 1, "cmd": "" }
            ]
        });
        let (eps_c, _, _) = parse_episodes_from_js(&ep_js_c, "77", &seasons[0], "series", 0);
        assert_eq!(eps_c.len(), 1);
        assert!(eps_c[0].is_episode);
        assert!(eps_c[0].cmd.is_empty());
        assert_eq!(eps_c[0].series_id, "77");
        assert_eq!(eps_c[0].season_id, "201");
    }

    #[test]
    fn test_stalker_expiry_normalization() {
        assert_eq!(
            extract_stalker_expiry(&json!({
                "expire_billing_date": "0000-00-00 00:00:00",
                "tariff_expired_date": "2027-06-15 12:30:00"
            })),
            Some("2027-06-15 12:30:00 UTC".to_string())
        );
        assert_eq!(
            extract_stalker_expiry(&json!({ "end_date": "2027-08-01" })),
            Some("2027-08-01".to_string())
        );
        assert_eq!(
            extract_stalker_expiry(&json!({ "expirydate": "2027-09-10" })),
            Some("2027-09-10".to_string())
        );
        assert_eq!(
            extract_stalker_expiry(&json!({ "expire_date": "15 October 2027" })),
            Some("2027-10-15".to_string())
        );
        assert_eq!(
            extract_stalker_expiry(&json!({ "phone": "2027-12-31 00:00:00" })),
            Some("2027-12-31 00:00:00 UTC".to_string())
        );
        // Numeric phone numbers should not be misinterpreted as 1970 timestamps
        assert_eq!(
            extract_stalker_expiry(&json!({ "phone": "555123456" })),
            None
        );
        // Zero / null / 0000-00-00 -> None (N/A on UI, never "Unlimited")
        assert_eq!(
            extract_stalker_expiry(&json!({ "expire_billing_date": "0000-00-00 00:00:00" })),
            None
        );
        assert_eq!(
            extract_stalker_expiry_from_both(
                Some(&json!({ "expire_billing_date": "0000-00-00 00:00:00", "phone": "" })),
                Some(&json!({ "end_date": "2027-11-20", "phone": "November 20, 2027" }))
            ),
            Some("2027-11-20".to_string())
        );
        // Unix seconds & milliseconds
        assert_eq!(
            extract_stalker_expiry(&json!({ "expire_billing_date": 1767225600 })),
            Some("2026-01-01 00:00:00 UTC".to_string())
        );
        assert_eq!(
            extract_stalker_expiry(&json!({ "expire_billing_date": "1767225600000" })),
            Some("2026-01-01 00:00:00 UTC".to_string())
        );
    }
}