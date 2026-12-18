use crate::oauth::OAuthManager;
use crate::pty::PtyManager;
use crate::{EngineError, OnethyEngine};
use async_trait::async_trait;
use base64::Engine as _;
use futures_util::StreamExt;
use onethy_protocol::v2::{
    AgentInfoV2, AssistantContentPart, AssistantToolState, CommandInfoV2, CreateSessionRequestV2,
    CredentialEntry, EventEnvelopeV2, IntegrationInfo, LocationProjectSummary, LocationPublicInfo,
    LocationPublicRef, McpServerV2, MessageTimeV2, ModelInfoV2, ModelRef, PermissionRequestV2,
    PluginInfoV2, ProjectInfoV2, ProjectTimeV2, PromptInboxCreated, PromptInboxItemV2,
    PromptInboxPayload, PromptRequestV2, ProviderInfoV2, PublicSessionInfo, PublicSessionMessage,
    ReasoningTimeV2, SavedPermissionV2, ScheduleInfoV2, SessionTimeInfo, SkillInfoV2,
    StructuredError, TokenCacheInfo, TokenUsageInfo, ToolContentV2, ToolTimeV2,
};
use onethy_protocol::{ContentPart, Message, MessageRole, PermissionMode};
use onethy_providers::catalog::{probe_local_providers, ModelsCatalog};
use onethy_providers::{CompletionRequest, ConfiguredProvider, LlmProvider, StreamDelta};
use onethy_storage::v2_store::{new_project_info, now_ms, WindowsCustomizations};
use onethy_tools::{EngineToolBridge, ToolContext, ToolRegistry};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};
use tokio::sync::{broadcast, oneshot};

pub type V2PermissionWaiter = (PermissionRequestV2, oneshot::Sender<(String, Option<String>)>);
pub type FormWaiter = (Value, oneshot::Sender<Value>);

pub struct V2Runtime {
    pub catalog: Arc<RwLock<ModelsCatalog>>,
    pub local_active: Arc<RwLock<Vec<String>>>,
    pub events: broadcast::Sender<EventEnvelopeV2>,
    pub active_runs: Arc<RwLock<HashMap<String, tokio::task::AbortHandle>>>,
    pub permissions: Arc<RwLock<HashMap<String, V2PermissionWaiter>>>,
    pub forms: Arc<RwLock<HashMap<String, FormWaiter>>>,
    pub bus: Arc<RwLock<Vec<Value>>>,
    pub oauth: Arc<OAuthManager>,
    pub pty: Arc<PtyManager>,
    pub scheduler_started: AtomicBool,
}

impl Default for V2Runtime {
    fn default() -> Self {
        Self::new()
    }
}

impl V2Runtime {
    pub fn new() -> Self {
        let catalog = Arc::new(RwLock::new(ModelsCatalog::load_default()));
        let local_active = Arc::new(RwLock::new(Vec::new()));
        let (events, _) = broadcast::channel(1024);

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let cat_clone = Arc::clone(&catalog);
            let local_clone = Arc::clone(&local_active);
            handle.spawn(async move {
                ModelsCatalog::spawn_background_refresh();
                let found = probe_local_providers().await;
                if !found.is_empty() {
                    let mut names = Vec::new();
                    if let Ok(mut guard) = cat_clone.write() {
                        for (id, rec) in found {
                            names.push(id.clone());
                            guard.providers.insert(id, rec);
                        }
                    }
                    if let Ok(mut lguard) = local_clone.write() {
                        *lguard = names;
                    }
                }
            });
        }

        Self {
            catalog,
            local_active,
            events,
            active_runs: Arc::new(RwLock::new(HashMap::new())),
            permissions: Arc::new(RwLock::new(HashMap::new())),
            forms: Arc::new(RwLock::new(HashMap::new())),
            bus: Arc::new(RwLock::new(Vec::new())),
            oauth: Arc::new(OAuthManager::new()),
            pty: Arc::new(PtyManager::new()),
            scheduler_started: AtomicBool::new(false),
        }
    }
}

impl OnethyEngine {
    pub fn pty(&self) -> Arc<PtyManager> {
        Arc::clone(&self.v2.pty)
    }

    pub fn subscribe_v2(&self) -> broadcast::Receiver<EventEnvelopeV2> {
        self.v2.events.subscribe()
    }

    pub fn emit_v2(&self, event_type: &str, directory: Option<&str>, data: Value) {
        let evt = EventEnvelopeV2 {
            id: format!("evt_{}", uuid::Uuid::new_v4().simple()),
            event_type: event_type.to_string(),
            created: Some(now_ms()),
            data,
            location: directory.map(|d| LocationPublicRef {
                directory: d.to_string(),
            }),
            metadata: None,
        };
        let _ = self.v2.events.send(evt);
    }

    pub fn ensure_project_v2(&self, directory: &str) -> ProjectInfoV2 {
        let info = new_project_info(directory);
        if let Ok(existing) = self.store.list_projects_v2() {
            if let Some(found) = existing.into_iter().find(|p| p.id == info.id) {
                return found;
            }
        }
        let _ = self.store.upsert_project_v2(&info);
        info
    }

    pub fn location_info_v2(&self, directory: &str) -> LocationPublicInfo {
        let project = self.ensure_project_v2(directory);
        LocationPublicInfo {
            directory: directory.to_string(),
            project: Some(LocationProjectSummary {
                id: project.id,
                directory: directory.to_string(),
                canonical: project.canonical,
            }),
        }
    }

    pub fn projects_v2(&self, default_dir: &str) -> Vec<ProjectInfoV2> {
        let _ = self.ensure_project_v2(default_dir);
        self.store.list_projects_v2().unwrap_or_default()
    }

    pub fn saved_keys_map(&self) -> HashMap<String, String> {
        let mut keys = self.store.active_api_keys_map().unwrap_or_default();
        for prov in self.config().providers {
            if let Some(k) = prov.api_key {
                if !k.trim().is_empty() {
                    keys.entry(prov.id).or_insert(k);
                }
            }
        }
        keys
    }

    pub fn providers_v2(&self) -> Vec<ProviderInfoV2> {
        let keys = self.saved_keys_map();
        let local = self.v2.local_active.read().expect("local").clone();
        self.v2
            .catalog
            .read()
            .expect("catalog")
            .available_providers(&keys, &local)
    }

    pub fn models_v2(&self, model_type: Option<&str>) -> Vec<ModelInfoV2> {
        let keys = self.saved_keys_map();
        let local = self.v2.local_active.read().expect("local").clone();
        self.v2
            .catalog
            .read()
            .expect("catalog")
            .available_models(model_type, &keys, &local)
    }

    pub fn default_model_v2(&self) -> Option<ModelInfoV2> {
        let keys = self.saved_keys_map();
        let local = self.v2.local_active.read().expect("local").clone();
        self.v2
            .catalog
            .read()
            .expect("catalog")
            .default_model_v2(&keys, &local)
    }

