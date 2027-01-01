use crate::cef::protocol::{CefCommand, CefEvent, CefReadyInfo};
use crate::frames::{BrowserFrame, FrameBuffer};
use crate::{BrowserError, BrowserResult};
use serde_json::Value;
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc};

#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(windows)]
use uds_windows::UnixStream;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const READY_TIMEOUT: Duration = Duration::from_secs(30);
const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);

/// AF_UNIX transport for a single isolated CEF sidecar process (1 process = 1 profile).
pub struct CefTransport {
    child: Mutex<Child>,
    socket_path: PathBuf,
    writer: Mutex<UnixStream>,
    reader_handle: Mutex<Option<JoinHandle<()>>>,
    frames: Arc<FrameBuffer>,
    closed_tabs: Arc<Mutex<BTreeSet<u64>>>,
    alive: Arc<AtomicBool>,
    ready_info: CefReadyInfo,
}

impl CefTransport {
    pub fn spawn(
        executable: &Path,
        profile_dir: &Path,
        socket_dir: &Path,
        frames: Arc<FrameBuffer>,
        frame_notify: broadcast::Sender<u64>,
        event_tx: mpsc::UnboundedSender<CefEvent>,
    ) -> BrowserResult<Self> {
        std::fs::create_dir_all(socket_dir)?;
        std::fs::create_dir_all(profile_dir)?;

        let socket_path = socket_dir.join(format!(
            "ob-{}.sock",
            &uuid::Uuid::new_v4().simple().to_string()[..14]
        ));
        if socket_path.to_string_lossy().len() > 107 {
            return Err(BrowserError::Protocol(format!(
                "AF_UNIX socket path exceeds 107-byte OS limit: {}",
                socket_path.display()
            )));
        }

        let working_dir = executable.parent().ok_or_else(|| {
            BrowserError::Protocol("browser engine executable has no parent directory".into())
        })?;

        tracing::info!(
            executable = %executable.display(),
            profile = %profile_dir.display(),
            socket = %socket_path.display(),
            "[browser] Spawning CEF sidecar process"
        );

        let mut cmd = Command::new(executable);
        cmd.current_dir(working_dir)
            .arg("--socket")
            .arg(&socket_path)
            // Required env vars understood by the CEF engine binary
            .env("OPENCODE_BROWSER_PROFILE", profile_dir)
            .env("OPENCODE_BROWSER_CPU_FRAMES", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn()?;

        let deadline = Instant::now() + CONNECT_TIMEOUT;
        let stream = loop {
            match UnixStream::connect(&socket_path) {
                Ok(stream) => break stream,
                Err(err) => {
                    if let Ok(Some(status)) = child.try_wait() {
                        let _ = std::fs::remove_file(&socket_path);
                        return Err(BrowserError::Disconnected(format!(
                            "CEF sidecar exited prematurely with status {status}"
                        )));
                    }
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = std::fs::remove_file(&socket_path);
                        return Err(BrowserError::Timeout(format!(
                            "timed out connecting to CEF socket after {}s: {err}",
                            CONNECT_TIMEOUT.as_secs()
                        )));
                    }
                    thread::sleep(Duration::from_millis(40));
                }
            }
        };

        let reader_stream = match stream.try_clone() {
            Ok(s) => s,
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&socket_path);
                return Err(BrowserError::Io(err));
            }
        };

        let closed_tabs = Arc::new(Mutex::new(BTreeSet::new()));
        let alive = Arc::new(AtomicBool::new(true));

        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<CefReadyInfo>();
        let reader_frames = Arc::clone(&frames);
        let reader_closed = Arc::clone(&closed_tabs);
        let reader_alive = Arc::clone(&alive);

        let reader_handle = thread::Builder::new()
            .name("onethy-cef-reader".to_string())
            .spawn(move || {
                read_loop(
                    BufReader::new(reader_stream),
                    reader_frames,
                    frame_notify,
                    reader_closed,
                    Some(ready_tx),
                    event_tx,
                    reader_alive,
                );
            })?;

        let transport = Self {
            child: Mutex::new(child),
            socket_path,
            writer: Mutex::new(stream),
            reader_handle: Mutex::new(Some(reader_handle)),
            frames,
            closed_tabs,
            alive,
            ready_info: CefReadyInfo::default(),
        };

        // Perform handshake
        transport.send(&CefCommand::Hello {
            pid: std::process::id(),
            software_frames: true,
        })?;

        let ready_info = ready_rx.recv_timeout(READY_TIMEOUT).map_err(|e| {
            BrowserError::Timeout(format!(
                "CEF engine did not complete handshake within {}s: {e}",
                READY_TIMEOUT.as_secs()
            ))
        })?;

        if !ready_info.software_frames {
            return Err(BrowserError::Protocol(
                "CEF engine did not acknowledge software_frames".into(),
            ));
        }

        tracing::info!(
            software_frames = ready_info.software_frames,
            agent_files = ready_info.agent_files,
            find = ready_info.find,
            "[browser] CEF handshake ready"
        );

        let mut transport = transport;
        transport.ready_info = ready_info;
        Ok(transport)
    }

    pub fn ready_info(&self) -> &CefReadyInfo {
        &self.ready_info
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed)
    }

    pub fn mark_tab_closed(&self, tab_id: u64) {
        if let Ok(mut set) = self.closed_tabs.lock() {
            set.insert(tab_id);
        }
        self.frames.remove(tab_id);
    }

    pub fn unmark_tab_closed(&self, tab_id: u64) {
        if let Ok(mut set) = self.closed_tabs.lock() {
            set.remove(&tab_id);
        }
    }

    pub fn send(&self, cmd: &CefCommand) -> BrowserResult<()> {
        let mut payload = serde_json::to_vec(&cmd.to_wire_json())
            .map_err(|e| BrowserError::Protocol(format!("serialize CEF command: {e}")))?;
        payload.push(b'\n');
        let mut writer = self
            .writer
            .lock()
            .map_err(|_| BrowserError::Protocol("CEF writer lock poisoned".into()))?;
        writer.write_all(&payload).map_err(|e| {
            self.alive.store(false, Ordering::Relaxed);
            BrowserError::Disconnected(format!("write to CEF socket failed: {e}"))
        })?;
        writer.flush().map_err(|e| {
            self.alive.store(false, Ordering::Relaxed);
            BrowserError::Disconnected(format!("flush to CEF socket failed: {e}"))
        })?;
        Ok(())
    }

    pub fn shutdown_now(&self) {
        let _ = self.send(&CefCommand::Shutdown);
        if let Ok(writer) = self.writer.lock() {
            let _ = writer.shutdown(std::net::Shutdown::Both);
        }
        self.alive.store(false, Ordering::Relaxed);
        if let Ok(mut child) = self.child.lock() {
            let deadline = Instant::now() + SHUTDOWN_WAIT;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(25));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        if let Ok(mut handle_slot) = self.reader_handle.lock() {
            if let Some(handle) = handle_slot.take() {
                let _ = handle.join();
            }
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Drop for CefTransport {
    fn drop(&mut self) {
        self.shutdown_now();
    }
}

#[derive(serde::Deserialize)]
struct RawCpuFrame<'a> {
    tab_id: u64,
    frame_id: u64,
    width: u32,
    height: u32,
    bgra_b64: &'a str,
}

fn read_loop(
    mut reader: impl BufRead,
    frames: Arc<FrameBuffer>,
    frame_notify: broadcast::Sender<u64>,
    closed_tabs: Arc<Mutex<BTreeSet<u64>>>,
    mut ready_tx: Option<std::sync::mpsc::Sender<CefReadyInfo>>,
    event_tx: mpsc::UnboundedSender<CefEvent>,
    alive: Arc<AtomicBool>,
) {
    let mut line = String::with_capacity(256 * 1024);
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        // Fast path: avoid allocating a 5MB serde_json::Value DOM tree on every cpu_frame!
        let prefix = line.get(..80).unwrap_or(&line);
        if prefix.contains("\"cpu_frame\"") {
            if let Ok(raw) = serde_json::from_str::<RawCpuFrame<'_>>(&line) {
                if !closed_tabs
                    .lock()
                    .map(|s| s.contains(&raw.tab_id))
                    .unwrap_or(false)
                {
                    if let Ok(frame) = BrowserFrame::from_cef_bgra_b64_fast(
                        raw.tab_id,
                        raw.frame_id,
                        raw.width,
                        raw.height,
                        raw.bgra_b64,
                    ) {
                        frames.push(frame);
                        let _ = frame_notify.send(raw.tab_id);
                    }
                }
                continue;
            }
        }
        let Ok(raw) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if raw["type"] == "cpu_frame" {
            handle_cpu_frame(&raw, &frames, &frame_notify, &closed_tabs);
            continue;
        }
        let event = CefEvent::parse(raw);
        if let CefEvent::Ready(ref info) = event {
            if let Some(tx) = ready_tx.take() {
                let _ = tx.send(info.clone());
            }
        }
        if event_tx.send(event).is_err() {
            break;
        }
    }
    alive.store(false, Ordering::Relaxed);
}

