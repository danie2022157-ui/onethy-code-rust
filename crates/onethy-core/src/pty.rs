use crate::EngineError;
use chrono::Utc;
use onethy_protocol::v2::{CreatePtyRequestV2, PtyInfoV2, PtySizeV2, UpdatePtyRequestV2};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{broadcast, Mutex};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const MAX_REPLAY_BYTES: usize = 512 * 1024;

#[derive(Default)]
struct ReplayBuffer {
    bytes: Vec<u8>,
    base_offset: usize,
}

impl ReplayBuffer {
    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
        if self.bytes.len() > MAX_REPLAY_BYTES {
            let excess = self.bytes.len() - MAX_REPLAY_BYTES;
            self.bytes.drain(..excess);
            self.base_offset += excess;
        }
    }

    fn end_cursor(&self) -> usize {
        self.base_offset + self.bytes.len()
    }

    fn slice_from(&self, cursor: isize) -> (Vec<u8>, usize) {
        let start = if cursor < 0 {
            0usize
        } else {
            (cursor as usize).saturating_sub(self.base_offset)
        };
        let slice = if start >= self.bytes.len() {
            Vec::new()
        } else {
            self.bytes[start..].to_vec()
        };
        (slice, self.end_cursor())
    }
}

struct PtyProcess {
    id: String,
    title: RwLock<String>,
    command: String,
    args: Vec<String>,
    cwd: String,
    pid: u32,
    size: RwLock<Option<PtySizeV2>>,
    running: Arc<AtomicBool>,
    stdin: Arc<Mutex<ChildStdin>>,
    child: Arc<Mutex<Child>>,
    replay: Arc<RwLock<ReplayBuffer>>,
    output: broadcast::Sender<Vec<u8>>,
}

pub struct PtyManager {
    sessions: RwLock<BTreeMap<String, Arc<PtyProcess>>>,
    tickets: RwLock<HashMap<String, (String, i64)>>,
}

impl Default for PtyManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PtyManager {
    pub fn new() -> Self {
        Self {
            sessions: RwLock::new(BTreeMap::new()),
            tickets: RwLock::new(HashMap::new()),
        }
    }

    pub fn spawn(&self, default_cwd: &Path, req: CreatePtyRequestV2) -> Result<PtyInfoV2, EngineError> {
        let command = req.command.unwrap_or_else(|| {
            if cfg!(windows) {
                "powershell.exe".to_string()
            } else {
                std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string())
            }
        });
        let args = req.args.unwrap_or_else(|| {
            if cfg!(windows) && command.to_lowercase().contains("powershell") {
                vec![
                    "-NoLogo".to_string(),
                    "-NoProfile".to_string(),
                    "-NoExit".to_string(),
                    "-Command".to_string(),
                    "-".to_string(),
                ]
            } else {
                Vec::new()
            }
        });
        let cwd = req
            .cwd
            .unwrap_or_else(|| default_cwd.to_string_lossy().to_string());
        let title = req.title.unwrap_or_else(|| "Terminal".to_string());

        let mut cmd = Command::new(&command);
        cmd.args(&args)
            .current_dir(&cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| EngineError::Mcp(format!("pty spawn failed: {e}")))?;
        let pid = child.id().unwrap_or(0);
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| EngineError::Mcp("pty missing stdin".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| EngineError::Mcp("pty missing stdout".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| EngineError::Mcp("pty missing stderr".to_string()))?;

        let id = format!("pty_{}", uuid::Uuid::new_v4().simple());
        let (tx, _) = broadcast::channel(256);
        let replay = Arc::new(RwLock::new(ReplayBuffer::default()));
        let running = Arc::new(AtomicBool::new(true));

        let proc = Arc::new(PtyProcess {
            id: id.clone(),
            title: RwLock::new(title),
            command,
            args,
            cwd,
            pid,
            size: RwLock::new(req.size),
            running: Arc::clone(&running),
            stdin: Arc::new(Mutex::new(stdin)),
            child: Arc::new(Mutex::new(child)),
            replay: Arc::clone(&replay),
            output: tx.clone(),
        });

        let pump_out = Arc::clone(&replay);
        let pump_tx = tx.clone();
        tokio::spawn(async move {
            let mut reader = stdout;
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let slice = buf[..n].to_vec();
                if let Ok(mut rep) = pump_out.write() {
                    rep.push(&slice);
                }
                let _ = pump_tx.send(slice);
            }
        });

