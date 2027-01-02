use crate::{parse_frontmatter, OnethyStore, Result, StorageError};
use chrono::Utc;
use onethy_protocol::v2::{
    AgentInfoV2, AgentRequestConfig, CommandInfoV2, CredentialEntry, McpServerV2, McpStatusV2,
    ModelRef, PermissionRuleV2, PluginFeaturesV2, PluginInfoV2, PluginSourceV2, PluginStateV2,
    ProjectInfoV2, ProjectTimeV2, PublicSessionInfo, PublicSessionMessage, SavedPermissionV2,
    ScheduleInfoV2, SkillInfoV2,
};
use redb::{ReadableTable, TableDefinition};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) const V2_SESSIONS_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("v2_sessions");
pub(crate) const V2_MESSAGES_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("v2_messages");
pub(crate) const V2_PROJECTS_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("v2_projects");
pub(crate) const V2_CREDENTIALS_TABLE: TableDefinition<&str, &[u8]> =
    TableDefinition::new("v2_credentials");
pub(crate) const V2_SAVED_PERMS_TABLE: TableDefinition<&str, &[u8]> =
    TableDefinition::new("v2_saved_permissions");
pub(crate) const V2_SCHEDULES_TABLE: TableDefinition<&str, &[u8]> =
    TableDefinition::new("v2_schedules");
pub(crate) const V2_SESSION_INSTRUCTIONS_TABLE: TableDefinition<&str, &[u8]> =
    TableDefinition::new("v2_session_instructions");

