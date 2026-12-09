pub mod commands;
pub mod models;
pub mod proxy;
pub mod stalker;
pub mod state;
pub mod storage;
pub mod vlc;

use proxy::start_streaming_proxy;
use state::AppState;
use std::time::Duration;
use storage::load_store;
use tauri::Manager;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let app_data_dir = app
                .path()
                .app_data_dir()
                .expect("Failed to resolve Tauri app_data_dir");
            let store_path = app_data_dir.join("stalker_pulse_store.json");
            let initial_store = load_store(&store_path);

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

            let shared_state =
                AppState::new(http_client, stream_client, store_path, initial_store, proxy_port);
            let _ = state_sender.send(shared_state.clone());

            app.manage(shared_state);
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
        ])
        .run(tauri::generate_context!())
        .expect("Error while running StalkerPulse application");
}