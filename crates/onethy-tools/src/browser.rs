use crate::{Tool, ToolContext, ToolError, ToolExecutionResult, ToolRegistry};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use onethy_browser::{
    BrowserError, BrowserRuntime, ControlMode, NavigationAction, NavigationActor, ViewportConfig,
};
use onethy_protocol::ToolDefinition;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

fn require_browser(ctx: &ToolContext) -> Result<&Arc<BrowserRuntime>, ToolError> {
    ctx.browser.as_ref().ok_or_else(|| {
        ToolError::Execution("BrowserRuntime is not attached to this tool context".into())
    })
}

fn map_err(err: BrowserError) -> ToolError {
    match err {
        BrowserError::InvalidInput(msg) => ToolError::InvalidArgs(msg),
        other => ToolError::Execution(other.to_string()),
    }
}

fn ok_json(val: Value) -> ToolExecutionResult {
    ToolExecutionResult {
        output: serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string()),
        is_error: false,
    }
}

fn tab_id_arg(args: &Value) -> Option<u64> {
    args.get("tab_id").and_then(Value::as_u64)
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ToolError::InvalidArgs(format!("missing required string parameter `{key}`")))
}

/// Registers the compact `browser` super-tool (covering all 31 native browser actions
/// in a single schema to minimize fixed LLM prompt token overhead) and keeps all 31
/// legacy `browser_*` names registered as hidden aliases for 100% backwards compatibility.
pub fn register_browser_tools(registry: &mut ToolRegistry) {
    registry.register(Arc::new(BrowserSuperTool));

    // Legacy granular aliases (hidden from definitions(), still callable via call())
    // Tabs & Navigation (9)
    registry.register_hidden(Arc::new(BrowserTabsTool));
    registry.register_hidden(Arc::new(BrowserOpenTool));
    registry.register_hidden(Arc::new(BrowserCloseTool));
    registry.register_hidden(Arc::new(BrowserSelectTabTool));
    registry.register_hidden(Arc::new(BrowserNavigateTool));
    registry.register_hidden(Arc::new(BrowserBackTool));
    registry.register_hidden(Arc::new(BrowserForwardTool));
    registry.register_hidden(Arc::new(BrowserReloadTool));
    registry.register_hidden(Arc::new(BrowserWaitTool));
    // Inspection (6)
    registry.register_hidden(Arc::new(BrowserSnapshotTool));
    registry.register_hidden(Arc::new(BrowserScreenshotTool));
    registry.register_hidden(Arc::new(BrowserEvalTool));
    registry.register_hidden(Arc::new(BrowserConsoleTool));
    registry.register_hidden(Arc::new(BrowserNetworkTool));
    registry.register_hidden(Arc::new(BrowserCookiesTool));
    // Interaction (11)
    registry.register_hidden(Arc::new(BrowserClickTool));
    registry.register_hidden(Arc::new(BrowserHoverTool));
    registry.register_hidden(Arc::new(BrowserFillTool));
    registry.register_hidden(Arc::new(BrowserFillFormTool));
    registry.register_hidden(Arc::new(BrowserSelectTool));
    registry.register_hidden(Arc::new(BrowserCheckTool));
    registry.register_hidden(Arc::new(BrowserPressTool));
    registry.register_hidden(Arc::new(BrowserScrollTool));
    registry.register_hidden(Arc::new(BrowserDragTool));
    registry.register_hidden(Arc::new(BrowserUploadTool));
    registry.register_hidden(Arc::new(BrowserDropFilesTool));
    // Control (5)
    registry.register_hidden(Arc::new(BrowserPauseTool));
    registry.register_hidden(Arc::new(BrowserResumeTool));
    registry.register_hidden(Arc::new(BrowserHandoffTool));
    registry.register_hidden(Arc::new(BrowserSetViewportTool));
    registry.register_hidden(Arc::new(BrowserFindTool));
}

