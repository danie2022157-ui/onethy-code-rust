use crate::backend::{BrowserBackend, InputEvent};
use crate::events::{ConsoleEntry, ElementBox, NetworkEntry, PickedElement};
use crate::{BrowserError, BrowserResult};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::RwLock;

const MAX_CONSOLE_PER_TAB: usize = 300;
const MAX_NETWORK_PER_TAB: usize = 300;
const MAX_SNAPSHOT_NODES: usize = 250;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ElementRef {
    pub ref_id: String,
    pub generation: u64,
    pub backend_node_id: Option<i64>,
    pub role: String,
    pub name: String,
    pub tag: String,
    pub selector: String,
    pub value: Option<String>,
    pub bbox: ElementBox,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotResult {
    pub tab_id: u64,
    pub generation: u64,
    pub url: String,
    pub title: String,
    pub source: String,
    pub elements: Vec<ElementRef>,
    pub outline: String,
}

#[derive(Default)]
struct TabCdpState {
    domains_enabled: bool,
    refs_generation: u64,
    refs: BTreeMap<String, ElementRef>,
    next_ref_num: u64,
    console: VecDeque<ConsoleEntry>,
    network: VecDeque<NetworkEntry>,
    network_index: BTreeMap<String, usize>,
    inspect_enabled: bool,
}

/// Manages per-tab CDP state: bounded Console/Network ring buffers,
/// generation-scoped `@eN` accessibility refs, Element Picker, and semantic automation helpers.
pub struct CdpMultiplexer {
    tabs: RwLock<BTreeMap<u64, TabCdpState>>,
}

impl Default for CdpMultiplexer {
    fn default() -> Self {
        Self::new()
    }
}

impl CdpMultiplexer {
    pub fn new() -> Self {
        Self {
            tabs: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn remove_tab(&self, tab_id: u64) {
        if let Ok(mut map) = self.tabs.write() {
            map.remove(&tab_id);
        }
    }

    pub fn invalidate_refs(&self, tab_id: u64, new_generation: u64) {
        if let Ok(mut map) = self.tabs.write() {
            let entry = map.entry(tab_id).or_default();
            if entry.refs_generation != new_generation {
                entry.refs.clear();
                entry.refs_generation = new_generation;
            }
        }
    }

    pub async fn ensure_domains(&self, backend: &dyn BrowserBackend, tab_id: u64) {
        let already = self
            .tabs
            .read()
            .ok()
            .and_then(|m| m.get(&tab_id).map(|t| t.domains_enabled))
            .unwrap_or(false);
        if already {
            return;
        }
        for method in [
            "Runtime.enable",
            "Log.enable",
            "Network.enable",
            "DOM.enable",
            "Page.enable",
            "Accessibility.enable",
        ] {
            let _ = backend.execute_cdp(tab_id, method, json!({}), None).await;
        }
        if let Ok(mut map) = self.tabs.write() {
            map.entry(tab_id).or_default().domains_enabled = true;
        }
    }

    /// Processes an incoming CDP event from the backend into the tab's bounded DevTools buffers.
    pub fn ingest_cdp_event(
        &self,
        tab_id: u64,
        method: &str,
        params: &Value,
    ) -> (Option<ConsoleEntry>, Option<NetworkEntry>, Option<i64>) {
        let mut console_out = None;
        let mut network_out = None;
        let mut inspected_backend_id = None;

        let Ok(mut map) = self.tabs.write() else {
            return (None, None, None);
        };
        let state = map.entry(tab_id).or_default();
        let now = chrono::Utc::now().timestamp_millis();

        match method {
            "Runtime.consoleAPICalled" => {
                let level = params["type"].as_str().unwrap_or("log").to_string();
                let args = params["args"].as_array();
                let text = args
                    .map(|arr| {
                        arr.iter()
                            .map(|a| {
                                a.get("value")
                                    .map(|v| {
                                        v.as_str()
                                            .map(ToString::to_string)
                                            .unwrap_or_else(|| v.to_string())
                                    })
                                    .or_else(|| {
                                        a.get("description")
                                            .and_then(Value::as_str)
                                            .map(ToString::to_string)
                                    })
                                    .unwrap_or_else(|| {
                                        a.get("type")
                                            .and_then(Value::as_str)
                                            .unwrap_or("object")
                                            .to_string()
                                    })
                            })
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                let frame = params["stackTrace"]["callFrames"]
                    .as_array()
                    .and_then(|f| f.first());
                let entry = ConsoleEntry {
                    id: format!("con_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]),
                    tab_id,
                    timestamp_ms: now,
                    level,
                    text: truncate_str(&text, 4096),
                    source_url: frame.and_then(|f| f["url"].as_str()).map(ToString::to_string),
                    line: frame
                        .and_then(|f| f["lineNumber"].as_u64())
                        .map(|n| n as u32),
                    column: frame
                        .and_then(|f| f["columnNumber"].as_u64())
                        .map(|n| n as u32),
                };
                push_bounded(&mut state.console, entry.clone(), MAX_CONSOLE_PER_TAB);
                console_out = Some(entry);
            }
            "Log.entryAdded" => {
                let e = &params["entry"];
                let entry = ConsoleEntry {
                    id: format!("log_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]),
                    tab_id,
                    timestamp_ms: now,
                    level: e["level"].as_str().unwrap_or("info").to_string(),
                    text: truncate_str(e["text"].as_str().unwrap_or(""), 4096),
                    source_url: e["url"].as_str().map(ToString::to_string),
                    line: e["lineNumber"].as_u64().map(|n| n as u32),
                    column: None,
                };
                push_bounded(&mut state.console, entry.clone(), MAX_CONSOLE_PER_TAB);
                console_out = Some(entry);
            }
            "Runtime.exceptionThrown" => {
                let details = &params["exceptionDetails"];
                let text = details["exception"]["description"]
                    .as_str()
                    .or_else(|| details["text"].as_str())
                    .unwrap_or("Uncaught exception");
                let entry = ConsoleEntry {
                    id: format!("exc_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]),
                    tab_id,
                    timestamp_ms: now,
                    level: "error".to_string(),
                    text: truncate_str(text, 4096),
                    source_url: details["url"].as_str().map(ToString::to_string),
                    line: details["lineNumber"].as_u64().map(|n| n as u32),
                    column: details["columnNumber"].as_u64().map(|n| n as u32),
                };
                push_bounded(&mut state.console, entry.clone(), MAX_CONSOLE_PER_TAB);
                console_out = Some(entry);
            }
            "Network.requestWillBeSent" => {
                if let Some(req_id) = params["requestId"].as_str() {
                    let req = &params["request"];
                    let entry = NetworkEntry {
                        id: req_id.to_string(),
                        tab_id,
                        url: truncate_str(req["url"].as_str().unwrap_or(""), 2048),
                        method: req["method"].as_str().unwrap_or("GET").to_string(),
                        resource_type: params["type"]
                            .as_str()
                            .unwrap_or("other")
                            .to_ascii_lowercase(),
                        state: "pending".to_string(),
                        timestamp_ms: now,
                        status_code: None,
                        status_text: None,
                        mime_type: None,
                        duration_ms: None,
                        failure: None,
                        request_headers: req.get("headers").cloned().unwrap_or(json!({})),
                        response_headers: json!({}),
                    };
                    if state.network.len() >= MAX_NETWORK_PER_TAB {
                        if let Some(evicted) = state.network.pop_front() {
                            state.network_index.remove(&evicted.id);
                        }
                        // Rebuild index positions after eviction
                        state.network_index.clear();
                        for (idx, item) in state.network.iter().enumerate() {
                            state.network_index.insert(item.id.clone(), idx);
                        }
                    }
                    let idx = state.network.len();
                    state.network.push_back(entry.clone());
                    state.network_index.insert(req_id.to_string(), idx);
                    network_out = Some(entry);
                }
            }
            "Network.responseReceived" => {
                if let Some(req_id) = params["requestId"].as_str() {
                    if let Some(&idx) = state.network_index.get(req_id) {
                        if let Some(item) = state.network.get_mut(idx) {
                            let resp = &params["response"];
                            item.status_code = resp["status"].as_u64().map(|s| s as u16);
                            item.status_text =
                                resp["statusText"].as_str().map(ToString::to_string);
                            item.mime_type = resp["mimeType"].as_str().map(ToString::to_string);
                            item.response_headers =
                                resp.get("headers").cloned().unwrap_or(json!({}));
                            item.duration_ms = Some((now - item.timestamp_ms).max(0) as f64);
                            item.state = "completed".to_string();
                            network_out = Some(item.clone());
                        }
                    }
                }
            }
            "Network.loadingFailed" => {
                if let Some(req_id) = params["requestId"].as_str() {
                    if let Some(&idx) = state.network_index.get(req_id) {
                        if let Some(item) = state.network.get_mut(idx) {
                            item.state = "failed".to_string();
                            item.failure = params["errorText"]
                                .as_str()
                                .map(ToString::to_string)
                                .or_else(|| Some("failed".to_string()));
                            item.duration_ms = Some((now - item.timestamp_ms).max(0) as f64);
                            network_out = Some(item.clone());
                        }
                    }
                }
            }
            "Overlay.inspectNodeRequested" => {
                inspected_backend_id = params["backendNodeId"].as_i64();
            }
            _ => {}
        }

        (console_out, network_out, inspected_backend_id)
    }

    pub fn console_entries(&self, tab_id: u64, level: Option<&str>, limit: usize) -> Vec<ConsoleEntry> {
        let Ok(map) = self.tabs.read() else {
            return Vec::new();
        };
        let Some(state) = map.get(&tab_id) else {
            return Vec::new();
        };
        let filter = level.map(str::to_ascii_lowercase);
        state
            .console
            .iter()
            .filter(|e| {
                filter
                    .as_deref()
                    .map(|f| f.is_empty() || f == "all" || e.level.eq_ignore_ascii_case(f))
                    .unwrap_or(true)
            })
            .rev()
            .take(limit.clamp(1, MAX_CONSOLE_PER_TAB))
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }

    pub fn clear_console(&self, tab_id: u64) {
        if let Ok(mut map) = self.tabs.write() {
            if let Some(state) = map.get_mut(&tab_id) {
                state.console.clear();
            }
        }
    }

    pub fn network_entries(&self, tab_id: u64, limit: usize) -> Vec<NetworkEntry> {
        let Ok(map) = self.tabs.read() else {
            return Vec::new();
        };
        let Some(state) = map.get(&tab_id) else {
            return Vec::new();
        };
        state
            .network
            .iter()
            .rev()
            .take(limit.clamp(1, MAX_NETWORK_PER_TAB))
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }

    pub fn clear_network(&self, tab_id: u64) {
        if let Ok(mut map) = self.tabs.write() {
            if let Some(state) = map.get_mut(&tab_id) {
                state.network.clear();
                state.network_index.clear();
            }
        }
    }

    pub fn get_ref(&self, tab_id: u64, ref_id: &str, expected_generation: u64) -> BrowserResult<ElementRef> {
        let normalized = normalize_ref_id(ref_id);
        let map = self
            .tabs
            .read()
            .map_err(|_| BrowserError::Protocol("cdp state lock poisoned".into()))?;
        let state = map.get(&tab_id).ok_or_else(|| {
            BrowserError::InvalidInput(
                "No snapshot refs recorded for this tab yet. Run browser_snapshot first.".into(),
            )
        })?;
        let found = state.refs.get(&normalized).cloned().ok_or_else(|| {
            BrowserError::InvalidInput(format!(
                "Unknown element ref `{normalized}` on tab {tab_id}. Run browser_snapshot to refresh refs."
            ))
        })?;
        if found.generation != expected_generation {
            return Err(BrowserError::InvalidInput(format!(
                "Stale element ref `{normalized}` (ref generation {} != current tab generation {}). Run browser_snapshot again.",
                found.generation, expected_generation
            )));
        }
        Ok(found)
    }

    /// Generates an accessibility snapshot with deterministic `@e1`, `@e2`... references.
    /// Uses `Accessibility.getFullAXTree` first, enriched with DOM selectors/boxes, and falls back
    /// cleanly to a semantic DOM walker via `Runtime.evaluate` if the AX tree is empty/unavailable.
    pub async fn take_snapshot(
        &self,
        backend: &dyn BrowserBackend,
        tab_id: u64,
        generation: u64,
        url: &str,
        title: &str,
    ) -> BrowserResult<SnapshotResult> {
        self.ensure_domains(backend, tab_id).await;

        let mut elements: Vec<ElementRef> = Vec::new();
        let mut source = "ax_tree".to_string();

        // 1. Primary path: Accessibility.getFullAXTree
        if let Ok(ax) = backend
            .execute_cdp(tab_id, "Accessibility.getFullAXTree", json!({}), None)
            .await
        {
            if let Some(nodes) = ax["nodes"].as_array() {
                let mut seen_nodes = BTreeSet::new();
                for node in nodes {
                    if elements.len() >= MAX_SNAPSHOT_NODES {
                        break;
                    }
                    if node["ignored"].as_bool() == Some(true) {
                        continue;
                    }
                    let role = node["role"]["value"].as_str().unwrap_or("").to_string();
                    let name = node["name"]["value"].as_str().unwrap_or("").trim().to_string();
                    let value = node["value"]["value"].as_str().map(ToString::to_string);
                    let backend_id = node["backendDOMNodeId"].as_i64();

                    if !is_relevant_ax_role(&role, &name, value.is_some()) {
                        continue;
                    }
                    if let Some(bid) = backend_id {
                        if !seen_nodes.insert(bid) {
                            continue;
                        }
                    }
                    let ref_id = format!("@e{}", elements.len() + 1);
                    elements.push(ElementRef {
                        ref_id,
                        generation,
                        backend_node_id: backend_id,
                        role,
                        name: truncate_str(&name, 200),
                        tag: String::new(),
                        selector: String::new(),
                        value: value.map(|v| truncate_str(&v, 200)),
                        bbox: ElementBox::default(),
                    });
                }
            }
        }

        // 2. Fallback or enrichment via DOM walker (ensures selectors, tags, and bounding boxes exist)
        if elements.is_empty() {
            source = "dom_fallback".to_string();
            let dom_nodes = self.collect_dom_elements(backend, tab_id, generation).await?;
            elements = dom_nodes;
        } else {
            // Enrich top interactive AX elements with DOM boxes where fast, or keep backend_node_id
            // for on-demand resolution via DOM.getBoxModel during click/fill.
            if let Ok(dom_map) = self.collect_dom_elements(backend, tab_id, generation).await {
                if elements.len() < 3 && dom_map.len() > elements.len() {
                    source = "dom_fallback".to_string();
                    elements = dom_map;
                }
            }
        }

        // Store refs under current generation
        if let Ok(mut map) = self.tabs.write() {
            let state = map.entry(tab_id).or_default();
            state.refs_generation = generation;
            state.refs.clear();
            state.next_ref_num = (elements.len() as u64) + 1;
            for el in &elements {
                state.refs.insert(el.ref_id.clone(), el.clone());
            }
        }

        let mut outline_lines = Vec::with_capacity(elements.len() + 2);
        outline_lines.push(format!("# {} ({})", title, url));
        for el in &elements {
            let mut line = format!("{} [{}]", el.ref_id, el.role);
            if !el.name.is_empty() {
                line.push_str(&format!(" \"{}\"", el.name));
            }
            if let Some(ref v) = el.value {
                if !v.is_empty() {
                    line.push_str(&format!(" value=\"{v}\""));
                }
            }
            if !el.selector.is_empty() {
                line.push_str(&format!(" ({})", el.selector));
            }
            outline_lines.push(line);
        }

        Ok(SnapshotResult {
            tab_id,
            generation,
            url: url.to_string(),
            title: title.to_string(),
            source,
            elements,
            outline: outline_lines.join("\n"),
        })
    }

    async fn collect_dom_elements(
        &self,
        backend: &dyn BrowserBackend,
        tab_id: u64,
        generation: u64,
    ) -> BrowserResult<Vec<ElementRef>> {
        const SCRIPT: &str = r#"(() => {
            const sel = 'a[href],button,input,textarea,select,[role="button"],[role="link"],[role="textbox"],[role="checkbox"],[role="radio"],[role="tab"],[role="menuitem"],h1,h2,h3,label';
            const nodes = Array.from(document.querySelectorAll(sel));
            const out = [];
            for (const el of nodes) {
                if (out.length >= 250) break;
                const rect = el.getBoundingClientRect();
                if (rect.width <= 0 && rect.height <= 0) continue;
                const tag = el.tagName.toLowerCase();
                const role = el.getAttribute('role') || (tag === 'a' ? 'link' : tag === 'button' ? 'button' : tag === 'input' ? (el.type || 'textbox') : tag === 'textarea' ? 'textbox' : tag === 'select' ? 'combobox' : tag);
                const name = (el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.getAttribute('title') || el.innerText || el.value || '').trim().replace(/\s+/g, ' ').slice(0, 180);
                const id = el.id ? '#' + CSS.escape(el.id) : '';
                const nameAttr = !id && el.getAttribute('name') ? `${tag}[name="${el.getAttribute('name')}"]` : '';
                let selector = id || nameAttr;
                if (!selector) {
                    const cls = Array.from(el.classList || []).slice(0, 2).map(c => '.' + CSS.escape(c)).join('');
                    const idx = Array.from(el.parentElement ? el.parentElement.children : []).filter(c => c.tagName === el.tagName).indexOf(el) + 1;
                    selector = `${tag}${cls}:nth-of-type(${Math.max(1, idx)})`;
                }
                out.push({
                    role,
                    name,
                    tag,
                    selector,
                    value: typeof el.value === 'string' ? el.value.slice(0, 180) : null,
                    bbox: { x: rect.x, y: rect.y, width: rect.width, height: rect.height }
                });
            }
            return out;
        })()"#;

        let val = self.eval_js(backend, tab_id, SCRIPT).await?;
        let mut out = Vec::new();
        if let Some(arr) = val.as_array() {
            for (idx, item) in arr.iter().enumerate() {
                out.push(ElementRef {
                    ref_id: format!("@e{}", idx + 1),
                    generation,
                    backend_node_id: None,
                    role: item["role"].as_str().unwrap_or("element").to_string(),
                    name: item["name"].as_str().unwrap_or("").to_string(),
                    tag: item["tag"].as_str().unwrap_or("").to_string(),
                    selector: item["selector"].as_str().unwrap_or("").to_string(),
                    value: item["value"].as_str().map(ToString::to_string),
                    bbox: ElementBox {
                        x: item["bbox"]["x"].as_f64().unwrap_or(0.0),
                        y: item["bbox"]["y"].as_f64().unwrap_or(0.0),
                        width: item["bbox"]["width"].as_f64().unwrap_or(0.0),
                        height: item["bbox"]["height"].as_f64().unwrap_or(0.0),
                    },
                });
            }
        }
        Ok(out)
    }

    /// Resolves an `@eN` ref (or CSS selector) to its scrolled viewport center `(x, y)` using
    /// `DOM.scrollIntoViewIfNeeded` + `DOM.getBoxModel`, with CSS selector fallback.
    pub async fn resolve_target_point(
        &self,
        backend: &dyn BrowserBackend,
        tab_id: u64,
        ref_or_selector: &str,
        generation: u64,
    ) -> BrowserResult<(f64, f64, Option<i64>, Option<String>)> {
        let trimmed = ref_or_selector.trim();
        if is_ref_syntax(trimmed) {
            let el = self.get_ref(tab_id, trimmed, generation)?;
            if let Some(bid) = el.backend_node_id {
                let _ = backend
                    .execute_cdp(
                        tab_id,
                        "DOM.scrollIntoViewIfNeeded",
                        json!({"backendNodeId": bid}),
                        None,
                    )
                    .await;
                if let Ok(box_model) = backend
                    .execute_cdp(
                        tab_id,
                        "DOM.getBoxModel",
                        json!({"backendNodeId": bid}),
                        None,
                    )
                    .await
                {
                    if let Some((cx, cy)) = center_from_box_model(&box_model) {
                        return Ok((cx, cy, Some(bid), (!el.selector.is_empty()).then_some(el.selector)));
                    }
                }
            }
            if !el.selector.is_empty() {
                if let Ok((cx, cy)) = self.scroll_and_box_selector(backend, tab_id, &el.selector).await {
                    return Ok((cx, cy, el.backend_node_id, Some(el.selector)));
                }
            }
            if el.bbox.width > 0.0 || el.bbox.height > 0.0 {
                return Ok((
                    el.bbox.x + el.bbox.width / 2.0,
                    el.bbox.y + el.bbox.height / 2.0,
                    el.backend_node_id,
                    (!el.selector.is_empty()).then_some(el.selector),
                ));
            }
            return Err(BrowserError::InvalidInput(format!(
                "Could not resolve viewport coordinates for ref `{trimmed}`"
            )));
        }

        let (cx, cy) = self.scroll_and_box_selector(backend, tab_id, trimmed).await?;
        Ok((cx, cy, None, Some(trimmed.to_string())))
    }

    async fn scroll_and_box_selector(
        &self,
        backend: &dyn BrowserBackend,
        tab_id: u64,
        selector: &str,
    ) -> BrowserResult<(f64, f64)> {
        let sel_json = serde_json::to_string(selector)
            .map_err(|e| BrowserError::InvalidInput(e.to_string()))?;
        let script = format!(
            r#"(() => {{
                const el = document.querySelector({sel_json});
                if (!el) return null;
                el.scrollIntoView({{ block: 'center', inline: 'center', behavior: 'instant' }});
                const r = el.getBoundingClientRect();
                return {{ x: r.x + r.width / 2, y: r.y + r.height / 2 }};
            }})()"#
        );
        let res = self.eval_js(backend, tab_id, &script).await?;
        let x = res["x"].as_f64().ok_or_else(|| {
            BrowserError::InvalidInput(format!("Element not found for selector `{selector}`"))
        })?;
        let y = res["y"].as_f64().ok_or_else(|| {
            BrowserError::InvalidInput(format!("Element not found for selector `{selector}`"))
        })?;
        Ok((x, y))
    }

    pub async fn eval_js(
        &self,
        backend: &dyn BrowserBackend,
        tab_id: u64,
        expression: &str,
    ) -> BrowserResult<Value> {
        let resp = backend
            .execute_cdp(
                tab_id,
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": true,
                }),
                None,
            )
            .await?;
        if let Some(exc) = resp.get("exceptionDetails") {
            if !exc.is_null() {
                let msg = exc["exception"]["description"]
                    .as_str()
                    .or_else(|| exc["text"].as_str())
                    .unwrap_or("JavaScript evaluation threw an exception");
                return Err(BrowserError::Cdp {
                    method: "Runtime.evaluate".to_string(),
                    message: msg.to_string(),
                });
            }
        }
        Ok(resp
            .get("result")
            .and_then(|r| r.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }

    pub async fn show_agent_cursor(
        &self,
        backend: &dyn BrowserBackend,
        tab_id: u64,
        x: f64,
        y: f64,
        label: &str,
    ) {
        let lbl = serde_json::to_string(label).unwrap_or_else(|_| "\"\"".to_string());
        let script = format!(
            r#"(() => {{
                let host = document.getElementById('__onethy_ai_overlay__');
                if (!host) {{
                    host = document.createElement('div');
                    host.id = '__onethy_ai_overlay__';
                    host.style.cssText = 'position:fixed;inset:0;pointer-events:none;z-index:2147483647;box-shadow:inset 0 0 0 2px rgba(56,189,248,0.82),inset 0 0 22px rgba(56,189,248,0.18);transition:opacity .2s ease;';
                    const pill = document.createElement('div');
                    pill.id = '__onethy_ai_pill__';
                    pill.textContent = 'OnethyCode AI';
                    pill.style.cssText = 'position:fixed;top:8px;right:10px;padding:3px 9px;border-radius:999px;background:rgba(12,18,28,0.88);border:1px solid rgba(56,189,248,0.6);color:#7dd3fc;font:600 11px/1.2 -apple-system,Segoe UI,sans-serif;letter-spacing:.02em;box-shadow:0 4px 14px rgba(0,0,0,.35);backdrop-filter:blur(6px);';
                    const cur = document.createElement('div');
                    cur.id = '__onethy_ai_cursor__';
                    cur.style.cssText = 'position:fixed;top:0;left:0;width:14px;height:14px;margin:-7px 0 0 -7px;border-radius:50%;background:rgba(56,189,248,0.95);border:2px solid #fff;box-shadow:0 0 14px rgba(56,189,248,0.9);transition:transform 180ms cubic-bezier(.22,1,.36,1);';
                    host.appendChild(pill);
                    host.appendChild(cur);
                    (document.documentElement || document.body).appendChild(host);
                }}
                host.style.opacity = '1';
                const cur = document.getElementById('__onethy_ai_cursor__');
                if (cur) cur.style.transform = `translate3d(${{Math.round({x})}}px,${{Math.round({y})}}px,0)`;
                const pill = document.getElementById('__onethy_ai_pill__');
                if (pill) pill.textContent = {lbl} ? ('OnethyCode AI · ' + {lbl}) : 'OnethyCode AI';
                const rip = document.createElement('div');
                rip.style.cssText = `position:fixed;left:${{Math.round({x})}}px;top:${{Math.round({y})}}px;width:12px;height:12px;margin:-6px 0 0 -6px;border-radius:50%;border:2px solid rgba(56,189,248,0.95);pointer-events:none;transition:transform 420ms ease-out,opacity 420ms ease-out;transform:scale(1);opacity:1;`;
                host.appendChild(rip);
                requestAnimationFrame(() => {{ rip.style.transform = 'scale(3.4)'; rip.style.opacity = '0'; }});
                setTimeout(() => rip.remove(), 460);
            }})()"#
        );
        let _ = backend
            .execute_cdp(tab_id, "Runtime.evaluate", json!({ "expression": script }), None)
            .await;
    }

    pub async fn set_agent_overlay(&self, backend: &dyn BrowserBackend, tab_id: u64, active: bool) {
        let script = if active {
            r#"(() => {
                let host = document.getElementById('__onethy_ai_overlay__');
                if (!host) {
                    host = document.createElement('div');
                    host.id = '__onethy_ai_overlay__';
                    host.style.cssText = 'position:fixed;inset:0;pointer-events:none;z-index:2147483647;box-shadow:inset 0 0 0 2px rgba(56,189,248,0.82),inset 0 0 22px rgba(56,189,248,0.18);transition:opacity .2s ease;';
                    const pill = document.createElement('div');
                    pill.id = '__onethy_ai_pill__';
                    pill.textContent = 'OnethyCode AI';
                    pill.style.cssText = 'position:fixed;top:8px;right:10px;padding:3px 9px;border-radius:999px;background:rgba(12,18,28,0.88);border:1px solid rgba(56,189,248,0.6);color:#7dd3fc;font:600 11px/1.2 -apple-system,Segoe UI,sans-serif;letter-spacing:.02em;box-shadow:0 4px 14px rgba(0,0,0,.35);backdrop-filter:blur(6px);';
                    host.appendChild(pill);
                    (document.documentElement || document.body).appendChild(host);
                }
                host.style.opacity = '1';
            })()"#
        } else {
            r#"(() => { const host = document.getElementById('__onethy_ai_overlay__'); if (host) host.remove(); })()"#
        };
        let _ = backend
            .execute_cdp(tab_id, "Runtime.evaluate", json!({ "expression": script }), None)
            .await;
    }

    pub async fn click_target(
        &self,
        backend: &dyn BrowserBackend,
        tab_id: u64,
        target: &str,
        generation: u64,
        button: &str,
        clicks: u32,
    ) -> BrowserResult<Value> {
        let (x, y, _, _) = self
            .resolve_target_point(backend, tab_id, target, generation)
            .await?;
        self.show_agent_cursor(backend, tab_id, x, y, "click").await;
        backend
            .send_input(
                tab_id,
                InputEvent::MouseMove {
                    x,
                    y,
                    mods: 0,
                    leave: false,
                },
            )
            .await?;
        backend
            .send_input(
                tab_id,
                InputEvent::MouseButton {
                    x,
                    y,
                    button: button.to_string(),
                    clicks: clicks.max(1),
                    mods: 0,
                    up: false,
                },
            )
            .await?;
        backend
            .send_input(
                tab_id,
                InputEvent::MouseButton {
                    x,
                    y,
                    button: button.to_string(),
                    clicks: clicks.max(1),
                    mods: 0,
                    up: true,
                },
            )
            .await?;
        Ok(json!({ "clicked": target, "x": x, "y": y }))
    }

    pub async fn hover_target(
        &self,
        backend: &dyn BrowserBackend,
        tab_id: u64,
        target: &str,
        generation: u64,
    ) -> BrowserResult<Value> {
        let (x, y, _, _) = self
            .resolve_target_point(backend, tab_id, target, generation)
            .await?;
        self.show_agent_cursor(backend, tab_id, x, y, "hover").await;
        backend
            .send_input(
                tab_id,
                InputEvent::MouseMove {
                    x,
                    y,
                    mods: 0,
                    leave: false,
                },
            )
            .await?;
        Ok(json!({ "hovered": target, "x": x, "y": y }))
    }

    pub async fn fill_target(
        &self,
        backend: &dyn BrowserBackend,
        tab_id: u64,
        target: &str,
        value: &str,
        generation: u64,
    ) -> BrowserResult<Value> {
        let (x, y, backend_id, selector) = self
            .resolve_target_point(backend, tab_id, target, generation)
            .await?;
        self.show_agent_cursor(backend, tab_id, x, y, "fill").await;

        // Try DOM.resolveNode + direct React/DOM-compatible value setter first so inputs update reliably
        if let Some(bid) = backend_id {
            if let Ok(resolved) = backend
                .execute_cdp(
                    tab_id,
                    "DOM.resolveNode",
                    json!({"backendNodeId": bid}),
                    None,
                )
                .await
            {
                if let Some(object_id) = resolved["object"]["objectId"].as_str() {
                    let _ = backend
                        .execute_cdp(
                            tab_id,
                            "Runtime.callFunctionOn",
                            json!({
                                "objectId": object_id,
                                "functionDeclaration": "function(val) { this.focus(); const proto = Object.getPrototypeOf(this); const desc = Object.getOwnPropertyDescriptor(proto, 'value') || Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value'); if (desc && desc.set) desc.set.call(this, val); else if ('value' in this) this.value = val; else this.textContent = val; this.dispatchEvent(new Event('input', { bubbles: true })); this.dispatchEvent(new Event('change', { bubbles: true })); return this.value ?? this.textContent ?? ''; }",
                                "arguments": [{ "value": value }],
                                "returnByValue": true
                            }),
                            None,
                        )
                        .await;
                    return Ok(json!({ "filled": target, "value_len": value.len(), "x": x, "y": y }));
                }
            }
        }

        if let Some(sel) = selector {
            let sel_json = serde_json::to_string(&sel).unwrap_or_else(|_| "\"\"".into());
            let val_json = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into());
            let script = format!(
                r#"(() => {{
                    const el = document.querySelector({sel_json});
                    if (!el) return false;
                    el.focus();
                    const proto = Object.getPrototypeOf(el);
                    const desc = Object.getOwnPropertyDescriptor(proto, 'value');
                    if (desc && desc.set) desc.set.call(el, {val_json});
                    else if ('value' in el) el.value = {val_json};
                    else el.textContent = {val_json};
                    el.dispatchEvent(new Event('input', {{ bubbles: true }}));
                    el.dispatchEvent(new Event('change', {{ bubbles: true }}));
                    return true;
                }})()"#
            );
            let ok = self.eval_js(backend, tab_id, &script).await?;
            if ok.as_bool() == Some(true) {
                return Ok(json!({ "filled": target, "value_len": value.len(), "x": x, "y": y }));
            }
        }

        // Fallback: click + keystrokes
        self.click_target(backend, tab_id, target, generation, "primary", 1)
            .await?;
        for ch in value.chars() {
            let s = ch.to_string();
            backend
                .send_input(
                    tab_id,
                    InputEvent::Key {
                        down: true,
                        text: Some(s.clone()),
                        named: None,
                        mods: 0,
                    },
                )
                .await?;
            backend
                .send_input(
                    tab_id,
                    InputEvent::Key {
                        down: false,
                        text: Some(s),
                        named: None,
                        mods: 0,
                    },
                )
                .await?;
        }
        Ok(json!({ "filled": target, "value_len": value.len(), "x": x, "y": y }))
    }

    pub async fn select_option(
        &self,
        backend: &dyn BrowserBackend,
        tab_id: u64,
        target: &str,
        value: &str,
        generation: u64,
    ) -> BrowserResult<Value> {
        let (_, _, backend_id, selector) = self
            .resolve_target_point(backend, tab_id, target, generation)
            .await?;
        if let Some(bid) = backend_id {
            if let Ok(resolved) = backend
                .execute_cdp(tab_id, "DOM.resolveNode", json!({"backendNodeId": bid}), None)
                .await
            {
                if let Some(object_id) = resolved["object"]["objectId"].as_str() {
                    let res = backend
                        .execute_cdp(
                            tab_id,
                            "Runtime.callFunctionOn",
                            json!({
                                "objectId": object_id,
                                "functionDeclaration": "function(v) { const opt = Array.from(this.options || []).find(o => o.value === v || o.text === v); if (opt) this.value = opt.value; else this.value = v; this.dispatchEvent(new Event('input', { bubbles: true })); this.dispatchEvent(new Event('change', { bubbles: true })); return this.value; }",
                                "arguments": [{ "value": value }],
                                "returnByValue": true
                            }),
                            None,
                        )
                        .await?;
                    return Ok(json!({ "selected": res["result"]["value"] }));
                }
            }
        }
        let sel = selector.ok_or_else(|| BrowserError::InvalidInput("missing selector".into()))?;
        let sel_json = serde_json::to_string(&sel).unwrap();
        let val_json = serde_json::to_string(value).unwrap();
        let script = format!(
            r#"(() => {{
                const el = document.querySelector({sel_json});
                if (!el) return null;
                const opt = Array.from(el.options || []).find(o => o.value === {val_json} || o.text === {val_json});
                el.value = opt ? opt.value : {val_json};
                el.dispatchEvent(new Event('input', {{ bubbles: true }}));
                el.dispatchEvent(new Event('change', {{ bubbles: true }}));
                return el.value;
            }})()"#
        );
        let res = self.eval_js(backend, tab_id, &script).await?;
        Ok(json!({ "selected": res }))
    }

    pub async fn set_checked(
        &self,
        backend: &dyn BrowserBackend,
        tab_id: u64,
        target: &str,
        checked: bool,
        generation: u64,
    ) -> BrowserResult<Value> {
        let (_, _, backend_id, selector) = self
            .resolve_target_point(backend, tab_id, target, generation)
            .await?;
        if let Some(bid) = backend_id {
            if let Ok(resolved) = backend
                .execute_cdp(tab_id, "DOM.resolveNode", json!({"backendNodeId": bid}), None)
                .await
            {
                if let Some(object_id) = resolved["object"]["objectId"].as_str() {
                    let res = backend
                        .execute_cdp(
                            tab_id,
                            "Runtime.callFunctionOn",
                            json!({
                                "objectId": object_id,
                                "functionDeclaration": "function(c) { this.checked = !!c; this.dispatchEvent(new Event('input', { bubbles: true })); this.dispatchEvent(new Event('change', { bubbles: true })); return this.checked; }",
                                "arguments": [{ "value": checked }],
                                "returnByValue": true
                            }),
                            None,
                        )
                        .await?;
                    return Ok(json!({ "checked": res["result"]["value"] }));
                }
            }
        }
        let sel = selector.ok_or_else(|| BrowserError::InvalidInput("missing selector".into()))?;
        let sel_json = serde_json::to_string(&sel).unwrap();
        let script = format!(
            r#"(() => {{
                const el = document.querySelector({sel_json});
                if (!el) return null;
                el.checked = {checked};
                el.dispatchEvent(new Event('input', {{ bubbles: true }}));
                el.dispatchEvent(new Event('change', {{ bubbles: true }}));
                return el.checked;
            }})()"#
        );
        let res = self.eval_js(backend, tab_id, &script).await?;
        Ok(json!({ "checked": res }))
    }

    pub async fn capture_screenshot_png(
        &self,
        backend: &dyn BrowserBackend,
        tab_id: u64,
        full_page: bool,
    ) -> BrowserResult<Vec<u8>> {
        let attempts = [
            if full_page {
                json!({ "format": "png", "fromSurface": true, "captureBeyondViewport": true })
            } else {
                json!({ "format": "png", "fromSurface": true })
            },
            json!({ "format": "png" }),
        ];
        for (idx, params) in attempts.iter().enumerate() {
            if idx > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(180)).await;
            }
            if let Ok(resp) = backend
                .execute_cdp(tab_id, "Page.captureScreenshot", params.clone(), None)
                .await
            {
                if let Some(b64) = resp["data"].as_str() {
                    if !b64.is_empty() {
                        if let Ok(bytes) = STANDARD.decode(b64) {
                            if !bytes.is_empty() {
                                return Ok(bytes);
                            }
                        }
                    }
                }
            }
        }
        if let Some(frame) = backend.capture_frame(tab_id).await? {
            return frame.to_png();
        }
        Err(BrowserError::Protocol(
            "no screenshot available from CDP or frame buffer".into(),
        ))
    }

    pub async fn get_network_body(
        &self,
        backend: &dyn BrowserBackend,
        tab_id: u64,
        request_id: &str,
    ) -> BrowserResult<Value> {
        match backend
            .execute_cdp(
                tab_id,
                "Network.getResponseBody",
                json!({ "requestId": request_id }),
                None,
            )
            .await
        {
            Ok(resp) => Ok(resp),
            Err(err) => Ok(json!({
                "available": false,
                "request_id": request_id,
                "error": err.to_string(),
                "hint": "Use browser_network without request_id first to list valid captured request IDs."
            })),
        }
    }

    pub async fn get_storage(&self, backend: &dyn BrowserBackend, tab_id: u64) -> BrowserResult<Value> {
        const SCRIPT: &str = r#"(() => {
            const read = (s) => {
                const out = {};
                try {
                    for (let i = 0; i < Math.min(s.length, 200); i++) {
                        const k = s.key(i);
                        out[k] = String(s.getItem(k) || '').slice(0, 1024);
                    }
                } catch {}
                return out;
            };
            return {
                origin: location.origin,
                localStorage: read(window.localStorage),
                sessionStorage: read(window.sessionStorage)
            };
        })()"#;
        self.eval_js(backend, tab_id, SCRIPT).await
    }

    pub async fn clear_site_storage(
        &self,
        backend: &dyn BrowserBackend,
        tab_id: u64,
        origin: &str,
    ) -> BrowserResult<()> {
        let _ = backend
            .execute_cdp(
                tab_id,
                "Storage.clearDataForOrigin",
                json!({
                    "origin": origin,
                    "storageTypes": "cookies,local_storage,session_storage,indexeddb,cache_storage"
                }),
                None,
            )
            .await;
        let _ = self
            .eval_js(
                backend,
                tab_id,
                "try { localStorage.clear(); sessionStorage.clear(); } catch {}",
            )
            .await;
        Ok(())
    }

    pub async fn set_inspect_mode(
        &self,
        backend: &dyn BrowserBackend,
        tab_id: u64,
        enabled: bool,
    ) -> BrowserResult<()> {
        self.ensure_domains(backend, tab_id).await;
        let _ = backend.execute_cdp(tab_id, "Overlay.enable", json!({}), None).await;
        let highlight_config = json!({
            "showInfo": true,
            "showStyles": true,
            "showAccessibilityInfo": true,
            "colorFormat": "hex",
            "contentColor": { "r": 111, "g": 168, "b": 220, "a": 0.66 },
            "paddingColor": { "r": 147, "g": 196, "b": 125, "a": 0.55 },
            "borderColor": { "r": 255, "g": 229, "b": 153, "a": 0.66 },
            "marginColor": { "r": 246, "g": 178, "b": 107, "a": 0.66 }
        });
        let mode = if enabled { "searchForNode" } else { "none" };
        let _ = backend
            .execute_cdp(
                tab_id,
                "Overlay.setInspectMode",
                json!({ "mode": mode, "highlightConfig": highlight_config }),
                None,
            )
            .await;
        if let Ok(mut map) = self.tabs.write() {
            map.entry(tab_id).or_default().inspect_enabled = enabled;
        }
        Ok(())
    }

    /// Resolves a picked element from either a CDP `backendNodeId` or viewport `(x, y)` point.
    #[allow(clippy::too_many_arguments)]
    pub async fn pick_element_at(
        &self,
        backend: &dyn BrowserBackend,
        tab_id: u64,
        generation: u64,
        url: &str,
        title: &str,
        x: f64,
        y: f64,
    ) -> BrowserResult<PickedElement> {
        let script = format!(
            r#"(() => {{
                const el = document.elementFromPoint({x}, {y});
                if (!el) return null;
                const r = el.getBoundingClientRect();
                const tag = el.tagName.toLowerCase();
                const attrs = {{}};
                for (const a of Array.from(el.attributes || []).slice(0, 12)) {{
                    attrs[a.name] = String(a.value).slice(0, 200);
                }}
                let selector = el.id ? '#' + CSS.escape(el.id) : '';
                if (!selector) {{
                    const cls = Array.from(el.classList || []).slice(0, 3).map(c => '.' + CSS.escape(c)).join('');
                    selector = tag + cls;
                }}
                return {{
                    tag,
                    text: (el.innerText || el.value || el.getAttribute('aria-label') || '').trim().replace(/\s+/g, ' ').slice(0, 300),
                    selector,
                    attributes: attrs,
                    bbox: {{ x: r.x, y: r.y, width: r.width, height: r.height }}
                }};
            }})()"#
        );
        let data = self.eval_js(backend, tab_id, &script).await?;
        if data.is_null() {
            return Err(BrowserError::InvalidInput(
                "No element found at the clicked point".into(),
            ));
        }

        let ref_id = {
            let mut map = self
                .tabs
                .write()
                .map_err(|_| BrowserError::Protocol("cdp lock poisoned".into()))?;
            let state = map.entry(tab_id).or_default();
            if state.refs_generation != generation {
                state.refs.clear();
                state.refs_generation = generation;
                state.next_ref_num = 1;
            }
            let num = state.next_ref_num.max(1);
            state.next_ref_num = num + 1;
            let rid = format!("@e{num}");
            let el_ref = ElementRef {
                ref_id: rid.clone(),
                generation,
                backend_node_id: None,
                role: data["tag"].as_str().unwrap_or("element").to_string(),
                name: data["text"].as_str().unwrap_or("").to_string(),
                tag: data["tag"].as_str().unwrap_or("").to_string(),
                selector: data["selector"].as_str().unwrap_or("").to_string(),
                value: None,
                bbox: ElementBox {
                    x: data["bbox"]["x"].as_f64().unwrap_or(0.0),
                    y: data["bbox"]["y"].as_f64().unwrap_or(0.0),
                    width: data["bbox"]["width"].as_f64().unwrap_or(0.0),
                    height: data["bbox"]["height"].as_f64().unwrap_or(0.0),
                },
            };
            state.refs.insert(rid.clone(), el_ref);
            rid
        };

        Ok(PickedElement {
            tab_id,
            url: url.to_string(),
            title: title.to_string(),
            tag: data["tag"].as_str().unwrap_or("").to_string(),
            text: data["text"].as_str().unwrap_or("").to_string(),
            selector: data["selector"].as_str().unwrap_or("").to_string(),
            ref_id,
            attributes: data["attributes"]
                .as_object()
                .cloned()
                .unwrap_or_default(),
            bbox: ElementBox {
                x: data["bbox"]["x"].as_f64().unwrap_or(0.0),
                y: data["bbox"]["y"].as_f64().unwrap_or(0.0),
                width: data["bbox"]["width"].as_f64().unwrap_or(0.0),
                height: data["bbox"]["height"].as_f64().unwrap_or(0.0),
            },
        })
    }
}

