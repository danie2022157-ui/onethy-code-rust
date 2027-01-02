use crate::{
    ensure_approval, first_str, resolve_workspace_path, run_process, truncate_output,
    EngineToolBridge, Tool, ToolContext, ToolError, ToolExecutionResult,
};
use async_trait::async_trait;
use onethy_protocol::ToolDefinition;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::sync::Arc;

pub fn register_extended_tools(reg: &mut crate::ToolRegistry) {
    // Exposed compact super-tools
    reg.register(BoxedTool::new(PatchTool));
    reg.register(BoxedTool::new(WebFetchTool));
    reg.register(BoxedTool::new(WebSearchTool));
    reg.register(BoxedTool::new(QuestionTool));
    reg.register(BoxedTool::new(SkillTool));
    reg.register(BoxedTool::new(SubagentTool));
    reg.register(BoxedTool::new(TodoWriteTool));
    reg.register(BoxedTool::new(GenerateImageTool));
    reg.register(BoxedTool::new(DesktopControlTool));
    reg.register(BoxedTool::new(GitSuperTool));
    reg.register(BoxedTool::new(ScheduleSuperTool));
    reg.register(BoxedTool::new(McpSuperTool));
    reg.register(BoxedTool::new(OmniSuperTool));

    // Legacy granular aliases (hidden from definitions(), still callable via call())
    reg.register_hidden(BoxedTool::new(TerminalTool));
    reg.register_hidden(BoxedTool::new(SessionRenameTool));
    reg.register_hidden(BoxedTool::new(SessionMoveTool));
    reg.register_hidden(BoxedTool::new(WorktreeCreateTool));
    reg.register_hidden(BoxedTool::new(WorktreeListTool));
    reg.register_hidden(BoxedTool::new(WorktreeRemoveTool));
    reg.register_hidden(BoxedTool::new(ModelsTool));
    reg.register_hidden(BoxedTool::new(ListMcpResourcesTool));
    reg.register_hidden(BoxedTool::new(ReadMcpResourceTool));
    reg.register_hidden(BoxedTool::new(ScheduleCreateTool));
    reg.register_hidden(BoxedTool::new(ScheduleListTool));
    reg.register_hidden(BoxedTool::new(SchedulePauseTool));
    reg.register_hidden(BoxedTool::new(ScheduleResumeTool));
    reg.register_hidden(BoxedTool::new(ScheduleDeleteTool));
    reg.register_hidden(BoxedTool::new(OmniMemoryTool));
    reg.register_hidden(BoxedTool::new(OmniCheckpointTool));
    reg.register_hidden(BoxedTool::new(OmniCommitTool));
    reg.register_hidden(BoxedTool::new(OmniMissionTool));
    reg.register_hidden(BoxedTool::new(OmniBusTool));
    reg.register_hidden(BoxedTool::new(OmniIntelligenceTool));
    reg.register_hidden(BoxedTool::new(OmniMcpTool));
    reg.register_hidden(BoxedTool::new(OmniHealTool));
}

struct GitSuperTool;
#[async_trait]
impl Tool for GitSuperTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "git".to_string(),
            description: "Inspect git status/diff, create conventional commits or checkpoints, and manage isolated git worktrees.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["status", "diff", "commit", "checkpoint", "worktree_create", "worktree_list", "worktree_remove"]
                    },
                    "message": { "type": "string", "description": "Commit message (for commit; omit to inspect staged diff)." },
                    "label": { "type": "string", "description": "Checkpoint label (for checkpoint save)." },
                    "save": { "type": "boolean", "description": "Set true with checkpoint to persist a snapshot." },
                    "name": { "type": "string", "description": "Worktree name (for worktree_create)." },
                    "branch": { "type": "string", "description": "Branch name (for worktree_create)." },
                    "directory": { "type": "string", "description": "Worktree directory (for worktree_remove)." },
                    "force": { "type": "boolean", "description": "Force remove worktree." }
                },
                "required": ["action"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        match first_str(&args, &["action"])? {
            "status" => run_process("git", &["status", "--short"], &ctx.workspace_dir).await,
            "diff" => run_process("git", &["diff"], &ctx.workspace_dir).await,
            "commit" => {
                if args.get("message").and_then(Value::as_str).is_some() {
                    ensure_approval(ctx, "git_commit", &args).await?;
                }
                OmniCommitTool.execute(args, ctx).await
            }
            "checkpoint" => {
                let mut mapped = args.clone();
                let save = args.get("save").and_then(Value::as_bool).unwrap_or(args.get("label").is_some());
                mapped["action"] = json!(if save { "save" } else { "status" });
                OmniCheckpointTool.execute(mapped, ctx).await
            }
            "worktree_create" => {
                ensure_approval(ctx, "worktree_create", &args).await?;
                WorktreeCreateTool.execute(args, ctx).await
            }
            "worktree_list" => WorktreeListTool.execute(args, ctx).await,
            "worktree_remove" => {
                ensure_approval(ctx, "worktree_remove", &args).await?;
                WorktreeRemoveTool.execute(args, ctx).await
            }
            other => Err(ToolError::InvalidArgs(format!("unknown git action `{other}`"))),
        }
    }
}

