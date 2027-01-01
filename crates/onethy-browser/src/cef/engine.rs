use crate::backend::{
    BackendCapabilities, BackendEvent, BrowserBackend, InputEvent, NavigationAction,
};
use crate::cef::protocol::{CefCommand, CefEvent};
use crate::cef::provision::EngineProvisioner;
use crate::cef::transport::CefTransport;
use crate::frames::{BrowserFrame, FrameBuffer};
use crate::{BrowserError, BrowserResult};
use async_trait::async_trait;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot, Mutex, RwLock};

const CDP_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_INFLIGHT_CDP: usize = 256;

struct ProfileProcess {
    transport: Arc<CefTransport>,
    pending_cdp: Arc<Mutex<BTreeMap<u64, oneshot::Sender<BrowserResult<Value>>>>>,
    pump_abort: tokio::task::AbortHandle,
}

/// CEF implementation of `BrowserBackend`.
///
/// Supports strict per-profile process isolation: each named profile or incognito
/// session runs its own CEF sidecar process with its own profile directory and AF_UNIX socket.
pub struct CefBackend {
    provisioner: Arc<EngineProvisioner>,
    socket_dir: PathBuf,
    executable: RwLock<Option<PathBuf>>,
    initialized: AtomicBool,
    capabilities: RwLock<BackendCapabilities>,
    frames: Arc<FrameBuffer>,
    frame_notify: broadcast::Sender<u64>,
    event_tx: broadcast::Sender<BackendEvent>,
    /// profile_id -> isolated CEF sidecar process
    processes: Mutex<BTreeMap<String, ProfileProcess>>,
    /// tab_id -> profile_id routing table
    tab_profiles: RwLock<BTreeMap<u64, String>>,
    next_request_id: AtomicU64,
}

impl CefBackend {
    pub fn new(provisioner: Arc<EngineProvisioner>, socket_dir: PathBuf) -> Self {
        let (frame_notify, _) = broadcast::channel(256);
        let (event_tx, _) = broadcast::channel(512);
        Self {
            provisioner,
            socket_dir,
            executable: RwLock::new(None),
            initialized: AtomicBool::new(false),
            capabilities: RwLock::new(BackendCapabilities {
                backend_name: "cef".to_string(),
                software_frames: true,
                hardware_acceleration: false,
                agent_files: false,
                find_in_page: true,
                cdp_supported: true,
                multi_profile: true,
            }),
            frames: Arc::new(FrameBuffer::default()),
            frame_notify,
            event_tx,
            processes: Mutex::new(BTreeMap::new()),
            tab_profiles: RwLock::new(BTreeMap::new()),
            next_request_id: AtomicU64::new(1),
        }
    }

    pub fn frame_buffer(&self) -> Arc<FrameBuffer> {
        Arc::clone(&self.frames)
    }

    async fn resolve_executable(&self) -> BrowserResult<PathBuf> {
        if let Some(path) = self.executable.read().await.clone() {
            if path.is_file() {
                return Ok(path);
            }
        }
        let Some((path, _src, _ver)) = self.provisioner.resolve_installed() else {
            return Err(BrowserError::NotInstalled(
                "Motor CEF do OnethyCode nao encontrado. Configure ONETHY_BROWSER_ENGINE ou clique em Instalar Motor na aba Navegador.".into(),
            ));
        };
        *self.executable.write().await = Some(path.clone());
        Ok(path)
    }

    async fn profile_for_tab(&self, tab_id: u64) -> BrowserResult<String> {
        self.tab_profiles
            .read()
            .await
            .get(&tab_id)
            .cloned()
            .ok_or(BrowserError::TabNotFound(tab_id))
    }

    async fn transport_for_tab(&self, tab_id: u64) -> BrowserResult<Arc<CefTransport>> {
        let profile_id = self.profile_for_tab(tab_id).await?;
        let procs = self.processes.lock().await;
        let proc = procs
            .get(&profile_id)
            .ok_or_else(|| BrowserError::Disconnected(format!("profile `{profile_id}` not active")))?;
        if !proc.transport.is_alive() {
            return Err(BrowserError::Disconnected(format!(
                "CEF process for profile `{profile_id}` disconnected"
            )));
        }
        Ok(Arc::clone(&proc.transport))
    }

