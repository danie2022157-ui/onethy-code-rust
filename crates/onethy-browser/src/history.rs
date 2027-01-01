use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

const MAX_HISTORY_ENTRIES: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub url: String,
    pub title: String,
    pub visited_at_ms: i64,
    pub visit_count: u32,
}

pub struct HistoryStore {
    path: PathBuf,
    entries: RwLock<Vec<HistoryEntry>>,
}

impl HistoryStore {
    pub fn load(state_dir: &Path) -> Self {
        let path = state_dir.join("history.json");
        let entries = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        Self {
            path,
            entries: RwLock::new(entries),
        }
    }

    pub fn record(&self, url: &str, title: &str) {
        if url.is_empty() || url == "about:blank" {
            return;
        }
        let now = chrono::Utc::now().timestamp_millis();
        if let Ok(mut list) = self.entries.write() {
            if let Some(pos) = list.iter().position(|e| e.url == url) {
                let mut existing = list.remove(pos);
                existing.visit_count = existing.visit_count.saturating_add(1);
                existing.visited_at_ms = now;
                if !title.is_empty() {
                    existing.title = title.to_string();
                }
                list.insert(0, existing);
            } else {
                list.insert(
                    0,
                    HistoryEntry {
                        url: url.to_string(),
                        title: if title.is_empty() {
                            url.to_string()
                        } else {
                            title.to_string()
                        },
                        visited_at_ms: now,
                        visit_count: 1,
                    },
                );
                if list.len() > MAX_HISTORY_ENTRIES {
                    list.truncate(MAX_HISTORY_ENTRIES);
                }
            }
        }
        self.persist();
    }

    pub fn query(&self, search: Option<&str>, limit: usize) -> Vec<HistoryEntry> {
        let Ok(list) = self.entries.read() else {
            return Vec::new();
        };
        let cap = limit.clamp(1, 200);
        let q = search.unwrap_or("").trim().to_ascii_lowercase();
        list.iter()
            .filter(|e| {
                q.is_empty()
                    || e.url.to_ascii_lowercase().contains(&q)
                    || e.title.to_ascii_lowercase().contains(&q)
            })
            .take(cap)
            .cloned()
            .collect()
    }

    pub fn clear(&self) {
        if let Ok(mut list) = self.entries.write() {
            list.clear();
        }
        self.persist();
    }

    fn persist(&self) {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(list) = self.entries.read() {
            if let Ok(json) = serde_json::to_string_pretty(&*list) {
                let _ = std::fs::write(&self.path, json);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_deduplicates_and_queries_history() {
        let dir = std::env::temp_dir().join(format!("onethy-hist-{}", uuid::Uuid::new_v4()));
        let store = HistoryStore::load(&dir);
        store.record("https://rust-lang.org", "Rust");
        store.record("https://example.com", "Example");
        store.record("https://rust-lang.org", "Rust Programming Language");
        let all = store.query(None, 10);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].url, "https://rust-lang.org");
        assert_eq!(all[0].visit_count, 2);
        let filtered = store.query(Some("exam"), 10);
        assert_eq!(filtered.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
