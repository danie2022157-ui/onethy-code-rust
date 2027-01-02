use crate::{
    resolve_workspace_path, truncate_output, Tool, ToolContext, ToolError, ToolExecutionResult,
    ToolRegistry,
};
use async_trait::async_trait;
use onethy_protocol::ToolDefinition;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

pub fn register_advanced_tools(registry: &mut ToolRegistry) {
    // Consolidated super-tools (exposed to LLM)
    registry.register(Arc::new(LspSuperTool));
    registry.register(Arc::new(GoalSuperTool));
    registry.register(Arc::new(SemanticSearchSuperTool));
    registry.register(Arc::new(BackgroundTaskTool));
    registry.register(Arc::new(ReadMediaTool));
    registry.register(Arc::new(CodeModeExecTool));

    // Legacy granular aliases (hidden from definitions(), still callable via call())
    registry.register_hidden(Arc::new(LspStatusTool));
    registry.register_hidden(Arc::new(LspDiagnosticsTool));
    registry.register_hidden(Arc::new(LspHoverTool));
    registry.register_hidden(Arc::new(LspDefinitionTool));
    registry.register_hidden(Arc::new(LspReferencesTool));
    registry.register_hidden(Arc::new(SemanticIndexTool));
    registry.register_hidden(Arc::new(GoalStartTool));
    registry.register_hidden(Arc::new(GoalStatusTool));
    registry.register_hidden(Arc::new(GoalStopTool));
    registry.register_hidden(Arc::new(WslExecTool));
}

struct LspSuperTool;
#[async_trait]
impl Tool for LspSuperTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "lsp".to_string(),
            description: "Query Language Server Protocol (LSP) servers for workspace code intelligence: status, diagnostics, hover type/docs, go-to-definition, and find-references (1-based line and character).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["status", "diagnostics", "hover", "definition", "references"] },
                    "path": { "type": "string", "description": "Workspace-relative or absolute file path." },
                    "line": { "type": "integer", "description": "1-based line number (for hover/definition/references)." },
                    "character": { "type": "integer", "description": "1-based column number (for hover/definition/references)." },
                    "includeDeclaration": { "type": "boolean", "description": "Include declaration in references (default true)." }
                },
                "required": ["action"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `action`".into()))?;
        let op = match action {
            "status" => "lsp.status",
            "diagnostics" => "lsp.diagnostics",
            "hover" => "lsp.hover",
            "definition" => "lsp.definition",
            "references" => "lsp.references",
            other => return Err(ToolError::InvalidArgs(format!("unknown lsp action `{other}`"))),
        };
        bridge_op(ctx, op, args).await
    }
}

struct GoalSuperTool;
#[async_trait]
impl Tool for GoalSuperTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "goal".to_string(),
            description: "Start, inspect, or stop persistent autonomous Goal loops with optional verification commands.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["start", "status", "stop"] },
                    "objective": { "type": "string", "description": "Goal objective (for start)." },
                    "verifyCommand": { "type": "string", "description": "Optional verification command (for start)." },
                    "maxIterations": { "type": "integer", "description": "Max autonomous iterations (for start)." },
                    "id": { "type": "string", "description": "Goal ID (for status/stop)." },
                    "status": { "type": "string", "enum": ["paused", "completed", "cancelled"], "description": "Terminal/pause status (for stop)." }
                },
                "required": ["action"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `action`".into()))?;
        let op = match action {
            "start" => "goal.start",
            "status" => "goal.status",
            "stop" => "goal.stop",
            other => return Err(ToolError::InvalidArgs(format!("unknown goal action `{other}`"))),
        };
        bridge_op(ctx, op, args).await
    }
}

struct SemanticSearchSuperTool;
#[async_trait]
impl Tool for SemanticSearchSuperTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "semantic_search".to_string(),
            description: "Search indexed workspace code and memory using local vector similarity (`action: 'search'`, default) or rebuild the index (`action: 'index'`).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["search", "index"], "description": "Defaults to 'search'." },
                    "query": { "type": "string", "description": "Semantic search query (required for search)." },
                    "limit": { "type": "integer" },
                    "source": { "type": "string", "enum": ["file", "memory"] }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let action = args.get("action").and_then(Value::as_str).unwrap_or("search");
        match action {
            "index" => bridge_op(ctx, "semantic.index", args).await,
            "search" => bridge_op(ctx, "semantic.search", args).await,
            other => Err(ToolError::InvalidArgs(format!("unknown semantic_search action `{other}`"))),
        }
    }
}

