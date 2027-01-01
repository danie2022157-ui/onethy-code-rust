pub mod automode;
pub mod daemon;
pub mod failover;
pub mod formatter;
pub mod git;
pub mod goal;
pub mod hooks_runtime;
pub mod integrations;
pub mod logging;
pub mod lsp;
pub mod oauth;
pub mod pty;
pub mod scheduler;
pub mod semantic;
pub mod shell_runner;
pub mod snapshots;
pub mod ssh;
pub mod v2_engine;
pub mod voice;
pub mod watcher;

use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use onethy_protocol::{
    AgentProfile, ContentPart, CreateAgentRequest, CreateSessionRequest, EffortLevel, HookConfig,
    CustomizationBundle, CustomizationError, CustomizationImportReport, CustomizationTemplate,
    HookEvent, HookTestResult, InstructionDoc, McpConnectionStatus, McpServerConfig,
    McpServerStatus, McpTransportConfig, MemoryDocument, MemorySummary, Message, MessageRole,
    OnethyConfig, PendingPermission, PermissionDecision, PromptRequest, ServerEvent, Session,
    SkillSummary, ToolDefinition,
};
use onethy_providers::{CompletionRequest, ConfiguredProvider, LlmProvider, ProviderError, StreamDelta};
use onethy_storage::{ConfigStore, CustomizationsStore, GlobalMemoryBank, OnethyStore, StorageError};
use onethy_tools::{ApprovalCallback, ToolContext, ToolError, ToolRegistry};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{broadcast, oneshot, Mutex};

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),
    #[error("provider error: {0}")]
    Provider(#[from] ProviderError),
    #[error("tool error: {0}")]
    Tool(#[from] ToolError),
    #[error("provider `{0}` is not configured")]
    UnknownProvider(String),
    #[error("session `{0}` not found")]
    SessionNotFound(String),
    #[error("permission `{0}` not found or already resolved")]
    PermissionNotFound(String),
    #[error("terminal `{0}` not found")]
    TerminalNotFound(String),
    #[error("mcp error: {0}")]
    Mcp(String),
}

pub type ProviderFactory = Arc<dyn Fn(&OnethyConfig, &str) -> Result<Arc<dyn LlmProvider>, EngineError> + Send + Sync>;

pub fn default_provider_factory(config: &OnethyConfig, provider_id: &str) -> Result<Arc<dyn LlmProvider>, EngineError> {
    let found = config
        .providers
        .iter()
        .find(|p| p.id == provider_id)
        .cloned()
        .ok_or_else(|| EngineError::UnknownProvider(provider_id.to_string()))?;
    Ok(Arc::new(ConfiguredProvider::new(found)))
}

#[derive(Clone)]
struct McpToolRecord {
    server: String,
    tool_name: String,
    definition: ToolDefinition,
}

pub struct McpManager {
    client: reqwest::Client,
    statuses: RwLock<BTreeMap<String, McpServerStatus>>,
    tools: RwLock<BTreeMap<String, McpToolRecord>>,
}

impl Default for McpManager {
    fn default() -> Self {
        Self::new()
    }
}

impl McpManager {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::new(),
            statuses: RwLock::new(BTreeMap::new()),
            tools: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn sync_config(&self, servers: &[McpServerConfig]) {
        let mut map = self.statuses.write().expect("mcp status lock");
        let existing = map.clone();
        map.clear();
        for srv in servers {
            let entry = existing
                .get(&srv.name)
                .filter(|prev| srv.enabled && prev.status != McpConnectionStatus::Disabled)
                .cloned()
                .unwrap_or_else(|| McpServerStatus {
                    name: srv.name.clone(),
                    enabled: srv.enabled,
                    status: if srv.enabled {
                        McpConnectionStatus::Configured
                    } else {
                        McpConnectionStatus::Disabled
                    },
                    tool_count: 0,
                    error: None,
                });
            map.insert(srv.name.clone(), entry);
        }
    }

    pub fn statuses(&self, servers: &[McpServerConfig]) -> Vec<McpServerStatus> {
        self.sync_config(servers);
        self.statuses.read().expect("mcp status lock").values().cloned().collect()
    }

    pub fn active_tool_definitions(&self) -> Vec<ToolDefinition> {
        self.tools
            .read()
            .expect("mcp tools lock")
            .values()
            .map(|r| r.definition.clone())
            .collect()
    }

    pub fn has_tool(&self, full_name: &str) -> bool {
        self.tools.read().expect("mcp tools lock").contains_key(full_name)
    }

    pub async fn connect(&self, srv: &McpServerConfig) -> Result<McpServerStatus, EngineError> {
        let discovered = match &srv.transport {
            McpTransportConfig::Stdio { command, args, env } => {
                Self::list_stdio_tools(command, args, env).await
            }
            McpTransportConfig::Http { url, headers } => {
                self.list_http_tools(url, headers).await
            }
        };

        match discovered {
            Ok(raw_tools) => {
                let mut tools_map = self.tools.write().expect("mcp tools lock");
                tools_map.retain(|_, v| v.server != srv.name);
                let mut count = 0usize;
                for raw in raw_tools {
                    let Some(tool_name) = raw.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let full_name = format!("mcp__{}__{}", srv.name, tool_name);
                    let description = raw
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("External MCP tool")
                        .to_string();
                    let schema = raw
                        .get("inputSchema")
                        .cloned()
                        .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                    tools_map.insert(
                        full_name.clone(),
                        McpToolRecord {
                            server: srv.name.clone(),
                            tool_name: tool_name.to_string(),
                            definition: ToolDefinition {
                                name: full_name,
                                description,
                                input_schema: schema,
                                requires_approval: true,
                            },
                        },
                    );
                    count += 1;
                }
                let status = McpServerStatus {
                    name: srv.name.clone(),
                    enabled: true,
                    status: McpConnectionStatus::Connected,
                    tool_count: count,
                    error: None,
                };
                self.statuses
                    .write()
                    .expect("mcp status lock")
                    .insert(srv.name.clone(), status.clone());
                Ok(status)
            }
            Err(err) => {
                let status = McpServerStatus {
                    name: srv.name.clone(),
                    enabled: srv.enabled,
                    status: McpConnectionStatus::Error,
                    tool_count: 0,
                    error: Some(err.to_string()),
                };
                self.statuses
                    .write()
                    .expect("mcp status lock")
                    .insert(srv.name.clone(), status);
                Err(err)
            }
        }
    }

    pub fn disconnect(&self, name: &str) {
        self.tools
            .write()
            .expect("mcp tools lock")
            .retain(|_, v| v.server != name);
        if let Some(entry) = self.statuses.write().expect("mcp status lock").get_mut(name) {
            entry.enabled = false;
            entry.status = McpConnectionStatus::Disabled;
            entry.tool_count = 0;
            entry.error = None;
        }
    }

    pub fn remove(&self, name: &str) {
        self.tools
            .write()
            .expect("mcp tools lock")
            .retain(|_, v| v.server != name);
        self.statuses
            .write()
            .expect("mcp status lock")
            .remove(name);
    }

    pub fn record_status(&self, status: McpServerStatus) {
        self.statuses
            .write()
            .expect("mcp status lock")
            .insert(status.name.clone(), status);
    }

    pub async fn list_resources(
        &self,
        servers: &[McpServerConfig],
    ) -> onethy_protocol::v2::McpResourceCatalog {
        let mut resources = Vec::new();
        let mut templates = Vec::new();
        for srv in servers {
            if !srv.enabled {
                continue;
            }
            let res = match &srv.transport {
                McpTransportConfig::Stdio { command, args, env } => {
                    Self::stdio_rpc(command, args, env, "resources/list", json!({})).await
                }
                McpTransportConfig::Http { url, headers } => {
                    self.http_rpc(url, headers, "resources/list", json!({})).await
                }
            };
            if let Ok(val) = res {
                if let Some(arr) = val.pointer("/result/resources").and_then(Value::as_array) {
                    for item in arr {
                        let mut entry = item.clone();
                        if let Some(obj) = entry.as_object_mut() {
                            obj.entry("server".to_string())
                                .or_insert_with(|| json!(srv.name));
                        }
                        resources.push(entry);
                    }
                }
            }
            let tmpl = match &srv.transport {
                McpTransportConfig::Stdio { command, args, env } => {
                    Self::stdio_rpc(command, args, env, "resources/templates/list", json!({})).await
                }
                McpTransportConfig::Http { url, headers } => {
                    self.http_rpc(url, headers, "resources/templates/list", json!({})).await
                }
            };
            if let Ok(val) = tmpl {
                if let Some(arr) = val
                    .pointer("/result/resourceTemplates")
                    .and_then(Value::as_array)
                {
                    for item in arr {
                        let mut entry = item.clone();
                        if let Some(obj) = entry.as_object_mut() {
                            obj.entry("server".to_string())
                                .or_insert_with(|| json!(srv.name));
                        }
                        templates.push(entry);
                    }
                }
            }
        }
        onethy_protocol::v2::McpResourceCatalog {
            resources,
            templates,
        }
    }

    pub async fn call_tool(
        &self,
        full_name: &str,
        args: Value,
        servers: &[McpServerConfig],
    ) -> Result<(String, bool), EngineError> {
        let record = self
            .tools
            .read()
            .expect("mcp tools lock")
            .get(full_name)
            .cloned()
            .ok_or_else(|| EngineError::Mcp(format!("unknown MCP tool `{full_name}`")))?;
        let srv = servers
            .iter()
            .find(|s| s.name == record.server)
            .ok_or_else(|| EngineError::Mcp(format!("MCP server `{}` not found", record.server)))?;

        match &srv.transport {
            McpTransportConfig::Stdio { command, args: cargs, env } => {
                Self::call_stdio_tool(command, cargs, env, &record.tool_name, args).await
            }
            McpTransportConfig::Http { url, headers } => {
                self.call_http_tool(url, headers, &record.tool_name, args).await
            }
        }
    }

    async fn list_stdio_tools(
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
    ) -> Result<Vec<Value>, EngineError> {
        let reply = Self::stdio_rpc(command, args, env, "tools/list", json!({})).await?;
        Ok(reply
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    async fn call_stdio_tool(
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        name: &str,
        arguments: Value,
    ) -> Result<(String, bool), EngineError> {
        let reply = Self::stdio_rpc(
            command,
            args,
            env,
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
        .await?;
        Ok(extract_mcp_call_output(&reply))
    }

    async fn stdio_rpc(
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        method: &str,
        params: Value,
    ) -> Result<Value, EngineError> {
        let mut cmd = Command::new(command);
        cmd.args(args)
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        let mut child = cmd.spawn().map_err(|e| EngineError::Mcp(e.to_string()))?;
        let mut stdin = child.stdin.take().ok_or_else(|| EngineError::Mcp("missing stdin".to_string()))?;
        let stdout = child.stdout.take().ok_or_else(|| EngineError::Mcp("missing stdout".to_string()))?;
        let mut lines = BufReader::new(stdout).lines();

        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "OnethyCode", "version": env!("CARGO_PKG_VERSION") }
            }
        });
        stdin
            .write_all(format!("{init}\n").as_bytes())
            .await
            .map_err(|e| EngineError::Mcp(e.to_string()))?;
        let _ = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
            .await
            .map_err(|_| EngineError::Mcp("MCP initialize timeout".to_string()))?;

        let notif = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        stdin
            .write_all(format!("{notif}\n").as_bytes())
            .await
            .map_err(|e| EngineError::Mcp(e.to_string()))?;

        let req = json!({ "jsonrpc": "2.0", "id": 2, "method": method, "params": params });
        stdin
            .write_all(format!("{req}\n").as_bytes())
            .await
            .map_err(|e| EngineError::Mcp(e.to_string()))?;

        let response = tokio::time::timeout(Duration::from_secs(15), lines.next_line())
            .await
            .map_err(|_| EngineError::Mcp("MCP request timeout".to_string()))?
            .map_err(|e| EngineError::Mcp(e.to_string()))?
            .ok_or_else(|| EngineError::Mcp("MCP closed before responding".to_string()))?;
        let _ = child.kill().await;

        serde_json::from_str(&response).map_err(|e| EngineError::Mcp(e.to_string()))
    }

    async fn list_http_tools(
        &self,
        url: &str,
        headers: &BTreeMap<String, String>,
    ) -> Result<Vec<Value>, EngineError> {
        let mut builder = self.client.post(url).json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list",
            "params": {}
        }));
        for (k, v) in headers {
            builder = builder.header(k, v);
        }
        let val: Value = builder
            .send()
            .await
            .map_err(|e| EngineError::Mcp(e.to_string()))?
            .json()
            .await
            .map_err(|e| EngineError::Mcp(e.to_string()))?;
        Ok(val
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    async fn call_http_tool(
        &self,
        url: &str,
        headers: &BTreeMap<String, String>,
        name: &str,
        arguments: Value,
    ) -> Result<(String, bool), EngineError> {
        let mut builder = self.client.post(url).json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }));
        for (k, v) in headers {
            builder = builder.header(k, v);
        }
        let val: Value = builder
            .send()
            .await
            .map_err(|e| EngineError::Mcp(e.to_string()))?
            .json()
            .await
            .map_err(|e| EngineError::Mcp(e.to_string()))?;
        Ok(extract_mcp_call_output(&val))
    }

    async fn http_rpc(
        &self,
        url: &str,
        headers: &BTreeMap<String, String>,
        method: &str,
        params: Value,
    ) -> Result<Value, EngineError> {
        let mut builder = self.client.post(url).json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params
        }));
        for (k, v) in headers {
            builder = builder.header(k, v);
        }
        builder
            .send()
            .await
            .map_err(|e| EngineError::Mcp(e.to_string()))?
            .json()
            .await
            .map_err(|e| EngineError::Mcp(e.to_string()))
    }
}

