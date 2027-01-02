//! Native GPU-composited Chromium browser backend for OnethyCode Desktop on Windows.
//!
//! Uses Tauri v2 Multi-Webview (`Window::add_child`) backed by Microsoft Edge WebView2
//! directly composited on the Windows DWM GPU (60/120 FPS, 0ms input latency, zero
//! pixel-buffer WebSocket streaming), paired with direct `ICoreWebView2::CallDevToolsProtocolMethod`
//! and `GetDevToolsProtocolEventReceiver` so all 24 AI `browser_*` tools and DevTools
//! panels control the exact same live tab in real time.

#![cfg(windows)]

use async_trait::async_trait;
use onethy_browser::backend::{
    BackendCapabilities, BackendEvent, BrowserBackend, InputEvent, NavigationAction, TabSnapshot,
};
use onethy_browser::frames::BrowserFrame;
use onethy_browser::{BrowserError, BrowserResult};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, Rect, Webview, WebviewBuilder, WebviewUrl};
use tokio::sync::{broadcast, oneshot};
use url::Url;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2, ICoreWebView2DevToolsProtocolEventReceivedEventArgs,
    ICoreWebView2NewWindowRequestedEventArgs,
};
use webview2_com::{
    take_pwstr, CallDevToolsProtocolMethodCompletedHandler,
    DevToolsProtocolEventReceivedEventHandler, DocumentTitleChangedEventHandler,
    HistoryChangedEventHandler, NavigationCompletedEventHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, SourceChangedEventHandler,
};
use windows_core::{BOOL, PCWSTR, PWSTR};

const CDP_TIMEOUT: Duration = Duration::from_secs(18);
const GWL_STYLE: i32 = -16;
const WS_CLIPSIBLINGS: i32 = 0x0400_0000;
const SWP_NOSIZE: u32 = 0x0001;
const SWP_NOMOVE: u32 = 0x0002;
const SWP_NOACTIVATE: u32 = 0x0010;
const SWP_FRAMECHANGED: u32 = 0x0020;
const SWP_SHOWWINDOW: u32 = 0x0040;

#[link(name = "user32")]
extern "system" {
    fn GetWindowLongW(hwnd: *mut std::ffi::c_void, nindex: i32) -> i32;
    fn SetWindowLongW(hwnd: *mut std::ffi::c_void, nindex: i32, dwnewlong: i32) -> i32;
    fn SetWindowPos(
        hwnd: *mut std::ffi::c_void,
        hwnd_insert_after: *mut std::ffi::c_void,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        uflags: u32,
    ) -> i32;
}