struct BrowserSuperTool;
#[async_trait]
impl Tool for BrowserSuperTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser".into(),
            description: "Control OnethyCode's native embedded GPU browser (shared tabs with live visual cursor). Workflow: open/navigate -> snapshot (returns @eN element refs) -> click/fill/press/scroll -> screenshot (auto-attached for vision) / eval / console / network. Use `handoff` to pause for user login/CAPTCHA.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "tabs", "open", "close", "select_tab", "navigate", "back", "forward", "reload", "wait",
                            "snapshot", "screenshot", "eval", "console", "network", "cookies",
                            "click", "hover", "fill", "fill_form", "select", "check", "press", "scroll", "drag", "upload", "drop_files",
                            "pause", "resume", "handoff", "set_viewport", "find"
                        ]
                    },
                    "tab_id": { "type": "integer", "description": "Optional tab ID (defaults to active tab)." },
                    "url": { "type": "string", "description": "URL for open/navigate." },
                    "target": { "type": "string", "description": "@eN ref from snapshot or CSS selector (click/hover/fill/select/check/upload/drop_files)." },
                    "ref": { "type": "string", "description": "Alias for target." },
                    "value": { "type": "string", "description": "Text/option value (fill/select)." },
                    "fields": { "type": "array", "items": { "type": "object" }, "description": "Array of {target/ref, value} for fill_form." },
                    "checked": { "type": "boolean", "description": "Checkbox state (check)." },
                    "key": { "type": "string", "description": "Key name e.g. Enter, Tab, Escape (press)." },
                    "mods": { "type": "integer", "description": "Modifier bitmask for press." },
                    "button": { "type": "string", "enum": ["primary", "secondary", "middle"] },
                    "clicks": { "type": "integer" },
                    "dx": { "type": "number" },
                    "dy": { "type": "number" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "from": { "type": "string", "description": "Drag source @eN/selector." },
                    "to": { "type": "string", "description": "Drag target @eN/selector." },
                    "files": { "type": "array", "items": { "type": "string" }, "description": "Workspace file paths (upload/drop_files)." },
                    "selector": { "type": "string", "description": "CSS selector (wait)." },
                    "text": { "type": "string", "description": "Text substring to wait for (wait)." },
                    "timeout_ms": { "type": "integer", "description": "Wait timeout in ms (default 10000)." },
                    "expression": { "type": "string", "description": "JS expression (eval)." },
                    "full_page": { "type": "boolean", "description": "Full-page capture (screenshot)." },
                    "path": { "type": "string", "description": "Optional save path (screenshot)." },
                    "level": { "type": "string", "description": "Console level filter: log|info|warning|error." },
                    "request_id": { "type": "string", "description": "Request ID to fetch response body (network)." },
                    "limit": { "type": "integer" },
                    "clear": { "type": "boolean" },
                    "ignore_cache": { "type": "boolean", "description": "Hard reload (reload)." },
                    "reason": { "type": "string", "description": "Human-readable reason (handoff)." },
                    "preset": { "type": "string", "description": "desktop|tablet|mobile|custom (set_viewport)." },
                    "width": { "type": "integer" },
                    "height": { "type": "integer" },
                    "scale": { "type": "number" },
                    "mobile": { "type": "boolean" },
                    "profile": { "type": "string" },
                    "incognito": { "type": "boolean" },
                    "query": { "type": "string", "description": "Search query (find)." },
                    "forward": { "type": "boolean" },
                    "match_case": { "type": "boolean" },
                    "find_next": { "type": "boolean" },
                    "stop": { "type": "boolean" }
                },
                "required": ["action"]
            }),
            requires_approval: false,
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let action = str_arg(&args, "action")?;
        match action {
            "tabs" | "list_tabs" => BrowserTabsTool.execute(args, ctx).await,
            "open" | "open_tab" => BrowserOpenTool.execute(args, ctx).await,
            "close" | "close_tab" => BrowserCloseTool.execute(args, ctx).await,
            "select_tab" | "switch_tab" => BrowserSelectTabTool.execute(args, ctx).await,
            "navigate" | "goto" => BrowserNavigateTool.execute(args, ctx).await,
            "back" => BrowserBackTool.execute(args, ctx).await,
            "forward" => BrowserForwardTool.execute(args, ctx).await,
            "reload" => BrowserReloadTool.execute(args, ctx).await,
            "wait" => BrowserWaitTool.execute(args, ctx).await,
            "snapshot" => BrowserSnapshotTool.execute(args, ctx).await,
            "screenshot" | "take_screenshot" => BrowserScreenshotTool.execute(args, ctx).await,
            "eval" | "evaluate" => BrowserEvalTool.execute(args, ctx).await,
            "console" => BrowserConsoleTool.execute(args, ctx).await,
            "network" => BrowserNetworkTool.execute(args, ctx).await,
            "cookies" => BrowserCookiesTool.execute(args, ctx).await,
            "click" => BrowserClickTool.execute(args, ctx).await,
            "hover" => BrowserHoverTool.execute(args, ctx).await,
            "fill" | "type" => BrowserFillTool.execute(args, ctx).await,
            "fill_form" => BrowserFillFormTool.execute(args, ctx).await,
            "select" => BrowserSelectTool.execute(args, ctx).await,
            "check" => BrowserCheckTool.execute(args, ctx).await,
            "press" => BrowserPressTool.execute(args, ctx).await,
            "scroll" => BrowserScrollTool.execute(args, ctx).await,
            "drag" => BrowserDragTool.execute(args, ctx).await,
            "upload" => BrowserUploadTool.execute(args, ctx).await,
            "drop_files" => BrowserDropFilesTool.execute(args, ctx).await,
            "pause" => BrowserPauseTool.execute(args, ctx).await,
            "resume" => BrowserResumeTool.execute(args, ctx).await,
            "handoff" => BrowserHandoffTool.execute(args, ctx).await,
            "set_viewport" => BrowserSetViewportTool.execute(args, ctx).await,
            "find" => BrowserFindTool.execute(args, ctx).await,
            other => Err(ToolError::InvalidArgs(format!("unknown browser action `{other}`"))),
        }
    }
}

