use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use onethy_protocol::{BrowserStatus, BrowserTab};
use serde::Deserialize;
use serde_json::{json, Value};
use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use thiserror::Error;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

#[derive(Debug, Error)]
pub enum BrowserError {
    #[error("no Chromium-based browser executable (Edge or Chrome) was found")]
    ExecutableNotFound,
    #[error("cdp http error: {0}")]
    Http(String),
    #[error("cdp websocket error: {0}")]
    WebSocket(String),
    #[error("cdp protocol error: {0}")]
    Protocol(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Deserialize)]
struct CdpTarget {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(rename = "webSocketDebuggerUrl", default)]
    ws_url: Option<String>,
}

struct LaunchedBrowser {
    _child: Child,
    cdp_url: String,
}

pub struct BrowserManager {
    client: reqwest::Client,
    profile_dir: PathBuf,
    screenshots_dir: PathBuf,
    state: Mutex<Option<LaunchedBrowser>>,
    next_id: AtomicU64,
}

impl Default for BrowserManager {
    fn default() -> Self {
        Self::new_default()
    }
}

impl BrowserManager {
    pub fn new_default() -> Self {
        let base = dirs::data_local_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("onethycode");
        Self {
            client: reqwest::Client::new(),
            profile_dir: base.join("browser-profile"),
            screenshots_dir: base.join("screenshots"),
            state: Mutex::new(None),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn discover_executable() -> Option<PathBuf> {
        if let Ok(explicit) = std::env::var("ONETHY_BROWSER_BIN") {
            let path = PathBuf::from(explicit);
            if path.is_file() {
                return Some(path);
            }
        }

        let mut candidates = Vec::new();
        if cfg!(windows) {
            for var in ["PROGRAMFILES(X86)", "PROGRAMFILES", "LOCALAPPDATA"] {
                if let Ok(root) = std::env::var(var) {
                    candidates.push(PathBuf::from(&root).join("Microsoft/Edge/Application/msedge.exe"));
                    candidates.push(PathBuf::from(&root).join("Google/Chrome/Application/chrome.exe"));
                }
            }
        } else if cfg!(target_os = "macos") {
            candidates.push(PathBuf::from("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"));
            candidates.push(PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"));
        } else {
            for bin in ["microsoft-edge", "google-chrome", "chromium", "chromium-browser"] {
                candidates.push(PathBuf::from("/usr/bin").join(bin));
            }
        }

        candidates.into_iter().find(|p| p.is_file())
    }

    fn external_cdp_url() -> Option<String> {
        std::env::var("ONETHY_CDP_URL")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
    }

    async fn ensure_cdp_url(&self) -> Result<String, BrowserError> {
        if let Some(external) = Self::external_cdp_url() {
            return Ok(external);
        }

        let mut guard = self.state.lock().await;
        if let Some(launched) = guard.as_ref() {
            if self.ping_cdp(&launched.cdp_url).await {
                return Ok(launched.cdp_url.clone());
            }
            *guard = None;
        }

        let exe = Self::discover_executable().ok_or(BrowserError::ExecutableNotFound)?;
        let port = pick_ephemeral_port()?;
        fs::create_dir_all(&self.profile_dir)?;

        let mut cmd = Command::new(&exe);
        cmd.arg(format!("--remote-debugging-port={port}"))
            .arg(format!("--user-data-dir={}", self.profile_dir.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-background-networking")
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let headless = std::env::var("ONETHY_BROWSER_HEADLESS")
            .map(|v| v != "0" && v.to_lowercase() != "false")
            .unwrap_or(false);
        if headless {
            cmd.arg("--headless=new");
        }

        let child = cmd.spawn()?;
        let cdp_url = format!("http://127.0.0.1:{port}");

        for _ in 0..40 {
            if self.ping_cdp(&cdp_url).await {
                *guard = Some(LaunchedBrowser {
                    _child: child,
                    cdp_url: cdp_url.clone(),
                });
                return Ok(cdp_url);
            }
            tokio::time::sleep(Duration::from_millis(125)).await;
        }

        Err(BrowserError::Http(format!("timed out waiting for CDP on {cdp_url}")))
    }

    async fn ping_cdp(&self, cdp_url: &str) -> bool {
        self.client
            .get(format!("{cdp_url}/json/version"))
            .timeout(Duration::from_millis(600))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    }

    async fn fetch_targets(&self, cdp_url: &str) -> Result<Vec<CdpTarget>, BrowserError> {
        let targets: Vec<CdpTarget> = self
            .client
            .get(format!("{cdp_url}/json/list"))
            .send()
            .await
            .map_err(|e| BrowserError::Http(e.to_string()))?
            .json()
            .await
            .map_err(|e| BrowserError::Http(e.to_string()))?;
        Ok(targets.into_iter().filter(|t| t.kind == "page").collect())
    }

    async fn resolve_target(&self, cdp_url: &str, tab_id: Option<&str>) -> Result<CdpTarget, BrowserError> {
        let mut targets = self.fetch_targets(cdp_url).await?;
        if let Some(wanted) = tab_id {
            if let Some(found) = targets.into_iter().find(|t| t.id == wanted) {
                return Ok(found);
            }
            return Err(BrowserError::Protocol(format!("tab `{wanted}` not found")));
        }
        if let Some(first) = targets.drain(..).next() {
            return Ok(first);
        }
        let created: CdpTarget = self
            .client
            .put(format!("{cdp_url}/json/new?about:blank"))
            .send()
            .await
            .map_err(|e| BrowserError::Http(e.to_string()))?
            .json()
            .await
            .map_err(|e| BrowserError::Http(e.to_string()))?;
        Ok(created)
    }

    pub async fn status(&self) -> BrowserStatus {
        let exe = Self::discover_executable();
        let external = Self::external_cdp_url();
        let guard = self.state.lock().await;
        let running_url = external.or_else(|| guard.as_ref().map(|b| b.cdp_url.clone()));
        drop(guard);

        let (running, tab_count, cdp_url) = match running_url {
            Some(url) if self.ping_cdp(&url).await => {
                let count = self.fetch_targets(&url).await.map(|t| t.len()).unwrap_or(0);
                (true, count, Some(url))
            }
            _ => (false, 0, None),
        };

        BrowserStatus {
            available: exe.is_some() || cdp_url.is_some(),
            running,
            executable: exe.map(|p| p.display().to_string()),
            cdp_url,
            tab_count,
        }
    }

    pub async fn list_tabs(&self) -> Result<Vec<BrowserTab>, BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let targets = self.fetch_targets(&cdp_url).await?;
        Ok(targets
            .into_iter()
            .map(|t| BrowserTab {
                id: t.id,
                title: t.title,
                url: t.url,
            })
            .collect())
    }

    pub async fn navigate(&self, url: &str, tab_id: Option<&str>) -> Result<BrowserTab, BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .clone()
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let _ = self.cdp_call(&ws_url, "Page.enable", json!({})).await;
        let _ = self.cdp_call(&ws_url, "Page.navigate", json!({ "url": url })).await?;
        tokio::time::sleep(Duration::from_millis(350)).await;

        let updated = self
            .resolve_target(&cdp_url, Some(&target.id))
            .await
            .unwrap_or(target);
        Ok(BrowserTab {
            id: updated.id,
            title: updated.title,
            url: if updated.url.is_empty() {
                url.to_string()
            } else {
                updated.url
            },
        })
    }

    pub async fn evaluate(&self, expression: &str, tab_id: Option<&str>) -> Result<Value, BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        self.cdp_call(
            &ws_url,
            "Runtime.evaluate",
            json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }),
        )
        .await
    }

