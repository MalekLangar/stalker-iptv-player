use crate::catalog_db::CatalogDb;
use crate::models::{
    CategoryItem, ChannelItem, MediaItem, PagedMediaResponse, PersistedStore, ProviderType,
    RawEpgEvent,
};
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use tokio::sync::{watch, Mutex, RwLock};

#[derive(Debug, Clone)]
pub struct ActiveSession {
    pub portal_id: String,
    pub provider_type: ProviderType,
    pub api_endpoint: String,
    pub referer_url: String,
    pub base_host: String,
    pub mac_address: String,
    pub stb_model: String,
    pub token: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub m3u_source: Option<String>,
    pub xmltv_url: Option<String>,
    pub sn: Option<String>,
    pub device_id: Option<String>,
    pub device_id2: Option<String>,
    pub signature: Option<String>,
    pub allow_insecure_tls: bool,
}

#[derive(Debug, Clone)]
pub struct StreamTarget {
    pub portal_id: String,
    pub target_url: String,
    pub portal_base_host: String,
    pub mac_address: String,
    pub stb_model: String,
    pub token: String,
    pub referer_url: String,
    pub allow_insecure_tls: bool,
    pub created_at: i64,
    pub item_id: Option<String>,
    pub is_live: bool,
}

#[derive(Debug, Clone)]
pub struct CachedLivePage {
    pub total_items: usize,
    pub page_size: usize,
    pub items: Vec<ChannelItem>,
}

#[derive(Debug, Clone)]
pub struct CachedEpgEntry {
    pub fetched_at: i64,
    pub events: Vec<RawEpgEvent>,
}

#[derive(Debug, Default)]
pub struct PortalCategoriesCache {
    pub live: Option<Vec<CategoryItem>>,
    pub vod: Option<Vec<CategoryItem>>,
    pub series: Option<Vec<CategoryItem>>,
}

/// Bounded in-memory LRU cache to prevent unbounded RAM growth across large portals.
#[derive(Debug)]
pub struct BoundedLruCache<K, V> {
    capacity: usize,
    map: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K: Eq + Hash + Clone, V> BoundedLruCache<K, V> {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        if self.map.contains_key(key) {
            self.touch(key);
            self.map.get(key)
        } else {
            None
        }
    }

    pub fn insert(&mut self, key: K, value: V) {
        if self.map.contains_key(&key) {
            self.map.insert(key.clone(), value);
            self.touch(&key);
            return;
        }
        if self.map.len() >= self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, value);
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    fn touch(&mut self, key: &K) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            if let Some(k) = self.order.remove(pos) {
                self.order.push_back(k);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct ActiveRecordingHandle {
    pub id: String,
    pub portal_id: String,
    pub channel_name: String,
    pub file_path: PathBuf,
    pub started_at: i64,
    pub bytes_written: Arc<AtomicU64>,
    pub cancel_tx: watch::Sender<bool>,
}

pub struct AppState {
    pub http_client: reqwest::Client,
    pub http_client_insecure: reqwest::Client,
    pub stream_client: reqwest::Client,
    pub stream_client_insecure: reqwest::Client,
    pub proxy_client: reqwest::Client,
    pub proxy_client_insecure: reqwest::Client,
    pub proxy_auth_token: String,
    pub store_path: PathBuf,
    pub default_recordings_dir: PathBuf,
    pub store: RwLock<PersistedStore>,
    pub session: RwLock<Option<ActiveSession>>,
    pub categories_cache: RwLock<PortalCategoriesCache>,
    pub all_live_channels: RwLock<Option<Vec<ChannelItem>>>,
    pub xtream_live_cache: RwLock<Option<Vec<ChannelItem>>>,
    pub xtream_vod_cache: RwLock<Option<Vec<MediaItem>>>,
    pub xtream_series_cache: RwLock<Option<Vec<MediaItem>>>,
    pub m3u_channels_cache: RwLock<Option<(Vec<CategoryItem>, Vec<ChannelItem>)>>,
    pub xmltv_epg_cache: RwLock<Option<HashMap<String, Vec<RawEpgEvent>>>>,
    pub live_pages_cache: Mutex<BoundedLruCache<(String, String, usize), CachedLivePage>>,
    pub media_pages_cache:
        Mutex<BoundedLruCache<(String, String, String, usize), PagedMediaResponse>>,
    pub epg_cache: Mutex<BoundedLruCache<String, CachedEpgEntry>>,
    pub stream_registry: RwLock<HashMap<String, StreamTarget>>,
    pub active_recordings: RwLock<HashMap<String, ActiveRecordingHandle>>,
    pub live_req_tx: watch::Sender<u64>,
    pub vod_req_tx: watch::Sender<u64>,
    pub series_req_tx: watch::Sender<u64>,
    pub proxy_port: u16,
    pub catalog_db: CatalogDb,
}

impl AppState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        http_client: reqwest::Client,
        http_client_insecure: reqwest::Client,
        stream_client: reqwest::Client,
        stream_client_insecure: reqwest::Client,
        proxy_client: reqwest::Client,
        proxy_client_insecure: reqwest::Client,
        proxy_auth_token: String,
        store_path: PathBuf,
        default_recordings_dir: PathBuf,
        initial_store: PersistedStore,
        proxy_port: u16,
        catalog_db: CatalogDb,
    ) -> Arc<Self> {
        let (live_req_tx, _) = watch::channel(0u64);
        let (vod_req_tx, _) = watch::channel(0u64);
        let (series_req_tx, _) = watch::channel(0u64);

        Arc::new(Self {
            http_client,
            http_client_insecure,
            stream_client,
            stream_client_insecure,
            proxy_client,
            proxy_client_insecure,
            proxy_auth_token,
            store_path,
            default_recordings_dir,
            store: RwLock::new(initial_store),
            session: RwLock::new(None),
            categories_cache: RwLock::new(PortalCategoriesCache::default()),
            all_live_channels: RwLock::new(None),
            xtream_live_cache: RwLock::new(None),
            xtream_vod_cache: RwLock::new(None),
            xtream_series_cache: RwLock::new(None),
            m3u_channels_cache: RwLock::new(None),
            xmltv_epg_cache: RwLock::new(None),
            live_pages_cache: Mutex::new(BoundedLruCache::new(64)),
            media_pages_cache: Mutex::new(BoundedLruCache::new(48)),
            epg_cache: Mutex::new(BoundedLruCache::new(200)),
            stream_registry: RwLock::new(HashMap::new()),
            active_recordings: RwLock::new(HashMap::new()),
            live_req_tx,
            vod_req_tx,
            series_req_tx,
            proxy_port,
            catalog_db,
        })
    }

