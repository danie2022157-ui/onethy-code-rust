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

    fn subscribe_events(&self) -> broadcast::Receiver<BackendEvent>;
    fn subscribe_frames(&self) -> broadcast::Receiver<u64>;
}