    pub fn integrations_v2(&self) -> Vec<IntegrationInfo> {
        let keys = self.saved_keys_map();
        self.v2
            .catalog
            .read()
            .expect("catalog")
            .list_integrations(&keys)
    }

    pub fn connect_integration_key(
        &self,
        integration_id: &str,
        key: String,
        label: Option<String>,
    ) -> Result<CredentialEntry, EngineError> {
        let now = now_ms();
        let entry = CredentialEntry {
            id: format!("cred_{}", uuid::Uuid::new_v4().simple()),
            integration_id: integration_id.to_string(),
            label,
            value: json!({ "type": "key", "key": key }),
            active: true,
            time: ProjectTimeV2 {
                created: now,
                updated: now,
                active: Some(now),
                archived: None,
            },
        };
        self.store.put_credential(&entry)?;
        self.emit_v2("credential.updated", None, json!({}));
        self.emit_v2("provider.updated", None, json!({}));
        self.emit_v2("model.updated", None, json!({}));
        Ok(entry)
    }

    pub fn agents_v2(&self, workspace: Option<&Path>) -> Vec<AgentInfoV2> {
        WindowsCustomizations::list_agents_v2(self.customizations.root(), workspace)
    }

    pub fn skills_v2(&self, workspace: Option<&Path>) -> Vec<SkillInfoV2> {
        WindowsCustomizations::list_skills_v2(self.customizations.root(), workspace)
    }

    pub fn plugins_v2(&self, workspace: Option<&Path>) -> Vec<PluginInfoV2> {
        WindowsCustomizations::list_plugins_v2(self.customizations.root(), workspace)
    }

    pub fn commands_v2(&self, workspace: Option<&Path>) -> Vec<CommandInfoV2> {
        WindowsCustomizations::list_commands_v2(self.customizations.root(), workspace)
    }

    pub fn mcp_servers_v2(&self, workspace: Option<&Path>) -> Vec<McpServerV2> {
        let live = self.mcp_statuses();
        let discovered =
            WindowsCustomizations::list_mcp_servers_v2(self.customizations.root(), workspace);
        let mut out: Vec<McpServerV2> = discovered
            .into_iter()
            .map(|mut item| {
                if let Some(status) = live.iter().find(|s| s.name == item.info.name) {
                    item.info.status = match status.status {
                        onethy_protocol::McpConnectionStatus::Connected => {
                            onethy_protocol::v2::McpStatusV2::Connected
                        }
                        onethy_protocol::McpConnectionStatus::Disabled => {
                            onethy_protocol::v2::McpStatusV2::Disabled
                        }
                        onethy_protocol::McpConnectionStatus::Error => {
                            onethy_protocol::v2::McpStatusV2::Failed {
                                error: status.error.clone().unwrap_or_default(),
                            }
                        }
                    };
                }
                item.info
            })
            .collect();
        for s in live {
            if !out.iter().any(|o| o.name == s.name) {
                out.push(McpServerV2 {
                    name: s.name,
                    status: match s.status {
                        onethy_protocol::McpConnectionStatus::Connected => {
                            onethy_protocol::v2::McpStatusV2::Connected
                        }
                        onethy_protocol::McpConnectionStatus::Disabled => {
                            onethy_protocol::v2::McpStatusV2::Disabled
                        }
                        onethy_protocol::McpConnectionStatus::Error => {
                            onethy_protocol::v2::McpStatusV2::Failed {
                                error: s.error.unwrap_or_default(),
                            }
                        }
                    },
                    title: None,
                    integration_id: None,
                });
            }
        }
        out
    }

    pub fn active_sessions_v2(&self) -> HashMap<String, Value> {
        let guard = self.v2.active_runs.read().expect("active runs");
        guard
            .keys()
            .map(|id| (id.clone(), json!({ "type": "running" })))
            .collect()
    }

    pub fn create_session_v2(
        &self,
        default_dir: &str,
        req: CreateSessionRequestV2,
    ) -> Result<PublicSessionInfo, EngineError> {
        let directory = req
            .location
            .map(|l| l.directory)
            .unwrap_or_else(|| default_dir.to_string());
        let project = self.ensure_project_v2(&directory);
        let keys = self.saved_keys_map();
        let local = self.v2.local_active.read().expect("local").clone();
        let default_model = self
            .v2
            .catalog
            .read()
            .expect("catalog")
            .default_model_ref(&keys, &local);
        let now = now_ms();
        let id = req
            .id
            .unwrap_or_else(|| format!("ses_{}", uuid::Uuid::new_v4().simple()));
        if let Some(existing) = self.store.get_session_v2(&id)? {
            return Ok(existing);
        }
        let info = PublicSessionInfo {
            id: id.clone(),
            parent_id: req.parent_id.clone(),
            fork: None,
            project_id: project.id.clone(),
            agent: Some(req.agent.unwrap_or_else(|| "omni".to_string())),
            model: Some(req.model.unwrap_or(default_model)),
            cost: 0.0,
            tokens: TokenUsageInfo::default(),
            outcome: None,
            time: SessionTimeInfo {
                created: now,
                updated: now,
                busy: None,
                idle: Some(now),
                viewed: Some(now),
                archived: None,
            },
            title: req.title.or_else(|| Some("New session".to_string())),
            location: LocationPublicRef {
                directory: directory.clone(),
            },
            subpath: None,
            metadata: req.metadata,
            permissions: req.permissions,
            revert: None,
        };
        self.store.put_session_v2(&info)?;
        self.emit_v2(
            "session.created",
            Some(&directory),
            json!({
                "sessionID": info.id,
                "projectID": info.project_id,
                "location": info.location,
                "parentID": info.parent_id,
                "slug": info.id,
                "title": info.title,
                "agent": info.agent,
                "model": info.model,
                "version": "2"
            }),
        );
        Ok(info)
    }

    pub fn list_sessions_v2(
        &self,
        archived: Option<bool>,
        parent_filter: Option<&str>,
        search: Option<&str>,
        limit: usize,
    ) -> Result<Vec<PublicSessionInfo>, EngineError> {
        let mut sessions = self.store.list_sessions_v2()?;
        if let Some(arch) = archived {
            sessions.retain(|s| s.time.archived.is_some() == arch);
        }
        if let Some(p) = parent_filter {
            if p == "null" || p.is_empty() {
                sessions.retain(|s| s.parent_id.is_none());
            } else {
                sessions.retain(|s| s.parent_id.as_deref() == Some(p));
            }
        }
        if let Some(q) = search {
            let needle = q.to_lowercase();
            sessions.retain(|s| {
                s.title
                    .as_deref()
                    .unwrap_or_default()
                    .to_lowercase()
                    .contains(&needle)
            });
        }
        sessions.truncate(limit);
        Ok(sessions)
    }

    pub fn get_session_v2(&self, id: &str) -> Result<Option<PublicSessionInfo>, EngineError> {
        Ok(self.store.get_session_v2(id)?)
    }

