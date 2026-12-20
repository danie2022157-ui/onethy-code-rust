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
    pub shells: Arc<crate::shell_runner::ShellManager>,
    pub snapshots: Arc<crate::snapshots::SnapshotManager>,
    pub watcher: Arc<crate::watcher::FileWatcherManager>,
    pub ssh: Arc<crate::ssh::SshManager>,
    pub discovery_cache: Arc<RwLock<HashMap<String, (std::time::Instant, Value)>>>,
    pub persistent_ptys: Arc<RwLock<HashMap<String, String>>>,
    pub session_env: Arc<RwLock<HashMap<String, HashMap<String, String>>>>,
    pub session_reviews: Arc<RwLock<HashMap<String, Vec<Value>>>>,
    pub inbox: Arc<RwLock<HashMap<String, Vec<Value>>>>,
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
        let discovery_cache = Arc::new(RwLock::new(HashMap::new()));
        let (events, _) = broadcast::channel(1024);

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let cat_clone = Arc::clone(&catalog);
            let local_clone = Arc::clone(&local_active);
            let cache_clone = Arc::clone(&discovery_cache);
            let events_clone = events.clone();
            handle.spawn(async move {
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
                if let Some(mut fresh) = ModelsCatalog::fetch_live_catalog().await {
                    let locals = probe_local_providers().await;
                    let mut names = Vec::new();
                    for (id, rec) in locals {
                        names.push(id.clone());
                        fresh.providers.insert(id, rec);
                    }
                    if let Ok(mut guard) = cat_clone.write() {
                        *guard = fresh;
                    }
                    if let Ok(mut lguard) = local_clone.write() {
                        *lguard = names;
                    }
                    if let Ok(mut cguard) = cache_clone.write() {
                        cguard.clear();
                    }
                    for ev in ["provider.updated", "model.updated", "integration.updated"] {
                        let _ = events_clone.send(EventEnvelopeV2 {
                            id: format!("evt_{}", uuid::Uuid::new_v4().simple()),
                            event_type: ev.to_string(),
                            created: Some(now_ms()),
                            data: json!({}),
                            location: None,
                            metadata: None,
                        });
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
            shells: Arc::new(crate::shell_runner::ShellManager::new()),
            snapshots: Arc::new(crate::snapshots::SnapshotManager::new()),
            watcher: Arc::new(crate::watcher::FileWatcherManager::new()),
            ssh: Arc::new(crate::ssh::SshManager::new()),
            discovery_cache,
            persistent_ptys: Arc::new(RwLock::new(HashMap::new())),
            session_env: Arc::new(RwLock::new(HashMap::new())),
            session_reviews: Arc::new(RwLock::new(HashMap::new())),
            inbox: Arc::new(RwLock::new(HashMap::new())),
            scheduler_started: AtomicBool::new(false),
        }
    }
}

impl OnethyEngine {
    pub fn pty(&self) -> Arc<PtyManager> {
        Arc::clone(&self.v2.pty)
    }

    pub fn shells(&self) -> Arc<crate::shell_runner::ShellManager> {
        Arc::clone(&self.v2.shells)
    }

    pub fn watcher(&self) -> Arc<crate::watcher::FileWatcherManager> {
        Arc::clone(&self.v2.watcher)
    }

    pub fn ssh(&self) -> Arc<crate::ssh::SshManager> {
        Arc::clone(&self.v2.ssh)
    }

    pub fn invalidate_discovery_cache(&self) {
        if let Ok(mut guard) = self.v2.discovery_cache.write() {
            guard.clear();
        }
        tracing::debug!("[cache] Invalidated customization discovery cache");
    }

    pub async fn mcp_resources_v2(&self) -> onethy_protocol::v2::McpResourceCatalog {
        self.mcp.list_resources(&self.config().mcp_servers).await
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
        let existing = self.store.list_projects_v2().unwrap_or_default();
        if existing.is_empty() {
            let _ = self.ensure_project_v2(default_dir);
            return self.store.list_projects_v2().unwrap_or_default();
        }
        existing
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
        let creds = self.store.list_credentials().unwrap_or_default();
        self.v2
            .catalog
            .read()
            .expect("catalog")
            .list_integrations(&creds)
    }

    pub fn connect_integration_secret(
        &self,
        integration_id: &str,
        key: String,
        label: Option<String>,
        method: &str,
    ) -> Result<CredentialEntry, EngineError> {
        let now = now_ms();
        let entry = CredentialEntry {
            id: format!("cred_{}", uuid::Uuid::new_v4().simple()),
            integration_id: integration_id.to_string(),
            label,
            value: json!({ "type": "key", "key": key, "method": method }),
            active: true,
            time: ProjectTimeV2 {
                created: now,
                updated: now,
                active: Some(now),
                archived: None,
            },
        };
        self.store.put_credential(&entry)?;
        self.emit_v2("integration.updated", None, json!({}));
        self.emit_v2("credential.updated", None, json!({}));
        self.emit_v2("provider.updated", None, json!({}));
        self.emit_v2("model.updated", None, json!({}));
        Ok(entry)
    }

    pub fn connect_integration_key(
        &self,
        integration_id: &str,
        key: String,
        label: Option<String>,
    ) -> Result<CredentialEntry, EngineError> {
        self.connect_integration_secret(integration_id, key, label, "key")
    }

    pub fn agents_v2(&self, workspace: Option<&Path>) -> Vec<AgentInfoV2> {
        let key = format!(
            "agents:{}",
            workspace.map(|p| p.to_string_lossy().to_string()).unwrap_or_default()
        );
        if let Some(cached) = self.read_discovery_cache::<Vec<AgentInfoV2>>(&key) {
            return cached;
        }
        let items = WindowsCustomizations::list_agents_v2(self.customizations.root(), workspace);
        self.write_discovery_cache(key, &items);
        items
    }

    pub fn skills_v2(&self, workspace: Option<&Path>) -> Vec<SkillInfoV2> {
        let key = format!(
            "skills:{}",
            workspace.map(|p| p.to_string_lossy().to_string()).unwrap_or_default()
        );
        if let Some(cached) = self.read_discovery_cache::<Vec<SkillInfoV2>>(&key) {
            return cached;
        }
        let items = WindowsCustomizations::list_skills_v2(self.customizations.root(), workspace);
        self.write_discovery_cache(key, &items);
        items
    }

    pub fn plugins_v2(&self, workspace: Option<&Path>) -> Vec<PluginInfoV2> {
        let key = format!(
            "plugins:{}",
            workspace.map(|p| p.to_string_lossy().to_string()).unwrap_or_default()
        );
        if let Some(cached) = self.read_discovery_cache::<Vec<PluginInfoV2>>(&key) {
            return cached;
        }
        let items = WindowsCustomizations::list_plugins_v2(self.customizations.root(), workspace);
        self.write_discovery_cache(key, &items);
        items
    }

    pub fn commands_v2(&self, workspace: Option<&Path>) -> Vec<CommandInfoV2> {
        let key = format!(
            "commands:{}",
            workspace.map(|p| p.to_string_lossy().to_string()).unwrap_or_default()
        );
        if let Some(cached) = self.read_discovery_cache::<Vec<CommandInfoV2>>(&key) {
            return cached;
        }
        let items = WindowsCustomizations::list_commands_v2(self.customizations.root(), workspace);
        self.write_discovery_cache(key, &items);
        items
    }

    fn read_discovery_cache<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<T> {
        let guard = self.v2.discovery_cache.read().ok()?;
        let (ts, val) = guard.get(key)?;
        if ts.elapsed() > std::time::Duration::from_secs(30) {
            return None;
        }
        serde_json::from_value(val.clone()).ok()
    }

    fn write_discovery_cache<T: serde::Serialize>(&self, key: String, items: &T) {
        if let Ok(val) = serde_json::to_value(items) {
            if let Ok(mut guard) = self.v2.discovery_cache.write() {
                guard.insert(key, (std::time::Instant::now(), val));
            }
        }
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
        // Built-in native browser MCP (`onethy-playwright`) is always active.
        out.retain(|o| o.name != "onethy-playwright");
        out.insert(
            0,
            McpServerV2 {
                name: "onethy-playwright".to_string(),
                status: onethy_protocol::v2::McpStatusV2::Connected,
                title: Some("OnethyCode Native Browser · Always Active (22 tools)".to_string()),
                integration_id: None,
            },
        );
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
        let mut model = req.model.unwrap_or(default_model);
        model.variant = model
            .variant
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let info = PublicSessionInfo {
            id: id.clone(),
            parent_id: req.parent_id.clone(),
            fork: None,
            project_id: project.id.clone(),
            agent: Some(req.agent.unwrap_or_else(|| "omni".to_string())),
            model: Some(model),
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
        tracing::info!(
            "[session] Created id={} dir={} agent={:?} model={:?}",
            info.id,
            directory,
            info.agent,
            info.model.as_ref().map(|m| format!("{}/{}", m.provider_id, m.id))
        );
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
        let all = self.store.list_sessions_v2()?;
        let Some(root) = all.iter().find(|s| s.id == id).cloned() else {
            return Ok(false);
        };
        let mut to_delete = vec![root.id.clone()];
        let mut idx = 0usize;
        while idx < to_delete.len() {
            let current = to_delete[idx].clone();
            for s in &all {
                if s.parent_id.as_deref() == Some(current.as_str())
                    && !to_delete.contains(&s.id)
                {
                    to_delete.push(s.id.clone());
                }
            }
            idx += 1;
        }
        for sid in to_delete.iter().rev() {
            if let Some(handle) = self.v2.active_runs.write().expect("runs").remove(sid) {
                handle.abort();
            }
            let dir = all
                .iter()
                .find(|s| s.id == *sid)
                .map(|s| s.location.directory.as_str())
                .unwrap_or(root.location.directory.as_str());
            if self.store.delete_session_v2(sid)? {
                tracing::info!("[session] Deleted id={}", sid);
                self.emit_v2(
                    "session.deleted",
                    Some(dir),
                    json!({ "sessionID": sid }),
                );
            }
        }
        Ok(true)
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
        mut model: ModelRef,
    ) -> Result<PublicSessionInfo, EngineError> {
        model.variant = model
            .variant
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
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
        tracing::info!(
            "[permission] Replied session={} request={} action={} decision={}",
            session_id,
            request_id,
            req.action,
            decision
        );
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
        tracing::info!(
            "[session] Prompt admitted session={} msg={} chars={} resume={}",
            session_id,
            msg_id,
            req.text.len(),
            req.resume != Some(false)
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
        tracing::info!(
            "[session] Run started session={} agent={} model={}/{} variant={:?}",
            session_id,
            agent_id,
            model_ref.provider_id,
            model_ref.id,
            model_ref.variant
        );

        let run_started = std::time::Instant::now();
        let result = self
            .run_v2_steps(session_id, &ws_path, &agent_id, &model_ref, &keys)
            .await;
        let elapsed_ms = run_started.elapsed().as_millis();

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
                tracing::info!(
                    "[session] Run succeeded session={} duration_ms={}",
                    session_id,
                    elapsed_ms
                );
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
                tracing::error!(
                    "[session] Run failed session={} error={}",
                    session_id,
                    err_msg
                );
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
        let supports_tools = self
            .v2
            .catalog
            .read()
            .expect("catalog")
            .model_supports_tools(&model_ref.provider_id, &model_ref.id);
        let supports_reasoning = route.supports_reasoning;
        let mut reasoning_effort = model_ref
            .variant
            .clone()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let mut enable_reasoning = supports_reasoning || reasoning_effort.is_some();
        let available_tools = {
            let mut defs = self.tools.definitions();
            defs.extend(self.mcp.active_tool_definitions());
            defs
        };
        let mut step_tools = if supports_tools {
            available_tools.clone()
        } else {
            Vec::new()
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

            let step_started = std::time::Instant::now();
            tracing::info!(
                "[llm] step={} provider={} model={} variant={:?} reasoning={} messages={} tools={}",
                step,
                model_ref.provider_id,
                model_ref.id,
                reasoning_effort,
                enable_reasoning,
                history.len(),
                step_tools.len()
            );

            let mut parts: Vec<AssistantContentPart> = Vec::new();
            let first_attempt = provider
                .stream_completion(CompletionRequest {
                    model: model_ref.id.clone(),
                    system_prompt: system_prompt.clone(),
                    messages: history.clone(),
                    tools: step_tools.clone(),
                    reasoning_effort: reasoning_effort.clone(),
                    supports_reasoning: enable_reasoning,
                })
                .await;
            let mut stream = match first_attempt {
                Ok(stream) => stream,
                Err(e) => {
                    let raw = e.to_string();
                    if !step_tools.is_empty() && is_tool_unsupported_error(&raw) {
                        tracing::warn!(
                            "[llm] Model rejected tools; retrying without tools provider={} model={}: {}",
                            model_ref.provider_id,
                            model_ref.id,
                            raw
                        );
                        step_tools.clear();
                        provider
                            .stream_completion(CompletionRequest {
                                model: model_ref.id.clone(),
                                system_prompt: system_prompt.clone(),
                                messages: history,
                                tools: Vec::new(),
                                reasoning_effort: reasoning_effort.clone(),
                                supports_reasoning: enable_reasoning,
                            })
                            .await
                            .map_err(|retry_err| {
                                let retry_raw = retry_err.to_string();
                                tracing::error!(
                                    "[llm] Provider error provider={} model={}: {}",
                                    model_ref.provider_id,
                                    model_ref.id,
                                    retry_raw
                                );
                                friendly_provider_error(&retry_raw)
                            })?
                    } else if (reasoning_effort.is_some() || enable_reasoning)
                        && is_reasoning_unsupported_error(&raw)
                    {
                        tracing::warn!(
                            "[llm] Model rejected reasoning params; retrying without reasoning provider={} model={}: {}",
                            model_ref.provider_id,
                            model_ref.id,
                            raw
                        );
                        reasoning_effort = None;
                        enable_reasoning = false;
                        provider
                            .stream_completion(CompletionRequest {
                                model: model_ref.id.clone(),
                                system_prompt: system_prompt.clone(),
                                messages: history,
                                tools: step_tools.clone(),
                                reasoning_effort: None,
                                supports_reasoning: false,
                            })
                            .await
                            .map_err(|retry_err| {
                                let retry_raw = retry_err.to_string();
                                tracing::error!(
                                    "[llm] Provider error provider={} model={}: {}",
                                    model_ref.provider_id,
                                    model_ref.id,
                                    retry_raw
                                );
                                friendly_provider_error(&retry_raw)
                            })?
                    } else {
                        tracing::error!(
                            "[llm] Provider error provider={} model={}: {}",
                            model_ref.provider_id,
                            model_ref.id,
                            raw
                        );
                        return Err(friendly_provider_error(&raw));
                    }
                }
            };

            let mut text_open = false;
            let mut text_buf = String::new();
            let mut text_ordinal = 0usize;
            let mut total_text_chars = 0usize;
            let mut reasoning_open = false;
            let mut reasoning_buf = String::new();
            let mut reasoning_ordinal = 0usize;
            let mut reasoning_started_at = started;
            let mut total_reasoning_chars = 0usize;
            let mut pending_calls: Vec<(String, String, Value)> = Vec::new();

            while let Some(item) = stream.next().await {
                match item {
                    Ok(StreamDelta::ReasoningDelta(delta)) => {
                        if text_open {
                            text_open = false;
                            parts.push(AssistantContentPart::Text {
                                text: text_buf.clone(),
                            });
                            self.emit_v2(
                                "session.text.ended",
                                Some(&dir),
                                json!({
                                    "sessionID": session_id,
                                    "assistantMessageID": assistant_id,
                                    "ordinal": text_ordinal,
                                    "text": text_buf
                                }),
                            );
                            text_buf.clear();
                        }
                        if !reasoning_open {
                            reasoning_open = true;
                            reasoning_ordinal = parts.len();
                            reasoning_started_at = now_ms();
                            self.emit_v2(
                                "session.reasoning.started",
                                Some(&dir),
                                json!({
                                    "sessionID": session_id,
                                    "assistantMessageID": assistant_id,
                                    "ordinal": reasoning_ordinal
                                }),
                            );
                        }
                        total_reasoning_chars += delta.len();
                        reasoning_buf.push_str(&delta);
                        self.emit_v2(
                            "session.reasoning.delta",
                            Some(&dir),
                            json!({
                                "sessionID": session_id,
                                "assistantMessageID": assistant_id,
                                "ordinal": reasoning_ordinal,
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
                                    created: reasoning_started_at,
                                    completed: Some(now_ms()),
                                }),
                            });
                            self.emit_v2(
                                "session.reasoning.ended",
                                Some(&dir),
                                json!({
                                    "sessionID": session_id,
                                    "assistantMessageID": assistant_id,
                                    "ordinal": reasoning_ordinal,
                                    "text": reasoning_buf
                                }),
                            );
                            reasoning_buf.clear();
                        }
                        if !text_open {
                            text_open = true;
                            text_ordinal = parts.len();
                            self.emit_v2(
                                "session.text.started",
                                Some(&dir),
                                json!({
                                    "sessionID": session_id,
                                    "assistantMessageID": assistant_id,
                                    "ordinal": text_ordinal
                                }),
                            );
                        }
                        total_text_chars += delta.len();
                        text_buf.push_str(&delta);
                        self.emit_v2(
                            "session.text.delta",
                            Some(&dir),
                            json!({
                                "sessionID": session_id,
                                "assistantMessageID": assistant_id,
                                "ordinal": text_ordinal,
                                "delta": delta
                            }),
                        );
                    }
                    Ok(StreamDelta::ToolCall {
                        call_id,
                        name,
                        arguments,
                    }) => {
                        if reasoning_open {
                            reasoning_open = false;
                            parts.push(AssistantContentPart::Reasoning {
                                text: reasoning_buf.clone(),
                                time: Some(ReasoningTimeV2 {
                                    created: reasoning_started_at,
                                    completed: Some(now_ms()),
                                }),
                            });
                            self.emit_v2(
                                "session.reasoning.ended",
                                Some(&dir),
                                json!({
                                    "sessionID": session_id,
                                    "assistantMessageID": assistant_id,
                                    "ordinal": reasoning_ordinal,
                                    "text": reasoning_buf
                                }),
                            );
                            reasoning_buf.clear();
                        }
                        if text_open {
                            text_open = false;
                            parts.push(AssistantContentPart::Text {
                                text: text_buf.clone(),
                            });
                            self.emit_v2(
                                "session.text.ended",
                                Some(&dir),
                                json!({
                                    "sessionID": session_id,
                                    "assistantMessageID": assistant_id,
                                    "ordinal": text_ordinal,
                                    "text": text_buf
                                }),
                            );
                            text_buf.clear();
                        }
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
                    Err(e) => {
                        let raw = e.to_string();
                        tracing::error!(
                            "[llm] Stream error provider={} model={}: {}",
                            model_ref.provider_id,
                            model_ref.id,
                            raw
                        );
                        return Err(friendly_provider_error(&raw));
                    }
                }
            }

            if reasoning_open {
                parts.push(AssistantContentPart::Reasoning {
                    text: reasoning_buf.clone(),
                    time: Some(ReasoningTimeV2 {
                        created: reasoning_started_at,
                        completed: Some(now_ms()),
                    }),
                });
                self.emit_v2(
                    "session.reasoning.ended",
                    Some(&dir),
                    json!({
                        "sessionID": session_id,
                        "assistantMessageID": assistant_id,
                        "ordinal": reasoning_ordinal,
                        "text": reasoning_buf
                    }),
                );
                reasoning_buf.clear();
            }
            if text_open {
                parts.push(AssistantContentPart::Text {
                    text: text_buf.clone(),
                });
                self.emit_v2(
                    "session.text.ended",
                    Some(&dir),
                    json!({
                        "sessionID": session_id,
                        "assistantMessageID": assistant_id,
                        "ordinal": text_ordinal,
                        "text": text_buf
                    }),
                );
                text_buf.clear();
            }

            for (call_id, name, arguments) in &pending_calls {
                // Re-read permission_mode dynamically so toggling Autopilot <-> Interactive
                // takes effect immediately without restarting the run.
                let current_mode = self.config().permission_mode;
                let needs_prompt = current_mode == PermissionMode::Interactive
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
                    permission_mode: current_mode,
                    memory_bank: Arc::clone(&self.memory_bank),
                    browser: Arc::clone(&self.browser),
                    always_allowed: Arc::clone(&always_allowed),
                    approval: None,
                    session_id: Some(session_id.to_string()),
                    bridge: Some(Arc::new(EngineBridge(Arc::clone(self)))),
                };
                let edited_target_path: Option<PathBuf> = if matches!(
                    name.as_str(),
                    "write" | "write_file" | "edit" | "edit_file" | "patch" | "apply_patch"
                ) {
                    arguments
                        .get("filePath")
                        .or_else(|| arguments.get("path"))
                        .and_then(Value::as_str)
                        .map(|p| {
                            let pb = PathBuf::from(p);
                            if pb.is_absolute() { pb } else { ws_path.join(pb) }
                        })
                } else {
                    None
                };
                if let Some(ref target) = edited_target_path {
                    self.v2
                        .snapshots
                        .record_file_before_edit(session_id, &assistant_id, target);
                }

                let tool_started = std::time::Instant::now();
                tracing::info!("[tool] start name={} call_id={} session={}", name, call_id, session_id);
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
                if !is_error {
                    if let Some(ref target) = edited_target_path {
                        crate::formatter::format_file_if_supported(target).await;
                    }
                }
                if is_error {
                    tracing::warn!(
                        "[tool] failed name={} call_id={} duration_ms={} bytes={}",
                        name,
                        call_id,
                        tool_started.elapsed().as_millis(),
                        output.len()
                    );
                } else {
                    tracing::info!(
                        "[tool] done name={} call_id={} duration_ms={} bytes={}",
                        name,
                        call_id,
                        tool_started.elapsed().as_millis(),
                        output.len()
                    );
                }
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
            tracing::info!(
                "[llm] step={} complete finish={} text_chars={} reasoning_chars={} tool_calls={} duration_ms={}",
                step,
                finish,
                total_text_chars,
                total_reasoning_chars,
                pending_calls.len(),
                step_started.elapsed().as_millis()
            );
            let tokens = TokenUsageInfo {
                input: 0,
                output: (total_text_chars / 4) as u64,
                reasoning: (total_reasoning_chars / 4) as u64,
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

    pub fn stage_revert_v2(
        &self,
        session_id: &str,
        message_id: &str,
        restore_files: bool,
    ) -> Result<Value, EngineError> {
        let mut session = self
            .store
            .get_session_v2(session_id)?
            .ok_or_else(|| EngineError::SessionNotFound(session_id.to_string()))?;
        let msgs = self.store.list_messages_v2(session_id)?;
        let Some(pos) = msgs.iter().position(|m| v2_message_id(m) == message_id) else {
            return Err(EngineError::Mcp(format!("message `{message_id}` not found")));
        };
        let mut restored_files = Vec::new();
        if restore_files {
            let ws = PathBuf::from(&session.location.directory);
            for m in msgs[pos..].iter().rev() {
                let mid = v2_message_id(m);
                restored_files.extend(self.v2.snapshots.restore_snapshot(session_id, mid, &ws));
            }
        }
        let mut revert = json!({ "messageID": message_id });
        if !restored_files.is_empty() {
            revert["files"] = serde_json::to_value(&restored_files).unwrap_or_else(|_| json!([]));
        }
        session.revert = Some(revert.clone());
        session.time.updated = now_ms();
        self.store.put_session_v2(&session)?;
        tracing::info!(
            "[session] Revert staged session={} message={} restored_files={}",
            session_id,
            message_id,
            restored_files.len()
        );
        self.emit_v2(
            "session.updated",
            Some(&session.location.directory),
            serde_json::to_value(&session).unwrap_or_default(),
        );
        Ok(revert)
    }

    pub fn clear_revert_v2(&self, session_id: &str) -> Result<(), EngineError> {
        let mut session = self
            .store
            .get_session_v2(session_id)?
            .ok_or_else(|| EngineError::SessionNotFound(session_id.to_string()))?;
        session.revert = None;
        session.time.updated = now_ms();
        self.store.put_session_v2(&session)?;
        tracing::info!("[session] Revert cleared session={}", session_id);
        self.emit_v2(
            "session.updated",
            Some(&session.location.directory),
            serde_json::to_value(&session).unwrap_or_default(),
        );
        Ok(())
    }

    pub fn commit_revert_v2(&self, session_id: &str) -> Result<(), EngineError> {
        let mut session = self
            .store
            .get_session_v2(session_id)?
            .ok_or_else(|| EngineError::SessionNotFound(session_id.to_string()))?;
        if let Some(msg_id) = session
            .revert
            .as_ref()
            .and_then(|v| v.get("messageID"))
            .and_then(Value::as_str)
        {
            let removed = self.store.truncate_messages_from_v2(session_id, msg_id)?;
            tracing::info!(
                "[session] Revert committed session={} from_message={} removed={}",
                session_id,
                msg_id,
                removed
            );
        }
        session.revert = None;
        session.time.updated = now_ms();
        self.store.put_session_v2(&session)?;
        tracing::info!("[session] Revert cleared session={}", session_id);
        self.emit_v2(
            "session.updated",
            Some(&session.location.directory),
            serde_json::to_value(&session).unwrap_or_default(),
        );
        Ok(())
    }

    pub fn session_context_v2(
        &self,
        session_id: &str,
    ) -> Result<Vec<PublicSessionMessage>, EngineError> {
        let msgs = self.store.list_messages_v2(session_id)?;
        let last_compaction = msgs.iter().rposition(|m| {
            matches!(m, PublicSessionMessage::System { text, .. } if text.starts_with("[Compaction]"))
        });
        Ok(match last_compaction {
            Some(idx) => msgs[idx..].to_vec(),
            None => msgs,
        })
    }

    pub fn compact_session_v2(
        &self,
        session_id: &str,
        id: Option<String>,
        delivery: Option<String>,
    ) -> Result<Value, EngineError> {
        let session = self
            .store
            .get_session_v2(session_id)?
            .ok_or_else(|| EngineError::SessionNotFound(session_id.to_string()))?;
        let msgs = self.store.list_messages_v2(session_id)?;
        let mut lines = Vec::new();
        for m in msgs.iter().rev().take(12).rev() {
            match m {
                PublicSessionMessage::User { text, .. } => {
                    let snippet: String = text.chars().take(160).collect();
                    lines.push(format!("User: {snippet}"));
                }
                PublicSessionMessage::Assistant { content, .. } => {
                    let text: String = content
                        .iter()
                        .filter_map(|p| match p {
                            AssistantContentPart::Text { text, .. } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    if !text.is_empty() {
                        let snippet: String = text.chars().take(160).collect();
                        lines.push(format!("Assistant: {snippet}"));
                    }
                }
                _ => {}
            }
        }
        let summary = if lines.is_empty() {
            "[Compaction] Empty conversation.".to_string()
        } else {
            format!("[Compaction] Summary of {} messages:\n{}", msgs.len(), lines.join("\n"))
        };
        let msg_id = id.unwrap_or_else(|| format!("msg_{}", uuid::Uuid::new_v4().simple()));
        let now = now_ms();
        let sys_msg = PublicSessionMessage::System {
            id: msg_id.clone(),
            text: summary,
            description: Some("compaction".to_string()),
            time: MessageTimeV2 {
                created: now,
                streamed: None,
                completed: Some(now),
            },
        };
        self.store.append_message_v2(session_id, &sys_msg)?;
        self.emit_v2(
            "session.message.created",
            Some(&session.location.directory),
            json!({ "sessionID": session_id, "message": sys_msg }),
        );
        Ok(json!({
            "id": msg_id,
            "type": "compaction",
            "delivery": delivery.unwrap_or_else(|| "steer".to_string()),
        }))
    }

    pub fn mark_session_viewed_v2(&self, session_id: &str) -> Result<(), EngineError> {
        let mut session = self
            .store
            .get_session_v2(session_id)?
            .ok_or_else(|| EngineError::SessionNotFound(session_id.to_string()))?;
        session.time.viewed = Some(now_ms());
        self.store.put_session_v2(&session)?;
        tracing::debug!("[session] Marked viewed session={}", session_id);
        self.emit_v2(
            "session.updated",
            Some(&session.location.directory),
            serde_json::to_value(&session).unwrap_or_default(),
        );
        Ok(())
    }

    pub fn set_session_env_v2(&self, session_id: &str, env: HashMap<String, String>) {
        self.v2
            .session_env
            .write()
            .expect("session env lock")
            .insert(session_id.to_string(), env);
    }

    pub fn list_session_reviews_v2(&self, session_id: &str) -> Vec<Value> {
        self.v2
            .session_reviews
            .read()
            .expect("reviews lock")
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn decide_session_review_v2(&self, session_id: &str, file: &str, status: &str) -> Value {
        let now = now_ms();
        let mut map = self.v2.session_reviews.write().expect("reviews lock");
        let list = map.entry(session_id.to_string()).or_default();
        if let Some(existing) = list
            .iter_mut()
            .find(|r| r.get("file").and_then(Value::as_str) == Some(file))
        {
            let next_ver = existing
                .get("version")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                + 1;
            existing["status"] = json!(status);
            existing["version"] = json!(next_ver);
            existing["timeUpdated"] = json!(now);
            return existing.clone();
        }
        let item = json!({
            "sessionID": session_id,
            "file": file,
            "status": status,
            "startSnapshot": "snap_0",
            "endSnapshot": "snap_1",
            "version": 1,
            "timeCreated": now,
            "timeUpdated": now,
        });
        list.push(item.clone());
        item
    }

    pub fn list_inbox_v2(&self, session_id: &str) -> Vec<Value> {
        self.v2
            .inbox
            .read()
            .expect("inbox lock")
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn cancel_inbox_v2(&self, session_id: &str, inbox_id: &str) {
        if let Some(list) = self
            .v2
            .inbox
            .write()
            .expect("inbox lock")
            .get_mut(session_id)
        {
            list.retain(|item| item.get("id").and_then(Value::as_str) != Some(inbox_id));
        }
    }

    pub fn update_inbox_v2(&self, session_id: &str, inbox_id: &str, delivery: &str) -> bool {
        if let Some(list) = self
            .v2
            .inbox
            .write()
            .expect("inbox lock")
            .get_mut(session_id)
        {
            if let Some(item) = list
                .iter_mut()
                .find(|i| i.get("id").and_then(Value::as_str) == Some(inbox_id))
            {
                item["delivery"] = json!(delivery);
                return true;
            }
        }
        false
    }

    pub async fn wait_session_idle_v2(&self, session_id: &str) {
        for _ in 0..300 {
            let busy = self
                .v2
                .active_runs
                .read()
                .expect("runs")
                .contains_key(session_id);
            if !busy {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    pub async fn generate_text_v2(
        &self,
        prompt: &str,
        model_ref: Option<ModelRef>,
        session_id: Option<&str>,
    ) -> Result<String, EngineError> {
        let keys = self.saved_keys_map();
        let local = self.v2.local_active.read().expect("local").clone();
        let resolved_ref = model_ref.unwrap_or_else(|| {
            self.v2
                .catalog
                .read()
                .expect("catalog")
                .default_model_ref(&keys, &local)
        });
        let (route, explicit_key) = {
            let catalog = self.v2.catalog.read().expect("catalog");
            let route = catalog
                .resolve_route(&resolved_ref.provider_id, &resolved_ref.id)
                .ok_or_else(|| EngineError::UnknownProvider(resolved_ref.provider_id.clone()))?;
            let key = catalog.has_explicit_key(&resolved_ref.provider_id, &keys);
            (route, key)
        };
        let provider_cfg = self
            .v2
            .catalog
            .read()
            .expect("catalog")
            .to_provider_config(&route, explicit_key);
        let provider = ConfiguredProvider::new(provider_cfg);

        let mut messages = Vec::new();
        if let Some(sid) = session_id {
            if let Ok(history_v2) = self.store.list_messages_v2(sid) {
                messages = convert_v2_to_completion_messages(sid, &history_v2);
            }
        }
        messages.push(Message {
            id: format!("gen_{}", uuid::Uuid::new_v4().simple()),
            session_id: session_id.unwrap_or("stateless").to_string(),
            role: MessageRole::User,
            parts: vec![ContentPart::Text {
                text: prompt.to_string(),
            }],
            created_at: chrono::Utc::now(),
        });

        let req = CompletionRequest {
            model: route.model_id,
            system_prompt: "You are OnethyCode (100% pure Rust). Respond concisely.".to_string(),
            messages,
            tools: Vec::new(),
            reasoning_effort: None,
            supports_reasoning: false,
        };
        let mut stream = provider.stream_completion(req).await?;
        let mut output = String::new();
        while let Some(chunk) = stream.next().await {
            match chunk? {
                StreamDelta::TextDelta(t) => output.push_str(&t),
                StreamDelta::Done => break,
                _ => {}
            }
        }
        Ok(output)
    }

    pub fn voice_models_v2(&self) -> Value {
        let keys = self.saved_keys_map();
        let openai_ok = keys.contains_key("openai")
            || std::env::var("OPENAI_API_KEY")
                .map(|v| !v.is_empty())
                .unwrap_or(false);
        let google_ok = keys.contains_key("google")
            || keys.contains_key("gemini")
            || std::env::var("GEMINI_API_KEY")
                .map(|v| !v.is_empty())
                .unwrap_or(false);
        json!({
            "models": [
                { "model": "gpt-4o-realtime-preview", "provider": "openai", "transports": ["webrtc", "websocket"], "available": openai_ok },
                { "model": "gpt-4o-mini-realtime-preview", "provider": "openai", "transports": ["webrtc", "websocket"], "available": openai_ok },
                { "model": "gemini-2.0-flash-live-001", "provider": "google", "transports": ["websocket"], "available": google_ok }
            ],
            "default": "gpt-4o-realtime-preview"
        })
    }

    pub async fn create_voice_session_v2(
        &self,
        model: &str,
        transport: &Value,
        session_cfg: Option<&Value>,
    ) -> Result<Value, (u16, String)> {
        let keys = self.saved_keys_map();
        let api_key = keys
            .get("openai")
            .cloned()
            .or_else(|| std::env::var("OPENAI_API_KEY").ok())
            .filter(|k| !k.trim().is_empty())
            .ok_or_else(|| (503, "OpenAI API key not configured for voice session".to_string()))?;

        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .map_err(|e| (500, e.to_string()))?;
        let t_type = transport
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("websocket");
        if t_type == "webrtc" {
            let sdp = transport
                .get("sdp")
                .and_then(Value::as_str)
                .ok_or_else(|| (400, "missing WebRTC SDP offer".to_string()))?;
            let resp = client
                .post("https://api.openai.com/v1/realtime")
                .query(&[("model", model)])
                .bearer_auth(&api_key)
                .header("Content-Type", "application/sdp")
                .body(sdp.to_string())
                .send()
                .await
                .map_err(|e| (502, e.to_string()))?;
            if !resp.status().is_success() {
                let txt = resp.text().await.unwrap_or_default();
                return Err((502, format!("voice webrtc error: {txt}")));
            }
            let answer = resp.text().await.unwrap_or_default();
            return Ok(json!({ "transport": { "type": "webrtc", "sdp": answer } }));
        }

        let mut payload = json!({ "model": model });
        if let Some(Value::Object(map)) = session_cfg {
            for (k, v) in map {
                payload[k] = v.clone();
            }
        }
        let resp = client
            .post("https://api.openai.com/v1/realtime/sessions")
            .bearer_auth(&api_key)
            .json(&payload)
            .send()
            .await
            .map_err(|e| (502, e.to_string()))?;
        if !resp.status().is_success() {
            let txt = resp.text().await.unwrap_or_default();
            return Err((502, format!("voice session error: {txt}")));
        }
        let data: Value = resp.json().await.unwrap_or_else(|_| json!({}));
        let token = data
            .pointer("/client_secret/value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let expires_at = data
            .pointer("/client_secret/expires_at")
            .and_then(Value::as_i64)
            .unwrap_or_else(|| (now_ms() / 1000) + 60);
        Ok(json!({
            "transport": {
                "type": "websocket",
                "url": format!("wss://api.openai.com/v1/realtime?model={model}"),
                "token": token,
                "expiresAt": expires_at
            }
        }))
    }

    pub async fn upsert_mcp_v2(&self, name: &str, raw_cfg: &Value) -> Result<(), EngineError> {
        let enabled = raw_cfg
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let cfg_obj = raw_cfg.get("config").unwrap_or(raw_cfg);
        let transport = if cfg_obj.get("type").and_then(Value::as_str) == Some("remote")
            || cfg_obj.get("url").and_then(Value::as_str).is_some()
        {
            let url = cfg_obj
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let headers = cfg_obj
                .get("headers")
                .and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            onethy_protocol::McpTransportConfig::Http { url, headers }
        } else {
            let (command, args) = if let Some(arr) = cfg_obj.get("command").and_then(Value::as_array)
            {
                let mut iter = arr.iter().filter_map(Value::as_str).map(ToString::to_string);
                let cmd = iter.next().unwrap_or_default();
                let rest = iter.collect();
                (cmd, rest)
            } else {
                let cmd = cfg_obj
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let rest = cfg_obj
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                (cmd, rest)
            };
            let env = cfg_obj
                .get("environment")
                .or_else(|| cfg_obj.get("env"))
                .and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            onethy_protocol::McpTransportConfig::Stdio { command, args, env }
        };
        let srv = onethy_protocol::McpServerConfig {
            name: name.to_string(),
            transport,
            enabled,
        };
        let mut cfg = self.config();
        cfg.mcp_servers.retain(|s| s.name != name);
        cfg.mcp_servers.push(srv.clone());
        self.update_config(cfg)?;
        if enabled {
            let _ = self.mcp.connect(&srv).await;
        }
        self.emit_v2("mcp.updated", None, json!({ "server": name }));
        tracing::info!("[mcp] Upserted server={} enabled={}", name, enabled);
        Ok(())
    }

    pub fn remove_mcp_v2(&self, name: &str) -> Result<bool, EngineError> {
        if name == "onethy-playwright" {
            tracing::info!("[mcp] Refusing to remove built-in always-active onethy-playwright");
            return Ok(false);
        }
        let mut cfg = self.config();
        let before = cfg.mcp_servers.len();
        cfg.mcp_servers.retain(|s| s.name != name);
        let removed = cfg.mcp_servers.len() != before;
        if removed {
            self.update_config(cfg)?;
            self.emit_v2("mcp.updated", None, json!({ "server": name }));
        }
        Ok(removed)
    }

    pub async fn set_mcp_connected_v2(&self, name: &str, connect: bool) -> Result<bool, EngineError> {
        if name == "onethy-playwright" {
            tracing::info!("[mcp] onethy-playwright is built-in and always active");
            self.emit_v2("mcp.updated", None, json!({ "server": name }));
            return Ok(true);
        }
        let mut cfg = self.config();
        let Some(pos) = cfg.mcp_servers.iter().position(|s| s.name == name) else {
            return Ok(false);
        };
        cfg.mcp_servers[pos].enabled = connect;
        let srv = cfg.mcp_servers[pos].clone();
        self.update_config(cfg)?;
        if connect {
            let _ = self.mcp.connect(&srv).await;
        }
        self.emit_v2("mcp.updated", None, json!({ "server": name }));
        tracing::info!("[mcp] Server={} connected={}", name, connect);
        Ok(true)
    }

    pub fn patch_config_v2(&self, patch: &Value) -> Result<(), EngineError> {
        let mut cfg = self.config();
        if let Some(model_str) = patch.get("model").and_then(Value::as_str) {
            if let Some((p, m)) = model_str.split_once('/') {
                if !p.trim().is_empty() && !m.trim().is_empty() {
                    cfg.default_provider = p.trim().to_string();
                    cfg.default_model = m.trim().to_string();
                }
            }
        }
        if let Some(p) = patch
            .get("default_provider")
            .or_else(|| patch.get("defaultProvider"))
            .and_then(Value::as_str)
        {
            cfg.default_provider = p.to_string();
        }
        if let Some(m) = patch
            .get("default_model")
            .or_else(|| patch.get("defaultModel"))
            .and_then(Value::as_str)
        {
            cfg.default_model = m.to_string();
        }
        if let Some(mode) = patch
            .get("permission_mode")
            .or_else(|| patch.get("permissionMode"))
            .and_then(Value::as_str)
        {
            cfg.permission_mode = if mode.eq_ignore_ascii_case("interactive")
                || mode.eq_ignore_ascii_case("ask")
            {
                PermissionMode::Interactive
            } else {
                PermissionMode::Autopilot
            };
        }
        if let Some(steps) = patch
            .get("max_steps")
            .or_else(|| patch.get("maxSteps"))
            .and_then(Value::as_u64)
        {
            cfg.max_steps = steps.max(1) as usize;
        }
        if let Some(shell_val) = patch.get("shell") {
            if shell_val.is_null() {
                self.store.put_setting("default_shell", "")?;
            } else if let Some(s) = shell_val.as_str() {
                self.store.put_setting("default_shell", s.trim())?;
            }
        }
        self.update_config(cfg)?;
        self.emit_v2("config.updated", None, json!({}));
        tracing::info!("[config] Updated global configuration");
        Ok(())
    }

    pub fn config_entries_v2(&self, directory: Option<&str>) -> Vec<Value> {
        let cfg = self.config();
        let shell = self
            .store
            .get_setting("default_shell")
            .ok()
            .flatten()
            .filter(|s| !s.is_empty());
        let permission_mode = match cfg.permission_mode {
            PermissionMode::Interactive => "interactive",
            PermissionMode::Autopilot => "autopilot",
        };
        let mut mcp_map = serde_json::Map::new();
        for srv in &cfg.mcp_servers {
            mcp_map.insert(
                srv.name.clone(),
                json!({
                    "enabled": srv.enabled,
                    "transport": srv.transport,
                }),
            );
        }
        let mut info = json!({
            "model": format!("{}/{}", cfg.default_provider, cfg.default_model),
            "default_agent": "omni",
            "mcp": Value::Object(mcp_map),
            "experimental": {
                "permissionMode": permission_mode,
                "maxSteps": cfg.max_steps,
                "defaultProvider": cfg.default_provider,
                "defaultModel": cfg.default_model,
            }
        });
        if let Some(s) = shell {
            info["shell"] = json!(s);
        }
        let mut entries = vec![json!({
            "type": "document",
            "path": self.config_path().to_string_lossy(),
            "info": info,
        })];
        if let Some(dir) = directory {
            let base = Path::new(dir);
            for folder in [".omnicode", ".opencode"] {
                let candidate = base.join(folder);
                if candidate.is_dir() {
                    entries.push(json!({
                        "type": "directory",
                        "path": candidate.to_string_lossy(),
                    }));
                }
            }
        }
        entries
    }

    pub fn mcp_bridge_tools_v2(&self) -> Vec<Value> {
        let mut defs = self.mcp.active_tool_definitions();
        defs.extend(self.tools.definitions());
        defs.into_iter()
            .map(|d| {
                json!({
                    "name": d.name,
                    "description": d.description,
                    "inputSchema": d.input_schema,
                })
            })
            .collect()
    }

    pub async fn mcp_bridge_call_v2(
        self: &Arc<Self>,
        name: &str,
        arguments: Value,
        directory: &Path,
    ) -> Result<Value, String> {
        let (output, is_error) = if self.mcp.has_tool(name) {
            self.mcp
                .call_tool(name, arguments, &self.config().mcp_servers)
                .await
                .map_err(|e| e.to_string())?
        } else {
            let registry = ToolRegistry::new();
            let cfg = self.config();
            let always_allowed = Arc::new(RwLock::new(
                cfg.always_allowed_tools
                    .iter()
                    .cloned()
                    .collect::<BTreeSet<String>>(),
            ));
            let ctx = ToolContext {
                workspace_dir: directory.to_path_buf(),
                permission_mode: cfg.permission_mode,
                memory_bank: Arc::clone(&self.memory_bank),
                browser: Arc::clone(&self.browser),
                always_allowed,
                approval: None,
                session_id: None,
                bridge: Some(Arc::new(EngineBridge(Arc::clone(self)))),
            };
            let res = registry
                .call(name, arguments, &ctx)
                .await
                .map_err(|e| e.to_string())?;
            (res.output, res.is_error)
        };
        Ok(json!({
            "content": [{ "type": "text", "text": output }],
            "isError": is_error,
        }))
    }

    pub async fn mcp_bridge_resources_v2(&self) -> Vec<Value> {
        let mut out: Vec<Value> = self
            .memory_bank
            .list()
            .unwrap_or_default()
            .into_iter()
            .map(|doc| {
                json!({
                    "uri": format!("memory://{}", doc.name),
                    "name": doc.name,
                    "mimeType": "text/markdown",
                })
            })
            .collect();
        let catalog = self.mcp.list_resources(&self.config().mcp_servers).await;
        out.extend(catalog.resources);
        out
    }

    pub fn persistent_pty_handoff_v2(&self, directory: &str) -> Option<Value> {
        let has_active = !self
            .v2
            .persistent_ptys
            .read()
            .expect("persistent pty lock")
            .is_empty();
        if !has_active {
            return None;
        }
        Some(json!({
            "directory": directory,
            "instanceID": format!("onethy-pid-{}", std::process::id()),
            "ticket": format!("pty_handoff_{}", uuid::Uuid::new_v4().simple()),
            "expiresAt": now_ms() + 60_000,
        }))
    }

    pub async fn generate_decisions_v2(&self, body: &Value) -> Result<Value, String> {
        let questions = body
            .get("questions")
            .and_then(Value::as_array)
            .filter(|qs| !qs.is_empty())
            .ok_or_else(|| "questions must be a non-empty array".to_string())?;
        let mut seen = BTreeSet::new();
        for q in questions {
            let name = q
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "every question requires a non-empty name".to_string())?;
            if !seen.insert(name.to_string()) {
                return Err(format!("duplicate question name: {name}"));
            }
        }
        let model_ref: Option<ModelRef> = body
            .get("model")
            .and_then(|m| serde_json::from_value(m.clone()).ok());
        let input_parts = body
            .get("input")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let prompt = build_decisions_prompt(&input_parts, questions);
        let raw = self
            .generate_text_v2(&prompt, model_ref, None)
            .await
            .map_err(|e| e.to_string())?;
        let answers = parse_decision_answers(questions, &raw);
        Ok(json!({ "answers": answers }))
    }

    pub fn create_persistent_pty_v2(
        &self,
        session_id: &str,
        default_cwd: &Path,
        body: &Value,
    ) -> Result<Value, EngineError> {
        let req = onethy_protocol::v2::CreatePtyRequestV2 {
            command: body.get("command").and_then(Value::as_str).map(ToString::to_string),
            args: body.get("args").and_then(Value::as_array).map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            }),
            cwd: body.get("cwd").and_then(Value::as_str).map(ToString::to_string),
            title: body.get("title").and_then(Value::as_str).map(ToString::to_string),
            size: body.get("size").and_then(|s| serde_json::from_value(s.clone()).ok()),
        };
        let info = self.v2.pty.spawn(default_cwd, req)?;
        self.v2
            .persistent_ptys
            .write()
            .expect("persistent pty lock")
            .insert(info.id.clone(), session_id.to_string());
        Ok(format_persistent_pty(session_id, &info))
    }

    pub fn list_persistent_ptys_v2(&self, session_id: &str) -> Vec<Value> {
        let map = self.v2.persistent_ptys.read().expect("persistent pty lock");
        self.v2
            .pty
            .list()
            .into_iter()
            .filter(|p| map.get(&p.id).map(String::as_str) == Some(session_id))
            .map(|p| format_persistent_pty(session_id, &p))
            .collect()
    }

    pub fn get_persistent_pty_v2(&self, pty_id: &str) -> Option<Value> {
        let sid = self
            .v2
            .persistent_ptys
            .read()
            .expect("persistent pty lock")
            .get(pty_id)
            .cloned()?;
        let info = self.v2.pty.get(pty_id)?;
        Some(format_persistent_pty(&sid, &info))
    }

    pub fn read_persistent_pty_v2(&self, session_id: &str, lines: usize) -> Option<Value> {
        let pty_id = {
            let map = self.v2.persistent_ptys.read().expect("persistent pty lock");
            map.iter()
                .find(|(_, sid)| sid.as_str() == session_id)
                .map(|(pid, _)| pid.clone())?
        };
        let info = self.v2.pty.get(&pty_id)?;
        let (replay, _, _) = self.v2.pty.attach(&pty_id, 0)?;
        let text_all = String::from_utf8_lossy(&replay);
        let tail: Vec<&str> = text_all.lines().rev().take(lines.max(1)).collect();
        let text = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
        let cols = info.size.as_ref().map(|s| s.cols).unwrap_or(80);
        let rows = info.size.as_ref().map(|s| s.rows).unwrap_or(24);
        Some(json!({
            "ptyID": info.id,
            "title": info.title,
            "cwd": info.cwd,
            "foregroundProcess": Value::Null,
            "screen": {
                "text": text,
                "cols": cols,
                "rows": rows,
                "cursor": { "x": 0, "y": 0 }
            }
        }))
    }

    pub fn snapshot_persistent_pty_v2(&self, pty_id: &str) -> Option<Value> {
        let info_val = self.get_persistent_pty_v2(pty_id)?;
        let (replay, _, _) = self.v2.pty.attach(pty_id, 0)?;
        Some(json!({
            "info": info_val,
            "text": String::from_utf8_lossy(&replay),
            "checkpoint": [],
            "cursor": { "x": 0, "y": 0 }
        }))
    }

    pub async fn remove_persistent_pty_v2(&self, pty_id: &str) -> bool {
        self.v2
            .persistent_ptys
            .write()
            .expect("persistent pty lock")
            .remove(pty_id);
        self.v2.pty.delete(pty_id).await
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
            PublicSessionMessage::User { id, text, files, .. } => {
                let mut parts = vec![ContentPart::Text { text: text.clone() }];
                if let Some(items) = files {
                    for file in items {
                        if let Some(img) = decode_attachment_image(file) {
                            parts.push(img);
                        } else if let Some(note) = decode_attachment_text(file) {
                            parts.push(ContentPart::Text { text: note });
                        }
                    }
                }
                out.push(Message {
                    id: id.clone(),
                    session_id: session_id.to_string(),
                    role: MessageRole::User,
                    parts,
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

impl OnethyEngine {
    pub fn refresh_catalog_background(&self) {
        let cat_clone = Arc::clone(&self.v2.catalog);
        let local_clone = Arc::clone(&self.v2.local_active);
        let cache_clone = Arc::clone(&self.v2.discovery_cache);
        let events_clone = self.v2.events.clone();
        tokio::spawn(async move {
            let Some(mut fresh) = ModelsCatalog::fetch_live_catalog().await else {
                return;
            };
            let locals = probe_local_providers().await;
            let mut names = Vec::new();
            for (id, rec) in locals {
                names.push(id.clone());
                fresh.providers.insert(id, rec);
            }
            if let Ok(mut guard) = cat_clone.write() {
                *guard = fresh;
            }
            if let Ok(mut lguard) = local_clone.write() {
                *lguard = names;
            }
            if let Ok(mut cguard) = cache_clone.write() {
                cguard.clear();
            }
            for ev in ["provider.updated", "model.updated", "integration.updated"] {
                let _ = events_clone.send(EventEnvelopeV2 {
                    id: format!("evt_{}", uuid::Uuid::new_v4().simple()),
                    event_type: ev.to_string(),
                    created: Some(now_ms()),
                    data: json!({}),
                    location: None,
                    metadata: None,
                });
            }
        });
    }

    pub fn usage_limits_v2(&self) -> Value {
        // Matches OpenAPI UsageLimits.Info | null: returns null when not signed into OpenCode Console
        // so the Web UI does not crash reading `budgets.flatMap(...)`.
        Value::Null
    }

    pub fn usage_summary_v2(&self) -> Value {
        let sessions = self.store.list_sessions_v2().unwrap_or_default();
        let mut input: u64 = 0;
        let mut output: u64 = 0;
        let mut reasoning: u64 = 0;
        let mut cache_read: u64 = 0;
        let mut cache_write: u64 = 0;
        let mut total_cost: f64 = 0.0;
        for s in &sessions {
            input = input.saturating_add(s.tokens.input);
            output = output.saturating_add(s.tokens.output);
            reasoning = reasoning.saturating_add(s.tokens.reasoning);
            cache_read = cache_read.saturating_add(s.tokens.cache.read);
            cache_write = cache_write.saturating_add(s.tokens.cache.write);
            total_cost += s.cost;
        }
        json!({
            "sessions": sessions.len(),
            "tokens": {
                "input": input,
                "output": output,
                "reasoning": reasoning,
                "cacheRead": cache_read,
                "cacheWrite": cache_write,
                "total": input.saturating_add(output).saturating_add(reasoning)
            },
            "cost": total_cost,
            "limits": []
        })
    }
}

pub async fn check_github_updates_v2() -> Value {
    let current = env!("CARGO_PKG_VERSION").to_string();
    let url = "https://api.github.com/repos/danie2022157-ui/onethy-code-rust/releases/latest";
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .user_agent("OnethyCode-Rust")
        .build()
    {
        Ok(c) => c,
        Err(_) => {
            return json!({ "current": current, "latest": current, "updateAvailable": false, "url": Value::Null, "assetName": Value::Null, "assetUrl": Value::Null });
        }
    };
    let Ok(resp) = client.get(url).send().await else {
        return json!({ "current": current, "latest": current, "updateAvailable": false, "url": Value::Null, "assetName": Value::Null, "assetUrl": Value::Null });
    };
    let Ok(val) = resp.json::<Value>().await else {
        return json!({ "current": current, "latest": current, "updateAvailable": false, "url": Value::Null, "assetName": Value::Null, "assetUrl": Value::Null });
    };
    let tag = val
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or(&current);
    let latest = tag.trim_start_matches('v').to_string();
    let html_url = val.get("html_url").cloned().unwrap_or(Value::Null);
    let (asset_name, asset_url) = find_windows_release_asset(&val);
    json!({
        "current": current,
        "latest": latest,
        "tag": tag,
        "updateAvailable": latest != current,
        "url": html_url,
        "assetName": asset_name,
        "assetUrl": asset_url,
    })
}

fn find_windows_release_asset(release: &Value) -> (Option<String>, Option<String>) {
    let Some(assets) = release.get("assets").and_then(Value::as_array) else {
        return (None, None);
    };
    for asset in assets {
        let Some(name) = asset.get("name").and_then(Value::as_str) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".exe") || lower.ends_with(".msi") || lower.ends_with(".zip") {
            let url = asset
                .get("browser_download_url")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            if url.is_some() {
                return (Some(name.to_string()), url);
            }
        }
    }
    (None, None)
}

pub async fn download_github_update_v2() -> Result<Value, String> {
    let info = check_github_updates_v2().await;
    let latest = info
        .get("latest")
        .and_then(Value::as_str)
        .unwrap_or(env!("CARGO_PKG_VERSION"))
        .to_string();
    let tag = info
        .get("tag")
        .and_then(Value::as_str)
        .unwrap_or(&latest)
        .to_string();
    let Some(asset_name) = info.get("assetName").and_then(Value::as_str) else {
        return Err("Nenhum instalador Windows (.exe/.msi/.zip) encontrado na ultima release do GitHub.".to_string());
    };
    let Some(asset_url) = info.get("assetUrl").and_then(Value::as_str) else {
        return Err("URL de download ausente na ultima release do GitHub.".to_string());
    };

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .user_agent("OnethyCode-Rust")
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client
        .get(asset_url)
        .send()
        .await
        .map_err(|e| format!("Falha ao baixar update: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Download falhou com HTTP {}", resp.status()));
    }
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
    if bytes.is_empty() {
        return Err("Arquivo de atualizacao vazio.".to_string());
    }

    let safe_tag: String = tag
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let safe_name: String = asset_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let base_dir = dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("onethycode")
        .join("updates")
        .join(if safe_tag.is_empty() { "latest" } else { &safe_tag });
    std::fs::create_dir_all(&base_dir).map_err(|e| e.to_string())?;
    let staged_path = base_dir.join(if safe_name.is_empty() {
        "OnethyCode-Setup.exe"
    } else {
        &safe_name
    });
    std::fs::write(&staged_path, &bytes).map_err(|e| e.to_string())?;

    Ok(json!({
        "version": latest,
        "tag": tag,
        "assetName": asset_name,
        "stagedPath": staged_path.to_string_lossy(),
        "bytes": bytes.len(),
        "ready": true
    }))
}

pub fn escape_ps_single_quoted(input: &str) -> String {
    input.replace('\'', "''")
}

pub fn send_native_notification_v2(title: &str, body: &str) -> bool {
    #[cfg(windows)]
    {
        let t = escape_ps_single_quoted(title);
        let b = escape_ps_single_quoted(body);
        let script = format!(
            "Add-Type -AssemblyName System.Windows.Forms; Add-Type -AssemblyName System.Drawing; $n = New-Object System.Windows.Forms.NotifyIcon; $n.Icon = [System.Drawing.SystemIcons]::Information; $n.BalloonTipTitle = '{t}'; $n.BalloonTipText = '{b}'; $n.Visible = $true; $n.ShowBalloonTip(4000); Start-Sleep -Milliseconds 1200; $n.Dispose()"
        );
        std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
            .spawn()
            .is_ok()
    }
    #[cfg(not(windows))]
    {
        let _ = title;
        let _ = body;
        false
    }
}

pub fn register_deep_link_v2(exe_path: Option<&str>) -> bool {
    #[cfg(windows)]
    {
        let resolved = exe_path
            .map(ToString::to_string)
            .or_else(|| std::env::current_exe().ok().map(|p| p.to_string_lossy().to_string()));
        let Some(exe) = resolved else {
            return false;
        };
        let cmd_val = format!("\"{exe}\" \"%1\"");
        let ok1 = std::process::Command::new("reg.exe")
            .args([
                "add",
                "HKCU\\Software\\Classes\\onethycode",
                "/ve",
                "/d",
                "URL:OnethyCode Protocol",
                "/f",
            ])
            .status()
            .is_ok_and(|s| s.success());
        let ok2 = std::process::Command::new("reg.exe")
            .args([
                "add",
                "HKCU\\Software\\Classes\\onethycode",
                "/v",
                "URL Protocol",
                "/d",
                "",
                "/f",
            ])
            .status()
            .is_ok_and(|s| s.success());
        let ok3 = std::process::Command::new("reg.exe")
            .args([
                "add",
                "HKCU\\Software\\Classes\\onethycode\\shell\\open\\command",
                "/ve",
                "/d",
                &cmd_val,
                "/f",
            ])
            .status()
            .is_ok_and(|s| s.success());
        ok1 && ok2 && ok3
    }
    #[cfg(not(windows))]
    {
        let _ = exe_path;
        false
    }
}

fn is_tool_unsupported_error(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.contains("support tool")
        || lower.contains("tool use")
        || lower.contains("tool calling")
        || lower.contains("function calling")
        || lower.contains("tools is not supported")
}

fn is_reasoning_unsupported_error(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    lower.contains("reasoning_effort")
        || lower.contains("thinkingconfig")
        || lower.contains("thinking.budget_tokens")
        || (lower.contains("unsupported parameter")
            && (lower.contains("reasoning") || lower.contains("thinking")))
}

fn friendly_provider_error(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if raw.contains("model_deprecated") || lower.contains("has been deprecated") {
        return "Este modelo foi descontinuado pelo provedor. Selecione outro modelo mais recente no seletor de modelos.".to_string();
    }
    if raw.contains("FreeUsageLimitError") {
        return "Limite de uso gratuito atingido no gateway OpenCode. Conecte uma chave de API (Gemini, Groq, OpenRouter, OpenAI, Anthropic), use um modelo local (Ollama/LM Studio) ou assine o OpenCode Go.".to_string();
    }
    if raw.contains("GoUsageLimitError") {
        return "Limite de uso do plano OpenCode Go atingido. Troque de provedor/modelo ou aguarde a renovacao da cota.".to_string();
    }
    if raw.contains("BudgetLimitError") {
        return "Limite de orcamento do workspace atingido. Troque de modelo ou revise o limite configurado.".to_string();
    }
    if lower.contains("missing api key") {
        return "Chave de API ausente para este provedor. Conecte a credencial em Configuracoes > Provedores.".to_string();
    }
    if raw.contains("status 401") || raw.contains("status 403") {
        return "Chave de API invalida ou sem permissao para este modelo. Revise a credencial em Configuracoes > Provedores.".to_string();
    }
    if raw.contains("status 402") {
        return "Saldo insuficiente no provedor (402). Recarregue creditos ou selecione um modelo gratuito (:free).".to_string();
    }
    if lower.contains("no endpoints found") || is_tool_unsupported_error(raw) {
        return "Nenhum endpoint ativo disponivel para este modelo/recurso (ex.: suporte a ferramentas ou roteador :free). Troque de modelo ou tente novamente.".to_string();
    }
    if raw.contains("status 429") {
        if lower.contains("openrouter") || lower.contains("free-models") {
            return "Limite de requisicoes (429) atingido nos modelos gratuitos (:free) do OpenRouter. Aguarde alguns segundos ou tente `openrouter/free`.".to_string();
        }
        return "Limite de requisicoes (429) atingido no provedor. Aguarde alguns instantes ou troque de modelo.".to_string();
    }
    raw.to_string()
}

fn decode_attachment_image(file: &Value) -> Option<ContentPart> {
    let url = file
        .get("url")
        .or_else(|| file.get("data"))
        .or_else(|| file.get("uri"))
        .and_then(Value::as_str)?;
    if let Some(rest) = url.strip_prefix("data:") {
        let (meta, b64) = rest.split_once(',')?;
        let mime = meta.strip_suffix(";base64")?;
        if mime.starts_with("image/") && !b64.is_empty() {
            return Some(ContentPart::Image {
                mime_type: mime.to_string(),
                data_base64: b64.to_string(),
            });
        }
    }
    if let Some(mime) = file.get("mime").or_else(|| file.get("mimeType")).and_then(Value::as_str) {
        if mime.starts_with("image/") && Path::new(url).is_file() {
            if let Ok(bytes) = std::fs::read(url) {
                if bytes.len() <= 8 * 1024 * 1024 {
                    return Some(ContentPart::Image {
                        mime_type: mime.to_string(),
                        data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
                    });
                }
            }
        }
    }
    None
}

fn decode_attachment_text(file: &Value) -> Option<String> {
    let name = file
        .get("filename")
        .or_else(|| file.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("attachment");
    let path = file
        .get("path")
        .or_else(|| file.get("url"))
        .and_then(Value::as_str)?;
    if path.starts_with("data:") || !Path::new(path).is_file() {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() > 200_000 {
        return None;
    }
    let txt = String::from_utf8(bytes).ok()?;
    Some(format!("[Attached file: {name}]\n{txt}"))
}

fn v2_message_id(m: &PublicSessionMessage) -> &str {
    match m {
        PublicSessionMessage::User { id, .. }
        | PublicSessionMessage::Assistant { id, .. }
        | PublicSessionMessage::Idle { id, .. }
        | PublicSessionMessage::AgentSwitched { id, .. }
        | PublicSessionMessage::ModelSwitched { id, .. }
        | PublicSessionMessage::System { id, .. }
        | PublicSessionMessage::Synthetic { id, .. }
        | PublicSessionMessage::Skill { id, .. } => id,
    }
}

fn format_persistent_pty(session_id: &str, p: &onethy_protocol::v2::PtyInfoV2) -> Value {
    let cols = p.size.as_ref().map(|s| s.cols).unwrap_or(80);
    let rows = p.size.as_ref().map(|s| s.rows).unwrap_or(24);
    json!({
        "id": p.id,
        "title": p.title,
        "command": p.command,
        "args": p.args,
        "cwd": p.cwd,
        "status": p.status,
        "pid": p.pid,
        "sessionID": session_id,
        "foregroundProcess": Value::Null,
        "size": { "cols": cols, "rows": rows },
        "output": { "head": 0, "tail": 0 }
    })
}

fn build_decisions_prompt(input_parts: &[Value], questions: &[Value]) -> String {
    let mut evidence = String::new();
    for part in input_parts {
        let kind = part.get("type").and_then(Value::as_str).unwrap_or("text");
        match kind {
            "text" => {
                if let Some(t) = part.get("text").and_then(Value::as_str) {
                    evidence.push_str(t);
                    evidence.push('\n');
                }
            }
            "json" => {
                if let Some(v) = part.get("value") {
                    evidence.push_str(&v.to_string());
                    evidence.push('\n');
                }
            }
            "file" => {
                let name = part.get("name").and_then(Value::as_str).unwrap_or("file");
                let mime = part.get("mime").and_then(Value::as_str).unwrap_or("application/octet-stream");
                evidence.push_str(&format!("[Attached file: {name} ({mime})]\n"));
            }
            _ => {}
        }
    }
    format!(
        "You are a calibrated decision engine. Evaluate the evidence and answer every question below.\n\
         Respond with ONLY a valid JSON object matching {{\"answers\": [...]}} in the exact question order.\n\
         Schemas per question type:\n\
         - predicate: {{\"type\":\"predicate\",\"name\":\"<name>\",\"probability\":<0..1>}}\n\
         - choice: {{\"type\":\"choice\",\"name\":\"<name>\",\"choice\":<value>,\"probabilities\":[{{\"value\":<value>,\"probability\":<0..1>}}],\"confidence\":<0..1>}}\n\
         - score: {{\"type\":\"score\",\"name\":\"<name>\",\"score\":<float index>,\"probabilities\":[{{\"value\":<int>,\"label\":\"<label>\",\"probability\":<0..1>}}],\"confidence\":<0..1>}}\n\n\
         Evidence:\n{evidence}\n\
         Questions:\n{}",
        serde_json::to_string_pretty(questions).unwrap_or_else(|_| "[]".to_string())
    )
}

fn extract_json_payload(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Some(v);
    }
    let unfenced = if let Some(start) = trimmed.find("```") {
        let after_fence = &trimmed[start + 3..];
        let body = after_fence
            .strip_prefix("json")
            .or_else(|| after_fence.strip_prefix("JSON"))
            .unwrap_or(after_fence);
        body.split("```").next().unwrap_or(body).trim()
    } else {
        trimmed
    };
    if let Ok(v) = serde_json::from_str::<Value>(unfenced) {
        return Some(v);
    }
    let start = unfenced.find(['{', '['])?;
    let end = unfenced.rfind(['}', ']'])?;
    if end < start {
        return None;
    }
    serde_json::from_str::<Value>(&unfenced[start..=end]).ok()
}

fn clamp01(v: f64) -> f64 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(0.0, 1.0)
    }
}

pub fn parse_decision_answers(questions: &[Value], llm_text: &str) -> Vec<Value> {
    let parsed = extract_json_payload(llm_text);
    let raw_answers: Vec<Value> = match parsed {
        Some(Value::Array(arr)) => arr,
        Some(Value::Object(mut obj)) => obj
            .remove("answers")
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default(),
        _ => Vec::new(),
    };

    questions
        .iter()
        .enumerate()
        .map(|(idx, q)| {
            let name = q.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            let qtype = q.get("type").and_then(Value::as_str).unwrap_or("predicate");
            let candidate = raw_answers
                .iter()
                .find(|a| a.get("name").and_then(Value::as_str) == Some(name.as_str()))
                .or_else(|| raw_answers.get(idx));
            let Some(ans) = candidate else {
                return json!({
                    "type": "error",
                    "name": name,
                    "reason": "parse_error",
                    "message": "Model did not return an answer for this question",
                });
            };
            match qtype {
                "predicate" => {
                    let Some(p) = ans.get("probability").and_then(Value::as_f64) else {
                        return json!({
                            "type": "error",
                            "name": name,
                            "reason": "parse_error",
                            "message": "Missing numeric probability for predicate answer",
                        });
                    };
                    json!({
                        "type": "predicate",
                        "name": name,
                        "probability": clamp01(p),
                    })
                }
                "choice" => {
                    let Some(choice) = ans.get("choice").cloned() else {
                        return json!({
                            "type": "error",
                            "name": name,
                            "reason": "parse_error",
                            "message": "Missing choice value in model answer",
                        });
                    };
                    let probs: Vec<Value> = ans
                        .get("probabilities")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|item| {
                                    let val = item.get("value")?.clone();
                                    let p = clamp01(item.get("probability")?.as_f64()?);
                                    Some(json!({ "value": val, "probability": p }))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let confidence = ans
                        .get("confidence")
                        .and_then(Value::as_f64)
                        .map(clamp01)
                        .unwrap_or_else(|| {
                            probs
                                .iter()
                                .find(|p| p.get("value") == Some(&choice))
                                .and_then(|p| p.get("probability"))
                                .and_then(Value::as_f64)
                                .unwrap_or(0.5)
                        });
                    json!({
                        "type": "choice",
                        "name": name,
                        "choice": choice,
                        "probabilities": probs,
                        "confidence": confidence,
                    })
                }
                "score" => {
                    let Some(score) = ans.get("score").and_then(Value::as_f64) else {
                        return json!({
                            "type": "error",
                            "name": name,
                            "reason": "parse_error",
                            "message": "Missing numeric score in model answer",
                        });
                    };
                    let probs: Vec<Value> = ans
                        .get("probabilities")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|item| {
                                    let value = item.get("value")?.as_i64()?;
                                    let label = item.get("label")?.as_str()?.to_string();
                                    let p = clamp01(item.get("probability")?.as_f64()?);
                                    Some(json!({ "value": value, "label": label, "probability": p }))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    let confidence = ans
                        .get("confidence")
                        .and_then(Value::as_f64)
                        .map(clamp01)
                        .unwrap_or(0.5);
                    json!({
                        "type": "score",
                        "name": name,
                        "score": score,
                        "probabilities": probs,
                        "confidence": confidence,
                    })
                }
                other => json!({
                    "type": "error",
                    "name": name,
                    "reason": "unsupported_type",
                    "message": format!("Unsupported question type: {other}"),
                }),
            }
        })
        .collect()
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

    #[test]
    fn detects_tool_unsupported_and_formats_provider_errors() {
        assert!(is_tool_unsupported_error(
            "api returned status 404: No endpoints found that support tool use."
        ));
        assert!(is_tool_unsupported_error(
            "api returned status 400: This model does not support function calling"
        ));
        assert!(!is_tool_unsupported_error("api returned status 500: internal error"));
        assert!(is_reasoning_unsupported_error(
            "api returned status 400: unsupported parameter: reasoning_effort"
        ));
        assert!(is_reasoning_unsupported_error(
            "api returned status 400: unknown field thinkingConfig"
        ));
        assert!(!is_reasoning_unsupported_error("api returned status 500: server error"));
        let dep_msg = friendly_provider_error(
            r#"api returned status 400: {"error":{"message":"The requested model has been deprecated","code":"model_deprecated"}}"#,
        );
        assert!(dep_msg.contains("descontinuado"), "unexpected message: {dep_msg}");

        assert!(friendly_provider_error("api returned status 402: insufficient credits").contains("402"));
        assert!(friendly_provider_error("api returned status 429: free-models-per-min").contains("OpenRouter"));
        assert!(friendly_provider_error("missing API key for provider `openrouter`").contains("ausente"));
        assert!(
            friendly_provider_error("api returned status 404: No endpoints found that support tool use")
                .contains("endpoint")
        );
    }

    #[test]
    fn aggregates_usage_limits_and_escapes_ps_strings() {
        assert_eq!(escape_ps_single_quoted("it's ok"), "it''s ok");

        let root = std::env::temp_dir().join(format!("onethy-usage-{}", uuid::Uuid::new_v4()));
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

        assert!(engine.usage_limits_v2().is_null());
        let summary = engine.usage_summary_v2();
        assert_eq!(summary["sessions"], 0);
        assert_eq!(summary["tokens"]["total"], 0);
        assert!(summary["limits"].is_array());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn parses_decision_answers_and_syncs_config_entries_and_pty_handoff() {
        let questions = vec![
            json!({ "type": "predicate", "name": "is_urgent", "instructions": "Urgent?" }),
            json!({
                "type": "choice",
                "name": "route",
                "instructions": "Pick",
                "choices": [{ "value": "fast" }, { "value": "deep" }]
            }),
            json!({
                "type": "score",
                "name": "risk",
                "instructions": "Rate risk",
                "levels": [{ "label": "low" }, { "label": "high" }]
            }),
            json!({ "type": "predicate", "name": "missing_q", "instructions": "Unanswered" }),
        ];
        let llm_reply = r#"```json
{"answers":[
  {"type":"predicate","name":"is_urgent","probability":1.4},
  {"type":"choice","name":"route","choice":"deep","probabilities":[{"value":"fast","probability":0.2},{"value":"deep","probability":0.8}],"confidence":0.8},
  {"type":"score","name":"risk","score":0.9,"probabilities":[{"value":0,"label":"low","probability":0.1},{"value":1,"label":"high","probability":0.9}],"confidence":0.9}
]}
```"#;
        let answers = parse_decision_answers(&questions, llm_reply);
        assert_eq!(answers.len(), 4);
        assert_eq!(answers[0]["type"], "predicate");
        assert_eq!(answers[0]["probability"], 1.0);
        assert_eq!(answers[1]["choice"], "deep");
        assert_eq!(answers[1]["confidence"], 0.8);
        assert_eq!(answers[2]["type"], "score");
        assert_eq!(answers[2]["score"], 0.9);
        assert_eq!(answers[3]["type"], "error");
        assert_eq!(answers[3]["reason"], "parse_error");

        let root = std::env::temp_dir().join(format!("onethy-cfg-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join(".omnicode")).unwrap();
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

        assert!(engine.persistent_pty_handoff_v2(".").is_none());
        engine
            .v2
            .persistent_ptys
            .write()
            .unwrap()
            .insert("pty_test_1".to_string(), "ses_test".to_string());
        let handoff = engine
            .persistent_pty_handoff_v2(&root.to_string_lossy())
            .expect("handoff when active pty exists");
        assert!(handoff["ticket"].as_str().unwrap().starts_with("pty_handoff_"));
        assert!(handoff["instanceID"].as_str().unwrap().starts_with("onethy-pid-"));
        assert!(handoff["expiresAt"].as_i64().unwrap() > 0);

        engine
            .patch_config_v2(&json!({ "permissionMode": "interactive", "shell": "pwsh.exe" }))
            .unwrap();
        assert_eq!(engine.config().permission_mode, PermissionMode::Interactive);
        let entries = engine.config_entries_v2(Some(&root.to_string_lossy()));
        assert!(entries.len() >= 2);
        assert_eq!(entries[0]["type"], "document");
        assert_eq!(entries[0]["info"]["experimental"]["permissionMode"], "interactive");
        assert_eq!(entries[0]["info"]["shell"], "pwsh.exe");
        assert_eq!(entries[1]["type"], "directory");

        let _ = fs::remove_dir_all(root);
    }
}