    async fn send_correlated(
        &self,
        tab_id: u64,
        build_cmd: impl FnOnce(u64) -> CefCommand,
        method_label: &str,
    ) -> BrowserResult<Value> {
        let profile_id = self.profile_for_tab(tab_id).await?;
        let (transport, pending_map) = {
            let procs = self.processes.lock().await;
            let proc = procs
                .get(&profile_id)
                .ok_or_else(|| BrowserError::Disconnected(format!("profile `{profile_id}` offline")))?;
            (Arc::clone(&proc.transport), Arc::clone(&proc.pending_cdp))
        };

        let request_id = self.next_request_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = pending_map.lock().await;
            if pending.len() >= MAX_INFLIGHT_CDP {
                return Err(BrowserError::Protocol(
                    "too many concurrent CDP requests".into(),
                ));
            }
            pending.insert(request_id, tx);
        }

        let cmd = build_cmd(request_id);
        if let Err(err) = transport.send(&cmd) {
            pending_map.lock().await.remove(&request_id);
            return Err(err);
        }

        match tokio::time::timeout(CDP_TIMEOUT, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(BrowserError::Disconnected(format!(
                "CDP request `{method_label}` cancelled: sidecar disconnected"
            ))),
            Err(_) => {
                pending_map.lock().await.remove(&request_id);
                Err(BrowserError::Timeout(format!(
                    "CDP request `{method_label}` timed out after {}s",
                    CDP_TIMEOUT.as_secs()
                )))
            }
        }
    }
}

#[async_trait]
impl BrowserBackend for CefBackend {
    async fn initialize(&self) -> BrowserResult<BackendCapabilities> {
        let _exe = self.resolve_executable().await?;
        self.initialized.store(true, Ordering::SeqCst);
        Ok(self.capabilities.read().await.clone())
    }

    async fn shutdown(&self) -> BrowserResult<()> {
        let mut procs = self.processes.lock().await;
        for (profile_id, proc) in std::mem::take(&mut *procs) {
            tracing::info!(profile = %profile_id, "[browser] Shutting down CEF sidecar");
            proc.pump_abort.abort();
            let pending = proc.pending_cdp.lock().await;
            drop(pending);
            let transport = proc.transport;
            let _ = tokio::task::spawn_blocking(move || transport.shutdown_now()).await;
        }
        self.tab_profiles.write().await.clear();
        self.frames.clear();
        self.initialized.store(false, Ordering::SeqCst);
        Ok(())
    }

    fn is_initialized(&self) -> bool {
        self.initialized.load(Ordering::SeqCst)
    }

    fn capabilities(&self) -> BackendCapabilities {
        self.capabilities
            .try_read()
            .map(|c| c.clone())
            .unwrap_or_default()
    }