    pub fn delete_session_v2(&self, id: &str) -> Result<bool, EngineError> {
        if let Some(existing) = self.store.get_session_v2(id)? {
            let deleted = self.store.delete_session_v2(id)?;
            if deleted {
                self.emit_v2(
                    "session.deleted",
                    Some(&existing.location.directory),
                    json!({ "sessionID": id }),
                );
            }
            return Ok(deleted);
        }
        Ok(false)
    }

    pub fn switch_session_agent_v2(
        &self,
        id: &str,
        agent: String,
    ) -> Result<PublicSessionInfo, EngineError> {
        let mut s = self
            .store
            .get_session_v2(id)?
            .ok_or_else(|| EngineError::SessionNotFound(id.to_string()))?;
        let prev = s.agent.replace(agent.clone());
        s.time.updated = now_ms();
        self.store.put_session_v2(&s)?;
        self.emit_v2(
            "session.agent.selected",
            Some(&s.location.directory),
            json!({ "sessionID": id, "agent": agent, "previous": prev }),
        );
        Ok(s)
    }

    pub fn switch_session_model_v2(
        &self,
        id: &str,
        model: ModelRef,
    ) -> Result<PublicSessionInfo, EngineError> {
        let mut s = self
            .store
            .get_session_v2(id)?
            .ok_or_else(|| EngineError::SessionNotFound(id.to_string()))?;
        let prev = s.model.replace(model.clone());
        s.time.updated = now_ms();
        self.store.put_session_v2(&s)?;
        self.emit_v2(
            "session.model.selected",
            Some(&s.location.directory),
            json!({ "sessionID": id, "model": model, "previous": prev }),
        );
        Ok(s)
    }

    pub fn list_messages_v2(&self, session_id: &str) -> Result<Vec<PublicSessionMessage>, EngineError> {
        if self.store.get_session_v2(session_id)?.is_none() {
            return Err(EngineError::SessionNotFound(session_id.to_string()));
        }
        Ok(self.store.list_messages_v2(session_id)?)
    }

    pub fn interrupt_session_v2(&self, session_id: &str) {
        if let Some(handle) = self.v2.active_runs.write().expect("runs").remove(session_id) {
            handle.abort();
            self.emit_v2(
                "session.execution.interrupted",
                None,
                json!({ "sessionID": session_id, "reason": "user" }),
            );
        }
    }

    pub fn list_pending_permissions_v2(&self) -> Vec<PermissionRequestV2> {
        self.v2
            .permissions
            .read()
            .expect("perms v2")
            .values()
            .map(|(req, _)| req.clone())
            .collect()
    }

    pub fn reply_permission_v2(
        &self,
        session_id: &str,
        request_id: &str,
        decision: String,
        message: Option<String>,
    ) -> Result<(), EngineError> {
        let entry = self
            .v2
            .permissions
            .write()
            .expect("perms v2")
            .remove(request_id);
        let Some((req, tx)) = entry else {
            return Err(EngineError::PermissionNotFound(request_id.to_string()));
        };
        if decision == "always" {
            let saved = SavedPermissionV2 {
                id: format!("sp_{}", uuid::Uuid::new_v4().simple()),
                project_id: None,
                action: req.action.clone(),
                resource: req.resources.first().cloned().unwrap_or_else(|| "*".to_string()),
                effect: "allow".to_string(),
            };
            let _ = self.store.put_saved_permission(&saved);
        }
        let _ = tx.send((decision.clone(), message));
        self.emit_v2(
            "permission.replied",
            None,
            json!({
                "sessionID": session_id,
                "requestID": request_id,
                "reply": decision
            }),
        );
        Ok(())
    }

    pub async fn request_permission_v2(
        &self,
        session_id: &str,
        directory: &str,
        tool_name: &str,
        tool_call_id: &str,
        message_id: &str,
        args: &Value,
    ) -> bool {
        let req = PermissionRequestV2 {
            id: format!("per_{}", uuid::Uuid::new_v4().simple()),
            session_id: session_id.to_string(),
            action: tool_name.to_string(),
            resources: vec![args
                .get("path")
                .or_else(|| args.get("filePath"))
                .or_else(|| args.get("command"))
                .and_then(Value::as_str)
                .unwrap_or("*")
                .to_string()],
            save: Some(vec![tool_name.to_string()]),
            metadata: Some(args.clone()),
            source: Some(json!({ "type": "tool", "messageID": message_id, "id": tool_call_id })),
            message: Some(format!("Allow `{tool_name}` execution?")),
        };
        let (tx, rx) = oneshot::channel();
        self.v2
            .permissions
            .write()
            .expect("perms v2")
            .insert(req.id.clone(), (req.clone(), tx));
        self.emit_v2(
            "permission.asked",
            Some(directory),
            serde_json::to_value(&req).unwrap_or_default(),
        );
        match rx.await {
            Ok((decision, _)) => decision == "once" || decision == "always",
            Err(_) => false,
        }
    }

    pub fn prompt_v2(
        self: &Arc<Self>,
        session_id: &str,
        req: PromptRequestV2,
    ) -> Result<PromptInboxItemV2, EngineError> {
        let mut session = self
            .store
            .get_session_v2(session_id)?
            .ok_or_else(|| EngineError::SessionNotFound(session_id.to_string()))?;

        let msg_id = req
            .id
            .clone()
            .unwrap_or_else(|| format!("msg_{}", uuid::Uuid::new_v4().simple()));
        let created = now_ms();
        let delivery = req.delivery.clone().unwrap_or_else(|| "steer".to_string());

        let inbox_item = PromptInboxItemV2 {
            id: msg_id.clone(),
            session_id: session_id.to_string(),
            time: PromptInboxCreated { created },
            item_type: "user".to_string(),
            delivery,
            payload: PromptInboxPayload {
                text: req.text.clone(),
                files: req.files.clone(),
                agents: req.agents.clone(),
                skills: req.skills.clone(),
                metadata: req.metadata.clone(),
            },
        };

        let user_msg = PublicSessionMessage::User {
            id: msg_id.clone(),
            text: req.text.clone(),
            files: req.files,
            agents: req.agents,
            skills: req.skills,
            metadata: req.metadata,
            time: MessageTimeV2 {
                created,
                streamed: None,
                completed: Some(created),
            },
        };
        self.store.append_message_v2(session_id, &user_msg)?;

        if session.title.as_deref() == Some("New session")
            || session.title.as_deref() == Some("Nova Sessao")
            || session.title.is_none()
        {
            let title: String = req.text.trim().chars().take(52).collect();
            if !title.is_empty() {
                session.title = Some(title.clone());
                session.time.updated = created;
                self.store.put_session_v2(&session)?;
                self.emit_v2(
                    "session.renamed",
                    Some(&session.location.directory),
                    json!({ "sessionID": session_id, "title": title }),
                );
            }
        }

        self.emit_v2(
            "session.inbox.enqueued",
            Some(&session.location.directory),
            json!({
                "sessionID": session_id,
                "inboxID": msg_id,
                "item": inbox_item
            }),
        );
        self.emit_v2(
            "session.inbox.delivered",
            Some(&session.location.directory),
            json!({
                "sessionID": session_id,
                "inboxID": msg_id
            }),
        );

        if req.resume != Some(false) {
            let engine = Arc::clone(self);
            let sid = session_id.to_string();
            let join = tokio::spawn(async move {
                engine.execute_v2_run(&sid).await;
            });
            self.v2
                .active_runs
                .write()
                .expect("runs")
                .insert(session_id.to_string(), join.abort_handle());
        }

        Ok(inbox_item)
    }

