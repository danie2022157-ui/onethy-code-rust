use chrono::Utc;
use futures_util::StreamExt;
use onethy_protocol::{
    ContentPart, CreateSessionRequest, McpConnectionStatus, McpServerConfig, McpServerStatus,
    McpTransportConfig, MemoryDocument, MemorySummary, Message, MessageRole, OnethyConfig,
    PromptRequest, ServerEvent, Session, ToolDefinition,
};
use onethy_providers::{CompletionRequest, ConfiguredProvider, LlmProvider, ProviderError, StreamDelta};
use onethy_storage::{ConfigStore, GlobalMemoryBank, OnethyStore, StorageError};
use onethy_tools::{ApprovalCallback, ToolContext, ToolError, ToolRegistry};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::broadcast;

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

pub struct McpStdioClient {
    config: McpServerConfig,
}

impl McpStdioClient {
    pub fn new(config: McpServerConfig) -> Self {
        Self { config }
    }

    pub async fn list_tools(&self) -> Result<Vec<Value>, EngineError> {
        let (command, args, env) = match &self.config.transport {
            McpTransportConfig::Stdio { command, args, env } => (command, args, env),
            McpTransportConfig::Http { url, .. } => {
                return Err(EngineError::Mcp(format!("HTTP MCP `{url}` probing not enabled in offline mode")))
            }
        };

        let mut cmd = Command::new(command);
        cmd.args(args)
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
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
                "clientInfo": { "name": "OnethyCode-Rust", "version": env!("CARGO_PKG_VERSION") }
            }
        });
        stdin
            .write_all(format!("{init}\n").as_bytes())
            .await
            .map_err(|e| EngineError::Mcp(e.to_string()))?;

        let _ = lines.next_line().await.map_err(|e| EngineError::Mcp(e.to_string()))?;

        let notif = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        stdin
            .write_all(format!("{notif}\n").as_bytes())
            .await
            .map_err(|e| EngineError::Mcp(e.to_string()))?;

        let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} });
        stdin
            .write_all(format!("{list}\n").as_bytes())
            .await
            .map_err(|e| EngineError::Mcp(e.to_string()))?;

        let response = lines
            .next_line()
            .await
            .map_err(|e| EngineError::Mcp(e.to_string()))?
            .ok_or_else(|| EngineError::Mcp("MCP closed before responding".to_string()))?;
        let _ = child.kill().await;

        let parsed: Value = serde_json::from_str(&response).map_err(|e| EngineError::Mcp(e.to_string()))?;
        let tools = parsed
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(tools)
    }
}

pub struct OnethyEngine {
    store: Arc<OnethyStore>,
    memory_bank: Arc<GlobalMemoryBank>,
    config_store: Arc<ConfigStore>,
    config: Arc<RwLock<OnethyConfig>>,
    tools: Arc<ToolRegistry>,
    provider_factory: ProviderFactory,
    events: broadcast::Sender<ServerEvent>,
}

impl OnethyEngine {
    pub fn open_default() -> Result<Arc<Self>, EngineError> {
        let store = Arc::new(OnethyStore::open_default()?);
        let memory_bank = Arc::new(GlobalMemoryBank::open_default()?);
        let config_store = Arc::new(ConfigStore::open_default());
        Self::with_dependencies(store, memory_bank, config_store, Arc::new(default_provider_factory))
    }

    pub fn with_dependencies(
        store: Arc<OnethyStore>,
        memory_bank: Arc<GlobalMemoryBank>,
        config_store: Arc<ConfigStore>,
        provider_factory: ProviderFactory,
    ) -> Result<Arc<Self>, EngineError> {
        let config = config_store.load_or_default()?;
        let (events, _) = broadcast::channel(512);
        Ok(Arc::new(Self {
            store,
            memory_bank,
            config_store,
            config: Arc::new(RwLock::new(config)),
            tools: Arc::new(ToolRegistry::new()),
            provider_factory,
            events,
        }))
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.events.subscribe()
    }

