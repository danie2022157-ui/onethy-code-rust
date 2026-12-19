use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use onethy_protocol::{BrowserStatus, BrowserTab};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

#[derive(Debug, Error)]
pub enum BrowserError {
    #[error("no Chromium-based browser executable (Edge, Chrome, or Brave) was found")]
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BookmarkEntry {
    pub id: String,
    pub title: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub title: String,
    pub url: String,
    pub visited_at: u64,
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
    child: Child,
    cdp_url: String,
}

pub struct BrowserManager {
    client: reqwest::Client,
    profile_dir: PathBuf,
    screenshots_dir: PathBuf,
    bookmarks_path: PathBuf,
    state: Mutex<Option<LaunchedBrowser>>,
    active_tab_id: RwLock<Option<String>>,
    viewport: RwLock<(u32, u32)>,
    zoom: RwLock<f64>,
    bookmarks: RwLock<Vec<BookmarkEntry>>,
    history: RwLock<Vec<HistoryEntry>>,
    handoff: RwLock<Option<Value>>,
    next_id: AtomicU64,
}

impl Default for BrowserManager {
    fn default() -> Self {
        Self::new_default()
    }
}

const TELEMETRY_SCRIPT: &str = r#"(() => {
  if (window.__onethyTelemetryInstalled) return;
  window.__onethyTelemetryInstalled = true;
  window.__onethyConsole = window.__onethyConsole || [];
  window.__onethyNet = window.__onethyNet || [];
  const pushLog = (level, args) => {
    try {
      const text = args.map(a => {
        if (typeof a === 'string') return a;
        try { return JSON.stringify(a); } catch (_) { return String(a); }
      }).join(' ').slice(0, 1000);
      window.__onethyConsole.push({ level, text, ts: Date.now() });
      if (window.__onethyConsole.length > 200) window.__onethyConsole.shift();
    } catch (_) {}
  };
  for (const level of ['log', 'info', 'warn', 'error']) {
    const orig = console[level];
    console[level] = (...args) => {
      pushLog(level, args);
      if (orig) return orig.apply(console, args);
    };
  }
  window.addEventListener('error', (e) => {
    pushLog('error', [e.message || 'Script error', e.filename ? `${e.filename}:${e.lineno}` : '']);
  });
  window.addEventListener('unhandledrejection', (e) => {
    pushLog('error', ['UnhandledPromiseRejection:', e.reason?.message || String(e.reason)]);
  });
  const origFetch = window.fetch;
  if (origFetch) {
    window.fetch = async (...args) => {
      const started = performance.now();
      const url = typeof args[0] === 'string' ? args[0] : (args[0]?.url || '');
      const method = (args[1]?.method || (typeof args[0] === 'object' ? args[0]?.method : '') || 'GET').toUpperCase();
      try {
        const res = await origFetch.apply(this, args);
        window.__onethyNet.push({ url: String(url).slice(0, 500), method, status: res.status, durationMs: Math.round(performance.now() - started), type: 'fetch', ts: Date.now() });
        if (window.__onethyNet.length > 200) window.__onethyNet.shift();
        return res;
      } catch (err) {
        window.__onethyNet.push({ url: String(url).slice(0, 500), method, status: 0, error: String(err), durationMs: Math.round(performance.now() - started), type: 'fetch', ts: Date.now() });
        if (window.__onethyNet.length > 200) window.__onethyNet.shift();
        throw err;
      }
    };
  }
})();"#;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn normalize_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return "about:blank".to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return trimmed.to_string();
    }
    if lower.starts_with("localhost")
        || lower.starts_with("127.0.0.1")
        || lower.starts_with("[::1]")
    {
        return format!("http://{trimmed}");
    }
    if trimmed.contains(' ') || !trimmed.contains('.') {
        let encoded = trimmed
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    (b as char).to_string()
                }
                b' ' => "+".to_string(),
                other => format!("%{other:02X}"),
            })
            .collect::<String>();
        return format!("https://www.google.com/search?q={encoded}");
    }
    format!("https://{trimmed}")
}

pub fn selector_for_target(target: &str) -> String {
    let trimmed = target.trim();
    let stripped = trimmed.strip_prefix('@').unwrap_or(trimmed);
    if let Some(digits) = stripped.strip_prefix('e') {
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            return format!("[data-onethy-ref=\"e{digits}\"]");
        }
    }
    trimmed.to_string()
}

fn load_bookmarks(path: &PathBuf) -> Vec<BookmarkEntry> {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_bookmarks(path: &PathBuf, items: &[BookmarkEntry]) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json_str) = serde_json::to_string_pretty(items) {
        let _ = fs::write(path, json_str);
    }
}

