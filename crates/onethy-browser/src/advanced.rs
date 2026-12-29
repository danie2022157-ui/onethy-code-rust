use crate::{now_ms, selector_for_target, BrowserError, BrowserManager};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::RwLock;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

const MAX_ARTIFACT_BYTES: usize = 5 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserArtifact {
    pub id: String,
    pub name: String,
    pub mime: String,
    pub bytes: usize,
    pub path: String,
    pub kind: String,
    pub created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserComment {
    pub id: String,
    pub url: String,
    pub selector: String,
    #[serde(default)]
    pub target_ref: String,
    pub note: String,
    pub created_at: u64,
}

pub struct ActiveTrace {
    pub stop_tx: oneshot::Sender<()>,
    pub done_rx: oneshot::Receiver<Result<BrowserArtifact, String>>,
    pub started_ms: u64,
    pub tab_id: String,
}

pub struct ActiveCpu {
    pub stop_tx: oneshot::Sender<()>,
    pub done_rx: oneshot::Receiver<Result<(BrowserArtifact, f64), String>>,
    pub started_ms: u64,
    pub tab_id: String,
}

#[derive(Default)]
pub struct RecordingState {
    pub trace: tokio::sync::Mutex<Option<ActiveTrace>>,
    pub cpu: tokio::sync::Mutex<Option<ActiveCpu>>,
    pub artifacts: RwLock<Vec<BrowserArtifact>>,
    pub comments: RwLock<Vec<BrowserComment>>,
}

impl RecordingState {
    pub fn record_artifact(&self, path: PathBuf, name: String, mime: &str, kind: &str) -> BrowserArtifact {
        let bytes = fs::metadata(&path).map(|m| m.len() as usize).unwrap_or(0);
        let item = BrowserArtifact {
            id: format!("file_{}", uuid::Uuid::new_v4()),
            name,
            mime: mime.to_string(),
            bytes,
            path: path.display().to_string(),
            kind: kind.to_string(),
            created_at: now_ms(),
        };
        if let Ok(mut g) = self.artifacts.write() {
            g.insert(0, item.clone());
            g.truncate(60);
        }
        item
    }

    pub fn get_artifact(&self, id: &str) -> Option<BrowserArtifact> {
        self.artifacts
            .read()
            .ok()?
            .iter()
            .find(|a| a.id == id)
            .cloned()
    }

    pub fn list_artifacts(&self) -> Vec<BrowserArtifact> {
        self.artifacts.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn add_comment(&self, url: &str, selector: &str, target_ref: &str, note: &str) -> BrowserComment {
        let item = BrowserComment {
            id: format!("cmt_{}", uuid::Uuid::new_v4().simple()),
            url: url.to_string(),
            selector: selector.to_string(),
            target_ref: target_ref.to_string(),
            note: note.trim().to_string(),
            created_at: now_ms(),
        };
        if let Ok(mut g) = self.comments.write() {
            g.insert(0, item.clone());
            g.truncate(50);
        }
        item
    }

    pub fn list_comments(&self) -> Vec<BrowserComment> {
        self.comments.read().map(|g| g.clone()).unwrap_or_default()
    }
}

impl BrowserManager {
    pub async fn list_frames(&self, tab_id: Option<&str>) -> Result<Vec<Value>, BrowserError> {
        #[cfg(windows)]
        let active_native_tab = if tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            Some(format!("native-{}", self.native_experimental_active().await.ok_or_else(|| BrowserError::Protocol("no active native tab".into()))?))
        } else { None };
        #[cfg(windows)]
        let tab_id = tab_id.or(active_native_tab.as_deref());
        #[cfg(windows)]
        if let Some(id) = tab_id.and_then(|id| id.strip_prefix("native-")) {
            let id = id.parse::<u64>().map_err(|_| BrowserError::Protocol("invalid native tab ID".into()))?;
            let res = self.native_experimental_cdp(id, "Page.getFrameTree", json!({}), std::time::Duration::from_secs(10)).await?;
            let mut out = Vec::new();
            if let Some(tree) = res.get("frameTree") { flatten_frame_tree(tree, None, &mut out); }
            return Ok(out);
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let res = self.cdp_call(&ws_url, "Page.getFrameTree", json!({})).await?;
        let mut out = Vec::new();
        if let Some(tree) = res.get("frameTree") {
            flatten_frame_tree(tree, None, &mut out);
        }
        Ok(out)
    }

    pub async fn find_refs(&self, text: &str, tab_id: Option<&str>) -> Result<Value, BrowserError> {
        let snap = self.snapshot(tab_id).await?;
        let parsed: Value = serde_json::from_str(&snap).unwrap_or_else(|_| json!({ "refs": [] }));
        let needle = text.trim().to_ascii_lowercase();
        let matches: Vec<Value> = parsed["refs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| {
                if needle.is_empty() {
                    return true;
                }
                let hay = format!(
                    "{} {} {} {}",
                    item["text"].as_str().unwrap_or(""),
                    item["role"].as_str().unwrap_or(""),
                    item["placeholder"].as_str().unwrap_or(""),
                    item["selector"].as_str().unwrap_or("")
                )
                .to_ascii_lowercase();
                hay.contains(&needle)
            })
            .cloned()
            .collect();
        Ok(json!({
            "query": text,
            "url": parsed["url"],
            "title": parsed["title"],
            "count": matches.len(),
            "matches": matches,
        }))
    }

    pub async fn check_element(
        &self,
        target: &str,
        checked: bool,
        tab_id: Option<&str>,
    ) -> Result<String, BrowserError> {
        let sel = serde_json::to_string(&selector_for_target(target))
            .map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let want = if checked { "true" } else { "false" };
        let script = format!(
            "(() => {{ const el = document.querySelector({sel}); if (!el) return 'not_found'; if (el.checked !== {want}) {{ el.checked = {want}; el.dispatchEvent(new Event('input', {{ bubbles: true }})); el.dispatchEvent(new Event('change', {{ bubbles: true }})); }} return el.checked ? 'checked' : 'unchecked'; }})()"
        );
        let res = self.evaluate(&script, tab_id).await?;
        self.record_action("check", &format!("Check {target}={checked}"), "done");
        Ok(res["result"]["value"]
            .as_str()
            .unwrap_or("unknown")
            .to_string())
    }

    pub async fn files_drop(
        &self,
        target: &str,
        paths: &[String],
        tab_id: Option<&str>,
    ) -> Result<Value, BrowserError> {
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            #[cfg(windows)]
            {
                let status = self.file_transfer(target, paths, tab_id, true).await?;
                return Ok(json!({"status":status, "count": if status == "dropped" { paths.len() } else { 0 }}));
            }
            #[cfg(not(windows))]
            return Err(BrowserError::Protocol("native browser is unavailable on this platform".into()));
        }
        let mut total = 0usize;
        let mut files_js = Vec::new();
        for p in paths.iter().take(8) {
            let bytes = fs::read(p)?;
            total += bytes.len();
            if total > MAX_ARTIFACT_BYTES {
                return Err(BrowserError::Protocol(
                    "total upload size exceeds 5 MiB limit".to_string(),
                ));
            }
            let name = PathBuf::from(p)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file.bin")
                .to_string();
            let b64 = STANDARD.encode(&bytes);
            files_js.push(json!({ "name": name, "b64": b64 }));
        }
        let sel = serde_json::to_string(&selector_for_target(target))
            .map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let payload = serde_json::to_string(&files_js)
            .map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let script = format!(
            "(() => {{ const el = document.querySelector({sel}); if (!el) return {{ status: 'not_found' }}; const dt = new DataTransfer(); for (const f of {payload}) {{ const bin = atob(f.b64); const arr = new Uint8Array(bin.length); for (let i = 0; i < bin.length; i++) arr[i] = bin.charCodeAt(i); dt.items.add(new File([arr], f.name)); }} const ev = new DragEvent('drop', {{ bubbles: true, cancelable: true, dataTransfer: dt }}); el.dispatchEvent(ev); return {{ status: 'dropped', count: dt.files.length }}; }})()"
        );
        let res = self.evaluate(&script, tab_id).await?;
        Ok(res["result"]["value"].clone())
    }

    pub fn files_list(&self) -> Vec<BrowserArtifact> {
        self.recordings.list_artifacts()
    }

    pub fn files_get(&self, id: &str) -> Result<Value, BrowserError> {
        let item = self
            .recordings
            .get_artifact(id)
            .ok_or_else(|| BrowserError::Protocol(format!("artifact `{id}` not found")))?;
        if item.bytes > MAX_ARTIFACT_BYTES {
            return Err(BrowserError::Protocol(
                "artifact exceeds 5 MiB transfer limit".to_string(),
            ));
        }
        Ok(serde_json::to_value(item).unwrap_or(Value::Null))
    }

    pub async fn storage_get_kind(
        &self,
        kind: &str,
        tab_id: Option<&str>,
    ) -> Result<Vec<Value>, BrowserError> {
        let normalized = kind.trim().to_ascii_lowercase();
        let native = tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some());
        if native {
            let storage = match normalized.as_str() {
                "cookies" => {
                    #[cfg(windows)]
                    {
                        let id = match tab_id {
                            Some(id) => id.trim().strip_prefix("native-").and_then(|s| s.parse::<u64>().ok())
                                .ok_or_else(|| BrowserError::Protocol("invalid native tab ID".into()))?,
                            None => self.native_experimental_active().await.ok_or_else(|| BrowserError::Protocol("no active native tab".into()))?,
                        };
                        return self.native_profile_cookies_for_tab(id).await;
                    }
                    #[cfg(not(windows))]
                    return Err(BrowserError::Protocol("native browser is unavailable on this platform".into()));
                },
                "sessionstorage" | "session" => "sessionStorage",
                _ => "localStorage",
            };
            let result = self.evaluate(&format!("Object.entries({storage}).map(([name,value]) => ({{name,value}}))"), tab_id).await?;
            return result["result"]["value"].as_array().cloned()
                .ok_or_else(|| BrowserError::Protocol("invalid native storage result".into()));
        }
        let all = self.get_storage(tab_id).await?;
        let items = match normalized.as_str() {
            "cookies" => all["cookies"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|c| {
                    json!({
                        "name": c["name"].as_str().unwrap_or(""),
                        "value": c["value"].as_str().unwrap_or(""),
                        "domain": c["domain"].as_str().unwrap_or(""),
                        "path": c["path"].as_str().unwrap_or("/"),
                    })
                })
                .collect(),
            "sessionstorage" | "session" => all["sessionStorage"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|e| json!({ "name": e["key"], "value": e["value"] }))
                .collect(),
            _ => all["localStorage"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|e| json!({ "name": e["key"], "value": e["value"] }))
                .collect(),
        };
        Ok(items)
    }

    pub async fn storage_set(
        &self,
        kind: &str,
        name: &str,
        value: &str,
        domain: Option<&str>,
        path: Option<&str>,
        tab_id: Option<&str>,
    ) -> Result<(), BrowserError> {
        match kind.trim().to_ascii_lowercase().as_str() {
            "cookies" => {
                if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
                    || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
                    return Err(BrowserError::Protocol("native cookie writes are disabled until protected cookies can be preserved atomically".into()));
                }
                let cdp_url = self.ensure_cdp_url().await?;
                let target = self.resolve_target(&cdp_url, tab_id).await?;
                let ws_url = target
                    .ws_url
                    .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
                let mut params = json!({
                    "name": name,
                    "value": value,
                    "path": path.unwrap_or("/"),
                });
                if let Some(d) = domain.filter(|s| !s.is_empty()) {
                    params["domain"] = json!(d);
                } else if !target.url.is_empty() && target.url != "about:blank" {
                    params["url"] = json!(target.url);
                }
                let _ = self.cdp_call(&ws_url, "Network.setCookie", params).await?;
            }
            "sessionstorage" | "session" => {
                let k = serde_json::to_string(name).map_err(|e| BrowserError::Protocol(e.to_string()))?;
                let v = serde_json::to_string(value).map_err(|e| BrowserError::Protocol(e.to_string()))?;
                let _ = self
                    .evaluate(&format!("sessionStorage.setItem({k}, {v}); true"), tab_id)
                    .await?;
            }
            _ => {
                let k = serde_json::to_string(name).map_err(|e| BrowserError::Protocol(e.to_string()))?;
                let v = serde_json::to_string(value).map_err(|e| BrowserError::Protocol(e.to_string()))?;
                let _ = self
                    .evaluate(&format!("localStorage.setItem({k}, {v}); true"), tab_id)
                    .await?;
            }
        }
        Ok(())
    }

    pub async fn storage_clear_kind(
        &self,
        kind: &str,
        tab_id: Option<&str>,
    ) -> Result<(), BrowserError> {
        match kind.trim().to_ascii_lowercase().as_str() {
            "cookies" => {
                if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
                    || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
                    return Err(BrowserError::Protocol("cookie changes are not supported for native tabs".into()));
                }
                let cdp_url = self.ensure_cdp_url().await?;
                let target = self.resolve_target(&cdp_url, tab_id).await?;
                let ws_url = target
                    .ws_url
                    .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
                let _ = self.cdp_call(&ws_url, "Network.clearBrowserCookies", json!({})).await?;
            }
            "localstorage" | "local" => {
                let _ = self.evaluate("localStorage.clear(); true", tab_id).await?;
            }
            "sessionstorage" | "session" => {
                let _ = self.evaluate("sessionStorage.clear(); true", tab_id).await?;
            }
            _ => {
                self.clear_site_data(tab_id).await?;
            }
        }
        Ok(())
    }

    pub async fn remove_mock(
        &self,
        mock_id: Option<&str>,
        tab_id: Option<&str>,
    ) -> Result<usize, BrowserError> {
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("network mocking is not supported for native tabs".into()));
        }
        let Some(target_id) = mock_id.filter(|s| !s.is_empty()) else {
            let count = self.list_mocks().len();
            self.clear_mocks(tab_id).await?;
            return Ok(count);
        };
        let (removed, remaining) = if let Ok(mut g) = self.mocks.write() {
            let before = g.len();
            g.retain(|m| m["id"].as_str() != Some(target_id));
            (before.saturating_sub(g.len()), g.clone())
        } else {
            (0, Vec::new())
        };
        let encoded = serde_json::to_string(&remaining).unwrap_or_else(|_| "[]".to_string());
        let _ = self
            .evaluate(&format!("window.__onethyMocks = {encoded}; true"), tab_id)
            .await;
        Ok(removed)
    }

    pub async fn permissions_set(
        &self,
        origin: &str,
        permission: &str,
        grant: bool,
        tab_id: Option<&str>,
    ) -> Result<(), BrowserError> {
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("native permissions are not supported by this experimental engine".into()));
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        self.access.set_site_permission(origin, permission, grant);
        let ws_url = target
            .ws_url
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let perm_lower = permission.trim().to_ascii_lowercase();
        let mapped = match perm_lower.as_str() {
            "clipboard" | "clipboard-read" => "clipboardReadWrite",
            "clipboard-write" => "clipboardSanitizedWrite",
            "notifications" => "notifications",
            "geolocation" => "geolocation",
            "microphone" | "audio" => "audioCapture",
            "camera" | "video" => "videoCapture",
            "midi" => "midi",
            other => other,
        };
        if grant {
            let _ = self
                .cdp_call(
                    &ws_url,
                    "Browser.grantPermissions",
                    json!({ "origin": origin, "permissions": [mapped] }),
                )
                .await;
        } else {
            let _ = self
                .cdp_call(
                    &ws_url,
                    "Browser.resetPermissions",
                    json!({}),
                )
                .await;
        }
        Ok(())
    }

    pub async fn trace_start(
        &self,
        duration_ms: Option<u64>,
        tab_id: Option<&str>,
    ) -> Result<Value, BrowserError> {
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("performance tracing is not supported for native tabs".into()));
        }
        let mut guard = self.recordings.trace.lock().await;
        if guard.is_some() {
            return Err(BrowserError::Protocol(
                "a performance trace is already running; call trace_stop first".to_string(),
            ));
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let max_ms = duration_ms.unwrap_or(10_000).clamp(1_000, 30_000);
        let dir = self.screenshots_dir.clone();
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        let (done_tx, done_rx) = oneshot::channel::<Result<BrowserArtifact, String>>();
        let artifacts_ref = std::sync::Arc::clone(&self.recordings);
        let started_ms = now_ms();
        let tid = target.id.clone();

        let (ready_tx, ready_rx) = oneshot::channel::<Result<(), String>>();
        tokio::spawn(async move {
            let Ok((mut ws, _)) = connect_async(&ws_url).await else {
                let _ = ready_tx.send(Err("failed to open trace CDP socket".to_string()));
                let _ = done_tx.send(Err("failed to open trace CDP socket".to_string()));
                return;
            };
            let start_msg = json!({
                "id": seq,
                "method": "Tracing.start",
                "params": {
                    "categories": "devtools.timeline,disabled-by-default-devtools.timeline,blink.user_timing,v8.execute",
                    "transferMode": "ReportEvents"
                }
            });
            if ws.send(WsMessage::Text(start_msg.to_string())).await.is_err() {
                let _ = ready_tx.send(Err("failed to send Tracing.start".to_string()));
                return;
            }
            let _ = ready_tx.send(Ok(()));

            let mut events: Vec<Value> = Vec::new();
            let auto_stop = tokio::time::sleep(Duration::from_millis(max_ms));
            tokio::pin!(auto_stop);
            let mut ending = false;

            loop {
                tokio::select! {
                    _ = &mut stop_rx, if !ending => {
                        ending = true;
                        let end_msg = json!({ "id": seq + 1, "method": "Tracing.end", "params": {} });
                        let _ = ws.send(WsMessage::Text(end_msg.to_string())).await;
                    }
                    _ = &mut auto_stop, if !ending => {
                        ending = true;
                        let end_msg = json!({ "id": seq + 1, "method": "Tracing.end", "params": {} });
                        let _ = ws.send(WsMessage::Text(end_msg.to_string())).await;
                    }
                    msg = ws.next() => {
                        let Some(Ok(frame)) = msg else { break; };
                        if let WsMessage::Text(text) = frame {
                            let Ok(val) = serde_json::from_str::<Value>(&text) else { continue; };
                            match val.get("method").and_then(Value::as_str) {
                                Some("Tracing.dataCollected") => {
                                    if let Some(arr) = val.pointer("/params/value").and_then(Value::as_array) {
                                        for item in arr {
                                            if events.len() < 15_000 {
                                                events.push(item.clone());
                                            }
                                        }
                                    }
                                }
                                Some("Tracing.tracingComplete") => break,
                                _ => {}
                            }
                        }
                    }
                }
            }

            let _ = fs::create_dir_all(&dir);
            let name = format!("trace-{}.json", now_ms());
            let path = dir.join(&name);
            let body = serde_json::to_vec(&json!({ "traceEvents": events })).unwrap_or_default();
            if let Err(err) = fs::write(&path, &body) {
                let _ = done_tx.send(Err(err.to_string()));
                return;
            }
            let art = artifacts_ref.record_artifact(path, name, "application/json", "trace");
            let _ = done_tx.send(Ok(art));
        });

        match ready_rx.await {
            Ok(Ok(())) => {
                *guard = Some(ActiveTrace {
                    stop_tx,
                    done_rx,
                    started_ms,
                    tab_id: tid.clone(),
                });
                Ok(json!({ "recording": true, "tabId": tid, "durationMs": max_ms }))
            }
            Ok(Err(e)) => Err(BrowserError::WebSocket(e)),
            Err(_) => Err(BrowserError::WebSocket("trace worker exited".to_string())),
        }
    }

    pub async fn trace_stop(&self) -> Result<Value, BrowserError> {
        let active = self
            .recordings
            .trace
            .lock()
            .await
            .take()
            .ok_or_else(|| BrowserError::Protocol("no active performance trace".to_string()))?;
        let duration = now_ms().saturating_sub(active.started_ms);
        let _ = active.stop_tx.send(());
        let art = tokio::time::timeout(Duration::from_secs(12), active.done_rx)
            .await
            .map_err(|_| BrowserError::WebSocket("timed out waiting for trace flush".to_string()))?
            .map_err(|_| BrowserError::WebSocket("trace worker dropped".to_string()))?
            .map_err(BrowserError::Protocol)?;
        Ok(json!({
            "recording": false,
            "durationMs": duration,
            "file": art,
        }))
    }

    pub fn trace_analyze(&self, file_id: &str, limit: usize) -> Result<Value, BrowserError> {
        let art = self
            .recordings
            .get_artifact(file_id)
            .ok_or_else(|| BrowserError::Protocol(format!("trace artifact `{file_id}` not found")))?;
        let raw = fs::read_to_string(&art.path)?;
        let parsed: Value = serde_json::from_str(&raw).map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let events = parsed["traceEvents"].as_array().cloned().unwrap_or_default();
        let mut by_name: HashMap<String, (u64, f64, f64)> = HashMap::new();
        let mut long_tasks = 0u64;
        let mut scripting_ms = 0.0f64;
        let mut rendering_ms = 0.0f64;
        let mut painting_ms = 0.0f64;

        for ev in &events {
            let name = ev["name"].as_str().unwrap_or("unknown").to_string();
            let dur_ms = ev["dur"].as_f64().unwrap_or(0.0) / 1000.0;
            let entry = by_name.entry(name.clone()).or_insert((0, 0.0, 0.0));
            entry.0 += 1;
            entry.1 += dur_ms;
            if dur_ms > entry.2 {
                entry.2 = dur_ms;
            }
            if name == "RunTask" && dur_ms >= 50.0 {
                long_tasks += 1;
            }
            match name.as_str() {
                "EvaluateScript" | "FunctionCall" | "v8.compile" => scripting_ms += dur_ms,
                "Layout" | "UpdateLayoutTree" | "RecalculateStyles" => rendering_ms += dur_ms,
                "Paint" | "CompositeLayers" | "RasterTask" => painting_ms += dur_ms,
                _ => {}
            }
        }
        let mut top: Vec<Value> = by_name
            .into_iter()
            .map(|(name, (count, total_ms, max_ms))| {
                json!({
                    "name": name,
                    "count": count,
                    "totalMs": (total_ms * 100.0).round() / 100.0,
                    "maxMs": (max_ms * 100.0).round() / 100.0,
                })
            })
            .collect();
        top.sort_by(|a, b| {
            b["totalMs"]
                .as_f64()
                .unwrap_or(0.0)
                .partial_cmp(&a["totalMs"].as_f64().unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        top.truncate(limit.clamp(1, 100));

        let mut insights = Vec::new();
        if long_tasks > 0 {
            insights.push(format!("{long_tasks} long task(s) >= 50ms detected."));
        }
        if scripting_ms > 250.0 {
            insights.push(format!("High scripting time ({scripting_ms:.1}ms)."));
        }
        if rendering_ms > 150.0 {
            insights.push(format!("High layout/style time ({rendering_ms:.1}ms)."));
        }
        if insights.is_empty() {
            insights.push("No major main-thread bottlenecks detected in this capture.".to_string());
        }

        Ok(json!({
            "file": art,
            "totalEvents": events.len(),
            "metrics": [
                { "name": "scripting", "value": (scripting_ms * 100.0).round() / 100.0, "unit": "ms" },
                { "name": "rendering", "value": (rendering_ms * 100.0).round() / 100.0, "unit": "ms" },
                { "name": "painting", "value": (painting_ms * 100.0).round() / 100.0, "unit": "ms" },
                { "name": "longTasks", "value": long_tasks, "unit": "count" },
            ],
            "events": top,
            "insights": insights,
        }))
    }

    pub async fn cpu_start(&self, tab_id: Option<&str>) -> Result<Value, BrowserError> {
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("CPU profiling is not supported for native tabs".into()));
        }
        let mut guard = self.recordings.cpu.lock().await;
        if guard.is_some() {
            return Err(BrowserError::Protocol(
                "a CPU profile is already running; call cpu_stop first".to_string(),
            ));
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let dir = self.screenshots_dir.clone();
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let (done_tx, done_rx) = oneshot::channel::<Result<(BrowserArtifact, f64), String>>();
        let (ready_tx, ready_rx) = oneshot::channel::<Result<(), String>>();
        let artifacts_ref = std::sync::Arc::clone(&self.recordings);
        let started_ms = now_ms();
        let tid = target.id.clone();

        tokio::spawn(async move {
            let Ok((mut ws, _)) = connect_async(&ws_url).await else {
                let _ = ready_tx.send(Err("failed to open CPU profiler socket".to_string()));
                return;
            };
            let _ = ws
                .send(WsMessage::Text(
                    json!({ "id": seq, "method": "Profiler.enable", "params": {} }).to_string(),
                ))
                .await;
            let _ = ws
                .send(WsMessage::Text(
                    json!({ "id": seq + 1, "method": "Profiler.start", "params": {} }).to_string(),
                ))
                .await;
            let _ = ready_tx.send(Ok(()));

            let _ = tokio::time::timeout(Duration::from_secs(30), stop_rx).await;
            let stop_id = seq + 2;
            let _ = ws
                .send(WsMessage::Text(
                    json!({ "id": stop_id, "method": "Profiler.stop", "params": {} }).to_string(),
                ))
                .await;

            let deadline = tokio::time::sleep(Duration::from_secs(10));
            tokio::pin!(deadline);
            let mut profile_val = None;
            loop {
                tokio::select! {
                    _ = &mut deadline => break,
                    msg = ws.next() => {
                        let Some(Ok(WsMessage::Text(text))) = msg else { break; };
                        let Ok(val) = serde_json::from_str::<Value>(&text) else { continue; };
                        if val.get("id").and_then(Value::as_u64) == Some(stop_id) {
                            profile_val = val.pointer("/result/profile").cloned();
                            break;
                        }
                    }
                }
            }
            let Some(profile) = profile_val else {
                let _ = done_tx.send(Err("CDP Profiler.stop returned no profile".to_string()));
                return;
            };
            let duration_ms = (profile["endTime"].as_f64().unwrap_or(0.0)
                - profile["startTime"].as_f64().unwrap_or(0.0))
                / 1000.0;
            let _ = fs::create_dir_all(&dir);
            let name = format!("profile-{}.cpuprofile", now_ms());
            let path = dir.join(&name);
            if let Err(err) = fs::write(&path, serde_json::to_vec(&profile).unwrap_or_default()) {
                let _ = done_tx.send(Err(err.to_string()));
                return;
            }
            let art = artifacts_ref.record_artifact(path, name, "application/json", "cpu");
            let _ = done_tx.send(Ok((art, duration_ms.max(0.0))));
        });

        match ready_rx.await {
            Ok(Ok(())) => {
                *guard = Some(ActiveCpu {
                    stop_tx,
                    done_rx,
                    started_ms,
                    tab_id: tid.clone(),
                });
                Ok(json!({ "recording": true, "tabId": tid }))
            }
            Ok(Err(e)) => Err(BrowserError::WebSocket(e)),
            Err(_) => Err(BrowserError::WebSocket("cpu profiler worker exited".to_string())),
        }
    }

    pub async fn cpu_stop(&self) -> Result<Value, BrowserError> {
        let active = self
            .recordings
            .cpu
            .lock()
            .await
            .take()
            .ok_or_else(|| BrowserError::Protocol("no active CPU profile".to_string()))?;
        let _ = active.stop_tx.send(());
        let (art, duration_ms) = tokio::time::timeout(Duration::from_secs(12), active.done_rx)
            .await
            .map_err(|_| BrowserError::WebSocket("timed out stopping CPU profiler".to_string()))?
            .map_err(|_| BrowserError::WebSocket("cpu worker dropped".to_string()))?
            .map_err(BrowserError::Protocol)?;
        Ok(json!({
            "recording": false,
            "durationMs": (duration_ms * 100.0).round() / 100.0,
            "file": art,
        }))
    }

    pub fn cpu_analyze(&self, file_id: &str, limit: usize) -> Result<Value, BrowserError> {
        let art = self
            .recordings
            .get_artifact(file_id)
            .ok_or_else(|| BrowserError::Protocol(format!("CPU artifact `{file_id}` not found")))?;
        let raw = fs::read_to_string(&art.path)?;
        let profile: Value = serde_json::from_str(&raw).map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let nodes = profile["nodes"].as_array().cloned().unwrap_or_default();
        let samples = profile["samples"].as_array().cloned().unwrap_or_default();
        let deltas = profile["timeDeltas"].as_array().cloned().unwrap_or_default();

        let mut hit_us: HashMap<u64, f64> = HashMap::new();
        for (idx, sample) in samples.iter().enumerate() {
            if let Some(id) = sample.as_u64() {
                let d = deltas.get(idx).and_then(Value::as_f64).unwrap_or(1000.0).max(0.0);
                *hit_us.entry(id).or_insert(0.0) += d;
            }
        }
        let mut funcs: Vec<Value> = nodes
            .iter()
            .filter_map(|n| {
                let id = n["id"].as_u64()?;
                let us = hit_us.get(&id).copied().unwrap_or(0.0);
                if us <= 0.0 {
                    return None;
                }
                let cf = &n["callFrame"];
                let name = cf["functionName"].as_str().filter(|s| !s.is_empty()).unwrap_or("(anonymous)");
                Some(json!({
                    "name": name,
                    "url": cf["url"].as_str().unwrap_or(""),
                    "line": cf["lineNumber"].as_i64().unwrap_or(0) + 1,
                    "selfMs": ((us / 1000.0) * 100.0).round() / 100.0,
                }))
            })
            .collect();
        funcs.sort_by(|a, b| {
            b["selfMs"]
                .as_f64()
                .unwrap_or(0.0)
                .partial_cmp(&a["selfMs"].as_f64().unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        funcs.truncate(limit.clamp(1, 100));
        let duration_ms = (profile["endTime"].as_f64().unwrap_or(0.0)
            - profile["startTime"].as_f64().unwrap_or(0.0))
            / 1000.0;
        Ok(json!({
            "file": art,
            "durationMs": (duration_ms.max(0.0) * 100.0).round() / 100.0,
            "functions": funcs,
        }))
    }

    pub async fn heap_snapshot(&self, tab_id: Option<&str>) -> Result<BrowserArtifact, BrowserError> {
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("heap snapshots are not supported for native tabs".into()));
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let (mut ws, _) = connect_async(&ws_url)
            .await
            .map_err(|e| BrowserError::WebSocket(e.to_string()))?;
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        ws.send(WsMessage::Text(
            json!({
                "id": seq,
                "method": "HeapProfiler.takeHeapSnapshot",
                "params": { "reportProgress": false }
            })
            .to_string(),
        ))
        .await
        .map_err(|e| BrowserError::WebSocket(e.to_string()))?;

        let mut chunks = String::new();
        let deadline = tokio::time::sleep(Duration::from_secs(20));
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                _ = &mut deadline => return Err(BrowserError::WebSocket("heap snapshot timed out".to_string())),
                msg = ws.next() => {
                    let Some(Ok(WsMessage::Text(text))) = msg else { break; };
                    let Ok(val) = serde_json::from_str::<Value>(&text) else { continue; };
                    if val.get("method").and_then(Value::as_str) == Some("HeapProfiler.addHeapSnapshotChunk") {
                        if let Some(chunk) = val.pointer("/params/chunk").and_then(Value::as_str) {
                            if chunks.len() + chunk.len() <= 64 * 1024 * 1024 {
                                chunks.push_str(chunk);
                            }
                        }
                    } else if val.get("id").and_then(Value::as_u64) == Some(seq) {
                        break;
                    }
                }
            }
        }
        if chunks.is_empty() {
            return Err(BrowserError::Protocol("heap snapshot returned empty data".to_string()));
        }
        let _ = fs::create_dir_all(&self.screenshots_dir);
        let name = format!("heap-{}.heapsnapshot", now_ms());
        let path = self.screenshots_dir.join(&name);
        fs::write(&path, chunks.as_bytes())?;
        Ok(self.recordings.record_artifact(path, name, "application/json", "heap"))
    }

    pub fn heap_summary(&self, file_id: &str, limit: usize) -> Result<Value, BrowserError> {
        let parsed = self.parse_heap(file_id)?;
        let mut classes: HashMap<String, (u64, u64)> = HashMap::new();
        let mut total_bytes = 0u64;
        for node in &parsed.nodes {
            total_bytes += node.self_bytes;
            let e = classes.entry(node.name.clone()).or_insert((0, 0));
            e.0 += 1;
            e.1 += node.self_bytes;
        }
        let mut list: Vec<Value> = classes
            .into_iter()
            .map(|(name, (count, bytes))| json!({ "name": name, "count": count, "bytes": bytes }))
            .collect();
        list.sort_by(|a, b| b["bytes"].as_u64().cmp(&a["bytes"].as_u64()));
        list.truncate(limit.clamp(1, 200));
        Ok(json!({
            "nodes": parsed.nodes.len(),
            "edges": parsed.edge_count,
            "selfBytes": total_bytes,
            "classes": list,
        }))
    }

    pub fn heap_query(&self, file_id: &str, name: &str, limit: usize) -> Result<Value, BrowserError> {
        let parsed = self.parse_heap(file_id)?;
        let needle = name.trim().to_ascii_lowercase();
        let mut matches: Vec<Value> = parsed
            .nodes
            .into_iter()
            .filter(|n| needle.is_empty() || n.name.to_ascii_lowercase().contains(&needle))
            .map(|n| {
                json!({
                    "id": n.id,
                    "name": n.name,
                    "type": n.kind,
                    "selfBytes": n.self_bytes,
                    "edgeCount": n.edge_count,
                })
            })
            .collect();
        matches.sort_by(|a, b| b["selfBytes"].as_u64().cmp(&a["selfBytes"].as_u64()));
        let cap = limit.clamp(1, 200);
        let truncated = matches.len() > cap;
        matches.truncate(cap);
        Ok(json!({ "nodes": matches, "truncated": truncated }))
    }

    pub fn heap_object(&self, file_id: &str, object_id: u64, limit: usize) -> Result<Value, BrowserError> {
        let parsed = self.parse_heap(file_id)?;
        let Some(node) = parsed.nodes.iter().find(|n| n.id == object_id) else {
            return Err(BrowserError::Protocol(format!("object `{object_id}` not found")));
        };
        let cap = limit.clamp(1, 100);
        let refs: Vec<Value> = parsed
            .references
            .get(&node.index)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .take(cap)
            .collect();
        let retainers: Vec<Value> = parsed
            .retainers
            .get(&node.index)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .take(cap)
            .collect();
        Ok(json!({
            "node": {
                "id": node.id,
                "name": node.name,
                "type": node.kind,
                "selfBytes": node.self_bytes,
                "edgeCount": node.edge_count,
            },
            "references": refs,
            "retainers": retainers,
        }))
    }

    pub fn heap_compare(&self, before_id: &str, after_id: &str, limit: usize) -> Result<Value, BrowserError> {
        let a = self.parse_heap(before_id)?;
        let b = self.parse_heap(after_id)?;
        let mut map_a: HashMap<String, (i64, i64)> = HashMap::new();
        for n in &a.nodes {
            let e = map_a.entry(n.name.clone()).or_insert((0, 0));
            e.0 += 1;
            e.1 += n.self_bytes as i64;
        }
        let mut map_b: HashMap<String, (i64, i64)> = HashMap::new();
        for n in &b.nodes {
            let e = map_b.entry(n.name.clone()).or_insert((0, 0));
            e.0 += 1;
            e.1 += n.self_bytes as i64;
        }
        let mut keys: Vec<String> = map_a.keys().chain(map_b.keys()).cloned().collect();
        keys.sort();
        keys.dedup();
        let mut deltas: Vec<Value> = keys
            .into_iter()
            .filter_map(|k| {
                let (ca, ba) = map_a.get(&k).copied().unwrap_or((0, 0));
                let (cb, bb) = map_b.get(&k).copied().unwrap_or((0, 0));
                let cd = cb - ca;
                let bd = bb - ba;
                (cd != 0 || bd != 0).then(|| json!({ "name": k, "countDelta": cd, "bytesDelta": bd }))
            })
            .collect();
        deltas.sort_by(|x, y| y["bytesDelta"].as_i64().cmp(&x["bytesDelta"].as_i64()));
        deltas.truncate(limit.clamp(1, 200));
        Ok(json!({ "classes": deltas }))
    }

    fn parse_heap(&self, file_id: &str) -> Result<ParsedHeap, BrowserError> {
        let art = self
            .recordings
            .get_artifact(file_id)
            .ok_or_else(|| BrowserError::Protocol(format!("heap artifact `{file_id}` not found")))?;
        let raw = fs::read_to_string(&art.path)?;
        let val: Value = serde_json::from_str(&raw).map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let strings = val["strings"].as_array().cloned().unwrap_or_default();
        let node_fields = val.pointer("/snapshot/meta/node_fields").and_then(Value::as_array).cloned().unwrap_or_default();
        let node_types = val.pointer("/snapshot/meta/node_types/0").and_then(Value::as_array).cloned().unwrap_or_default();
        let edge_fields = val.pointer("/snapshot/meta/edge_fields").and_then(Value::as_array).cloned().unwrap_or_default();
        let nodes_raw = val["nodes"].as_array().cloned().unwrap_or_default();
        let edges_raw = val["edges"].as_array().cloned().unwrap_or_default();

        let stride = node_fields.len().max(1);
        let e_stride = edge_fields.len().max(1);
        let f_idx = |arr: &[Value], name: &str| arr.iter().position(|x| x.as_str() == Some(name)).unwrap_or(0);
        let t_off = f_idx(&node_fields, "type");
        let n_off = f_idx(&node_fields, "name");
        let id_off = f_idx(&node_fields, "id");
        let s_off = f_idx(&node_fields, "self_size");
        let ec_off = f_idx(&node_fields, "edge_count");
        let en_off = f_idx(&edge_fields, "name_or_index");
        let eto_off = f_idx(&edge_fields, "to_node");

        let mut nodes = Vec::with_capacity(nodes_raw.len() / stride);
        let mut cursor = 0usize;
        while cursor + stride <= nodes_raw.len() {
            let ty_idx = nodes_raw[cursor + t_off].as_u64().unwrap_or(0) as usize;
            let nm_idx = nodes_raw[cursor + n_off].as_u64().unwrap_or(0) as usize;
            nodes.push(HeapNode {
                index: cursor,
                id: nodes_raw[cursor + id_off].as_u64().unwrap_or(0),
                kind: node_types.get(ty_idx).and_then(Value::as_str).unwrap_or("object").to_string(),
                name: strings.get(nm_idx).and_then(Value::as_str).unwrap_or("(unknown)").to_string(),
                self_bytes: nodes_raw[cursor + s_off].as_u64().unwrap_or(0),
                edge_count: nodes_raw[cursor + ec_off].as_u64().unwrap_or(0) as usize,
            });
            cursor += stride;
        }

        let by_idx: HashMap<usize, &HeapNode> = nodes.iter().map(|n| (n.index, n)).collect();
        let mut references: HashMap<usize, Vec<Value>> = HashMap::new();
        let mut retainers: HashMap<usize, Vec<Value>> = HashMap::new();
        let mut e_cursor = 0usize;
        for n in &nodes {
            for _ in 0..n.edge_count {
                if e_cursor + e_stride > edges_raw.len() {
                    break;
                }
                let nm = edges_raw[e_cursor + en_off].as_u64().unwrap_or(0) as usize;
                let to = edges_raw[e_cursor + eto_off].as_u64().unwrap_or(0) as usize;
                let edge_name = strings.get(nm).and_then(Value::as_str).unwrap_or("").to_string();
                if let Some(target) = by_idx.get(&to) {
                    let rlist = references.entry(n.index).or_default();
                    if rlist.len() < 50 {
                        rlist.push(json!({
                            "name": edge_name,
                            "node": { "id": target.id, "name": target.name, "type": target.kind, "selfBytes": target.self_bytes }
                        }));
                    }
                    let tlist = retainers.entry(target.index).or_default();
                    if tlist.len() < 50 {
                        tlist.push(json!({
                            "name": edge_name,
                            "node": { "id": n.id, "name": n.name, "type": n.kind, "selfBytes": n.self_bytes }
                        }));
                    }
                }
                e_cursor += e_stride;
            }
        }

        Ok(ParsedHeap {
            nodes,
            edge_count: edges_raw.len() / e_stride,
            references,
            retainers,
        })
    }

    pub async fn audit_page(&self, tab_id: Option<&str>) -> Result<Value, BrowserError> {
        let script = r#"(() => {
            const failures = [];
            let a11y = 100, seo = 100, bp = 100;
            const addFail = (cat, id, title, desc, pen) => {
              failures.push({ id, category: cat, title, description: desc });
              if (cat === 'accessibility') a11y = Math.max(0, a11y - pen);
              if (cat === 'seo') seo = Math.max(0, seo - pen);
              if (cat === 'best-practices') bp = Math.max(0, bp - pen);
            };
            const html = document.documentElement;
            if (!html.getAttribute('lang')) addFail('accessibility', 'html-has-lang', 'Missing lang attribute on <html>', 'Screen readers need document language.', 12);
            const imgsNoAlt = [...document.querySelectorAll('img')].filter(i => !i.hasAttribute('alt'));
            if (imgsNoAlt.length) addFail('accessibility', 'image-alt', `${imgsNoAlt.length} image(s) missing alt text`, 'Provide alt attributes on meaningful images.', Math.min(25, imgsNoAlt.length * 6));
            const btnsNoName = [...document.querySelectorAll('button,a[href]')].filter(el => !(el.innerText || el.getAttribute('aria-label') || el.getAttribute('title') || el.querySelector('img[alt]'))?.trim());
            if (btnsNoName.length) addFail('accessibility', 'interactive-name', `${btnsNoName.length} control(s) without accessible name`, 'Add visible text or aria-label.', Math.min(25, btnsNoName.length * 6));
            const inputsNoLabel = [...document.querySelectorAll('input:not([type=hidden]):not([type=submit]):not([type=button]),textarea,select')].filter(el => !el.getAttribute('aria-label') && !(el.labels && el.labels.length));
            if (inputsNoLabel.length) addFail('accessibility', 'label', `${inputsNoLabel.length} form field(s) missing label`, 'Associate <label> or aria-label.', Math.min(20, inputsNoLabel.length * 5));
            if (!document.title || !document.title.trim()) addFail('seo', 'document-title', 'Missing <title>', 'Pages should define a descriptive title.', 25);
            const desc = document.querySelector('meta[name="description"]');
            if (!desc || !desc.getAttribute('content')?.trim()) addFail('seo', 'meta-description', 'Missing meta description', 'Helps search engines summarize the page.', 18);
            const vp = document.querySelector('meta[name="viewport"]');
            if (!vp) addFail('seo', 'viewport', 'Missing viewport meta tag', 'Required for responsive mobile rendering.', 20);
            const h1 = document.querySelectorAll('h1').length;
            if (h1 === 0) addFail('seo', 'heading-h1', 'No <h1> heading found', 'Use a primary heading to structure content.', 10);
            if (!document.doctype) addFail('best-practices', 'doctype', 'Missing DOCTYPE', 'Prevents quirks-mode rendering issues.', 15);
            const mixed = location.protocol === 'https:' ? [...document.querySelectorAll('img[src^="http://"],script[src^="http://"]')].length : 0;
            if (mixed > 0) addFail('best-practices', 'mixed-content', `${mixed} insecure HTTP subresource(s)`, 'Use HTTPS for all subresources.', 25);
            const errs = (window.__onethyConsole || []).filter(e => e.level === 'error').length;
            if (errs > 0) addFail('best-practices', 'console-errors', `${errs} console error(s) recorded`, 'Resolve runtime JavaScript errors.', Math.min(25, errs * 8));
            return {
              url: location.href,
              title: document.title,
              scores: [
                { id: 'accessibility', title: 'Accessibility', score: a11y },
                { id: 'seo', title: 'SEO', score: seo },
                { id: 'best-practices', title: 'Best Practices', score: bp }
              ],
              failures
            };
        })()"#;
        let res = self.evaluate(script, tab_id).await?;
        let report = res["result"]["value"].clone();
        let _ = fs::create_dir_all(&self.screenshots_dir);
        let name = format!("audit-{}.json", now_ms());
        let path = self.screenshots_dir.join(&name);
        let _ = fs::write(&path, serde_json::to_vec_pretty(&report).unwrap_or_default());
        let art = self.recordings.record_artifact(path, name, "application/json", "audit");
        Ok(json!({
            "report": report,
            "file": art,
        }))
    }
}

struct HeapNode {
    index: usize,
    id: u64,
    kind: String,
    name: String,
    self_bytes: u64,
    edge_count: usize,
}

struct ParsedHeap {
    nodes: Vec<HeapNode>,
    edge_count: usize,
    references: HashMap<usize, Vec<Value>>,
    retainers: HashMap<usize, Vec<Value>>,
}

fn flatten_frame_tree(node: &Value, parent_id: Option<&str>, out: &mut Vec<Value>) {
    if let Some(frame) = node.get("frame") {
        let id = frame["id"].as_str().unwrap_or("").to_string();
        out.push(json!({
            "id": id,
            "parentID": parent_id,
            "url": frame["url"].as_str().unwrap_or(""),
            "name": frame["name"].as_str().unwrap_or(""),
        }));
        if let Some(children) = node.get("childFrames").and_then(Value::as_array) {
            for child in children {
                flatten_frame_tree(child, Some(&id), out);
            }
        }
    }
}