    async fn execute_v2_run(self: Arc<Self>, session_id: &str) {
        let Ok(Some(mut session)) = self.store.get_session_v2(session_id) else {
            return;
        };
        let dir = session.location.directory.clone();
        let ws_path = PathBuf::from(&dir);
        let agent_id = session.agent.clone().unwrap_or_else(|| "omni".to_string());
        let keys = self.saved_keys_map();
        let local = self.v2.local_active.read().expect("local").clone();
        let model_ref = session.model.clone().unwrap_or_else(|| {
            self.v2
                .catalog
                .read()
                .expect("catalog")
                .default_model_ref(&keys, &local)
        });

        session.time.busy = Some(now_ms());
        let _ = self.store.put_session_v2(&session);
        self.emit_v2(
            "session.execution.started",
            Some(&dir),
            json!({ "sessionID": session_id }),
        );

        let result = self
            .run_v2_steps(session_id, &ws_path, &agent_id, &model_ref, &keys)
            .await;

        self.v2.active_runs.write().expect("runs").remove(session_id);
        let finished_ms = now_ms();
        if let Ok(Some(mut s)) = self.store.get_session_v2(session_id) {
            s.time.busy = None;
            s.time.idle = Some(finished_ms);
            s.time.updated = finished_ms;
            s.outcome = Some(if result.is_ok() {
                "succeeded".to_string()
            } else {
                "failed".to_string()
            });
            let _ = self.store.put_session_v2(&s);
        }

        match result {
            Ok(()) => {
                let idle_msg = PublicSessionMessage::Idle {
                    id: format!("msg_{}", uuid::Uuid::new_v4().simple()),
                    outcome: "succeeded".to_string(),
                    error: None,
                    metadata: None,
                    time: MessageTimeV2 {
                        created: finished_ms,
                        streamed: None,
                        completed: Some(finished_ms),
                    },
                };
                let _ = self.store.append_message_v2(session_id, &idle_msg);
                self.emit_v2(
                    "session.execution.succeeded",
                    Some(&dir),
                    json!({ "sessionID": session_id }),
                );
            }
            Err(err_msg) => {
                let structured = StructuredError {
                    error_type: "ProviderError".to_string(),
                    message: err_msg,
                    status: None,
                    retry_after_ms: None,
                };
                let idle_msg = PublicSessionMessage::Idle {
                    id: format!("msg_{}", uuid::Uuid::new_v4().simple()),
                    outcome: "failed".to_string(),
                    error: Some(structured.clone()),
                    metadata: None,
                    time: MessageTimeV2 {
                        created: finished_ms,
                        streamed: None,
                        completed: Some(finished_ms),
                    },
                };
                let _ = self.store.append_message_v2(session_id, &idle_msg);
                self.emit_v2(
                    "session.execution.failed",
                    Some(&dir),
                    json!({ "sessionID": session_id, "error": structured }),
                );
            }
        }
    }