    pub fn http_client_for(&self, allow_insecure_tls: bool) -> &reqwest::Client {
        if allow_insecure_tls {
            &self.http_client_insecure
        } else {
            &self.http_client
        }
    }

    pub fn stream_client_for(&self, allow_insecure_tls: bool) -> &reqwest::Client {
        if allow_insecure_tls {
            &self.stream_client_insecure
        } else {
            &self.stream_client
        }
    }

    pub fn proxy_client_for(&self, allow_insecure_tls: bool) -> &reqwest::Client {
        if allow_insecure_tls {
            &self.proxy_client_insecure
        } else {
            &self.proxy_client
        }
    }

    pub async fn portal_allows_insecure(&self, portal_id: &str) -> bool {
        let store = self.store.read().await;
        store
            .portals
            .iter()
            .find(|p| p.id == portal_id)
            .map(|p| p.allow_insecure_tls)
            .unwrap_or(false)
    }

    pub async fn clear_portal_caches(&self) {
        {
            let mut cats = self.categories_cache.write().await;
            *cats = PortalCategoriesCache::default();
        }
        *self.all_live_channels.write().await = None;
        *self.xtream_live_cache.write().await = None;
        *self.xtream_vod_cache.write().await = None;
        *self.xtream_series_cache.write().await = None;
        *self.m3u_channels_cache.write().await = None;
        *self.xmltv_epg_cache.write().await = None;
        self.live_pages_cache.lock().await.clear();
        self.media_pages_cache.lock().await.clear();
        self.epg_cache.lock().await.clear();
        self.bump_section_gen("live");
        self.bump_section_gen("vod");
        self.bump_section_gen("series");
    }

    pub fn bump_section_gen(&self, section: &str) -> u64 {
        let tx = match section {
            "vod" => &self.vod_req_tx,
            "series" => &self.series_req_tx,
            _ => &self.live_req_tx,
        };
        let next = tx.borrow().wrapping_add(1);
        let _ = tx.send(next);
        next
    }

    pub fn subscribe_section_gen(&self, section: &str) -> watch::Receiver<u64> {
        match section {
            "vod" => self.vod_req_tx.subscribe(),
            "series" => self.series_req_tx.subscribe(),
            _ => self.live_req_tx.subscribe(),
        }
    }
}
