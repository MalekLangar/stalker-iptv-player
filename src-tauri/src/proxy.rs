use crate::security::{
    cors_origin_header, ct_eq_str, read_response_text_limited, redact_headers_for_log,
    redact_url_for_log, url_origin, validate_upstream_url, MAX_HLS_MANIFEST_BYTES,
};
use crate::stalker::MAG_USER_AGENT;
use crate::state::{AppState, StreamTarget};
use crate::vlc::normalize_portal_referer;
use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use chrono::Utc;
use futures_util::StreamExt;
use serde::Deserialize;
use std::sync::Arc;
use tokio::net::TcpListener;
use url::Url;

#[derive(Debug, Deserialize)]
pub struct StreamQuery {
    pub url: String,
    pub portal_id: Option<String>,
    pub stream_id: Option<String>,
    pub token: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TokenQuery {
    pub token: Option<String>,
}

fn verify_proxy_token(state: &AppState, provided: Option<&str>) -> bool {
    let Some(tok) = provided.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    ct_eq_str(tok, &state.proxy_auth_token)
}

fn apply_cors_headers(resp_headers: &mut HeaderMap, req_headers: &HeaderMap) {
    if let Some(allowed_origin) = cors_origin_header(req_headers) {
        resp_headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, allowed_origin);
        resp_headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    }
}

pub fn percent_encode_component(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len() * 3);
    for &b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
    out
}

pub async fn start_streaming_proxy(
) -> Result<(u16, tokio::sync::oneshot::Sender<Arc<AppState>>), String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("Failed to bind local streaming proxy: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Failed to inspect proxy port: {e}"))?
        .port();

    let (tx, rx) = tokio::sync::oneshot::channel::<Arc<AppState>>();

    tokio::spawn(async move {
        let Ok(state) = rx.await else {
            return;
        };

        let app = Router::new()
            .route("/stream", get(handle_query_stream).head(handle_query_stream))
            .route(
                "/stream/:stream_id",
                get(handle_primary_stream).head(handle_primary_stream),
            )
            .route(
                "/chunk/:stream_id/:encoded_url",
                get(handle_hls_subresource).head(handle_hls_subresource),
            )
            .with_state(state);

        let _ = axum::serve(listener, app).await;
    });

    Ok((port, tx))
}

async fn handle_query_stream(
    State(state): State<Arc<AppState>>,
    method: Method,
    Query(query): Query<StreamQuery>,
    req_headers: HeaderMap,
) -> Response {
    if !verify_proxy_token(&state, query.token.as_deref()) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }

    let upstream_url = query.url.trim().to_string();
    if upstream_url.is_empty() {
        return (StatusCode::BAD_REQUEST, "Missing upstream stream url").into_response();
    }

    let mut resolved_stream_id = query.stream_id.clone().unwrap_or_default();
    let explicit_portal_id = query
        .portal_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut target = if !resolved_stream_id.is_empty() {
        state
            .stream_registry
            .read()
            .await
            .get(&resolved_stream_id)
            .cloned()
            .filter(|t| explicit_portal_id.map(|pid| pid == t.portal_id).unwrap_or(true))
    } else {
        None
    };

    if target.is_none() {
        let Some(pid) = explicit_portal_id else {
            return (
                StatusCode::BAD_REQUEST,
                "Missing required portal_id or registered stream_id",
            )
                .into_response();
        };
        target = resolve_target_from_state(&state, &upstream_url, pid).await;
    }

    let Some(mut target) = target else {
        return (
            StatusCode::NOT_FOUND,
            "No portal session available for requested portal_id",
        )
            .into_response();
    };
    target.target_url = upstream_url.clone();

    if resolved_stream_id.is_empty() {
        resolved_stream_id = uuid::Uuid::new_v4().to_string();
        let mut reg = state.stream_registry.write().await;
        if reg.len() >= 32 {
            if let Some(oldest_key) = reg
                .iter()
                .min_by_key(|(_, v)| v.created_at)
                .map(|(k, _)| k.clone())
            {
                reg.remove(&oldest_key);
            }
        }
        reg.insert(resolved_stream_id.clone(), target.clone());
    }

    relay_upstream(
        &state,
        method,
        &upstream_url,
        &target,
        &resolved_stream_id,
        &req_headers,
    )
    .await
}