    pub(crate) async fn run_v2_steps(
        self: &Arc<Self>,
        session_id: &str,
        ws_path: &Path,
        agent_id: &str,
        model_ref: &ModelRef,
        saved_keys: &HashMap<String, String>,
    ) -> Result<(), String> {
        let route = {
            let catalog = self.v2.catalog.read().expect("catalog");
            catalog
                .resolve_route(&model_ref.provider_id, &model_ref.id)
                .ok_or_else(|| format!("Unknown provider `{}`", model_ref.provider_id))?
        };
        let explicit_key = self
            .v2
            .catalog
            .read()
            .expect("catalog")
            .has_explicit_key(&model_ref.provider_id, saved_keys);
        let provider_cfg = self
            .v2
            .catalog
            .read()
            .expect("catalog")
            .to_provider_config(&route, explicit_key);
        let provider = ConfiguredProvider::new(provider_cfg);

        let agent = self
            .agents_v2(Some(ws_path))
            .into_iter()
            .find(|a| a.id == agent_id)
            .unwrap_or_else(|| self.agents_v2(Some(ws_path)).remove(0));

        let system_prompt = agent
            .system
            .clone()
            .unwrap_or_else(|| "You are OnethyCode (100% pure Rust).".to_string());
        let dir = ws_path.to_string_lossy().to_string();
        let available_tools = {
            let mut defs = self.tools.definitions();
            defs.extend(self.mcp.active_tool_definitions());
            defs
        };

        let cfg = self.config();
        let max_steps = cfg.max_steps.max(1);
        let always_allowed = Arc::new(RwLock::new(
            cfg.always_allowed_tools.iter().cloned().collect::<BTreeSet<String>>(),
        ));
        let registry = ToolRegistry::new();

        let mut step = 0usize;
        while step < max_steps {
            step += 1;
            let history_v2 = self
                .store
                .list_messages_v2(session_id)
                .map_err(|e| e.to_string())?;
            let history = convert_v2_to_completion_messages(session_id, &history_v2);

            let assistant_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
            let started = now_ms();
            self.emit_v2(
                "session.step.started",
                Some(&dir),
                json!({
                    "sessionID": session_id,
                    "assistantMessageID": assistant_id,
                    "agent": agent_id,
                    "model": model_ref,
                    "started": started
                }),
            );

            let mut parts: Vec<AssistantContentPart> = Vec::new();
            let mut stream = provider
                .stream_completion(CompletionRequest {
                    model: model_ref.id.clone(),
                    system_prompt: system_prompt.clone(),
                    messages: history,
                    tools: available_tools.clone(),
                })
                .await
                .map_err(|e| e.to_string())?;

            let mut text_open = false;
            let mut text_buf = String::new();
            let mut reasoning_open = false;
            let mut reasoning_buf = String::new();
            let mut pending_calls: Vec<(String, String, Value)> = Vec::new();

            while let Some(item) = stream.next().await {
                match item {
                    Ok(StreamDelta::ReasoningDelta(delta)) => {
                        if !reasoning_open {
                            reasoning_open = true;
                            self.emit_v2(
                                "session.reasoning.started",
                                Some(&dir),
                                json!({
                                    "sessionID": session_id,
                                    "assistantMessageID": assistant_id,
                                    "ordinal": 0
                                }),
                            );
                        }
                        reasoning_buf.push_str(&delta);
                        self.emit_v2(
                            "session.reasoning.delta",
                            Some(&dir),
                            json!({
                                "sessionID": session_id,
                                "assistantMessageID": assistant_id,
                                "ordinal": 0,
                                "delta": delta
                            }),
                        );
                    }
                    Ok(StreamDelta::TextDelta(delta)) => {
                        if reasoning_open {
                            reasoning_open = false;
                            parts.push(AssistantContentPart::Reasoning {
                                text: reasoning_buf.clone(),
                                time: Some(ReasoningTimeV2 {
                                    created: started,
                                    completed: Some(now_ms()),
                                }),
                            });
                            self.emit_v2(
                                "session.reasoning.ended",
                                Some(&dir),
                                json!({
                                    "sessionID": session_id,
                                    "assistantMessageID": assistant_id,
                                    "ordinal": 0,
                                    "text": reasoning_buf
                                }),
                            );
                        }
                        if !text_open {
                            text_open = true;
                            self.emit_v2(
                                "session.text.started",
                                Some(&dir),
                                json!({
                                    "sessionID": session_id,
                                    "assistantMessageID": assistant_id,
                                    "ordinal": parts.len()
                                }),
                            );
                        }
                        text_buf.push_str(&delta);
                        self.emit_v2(
                            "session.text.delta",
                            Some(&dir),
                            json!({
                                "sessionID": session_id,
                                "assistantMessageID": assistant_id,
                                "ordinal": parts.len(),
                                "delta": delta
                            }),
                        );
                    }
                    Ok(StreamDelta::ToolCall {
                        call_id,
                        name,
                        arguments,
                    }) => {
                        self.emit_v2(
                            "session.tool.input.started",
                            Some(&dir),
                            json!({
                                "sessionID": session_id,
                                "assistantMessageID": assistant_id,
                                "id": call_id,
                                "name": name
                            }),
                        );
                        self.emit_v2(
                            "session.tool.input.ended",
                            Some(&dir),
                            json!({
                                "sessionID": session_id,
                                "assistantMessageID": assistant_id,
                                "id": call_id,
                                "text": arguments.to_string()
                            }),
                        );
                        pending_calls.push((call_id, name, arguments));
                    }
                    Ok(StreamDelta::Done) => {}
                    Err(e) => return Err(e.to_string()),
                }
            }

            if reasoning_open {
                parts.push(AssistantContentPart::Reasoning {
                    text: reasoning_buf.clone(),
                    time: Some(ReasoningTimeV2 {
                        created: started,
                        completed: Some(now_ms()),
                    }),
                });
                self.emit_v2(
                    "session.reasoning.ended",
                    Some(&dir),
                    json!({
                        "sessionID": session_id,
                        "assistantMessageID": assistant_id,
                        "ordinal": 0,
                        "text": reasoning_buf
                    }),
                );
            }
            if text_open {
                let ord = parts.len();
                parts.push(AssistantContentPart::Text {
                    text: text_buf.clone(),
                });
                self.emit_v2(
                    "session.text.ended",
                    Some(&dir),
                    json!({
                        "sessionID": session_id,
                        "assistantMessageID": assistant_id,
                        "ordinal": ord,
                        "text": text_buf
                    }),
                );
            }

            for (call_id, name, arguments) in &pending_calls {
                let needs_prompt = cfg.permission_mode == PermissionMode::Interactive
                    && !always_allowed.read().expect("allowed").contains(name)
                    && registry
                        .definitions()
                        .iter()
                        .any(|d| d.name == *name && d.requires_approval);
                if needs_prompt {
                    let ok = self
                        .request_permission_v2(
                            session_id,
                            &dir,
                            name,
                            call_id,
                            &assistant_id,
                            arguments,
                        )
                        .await;
                    if !ok {
                        let err = StructuredError {
                            error_type: "PermissionDenied".to_string(),
                            message: format!("Permission rejected for tool `{name}`"),
                            status: None,
                            retry_after_ms: None,
                        };
                        self.emit_v2(
                            "session.tool.failed",
                            Some(&dir),
                            json!({
                                "sessionID": session_id,
                                "assistantMessageID": assistant_id,
                                "id": call_id,
                                "error": err,
                                "executed": false
                            }),
                        );
                        parts.push(AssistantContentPart::Tool {
                            id: call_id.clone(),
                            name: name.clone(),
                            executed: Some(false),
                            time: ToolTimeV2 {
                                created: started,
                                ran: None,
                                completed: Some(now_ms()),
                            },
                            state: AssistantToolState::Error {
                                input: arguments.clone(),
                                error: err,
                                content: None,
                                metadata: None,
                            },
                        });
                        continue;
                    }
                }
                self.emit_v2(
                    "session.tool.called",
                    Some(&dir),
                    json!({
                        "sessionID": session_id,
                        "assistantMessageID": assistant_id,
                        "id": call_id,
                        "input": arguments,
                        "executed": true
                    }),
                );
                let tool_ctx = ToolContext {
                    workspace_dir: ws_path.to_path_buf(),
                    permission_mode: PermissionMode::Autopilot,
                    memory_bank: Arc::clone(&self.memory_bank),
                    browser: Arc::clone(&self.browser),
                    always_allowed: Arc::clone(&always_allowed),
                    approval: None,
                    session_id: Some(session_id.to_string()),
                    bridge: Some(Arc::new(EngineBridge(Arc::clone(self)))),
                };
                let (output, is_error) = if self.mcp.has_tool(name) {
                    match self
                        .mcp
                        .call_tool(name, arguments.clone(), &self.config().mcp_servers)
                        .await
                    {
                        Ok(res) => res,
                        Err(e) => (e.to_string(), true),
                    }
                } else {
                    match registry.call(name, arguments.clone(), &tool_ctx).await {
                        Ok(res) => (res.output, res.is_error),
                        Err(e) => (e.to_string(), true),
                    }
                };
                let content = vec![ToolContentV2::Text { text: output.clone() }];
                if is_error {
                    let err = StructuredError {
                        error_type: "ToolError".to_string(),
                        message: output,
                        status: None,
                        retry_after_ms: None,
                    };
                    self.emit_v2(
                        "session.tool.failed",
                        Some(&dir),
                        json!({
                            "sessionID": session_id,
                            "assistantMessageID": assistant_id,
                            "id": call_id,
                            "error": err,
                            "content": content,
                            "executed": true
                        }),
                    );
                    parts.push(AssistantContentPart::Tool {
                        id: call_id.clone(),
                        name: name.clone(),
                        executed: Some(true),
                        time: ToolTimeV2 {
                            created: started,
                            ran: Some(now_ms()),
                            completed: Some(now_ms()),
                        },
                        state: AssistantToolState::Error {
                            input: arguments.clone(),
                            error: err,
                            content: Some(content),
                            metadata: None,
                        },
                    });
                } else {
                    self.emit_v2(
                        "session.tool.success",
                        Some(&dir),
                        json!({
                            "sessionID": session_id,
                            "assistantMessageID": assistant_id,
                            "id": call_id,
                            "content": content,
                            "metadata": {},
                            "executed": true
                        }),
                    );
                    parts.push(AssistantContentPart::Tool {
                        id: call_id.clone(),
                        name: name.clone(),
                        executed: Some(true),
                        time: ToolTimeV2 {
                            created: started,
                            ran: Some(now_ms()),
                            completed: Some(now_ms()),
                        },
                        state: AssistantToolState::Completed {
                            input: arguments.clone(),
                            content,
                            metadata: Some(json!({})),
                        },
                    });
                }
            }

            let finish = if pending_calls.is_empty() {
                "stop"
            } else {
                "tool-calls"
            };
            let tokens = TokenUsageInfo {
                input: 0,
                output: (text_buf.len() / 4) as u64,
                reasoning: (reasoning_buf.len() / 4) as u64,
                cache: TokenCacheInfo::default(),
            };
            let done_ms = now_ms();
            let assistant_msg = PublicSessionMessage::Assistant {
                id: assistant_id.clone(),
                agent: agent_id.to_string(),
                model: model_ref.clone(),
                content: parts,
                finish: Some(finish.to_string()),
                cost: Some(0.0),
                tokens: Some(tokens.clone()),
                error: None,
                metadata: None,
                time: MessageTimeV2 {
                    created: started,
                    streamed: Some(done_ms),
                    completed: Some(done_ms),
                },
            };
            self.store
                .upsert_message_v2(session_id, &assistant_msg)
                .map_err(|e| e.to_string())?;
            self.emit_v2(
                "session.step.ended",
                Some(&dir),
                json!({
                    "sessionID": session_id,
                    "assistantMessageID": assistant_id,
                    "finish": finish,
                    "cost": 0.0,
                    "tokens": tokens
                }),
            );

            if pending_calls.is_empty() {
                break;
            }
        }
        Ok(())
    }