// ────────────────────────── Tabs & Navigation ──────────────────────────

struct BrowserTabsTool;
#[async_trait]
impl Tool for BrowserTabsTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_tabs".into(),
            description: "List all open native browser tabs, active tab ID, and control mode.".into(),
            input_schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        }
    }
    async fn execute(&self, _args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        Ok(ok_json(json!({
            "active_tab_id": rt.active_tab_id(),
            "tabs": rt.list_tabs(),
        })))
    }
}

struct BrowserOpenTool;
#[async_trait]
impl Tool for BrowserOpenTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_open".into(),
            description: "Open a new native browser tab at the given URL (starts the browser engine lazily if needed).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "URL to open (default about:blank)" },
                    "profile": { "type": "string", "description": "Optional profile ID (default: 'default')" },
                    "incognito": { "type": "boolean", "description": "Open in an ephemeral incognito profile" },
                    "width": { "type": "integer", "description": "Initial viewport width (default 1280)" },
                    "height": { "type": "integer", "description": "Initial viewport height (default 800)" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let url = args.get("url").and_then(Value::as_str).unwrap_or("about:blank");
        let profile = args.get("profile").and_then(Value::as_str);
        let incognito = args.get("incognito").and_then(Value::as_bool).unwrap_or(false);
        let width = args.get("width").and_then(Value::as_u64).unwrap_or(1280) as u32;
        let height = args.get("height").and_then(Value::as_u64).unwrap_or(800) as u32;
        let tab = rt
            .open_tab(
                url,
                profile,
                incognito,
                width,
                height,
                NavigationActor::Agent,
                ctx.session_id.as_deref(),
            )
            .await
            .map_err(map_err)?;
        Ok(ok_json(json!({ "tab": tab })))
    }
}

struct BrowserCloseTool;
#[async_trait]
impl Tool for BrowserCloseTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_close".into(),
            description: "Close a native browser tab by tab_id (defaults to active tab).".into(),
            input_schema: json!({
                "type": "object",
                "properties": { "tab_id": { "type": "integer" } }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let tab_id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let next = rt.close_tab(tab_id).await.map_err(map_err)?;
        Ok(ok_json(json!({ "closed": tab_id, "active_tab_id": next })))
    }
}

struct BrowserSelectTabTool;
#[async_trait]
impl Tool for BrowserSelectTabTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_select_tab".into(),
            description: "Focus and select a specific native browser tab by tab_id.".into(),
            input_schema: json!({
                "type": "object",
                "properties": { "tab_id": { "type": "integer" } },
                "required": ["tab_id"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let tab_id = tab_id_arg(&args)
            .ok_or_else(|| ToolError::InvalidArgs("missing required `tab_id`".into()))?;
        let tab = rt.select_tab(tab_id).await.map_err(map_err)?;
        Ok(ok_json(json!({ "tab": tab })))
    }
}

struct BrowserNavigateTool;
#[async_trait]
impl Tool for BrowserNavigateTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_navigate".into(),
            description: "Navigate a native browser tab to a URL (opens a new tab if none exist).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "tab_id": { "type": "integer" }
                },
                "required": ["url"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let url = str_arg(&args, "url")?;
        let tab = match rt.resolve_tab_id(tab_id_arg(&args)) {
            Ok(id) => rt
                .navigate(id, url, NavigationActor::Agent)
                .await
                .map_err(map_err)?,
            Err(_) => rt
                .open_tab(
                    url,
                    None,
                    false,
                    1280,
                    800,
                    NavigationActor::Agent,
                    ctx.session_id.as_deref(),
                )
                .await
                .map_err(map_err)?,
        };
        Ok(ok_json(json!({ "tab": tab })))
    }
}

