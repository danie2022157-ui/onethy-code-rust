use chrono::{DateTime, Utc};
use onethy_protocol::{MemoryDocument, MemorySummary, Message, OnethyConfig, Session};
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
    #[error("invalid memory document name: {0}")]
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
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("onethycode")
}

pub fn default_config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("onethycode")
}

pub struct OnethyStore {
    db: Database,
    path: PathBuf,
}

impl OnethyStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let db = Database::create(&path)?;
        let txn = db.begin_write()?;
        {
            txn.open_table(SESSIONS_TABLE)?;
            txn.open_table(MESSAGES_TABLE)?;
            txn.open_table(SETTINGS_TABLE)?;
        }
        txn.commit()?;
        Ok(Self { db, path })
    }

    pub fn open_default() -> Result<Self> {
        Self::open(default_data_dir().join("onethy.redb"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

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
}
