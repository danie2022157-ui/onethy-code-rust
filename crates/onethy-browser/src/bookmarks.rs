use serde::{Deserialize, Serialize};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bookmark {
    pub id: String,
    pub url: String,
    pub title: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalPort {
    pub port: u16,
    pub url: String,
    pub label: String,
}

pub struct BookmarksStore {
    path: PathBuf,
    entries: RwLock<Vec<Bookmark>>,
}

impl BookmarksStore {
    pub fn load(state_dir: &Path) -> Self {
        let path = state_dir.join("bookmarks.json");
        let entries = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        Self {
            path,
            entries: RwLock::new(entries),
        }
    }

    pub fn list(&self) -> Vec<Bookmark> {
        self.entries
            .read()
            .map(|l| l.clone())
            .unwrap_or_default()
    }

    pub fn add(&self, url: &str, title: &str) -> Bookmark {
        let mut list = self.entries.write().expect("bookmarks lock");
        if let Some(existing) = list.iter_mut().find(|b| b.url == url) {
            if !title.is_empty() {
                existing.title = title.to_string();
            }
            let clone = existing.clone();
            drop(list);
            self.persist();
            return clone;
        }
        let bm = Bookmark {
            id: format!("bm_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]),
            url: url.to_string(),
            title: if title.is_empty() {
                url.to_string()
            } else {
                title.to_string()
            },
            created_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        list.push(bm.clone());
        drop(list);
        self.persist();
        bm
    }

    pub fn remove(&self, id_or_url: &str) -> bool {
        let removed = if let Ok(mut list) = self.entries.write() {
            let before = list.len();
            list.retain(|b| b.id != id_or_url && b.url != id_or_url);
            list.len() != before
        } else {
            false
        };
        if removed {
            self.persist();
        }
        removed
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

/// Scans common local development server ports quickly (excluding OnethyCode's own control ports).
pub fn scan_local_dev_ports() -> Vec<LocalPort> {
    const PORTS: &[(u16, &str)] = &[
        (3000, "Dev :3000"),
        (3001, "Dev :3001"),
        (4173, "Vite Preview :4173"),
        (4200, "Angular :4200"),
        (4321, "Astro :4321"),
        (5000, "App :5000"),
        (5173, "Vite :5173"),
        (5174, "Vite :5174"),
        (8000, "HTTP :8000"),
        (8080, "HTTP :8080"),
        (8888, "Server :8888"),
        (9000, "Server :9000"),
    ];
    let mut found = Vec::new();
    for &(port, label) in PORTS {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        if TcpStream::connect_timeout(&addr, Duration::from_millis(25)).is_ok() {
            found.push(LocalPort {
                port,
                url: format!("http://localhost:{port}"),
                label: label.to_string(),
            });
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adds_lists_and_removes_bookmarks() {
        let dir = std::env::temp_dir().join(format!("onethy-bm-{}", uuid::Uuid::new_v4()));
        let store = BookmarksStore::load(&dir);
        let bm = store.add("https://example.com", "Example");
        assert_eq!(store.list().len(), 1);
        assert!(store.remove(&bm.id));
        assert!(store.list().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
