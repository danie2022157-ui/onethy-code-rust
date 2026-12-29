pub mod access;
pub mod advanced;
pub mod cdp_hub;
#[cfg(windows)]
pub mod native_engine;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use onethy_protocol::{BrowserStatus, BrowserTab};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryEntry {
    pub title: String,
    pub url: String,
    pub visited_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrowserProfile {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub ephemeral: bool,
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
    child: Option<Child>,
    cdp_url: String,
    uses_primary_profile: bool,
}

pub struct BrowserManager {
    client: reqwest::Client,
    profile_dir: PathBuf,
    profiles_root: PathBuf,
    profiles_path: PathBuf,
    screenshots_dir: PathBuf,
    bookmarks_path: PathBuf,
    history_path: PathBuf,
    state: Mutex<Option<LaunchedBrowser>>,
    #[cfg(windows)]
    native_tabs: Mutex<Option<native_engine::NativeTabs>>,
    #[cfg(windows)]
    native_foreground_revision: AtomicU64,
    active_tab_id: RwLock<Option<String>>,
    active_profile: RwLock<String>,
    incognito_dir: RwLock<Option<PathBuf>>,
    profiles: RwLock<Vec<BrowserProfile>>,
    allowed_file_roots: RwLock<Vec<PathBuf>>,
    viewport: RwLock<(u32, u32)>,
    dpr: RwLock<f64>,
    zoom: RwLock<f64>,
    color_scheme: RwLock<String>,
    throttle: RwLock<String>,
    control_mode: RwLock<String>,
    timeline: RwLock<Vec<Value>>,
    recording: RwLock<bool>,
    mocks: RwLock<Vec<Value>>,
    nav_flags: RwLock<(bool, bool)>,
    bookmarks: RwLock<Vec<BookmarkEntry>>,
    history: RwLock<Vec<HistoryEntry>>,
    handoff: RwLock<Option<Value>>,
    pub access: access::AccessState,
    pub recordings: std::sync::Arc<advanced::RecordingState>,
    pub hub: std::sync::Arc<cdp_hub::CdpHub>,
    next_id: AtomicU64,
}

impl Default for BrowserManager {
    fn default() -> Self {
        Self::new_default()
    }
}

const TELEMETRY_SCRIPT: &str = r##"(() => {
  if (window.__onethyTelemetryInstalled) return;
  window.__onethyTelemetryInstalled = true;
  window.__onethyConsole = window.__onethyConsole || [];
  window.__onethyNet = window.__onethyNet || [];
  window.__onethyMocks = window.__onethyMocks || [];
  window.__onethyRecordedSteps = window.__onethyRecordedSteps || [];
  let __onethyNetSeq = 1;

  const redactHeaders = (headers) => {
    const out = [];
    const deny = new Set(['authorization', 'cookie', 'set-cookie', 'x-api-key', 'proxy-authorization']);
    try {
      for (const [k, v] of headers) {
        out.push({ name: String(k), value: deny.has(String(k).toLowerCase()) ? '<redacted>' : String(v).slice(0, 500) });
      }
    } catch (_) {}
    return out;
  };

  const pushLog = (level, args) => {
    try {
      const norm = level === 'warn' ? 'warning' : level;
      const text = args.map(a => {
        if (typeof a === 'string') return a;
        try { return JSON.stringify(a); } catch (_) { return String(a); }
      }).join(' ').slice(0, 1200);
      window.__onethyConsole.push({ id: 'c_' + Date.now() + '_' + Math.random().toString(36).slice(2, 6), level: norm, text, ts: Date.now() });
      if (window.__onethyConsole.length > 250) window.__onethyConsole.shift();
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

  const pushNet = (entry) => {
    window.__onethyNet.push(entry);
    if (window.__onethyNet.length > 200) window.__onethyNet.shift();
  };

  const findMock = (url) => {
    const mocks = window.__onethyMocks || [];
    for (let i = mocks.length - 1; i >= 0; i--) {
      const m = mocks[i];
      if (m && m.urlPattern && String(url).includes(m.urlPattern)) return m;
    }
    return null;
  };

  const origFetch = window.fetch;
  if (origFetch) {
    window.fetch = async (...args) => {
      const id = 'req_' + (__onethyNetSeq++);
      const started = performance.now();
      const input = args[0];
      const init = args[1] || {};
      const url = String(typeof input === 'string' ? input : (input?.url || ''));
      const method = String(init.method || (typeof input === 'object' ? input?.method : '') || 'GET').toUpperCase();
      let requestHeaders = [];
      try {
        const hdr = new Headers(init.headers || (typeof input === 'object' ? input?.headers : undefined) || {});
        requestHeaders = redactHeaders(hdr.entries());
      } catch (_) {}
      let requestBody = '';
      try {
        if (typeof init.body === 'string') requestBody = init.body.slice(0, 6000);
      } catch (_) {}

      const mock = findMock(url);
      if (mock) {
        const res = new Response(mock.body ?? '{}', {
          status: Number(mock.status) || 200,
          headers: { 'content-type': mock.contentType || 'application/json', 'x-onethy-mock': '1' }
        });
        pushNet({
          id, url: url.slice(0, 600), method, status: res.status,
          durationMs: 1, type: 'fetch (mock)', mocked: true, ts: Date.now(),
          requestHeaders, responseHeaders: [{ name: 'content-type', value: mock.contentType || 'application/json' }, { name: 'x-onethy-mock', value: '1' }],
          requestBody: requestBody ? { state: 'text', text: requestBody } : { state: 'empty' },
          responseBody: { state: 'text', text: String(mock.body ?? '').slice(0, 12000) }
        });
        return res;
      }

      try {
        const res = await origFetch.apply(this, args);
        const responseHeaders = redactHeaders(res.headers.entries());
        const rec = {
          id, url: url.slice(0, 600), method, status: res.status,
          durationMs: Math.round(performance.now() - started), type: 'fetch', ts: Date.now(),
          requestHeaders, responseHeaders,
          requestBody: requestBody ? { state: 'text', text: requestBody } : { state: 'empty' },
          responseBody: { state: 'empty' }
        };
        pushNet(rec);
        try {
          const ct = (res.headers.get('content-type') || '').toLowerCase();
          if (ct.includes('json') || ct.includes('text') || ct.includes('xml') || ct.includes('javascript')) {
            res.clone().text().then(t => {
              rec.responseBody = t ? { state: 'text', text: t.slice(0, 12000), truncated: t.length > 12000 } : { state: 'empty' };
            }).catch(() => {});
          } else if (ct) {
            rec.responseBody = { state: 'binary', reason: ct };
          }
        } catch (_) {}
        return res;
      } catch (err) {
        pushNet({
          id, url: url.slice(0, 600), method, status: 0, error: String(err),
          durationMs: Math.round(performance.now() - started), type: 'fetch', ts: Date.now(),
          requestHeaders, responseHeaders: [],
          requestBody: requestBody ? { state: 'text', text: requestBody } : { state: 'empty' },
          responseBody: { state: 'unavailable', reason: String(err) }
        });
        throw err;
      }
    };
  }

  // XMLHttpRequest telemetry
  const OrigXhr = window.XMLHttpRequest;
  if (OrigXhr) {
    const origOpen = OrigXhr.prototype.open;
    const origSend = OrigXhr.prototype.send;
    OrigXhr.prototype.open = function(method, url, ...rest) {
      this.__onethyMeta = { method: String(method || 'GET').toUpperCase(), url: String(url || ''), started: 0 };
      return origOpen.call(this, method, url, ...rest);
    };
    OrigXhr.prototype.send = function(body) {
      const meta = this.__onethyMeta || { method: 'GET', url: '' };
      meta.started = performance.now();
      const reqBody = typeof body === 'string' ? body.slice(0, 6000) : '';
      this.addEventListener('loadend', () => {
        try {
          const text = this.responseType === '' || this.responseType === 'text' ? String(this.responseText || '').slice(0, 12000) : '';
          pushNet({
            id: 'req_' + (__onethyNetSeq++),
            url: meta.url.slice(0, 600), method: meta.method, status: this.status || 0,
            durationMs: Math.round(performance.now() - meta.started), type: 'xhr', ts: Date.now(),
            requestHeaders: [], responseHeaders: [],
            requestBody: reqBody ? { state: 'text', text: reqBody } : { state: 'empty' },
            responseBody: text ? { state: 'text', text } : { state: 'empty' }
          });
        } catch (_) {}
      });
      return origSend.call(this, body);
    };
  }

  // Antigravity-style closed Shadow DOM AI cursor overlay
  window.__onethyShowOverlay = (evt) => {
    try {
      const HOST_ID = '__onethy_agent_overlay__';
      const existing = document.getElementById(HOST_ID);
      if (evt && evt.kind === 'clear') { if (existing) existing.remove(); return; }
      let st = window.__onethyOverlayState;
      if (!existing || !st) {
        if (existing) existing.remove();
        const host = document.createElement('div');
        host.id = HOST_ID;
        host.style.cssText = 'position:fixed;inset:0;pointer-events:none;z-index:2147483647;overflow:hidden;';
        const shadow = host.attachShadow({ mode: 'closed' });
        const style = document.createElement('style');
        style.textContent = `
          @keyframes onethy-ripple { 0% { transform: translate(-50%,-50%) scale(.35); opacity: .95; } 100% { transform: translate(-50%,-50%) scale(2.6); opacity: 0; } }
          .spotlight { position:fixed; border:2px solid rgba(56,189,248,.92); background:rgba(56,189,248,.12); border-radius:6px; box-shadow:0 0 0 1px rgba(14,165,233,.25),0 0 18px rgba(56,189,248,.28); transition:all 180ms cubic-bezier(.22,1,.36,1); opacity:0; }
          .cursor { position:fixed; top:0; left:0; transition:transform 220ms cubic-bezier(.22,1,.36,1),opacity 180ms ease; filter:drop-shadow(0 3px 8px rgba(0,0,0,.45)); opacity:0; }
          .pill { position:fixed; padding:3px 8px; border-radius:999px; background:rgba(15,23,42,.92); color:#e0f2fe; border:1px solid rgba(56,189,248,.45); font:500 11px/1.3 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif; white-space:nowrap; max-width:240px; overflow:hidden; text-overflow:ellipsis; transition:transform 220ms cubic-bezier(.22,1,.36,1),opacity 180ms ease; opacity:0; }
          .ripple { position:fixed; width:26px; height:26px; border-radius:999px; border:2px solid rgba(56,189,248,.95); background:rgba(56,189,248,.2); animation:onethy-ripple 520ms cubic-bezier(.22,1,.36,1) forwards; }
        `;
        const spotlight = document.createElement('div'); spotlight.className = 'spotlight';
        const cursor = document.createElement('div'); cursor.className = 'cursor';
        cursor.innerHTML = '<svg width="20" height="20" viewBox="0 0 24 24" fill="none"><path d="M5 3L19 11.5L12 13.5L9.5 20L5 3Z" fill="#38bdf8" stroke="#0f172a" stroke-width="1.8" stroke-linejoin="round"/></svg>';
        const pill = document.createElement('div'); pill.className = 'pill';
        shadow.append(style, spotlight, cursor, pill);
        (document.documentElement || document.body).appendChild(host);
        st = { shadow, spotlight, cursor, pill, timer: null };
        window.__onethyOverlayState = st;
      }
      if (evt.rect) {
        st.spotlight.style.left = evt.rect.x + 'px';
        st.spotlight.style.top = evt.rect.y + 'px';
        st.spotlight.style.width = Math.max(8, evt.rect.width) + 'px';
        st.spotlight.style.height = Math.max(8, evt.rect.height) + 'px';
        st.spotlight.style.opacity = '1';
      }
      const x = typeof evt.x === 'number' ? evt.x : (evt.rect ? evt.rect.x + evt.rect.width / 2 : 0);
      const y = typeof evt.y === 'number' ? evt.y : (evt.rect ? evt.rect.y + evt.rect.height / 2 : 0);
      st.cursor.style.transform = `translate(${x}px,${y}px)`;
      st.cursor.style.opacity = '1';
      if (evt.label) {
        st.pill.textContent = evt.label;
        st.pill.style.transform = `translate(${x + 18}px,${y + 18}px)`;
        st.pill.style.opacity = '1';
      } else {
        st.pill.style.opacity = '0';
      }
      if (evt.kind === 'click') {
        const rip = document.createElement('div');
        rip.className = 'ripple';
        rip.style.left = x + 'px';
        rip.style.top = y + 'px';
        st.shadow.appendChild(rip);
        setTimeout(() => rip.remove(), 560);
      }
      clearTimeout(st.timer);
      st.timer = setTimeout(() => {
        st.spotlight.style.opacity = '0';
        st.cursor.style.opacity = '0';
        st.pill.style.opacity = '0';
      }, 2400);
    } catch (_) {}
  };

  // Flow recorder (Playwright locators)
  const isInsideOverlay = (el) => el instanceof Element && Boolean(el.closest('#__onethy_agent_overlay__'));
  const accName = (el) => {
    const aria = el.getAttribute('aria-label');
    if (aria && aria.trim()) return aria.trim().slice(0, 80);
    const lbl = el.labels && el.labels[0] ? el.labels[0].textContent : '';
    if (lbl && lbl.trim()) return lbl.trim().slice(0, 80);
    return (el.innerText || el.textContent || '').replace(/\s+/g, ' ').trim().slice(0, 80);
  };
  const buildLocator = (el) => {
    const tid = el.getAttribute('data-testid') || el.getAttribute('data-test');
    if (tid) return `getByTestId(${JSON.stringify(tid)})`;
    const ph = el.getAttribute('placeholder');
    if (ph) return `getByPlaceholder(${JSON.stringify(ph)})`;
    const role = el.getAttribute('role') || (
      el.tagName === 'BUTTON' || (el.tagName === 'INPUT' && ['button','submit','reset'].includes(el.type)) ? 'button' :
      el.tagName === 'A' && el.hasAttribute('href') ? 'link' :
      el.tagName === 'INPUT' && el.type === 'checkbox' ? 'checkbox' :
      el.tagName === 'SELECT' ? 'combobox' :
      (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA') ? 'textbox' : ''
    );
    const name = accName(el);
    if (role && name) return `getByRole(${JSON.stringify(role)}, { name: ${JSON.stringify(name)} })`;
    if (el.id) return `locator(${JSON.stringify('#' + CSS.escape(el.id))})`;
    const tag = el.localName || 'div';
    const nm = el.getAttribute('name');
    if (nm) return `locator(${JSON.stringify(tag + '[name="' + nm.replace(/"/g, '\\"') + '"]')})`;
    return `locator(${JSON.stringify(tag)})`;
  };
  const pushStep = (step) => {
    if (!window.__onethyRecorderActive) return;
    window.__onethyRecordedSteps = window.__onethyRecordedSteps || [];
    window.__onethyRecordedSteps.push({
      id: (crypto && crypto.randomUUID ? crypto.randomUUID() : String(Date.now() + Math.random())),
      timestamp: Date.now(),
      ...step
    });
    if (window.__onethyRecordedSteps.length > 200) window.__onethyRecordedSteps.shift();
  };
  const inputTimers = new WeakMap();
  document.addEventListener('click', (event) => {
    if (!window.__onethyRecorderActive) return;
    const raw = event.target;
    if (!(raw instanceof Element) || isInsideOverlay(raw)) return;
    const el = raw.closest("button, a, [role='button'], [role='link'], input, select, textarea, [data-testid]") || raw;
    if (el instanceof HTMLInputElement && (el.type === 'checkbox' || el.type === 'radio')) return;
    if (el instanceof HTMLSelectElement) return;
    if (el instanceof HTMLInputElement && !['button','submit','reset'].includes(el.type)) return;
    if (el instanceof HTMLTextAreaElement) return;
    const locator = buildLocator(el);
    pushStep({ kind: 'click', locator, label: 'Click ' + (accName(el) || locator) });
  }, true);
  document.addEventListener('input', (event) => {
    if (!window.__onethyRecorderActive) return;
    const el = event.target;
    if (!(el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement) || isInsideOverlay(el)) return;
    if (el instanceof HTMLInputElement && ['checkbox','radio','file','button','submit'].includes(el.type)) return;
    clearTimeout(inputTimers.get(el));
    inputTimers.set(el, setTimeout(() => {
      const locator = buildLocator(el);
      pushStep({ kind: 'fill', locator, value: el.value || '', label: 'Fill ' + (el.getAttribute('placeholder') || el.name || locator) });
    }, 320));
  }, true);
  document.addEventListener('change', (event) => {
    if (!window.__onethyRecorderActive) return;
    const el = event.target;
    if (!(el instanceof Element) || isInsideOverlay(el)) return;
    if (el instanceof HTMLSelectElement) {
      const locator = buildLocator(el);
      pushStep({ kind: 'select', locator, value: el.value || '', label: 'Select ' + (el.value || locator) });
    } else if (el instanceof HTMLInputElement && (el.type === 'checkbox' || el.type === 'radio')) {
      const locator = buildLocator(el);
      pushStep({ kind: 'check', locator, checked: Boolean(el.checked), label: (el.checked ? 'Check ' : 'Uncheck ') + (accName(el) || locator) });
    }
  }, true);
  document.addEventListener('keydown', (event) => {
    if (!window.__onethyRecorderActive || event.key !== 'Enter') return;
    const el = event.target;
    const locator = el instanceof Element && !isInsideOverlay(el) ? buildLocator(el) : undefined;
    pushStep({ kind: 'press', key: 'Enter', locator, label: 'Press Enter' });
  }, true);
})();"##;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(windows)]
fn screenshot_full_page_clip(metrics: &Value) -> Result<Value, BrowserError> {
    let size = metrics.get("cssContentSize").or_else(|| metrics.get("contentSize"))
        .ok_or_else(|| BrowserError::Protocol("missing page content dimensions".into()))?;
    let width = size["width"].as_f64().filter(|v| v.is_finite() && *v > 0.0)
        .ok_or_else(|| BrowserError::Protocol("invalid page content width".into()))?;
    let height = size["height"].as_f64().filter(|v| v.is_finite() && *v > 0.0)
        .ok_or_else(|| BrowserError::Protocol("invalid page content height".into()))?;
    Ok(json!({"x": 0, "y": 0, "width": width.ceil(), "height": height.ceil(), "scale": 1}))
}

#[cfg(windows)]
fn filter_site_cookies(page_url: &str, cookies: &[Value]) -> Result<Vec<Value>, BrowserError> {
    let url = reqwest::Url::parse(page_url).map_err(|_| BrowserError::Protocol("invalid native tab URL".into()))?;
    let host = url.host_str().ok_or_else(|| BrowserError::Protocol("native tab has no host".into()))?.to_ascii_lowercase();
    let page_path = url.path();
    Ok(cookies.iter().filter_map(|cookie| {
        let raw_host = cookie["host"].as_str()?;
        let domain = raw_host.strip_prefix('.').unwrap_or(raw_host).to_ascii_lowercase();
        let host_matches = host == domain || (raw_host.starts_with('.') && host.strip_suffix(&domain).is_some_and(|prefix| prefix.ends_with('.')));
        let path = cookie["path"].as_str()?;
        let path_matches = page_path == path || (page_path.starts_with(path) && (path.ends_with('/') || page_path.as_bytes().get(path.len()) == Some(&b'/')));
        if !host_matches || !path.starts_with('/') || !path_matches || (cookie["secure"].as_bool()? && url.scheme() != "https") { return None; }
        Some(json!({"name":cookie["name"].as_str()?, "value":cookie["value"].as_str()?, "domain":raw_host, "path":path}))
    }).collect())
}

pub fn normalize_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return "about:blank".to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    if ["http://", "https://", "file://", "javascript:", "vbscript:", "chrome://", "chrome-extension://", "edge://", "devtools://", "brave://", "view-source:", "data:"]
        .iter().any(|scheme| lower.starts_with(scheme)) {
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

fn load_history(path: &PathBuf) -> Vec<HistoryEntry> {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_history(path: &PathBuf, items: &[HistoryEntry]) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json_str) = serde_json::to_string_pretty(items) {
        let _ = fs::write(path, json_str);
    }
}

fn default_profiles() -> Vec<BrowserProfile> {
    vec![BrowserProfile {
        id: "default".to_string(),
        name: "Padrão".to_string(),
        ephemeral: false,
    }]
}

fn load_profiles(path: &Path) -> Vec<BrowserProfile> {
    let mut items: Vec<BrowserProfile> = fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if !items.iter().any(|p| p.id == "default") {
        items.insert(0, default_profiles().remove(0));
    }
    items
}

fn save_profiles(path: &Path, items: &[BrowserProfile]) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(json_str) = serde_json::to_string_pretty(items) {
        let _ = fs::write(path, json_str);
    }
}

fn sanitize_profile_id(name: &str) -> String {
    let mut out = String::new();
    for ch in name.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else if (ch == '-' || ch == '_' || ch == ' ') && !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() || trimmed == "default" || trimmed == "incognito" {
        format!("perfil-{}", uuid::Uuid::new_v4().simple().to_string().chars().take(6).collect::<String>())
    } else {
        trimmed.chars().take(32).collect()
    }
}

fn decode_file_url_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://").or_else(|| url.strip_prefix("FILE://"))?;
    let stripped = rest
        .strip_prefix("localhost")
        .or_else(|| rest.strip_prefix("LOCALHOST"))
        .unwrap_or(rest);
    let mut decoded = Vec::with_capacity(stripped.len());
    let bytes = stripped.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    decoded.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        if bytes[i] == b'?' || bytes[i] == b'#' {
            break;
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    let mut path_str = String::from_utf8(decoded).ok()?;
    if cfg!(windows) && path_str.starts_with('/') && path_str.as_bytes().get(2) == Some(&b':') {
        path_str.remove(0);
    }
    if path_str.is_empty() {
        return None;
    }
    Some(PathBuf::from(path_str))
}

pub fn validate_navigation_url(url: &str, allowed_roots: &[PathBuf]) -> Result<(), BrowserError> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok(());
    }
    let lower = trimmed.to_ascii_lowercase();
    for blocked in [
        "javascript:",
        "vbscript:",
        "chrome://",
        "chrome-extension://",
        "edge://",
        "devtools://",
        "brave://",
        "view-source:",
    ] {
        if lower.starts_with(blocked) {
            return Err(BrowserError::Protocol(format!(
                "blocked unsafe or internal browser URL scheme: {blocked}"
            )));
        }
    }
    if lower.starts_with("data:text/html") || lower.starts_with("data:application/xhtml") {
        return Err(BrowserError::Protocol(
            "blocked executable data: HTML URL".to_string(),
        ));
    }
    if lower.starts_with("file://") {
        let Some(target_path) = decode_file_url_path(trimmed) else {
            return Err(BrowserError::Protocol("invalid file:// URL".to_string()));
        };
        if allowed_roots.is_empty() {
            return Err(BrowserError::Protocol(
                "file:// navigation blocked (no workspace roots registered)".to_string(),
            ));
        }
        let canon_target = fs::canonicalize(&target_path).map_err(|_| {
            BrowserError::Protocol(format!("file:// path not accessible: {}", target_path.display()))
        })?;
        let allowed = allowed_roots.iter().any(|root| {
            fs::canonicalize(root)
                .map(|r| canon_target.starts_with(&r))
                .unwrap_or(false)
        });
        if !allowed {
            return Err(BrowserError::Protocol(format!(
                "file:// path outside allowed workspace roots: {}",
                target_path.display()
            )));
        }
    }
    Ok(())
}