fn extract_mcp_call_output(val: &Value) -> (String, bool) {
    if let Some(err) = val.get("error") {
        return (err.to_string(), true);
    }
    let result = val.get("result").cloned().unwrap_or(Value::Null);
    let is_error = result.get("isError").and_then(Value::as_bool).unwrap_or(false);
    let text = result
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| serde_json::to_string_pretty(&result).unwrap_or_default());
    (text, is_error)
}

pub struct PermissionBroker {
    pending: RwLock<BTreeMap<String, PendingPermission>>,
    waiters: Mutex<BTreeMap<String, oneshot::Sender<PermissionDecision>>>,
    events: broadcast::Sender<ServerEvent>,
}

impl PermissionBroker {
    pub fn new(events: broadcast::Sender<ServerEvent>) -> Self {
        Self {
            pending: RwLock::new(BTreeMap::new()),
            waiters: Mutex::new(BTreeMap::new()),
            events,
        }
    }

    pub fn list_pending(&self) -> Vec<PendingPermission> {
        self.pending.read().expect("pending lock").values().cloned().collect()
    }

    pub async fn request(&self, session_id: &str, tool: String, args: Value) -> PermissionDecision {
        let id = format!("perm_{}", uuid::Uuid::new_v4().simple());
        let perm = PendingPermission {
            id: id.clone(),
            session_id: session_id.to_string(),
            tool,
            args,
            created_at: Utc::now(),
        };
        let (tx, rx) = oneshot::channel();
        self.pending.write().expect("pending lock").insert(id.clone(), perm.clone());
        self.waiters.lock().await.insert(id.clone(), tx);
        let _ = self.events.send(ServerEvent::PermissionRequested { permission: perm });

        match tokio::time::timeout(Duration::from_secs(300), rx).await {
            Ok(Ok(decision)) => decision,
            _ => {
                self.pending.write().expect("pending lock").remove(&id);
                self.waiters.lock().await.remove(&id);
                PermissionDecision::Deny
            }
        }
    }