fn ok_val(val: Value) -> ToolExecutionResult {
    ToolExecutionResult {
        output: truncate_output(serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())),
        is_error: false,
    }
}

async fn bridge_op(ctx: &ToolContext, op: &str, args: Value) -> Result<ToolExecutionResult, ToolError> {
    let bridge = ctx
        .bridge
        .as_ref()
        .ok_or_else(|| ToolError::Execution(format!("engine bridge unavailable for `{op}`")))?;
    let res = bridge
        .platform_op(op, ctx.session_id.as_deref(), &ctx.workspace_dir, args)
        .await
        .map_err(ToolError::Execution)?;
    Ok(ok_val(res))
}

struct LspStatusTool;
#[async_trait]
impl Tool for LspStatusTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "lsp_status".to_string(),
            description: "List installed and active Language Server Protocol (LSP) servers (rust-analyzer, typescript-language-server, pyright, gopls).".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        bridge_op(ctx, "lsp.status", args).await
    }
}

struct LspDiagnosticsTool;
#[async_trait]
impl Tool for LspDiagnosticsTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "lsp_diagnostics".to_string(),
            description: "Query live LSP type/compiler diagnostics for a workspace file (or all active LSP diagnostics when path is omitted).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "path": { "type": "string", "description": "Optional workspace-relative or absolute file path." } }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        bridge_op(ctx, "lsp.diagnostics", args).await
    }
}

struct LspHoverTool;
#[async_trait]
impl Tool for LspHoverTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "lsp_hover".to_string(),
            description: "Get LSP hover type signature and documentation at a 1-based line and column in a source file.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "line": { "type": "integer" },
                    "character": { "type": "integer" }
                },
                "required": ["path", "line", "character"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        bridge_op(ctx, "lsp.hover", args).await
    }
}

struct CodeModeExecTool;
#[async_trait]
impl Tool for CodeModeExecTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "codemode_exec".to_string(),
            description: "Execute a JavaScript/TypeScript script in a sandboxed subprocess (bun or node) with a `callTool(name, args)` helper to batch multiple OnethyCode tool calls in one turn.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "code": { "type": "string", "description": "Async JS/TS snippet. Use `await callTool(name, args)` and return a JSON-serializable result." },
                    "timeoutMs": { "type": "integer", "description": "Optional timeout (1000..60000ms, default 20000)." }
                },
                "required": ["code"]
            }),
            requires_approval: true,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let code = args
            .get("code")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `code`".to_string()))?;
        let timeout_ms = args
            .get("timeoutMs")
            .and_then(Value::as_u64)
            .unwrap_or(20_000)
            .clamp(1_000, 60_000);
        let Some((runtime_bin, is_bun)) = resolve_js_runtime() else {
            return Err(ToolError::Execution(
                "Neither `bun` nor `node` is installed in PATH for Code Mode execution.".to_string(),
            ));
        };

        let server_url = std::env::var("ONETHY_CODEMODE_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:4097".to_string());
        let wrapped = format!(
            r#"const __SERVER = {srv};
const __CWD = {cwd};
async function callTool(name, args = {{}}) {{
  const res = await fetch(__SERVER + "/api/experimental/codemode/tool", {{
    method: "POST",
    headers: {{ "Content-Type": "application/json" }},
    body: JSON.stringify({{ name, args, directory: __CWD }})
  }});
  const data = await res.json();
  if (!res.ok) throw new Error(data?.error?.message || data?.message || ("HTTP " + res.status));
  return data;
}}
(async () => {{
  const __result = await (async () => {{
{code}
  }})();
  if (__result !== undefined) {{
    console.log("__ONETHY_RESULT__:" + JSON.stringify(__result));
  }}
}})().catch(err => {{ console.error(err?.stack || String(err)); process.exit(1); }});
"#,
            srv = serde_json::to_string(&server_url).unwrap_or_else(|_| "\"http://127.0.0.1:4097\"".to_string()),
            cwd = serde_json::to_string(&ctx.workspace_dir.display().to_string()).unwrap_or_else(|_| "\".\"".to_string()),
        );

        let script_path = std::env::temp_dir().join(format!("onethy-cm-{}.mjs", uuid::Uuid::new_v4().simple()));
        std::fs::write(&script_path, wrapped).map_err(|e| ToolError::Execution(e.to_string()))?;

        let mut cmd = if cfg!(windows) && runtime_bin.to_ascii_lowercase().ends_with(".cmd") {
            let mut c = Command::new("cmd.exe");
            c.arg("/C").arg(&runtime_bin);
            if is_bun {
                c.arg("run");
            }
            c.arg(&script_path);
            c
        } else {
            let mut c = Command::new(&runtime_bin);
            if is_bun {
                c.arg("run");
            }
            c.arg(&script_path);
            c
        };
        cmd.current_dir(&ctx.workspace_dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);

        let run = tokio::time::timeout(Duration::from_millis(timeout_ms), cmd.output()).await;
        let _ = std::fs::remove_file(&script_path);

        match run {
            Ok(Ok(out)) => {
                let stdout = String::from_utf8_lossy(&out.stdout).to_string();
                let stderr = String::from_utf8_lossy(&out.stderr).to_string();
                let mut parsed_result = Value::Null;
                let mut logs = Vec::new();
                for line in stdout.lines() {
                    if let Some(rest) = line.strip_prefix("__ONETHY_RESULT__:") {
                        parsed_result = serde_json::from_str(rest).unwrap_or_else(|_| json!(rest));
                    } else {
                        logs.push(line.to_string());
                    }
                }
                Ok(ToolExecutionResult {
                    output: truncate_output(
                        serde_json::to_string_pretty(&json!({
                            "runtime": if is_bun { "bun" } else { "node" },
                            "ok": out.status.success(),
                            "exitCode": out.status.code().unwrap_or(-1),
                            "result": parsed_result,
                            "stdout": logs.join("\n"),
                            "stderr": stderr,
                        }))
                        .unwrap_or_default(),
                    ),
                    is_error: !out.status.success(),
                })
            }
            Ok(Err(e)) => Err(ToolError::Execution(e.to_string())),
            Err(_) => Err(ToolError::Execution(format!(
                "codemode_exec timed out after {timeout_ms}ms"
            ))),
        }
    }
}