    pub fn list_schedules_v2(&self, session_id: Option<&str>) -> Vec<ScheduleInfoV2> {
        let mut items = self.store.list_schedules().unwrap_or_default();
        if let Some(sid) = session_id {
            items.retain(|s| s.session_id.as_deref() == Some(sid));
        }
        items
    }

    pub fn oauth(&self) -> Arc<OAuthManager> {
        Arc::clone(&self.v2.oauth)
    }

    pub fn list_forms_v2(&self, session_id: Option<&str>) -> Vec<Value> {
        self.v2
            .forms
            .read()
            .expect("forms lock")
            .values()
            .filter_map(|(form, _)| {
                if let Some(sid) = session_id {
                    if form.get("sessionID").and_then(Value::as_str) != Some(sid) {
                        return None;
                    }
                }
                Some(form.clone())
            })
            .collect()
    }

    pub fn create_form_v2(
        &self,
        session_id: &str,
        question: &str,
        options: Vec<String>,
    ) -> (Value, oneshot::Receiver<Value>) {
        let id = format!("frm_{}", uuid::Uuid::new_v4().simple());
        let form = json!({
            "id": id,
            "sessionID": session_id,
            "status": "pending",
            "title": "Pergunta do Agente",
            "fields": [{
                "key": "answer",
                "label": question,
                "type": if options.is_empty() { "text" } else { "select" },
                "options": options
            }],
            "time": { "created": now_ms() }
        });
        let (tx, rx) = oneshot::channel();
        self.v2
            .forms
            .write()
            .expect("forms lock")
            .insert(id.clone(), (form.clone(), tx));
        self.emit_v2("form.created", None, json!({ "form": form }));
        (form, rx)
    }

    pub fn reply_form_v2(
        &self,
        session_id: &str,
        form_id: &str,
        answer: Value,
    ) -> Result<(), EngineError> {
        let entry = self.v2.forms.write().expect("forms lock").remove(form_id);
        let Some((_, tx)) = entry else {
            return Err(EngineError::PermissionNotFound(form_id.to_string()));
        };
        let _ = tx.send(answer.clone());
        self.emit_v2(
            "form.replied",
            None,
            json!({ "id": form_id, "sessionID": session_id, "answer": answer }),
        );
        Ok(())
    }

    pub fn cancel_form_v2(&self, session_id: &str, form_id: &str) -> bool {
        let existed = self
            .v2
            .forms
            .write()
            .expect("forms lock")
            .remove(form_id)
            .is_some();
        if existed {
            self.emit_v2(
                "form.cancelled",
                None,
                json!({ "id": form_id, "sessionID": session_id }),
            );
        }
        existed
    }

    pub fn bus_broadcast(&self, session_id: Option<&str>, channel: &str, message: &str) -> Value {
        let item = json!({
            "id": format!("bus_{}", uuid::Uuid::new_v4().simple()),
            "sessionID": session_id,
            "channel": channel,
            "message": message,
            "created": now_ms()
        });
        self.v2.bus.write().expect("bus lock").push(item.clone());
        item
    }

    pub fn bus_read(&self, channel: Option<&str>) -> Vec<Value> {
        self.v2
            .bus
            .read()
            .expect("bus lock")
            .iter()
            .filter(|item| {
                channel
                    .map(|c| item.get("channel").and_then(Value::as_str) == Some(c))
                    .unwrap_or(true)
            })
            .cloned()
            .collect()
    }

    pub fn fork_session_v2(&self, session_id: &str) -> Result<PublicSessionInfo, EngineError> {
        let orig = self
            .store
            .get_session_v2(session_id)?
            .ok_or_else(|| EngineError::SessionNotFound(session_id.to_string()))?;
        let forked = self.create_session_v2(
            &orig.location.directory,
            CreateSessionRequestV2 {
                parent_id: Some(orig.id.clone()),
                title: Some(format!(
                    "{} (Fork)",
                    orig.title.as_deref().unwrap_or("Session")
                )),
                agent: orig.agent,
                model: orig.model,
                ..Default::default()
            },
        )?;
        for msg in self.store.list_messages_v2(session_id)? {
            let _ = self.store.append_message_v2(&forked.id, &msg);
        }
        Ok(forked)
    }

    pub fn move_session_v2(
        &self,
        session_id: &str,
        directory: String,
    ) -> Result<PublicSessionInfo, EngineError> {
        let mut s = self
            .store
            .get_session_v2(session_id)?
            .ok_or_else(|| EngineError::SessionNotFound(session_id.to_string()))?;
        let proj = self.ensure_project_v2(&directory);
        s.location.directory = directory.clone();
        s.project_id = proj.id.clone();
        s.time.updated = now_ms();
        self.store.put_session_v2(&s)?;
        self.emit_v2(
            "session.moved",
            Some(&directory),
            json!({
                "sessionID": session_id,
                "location": s.location,
                "projectID": proj.id
            }),
        );
        Ok(s)
    }

    pub fn export_session_v2(&self, session_id: &str) -> Result<Value, EngineError> {
        let session = self
            .store
            .get_session_v2(session_id)?
            .ok_or_else(|| EngineError::SessionNotFound(session_id.to_string()))?;
        let messages = self.store.list_messages_v2(session_id)?;
        Ok(json!({ "session": session, "messages": messages }))
    }

