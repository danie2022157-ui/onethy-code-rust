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

pub fn hook_event_matches(configured: &str, runtime_event: &str) -> bool {
    let normalize = |raw: &str| -> String {
        match raw.trim().to_ascii_lowercase().as_str() {
            "before_prompt" | "pre_prompt" | "userpromptsubmit" | "user_prompt_submit" => {
                "before_prompt".to_string()
            }
            "before_tool" | "pre_tool" | "pretooluse" | "pre_tool_use" => "before_tool".to_string(),
            "after_tool" | "post_tool" | "posttooluse" | "post_tool_use" => "after_tool".to_string(),
            "after_prompt" | "post_prompt" | "stop" | "session_idle" => "after_prompt".to_string(),
            "session_start" | "sessionstart" => "session_start".to_string(),
            other => other.to_string(),
        }
    };
    normalize(configured) == normalize(runtime_event)
}

fn hook_tool_matches(hook: &Value, payload: &Value) -> bool {
    let matcher = hook
        .get("tool")
        .or_else(|| hook.get("matcher"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "*");
    let Some(matcher) = matcher else {
        return true;
    };
    let Some(tool_name) = payload.get("tool").and_then(Value::as_str) else {
        return true;
    };
    matcher
        .split('|')
        .map(str::trim)
        .any(|pat| pat.eq_ignore_ascii_case(tool_name))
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
        if !hook_event_matches(ev, event_name) {
            continue;
        }
        if !hook_tool_matches(hook, payload) {
            continue;
        }
        let cmd_str = hook["command"].as_str().unwrap_or("").trim();
        if cmd_str.is_empty() {
            continue;
        }
        let id = hook["id"].as_str().unwrap_or("hook").to_string();
        let res = execute_hook_command(cmd_str, payload, workspace).await;
        let blocked = res.1 == 2
            || serde_json::from_str::<Value>(res.2.trim())
                .ok()
                .and_then(|v| v.get("block").and_then(Value::as_bool))
                .unwrap_or(false);
        results.push(json!({
            "id": id,
            "event": event_name,
            "ok": res.0,
            "exitCode": res.1,
            "blocked": blocked,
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
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_canonical_and_alias_hook_events_and_tool_filters() {
        assert!(hook_event_matches("PreToolUse", "before_tool"));
        assert!(hook_event_matches("PostToolUse", "after_tool"));
        assert!(hook_event_matches("UserPromptSubmit", "before_prompt"));
        assert!(hook_event_matches("Stop", "after_prompt"));
        assert!(!hook_event_matches("PreToolUse", "after_tool"));

        let hook = json!({ "tool": "shell|write_file" });
        assert!(hook_tool_matches(&hook, &json!({ "tool": "shell" })));
        assert!(hook_tool_matches(&hook, &json!({ "tool": "write_file" })));
        assert!(!hook_tool_matches(&hook, &json!({ "tool": "read_file" })));
    }

    #[tokio::test]
    async fn before_tool_hook_with_exit_2_sets_blocked_flag() {
        let ws = std::env::temp_dir();
        let hooks = vec![json!({
            "id": "guard-shell",
            "event": "PreToolUse",
            "tool": "shell",
            "enabled": true,
            "command": "Write-Output 'command denied'; exit 2"
        })];
        let results = run_matching_hooks(
            &hooks,
            "before_tool",
            &json!({ "tool": "shell" }),
            &ws,
        )
        .await;
        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["blocked"], true);
        assert_eq!(results[0]["exitCode"], 2);
    }
}