async fn resolve_target_from_state(
    state: &AppState,
    upstream_url: &str,
    portal_id: &str,
) -> Option<StreamTarget> {
    if let Some(session) = state.session.read().await.as_ref() {
        if portal_id == session.portal_id {
            return Some(StreamTarget {
                portal_id: session.portal_id.clone(),
                target_url: upstream_url.to_string(),
                portal_base_host: session.base_host.clone(),
                mac_address: session.mac_address.clone(),
                stb_model: session.stb_model.clone(),
                token: session.token.clone(),
                referer_url: normalize_portal_referer(&session.referer_url),
                allow_insecure_tls: session.allow_insecure_tls,
                created_at: Utc::now().timestamp(),
                item_id: None,
                is_live: false,
            });
        }
    }

    let store = state.store.read().await;
    if let Some(portal) = store.portals.iter().find(|p| p.id == portal_id) {
        return Some(StreamTarget {
            portal_id: portal.id.clone(),
            target_url: upstream_url.to_string(),
            portal_base_host: portal.portal_url.clone(),
            mac_address: portal.mac_address.clone(),
            stb_model: portal
                .stb_model
                .clone()
                .unwrap_or_else(|| "MAG250".to_string()),
            token: String::new(),
            referer_url: normalize_portal_referer(&portal.portal_url),
            allow_insecure_tls: portal.allow_insecure_tls,
            created_at: Utc::now().timestamp(),
            item_id: None,
            is_live: false,
        });
    }

    None
}

async fn handle_primary_stream(
    State(state): State<Arc<AppState>>,
    method: Method,
    Path(stream_id): Path<String>,
    Query(auth): Query<TokenQuery>,
    req_headers: HeaderMap,
) -> Response {
    if !verify_proxy_token(&state, auth.token.as_deref()) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }

    let target = {
        let reg = state.stream_registry.read().await;
        reg.get(&stream_id).cloned()
    };

    let Some(target) = target else {
        return (StatusCode::NOT_FOUND, "Stream session not found").into_response();
    };

    relay_upstream(&state, method, &target.target_url, &target, &stream_id, &req_headers).await
}

async fn handle_hls_subresource(
    State(state): State<Arc<AppState>>,
    method: Method,
    Path((stream_id, encoded_url)): Path<(String, String)>,
    Query(auth): Query<TokenQuery>,
    req_headers: HeaderMap,
) -> Response {
    if !verify_proxy_token(&state, auth.token.as_deref()) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }

    let target = {
        let reg = state.stream_registry.read().await;
        reg.get(&stream_id).cloned()
    };

    let Some(target) = target else {
        return (StatusCode::NOT_FOUND, "Stream session not found").into_response();
    };

    let Some(decoded_url) = b64url_decode(&encoded_url) else {
        return (StatusCode::BAD_REQUEST, "Malformed subresource URL").into_response();
    };

    relay_upstream(&state, method, &decoded_url, &target, &stream_id, &req_headers).await
}

fn host_matches_portal(url_str: &str, portal_base_host: &str) -> bool {
    let Some(req_host) = Url::parse(url_str)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
    else {
        return false;
    };
    let portal_with_scheme = if portal_base_host.starts_with("http://")
        || portal_base_host.starts_with("https://")
    {
        portal_base_host.to_string()
    } else {
        format!("http://{portal_base_host}")
    };
    let Some(portal_host) = Url::parse(&portal_with_scheme)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
    else {
        return true;
    };
    req_host == portal_host
}

fn format_error_chain(err: &dyn std::error::Error) -> String {
    let mut parts = vec![err.to_string()];
    let mut cur = err.source();
    while let Some(src) = cur {
        parts.push(src.to_string());
        cur = src.source();
    }
    parts.join(" -> ")
}

async fn send_upstream_request(
    client: &reqwest::Client,
    method: &Method,
    url: &str,
    target: &StreamTarget,
    req_headers: &HeaderMap,
    full_mag_headers: bool,
    send_cookie: bool,
    send_bearer: bool,
) -> Result<reqwest::Response, reqwest::Error> {
    let req_method = match *method {
        Method::HEAD => reqwest::Method::HEAD,
        _ => reqwest::Method::GET,
    };

    let mut outbound = client
        .request(req_method, url)
        .header(header::USER_AGENT, MAG_USER_AGENT);

    let referer = normalize_portal_referer(&target.referer_url);
    if !referer.is_empty() {
        outbound = outbound.header(header::REFERER, referer);
    }

    if full_mag_headers {
        let model = if target.stb_model.trim().is_empty() {
            "MAG250"
        } else {
            target.stb_model.trim()
        };
        let x_user_agent = format!("Model: {model}; Link: WiFi");
        outbound = outbound
            .header("X-User-Agent", x_user_agent)
            .header(header::ACCEPT, "*/*");

        if send_cookie && !target.mac_address.is_empty() {
            let cookie = format!("mac={}; stb_lang=en; timezone=UTC", target.mac_address);
            outbound = outbound.header(header::COOKIE, cookie);
        }

        if send_bearer && !target.token.is_empty() {
            outbound = outbound.header(header::AUTHORIZATION, format!("Bearer {}", target.token));
        }
    }

    if let Some(range) = req_headers.get(header::RANGE) {
        outbound = outbound.header(header::RANGE, range);
    }

    outbound.send().await
}

