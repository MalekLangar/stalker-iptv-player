use crate::models::PersistedStore;
use std::fs;
use std::path::Path;

pub fn load_store(path: &Path) -> PersistedStore {
    if !path.exists() {
        return PersistedStore::default();
    }
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
        Err(_) => PersistedStore::default(),
    }
}

pub fn save_store(path: &Path, store: &PersistedStore) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create config dir: {e}"))?;
    }
    let tmp_path = path.with_extension("json.tmp");
    let serialized = serde_json::to_string_pretty(store)
        .map_err(|e| format!("Failed to serialize store: {e}"))?;
    fs::write(&tmp_path, serialized).map_err(|e| format!("Failed to write store: {e}"))?;
    fs::rename(&tmp_path, path).map_err(|e| format!("Failed to commit store: {e}"))?;
    Ok(())
}