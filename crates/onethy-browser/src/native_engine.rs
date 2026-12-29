use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use uds_windows::UnixStream;

/// Experimental host for the official OpenCode browser engine. It is not yet wired to the UI.
pub struct NativeEngine {
    child: Child,
    socket_path: PathBuf,
    writer: UnixStream,
    reader: Option<JoinHandle<()>>,
    events: Receiver<Value>,
    frames: Arc<Mutex<BTreeMap<u64, Value>>>,
    closed_tabs: Arc<Mutex<std::collections::BTreeSet<u64>>>,
    agent_files: bool,
    find: bool,
    profile: PathBuf,
}

impl NativeEngine {
    pub fn launch(executable: &Path, profile: &Path, socket_dir: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(socket_dir)?;
        std::fs::create_dir_all(profile)?;
        let socket_path = socket_dir.join(format!(
            "s-{}.sock",
            &uuid::Uuid::new_v4().simple().to_string()[..16]
        ));
        if socket_path.to_string_lossy().as_bytes().len() > 107 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "engine socket path exceeds Windows AF_UNIX limit",
            ));
        }
        let working_dir = executable.parent().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "engine path has no parent")
        })?;
        let mut child = Command::new(executable)
            .current_dir(working_dir)
            .arg("--socket")
            .arg(&socket_path)
            .env("OPENCODE_BROWSER_PROFILE", profile)
            .env("OPENCODE_BROWSER_CPU_FRAMES", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let deadline = Instant::now() + Duration::from_secs(20);
        let stream = loop {
            match UnixStream::connect(&socket_path) {
                Ok(stream) => break stream,
                Err(err) => {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            let _ = std::fs::remove_file(&socket_path);
                            return Err(io::Error::new(
                                io::ErrorKind::ConnectionAborted,
                                format!("engine exited: {status}"),
                            ));
                        }
                        Ok(None) => {}
                        Err(error) => {
                            let _ = child.kill();
                            let _ = child.wait();
                            let _ = std::fs::remove_file(&socket_path);
                            return Err(error);
                        }
                    }
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = std::fs::remove_file(&socket_path);
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!("engine socket: {err}"),
                        ));
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            }
        };
        let reader_stream = match stream.try_clone() {
            Ok(reader) => reader,
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&socket_path);
                return Err(err);
            }
        };
        let (tx, events) = mpsc::channel();
        let frames = Arc::new(Mutex::new(BTreeMap::new()));
        let reader_frames = Arc::clone(&frames);
        let closed_tabs = Arc::new(Mutex::new(std::collections::BTreeSet::new()));
        let reader_closed = Arc::clone(&closed_tabs);
        let reader = thread::spawn(move || read_events(reader_stream, tx, reader_frames, reader_closed));
        let mut engine = Self {
            child,
            socket_path,
            writer: stream,
            reader: Some(reader),
            events,
            frames,
            closed_tabs,
            agent_files: false,
            find: false,
            profile: profile.to_path_buf(),
        };
        engine.send(&json!({"type":"hello", "pid":std::process::id(), "software_frames":true, "cpu_shm_version":0, "prompts":true, "extensions":false, "download_save":false, "tab_lifecycle":false}))?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let event = engine.recv_timeout(remaining).map_err(|err| {
                io::Error::new(io::ErrorKind::TimedOut, format!("engine ready: {err}"))
            })?;
            if event["type"] == "ready" {
                if event["software_frames"] != true {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "engine did not enable software frames",
                    ));
                }
                engine.agent_files = event["agent_files"].as_bool().unwrap_or(false);
                engine.find = event["find"].as_bool().unwrap_or(false);
                return Ok(engine);
            }
        }
    }

    pub fn supports_agent_files(&self) -> bool {
        self.agent_files
    }

    pub fn profile(&self) -> &Path {
        &self.profile
    }

    pub fn open_tab(
        &mut self,
        tab_id: u64,
        url: &str,
        width: u32,
        height: u32,
        focused: bool,
        allowed_roots: &[PathBuf],
    ) -> Result<(), crate::BrowserError> {
        let url = crate::normalize_url(url);
        crate::validate_navigation_url(&url, allowed_roots)?;
        if url.to_ascii_lowercase().starts_with("file://") {
            return Err(crate::BrowserError::Protocol(
                "the native engine requires a preview grant for local files".into(),
            ));
        }
        self.send(&json!({"type":"open_tab", "tab_id":tab_id, "url":url, "width_pt":width, "height_pt":height, "scale":1.0, "focused":focused}))?;
        Ok(())
    }

    pub fn navigate(
        &mut self,
        tab_id: u64,
        url: &str,
        allowed_roots: &[PathBuf],
    ) -> Result<(), crate::BrowserError> {
        let url = crate::normalize_url(url);
        crate::validate_navigation_url(&url, allowed_roots)?;
        if url.to_ascii_lowercase().starts_with("file://") {
            return Err(crate::BrowserError::Protocol(
                "the native engine requires a preview grant for local files".into(),
            ));
        }
        self.send(&json!({"type":"navigate", "tab_id":tab_id, "url":url}))?;
        Ok(())
    }

    pub fn cdp_call(
        &mut self,
        tab_id: u64,
        request_id: u64,
        method: &str,
        params: Value,
    ) -> io::Result<()> {
        self.send(&json!({"type":"cdp_call", "tab_id":tab_id, "request_id":request_id, "method":method, "params":params, "session_id":null}))
    }

    pub fn close_tab(&mut self, tab_id: u64) -> io::Result<()> {
        self.send(&json!({"type":"close_tab", "tab_id":tab_id}))
    }

    pub fn answer_permission(&mut self, tab_id: u64, id: u64, allow: bool, persist: bool) -> io::Result<()> {
        self.send(&json!({"type":"answer_permission", "tab_id":tab_id, "id":id, "allow":allow, "persist":persist}))
    }

    pub fn answer_dialog(&mut self, tab_id: u64, id: u64, accept: bool, text: String) -> io::Result<()> {
        self.send(&json!({"type":"answer_dialog", "tab_id":tab_id, "id":id, "accept":accept, "text":text}))
    }

    pub fn answer_auth(&mut self, tab_id: u64, id: u64, username: Option<String>, password: Option<String>) -> io::Result<()> {
        self.send(&json!({"type":"answer_auth", "tab_id":tab_id, "id":id, "username":username, "password":password}))
    }

    pub fn sync_site_permissions(&mut self, entries: Vec<Value>) -> io::Result<()> {
        self.send(&json!({"type":"sync_site_permissions", "entries":entries}))
    }

    pub fn set_visible_tabs(&mut self, tab_ids: &[u64]) -> io::Result<()> {
        self.send(&json!({"type":"set_visible_tabs", "tab_ids":tab_ids}))
    }

    pub fn send(&mut self, message: &Value) -> io::Result<()> {
        serde_json::to_writer(&mut self.writer, message)?;
        self.writer.write_all(b"\n")?;
        self.writer.flush()
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<Value, mpsc::RecvTimeoutError> {
        self.events.recv_timeout(timeout)
    }

    pub fn take_frame(&self, tab_id: u64) -> Result<Option<Value>, crate::BrowserError> {
        let mut frames = self.frames.lock().map_err(|_| crate::BrowserError::Protocol("native frame lock poisoned".into()))?;
        Ok(frames.remove(&tab_id))
    }

    fn discard_frame(&self, tab_id: u64) {
        if let Ok(mut closed) = self.closed_tabs.lock() { closed.insert(tab_id); }
        if let Ok(mut frames) = self.frames.lock() { frames.remove(&tab_id); }
    }
}

