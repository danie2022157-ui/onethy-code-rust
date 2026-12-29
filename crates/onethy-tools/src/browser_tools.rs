use crate::{truncate_output, Tool, ToolContext, ToolError, ToolExecutionResult, ToolRegistry};
use async_trait::async_trait;
use onethy_protocol::ToolDefinition;
use serde_json::{json, Value};
use std::sync::Arc;

fn tab_id_arg(args: &Value) -> Option<&str> {
    args.get("tabID")
        .or_else(|| args.get("tab_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn target_arg<'a>(args: &'a Value, keys: &[&str]) -> Result<&'a str, ToolError> {
    for k in keys {
        if let Some(s) = args.get(*k).and_then(Value::as_str) {
            if !s.is_empty() {
                return Ok(s);
            }
        }
    }
    Err(ToolError::InvalidArgs(format!(
        "missing required argument ({})",
        keys.join(" / ")
    )))
}

fn ok_json(val: Value) -> ToolExecutionResult {
    ToolExecutionResult {
        output: truncate_output(serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())),
        is_error: false,
    }
}

fn check_control_mode(mode: &str, mutating: bool) -> Result<(), ToolError> {
    if !mutating {
        return Ok(());
    }
    match mode {
        "paused" => Err(ToolError::Execution(
            "Browser control is paused by the user. Wait for the user to resume AI control before modifying the browser."
                .to_string(),
        )),
        "handoff" => Err(ToolError::Execution(
            "Browser is waiting for manual user handoff (login/CAPTCHA/payment). Wait until the user finishes before acting."
                .to_string(),
        )),
        "readonly" => Err(ToolError::Execution(
            "Browser is in read-only mode. Only inspection tools are allowed until the user switches back to Active mode."
                .to_string(),
        )),
        _ => Ok(()),
    }
}

fn ensure_control_allowed(ctx: &ToolContext, mutating: bool) -> Result<(), ToolError> {
    check_control_mode(&ctx.browser.get_control_mode(), mutating)
}

pub fn register_browser_tools(registry: &mut ToolRegistry) {
    registry.register(Arc::new(BrowserNavigateTool));
    registry.register(Arc::new(BrowserNavigateBackTool));
    registry.register(Arc::new(BrowserTabsTool));
    registry.register(Arc::new(BrowserSnapshotTool));
    registry.register(Arc::new(BrowserTakeScreenshotTool));
    registry.register(Arc::new(BrowserScreenshotAliasTool));
    registry.register(Arc::new(BrowserPdfSaveTool));
    registry.register(Arc::new(BrowserClickTool));
    registry.register(Arc::new(BrowserHoverTool));
    registry.register(Arc::new(BrowserDragTool));
    registry.register(Arc::new(BrowserTypeTool));
    registry.register(Arc::new(BrowserFillFormTool));
    registry.register(Arc::new(BrowserSelectOptionTool));
    registry.register(Arc::new(BrowserPressKeyTool));
    registry.register(Arc::new(BrowserWaitForTool));
    registry.register(Arc::new(BrowserEvaluateTool));
    registry.register(Arc::new(BrowserConsoleMessagesTool));
    registry.register(Arc::new(BrowserNetworkRequestsTool));
    registry.register(Arc::new(BrowserFileUploadTool));
    registry.register(Arc::new(BrowserHandleDialogTool));
    registry.register(Arc::new(BrowserResizeTool));
    registry.register(Arc::new(BrowserCloseTool));
    registry.register(Arc::new(BrowserHandoffTool));
    registry.register(Arc::new(BrowserFramesTool));
    registry.register(Arc::new(BrowserFindTool));
    registry.register(Arc::new(BrowserCheckTool));
    registry.register(Arc::new(BrowserScrollTool));
    registry.register(Arc::new(BrowserFilesListTool));
    registry.register(Arc::new(BrowserFilesGetTool));
    registry.register(Arc::new(BrowserFilesDropTool));
    registry.register(Arc::new(BrowserNetworkGetTool));
    registry.register(Arc::new(BrowserNetworkMockTool));
    registry.register(Arc::new(BrowserNetworkUnmockTool));
    registry.register(Arc::new(BrowserStorageGetTool));
    registry.register(Arc::new(BrowserStorageSetTool));
    registry.register(Arc::new(BrowserStorageClearTool));
    registry.register(Arc::new(BrowserViewportSetTool));
    registry.register(Arc::new(BrowserViewportResetTool));
    registry.register(Arc::new(BrowserPermissionsSetTool));
    registry.register(Arc::new(BrowserTraceStartTool));
    registry.register(Arc::new(BrowserTraceStopTool));
    registry.register(Arc::new(BrowserTraceAnalyzeTool));
    registry.register(Arc::new(BrowserCpuStartTool));
    registry.register(Arc::new(BrowserCpuStopTool));
    registry.register(Arc::new(BrowserCpuAnalyzeTool));
    registry.register(Arc::new(BrowserHeapSnapshotTool));
    registry.register(Arc::new(BrowserHeapSummaryTool));
    registry.register(Arc::new(BrowserHeapQueryTool));
    registry.register(Arc::new(BrowserHeapObjectTool));
    registry.register(Arc::new(BrowserHeapCompareTool));
    registry.register(Arc::new(BrowserAuditTool));
    // Exact legacy Browser.Operations direct tool names (`packages/plugin-browser`)
    registry.register(Arc::new(BrowserTabsListTool));
    registry.register(Arc::new(BrowserTabsOpenTool));
    registry.register(Arc::new(BrowserTabsFocusTool));
    registry.register(Arc::new(BrowserTabsCloseTool));
    registry.register(Arc::new(BrowserPreviewTool));
    registry.register(Arc::new(BrowserBackTool));
    registry.register(Arc::new(BrowserForwardTool));
    registry.register(Arc::new(BrowserReloadTool));
    registry.register(Arc::new(BrowserStopTool));
    registry.register(Arc::new(BrowserFillTool));
    registry.register(Arc::new(BrowserSelectTool));
    registry.register(Arc::new(BrowserPressTool));
    registry.register(Arc::new(BrowserWaitLegacyTool));
    registry.register(Arc::new(BrowserDialogLegacyTool));
    registry.register(Arc::new(BrowserFilesUploadLegacyTool));
    registry.register(Arc::new(BrowserConsoleLegacyTool));
    registry.register(Arc::new(BrowserNetworkListLegacyTool));
    registry.register(Arc::new(BrowserLighthouseLegacyTool));
    registry.register(Arc::new(BrowserPdfLegacyTool));
    registry.register(Arc::new(BrowserHandoffRequestLegacyTool));
}

struct BrowserNavigateTool;
#[async_trait]
impl Tool for BrowserNavigateTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_navigate".to_string(),
            description: "Navigate to a URL in the active OnethyCode native browser tab (auto-launches Chromium CDP if needed).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "tabID": { "type": "string" },
                    "tab_id": { "type": "string" }
                },
                "required": ["url"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let url = target_arg(&args, &["url"])?;
        let tab = ctx
            .browser
            .navigate(url, tab_id_arg(&args))
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(serde_json::to_value(tab).unwrap_or_default()))
    }
}