impl BrowserManager {
    pub fn new_default() -> Self {
        let base = dirs::data_local_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("onethycode");
        let bookmarks_path = base.join("browser-bookmarks.json");
        let history_path = base.join("browser-history.json");
        let profiles_path = base.join("browser-profiles.json");
        let bookmarks = load_bookmarks(&bookmarks_path);
        let history = load_history(&history_path);
        let profiles = load_profiles(&profiles_path);
        let client = reqwest::Client::new();
        let hub = std::sync::Arc::new(cdp_hub::CdpHub::new(client.clone(), TELEMETRY_SCRIPT));
        Self {
            client,
            profile_dir: base.join("browser-profile"),
            profiles_root: base.join("browser-profiles"),
            profiles_path,
            screenshots_dir: base.join("screenshots"),
            bookmarks_path,
            history_path,
            state: Mutex::new(None),
            #[cfg(windows)]
            native_tabs: Mutex::new(None),
            #[cfg(windows)]
            native_foreground_revision: AtomicU64::new(0),
            active_tab_id: RwLock::new(None),
            active_profile: RwLock::new("default".to_string()),
            incognito_dir: RwLock::new(None),
            profiles: RwLock::new(profiles),
            allowed_file_roots: RwLock::new(Vec::new()),
            viewport: RwLock::new((1280, 800)),
            dpr: RwLock::new(1.0),
            zoom: RwLock::new(1.0),
            color_scheme: RwLock::new("auto".to_string()),
            throttle: RwLock::new("online".to_string()),
            control_mode: RwLock::new("idle".to_string()),
            timeline: RwLock::new(Vec::new()),
            recording: RwLock::new(false),
            mocks: RwLock::new(Vec::new()),
            nav_flags: RwLock::new((false, false)),
            bookmarks: RwLock::new(bookmarks),
            history: RwLock::new(history),
            handoff: RwLock::new(None),
            access: access::AccessState::load(&base),
            recordings: std::sync::Arc::new(advanced::RecordingState::default()),
            hub,
            next_id: AtomicU64::new(1),
        }
    }

    #[cfg(windows)]
    pub async fn start_native_experimental(
        &self,
        executable: PathBuf,
        profile: PathBuf,
        socket_dir: PathBuf,
    ) -> Result<(), BrowserError> {
        let mut native = self.native_tabs.lock().await;
        if native.is_some() {
            return Err(BrowserError::Protocol("native engine already running".into()));
        }
        let roots = self.allowed_file_roots();
        let engine = tokio::task::spawn_blocking(move || {
            native_engine::NativeEngine::launch(&executable, &profile, &socket_dir)
        })
        .await
        .map_err(|e| BrowserError::Protocol(format!("native engine task: {e}")))??;
        *native = Some(native_engine::NativeTabs::new(engine, roots));
        Ok(())
    }

    #[cfg(windows)]
    pub async fn ensure_native_experimental(&self) -> Result<(), BrowserError> {
        if self.native_experimental_running().await { return Ok(()); }
        let executable = std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE")
            .ok_or_else(|| BrowserError::Protocol("ONETHY_NATIVE_BROWSER_ENGINE is not configured".into()))?;
        let base = std::env::var_os("ONETHY_DATA_DIR").map(PathBuf::from)
            .unwrap_or_else(|| dirs::data_local_dir().unwrap_or_else(std::env::temp_dir).join("onethycode"));
        let result = self.start_native_experimental(executable.into(), base.join("native-browser-profile"), std::env::temp_dir().join("onethy-native")).await;
        match result {
            Ok(()) => Ok(()),
            Err(_) if self.native_experimental_running().await => Ok(()),
            Err(error) => Err(error),
        }
    }

    #[cfg(windows)]
    pub async fn stop_native_experimental(&self) {
        let native = self.native_tabs.lock().await.take();
        if let Some(native) = native {
            let _ = tokio::task::spawn_blocking(move || drop(native)).await;
        }
    }

    #[cfg(windows)]
    pub async fn native_experimental_running(&self) -> bool {
        self.native_tabs.lock().await.is_some()
    }

    #[cfg(windows)]
    pub async fn native_experimental_active(&self) -> Option<u64> {
        self.native_tabs.lock().await.as_ref().and_then(|tabs| tabs.active())
    }

    #[cfg(windows)]
    pub async fn native_active_navigation_flags(&self) -> Result<(bool, bool), BrowserError> {
        let mut guard = self.native_tabs.lock().await;
        let Some(tabs) = guard.as_mut() else { return Ok((false, false)); };
        while tabs.poll_event()?.is_some() {}
        let active = tabs.active();
        let flags = tabs.tabs().find(|tab| Some(tab.id) == active)
            .map(|tab| (tab.can_go_back, tab.can_go_forward)).unwrap_or((false, false));
        Ok(flags)
    }

    #[cfg(windows)]
    pub async fn native_experimental_tabs(&self) -> Result<Vec<BrowserTab>, BrowserError> {
        let mut guard = self.native_tabs.lock().await;
        let tabs = guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?;
        while tabs.poll_event()?.is_some() {}
        Ok(tabs.tabs().map(|tab| BrowserTab { id: format!("native-{}", tab.id), title: tab.title.clone(), url: tab.url.clone() }).collect())
    }

    #[cfg(windows)]
    pub async fn native_experimental_open(&self, url: &str) -> Result<u64, BrowserError> {
        self.native_experimental_open_with_focus(url, true).await
    }

    #[cfg(windows)]
    pub async fn native_experimental_open_with_focus(&self, url: &str, focused: bool) -> Result<u64, BrowserError> {
        self.ensure_native_experimental().await?;
        let mut guard = self.native_tabs.lock().await;
        let tabs = guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?;
        let (width, height) = self.get_viewport();
        let id = tabs.open(url, width, height, focused)?;
        if focused { self.native_foreground_revision.fetch_add(1, Ordering::Relaxed); }
        Ok(id)
    }

    #[cfg(windows)]
    pub fn native_foreground_revision(&self) -> u64 {
        self.native_foreground_revision.load(Ordering::Relaxed)
    }

    #[cfg(windows)]
    pub async fn native_experimental_select(&self, id: u64) -> Result<(), BrowserError> {
        let mut guard = self.native_tabs.lock().await;
        guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?.select(id)
    }

    #[cfg(windows)]
    pub async fn native_experimental_close(&self, id: u64) -> Result<(), BrowserError> {
        let mut guard = self.native_tabs.lock().await;
        guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?.close(id)
    }

    #[cfg(windows)]
    pub async fn native_navigation_action(&self, id: u64, action: &str) -> Result<BrowserTab, BrowserError> {
        let mut guard = self.native_tabs.lock().await;
        let tabs = guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?;
        while tabs.poll_event()?.is_some() {}
        let tab = tabs.navigation_action(id, action)?;
        Ok(BrowserTab { id: format!("native-{}", tab.id), title: tab.title, url: tab.url })
    }

