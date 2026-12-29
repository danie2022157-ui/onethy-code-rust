pub mod legacy_import;
pub mod v2_store;

use chrono::{DateTime, Utc};
use onethy_protocol::{
    AgentProfile, CreateAgentRequest, EffortLevel, InstructionDoc, MemoryDocument, MemorySummary,
    Message, OnethyConfig, Session, SkillSummary,
};
use redb::{Database, ReadableTable, TableDefinition};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

const SESSIONS_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("sessions");
const MESSAGES_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("messages");
const SETTINGS_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("settings");

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("database error: {0}")]
    Database(String),
    #[error("serialization error: {0}")]
    Serialization(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid identifier: {0}")]
    InvalidMemoryName(String),
    #[error("session not found: {0}")]
    SessionNotFound(String),
}

impl From<redb::Error> for StorageError {
    fn from(value: redb::Error) -> Self {
        Self::Database(value.to_string())
    }
}

impl From<redb::DatabaseError> for StorageError {
    fn from(value: redb::DatabaseError) -> Self {
        Self::Database(value.to_string())
    }
}

impl From<redb::TransactionError> for StorageError {
    fn from(value: redb::TransactionError) -> Self {
        Self::Database(value.to_string())
    }
}

impl From<redb::TableError> for StorageError {
    fn from(value: redb::TableError) -> Self {
        Self::Database(value.to_string())
    }
}

impl From<redb::StorageError> for StorageError {
    fn from(value: redb::StorageError) -> Self {
        Self::Database(value.to_string())
    }
}

impl From<redb::CommitError> for StorageError {
    fn from(value: redb::CommitError) -> Self {
        Self::Database(value.to_string())
    }
}

pub type Result<T> = std::result::Result<T, StorageError>;

pub fn default_data_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("ONETHY_DATA_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("onethycode")
}

pub fn default_config_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("ONETHY_CONFIG_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("onethycode")
}

pub struct OnethyStore {
    pub(crate) db: Database,
    path: PathBuf,
}