impl BrowserManager {
    pub fn new_default() -> Self {
        let base = dirs::data_local_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("onethycode");
        let bookmarks_path = base.join("browser-bookmarks.json");
        let bookmarks = load_bookmarks(&bookmarks_path);
        Self {
            client: reqwest::Client::new(),
            profile_dir: base.join("browser-profile"),
            screenshots_dir: base.join("screenshots"),
            bookmarks_path,
            state: Mutex::new(None),
            active_tab_id: RwLock::new(None),
            viewport: RwLock::new((1280, 800)),
            zoom: RwLock::new(1.0),
            bookmarks: RwLock::new(bookmarks),
            history: RwLock::new(Vec::new()),
            handoff: RwLock::new(None),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn discover_executable() -> Option<PathBuf> {
        for var in ["ONETHY_BROWSER_BIN", "ONETHY_BROWSER_PATH", "CHROME_PATH"] {
            if let Ok(explicit) = std::env::var(var) {
                let path = PathBuf::from(explicit);
                if path.is_file() {
                    return Some(path);
                }
            }
        }

        let mut candidates = Vec::new();
        if cfg!(windows) {
            for var in ["PROGRAMFILES(X86)", "PROGRAMFILES", "LOCALAPPDATA"] {
                if let Ok(root) = std::env::var(var) {
                    candidates.push(PathBuf::from(&root).join("Microsoft/Edge/Application/msedge.exe"));
                    candidates.push(PathBuf::from(&root).join("Google/Chrome/Application/chrome.exe"));
                    candidates.push(
                        PathBuf::from(&root)
                            .join("BraveSoftware/Brave-Browser/Application/brave.exe"),
                    );
                }
            }
        } else if cfg!(target_os = "macos") {
            candidates.push(PathBuf::from(
                "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            ));
            candidates.push(PathBuf::from(
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            ));
            candidates.push(PathBuf::from(
                "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            ));
        } else {
            for bin in [
                "microsoft-edge",
                "google-chrome",
                "chromium",
                "chromium-browser",
                "brave-browser",
            ] {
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

        let (vw, vh) = self.get_viewport();
        let mut cmd = Command::new(&exe);
        cmd.arg(format!("--remote-debugging-port={port}"))
            .arg(format!("--user-data-dir={}", self.profile_dir.display()))
            .arg(format!("--window-size={vw},{vh}"))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-background-networking")
            .arg("--disable-blink-features=AutomationControlled")
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let headless = std::env::var("ONETHY_BROWSER_HEADLESS")
            .map(|v| v != "0" && !v.eq_ignore_ascii_case("false"))
            .unwrap_or(true);
        if headless {
            cmd.arg("--headless=new");
        }

        let child = cmd.spawn()?;
        let cdp_url = format!("http://127.0.0.1:{port}");

        for _ in 0..50 {
            if self.ping_cdp(&cdp_url).await {
                *guard = Some(LaunchedBrowser {
                    child,
                    cdp_url: cdp_url.clone(),
                });
                return Ok(cdp_url);
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }

        Err(BrowserError::Http(format!(
            "timed out waiting for CDP on {cdp_url}"
        )))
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

    async fn resolve_target(
        &self,
        cdp_url: &str,
        tab_id: Option<&str>,
    ) -> Result<CdpTarget, BrowserError> {
        let mut targets = self.fetch_targets(cdp_url).await?;
        if let Some(wanted) = tab_id {
            if let Some(found) = targets.into_iter().find(|t| t.id == wanted) {
                return Ok(found);
            }
            return Err(BrowserError::Protocol(format!("tab `{wanted}` not found")));
        }
        let active = self.active_tab_id();
        if let Some(ref aid) = active {
            if let Some(pos) = targets.iter().position(|t| &t.id == aid) {
                return Ok(targets.remove(pos));
            }
        }
        if let Some(first) = targets.drain(..).next() {
            if let Ok(mut guard) = self.active_tab_id.write() {
                *guard = Some(first.id.clone());
            }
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
        if let Ok(mut guard) = self.active_tab_id.write() {
            *guard = Some(created.id.clone());
        }
        Ok(created)
    }

    pub fn active_tab_id(&self) -> Option<String> {
        self.active_tab_id.read().ok().and_then(|g| g.clone())
    }

    pub fn get_viewport(&self) -> (u32, u32) {
        self.viewport.read().map(|g| *g).unwrap_or((1280, 800))
    }

    pub fn get_zoom(&self) -> f64 {
        self.zoom.read().map(|g| *g).unwrap_or(1.0)
    }

    pub fn set_zoom(&self, zoom: f64) {
        if let Ok(mut g) = self.zoom.write() {
            *g = zoom.clamp(0.5, 3.0);
        }
    }

    fn record_history(&self, url: &str, title: &str) {
        if url.is_empty() || url == "about:blank" {
            return;
        }
        if let Ok(mut h) = self.history.write() {
            h.retain(|e| e.url != url);
            h.insert(
                0,
                HistoryEntry {
                    title: if title.is_empty() {
                        url.to_string()
                    } else {
                        title.to_string()
                    },
                    url: url.to_string(),
                    visited_at: now_ms(),
                },
            );
            h.truncate(100);
        }
    }

    pub fn history_list(&self) -> Vec<HistoryEntry> {
        self.history.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn bookmarks_list(&self) -> Vec<BookmarkEntry> {
        self.bookmarks.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn bookmarks_toggle(&self, url: &str, title: &str) -> Vec<BookmarkEntry> {
        let normalized = normalize_url(url);
        let list = if let Ok(mut g) = self.bookmarks.write() {
            if let Some(pos) = g.iter().position(|b| b.url == normalized) {
                g.remove(pos);
            } else {
                g.insert(
                    0,
                    BookmarkEntry {
                        id: format!("bm_{}", uuid::Uuid::new_v4().simple()),
                        title: if title.trim().is_empty() {
                            normalized.clone()
                        } else {
                            title.trim().to_string()
                        },
                        url: normalized,
                    },
                );
            }
            save_bookmarks(&self.bookmarks_path, &g);
            g.clone()
        } else {
            Vec::new()
        };
        list
    }

    pub fn request_handoff(&self, reason: &str, message: &str, tab_id: Option<&str>) -> Value {
        let val = json!({
            "id": format!("ho_{}", uuid::Uuid::new_v4().simple()),
            "reason": reason,
            "message": message,
            "tabID": tab_id,
            "createdAt": now_ms(),
        });
        if let Ok(mut g) = self.handoff.write() {
            *g = Some(val.clone());
        }
        val
    }

    pub fn resolve_handoff(&self, _note: Option<&str>) {
        if let Ok(mut g) = self.handoff.write() {
            *g = None;
        }
    }

    pub fn current_handoff(&self) -> Option<Value> {
        self.handoff.read().ok().and_then(|g| g.clone())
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

    pub async fn new_tab(&self, url: Option<&str>) -> Result<BrowserTab, BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target_url = normalize_url(url.unwrap_or("about:blank"));
        let created: CdpTarget = self
            .client
            .put(format!("{cdp_url}/json/new?about:blank"))
            .send()
            .await
            .map_err(|e| BrowserError::Http(e.to_string()))?
            .json()
            .await
            .map_err(|e| BrowserError::Http(e.to_string()))?;
        if let Ok(mut guard) = self.active_tab_id.write() {
            *guard = Some(created.id.clone());
        }
        if target_url != "about:blank" {
            return self.navigate(&target_url, Some(&created.id)).await;
        }
        if let Some(ref ws_url) = created.ws_url {
            let _ = self
                .cdp_call(
                    ws_url,
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": TELEMETRY_SCRIPT }),
                )
                .await;
        }
        Ok(BrowserTab {
            id: created.id,
            title: created.title,
            url: created.url,
        })
    }

    pub async fn select_tab(&self, tab_id: &str) -> Result<BrowserTab, BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let _ = self
            .client
            .get(format!("{cdp_url}/json/activate/{tab_id}"))
            .send()
            .await;
        let target = self.resolve_target(&cdp_url, Some(tab_id)).await?;
        if let Ok(mut guard) = self.active_tab_id.write() {
            *guard = Some(target.id.clone());
        }
        Ok(BrowserTab {
            id: target.id,
            title: target.title,
            url: target.url,
        })
    }

    pub async fn close_tab(&self, tab_id: Option<&str>) -> Result<Vec<BrowserTab>, BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let _ = self
            .client
            .get(format!("{cdp_url}/json/close/{}", target.id))
            .send()
            .await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        let remaining = self.list_tabs().await.unwrap_or_default();
        if let Ok(mut guard) = self.active_tab_id.write() {
            if guard.as_deref() == Some(target.id.as_str()) {
                *guard = remaining.first().map(|t| t.id.clone());
            }
        }
        Ok(remaining)
    }

    pub async fn close_browser(&self) {
        let mut guard = self.state.lock().await;
        if let Some(mut launched) = guard.take() {
            let _ = launched.child.kill().await;
        }
        if let Ok(mut active) = self.active_tab_id.write() {
            *active = None;
        }
    }

    async fn install_telemetry(&self, ws_url: &str) {
        let _ = self
            .cdp_call(
                ws_url,
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": TELEMETRY_SCRIPT }),
            )
            .await;
        let _ = self
            .cdp_call(
                ws_url,
                "Runtime.evaluate",
                json!({ "expression": TELEMETRY_SCRIPT, "returnByValue": true }),
            )
            .await;
    }

    pub async fn navigate(
        &self,
        url: &str,
        tab_id: Option<&str>,
    ) -> Result<BrowserTab, BrowserError> {
        let normalized = normalize_url(url);
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .clone()
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let _ = self.cdp_call(&ws_url, "Page.enable", json!({})).await;
        let _ = self
            .cdp_call(
                &ws_url,
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": TELEMETRY_SCRIPT }),
            )
            .await;
        let _ = self
            .cdp_call(&ws_url, "Page.navigate", json!({ "url": normalized }))
            .await?;
        tokio::time::sleep(Duration::from_millis(450)).await;

        let updated = self
            .resolve_target(&cdp_url, Some(&target.id))
            .await
            .unwrap_or(target);
        if let Some(ref updated_ws) = updated.ws_url {
            self.install_telemetry(updated_ws).await;
        }
        let final_url = if updated.url.is_empty() {
            normalized
        } else {
            updated.url
        };
        if let Ok(mut guard) = self.active_tab_id.write() {
            *guard = Some(updated.id.clone());
        }
        self.record_history(&final_url, &updated.title);
        Ok(BrowserTab {
            id: updated.id,
            title: updated.title,
            url: final_url,
        })
    }

    pub async fn go_back(&self, tab_id: Option<&str>) -> Result<BrowserTab, BrowserError> {
        self.history_step(-1, tab_id).await
    }

    pub async fn go_forward(&self, tab_id: Option<&str>) -> Result<BrowserTab, BrowserError> {
        self.history_step(1, tab_id).await
    }

    async fn history_step(
        &self,
        delta: isize,
        tab_id: Option<&str>,
    ) -> Result<BrowserTab, BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .clone()
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let hist = self
            .cdp_call(&ws_url, "Page.getNavigationHistory", json!({}))
            .await?;
        let idx = hist["currentIndex"].as_i64().unwrap_or(0) as isize;
        let next_idx = idx + delta;
        if next_idx >= 0 {
            if let Some(entry_id) = hist["entries"]
                .as_array()
                .and_then(|arr| arr.get(next_idx as usize))
                .and_then(|e| e["id"].as_i64())
            {
                let _ = self
                    .cdp_call(
                        &ws_url,
                        "Page.navigateToHistoryEntry",
                        json!({ "entryId": entry_id }),
                    )
                    .await;
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
        let updated = self
            .resolve_target(&cdp_url, Some(&target.id))
            .await
            .unwrap_or(target);
        Ok(BrowserTab {
            id: updated.id,
            title: updated.title,
            url: updated.url,
        })
    }

    pub async fn reload(&self, tab_id: Option<&str>) -> Result<BrowserTab, BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .clone()
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let _ = self.cdp_call(&ws_url, "Page.reload", json!({})).await?;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let updated = self
            .resolve_target(&cdp_url, Some(&target.id))
            .await
            .unwrap_or(target);
        Ok(BrowserTab {
            id: updated.id,
            title: updated.title,
            url: updated.url,
        })
    }

    pub async fn stop(&self, tab_id: Option<&str>) -> Result<(), BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let _ = self.cdp_call(&ws_url, "Page.stopLoading", json!({})).await?;
        Ok(())
    }

    pub async fn evaluate(
        &self,
        expression: &str,
        tab_id: Option<&str>,
    ) -> Result<Value, BrowserError> {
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

    pub async fn evaluate_on_ref(
        &self,
        expression: &str,
        target_ref: Option<&str>,
        tab_id: Option<&str>,
    ) -> Result<Value, BrowserError> {
        if let Some(r) = target_ref {
            let sel = serde_json::to_string(&selector_for_target(r))
                .map_err(|e| BrowserError::Protocol(e.to_string()))?;
            let wrapped = format!(
                "(() => {{ const el = document.querySelector({sel}); if (!el) return {{ error: 'element_not_found' }}; return ({expression})(el); }})()"
            );
            return self.evaluate(&wrapped, tab_id).await;
        }
        let expr_trimmed = expression.trim();
        let is_fn = expr_trimmed.starts_with("function")
            || expr_trimmed.starts_with('(')
            || expr_trimmed.starts_with("async ");
        if is_fn && expr_trimmed.contains("=>") {
            return self.evaluate(&format!("({expr_trimmed})()"), tab_id).await;
        }
        self.evaluate(expression, tab_id).await
    }

    pub async fn snapshot(&self, tab_id: Option<&str>) -> Result<String, BrowserError> {
        self.snapshot_with_depth(tab_id, 10).await
    }

    pub async fn snapshot_with_depth(
        &self,
        tab_id: Option<&str>,
        _depth: u32,
    ) -> Result<String, BrowserError> {
        let script = r#"(() => {
          document.querySelectorAll('[data-onethy-ref]').forEach(el => el.removeAttribute('data-onethy-ref'));
          const refs = [];
          const nodes = document.querySelectorAll('a,button,input,select,textarea,[role="button"],[role="link"],[role="textbox"],[role="checkbox"],[role="tab"],[contenteditable="true"],h1,h2,h3,label');
          let i = 1;
          for (const el of nodes) {
            if (i > 150) break;
            const rect = el.getBoundingClientRect();
            const style = getComputedStyle(el);
            if (style.display === 'none' || style.visibility === 'hidden' || (rect.width === 0 && rect.height === 0)) continue;
            const ref = 'e' + i;
            el.setAttribute('data-onethy-ref', ref);
            const tag = el.tagName.toLowerCase();
            const role = el.getAttribute('role') || tag;
            const text = (el.innerText || el.value || el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.getAttribute('title') || '').trim().replace(/\s+/g, ' ').slice(0, 100);
            const id = el.id ? '#' + el.id : '';
            const cls = typeof el.className === 'string' && el.className.trim() ? '.' + el.className.trim().split(/\s+/).slice(0, 2).join('.') : '';
            refs.push({
              ref,
              tag,
              role,
              text,
              selector: id || `${tag}${cls}`,
              placeholder: el.getAttribute('placeholder') || undefined,
              href: tag === 'a' ? (el.getAttribute('href') || undefined) : undefined,
              rect: { x: Math.round(rect.x), y: Math.round(rect.y), w: Math.round(rect.width), h: Math.round(rect.height) }
            });
            i++;
          }
          return JSON.stringify({ title: document.title, url: location.href, count: refs.length, refs }, null, 2);
        })()"#;
        let res = self.evaluate(script, tab_id).await?;
        Ok(res
            .get("result")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .unwrap_or("{}")
            .to_string())
    }

    pub async fn find_text(&self, query: &str, tab_id: Option<&str>) -> Result<Value, BrowserError> {
        let q = serde_json::to_string(query).map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let script = format!(
            r#"(() => {{
                const needle = {q}.toLowerCase();
                const matches = [];
                const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
                let node;
                while ((node = walker.nextNode()) && matches.length < 30) {{
                    const t = (node.nodeValue || '').trim();
                    if (t && t.toLowerCase().includes(needle)) {{
                        const el = node.parentElement;
                        matches.push({{ text: t.slice(0, 140), ref: el?.getAttribute('data-onethy-ref') || null, tag: el?.tagName?.toLowerCase() || '' }});
                    }}
                }}
                return {{ query: {q}, count: matches.length, matches }};
            }})()"#
        );
        let res = self.evaluate(&script, tab_id).await?;
        Ok(res
            .get("result")
            .and_then(|r| r.get("value"))
            .cloned()
            .unwrap_or_else(|| json!({ "query": query, "count": 0, "matches": [] })))
    }

    pub async fn click(&self, selector: &str, tab_id: Option<&str>) -> Result<String, BrowserError> {
        self.click_advanced(selector, false, "left", tab_id).await
    }

    pub async fn click_advanced(
        &self,
        target: &str,
        double_click: bool,
        button: &str,
        tab_id: Option<&str>,
    ) -> Result<String, BrowserError> {
        let sel = serde_json::to_string(&selector_for_target(target))
            .map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let coord_script = format!(
            "(() => {{ const el = document.querySelector({sel}); if (!el) return null; el.scrollIntoView({{ block: 'center', inline: 'center' }}); const r = el.getBoundingClientRect(); return {{ x: r.left + r.width / 2, y: r.top + r.height / 2 }}; }})()"
        );
        let coord_res = self.evaluate(&coord_script, tab_id).await?;
        if let Some(pt) = coord_res
            .get("result")
            .and_then(|r| r.get("value"))
            .filter(|v| !v.is_null())
        {
            let x = pt["x"].as_f64().unwrap_or(0.0);
            let y = pt["y"].as_f64().unwrap_or(0.0);
            let clicks = if double_click { 2 } else { 1 };
            let _ = self
                .mouse_event("mousePressed", x, y, button, clicks, 0.0, 0.0, tab_id)
                .await;
            let _ = self
                .mouse_event("mouseReleased", x, y, button, clicks, 0.0, 0.0, tab_id)
                .await;
            return Ok("clicked".to_string());
        }
        Ok("not_found".to_string())
    }

    pub async fn hover(&self, target: &str, tab_id: Option<&str>) -> Result<String, BrowserError> {
        let sel = serde_json::to_string(&selector_for_target(target))
            .map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let script = format!(
            "(() => {{ const el = document.querySelector({sel}); if (!el) return null; el.scrollIntoView({{ block: 'center' }}); const r = el.getBoundingClientRect(); return {{ x: r.left + r.width / 2, y: r.top + r.height / 2 }}; }})()"
        );
        let res = self.evaluate(&script, tab_id).await?;
        if let Some(pt) = res
            .get("result")
            .and_then(|r| r.get("value"))
            .filter(|v| !v.is_null())
        {
            let x = pt["x"].as_f64().unwrap_or(0.0);
            let y = pt["y"].as_f64().unwrap_or(0.0);
            self.mouse_event("mouseMoved", x, y, "none", 0, 0.0, 0.0, tab_id)
                .await?;
            return Ok("hovered".to_string());
        }
        Ok("not_found".to_string())
    }

    pub async fn drag(
        &self,
        start_target: &str,
        end_target: &str,
        tab_id: Option<&str>,
    ) -> Result<String, BrowserError> {
        let s1 = serde_json::to_string(&selector_for_target(start_target))
            .map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let s2 = serde_json::to_string(&selector_for_target(end_target))
            .map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let script = format!(
            "(() => {{ const a = document.querySelector({s1}); const b = document.querySelector({s2}); if (!a || !b) return null; const ra = a.getBoundingClientRect(); const rb = b.getBoundingClientRect(); return {{ x1: ra.left + ra.width/2, y1: ra.top + ra.height/2, x2: rb.left + rb.width/2, y2: rb.top + rb.height/2 }}; }})()"
        );
        let res = self.evaluate(&script, tab_id).await?;
        if let Some(pt) = res
            .get("result")
            .and_then(|r| r.get("value"))
            .filter(|v| !v.is_null())
        {
            let x1 = pt["x1"].as_f64().unwrap_or(0.0);
            let y1 = pt["y1"].as_f64().unwrap_or(0.0);
            let x2 = pt["x2"].as_f64().unwrap_or(0.0);
            let y2 = pt["y2"].as_f64().unwrap_or(0.0);
            self.mouse_event("mouseMoved", x1, y1, "none", 0, 0.0, 0.0, tab_id)
                .await?;
            self.mouse_event("mousePressed", x1, y1, "left", 1, 0.0, 0.0, tab_id)
                .await?;
            self.mouse_event("mouseMoved", x2, y2, "left", 1, 0.0, 0.0, tab_id)
                .await?;
            self.mouse_event("mouseReleased", x2, y2, "left", 1, 0.0, 0.0, tab_id)
                .await?;
            return Ok("dragged".to_string());
        }
        Ok("not_found".to_string())
    }

    pub async fn type_text(
        &self,
        selector: &str,
        text: &str,
        tab_id: Option<&str>,
    ) -> Result<String, BrowserError> {
        self.type_advanced(selector, text, false, tab_id).await
    }

    pub async fn type_advanced(
        &self,
        target: &str,
        text: &str,
        submit: bool,
        tab_id: Option<&str>,
    ) -> Result<String, BrowserError> {
        let sel = serde_json::to_string(&selector_for_target(target))
            .map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let txt = serde_json::to_string(text).map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let script = format!(
            "(() => {{ const el = document.querySelector({sel}); if (!el) return 'not_found'; el.scrollIntoView({{ block: 'center' }}); el.focus(); const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set || Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')?.set; if (el.isContentEditable) {{ el.textContent = {txt}; }} else if (setter && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA')) {{ setter.call(el, {txt}); }} else {{ el.value = {txt}; }} el.dispatchEvent(new Event('input', {{ bubbles: true }})); el.dispatchEvent(new Event('change', {{ bubbles: true }})); return 'typed'; }})()"
        );
        let res = self.evaluate(&script, tab_id).await?;
        let status = res
            .get("result")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        if status == "typed" && submit {
            let _ = self.press_key("Enter", tab_id).await;
        }
        Ok(status)
    }

    pub async fn fill_form(
        &self,
        fields: &[Value],
        tab_id: Option<&str>,
    ) -> Result<Value, BrowserError> {
        let mut results = Vec::new();
        for field in fields {
            let target = field["ref"]
                .as_str()
                .or_else(|| field["selector"].as_str())
                .unwrap_or("");
            let ftype = field["type"].as_str().unwrap_or("textbox");
            let status = match ftype {
                "checkbox" | "radio" => {
                    let checked = field["value"].as_bool().unwrap_or(true);
                    let sel = serde_json::to_string(&selector_for_target(target))
                        .map_err(|e| BrowserError::Protocol(e.to_string()))?;
                    let script = format!(
                        "(() => {{ const el = document.querySelector({sel}); if (!el) return 'not_found'; if (el.checked !== {checked}) el.click(); return 'updated'; }})()"
                    );
                    let r = self.evaluate(&script, tab_id).await?;
                    r["result"]["value"].as_str().unwrap_or("ok").to_string()
                }
                "combobox" => {
                    let v = field["value"].as_str().unwrap_or("").to_string();
                    self.select_option(target, &[v], tab_id).await?
                }
                _ => {
                    let v = field["value"].as_str().unwrap_or("");
                    self.type_advanced(target, v, false, tab_id).await?
                }
            };
            results.push(json!({ "ref": target, "status": status }));
        }
        Ok(json!({ "filled": results }))
    }

    pub async fn select_option(
        &self,
        target: &str,
        values: &[String],
        tab_id: Option<&str>,
    ) -> Result<String, BrowserError> {
        let sel = serde_json::to_string(&selector_for_target(target))
            .map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let vals = serde_json::to_string(values).map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let script = format!(
            "(() => {{ const el = document.querySelector({sel}); if (!el) return 'not_found'; const wanted = new Set({vals}); for (const opt of el.options) {{ opt.selected = wanted.has(opt.value) || wanted.has(opt.text); }} el.dispatchEvent(new Event('change', {{ bubbles: true }})); return 'selected'; }})()"
        );
        let res = self.evaluate(&script, tab_id).await?;
        Ok(res["result"]["value"]
            .as_str()
            .unwrap_or("unknown")
            .to_string())
    }

    pub async fn press_key(&self, key: &str, tab_id: Option<&str>) -> Result<(), BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let (code, vk, text) = match key {
            "Enter" => ("Enter", 13, Some("\r")),
            "Backspace" => ("Backspace", 8, None),
            "Tab" => ("Tab", 9, None),
            "Escape" => ("Escape", 27, None),
            "ArrowLeft" => ("ArrowLeft", 37, None),
            "ArrowUp" => ("ArrowUp", 38, None),
            "ArrowRight" => ("ArrowRight", 39, None),
            "ArrowDown" => ("ArrowDown", 40, None),
            "Delete" => ("Delete", 46, None),
            "Home" => ("Home", 36, None),
            "End" => ("End", 35, None),
            "PageUp" => ("PageUp", 33, None),
            "PageDown" => ("PageDown", 34, None),
            " " | "Space" => ("Space", 32, Some(" ")),
            other => (other, 0, (other.chars().count() == 1).then_some(other)),
        };
        let mut down = json!({ "type": "keyDown", "key": key, "code": code, "windowsVirtualKeyCode": vk });
        if let Some(t) = text {
            down["text"] = Value::String(t.to_string());
        }
        let _ = self.cdp_call(&ws_url, "Input.dispatchKeyEvent", down).await?;
        let _ = self
            .cdp_call(
                &ws_url,
                "Input.dispatchKeyEvent",
                json!({ "type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk }),
            )
            .await?;
        Ok(())
    }

    pub async fn insert_text(&self, text: &str, tab_id: Option<&str>) -> Result<(), BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let _ = self
            .cdp_call(&ws_url, "Input.insertText", json!({ "text": text }))
            .await?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn mouse_event(
        &self,
        kind: &str,
        x: f64,
        y: f64,
        button: &str,
        click_count: i32,
        delta_x: f64,
        delta_y: f64,
        tab_id: Option<&str>,
    ) -> Result<(), BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let mut params = json!({
            "type": kind,
            "x": x,
            "y": y,
            "button": button,
            "clickCount": click_count,
        });
        if kind == "mouseWheel" {
            params["deltaX"] = json!(delta_x);
            params["deltaY"] = json!(delta_y);
        }
        let _ = self
            .cdp_call(&ws_url, "Input.dispatchMouseEvent", params)
            .await?;
        Ok(())
    }

    pub async fn scroll(
        &self,
        direction: &str,
        amount: i32,
        tab_id: Option<&str>,
    ) -> Result<Value, BrowserError> {
        let script = match direction {
            "up" => format!("window.scrollBy(0, -{amount}); ({{ x: scrollX, y: scrollY }})"),
            "top" => "window.scrollTo(0, 0); ({ x: scrollX, y: scrollY })".to_string(),
            "bottom" => "window.scrollTo(0, document.body.scrollHeight); ({ x: scrollX, y: scrollY })".to_string(),
            _ => format!("window.scrollBy(0, {amount}); ({{ x: scrollX, y: scrollY }})"),
        };
        let res = self.evaluate(&script, tab_id).await?;
        Ok(res["result"]["value"].clone())
    }

    pub async fn wait_for(
        &self,
        text: Option<&str>,
        text_gone: Option<&str>,
        seconds: f64,
        tab_id: Option<&str>,
    ) -> Result<String, BrowserError> {
        let max_secs = seconds.clamp(0.1, 30.0);
        if text.is_none() && text_gone.is_none() {
            tokio::time::sleep(Duration::from_secs_f64(max_secs)).await;
            return Ok(format!("waited {max_secs:.1}s"));
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(max_secs);
        while tokio::time::Instant::now() < deadline {
            let res = self.evaluate("document.body?.innerText || ''", tab_id).await?;
            let body = res["result"]["value"].as_str().unwrap_or("");
            let ok_appear = text.map(|t| body.contains(t)).unwrap_or(true);
            let ok_gone = text_gone.map(|t| !body.contains(t)).unwrap_or(true);
            if ok_appear && ok_gone {
                return Ok("condition_met".to_string());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Ok("timeout".to_string())
    }

    pub async fn screenshot(&self, tab_id: Option<&str>) -> Result<PathBuf, BrowserError> {
        let bytes = self.screenshot_bytes(tab_id, "png", 90, false).await?;
        fs::create_dir_all(&self.screenshots_dir)?;
        let out = self
            .screenshots_dir
            .join(format!("shot-{}.png", uuid::Uuid::new_v4()));
        fs::write(&out, bytes)?;
        Ok(out)
    }

    pub async fn screenshot_bytes(
        &self,
        tab_id: Option<&str>,
        format: &str,
        quality: u8,
        full_page: bool,
    ) -> Result<Vec<u8>, BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let mut params = json!({ "format": format });
        if format == "jpeg" || format == "webp" {
            params["quality"] = json!(quality.clamp(10, 100));
        }
        if full_page {
            params["captureBeyondViewport"] = json!(true);
        }
        let result = self
            .cdp_call(&ws_url, "Page.captureScreenshot", params)
            .await?;
        let b64 = result
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| BrowserError::Protocol("missing base64 screenshot data".to_string()))?;
        STANDARD
            .decode(b64)
            .map_err(|e| BrowserError::Protocol(e.to_string()))
    }

    pub async fn pdf_save(
        &self,
        tab_id: Option<&str>,
        landscape: bool,
        print_background: bool,
    ) -> Result<PathBuf, BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let result = self
            .cdp_call(
                &ws_url,
                "Page.printToPDF",
                json!({ "landscape": landscape, "printBackground": print_background }),
            )
            .await?;
        let b64 = result
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| BrowserError::Protocol("missing base64 pdf data".to_string()))?;
        let bytes = STANDARD
            .decode(b64)
            .map_err(|e| BrowserError::Protocol(e.to_string()))?;
        fs::create_dir_all(&self.screenshots_dir)?;
        let out = self
            .screenshots_dir
            .join(format!("page-{}.pdf", uuid::Uuid::new_v4()));
        fs::write(&out, bytes)?;
        Ok(out)
    }

    pub async fn console_messages(
        &self,
        tab_id: Option<&str>,
        only_errors: bool,
    ) -> Result<Vec<Value>, BrowserError> {
        let script = if only_errors {
            "(window.__onethyConsole || []).filter(e => e.level === 'error')"
        } else {
            "(window.__onethyConsole || [])"
        };
        let res = self.evaluate(script, tab_id).await?;
        Ok(res["result"]["value"]
            .as_array()
            .cloned()
            .unwrap_or_default())
    }

    pub async fn network_requests(
        &self,
        tab_id: Option<&str>,
        url_contains: Option<&str>,
    ) -> Result<Vec<Value>, BrowserError> {
        let filter = serde_json::to_string(url_contains.unwrap_or(""))
            .map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let script = format!(
            r#"(() => {{
                const f = {filter}.toLowerCase();
                const resEntries = (performance.getEntriesByType('resource') || []).slice(-100).map(e => ({{
                    url: e.name,
                    method: 'GET',
                    type: e.initiatorType || 'resource',
                    durationMs: Math.round(e.duration || 0),
                    status: e.responseStatus || 200
                }}));
                const netEntries = (window.__onethyNet || []);
                const all = [...netEntries, ...resEntries].slice(-120);
                return f ? all.filter(x => (x.url || '').toLowerCase().includes(f)) : all;
            }})()"#
        );
        let res = self.evaluate(&script, tab_id).await?;
        Ok(res["result"]["value"]
            .as_array()
            .cloned()
            .unwrap_or_default())
    }

    pub async fn get_storage(&self, tab_id: Option<&str>) -> Result<Value, BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .clone()
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let cookies = self
            .cdp_call(&ws_url, "Network.getCookies", json!({}))
            .await
            .map(|v| v["cookies"].clone())
            .unwrap_or_else(|_| json!([]));
        let web_storage = self
            .evaluate(
                "({ localStorage: Object.entries(localStorage), sessionStorage: Object.entries(sessionStorage) })",
                Some(&target.id),
            )
            .await
            .map(|v| v["result"]["value"].clone())
            .unwrap_or_else(|_| json!({}));
        Ok(json!({
            "cookies": cookies,
            "localStorage": web_storage["localStorage"],
            "sessionStorage": web_storage["sessionStorage"],
        }))
    }

    pub async fn clear_site_data(&self, tab_id: Option<&str>) -> Result<(), BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .clone()
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let _ = self
            .cdp_call(&ws_url, "Network.clearBrowserCookies", json!({}))
            .await;
        let _ = self
            .evaluate("localStorage.clear(); sessionStorage.clear(); true", Some(&target.id))
            .await;
        Ok(())
    }