struct BrowserBackTool;
#[async_trait]
impl Tool for BrowserBackTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_back".into(),
            description: "Navigate back in history on a native browser tab.".into(),
            input_schema: json!({ "type": "object", "properties": { "tab_id": { "type": "integer" } } }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let tab = rt
            .navigation_action(id, NavigationAction::Back, NavigationActor::Agent)
            .await
            .map_err(map_err)?;
        Ok(ok_json(json!({ "tab": tab })))
    }
}

struct BrowserForwardTool;
#[async_trait]
impl Tool for BrowserForwardTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_forward".into(),
            description: "Navigate forward in history on a native browser tab.".into(),
            input_schema: json!({ "type": "object", "properties": { "tab_id": { "type": "integer" } } }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let tab = rt
            .navigation_action(id, NavigationAction::Forward, NavigationActor::Agent)
            .await
            .map_err(map_err)?;
        Ok(ok_json(json!({ "tab": tab })))
    }
}

struct BrowserReloadTool;
#[async_trait]
impl Tool for BrowserReloadTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_reload".into(),
            description: "Reload a native browser tab (optionally bypassing cache).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tab_id": { "type": "integer" },
                    "ignore_cache": { "type": "boolean" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let action = if args.get("ignore_cache").and_then(Value::as_bool).unwrap_or(false) {
            NavigationAction::ReloadIgnoreCache
        } else {
            NavigationAction::Reload
        };
        let tab = rt
            .navigation_action(id, action, NavigationActor::Agent)
            .await
            .map_err(map_err)?;
        Ok(ok_json(json!({ "tab": tab })))
    }
}

struct BrowserWaitTool;
#[async_trait]
impl Tool for BrowserWaitTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_wait".into(),
            description: "Wait for a CSS selector, text substring, or page load completion on a browser tab.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tab_id": { "type": "integer" },
                    "selector": { "type": "string" },
                    "text": { "type": "string" },
                    "timeout_ms": { "type": "integer", "description": "Timeout in ms (default 10000, max 30000)" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let selector = args.get("selector").and_then(Value::as_str);
        let text = args.get("text").and_then(Value::as_str);
        let timeout_ms = args.get("timeout_ms").and_then(Value::as_u64).unwrap_or(10_000);
        let res = rt.wait_for(id, selector, text, timeout_ms).await.map_err(map_err)?;
        Ok(ok_json(res))
    }
}

// ────────────────────────── Inspection ──────────────────────────

struct BrowserSnapshotTool;
#[async_trait]
impl Tool for BrowserSnapshotTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_snapshot".into(),
            description: "Capture a semantic accessibility snapshot of the page with deterministic element refs (@e1, @e2, ...) for clicking and filling.".into(),
            input_schema: json!({ "type": "object", "properties": { "tab_id": { "type": "integer" } } }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let snap = rt.snapshot(id).await.map_err(map_err)?;
        Ok(ok_json(json!({
            "tab_id": snap.tab_id,
            "generation": snap.generation,
            "url": snap.url,
            "title": snap.title,
            "source": snap.source,
            "element_count": snap.elements.len(),
            "outline": snap.outline,
        })))
    }
}