struct BrowserNavigateBackTool;
#[async_trait]
impl Tool for BrowserNavigateBackTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_navigate_back".to_string(),
            description: "Go back to the previous page in the active browser tab.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "tabID": { "type": "string" }, "tab_id": { "type": "string" } }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let tab = ctx
            .browser
            .go_back(tab_id_arg(&args))
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(serde_json::to_value(tab).unwrap_or_default()))
    }
}

struct BrowserTabsTool;
#[async_trait]
impl Tool for BrowserTabsTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_tabs".to_string(),
            description: "List, create, select, or close tabs in the unified OnethyCode browser.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "list_native", "new", "new_native", "close", "select"] },
                    "index": { "type": "integer" },
                    "tabID": { "type": "string" },
                    "tab_id": { "type": "string" },
                    "url": { "type": "string" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let action = args.get("action").and_then(Value::as_str).unwrap_or("list");
        match action {
            "list_native" => {
                #[cfg(windows)]
                {
                    let tabs = ctx.browser.native_experimental_tabs().await.map_err(|e| ToolError::Execution(e.to_string()))?;
                    Ok(ok_json(serde_json::to_value(tabs).unwrap_or_default()))
                }
                #[cfg(not(windows))]
                {
                    Err(ToolError::Execution("native browser is unavailable on this platform".to_string()))
                }
            }
            "new_native" => {
                ensure_control_allowed(ctx, true)?;
                #[cfg(windows)]
                {
                    let url = args.get("url").and_then(Value::as_str).unwrap_or("about:blank");
                    let id = ctx.browser.native_experimental_open(url).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                    Ok(ok_json(json!({"id":format!("native-{id}"), "url":onethy_browser::normalize_url(url)})))
                }
                #[cfg(not(windows))]
                {
                    Err(ToolError::Execution("native browser is unavailable on this platform".to_string()))
                }
            }
            "new" => {
                ensure_control_allowed(ctx, true)?;
                let url = args.get("url").and_then(Value::as_str);
                let tab = ctx
                    .browser
                    .new_tab(url)
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ok_json(serde_json::to_value(tab).unwrap_or_default()))
            }
            "select" => {
                ensure_control_allowed(ctx, true)?;
                let id = if let Some(tid) = tab_id_arg(&args) {
                    tid.to_string()
                } else {
                    let tabs = ctx.browser.list_tabs().await.map_err(|e| ToolError::Execution(e.to_string()))?;
                    if let Some(idx) = args.get("index").and_then(Value::as_u64) {
                        tabs.get(idx as usize).map(|t| t.id.clone()).ok_or_else(|| ToolError::Execution("tab index out of range".to_string()))?
                    } else {
                        return Err(ToolError::InvalidArgs("select requires tabID or index".to_string()));
                    }
                };
                let tab = ctx
                    .browser
                    .select_tab(&id)
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ok_json(serde_json::to_value(tab).unwrap_or_default()))
            }
            "close" => {
                ensure_control_allowed(ctx, true)?;
                let id = if let Some(tid) = tab_id_arg(&args) {
                    Some(tid.to_string())
                } else if let Some(index) = args.get("index").and_then(Value::as_u64) {
                    let tabs = ctx.browser.list_tabs().await.map_err(|e| ToolError::Execution(e.to_string()))?;
                    Some(tabs.get(index as usize).ok_or_else(|| ToolError::Execution("tab index out of range".to_string()))?.id.clone())
                } else {
                    None
                };
                let remaining = ctx.browser.close_tab(id.as_deref()).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ok_json(serde_json::to_value(remaining).unwrap_or_default()))
            }
            _ => {
                let tabs = ctx
                    .browser
                    .list_tabs()
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ok_json(serde_json::to_value(tabs).unwrap_or_default()))
            }
        }
    }
}

struct BrowserSnapshotTool;
#[async_trait]
impl Tool for BrowserSnapshotTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_snapshot".to_string(),
            description: "Capture interactive DOM snapshot with fresh element refs (e1, e2...) for the active tab.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tabID": { "type": "string" },
                    "tab_id": { "type": "string" },
                    "depth": { "type": "integer" },
                    "accessibility": { "type": "boolean", "description": "Return the native engine accessibility tree instead of DOM refs" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        if args.get("accessibility").and_then(Value::as_bool) == Some(true) {
            #[cfg(windows)]
            {
                let id = match tab_id_arg(&args) {
                    Some(id) => id.strip_prefix("native-").and_then(|id| id.parse::<u64>().ok())
                        .ok_or_else(|| ToolError::InvalidArgs("invalid native tabID".to_string()))?,
                    None => ctx.browser.native_experimental_active().await
                        .ok_or_else(|| ToolError::Execution("no active native tab".to_string()))?,
                };
                let tree = ctx.browser.native_experimental_cdp(id, "Accessibility.getFullAXTree", json!({}), std::time::Duration::from_secs(10)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                return Ok(ok_json(tree));
            }
            #[cfg(not(windows))]
            {
                return Err(ToolError::Execution("native browser is unavailable on this platform".to_string()));
            }
        }
        let depth = args.get("depth").and_then(Value::as_u64).unwrap_or(10) as u32;
        let snap = ctx
            .browser
            .snapshot_with_depth(tab_id_arg(&args), depth)
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolExecutionResult {
            output: truncate_output(snap),
            is_error: false,
        })
    }
}

struct BrowserTakeScreenshotTool;
#[async_trait]
impl Tool for BrowserTakeScreenshotTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_take_screenshot".to_string(),
            description: "Capture a screenshot of the active native browser tab.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tabID": { "type": "string" },
                    "tab_id": { "type": "string" },
                    "fullPage": { "type": "boolean" },
                    "includeImage": { "type": "boolean", "description": "Attach PNG image data for vision-capable models." }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let full_page = args.get("fullPage").and_then(Value::as_bool).unwrap_or(false);
        let path = ctx
            .browser
            .screenshot_with_options(tab_id_arg(&args), full_page)
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolExecutionResult {
            output: format!("Screenshot saved to {}", path.display()),
            is_error: false,
        })
    }
}

struct BrowserScreenshotAliasTool;
#[async_trait]
impl Tool for BrowserScreenshotAliasTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_screenshot".to_string(),
            description: "Capture a PNG screenshot of the active CDP browser tab (alias of browser_take_screenshot).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tab_id": { "type": "string" },
                    "tabID": { "type": "string" },
                    "fullPage": { "type": "boolean" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let full_page = args.get("fullPage").and_then(Value::as_bool).unwrap_or(false);
        let path = ctx
            .browser
            .screenshot_with_options(tab_id_arg(&args), full_page)
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolExecutionResult {
            output: format!("Screenshot saved to {}", path.display()),
            is_error: false,
        })
    }
}

