use crate::models::{
    AccountStatus, CategoryItem, ChannelItem, ConnectionDiagnostic, EpisodeItem, MediaItem,
    PortalProfile, ProviderType, RawEpgEvent, SeasonItem,
};
use crate::security::{read_response_bytes_limited, read_response_text_limited, MAX_API_JSON_BYTES};
use crate::state::ActiveSession;
use chrono::{DateTime, NaiveDateTime};
use serde_json::Value;
use std::collections::HashMap;
use url::Url;

pub fn normalize_xtream_server(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    let with_scheme = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    };
    if let Ok(parsed) = Url::parse(&with_scheme) {
        let scheme = parsed.scheme();
        if let Some(host) = parsed.host_str() {
            let port_part = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
            return format!("{scheme}://{host}{port_part}");
        }
    }
    with_scheme
}

pub fn build_xtream_live_url(
    server: &str,
    username: &str,
    password: &str,
    stream_id: &str,
    ext: &str,
) -> String {
    let base = normalize_xtream_server(server);
    let clean_ext = if ext.trim().is_empty() { "ts" } else { ext.trim().trim_start_matches('.') };
    format!("{base}/live/{username}/{password}/{stream_id}.{clean_ext}")
}

pub fn build_xtream_vod_url(
    server: &str,
    username: &str,
    password: &str,
    stream_id: &str,
    ext: &str,
) -> String {
    let base = normalize_xtream_server(server);
    let clean_ext = if ext.trim().is_empty() { "mp4" } else { ext.trim().trim_start_matches('.') };
    format!("{base}/movie/{username}/{password}/{stream_id}.{clean_ext}")
}

pub fn build_xtream_series_url(
    server: &str,
    username: &str,
    password: &str,
    episode_id: &str,
    ext: &str,
) -> String {
    let base = normalize_xtream_server(server);
    let clean_ext = if ext.trim().is_empty() { "mp4" } else { ext.trim().trim_start_matches('.') };
    format!("{base}/series/{username}/{password}/{episode_id}.{clean_ext}")
}

pub fn build_xtream_timeshift_url(
    server: &str,
    username: &str,
    password: &str,
    duration_mins: i64,
    start_ts: i64,
    stream_id: &str,
) -> String {
    let base = normalize_xtream_server(server);
    let mins = duration_mins.max(1);
    let formatted_start = DateTime::from_timestamp(start_ts, 0)
        .map(|dt| dt.format("%Y-%m-%d:%H-%M").to_string())
        .unwrap_or_else(|| "1970-01-01:00-00".to_string());
    format!("{base}/timeshift/{username}/{password}/{mins}/{formatted_start}/{stream_id}.ts")
}

