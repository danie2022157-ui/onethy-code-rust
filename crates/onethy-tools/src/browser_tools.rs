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
                    "action": { "type": "string", "enum": ["list", "new", "close", "select"] },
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
            "new" => {
                let url = args.get("url").and_then(Value::as_str);
                let tab = ctx
                    .browser
                    .new_tab(url)
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ok_json(serde_json::to_value(tab).unwrap_or_default()))
            }
            "select" => {
                let tabs = ctx
                    .browser
                    .list_tabs()
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                let id = if let Some(tid) = tab_id_arg(&args) {
                    tid.to_string()
                } else if let Some(idx) = args.get("index").and_then(Value::as_u64) {
                    tabs.get(idx as usize)
                        .map(|t| t.id.clone())
                        .ok_or_else(|| ToolError::Execution("tab index out of range".to_string()))?
                } else {
                    return Err(ToolError::InvalidArgs("select requires tabID or index".to_string()));
                };
                let tab = ctx
                    .browser
                    .select_tab(&id)
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                Ok(ok_json(serde_json::to_value(tab).unwrap_or_default()))
            }
            "close" => {
                let tabs = ctx
                    .browser
                    .list_tabs()
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
                let id = tab_id_arg(&args)
                    .map(ToString::to_string)
                    .or_else(|| {
                        args.get("index")
                            .and_then(Value::as_u64)
                            .and_then(|i| tabs.get(i as usize).map(|t| t.id.clone()))
                    });
                let remaining = ctx
                    .browser
                    .close_tab(id.as_deref())
                    .await
                    .map_err(|e| ToolError::Execution(e.to_string()))?;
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
                    "depth": { "type": "integer" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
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
                    "fullPage": { "type": "boolean" }
                }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let path = ctx
            .browser
            .screenshot(tab_id_arg(&args))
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
                "properties": { "tab_id": { "type": "string" }, "tabID": { "type": "string" } }
            }),
            requires_approval: false,
        }
    }
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        let path = ctx
            .browser
            .screenshot(tab_id_arg(&args))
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