    pub async fn resolve(&self, id: &str, decision: PermissionDecision) -> Result<PendingPermission, EngineError> {
        let removed = self
            .pending
            .write()
            .expect("pending lock")
            .remove(id)
            .ok_or_else(|| EngineError::PermissionNotFound(id.to_string()))?;
        if let Some(tx) = self.waiters.lock().await.remove(id) {
            let _ = tx.send(decision);
        }
        let _ = self.events.send(ServerEvent::PermissionResolved {
            id: removed.id.clone(),
            session_id: removed.session_id.clone(),
            decision,
        });
        Ok(removed)
    }
}

struct ManagedTerminal {
    id: String,
    cwd: String,
    shell: String,
    created_at: DateTime<Utc>,
    running: Arc<AtomicBool>,
    stdin: Arc<Mutex<ChildStdin>>,
    child: Arc<Mutex<Child>>,
    output: broadcast::Sender<String>,
    backlog: Arc<RwLock<String>>,
}

pub struct TerminalHub {
    terminals: RwLock<BTreeMap<String, Arc<ManagedTerminal>>>,
}

impl Default for TerminalHub {
    fn default() -> Self {
        Self::new()
    }
}

impl TerminalHub {
    pub fn new() -> Self {
        Self {
            terminals: RwLock::new(BTreeMap::new()),
        }
    }

    pub fn spawn(&self, cwd: &Path) -> Result<TerminalInfoSnapshot, EngineError> {
        let shell = if cfg!(windows) {
            "powershell.exe".to_string()
        } else {
            std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string())
        };
        let mut cmd = Command::new(&shell);
        if cfg!(windows) {
            cmd.args(["-NoLogo", "-NoProfile", "-NoExit", "-Command", "-"]);
        }
        cmd.current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);

        let mut child = cmd.spawn().map_err(|e| EngineError::Mcp(format!("terminal spawn failed: {e}")))?;
        let stdin = child.stdin.take().ok_or_else(|| EngineError::Mcp("missing stdin".to_string()))?;
        let stdout = child.stdout.take().ok_or_else(|| EngineError::Mcp("missing stdout".to_string()))?;
        let stderr = child.stderr.take().ok_or_else(|| EngineError::Mcp("missing stderr".to_string()))?;

        let id = format!("term_{}", uuid::Uuid::new_v4().simple());
        let (tx, _) = broadcast::channel(256);
        let backlog = Arc::new(RwLock::new(String::new()));
        let running = Arc::new(AtomicBool::new(true));

        let term = Arc::new(ManagedTerminal {
            id: id.clone(),
            cwd: cwd.display().to_string(),
            shell: shell.clone(),
            created_at: Utc::now(),
            running: Arc::clone(&running),
            stdin: Arc::new(Mutex::new(stdin)),
            child: Arc::new(Mutex::new(child)),
            output: tx.clone(),
            backlog: Arc::clone(&backlog),
        });

        let pump = |reader: tokio::process::ChildStdout, tx: broadcast::Sender<String>, backlog: Arc<RwLock<String>>| {
            tokio::spawn(async move {
                let mut lines = BufReader::new(reader).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let chunk = format!("{line}\n");
                    if let Ok(mut buf) = backlog.write() {
                        buf.push_str(&chunk);
                        if buf.len() > 32_000 {
                            let trim = buf.len() - 16_000;
                            buf.drain(..trim);
                        }
                    }
                    let _ = tx.send(chunk);
                }
            });
        };
        pump(stdout, tx.clone(), Arc::clone(&backlog));

        let tx_err = tx;
        let backlog_err = backlog;
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let chunk = format!("{line}\n");
                if let Ok(mut buf) = backlog_err.write() {
                    buf.push_str(&chunk);
                }
                let _ = tx_err.send(chunk);
            }
        });

        let child_wait = Arc::clone(&term.child);
        let run_flag = running;
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let mut guard = child_wait.lock().await;
                if matches!(guard.try_wait(), Ok(Some(_))) {
                    run_flag.store(false, Ordering::Relaxed);
                    break;
                }
            }
        });

        let info = TerminalInfoSnapshot {
            info: onethy_protocol::TerminalInfo {
                id: id.clone(),
                cwd: term.cwd.clone(),
                shell: term.shell.clone(),
                running: true,
                created_at: term.created_at,
            },
        };
        self.terminals.write().expect("terminals lock").insert(id, term);
        Ok(info)
    }

    pub fn list(&self) -> Vec<onethy_protocol::TerminalInfo> {
        self.terminals
            .read()
            .expect("terminals lock")
            .values()
            .map(|t| onethy_protocol::TerminalInfo {
                id: t.id.clone(),
                cwd: t.cwd.clone(),
                shell: t.shell.clone(),
                running: t.running.load(Ordering::Relaxed),
                created_at: t.created_at,
            })
            .collect()
    }

    pub async fn write(&self, id: &str, data: &str) -> Result<(), EngineError> {
        let term = self
            .terminals
            .read()
            .expect("terminals lock")
            .get(id)
            .cloned()
            .ok_or_else(|| EngineError::TerminalNotFound(id.to_string()))?;
        let mut stdin = term.stdin.lock().await;
        stdin
            .write_all(data.as_bytes())
            .await
            .map_err(|e| EngineError::Mcp(e.to_string()))?;
        let _ = stdin.flush().await;
        Ok(())
    }

    pub fn subscribe(&self, id: &str) -> Result<(String, broadcast::Receiver<String>), EngineError> {
        let term = self
            .terminals
            .read()
            .expect("terminals lock")
            .get(id)
            .cloned()
            .ok_or_else(|| EngineError::TerminalNotFound(id.to_string()))?;
        let history = term.backlog.read().expect("backlog").clone();
        Ok((history, term.output.subscribe()))
    }

    pub async fn close(&self, id: &str) -> Result<(), EngineError> {
        let term = self
            .terminals
            .write()
            .expect("terminals lock")
            .remove(id)
            .ok_or_else(|| EngineError::TerminalNotFound(id.to_string()))?;
        term.running.store(false, Ordering::Relaxed);
        let mut child = term.child.lock().await;
        let _ = child.kill().await;
        Ok(())
    }
}

