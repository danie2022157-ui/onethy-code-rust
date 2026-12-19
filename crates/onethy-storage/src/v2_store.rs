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
            let prefix = format!("{session_id}\0");
            let mut msg_table = txn.open_table(V2_MESSAGES_TABLE)?;
            let keys: Vec<String> = msg_table
                .iter()?
                .filter_map(|e| {
                    let (k, _) = e.ok()?;
                    let s = k.value();
                    s.starts_with(&prefix).then(|| s.to_string())
                })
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
        let prefix = format!("{session_id}\0");
        let txn = self.db.begin_write()?;
        let mut old_key: Option<String> = None;
        {
            let table = txn.open_table(V2_MESSAGES_TABLE)?;
            for entry in table.iter()? {
                let (k, val) = entry?;
                if !k.value().starts_with(&prefix) {
                    continue;
                }
                if let Ok(existing) = serde_json::from_slice::<PublicSessionMessage>(val.value()) {
                    if message_id(&existing) == target_id {
                        old_key = Some(k.value().to_string());
                        break;
                    }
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
        let prefix = format!("{session_id}\0");
        let txn = self.db.begin_read()?;
        let table = txn.open_table(V2_MESSAGES_TABLE)?;
        let mut out = Vec::new();
        for entry in table.iter()? {
            let (k, val) = entry?;
            if !k.value().starts_with(&prefix) {
                continue;
            }
            let msg: PublicSessionMessage = serde_json::from_slice(val.value())
                .map_err(|e| StorageError::Serialization(e.to_string()))?;
            out.push(msg);
        }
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
        let creds = self.list_credentials()?;
        let mut map = HashMap::new();
        for cred in creds {
            if !cred.active {
                continue;
            }
            if let Some(key) = cred
                .value
                .get("key")
                .or_else(|| cred.value.get("token"))
                .or_else(|| cred.value.get("apiKey"))
                .and_then(Value::as_str)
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
        let prefix = format!("{session_id}\0");
        let keys_to_remove: Vec<String> = {
            let txn = self.db.begin_read()?;
            let table = txn.open_table(V2_MESSAGES_TABLE)?;
            let mut found = false;
            let mut out = Vec::new();
            for entry in table.iter()? {
                let (k, val) = entry?;
                if !k.value().starts_with(&prefix) {
                    continue;
                }
                if !found {
                    if let Ok(msg) = serde_json::from_slice::<PublicSessionMessage>(val.value()) {
                        if message_id(&msg) == from_message_id {
                            found = true;
                        }
                    }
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

pub fn new_project_info(directory: &str) -> ProjectInfoV2 {
    let path = Path::new(directory);
    let canonical = path.to_string_lossy().replace('\\', "/");
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(ToString::to_string)
        .filter(|s| !s.is_empty())
        .or_else(|| Some("Workspace".to_string()));
    let vcs = path.join(".git").exists().then(|| "git".to_string());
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

        push_unique(custom_root.to_path_buf());
        if let Some(cfg) = dirs::config_dir() {
            push_unique(cfg.join("omnicode"));
            push_unique(cfg.join("onethycode"));
            push_unique(cfg.join("opencode"));
        }
        if let Some(home) = dirs::home_dir() {
            push_unique(home.join(".claude"));
            push_unique(home.join(".agents"));
            push_unique(home.join(".config").join("opencode"));
        }
        if let Some(ws) = workspace {
            for sub in [".onethy", ".omnicode", ".opencode", ".claude", ".agents"] {
                push_unique(ws.join(sub));
            }
        }
        roots
    }

    pub fn list_agents_v2(custom_root: &Path, workspace: Option<&Path>) -> Vec<AgentInfoV2> {
        let mut map: BTreeMap<String, AgentInfoV2> = BTreeMap::new();
        for builtin in default_v2_agents() {
            map.insert(builtin.id.clone(), builtin);
        }

        for root in Self::discovery_roots(custom_root, workspace) {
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

        map.into_values().collect()
    }

    pub fn list_skills_v2(custom_root: &Path, workspace: Option<&Path>) -> Vec<SkillInfoV2> {
        let mut skills = Vec::new();
        let mut seen = HashSet::new();

        for root in Self::discovery_roots(custom_root, workspace) {
            for folder in ["skill", "skills", "mods", "hooks", "settings"] {
                let dir = root.join(folder);
                if !dir.is_dir() {
                    continue;
                }
                let mut files = Vec::new();
                collect_skill_files(&dir, 6, &mut files);
                for path in files {
                    let file_name = path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or_default();
                    if matches!(
                        file_name,
                        "HOOK_PATTERNS_COMPRESSED.json" | "tsconfig.json" | "marketplace.json"
                    ) {
                        continue;
                    }
                    let Ok(content) = fs::read_to_string(&path) else {
                        continue;
                    };
                    let (id, name, description) = parse_skill_meta(&root, &path, &content);
                    if !seen.insert(id.clone()) {
                        continue;
                    }
                    skills.push(SkillInfoV2 {
                        id,
                        name,
                        description,
                        autoinvoke: Some(true),
                        path: path.display().to_string(),
                        content,
                    });
                }
            }
        }
        skills.sort_by(|a, b| a.name.cmp(&b.name));
        skills
    }

    pub fn list_plugins_v2(custom_root: &Path, workspace: Option<&Path>) -> Vec<PluginInfoV2> {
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
                let Ok(entries) = fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if name.starts_with('.') || !seen.insert(path.display().to_string()) {
                        continue;
                    }
                    plugins.push(PluginInfoV2 {
                        id: Some(name.to_string()),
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
        plugins
    }

    pub fn list_commands_v2(custom_root: &Path, workspace: Option<&Path>) -> Vec<CommandInfoV2> {
        let mut map: BTreeMap<String, CommandInfoV2> = BTreeMap::new();
        for (name, desc) in [
            ("help", "Mostrar atalhos e comandos disponiveis"),
            ("new", "Criar nova sessao"),
            ("compact", "Compactar historico da sessao"),
            ("clear", "Limpar conversa"),
            ("review", "Revisar alteracoes git atuais"),
            ("commit", "Gerar commit convencional"),
            ("browser", "Abrir painel nativo do navegador CDP"),
            ("terminal", "Abrir terminal integrado"),
        ] {
            map.insert(
                name.to_string(),
                CommandInfoV2 {
                    name: name.to_string(),
                    description: Some(desc.to_string()),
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
                    let (meta, _) = parse_frontmatter(&raw);
                    let description = meta
                        .iter()
                        .find(|(k, _)| k == "description")
                        .map(|(_, v)| v.clone());
                    map.insert(
                        name.clone(),
                        CommandInfoV2 { name, description },
                    );
                }
            }
        }
        map.into_values().collect()
    }

    pub fn list_mcp_servers_v2(
        custom_root: &Path,
        workspace: Option<&Path>,
    ) -> Vec<DiscoveredMcpServer> {
        let mut servers: BTreeMap<String, DiscoveredMcpServer> = BTreeMap::new();

        servers.insert(
            "onethy-playwright".to_string(),
            DiscoveredMcpServer {
                info: McpServerV2 {
                    name: "onethy-playwright".to_string(),
                    status: McpStatusV2::Connected,
                    title: Some("Onethy Browser (Native Rust CDP)".to_string()),
                    integration_id: None,
                },
                command: None,
                args: Vec::new(),
                url: None,
                env: BTreeMap::new(),
                enabled: true,
            },
        );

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
                if name == "onethy-playwright" {
                    continue;
                }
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

fn default_v2_agents() -> Vec<AgentInfoV2> {
    vec![
        AgentInfoV2 {
            id: "omni".to_string(),
            name: "Omni".to_string(),
            model: None,
            request: AgentRequestConfig { settings: json!({}) },
            system: Some("You are Omni inside OnethyCode (100% pure Rust).".to_string()),
            description: Some("Agente principal completo para codigo, terminal, navegador e memoria.".to_string()),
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
            system: Some("You are Build inside OnethyCode. Implement code cleanly and run tests.".to_string()),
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
            system: Some("You are Browser inside OnethyCode using native Rust CDP.".to_string()),
            description: Some("Automacao e inspecao do navegador nativo via CDP.".to_string()),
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

fn collect_files_by_ext(dir: &Path, ext: &str, max_depth: usize, out: &mut Vec<PathBuf>) {
    if max_depth == 0 || !dir.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_files_by_ext(&p, ext, max_depth - 1, out);
        } else if p.is_file() && p.extension().and_then(|s| s.to_str()) == Some(ext) {
            out.push(p);
        }
    }
}

fn collect_skill_files(dir: &Path, max_depth: usize, out: &mut Vec<PathBuf>) {
    if max_depth == 0 || !dir.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_skill_files(&p, max_depth - 1, out);
        } else if p.is_file() {
            let ext = p.extension().and_then(|s| s.to_str()).unwrap_or_default();
            if ext == "md" || ext == "json" {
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

        let mcps = WindowsCustomizations::list_mcp_servers_v2(&root, Some(&ws));
        assert!(mcps.iter().any(|m| m.info.name == "onethy-playwright"));
        assert!(mcps.iter().any(|m| m.info.name == "canva"));

        let _ = fs::remove_dir_all(root);
    }
}
