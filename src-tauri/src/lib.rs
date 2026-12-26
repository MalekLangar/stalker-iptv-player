pub mod catalog_db;
pub mod category_normalizer;
pub mod channel_matcher;
pub mod channel_normalizer;
pub mod commands;
pub mod custom_epg;
pub mod downloads;
pub mod failover_ranker;
pub mod m3u;
pub mod models;
pub mod mpv;
pub mod proxy;
pub mod secrets;
pub mod security;
pub mod smart_collections;
pub mod stalker;
pub mod state;
pub mod storage;
pub mod vlc;
pub mod xtream;

use downloads::DownloadManager;
use mpv::MpvManager;
use proxy::start_streaming_proxy;
use secrets::migrate_legacy_secrets;
use security::{build_http_client, generate_random_hex_256};
use state::AppState;
use std::sync::Arc;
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
            let mut initial_store = load_store(&store_path);
            migrate_legacy_secrets(&mut initial_store, &store_path);

            let default_recordings_dir = app
                .path()
                .video_dir()
                .or_else(|_| app.path().download_dir())
                .unwrap_or_else(|_| app_data_dir.clone())
                .join("StalkerPulse");

            let http_client = build_http_client(false, true)
                .expect("Failed to construct strict Reqwest HTTP client");
            let http_client_insecure = build_http_client(true, true)
                .expect("Failed to construct opt-in insecure Reqwest HTTP client");
            let stream_client = build_http_client(false, true)
                .expect("Failed to construct strict Reqwest streaming client");
            let stream_client_insecure = build_http_client(true, true)
                .expect("Failed to construct opt-in insecure Reqwest streaming client");
            let proxy_client = build_http_client(false, false)
                .expect("Failed to construct strict Reqwest proxy client");
            let proxy_client_insecure = build_http_client(true, false)
                .expect("Failed to construct opt-in insecure Reqwest proxy client");
            let proxy_auth_token = generate_random_hex_256()
                .expect("Failed to generate cryptographically secure proxy auth token");

            let (proxy_port, state_sender) = tauri::async_runtime::block_on(start_streaming_proxy())
                .expect("Failed to start local streaming proxy");

            let catalog_db = catalog_db::CatalogDb::open_in_app_data_dir(&app_data_dir)
                .expect("Failed to initialize catalog SQLite database");

            let renorm_ran = tauri::async_runtime::block_on(
                catalog_db.renormalize_catalog_if_needed(),
            )
            .unwrap_or(false);

            if renorm_ran && initial_store.settings.channel_merging_enabled {
                let db_for_match = catalog_db.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = channel_matcher::run_channel_matching(
                        &db_for_match,
                        channel_matcher::MatcherConfig::default(),
                    )
                    .await;
                });
            }

            if initial_store.settings.category_unification_enabled {
                let db_for_backfill = catalog_db.clone();
                let _ = tauri::async_runtime::block_on(
                    db_for_backfill.backfill_categories_from_provider_channels(),
                );
            }

            let shared_state = AppState::new(
                http_client,
                http_client_insecure,
                stream_client,
                stream_client_insecure,
                proxy_client,
                proxy_client_insecure,
                proxy_auth_token,
                store_path,
                default_recordings_dir,
                initial_store,
                proxy_port,
                catalog_db,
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
            mpv::mpv_switch_feed,
            mpv::mpv_pause_toggle,
            mpv::mpv_seek,
            mpv::mpv_set_volume,
            mpv::mpv_apply_audio_settings,
            mpv::mpv_set_audio_track,
            mpv::mpv_set_subtitle_track,
            mpv::mpv_load_subtitle,
            mpv::mpv_stop,
            mpv::mpv_get_state,
            mpv::mpv_set_bounds,
            mpv::mpv_set_visible,
            commands::get_audio_settings,
            commands::set_audio_settings,
            commands::get_channel_audio_prefs,
            commands::set_channel_audio_prefs,
            commands::list_smart_collections,
            commands::save_smart_collection,
            commands::delete_smart_collection,
            commands::evaluate_smart_collection,
            commands::get_channel_telemetry,
            commands::list_match_candidates,
            commands::resolve_match_candidate,
            commands::merge_channels,
            commands::unmerge_channel,
            commands::pin_source,
            commands::run_channel_matcher,
            commands::list_linked_groups,
            commands::get_canonical_channel,
            commands::switch_channel_feed,
            commands::failover_switch_channel,
            commands::list_unified_categories,
            commands::list_provider_categories,
            commands::list_unified_category_channels,
            commands::merge_categories,
            commands::rename_canonical_category,
            commands::set_category_hidden,
            commands::create_custom_category,
            commands::assign_channel_category,
            commands::resync_auto_categories,
            commands::get_grouping_settings,
            commands::set_grouping_settings,
            commands::unmerge_all_channels,
            commands::unmerge_all_categories,
            commands::list_epg_sources,
            commands::add_epg_source,
            commands::update_epg_source,
            commands::delete_epg_source,
            commands::refresh_epg_source,
            commands::refresh_all_epg_sources,
            commands::search_epg_channels,
            commands::set_channel_epg_override,
            commands::clear_channel_epg_override,
            commands::get_epg_grid,
            commands::get_epg_program_detail,
        ])
        .run(tauri::generate_context!())
        .expect("Error while running StalkerPulse application");
}