    async fn create_session(&self, profile_id: &str, profile_dir: PathBuf) -> BrowserResult<()> {
        {
            let mut procs = self.processes.lock().await;
            if let Some(existing) = procs.get(profile_id) {
                if existing.transport.is_alive() {
                    return Ok(());
                }
                if let Some(dead) = procs.remove(profile_id) {
                    dead.pump_abort.abort();
                }
            }
        }

        let exe = self.resolve_executable().await?;
        let socket_dir = self.socket_dir.clone();
        let frames = Arc::clone(&self.frames);
        let frame_notify = self.frame_notify.clone();
        let (raw_tx, mut raw_rx) = mpsc::unbounded_channel::<CefEvent>();

        let transport = tokio::task::spawn_blocking(move || {
            CefTransport::spawn(&exe, &profile_dir, &socket_dir, frames, frame_notify, raw_tx)
        })
        .await
        .map_err(|e| BrowserError::Protocol(format!("spawn task panicked: {e}")))??;

        let ready = transport.ready_info().clone();
        {
            let mut caps = self.capabilities.write().await;
            caps.software_frames = ready.software_frames;
            caps.agent_files = ready.agent_files;
            caps.find_in_page = ready.find;
        }
        self.initialized.store(true, Ordering::SeqCst);

        let transport = Arc::new(transport);
        let pending_cdp: Arc<Mutex<BTreeMap<u64, oneshot::Sender<BrowserResult<Value>>>>> =
            Arc::new(Mutex::new(BTreeMap::new()));
        let pump_pending = Arc::clone(&pending_cdp);
        let event_tx = self.event_tx.clone();
        let profile_name = profile_id.to_string();

        let pump_handle = tokio::spawn(async move {
            while let Some(ev) = raw_rx.recv().await {
                match ev {
                    CefEvent::Ready(_) => {}
                    CefEvent::TabUpdate(snap) => {
                        let _ = event_tx.send(BackendEvent::TabUpdated(snap));
                    }
                    CefEvent::TabClosed { tab_id } => {
                        let _ = event_tx.send(BackendEvent::TabClosed { tab_id });
                    }
                    CefEvent::Refused { tab_id, reason } => {
                        let _ = event_tx.send(BackendEvent::TabRefused { tab_id, reason });
                    }
                    CefEvent::CdpResponse {
                        request_id,
                        result,
                        error,
                        raw,
                    } => {
                        if let Some(tx) = pump_pending.lock().await.remove(&request_id) {
                            let res = if let Some(msg) = error {
                                Err(BrowserError::Cdp {
                                    method: "cdp_call".to_string(),
                                    message: msg,
                                })
                            } else {
                                Ok(result.unwrap_or(raw))
                            };
                            let _ = tx.send(res);
                        }
                    }
                    CefEvent::CdpEvent {
                        tab_id,
                        method,
                        params,
                        session_id,
                    } => {
                        let _ = event_tx.send(BackendEvent::CdpEvent {
                            tab_id,
                            method,
                            params,
                            session_id,
                        });
                    }
                    CefEvent::FindResult {
                        tab_id,
                        active_match,
                        count,
                        final_update,
                    } => {
                        let _ = event_tx.send(BackendEvent::FindResult {
                            tab_id,
                            active_match,
                            count,
                            final_update,
                        });
                    }
                    CefEvent::PermissionRequest {
                        id,
                        tab_id,
                        origin,
                        permission,
                    } => {
                        let _ = event_tx.send(BackendEvent::PermissionRequest {
                            id,
                            tab_id,
                            origin,
                            permission,
                        });
                    }
                    CefEvent::Dialog {
                        id,
                        tab_id,
                        kind,
                        message,
                        default_prompt,
                    } => {
                        let _ = event_tx.send(BackendEvent::Dialog {
                            id,
                            tab_id,
                            kind,
                            message,
                            default_prompt,
                        });
                    }
                    CefEvent::AuthRequest {
                        id,
                        tab_id,
                        host,
                        realm,
                        is_proxy,
                    } => {
                        let _ = event_tx.send(BackendEvent::AuthRequest {
                            id,
                            tab_id,
                            host,
                            realm,
                            is_proxy,
                        });
                    }
                    CefEvent::Unknown(_) => {}
                }
            }
            // Fail all remaining in-flight CDP calls cleanly
            let drained: Vec<_> = {
                let mut guard = pump_pending.lock().await;
                std::mem::take(&mut *guard).into_values().collect()
            };
            for tx in drained {
                let _ = tx.send(Err(BrowserError::Disconnected(
                    "CEF sidecar stream closed".into(),
                )));
            }
            let _ = event_tx.send(BackendEvent::Disconnected {
                profile_id: profile_name,
                reason: "CEF sidecar stream ended".to_string(),
            });
        });

        self.processes.lock().await.insert(
            profile_id.to_string(),
            ProfileProcess {
                transport,
                pending_cdp,
                pump_abort: pump_handle.abort_handle(),
            },
        );
        Ok(())
    }

