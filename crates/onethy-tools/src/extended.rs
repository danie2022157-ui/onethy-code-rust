use crate::{
    first_str, resolve_workspace_path, run_process, truncate_output, EngineToolBridge, Tool,
    ToolContext, ToolError, ToolExecutionResult,
};
use async_trait::async_trait;
use onethy_protocol::ToolDefinition;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use tokio::process::Command;

pub fn register_extended_tools(reg: &mut crate::ToolRegistry) {
    reg.register(BoxedTool::new(PatchTool));
    reg.register(BoxedTool::new(TerminalTool));
    reg.register(BoxedTool::new(WebFetchTool));
    reg.register(BoxedTool::new(WebSearchTool));
    reg.register(BoxedTool::new(QuestionTool));
    reg.register(BoxedTool::new(SkillTool));
    reg.register(BoxedTool::new(SubagentTool));
    reg.register(BoxedTool::new(TodoWriteTool));
    reg.register(BoxedTool::new(WebBrowserTool));
    reg.register(BoxedTool::new(GenerateImageTool));
    reg.register(BoxedTool::new(SessionRenameTool));
    reg.register(BoxedTool::new(SessionMoveTool));
    reg.register(BoxedTool::new(WorktreeCreateTool));
    reg.register(BoxedTool::new(WorktreeListTool));
    reg.register(BoxedTool::new(WorktreeRemoveTool));
    reg.register(BoxedTool::new(ModelsTool));
    reg.register(BoxedTool::new(ListMcpResourcesTool));
    reg.register(BoxedTool::new(ReadMcpResourceTool));
    reg.register(BoxedTool::new(ScheduleCreateTool));
    reg.register(BoxedTool::new(ScheduleListTool));
    reg.register(BoxedTool::new(SchedulePauseTool));
    reg.register(BoxedTool::new(ScheduleResumeTool));
    reg.register(BoxedTool::new(ScheduleDeleteTool));
    reg.register(BoxedTool::new(OmniMemoryTool));
    reg.register(BoxedTool::new(OmniCheckpointTool));
    reg.register(BoxedTool::new(OmniCommitTool));
    reg.register(BoxedTool::new(OmniMissionTool));
    reg.register(BoxedTool::new(OmniBusTool));
    reg.register(BoxedTool::new(OmniIntelligenceTool));
    reg.register(BoxedTool::new(OmniMcpTool));
    reg.register(BoxedTool::new(OmniHealTool));
    reg.register(BoxedTool::new(DesktopControlTool));
}

struct BoxedTool;
impl BoxedTool {
    #[allow(clippy::new_ret_no_self)]
    fn new<T: Tool + 'static>(t: T) -> Arc<dyn Tool> {
        Arc::new(t)
    }
}

fn require_bridge(ctx: &ToolContext, tool: &str) -> Result<Arc<dyn EngineToolBridge>, ToolError> {
    ctx.bridge
        .as_ref()
        .map(Arc::clone)
        .ok_or_else(|| ToolError::Execution(format!("engine bridge unavailable for `{tool}`")))
}

struct PatchTool;
#[async_trait]
impl Tool for PatchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "patch".to_string(),
            description: "Apply structured search/replace or full-file edits across one or more files.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "patchText": { "type": "string" },
                    "files": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string" },
                                "action": { "type": "string", "enum": ["add", "update", "delete"] },
                                "content": { "type": "string" },
                                "target": { "type": "string" },
                                "replacement": { "type": "string" }
                            },
                            "required": ["path"]
                        }
                    }
                }
            }),
            requires_approval: true,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let mut applied = Vec::new();
        if let Some(files) = args.get("files").and_then(Value::as_array) {
            for item in files {
                let raw_path = first_str(item, &["path", "filePath", "file_path"])?;
                let action = item.get("action").and_then(Value::as_str).unwrap_or("update");
                let target_path = resolve_workspace_path(&ctx.workspace_dir, raw_path)?;
                match action {
                    "delete" => {
                        if target_path.exists() {
                            fs::remove_file(&target_path).map_err(|e| ToolError::Execution(e.to_string()))?;
                        }
                        applied.push(format!("deleted {raw_path}"));
                    }
                    "add" => {
                        let content = item.get("content").and_then(Value::as_str).unwrap_or("");
                        if let Some(parent) = target_path.parent() {
                            fs::create_dir_all(parent).map_err(|e| ToolError::Execution(e.to_string()))?;
                        }
                        fs::write(&target_path, content).map_err(|e| ToolError::Execution(e.to_string()))?;
                        applied.push(format!("added {raw_path}"));
                    }
                    _ => {
                        if let (Some(target), Some(replacement)) = (
                            item.get("target").and_then(Value::as_str),
                            item.get("replacement").and_then(Value::as_str),
                        ) {
                            let cur = fs::read_to_string(&target_path).map_err(|e| ToolError::Execution(e.to_string()))?;
                            fs::write(&target_path, cur.replace(target, replacement))
                                .map_err(|e| ToolError::Execution(e.to_string()))?;
                            applied.push(format!("updated {raw_path}"));
                        } else if let Some(content) = item.get("content").and_then(Value::as_str) {
                            fs::write(&target_path, content).map_err(|e| ToolError::Execution(e.to_string()))?;
                            applied.push(format!("wrote {raw_path}"));
                        }
                    }
                }
            }
            return Ok(ToolExecutionResult {
                output: applied.join("\n"),
                is_error: false,
            });
        }

        if let Some(patch_text) = args.get("patchText").and_then(Value::as_str) {
            let summary = apply_patch_text(patch_text, &ctx.workspace_dir)?;
            return Ok(ToolExecutionResult {
                output: summary,
                is_error: false,
            });
        }

        Err(ToolError::InvalidArgs("missing `files` or `patchText`".to_string()))
    }
}