struct BrowserScreenshotTool;
#[async_trait]
impl Tool for BrowserScreenshotTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_screenshot".into(),
            description: "Capture a native PNG screenshot of a browser tab (optionally saving inside the workspace).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tab_id": { "type": "integer" },
                    "full_page": { "type": "boolean" },
                    "path": { "type": "string", "description": "Optional workspace-relative PNG output path" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let full_page = args.get("full_page").and_then(Value::as_bool).unwrap_or(false);
        let bytes = rt.screenshot_png(id, full_page).await.map_err(map_err)?;

        let saved_path = if let Some(rel) = args.get("path").and_then(Value::as_str) {
            let dest = crate::resolve_workspace_path(&ctx.workspace_dir, rel)?;
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| ToolError::Execution(e.to_string()))?;
            }
            std::fs::write(&dest, &bytes).map_err(|e| ToolError::Execution(e.to_string()))?;
            Some(dest.to_string_lossy().to_string())
        } else {
            let cap_dir = rt.data_dir().join("browser-captures");
            let _ = std::fs::create_dir_all(&cap_dir);
            let file = cap_dir.join(format!("shot-{id}-{}.png", uuid::Uuid::new_v4().simple()));
            let _ = std::fs::write(&file, &bytes);
            Some(file.to_string_lossy().to_string())
        };

        Ok(ok_json(json!({
            "tab_id": id,
            "bytes": bytes.len(),
            "path": saved_path,
            "mime": "image/png",
            "preview_b64_prefix": STANDARD.encode(&bytes[..bytes.len().min(64)]),
        })))
    }
}

struct BrowserEvalTool;
#[async_trait]
impl Tool for BrowserEvalTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_eval".into(),
            description: "Evaluate a JavaScript expression in the active page via CDP Runtime.evaluate.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "expression": { "type": "string" },
                    "tab_id": { "type": "integer" }
                },
                "required": ["expression"]
            }),
            requires_approval: true,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let expr = str_arg(&args, "expression")?;
        let val = rt.eval_js(id, expr, NavigationActor::Agent).await.map_err(map_err)?;
        Ok(ok_json(json!({ "tab_id": id, "result": val })))
    }
}

struct BrowserConsoleTool;
#[async_trait]
impl Tool for BrowserConsoleTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_console".into(),
            description: "Read captured console logs, warnings, and errors from a browser tab.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tab_id": { "type": "integer" },
                    "level": { "type": "string", "description": "Optional filter: log, info, warning, error" },
                    "limit": { "type": "integer" },
                    "clear": { "type": "boolean" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        if args.get("clear").and_then(Value::as_bool).unwrap_or(false) {
            rt.clear_console(id);
            return Ok(ok_json(json!({ "tab_id": id, "cleared": true })));
        }
        let level = args.get("level").and_then(Value::as_str);
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize;
        let entries = rt.console_entries(id, level, limit);
        Ok(ok_json(json!({ "tab_id": id, "count": entries.len(), "entries": entries })))
    }
}

struct BrowserNetworkTool;
#[async_trait]
impl Tool for BrowserNetworkTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_network".into(),
            description: "Inspect captured HTTP/fetch/XHR requests for a tab, or fetch the response body of a specific request_id.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tab_id": { "type": "integer" },
                    "request_id": { "type": "string", "description": "Optional request ID to retrieve response body" },
                    "limit": { "type": "integer" },
                    "clear": { "type": "boolean" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        if args.get("clear").and_then(Value::as_bool).unwrap_or(false) {
            rt.clear_network(id);
            return Ok(ok_json(json!({ "tab_id": id, "cleared": true })));
        }
        if let Some(req_id) = args
            .get("request_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let body = rt.network_body(id, req_id).await.map_err(map_err)?;
            return Ok(ok_json(json!({ "tab_id": id, "request_id": req_id, "body": body })));
        }
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize;
        let entries = rt.network_entries(id, limit);
        Ok(ok_json(json!({ "tab_id": id, "count": entries.len(), "requests": entries })))
    }
}

struct BrowserCookiesTool;
#[async_trait]
impl Tool for BrowserCookiesTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_cookies".into(),
            description: "List cookies for the current tab's site (sensitive/HttpOnly values are masked by default for security).".into(),
            input_schema: json!({
                "type": "object",
                "properties": { "tab_id": { "type": "integer" } }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        // Always mask sensitive cookies for autonomous agents
        let cookies = rt.cookies(id, true).await.map_err(map_err)?;
        Ok(ok_json(json!({ "tab_id": id, "cookies": cookies })))
    }
}

// ────────────────────────── Interaction ──────────────────────────

