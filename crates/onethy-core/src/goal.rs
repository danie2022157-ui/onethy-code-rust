use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalIteration {
    pub index: u32,
    pub timestamp: u64,
    pub status: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalRecord {
    pub id: String,
    pub session_id: String,
    pub workspace: String,
    pub objective: String,
    #[serde(default)]
    pub verify_command: Option<String>,
    pub max_iterations: u32,
    pub current_iteration: u32,
    pub status: String, // "running" | "paused" | "completed" | "failed" | "cancelled"
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default)]
    pub last_message: String,
    #[serde(default)]
    pub history: Vec<GoalIteration>,
}

pub struct GoalManager {
    path: PathBuf,
    goals: RwLock<Vec<GoalRecord>>,
}

impl GoalManager {
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("goals.json");
        let list: Vec<GoalRecord> = fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        Self {
            path,
            goals: RwLock::new(list),
        }
    }

    fn persist(&self) {
        let list = self.goals.read().map(|g| g.clone()).unwrap_or_default();
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(&list) {
            let _ = fs::write(&self.path, text);
        }
    }

    pub fn list(&self) -> Vec<GoalRecord> {
        self.goals.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn get(&self, id: &str) -> Option<GoalRecord> {
        self.goals.read().ok()?.iter().find(|g| g.id == id).cloned()
    }

    pub fn has_running_for_session(&self, session_id: &str) -> bool {
        self.goals
            .read()
            .ok()
            .is_some_and(|g| g.iter().any(|x| x.session_id == session_id && x.status == "running"))
    }

    pub fn set_status_for_session(&self, session_id: &str, status: &str, message: &str) -> usize {
        let count = if let Ok(mut g) = self.goals.write() {
            let ts = now_ms();
            let mut n = 0usize;
            for item in g.iter_mut() {
                if item.session_id == session_id && item.status == "running" {
                    item.status = status.to_string();
                    item.updated_at = ts;
                    item.last_message = message.to_string();
                    n += 1;
                }
            }
            n
        } else {
            0
        };
        if count > 0 {
            self.persist();
        }
        count
    }

    pub fn create(
        &self,
        session_id: &str,
        workspace: &str,
        objective: &str,
        verify_command: Option<String>,
        max_iterations: u32,
    ) -> GoalRecord {
        let ts = now_ms();
        let rec = GoalRecord {
            id: format!("goal_{}", uuid::Uuid::new_v4().simple()),
            session_id: session_id.to_string(),
            workspace: workspace.to_string(),
            objective: objective.trim().to_string(),
            verify_command: verify_command.filter(|s| !s.trim().is_empty()),
            max_iterations: max_iterations.clamp(1, 50),
            current_iteration: 0,
            status: "running".to_string(),
            created_at: ts,
            updated_at: ts,
            last_message: "Objetivo iniciado.".to_string(),
            history: Vec::new(),
        };
        if let Ok(mut g) = self.goals.write() {
            g.insert(0, rec.clone());
            g.truncate(100);
        }
        self.persist();
        rec
    }

    pub fn set_status(&self, id: &str, status: &str, message: Option<&str>) -> Option<GoalRecord> {
        let updated = if let Ok(mut g) = self.goals.write() {
            let item = g.iter_mut().find(|x| x.id == id)?;
            item.status = status.to_string();
            item.updated_at = now_ms();
            if let Some(m) = message {
                item.last_message = m.to_string();
            }
            Some(item.clone())
        } else {
            None
        };
        if updated.is_some() {
            self.persist();
        }
        updated
    }

    pub fn record_iteration(&self, id: &str, status: &str, summary: &str) -> Option<GoalRecord> {
        let updated = if let Ok(mut g) = self.goals.write() {
            let item = g.iter_mut().find(|x| x.id == id)?;
            item.current_iteration += 1;
            item.updated_at = now_ms();
            item.last_message = summary.to_string();
            item.history.push(GoalIteration {
                index: item.current_iteration,
                timestamp: item.updated_at,
                status: status.to_string(),
                summary: summary.to_string(),
            });
            Some(item.clone())
        } else {
            None
        };
        if updated.is_some() {
            self.persist();
        }
        updated
    }

    pub async fn run_verify_command(workspace: &Path, command: &str) -> Value {
        let mut cmd = if cfg!(windows) {
            let mut c = tokio::process::Command::new("powershell.exe");
            c.args(["-NoProfile", "-Command", command]);
            c
        } else {
            let mut c = tokio::process::Command::new("sh");
            c.args(["-lc", command]);
            c
        };
        cmd.current_dir(workspace)
            .stdin(std::process::Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        match tokio::time::timeout(std::time::Duration::from_secs(90), cmd.output()).await {
            Ok(Ok(out)) => {
                let code = out.status.code().unwrap_or(-1);
                let stdout = String::from_utf8_lossy(&out.stdout).chars().take(4000).collect::<String>();
                let stderr = String::from_utf8_lossy(&out.stderr).chars().take(4000).collect::<String>();
                json!({
                    "passed": out.status.success(),
                    "exitCode": code,
                    "stdout": stdout,
                    "stderr": stderr,
                })
            }
            Ok(Err(e)) => json!({ "passed": false, "exitCode": -1, "stderr": e.to_string() }),
            Err(_) => json!({ "passed": false, "exitCode": -1, "stderr": "verification command timed out" }),
        }
    }
}