fn apply_patch_text(patch_text: &str, workspace_dir: &std::path::Path) -> Result<String, ToolError> {
    let lines: Vec<&str> = patch_text.lines().collect();
    let mut i = 0usize;
    let mut applied = Vec::new();

    while i < lines.len() {
        let line = lines[i].trim_end_matches('\r');
        if line == "*** Begin Patch" || line == "*** End Patch" || line.is_empty() {
            i += 1;
            continue;
        }
        if let Some(raw_path) = line.strip_prefix("*** Add File:") {
            let rel = raw_path.trim();
            let target = resolve_workspace_path(workspace_dir, rel)?;
            i += 1;
            let mut body_lines = Vec::new();
            while i < lines.len() {
                let l = lines[i].trim_end_matches('\r');
                if l.starts_with("*** ") {
                    break;
                }
                if let Some(content_line) = l.strip_prefix('+') {
                    body_lines.push(content_line);
                } else {
                    body_lines.push(l);
                }
                i += 1;
            }
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| ToolError::Execution(e.to_string()))?;
            }
            let mut content = body_lines.join("\n");
            if !content.is_empty() {
                content.push('\n');
            }
            fs::write(&target, content).map_err(|e| ToolError::Execution(e.to_string()))?;
            applied.push(format!("A {rel}"));
            continue;
        }
        if let Some(raw_path) = line.strip_prefix("*** Delete File:") {
            let rel = raw_path.trim();
            let target = resolve_workspace_path(workspace_dir, rel)?;
            if target.exists() {
                fs::remove_file(&target).map_err(|e| ToolError::Execution(e.to_string()))?;
            }
            applied.push(format!("D {rel}"));
            i += 1;
            continue;
        }
        if let Some(raw_path) = line.strip_prefix("*** Update File:") {
            let rel = raw_path.trim();
            let target = resolve_workspace_path(workspace_dir, rel)?;
            i += 1;
            let mut move_to: Option<String> = None;
            if i < lines.len() {
                if let Some(dest) = lines[i].trim_end_matches('\r').strip_prefix("*** Move to:") {
                    move_to = Some(dest.trim().to_string());
                    i += 1;
                }
            }
            let mut hunks: Vec<(Vec<String>, Vec<String>)> = Vec::new();
            let mut cur_old: Vec<String> = Vec::new();
            let mut cur_new: Vec<String> = Vec::new();
            let mut in_hunk = false;
            while i < lines.len() {
                let l = lines[i].trim_end_matches('\r');
                if l.starts_with("*** ") && l != "*** End of File" {
                    break;
                }
                if l == "*** End of File" {
                    i += 1;
                    continue;
                }
                if l.starts_with("@@") {
                    if in_hunk && (!cur_old.is_empty() || !cur_new.is_empty()) {
                        hunks.push((std::mem::take(&mut cur_old), std::mem::take(&mut cur_new)));
                    }
                    in_hunk = true;
                    i += 1;
                    continue;
                }
                if !in_hunk && (l.starts_with('-') || l.starts_with('+') || l.starts_with(' ')) {
                    in_hunk = true;
                }
                if in_hunk {
                    if let Some(rem) = l.strip_prefix('-') {
                        cur_old.push(rem.to_string());
                    } else if let Some(add) = l.strip_prefix('+') {
                        cur_new.push(add.to_string());
                    } else if let Some(ctx_line) = l.strip_prefix(' ') {
                        cur_old.push(ctx_line.to_string());
                        cur_new.push(ctx_line.to_string());
                    } else {
                        cur_old.push(l.to_string());
                        cur_new.push(l.to_string());
                    }
                }
                i += 1;
            }
            if in_hunk && (!cur_old.is_empty() || !cur_new.is_empty()) {
                hunks.push((cur_old, cur_new));
            }

            let original = fs::read_to_string(&target).map_err(|e| {
                ToolError::Execution(format!("failed to read `{rel}` for patch: {e}"))
            })?;
            let uses_crlf = original.contains("\r\n");
            let ends_nl = original.ends_with('\n');
            let mut file_lines: Vec<String> = original
                .split('\n')
                .map(|s| s.strip_suffix('\r').unwrap_or(s).to_string())
                .collect();
            if ends_nl && file_lines.last().is_some_and(String::is_empty) {
                file_lines.pop();
            }

            for (old_chunk, new_chunk) in hunks {
                if old_chunk.is_empty() {
                    file_lines.extend(new_chunk);
                    continue;
                }
                let pos = find_chunk_pos(&file_lines, &old_chunk).ok_or_else(|| {
                    ToolError::Execution(format!(
                        "patch hunk did not match in `{rel}` (first line: {:?})",
                        old_chunk.first().map(String::as_str).unwrap_or("")
                    ))
                })?;
                file_lines.splice(pos..pos + old_chunk.len(), new_chunk);
            }

            let sep = if uses_crlf { "\r\n" } else { "\n" };
            let mut next = file_lines.join(sep);
            if ends_nl && !next.is_empty() {
                next.push_str(sep);
            }
            if let Some(dest_rel) = move_to {
                let dest = resolve_workspace_path(workspace_dir, &dest_rel)?;
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent).map_err(|e| ToolError::Execution(e.to_string()))?;
                }
                fs::write(&dest, next).map_err(|e| ToolError::Execution(e.to_string()))?;
                if dest != target && target.exists() {
                    let _ = fs::remove_file(&target);
                }
                applied.push(format!("M {dest_rel}"));
            } else {
                fs::write(&target, next).map_err(|e| ToolError::Execution(e.to_string()))?;
                applied.push(format!("M {rel}"));
            }
            continue;
        }
        i += 1;
    }

    if applied.is_empty() {
        return Err(ToolError::InvalidArgs(
            "patchText did not contain any recognized `*** Add File:`, `*** Update File:`, or `*** Delete File:` sections".to_string(),
        ));
    }
    Ok(format!("Success. Updated the following files:\n{}", applied.join("\n")))
}

fn find_chunk_pos(haystack: &[String], needle: &[String]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    if let Some(pos) = haystack.windows(needle.len()).position(|w| w == needle) {
        return Some(pos);
    }
    haystack.windows(needle.len()).position(|w| {
        w.iter()
            .zip(needle.iter())
            .all(|(a, b)| a.trim_end() == b.trim_end())
    })
}

struct TerminalTool;
#[async_trait]
impl Tool for TerminalTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "terminal".to_string(),
            description: "Inspect available shells or run an interactive command in a workspace terminal.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["run", "profiles"] },
                    "command": { "type": "string" }
                }
            }),
            requires_approval: true,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let action = args.get("action").and_then(Value::as_str).unwrap_or("run");
        if action == "profiles" {
            return Ok(ToolExecutionResult {
                output: json!([
                    { "id": "powershell", "label": "PowerShell", "shell": "powershell.exe" },
                    { "id": "cmd", "label": "Command Prompt", "shell": "cmd.exe" }
                ])
                .to_string(),
                is_error: false,
            });
        }
        let command = first_str(&args, &["command", "input"])?;
        if cfg!(windows) {
            run_process("powershell.exe", &["-NoProfile", "-Command", command], &ctx.workspace_dir).await
        } else {
            run_process("sh", &["-lc", command], &ctx.workspace_dir).await
        }
    }
}

