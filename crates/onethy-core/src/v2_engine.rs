use crate::oauth::OAuthManager;
use crate::pty::PtyManager;
use crate::{EngineError, OnethyEngine};
use async_trait::async_trait;
use base64::Engine as _;
use futures_util::StreamExt;
use onethy_protocol::v2::{
    AgentInfoV2, AssistantContentPart, AssistantSnapshotV2, AssistantToolState, CommandInfoV2,
    CreateSessionRequestV2, CredentialEntry, EventEnvelopeV2, FileDiffInfoV2, IntegrationInfo,
    LocationProjectSummary, LocationPublicInfo, LocationPublicRef, McpServerV2, MessageTimeV2,
    ModelInfoV2, ModelRef, PermissionRequestV2, PluginInfoV2, ProjectInfoV2, ProjectTimeV2,
    PromptInboxCreated, PromptInboxItemV2, PromptInboxPayload, PromptRequestV2, ProviderInfoV2,
    PublicSessionInfo, PublicSessionMessage, ReasoningTimeV2, SavedPermissionV2, ScheduleInfoV2,
    SessionTimeInfo, SkillInfoV2, StructuredError, TokenCacheInfo, TokenUsageInfo, ToolContentV2,
    ToolTimeV2,
};
use onethy_protocol::{ContentPart, Message, MessageRole, PermissionMode};
use onethy_providers::catalog::{probe_local_providers, ModelsCatalog};
use onethy_providers::{CompletionRequest, ConfiguredProvider, LlmProvider, StreamDelta};
use onethy_storage::v2_store::{new_project_info, now_ms, WindowsCustomizations};
use onethy_tools::{EngineToolBridge, ToolContext};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};
use tokio::sync::{broadcast, oneshot};

pub type V2PermissionWaiter = (PermissionRequestV2, oneshot::Sender<(String, Option<String>)>);
pub type FormWaiter = (Value, oneshot::Sender<Value>);
pub type ToolStatsMap = HashMap<String, (u64, u64, u64, u64)>;

const CUSTOM_PROVIDERS_SETTING: &str = "custom_providers_v2";