fn is_relevant_ax_role(role: &str, name: &str, has_value: bool) -> bool {
    let interactive = matches!(
        role,
        "button"
            | "link"
            | "textbox"
            | "searchbox"
            | "combobox"
            | "listbox"
            | "option"
            | "checkbox"
            | "radio"
            | "switch"
            | "slider"
            | "spinbutton"
            | "tab"
            | "menuitem"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "heading"
            | "img"
    );
    if interactive {
        return !name.is_empty() || has_value || matches!(role, "textbox" | "searchbox" | "combobox");
    }
    false
}

fn center_from_box_model(val: &Value) -> Option<(f64, f64)> {
    let quad = val["model"]["content"].as_array()?;
    if quad.len() < 8 {
        return None;
    }
    let xs = [
        quad[0].as_f64()?,
        quad[2].as_f64()?,
        quad[4].as_f64()?,
        quad[6].as_f64()?,
    ];
    let ys = [
        quad[1].as_f64()?,
        quad[3].as_f64()?,
        quad[5].as_f64()?,
        quad[7].as_f64()?,
    ];
    let cx = xs.iter().sum::<f64>() / 4.0;
    let cy = ys.iter().sum::<f64>() / 4.0;
    Some((cx, cy))
}

fn is_ref_syntax(s: &str) -> bool {
    let rest = s.strip_prefix('@').unwrap_or(s);
    let Some(digits) = rest.strip_prefix('e') else {
        return false;
    };
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

fn normalize_ref_id(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.starts_with('@') {
        trimmed.to_string()
    } else {
        format!("@{trimmed}")
    }
}

fn push_bounded<T>(queue: &mut VecDeque<T>, item: T, max: usize) {
    if queue.len() >= max {
        queue.pop_front();
    }
    queue.push_back(item);
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars).collect();
        out.push_str("...");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_console_and_network_buffers_and_validates_ref_generations() {
        let mux = CdpMultiplexer::new();
        for i in 0..(MAX_CONSOLE_PER_TAB + 50) {
            mux.ingest_cdp_event(
                1,
                "Runtime.consoleAPICalled",
                &json!({"type": "log", "args": [{"value": format!("msg {i}")}]}),
            );
        }
        assert_eq!(mux.console_entries(1, None, 500).len(), MAX_CONSOLE_PER_TAB);

        mux.ingest_cdp_event(
            1,
            "Network.requestWillBeSent",
            &json!({"requestId": "r1", "type": "Fetch", "request": {"url": "https://api.test/v1", "method": "POST"}}),
        );
        mux.ingest_cdp_event(
            1,
            "Network.responseReceived",
            &json!({"requestId": "r1", "response": {"status": 200, "statusText": "OK", "mimeType": "application/json"}}),
        );
        let net = mux.network_entries(1, 50);
        assert_eq!(net.len(), 1);
        assert_eq!(net[0].status_code, Some(200));
        assert_eq!(net[0].state, "completed");

        // Stale generation check
        if let Ok(mut map) = mux.tabs.write() {
            let st = map.entry(1).or_default();
            st.refs_generation = 2;
            st.refs.insert(
                "@e1".to_string(),
                ElementRef {
                    ref_id: "@e1".into(),
                    generation: 2,
                    backend_node_id: Some(99),
                    role: "button".into(),
                    name: "Submit".into(),
                    tag: "button".into(),
                    selector: "#submit".into(),
                    value: None,
                    bbox: ElementBox::default(),
                },
            );
        }
        assert!(mux.get_ref(1, "@e1", 2).is_ok());
        assert!(mux.get_ref(1, "e1", 2).is_ok());
        assert!(mux.get_ref(1, "@e1", 3).is_err());
    }
}
