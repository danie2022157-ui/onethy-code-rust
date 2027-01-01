use crate::{BrowserError, BrowserResult};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserSession {
    pub id: String,
    pub profile_id: String,
    pub token: String,
    pub owner: String,
    pub tab_ids: BTreeSet<u64>,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestorableTab {
    pub url: String,
    pub title: String,
    pub profile_id: String,
}

/// Manages browser sessions, session-scoped bearer tokens for Gateway auth,
/// tab ownership, and session restoration across restarts.
pub struct SessionManager {
    restore_path: PathBuf,
    sessions: RwLock<BTreeMap<String, BrowserSession>>,
    token_index: RwLock<BTreeMap<String, String>>,
    /// Server-scoped primary auth token issued to trusted local clients (UI / Gateway).
    primary_token: String,
}

impl SessionManager {
    pub fn load(state_dir: &Path) -> Self {
        let restore_path = state_dir.join("session-restore.json");
        let primary_token = format!("obtok_{}", uuid::Uuid::new_v4().simple());
        let default_session = BrowserSession {
            id: "default".to_string(),
            profile_id: "default".to_string(),
            token: primary_token.clone(),
            owner: "local-user".to_string(),
            tab_ids: BTreeSet::new(),
            created_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        let mut sessions = BTreeMap::new();
        let mut token_index = BTreeMap::new();
        token_index.insert(primary_token.clone(), default_session.id.clone());
        sessions.insert(default_session.id.clone(), default_session);

        Self {
            restore_path,
            sessions: RwLock::new(sessions),
            token_index: RwLock::new(token_index),
            primary_token,
        }
    }

    pub fn primary_token(&self) -> &str {
        &self.primary_token
    }

    pub fn create_session(&self, profile_id: &str, owner: &str) -> BrowserSession {
        let id = format!("bses_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        let token = format!("obtok_{}", uuid::Uuid::new_v4().simple());
        let session = BrowserSession {
            id: id.clone(),
            profile_id: profile_id.to_string(),
            token: token.clone(),
            owner: owner.to_string(),
            tab_ids: BTreeSet::new(),
            created_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        if let Ok(mut map) = self.sessions.write() {
            map.insert(id.clone(), session.clone());
        }
        if let Ok(mut idx) = self.token_index.write() {
            idx.insert(token, id);
        }
        session
    }

    pub fn authenticate(&self, token: &str) -> BrowserResult<BrowserSession> {
        let session_id = self
            .token_index
            .read()
            .ok()
            .and_then(|idx| idx.get(token).cloned())
            .ok_or_else(|| {
                BrowserError::SecurityDenied("invalid or missing browser session token".into())
            })?;
        self.sessions
            .read()
            .ok()
            .and_then(|map| map.get(&session_id).cloned())
            .ok_or(BrowserError::SessionNotFound(session_id))
    }

    pub fn authorize_profile(&self, session: &BrowserSession, target_profile: &str) -> BrowserResult<()> {
        // Default local session can switch between non-restricted user profiles; isolated sessions are pinned.
        if session.id == "default" || session.profile_id == target_profile {
            return Ok(());
        }
        Err(BrowserError::SecurityDenied(format!(
            "session `{}` (profile `{}`) cannot access profile `{target_profile}`",
            session.id, session.profile_id
        )))
    }

    pub fn attach_tab(&self, session_id: &str, tab_id: u64) {
        if let Ok(mut map) = self.sessions.write() {
            if let Some(ses) = map.get_mut(session_id) {
                ses.tab_ids.insert(tab_id);
            }
        }
    }

    pub fn detach_tab(&self, tab_id: u64) {
        if let Ok(mut map) = self.sessions.write() {
            for ses in map.values_mut() {
                ses.tab_ids.remove(&tab_id);
            }
        }
    }

    pub fn list(&self) -> Vec<BrowserSession> {
        self.sessions
            .read()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn save_restorable_tabs(&self, tabs: &[RestorableTab]) {
        if let Some(parent) = self.restore_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(tabs) {
            let _ = std::fs::write(&self.restore_path, json);
        }
    }

    pub fn load_restorable_tabs(&self) -> Vec<RestorableTab> {
        std::fs::read_to_string(&self.restore_path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_session_token_auth_and_profile_isolation() {
        let dir = std::env::temp_dir().join(format!("onethy-ses-test-{}", uuid::Uuid::new_v4()));
        let mgr = SessionManager::load(&dir);
        assert!(mgr.authenticate("wrong-token").is_err());

        let work = mgr.create_session("work", "agent-1");
        let authed = mgr.authenticate(&work.token).unwrap();
        assert_eq!(authed.id, work.id);
        assert!(mgr.authorize_profile(&authed, "work").is_ok());
        assert!(mgr.authorize_profile(&authed, "personal").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