struct BrowserPdfSaveTool;
#[async_trait]
impl Tool for BrowserPdfSaveTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_pdf_save".to_string(),
            description: "Render the active browser page as a PDF artifact.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tabID": { "type": "string" },
                    "landscape": { "type": "boolean" },
                    "printBackground": { "type": "boolean" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let landscape = args.get("landscape").and_then(Value::as_bool).unwrap_or(false);
        let print_bg = args.get("printBackground").and_then(Value::as_bool).unwrap_or(true);
        let path = ctx
            .browser
            .pdf_save(tab_id_arg(&args), landscape, print_bg)
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolExecutionResult {
            output: format!("PDF saved to {}", path.display()),
            is_error: false,
        })
    }
}

struct BrowserClickTool;
#[async_trait]
impl Tool for BrowserClickTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_click".to_string(),
            description: "Click or double-click an element ref (e.g. e1) or CSS selector in the active tab.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": "string" },
                    "selector": { "type": "string" },
                    "element": { "type": "string" },
                    "doubleClick": { "type": "boolean" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "tabID": { "type": "string" },
                    "tab_id": { "type": "string" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let target = target_arg(&args, &["ref", "selector"])?;
        let dbl = args.get("doubleClick").and_then(Value::as_bool).unwrap_or(false);
        let btn = args.get("button").and_then(Value::as_str).unwrap_or("left");
        let status = ctx
            .browser
            .click_advanced(target, dbl, btn, tab_id_arg(&args))
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolExecutionResult {
            output: status.clone(),
            is_error: status == "not_found",
        })
    }
}

struct BrowserHoverTool;
#[async_trait]
impl Tool for BrowserHoverTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_hover".to_string(),
            description: "Hover over an element by ref or CSS selector.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "ref": { "type": "string" }, "selector": { "type": "string" }, "tabID": { "type": "string" } }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let target = target_arg(&args, &["ref", "selector"])?;
        let status = ctx
            .browser
            .hover(target, tab_id_arg(&args))
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolExecutionResult {
            output: status.clone(),
            is_error: status == "not_found",
        })
    }
}

struct BrowserDragTool;
#[async_trait]
impl Tool for BrowserDragTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_drag".to_string(),
            description: "Drag and drop between two element refs or selectors.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "startRef": { "type": "string" },
                    "endRef": { "type": "string" },
                    "tabID": { "type": "string" }
                },
                "required": ["startRef", "endRef"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let s = target_arg(&args, &["startRef"])?;
        let e = target_arg(&args, &["endRef"])?;
        let status = ctx
            .browser
            .drag(s, e, tab_id_arg(&args))
            .await
            .map_err(|err| ToolError::Execution(err.to_string()))?;
        Ok(ToolExecutionResult {
            output: status.clone(),
            is_error: status == "not_found",
        })
    }
}

struct BrowserTypeTool;
#[async_trait]
impl Tool for BrowserTypeTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_type".to_string(),
            description: "Type text into an editable element ref or CSS selector, optionally pressing Enter.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": "string" },
                    "selector": { "type": "string" },
                    "text": { "type": "string" },
                    "submit": { "type": "boolean" },
                    "tabID": { "type": "string" },
                    "tab_id": { "type": "string" }
                },
                "required": ["text"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let target = target_arg(&args, &["ref", "selector"])?;
        let text = target_arg(&args, &["text"])?;
        let submit = args.get("submit").and_then(Value::as_bool).unwrap_or(false);
        let status = ctx
            .browser
            .type_advanced(target, text, submit, tab_id_arg(&args))
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolExecutionResult {
            output: status.clone(),
            is_error: status == "not_found",
        })
    }
}

struct BrowserFillFormTool;
#[async_trait]
impl Tool for BrowserFillFormTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_fill_form".to_string(),
            description: "Fill multiple form fields (textbox/checkbox/radio/combobox) in a single call.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "fields": { "type": "array" },
                    "tabID": { "type": "string" }
                },
                "required": ["fields"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let fields = args
            .get("fields")
            .and_then(Value::as_array)
            .ok_or_else(|| ToolError::InvalidArgs("fields array is required".to_string()))?;
        let res = ctx
            .browser
            .fill_form(fields, tab_id_arg(&args))
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(res))
    }
}

struct BrowserSelectOptionTool;
#[async_trait]
impl Tool for BrowserSelectOptionTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_select_option".to_string(),
            description: "Select one or more options in a dropdown/select element.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": "string" },
                    "selector": { "type": "string" },
                    "values": { "type": "array", "items": { "type": "string" } },
                    "tabID": { "type": "string" }
                },
                "required": ["values"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let target = target_arg(&args, &["ref", "selector"])?;
        let values: Vec<String> = args
            .get("values")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let status = ctx
            .browser
            .select_option(target, &values, tab_id_arg(&args))
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolExecutionResult {
            output: status.clone(),
            is_error: status == "not_found",
        })
    }
}

struct BrowserPressKeyTool;
#[async_trait]
impl Tool for BrowserPressKeyTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_press_key".to_string(),
            description: "Press a keyboard key (Enter, Escape, ArrowDown, Tab, etc.) in the active browser tab.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "key": { "type": "string" }, "tabID": { "type": "string" } },
                "required": ["key"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let key = target_arg(&args, &["key"])?;
        ctx.browser
            .press_key(key, tab_id_arg(&args))
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolExecutionResult {
            output: format!("pressed {key}"),
            is_error: false,
        })
    }
}

struct BrowserWaitForTool;
#[async_trait]
impl Tool for BrowserWaitForTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_wait_for".to_string(),
            description: "Wait for text to appear, disappear, or a duration in seconds.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "textGone": { "type": "string" },
                    "time": { "type": "number" },
                    "tabID": { "type": "string" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let text = args.get("text").and_then(Value::as_str);
        let gone = args.get("textGone").and_then(Value::as_str);
        let time = args.get("time").and_then(Value::as_f64).unwrap_or(10.0);
        let res = ctx
            .browser
            .wait_for(text, gone, time, tab_id_arg(&args))
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolExecutionResult {
            output: res,
            is_error: false,
        })
    }
}

struct BrowserEvaluateTool;
#[async_trait]
impl Tool for BrowserEvaluateTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_evaluate".to_string(),
            description: "Evaluate JavaScript in the active browser tab (optionally against an element ref).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "function": { "type": "string" },
                    "expression": { "type": "string" },
                    "ref": { "type": "string" },
                    "tabID": { "type": "string" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let expr = target_arg(&args, &["function", "expression", "script"])?;
        let r = args.get("ref").and_then(Value::as_str);
        let val = ctx
            .browser
            .evaluate_on_ref(expr, r, tab_id_arg(&args))
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(val))
    }
}

