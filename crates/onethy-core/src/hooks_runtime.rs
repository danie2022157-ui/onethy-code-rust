use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

#[derive(Debug, Clone)]
pub struct GuiPluginEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub panel_path: Option<PathBuf>,
    pub script_path: Option<PathBuf>,
    pub scope: String,
}

impl GuiPluginEntry {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "description": self.description,
            "version": self.version,
            "hasPanel": self.panel_path.is_some(),
            "hasScript": self.script_path.is_some(),
            "panelUrl": self.panel_path.as_ref().map(|_| format!("/api/experimental/gui-plugins/{}/panel", self.id)),
            "scope": self.scope,
        })
    }
}

pub fn discover_gui_plugins(custom_root: &Path, workspace: Option<&Path>) -> Vec<GuiPluginEntry> {
    let mut roots: Vec<(PathBuf, &str)> = Vec::new();
    if let Some(ws) = workspace {
        roots.push((ws.join(".onethy").join("plugins"), "workspace"));
        roots.push((ws.join("plugins"), "workspace"));
    }
    roots.push((custom_root.join("plugins"), "global"));
    if let Some(cfg) = dirs::config_dir() {
        roots.push((cfg.join("omnicode").join("plugins"), "global"));
        roots.push((cfg.join("onethycode").join("plugins"), "global"));
    }

    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (dir, scope) in roots {
        if !dir.is_dir() {
            continue;
        }
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_dir() {
                let manifest = path.join("plugin.json");
                let panel = path.join("panel.html");
                let script = ["index.js", "index.mjs", "plugin.js"]
                    .iter()
                    .map(|f| path.join(f))
                    .find(|p| p.is_file());
                if manifest.is_file() || panel.is_file() || script.is_some() {
                    let val: Value = fs::read_to_string(&manifest)
                        .ok()
                        .and_then(|s| serde_json::from_str(&s).ok())
                        .unwrap_or_else(|| json!({}));
                    let fallback = path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or("plugin")
                        .to_string();
                    let id = val["id"].as_str().unwrap_or(&fallback).to_string();
                    if seen.insert(id.clone()) {
                        out.push(GuiPluginEntry {
                            id: id.clone(),
                            name: val["name"].as_str().unwrap_or(&id).to_string(),
                            description: val["description"].as_str().unwrap_or("").to_string(),
                            version: val["version"].as_str().unwrap_or("0.1.0").to_string(),
                            panel_path: panel.is_file().then_some(panel),
                            script_path: script,
                            scope: scope.to_string(),
                        });
                    }
                }
            }
        }
    }
    out
}

pub async fn run_matching_hooks(
    hooks: &[Value],
    event_name: &str,
    payload: &Value,
    workspace: &Path,
) -> Vec<Value> {
    let mut results = Vec::new();
    for hook in hooks {
        let enabled = hook["enabled"].as_bool().unwrap_or(true);
        if !enabled {
            continue;
        }
        let ev = hook["event"].as_str().unwrap_or("");
        if !ev.eq_ignore_ascii_case(event_name) {
            continue;
        }
        let cmd_str = hook["command"].as_str().unwrap_or("").trim();
        if cmd_str.is_empty() {
            continue;
        }
        let id = hook["id"].as_str().unwrap_or("hook").to_string();
        let res = execute_hook_command(cmd_str, payload, workspace).await;
        results.push(json!({
            "id": id,
            "event": event_name,
            "ok": res.0,
            "exitCode": res.1,
            "output": res.2,
        }));
    }
    results
}

pub async fn execute_hook_command(command: &str, payload: &Value, workspace: &Path) -> (bool, i32, String) {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoProfile", "-Command", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-lc", command]);
        c
    };
    cmd.current_dir(workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let Ok(mut child) = cmd.spawn() else {
        return (false, -1, "failed to spawn hook command".to_string());
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.to_string().as_bytes()).await;
    }
    match tokio::time::timeout(Duration::from_secs(15), child.wait_with_output()).await {
        Ok(Ok(out)) => {
            let code = out.status.code().unwrap_or(-1);
            let combined = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            (out.status.success(), code, combined.chars().take(2000).collect())
        }
        Ok(Err(e)) => (false, -1, e.to_string()),
        Err(_) => (false, -1, "hook command timed out (15s)".to_string()),
    }
}