struct WebFetchTool;
#[async_trait]
impl Tool for WebFetchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "webfetch".to_string(),
            description: "Fetch content from an HTTP or HTTPS URL and extract readable text.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "format": { "type": "string", "enum": ["text", "html", "markdown"] }
                },
                "required": ["url"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let url = first_str(&args, &["url"])?;
        let format = args.get("format").and_then(Value::as_str).unwrap_or("text");
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
            .build()
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        let resp = client
            .get(url)
            .header("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,text/plain;q=0.8,*/*;q=0.7")
            .header("Accept-Language", "pt-BR,pt;q=0.9,en-US;q=0.8,en;q=0.7")
            .send()
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        let status = resp.status();
        let body = resp.text().await.map_err(|e| ToolError::Execution(e.to_string()))?;
        let text = if format == "html" { body } else { strip_html_tags(&body) };
        if !status.is_success() {
            let summary = format!("HTTP {status} fetching {url}\n{}", truncate_output(text));
            return Ok(ToolExecutionResult {
                output: truncate_output(summary),
                is_error: true,
            });
        }
        Ok(ToolExecutionResult {
            output: truncate_output(text),
            is_error: false,
        })
    }
}

struct WebSearchTool;
#[async_trait]
impl Tool for WebSearchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "websearch".to_string(),
            description: "Search the web via DuckDuckGo Lite without Node dependencies.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "query": { "type": "string" } },
                "required": ["query"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let query = first_str(&args, &["query", "q"])?;
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .user_agent("Mozilla/5.0 OnethyCode")
            .build()
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        let resp = client
            .get("https://lite.duckduckgo.com/lite/")
            .query(&[("q", query)])
            .send()
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        let body = resp.text().await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolExecutionResult {
            output: truncate_output(strip_html_tags(&body)),
            is_error: false,
        })
    }
}

struct QuestionTool;
#[async_trait]
impl Tool for QuestionTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "question".to_string(),
            description: "Ask the user an interactive clarifying question/form and wait for their answer.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "question": { "type": "string" },
                    "options": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["question"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let q = first_str(&args, &["question", "prompt"])?;
        let options: Vec<String> = args
            .get("options")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let bridge = require_bridge(ctx, "question")?;
        let sid = ctx.session_id.as_deref().unwrap_or("global");
        let answer = bridge
            .ask_form(sid, q, options)
            .await
            .map_err(ToolError::Execution)?;
        Ok(ToolExecutionResult {
            output: serde_json::to_string_pretty(&answer).unwrap_or_default(),
            is_error: false,
        })
    }
}

struct SkillTool;
#[async_trait]
impl Tool for SkillTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "skill".to_string(),
            description: "Load a skill definition (SKILL.md) by name from global or workspace customization folders.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": ["name"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let name = first_str(&args, &["name", "skill"])?;
        let custom_root = onethy_storage::default_config_dir();
        match onethy_storage::v2_store::WindowsCustomizations::find_skill_v2(
            &custom_root,
            Some(&ctx.workspace_dir),
            name,
        ) {
            Ok(found) => Ok(ToolExecutionResult {
                output: truncate_output(found.content),
                is_error: false,
            }),
            Err(suggestions) => {
                let msg = if suggestions.is_empty() {
                    format!("Skill `{name}` not found.")
                } else {
                    format!(
                        "Skill `{name}` not found. Similar skills: {}",
                        suggestions.join(", ")
                    )
                };
                Ok(ToolExecutionResult {
                    output: msg,
                    is_error: true,
                })
            }
        }
    }
}

struct SubagentTool;
#[async_trait]
impl Tool for SubagentTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "subagent".to_string(),
            description: "Spawn and execute a child agent session in the workspace and return its result.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "agent": { "type": "string" },
                    "prompt": { "type": "string" },
                    "description": { "type": "string" }
                },
                "required": ["prompt"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let agent = args.get("agent").and_then(Value::as_str).unwrap_or("coder");
        let prompt = first_str(&args, &["prompt", "description"])?;
        let bridge = require_bridge(ctx, "subagent")?;
        let output = bridge
            .run_subagent(
                ctx.session_id.as_deref(),
                agent,
                prompt,
                &ctx.workspace_dir,
                ctx.active_model.as_ref(),
            )
            .await
            .map_err(ToolError::Execution)?;
        Ok(ToolExecutionResult {
            output: truncate_output(output),
            is_error: false,
        })
    }
}

struct TodoWriteTool;
#[async_trait]
impl Tool for TodoWriteTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "todowrite".to_string(),
            description: "Create and update the structured task checklist for the current session.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "todos": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": { "type": "string" },
                                "status": { "type": "string", "enum": ["pending", "in_progress", "completed", "cancelled"] }
                            },
                            "required": ["content", "status"]
                        }
                    }
                },
                "required": ["todos"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let todos = args.get("todos").and_then(Value::as_array).cloned().unwrap_or_default();
        Ok(ToolExecutionResult {
            output: json!({ "updated": todos.len(), "todos": todos }).to_string(),
            is_error: false,
        })
    }
}