fn val_str(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn val_opt_str(v: &Value, key: &str) -> Option<String> {
    let s = val_str(v, key);
    if s.is_empty() || s.eq_ignore_ascii_case("null") {
        None
    } else {
        Some(s)
    }
}

fn val_i64(v: &Value, key: &str) -> i64 {
    match v.get(key) {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        Some(Value::Bool(b)) => i64::from(*b),
        _ => 0,
    }
}

pub fn format_unix_exp_date(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty()
        || s == "0"
        || s == "-1"
        || s.eq_ignore_ascii_case("null")
        || s.eq_ignore_ascii_case("unlimited")
        || s.starts_with("0000-00-00")
    {
        return None;
    }
    if let Ok(mut ts) = s.parse::<i64>() {
        if ts <= 0 {
            return None;
        }
        if ts >= 10_000_000_000 {
            ts /= 1000;
        }
        if let Some(dt) = DateTime::from_timestamp(ts, 0) {
            return Some(dt.format("%Y-%m-%d %H:%M:%S UTC").to_string());
        }
    }
    Some(s.to_string())
}

fn diag_error(
    category: &str,
    summary: String,
    endpoint_url: String,
    http_status: Option<u16>,
    raw_body: Option<String>,
) -> ConnectionDiagnostic {
    ConnectionDiagnostic {
        category: category.to_string(),
        summary,
        endpoint_url,
        http_status,
        handshake_raw: None,
        profile_raw: raw_body,
        server_status: None,
        expire_billing_date: None,
        server_msg: None,
    }
}

pub async fn authenticate_xtream(
    client: &reqwest::Client,
    portal: &PortalProfile,
) -> Result<(ActiveSession, AccountStatus), ConnectionDiagnostic> {
    let base = normalize_xtream_server(&portal.portal_url);
    let username = portal.username.as_deref().unwrap_or("").trim().to_string();
    let password = portal.password.as_deref().unwrap_or("").trim().to_string();

    if base.is_empty() || username.is_empty() || password.is_empty() {
        return Err(diag_error(
            "profile",
            "Xtream Codes requires Server URL, Username, and Password.".into(),
            base,
            None,
            None,
        ));
    }

    let endpoint = format!("{base}/player_api.php");
    let resp = client
        .get(&endpoint)
        .query(&[("username", username.as_str()), ("password", password.as_str())])
        .send()
        .await
        .map_err(|e| {
            diag_error(
                "network",
                format!("Failed to reach Xtream server: {e}"),
                endpoint.clone(),
                None,
                None,
            )
        })?;

    let status_code = resp.status().as_u16();
    let body = read_response_text_limited(resp, MAX_API_JSON_BYTES)
        .await
        .unwrap_or_default();

    if status_code >= 400 {
        return Err(diag_error(
            "profile",
            format!("Xtream server returned HTTP {status_code}"),
            endpoint,
            Some(status_code),
            Some(body),
        ));
    }

    let json: Value = serde_json::from_str(&body).map_err(|e| {
        diag_error(
            "handshake",
            format!("Invalid JSON from Xtream player_api.php: {e}"),
            endpoint.clone(),
            Some(status_code),
            Some(body.clone()),
        )
    })?;

    let user_info = json.get("user_info").unwrap_or(&Value::Null);
    let server_info = json.get("server_info").unwrap_or(&Value::Null);

    let auth_val = val_i64(user_info, "auth");
    let status_str = val_opt_str(user_info, "status").unwrap_or_else(|| "Unknown".into());
    if auth_val == 0 && !status_str.eq_ignore_ascii_case("Active") {
        return Err(diag_error(
            "profile",
            format!("Xtream authentication rejected (status: {status_str})"),
            endpoint,
            Some(status_code),
            Some(body),
        ));
    }

    let exp_raw = val_opt_str(user_info, "exp_date");
    let expires_at = format_unix_exp_date(exp_raw.as_deref());
    let max_connections = val_opt_str(user_info, "max_connections");
    let active_connections = val_opt_str(user_info, "active_cons");
    let timezone = val_opt_str(server_info, "timezone");

    let session = ActiveSession {
        portal_id: portal.id.clone(),
        provider_type: ProviderType::Xtream,
        api_endpoint: endpoint.clone(),
        referer_url: base.clone(),
        base_host: base.clone(),
        mac_address: String::new(),
        stb_model: "Xtream".to_string(),
        token: String::new(),
        username: Some(username),
        password: Some(password),
        m3u_source: None,
        xmltv_url: None,
        sn: None,
        device_id: None,
        device_id2: None,
        signature: None,
        allow_insecure_tls: portal.allow_insecure_tls,
    };

    let account = AccountStatus {
        valid: true,
        status_label: status_str,
        expires_at,
        tariff_plan: Some("Xtream Codes".to_string()),
        resolved_endpoint: endpoint,
        max_connections,
        active_connections,
        timezone,
        channel_count: None,
        group_count: None,
        http_status: Some(status_code),
    };

    Ok((session, account))
}

async fn xtream_api_get(
    client: &reqwest::Client,
    session: &ActiveSession,
    action: &str,
    extra_params: &[(&str, &str)],
) -> Result<Value, String> {
    let user = session.username.as_deref().unwrap_or("");
    let pass = session.password.as_deref().unwrap_or("");
    let mut query: Vec<(&str, &str)> = vec![
        ("username", user),
        ("password", pass),
        ("action", action),
    ];
    query.extend_from_slice(extra_params);

    let resp = client
        .get(&session.api_endpoint)
        .query(&query)
        .send()
        .await
        .map_err(|e| format!("Xtream request failed ({action}): {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("Xtream HTTP {} for {action}", resp.status()));
    }

    let bytes = read_response_bytes_limited(resp, MAX_API_JSON_BYTES)
        .await
        .map_err(|e| format!("Failed to read Xtream response ({action}): {e}"))?;

    serde_json::from_slice::<Value>(&bytes)
        .map_err(|e| format!("Failed to parse Xtream JSON ({action}): {e}"))
}

pub async fn fetch_xtream_categories(
    client: &reqwest::Client,
    session: &ActiveSession,
    action: &str,
) -> Result<Vec<CategoryItem>, String> {
    let json = xtream_api_get(client, session, action, &[]).await?;
    let mut out = vec![CategoryItem {
        id: "*".to_string(),
        title: "All".to_string(),
        count: None,
    }];
    if let Some(arr) = json.as_array() {
        for item in arr {
            let id = val_str(item, "category_id");
            let title = val_str(item, "category_name");
            if !id.is_empty() && !title.is_empty() {
                out.push(CategoryItem {
                    id,
                    title,
                    count: None,
                });
            }
        }
    }
    Ok(out)
}

pub async fn fetch_xtream_live_streams(
    client: &reqwest::Client,
    session: &ActiveSession,
) -> Result<Vec<ChannelItem>, String> {
    let json = xtream_api_get(client, session, "get_live_streams", &[]).await?;
    let user = session.username.as_deref().unwrap_or("");
    let pass = session.password.as_deref().unwrap_or("");

    let Some(arr) = json.as_array() else {
        return Ok(Vec::new());
    };

    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let stream_id = val_str(item, "stream_id");
        let name = val_str(item, "name");
        if stream_id.is_empty() || name.is_empty() {
            continue;
        }
        let num = val_opt_str(item, "num").unwrap_or_else(|| (idx + 1).to_string());
        let logo = val_opt_str(item, "stream_icon");
        let category_id = val_opt_str(item, "category_id").unwrap_or_else(|| "*".to_string());
        let has_archive = val_i64(item, "tv_archive") == 1;
        let dur_raw = val_i64(item, "tv_archive_duration");
        let archive_duration_hours = if dur_raw > 0 {
            // Xtream tv_archive_duration is typically in days (e.g. 3, 7)
            Some(if dur_raw <= 30 { dur_raw * 24 } else { dur_raw })
        } else if has_archive {
            Some(168)
        } else {
            None
        };
        let epg_id = val_opt_str(item, "epg_channel_id").filter(|s| !s.trim().is_empty());
        let cmd = build_xtream_live_url(&session.base_host, user, pass, &stream_id, "ts");
        out.push(ChannelItem {
            id: stream_id,
            number: num,
            name,
            logo,
            category_id,
            cmd,
            has_archive,
            archive_duration_hours,
            canonical_id: None,
            epg_id,
            feed_count: 1,
            feeds: Vec::new(),
            best_resolution_label: None,
            best_is_fake_4k: false,
        });
    }
    Ok(out)
}

pub async fn fetch_xtream_vod_streams(
    client: &reqwest::Client,
    session: &ActiveSession,
) -> Result<Vec<MediaItem>, String> {
    let json = xtream_api_get(client, session, "get_vod_streams", &[]).await?;
    let user = session.username.as_deref().unwrap_or("");
    let pass = session.password.as_deref().unwrap_or("");

    let Some(arr) = json.as_array() else {
        return Ok(Vec::new());
    };

    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let stream_id = val_str(item, "stream_id");
        let name = val_str(item, "name");
        if stream_id.is_empty() || name.is_empty() {
            continue;
        }
        let ext = val_opt_str(item, "container_extension").unwrap_or_else(|| "mp4".to_string());
        let cmd = build_xtream_vod_url(&session.base_host, user, pass, &stream_id, &ext);
        out.push(MediaItem {
            id: stream_id,
            name,
            original_name: None,
            description: val_opt_str(item, "plot").unwrap_or_default(),
            poster: val_opt_str(item, "stream_icon"),
            year: val_opt_str(item, "year"),
            rating: val_opt_str(item, "rating"),
            genres: val_opt_str(item, "genre"),
            director: val_opt_str(item, "director"),
            actors: val_opt_str(item, "cast"),
            duration: val_opt_str(item, "duration"),
            cmd,
            category_id: val_opt_str(item, "category_id").unwrap_or_else(|| "*".to_string()),
            is_series: false,
        });
    }
    Ok(out)
}