fn find_executable_in_path(bin: &str) -> Option<String> {
    let checker = if cfg!(windows) { "where.exe" } else { "which" };
    let mut cmd = std::process::Command::new(checker);
    cmd.arg(bin).stdin(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let lines: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();
    if cfg!(windows) {
        lines
            .iter()
            .find(|p| p.to_ascii_lowercase().ends_with(".exe"))
            .or_else(|| lines.iter().find(|p| p.to_ascii_lowercase().ends_with(".cmd")))
            .cloned()
    } else {
        lines.into_iter().next()
    }
}

fn resolve_js_runtime() -> Option<(String, bool)> {
    // Prefer native `.exe` binaries (fast, no cmd.exe quoting issues) before `.cmd` shims.
    if let Some(bun) = find_executable_in_path("bun") {
        if !cfg!(windows) || bun.to_ascii_lowercase().ends_with(".exe") {
            return Some((bun, true));
        }
    }
    if let Some(node) = find_executable_in_path("node") {
        return Some((node, false));
    }
    if let Some(bun) = find_executable_in_path("bun") {
        return Some((bun, true));
    }
    None
}

struct SemanticIndexTool;
#[async_trait]
impl Tool for SemanticIndexTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "semantic_index".to_string(),
            description: "Build or refresh the local vector semantic index over workspace code and memory files.".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        bridge_op(ctx, "semantic.index", args).await
    }
}

#[allow(dead_code)]
struct SemanticSearchTool;
#[async_trait]
impl Tool for SemanticSearchTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "semantic_search".to_string(),
            description: "Search indexed workspace files and memory bank entries using local vector cosine similarity.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "integer" },
                    "source": { "type": "string", "enum": ["file", "memory"] }
                },
                "required": ["query"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        bridge_op(ctx, "semantic.search", args).await
    }
}

struct GoalStartTool;
#[async_trait]
impl Tool for GoalStartTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "goal_start".to_string(),
            description: "Start a persistent autonomous Goal loop on the current session with an optional verification command.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "objective": { "type": "string" },
                    "verifyCommand": { "type": "string" },
                    "maxIterations": { "type": "integer" }
                },
                "required": ["objective"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        bridge_op(ctx, "goal.start", args).await
    }
}