    async fn close_session(&self, profile_id: &str) -> BrowserResult<()> {
        let removed = self.processes.lock().await.remove(profile_id);
        if let Some(proc) = removed {
            proc.pump_abort.abort();
            let transport = proc.transport;
            let _ = tokio::task::spawn_blocking(move || transport.shutdown_now()).await;
        }
        let mut routing = self.tab_profiles.write().await;
        let to_remove: Vec<u64> = routing
            .iter()
            .filter_map(|(tid, pid)| (pid == profile_id).then_some(*tid))
            .collect();
        for tid in to_remove {
            routing.remove(&tid);
            self.frames.remove(tid);
        }
        Ok(())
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
        let transport = {
            let procs = self.processes.lock().await;
            let proc = procs
                .get(profile_id)
                .ok_or_else(|| BrowserError::ProfileNotFound(profile_id.to_string()))?;
            Arc::clone(&proc.transport)
        };
        transport.unmark_tab_closed(tab_id);
        transport.send(&CefCommand::OpenTab {
            tab_id,
            url: url.to_string(),
            width: width.clamp(1, 8192),
            height: height.clamp(1, 8192),
            scale: scale.clamp(0.25, 4.0),
            focused,
        })?;
        self.tab_profiles
            .write()
            .await
            .insert(tab_id, profile_id.to_string());
        if focused {
            let _ = transport.send(&CefCommand::SetVisibleTabs {
                tab_ids: vec![tab_id],
            });
            let _ = transport.send(&CefCommand::FocusTab { tab_id });
        }
        Ok(())
    }

    async fn close_tab(&self, tab_id: u64) -> BrowserResult<()> {
        if let Ok(transport) = self.transport_for_tab(tab_id).await {
            let _ = transport.send(&CefCommand::CloseTab { tab_id });
            transport.mark_tab_closed(tab_id);
        }
        self.tab_profiles.write().await.remove(&tab_id);
        self.frames.remove(tab_id);
        Ok(())
    }

    async fn select_tab(&self, tab_id: u64) -> BrowserResult<()> {
        let transport = self.transport_for_tab(tab_id).await?;
        transport.send(&CefCommand::SetVisibleTabs {
            tab_ids: vec![tab_id],
        })?;
        transport.send(&CefCommand::FocusTab { tab_id })?;
        Ok(())
    }

    async fn navigate(&self, tab_id: u64, url: &str) -> BrowserResult<()> {
        let transport = self.transport_for_tab(tab_id).await?;
        transport.send(&CefCommand::Navigate {
            tab_id,
            url: url.to_string(),
        })
    }

    async fn navigation_action(&self, tab_id: u64, action: NavigationAction) -> BrowserResult<()> {
        let transport = self.transport_for_tab(tab_id).await?;
        transport.send(&CefCommand::NavigationAction { tab_id, action })
    }

    async fn send_input(&self, tab_id: u64, event: InputEvent) -> BrowserResult<()> {
        let transport = self.transport_for_tab(tab_id).await?;
        transport.send(&CefCommand::Input { tab_id, event })
    }

    async fn resize(&self, tab_id: u64, width: u32, height: u32, scale: f64) -> BrowserResult<()> {
        let transport = self.transport_for_tab(tab_id).await?;
        transport.send(&CefCommand::Resize {
            tab_id,
            width: width.clamp(1, 8192),
            height: height.clamp(1, 8192),
            scale: scale.clamp(0.25, 4.0),
        })
    }

    async fn set_zoom(&self, tab_id: u64, factor: f64) -> BrowserResult<()> {
        if !factor.is_finite() || !(0.25..=5.0).contains(&factor) {
            return Err(BrowserError::InvalidInput(
                "zoom factor must be between 0.25 and 5.0".into(),
            ));
        }
        let transport = self.transport_for_tab(tab_id).await?;
        transport.send(&CefCommand::SetZoom { tab_id, factor })
    }