struct BrowserClickTool;
#[async_trait]
impl Tool for BrowserClickTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_click".into(),
            description: "Click an element by @eN ref from browser_snapshot (or CSS selector fallback).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "Element ref (e.g. @e3) or CSS selector" },
                    "ref": { "type": "string", "description": "Alias for target" },
                    "button": { "type": "string", "enum": ["primary", "secondary", "middle"] },
                    "clicks": { "type": "integer" },
                    "tab_id": { "type": "integer" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let target = args
            .get("target")
            .or_else(|| args.get("ref"))
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `target` or `ref`".into()))?;
        let button = args.get("button").and_then(Value::as_str).unwrap_or("primary");
        let clicks = args.get("clicks").and_then(Value::as_u64).unwrap_or(1) as u32;
        let res = rt
            .click(id, target, button, clicks, NavigationActor::Agent)
            .await
            .map_err(map_err)?;
        Ok(ok_json(res))
    }
}

struct BrowserHoverTool;
#[async_trait]
impl Tool for BrowserHoverTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_hover".into(),
            description: "Hover the pointer over an element by @eN ref or CSS selector.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "target": { "type": "string" },
                    "ref": { "type": "string" },
                    "tab_id": { "type": "integer" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let target = args
            .get("target")
            .or_else(|| args.get("ref"))
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `target` or `ref`".into()))?;
        let res = rt
            .hover(id, target, NavigationActor::Agent)
            .await
            .map_err(map_err)?;
        Ok(ok_json(res))
    }
}

struct BrowserFillTool;
#[async_trait]
impl Tool for BrowserFillTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_fill".into(),
            description: "Fill an input, textarea, or editable element identified by @eN ref or CSS selector.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "target": { "type": "string" },
                    "ref": { "type": "string" },
                    "value": { "type": "string" },
                    "tab_id": { "type": "integer" }
                },
                "required": ["value"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let target = args
            .get("target")
            .or_else(|| args.get("ref"))
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `target` or `ref`".into()))?;
        let value = args
            .get("value")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `value`".into()))?;
        let res = rt
            .fill(id, target, value, NavigationActor::Agent)
            .await
            .map_err(map_err)?;
        Ok(ok_json(res))
    }
}

struct BrowserFillFormTool;
#[async_trait]
impl Tool for BrowserFillFormTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_fill_form".into(),
            description: "Fill multiple form fields in sequence using an array of { target/ref, value } objects.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "fields": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "target": { "type": "string" },
                                "ref": { "type": "string" },
                                "value": { "type": "string" }
                            },
                            "required": ["value"]
                        }
                    },
                    "tab_id": { "type": "integer" }
                },
                "required": ["fields"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let fields = args
            .get("fields")
            .and_then(Value::as_array)
            .ok_or_else(|| ToolError::InvalidArgs("missing `fields` array".into()))?;
        let mut results = Vec::with_capacity(fields.len());
        for f in fields {
            let target = f
                .get("target")
                .or_else(|| f.get("ref"))
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs("field missing `target` or `ref`".into()))?;
            let value = f
                .get("value")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs("field missing `value`".into()))?;
            let r = rt
                .fill(id, target, value, NavigationActor::Agent)
                .await
                .map_err(map_err)?;
            results.push(r);
        }
        Ok(ok_json(json!({ "filled": results.len(), "results": results })))
    }
}

struct BrowserSelectTool;
#[async_trait]
impl Tool for BrowserSelectTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_select".into(),
            description: "Select an option on a <select> element by value or visible label.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "target": { "type": "string" },
                    "ref": { "type": "string" },
                    "value": { "type": "string" },
                    "tab_id": { "type": "integer" }
                },
                "required": ["value"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let target = args
            .get("target")
            .or_else(|| args.get("ref"))
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `target` or `ref`".into()))?;
        let value = str_arg(&args, "value")?;
        let res = rt
            .select_option(id, target, value, NavigationActor::Agent)
            .await
            .map_err(map_err)?;
        Ok(ok_json(res))
    }
}

struct BrowserCheckTool;
#[async_trait]
impl Tool for BrowserCheckTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_check".into(),
            description: "Check or uncheck a checkbox/radio element by @eN ref or selector.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "target": { "type": "string" },
                    "ref": { "type": "string" },
                    "checked": { "type": "boolean" },
                    "tab_id": { "type": "integer" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let target = args
            .get("target")
            .or_else(|| args.get("ref"))
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `target` or `ref`".into()))?;
        let checked = args.get("checked").and_then(Value::as_bool).unwrap_or(true);
        let res = rt
            .set_checked(id, target, checked, NavigationActor::Agent)
            .await
            .map_err(map_err)?;
        Ok(ok_json(res))
    }
}

