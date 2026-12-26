use crate::catalog_db::{
    collapse_channels_to_canonical_sync, enrich_unmerged_channels_sync,
    get_canonical_channel_for_remote_sync, normalize_search_text, pin_canonical_source_sync,
    provider_channel_id_for, ChannelTelemetry, LiveCategoryFilter, ProviderCategoryRow,
    UnifiedCategorySummary, UnmergeSummary,
};
use crate::channel_matcher::{
    list_linked_groups_sync, list_match_candidates_sync, merge_channels_sync,
    resolve_match_candidate_sync, run_channel_matching, unmerge_all_channels_sync,
    unmerge_channel_sync, LinkedGroupDto, MatchCandidateDto, MatchRunSummary, MatcherConfig,
};
use crate::custom_epg::{
    add_epg_source_sync, clear_channel_epg_override_sync, delete_epg_source_sync,
    download_epg_to_temp_file, fetch_batch_custom_epg_events_sync, get_epg_grid_sync,
    get_epg_program_detail_sync, get_epg_source_sync, import_xmltv_from_file,
    list_epg_sources_sync, record_epg_source_error, search_epg_channels_sync,
    set_channel_epg_override_sync, update_epg_source_sync, EpgChannelSearchHit, EpgGridParams,
    EpgGridResponse, EpgImportStats, EpgProgramDetail, EpgSourceDto, EPG_DOWNLOAD_TIMEOUT_SECS,
    MAX_EPG_COMPRESSED_BYTES,
};
use crate::downloads::DownloadManager;
use crate::failover_ranker::{
    load_failover_candidates_for_channel_sync, max_failover_attempts, rank_candidates,
    record_channel_failure_sync, required_switch_delay_ms, FailoverSwitchedPayload,
    FAILOVER_SWITCHED_EVENT,
};
use crate::smart_collections::{
    delete_smart_collection_sync, evaluate_smart_collection_sync, list_smart_collections_sync,
    save_smart_collection_sync, SmartCollection, SmartCollectionChannel,
};
use crate::m3u::{authenticate_m3u, fetch_xmltv_epg};
use crate::models::{
    AppSettings, AudioSettingsDto, CategoryItem, CategoryPref, ChannelAudioPrefs,
    ChannelEpgSummary, ChannelItem, ConnectionDiagnostic, DiagnosticCheck, EpisodeItem,
    FavoriteItem, MediaItem, PagedChannelResponse, PagedMediaResponse, PersistedStore,
    PersistedStoreDto, PlaybackResolution, PortalDiagnosticsReport, PortalProfile,
    PortalProfileDto, ProviderType, RawEpgEvent, RecordingEntry, SeasonItem, VlcStatus,
    WatchHistoryItem, WatchProgressEntry,
};
use crate::mpv::{validate_audio_norm_preset, MpvManager};
use crate::proxy::build_proxied_stream_url;
use crate::secrets::{
    delete_all_portal_secrets, hydrate_portal_secrets, set_portal_secret, SecretField,
};
use crate::security::{
    ct_eq_str, validate_recordings_dir, validate_tracked_local_media_path, validate_vlc_custom_path,
};
use argon2::{
    password_hash::{phc::PasswordHash, PasswordHasher, PasswordVerifier},
    Argon2,
};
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
use tauri::{AppHandle, Emitter, State};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;
use uuid::Uuid;