struct GoalStatusTool;
#[async_trait]
impl Tool for GoalStatusTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "goal_status".to_string(),
            description: "List persistent Goal runs and their iteration/verification history.".to_string(),
            input_schema: json!({ "type": "object", "properties": { "id": { "type": "string" } } }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        bridge_op(ctx, "goal.status", args).await
    }
}

struct GoalStopTool;
#[async_trait]
impl Tool for GoalStopTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "goal_stop".to_string(),
            description: "Pause, complete, or cancel an active persistent Goal run.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "status": { "type": "string", "enum": ["paused", "completed", "cancelled"] }
                },
                "required": ["id"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        bridge_op(ctx, "goal.stop", args).await
    }
}

struct WslExecTool;
#[async_trait]
impl Tool for WslExecTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "wsl_exec".to_string(),
            description: "Run a shell command inside a Windows Subsystem for Linux (WSL) distribution.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "distro": { "type": "string" },
                    "command": { "type": "string" }
                },
                "required": ["command"]
            }),
            requires_approval: true,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        bridge_op(ctx, "wsl.exec", args).await
    }
}

struct LspDefinitionTool;
#[async_trait]
impl Tool for LspDefinitionTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "lsp_definition".to_string(),
            description: "Go to symbol definition via LSP at a 1-based line and column in a workspace source file.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "line": { "type": "integer" },
                    "character": { "type": "integer" }
                },
                "required": ["path", "line", "character"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        bridge_op(ctx, "lsp.definition", args).await
    }
}

struct LspReferencesTool;
#[async_trait]
impl Tool for LspReferencesTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "lsp_references".to_string(),
            description: "Find all workspace references to a symbol via LSP at a 1-based line and column.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "line": { "type": "integer" },
                    "character": { "type": "integer" },
                    "includeDeclaration": { "type": "boolean" }
                },
                "required": ["path", "line", "character"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        bridge_op(ctx, "lsp.references", args).await
    }
}

struct BgTaskEntry {
    id: String,
    command: String,
    cwd: String,
    pid: Option<u32>,
    started: Instant,
    running: bool,
    exit_code: Option<i32>,
    logs: String,
}

const MAX_BG_LOG_BYTES: usize = 256 * 1024;

fn bg_tasks() -> &'static Mutex<BTreeMap<String, Arc<Mutex<BgTaskEntry>>>> {
    static TASKS: OnceLock<Mutex<BTreeMap<String, Arc<Mutex<BgTaskEntry>>>>> = OnceLock::new();
    TASKS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn append_bg_log(entry: &Arc<Mutex<BgTaskEntry>>, chunk: &str) {
    if let Ok(mut g) = entry.lock() {
        g.logs.push_str(chunk);
        if g.logs.len() > MAX_BG_LOG_BYTES {
            let cut = g.logs.len() - MAX_BG_LOG_BYTES;
            let mut idx = cut;
            while !g.logs.is_char_boundary(idx) && idx < g.logs.len() {
                idx += 1;
            }
            g.logs.drain(..idx);
        }
    }
}

async fn kill_pid_tree(pid: u32) {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("taskkill.exe");
        cmd.args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000);
        let _ = cmd.status().await;
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("kill");
        cmd.args(["-9", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = cmd.status().await;
    }
}