struct WebBrowserTool;
#[async_trait]
impl Tool for WebBrowserTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "web_browser".to_string(),
            description: "Control OnethyCode's native CDP browser (open, navigate, back, forward, reload, stop, tabs, new_tab, switch_tab, close_tab, close, snapshot, find, click, hover, drag, fill, type, fill_form, select, press, scroll, wait, evaluate, console, network, storage, viewport, screenshot, pdf, dialog, handoff).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "open", "navigate", "back", "forward", "reload", "stop",
                            "tabs", "new_tab", "switch_tab", "close_tab", "close",
                            "snapshot", "find", "click", "hover", "drag", "fill", "type",
                            "fill_form", "select", "press", "scroll", "wait", "evaluate",
                            "console", "network", "storage", "viewport", "screenshot",
                            "pdf", "dialog", "handoff"
                        ]
                    },
                    "url": { "type": "string" },
                    "selector": { "type": "string" },
                    "ref": { "type": "string" },
                    "startRef": { "type": "string" },
                    "endRef": { "type": "string" },
                    "text": { "type": "string" },
                    "key": { "type": "string" },
                    "direction": { "type": "string" },
                    "amount": { "type": "integer" },
                    "width": { "type": "integer" },
                    "height": { "type": "integer" },
                    "expression": { "type": "string" },
                    "fields": { "type": "array" },
                    "values": { "type": "array" },
                    "onlyErrors": { "type": "boolean" },
                    "accept": { "type": "boolean" },
                    "reason": { "type": "string" },
                    "message": { "type": "string" },
                    "tab_id": { "type": "string" },
                    "tabID": { "type": "string" }
                },
                "required": ["action"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let action = first_str(&args, &["action"])?;
        let tab_id = args.get("tabID").or_else(|| args.get("tab_id")).and_then(Value::as_str);
        match action {
            "open" | "navigate" => {
                let url = first_str(&args, &["url"])?;
                let tab = ctx.browser.navigate(url, tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: serde_json::to_string_pretty(&tab).unwrap_or_default(), is_error: false })
            }
            "back" => {
                let tab = ctx.browser.go_back(tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: serde_json::to_string_pretty(&tab).unwrap_or_default(), is_error: false })
            }
            "forward" => {
                let tab = ctx.browser.go_forward(tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: serde_json::to_string_pretty(&tab).unwrap_or_default(), is_error: false })
            }
            "reload" => {
                let tab = ctx.browser.reload(tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: serde_json::to_string_pretty(&tab).unwrap_or_default(), is_error: false })
            }
            "stop" => {
                ctx.browser.stop(tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: "stopped".to_string(), is_error: false })
            }
            "tabs" => {
                let tabs = ctx.browser.list_tabs().await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: serde_json::to_string_pretty(&tabs).unwrap_or_default(), is_error: false })
            }
            "new_tab" => {
                let tab = ctx.browser.new_tab(args.get("url").and_then(Value::as_str)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: serde_json::to_string_pretty(&tab).unwrap_or_default(), is_error: false })
            }
            "switch_tab" => {
                let id = first_str(&args, &["tabID", "tab_id", "tabId"])?;
                let tab = ctx.browser.select_tab(id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: serde_json::to_string_pretty(&tab).unwrap_or_default(), is_error: false })
            }
            "close_tab" => {
                let tabs = ctx.browser.close_tab(tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: serde_json::to_string_pretty(&tabs).unwrap_or_default(), is_error: false })
            }
            "close" => {
                ctx.browser.close_browser().await;
                Ok(ToolExecutionResult { output: "closed".to_string(), is_error: false })
            }
            "snapshot" => {
                let snap = ctx.browser.snapshot(tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: truncate_output(snap), is_error: false })
            }
            "find" => {
                let q = first_str(&args, &["text", "query"])?;
                let res = ctx.browser.find_text(q, tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: truncate_output(res.to_string()), is_error: false })
            }
            "click" => {
                let sel = first_str(&args, &["ref", "selector"])?;
                let status = ctx.browser.click(sel, tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: status.clone(), is_error: status == "not_found" })
            }
            "hover" => {
                let sel = first_str(&args, &["ref", "selector"])?;
                let status = ctx.browser.hover(sel, tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: status.clone(), is_error: status == "not_found" })
            }
            "drag" => {
                let s = first_str(&args, &["startRef"])?;
                let e = first_str(&args, &["endRef"])?;
                let status = ctx.browser.drag(s, e, tab_id).await.map_err(|err| ToolError::Execution(err.to_string()))?;
                Ok(ToolExecutionResult { output: status.clone(), is_error: status == "not_found" })
            }
            "fill" | "type" => {
                let sel = first_str(&args, &["ref", "selector"])?;
                let txt = first_str(&args, &["text", "value"])?;
                let submit = args.get("submit").and_then(Value::as_bool).unwrap_or(false);
                let status = ctx.browser.type_advanced(sel, txt, submit, tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: status.clone(), is_error: status == "not_found" })
            }
            "fill_form" => {
                let fields = args.get("fields").and_then(Value::as_array).ok_or_else(|| ToolError::InvalidArgs("fields required".to_string()))?;
                let res = ctx.browser.fill_form(fields, tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: res.to_string(), is_error: false })
            }
            "select" => {
                let sel = first_str(&args, &["ref", "selector"])?;
                let values: Vec<String> = args.get("values").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(ToString::to_string).collect()).unwrap_or_default();
                let status = ctx.browser.select_option(sel, &values, tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: status.clone(), is_error: status == "not_found" })
            }
            "press" => {
                let key = first_str(&args, &["key"])?;
                ctx.browser.press_key(key, tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: format!("pressed {key}"), is_error: false })
            }
            "scroll" => {
                let dir = args.get("direction").and_then(Value::as_str).unwrap_or("down");
                let amt = args.get("amount").and_then(Value::as_i64).unwrap_or(500) as i32;
                let res = ctx.browser.scroll(dir, amt, tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: res.to_string(), is_error: false })
            }
            "wait" => {
                let txt = args.get("text").and_then(Value::as_str);
                let gone = args.get("textGone").and_then(Value::as_str);
                let secs = args.get("time").and_then(Value::as_f64).unwrap_or(1.0);
                let res = ctx.browser.wait_for(txt, gone, secs, tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: res, is_error: false })
            }
            "evaluate" => {
                let expr = first_str(&args, &["expression", "script", "function"])?;
                let res = ctx.browser.evaluate_on_ref(expr, args.get("ref").and_then(Value::as_str), tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: truncate_output(res.to_string()), is_error: false })
            }
            "console" => {
                let only_errors = args.get("onlyErrors").and_then(Value::as_bool).unwrap_or(false);
                let items = ctx.browser.console_messages(tab_id, only_errors).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: truncate_output(serde_json::to_string_pretty(&items).unwrap_or_default()), is_error: false })
            }
            "network" => {
                let filter = args.get("urlContains").and_then(Value::as_str);
                let items = ctx.browser.network_requests(tab_id, filter).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: truncate_output(serde_json::to_string_pretty(&items).unwrap_or_default()), is_error: false })
            }
            "storage" => {
                let data = ctx.browser.get_storage(tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: truncate_output(data.to_string()), is_error: false })
            }
            "viewport" => {
                let w = args.get("width").and_then(Value::as_u64).unwrap_or(1280) as u32;
                let h = args.get("height").and_then(Value::as_u64).unwrap_or(800) as u32;
                ctx.browser.set_viewport(w, h, false, tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: format!("viewport set to {w}x{h}"), is_error: false })
            }
            "screenshot" => {
                let path = ctx.browser.screenshot(tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: format!("Screenshot saved to {}", path.display()), is_error: false })
            }
            "pdf" => {
                let path = ctx.browser.pdf_save(tab_id, false, true).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: format!("PDF saved to {}", path.display()), is_error: false })
            }
            "dialog" => {
                let accept = args.get("accept").and_then(Value::as_bool).unwrap_or(true);
                ctx.browser.handle_dialog(accept, args.get("text").and_then(Value::as_str), tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: "dialog handled".to_string(), is_error: false })
            }
            "handoff" => {
                let reason = args.get("reason").and_then(Value::as_str).unwrap_or("manual");
                let msg = args.get("message").and_then(Value::as_str).unwrap_or("Please take over in the native browser.");
                let val = ctx.browser.request_handoff(reason, msg, tab_id);
                Ok(ToolExecutionResult { output: val.to_string(), is_error: false })
            }
            other => Err(ToolError::InvalidArgs(format!("unknown web_browser action `{other}`"))),
        }
    }
}

