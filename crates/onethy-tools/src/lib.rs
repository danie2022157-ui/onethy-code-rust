#![recursion_limit = "256"]

pub mod advanced_tools;
pub mod browser;
pub mod desktop_control;
pub mod extended;

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use globset::GlobBuilder;
use ignore::WalkBuilder;
use onethy_protocol::{PermissionDecision, PermissionMode, ToolDefinition};
use onethy_storage::GlobalMemoryBank;
use regex::RegexBuilder;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use thiserror::Error;
use tokio::process::Command;

const MAX_READ_BYTES: usize = 256 * 1024;
const MAX_OUTPUT_CHARS: usize = 24_000;
const SHELL_TIMEOUT_SECS: u64 = 60;

#[derive(Debug, Error)]
pub enum ToolError {
    #[error("unknown tool: {0}")]
    UnknownTool(String),
    #[error("invalid arguments: {0}")]
    InvalidArgs(String),
    #[error("permission denied for tool `{0}` in interactive mode")]
    PermissionDenied(String),
    #[error("path escapes workspace: {0}")]
    PathOutsideWorkspace(String),
    #[error("execution error: {0}")]
    Execution(String),
}

pub type ApprovalCallback =
    Arc<dyn Fn(String, Value) -> BoxFuture<'static, PermissionDecision> + Send + Sync>;

#[async_trait]
pub trait EngineToolBridge: Send + Sync {
    async fn run_subagent(
        &self,
        parent_session_id: Option<&str>,
        agent: &str,
        prompt: &str,
        description: Option<&str>,
        cwd: &Path,
        active_model: Option<&onethy_protocol::v2::ModelRef>,
    ) -> Result<String, String>;
    async fn ask_form(
        &self,
        session_id: &str,
        question: &str,
        options: Vec<String>,
    ) -> Result<Value, String>;
    async fn rename_session(&self, session_id: &str, title: &str) -> Result<String, String>;
    async fn move_session(&self, session_id: &str, directory: &str) -> Result<String, String>;
    async fn search_models(&self, query: Option<&str>) -> Result<Value, String>;
    async fn list_mcp_info(&self, cwd: &Path) -> Result<Value, String>;
    async fn schedule_op(
        &self,
        action: &str,
        session_id: Option<&str>,
        args: Value,
    ) -> Result<Value, String>;
    async fn bus_op(
        &self,
        action: &str,
        session_id: Option<&str>,
        args: Value,
    ) -> Result<Value, String>;
    async fn generate_image(
        &self,
        args: Value,
        cwd: &Path,
    ) -> Result<Value, String>;
    async fn platform_op(
        &self,
        op: &str,
        _session_id: Option<&str>,
        _cwd: &Path,
        _args: Value,
    ) -> Result<Value, String> {
        Err(format!("platform op `{op}` is not wired"))
    }
}

#[derive(Clone)]
pub struct ToolContext {
    pub workspace_dir: PathBuf,
    pub permission_mode: PermissionMode,
    pub memory_bank: Arc<GlobalMemoryBank>,
    pub always_allowed: Arc<RwLock<BTreeSet<String>>>,
    pub approval: Option<ApprovalCallback>,
    pub session_id: Option<String>,
    pub active_model: Option<onethy_protocol::v2::ModelRef>,
    pub bridge: Option<Arc<dyn EngineToolBridge>>,
    pub browser: Option<Arc<onethy_browser::BrowserRuntime>>,
}

#[derive(Debug, Clone)]
pub struct ToolExecutionResult {
    pub output: String,
    pub is_error: bool,
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn definition(&self) -> ToolDefinition;
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError>;
}

pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<dyn Tool>>,
    hidden_tools: BTreeMap<String, Arc<dyn Tool>>,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

fn canonical_super_tool(name: &str) -> &str {
    if name.starts_with("browser_") {
        return "browser";
    }
    if name.starts_with("lsp_") {
        return "lsp";
    }
    if name.starts_with("schedule_") {
        return "schedule";
    }
    if name.starts_with("goal_") {
        return "goal";
    }
    match name {
        "read" => "read_file",
        "write" => "write_file",
        "edit" => "edit_file",
        "terminal" | "wsl_exec" => "shell",
        "git_status" | "git_diff" | "worktree_create" | "worktree_list" | "worktree_remove"
        | "omni_commit" | "omni_checkpoint" => "git",
        "memory_list" | "memory_read" | "memory_write" | "omni_memory" => "memory",
        "semantic_index" => "semantic_search",
        "list_mcp_resources" | "read_mcp_resource" | "omni_mcp" => "mcp",
        "session_rename" | "session_move" | "models" | "omni_mission" | "omni_bus"
        | "omni_intelligence" | "omni_heal" => "omni",
        other => other,
    }
}

