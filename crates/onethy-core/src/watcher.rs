use ignore::WalkBuilder;
use onethy_protocol::v2::{EventEnvelopeV2, LocationPublicRef};
use onethy_storage::v2_store::now_ms;
use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};
use tokio::sync::broadcast;
use tokio::task::AbortHandle;

const MAX_WATCHED_FILES: usize = 3_000;
const POLL_INTERVAL: Duration = Duration::from_millis(1_500);

#[derive(Default)]
pub struct FileWatcherManager {
    watchers: Arc<RwLock<HashMap<String, AbortHandle>>>,
}

impl FileWatcherManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn watch(&self, dir: String, events: broadcast::Sender<EventEnvelopeV2>) {
        let mut guard = self.watchers.write().expect("watchers write lock");
        if guard.contains_key(&dir) {
            return;
        }
        let watch_dir = dir.clone();
        let join = tokio::spawn(async move {
            tracing::info!("[watcher] Started watching {}", watch_dir);
            let mut prev = scan_dir(Path::new(&watch_dir));
            let mut interval = tokio::time::interval(POLL_INTERVAL);
            loop {
                interval.tick().await;
                let curr = scan_dir(Path::new(&watch_dir));
                for (path, sig) in &curr {
                    match prev.get(path) {
                        None => emit_fs_event(&events, &watch_dir, path, "created"),
                        Some(old) if old != sig => emit_fs_event(&events, &watch_dir, path, "modified"),
                        _ => {}
                    }
                }
                for path in prev.keys() {
                    if !curr.contains_key(path) {
                        emit_fs_event(&events, &watch_dir, path, "deleted");
                    }
                }
                prev = curr;
            }
        });
        guard.insert(dir, join.abort_handle());
    }

    pub fn unwatch(&self, dir: &str) -> bool {
        let removed = self.watchers.write().expect("watchers write lock").remove(dir);
        if let Some(handle) = removed {
            handle.abort();
            tracing::info!("[watcher] Stopped watching {}", dir);
            return true;
        }
        false
    }

    pub fn list_watched(&self) -> Vec<String> {
        self.watchers
            .read()
            .expect("watchers read lock")
            .keys()
            .cloned()
            .collect()
    }
}

fn scan_dir(root: &Path) -> HashMap<String, (u64, Option<SystemTime>)> {
    let mut map = HashMap::new();
    let walker = WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !matches!(name.as_ref(), ".git" | "node_modules" | "target" | ".next" | "dist")
        })
        .build();

    for entry in walker.flatten() {
        if map.len() >= MAX_WATCHED_FILES {
            break;
        }
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let rel = entry
            .path()
            .strip_prefix(root)
            .unwrap_or_else(|_| entry.path())
            .to_string_lossy()
            .replace('\\', "/");
        map.insert(rel, (meta.len(), meta.modified().ok()));
    }
    map
}

fn emit_fs_event(
    tx: &broadcast::Sender<EventEnvelopeV2>,
    dir: &str,
    rel_path: &str,
    kind: &str,
) {
    tracing::debug!("[watcher] {} {}", kind, rel_path);
    let _ = tx.send(EventEnvelopeV2 {
        id: format!("evt_{}", uuid::Uuid::new_v4().simple()),
        event_type: "fs.changed".to_string(),
        created: Some(now_ms()),
        data: json!({ "path": rel_path, "kind": kind }),
        location: Some(LocationPublicRef {
            directory: dir.to_string(),
        }),
        metadata: None,
    });
}
