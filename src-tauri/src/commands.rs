use crate::models::{
    AppSettings, CategoryItem, ChannelEpgSummary, ChannelItem, ConnectionDiagnostic, EpisodeItem,
    FavoriteItem, PagedChannelResponse, PagedMediaResponse, PersistedStore, PlaybackResolution,
    PortalProfile, SeasonItem, VlcStatus, WatchHistoryItem,
};
use crate::proxy::percent_encode_component;
use crate::stalker::{
    authenticate_portal, build_epg_summary, fetch_all_channels_raw, fetch_live_categories,
    fetch_live_channels_page, fetch_media_categories, fetch_media_list, fetch_season_episodes,
    fetch_series_seasons, fetch_short_epg, normalize_stb_model, resolve_episode_stream_link,
    resolve_stream_link, validate_and_format_mac,
};
use crate::state::{AppState, CachedEpgEntry, CachedLivePage, StreamTarget};
use crate::storage::save_store;
use crate::vlc::{
    detect_vlc_executable, normalize_portal_referer, resolve_vlc_path, spawn_vlc_detached,
};
use chrono::Utc;
use futures_util::stream::{self, StreamExt};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tauri::State;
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
    portal_url: String,
    mac_address: String,
    epg_offset_minutes: i32,
    stb_model: Option<String>,
    sn: Option<String>,
    device_id: Option<String>,
    device_id2: Option<String>,
    signature: Option<String>,
) -> Result<PortalProfile, String> {
    let formatted_mac = validate_and_format_mac(&mac_address).map_err(|e| e.to_string())?;
    let clamped_offset = epg_offset_minutes.clamp(-720, 720);
    let clean_name = if name.trim().is_empty() {
        portal_url.trim().to_string()
    } else {
        name.trim().to_string()
    };

    let normalized_model = Some(normalize_stb_model(stb_model.as_deref()));
    let clean_sn = clean_opt_field(sn);
    let clean_dev1 = clean_opt_field(device_id);
    let clean_dev2 = clean_opt_field(device_id2);
    let clean_sig = clean_opt_field(signature);

    let mut store = state.store.write().await;
    let profile = if let Some(existing_id) = id {
        if let Some(existing) = store.portals.iter_mut().find(|p| p.id == existing_id) {
            existing.name = clean_name;
            existing.portal_url = portal_url.trim().to_string();
            existing.mac_address = formatted_mac;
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
            portal_url: portal_url.trim().to_string(),
            mac_address: formatted_mac,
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

    let (session, account_status) = authenticate_portal(&state.http_client, &portal).await?;

    state.clear_portal_caches().await;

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

    let categories = fetch_live_categories(&state.http_client, &session)
        .await
        .map_err(|e| e.to_string())?;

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
        let fetched = fetch_short_epg(&state.http_client, &session, &channel_id)
            .await
            .map_err(|e| e.to_string())?;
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
        let client = state.http_client.clone();
        let sess = session.clone();
        let fetched_results: Vec<(String, Vec<crate::models::RawEpgEvent>)> = stream::iter(missing)
            .map(|ch_id| {
                let client = client.clone();
                let sess = sess.clone();
                async move {
                    let events = fetch_short_epg(&client, &sess, &ch_id)
                        .await
                        .unwrap_or_default();
                    (ch_id, events)
                }
            })
            .buffer_unordered(3)
            .collect()
            .await;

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

    let cats = fetch_media_categories(&state.http_client, &session, "vod")
        .await
        .map_err(|e| e.to_string())?;
    state.categories_cache.write().await.vod = Some(cats.clone());
    Ok(cats)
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

    let cats = fetch_media_categories(&state.http_client, &session, "series")
        .await
        .map_err(|e| e.to_string())?;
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

    fetch_series_seasons(&state.http_client, &session, &series_id)
        .await
        .map_err(|e| e.to_string())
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

    fetch_season_episodes(&state.http_client, &session, &series_id, &season)
        .await
        .map_err(|e| e.to_string())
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

    let (direct_url, refreshed_session) =
        resolve_episode_stream_link(&state.http_client, &session, &episode)
            .await
            .map_err(|e| e.to_string())?;

    if let Some(new_sess) = refreshed_session {
        *state.session.write().await = Some(new_sess.clone());
        session = new_sess;
    }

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

    let (direct_url, refreshed_session) = resolve_stream_link(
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

    let (should_launch_vlc, proxy_vlc_streams, custom_vlc_path) = {
        let mut store = state.store.write().await;
        store
            .history
            .retain(|h| !(h.portal_id == session.portal_id && h.item_id == item_id && h.kind == kind));
        store.history.insert(
            0,
            WatchHistoryItem {
                portal_id: session.portal_id.clone(),
                kind,
                item_id,
                title: title.clone(),
                poster,
                watched_at: Utc::now().timestamp(),
            },
        );
        store.history.truncate(50);
        let _ = save_store(&state.store_path, &store);

        let use_vlc = force_vlc.unwrap_or(store.settings.default_to_vlc);
        (
            use_vlc,
            store.settings.proxy_vlc_streams,
            store.settings.vlc_custom_path.clone(),
        )
    };

    let mut launched_vlc = false;
    let mut vlc_error = None;

    if should_launch_vlc {
        let vlc_target_url = if proxy_vlc_streams {
            &proxy_url
        } else {
            &direct_url
        };
        match resolve_vlc_path(custom_vlc_path.as_deref()) {
            Some(bin) => {
                match spawn_vlc_detached(&bin, vlc_target_url, &session.referer_url, &title) {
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
    }

    Ok(PlaybackResolution {
        proxy_url,
        direct_url,
        title,
        launched_vlc,
        vlc_error,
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
    settings: AppSettings,
) -> Result<AppSettings, String> {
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