struct GenerateImageTool;
#[async_trait]
impl Tool for GenerateImageTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "generate_image".to_string(),
            description: "Generate or edit images using a connected image generation model (OpenAI gpt-image/dall-e, Google Gemini/Imagen, OpenRouter, xAI Grok, or free fallback) and display them directly inline in the chat. Optionally saves generated image(s) to `outputPath`.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "prompt": {
                        "type": "string",
                        "description": "Detailed visual description of the image to generate or edit instructions."
                    },
                    "model": {
                        "type": "string",
                        "description": "Optional image model ref ('provider/model' or model ID). When omitted, automatically selects the best connected image model."
                    },
                    "aspect": {
                        "type": "string",
                        "enum": ["1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3"],
                        "description": "Optional aspect ratio (default '1:1')."
                    },
                    "resolution": {
                        "type": "string",
                        "enum": ["1K", "2K", "4K"],
                        "description": "Optional size tier."
                    },
                    "count": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 4,
                        "description": "Number of images to generate (1..4, default 1)."
                    },
                    "referenceImages": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional local image file paths to use as edit sources or style/subject references."
                    },
                    "outputPath": {
                        "type": "string",
                        "description": "Optional workspace-relative or absolute file path where the generated image should also be saved."
                    },
                    "output_path": {
                        "type": "string",
                        "description": "Alias for outputPath."
                    }
                },
                "required": ["prompt"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let _prompt = first_str(&args, &["prompt"])?;
        let bridge = require_bridge(ctx, "generate_image")?;
        let res = bridge
            .generate_image(args, &ctx.workspace_dir)
            .await
            .map_err(ToolError::Execution)?;
        Ok(ToolExecutionResult {
            output: serde_json::to_string(&res).unwrap_or_default(),
            is_error: false,
        })
    }
}

struct SessionRenameTool;
#[async_trait]
impl Tool for SessionRenameTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "session_rename".to_string(),
            description: "Rename the active session.".to_string(),
            input_schema: json!({ "type": "object", "properties": { "title": { "type": "string" } }, "required": ["title"] }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let title = first_str(&args, &["title"])?;
        let sid = ctx.session_id.as_deref().ok_or_else(|| ToolError::Execution("missing active session_id".into()))?;
        let bridge = require_bridge(ctx, "session_rename")?;
        let res = bridge.rename_session(sid, title).await.map_err(ToolError::Execution)?;
        Ok(ToolExecutionResult { output: res, is_error: false })
    }
}

struct SessionMoveTool;
#[async_trait]
impl Tool for SessionMoveTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "session_move".to_string(),
            description: "Move the current session to another workspace directory.".to_string(),
            input_schema: json!({ "type": "object", "properties": { "directory": { "type": "string" } }, "required": ["directory"] }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let dir = first_str(&args, &["directory"])?;
        let sid = ctx.session_id.as_deref().ok_or_else(|| ToolError::Execution("missing active session_id".into()))?;
        let bridge = require_bridge(ctx, "session_move")?;
        let res = bridge.move_session(sid, dir).await.map_err(ToolError::Execution)?;
        Ok(ToolExecutionResult { output: res, is_error: false })
    }
}

struct WorktreeCreateTool;
#[async_trait]
impl Tool for WorktreeCreateTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "worktree_create".to_string(),
            description: "Create a named git worktree for isolated edits.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "name": { "type": "string" }, "branch": { "type": "string" } },
                "required": ["name"]
            }),
            requires_approval: true,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let name = first_str(&args, &["name"])?;
        let branch = args.get("branch").and_then(Value::as_str).unwrap_or(name);
        let wt_path = ctx.workspace_dir.join(".onethy").join("worktrees").join(name);
        if let Some(parent) = wt_path.parent() {
            fs::create_dir_all(parent).map_err(|e| ToolError::Execution(e.to_string()))?;
        }
        let path_str = wt_path.to_string_lossy().to_string();
        run_process("git", &["worktree", "add", "-b", branch, &path_str], &ctx.workspace_dir).await
    }
}

struct WorktreeListTool;
#[async_trait]
impl Tool for WorktreeListTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "worktree_list".to_string(),
            description: "List git worktrees in the current repository.".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        }
    }
    async fn execute(&self, _args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        run_process("git", &["worktree", "list", "--porcelain"], &ctx.workspace_dir).await
    }
}

struct WorktreeRemoveTool;
#[async_trait]
impl Tool for WorktreeRemoveTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "worktree_remove".to_string(),
            description: "Remove a git worktree by directory path.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "directory": { "type": "string" }, "force": { "type": "boolean" } },
                "required": ["directory"]
            }),
            requires_approval: true,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let dir = first_str(&args, &["directory", "path"])?;
        if args.get("force").and_then(Value::as_bool).unwrap_or(false) {
            run_process("git", &["worktree", "remove", "--force", dir], &ctx.workspace_dir).await
        } else {
            run_process("git", &["worktree", "remove", dir], &ctx.workspace_dir).await
        }
    }
}

struct ModelsTool;
#[async_trait]
impl Tool for ModelsTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "models".to_string(),
            description: "Search available models across connected providers in the catalog.".to_string(),
            input_schema: json!({ "type": "object", "properties": { "query": { "type": "string" } } }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let query = args.get("query").and_then(Value::as_str);
        let bridge = require_bridge(ctx, "models")?;
        let val = bridge.search_models(query).await.map_err(ToolError::Execution)?;
        Ok(ToolExecutionResult {
            output: truncate_output(serde_json::to_string_pretty(&val).unwrap_or_default()),
            is_error: false,
        })
    }
}

struct ListMcpResourcesTool;
#[async_trait]
impl Tool for ListMcpResourcesTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "list_mcp_resources".to_string(),
            description: "List connected MCP servers and resources.".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        }
    }
    async fn execute(&self, _args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let bridge = require_bridge(ctx, "list_mcp_resources")?;
        let val = bridge.list_mcp_info(&ctx.workspace_dir).await.map_err(ToolError::Execution)?;
        Ok(ToolExecutionResult {
            output: serde_json::to_string_pretty(&val).unwrap_or_default(),
            is_error: false,
        })
    }
}

struct ReadMcpResourceTool;
#[async_trait]
impl Tool for ReadMcpResourceTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "read_mcp_resource".to_string(),
            description: "Read metadata and status for a configured MCP server/URI.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "server": { "type": "string" }, "uri": { "type": "string" } },
                "required": ["server", "uri"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let server = first_str(&args, &["server"])?;
        let uri = first_str(&args, &["uri"])?;
        let bridge = require_bridge(ctx, "read_mcp_resource")?;
        let val = bridge.list_mcp_info(&ctx.workspace_dir).await.map_err(ToolError::Execution)?;
        Ok(ToolExecutionResult {
            output: json!({ "server": server, "uri": uri, "servers": val }).to_string(),
            is_error: false,
        })
    }
}