    pub fn import_session_v2(&self, payload: Value) -> Result<PublicSessionInfo, EngineError> {
        let mut session: PublicSessionInfo = serde_json::from_value(
            payload.get("session").cloned().unwrap_or(payload.clone()),
        )
        .map_err(|e| EngineError::Mcp(format!("invalid session import JSON: {e}")))?;
        session.id = format!("ses_{}", uuid::Uuid::new_v4().simple());
        session.time.updated = now_ms();
        self.store.put_session_v2(&session)?;
        if let Some(msgs) = payload.get("messages").and_then(Value::as_array) {
            for m in msgs {
                if let Ok(parsed) = serde_json::from_value::<PublicSessionMessage>(m.clone()) {
                    let _ = self.store.append_message_v2(&session.id, &parsed);
                }
            }
        }
        Ok(session)
    }
}

pub struct EngineBridge(pub Arc<OnethyEngine>);

#[async_trait]
impl EngineToolBridge for EngineBridge {
    async fn run_subagent(
        &self,
        parent_session_id: Option<&str>,
        agent: &str,
        prompt: &str,
        cwd: &Path,
    ) -> Result<String, String> {
        let dir = cwd.to_string_lossy().to_string();
        let child = self
            .0
            .create_session_v2(
                &dir,
                CreateSessionRequestV2 {
                    parent_id: parent_session_id.map(ToString::to_string),
                    title: Some(format!("Subagent: {agent}")),
                    agent: Some(agent.to_string()),
                    ..Default::default()
                },
            )
            .map_err(|e| e.to_string())?;
        self.0
            .prompt_v2(
                &child.id,
                PromptRequestV2 {
                    text: prompt.to_string(),
                    resume: Some(false),
                    ..Default::default()
                },
            )
            .map_err(|e| e.to_string())?;

        let keys = self.0.saved_keys_map();
        let local = self.0.v2.local_active.read().expect("local").clone();
        let model_ref = child.model.unwrap_or_else(|| {
            self.0
                .v2
                .catalog
                .read()
                .expect("catalog")
                .default_model_ref(&keys, &local)
        });
        Box::pin(
            self.0
                .run_v2_steps(&child.id, cwd, agent, &model_ref, &keys),
        )
        .await?;

        let msgs = self.0.list_messages_v2(&child.id).map_err(|e| e.to_string())?;
        let text = msgs
            .into_iter()
            .rev()
            .find_map(|m| match m {
                PublicSessionMessage::Assistant { content, .. } => {
                    let joined: String = content
                        .into_iter()
                        .filter_map(|p| match p {
                            AssistantContentPart::Text { text } => Some(text),
                            _ => None,
                        })
                        .collect();
                    (!joined.is_empty()).then_some(joined)
                }
                _ => None,
            })
            .unwrap_or_else(|| format!("Subagent `{agent}` completed session {}.", child.id));
        Ok(text)
    }

    async fn ask_form(
        &self,
        session_id: &str,
        question: &str,
        options: Vec<String>,
    ) -> Result<Value, String> {
        let (_form, rx) = self.0.create_form_v2(session_id, question, options);
        rx.await.map_err(|_| "Form cancelled before reply".to_string())
    }

    async fn rename_session(&self, session_id: &str, title: &str) -> Result<String, String> {
        let mut s = self
            .0
            .get_session_v2(session_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("session `{session_id}` not found"))?;
        s.title = Some(title.to_string());
        s.time.updated = now_ms();
        self.0.store.put_session_v2(&s).map_err(|e| e.to_string())?;
        self.0.emit_v2(
            "session.renamed",
            Some(&s.location.directory),
            json!({ "sessionID": session_id, "title": title }),
        );
        Ok(format!("Renamed session `{session_id}` to `{title}`"))
    }

    async fn move_session(&self, session_id: &str, directory: &str) -> Result<String, String> {
        let s = self
            .0
            .move_session_v2(session_id, directory.to_string())
            .map_err(|e| e.to_string())?;
        Ok(format!("Moved session `{}` to `{}`", s.id, s.location.directory))
    }

    async fn search_models(&self, query: Option<&str>) -> Result<Value, String> {
        let needle = query.unwrap_or_default().to_lowercase();
        let mut items: Vec<Value> = self
            .0
            .models_v2(None)
            .into_iter()
            .filter(|m| {
                needle.is_empty()
                    || m.id.to_lowercase().contains(&needle)
                    || m.name.to_lowercase().contains(&needle)
                    || m.provider_id.to_lowercase().contains(&needle)
            })
            .take(40)
            .map(|m| {
                json!({
                    "id": m.id,
                    "providerID": m.provider_id,
                    "name": m.name,
                    "context": m.limit.context,
                    "enabled": m.enabled
                })
            })
            .collect();
        if items.is_empty() {
            items.push(json!({ "id": "big-pickle", "providerID": "opencode" }));
        }
        Ok(Value::Array(items))
    }

    async fn list_mcp_info(&self, cwd: &Path) -> Result<Value, String> {
        serde_json::to_value(self.0.mcp_servers_v2(Some(cwd))).map_err(|e| e.to_string())
    }