fn clean_opt_field(val: Option<String>) -> Option<String> {
    val.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

#[tauri::command]
pub async fn get_persisted_state(
    state: State<'_, Arc<AppState>>,
) -> Result<PersistedStoreDto, String> {
    let store = state.store.read().await;
    Ok(PersistedStoreDto::from(&*store))
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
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
    allow_insecure_tls: Option<bool>,
    stb_model: Option<String>,
    sn: Option<String>,
    device_id: Option<String>,
    device_id2: Option<String>,
    signature: Option<String>,
) -> Result<PortalProfileDto, String> {
    let ptype = provider_type.unwrap_or(ProviderType::Stalker);
    let clean_username = clean_opt_field(username);
    let clean_password = clean_opt_field(password);
    let clean_m3u = clean_opt_field(m3u_source);
    let clean_xmltv = clean_opt_field(xmltv_url);
    let insecure_tls = allow_insecure_tls.unwrap_or(false);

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
            if clean_username.is_none() {
                return Err("Username is required for Xtream Codes.".into());
            }
            if id.is_none() && clean_password.is_none() {
                return Err("Password is required for Xtream Codes.".into());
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
    let profile_dto = if let Some(existing_id) = id {
        let Some(existing) = store.portals.iter_mut().find(|p| p.id == existing_id) else {
            return Err("Portal profile not found".into());
        };

        if ptype == ProviderType::Xtream
            && clean_password.is_none()
            && !existing.has_password
            && existing.password.as_deref().map(str::is_empty).unwrap_or(true)
        {
            return Err("Password is required for Xtream Codes.".into());
        }

        // Persist only newly supplied non-empty secrets; blank values preserve existing ones.
        if let Some(ref val) = clean_password {
            set_portal_secret(&existing.id, SecretField::Password, val)?;
            existing.password = None;
            existing.has_password = true;
        }
        if let Some(ref val) = clean_sn {
            set_portal_secret(&existing.id, SecretField::Sn, val)?;
            existing.sn = None;
            existing.has_sn = true;
        }
        if let Some(ref val) = clean_dev1 {
            set_portal_secret(&existing.id, SecretField::DeviceId, val)?;
            existing.device_id = None;
            existing.has_device_id = true;
        }
        if let Some(ref val) = clean_dev2 {
            set_portal_secret(&existing.id, SecretField::DeviceId2, val)?;
            existing.device_id2 = None;
            existing.has_device_id2 = true;
        }
        if let Some(ref val) = clean_sig {
            set_portal_secret(&existing.id, SecretField::Signature, val)?;
            existing.signature = None;
            existing.has_signature = true;
        }

        existing.name = clean_name;
        existing.provider_type = ptype;
        existing.portal_url = final_url;
        existing.mac_address = formatted_mac;
        existing.username = clean_username;
        existing.m3u_source = clean_m3u;
        existing.xmltv_url = clean_xmltv;
        existing.epg_offset_minutes = clamped_offset;
        existing.allow_insecure_tls = insecure_tls;
        existing.stb_model = normalized_model;
        PortalProfileDto::from(&*existing)
    } else {
        let new_id = Uuid::new_v4().to_string();
        let mut has_password = false;
        let mut has_sn = false;
        let mut has_device_id = false;
        let mut has_device_id2 = false;
        let mut has_signature = false;

        if let Some(ref val) = clean_password {
            set_portal_secret(&new_id, SecretField::Password, val)?;
            has_password = true;
        }
        if let Some(ref val) = clean_sn {
            set_portal_secret(&new_id, SecretField::Sn, val)?;
            has_sn = true;
        }
        if let Some(ref val) = clean_dev1 {
            set_portal_secret(&new_id, SecretField::DeviceId, val)?;
            has_device_id = true;
        }
        if let Some(ref val) = clean_dev2 {
            set_portal_secret(&new_id, SecretField::DeviceId2, val)?;
            has_device_id2 = true;
        }
        if let Some(ref val) = clean_sig {
            set_portal_secret(&new_id, SecretField::Signature, val)?;
            has_signature = true;
        }

        let created = PortalProfile {
            id: new_id,
            name: clean_name,
            provider_type: ptype,
            portal_url: final_url,
            mac_address: formatted_mac,
            username: clean_username,
            password: None,
            has_password,
            m3u_source: clean_m3u,
            xmltv_url: clean_xmltv,
            epg_offset_minutes: clamped_offset,
            allow_insecure_tls: insecure_tls,
            stb_model: normalized_model,
            sn: None,
            has_sn,
            device_id: None,
            has_device_id,
            device_id2: None,
            has_device_id2,
            signature: None,
            has_signature,
            last_connected_at: None,
            account_info: None,
        };
        let dto = PortalProfileDto::from(&created);
        store.portals.push(created);
        dto
    };

    save_store(&state.store_path, &store)?;
    Ok(profile_dto)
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
    save_store(&state.store_path, &store)?;
    delete_all_portal_secrets(&portal_id);
    Ok(())
}

#[tauri::command]
pub async fn connect_portal(
    state: State<'_, Arc<AppState>>,
    portal_id: String,
) -> Result<PortalProfileDto, ConnectionDiagnostic> {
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

    let hydrated_portal = hydrate_portal_secrets(&portal);
    let api_client = state.http_client_for(hydrated_portal.allow_insecure_tls);

    state.clear_portal_caches().await;

    let (session, account_status) = match hydrated_portal.provider_type {
        ProviderType::Stalker => authenticate_portal(api_client, &hydrated_portal).await?,
        ProviderType::Xtream => authenticate_xtream(api_client, &hydrated_portal).await?,
        ProviderType::M3u => {
            let (sess, acct, cats, channels) =
                authenticate_m3u(api_client, &hydrated_portal).await?;
            state.categories_cache.write().await.live = Some(cats.clone());
            *state.m3u_channels_cache.write().await = Some((cats.clone(), channels.clone()));
            let db = state.catalog_db.clone();
            let pid = hydrated_portal.id.clone();
            let pname = hydrated_portal.name.clone();
            let ptype = hydrated_portal.provider_type;
            let (merge_enabled, cat_unify_enabled) = {
                let s = state.store.read().await;
                (
                    s.settings.channel_merging_enabled,
                    s.settings.category_unification_enabled,
                )
            };
            tauri::async_runtime::spawn(async move {
                if db.upsert_provider(pid.clone(), pname, ptype, pid.clone()).await.is_ok() {
                    let cat_map: HashMap<String, String> =
                        cats.into_iter().map(|c| (c.id, c.title)).collect();
                    let pairs: Vec<(ChannelItem, String)> = channels
                        .into_iter()
                        .map(|ch| {
                            let group = cat_map
                                .get(&ch.category_id)
                                .cloned()
                                .unwrap_or_else(|| ch.category_id.clone());
                            (ch, group)
                        })
                        .collect();
                    if db
                        .upsert_live_channels_with_options(
                            pid,
                            pairs,
                            merge_enabled,
                            cat_unify_enabled,
                        )
                        .await
                        .is_ok()
                        && merge_enabled
                    {
                        let _ = run_channel_matching(&db, MatcherConfig::default()).await;
                    }
                }
            });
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
        PortalProfileDto::from(&*p)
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
    {
        let db = state.catalog_db.clone();
        let pid = updated.id.clone();
        let pname = updated.name.clone();
        let ptype = updated.provider_type;
        tauri::async_runtime::spawn(async move {
            // Store only an opaque account_ref (profile UUID), never passwords/tokens/MACs.
            let _ = db.upsert_provider(pid.clone(), pname, ptype, pid).await;
        });
    }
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

async fn sync_category_items_to_db(
    state: &AppState,
    provider_id: &str,
    scope: &str,
    categories: &[CategoryItem],
) {
    let enabled = state.store.read().await.settings.category_unification_enabled;
    if !enabled {
        return;
    }
    let raw_groups: Vec<String> = categories
        .iter()
        .filter(|c| c.id != "*" && !c.title.trim().is_empty())
        .map(|c| c.title.clone())
        .collect();
    if raw_groups.is_empty() {
        return;
    }
    let _ = state
        .catalog_db
        .sync_provider_categories(provider_id.to_string(), scope.to_string(), raw_groups)
        .await;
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

    let api_client = state.http_client_for(session.allow_insecure_tls);
    let categories = match session.provider_type {
        ProviderType::Stalker => fetch_live_categories(api_client, &session)
            .await
            .map_err(|e| e.to_string())?,
        ProviderType::Xtream => {
            fetch_xtream_categories(api_client, &session, "get_live_categories").await?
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

    sync_category_items_to_db(&state, &session.portal_id, "live", &categories).await;
    state.categories_cache.write().await.live = Some(categories.clone());
    Ok(categories)
}

fn filter_all_channels_matching(
    all: &[ChannelItem],
    cat: &str,
    needle: &str,
) -> Vec<ChannelItem> {
    let norm_query = normalize_search_text(needle);
    let tokens: Vec<&str> = norm_query.split_whitespace().collect();
    all.iter()
        .filter(|ch| {
            let cat_ok = cat == "*" || ch.category_id == cat;
            if !cat_ok {
                return false;
            }
            if tokens.is_empty() {
                return true;
            }
            let combined = normalize_search_text(&format!("{} {}", ch.name, ch.number));
            tokens.iter().all(|tok| combined.contains(tok))
        })
        .cloned()
        .collect()
}

fn paginate_channels(
    items: Vec<ChannelItem>,
    page: usize,
) -> PagedChannelResponse {
    let page_size = 50usize;
    let target_page = page.max(1);
    let offset = (target_page - 1) * page_size;
    let total_items = items.len();
    let page_items = items.into_iter().skip(offset).take(page_size).collect();
    PagedChannelResponse {
        page: target_page,
        total_items,
        page_size,
        items: page_items,
        cancelled: false,
    }
}

async fn grouping_flags(state: &AppState) -> (bool, bool) {
    let s = state.store.read().await;
    (
        s.settings.channel_merging_enabled,
        s.settings.category_unification_enabled,
    )
}

async fn collapse_and_paginate_channels(
    state: &AppState,
    provider_id: &str,
    matching: Vec<ChannelItem>,
    page: usize,
) -> PagedChannelResponse {
    let merge_enabled = state.store.read().await.settings.channel_merging_enabled;
    let page_size = 50usize;
    let target_page = page.max(1);
    let pid = provider_id.to_string();

    if !merge_enabled {
        // Unmerged mode is strictly 1:1 with `matching`, so paginate BEFORE SQLite telemetry lookup.
        let total_items = matching.len();
        let offset = (target_page - 1) * page_size;
        let slice: Vec<ChannelItem> = matching.into_iter().skip(offset).take(page_size).collect();
        let fallback = slice.clone();
        let items = state
            .catalog_db
            .with_conn(move |conn| enrich_unmerged_channels_sync(conn, &pid, &slice))
            .await
            .unwrap_or(fallback);
        return PagedChannelResponse {
            page: target_page,
            total_items,
            page_size,
            items,
            cancelled: false,
        };
    }

    let fallback = matching.clone();
    let processed = state
        .catalog_db
        .with_conn(move |conn| collapse_channels_to_canonical_sync(conn, &pid, &matching))
        .await
        .unwrap_or(fallback);
    paginate_channels(processed, target_page)
}

async fn sync_and_collapse_page_items(
    state: &AppState,
    provider_id: &str,
    items: Vec<ChannelItem>,
) -> Vec<ChannelItem> {
    if items.is_empty() {
        return items;
    }
    let (merge_enabled, cat_unify_enabled) = grouping_flags(state).await;
    let cats_opt = state.categories_cache.read().await.live.clone();
    let cat_map: HashMap<String, String> = cats_opt
        .unwrap_or_default()
        .into_iter()
        .map(|c| (c.id, c.title))
        .collect();
    let pairs: Vec<(ChannelItem, String)> = items
        .iter()
        .cloned()
        .map(|ch| {
            let group = cat_map
                .get(&ch.category_id)
                .cloned()
                .unwrap_or_else(|| ch.category_id.clone());
            (ch, group)
        })
        .collect();
    let pid = provider_id.to_string();
    let pid_collapse = pid.clone();
    let fallback = items.clone();
    let _ = state
        .catalog_db
        .upsert_live_channels_with_options(pid, pairs, merge_enabled, cat_unify_enabled)
        .await;
    if merge_enabled {
        let db_bg = state.catalog_db.clone();
        tauri::async_runtime::spawn(async move {
            let _ = run_channel_matching(&db_bg, MatcherConfig::default()).await;
        });
    }
    state
        .catalog_db
        .with_conn(move |conn| {
            if merge_enabled {
                collapse_channels_to_canonical_sync(conn, &pid_collapse, &items)
            } else {
                enrich_unmerged_channels_sync(conn, &pid_collapse, &items)
            }
        })
        .await
        .unwrap_or(fallback)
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

    // Local SQLite catalog search: fast, accent/delimiter-normalized, provider-scoped,
    // feed-name-aware, and paginated strictly before feed enrichment.
    if !needle.is_empty() {
        let synced_count = state
            .catalog_db
            .count_active_live_channels(session.portal_id.clone())
            .await
            .unwrap_or(0);
        if synced_count > 0 {
            let merge_enabled = state.store.read().await.settings.channel_merging_enabled;
            let cat_filter = if cat == "*" {
                LiveCategoryFilter::All
            } else {
                let cats_opt = state.categories_cache.read().await.live.clone();
                let group_title = cats_opt
                    .and_then(|cats| cats.into_iter().find(|c| c.id == cat).map(|c| c.title))
                    .unwrap_or_else(|| cat.to_string());
                LiveCategoryFilter::ProviderGroup(group_title)
            };
            let res = state
                .catalog_db
                .search_live_channels(
                    session.portal_id.clone(),
                    search_norm.clone(),
                    cat_filter,
                    merge_enabled,
                    target_page,
                    50,
                )
                .await?;
            if *rx.borrow() != expected_gen {
                return Ok(PagedChannelResponse {
                    page: target_page,
                    total_items: 0,
                    page_size: 50,
                    items: Vec::new(),
                    cancelled: true,
                });
            }
            return Ok(res);
        }
    }

    if session.provider_type == ProviderType::Xtream {
        let cached_opt = state.xtream_live_cache.read().await.clone();
        let all = if let Some(c) = cached_opt {
            c
        } else {
            let fetched = fetch_xtream_live_streams(
                state.http_client_for(session.allow_insecure_tls),
                &session,
            )
            .await?;
            *state.xtream_live_cache.write().await = Some(fetched.clone());
            let db = state.catalog_db.clone();
            let pid = session.portal_id.clone();
            let cats_opt = state.categories_cache.read().await.live.clone();
            let cat_map: HashMap<String, String> = cats_opt
                .unwrap_or_default()
                .into_iter()
                .map(|c| (c.id, c.title))
                .collect();
            let pairs: Vec<(ChannelItem, String)> = fetched
                .iter()
                .cloned()
                .map(|ch| {
                    let group = cat_map
                        .get(&ch.category_id)
                        .cloned()
                        .unwrap_or_else(|| ch.category_id.clone());
                    (ch, group)
                })
                .collect();
            let (merge_enabled, cat_unify_enabled) = grouping_flags(&state).await;
            let _ = db
                .upsert_live_channels_with_options(pid, pairs, merge_enabled, cat_unify_enabled)
                .await;
            if merge_enabled {
                let db_bg = db.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = run_channel_matching(&db_bg, MatcherConfig::default()).await;
                });
            }
            fetched
        };
        let matching = filter_all_channels_matching(&all, cat, &needle);
        return Ok(collapse_and_paginate_channels(&state, &session.portal_id, matching, target_page).await);
    }

    if session.provider_type == ProviderType::M3u {
        let matching = {
            let guard = state.m3u_channels_cache.read().await;
            let empty = Vec::new();
            let channels = guard.as_ref().map(|(_, ch)| ch).unwrap_or(&empty);
            filter_all_channels_matching(channels, cat, &needle)
        };
        return Ok(collapse_and_paginate_channels(&state, &session.portal_id, matching, target_page).await);
    }

    if !needle.is_empty() {
        let matching_opt = state
            .all_live_channels
            .read()
            .await
            .as_ref()
            .map(|all| filter_all_channels_matching(all, cat, &needle));
        if let Some(matching) = matching_opt {
            return Ok(collapse_and_paginate_channels(&state, &session.portal_id, matching, target_page).await);
        }
    }

    let cache_key = (cat.to_string(), search_norm.clone(), target_page);

    if let Some(cached) = state.live_pages_cache.lock().await.get(&cache_key).cloned() {
        let collapsed = sync_and_collapse_page_items(&state, &session.portal_id, cached.items).await;
        return Ok(PagedChannelResponse {
            page: target_page,
            total_items: cached.total_items,
            page_size: cached.page_size,
            items: collapsed,
            cancelled: false,
        });
    }

    let api_client = state.http_client_for(session.allow_insecure_tls);
    let (res, fallback_needed) = tokio::select! {
        fetched = fetch_live_channels_page(api_client, &session, cat, target_page, &search_norm) => {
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
            fetched_all = fetch_all_channels_raw(api_client, &session) => fetched_all.ok(),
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
                let cats_opt = state.categories_cache.read().await.live.clone();
                let cat_map: HashMap<String, String> = cats_opt
                    .unwrap_or_default()
                    .into_iter()
                    .map(|c| (c.id, c.title))
                    .collect();
                let pairs: Vec<(ChannelItem, String)> = all
                    .iter()
                    .cloned()
                    .map(|ch| {
                        let group = cat_map
                            .get(&ch.category_id)
                            .cloned()
                            .unwrap_or_else(|| ch.category_id.clone());
                        (ch, group)
                    })
                    .collect();
                let (merge_enabled, cat_unify_enabled) = grouping_flags(&state).await;
                let _ = state
                    .catalog_db
                    .upsert_live_channels_with_options(
                        session.portal_id.clone(),
                        pairs,
                        merge_enabled,
                        cat_unify_enabled,
                    )
                    .await;
                let matching = filter_all_channels_matching(&all, cat, &needle);
                let page_out = collapse_and_paginate_channels(&state, &session.portal_id, matching, target_page).await;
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

    let collapsed_items = sync_and_collapse_page_items(&state, &session.portal_id, res.items).await;
    Ok(PagedChannelResponse {
        page: res.page,
        total_items: res.total_items,
        page_size: res.page_size,
        items: collapsed_items,
        cancelled: false,
    })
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
    let api_client = state.http_client_for(session.allow_insecure_tls);
    match session.provider_type {
        ProviderType::Stalker => fetch_short_epg(api_client, session, channel_id)
            .await
            .map_err(|e| e.to_string()),
        ProviderType::Xtream => {
            fetch_xtream_short_epg(api_client, session, channel_id).await
        }
        ProviderType::M3u => {
            let Some(ref xmltv_url) = session.xmltv_url else {
                return Ok(Vec::new());
            };
            let existing = state.xmltv_epg_cache.read().await.clone();
            let map = if let Some(m) = existing {
                m
            } else {
                let fetched = fetch_xmltv_epg(api_client, xmltv_url)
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
    let merge_enabled = state.store.read().await.settings.channel_merging_enabled;
    let now_ts = Utc::now().timestamp();

    // Check Custom EPG first (4-tier priority: manual -> auto_id -> auto_name -> portal fallback).
    {
        let pid = session.portal_id.clone();
        let ch_req = vec![channel_id.clone()];
        if let Ok(mut custom_map) = state
            .catalog_db
            .with_conn(move |conn| {
                fetch_batch_custom_epg_events_sync(conn, &pid, &ch_req, merge_enabled, now_ts)
            })
            .await
        {
            if let Some(custom_events) = custom_map.remove(&channel_id) {
                return Ok(build_epg_summary(&channel_id, &custom_events, 0));
            }
        }
    }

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
    let merge_enabled = state.store.read().await.settings.channel_merging_enabled;
    let now_ts = Utc::now().timestamp();

    let mut seen = HashSet::new();
    let bounded_ids: Vec<String> = channel_ids
        .into_iter()
        .filter(|id| !id.is_empty() && seen.insert(id.clone()))
        .take(10)
        .collect();

    let mut out = HashMap::new();
    let mut missing = Vec::new();

    // Batch-resolve Custom EPG in one blocking SQLite call; unresolved channels fall back below.
    let custom_hits = {
        let pid = session.portal_id.clone();
        let req_ids = bounded_ids.clone();
        state
            .catalog_db
            .with_conn(move |conn| {
                fetch_batch_custom_epg_events_sync(conn, &pid, &req_ids, merge_enabled, now_ts)
            })
            .await
            .unwrap_or_default()
    };

    {
        let mut cache = state.epg_cache.lock().await;
        for ch_id in &bounded_ids {
            if let Some(custom_events) = custom_hits.get(ch_id) {
                out.insert(ch_id.clone(), build_epg_summary(ch_id, custom_events, 0));
                continue;
            }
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
            let client = state.http_client_for(session.allow_insecure_tls).clone();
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

    let api_client = state.http_client_for(session.allow_insecure_tls);
    let cats = match session.provider_type {
        ProviderType::Stalker => fetch_media_categories(api_client, &session, "vod")
            .await
            .map_err(|e| e.to_string())?,
        ProviderType::Xtream => {
            fetch_xtream_categories(api_client, &session, "get_vod_categories").await?
        }
        ProviderType::M3u => vec![CategoryItem {
            id: "*".to_string(),
            title: "All".to_string(),
            count: Some(0),
        }],
    };
    sync_category_items_to_db(&state, &session.portal_id, "vod", &cats).await;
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
                let fetched = fetch_xtream_vod_streams(
                    state.http_client_for(session.allow_insecure_tls),
                    &session,
                )
                .await?;
                *state.xtream_vod_cache.write().await = Some(fetched.clone());
                fetched
            };
            return Ok(filter_media_page(&all, cat, &search_norm, target_page));
        } else {
            let cached = state.xtream_series_cache.read().await.clone();
            let all = if let Some(c) = cached {
                c
            } else {
                let fetched = fetch_xtream_series_list(
                    state.http_client_for(session.allow_insecure_tls),
                    &session,
                )
                .await?;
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

    let api_client = state.http_client_for(session.allow_insecure_tls);
    let res = tokio::select! {
        fetched = fetch_media_list(api_client, &session, media_type, cat, target_page, &search_norm) => {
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

    let api_client = state.http_client_for(session.allow_insecure_tls);
    let cats = match session.provider_type {
        ProviderType::Stalker => fetch_media_categories(api_client, &session, "series")
            .await
            .map_err(|e| e.to_string())?,
        ProviderType::Xtream => {
            fetch_xtream_categories(api_client, &session, "get_series_categories").await?
        }
        ProviderType::M3u => vec![CategoryItem {
            id: "*".to_string(),
            title: "All".to_string(),
            count: Some(0),
        }],
    };
    sync_category_items_to_db(&state, &session.portal_id, "series", &cats).await;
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

    let api_client = state.http_client_for(session.allow_insecure_tls);
    match session.provider_type {
        ProviderType::Stalker => fetch_series_seasons(api_client, &session, &series_id)
            .await
            .map_err(|e| e.to_string()),
        ProviderType::Xtream => {
            let (seasons, _) =
                fetch_xtream_series_seasons_and_episodes(api_client, &session, &series_id)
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

    let api_client = state.http_client_for(session.allow_insecure_tls);
    match session.provider_type {
        ProviderType::Stalker => {
            fetch_season_episodes(api_client, &session, &series_id, &season)
                .await
                .map_err(|e| e.to_string())
        }
        ProviderType::Xtream => {
            let (_, ep_map) =
                fetch_xtream_series_seasons_and_episodes(api_client, &session, &series_id)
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

    let api_client = state.http_client_for(session.allow_insecure_tls);
    let (direct_url, refreshed_session) =
        resolve_episode_stream_link(api_client, &session, &episode)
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
        let api_client = state.http_client_for(session.allow_insecure_tls);
        let (url, refreshed_session) =
            resolve_episode_stream_link(api_client, &session, &episode)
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
        state.http_client_for(session.allow_insecure_tls),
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
            state.http_client_for(session.allow_insecure_tls),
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
                allow_insecure_tls: session.allow_insecure_tls,
                created_at: Utc::now().timestamp(),
                item_id: Some(item_id.clone()),
                is_live: kind == "live",
            },
        );
    }

    let proxy_url = build_proxied_stream_url(
        state.proxy_port,
        &direct_url,
        &session.portal_id,
        Some(&stream_id),
        &state.proxy_auth_token,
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
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    mpv: State<'_, Arc<MpvManager>>,
    mut settings: AppSettings,
) -> Result<AppSettings, String> {
    if let Some(ref raw_vlc) = settings.vlc_custom_path {
        let trimmed = raw_vlc.trim();
        if trimmed.is_empty() {
            settings.vlc_custom_path = None;
        } else {
            let canon = validate_vlc_custom_path(trimmed)?;
            settings.vlc_custom_path = Some(canon.to_string_lossy().to_string());
        }
    }

    if let Some(ref raw_rec_dir) = settings.recordings_dir {
        let trimmed = raw_rec_dir.trim();
        if trimmed.is_empty() {
            settings.recordings_dir = None;
        } else {
            let safe_dir = validate_recordings_dir(trimmed)?;
            settings.recordings_dir = Some(safe_dir.to_string_lossy().to_string());
        }
    }

    settings.audio_norm_preset = validate_audio_norm_preset(&settings.audio_norm_preset)?.to_string();

    let resolved = settings.resolved_default_player().to_string();
    settings.default_player = Some(resolved.clone());
    settings.default_to_vlc = resolved == "vlc";

    let (norm_preset, norm_downmix) = (
        settings.audio_norm_preset.clone(),
        settings.audio_normalize_downmix,
    );

    let mut store = state.store.write().await;
    store.settings = settings.clone();
    save_store(&state.store_path, &store)?;
    drop(store);

    mpv.refresh_global_audio_live(&app, &norm_preset, norm_downmix)
        .await;
    Ok(settings)
}

#[tauri::command]
pub async fn get_audio_settings(
    state: State<'_, Arc<AppState>>,
) -> Result<AudioSettingsDto, String> {
    let store = state.store.read().await;
    Ok(AudioSettingsDto {
        audio_norm_preset: validate_audio_norm_preset(&store.settings.audio_norm_preset)
            .unwrap_or("off")
            .to_string(),
        audio_normalize_downmix: store.settings.audio_normalize_downmix,
    })
}

#[tauri::command]
pub async fn set_audio_settings(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    mpv: State<'_, Arc<MpvManager>>,
    audio_norm_preset: String,
    audio_normalize_downmix: bool,
) -> Result<AudioSettingsDto, String> {
    let validated = validate_audio_norm_preset(&audio_norm_preset)?.to_string();
    {
        let mut store = state.store.write().await;
        store.settings.audio_norm_preset = validated.clone();
        store.settings.audio_normalize_downmix = audio_normalize_downmix;
        save_store(&state.store_path, &store)?;
    }
    mpv.refresh_global_audio_live(&app, &validated, audio_normalize_downmix)
        .await;
    Ok(AudioSettingsDto {
        audio_norm_preset: validated,
        audio_normalize_downmix,
    })
}

#[tauri::command]
pub async fn get_channel_audio_prefs(
    state: State<'_, Arc<AppState>>,
    canonical_id: String,
) -> Result<ChannelAudioPrefs, String> {
    state.catalog_db.get_channel_audio_prefs(canonical_id).await
}

#[tauri::command]
pub async fn set_channel_audio_prefs(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    mpv: State<'_, Arc<MpvManager>>,
    canonical_id: String,
    volume_offset: i32,
    norm_override: Option<String>,
) -> Result<ChannelAudioPrefs, String> {
    if !(-30..=50).contains(&volume_offset) {
        return Err(format!(
            "volume_offset {volume_offset} out of range: expected between -30 and 50"
        ));
    }
    let normalized_override = match norm_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => None,
        Some(p) => Some(validate_audio_norm_preset(p)?.to_string()),
    };
    let saved = state
        .catalog_db
        .set_channel_audio_prefs(
            canonical_id.clone(),
            volume_offset,
            normalized_override.clone(),
        )
        .await?;
    let (global_preset, normalize_downmix) = {
        let store = state.store.read().await;
        (
            store.settings.audio_norm_preset.clone(),
            store.settings.audio_normalize_downmix,
        )
    };
    mpv.apply_channel_audio_live(
        &app,
        &canonical_id,
        &global_preset,
        normalize_downmix,
        saved.volume_offset,
        saved.norm_override.as_deref(),
    )
    .await;
    Ok(saved)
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
        let ping_res = state
            .http_client_for(session.allow_insecure_tls)
            .head(&session.api_endpoint)
            .send()
            .await;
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
            let cat_ok = fetch_live_categories(
                state.http_client_for(session.allow_insecure_tls),
                &session,
            )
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
            let cat_ok = fetch_xtream_categories(
                state.http_client_for(session.allow_insecure_tls),
                &session,
                "get_live_categories",
            )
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
            if let Ok(safe) = validate_recordings_dir(trimmed) {
                return safe;
            }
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
            let (url, _) = resolve_stream_link(
                state.http_client_for(sess.allow_insecure_tls),
                sess,
                "itv",
                &stream_url,
                None,
                None,
            )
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
        if direct_url.contains(&format!("token={}", state.proxy_auth_token)) {
            direct_url
        } else {
            return Err("Refusing to record from unauthenticated localhost URL.".into());
        }
    } else {
        build_proxied_stream_url(
            state.proxy_port,
            &direct_url,
            &portal_id,
            None,
            &state.proxy_auth_token,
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

async fn validate_local_recording_or_download(
    state: &AppState,
    downloads: &DownloadManager,
    file_path: &str,
) -> Result<PathBuf, String> {
    let rec_dir = resolve_recordings_dir(state).await;
    let dl_dir = rec_dir.join("Downloads");
    let mut tracked: Vec<PathBuf> = state
        .store
        .read()
        .await
        .recordings
        .iter()
        .map(|r| PathBuf::from(&r.file_path))
        .collect();
    tracked.extend(
        downloads
            .items
            .lock()
            .await
            .iter()
            .map(|d| PathBuf::from(&d.file_path)),
    );
    validate_tracked_local_media_path(file_path, &[rec_dir, dl_dir], &tracked)
}

#[tauri::command]
pub async fn play_recording(
    state: State<'_, Arc<AppState>>,
    downloads: State<'_, Arc<DownloadManager>>,
    file_path: String,
    title: String,
) -> Result<(), String> {
    let safe_path = validate_local_recording_or_download(&state, &downloads, &file_path).await?;
    let safe_path_str = safe_path.to_string_lossy().to_string();
    let custom = state.store.read().await.settings.vlc_custom_path.clone();
    let vlc_bin = resolve_vlc_path(custom.as_deref())
        .ok_or_else(|| "VLC executable not found. Configure a custom VLC path in Settings.".to_string())?;
    spawn_vlc_detached(&vlc_bin, &safe_path_str, "", &title, None)
}

#[tauri::command]
pub async fn play_local_media(
    state: State<'_, Arc<AppState>>,
    downloads: State<'_, Arc<DownloadManager>>,
    file_path: String,
    title: String,
    force_vlc: Option<bool>,
    resume_secs: Option<u64>,
) -> Result<PlaybackResolution, String> {
    let safe_path = validate_local_recording_or_download(&state, &downloads, &file_path).await?;
    let safe_path_str = safe_path.to_string_lossy().to_string();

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
                match spawn_vlc_detached(&bin, &safe_path_str, "", &title, resume_secs) {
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
                match crate::vlc::spawn_mpv_detached(&bin, &safe_path_str, "", &title, resume_secs) {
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
        proxy_url: safe_path_str.clone(),
        direct_url: safe_path_str,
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
                state.http_client_for(session.allow_insecure_tls),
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

const PIN_MAX_FREE_ATTEMPTS: u32 = 5;
const PIN_BASE_LOCKOUT_SECS: i64 = 30;
const PIN_MAX_LOCKOUT_SECS: i64 = 15 * 60;

pub fn hash_pin_with_salt(pin: &str, salt: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(salt.as_bytes());
    hasher.update(b":");
    hasher.update(pin.as_bytes());
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn verify_pin_hash(pin: &str, salt: &str, expected_hash: &str) -> bool {
    ct_eq_str(&hash_pin_with_salt(pin, salt), expected_hash)
}

pub fn hash_pin_argon2(pin: &str) -> Result<String, String> {
    Argon2::default()
        .hash_password(pin.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| format!("Failed to hash parental PIN: {e}"))
}

fn has_configured_pin(store: &PersistedStore) -> bool {
    match store.parental_pin_hash.as_deref() {
        Some(h) if h.starts_with("$argon2") => true,
        Some(_) => store.parental_pin_salt.is_some(),
        None => false,
    }
}

/// Verifies a PIN against Argon2id PHC format (or legacy salted SHA-256 in constant time).
/// Returns `(matched, needs_argon2_upgrade)`.
fn verify_stored_pin(pin: &str, store: &PersistedStore) -> (bool, bool) {
    let Some(stored_hash) = store.parental_pin_hash.as_deref() else {
        return (true, false);
    };
    if stored_hash.starts_with("$argon2") {
        let ok = PasswordHash::new(stored_hash)
            .ok()
            .map(|parsed| Argon2::default().verify_password(pin.as_bytes(), &parsed).is_ok())
            .unwrap_or(false);
        return (ok, false);
    }
    if let Some(salt) = store.parental_pin_salt.as_deref() {
        let ok = verify_pin_hash(pin, salt, stored_hash);
        return (ok, ok);
    }
    (false, false)
}

fn check_pin_lockout(store: &PersistedStore, now_ts: i64) -> Result<(), String> {
    if store.pin_lockout_until_ts > now_ts {
        let remaining = store.pin_lockout_until_ts - now_ts;
        return Err(format!(
            "Too many failed PIN attempts. Try again in {remaining}s."
        ));
    }
    Ok(())
}

fn record_pin_failure(store: &mut PersistedStore, now_ts: i64) -> Option<i64> {
    store.pin_failed_attempts = store.pin_failed_attempts.saturating_add(1);
    if store.pin_failed_attempts >= PIN_MAX_FREE_ATTEMPTS {
        let exp = (store.pin_failed_attempts - PIN_MAX_FREE_ATTEMPTS).min(6);
        let lockout_secs = PIN_BASE_LOCKOUT_SECS
            .saturating_mul(1i64 << exp)
            .min(PIN_MAX_LOCKOUT_SECS);
        store.pin_lockout_until_ts = now_ts + lockout_secs;
        Some(lockout_secs)
    } else {
        None
    }
}

fn reset_pin_failures(store: &mut PersistedStore) {
    store.pin_failed_attempts = 0;
    store.pin_lockout_until_ts = 0;
}

/// Checks PIN with persistent lockout + automatic legacy SHA-256 -> Argon2id upgrade.
fn verify_and_upgrade_pin(store: &mut PersistedStore, pin: &str, now_ts: i64) -> Result<bool, String> {
    check_pin_lockout(store, now_ts)?;
    let (ok, needs_upgrade) = verify_stored_pin(pin, store);
    if ok {
        reset_pin_failures(store);
        if needs_upgrade {
            if let Ok(upgraded) = hash_pin_argon2(pin) {
                store.parental_pin_hash = Some(upgraded);
                store.parental_pin_salt = None;
            }
        }
        Ok(true)
    } else {
        if let Some(lockout_secs) = record_pin_failure(store, now_ts) {
            return Err(format!(
                "Too many failed PIN attempts. Try again in {lockout_secs}s."
            ));
        }
        Ok(false)
    }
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
    current_pin: Option<String>,
) -> Result<Vec<CategoryPref>, String> {
    let mut store = state.store.write().await;

    if has_configured_pin(&store) {
        let new_protected_map: HashMap<&str, bool> = prefs
            .iter()
            .map(|p| (p.category_id.as_str(), p.pin_protected))
            .collect();
        let removes_or_disables_pin = store.category_prefs.iter().any(|existing| {
            existing.portal_id == portal_id
                && existing.section == section
                && existing.pin_protected
                && new_protected_map.get(existing.category_id.as_str()) != Some(&true)
        });

        if removes_or_disables_pin {
            let now_ts = Utc::now().timestamp();
            let provided = current_pin
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Current Parental PIN is required to unlock or remove a PIN-protected category.".to_string())?;
            let verify_res = verify_and_upgrade_pin(&mut store, provided, now_ts);
            let _ = save_store(&state.store_path, &store);
            if !verify_res? {
                return Err("Incorrect Parental PIN.".into());
            }
        }
    }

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
    Ok(has_configured_pin(&store))
}

#[tauri::command]
pub async fn set_parental_pin(
    state: State<'_, Arc<AppState>>,
    pin: String,
    current_pin: Option<String>,
) -> Result<(), String> {
    let trimmed = pin.trim();
    if trimmed.len() != 4 || !trimmed.chars().all(|c| c.is_ascii_digit()) {
        return Err("Parental PIN must be exactly 4 digits.".into());
    }

    let mut store = state.store.write().await;
    if has_configured_pin(&store) {
        let now_ts = Utc::now().timestamp();
        let provided = current_pin
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "Current Parental PIN is required to change the PIN.".to_string())?;
        let verify_res = verify_and_upgrade_pin(&mut store, provided, now_ts);
        let _ = save_store(&state.store_path, &store);
        if !verify_res? {
            return Err("Current PIN is incorrect.".into());
        }
    }

    let hash = hash_pin_argon2(trimmed)?;
    store.parental_pin_salt = None;
    store.parental_pin_hash = Some(hash);
    reset_pin_failures(&mut store);
    save_store(&state.store_path, &store)
}

#[tauri::command]
pub async fn verify_parental_pin(
    state: State<'_, Arc<AppState>>,
    pin: String,
) -> Result<bool, String> {
    let mut store = state.store.write().await;
    if !has_configured_pin(&store) {
        return Ok(true);
    }
    let now_ts = Utc::now().timestamp();
    let verify_res = verify_and_upgrade_pin(&mut store, pin.trim(), now_ts);
    save_store(&state.store_path, &store)?;
    verify_res
}

#[tauri::command]
pub async fn clear_parental_pin(
    state: State<'_, Arc<AppState>>,
    pin: String,
) -> Result<bool, String> {
    let mut store = state.store.write().await;
    if has_configured_pin(&store) {
        let now_ts = Utc::now().timestamp();
        let verify_res = verify_and_upgrade_pin(&mut store, pin.trim(), now_ts);
        if !verify_res.as_ref().copied().unwrap_or(false) {
            save_store(&state.store_path, &store)?;
            return verify_res;
        }
    }
    store.parental_pin_salt = None;
    store.parental_pin_hash = None;
    reset_pin_failures(&mut store);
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

#[tauri::command]
pub async fn list_smart_collections(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<SmartCollection>, String> {
    state.catalog_db.with_conn(|conn| list_smart_collections_sync(conn)).await
}

#[tauri::command]
pub async fn save_smart_collection(
    state: State<'_, Arc<AppState>>,
    id: Option<String>,
    name: String,
    rules_json: String,
    sort_order: Option<i64>,
) -> Result<SmartCollection, String> {
    state
        .catalog_db
        .with_conn(move |conn| {
            save_smart_collection_sync(conn, id.as_deref(), &name, &rules_json, sort_order)
        })
        .await
}

#[tauri::command]
pub async fn delete_smart_collection(
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<bool, String> {
    state
        .catalog_db
        .with_conn(move |conn| delete_smart_collection_sync(conn, &id))
        .await
}

#[tauri::command]
pub async fn evaluate_smart_collection(
    state: State<'_, Arc<AppState>>,
    id: String,
    provider_id: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<SmartCollectionChannel>, String> {
    let max_rows = limit.unwrap_or(200);
    state
        .catalog_db
        .with_conn(move |conn| {
            evaluate_smart_collection_sync(conn, &id, provider_id.as_deref(), max_rows)
        })
        .await
}

#[tauri::command]
pub async fn get_channel_telemetry(
    state: State<'_, Arc<AppState>>,
    provider_id: String,
    remote_ids: Vec<String>,
) -> Result<Vec<ChannelTelemetry>, String> {
    state
        .catalog_db
        .get_channel_telemetry(provider_id, remote_ids)
        .await
}

#[tauri::command]
pub async fn list_match_candidates(
    state: State<'_, Arc<AppState>>,
    status_filter: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<MatchCandidateDto>, String> {
    let max_rows = limit.unwrap_or(200);
    state
        .catalog_db
        .with_conn(move |conn| list_match_candidates_sync(conn, status_filter.as_deref(), max_rows))
        .await
}

#[tauri::command]
pub async fn resolve_match_candidate(
    state: State<'_, Arc<AppState>>,
    candidate_id: String,
    action: String,
) -> Result<MatchCandidateDto, String> {
    state
        .catalog_db
        .with_conn(move |conn| resolve_match_candidate_sync(conn, &candidate_id, &action))
        .await
}

#[tauri::command]
pub async fn merge_channels(
    state: State<'_, Arc<AppState>>,
    source_provider_channel_id: String,
    target_canonical_channel_id: String,
) -> Result<String, String> {
    state
        .catalog_db
        .with_conn(move |conn| {
            merge_channels_sync(conn, &source_provider_channel_id, &target_canonical_channel_id)
        })
        .await
}

#[tauri::command]
pub async fn unmerge_channel(
    state: State<'_, Arc<AppState>>,
    provider_channel_id: String,
) -> Result<String, String> {
    state
        .catalog_db
        .with_conn(move |conn| unmerge_channel_sync(conn, &provider_channel_id))
        .await
}

#[tauri::command]
pub async fn pin_source(
    state: State<'_, Arc<AppState>>,
    canonical_channel_id: String,
    provider_channel_id: Option<String>,
) -> Result<(), String> {
    state
        .catalog_db
        .with_conn(move |conn| {
            pin_canonical_source_sync(conn, &canonical_channel_id, provider_channel_id.as_deref())
        })
        .await
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct GroupingSettings {
    pub channel_merging_enabled: bool,
    pub category_unification_enabled: bool,
}

#[tauri::command]
pub async fn get_grouping_settings(
    state: State<'_, Arc<AppState>>,
) -> Result<GroupingSettings, String> {
    let store = state.store.read().await;
    Ok(GroupingSettings {
        channel_merging_enabled: store.settings.channel_merging_enabled,
        category_unification_enabled: store.settings.category_unification_enabled,
    })
}

#[tauri::command]
pub async fn set_grouping_settings(
    state: State<'_, Arc<AppState>>,
    channel_merging_enabled: Option<bool>,
    category_unification_enabled: Option<bool>,
) -> Result<GroupingSettings, String> {
    let mut store = state.store.write().await;
    if let Some(v) = channel_merging_enabled {
        store.settings.channel_merging_enabled = v;
    }
    if let Some(v) = category_unification_enabled {
        store.settings.category_unification_enabled = v;
    }
    save_store(&state.store_path, &store)?;
    Ok(GroupingSettings {
        channel_merging_enabled: store.settings.channel_merging_enabled,
        category_unification_enabled: store.settings.category_unification_enabled,
    })
}

#[tauri::command]
pub async fn run_channel_matcher(
    state: State<'_, Arc<AppState>>,
    allow_untagged_auto_exact: Option<bool>,
) -> Result<MatchRunSummary, String> {
    let merge_enabled = state.store.read().await.settings.channel_merging_enabled;
    if !merge_enabled {
        return Err(
            "Channel merging is disabled in Settings. Enable channel merging before running the matcher."
                .to_string(),
        );
    }
    let config = MatcherConfig {
        allow_untagged_auto_exact: allow_untagged_auto_exact.unwrap_or(false),
    };
    run_channel_matching(&state.catalog_db, config).await
}

#[tauri::command]
pub async fn unmerge_all_channels(
    state: State<'_, Arc<AppState>>,
    provider_id: Option<String>,
) -> Result<UnmergeSummary, String> {
    let summary = state
        .catalog_db
        .with_conn(move |conn| unmerge_all_channels_sync(conn, provider_id.as_deref()))
        .await?;

    let mut store = state.store.write().await;
    store.settings.channel_merging_enabled = false;
    save_store(&state.store_path, &store)?;

    Ok(summary)
}

#[tauri::command]
pub async fn unmerge_all_categories(
    state: State<'_, Arc<AppState>>,
    provider_id: Option<String>,
    scope: Option<String>,
) -> Result<UnmergeSummary, String> {
    let summary = state
        .catalog_db
        .unmerge_all_categories(provider_id, scope)
        .await?;

    let mut store = state.store.write().await;
    store.settings.category_unification_enabled = false;
    save_store(&state.store_path, &store)?;

    Ok(summary)
}

#[tauri::command]
pub async fn list_linked_groups(
    state: State<'_, Arc<AppState>>,
    limit: Option<usize>,
) -> Result<Vec<LinkedGroupDto>, String> {
    let max_rows = limit.unwrap_or(150);
    state
        .catalog_db
        .with_conn(move |conn| list_linked_groups_sync(conn, max_rows))
        .await
}

#[tauri::command]
pub async fn get_canonical_channel(
    state: State<'_, Arc<AppState>>,
    provider_id: String,
    remote_id: String,
) -> Result<Option<ChannelItem>, String> {
    state
        .catalog_db
        .with_conn(move |conn| get_canonical_channel_for_remote_sync(conn, &provider_id, &remote_id))
        .await
}

#[tauri::command]
pub async fn switch_channel_feed(
    state: State<'_, Arc<AppState>>,
    provider_id: String,
    remote_id: String,
    cmd: String,
    title: String,
    force_vlc: Option<bool>,
) -> Result<PlaybackResolution, String> {
    let mut target_session = resolve_session_for_provider(&state, &provider_id).await?;
    let direct_url = if target_session.provider_type != ProviderType::Stalker {
        cmd
    } else {
        let (url, refreshed_sess) = resolve_stream_link(
            state.http_client_for(target_session.allow_insecure_tls),
            &target_session,
            "itv",
            &cmd,
            Some(&remote_id),
            None,
        )
        .await
        .map_err(|e| e.to_string())?;
        if let Some(new_sess) = refreshed_sess {
            if new_sess.portal_id
                == state
                    .session
                    .read()
                    .await
                    .as_ref()
                    .map(|s| s.portal_id.as_str())
                    .unwrap_or("")
            {
                *state.session.write().await = Some(new_sess.clone());
            }
            target_session = new_sess;
        }
        url
    };

    if direct_url.trim().is_empty() {
        return Err("Resolved stream URL for selected feed was empty".to_string());
    }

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
                portal_id: target_session.portal_id.clone(),
                target_url: direct_url.clone(),
                portal_base_host: target_session.base_host.clone(),
                mac_address: target_session.mac_address.clone(),
                stb_model: target_session.stb_model.clone(),
                token: target_session.token.clone(),
                referer_url: normalize_portal_referer(&target_session.referer_url),
                allow_insecure_tls: target_session.allow_insecure_tls,
                created_at: Utc::now().timestamp(),
                item_id: Some(remote_id),
                is_live: true,
            },
        );
    }

    let proxy_url = build_proxied_stream_url(
        state.proxy_port,
        &direct_url,
        &target_session.portal_id,
        Some(&stream_id),
        &state.proxy_auth_token,
    );

    let (proxy_vlc_streams, custom_vlc_path) = {
        let store = state.store.read().await;
        (
            store.settings.proxy_vlc_streams,
            store.settings.vlc_custom_path.clone(),
        )
    };

    let mut launched_vlc = false;
    let mut vlc_error = None;
    if force_vlc.unwrap_or(false) {
        let external_target_url = if proxy_vlc_streams {
            &proxy_url
        } else {
            &direct_url
        };
        match resolve_vlc_path(custom_vlc_path.as_deref()) {
            Some(bin) => {
                match spawn_vlc_detached(
                    &bin,
                    external_target_url,
                    &target_session.referer_url,
                    &title,
                    None,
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
    }

    Ok(PlaybackResolution {
        proxy_url,
        direct_url,
        title,
        launched_vlc,
        vlc_error,
        resume_position_secs: None,
    })
}

async fn resolve_session_for_provider(
    state: &AppState,
    provider_id: &str,
) -> Result<ActiveSession, String> {
    if let Some(active) = state.session.read().await.clone() {
        if active.portal_id == provider_id {
            return Ok(active);
        }
    }

    let portal = {
        let store = state.store.read().await;
        store
            .portals
            .iter()
            .find(|p| p.id == provider_id)
            .cloned()
            .ok_or_else(|| format!("Provider '{provider_id}' not found in saved portals"))?
    };

    let hydrated = hydrate_portal_secrets(&portal);
    let client = state.http_client_for(hydrated.allow_insecure_tls);
    match hydrated.provider_type {
        ProviderType::Stalker => {
            let (sess, _) = authenticate_portal(client, &hydrated)
                .await
                .map_err(|e| e.summary)?;
            Ok(sess)
        }
        ProviderType::Xtream => {
            let (sess, _) = authenticate_xtream(client, &hydrated)
                .await
                .map_err(|e| e.summary)?;
            Ok(sess)
        }
        ProviderType::M3u => Ok(ActiveSession {
            portal_id: hydrated.id.clone(),
            provider_type: ProviderType::M3u,
            api_endpoint: hydrated
                .m3u_source
                .clone()
                .unwrap_or_else(|| hydrated.portal_url.clone()),
            referer_url: String::new(),
            base_host: String::new(),
            mac_address: String::new(),
            stb_model: String::new(),
            token: String::new(),
            username: None,
            password: None,
            m3u_source: hydrated.m3u_source,
            xmltv_url: hydrated.xmltv_url,
            sn: None,
            device_id: None,
            device_id2: None,
            signature: None,
            allow_insecure_tls: hydrated.allow_insecure_tls,
        }),
    }
}

#[tauri::command]
pub async fn failover_switch_channel(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    provider_id: String,
    remote_id: String,
    tried_provider_channel_ids: Vec<String>,
    error_msg: Option<String>,
) -> Result<Option<FailoverSwitchedPayload>, String> {
    let failing_pc_id = provider_channel_id_for(&provider_id, &remote_id);
    let failing_pc_id_for_db = failing_pc_id.clone();

    let (canon_id, mut candidates, backoff_failures) = state
        .catalog_db
        .with_conn(move |conn| {
            let backoff = record_channel_failure_sync(
                conn,
                &failing_pc_id_for_db,
                error_msg.as_deref(),
            )?;
            let loaded = load_failover_candidates_for_channel_sync(conn, &failing_pc_id_for_db)?;
            Ok((
                loaded.as_ref().map(|(c, _)| c.clone()),
                loaded.map(|(_, list)| list).unwrap_or_default(),
                backoff.consecutive_failures,
            ))
        })
        .await?;

    let Some(canon_id) = canon_id else {
        return Ok(None);
    };
    if candidates.len() <= 1 {
        return Ok(None);
    }

    let max_attempts = max_failover_attempts(candidates.len());
    let mut tried_set: HashSet<String> = tried_provider_channel_ids.into_iter().collect();
    tried_set.insert(failing_pc_id.clone());

    if tried_set.len() >= max_attempts {
        return Ok(None);
    }

    let now_ts = Utc::now().timestamp();
    rank_candidates(&mut candidates, now_ts, Some(&provider_id));

    let next_candidates: Vec<_> = candidates
        .into_iter()
        .filter(|c| !tried_set.contains(&c.id))
        .collect();

    if next_candidates.is_empty() {
        return Ok(None);
    }

    let attempt_base = tried_set.len();
    for (offset, target) in next_candidates.into_iter().enumerate() {
        let attempt = attempt_base + offset + 1;
        if attempt > max_attempts {
            break;
        }

        let delay_ms = required_switch_delay_ms(&provider_id, &target.provider_id);
        if delay_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        }

        let Ok(target_session) = resolve_session_for_provider(&state, &target.provider_id).await
        else {
            let tid = target.id.clone();
            let _ = state
                .catalog_db
                .with_conn(move |conn| {
                    record_channel_failure_sync(conn, &tid, Some("failover_provider_auth_failed"))
                })
                .await;
            continue;
        };

        let resolved_url = if target_session.provider_type != ProviderType::Stalker {
            target.cmd.clone()
        } else {
            match resolve_stream_link(
                state.http_client_for(target_session.allow_insecure_tls),
                &target_session,
                "itv",
                &target.cmd,
                Some(&target.remote_id),
                None,
            )
            .await
            {
                Ok((url, refreshed_sess)) => {
                    if let Some(new_sess) = refreshed_sess {
                        if new_sess.portal_id
                            == state
                                .session
                                .read()
                                .await
                                .as_ref()
                                .map(|s| s.portal_id.as_str())
                                .unwrap_or("")
                        {
                            *state.session.write().await = Some(new_sess);
                        }
                    }
                    url
                }
                Err(err) => {
                    let tid = target.id.clone();
                    let emsg = err.to_string();
                    let _ = state
                        .catalog_db
                        .with_conn(move |conn| {
                            record_channel_failure_sync(conn, &tid, Some(&emsg))
                        })
                        .await;
                    continue;
                }
            }
        };

        if resolved_url.trim().is_empty() {
            continue;
        }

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
                    portal_id: target_session.portal_id.clone(),
                    target_url: resolved_url.clone(),
                    portal_base_host: target_session.base_host.clone(),
                    mac_address: target_session.mac_address.clone(),
                    stb_model: target_session.stb_model.clone(),
                    token: target_session.token.clone(),
                    referer_url: normalize_portal_referer(&target_session.referer_url),
                    allow_insecure_tls: target_session.allow_insecure_tls,
                    created_at: Utc::now().timestamp(),
                    item_id: Some(target.remote_id.clone()),
                    is_live: true,
                },
            );
        }

        let proxy_url = build_proxied_stream_url(
            state.proxy_port,
            &resolved_url,
            &target_session.portal_id,
            Some(&stream_id),
            &state.proxy_auth_token,
        );

        let same_provider = target.provider_id == provider_id;
        let payload = FailoverSwitchedPayload {
            canonical_channel_id: canon_id,
            from_provider_channel_id: failing_pc_id,
            from_provider_id: provider_id,
            to_provider_channel_id: target.id,
            to_provider_id: target.provider_id,
            to_provider_name: target.provider_name,
            to_remote_id: target.remote_id,
            to_raw_name: target.raw_name,
            to_cmd: target.cmd,
            to_proxy_url: proxy_url,
            to_direct_url: resolved_url,
            attempt,
            max_attempts,
            same_provider,
            delay_applied_ms: delay_ms,
            reason: format!("failover_after_failure_{backoff_failures}"),
        };

        let _ = app.emit(FAILOVER_SWITCHED_EVENT, &payload);
        return Ok(Some(payload));
    }

    Ok(None)
}

#[tauri::command]
pub async fn list_unified_categories(
    state: State<'_, Arc<AppState>>,
    provider_id: String,
    scope: String,
    include_hidden: bool,
) -> Result<Vec<UnifiedCategorySummary>, String> {
    state
        .catalog_db
        .get_unified_categories(provider_id, scope, include_hidden)
        .await
}

#[tauri::command]
pub async fn list_provider_categories(
    state: State<'_, Arc<AppState>>,
    provider_id: String,
    scope: String,
) -> Result<Vec<ProviderCategoryRow>, String> {
    state
        .catalog_db
        .get_provider_categories(provider_id, scope)
        .await
}

#[tauri::command]
pub async fn list_unified_category_channels(
    state: State<'_, Arc<AppState>>,
    canonical_category_id: i64,
) -> Result<Vec<ChannelItem>, String> {
    let merge_enabled = state.store.read().await.settings.channel_merging_enabled;
    state
        .catalog_db
        .get_channels_for_canonical_category_with_mode(canonical_category_id, merge_enabled)
        .await
}

#[tauri::command]
pub async fn merge_categories(
    state: State<'_, Arc<AppState>>,
    source_ids: Vec<i64>,
    target_canonical_category_id: i64,
) -> Result<usize, String> {
    state
        .catalog_db
        .merge_categories(source_ids, target_canonical_category_id)
        .await
}

#[tauri::command]
pub async fn rename_canonical_category(
    state: State<'_, Arc<AppState>>,
    id: i64,
    display_name: String,
) -> Result<(), String> {
    state
        .catalog_db
        .rename_canonical_category(id, display_name)
        .await
}

#[tauri::command]
pub async fn set_category_hidden(
    state: State<'_, Arc<AppState>>,
    id: i64,
    is_canonical: bool,
    hidden: bool,
) -> Result<(), String> {
    state
        .catalog_db
        .set_category_hidden(id, is_canonical, hidden)
        .await
}

#[tauri::command]
pub async fn create_custom_category(
    state: State<'_, Arc<AppState>>,
    provider_id: String,
    scope: String,
    display_name: String,
) -> Result<UnifiedCategorySummary, String> {
    state
        .catalog_db
        .create_custom_category(provider_id, scope, display_name)
        .await
}

#[tauri::command]
pub async fn assign_channel_category(
    state: State<'_, Arc<AppState>>,
    canonical_id: String,
    canonical_category_id: Option<i64>,
) -> Result<(), String> {
    state
        .catalog_db
        .assign_channel_category(canonical_id, canonical_category_id)
        .await
}

#[tauri::command]
pub async fn resync_auto_categories(
    state: State<'_, Arc<AppState>>,
    provider_id: String,
    scope: String,
) -> Result<usize, String> {
    state
        .catalog_db
        .resync_auto_categories(provider_id, scope)
        .await
}

// ---------------------------------------------------------------------------
// Custom EPG (XMLTV) & Windowed TV Guide Commands
// ---------------------------------------------------------------------------

async fn refresh_epg_source_inner(
    state: &AppState,
    source_id: &str,
) -> Result<EpgImportStats, String> {
    let sid = source_id.to_string();
    let source = state
        .catalog_db
        .with_conn(move |conn| get_epg_source_sync(conn, &sid))
        .await?
        .ok_or_else(|| format!("EPG source '{source_id}' not found."))?;

    let now_utc = Utc::now().timestamp();
    let import_res: Result<EpgImportStats, String> = if source.source_type == "url" {
        let dl_res = download_epg_to_temp_file(
            state.http_client_for(false),
            &source.location,
            MAX_EPG_COMPRESSED_BYTES,
            EPG_DOWNLOAD_TIMEOUT_SECS,
        )
        .await;
        match dl_res {
            Ok(temp_file) => {
                let sid_imp = source.id.clone();
                let tz = source.tz_offset_min;
                let path = temp_file.path().to_path_buf();
                let res = state
                    .catalog_db
                    .with_conn(move |conn| import_xmltv_from_file(conn, &sid_imp, &path, tz, now_utc))
                    .await;
                drop(temp_file);
                res
            }
            Err(e) => Err(e),
        }
    } else {
        let sid_imp = source.id.clone();
        let loc = source.location.clone();
        let tz = source.tz_offset_min;
        state
            .catalog_db
            .with_conn(move |conn| {
                let safe = crate::custom_epg::validate_local_epg_path(&loc)?;
                import_xmltv_from_file(conn, &sid_imp, &safe, tz, now_utc)
            })
            .await
    };

    if let Err(ref err_msg) = import_res {
        let sid_err = source.id.clone();
        let msg = err_msg.clone();
        let _ = state
            .catalog_db
            .with_conn(move |conn| record_epg_source_error(conn, &sid_err, &msg))
            .await;
    }

    import_res
}

#[tauri::command]
pub async fn list_epg_sources(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<EpgSourceDto>, String> {
    state
        .catalog_db
        .with_conn(|conn| list_epg_sources_sync(conn))
        .await
}

#[tauri::command]
pub async fn add_epg_source(
    state: State<'_, Arc<AppState>>,
    name: String,
    source_type: String,
    location: String,
    priority: Option<i64>,
    tz_offset_min: Option<i32>,
) -> Result<EpgSourceDto, String> {
    let prio = priority.unwrap_or(100);
    let tz = tz_offset_min.unwrap_or(0);
    state
        .catalog_db
        .with_conn(move |conn| add_epg_source_sync(conn, &name, &source_type, &location, prio, tz))
        .await
}

#[tauri::command]
pub async fn update_epg_source(
    state: State<'_, Arc<AppState>>,
    id: String,
    name: Option<String>,
    location: Option<String>,
    enabled: Option<bool>,
    priority: Option<i64>,
    tz_offset_min: Option<i32>,
) -> Result<EpgSourceDto, String> {
    state
        .catalog_db
        .with_conn(move |conn| {
            update_epg_source_sync(conn, &id, name, location, enabled, priority, tz_offset_min)
        })
        .await
}

#[tauri::command]
pub async fn delete_epg_source(
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<bool, String> {
    state
        .catalog_db
        .with_conn(move |conn| delete_epg_source_sync(conn, &id))
        .await
}

#[tauri::command]
pub async fn refresh_epg_source(
    state: State<'_, Arc<AppState>>,
    id: String,
) -> Result<EpgImportStats, String> {
    refresh_epg_source_inner(&state, &id).await
}

#[tauri::command]
pub async fn refresh_all_epg_sources(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<EpgImportStats>, String> {
    let sources = state
        .catalog_db
        .with_conn(|conn| list_epg_sources_sync(conn))
        .await?;
    let mut results = Vec::new();
    for src in sources {
        if !src.enabled {
            continue;
        }
        if let Ok(stats) = refresh_epg_source_inner(&state, &src.id).await {
            results.push(stats);
        }
    }
    Ok(results)
}

#[tauri::command]
pub async fn search_epg_channels(
    state: State<'_, Arc<AppState>>,
    query: String,
    source_id_opt: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<EpgChannelSearchHit>, String> {
    let lim = limit.unwrap_or(50);
    state
        .catalog_db
        .with_conn(move |conn| {
            search_epg_channels_sync(conn, &query, source_id_opt.as_deref(), lim)
        })
        .await
}

#[tauri::command]
pub async fn set_channel_epg_override(
    state: State<'_, Arc<AppState>>,
    provider_id: String,
    channel_key: String,
    source_id: String,
    xmltv_id: String,
) -> Result<(), String> {
    state
        .catalog_db
        .with_conn(move |conn| {
            set_channel_epg_override_sync(conn, &provider_id, &channel_key, &source_id, &xmltv_id)
        })
        .await
}

#[tauri::command]
pub async fn clear_channel_epg_override(
    state: State<'_, Arc<AppState>>,
    provider_id: String,
    channel_key: String,
) -> Result<bool, String> {
    state
        .catalog_db
        .with_conn(move |conn| clear_channel_epg_override_sync(conn, &provider_id, &channel_key))
        .await
}

#[tauri::command]
pub async fn get_epg_grid(
    state: State<'_, Arc<AppState>>,
    params: EpgGridParams,
    provider_id: Option<String>,
) -> Result<EpgGridResponse, String> {
    let pid = match provider_id.filter(|s| !s.trim().is_empty()) {
        Some(p) => p,
        None => state
            .session
            .read()
            .await
            .as_ref()
            .map(|s| s.portal_id.clone())
            .ok_or_else(|| "Not connected to any portal".to_string())?,
    };
    state
        .catalog_db
        .with_conn(move |conn| get_epg_grid_sync(conn, &pid, &params))
        .await
}

#[tauri::command]
pub async fn get_epg_program_detail(
    state: State<'_, Arc<AppState>>,
    source_id: String,
    program_id: i64,
) -> Result<Option<EpgProgramDetail>, String> {
    state
        .catalog_db
        .with_conn(move |conn| get_epg_program_detail_sync(conn, &source_id, program_id))
        .await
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

        // Argon2id PHC hashing, verification, legacy upgrade, and lockout
        let argon_hash = hash_pin_argon2("4829").expect("argon2 hash");
        assert!(argon_hash.starts_with("$argon2"));
        let mut store = PersistedStore {
            parental_pin_hash: Some(hash),
            parental_pin_salt: Some(salt.into()),
            ..Default::default()
        };
        assert!(!verify_and_upgrade_pin(&mut store, "0000", 1000).unwrap());
        assert!(verify_and_upgrade_pin(&mut store, "4829", 1001).unwrap());
        assert!(store.parental_pin_hash.as_deref().unwrap().starts_with("$argon2"));
        assert!(store.parental_pin_salt.is_none());
        assert_eq!(store.pin_failed_attempts, 0);

        for i in 0..4 {
            assert!(!verify_and_upgrade_pin(&mut store, "1111", 2000 + i).unwrap());
        }
        let err = verify_and_upgrade_pin(&mut store, "1111", 2005).unwrap_err();
        assert!(err.contains("Too many failed PIN attempts"));
        assert!(verify_and_upgrade_pin(&mut store, "4829", 2010).is_err());
        assert!(verify_and_upgrade_pin(&mut store, "4829", 2040).unwrap());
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

    #[tokio::test]
    async fn test_merge_categories_rejects_empty_and_scope_mismatch() {
        let db = crate::catalog_db::CatalogDb::open_in_memory().expect("in-memory db");
        db.upsert_provider("p1".into(), "Provider 1".into(), ProviderType::M3u, "p1".into())
            .await
            .expect("upsert provider");
        db.sync_provider_categories("p1".into(), "live".into(), vec!["UK | Movies".into()])
            .await
            .expect("sync live category");
        db.sync_provider_categories("p1".into(), "vod".into(), vec!["UK | Movies VOD".into()])
            .await
            .expect("sync vod category");

        let live_cats = db
            .get_unified_categories("p1".into(), "live".into(), true)
            .await
            .expect("live unified cats");
        let vod_cats = db
            .get_unified_categories("p1".into(), "vod".into(), true)
            .await
            .expect("vod unified cats");
        let live_target_id = live_cats[0].id;
        let vod_target_id = vod_cats[0].id;

        let live_prov = db
            .get_provider_categories("p1".into(), "live".into())
            .await
            .expect("live provider cats");
        let vod_prov = db
            .get_provider_categories("p1".into(), "vod".into())
            .await
            .expect("vod provider cats");

        let empty_err = db
            .merge_categories(vec![], live_target_id)
            .await
            .expect_err("empty source_ids must fail");
        assert!(empty_err.to_lowercase().contains("empty"));

        let mismatch_err = db
            .merge_categories(vec![vod_prov[0].id], live_target_id)
            .await
            .expect_err("merging vod into live must fail");
        assert!(mismatch_err.to_lowercase().contains("scope mismatch"));

        let mismatch_err_rev = db
            .merge_categories(vec![live_prov[0].id], vod_target_id)
            .await
            .expect_err("merging live into vod must fail");
        assert!(mismatch_err_rev.to_lowercase().contains("scope mismatch"));

        // Verify untouched row stayed auto_exact on its original target.
        let vod_after = db
            .get_provider_categories("p1".into(), "vod".into())
            .await
            .expect("vod provider cats after");
        assert_eq!(vod_after[0].canonical_category_id, Some(vod_target_id));
        assert_ne!(vod_after[0].link_origin, "manual");
    }
}