    pub fn config(&self) -> OnethyConfig {
        self.config.read().expect("config lock").clone()
    }

    pub fn update_config(&self, next: OnethyConfig) -> Result<OnethyConfig, EngineError> {
        self.config_store.save(&next)?;
        *self.config.write().expect("config write lock") = next.clone();
        Ok(next)
    }

    pub fn tool_definitions(&self) -> Vec<ToolDefinition> {
        self.tools.definitions()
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

    pub fn store_path(&self) -> &std::path::Path {
        self.store.path()
    }

    pub fn config_path(&self) -> &std::path::Path {
        self.config_store.path()
    }

    pub fn memory_dir(&self) -> &std::path::Path {
        self.memory_bank.dir()
    }

    pub fn mcp_statuses(&self) -> Vec<McpServerStatus> {
        let cfg = self.config();
        let mut statuses: Vec<McpServerStatus> = cfg
            .mcp_servers
            .into_iter()
            .map(|srv| McpServerStatus {
                name: srv.name,
                enabled: srv.enabled,
                status: if srv.enabled {
                    McpConnectionStatus::Connected
                } else {
                    McpConnectionStatus::Disabled
                },
                tool_count: 0,
                error: None,
            })
            .collect();
        statuses.sort_by(|a, b| a.name.cmp(&b.name));
        statuses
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

        if session.title == "Nova Sessao" {
            let preview: String = req.prompt.trim().chars().take(48).collect();
            if !preview.is_empty() {
                session = self.store.update_session_title(session_id, preview)?;
            }
        }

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
        let tool_ctx = ToolContext {
            workspace_dir: PathBuf::from(&session.directory),
            permission_mode,
            memory_bank: Arc::clone(&self.memory_bank),
            approval,
        };

        let mut appended = vec![user_msg];
        let mut steps = 0usize;
        let max_steps = cfg.max_steps.max(1);

        while steps < max_steps {
            steps += 1;
            let history = self.store.list_messages(session_id)?;
            let completion_req = CompletionRequest {
                model: model.clone(),
                system_prompt: format!(
                    "You are OnethyCode running on pure native Rust.\nWorkspace: {}\nPermission mode: {:?}",
                    session.directory, permission_mode
                ),
                messages: history,
                tools: self.tools.definitions(),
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
                    Ok(StreamDelta::Done) => {}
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

                let (output, is_error) = match self.tools.call(&name, arguments, &tool_ctx).await {
                    Ok(res) => (res.output, res.is_error),
                    Err(err) => (err.to_string(), true),
                };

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

        let store = Arc::new(OnethyStore::open(root.join("db.redb")).expect("db"));
        let memory = Arc::new(GlobalMemoryBank::new(root.join("mem")).expect("mem"));
        let cfg_store = Arc::new(ConfigStore::new(root.join("config.toml")));
        let stub = Arc::new(StubProvider {
            calls: AtomicUsize::new(0),
        });
        let factory: ProviderFactory = Arc::new(move |_, _| Ok(Arc::clone(&stub) as Arc<dyn LlmProvider>));

        let engine = OnethyEngine::with_dependencies(store, memory, cfg_store, factory).expect("engine");
        let session = engine
            .create_session(CreateSessionRequest {
                title: None,
                directory: Some(ws.to_string_lossy().to_string()),
                provider_id: Some("openai".to_string()),
                model: Some("stub".to_string()),
                permission_mode: Some(PermissionMode::Autopilot),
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
                },
                None,
            )
            .await
            .expect("run prompt");

        assert_eq!(msgs.len(), 4);
        assert_eq!(fs::read_to_string(ws.join("hello.txt")).expect("read"), "rust-engine-ok");
        assert_eq!(summarize_assistant_text(&msgs).values().next().map(String::as_str), Some("Arquivo hello.txt criado."));

        let _ = fs::remove_dir_all(root);
    }
}