pub struct TerminalInfoSnapshot {
    pub info: onethy_protocol::TerminalInfo,
}

pub async fn run_hook_command(command: &str, cwd: &Path, payload: Value) -> HookTestResult {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoProfile", "-Command", command]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-lc", command]);
        c
    };
    cmd.current_dir(cwd)
        .env("ONETHY_HOOK_PAYLOAD", payload.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let Ok(mut child) = cmd.spawn() else {
        return HookTestResult {
            stdout: String::new(),
            stderr: "Failed to spawn hook process".to_string(),
            exit_code: -1,
            success: false,
        };
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(payload.to_string().as_bytes()).await;
    }

    match tokio::time::timeout(Duration::from_secs(20), child.wait_with_output()).await {
        Ok(Ok(out)) => HookTestResult {
            stdout: String::from_utf8_lossy(&out.stdout).to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).to_string(),
            exit_code: out.status.code().unwrap_or(-1),
            success: out.status.success(),
        },
        Ok(Err(err)) => HookTestResult {
            stdout: String::new(),
            stderr: err.to_string(),
            exit_code: -1,
            success: false,
        },
        Err(_) => HookTestResult {
            stdout: String::new(),
            stderr: "Hook command timed out".to_string(),
            exit_code: -1,
            success: false,
        },
    }
}


pub struct OnethyEngine {
    pub store: Arc<OnethyStore>,
    memory_bank: Arc<GlobalMemoryBank>,
    config_store: Arc<ConfigStore>,
    customizations: Arc<CustomizationsStore>,
    mcp: Arc<McpManager>,
    permissions: Arc<PermissionBroker>,
    terminals: Arc<TerminalHub>,
    config: Arc<RwLock<OnethyConfig>>,
    tools: Arc<ToolRegistry>,
    provider_factory: ProviderFactory,
    events: broadcast::Sender<ServerEvent>,
    pub lsp: Arc<lsp::LspManager>,
    pub failover: Arc<failover::FailoverManager>,
    pub goals: Arc<goal::GoalManager>,
    pub semantic: Arc<semantic::SemanticIndex>,
    pub pairing: Arc<integrations::PairingManager>,
    pub shares: Arc<integrations::ShareStore>,
    pub browser: Arc<onethy_browser::BrowserRuntime>,
    pub v2: v2_engine::V2Runtime,
}

impl OnethyEngine {
    pub fn open_default() -> Result<Arc<Self>, EngineError> {
        let store = Arc::new(OnethyStore::open_default()?);
        if store
            .get_setting("legacy_sqlite_imported_v1")
            .ok()
            .flatten()
            .is_none()
        {
            if let Some(legacy_db) = onethy_storage::legacy_import::default_legacy_db_path() {
                if onethy_storage::legacy_import::import_from_sqlite(&store, &legacy_db).is_ok() {
                    let _ = store.put_setting("legacy_sqlite_imported_v1", "1");
                }
            }
        }
        let memory_bank = Arc::new(GlobalMemoryBank::open_default()?);
        let config_store = Arc::new(ConfigStore::open_default());
        let customizations = Arc::new(CustomizationsStore::open_default());
        Self::with_dependencies(
            store,
            memory_bank,
            config_store,
            customizations,
            Arc::new(default_provider_factory),
        )
    }

