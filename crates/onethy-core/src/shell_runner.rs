use chrono::Utc;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Mutex;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const DEFAULT_OUTPUT_LIMIT: usize = 65_536;

struct ShellMutableState {
    status: String,
    exit: Option<i32>,
    signal: Option<String>,
    completed: Option<i64>,
}

struct ShellEntry {
    id: String,
    command: String,
    cwd: String,
    shell: String,
    file: PathBuf,
    pid: Option<u32>,
    metadata: Value,
    started: i64,
    state: Arc<RwLock<ShellMutableState>>,
    abort: Mutex<Option<tokio::task::AbortHandle>>,
}

impl ShellEntry {
    fn to_info(&self) -> Value {
        let state = self.state.read().expect("shell state lock");
        let mut time = json!({ "started": self.started });
        if let Some(completed) = state.completed {
            time["completed"] = json!(completed);
        }
        let mut info = json!({
            "id": self.id,
            "status": state.status,
            "command": self.command,
            "cwd": self.cwd,
            "shell": self.shell,
            "file": self.file.to_string_lossy(),
            "metadata": self.metadata,
            "time": time,
        });
        if let Some(pid) = self.pid {
            info["pid"] = json!(pid);
        }
        if let Some(exit) = state.exit {
            info["exit"] = json!(exit);
        }
        if let Some(signal) = &state.signal {
            info["signal"] = json!(signal);
        }
        info
    }
}

pub struct ShellManager {
    shells: RwLock<BTreeMap<String, Arc<ShellEntry>>>,
}

impl Default for ShellManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellManager {
    pub fn new() -> Self {
        Self {
            shells: RwLock::new(BTreeMap::new()),
        }
    }