    pub async fn snapshot(&self, tab_id: Option<&str>) -> Result<String, BrowserError> {
        let script = r#"(() => {
          const items = [];
          const nodes = document.querySelectorAll('a,button,input,select,textarea,[role="button"],h1,h2,h3');
          let i = 0;
          for (const el of nodes) {
            if (i >= 80) break;
            const tag = el.tagName.toLowerCase();
            const text = (el.innerText || el.value || el.getAttribute('aria-label') || el.getAttribute('placeholder') || '').trim().replace(/\s+/g, ' ').slice(0, 80);
            const id = el.id ? '#' + el.id : '';
            const cls = typeof el.className === 'string' && el.className.trim() ? '.' + el.className.trim().split(/\s+/).slice(0, 2).join('.') : '';
            items.push(`${tag}${id}${cls}${text ? ' -> "' + text + '"' : ''}`);
            i++;
          }
          return JSON.stringify({ title: document.title, url: location.href, elements: items }, null, 2);
        })()"#;
        let res = self.evaluate(script, tab_id).await?;
        Ok(res
            .get("result")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .unwrap_or("{}")
            .to_string())
    }

    pub async fn click(&self, selector: &str, tab_id: Option<&str>) -> Result<String, BrowserError> {
        let selector_json = serde_json::to_string(selector).map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let script = format!(
            "(() => {{ const el = document.querySelector({selector_json}); if (!el) return 'not_found'; el.click(); return 'clicked'; }})()"
        );
        let res = self.evaluate(&script, tab_id).await?;
        Ok(res
            .get("result")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string())
    }

    pub async fn type_text(
        &self,
        selector: &str,
        text: &str,
        tab_id: Option<&str>,
    ) -> Result<String, BrowserError> {
        let sel = serde_json::to_string(selector).map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let txt = serde_json::to_string(text).map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let script = format!(
            "(() => {{ const el = document.querySelector({sel}); if (!el) return 'not_found'; el.focus(); el.value = {txt}; el.dispatchEvent(new Event('input', {{ bubbles: true }})); el.dispatchEvent(new Event('change', {{ bubbles: true }})); return 'typed'; }})()"
        );
        let res = self.evaluate(&script, tab_id).await?;
        Ok(res
            .get("result")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string())
    }

    pub async fn screenshot(&self, tab_id: Option<&str>) -> Result<PathBuf, BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let result = self
            .cdp_call(&ws_url, "Page.captureScreenshot", json!({ "format": "png" }))
            .await?;
        let b64 = result
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| BrowserError::Protocol("missing base64 screenshot data".to_string()))?;
        let bytes = STANDARD
            .decode(b64)
            .map_err(|e| BrowserError::Protocol(e.to_string()))?;
        fs::create_dir_all(&self.screenshots_dir)?;
        let out = self
            .screenshots_dir
            .join(format!("shot-{}.png", uuid::Uuid::new_v4()));
        fs::write(&out, bytes)?;
        Ok(out)
    }

    pub async fn cdp_call(
        &self,
        ws_url: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, BrowserError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (mut ws, _) = connect_async(ws_url)
            .await
            .map_err(|e| BrowserError::WebSocket(e.to_string()))?;
        let payload = json!({ "id": id, "method": method, "params": params });
        ws.send(WsMessage::Text(payload.to_string()))
            .await
            .map_err(|e| BrowserError::WebSocket(e.to_string()))?;

        let deadline = tokio::time::sleep(Duration::from_secs(15));
        tokio::pin!(deadline);

        loop {
            tokio::select! {
                _ = &mut deadline => {
                    return Err(BrowserError::WebSocket(format!("CDP call `{method}` timed out")));
                }
                msg = ws.next() => {
                    let Some(Ok(frame)) = msg else {
                        return Err(BrowserError::WebSocket("CDP websocket closed".to_string()));
                    };
                    if let WsMessage::Text(text) = frame {
                        let Ok(val) = serde_json::from_str::<Value>(&text) else {
                            continue;
                        };
                        if val.get("id").and_then(Value::as_u64) != Some(id) {
                            continue;
                        }
                        if let Some(err) = val.get("error") {
                            return Err(BrowserError::Protocol(err.to_string()));
                        }
                        return Ok(val.get("result").cloned().unwrap_or(Value::Null));
                    }
                }
            }
        }
    }
}

