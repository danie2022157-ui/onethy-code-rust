use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{oneshot, Mutex, RwLock};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LspDiagnostic {
    pub file: String,
    pub line: u32,
    pub character: u32,
    pub severity: String,
    pub message: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub code: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct LspServerSpec {
    pub language: &'static str,
    pub binary: &'static str,
    pub args: &'static [&'static str],
    pub extensions: &'static [&'static str],
}

pub const BUILTIN_LSP_SPECS: &[LspServerSpec] = &[
    LspServerSpec {
        language: "rust",
        binary: "rust-analyzer",
        args: &[],
        extensions: &["rs"],
    },
    LspServerSpec {
        language: "typescript",
        binary: "typescript-language-server",
        args: &["--stdio"],
        extensions: &["ts", "tsx", "js", "jsx", "mjs", "cjs"],
    },
    LspServerSpec {
        language: "python",
        binary: "pyright-langserver",
        args: &["--stdio"],
        extensions: &["py"],
    },
    LspServerSpec {
        language: "go",
        binary: "gopls",
        args: &[],
        extensions: &["go"],
    },
];

struct RunningLsp {
    _child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    pending: Arc<Mutex<HashMap<i64, oneshot::Sender<Value>>>>,
    diagnostics: Arc<RwLock<HashMap<String, Vec<LspDiagnostic>>>>,
    next_id: AtomicI64,
    versions: Mutex<HashMap<String, i32>>,
}

pub struct LspManager {
    servers: Mutex<HashMap<String, Arc<RunningLsp>>>,
}

impl Default for LspManager {
    fn default() -> Self {
        Self::new()
    }
}

impl LspManager {
    pub fn new() -> Self {
        Self {
            servers: Mutex::new(HashMap::new()),
        }
    }