pub(crate) async fn ensure_approval(
    ctx: &ToolContext,
    tool_label: &str,
    args: &Value,
) -> Result<(), ToolError> {
    if ctx.permission_mode != PermissionMode::Interactive {
        return Ok(());
    }
    let is_always_allowed = ctx
        .always_allowed
        .read()
        .map(|set| set.contains(tool_label))
        .unwrap_or(false);
    if is_always_allowed {
        return Ok(());
    }
    let decision = match &ctx.approval {
        Some(cb) => cb(tool_label.to_string(), args.clone()).await,
        None => PermissionDecision::Deny,
    };
    match decision {
        PermissionDecision::AllowOnce => Ok(()),
        PermissionDecision::AllowAlways => {
            if let Ok(mut set) = ctx.always_allowed.write() {
                set.insert(tool_label.to_string());
            }
            Ok(())
        }
        PermissionDecision::Deny => Err(ToolError::PermissionDenied(tool_label.to_string())),
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        let mut registry = Self {
            tools: BTreeMap::new(),
            hidden_tools: BTreeMap::new(),
        };
        registry.register(Arc::new(ReadFileTool));
        registry.register(Arc::new(WriteFileTool));
        registry.register(Arc::new(EditFileTool));
        registry.register(Arc::new(DeleteFileTool));
        registry.register(Arc::new(ListDirTool));
        registry.register(Arc::new(GlobTool));
        registry.register(Arc::new(GrepTool));
        registry.register(Arc::new(ShellTool));
        registry.register(Arc::new(MemorySuperTool));
        // Legacy granular tools remain callable via hidden_tools for 100% backwards compatibility
        // without bloating the LLM tool-schema prompt budget.
        registry.register_hidden(Arc::new(GitStatusTool));
        registry.register_hidden(Arc::new(GitDiffTool));
        registry.register_hidden(Arc::new(MemoryListTool));
        registry.register_hidden(Arc::new(MemoryReadTool));
        registry.register_hidden(Arc::new(MemoryWriteTool));
        extended::register_extended_tools(&mut registry);
        browser::register_browser_tools(&mut registry);
        advanced_tools::register_advanced_tools(&mut registry);
        registry
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        let def = tool.definition();
        self.tools.insert(def.name.clone(), tool);
    }

    /// Registers a backwards-compatible alias/granular tool that is callable via `call()`
    /// without being emitted in `definitions()` (keeps LLM prompt token overhead low).
    pub fn register_hidden(&mut self, tool: Arc<dyn Tool>) {
        let def = tool.definition();
        self.hidden_tools.insert(def.name.clone(), tool);
    }

    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools.values().map(|t| t.definition()).collect()
    }

    pub fn requires_approval(&self, name: &str) -> bool {
        let mapped = match name {
            "read" => "read_file",
            "write" => "write_file",
            "edit" => "edit_file",
            other => other,
        };
        self.tools
            .get(mapped)
            .or_else(|| self.hidden_tools.get(mapped))
            .is_some_and(|t| t.definition().requires_approval)
    }

    pub fn definitions_filtered(&self, allowed: Option<&[String]>) -> Vec<ToolDefinition> {
        let Some(allowed_list) = allowed else {
            return self.definitions();
        };
        self.tools
            .values()
            .map(|t| t.definition())
            .filter(|def| {
                allowed_list
                    .iter()
                    .any(|name| name == &def.name || canonical_super_tool(name) == def.name)
            })
            .collect()
    }

    pub async fn call(&self, name: &str, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let mapped = match name {
            "read" => "read_file",
            "write" => "write_file",
            "edit" => "edit_file",
            other => other,
        };
        let tool = self
            .tools
            .get(mapped)
            .or_else(|| self.hidden_tools.get(mapped))
            .ok_or_else(|| ToolError::UnknownTool(name.to_string()))?;
        let def = tool.definition();

        if def.requires_approval {
            ensure_approval(ctx, name, &args).await?;
        }

        tool.execute(args, ctx).await
    }
}