impl OnethyStore {
    pub(crate) fn init_v2_tables(&self) -> Result<()> {
        let txn = self.db.begin_write()?;
        {
            txn.open_table(V2_SESSIONS_TABLE)?;
            txn.open_table(V2_MESSAGES_TABLE)?;
            txn.open_table(V2_PROJECTS_TABLE)?;
            txn.open_table(V2_CREDENTIALS_TABLE)?;
            txn.open_table(V2_SAVED_PERMS_TABLE)?;
            txn.open_table(V2_SCHEDULES_TABLE)?;
            txn.open_table(V2_SESSION_INSTRUCTIONS_TABLE)?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn put_session_v2(&self, session: &PublicSessionInfo) -> Result<()> {
        let encoded =
            serde_json::to_vec(session).map_err(|e| StorageError::Serialization(e.to_string()))?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(V2_SESSIONS_TABLE)?;
            table.insert(session.id.as_str(), encoded.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn get_session_v2(&self, session_id: &str) -> Result<Option<PublicSessionInfo>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(V2_SESSIONS_TABLE)?;
        let Some(val) = table.get(session_id)? else {
            return Ok(None);
        };
        let item = serde_json::from_slice(val.value())
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(Some(item))
    }

    pub fn list_sessions_v2(&self) -> Result<Vec<PublicSessionInfo>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(V2_SESSIONS_TABLE)?;
        let mut items = Vec::new();
        for entry in table.iter()? {
            let (_, val) = entry?;
            let session: PublicSessionInfo = serde_json::from_slice(val.value())
                .map_err(|e| StorageError::Serialization(e.to_string()))?;
            items.push(session);
        }
        items.sort_by_key(|a| std::cmp::Reverse(a.time.updated));
        Ok(items)
    }

    pub fn delete_session_v2(&self, session_id: &str) -> Result<bool> {
        let txn = self.db.begin_write()?;
        let existed = {
            let mut table = txn.open_table(V2_SESSIONS_TABLE)?;
            let found = table.remove(session_id)?.is_some();
            found
        };
        if existed {
            let start = format!("{session_id}\0");
            let end = format!("{session_id}\u{1}");
            let mut msg_table = txn.open_table(V2_MESSAGES_TABLE)?;
            let keys: Vec<String> = msg_table
                .range(start.as_str()..end.as_str())?
                .filter_map(|e| e.ok().map(|(k, _)| k.value().to_string()))
                .collect();
            for key in keys {
                msg_table.remove(key.as_str())?;
            }
        }
        txn.commit()?;
        Ok(existed)
    }

    pub fn append_message_v2(
        &self,
        session_id: &str,
        message: &PublicSessionMessage,
    ) -> Result<()> {
        let (msg_id, created_ms) = match message {
            PublicSessionMessage::User { id, time, .. }
            | PublicSessionMessage::Assistant { id, time, .. }
            | PublicSessionMessage::Idle { id, time, .. }
            | PublicSessionMessage::AgentSwitched { id, time, .. }
            | PublicSessionMessage::ModelSwitched { id, time, .. }
            | PublicSessionMessage::System { id, time, .. }
            | PublicSessionMessage::Synthetic { id, time, .. }
            | PublicSessionMessage::Skill { id, time, .. } => (id.as_str(), time.created),
        };
        let key = format!("{session_id}\0{:020}\0{msg_id}", created_ms.max(0));
        let bytes =
            serde_json::to_vec(message).map_err(|e| StorageError::Serialization(e.to_string()))?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(V2_MESSAGES_TABLE)?;
            table.insert(key.as_str(), bytes.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn upsert_message_v2(
        &self,
        session_id: &str,
        message: &PublicSessionMessage,
    ) -> Result<()> {
        let target_id = message_id(message);
        let start = format!("{session_id}\0");
        let end = format!("{session_id}\u{1}");
        let txn = self.db.begin_write()?;
        let mut old_key: Option<String> = None;
        {
            let table = txn.open_table(V2_MESSAGES_TABLE)?;
            for entry in table.range(start.as_str()..end.as_str())? {
                let (k, _val) = entry?;
                if k.value().rsplit('\0').next() == Some(target_id) {
                    old_key = Some(k.value().to_string());
                    break;
                }
            }
        }
        let key = if let Some(k) = old_key {
            k
        } else {
            format!("{session_id}\0{:020}\0{target_id}", message_created(message).max(0))
        };
        let bytes =
            serde_json::to_vec(message).map_err(|e| StorageError::Serialization(e.to_string()))?;
        {
            let mut table = txn.open_table(V2_MESSAGES_TABLE)?;
            table.insert(key.as_str(), bytes.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn list_messages_v2(&self, session_id: &str) -> Result<Vec<PublicSessionMessage>> {
        // Range por prefixo (chave "{session}\0{created}\0{id}"): custo
        // proporcional à sessão, não ao banco inteiro de mensagens.
        let start = format!("{session_id}\0");
        let end = format!("{session_id}\u{1}");
        let txn = self.db.begin_read()?;
        let table = txn.open_table(V2_MESSAGES_TABLE)?;
        let mut out = Vec::new();
        for entry in table.range(start.as_str()..end.as_str())? {
            let (_k, val) = entry?;
            let msg: PublicSessionMessage = serde_json::from_slice(val.value())
                .map_err(|e| StorageError::Serialization(e.to_string()))?;
            out.push(msg);
        }
        out.sort_by_key(|m| {
            let role_rank: u8 = match m {
                PublicSessionMessage::User { .. }
                | PublicSessionMessage::Synthetic { .. }
                | PublicSessionMessage::Skill { .. } => 0,
                PublicSessionMessage::AgentSwitched { .. }
                | PublicSessionMessage::ModelSwitched { .. }
                | PublicSessionMessage::System { .. } => 1,
                PublicSessionMessage::Assistant { .. } => 2,
                PublicSessionMessage::Idle { .. } => 3,
            };
            (message_created(m), role_rank)
        });
        Ok(out)
    }

    pub fn upsert_project_v2(&self, project: &ProjectInfoV2) -> Result<()> {
        let bytes =
            serde_json::to_vec(project).map_err(|e| StorageError::Serialization(e.to_string()))?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(V2_PROJECTS_TABLE)?;
            table.insert(project.id.as_str(), bytes.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn list_projects_v2(&self) -> Result<Vec<ProjectInfoV2>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(V2_PROJECTS_TABLE)?;
        let mut out = Vec::new();
        for entry in table.iter()? {
            let (_, val) = entry?;
            let project: ProjectInfoV2 = serde_json::from_slice(val.value())
                .map_err(|e| StorageError::Serialization(e.to_string()))?;
            out.push(project);
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.time.updated));
        Ok(out)
    }

    pub fn put_credential(&self, cred: &CredentialEntry) -> Result<()> {
        let bytes =
            serde_json::to_vec(cred).map_err(|e| StorageError::Serialization(e.to_string()))?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(V2_CREDENTIALS_TABLE)?;
            table.insert(cred.id.as_str(), bytes.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn list_credentials(&self) -> Result<Vec<CredentialEntry>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(V2_CREDENTIALS_TABLE)?;
        let mut out = Vec::new();
        for entry in table.iter()? {
            let (_, val) = entry?;
            let item: CredentialEntry = serde_json::from_slice(val.value())
                .map_err(|e| StorageError::Serialization(e.to_string()))?;
            out.push(item);
        }
        Ok(out)
    }

    pub fn delete_credential(&self, id: &str) -> Result<bool> {
        let txn = self.db.begin_write()?;
        let existed = {
            let mut table = txn.open_table(V2_CREDENTIALS_TABLE)?;
            let found = table.remove(id)?.is_some();
            found
        };
        txn.commit()?;
        Ok(existed)
    }

    pub fn active_api_keys_map(&self) -> Result<HashMap<String, String>> {
        let mut creds: Vec<CredentialEntry> = self
            .list_credentials()?
            .into_iter()
            .filter(|c| c.active)
            .collect();
        // Sort ascending by activation/update time so the most recently activated
        // credential deterministically wins if multiple active entries exist.
        creds.sort_by_key(|c| c.time.active.unwrap_or(c.time.updated));
        let mut map = HashMap::new();
        for cred in creds {
            if let Some(key) = cred
                .value
                .get("key")
                .or_else(|| cred.value.get("token"))
                .or_else(|| cred.value.get("apiKey"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|k| !k.is_empty())
            {
                map.insert(cred.integration_id, key.to_string());
            }
        }
        Ok(map)
    }

    pub fn put_saved_permission(&self, perm: &SavedPermissionV2) -> Result<()> {
        let bytes =
            serde_json::to_vec(perm).map_err(|e| StorageError::Serialization(e.to_string()))?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(V2_SAVED_PERMS_TABLE)?;
            table.insert(perm.id.as_str(), bytes.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn list_saved_permissions(&self) -> Result<Vec<SavedPermissionV2>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(V2_SAVED_PERMS_TABLE)?;
        let mut out = Vec::new();
        for entry in table.iter()? {
            let (_, val) = entry?;
            let item: SavedPermissionV2 = serde_json::from_slice(val.value())
                .map_err(|e| StorageError::Serialization(e.to_string()))?;
            out.push(item);
        }
        Ok(out)
    }

    pub fn delete_saved_permission(&self, id: &str) -> Result<bool> {
        let txn = self.db.begin_write()?;
        let existed = {
            let mut table = txn.open_table(V2_SAVED_PERMS_TABLE)?;
            let found = table.remove(id)?.is_some();
            found
        };
        txn.commit()?;
        Ok(existed)
    }

    pub fn put_schedule(&self, schedule: &ScheduleInfoV2) -> Result<()> {
        let bytes =
            serde_json::to_vec(schedule).map_err(|e| StorageError::Serialization(e.to_string()))?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(V2_SCHEDULES_TABLE)?;
            table.insert(schedule.id.as_str(), bytes.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn list_schedules(&self) -> Result<Vec<ScheduleInfoV2>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(V2_SCHEDULES_TABLE)?;
        let mut out = Vec::new();
        for entry in table.iter()? {
            let (_, val) = entry?;
            let item: ScheduleInfoV2 = serde_json::from_slice(val.value())
                .map_err(|e| StorageError::Serialization(e.to_string()))?;
            out.push(item);
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.time.updated));
        Ok(out)
    }

    pub fn delete_schedule(&self, id: &str) -> Result<bool> {
        let txn = self.db.begin_write()?;
        let existed = {
            let mut table = txn.open_table(V2_SCHEDULES_TABLE)?;
            let found = table.remove(id)?.is_some();
            found
        };
        txn.commit()?;
        Ok(existed)
    }

    pub fn put_session_instruction(
        &self,
        session_id: &str,
        key: &str,
        text: &str,
    ) -> Result<()> {
        let compound = format!("{session_id}\0{key}");
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(V2_SESSION_INSTRUCTIONS_TABLE)?;
            table.insert(compound.as_str(), text.as_bytes())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn list_session_instructions(&self, session_id: &str) -> Result<BTreeMap<String, String>> {
        let prefix = format!("{session_id}\0");
        let txn = self.db.begin_read()?;
        let table = txn.open_table(V2_SESSION_INSTRUCTIONS_TABLE)?;
        let mut out = BTreeMap::new();
        for entry in table.iter()? {
            let (k, val) = entry?;
            if let Some(sub) = k.value().strip_prefix(&prefix) {
                out.insert(
                    sub.to_string(),
                    String::from_utf8_lossy(val.value()).to_string(),
                );
            }
        }
        Ok(out)
    }

    pub fn delete_session_instruction(&self, session_id: &str, key: &str) -> Result<bool> {
        let compound = format!("{session_id}\0{key}");
        let txn = self.db.begin_write()?;
        let existed = {
            let mut table = txn.open_table(V2_SESSION_INSTRUCTIONS_TABLE)?;
            let found = table.remove(compound.as_str())?.is_some();
            found
        };
        txn.commit()?;
        Ok(existed)
    }

    pub fn truncate_messages_from_v2(
        &self,
        session_id: &str,
        from_message_id: &str,
    ) -> Result<usize> {
        let start = format!("{session_id}\0");
        let end = format!("{session_id}\u{1}");
        let keys_to_remove: Vec<String> = {
            let txn = self.db.begin_read()?;
            let table = txn.open_table(V2_MESSAGES_TABLE)?;
            let mut found = false;
            let mut out = Vec::new();
            for entry in table.range(start.as_str()..end.as_str())? {
                let (k, _val) = entry?;
                if !found && k.value().rsplit('\0').next() == Some(from_message_id) {
                    found = true;
                }
                if found {
                    out.push(k.value().to_string());
                }
            }
            out
        };
        if keys_to_remove.is_empty() {
            return Ok(0);
        }
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(V2_MESSAGES_TABLE)?;
            for key in &keys_to_remove {
                table.remove(key.as_str())?;
            }
        }
        txn.commit()?;
        Ok(keys_to_remove.len())
    }

    pub fn update_credential_label(&self, id: &str, label: &str) -> Result<bool> {
        let creds = self.list_credentials()?;
        let Some(mut target) = creds.into_iter().find(|c| c.id == id) else {
            return Ok(false);
        };
        target.label = Some(label.to_string());
        target.time.updated = now_ms();
        self.put_credential(&target)?;
        Ok(true)
    }

    pub fn activate_credential(&self, id: &str) -> Result<bool> {
        let creds = self.list_credentials()?;
        let Some(integration_id) = creds
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.integration_id.clone())
        else {
            return Ok(false);
        };
        let now = now_ms();
        for mut cred in creds {
            if cred.integration_id == integration_id {
                cred.active = cred.id == id;
                cred.time.updated = now;
                self.put_credential(&cred)?;
            }
        }
        Ok(true)
    }

    pub fn update_saved_permission(&self, id: &str, patch: &Value) -> Result<bool> {
        let perms = self.list_saved_permissions()?;
        let Some(mut target) = perms.into_iter().find(|p| p.id == id) else {
            return Ok(false);
        };
        if let Some(action) = patch
            .get("action")
            .or_else(|| patch.get("permission"))
            .and_then(Value::as_str)
        {
            target.action = action.to_string();
        }
        if let Some(resource) = patch
            .get("resource")
            .or_else(|| patch.get("pattern"))
            .and_then(Value::as_str)
        {
            target.resource = resource.to_string();
        }
        if let Some(effect) = patch.get("effect").and_then(Value::as_str) {
            target.effect = effect.to_string();
        }
        self.put_saved_permission(&target)?;
        Ok(true)
    }
}

fn message_id(m: &PublicSessionMessage) -> &str {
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

fn message_created(m: &PublicSessionMessage) -> i64 {
    match m {
        PublicSessionMessage::User { time, .. }
        | PublicSessionMessage::Assistant { time, .. }
        | PublicSessionMessage::Idle { time, .. }
        | PublicSessionMessage::AgentSwitched { time, .. }
        | PublicSessionMessage::ModelSwitched { time, .. }
        | PublicSessionMessage::System { time, .. }
        | PublicSessionMessage::Synthetic { time, .. }
        | PublicSessionMessage::Skill { time, .. } => time.created,
    }
}

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

pub fn normalize_project_canonical(directory: &str) -> String {
    let raw = directory.trim().replace('\\', "/");
    if raw.len() <= 1 {
        return raw;
    }
    // Preserve drive roots like "C:/" while stripping trailing slashes on normal directories.
    let bytes = raw.as_bytes();
    if bytes.len() == 3 && bytes[1] == b':' && bytes[2] == b'/' {
        return raw;
    }
    let trimmed = raw.trim_end_matches('/');
    if trimmed.len() == 2 && trimmed.as_bytes().get(1) == Some(&b':') {
        return format!("{trimmed}/");
    }
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn detect_project_vcs(path: &Path) -> Option<String> {
    let mut cur = Some(path);
    while let Some(dir) = cur {
        if dir.join(".git").exists() {
            return Some("git".to_string());
        }
        cur = dir.parent();
    }
    None
}

pub fn new_project_info(directory: &str) -> ProjectInfoV2 {
    let canonical = normalize_project_canonical(directory);
    let path = Path::new(&canonical);
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(ToString::to_string)
        .filter(|s| !s.is_empty())
        .or_else(|| Some("Workspace".to_string()));
    let vcs = detect_project_vcs(path);
    let now = now_ms();
    ProjectInfoV2 {
        id: stable_project_id(&canonical),
        canonical,
        name,
        vcs,
        icon: None,
        commands: None,
        time: ProjectTimeV2 {
            created: now,
            updated: now,
            active: Some(now),
            archived: None,
        },
        sandboxes: Vec::new(),
    }
}

pub fn stable_project_id(canonical: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in canonical.to_lowercase().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("proj_{hash:012x}")
}

#[derive(Debug, Clone)]
pub struct DiscoveredMcpServer {
    pub info: McpServerV2,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub env: BTreeMap<String, String>,
    pub enabled: bool,
}

pub struct WindowsCustomizations;

impl WindowsCustomizations {
    pub fn discovery_roots(custom_root: &Path, workspace: Option<&Path>) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        let mut push_unique = |p: PathBuf| {
            if p.exists() && !roots.iter().any(|r: &PathBuf| r == &p) {
                roots.push(p);
            }
        };

        let home = dirs::home_dir();
        // Workspace and explicit custom roots come first so per-project skills/agents/commands
        // are never starved by caps when global directories (e.g. omnicode) hold hundreds of items.
        if let Some(ws) = workspace {
            let ws_is_home = home
                .as_ref()
                .is_some_and(|h| paths_equivalent(ws, h));
            if !ws_is_home {
                for sub in [".onethy", ".omnicode", ".opencode", ".claude", ".agents"] {
                    push_unique(ws.join(sub));
                }
            }
        }
        push_unique(custom_root.to_path_buf());
        if let Some(cfg) = dirs::config_dir() {
            push_unique(cfg.join("onethycode"));
            push_unique(cfg.join("omnicode"));
            push_unique(cfg.join("opencode"));
        }
        if let Some(ref h) = home {
            push_unique(h.join(".onethy"));
            push_unique(h.join(".claude"));
            push_unique(h.join(".agents"));
            push_unique(h.join(".config").join("opencode"));
        }
        roots
    }

    pub fn list_agents_v2(custom_root: &Path, workspace: Option<&Path>) -> Vec<AgentInfoV2> {
        type AgentsCacheMap = HashMap<String, (std::time::Instant, Vec<AgentInfoV2>)>;
        static AGENTS_CACHE: std::sync::OnceLock<std::sync::RwLock<AgentsCacheMap>> =
            std::sync::OnceLock::new();
        let cache = AGENTS_CACHE.get_or_init(|| std::sync::RwLock::new(HashMap::new()));
        let cache_key = format!(
            "{}|{}",
            custom_root.display(),
            workspace.map(|w| w.display().to_string()).unwrap_or_default()
        );
        if let Ok(guard) = cache.read() {
            if let Some((ts, cached)) = guard.get(&cache_key) {
                if ts.elapsed() < std::time::Duration::from_secs(30) {
                    return cached.clone();
                }
            }
        }
        let mut map: BTreeMap<String, AgentInfoV2> = BTreeMap::new();
        for builtin in default_v2_agents() {
            map.insert(builtin.id.clone(), builtin);
        }

        // Workspace roots come first in discovery_roots; iterate reversed
        // so workspace agents are inserted last and win id conflicts.
        for root in Self::discovery_roots(custom_root, workspace).into_iter().rev() {
            for folder in ["agent", "agents", "mode", "modes"] {
                let dir = root.join(folder);
                if !dir.is_dir() {
                    continue;
                }
                let mut files = Vec::new();
                collect_files_by_ext(&dir, "md", 4, &mut files);
                for file in files {
                    let Ok(raw) = fs::read_to_string(&file) else {
                        continue;
                    };
                    let id = file
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("agent")
                        .to_string();
                    let (meta, body) = parse_frontmatter(&raw);
                    let find = |k: &str| meta.iter().find(|(mk, _)| mk == k).map(|(_, v)| v.clone());
                    let model = find("model").and_then(|m| parse_model_ref(&m));
                    let info = AgentInfoV2 {
                        id: id.clone(),
                        name: find("name").unwrap_or_else(|| id.clone()),
                        model,
                        request: AgentRequestConfig::default(),
                        system: (!body.is_empty()).then_some(body),
                        description: find("description"),
                        mode: find("mode").unwrap_or_else(|| "primary".to_string()),
                        hidden: find("hidden").is_some_and(|v| v == "true"),
                        color: find("color"),
                        steps: find("steps").and_then(|s| s.parse::<u32>().ok()),
                        permissions: Vec::new(),
                    };
                    map.insert(id, info);
                }
            }
        }

        let result: Vec<AgentInfoV2> = map.into_values().collect();
        if let Ok(mut guard) = cache.write() {
            guard.insert(cache_key, (std::time::Instant::now(), result.clone()));
        }
        result
    }

    pub fn list_skills_v2(custom_root: &Path, workspace: Option<&Path>) -> Vec<SkillInfoV2> {
        type SkillsCacheMap = HashMap<String, (std::time::Instant, Vec<SkillInfoV2>)>;
        static SKILLS_CACHE: std::sync::OnceLock<std::sync::RwLock<SkillsCacheMap>> =
            std::sync::OnceLock::new();
        let cache = SKILLS_CACHE.get_or_init(|| std::sync::RwLock::new(HashMap::new()));
        let cache_key = format!(
            "{}|{}",
            custom_root.display(),
            workspace.map(|w| w.display().to_string()).unwrap_or_default()
        );
        if let Ok(guard) = cache.read() {
            if let Some((ts, cached)) = guard.get(&cache_key) {
                if ts.elapsed() < std::time::Duration::from_secs(30) {
                    return cached.clone();
                }
            }
        }

        let mut skills = Vec::new();
        let mut seen = HashSet::new();

        for root in Self::discovery_roots(custom_root, workspace) {
            for folder in ["skill", "skills"] {
                let dir = root.join(folder);
                if !dir.is_dir() {
                    continue;
                }
                let mut files = Vec::new();
                collect_skill_files(&dir, 3, &mut files);
                for path in files {
                    if skills.len() >= 5000 {
                        break;
                    }
                    let Ok(meta) = fs::metadata(&path) else {
                        continue;
                    };
                    if meta.len() > 256 * 1024 {
                        continue;
                    }
                    // Read only the header slice (first 2 KB) for listing metadata so thousands
                    // of skills load in milliseconds instead of serializing 10+ MB of full bodies.
                    let head = read_file_head(&path, 2048);
                    if head.is_empty() {
                        continue;
                    }
                    let (id, name, description) = parse_skill_meta(&root, &path, &head);
                    if !seen.insert(id.clone()) {
                        continue;
                    }
                    skills.push(SkillInfoV2 {
                        id,
                        name,
                        description,
                        autoinvoke: Some(true),
                        path: path.display().to_string(),
                        content: String::new(),
                    });
                }
            }
        }
        skills.sort_by(|a, b| a.name.cmp(&b.name));
        if let Ok(mut guard) = cache.write() {
            guard.insert(cache_key, (std::time::Instant::now(), skills.clone()));
        }
        skills
    }

    pub fn find_skill_v2(
        custom_root: &Path,
        workspace: Option<&Path>,
        query: &str,
    ) -> std::result::Result<SkillInfoV2, Vec<String>> {
        let trimmed = query.trim();
        let norm = |s: &str| -> String {
            s.chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .map(|c| c.to_ascii_lowercase())
                .collect()
        };
        let tail = trimmed
            .rsplit(['/', '\\', ':'])
            .next()
            .unwrap_or(trimmed)
            .trim();

        // Fast direct-path lookup (< 1ms) before scanning thousands of skills.
        if !tail.is_empty() && !tail.contains("..") {
            for root in Self::discovery_roots(custom_root, workspace) {
                for folder in ["skills", "skill"] {
                    let base = root.join(folder);
                    if !base.is_dir() {
                        continue;
                    }
                    let direct_candidates = [
                        base.join(tail).join("SKILL.md"),
                        base.join(tail).join("skill.md"),
                        base.join(format!("{tail}.md")),
                        base.join(trimmed).join("SKILL.md"),
                    ];
                    for cand in direct_candidates {
                        if cand.is_file() {
                            if let Ok(content) = fs::read_to_string(&cand) {
                                let (id, name, description) = parse_skill_meta(&root, &cand, &content);
                                return Ok(SkillInfoV2 {
                                    id,
                                    name,
                                    description,
                                    autoinvoke: Some(true),
                                    path: cand.display().to_string(),
                                    content,
                                });
                            }
                        }
                    }
                }
            }
        }

        let skills = Self::list_skills_v2(custom_root, workspace);
        let q_norm = norm(trimmed);
        let tail_norm = norm(tail);
        let hydrate = |mut s: SkillInfoV2| -> SkillInfoV2 {
            if s.content.is_empty() {
                if let Ok(full) = fs::read_to_string(&s.path) {
                    s.content = full;
                }
            }
            s
        };

        // 1. Exact id/name match
        if let Some(found) = skills.iter().find(|s| {
            s.name.eq_ignore_ascii_case(trimmed)
                || s.id.eq_ignore_ascii_case(trimmed)
                || s.name.eq_ignore_ascii_case(tail)
                || s.id.eq_ignore_ascii_case(tail)
        }) {
            return Ok(hydrate(found.clone()));
        }
        // 2. Normalized slug / folder / suffix match
        if !tail_norm.is_empty() {
            if let Some(found) = skills.iter().find(|s| {
                let s_name = norm(&s.name);
                let s_id = norm(&s.id);
                let s_tail = norm(s.id.rsplit(['/', '\\', ':']).next().unwrap_or(&s.id));
                let folder_norm = Path::new(&s.path)
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|f| f.to_str())
                    .map(norm)
                    .unwrap_or_default();
                s_name == q_norm
                    || s_id == q_norm
                    || s_name == tail_norm
                    || s_tail == tail_norm
                    || folder_norm == tail_norm
            }) {
                return Ok(hydrate(found.clone()));
            }
            // 3. Partial contains fallback when there is a close match
            if let Some(found) = skills.iter().find(|s| {
                norm(&s.name).contains(&tail_norm) || norm(&s.id).contains(&tail_norm)
            }) {
                return Ok(hydrate(found.clone()));
            }
        }

        let suggestions: Vec<String> = skills
            .iter()
            .filter(|s| {
                let low = s.name.to_ascii_lowercase();
                let qlow = tail.to_ascii_lowercase();
                qlow.split(|c: char| !c.is_ascii_alphanumeric())
                    .filter(|t| t.len() >= 3)
                    .any(|t| low.contains(t))
            })
            .take(5)
            .map(|s| s.name.clone())
            .collect();
        Err(suggestions)
    }

    pub fn list_plugins_v2(custom_root: &Path, workspace: Option<&Path>) -> Vec<PluginInfoV2> {
        type PluginsCacheMap = HashMap<String, (std::time::Instant, Vec<PluginInfoV2>)>;
        static PLUGINS_CACHE: std::sync::OnceLock<std::sync::RwLock<PluginsCacheMap>> =
            std::sync::OnceLock::new();
        let cache = PLUGINS_CACHE.get_or_init(|| std::sync::RwLock::new(HashMap::new()));
        let cache_key = format!(
            "{}|{}",
            custom_root.display(),
            workspace.map(|w| w.display().to_string()).unwrap_or_default()
        );
        if let Ok(guard) = cache.read() {
            if let Some((ts, cached)) = guard.get(&cache_key) {
                if ts.elapsed() < std::time::Duration::from_secs(30) {
                    return cached.clone();
                }
            }
        }
        let mut plugins = vec![PluginInfoV2 {
            id: Some("onethy-native-browser".to_string()),
            source: PluginSourceV2::Builtin,
            features: PluginFeaturesV2 {
                server: Some(true),
                tui: Some(true),
                rpc: Some(true),
                gui: Some(true),
            },
            state: PluginStateV2::Active,
        }];
        let mut seen = HashSet::new();

        for root in Self::discovery_roots(custom_root, workspace) {
            for folder in ["plugin", "plugins"] {
                let dir = root.join(folder);
                if !dir.is_dir() {
                    continue;
                }
                let mut files = Vec::new();
                collect_files_multi_ext(&dir, &["json", "js", "mjs", "ts"], 2, &mut files);
                for path in files {
                    let stem = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("plugin");
                    if stem.starts_with('.') || !seen.insert(path.display().to_string()) {
                        continue;
                    }
                    let id = if path.extension().and_then(|s| s.to_str()) == Some("json") {
                        fs::read_to_string(&path)
                            .ok()
                            .and_then(|raw| serde_json::from_str::<Value>(&strip_json_comments(&raw)).ok())
                            .and_then(|v| v.get("id").and_then(Value::as_str).map(ToString::to_string))
                            .unwrap_or_else(|| stem.to_string())
                    } else {
                        stem.to_string()
                    };
                    plugins.push(PluginInfoV2 {
                        id: Some(id),
                        source: PluginSourceV2::Local {
                            path: path.display().to_string(),
                        },
                        features: PluginFeaturesV2 {
                            server: Some(true),
                            tui: None,
                            rpc: None,
                            gui: Some(false),
                        },
                        state: PluginStateV2::Active,
                    });
                }
            }
        }
        let result = plugins;
        if let Ok(mut guard) = cache.write() {
            guard.insert(cache_key, (std::time::Instant::now(), result.clone()));
        }
        result
    }

    pub fn list_hooks_v2(custom_root: &Path, workspace: Option<&Path>) -> Vec<Value> {
        let mut hooks = Vec::new();
        let mut seen = HashSet::new();
        for root in Self::discovery_roots(custom_root, workspace) {
            for folder in ["hook", "hooks"] {
                let dir = root.join(folder);
                if !dir.is_dir() {
                    continue;
                }
                let mut files = Vec::new();
                collect_files_by_ext(&dir, "json", 3, &mut files);
                for path in files {
                    let Ok(raw) = fs::read_to_string(&path) else {
                        continue;
                    };
                    let val = serde_json::from_str::<Value>(&strip_json_comments(&raw)).unwrap_or_else(|_| json!({}));
                    let stem = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("hook")
                        .to_string();
                    let id = val
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or(&stem)
                        .to_string();
                    if !seen.insert(id.clone()) {
                        continue;
                    }
                    let scope = if workspace.is_some_and(|w| path.starts_with(w)) {
                        "workspace"
                    } else {
                        "global"
                    };
                    hooks.push(json!({
                        "id": id,
                        "name": val.get("name").and_then(Value::as_str).unwrap_or(&stem),
                        "event": val.get("event").and_then(Value::as_str).unwrap_or("custom"),
                        "command": val.get("command").and_then(Value::as_str).unwrap_or(""),
                        "description": val.get("description").and_then(Value::as_str).unwrap_or(""),
                        "enabled": val.get("enabled").and_then(Value::as_bool).unwrap_or(false),
                        "implementation": val.get("implementation").and_then(Value::as_str).unwrap_or("custom"),
                        "path": path.display().to_string(),
                        "scope": scope,
                        "raw": raw,
                    }));
                }
            }
        }
        hooks.sort_by(|a, b| {
            a["name"]
                .as_str()
                .unwrap_or("")
                .cmp(b["name"].as_str().unwrap_or(""))
        });
        hooks
    }

    pub fn list_mods_v2(custom_root: &Path, workspace: Option<&Path>) -> Vec<Value> {
        let mut mods = Vec::new();
        let mut seen = HashSet::new();
        for root in Self::discovery_roots(custom_root, workspace) {
            for folder in ["mod", "mods"] {
                let dir = root.join(folder);
                if !dir.is_dir() {
                    continue;
                }
                let mut files = Vec::new();
                collect_files_by_ext(&dir, "json", 3, &mut files);
                for path in files {
                    let Ok(raw) = fs::read_to_string(&path) else {
                        continue;
                    };
                    let val = serde_json::from_str::<Value>(&strip_json_comments(&raw)).unwrap_or_else(|_| json!({}));
                    let stem = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("mod")
                        .to_string();
                    let id = val
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or(&stem)
                        .to_string();
                    if !seen.insert(id.clone()) {
                        continue;
                    }
                    mods.push(json!({
                        "id": id,
                        "name": val.get("name").and_then(Value::as_str).unwrap_or(&stem),
                        "description": val.get("description").and_then(Value::as_str).unwrap_or(""),
                        "enabled": val.get("enabled").and_then(Value::as_bool).unwrap_or(false),
                        "implementation": val.get("implementation").and_then(Value::as_str).unwrap_or("reference-only"),
                        "source": val.get("source").and_then(Value::as_str).unwrap_or(""),
                        "path": path.display().to_string(),
                    }));
                }
            }
        }
        mods.sort_by(|a, b| {
            a["name"]
                .as_str()
                .unwrap_or("")
                .cmp(b["name"].as_str().unwrap_or(""))
        });
        mods
    }

    pub fn list_commands_v2(custom_root: &Path, workspace: Option<&Path>) -> Vec<CommandInfoV2> {
        type CommandsCacheMap = HashMap<String, (std::time::Instant, Vec<CommandInfoV2>)>;
        static COMMANDS_CACHE: std::sync::OnceLock<std::sync::RwLock<CommandsCacheMap>> =
            std::sync::OnceLock::new();
        let cache = COMMANDS_CACHE.get_or_init(|| std::sync::RwLock::new(HashMap::new()));
        let cache_key = format!(
            "{}|{}",
            custom_root.display(),
            workspace.map(|w| w.display().to_string()).unwrap_or_default()
        );
        if let Ok(guard) = cache.read() {
            if let Some((ts, cached)) = guard.get(&cache_key) {
                if ts.elapsed() < std::time::Duration::from_secs(30) {
                    return cached.clone();
                }
            }
        }
        let mut map: BTreeMap<String, CommandInfoV2> = BTreeMap::new();
        for (name, desc, template) in [
            ("help", "Mostrar atalhos e comandos disponiveis", None),
            ("new", "Criar nova sessao", None),
            ("compact", "Compactar historico da sessao", None),
            ("clear", "Limpar conversa", None),
            ("review", "Revisar alteracoes git atuais", None),
            ("commit", "Gerar commit convencional", None),
            ("browser", "Status do navegador nativo embutido (tools browser_*)", None),
            ("terminal", "Abrir terminal integrado", None),
            ("goal", "Objetivo persistente: start <objetivo>, status/list, pause <id>, resume <id>, cancel <id>", None),
            (
                "grill-me",
                "Entrevista rigorosa passo a passo para alinhar plano, requisitos e decisoes antes de implementar",
                Some(GRILL_ME_SYSTEM_DIRECTIVE),
            ),
        ] {
            map.insert(
                name.to_string(),
                CommandInfoV2 {
                    name: name.to_string(),
                    description: Some(desc.to_string()),
                    template: template.map(ToString::to_string),
                },
            );
        }

        for root in Self::discovery_roots(custom_root, workspace) {
            for folder in ["command", "commands"] {
                let dir = root.join(folder);
                if !dir.is_dir() {
                    continue;
                }
                let mut files = Vec::new();
                collect_files_by_ext(&dir, "md", 4, &mut files);
                for file in files {
                    let Ok(raw) = fs::read_to_string(&file) else {
                        continue;
                    };
                    let name = file
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("cmd")
                        .to_string();
                    let (meta, body) = parse_frontmatter(&raw);
                    let description = meta
                        .iter()
                        .find(|(k, _)| k == "description")
                        .map(|(_, v)| v.clone());
                    map.insert(
                        name.clone(),
                        CommandInfoV2 { name, description, template: Some(body.trim().to_string()) },
                    );
                }
            }
        }
        let result: Vec<CommandInfoV2> = map.into_values().collect();
        if let Ok(mut guard) = cache.write() {
            guard.insert(cache_key, (std::time::Instant::now(), result.clone()));
        }
        result
    }

    pub fn list_mcp_servers_v2(
        custom_root: &Path,
        workspace: Option<&Path>,
    ) -> Vec<DiscoveredMcpServer> {
        let mut servers: BTreeMap<String, DiscoveredMcpServer> = BTreeMap::new();

        let mut config_files = Vec::new();
        for root in Self::discovery_roots(custom_root, workspace) {
            for name in ["onethy.json", "onethy.jsonc", "omnicode.json", "omnicode.jsonc", "opencode.json", "opencode.jsonc", "mcp.json", ".mcp.json"] {
                let p = root.join(name);
                if p.is_file() {
                    config_files.push((p, true));
                }
            }
            for sub in ["mcp", "mcps"] {
                let dir = root.join(sub);
                if dir.is_dir() {
                    let mut json_files = Vec::new();
                    collect_files_by_ext(&dir, "json", 4, &mut json_files);
                    for jf in json_files {
                        config_files.push((jf, false));
                    }
                }
            }
        }
        if let Some(ws) = workspace {
            for name in ["onethy.json", "omnicode.json", "opencode.json", ".mcp.json"] {
                let p = ws.join(name);
                if p.is_file() {
                    config_files.push((p, true));
                }
            }
        }

        for (file, default_enabled) in config_files {
            let Ok(raw) = fs::read_to_string(&file) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<Value>(&strip_json_comments(&raw)) else {
                continue;
            };
            let map_obj = val
                .pointer("/mcp/servers")
                .or_else(|| val.get("mcpServers"))
                .or_else(|| val.get("servers"))
                .and_then(Value::as_object);
            let Some(map_obj) = map_obj else {
                continue;
            };
            for (name, cfg) in map_obj {
                let disabled = cfg.get("disabled").and_then(Value::as_bool).unwrap_or(!default_enabled);
                let enabled = cfg.get("enabled").and_then(Value::as_bool).unwrap_or(!disabled);
                let url = cfg.get("url").and_then(Value::as_str).map(ToString::to_string);
                let command = cfg.get("command").and_then(Value::as_str).map(ToString::to_string);
                let args = cfg
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let env = cfg
                    .get("env")
                    .and_then(Value::as_object)
                    .map(|obj| {
                        obj.iter()
                            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                            .collect()
                    })
                    .unwrap_or_default();

                servers.insert(
                    name.clone(),
                    DiscoveredMcpServer {
                        info: McpServerV2 {
                            name: name.clone(),
                            status: if enabled {
                                McpStatusV2::Standby
                            } else {
                                McpStatusV2::Disabled
                            },
                            title: cfg.get("title").and_then(Value::as_str).map(ToString::to_string),
                            integration_id: None,
                        },
                        command,
                        args,
                        url,
                        env,
                        enabled,
                    },
                );
            }
        }

        servers.into_values().collect()
    }
}

pub const GRILL_ME_SYSTEM_DIRECTIVE: &str = "\
## /grill-me — Interactive Design & Plan Interview Mode\n\
The user activated `/grill-me` to stress-test and align on a plan, feature, or architecture before implementation.\n\
Follow these strict rules:\n\
1. **Language**: Conduct the entire interview in the same language as the user's message.\n\
2. **Explore the codebase first**: If a question can be answered by reading existing files, configs, or git state in the workspace, inspect the workspace with read/grep/glob tools FIRST instead of asking the user.\n\
3. **Relentless, structured interview**: Walk down each branch of the design decision tree, resolving upstream dependencies before downstream ones (goals, non-goals, UX/API contract, edge cases, data/state, error handling, trade-offs, verification).\n\
4. **One focused question at a time**: Ask ONE crisp question per turn (or a tight set of directly coupled choices). Whenever concrete choices exist, call the `question` tool with clear options (putting your recommended option first marked `(Recomendado)` / `(Recommended)`), AND always explain your recommended answer briefly.\n\
5. **No premature edits**: Do NOT modify workspace files or run mutating commands while interviewing. Only start implementing after every major branch is resolved AND the user explicitly approves the final plan.\n\
6. **Completion**: When all branches are resolved (or the user asks to wrap up), present a concise **Aligned Plan** (Objective, Scope & Non-Goals, Resolved Decisions, Architecture/Impacted Files, Verification Plan) and ask whether to proceed with implementation.";

fn default_v2_agents() -> Vec<AgentInfoV2> {
    vec![
        AgentInfoV2 {
            id: "omni".to_string(),
            name: "Omni".to_string(),
            model: None,
            request: AgentRequestConfig { settings: json!({}) },
            system: Some(
                "You are Omni, the primary AI engineering assistant inside OnethyCode.\n\
                 Rules:\n\
                 - Reply in the same language as the user's latest message.\n\
                 - For greetings, casual chat, or direct conceptual questions (such as \"ola\", \"oi\", \"o que voce faz?\"), answer directly and concisely in plain text WITHOUT calling any tools and WITHOUT resuming unfinished file edits from earlier turns unless the user explicitly asks to continue.\n\
                 - Only invoke file, patch, terminal, browser, desktop_control, or diagnostic tools when the user's current request requires inspecting, modifying, or executing something.\n\
                 - When performing a multi-step engineering, debugging, browser, or desktop task, keep working autonomously across tool steps until the ENTIRE request is implemented and verified. Never stop midway just to announce what you are going to do next — call the next tool directly and only return a final response once the job is truly finished or you genuinely need user input.\n\
                 - `desktop_control` is natively built into OnethyCode (direct Win32 + Windows UI Automation, zero MCP required) for full Windows desktop control: screenshots (with automatic vision), mouse/drag/scroll, Unicode typing & hotkeys, windows/apps management, UIA `@eN` snapshots, clipboard, and atomic batch actions.\n\
                 - Do not use emojis unless explicitly requested by the user."
                    .to_string(),
            ),
            description: Some("Agente principal completo para codigo, terminal, navegador, controle desktop e memoria.".to_string()),
            mode: "primary".to_string(),
            hidden: false,
            color: Some("#22c55e".to_string()),
            steps: None,
            permissions: Vec::new(),
        },
        AgentInfoV2 {
            id: "build".to_string(),
            name: "Build".to_string(),
            model: None,
            request: AgentRequestConfig { settings: json!({}) },
            system: Some(
                "You are Build inside OnethyCode. Implement requested changes end-to-end and verify them autonomously across tool steps without stopping prematurely to announce next steps. Only return your final response once the work is complete or user input is needed. For simple greetings or direct questions that do not require workspace inspection, reply directly without calling tools. Do not use emojis unless requested."
                    .to_string(),
            ),
            description: Some("Agente padrao de construcao e implementacao de codigo.".to_string()),
            mode: "primary".to_string(),
            hidden: false,
            color: Some("#3b82f6".to_string()),
            steps: None,
            permissions: Vec::new(),
        },
        AgentInfoV2 {
            id: "plan".to_string(),
            name: "Plan".to_string(),
            model: None,
            request: AgentRequestConfig { settings: json!({}) },
            system: Some("You are Plan inside OnethyCode. Analyze architecture and create plans without unintended edits.".to_string()),
            description: Some("Planejamento e arquitetura passo a passo antes de editar.".to_string()),
            mode: "primary".to_string(),
            hidden: false,
            color: Some("#f59e0b".to_string()),
            steps: None,
            permissions: vec![PermissionRuleV2 {
                action: "edit".to_string(),
                resource: "*".to_string(),
                effect: "ask".to_string(),
            }],
        },
        AgentInfoV2 {
            id: "coder".to_string(),
            name: "Coder".to_string(),
            model: None,
            request: AgentRequestConfig { settings: json!({}) },
            system: Some("You are Coder inside OnethyCode.".to_string()),
            description: Some("Implementacao rapida e refatoracao limpa em Rust/TS.".to_string()),
            mode: "all".to_string(),
            hidden: false,
            color: None,
            steps: None,
            permissions: Vec::new(),
        },
        AgentInfoV2 {
            id: "browser".to_string(),
            name: "Browser".to_string(),
            model: None,
            request: AgentRequestConfig { settings: json!({}) },
            system: Some("You are Browser inside OnethyCode using the native `browser` super-tool (with `action`: open, navigate, snapshot, click, fill, screenshot, wait, console, network, etc.).".to_string()),
            description: Some("Automacao e inspecao do navegador nativo embutido.".to_string()),
            mode: "all".to_string(),
            hidden: false,
            color: None,
            steps: None,
            permissions: Vec::new(),
        },
        AgentInfoV2 {
            id: "reviewer".to_string(),
            name: "Reviewer".to_string(),
            model: None,
            request: AgentRequestConfig { settings: json!({}) },
            system: Some("You are Reviewer inside OnethyCode.".to_string()),
            description: Some("Revisao rigorosa de bugs, seguranca e regressao.".to_string()),
            mode: "subagent".to_string(),
            hidden: false,
            color: None,
            steps: None,
            permissions: Vec::new(),
        },
        AgentInfoV2 {
            id: "explore".to_string(),
            name: "Explore".to_string(),
            model: None,
            request: AgentRequestConfig { settings: json!({}) },
            system: Some("You are Explore inside OnethyCode. Quickly map repositories.".to_string()),
            description: Some("Exploracao rapida de arquivos e simbolos.".to_string()),
            mode: "subagent".to_string(),
            hidden: false,
            color: None,
            steps: None,
            permissions: Vec::new(),
        },
    ]
}

fn parse_model_ref(raw: &str) -> Option<ModelRef> {
    let trimmed = raw.trim();
    if let Some((provider, model)) = trimmed.split_once('/') {
        return Some(ModelRef {
            id: model.to_string(),
            provider_id: provider.to_string(),
            variant: None,
        });
    }
    None
}

fn paths_equivalent(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let norm = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    };
    norm(a) == norm(b)
}

fn is_ignored_customization_dir(name: &str) -> bool {
    name.starts_with('.')
        || matches!(
            name,
            "node_modules"
                | "target"
                | "dist"
                | "build"
                | "AppData"
                | "__pycache__"
                | "references"
                | "examples"
                | "scripts"
                | "assets"
                | "resources"
        )
}

fn collect_files_by_ext(dir: &Path, ext: &str, max_depth: usize, out: &mut Vec<PathBuf>) {
    if max_depth == 0 || !dir.is_dir() || out.len() >= 200 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= 200 {
            break;
        }
        let p = entry.path();
        if p.is_dir() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !is_ignored_customization_dir(&name) {
                collect_files_by_ext(&p, ext, max_depth - 1, out);
            }
        } else if p.is_file()
            && p.extension().and_then(|s| s.to_str()) == Some(ext)
            && entry.metadata().is_ok_and(|m| m.len() <= 256 * 1024)
        {
            out.push(p);
        }
    }
}

fn collect_files_multi_ext(
    dir: &Path,
    exts: &[&str],
    max_depth: usize,
    out: &mut Vec<PathBuf>,
) {
    if max_depth == 0 || !dir.is_dir() || out.len() >= 200 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= 200 {
            break;
        }
        let p = entry.path();
        if p.is_dir() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !is_ignored_customization_dir(&name) {
                collect_files_multi_ext(&p, exts, max_depth - 1, out);
            }
        } else if p.is_file()
            && p.extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| exts.iter().any(|x| x.eq_ignore_ascii_case(e)))
            && entry.metadata().is_ok_and(|m| m.len() <= 256 * 1024)
        {
            out.push(p);
        }
    }
}

fn read_file_head(path: &Path, max_bytes: usize) -> String {
    use std::io::Read;
    let Ok(mut file) = fs::File::open(path) else {
        return String::new();
    };
    let mut buf = vec![0u8; max_bytes];
    let n = file.read(&mut buf).unwrap_or(0);
    buf.truncate(n);
    String::from_utf8_lossy(&buf).to_string()
}

fn collect_skill_files(dir: &Path, max_depth: usize, out: &mut Vec<PathBuf>) {
    if max_depth == 0 || !dir.is_dir() || out.len() >= 1000 {
        return;
    }
    let skill_md = dir.join("SKILL.md");
    if skill_md.is_file() {
        out.push(skill_md);
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= 1000 {
            break;
        }
        let p = entry.path();
        if p.is_dir() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !is_ignored_customization_dir(&name) {
                let child_skill = p.join("SKILL.md");
                if child_skill.is_file() {
                    out.push(child_skill);
                } else {
                    collect_skill_files(&p, max_depth - 1, out);
                }
            }
        } else if p.is_file() {
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or_default();
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
            if ext == "md" && !stem.eq_ignore_ascii_case("readme") {
                out.push(p);
            }
        }
    }
}

fn parse_skill_meta(root: &Path, path: &Path, content: &str) -> (String, String, Option<String>) {
    let rel = path.strip_prefix(root).unwrap_or(path);
    let slug = rel
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches("/SKILL.md")
        .trim_end_matches(".md")
        .trim_end_matches(".json")
        .replace('/', ":");

    if path.extension().and_then(|s| s.to_str()) == Some("json") {
        if let Ok(val) = serde_json::from_str::<Value>(content) {
            let name = val
                .get("name")
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .unwrap_or_else(|| slug.clone());
            let desc = val
                .get("description")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            return (slug, name, desc);
        }
    }

    let (meta, _) = parse_frontmatter(content);
    let name = meta
        .iter()
        .find(|(k, _)| k == "name")
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| {
            path.parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .unwrap_or(&slug)
                .to_string()
        });
    let desc = meta
        .iter()
        .find(|(k, _)| k == "description")
        .map(|(_, v)| v.clone());
    (slug, name, desc)
}

fn strip_json_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            continue;
        }
        if c == '/' && chars.peek() == Some(&'/') {
            for next in chars.by_ref() {
                if next == '\n' {
                    out.push('\n');
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_customizations_discovers_agents_skills_plugins_and_mcp() {
        let root = std::env::temp_dir().join(format!("onethy-win-cust-{}", uuid::Uuid::new_v4()));
        let ws = root.join("ws");
        fs::create_dir_all(root.join("agents")).unwrap();
        fs::create_dir_all(root.join("plugins")).unwrap();
        fs::create_dir_all(ws.join(".onethy").join("skills").join("demo")).unwrap();

        fs::write(
            root.join("agents").join("architect.md"),
            "---\nname: Architect\ndescription: Designs systems\nmode: primary\n---\nPlan carefully.",
        )
        .unwrap();
        fs::write(root.join("plugins").join("custom.js"), "// plugin").unwrap();
        fs::write(
            ws.join(".onethy").join("skills").join("demo").join("SKILL.md"),
            "---\nname: demo-skill\ndescription: Demo\n---\nDo demo.",
        )
        .unwrap();
        fs::write(
            ws.join("onethy.json"),
            r#"{"mcp":{"servers":{"canva":{"type":"remote","url":"https://mcp.canva.com/mcp"}}}}"#,
        )
        .unwrap();

        let agents = WindowsCustomizations::list_agents_v2(&root, Some(&ws));
        assert!(agents.iter().any(|a| a.id == "omni"));
        assert!(agents.iter().any(|a| a.id == "architect"));

        let skills = WindowsCustomizations::list_skills_v2(&root, Some(&ws));
        assert!(skills.iter().any(|s| s.name == "demo-skill"));

        let plugins = WindowsCustomizations::list_plugins_v2(&root, Some(&ws));
        assert!(plugins.iter().any(|p| p.id.as_deref() == Some("custom")));

        let commands = WindowsCustomizations::list_commands_v2(&root, Some(&ws));
        assert!(commands.iter().any(|command| command.name == "goal"));

        let mcps = WindowsCustomizations::list_mcp_servers_v2(&root, Some(&ws));
        assert!(mcps.iter().any(|m| m.info.name == "canva"));

        let _ = fs::remove_dir_all(root);
    }
}
