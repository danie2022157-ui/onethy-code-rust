use crate::backend::{
    BackendCapabilities, BackendEvent, BrowserBackend, InputEvent, NavigationAction,
    SwappableBackend,
};
use crate::bookmarks::{scan_local_dev_ports, Bookmark, BookmarksStore, LocalPort};
use crate::cdp::{CdpMultiplexer, SnapshotResult};
use crate::cef::engine::CefBackend;
use crate::cef::provision::{EngineProvisioner, ProvisionStatus};
use crate::events::{
    AuthPrompt, BrowserEvent, ConsoleEntry, ControlMode, DialogPrompt, HandoffRequest,
    NetworkEntry, PermissionPrompt, PickedElement,
};
use crate::frames::{BrowserFrame, FrameBuffer};
use crate::history::{HistoryEntry, HistoryStore};
use crate::permissions::{
    normalize_address, sanitize_upload_paths, validate_navigation_url, NavigationActor,
    PermissionsStore,
};
use crate::profiles::{BrowserProfile, ProfileManager};
use crate::session::{BrowserSession, RestorableTab, SessionManager};
use crate::tabs::{TabState, TabStore};
use crate::{BrowserError, BrowserResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, oneshot, Mutex};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ViewportConfig {
    pub preset: String,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub mobile: bool,
}