struct BrowserConsoleMessagesTool;
#[async_trait]
impl Tool for BrowserConsoleMessagesTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_console_messages".to_string(),
            description: "Return recent console logs and errors captured on the active tab.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "onlyErrors": { "type": "boolean" }, "tabID": { "type": "string" } }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let only_errors = args.get("onlyErrors").and_then(Value::as_bool).unwrap_or(false);
        let items = ctx
            .browser
            .console_messages(tab_id_arg(&args), only_errors)
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!(items)))
    }
}

struct BrowserNetworkRequestsTool;
#[async_trait]
impl Tool for BrowserNetworkRequestsTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_network_requests".to_string(),
            description: "Return recent HTTP/fetch network requests captured on the active tab.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "urlContains": { "type": "string" }, "tabID": { "type": "string" } }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let filter = args.get("urlContains").and_then(Value::as_str);
        let items = ctx
            .browser
            .network_requests(tab_id_arg(&args), filter)
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!(items)))
    }
}

struct BrowserFileUploadTool;
#[async_trait]
impl Tool for BrowserFileUploadTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_file_upload".to_string(),
            description: "Upload local files into a file input element by ref or selector.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": "string" },
                    "selector": { "type": "string" },
                    "paths": { "type": "array", "items": { "type": "string" } },
                    "tabID": { "type": "string" }
                },
                "required": ["paths"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let target = target_arg(&args, &["ref", "selector"])?;
        let paths: Vec<String> = args
            .get("paths")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let status = ctx
            .browser
            .file_upload(target, &paths, tab_id_arg(&args))
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolExecutionResult {
            output: status.clone(),
            is_error: status == "not_found",
        })
    }
}

struct BrowserHandleDialogTool;
#[async_trait]
impl Tool for BrowserHandleDialogTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_handle_dialog".to_string(),
            description: "Accept or dismiss a JavaScript alert/confirm/prompt dialog.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "accept": { "type": "boolean" },
                    "promptText": { "type": "string" },
                    "tabID": { "type": "string" }
                },
                "required": ["accept"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let accept = args.get("accept").and_then(Value::as_bool).unwrap_or(true);
        let prompt_text = args.get("promptText").and_then(Value::as_str);
        ctx.browser
            .handle_dialog(accept, prompt_text, tab_id_arg(&args))
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ToolExecutionResult {
            output: if accept { "accepted" } else { "dismissed" }.to_string(),
            is_error: false,
        })
    }
}

struct BrowserResizeTool;
#[async_trait]
impl Tool for BrowserResizeTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_resize".to_string(),
            description: "Resize the browser viewport (desktop/tablet/mobile responsive preview).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "width": { "type": "integer" },
                    "height": { "type": "integer" },
                    "mobile": { "type": "boolean" },
                    "tabID": { "type": "string" }
                },
                "required": ["width", "height"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let w = args.get("width").and_then(Value::as_u64).unwrap_or(1280) as u32;
        let h = args.get("height").and_then(Value::as_u64).unwrap_or(800) as u32;
        let mobile = args.get("mobile").and_then(Value::as_bool).unwrap_or(false);
        ctx.browser
            .set_viewport(w, h, mobile, tab_id_arg(&args))
            .await
            .map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "width": w, "height": h, "mobile": mobile })))
    }
}

struct BrowserCloseTool;
#[async_trait]
impl Tool for BrowserCloseTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_close".to_string(),
            description: "Close a specific tab (if tabID given) or close the native browser.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "tabID": { "type": "string" }, "tab_id": { "type": "string" } }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        if let Some(tid) = tab_id_arg(&args) {
            let remaining = ctx
                .browser
                .close_tab(Some(tid))
                .await
                .map_err(|e| ToolError::Execution(e.to_string()))?;
            return Ok(ok_json(serde_json::to_value(remaining).unwrap_or_default()));
        }
        ctx.browser.close_browser().await;
        Ok(ToolExecutionResult {
            output: "browser closed".to_string(),
            is_error: false,
        })
    }
}

struct BrowserHandoffTool;
#[async_trait]
impl Tool for BrowserHandoffTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_request_human_handoff".to_string(),
            description: "Pause browser automation and ask the user to complete login, CAPTCHA, or payment in the native browser panel.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "reason": { "type": "string", "enum": ["login", "captcha", "payment", "manual"] },
                    "message": { "type": "string" },
                    "tabID": { "type": "string" }
                },
                "required": ["reason", "message"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let reason = target_arg(&args, &["reason"])?;
        let message = target_arg(&args, &["message"])?;
        let val = ctx.browser.request_handoff(reason, message, tab_id_arg(&args));
        Ok(ok_json(val))
    }
}

struct BrowserFramesTool;
#[async_trait]
impl Tool for BrowserFramesTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_frames".to_string(),
            description: "List this tab's frames, including cross-origin iframes.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "tabID": { "type": "string" } }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        let frames = ctx.browser.list_frames(tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "frames": frames })))
    }
}

struct BrowserFindTool;
#[async_trait]
impl Tool for BrowserFindTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_find".to_string(),
            description: "Find literal case-insensitive text in a fresh accessibility snapshot and return matching element refs.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "text": { "type": "string" }, "query": { "type": "string" }, "tabID": { "type": "string" } }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        let q = args.get("text").or_else(|| args.get("query")).and_then(Value::as_str).unwrap_or("");
        let res = ctx.browser.find_refs(q, tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(res))
    }
}

struct BrowserCheckTool;
#[async_trait]
impl Tool for BrowserCheckTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_check".to_string(),
            description: "Set a checkbox or radio button to an explicit checked state.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": "string" },
                    "selector": { "type": "string" },
                    "checked": { "type": "boolean" },
                    "tabID": { "type": "string" }
                },
                "required": ["checked"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let target = target_arg(&args, &["ref", "selector"])?;
        let checked = args.get("checked").and_then(Value::as_bool).unwrap_or(true);
        let status = ctx.browser.check_element(target, checked, tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "status": status })))
    }
}

struct BrowserScrollTool;
#[async_trait]
impl Tool for BrowserScrollTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_scroll".to_string(),
            description: "Scroll the active tab by CSS pixels (deltaX, deltaY).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "deltaX": { "type": "number" },
                    "deltaY": { "type": "number" },
                    "tabID": { "type": "string" }
                },
                "required": ["deltaY"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let dx = args.get("deltaX").and_then(Value::as_f64).unwrap_or(0.0);
        let dy = args.get("deltaY").and_then(Value::as_f64).unwrap_or(0.0);
        let dir = if dy < 0.0 { "up" } else { "down" };
        let _ = ctx.browser.scroll(dir, dy.abs() as i32, tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        if dx.abs() > 0.1 {
            let _ = ctx.browser.evaluate(&format!("window.scrollBy({dx}, 0); true"), tab_id_arg(&args)).await;
        }
        Ok(ok_json(json!({ "deltaX": dx, "deltaY": dy })))
    }
}