macro_rules! bridge_schedule_tool {
    ($struct_name:ident, $tool_id:expr, $action:expr, $desc:expr, $schema:expr) => {
        struct $struct_name;
        #[async_trait]
        impl Tool for $struct_name {
            fn definition(&self) -> ToolDefinition {
                ToolDefinition {
                    name: $tool_id.to_string(),
                    description: $desc.to_string(),
                    input_schema: $schema,
                    requires_approval: false,
                }
            }
            async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
                let bridge = require_bridge(ctx, $tool_id)?;
                let res = bridge
                    .schedule_op($action, ctx.session_id.as_deref(), args)
                    .await
                    .map_err(ToolError::Execution)?;
                Ok(ToolExecutionResult {
                    output: serde_json::to_string_pretty(&res).unwrap_or_default(),
                    is_error: false,
                })
            }
        }
    };
}

bridge_schedule_tool!(
    ScheduleCreateTool,
    "schedule_create",
    "create",
    "Create a one-shot (`in`/`at`) or recurring (`every`/`cron`) session automation schedule.",
    json!({
        "type": "object",
        "properties": {
            "name": { "type": "string" },
            "when": { "type": "object" },
            "prompt": { "type": "string" }
        },
        "required": ["prompt"]
    })
);
bridge_schedule_tool!(
    ScheduleListTool,
    "schedule_list",
    "list",
    "List persisted session automation schedules.",
    json!({ "type": "object", "properties": {} })
);
bridge_schedule_tool!(
    SchedulePauseTool,
    "schedule_pause",
    "pause",
    "Pause an active session automation schedule by id.",
    json!({ "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"] })
);
bridge_schedule_tool!(
    ScheduleResumeTool,
    "schedule_resume",
    "resume",
    "Resume a paused session automation schedule by id.",
    json!({ "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"] })
);
bridge_schedule_tool!(
    ScheduleDeleteTool,
    "schedule_delete",
    "delete",
    "Delete a session automation schedule permanently by id.",
    json!({ "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"] })
);

struct OmniBusTool;
#[async_trait]
impl Tool for OmniBusTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "omni_bus".to_string(),
            description: "Broadcast or read inter-session coordination messages (`broadcast`, `read`, `list_sessions`).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["broadcast", "read", "list_sessions"] },
                    "message": { "type": "string" },
                    "channel": { "type": "string" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("read")
            .to_string();
        let bridge = require_bridge(ctx, "omni_bus")?;
        let res = bridge
            .bus_op(&action, ctx.session_id.as_deref(), args)
            .await
            .map_err(ToolError::Execution)?;
        Ok(ToolExecutionResult {
            output: serde_json::to_string_pretty(&res).unwrap_or_default(),
            is_error: false,
        })
    }
}

struct OmniMcpTool;
#[async_trait]
impl Tool for OmniMcpTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "omni_mcp".to_string(),
            description: "Inspect configured and connected MCP servers in the current workspace.".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        }
    }
    async fn execute(&self, _args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let bridge = require_bridge(ctx, "omni_mcp")?;
        let res = bridge.list_mcp_info(&ctx.workspace_dir).await.map_err(ToolError::Execution)?;
        Ok(ToolExecutionResult {
            output: serde_json::to_string_pretty(&res).unwrap_or_default(),
            is_error: false,
        })
    }
}

struct OmniMissionTool;
#[async_trait]
impl Tool for OmniMissionTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "omni_mission".to_string(),
            description: "Manage persistent multi-step mission plans stored in `.omnicode/missions/`.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["create", "list", "get", "update_task", "complete"] },
                    "id": { "type": "string" },
                    "title": { "type": "string" },
                    "tasks": { "type": "array", "items": { "type": "object" } },
                    "task_index": { "type": "integer" },
                    "status": { "type": "string" }
                }
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let dir = ctx.workspace_dir.join(".omnicode").join("missions");
        fs::create_dir_all(&dir).map_err(|e| ToolError::Execution(e.to_string()))?;
        let action = args.get("action").and_then(Value::as_str).unwrap_or("list");

        match action {
            "create" => {
                let id = args
                    .get("id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("mis_{}", uuid::Uuid::new_v4().simple()));
                let title = args.get("title").and_then(Value::as_str).unwrap_or("Mission");
                let tasks = args.get("tasks").and_then(Value::as_array).cloned().unwrap_or_default();
                let doc = json!({
                    "id": id,
                    "title": title,
                    "status": "active",
                    "tasks": tasks,
                    "updated_at": chrono::Utc::now().timestamp_millis()
                });
                let path = dir.join(format!("{id}.json"));
                fs::write(&path, serde_json::to_string_pretty(&doc).unwrap_or_default())
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: doc.to_string(), is_error: false })
            }
            "list" => {
                let mut list = Vec::new();
                for entry in fs::read_dir(&dir).map_err(|e| ToolError::Execution(e.to_string()))?.flatten() {
                    let p = entry.path();
                    if p.extension().and_then(|s| s.to_str()) == Some("json") {
                        if let Ok(raw) = fs::read_to_string(&p) {
                            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                                list.push(val);
                            }
                        }
                    }
                }
                Ok(ToolExecutionResult { output: serde_json::to_string_pretty(&list).unwrap_or_default(), is_error: false })
            }
            "get" => {
                let id = first_str(&args, &["id"])?;
                let path = dir.join(format!("{id}.json"));
                let raw = fs::read_to_string(&path).map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: raw, is_error: false })
            }
            "update_task" | "complete" => {
                let id = first_str(&args, &["id"])?;
                let path = dir.join(format!("{id}.json"));
                let raw = fs::read_to_string(&path).map_err(|e| ToolError::Execution(e.to_string()))?;
                let mut doc: Value = serde_json::from_str(&raw).map_err(|e| ToolError::Execution(e.to_string()))?;
                if action == "complete" {
                    doc["status"] = json!("completed");
                } else if let Some(idx) = args.get("task_index").and_then(Value::as_u64).map(|n| n as usize) {
                    if let Some(tasks) = doc.get_mut("tasks").and_then(Value::as_array_mut) {
                        if let Some(task) = tasks.get_mut(idx) {
                            let st = args.get("status").and_then(Value::as_str).unwrap_or("completed");
                            task["status"] = json!(st);
                        }
                    }
                }
                doc["updated_at"] = json!(chrono::Utc::now().timestamp_millis());
                fs::write(&path, serde_json::to_string_pretty(&doc).unwrap_or_default())
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: doc.to_string(), is_error: false })
            }
            other => Err(ToolError::InvalidArgs(format!("unknown omni_mission action `{other}`"))),
        }
    }
}