async fn send_with_clean_fallback(
    client: &reqwest::Client,
    method: &Method,
    url: &str,
    target: &StreamTarget,
    req_headers: &HeaderMap,
    same_host: bool,
    same_origin: bool,
) -> Result<reqwest::Response, reqwest::Error> {
    let first = send_upstream_request(
        client,
        method,
        url,
        target,
        req_headers,
        true,
        same_origin,
        same_host && same_origin,
    )
    .await;

    let retry_url: Option<String> = match &first {
        Ok(resp) if matches!(resp.status().as_u16(), 400 | 401 | 403) => {
            let final_u = resp.url().to_string();
            #[cfg(debug_assertions)]
            eprintln!(
                "[proxy retry_on_status] url={} status={}; retrying with User-Agent + Referer only",
                redact_url_for_log(&final_u),
                resp.status().as_u16()
            );
            Some(final_u)
        }
        Err(e) if !e.is_builder() => {
            let failed_u = e.url().map(|u| u.to_string()).unwrap_or_else(|| url.to_string());
            #[cfg(debug_assertions)]
            eprintln!(
                "[proxy retry_on_error] url={} error={}; retrying with User-Agent + Referer only",
                redact_url_for_log(&failed_u),
                format_error_chain(e)
            );
            Some(failed_u)
        }
        _ => None,
    };

    if let Some(clean_url) = retry_url {
        return send_upstream_request(
            client,
            method,
            &clean_url,
            target,
            req_headers,
            false,
            false,
            false,
        )
        .await;
    }

    first
}

fn url_looks_like_m3u8(url_str: &str) -> bool {
    if let Ok(parsed) = Url::parse(url_str) {
        parsed.path().to_ascii_lowercase().ends_with(".m3u8")
    } else {
        url_str.to_ascii_lowercase().contains(".m3u8")
    }
}