fn pick_ephemeral_port() -> Result<u16, BrowserError> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener as TokioListener;
    use tokio_tungstenite::accept_async;

    #[tokio::test]
    async fn cdp_call_exchanges_json_rpc_over_websocket() {
        let listener = TokioListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");

        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut ws = accept_async(stream).await.expect("ws");
            if let Some(Ok(WsMessage::Text(req))) = ws.next().await {
                let parsed: Value = serde_json::from_str(&req).expect("json");
                let id = parsed["id"].as_u64().expect("id");
                let reply = match parsed["method"].as_str() {
                    Some("Runtime.evaluate") => {
                        json!({ "id": id, "result": { "result": { "value": "rust-cdp-ok" } } })
                    }
                    Some("Page.navigate") => {
                        json!({ "id": id, "result": { "frameId": "f1" } })
                    }
                    _ => json!({ "id": id, "result": {} }),
                };
                ws.send(WsMessage::Text(reply.to_string())).await.expect("send");
            }
        });

        let mgr = BrowserManager::new_default();
        let res = mgr
            .cdp_call(
                &format!("ws://{addr}"),
                "Runtime.evaluate",
                json!({ "expression": "1+1" }),
            )
            .await
            .expect("cdp call");
        assert_eq!(res["result"]["value"], "rust-cdp-ok");
    }
}