struct OmniHealTool;
#[async_trait]
impl Tool for OmniHealTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "omni_heal".to_string(),
            description: "Run project checks/tests automatically (Cargo, Bun, or custom command) and return structured diagnostics.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "command": { "type": "string" } }
            }),
            requires_approval: true,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        if dirs::home_dir().is_some_and(|h| h == ctx.workspace_dir) {
            return Ok(ToolExecutionResult {
                output: json!({
                    "passed": false,
                    "error": "Workspace is the user home directory; open a project directory or pass an explicit command."
                })
                .to_string(),
                is_error: true,
            });
        }
        let explicit = args.get("command").and_then(Value::as_str);
        let (cmd_label, result) = if let Some(cmd) = explicit {
            let res = if cfg!(windows) {
                run_process("powershell.exe", &["-NoProfile", "-Command", cmd], &ctx.workspace_dir).await?
            } else {
                run_process("sh", &["-lc", cmd], &ctx.workspace_dir).await?
            };
            (cmd.to_string(), res)
        } else if ctx.workspace_dir.join("Cargo.toml").is_file() {
            let check_target = std::env::temp_dir().join("onethy-heal-target");
            let check_target_str = check_target.to_string_lossy().to_string();
            let res = run_process(
                "cargo",
                &["check", "--workspace", "--target-dir", &check_target_str],
                &ctx.workspace_dir,
            )
            .await?;
            ("cargo check --workspace".to_string(), res)
        } else if ctx.workspace_dir.join("package.json").is_file() {
            let res = run_process("bun", &["test"], &ctx.workspace_dir).await?;
            ("bun test".to_string(), res)
        } else {
            return Ok(ToolExecutionResult {
                output: json!({ "passed": false, "error": "No Cargo.toml, package.json, or explicit command specified." }).to_string(),
                is_error: true,
            });
        };

        Ok(ToolExecutionResult {
            output: json!({
                "passed": !result.is_error,
                "command": cmd_label,
                "output": result.output
            })
            .to_string(),
            is_error: result.is_error,
        })
    }
}

struct DesktopControlTool;
#[async_trait]
impl Tool for DesktopControlTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "desktop_control".to_string(),
            description: "Inspect and interact with native Windows GUI windows (`status`, `list-windows`, `focus`, `screenshot`, `send-keys`).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["status", "list-windows", "focus", "screenshot", "send-keys"] },
                    "title": { "type": "string" },
                    "keys": { "type": "string" },
                    "path": { "type": "string" }
                },
                "required": ["action"]
            }),
            requires_approval: true,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        if !cfg!(windows) {
            return Err(ToolError::Execution("desktop_control currently targets Windows".to_string()));
        }
        let action = first_str(&args, &["action"])?;
        let script = match action {
            "status" => json!({ "platform": "windows", "backend": "native-win32" }).to_string(),
            "list-windows" => {
                run_ps_silent(
                    "Get-Process | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object Id, ProcessName, MainWindowTitle | ConvertTo-Json -Compress",
                )
                .await?
            }
            "focus" => {
                let title = first_str(&args, &["title"])?.replace('\'', "''");
                run_ps_silent(&format!(
                    "$p = Get-Process | Where-Object {{ $_.MainWindowTitle -like '*{title}*' }} | Select-Object -First 1; if ($p) {{ Add-Type -AssemblyName Microsoft.VisualBasic; [Microsoft.VisualBasic.Interaction]::AppActivate($p.Id); 'focused' }} else {{ 'not_found' }}"
                ))
                .await?
            }
            "send-keys" => {
                let keys = first_str(&args, &["keys"])?.replace('\'', "''");
                run_ps_silent(&format!(
                    "Add-Type -AssemblyName System.Windows.Forms; [System.Windows.Forms.SendKeys]::SendWait('{keys}'); 'sent'"
                ))
                .await?
            }
            "screenshot" => {
                let out_path = args
                    .get("path")
                    .and_then(Value::as_str)
                    .map(|p| resolve_workspace_path(&ctx.workspace_dir, p))
                    .transpose()?
                    .unwrap_or_else(|| std::env::temp_dir().join(format!("onethy-desktop-{}.png", uuid::Uuid::new_v4())));
                let escaped = out_path.display().to_string().replace('\'', "''");
                run_ps_silent(&format!(
                    "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; $b=[System.Windows.Forms.SystemInformation]::VirtualScreen; $bmp=New-Object System.Drawing.Bitmap $b.Width,$b.Height; $g=[System.Drawing.Graphics]::FromImage($bmp); $g.CopyFromScreen($b.Left,$b.Top,0,0,$bmp.Size); $bmp.Save('{escaped}',[System.Drawing.Imaging.ImageFormat]::Png); $g.Dispose(); $bmp.Dispose(); '{escaped}'"
                ))
                .await?
            }
            other => return Err(ToolError::InvalidArgs(format!("unknown desktop_control action `{other}`"))),
        };
        Ok(ToolExecutionResult {
            output: truncate_output(script),
            is_error: false,
        })
    }
}

async fn run_ps_silent(script: &str) -> Result<String, ToolError> {
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-Command", script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().await.map_err(|e| ToolError::Execution(e.to_string()))?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if !out.status.success() {
        return Err(ToolError::Execution(if stderr.trim().is_empty() { stdout } else { stderr }));
    }
    Ok(stdout.trim().to_string())
}

struct OmniMemoryTool;
#[async_trait]
impl Tool for OmniMemoryTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "omni_memory".to_string(),
            description: "List, read, or write persistent OnethyCode memory bank markdown documents.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "read", "write"] },
                    "name": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["action"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let action = first_str(&args, &["action"])?;
        match action {
            "list" => {
                let items = ctx.memory_bank.list().map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: serde_json::to_string_pretty(&items).unwrap_or_default(), is_error: false })
            }
            "read" => {
                let name = first_str(&args, &["name"])?;
                match ctx.memory_bank.read(name).map_err(|e| ToolError::Execution(e.to_string()))? {
                    Some(doc) => Ok(ToolExecutionResult { output: doc.content, is_error: false }),
                    None => Ok(ToolExecutionResult { output: format!("Memory `{name}` not found."), is_error: true }),
                }
            }
            "write" => {
                let name = first_str(&args, &["name"])?;
                let content = first_str(&args, &["content"])?;
                let doc = ctx.memory_bank.write(name, content).map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult { output: format!("Saved memory `{}` ({} bytes)", doc.name, doc.content.len()), is_error: false })
            }
            other => Err(ToolError::InvalidArgs(format!("unknown omni_memory action `{other}`"))),
        }
    }
}