type TimedArcCache<T> =
    Arc<RwLock<HashMap<String, (std::time::Instant, Arc<Vec<T>>)>>>;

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
    pub discovery_locks: Arc<std::sync::Mutex<HashMap<String, Arc<std::sync::Mutex<()>>>>>,
    pub agents_cache: TimedArcCache<AgentInfoV2>,
    pub skills_cache: TimedArcCache<SkillInfoV2>,
    pub commands_cache: TimedArcCache<CommandInfoV2>,
    pub breakdown_cache: Arc<RwLock<HashMap<String, (std::time::Instant, Value)>>>,
    pub persistent_ptys: Arc<RwLock<HashMap<String, String>>>,
    pub session_env: Arc<RwLock<HashMap<String, HashMap<String, String>>>>,
    pub session_reviews: Arc<RwLock<HashMap<String, Vec<Value>>>>,
    pub inbox: Arc<RwLock<HashMap<String, Vec<Value>>>>,
    pub tool_stats: Arc<RwLock<ToolStatsMap>>,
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
                        for (id, rec) in guard.providers.iter().filter(|(_, r)| r.custom) {
                            fresh.providers.insert(id.clone(), rec.clone());
                        }
                        if guard.copilot_synced {
                            if let Some(existing_cp) = guard.providers.get("github-copilot") {
                                fresh
                                    .providers
                                    .insert("github-copilot".to_string(), existing_cp.clone());
                                fresh.copilot_synced = true;
                            }
                        }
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
            discovery_locks: Arc::new(std::sync::Mutex::new(HashMap::new())),
            agents_cache: Arc::new(RwLock::new(HashMap::new())),
            skills_cache: Arc::new(RwLock::new(HashMap::new())),
            commands_cache: Arc::new(RwLock::new(HashMap::new())),
            breakdown_cache: Arc::new(RwLock::new(HashMap::new())),
            persistent_ptys: Arc::new(RwLock::new(HashMap::new())),
            session_env: Arc::new(RwLock::new(HashMap::new())),
            session_reviews: Arc::new(RwLock::new(HashMap::new())),
            inbox: Arc::new(RwLock::new(HashMap::new())),
            tool_stats: Arc::new(RwLock::new(HashMap::new())),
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
        if let Ok(mut guard) = self.v2.discovery_cache.write() { guard.clear(); }
        if let Ok(mut guard) = self.v2.agents_cache.write() { guard.clear(); }
        if let Ok(mut guard) = self.v2.skills_cache.write() { guard.clear(); }
        if let Ok(mut guard) = self.v2.commands_cache.write() { guard.clear(); }
        if let Ok(mut guard) = self.v2.breakdown_cache.write() { guard.clear(); }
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
        self.ensure_project_v2_ex(directory, true)
    }

    pub fn ensure_project_v2_ex(&self, directory: &str, unarchive_if_archived: bool) -> ProjectInfoV2 {
        let info = new_project_info(directory);
        let norm_target = info.canonical.to_lowercase();
        if let Ok(existing) = self.store.list_projects_v2() {
            // Prefer exact stable ID match, then fallback to case-insensitive canonical match (skipping `global`).
            let matched = existing
                .iter()
                .find(|p| p.id == info.id)
                .or_else(|| {
                    existing.iter().find(|p| {
                        p.id != "global"
                            && onethy_storage::v2_store::normalize_project_canonical(&p.canonical)
                                .to_lowercase()
                                == norm_target
                    })
                })
                .cloned();
            if let Some(mut found) = matched {
                let mut changed = false;
                if unarchive_if_archived && found.time.archived.is_some() {
                    found.time.archived = None;
                    changed = true;
                }
                if unarchive_if_archived {
                    let now = now_ms();
                    found.time.active = Some(now);
                    found.time.updated = now;
                    let vcs = onethy_storage::v2_store::detect_project_vcs(Path::new(&found.canonical));
                    if found.vcs != vcs {
                        found.vcs = vcs;
                    }
                    changed = true;
                }
                if changed {
                    let _ = self.store.upsert_project_v2(&found);
                    self.emit_v2(
                        "project.updated",
                        None,
                        serde_json::to_value(&found).unwrap_or_default(),
                    );
                }
                return found;
            }
        }
        let _ = self.store.upsert_project_v2(&info);
        self.emit_v2(
            "project.updated",
            None,
            serde_json::to_value(&info).unwrap_or_default(),
        );
        info
    }

    pub fn location_info_v2(&self, directory: &str) -> LocationPublicInfo {
        self.location_info_v2_ex(directory, false)
    }

    pub fn location_info_v2_ex(&self, directory: &str, unarchive_if_archived: bool) -> LocationPublicInfo {
        let project = self.ensure_project_v2_ex(directory, unarchive_if_archived);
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

    pub fn load_custom_providers(&self) -> serde_json::Map<String, Value> {
        self.store
            .get_setting(CUSTOM_PROVIDERS_SETTING)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default()
    }

    pub fn store_custom_providers(
        &self,
        providers: &serde_json::Map<String, Value>,
    ) -> Result<(), EngineError> {
        let raw = serde_json::to_string(&Value::Object(providers.clone()))
            .map_err(|e| {
                EngineError::Storage(onethy_storage::StorageError::Serialization(
                    e.to_string(),
                ))
            })?;
        self.store.put_setting(CUSTOM_PROVIDERS_SETTING, &raw)?;
        Ok(())
    }

    pub fn apply_stored_custom_providers(&self) {
        let custom = self.load_custom_providers();
        if !custom.is_empty() {
            tracing::info!(
                "[custom-provider] Loaded {} custom provider(s) from store",
                custom.len()
            );
        }
        if let Ok(mut catalog) = self.v2.catalog.write() {
            catalog.set_custom_providers(&custom);
        }
    }

    pub fn sync_copilot_models_background(&self) {
        let keys = self.saved_keys_map();
        let Some(token) = self
            .v2
            .catalog
            .read()
            .ok()
            .and_then(|c| c.has_explicit_key("github-copilot", &keys))
        else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let cat_clone = Arc::clone(&self.v2.catalog);
        let events_clone = self.v2.events.clone();
        handle.spawn(async move {
            let Some((models, routes)) =
                onethy_providers::catalog::fetch_copilot_models(
                    "https://api.githubcopilot.com",
                    &token,
                )
                .await
            else {
                tracing::debug!("[copilot] Live /models sync unavailable; keeping catalog defaults");
                return;
            };
            let count = models.len();
            if let Ok(mut guard) = cat_clone.write() {
                guard.apply_copilot_models(models, routes);
            }
            tracing::info!("[copilot] Synced {count} live model(s) from api.githubcopilot.com/models");
            for ev in ["provider.updated", "model.updated"] {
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
        if let Ok(existing) = self.store.list_credentials() {
            for mut old in existing {
                if old.integration_id == integration_id && old.active {
                    old.active = false;
                    old.time.updated = now;
                    let _ = self.store.put_credential(&old);
                }
            }
        }
        self.store.put_credential(&entry)?;
        if integration_id.eq_ignore_ascii_case("github-copilot") {
            self.sync_copilot_models_background();
        }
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

    /// Lock singleflight por chave: agent/skill/command/plugin descobrem em
    /// paralelo; só a mesma chave espera (antes um lock global serializava
    /// /api/agent + /api/skill + /api/reference na abertura da UI).
    fn discovery_lock_for(&self, key: &str) -> Arc<std::sync::Mutex<()>> {
        let mut guard = self.v2.discovery_locks.lock().unwrap_or_else(|e| e.into_inner());
        guard.entry(key.to_string()).or_insert_with(|| Arc::new(std::sync::Mutex::new(()))).clone()
    }

    /// Fingerprint barato (mtime das pastas de customização): muda quando
    /// agente/skill/comando é criado/editado/removido, invalidando o cache
    /// sem esperar o TTL. Só stat de diretórios, sem ler arquivos.
    pub fn discovery_fingerprint(&self, workspace: Option<&Path>) -> String {
        fn mtime_ms(path: &Path) -> u128 {
            std::fs::metadata(path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis())
                .unwrap_or(0)
        }
        let mut roots: Vec<std::path::PathBuf> = vec![self.customizations.root().to_path_buf()];
        if let Some(ws) = workspace {
            for name in [".onethy", ".omnicode", ".opencode", ".claude", ".agents"] {
                roots.push(ws.join(name));
            }
        }
        if let Some(home) = dirs::home_dir() {
            for name in [".onethy", ".claude", ".agents"] {
                roots.push(home.join(name));
            }
            roots.push(home.join(".config").join("opencode"));
        }
        let mut hash: u64 = 0xcbf29ce484222325;
        for root in &roots {
            for sub in ["", "agent", "agents", "mode", "modes", "skill", "skills", "command", "commands", "plugin", "plugins"] {
                let path = if sub.is_empty() { root.clone() } else { root.join(sub) };
                let value = mtime_ms(&path) as u64 ^ (path.to_string_lossy().len() as u64).wrapping_mul(0x9e3779b97f4a7c15);
                hash ^= value.wrapping_add(0x9e3779b97f4a7c15).wrapping_add(hash << 6).wrapping_add(hash >> 2);
            }
        }
        format!("{hash:016x}")
    }

    fn discovery_key(&self, kind: &str, workspace: Option<&Path>) -> String {
        // Chave normalizada: prewarm (cwd/projeto) e request da UI mandam
        // o mesmo workspace com grafias diferentes (barra, caixa, final).
        format!(
            "{kind}:{}:{}",
            workspace
                .map(|p| crate::git::normalize_dir_key(&p.to_string_lossy()))
                .unwrap_or_default(),
            self.discovery_fingerprint(workspace)
        )
    }

    /// Diretórios dos projetos recentes (mais atualizados primeiro), pra
    /// pré-aquecer os caches no workspace que a UI vai abrir — não só no
    /// cwd do processo do server, que costuma ser outro diretório.
    pub fn recent_project_dirs(&self, limit: usize) -> Vec<std::path::PathBuf> {
        self.store
            .list_projects_v2()
            .unwrap_or_default()
            .into_iter()
            .filter(|project| project.time.archived.is_none())
            .map(|project| std::path::PathBuf::from(project.canonical))
            .filter(|dir| dir.is_dir())
            .take(limit)
            .collect()
    }

    pub fn agents_v2_arc(&self, workspace: Option<&Path>) -> Arc<Vec<AgentInfoV2>> {
        let key = self.discovery_key("agents", workspace);
        if let Ok(guard) = self.v2.agents_cache.read() {
            if let Some((ts, items)) = guard.get(&key) {
                if ts.elapsed() <= std::time::Duration::from_secs(300) {
                    return Arc::clone(items);
                }
            }
        }
        let lock = self.discovery_lock_for(&key);
        let _singleflight = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(guard) = self.v2.agents_cache.read() {
            if let Some((ts, items)) = guard.get(&key) {
                if ts.elapsed() <= std::time::Duration::from_secs(300) {
                    return Arc::clone(items);
                }
            }
        }
        let items = Arc::new(WindowsCustomizations::list_agents_v2(self.customizations.root(), workspace));
        if let Ok(mut guard) = self.v2.agents_cache.write() {
            if guard.len() > 32 { guard.clear(); }
            guard.insert(key, (std::time::Instant::now(), Arc::clone(&items)));
        }
        items
    }

    pub fn agents_v2(&self, workspace: Option<&Path>) -> Vec<AgentInfoV2> {
        (*self.agents_v2_arc(workspace)).clone()
    }

    pub fn skills_v2_arc(&self, workspace: Option<&Path>) -> Arc<Vec<SkillInfoV2>> {
        let key = self.discovery_key("skills", workspace);
        if let Ok(guard) = self.v2.skills_cache.read() {
            if let Some((ts, items)) = guard.get(&key) {
                if ts.elapsed() <= std::time::Duration::from_secs(300) {
                    return Arc::clone(items);
                }
            }
        }
        let lock = self.discovery_lock_for(&key);
        let _singleflight = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(guard) = self.v2.skills_cache.read() {
            if let Some((ts, items)) = guard.get(&key) {
                if ts.elapsed() <= std::time::Duration::from_secs(300) {
                    return Arc::clone(items);
                }
            }
        }
        let items = Arc::new(WindowsCustomizations::list_skills_v2(self.customizations.root(), workspace));
        if let Ok(mut guard) = self.v2.skills_cache.write() {
            if guard.len() > 32 { guard.clear(); }
            guard.insert(key, (std::time::Instant::now(), Arc::clone(&items)));
        }
        items
    }

    pub fn skills_v2(&self, workspace: Option<&Path>) -> Vec<SkillInfoV2> {
        (*self.skills_v2_arc(workspace)).clone()
    }

    pub fn commands_v2_arc(&self, workspace: Option<&Path>) -> Arc<Vec<CommandInfoV2>> {
        let key = self.discovery_key("commands", workspace);
        if let Ok(guard) = self.v2.commands_cache.read() {
            if let Some((ts, items)) = guard.get(&key) {
                if ts.elapsed() <= std::time::Duration::from_secs(300) {
                    return Arc::clone(items);
                }
            }
        }
        let lock = self.discovery_lock_for(&key);
        let _singleflight = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(guard) = self.v2.commands_cache.read() {
            if let Some((ts, items)) = guard.get(&key) {
                if ts.elapsed() <= std::time::Duration::from_secs(300) {
                    return Arc::clone(items);
                }
            }
        }
        let items = Arc::new(WindowsCustomizations::list_commands_v2(self.customizations.root(), workspace));
        if let Ok(mut guard) = self.v2.commands_cache.write() {
            if guard.len() > 32 { guard.clear(); }
            guard.insert(key, (std::time::Instant::now(), Arc::clone(&items)));
        }
        items
    }

    pub fn commands_v2(&self, workspace: Option<&Path>) -> Vec<CommandInfoV2> {
        (*self.commands_v2_arc(workspace)).clone()
    }

    /// Pré-aquece discovery + vcs em background na subida do server: a
    /// primeira abertura da UI (/api/agent, /api/skill, /api/command,
    /// /api/vcs) bate no cache em vez de esperar discovery/git no Windows.
    pub fn prewarm_discovery(self: &Arc<Self>, workspace: std::path::PathBuf) {
        let engine = Arc::clone(self);
        std::thread::spawn(move || {
            crate::git::prewarm_vcs_info(&workspace);
            let ws = Some(workspace.as_path());
            let _ = engine.agents_v2_arc(ws);
            let _ = engine.skills_v2_arc(ws);
            let _ = engine.commands_v2_arc(ws);
            let _ = engine.plugins_v2(ws);
            let _ = engine.mcp_servers_v2(ws);
        });
    }

    pub fn plugins_v2(&self, workspace: Option<&Path>) -> Vec<PluginInfoV2> {
        let key = self.discovery_key("plugins", workspace);
        if let Some(cached) = self.read_discovery_cache::<Vec<PluginInfoV2>>(&key) {
            return cached;
        }
        let lock = self.discovery_lock_for(&key);
        let _singleflight = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = self.read_discovery_cache::<Vec<PluginInfoV2>>(&key) {
            return cached;
        }
        let items = WindowsCustomizations::list_plugins_v2(self.customizations.root(), workspace);
        self.write_discovery_cache(key, &items);
        items
    }

    pub fn hooks_v2(&self, workspace: Option<&Path>) -> Vec<Value> {
        let key = self.discovery_key("hooks", workspace);
        if let Some(cached) = self.read_discovery_cache::<Vec<Value>>(&key) {
            return cached;
        }
        let lock = self.discovery_lock_for(&key);
        let _singleflight = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = self.read_discovery_cache::<Vec<Value>>(&key) {
            return cached;
        }
        let mut items = WindowsCustomizations::list_hooks_v2(self.customizations.root(), workspace);
        let mut seen: BTreeSet<String> = items
            .iter()
            .filter_map(|h| h.get("id").and_then(Value::as_str).map(ToString::to_string))
            .collect();
        for cfg_hook in self.config().hooks {
            if seen.insert(cfg_hook.name.clone()) {
                let ev = serde_json::to_value(cfg_hook.event)
                    .ok()
                    .and_then(|v| v.as_str().map(ToString::to_string))
                    .unwrap_or_else(|| "after_tool".to_string());
                items.push(json!({
                    "id": cfg_hook.name,
                    "name": cfg_hook.name,
                    "event": ev,
                    "command": cfg_hook.command,
                    "description": "Configured in config.toml",
                    "enabled": cfg_hook.enabled,
                    "implementation": "config",
                    "scope": "global",
                }));
            }
        }
        self.write_discovery_cache(key, &items);
        items
    }

    pub fn instructions_section_v2(&self, workspace: &Path) -> String {
        const MAX_INSTRUCTIONS_CHARS: usize = 24_000;
        let Ok(docs) = self.customizations.list_instructions(Some(workspace)) else {
            return String::new();
        };
        if docs.is_empty() {
            return String::new();
        }
        let mut out = String::from("# Project & Global Instructions");
        let mut used = out.len();
        for doc in docs {
            let block = format!("\n\n## {} ({})\n{}", doc.name, doc.scope, doc.content.trim());
            if used + block.len() > MAX_INSTRUCTIONS_CHARS {
                let remaining = MAX_INSTRUCTIONS_CHARS.saturating_sub(used);
                if remaining > 64 {
                    let truncated: String = block.chars().take(remaining).collect();
                    out.push_str(&truncated);
                    out.push_str("\n...[truncated]");
                }
                break;
            }
            out.push_str(&block);
            used += block.len();
        }
        out
    }

    pub fn mods_v2(&self, workspace: Option<&Path>) -> Vec<Value> {
        let key = self.discovery_key("mods", workspace);
        if let Some(cached) = self.read_discovery_cache::<Vec<Value>>(&key) {
            return cached;
        }
        let lock = self.discovery_lock_for(&key);
        let _singleflight = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = self.read_discovery_cache::<Vec<Value>>(&key) {
            return cached;
        }
        let items = WindowsCustomizations::list_mods_v2(self.customizations.root(), workspace);
        self.write_discovery_cache(key, &items);
        items
    }

    pub fn tool_definitions_v2(&self) -> Vec<Value> {
        self.tools
            .definitions()
            .into_iter()
            .map(|d| {
                let category = if d.name == "browser" || d.name.starts_with("browser_") {
                    "Browser"
                } else if d.name == "desktop_control" {
                    "Desktop"
                } else if matches!(
                    d.name.as_str(),
                    "read_file" | "write_file" | "edit_file" | "patch" | "apply_patch" | "list_dir" | "delete_file" | "move_file" | "read_media"
                ) {
                    "Filesystem"
                } else if matches!(d.name.as_str(), "glob" | "grep" | "code_search" | "lsp" | "semantic_search") {
                    "Search"
                } else if matches!(d.name.as_str(), "shell" | "terminal" | "bash" | "background_task" | "codemode_exec") {
                    "Execution"
                } else if d.name == "git" || d.name.starts_with("git_") {
                    "Git"
                } else if d.name.starts_with("web") {
                    "Network"
                } else if d.name == "mcp" || d.name.starts_with("mcp_") {
                    "MCP"
                } else {
                    "Agents & Tools"
                };
                json!({
                    "name": d.name,
                    "description": d.description,
                    "category": category,
                    "requiresApproval": d.requires_approval,
                    "inputSchema": d.input_schema,
                })
            })
            .collect()
    }

    pub fn tool_stats_v2(&self) -> Vec<Value> {
        let Ok(guard) = self.v2.tool_stats.read() else {
            return Vec::new();
        };
        let mut list: Vec<Value> = guard
            .iter()
            .map(|(name, &(calls, succeeded, failed, total_ms))| {
                let avg = total_ms.checked_div(calls).unwrap_or(0);
                json!({
                    "name": name,
                    "calls": calls,
                    "succeeded": succeeded,
                    "failed": failed,
                    "durationP50": avg,
                })
            })
            .collect();
        list.sort_by(|a, b| b["calls"].as_u64().cmp(&a["calls"].as_u64()));
        list
    }

    fn read_discovery_cache<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<T> {
        let guard = self.v2.discovery_cache.read().ok()?;
        let (ts, val) = guard.get(key)?;
        if ts.elapsed() > std::time::Duration::from_secs(300) {
            return None;
        }
        serde_json::from_value(val.clone()).ok()
    }

    fn write_discovery_cache<T: serde::Serialize>(&self, key: String, items: &T) {
        if let Ok(val) = serde_json::to_value(items) {
            if let Ok(mut guard) = self.v2.discovery_cache.write() {
                if guard.len() > 128 { guard.clear(); }
                guard.insert(key, (std::time::Instant::now(), val));
            }
        }
    }

    fn invalidate_mcp_discovery_cache(&self) {
        if let Ok(mut guard) = self.v2.discovery_cache.write() {
            guard.retain(|k, _| !k.starts_with("mcp::"));
        }
    }

    pub fn mcp_servers_v2(&self, workspace: Option<&Path>) -> Vec<McpServerV2> {
        let cfg = self.config();
        let hidden: std::collections::HashSet<&str> = cfg
            .hidden_mcp_servers
            .iter()
            .map(String::as_str)
            .collect();
        let key = self.discovery_key("mcp", workspace);
        let discovered = if let Some(cached) = self.read_discovery_cache::<Vec<McpServerV2>>(&key) {
            cached
        } else {
            let lock = self.discovery_lock_for(&key);
            let _singleflight = lock.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = self.read_discovery_cache::<Vec<McpServerV2>>(&key) {
                cached
            } else {
                let items = WindowsCustomizations::list_mcp_servers_v2(self.customizations.root(), workspace)
                    .into_iter().map(|item| item.info).collect::<Vec<_>>();
                self.write_discovery_cache(key, &items);
                items
            }
        };
        let live = self.mcp_statuses();
        let mut out: Vec<McpServerV2> = discovered
            .into_iter()
            .filter(|info| !hidden.contains(info.name.as_str()))
            .map(|mut info| {
                if let Some(saved) = cfg.mcp_servers.iter().find(|s| s.name == info.name) {
                    info.status = if saved.enabled {
                        onethy_protocol::v2::McpStatusV2::Standby
                    } else {
                        onethy_protocol::v2::McpStatusV2::Disabled
                    };
                }
                if let Some(status) = live.iter().find(|s| s.name == info.name) {
                    info.status = match status.status {
                        onethy_protocol::McpConnectionStatus::Configured => {
                            onethy_protocol::v2::McpStatusV2::Standby
                        }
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
                info
            })
            .collect();
        for saved in &cfg.mcp_servers {
            if hidden.contains(saved.name.as_str()) {
                continue;
            }
            if !out.iter().any(|o| o.name == saved.name) {
                let status = if let Some(s) = live.iter().find(|s| s.name == saved.name) {
                    match s.status {
                        onethy_protocol::McpConnectionStatus::Configured => {
                            onethy_protocol::v2::McpStatusV2::Standby
                        }
                        onethy_protocol::McpConnectionStatus::Connected => {
                            onethy_protocol::v2::McpStatusV2::Connected
                        }
                        onethy_protocol::McpConnectionStatus::Disabled => {
                            onethy_protocol::v2::McpStatusV2::Disabled
                        }
                        onethy_protocol::McpConnectionStatus::Error => {
                            onethy_protocol::v2::McpStatusV2::Failed {
                                error: s.error.clone().unwrap_or_default(),
                            }
                        }
                    }
                } else if saved.enabled {
                    onethy_protocol::v2::McpStatusV2::Standby
                } else {
                    onethy_protocol::v2::McpStatusV2::Disabled
                };
                out.push(McpServerV2 {
                    name: saved.name.clone(),
                    status,
                    title: None,
                    integration_id: None,
                });
            }
        }
        for s in live {
            if hidden.contains(s.name.as_str()) {
                continue;
            }
            if !out.iter().any(|o| o.name == s.name) {
                out.push(McpServerV2 {
                    name: s.name,
                    status: match s.status {
                        onethy_protocol::McpConnectionStatus::Configured => {
                            onethy_protocol::v2::McpStatusV2::Standby
                        }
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
        let _ = self
            .goals
            .set_status_for_session(session_id, "paused", "Objetivo pausado pelo usuário.");
        let aborted = if let Some(handle) = self.v2.active_runs.write().expect("runs").remove(session_id) {
            handle.abort();
            true
        } else {
            false
        };
        self.v2
            .permissions
            .write()
            .expect("perms v2")
            .retain(|_, (req, _)| req.session_id != session_id);
        self.v2
            .forms
            .write()
            .expect("forms v2")
            .retain(|_, (val, _)| {
                val.get("sessionID").and_then(Value::as_str) != Some(session_id)
            });

        let now = now_ms();
        if let Ok(Some(mut s)) = self.store.get_session_v2(session_id) {
            let was_busy = s.time.busy.is_some();
            if aborted || was_busy {
                let dir = s.location.directory.clone();
                s.time.busy = None;
                s.time.idle = Some(now);
                s.time.updated = now;
                s.outcome = Some("interrupted".to_string());
                let _ = self.store.put_session_v2(&s);

                let idle_msg = PublicSessionMessage::Idle {
                    id: format!("msg_{}", uuid::Uuid::new_v4().simple()),
                    outcome: "interrupted".to_string(),
                    error: None,
                    metadata: None,
                    time: MessageTimeV2 {
                        created: now,
                        streamed: None,
                        completed: Some(now),
                    },
                };
                let _ = self.store.append_message_v2(session_id, &idle_msg);
                self.emit_v2(
                    "session.execution.interrupted",
                    Some(&dir),
                    json!({ "sessionID": session_id, "reason": "user" }),
                );
                self.emit_v2(
                    "session.updated",
                    Some(&dir),
                    serde_json::to_value(&s).unwrap_or_default(),
                );
            }
        } else if aborted {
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
        } else if decision == "never" || decision == "reject_always" {
            let saved = SavedPermissionV2 {
                id: format!("sp_{}", uuid::Uuid::new_v4().simple()),
                project_id: None,
                action: req.action.clone(),
                resource: req.resources.first().cloned().unwrap_or_else(|| "*".to_string()),
                effect: "deny".to_string(),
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
        // Check saved permissions first (granular per-tool)
        if let Ok(saved) = self.store.list_saved_permissions() {
            for s in &saved {
                let action_match = s.action == "*" || s.action == tool_name;
                let resource = args.get("path").or_else(|| args.get("filePath")).or_else(|| args.get("command")).and_then(Value::as_str).unwrap_or("*");
                let resource_match = s.resource == "*" || s.resource == resource || (s.resource.ends_with('*') && resource.starts_with(&s.resource[..s.resource.len()-1]));
                if action_match && resource_match {
                    return s.effect == "allow";
                }
            }
        }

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

        let prompt_metadata = req.metadata;
        let user_msg = PublicSessionMessage::User {
            id: msg_id.clone(),
            text: req.text.clone(),
            files: req.files,
            agents: req.agents,
            skills: req.skills,
            metadata: prompt_metadata.clone(),
            time: MessageTimeV2 {
                created,
                streamed: None,
                completed: Some(created),
            },
        };
        self.store.append_message_v2(session_id, &user_msg)?;

        if let Some(meta_model) = prompt_metadata.as_ref().and_then(|m| m.get("model")) {
            let pid = meta_model
                .get("providerID")
                .or_else(|| meta_model.get("provider_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let mid = meta_model
                .get("modelID")
                .or_else(|| meta_model.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let (Some(provider_id), Some(id)) = (pid, mid) {
                let variant = meta_model
                    .get("variant")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string);
                let next_ref = ModelRef {
                    id: id.to_string(),
                    provider_id: provider_id.to_string(),
                    variant,
                };
                if session.model.as_ref() != Some(&next_ref) {
                    session.model = Some(next_ref);
                    session.time.updated = created;
                    let _ = self.store.put_session_v2(&session);
                }
            }
        }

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
            if let Some(prev) = self.v2.active_runs.write().expect("runs").remove(session_id) {
                prev.abort();
            }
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
        let selected_ref = session.model.clone().unwrap_or_else(|| {
            self.v2
                .catalog
                .read()
                .expect("catalog")
                .default_model_ref(&keys, &local)
        });
        // AutoMode & Auto Thinking live in the engine so every client (TUI, Web UI,
        // desktop, API) routes the same way, subagents included: each session routes
        // model and/or thinking effort by its own prompt complexity when enabled.
        let automode = self.config().automode;
        let model_ref = if automode.enabled || automode.thinking_routing {
            let prompt = self
                .store
                .list_messages_v2(session_id)
                .ok()
                .and_then(|msgs| {
                    msgs.iter().rev().find_map(|m| match m {
                        PublicSessionMessage::User { text, .. } => Some(text.clone()),
                        _ => None,
                    })
                })
                .unwrap_or_default();
            crate::automode::route_for_prompt_with_config(
                &self.models_v2(None),
                &selected_ref,
                None,
                &automode,
                &prompt,
            )
        } else {
            selected_ref
        };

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
        let mut model_ref = model_ref.clone();
        let route = {
            let catalog = self.v2.catalog.read().expect("catalog");
            catalog
                .resolve_route(&model_ref.provider_id, &model_ref.id)
                .ok_or_else(|| format!("Unknown provider `{}`", model_ref.provider_id))?
        };
        let mut explicit_key = self
            .v2
            .catalog
            .read()
            .expect("catalog")
            .has_explicit_key(&model_ref.provider_id, saved_keys);
        if model_ref.provider_id.eq_ignore_ascii_case("openai") {
            if let Some(ref current_key) = explicit_key {
                if onethy_providers::is_jwt_token(current_key)
                    && onethy_providers::is_jwt_expired(
                        current_key,
                        chrono::Utc::now().timestamp(),
                    )
                {
                    if let Ok(Some(rt)) = self.store.get_setting("openai_oauth_refresh_token") {
                        if !rt.trim().is_empty() {
                            match OAuthManager::refresh_openai_token(rt.trim()).await {
                                Ok((new_access, maybe_new_rt)) => {
                                    if let Some(next_rt) = maybe_new_rt {
                                        let _ = self
                                            .store
                                            .put_setting("openai_oauth_refresh_token", &next_rt);
                                    }
                                    let _ = self.connect_integration_secret(
                                        "openai",
                                        new_access.clone(),
                                        Some("OAuth".to_string()),
                                        "oauth",
                                    );
                                    explicit_key = Some(new_access);
                                }
                                Err(err) => {
                                    tracing::warn!("[oauth] OpenAI token refresh failed: {err}");
                                }
                            }
                        }
                    }
                }
            }
        }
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

        let mut system_prompt = agent
            .system
            .clone()
            .unwrap_or_else(|| "You are OnethyCode.".to_string());
        // Project & Global Instructions (AGENTS.md, ONETHY.md, CLAUDE.md, global instructions)
        let instructions_block = self.instructions_section_v2(ws_path);
        if !instructions_block.is_empty() {
            system_prompt.push_str("\n\n");
            system_prompt.push_str(&instructions_block);
        }
        // Skill auto-load: content of skills matching the latest user
        // prompt enters this turn's context (same engine path as TUI).
        let mut latest_user_prompt = String::new();
        let mut grill_me_active = false;
        if let Ok(history) = self.store.list_messages_v2(session_id) {
            let mut recent_users: Vec<&str> = history
                .iter()
                .filter_map(|m| match m {
                    PublicSessionMessage::User { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            if let Some(prompt) = recent_users.last().copied() {
                latest_user_prompt = prompt.to_string();
                let matched = self.matched_skills_section(ws_path, prompt);
                if !matched.is_empty() {
                    system_prompt.push_str("\n\n");
                    system_prompt.push_str(&matched);
                }
            }
            if recent_users.len() > 16 {
                recent_users = recent_users.split_off(recent_users.len() - 16);
            }
            grill_me_active = recent_users.iter().any(|txt| {
                let t = txt.trim_start();
                t.eq_ignore_ascii_case("/grill-me")
                    || t.get(..10)
                        .is_some_and(|p| p.eq_ignore_ascii_case("/grill-me ") || p.eq_ignore_ascii_case("/grill-me\n"))
            });
        }
        if grill_me_active {
            system_prompt.push_str("\n\n");
            system_prompt.push_str(onethy_storage::v2_store::GRILL_ME_SYSTEM_DIRECTIVE);
        }
        let goal_mode_active = self.goals.has_running_for_session(session_id) || {
            let t = latest_user_prompt.trim_start();
            t.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("/goal ") || p.eq_ignore_ascii_case("/goal\n"))
                || t.starts_with("[Goal ")
        };
        if goal_mode_active {
            system_prompt.push_str(
                "\n\n## Persistent /goal Autonomous Mode\n\
                 You are operating in persistent `/goal` mode.\n\
                 - NEVER stop early just to announce or narrate what you are going to click, type, inspect, or try next — invoke the tool immediately in this same step.\n\
                 - Keep working across steps and verifying visually/programmatically until the ENTIRE goal is accomplished.\n\
                 - Only return a final text-only response when you are 100% finished (include `[GOAL_DONE]` at the end) OR when you genuinely hit a blocker that requires human action such as login, 2FA, CAPTCHA, or a decision (include `[GOAL_BLOCKED]` at the end and explain clearly what you need).",
            );
        }
        #[cfg(windows)]
        {
            system_prompt.push_str(
                "\n\nNative Windows Desktop Control: `desktop_control` is built directly into OnethyCode (Win32 + UI Automation, no MCP or external packages required). Use it whenever the user asks to view/control Windows apps, click, type, press hotkeys, inspect UIA `@eN` elements, manage windows/processes, read/write clipboard, or take desktop screenshots (screenshots automatically attach for vision).",
            );
        }
        system_prompt.push_str(
            "\n\nExecution discipline: Never end a response merely narrating what you plan to inspect, edit, click, or run next — invoke the tool directly in the same step and continue until the requested task is completed or genuinely blocked on user input.",
        );
        // Fire before_prompt hooks (non-blocking) when enabled hooks match
        let turn_hooks = self.hooks_v2(Some(ws_path));
        if !turn_hooks.is_empty() {
            let before_payload = json!({
                "event": "before_prompt",
                "sessionID": session_id,
                "agent": agent_id,
                "prompt": latest_user_prompt,
            });
            let _ = crate::hooks_runtime::run_matching_hooks(
                &turn_hooks,
                "before_prompt",
                &before_payload,
                ws_path,
            )
            .await;
        }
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
        // Upgrade legacy low 16-step cap so multi-step coding/browser tasks never stop mid-work.
        let max_steps = if cfg.max_steps <= 16 { 120 } else { cfg.max_steps };
        let always_allowed = Arc::new(RwLock::new(
            cfg.always_allowed_tools.iter().cloned().collect::<BTreeSet<String>>(),
        ));
        let registry = &self.tools;

        let mut step = 0usize;
        let mut empty_retries = 0usize;
        let mut stream_retries = 0usize;
        let mut midstream_continues = 0usize;
        let mut continuation_nudges = 0usize;
        let mut pending_continuation_nudge: Option<String> = None;
        while step < max_steps {
            step += 1;
            let history_v2 = self
                .store
                .list_messages_v2(session_id)
                .map_err(|e| e.to_string())?;
            let latest_user_greeting = step == 1 && is_pure_greeting_turn(&history_v2);
            let effective_effort = if latest_user_greeting && self.config().automode.thinking_routing
            {
                reasoning_effort.as_deref().map(|eff| match eff {
                    "none" | "minimal" | "low" => eff.to_string(),
                    _ => "low".to_string(),
                })
            } else {
                reasoning_effort.clone()
            };
            let step_model_ref = ModelRef {
                id: model_ref.id.clone(),
                provider_id: model_ref.provider_id.clone(),
                variant: effective_effort.clone(),
            };
            let effective_tools = if latest_user_greeting {
                Vec::new()
            } else {
                step_tools.clone()
            };
            let mut history = convert_v2_to_completion_messages(session_id, &history_v2);
            if let Some(nudge) = pending_continuation_nudge.take() {
                history.push(Message {
                    id: format!("msg_nudge_{step}"),
                    session_id: session_id.to_string(),
                    role: MessageRole::User,
                    parts: vec![ContentPart::Text { text: nudge }],
                    created_at: chrono::Utc::now(),
                });
            }
            let estimated_input_tokens: u64 = {
                let mut chars = system_prompt.chars().count();
                for msg in &history {
                    for part in &msg.parts {
                        chars += match part {
                            ContentPart::Text { text } => text.chars().count(),
                            ContentPart::Reasoning { text } => text.chars().count(),
                            ContentPart::ToolUse { name, input, .. } => {
                                name.len() + input.to_string().chars().count()
                            }
                            ContentPart::ToolResult { name, output, .. } => {
                                name.len() + output.chars().count()
                            }
                            ContentPart::Image { .. } => 3_000,
                        };
                    }
                }
                for tool in &effective_tools {
                    chars += tool.name.len()
                        + tool.description.chars().count()
                        + tool.input_schema.to_string().chars().count();
                }
                (chars as u64).div_ceil(4).max(1)
            };

            let assistant_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
            let started = now_ms();
            let placeholder_msg = PublicSessionMessage::Assistant {
                id: assistant_id.clone(),
                agent: agent_id.to_string(),
                model: step_model_ref.clone(),
                content: Vec::new(),
                finish: None,
                cost: Some(0.0),
                tokens: None,
                error: None,
                snapshot: None,
                metadata: None,
                time: MessageTimeV2 {
                    created: started,
                    streamed: Some(started),
                    completed: None,
                },
            };
            let _ = self.store.append_message_v2(session_id, &placeholder_msg);
            self.emit_v2(
                "session.step.started",
                Some(&dir),
                json!({
                    "sessionID": session_id,
                    "assistantMessageID": assistant_id,
                    "agent": agent_id,
                    "model": step_model_ref,
                    "started": started
                }),
            );

            let step_started = std::time::Instant::now();
            tracing::info!(
                "[llm] step={} provider={} model={} variant={:?} reasoning={} messages={} tools={}",
                step,
                model_ref.provider_id,
                model_ref.id,
                effective_effort,
                enable_reasoning,
                history.len(),
                effective_tools.len()
            );

            let mut parts: Vec<AssistantContentPart> = Vec::new();
            let first_attempt = provider
                .stream_completion(CompletionRequest {
                    model: model_ref.id.clone(),
                    system_prompt: system_prompt.clone(),
                    messages: history.clone(),
                    tools: effective_tools,
                    reasoning_effort: effective_effort,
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
                        self.failover
                            .record_failure(&model_ref.provider_id, &model_ref.id, &raw);
                        if crate::failover::FailoverManager::should_failover(&raw) {
                            let available: Vec<(String, String)> = self
                                .models_v2(None)
                                .into_iter()
                                .filter(|m| m.status == "active")
                                .map(|m| (m.provider_id, m.id))
                                .collect();
                            if let Some(fb) = self.failover.select_fallback(
                                &model_ref.provider_id,
                                &model_ref.id,
                                &available,
                            ) {
                                let fb_provider = {
                                    let catalog = self.v2.catalog.read().expect("catalog");
                                    catalog.resolve_route(&fb.provider_id, &fb.model_id).map(|r| {
                                        let key = catalog.has_explicit_key(&fb.provider_id, saved_keys);
                                        ConfiguredProvider::new(catalog.to_provider_config(&r, key))
                                    })
                                };
                                if let Some(fb_provider) = fb_provider {
                                    tracing::warn!(
                                        "[failover] Switching {}/{} -> {}/{} after error: {}",
                                        model_ref.provider_id,
                                        model_ref.id,
                                        fb.provider_id,
                                        fb.model_id,
                                        raw
                                    );
                                    if let Ok(fb_stream) = fb_provider
                                        .stream_completion(CompletionRequest {
                                            model: fb.model_id.clone(),
                                            system_prompt: system_prompt.clone(),
                                            messages: history,
                                            tools: step_tools.clone(),
                                            reasoning_effort: None,
                                            supports_reasoning: false,
                                        })
                                        .await
                                    {
                                        model_ref = ModelRef {
                                            provider_id: fb.provider_id,
                                            id: fb.model_id,
                                            variant: None,
                                        };
                                        fb_stream
                                    } else {
                                        tracing::error!(
                                            "[llm] Provider error provider={} model={}: {}",
                                            model_ref.provider_id,
                                            model_ref.id,
                                            raw
                                        );
                                        return Err(friendly_provider_error(&raw));
                                    }
                                } else {
                                    tracing::error!(
                                        "[llm] Provider error provider={} model={}: {}",
                                        model_ref.provider_id,
                                        model_ref.id,
                                        raw
                                    );
                                    return Err(friendly_provider_error(&raw));
                                }
                            } else {
                                tracing::error!(
                                    "[llm] Provider error provider={} model={}: {}",
                                    model_ref.provider_id,
                                    model_ref.id,
                                    raw
                                );
                                return Err(friendly_provider_error(&raw));
                            }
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
            let mut usage_input: u64 = 0;
            let mut usage_output: u64 = 0;
            let mut usage_reasoning: u64 = 0;
            let mut usage_cache_read: u64 = 0;
            let mut usage_cache_write: u64 = 0;
            let mut pending_calls: Vec<(String, String, Value)> = Vec::new();
            let mut stream_retry_needed: Option<String> = None;
            let mut stream_continue_needed = false;

            loop {
                let next_chunk = tokio::time::timeout(
                    std::time::Duration::from_secs(90),
                    stream.next(),
                )
                .await;
                let item = match next_chunk {
                    Ok(Some(item)) => item,
                    Ok(None) => break,
                    Err(_) => {
                        let msg = format!(
                            "Stream stalled for >90s without receiving chunks from {}/{}",
                            model_ref.provider_id, model_ref.id
                        );
                        tracing::warn!("[llm] {msg}");
                        if total_text_chars == 0 && pending_calls.is_empty() && stream_retries < 1 {
                            stream_retries += 1;
                            stream_retry_needed = Some(msg);
                            break;
                        }
                        if total_text_chars > 0 || !pending_calls.is_empty() {
                            // Keep whatever was already streamed and finish cleanly instead of hanging forever.
                            break;
                        }
                        return Err(format!(
                            "O provedor {}/{} travou sem responder por mais de 90s. Tente novamente ou troque de modelo.",
                            model_ref.provider_id, model_ref.id
                        ));
                    }
                };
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
                    Ok(StreamDelta::Usage {
                        input_tokens,
                        output_tokens,
                        reasoning_tokens,
                        cache_read_tokens,
                        cache_write_tokens,
                    }) => {
                        if input_tokens > 0 {
                            usage_input = input_tokens;
                        }
                        if output_tokens > 0 {
                            usage_output = output_tokens;
                        }
                        if reasoning_tokens > 0 {
                            usage_reasoning = reasoning_tokens;
                        }
                        if cache_read_tokens > 0 {
                            usage_cache_read = cache_read_tokens;
                        }
                        if cache_write_tokens > 0 {
                            usage_cache_write = cache_write_tokens;
                        }
                    }
                    Ok(StreamDelta::Done) => {}
                    Err(e) => {
                        let raw = e.to_string();
                        let lower = raw.to_ascii_lowercase();
                        let is_transient = raw.contains("status 429")
                            || raw.contains("status 500")
                            || raw.contains("status 502")
                            || raw.contains("status 503")
                            || raw.contains("status 504")
                            || raw.contains("status 529")
                            || lower.contains("internalservererror")
                            || lower.contains("overloaded")
                            || lower.contains("bad gateway")
                            || lower.contains("service unavailable")
                            || lower.contains("error decoding response body")
                            || lower.contains("http error:")
                            || lower.contains("connection reset")
                            || lower.contains("connection closed")
                            || lower.contains("broken pipe")
                            || lower.contains("unexpected eof")
                            || lower.contains("incomplete message")
                            || lower.contains("stream closed")
                            || lower.contains("timed out")
                            || lower.contains("body error");
                        if is_transient
                            && total_text_chars == 0
                            && pending_calls.is_empty()
                            && stream_retries < 3
                        {
                            stream_retries += 1;
                            tracing::warn!(
                                "[llm] Transient stream error provider={} model={} (retry {}/3): {}",
                                model_ref.provider_id,
                                model_ref.id,
                                stream_retries,
                                raw
                            );
                            stream_retry_needed = Some(raw);
                            break;
                        }
                        if is_transient && !pending_calls.is_empty() {
                            tracing::warn!(
                                "[llm] Transient stream error after {} tool call(s) received; executing received calls: {}",
                                pending_calls.len(),
                                raw
                            );
                            break;
                        }
                        if is_transient
                            && total_text_chars > 0
                            && pending_calls.is_empty()
                            && midstream_continues < 2
                        {
                            midstream_continues += 1;
                            stream_continue_needed = true;
                            tracing::warn!(
                                "[llm] Transient stream drop mid-response provider={} model={} (continue {}/2): {}",
                                model_ref.provider_id,
                                model_ref.id,
                                midstream_continues,
                                raw
                            );
                            break;
                        }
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

            if let Some(_retry_reason) = stream_retry_needed {
                if reasoning_open {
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
                }
                self.emit_v2(
                    "session.step.ended",
                    Some(&dir),
                    json!({
                        "sessionID": session_id,
                        "assistantMessageID": assistant_id,
                        "finish": "retry",
                        "cost": 0.0
                    }),
                );
                let backoff_ms = match stream_retries {
                    1 => 1000,
                    2 => 2500,
                    _ => 5000,
                };
                tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                continue;
            }
            stream_retries = 0;

            self.failover.record_success(
                &model_ref.provider_id,
                &model_ref.id,
                usage_input,
                usage_output,
                usage_reasoning,
                0.0,
            );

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

            let mut step_touched_files: BTreeSet<String> = BTreeSet::new();
            // Fan out ALL independent subagent calls concurrently (no fixed limit).
            let subagent_indices: Vec<usize> = pending_calls
                .iter()
                .enumerate()
                .filter(|(_, (_, name, _))| name == "subagent")
                .map(|(i, _)| i)
                .collect();
            if subagent_indices.len() > 1 {
                tracing::info!(
                    "[subagent] dispatching {} subagents in parallel",
                    subagent_indices.len()
                );
            }
            // Execute subagent tool calls concurrently when more than one is requested.
            if subagent_indices.len() > 1 {
                let mut join_set = tokio::task::JoinSet::new();
                for idx in &subagent_indices {
                    let idx = *idx;
                    let (call_id, name, arguments) = &pending_calls[idx];
                    let subagent_session = Arc::new(std::sync::Mutex::new(None::<Value>));
                    let tool_ctx = ToolContext {
                        workspace_dir: ws_path.to_path_buf(),
                        permission_mode: self.config().permission_mode,
                        memory_bank: Arc::clone(&self.memory_bank),
                        always_allowed: Arc::clone(&always_allowed),
                        approval: None,
                        session_id: Some(session_id.to_string()),
                        active_model: Some(model_ref.clone()),
                        bridge: Some(Arc::new(EngineBridge(Arc::clone(self), Some((
                            assistant_id.clone(), call_id.clone(), Arc::clone(&subagent_session),
                        ))))),
                        browser: Some(Arc::clone(&self.browser)),
                    };
                    let engine_clone = Arc::clone(self);
                    let call_id = call_id.clone();
                    let name = name.clone();
                    let arguments = arguments.clone();
                    let meta_slot = Arc::clone(&subagent_session);
                    join_set.spawn(async move {
                        let result = engine_clone.tools.call(&name, arguments.clone(), &tool_ctx).await;
                        let meta = meta_slot.lock().ok().and_then(|g| g.clone());
                        (idx, call_id, name, arguments, result, meta)
                    });
                }
                // Collect results into a map keyed by original index.
                let mut parallel_results: std::collections::HashMap<
                    usize,
                    (String, String, Value, _, Option<Value>),
                > = std::collections::HashMap::new();
                while let Some(res) = join_set.join_next().await {
                    if let Ok((idx, call_id, name, arguments, result, meta)) = res {
                        parallel_results.insert(idx, (call_id, name, arguments, result, meta));
                    }
                }
                // Replace the subagent entries in pending_calls with a sentinel so the
                // sequential loop below skips them; we handle their results here.
                for idx in &subagent_indices {
                    pending_calls[*idx] = (String::new(), "__subagent_done__".to_string(), Value::Null);
                }
                // Process each parallel result through the normal result-handling path.
                for idx in &subagent_indices {
                    if let Some((call_id, name, arguments, result, meta)) = parallel_results.remove(idx) {
                        let (output, is_error) = match result {
                            Ok(res) => (res.output, res.is_error),
                            Err(e) => (e.to_string(), true),
                        };
                        // Emit tool result events and append to parts (same as sequential path).
                        let mut meta_obj = match meta {
                            Some(Value::Object(m)) => m,
                            _ => serde_json::Map::new(),
                        };
                        meta_obj.insert(
                            "status".to_string(),
                            json!(if is_error { "failed" } else { "completed" }),
                        );
                        let meta_value = Value::Object(meta_obj);
                        self.emit_v2(
                            "session.tool.result",
                            Some(&dir),
                            json!({
                                "sessionID": session_id,
                                "assistantMessageID": assistant_id,
                                "id": call_id,
                                "output": output,
                                "isError": is_error,
                                "metadata": meta_value,
                                "executed": true
                            }),
                        );
                        self.emit_v2(
                            if is_error { "session.tool.failed" } else { "session.tool.success" },
                            Some(&dir),
                            json!({
                                "sessionID": session_id,
                                "assistantMessageID": assistant_id,
                                "id": call_id,
                                "content": [{ "type": "text", "text": output }],
                                "metadata": meta_value,
                                "executed": true
                            }),
                        );
                        parts.push(AssistantContentPart::Tool {
                            id: call_id.clone(),
                            name: name.clone(),
                            executed: Some(!is_error),
                            time: ToolTimeV2 {
                                created: started,
                                ran: Some(now_ms()),
                                completed: Some(now_ms()),
                            },
                            state: if is_error {
                                AssistantToolState::Error {
                                    input: arguments.clone(),
                                    error: StructuredError {
                                        error_type: "ToolError".to_string(),
                                        message: output.clone(),
                                        status: None,
                                        retry_after_ms: None,
                                    },
                                    content: None,
                                    metadata: Some(meta_value.clone()),
                                }
                            } else {
                                AssistantToolState::Completed {
                                    input: arguments.clone(),
                                    content: vec![ToolContentV2::Text { text: output.clone() }],
                                    metadata: Some(meta_value.clone()),
                                }
                            },
                        });
                    }
                }
            }
            // Group consecutive read-only tool calls into parallel waves (zero quality/ordering change:
            // read-only calls run concurrently via join_all, while mutating/shell/browser/desktop/MCP
            // calls remain strictly sequential in exact LLM order).
            let current_mode_wave = self.config().permission_mode;
            let has_pre_hooks = !turn_hooks.is_empty();
            let can_parallelize_call = |name: &str, arguments: &Value| -> bool {
                if has_pre_hooks || self.mcp.has_tool(name) || !is_parallel_readonly_tool(name, arguments) {
                    return false;
                }
                !(current_mode_wave == PermissionMode::Interactive
                    && !always_allowed.read().expect("allowed").contains(name)
                    && registry.requires_approval(name))
            };
            let mut call_waves: Vec<Vec<usize>> = Vec::new();
            let mut idx = 0usize;
            while idx < pending_calls.len() {
                let (_, name, arguments) = &pending_calls[idx];
                if name != "__subagent_done__" && can_parallelize_call(name, arguments) {
                    let mut wave = vec![idx];
                    idx += 1;
                    while idx < pending_calls.len() {
                        let (_, next_name, next_args) = &pending_calls[idx];
                        if next_name != "__subagent_done__" && can_parallelize_call(next_name, next_args) {
                            wave.push(idx);
                            idx += 1;
                        } else {
                            break;
                        }
                    }
                    call_waves.push(wave);
                } else {
                    call_waves.push(vec![idx]);
                    idx += 1;
                }
            }

            for wave in call_waves {
                // Fast parallel path when 2+ consecutive read-only tools appear in one LLM step
                let mut precomputed: Vec<Option<(String, bool, u64)>> = vec![None; wave.len()];
                if wave.len() > 1 {
                    let mut futs = Vec::with_capacity(wave.len());
                    for &call_idx in &wave {
                        let (call_id, name, arguments) = &pending_calls[call_idx];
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
                        tracing::info!(
                            "[tool] start(parallel) name={} call_id={} session={}",
                            name,
                            call_id,
                            session_id
                        );
                        let tool_ctx = ToolContext {
                            workspace_dir: ws_path.to_path_buf(),
                            permission_mode: current_mode_wave,
                            memory_bank: Arc::clone(&self.memory_bank),
                            always_allowed: Arc::clone(&always_allowed),
                            approval: None,
                            session_id: Some(session_id.to_string()),
                            active_model: Some(model_ref.clone()),
                            bridge: Some(Arc::new(EngineBridge(Arc::clone(self), None))),
                            browser: Some(Arc::clone(&self.browser)),
                        };
                        let name_owned = name.clone();
                        let args_owned = arguments.clone();
                        futs.push(async move {
                            let started_at = std::time::Instant::now();
                            let res = match registry.call(&name_owned, args_owned, &tool_ctx).await {
                                Ok(r) => (r.output, r.is_error),
                                Err(e) => (e.to_string(), true),
                            };
                            (res.0, res.1, started_at.elapsed().as_millis() as u64)
                        });
                    }
                    let results = futures_util::future::join_all(futs).await;
                    for (slot, res) in precomputed.iter_mut().zip(results) {
                        *slot = Some(res);
                    }
                }

                for (pos, call_idx) in wave.into_iter().enumerate() {
                    let (call_id, name, arguments) = &pending_calls[call_idx];
                    if name == "__subagent_done__" {
                        continue;
                    }
                    let subagent_session = Arc::new(std::sync::Mutex::new(None::<Value>));
                    let mut pre_edit_files = Vec::new();
                    let (mut output, is_error, elapsed_ms) = if let Some(done) = precomputed[pos].take() {
                        done
                    } else {
                        // Re-read permission_mode dynamically so toggling Autopilot <-> Interactive
                        // takes effect immediately without restarting the run.
                        let current_mode = self.config().permission_mode;
                        let needs_prompt = current_mode == PermissionMode::Interactive
                            && !always_allowed.read().expect("allowed").contains(name)
                            && registry.requires_approval(name);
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
                        if !turn_hooks.is_empty() {
                            let pre_payload = json!({
                                "event": "before_tool",
                                "sessionID": session_id,
                                "tool": name,
                                "input": arguments,
                            });
                            let pre_results = crate::hooks_runtime::run_matching_hooks(
                                &turn_hooks,
                                "before_tool",
                                &pre_payload,
                                ws_path,
                            )
                            .await;
                            if let Some(blocker) = pre_results
                                .iter()
                                .find(|r| r["blocked"].as_bool() == Some(true))
                            {
                                let hook_id = blocker["id"].as_str().unwrap_or("hook");
                                let detail = blocker["output"].as_str().unwrap_or("").trim();
                                let err = if detail.is_empty() {
                                    format!("Blocked by before_tool hook `{hook_id}`")
                                } else {
                                    format!("Blocked by before_tool hook `{hook_id}`: {detail}")
                                };
                                self.emit_v2(
                                    "session.tool.error",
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
                                        error: StructuredError {
                                            error_type: "HookBlocked".to_string(),
                                            message: err,
                                            status: None,
                                            retry_after_ms: None,
                                        },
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
                            always_allowed: Arc::clone(&always_allowed),
                            approval: None,
                            session_id: Some(session_id.to_string()),
                            active_model: Some(model_ref.clone()),
                            bridge: Some(Arc::new(EngineBridge(Arc::clone(self), Some((
                                assistant_id.clone(), call_id.clone(), Arc::clone(&subagent_session),
                            ))))),
                            browser: Some(Arc::clone(&self.browser)),
                        };
                        pre_edit_files = collect_mutated_files(name, arguments, ws_path);
                        for (_, full_path, _) in &pre_edit_files {
                            self.v2
                                .snapshots
                                .record_file_before_edit(session_id, &assistant_id, full_path);
                        }

                        let tool_started = std::time::Instant::now();
                        tracing::info!("[tool] start name={} call_id={} session={}", name, call_id, session_id);
                        let (out, err_flag) = if self.mcp.has_tool(name) {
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
                        (out, err_flag, tool_started.elapsed().as_millis() as u64)
                    };
                let mut tool_meta = serde_json::Map::new();
                if let Ok(child) = subagent_session.lock() {
                    if let Some(Value::Object(meta)) = child.as_ref() {
                        for (k, v) in meta {
                            tool_meta.insert(k.clone(), v.clone());
                        }
                        tool_meta.insert(
                            "status".to_string(),
                            json!(if is_error { "failed" } else { "completed" }),
                        );
                    }
                }
                if !is_error && !pre_edit_files.is_empty() {
                    let mut diag_map = serde_json::Map::new();
                    let mut file_diffs: Vec<FileDiffInfoV2> = Vec::new();
                    for (rel_path, full_path, before_content) in &pre_edit_files {
                        if full_path.is_file() {
                            crate::formatter::format_file_if_supported(full_path).await;
                            if let Ok(diags) = self.lsp.notify_file_changed(ws_path, full_path).await {
                                let diag_items: Vec<Value> = diags
                                    .iter()
                                    .filter(|d| d.severity == "error" || d.severity == "warning")
                                    .take(8)
                                    .map(|d| {
                                        json!({
                                            "range": {
                                                "start": {
                                                    "line": d.line.saturating_sub(1),
                                                    "character": d.character.saturating_sub(1),
                                                }
                                            },
                                            "message": d.message,
                                            "severity": if d.severity == "error" { 1 } else { 2 },
                                        })
                                    })
                                    .collect();
                                if !diag_items.is_empty() {
                                    diag_map.insert(rel_path.clone(), Value::Array(diag_items));
                                }
                                let errs: Vec<String> = diags
                                    .into_iter()
                                    .filter(|d| d.severity == "error" || d.severity == "warning")
                                    .take(8)
                                    .map(|d| format!("L{}:{} [{}] {}", d.line, d.character, d.severity, d.message))
                                    .collect();
                                if !errs.is_empty() {
                                    output.push_str("\n\n[LSP diagnostics]\n");
                                    output.push_str(&errs.join("\n"));
                                }
                            }
                        }
                        let after_content = if full_path.is_file() {
                            std::fs::read_to_string(full_path).ok()
                        } else {
                            None
                        };
                        if let Some(diff) = crate::git::build_unified_file_diff(
                            rel_path,
                            before_content.as_deref(),
                            after_content.as_deref(),
                        ) {
                            step_touched_files.insert(diff.file.clone());
                            file_diffs.push(diff);
                        }
                    }
                    if !file_diffs.is_empty() {
                        tool_meta.insert("files".to_string(), json!(file_diffs));
                    }
                    if !diag_map.is_empty() {
                        tool_meta.insert("diagnostics".to_string(), Value::Object(diag_map));
                    }
                }
                if !turn_hooks.is_empty() {
                    let hooks_snapshot = turn_hooks.clone();
                    let hook_payload = json!({
                        "event": "after_tool",
                        "sessionID": session_id,
                        "tool": name,
                        "isError": is_error,
                    });
                    let hook_ws = ws_path.to_path_buf();
                    tokio::spawn(async move {
                        let _ = crate::hooks_runtime::run_matching_hooks(
                            &hooks_snapshot,
                            "after_tool",
                            &hook_payload,
                            &hook_ws,
                        )
                        .await;
                    });
                }
                if let Ok(mut st) = self.v2.tool_stats.write() {
                    let entry = st.entry(name.to_string()).or_insert((0, 0, 0, 0));
                    entry.0 += 1;
                    if is_error {
                        entry.2 += 1;
                    } else {
                        entry.1 += 1;
                    }
                    entry.3 += elapsed_ms;
                }
                if is_error {
                    tracing::warn!(
                        "[tool] failed name={} call_id={} duration_ms={} bytes={}",
                        name,
                        call_id,
                        elapsed_ms,
                        output.len()
                    );
                } else {
                    tracing::info!(
                        "[tool] done name={} call_id={} duration_ms={} bytes={}",
                        name,
                        call_id,
                        elapsed_ms,
                        output.len()
                    );
                }
                let mut content = vec![ToolContentV2::Text { text: output.clone() }];
                if !is_error && matches!(name.as_str(), "generate_image" | "image_generation") {
                    if let Ok(parsed) = serde_json::from_str::<Value>(&output) {
                        if let Some(summary) = parsed.get("summary").and_then(Value::as_str) {
                            content[0] = ToolContentV2::Text {
                                text: summary.to_string(),
                            };
                        }
                        if let Some(model) = parsed.get("model").and_then(Value::as_str) {
                            tool_meta.insert("model".to_string(), json!(model));
                        }
                        if let Some(cnt) = parsed.get("count").and_then(Value::as_u64) {
                            tool_meta.insert("count".to_string(), json!(cnt));
                        }
                        if let Some(saved) = parsed.get("savedPaths").and_then(Value::as_array) {
                            if !saved.is_empty() {
                                tool_meta.insert("savedPaths".to_string(), Value::Array(saved.clone()));
                            }
                        }
                        if let Some(imgs) = parsed.get("images").and_then(Value::as_array) {
                            for img in imgs {
                                if let Some(uri) = img.get("uri").and_then(Value::as_str) {
                                    let mime = img
                                        .get("mime")
                                        .and_then(Value::as_str)
                                        .unwrap_or("image/png")
                                        .to_string();
                                    let img_name = img
                                        .get("name")
                                        .and_then(Value::as_str)
                                        .map(ToString::to_string);
                                    content.push(ToolContentV2::File {
                                        uri: uri.to_string(),
                                        mime,
                                        name: img_name,
                                    });
                                }
                            }
                        }
                    }
                }
                if !is_error
                    && (matches!(name.as_str(), "browser_take_screenshot" | "browser_screenshot")
                        || (name == "browser"
                            && matches!(
                                arguments.get("action").and_then(Value::as_str),
                                Some("screenshot" | "take_screenshot")
                            )))
                {
                    let explicit_opt_out = arguments
                        .get("includeImage")
                        .and_then(Value::as_bool)
                        .is_some_and(|v| !v);
                    if !explicit_opt_out {
                        let shot_path = output
                            .strip_prefix("Screenshot saved to ")
                            .map(|s| PathBuf::from(s.trim()))
                            .or_else(|| {
                                serde_json::from_str::<Value>(&output)
                                    .ok()
                                    .and_then(|v| v.get("path").and_then(Value::as_str).map(PathBuf::from))
                            });
                        if let Some(shot_path) = shot_path {
                            if let Ok(bytes) = std::fs::read(&shot_path) {
                                if bytes.len() <= 4_000_000 {
                                    let uri = match save_media_blob(&bytes) {
                                        Ok(hash) => format!("media:{hash}"),
                                        Err(_) => {
                                            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                                            format!("data:image/png;base64,{b64}")
                                        }
                                    };
                                    content.push(ToolContentV2::File {
                                        uri,
                                        mime: "image/png".to_string(),
                                        name: Some("browser-screenshot.png".to_string()),
                                    });
                                }
                            }
                        }
                    }
                }
                if !is_error && matches!(name.as_str(), "desktop_control" | "read_media") {
                    if let Ok(parsed) = serde_json::from_str::<Value>(&output) {
                        if let Some(path_str) = parsed.get("path").and_then(Value::as_str) {
                            let lower = path_str.to_ascii_lowercase();
                            let img_mime = parsed
                                .get("mime")
                                .and_then(Value::as_str)
                                .filter(|m| m.starts_with("image/"))
                                .map(ToString::to_string)
                                .or_else(|| {
                                    if lower.ends_with(".png") {
                                        Some("image/png".to_string())
                                    } else if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
                                        Some("image/jpeg".to_string())
                                    } else if lower.ends_with(".webp") {
                                        Some("image/webp".to_string())
                                    } else if lower.ends_with(".gif") {
                                        Some("image/gif".to_string())
                                    } else {
                                        None
                                    }
                                });
                            if let Some(mime) = img_mime {
                                let shot_path = PathBuf::from(path_str.trim());
                                if let Ok(bytes) = std::fs::read(&shot_path) {
                                    if bytes.len() <= 6_000_000 {
                                        let uri = match save_media_blob(&bytes) {
                                            Ok(hash) => format!("media:{hash}"),
                                            Err(_) => {
                                                let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                                                format!("data:{mime};base64,{b64}")
                                            }
                                        };
                                        let fname = shot_path
                                            .file_name()
                                            .and_then(|s| s.to_str())
                                            .unwrap_or("image.png")
                                            .to_string();
                                        content.push(ToolContentV2::File {
                                            uri,
                                            mime,
                                            name: Some(fname),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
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
                            "metadata": tool_meta,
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
                            metadata: Some(Value::Object(tool_meta)),
                        },
                    });
                } else {
                    let meta_value = Value::Object(tool_meta);
                    self.emit_v2(
                        "session.tool.success",
                        Some(&dir),
                        json!({
                            "sessionID": session_id,
                            "assistantMessageID": assistant_id,
                            "id": call_id,
                            "content": content,
                            "metadata": meta_value,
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
                            metadata: Some(meta_value),
                        },
                    });
                }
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
            let tool_args_chars: usize = pending_calls
                .iter()
                .map(|(_, n, a)| n.len() + a.to_string().chars().count())
                .sum();
            let resolved_input = if usage_input > 0 {
                usage_input
            } else if usage_cache_read > 0 {
                usage_cache_read
            } else {
                estimated_input_tokens
            };
            let resolved_output = if usage_output > 0 {
                usage_output
            } else {
                ((total_text_chars + tool_args_chars) as u64).div_ceil(4).max(1)
            };
            let resolved_reasoning = if usage_reasoning > 0 {
                usage_reasoning
            } else {
                (total_reasoning_chars as u64).div_ceil(4)
            };
            let tokens = TokenUsageInfo {
                input: resolved_input,
                output: resolved_output,
                reasoning: resolved_reasoning,
                cache: TokenCacheInfo {
                    read: usage_cache_read,
                    write: usage_cache_write,
                },
            };
            let step_cost = {
                let tier = self
                    .v2
                    .catalog
                    .read()
                    .ok()
                    .and_then(|cat| {
                        cat.providers
                            .get(&step_model_ref.provider_id)
                            .and_then(|rec| rec.models.iter().find(|m| m.id == step_model_ref.id))
                            .and_then(|m| m.cost.first().cloned())
                    });
                if let Some(t) = tier {
                    let non_cached_in = tokens.input.saturating_sub(tokens.cache.read) as f64;
                    (non_cached_in * t.input
                        + (tokens.output + tokens.reasoning) as f64 * t.output
                        + tokens.cache.read as f64 * t.cache.read
                        + tokens.cache.write as f64 * t.cache.write)
                        / 1_000_000.0
                } else {
                    0.0
                }
            };
            let done_ms = now_ms();
            let snapshot = (!step_touched_files.is_empty()).then(|| AssistantSnapshotV2 {
                files: step_touched_files.into_iter().collect(),
            });
            let step_text_combined: String = parts
                .iter()
                .filter_map(|p| match p {
                    AssistantContentPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            let assistant_msg = PublicSessionMessage::Assistant {
                id: assistant_id.clone(),
                agent: agent_id.to_string(),
                model: step_model_ref.clone(),
                content: parts,
                finish: Some(finish.to_string()),
                cost: Some(step_cost),
                tokens: Some(tokens.clone()),
                error: None,
                snapshot: snapshot.clone(),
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
            if let Ok(Some(mut sess)) = self.store.get_session_v2(session_id) {
                sess.tokens = tokens.clone();
                sess.cost += step_cost;
                sess.time.updated = done_ms;
                let _ = self.store.put_session_v2(&sess);
                self.emit_v2(
                    "session.updated",
                    Some(&dir),
                    serde_json::to_value(&sess).unwrap_or_default(),
                );
            }
            let mut ended_payload = json!({
                "sessionID": session_id,
                "assistantMessageID": assistant_id,
                "finish": finish,
                "cost": step_cost,
                "tokens": tokens
            });
            if let Some(ref snap) = snapshot {
                ended_payload["snapshot"] = json!(snap);
            }
            self.emit_v2("session.step.ended", Some(&dir), ended_payload);

            if pending_calls.is_empty() {
                // 0. If the provider stream dropped mid-response due to a transient network/body decode
                // error (matching OpenCode's Outcome.Continue), seamlessly continue from partial output.
                if stream_continue_needed {
                    pending_continuation_nudge = Some(
                        "A conexão com o provedor caiu no meio da resposta anterior. Continue exatamente de onde parou, executando as ferramentas necessárias ou concluindo a resposta sem repetir o que já foi escrito.".to_string(),
                    );
                    continue;
                }
                // 1. If a model returned an empty/reasoning-only step right after tool execution
                // (or dropped the stream before writing its answer), auto-continue up to 2 times.
                if total_text_chars == 0 && step > 1 && empty_retries < 2 {
                    empty_retries += 1;
                    tracing::info!(
                        "[llm] Empty assistant step {} after tools (retry {}/2); continuing automatically",
                        step,
                        empty_retries
                    );
                    pending_continuation_nudge = Some(
                        "Continue executing the next required tool step or provide the completed result.".to_string(),
                    );
                    continue;
                }
                // 2. If the model narrated its next planned action in prose ("Vou começar a editar...",
                // "Vou substituir...", "Vou tentar clicar...", "Primeiro, vou...", "Let me click...")
                // without emitting any tool call — even on Step 1 — nudge it in-memory to actually
                // call the tool instead of stopping mid-work!
                let has_tools = !step_tools.is_empty();
                let is_unfinished_narration = has_tools
                    && !latest_user_greeting
                    && continuation_nudges < 12
                    && looks_like_unfinished_narration(&step_text_combined);
                if is_unfinished_narration {
                    continuation_nudges += 1;
                    tracing::info!(
                        "[llm] Unfinished narration without tool call at step {} (nudge {}/12); forcing execution",
                        step,
                        continuation_nudges
                    );
                    pending_continuation_nudge = Some(
                        "Você descreveu o próximo passo em texto sem chamar nenhuma ferramenta. Execute AGORA a próxima ação chamando a ferramenta apropriada (ex.: `desktop_control`, `browser`, `shell`, `edit_file`) sem apenas narrar o que vai fazer.".to_string(),
                    );
                    continue;
                }
                // 3. In active /goal mode, keep pushing until the model explicitly finishes with
                // [GOAL_DONE], reports a human blocker with [GOAL_BLOCKED], or asks a question.
                let trimmed_text = step_text_combined.trim();
                let goal_still_open = goal_mode_active
                    && has_tools
                    && continuation_nudges < 16
                    && !trimmed_text.contains("[GOAL_DONE]")
                    && !trimmed_text.contains("[GOAL_BLOCKED]")
                    && !trimmed_text.ends_with('?');
                if goal_still_open {
                    continuation_nudges += 1;
                    tracing::info!(
                        "[goal] Active /goal step {} stopped without [GOAL_DONE]/[GOAL_BLOCKED] (nudge {}/16); continuing",
                        step,
                        continuation_nudges
                    );
                    pending_continuation_nudge = Some(
                        "Modo /goal ativo: continue executando as próximas ações com ferramentas até atingir 100% do objetivo. Só encerre com [GOAL_DONE] quando realmente concluir tudo, ou [GOAL_BLOCKED] se precisar de ação humana (login/2FA/CAPTCHA/decisão).".to_string(),
                    );
                    continue;
                }
                break;
            }
            empty_retries = 0;
            if step >= max_steps {
                let notice_id = format!("msg_{}", uuid::Uuid::new_v4().simple());
                let notice_ms = now_ms();
                let notice_text = format!(
                    "Limite de {max_steps} passos atingido nesta execução contínua. Envie \"continua\" se quiser prosseguir com os passos restantes."
                );
                let notice_msg = PublicSessionMessage::Assistant {
                    id: notice_id.clone(),
                    agent: agent_id.to_string(),
                    model: step_model_ref.clone(),
                    content: vec![AssistantContentPart::Text {
                        text: notice_text.clone(),
                    }],
                    finish: Some("length".to_string()),
                    cost: Some(0.0),
                    tokens: None,
                    error: None,
                    snapshot: None,
                    metadata: None,
                    time: MessageTimeV2 {
                        created: notice_ms,
                        streamed: Some(notice_ms),
                        completed: Some(notice_ms),
                    },
                };
                let _ = self.store.append_message_v2(session_id, &notice_msg);
                self.emit_v2(
                    "session.step.started",
                    Some(&dir),
                    json!({
                        "sessionID": session_id,
                        "assistantMessageID": notice_id,
                        "agent": agent_id,
                        "model": step_model_ref,
                        "started": notice_ms
                    }),
                );
                self.emit_v2(
                    "session.text.started",
                    Some(&dir),
                    json!({ "sessionID": session_id, "assistantMessageID": notice_id, "ordinal": 0 }),
                );
                self.emit_v2(
                    "session.text.delta",
                    Some(&dir),
                    json!({ "sessionID": session_id, "assistantMessageID": notice_id, "ordinal": 0, "delta": notice_text }),
                );
                self.emit_v2(
                    "session.text.ended",
                    Some(&dir),
                    json!({ "sessionID": session_id, "assistantMessageID": notice_id, "ordinal": 0, "text": notice_text }),
                );
                self.emit_v2(
                    "session.step.ended",
                    Some(&dir),
                    json!({ "sessionID": session_id, "assistantMessageID": notice_id, "finish": "length", "cost": 0.0, "tokens": tokens }),
                );
            }
        }
        let after_hooks = self.hooks_v2(Some(ws_path));
        if !after_hooks.is_empty() {
            let after_payload = json!({
                "event": "after_prompt",
                "sessionID": session_id,
                "agent": agent_id,
                "steps": step,
            });
            let hook_ws = ws_path.to_path_buf();
            tokio::spawn(async move {
                let _ = crate::hooks_runtime::run_matching_hooks(
                    &after_hooks,
                    "after_prompt",
                    &after_payload,
                    &hook_ws,
                )
                .await;
            });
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

    /// Computes a rich per-category context breakdown and timeline matching the
    /// OnethyCode Contexto panel (ring gauge, treemap, added-over-time bars,
    /// cache hit rate, session breakdown, and config/rules overhead).
    pub fn session_context_breakdown_v2(
        &self,
        session_id: &str,
        directory: Option<&Path>,
    ) -> Result<Value, EngineError> {
        let session = self
            .store
            .get_session_v2(session_id)?
            .ok_or_else(|| EngineError::SessionNotFound(session_id.to_string()))?;
        let ws_path = directory.unwrap_or_else(|| Path::new(&session.location.directory));
        // Polling da UI (~2s): cache por sessão+updated+fingerprint, TTL 5s.
        // Sem isso cada poll relia todas as mensagens e recalculava overhead.
        let cache_key = format!(
            "{session_id}:{}:{}:{}",
            session.time.updated,
            ws_path.to_string_lossy(),
            self.discovery_fingerprint(Some(ws_path))
        );
        if let Ok(guard) = self.v2.breakdown_cache.read() {
            if let Some((ts, value)) = guard.get(&cache_key) {
                if ts.elapsed() <= std::time::Duration::from_secs(5) {
                    return Ok(value.clone());
                }
            }
        }
        let context_msgs = self.session_context_v2(session_id)?;

        let keys = self.saved_keys_map();
        let local = self.v2.local_active.read().expect("local").clone();
        let model_ref = session.model.clone().unwrap_or_else(|| {
            self.v2
                .catalog
                .read()
                .expect("catalog")
                .default_model_ref(&keys, &local)
        });
        let context_limit = self
            .v2
            .catalog
            .read()
            .expect("catalog")
            .providers
            .get(&model_ref.provider_id)
            .and_then(|rec| rec.models.iter().find(|m| m.id == model_ref.id))
            .map(|m| m.limit.context)
            .filter(|c| *c > 0)
            .unwrap_or(200_000);

        let est_tokens = |text: &str| -> u64 {
            let chars = text.chars().count() as u64;
            if chars == 0 {
                0
            } else {
                chars.div_ceil(4)
            }
        };

        let mut files_tok: u64 = 0;
        let mut shell_tok: u64 = 0;
        let mut checkpoint_tok: u64 = 0;
        let mut reasoning_tok: u64 = 0;
        let mut warnings_tok: u64 = 0;
        let mut messages_tok: u64 = 0;

        let mut total_input: u64 = 0;
        let mut total_output: u64 = 0;
        let mut total_reasoning_reported: u64 = 0;
        let mut total_cache_read: u64 = 0;
        let mut total_cache_write: u64 = 0;
        let mut latest_step_context: u64 = 0;

        let mut timeline: Vec<Value> = Vec::new();
        let mut cumulative: u64 = 0;
        let mut peak_step: usize = 0;
        let mut peak_added: u64 = 0;
        let mut step_count: usize = 0;

        for (idx, msg) in context_msgs.iter().enumerate() {
            let (mut m_files, mut m_shell, mut m_checkpoint, mut m_reasoning, mut m_warnings, mut m_messages) =
                (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
            let mut m_cache_read: u64 = 0;
            let mut m_cache_write: u64 = 0;
            let (role, msg_id) = match msg {
                PublicSessionMessage::User { id, text, .. } => {
                    m_messages += est_tokens(text);
                    ("user", id.clone())
                }
                PublicSessionMessage::System { id, text, .. } => {
                    if text.starts_with("[Compaction]") {
                        m_checkpoint += est_tokens(text);
                    } else {
                        m_warnings += est_tokens(text);
                    }
                    ("system", id.clone())
                }
                PublicSessionMessage::Assistant {
                    id,
                    content,
                    tokens,
                    error,
                    ..
                } => {
                    step_count += 1;
                    if let Some(t) = tokens {
                        total_input = total_input.saturating_add(t.input);
                        total_output = total_output.saturating_add(t.output);
                        total_reasoning_reported =
                            total_reasoning_reported.saturating_add(t.reasoning);
                        total_cache_read = total_cache_read.saturating_add(t.cache.read);
                        total_cache_write = total_cache_write.saturating_add(t.cache.write);
                        latest_step_context = t
                            .input
                            .saturating_add(t.output)
                            .saturating_add(t.reasoning)
                            .saturating_add(t.cache.read)
                            .saturating_add(t.cache.write);
                        m_cache_read = t.cache.read;
                        m_cache_write = t.cache.write;
                    }
                    if let Some(err) = error {
                        m_warnings += est_tokens(&err.message);
                    }
                    for part in content {
                        match part {
                            AssistantContentPart::Text { text } => {
                                m_messages += est_tokens(text);
                            }
                            AssistantContentPart::Reasoning { text, .. } => {
                                m_reasoning += est_tokens(text);
                            }
                            AssistantContentPart::Tool { name, state, .. } => {
                                let name_l = name.to_ascii_lowercase();
                                let mut tool_tok = est_tokens(name);
                                let mut is_err = false;
                                match state {
                                    AssistantToolState::Streaming { input } => {
                                        tool_tok += est_tokens(input);
                                    }
                                    AssistantToolState::Running { input, .. } => {
                                        tool_tok += est_tokens(&input.to_string());
                                    }
                                    AssistantToolState::Completed { input, content, .. } => {
                                        tool_tok += est_tokens(&input.to_string());
                                        for c in content {
                                            if let ToolContentV2::Text { text } = c {
                                                tool_tok += est_tokens(text);
                                            }
                                        }
                                    }
                                    AssistantToolState::Error {
                                        input,
                                        error,
                                        content,
                                        ..
                                    } => {
                                        is_err = true;
                                        tool_tok += est_tokens(&input.to_string());
                                        tool_tok += est_tokens(&error.message);
                                        if let Some(items) = content {
                                            for c in items {
                                                if let ToolContentV2::Text { text } = c {
                                                    tool_tok += est_tokens(text);
                                                }
                                            }
                                        }
                                    }
                                }
                                if is_err {
                                    m_warnings += tool_tok;
                                } else if name_l.contains("shell")
                                    || name_l.contains("bash")
                                    || name_l.contains("powershell")
                                    || name_l.contains("cmd")
                                    || name_l.contains("terminal")
                                    || name_l.contains("exec")
                                {
                                    m_shell += tool_tok;
                                } else if name_l.contains("read")
                                    || name_l.contains("write")
                                    || name_l.contains("edit")
                                    || name_l.contains("patch")
                                    || name_l.contains("file")
                                    || name_l.contains("glob")
                                    || name_l.contains("grep")
                                    || name_l.contains("list")
                                    || name_l.contains("diff")
                                    || name_l.contains("search")
                                {
                                    m_files += tool_tok;
                                } else if name_l.contains("compact")
                                    || name_l.contains("checkpoint")
                                    || name_l.contains("summary")
                                {
                                    m_checkpoint += tool_tok;
                                } else {
                                    m_messages += tool_tok;
                                }
                            }
                        }
                    }
                    ("assistant", id.clone())
                }
                PublicSessionMessage::Synthetic { id, text, .. } => {
                    m_messages += est_tokens(text);
                    ("synthetic", id.clone())
                }
                PublicSessionMessage::Skill { id, text, .. } => {
                    m_files += est_tokens(text);
                    ("skill", id.clone())
                }
                PublicSessionMessage::Idle { id, error, .. } => {
                    if let Some(err) = error {
                        m_warnings += est_tokens(&err.message);
                    }
                    ("idle", id.clone())
                }
                PublicSessionMessage::AgentSwitched { id, .. } => {
                    ("agent-switched", id.clone())
                }
                PublicSessionMessage::ModelSwitched { id, .. } => {
                    ("model-switched", id.clone())
                }
            };

            files_tok += m_files;
            shell_tok += m_shell;
            checkpoint_tok += m_checkpoint;
            reasoning_tok += m_reasoning;
            warnings_tok += m_warnings;
            messages_tok += m_messages;

            let added = m_files + m_shell + m_checkpoint + m_reasoning + m_warnings + m_messages;
            cumulative += added;
            if added >= peak_added {
                peak_added = added;
                peak_step = idx + 1;
            }
            timeline.push(json!({
                "index": idx + 1,
                "id": msg_id,
                "role": role,
                "added": added,
                "total": cumulative,
                "cacheRead": m_cache_read,
                "cacheWrite": m_cache_write,
                "breakdown": {
                    "files": m_files,
                    "shell": m_shell,
                    "checkpoint": m_checkpoint,
                    "reasoning": m_reasoning,
                    "warnings": m_warnings,
                    "messages": m_messages,
                }
            }));
        }

        // Config & rules overhead (real counts from engine registries).
        let mut tool_defs = self.tools.definitions();
        let mcp_defs = self.mcp.active_tool_definitions();
        let mcp_count = mcp_defs.len();
        tool_defs.extend(mcp_defs);
        let tools_catalog_tok: u64 = tool_defs
            .iter()
            .map(|d| {
                est_tokens(&d.name)
                    + est_tokens(&d.description)
                    + est_tokens(&d.input_schema.to_string())
            })
            .sum();

        let agent_id = session.agent.as_deref().unwrap_or("omni");
        let agents = self.agents_v2_arc(Some(ws_path));
        let system_prompt = agents
            .iter()
            .find(|a| a.id == agent_id)
            .and_then(|a| a.system.as_deref())
            .unwrap_or("You are OnethyCode.");
        let system_tok = est_tokens(system_prompt);

        let skills_tok: u64 = self
            .skills_v2_arc(Some(ws_path))
            .iter()
            .map(|s| est_tokens(&s.name) + est_tokens(s.description.as_deref().unwrap_or("")))
            .sum();
        let mcp_instructions_tok: u64 = tool_defs[tool_defs.len().saturating_sub(mcp_count)..]
            .iter()
            .map(|d| est_tokens(&d.name) + est_tokens(&d.description))
            .sum();

        let session_total =
            files_tok + shell_tok + checkpoint_tok + reasoning_tok + warnings_tok + messages_tok;
        let config_total = tools_catalog_tok + system_tok + skills_tok + mcp_instructions_tok;
        let used_tokens = if latest_step_context > 0 {
            latest_step_context
        } else {
            session_total + config_total
        };
        let percent = if context_limit > 0 {
            ((used_tokens as f64 / context_limit as f64) * 100.0).min(100.0)
        } else {
            0.0
        };
        let cache_denom = total_input + total_cache_read;
        let cache_hit_percent = if cache_denom > 0 && total_cache_read > 0 {
            let pct = (total_cache_read as f64 / cache_denom as f64) * 100.0;
            Some((pct * 100.0).round() / 100.0)
        } else {
            None
        };

        let result = json!({
            "sessionID": session.id,
            "title": session.title,
            "model": {
                "providerID": model_ref.provider_id,
                "id": model_ref.id,
                "variant": model_ref.variant,
            },
            "summary": {
                "used": used_tokens,
                "limit": context_limit,
                "percent": (percent * 10.0).round() / 10.0,
                "sessionTotal": session_total,
                "configTotal": config_total,
                "cacheHitPercent": cache_hit_percent,
                "cacheRead": total_cache_read,
                "cacheWrite": total_cache_write,
                "input": total_input,
                "output": total_output,
                "reasoning": total_reasoning_reported.max(reasoning_tok),
                "messageCount": context_msgs.len(),
                "stepCount": step_count,
                "peakStep": peak_step,
                "peakAdded": peak_added,
            },
            "categories": {
                "files": files_tok,
                "shell": shell_tok,
                "checkpoint": checkpoint_tok,
                "reasoning": reasoning_tok,
                "warnings": warnings_tok,
                "messages": messages_tok,
            },
            "configAndRules": {
                "toolsCatalog": tools_catalog_tok,
                "system": system_tok,
                "skills": skills_tok,
                "mcpInstructions": mcp_instructions_tok,
                "toolCount": tool_defs.len(),
            },
            "timeline": timeline,
        });
        if let Ok(mut guard) = self.v2.breakdown_cache.write() {
            if guard.len() > 64 { guard.clear(); }
            guard.insert(cache_key, (std::time::Instant::now(), result.clone()));
        }
        Ok(result)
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
        let session_model = session_id
            .and_then(|sid| self.store.get_session_v2(sid).ok().flatten())
            .and_then(|s| s.model);
        let resolved_ref = model_ref.or(session_model).unwrap_or_else(|| {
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

        let started = std::time::Instant::now();
        let mut context_lines: Vec<String> = Vec::new();
        if let Some(sid) = session_id {
            if let Ok(history_v2) = self.store.list_messages_v2(sid) {
                let start_idx = history_v2.len().saturating_sub(18);
                for msg in &history_v2[start_idx..] {
                    match msg {
                        PublicSessionMessage::User { text, .. } => {
                            let trimmed = text.trim();
                            if !trimmed.is_empty() {
                                let clipped: String = trimmed.chars().take(1200).collect();
                                context_lines.push(format!("User: {clipped}"));
                            }
                        }
                        PublicSessionMessage::Assistant { content, .. } => {
                            let mut chunks: Vec<String> = Vec::new();
                            for part in content {
                                match part {
                                    AssistantContentPart::Text { text } => {
                                        let t = text.trim();
                                        if !t.is_empty() {
                                            chunks.push(t.chars().take(1200).collect());
                                        }
                                    }
                                    AssistantContentPart::Tool { name, state, .. } => {
                                        let status = match state {
                                            AssistantToolState::Streaming { .. } => "streaming",
                                            AssistantToolState::Running { .. } => "running",
                                            AssistantToolState::Completed { .. } => "completed",
                                            AssistantToolState::Error { .. } => "error",
                                        };
                                        chunks.push(format!("[tool:{name} ({status})]"));
                                    }
                                    _ => {}
                                }
                            }
                            if !chunks.is_empty() {
                                context_lines.push(format!("Assistant: {}", chunks.join(" ")));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        // Cap total context to ~14KB so /btw stays fast and never hits tool-pairing errors.
        let mut context_block = String::new();
        for line in context_lines {
            if context_block.len() + line.len() > 14_000 {
                break;
            }
            if !context_block.is_empty() {
                context_block.push('\n');
            }
            context_block.push_str(&line);
        }
        let user_text = if context_block.is_empty() {
            prompt.to_string()
        } else {
            format!(
                "<session_context>\n{context_block}\n</session_context>\n\n{prompt}"
            )
        };
        let messages = vec![Message {
            id: format!("gen_{}", uuid::Uuid::new_v4().simple()),
            session_id: session_id.unwrap_or("stateless").to_string(),
            role: MessageRole::User,
            parts: vec![ContentPart::Text { text: user_text }],
            created_at: chrono::Utc::now(),
        }];

        let req = CompletionRequest {
            model: route.model_id.clone(),
            system_prompt: "You are OnethyCode answering a quick one-shot side question (/btw) using the provided session context. You have no tools in this mode: do not call tools; answer directly, clearly, and concisely in the user's language.".to_string(),
            messages,
            tools: Vec::new(),
            reasoning_effort: None,
            supports_reasoning: false,
        };
        let mut stream = provider.stream_completion(req).await?;
        let mut output = String::new();
        let mut fallback_reasoning = String::new();
        while let Some(chunk) = stream.next().await {
            match chunk? {
                StreamDelta::TextDelta(t) => output.push_str(&t),
                StreamDelta::ReasoningDelta(r) => fallback_reasoning.push_str(&r),
                StreamDelta::Done => break,
                _ => {}
            }
        }
        let final_text = if !output.trim().is_empty() {
            output
        } else if !fallback_reasoning.trim().is_empty() {
            fallback_reasoning
        } else {
            return Err(EngineError::Provider(
                onethy_providers::ProviderError::Parse(
                    "Model returned an empty response for /btw".to_string(),
                ),
            ));
        };
        tracing::info!(
            "[btw] generate session={} provider={} model={} chars={} duration_ms={}",
            session_id.unwrap_or("stateless"),
            resolved_ref.provider_id,
            route.model_id,
            final_text.len(),
            started.elapsed().as_millis()
        );
        Ok(final_text)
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

    pub fn get_mcp_config_v2(&self, name: &str, workspace: Option<&Path>) -> Option<Value> {
        let cfg = self.config();
        if let Some(srv) = cfg.mcp_servers.iter().find(|s| s.name == name) {
            return Some(match &srv.transport {
                onethy_protocol::McpTransportConfig::Http { url, headers } => json!({
                    "name": srv.name,
                    "type": "remote",
                    "url": url,
                    "headers": headers,
                    "enabled": srv.enabled,
                }),
                onethy_protocol::McpTransportConfig::Stdio { command, args, env } => {
                    let mut full = Vec::with_capacity(args.len() + 1);
                    if !command.is_empty() {
                        full.push(command.clone());
                    }
                    full.extend(args.iter().cloned());
                    json!({
                        "name": srv.name,
                        "type": "local",
                        "command": full,
                        "args": args,
                        "env": env,
                        "enabled": srv.enabled,
                    })
                }
            });
        }
        let discovered =
            WindowsCustomizations::list_mcp_servers_v2(self.customizations.root(), workspace);
        discovered
            .into_iter()
            .find(|d| d.info.name == name)
            .map(|d| {
                if let Some(url) = d.url {
                    json!({
                        "name": d.info.name,
                        "type": "remote",
                        "url": url,
                        "headers": {},
                        "enabled": d.enabled,
                    })
                } else {
                    let mut full = Vec::new();
                    if let Some(cmd) = d.command {
                        if !cmd.is_empty() {
                            full.push(cmd);
                        }
                    }
                    full.extend(d.args.iter().cloned());
                    json!({
                        "name": d.info.name,
                        "type": "local",
                        "command": full,
                        "args": d.args,
                        "env": d.env,
                        "enabled": d.enabled,
                    })
                }
            })
    }

    pub async fn upsert_mcp_v2(&self, name: &str, raw_cfg: &Value) -> Result<(), EngineError> {
        let cfg_obj = raw_cfg.get("config").unwrap_or(raw_cfg);
        let enabled = raw_cfg
            .get("enabled")
            .or_else(|| cfg_obj.get("enabled"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let previous_name = raw_cfg
            .get("previousName")
            .or_else(|| raw_cfg.get("previous_name"))
            .or_else(|| cfg_obj.get("previousName"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != name);
        let transport = if cfg_obj.get("type").and_then(Value::as_str) == Some("remote")
            || cfg_obj.get("url").and_then(Value::as_str).is_some()
        {
            let url = cfg_obj
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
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
                    .trim()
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
        if let Some(prev) = previous_name {
            cfg.mcp_servers.retain(|s| s.name != prev);
            if !cfg.hidden_mcp_servers.iter().any(|h| h == prev) {
                cfg.hidden_mcp_servers.push(prev.to_string());
            }
            self.mcp.remove(prev);
        }
        cfg.hidden_mcp_servers.retain(|h| h != name);
        cfg.mcp_servers.retain(|s| s.name != name);
        cfg.mcp_servers.push(srv.clone());
        self.update_config(cfg)?;
        self.invalidate_mcp_discovery_cache();
        self.mcp.disconnect(name);
        if enabled {
            let _ = self.mcp.connect(&srv).await;
        }
        self.emit_v2("mcp.updated", None, json!({ "server": name }));
        tracing::info!("[mcp] Upserted server={} enabled={}", name, enabled);
        Ok(())
    }

    pub fn remove_mcp_v2(&self, name: &str) -> Result<bool, EngineError> {
        let mut cfg = self.config();
        let before = cfg.mcp_servers.len();
        cfg.mcp_servers.retain(|s| s.name != name);
        let removed_cfg = cfg.mcp_servers.len() != before;
        let already_hidden = cfg.hidden_mcp_servers.iter().any(|h| h == name);
        if !already_hidden {
            cfg.hidden_mcp_servers.push(name.to_string());
        }
        self.update_config(cfg)?;
        self.mcp.remove(name);
        self.invalidate_mcp_discovery_cache();
        self.emit_v2("mcp.updated", None, json!({ "server": name }));
        tracing::info!("[mcp] Removed server={} from_cfg={}", name, removed_cfg);
        Ok(true)
    }

    pub fn remove_all_mcps_v2(&self, workspace: Option<&Path>) -> Result<usize, EngineError> {
        let existing = self.mcp_servers_v2(workspace);
        let count = existing.len();
        let mut cfg = self.config();
        for srv in &cfg.mcp_servers {
            self.mcp.remove(&srv.name);
        }
        cfg.mcp_servers.clear();
        for srv in existing {
            self.mcp.remove(&srv.name);
            if !cfg.hidden_mcp_servers.iter().any(|h| h == &srv.name) {
                cfg.hidden_mcp_servers.push(srv.name);
            }
        }
        self.update_config(cfg)?;
        self.invalidate_mcp_discovery_cache();
        self.emit_v2("mcp.updated", None, json!({ "all": true }));
        tracing::info!("[mcp] Removed all MCP servers (count={})", count);
        Ok(count)
    }

    pub async fn set_mcp_connected_v2(
        &self,
        name: &str,
        connect: bool,
        workspace: Option<&Path>,
    ) -> Result<bool, EngineError> {
        let mut cfg = self.config();
        let pos = if let Some(idx) = cfg.mcp_servers.iter().position(|s| s.name == name) {
            idx
        } else {
            let discovered =
                WindowsCustomizations::list_mcp_servers_v2(self.customizations.root(), workspace);
            let Some(found) = discovered.into_iter().find(|d| d.info.name == name) else {
                return Ok(false);
            };
            let transport = if let Some(url) = found.url {
                onethy_protocol::McpTransportConfig::Http {
                    url,
                    headers: std::collections::BTreeMap::new(),
                }
            } else {
                onethy_protocol::McpTransportConfig::Stdio {
                    command: found.command.unwrap_or_default(),
                    args: found.args,
                    env: found.env,
                }
            };
            cfg.mcp_servers.push(onethy_protocol::McpServerConfig {
                name: name.to_string(),
                transport,
                enabled: connect,
            });
            cfg.mcp_servers.len() - 1
        };
        cfg.mcp_servers[pos].enabled = connect;
        let srv = cfg.mcp_servers[pos].clone();
        self.update_config(cfg)?;
        self.invalidate_mcp_discovery_cache();
        if connect {
            let _ = self.mcp.connect(&srv).await;
        } else {
            self.mcp.disconnect(name);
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
        if let Some(am) = patch.get("automode").or_else(|| patch.get("autoMode")) {
            if let Some(enabled) = am.get("enabled").and_then(Value::as_bool) {
                cfg.automode.enabled = enabled;
            }
            if let Some(tier) = am.get("tier").and_then(Value::as_str) {
                cfg.automode.tier =
                    crate::automode::AutoTier::parse(tier).as_str().to_string();
            }
            if let Some(tr) = am
                .get("thinkingRouting")
                .or_else(|| am.get("thinking_routing"))
                .and_then(Value::as_bool)
            {
                cfg.automode.thinking_routing = tr;
            }
            if let Some(sm) = am
                .get("selectedModels")
                .or_else(|| am.get("selected_models"))
            {
                if sm.is_null() {
                    cfg.automode.selected_models = None;
                } else if let Some(arr) = sm.as_array() {
                    let list: Vec<String> = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                        .collect();
                    cfg.automode.selected_models = if list.is_empty() { None } else { Some(list) };
                }
            }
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
        let mut custom_providers_changed = false;
        if let Some(providers) = patch.get("providers").and_then(Value::as_object) {
            let mut current = self.load_custom_providers();
            for (id, incoming) in providers {
                if incoming.is_null() {
                    current.remove(id);
                    continue;
                }
                let Some(incoming_obj) = incoming.as_object() else {
                    continue;
                };
                let mut merged = current
                    .get(id)
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                for (key, val) in incoming_obj {
                    if key == "settings" {
                        let mut settings = merged
                            .get("settings")
                            .and_then(Value::as_object)
                            .cloned()
                            .unwrap_or_default();
                        if let Some(next) = val.as_object() {
                            for (sk, sv) in next {
                                settings.insert(sk.clone(), sv.clone());
                            }
                        }
                        merged.insert(key.clone(), Value::Object(settings));
                    } else {
                        merged.insert(key.clone(), val.clone());
                    }
                }
                current.insert(id.clone(), Value::Object(merged));
            }
            self.store_custom_providers(&current)?;
            if let Ok(mut catalog) = self.v2.catalog.write() {
                catalog.set_custom_providers(&current);
            }
            tracing::info!(
                "[custom-provider] Updated config ({} custom provider(s) active)",
                current.len()
            );
            custom_providers_changed = true;
        }
        self.update_config(cfg)?;
        if custom_providers_changed {
            for ev in ["provider.updated", "model.updated", "integration.updated"] {
                self.emit_v2(ev, None, json!({}));
            }
        }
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
                "automode": {
                    "enabled": cfg.automode.enabled,
                    "tier": cfg.automode.tier,
                    "thinkingRouting": cfg.automode.thinking_routing,
                    "selectedModels": cfg.automode.selected_models,
                },
            }
        });
        if let Some(s) = shell {
            info["shell"] = json!(s);
        }
        info["providers"] = Value::Object(self.load_custom_providers());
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
                always_allowed,
                approval: None,
                session_id: None,
                active_model: None,
                bridge: Some(Arc::new(EngineBridge(Arc::clone(self), None))),
                browser: Some(Arc::clone(&self.browser)),
            };
            let res = self
                .tools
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

/// (assistant message id, tool call id, child session slot) for progress events.
pub type SubagentProgressSlot = (String, String, Arc<std::sync::Mutex<Option<Value>>>);

/// Short card title for a delegated task: explicit description wins,
/// otherwise the first ~8 words of the prompt.
pub fn subagent_title(description: Option<&str>, prompt: &str) -> String {
    if let Some(d) = description.map(str::trim).filter(|d| !d.is_empty()) {
        return d.chars().take(80).collect();
    }
    let words: Vec<&str> = prompt.split_whitespace().take(8).collect();
    if words.is_empty() {
        "tarefa delegada".to_string()
    } else {
        words.join(" ")
    }
}

/// Display name for an agent id via the agent list; fallback capitalizes id.
pub fn agent_display_name(agents: &[onethy_protocol::AgentProfile], agent_id: &str) -> String {
    if let Some(a) = agents.iter().find(|a| a.id == agent_id) {
        if !a.name.trim().is_empty() {
            return a.name.clone();
        }
    }
    let mut chars = agent_id.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => "Agente".to_string(),
    }
}

/// Metadata carried by progress/success/failed events and the persisted
/// tool part, so the chat card can show "{agentName} · {title}".
pub fn subagent_metadata(
    child_session_id: &str,
    agent_id: &str,
    agent_name: &str,
    title: &str,
    status: &str,
) -> Value {
    json!({
        "sessionID": child_session_id,
        "agent": agent_id,
        "agentName": agent_name,
        "title": title,
        "status": status,
    })
}

pub fn subagent_metadata_with_model(
    child_session_id: &str,
    agent_id: &str,
    agent_name: &str,
    title: &str,
    status: &str,
    model: &ModelRef,
    model_name: Option<&str>,
) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("sessionID".to_string(), json!(child_session_id));
    obj.insert("agent".to_string(), json!(agent_id));
    obj.insert("agentName".to_string(), json!(agent_name));
    obj.insert("title".to_string(), json!(title));
    obj.insert("status".to_string(), json!(status));
    obj.insert("providerID".to_string(), json!(model.provider_id));
    obj.insert("modelID".to_string(), json!(model.id));
    obj.insert(
        "modelName".to_string(),
        json!(model_name.unwrap_or(&model.id)),
    );
    if let Some(ref variant) = model.variant {
        if !variant.trim().is_empty() {
            obj.insert("variant".to_string(), json!(variant));
        }
    }
    Value::Object(obj)
}

pub struct EngineBridge(pub Arc<OnethyEngine>, Option<SubagentProgressSlot>);

#[async_trait]
impl EngineToolBridge for EngineBridge {
    async fn run_subagent(
        &self,
        parent_session_id: Option<&str>,
        agent: &str,
        prompt: &str,
        description: Option<&str>,
        cwd: &Path,
        active_model: Option<&ModelRef>,
    ) -> Result<String, String> {
        let dir = cwd.to_string_lossy().to_string();
        // Depth guard: a subagent may spawn one level of helpers, never an
        // unbounded chain (fan-out is parallel and uncapped per turn).
        const MAX_SUBAGENT_DEPTH: usize = 2;
        let mut depth = 0usize;
        let mut ancestor = parent_session_id.map(ToString::to_string);
        while let Some(id) = ancestor {
            depth += 1;
            if depth > MAX_SUBAGENT_DEPTH {
                return Err(format!(
                    "subagent depth limit ({MAX_SUBAGENT_DEPTH}) reached; finish this task directly instead of spawning another subagent"
                ));
            }
            ancestor = self
                .0
                .store
                .get_session_v2(&id)
                .ok()
                .flatten()
                .and_then(|s| s.parent_id);
        }
        // Base model inherited from the parent turn; AutoMode may re-route below by prompt complexity.
        let inherited_model = active_model.cloned().or_else(|| {
            parent_session_id
                .and_then(|pid| self.0.store.get_session_v2(pid).ok().flatten())
                .and_then(|s| s.model)
        });
        // Empty agent inherits the parent session agent, else Omni.
        let agent_owned;
        let agent = if agent.trim().is_empty() {
            agent_owned = parent_session_id
                .and_then(|pid| self.0.store.get_session_v2(pid).ok().flatten())
                .and_then(|s| s.agent)
                .filter(|a| !a.trim().is_empty())
                .unwrap_or_else(|| "omni".to_string());
            agent_owned.as_str()
        } else {
            agent
        };
        let title = subagent_title(description, prompt);
        let agent_name = agent_display_name(&self.0.list_agents_in(Some(cwd)), agent);
        let keys = self.0.saved_keys_map();
        let local = self.0.v2.local_active.read().expect("local").clone();
        let base_model = inherited_model.unwrap_or_else(|| {
            self.0
                .v2
                .catalog
                .read()
                .expect("catalog")
                .default_model_ref(&keys, &local)
        });
        // Subagents respect BOTH AutoMode (`enabled`) and Auto Thinking (`thinking_routing`):
        // - Both ON: child routes model (from pool/tier) AND effort from its own prompt.
        // - AutoMode ON, Auto Thinking OFF: child routes model from its own prompt, keeps parent effort.
        // - AutoMode OFF, Auto Thinking ON: child keeps parent model, routes effort from its own prompt.
        // - Both OFF: child inherits parent's exact model + effort unchanged.
        let automode = self.0.config().automode;
        let all_models = self.0.models_v2(None);
        let model_ref = if automode.enabled || automode.thinking_routing {
            crate::automode::route_for_prompt_with_config(
                &all_models,
                &base_model,
                None,
                &automode,
                prompt,
            )
        } else {
            base_model
        };
        let model_display = all_models
            .iter()
            .find(|m| m.provider_id == model_ref.provider_id && m.id == model_ref.id)
            .map(|m| m.name.as_str());
        let child = self
            .0
            .create_session_v2(
                &dir,
                CreateSessionRequestV2 {
                    parent_id: parent_session_id.map(ToString::to_string),
                    title: Some(format!("{agent_name} · {title}")),
                    agent: Some(agent.to_string()),
                    model: Some(model_ref.clone()),
                    ..Default::default()
                },
            )
            .map_err(|e| e.to_string())?;
        if let (Some(parent), Some((assistant_id, call_id, child_slot))) = (parent_session_id, &self.1) {
            let meta = subagent_metadata_with_model(
                &child.id,
                agent,
                &agent_name,
                &title,
                "running",
                &model_ref,
                model_display,
            );
            if let Ok(mut slot) = child_slot.lock() {
                *slot = Some(meta.clone());
            }
            self.0.emit_v2(
                "session.tool.progress",
                Some(&dir),
                json!({
                    "sessionID": parent,
                    "assistantMessageID": assistant_id,
                    "id": call_id,
                    "metadata": meta
                }),
            );
        }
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
        tracing::info!(
            "[subagent] spawned child={} parent={:?} agent={} model={}/{} variant={:?} automode={} auto_thinking={}",
            child.id,
            parent_session_id,
            agent,
            model_ref.provider_id,
            model_ref.id,
            model_ref.variant,
            automode.enabled,
            automode.thinking_routing
        );
        if let Ok(Some(mut session)) = self.0.store.get_session_v2(&child.id) {
            session.time.busy = Some(now_ms());
            let _ = self.0.store.put_session_v2(&session);
        }
        self.0.emit_v2("session.execution.started", Some(&dir), json!({ "sessionID": child.id }));
        let engine = Arc::clone(&self.0);
        let child_id = child.id.clone();
        let cwd = cwd.to_path_buf();
        let agent_for_task = agent.to_string();
        let agent_for_summary = agent.to_string();
        let model_ref = model_ref.clone();
        let keys = keys.clone();
        let result = tokio::task::spawn(async move {
            engine.run_v2_steps(&child_id, &cwd, &agent_for_task, &model_ref, &keys).await
        })
        .await
        .unwrap_or_else(|e| Err(format!("subagent task failed: {e}")));
        let finished = now_ms();
        if let Ok(Some(mut session)) = self.0.store.get_session_v2(&child.id) {
            session.time.busy = None;
            session.time.idle = Some(finished);
            session.time.updated = finished;
            session.outcome = Some(if result.is_ok() { "succeeded" } else { "failed" }.to_string());
            let _ = self.0.store.put_session_v2(&session);
        }
        match &result {
            Ok(()) => self.0.emit_v2("session.execution.succeeded", Some(&dir), json!({ "sessionID": child.id })),
            Err(error) => self.0.emit_v2("session.execution.failed", Some(&dir), json!({
                "sessionID": child.id,
                "error": { "type": "ProviderError", "message": error }
            })),
        }
        result?;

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
            .unwrap_or_else(|| format!("Subagent `{agent_for_summary}` completed session {}.", child.id));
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
        if needle.is_empty()
            || needle.contains("image")
            || needle.contains("imagem")
            || needle.contains("img")
            || needle.contains("draw")
            || needle.contains("foto")
        {
            items.push(json!({
                "id": "pollinations/default",
                "providerID": "pollinations",
                "name": "Built-in Image Generator (use generate_image tool directly)",
                "type": "image",
                "enabled": true
            }));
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
        args: Value,
        cwd: &Path,
    ) -> Result<Value, String> {
        let mut full = self.0.generate_images_v2(&args, Some(cwd)).await?;
        // Strip heavy inline base64 from the tool text payload — chat renders via `media:<sha256>`.
        if let Some(arr) = full.get_mut("images").and_then(Value::as_array_mut) {
            for item in arr {
                if let Some(obj) = item.as_object_mut() {
                    obj.remove("data");
                    obj.remove("base64");
                }
            }
        }
        Ok(full)
    }

    async fn platform_op(
        &self,
        op: &str,
        session_id: Option<&str>,
        cwd: &Path,
        args: Value,
    ) -> Result<Value, String> {
        match op {
            "lsp.status" => Ok(self.0.lsp.status().await),
            "lsp.diagnostics" => {
                if let Some(p) = args.get("path").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                    let target = if Path::new(p).is_absolute() {
                        PathBuf::from(p)
                    } else {
                        cwd.join(p)
                    };
                    let items = self.0.lsp.notify_file_changed(cwd, &target).await?;
                    Ok(json!({ "path": target.display().to_string(), "diagnostics": items }))
                } else {
                    let items = self.0.lsp.all_diagnostics().await;
                    Ok(json!({ "diagnostics": items }))
                }
            }
            "lsp.hover" => {
                let p = args.get("path").and_then(Value::as_str).unwrap_or("");
                let line = args.get("line").and_then(Value::as_u64).unwrap_or(1) as u32;
                let ch = args.get("character").and_then(Value::as_u64).unwrap_or(1) as u32;
                let target = if Path::new(p).is_absolute() {
                    PathBuf::from(p)
                } else {
                    cwd.join(p)
                };
                self.0.lsp.hover(cwd, &target, line, ch).await
            }
            "lsp.definition" => {
                let p = args.get("path").and_then(Value::as_str).unwrap_or("");
                let line = args.get("line").and_then(Value::as_u64).unwrap_or(1) as u32;
                let ch = args.get("character").and_then(Value::as_u64).unwrap_or(1) as u32;
                let target = if Path::new(p).is_absolute() {
                    PathBuf::from(p)
                } else {
                    cwd.join(p)
                };
                self.0.lsp.definition(cwd, &target, line, ch).await
            }
            "lsp.references" => {
                let p = args.get("path").and_then(Value::as_str).unwrap_or("");
                let line = args.get("line").and_then(Value::as_u64).unwrap_or(1) as u32;
                let ch = args.get("character").and_then(Value::as_u64).unwrap_or(1) as u32;
                let include_decl = args
                    .get("includeDeclaration")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let target = if Path::new(p).is_absolute() {
                    PathBuf::from(p)
                } else {
                    cwd.join(p)
                };
                self.0.lsp.references(cwd, &target, line, ch, include_decl).await
            }
            "semantic.index" => {
                let mems: Vec<(String, String)> = self
                    .0
                    .memory_list()
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|m| {
                        self.0
                            .memory_read(&m.name)
                            .ok()
                            .flatten()
                            .map(|d| (d.name, d.content))
                    })
                    .collect();
                Ok(self.0.semantic.index_workspace(cwd, &mems))
            }
            "semantic.search" => {
                let q = args.get("query").and_then(Value::as_str).unwrap_or("");
                let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(10) as usize;
                let source = args.get("source").and_then(Value::as_str);
                let hits = self.0.semantic.search(q, limit, source);
                Ok(json!({ "query": q, "count": hits.len(), "results": hits }))
            }
            "goal.start" => {
                let sid = session_id.unwrap_or("global");
                let objective = args.get("objective").and_then(Value::as_str).unwrap_or("");
                let verify = args
                    .get("verifyCommand")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let max_it = args.get("maxIterations").and_then(Value::as_u64).unwrap_or(8) as u32;
                let rec = self.0.goals.create(
                    sid,
                    &cwd.to_string_lossy(),
                    objective,
                    verify,
                    max_it,
                );
                self.0.spawn_goal_runner(rec.id.clone());
                serde_json::to_value(rec).map_err(|e| e.to_string())
            }
            "goal.status" => {
                if let Some(id) = args.get("id").and_then(Value::as_str) {
                    let item = self.0.goals.get(id).ok_or_else(|| format!("goal `{id}` not found"))?;
                    serde_json::to_value(item).map_err(|e| e.to_string())
                } else {
                    Ok(json!({ "goals": self.0.goals.list() }))
                }
            }
            "goal.stop" => {
                let id = args.get("id").and_then(Value::as_str).unwrap_or("");
                let status = args.get("status").and_then(Value::as_str).unwrap_or("cancelled");
                let item = self
                    .0
                    .goals
                    .set_status(id, status, Some("Status atualizado."))
                    .ok_or_else(|| format!("goal `{id}` not found"))?;
                serde_json::to_value(item).map_err(|e| e.to_string())
            }
            "wsl.exec" => {
                let distro = args.get("distro").and_then(Value::as_str);
                let command = args.get("command").and_then(Value::as_str).unwrap_or("");
                crate::integrations::exec_wsl(distro, command).await
            }
            other => Err(format!("unknown platform op `{other}`")),
        }
    }
}

impl OnethyEngine {
    pub fn spawn_goal_runner(self: &Arc<Self>, goal_id: String) {
        let engine = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                let Some(goal) = engine.goals.get(&goal_id) else {
                    return;
                };
                if goal.status != "running" {
                    return;
                }
                if goal.current_iteration >= goal.max_iterations {
                    let _ = engine.goals.set_status(
                        &goal_id,
                        "failed",
                        Some("Limite máximo de iterações atingido."),
                    );
                    return;
                }
                let ws = PathBuf::from(&goal.workspace);
                if let Some(ref verify_cmd) = goal.verify_command {
                    let check = crate::goal::GoalManager::run_verify_command(&ws, verify_cmd).await;
                    if check["passed"].as_bool().unwrap_or(false) {
                        let _ = engine
                            .goals
                            .record_iteration(&goal_id, "passed", "Verificação passou com sucesso.");
                        let _ = engine.goals.set_status(
                            &goal_id,
                            "completed",
                            Some("Objetivo concluído e verificado!"),
                        );
                        return;
                    }
                    let summary = format!(
                        "Verificação falhou (exit {}): {}",
                        check["exitCode"],
                        check["stderr"].as_str().unwrap_or("")
                    );
                    let _ = engine.goals.record_iteration(&goal_id, "retry", &summary);
                    if engine.store.get_session_v2(&goal.session_id).ok().flatten().is_some() {
                        let prompt = format!(
                            "[Goal {} - Iteração {}/{}]\nObjetivo: {}\n\nO comando de verificação `{}` falhou (exit {}):\n{}\n{}\n\nCorrija os problemas e reexecute.",
                            goal.id,
                            goal.current_iteration + 1,
                            goal.max_iterations,
                            goal.objective,
                            verify_cmd,
                            check["exitCode"],
                            check["stdout"].as_str().unwrap_or(""),
                            check["stderr"].as_str().unwrap_or("")
                        );
                        let _ = engine.prompt_v2(
                            &goal.session_id,
                            PromptRequestV2 {
                                text: prompt,
                                resume: Some(true),
                                ..Default::default()
                            },
                        );
                    }
                } else {
                    if engine.store.get_session_v2(&goal.session_id).ok().flatten().is_none() {
                        let _ = engine.goals.set_status(
                            &goal_id,
                            "cancelled",
                            Some("Sessão associada não encontrada."),
                        );
                        return;
                    }
                    // Wait for any active turn on this session to complete before checking status
                    // or launching the next autonomous iteration.
                    loop {
                        let still_running_goal = engine
                            .goals
                            .get(&goal_id)
                            .is_some_and(|g| g.status == "running");
                        if !still_running_goal {
                            return;
                        }
                        let session_busy = engine
                            .v2
                            .active_runs
                            .read()
                            .map(|r| r.contains_key(&goal.session_id))
                            .unwrap_or(false);
                        if !session_busy {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                    }

                    // After at least 1 iteration has run, check whether the session completed,
                    // blocked on user input, or was interrupted by the user.
                    if goal.current_iteration > 0 {
                        if let Ok(Some(sess)) = engine.store.get_session_v2(&goal.session_id) {
                            if sess.outcome.as_deref() == Some("interrupted") {
                                let _ = engine.goals.set_status(
                                    &goal_id,
                                    "paused",
                                    Some("Interrompido pelo usuário."),
                                );
                                return;
                            }
                        }
                        let last_text = engine
                            .store
                            .list_messages_v2(&goal.session_id)
                            .ok()
                            .and_then(|msgs| {
                                msgs.into_iter().rev().find_map(|m| match m {
                                    PublicSessionMessage::Assistant { content, .. } => {
                                        let txt = content
                                            .into_iter()
                                            .filter_map(|p| match p {
                                                AssistantContentPart::Text { text } => Some(text),
                                                _ => None,
                                            })
                                            .collect::<Vec<_>>()
                                            .join("\n");
                                        (!txt.trim().is_empty()).then_some(txt)
                                    }
                                    _ => None,
                                })
                            })
                            .unwrap_or_default();
                        if last_text.contains("[GOAL_DONE]") {
                            let _ = engine.goals.record_iteration(
                                &goal_id,
                                "passed",
                                "Objetivo concluído com sucesso.",
                            );
                            let _ = engine.goals.set_status(
                                &goal_id,
                                "completed",
                                Some("Objetivo concluído!"),
                            );
                            return;
                        }
                        if last_text.contains("[GOAL_BLOCKED]") || last_text.trim_end().ends_with('?') {
                            let _ = engine.goals.set_status(
                                &goal_id,
                                "paused",
                                Some("Aguardando ação/resposta do usuário."),
                            );
                            return;
                        }
                    }

                    let _ = engine.goals.record_iteration(
                        &goal_id,
                        "prompted",
                        "Iteração autônoma de objetivo em execução.",
                    );
                    let iter_num = goal.current_iteration + 1;
                    let prompt = if iter_num == 1 {
                        format!(
                            "[Goal {} - Iteração {}/{}]\nObjetivo: {}\n\nExecute todos os passos de forma autônoma usando ferramentas até concluir 100%. Nunca pare apenas narrando o próximo clique/ação. Ao terminar de fato, finalize com [GOAL_DONE] (ou [GOAL_BLOCKED] se precisar de ação humana).",
                            goal.id, iter_num, goal.max_iterations, goal.objective
                        )
                    } else {
                        format!(
                            "[Goal {} - Iteração {}/{}]\nObjetivo: {}\n\nContinue exatamente de onde parou usando ferramentas até atingir 100% do objetivo. Só finalize com [GOAL_DONE] quando realmente concluir tudo (ou [GOAL_BLOCKED] se precisar de ação humana).",
                            goal.id, iter_num, goal.max_iterations, goal.objective
                        )
                    };
                    let _ = engine.prompt_v2(
                        &goal.session_id,
                        PromptRequestV2 {
                            text: prompt,
                            resume: Some(true),
                            ..Default::default()
                        },
                    );
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    continue;
                }
                tokio::time::sleep(std::time::Duration::from_secs(12)).await;
            }
        });
    }

    pub fn export_session_markdown(&self, session_id: &str) -> Result<String, EngineError> {
        let session = self
            .store
            .get_session_v2(session_id)?
            .ok_or_else(|| EngineError::SessionNotFound(session_id.to_string()))?;
        let messages = self.store.list_messages_v2(session_id)?;
        let title = session.title.as_deref().unwrap_or("Sessão OnethyCode");
        let mut md = format!(
            "# {title}\n\n- **ID:** `{}`\n- **Diretório:** `{}`\n- **Custo estimado:** ${:.4}\n\n---\n\n",
            session.id, session.location.directory, session.cost
        );
        for msg in messages {
            match msg {
                PublicSessionMessage::User { text, .. } => {
                    md.push_str("## Usuário\n\n");
                    md.push_str(&text);
                    md.push_str("\n\n");
                }
                PublicSessionMessage::Assistant { content, .. } => {
                    md.push_str("## Assistente\n\n");
                    for part in content {
                        match part {
                            AssistantContentPart::Text { text } => {
                                md.push_str(&text);
                                md.push_str("\n\n");
                            }
                            AssistantContentPart::Reasoning { text, .. } => {
                                md.push_str("<details><summary>Raciocínio</summary>\n\n");
                                md.push_str(&text);
                                md.push_str("\n\n</details>\n\n");
                            }
                            AssistantContentPart::Tool { name, state, .. } => {
                                let status_label = match state {
                                    AssistantToolState::Streaming { .. } => "streaming",
                                    AssistantToolState::Running { .. } => "running",
                                    AssistantToolState::Completed { .. } => "completed",
                                    AssistantToolState::Error { .. } => "error",
                                };
                                md.push_str(&format!("- Ferramenta `{name}` (`{status_label}`)\n"));
                            }
                        }
                    }
                    md.push('\n');
                }
                _ => {}
            }
        }
        Ok(md)
    }

    pub async fn run_codemode_tool(
        self: &Arc<Self>,
        name: &str,
        args: Value,
        cwd: &Path,
    ) -> Result<Value, String> {
        let ctx = ToolContext {
            workspace_dir: cwd.to_path_buf(),
            permission_mode: self.config().permission_mode,
            memory_bank: Arc::clone(&self.memory_bank),
            always_allowed: Arc::new(RwLock::new(BTreeSet::new())),
            approval: None,
            session_id: None,
            active_model: None,
            bridge: Some(Arc::new(EngineBridge(Arc::clone(self), None))),
            browser: Some(Arc::clone(&self.browser)),
        };
        let res = self
            .tools
            .call(name, args, &ctx)
            .await
            .map_err(|e| e.to_string())?;
        Ok(json!({ "output": res.output, "isError": res.is_error }))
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
                                let mut text_parts = Vec::new();
                                for c in content {
                                    match c {
                                        ToolContentV2::Text { text } => text_parts.push(text.as_str()),
                                        ToolContentV2::File { uri, mime, .. } => {
                                            if mime.starts_with("image/") {
                                                if let Some((_, b64)) = uri.split_once(";base64,") {
                                                    tool_results.push(ContentPart::Image {
                                                        mime_type: mime.clone(),
                                                        data_base64: b64.to_string(),
                                                    });
                                                    continue;
                                                }
                                                if let Some(hash) = uri.strip_prefix("media:") {
                                                    if let Some(bytes) = load_media_blob(hash) {
                                                        if bytes.len() <= 4_000_000 {
                                                            let b64 = base64::engine::general_purpose::STANDARD
                                                                .encode(&bytes);
                                                            tool_results.push(ContentPart::Image {
                                                                mime_type: mime.clone(),
                                                                data_base64: b64,
                                                            });
                                                            continue;
                                                        }
                                                    }
                                                }
                                            }
                                            text_parts.push(uri.as_str());
                                        }
                                    }
                                }
                                let joined = text_parts.join("\n");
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
                for (id, rec) in guard.providers.iter().filter(|(_, r)| r.custom) {
                    fresh.providers.insert(id.clone(), rec.clone());
                }
                if guard.copilot_synced {
                    if let Some(existing_cp) = guard.providers.get("github-copilot") {
                        fresh
                            .providers
                            .insert("github-copilot".to_string(), existing_cp.clone());
                        fresh.copilot_synced = true;
                    }
                }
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

fn parse_semver(raw: &str) -> Option<(u64, u64, u64, String)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    if trimmed.is_empty() {
        return None;
    }
    let (core, pre) = match trimmed.split_once('-') {
        Some((c, p)) => (c, p.to_string()),
        None => (trimmed, String::new()),
    };
    let core = core.split_once('+').map(|(c, _)| c).unwrap_or(core);
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    Some((major, minor, patch, pre))
}

/// Returns `true` strictly when `latest` is a newer SemVer version than `current`.
pub fn is_newer_version(latest: &str, current: &str) -> bool {
    let (Some(l), Some(c)) = (parse_semver(latest), parse_semver(current)) else {
        return false;
    };
    match (l.0, l.1, l.2).cmp(&(c.0, c.1, c.2)) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => match (l.3.is_empty(), c.3.is_empty()) {
            // Stable release is newer than a prerelease of the same version
            (true, false) => true,
            (false, true) => false,
            (true, true) => false,
            (false, false) => l.3 > c.3,
        },
    }
}

pub fn parse_sha256sums(content: &str) -> std::collections::BTreeMap<String, String> {
    let mut map = std::collections::BTreeMap::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(file) = parts.next() else {
            continue;
        };
        if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
            let clean_name = file.trim_start_matches('*').to_ascii_lowercase();
            map.insert(clean_name, hash.to_ascii_lowercase());
        }
    }
    map
}

struct ReleaseAssets {
    desktop: Option<(String, String)>,
    cli: Option<(String, String)>,
    web_ui: Option<(String, String)>,
    checksums: Option<(String, String)>,
    fallback: Option<(String, String)>,
}

fn collect_windows_release_assets(release: &Value) -> ReleaseAssets {
    let mut out = ReleaseAssets {
        desktop: None,
        cli: None,
        web_ui: None,
        checksums: None,
        fallback: None,
    };
    let Some(assets) = release.get("assets").and_then(Value::as_array) else {
        return out;
    };
    for asset in assets {
        let Some(name) = asset.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(url) = asset
            .get("browser_download_url")
            .and_then(Value::as_str)
            .map(ToString::to_string)
        else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if lower == "onethycode.exe" || lower == "onethy-desktop.exe" {
            out.desktop = Some((name.to_string(), url));
        } else if lower == "onethy.exe" {
            out.cli = Some((name.to_string(), url));
        } else if lower == "web-ui.zip" {
            out.web_ui = Some((name.to_string(), url));
        } else if lower == "sha256sums.txt" || lower == "checksums.txt" {
            out.checksums = Some((name.to_string(), url));
        } else if out.fallback.is_none()
            && (lower.ends_with(".exe") || lower.ends_with(".msi") || lower.ends_with(".zip"))
        {
            out.fallback = Some((name.to_string(), url));
        }
    }
    out
}

pub async fn check_github_updates_v2() -> Value {
    let current = env!("CARGO_PKG_VERSION").to_string();
    let url = "https://api.github.com/repos/danie2022157-ui/onethy-code-rust/releases/latest";
    let empty_resp = || {
        json!({
            "current": current,
            "latest": current,
            "tag": format!("v{current}"),
            "updateAvailable": false,
            "url": Value::Null,
            "notes": Value::Null,
            "publishedAt": Value::Null,
            "assetName": Value::Null,
            "assetUrl": Value::Null,
            "assets": {}
        })
    };
    let Ok(client) = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .user_agent(format!("OnethyCode/{current}"))
        .build()
    else {
        return empty_resp();
    };
    let Ok(resp) = client.get(url).send().await else {
        return empty_resp();
    };
    if !resp.status().is_success() {
        return empty_resp();
    }
    let Ok(val) = resp.json::<Value>().await else {
        return empty_resp();
    };
    let tag = val
        .get("tag_name")
        .and_then(Value::as_str)
        .unwrap_or(&current);
    let latest = tag.trim_start_matches(['v', 'V']).to_string();
    let html_url = val.get("html_url").cloned().unwrap_or(Value::Null);
    let notes = val.get("body").cloned().unwrap_or(Value::Null);
    let published_at = val.get("published_at").cloned().unwrap_or(Value::Null);
    let assets = collect_windows_release_assets(&val);
    let primary = assets
        .desktop
        .as_ref()
        .or(assets.cli.as_ref())
        .or(assets.fallback.as_ref());
    let (asset_name, asset_url) = match primary {
        Some((n, u)) => (Some(n.clone()), Some(u.clone())),
        None => (None, None),
    };
    json!({
        "current": current,
        "latest": latest,
        "tag": tag,
        "updateAvailable": is_newer_version(&latest, &current),
        "url": html_url,
        "notes": notes,
        "publishedAt": published_at,
        "assetName": asset_name,
        "assetUrl": asset_url,
        "assets": {
            "desktop": assets.desktop.as_ref().map(|(n, u)| json!({ "name": n, "url": u })),
            "cli": assets.cli.as_ref().map(|(n, u)| json!({ "name": n, "url": u })),
            "webUi": assets.web_ui.as_ref().map(|(n, u)| json!({ "name": n, "url": u })),
            "checksums": assets.checksums.as_ref().map(|(n, u)| json!({ "name": n, "url": u })),
        }
    })
}

fn updates_staging_root() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("onethycode")
        .join("updates")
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

    let mut to_download: Vec<(String, String, String)> = Vec::new();
    for (role, key) in [("desktop", "desktop"), ("cli", "cli"), ("webUi", "webUi")] {
        if let Some(obj) = info.get("assets").and_then(|a| a.get(key)) {
            if let (Some(name), Some(url)) = (
                obj.get("name").and_then(Value::as_str),
                obj.get("url").and_then(Value::as_str),
            ) {
                to_download.push((role.to_string(), name.to_string(), url.to_string()));
            }
        }
    }
    if to_download.is_empty() {
        if let (Some(name), Some(url)) = (
            info.get("assetName").and_then(Value::as_str),
            info.get("assetUrl").and_then(Value::as_str),
        ) {
            to_download.push(("primary".to_string(), name.to_string(), url.to_string()));
        } else {
            return Err(
                "Nenhum artefato de atualização Windows encontrado na última release do GitHub."
                    .to_string(),
            );
        }
    }

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(180))
        .user_agent(format!("OnethyCode/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())?;

    // Optional SHA256SUMS.txt integrity verification
    let mut expected_sums: std::collections::BTreeMap<String, String> =
        std::collections::BTreeMap::new();
    if let Some(sum_url) = info
        .get("assets")
        .and_then(|a| a.get("checksums"))
        .and_then(|c| c.get("url"))
        .and_then(Value::as_str)
    {
        if let Ok(resp) = client.get(sum_url).send().await {
            if resp.status().is_success() {
                if let Ok(txt) = resp.text().await {
                    expected_sums = parse_sha256sums(&txt);
                }
            }
        }
    }

    let safe_tag: String = tag
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let base_dir = updates_staging_root().join(if safe_tag.is_empty() {
        "latest"
    } else {
        &safe_tag
    });
    std::fs::create_dir_all(&base_dir).map_err(|e| e.to_string())?;

    let mut total_bytes = 0usize;
    let mut verified_checksums = false;
    let mut staged_files = serde_json::Map::new();
    let mut primary_staged: Option<PathBuf> = None;

    for (role, asset_name, asset_url) in &to_download {
        let resp = client
            .get(asset_url)
            .send()
            .await
            .map_err(|e| format!("Falha ao baixar {asset_name}: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!(
                "Download de {asset_name} falhou com HTTP {}",
                resp.status()
            ));
        }
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
        if bytes.is_empty() {
            return Err(format!("Arquivo de atualização vazio: {asset_name}"));
        }
        let actual_hash = sha256_hex(&bytes);
        if let Some(expected) = expected_sums.get(&asset_name.to_ascii_lowercase()) {
            if &actual_hash != expected {
                return Err(format!(
                    "Falha de integridade SHA-256 para {asset_name} (esperado {expected}, obtido {actual_hash})."
                ));
            }
            verified_checksums = true;
        }
        let safe_name: String = asset_name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            .collect();
        let out_path = base_dir.join(if safe_name.is_empty() {
            "OnethyCode.exe"
        } else {
            &safe_name
        });
        std::fs::write(&out_path, &bytes).map_err(|e| e.to_string())?;
        total_bytes = total_bytes.saturating_add(bytes.len());
        if primary_staged.is_none() {
            primary_staged = Some(out_path.clone());
        }
        staged_files.insert(
            role.clone(),
            json!({
                "name": asset_name,
                "path": out_path.to_string_lossy(),
                "bytes": bytes.len(),
                "sha256": actual_hash
            }),
        );
    }

    let manifest = json!({
        "version": latest,
        "tag": tag,
        "stagingDir": base_dir.to_string_lossy(),
        "verifiedSha256": verified_checksums,
        "files": staged_files,
        "downloadedAt": now_ms(),
    });
    let _ = std::fs::write(
        base_dir.join("manifest.json"),
        serde_json::to_string_pretty(&manifest).unwrap_or_default(),
    );
    let _ = std::fs::write(
        updates_staging_root().join("latest-staged.json"),
        serde_json::to_string_pretty(&manifest).unwrap_or_default(),
    );

    Ok(json!({
        "version": latest,
        "tag": tag,
        "assetName": to_download.first().map(|(_, n, _)| n.clone()),
        "stagedPath": primary_staged.map(|p| p.to_string_lossy().to_string()),
        "stagingDir": base_dir.to_string_lossy(),
        "files": staged_files,
        "verifiedSha256": verified_checksums,
        "bytes": total_bytes,
        "ready": true
    }))
}

fn resolve_production_install_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let lower = parent.to_string_lossy().to_ascii_lowercase();
            // Never overwrite a Cargo target/debug or target/release directory
            if !lower.contains("\\target\\") && !lower.contains("/target/") && !lower.contains("onethy-target") {
                return parent.to_path_buf();
            }
        }
    }
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("Programs")
        .join("OnethyCode")
}

/// Applies the staged GitHub release update atomically with backup & rollback.
/// Downloads the latest release automatically if nothing is staged yet.
pub async fn apply_github_update_v2(restart: bool) -> Result<Value, String> {
    let latest_pointer = updates_staging_root().join("latest-staged.json");
    let manifest: Value = match std::fs::read_to_string(&latest_pointer)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
    {
        Some(m)
            if m.get("stagingDir")
                .and_then(Value::as_str)
                .map(|d| Path::new(d).is_dir())
                .unwrap_or(false) =>
        {
            m
        }
        _ => {
            let downloaded = download_github_update_v2().await?;
            downloaded
        }
    };

    let staging_dir = manifest
        .get("stagingDir")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .ok_or_else(|| "Diretório de staging da atualização não encontrado.".to_string())?;
    let install_dir = resolve_production_install_dir();
    let version = manifest
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("latest")
        .to_string();

    #[cfg(windows)]
    {
        let script_path = staging_dir.join("apply-update.ps1");
        let ps_stage = escape_ps_single_quoted(&staging_dir.to_string_lossy());
        let ps_install = escape_ps_single_quoted(&install_dir.to_string_lossy());
        let ps_restart = if restart { "$true" } else { "$false" };
        let script = format!(
            r#"$ErrorActionPreference = 'Stop'
$stage = '{ps_stage}'
$dest = '{ps_install}'
$restart = {ps_restart}
New-Item -ItemType Directory -Force -Path $dest | Out-Null

# Wait briefly for current app/CLI to release file handles, then close remaining instances in install dir
Start-Sleep -Milliseconds 600
foreach ($procName in @('OnethyCode', 'onethy')) {{
  Get-Process -Name $procName -ErrorAction SilentlyContinue | Where-Object {{
    try {{ $_.Path -and $_.Path.StartsWith($dest, [System.StringComparison]::OrdinalIgnoreCase) }} catch {{ $false }}
  }} | ForEach-Object {{
    Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue
  }}
}}
Start-Sleep -Milliseconds 500

$backups = @()
try {{
  foreach ($bin in @('OnethyCode.exe', 'onethy.exe')) {{
    $src = Join-Path $stage $bin
    $dst = Join-Path $dest $bin
    if (Test-Path -LiteralPath $src) {{
      if (Test-Path -LiteralPath $dst) {{
        $bak = "$dst.bak"
        Copy-Item -LiteralPath $dst -Destination $bak -Force
        $backups += @(@{{ dst = $dst; bak = $bak }})
      }}
      Copy-Item -LiteralPath $src -Destination $dst -Force
    }}
  }}
  $uiZip = Join-Path $stage 'web-ui.zip'
  if (Test-Path -LiteralPath $uiZip) {{
    $extract = Join-Path $stage 'web-ui-extract'
    if (Test-Path -LiteralPath $extract) {{ Remove-Item -LiteralPath $extract -Recurse -Force }}
    Expand-Archive -LiteralPath $uiZip -DestinationPath $extract -Force
    $uiDest = Join-Path $dest 'web-ui'
    $uiBak = "$uiDest.bak"
    if (Test-Path -LiteralPath $uiBak) {{ Remove-Item -LiteralPath $uiBak -Recurse -Force }}
    if (Test-Path -LiteralPath $uiDest) {{ Move-Item -LiteralPath $uiDest -Destination $uiBak -Force }}
    $nested = Join-Path $extract 'web-ui'
    if (Test-Path -LiteralPath $nested) {{
      Move-Item -LiteralPath $nested -Destination $uiDest -Force
    }} else {{
      Move-Item -LiteralPath $extract -Destination $uiDest -Force
    }}
    if (Test-Path -LiteralPath $uiBak) {{ Remove-Item -LiteralPath $uiBak -Recurse -Force -ErrorAction SilentlyContinue }}
  }}
  foreach ($b in $backups) {{
    if (Test-Path -LiteralPath $b.bak) {{ Remove-Item -LiteralPath $b.bak -Force -ErrorAction SilentlyContinue }}
  }}
}} catch {{
  foreach ($b in $backups) {{
    if (Test-Path -LiteralPath $b.bak) {{ Copy-Item -LiteralPath $b.bak -Destination $b.dst -Force -ErrorAction SilentlyContinue }}
  }}
  throw
}}

if ($restart) {{
  $appExe = Join-Path $dest 'OnethyCode.exe'
  if (Test-Path -LiteralPath $appExe) {{
    Start-Process -FilePath $appExe -WorkingDirectory $dest | Out-Null
  }}
}}
"#
        );
        std::fs::write(&script_path, script).map_err(|e| e.to_string())?;
        let mut ps = std::process::Command::new("powershell.exe");
        ps.args([
            "-NoProfile",
            "-WindowStyle",
            "Hidden",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            &script_path.to_string_lossy(),
        ]);
        {
            use std::os::windows::process::CommandExt;
            ps.creation_flags(0x0800_0000);
        }
        ps.spawn()
            .map_err(|e| format!("Falha ao iniciar aplicador de atualização: {e}"))?;

        Ok(json!({
            "applied": true,
            "scheduled": true,
            "restart": restart,
            "version": version,
            "installDir": install_dir.to_string_lossy(),
            "stagingDir": staging_dir.to_string_lossy()
        }))
    }

    #[cfg(not(windows))]
    {
        let _ = restart;
        Ok(json!({
            "applied": false,
            "scheduled": false,
            "version": version,
            "installDir": install_dir.to_string_lossy(),
            "stagingDir": staging_dir.to_string_lossy(),
            "message": "Auto-apply script is implemented for Windows; install manually from stagingDir."
        }))
    }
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
        let mut ps = std::process::Command::new("powershell.exe");
        ps.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script]);
        {
            use std::os::windows::process::CommandExt;
            ps.creation_flags(0x0800_0000);
        }
        ps.spawn().is_ok()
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
        let run_reg = |args: &[&str]| -> bool {
            use std::os::windows::process::CommandExt;
            std::process::Command::new("reg.exe")
                .args(args)
                .creation_flags(0x0800_0000)
                .status()
                .is_ok_and(|s| s.success())
        };
        let ok1 = run_reg(&[
            "add",
            "HKCU\\Software\\Classes\\onethycode",
            "/ve",
            "/d",
            "URL:OnethyCode Protocol",
            "/f",
        ]);
        let ok2 = run_reg(&[
            "add",
            "HKCU\\Software\\Classes\\onethycode",
            "/v",
            "URL Protocol",
            "/d",
            "",
            "/f",
        ]);
        let ok3 = run_reg(&[
            "add",
            "HKCU\\Software\\Classes\\onethycode\\shell\\open\\command",
            "/ve",
            "/d",
            &cmd_val,
            "/f",
        ]);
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
    if raw.contains("oauth_token_expired") {
        return "Seu login OAuth da OpenAI (ChatGPT) expirou. Reconecte em Configuracoes > Provedores > ChatGPT / OpenAI para continuar.".to_string();
    }
    if lower.contains("operation timed out") || lower.contains("timed out") {
        return "Tempo esgotado ao conectar com o provedor. Verifique sua internet/proxy ou troque de provedor/modelo.".to_string();
    }
    if lower.contains("error decoding response body")
        || lower.contains("connection reset")
        || lower.contains("unexpected eof")
        || lower.contains("broken pipe")
    {
        return format!(
            "A conexão de streaming com o provedor foi interrompida antes do fim da resposta após tentativas automáticas ({raw}). Envie \"continua\" ou tente novamente."
        );
    }
    if raw.contains("codex_model_not_supported")
        || lower.contains("not supported when using codex")
    {
        return "Este modelo nao e suportado pela sua conta ChatGPT / Codex OAuth. Selecione um modelo Codex compativel (ex.: gpt-5.6-sol, gpt-6-luna) ou use uma chave de API padrao da OpenAI.".to_string();
    }
    if raw.contains("model_not_supported") {
        return "Este modelo nao esta disponivel ou suportado na sua conta/plano deste provedor. Selecione outro modelo.".to_string();
    }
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

fn latest_user_prompt_info(history: &[PublicSessionMessage]) -> Option<(&str, bool)> {
    history.iter().rev().find_map(|msg| match msg {
        PublicSessionMessage::User {
            text,
            files,
            agents,
            skills,
            ..
        } => {
            let has_attachments = files.as_ref().is_some_and(|v| !v.is_empty())
                || agents.as_ref().is_some_and(|v| !v.is_empty())
                || skills.as_ref().is_some_and(|v| !v.is_empty());
            Some((text.as_str(), has_attachments))
        }
        _ => None,
    })
}

fn normalize_greeting_token(raw: &str) -> String {
    raw.trim()
        .trim_matches(|c: char| c.is_ascii_punctuation() || c == '¿' || c == '¡')
        .to_lowercase()
}

fn is_pure_greeting_turn(history: &[PublicSessionMessage]) -> bool {
    let Some((text, has_attachments)) = latest_user_prompt_info(history) else {
        return false;
    };
    if has_attachments {
        return false;
    }
    let cleaned = normalize_greeting_token(text);
    matches!(
        cleaned.as_str(),
        "ola"
            | "olá"
            | "oi"
            | "oii"
            | "oiii"
            | "opa"
            | "eae"
            | "e ai"
            | "e aí"
            | "salve"
            | "bom dia"
            | "boa tarde"
            | "boa noite"
            | "tudo bem"
            | "ola tudo bem"
            | "olá tudo bem"
            | "oi tudo bem"
            | "hello"
            | "hi"
            | "hey"
            | "good morning"
            | "good afternoon"
            | "good evening"
    )
}

fn normalize_rel_path(ws_path: &Path, raw: &str) -> Option<(String, PathBuf)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let pb = PathBuf::from(trimmed);
    let full = if pb.is_absolute() { pb } else { ws_path.join(pb) };
    let rel = full
        .strip_prefix(ws_path)
        .unwrap_or(&full)
        .to_string_lossy()
        .replace('\\', "/");
    let rel = rel.trim_start_matches("./").to_string();
    Some((rel, full))
}

fn looks_like_unfinished_narration(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed.contains("[GOAL_DONE]")
        || trimmed.contains("[GOAL_BLOCKED]")
        || trimmed.ends_with('?')
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    // Inspect the tail of the message where models typically narrate the unexecuted next step.
    let tail = if lower.chars().count() > 420 {
        let start = lower
            .char_indices()
            .rev()
            .nth(420)
            .map(|(i, _)| i)
            .unwrap_or(0);
        &lower[start..]
    } else {
        lower.as_str()
    };
    const PHRASES: &[&str] = &[
        "vou tentar",
        "vou clicar",
        "vou continuar",
        "vou fazer",
        "vou editar",
        "vou começar",
        "vou comecar",
        "vou substituir",
        "vou remover",
        "vou corrigir",
        "vou criar",
        "vou atualizar",
        "vou aplicar",
        "vou ler",
        "vou analisar",
        "vou implementar",
        "vou rodar",
        "vou iniciar",
        "vou alterar",
        "vou ajustar",
        "começando pelo",
        "comecando pelo",
        "primeiro, vou",
        "primeiro vou",
        "agora vou",
        "em seguida vou",
        "próximo passo",
        "proximo passo",
        "deixa eu ",
        "vou abrir",
        "vou verificar",
        "vou checar",
        "vou testar",
        "vou executar",
        "vou procurar",
        "vou navegar",
        "vou digitar",
        "vou pressionar",
        "vou focar",
        "let me ",
        "i will now",
        "i'll now",
        "i will edit",
        "i'll edit",
        "i will update",
        "i'll update",
        "i will fix",
        "i'll fix",
        "i will start",
        "i'll start",
        "i am going to ",
        "i'm going to ",
        "next, i will",
        "next, i'll",
        "next i will",
        "next i'll",
        "voy a ",
        "ahora voy a",
    ];
    PHRASES.iter().any(|p| tail.contains(p))
}

fn is_parallel_readonly_tool(name: &str, args: &Value) -> bool {
    match name {
        "read_file"
        | "read"
        | "list_dir"
        | "glob"
        | "grep"
        | "read_media"
        | "webfetch"
        | "websearch"
        | "lsp"
        | "lsp_status"
        | "lsp_diagnostics"
        | "lsp_hover"
        | "lsp_definition"
        | "lsp_references"
        | "git_status"
        | "git_diff"
        | "worktree_list"
        | "memory_list"
        | "memory_read"
        | "models"
        | "mcp"
        | "list_mcp_resources"
        | "read_mcp_resource"
        | "omni_mcp"
        | "omni_intelligence"
        | "goal_status"
        | "schedule_list" => true,
        "git" => matches!(
            args.get("action").and_then(Value::as_str),
            Some("status" | "diff" | "worktree_list")
        ),
        "memory" => matches!(
            args.get("action").and_then(Value::as_str),
            Some("list" | "read")
        ),
        "semantic_search" => matches!(
            args.get("action").and_then(Value::as_str),
            None | Some("search")
        ),
        "schedule" => matches!(args.get("action").and_then(Value::as_str), Some("list")),
        "goal" => matches!(args.get("action").and_then(Value::as_str), Some("status")),
        "background_task" => matches!(
            args.get("action").and_then(Value::as_str),
            Some("list" | "logs")
        ),
        "omni" => matches!(
            args.get("module").and_then(Value::as_str),
            Some("search" | "models")
        ),
        _ => false,
    }
}

fn collect_mutated_files(
    tool_name: &str,
    arguments: &Value,
    ws_path: &Path,
) -> Vec<(String, PathBuf, Option<String>)> {
    if !matches!(
        tool_name,
        "write" | "write_file" | "edit" | "edit_file" | "patch" | "apply_patch" | "delete" | "delete_file"
    ) {
        return Vec::new();
    }
    let mut raw_paths: Vec<String> = Vec::new();
    if let Some(p) = arguments
        .get("filePath")
        .or_else(|| arguments.get("file_path"))
        .or_else(|| arguments.get("path"))
        .and_then(Value::as_str)
    {
        raw_paths.push(p.to_string());
    }
    if let Some(files) = arguments.get("files").and_then(Value::as_array) {
        for item in files {
            if let Some(p) = item
                .get("path")
                .or_else(|| item.get("filePath"))
                .or_else(|| item.get("file_path"))
                .and_then(Value::as_str)
            {
                raw_paths.push(p.to_string());
            }
        }
    }
    if let Some(patch_text) = arguments.get("patchText").and_then(Value::as_str) {
        for line in patch_text.lines() {
            let trimmed = line.trim_end_matches('\r');
            for prefix in [
                "*** Add File:",
                "*** Update File:",
                "*** Delete File:",
                "*** Move to:",
            ] {
                if let Some(rest) = trimmed.strip_prefix(prefix) {
                    let p = rest.trim();
                    if !p.is_empty() {
                        raw_paths.push(p.to_string());
                    }
                }
            }
        }
    }

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in raw_paths {
        if let Some((rel, full)) = normalize_rel_path(ws_path, &raw) {
            if seen.insert(rel.clone()) {
                let before = if full.is_file() {
                    std::fs::read_to_string(&full).ok()
                } else {
                    None
                };
                out.push((rel, full, before));
            }
        }
    }
    out
}

pub fn detect_media_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes
        .iter()
        .take(256)
        .copied()
        .collect::<Vec<_>>()
        .windows(4)
        .any(|w| w.eq_ignore_ascii_case(b"<svg"))
    {
        "image/svg+xml"
    } else {
        "image/png"
    }
}

fn extension_for_image_mime(mime: &str) -> &'static str {
    match mime.to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/svg+xml" => "svg",
        "image/avif" => "avif",
        _ => "png",
    }
}

fn media_dir_path() -> PathBuf {
    std::env::var("ONETHY_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            dirs::data_local_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join("onethycode")
        })
        .join("media")
}

pub fn save_media_blob(bytes: &[u8]) -> Result<String, String> {
    let hash = sha256_hex(bytes);
    let dir = media_dir_path();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let dest = dir.join(&hash);
    if !dest.exists() {
        std::fs::write(&dest, bytes).map_err(|e| e.to_string())?;
    }
    Ok(hash)
}

pub fn load_media_blob(hash: &str) -> Option<Vec<u8>> {
    let clean = hash.trim();
    if clean.len() < 16 || clean.len() > 128 || !clean.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    std::fs::read(media_dir_path().join(clean)).ok()
}

/// Pure-Rust SHA-256 (FIPS 180-4) returning a 64-char lowercase hex digest.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = data.to_vec();
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

fn percent_encode_uri(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

fn is_standard_openai_api_key(key: &str) -> bool {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return false;
    }
    // ChatGPT OAuth JWTs contain two dots (`eyJ... . ... . ...`) and are rejected by api.openai.com/v1/images.
    if trimmed.starts_with("eyJ") && trimmed.matches('.').count() >= 2 {
        return false;
    }
    true
}

fn build_image_save_path(base: &Path, idx: usize, total: usize, ext: &str) -> PathBuf {
    let suffix = if total > 1 {
        format!("-{}", idx + 1)
    } else {
        String::new()
    };
    let stem = base
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("generated");
    let final_ext = base
        .extension()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(ext);
    let file_name = format!("{stem}{suffix}.{final_ext}");
    match base.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.join(file_name),
        _ => PathBuf::from(file_name),
    }
}

fn aspect_dimensions(aspect: Option<&str>) -> (&'static str, u32, u32) {
    match aspect {
        Some("16:9") => ("1536x1024", 1280, 720),
        Some("4:3") | Some("3:2") => ("1536x1024", 1200, 900),
        Some("9:16") => ("1024x1536", 720, 1280),
        Some("3:4") | Some("2:3") => ("1024x1536", 900, 1200),
        _ => ("1024x1024", 1024, 1024),
    }
}

impl OnethyEngine {
    /// Collect all file diffs recorded in tool call `metadata.files` for a session (or since `from_message_id`),
    /// so Turn Diffs and Review work identically in both Git and non-Git folders.
    pub fn session_diff_from_messages_v2(
        &self,
        session_id: &str,
        from_message_id: Option<&str>,
    ) -> Vec<FileDiffInfoV2> {
        let Ok(messages) = self.store.list_messages_v2(session_id) else {
            return Vec::new();
        };
        let mut started = from_message_id.is_none();
        let mut by_file: std::collections::BTreeMap<String, FileDiffInfoV2> =
            std::collections::BTreeMap::new();
        for msg in messages {
            if let Some(target_id) = from_message_id {
                if !started {
                    if v2_message_id(&msg) == target_id {
                        started = true;
                    }
                    continue;
                }
                if matches!(msg, PublicSessionMessage::User { .. }) {
                    break;
                }
            }
            if let PublicSessionMessage::Assistant { content, .. } = msg {
                for part in content {
                    if let AssistantContentPart::Tool {
                        state: AssistantToolState::Completed { metadata: Some(meta), .. },
                        ..
                    } = part
                    {
                        if let Some(files) = meta.get("files").and_then(Value::as_array) {
                            for item in files {
                                if let Ok(fd) = serde_json::from_value::<FileDiffInfoV2>(item.clone()) {
                                    by_file.insert(fd.file.clone(), fd);
                                }
                            }
                        }
                    }
                }
            }
        }
        by_file.into_values().collect()
    }

    /// Multi-provider image generation shared by both chat `generate_image` tool and `/api/experimental/generate/image`.
    pub async fn generate_images_v2(
        &self,
        args: &Value,
        cwd: Option<&Path>,
    ) -> Result<Value, String> {
        let prompt = args
            .get("prompt")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        if prompt.is_empty() {
            return Err("prompt is required for image generation".to_string());
        }

        let (requested_provider, requested_model): (Option<String>, Option<String>) =
            if let Some(m_obj) = args.get("model").and_then(Value::as_object) {
                (
                    m_obj
                        .get("providerID")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty()),
                    m_obj
                        .get("id")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                )
            } else if let Some(m_str) = args
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Some((prov, id)) = m_str.split_once('/') {
                    (Some(prov.to_ascii_lowercase()), Some(id.to_string()))
                } else {
                    let lower = m_str.to_ascii_lowercase();
                    let inferred_prov = if lower.contains("gemini") || lower.contains("imagen") {
                        Some("google".to_string())
                    } else if lower.contains("grok") {
                        Some("xai".to_string())
                    } else if lower == "free" || lower.contains("pollinations") || lower.contains("flux") {
                        Some("pollinations".to_string())
                    } else if lower.contains("gpt-image") || lower.contains("dall-e") {
                        Some("openai".to_string())
                    } else {
                        None
                    };
                    (inferred_prov, Some(m_str.to_string()))
                }
            } else {
                (None, None)
            };

        let count = args
            .get("count")
            .or_else(|| args.get("n"))
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .clamp(1, 4) as usize;
        let aspect = args.get("aspect").and_then(Value::as_str);
        let (default_size, width, height) = aspect_dimensions(aspect);
        let size = args
            .get("size")
            .and_then(Value::as_str)
            .unwrap_or(default_size);

        // Load optional reference images (either inline base64 `images[]` or local `referenceImages[]`).
        let mut ref_images: Vec<(String, String)> = Vec::new();
        if let Some(arr) = args.get("images").and_then(Value::as_array) {
            for item in arr {
                if let Some(data) = item
                    .get("data")
                    .or_else(|| item.get("base64"))
                    .and_then(Value::as_str)
                {
                    let mime = item
                        .get("mime")
                        .or_else(|| item.get("mimeType"))
                        .and_then(Value::as_str)
                        .unwrap_or("image/png");
                    ref_images.push((data.to_string(), mime.to_string()));
                }
            }
        }
        if let Some(paths) = args.get("referenceImages").and_then(Value::as_array) {
            for p_val in paths {
                if let Some(raw) = p_val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    let full = match cwd {
                        Some(base) if !Path::new(raw).is_absolute() => base.join(raw),
                        _ => PathBuf::from(raw),
                    };
                    let bytes = std::fs::read(&full)
                        .map_err(|e| format!("Failed to read reference image `{raw}`: {e}"))?;
                    let mime = detect_media_mime(&bytes).to_string();
                    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                    ref_images.push((b64, mime));
                }
            }
        }

        let keys = self.saved_keys_map();
        let lookup = |provider: &str, envs: &[&str]| -> Option<String> {
            keys.get(provider)
                .cloned()
                .or_else(|| envs.iter().find_map(|e| std::env::var(e).ok()))
                .filter(|k| !k.trim().is_empty())
        };
        let openai_key = lookup("openai", &["OPENAI_API_KEY"]).filter(|k| is_standard_openai_api_key(k));
        let google_key = lookup("google", &["GOOGLE_API_KEY", "GEMINI_API_KEY"])
            .or_else(|| lookup("gemini", &["GEMINI_API_KEY"]));
        let openrouter_key = lookup("openrouter", &["OPENROUTER_API_KEY"]);
        let xai_key = lookup("xai", &["XAI_API_KEY"]);

        let pick_default_provider = || -> (&str, Option<String>) {
            if let Some(k) = openai_key.clone() {
                ("openai", Some(k))
            } else if let Some(k) = google_key.clone() {
                ("google", Some(k))
            } else if let Some(k) = openrouter_key.clone() {
                ("openrouter", Some(k))
            } else if let Some(k) = xai_key.clone() {
                ("xai", Some(k))
            } else {
                ("pollinations", None)
            }
        };
        let (provider, api_key, matched_requested): (&str, Option<String>, bool) =
            match requested_provider.as_deref() {
                Some("openai") if openai_key.is_some() => ("openai", openai_key.clone(), true),
                Some("google") | Some("gemini") if google_key.is_some() => {
                    ("google", google_key.clone(), true)
                }
                Some("openrouter") if openrouter_key.is_some() => {
                    ("openrouter", openrouter_key.clone(), true)
                }
                Some("xai") if xai_key.is_some() => ("xai", xai_key.clone(), true),
                Some("pollinations") | Some("free") => ("pollinations", None, true),
                _ => {
                    let (p, k) = pick_default_provider();
                    (p, k, requested_provider.is_none())
                }
            };
        let requested_model = if matched_requested {
            requested_model
        } else {
            None
        };

        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(90))
            .build()
            .map_err(|e| e.to_string())?;

        let (model_label, raw_images): (String, Vec<Vec<u8>>) = match provider {
            "openai" => {
                let api_key = api_key.ok_or_else(|| {
                    "Chave de API padrao da OpenAI (sk-...) nao configurada para geracao de imagem.".to_string()
                })?;
                let candidates: Vec<&str> = match requested_model.as_deref() {
                    Some(m) => vec![m],
                    None => vec!["gpt-image-1", "dall-e-3"],
                };
                let mut last_err = String::new();
                let mut found: Option<(String, Vec<Vec<u8>>)> = None;
                for model in candidates {
                    let req_n = if model == "dall-e-3" { 1 } else { count };
                    let mut payload = json!({
                        "model": model,
                        "prompt": prompt,
                        "n": req_n,
                        "size": if model == "dall-e-3" && size == "1536x1024" {
                            "1792x1024"
                        } else if model == "dall-e-3" && size == "1024x1536" {
                            "1024x1792"
                        } else {
                            size
                        },
                    });
                    if model == "dall-e-3" {
                        payload["response_format"] = json!("b64_json");
                    }
                    let resp = client
                        .post("https://api.openai.com/v1/images/generations")
                        .bearer_auth(&api_key)
                        .json(&payload)
                        .send()
                        .await
                        .map_err(|e| e.to_string())?;
                    let status = resp.status();
                    let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
                    if !status.is_success() {
                        last_err = format!("OpenAI images ({model}) HTTP {status}: {val}");
                        continue;
                    }
                    let mut decoded = Vec::new();
                    if let Some(arr) = val.get("data").and_then(Value::as_array) {
                        for item in arr {
                            if let Some(b64) = item.get("b64_json").and_then(Value::as_str) {
                                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                                    decoded.push(bytes);
                                }
                            } else if let Some(url) = item.get("url").and_then(Value::as_str) {
                                if let Ok(r) = client.get(url).send().await {
                                    if let Ok(bytes) = r.bytes().await {
                                        decoded.push(bytes.to_vec());
                                    }
                                }
                            }
                        }
                    }
                    if !decoded.is_empty() {
                        found = Some((format!("openai/{model}"), decoded));
                        break;
                    }
                    last_err = format!("OpenAI ({model}) returned no images");
                }
                found.ok_or(last_err)?
            }
            "google" => {
                let api_key = api_key.ok_or_else(|| {
                    "Chave Google/Gemini nao configurada para geracao de imagem.".to_string()
                })?;
                let candidates: Vec<&str> = match requested_model.as_deref() {
                    Some(m) => vec![m],
                    None => vec!["gemini-2.5-flash-image", "gemini-2.0-flash-preview-image-generation"],
                };
                let mut last_err = String::new();
                let mut found: Option<(String, Vec<Vec<u8>>)> = None;
                for model in candidates {
                    let url = format!(
                        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
                    );
                    let mut parts = vec![json!({ "text": prompt })];
                    for (b64, mime) in &ref_images {
                        parts.push(json!({ "inlineData": { "mimeType": mime, "data": b64 } }));
                    }
                    let mut gen_cfg = json!({ "responseModalities": ["IMAGE", "TEXT"] });
                    if let Some(a) = aspect {
                        gen_cfg["imageConfig"] = json!({ "aspectRatio": a });
                    }
                    let resp = client
                        .post(&url)
                        .query(&[("key", api_key.as_str())])
                        .json(&json!({
                            "contents": [{ "parts": parts }],
                            "generationConfig": gen_cfg,
                        }))
                        .send()
                        .await
                        .map_err(|e| e.to_string())?;
                    let status = resp.status();
                    let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
                    if !status.is_success() {
                        last_err = format!("Google Gemini ({model}) HTTP {status}: {val}");
                        continue;
                    }
                    let mut decoded = Vec::new();
                    if let Some(cands) = val.get("candidates").and_then(Value::as_array) {
                        for c in cands {
                            if let Some(ps) = c.pointer("/content/parts").and_then(Value::as_array) {
                                for part in ps {
                                    if let Some(b64) = part.pointer("/inlineData/data").and_then(Value::as_str) {
                                        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                                            decoded.push(bytes);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if !decoded.is_empty() {
                        found = Some((format!("google/{model}"), decoded));
                        break;
                    }
                    last_err = format!("Google Gemini ({model}) returned no image data");
                }
                found.ok_or(last_err)?
            }
            "openrouter" => {
                let api_key = api_key.ok_or_else(|| {
                    "Chave OpenRouter nao configurada para geracao de imagem.".to_string()
                })?;
                let model = requested_model
                    .as_deref()
                    .unwrap_or("google/gemini-2.5-flash-image-preview");
                let content_val = if ref_images.is_empty() {
                    json!(prompt)
                } else {
                    let mut arr = vec![json!({ "type": "text", "text": prompt })];
                    for (b64, mime) in &ref_images {
                        arr.push(json!({
                            "type": "image_url",
                            "image_url": { "url": format!("data:{mime};base64,{b64}") }
                        }));
                    }
                    Value::Array(arr)
                };
                let resp = client
                    .post("https://openrouter.ai/api/v1/chat/completions")
                    .bearer_auth(&api_key)
                    .header("HTTP-Referer", "https://onethycode.local")
                    .header("X-Title", "OnethyCode")
                    .json(&json!({
                        "model": model,
                        "messages": [{ "role": "user", "content": content_val }],
                        "modalities": ["image", "text"]
                    }))
                    .send()
                    .await
                    .map_err(|e| e.to_string())?;
                let status = resp.status();
                let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
                if !status.is_success() {
                    return Err(format!("OpenRouter image API HTTP {status}: {val}"));
                }
                let mut decoded = Vec::new();
                if let Some(imgs) = val.pointer("/choices/0/message/images").and_then(Value::as_array) {
                    for img in imgs {
                        if let Some(url) = img.pointer("/image_url/url").and_then(Value::as_str) {
                            if let Some((_, b64)) = url.split_once(";base64,") {
                                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                                    decoded.push(bytes);
                                }
                            } else if url.starts_with("http") {
                                if let Ok(r) = client.get(url).send().await {
                                    if let Ok(bytes) = r.bytes().await {
                                        decoded.push(bytes.to_vec());
                                    }
                                }
                            }
                        }
                    }
                }
                if decoded.is_empty() {
                    return Err(format!("OpenRouter ({model}) returned no images"));
                }
                (format!("openrouter/{model}"), decoded)
            }
            "xai" => {
                let api_key = api_key.ok_or_else(|| {
                    "Chave xAI nao configurada para geracao de imagem.".to_string()
                })?;
                let model = requested_model.as_deref().unwrap_or("grok-2-image");
                let resp = client
                    .post("https://api.x.ai/v1/images/generations")
                    .bearer_auth(&api_key)
                    .json(&json!({
                        "model": model,
                        "prompt": prompt,
                        "n": count,
                        "response_format": "b64_json"
                    }))
                    .send()
                    .await
                    .map_err(|e| e.to_string())?;
                let status = resp.status();
                let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
                if !status.is_success() {
                    return Err(format!("xAI images API HTTP {status}: {val}"));
                }
                let mut decoded = Vec::new();
                if let Some(arr) = val.get("data").and_then(Value::as_array) {
                    for item in arr {
                        if let Some(b64) = item.get("b64_json").and_then(Value::as_str) {
                            if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                                decoded.push(bytes);
                            }
                        }
                    }
                }
                if decoded.is_empty() {
                    return Err(format!("xAI ({model}) returned no images"));
                }
                (format!("xai/{model}"), decoded)
            }
            _ => {
                // Free zero-key fallback via Pollinations so image generation works out of the box even with OAuth/Copilot-only setups.
                let trimmed_prompt: String = prompt.chars().take(480).collect();
                let encoded = percent_encode_uri(&trimmed_prompt);
                let mut decoded = Vec::new();
                for idx in 0..count {
                    // Pollinations requires a small 32-bit integer seed (64-bit timestamps return HTTP 400).
                    let seed = ((now_ms() as u64 % 899_999) + 100_000 + idx as u64) as u32;
                    let candidate_urls = [
                        format!(
                            "https://image.pollinations.ai/prompt/{encoded}?width={width}&height={height}&nologo=true&seed={seed}"
                        ),
                        format!(
                            "https://image.pollinations.ai/prompt/{encoded}?width=768&height=768&nologo=true&seed={}",
                            seed.wrapping_add(7)
                        ),
                    ];
                    let mut fetched: Option<Vec<u8>> = None;
                    let mut last_err = String::new();
                    for (attempt, url) in candidate_urls.iter().enumerate() {
                        if attempt > 0 {
                            tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
                        }
                        match client
                            .get(url)
                            .header("User-Agent", "OnethyCode/0.2")
                            .send()
                            .await
                        {
                            Ok(resp) if resp.status().is_success() => {
                                let bytes = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
                                let ct_ok = bytes.starts_with(b"\x89PNG")
                                    || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
                                    || bytes.starts_with(b"RIFF")
                                    || bytes.starts_with(b"GIF8");
                                if bytes.len() >= 128 && ct_ok {
                                    fetched = Some(bytes);
                                    break;
                                }
                                last_err = format!("resposta invalida ({} bytes)", bytes.len());
                            }
                            Ok(resp) => {
                                last_err = format!("HTTP {}", resp.status());
                            }
                            Err(e) => {
                                last_err = e.to_string();
                            }
                        }
                    }
                    let bytes = fetched.ok_or_else(|| {
                        format!(
                            "Falha na geracao gratuita ({last_err}). Voce tambem pode conectar uma chave OpenAI (sk-...), Google Gemini, OpenRouter ou xAI em Configuracoes -> Provedores."
                        )
                    })?;
                    decoded.push(bytes);
                }
                ("pollinations/image".to_string(), decoded)
            }
        };

        let output_target = args
            .get("outputPath")
            .or_else(|| args.get("output_path"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|p| match cwd {
                Some(base) if !Path::new(p).is_absolute() => base.join(p),
                _ => PathBuf::from(p),
            });

        let total = raw_images.len();
        let mut saved_paths: Vec<String> = Vec::new();
        let mut images_out: Vec<Value> = Vec::new();

        for (idx, bytes) in raw_images.into_iter().enumerate() {
            let mime = detect_media_mime(&bytes);
            let ext = extension_for_image_mime(mime);
            let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
            let uri = match save_media_blob(&bytes) {
                Ok(hash) => format!("media:{hash}"),
                Err(_) => format!("data:{mime};base64,{b64}"),
            };
            let mut saved_path: Option<String> = None;
            if let Some(ref base_out) = output_target {
                let target_file = build_image_save_path(base_out, idx, total, ext);
                if let Some(parent) = target_file.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                std::fs::write(&target_file, &bytes).map_err(|e| e.to_string())?;
                let display_path = target_file.to_string_lossy().replace('\\', "/");
                saved_paths.push(display_path.clone());
                saved_path = Some(display_path);
            }
            let display_name = saved_path
                .as_deref()
                .and_then(|p| Path::new(p).file_name().and_then(|n| n.to_str()))
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("generated-{}.{ext}", idx + 1));

            let mut rec = json!({
                "type": "image",
                "name": display_name,
                "mime": mime,
                "mimeType": mime,
                "uri": uri,
                "data": b64,
                "base64": b64,
            });
            if let Some(sp) = saved_path {
                rec["savedPath"] = json!(sp);
            }
            images_out.push(rec);
        }

        let summary = if saved_paths.is_empty() {
            format!("Generated {total} image(s) with {model_label}.")
        } else {
            format!(
                "Generated {total} image(s) with {model_label} and saved to {}.",
                saved_paths.join(", ")
            )
        };

        Ok(json!({
            "model": model_label,
            "count": total,
            "summary": summary,
            "savedPaths": saved_paths,
            "images": images_out,
        }))
    }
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
    fn subagent_card_metadata_carries_name_and_title() {
        // Title: description wins; prompt fallback takes first ~8 words.
        assert_eq!(subagent_title(Some("revisar o login"), "prompt longo aqui"), "revisar o login");
        assert_eq!(
            subagent_title(None, "um dois tres quatro cinco seis sete oito nove dez"),
            "um dois tres quatro cinco seis sete oito"
        );
        assert_eq!(subagent_title(Some("  "), ""), "tarefa delegada");
        // Display name: list lookup, capitalized fallback.
        let agents = vec![onethy_protocol::AgentProfile {
            id: "omni".to_string(),
            name: "Omni".to_string(),
            description: String::new(),
            system_prompt: String::new(),
            default_model: None,
            effort: Default::default(),
            builtin: true,
            allowed_tools: None,
            source: "builtin".to_string(),
        }];
        assert_eq!(agent_display_name(&agents, "omni"), "Omni");
        assert_eq!(agent_display_name(&agents, "browser"), "Browser");
        // Metadata payload used by progress/success/failed + persisted part
        // in both sequential and parallel paths.
        for status in ["running", "completed", "failed"] {
            let meta = subagent_metadata("ses_child", "omni", "Omni", "revisar o login", status);
            assert_eq!(meta["sessionID"], "ses_child");
            assert_eq!(meta["agent"], "omni");
            assert_eq!(meta["agentName"], "Omni");
            assert_eq!(meta["title"], "revisar o login");
            assert_eq!(meta["status"], status);
        }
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
        // AutoMode & Auto Thinking roundtrip: patch -> config() -> entries (TUI/Web UI path).
        engine
            .patch_config_v2(&json!({
                "automode": {
                    "enabled": true,
                    "tier": "balanced",
                    "thinkingRouting": true,
                    "selectedModels": ["openai/gpt-6-luna", "github-copilot/claude-sonnet-5"]
                }
            }))
            .unwrap();
        assert!(engine.config().automode.enabled);
        assert_eq!(engine.config().automode.tier, "balanced");
        assert!(engine.config().automode.thinking_routing);
        assert_eq!(
            engine.config().automode.selected_models.as_deref(),
            Some(&["openai/gpt-6-luna".to_string(), "github-copilot/claude-sonnet-5".to_string()][..])
        );
        let entries = engine.config_entries_v2(None);
        assert_eq!(entries[0]["info"]["experimental"]["automode"]["enabled"], true);
        assert_eq!(entries[0]["info"]["experimental"]["automode"]["tier"], "balanced");
        assert_eq!(entries[0]["info"]["experimental"]["automode"]["thinkingRouting"], true);
        assert_eq!(
            entries[0]["info"]["experimental"]["automode"]["selectedModels"][0],
            "openai/gpt-6-luna"
        );
        let sub_meta = subagent_metadata_with_model(
            "ses_sub",
            "explore",
            "Explore",
            "scan auth",
            "running",
            &ModelRef {
                id: "gpt-6-luna".to_string(),
                provider_id: "openai".to_string(),
                variant: Some("high".to_string()),
            },
            Some("GPT-6 Luna"),
        );
        assert_eq!(sub_meta["modelName"], "GPT-6 Luna");
        assert_eq!(sub_meta["variant"], "high");

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn builds_unified_diffs_and_hashes_media() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(detect_media_mime(b"\x89PNG\r\n\x1a\n1234"), "image/png");
        assert_eq!(detect_media_mime(&[0xFF, 0xD8, 0xFF, 0xE0]), "image/jpeg");

        let added = crate::git::build_unified_file_diff("src/hello.txt", None, Some("one\ntwo\n"))
            .expect("added diff");
        assert_eq!(added.status, "added");
        assert_eq!(added.additions, 2);
        assert_eq!(added.deletions, 0);
        assert!(added.patch.contains("+one\n+two\n"));

        let modified = crate::git::build_unified_file_diff(
            "src/hello.txt",
            Some("one\ntwo\nthree\n"),
            Some("one\nTWO\nthree\nfour\n"),
        )
        .expect("modified diff");
        assert_eq!(modified.status, "modified");
        assert_eq!(modified.additions, 2);
        assert_eq!(modified.deletions, 1);
        assert!(modified.patch.contains("-two\n+TWO\n"));

        let deleted =
            crate::git::build_unified_file_diff("src/old.txt", Some("bye\n"), None).expect("deleted diff");
        assert_eq!(deleted.status, "deleted");
        assert_eq!(deleted.additions, 0);
        assert_eq!(deleted.deletions, 1);
        assert!(deleted.patch.contains("-bye\n"));

        assert!(is_newer_version("0.2.0", "0.1.0"));
        assert!(is_newer_version("v0.2.1", "0.2.0"));
        assert!(is_newer_version("0.2.0", "0.2.0-beta.1"));
        assert!(!is_newer_version("0.1.0", "0.2.0"));
        assert!(!is_newer_version("0.2.0", "0.2.0"));
        let sums = parse_sha256sums(
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  OnethyCode.exe\n\
             # comment\n\
             0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef *web-ui.zip\n",
        );
        assert_eq!(sums.len(), 2);
        assert!(sums.contains_key("onethycode.exe"));
        assert!(sums.contains_key("web-ui.zip"));
    }
}
