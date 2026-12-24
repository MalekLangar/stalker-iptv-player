use crate::models::{
    AccountStatus, CategoryItem, ChannelItem, ConnectionDiagnostic, PortalProfile, ProviderType,
    RawEpgEvent,
};
use crate::security::{
    read_response_text_limited, validate_local_m3u_path, MAX_PLAYLIST_BYTES,
};
use crate::state::ActiveSession;
use chrono::DateTime;
use std::collections::{HashMap, HashSet};

fn extract_attr(line: &str, key: &str) -> Option<String> {
    let patterns = [format!("{key}=\""), format!("{key}='")];
    for pat in &patterns {
        if let Some(start_idx) = line.find(pat.as_str()) {
            let quote = pat.chars().last().unwrap_or('"');
            let val_start = start_idx + pat.len();
            if let Some(rel_end) = line[val_start..].find(quote) {
                let val = line[val_start..val_start + rel_end].trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

fn extract_display_name(extinf_line: &str) -> String {
    // Split on the last comma outside of quotes
    let mut in_quotes = false;
    let mut quote_char = '"';
    let mut last_comma = None;
    for (idx, ch) in extinf_line.char_indices() {
        if (ch == '"' || ch == '\'') && (!in_quotes || ch == quote_char) {
            if in_quotes {
                in_quotes = false;
            } else {
                in_quotes = true;
                quote_char = ch;
            }
        } else if ch == ',' && !in_quotes {
            last_comma = Some(idx);
        }
    }
    match last_comma {
        Some(pos) => extinf_line[pos + 1..].trim().to_string(),
        None => String::new(),
    }
}

pub fn parse_m3u_content(content: &str) -> (Vec<CategoryItem>, Vec<ChannelItem>) {
    let mut channels = Vec::new();
    let mut group_counts: HashMap<String, usize> = HashMap::new();
    let mut group_order: Vec<String> = Vec::new();

    let mut pending_extinf: Option<String> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("#EXTINF:") {
            pending_extinf = Some(line.to_string());
            continue;
        }
        if line.starts_with('#') {
            continue;
        }

        let stream_url = line.to_string();
        let idx = channels.len() + 1;

        let (id, epg_id, name, logo, group, has_archive, archive_hours) =
            if let Some(ref extinf) = pending_extinf {
                let tvg_id = extract_attr(extinf, "tvg-id");
                let tvg_name = extract_attr(extinf, "tvg-name");
                let tvg_logo = extract_attr(extinf, "tvg-logo");
                let group_title = extract_attr(extinf, "group-title")
                    .unwrap_or_else(|| "Uncategorized".to_string());
                let catchup = extract_attr(extinf, "catchup");
                let catchup_days = extract_attr(extinf, "catchup-days")
                    .and_then(|d| d.parse::<i64>().ok())
                    .filter(|&d| d > 0);
                let has_arch = catchup.is_some() || catchup_days.is_some();
                let arch_hrs = catchup_days.map(|d| d * 24).or(if has_arch { Some(168) } else { None });

                let disp = extract_display_name(extinf);
                let final_name = if !disp.is_empty() {
                    disp
                } else {
                    tvg_name.unwrap_or_else(|| format!("Channel {idx}"))
                };
                let epg = tvg_id.clone().filter(|s| !s.trim().is_empty());
                let final_id = tvg_id.unwrap_or_else(|| format!("m3u_{idx}"));
                (final_id, epg, final_name, tvg_logo, group_title, has_arch, arch_hrs)
            } else {
                (
                    format!("m3u_{idx}"),
                    None,
                    format!("Stream {idx}"),
                    None,
                    "Uncategorized".to_string(),
                    false,
                    None,
                )
            };

        pending_extinf = None;

        if !group_counts.contains_key(&group) {
            group_order.push(group.clone());
        }
        *group_counts.entry(group.clone()).or_insert(0) += 1;

        channels.push(ChannelItem {
            id,
            number: idx.to_string(),
            name,
            logo,
            category_id: group,
            cmd: stream_url,
            has_archive,
            archive_duration_hours: archive_hours,
            canonical_id: None,
            epg_id,
            feed_count: 1,
            feeds: Vec::new(),
            best_resolution_label: None,
            best_is_fake_4k: false,
        });
    }

    let mut categories = Vec::with_capacity(group_order.len() + 1);
    categories.push(CategoryItem {
        id: "*".to_string(),
        title: "All".to_string(),
        count: Some(channels.len()),
    });
    for g in group_order {
        let count = group_counts.get(&g).copied();
        categories.push(CategoryItem {
            id: g.clone(),
            title: g,
            count,
        });
    }

    (categories, channels)
}

fn m3u_diag(summary: String, endpoint_url: String, http_status: Option<u16>) -> ConnectionDiagnostic {
    ConnectionDiagnostic {
        category: "network".to_string(),
        summary,
        endpoint_url,
        http_status,
        handshake_raw: None,
        profile_raw: None,
        server_status: None,
        expire_billing_date: None,
        server_msg: None,
    }
}

pub async fn authenticate_m3u(
    client: &reqwest::Client,
    portal: &PortalProfile,
) -> Result<(ActiveSession, AccountStatus, Vec<CategoryItem>, Vec<ChannelItem>), ConnectionDiagnostic>
{
    let source = portal
        .m3u_source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| portal.portal_url.trim())
        .to_string();

    if source.is_empty() {
        return Err(m3u_diag(
            "M3U playlist URL or file path is required.".into(),
            String::new(),
            None,
        ));
    }

    let is_remote = source.starts_with("http://") || source.starts_with("https://");
    let (raw_text, http_status) = if is_remote {
        let resp = client.get(&source).send().await.map_err(|e| {
            m3u_diag(
                format!("Failed to fetch M3U playlist: {e}"),
                source.clone(),
                None,
            )
        })?;
        let status = resp.status().as_u16();
        if status >= 400 {
            return Err(m3u_diag(
                format!("M3U server returned HTTP {status}"),
                source,
                Some(status),
            ));
        }
        let text = read_response_text_limited(resp, MAX_PLAYLIST_BYTES)
            .await
            .map_err(|e| {
                m3u_diag(
                    format!("Failed to read M3U response body: {e}"),
                    source.clone(),
                    Some(status),
                )
            })?;
        (text, Some(status))
    } else {
        let safe_path = validate_local_m3u_path(&source).map_err(|err| {
            m3u_diag(err, source.clone(), None)
        })?;
        let text = tokio::fs::read_to_string(&safe_path).await.map_err(|e| {
            m3u_diag(
                format!("Failed to read local M3U file: {e}"),
                source.clone(),
                None,
            )
        })?;
        (text, None)
    };

    let (categories, channels) = parse_m3u_content(&raw_text);
    let group_count = categories.len().saturating_sub(1);
    let channel_count = channels.len();

    let session = ActiveSession {
        portal_id: portal.id.clone(),
        provider_type: ProviderType::M3u,
        api_endpoint: source.clone(),
        referer_url: if is_remote { source.clone() } else { String::new() },
        base_host: source.clone(),
        mac_address: String::new(),
        stb_model: "M3U".to_string(),
        token: String::new(),
        username: None,
        password: None,
        m3u_source: Some(source.clone()),
        xmltv_url: portal.xmltv_url.clone(),
        sn: None,
        device_id: None,
        device_id2: None,
        signature: None,
        allow_insecure_tls: portal.allow_insecure_tls,
    };

    let account = AccountStatus {
        valid: true,
        status_label: format!("Loaded ({channel_count} ch)"),
        expires_at: None,
        tariff_plan: Some("M3U Playlist".to_string()),
        resolved_endpoint: source,
        max_connections: None,
        active_connections: None,
        timezone: None,
        channel_count: Some(channel_count),
        group_count: Some(group_count),
        http_status,
    };

    Ok((session, account, categories, channels))
}

fn parse_xmltv_timestamp(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.len() >= 14 {
        if let Ok(dt) = DateTime::parse_from_str(trimmed, "%Y%m%d%H%M%S %z") {
            return Some(dt.timestamp());
        }
        let date_part = &trimmed[..14];
        if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(date_part, "%Y%m%d%H%M%S") {
            return Some(naive.and_utc().timestamp());
        }
    }
    None
}

fn extract_xml_tag(block: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    if let Some(start) = block.find(&open) {
        if let Some(gt) = block[start..].find('>') {
            let content_start = start + gt + 1;
            if let Some(end) = block[content_start..].find(&close) {
                return block[content_start..content_start + end]
                    .replace("&amp;", "&")
                    .replace("&lt;", "<")
                    .replace("&gt;", ">")
                    .replace("&quot;", "\"")
                    .trim()
                    .to_string();
            }
        }
    }
    String::new()
}

pub async fn fetch_xmltv_epg(
    client: &reqwest::Client,
    xmltv_url: &str,
) -> Result<HashMap<String, Vec<RawEpgEvent>>, String> {
    let resp = client
        .get(xmltv_url)
        .send()
        .await
        .map_err(|e| format!("Failed to fetch XMLTV EPG: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("XMLTV HTTP {}", resp.status()));
    }
    let body = read_response_text_limited(resp, MAX_PLAYLIST_BYTES)
        .await
        .map_err(|e| format!("Failed to read XMLTV body: {e}"))?;

    let mut map: HashMap<String, Vec<RawEpgEvent>> = HashMap::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut cursor = 0usize;
    let mut idx = 0usize;

    while let Some(rel_start) = body[cursor..].find("<programme ") {
        let prog_start = cursor + rel_start;
        let Some(rel_end) = body[prog_start..].find("</programme>") else {
            break;
        };
        let prog_end = prog_start + rel_end + "</programme>".len();
        let block = &body[prog_start..prog_end];
        cursor = prog_end;

        let header_end = block.find('>').unwrap_or(block.len());
        let header = &block[..header_end];

        let channel_id = extract_attr(header, "channel").unwrap_or_default();
        let start_str = extract_attr(header, "start").unwrap_or_default();
        let stop_str = extract_attr(header, "stop").unwrap_or_default();

        let Some(start_ts) = parse_xmltv_timestamp(&start_str) else {
            continue;
        };
        let Some(end_ts) = parse_xmltv_timestamp(&stop_str) else {
            continue;
        };
        if channel_id.is_empty() || end_ts <= start_ts {
            continue;
        }

        idx += 1;
        let id = format!("{channel_id}_{start_ts}_{idx}");
        if !seen_ids.insert(id.clone()) {
            continue;
        }

        let title = extract_xml_tag(block, "title");
        let description = extract_xml_tag(block, "desc");
        map.entry(channel_id.clone())
            .or_default()
            .push(RawEpgEvent {
                id,
                channel_id,
                title,
                description,
                start_ts,
                end_ts,
            });
    }

    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_m3u_extinf_parsing_and_grouping() {
        let m3u = r#"#EXTM3U
#EXTINF:-1 tvg-id="bbc1.uk" tvg-name="BBC One" tvg-logo="https://img.test/bbc1.png" group-title="UK News" catchup="default" catchup-days="7",BBC One HD
http://stream.test/live/bbc1.ts
#EXTINF:-1 tvg-id="cnn.us" group-title="US News",CNN International
http://stream.test/live/cnn.m3u8
#EXTINF:-1,No Group Channel
http://stream.test/live/other.ts
"#;
        let (cats, channels) = parse_m3u_content(m3u);
        assert_eq!(channels.len(), 3);
        assert_eq!(channels[0].id, "bbc1.uk");
        assert_eq!(channels[0].name, "BBC One HD");
        assert_eq!(channels[0].logo.as_deref(), Some("https://img.test/bbc1.png"));
        assert_eq!(channels[0].category_id, "UK News");
        assert!(channels[0].has_archive);
        assert_eq!(channels[0].archive_duration_hours, Some(168));
        assert_eq!(channels[1].category_id, "US News");
        assert!(!channels[1].has_archive);
        assert_eq!(channels[2].category_id, "Uncategorized");

        assert_eq!(cats[0].id, "*");
        assert_eq!(cats[0].count, Some(3));
        assert_eq!(cats.len(), 4);
    }
}
