pub mod legacy_import;
pub mod v2_store;

use chrono::{DateTime, Utc};
use onethy_protocol::{
    AgentProfile, CreateAgentRequest, CustomizationBundle, CustomizationBundleFile,
    CustomizationError, CustomizationImportReport, CustomizationTemplate, EffortLevel, HookConfig,
    InstructionDoc, MemoryDocument, MemorySummary, Message, OnethyConfig, Session, SkillSummary,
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
                source: "builtin".to_string(),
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
                source: "builtin".to_string(),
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
                source: "builtin".to_string(),
            },
            AgentProfile {
                id: "browser".to_string(),
                name: "Browser".to_string(),
                description: "Automacao e inspecao do navegador nativo embutido (tools browser_*).".to_string(),
                system_prompt: "You are Browser inside OnethyCode. Operate the native browser_* tools accurately and verify page state after actions.".to_string(),
                default_model: None,
                effort: EffortLevel::Medium,
                builtin: true,
                allowed_tools: None,
                source: "builtin".to_string(),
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
                source: "builtin".to_string(),
            },
        ]
    }

    pub fn list_agents(&self) -> Result<Vec<AgentProfile>> {
        Ok(self.list_agents_with_errors(None).0)
    }

    /// Builtins + global (`<config>/agents`) + workspace
    /// (`.onethy/agents`); workspace wins on id conflict, then global.
    /// Parse/read failures come back as errors instead of vanishing.
    pub fn list_agents_with_errors(
        &self,
        workspace_dir: Option<&Path>,
    ) -> (Vec<AgentProfile>, Vec<CustomizationError>) {
        let mut agents = Self::builtin_agents();
        let mut errors = Vec::new();
        let apply = |dir: &Path, source: &str, agents: &mut Vec<AgentProfile>, errors: &mut Vec<CustomizationError>| {
            if !dir.is_dir() {
                return;
            }
            let entries = match fs::read_dir(dir) {
                Ok(e) => e,
                Err(err) => {
                    errors.push(CustomizationError {
                        kind: "agent".to_string(),
                        path: dir.display().to_string(),
                        message: err.to_string(),
                    });
                    return;
                }
            };
            let mut custom = Vec::new();
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() || path.extension().and_then(|s| s.to_str()) != Some("md") {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                match fs::read_to_string(&path) {
                    Ok(raw) => match parse_agent_markdown_checked(stem, &raw, source) {
                        Ok(agent) => custom.push(agent),
                        Err(message) => errors.push(CustomizationError {
                            kind: "agent".to_string(),
                            path: path.display().to_string(),
                            message,
                        }),
                    },
                    Err(err) => errors.push(CustomizationError {
                        kind: "agent".to_string(),
                        path: path.display().to_string(),
                        message: err.to_string(),
                    }),
                }
            }
            custom.sort_by(|a, b| a.id.cmp(&b.id));
            for agent in custom {
                if let Some(existing) = agents.iter_mut().find(|a| a.id == agent.id) {
                    *existing = agent;
                } else {
                    agents.push(agent);
                }
            }
        };
        apply(&self.root.join("agents"), "global", &mut agents, &mut errors);
        if let Some(ws) = workspace_dir {
            apply(&ws.join(".onethy").join("agents"), "workspace", &mut agents, &mut errors);
        }
        (agents, errors)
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
            source: "global".to_string(),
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
        Ok(self.list_skills_with_errors(workspace_dir).0)
    }

    pub fn list_skills_with_errors(
        &self,
        workspace_dir: Option<&Path>,
    ) -> (Vec<SkillSummary>, Vec<CustomizationError>) {
        let mut results = Vec::new();
        let mut errors = Vec::new();
        collect_skills_from(&self.root.join("skills"), "global", &mut results, &mut errors);
        if let Some(ws) = workspace_dir {
            collect_skills_from(
                &ws.join(".onethy").join("skills"),
                "workspace",
                &mut results,
                &mut errors,
            );
        }
        // Workspace skill wins over a global skill with the same name.
        let mut deduped: Vec<SkillSummary> = Vec::new();
        for skill in results {
            if let Some(existing) = deduped.iter_mut().find(|s| s.name == skill.name) {
                if skill.source == "workspace" {
                    *existing = skill;
                }
            } else {
                deduped.push(skill);
            }
        }
        deduped.sort_by(|a, b| a.name.cmp(&b.name).then(a.source.cmp(&b.source)));
        (deduped, errors)
    }

    /// Body of a SKILL.md (frontmatter stripped), capped at `max_chars`.
    pub fn load_skill_content(skill: &SkillSummary, max_chars: usize) -> Option<String> {
        let raw = fs::read_to_string(&skill.path).ok()?;
        let (_, body) = parse_frontmatter(&raw);
        let body = if body.trim().is_empty() { raw.trim().to_string() } else { body };
        Some(truncate_chars(&body, max_chars))
    }

    pub fn list_instructions(&self, workspace_dir: Option<&Path>) -> Result<Vec<InstructionDoc>> {
        Ok(self.list_instructions_with_errors(workspace_dir).0)
    }

    pub fn list_instructions_with_errors(
        &self,
        workspace_dir: Option<&Path>,
    ) -> (Vec<InstructionDoc>, Vec<CustomizationError>) {
        let mut docs = Vec::new();
        let mut errors = Vec::new();
        let global_dir = self.root.join("instructions");
        if global_dir.is_dir() {
            match fs::read_dir(&global_dir) {
                Ok(entries) => {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("md") {
                            match fs::read_to_string(&path) {
                                Ok(content) => docs.push(InstructionDoc {
                                    name: entry.file_name().to_string_lossy().to_string(),
                                    path: path.display().to_string(),
                                    content,
                                    scope: "global".to_string(),
                                }),
                                Err(err) => errors.push(CustomizationError {
                                    kind: "instruction".to_string(),
                                    path: path.display().to_string(),
                                    message: err.to_string(),
                                }),
                            }
                        }
                    }
                }
                Err(err) => errors.push(CustomizationError {
                    kind: "instruction".to_string(),
                    path: global_dir.display().to_string(),
                    message: err.to_string(),
                }),
            }
        }
        if let Some(ws) = workspace_dir {
            for candidate in ["ONETHY.md", "AGENTS.md"] {
                let path = ws.join(candidate);
                if path.is_file() {
                    match fs::read_to_string(&path) {
                        Ok(content) => docs.push(InstructionDoc {
                            name: candidate.to_string(),
                            path: path.display().to_string(),
                            content,
                            scope: "workspace".to_string(),
                        }),
                        Err(err) => errors.push(CustomizationError {
                            kind: "instruction".to_string(),
                            path: path.display().to_string(),
                            message: err.to_string(),
                        }),
                    }
                }
            }
        }
        docs.sort_by(|a, b| a.scope.cmp(&b.scope).then(a.name.cmp(&b.name)));
        (docs, errors)
    }

    /// All customization parse/read errors for the UI (agents+skills+instructions).
    pub fn customization_errors(&self, workspace_dir: Option<&Path>) -> Vec<CustomizationError> {
        let mut errors = self.list_agents_with_errors(workspace_dir).1;
        errors.extend(self.list_skills_with_errors(workspace_dir).1);
        errors.extend(self.list_instructions_with_errors(workspace_dir).1);
        errors
    }

    pub fn list_templates(&self) -> Vec<CustomizationTemplate> {
        TEMPLATES
            .iter()
            .map(|t| CustomizationTemplate {
                id: t.id.to_string(),
                kind: t.kind.to_string(),
                name: t.name.to_string(),
                description: t.description.to_string(),
                installed: self.template_target(t).exists(),
            })
            .collect()
    }

    fn template_target(&self, t: &TemplateDef) -> PathBuf {
        match t.kind {
            "agent" => self.root.join("agents").join(format!("{}.md", t.id)),
            _ => self.root.join("skills").join(t.id).join("SKILL.md"),
        }
    }

    pub fn install_template(&self, id: &str, overwrite: bool) -> Result<PathBuf> {
        let Some(t) = TEMPLATES.iter().find(|t| t.id == id) else {
            return Err(StorageError::InvalidMemoryName(format!("template `{id}` nao existe")));
        };
        let target = self.template_target(t);
        if target.exists() && !overwrite {
            return Err(StorageError::InvalidMemoryName(format!(
                "template `{id}` ja instalado em {} (use overwrite para substituir)",
                target.display()
            )));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target, t.content)?;
        Ok(target)
    }

    /// Export global customizations as a portable JSON bundle. Provider
    /// credentials are never included; hook commands are redacted.
    pub fn export_bundle(&self, hooks: &[HookConfig]) -> CustomizationBundle {
        let read_dir_files = |dir: &Path, prefix: &str| -> Vec<CustomizationBundleFile> {
            let mut out = Vec::new();
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("md") {
                        if let Ok(content) = fs::read_to_string(&path) {
                            out.push(CustomizationBundleFile {
                                path: format!("{prefix}/{}", entry.file_name().to_string_lossy()),
                                content,
                            });
                        }
                    }
                }
            }
            out.sort_by(|a, b| a.path.cmp(&b.path));
            out
        };
        let mut skills = Vec::new();
        let skills_dir = self.root.join("skills");
        if let Ok(entries) = fs::read_dir(&skills_dir) {
            for entry in entries.flatten() {
                let dir = entry.path();
                if !dir.is_dir() {
                    continue;
                }
                let id = entry.file_name().to_string_lossy().to_string();
                if let Ok(files) = fs::read_dir(&dir) {
                    for file in files.flatten() {
                        let path = file.path();
                        let ext_ok = path
                            .extension()
                            .and_then(|s| s.to_str())
                            .is_some_and(|e| matches!(e, "md" | "txt" | "json" | "yaml" | "yml" | "toml"));
                        if path.is_file() && ext_ok {
                            if let Ok(content) = fs::read_to_string(&path) {
                                if content.len() <= 256 * 1024 {
                                    skills.push(CustomizationBundleFile {
                                        path: format!("skills/{id}/{}", file.file_name().to_string_lossy()),
                                        content,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
        skills.sort_by(|a, b| a.path.cmp(&b.path));
        CustomizationBundle {
            version: 1,
            agents: read_dir_files(&self.root.join("agents"), "agents"),
            skills,
            instructions: read_dir_files(&self.root.join("instructions"), "instructions"),
            hooks: hooks.iter().map(redact_hook).collect(),
        }
    }

    /// Import a bundle into the global customizations root. Paths are
    /// strictly validated (no traversal/absolute/backslash); invalid or
    /// oversized files are reported and skipped. Returns the hooks from
    /// the bundle for the caller to merge into config.
    pub fn import_bundle(
        &self,
        bundle: &CustomizationBundle,
        overwrite: bool,
    ) -> (CustomizationImportReport, Vec<HookConfig>) {
        let mut report = CustomizationImportReport::default();
        if bundle.version != 1 {
            report.errors.push(format!("versao de bundle nao suportada: {}", bundle.version));
            return (report, Vec::new());
        }
        let total = bundle.agents.len() + bundle.skills.len() + bundle.instructions.len();
        if total > 200 {
            report.errors.push(format!("bundle com arquivos demais: {total} (max 200)"));
            return (report, Vec::new());
        }
        let write_one = |file: &CustomizationBundleFile,
                             kind: &str,
                             report: &mut CustomizationImportReport|
         -> bool {
            let Some(rel) = validate_bundle_path(&file.path, kind) else {
                report.errors.push(format!("caminho invalido no bundle: {}", file.path));
                return false;
            };
            if file.content.len() > 256 * 1024 {
                report.errors.push(format!("arquivo grande demais: {}", file.path));
                return false;
            }
            let target = self.root.join(&rel);
            if target.exists() && !overwrite {
                report.skipped.push(file.path.clone());
                return false;
            }
            if let Some(parent) = target.parent() {
                if let Err(err) = fs::create_dir_all(parent) {
                    report.errors.push(format!("{}: {err}", file.path));
                    return false;
                }
            }
            match fs::write(&target, &file.content) {
                Ok(()) => true,
                Err(err) => {
                    report.errors.push(format!("{}: {err}", file.path));
                    false
                }
            }
        };
        for file in &bundle.agents {
            if write_one(file, "agents", &mut report) {
                report.agents += 1;
            }
        }
        for file in &bundle.skills {
            if write_one(file, "skills", &mut report) {
                report.skills += 1;
            }
        }
        for file in &bundle.instructions {
            if write_one(file, "instructions", &mut report) {
                report.instructions += 1;
            }
        }
        (report, bundle.hooks.clone())
    }
}

struct TemplateDef {
    id: &'static str,
    kind: &'static str,
    name: &'static str,
    description: &'static str,
    content: &'static str,
}

const TEMPLATES: &[TemplateDef] = &[
    TemplateDef {
        id: "revisor-ptbr",
        kind: "agent",
        name: "Revisor PT-BR",
        description: "Revisao de codigo rigorosa em portugues, focada em bugs e regressao.",
        content: "---\nname: Revisor PT-BR\ndescription: Revisao de codigo rigorosa em portugues\neffort: high\n---\nVoce e um revisor de codigo senior. Responda em portugues brasileiro. Aponte bugs, regressoes, riscos de seguranca e testes faltando, sempre com arquivo e linha. Nao elogie sem evidencia; se estiver bom, diga o que foi verificado.\n",
    },
    TemplateDef {
        id: "arquiteto",
        kind: "agent",
        name: "Arquiteto",
        description: "Desenha arquitetura e planos passo a passo antes de editar.",
        content: "---\nname: Arquiteto\ndescription: Arquitetura e planejamento passo a passo\neffort: high\n---\nVoce e um arquiteto de software. Antes de qualquer edicao, leia o codigo relevante, apresente o desenho em passos ordenados, riscos e alternativas descartadas. So implemente depois que o plano estiver claro.\n",
    },
    TemplateDef {
        id: "documentador",
        kind: "agent",
        name: "Documentador",
        description: "Escreve README e docs claros a partir do codigo real.",
        content: "---\nname: Documentador\ndescription: Documentacao clara a partir do codigo real\neffort: medium\n---\nVoce escreve documentacao tecnica em portugues brasileiro, sempre a partir do codigo e comandos reais do projeto. Nunca invente flags, endpoints ou numeros; verifique antes de escrever.\n",
    },
    TemplateDef {
        id: "revisao-de-codigo",
        kind: "skill",
        name: "Revisao de Codigo",
        description: "Checklist de code review: bugs, seguranca, testes e regressao.",
        content: "---\nname: revisao-de-codigo\ndescription: Checklist de code review para revisar diffs e pull requests\nkeywords: code review, revisao de codigo, revisar diff, pull request\n---\n# Revisao de Codigo\n\n1. Leia o diff inteiro antes de comentar.\n2. Procure: bug de logica, regressao, vazamento de segredo, erro sem tratamento, teste faltando.\n3. Cada achado precisa de arquivo, linha e impacto concreto.\n4. Separe bloqueante de sugestao. Nao invente problema para parecer util.\n",
    },
    TemplateDef {
        id: "testes-que-protegam",
        kind: "skill",
        name: "Testes que Protegem",
        description: "Escrever testes que pegam regressao de verdade, nao so cobertura.",
        content: "---\nname: testes-que-protegam\ndescription: Escrever e corrigir testes automatizados e cobertura\nkeywords: testes, teste automatizado, cobertura, coverage, regressao\n---\n# Testes que Protegem\n\n1. Reproduza a falha antes de corrigir.\n2. Teste comportamento observavel, nao detalhe interno.\n3. Cubra borda: vazio, invalido, limite e erro de IO.\n4. Rode a suite inteira e reporte o placar real (passou/falhou).\n",
    },
    TemplateDef {
        id: "git-seguro",
        kind: "skill",
        name: "Git Seguro",
        description: "Commits limpos, sem segredo no diff e sem reescrever historia alheia.",
        content: "---\nname: git-seguro\ndescription: Fluxo git seguro para commit, branch e push\nkeywords: git, commit, push, branch, merge\n---\n# Git Seguro\n\n1. `git status` e `git diff` antes de qualquer commit.\n2. Nunca commite segredo, .env ou binario gerado.\n3. Mensagem de commit curta dizendo o que mudou e por que.\n4. Nada de force-push em branch compartilhada sem pedido explicito.\n",
    },
];

fn redact_hook(hook: &HookConfig) -> HookConfig {
    let mut out = hook.clone();
    out.command = hook
        .command
        .split_whitespace()
        .map(|token| {
            let lower = token.to_ascii_lowercase();
            let sensitive = ["key=", "token=", "secret=", "password=", "passwd=", "api_key"]
                .iter()
                .any(|marker| lower.contains(marker));
            if sensitive {
                match token.split_once('=') {
                    Some((k, _)) => format!("{k}=REDACTED"),
                    None => "REDACTED".to_string(),
                }
            } else {
                token.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    out
}

fn valid_id_segment(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Validate a bundle path for `kind` and return the safe relative path.
/// Rejects absolute paths, `..`, backslashes and unexpected shapes.
fn validate_bundle_path(path: &str, kind: &str) -> Option<PathBuf> {
    if path.contains('\\') || path.contains('\0') || path.starts_with('/') {
        return None;
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts.iter().any(|p| p.is_empty() || *p == "." || *p == "..") {
        return None;
    }
    match (kind, parts.as_slice()) {
        ("agents", ["agents", file]) => {
            let stem = file.strip_suffix(".md")?;
            valid_id_segment(stem).then(|| PathBuf::from(format!("agents/{file}")))
        }
        ("instructions", ["instructions", file]) => {
            let stem = file.strip_suffix(".md")?;
            valid_id_segment(stem).then(|| PathBuf::from(format!("instructions/{file}")))
        }
        ("skills", ["skills", id, file]) => {
            let ext_ok = [".md", ".txt", ".json", ".yaml", ".yml", ".toml"]
                .iter()
                .any(|e| file.ends_with(e));
            let stem_ok = file
                .rsplit_once('.')
                .is_some_and(|(stem, _)| valid_id_segment(stem));
            (valid_id_segment(id) && ext_ok && stem_ok)
                .then(|| PathBuf::from(format!("skills/{id}/{file}")))
        }
        _ => None,
    }
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push_str("\n[... truncado ...]");
    out
}

fn normalize_text(text: &str) -> String {
    text.chars()
        .map(|c| {
            let lower = c.to_lowercase().next().unwrap_or(c);
            match lower {
                'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
                'é' | 'è' | 'ê' | 'ë' => 'e',
                'í' | 'ì' | 'î' | 'ï' => 'i',
                'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
                'ú' | 'ù' | 'û' | 'ü' => 'u',
                'ç' => 'c',
                'ñ' => 'n',
                other => other,
            }
        })
        .collect()
}

fn word_tokens(text: &str) -> Vec<String> {
    normalize_text(text)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

fn contains_phrase(haystack_tokens: &[String], phrase: &str) -> bool {
    let needle = word_tokens(phrase);
    if needle.is_empty() || needle.len() > haystack_tokens.len() {
        return false;
    }
    haystack_tokens
        .windows(needle.len())
        .any(|window| window == needle.as_slice())
}

const MATCH_STOPWORDS: &[&str] = &[
    "para", "com", "sem", "uma", "uns", "das", "dos", "que", "por", "pelo", "pela", "como",
    "quando", "onde", "isso", "esse", "essa", "este", "esta", "the", "and", "for", "with",
    "from", "that", "this", "your", "you", "use", "using", "used", "into", "sobre", "entre",
    "mais", "muito", "tambem", "deve", "devem", "ser", "sao", "foi", "era", "ter", "tem",
];

/// Skills whose name, trigger keywords, or description clearly match the
/// user prompt. Word-boundary matching on normalized text (accents/case
/// ignored): name phrase, any keyword phrase, or >=2 significant
/// description words. Returns (skill, matched terms), best first.
pub fn match_skills_for_prompt(
    prompt: &str,
    skills: &[SkillSummary],
) -> Vec<(SkillSummary, Vec<String>)> {
    let prompt_tokens = word_tokens(prompt);
    if prompt_tokens.is_empty() {
        return Vec::new();
    }
    let prompt_set: std::collections::HashSet<&str> =
        prompt_tokens.iter().map(String::as_str).collect();
    let mut scored: Vec<(usize, SkillSummary, Vec<String>)> = Vec::new();
    for skill in skills {
        let mut matched: Vec<String> = Vec::new();
        let mut score = 0usize;
        if contains_phrase(&prompt_tokens, &skill.name) {
            matched.push(skill.name.clone());
            score += 4;
        }
        for keyword in &skill.keywords {
            if contains_phrase(&prompt_tokens, keyword) {
                matched.push(keyword.clone());
                score += 3;
            }
        }
        let desc_words: Vec<String> = word_tokens(&skill.description)
            .into_iter()
            .filter(|w| w.chars().count() >= 4 && !MATCH_STOPWORDS.contains(&w.as_str()))
            .collect();
        let mut desc_hits: Vec<String> = Vec::new();
        for word in desc_words {
            if prompt_set.contains(word.as_str()) && !desc_hits.contains(&word) {
                desc_hits.push(word);
            }
        }
        if desc_hits.len() >= 2 {
            // Two significant description words are a clear signal on
            // their own (same weight class as a keyword phrase).
            score += 2 + desc_hits.len();
            matched.extend(desc_hits);
        }
        if score >= 3 && !matched.is_empty() {
            matched.sort();
            matched.dedup();
            scored.push((score, skill.clone(), matched));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.name.cmp(&b.1.name)));
    scored.into_iter().map(|(_, skill, matched)| (skill, matched)).collect()
}

fn effort_str(effort: EffortLevel) -> &'static str {
    match effort {
        EffortLevel::Low => "low",
        EffortLevel::Medium => "medium",
        EffortLevel::High => "high",
        EffortLevel::Max => "max",
    }
}

/// Frontmatter parse that reports malformed blocks instead of guessing.
fn parse_frontmatter_checked(raw: &str) -> std::result::Result<(Vec<(String, String)>, String), String> {
    let normalized = raw.replace("\r\n", "\n");
    let Some(rest) = normalized.strip_prefix("---\n") else {
        return Ok((Vec::new(), normalized));
    };
    let Some(end) = rest.find("\n---\n").or_else(|| rest.strip_suffix("\n---").map(|_| rest.len() - 4)) else {
        return Err("frontmatter nao fechado (falta o segundo ---)".to_string());
    };
    let fm = &rest[..end];
    let body = rest[end..].trim_start_matches(['\n', '-']).trim().to_string();
    let mut pairs = Vec::new();
    for line in fm.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('-') || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once(':') else {
            return Err(format!("linha de frontmatter invalida (sem ':'): {line}"));
        };
        pairs.push((k.trim().to_lowercase(), v.trim().trim_matches('"').to_string()));
    }
    Ok((pairs, body))
}

fn parse_frontmatter(raw: &str) -> (Vec<(String, String)>, String) {
    parse_frontmatter_checked(raw).unwrap_or_else(|_| (Vec::new(), raw.replace("\r\n", "\n")))
}

fn parse_agent_markdown_checked(
    id: &str,
    raw: &str,
    source: &str,
) -> std::result::Result<AgentProfile, String> {
    let (meta, body) = parse_frontmatter_checked(raw)?;
    let find = |key: &str| meta.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    let effort = match find("effort").as_deref() {
        None | Some("medium") => EffortLevel::Medium,
        Some("low") => EffortLevel::Low,
        Some("high") => EffortLevel::High,
        Some("max") => EffortLevel::Max,
        Some(other) => return Err(format!("effort invalido: `{other}` (use low|medium|high|max)")),
    };
    if body.trim().is_empty() {
        return Err("agente sem system prompt (corpo do .md vazio)".to_string());
    }
    Ok(AgentProfile {
        id: id.to_string(),
        name: find("name").unwrap_or_else(|| id.to_string()),
        description: find("description").unwrap_or_else(|| "Custom markdown agent".to_string()),
        system_prompt: body,
        default_model: find("model"),
        effort,
        builtin: false,
        allowed_tools: find("tools").map(|tools| {
            tools
                .split(',')
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect()
        }),
        source: source.to_string(),
    })
}

fn collect_skills_from(
    dir: &Path,
    source: &str,
    out: &mut Vec<SkillSummary>,
    errors: &mut Vec<CustomizationError>,
) {
    if !dir.is_dir() {
        return;
    }
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(err) => {
            errors.push(CustomizationError {
                kind: "skill".to_string(),
                path: dir.display().to_string(),
                message: err.to_string(),
            });
            return;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let skill_file = path.join("SKILL.md");
        if !skill_file.is_file() {
            // A folder with markdown but no SKILL.md is a broken skill;
            // empty/grouping folders stay silent.
            let has_md = fs::read_dir(&path).is_ok_and(|it| {
                it.flatten().any(|f| {
                    f.path().extension().and_then(|s| s.to_str()) == Some("md")
                })
            });
            if has_md {
                errors.push(CustomizationError {
                    kind: "skill".to_string(),
                    path: path.display().to_string(),
                    message: "pasta de skill sem SKILL.md".to_string(),
                });
            }
            continue;
        }
        let raw = match fs::read_to_string(&skill_file) {
            Ok(raw) => raw,
            Err(err) => {
                errors.push(CustomizationError {
                    kind: "skill".to_string(),
                    path: skill_file.display().to_string(),
                    message: err.to_string(),
                });
                continue;
            }
        };
        let dir_name = entry.file_name().to_string_lossy().to_string();
        let (meta, _body) = match parse_frontmatter_checked(&raw) {
            Ok(parsed) => parsed,
            Err(message) => {
                errors.push(CustomizationError {
                    kind: "skill".to_string(),
                    path: skill_file.display().to_string(),
                    message,
                });
                (Vec::new(), String::new())
            }
        };
        let find = |key: &str| meta.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        let name = find("name").unwrap_or_else(|| dir_name.clone());
        let description = find("description").unwrap_or_default();
        if description.trim().is_empty() {
            errors.push(CustomizationError {
                kind: "skill".to_string(),
                path: skill_file.display().to_string(),
                message: "skill sem description no frontmatter (nunca casa com o prompt)".to_string(),
            });
        }
        let keywords = ["keywords", "triggers", "tags"]
            .iter()
            .filter_map(|key| find(key))
            .flat_map(|value| {
                value
                    .trim_matches(['[', ']'])
                    .split(',')
                    .map(|k| k.trim().trim_matches('"').to_string())
                    .filter(|k| !k.is_empty())
                    .collect::<Vec<_>>()
            })
            .collect();
        out.push(SkillSummary {
            name,
            description,
            path: skill_file.display().to_string(),
            source: source.to_string(),
            keywords,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onethy_protocol::HookEvent;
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
    #[test]
    fn skill_matcher_word_boundary_and_keywords() {
        let skill = SkillSummary {
            name: "revisao-de-codigo".to_string(),
            description: "Checklist de code review para revisar diffs".to_string(),
            path: "/tmp/SKILL.md".to_string(),
            source: "global".to_string(),
            keywords: vec!["code review".to_string(), "pull request".to_string()],
        };
        let hit = match_skills_for_prompt("faz um code review nesse diff", std::slice::from_ref(&skill));
        assert_eq!(hit.len(), 1);
        // Accents/case ignored, description words count.
        let hit2 = match_skills_for_prompt("REVISAR os DIFFS por favor", std::slice::from_ref(&skill));
        assert_eq!(hit2.len(), 1);
        // No false positive from a substring inside another word.
        let miss = match_skills_for_prompt("o testamento foi revisado ontem", &[skill]);
        assert!(miss.is_empty(), "substring nao pode disparar skill: {miss:?}");
    }

    #[test]
    fn workspace_agent_wins_and_errors_are_visible() {
        let root = temp_root("ws-agent");
        let cfg_dir = root.join("cfg");
        let ws_dir = root.join("ws");
        fs::create_dir_all(cfg_dir.join("agents")).expect("global agents");
        fs::create_dir_all(ws_dir.join(".onethy").join("agents")).expect("ws agents");
        fs::write(
            cfg_dir.join("agents").join("site.md"),
            "---\nname: Site Global\ndescription: global\n---\nPrompt global.",
        )
        .expect("global agent");
        fs::write(
            ws_dir.join(".onethy").join("agents").join("site.md"),
            "---\nname: Site do Projeto\ndescription: projeto\n---\nPrompt do projeto.",
        )
        .expect("ws agent");
        fs::write(
            ws_dir.join(".onethy").join("agents").join("quebrado.md"),
            "---\nname: Quebrado\neffort: turbo\n---\nPrompt.",
        )
        .expect("broken agent");
        let store = CustomizationsStore::new(&cfg_dir);
        let (agents, errors) = store.list_agents_with_errors(Some(&ws_dir));
        let site = agents.iter().find(|a| a.id == "site").expect("site agent");
        assert_eq!(site.source, "workspace");
        assert!(site.system_prompt.contains("projeto"));
        assert!(
            errors.iter().any(|e| e.kind == "agent" && e.path.contains("quebrado")),
            "erro do agente quebrado precisa aparecer: {errors:?}"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn templates_install_and_bundle_roundtrip_without_secrets() {
        let root = temp_root("bundle");
        let cfg_dir = root.join("cfg");
        let store = CustomizationsStore::new(&cfg_dir);
        let templates = store.list_templates();
        assert!(templates.iter().filter(|t| t.kind == "agent").count() >= 2);
        assert!(templates.iter().filter(|t| t.kind == "skill").count() >= 2);
        store.install_template("revisor-ptbr", false).expect("install agent template");
        store.install_template("git-seguro", false).expect("install skill template");
        assert!(store.install_template("git-seguro", false).is_err(), "sem overwrite nao reinstala");

        let hooks = vec![HookConfig {
            name: "fmt".to_string(),
            event: HookEvent::PostToolUse,
            command: "cargo fmt API_KEY=segredo123".to_string(),
            enabled: true,
        }];
        let bundle = store.export_bundle(&hooks);
        let json = serde_json::to_string(&bundle).expect("bundle json");
        assert!(!json.contains("segredo123"), "export nao pode vazar segredo");
        assert!(bundle.agents.iter().any(|f| f.path == "agents/revisor-ptbr.md"));
        assert!(bundle.skills.iter().any(|f| f.path == "skills/git-seguro/SKILL.md"));

        // Import into a fresh root, plus a traversal attempt that must fail.
        let root2 = temp_root("bundle2");
        let store2 = CustomizationsStore::new(root2.join("cfg"));
        let mut evil = bundle.clone();
        evil.agents.push(CustomizationBundleFile {
            path: "agents/../../evil.md".to_string(),
            content: "x".to_string(),
        });
        let (report, imported_hooks) = store2.import_bundle(&evil, false);
        assert_eq!(report.agents, 1);
        assert!(report.skills >= 1);
        assert!(report.errors.iter().any(|e| e.contains("evil")), "{report:?}");
        assert_eq!(imported_hooks.len(), 1);
        assert!(!root2.join("evil.md").exists());
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(root2);
    }
}