    async fn find(
        &self,
        tab_id: u64,
        query: &str,
        forward: bool,
        match_case: bool,
        find_next: bool,
    ) -> BrowserResult<()> {
        if query.is_empty() || query.len() > 4096 {
            return Err(BrowserError::InvalidInput(
                "find query must be 1..=4096 bytes".into(),
            ));
        }
        let transport = self.transport_for_tab(tab_id).await?;
        transport.send(&CefCommand::Find {
            tab_id,
            query: query.to_string(),
            forward,
            match_case,
            find_next,
        })
    }

    async fn stop_find(&self, tab_id: u64) -> BrowserResult<()> {
        let transport = self.transport_for_tab(tab_id).await?;
        transport.send(&CefCommand::StopFind { tab_id })
    }

    async fn capture_frame(&self, tab_id: u64) -> BrowserResult<Option<BrowserFrame>> {
        Ok(self.frames.latest(tab_id))
    }

    async fn execute_cdp(
        &self,
        tab_id: u64,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> BrowserResult<Value> {
        let owned_method = method.to_string();
        let owned_session = session_id.map(ToString::to_string);
        self.send_correlated(
            tab_id,
            move |request_id| CefCommand::CdpCall {
                tab_id,
                request_id,
                method: owned_method,
                params,
                session_id: owned_session,
            },
            method,
        )
        .await
    }

    async fn upload_files(
        &self,
        tab_id: u64,
        backend_node_id: i64,
        files: &[String],
    ) -> BrowserResult<Value> {
        let files_vec = files.to_vec();
        self.send_correlated(
            tab_id,
            move |request_id| CefCommand::UploadFiles {
                tab_id,
                request_id,
                backend_node_id,
                files: files_vec,
            },
            "upload_files",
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
        let files_vec = files.to_vec();
        self.send_correlated(
            tab_id,
            move |request_id| CefCommand::DropFiles {
                tab_id,
                request_id,
                x,
                y,
                files: files_vec,
            },
            "drop_files",
        )
        .await
    }

    async fn site_cookies(&self, tab_id: u64) -> BrowserResult<Value> {
        self.send_correlated(
            tab_id,
            move |request_id| CefCommand::SiteCookies { tab_id, request_id },
            "site_cookies",
        )
        .await
    }

    async fn answer_permission(
        &self,
        tab_id: u64,
        request_id: u64,
        allow: bool,
        persist: bool,
    ) -> BrowserResult<()> {
        let transport = self.transport_for_tab(tab_id).await?;
        transport.send(&CefCommand::AnswerPermission {
            tab_id,
            id: request_id,
            allow,
            persist,
        })
    }

    async fn answer_dialog(
        &self,
        tab_id: u64,
        request_id: u64,
        accept: bool,
        text: String,
    ) -> BrowserResult<()> {
        let transport = self.transport_for_tab(tab_id).await?;
        transport.send(&CefCommand::AnswerDialog {
            tab_id,
            id: request_id,
            accept,
            text,
        })
    }

    async fn answer_auth(
        &self,
        tab_id: u64,
        request_id: u64,
        username: Option<String>,
        password: Option<String>,
    ) -> BrowserResult<()> {
        let transport = self.transport_for_tab(tab_id).await?;
        transport.send(&CefCommand::AnswerAuth {
            tab_id,
            id: request_id,
            username,
            password,
        })
    }

    async fn sync_site_permissions(
        &self,
        profile_id: &str,
        entries: Vec<Value>,
    ) -> BrowserResult<()> {
        let procs = self.processes.lock().await;
        if let Some(proc) = procs.get(profile_id) {
            proc.transport
                .send(&CefCommand::SyncSitePermissions { entries })?;
        }
        Ok(())
    }

    fn subscribe_events(&self) -> broadcast::Receiver<BackendEvent> {
        self.event_tx.subscribe()
    }

    fn subscribe_frames(&self) -> broadcast::Receiver<u64> {
        self.frame_notify.subscribe()
    }
}

impl Drop for CefBackend {
    fn drop(&mut self) {
        if let Ok(mut procs) = self.processes.try_lock() {
            for (_, proc) in std::mem::take(&mut *procs) {
                proc.pump_abort.abort();
                proc.transport.shutdown_now();
            }
        }
    }
}