struct BrowserFilesListTool;
#[async_trait]
impl Tool for BrowserFilesListTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_files_list".to_string(),
            description: "List screenshots, PDFs, traces, CPU profiles, heap snapshots, and audit artifacts captured by the browser.".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        }
    }
    async fn execute(&self, _args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        Ok(ok_json(json!({ "files": ctx.browser.files_list() })))
    }
}

struct BrowserFilesGetTool;
#[async_trait]
impl Tool for BrowserFilesGetTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_files_get".to_string(),
            description: "Get metadata and server-local path for a browser capture artifact by fileID.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "fileID": { "type": "string" } },
                "required": ["fileID"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        let id = target_arg(&args, &["fileID", "file_id", "id"])?;
        let item = ctx.browser.files_get(id).map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(item))
    }
}

struct BrowserFilesDropTool;
#[async_trait]
impl Tool for BrowserFilesDropTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_files_drop".to_string(),
            description: "Drop server-local files onto an element ref or CSS selector (max 5 MiB total).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": "string" },
                    "selector": { "type": "string" },
                    "paths": { "type": "array", "items": { "type": "string" } },
                    "tabID": { "type": "string" }
                },
                "required": ["paths"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let target = args.get("ref").or_else(|| args.get("selector")).and_then(Value::as_str).unwrap_or("body");
        let paths: Vec<String> = args.get("paths").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        let res = ctx.browser.files_drop(target, &paths, tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(res))
    }
}

struct BrowserNetworkGetTool;
#[async_trait]
impl Tool for BrowserNetworkGetTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_network_get".to_string(),
            description: "Inspect headers and captured request/response body for one network request ID.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "id": { "type": "string" }, "tabID": { "type": "string" } },
                "required": ["id"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        let id = target_arg(&args, &["id"])?;
        let res = ctx.browser.network_detail(id, tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(res))
    }
}

struct BrowserNetworkMockTool;
#[async_trait]
impl Tool for BrowserNetworkMockTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_network_mock".to_string(),
            description: "Intercept matching fetch requests and return a synthetic HTTP response.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "urlPattern": { "type": "string" },
                    "status": { "type": "integer" },
                    "contentType": { "type": "string" },
                    "body": { "type": "string" },
                    "tabID": { "type": "string" }
                },
                "required": ["urlPattern", "status"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let pattern = target_arg(&args, &["urlPattern"])?;
        let status = args.get("status").and_then(Value::as_u64).unwrap_or(200) as u16;
        let ct = args.get("contentType").and_then(Value::as_str).unwrap_or("application/json");
        let body = args.get("body").and_then(Value::as_str).unwrap_or("{}");
        let mocks = ctx.browser.add_mock(pattern, status, ct, body, tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "mocks": mocks })))
    }
}

struct BrowserNetworkUnmockTool;
#[async_trait]
impl Tool for BrowserNetworkUnmockTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_network_unmock".to_string(),
            description: "Remove one network mock by mockID or clear all active mocks.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "mockID": { "type": "string" }, "tabID": { "type": "string" } }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let mock_id = args.get("mockID").or_else(|| args.get("id")).and_then(Value::as_str);
        let cleared = ctx.browser.remove_mock(mock_id, tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "cleared": cleared })))
    }
}

struct BrowserStorageGetTool;
#[async_trait]
impl Tool for BrowserStorageGetTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_storage_get".to_string(),
            description: "Read cookies, localStorage, or sessionStorage entries for the current tab origin.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["cookies", "localStorage", "sessionStorage"] },
                    "tabID": { "type": "string" }
                },
                "required": ["kind"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        let kind = target_arg(&args, &["kind"])?;
        let items = ctx.browser.storage_get_kind(kind, tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "kind": kind, "items": items })))
    }
}

struct BrowserStorageSetTool;
#[async_trait]
impl Tool for BrowserStorageSetTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_storage_set".to_string(),
            description: "Set a cookie, localStorage, or sessionStorage entry on the current origin.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["cookies", "localStorage", "sessionStorage"] },
                    "name": { "type": "string" },
                    "value": { "type": "string" },
                    "domain": { "type": "string" },
                    "path": { "type": "string" },
                    "tabID": { "type": "string" }
                },
                "required": ["kind", "name", "value"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let kind = target_arg(&args, &["kind"])?;
        let name = target_arg(&args, &["name"])?;
        let value = args.get("value").and_then(Value::as_str).unwrap_or("");
        ctx.browser.storage_set(kind, name, value, args.get("domain").and_then(Value::as_str), args.get("path").and_then(Value::as_str), tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "ok": true })))
    }
}

struct BrowserStorageClearTool;
#[async_trait]
impl Tool for BrowserStorageClearTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_storage_clear".to_string(),
            description: "Clear cookies, localStorage, sessionStorage, or all origin storage.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["cookies", "localStorage", "sessionStorage", "all"] },
                    "tabID": { "type": "string" }
                },
                "required": ["kind"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let kind = target_arg(&args, &["kind"])?;
        ctx.browser.storage_clear_kind(kind, tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "ok": true })))
    }
}

struct BrowserViewportSetTool;
#[async_trait]
impl Tool for BrowserViewportSetTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_viewport_set".to_string(),
            description: "Emulate viewport dimensions, device scale factor, mobile touch, and color scheme.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "width": { "type": "integer" },
                    "height": { "type": "integer" },
                    "deviceScaleFactor": { "type": "number" },
                    "mobile": { "type": "boolean" },
                    "colorScheme": { "type": "string", "enum": ["light", "dark", "auto"] },
                    "tabID": { "type": "string" }
                },
                "required": ["width", "height"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let w = args.get("width").and_then(Value::as_u64).unwrap_or(1280) as u32;
        let h = args.get("height").and_then(Value::as_u64).unwrap_or(800) as u32;
        let mobile = args.get("mobile").and_then(Value::as_bool).unwrap_or(false);
        let dpr = args.get("deviceScaleFactor").and_then(Value::as_f64).unwrap_or(1.0);
        ctx.browser.set_viewport_with_dpr(w, h, mobile, Some(dpr), tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        if let Some(scheme) = args.get("colorScheme").and_then(Value::as_str) {
            let _ = ctx.browser.set_color_scheme(scheme, tab_id_arg(&args)).await;
        }
        Ok(ok_json(json!({ "width": w, "height": h, "dpr": dpr, "mobile": mobile })))
    }
}

struct BrowserViewportResetTool;
#[async_trait]
impl Tool for BrowserViewportResetTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_viewport_reset".to_string(),
            description: "Reset viewport and device emulation back to default size.".to_string(),
            input_schema: json!({ "type": "object", "properties": { "tabID": { "type": "string" } } }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        ctx.browser.clear_viewport_override(tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "ok": true })))
    }
}