    #[cfg(windows)]
    pub async fn native_experimental_navigate(&self, id: u64, url: &str) -> Result<(), BrowserError> {
        {
            let mut guard = self.native_tabs.lock().await;
            let tabs = guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?;
            while tabs.poll_event()?.is_some() {}
            tabs.navigate(id, url)?;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            {
                let mut guard = self.native_tabs.lock().await;
                let tabs = guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?;
                while tabs.poll_event()?.is_some() {}
                if let Some(result) = tabs.take_navigation_result(id) {
                    return result.map_err(|reason| BrowserError::Protocol(format!("native navigation failed: {reason}")));
                }
                if tokio::time::Instant::now() >= deadline {
                    tabs.cancel_navigation(id);
                    return Err(BrowserError::Protocol("native navigation confirmation timed out".into()));
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[cfg(windows)]
    pub async fn native_experimental_resize(&self, id: u64, width: u32, height: u32, scale: f64) -> Result<(), BrowserError> {
        let mut guard = self.native_tabs.lock().await;
        guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?.resize(id, width, height, scale)
    }

    #[cfg(windows)]
    pub async fn native_find(&self, id: u64, query: &str, forward: bool, match_case: bool, find_next: bool) -> Result<(), BrowserError> {
        let mut guard = self.native_tabs.lock().await;
        let tabs = guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?;
        while tabs.poll_event()?.is_some() {}
        tabs.find(id, query, forward, match_case, find_next)
    }

    #[cfg(windows)]
    pub async fn native_stop_find(&self, id: u64) -> Result<(), BrowserError> {
        let mut guard = self.native_tabs.lock().await;
        guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?.stop_find(id)
    }

    #[cfg(windows)]
    pub async fn native_answer_permission(&self, request_id: u64, allow: bool, persist: bool) -> Result<(), BrowserError> {
        let mut guard = self.native_tabs.lock().await;
        guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?.answer_permission(request_id, allow, persist)
    }

    #[cfg(windows)]
    pub async fn native_answer_dialog(&self, request_id: u64, accept: bool, text: String) -> Result<(), BrowserError> {
        let mut guard = self.native_tabs.lock().await;
        guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?.answer_dialog(request_id, accept, text)
    }

    #[cfg(windows)]
    pub async fn native_answer_auth(&self, request_id: u64, username: Option<String>, password: Option<String>) -> Result<(), BrowserError> {
        let mut guard = self.native_tabs.lock().await;
        guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?.answer_auth(request_id, username, password)
    }

    #[cfg(windows)]
    pub async fn native_experimental_input(&self, id: u64, event: Value) -> Result<(), BrowserError> {
        let mut guard = self.native_tabs.lock().await;
        guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?.input(id, event)
    }

    #[cfg(windows)]
    pub async fn native_experimental_cdp(&self, tab_id: u64, method: &str, params: Value, timeout: Duration) -> Result<Value, BrowserError> {
        let request_id = {
            let mut guard = self.native_tabs.lock().await;
            guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?.begin_cdp_call(tab_id, method, params)?
        };
        self.native_wait_response(request_id, timeout).await
    }

    #[cfg(windows)]
    async fn native_upload_staged(&self, tab_id: u64, backend_node_id: i64, files: &[String]) -> Result<Value, BrowserError> {
        let request_id = {
            let mut guard = self.native_tabs.lock().await;
            guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?.begin_upload_files(tab_id, backend_node_id, files)?
        };
        self.native_wait_response(request_id, Duration::from_secs(10)).await
    }

    #[cfg(windows)]
    pub async fn native_site_cookie_count(&self, tab_id: u64) -> Result<u64, BrowserError> {
        let request_id = {
            let mut guard = self.native_tabs.lock().await;
            guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?.begin_site_cookies(tab_id)?
        };
        let result = self.native_wait_response(request_id, Duration::from_secs(10)).await?;
        result["cookies"].as_u64().ok_or_else(|| BrowserError::Protocol("invalid native cookie count".into()))
    }

    #[cfg(windows)]
    async fn native_profile_cookies_for_tab(&self, tab_id: u64) -> Result<Vec<Value>, BrowserError> {
        let (request_id, original) = {
            let mut guard = self.native_tabs.lock().await;
            let tabs = guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?;
            while tabs.poll_event()?.is_some() {}
            let tab = tabs.stable_tab(tab_id)?;
            let url = reqwest::Url::parse(&tab.url).map_err(|_| BrowserError::Protocol("invalid native tab URL".into()))?;
            if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
                return Err(BrowserError::Protocol("cookies require an HTTP(S) page".into()));
            }
            (tabs.begin_profile_cookies(tab_id)?, tab)
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            {
                let mut guard = self.native_tabs.lock().await;
                let tabs = guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?;
                while tabs.poll_event()?.is_some() {}
                if let Some(response) = tabs.take_cdp_response(request_id) {
                    let current = tabs.stable_tab(tab_id)?;
                    if current.url != original.url || current.document != original.document {
                        return Err(BrowserError::Protocol("native tab changed during cookie inspection".into()));
                    }
                    if let Some(error) = response["error"].as_str() {
                        return Err(BrowserError::Protocol(format!("native cookie inspection failed: {error}")));
                    }
                    let cookies = response["cookies"].as_array().ok_or_else(|| BrowserError::Protocol("invalid native cookie response".into()))?;
                    return filter_site_cookies(&original.url, cookies);
                }
                if tokio::time::Instant::now() >= deadline {
                    tabs.cancel_cdp_request(request_id);
                    return Err(BrowserError::Protocol("native cookie request timed out".into()));
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[cfg(windows)]
    async fn native_wait_response(&self, request_id: u64, timeout: Duration) -> Result<Value, BrowserError> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            {
                let mut guard = self.native_tabs.lock().await;
                let tabs = guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?;
                while tabs.poll_event()?.is_some() {}
                if let Some(response) = tabs.take_cdp_response(request_id) {
                    if response["ok"].as_bool() == Some(true) {
                        let result = response["result"].clone();
                        if let Some(exception) = result.get("exceptionDetails") {
                            return Err(BrowserError::Protocol(format!("native JavaScript exception: {exception}")));
                        }
                        return Ok(result);
                    }
                    return Err(BrowserError::Protocol(format!("native CDP error: {}", response["result"])));
                }
            }
            if tokio::time::Instant::now() >= deadline {
                if let Some(tabs) = self.native_tabs.lock().await.as_mut() {
                    tabs.cancel_cdp_request(request_id);
                }
                return Err(BrowserError::Protocol("native CDP request timed out".into()));
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[cfg(windows)]
    pub async fn native_experimental_poll(&self) -> Result<(Vec<native_engine::NativeTab>, Option<u64>, Vec<Value>, Option<native_engine::NativeFrame>), BrowserError> {
        let mut guard = self.native_tabs.lock().await;
        let tabs = guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?;
        let mut events = Vec::new();
        for _ in 0..128 {
            match tabs.poll_event()? {
                Some(event) if event["type"] == "profile_cookies" || event["type"] == "profile_cookies_imported" => {},
                Some(event) => events.push(event),
                None => break,
            }
        }
        let frame = tabs.poll_frame()?;
        Ok((tabs.tabs().cloned().collect(), tabs.active(), events, frame))
    }

    pub fn set_allowed_file_roots(&self, roots: Vec<PathBuf>) {
        if let Ok(mut guard) = self.allowed_file_roots.write() {
            *guard = roots;
        }
    }

    pub fn add_allowed_file_root(&self, root: PathBuf) {
        if let Ok(mut guard) = self.allowed_file_roots.write() {
            if !guard.iter().any(|r| r == &root) {
                guard.push(root);
            }
        }
    }

    pub async fn run_screencast(
        &self,
        tab_id: Option<&str>,
        quality: u8,
        tx: tokio::sync::mpsc::Sender<Vec<u8>>,
    ) -> Result<(), BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let ws_url = target
            .ws_url
            .ok_or_else(|| BrowserError::Protocol("target missing webSocketDebuggerUrl".to_string()))?;
        let (mut ws, _) = connect_async(&ws_url)
            .await
            .map_err(|e| BrowserError::WebSocket(e.to_string()))?;
        let enable_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let start_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let _ = ws
            .send(WsMessage::Text(
                json!({ "id": enable_id, "method": "Page.enable", "params": {} }).to_string(),
            ))
            .await;
        ws.send(WsMessage::Text(
            json!({
                "id": start_id,
                "method": "Page.startScreencast",
                "params": {
                    "format": "jpeg",
                    "quality": quality.clamp(30, 95),
                    "everyNthFrame": 1
                }
            })
            .to_string(),
        ))
        .await
        .map_err(|e| BrowserError::WebSocket(e.to_string()))?;

        while let Some(frame) = ws.next().await {
            let Ok(WsMessage::Text(text)) = frame else {
                continue;
            };
            let Ok(msg) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if msg.get("method").and_then(Value::as_str) != Some("Page.screencastFrame") {
                continue;
            }
            let Some(params) = msg.get("params") else {
                continue;
            };
            let session_id = params.get("sessionId").cloned();
            if let Some(sid) = session_id {
                let ack_id = self.next_id.fetch_add(1, Ordering::Relaxed);
                let _ = ws
                    .send(WsMessage::Text(
                        json!({
                            "id": ack_id,
                            "method": "Page.screencastFrameAck",
                            "params": { "sessionId": sid }
                        })
                        .to_string(),
                    ))
                    .await;
            }
            if let Some(b64) = params.get("data").and_then(Value::as_str) {
                if let Ok(bytes) = STANDARD.decode(b64) {
                    if tx.send(bytes).await.is_err() {
                        break;
                    }
                }
            }
        }
        let stop_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let _ = ws
            .send(WsMessage::Text(
                json!({ "id": stop_id, "method": "Page.stopScreencast", "params": {} }).to_string(),
            ))
            .await;
        Ok(())
    }

    pub fn subscribe_events(&self) -> tokio::sync::broadcast::Receiver<cdp_hub::HubEvent> {
        self.hub.subscribe()
    }

    pub(crate) async fn cdp_target_call(
        &self,
        cdp_url: &str,
        target: &CdpTarget,
        method: &str,
        params: Value,
    ) -> Result<Value, BrowserError> {
        self.cdp_target_call_timeout(cdp_url, target, method, params, Duration::from_secs(10))
            .await
    }

    pub(crate) async fn cdp_target_call_timeout(
        &self,
        cdp_url: &str,
        target: &CdpTarget,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, BrowserError> {
        match self
            .hub
            .call_target(cdp_url, &target.id, method, params.clone(), timeout)
            .await
        {
            Ok(val) => Ok(val),
            Err(hub_err) => {
                if let Some(ref ws_url) = target.ws_url {
                    if let Ok(val) = self.cdp_call(ws_url, method, params).await {
                        return Ok(val);
                    }
                }
                Err(BrowserError::Protocol(hub_err))
            }
        }
    }

    /// Persistent bidirectional CDP session for interactive browser streaming:
    /// multiplexes `Page.screencastFrame` JPEG frames AND dispatches mouse/wheel/key/text/resize
    /// events over the shared browser-level `CdpHub` (<0.5ms latency, zero exclusive target locks).
    pub async fn run_interactive_session(
        &self,
        tab_id: Option<&str>,
        quality: u8,
        frame_tx: tokio::sync::mpsc::Sender<Vec<u8>>,
        mut input_rx: tokio::sync::mpsc::Receiver<Value>,
    ) -> Result<(), BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let target_id = target.id.clone();
        let (vw, vh) = self.get_viewport();
        let dpr = self.get_dpr();
        let max_w = ((vw as f64 * dpr).round() as u32).clamp(320, 2560);
        let max_h = ((vh as f64 * dpr).round() as u32).clamp(240, 1600);

        let mut hub_rx = self.hub.subscribe();
        let _ = self
            .cdp_target_call(
                &cdp_url,
                &target,
                "Page.startScreencast",
                json!({
                    "format": "jpeg",
                    "quality": quality.clamp(45, 92),
                    "maxWidth": max_w,
                    "maxHeight": max_h,
                    "everyNthFrame": 1
                }),
            )
            .await?;

        // Push an immediate initial frame so blank-to-rendered transition is instant even on static pages.
        if let Ok(initial) = self.screenshot_bytes(Some(&target_id), "jpeg", quality.clamp(45, 90), false).await {
            let _ = frame_tx.try_send(initial);
        }

        loop {
            tokio::select! {
                biased;
                maybe_input = input_rx.recv() => {
                    let Some(payload) = maybe_input else {
                        break;
                    };
                    match payload["type"].as_str().unwrap_or("") {
                        "mouse" => {
                            let kind = payload["kind"].as_str().unwrap_or("mouseMoved");
                            let x = payload["x"].as_f64().unwrap_or(0.0);
                            let y = payload["y"].as_f64().unwrap_or(0.0);
                            let button = payload["button"].as_str().unwrap_or("none");
                            let buttons = payload["buttons"].as_i64().unwrap_or(0);
                            let click_count = payload["clickCount"].as_i64().unwrap_or(0);
                            let modifiers = payload["modifiers"].as_i64().unwrap_or(0);
                            let mut params = json!({
                                "type": kind,
                                "x": x,
                                "y": y,
                                "button": button,
                                "buttons": buttons,
                                "clickCount": click_count,
                                "modifiers": modifiers,
                            });
                            if kind == "mouseWheel" {
                                params["deltaX"] = json!(payload["deltaX"].as_f64().unwrap_or(0.0));
                                params["deltaY"] = json!(payload["deltaY"].as_f64().unwrap_or(0.0));
                            }
                            let _ = self.hub.send_target_nowait(&cdp_url, &target_id, "Input.dispatchMouseEvent", params).await;
                        }
                        "key" => {
                            let key = payload["key"].as_str().unwrap_or("");
                            let modifiers = payload["modifiers"].as_i64().unwrap_or(0);
                            let (code, vk, text) = map_cdp_key(key);
                            let mut down = json!({
                                "type": if text.is_some() && modifiers == 0 { "keyDown" } else { "rawKeyDown" },
                                "key": key,
                                "code": code,
                                "windowsVirtualKeyCode": vk,
                                "nativeVirtualKeyCode": vk,
                                "modifiers": modifiers,
                            });
                            if let Some(t) = text {
                                if modifiers == 0 {
                                    down["text"] = Value::String(t.to_string());
                                    down["unmodifiedText"] = Value::String(t.to_string());
                                }
                            }
                            let _ = self.hub.send_target_nowait(&cdp_url, &target_id, "Input.dispatchKeyEvent", down).await;
                            let _ = self.hub.send_target_nowait(
                                &cdp_url,
                                &target_id,
                                "Input.dispatchKeyEvent",
                                json!({
                                    "type": "keyUp",
                                    "key": key,
                                    "code": code,
                                    "windowsVirtualKeyCode": vk,
                                    "nativeVirtualKeyCode": vk,
                                    "modifiers": modifiers,
                                }),
                            ).await;
                        }
                        "text" => {
                            let text = payload["text"].as_str().unwrap_or("");
                            if !text.is_empty() {
                                let _ = self.hub.send_target_nowait(
                                    &cdp_url,
                                    &target_id,
                                    "Input.insertText",
                                    json!({ "text": text }),
                                ).await;
                            }
                        }
                        "resize" => {
                            let w = payload["width"].as_u64().unwrap_or(1280).clamp(280, 3840) as u32;
                            let h = payload["height"].as_u64().unwrap_or(800).clamp(200, 2160) as u32;
                            let mobile = payload["mobile"].as_bool().unwrap_or(false);
                            let dpr_val = payload["dpr"].as_f64().unwrap_or(1.0).clamp(1.0, 2.0);
                            if let Ok(mut vp) = self.viewport.write() {
                                *vp = (w, h);
                            }
                            if let Ok(mut d) = self.dpr.write() {
                                *d = dpr_val;
                            }
                            let _ = self.hub.send_target_nowait(
                                &cdp_url,
                                &target_id,
                                "Emulation.setDeviceMetricsOverride",
                                json!({
                                    "width": w,
                                    "height": h,
                                    "deviceScaleFactor": dpr_val,
                                    "mobile": mobile,
                                }),
                            ).await;
                            let next_mw = ((w as f64 * dpr_val).round() as u32).clamp(320, 2560);
                            let next_mh = ((h as f64 * dpr_val).round() as u32).clamp(240, 1600);
                            let _ = self.hub.send_target_nowait(
                                &cdp_url,
                                &target_id,
                                "Page.startScreencast",
                                json!({
                                    "format": "jpeg",
                                    "quality": quality.clamp(45, 92),
                                    "maxWidth": next_mw,
                                    "maxHeight": next_mh,
                                    "everyNthFrame": 1
                                }),
                            ).await;
                        }
                        _ => {}
                    }
                }
                ev = hub_rx.recv() => {
                    match ev {
                        Ok(cdp_hub::HubEvent::ScreencastFrame { target_id: tid, jpeg }) if tid == target_id => {
                            match frame_tx.try_send(jpeg) {
                                Ok(()) | Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {}
                                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => break,
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        _ => {}
                    }
                }
            }
        }
        let _ = self
            .hub
            .send_target_nowait(&cdp_url, &target_id, "Page.stopScreencast", json!({}))
            .await;
        Ok(())
    }

    pub fn allowed_file_roots(&self) -> Vec<PathBuf> {
        self.allowed_file_roots
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn get_dpr(&self) -> f64 {
        self.dpr.read().map(|g| *g).unwrap_or(1.0)
    }

    pub fn active_profile_id(&self) -> String {
        self.active_profile
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "default".to_string())
    }

    pub fn list_profiles(&self) -> Vec<BrowserProfile> {
        let mut out = self
            .profiles
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| default_profiles());
        out.push(BrowserProfile {
            id: "incognito".to_string(),
            name: "Anônimo (temporário)".to_string(),
            ephemeral: true,
        });
        out
    }

    pub fn create_profile(&self, name: &str) -> BrowserProfile {
        let trimmed = name.trim();
        let display = if trimmed.is_empty() { "Perfil" } else { trimmed };
        let id = sanitize_profile_id(display);
        let entry = BrowserProfile {
            id,
            name: display.to_string(),
            ephemeral: false,
        };
        if let Ok(mut guard) = self.profiles.write() {
            if !guard.iter().any(|p| p.id == entry.id) {
                guard.push(entry.clone());
                save_profiles(&self.profiles_path, &guard);
            }
        }
        entry
    }

    pub fn delete_profile(&self, id: &str) -> bool {
        if id == "default" || id == "incognito" {
            return false;
        }
        let mut removed = false;
        if let Ok(mut guard) = self.profiles.write() {
            let before = guard.len();
            guard.retain(|p| p.id != id);
            if guard.len() < before {
                removed = true;
                save_profiles(&self.profiles_path, &guard);
            }
        }
        if removed {
            let dir = self.profiles_root.join(id);
            let _ = fs::remove_dir_all(dir);
            if self.active_profile_id() == id {
                if let Ok(mut ap) = self.active_profile.write() {
                    *ap = "default".to_string();
                }
            }
        }
        removed
    }

    pub async fn switch_profile(&self, id: &str) -> Result<String, BrowserError> {
        let target = if id == "incognito" {
            "incognito".to_string()
        } else if id == "default" {
            "default".to_string()
        } else {
            let exists = self
                .profiles
                .read()
                .map(|g| g.iter().any(|p| p.id == id))
                .unwrap_or(false);
            if !exists {
                return Err(BrowserError::Protocol(format!("profile `{id}` not found")));
            }
            id.to_string()
        };
        if self.active_profile_id() == target {
            return Ok(target);
        }
        self.close_browser().await;
        if let Ok(mut ap) = self.active_profile.write() {
            *ap = target.clone();
        }
        if target == "incognito" {
            let temp = std::env::temp_dir().join(format!("onethy-incognito-{}", uuid::Uuid::new_v4()));
            if let Ok(mut inc) = self.incognito_dir.write() {
                *inc = Some(temp);
            }
        }
        Ok(target)
    }

    fn resolve_profile_dir(&self) -> (PathBuf, bool) {
        let id = self.active_profile_id();
        if id == "incognito" {
            let dir = self
                .incognito_dir
                .read()
                .ok()
                .and_then(|g| g.clone())
                .unwrap_or_else(|| {
                    let temp = std::env::temp_dir()
                        .join(format!("onethy-incognito-{}", uuid::Uuid::new_v4()));
                    if let Ok(mut w) = self.incognito_dir.write() {
                        *w = Some(temp.clone());
                    }
                    temp
                });
            return (dir, false);
        }
        if id == "default" {
            return (self.profile_dir.clone(), true);
        }
        (self.profiles_root.join(id), false)
    }

    pub async fn active_ws_url(&self) -> Option<String> {
        let cdp_url = self.ensure_cdp_url().await.ok()?;
        let target = self.resolve_target(&cdp_url, None).await.ok()?;
        target.ws_url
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

    fn cdp_port_file(&self) -> PathBuf {
        self.profile_dir.join("onethy-cdp-v2.port")
    }

    fn read_saved_cdp_urls(&self) -> Vec<String> {
        let mut urls = Vec::new();
        for file in [self.cdp_port_file(), self.profile_dir.join("DevToolsActivePort")] {
            let Ok(text) = fs::read_to_string(&file) else {
                continue;
            };
            let Some(first_line) = text.lines().next() else {
                continue;
            };
            let Ok(port) = first_line.trim().parse::<u16>() else {
                continue;
            };
            if port == 0 {
                continue;
            }
            let url = format!("http://127.0.0.1:{port}");
            if !urls.contains(&url) {
                urls.push(url);
            }
        }
        urls
    }

    fn save_cdp_port(&self, port: u16) {
        let _ = fs::create_dir_all(&self.profile_dir);
        let _ = fs::write(self.cdp_port_file(), port.to_string());
    }

    async fn spawn_browser_with_profile(
        &self,
        exe: &Path,
        profile_dir: &Path,
        vw: u32,
        vh: u32,
        headless: bool,
        kill_on_drop: bool,
    ) -> Result<(Child, String, u16), BrowserError> {
        let port = pick_ephemeral_port()?;
        fs::create_dir_all(profile_dir)?;

        let mut cmd = Command::new(exe);
        cmd.arg(format!("--remote-debugging-port={port}"))
            .arg("--remote-allow-origins=*")
            .arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg(format!("--window-size={vw},{vh}"))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-background-networking")
            .arg("--disable-renderer-backgrounding")
            .arg("--disable-background-timer-throttling")
            .arg("--disable-backgrounding-occluded-windows")
            .arg("--disable-ipc-flooding-protection")
            .arg("--force-color-profile=srgb")
            .arg("--disable-blink-features=AutomationControlled")
            .arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(kill_on_drop);

        if headless {
            cmd.arg("--headless=new");
        }

        let mut child = cmd.spawn()?;
        let cdp_url = format!("http://127.0.0.1:{port}");

        for _ in 0..24 {
            if self.ping_cdp(&cdp_url).await {
                return Ok((child, cdp_url, port));
            }
            if let Ok(Some(exit_status)) = child.try_wait() {
                return Err(BrowserError::Http(format!(
                    "browser exited early ({exit_status}) while starting CDP on {cdp_url} (profile may be locked)"
                )));
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }

        let _ = child.kill().await;
        Err(BrowserError::Http(format!(
            "timed out waiting for CDP on {cdp_url}"
        )))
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

        let (profile_dir, is_primary) = self.resolve_profile_dir();
        // Reuse an already-running browser instance for the default profile across server restarts.
        if is_primary {
            for candidate in self.read_saved_cdp_urls() {
                if self.ping_cdp(&candidate).await {
                    *guard = Some(LaunchedBrowser {
                        child: None,
                        cdp_url: candidate.clone(),
                        uses_primary_profile: true,
                    });
                    return Ok(candidate);
                }
            }
        }

        let mode_cfg = self.access.get_mode();
        if mode_cfg.mode == "cdp" && !mode_cfg.cdp_url.is_empty() {
            return Ok(mode_cfg.cdp_url);
        }

        let exe = if !mode_cfg.executable.is_empty() && Path::new(&mode_cfg.executable).is_file() {
            PathBuf::from(mode_cfg.executable)
        } else {
            Self::discover_executable().ok_or(BrowserError::ExecutableNotFound)?
        };
        let (vw, vh) = self.get_viewport();
        let headless = if mode_cfg.mode == "visible" {
            false
        } else {
            std::env::var("ONETHY_BROWSER_HEADLESS")
                .map(|v| v != "0" && !v.eq_ignore_ascii_case("false"))
                .unwrap_or(true)
        };
        let is_incognito = self.active_profile_id() == "incognito";

        match self
            .spawn_browser_with_profile(&exe, &profile_dir, vw, vh, headless, is_incognito)
            .await
        {
            Ok((child, cdp_url, port)) => {
                if is_primary {
                    self.save_cdp_port(port);
                }
                *guard = Some(LaunchedBrowser {
                    child: Some(child),
                    cdp_url: cdp_url.clone(),
                    uses_primary_profile: is_primary,
                });
                Ok(cdp_url)
            }
            Err(primary_err) => {
                let fallback_dir = profile_dir
                    .parent()
                    .unwrap_or(profile_dir.as_path())
                    .join(format!("browser-profile-{}", std::process::id()));
                match self
                    .spawn_browser_with_profile(&exe, &fallback_dir, vw, vh, headless, true)
                    .await
                {
                    Ok((child, cdp_url, _port)) => {
                        *guard = Some(LaunchedBrowser {
                            child: Some(child),
                            cdp_url: cdp_url.clone(),
                            uses_primary_profile: false,
                        });
                        Ok(cdp_url)
                    }
                    Err(_) => Err(primary_err),
                }
            }
        }
    }

    async fn ping_cdp(&self, cdp_url: &str) -> bool {
        self.client
            .get(format!("{cdp_url}/json/version"))
            .timeout(Duration::from_millis(400))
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
        let ws_base = cdp_url
            .trim_end_matches('/')
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        Ok(targets
            .into_iter()
            .filter(|t| t.kind == "page")
            .map(|mut t| {
                if t.ws_url.is_none() && !t.id.is_empty() {
                    t.ws_url = Some(format!("{ws_base}/devtools/page/{}", t.id));
                }
                t
            })
            .collect())
    }

    async fn resolve_target(
        &self,
        cdp_url: &str,
        tab_id: Option<&str>,
    ) -> Result<CdpTarget, BrowserError> {
        if tab_id.is_some_and(|id| id.trim().starts_with("native-")) {
            return Err(BrowserError::Protocol("this operation is not yet supported for native tabs".into()));
        }
        let mut targets = self.fetch_targets(cdp_url).await?;
        if let Some(wanted) = tab_id.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(pos) = targets.iter().position(|t| t.id == wanted) {
                let found = targets.remove(pos);
                if let Ok(mut guard) = self.active_tab_id.write() {
                    *guard = Some(found.id.clone());
                }
                return Ok(found);
            }
            self.record_action(
                "tab_fallback",
                &format!("stale tab `{wanted}` not found; using active tab"),
                "ok",
            );
        }
        let active = self.active_tab_id();
        if let Some(ref aid) = active {
            if let Some(pos) = targets.iter().position(|t| &t.id == aid) {
                return Ok(targets.remove(pos));
            }
        }
        if let Some(pos) = targets
            .iter()
            .position(|t| !t.url.is_empty() && t.url != "about:blank")
        {
            let chosen = targets.remove(pos);
            if let Ok(mut guard) = self.active_tab_id.write() {
                *guard = Some(chosen.id.clone());
            }
            return Ok(chosen);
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
            *g = zoom.clamp(0.25, 5.0);
        }
    }

    pub async fn set_zoom_cdp(&self, zoom: f64, tab_id: Option<&str>) -> Result<f64, BrowserError> {
        if !zoom.is_finite() {
            return Err(BrowserError::Protocol("invalid zoom".into()));
        }
        let clamped = (zoom.clamp(0.25, 5.0) * 100.0).round() / 100.0;
        #[cfg(windows)]
        let active_native_tab = if tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            Some(format!("native-{}", self.native_experimental_active().await.ok_or_else(|| BrowserError::Protocol("no active native tab".into()))?))
        } else { None };
        #[cfg(windows)]
        let tab_id = tab_id.or(active_native_tab.as_deref());
        #[cfg(windows)]
        if let Some(id) = tab_id.and_then(|id| id.strip_prefix("native-")) {
            let id = id.parse::<u64>().map_err(|_| BrowserError::Protocol("invalid native tab ID".into()))?;
            let mut guard = self.native_tabs.lock().await;
            let tabs = guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?;
            tabs.set_zoom(id, clamped)?;
            self.set_zoom(clamped);
            return Ok(clamped);
        }
        self.set_zoom(clamped);
        let script = format!("document.documentElement.style.zoom = '{clamped}'; true");
        let _ = self.evaluate(&script, tab_id).await;
        Ok(clamped)
    }

    pub fn get_color_scheme(&self) -> String {
        self.color_scheme
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "auto".to_string())
    }

    pub async fn set_color_scheme(
        &self,
        scheme: &str,
        tab_id: Option<&str>,
    ) -> Result<String, BrowserError> {
        let normalized = match scheme.trim().to_ascii_lowercase().as_str() {
            "light" => "light",
            "dark" => "dark",
            _ => "auto",
        };
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("color scheme emulation is not supported for native tabs".into()));
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let features = if normalized == "auto" {
            json!([])
        } else {
            json!([{ "name": "prefers-color-scheme", "value": normalized }])
        };
        let _ = self
            .cdp_target_call(
                &cdp_url,
                &target,
                "Emulation.setEmulatedMedia",
                json!({ "features": features }),
            )
            .await?;
        if let Ok(mut g) = self.color_scheme.write() {
            *g = normalized.to_string();
        }
        Ok(normalized.to_string())
    }

    pub fn get_throttle(&self) -> String {
        self.throttle
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "online".to_string())
    }

    pub async fn set_throttle(
        &self,
        preset: &str,
        tab_id: Option<&str>,
    ) -> Result<String, BrowserError> {
        let (name, offline, latency, down, up) = match preset.trim().to_ascii_lowercase().as_str() {
            "fast3g" => ("fast3g", false, 150, 180 * 1024, 96 * 1024),
            "slow3g" => ("slow3g", false, 400, 64 * 1024, 32 * 1024),
            "offline" => ("offline", true, 0, 0, 0),
            _ => ("online", false, 0, -1, -1),
        };
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("network throttling is not supported for native tabs".into()));
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let _ = self
            .cdp_target_call(&cdp_url, &target, "Network.enable", json!({}))
            .await;
        let _ = self
            .cdp_target_call(
                &cdp_url,
                &target,
                "Network.emulateNetworkConditions",
                json!({
                    "offline": offline,
                    "latency": latency,
                    "downloadThroughput": down,
                    "uploadThroughput": up,
                }),
            )
            .await?;
        if let Ok(mut g) = self.throttle.write() {
            *g = name.to_string();
        }
        Ok(name.to_string())
    }

    pub fn get_control_mode(&self) -> String {
        if self.current_handoff().is_some() {
            return "handoff".to_string();
        }
        self.control_mode
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "idle".to_string())
    }

    pub fn set_control_mode(&self, mode: &str) -> String {
        let next = match mode.trim().to_ascii_lowercase().as_str() {
            "agent" => "agent",
            "paused" | "pause" => "paused",
            "readonly" => "readonly",
            "handoff" => "handoff",
            "resume" | "writable" => "idle",
            _ => "idle",
        };
        if let Ok(mut g) = self.control_mode.write() {
            *g = next.to_string();
        }
        next.to_string()
    }

    pub fn get_timeline(&self) -> Vec<Value> {
        self.timeline.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn record_action(&self, method: &str, label: &str, status: &str) {
        if let Ok(mut g) = self.timeline.write() {
            g.insert(
                0,
                json!({
                    "id": format!("act_{}", uuid::Uuid::new_v4().simple()),
                    "method": method,
                    "label": label,
                    "status": status,
                    "ts": now_ms(),
                }),
            );
            g.truncate(50);
        }
    }

    pub fn get_nav_flags(&self) -> (bool, bool) {
        self.nav_flags.read().map(|g| *g).unwrap_or((false, false))
    }

    pub fn is_recording(&self) -> bool {
        self.recording.read().map(|g| *g).unwrap_or(false)
    }

    pub async fn set_recording(
        &self,
        active: bool,
        tab_id: Option<&str>,
    ) -> Result<bool, BrowserError> {
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("action recording is not supported for native tabs".into()));
        }
        if let Ok(mut g) = self.recording.write() {
            *g = active;
        }
        let script = format!("window.__onethyRecorderActive = {}; true", if active { "true" } else { "false" });
        let _ = self.evaluate(&script, tab_id).await;
        Ok(active)
    }

    pub async fn recorded_steps(&self, tab_id: Option<&str>) -> Result<Vec<Value>, BrowserError> {
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("action recording is not supported for native tabs".into()));
        }
        let res = self.evaluate("(window.__onethyRecordedSteps || [])", tab_id).await?;
        Ok(res["result"]["value"].as_array().cloned().unwrap_or_default())
    }

