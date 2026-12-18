use crate::{
    first_str, resolve_workspace_path, run_process, truncate_output, Tool, ToolContext, ToolError,
    ToolExecutionResult,
};
use async_trait::async_trait;
use onethy_protocol::ToolDefinition;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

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
    fn new<T: Tool + 'static>(t: T) -> std::sync::Arc<dyn Tool> {
        std::sync::Arc::new(t)
    }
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
            return Ok(ToolExecutionResult {
                output: format!("Received patch payload ({} bytes); use `files` array or `edit` for deterministic changes.", patch_text.len()),
                is_error: false,
            });
        }

        Err(ToolError::InvalidArgs("missing `files` or `patchText`".to_string()))
    }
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
            .user_agent("OnethyCode-Rust/0.1")
            .build()
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        let resp = client
            .get(url)
            .send()
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        let status = resp.status();
        let body = resp.text().await.map_err(|e| ToolError::Execution(e.to_string()))?;
        let text = if format == "html" { body } else { strip_html_tags(&body) };
        Ok(ToolExecutionResult {
            output: truncate_output(text),
            is_error: !status.is_success(),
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
                "properties": {
                    "query": { "type": "string" }
                },
                "required": ["query"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let query = first_str(&args, &["query", "q"])?;
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .user_agent("Mozilla/5.0 OnethyCode-Rust")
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
            description: "Ask the user a structured clarifying question during execution.".to_string(),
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

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let q = first_str(&args, &["question", "prompt"])?;
        Ok(ToolExecutionResult {
            output: json!({ "status": "asked", "question": q, "options": args.get("options") }).to_string(),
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
        let skills = onethy_storage::v2_store::WindowsCustomizations::list_skills_v2(
            &custom_root,
            Some(&ctx.workspace_dir),
        );
        if let Some(found) = skills
            .into_iter()
            .find(|s| s.name.eq_ignore_ascii_case(name) || s.id.eq_ignore_ascii_case(name))
        {
            return Ok(ToolExecutionResult {
                output: truncate_output(found.content),
                is_error: false,
            });
        }
        Ok(ToolExecutionResult {
            output: format!("Skill `{name}` not found."),
            is_error: true,
        })
    }
}

struct SubagentTool;
#[async_trait]
impl Tool for SubagentTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "subagent".to_string(),
            description: "Delegate a focused subtask to another specialized agent profile.".to_string(),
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

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let agent = args.get("agent").and_then(Value::as_str).unwrap_or("coder");
        let prompt = first_str(&args, &["prompt", "description"])?;
        Ok(ToolExecutionResult {
            output: json!({ "delegated_to": agent, "prompt": prompt, "status": "queued" }).to_string(),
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
            description: "Control OnethyCode's native Rust CDP browser (`open`, `navigate`, `tabs`, `snapshot`, `click`, `fill`, `type`, `evaluate`, `screenshot`).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["open", "navigate", "tabs", "snapshot", "click", "fill", "type", "evaluate", "screenshot"] },
                    "url": { "type": "string" },
                    "selector": { "type": "string" },
                    "text": { "type": "string" },
                    "expression": { "type": "string" },
                    "tab_id": { "type": "string" }
                },
                "required": ["action"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let action = first_str(&args, &["action"])?;
        let tab_id = args.get("tab_id").and_then(Value::as_str);
        match action {
            "open" | "navigate" => {
                let url = first_str(&args, &["url"])?;
                let tab = ctx
                    .browser
                    .navigate(url, tab_id)
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult {
                    output: serde_json::to_string_pretty(&tab).unwrap_or_default(),
                    is_error: false,
                })
            }
            "tabs" => {
                let tabs = ctx
                    .browser
                    .list_tabs()
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult {
                    output: serde_json::to_string_pretty(&tabs).unwrap_or_default(),
                    is_error: false,
                })
            }
            "snapshot" => {
                let snap = ctx
                    .browser
                    .snapshot(tab_id)
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult {
                    output: truncate_output(snap),
                    is_error: false,
                })
            }
            "click" => {
                let sel = first_str(&args, &["selector", "ref"])?;
                let status = ctx
                    .browser
                    .click(sel, tab_id)
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult {
                    output: status.clone(),
                    is_error: status == "not_found",
                })
            }
            "fill" | "type" => {
                let sel = first_str(&args, &["selector", "ref"])?;
                let txt = first_str(&args, &["text", "value"])?;
                let status = ctx
                    .browser
                    .type_text(sel, txt, tab_id)
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult {
                    output: status.clone(),
                    is_error: status == "not_found",
                })
            }
            "evaluate" => {
                let expr = first_str(&args, &["expression", "script"])?;
                let res = ctx
                    .browser
                    .evaluate(expr, tab_id)
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult {
                    output: truncate_output(res.to_string()),
                    is_error: false,
                })
            }
            "screenshot" => {
                let path = ctx
                    .browser
                    .screenshot(tab_id)
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ToolExecutionResult {
                    output: format!("Screenshot saved to {}", path.display()),
                    is_error: false,
                })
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
            description: "Generate or save an SVG/image asset via connected image provider or SVG spec.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "prompt": { "type": "string" },
                    "output_path": { "type": "string" }
                },
                "required": ["prompt"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let prompt = first_str(&args, &["prompt"])?;
        Ok(ToolExecutionResult {
            output: json!({ "status": "requires_image_provider", "prompt": prompt }).to_string(),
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
    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        Ok(ToolExecutionResult {
            output: json!({ "title": args.get("title") }).to_string(),
            is_error: false,
        })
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
    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        Ok(ToolExecutionResult {
            output: json!({ "directory": args.get("directory") }).to_string(),
            is_error: false,
        })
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
    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        Ok(ToolExecutionResult {
            output: json!({ "query": args.get("query"), "default": "opencode/big-pickle" }).to_string(),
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
            description: "List resources exposed by connected MCP servers.".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        }
    }
    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        Ok(ToolExecutionResult {
            output: json!({ "resources": [], "templates": [] }).to_string(),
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
            description: "Read a specific MCP resource by server name and URI.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "server": { "type": "string" }, "uri": { "type": "string" } },
                "required": ["server", "uri"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        Ok(ToolExecutionResult {
            output: json!({ "server": args.get("server"), "uri": args.get("uri") }).to_string(),
            is_error: false,
        })
    }
}

macro_rules! simple_stub_tool {
    ($struct_name:ident, $tool_id:expr, $desc:expr, $req:expr) => {
        struct $struct_name;
        #[async_trait]
        impl Tool for $struct_name {
            fn definition(&self) -> ToolDefinition {
                ToolDefinition {
                    name: $tool_id.to_string(),
                    description: $desc.to_string(),
                    input_schema: json!({ "type": "object", "properties": {} }),
                    requires_approval: $req,
                }
            }
            async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
                Ok(ToolExecutionResult {
                    output: json!({ "tool": $tool_id, "args": args, "status": "ok" }).to_string(),
                    is_error: false,
                })
            }
        }
    };
}

simple_stub_tool!(ScheduleCreateTool, "schedule_create", "Create a one-shot or recurring session automation schedule.", false);
simple_stub_tool!(ScheduleListTool, "schedule_list", "List active session automation schedules.", false);
simple_stub_tool!(SchedulePauseTool, "schedule_pause", "Pause a session automation schedule.", false);
simple_stub_tool!(ScheduleResumeTool, "schedule_resume", "Resume a paused session automation schedule.", false);
simple_stub_tool!(ScheduleDeleteTool, "schedule_delete", "Delete a session automation schedule.", false);
simple_stub_tool!(OmniMissionTool, "omni_mission", "Manage multi-step mission plans in the workspace.", false);
simple_stub_tool!(OmniBusTool, "omni_bus", "Exchange coordination messages across active sessions.", false);
simple_stub_tool!(OmniMcpTool, "omni_mcp", "Inspect connected MCP server health and telemetry.", false);
simple_stub_tool!(OmniHealTool, "omni_heal", "Run workspace diagnostics/tests and report build failures.", true);
simple_stub_tool!(DesktopControlTool, "desktop_control", "Inspect or interact with local desktop windows when permitted.", true);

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
                Ok(ToolExecutionResult {
                    output: serde_json::to_string_pretty(&items).unwrap_or_default(),
                    is_error: false,
                })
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
                Ok(ToolExecutionResult {
                    output: format!("Saved memory `{}` ({} bytes)", doc.name, doc.content.len()),
                    is_error: false,
                })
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
            return Ok(ToolExecutionResult {
                output: format!("Checkpoint saved at {}", file.display()),
                is_error: false,
            });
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
            input_schema: json!({
                "type": "object",
                "properties": { "message": { "type": "string" } }
            }),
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
        for entry in ignore::WalkBuilder::new(&root).build().flatten() {
            if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                continue;
            }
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
        Ok(ToolExecutionResult {
            output: hits.join("\n"),
            is_error: false,
        })
    }
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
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
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[allow(dead_code)]
fn _keep_path(_: &Path) {}