struct BrowserPressTool;
#[async_trait]
impl Tool for BrowserPressTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_press".into(),
            description: "Press a keyboard key (e.g. 'Enter', 'Tab', 'Escape', 'ArrowDown', or a character).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "key": { "type": "string" },
                    "mods": { "type": "integer", "description": "Bitmask: 1=Shift, 2=Ctrl, 4=Alt, 8=Meta" },
                    "tab_id": { "type": "integer" }
                },
                "required": ["key"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let key = str_arg(&args, "key")?;
        let mods = args.get("mods").and_then(Value::as_u64).unwrap_or(0) as u32;
        let res = rt
            .press_key(id, key, mods, NavigationActor::Agent)
            .await
            .map_err(map_err)?;
        Ok(ok_json(res))
    }
}

struct BrowserScrollTool;
#[async_trait]
impl Tool for BrowserScrollTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_scroll".into(),
            description: "Scroll the browser viewport by (dx, dy) pixels.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "dx": { "type": "number" },
                    "dy": { "type": "number" },
                    "x": { "type": "number" },
                    "y": { "type": "number" },
                    "tab_id": { "type": "integer" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let dx = args.get("dx").and_then(Value::as_f64).unwrap_or(0.0);
        let dy = args.get("dy").and_then(Value::as_f64).unwrap_or(400.0);
        let x = args.get("x").and_then(Value::as_f64);
        let y = args.get("y").and_then(Value::as_f64);
        let res = rt
            .scroll(id, dx, dy, x, y, NavigationActor::Agent)
            .await
            .map_err(map_err)?;
        Ok(ok_json(res))
    }
}

struct BrowserDragTool;
#[async_trait]
impl Tool for BrowserDragTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_drag".into(),
            description: "Drag from one element (@eN ref or selector) to another.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "from": { "type": "string" },
                    "to": { "type": "string" },
                    "tab_id": { "type": "integer" }
                },
                "required": ["from", "to"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let from = str_arg(&args, "from")?;
        let to = str_arg(&args, "to")?;
        let res = rt
            .drag(id, from, to, NavigationActor::Agent)
            .await
            .map_err(map_err)?;
        Ok(ok_json(res))
    }
}

struct BrowserUploadTool;
#[async_trait]
impl Tool for BrowserUploadTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_upload".into(),
            description: "Upload workspace-confined files into a file input element identified by @eN ref.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "target": { "type": "string" },
                    "ref": { "type": "string" },
                    "files": { "type": "array", "items": { "type": "string" } },
                    "tab_id": { "type": "integer" }
                },
                "required": ["files"]
            }),
            requires_approval: true,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let target = args
            .get("target")
            .or_else(|| args.get("ref"))
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `target` or `ref`".into()))?;
        let files: Vec<String> = args
            .get("files")
            .and_then(Value::as_array)
            .ok_or_else(|| ToolError::InvalidArgs("missing `files` array".into()))?
            .iter()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect();
        let roots = vec![ctx.workspace_dir.clone()];
        let res = rt
            .upload_files(id, target, &files, &roots, NavigationActor::Agent)
            .await
            .map_err(map_err)?;
        Ok(ok_json(res))
    }
}

struct BrowserDropFilesTool;
#[async_trait]
impl Tool for BrowserDropFilesTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_drop_files".into(),
            description: "Drop workspace-confined files onto a target element (@eN ref or selector).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "target": { "type": "string" },
                    "ref": { "type": "string" },
                    "files": { "type": "array", "items": { "type": "string" } },
                    "tab_id": { "type": "integer" }
                },
                "required": ["files"]
            }),
            requires_approval: true,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let target = args
            .get("target")
            .or_else(|| args.get("ref"))
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("missing `target` or `ref`".into()))?;
        let files: Vec<String> = args
            .get("files")
            .and_then(Value::as_array)
            .ok_or_else(|| ToolError::InvalidArgs("missing `files` array".into()))?
            .iter()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect();
        let roots = vec![ctx.workspace_dir.clone()];
        let res = rt
            .drop_files(id, target, &files, &roots, NavigationActor::Agent)
            .await
            .map_err(map_err)?;
        Ok(ok_json(res))
    }
}

// ────────────────────────── Control ──────────────────────────