    pub async fn create(
        &self,
        default_cwd: &Path,
        command: String,
        cwd: Option<String>,
        timeout_ms: Option<u64>,
        metadata: Option<Value>,
    ) -> Result<Value, String> {
        let id = format!("sh_{}", uuid::Uuid::new_v4().simple());
        let resolved_cwd = cwd.unwrap_or_else(|| default_cwd.to_string_lossy().to_string());
        let shell_exe = if cfg!(windows) {
            "powershell.exe".to_string()
        } else {
            "/bin/sh".to_string()
        };
        let capture_path = std::env::temp_dir().join(format!("onethy-shell-{id}.log"));
        fs::write(&capture_path, b"").map_err(|e| format!("failed to create capture file: {e}"))?;

        let mut cmd = Command::new(&shell_exe);
        if cfg!(windows) {
            cmd.args(["-NoLogo", "-NoProfile", "-Command", &command]);
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);
        } else {
            cmd.args(["-c", &command]);
        }
        cmd.current_dir(&resolved_cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn shell command: {e}"))?;
        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let started = Utc::now().timestamp_millis();

        let state = Arc::new(RwLock::new(ShellMutableState {
            status: "running".to_string(),
            exit: None,
            signal: None,
            completed: None,
        }));

        let entry = Arc::new(ShellEntry {
            id: id.clone(),
            command,
            cwd: resolved_cwd,
            shell: shell_exe,
            file: capture_path.clone(),
            pid,
            metadata: metadata.unwrap_or_else(|| json!({})),
            started,
            state: Arc::clone(&state),
            abort: Mutex::new(None),
        });

        let task_state = Arc::clone(&state);
        let task_file = capture_path;
        let join = tokio::spawn(async move {
            let out_handle = stdout.map(|mut reader| {
                let path = task_file.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    while let Ok(n) = reader.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        append_bytes(&path, &buf[..n]);
                    }
                })
            });
            let err_handle = stderr.map(|mut reader| {
                let path = task_file.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    while let Ok(n) = reader.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        append_bytes(&path, &buf[..n]);
                    }
                })
            });

            let wait_result = if let Some(ms) = timeout_ms {
                match tokio::time::timeout(Duration::from_millis(ms), child.wait()).await {
                    Ok(res) => Ok(res),
                    Err(_) => {
                        let _ = child.kill().await;
                        Err(())
                    }
                }
            } else {
                Ok(child.wait().await)
            };

            if let Some(h) = out_handle {
                let _ = h.await;
            }
            if let Some(h) = err_handle {
                let _ = h.await;
            }

            let mut guard = task_state.write().expect("shell state write");
            guard.completed = Some(Utc::now().timestamp_millis());
            match wait_result {
                Ok(Ok(status)) => {
                    guard.status = "exited".to_string();
                    guard.exit = status.code();
                    tracing::info!("[shell] Exited exit={:?}", guard.exit);
                }
                Ok(Err(e)) => {
                    guard.status = "exited".to_string();
                    guard.exit = Some(-1);
                    tracing::warn!("[shell] Wait failed: {e}");
                }
                Err(()) => {
                    guard.status = "timeout".to_string();
                    guard.signal = Some("SIGTERM".to_string());
                    tracing::warn!("[shell] Timed out and killed");
                }
            }
        });

        *entry.abort.lock().await = Some(join.abort_handle());
        let snapshot = entry.to_info();
        tracing::info!(
            "[shell] Spawned id={} cwd={} cmd={}",
            id,
            entry.cwd,
            entry.command
        );
        self.shells
            .write()
            .expect("shells lock")
            .insert(id, entry);
        Ok(snapshot)
    }

    pub fn list(&self) -> Vec<Value> {
        self.shells
            .read()
            .expect("shells lock")
            .values()
            .filter(|e| e.state.read().expect("state").status == "running")
            .map(|e| e.to_info())
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<Value> {
        self.shells
            .read()
            .expect("shells lock")
            .get(id)
            .map(|e| e.to_info())
    }

    pub fn output(&self, id: &str, cursor: usize, limit: Option<usize>) -> Option<Value> {
        let entry = self.shells.read().expect("shells lock").get(id).cloned()?;
        let max_bytes = limit.unwrap_or(DEFAULT_OUTPUT_LIMIT).max(1);
        let mut file = fs::File::open(&entry.file).ok()?;
        let total_size = file.metadata().ok().map(|m| m.len() as usize).unwrap_or(0);
        let start = cursor.min(total_size);
        let to_read = (total_size - start).min(max_bytes);
        let mut buf = vec![0u8; to_read];
        if to_read > 0 {
            let _ = file.seek(SeekFrom::Start(start as u64));
            let n = file.read(&mut buf).unwrap_or(0);
            buf.truncate(n);
        }
        let next_cursor = start + buf.len();
        Some(json!({
            "output": String::from_utf8_lossy(&buf),
            "cursor": next_cursor,
            "size": total_size,
            "truncated": next_cursor < total_size,
        }))
    }

    pub async fn remove(&self, id: &str) -> bool {
        let removed = self.shells.write().expect("shells lock").remove(id);
        let Some(entry) = removed else {
            return false;
        };
        if let Some(abort) = entry.abort.lock().await.take() {
            abort.abort();
        }
        {
            let mut guard = entry.state.write().expect("shell state write");
            if guard.status == "running" {
                guard.status = "killed".to_string();
                guard.completed = Some(Utc::now().timestamp_millis());
            }
        }
        let _ = fs::remove_file(&entry.file);
        true
    }
}

fn append_bytes(path: &Path, chunk: &[u8]) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(chunk);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn shell_runner_captures_output_and_pages_by_cursor() {
        let mgr = ShellManager::new();
        let cmd = if cfg!(windows) {
            "Write-Output 'hello-onethy-shell'".to_string()
        } else {
            "echo hello-onethy-shell".to_string()
        };
        let created = mgr
            .create(&std::env::temp_dir(), cmd, None, Some(10_000), None)
            .await
            .unwrap();
        let id = created["id"].as_str().unwrap().to_string();

        for _ in 0..40 {
            if let Some(info) = mgr.get(&id) {
                if info["status"] != "running" {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let first = mgr.output(&id, 0, Some(5)).unwrap();
        assert_eq!(first["truncated"], true);
        let next = first["cursor"].as_u64().unwrap() as usize;
        let rest = mgr.output(&id, next, Some(1024)).unwrap();
        let combined = format!(
            "{}{}",
            first["output"].as_str().unwrap(),
            rest["output"].as_str().unwrap()
        );
        assert!(combined.contains("hello-onethy-shell"), "got: {combined}");
        assert_eq!(rest["truncated"], false);
        assert!(mgr.remove(&id).await);
        assert!(mgr.get(&id).is_none());
    }
}
