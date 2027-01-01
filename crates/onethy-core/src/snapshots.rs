use onethy_protocol::v2::FileDiffInfoV2;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

const MAX_SNAPSHOT_FILE_BYTES: u64 = 1024 * 1024;
const MAX_SNAPSHOT_FILES: usize = 64;

#[derive(Default)]
struct WorkspaceSnapshot {
    files: HashMap<PathBuf, Option<Vec<u8>>>,
}

#[derive(Default)]
pub struct SnapshotManager {
    snapshots: RwLock<HashMap<(String, String), WorkspaceSnapshot>>,
}

impl SnapshotManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_file_before_edit(&self, session_id: &str, message_id: &str, path: &Path) {
        let key = (session_id.to_string(), message_id.to_string());
        let mut guard = self.snapshots.write().expect("snapshots write lock");
        let snap = guard.entry(key).or_default();
        if snap.files.contains_key(path) || snap.files.len() >= MAX_SNAPSHOT_FILES {
            return;
        }
        let original = match fs::metadata(path) {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_SNAPSHOT_FILE_BYTES => {
                fs::read(path).ok()
            }
            Ok(_) => return,
            Err(_) => None,
        };
        snap.files.insert(path.to_path_buf(), original);
        tracing::debug!(
            "[snapshot] Captured session={} message={} file={}",
            session_id,
            message_id,
            path.display()
        );
    }

    pub fn capture_dirty_git_files(
        &self,
        session_id: &str,
        message_id: &str,
        workspace_dir: &Path,
    ) {
        let mut git_cmd = std::process::Command::new("git");
        git_cmd
            .args(["status", "--porcelain"])
            .current_dir(workspace_dir)
            .stdin(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            git_cmd.creation_flags(0x0800_0000);
        }
        let Ok(output) = git_cmd.output() else {
            return;
        };
        if !output.status.success() {
            return;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        for line in stdout.lines().take(MAX_SNAPSHOT_FILES) {
            if line.len() < 4 {
                continue;
            }
            let rel = line[3..].trim();
            if rel.is_empty() {
                continue;
            }
            let abs = workspace_dir.join(rel);
            self.record_file_before_edit(session_id, message_id, &abs);
        }
    }

    pub fn restore_snapshot(
        &self,
        session_id: &str,
        message_id: &str,
        workspace_dir: &Path,
    ) -> Vec<FileDiffInfoV2> {
        let key = (session_id.to_string(), message_id.to_string());
        let Some(snap) = self.snapshots.write().expect("snapshots write lock").remove(&key) else {
            return Vec::new();
        };
        let mut diffs = Vec::new();
        for (path, original) in snap.files {
            let rel = path
                .strip_prefix(workspace_dir)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            match original {
                Some(bytes) => {
                    if let Some(parent) = path.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    let current = fs::read(&path).unwrap_or_default();
                    if current != bytes && fs::write(&path, &bytes).is_ok() {
                        tracing::info!("[snapshot] Restored file={}", rel);
                        diffs.push(FileDiffInfoV2 {
                            file: rel,
                            patch: format!("Restored from snapshot ({} bytes)", bytes.len()),
                            additions: 0,
                            deletions: 0,
                            status: "modified".to_string(),
                            more: None,
                        });
                    }
                }
                None => {
                    if path.exists() && fs::remove_file(&path).is_ok() {
                        tracing::info!("[snapshot] Removed newly created file={}", rel);
                        diffs.push(FileDiffInfoV2 {
                            file: rel,
                            patch: "Removed file created during reverted turn".to_string(),
                            additions: 0,
                            deletions: 0,
                            status: "deleted".to_string(),
                            more: None,
                        });
                    }
                }
            }
        }
        diffs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_captures_and_restores_modified_and_created_files() {
        let dir = std::env::temp_dir().join(format!("onethy-snap-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let existing = dir.join("a.txt");
        let created = dir.join("b.txt");
        fs::write(&existing, "original").unwrap();

        let mgr = SnapshotManager::new();
        mgr.record_file_before_edit("ses_1", "msg_1", &existing);
        mgr.record_file_before_edit("ses_1", "msg_1", &created);

        fs::write(&existing, "modified").unwrap();
        fs::write(&created, "new file").unwrap();

        let restored = mgr.restore_snapshot("ses_1", "msg_1", &dir);
        assert_eq!(restored.len(), 2);
        assert_eq!(fs::read_to_string(&existing).unwrap(), "original");
        assert!(!created.exists());
        let _ = fs::remove_dir_all(dir);
    }
}