async fn relay_upstream(
    state: &Arc<AppState>,
    method: Method,
    upstream_url: &str,
    target: &StreamTarget,
    stream_id: &str,
    req_headers: &HeaderMap,
) -> Response {
    let client = state.proxy_client_for(target.allow_insecure_tls);
    let initial_origin = url_origin(upstream_url);
    let mut current_url = upstream_url.to_string();
    let mut active_method = method.clone();
    let mut upstream_resp: Option<reqwest::Response> = None;

    for _hop in 0..10 {
        if let Err(err) = validate_upstream_url(&current_url, &target.portal_base_host).await {
            return (StatusCode::FORBIDDEN, format!("Blocked upstream URL: {err}")).into_response();
        }

        let same_host = host_matches_portal(&current_url, &target.portal_base_host);
        let same_origin = initial_origin.is_some() && url_origin(&current_url) == initial_origin;

        let mut resp = match send_with_clean_fallback(
            client,
            &active_method,
            &current_url,
            target,
            req_headers,
            same_host,
            same_origin,
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                let chain = format_error_chain(&e);
                #[cfg(debug_assertions)]
                eprintln!("[proxy 502] url={} error={chain}", redact_url_for_log(&current_url));
                return (
                    StatusCode::BAD_GATEWAY,
                    format!("Upstream stream connection error: {chain}"),
                )
                    .into_response();
            }
        };

        let code = resp.status().as_u16();
        if active_method == Method::HEAD && matches!(code, 405 | 501) {
            active_method = Method::GET;
            resp = match send_with_clean_fallback(
                client,
                &active_method,
                &current_url,
                target,
                req_headers,
                same_host,
                same_origin,
            )
            .await
            {
                Ok(r) => r,
                Err(e) => {
                    let chain = format_error_chain(&e);
                    #[cfg(debug_assertions)]
                    eprintln!(
                        "[proxy 502] url={} head_fallback_error={chain}",
                        redact_url_for_log(&current_url)
                    );
                    return (
                        StatusCode::BAD_GATEWAY,
                        format!("Upstream stream connection error on HEAD fallback: {chain}"),
                    )
                        .into_response();
                }
            };
        }

        let code = resp.status().as_u16();
        if matches!(code, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = resp.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()) {
                if let Ok(base) = Url::parse(&current_url) {
                    if let Ok(next_url) = base.join(loc.trim()) {
                        #[cfg(debug_assertions)]
                        eprintln!(
                            "[proxy redirect] status={code} from={} to={}",
                            redact_url_for_log(&current_url),
                            redact_url_for_log(next_url.as_str())
                        );
                        if code == 303 && active_method != Method::HEAD {
                            active_method = Method::GET;
                        }
                        current_url = next_url.to_string();
                        continue;
                    }
                }
            }
        }

        upstream_resp = Some(resp);
        break;
    }

    let Some(upstream_resp) = upstream_resp else {
        #[cfg(debug_assertions)]
        eprintln!(
            "[proxy 502] url={} reason=too_many_redirects",
            redact_url_for_log(&current_url)
        );
        return (
            StatusCode::BAD_GATEWAY,
            "Too many redirects resolving upstream stream".to_string(),
        )
            .into_response();
    };

    let status =
        StatusCode::from_u16(upstream_resp.status().as_u16()).unwrap_or(StatusCode::OK);
    let final_url = upstream_resp.url().to_string();
    #[cfg(debug_assertions)]
    eprintln!(
        "[proxy upstream] url={} status={} headers={}",
        redact_url_for_log(&final_url),
        status.as_u16(),
        redact_headers_for_log(upstream_resp.headers())
    );

    let content_type = upstream_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("video/mp2t")
        .to_string();

    let mut resp_headers = HeaderMap::new();
    if let Ok(ct) = HeaderValue::from_str(&content_type) {
        resp_headers.insert(header::CONTENT_TYPE, ct);
    } else {
        resp_headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp2t"));
    }
    if let Some(cl) = upstream_resp.headers().get(header::CONTENT_LENGTH) {
        resp_headers.insert(header::CONTENT_LENGTH, cl.clone());
    }
    if let Some(cr) = upstream_resp.headers().get(header::CONTENT_RANGE) {
        resp_headers.insert(header::CONTENT_RANGE, cr.clone());
    }
    if let Some(ar) = upstream_resp.headers().get(header::ACCEPT_RANGES) {
        resp_headers.insert(header::ACCEPT_RANGES, ar.clone());
    }
    apply_cors_headers(&mut resp_headers, req_headers);

    if method == Method::HEAD {
        let mut response = Response::new(Body::empty());
        *response.status_mut() = status;
        *response.headers_mut() = resp_headers;
        return response;
    }

    let content_length = upstream_resp.content_length();
    let is_hls_manifest = (content_type.to_ascii_lowercase().contains("mpegurl")
        || url_looks_like_m3u8(&final_url)
        || url_looks_like_m3u8(&current_url))
        && content_length
            .map(|len| len <= MAX_HLS_MANIFEST_BYTES as u64)
            .unwrap_or(true);

    if is_hls_manifest {
        let manifest_text = match read_response_text_limited(upstream_resp, MAX_HLS_MANIFEST_BYTES).await {
            Ok(txt) => txt,
            Err(e) => {
                #[cfg(debug_assertions)]
                eprintln!(
                    "[proxy 502] url={} manifest_read_error={e}",
                    redact_url_for_log(&final_url)
                );
                return (
                    StatusCode::BAD_GATEWAY,
                    format!("Failed to read HLS manifest: {e}"),
                )
                    .into_response();
            }
        };

        let rewritten = rewrite_hls_manifest(
            &manifest_text,
            &final_url,
            state.proxy_port,
            &target.portal_id,
            Some(stream_id),
            &state.proxy_auth_token,
        );

        let mut resp = Response::new(Body::from(rewritten));
        *resp.status_mut() = status;
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/vnd.apple.mpegurl"),
        );
        apply_cors_headers(resp.headers_mut(), req_headers);
        return resp;
    }

    // Stream chunks directly through a small bounded channel and close upstream immediately on drop.
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(4);
    let mut byte_stream = upstream_resp.bytes_stream();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = tx.closed() => break,
                chunk_opt = byte_stream.next() => {
                    let Some(chunk_res) = chunk_opt else { break; };
                    let mapped = chunk_res.map_err(std::io::Error::other);
                    if tx.send(mapped).await.is_err() {
                        break;
                    }
                }
            }
        }
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    let body = Body::from_stream(stream);

    let mut response = Response::new(body);
    *response.status_mut() = status;
    *response.headers_mut() = resp_headers;
    response
}