    pub fn spec_for_path(path: &Path) -> Option<&'static LspServerSpec> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        BUILTIN_LSP_SPECS
            .iter()
            .find(|s| s.extensions.iter().any(|e| *e == ext))
    }

    fn binary_available(binary: &str) -> bool {
        let prog = if cfg!(windows) { "where.exe" } else { "which" };
        let mut cmd = std::process::Command::new(prog);
        cmd.arg(binary)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        cmd.status().is_ok_and(|s| s.success())
    }

    pub async fn status(&self) -> Value {
        let running_keys: Vec<String> = self.servers.lock().await.keys().cloned().collect();
        let servers: Vec<Value> = BUILTIN_LSP_SPECS
            .iter()
            .map(|spec| {
                let installed = Self::binary_available(spec.binary);
                let active = running_keys
                    .iter()
                    .any(|k| k.starts_with(&format!("{}:", spec.language)));
                json!({
                    "language": spec.language,
                    "binary": spec.binary,
                    "extensions": spec.extensions,
                    "installed": installed,
                    "running": active,
                })
            })
            .collect();
        json!({ "servers": servers, "activeCount": running_keys.len() })
    }

    async fn get_or_start(
        &self,
        spec: &'static LspServerSpec,
        workspace: &Path,
    ) -> Result<Arc<RunningLsp>, String> {
        let key = format!("{}:{}", spec.language, workspace.display());
        let mut guard = self.servers.lock().await;
        if let Some(existing) = guard.get(&key) {
            return Ok(Arc::clone(existing));
        }
        if !Self::binary_available(spec.binary) {
            return Err(format!(
                "LSP server `{}` for {} is not installed in PATH",
                spec.binary, spec.language
            ));
        }

        let mut cmd = Command::new(spec.binary);
        cmd.args(spec.args)
            .current_dir(workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn `{}`: {e}", spec.binary))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "LSP stdin unavailable".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "LSP stdout unavailable".to_string())?;

        let pending: Arc<Mutex<HashMap<i64, oneshot::Sender<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let diagnostics: Arc<RwLock<HashMap<String, Vec<LspDiagnostic>>>> =
            Arc::new(RwLock::new(HashMap::new()));

        let pending_reader = Arc::clone(&pending);
        let diag_reader = Arc::clone(&diagnostics);
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut content_len: Option<usize> = None;
                let mut header = String::new();
                loop {
                    header.clear();
                    let Ok(n) = reader.read_line(&mut header).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let trimmed = header.trim();
                    if trimmed.is_empty() {
                        break;
                    }
                    if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
                        content_len = rest.trim().parse::<usize>().ok();
                    }
                }
                let Some(len) = content_len else {
                    continue;
                };
                if len > 16 * 1024 * 1024 {
                    return;
                }
                let mut buf = vec![0u8; len];
                if reader.read_exact(&mut buf).await.is_err() {
                    return;
                }
                let Ok(val) = serde_json::from_slice::<Value>(&buf) else {
                    continue;
                };
                if let Some(id) = val.get("id").and_then(Value::as_i64) {
                    if let Some(tx) = pending_reader.lock().await.remove(&id) {
                        let _ = tx.send(val);
                    }
                } else if val.get("method").and_then(Value::as_str)
                    == Some("textDocument/publishDiagnostics")
                {
                    if let Some(uri) = val.pointer("/params/uri").and_then(Value::as_str) {
                        let items: Vec<LspDiagnostic> = val
                            .pointer("/params/diagnostics")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .map(|d| {
                                let sev = match d["severity"].as_u64().unwrap_or(1) {
                                    1 => "error",
                                    2 => "warning",
                                    3 => "info",
                                    _ => "hint",
                                };
                                LspDiagnostic {
                                    file: uri_to_display(uri),
                                    line: d.pointer("/range/start/line").and_then(Value::as_u64).unwrap_or(0) as u32 + 1,
                                    character: d.pointer("/range/start/character").and_then(Value::as_u64).unwrap_or(0) as u32 + 1,
                                    severity: sev.to_string(),
                                    message: d["message"].as_str().unwrap_or("").to_string(),
                                    source: d["source"].as_str().unwrap_or("").to_string(),
                                    code: d["code"]
                                        .as_str()
                                        .map(str::to_string)
                                        .or_else(|| d["code"].as_i64().map(|n| n.to_string()))
                                        .unwrap_or_default(),
                                }
                            })
                            .collect();
                        diag_reader.write().await.insert(uri.to_string(), items);
                    }
                }
            }
        });

        let srv = Arc::new(RunningLsp {
            _child: child,
            stdin: Arc::new(Mutex::new(stdin)),
            pending,
            diagnostics,
            next_id: AtomicI64::new(1),
            versions: Mutex::new(HashMap::new()),
        });

        let root_uri = path_to_uri(workspace);
        let _ = srv
            .request(
                "initialize",
                json!({
                    "processId": std::process::id(),
                    "rootUri": root_uri,
                    "capabilities": {
                        "textDocument": {
                            "publishDiagnostics": {},
                            "hover": { "contentFormat": ["markdown", "plaintext"] }
                        }
                    }
                }),
                Duration::from_secs(12),
            )
            .await?;
        srv.notify("initialized", json!({})).await?;
        guard.insert(key, Arc::clone(&srv));
        Ok(srv)
    }

    pub async fn notify_file_changed(&self, workspace: &Path, file: &Path) -> Result<Vec<LspDiagnostic>, String> {
        let Some(spec) = Self::spec_for_path(file) else {
            return Ok(Vec::new());
        };
        let srv = self.get_or_start(spec, workspace).await?;
        let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
        let uri = path_to_uri(file);
        let mut versions = srv.versions.lock().await;
        let version = versions.entry(uri.clone()).or_insert(0);
        *version += 1;
        let ver = *version;
        drop(versions);

        if ver == 1 {
            srv.notify(
                "textDocument/didOpen",
                json!({
                    "textDocument": {
                        "uri": uri,
                        "languageId": spec.language,
                        "version": ver,
                        "text": text,
                    }
                }),
            )
            .await?;
        } else {
            srv.notify(
                "textDocument/didChange",
                json!({
                    "textDocument": { "uri": uri, "version": ver },
                    "contentChanges": [{ "text": text }]
                }),
            )
            .await?;
        }

        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(120)).await;
            if let Some(items) = srv.diagnostics.read().await.get(&uri) {
                return Ok(items.clone());
            }
        }
        let result = srv
            .diagnostics
            .read()
            .await
            .get(&uri)
            .cloned()
            .unwrap_or_default();
        Ok(result)
    }

    pub async fn hover(
        &self,
        workspace: &Path,
        file: &Path,
        line_1based: u32,
        character_1based: u32,
    ) -> Result<Value, String> {
        let spec = Self::spec_for_path(file)
            .ok_or_else(|| format!("no LSP configured for `{}`", file.display()))?;
        let _ = self.notify_file_changed(workspace, file).await?;
        let srv = self.get_or_start(spec, workspace).await?;
        let uri = path_to_uri(file);
        let res = srv
            .request(
                "textDocument/hover",
                json!({
                    "textDocument": { "uri": uri },
                    "position": {
                        "line": line_1based.saturating_sub(1),
                        "character": character_1based.saturating_sub(1),
                    }
                }),
                Duration::from_secs(8),
            )
            .await?;
        Ok(res.get("result").cloned().unwrap_or(Value::Null))
    }

    pub async fn definition(
        &self,
        workspace: &Path,
        file: &Path,
        line_1based: u32,
        character_1based: u32,
    ) -> Result<Value, String> {
        let spec = Self::spec_for_path(file)
            .ok_or_else(|| format!("no LSP configured for `{}`", file.display()))?;
        let _ = self.notify_file_changed(workspace, file).await?;
        let srv = self.get_or_start(spec, workspace).await?;
        let uri = path_to_uri(file);
        let res = srv
            .request(
                "textDocument/definition",
                json!({
                    "textDocument": { "uri": uri },
                    "position": {
                        "line": line_1based.saturating_sub(1),
                        "character": character_1based.saturating_sub(1),
                    }
                }),
                Duration::from_secs(10),
            )
            .await?;
        Ok(res.get("result").cloned().unwrap_or(Value::Null))
    }

    pub async fn references(
        &self,
        workspace: &Path,
        file: &Path,
        line_1based: u32,
        character_1based: u32,
        include_declaration: bool,
    ) -> Result<Value, String> {
        let spec = Self::spec_for_path(file)
            .ok_or_else(|| format!("no LSP configured for `{}`", file.display()))?;
        let _ = self.notify_file_changed(workspace, file).await?;
        let srv = self.get_or_start(spec, workspace).await?;
        let uri = path_to_uri(file);
        let res = srv
            .request(
                "textDocument/references",
                json!({
                    "textDocument": { "uri": uri },
                    "position": {
                        "line": line_1based.saturating_sub(1),
                        "character": character_1based.saturating_sub(1),
                    },
                    "context": { "includeDeclaration": include_declaration }
                }),
                Duration::from_secs(12),
            )
            .await?;
        Ok(res.get("result").cloned().unwrap_or(Value::Null))
    }

    pub async fn all_diagnostics(&self) -> Vec<LspDiagnostic> {
        let srvs: Vec<Arc<RunningLsp>> = self.servers.lock().await.values().cloned().collect();
        let mut out = Vec::new();
        for s in srvs {
            let map = s.diagnostics.read().await;
            for items in map.values() {
                out.extend(items.iter().cloned());
            }
        }
        out
    }
}