        let err_replay = Arc::clone(&replay);
        let err_tx = tx;
        tokio::spawn(async move {
            let mut reader = stderr;
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let slice = buf[..n].to_vec();
                if let Ok(mut rep) = err_replay.write() {
                    rep.push(&slice);
                }
                let _ = err_tx.send(slice);
            }
        });

        let child_wait = Arc::clone(&proc.child);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                let mut guard = child_wait.lock().await;
                if matches!(guard.try_wait(), Ok(Some(_))) {
                    running.store(false, Ordering::Relaxed);
                    break;
                }
            }
        });

        self.sessions.write().expect("pty lock").insert(id.clone(), Arc::clone(&proc));
        tracing::info!("[pty] Spawned id={} pid={} cwd={}", id, proc.pid, proc.cwd);
        Ok(to_info(&proc))
    }

    pub fn list(&self) -> Vec<PtyInfoV2> {
        self.sessions
            .read()
            .expect("pty lock")
            .values()
            .map(|p| to_info(p))
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<PtyInfoV2> {
        self.sessions
            .read()
            .expect("pty lock")
            .get(id)
            .map(|p| to_info(p))
    }

    pub fn update(&self, id: &str, req: UpdatePtyRequestV2) -> Option<PtyInfoV2> {
        let guard = self.sessions.read().expect("pty lock");
        let proc = guard.get(id)?;
        if let Some(title) = req.title {
            *proc.title.write().expect("title lock") = title;
        }
        if let Some(size) = req.size {
            *proc.size.write().expect("size lock") = Some(size);
        }
        Some(to_info(proc))
    }

    pub async fn delete(&self, id: &str) -> bool {
        let removed = self.sessions.write().expect("pty lock").remove(id);
        let Some(proc) = removed else {
            return false;
        };
        proc.running.store(false, Ordering::Relaxed);
        let mut child = proc.child.lock().await;
        let _ = child.kill().await;
        tracing::info!("[pty] Closed id={} pid={}", id, proc.pid);
        true
    }

    pub fn mint_token(&self, pty_id: &str) -> Option<String> {
        self.sessions.read().expect("pty lock").get(pty_id)?;
        let ticket = format!("tkt_{}", uuid::Uuid::new_v4().simple());
        let exp = Utc::now().timestamp_millis() + 60_000;
        self.tickets
            .write()
            .expect("ticket lock")
            .insert(ticket.clone(), (pty_id.to_string(), exp));
        Some(ticket)
    }

    pub fn validate_token(&self, pty_id: &str, ticket: &str) -> bool {
        let mut map = self.tickets.write().expect("ticket lock");
        let Some((target, exp)) = map.remove(ticket) else {
            return false;
        };
        target == pty_id && Utc::now().timestamp_millis() <= exp
    }

    pub fn attach(
        &self,
        pty_id: &str,
        cursor: isize,
    ) -> Option<(Vec<u8>, usize, broadcast::Receiver<Vec<u8>>)> {
        let guard = self.sessions.read().expect("pty lock");
        let proc = guard.get(pty_id)?;
        let (replay_bytes, end_cursor) = proc.replay.read().expect("replay lock").slice_from(cursor);
        Some((replay_bytes, end_cursor, proc.output.subscribe()))
    }

    pub async fn write_bytes(&self, pty_id: &str, data: &[u8]) -> Result<(), EngineError> {
        let proc = self
            .sessions
            .read()
            .expect("pty lock")
            .get(pty_id)
            .cloned()
            .ok_or_else(|| EngineError::TerminalNotFound(pty_id.to_string()))?;
        let mut stdin = proc.stdin.lock().await;
        stdin
            .write_all(data)
            .await
            .map_err(|e| EngineError::Mcp(e.to_string()))?;
        let _ = stdin.flush().await;
        Ok(())
    }

    pub async fn shutdown_all(&self) -> usize {
        let procs: Vec<Arc<PtyProcess>> = {
            let mut guard = self.sessions.write().expect("pty lock");
            let items = guard.values().cloned().collect();
            guard.clear();
            items
        };
        self.tickets.write().expect("ticket lock").clear();
        let count = procs.len();
        for proc in procs {
            proc.running.store(false, Ordering::Relaxed);
            let mut child = proc.child.lock().await;
            let _ = child.kill().await;
        }
        count
    }
}

fn to_info(p: &PtyProcess) -> PtyInfoV2 {
    PtyInfoV2 {
        id: p.id.clone(),
        title: p.title.read().expect("title lock").clone(),
        command: p.command.clone(),
        args: p.args.clone(),
        cwd: p.cwd.clone(),
        status: if p.running.load(Ordering::Relaxed) {
            "running".to_string()
        } else {
            "exited".to_string()
        },
        pid: p.pid,
        size: p.size.read().expect("size lock").clone(),
    }
}