pub fn build_proxied_stream_url(
    proxy_port: u16,
    target_url: &str,
    portal_id: &str,
    stream_id: Option<&str>,
    auth_token: &str,
) -> String {
    let encoded_url = percent_encode_component(target_url);
    let encoded_token = percent_encode_component(auth_token);
    let mut out = format!("http://127.0.0.1:{proxy_port}/stream?url={encoded_url}");
    if !portal_id.is_empty() {
        out.push_str("&portal_id=");
        out.push_str(&percent_encode_component(portal_id));
    }
    if let Some(sid) = stream_id.filter(|s| !s.is_empty()) {
        out.push_str("&stream_id=");
        out.push_str(&percent_encode_component(sid));
    }
    out.push_str("&token=");
    out.push_str(&encoded_token);
    out
}

fn rewrite_hls_manifest(
    manifest: &str,
    base_url_str: &str,
    proxy_port: u16,
    portal_id: &str,
    stream_id: Option<&str>,
    auth_token: &str,
) -> String {
    let Ok(base_url) = Url::parse(base_url_str) else {
        return manifest.to_string();
    };

    let mut out = String::with_capacity(manifest.len() + 256);
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            out.push('\n');
            continue;
        }

        if trimmed.starts_with('#') {
            if let Some(rewritten_tag) =
                rewrite_tag_uri(trimmed, &base_url, proxy_port, portal_id, stream_id, auth_token)
            {
                out.push_str(&rewritten_tag);
            } else {
                out.push_str(trimmed);
            }
            out.push('\n');
            continue;
        }

        if let Ok(resolved) = base_url.join(trimmed) {
            out.push_str(&build_proxied_stream_url(
                proxy_port,
                resolved.as_str(),
                portal_id,
                stream_id,
                auth_token,
            ));
            out.push('\n');
        } else {
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    out
}

fn rewrite_tag_uri(
    tag: &str,
    base_url: &Url,
    proxy_port: u16,
    portal_id: &str,
    stream_id: Option<&str>,
    auth_token: &str,
) -> Option<String> {
    let uri_marker = "URI=\"";
    let start = tag.find(uri_marker)? + uri_marker.len();
    let end = tag[start..].find('"')? + start;
    let raw_uri = &tag[start..end];
    let resolved = base_url.join(raw_uri).ok()?;
    let proxied = build_proxied_stream_url(
        proxy_port,
        resolved.as_str(),
        portal_id,
        stream_id,
        auth_token,
    );
    Some(format!("{}{}{}", &tag[..start], proxied, &tag[end..]))
}

fn b64url_decode(input: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity((input.len() * 3) / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;

    for ch in input.bytes() {
        let val = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'a'..=b'z' => ch - b'a' + 26,
            b'0'..=b'9' => ch - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_host_matches_portal_only_same_host() {
        assert!(host_matches_portal(
            "http://portal.example.com:8080/play/live.php?stream=1",
            "http://portal.example.com"
        ));
        assert!(!host_matches_portal(
            "http://edge-cdn.other.net/live/1.ts",
            "http://portal.example.com"
        ));
    }

    #[test]
    fn test_rewrite_hls_manifest_proxies_segments_and_keys() {
        let manifest = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"keys/enc.key\"\n#EXTINF:6.0,\nseg001.ts\nhttps://cdn.example.com/seg002.ts?token=abc\n";
        let rewritten = rewrite_hls_manifest(
            manifest,
            "http://edge.example.com/hls/live.m3u8",
            45678,
            "portal-1",
            None,
            "deadbeef",
        );
        assert!(rewritten.contains("URI=\"http://127.0.0.1:45678/stream?url=http%3A%2F%2Fedge.example.com%2Fhls%2Fkeys%2Fenc.key&portal_id=portal-1&token=deadbeef\""));
        assert!(rewritten.contains("http://127.0.0.1:45678/stream?url=http%3A%2F%2Fedge.example.com%2Fhls%2Fseg001.ts&portal_id=portal-1&token=deadbeef"));
        assert!(rewritten.contains("http://127.0.0.1:45678/stream?url=https%3A%2F%2Fcdn.example.com%2Fseg002.ts%3Ftoken%3Dabc&portal_id=portal-1&token=deadbeef"));
    }
}