struct BrowserPauseTool;
#[async_trait]
impl Tool for BrowserPauseTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_pause".into(),
            description: "Pause autonomous agent control on a tab so the user can inspect or interact safely.".into(),
            input_schema: json!({ "type": "object", "properties": { "tab_id": { "type": "integer" } } }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let tab = rt.set_control_mode(id, ControlMode::Paused).map_err(map_err)?;
        Ok(ok_json(json!({ "tab": tab })))
    }
}

struct BrowserResumeTool;
#[async_trait]
impl Tool for BrowserResumeTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_resume".into(),
            description: "Resume agent control mode on a browser tab.".into(),
            input_schema: json!({ "type": "object", "properties": { "tab_id": { "type": "integer" } } }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let tab = rt.set_control_mode(id, ControlMode::Agent).map_err(map_err)?;
        Ok(ok_json(json!({ "tab": tab })))
    }
}

struct BrowserHandoffTool;
#[async_trait]
impl Tool for BrowserHandoffTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_handoff".into(),
            description: "Pause automation and ask the user to complete a sensitive step (login, 2FA, CAPTCHA, payment) in the visible browser tab, waiting until they click Continue.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "reason": { "type": "string", "description": "Clear instruction for the user" },
                    "timeout_secs": { "type": "integer", "description": "Max seconds to wait (default 180)" },
                    "tab_id": { "type": "integer" }
                },
                "required": ["reason"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let reason = str_arg(&args, "reason")?;
        let secs = args
            .get("timeout_secs")
            .and_then(Value::as_u64)
            .unwrap_or(180)
            .clamp(5, 600);
        let note = rt
            .request_handoff(id, reason, Duration::from_secs(secs))
            .await
            .map_err(map_err)?;
        Ok(ok_json(json!({ "tab_id": id, "resumed": true, "note": note })))
    }
}

struct BrowserSetViewportTool;
#[async_trait]
impl Tool for BrowserSetViewportTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_set_viewport".into(),
            description: "Resize the browser viewport or apply a responsive device preset (desktop, tablet, mobile).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "preset": { "type": "string", "enum": ["desktop", "tablet", "mobile", "custom"] },
                    "width": { "type": "integer" },
                    "height": { "type": "integer" },
                    "scale": { "type": "number" },
                    "mobile": { "type": "boolean" },
                    "tab_id": { "type": "integer" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        let preset = args.get("preset").and_then(Value::as_str).unwrap_or("custom");
        let (def_w, def_h, def_mobile) = match preset {
            "mobile" => (390, 844, true),
            "tablet" => (768, 1024, true),
            "desktop" => (1280, 800, false),
            _ => (1280, 800, false),
        };
        let cfg = ViewportConfig {
            preset: preset.to_string(),
            width: args.get("width").and_then(Value::as_u64).unwrap_or(def_w) as u32,
            height: args.get("height").and_then(Value::as_u64).unwrap_or(def_h) as u32,
            scale: args.get("scale").and_then(Value::as_f64).unwrap_or(1.0),
            mobile: args.get("mobile").and_then(Value::as_bool).unwrap_or(def_mobile),
        };
        let tab = rt.set_viewport(id, cfg).await.map_err(map_err)?;
        Ok(ok_json(json!({ "tab": tab })))
    }
}

struct BrowserFindTool;
#[async_trait]
impl Tool for BrowserFindTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_find".into(),
            description: "Find text in the active page (or clear search highlights when stop=true).".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "forward": { "type": "boolean" },
                    "match_case": { "type": "boolean" },
                    "find_next": { "type": "boolean" },
                    "stop": { "type": "boolean" },
                    "tab_id": { "type": "integer" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let rt = require_browser(ctx)?;
        let id = rt.resolve_tab_id(tab_id_arg(&args)).map_err(map_err)?;
        if args.get("stop").and_then(Value::as_bool).unwrap_or(false) {
            rt.stop_find(id).await.map_err(map_err)?;
            return Ok(ok_json(json!({ "tab_id": id, "stopped": true })));
        }
        let query = str_arg(&args, "query")?;
        let forward = args.get("forward").and_then(Value::as_bool).unwrap_or(true);
        let match_case = args.get("match_case").and_then(Value::as_bool).unwrap_or(false);
        let find_next = args.get("find_next").and_then(Value::as_bool).unwrap_or(false);
        rt.find(id, query, forward, match_case, find_next)
            .await
            .map_err(map_err)?;
        Ok(ok_json(json!({ "tab_id": id, "query": query })))
    }
}