    pub async fn set_viewport(
        &self,
        width: u32,
        height: u32,
        mobile: bool,
        tab_id: Option<&str>,
    ) -> Result<(), BrowserError> {
        let w = width.clamp(280, 3840);
        let h = height.clamp(200, 2160);
        if let Ok(mut g) = self.viewport.write() {
            *g = (w, h);
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let _ = self
            .cdp_call(
                &ws_url,
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": w,
                    "height": h,
                    "deviceScaleFactor": 1,
                    "mobile": mobile,
                }),
            )
            .await?;
        Ok(())
    }

    pub async fn handle_dialog(
        &self,
        accept: bool,
        prompt_text: Option<&str>,
        tab_id: Option<&str>,
    ) -> Result<(), BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let mut params = json!({ "accept": accept });
        if let Some(txt) = prompt_text {
            params["promptText"] = json!(txt);
        }
        let _ = self
            .cdp_call(&ws_url, "Page.handleJavaScriptDialog", params)
            .await?;
        Ok(())
    }

    pub async fn file_upload(
        &self,
        target: &str,
        paths: &[String],
        tab_id: Option<&str>,
    ) -> Result<String, BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let tab = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = tab
            .ws_url
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let doc = self.cdp_call(&ws_url, "DOM.getDocument", json!({})).await?;
        let root_id = doc["root"]["nodeId"].as_u64().unwrap_or(1);
        let sel = selector_for_target(target);
        let node = self
            .cdp_call(
                &ws_url,
                "DOM.querySelector",
                json!({ "nodeId": root_id, "selector": sel }),
            )
            .await?;
        let node_id = node["nodeId"].as_u64().unwrap_or(0);
        if node_id == 0 {
            return Ok("not_found".to_string());
        }
        let _ = self
            .cdp_call(
                &ws_url,
                "DOM.setFileInputFiles",
                json!({ "nodeId": node_id, "files": paths }),
            )
            .await?;
        Ok("uploaded".to_string())
    }

    pub async fn inspect_at(
        &self,
        x: f64,
        y: f64,
        tab_id: Option<&str>,
    ) -> Result<Value, BrowserError> {
        let script = format!(
            r#"(() => {{
                const el = document.elementFromPoint({x}, {y});
                if (!el) return null;
                let ref = el.getAttribute('data-onethy-ref');
                if (!ref) {{
                    const existing = document.querySelectorAll('[data-onethy-ref]').length;
                    ref = 'e' + (existing + 1);
                    el.setAttribute('data-onethy-ref', ref);
                }}
                const r = el.getBoundingClientRect();
                const tag = el.tagName.toLowerCase();
                const id = el.id ? '#' + el.id : '';
                const classes = typeof el.className === 'string' && el.className.trim() ? el.className.trim().split(/\s+/).slice(0, 3).join('.') : '';
                return {{
                    ref,
                    tag,
                    id: el.id || '',
                    classes,
                    selector: id || (classes ? `${{tag}}.${{classes}}` : tag),
                    text: (el.innerText || el.value || '').trim().slice(0, 200),
                    html: (el.outerHTML || '').slice(0, 400),
                    rect: {{ x: Math.round(r.x), y: Math.round(r.y), w: Math.round(r.width), h: Math.round(r.height) }}
                }};
            }})()"#
        );
        let res = self.evaluate(&script, tab_id).await?;
        Ok(res["result"]["value"].clone())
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

    #[test]
    fn normalizes_urls_and_selectors() {
        assert_eq!(normalize_url(""), "about:blank");
        assert_eq!(normalize_url("localhost:3000"), "http://localhost:3000");
        assert_eq!(normalize_url("127.0.0.1:5173/app"), "http://127.0.0.1:5173/app");
        assert_eq!(normalize_url("github.com"), "https://github.com");
        assert_eq!(normalize_url("https://example.com"), "https://example.com");
        assert!(normalize_url("rust cdp browser").starts_with("https://www.google.com/search?q="));
        assert_eq!(selector_for_target("@e12"), "[data-onethy-ref=\"e12\"]");
        assert_eq!(selector_for_target("e3"), "[data-onethy-ref=\"e3\"]");
        assert_eq!(selector_for_target("#submit"), "#submit");
    }

    #[test]
    fn bookmarks_toggle_adds_and_removes() {
        let bm_path = std::env::temp_dir().join(format!("onethy-bm-{}.json", uuid::Uuid::new_v4()));
        let mgr = BrowserManager {
            client: reqwest::Client::new(),
            profile_dir: std::env::temp_dir(),
            screenshots_dir: std::env::temp_dir(),
            bookmarks_path: bm_path.clone(),
            state: Mutex::new(None),
            active_tab_id: RwLock::new(None),
            viewport: RwLock::new((1280, 800)),
            zoom: RwLock::new(1.0),
            bookmarks: RwLock::new(Vec::new()),
            history: RwLock::new(Vec::new()),
            handoff: RwLock::new(None),
            next_id: AtomicU64::new(1),
        };
        let added = mgr.bookmarks_toggle("localhost:3000", "App");
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].url, "http://localhost:3000");
        let removed = mgr.bookmarks_toggle("http://localhost:3000", "App");
        assert!(removed.is_empty());
        let _ = fs::remove_file(bm_path);
    }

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
        let ws_url = format!("ws://{addr}");
        let res = mgr
            .cdp_call(&ws_url, "Runtime.evaluate", json!({ "expression": "'ok'" }))
            .await
            .expect("cdp");
        assert_eq!(res["result"]["value"], "rust-cdp-ok");
    }
}