    pub fn with_dependencies(
        store: Arc<OnethyStore>,
        memory_bank: Arc<GlobalMemoryBank>,
        config_store: Arc<ConfigStore>,
        customizations: Arc<CustomizationsStore>,
        provider_factory: ProviderFactory,
    ) -> Result<Arc<Self>, EngineError> {
        let config = config_store.load_or_default()?;
        let (events, _) = broadcast::channel(512);
        let mcp = Arc::new(McpManager::new());
        mcp.sync_config(&config.mcp_servers);
        let data_dir = store
            .path()
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| {
                dirs::data_local_dir()
                    .unwrap_or_else(std::env::temp_dir)
                    .join("onethycode")
            });
        let engine = Arc::new(Self {
            store,
            memory_bank,
            config_store,
            customizations,
            mcp,
            permissions: Arc::new(PermissionBroker::new(events.clone())),
            terminals: Arc::new(TerminalHub::new()),
            config: Arc::new(RwLock::new(config)),
            tools: Arc::new(ToolRegistry::new()),
            provider_factory,
            events,
            lsp: Arc::new(lsp::LspManager::new()),
            failover: Arc::new(failover::FailoverManager::load(&data_dir)),
            goals: Arc::new(goal::GoalManager::load(&data_dir)),
            semantic: Arc::new(semantic::SemanticIndex::load(&data_dir)),
            pairing: Arc::new(integrations::PairingManager::new()),
            shares: Arc::new(integrations::ShareStore::load(&data_dir)),
            browser: onethy_browser::BrowserRuntime::new(&data_dir),
            v2: v2_engine::V2Runtime::new(),
        });
        engine.apply_stored_custom_providers();
        engine.sync_copilot_models_background();
        Ok(engine)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.events.subscribe()
    }

    pub fn config(&self) -> OnethyConfig {
        self.config.read().expect("config lock").clone()
    }

    pub fn update_config(&self, next: OnethyConfig) -> Result<OnethyConfig, EngineError> {
        self.config_store.save(&next)?;
        self.mcp.sync_config(&next.mcp_servers);
        *self.config.write().expect("config write lock") = next.clone();
        Ok(next)
    }


    pub fn browser(&self) -> Arc<onethy_browser::BrowserRuntime> {
        Arc::clone(&self.browser)
    }

    pub fn browser_status(&self) -> serde_json::Value {
        serde_json::to_value(self.browser.status()).unwrap_or_else(|_| serde_json::json!({}))
    }

    pub fn permissions(&self) -> Arc<PermissionBroker> {
        Arc::clone(&self.permissions)
    }

    pub fn terminals(&self) -> Arc<TerminalHub> {
        Arc::clone(&self.terminals)
    }

    pub fn tool_definitions(&self) -> Vec<ToolDefinition> {
        let mut defs = self.tools.definitions();
        defs.extend(self.mcp.active_tool_definitions());
        defs
    }

    pub fn list_agents(&self) -> Result<Vec<AgentProfile>, EngineError> {
        Ok(self.customizations.list_agents()?)
    }

    pub fn save_agent(&self, req: &CreateAgentRequest) -> Result<AgentProfile, EngineError> {
        Ok(self.customizations.save_agent(req)?)
    }

    pub fn delete_agent(&self, id: &str) -> Result<bool, EngineError> {
        Ok(self.customizations.delete_agent(id)?)
    }

    pub fn list_skills(&self, workspace_dir: Option<&Path>) -> Result<Vec<SkillSummary>, EngineError> {
        Ok(self.customizations.list_skills(workspace_dir)?)
    }

    pub fn list_instructions(&self, workspace_dir: Option<&Path>) -> Result<Vec<InstructionDoc>, EngineError> {
        Ok(self.customizations.list_instructions(workspace_dir)?)
    }

    pub fn list_hooks(&self) -> Vec<HookConfig> {
        self.config().hooks
    }

    pub async fn test_hook(&self, command: &str, directory: Option<&Path>) -> HookTestResult {
        let cwd = directory
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        run_hook_command(command, &cwd, json!({ "event": "test", "source": "onethy-rust" })).await
    }

    /// Run a hook already configured by the user, by name, with a sample
    /// payload. Returns stdout/stderr/exit code for the UI.
    pub async fn test_hook_by_name(
        &self,
        name: &str,
        directory: Option<&Path>,
    ) -> Result<HookTestResult, EngineError> {
        let hook = self
            .config()
            .hooks
            .into_iter()
            .find(|h| h.name == name)
            .ok_or_else(|| EngineError::Mcp(format!("hook `{name}` nao configurado")))?;
        let cwd = directory
            .map(PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        Ok(run_hook_command(
            &hook.command,
            &cwd,
            json!({ "event": "test", "source": "onethy-rust", "hook": hook.name }),
        )
        .await)
    }

    pub fn list_agents_in(&self, workspace_dir: Option<&Path>) -> Vec<AgentProfile> {
        self.customizations.list_agents_with_errors(workspace_dir).0
    }

    pub fn customization_errors(&self, workspace_dir: Option<&Path>) -> Vec<CustomizationError> {
        self.customizations.customization_errors(workspace_dir)
    }

    pub fn list_templates(&self) -> Vec<CustomizationTemplate> {
        self.customizations.list_templates()
    }

    pub fn install_template(&self, id: &str, overwrite: bool) -> Result<PathBuf, EngineError> {
        Ok(self.customizations.install_template(id, overwrite)?)
    }

    /// Export customizations without secrets (no provider keys; hook
    /// commands redacted by the store).
    pub fn export_customizations(&self) -> CustomizationBundle {
        self.customizations.export_bundle(&self.config().hooks)
    }

    pub fn import_customizations(
        &self,
        bundle: &CustomizationBundle,
        overwrite: bool,
    ) -> Result<CustomizationImportReport, EngineError> {
        let (mut report, hooks) = self.customizations.import_bundle(bundle, overwrite);
        if !hooks.is_empty() {
            let mut cfg = self.config();
            for hook in hooks {
                // Never import a redacted command over a real one.
                if hook.command.contains("REDACTED") {
                    report.skipped.push(format!("hook:{}", hook.name));
                    continue;
                }
                cfg.hooks.retain(|h| h.name != hook.name);
                cfg.hooks.push(hook);
                report.hooks += 1;
            }
            self.update_config(cfg)?;
        }
        Ok(report)
    }

    /// Section with the full content of skills matching the user prompt
    /// (top 3, capped), or empty when nothing matches.
    pub fn matched_skills_section(&self, workspace_dir: &Path, user_prompt: &str) -> String {
        let skills = self.customizations.list_skills(Some(workspace_dir)).unwrap_or_default();
        let matched = onethy_storage::match_skills_for_prompt(user_prompt, &skills);
        if matched.is_empty() {
            return String::new();
        }
        let mut out = String::from(
            "# Skills carregadas automaticamente (combinam com a tarefa)\n\
             Siga estas skills neste turno:\n",
        );
        for (skill, terms) in matched.into_iter().take(3) {
            if let Some(content) =
                CustomizationsStore::load_skill_content(&skill, 6_000)
            {
                out.push_str(&format!(
                    "\n## Skill: {} ({}) — combinou por: {}\n{content}\n",
                    skill.name,
                    skill.source,
                    terms.join(", ")
                ));
            }
        }
        out
    }

    pub fn memory_list(&self) -> Result<Vec<MemorySummary>, EngineError> {
        Ok(self.memory_bank.list()?)
    }

    pub fn memory_read(&self, name: &str) -> Result<Option<MemoryDocument>, EngineError> {
        Ok(self.memory_bank.read(name)?)
    }

    pub fn memory_write(&self, name: &str, content: &str) -> Result<MemoryDocument, EngineError> {
        Ok(self.memory_bank.write(name, content)?)
    }

    pub fn memory_delete(&self, name: &str) -> Result<bool, EngineError> {
        Ok(self.memory_bank.delete(name)?)
    }

    pub fn store_path(&self) -> &Path {
        self.store.path()
    }

    pub fn config_path(&self) -> &Path {
        self.config_store.path()
    }

    pub fn memory_dir(&self) -> &Path {
        self.memory_bank.dir()
    }

    pub fn mcp_statuses(&self) -> Vec<McpServerStatus> {
        self.mcp.statuses(&self.config().mcp_servers)
    }

    pub async fn connect_mcp(&self, name: &str) -> Result<McpServerStatus, EngineError> {
        let srv = self
            .config()
            .mcp_servers
            .into_iter()
            .find(|s| s.name == name)
            .ok_or_else(|| EngineError::Mcp(format!("MCP server `{name}` not configured")))?;
        match tokio::time::timeout(Duration::from_secs(10), self.mcp.connect(&srv)).await {
            Ok(result) => result,
            Err(_) => {
                let status = McpServerStatus {
                    name: srv.name.clone(),
                    enabled: srv.enabled,
                    status: McpConnectionStatus::Error,
                    tool_count: 0,
                    error: Some("timeout de 10s ao testar/conectar MCP".to_string()),
                };
                self.mcp.record_status(status.clone());
                Err(EngineError::Mcp(status.error.clone().unwrap_or_default()))
            }
        }
    }

    /// Test one MCP server: connect with a short timeout and report the
    /// resulting status (connected + tool count, or the error) instead of
    /// failing the request.
    pub async fn test_mcp(&self, name: &str) -> McpServerStatus {
        match self.connect_mcp(name).await {
            Ok(status) => status,
            Err(err) => self
                .mcp_statuses()
                .into_iter()
                .find(|s| s.name == name)
                .unwrap_or(McpServerStatus {
                    name: name.to_string(),
                    enabled: false,
                    status: McpConnectionStatus::Error,
                    tool_count: 0,
                    error: Some(err.to_string()),
                }),
        }
    }

    pub fn disconnect_mcp(&self, name: &str) {
        self.mcp.disconnect(name);
    }

    pub fn create_session(&self, req: CreateSessionRequest) -> Result<Session, EngineError> {
        let cfg = self.config();
        let now = Utc::now();
        let directory = req.directory.unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| ".".to_string())
        });
        let session = Session {
            id: format!("ses_{}", uuid::Uuid::new_v4().simple()),
            title: req.title.unwrap_or_else(|| "Nova Sessao".to_string()),
            directory,
            provider_id: req.provider_id.unwrap_or(cfg.default_provider),
            model: req.model.unwrap_or(cfg.default_model),
            permission_mode: req.permission_mode.unwrap_or(cfg.permission_mode),
            agent_id: Some(req.agent_id.unwrap_or_else(|| "omni".to_string())),
            effort: Some(req.effort.unwrap_or(EffortLevel::Medium)),
            created_at: now,
            updated_at: now,
        };
        self.store.create_session(&session)?;
        let _ = self.events.send(ServerEvent::SessionCreated {
            session: session.clone(),
        });
        Ok(session)
    }

    pub fn list_sessions(&self) -> Result<Vec<Session>, EngineError> {
        Ok(self.store.list_sessions()?)
    }

    pub fn get_session(&self, id: &str) -> Result<Option<Session>, EngineError> {
        Ok(self.store.get_session(id)?)
    }

    pub fn delete_session(&self, id: &str) -> Result<bool, EngineError> {
        let deleted = self.store.delete_session(id)?;
        if deleted {
            let _ = self.events.send(ServerEvent::SessionDeleted {
                session_id: id.to_string(),
            });
        }
        Ok(deleted)
    }

    pub fn list_messages(&self, session_id: &str) -> Result<Vec<Message>, EngineError> {
        if self.store.get_session(session_id)?.is_none() {
            return Err(EngineError::SessionNotFound(session_id.to_string()));
        }
        Ok(self.store.list_messages(session_id)?)
    }

    pub fn assemble_system_prompt(
        &self,
        workspace_dir: &Path,
        agent: &AgentProfile,
        effort: EffortLevel,
    ) -> String {
        self.assemble_system_prompt_for(workspace_dir, agent, effort, "")
    }

    pub fn assemble_system_prompt_for(
        &self,
        workspace_dir: &Path,
        agent: &AgentProfile,
        effort: EffortLevel,
        user_prompt: &str,
    ) -> String {
        let mut sections = vec![
            agent.system_prompt.clone(),
            format!(
                "Workspace: {}\nAgent: {} ({})\nReasoning effort: {:?}",
                workspace_dir.display(),
                agent.name,
                agent.id,
                effort
            ),
        ];

        if let Ok(instructions) = self.customizations.list_instructions(Some(workspace_dir)) {
            if !instructions.is_empty() {
                let combined = instructions
                    .into_iter()
                    .map(|doc| format!("## {} ({})\n{}", doc.name, doc.scope, doc.content))
                    .collect::<Vec<_>>()
                    .join("\n\n");
                sections.push(format!("# Project & Global Instructions\n{combined}"));
            }
        }

        if let Ok(skills) = self.customizations.list_skills(Some(workspace_dir)) {
            if !skills.is_empty() {
                let summary = skills
                    .into_iter()
                    .map(|s| format!("- {}: {} ({})", s.name, s.description, s.path))
                    .collect::<Vec<_>>()
                    .join("\n");
                sections.push(format!("# Available Skills\n{summary}"));
            }
        }

        let matched = self.matched_skills_section(workspace_dir, user_prompt);
        if !matched.is_empty() {
            sections.push(matched);
        }

        sections.join("\n\n")
    }

    async fn dispatch_hooks(&self, event: HookEvent, cwd: &Path, payload: Value) {
        let hooks: Vec<HookConfig> = self
            .config()
            .hooks
            .into_iter()
            .filter(|h| h.enabled && h.event == event)
            .collect();
        for hook in hooks {
            let _ = run_hook_command(&hook.command, cwd, payload.clone()).await;
        }
    }

    pub async fn run_prompt(
        &self,
        session_id: &str,
        req: PromptRequest,
        approval: Option<ApprovalCallback>,
    ) -> Result<Vec<Message>, EngineError> {
        let mut session = self
            .store
            .get_session(session_id)?
            .ok_or_else(|| EngineError::SessionNotFound(session_id.to_string()))?;

        let provider_id = req.provider_id.unwrap_or_else(|| session.provider_id.clone());
        let model = req.model.unwrap_or_else(|| session.model.clone());
        let permission_mode = req.permission_mode.unwrap_or(session.permission_mode);
        let agent_id = req
            .agent_id
            .or_else(|| session.agent_id.clone())
            .unwrap_or_else(|| "omni".to_string());
        let effort = req
            .effort
            .or(session.effort)
            .unwrap_or(EffortLevel::Medium);

        let workspace_for_agent = PathBuf::from(&session.directory);
        let agent = self
            .customizations
            .list_agents_with_errors(Some(&workspace_for_agent))
            .0
            .into_iter()
            .find(|a| a.id == agent_id)
            .unwrap_or_else(|| CustomizationsStore::builtin_agents().remove(0));

        if session.title == "Nova Sessao" {
            let preview: String = req.prompt.trim().chars().take(48).collect();
            if !preview.is_empty() {
                session = self.store.update_session_title(session_id, preview)?;
            }
        }

        let user_prompt_text = req.prompt.clone();
        let user_msg = Message {
            id: format!("msg_{}", uuid::Uuid::new_v4().simple()),
            session_id: session_id.to_string(),
            role: MessageRole::User,
            parts: vec![ContentPart::Text { text: req.prompt }],
            created_at: Utc::now(),
        };
        self.store.append_message(&user_msg)?;
        let _ = self.events.send(ServerEvent::MessageAppended {
            message: user_msg.clone(),
        });

        let cfg = self.config();
        let provider = (self.provider_factory)(&cfg, &provider_id)?;
        let workspace_dir = PathBuf::from(&session.directory);
        let always_allowed = Arc::new(RwLock::new(
            cfg.always_allowed_tools.iter().cloned().collect::<BTreeSet<String>>(),
        ));

        let permissions = Arc::clone(&self.permissions);
        let sid = session_id.to_string();
        let config_store = Arc::clone(&self.config_store);
        let config_lock = Arc::clone(&self.config);
        let broker_approval: ApprovalCallback = approval.unwrap_or_else(|| {
            Arc::new(move |tool_name, tool_args| {
                let perms = Arc::clone(&permissions);
                let sid = sid.clone();
                let cfg_store = Arc::clone(&config_store);
                let cfg_lock = Arc::clone(&config_lock);
                Box::pin(async move {
                    let decision = perms.request(&sid, tool_name.clone(), tool_args).await;
                    if decision == PermissionDecision::AllowAlways {
                        if let Ok(mut guard) = cfg_lock.write() {
                            if !guard.always_allowed_tools.contains(&tool_name) {
                                guard.always_allowed_tools.push(tool_name);
                                let _ = cfg_store.save(&guard);
                            }
                        }
                    }
                    decision
                })
            })
        });

        let tool_ctx = ToolContext {
            workspace_dir: workspace_dir.clone(),
            permission_mode,
            memory_bank: Arc::clone(&self.memory_bank),
            always_allowed,
            approval: Some(broker_approval),
            session_id: Some(session_id.to_string()),
            active_model: None,
            bridge: None,
            browser: Some(Arc::clone(&self.browser)),
        };

        let mut available_tools = self.tools.definitions_filtered(agent.allowed_tools.as_deref());
        available_tools.extend(self.mcp.active_tool_definitions());
        let system_prompt = self.assemble_system_prompt_for(&workspace_dir, &agent, effort, &user_prompt_text);

        let mut appended = vec![user_msg];
        let mut steps = 0usize;
        let max_steps = cfg.max_steps.max(1);

        while steps < max_steps {
            steps += 1;
            let history = self.store.list_messages(session_id)?;
            let completion_req = CompletionRequest {
                model: model.clone(),
                system_prompt: system_prompt.clone(),
                messages: history,
                tools: available_tools.clone(),
                reasoning_effort: Some(
                    match effort {
                        EffortLevel::Low => "low",
                        EffortLevel::Medium => "medium",
                        EffortLevel::High => "high",
                        EffortLevel::Max => "max",
                    }
                    .to_string(),
                ),
                supports_reasoning: true,
            };

            let mut stream = provider.stream_completion(completion_req).await?;
            let assistant_msg_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
            let mut text_buf = String::new();
            let mut reasoning_buf = String::new();
            let mut tool_calls: Vec<(String, String, Value)> = Vec::new();

            while let Some(item) = stream.next().await {
                match item {
                    Ok(StreamDelta::TextDelta(delta)) => {
                        text_buf.push_str(&delta);
                        let _ = self.events.send(ServerEvent::TextDelta {
                            session_id: session_id.to_string(),
                            message_id: assistant_msg_id.clone(),
                            delta,
                        });
                    }
                    Ok(StreamDelta::ReasoningDelta(delta)) => {
                        reasoning_buf.push_str(&delta);
                        let _ = self.events.send(ServerEvent::ReasoningDelta {
                            session_id: session_id.to_string(),
                            message_id: assistant_msg_id.clone(),
                            delta,
                        });
                    }
                    Ok(StreamDelta::ToolCall {
                        call_id,
                        name,
                        arguments,
                    }) => {
                        tool_calls.push((call_id, name, arguments));
                    }
                    Ok(StreamDelta::Usage { .. }) | Ok(StreamDelta::Done) => {}
                    Err(err) => {
                        let _ = self.events.send(ServerEvent::RunError {
                            session_id: session_id.to_string(),
                            error: err.to_string(),
                        });
                        return Err(EngineError::Provider(err));
                    }
                }
            }

            let mut assistant_parts = Vec::new();
            if !reasoning_buf.is_empty() {
                assistant_parts.push(ContentPart::Reasoning { text: reasoning_buf });
            }
            if !text_buf.is_empty() {
                assistant_parts.push(ContentPart::Text { text: text_buf });
            }
            for (call_id, name, input) in &tool_calls {
                assistant_parts.push(ContentPart::ToolUse {
                    call_id: call_id.clone(),
                    name: name.clone(),
                    input: input.clone(),
                });
            }

            let assistant_msg = Message {
                id: assistant_msg_id,
                session_id: session_id.to_string(),
                role: MessageRole::Assistant,
                parts: assistant_parts,
                created_at: Utc::now(),
            };
            self.store.append_message(&assistant_msg)?;
            let _ = self.events.send(ServerEvent::MessageAppended {
                message: assistant_msg.clone(),
            });
            appended.push(assistant_msg);

            if tool_calls.is_empty() {
                break;
            }

            let mut tool_results = Vec::new();
            for (call_id, name, arguments) in tool_calls {
                let _ = self.events.send(ServerEvent::ToolStarted {
                    session_id: session_id.to_string(),
                    call_id: call_id.clone(),
                    tool: name.clone(),
                });
                self.dispatch_hooks(
                    HookEvent::PreToolUse,
                    &workspace_dir,
                    json!({ "tool": name, "args": arguments }),
                )
                .await;

                let (output, is_error) = if self.mcp.has_tool(&name) {
                    match self.mcp.call_tool(&name, arguments, &self.config().mcp_servers).await {
                        Ok(res) => res,
                        Err(err) => (err.to_string(), true),
                    }
                } else {
                    match self.tools.call(&name, arguments, &tool_ctx).await {
                        Ok(res) => (res.output, res.is_error),
                        Err(err) => (err.to_string(), true),
                    }
                };

                self.dispatch_hooks(
                    HookEvent::PostToolUse,
                    &workspace_dir,
                    json!({ "tool": name, "is_error": is_error }),
                )
                .await;
                let _ = self.events.send(ServerEvent::ToolCompleted {
                    session_id: session_id.to_string(),
                    call_id: call_id.clone(),
                    tool: name.clone(),
                    is_error,
                });

                tool_results.push(ContentPart::ToolResult {
                    call_id,
                    name,
                    output,
                    is_error,
                });
            }

            let tool_msg = Message {
                id: format!("msg_{}", uuid::Uuid::new_v4().simple()),
                session_id: session_id.to_string(),
                role: MessageRole::Tool,
                parts: tool_results,
                created_at: Utc::now(),
            };
            self.store.append_message(&tool_msg)?;
            let _ = self.events.send(ServerEvent::MessageAppended {
                message: tool_msg.clone(),
            });
            appended.push(tool_msg);
        }

        self.dispatch_hooks(
            HookEvent::RunFinished,
            &workspace_dir,
            json!({ "session_id": session_id, "steps": steps }),
        )
        .await;
        let _ = self.events.send(ServerEvent::RunFinished {
            session_id: session_id.to_string(),
            steps,
        });

        Ok(appended)
    }
}