#[derive(Debug)]
pub struct NativeFrame {
    pub tab_id: u64,
    pub frame_id: u64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl NativeFrame {
    pub fn from_event(event: &Value) -> Result<Self, crate::BrowserError> {
        let invalid = || crate::BrowserError::Protocol("invalid native frame".into());
        if event["type"] != "cpu_frame" {
            return Err(invalid());
        }
        let tab_id = event["tab_id"].as_u64().ok_or_else(invalid)?;
        let frame_id = event["frame_id"].as_u64().ok_or_else(invalid)?;
        let width = event["width"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(invalid)?;
        let height = event["height"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(invalid)?;
        if width == 0 || height == 0 || width > 8192 || height > 8192 {
            return Err(invalid());
        }
        let size = (width as usize)
            .checked_mul(height as usize)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(invalid)?;
        if size > 64 * 1024 * 1024 {
            return Err(invalid());
        }
        let encoded = event["bgra_b64"].as_str().ok_or_else(invalid)?;
        if encoded.len() != size.div_ceil(3) * 4 {
            return Err(invalid());
        }
        let mut rgba = STANDARD.decode(encoded).map_err(|_| invalid())?;
        if rgba.len() != size {
            return Err(invalid());
        }
        for pixel in rgba.chunks_exact_mut(4) {
            pixel.swap(0, 2);
            let alpha = u32::from(pixel[3]);
            if alpha == 0 {
                pixel[0] = 0;
                pixel[1] = 0;
                pixel[2] = 0;
            } else if alpha < 255 {
                for channel in &mut pixel[..3] {
                    *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
                }
            }
        }
        Ok(Self {
            tab_id,
            frame_id,
            width,
            height,
            rgba,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeTab {
    pub id: u64,
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub refusal: Option<String>,
    pub load_error: Option<String>,
    pub document: u64,
}

/// Experimental tab manager; the existing browser remains the active backend.
pub struct NativeTabs {
    engine: NativeEngine,
    tabs: BTreeMap<u64, NativeTab>,
    active: Option<u64>,
    next_id: u64,
    next_request_id: u64,
    responses: BTreeMap<u64, Value>,
    pending_requests: std::collections::BTreeSet<u64>,
    find_results: BTreeMap<u64, Value>,
    pending_permissions: BTreeMap<u64, (u64, u64)>,
    pending_dialogs: BTreeMap<u64, (u64, u64)>,
    pending_auths: BTreeMap<u64, (u64, u64)>,
    pending_navigation: BTreeMap<u64, (String, u64, bool, Option<Result<(), String>>)>,
    uncertain_navigation: std::collections::BTreeSet<u64>,
    allowed_roots: Vec<PathBuf>,
}

impl NativeTabs {
    pub fn new(engine: NativeEngine, allowed_roots: Vec<PathBuf>) -> Self {
        Self {
            engine,
            tabs: BTreeMap::new(),
            active: None,
            next_id: 1,
            next_request_id: 1,
            responses: BTreeMap::new(),
            pending_requests: std::collections::BTreeSet::new(),
            find_results: BTreeMap::new(),
            pending_permissions: BTreeMap::new(),
            pending_dialogs: BTreeMap::new(),
            pending_auths: BTreeMap::new(),
            pending_navigation: BTreeMap::new(),
            uncertain_navigation: std::collections::BTreeSet::new(),
            allowed_roots,
        }
    }

    pub fn open(&mut self, url: &str, width: u32, height: u32, focused: bool) -> Result<u64, crate::BrowserError> {
        let id = self.next_id;
        let next = id
            .checked_add(1)
            .ok_or_else(|| crate::BrowserError::Protocol("native tab IDs exhausted".into()))?;
        self.engine
            .open_tab(id, url, width, height, focused, &self.allowed_roots)?;
        self.next_id = next;
        self.tabs.insert(
            id,
            NativeTab {
                id,
                url: crate::normalize_url(url),
                title: String::new(),
                loading: true,
                can_go_back: false,
                can_go_forward: false,
                refusal: None,
                load_error: None,
                document: 0,
            },
        );
        if focused {
            if let Err(error) = self.select(id) {
                let _ = self.engine.close_tab(id);
                self.tabs.remove(&id);
                return Err(error);
            }
        }
        Ok(id)
    }

    pub fn select(&mut self, id: u64) -> Result<(), crate::BrowserError> {
        self.require_tab(id)?;
        if let Ok(mut frames) = self.engine.frames.lock() { frames.retain(|tab_id, _| *tab_id == id); }
        self.engine.set_visible_tabs(&[id])?;
        if let Err(error) = self.engine.send(&json!({"type":"focus_tab", "tab_id":id})) {
            let previous: Vec<u64> = self.active.into_iter().collect();
            let _ = self.engine.set_visible_tabs(&previous);
            return Err(error.into());
        }
        self.active = Some(id);
        Ok(())
    }

    pub fn close(&mut self, id: u64) -> Result<(), crate::BrowserError> {
        self.require_tab(id)?;
        self.engine.close_tab(id)?;
        self.engine.discard_frame(id);
        self.tabs.remove(&id);
        self.find_results.remove(&id);
        self.uncertain_navigation.remove(&id);
        if let Some((_, _, _, result)) = self.pending_navigation.get_mut(&id) { *result = Some(Err("tab closed during navigation".into())); }
        if self.active == Some(id) {
            self.active = None;
            if let Some(next) = self.tabs.keys().next().copied() {
                self.select(next)?;
            } else {
                self.engine.set_visible_tabs(&[])?;
            }
        }
        Ok(())
    }

    pub fn navigate(&mut self, id: u64, url: &str) -> Result<(), crate::BrowserError> {
        self.require_tab(id)?;
        if self.pending_navigation.contains_key(&id) {
            return Err(crate::BrowserError::Protocol("native navigation already pending for this tab".into()));
        }
        if self.uncertain_navigation.contains(&id) {
            return Err(crate::BrowserError::Protocol("previous native navigation was not confirmed; close and reopen this tab".into()));
        }
        let normalized = crate::normalize_url(url);
        let tab = self.tabs.get(&id).expect("tab checked above");
        let document = tab.document;
        let same_document = tab.url != normalized && tab.url.split('#').next() == normalized.split('#').next();
        self.engine.navigate(id, &normalized, &self.allowed_roots)?;
        self.pending_navigation.insert(id, (normalized, document, same_document, None));
        if let Some(tab) = self.tabs.get_mut(&id) { tab.refusal = None; tab.load_error = None; }
        Ok(())
    }

    pub fn take_navigation_result(&mut self, id: u64) -> Option<Result<(), String>> {
        let result = self.pending_navigation.get_mut(&id)?.3.take()?;
        self.pending_navigation.remove(&id);
        Some(result)
    }

    pub fn cancel_navigation(&mut self, id: u64) {
        if self.pending_navigation.remove(&id).is_some() {
            self.uncertain_navigation.insert(id);
        }
    }

    pub fn set_zoom(&mut self, id: u64, factor: f64) -> Result<(), crate::BrowserError> {
        self.require_tab(id)?;
        if !factor.is_finite() || !(0.25..=5.0).contains(&factor) {
            return Err(crate::BrowserError::Protocol("invalid native zoom".into()));
        }
        self.engine.send(&json!({"type":"set_zoom", "tab_id":id, "factor":factor}))?;
        Ok(())
    }

    pub fn answer_permission(&mut self, request_id: u64, allow: bool, persist: bool) -> Result<(), crate::BrowserError> {
        let (tab_id, _) = self.pending_permissions.remove(&request_id).ok_or_else(|| crate::BrowserError::Protocol("unknown permission request".into()))?;
        self.engine.answer_permission(tab_id, request_id, allow, persist)?;
        Ok(())
    }

    pub fn answer_dialog(&mut self, request_id: u64, accept: bool, text: String) -> Result<(), crate::BrowserError> {
        let (tab_id, _) = self.pending_dialogs.remove(&request_id).ok_or_else(|| crate::BrowserError::Protocol("unknown dialog request".into()))?;
        self.engine.answer_dialog(tab_id, request_id, accept, text)?;
        Ok(())
    }

    pub fn answer_auth(&mut self, request_id: u64, username: Option<String>, password: Option<String>) -> Result<(), crate::BrowserError> {
        let (tab_id, _) = self.pending_auths.remove(&request_id).ok_or_else(|| crate::BrowserError::Protocol("unknown auth request".into()))?;
        self.engine.answer_auth(tab_id, request_id, username, password)?;
        Ok(())
    }

    pub fn sync_site_permissions(&mut self, entries: Vec<Value>) -> Result<(), crate::BrowserError> {
        self.engine.sync_site_permissions(entries)?;
        Ok(())
    }

    pub fn navigation_action(
        &mut self,
        id: u64,
        action: &str,
    ) -> Result<NativeTab, crate::BrowserError> {
        self.require_tab(id)?;
        let message = match action {
            "back" | "forward" | "stop" => json!({"type":action, "tab_id":id}),
            "reload" => json!({"type":"reload", "tab_id":id, "ignore_cache":false}),
            _ => {
                return Err(crate::BrowserError::Protocol(
                    "unsupported native navigation action".into(),
                ))
            }
        };
        self.engine.send(&message)?;
        Ok(self.tabs.get(&id).expect("tab checked above").clone())
    }

    pub fn resize(
        &mut self,
        id: u64,
        width: u32,
        height: u32,
        scale: f64,
    ) -> Result<(), crate::BrowserError> {
        self.require_tab(id)?;
        if !(1..=8192).contains(&width)
            || !(1..=8192).contains(&height)
            || !scale.is_finite()
            || !(0.25..=4.0).contains(&scale)
        {
            return Err(crate::BrowserError::Protocol(
                "invalid native viewport".into(),
            ));
        }
        self.engine.send(&json!({"type":"resize", "tab_id":id, "width_pt":width, "height_pt":height, "scale":scale}))?;
        Ok(())
    }

    pub fn input(&mut self, id: u64, event: Value) -> Result<(), crate::BrowserError> {
        self.require_tab(id)?;
        let kind = event["type"].as_str().unwrap_or("");
        let release = kind == "mouse_button" && event["up"].as_bool() == Some(true);
        if self.active != Some(id) && !release {
            return Err(crate::BrowserError::Protocol("native input target is not the active tab".into()));
        }
        if !matches!(
            kind,
            "mouse_move" | "mouse_button" | "wheel" | "key" | "ime"
        ) {
            return Err(crate::BrowserError::Protocol(
                "unsupported native input".into(),
            ));
        }
        let mut event = event;
        event["tab_id"] = json!(id);
        self.engine.send(&event)?;
        Ok(())
    }

    pub fn begin_cdp_call(
        &mut self,
        tab_id: u64,
        method: &str,
        params: Value,
    ) -> Result<u64, crate::BrowserError> {
        self.require_tab(tab_id)?;
        if self.pending_requests.len() >= 256 {
            return Err(crate::BrowserError::Protocol(
                "too many native CDP requests".into(),
            ));
        }
        let request_id = self.next_request_id;
        self.next_request_id = request_id
            .checked_add(1)
            .ok_or_else(|| crate::BrowserError::Protocol("native request IDs exhausted".into()))?;
        self.engine.cdp_call(tab_id, request_id, method, params)?;
        self.pending_requests.insert(request_id);
        Ok(request_id)
    }

    pub fn begin_upload_files(&mut self, tab_id: u64, backend_node_id: i64, files: &[String]) -> Result<u64, crate::BrowserError> {
        self.require_tab(tab_id)?;
        if !self.engine.supports_agent_files() {
            return Err(crate::BrowserError::Protocol("native engine does not support confined uploads".into()));
        }
        if self.pending_requests.len() >= 256 {
            return Err(crate::BrowserError::Protocol("too many native requests".into()));
        }
        let request_id = self.next_request_id;
        self.next_request_id = request_id.checked_add(1)
            .ok_or_else(|| crate::BrowserError::Protocol("native request IDs exhausted".into()))?;
        self.engine.send(&json!({"type":"upload_files", "tab_id":tab_id, "request_id":request_id, "backend_node_id":backend_node_id, "files":files}))?;
        self.pending_requests.insert(request_id);
        Ok(request_id)
    }

    pub fn begin_drop_files(&mut self, tab_id: u64, x: f64, y: f64, files: &[String]) -> Result<u64, crate::BrowserError> {
        self.require_tab(tab_id)?;
        if !self.engine.supports_agent_files() || !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 {
            return Err(crate::BrowserError::Protocol("native file drop unavailable or invalid coordinates".into()));
        }
        if self.pending_requests.len() >= 256 {
            return Err(crate::BrowserError::Protocol("too many native requests".into()));
        }
        let request_id = self.next_request_id;
        self.next_request_id = request_id.checked_add(1)
            .ok_or_else(|| crate::BrowserError::Protocol("native request IDs exhausted".into()))?;
        self.engine.send(&json!({"type":"drop_files", "tab_id":tab_id, "request_id":request_id, "x":x, "y":y, "files":files}))?;
        self.pending_requests.insert(request_id);
        Ok(request_id)
    }

    pub fn begin_site_cookies(&mut self, tab_id: u64) -> Result<u64, crate::BrowserError> {
        self.require_tab(tab_id)?;
        if self.pending_requests.len() >= 256 {
            return Err(crate::BrowserError::Protocol("too many native requests".into()));
        }
        let request_id = self.next_request_id;
        self.next_request_id = request_id.checked_add(1)
            .ok_or_else(|| crate::BrowserError::Protocol("native request IDs exhausted".into()))?;
        self.engine.send(&json!({"type":"site_cookies", "tab_id":tab_id, "request_id":request_id}))?;
        self.pending_requests.insert(request_id);
        Ok(request_id)
    }

    pub fn find(&mut self, tab_id: u64, query: &str, forward: bool, match_case: bool, find_next: bool) -> Result<(), crate::BrowserError> {
        self.stable_tab(tab_id)?;
        if !self.engine.find { return Err(crate::BrowserError::Protocol("native engine does not support find".into())); }
        if query.is_empty() || query.len() > 4096 { return Err(crate::BrowserError::Protocol("find query must contain 1 to 4096 bytes".into())); }
        self.find_results.remove(&tab_id);
        self.engine.send(&json!({"type":"find", "tab_id":tab_id, "query":query, "forward":forward, "match_case":match_case, "find_next":find_next, "user_initiated":true}))?;
        Ok(())
    }

    pub fn find_result(&self, tab_id: u64) -> Option<Value> {
        self.find_results.get(&tab_id).cloned()
    }

    pub fn stop_find(&mut self, tab_id: u64) -> Result<(), crate::BrowserError> {
        self.require_tab(tab_id)?;
        if !self.engine.find { return Err(crate::BrowserError::Protocol("native engine does not support find".into())); }
        self.engine.send(&json!({"type":"stop_find", "tab_id":tab_id, "clear_selection":true}))?;
        self.find_results.remove(&tab_id);
        Ok(())
    }

    pub fn stable_tab(&self, tab_id: u64) -> Result<NativeTab, crate::BrowserError> {
        self.require_tab(tab_id)?;
        if self.pending_navigation.contains_key(&tab_id) || self.uncertain_navigation.contains(&tab_id) {
            return Err(crate::BrowserError::Protocol("native tab navigation is not stable".into()));
        }
        let tab = self.tabs.get(&tab_id).expect("tab checked above");
        if tab.loading {
            return Err(crate::BrowserError::Protocol("native tab is loading".into()));
        }
        Ok(tab.clone())
    }

    pub fn begin_profile_cookies(&mut self, tab_id: u64) -> Result<u64, crate::BrowserError> {
        self.require_tab(tab_id)?;
        if self.pending_requests.len() >= 256 {
            return Err(crate::BrowserError::Protocol("too many native requests".into()));
        }
        let request_id = self.next_request_id;
        self.next_request_id = request_id.checked_add(1)
            .ok_or_else(|| crate::BrowserError::Protocol("native request IDs exhausted".into()))?;
        self.engine.send(&json!({"type":"profile_cookies_list", "request_id":request_id}))?;
        self.pending_requests.insert(request_id);
        Ok(request_id)
    }

    pub fn take_cdp_response(&mut self, request_id: u64) -> Option<Value> {
        let response = self.responses.remove(&request_id);
        if response.is_some() {
            self.pending_requests.remove(&request_id);
        }
        response
    }

    pub fn cancel_cdp_request(&mut self, request_id: u64) {
        self.pending_requests.remove(&request_id);
        self.responses.remove(&request_id);
    }

    pub fn tabs(&self) -> impl Iterator<Item = &NativeTab> {
        self.tabs.values()
    }
    pub fn active(&self) -> Option<u64> {
        self.active
    }
    pub fn engine_mut(&mut self) -> &mut NativeEngine {
        &mut self.engine
    }

    pub fn poll_event(&mut self) -> Result<Option<Value>, crate::BrowserError> {
        match self.engine.recv_timeout(Duration::ZERO) {
            Ok(event) => {
                self.apply_event(&event)?;
                Ok(Some(event))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(crate::BrowserError::Protocol(
                "native event stream disconnected".into(),
            )),
        }
    }

    pub fn poll_frame(&self) -> Result<Option<NativeFrame>, crate::BrowserError> {
        let Some(id) = self.active else { return Ok(None); };
        self.engine.take_frame(id)?.map(|event| NativeFrame::from_event(&event)).transpose()
    }

    pub fn apply_event(&mut self, event: &Value) -> Result<(), crate::BrowserError> {
        if event["type"] == "cdp_response" || event["type"] == "profile_cookies" || event["type"] == "profile_cookies_imported" {
            if let Some(id) = event["request_id"].as_u64() {
                if self.pending_requests.contains(&id) {
                    self.responses.insert(id, event.clone());
                }
            }
        } else if event["type"] == "permission_request" {
            if let (Some(tab_id), Some(request_id)) = (event["tab_id"].as_u64(), event["id"].as_u64()) {
                self.pending_permissions.insert(request_id, (tab_id, request_id));
            }
        } else if event["type"] == "dialog" {
            if let (Some(tab_id), Some(request_id)) = (event["tab_id"].as_u64(), event["id"].as_u64()) {
                self.pending_dialogs.insert(request_id, (tab_id, request_id));
            }
        } else if event["type"] == "auth_request" {
            if let (Some(tab_id), Some(request_id)) = (event["tab_id"].as_u64(), event["id"].as_u64()) {
                self.pending_auths.insert(request_id, (tab_id, request_id));
            }
        } else if event["type"] == "find_result" {
            if let Some(id) = event["tab_id"].as_u64().filter(|id| self.tabs.contains_key(id)) {
                self.find_results.insert(id, event.clone());
            }
        } else if event["type"] == "refused" {
            if let Some(tab) = event["tab_id"].as_u64().and_then(|id| self.tabs.get_mut(&id)) {
                let reason = event["reason"].as_str().unwrap_or("navigation refused").to_owned();
                tab.refusal = Some(reason.clone());
                tab.loading = false;
                if let Some((_, _, _, result)) = self.pending_navigation.get_mut(&tab.id) { *result = Some(Err(reason)); }
            }
        } else if event["type"] == "controlled_permission_refused" {
            if let Some(tab) = event["tab_id"].as_u64().and_then(|id| self.tabs.get_mut(&id)) {
                let reason = "navigation refused because the site has inherited permissions".to_string();
                tab.refusal = Some(reason.clone());
                tab.loading = false;
                if let Some((_, _, _, result)) = self.pending_navigation.get_mut(&tab.id) { *result = Some(Err(reason)); }
            }
        } else if event["type"] == "tab_closed" {
            if let Some(id) = event["tab_id"].as_u64() {
                self.tabs.remove(&id);
                self.find_results.remove(&id);
                self.uncertain_navigation.remove(&id);
                if let Some((_, _, _, result)) = self.pending_navigation.get_mut(&id) { *result = Some(Err("tab closed during navigation".into())); }
                self.engine.discard_frame(id);
                if self.active == Some(id) {
                    self.active = None;
                    if let Some(next) = self.tabs.keys().next().copied() {
                        self.select(next)?;
                    } else {
                        self.engine.set_visible_tabs(&[])?;
                    }
                }
            }
        } else if event["type"] == "tab_update" {
            if let Some(id) = event["tab"]["tab_id"].as_u64() {
                if let Some(tab) = self.tabs.get_mut(&id) {
                    let snapshot = &event["tab"];
                    if let Some((requested, previous_document, same_document, result)) = self.pending_navigation.get_mut(&id) {
                        let new_document = snapshot["document"].as_u64().is_some_and(|document| document > *previous_document);
                        let fragment_update = *same_document && snapshot["url"].as_str() == Some(requested.as_str());
                        if new_document || fragment_update {
                            if let Some(error) = snapshot["load_error"].as_str() {
                                *result = Some(Err(format!("page load failed: {error}")));
                            } else if result.is_none() && (new_document || fragment_update) && snapshot["loading"].as_bool() == Some(false) {
                                *result = Some(Ok(()));
                            }
                        }
                    }
                    if let Some(document) = snapshot["document"].as_u64() { tab.document = document; }
                    if let Some(url) = snapshot["url"].as_str() {
                        tab.url = url.to_owned();
                    }
                    if let Some(title) = snapshot["title"].as_str() {
                        tab.title = title.to_owned();
                    }
                    if let Some(loading) = snapshot["loading"].as_bool() {
                        tab.loading = loading;
                    }
                    tab.load_error = snapshot["load_error"].as_str().map(str::to_owned);
                    if let Some(back) = snapshot["can_go_back"].as_bool() {
                        tab.can_go_back = back;
                    }
                    if let Some(forward) = snapshot["can_go_forward"].as_bool() {
                        tab.can_go_forward = forward;
                    }
                }
            }
        }
        Ok(())
    }

    fn require_tab(&self, id: u64) -> Result<(), crate::BrowserError> {
        if self.tabs.contains_key(&id) {
            Ok(())
        } else {
            Err(crate::BrowserError::Protocol(format!(
                "unknown native tab {id}"
            )))
        }
    }
}

fn read_events(stream: UnixStream, events: mpsc::Sender<Value>, frames: Arc<Mutex<BTreeMap<u64, Value>>>, closed: Arc<Mutex<std::collections::BTreeSet<u64>>>) {
    dispatch_events(BufReader::new(stream), events, frames, closed);
}

fn dispatch_events(
    mut reader: impl BufRead,
    events: mpsc::Sender<Value>,
    frames: Arc<Mutex<BTreeMap<u64, Value>>>,
    closed: Arc<Mutex<std::collections::BTreeSet<u64>>>,
) {
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if let Ok(event) = serde_json::from_str::<Value>(&line) {
            if event["type"] == "cpu_frame" {
                if let Some(id) = event["tab_id"].as_u64() {
                    let Ok(closed_tabs) = closed.lock() else { break; };
                    if closed_tabs.contains(&id) { continue; }
                    let Ok(mut latest) = frames.lock() else { break; };
                    if !latest.contains_key(&id) && latest.len() >= 32 {
                        if let Some(oldest_id) = latest.keys().next().copied() { latest.remove(&oldest_id); }
                    }
                    latest.insert(id, event);
                }
            } else if events.send(event).is_err() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_bgra_frame_and_rejects_invalid_lengths() {
        let event = json!({"type":"cpu_frame", "tab_id":2, "frame_id":3, "width":1, "height":1, "bgra_b64":STANDARD.encode([10,20,30,255])});
        let frame = NativeFrame::from_event(&event).unwrap();
        assert_eq!(frame.rgba, [30, 20, 10, 255]);
        assert_eq!(frame.tab_id, 2);
        let transparent = json!({"type":"cpu_frame", "tab_id":2, "frame_id":4, "width":1, "height":1, "bgra_b64":STANDARD.encode([25,50,100,128])});
        assert_eq!(NativeFrame::from_event(&transparent).unwrap().rgba, [199,100,50,128]);
        let mut invalid = event;
        invalid["width"] = json!(2);
        assert!(NativeFrame::from_event(&invalid).is_err());
    }

    #[test]
    fn frames_do_not_displace_control_events() {
        let input = b"{\"type\":\"cpu_frame\",\"tab_id\":1,\"frame_id\":1}\n{\"type\":\"cpu_frame\",\"tab_id\":1,\"frame_id\":2}\n{\"type\":\"cdp_response\",\"request_id\":7}\n";
        let (events_tx, events) = mpsc::channel();
        let frames = Arc::new(Mutex::new(BTreeMap::new()));
        let closed = Arc::new(Mutex::new(std::collections::BTreeSet::new()));
        dispatch_events(&input[..], events_tx, Arc::clone(&frames), closed);
        assert_eq!(frames.lock().unwrap().get(&1).unwrap()["frame_id"], 2);
        assert_eq!(events.try_recv().unwrap()["request_id"], 7);
    }
}

impl Drop for NativeEngine {
    fn drop(&mut self) {
        let _ = self.send(&json!({"type":"shutdown"}));
        let _ = self.writer.shutdown(std::net::Shutdown::Both);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break;
                }
            }
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}