pub(crate) fn resolve_workspace_path(workspace: &Path, raw: &str) -> Result<PathBuf, ToolError> {
    if raw.trim().is_empty() {
        return Err(ToolError::InvalidArgs("path cannot be empty".to_string()));
    }
    let root = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let candidate = Path::new(raw);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };

    if joined.exists() {
        let canonical = joined
            .canonicalize()
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        if !canonical.starts_with(&root) {
            return Err(ToolError::PathOutsideWorkspace(raw.to_string()));
        }
        return Ok(canonical);
    }

    let mut check = joined.as_path();
    while let Some(parent) = check.parent() {
        if parent.exists() {
            let canonical_parent = parent
                .canonicalize()
                .map_err(|e| ToolError::Execution(e.to_string()))?;
            if !canonical_parent.starts_with(&root) {
                return Err(ToolError::PathOutsideWorkspace(raw.to_string()));
            }
            return Ok(joined);
        }
        check = parent;
    }

    Err(ToolError::PathOutsideWorkspace(raw.to_string()))
}

pub(crate) fn truncate_output(mut text: String) -> String {
    if text.chars().count() <= MAX_OUTPUT_CHARS {
        return text;
    }
    text = text.chars().take(MAX_OUTPUT_CHARS).collect();
    text.push_str("\n... [output truncated]");
    text
}

pub(crate) fn first_str<'a>(args: &'a Value, keys: &[&str]) -> Result<&'a str, ToolError> {
    for key in keys {
        if let Some(val) = args.get(key).and_then(Value::as_str) {
            return Ok(val);
        }
    }
    Err(ToolError::InvalidArgs(format!(
        "missing string field `{}`",
        keys.first().copied().unwrap_or("value")
    )))
}

fn require_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    first_str(args, &[key])
}

struct ReadFileTool;

#[async_trait]
impl Tool for ReadFileTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "read_file".to_string(),
            description: "Read a UTF-8 file inside the workspace with optional 1-based start_line and end_line.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "start_line": { "type": "integer", "minimum": 1 },
                    "end_line": { "type": "integer", "minimum": 1 }
                },
                "required": ["path"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let raw_path = first_str(&args, &["path", "filePath", "file_path"])?;
        let path = resolve_workspace_path(&ctx.workspace_dir, raw_path)?;
        let bytes = fs::read(&path).map_err(|e| ToolError::Execution(e.to_string()))?;
        let slice = if bytes.len() > MAX_READ_BYTES {
            &bytes[..MAX_READ_BYTES]
        } else {
            &bytes[..]
        };
        let content = String::from_utf8_lossy(slice);
        let start = args.get("start_line").and_then(Value::as_u64).unwrap_or(1).max(1) as usize;
        let end = args.get("end_line").and_then(Value::as_u64).map(|v| v as usize);

        let lines: Vec<String> = content
            .lines()
            .enumerate()
            .filter_map(|(idx, line)| {
                let num = idx + 1;
                if num < start {
                    return None;
                }
                if let Some(limit) = end {
                    if num > limit {
                        return None;
                    }
                }
                Some(format!("{num}: {line}"))
            })
            .collect();

        Ok(ToolExecutionResult {
            output: truncate_output(lines.join("\n")),
            is_error: false,
        })
    }
}

struct WriteFileTool;

#[async_trait]
impl Tool for WriteFileTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "write_file".to_string(),
            description: "Write content to a file in the workspace atomically, creating parent directories.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"]
            }),
            requires_approval: true,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let raw_path = first_str(&args, &["path", "filePath", "file_path"])?;
        let content = require_str(&args, "content")?;
        let target = resolve_workspace_path(&ctx.workspace_dir, raw_path)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| ToolError::Execution(e.to_string()))?;
        }
        let temp = target.with_file_name(format!(".onethy-write-{}.tmp", uuid::Uuid::new_v4()));
        fs::write(&temp, content).map_err(|e| ToolError::Execution(e.to_string()))?;
        fs::rename(&temp, &target).map_err(|e| {
            let _ = fs::remove_file(&temp);
            ToolError::Execution(e.to_string())
        })?;
        Ok(ToolExecutionResult {
            output: format!("Wrote {} bytes to {}", content.len(), target.display()),
            is_error: false,
        })
    }
}