pub fn summarize_assistant_text(messages: &[Message]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for msg in messages {
        if msg.role != MessageRole::Assistant {
            continue;
        }
        let text = msg
            .parts
            .iter()
            .filter_map(|part| match part {
                ContentPart::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("");
        if !text.is_empty() {
            map.insert(msg.id.clone(), text);
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use futures_util::stream::{self, BoxStream};
    use onethy_protocol::PermissionMode;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct StubProvider {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl LlmProvider for StubProvider {
        fn id(&self) -> &str {
            "stub"
        }

        async fn stream_completion(
            &self,
            _request: CompletionRequest,
        ) -> Result<BoxStream<'static, Result<StreamDelta, ProviderError>>, ProviderError> {
            let step = self.calls.fetch_add(1, Ordering::SeqCst);
            let deltas = if step == 0 {
                vec![
                    Ok(StreamDelta::ToolCall {
                        call_id: "c1".to_string(),
                        name: "write_file".to_string(),
                        arguments: json!({ "path": "hello.txt", "content": "rust-engine-ok" }),
                    }),
                    Ok(StreamDelta::Done),
                ]
            } else {
                vec![
                    Ok(StreamDelta::TextDelta("Arquivo hello.txt criado.".to_string())),
                    Ok(StreamDelta::Done),
                ]
            };
            Ok(Box::pin(stream::iter(deltas)))
        }
    }

    #[tokio::test]
    async fn agent_loop_executes_tools_and_finishes_with_text() {
        let root = std::env::temp_dir().join(format!("onethy-core-{}", uuid::Uuid::new_v4()));
        let ws = root.join("workspace");
        fs::create_dir_all(&ws).expect("ws");
        fs::write(ws.join("ONETHY.md"), "Always respond concisely.").expect("onethy md");

        let store = Arc::new(OnethyStore::open(root.join("db.redb")).expect("db"));
        let memory = Arc::new(GlobalMemoryBank::new(root.join("mem")).expect("mem"));
        let cfg_store = Arc::new(ConfigStore::new(root.join("config.toml")));
        let custom = Arc::new(CustomizationsStore::new(root.join("cfg")));
        let stub = Arc::new(StubProvider {
            calls: AtomicUsize::new(0),
        });
        let factory: ProviderFactory = Arc::new(move |_, _| Ok(Arc::clone(&stub) as Arc<dyn LlmProvider>));

        let engine = OnethyEngine::with_dependencies(store, memory, cfg_store, custom, factory).expect("engine");
        let agent = engine.list_agents().expect("agents").remove(0);
        let assembled = engine.assemble_system_prompt(&ws, &agent, EffortLevel::High);
        assert!(assembled.contains("Always respond concisely."));

        let session = engine
            .create_session(CreateSessionRequest {
                title: None,
                directory: Some(ws.to_string_lossy().to_string()),
                provider_id: Some("openai".to_string()),
                model: Some("stub".to_string()),
                permission_mode: Some(PermissionMode::Autopilot),
                agent_id: Some("omni".to_string()),
                effort: Some(EffortLevel::High),
            })
            .expect("create session");

        let msgs = engine
            .run_prompt(
                &session.id,
                PromptRequest {
                    prompt: "Crie hello.txt".to_string(),
                    provider_id: None,
                    model: None,
                    permission_mode: None,
                    agent_id: None,
                    effort: None,
                },
                None,
            )
            .await
            .expect("run prompt");

        assert_eq!(msgs.len(), 4);
        assert_eq!(fs::read_to_string(ws.join("hello.txt")).expect("read"), "rust-engine-ok");
        assert_eq!(
            summarize_assistant_text(&msgs).values().next().map(String::as_str),
            Some("Arquivo hello.txt criado.")
        );

        let _ = fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn permission_broker_suspends_until_resolved() {
        let (tx, _) = broadcast::channel(16);
        let broker = Arc::new(PermissionBroker::new(tx));
        let b2 = Arc::clone(&broker);
        let handle = tokio::spawn(async move { b2.request("s1", "shell".to_string(), json!({ "command": "ls" })).await });

        tokio::time::sleep(Duration::from_millis(50)).await;
        let pending = broker.list_pending();
        assert_eq!(pending.len(), 1);
        broker
            .resolve(&pending[0].id, PermissionDecision::AllowOnce)
            .await
            .expect("resolve");
        assert_eq!(handle.await.expect("join"), PermissionDecision::AllowOnce);
    }

    #[tokio::test]
    async fn terminal_hub_spawns_writes_and_streams_output() {
        let root = std::env::temp_dir().join(format!("onethy-term-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("root");
        let hub = TerminalHub::new();
        let snap = hub.spawn(&root).expect("spawn");
        let (_hist, mut rx) = hub.subscribe(&snap.info.id).expect("sub");

        hub.write(&snap.info.id, "echo onethy-terminal-ok\n").await.expect("write");
        let mut saw_output = false;
        for _ in 0..20 {
            if let Ok(Ok(chunk)) = tokio::time::timeout(Duration::from_millis(250), rx.recv()).await {
                if chunk.contains("onethy-terminal-ok") {
                    saw_output = true;
                    break;
                }
            }
        }
        assert!(saw_output);
        hub.close(&snap.info.id).await.expect("close");
        let _ = fs::remove_dir_all(root);
    }
}
