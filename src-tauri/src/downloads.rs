use crate::models::{EpisodeItem, ProviderType};
use crate::mpv::MpvManager;
use crate::security::{validate_recordings_dir, validate_remote_http_url};
use crate::stalker::{resolve_episode_stream_link, resolve_stream_link, MAG_USER_AGENT};
use crate::state::AppState;
use crate::storage::{restrict_dir_permissions, restrict_file_permissions};
use crate::vlc::normalize_portal_referer;
use chrono::Utc;
use futures_util::StreamExt;
use reqwest::header::{AUTHORIZATION, COOKIE, RANGE, REFERER, USER_AGENT};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::io::AsyncWriteExt;
use tokio::sync::{watch, Mutex, Semaphore};
use url::Url;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlSignal {
    Run,
    Pause,
    Cancel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadItem {
    pub id: String,
    pub media_type: String, // "movie" | "episode"
    pub media_id: String,
    pub title: String,
    pub series_name: Option<String>,
    pub season_number: Option<u32>,
    pub episode_number: Option<u32>,
    pub poster_url: Option<String>,
    pub source_id: String,
    pub stream_cmd_or_url: String,
    #[serde(default)]
    pub episode_meta: Option<EpisodeItem>,
    pub file_path: String,
    pub bytes_downloaded: u64,
    pub total_bytes: u64,
    pub status: String, // "queued" | "downloading" | "paused" | "completed" | "failed"
    pub error_message: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadProgressEvent {
    pub id: String,
    pub bytes_downloaded: u64,
    pub total_bytes: u64,
    pub speed_bps: u64,
    pub status: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadEnqueueRequest {
    pub media_type: String, // "movie" | "episode"
    pub media_id: String,
    pub title: String,
    pub series_name: Option<String>,
    pub season_number: Option<u32>,
    pub episode_number: Option<u32>,
    pub poster_url: Option<String>,
    pub source_id: String,
    pub stream_cmd_or_url: String,
    pub episode_meta: Option<EpisodeItem>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeasonEpisodeDescriptor {
    pub episode_id: String,
    pub source_id: String,
    pub series_id: String,
    pub series_name: String,
    pub season_number: u32,
    pub episode_number: u32,
    pub episode_title: String,
    pub poster_url: Option<String>,
    pub stream_cmd_or_url: String,
    pub episode_meta: Option<EpisodeItem>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeasonEnqueueResult {
    pub queued_count: usize,
    pub skipped_count: usize,
}

pub struct DownloadManager {
    pub registry_path: PathBuf,
    pub items: Arc<Mutex<Vec<DownloadItem>>>,
    pub semaphore: Arc<Semaphore>,
    controls: Arc<Mutex<HashMap<String, watch::Sender<ControlSignal>>>>,
}

impl DownloadManager {
    pub fn new(app_data_dir: &Path) -> Arc<Self> {
        let registry_path = app_data_dir.join("downloads.json");
        let mut initial = load_registry(&registry_path);
        // Any transfer interrupted by app exit is marked paused so partial `.part` files can resume.
        for item in &mut initial {
            if item.status == "downloading"
                || item.status == "queued"
                || item.status == "waiting_for_playback"
            {
                item.status = "paused".to_string();
                item.updated_at = Utc::now().timestamp();
            }
        }
        let _ = save_registry(&registry_path, &initial);

        Arc::new(Self {
            registry_path,
            items: Arc::new(Mutex::new(initial)),
            // Hard single-connection limit across all movie and episode downloads
            semaphore: Arc::new(Semaphore::new(1)),
            controls: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    async fn save(&self) {
        let items = self.items.lock().await;
        let _ = save_registry(&self.registry_path, &items);
    }
}

fn load_registry(path: &Path) -> Vec<DownloadItem> {
    if !path.exists() {
        return Vec::new();
    }
    restrict_file_permissions(path);
    match std::fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

fn save_registry(path: &Path, items: &[DownloadItem]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Failed to create downloads dir: {e}"))?;
        restrict_dir_permissions(parent);
    }
    let tmp_path = path.with_extension("json.tmp");
    let serialized = serde_json::to_string_pretty(items)
        .map_err(|e| format!("Failed to serialize downloads: {e}"))?;
    std::fs::write(&tmp_path, serialized).map_err(|e| format!("Failed to write downloads: {e}"))?;
    restrict_file_permissions(&tmp_path);
    std::fs::rename(&tmp_path, path).map_err(|e| format!("Failed to commit downloads: {e}"))?;
    restrict_file_permissions(path);
    Ok(())
}

fn sanitize_filename(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "video".to_string()
    } else {
        trimmed.chars().take(110).collect()
    }
}

fn infer_extension(url: &str, content_type: Option<&str>) -> &'static str {
    let lower_path = Url::parse(url)
        .ok()
        .map(|u| u.path().to_ascii_lowercase())
        .unwrap_or_else(|| url.to_ascii_lowercase());

    for (ext, val) in [
        (".mkv", "mkv"),
        (".mp4", "mp4"),
        (".m4v", "mp4"),
        (".avi", "avi"),
        (".mov", "mov"),
        (".webm", "webm"),
        (".ts", "ts"),
    ] {
        if lower_path.ends_with(ext) {
            return match val {
                "mkv" => "mkv",
                "avi" => "avi",
                "mov" => "mov",
                "webm" => "webm",
                "ts" => "ts",
                _ => "mp4",
            };
        }
    }

    if let Some(ct) = content_type.map(|c| c.to_ascii_lowercase()) {
        if ct.contains("matroska") {
            return "mkv";
        }
        if ct.contains("mp2t") || ct.contains("mpegts") {
            return "ts";
        }
        if ct.contains("webm") {
            return "webm";
        }
        if ct.contains("quicktime") {
            return "mov";
        }
    }

    "mp4"
}

fn part_path_for(final_path: &Path) -> PathBuf {
    let mut os = final_path.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

async fn resolve_downloads_base_dir(state: &AppState) -> PathBuf {
    let custom = state.store.read().await.settings.recordings_dir.clone();
    let base = if let Some(dir) = custom {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            match validate_recordings_dir(trimmed) {
                Ok(safe) => safe,
                Err(_) => state.default_recordings_dir.clone(),
            }
        } else {
            state.default_recordings_dir.clone()
        }
    } else {
        state.default_recordings_dir.clone()
    };
    base.join("Downloads")
}

async fn resolve_fresh_stream_url(
    state: &AppState,
    item: &DownloadItem,
) -> Result<(String, Option<(String, String, String)>, bool), String> {
    let session_opt = state.session.read().await.clone();
    let allow_insecure = state.portal_allows_insecure(&item.source_id).await;

    if let Some(mut sess) = session_opt {
        if sess.portal_id == item.source_id {
            let api_client = state.http_client_for(sess.allow_insecure_tls);
            if sess.provider_type == ProviderType::Stalker {
                let resolved = if item.media_type == "episode" {
                    let ep = item.episode_meta.clone().unwrap_or_else(|| EpisodeItem {
                        id: item.media_id.clone(),
                        series_id: String::new(),
                        season_id: item
                            .season_number
                            .map(|n| n.to_string())
                            .unwrap_or_default(),
                        episode_number: item.episode_number.unwrap_or(1),
                        title: item.title.clone(),
                        cmd: item.stream_cmd_or_url.clone(),
                        is_episode: item.stream_cmd_or_url.trim().is_empty(),
                        uses_inline_series: false,
                        media_type: "series".to_string(),
                    });
                    resolve_episode_stream_link(api_client, &sess, &ep)
                        .await
                        .map_err(|e| e.to_string())?
                } else {
                    resolve_stream_link(
                        api_client,
                        &sess,
                        "vod",
                        &item.stream_cmd_or_url,
                        Some(&item.media_id),
                        None,
                    )
                    .await
                    .map_err(|e| e.to_string())?
                };

                if let Some(new_sess) = resolved.1 {
                    *state.session.write().await = Some(new_sess.clone());
                    sess = new_sess;
                }
                let safe_url = validate_remote_http_url(&resolved.0)?;
                return Ok((
                    safe_url,
                    Some((
                        sess.mac_address,
                        sess.token,
                        normalize_portal_referer(&sess.referer_url),
                    )),
                    sess.allow_insecure_tls,
                ));
            }

            let safe_url = validate_remote_http_url(&item.stream_cmd_or_url)?;
            return Ok((
                safe_url,
                Some((
                    sess.mac_address,
                    sess.token,
                    normalize_portal_referer(&sess.referer_url),
                )),
                sess.allow_insecure_tls,
            ));
        }
    }

    if item.stream_cmd_or_url.starts_with("http://")
        || item.stream_cmd_or_url.starts_with("https://")
    {
        let safe_url = validate_remote_http_url(&item.stream_cmd_or_url)?;
        return Ok((safe_url, None, allow_insecure));
    }

    Err("Connect to the source portal to resolve this download URL.".to_string())
}

async fn source_requires_playback_yield(state: &AppState, source_id: &str) -> bool {
    let store = state.store.read().await;
    let Some(portal) = store.portals.iter().find(|p| p.id == source_id) else {
        return true;
    };
    let max_conn = portal
        .account_info
        .as_ref()
        .and_then(|a| a.max_connections.as_deref())
        .and_then(|s| s.trim().parse::<u32>().ok());
    match max_conn {
        Some(n) if n > 1 => false,
        _ => true,
    }
}

fn spawn_download_worker(
    app: AppHandle,
    state: Arc<AppState>,
    manager: Arc<DownloadManager>,
    id: String,
    mut control_rx: watch::Receiver<ControlSignal>,
) {
    tokio::spawn(async move {
        let permit = tokio::select! {
            res = manager.semaphore.clone().acquire_owned() => {
                match res {
                    Ok(p) => p,
                    Err(_) => return,
                }
            }
            _ = control_rx.changed() => {
                let sig = *control_rx.borrow();
                if sig == ControlSignal::Pause {
                    let (dl, tot) = {
                        let items = manager.items.lock().await;
                        items
                            .iter()
                            .find(|i| i.id == id)
                            .map(|i| (i.bytes_downloaded, i.total_bytes))
                            .unwrap_or((0, 0))
                    };
                    finish_paused(&app, &manager, &id, dl, tot).await;
                    return;
                }
                if sig == ControlSignal::Cancel {
                    let fp = {
                        let items = manager.items.lock().await;
                        items.iter().find(|i| i.id == id).map(|i| i.file_path.clone())
                    };
                    if let Some(p) = fp {
                        let _ = tokio::fs::remove_file(part_path_for(Path::new(&p))).await;
                    }
                    remove_entry(&manager, &id).await;
                    return;
                }
                return;
            }
        };
        let _permit = permit;

        if *control_rx.borrow() != ControlSignal::Run {
            return;
        }

        // If libmpv playback is active and the source only allows 1 connection (or is unknown),
        // hold this queued download in `waiting_for_playback` until playback stops.
        if let Some(mpv) = app.try_state::<Arc<MpvManager>>() {
            if mpv.is_playback_active() && source_requires_playback_yield(&state, &{
                let items = manager.items.lock().await;
                items
                    .iter()
                    .find(|i| i.id == id)
                    .map(|i| i.source_id.clone())
                    .unwrap_or_default()
            }).await {
                let mut playback_rx = mpv.subscribe_playback_active();
                let snapshot = {
                    let mut items = manager.items.lock().await;
                    items.iter_mut().find(|i| i.id == id).map(|item| {
                        item.status = "waiting_for_playback".to_string();
                        item.updated_at = Utc::now().timestamp();
                        (item.bytes_downloaded, item.total_bytes)
                    })
                };
                if let Some((dl, tot)) = snapshot {
                    manager.save().await;
                    let _ = app.emit(
                        "vod-download-progress",
                        DownloadProgressEvent {
                            id: id.clone(),
                            bytes_downloaded: dl,
                            total_bytes: tot,
                            speed_bps: 0,
                            status: "waiting_for_playback".to_string(),
                        },
                    );
                }

                while *playback_rx.borrow() {
                    tokio::select! {
                        changed = playback_rx.changed() => {
                            if changed.is_err() {
                                break;
                            }
                        }
                        _ = control_rx.changed() => {
                            let sig = *control_rx.borrow();
                            if sig == ControlSignal::Pause {
                                let (dl, tot) = {
                                    let items = manager.items.lock().await;
                                    items.iter().find(|i| i.id == id).map(|i| (i.bytes_downloaded, i.total_bytes)).unwrap_or((0, 0))
                                };
                                finish_paused(&app, &manager, &id, dl, tot).await;
                                return;
                            }
                            if sig == ControlSignal::Cancel {
                                remove_entry(&manager, &id).await;
                                return;
                            }
                        }
                    }
                }
            }
        }

        if *control_rx.borrow() != ControlSignal::Run {
            return;
        }

        let item_opt = {
            let mut items = manager.items.lock().await;
            if let Some(item) = items.iter_mut().find(|i| i.id == id) {
                if item.status == "paused" || item.status == "completed" {
                    return;
                }
                item.status = "downloading".to_string();
                item.error_message = None;
                item.updated_at = Utc::now().timestamp();
                Some(item.clone())
            } else {
                None
            }
        };

        let Some(mut item) = item_opt else {
            return;
        };
        manager.save().await;

        let _ = app.emit(
            "vod-download-progress",
            DownloadProgressEvent {
                id: item.id.clone(),
                bytes_downloaded: item.bytes_downloaded,
                total_bytes: item.total_bytes,
                speed_bps: 0,
                status: "downloading".to_string(),
            },
        );

        let (resolved_url, auth_ctx, allow_insecure) = tokio::select! {
            res = resolve_fresh_stream_url(&state, &item) => match res {
                Ok(v) => v,
                Err(err) => {
                    mark_failed(&app, &manager, &id, err).await;
                    return;
                }
            },
            _ = control_rx.changed() => {
                let sig = *control_rx.borrow();
                if sig == ControlSignal::Pause {
                    finish_paused(&app, &manager, &id, item.bytes_downloaded, item.total_bytes).await;
                } else if sig == ControlSignal::Cancel {
                    let _ = tokio::fs::remove_file(part_path_for(Path::new(&item.file_path))).await;
                    remove_entry(&manager, &id).await;
                }
                return;
            }
        };

        let mut target_path = PathBuf::from(&item.file_path);
        if target_path.extension().is_none() {
            let ext = infer_extension(&resolved_url, None);
            target_path.set_extension(ext);
            item.file_path = target_path.to_string_lossy().to_string();
            let mut items = manager.items.lock().await;
            if let Some(entry) = items.iter_mut().find(|i| i.id == id) {
                entry.file_path = item.file_path.clone();
            }
            drop(items);
            manager.save().await;
        }

        if let Some(parent) = target_path.parent() {
            if let Err(e) = tokio::fs::create_dir_all(parent).await {
                mark_failed(
                    &app,
                    &manager,
                    &id,
                    format!("Failed to create download folder: {e}"),
                )
                .await;
                return;
            }
        }

        let part_path = part_path_for(&target_path);
        let existing_len = tokio::fs::metadata(&part_path)
            .await
            .map(|m| m.len())
            .unwrap_or(0);

        let mut req = state
            .stream_client_for(allow_insecure)
            .get(&resolved_url)
            .header(USER_AGENT, MAG_USER_AGENT);
        if let Some((mac, token, referer)) = auth_ctx {
            if !referer.is_empty() {
                req = req.header(REFERER, referer);
            }
            if !mac.is_empty() {
                req = req.header(
                    COOKIE,
                    format!("mac={mac}; stb_lang=en; timezone=Europe/Kiev"),
                );
            }
            if !token.is_empty() {
                req = req.header(AUTHORIZATION, format!("Bearer {token}"));
            }
        }
        if existing_len > 0 {
            req = req.header(RANGE, format!("bytes={existing_len}-"));
        }

        let resp = tokio::select! {
            res = req.send() => match res {
                Ok(r) => r,
                Err(e) => {
                    mark_failed(&app, &manager, &id, format!("Network error: {e}")).await;
                    return;
                }
            },
            _ = control_rx.changed() => {
                let sig = *control_rx.borrow();
                if sig == ControlSignal::Pause {
                    finish_paused(&app, &manager, &id, item.bytes_downloaded, item.total_bytes).await;
                } else if sig == ControlSignal::Cancel {
                    let _ = tokio::fs::remove_file(&part_path).await;
                    remove_entry(&manager, &id).await;
                }
                return;
            }
        };

        let status = resp.status();
        if !status.is_success() {
            mark_failed(
                &app,
                &manager,
                &id,
                format!("Upstream returned HTTP {}", status.as_u16()),
            )
            .await;
            return;
        }

        let is_partial = status == reqwest::StatusCode::PARTIAL_CONTENT && existing_len > 0;
        let content_length = resp.content_length().unwrap_or(0);
        let mut downloaded: u64 = if is_partial { existing_len } else { 0 };
        let total_bytes: u64 = if is_partial {
            existing_len.saturating_add(content_length)
        } else {
            content_length
        };

        let mut file = match if is_partial {
            tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&part_path)
                .await
        } else {
            tokio::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&part_path)
                .await
        } {
            Ok(f) => f,
            Err(e) => {
                mark_failed(&app, &manager, &id, format!("Failed to open file: {e}")).await;
                return;
            }
        };

        {
            let mut items = manager.items.lock().await;
            if let Some(entry) = items.iter_mut().find(|i| i.id == id) {
                entry.bytes_downloaded = downloaded;
                entry.total_bytes = total_bytes;
                entry.updated_at = Utc::now().timestamp();
            }
        }
        manager.save().await;

        let mut stream = resp.bytes_stream();
        let mut last_emit = Instant::now();
        let mut window_start = Instant::now();
        let mut window_bytes: u64 = 0;

        loop {
            let sig = *control_rx.borrow();
            if sig == ControlSignal::Pause {
                let _ = file.flush().await;
                drop(file);
                finish_paused(&app, &manager, &id, downloaded, total_bytes).await;
                return;
            }
            if sig == ControlSignal::Cancel {
                drop(file);
                let _ = tokio::fs::remove_file(&part_path).await;
                remove_entry(&manager, &id).await;
                return;
            }

            tokio::select! {
                _ = control_rx.changed() => {
                    let sig = *control_rx.borrow();
                    match sig {
                        ControlSignal::Pause => {
                            let _ = file.flush().await;
                            drop(file);
                            finish_paused(&app, &manager, &id, downloaded, total_bytes).await;
                            return;
                        }
                        ControlSignal::Cancel => {
                            drop(file);
                            let _ = tokio::fs::remove_file(&part_path).await;
                            remove_entry(&manager, &id).await;
                            return;
                        }
                        ControlSignal::Run => {}
                    }
                }
                chunk_opt = stream.next() => {
                    match chunk_opt {
                        Some(Ok(chunk)) => {
                            if let Err(e) = file.write_all(&chunk).await {
                                mark_failed(&app, &manager, &id, format!("Disk write failed: {e}")).await;
                                return;
                            }
                            let len = chunk.len() as u64;
                            downloaded = downloaded.saturating_add(len);
                            window_bytes = window_bytes.saturating_add(len);

                            if last_emit.elapsed() >= Duration::from_millis(300) {
                                let elapsed_secs = window_start.elapsed().as_secs_f64().max(0.05);
                                let speed_bps = (window_bytes as f64 / elapsed_secs) as u64;
                                if window_start.elapsed() >= Duration::from_secs(1) {
                                    window_start = Instant::now();
                                    window_bytes = 0;
                                }
                                last_emit = Instant::now();

                                {
                                    let mut items = manager.items.lock().await;
                                    if let Some(entry) = items.iter_mut().find(|i| i.id == id) {
                                        entry.bytes_downloaded = downloaded;
                                        if total_bytes > 0 {
                                            entry.total_bytes = total_bytes;
                                        }
                                        entry.updated_at = Utc::now().timestamp();
                                    }
                                }

                                let _ = app.emit(
                                    "vod-download-progress",
                                    DownloadProgressEvent {
                                        id: id.clone(),
                                        bytes_downloaded: downloaded,
                                        total_bytes,
                                        speed_bps,
                                        status: "downloading".to_string(),
                                    },
                                );
                            }
                        }
                        Some(Err(e)) => {
                            let _ = file.flush().await;
                            mark_failed(&app, &manager, &id, format!("Stream interrupted: {e}")).await;
                            return;
                        }
                        None => break,
                    }
                }
            }
        }

        if let Err(e) = file.flush().await {
            mark_failed(&app, &manager, &id, format!("Flush failed: {e}")).await;
            return;
        }
        drop(file);

        if let Err(e) = tokio::fs::rename(&part_path, &target_path).await {
            mark_failed(
                &app,
                &manager,
                &id,
                format!("Failed to finalize file: {e}"),
            )
            .await;
            return;
        }

        let final_total = total_bytes.max(downloaded);
        {
            let mut items = manager.items.lock().await;
            if let Some(entry) = items.iter_mut().find(|i| i.id == id) {
                entry.status = "completed".to_string();
                entry.bytes_downloaded = final_total;
                entry.total_bytes = final_total;
                entry.error_message = None;
                entry.updated_at = Utc::now().timestamp();
            }
        }
        manager.save().await;
        manager.controls.lock().await.remove(&id);

        let _ = app.emit(
            "vod-download-progress",
            DownloadProgressEvent {
                id,
                bytes_downloaded: final_total,
                total_bytes: final_total,
                speed_bps: 0,
                status: "completed".to_string(),
            },
        );
    });
}

async fn finish_paused(
    app: &AppHandle,
    manager: &DownloadManager,
    id: &str,
    downloaded: u64,
    total_bytes: u64,
) {
    {
        let mut items = manager.items.lock().await;
        if let Some(entry) = items.iter_mut().find(|i| i.id == id) {
            entry.status = "paused".to_string();
            entry.bytes_downloaded = downloaded;
            entry.total_bytes = total_bytes;
            entry.updated_at = Utc::now().timestamp();
        }
    }
    manager.save().await;
    manager.controls.lock().await.remove(id);
    let _ = app.emit(
        "vod-download-progress",
        DownloadProgressEvent {
            id: id.to_string(),
            bytes_downloaded: downloaded,
            total_bytes,
            speed_bps: 0,
            status: "paused".to_string(),
        },
    );
}

async fn mark_failed(app: &AppHandle, manager: &DownloadManager, id: &str, msg: String) {
    let (downloaded, total_bytes) = {
        let mut items = manager.items.lock().await;
        if let Some(entry) = items.iter_mut().find(|i| i.id == id) {
            entry.status = "failed".to_string();
            entry.error_message = Some(msg);
            entry.updated_at = Utc::now().timestamp();
            (entry.bytes_downloaded, entry.total_bytes)
        } else {
            (0, 0)
        }
    };
    manager.save().await;
    manager.controls.lock().await.remove(id);
    let _ = app.emit(
        "vod-download-progress",
        DownloadProgressEvent {
            id: id.to_string(),
            bytes_downloaded: downloaded,
            total_bytes,
            speed_bps: 0,
            status: "failed".to_string(),
        },
    );
}

async fn remove_entry(manager: &DownloadManager, id: &str) {
    {
        let mut items = manager.items.lock().await;
        items.retain(|i| i.id != id);
    }
    manager.save().await;
    manager.controls.lock().await.remove(id);
}

#[tauri::command]
pub async fn vod_download_enqueue(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    manager: State<'_, Arc<DownloadManager>>,
    req: DownloadEnqueueRequest,
) -> Result<DownloadItem, String> {
    {
        let items = manager.items.lock().await;
        if let Some(existing) = items.iter().find(|i| {
            i.source_id == req.source_id
                && i.media_type == req.media_type
                && i.media_id == req.media_id
                && (i.status == "queued" || i.status == "downloading" || i.status == "completed")
        }) {
            return Ok(existing.clone());
        }
    }

    let base_dir = resolve_downloads_base_dir(&state).await;
    let target_dir = if req.media_type == "episode" {
        if let Some(ref series) = req.series_name {
            let clean = sanitize_filename(series);
            let season_num = req.season_number.unwrap_or(1);
            base_dir.join(clean).join(format!("Season {season_num}"))
        } else {
            base_dir
        }
    } else {
        base_dir
    };

    let ext = infer_extension(&req.stream_cmd_or_url, None);
    let base_name = if req.media_type == "episode" {
        let s = req.season_number.unwrap_or(1);
        let e = req.episode_number.unwrap_or(1);
        let series_prefix = req
            .series_name
            .as_deref()
            .map(sanitize_filename)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "Series".to_string());
        format!("{series_prefix} - S{:02}E{:02} - {}", s, e, sanitize_filename(&req.title))
    } else {
        sanitize_filename(&req.title)
    };
    let id = Uuid::new_v4().to_string();
    let short_id = &id[..8];
    let file_path = target_dir.join(format!("{base_name}_{short_id}.{ext}"));

    let now = Utc::now().timestamp();
    let item = DownloadItem {
        id: id.clone(),
        media_type: req.media_type,
        media_id: req.media_id,
        title: req.title,
        series_name: req.series_name,
        season_number: req.season_number,
        episode_number: req.episode_number,
        poster_url: req.poster_url,
        source_id: req.source_id,
        stream_cmd_or_url: req.stream_cmd_or_url,
        episode_meta: req.episode_meta,
        file_path: file_path.to_string_lossy().to_string(),
        bytes_downloaded: 0,
        total_bytes: 0,
        status: "queued".to_string(),
        error_message: None,
        created_at: now,
        updated_at: now,
    };

    {
        let mut items = manager.items.lock().await;
        items.insert(0, item.clone());
    }
    manager.save().await;

    let (tx, rx) = watch::channel(ControlSignal::Run);
    manager.controls.lock().await.insert(id.clone(), tx);
    spawn_download_worker(
        app,
        Arc::clone(&state),
        Arc::clone(&manager),
        id,
        rx,
    );

    Ok(item)
}

#[tauri::command]
pub async fn vod_download_enqueue_season(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    manager: State<'_, Arc<DownloadManager>>,
    episodes: Vec<SeasonEpisodeDescriptor>,
) -> Result<SeasonEnqueueResult, String> {
    let mut sorted = episodes;
    sorted.sort_by_key(|ep| ep.episode_number);

    let base_dir = resolve_downloads_base_dir(&state).await;
    let mut queued_count = 0usize;
    let mut skipped_count = 0usize;
    let mut to_spawn: Vec<(String, watch::Receiver<ControlSignal>)> = Vec::new();

    {
        let mut items = manager.items.lock().await;
        for ep in sorted {
            let already_active_or_done = items.iter().any(|existing| {
                if existing.source_id != ep.source_id
                    || existing.media_type != "episode"
                    || existing.media_id != ep.episode_id
                {
                    return false;
                }
                match existing.status.as_str() {
                    "downloading" | "queued" | "waiting_for_playback" => true,
                    "completed" => Path::new(&existing.file_path).exists(),
                    _ => false,
                }
            });

            if already_active_or_done {
                skipped_count += 1;
                continue;
            }

            let clean_series = sanitize_filename(&ep.series_name);
            let target_dir = base_dir
                .join(&clean_series)
                .join(format!("Season {}", ep.season_number));
            let ext = infer_extension(&ep.stream_cmd_or_url, None);
            let clean_title = sanitize_filename(&ep.episode_title);
            let base_name = format!(
                "{clean_series} - S{:02}E{:02} - {clean_title}",
                ep.season_number, ep.episode_number
            );
            let id = Uuid::new_v4().to_string();
            let short_id = &id[..8];
            let file_path = target_dir.join(format!("{base_name}_{short_id}.{ext}"));

            let ep_meta = ep.episode_meta.unwrap_or_else(|| EpisodeItem {
                id: ep.episode_id.clone(),
                series_id: ep.series_id.clone(),
                season_id: ep.season_number.to_string(),
                episode_number: ep.episode_number,
                title: ep.episode_title.clone(),
                cmd: ep.stream_cmd_or_url.clone(),
                is_episode: ep.stream_cmd_or_url.trim().is_empty(),
                uses_inline_series: false,
                media_type: "series".to_string(),
            });

            let now = Utc::now().timestamp();
            let item = DownloadItem {
                id: id.clone(),
                media_type: "episode".to_string(),
                media_id: ep.episode_id,
                title: ep.episode_title,
                series_name: Some(ep.series_name),
                season_number: Some(ep.season_number),
                episode_number: Some(ep.episode_number),
                poster_url: ep.poster_url,
                source_id: ep.source_id,
                stream_cmd_or_url: ep.stream_cmd_or_url,
                episode_meta: Some(ep_meta),
                file_path: file_path.to_string_lossy().to_string(),
                bytes_downloaded: 0,
                total_bytes: 0,
                status: "queued".to_string(),
                error_message: None,
                created_at: now,
                updated_at: now,
            };

            // Remove stale failed/paused entry for the same episode before queueing fresh
            items.retain(|i| {
                !(i.source_id == item.source_id
                    && i.media_type == "episode"
                    && i.media_id == item.media_id
                    && (i.status == "failed" || !Path::new(&i.file_path).exists()))
            });

            items.push(item);
            let (tx, rx) = watch::channel(ControlSignal::Run);
            manager.controls.lock().await.insert(id.clone(), tx);
            to_spawn.push((id, rx));
            queued_count += 1;
        }
    }

    manager.save().await;

    for (id, rx) in to_spawn {
        spawn_download_worker(
            app.clone(),
            Arc::clone(&state),
            Arc::clone(&manager),
            id,
            rx,
        );
    }

    Ok(SeasonEnqueueResult {
        queued_count,
        skipped_count,
    })
}

fn matches_season(
    item: &DownloadItem,
    source_id: &str,
    series_name: &str,
    season_number: u32,
) -> bool {
    item.media_type == "episode"
        && item.source_id == source_id
        && item.series_name.as_deref().map(str::trim).unwrap_or("") == series_name.trim()
        && item.season_number.unwrap_or(1) == season_number
}

#[tauri::command]
pub async fn vod_download_pause_season(
    app: AppHandle,
    manager: State<'_, Arc<DownloadManager>>,
    source_id: String,
    series_name: String,
    season_number: u32,
) -> Result<(), String> {
    let now = Utc::now().timestamp();
    let affected: Vec<(String, u64, u64)> = {
        let mut items = manager.items.lock().await;
        let mut changed = Vec::new();
        for item in items.iter_mut() {
            if matches_season(item, &source_id, &series_name, season_number)
                && (item.status == "downloading"
                    || item.status == "queued"
                    || item.status == "waiting_for_playback")
            {
                item.status = "paused".to_string();
                item.updated_at = now;
                changed.push((item.id.clone(), item.bytes_downloaded, item.total_bytes));
            }
        }
        let _ = save_registry(&manager.registry_path, &items);
        changed
    };

    {
        let mut controls = manager.controls.lock().await;
        for (id, _, _) in &affected {
            if let Some(tx) = controls.remove(id) {
                let _ = tx.send(ControlSignal::Pause);
            }
        }
    }

    for (id, bytes_downloaded, total_bytes) in affected {
        let _ = app.emit(
            "vod-download-progress",
            DownloadProgressEvent {
                id,
                bytes_downloaded,
                total_bytes,
                speed_bps: 0,
                status: "paused".to_string(),
            },
        );
    }

    Ok(())
}

#[tauri::command]
pub async fn vod_download_resume_season(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    manager: State<'_, Arc<DownloadManager>>,
    source_id: String,
    series_name: String,
    season_number: u32,
) -> Result<(), String> {
    let now = Utc::now().timestamp();
    let mut to_resume: Vec<(u32, String, u64, u64)> = {
        let mut items = manager.items.lock().await;
        let mut list = Vec::new();
        for item in items.iter_mut() {
            if matches_season(item, &source_id, &series_name, season_number)
                && (item.status == "paused" || item.status == "failed")
            {
                item.status = "queued".to_string();
                item.error_message = None;
                item.updated_at = now;
                list.push((
                    item.episode_number.unwrap_or(0),
                    item.id.clone(),
                    item.bytes_downloaded,
                    item.total_bytes,
                ));
            }
        }
        let _ = save_registry(&manager.registry_path, &items);
        list
    };

    to_resume.sort_by_key(|(ep_num, _, _, _)| *ep_num);

    let mut to_spawn = Vec::with_capacity(to_resume.len());
    {
        let mut controls = manager.controls.lock().await;
        for (_, id, bytes_downloaded, total_bytes) in to_resume {
            let (tx, rx) = watch::channel(ControlSignal::Run);
            controls.insert(id.clone(), tx);
            to_spawn.push((id.clone(), rx));
            let _ = app.emit(
                "vod-download-progress",
                DownloadProgressEvent {
                    id,
                    bytes_downloaded,
                    total_bytes,
                    speed_bps: 0,
                    status: "queued".to_string(),
                },
            );
        }
    }

    for (id, rx) in to_spawn {
        spawn_download_worker(
            app.clone(),
            Arc::clone(&state),
            Arc::clone(&manager),
            id,
            rx,
        );
    }

    Ok(())
}

#[tauri::command]
pub async fn vod_download_cancel_season(
    app: AppHandle,
    manager: State<'_, Arc<DownloadManager>>,
    source_id: String,
    series_name: String,
    season_number: u32,
) -> Result<(), String> {
    let removed: Vec<(String, String, u64, u64)> = {
        let mut items = manager.items.lock().await;
        let mut cancelled = Vec::new();
        items.retain(|item| {
            let cancel_it = matches_season(item, &source_id, &series_name, season_number)
                && item.status != "completed";
            if cancel_it {
                cancelled.push((
                    item.id.clone(),
                    item.file_path.clone(),
                    item.bytes_downloaded,
                    item.total_bytes,
                ));
                false
            } else {
                true
            }
        });
        let _ = save_registry(&manager.registry_path, &items);
        cancelled
    };

    {
        let mut controls = manager.controls.lock().await;
        for (id, _, _, _) in &removed {
            if let Some(tx) = controls.remove(id) {
                let _ = tx.send(ControlSignal::Cancel);
            }
        }
    }

    for (id, file_path, bytes_downloaded, total_bytes) in removed {
        let part = part_path_for(Path::new(&file_path));
        let _ = tokio::fs::remove_file(&part).await;
        let _ = app.emit(
            "vod-download-progress",
            DownloadProgressEvent {
                id,
                bytes_downloaded,
                total_bytes,
                speed_bps: 0,
                status: "cancelled".to_string(),
            },
        );
    }

    Ok(())
}

#[tauri::command]
pub async fn vod_download_pause(
    manager: State<'_, Arc<DownloadManager>>,
    id: String,
) -> Result<(), String> {
    if let Some(tx) = manager.controls.lock().await.get(&id).cloned() {
        let _ = tx.send(ControlSignal::Pause);
        return Ok(());
    }
    let mut items = manager.items.lock().await;
    if let Some(item) = items.iter_mut().find(|i| i.id == id) {
        if item.status == "queued"
            || item.status == "downloading"
            || item.status == "waiting_for_playback"
        {
            item.status = "paused".to_string();
            item.updated_at = Utc::now().timestamp();
        }
    }
    drop(items);
    manager.save().await;
    Ok(())
}

#[tauri::command]
pub async fn vod_download_resume(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
    manager: State<'_, Arc<DownloadManager>>,
    id: String,
) -> Result<(), String> {
    let found = {
        let mut items = manager.items.lock().await;
        if let Some(item) = items.iter_mut().find(|i| i.id == id) {
            if item.status == "completed" {
                return Ok(());
            }
            item.status = "queued".to_string();
            item.error_message = None;
            item.updated_at = Utc::now().timestamp();
            true
        } else {
            false
        }
    };
    if !found {
        return Err("Download item not found".to_string());
    }
    manager.save().await;

    let (tx, rx) = watch::channel(ControlSignal::Run);
    manager.controls.lock().await.insert(id.clone(), tx);
    spawn_download_worker(
        app,
        Arc::clone(&state),
        Arc::clone(&manager),
        id,
        rx,
    );
    Ok(())
}

#[tauri::command]
pub async fn vod_download_cancel(
    manager: State<'_, Arc<DownloadManager>>,
    id: String,
) -> Result<(), String> {
    if let Some(tx) = manager.controls.lock().await.get(&id).cloned() {
        let _ = tx.send(ControlSignal::Cancel);
        return Ok(());
    }
    let removed_path = {
        let mut items = manager.items.lock().await;
        let pos = items.iter().position(|i| i.id == id);
        pos.map(|idx| items.remove(idx).file_path)
    };
    if let Some(fp) = removed_path {
        let part = part_path_for(Path::new(&fp));
        let _ = tokio::fs::remove_file(part).await;
    }
    manager.save().await;
    Ok(())
}

#[tauri::command]
pub async fn vod_download_list(
    manager: State<'_, Arc<DownloadManager>>,
) -> Result<Vec<DownloadItem>, String> {
    let items = manager.items.lock().await;
    Ok(items.clone())
}

#[tauri::command]
pub async fn vod_download_delete(
    manager: State<'_, Arc<DownloadManager>>,
    id: String,
) -> Result<(), String> {
    if let Some(tx) = manager.controls.lock().await.get(&id).cloned() {
        let _ = tx.send(ControlSignal::Cancel);
    }
    let removed_path = {
        let mut items = manager.items.lock().await;
        let pos = items.iter().position(|i| i.id == id);
        pos.map(|idx| items.remove(idx).file_path)
    };
    if let Some(fp) = removed_path {
        let p = PathBuf::from(&fp);
        let part = part_path_for(&p);
        let _ = tokio::fs::remove_file(&p).await;
        let _ = tokio::fs::remove_file(&part).await;
    }
    manager.save().await;
    Ok(())
}

#[tauri::command]
pub async fn open_downloads_folder(state: State<'_, Arc<AppState>>) -> Result<(), String> {
    let dir = resolve_downloads_base_dir(&state).await;
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("Failed to create downloads directory: {e}"))?;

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
        .map_err(|e| format!("Failed to open downloads folder: {e}"))
}