unsafe fn ensure_hwnd_clipsiblings(hwnd: *mut std::ffi::c_void, raise_to_top: bool) {
    if hwnd.is_null() {
        return;
    }
    let style = GetWindowLongW(hwnd, GWL_STYLE);
    if (style & WS_CLIPSIBLINGS) == 0 {
        SetWindowLongW(hwnd, GWL_STYLE, style | WS_CLIPSIBLINGS);
        let _ = SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
    if raise_to_top {
        // HWND_TOP == 0
        let _ = SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

const CDP_SUBSCRIBED_EVENTS: &[&str] = &[
    "Runtime.consoleAPICalled",
    "Log.entryAdded",
    "Network.requestWillBeSent",
    "Network.responseReceived",
    "Network.loadingFinished",
    "Network.loadingFailed",
];

#[derive(Debug, Clone)]
struct GpuViewport {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    visible: bool,
    active_tab_id: Option<u64>,
}

impl Default for GpuViewport {
    fn default() -> Self {
        Self {
            x: 720.0,
            y: 120.0,
            width: 600.0,
            height: 680.0,
            visible: false,
            active_tab_id: None,
        }
    }
}

struct GpuTab {
    webview: Webview,
    #[allow(dead_code)]
    profile_id: String,
    #[allow(dead_code)]
    snapshot: Arc<Mutex<TabSnapshot>>,
}

pub struct WebView2GpuBackend {
    app: AppHandle,
    initialized: AtomicBool,
    profiles: Mutex<HashMap<String, PathBuf>>,
    tabs: Mutex<HashMap<u64, GpuTab>>,
    viewport: Mutex<GpuViewport>,
    events_tx: broadcast::Sender<BackendEvent>,
    frames_tx: broadcast::Sender<u64>,
}

impl WebView2GpuBackend {
    pub fn new(app: AppHandle) -> Arc<Self> {
        let (events_tx, _) = broadcast::channel(512);
        let (frames_tx, _) = broadcast::channel(16);
        Arc::new(Self {
            app,
            initialized: AtomicBool::new(true),
            profiles: Mutex::new(HashMap::new()),
            tabs: Mutex::new(HashMap::new()),
            viewport: Mutex::new(GpuViewport::default()),
            events_tx,
            frames_tx,
        })
    }

    fn tab_webview(&self, tab_id: u64) -> BrowserResult<Webview> {
        self.tabs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&tab_id)
            .map(|t| t.webview.clone())
            .ok_or(BrowserError::TabNotFound(tab_id))
    }

    /// Called by the Browser UI (`browser_gpu_bounds` Tauri command) whenever `#stage-wrap`
    /// resizes, moves, hides/shows, or a modal/menu opens over the main window.
    pub fn update_viewport(&self, x: f64, y: f64, width: f64, height: f64, visible: bool) {
        let active_id = {
            let mut vp = self.viewport.lock().unwrap_or_else(|e| e.into_inner());
            if width >= 16.0 && height >= 16.0 {
                vp.x = x.max(0.0);
                vp.y = y.max(0.0);
                vp.width = width;
                vp.height = height;
            }
            vp.visible = visible;
            vp.active_tab_id
        };
        self.sync_tab_visibility_and_bounds(active_id);
    }

    pub fn open_devtools_active(&self) -> bool {
        let active_id = self
            .viewport
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_tab_id;
        let Some(id) = active_id else {
            return false;
        };
        let Ok(wv) = self.tab_webview(id) else {
            return false;
        };
        let _ = wv.with_webview(|platform| unsafe {
            if let Ok(core) = platform.controller().CoreWebView2() {
                let _ = core.OpenDevToolsWindow();
            }
        });
        true
    }

    fn sync_tab_visibility_and_bounds(&self, active_id: Option<u64>) {
        // Ensure main WebView2 sibling HWND has WS_CLIPSIBLINGS so it never paints over GPU child tabs.
        if let Some(main_wv) = self.app.get_webview("main") {
            let _ = main_wv.with_webview(|platform| unsafe {
                let mut hwnd_raw: *mut std::ffi::c_void = std::ptr::null_mut();
                if platform
                    .controller()
                    .ParentWindow(&mut hwnd_raw as *mut _ as *mut _)
                    .is_ok()
                {
                    ensure_hwnd_clipsiblings(hwnd_raw, false);
                }
            });
        }

        let vp = self.viewport.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let tab_list: Vec<(u64, Webview)> = self
            .tabs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(id, t)| (*id, t.webview.clone()))
            .collect();

        let rect = Rect {
            position: LogicalPosition::new(vp.x, vp.y).into(),
            size: LogicalSize::new(vp.width.max(100.0), vp.height.max(100.0)).into(),
        };
        for (id, wv) in tab_list {
            let should_show = vp.visible && active_id == Some(id) && vp.width >= 32.0 && vp.height >= 32.0;
            if should_show {
                let _ = wv.set_bounds(rect);
                let _ = wv.show();
                let _ = wv.with_webview(|platform| unsafe {
                    let mut hwnd_raw: *mut std::ffi::c_void = std::ptr::null_mut();
                    if platform
                        .controller()
                        .ParentWindow(&mut hwnd_raw as *mut _ as *mut _)
                        .is_ok()
                    {
                        ensure_hwnd_clipsiblings(hwnd_raw, true);
                    }
                });
            } else {
                let _ = wv.hide();
            }
        }
    }

    fn attach_webview2_hooks(
        webview: &Webview,
        tab_id: u64,
        snapshot: Arc<Mutex<TabSnapshot>>,
        events_tx: broadcast::Sender<BackendEvent>,
    ) {
        let _ = webview.with_webview(move |platform| unsafe {
            let Ok(core) = platform.controller().CoreWebView2() else {
                return;
            };

            // 1. NavigationStarting -> loading = true
            {
                let snap = Arc::clone(&snapshot);
                let tx = events_tx.clone();
                let mut token: i64 = 0;
                let handler = NavigationStartingEventHandler::create(Box::new(move |wv, _args| {
                    if let Some(wv) = wv {
                        let s = refresh_snapshot(&wv, &snap, Some(true), false);
                        let _ = tx.send(BackendEvent::TabUpdated(s));
                    }
                    Ok(())
                }));
                let _ = core.add_NavigationStarting(&handler, &mut token);
            }

            // 2. NavigationCompleted -> loading = false, bump document generation
            {
                let snap = Arc::clone(&snapshot);
                let tx = events_tx.clone();
                let mut token: i64 = 0;
                let handler = NavigationCompletedEventHandler::create(Box::new(move |wv, _args| {
                    if let Some(wv) = wv {
                        let s = refresh_snapshot(&wv, &snap, Some(false), true);
                        let _ = tx.send(BackendEvent::TabUpdated(s));
                    }
                    Ok(())
                }));
                let _ = core.add_NavigationCompleted(&handler, &mut token);
            }

            // 3. SourceChanged -> SPA / URL updates
            {
                let snap = Arc::clone(&snapshot);
                let tx = events_tx.clone();
                let mut token: i64 = 0;
                let handler = SourceChangedEventHandler::create(Box::new(move |wv, _args| {
                    if let Some(wv) = wv {
                        let s = refresh_snapshot(&wv, &snap, None, false);
                        let _ = tx.send(BackendEvent::TabUpdated(s));
                    }
                    Ok(())
                }));
                let _ = core.add_SourceChanged(&handler, &mut token);
            }

            // 4. DocumentTitleChanged -> Tab title bar updates live
            {
                let snap = Arc::clone(&snapshot);
                let tx = events_tx.clone();
                let mut token: i64 = 0;
                let handler = DocumentTitleChangedEventHandler::create(Box::new(move |wv, _args| {
                    if let Some(wv) = wv {
                        let s = refresh_snapshot(&wv, &snap, None, false);
                        let _ = tx.send(BackendEvent::TabUpdated(s));
                    }
                    Ok(())
                }));
                let _ = core.add_DocumentTitleChanged(&handler, &mut token);
            }

            // 5. HistoryChanged -> Back / Forward buttons stay live
            {
                let snap = Arc::clone(&snapshot);
                let tx = events_tx.clone();
                let mut token: i64 = 0;
                let handler = HistoryChangedEventHandler::create(Box::new(move |wv, _args| {
                    if let Some(wv) = wv {
                        let s = refresh_snapshot(&wv, &snap, None, false);
                        let _ = tx.send(BackendEvent::TabUpdated(s));
                    }
                    Ok(())
                }));
                let _ = core.add_HistoryChanged(&handler, &mut token);
            }

            // 6. NewWindowRequested -> keep target="_blank" links inside OnethyCode tab
            {
                let mut token: i64 = 0;
                let handler = NewWindowRequestedEventHandler::create(Box::new(
                    move |wv: Option<ICoreWebView2>,
                          args: Option<ICoreWebView2NewWindowRequestedEventArgs>| {
                        if let (Some(wv), Some(args)) = (wv, args) {
                            let mut uri_raw = PWSTR::null();
                            if args.Uri(&mut uri_raw).is_ok() {
                                let uri = take_pwstr(uri_raw);
                                if uri.starts_with("http://") || uri.starts_with("https://") {
                                    let _ = args.SetHandled(true);
                                    let wide: Vec<u16> =
                                        uri.encode_utf16().chain(std::iter::once(0)).collect();
                                    let _ = wv.Navigate(PCWSTR(wide.as_ptr()));
                                }
                            }
                        }
                        Ok(())
                    },
                ));
                let _ = core.add_NewWindowRequested(&handler, &mut token);
            }

            // 7. CDP Event Receivers (Console, Log, Network) -> live DevTools + AI tools
            for &evt_name in CDP_SUBSCRIBED_EVENTS {
                let wide: Vec<u16> = evt_name.encode_utf16().chain(std::iter::once(0)).collect();
                if let Ok(receiver) = core.GetDevToolsProtocolEventReceiver(PCWSTR(wide.as_ptr())) {
                    let tx = events_tx.clone();
                    let method_owned = evt_name.to_string();
                    let mut token: i64 = 0;
                    let handler = DevToolsProtocolEventReceivedEventHandler::create(Box::new(
                        move |_wv,
                              args: Option<ICoreWebView2DevToolsProtocolEventReceivedEventArgs>| {
                            if let Some(args) = args {
                                let mut raw = PWSTR::null();
                                if args.ParameterObjectAsJson(&mut raw).is_ok() {
                                    let json_str = take_pwstr(raw);
                                    let params: Value =
                                        serde_json::from_str(&json_str).unwrap_or_else(|_| json!({}));
                                    let _ = tx.send(BackendEvent::CdpEvent {
                                        tab_id,
                                        method: method_owned.clone(),
                                        params,
                                        session_id: None,
                                    });
                                }
                            }
                            Ok(())
                        },
                    ));
                    let _ = receiver.add_DevToolsProtocolEventReceived(&handler, &mut token);
                }
            }
        });
    }
}

unsafe fn refresh_snapshot(
    core: &ICoreWebView2,
    snap_arc: &Arc<Mutex<TabSnapshot>>,
    loading_override: Option<bool>,
    bump_doc: bool,
) -> TabSnapshot {
    let mut url_raw = PWSTR::null();
    let url = if core.Source(&mut url_raw).is_ok() {
        take_pwstr(url_raw)
    } else {
        String::new()
    };
    let mut title_raw = PWSTR::null();
    let title = if core.DocumentTitle(&mut title_raw).is_ok() {
        take_pwstr(title_raw)
    } else {
        String::new()
    };
    let mut back = BOOL(0);
    let _ = core.CanGoBack(&mut back);
    let mut fwd = BOOL(0);
    let _ = core.CanGoForward(&mut fwd);

    let mut guard = snap_arc.lock().unwrap_or_else(|e| e.into_inner());
    let prev_base = guard.url.split('#').next().unwrap_or("").to_string();
    if !url.is_empty() {
        guard.url = url;
    }
    let url_changed = bump_doc && {
        let next_base = guard.url.split('#').next().unwrap_or("");
        !next_base.is_empty() && next_base != prev_base
    };
    if !title.is_empty() {
        guard.title = title;
    }
    if let Some(l) = loading_override {
        guard.loading = l;
    }
    guard.can_go_back = back.as_bool();
    guard.can_go_forward = fwd.as_bool();
    // Only invalidate @eN snapshot refs when the base URL actually navigated to a different page
    if url_changed {
        guard.document = guard.document.saturating_add(1);
    }
    guard.clone()
}

#[async_trait]
impl BrowserBackend for WebView2GpuBackend {
    async fn initialize(&self) -> BrowserResult<BackendCapabilities> {
        self.initialized.store(true, Ordering::SeqCst);
        Ok(self.capabilities())
    }

    async fn shutdown(&self) -> BrowserResult<()> {
        let tabs: Vec<GpuTab> = self
            .tabs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .map(|(_, t)| t)
            .collect();
        for t in tabs {
            let _ = t.webview.close();
        }
        Ok(())
    }

    fn is_initialized(&self) -> bool {
        self.initialized.load(Ordering::SeqCst)
    }

    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities {
            backend_name: "OnethyCode GPU WebView2 (Chromium)".to_string(),
            software_frames: false,
            hardware_acceleration: true,
            agent_files: true,
            find_in_page: true,
            cdp_supported: true,
            multi_profile: true,
        }
    }

    async fn create_session(&self, profile_id: &str, profile_dir: PathBuf) -> BrowserResult<()> {
        let _ = std::fs::create_dir_all(&profile_dir);
        self.profiles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(profile_id.to_string(), profile_dir);
        Ok(())
    }

    async fn close_session(&self, profile_id: &str) -> BrowserResult<()> {
        self.profiles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(profile_id);
        Ok(())
    }

    async fn create_tab(
        &self,
        profile_id: &str,
        tab_id: u64,
        url: &str,
        width: u32,
        height: u32,
        _scale: f64,
        focused: bool,
    ) -> BrowserResult<()> {
        let window = self
            .app
            .get_window("main")
            .ok_or_else(|| BrowserError::Protocol("main desktop window not available".into()))?;

        let parsed = Url::parse(if url.trim().is_empty() { "about:blank" } else { url })
            .unwrap_or_else(|_| Url::parse("about:blank").unwrap());

        let label = format!("onethy_gpu_tab_{tab_id}");
        let incognito = profile_id.starts_with("incognito");
        let profile_dir = self
            .profiles
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(profile_id)
            .cloned();

        let vp = self.viewport.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let w = if vp.width >= 32.0 { vp.width } else { width.max(320) as f64 };
        let h = if vp.height >= 32.0 { vp.height } else { height.max(240) as f64 };

        let mut builder = WebviewBuilder::new(&label, WebviewUrl::External(parsed.clone()));
        if let Some(dir) = profile_dir {
            builder = builder.data_directory(dir);
        }
        if incognito {
            builder = builder.incognito(true);
        }

        let webview = window
            .add_child(builder, LogicalPosition::new(vp.x, vp.y), LogicalSize::new(w, h))
            .map_err(|e| BrowserError::Protocol(format!("failed to create GPU WebView2 tab: {e}")))?;

        let snapshot = Arc::new(Mutex::new(TabSnapshot {
            tab_id,
            url: parsed.to_string(),
            title: String::new(),
            loading: parsed.as_str() != "about:blank",
            can_go_back: false,
            can_go_forward: false,
            load_error: None,
            document: 1,
        }));

        Self::attach_webview2_hooks(
            &webview,
            tab_id,
            Arc::clone(&snapshot),
            self.events_tx.clone(),
        );

        self.tabs.lock().unwrap_or_else(|e| e.into_inner()).insert(
            tab_id,
            GpuTab {
                webview,
                profile_id: profile_id.to_string(),
                snapshot,
            },
        );

        if focused {
            self.viewport
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .active_tab_id = Some(tab_id);
        }
        let active = self
            .viewport
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_tab_id;
        self.sync_tab_visibility_and_bounds(active);
        Ok(())
    }

    async fn close_tab(&self, tab_id: u64) -> BrowserResult<()> {
        let removed = self
            .tabs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&tab_id);
        if let Some(tab) = removed {
            let _ = tab.webview.close();
        }
        let next_active = {
            let mut vp = self.viewport.lock().unwrap_or_else(|e| e.into_inner());
            if vp.active_tab_id == Some(tab_id) {
                vp.active_tab_id = self
                    .tabs
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .keys()
                    .next()
                    .copied();
            }
            vp.active_tab_id
        };
        self.sync_tab_visibility_and_bounds(next_active);
        let _ = self.events_tx.send(BackendEvent::TabClosed { tab_id });
        Ok(())
    }

    async fn select_tab(&self, tab_id: u64) -> BrowserResult<()> {
        let _ = self.tab_webview(tab_id)?;
        self.viewport
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_tab_id = Some(tab_id);
        self.sync_tab_visibility_and_bounds(Some(tab_id));
        Ok(())
    }

    async fn navigate(&self, tab_id: u64, url: &str) -> BrowserResult<()> {
        let wv = self.tab_webview(tab_id)?;
        let parsed = Url::parse(url)
            .map_err(|e| BrowserError::InvalidInput(format!("invalid URL `{url}`: {e}")))?;
        wv.navigate(parsed)
            .map_err(|e| BrowserError::Protocol(format!("WebView2 navigate failed: {e}")))
    }

    async fn navigation_action(&self, tab_id: u64, action: NavigationAction) -> BrowserResult<()> {
        let wv = self.tab_webview(tab_id)?;
        match action {
            NavigationAction::ReloadIgnoreCache => {
                let _ = self
                    .execute_cdp(tab_id, "Page.reload", json!({ "ignoreCache": true }), None)
                    .await;
                return Ok(());
            }
            _ => {}
        }
        wv.with_webview(move |platform| unsafe {
            if let Ok(core) = platform.controller().CoreWebView2() {
                let _ = match action {
                    NavigationAction::Back => core.GoBack(),
                    NavigationAction::Forward => core.GoForward(),
                    NavigationAction::Reload | NavigationAction::ReloadIgnoreCache => core.Reload(),
                    NavigationAction::Stop => core.Stop(),
                };
            }
        })
        .map_err(|e| BrowserError::Protocol(format!("WebView2 nav action failed: {e}")))
    }

    async fn send_input(&self, tab_id: u64, event: InputEvent) -> BrowserResult<()> {
        match event {
            InputEvent::MouseMove { x, y, mods, .. } => {
                let _ = self
                    .execute_cdp(
                        tab_id,
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mouseMoved", "x": x, "y": y, "modifiers": mods }),
                        None,
                    )
                    .await;
            }
            InputEvent::MouseButton {
                x,
                y,
                button,
                clicks,
                mods,
                up,
            } => {
                let btn = match button.as_str() {
                    "secondary" | "right" => "right",
                    "middle" => "middle",
                    _ => "left",
                };
                let _ = self
                    .execute_cdp(
                        tab_id,
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": if up { "mouseReleased" } else { "mousePressed" },
                            "x": x,
                            "y": y,
                            "button": btn,
                            "clickCount": clicks.max(1),
                            "modifiers": mods
                        }),
                        None,
                    )
                    .await;
            }
            InputEvent::Wheel { x, y, dx, dy, mods } => {
                let _ = self
                    .execute_cdp(
                        tab_id,
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mouseWheel",
                            "x": x,
                            "y": y,
                            "deltaX": dx,
                            "deltaY": dy,
                            "modifiers": mods
                        }),
                        None,
                    )
                    .await;
            }
            InputEvent::Key {
                down,
                text,
                named,
                mods,
            } => {
                if down {
                    if let Some(ref txt) = text {
                        if !txt.is_empty() && mods == 0 {
                            let _ = self
                                .execute_cdp(tab_id, "Input.insertText", json!({ "text": txt }), None)
                                .await;
                            return Ok(());
                        }
                    }
                }
                let key = named
                    .or(text.clone())
                    .unwrap_or_else(|| "Unidentified".to_string());
                let _ = self
                    .execute_cdp(
                        tab_id,
                        "Input.dispatchKeyEvent",
                        json!({
                            "type": if down { "keyDown" } else { "keyUp" },
                            "key": key,
                            "text": if down { text.unwrap_or_default() } else { String::new() },
                            "modifiers": mods
                        }),
                        None,
                    )
                    .await;
            }
            InputEvent::Ime { commit, .. } => {
                if let Some(txt) = commit {
                    if !txt.is_empty() {
                        let _ = self
                            .execute_cdp(tab_id, "Input.insertText", json!({ "text": txt }), None)
                            .await;
                    }
                }
            }
        }
        Ok(())
    }

    async fn resize(&self, tab_id: u64, width: u32, height: u32, _scale: f64) -> BrowserResult<()> {
        let wv = self.tab_webview(tab_id)?;
        let _ = wv.set_size(LogicalSize::new(width.max(100) as f64, height.max(100) as f64));
        Ok(())
    }

    async fn set_zoom(&self, tab_id: u64, factor: f64) -> BrowserResult<()> {
        let wv = self.tab_webview(tab_id)?;
        wv.set_zoom(factor.clamp(0.25, 5.0))
            .map_err(|e| BrowserError::Protocol(format!("WebView2 set_zoom failed: {e}")))
    }

    async fn find(
        &self,
        tab_id: u64,
        query: &str,
        forward: bool,
        match_case: bool,
        _find_next: bool,
    ) -> BrowserResult<()> {
        let q = serde_json::to_string(query).unwrap_or_else(|_| "\"\"".to_string());
        let backwards = if forward { "false" } else { "true" };
        let case_s = if match_case { "true" } else { "false" };
        let expr = format!(
            "(() => {{ const ok = window.find({q}, {case_s}, {backwards}, true, false, false, false); return ok ? 1 : 0; }})()"
        );
        let found = self
            .execute_cdp(
                tab_id,
                "Runtime.evaluate",
                json!({ "expression": expr, "returnByValue": true }),
                None,
            )
            .await
            .ok()
            .and_then(|v| v.pointer("/result/value").and_then(Value::as_u64))
            .unwrap_or(0) as u32;
        let _ = self.events_tx.send(BackendEvent::FindResult {
            tab_id,
            active_match: found,
            count: found,
            final_update: true,
        });
        Ok(())
    }

    async fn stop_find(&self, tab_id: u64) -> BrowserResult<()> {
        let _ = self
            .execute_cdp(
                tab_id,
                "Runtime.evaluate",
                json!({ "expression": "window.getSelection && window.getSelection().removeAllRanges()" }),
                None,
            )
            .await;
        Ok(())
    }

    async fn capture_frame(&self, _tab_id: u64) -> BrowserResult<Option<BrowserFrame>> {
        // Direct GPU compositing renders directly to the Windows DWM surface; screenshots use CDP.
        Ok(None)
    }

    async fn execute_cdp(
        &self,
        tab_id: u64,
        method: &str,
        mut params: Value,
        _session_id: Option<&str>,
    ) -> BrowserResult<Value> {
        let wv = self.tab_webview(tab_id)?;
        // Chromium WebView2 suspends compositor frame production while ICoreWebView2Controller
        // is hidden (IsVisible=FALSE), causing `Page.captureScreenshot` to hang until timeout
        // whenever the Navegador side panel is closed or another tab is focused. Temporarily
        // reveal the tab off-screen so DWM produces a fresh frame without flashing on screen.
        let mut restore_after_screenshot: Option<Option<u64>> = None;
        if method == "Page.captureScreenshot" {
            if let Some(obj) = params.as_object_mut() {
                obj.entry("fromSurface".to_string()).or_insert(json!(true));
            }
            let vp = self.viewport.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let currently_visible =
                vp.visible && vp.active_tab_id == Some(tab_id) && vp.width >= 32.0 && vp.height >= 32.0;
            if !currently_visible {
                let cap_w = vp.width.max(1280.0);
                let cap_h = vp.height.max(800.0);
                let offscreen = Rect {
                    position: LogicalPosition::new(-32000.0, -32000.0).into(),
                    size: LogicalSize::new(cap_w, cap_h).into(),
                };
                let _ = wv.set_bounds(offscreen);
                let _ = wv.show();
                restore_after_screenshot = Some(vp.active_tab_id);
                tokio::time::sleep(Duration::from_millis(90)).await;
            }
        }
        let method_owned = method.to_string();
        let params_str = if params.is_null() {
            "{}".to_string()
        } else {
            params.to_string()
        };
        let (tx, rx) = oneshot::channel::<BrowserResult<Value>>();
        let tx_cell = Arc::new(Mutex::new(Some(tx)));

        let dispatch_method = method_owned.clone();
        let dispatch_cell = Arc::clone(&tx_cell);
        wv.with_webview(move |platform| unsafe {
            let send_err = |msg: String| {
                if let Some(sender) = dispatch_cell.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    let _ = sender.send(Err(BrowserError::Cdp {
                        method: dispatch_method.clone(),
                        message: msg,
                    }));
                }
            };
            let Ok(core) = platform.controller().CoreWebView2() else {
                send_err("ICoreWebView2 handle unavailable".into());
                return;
            };
            let method_w: Vec<u16> = dispatch_method
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let params_w: Vec<u16> = params_str
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let cb_cell = Arc::clone(&dispatch_cell);
            let cb_method = dispatch_method.clone();
            let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                move |hr, result_json| {
                    if let Some(sender) = cb_cell.lock().unwrap_or_else(|e| e.into_inner()).take() {
                        match hr {
                            Ok(()) => {
                                let val: Value = if result_json.trim().is_empty() {
                                    json!({})
                                } else {
                                    serde_json::from_str(&result_json)
                                        .unwrap_or_else(|_| json!({ "raw": result_json }))
                                };
                                let _ = sender.send(Ok(val));
                            }
                            Err(e) => {
                                let _ = sender.send(Err(BrowserError::Cdp {
                                    method: cb_method.clone(),
                                    message: format!("{e}: {result_json}"),
                                }));
                            }
                        }
                    }
                    Ok(())
                },
            ));
            if let Err(e) = core.CallDevToolsProtocolMethod(
                PCWSTR(method_w.as_ptr()),
                PCWSTR(params_w.as_ptr()),
                &handler,
            ) {
                send_err(format!("CallDevToolsProtocolMethod failed: {e}"));
            }
        })
        .map_err(|e| {
            if let Some(prev_active) = restore_after_screenshot.take() {
                self.sync_tab_visibility_and_bounds(prev_active);
            }
            BrowserError::Cdp {
                method: method_owned.clone(),
                message: format!("with_webview dispatch failed: {e}"),
            }
        })?;

        let result = match tokio::time::timeout(CDP_TIMEOUT, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(BrowserError::Cdp {
                method: method_owned,
                message: "CDP channel closed before response".into(),
            }),
            Err(_) => Err(BrowserError::Timeout(format!(
                "CDP `{method_owned}` timed out after {}s",
                CDP_TIMEOUT.as_secs()
            ))),
        };
        if let Some(prev_active) = restore_after_screenshot {
            self.sync_tab_visibility_and_bounds(prev_active);
        }
        result
    }

    async fn upload_files(
        &self,
        tab_id: u64,
        backend_node_id: i64,
        files: &[String],
    ) -> BrowserResult<Value> {
        self.execute_cdp(
            tab_id,
            "DOM.setFileInputFiles",
            json!({ "backendNodeId": backend_node_id, "files": files }),
            None,
        )
        .await
    }

    async fn drop_files(
        &self,
        tab_id: u64,
        x: f64,
        y: f64,
        files: &[String],
    ) -> BrowserResult<Value> {
        self.execute_cdp(
            tab_id,
            "Input.dispatchDragEvent",
            json!({
                "type": "drop",
                "x": x,
                "y": y,
                "data": { "items": [], "files": files, "dragOperationsMask": 1 }
            }),
            None,
        )
        .await
    }

    async fn site_cookies(&self, tab_id: u64) -> BrowserResult<Value> {
        self.execute_cdp(tab_id, "Network.getCookies", json!({}), None)
            .await
    }

    async fn answer_permission(
        &self,
        _tab_id: u64,
        _request_id: u64,
        _allow: bool,
        _persist: bool,
    ) -> BrowserResult<()> {
        Ok(())
    }

    async fn answer_dialog(
        &self,
        tab_id: u64,
        _request_id: u64,
        accept: bool,
        text: String,
    ) -> BrowserResult<()> {
        let _ = self
            .execute_cdp(
                tab_id,
                "Page.handleJavaScriptDialog",
                json!({ "accept": accept, "promptText": text }),
                None,
            )
            .await;
        Ok(())
    }

    async fn answer_auth(
        &self,
        _tab_id: u64,
        _request_id: u64,
        _username: Option<String>,
        _password: Option<String>,
    ) -> BrowserResult<()> {
        Ok(())
    }

    async fn sync_site_permissions(
        &self,
        _profile_id: &str,
        _entries: Vec<Value>,
    ) -> BrowserResult<()> {
        Ok(())
    }

    async fn set_native_viewport(
        &self,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        visible: bool,
    ) -> BrowserResult<()> {
        self.update_viewport(x, y, width, height, visible);
        Ok(())
    }

    async fn open_native_devtools(&self) -> BrowserResult<()> {
        self.open_devtools_active();
        Ok(())
    }

    fn subscribe_events(&self) -> broadcast::Receiver<BackendEvent> {
        self.events_tx.subscribe()
    }

    fn subscribe_frames(&self) -> broadcast::Receiver<u64> {
        self.frames_tx.subscribe()
    }
}