struct EditFileTool;

#[async_trait]
impl Tool for EditFileTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "edit_file".to_string(),
            description: "Replace an exact substring target inside an existing workspace file.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "target": { "type": "string" },
                    "replacement": { "type": "string" }
                },
                "required": ["path", "target", "replacement"]
            }),
            requires_approval: true,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let raw_path = first_str(&args, &["path", "filePath", "file_path"])?;
        let target_text = first_str(&args, &["target", "oldString", "old_string"])?;
        let replacement = first_str(&args, &["replacement", "newString", "new_string"])?;
        if target_text.is_empty() {
            return Err(ToolError::InvalidArgs("`target` cannot be empty".to_string()));
        }
        let path = resolve_workspace_path(&ctx.workspace_dir, raw_path)?;
        let current = fs::read_to_string(&path).map_err(|e| ToolError::Execution(e.to_string()))?;
        let count = current.matches(target_text).count();
        if count == 0 {
            return Ok(ToolExecutionResult {
                output: "Target substring not found in file.".to_string(),
                is_error: true,
            });
        }
        let updated = current.replace(target_text, replacement);
        fs::write(&path, updated).map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolExecutionResult {
            output: format!("Replaced {count} occurrence(s) in {}", path.display()),
            is_error: false,
        })
    }
}

struct DeleteFileTool;

#[async_trait]
impl Tool for DeleteFileTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "delete_file".to_string(),
            description: "Delete a file inside the workspace directory.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Workspace-relative or absolute path to the file to delete" }
                },
                "required": ["path"]
            }),
            requires_approval: true,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let raw_path = first_str(&args, &["path", "filePath", "file_path"])?;
        let target = resolve_workspace_path(&ctx.workspace_dir, raw_path)?;
        if !target.exists() {
            return Ok(ToolExecutionResult {
                output: format!("File not found: {}", target.display()),
                is_error: true,
            });
        }
        if target.is_dir() {
            return Ok(ToolExecutionResult {
                output: format!("Refusing to delete directory with delete_file: {}", target.display()),
                is_error: true,
            });
        }
        fs::remove_file(&target).map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolExecutionResult {
            output: format!("Deleted {}", target.display()),
            is_error: false,
        })
    }
}

struct ListDirTool;

#[async_trait]
impl Tool for ListDirTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "list_dir".to_string(),
            description: "List immediate entries in a workspace directory.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" }
                }
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let raw = args.get("path").and_then(Value::as_str).unwrap_or(".");
        let dir = resolve_workspace_path(&ctx.workspace_dir, raw)?;
        let mut entries = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|e| ToolError::Execution(e.to_string()))? {
            let entry = entry.map_err(|e| ToolError::Execution(e.to_string()))?;
            let meta = entry.metadata().map_err(|e| ToolError::Execution(e.to_string()))?;
            let kind = if meta.is_dir() { "dir" } else { "file" };
            entries.push(format!("[{kind}] {}", entry.file_name().to_string_lossy()));
        }
        entries.sort();
        Ok(ToolExecutionResult {
            output: entries.join("\n"),
            is_error: false,
        })
    }
}

struct GlobTool;

#[async_trait]
impl Tool for GlobTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "glob".to_string(),
            description: "Find workspace files matching a glob pattern (respecting .gitignore).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string" }
                },
                "required": ["pattern"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let pattern = require_str(&args, "pattern")?;
        let glob = GlobBuilder::new(pattern)
            .literal_separator(false)
            .build()
            .map_err(|e| ToolError::InvalidArgs(e.to_string()))?
            .compile_matcher();

        let root = ctx
            .workspace_dir
            .canonicalize()
            .unwrap_or_else(|_| ctx.workspace_dir.clone());
        let mut matches = Vec::new();
        for entry in WalkBuilder::new(&root).hidden(false).build().flatten() {
            if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                continue;
            }
            let rel = entry
                .path()
                .strip_prefix(&root)
                .unwrap_or(entry.path())
                .to_string_lossy()
                .replace('\\', "/");
            if glob.is_match(&rel) {
                matches.push(rel);
                if matches.len() >= 200 {
                    break;
                }
            }
        }
        matches.sort();
        Ok(ToolExecutionResult {
            output: matches.join("\n"),
            is_error: false,
        })
    }
}