impl RunningLsp {
    async fn send_frame(&self, payload: &Value) -> Result<(), String> {
        let body = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
        let header = format!("Content-Length: {}\r\n\r\n", body.len());
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(header.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        stdin.write_all(&body).await.map_err(|e| e.to_string())?;
        stdin.flush().await.map_err(|e| e.to_string())?;
        Ok(())
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.send_frame(&json!({ "jsonrpc": "2.0", "method": method, "params": params }))
            .await
    }

    async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);
        self.send_frame(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        }))
        .await?;
        tokio::time::timeout(timeout, rx)
            .await
            .map_err(|_| format!("LSP `{method}` timed out"))?
            .map_err(|_| format!("LSP `{method}` channel closed"))
    }
}

pub fn path_to_uri(path: &Path) -> String {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path));
    let raw = abs.to_string_lossy().replace('\\', "/");
    let stripped = raw.strip_prefix("//?/").unwrap_or(&raw);
    if stripped.starts_with('/') {
        format!("file://{stripped}")
    } else {
        format!("file:///{stripped}")
    }
}

fn uri_to_display(uri: &str) -> String {
    uri.strip_prefix("file:///")
        .or_else(|| uri.strip_prefix("file://"))
        .unwrap_or(uri)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_language_specs_by_extension() {
        assert_eq!(LspManager::spec_for_path(Path::new("main.rs")).map(|s| s.language), Some("rust"));
        assert_eq!(LspManager::spec_for_path(Path::new("app.tsx")).map(|s| s.language), Some("typescript"));
        assert_eq!(LspManager::spec_for_path(Path::new("script.py")).map(|s| s.language), Some("python"));
        assert_eq!(LspManager::spec_for_path(Path::new("srv.go")).map(|s| s.language), Some("go"));
        assert!(LspManager::spec_for_path(Path::new("notes.txt")).is_none());
    }
}
