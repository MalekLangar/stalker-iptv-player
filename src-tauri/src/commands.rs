use crate::m3u::{authenticate_m3u, fetch_xmltv_epg};
use crate::models::{
    AppSettings, CategoryItem, CategoryPref, ChannelEpgSummary, ChannelItem, ConnectionDiagnostic,
    DiagnosticCheck, EpisodeItem, FavoriteItem, MediaItem, PagedChannelResponse,
    PagedMediaResponse, PersistedStore, PlaybackResolution, PortalDiagnosticsReport,
    PortalProfile, ProviderType, RawEpgEvent, RecordingEntry, SeasonItem, VlcStatus,
    WatchHistoryItem, WatchProgressEntry,
};
use crate::proxy::percent_encode_component;
use crate::stalker::{
    authenticate_portal, build_epg_summary, fetch_all_channels_raw, fetch_live_categories,
    fetch_live_channels_page, fetch_media_categories, fetch_media_list, fetch_season_episodes,
    fetch_series_seasons, fetch_short_epg, normalize_stb_model, resolve_archive_stream_link,
    resolve_episode_stream_link, resolve_stream_link, validate_and_format_mac,
};
use crate::state::{
    ActiveRecordingHandle, ActiveSession, AppState, CachedEpgEntry, CachedLivePage, StreamTarget,
};
use crate::storage::save_store;
use crate::vlc::{
    detect_mpv_executable, detect_vlc_executable, normalize_portal_referer, resolve_vlc_path,
    spawn_mpv_detached, spawn_vlc_detached,
};
use crate::xtream::{
    authenticate_xtream, build_xtream_timeshift_url, fetch_xtream_categories,
    fetch_xtream_live_streams, fetch_xtream_series_list,
    fetch_xtream_series_seasons_and_episodes, fetch_xtream_short_epg, fetch_xtream_vod_streams,
};
use chrono::Utc;
use futures_util::stream::{self, StreamExt};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tauri::State;
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;
use uuid::Uuid;