    pub async fn clear_recorded_steps(&self, tab_id: Option<&str>) -> Result<(), BrowserError> {
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("action recording is not supported for native tabs".into()));
        }
        let _ = self.evaluate("window.__onethyRecordedSteps = []; true", tab_id).await;
        Ok(())
    }

    pub fn list_mocks(&self) -> Vec<Value> {
        self.mocks.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub async fn add_mock(
        &self,
        url_pattern: &str,
        status: u16,
        content_type: &str,
        body: &str,
        tab_id: Option<&str>,
    ) -> Result<Vec<Value>, BrowserError> {
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("network mocking is not supported for native tabs".into()));
        }
        let rule = json!({
            "id": format!("mock_{}", uuid::Uuid::new_v4().simple()),
            "urlPattern": url_pattern,
            "status": status,
            "contentType": content_type,
            "body": body,
        });
        let all = if let Ok(mut g) = self.mocks.write() {
            g.retain(|m| m["urlPattern"].as_str() != Some(url_pattern));
            g.push(rule);
            g.clone()
        } else {
            vec![rule]
        };
        let encoded = serde_json::to_string(&all).unwrap_or_else(|_| "[]".to_string());
        let _ = self
            .evaluate(&format!("window.__onethyMocks = {encoded}; true"), tab_id)
            .await;
        Ok(all)
    }

    pub async fn clear_mocks(&self, tab_id: Option<&str>) -> Result<(), BrowserError> {
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("network mocking is not supported for native tabs".into()));
        }
        if let Ok(mut g) = self.mocks.write() {
            g.clear();
        }
        let _ = self.evaluate("window.__onethyMocks = []; true", tab_id).await;
        Ok(())
    }

    pub async fn show_agent_overlay(
        &self,
        kind: &str,
        x: Option<f64>,
        y: Option<f64>,
        label: Option<&str>,
        tab_id: Option<&str>,
    ) {
        self.show_agent_overlay_rect(kind, x, y, None, label, tab_id)
            .await;
    }

    pub async fn show_agent_overlay_rect(
        &self,
        kind: &str,
        x: Option<f64>,
        y: Option<f64>,
        rect: Option<Value>,
        label: Option<&str>,
        tab_id: Option<&str>,
    ) {
        let payload = json!({
            "kind": kind,
            "x": x,
            "y": y,
            "rect": rect,
            "label": label,
        });
        let script = format!("window.__onethyShowOverlay && window.__onethyShowOverlay({payload})");
        let _ = self.evaluate(&script, tab_id).await;
    }

    pub async fn hover_element_overlay(&self, x: f64, y: f64, tab_id: Option<&str>) {
        let script = format!(
            "(() => {{ if (!window.__onethyShowOverlay) return false; const el = document.elementFromPoint({x}, {y}); if (!el) return false; const r = el.getBoundingClientRect(); if (r.width < 1 || r.height < 1) return false; const tag = el.tagName.toLowerCase(); const id = el.id ? '#' + el.id : ''; const cls = typeof el.className === 'string' && el.className.trim() ? '.' + el.className.trim().split(/\\s+/)[0].slice(0, 18) : ''; window.__onethyShowOverlay({{ kind: 'pick', x: r.left + r.width / 2, y: r.top + r.height / 2, rect: {{ x: r.left, y: r.top, width: r.width, height: r.height }}, label: tag + id + cls }}); return true; }})()"
        );
        let _ = self.evaluate(&script, tab_id).await;
    }

    pub async fn scan_ports(&self) -> Vec<Value> {
        Self::scan_local_ports().await
    }

    pub async fn scan_local_ports() -> Vec<Value> {
        let ports: &[(u16, &str)] = &[
            (3000, "App"),
            (3001, "App"),
            (4097, "OnethyCode"),
            (4173, "Vite"),
            (4200, "Angular"),
            (4321, "Astro"),
            (5173, "Vite"),
            (5174, "Vite"),
            (5175, "Vite"),
            (6006, "Storybook"),
            (8000, "Server"),
            (8080, "Server"),
            (8787, "Worker"),
            (9000, "Server"),
        ];
        let mut handles = Vec::new();
        for &(port, label) in ports {
            handles.push(tokio::spawn(async move {
                let addr = format!("127.0.0.1:{port}");
                let open = tokio::time::timeout(
                    Duration::from_millis(140),
                    tokio::net::TcpStream::connect(&addr),
                )
                .await
                .is_ok_and(|res| res.is_ok());
                open.then(|| {
                    json!({
                        "port": port,
                        "label": label,
                        "url": format!("http://localhost:{port}/"),
                    })
                })
            }));
        }
        let mut out = Vec::new();
        for handle in handles {
            if let Ok(Some(item)) = handle.await {
                out.push(item);
            }
        }
        out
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
            save_history(&self.history_path, &h);
        }
    }

    pub fn clear_history(&self) {
        if let Ok(mut h) = self.history.write() {
            h.clear();
            save_history(&self.history_path, &h);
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
        #[cfg(windows)]
        if let Some(executable) = std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE") {
            let path = PathBuf::from(executable);
            let guard = self.native_tabs.lock().await;
            return BrowserStatus {
                available: path.is_file(),
                running: guard.is_some(),
                executable: Some(path.display().to_string()),
                cdp_url: None,
                tab_count: guard.as_ref().map(|tabs| tabs.tabs().count()).unwrap_or(0),
            };
        }
        let exe = Self::discover_executable();
        let external = Self::external_cdp_url();
        let candidate_urls = match self.state.try_lock() {
            Ok(guard) => {
                if let Some(ext) = external {
                    vec![ext]
                } else if let Some(b) = guard.as_ref() {
                    vec![b.cdp_url.clone()]
                } else {
                    self.read_saved_cdp_urls()
                }
            }
            Err(_) => {
                // Another task is currently launching/checking the browser; stay responsive.
                return BrowserStatus {
                    available: exe.is_some() || external.is_some(),
                    running: false,
                    executable: exe.map(|p| p.display().to_string()),
                    cdp_url: external,
                    tab_count: 0,
                };
            }
        };

        let mut running_info = (false, 0, None);
        for url in candidate_urls {
            if self.ping_cdp(&url).await {
                let count = self.fetch_targets(&url).await.map(|t| t.len()).unwrap_or(0);
                running_info = (true, count, Some(url));
                break;
            }
        }
        let (running, tab_count, cdp_url) = running_info;

        BrowserStatus {
            available: exe.is_some() || cdp_url.is_some(),
            running,
            executable: exe.map(|p| p.display().to_string()),
            cdp_url,
            tab_count,
        }
    }

    pub async fn list_tabs(&self) -> Result<Vec<BrowserTab>, BrowserError> {
        #[cfg(windows)]
        if std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            self.ensure_native_experimental().await?;
            return self.native_experimental_tabs().await;
        }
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
        let target_url = normalize_url(url.unwrap_or("about:blank"));
        validate_navigation_url(&target_url, &self.allowed_file_roots())?;
        #[cfg(windows)]
        if std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            let id = self.native_experimental_open(&target_url).await?;
            return Ok(BrowserTab { id: format!("native-{id}"), title: String::new(), url: target_url });
        }
        let cdp_url = self.ensure_cdp_url().await?;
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
        #[cfg(windows)]
        if let Some(id) = tab_id.strip_prefix("native-") {
            let id = id.parse::<u64>().map_err(|_| BrowserError::Protocol("invalid native tab ID".into()))?;
            let mut guard = self.native_tabs.lock().await;
            let tabs = guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?;
            while tabs.poll_event()?.is_some() {}
            tabs.select(id)?;
            self.native_foreground_revision.fetch_add(1, Ordering::Relaxed);
            let tab = tabs.tabs().find(|tab| tab.id == id).ok_or_else(|| BrowserError::Protocol("native tab not found".into()))?;
            return Ok(BrowserTab { id: format!("native-{id}"), title: tab.title.clone(), url: tab.url.clone() });
        }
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
        #[cfg(windows)]
        if tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            let mut guard = self.native_tabs.lock().await;
            let tabs = guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?;
            while tabs.poll_event()?.is_some() {}
            let id = tabs.active().ok_or_else(|| BrowserError::Protocol("no active native tab".into()))?;
            tabs.close(id)?;
            return Ok(tabs.tabs().map(|tab| BrowserTab { id: format!("native-{}", tab.id), title: tab.title.clone(), url: tab.url.clone() }).collect());
        }
        #[cfg(windows)]
        if let Some(id) = tab_id.and_then(|id| id.strip_prefix("native-")) {
            let id = id.parse::<u64>().map_err(|_| BrowserError::Protocol("invalid native tab ID".into()))?;
            let mut guard = self.native_tabs.lock().await;
            let tabs = guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?;
            while tabs.poll_event()?.is_some() {}
            tabs.close(id)?;
            return Ok(tabs.tabs().map(|tab| BrowserTab { id: format!("native-{}", tab.id), title: tab.title.clone(), url: tab.url.clone() }).collect());
        }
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
        #[cfg(windows)]
        if std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            self.stop_native_experimental().await;
            return;
        }
        self.hub.reset().await;
        let mut guard = self.state.lock().await;
        if let Some(launched) = guard.take() {
            if launched.uses_primary_profile {
                let _ = fs::remove_file(self.cdp_port_file());
            }
            if let Some(mut child) = launched.child {
                let _ = child.kill().await;
            }
        }
        if let Ok(mut active) = self.active_tab_id.write() {
            *active = None;
        }
        let temp_inc = self.incognito_dir.write().ok().and_then(|mut g| g.take());
        if let Some(dir) = temp_inc {
            let _ = fs::remove_dir_all(dir);
        }
    }

    async fn install_telemetry_target(&self, cdp_url: &str, target: &CdpTarget) {
        let _ = self
            .cdp_target_call_timeout(
                cdp_url,
                target,
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": TELEMETRY_SCRIPT }),
                Duration::from_millis(1200),
            )
            .await;
        let _ = self
            .cdp_target_call_timeout(
                cdp_url,
                target,
                "Runtime.evaluate",
                json!({ "expression": TELEMETRY_SCRIPT, "returnByValue": true }),
                Duration::from_millis(1500),
            )
            .await;
    }

    /// Ultra-fast UI navigation (<25ms): commits `Page.navigate` immediately over the persistent CDP hub
    /// without blocking on external network subresources, while live frames & page events stream over WS.
    pub async fn navigate_fast(
        &self,
        url: &str,
        tab_id: Option<&str>,
    ) -> Result<BrowserTab, BrowserError> {
        self.navigate_with_mode(url, tab_id, false).await
    }

    pub async fn navigate(
        &self,
        url: &str,
        tab_id: Option<&str>,
    ) -> Result<BrowserTab, BrowserError> {
        self.navigate_with_mode(url, tab_id, true).await
    }

    async fn navigate_with_mode(
        &self,
        url: &str,
        tab_id: Option<&str>,
        wait_for_load: bool,
    ) -> Result<BrowserTab, BrowserError> {
        let normalized = normalize_url(url);
        validate_navigation_url(&normalized, &self.allowed_file_roots())?;
        #[cfg(windows)]
        if tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            self.ensure_native_experimental().await?;
            if let Some(id) = self.native_experimental_active().await {
                self.native_experimental_navigate(id, &normalized).await?;
                return self.native_experimental_tabs().await?.into_iter().find(|tab| tab.id == format!("native-{id}"))
                    .ok_or_else(|| BrowserError::Protocol("native tab closed during navigation".into()));
            }
            let id = self.native_experimental_open(&normalized).await?;
            return Ok(BrowserTab { id: format!("native-{id}"), title: String::new(), url: normalized });
        }
        #[cfg(windows)]
        if let Some(id) = tab_id.and_then(|id| id.strip_prefix("native-")) {
            let id = id.parse::<u64>().map_err(|_| BrowserError::Protocol("invalid native tab ID".into()))?;
            self.native_experimental_navigate(id, &normalized).await?;
            return self.native_experimental_tabs().await?.into_iter().find(|tab| tab.id == format!("native-{id}"))
                .ok_or_else(|| BrowserError::Protocol("native tab closed during navigation".into()));
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let mut hub_rx = self.hub.subscribe();

        let _ = self
            .cdp_target_call_timeout(
                &cdp_url,
                &target,
                "Page.navigate",
                json!({ "url": normalized }),
                Duration::from_secs(6),
            )
            .await?;

        if let Ok(mut guard) = self.active_tab_id.write() {
            *guard = Some(target.id.clone());
        }

        if !wait_for_load || normalized == "about:blank" {
            self.record_history(&normalized, &target.title);
            return Ok(BrowserTab {
                id: target.id,
                title: target.title,
                url: normalized,
            });
        }

        // Wait reactively for Page.loadEventFired / Page.frameStoppedLoading (bounded to 3.5s so slow ads/trackers never hang).
        let wait_deadline = tokio::time::Instant::now() + Duration::from_millis(3500);
        while tokio::time::Instant::now() < wait_deadline {
            match tokio::time::timeout(Duration::from_millis(300), hub_rx.recv()).await {
                Ok(Ok(cdp_hub::HubEvent::PageState {
                    target_id: tid,
                    loading: Some(false),
                    ..
                })) if tid == target.id => break,
                Ok(Err(_)) => break,
                _ => {}
            }
        }

        let updated = self
            .resolve_target(&cdp_url, Some(&target.id))
            .await
            .unwrap_or(target);
        self.install_telemetry_target(&cdp_url, &updated).await;
        self.apply_tab_state_after_nav(&cdp_url, &updated).await;
        self.update_nav_flags(&updated.id).await;
        let final_url = if updated.url.is_empty() {
            normalized
        } else {
            updated.url
        };
        self.record_history(&final_url, &updated.title);
        if let Ok(all) = self.fetch_targets(&cdp_url).await {
            let tabs: Vec<access::RestorableTab> = all
                .into_iter()
                .map(|t| access::RestorableTab {
                    url: t.url,
                    title: t.title,
                })
                .collect();
            self.access.save_session(tabs, final_url.clone());
        }
        Ok(BrowserTab {
            id: updated.id,
            title: updated.title,
            url: final_url,
        })
    }

    async fn apply_tab_state_after_nav(&self, cdp_url: &str, target: &CdpTarget) {
        let zoom = self.get_zoom();
        if (zoom - 1.0).abs() > 0.001 {
            let _ = self
                .cdp_target_call_timeout(
                    cdp_url,
                    target,
                    "Runtime.evaluate",
                    json!({ "expression": format!("document.documentElement.style.zoom = '{zoom}'; true") }),
                    Duration::from_millis(1200),
                )
                .await;
        }
        let mocks = self.list_mocks();
        if !mocks.is_empty() {
            let encoded = serde_json::to_string(&mocks).unwrap_or_else(|_| "[]".to_string());
            let _ = self
                .cdp_target_call_timeout(
                    cdp_url,
                    target,
                    "Runtime.evaluate",
                    json!({ "expression": format!("window.__onethyMocks = {encoded}; true") }),
                    Duration::from_millis(1200),
                )
                .await;
        }
        if self.is_recording() {
            let _ = self
                .cdp_target_call_timeout(
                    cdp_url,
                    target,
                    "Runtime.evaluate",
                    json!({ "expression": "window.__onethyRecorderActive = true; true" }),
                    Duration::from_millis(1200),
                )
                .await;
        }
        let scheme = self.get_color_scheme();
        if scheme != "auto" {
            let _ = self.set_color_scheme(&scheme, Some(&target.id)).await;
        }
        let throttle = self.get_throttle();
        if throttle != "online" {
            let _ = self.set_throttle(&throttle, Some(&target.id)).await;
        }
    }

    pub async fn refresh_nav_flags(&self, tab_id: Option<&str>) -> (bool, bool) {
        if let Some(tid) = tab_id.map(ToString::to_string).or_else(|| self.active_tab_id()) {
            self.update_nav_flags(&tid).await;
        }
        self.get_nav_flags()
    }

    async fn update_nav_flags(&self, tab_id: &str) {
        let Ok(cdp_url) = self.ensure_cdp_url().await else {
            return;
        };
        let Ok(target) = self.resolve_target(&cdp_url, Some(tab_id)).await else {
            return;
        };
        if let Ok(hist) = self
            .cdp_target_call_timeout(
                &cdp_url,
                &target,
                "Page.getNavigationHistory",
                json!({}),
                Duration::from_millis(1200),
            )
            .await
        {
            let idx = hist["currentIndex"].as_i64().unwrap_or(0);
            let len = hist["entries"].as_array().map(|a| a.len() as i64).unwrap_or(0);
            if let Ok(mut g) = self.nav_flags.write() {
                *g = (idx > 0, idx + 1 < len);
            }
        }
    }

    pub async fn go_back(&self, tab_id: Option<&str>) -> Result<BrowserTab, BrowserError> {
        #[cfg(windows)]
        if tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            let id = self.native_experimental_active().await.ok_or_else(|| BrowserError::Protocol("no active native tab".into()))?;
            return self.native_navigation_action(id, "back").await;
        }
        #[cfg(windows)]
        if let Some(id) = tab_id.and_then(|id| id.strip_prefix("native-")) {
            return self.native_navigation_action(id.parse().map_err(|_| BrowserError::Protocol("invalid native tab ID".into()))?, "back").await;
        }
        self.history_step(-1, tab_id).await
    }

    pub async fn go_forward(&self, tab_id: Option<&str>) -> Result<BrowserTab, BrowserError> {
        #[cfg(windows)]
        if tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            let id = self.native_experimental_active().await.ok_or_else(|| BrowserError::Protocol("no active native tab".into()))?;
            return self.native_navigation_action(id, "forward").await;
        }
        #[cfg(windows)]
        if let Some(id) = tab_id.and_then(|id| id.strip_prefix("native-")) {
            return self.native_navigation_action(id.parse().map_err(|_| BrowserError::Protocol("invalid native tab ID".into()))?, "forward").await;
        }
        self.history_step(1, tab_id).await
    }

    async fn history_step(
        &self,
        delta: isize,
        tab_id: Option<&str>,
    ) -> Result<BrowserTab, BrowserError> {
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let hist = self
            .cdp_target_call(&cdp_url, &target, "Page.getNavigationHistory", json!({}))
            .await?;
        let idx = hist["currentIndex"].as_i64().unwrap_or(0) as isize;
        let len = hist["entries"].as_array().map(|a| a.len() as isize).unwrap_or(0);
        let next_idx = idx + delta;
        let mut target_url = target.url.clone();
        let mut target_title = target.title.clone();
        if next_idx >= 0 && next_idx < len {
            if let Some(entry) = hist["entries"].as_array().and_then(|arr| arr.get(next_idx as usize)) {
                if let Some(u) = entry["url"].as_str() {
                    target_url = u.to_string();
                }
                if let Some(t) = entry["title"].as_str() {
                    target_title = t.to_string();
                }
                if let Some(entry_id) = entry["id"].as_i64() {
                    let _ = self
                        .cdp_target_call(
                            &cdp_url,
                            &target,
                            "Page.navigateToHistoryEntry",
                            json!({ "entryId": entry_id }),
                        )
                        .await;
                }
            }
            if let Ok(mut g) = self.nav_flags.write() {
                *g = (next_idx > 0, next_idx + 1 < len);
            }
        }
        Ok(BrowserTab {
            id: target.id,
            title: target_title,
            url: target_url,
        })
    }

    pub async fn reload(&self, tab_id: Option<&str>) -> Result<BrowserTab, BrowserError> {
        #[cfg(windows)]
        if tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            let id = self.native_experimental_active().await.ok_or_else(|| BrowserError::Protocol("no active native tab".into()))?;
            return self.native_navigation_action(id, "reload").await;
        }
        #[cfg(windows)]
        if let Some(id) = tab_id.and_then(|id| id.strip_prefix("native-")) {
            return self.native_navigation_action(id.parse().map_err(|_| BrowserError::Protocol("invalid native tab ID".into()))?, "reload").await;
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let _ = self
            .cdp_target_call(&cdp_url, &target, "Page.reload", json!({}))
            .await?;
        Ok(BrowserTab {
            id: target.id,
            title: target.title,
            url: target.url,
        })
    }

    pub async fn stop(&self, tab_id: Option<&str>) -> Result<(), BrowserError> {
        #[cfg(windows)]
        if tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            let id = self.native_experimental_active().await.ok_or_else(|| BrowserError::Protocol("no active native tab".into()))?;
            self.native_navigation_action(id, "stop").await?;
            return Ok(());
        }
        #[cfg(windows)]
        if let Some(id) = tab_id.and_then(|id| id.strip_prefix("native-")) {
            self.native_navigation_action(id.parse().map_err(|_| BrowserError::Protocol("invalid native tab ID".into()))?, "stop").await?;
            return Ok(());
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let _ = self
            .cdp_target_call(&cdp_url, &target, "Page.stopLoading", json!({}))
            .await?;
        Ok(())
    }

    pub async fn evaluate(
        &self,
        expression: &str,
        tab_id: Option<&str>,
    ) -> Result<Value, BrowserError> {
        #[cfg(windows)]
        if tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            let id = self.native_experimental_active().await.ok_or_else(|| BrowserError::Protocol("no active native tab".into()))?;
            return self.native_experimental_cdp(id, "Runtime.evaluate", json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }), Duration::from_secs(10)).await;
        }
        #[cfg(windows)]
        if let Some(id) = tab_id.and_then(|id| id.strip_prefix("native-")) {
            let id = id.parse::<u64>().map_err(|_| BrowserError::Protocol("invalid native tab ID".into()))?;
            return self.native_experimental_cdp(id, "Runtime.evaluate", json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }), Duration::from_secs(10)).await;
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        self.cdp_target_call(
            &cdp_url,
            &target,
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
            "(() => {{ const el = document.querySelector({sel}); if (!el) return null; el.scrollIntoView({{ block: 'center', inline: 'center' }}); const r = el.getBoundingClientRect(); return {{ x: r.left + r.width / 2, y: r.top + r.height / 2, rect: {{ x: r.left, y: r.top, width: r.width, height: r.height }} }}; }})()"
        );
        let coord_res = self.evaluate(&coord_script, tab_id).await?;
        if let Some(pt) = coord_res
            .get("result")
            .and_then(|r| r.get("value"))
            .filter(|v| !v.is_null())
        {
            let x = pt["x"].as_f64().unwrap_or(0.0);
            let y = pt["y"].as_f64().unwrap_or(0.0);
            let rect = pt.get("rect").cloned();
            self.show_agent_overlay_rect("click", Some(x), Some(y), rect, Some(&format!("Click {target}")), tab_id).await;
            let clicks = if double_click { 2 } else { 1 };
            self.mouse_event("mousePressed", x, y, button, clicks, 0.0, 0.0, tab_id)
                .await?;
            self.mouse_event("mouseReleased", x, y, button, clicks, 0.0, 0.0, tab_id)
                .await?;
            self.record_action("click", &format!("Click {target}"), "done");
            return Ok("clicked".to_string());
        }
        Ok("not_found".to_string())
    }

    pub async fn hover(&self, target: &str, tab_id: Option<&str>) -> Result<String, BrowserError> {
        let sel = serde_json::to_string(&selector_for_target(target))
            .map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let script = format!(
            "(() => {{ const el = document.querySelector({sel}); if (!el) return null; el.scrollIntoView({{ block: 'center' }}); const r = el.getBoundingClientRect(); return {{ x: r.left + r.width / 2, y: r.top + r.height / 2, rect: {{ x: r.left, y: r.top, width: r.width, height: r.height }} }}; }})()"
        );
        let res = self.evaluate(&script, tab_id).await?;
        if let Some(pt) = res
            .get("result")
            .and_then(|r| r.get("value"))
            .filter(|v| !v.is_null())
        {
            let x = pt["x"].as_f64().unwrap_or(0.0);
            let y = pt["y"].as_f64().unwrap_or(0.0);
            let rect = pt.get("rect").cloned();
            self.show_agent_overlay_rect("hover", Some(x), Some(y), rect, Some(&format!("Hover {target}")), tab_id).await;
            self.record_action("hover", &format!("Hover {target}"), "done");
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
            "(() => {{ const el = document.querySelector({sel}); if (!el) return {{ status: 'not_found' }}; el.scrollIntoView({{ block: 'center' }}); el.focus(); const r = el.getBoundingClientRect(); const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value')?.set || Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value')?.set; if (el.isContentEditable) {{ el.textContent = {txt}; }} else if (setter && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA')) {{ setter.call(el, {txt}); }} else {{ el.value = {txt}; }} el.dispatchEvent(new Event('input', {{ bubbles: true }})); el.dispatchEvent(new Event('change', {{ bubbles: true }})); return {{ status: 'typed', x: r.left + r.width / 2, y: r.top + r.height / 2, rect: {{ x: r.left, y: r.top, width: r.width, height: r.height }} }}; }})()"
        );
        let res = self.evaluate(&script, tab_id).await?;
        let val = res.get("result").and_then(|r| r.get("value"));
        let status = val
            .and_then(|v| v.get("status"))
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        if status == "typed" {
            let x = val.and_then(|v| v["x"].as_f64());
            let y = val.and_then(|v| v["y"].as_f64());
            let rect = val.and_then(|v| v.get("rect")).cloned();
            self.show_agent_overlay_rect("type", x, y, rect, Some(&format!("Type into {target}")), tab_id).await;
            self.record_action("type", &format!("Type into {target}"), "done");
        }
        if status == "typed" && submit {
            self.press_key("Enter", tab_id).await?;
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
        #[cfg(windows)]
        let active_native_tab = if tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            Some(format!("native-{}", self.native_experimental_active().await.ok_or_else(|| BrowserError::Protocol("no active native tab".into()))?))
        } else { None };
        #[cfg(windows)]
        let tab_id = tab_id.or(active_native_tab.as_deref());
        #[cfg(windows)]
        if let Some(id) = tab_id.and_then(|id| id.strip_prefix("native-")) {
            let id = id.parse::<u64>().map_err(|_| BrowserError::Protocol("invalid native tab ID".into()))?;
            let (code, vk, text) = map_cdp_key(key);
            let mut down = json!({"type":"keyDown", "key":key, "code":code, "windowsVirtualKeyCode":vk});
            if let Some(text) = text { down["text"] = json!(text); }
            self.native_experimental_cdp(id, "Input.dispatchKeyEvent", down, Duration::from_secs(10)).await?;
            self.native_experimental_cdp(id, "Input.dispatchKeyEvent", json!({"type":"keyUp", "key":key, "code":code, "windowsVirtualKeyCode":vk}), Duration::from_secs(10)).await?;
            return Ok(());
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let (code, vk, text) = map_cdp_key(key);
        let mut down = json!({ "type": "keyDown", "key": key, "code": code, "windowsVirtualKeyCode": vk });
        if let Some(t) = text {
            down["text"] = Value::String(t.to_string());
        }
        let _ = self
            .cdp_target_call(&cdp_url, &target, "Input.dispatchKeyEvent", down)
            .await?;
        let _ = self
            .cdp_target_call(
                &cdp_url,
                &target,
                "Input.dispatchKeyEvent",
                json!({ "type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk }),
            )
            .await?;
        Ok(())
    }

    pub async fn insert_text(&self, text: &str, tab_id: Option<&str>) -> Result<(), BrowserError> {
        #[cfg(windows)]
        let active_native_tab = if tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            Some(format!("native-{}", self.native_experimental_active().await.ok_or_else(|| BrowserError::Protocol("no active native tab".into()))?))
        } else { None };
        #[cfg(windows)]
        let tab_id = tab_id.or(active_native_tab.as_deref());
        #[cfg(windows)]
        if let Some(id) = tab_id.and_then(|id| id.strip_prefix("native-")) {
            let id = id.parse::<u64>().map_err(|_| BrowserError::Protocol("invalid native tab ID".into()))?;
            self.native_experimental_cdp(id, "Input.insertText", json!({"text":text}), Duration::from_secs(10)).await?;
            return Ok(());
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let _ = self
            .cdp_target_call(&cdp_url, &target, "Input.insertText", json!({ "text": text }))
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
        #[cfg(windows)]
        let active_native_tab = if tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            Some(format!("native-{}", self.native_experimental_active().await.ok_or_else(|| BrowserError::Protocol("no active native tab".into()))?))
        } else { None };
        #[cfg(windows)]
        let tab_id = tab_id.or(active_native_tab.as_deref());
        #[cfg(windows)]
        if let Some(id) = tab_id.and_then(|id| id.strip_prefix("native-")) {
            let id = id.parse::<u64>().map_err(|_| BrowserError::Protocol("invalid native tab ID".into()))?;
            let mut params = json!({"type":kind,"x":x,"y":y,"button":button,"clickCount":click_count});
            if kind == "mouseWheel" { params["deltaX"] = json!(delta_x); params["deltaY"] = json!(delta_y); }
            self.native_experimental_cdp(id, "Input.dispatchMouseEvent", params, Duration::from_secs(10)).await?;
            return Ok(());
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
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
            .cdp_target_call(&cdp_url, &target, "Input.dispatchMouseEvent", params)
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
        self.screenshot_with_options(tab_id, false).await
    }

    pub async fn screenshot_with_options(
        &self,
        tab_id: Option<&str>,
        full_page: bool,
    ) -> Result<PathBuf, BrowserError> {
        let bytes = self.screenshot_bytes(tab_id, "png", 90, full_page).await?;
        fs::create_dir_all(&self.screenshots_dir)?;
        let name = format!("shot-{}.png", uuid::Uuid::new_v4());
        let out = self.screenshots_dir.join(&name);
        fs::write(&out, bytes)?;
        let _ = self.recordings.record_artifact(out.clone(), name, "image/png", "screenshot");
        Ok(out)
    }

    pub async fn screenshot_bytes(
        &self,
        tab_id: Option<&str>,
        format: &str,
        quality: u8,
        full_page: bool,
    ) -> Result<Vec<u8>, BrowserError> {
        #[cfg(windows)]
        let active_native_tab = if tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            Some(format!("native-{}", self.native_experimental_active().await.ok_or_else(|| BrowserError::Protocol("no active native tab".into()))?))
        } else { None };
        #[cfg(windows)]
        let tab_id = tab_id.or(active_native_tab.as_deref());
        #[cfg(windows)]
        if let Some(id) = tab_id.and_then(|id| id.strip_prefix("native-")) {
            let id = id.parse::<u64>().map_err(|_| BrowserError::Protocol("invalid native tab ID".into()))?;
            let mut params = json!({"format":format});
            if format == "jpeg" || format == "webp" { params["quality"] = json!(quality.clamp(10, 100)); }
            if full_page {
                let metrics = self.native_experimental_cdp(id, "Page.getLayoutMetrics", json!({}), Duration::from_secs(10)).await?;
                params["clip"] = screenshot_full_page_clip(&metrics)?;
                params["captureBeyondViewport"] = json!(true);
            }
            let result = self.native_experimental_cdp(id, "Page.captureScreenshot", params, Duration::from_secs(10)).await?;
            let data = result["data"].as_str().ok_or_else(|| BrowserError::Protocol("missing base64 screenshot data".into()))?;
            return STANDARD.decode(data).map_err(|e| BrowserError::Protocol(e.to_string()));
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let mut params = json!({ "format": format });
        if format == "jpeg" || format == "webp" {
            params["quality"] = json!(quality.clamp(10, 100));
        }
        if full_page {
            params["captureBeyondViewport"] = json!(true);
        }
        let result = self
            .cdp_target_call(&cdp_url, &target, "Page.captureScreenshot", params)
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
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("PDF export is not supported for native tabs".into()));
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let result = self
            .cdp_target_call(
                &cdp_url,
                &target,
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
        let name = format!("page-{}.pdf", uuid::Uuid::new_v4());
        let out = self.screenshots_dir.join(&name);
        fs::write(&out, bytes)?;
        let _ = self.recordings.record_artifact(out.clone(), name, "application/pdf", "pdf");
        Ok(out)
    }

    pub async fn console_messages(
        &self,
        tab_id: Option<&str>,
        only_errors: bool,
    ) -> Result<Vec<Value>, BrowserError> {
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("console message capture is not supported for native tabs".into()));
        }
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
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("network request capture is not supported for native tabs".into()));
        }
        let filter = serde_json::to_string(url_contains.unwrap_or(""))
            .map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let script = format!(
            r#"(() => {{
                const f = {filter}.toLowerCase();
                const resEntries = (performance.getEntriesByType('resource') || []).slice(-100).map((e, i) => ({{
                    id: 'perf_' + i + '_' + Math.round(e.startTime || 0),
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

    pub async fn network_detail(
        &self,
        req_id: &str,
        tab_id: Option<&str>,
    ) -> Result<Value, BrowserError> {
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("network request details are not supported for native tabs".into()));
        }
        let id_json = serde_json::to_string(req_id).map_err(|e| BrowserError::Protocol(e.to_string()))?;
        let script = format!(
            r#"(() => {{
                const id = {id_json};
                const hit = (window.__onethyNet || []).find(x => x.id === id);
                if (!hit) return null;
                return {{
                    request: {{ id: hit.id, method: hit.method, url: hit.url, statusCode: hit.status, type: hit.type, durationMs: hit.durationMs, mocked: !!hit.mocked, failure: hit.error || null }},
                    requestHeaders: hit.requestHeaders || [],
                    responseHeaders: hit.responseHeaders || [],
                    requestBody: hit.requestBody || {{ state: 'empty' }},
                    responseBody: hit.responseBody || {{ state: 'empty' }}
                }};
            }})()"#
        );
        let res = self.evaluate(&script, tab_id).await?;
        Ok(res["result"]["value"].clone())
    }

    pub async fn clear_viewport_override(&self, tab_id: Option<&str>) -> Result<(), BrowserError> {
        #[cfg(windows)]
        if tab_id.is_some_and(|id| id.starts_with("native-"))
            || (tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            self.set_viewport_with_dpr(1280, 800, false, Some(1.0), tab_id).await?;
            return Ok(());
        }
        if let Ok(mut g) = self.viewport.write() {
            *g = (1280, 800);
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let _ = self
            .cdp_target_call(&cdp_url, &target, "Emulation.clearDeviceMetricsOverride", json!({}))
            .await;
        Ok(())
    }

    pub async fn get_storage(&self, tab_id: Option<&str>) -> Result<Value, BrowserError> {
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("combined storage inspection including cookies is not supported for native tabs; request local or session storage separately".into()));
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let cookies = self
            .cdp_target_call(&cdp_url, &target, "Network.getCookies", json!({}))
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
        if tab_id.is_some_and(|id| id.trim().starts_with("native-"))
            || (tab_id.is_none() && cfg!(windows) && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            return Err(BrowserError::Protocol("clearing all site data including cookies is not supported for native tabs; clear local or session storage separately".into()));
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let _ = self
            .cdp_target_call(&cdp_url, &target, "Network.clearBrowserCookies", json!({}))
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
        self.set_viewport_with_dpr(width, height, mobile, None, tab_id)
            .await
    }

    pub async fn set_viewport_with_dpr(
        &self,
        width: u32,
        height: u32,
        mobile: bool,
        dpr: Option<f64>,
        tab_id: Option<&str>,
    ) -> Result<(), BrowserError> {
        let w = width.clamp(280, 3840);
        let h = height.clamp(200, 2160);
        let scale = dpr.unwrap_or_else(|| self.get_dpr()).clamp(1.0, 2.0);
        #[cfg(windows)]
        let active_native_tab = if tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            Some(format!("native-{}", self.native_experimental_active().await.ok_or_else(|| BrowserError::Protocol("no active native tab".into()))?))
        } else { None };
        #[cfg(windows)]
        let tab_id = tab_id.or(active_native_tab.as_deref());
        #[cfg(windows)]
        if let Some(id) = tab_id.and_then(|id| id.strip_prefix("native-")) {
            if mobile {
                return Err(BrowserError::Protocol("native mobile emulation is not implemented".into()));
            }
            let id = id.parse::<u64>().map_err(|_| BrowserError::Protocol("invalid native tab ID".into()))?;
            self.native_experimental_resize(id, w, h, scale).await?;
            if let Ok(mut viewport) = self.viewport.write() { *viewport = (w, h); }
            if let Ok(mut dpr) = self.dpr.write() { *dpr = scale; }
            return Ok(());
        }
        if let Ok(mut g) = self.viewport.write() {
            *g = (w, h);
        }
        if let Ok(mut d) = self.dpr.write() {
            *d = scale;
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let _ = self
            .cdp_target_call(
                &cdp_url,
                &target,
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": w,
                    "height": h,
                    "deviceScaleFactor": scale,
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
        #[cfg(windows)]
        let active_native_tab = if tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
            Some(format!("native-{}", self.native_experimental_active().await.ok_or_else(|| BrowserError::Protocol("no active native tab".into()))?))
        } else { None };
        #[cfg(windows)]
        let tab_id = tab_id.or(active_native_tab.as_deref());
        #[cfg(windows)]
        if let Some(id) = tab_id.and_then(|id| id.strip_prefix("native-")) {
            let id = id.parse::<u64>().map_err(|_| BrowserError::Protocol("invalid native tab ID".into()))?;
            let mut params = json!({"accept":accept});
            if let Some(text) = prompt_text { params["promptText"] = json!(text); }
            self.native_experimental_cdp(id, "Page.handleJavaScriptDialog", params, Duration::from_secs(10)).await?;
            return Ok(());
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let target = self.resolve_target(&cdp_url, tab_id).await?;
        let mut params = json!({ "accept": accept });
        if let Some(txt) = prompt_text {
            params["promptText"] = json!(txt);
        }
        let _ = self
            .cdp_target_call(&cdp_url, &target, "Page.handleJavaScriptDialog", params)
            .await?;
        Ok(())
    }

    pub async fn file_upload(
        &self,
        target_sel: &str,
        paths: &[String],
        tab_id: Option<&str>,
    ) -> Result<String, BrowserError> {
        self.file_transfer(target_sel, paths, tab_id, false).await
    }

    async fn file_transfer(
        &self,
        target_sel: &str,
        paths: &[String],
        tab_id: Option<&str>,
        drop_files: bool,
    ) -> Result<String, BrowserError> {
        #[cfg(not(windows))]
        let _ = drop_files;
        #[cfg(windows)]
        if tab_id.is_some_and(|id| id.starts_with("native-"))
            || (tab_id.is_none() && std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some()) {
            let id = match tab_id {
                Some(id) => id.strip_prefix("native-").and_then(|s| s.parse::<u64>().ok()).ok_or_else(|| BrowserError::Protocol("invalid native tab ID".into()))?,
                None => self.native_experimental_active().await.ok_or_else(|| BrowserError::Protocol("no active native tab".into()))?,
            };
            if paths.is_empty() || paths.len() > 8 {
                return Err(BrowserError::Protocol("upload requires between 1 and 8 files".into()));
            }
            let selector = selector_for_target(target_sel);
            let doc = self.native_experimental_cdp(id, "DOM.getDocument", json!({}), Duration::from_secs(10)).await?;
            let node = self.native_experimental_cdp(id, "DOM.querySelector", json!({"nodeId":doc["root"]["nodeId"], "selector":selector}), Duration::from_secs(10)).await?;
            let node_id = node["nodeId"].as_i64().unwrap_or(0);
            if node_id == 0 { return Ok("not_found".into()); }
            let desc = self.native_experimental_cdp(id, "DOM.describeNode", json!({"nodeId":node_id}), Duration::from_secs(10)).await?;
            let backend = desc["node"]["backendNodeId"].as_i64().ok_or_else(|| BrowserError::Protocol("missing file target node".into()))?;
            let profile = {
                let mut guard = self.native_tabs.lock().await;
                let engine = guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?.engine_mut();
                if !engine.supports_agent_files() { return Err(BrowserError::Protocol("native engine does not support confined uploads".into())); }
                engine.profile().to_path_buf()
            };
            let root = profile.join("opencode-page-uploads");
            match fs::create_dir(&root) {
                Ok(()) => { fs::write(root.join(".opencode-page-uploads"), b"")?; }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let metadata = fs::symlink_metadata(&root)?;
                    use std::os::windows::fs::MetadataExt;
                    if !metadata.is_dir() || metadata.file_attributes() & 0x400 != 0 || !root.join(".opencode-page-uploads").is_file() {
                        return Err(BrowserError::Protocol("upload staging directory is not owned by the browser".into()));
                    }
                }
                Err(error) => return Err(error.into()),
            }
            let tab_dir = root.join(id.to_string());
            match fs::create_dir(&tab_dir) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    use std::os::windows::fs::MetadataExt;
                    let metadata = fs::symlink_metadata(&tab_dir)?;
                    if !metadata.is_dir() || metadata.file_attributes() & 0x400 != 0 {
                        return Err(BrowserError::Protocol("upload tab directory must not be a reparse point".into()));
                    }
                }
                Err(error) => return Err(error.into()),
            }
            let dir = tab_dir.join(uuid::Uuid::new_v4().simple().to_string());
            fs::create_dir(&dir)?;
            let result = async {
                let mut staged = Vec::new();
                let mut total = 0u64;
                for (index, path) in paths.iter().enumerate() {
                    let source = PathBuf::from(path);
                    use std::os::windows::fs::MetadataExt;
                    let metadata = fs::symlink_metadata(&source)?;
                    if !metadata.is_file() || metadata.file_attributes() & 0x400 != 0 { return Err(BrowserError::Protocol("upload source must be a regular file without a reparse point".into())); }
                    let limit = 5 * 1024 * 1024u64;
                    if metadata.len() > limit - total { return Err(BrowserError::Protocol("upload exceeds 5 MiB limit".into())); }
                    let name = source.file_name().ok_or_else(|| BrowserError::Protocol("upload source has no file name".into()))?;
                    let destination = dir.join(format!("{index}")).join(name);
                    fs::create_dir_all(destination.parent().unwrap())?;
                    let mut input = std::io::Read::take(fs::File::open(source)?, limit - total + 1);
                    let mut output = fs::File::create(&destination)?;
                    let copied = std::io::copy(&mut input, &mut output)?;
                    if copied > limit - total { return Err(BrowserError::Protocol("upload exceeds 5 MiB limit".into())); }
                    total += copied;
                    staged.push(destination.to_string_lossy().into_owned());
                }
                if drop_files {
                    let original_tab = {
                        let mut guard = self.native_tabs.lock().await;
                        let tabs = guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?;
                        while tabs.poll_event()?.is_some() {}
                        tabs.stable_tab(id)?
                    };
                    let selector = serde_json::to_string(&selector).map_err(|e| BrowserError::Protocol(e.to_string()))?;
                    let expression = format!("(() => {{ const e=document.querySelector({selector}); if(!e)return null; const r=e.getBoundingClientRect(); const left=Math.max(0,r.left), right=Math.min(innerWidth,r.right), top=Math.max(0,r.top), bottom=Math.min(innerHeight,r.bottom); const x=(left+right)/2, y=(top+bottom)/2; return right>left && bottom>top && e.contains(document.elementFromPoint(x,y)) ? {{x,y}} : null; }})()");
                    let point = self.native_experimental_cdp(id, "Runtime.evaluate", json!({"expression":expression,"returnByValue":true}), Duration::from_secs(10)).await?;
                    let point = &point["result"]["value"];
                    let x = point["x"].as_f64().ok_or_else(|| BrowserError::Protocol("drop target is not visible or is obstructed".into()))?;
                    let y = point["y"].as_f64().ok_or_else(|| BrowserError::Protocol("drop target is not visible or is obstructed".into()))?;
                    let request_id = {
                        let mut guard = self.native_tabs.lock().await;
                        let tabs = guard.as_mut().ok_or_else(|| BrowserError::Protocol("native engine not running".into()))?;
                        while tabs.poll_event()?.is_some() {}
                        let current = tabs.stable_tab(id)?;
                        if current.document != original_tab.document || current.url != original_tab.url {
                            return Err(BrowserError::Protocol("native tab changed before file drop".into()));
                        }
                        tabs.begin_drop_files(id, x, y, &staged)?
                    };
                    self.native_wait_response(request_id, Duration::from_secs(10)).await?;
                    Ok("dropped".to_string())
                } else {
                    self.native_upload_staged(id, backend, &staged).await?;
                    Ok("uploaded".to_string())
                }
            }.await;
            if result.is_err() { let _ = fs::remove_dir_all(&dir); }
            return result;
        }
        let cdp_url = self.ensure_cdp_url().await?;
        let tab = self.resolve_target(&cdp_url, tab_id).await?;
        let doc = self
            .cdp_target_call(&cdp_url, &tab, "DOM.getDocument", json!({}))
            .await?;
        let root_id = doc["root"]["nodeId"].as_u64().unwrap_or(1);
        let sel = selector_for_target(target_sel);
        let node = self
            .cdp_target_call(
                &cdp_url,
                &tab,
                "DOM.querySelector",
                json!({ "nodeId": root_id, "selector": sel }),
            )
            .await?;
        let node_id = node["nodeId"].as_u64().unwrap_or(0);
        if node_id == 0 {
            return Ok("not_found".to_string());
        }
        let _ = self
            .cdp_target_call(
                &cdp_url,
                &tab,
                "DOM.setFileInputFiles",
                json!({ "nodeId": node_id, "files": paths }),
            )
            .await?;
        Ok("uploaded".to_string())
    }

    pub async fn pickable_rects(&self, tab_id: Option<&str>) -> Result<Vec<Value>, BrowserError> {
        let script = r#"(() => {
            const out = [];
            const els = document.querySelectorAll('a,button,input,select,textarea,img,svg,h1,h2,h3,h4,p,li,label,section,article,header,nav,main,[role]');
            let idx = 1;
            for (const el of els) {
                if (out.length >= 220) break;
                const r = el.getBoundingClientRect();
                if (r.width < 4 || r.height < 4 || r.bottom < 0 || r.right < 0 || r.top > innerHeight || r.left > innerWidth) continue;
                const st = getComputedStyle(el);
                if (st.display === 'none' || st.visibility === 'hidden' || Number(st.opacity) === 0) continue;
                let ref = el.getAttribute('data-onethy-ref');
                if (!ref) {
                    ref = 'e' + (idx++);
                    el.setAttribute('data-onethy-ref', ref);
                }
                const tag = el.tagName.toLowerCase();
                const id = el.id ? '#' + el.id : '';
                const cls = typeof el.className === 'string' && el.className.trim() ? '.' + el.className.trim().split(/\s+/).slice(0, 2).join('.') : '';
                out.push({
                    ref,
                    tag,
                    role: el.getAttribute('role') || undefined,
                    selector: id ? `${tag}${id}` : `${tag}${cls}`,
                    label: (el.getAttribute('aria-label') || el.innerText || el.value || el.getAttribute('placeholder') || tag).trim().replace(/\s+/g, ' ').slice(0, 80),
                    rect: { x: Math.round(r.left), y: Math.round(r.top), w: Math.round(r.width), h: Math.round(r.height) }
                });
            }
            // Sort smallest-area first so hit-testing picks the most specific child element!
            out.sort((a, b) => (a.rect.w * a.rect.h) - (b.rect.w * b.rect.h));
            return out;
        })()"#;
        let res = self.evaluate(script, tab_id).await?;
        Ok(res["result"]["value"].as_array().cloned().unwrap_or_default())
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