struct BrowserPermissionsSetTool;
#[async_trait]
impl Tool for BrowserPermissionsSetTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_permissions_set".to_string(),
            description: "Grant or revoke a browser permission (notifications, geolocation, clipboard-read, etc.) for an origin.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "origin": { "type": "string" },
                    "permission": { "type": "string" },
                    "grant": { "type": "boolean" },
                    "tabID": { "type": "string" }
                },
                "required": ["origin", "permission", "grant"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let origin = target_arg(&args, &["origin"])?;
        let perm = target_arg(&args, &["permission"])?;
        let grant = args.get("grant").and_then(Value::as_bool).unwrap_or(true);
        ctx.browser.permissions_set(origin, perm, grant, tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "ok": true })))
    }
}

struct BrowserTraceStartTool;
#[async_trait]
impl Tool for BrowserTraceStartTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_trace_start".to_string(),
            description: "Start a Chromium performance trace on the active tab (1–30s).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "durationMs": { "type": "integer" }, "tabID": { "type": "string" } }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        let res = ctx.browser.trace_start(args.get("durationMs").and_then(Value::as_u64), tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(res))
    }
}

struct BrowserTraceStopTool;
#[async_trait]
impl Tool for BrowserTraceStopTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_trace_stop".to_string(),
            description: "Stop the active performance trace and return its saved fileID.".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        }
    }
    async fn execute(&self, _args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        let res = ctx.browser.trace_stop().await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(res))
    }
}

struct BrowserTraceAnalyzeTool;
#[async_trait]
impl Tool for BrowserTraceAnalyzeTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_trace_analyze".to_string(),
            description: "Analyze a saved trace fileID: long tasks, scripting/rendering/painting time, and insights.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "fileID": { "type": "string" }, "limit": { "type": "integer" } },
                "required": ["fileID"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        let id = target_arg(&args, &["fileID", "file_id"])?;
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(25) as usize;
        let res = ctx.browser.trace_analyze(id, limit).map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(res))
    }
}

struct BrowserCpuStartTool;
#[async_trait]
impl Tool for BrowserCpuStartTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_cpu_start".to_string(),
            description: "Start JavaScript CPU profiling on the active tab (max 30s).".to_string(),
            input_schema: json!({ "type": "object", "properties": { "tabID": { "type": "string" } } }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        let res = ctx.browser.cpu_start(tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(res))
    }
}

struct BrowserCpuStopTool;
#[async_trait]
impl Tool for BrowserCpuStopTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_cpu_stop".to_string(),
            description: "Stop CPU profiling and return the saved .cpuprofile fileID.".to_string(),
            input_schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        }
    }
    async fn execute(&self, _args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        let res = ctx.browser.cpu_stop().await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(res))
    }
}

struct BrowserCpuAnalyzeTool;
#[async_trait]
impl Tool for BrowserCpuAnalyzeTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_cpu_analyze".to_string(),
            description: "Analyze a saved .cpuprofile artifact and list sampled hot functions.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "fileID": { "type": "string" }, "limit": { "type": "integer" } },
                "required": ["fileID"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        let id = target_arg(&args, &["fileID", "file_id"])?;
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(25) as usize;
        let res = ctx.browser.cpu_analyze(id, limit).map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(res))
    }
}

struct BrowserHeapSnapshotTool;
#[async_trait]
impl Tool for BrowserHeapSnapshotTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_heap_snapshot".to_string(),
            description: "Capture a V8 heap snapshot for the active tab and return its fileID.".to_string(),
            input_schema: json!({ "type": "object", "properties": { "tabID": { "type": "string" } } }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        let art = ctx.browser.heap_snapshot(tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(serde_json::to_value(art).unwrap_or(Value::Null)))
    }
}

struct BrowserHeapSummaryTool;
#[async_trait]
impl Tool for BrowserHeapSummaryTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_heap_summary".to_string(),
            description: "Summarize a saved heap snapshot by constructor/class and shallow bytes.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "fileID": { "type": "string" }, "limit": { "type": "integer" } },
                "required": ["fileID"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        let id = target_arg(&args, &["fileID", "file_id"])?;
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(30) as usize;
        let res = ctx.browser.heap_summary(id, limit).map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(res))
    }
}

struct BrowserHeapQueryTool;
#[async_trait]
impl Tool for BrowserHeapQueryTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_heap_query".to_string(),
            description: "Search heap snapshot nodes by name substring ordered by shallow bytes.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "fileID": { "type": "string" }, "name": { "type": "string" }, "limit": { "type": "integer" } },
                "required": ["fileID"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        let id = target_arg(&args, &["fileID", "file_id"])?;
        let name = args.get("name").and_then(Value::as_str).unwrap_or("");
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(30) as usize;
        let res = ctx.browser.heap_query(id, name, limit).map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(res))
    }
}

struct BrowserHeapObjectTool;
#[async_trait]
impl Tool for BrowserHeapObjectTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_heap_object".to_string(),
            description: "Inspect one object ID in a heap snapshot including outgoing references and retainers.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "fileID": { "type": "string" }, "id": { "type": "integer" }, "limit": { "type": "integer" } },
                "required": ["fileID", "id"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        let file_id = target_arg(&args, &["fileID", "file_id"])?;
        let id = args.get("id").and_then(Value::as_u64).unwrap_or(0);
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(30) as usize;
        let res = ctx.browser.heap_object(file_id, id, limit).map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(res))
    }
}

struct BrowserHeapCompareTool;
#[async_trait]
impl Tool for BrowserHeapCompareTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_heap_compare".to_string(),
            description: "Compare two heap snapshots by class count and shallow byte deltas.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "before": { "type": "string" }, "after": { "type": "string" }, "limit": { "type": "integer" } },
                "required": ["before", "after"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        let before = target_arg(&args, &["before"])?;
        let after = target_arg(&args, &["after"])?;
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(30) as usize;
        let res = ctx.browser.heap_compare(before, after, limit).map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(res))
    }
}

struct BrowserAuditTool;
#[async_trait]
impl Tool for BrowserAuditTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_audit".to_string(),
            description: "Run an accessibility, SEO, and best-practices audit on the current tab and save its JSON report.".to_string(),
            input_schema: json!({ "type": "object", "properties": { "tabID": { "type": "string" } } }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, false)?;
        let res = ctx.browser.audit_page(tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(res))
    }
}

// ---------------------------------------------------------------------------
// Legacy `packages/plugin-browser` exact Browser.Operations tool surface
// ---------------------------------------------------------------------------

struct BrowserTabsListTool;
#[async_trait]
impl Tool for BrowserTabsListTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_tabs_list".to_string(),
            description: "List this session's browser tabs and the focused tab. Use returned IDs for all page operations.".to_string(),
            input_schema: json!({ "type": "object", "properties": { "native": { "type": "boolean", "description": "List experimental native engine tabs" } } }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        if args.get("native").and_then(Value::as_bool) == Some(true) {
            #[cfg(windows)]
            {
                let tabs = ctx.browser.native_experimental_tabs().await.map_err(|e| ToolError::Execution(e.to_string()))?;
                return Ok(ok_json(json!({"tabs":tabs, "focusedTabID":ctx.browser.native_experimental_active().await.map(|id| format!("native-{id}"))})));
            }
            #[cfg(not(windows))]
            return Err(ToolError::Execution("native browser is unavailable on this platform".to_string()));
        }
        let tabs = ctx.browser.list_tabs().await.map_err(|e| ToolError::Execution(e.to_string()))?;
        #[cfg(windows)]
        let focused = if std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            ctx.browser.native_experimental_active().await.map(|id| format!("native-{id}"))
        } else { ctx.browser.active_tab_id() };
        #[cfg(not(windows))]
        let focused = ctx.browser.active_tab_id();
        Ok(ok_json(json!({
            "tabs": tabs,
            "focusedTabID": focused,
        })))
    }
}