    async fn schedule_op(
        &self,
        action: &str,
        session_id: Option<&str>,
        args: Value,
    ) -> Result<Value, String> {
        match action {
            "list" => {
                let items = self.0.list_schedules_v2(session_id);
                serde_json::to_value(items).map_err(|e| e.to_string())
            }
            "create" => {
                let now = now_ms();
                let when = args
                    .get("when")
                    .cloned()
                    .unwrap_or_else(|| json!({ "type": "every", "minutes": 60 }));
                let next = crate::scheduler::compute_next_due(&when, now);
                let prompt = args.get("prompt").and_then(Value::as_str).unwrap_or("");
                let item = ScheduleInfoV2 {
                    id: format!("sch_{}", uuid::Uuid::new_v4().simple()),
                    session_id: session_id.map(ToString::to_string),
                    name: args.get("name").and_then(Value::as_str).map(ToString::to_string),
                    when,
                    tz: "UTC".to_string(),
                    action: Some(json!({ "type": "prompt", "prompt": prompt })),
                    status: "active".to_string(),
                    next_due_at: next,
                    run_count: 0,
                    last_fired_at: None,
                    last_outcome: None,
                    last_output: None,
                    time: ProjectTimeV2 {
                        created: now,
                        updated: now,
                        active: Some(now),
                        archived: None,
                    },
                };
                self.0.store.put_schedule(&item).map_err(|e| e.to_string())?;
                serde_json::to_value(item).map_err(|e| e.to_string())
            }
            "pause" | "resume" => {
                let id = args
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing schedule `id`".to_string())?;
                let mut found = self
                    .0
                    .list_schedules_v2(None)
                    .into_iter()
                    .find(|s| s.id == id)
                    .ok_or_else(|| format!("schedule `{id}` not found"))?;
                found.status = if action == "pause" { "paused" } else { "active" }.to_string();
                self.0.store.put_schedule(&found).map_err(|e| e.to_string())?;
                serde_json::to_value(found).map_err(|e| e.to_string())
            }
            "delete" => {
                let id = args
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "missing schedule `id`".to_string())?;
                let deleted = self.0.store.delete_schedule(id).map_err(|e| e.to_string())?;
                Ok(json!({ "deleted": deleted, "id": id }))
            }
            other => Err(format!("unknown schedule action `{other}`")),
        }
    }

    async fn bus_op(
        &self,
        action: &str,
        session_id: Option<&str>,
        args: Value,
    ) -> Result<Value, String> {
        match action {
            "broadcast" => {
                let ch = args.get("channel").and_then(Value::as_str).unwrap_or("default");
                let msg = args.get("message").and_then(Value::as_str).unwrap_or("");
                Ok(self.0.bus_broadcast(session_id, ch, msg))
            }
            "list_sessions" => {
                let sessions = self.0.list_sessions_v2(Some(false), None, None, 50).map_err(|e| e.to_string())?;
                serde_json::to_value(sessions).map_err(|e| e.to_string())
            }
            _ => {
                let ch = args.get("channel").and_then(Value::as_str);
                Ok(Value::Array(self.0.bus_read(ch)))
            }
        }
    }

    async fn generate_image(
        &self,
        prompt: &str,
        output_path: Option<&str>,
        cwd: &Path,
    ) -> Result<String, String> {
        let keys = self.0.saved_keys_map();
        let openai_key = keys
            .get("openai")
            .cloned()
            .or_else(|| std::env::var("OPENAI_API_KEY").ok());
        let Some(api_key) = openai_key.filter(|k| !k.trim().is_empty()) else {
            return Err("No OpenAI API key configured for image generation; connect `openai` first.".to_string());
        };
        let client = reqwest::Client::new();
        let resp = client
            .post("https://api.openai.com/v1/images/generations")
            .bearer_auth(api_key)
            .json(&json!({
                "model": "gpt-image-1",
                "prompt": prompt,
                "n": 1,
                "size": "1024x1024",
                "response_format": "b64_json"
            }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("OpenAI images returned HTTP {}", resp.status()));
        }
        let body: Value = resp.json().await.map_err(|e| e.to_string())?;
        let b64 = body
            .pointer("/data/0/b64_json")
            .and_then(Value::as_str)
            .ok_or_else(|| "Missing base64 image in response".to_string())?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| e.to_string())?;
        let out = output_path
            .map(|p| cwd.join(p))
            .unwrap_or_else(|| cwd.join(format!("generated-{}.png", now_ms())));
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(&out, bytes).map_err(|e| e.to_string())?;
        Ok(format!("Image saved to {}", out.display()))
    }
}

fn convert_v2_to_completion_messages(
    session_id: &str,
    messages: &[PublicSessionMessage],
) -> Vec<Message> {
    let mut out = Vec::new();
    for msg in messages {
        match msg {
            PublicSessionMessage::User { id, text, .. } => {
                out.push(Message {
                    id: id.clone(),
                    session_id: session_id.to_string(),
                    role: MessageRole::User,
                    parts: vec![ContentPart::Text { text: text.clone() }],
                    created_at: chrono::Utc::now(),
                });
            }
            PublicSessionMessage::Assistant { id, content, .. } => {
                let mut assistant_parts = Vec::new();
                let mut tool_results = Vec::new();
                for part in content {
                    match part {
                        AssistantContentPart::Text { text } => {
                            assistant_parts.push(ContentPart::Text { text: text.clone() });
                        }
                        AssistantContentPart::Reasoning { text, .. } => {
                            assistant_parts.push(ContentPart::Reasoning { text: text.clone() });
                        }
                        AssistantContentPart::Tool {
                            id: call_id,
                            name,
                            state,
                            ..
                        } => match state {
                            AssistantToolState::Completed { input, content, .. } => {
                                assistant_parts.push(ContentPart::ToolUse {
                                    call_id: call_id.clone(),
                                    name: name.clone(),
                                    input: input.clone(),
                                });
                                let joined = content
                                    .iter()
                                    .map(|c| match c {
                                        ToolContentV2::Text { text } => text.as_str(),
                                        ToolContentV2::File { uri, .. } => uri.as_str(),
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                tool_results.push(ContentPart::ToolResult {
                                    call_id: call_id.clone(),
                                    name: name.clone(),
                                    output: joined,
                                    is_error: false,
                                });
                            }
                            AssistantToolState::Error { input, error, .. } => {
                                assistant_parts.push(ContentPart::ToolUse {
                                    call_id: call_id.clone(),
                                    name: name.clone(),
                                    input: input.clone(),
                                });
                                tool_results.push(ContentPart::ToolResult {
                                    call_id: call_id.clone(),
                                    name: name.clone(),
                                    output: error.message.clone(),
                                    is_error: true,
                                });
                            }
                            _ => {}
                        },
                    }
                }
                if !assistant_parts.is_empty() {
                    out.push(Message {
                        id: id.clone(),
                        session_id: session_id.to_string(),
                        role: MessageRole::Assistant,
                        parts: assistant_parts,
                        created_at: chrono::Utc::now(),
                    });
                }
                if !tool_results.is_empty() {
                    out.push(Message {
                        id: format!("{id}_tr"),
                        session_id: session_id.to_string(),
                        role: MessageRole::Tool,
                        parts: tool_results,
                        created_at: chrono::Utc::now(),
                    });
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::default_provider_factory;
    use onethy_storage::{ConfigStore, CustomizationsStore, GlobalMemoryBank, OnethyStore};
    use std::fs;

    #[tokio::test]
    async fn form_broker_and_omni_bus_work_end_to_end() {
        let root = std::env::temp_dir().join(format!("onethy-v2-eng-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let store = Arc::new(OnethyStore::open(root.join("db.redb")).unwrap());
        let mem = Arc::new(GlobalMemoryBank::new(root.join("mem")).unwrap());
        let cfg = Arc::new(ConfigStore::new(root.join("config.toml")));
        let custom = Arc::new(CustomizationsStore::new(root.join("custom")));
        let engine = OnethyEngine::with_dependencies(
            store,
            mem,
            cfg,
            custom,
            Arc::new(default_provider_factory),
        )
        .unwrap();

        let (form, rx) = engine.create_form_v2("ses_test", "Continuar?", vec!["Sim".into()]);
        let fid = form["id"].as_str().unwrap().to_string();
        assert_eq!(engine.list_forms_v2(Some("ses_test")).len(), 1);
        engine
            .reply_form_v2("ses_test", &fid, json!({ "answer": "Sim" }))
            .unwrap();
        let answer = rx.await.unwrap();
        assert_eq!(answer["answer"], "Sim");

        let posted = engine.bus_broadcast(Some("ses_test"), "build", "status ok");
        assert_eq!(posted["channel"], "build");
        let msgs = engine.bus_read(Some("build"));
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0]["message"], "status ok");

        let _ = fs::remove_dir_all(root);
    }
}
