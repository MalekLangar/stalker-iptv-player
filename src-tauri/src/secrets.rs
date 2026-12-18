use crate::models::PersistedStore;
use crate::storage::save_store;
use keyring::{Entry, Error as KeyringError};
use std::path::Path;

const KEYRING_SERVICE: &str = "com.stalkerpulse.iptv";

#[derive(Debug, Clone, Copy)]
pub enum SecretField {
    Password,
    Signature,
    Sn,
    DeviceId,
    DeviceId2,
}

impl SecretField {
    pub fn as_str(self) -> &'static str {
        match self {
            SecretField::Password => "password",
            SecretField::Signature => "signature",
            SecretField::Sn => "sn",
            SecretField::DeviceId => "device_id",
            SecretField::DeviceId2 => "device_id2",
        }
    }

    pub const ALL: [SecretField; 5] = [
        SecretField::Password,
        SecretField::Signature,
        SecretField::Sn,
        SecretField::DeviceId,
        SecretField::DeviceId2,
    ];
}

fn entry_for(portal_id: &str, field: SecretField) -> Result<Entry, String> {
    let account = format!("portal:{portal_id}:{}", field.as_str());
    Entry::new(KEYRING_SERVICE, &account)
        .map_err(|e| format!("Failed to open OS credential store entry: {e}"))
}

pub fn set_portal_secret(
    portal_id: &str,
    field: SecretField,
    value: &str,
) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        // Windows Credential Manager enforces a 2,560-byte UTF-16 credential blob limit.
        let utf16_bytes = value.encode_utf16().count() * 2;
        if utf16_bytes > 2400 {
            return Err(format!(
                "Credential '{}' exceeds Windows Credential Manager size limit ({utf16_bytes} bytes).",
                field.as_str()
            ));
        }
    }

    let entry = entry_for(portal_id, field)?;
    entry
        .set_password(value)
        .map_err(|e| format!("Failed to store '{}' in OS credential store: {e}", field.as_str()))
}

pub fn get_portal_secret(portal_id: &str, field: SecretField) -> Result<Option<String>, String> {
    let entry = entry_for(portal_id, field)?;
    match entry.get_password() {
        Ok(val) => Ok(Some(val).filter(|s| !s.is_empty())),
        Err(KeyringError::NoEntry) => Ok(None),
        Err(e) => Err(format!(
            "Failed to read '{}' from OS credential store: {e}",
            field.as_str()
        )),
    }
}

pub fn delete_portal_secret(portal_id: &str, field: SecretField) -> Result<(), String> {
    let entry = entry_for(portal_id, field)?;
    match entry.delete_credential() {
        Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
        Err(e) => Err(format!(
            "Failed to delete '{}' from OS credential store: {e}",
            field.as_str()
        )),
    }
}

pub fn delete_all_portal_secrets(portal_id: &str) {
    for field in SecretField::ALL {
        let _ = delete_portal_secret(portal_id, field);
    }
}

/// One-time automatic migration: moves any legacy plaintext credentials stored in
/// `stalker_pulse_store.json` into the OS-native credential store, clears the plaintext
/// fields from the struct, sets `has_*` flags, and persists the cleaned store file.
pub fn migrate_legacy_secrets(store: &mut PersistedStore, store_path: &Path) {
    let mut dirty = false;

    for portal in &mut store.portals {
        let mut migrate_field = |slot: &mut Option<String>, flag: &mut bool, field: SecretField| {
            if let Some(raw) = slot.as_ref().map(|s| s.trim()).filter(|s| !s.is_empty()) {
                match set_portal_secret(&portal.id, field, raw) {
                    Ok(()) => {
                        *slot = None;
                        *flag = true;
                        dirty = true;
                    }
                    Err(err) => {
                        eprintln!(
                            "[secrets migration] could not migrate {} for portal {}: {err}",
                            field.as_str(),
                            portal.id
                        );
                    }
                }
            } else if slot.is_some() {
                *slot = None;
                dirty = true;
            }
        };

        migrate_field(&mut portal.password, &mut portal.has_password, SecretField::Password);
        migrate_field(
            &mut portal.signature,
            &mut portal.has_signature,
            SecretField::Signature,
        );
        migrate_field(&mut portal.sn, &mut portal.has_sn, SecretField::Sn);
        migrate_field(
            &mut portal.device_id,
            &mut portal.has_device_id,
            SecretField::DeviceId,
        );
        migrate_field(
            &mut portal.device_id2,
            &mut portal.has_device_id2,
            SecretField::DeviceId2,
        );
    }

    if dirty {
        if let Err(err) = save_store(store_path, store) {
            eprintln!("[secrets migration] failed to persist cleaned store: {err}");
        }
    }
}

/// Returns a transient clone of `portal` populated with credentials read from the
/// OS credential store (falling back to any in-memory value left if migration failed).
pub fn hydrate_portal_secrets(portal: &crate::models::PortalProfile) -> crate::models::PortalProfile {
    let mut hydrated = portal.clone();
    let load_field = |current: &mut Option<String>, field: SecretField| {
        if current.as_deref().map(str::trim).filter(|s| !s.is_empty()).is_some() {
            return;
        }
        if let Ok(Some(val)) = get_portal_secret(&portal.id, field) {
            *current = Some(val);
        }
    };
    load_field(&mut hydrated.password, SecretField::Password);
    load_field(&mut hydrated.signature, SecretField::Signature);
    load_field(&mut hydrated.sn, SecretField::Sn);
    load_field(&mut hydrated.device_id, SecretField::DeviceId);
    load_field(&mut hydrated.device_id2, SecretField::DeviceId2);
    hydrated
}