fn map_cdp_key(key: &str) -> (&str, i32, Option<&str>) {
    match key {
        "Enter" => ("Enter", 13, Some("\r")),
        "Backspace" => ("Backspace", 8, None),
        "Tab" => ("Tab", 9, Some("\t")),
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
        "a" | "A" => ("KeyA", 65, Some(key)),
        "c" | "C" => ("KeyC", 67, Some(key)),
        "v" | "V" => ("KeyV", 86, Some(key)),
        "x" | "X" => ("KeyX", 88, Some(key)),
        "z" | "Z" => ("KeyZ", 90, Some(key)),
        "y" | "Y" => ("KeyY", 89, Some(key)),
        other => {
            let vk = other
                .chars()
                .next()
                .filter(|c| other.chars().count() == 1 && c.is_ascii())
                .map(|c| c.to_ascii_uppercase() as i32)
                .unwrap_or(0);
            (other, vk, (other.chars().count() == 1).then_some(other))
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
    async fn native_permission_failure_does_not_change_access_state() {
        let manager = BrowserManager::new_default();
        let before = manager.access.snapshot()["sitePermissions"].clone();
        let error = manager.permissions_set("https://example.invalid", "camera", true, Some("native-1")).await.unwrap_err();
        assert!(error.to_string().contains("native permissions are not supported"));
        assert_eq!(manager.access.snapshot()["sitePermissions"], before);
    }

    #[cfg(windows)]
    #[test]
    fn native_cookies_are_filtered_by_host_path_and_secure() {
        let cookies = vec![
            json!({"host":".example.com","path":"/app","name":"domain","value":"1","secure":false}),
            json!({"host":"example.com","path":"/","name":"host-only","value":"2","secure":false}),
            json!({"host":".evil-example.com","path":"/","name":"other","value":"3","secure":false}),
            json!({"host":"sub.example.com","path":"/apple","name":"path","value":"4","secure":false}),
            json!({"host":"sub.example.com","path":"/","name":"secure","value":"5","secure":true}),
        ];
        let filtered = filter_site_cookies("http://sub.example.com/app/page", &cookies).unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0]["name"], "domain");
    }

    #[tokio::test]
    async fn native_file_drop_fails_before_reading_sources() {
        let manager = BrowserManager::new_default();
        let error = manager.files_drop("body", &["nonexistent-file".into()], Some("native-1")).await.unwrap_err();
        assert!(error.to_string().contains("native engine not running") || error.to_string().contains("native browser is unavailable"));
        assert!(manager.state.lock().await.is_none());
    }

    #[tokio::test]
    async fn native_cookie_changes_fail_without_starting_legacy_browser() {
        let manager = BrowserManager::new_default();
        let set = manager.storage_set("cookies", "test", "value", None, None, Some("native-1")).await.unwrap_err();
        let clear = manager.storage_clear_kind("cookies", Some("native-1")).await.unwrap_err();
        assert!(set.to_string().contains("native cookie writes are disabled"));
        assert!(clear.to_string().contains("cookie changes are not supported for native tabs"));
        assert!(manager.state.lock().await.is_none());
    }

    #[tokio::test]
    async fn native_profiling_fails_without_starting_legacy_browser() {
        let manager = BrowserManager::new_default();
        assert!(manager.trace_start(None, Some("native-1")).await.unwrap_err().to_string().contains("not supported for native tabs"));
        assert!(manager.cpu_start(Some("native-1")).await.unwrap_err().to_string().contains("not supported for native tabs"));
        assert!(manager.heap_snapshot(Some("native-1")).await.unwrap_err().to_string().contains("not supported for native tabs"));
        assert!(manager.state.lock().await.is_none());
    }

    #[tokio::test]
    async fn native_emulation_failure_preserves_state_and_does_not_start_legacy_browser() {
        let manager = BrowserManager::new_default();
        let scheme = manager.get_color_scheme();
        let throttle = manager.get_throttle();
        assert!(manager.set_color_scheme("dark", Some("native-1")).await.unwrap_err().to_string().contains("not supported for native tabs"));
        assert!(manager.set_throttle("offline", Some("native-1")).await.unwrap_err().to_string().contains("not supported for native tabs"));
        assert_eq!(manager.get_color_scheme(), scheme);
        assert_eq!(manager.get_throttle(), throttle);
        assert!(manager.state.lock().await.is_none());
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires ONETHY_NATIVE_BROWSER_ENGINE pointing to the official engine"]
    async fn native_full_page_screenshot_integration() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let executable = PathBuf::from(std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").expect("engine path"));
        let temp = tempfile::tempdir().unwrap();
        let listener = TokioListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut request = [0; 4096];
                    let count = stream.read(&mut request).await.unwrap_or(0);
                    if String::from_utf8_lossy(&request[..count]).starts_with("GET /redirect ") {
                        let _ = stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: /redirected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                        return;
                    }
                    let body = "<!doctype html><title>Full page test</title><style>body{margin:0;height:2400px;background:linear-gradient(red,blue)}</style><input id='name'><input id='upload' type='file'><button id='submit' onclick=\"document.title=document.querySelector('#name').value\">Submit</button>";
                    let response = format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nSet-Cookie: protected_http=original; HttpOnly; Path=/\r\nSet-Cookie: protected_secure=original; Secure; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        let manager = BrowserManager::new_default();
        manager.start_native_experimental(executable, temp.path().join("profile"), temp.path().join("socket")).await.unwrap();
        let first = manager.navigate(&format!("http://{address}/"), None).await.unwrap();
        let redirected_tab = manager.navigate(&format!("http://{address}/redirect"), None).await.unwrap();
        assert_eq!(redirected_tab.url, format!("http://{address}/redirected"));
        let redirected = manager.evaluate("location.pathname", None).await.unwrap();
        assert_eq!(redirected["result"]["value"], "/redirected");
        let explicit = manager.navigate(&format!("http://{address}/redirect"), Some(&first.id)).await.unwrap();
        assert_eq!(explicit.url, format!("http://{address}/redirected"));
        let fragment = manager.navigate(&format!("http://{address}/redirected#section"), Some(&first.id)).await.unwrap();
        assert_eq!(fragment.url, format!("http://{address}/redirected#section"));
        assert!(manager.navigate("file:///C:/not-permitted.html", Some(&first.id)).await.is_err());
        assert!(manager.navigate("javascript:document.title='unsafe'", Some(&first.id)).await.is_err());
        let still_on_page = manager.evaluate("location.pathname + location.hash", Some(&first.id)).await.unwrap();
        assert_eq!(still_on_page["result"]["value"], "/redirected#section");
        let tab = first.id;
        let status = manager.status().await;
        let agent_files = manager.native_tabs.lock().await.as_mut().unwrap().engine_mut().supports_agent_files();
        println!("official engine agent_files capability: {agent_files}");
        assert!(status.available && status.running);
        assert_eq!(status.tab_count, 1);
        assert!(status.cdp_url.is_none());
        let id = tab.strip_prefix("native-").unwrap().parse::<u64>().unwrap();
        assert!(manager.native_find(id, "", true, false, false).await.is_err());
        manager.native_find(id, "Submit", true, false, false).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let found = loop {
            let mut guard = manager.native_tabs.lock().await;
            let tabs = guard.as_mut().unwrap();
            while tabs.poll_event().unwrap().is_some() {}
            if let Some(result) = tabs.find_result(id).filter(|r| r["final_update"] == true) { break result; }
            assert!(tokio::time::Instant::now() < deadline, "native find timed out");
            drop(guard);
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert!(found["count"].as_u64().unwrap() >= 1);
        assert!(manager.native_find(id, &"x".repeat(4097), true, false, false).await.is_err());
        manager.native_find(id, "nonexistent-unique-query-78249", true, false, false).await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let empty = loop {
            let mut guard = manager.native_tabs.lock().await;
            let tabs = guard.as_mut().unwrap();
            while tabs.poll_event().unwrap().is_some() {}
            if let Some(result) = tabs.find_result(id).filter(|r| r["final_update"] == true) { break result; }
            assert!(tokio::time::Instant::now() < deadline, "native find timed out");
            drop(guard);
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert_eq!(empty["count"], 0);
        manager.native_stop_find(id).await.unwrap();
        manager.navigate(&format!("http://{address}/"), None).await.unwrap();
        assert_eq!(manager.reload(None).await.unwrap().id, tab);
        manager.stop(None).await.unwrap();
        assert_eq!(manager.set_zoom_cdp(1.25, None).await.unwrap(), 1.25);
        assert_eq!(manager.get_zoom(), 1.25);
        assert!(manager.set_zoom_cdp(f64::NAN, None).await.is_err());
        assert_eq!(manager.get_zoom(), 1.25);
        assert_eq!(manager.set_zoom_cdp(1.0, None).await.unwrap(), 1.0);
        assert_eq!(manager.get_zoom(), 1.0);
        manager.set_viewport_with_dpr(640, 480, false, Some(1.0), None).await.unwrap();
        assert_eq!(manager.get_viewport(), (640, 480));
        assert!(manager.set_viewport(800, 600, true, None).await.is_err());
        assert_eq!(manager.get_viewport(), (640, 480));
        manager.clear_viewport_override(None).await.unwrap();
        assert_eq!(manager.get_viewport(), (1280, 800));
        let png = manager.screenshot_bytes(None, "png", 90, true).await.unwrap();
        assert!(png.len() >= 24 && &png[..8] == b"\x89PNG\r\n\x1a\n");
        let height = u32::from_be_bytes(png[20..24].try_into().unwrap());
        assert!(height >= 2400, "full-page PNG height: {height}");
        manager.evaluate("document.cookie = 'native_test=1; path=/'", None).await.unwrap();
        assert!(manager.native_site_cookie_count(id).await.unwrap() >= 1);
        let rejected = manager.native_upload_staged(id, 1, &["C:\\outside-upload-sandbox.txt".into()]).await.unwrap_err();
        assert!(rejected.to_string().contains("native CDP error"), "{rejected}");
        let uploads = temp.path().join("profile").join("opencode-page-uploads");
        let tab_uploads = uploads.join(id.to_string());
        fs::create_dir_all(&tab_uploads).unwrap();
        fs::write(uploads.join(".opencode-page-uploads"), b"").unwrap();
        let staged = tab_uploads.join("upload-test.txt");
        fs::write(&staged, b"native upload test").unwrap();
        let doc = manager.native_experimental_cdp(id, "DOM.getDocument", json!({}), Duration::from_secs(10)).await.unwrap();
        let node = manager.native_experimental_cdp(id, "DOM.querySelector", json!({"nodeId":doc["root"]["nodeId"], "selector":"#upload"}), Duration::from_secs(10)).await.unwrap();
        let desc = manager.native_experimental_cdp(id, "DOM.describeNode", json!({"nodeId":node["nodeId"]}), Duration::from_secs(10)).await.unwrap();
        let backend = desc["node"]["backendNodeId"].as_i64().unwrap();
        manager.native_upload_staged(id, backend, &[staged.to_string_lossy().into_owned()]).await.unwrap();
        let uploaded = manager.evaluate("document.querySelector('#upload').files[0].name", None).await.unwrap();
        assert_eq!(uploaded["result"]["value"], "upload-test.txt");
        manager.evaluate("document.body.innerHTML += '<div id=dropzone style=\"position:fixed;left:10px;top:10px;width:200px;height:100px;background:red;z-index:999\"></div>'; window.dropName=''; document.querySelector('#dropzone').ondragover=e=>e.preventDefault(); document.querySelector('#dropzone').ondrop=e=>{e.preventDefault(); window.dropName=e.dataTransfer.files[0]?.name || ''}", None).await.unwrap();
        assert!(manager.files_drop("#dropzone", &[], None).await.is_err());
        assert!(manager.files_drop("#dropzone", &vec![staged.to_string_lossy().into_owned(); 9], None).await.is_err());
        assert!(manager.files_drop("#dropzone", &[temp.path().join("missing-file").to_string_lossy().into_owned()], None).await.is_err());
        let oversized = temp.path().join("oversized.bin");
        fs::File::create(&oversized).unwrap().set_len(5 * 1024 * 1024 + 1).unwrap();
        assert!(manager.files_drop("#dropzone", &[oversized.to_string_lossy().into_owned()], None).await.unwrap_err().to_string().contains("5 MiB"));
        let dropped = manager.files_drop("#dropzone", &[staged.to_string_lossy().into_owned()], None).await.unwrap();
        assert_eq!(dropped["status"], "dropped");
        let name = manager.evaluate("window.dropName", None).await.unwrap();
        assert_eq!(name["result"]["value"], "upload-test.txt");
        manager.evaluate("document.querySelector('#dropzone').style.left='-500px'", None).await.unwrap();
        assert!(manager.files_drop("#dropzone", &[staged.to_string_lossy().into_owned()], None).await.unwrap_err().to_string().contains("not visible or is obstructed"));
        manager.evaluate("document.querySelector('#dropzone').style.left='10px'; document.body.innerHTML += '<div id=cover style=\"position:fixed;left:10px;top:10px;width:200px;height:100px;background:blue;z-index:1000\"></div>'", None).await.unwrap();
        assert!(manager.files_drop("#dropzone", &[staged.to_string_lossy().into_owned()], None).await.unwrap_err().to_string().contains("not visible or is obstructed"));
        manager.evaluate("document.querySelector('#cover').remove(); document.querySelector('#dropzone').remove()", None).await.unwrap();
        manager.storage_set("local", "integration-key", "integration-value", None, None, None).await.unwrap();
        let storage = manager.storage_get_kind("local", None).await.unwrap();
        assert!(storage.iter().any(|item| item["name"] == "integration-key" && item["value"] == "integration-value"));
        manager.storage_clear_kind("local", None).await.unwrap();
        assert!(manager.storage_get_kind("local", None).await.unwrap().is_empty());
        manager.navigate(&format!("http://localhost:{}/", address.port()), None).await.unwrap();
        manager.evaluate("document.cookie='other_host=secret; path=/'", None).await.unwrap();
        let localhost_cookies = manager.storage_get_kind("cookies", None).await.unwrap();
        assert!(localhost_cookies.iter().any(|item| item["name"] == "other_host" && item["value"] == "secret"));
        manager.navigate(&format!("http://{address}/"), None).await.unwrap();
        manager.evaluate("document.cookie='native_test=visible; path=/'", None).await.unwrap();
        let cookies = manager.storage_get_kind("cookies", None).await.unwrap();
        assert!(cookies.iter().any(|item| item["name"] == "native_test" && item["value"] == "visible"));
        assert!(!cookies.iter().any(|item| item["name"] == "other_host"));
        assert!(manager.get_storage(None).await.unwrap_err().to_string().contains("including cookies"));
        assert!(manager.clear_site_data(None).await.unwrap_err().to_string().contains("including cookies"));
        assert!(cookies.iter().any(|item| item["name"] == "protected_http" && item["value"] == "original"));
        for name in ["protected_http", "protected_secure", "new_cookie"] {
            assert!(manager.storage_set("cookies", name, "changed", None, None, None).await.unwrap_err().to_string().contains("disabled"));
        }
        let cookies = manager.storage_get_kind("cookies", None).await.unwrap();
        assert!(cookies.iter().any(|item| item["name"] == "protected_http" && item["value"] == "original"));
        assert!(!cookies.iter().any(|item| item["name"] == "new_cookie"));
        let request_id = manager.native_tabs.lock().await.as_mut().unwrap().begin_profile_cookies(id).unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let raw_cookies = loop {
            let mut guard = manager.native_tabs.lock().await;
            let tabs = guard.as_mut().unwrap();
            while tabs.poll_event().unwrap().is_some() {}
            if let Some(response) = tabs.take_cdp_response(request_id) { break response["cookies"].as_array().unwrap().clone(); }
            assert!(tokio::time::Instant::now() < deadline, "cookie profile request timed out");
            drop(guard);
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert!(raw_cookies.iter().any(|item| item["name"] == "protected_secure" && item["value"] == "original" && item["secure"] == true));
        assert!(raw_cookies.iter().any(|item| item["name"] == "protected_http" && item["value"] == "original" && item["http_only"] == true));
        assert!(manager.storage_clear_kind("cookies", None).await.unwrap_err().to_string().contains("not supported for native tabs"));
        manager.storage_set("session", "session-key", "session-value", None, None, None).await.unwrap();
        assert!(manager.storage_get_kind("session", None).await.unwrap().iter().any(|item| item["name"] == "session-key" && item["value"] == "session-value"));
        manager.storage_clear_kind("session", None).await.unwrap();
        assert!(manager.storage_get_kind("session", None).await.unwrap().is_empty());
        let accessibility = manager.native_experimental_cdp(id, "Accessibility.getFullAXTree", json!({}), Duration::from_secs(10)).await.unwrap();
        assert!(!accessibility["nodes"].as_array().unwrap().is_empty());
        let frames = manager.list_frames(None).await.unwrap();
        assert!(!frames.is_empty(), "frame tree should include the main frame");
        let snapshot = manager.snapshot(None).await.unwrap();
        assert!(snapshot.contains("Submit"), "snapshot: {snapshot}");
        assert_eq!(manager.type_text("#name", "native integration", None).await.unwrap(), "typed");
        assert_eq!(manager.click("#submit", None).await.unwrap(), "clicked");
        manager.press_key("Tab", None).await.unwrap();
        let title = manager.evaluate("document.title", Some(&tab)).await.unwrap();
        assert_eq!(title["result"]["value"], "native integration");
        manager.navigate(&format!("http://{address}/second"), None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if manager.native_active_navigation_flags().await.unwrap().0 { break; }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }).await.expect("native back flag did not update");
        manager.go_back(None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let result = manager.evaluate("location.pathname", None).await.unwrap();
                if result["result"]["value"] == "/" { break; }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }).await.expect("back navigation did not reach first page");
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if manager.native_active_navigation_flags().await.unwrap().1 { break; }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }).await.expect("native forward flag did not update");
        manager.go_forward(None).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let result = manager.evaluate("location.pathname", None).await.unwrap();
                if result["result"]["value"] == "/second" { break; }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }).await.expect("forward navigation did not reach second page");
        let second_tab = manager.new_tab(Some("about:blank")).await.unwrap();
        let second = second_tab.id.strip_prefix("native-").unwrap().parse::<u64>().unwrap();
        assert!(manager.list_tabs().await.unwrap().iter().any(|item| item.id == second_tab.id));
        assert_ne!(id, second);
        assert_eq!(manager.native_experimental_active().await, Some(second));
        assert!(manager.native_experimental_tabs().await.unwrap().iter().any(|item| item.id == format!("native-{second}")));
        let revision = manager.native_foreground_revision();
        manager.select_tab(&format!("native-{id}")).await.unwrap();
        assert_eq!(manager.native_foreground_revision(), revision + 1);
        assert_eq!(manager.native_experimental_active().await, Some(id));
        manager.select_tab(&format!("native-{second}")).await.unwrap();
        let remaining = manager.close_tab(None).await.unwrap();
        assert!(!remaining.iter().any(|item| item.id == format!("native-{second}")));
        assert!(remaining.iter().any(|item| item.id == tab));
        assert!(manager.set_recording(true, None).await.is_err());
        assert!(!manager.is_recording());
        assert!(manager.recorded_steps(None).await.is_err());
        assert!(manager.clear_recorded_steps(None).await.is_err());
        let mocks = manager.list_mocks();
        assert!(manager.add_mock("*", 200, "text/plain", "test", None).await.is_err());
        assert!(manager.clear_mocks(None).await.is_err());
        assert!(manager.remove_mock(Some("missing"), None).await.is_err());
        assert_eq!(manager.list_mocks(), mocks);
        assert!(manager.network_requests(None, None).await.unwrap_err().to_string().contains("not supported for native tabs"));
        assert!(manager.network_detail("missing", None).await.unwrap_err().to_string().contains("not supported for native tabs"));
        assert!(manager.console_messages(None, false).await.unwrap_err().to_string().contains("not supported for native tabs"));
        assert!(manager.handle_dialog(true, None, None).await.is_err());
        assert!(manager.set_color_scheme("dark", None).await.is_err());
        assert!(manager.set_throttle("offline", None).await.is_err());
        assert!(manager.permissions_set("http://example.invalid", "camera", true, None).await.is_err());
        assert!(manager.trace_start(None, None).await.is_err());
        assert!(manager.cpu_start(None).await.is_err());
        assert!(manager.heap_snapshot(None).await.is_err());
        assert!(manager.files_drop("body", &["missing.txt".into()], None).await.is_err());
        assert!(manager.pdf_save(None, false, true).await.unwrap_err().to_string().contains("not supported for native tabs"));
        let source = temp.path().join("actual-upload.txt");
        fs::write(&source, b"integration upload").unwrap();
        let marker = uploads.join(".opencode-page-uploads");
        fs::remove_file(&marker).unwrap();
        assert!(manager.file_upload("#upload", &[source.to_string_lossy().into_owned()], None).await.unwrap_err().to_string().contains("not owned"));
        assert!(!marker.exists());
        fs::write(&marker, b"").unwrap();
        let oversized = temp.path().join("oversized.txt");
        let large = fs::File::create(&oversized).unwrap();
        large.set_len(5 * 1024 * 1024 + 1).unwrap();
        let staged_before = fs::read_dir(&tab_uploads).unwrap().count();
        assert!(manager.file_upload("#upload", &[oversized.to_string_lossy().into_owned()], None).await.unwrap_err().to_string().contains("5 MiB"));
        assert_eq!(fs::read_dir(&tab_uploads).unwrap().count(), staged_before);
        let too_many = vec![source.to_string_lossy().into_owned(); 9];
        assert!(manager.file_upload("#upload", &too_many, None).await.unwrap_err().to_string().contains("1 and 8"));
        assert_eq!(fs::read_dir(&tab_uploads).unwrap().count(), staged_before);
        assert_eq!(manager.file_upload("#upload", &[source.to_string_lossy().into_owned()], None).await.unwrap(), "uploaded");
        let actual = manager.evaluate("document.querySelector('#upload').files[0].name", None).await.unwrap();
        assert_eq!(actual["result"]["value"], "actual-upload.txt");
        assert!(manager.state.lock().await.is_none());
        manager.close_browser().await;
        assert!(!manager.native_experimental_running().await);
        assert!(!manager.status().await.running);
        server.abort();
    }

    #[cfg(windows)]
    #[test]
    fn native_full_page_clip_uses_css_dimensions_and_rejects_invalid_sizes() {
        assert_eq!(screenshot_full_page_clip(&json!({"cssContentSize":{"width": 400.1, "height": 1200.2}})).unwrap(), json!({"x":0,"y":0,"width":401.0,"height":1201.0,"scale":1}));
        assert!(screenshot_full_page_clip(&json!({"cssContentSize":{"width":0,"height":10}})).is_err());
        assert!(screenshot_full_page_clip(&json!({})).is_err());
    }

    #[test]
    fn normalizes_urls_and_selectors() {
        assert_eq!(normalize_url(""), "about:blank");
        assert_eq!(normalize_url("localhost:3000"), "http://localhost:3000");
        assert_eq!(normalize_url("127.0.0.1:5173/app"), "http://127.0.0.1:5173/app");
        assert_eq!(normalize_url("github.com"), "https://github.com");
        assert_eq!(normalize_url("https://example.com"), "https://example.com");
        assert_eq!(normalize_url("file:///C:/example.txt"), "file:///C:/example.txt");
        for url in ["javascript:alert(1)", "chrome://settings", "data:text/html,<script>1</script>"] {
            assert!(validate_navigation_url(&normalize_url(url), &[]).is_err());
        }
        assert!(normalize_url("rust cdp browser").starts_with("https://www.google.com/search?q="));
        assert_eq!(selector_for_target("@e12"), "[data-onethy-ref=\"e12\"]");
        assert_eq!(selector_for_target("e3"), "[data-onethy-ref=\"e3\"]");
        assert_eq!(selector_for_target("#submit"), "#submit");
    }

    #[test]
    fn bookmarks_toggle_adds_and_removes() {
        let bm_path = std::env::temp_dir().join(format!("onethy-bm-{}.json", uuid::Uuid::new_v4()));
        let hist_path = std::env::temp_dir().join(format!("onethy-hist-{}.json", uuid::Uuid::new_v4()));
        let mgr = BrowserManager {
            client: reqwest::Client::new(),
            profile_dir: std::env::temp_dir(),
            profiles_root: std::env::temp_dir(),
            profiles_path: std::env::temp_dir().join(format!("onethy-prof-{}.json", uuid::Uuid::new_v4())),
            screenshots_dir: std::env::temp_dir(),
            bookmarks_path: bm_path.clone(),
            history_path: hist_path.clone(),
            state: Mutex::new(None),
            #[cfg(windows)]
            native_tabs: Mutex::new(None),
            #[cfg(windows)]
            native_foreground_revision: AtomicU64::new(0),
            active_tab_id: RwLock::new(None),
            active_profile: RwLock::new("default".to_string()),
            incognito_dir: RwLock::new(None),
            profiles: RwLock::new(default_profiles()),
            allowed_file_roots: RwLock::new(Vec::new()),
            viewport: RwLock::new((1280, 800)),
            dpr: RwLock::new(1.0),
            zoom: RwLock::new(1.0),
            color_scheme: RwLock::new("auto".to_string()),
            throttle: RwLock::new("online".to_string()),
            control_mode: RwLock::new("idle".to_string()),
            timeline: RwLock::new(Vec::new()),
            recording: RwLock::new(false),
            mocks: RwLock::new(Vec::new()),
            nav_flags: RwLock::new((false, false)),
            bookmarks: RwLock::new(Vec::new()),
            history: RwLock::new(Vec::new()),
            handoff: RwLock::new(None),
            access: access::AccessState::load(&std::env::temp_dir()),
            recordings: std::sync::Arc::new(advanced::RecordingState::default()),
            hub: std::sync::Arc::new(cdp_hub::CdpHub::new(reqwest::Client::new(), TELEMETRY_SCRIPT)),
            next_id: AtomicU64::new(1),
        };
        let added = mgr.bookmarks_toggle("localhost:3000", "App");
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].url, "http://localhost:3000");
        let removed = mgr.bookmarks_toggle("http://localhost:3000", "App");
        assert!(removed.is_empty());
        let _ = fs::remove_file(bm_path);
        let _ = fs::remove_file(hist_path);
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

    #[test]
    fn validate_navigation_url_enforces_scheme_and_file_roots() {
        let root = std::env::temp_dir().join(format!("onethy-ws-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("mkdir");
        let inside = root.join("preview.html");
        fs::write(&inside, "<h1>ok</h1>").expect("write");
        let outside = std::env::temp_dir().join(format!("onethy-out-{}.html", uuid::Uuid::new_v4()));
        fs::write(&outside, "<h1>nope</h1>").expect("write");

        let to_file_url = |p: &Path| {
            let s = p.to_string_lossy().replace('\\', "/");
            if s.starts_with('/') {
                format!("file://{s}")
            } else {
                format!("file:///{s}")
            }
        };

        assert!(validate_navigation_url("https://github.com", std::slice::from_ref(&root)).is_ok());
        assert!(validate_navigation_url("http://localhost:4097", std::slice::from_ref(&root)).is_ok());
        assert!(validate_navigation_url("about:blank", std::slice::from_ref(&root)).is_ok());
        assert!(validate_navigation_url("javascript:alert(1)", std::slice::from_ref(&root)).is_err());
        assert!(validate_navigation_url("chrome://settings", std::slice::from_ref(&root)).is_err());
        assert!(validate_navigation_url("edge://flags", std::slice::from_ref(&root)).is_err());
        assert!(validate_navigation_url("data:text/html,<script>1</script>", std::slice::from_ref(&root)).is_err());
        assert!(validate_navigation_url(&to_file_url(&inside), std::slice::from_ref(&root)).is_ok());
        assert!(validate_navigation_url(&to_file_url(&outside), std::slice::from_ref(&root)).is_err());
        assert!(validate_navigation_url(&to_file_url(&inside), &[]).is_err());

        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_file(outside);
    }
}
