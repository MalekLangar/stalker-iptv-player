pub mod commands;
pub mod downloads;
pub mod m3u;
pub mod models;
pub mod mpv;
pub mod proxy;
pub mod stalker;
pub mod state;
pub mod storage;
pub mod vlc;
pub mod xtream;

use downloads::DownloadManager;
use mpv::MpvManager;
use proxy::start_streaming_proxy;
use state::AppState;
use std::sync::Arc;
use std::time::Duration;
use storage::load_store;
use tauri::Manager;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let app_data_dir = app
                .path()
                .app_data_dir()
                .expect("Failed to resolve Tauri app_data_dir");
            let store_path = app_data_dir.join("stalker_pulse_store.json");
            let initial_store = load_store(&store_path);

            let default_recordings_dir = app
                .path()
                .video_dir()
                .or_else(|_| app.path().download_dir())
                .unwrap_or_else(|_| app_data_dir.clone())
                .join("StalkerPulse");

            let http_client = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .danger_accept_invalid_certs(true)
                .tcp_nodelay(true)
                .pool_max_idle_per_host(6)
                .build()
                .expect("Failed to construct Reqwest HTTP client");

            let stream_client = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(10))
                .danger_accept_invalid_certs(true)
                .redirect(reqwest::redirect::Policy::limited(10))
                .tcp_nodelay(true)
                .pool_max_idle_per_host(6)
                .build()
                .expect("Failed to construct Reqwest streaming client");

            let (proxy_port, state_sender) = tauri::async_runtime::block_on(start_streaming_proxy())
                .expect("Failed to start local streaming proxy");

            let shared_state = AppState::new(
                http_client,
                stream_client,
                store_path,
                default_recordings_dir,
                initial_store,
                proxy_port,
            );
            let _ = state_sender.send(shared_state.clone());

            app.manage(shared_state);
            app.manage(Arc::new(MpvManager::new()));
            app.manage(DownloadManager::new(&app_data_dir));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_persisted_state,
            commands::save_portal_profile,
            commands::delete_portal_profile,
            commands::connect_portal,
            commands::update_epg_offset,
            commands::cancel_catalog_requests,
            commands::get_live_categories,
            commands::get_live_channels_page,
            commands::get_channel_epg,
            commands::get_batch_now_playing,
            commands::get_vod_categories,
            commands::get_vod_list,
            commands::get_series_categories,
            commands::get_series_list,
            commands::get_series_seasons,
            commands::get_season_episodes,
            commands::get_series_episodes,
            commands::create_episode_link,
            commands::play_episode,
            commands::resolve_channel_stream_url,
            commands::play_media,
            commands::toggle_favorite,
            commands::update_app_settings,
            commands::check_vlc_status,
            commands::run_portal_diagnostics,
            commands::start_recording,
            commands::stop_recording,
            commands::list_recordings,
            commands::delete_recording,
            commands::open_recordings_folder,
            commands::play_recording,
            commands::play_local_media,
            commands::resolve_catchup_stream,
            commands::get_favorites,
            commands::get_category_prefs,
            commands::save_category_prefs,
            commands::has_parental_pin,
            commands::set_parental_pin,
            commands::verify_parental_pin,
            commands::clear_parental_pin,
            commands::get_watch_progress,
            commands::upsert_watch_progress,
            commands::remove_watch_progress,
            commands::toggle_watched_status,
            downloads::vod_download_enqueue,
            downloads::vod_download_enqueue_season,
            downloads::vod_download_pause_season,
            downloads::vod_download_resume_season,
            downloads::vod_download_cancel_season,
            downloads::vod_download_pause,
            downloads::vod_download_resume,
            downloads::vod_download_cancel,
            downloads::vod_download_list,
            downloads::vod_download_delete,
            downloads::open_downloads_folder,
            mpv::mpv_play,
            mpv::mpv_pause_toggle,
            mpv::mpv_seek,
            mpv::mpv_set_volume,
            mpv::mpv_set_audio_track,
            mpv::mpv_set_subtitle_track,
            mpv::mpv_load_subtitle,
            mpv::mpv_stop,
            mpv::mpv_get_state,
            mpv::mpv_set_bounds,
            mpv::mpv_set_visible,
        ])
        .run(tauri::generate_context!())
        .expect("Error while running StalkerPulse application");
}