struct BackgroundTaskTool;
#[async_trait]
impl Tool for BackgroundTaskTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "background_task".to_string(),
            description: "Start, inspect logs of, list, or stop long-running background processes/dev servers (e.g. `npm run dev`, `cargo run`, `python -m http.server`) without blocking the 60s shell timeout.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["start", "list", "logs", "stop", "stop_all"] },
                    "command": { "type": "string", "description": "Shell command to launch (for action='start')." },
                    "cwd": { "type": "string", "description": "Optional workspace-relative working directory." },
                    "task_id": { "type": "string", "description": "Task ID (for action='logs' or 'stop')." },
                    "tail_lines": { "type": "integer", "description": "Number of recent log lines to return (default 100)." }
                },
                "required": ["action"]
            }),
            requires_approval: true,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `action`".to_string()))?;

        match action {
            "start" => {
                let command = args
                    .get("command")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| ToolError::InvalidArgs("action='start' requires `command`".to_string()))?;
                let cwd = if let Some(rel) = args.get("cwd").and_then(Value::as_str) {
                    resolve_workspace_path(&ctx.workspace_dir, rel)?
                } else {
                    ctx.workspace_dir.clone()
                };
                let mut cmd = if cfg!(windows) {
                    let mut c = Command::new("powershell.exe");
                    let wrapped = format!(
                        "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); $OutputEncoding = [Console]::OutputEncoding; {command}"
                    );
                    c.args(["-NoProfile", "-Command", &wrapped]);
                    #[cfg(windows)]
                    c.creation_flags(0x0800_0000);
                    c
                } else {
                    let mut c = Command::new("sh");
                    c.args(["-lc", command]);
                    c
                };
                cmd.current_dir(&cwd)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let mut child = cmd
                    .spawn()
                    .map_err(|e| ToolError::Execution(format!("failed to start background task: {e}")))?;
                let pid = child.id();
                let id = format!("bg_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
                let entry = Arc::new(Mutex::new(BgTaskEntry {
                    id: id.clone(),
                    command: command.to_string(),
                    cwd: cwd.display().to_string(),
                    pid,
                    started: Instant::now(),
                    running: true,
                    exit_code: None,
                    logs: String::new(),
                }));
                if let Ok(mut map) = bg_tasks().lock() {
                    map.insert(id.clone(), Arc::clone(&entry));
                }
                if let Some(mut out) = child.stdout.take() {
                    let e = Arc::clone(&entry);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        while let Ok(n) = out.read(&mut buf).await {
                            if n == 0 {
                                break;
                            }
                            append_bg_log(&e, &String::from_utf8_lossy(&buf[..n]));
                        }
                    });
                }
                if let Some(mut err) = child.stderr.take() {
                    let e = Arc::clone(&entry);
                    tokio::spawn(async move {
                        let mut buf = [0u8; 4096];
                        while let Ok(n) = err.read(&mut buf).await {
                            if n == 0 {
                                break;
                            }
                            append_bg_log(&e, &String::from_utf8_lossy(&buf[..n]));
                        }
                    });
                }
                let e_wait = Arc::clone(&entry);
                tokio::spawn(async move {
                    let code = child.wait().await.ok().and_then(|s| s.code());
                    if let Ok(mut g) = e_wait.lock() {
                        g.running = false;
                        g.exit_code = code;
                    }
                });
                // Brief settle window so immediate boot logs/errors are already captured
                tokio::time::sleep(Duration::from_millis(250)).await;
                let (running, exit_code, snippet) = entry
                    .lock()
                    .map(|g| (g.running, g.exit_code, g.logs.chars().take(1200).collect::<String>()))
                    .unwrap_or((true, None, String::new()));
                Ok(ok_val(json!({
                    "task_id": id,
                    "pid": pid,
                    "command": command,
                    "cwd": cwd.display().to_string(),
                    "running": running,
                    "exit_code": exit_code,
                    "initial_output": snippet,
                })))
            }
            "list" => {
                let items: Vec<Value> = bg_tasks()
                    .lock()
                    .map(|map| {
                        map.values()
                            .filter_map(|e| {
                                e.lock().ok().map(|g| {
                                    json!({
                                        "task_id": g.id,
                                        "pid": g.pid,
                                        "command": g.command,
                                        "cwd": g.cwd,
                                        "running": g.running,
                                        "exit_code": g.exit_code,
                                        "uptime_ms": g.started.elapsed().as_millis(),
                                        "log_bytes": g.logs.len(),
                                    })
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(ok_val(json!({ "count": items.len(), "tasks": items })))
            }
            "logs" => {
                let task_id = args
                    .get("task_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ToolError::InvalidArgs("action='logs' requires `task_id`".to_string()))?;
                let tail_lines = args
                    .get("tail_lines")
                    .and_then(Value::as_u64)
                    .unwrap_or(100)
                    .clamp(1, 1000) as usize;
                let entry = bg_tasks()
                    .lock()
                    .ok()
                    .and_then(|m| m.get(task_id).cloned())
                    .ok_or_else(|| ToolError::Execution(format!("background task `{task_id}` not found")))?;
                let (running, exit_code, pid, text) = entry
                    .lock()
                    .map(|g| {
                        let lines: Vec<&str> = g.logs.lines().collect();
                        let start = lines.len().saturating_sub(tail_lines);
                        (g.running, g.exit_code, g.pid, lines[start..].join("\n"))
                    })
                    .map_err(|_| ToolError::Execution("task lock poisoned".to_string()))?;
                Ok(ok_val(json!({
                    "task_id": task_id,
                    "pid": pid,
                    "running": running,
                    "exit_code": exit_code,
                    "logs": text,
                })))
            }
            "stop" => {
                let task_id = args
                    .get("task_id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ToolError::InvalidArgs("action='stop' requires `task_id`".to_string()))?;
                let entry = bg_tasks()
                    .lock()
                    .ok()
                    .and_then(|m| m.get(task_id).cloned())
                    .ok_or_else(|| ToolError::Execution(format!("background task `{task_id}` not found")))?;
                let pid = entry.lock().ok().and_then(|g| g.pid);
                if let Some(p) = pid {
                    kill_pid_tree(p).await;
                }
                if let Ok(mut g) = entry.lock() {
                    g.running = false;
                }
                Ok(ok_val(json!({ "task_id": task_id, "stopped": true, "pid": pid })))
            }
            "stop_all" => {
                let pids: Vec<(String, Option<u32>, Arc<Mutex<BgTaskEntry>>)> = bg_tasks()
                    .lock()
                    .map(|map| {
                        map.iter()
                            .map(|(k, v)| (k.clone(), v.lock().ok().and_then(|g| g.pid), Arc::clone(v)))
                            .collect()
                    })
                    .unwrap_or_default();
                let mut stopped = Vec::new();
                for (id, pid, entry) in pids {
                    if let Some(p) = pid {
                        kill_pid_tree(p).await;
                    }
                    if let Ok(mut g) = entry.lock() {
                        g.running = false;
                    }
                    stopped.push(id);
                }
                Ok(ok_val(json!({ "stopped": stopped })))
            }
            other => Err(ToolError::InvalidArgs(format!("unknown background_task action `{other}`"))),
        }
    }
}

struct ReadMediaTool;
#[async_trait]
impl Tool for ReadMediaTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "read_media".to_string(),
            description: "Inspect a local workspace image (PNG/JPG/WebP/GIF — automatically attached for multimodal vision) or extract readable text from PDF, DOCX, XLSX, CSV, or SVG files.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Workspace-relative or absolute path to the media/document file." },
                    "maxChars": { "type": "integer", "description": "Max characters of extracted text for documents (default 16000)." }
                },
                "required": ["path"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let raw_path = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `path`".to_string()))?;
        let target = resolve_workspace_path(&ctx.workspace_dir, raw_path)?;
        if !target.is_file() {
            return Err(ToolError::Execution(format!("file not found: {}", target.display())));
        }
        let max_chars = args
            .get("maxChars")
            .and_then(Value::as_u64)
            .unwrap_or(16_000)
            .clamp(500, 60_000) as usize;
        let ext = target
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        let img_mime = match ext.as_str() {
            "png" => Some("image/png"),
            "jpg" | "jpeg" => Some("image/jpeg"),
            "webp" => Some("image/webp"),
            "gif" => Some("image/gif"),
            "bmp" => Some("image/bmp"),
            _ => None,
        };
        if let Some(mime) = img_mime {
            let meta = std::fs::metadata(&target).map_err(|e| ToolError::Execution(e.to_string()))?;
            if meta.len() > 6_000_000 {
                return Err(ToolError::Execution(format!(
                    "image `{}` is too large ({} bytes, max 6 MB)",
                    target.display(),
                    meta.len()
                )));
            }
            return Ok(ok_val(json!({
                "kind": "image",
                "path": target.display().to_string(),
                "mime": mime,
                "bytes": meta.len(),
                "visionAttached": true,
            })));
        }

        if matches!(ext.as_str(), "csv" | "tsv" | "svg" | "xml" | "txt" | "md" | "json") {
            let content = std::fs::read_to_string(&target).map_err(|e| ToolError::Execution(e.to_string()))?;
            let clipped: String = content.chars().take(max_chars).collect();
            return Ok(ok_val(json!({
                "kind": ext,
                "path": target.display().to_string(),
                "chars": content.chars().count(),
                "text": clipped,
            })));
        }

        if matches!(ext.as_str(), "docx" | "xlsx") && cfg!(windows) {
            let escaped = target.display().to_string().replace('\'', "''");
            let script = if ext == "docx" {
                format!(
                    "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); Add-Type -AssemblyName System.IO.Compression.FileSystem; $z = [System.IO.Compression.ZipFile]::OpenRead('{escaped}'); try {{ $e = $z.GetEntry('word/document.xml'); if ($e) {{ $sr = New-Object System.IO.StreamReader($e.Open()); [xml]$x = $sr.ReadToEnd(); $sr.Close(); ($x.SelectNodes('//*[local-name()=\"p\"]') | ForEach-Object {{ $_.InnerText }}) -join \"`n\" }} }} finally {{ $z.Dispose() }}"
                )
            } else {
                format!(
                    "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); Add-Type -AssemblyName System.IO.Compression.FileSystem; $z = [System.IO.Compression.ZipFile]::OpenRead('{escaped}'); try {{ $ss = @(); $se = $z.GetEntry('xl/sharedStrings.xml'); if ($se) {{ $sr = New-Object System.IO.StreamReader($se.Open()); [xml]$sx = $sr.ReadToEnd(); $sr.Close(); $ss = @($sx.SelectNodes('//*[local-name()=\"si\"]') | ForEach-Object {{ $_.InnerText }}) }}; $out = @(); foreach ($sh in ($z.Entries | Where-Object {{ $_.FullName -like 'xl/worksheets/sheet*.xml' }} | Sort-Object FullName)) {{ $sr = New-Object System.IO.StreamReader($sh.Open()); [xml]$x = $sr.ReadToEnd(); $sr.Close(); $out += ('=== ' + $sh.Name + ' ==='); foreach ($row in ($x.SelectNodes('//*[local-name()=\"row\"]') | Select-Object -First 200)) {{ $cells = @(); foreach ($c in $row.SelectNodes('*[local-name()=\"c\"]')) {{ $t = $c.GetAttribute('t'); $v = $c.InnerText; if ($t -eq 's' -and $v -match '^\\d+$' -and [int]$v -lt $ss.Count) {{ $cells += $ss[[int]$v] }} else {{ $cells += $v }} }}; $out += ($cells -join \"`t\") }} }}; $out -join \"`n\" }} finally {{ $z.Dispose() }}"
                )
            };
            let mut cmd = Command::new("powershell.exe");
            cmd.args(["-NoProfile", "-Command", &script])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            cmd.creation_flags(0x0800_0000);
            let out = cmd.output().await.map_err(|e| ToolError::Execution(e.to_string()))?;
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let clipped: String = text.chars().take(max_chars).collect();
            return Ok(ok_val(json!({
                "kind": ext,
                "path": target.display().to_string(),
                "chars": text.chars().count(),
                "text": clipped,
            })));
        }

        if ext == "pdf" {
            // Try pdftotext or python pypdf/pymupdf first; fallback to native printable text extraction
            let mut extracted = String::new();
            let mut py = Command::new("python");
            py.args([
                "-c",
                "import sys\np=sys.argv[1]\ntry:\n import pypdf; r=pypdf.PdfReader(p); print('\\n'.join((pg.extract_text() or '') for pg in r.pages[:40]))\nexcept Exception:\n try:\n  import fitz; d=fitz.open(p); print('\\n'.join(pg.get_text() for pg in d[:40]))\n except Exception:\n  sys.exit(2)",
                &target.display().to_string(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
            #[cfg(windows)]
            py.creation_flags(0x0800_0000);
            if let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(12), py.output()).await {
                if out.status.success() {
                    extracted = String::from_utf8_lossy(&out.stdout).trim().to_string();
                }
            }
            if extracted.is_empty() {
                let raw = std::fs::read(&target).map_err(|e| ToolError::Execution(e.to_string()))?;
                let mut cur = String::new();
                let mut chunks = Vec::new();
                for &b in &raw {
                    if (0x20..=0x7E).contains(&b) || b == b'\n' || b == b'\t' {
                        cur.push(b as char);
                    } else {
                        if cur.trim().len() >= 6 {
                            chunks.push(cur.trim().to_string());
                        }
                        cur.clear();
                    }
                    if chunks.len() >= 400 {
                        break;
                    }
                }
                extracted = chunks.join("\n");
            }
            let clipped: String = extracted.chars().take(max_chars).collect();
            return Ok(ok_val(json!({
                "kind": "pdf",
                "path": target.display().to_string(),
                "chars": extracted.chars().count(),
                "text": clipped,
            })));
        }

        Err(ToolError::InvalidArgs(format!(
            "unsupported media/document extension `.{ext}` (supported: png, jpg, webp, gif, bmp, pdf, docx, xlsx, csv, tsv, svg)"
        )))
    }
}