struct GrepTool;

#[async_trait]
impl Tool for GrepTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "grep".to_string(),
            description: "Search file contents in the workspace using a regular expression.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string" },
                    "case_insensitive": { "type": "boolean" }
                },
                "required": ["pattern"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let pattern = require_str(&args, "pattern")?;
        let ci = args.get("case_insensitive").and_then(Value::as_bool).unwrap_or(false);
        let regex = RegexBuilder::new(pattern)
            .case_insensitive(ci)
            .build()
            .map_err(|e| ToolError::InvalidArgs(e.to_string()))?;

        let root = ctx
            .workspace_dir
            .canonicalize()
            .unwrap_or_else(|_| ctx.workspace_dir.clone());
        let mut hits = Vec::new();
        for entry in WalkBuilder::new(&root).build().flatten() {
            if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                continue;
            }
            let Ok(text) = fs::read_to_string(entry.path()) else {
                continue;
            };
            let rel = entry
                .path()
                .strip_prefix(&root)
                .unwrap_or(entry.path())
                .to_string_lossy()
                .replace('\\', "/");
            for (idx, line) in text.lines().enumerate() {
                if regex.is_match(line) {
                    hits.push(format!("{rel}:{}: {line}", idx + 1));
                    if hits.len() >= 150 {
                        return Ok(ToolExecutionResult {
                            output: truncate_output(hits.join("\n")),
                            is_error: false,
                        });
                    }
                }
            }
        }

        Ok(ToolExecutionResult {
            output: truncate_output(hits.join("\n")),
            is_error: false,
        })
    }
}

pub(crate) async fn run_process(program: &str, args: &[&str], cwd: &Path) -> Result<ToolExecutionResult, ToolError> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let output = tokio::time::timeout(Duration::from_secs(SHELL_TIMEOUT_SECS), cmd.output())
        .await
        .map_err(|_| ToolError::Execution("command timed out".to_string()))?
        .map_err(|e| ToolError::Execution(e.to_string()))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut combined = String::new();
    if !stdout.is_empty() {
        combined.push_str(&stdout);
    }
    if !stderr.is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&stderr);
    }
    let code = output.status.code().unwrap_or(-1);
    if !output.status.success() && combined.trim().is_empty() {
        combined = format!("Command exited with status {code}");
    }
    Ok(ToolExecutionResult {
        output: truncate_output(combined),
        is_error: !output.status.success(),
    })
}

struct ShellTool;

#[async_trait]
impl Tool for ShellTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "shell".to_string(),
            description: if cfg!(windows) {
                "Execute a Windows PowerShell command (or WSL command when `wsl_distro` is set) in the workspace directory. Prefer ';' over '&&' to chain PowerShell commands.".to_string()
            } else {
                "Execute a shell command in the workspace directory.".to_string()
            },
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "wsl_distro": { "type": "string", "description": "Optional WSL distribution name (or 'default') to execute inside WSL on Windows." }
                },
                "required": ["command"]
            }),
            requires_approval: true,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let command = require_str(&args, "command")?;
        if let Some(distro) = args
            .get("wsl_distro")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let bridge = ctx
                .bridge
                .as_ref()
                .ok_or_else(|| ToolError::Execution("engine bridge unavailable for `wsl.exec`".into()))?;
            let mut wsl_args = json!({ "command": command });
            if !distro.eq_ignore_ascii_case("default") {
                wsl_args["distro"] = json!(distro);
            }
            let res = bridge
                .platform_op("wsl.exec", ctx.session_id.as_deref(), &ctx.workspace_dir, wsl_args)
                .await
                .map_err(ToolError::Execution)?;
            return Ok(ToolExecutionResult {
                output: truncate_output(serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.to_string())),
                is_error: false,
            });
        }
        if cfg!(windows) {
            static HAS_PWSH: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            let use_pwsh = *HAS_PWSH.get_or_init(|| {
                let mut probe = std::process::Command::new("pwsh.exe");
                probe
                    .arg("-Version")
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    probe.creation_flags(0x0800_0000);
                }
                probe.status().is_ok_and(|s| s.success())
            });
            let wrapped = format!(
                "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); $OutputEncoding = [Console]::OutputEncoding; {command}"
            );
            if use_pwsh {
                return run_process("pwsh.exe", &["-NoProfile", "-Command", &wrapped], &ctx.workspace_dir).await;
            }
            let res = run_process("powershell.exe", &["-NoProfile", "-Command", &wrapped], &ctx.workspace_dir).await?;
            if res.is_error
                && command.contains("&&")
                && (res.output.contains("'&&'") || res.output.contains("InvalidEndOfLine"))
            {
                let rewritten = rewrite_unquoted_and_chain(command);
                let retry_wrapped = format!(
                    "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); $OutputEncoding = [Console]::OutputEncoding; {rewritten}"
                );
                return run_process("powershell.exe", &["-NoProfile", "-Command", &retry_wrapped], &ctx.workspace_dir).await;
            }
            Ok(res)
        } else {
            run_process("sh", &["-lc", command], &ctx.workspace_dir).await
        }
    }
}

