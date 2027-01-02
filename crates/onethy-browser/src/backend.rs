use crate::frames::BrowserFrame;
use crate::BrowserResult;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;
use tokio::sync::broadcast;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BackendCapabilities {
    pub backend_name: String,
    pub software_frames: bool,
    pub hardware_acceleration: bool,
    pub agent_files: bool,
    pub find_in_page: bool,
    pub cdp_supported: bool,
    pub multi_profile: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TabSnapshot {
    pub tab_id: u64,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub load_error: Option<String>,
    pub document: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavigationAction {
    Back,
    Forward,
    Reload,
    ReloadIgnoreCache,
    Stop,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    MouseMove {
        x: f64,
        y: f64,
        mods: u32,
        leave: bool,
    },
    MouseButton {
        x: f64,
        y: f64,
        button: String,
        clicks: u32,
        mods: u32,
        up: bool,
    },
    Wheel {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        mods: u32,
    },
    Key {
        down: bool,
        text: Option<String>,
        named: Option<String>,
        mods: u32,
    },
    Ime {
        commit: Option<String>,
        preedit: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub enum BackendEvent {
    TabUpdated(TabSnapshot),
    TabClosed {
        tab_id: u64,
    },
    TabRefused {
        tab_id: u64,
        reason: String,
    },
    FindResult {
        tab_id: u64,
        active_match: u32,
        count: u32,
        final_update: bool,
    },
    PermissionRequest {
        id: u64,
        tab_id: u64,
        origin: String,
        permission: String,
    },
    Dialog {
        id: u64,
        tab_id: u64,
        kind: String,
        message: String,
        default_prompt: Option<String>,
    },
    AuthRequest {
        id: u64,
        tab_id: u64,
        host: String,
        realm: Option<String>,
        is_proxy: bool,
    },
    CdpEvent {
        tab_id: u64,
        method: String,
        params: Value,
        session_id: Option<String>,
    },
    Disconnected {
        profile_id: String,
        reason: String,
    },
}

/// Engine-agnostic abstraction for native browser backends.
/// The first implementation is `CefBackend`; future backends (e.g. Servo, WebKit,
/// or WebGPU-composited Chromium) implement this trait without touching Runtime,
/// Gateway, Agent Tools, or UI.
#[async_trait]
pub trait BrowserBackend: Send + Sync {
    async fn initialize(&self) -> BrowserResult<BackendCapabilities>;
    async fn shutdown(&self) -> BrowserResult<()>;
    fn is_initialized(&self) -> bool;
    fn capabilities(&self) -> BackendCapabilities;

    /// Ensures an isolated engine session/process exists for the given profile directory.
    async fn create_session(&self, profile_id: &str, profile_dir: PathBuf) -> BrowserResult<()>;
    async fn close_session(&self, profile_id: &str) -> BrowserResult<()>;

    #[allow(clippy::too_many_arguments)]
    async fn create_tab(
        &self,
        profile_id: &str,
        tab_id: u64,
        url: &str,
        width: u32,
        height: u32,
        scale: f64,
        focused: bool,
    ) -> BrowserResult<()>;
    async fn close_tab(&self, tab_id: u64) -> BrowserResult<()>;
    async fn select_tab(&self, tab_id: u64) -> BrowserResult<()>;
    async fn navigate(&self, tab_id: u64, url: &str) -> BrowserResult<()>;
    async fn navigation_action(&self, tab_id: u64, action: NavigationAction) -> BrowserResult<()>;
    async fn send_input(&self, tab_id: u64, event: InputEvent) -> BrowserResult<()>;
    async fn resize(&self, tab_id: u64, width: u32, height: u32, scale: f64) -> BrowserResult<()>;
    async fn set_zoom(&self, tab_id: u64, factor: f64) -> BrowserResult<()>;
    async fn find(
        &self,
        tab_id: u64,
        query: &str,
        forward: bool,
        match_case: bool,
        find_next: bool,
    ) -> BrowserResult<()>;
    async fn stop_find(&self, tab_id: u64) -> BrowserResult<()>;

    async fn capture_frame(&self, tab_id: u64) -> BrowserResult<Option<BrowserFrame>>;
    async fn execute_cdp(
        &self,
        tab_id: u64,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> BrowserResult<Value>;

    async fn upload_files(
        &self,
        tab_id: u64,
        backend_node_id: i64,
        files: &[String],
    ) -> BrowserResult<Value>;
    async fn drop_files(
        &self,
        tab_id: u64,
        x: f64,
        y: f64,
        files: &[String],
    ) -> BrowserResult<Value>;
    async fn site_cookies(&self, tab_id: u64) -> BrowserResult<Value>;

    async fn answer_permission(
        &self,
        tab_id: u64,
        request_id: u64,
        allow: bool,
        persist: bool,
    ) -> BrowserResult<()>;
    async fn answer_dialog(
        &self,
        tab_id: u64,
        request_id: u64,
        accept: bool,
        text: String,
    ) -> BrowserResult<()>;
    async fn answer_auth(
        &self,
        tab_id: u64,
        request_id: u64,
        username: Option<String>,
        password: Option<String>,
    ) -> BrowserResult<()>;
    async fn sync_site_permissions(
        &self,
        profile_id: &str,
        entries: Vec<Value>,
    ) -> BrowserResult<()>;

    /// Updates native GPU child-webview logical coordinates and visibility inside the desktop window.
    async fn set_native_viewport(
        &self,
        _x: f64,
        _y: f64,
        _width: f64,
        _height: f64,
        _visible: bool,
    ) -> BrowserResult<()> {
        Ok(())
    }

    /// Opens native Chromium DevTools for the active GPU tab when supported.
    async fn open_native_devtools(&self) -> BrowserResult<()> {
        Ok(())
    }

    fn subscribe_events(&self) -> broadcast::Receiver<BackendEvent>;
    fn subscribe_frames(&self) -> broadcast::Receiver<u64>;
}

/// Thread-safe indirection over a `BrowserBackend` allowing desktop shells
/// (e.g. Tauri native GPU child WebView2 on Windows) to attach a hardware-accelerated
/// backend at startup while keeping CEF OSR as fallback for headless/web mode.
pub struct SwappableBackend {
    inner: std::sync::RwLock<std::sync::Arc<dyn BrowserBackend>>,
}

impl SwappableBackend {
    pub fn new(initial: std::sync::Arc<dyn BrowserBackend>) -> Self {
        Self {
            inner: std::sync::RwLock::new(initial),
        }
    }

    pub fn swap(&self, next: std::sync::Arc<dyn BrowserBackend>) {
        if let Ok(mut guard) = self.inner.write() {
            *guard = next;
        }
    }

    fn current(&self) -> std::sync::Arc<dyn BrowserBackend> {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

#[async_trait]
impl BrowserBackend for SwappableBackend {
    async fn initialize(&self) -> BrowserResult<BackendCapabilities> {
        self.current().initialize().await
    }
    async fn shutdown(&self) -> BrowserResult<()> {
        self.current().shutdown().await
    }
    fn is_initialized(&self) -> bool {
        self.current().is_initialized()
    }
    fn capabilities(&self) -> BackendCapabilities {
        self.current().capabilities()
    }
    async fn create_session(&self, profile_id: &str, profile_dir: PathBuf) -> BrowserResult<()> {
        self.current().create_session(profile_id, profile_dir).await
    }
    async fn close_session(&self, profile_id: &str) -> BrowserResult<()> {
        self.current().close_session(profile_id).await
    }
    async fn create_tab(
        &self,
        profile_id: &str,
        tab_id: u64,
        url: &str,
        width: u32,
        height: u32,
        scale: f64,
        focused: bool,
    ) -> BrowserResult<()> {
        self.current()
            .create_tab(profile_id, tab_id, url, width, height, scale, focused)
            .await
    }
    async fn close_tab(&self, tab_id: u64) -> BrowserResult<()> {
        self.current().close_tab(tab_id).await
    }
    async fn select_tab(&self, tab_id: u64) -> BrowserResult<()> {
        self.current().select_tab(tab_id).await
    }
    async fn navigate(&self, tab_id: u64, url: &str) -> BrowserResult<()> {
        self.current().navigate(tab_id, url).await
    }
    async fn navigation_action(&self, tab_id: u64, action: NavigationAction) -> BrowserResult<()> {
        self.current().navigation_action(tab_id, action).await
    }
    async fn send_input(&self, tab_id: u64, event: InputEvent) -> BrowserResult<()> {
        self.current().send_input(tab_id, event).await
    }
    async fn resize(&self, tab_id: u64, width: u32, height: u32, scale: f64) -> BrowserResult<()> {
        self.current().resize(tab_id, width, height, scale).await
    }
    async fn set_zoom(&self, tab_id: u64, factor: f64) -> BrowserResult<()> {
        self.current().set_zoom(tab_id, factor).await
    }
    async fn find(
        &self,
        tab_id: u64,
        query: &str,
        forward: bool,
        match_case: bool,
        find_next: bool,
    ) -> BrowserResult<()> {
        self.current()
            .find(tab_id, query, forward, match_case, find_next)
            .await
    }
    async fn stop_find(&self, tab_id: u64) -> BrowserResult<()> {
        self.current().stop_find(tab_id).await
    }
    async fn capture_frame(&self, tab_id: u64) -> BrowserResult<Option<BrowserFrame>> {
        self.current().capture_frame(tab_id).await
    }
    async fn execute_cdp(
        &self,
        tab_id: u64,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> BrowserResult<Value> {
        self.current()
            .execute_cdp(tab_id, method, params, session_id)
            .await
    }
    async fn upload_files(
        &self,
        tab_id: u64,
        backend_node_id: i64,
        files: &[String],
    ) -> BrowserResult<Value> {
        self.current()
            .upload_files(tab_id, backend_node_id, files)
            .await
    }
    async fn drop_files(
        &self,
        tab_id: u64,
        x: f64,
        y: f64,
        files: &[String],
    ) -> BrowserResult<Value> {
        self.current().drop_files(tab_id, x, y, files).await
    }
    async fn site_cookies(&self, tab_id: u64) -> BrowserResult<Value> {
        self.current().site_cookies(tab_id).await
    }
    async fn answer_permission(
        &self,
        tab_id: u64,
        request_id: u64,
        allow: bool,
        persist: bool,
    ) -> BrowserResult<()> {
        self.current()
            .answer_permission(tab_id, request_id, allow, persist)
            .await
    }
    async fn answer_dialog(
        &self,
        tab_id: u64,
        request_id: u64,
        accept: bool,
        text: String,
    ) -> BrowserResult<()> {
        self.current()
            .answer_dialog(tab_id, request_id, accept, text)
            .await
    }
    async fn answer_auth(
        &self,
        tab_id: u64,
        request_id: u64,
        username: Option<String>,
        password: Option<String>,
    ) -> BrowserResult<()> {
        self.current()
            .answer_auth(tab_id, request_id, username, password)
            .await
    }
    async fn sync_site_permissions(
        &self,
        profile_id: &str,
        entries: Vec<Value>,
    ) -> BrowserResult<()> {
        self.current()
            .sync_site_permissions(profile_id, entries)
            .await
    }
    async fn set_native_viewport(
        &self,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        visible: bool,
    ) -> BrowserResult<()> {
        self.current()
            .set_native_viewport(x, y, width, height, visible)
            .await
    }
    async fn open_native_devtools(&self) -> BrowserResult<()> {
        self.current().open_native_devtools().await
    }
    fn subscribe_events(&self) -> broadcast::Receiver<BackendEvent> {
        self.current().subscribe_events()
    }
    fn subscribe_frames(&self) -> broadcast::Receiver<u64> {
        self.current().subscribe_frames()
    }
}