fn handle_cpu_frame(
    raw: &Value,
    frames: &FrameBuffer,
    frame_notify: &broadcast::Sender<u64>,
    closed_tabs: &Mutex<BTreeSet<u64>>,
) {
    let Some(tab_id) = raw["tab_id"].as_u64() else {
        return;
    };
    if closed_tabs
        .lock()
        .map(|s| s.contains(&tab_id))
        .unwrap_or(false)
    {
        return;
    }
    let Some(seq) = raw["frame_id"].as_u64() else {
        return;
    };
    let Some(width) = raw["width"].as_u64().and_then(|v| u32::try_from(v).ok()) else {
        return;
    };
    let Some(height) = raw["height"].as_u64().and_then(|v| u32::try_from(v).ok()) else {
        return;
    };
    let Some(bgra_b64) = raw["bgra_b64"].as_str() else {
        return;
    };
    if let Ok(frame) = BrowserFrame::from_cef_bgra_b64_fast(tab_id, seq, width, height, bgra_b64) {
        frames.push(frame);
        let _ = frame_notify.send(tab_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;

    #[test]
    fn reader_coalesces_frames_and_delivers_control_events() {
        let px = STANDARD.encode([10u8, 20, 30, 255]);
        let wire = format!(
            "{{\"type\":\"ready\",\"software_frames\":true,\"agent_files\":true,\"find\":true}}\n\
             {{\"type\":\"cpu_frame\",\"tab_id\":1,\"frame_id\":1,\"width\":1,\"height\":1,\"bgra_b64\":\"{px}\"}}\n\
             {{\"type\":\"cpu_frame\",\"tab_id\":1,\"frame_id\":2,\"width\":1,\"height\":1,\"bgra_b64\":\"{px}\"}}\n\
             {{\"type\":\"cdp_response\",\"request_id\":9,\"result\":{{\"ok\":true}}}}\n"
        );
        let frames = Arc::new(FrameBuffer::default());
        let (frame_notify, _) = broadcast::channel(16);
        let closed = Arc::new(Mutex::new(BTreeSet::new()));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (event_tx, mut event_rx) = mpsc::unbounded_channel();
        let alive = Arc::new(AtomicBool::new(true));

        read_loop(
            wire.as_bytes(),
            Arc::clone(&frames),
            frame_notify,
            closed,
            Some(ready_tx),
            event_tx,
            alive,
        );

        let ready = ready_rx.try_recv().unwrap();
        assert!(ready.software_frames);
        assert!(ready.find);
        assert_eq!(frames.latest(1).unwrap().sequence, 2);

        // First event is Ready, second is CdpResponse
        let first = event_rx.try_recv().unwrap();
        assert!(matches!(first, CefEvent::Ready(_)));
        let second = event_rx.try_recv().unwrap();
        match second {
            CefEvent::CdpResponse { request_id, .. } => assert_eq!(request_id, 9),
            other => panic!("unexpected event: {other:?}"),
        }
    }
}