fn rewrite_unquoted_and_chain(cmd: &str) -> String {
    let mut out = String::with_capacity(cmd.len() + 32);
    let mut chars = cmd.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;
    while let Some(c) = chars.next() {
        if c == '\'' && !in_double {
            in_single = !in_single;
            out.push(c);
        } else if c == '"' && !in_single {
            in_double = !in_double;
            out.push(c);
        } else if c == '&' && !in_single && !in_double && chars.peek() == Some(&'&') {
            chars.next();
            out.push_str("; if (-not $?) { exit 1 }; ");
        } else {
            out.push(c);
        }
    }
    out
}

struct GitStatusTool;

#[async_trait]
impl Tool for GitStatusTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "git_status".to_string(),
            description: "Run `git status --short` inside the workspace.".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        }
    }

    async fn execute(&self, _args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        run_process("git", &["status", "--short"], &ctx.workspace_dir).await
    }
}

struct GitDiffTool;

#[async_trait]
impl Tool for GitDiffTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "git_diff".to_string(),
            description: "Run `git diff` inside the workspace.".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        }
    }

    async fn execute(&self, _args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        run_process("git", &["diff"], &ctx.workspace_dir).await
    }
}

struct MemoryListTool;

#[async_trait]
impl Tool for MemoryListTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "memory_list".to_string(),
            description: "List global OnethyCode memory documents.".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        }
    }

    async fn execute(&self, _args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let items = ctx
            .memory_bank
            .list()
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        let text = serde_json::to_string_pretty(&items).map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolExecutionResult {
            output: text,
            is_error: false,
        })
    }
}

struct MemoryReadTool;

#[async_trait]
impl Tool for MemoryReadTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "memory_read".to_string(),
            description: "Read a named global memory markdown document.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": ["name"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let name = require_str(&args, "name")?;
        let doc = ctx
            .memory_bank
            .read(name)
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        match doc {
            Some(found) => Ok(ToolExecutionResult {
                output: found.content,
                is_error: false,
            }),
            None => Ok(ToolExecutionResult {
                output: format!("Memory document `{name}` not found."),
                is_error: true,
            }),
        }
    }
}

struct MemorySuperTool;

#[async_trait]
impl Tool for MemorySuperTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "memory".to_string(),
            description: "List, read, or write persistent global OnethyCode memory markdown documents.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "read", "write"] },
                    "name": { "type": "string", "description": "Memory document name (for read/write)." },
                    "content": { "type": "string", "description": "Markdown content (for write)." }
                },
                "required": ["action"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        match first_str(&args, &["action"])? {
            "list" => MemoryListTool.execute(args, ctx).await,
            "read" => MemoryReadTool.execute(args, ctx).await,
            "write" => {
                ensure_approval(ctx, "memory_write", &args).await?;
                MemoryWriteTool.execute(args, ctx).await
            }
            other => Err(ToolError::InvalidArgs(format!("unknown memory action `{other}`"))),
        }
    }
}

struct MemoryWriteTool;