struct OmniCheckpointTool;
#[async_trait]
impl Tool for OmniCheckpointTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "omni_checkpoint".to_string(),
            description: "Create or list workspace git checkpoints.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "action": { "type": "string", "enum": ["status", "save"] }, "label": { "type": "string" } }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let action = args.get("action").and_then(Value::as_str).unwrap_or("status");
        if action == "save" {
            let dir = ctx.workspace_dir.join(".omnicode").join("checkpoints");
            fs::create_dir_all(&dir).map_err(|e| ToolError::Execution(e.to_string()))?;
            let label = args.get("label").and_then(Value::as_str).unwrap_or("checkpoint");
            let file = dir.join(format!("{}-{}.json", chrono::Utc::now().timestamp(), label.replace(' ', "_")));
            let status = run_process("git", &["status", "--short"], &ctx.workspace_dir).await?;
            fs::write(&file, json!({ "label": label, "git_status": status.output }).to_string())
                .map_err(|e| ToolError::Execution(e.to_string()))?;
            return Ok(ToolExecutionResult { output: format!("Checkpoint saved at {}", file.display()), is_error: false });
        }
        run_process("git", &["status", "--short"], &ctx.workspace_dir).await
    }
}

struct OmniCommitTool;
#[async_trait]
impl Tool for OmniCommitTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "omni_commit".to_string(),
            description: "Inspect staged git diff or create a conventional commit.".to_string(),
            input_schema: json!({ "type": "object", "properties": { "message": { "type": "string" } } }),
            requires_approval: true,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        if let Some(msg) = args.get("message").and_then(Value::as_str) {
            return run_process("git", &["commit", "-m", msg], &ctx.workspace_dir).await;
        }
        run_process("git", &["diff", "--cached"], &ctx.workspace_dir).await
    }
}

struct OmniIntelligenceTool;
#[async_trait]
impl Tool for OmniIntelligenceTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "omni_intelligence".to_string(),
            description: "Fast lexical search across workspace code and documentation.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "query": { "type": "string" } },
                "required": ["query"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let query = first_str(&args, &["query"])?;
        let root = ctx.workspace_dir.canonicalize().unwrap_or_else(|_| ctx.workspace_dir.clone());
        let mut hits = Vec::new();
        let mut scanned = 0usize;
        let walker = ignore::WalkBuilder::new(&root)
            .max_depth(Some(6))
            .filter_entry(|e| {
                let name = e.file_name().to_string_lossy();
                !matches!(
                    name.as_ref(),
                    "node_modules"
                        | "target"
                        | ".git"
                        | "AppData"
                        | ".cargo"
                        | ".rustup"
                        | ".gemini"
                        | ".cache"
                        | "dist"
                        | "build"
                )
            })
            .build();
        for entry in walker.flatten() {
            if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                continue;
            }
            if scanned >= 2_000 {
                break;
            }
            if entry.metadata().map(|m| m.len() > 512 * 1024).unwrap_or(true) {
                continue;
            }
            scanned += 1;
            let Ok(text) = fs::read_to_string(entry.path()) else {
                continue;
            };
            if text.contains(query) {
                let rel = entry.path().strip_prefix(&root).unwrap_or(entry.path()).to_string_lossy().replace('\\', "/");
                hits.push(rel);
                if hits.len() >= 40 {
                    break;
                }
            }
        }
        Ok(ToolExecutionResult { output: hits.join("\n"), is_error: false })
    }
}

fn strip_html_tags(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    let mut cleaned = String::with_capacity(input.len());
    let mut idx = 0usize;
    let bytes = input.as_bytes();
    let lower_bytes = lower.as_bytes();
    while idx < bytes.len() {
        if lower_bytes[idx..].starts_with(b"<!--") {
            if let Some(end_rel) = lower[idx + 4..].find("-->") {
                idx += 4 + end_rel + 3;
                cleaned.push(' ');
                continue;
            }
            break;
        }
        let mut skipped_block = false;
        for (open, close) in [
            ("<script", "</script>"),
            ("<style", "</style>"),
            ("<noscript", "</noscript>"),
        ] {
            if lower_bytes[idx..].starts_with(open.as_bytes()) {
                let next_byte = lower_bytes.get(idx + open.len()).copied();
                if matches!(next_byte, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')) {
                    if let Some(end_rel) = lower[idx..].find(close) {
                        idx += end_rel + close.len();
                    } else {
                        idx = bytes.len();
                    }
                    cleaned.push(' ');
                    skipped_block = true;
                    break;
                }
            }
        }
        if skipped_block {
            continue;
        }
        let ch = input[idx..].chars().next().unwrap_or(' ');
        cleaned.push(ch);
        idx += ch.len_utf8();
    }

    let mut out = String::with_capacity(cleaned.len());
    let mut in_tag = false;
    for ch in cleaned.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'");
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[allow(dead_code)]
fn _keep_path(_: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use onethy_browser::BrowserManager;
    use onethy_protocol::PermissionMode;
    use onethy_storage::GlobalMemoryBank;
    use std::collections::BTreeSet;
    use std::sync::RwLock;

    #[tokio::test]
    async fn omni_mission_crud_and_omni_heal_command() {
        let root = std::env::temp_dir().join(format!("onethy-ext-tools-{}", uuid::Uuid::new_v4()));
        let ws = root.join("ws");
        let mem = root.join("mem");
        fs::create_dir_all(&ws).unwrap();

        let ctx = ToolContext {
            workspace_dir: ws.clone(),
            permission_mode: PermissionMode::Autopilot,
            memory_bank: Arc::new(GlobalMemoryBank::new(mem).unwrap()),
            browser: Arc::new(BrowserManager::new_default()),
            always_allowed: Arc::new(RwLock::new(BTreeSet::new())),
            approval: None,
            session_id: None,
            active_model: None,
            bridge: None,
        };
        let registry = crate::ToolRegistry::new();

        let created = registry
            .call(
                "omni_mission",
                json!({ "action": "create", "id": "m1", "title": "Build Rust", "tasks": [{ "title": "Compile", "status": "pending" }] }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(created.output.contains("Build Rust"));

        let updated = registry
            .call(
                "omni_mission",
                json!({ "action": "update_task", "id": "m1", "task_index": 0, "status": "completed" }),
                &ctx,
            )
            .await
            .unwrap();
        assert!(updated.output.contains("completed"));

        let listed = registry.call("omni_mission", json!({ "action": "list" }), &ctx).await.unwrap();
        assert!(listed.output.contains("m1"));

        let heal = registry
            .call("omni_heal", json!({ "command": "echo heal-ok" }), &ctx)
            .await
            .unwrap();
        assert!(!heal.is_error);
        assert!(heal.output.contains("heal-ok"));

        let _ = fs::remove_dir_all(root);
    }
}