impl Default for ViewportConfig {
    fn default() -> Self {
        Self {
            preset: "desktop".to_string(),
            width: 1280,
            height: 800,
            scale: 1.0,
            mobile: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BrowserMetrics {
    pub startup_ms: Option<u64>,
    pub first_frame_ms: Option<u64>,
    pub last_navigation_ms: Option<u64>,
    pub last_input_us: Option<u64>,
    pub total_frames: u64,
    pub dropped_frames: u64,
    pub buffered_tabs: usize,
    pub active_tabs: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserStatus {
    pub engine: String,
    pub initialized: bool,
    pub lazy: bool,
    pub active_tab_id: Option<u64>,
    pub tab_count: usize,
    pub capabilities: BackendCapabilities,
    pub provision: ProvisionStatus,
    pub metrics: BrowserMetrics,
}

type PendingHandoffMap = BTreeMap<String, (HandoffRequest, Option<oneshot::Sender<String>>)>;

/// Central native browser runtime shared by the Browser Gateway (UI/WS/REST)
/// and the Agent Browser API (`onethy-tools`).
///
/// Strictly lazy: constructing `BrowserRuntime` spawns ZERO browser processes.
/// The underlying `BrowserBackend` (CEF by default) only initializes when the
/// user opens the browser panel or when an AI agent calls a browser tool.
pub struct BrowserRuntime {
    data_dir: PathBuf,
    swappable: Arc<SwappableBackend>,
    backend: Arc<dyn BrowserBackend>,
    frame_buffer: Option<Arc<FrameBuffer>>,
    provisioner: Arc<EngineProvisioner>,
    tabs: Arc<TabStore>,
    profiles: Arc<ProfileManager>,
    sessions: Arc<SessionManager>,
    permissions: Arc<PermissionsStore>,
    history: Arc<HistoryStore>,
    bookmarks: Arc<BookmarksStore>,
    cdp: Arc<CdpMultiplexer>,
    events: broadcast::Sender<BrowserEvent>,
    pump_started: AtomicBool,
    init_lock: Mutex<()>,
    pending_permissions: RwLock<BTreeMap<u64, PermissionPrompt>>,
    pending_dialogs: RwLock<BTreeMap<u64, DialogPrompt>>,
    pending_auths: RwLock<BTreeMap<u64, AuthPrompt>>,
    pending_handoffs: Mutex<PendingHandoffMap>,
    startup_ms: AtomicU64,
    first_frame_ms: AtomicU64,
    last_nav_ms: AtomicU64,
    last_input_us: AtomicU64,
}

impl BrowserRuntime {
    /// Creates a lazy `BrowserRuntime` backed by `CefBackend` inside `data_dir`.
    pub fn new(data_dir: impl AsRef<Path>) -> Arc<Self> {
        let data_dir = data_dir.as_ref().to_path_buf();
        let state_dir = data_dir.join("browser-state");
        let socket_dir = std::env::temp_dir().join("onethy-browser-ipc");
        let (events, _) = broadcast::channel(512);
        let provisioner = Arc::new(EngineProvisioner::new(&data_dir, events.clone()));
        let cef = Arc::new(CefBackend::new(Arc::clone(&provisioner), socket_dir));
        let frame_buffer = Some(cef.frame_buffer());
        Self::with_backend(data_dir, state_dir, cef, frame_buffer, provisioner, events)
    }

    /// Creates a `BrowserRuntime` with any custom `BrowserBackend` implementation
    /// (enabling future backends or mock backends in tests without changing upper layers).
    pub fn with_backend(
        data_dir: PathBuf,
        state_dir: PathBuf,
        backend: Arc<dyn BrowserBackend>,
        frame_buffer: Option<Arc<FrameBuffer>>,
        provisioner: Arc<EngineProvisioner>,
        events: broadcast::Sender<BrowserEvent>,
    ) -> Arc<Self> {
        let swappable = Arc::new(SwappableBackend::new(backend));
        let backend_dyn: Arc<dyn BrowserBackend> = swappable.clone();
        Arc::new(Self {
            data_dir: data_dir.clone(),
            swappable,
            backend: backend_dyn,
            frame_buffer,
            provisioner,
            tabs: Arc::new(TabStore::new()),
            profiles: Arc::new(ProfileManager::load(&data_dir)),
            sessions: Arc::new(SessionManager::load(&state_dir)),
            permissions: Arc::new(PermissionsStore::load(&state_dir)),
            history: Arc::new(HistoryStore::load(&state_dir)),
            bookmarks: Arc::new(BookmarksStore::load(&state_dir)),
            cdp: Arc::new(CdpMultiplexer::new()),
            events,
            pump_started: AtomicBool::new(false),
            init_lock: Mutex::new(()),
            pending_permissions: RwLock::new(BTreeMap::new()),
            pending_dialogs: RwLock::new(BTreeMap::new()),
            pending_auths: RwLock::new(BTreeMap::new()),
            pending_handoffs: Mutex::new(BTreeMap::new()),
            startup_ms: AtomicU64::new(0),
            first_frame_ms: AtomicU64::new(0),
            last_nav_ms: AtomicU64::new(0),
            last_input_us: AtomicU64::new(0),
        })
    }

    pub fn set_backend(&self, backend: Arc<dyn BrowserBackend>) {
        self.swappable.swap(backend);
        self.pump_started.store(false, Ordering::SeqCst);
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn provisioner(&self) -> &Arc<EngineProvisioner> {
        &self.provisioner
    }

    pub fn sessions(&self) -> &Arc<SessionManager> {
        &self.sessions
    }

    pub fn profiles(&self) -> &Arc<ProfileManager> {
        &self.profiles
    }

    pub fn bookmarks(&self) -> &Arc<BookmarksStore> {
        &self.bookmarks
    }

    pub fn history(&self) -> &Arc<HistoryStore> {
        &self.history
    }

    pub fn permissions(&self) -> &Arc<PermissionsStore> {
        &self.permissions
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<BrowserEvent> {
        self.events.subscribe()
    }

    pub fn subscribe_frames(&self) -> broadcast::Receiver<u64> {
        self.backend.subscribe_frames()
    }

    pub fn status(&self) -> BrowserStatus {
        let caps = self.backend.capabilities();
        let (total_frames, dropped_frames, buffered_tabs) = self
            .frame_buffer
            .as_ref()
            .map(|fb| fb.stats())
            .unwrap_or((0, 0, 0));
        let startup = self.startup_ms.load(Ordering::Relaxed);
        let first_frame = self.first_frame_ms.load(Ordering::Relaxed);
        let last_nav = self.last_nav_ms.load(Ordering::Relaxed);
        let last_input = self.last_input_us.load(Ordering::Relaxed);
        let mut provision = self.provisioner.status();
        if caps.hardware_acceleration && !caps.software_frames {
            provision.installed = true;
            provision.source = "native-gpu-webview2".to_string();
            provision.version = Some("WebView2 GPU".to_string());
        }
        BrowserStatus {
            engine: caps.backend_name.clone(),
            initialized: self.backend.is_initialized(),
            lazy: true,
            active_tab_id: self.tabs.active_id(),
            tab_count: self.tabs.count(),
            capabilities: caps,
            provision,
            metrics: BrowserMetrics {
                startup_ms: (startup > 0).then_some(startup),
                first_frame_ms: (first_frame > 0).then_some(first_frame),
                last_navigation_ms: (last_nav > 0).then_some(last_nav),
                last_input_us: (last_input > 0).then_some(last_input),
                total_frames,
                dropped_frames,
                buffered_tabs,
                active_tabs: self.tabs.count(),
            },
        }
    }

    /// Lazily ensures the backend and the target profile session are initialized.
    pub async fn ensure_profile_ready(self: &Arc<Self>, profile_id: &str) -> BrowserResult<()> {
        let _guard = self.init_lock.lock().await;
        let profile = self
            .profiles
            .get(profile_id)
            .ok_or_else(|| BrowserError::ProfileNotFound(profile_id.to_string()))?;

        let started = Instant::now();
        if !self.backend.is_initialized() {
            self.backend.initialize().await?;
        }
        self.backend
            .create_session(&profile.id, PathBuf::from(&profile.storage_dir))
            .await?;

        if self.startup_ms.load(Ordering::Relaxed) == 0 {
            self.startup_ms
                .store(started.elapsed().as_millis().max(1) as u64, Ordering::Relaxed);
        }

        // Sync persisted site permissions for this profile
        let entries: Vec<Value> = self
            .permissions
            .list_for_profile(&profile.id)
            .into_iter()
            .map(|p| json!({ "origin": p.origin, "permission": p.permission, "allow": p.allow }))
            .collect();
        if !entries.is_empty() {
            let _ = self.backend.sync_site_permissions(&profile.id, entries).await;
        }

        self.start_event_pump();
        Ok(())
    }

    fn start_event_pump(self: &Arc<Self>) {
        if self.pump_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let runtime = Arc::clone(self);
        let mut rx = self.backend.subscribe_events();
        tokio::spawn(async move {
            while let Ok(ev) = rx.recv().await {
                runtime.handle_backend_event(ev).await;
            }
            runtime.pump_started.store(false, Ordering::SeqCst);
        });
    }

    async fn handle_backend_event(&self, event: BackendEvent) {
        match event {
            BackendEvent::TabUpdated(snap) => {
                let updated = self.tabs.update(snap.tab_id, |tab| {
                    let doc_changed = snap.document > tab.document && snap.document > 0;
                    if doc_changed {
                        tab.generation = tab.generation.saturating_add(1);
                        tab.document = snap.document;
                        self.cdp.invalidate_refs(tab.id, tab.generation);
                    }
                    if !snap.url.is_empty() {
                        tab.url = snap.url.clone();
                    }
                    if !snap.title.is_empty() {
                        tab.title = snap.title.clone();
                    }
                    tab.loading = snap.loading;
                    tab.can_go_back = snap.can_go_back;
                    tab.can_go_forward = snap.can_go_forward;
                    tab.load_error = snap.load_error.clone();
                });
                if let Some(tab) = updated {
                    if !tab.loading && !tab.incognito && tab.url != "about:blank" {
                        self.history.record(&tab.url, &tab.title);
                        self.persist_restorable_tabs();
                    }
                    let _ = self.events.send(BrowserEvent::TabUpdated {
                        tab_id: tab.id,
                        url: tab.url,
                        title: tab.title,
                        loading: tab.loading,
                        can_go_back: tab.can_go_back,
                        can_go_forward: tab.can_go_forward,
                        load_error: tab.load_error,
                        favicon: tab.favicon,
                        control_mode: tab.control_mode,
                        generation: tab.generation,
                    });
                }
            }
            BackendEvent::TabClosed { tab_id } => {
                if let Some((removed, next)) = self.tabs.remove(tab_id) {
                    self.cdp.remove_tab(tab_id);
                    self.sessions.detach_tab(tab_id);
                    if removed.incognito && self.tabs.tabs_for_profile(&removed.profile_id).is_empty() {
                        let _ = self.backend.close_session(&removed.profile_id).await;
                        self.profiles.cleanup_incognito(&removed.profile_id);
                    }
                    let _ = self.events.send(BrowserEvent::TabClosed { tab_id });
                    let _ = self.events.send(BrowserEvent::StateChanged {
                        active_tab_id: next,
                    });
                }
            }
            BackendEvent::TabRefused { tab_id, reason } => {
                if let Some(tab) = self.tabs.update(tab_id, |t| {
                    t.loading = false;
                    t.load_error = Some(reason.clone());
                }) {
                    let _ = self.events.send(BrowserEvent::TabUpdated {
                        tab_id: tab.id,
                        url: tab.url,
                        title: tab.title,
                        loading: false,
                        can_go_back: tab.can_go_back,
                        can_go_forward: tab.can_go_forward,
                        load_error: tab.load_error,
                        favicon: tab.favicon,
                        control_mode: tab.control_mode,
                        generation: tab.generation,
                    });
                }
            }
            BackendEvent::FindResult {
                tab_id,
                active_match,
                count,
                final_update,
            } => {
                let _ = self.events.send(BrowserEvent::FindResult {
                    tab_id,
                    active_match,
                    count,
                    final_update,
                });
            }
            BackendEvent::PermissionRequest {
                id,
                tab_id,
                origin,
                permission,
            } => {
                let prompt = PermissionPrompt {
                    id,
                    tab_id,
                    origin,
                    permission,
                };
                if let Ok(mut map) = self.pending_permissions.write() {
                    map.insert(id, prompt.clone());
                }
                let _ = self.events.send(BrowserEvent::PermissionRequest { prompt });
            }
            BackendEvent::Dialog {
                id,
                tab_id,
                kind,
                message,
                default_prompt,
            } => {
                let prompt = DialogPrompt {
                    id,
                    tab_id,
                    kind,
                    message,
                    default_prompt,
                };
                if let Ok(mut map) = self.pending_dialogs.write() {
                    map.insert(id, prompt.clone());
                }
                let _ = self.events.send(BrowserEvent::DialogRequest { prompt });
            }
            BackendEvent::AuthRequest {
                id,
                tab_id,
                host,
                realm,
                is_proxy,
            } => {
                let prompt = AuthPrompt {
                    id,
                    tab_id,
                    host,
                    realm,
                    is_proxy,
                };
                if let Ok(mut map) = self.pending_auths.write() {
                    map.insert(id, prompt.clone());
                }
                let _ = self.events.send(BrowserEvent::AuthRequest { prompt });
            }
            BackendEvent::CdpEvent {
                tab_id,
                method,
                params,
                ..
            } => {
                let (console, network, _inspected) =
                    self.cdp.ingest_cdp_event(tab_id, &method, &params);
                if let Some(entry) = console {
                    let _ = self.events.send(BrowserEvent::ConsoleAdded { entry });
                }
                if let Some(entry) = network {
                    let _ = self.events.send(BrowserEvent::NetworkUpdated { entry });
                }
            }
            BackendEvent::Disconnected { profile_id, reason } => {
                tracing::warn!(profile = %profile_id, reason = %reason, "[browser] Backend profile disconnected");
                let _ = self.events.send(BrowserEvent::EngineError {
                    message: format!("Sessao do navegador ({profile_id}) desconectada: {reason}"),
                });
            }
        }
    }

    pub async fn shutdown(&self) -> BrowserResult<()> {
        self.persist_restorable_tabs();
        self.backend.shutdown().await?;
        self.tabs.clear();
        self.profiles.cleanup_all_incognito();
        Ok(())
    }

    // ────────────────────────── Tabs & Navigation ──────────────────────────

    pub fn list_tabs(&self) -> Vec<TabState> {
        self.tabs.list()
    }

    pub fn active_tab_id(&self) -> Option<u64> {
        self.tabs.active_id()
    }

    pub fn get_tab(&self, tab_id: u64) -> BrowserResult<TabState> {
        self.tabs.require(tab_id)
    }

    pub fn resolve_tab_id(&self, tab_id: Option<u64>) -> BrowserResult<u64> {
        if let Some(id) = tab_id {
            self.tabs.require(id)?;
            return Ok(id);
        }
        self.tabs
            .active_id()
            .or_else(|| self.tabs.list().first().map(|t| t.id))
            .ok_or_else(|| {
                BrowserError::InvalidInput(
                    "No open browser tabs. Call `browser` with action=\"open\" first.".into(),
                )
            })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn open_tab(
        self: &Arc<Self>,
        url: &str,
        profile_id: Option<&str>,
        incognito: bool,
        width: u32,
        height: u32,
        actor: NavigationActor,
        session_id: Option<&str>,
    ) -> BrowserResult<TabState> {
        let normalized = normalize_address(url);
        let validated = validate_navigation_url(&normalized, actor, true)?;

        let profile = if incognito {
            self.profiles.create_incognito()?
        } else {
            let pid = profile_id.unwrap_or("default");
            self.profiles
                .get(pid)
                .ok_or_else(|| BrowserError::ProfileNotFound(pid.to_string()))?
        };

        self.ensure_profile_ready(&profile.id).await?;

        let tab_id = self.tabs.allocate_id();
        let w = width.clamp(320, 4096);
        let h = height.clamp(240, 4096);
        let t0 = Instant::now();

        self.backend
            .create_tab(&profile.id, tab_id, &validated, w, h, 1.0, true)
            .await?;

        let tab = TabState {
            id: tab_id,
            profile_id: profile.id.clone(),
            incognito: profile.incognito,
            url: validated.clone(),
            title: if validated == "about:blank" {
                "Nova aba".to_string()
            } else {
                validated.clone()
            },
            favicon: None,
            loading: validated != "about:blank",
            load_error: None,
            can_go_back: false,
            can_go_forward: false,
            zoom: 1.0,
            width: w,
            height: h,
            scale: 1.0,
            viewport_preset: "desktop".to_string(),
            control_mode: if actor == NavigationActor::Agent {
                ControlMode::Agent
            } else {
                ControlMode::Idle
            },
            generation: 1,
            document: 0,
        };
        self.tabs.insert(tab.clone(), true);
        if let Some(sid) = session_id {
            self.sessions.attach_tab(sid, tab_id);
        }
        self.cdp.ensure_domains(self.backend.as_ref(), tab_id).await;
        self.last_nav_ms
            .store(t0.elapsed().as_millis().max(1) as u64, Ordering::Relaxed);
        self.persist_restorable_tabs();
        let _ = self.events.send(BrowserEvent::StateChanged {
            active_tab_id: Some(tab_id),
        });
        Ok(tab)
    }

    pub async fn close_tab(&self, tab_id: u64) -> BrowserResult<Option<u64>> {
        let removed = self.tabs.require(tab_id)?;
        let _ = self.backend.close_tab(tab_id).await;
        let next_active = self.tabs.remove(tab_id).and_then(|(_, next)| next);
        self.cdp.remove_tab(tab_id);
        self.sessions.detach_tab(tab_id);
        if removed.incognito && self.tabs.tabs_for_profile(&removed.profile_id).is_empty() {
            let _ = self.backend.close_session(&removed.profile_id).await;
            self.profiles.cleanup_incognito(&removed.profile_id);
        }
        if let Some(next_id) = next_active {
            let _ = self.backend.select_tab(next_id).await;
        }
        self.persist_restorable_tabs();
        let _ = self.events.send(BrowserEvent::TabClosed { tab_id });
        let _ = self.events.send(BrowserEvent::StateChanged {
            active_tab_id: next_active,
        });
        Ok(next_active)
    }

    pub async fn select_tab(&self, tab_id: u64) -> BrowserResult<TabState> {
        let tab = self.tabs.require(tab_id)?;
        self.backend.select_tab(tab_id).await?;
        self.tabs.set_active(tab_id)?;
        let _ = self.events.send(BrowserEvent::StateChanged {
            active_tab_id: Some(tab_id),
        });
        Ok(tab)
    }

    pub async fn navigate(
        &self,
        tab_id: u64,
        raw_url: &str,
        actor: NavigationActor,
    ) -> BrowserResult<TabState> {
        self.check_agent_control(tab_id, actor)?;
        let normalized = normalize_address(raw_url);
        let validated = validate_navigation_url(&normalized, actor, true)?;
        let t0 = Instant::now();
        self.backend.navigate(tab_id, &validated).await?;
        let updated = self
            .tabs
            .update(tab_id, |t| {
                t.url = validated.clone();
                t.loading = true;
                t.load_error = None;
                t.generation = t.generation.saturating_add(1);
                if actor == NavigationActor::Agent && t.control_mode == ControlMode::Idle {
                    t.control_mode = ControlMode::Agent;
                }
                self.cdp.invalidate_refs(t.id, t.generation);
            })
            .ok_or(BrowserError::TabNotFound(tab_id))?;
        self.last_nav_ms
            .store(t0.elapsed().as_millis().max(1) as u64, Ordering::Relaxed);
        let _ = self.events.send(BrowserEvent::TabUpdated {
            tab_id: updated.id,
            url: updated.url.clone(),
            title: updated.title.clone(),
            loading: updated.loading,
            can_go_back: updated.can_go_back,
            can_go_forward: updated.can_go_forward,
            load_error: updated.load_error.clone(),
            favicon: updated.favicon.clone(),
            control_mode: updated.control_mode,
            generation: updated.generation,
        });
        Ok(updated)
    }

    pub async fn navigation_action(
        &self,
        tab_id: u64,
        action: NavigationAction,
        actor: NavigationActor,
    ) -> BrowserResult<TabState> {
        self.check_agent_control(tab_id, actor)?;
        self.backend.navigation_action(tab_id, action).await?;
        self.tabs.require(tab_id)
    }

    pub async fn send_input(&self, tab_id: u64, event: InputEvent) -> BrowserResult<()> {
        let t0 = Instant::now();
        self.backend.send_input(tab_id, event).await?;
        self.last_input_us
            .store(t0.elapsed().as_micros().max(1) as u64, Ordering::Relaxed);
        Ok(())
    }

    pub async fn resize(&self, tab_id: u64, width: u32, height: u32, scale: f64) -> BrowserResult<()> {
        self.backend.resize(tab_id, width, height, scale).await?;
        let _ = self.tabs.update(tab_id, |t| {
            t.width = width;
            t.height = height;
            t.scale = scale;
        });
        Ok(())
    }

    pub async fn set_viewport(&self, tab_id: u64, cfg: ViewportConfig) -> BrowserResult<TabState> {
        self.backend
            .resize(tab_id, cfg.width, cfg.height, cfg.scale)
            .await?;
        let _ = self
            .backend
            .execute_cdp(
                tab_id,
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": cfg.width,
                    "height": cfg.height,
                    "deviceScaleFactor": cfg.scale,
                    "mobile": cfg.mobile,
                }),
                None,
            )
            .await;
        let updated = self
            .tabs
            .update(tab_id, |t| {
                t.width = cfg.width;
                t.height = cfg.height;
                t.scale = cfg.scale;
                t.viewport_preset = cfg.preset.clone();
            })
            .ok_or(BrowserError::TabNotFound(tab_id))?;
        Ok(updated)
    }

    pub async fn set_zoom(&self, tab_id: u64, factor: f64) -> BrowserResult<TabState> {
        self.backend.set_zoom(tab_id, factor).await?;
        self.tabs
            .update(tab_id, |t| t.zoom = factor)
            .ok_or(BrowserError::TabNotFound(tab_id))
    }

    pub async fn find(
        &self,
        tab_id: u64,
        query: &str,
        forward: bool,
        match_case: bool,
        find_next: bool,
    ) -> BrowserResult<()> {
        self.backend
            .find(tab_id, query, forward, match_case, find_next)
            .await
    }

    pub async fn stop_find(&self, tab_id: u64) -> BrowserResult<()> {
        self.backend.stop_find(tab_id).await
    }

    pub async fn set_native_viewport(
        &self,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        visible: bool,
    ) -> BrowserResult<()> {
        self.backend
            .set_native_viewport(x, y, width, height, visible)
            .await
    }

    pub async fn open_native_devtools(&self) -> BrowserResult<()> {
        self.backend.open_native_devtools().await
    }

    pub async fn latest_frame(&self, tab_id: u64) -> BrowserResult<Option<BrowserFrame>> {
        let frame = self.backend.capture_frame(tab_id).await?;
        if frame.is_some() && self.first_frame_ms.load(Ordering::Relaxed) == 0 {
            let startup = self.startup_ms.load(Ordering::Relaxed);
            self.first_frame_ms.store(startup.max(1), Ordering::Relaxed);
        }
        Ok(frame)
    }

    // ────────────────────────── Control Mode & Handoff ──────────────────────────

    fn check_agent_control(&self, tab_id: u64, actor: NavigationActor) -> BrowserResult<()> {
        if actor == NavigationActor::User {
            return Ok(());
        }
        let tab = self.tabs.require(tab_id)?;
        match tab.control_mode {
            ControlMode::Paused => Err(BrowserError::ControlDenied(
                "Tab is paused by the user. Wait until user resumes control.".into(),
            )),
            ControlMode::Handoff => Err(BrowserError::ControlDenied(
                "Tab is in human handoff mode (e.g. login/2FA/CAPTCHA).".into(),
            )),
            ControlMode::Readonly => Err(BrowserError::ControlDenied(
                "Tab is in read-only mode; mutations are disabled.".into(),
            )),
            ControlMode::Idle | ControlMode::Agent => Ok(()),
        }
    }

    pub fn set_control_mode(&self, tab_id: u64, mode: ControlMode) -> BrowserResult<TabState> {
        let updated = self
            .tabs
            .update(tab_id, |t| t.control_mode = mode)
            .ok_or(BrowserError::TabNotFound(tab_id))?;
        let backend = Arc::clone(&self.backend);
        let cdp = Arc::clone(&self.cdp);
        let show_overlay = mode == ControlMode::Agent;
        tokio::spawn(async move {
            cdp.set_agent_overlay(backend.as_ref(), tab_id, show_overlay)
                .await;
        });
        let _ = self.events.send(BrowserEvent::TabUpdated {
            tab_id: updated.id,
            url: updated.url.clone(),
            title: updated.title.clone(),
            loading: updated.loading,
            can_go_back: updated.can_go_back,
            can_go_forward: updated.can_go_forward,
            load_error: updated.load_error.clone(),
            favicon: updated.favicon.clone(),
            control_mode: updated.control_mode,
            generation: updated.generation,
        });
        Ok(updated)
    }

    /// Requests human intervention (login, 2FA, CAPTCHA) and waits up to `timeout` for the user to resolve it.
    pub async fn request_handoff(
        &self,
        tab_id: u64,
        reason: &str,
        timeout: Duration,
    ) -> BrowserResult<String> {
        let tab = self.tabs.require(tab_id)?;
        let origin = url::Url::parse(&tab.url)
            .ok()
            .and_then(|u| u.host_str().map(ToString::to_string))
            .unwrap_or_else(|| tab.url.clone());
        let id = format!("ho_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
        let req = HandoffRequest {
            id: id.clone(),
            tab_id,
            reason: reason.to_string(),
            origin,
            created_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        let (tx, rx) = oneshot::channel::<String>();
        self.pending_handoffs
            .lock()
            .await
            .insert(id.clone(), (req.clone(), Some(tx)));
        self.set_control_mode(tab_id, ControlMode::Handoff)?;
        let _ = self.events.send(BrowserEvent::HandoffRequested { handoff: req });

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(note)) => {
                let _ = self.set_control_mode(tab_id, ControlMode::Agent);
                Ok(note)
            }
            Ok(Err(_)) => Err(BrowserError::ControlDenied(
                "Handoff was cancelled by user".into(),
            )),
            Err(_) => {
                self.pending_handoffs.lock().await.remove(&id);
                let _ = self.set_control_mode(tab_id, ControlMode::Paused);
                Err(BrowserError::Timeout(format!(
                    "Handoff timed out after {}s waiting for user action",
                    timeout.as_secs()
                )))
            }
        }
    }

    pub async fn resolve_handoff(&self, id: &str, note: Option<String>) -> BrowserResult<()> {
        let entry = self.pending_handoffs.lock().await.remove(id);
        let Some((req, tx)) = entry else {
            return Err(BrowserError::InvalidInput(format!("Unknown handoff id `{id}`")));
        };
        if let Some(sender) = tx {
            let _ = sender.send(note.unwrap_or_else(|| "User resumed agent control".to_string()));
        }
        let _ = self.set_control_mode(req.tab_id, ControlMode::Agent);
        let _ = self.events.send(BrowserEvent::HandoffResolved {
            id: id.to_string(),
            tab_id: req.tab_id,
        });
        Ok(())
    }

    pub async fn list_pending_handoffs(&self) -> Vec<HandoffRequest> {
        self.pending_handoffs
            .lock()
            .await
            .values()
            .map(|(req, _)| req.clone())
            .collect()
    }

    // ────────────────────────── Permissions / Dialogs / Auth ──────────────────────────

    pub async fn answer_permission(
        &self,
        request_id: u64,
        allow: bool,
        persist: bool,
    ) -> BrowserResult<()> {
        let prompt = self
            .pending_permissions
            .write()
            .ok()
            .and_then(|mut m| m.remove(&request_id))
            .ok_or_else(|| BrowserError::InvalidInput(format!("unknown permission {request_id}")))?;
        if persist {
            if let Ok(tab) = self.tabs.require(prompt.tab_id) {
                if !tab.incognito {
                    self.permissions
                        .set(&tab.profile_id, &prompt.origin, &prompt.permission, allow);
                }
            }
        }
        self.backend
            .answer_permission(prompt.tab_id, request_id, allow, persist)
            .await
    }

    pub async fn answer_dialog(
        &self,
        request_id: u64,
        accept: bool,
        text: String,
    ) -> BrowserResult<()> {
        let prompt = self
            .pending_dialogs
            .write()
            .ok()
            .and_then(|mut m| m.remove(&request_id))
            .ok_or_else(|| BrowserError::InvalidInput(format!("unknown dialog {request_id}")))?;
        self.backend
            .answer_dialog(prompt.tab_id, request_id, accept, text)
            .await
    }

    pub async fn answer_auth(
        &self,
        request_id: u64,
        username: Option<String>,
        password: Option<String>,
    ) -> BrowserResult<()> {
        let prompt = self
            .pending_auths
            .write()
            .ok()
            .and_then(|mut m| m.remove(&request_id))
            .ok_or_else(|| BrowserError::InvalidInput(format!("unknown auth {request_id}")))?;
        self.backend
            .answer_auth(prompt.tab_id, request_id, username, password)
            .await
    }

    // ────────────────────────── CDP / Agent Automation API ──────────────────────────

    pub async fn snapshot(&self, tab_id: u64) -> BrowserResult<SnapshotResult> {
        let tab = self.tabs.require(tab_id)?;
        self.cdp
            .take_snapshot(self.backend.as_ref(), tab_id, tab.generation, &tab.url, &tab.title)
            .await
    }

    pub async fn screenshot_png(&self, tab_id: u64, full_page: bool) -> BrowserResult<Vec<u8>> {
        self.tabs.require(tab_id)?;
        self.cdp
            .capture_screenshot_png(self.backend.as_ref(), tab_id, full_page)
            .await
    }

    pub async fn eval_js(&self, tab_id: u64, expression: &str, actor: NavigationActor) -> BrowserResult<Value> {
        self.check_agent_control(tab_id, actor)?;
        self.cdp.eval_js(self.backend.as_ref(), tab_id, expression).await
    }

    pub async fn click(
        &self,
        tab_id: u64,
        target: &str,
        button: &str,
        clicks: u32,
        actor: NavigationActor,
    ) -> BrowserResult<Value> {
        self.check_agent_control(tab_id, actor)?;
        let tab = self.tabs.require(tab_id)?;
        self.cdp
            .click_target(self.backend.as_ref(), tab_id, target, tab.generation, button, clicks)
            .await
    }

    pub async fn hover(&self, tab_id: u64, target: &str, actor: NavigationActor) -> BrowserResult<Value> {
        self.check_agent_control(tab_id, actor)?;
        let tab = self.tabs.require(tab_id)?;
        self.cdp
            .hover_target(self.backend.as_ref(), tab_id, target, tab.generation)
            .await
    }

    pub async fn fill(
        &self,
        tab_id: u64,
        target: &str,
        value: &str,
        actor: NavigationActor,
    ) -> BrowserResult<Value> {
        self.check_agent_control(tab_id, actor)?;
        let tab = self.tabs.require(tab_id)?;
        self.cdp
            .fill_target(self.backend.as_ref(), tab_id, target, value, tab.generation)
            .await
    }

    pub async fn select_option(
        &self,
        tab_id: u64,
        target: &str,
        value: &str,
        actor: NavigationActor,
    ) -> BrowserResult<Value> {
        self.check_agent_control(tab_id, actor)?;
        let tab = self.tabs.require(tab_id)?;
        self.cdp
            .select_option(self.backend.as_ref(), tab_id, target, value, tab.generation)
            .await
    }

    pub async fn set_checked(
        &self,
        tab_id: u64,
        target: &str,
        checked: bool,
        actor: NavigationActor,
    ) -> BrowserResult<Value> {
        self.check_agent_control(tab_id, actor)?;
        let tab = self.tabs.require(tab_id)?;
        self.cdp
            .set_checked(self.backend.as_ref(), tab_id, target, checked, tab.generation)
            .await
    }

    pub async fn press_key(
        &self,
        tab_id: u64,
        key: &str,
        mods: u32,
        actor: NavigationActor,
    ) -> BrowserResult<Value> {
        self.check_agent_control(tab_id, actor)?;
        self.tabs.require(tab_id)?;
        let is_single = key.chars().count() == 1;
        let text = is_single.then(|| key.to_string());
        let named = (!is_single).then(|| key.to_string());
        self.backend
            .send_input(
                tab_id,
                InputEvent::Key {
                    down: true,
                    text: text.clone(),
                    named: named.clone(),
                    mods,
                },
            )
            .await?;
        self.backend
            .send_input(
                tab_id,
                InputEvent::Key {
                    down: false,
                    text,
                    named,
                    mods,
                },
            )
            .await?;
        Ok(json!({ "pressed": key, "mods": mods }))
    }

    pub async fn scroll(
        &self,
        tab_id: u64,
        dx: f64,
        dy: f64,
        x: Option<f64>,
        y: Option<f64>,
        actor: NavigationActor,
    ) -> BrowserResult<Value> {
        self.check_agent_control(tab_id, actor)?;
        let tab = self.tabs.require(tab_id)?;
        let px = x.unwrap_or((tab.width as f64) / 2.0);
        let py = y.unwrap_or((tab.height as f64) / 2.0);
        self.backend
            .send_input(
                tab_id,
                InputEvent::Wheel {
                    x: px,
                    y: py,
                    dx,
                    dy,
                    mods: 0,
                },
            )
            .await?;
        Ok(json!({ "scrolled": true, "dx": dx, "dy": dy }))
    }

    pub async fn drag(
        &self,
        tab_id: u64,
        from: &str,
        to: &str,
        actor: NavigationActor,
    ) -> BrowserResult<Value> {
        self.check_agent_control(tab_id, actor)?;
        let tab = self.tabs.require(tab_id)?;
        let (x1, y1, _, _) = self
            .cdp
            .resolve_target_point(self.backend.as_ref(), tab_id, from, tab.generation)
            .await?;
        let (x2, y2, _, _) = self
            .cdp
            .resolve_target_point(self.backend.as_ref(), tab_id, to, tab.generation)
            .await?;
        self.backend
            .send_input(
                tab_id,
                InputEvent::MouseMove {
                    x: x1,
                    y: y1,
                    mods: 0,
                    leave: false,
                },
            )
            .await?;
        self.backend
            .send_input(
                tab_id,
                InputEvent::MouseButton {
                    x: x1,
                    y: y1,
                    button: "primary".into(),
                    clicks: 1,
                    mods: 0,
                    up: false,
                },
            )
            .await?;
        for step in 1..=6 {
            let t = f64::from(step) / 6.0;
            self.backend
                .send_input(
                    tab_id,
                    InputEvent::MouseMove {
                        x: x1 + (x2 - x1) * t,
                        y: y1 + (y2 - y1) * t,
                        mods: 0,
                        leave: false,
                    },
                )
                .await?;
        }
        self.backend
            .send_input(
                tab_id,
                InputEvent::MouseButton {
                    x: x2,
                    y: y2,
                    button: "primary".into(),
                    clicks: 1,
                    mods: 0,
                    up: true,
                },
            )
            .await?;
        Ok(json!({ "dragged": true, "from": [x1, y1], "to": [x2, y2] }))
    }

    pub async fn upload_files(
        &self,
        tab_id: u64,
        target: &str,
        files: &[String],
        allowed_roots: &[PathBuf],
        actor: NavigationActor,
    ) -> BrowserResult<Value> {
        self.check_agent_control(tab_id, actor)?;
        let sanitized = sanitize_upload_paths(files, allowed_roots)?;
        let tab = self.tabs.require(tab_id)?;
        let (_, _, backend_id, _) = self
            .cdp
            .resolve_target_point(self.backend.as_ref(), tab_id, target, tab.generation)
            .await?;
        let bid = backend_id.ok_or_else(|| {
            BrowserError::InvalidInput(
                "upload target must be a ref from browser_snapshot with a backend DOM node ID".into(),
            )
        })?;
        self.backend.upload_files(tab_id, bid, &sanitized).await
    }

    pub async fn drop_files(
        &self,
        tab_id: u64,
        target: &str,
        files: &[String],
        allowed_roots: &[PathBuf],
        actor: NavigationActor,
    ) -> BrowserResult<Value> {
        self.check_agent_control(tab_id, actor)?;
        let sanitized = sanitize_upload_paths(files, allowed_roots)?;
        let tab = self.tabs.require(tab_id)?;
        let (x, y, _, _) = self
            .cdp
            .resolve_target_point(self.backend.as_ref(), tab_id, target, tab.generation)
            .await?;
        self.backend.drop_files(tab_id, x, y, &sanitized).await
    }

    pub async fn wait_for(
        &self,
        tab_id: u64,
        selector: Option<&str>,
        text: Option<&str>,
        timeout_ms: u64,
    ) -> BrowserResult<Value> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.clamp(100, 30_000));
        loop {
            let tab = self.tabs.require(tab_id)?;
            if let Some(sel) = selector {
                let sel_json = serde_json::to_string(sel).unwrap();
                let found = self
                    .cdp
                    .eval_js(
                        self.backend.as_ref(),
                        tab_id,
                        &format!("!!document.querySelector({sel_json})"),
                    )
                    .await
                    .ok()
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if found {
                    return Ok(json!({ "ready": true, "matched": sel }));
                }
            } else if let Some(needle) = text {
                let needle_json = serde_json::to_string(&needle.to_lowercase()).unwrap();
                let found = self
                    .cdp
                    .eval_js(
                        self.backend.as_ref(),
                        tab_id,
                        &format!("(((document.title || '') + ' ' + (document.body && document.body.innerText || '')).toLowerCase()).includes({needle_json})"),
                    )
                    .await
                    .ok()
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if found {
                    return Ok(json!({ "ready": true, "matched_text": needle }));
                }
            } else if !tab.loading {
                return Ok(json!({ "ready": true, "url": tab.url }));
            } else {
                let ready = self
                    .cdp
                    .eval_js(
                        self.backend.as_ref(),
                        tab_id,
                        "document.readyState === 'complete' || document.readyState === 'interactive'",
                    )
                    .await
                    .ok()
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if ready {
                    return Ok(json!({ "ready": true, "url": tab.url }));
                }
            }

            if Instant::now() >= deadline {
                return Err(BrowserError::Timeout(format!(
                    "wait condition not met within {timeout_ms}ms"
                )));
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    }

    // ────────────────────────── DevTools & Element Picker ──────────────────────────

    pub fn console_entries(&self, tab_id: u64, level: Option<&str>, limit: usize) -> Vec<ConsoleEntry> {
        self.cdp.console_entries(tab_id, level, limit)
    }

    pub fn clear_console(&self, tab_id: u64) {
        self.cdp.clear_console(tab_id);
    }

    pub fn network_entries(&self, tab_id: u64, limit: usize) -> Vec<NetworkEntry> {
        self.cdp.network_entries(tab_id, limit)
    }

    pub fn clear_network(&self, tab_id: u64) {
        self.cdp.clear_network(tab_id);
    }

    pub async fn network_body(&self, tab_id: u64, request_id: &str) -> BrowserResult<Value> {
        self.tabs.require(tab_id)?;
        self.cdp
            .get_network_body(self.backend.as_ref(), tab_id, request_id)
            .await
    }

    pub async fn cookies(&self, tab_id: u64, mask_sensitive: bool) -> BrowserResult<Value> {
        self.tabs.require(tab_id)?;
        let raw = match self
            .backend
            .execute_cdp(tab_id, "Network.getCookies", json!({}), None)
            .await
        {
            Ok(v) => v,
            Err(_) => self.backend.site_cookies(tab_id).await?,
        };
        if !mask_sensitive {
            return Ok(raw);
        }
        // Mask httpOnly / sensitive cookie values when returning to agents by default
        let mut masked = raw;
        if let Some(arr) = masked.get_mut("cookies").and_then(Value::as_array_mut) {
            for cookie in arr {
                let is_http_only = cookie["httpOnly"].as_bool().unwrap_or(false);
                let name = cookie["name"].as_str().unwrap_or("").to_ascii_lowercase();
                let sensitive = is_http_only
                    || name.contains("session")
                    || name.contains("token")
                    || name.contains("auth")
                    || name.contains("secret")
                    || name.contains("jwt");
                if sensitive {
                    cookie["value"] = json!("[REDACTED]");
                }
            }
        }
        Ok(masked)
    }

    pub async fn storage(&self, tab_id: u64) -> BrowserResult<Value> {
        self.tabs.require(tab_id)?;
        self.cdp.get_storage(self.backend.as_ref(), tab_id).await
    }

    pub async fn clear_site_data(&self, tab_id: u64) -> BrowserResult<()> {
        let tab = self.tabs.require(tab_id)?;
        let origin = url::Url::parse(&tab.url)
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_else(|_| tab.url.clone());
        self.cdp
            .clear_site_storage(self.backend.as_ref(), tab_id, &origin)
            .await
    }

    pub async fn set_inspect_mode(&self, tab_id: u64, enabled: bool) -> BrowserResult<()> {
        self.tabs.require(tab_id)?;
        self.cdp
            .set_inspect_mode(self.backend.as_ref(), tab_id, enabled)
            .await
    }

    pub async fn pick_element_at(&self, tab_id: u64, x: f64, y: f64) -> BrowserResult<PickedElement> {
        let tab = self.tabs.require(tab_id)?;
        let picked = self
            .cdp
            .pick_element_at(
                self.backend.as_ref(),
                tab_id,
                tab.generation,
                &tab.url,
                &tab.title,
                x,
                y,
            )
            .await?;
        let _ = self.events.send(BrowserEvent::ElementPicked {
            element: picked.clone(),
        });
        Ok(picked)
    }

    pub async fn execute_raw_cdp(
        &self,
        tab_id: u64,
        method: &str,
        params: Value,
    ) -> BrowserResult<Value> {
        self.tabs.require(tab_id)?;
        self.backend.execute_cdp(tab_id, method, params, None).await
    }

    // ────────────────────────── Profiles, Bookmarks, History, Ports ──────────────────────────

    pub fn list_profiles(&self) -> Vec<BrowserProfile> {
        self.profiles.list()
    }

    pub fn create_profile(&self, name: &str) -> BrowserResult<BrowserProfile> {
        self.profiles.create(name)
    }

    pub async fn delete_profile(&self, id: &str) -> BrowserResult<bool> {
        let _ = self.backend.close_session(id).await;
        self.permissions.clear_profile(id);
        self.profiles.delete(id)
    }

    pub fn list_bookmarks(&self) -> Vec<Bookmark> {
        self.bookmarks.list()
    }

    pub fn add_bookmark(&self, url: &str, title: &str) -> Bookmark {
        self.bookmarks.add(url, title)
    }

    pub fn remove_bookmark(&self, id_or_url: &str) -> bool {
        self.bookmarks.remove(id_or_url)
    }

    pub fn query_history(&self, search: Option<&str>, limit: usize) -> Vec<HistoryEntry> {
        self.history.query(search, limit)
    }

    pub fn clear_history(&self) {
        self.history.clear();
    }

    pub fn scan_local_ports(&self) -> Vec<LocalPort> {
        scan_local_dev_ports()
    }

    pub fn authenticate_session(&self, token: &str) -> BrowserResult<BrowserSession> {
        self.sessions.authenticate(token)
    }

    pub fn restorable_tabs(&self) -> Vec<RestorableTab> {
        self.sessions.load_restorable_tabs()
    }

    fn persist_restorable_tabs(&self) {
        let restorable: Vec<RestorableTab> = self
            .tabs
            .list()
            .into_iter()
            .filter(|t| !t.incognito && t.url != "about:blank")
            .map(|t| RestorableTab {
                url: t.url,
                title: t.title,
                profile_id: t.profile_id,
            })
            .collect();
        self.sessions.save_restorable_tabs(&restorable);
    }
}