struct ScheduleSuperTool;
#[async_trait]
impl Tool for ScheduleSuperTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "schedule".to_string(),
            description: "Create, list, pause, resume, or delete persistent one-shot (`in`/`at`) or recurring (`every`/`cron`) session automation schedules.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["create", "list", "pause", "resume", "delete"] },
                    "id": { "type": "string", "description": "Schedule ID (for pause/resume/delete)." },
                    "name": { "type": "string", "description": "Schedule label (for create)." },
                    "when": { "type": "object", "description": "Timing config: {in/at/every/cron} (for create)." },
                    "prompt": { "type": "string", "description": "Prompt to trigger (for create)." }
                },
                "required": ["action"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let action = first_str(&args, &["action"])?.to_string();
        if !matches!(action.as_str(), "create" | "list" | "pause" | "resume" | "delete") {
            return Err(ToolError::InvalidArgs(format!("unknown schedule action `{action}`")));
        }
        let bridge = require_bridge(ctx, "schedule")?;
        let res = bridge
            .schedule_op(&action, ctx.session_id.as_deref(), args)
            .await
            .map_err(ToolError::Execution)?;
        Ok(ToolExecutionResult {
            output: serde_json::to_string_pretty(&res).unwrap_or_default(),
            is_error: false,
        })
    }
}

struct McpSuperTool;
#[async_trait]
impl Tool for McpSuperTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "mcp".to_string(),
            description: "Inspect configured/connected MCP servers (`status`/`list_resources`) or read metadata for a server resource (`read_resource`).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["status", "list_resources", "read_resource"] },
                    "server": { "type": "string", "description": "MCP server name (for read_resource)." },
                    "uri": { "type": "string", "description": "Resource URI (for read_resource)." }
                },
                "required": ["action"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        match first_str(&args, &["action"])? {
            "status" | "list_resources" => ListMcpResourcesTool.execute(args, ctx).await,
            "read_resource" => ReadMcpResourceTool.execute(args, ctx).await,
            other => Err(ToolError::InvalidArgs(format!("unknown mcp action `{other}`"))),
        }
    }
}

struct OmniSuperTool;
#[async_trait]
impl Tool for OmniSuperTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "omni".to_string(),
            description: "Workspace & session orchestration super-tool: `mission` (persistent task plans), `bus` (inter-session messaging), `heal` (auto project checks/tests), `search` (fast lexical workspace search), `session_rename`, `session_move`, `models` (search connected model catalog).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "module": {
                        "type": "string",
                        "enum": ["mission", "bus", "heal", "search", "session_rename", "session_move", "models"]
                    },
                    "action": { "type": "string", "description": "Sub-action for mission (create|list|get|update_task|complete) or bus (broadcast|read|list_sessions)." },
                    "id": { "type": "string" },
                    "title": { "type": "string", "description": "Mission or session title." },
                    "directory": { "type": "string", "description": "Target directory (for session_move)." },
                    "tasks": { "type": "array", "items": { "type": "object" } },
                    "task_index": { "type": "integer" },
                    "status": { "type": "string" },
                    "message": { "type": "string" },
                    "channel": { "type": "string" },
                    "command": { "type": "string", "description": "Optional explicit check/test command (for heal)." },
                    "query": { "type": "string", "description": "Search query (for search or models)." }
                },
                "required": ["module"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        match first_str(&args, &["module"])? {
            "mission" => OmniMissionTool.execute(args, ctx).await,
            "bus" => OmniBusTool.execute(args, ctx).await,
            "heal" => {
                ensure_approval(ctx, "omni_heal", &args).await?;
                OmniHealTool.execute(args, ctx).await
            }
            "search" => OmniIntelligenceTool.execute(args, ctx).await,
            "session_rename" => SessionRenameTool.execute(args, ctx).await,
            "session_move" => SessionMoveTool.execute(args, ctx).await,
            "models" => ModelsTool.execute(args, ctx).await,
            other => Err(ToolError::InvalidArgs(format!("unknown omni module `{other}`"))),
        }
    }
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
            description: "Spawn and execute a child agent session in the workspace and return its result. Always set `description` to a short 3-5 word title of the delegated task; it is shown as the subagent card title in chat.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "agent": { "type": "string", "description": "Agent id to delegate to (e.g. omni, planner, browser). Omit to inherit the parent session agent." },
                    "prompt": { "type": "string", "description": "Full instructions for the child agent." },
                    "description": { "type": "string", "description": "Short 3-5 word title of the delegated task, shown in chat (e.g. 'revisar o login')." }
                },
                "required": ["prompt", "description"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        // Empty agent = inherit the parent session agent (resolved in engine).
        let agent = args.get("agent").and_then(Value::as_str).unwrap_or("");
        // `description` is the short card title, never the prompt when a
        // prompt exists; only legacy calls without prompt fall back to it.
        let prompt = first_str(&args, &["prompt", "description"])?;
        let description = args
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|d| !d.is_empty() && *d != prompt);
        let bridge = require_bridge(ctx, "subagent")?;
        let output = bridge
            .run_subagent(
                ctx.session_id.as_deref(),
                agent,
                prompt,
                description,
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
        crate::desktop_control::tool_definition()
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        crate::desktop_control::execute_tool(args, &ctx.workspace_dir).await
    }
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
            always_allowed: Arc::new(RwLock::new(BTreeSet::new())),
            approval: None,
            session_id: None,
            active_model: None,
            bridge: None,
            browser: None,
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
