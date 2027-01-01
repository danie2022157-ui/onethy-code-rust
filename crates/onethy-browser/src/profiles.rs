use crate::{BrowserError, BrowserResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserProfile {
    pub id: String,
    pub name: String,
    pub incognito: bool,
    pub storage_dir: String,
    pub created_at_ms: i64,
}

/// Manages isolated persistent named profiles and ephemeral incognito profiles.
/// Each profile gets its own dedicated storage directory and isolated CEF process.
pub struct ProfileManager {
    root_dir: PathBuf,
    meta_path: PathBuf,
    profiles: RwLock<BTreeMap<String, BrowserProfile>>,
}

impl ProfileManager {
    pub fn load(data_dir: &Path) -> Self {
        let root_dir = data_dir.join("browser-profiles");
        let meta_path = data_dir.join("browser-state").join("profiles.json");
        let mut profiles: BTreeMap<String, BrowserProfile> = std::fs::read_to_string(&meta_path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();

        // Purge any leftover incognito profiles from a previous unclean crash
        profiles.retain(|_, p| !p.incognito);

        if !profiles.contains_key("default") {
            let default_dir = root_dir.join("default");
            let _ = std::fs::create_dir_all(&default_dir);
            profiles.insert(
                "default".to_string(),
                BrowserProfile {
                    id: "default".to_string(),
                    name: "Padrao".to_string(),
                    incognito: false,
                    storage_dir: default_dir.to_string_lossy().to_string(),
                    created_at_ms: chrono::Utc::now().timestamp_millis(),
                },
            );
        }

        let mgr = Self {
            root_dir,
            meta_path,
            profiles: RwLock::new(profiles),
        };
        mgr.persist();
        mgr
    }

    pub fn list(&self) -> Vec<BrowserProfile> {
        self.profiles
            .read()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn get(&self, id: &str) -> Option<BrowserProfile> {
        self.profiles.read().ok()?.get(id).cloned()
    }

    pub fn create(&self, name: &str) -> BrowserResult<BrowserProfile> {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.len() > 64 {
            return Err(BrowserError::InvalidInput(
                "profile name must be 1..=64 characters".into(),
            ));
        }
        let slug: String = trimmed
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect::<String>()
            .trim_matches('-')
            .to_string();
        let id = if slug.is_empty() || slug == "default" || slug.starts_with("incognito-") {
            format!("profile-{}", &uuid::Uuid::new_v4().simple().to_string()[..8])
        } else {
            slug
        };

        let storage_dir = self.root_dir.join(&id);
        std::fs::create_dir_all(&storage_dir)?;
        let profile = BrowserProfile {
            id: id.clone(),
            name: trimmed.to_string(),
            incognito: false,
            storage_dir: storage_dir.to_string_lossy().to_string(),
            created_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        if let Ok(mut map) = self.profiles.write() {
            if map.contains_key(&id) {
                return Err(BrowserError::InvalidInput(format!(
                    "profile `{id}` already exists"
                )));
            }
            map.insert(id, profile.clone());
        }
        self.persist();
        Ok(profile)
    }

    /// Creates an ephemeral incognito profile backed by a fresh OS temporary directory.
    pub fn create_incognito(&self) -> BrowserResult<BrowserProfile> {
        let id = format!("incognito-{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
        let storage_dir = std::env::temp_dir().join(format!("onethy-browser-{id}"));
        std::fs::create_dir_all(&storage_dir)?;
        let profile = BrowserProfile {
            id: id.clone(),
            name: "Anonimo".to_string(),
            incognito: true,
            storage_dir: storage_dir.to_string_lossy().to_string(),
            created_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        if let Ok(mut map) = self.profiles.write() {
            map.insert(id, profile.clone());
        }
        Ok(profile)
    }

    pub fn delete(&self, id: &str) -> BrowserResult<bool> {
        if id == "default" {
            return Err(BrowserError::InvalidInput(
                "default profile cannot be deleted".into(),
            ));
        }
        let removed = self
            .profiles
            .write()
            .ok()
            .and_then(|mut map| map.remove(id));
        if let Some(profile) = removed {
            let dir = PathBuf::from(&profile.storage_dir);
            if dir.exists() {
                let _ = std::fs::remove_dir_all(&dir);
            }
            if !profile.incognito {
                self.persist();
            }
            return Ok(true);
        }
        Ok(false)
    }

    pub fn cleanup_incognito(&self, id: &str) {
        if let Ok(mut map) = self.profiles.write() {
            if let Some(profile) = map.get(id) {
                if profile.incognito {
                    let dir = PathBuf::from(&profile.storage_dir);
                    map.remove(id);
                    let _ = std::fs::remove_dir_all(&dir);
                }
            }
        }
    }

    pub fn cleanup_all_incognito(&self) {
        if let Ok(mut map) = self.profiles.write() {
            let inc_ids: Vec<(String, PathBuf)> = map
                .values()
                .filter(|p| p.incognito)
                .map(|p| (p.id.clone(), PathBuf::from(&p.storage_dir)))
                .collect();
            for (id, dir) in inc_ids {
                map.remove(&id);
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
    }

    fn persist(&self) {
        if let Some(parent) = self.meta_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(map) = self.profiles.read() {
            let persistent: BTreeMap<&String, &BrowserProfile> =
                map.iter().filter(|(_, p)| !p.incognito).collect();
            if let Ok(json) = serde_json::to_string_pretty(&persistent) {
                let _ = std::fs::write(&self.meta_path, json);
            }
        }
    }
}

impl Drop for ProfileManager {
    fn drop(&mut self) {
        self.cleanup_all_incognito();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_isolated_profiles_and_cleans_up_incognito() {
        let dir = std::env::temp_dir().join(format!("onethy-prof-test-{}", uuid::Uuid::new_v4()));
        let mgr = ProfileManager::load(&dir);
        assert!(mgr.get("default").is_some());

        let work = mgr.create("Trabalho").unwrap();
        assert_eq!(work.id, "trabalho");
        assert_ne!(work.storage_dir, mgr.get("default").unwrap().storage_dir);

        let inc = mgr.create_incognito().unwrap();
        assert!(inc.incognito);
        let inc_path = PathBuf::from(&inc.storage_dir);
        assert!(inc_path.is_dir());

        mgr.cleanup_incognito(&inc.id);
        assert!(!inc_path.exists());
        assert!(mgr.get(&inc.id).is_none());

        assert!(mgr.delete("default").is_err());
        assert!(mgr.delete("trabalho").unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