impl OnethyStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let db = open_redb_with_retry(&path)?;
        let txn = db.begin_write()?;
        {
            txn.open_table(SESSIONS_TABLE)?;
            txn.open_table(MESSAGES_TABLE)?;
            txn.open_table(SETTINGS_TABLE)?;
        }
        txn.commit()?;
        let store = Self { db, path };
        store.init_v2_tables()?;
        Ok(store)
    }

    pub fn open_default() -> Result<Self> {
        Self::open(default_data_dir().join("onethy.redb"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn open_redb_with_retry(path: &Path) -> std::result::Result<Database, redb::DatabaseError> {
    let mut attempt = 0u32;
    loop {
        match Database::create(path) {
            Ok(db) => return Ok(db),
            Err(redb::DatabaseError::DatabaseAlreadyOpen) if attempt < 24 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(125));
            }
            Err(err) => return Err(err),
        }
    }
}

impl OnethyStore {

    pub fn create_session(&self, session: &Session) -> Result<()> {
        let encoded = serde_json::to_vec(session).map_err(|e| StorageError::Serialization(e.to_string()))?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(SESSIONS_TABLE)?;
            table.insert(session.id.as_str(), encoded.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn get_session(&self, session_id: &str) -> Result<Option<Session>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(SESSIONS_TABLE)?;
        let Some(value) = table.get(session_id)? else {
            return Ok(None);
        };
        let session = serde_json::from_slice(value.value())
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(Some(session))
    }

    pub fn list_sessions(&self) -> Result<Vec<Session>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(SESSIONS_TABLE)?;
        let mut sessions = Vec::new();
        for item in table.iter()? {
            let (_, value) = item?;
            let session: Session = serde_json::from_slice(value.value())
                .map_err(|e| StorageError::Serialization(e.to_string()))?;
            sessions.push(session);
        }
        sessions.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
        Ok(sessions)
    }

    pub fn update_session_title(&self, session_id: &str, title: String) -> Result<Session> {
        let mut session = self
            .get_session(session_id)?
            .ok_or_else(|| StorageError::SessionNotFound(session_id.to_string()))?;
        session.title = title;
        session.updated_at = Utc::now();
        self.create_session(&session)?;
        Ok(session)
    }

    pub fn delete_session(&self, session_id: &str) -> Result<bool> {
        let txn = self.db.begin_write()?;
        let existed = {
            let mut table = txn.open_table(SESSIONS_TABLE)?;
            let removed = table.remove(session_id)?.is_some();
            removed
        };
        if existed {
            let prefix = format!("{session_id}\0");
            let mut msg_table = txn.open_table(MESSAGES_TABLE)?;
            let keys: Vec<String> = msg_table
                .iter()?
                .filter_map(|entry| {
                    let (key, _) = entry.ok()?;
                    let key_str = key.value();
                    key_str.starts_with(&prefix).then(|| key_str.to_string())
                })
                .collect();
            for key in keys {
                msg_table.remove(key.as_str())?;
            }
        }
        txn.commit()?;
        Ok(existed)
    }

    pub fn append_message(&self, message: &Message) -> Result<()> {
        let mut session = self
            .get_session(&message.session_id)?
            .ok_or_else(|| StorageError::SessionNotFound(message.session_id.clone()))?;
        session.updated_at = Utc::now();

        let seq_key = format!(
            "{}\0{:020}\0{}",
            message.session_id,
            message.created_at.timestamp_nanos_opt().unwrap_or(0),
            message.id
        );
        let msg_bytes = serde_json::to_vec(message).map_err(|e| StorageError::Serialization(e.to_string()))?;
        let sess_bytes = serde_json::to_vec(&session).map_err(|e| StorageError::Serialization(e.to_string()))?;

        let txn = self.db.begin_write()?;
        {
            let mut msg_table = txn.open_table(MESSAGES_TABLE)?;
            msg_table.insert(seq_key.as_str(), msg_bytes.as_slice())?;
            let mut sess_table = txn.open_table(SESSIONS_TABLE)?;
            sess_table.insert(session.id.as_str(), sess_bytes.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn list_messages(&self, session_id: &str) -> Result<Vec<Message>> {
        let prefix = format!("{session_id}\0");
        let txn = self.db.begin_read()?;
        let table = txn.open_table(MESSAGES_TABLE)?;
        let mut messages = Vec::new();
        for entry in table.iter()? {
            let (key, value) = entry?;
            if !key.value().starts_with(&prefix) {
                continue;
            }
            let message: Message = serde_json::from_slice(value.value())
                .map_err(|e| StorageError::Serialization(e.to_string()))?;
            messages.push(message);
        }
        Ok(messages)
    }

    pub fn put_setting(&self, key: &str, value: &str) -> Result<()> {
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(SETTINGS_TABLE)?;
            table.insert(key, value.as_bytes())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(SETTINGS_TABLE)?;
        let Some(value) = table.get(key)? else {
            return Ok(None);
        };
        let text = String::from_utf8(value.value().to_vec())
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(Some(text))
    }
}

pub struct GlobalMemoryBank {
    dir: PathBuf,
}

impl GlobalMemoryBank {
    pub fn new(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    pub fn open_default() -> Result<Self> {
        Self::new(default_config_dir().join("memory"))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn resolve_name(&self, name: &str) -> Result<(String, PathBuf)> {
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed.contains("..")
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.contains('\0')
        {
            return Err(StorageError::InvalidMemoryName(name.to_string()));
        }
        let normalized = if trimmed.ends_with(".md") {
            trimmed.to_string()
        } else {
            format!("{trimmed}.md")
        };
        Ok((normalized.clone(), self.dir.join(normalized)))
    }

    pub fn list(&self) -> Result<Vec<MemorySummary>> {
        if !self.dir.exists() {
            return Ok(Vec::new());
        }
        let mut docs = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            if !meta.is_file() {
                continue;
            }
            let file_name = entry.file_name().to_string_lossy().to_string();
            if !file_name.ends_with(".md") {
                continue;
            }
            let modified: DateTime<Utc> = meta
                .modified()
                .map(DateTime::<Utc>::from)
                .unwrap_or_else(|_| Utc::now());
            docs.push(MemorySummary {
                name: file_name,
                size_bytes: meta.len(),
                updated_at: modified,
            });
        }
        docs.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(docs)
    }

    pub fn read(&self, name: &str) -> Result<Option<MemoryDocument>> {
        let (normalized, path) = self.resolve_name(name)?;
        if !path.exists() {
            return Ok(None);
        }
        let content = fs::read_to_string(&path)?;
        let modified: DateTime<Utc> = fs::metadata(&path)?
            .modified()
            .map(DateTime::<Utc>::from)
            .unwrap_or_else(|_| Utc::now());
        Ok(Some(MemoryDocument {
            name: normalized,
            content,
            updated_at: modified,
        }))
    }

    pub fn write(&self, name: &str, content: &str) -> Result<MemoryDocument> {
        let (normalized, path) = self.resolve_name(name)?;
        fs::create_dir_all(&self.dir)?;
        let temp = self.dir.join(format!(".{normalized}.{}.tmp", uuid::Uuid::new_v4()));
        fs::write(&temp, content)?;
        fs::rename(&temp, &path)?;
        Ok(MemoryDocument {
            name: normalized,
            content: content.to_string(),
            updated_at: Utc::now(),
        })
    }

    pub fn delete(&self, name: &str) -> Result<bool> {
        let (_, path) = self.resolve_name(name)?;
        if !path.exists() {
            return Ok(false);
        }
        fs::remove_file(path)?;
        Ok(true)
    }
}

pub struct ConfigStore {
    path: PathBuf,
}

impl ConfigStore {
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }

    pub fn open_default() -> Self {
        Self::new(default_config_dir().join("config.toml"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load_or_default(&self) -> Result<OnethyConfig> {
        if !self.path.exists() {
            return Ok(OnethyConfig::default());
        }
        let raw = fs::read_to_string(&self.path)?;
        let config: OnethyConfig = toml::from_str(&raw)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(config)
    }

    pub fn save(&self, config: &OnethyConfig) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let rendered = toml::to_string_pretty(config)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        let temp = self.path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        fs::write(&temp, rendered)?;
        fs::rename(&temp, &self.path)?;
        Ok(())
    }
}

pub struct CustomizationsStore {
    root: PathBuf,
}

impl CustomizationsStore {
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn new(root: impl AsRef<Path>) -> Self {
        Self {
            root: root.as_ref().to_path_buf(),
        }
    }

    pub fn open_default() -> Self {
        Self::new(default_config_dir())
    }

    pub fn builtin_agents() -> Vec<AgentProfile> {
        vec![
            AgentProfile {
                id: "omni".to_string(),
                name: "Omni".to_string(),
                description: "Agente principal completo para codigo, terminal, navegador e memoria.".to_string(),
                system_prompt: "You are Omni inside OnethyCode. Inspect files accurately, execute changes carefully, and verify outputs with tests.".to_string(),
                default_model: None,
                effort: EffortLevel::Medium,
                builtin: true,
                allowed_tools: None,
            },
            AgentProfile {
                id: "planner".to_string(),
                name: "Planner".to_string(),
                description: "Especialista em arquitetura, diagnostico e planos passo a passo antes de editar.".to_string(),
                system_prompt: "You are Planner inside OnethyCode. Inspect the codebase thoroughly and design crisp, ordered implementation plans without modifying files unless requested.".to_string(),
                default_model: None,
                effort: EffortLevel::High,
                builtin: true,
                allowed_tools: Some(vec![
                    "read_file".to_string(),
                    "list_dir".to_string(),
                    "glob".to_string(),
                    "grep".to_string(),
                    "git_status".to_string(),
                    "git_diff".to_string(),
                    "memory_list".to_string(),
                    "memory_read".to_string(),
                ]),
            },
            AgentProfile {
                id: "coder".to_string(),
                name: "Coder".to_string(),
                description: "Focado em implementacao rapida, refatoracao limpa e execucao de testes.".to_string(),
                system_prompt: "You are Coder inside OnethyCode. Write clean, idiomatic code and validate every change with tests.".to_string(),
                default_model: None,
                effort: EffortLevel::High,
                builtin: true,
                allowed_tools: None,
            },
            AgentProfile {
                id: "browser".to_string(),
                name: "Browser".to_string(),
                description: "Automacao e inspecao do navegador nativo via CDP sem Electron.".to_string(),
                system_prompt: "You are Browser inside OnethyCode. Operate the native CDP browser tools (`browser_navigate`, `browser_tabs`, `browser_snapshot`, `browser_click`, `browser_type`, `browser_screenshot`) accurately and verify page state after actions.".to_string(),
                default_model: None,
                effort: EffortLevel::Medium,
                builtin: true,
                allowed_tools: Some(vec![
                    "browser_navigate".to_string(),
                    "browser_tabs".to_string(),
                    "browser_snapshot".to_string(),
                    "browser_click".to_string(),
                    "browser_type".to_string(),
                    "browser_screenshot".to_string(),
                    "read_file".to_string(),
                    "write_file".to_string(),
                ]),
            },
            AgentProfile {
                id: "reviewer".to_string(),
                name: "Reviewer".to_string(),
                description: "Revisao rigorosa de bugs, seguranca e regressao em diffs e arquivos.".to_string(),
                system_prompt: "You are Reviewer inside OnethyCode. Audit code and git diffs for correctness, security, and maintainability.".to_string(),
                default_model: None,
                effort: EffortLevel::High,
                builtin: true,
                allowed_tools: Some(vec![
                    "read_file".to_string(),
                    "list_dir".to_string(),
                    "glob".to_string(),
                    "grep".to_string(),
                    "git_status".to_string(),
                    "git_diff".to_string(),
                ]),
            },
        ]
    }

    pub fn list_agents(&self) -> Result<Vec<AgentProfile>> {
        let mut agents = Self::builtin_agents();
        let dir = self.root.join("agents");
        if !dir.exists() {
            return Ok(agents);
        }

        let mut custom = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file() || path.extension().and_then(|s| s.to_str()) != Some("md") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let raw = fs::read_to_string(&path)?;
            custom.push(parse_agent_markdown(stem, &raw));
        }
        custom.sort_by(|a, b| a.id.cmp(&b.id));
        for agent in custom {
            if let Some(existing) = agents.iter_mut().find(|a| a.id == agent.id) {
                *existing = agent;
            } else {
                agents.push(agent);
            }
        }
        Ok(agents)
    }

    pub fn save_agent(&self, req: &CreateAgentRequest) -> Result<AgentProfile> {
        let id = req.id.trim().to_string();
        if id.is_empty()
            || !id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
        {
            return Err(StorageError::InvalidMemoryName(req.id.clone()));
        }
        let dir = self.root.join("agents");
        fs::create_dir_all(&dir)?;
        let effort = req.effort.unwrap_or(EffortLevel::Medium);
        let model_line = req
            .default_model
            .as_deref()
            .filter(|m| !m.trim().is_empty())
            .map(|m| format!("model: {}\n", m.trim()))
            .unwrap_or_default();
        let doc = format!(
            "---\nname: {}\ndescription: {}\n{model_line}effort: {}\n---\n{}\n",
            req.name.trim(),
            req.description.trim(),
            effort_str(effort),
            req.system_prompt.trim()
        );
        let target = dir.join(format!("{id}.md"));
        fs::write(target, doc)?;
        Ok(AgentProfile {
            id,
            name: req.name.trim().to_string(),
            description: req.description.trim().to_string(),
            system_prompt: req.system_prompt.trim().to_string(),
            default_model: req.default_model.clone(),
            effort,
            builtin: false,
            allowed_tools: req.allowed_tools.clone(),
        })
    }

    pub fn delete_agent(&self, id: &str) -> Result<bool> {
        if id.is_empty() || !id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') {
            return Err(StorageError::InvalidMemoryName(id.to_string()));
        }
        let target = self.root.join("agents").join(format!("{id}.md"));
        if !target.exists() {
            return Ok(false);
        }
        fs::remove_file(target)?;
        Ok(true)
    }

    pub fn list_skills(&self, workspace_dir: Option<&Path>) -> Result<Vec<SkillSummary>> {
        let mut results = Vec::new();
        collect_skills_from(&self.root.join("skills"), "global", &mut results)?;
        if let Some(ws) = workspace_dir {
            collect_skills_from(&ws.join(".onethy").join("skills"), "workspace", &mut results)?;
        }
        results.sort_by(|a, b| a.name.cmp(&b.name).then(a.source.cmp(&b.source)));
        Ok(results)
    }

    pub fn list_instructions(&self, workspace_dir: Option<&Path>) -> Result<Vec<InstructionDoc>> {
        let mut docs = Vec::new();
        let global_dir = self.root.join("instructions");
        if global_dir.exists() {
            for entry in fs::read_dir(&global_dir)? {
                let entry = entry?;
                let path = entry.path();
                if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("md") {
                    docs.push(InstructionDoc {
                        name: entry.file_name().to_string_lossy().to_string(),
                        path: path.display().to_string(),
                        content: fs::read_to_string(&path)?,
                        scope: "global".to_string(),
                    });
                }
            }
        }
        if let Some(ws) = workspace_dir {
            for candidate in ["ONETHY.md", "AGENTS.md"] {
                let path = ws.join(candidate);
                if path.is_file() {
                    docs.push(InstructionDoc {
                        name: candidate.to_string(),
                        path: path.display().to_string(),
                        content: fs::read_to_string(&path)?,
                        scope: "workspace".to_string(),
                    });
                }
            }
        }
        docs.sort_by(|a, b| a.scope.cmp(&b.scope).then(a.name.cmp(&b.name)));
        Ok(docs)
    }
}

fn effort_str(effort: EffortLevel) -> &'static str {
    match effort {
        EffortLevel::Low => "low",
        EffortLevel::Medium => "medium",
        EffortLevel::High => "high",
        EffortLevel::Max => "max",
    }
}

fn parse_frontmatter(raw: &str) -> (Vec<(String, String)>, String) {
    let normalized = raw.replace("\r\n", "\n");
    let Some(rest) = normalized.strip_prefix("---\n") else {
        return (Vec::new(), normalized);
    };
    let Some(end) = rest.find("\n---\n") else {
        return (Vec::new(), normalized);
    };
    let fm = &rest[..end];
    let body = rest[end + 5..].trim().to_string();
    let pairs = fm
        .lines()
        .filter_map(|line| {
            let (k, v) = line.split_once(':')?;
            Some((k.trim().to_lowercase(), v.trim().trim_matches('"').to_string()))
        })
        .collect();
    (pairs, body)
}

fn parse_agent_markdown(id: &str, raw: &str) -> AgentProfile {
    let (meta, body) = parse_frontmatter(raw);
    let find = |key: &str| meta.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    let effort = match find("effort").as_deref() {
        Some("low") => EffortLevel::Low,
        Some("high") => EffortLevel::High,
        Some("max") => EffortLevel::Max,
        _ => EffortLevel::Medium,
    };
    AgentProfile {
        id: id.to_string(),
        name: find("name").unwrap_or_else(|| id.to_string()),
        description: find("description").unwrap_or_else(|| "Custom markdown agent".to_string()),
        system_prompt: body,
        default_model: find("model"),
        effort,
        builtin: false,
        allowed_tools: None,
    }
}

fn collect_skills_from(dir: &Path, source: &str, out: &mut Vec<SkillSummary>) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let skill_file = path.join("SKILL.md");
        if !skill_file.is_file() {
            continue;
        }
        let raw = fs::read_to_string(&skill_file)?;
        let (meta, _) = parse_frontmatter(&raw);
        let dir_name = entry.file_name().to_string_lossy().to_string();
        let name = meta
            .iter()
            .find(|(k, _)| k == "name")
            .map(|(_, v)| v.clone())
            .unwrap_or(dir_name);
        let description = meta
            .iter()
            .find(|(k, _)| k == "description")
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        out.push(SkillSummary {
            name,
            description,
            path: skill_file.display().to_string(),
            source: source.to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use onethy_protocol::{ContentPart, MessageRole, PermissionMode};

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("onethy-storage-{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("create temp root");
        dir
    }

    #[test]
    fn redb_persists_sessions_and_messages_across_reopen() {
        let root = temp_root("redb");
        let db_path = root.join("test.redb");
        let now = Utc::now();
        let session = Session {
            id: "ses_1".to_string(),
            title: "Rust Migration".to_string(),
            directory: root.to_string_lossy().to_string(),
            provider_id: "openai".to_string(),
            model: "gpt-4.1-mini".to_string(),
            permission_mode: PermissionMode::Autopilot,
            agent_id: Some("omni".to_string()),
            effort: Some(EffortLevel::Medium),
            created_at: now,
            updated_at: now,
        };

        {
            let store = OnethyStore::open(&db_path).expect("open store");
            store.create_session(&session).expect("create session");
            let msg = Message {
                id: "msg_1".to_string(),
                session_id: session.id.clone(),
                role: MessageRole::User,
                parts: vec![ContentPart::Text {
                    text: "hello rust".to_string(),
                }],
                created_at: Utc::now(),
            };
            store.append_message(&msg).expect("append msg");
            store.put_setting("theme", "dark").expect("put setting");
        }

        let reopened = OnethyStore::open(&db_path).expect("reopen store");
        let loaded = reopened.get_session("ses_1").expect("get").expect("present");
        assert_eq!(loaded.title, "Rust Migration");
        assert_eq!(reopened.list_messages("ses_1").expect("msgs").len(), 1);
        assert_eq!(reopened.get_setting("theme").expect("setting").as_deref(), Some("dark"));
        assert!(reopened.delete_session("ses_1").expect("delete"));
        assert!(reopened.list_messages("ses_1").expect("empty").is_empty());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn memory_bank_crud_and_rejects_traversal() {
        let root = temp_root("memory");
        let bank = GlobalMemoryBank::new(root.join("memory")).expect("create bank");

        assert!(bank.write("../escape", "bad").is_err());
        assert!(bank.write("sub/dir", "bad").is_err());
        assert!(bank.write("", "bad").is_err());

        let doc = bank.write("project-notes", "# Notes\nRust first.").expect("write doc");
        assert_eq!(doc.name, "project-notes.md");

        let read = bank.read("project-notes").expect("read").expect("exists");
        assert_eq!(read.content, "# Notes\nRust first.");
        assert_eq!(bank.list().expect("list").len(), 1);
        assert!(bank.delete("project-notes.md").expect("delete"));
        assert!(bank.list().expect("empty").is_empty());

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn config_store_round_trips_toml() {
        let root = temp_root("config");
        let store = ConfigStore::new(root.join("config.toml"));
        let mut cfg = store.load_or_default().expect("default");
        assert_eq!(cfg.default_provider, "openai");
        cfg.permission_mode = PermissionMode::Interactive;
        store.save(&cfg).expect("save");
        let loaded = store.load_or_default().expect("reload");
        assert_eq!(loaded.permission_mode, PermissionMode::Interactive);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn customizations_store_discovers_agents_skills_and_instructions() {
        let root = temp_root("custom");
        let cfg_dir = root.join("cfg");
        let ws_dir = root.join("ws");
        fs::create_dir_all(ws_dir.join(".onethy").join("skills").join("rust-audit")).expect("skill dir");
        fs::write(
            ws_dir.join(".onethy").join("skills").join("rust-audit").join("SKILL.md"),
            "---\nname: rust-audit\ndescription: Audit Rust crates\n---\nInstructions",
        )
        .expect("skill file");
        fs::write(ws_dir.join("ONETHY.md"), "Follow strict pure Rust style.").expect("onethy md");

        let store = CustomizationsStore::new(&cfg_dir);
        let saved = store
            .save_agent(&CreateAgentRequest {
                id: "sec_auditor".to_string(),
                name: "Security Auditor".to_string(),
                description: "Checks vulnerabilities".to_string(),
                system_prompt: "Audit carefully.".to_string(),
                default_model: Some("gpt-4.1".to_string()),
                effort: Some(EffortLevel::Max),
                allowed_tools: None,
            })
            .expect("save agent");
        assert_eq!(saved.effort, EffortLevel::Max);

        let agents = store.list_agents().expect("list agents");
        assert!(agents.iter().any(|a| a.id == "omni" && a.builtin));
        assert!(agents.iter().any(|a| a.id == "sec_auditor" && !a.builtin));

        let skills = store.list_skills(Some(&ws_dir)).expect("skills");
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "rust-audit");

        let instructions = store.list_instructions(Some(&ws_dir)).expect("instructions");
        assert_eq!(instructions.len(), 1);
        assert_eq!(instructions[0].scope, "workspace");

        assert!(store.delete_agent("sec_auditor").expect("delete agent"));
        let _ = fs::remove_dir_all(root);
    }
}
