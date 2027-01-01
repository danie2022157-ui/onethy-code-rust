use crate::{truncate_output, Tool, ToolContext, ToolError, ToolExecutionResult, ToolRegistry};
use async_trait::async_trait;
use onethy_protocol::ToolDefinition;
use serde_json::{json, Value};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;

pub fn register_advanced_tools(registry: &mut ToolRegistry) {
    registry.register(Arc::new(LspStatusTool));
    registry.register(Arc::new(LspDiagnosticsTool));
    registry.register(Arc::new(LspHoverTool));
    registry.register(Arc::new(CodeModeExecTool));
    registry.register(Arc::new(SemanticIndexTool));
    registry.register(Arc::new(SemanticSearchTool));
    registry.register(Arc::new(GoalStartTool));
    registry.register(Arc::new(GoalStatusTool));
    registry.register(Arc::new(GoalStopTool));
    registry.register(Arc::new(WslExecTool));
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