pub async fn fetch_xtream_series_list(
    client: &reqwest::Client,
    session: &ActiveSession,
) -> Result<Vec<MediaItem>, String> {
    let json = xtream_api_get(client, session, "get_series", &[]).await?;
    let Some(arr) = json.as_array() else {
        return Ok(Vec::new());
    };

    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let series_id = val_str(item, "series_id");
        let name = val_str(item, "name");
        if series_id.is_empty() || name.is_empty() {
            continue;
        }
        out.push(MediaItem {
            id: series_id,
            name,
            original_name: None,
            description: val_opt_str(item, "plot").unwrap_or_default(),
            poster: val_opt_str(item, "cover"),
            year: val_opt_str(item, "releaseDate"),
            rating: val_opt_str(item, "rating"),
            genres: val_opt_str(item, "genre"),
            director: val_opt_str(item, "director"),
            actors: val_opt_str(item, "cast"),
            duration: val_opt_str(item, "episode_run_time"),
            cmd: String::new(),
            category_id: val_opt_str(item, "category_id").unwrap_or_else(|| "*".to_string()),
            is_series: true,
        });
    }
    Ok(out)
}

pub async fn fetch_xtream_series_seasons_and_episodes(
    client: &reqwest::Client,
    session: &ActiveSession,
    series_id: &str,
) -> Result<(Vec<SeasonItem>, HashMap<String, Vec<EpisodeItem>>), String> {
    let json = xtream_api_get(client, session, "get_series_info", &[("series_id", series_id)]).await?;
    let user = session.username.as_deref().unwrap_or("");
    let pass = session.password.as_deref().unwrap_or("");

    let mut episodes_by_season: HashMap<String, Vec<EpisodeItem>> = HashMap::new();
    let mut seasons: Vec<SeasonItem> = Vec::new();

    if let Some(ep_map) = json.get("episodes").and_then(|e| e.as_object()) {
        let mut keys: Vec<&String> = ep_map.keys().collect();
        keys.sort_by_key(|k| k.parse::<u32>().unwrap_or(999));

        for season_key in keys {
            let Some(ep_arr) = ep_map.get(season_key).and_then(|v| v.as_array()) else {
                continue;
            };
            let mut ep_list = Vec::with_capacity(ep_arr.len());
            for (idx, ep) in ep_arr.iter().enumerate() {
                let ep_id = val_str(ep, "id");
                if ep_id.is_empty() {
                    continue;
                }
                let ep_num = val_i64(ep, "episode_num").max((idx + 1) as i64) as u32;
                let title = val_opt_str(ep, "title")
                    .unwrap_or_else(|| format!("Episode {ep_num}"));
                let ext = val_opt_str(ep, "container_extension")
                    .unwrap_or_else(|| "mp4".to_string());
                let cmd = build_xtream_series_url(&session.base_host, user, pass, &ep_id, &ext);
                ep_list.push(EpisodeItem {
                    id: ep_id,
                    series_id: series_id.to_string(),
                    season_id: season_key.clone(),
                    episode_number: ep_num,
                    title,
                    cmd,
                    is_episode: true,
                    uses_inline_series: false,
                    media_type: "series".to_string(),
                });
            }
            ep_list.sort_by_key(|e| e.episode_number);
            seasons.push(SeasonItem {
                id: season_key.clone(),
                name: format!("Season {season_key}"),
                season_number: season_key.clone(),
                cmd: String::new(),
                screenshot_uri: None,
                video_id: None,
                series: Vec::new(),
                media_type: "series".to_string(),
            });
            episodes_by_season.insert(season_key.clone(), ep_list);
        }
    }

    Ok((seasons, episodes_by_season))
}