struct BrowserTabsOpenTool;
#[async_trait]
impl Tool for BrowserTabsOpenTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_tabs_open".to_string(),
            description: "Open a browser tab, show it in the Review pane, and select it. Defaults to about:blank.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "url": { "type": "string" },
                    "focus": { "type": "boolean" },
                    "native": { "type": "boolean", "description": "Use the experimental native engine" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let url = args.get("url").and_then(Value::as_str);
        if args.get("native").and_then(Value::as_bool) == Some(true)
            || (cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            #[cfg(windows)]
            {
                let url = url.unwrap_or("about:blank");
                let focused = args.get("focus").and_then(Value::as_bool).unwrap_or(true);
                let id = ctx.browser.native_experimental_open_with_focus(url, focused).await.map_err(|e| ToolError::Execution(e.to_string()))?;
                return Ok(ok_json(json!({"id":format!("native-{id}"),"url":onethy_browser::normalize_url(url)})));
            }
            #[cfg(not(windows))]
            return Err(ToolError::Execution("native browser is unavailable on this platform".to_string()));
        }
        let tab = ctx.browser.new_tab(url).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!(tab)))
    }
}

struct BrowserTabsFocusTool;
#[async_trait]
impl Tool for BrowserTabsFocusTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_tabs_focus".to_string(),
            description: "Select and focus a browser tab by tabID.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "tabID": { "type": "string" } },
                "required": ["tabID"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let id = target_arg(&args, &["tabID", "tab_id", "id"])?;
        let tab = ctx.browser.select_tab(id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!(tab)))
    }
}

struct BrowserTabsCloseTool;
#[async_trait]
impl Tool for BrowserTabsCloseTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_tabs_close".to_string(),
            description: "Close only this browser tab and release its browser resources.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "tabID": { "type": "string" } },
                "required": ["tabID"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let tab_id = tab_id_arg(&args);
        let tabs = ctx.browser.close_tab(tab_id).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        #[cfg(windows)]
        let focused = if tab_id.is_some_and(|id| id.starts_with("native-"))
            || (tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            ctx.browser.native_experimental_active().await.map(|id| format!("native-{id}"))
        } else {
            ctx.browser.active_tab_id()
        };
        #[cfg(not(windows))]
        let focused = ctx.browser.active_tab_id();
        Ok(ok_json(json!({
            "tabs": tabs,
            "focusedTabID": focused,
        })))
    }
}

struct BrowserPreviewTool;
#[async_trait]
impl Tool for BrowserPreviewTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_preview".to_string(),
            description: "Show a local workspace file (HTML, image, SVG, Markdown, Mermaid, CSV, PDF, or code) to the user in the Review/Browser preview pane.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let raw_path = target_arg(&args, &["path", "filePath"])?;
        let full = if std::path::Path::new(raw_path).is_absolute() {
            std::path::PathBuf::from(raw_path)
        } else {
            ctx.workspace_dir.join(raw_path)
        };
        if !full.exists() {
            return Err(ToolError::Execution(format!("File not found: {}", full.display())));
        }
        ctx.browser.add_allowed_file_root(ctx.workspace_dir.clone());
        let base_url = std::env::var("ONETHY_CODEMODE_URL").unwrap_or_else(|_| "http://127.0.0.1:4097".to_string());
        let preview_url = format!(
            "{}/api/experimental/preview?path={}",
            base_url.trim_end_matches('/'),
            urlencoding_simple(&full.to_string_lossy())
        );
        let _ = ctx.browser.navigate_fast(&preview_url, None).await;
        Ok(ok_json(json!({
            "path": full.to_string_lossy(),
            "previewUrl": preview_url,
        })))
    }
}

fn urlencoding_simple(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

struct BrowserBackTool;
#[async_trait]
impl Tool for BrowserBackTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_back".to_string(),
            description: "Go back in this browser tab's history.".to_string(),
            input_schema: json!({ "type": "object", "properties": { "tabID": { "type": "string" } } }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let tab = ctx.browser.go_back(tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!(tab)))
    }
}

struct BrowserForwardTool;
#[async_trait]
impl Tool for BrowserForwardTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_forward".to_string(),
            description: "Go forward in this browser tab's history.".to_string(),
            input_schema: json!({ "type": "object", "properties": { "tabID": { "type": "string" } } }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let tab = ctx.browser.go_forward(tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!(tab)))
    }
}

struct BrowserReloadTool;
#[async_trait]
impl Tool for BrowserReloadTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_reload".to_string(),
            description: "Reload this browser tab.".to_string(),
            input_schema: json!({ "type": "object", "properties": { "tabID": { "type": "string" } } }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let tab = ctx.browser.reload(tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!(tab)))
    }
}

struct BrowserStopTool;
#[async_trait]
impl Tool for BrowserStopTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_stop".to_string(),
            description: "Stop loading this browser tab.".to_string(),
            input_schema: json!({ "type": "object", "properties": { "tabID": { "type": "string" } } }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ctx.browser.stop(tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "stopped": true })))
    }
}

struct BrowserFillTool;
#[async_trait]
impl Tool for BrowserFillTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_fill".to_string(),
            description: "Replace editable element text using a ref (`e1`) or CSS selector.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tabID": { "type": "string" },
                    "ref": { "type": "string" },
                    "text": { "type": "string" },
                    "submit": { "type": "boolean" }
                },
                "required": ["ref", "text"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let target = target_arg(&args, &["ref", "selector", "target"])?;
        let text = args.get("text").or_else(|| args.get("value")).and_then(Value::as_str).unwrap_or("");
        let submit = args.get("submit").and_then(Value::as_bool).unwrap_or(false);
        let status = ctx.browser.type_advanced(target, text, submit, tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "status": status, "ref": target })))
    }
}

struct BrowserSelectTool;
#[async_trait]
impl Tool for BrowserSelectTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_select".to_string(),
            description: "Select HTML dropdown options by their values using a ref (`e1`) or CSS selector.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tabID": { "type": "string" },
                    "ref": { "type": "string" },
                    "values": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["ref", "values"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let target = target_arg(&args, &["ref", "selector"])?;
        let vals: Vec<String> = args
            .get("values")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(ToString::to_string).collect())
            .unwrap_or_default();
        let status = ctx.browser.select_option(target, &vals, tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "status": status })))
    }
}

