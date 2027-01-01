use crate::events::ControlMode;
use crate::{BrowserError, BrowserResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TabState {
    pub id: u64,
    pub profile_id: String,
    pub incognito: bool,
    pub url: String,
    pub title: String,
    pub favicon: Option<String>,
    pub loading: bool,
    pub load_error: Option<String>,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub zoom: f64,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub viewport_preset: String,
    pub control_mode: ControlMode,
    pub generation: u64,
    pub document: u64,
}

pub struct TabStore {
    next_id: AtomicU64,
    tabs: RwLock<BTreeMap<u64, TabState>>,
    active: RwLock<Option<u64>>,
}

impl Default for TabStore {
    fn default() -> Self {
        Self::new()
    }
}

impl TabStore {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            tabs: RwLock::new(BTreeMap::new()),
            active: RwLock::new(None),
        }
    }

    pub fn allocate_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub fn insert(&self, tab: TabState, focus: bool) {
        let id = tab.id;
        if let Ok(mut map) = self.tabs.write() {
            map.insert(id, tab);
        }
        if focus {
            if let Ok(mut active) = self.active.write() {
                *active = Some(id);
            }
        }
    }

    pub fn get(&self, id: u64) -> Option<TabState> {
        self.tabs.read().ok()?.get(&id).cloned()
    }

    pub fn require(&self, id: u64) -> BrowserResult<TabState> {
        self.get(id).ok_or(BrowserError::TabNotFound(id))
    }

    pub fn update<F>(&self, id: u64, f: F) -> Option<TabState>
    where
        F: FnOnce(&mut TabState),
    {
        let mut map = self.tabs.write().ok()?;
        let tab = map.get_mut(&id)?;
        f(tab);
        Some(tab.clone())
    }

    pub fn remove(&self, id: u64) -> Option<(TabState, Option<u64>)> {
        let removed = self.tabs.write().ok()?.remove(&id)?;
        let next_active = {
            let mut active = self.active.write().ok()?;
            if *active == Some(id) {
                let next = self.tabs.read().ok()?.keys().next().copied();
                *active = next;
                next
            } else {
                *active
            }
        };
        Some((removed, next_active))
    }

    pub fn set_active(&self, id: u64) -> BrowserResult<()> {
        self.require(id)?;
        if let Ok(mut active) = self.active.write() {
            *active = Some(id);
        }
        Ok(())
    }

    pub fn active_id(&self) -> Option<u64> {
        self.active.read().ok().and_then(|a| *a)
    }

    pub fn list(&self) -> Vec<TabState> {
        self.tabs
            .read()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn count(&self) -> usize {
        self.tabs.read().map(|m| m.len()).unwrap_or(0)
    }

    pub fn tabs_for_profile(&self, profile_id: &str) -> Vec<TabState> {
        self.tabs
            .read()
            .map(|m| {
                m.values()
                    .filter(|t| t.profile_id == profile_id)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn clear(&self) {
        if let Ok(mut map) = self.tabs.write() {
            map.clear();
        }
        if let Ok(mut active) = self.active.write() {
            *active = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manages_tabs_active_selection_and_removal() {
        let store = TabStore::new();
        let id1 = store.allocate_id();
        let id2 = store.allocate_id();
        let mk = |id: u64| TabState {
            id,
            profile_id: "default".into(),
            incognito: false,
            url: "https://example.com".into(),
            title: "Example".into(),
            favicon: None,
            loading: false,
            load_error: None,
            can_go_back: false,
            can_go_forward: false,
            zoom: 1.0,
            width: 1280,
            height: 800,
            scale: 1.0,
            viewport_preset: "desktop".into(),
            control_mode: ControlMode::Idle,
            generation: 1,
            document: 0,
        };
        store.insert(mk(id1), true);
        store.insert(mk(id2), true);
        assert_eq!(store.active_id(), Some(id2));
        let (_, next) = store.remove(id2).unwrap();
        assert_eq!(next, Some(id1));
        assert_eq!(store.active_id(), Some(id1));
    }
}