#[async_trait]
impl Tool for MemoryWriteTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "memory_write".to_string(),
            description: "Create or overwrite a global memory markdown document.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["name", "content"]
            }),
            requires_approval: true,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let name = require_str(&args, "name")?;
        let content = require_str(&args, "content")?;
        let doc = ctx
            .memory_bank
            .write(name, content)
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolExecutionResult {
            output: format!("Saved memory `{}` ({} bytes)", doc.name, doc.content.len()),
            is_error: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_ctx(mode: PermissionMode) -> (PathBuf, ToolContext) {
        let root = std::env::temp_dir().join(format!("onethy-tools-{}", uuid::Uuid::new_v4()));
        let workspace = root.join("ws");
        let memory = root.join("mem");
        fs::create_dir_all(&workspace).expect("ws");
        let ctx = ToolContext {
            workspace_dir: workspace,
            permission_mode: mode,
            memory_bank: Arc::new(GlobalMemoryBank::new(memory).expect("mem")),
            always_allowed: Arc::new(RwLock::new(BTreeSet::new())),
            approval: None,
            session_id: None,
            active_model: None,
            bridge: None,
            browser: None,
        };
        (root, ctx)
    }

    #[tokio::test]
    async fn file_glob_grep_and_permissions_work() {
        let (root, ctx) = test_ctx(PermissionMode::Autopilot);
        let registry = ToolRegistry::new();
        let defs = registry.definitions();
        assert!(
            defs.len() >= 25 && defs.len() <= 32,
            "expected compact super-tool surface (25..=32), got {}",
            defs.len()
        );
        // Verify super-tools and backwards-compatible legacy aliases both resolve cleanly.
        let mem_write = registry
            .call("memory", json!({ "action": "write", "name": "notes", "content": "ok" }), &ctx)
            .await
            .expect("memory super-tool write");
        assert!(!mem_write.is_error);
        let legacy_mem = registry
            .call("memory_read", json!({ "name": "notes" }), &ctx)
            .await
            .expect("legacy memory_read");
        assert_eq!(legacy_mem.output, "ok");

        let write_res = registry
            .call(
                "write_file",
                json!({ "path": "src/main.rs", "content": "fn main() {\n    println!(\"hello onethy\");\n}\n" }),
                &ctx,
            )
            .await
            .expect("write");
        assert!(!write_res.is_error);

        let read_res = registry
            .call("read_file", json!({ "path": "src/main.rs", "start_line": 2, "end_line": 2 }), &ctx)
            .await
            .expect("read");
        assert!(read_res.output.contains("2:     println!(\"hello onethy\");"));

        let edit_res = registry
            .call(
                "edit_file",
                json!({ "path": "src/main.rs", "target": "hello onethy", "replacement": "pure rust" }),
                &ctx,
            )
            .await
            .expect("edit");
        assert!(!edit_res.is_error);

        let glob_res = registry.call("glob", json!({ "pattern": "**/*.rs" }), &ctx).await.expect("glob");
        assert!(glob_res.output.contains("src/main.rs"));

        let grep_res = registry.call("grep", json!({ "pattern": "pure rust" }), &ctx).await.expect("grep");
        assert!(grep_res.output.contains("src/main.rs:2:"));

        let interactive_ctx = ToolContext {
            permission_mode: PermissionMode::Interactive,
            ..ctx.clone()
        };
        let denied = registry
            .call("write_file", json!({ "path": "blocked.txt", "content": "x" }), &interactive_ctx)
            .await;
        assert!(matches!(denied, Err(ToolError::PermissionDenied(_))));

        let allow_always_ctx = ToolContext {
            permission_mode: PermissionMode::Interactive,
            approval: Some(Arc::new(|_, _| Box::pin(async { PermissionDecision::AllowAlways }))),
            ..ctx.clone()
        };
        let allowed = registry
            .call("write_file", json!({ "path": "allowed.txt", "content": "ok" }), &allow_always_ctx)
            .await
            .expect("allowed");
        assert!(!allowed.is_error);
        assert!(ctx.always_allowed.read().expect("lock").contains("write_file"));

        let escape = registry.call("read_file", json!({ "path": "../../secret.txt" }), &ctx).await;
        assert!(matches!(escape, Err(ToolError::PathOutsideWorkspace(_))));

        let _ = fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn shell_executes_command() {
        let (root, ctx) = test_ctx(PermissionMode::Autopilot);
        let registry = ToolRegistry::new();
        let res = registry
            .call("shell", json!({ "command": "echo onethy-rust-ok" }), &ctx)
            .await
            .expect("shell");
        assert!(!res.is_error);
        assert!(res.output.contains("onethy-rust-ok"));
        let _ = fs::remove_dir_all(root);
    }
}