struct BrowserPressTool;
#[async_trait]
impl Tool for BrowserPressTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_press".to_string(),
            description: "Press a named key in this browser tab (e.g. Enter, Escape, ArrowDown, Tab).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": { "tabID": { "type": "string" }, "key": { "type": "string" } },
                "required": ["key"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let key = target_arg(&args, &["key"])?;
        ctx.browser.press_key(key, tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "pressed": key })))
    }
}

struct BrowserWaitLegacyTool;
#[async_trait]
impl Tool for BrowserWaitLegacyTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_wait".to_string(),
            description: "Wait for document loading or literal text to appear/disappear in this tab.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tabID": { "type": "string" },
                    "condition": { "type": "string", "enum": ["load", "text", "textGone"] },
                    "text": { "type": "string" },
                    "timeoutMs": { "type": "integer" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let cond = args.get("condition").and_then(Value::as_str).unwrap_or("load");
        let txt = args.get("text").and_then(Value::as_str);
        let secs = args.get("timeoutMs").and_then(Value::as_u64).map(|ms| ms as f64 / 1000.0).unwrap_or(5.0);
        let (wait_txt, gone_txt) = match cond {
            "text" => (txt, None),
            "textGone" => (None, txt),
            _ => (None, None),
        };
        let res = ctx.browser.wait_for(wait_txt, gone_txt, secs, tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "status": res })))
    }
}

struct BrowserDialogLegacyTool;
#[async_trait]
impl Tool for BrowserDialogLegacyTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_dialog".to_string(),
            description: "Accept or dismiss an alert/confirm/prompt dialog in this tab.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tabID": { "type": "string" },
                    "action": { "type": "string", "enum": ["get", "accept", "dismiss"] },
                    "promptText": { "type": "string" }
                },
                "required": ["action"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let action = args.get("action").and_then(Value::as_str).unwrap_or("get");
        if action == "get" {
            return Ok(ok_json(json!({ "dialog": null })));
        }
        ensure_control_allowed(ctx, true)?;
        let prompt_text = args.get("promptText").and_then(Value::as_str);
        ctx.browser.handle_dialog(action == "accept", prompt_text, tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "handled": action })))
    }
}

struct BrowserFilesUploadLegacyTool;
#[async_trait]
impl Tool for BrowserFilesUploadLegacyTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_files_upload".to_string(),
            description: "Upload workspace files to a file input element in this tab.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tabID": { "type": "string" },
                    "ref": { "type": "string" },
                    "paths": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["ref", "paths"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        ensure_control_allowed(ctx, true)?;
        let target = target_arg(&args, &["ref", "selector"])?;
        let paths: Vec<String> = args
            .get("paths")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|p| {
                        let pb = std::path::PathBuf::from(p);
                        if pb.is_absolute() { p.to_string() } else { ctx.workspace_dir.join(pb).display().to_string() }
                    })
                    .collect()
            })
            .unwrap_or_default();
        let status = ctx.browser.file_upload(target, &paths, tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "status": status })))
    }
}

struct BrowserConsoleLegacyTool;
#[async_trait]
impl Tool for BrowserConsoleLegacyTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_console".to_string(),
            description: "Read console messages and uncaught errors for this tab.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tabID": { "type": "string" },
                    "level": { "type": "string", "enum": ["debug", "info", "warning", "error"] },
                    "limit": { "type": "integer" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let only_errors = args.get("level").and_then(Value::as_str) == Some("error");
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize;
        let mut msgs = ctx.browser.console_messages(tab_id_arg(&args), only_errors).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        let truncated = msgs.len() > limit;
        msgs.truncate(limit);
        Ok(ok_json(json!({ "messages": msgs, "truncated": truncated, "dropped": 0 })))
    }
}

struct BrowserNetworkListLegacyTool;
#[async_trait]
impl Tool for BrowserNetworkListLegacyTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_network_list".to_string(),
            description: "List captured network requests for this tab.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tabID": { "type": "string" },
                    "urlContains": { "type": "string" },
                    "limit": { "type": "integer" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let filter = args.get("urlContains").and_then(Value::as_str);
        let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize;
        let mut reqs = ctx.browser.network_requests(tab_id_arg(&args), filter).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        let truncated = reqs.len() > limit;
        reqs.truncate(limit);
        Ok(ok_json(json!({ "requests": reqs, "truncated": truncated, "dropped": 0 })))
    }
}

struct BrowserLighthouseLegacyTool;
#[async_trait]
impl Tool for BrowserLighthouseLegacyTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_lighthouse".to_string(),
            description: "Audit the current tab for accessibility, SEO, and best practices (Lighthouse snapshot parity).".to_string(),
            input_schema: json!({ "type": "object", "properties": { "tabID": { "type": "string" } } }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let res = ctx.browser.audit_page(tab_id_arg(&args)).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(res))
    }
}

struct BrowserPdfLegacyTool;
#[async_trait]
impl Tool for BrowserPdfLegacyTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_pdf".to_string(),
            description: "Render the current page to a PDF file and return its server-local path.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tabID": { "type": "string" },
                    "landscape": { "type": "boolean" },
                    "printBackground": { "type": "boolean" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let landscape = args.get("landscape").and_then(Value::as_bool).unwrap_or(false);
        let bg = args.get("printBackground").and_then(Value::as_bool).unwrap_or(true);
        let path = ctx.browser.pdf_save(tab_id_arg(&args), landscape, bg).await.map_err(|e| ToolError::Execution(e.to_string()))?;
        Ok(ok_json(json!({ "path": path.display().to_string() })))
    }
}

struct BrowserHandoffRequestLegacyTool;
#[async_trait]
impl Tool for BrowserHandoffRequestLegacyTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "browser_handoff_request".to_string(),
            description: "Pause AI browser automation and hand control of this tab to the user for login, 2FA, CAPTCHA, payment, or manual steps.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "tabID": { "type": "string" },
                    "reason": { "type": "string", "enum": ["login", "captcha", "payment", "manual"] },
                    "message": { "type": "string" }
                },
                "required": ["reason", "message"]
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let reason = args.get("reason").and_then(Value::as_str).unwrap_or("manual");
        let message = args.get("message").and_then(Value::as_str).unwrap_or("Human input required");
        let ho = ctx.browser.request_handoff(reason, message, tab_id_arg(&args));
        Ok(ok_json(ho))
    }
}

#[cfg(test)]
mod tests {
    use super::check_control_mode;

    #[test]
    fn control_mode_gates_mutating_actions_only() {
        assert!(check_control_mode("idle", true).is_ok());
        assert!(check_control_mode("agent", true).is_ok());
        assert!(check_control_mode("paused", false).is_ok());
        assert!(check_control_mode("readonly", false).is_ok());
        assert!(check_control_mode("handoff", false).is_ok());
        assert!(check_control_mode("paused", true).is_err());
        assert!(check_control_mode("readonly", true).is_err());
        assert!(check_control_mode("handoff", true).is_err());
    }
}