fn clean_opt_field(val: Option<String>) -> Option<String> {
    val.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

#[tauri::command]
pub async fn get_persisted_state(state: State<'_, Arc<AppState>>) -> Result<PersistedStore, String> {
    let store = state.store.read().await;
    Ok(store.clone())
}

#[tauri::command]
pub async fn save_portal_profile(
    state: State<'_, Arc<AppState>>,
    id: Option<String>,
    name: String,
    provider_type: Option<ProviderType>,
    portal_url: String,
    mac_address: String,
    username: Option<String>,
    password: Option<String>,
    m3u_source: Option<String>,
    xmltv_url: Option<String>,
    epg_offset_minutes: i32,
    stb_model: Option<String>,
    sn: Option<String>,
    device_id: Option<String>,
    device_id2: Option<String>,
    signature: Option<String>,
) -> Result<PortalProfile, String> {
    let ptype = provider_type.unwrap_or(ProviderType::Stalker);
    let clean_username = clean_opt_field(username);
    let clean_password = clean_opt_field(password);
    let clean_m3u = clean_opt_field(m3u_source);
    let clean_xmltv = clean_opt_field(xmltv_url);

    let (final_url, formatted_mac) = match ptype {
        ProviderType::Stalker => {
            if portal_url.trim().is_empty() {
                return Err("Portal URL is required for Stalker/Ministra.".into());
            }
            let mac = validate_and_format_mac(&mac_address).map_err(|e| e.to_string())?;
            (portal_url.trim().to_string(), mac)
        }
        ProviderType::Xtream => {
            if portal_url.trim().is_empty() {
                return Err("Server URL is required for Xtream Codes.".into());
            }
            if clean_username.is_none() || clean_password.is_none() {
                return Err("Username and password are required for Xtream Codes.".into());
            }
            (portal_url.trim().to_string(), String::new())
        }
        ProviderType::M3u => {
            let src = clean_m3u
                .clone()
                .unwrap_or_else(|| portal_url.trim().to_string());
            if src.is_empty() {
                return Err("M3U URL or local file path is required.".into());
            }
            (src, String::new())
        }
    };

    let clamped_offset = epg_offset_minutes.clamp(-720, 720);
    let clean_name = if name.trim().is_empty() {
        final_url.clone()
    } else {
        name.trim().to_string()
    };

    let normalized_model = if ptype == ProviderType::Stalker {
        Some(normalize_stb_model(stb_model.as_deref()))
    } else {
        None
    };
    let clean_sn = clean_opt_field(sn);
    let clean_dev1 = clean_opt_field(device_id);
    let clean_dev2 = clean_opt_field(device_id2);
    let clean_sig = clean_opt_field(signature);

    let mut store = state.store.write().await;
    let profile = if let Some(existing_id) = id {
        if let Some(existing) = store.portals.iter_mut().find(|p| p.id == existing_id) {
            existing.name = clean_name;
            existing.provider_type = ptype;
            existing.portal_url = final_url;
            existing.mac_address = formatted_mac;
            existing.username = clean_username;
            existing.password = clean_password;
            existing.m3u_source = clean_m3u;
            existing.xmltv_url = clean_xmltv;
            existing.epg_offset_minutes = clamped_offset;
            existing.stb_model = normalized_model;
            existing.sn = clean_sn;
            existing.device_id = clean_dev1;
            existing.device_id2 = clean_dev2;
            existing.signature = clean_sig;
            existing.clone()
        } else {
            return Err("Portal profile not found".into());
        }
    } else {
        let created = PortalProfile {
            id: Uuid::new_v4().to_string(),
            name: clean_name,
            provider_type: ptype,
            portal_url: final_url,
            mac_address: formatted_mac,
            username: clean_username,
            password: clean_password,
            m3u_source: clean_m3u,
            xmltv_url: clean_xmltv,
            epg_offset_minutes: clamped_offset,
            stb_model: normalized_model,
            sn: clean_sn,
            device_id: clean_dev1,
            device_id2: clean_dev2,
            signature: clean_sig,
            last_connected_at: None,
            account_info: None,
        };
        store.portals.push(created.clone());
        created
    };

    save_store(&state.store_path, &store)?;
    Ok(profile)
}

#[tauri::command]
pub async fn delete_portal_profile(
    state: State<'_, Arc<AppState>>,
    portal_id: String,
) -> Result<(), String> {
    let mut store = state.store.write().await;
    store.portals.retain(|p| p.id != portal_id);
    if store.active_portal_id.as_deref() == Some(&portal_id) {
        store.active_portal_id = store.portals.first().map(|p| p.id.clone());
    }
    save_store(&state.store_path, &store)
}

#[tauri::command]
pub async fn connect_portal(
    state: State<'_, Arc<AppState>>,
    portal_id: String,
) -> Result<PortalProfile, ConnectionDiagnostic> {
    let portal = {
        let store = state.store.read().await;
        store
            .portals
            .iter()
            .find(|p| p.id == portal_id)
            .cloned()
            .ok_or_else(|| ConnectionDiagnostic {
                category: "network".into(),
                summary: "Portal profile not found in local store.".into(),
                endpoint_url: String::new(),
                http_status: None,
                handshake_raw: None,
                profile_raw: None,
                server_status: None,
                expire_billing_date: None,
                server_msg: None,
            })?
    };

    state.clear_portal_caches().await;

    let (session, account_status) = match portal.provider_type {
        ProviderType::Stalker => authenticate_portal(&state.http_client, &portal).await?,
        ProviderType::Xtream => authenticate_xtream(&state.http_client, &portal).await?,
        ProviderType::M3u => {
            let (sess, acct, cats, channels) = authenticate_m3u(&state.http_client, &portal).await?;
            state.categories_cache.write().await.live = Some(cats.clone());
            *state.m3u_channels_cache.write().await = Some((cats, channels));
            (sess, acct)
        }
    };

    {
        let mut active = state.session.write().await;
        *active = Some(session);
    }

    let mut store = state.store.write().await;
    store.active_portal_id = Some(portal_id.clone());
    let updated = if let Some(p) = store.portals.iter_mut().find(|p| p.id == portal_id) {
        p.last_connected_at = Some(Utc::now().timestamp());
        p.account_info = Some(account_status);
        p.clone()
    } else {
        return Err(ConnectionDiagnostic {
            category: "network".into(),
            summary: "Portal profile vanished during connection.".into(),
            endpoint_url: portal.portal_url,
            http_status: None,
            handshake_raw: None,
            profile_raw: None,
            server_status: None,
            expire_billing_date: None,
            server_msg: None,
        });
    };
    let _ = save_store(&state.store_path, &store);
    Ok(updated)
}

#[tauri::command]
pub async fn update_epg_offset(
    state: State<'_, Arc<AppState>>,
    portal_id: String,
    offset_minutes: i32,
) -> Result<i32, String> {
    let clamped = offset_minutes.clamp(-720, 720);
    let mut store = state.store.write().await;
    let portal = store
        .portals
        .iter_mut()
        .find(|p| p.id == portal_id)
        .ok_or_else(|| "Portal profile not found".to_string())?;
    portal.epg_offset_minutes = clamped;
    save_store(&state.store_path, &store)?;
    Ok(clamped)
}

#[tauri::command]
pub async fn cancel_catalog_requests(
    state: State<'_, Arc<AppState>>,
    section: String,
) -> Result<(), String> {
    state.bump_section_gen(&section);
    Ok(())
}

#[tauri::command]
pub async fn get_live_categories(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<CategoryItem>, String> {
    let session = {
        state
            .session
            .read()
            .await
            .clone()
            .ok_or_else(|| "Not connected to any portal".to_string())?
    };

    if let Some(cached) = state.categories_cache.read().await.live.clone() {
        return Ok(cached);
    }

    let categories = match session.provider_type {
        ProviderType::Stalker => fetch_live_categories(&state.http_client, &session)
            .await
            .map_err(|e| e.to_string())?,
        ProviderType::Xtream => {
            fetch_xtream_categories(&state.http_client, &session, "get_live_categories").await?
        }
        ProviderType::M3u => {
            if let Some((cats, _)) = state.m3u_channels_cache.read().await.as_ref() {
                cats.clone()
            } else {
                vec![CategoryItem {
                    id: "*".to_string(),
                    title: "All".to_string(),
                    count: Some(0),
                }]
            }
        }
    };

    state.categories_cache.write().await.live = Some(categories.clone());
    Ok(categories)
}

fn filter_all_channels_page(
    all: &[ChannelItem],
    cat: &str,
    needle: &str,
    page: usize,
) -> PagedChannelResponse {
    let page_size = 50usize;
    let target_page = page.max(1);
    let offset = (target_page - 1) * page_size;
    let matching: Vec<&ChannelItem> = all
        .iter()
        .filter(|ch| {
            let cat_ok = cat == "*" || ch.category_id == cat;
            if !cat_ok {
                return false;
            }
            needle.is_empty()
                || ch.name.to_lowercase().contains(needle)
                || ch.number.to_lowercase().contains(needle)
        })
        .collect();
    let total_items = matching.len();
    let items = matching
        .into_iter()
        .skip(offset)
        .take(page_size)
        .cloned()
        .collect();

    PagedChannelResponse {
        page: target_page,
        total_items,
        page_size,
        items,
        cancelled: false,
    }
}

#[tauri::command]
pub async fn get_live_channels_page(
    state: State<'_, Arc<AppState>>,
    category_id: String,
    page: usize,
    search: String,
    reset: Option<bool>,
) -> Result<PagedChannelResponse, String> {
    let session = {
        state
            .session
            .read()
            .await
            .clone()
            .ok_or_else(|| "Not connected to any portal".to_string())?
    };

    let cat = if category_id.trim().is_empty() {
        "*"
    } else {
        category_id.trim()
    };
    let search_norm = search.trim().to_string();
    let needle = search_norm.to_lowercase();
    let target_page = page.max(1);

    if reset.unwrap_or(false) {
        state.bump_section_gen("live");
    }

    let mut rx = state.subscribe_section_gen("live");
    let expected_gen = *rx.borrow();

    if session.provider_type == ProviderType::Xtream {
        let cached_opt = state.xtream_live_cache.read().await.clone();
        let all = if let Some(c) = cached_opt {
            c
        } else {
            let fetched = fetch_xtream_live_streams(&state.http_client, &session).await?;
            *state.xtream_live_cache.write().await = Some(fetched.clone());
            fetched
        };
        return Ok(filter_all_channels_page(&all, cat, &needle, target_page));
    }

    if session.provider_type == ProviderType::M3u {
        let guard = state.m3u_channels_cache.read().await;
        let empty = Vec::new();
        let channels = guard.as_ref().map(|(_, ch)| ch).unwrap_or(&empty);
        return Ok(filter_all_channels_page(channels, cat, &needle, target_page));
    }

    if !needle.is_empty() {
        if let Some(all) = state.all_live_channels.read().await.as_ref() {
            return Ok(filter_all_channels_page(all, cat, &needle, target_page));
        }
    }

    let cache_key = (cat.to_string(), search_norm.clone(), target_page);

    if let Some(cached) = state.live_pages_cache.lock().await.get(&cache_key).cloned() {
        return Ok(PagedChannelResponse {
            page: target_page,
            total_items: cached.total_items,
            page_size: cached.page_size,
            items: cached.items,
            cancelled: false,
        });
    }

    let (res, fallback_needed) = tokio::select! {
        fetched = fetch_live_channels_page(&state.http_client, &session, cat, target_page, &search_norm) => {
            fetched.map_err(|e| e.to_string())?
        }
        _ = rx.wait_for(|&g| g != expected_gen) => {
            return Ok(PagedChannelResponse {
                page: target_page,
                total_items: 0,
                page_size: 14,
                items: Vec::new(),
                cancelled: true,
            });
        }
    };

    if *rx.borrow() != expected_gen {
        return Ok(PagedChannelResponse {
            page: target_page,
            total_items: 0,
            page_size: 14,
            items: Vec::new(),
            cancelled: true,
        });
    }

    if !needle.is_empty() && fallback_needed {
        let all_res = tokio::select! {
            fetched_all = fetch_all_channels_raw(&state.http_client, &session) => fetched_all.ok(),
            _ = rx.wait_for(|&g| g != expected_gen) => {
                return Ok(PagedChannelResponse {
                    page: target_page,
                    total_items: 0,
                    page_size: 14,
                    items: Vec::new(),
                    cancelled: true,
                });
            }
        };

        if let Some(all) = all_res {
            if !all.is_empty() {
                let page_out = filter_all_channels_page(&all, cat, &needle, target_page);
                *state.all_live_channels.write().await = Some(all);
                return Ok(page_out);
            }
        }
    }

    {
        let mut cache = state.live_pages_cache.lock().await;
        cache.insert(
            cache_key,
            CachedLivePage {
                total_items: res.total_items,
                page_size: res.page_size,
                items: res.items.clone(),
            },
        );
    }

    Ok(res)
}

async fn get_epg_settings(state: &AppState, portal_id: &str) -> (i32, i64) {
    let store = state.store.read().await;
    let offset = store
        .portals
        .iter()
        .find(|p| p.id == portal_id)
        .map(|p| p.epg_offset_minutes)
        .unwrap_or(0);
    let ttl = (store.settings.auto_refresh_epg_secs as i64).clamp(60, 3600);
    (offset, ttl)
}

async fn fetch_provider_short_epg(
    state: &AppState,
    session: &ActiveSession,
    channel_id: &str,
) -> Result<Vec<RawEpgEvent>, String> {
    match session.provider_type {
        ProviderType::Stalker => fetch_short_epg(&state.http_client, session, channel_id)
            .await
            .map_err(|e| e.to_string()),
        ProviderType::Xtream => {
            fetch_xtream_short_epg(&state.http_client, session, channel_id).await
        }
        ProviderType::M3u => {
            let Some(ref xmltv_url) = session.xmltv_url else {
                return Ok(Vec::new());
            };
            let existing = state.xmltv_epg_cache.read().await.clone();
            let map = if let Some(m) = existing {
                m
            } else {
                let fetched = fetch_xmltv_epg(&state.http_client, xmltv_url)
                    .await
                    .unwrap_or_default();
                *state.xmltv_epg_cache.write().await = Some(fetched.clone());
                fetched
            };
            Ok(map.get(channel_id).cloned().unwrap_or_default())
        }
    }
}

#[tauri::command]
pub async fn get_channel_epg(
    state: State<'_, Arc<AppState>>,
    channel_id: String,
    force_refresh: bool,
) -> Result<ChannelEpgSummary, String> {
    let session = {
        state
            .session
            .read()
            .await
            .clone()
            .ok_or_else(|| "Not connected to any portal".to_string())?
    };

    let (offset_minutes, ttl_secs) = get_epg_settings(&state, &session.portal_id).await;
    let now_ts = Utc::now().timestamp();

    let cached_events = if !force_refresh {
        let mut cache = state.epg_cache.lock().await;
        cache
            .get(&channel_id)
            .filter(|entry| now_ts - entry.fetched_at < ttl_secs)
            .map(|entry| entry.events.clone())
    } else {
        None
    };

    let raw_events = if let Some(events) = cached_events {
        events
    } else {
        let fetched = fetch_provider_short_epg(&state, &session, &channel_id).await?;
        let mut cache = state.epg_cache.lock().await;
        cache.insert(
            channel_id.clone(),
            CachedEpgEntry {
                fetched_at: Utc::now().timestamp(),
                events: fetched.clone(),
            },
        );
        fetched
    };

    Ok(build_epg_summary(&channel_id, &raw_events, offset_minutes))
}

#[tauri::command]
pub async fn get_batch_now_playing(
    state: State<'_, Arc<AppState>>,
    channel_ids: Vec<String>,
) -> Result<HashMap<String, ChannelEpgSummary>, String> {
    let session = match state.session.read().await.clone() {
        Some(s) => s,
        None => return Ok(HashMap::new()),
    };

    let (offset_minutes, ttl_secs) = get_epg_settings(&state, &session.portal_id).await;
    let now_ts = Utc::now().timestamp();

    let mut seen = HashSet::new();
    let bounded_ids: Vec<String> = channel_ids
        .into_iter()
        .filter(|id| !id.is_empty() && seen.insert(id.clone()))
        .take(10)
        .collect();

    let mut out = HashMap::new();
    let mut missing = Vec::new();

    {
        let mut cache = state.epg_cache.lock().await;
        for ch_id in &bounded_ids {
            if let Some(entry) = cache.get(ch_id) {
                if now_ts - entry.fetched_at < ttl_secs {
                    out.insert(
                        ch_id.clone(),
                        build_epg_summary(ch_id, &entry.events, offset_minutes),
                    );
                    continue;
                }
            }
            missing.push(ch_id.clone());
        }
    }

    if !missing.is_empty() {
        let mut fetched_results: Vec<(String, Vec<RawEpgEvent>)> = Vec::with_capacity(missing.len());
        if session.provider_type == ProviderType::M3u {
            for ch_id in missing {
                let events = fetch_provider_short_epg(&state, &session, &ch_id)
                    .await
                    .unwrap_or_default();
                fetched_results.push((ch_id, events));
            }
        } else {
            let client = state.http_client.clone();
            let sess = session.clone();
            fetched_results = stream::iter(missing)
                .map(|ch_id| {
                    let client = client.clone();
                    let sess = sess.clone();
                    async move {
                        let events = match sess.provider_type {
                            ProviderType::Stalker => fetch_short_epg(&client, &sess, &ch_id)
                                .await
                                .unwrap_or_default(),
                            ProviderType::Xtream => fetch_xtream_short_epg(&client, &sess, &ch_id)
                                .await
                                .unwrap_or_default(),
                            ProviderType::M3u => Vec::new(),
                        };
                        (ch_id, events)
                    }
                })
                .buffer_unordered(3)
                .collect()
                .await;
        }

        let ts_now = Utc::now().timestamp();
        let mut cache = state.epg_cache.lock().await;
        for (ch_id, events) in fetched_results {
            out.insert(
                ch_id.clone(),
                build_epg_summary(&ch_id, &events, offset_minutes),
            );
            cache.insert(
                ch_id,
                CachedEpgEntry {
                    fetched_at: ts_now,
                    events,
                },
            );
        }
    }

    Ok(out)
}

#[tauri::command]
pub async fn get_vod_categories(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<CategoryItem>, String> {
    let session = state
        .session
        .read()
        .await
        .clone()
        .ok_or_else(|| "Not connected to any portal".to_string())?;

    if let Some(cached) = state.categories_cache.read().await.vod.clone() {
        return Ok(cached);
    }

    let cats = match session.provider_type {
        ProviderType::Stalker => fetch_media_categories(&state.http_client, &session, "vod")
            .await
            .map_err(|e| e.to_string())?,
        ProviderType::Xtream => {
            fetch_xtream_categories(&state.http_client, &session, "get_vod_categories").await?
        }
        ProviderType::M3u => vec![CategoryItem {
            id: "*".to_string(),
            title: "All".to_string(),
            count: Some(0),
        }],
    };
    state.categories_cache.write().await.vod = Some(cats.clone());
    Ok(cats)
}

fn filter_media_page(
    all: &[MediaItem],
    cat: &str,
    needle: &str,
    page: usize,
) -> PagedMediaResponse {
    let page_size = 50usize;
    let target_page = page.max(1);
    let offset = (target_page - 1) * page_size;
    let needle_lower = needle.to_lowercase();
    let matching: Vec<&MediaItem> = all
        .iter()
        .filter(|item| {
            let cat_ok = cat == "*" || item.category_id == cat;
            if !cat_ok {
                return false;
            }
            needle_lower.is_empty() || item.name.to_lowercase().contains(&needle_lower)
        })
        .collect();
    let total_items = matching.len();
    let items = matching
        .into_iter()
        .skip(offset)
        .take(page_size)
        .cloned()
        .collect();
    PagedMediaResponse {
        page: target_page,
        total_items,
        page_size,
        items,
        cancelled: false,
    }
}

async fn fetch_cached_media_page(
    state: &AppState,
    media_type: &str,
    category_id: String,
    page: usize,
    search: String,
    reset: Option<bool>,
) -> Result<PagedMediaResponse, String> {
    let session = state
        .session
        .read()
        .await
        .clone()
        .ok_or_else(|| "Not connected to any portal".to_string())?;

    let cat = if category_id.trim().is_empty() {
        "*"
    } else {
        category_id.trim()
    };
    let search_norm = search.trim().to_string();
    let target_page = page.max(1);

    if session.provider_type == ProviderType::M3u {
        return Ok(PagedMediaResponse {
            page: target_page,
            total_items: 0,
            page_size: 50,
            items: Vec::new(),
            cancelled: false,
        });
    }

    if session.provider_type == ProviderType::Xtream {
        if media_type == "vod" {
            let cached = state.xtream_vod_cache.read().await.clone();
            let all = if let Some(c) = cached {
                c
            } else {
                let fetched = fetch_xtream_vod_streams(&state.http_client, &session).await?;
                *state.xtream_vod_cache.write().await = Some(fetched.clone());
                fetched
            };
            return Ok(filter_media_page(&all, cat, &search_norm, target_page));
        } else {
            let cached = state.xtream_series_cache.read().await.clone();
            let all = if let Some(c) = cached {
                c
            } else {
                let fetched = fetch_xtream_series_list(&state.http_client, &session).await?;
                *state.xtream_series_cache.write().await = Some(fetched.clone());
                fetched
            };
            return Ok(filter_media_page(&all, cat, &search_norm, target_page));
        }
    }

    if reset.unwrap_or(false) {
        state.bump_section_gen(media_type);
    }

    let mut rx = state.subscribe_section_gen(media_type);
    let expected_gen = *rx.borrow();
    let cache_key = (
        media_type.to_string(),
        cat.to_string(),
        search_norm.clone(),
        target_page,
    );

    if let Some(cached) = state.media_pages_cache.lock().await.get(&cache_key).cloned() {
        return Ok(cached);
    }

    let res = tokio::select! {
        fetched = fetch_media_list(&state.http_client, &session, media_type, cat, target_page, &search_norm) => {
            fetched.map_err(|e| e.to_string())?
        }
        _ = rx.wait_for(|&g| g != expected_gen) => {
            return Ok(PagedMediaResponse {
                page: target_page,
                total_items: 0,
                page_size: 14,
                items: Vec::new(),
                cancelled: true,
            });
        }
    };

    if *rx.borrow() != expected_gen {
        return Ok(PagedMediaResponse {
            page: target_page,
            total_items: 0,
            page_size: 14,
            items: Vec::new(),
            cancelled: true,
        });
    }

    state
        .media_pages_cache
        .lock()
        .await
        .insert(cache_key, res.clone());

    Ok(res)
}

#[tauri::command]
pub async fn get_vod_list(
    state: State<'_, Arc<AppState>>,
    category_id: String,
    page: usize,
    search: String,
    reset: Option<bool>,
) -> Result<PagedMediaResponse, String> {
    fetch_cached_media_page(&state, "vod", category_id, page, search, reset).await
}

#[tauri::command]
pub async fn get_series_categories(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<CategoryItem>, String> {
    let session = state
        .session
        .read()
        .await
        .clone()
        .ok_or_else(|| "Not connected to any portal".to_string())?;

    if let Some(cached) = state.categories_cache.read().await.series.clone() {
        return Ok(cached);
    }

    let cats = match session.provider_type {
        ProviderType::Stalker => fetch_media_categories(&state.http_client, &session, "series")
            .await
            .map_err(|e| e.to_string())?,
        ProviderType::Xtream => {
            fetch_xtream_categories(&state.http_client, &session, "get_series_categories").await?
        }
        ProviderType::M3u => vec![CategoryItem {
            id: "*".to_string(),
            title: "All".to_string(),
            count: Some(0),
        }],
    };
    state.categories_cache.write().await.series = Some(cats.clone());
    Ok(cats)
}

#[tauri::command]
pub async fn get_series_list(
    state: State<'_, Arc<AppState>>,
    category_id: String,
    page: usize,
    search: String,
    reset: Option<bool>,
) -> Result<PagedMediaResponse, String> {
    fetch_cached_media_page(&state, "series", category_id, page, search, reset).await
}

#[tauri::command]
pub async fn get_series_seasons(
    state: State<'_, Arc<AppState>>,
    series_id: String,
) -> Result<Vec<SeasonItem>, String> {
    let session = state
        .session
        .read()
        .await
        .clone()
        .ok_or_else(|| "Not connected to any portal".to_string())?;

    match session.provider_type {
        ProviderType::Stalker => fetch_series_seasons(&state.http_client, &session, &series_id)
            .await
            .map_err(|e| e.to_string()),
        ProviderType::Xtream => {
            let (seasons, _) =
                fetch_xtream_series_seasons_and_episodes(&state.http_client, &session, &series_id)
                    .await?;
            Ok(seasons)
        }
        ProviderType::M3u => Ok(Vec::new()),
    }
}

#[tauri::command]
pub async fn get_season_episodes(
    state: State<'_, Arc<AppState>>,
    series_id: String,
    season: SeasonItem,
) -> Result<Vec<EpisodeItem>, String> {
    get_series_episodes(state, series_id, season).await
}

#[tauri::command]
pub async fn get_series_episodes(
    state: State<'_, Arc<AppState>>,
    series_id: String,
    season: SeasonItem,
) -> Result<Vec<EpisodeItem>, String> {
    let session = state
        .session
        .read()
        .await
        .clone()
        .ok_or_else(|| "Not connected to any portal".to_string())?;

    match session.provider_type {
        ProviderType::Stalker => {
            fetch_season_episodes(&state.http_client, &session, &series_id, &season)
                .await
                .map_err(|e| e.to_string())
        }
        ProviderType::Xtream => {
            let (_, ep_map) =
                fetch_xtream_series_seasons_and_episodes(&state.http_client, &session, &series_id)
                    .await?;
            Ok(ep_map.get(&season.season_number).cloned().unwrap_or_default())
        }
        ProviderType::M3u => Ok(Vec::new()),
    }
}

#[tauri::command]
pub async fn create_episode_link(
    state: State<'_, Arc<AppState>>,
    episode: EpisodeItem,
) -> Result<String, String> {
    let session = state
        .session
        .read()
        .await
        .clone()
        .ok_or_else(|| "Not connected to any portal".to_string())?;

    if session.provider_type != ProviderType::Stalker {
        return Ok(episode.cmd);
    }

    let (direct_url, refreshed_session) =
        resolve_episode_stream_link(&state.http_client, &session, &episode)
            .await
            .map_err(|e| e.to_string())?;

    if let Some(new_sess) = refreshed_session {
        *state.session.write().await = Some(new_sess);
    }

    Ok(direct_url)
}

#[tauri::command]
pub async fn play_episode(
    state: State<'_, Arc<AppState>>,
    episode: EpisodeItem,
    title: String,
    poster: Option<String>,
    force_vlc: Option<bool>,
) -> Result<PlaybackResolution, String> {
    let mut session = state
        .session
        .read()
        .await
        .clone()
        .ok_or_else(|| "Not connected to any portal".to_string())?;

    let direct_url = if session.provider_type != ProviderType::Stalker {
        episode.cmd.clone()
    } else {
        let (url, refreshed_session) =
            resolve_episode_stream_link(&state.http_client, &session, &episode)
                .await
                .map_err(|e| e.to_string())?;

        if let Some(new_sess) = refreshed_session {
            *state.session.write().await = Some(new_sess.clone());
            session = new_sess;
        }
        url
    };

    finalize_playback(
        &state,
        &session,
        "series".to_string(),
        episode.id,
        title,
        poster,
        direct_url,
        force_vlc,
    )
    .await
}

#[tauri::command]
pub async fn resolve_channel_stream_url(
    state: State<'_, Arc<AppState>>,
    media_type: String,
    cmd: String,
    channel_id: Option<String>,
    series_episode: Option<u32>,
) -> Result<String, String> {
    let session = state
        .session
        .read()
        .await
        .clone()
        .ok_or_else(|| "Not connected to any portal".to_string())?;

    if session.provider_type != ProviderType::Stalker {
        return Ok(cmd);
    }

    let (url, refreshed_session) = resolve_stream_link(
        &state.http_client,
        &session,
        &media_type,
        &cmd,
        channel_id.as_deref(),
        series_episode,
    )
    .await
    .map_err(|e| e.to_string())?;

    if let Some(new_sess) = refreshed_session {
        *state.session.write().await = Some(new_sess);
    }

    Ok(url)
}

#[tauri::command]
pub async fn play_media(
    state: State<'_, Arc<AppState>>,
    media_type: String,
    item_id: String,
    title: String,
    poster: Option<String>,
    cmd: String,
    series_episode: Option<u32>,
    force_vlc: Option<bool>,
) -> Result<PlaybackResolution, String> {
    let mut session = state
        .session
        .read()
        .await
        .clone()
        .ok_or_else(|| "Not connected to any portal".to_string())?;

    let direct_url = if session.provider_type != ProviderType::Stalker {
        cmd.clone()
    } else {
        let (url, refreshed_session) = resolve_stream_link(
            &state.http_client,
            &session,
            &media_type,
            &cmd,
            Some(&item_id),
            series_episode,
        )
        .await
        .map_err(|e| e.to_string())?;

        if let Some(new_sess) = refreshed_session {
            *state.session.write().await = Some(new_sess.clone());
            session = new_sess;
        }
        url
    };

    let kind = if series_episode.is_some() {
        "series".to_string()
    } else if media_type == "itv" {
        "live".to_string()
    } else {
        "vod".to_string()
    };

    finalize_playback(
        &state,
        &session,
        kind,
        item_id,
        title,
        poster,
        direct_url,
        force_vlc,
    )
    .await
}

async fn finalize_playback(
    state: &AppState,
    session: &crate::state::ActiveSession,
    kind: String,
    item_id: String,
    title: String,
    poster: Option<String>,
    direct_url: String,
    force_vlc: Option<bool>,
) -> Result<PlaybackResolution, String> {
    let stream_id = Uuid::new_v4().to_string();
    {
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
        reg.insert(
            stream_id.clone(),
            StreamTarget {
                portal_id: session.portal_id.clone(),
                target_url: direct_url.clone(),
                portal_base_host: session.base_host.clone(),
                mac_address: session.mac_address.clone(),
                stb_model: session.stb_model.clone(),
                token: session.token.clone(),
                referer_url: normalize_portal_referer(&session.referer_url),
                created_at: Utc::now().timestamp(),
            },
        );
    }

    let proxy_url = format!(
        "http://127.0.0.1:{}/stream?url={}&portal_id={}&stream_id={}",
        state.proxy_port,
        percent_encode_component(&direct_url),
        percent_encode_component(&session.portal_id),
        percent_encode_component(&stream_id)
    );

    let (target_player, proxy_vlc_streams, custom_vlc_path, saved_resume_secs) = {
        let mut store = state.store.write().await;
        store
            .history
            .retain(|h| !(h.portal_id == session.portal_id && h.item_id == item_id && h.kind == kind));
        store.history.insert(
            0,
            WatchHistoryItem {
                portal_id: session.portal_id.clone(),
                kind: kind.clone(),
                item_id: item_id.clone(),
                title: title.clone(),
                poster,
                watched_at: Utc::now().timestamp(),
            },
        );
        store.history.truncate(50);
        let _ = save_store(&state.store_path, &store);

        let progress_media_type = match kind.as_str() {
            "vod" => Some("vod"),
            "series" => Some("episode"),
            _ => None,
        };
        let saved_resume_secs = progress_media_type.and_then(|mt| {
            store
                .watch_progress
                .iter()
                .find(|w| {
                    w.portal_id == session.portal_id && w.item_id == item_id && w.media_type == mt
                })
                .filter(|w| !w.completed && w.position_secs > 5)
                .map(|w| w.position_secs)
        });

        let target_player = match force_vlc {
            Some(true) => "vlc",
            Some(false) => "built-in",
            None => store.settings.resolved_default_player(),
        };

        (
            target_player,
            store.settings.proxy_vlc_streams,
            store.settings.vlc_custom_path.clone(),
            saved_resume_secs,
        )
    };

    let mut launched_vlc = false;
    let mut vlc_error = None;
    let external_target_url = if proxy_vlc_streams {
        &proxy_url
    } else {
        &direct_url
    };

    if target_player == "vlc" {
        match resolve_vlc_path(custom_vlc_path.as_deref()) {
            Some(bin) => {
                match spawn_vlc_detached(
                    &bin,
                    external_target_url,
                    &session.referer_url,
                    &title,
                    saved_resume_secs,
                ) {
                    Ok(()) => launched_vlc = true,
                    Err(e) => vlc_error = Some(e),
                }
            }
            None => {
                vlc_error = Some(
                    "VLC executable not found. Configure a custom VLC path in Settings.".into(),
                );
            }
        }
    } else if target_player == "mpv" {
        match detect_mpv_executable() {
            Some(bin) => {
                match spawn_mpv_detached(
                    &bin,
                    external_target_url,
                    &session.referer_url,
                    &title,
                    saved_resume_secs,
                ) {
                    Ok(()) => launched_vlc = true,
                    Err(e) => vlc_error = Some(e),
                }
            }
            None => {
                vlc_error = Some(
                    "External mpv executable not found in PATH. Falling back or select Built-in / VLC in Settings.".into(),
                );
            }
        }
    }

    Ok(PlaybackResolution {
        proxy_url,
        direct_url,
        title,
        launched_vlc,
        vlc_error,
        resume_position_secs: saved_resume_secs,
    })
}

#[tauri::command]
pub async fn toggle_favorite(
    state: State<'_, Arc<AppState>>,
    item: FavoriteItem,
) -> Result<Vec<FavoriteItem>, String> {
    let mut store = state.store.write().await;
    if let Some(pos) = store.favorites.iter().position(|f| {
        f.portal_id == item.portal_id && f.kind == item.kind && f.item_id == item.item_id
    }) {
        store.favorites.remove(pos);
    } else {
        store.favorites.insert(0, item);
    }
    save_store(&state.store_path, &store)?;
    Ok(store.favorites.clone())
}

#[tauri::command]
pub async fn update_app_settings(
    state: State<'_, Arc<AppState>>,
    mut settings: AppSettings,
) -> Result<AppSettings, String> {
    let resolved = settings.resolved_default_player().to_string();
    settings.default_player = Some(resolved.clone());
    settings.default_to_vlc = resolved == "vlc";

    let mut store = state.store.write().await;
    store.settings = settings.clone();
    save_store(&state.store_path, &store)?;
    Ok(settings)
}

#[tauri::command]
pub async fn check_vlc_status(state: State<'_, Arc<AppState>>) -> Result<VlcStatus, String> {
    let custom = {
        let store = state.store.read().await;
        store.settings.vlc_custom_path.clone()
    };
    let detected = detect_vlc_executable();
    let active = resolve_vlc_path(custom.as_deref());
    Ok(VlcStatus {
        available: active.is_some(),
        detected_path: detected,
        active_path: active,
    })
}

#[tauri::command]
pub async fn run_portal_diagnostics(
    state: State<'_, Arc<AppState>>,
) -> Result<PortalDiagnosticsReport, String> {
    let session = state
        .session
        .read()
        .await
        .clone()
        .ok_or_else(|| "Not connected to any portal".to_string())?;

    let (portal_name, account_info, custom_vlc) = {
        let store = state.store.read().await;
        let portal = store.portals.iter().find(|p| p.id == session.portal_id);
        (
            portal.map(|p| p.name.clone()).unwrap_or_else(|| "Active Portal".into()),
            portal.and_then(|p| p.account_info.clone()),
            store.settings.vlc_custom_path.clone(),
        )
    };

    let mut checks = Vec::new();
    let overall_latency: Option<u64>;

    // 1. API / Endpoint Latency
    let start = std::time::Instant::now();
    if session.provider_type == ProviderType::M3u
        && !session.api_endpoint.starts_with("http://")
        && !session.api_endpoint.starts_with("https://")
    {
        let exists = std::path::Path::new(&session.api_endpoint).exists();
        let ms = start.elapsed().as_millis() as u64;
        overall_latency = Some(ms);
        checks.push(DiagnosticCheck {
            name: "Local M3U File".into(),
            passed: exists,
            detail: if exists {
                format!("Readable at {}", session.api_endpoint)
            } else {
                format!("File not found: {}", session.api_endpoint)
            },
            latency_ms: Some(ms),
        });
    } else {
        let ping_res = state.http_client.head(&session.api_endpoint).send().await;
        let ms = start.elapsed().as_millis() as u64;
        overall_latency = Some(ms);
        match ping_res {
            Ok(resp) => {
                let code = resp.status().as_u16();
                checks.push(DiagnosticCheck {
                    name: "Portal API Reachability".into(),
                    passed: code < 500,
                    detail: format!("HTTP {code} in {ms} ms"),
                    latency_ms: Some(ms),
                });
            }
            Err(e) => {
                checks.push(DiagnosticCheck {
                    name: "Portal API Reachability".into(),
                    passed: false,
                    detail: format!("Request failed: {e}"),
                    latency_ms: Some(ms),
                });
            }
        }
    }

    // 2. Stream Token / URL Resolution
    let token_start = std::time::Instant::now();
    match session.provider_type {
        ProviderType::Stalker => {
            let has_token = !session.token.is_empty();
            let cat_ok = fetch_live_categories(&state.http_client, &session)
                .await
                .map(|c| !c.is_empty())
                .unwrap_or(false);
            let ms = token_start.elapsed().as_millis() as u64;
            checks.push(DiagnosticCheck {
                name: "Session Token & Catalog".into(),
                passed: has_token && cat_ok,
                detail: if has_token && cat_ok {
                    format!("Bearer token active, categories verified ({ms} ms)")
                } else {
                    "Token missing or catalog probe failed".into()
                },
                latency_ms: Some(ms),
            });
        }
        ProviderType::Xtream => {
            let cat_ok = fetch_xtream_categories(&state.http_client, &session, "get_live_categories")
                .await
                .map(|c| !c.is_empty())
                .unwrap_or(false);
            let ms = token_start.elapsed().as_millis() as u64;
            checks.push(DiagnosticCheck {
                name: "Xtream Auth & Stream API".into(),
                passed: cat_ok,
                detail: if cat_ok {
                    format!("player_api.php verified ({ms} ms)")
                } else {
                    "Xtream API probe failed".into()
                },
                latency_ms: Some(ms),
            });
        }
        ProviderType::M3u => {
            let ch_count = state
                .m3u_channels_cache
                .read()
                .await
                .as_ref()
                .map(|(_, c)| c.len())
                .unwrap_or(0);
            checks.push(DiagnosticCheck {
                name: "Playlist Parse".into(),
                passed: ch_count > 0,
                detail: format!("{ch_count} channels parsed"),
                latency_ms: Some(0),
            });
        }
    }

    // 3. Local 127.0.0.1 Proxy Readiness
    let proxy_addr = format!("127.0.0.1:{}", state.proxy_port);
    let proxy_ok = tokio::net::TcpStream::connect(&proxy_addr).await.is_ok();
    checks.push(DiagnosticCheck {
        name: "Local 127.0.0.1 Stream Relay".into(),
        passed: proxy_ok,
        detail: if proxy_ok {
            format!("Listening on http://{proxy_addr}")
        } else {
            format!("Relay unreachable on {proxy_addr}")
        },
        latency_ms: None,
    });

    // 4. External Player Detection (VLC / mpv)
    let vlc_bin = resolve_vlc_path(custom_vlc.as_deref());
    let mpv_bin = detect_mpv_executable();
    let player_ok = vlc_bin.is_some() || mpv_bin.is_some();
    let mut found = Vec::new();
    if let Some(v) = vlc_bin {
        found.push(format!("VLC ({v})"));
    }
    if let Some(m) = mpv_bin {
        found.push(format!("mpv ({m})"));
    }
    checks.push(DiagnosticCheck {
        name: "External Player (VLC / mpv)".into(),
        passed: player_ok,
        detail: if found.is_empty() {
            "Neither VLC nor mpv detected on system".into()
        } else {
            found.join(" | ")
        },
        latency_ms: None,
    });

    Ok(PortalDiagnosticsReport {
        portal_name,
        provider_type: session.provider_type,
        latency_ms: overall_latency,
        checks,
        account_info,
    })
}

fn sanitize_filename(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "Recording".to_string()
    } else {
        trimmed.chars().take(60).collect()
    }
}

async fn resolve_recordings_dir(state: &AppState) -> PathBuf {
    let custom = state.store.read().await.settings.recordings_dir.clone();
    if let Some(dir) = custom {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    state.default_recordings_dir.clone()
}

#[tauri::command]
pub async fn start_recording(
    state: State<'_, Arc<AppState>>,
    channel_name: String,
    stream_url: String,
    portal_id: String,
) -> Result<RecordingEntry, String> {
    let session_opt = state.session.read().await.clone();

    let direct_url = if stream_url.starts_with("http://") || stream_url.starts_with("https://") {
        stream_url.clone()
    } else if let Some(ref sess) = session_opt {
        if sess.provider_type == ProviderType::Stalker {
            let (url, _) = resolve_stream_link(&state.http_client, sess, "itv", &stream_url, None, None)
                .await
                .map_err(|e| e.to_string())?;
            url
        } else {
            stream_url.clone()
        }
    } else {
        return Err("Not connected to any portal".into());
    };

    let rec_dir = resolve_recordings_dir(&state).await;
    tokio::fs::create_dir_all(&rec_dir)
        .await
        .map_err(|e| format!("Failed to create recordings directory: {e}"))?;

    let now = Utc::now();
    let rec_id = Uuid::new_v4().to_string();
    let file_name = format!(
        "{}_{}.ts",
        sanitize_filename(&channel_name),
        now.format("%Y%m%d_%H%M%S")
    );
    let file_path = rec_dir.join(file_name);

    let (cancel_tx, mut cancel_rx) = watch::channel(false);
    let bytes_written = Arc::new(AtomicU64::new(0));
    let handle = ActiveRecordingHandle {
        id: rec_id.clone(),
        portal_id: portal_id.clone(),
        channel_name: channel_name.clone(),
        file_path: file_path.clone(),
        started_at: now.timestamp(),
        bytes_written: bytes_written.clone(),
        cancel_tx,
    };

    state
        .active_recordings
        .write()
        .await
        .insert(rec_id.clone(), handle);

    // Stream through the local 127.0.0.1 proxy so Stalker headers/redirects work,
    // and write chunks asynchronously via tokio::io::AsyncWriteExt.
    let proxy_rec_url = if direct_url.starts_with("http://127.0.0.1:") {
        direct_url
    } else {
        format!(
            "http://127.0.0.1:{}/stream?url={}&portal_id={}",
            state.proxy_port,
            percent_encode_component(&direct_url),
            percent_encode_component(&portal_id)
        )
    };

    let stream_client = state.stream_client.clone();
    let state_arc = state.inner().clone();
    let rec_id_bg = rec_id.clone();
    let file_path_bg = file_path.clone();

    tokio::spawn(async move {
        let file_res = tokio::fs::File::create(&file_path_bg).await;
        let Ok(file) = file_res else {
            state_arc.active_recordings.write().await.remove(&rec_id_bg);
            return;
        };
        let mut writer = tokio::io::BufWriter::new(file);

        if let Ok(resp) = stream_client.get(&proxy_rec_url).send().await {
            let mut byte_stream = resp.bytes_stream();
            loop {
                tokio::select! {
                    _ = cancel_rx.changed() => {
                        if *cancel_rx.borrow() {
                            break;
                        }
                    }
                    chunk_opt = byte_stream.next() => {
                        let Some(chunk_res) = chunk_opt else { break; };
                        match chunk_res {
                            Ok(chunk) => {
                                if writer.write_all(&chunk).await.is_err() {
                                    break;
                                }
                                bytes_written.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                            }
                            Err(_) => break,
                        }
                    }
                }
            }
        }
        let _ = writer.flush().await;
        let _ = writer.shutdown().await;
    });

    Ok(RecordingEntry {
        id: rec_id,
        portal_id,
        channel_name,
        file_path: file_path.to_string_lossy().to_string(),
        started_at: now.timestamp(),
        ended_at: None,
        duration_secs: 0,
        bytes_written: 0,
        is_recording: true,
    })
}

#[tauri::command]
pub async fn stop_recording(
    state: State<'_, Arc<AppState>>,
    recording_id: String,
) -> Result<RecordingEntry, String> {
    let handle = state
        .active_recordings
        .write()
        .await
        .remove(&recording_id)
        .ok_or_else(|| "Active recording not found".to_string())?;

    let _ = handle.cancel_tx.send(true);
    let ended_at = Utc::now().timestamp();
    let duration_secs = (ended_at - handle.started_at).max(0) as u64;
    let bytes_written = handle.bytes_written.load(Ordering::Relaxed);

    let entry = RecordingEntry {
        id: handle.id,
        portal_id: handle.portal_id,
        channel_name: handle.channel_name,
        file_path: handle.file_path.to_string_lossy().to_string(),
        started_at: handle.started_at,
        ended_at: Some(ended_at),
        duration_secs,
        bytes_written,
        is_recording: false,
    };

    let mut store = state.store.write().await;
    store.recordings.retain(|r| r.id != entry.id);
    store.recordings.insert(0, entry.clone());
    save_store(&state.store_path, &store)?;

    Ok(entry)
}

#[tauri::command]
pub async fn list_recordings(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<RecordingEntry>, String> {
    let now = Utc::now().timestamp();
    let mut out = Vec::new();
    {
        let active = state.active_recordings.read().await;
        for h in active.values() {
            out.push(RecordingEntry {
                id: h.id.clone(),
                portal_id: h.portal_id.clone(),
                channel_name: h.channel_name.clone(),
                file_path: h.file_path.to_string_lossy().to_string(),
                started_at: h.started_at,
                ended_at: None,
                duration_secs: (now - h.started_at).max(0) as u64,
                bytes_written: h.bytes_written.load(Ordering::Relaxed),
                is_recording: true,
            });
        }
    }
    let store = state.store.read().await;
    for r in &store.recordings {
        if !out.iter().any(|a| a.id == r.id) {
            out.push(r.clone());
        }
    }
    Ok(out)
}

#[tauri::command]
pub async fn delete_recording(
    state: State<'_, Arc<AppState>>,
    recording_id: String,
) -> Result<(), String> {
    if let Some(handle) = state.active_recordings.write().await.remove(&recording_id) {
        let _ = handle.cancel_tx.send(true);
        let _ = tokio::fs::remove_file(&handle.file_path).await;
    }

    let mut store = state.store.write().await;
    if let Some(pos) = store.recordings.iter().position(|r| r.id == recording_id) {
        let removed = store.recordings.remove(pos);
        let _ = std::fs::remove_file(&removed.file_path);
        save_store(&state.store_path, &store)?;
    }
    Ok(())
}

#[tauri::command]
pub async fn open_recordings_folder(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    let dir = resolve_recordings_dir(&state).await;
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("Failed to create recordings directory: {e}"))?;

    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("explorer");
        c.arg(&dir);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(&dir);
        c
    };
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(&dir);
        c
    };

    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to open recordings folder: {e}"))
}

#[tauri::command]
pub async fn play_recording(
    state: State<'_, Arc<AppState>>,
    file_path: String,
    title: String,
) -> Result<(), String> {
    let custom = state.store.read().await.settings.vlc_custom_path.clone();
    let vlc_bin = resolve_vlc_path(custom.as_deref())
        .ok_or_else(|| "VLC executable not found. Configure a custom VLC path in Settings.".to_string())?;
    spawn_vlc_detached(&vlc_bin, &file_path, "", &title, None)
}

#[tauri::command]
pub async fn play_local_media(
    state: State<'_, Arc<AppState>>,
    file_path: String,
    title: String,
    force_vlc: Option<bool>,
    resume_secs: Option<u64>,
) -> Result<PlaybackResolution, String> {
    if !std::path::Path::new(&file_path).exists() {
        return Err("Downloaded file no longer exists on disk.".to_string());
    }

    let (target_player, custom_vlc_path) = {
        let store = state.store.read().await;
        let target = match force_vlc {
            Some(true) => "vlc",
            Some(false) => "built-in",
            None => store.settings.resolved_default_player(),
        };
        (target, store.settings.vlc_custom_path.clone())
    };

    let mut launched_vlc = false;
    let mut vlc_error = None;

    if target_player == "vlc" {
        match resolve_vlc_path(custom_vlc_path.as_deref()) {
            Some(bin) => {
                match spawn_vlc_detached(&bin, &file_path, "", &title, resume_secs) {
                    Ok(()) => launched_vlc = true,
                    Err(e) => vlc_error = Some(e),
                }
            }
            None => {
                vlc_error = Some(
                    "VLC executable not found. Configure a custom VLC path in Settings.".into(),
                );
            }
        }
    } else if target_player == "mpv" {
        match detect_mpv_executable() {
            Some(bin) => {
                match crate::vlc::spawn_mpv_detached(&bin, &file_path, "", &title, resume_secs) {
                    Ok(()) => launched_vlc = true,
                    Err(e) => vlc_error = Some(e),
                }
            }
            None => {
                vlc_error = Some("External mpv executable not found in PATH.".into());
            }
        }
    }

    Ok(PlaybackResolution {
        proxy_url: file_path.clone(),
        direct_url: file_path,
        title,
        launched_vlc,
        vlc_error,
        resume_position_secs: resume_secs,
    })
}

#[tauri::command]
pub async fn resolve_catchup_stream(
    state: State<'_, Arc<AppState>>,
    channel_id: String,
    cmd: String,
    start_ts: i64,
    end_ts: i64,
    title: String,
    force_vlc: Option<bool>,
) -> Result<PlaybackResolution, String> {
    let mut session = state
        .session
        .read()
        .await
        .clone()
        .ok_or_else(|| "Not connected to any portal".to_string())?;

    let direct_url = match session.provider_type {
        ProviderType::Stalker => {
            let (url, refreshed) = resolve_archive_stream_link(
                &state.http_client,
                &session,
                &channel_id,
                &cmd,
                start_ts,
                end_ts,
            )
            .await
            .map_err(|e| e.to_string())?;
            if let Some(new_sess) = refreshed {
                *state.session.write().await = Some(new_sess.clone());
                session = new_sess;
            }
            url
        }
        ProviderType::Xtream => {
            let user = session.username.as_deref().unwrap_or("");
            let pass = session.password.as_deref().unwrap_or("");
            let dur_mins = ((end_ts - start_ts).max(60)) / 60;
            build_xtream_timeshift_url(
                &session.base_host,
                user,
                pass,
                dur_mins,
                start_ts,
                &channel_id,
            )
        }
        ProviderType::M3u => cmd.clone(),
    };

    finalize_playback(
        &state,
        &session,
        "live".to_string(),
        channel_id,
        title,
        None,
        direct_url,
        force_vlc,
    )
    .await
}

pub fn hash_pin_with_salt(pin: &str, salt: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(salt.as_bytes());
    hasher.update(b":");
    hasher.update(pin.as_bytes());
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn verify_pin_hash(pin: &str, salt: &str, expected_hash: &str) -> bool {
    hash_pin_with_salt(pin, salt) == expected_hash
}

pub fn apply_category_prefs(
    categories: Vec<CategoryItem>,
    prefs: &[CategoryPref],
    show_hidden: bool,
) -> Vec<CategoryItem> {
    let pref_map: HashMap<&str, &CategoryPref> = prefs
        .iter()
        .map(|p| (p.category_id.as_str(), p))
        .collect();

    let mut indexed: Vec<(usize, usize, CategoryItem)> = categories
        .into_iter()
        .enumerate()
        .filter_map(|(orig_idx, cat)| {
            if cat.id == "*" {
                return Some((0, orig_idx, cat));
            }
            if let Some(pref) = pref_map.get(cat.id.as_str()) {
                if pref.hidden && !show_hidden {
                    return None;
                }
                Some((pref.sort_order.saturating_add(1), orig_idx, cat))
            } else {
                Some((100_000 + orig_idx, orig_idx, cat))
            }
        })
        .collect();

    indexed.sort_by_key(|(order, orig, _)| (*order, *orig));
    indexed.into_iter().map(|(_, _, cat)| cat).collect()
}

#[tauri::command]
pub async fn get_favorites(
    state: State<'_, Arc<AppState>>,
    portal_id: Option<String>,
) -> Result<Vec<FavoriteItem>, String> {
    let store = state.store.read().await;
    Ok(match portal_id {
        Some(pid) => store
            .favorites
            .iter()
            .filter(|f| f.portal_id == pid)
            .cloned()
            .collect(),
        None => store.favorites.clone(),
    })
}

#[tauri::command]
pub async fn get_category_prefs(
    state: State<'_, Arc<AppState>>,
    portal_id: String,
    section: String,
) -> Result<Vec<CategoryPref>, String> {
    let store = state.store.read().await;
    Ok(store
        .category_prefs
        .iter()
        .filter(|p| p.portal_id == portal_id && p.section == section)
        .cloned()
        .collect())
}

#[tauri::command]
pub async fn save_category_prefs(
    state: State<'_, Arc<AppState>>,
    portal_id: String,
    section: String,
    prefs: Vec<CategoryPref>,
) -> Result<Vec<CategoryPref>, String> {
    let mut store = state.store.write().await;
    store
        .category_prefs
        .retain(|p| !(p.portal_id == portal_id && p.section == section));
    store.category_prefs.extend(prefs.clone());
    save_store(&state.store_path, &store)?;
    Ok(prefs)
}

#[tauri::command]
pub async fn has_parental_pin(state: State<'_, Arc<AppState>>) -> Result<bool, String> {
    let store = state.store.read().await;
    Ok(store.parental_pin_hash.is_some() && store.parental_pin_salt.is_some())
}

#[tauri::command]
pub async fn set_parental_pin(
    state: State<'_, Arc<AppState>>,
    pin: String,
) -> Result<(), String> {
    let trimmed = pin.trim();
    if trimmed.len() != 4 || !trimmed.chars().all(|c| c.is_ascii_digit()) {
        return Err("Parental PIN must be exactly 4 digits.".into());
    }
    let salt = Uuid::new_v4().to_string();
    let hash = hash_pin_with_salt(trimmed, &salt);
    let mut store = state.store.write().await;
    store.parental_pin_salt = Some(salt);
    store.parental_pin_hash = Some(hash);
    save_store(&state.store_path, &store)
}

#[tauri::command]
pub async fn verify_parental_pin(
    state: State<'_, Arc<AppState>>,
    pin: String,
) -> Result<bool, String> {
    let store = state.store.read().await;
    match (&store.parental_pin_salt, &store.parental_pin_hash) {
        (Some(salt), Some(hash)) => Ok(verify_pin_hash(pin.trim(), salt, hash)),
        _ => Ok(true),
    }
}

#[tauri::command]
pub async fn clear_parental_pin(
    state: State<'_, Arc<AppState>>,
    pin: String,
) -> Result<bool, String> {
    let mut store = state.store.write().await;
    if let (Some(salt), Some(hash)) = (&store.parental_pin_salt, &store.parental_pin_hash) {
        if !verify_pin_hash(pin.trim(), salt, hash) {
            return Ok(false);
        }
    }
    store.parental_pin_salt = None;
    store.parental_pin_hash = None;
    save_store(&state.store_path, &store)?;
    Ok(true)
}

pub fn is_progress_completed(position_secs: u64, duration_secs: u64) -> bool {
    if duration_secs == 0 {
        return false;
    }
    position_secs >= duration_secs || (position_secs as f64 / duration_secs as f64) >= 0.90
}

fn upsert_progress_in_store(store: &mut PersistedStore, mut entry: WatchProgressEntry) {
    if is_progress_completed(entry.position_secs, entry.duration_secs) {
        entry.completed = true;
    }
    entry.updated_at = Utc::now().timestamp();
    store.watch_progress.retain(|w| {
        !(w.portal_id == entry.portal_id
            && w.item_id == entry.item_id
            && w.media_type == entry.media_type)
    });
    store.watch_progress.insert(0, entry);
    store.watch_progress.truncate(200);
}

#[tauri::command]
pub async fn get_watch_progress(
    state: State<'_, Arc<AppState>>,
    portal_id: String,
) -> Result<Vec<WatchProgressEntry>, String> {
    let store = state.store.read().await;
    Ok(store
        .watch_progress
        .iter()
        .filter(|w| w.portal_id == portal_id)
        .cloned()
        .collect())
}

#[tauri::command]
pub async fn upsert_watch_progress(
    state: State<'_, Arc<AppState>>,
    entry: WatchProgressEntry,
) -> Result<Vec<WatchProgressEntry>, String> {
    let portal_id = entry.portal_id.clone();
    let mut store = state.store.write().await;
    upsert_progress_in_store(&mut store, entry);
    save_store(&state.store_path, &store)?;
    Ok(store
        .watch_progress
        .iter()
        .filter(|w| w.portal_id == portal_id)
        .cloned()
        .collect())
}

#[tauri::command]
pub async fn remove_watch_progress(
    state: State<'_, Arc<AppState>>,
    portal_id: String,
    item_id: String,
    media_type: String,
) -> Result<Vec<WatchProgressEntry>, String> {
    let mut store = state.store.write().await;
    store.watch_progress.retain(|w| {
        !(w.portal_id == portal_id && w.item_id == item_id && w.media_type == media_type)
    });
    save_store(&state.store_path, &store)?;
    Ok(store
        .watch_progress
        .iter()
        .filter(|w| w.portal_id == portal_id)
        .cloned()
        .collect())
}

#[tauri::command]
pub async fn toggle_watched_status(
    state: State<'_, Arc<AppState>>,
    portal_id: String,
    item_id: String,
    media_type: String,
    series_id: Option<String>,
    season_num: Option<u32>,
    episode_num: Option<u32>,
    title: String,
    poster: Option<String>,
    cmd: String,
    completed: bool,
) -> Result<Vec<WatchProgressEntry>, String> {
    let mut store = state.store.write().await;
    if let Some(existing) = store.watch_progress.iter_mut().find(|w| {
        w.portal_id == portal_id && w.item_id == item_id && w.media_type == media_type
    }) {
        existing.completed = completed;
        existing.updated_at = Utc::now().timestamp();
    } else {
        upsert_progress_in_store(
            &mut store,
            WatchProgressEntry {
                portal_id: portal_id.clone(),
                item_id,
                media_type,
                series_id,
                season_id: None,
                season_num,
                episode_num,
                is_episode: None,
                uses_inline_series: None,
                episode_media_type: None,
                title,
                poster,
                cmd,
                position_secs: 0,
                duration_secs: 0,
                completed,
                updated_at: Utc::now().timestamp(),
            },
        );
    }
    save_store(&state.store_path, &store)?;
    Ok(store
        .watch_progress
        .iter()
        .filter(|w| w.portal_id == portal_id)
        .cloned()
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parental_pin_hashing_and_verification() {
        let salt = "random-salt-123";
        let hash = hash_pin_with_salt("4829", salt);
        assert!(verify_pin_hash("4829", salt, &hash));
        assert!(!verify_pin_hash("0000", salt, &hash));
        assert!(!verify_pin_hash("4829", "other-salt", &hash));
    }

    #[test]
    fn test_category_visibility_and_ordering() {
        let cats = vec![
            CategoryItem { id: "*".into(), title: "All".into(), count: None },
            CategoryItem { id: "1".into(), title: "Sports".into(), count: None },
            CategoryItem { id: "2".into(), title: "News".into(), count: None },
            CategoryItem { id: "3".into(), title: "Adult".into(), count: None },
        ];
        let prefs = vec![
            CategoryPref {
                portal_id: "p1".into(),
                section: "live".into(),
                category_id: "2".into(),
                hidden: false,
                sort_order: 0,
                pin_protected: false,
            },
            CategoryPref {
                portal_id: "p1".into(),
                section: "live".into(),
                category_id: "3".into(),
                hidden: true,
                sort_order: 1,
                pin_protected: true,
            },
            CategoryPref {
                portal_id: "p1".into(),
                section: "live".into(),
                category_id: "1".into(),
                hidden: false,
                sort_order: 2,
                pin_protected: false,
            },
        ];

        let visible = apply_category_prefs(cats, &prefs, false);
        let ids: Vec<&str> = visible.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["*", "2", "1"]);
    }

    #[test]
    fn test_continue_watching_completion_and_serialization() {
        assert!(!is_progress_completed(0, 0));
        assert!(!is_progress_completed(400, 1000));
        assert!(is_progress_completed(900, 1000));
        assert!(is_progress_completed(1000, 1000));

        let entry = WatchProgressEntry {
            portal_id: "p1".into(),
            item_id: "ep1".into(),
            media_type: "episode".into(),
            series_id: Some("s1".into()),
            season_id: None,
            season_num: Some(1),
            episode_num: Some(3),
            is_episode: None,
            uses_inline_series: None,
            episode_media_type: None,
            title: "Show S01E03".into(),
            poster: None,
            cmd: "http://example.com/1.mp4".into(),
            position_secs: 920,
            duration_secs: 1000,
            completed: true,
            updated_at: 1700000000,
        };
        let json = serde_json::to_string(&entry).expect("serialize");
        let parsed: WatchProgressEntry = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed.item_id, "ep1");
        assert_eq!(parsed.season_num, Some(1));
        assert_eq!(parsed.episode_num, Some(3));
        assert!(parsed.completed);
    }
}