fn decode_maybe_base64(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(decoded) = b64_decode_standard(trimmed) {
        if !decoded.is_empty() && decoded.chars().all(|c| !c.is_control() || c.is_whitespace()) {
            return decoded;
        }
    }
    trimmed.to_string()
}

fn b64_decode_standard(input: &str) -> Option<String> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.len() % 4 != 0 || clean.is_empty() {
        return None;
    }
    let mut bytes = Vec::with_capacity((clean.len() * 3) / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for ch in clean {
        let val = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'a'..=b'z' => ch - b'a' + 26,
            b'0'..=b'9' => ch - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        } as u32;
        buf = (buf << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    String::from_utf8(bytes).ok()
}

fn parse_xtream_epg_ts(item: &Value, ts_key: &str, str_key: &str) -> i64 {
    let ts = val_i64(item, ts_key);
    if ts > 0 {
        return ts;
    }
    if let Some(s) = val_opt_str(item, str_key) {
        if let Ok(dt) = NaiveDateTime::parse_from_str(&s, "%Y-%m-%d %H:%M:%S") {
            return dt.and_utc().timestamp();
        }
    }
    0
}

pub async fn fetch_xtream_short_epg(
    client: &reqwest::Client,
    session: &ActiveSession,
    stream_id: &str,
) -> Result<Vec<RawEpgEvent>, String> {
    let json = xtream_api_get(
        client,
        session,
        "get_short_epg",
        &[("stream_id", stream_id), ("limit", "20")],
    )
    .await?;

    let Some(arr) = json.get("epg_listings").and_then(|v| v.as_array()) else {
        return Ok(Vec::new());
    };

    let mut events = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let start_ts = parse_xtream_epg_ts(item, "start_timestamp", "start");
        let end_ts = parse_xtream_epg_ts(item, "stop_timestamp", "end");
        if start_ts <= 0 || end_ts <= start_ts {
            continue;
        }
        let id = val_opt_str(item, "id").unwrap_or_else(|| format!("{stream_id}_{idx}"));
        let title = decode_maybe_base64(&val_str(item, "title"));
        let description = decode_maybe_base64(&val_str(item, "description"));
        events.push(RawEpgEvent {
            id,
            channel_id: stream_id.to_string(),
            title,
            description,
            start_ts,
            end_ts,
        });
    }
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_xtream_url_formatting() {
        assert_eq!(
            build_xtream_live_url("http://iptv.example.com:8080/", "alice", "secret", "1234", "ts"),
            "http://iptv.example.com:8080/live/alice/secret/1234.ts"
        );
        assert_eq!(
            build_xtream_vod_url("iptv.example.com", "alice", "secret", "555", "mkv"),
            "http://iptv.example.com/movie/alice/secret/555.mkv"
        );
        assert_eq!(
            build_xtream_series_url("https://iptv.example.com", "alice", "secret", "999", "mp4"),
            "https://iptv.example.com/series/alice/secret/999.mp4"
        );
        // 2025-01-15 14:30:00 UTC = 1736951400
        assert_eq!(
            build_xtream_timeshift_url(
                "http://iptv.example.com:8080",
                "alice",
                "secret",
                60,
                1736951400,
                "1234"
            ),
            "http://iptv.example.com:8080/timeshift/alice/secret/60/2025-01-15:14-30/1234.ts"
        );
    }
}
