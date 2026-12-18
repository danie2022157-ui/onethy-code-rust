use crate::{OnethyStore, Result, StorageError};
use onethy_protocol::v2::{
    CredentialEntry, LocationPublicRef, MessageTimeV2, ModelRef, PermissionRuleV2, ProjectInfoV2,
    ProjectTimeV2, PublicSessionInfo, PublicSessionMessage, SavedPermissionV2, ScheduleInfoV2,
    SessionTimeInfo, TokenCacheInfo, TokenUsageInfo,
};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LegacyImportReport {
    pub source_path: String,
    pub credentials: usize,
    pub projects: usize,
    pub sessions: usize,
    pub messages: usize,
    pub permissions: usize,
    pub schedules: usize,
}

pub fn default_legacy_db_path() -> Option<PathBuf> {
    let local = dirs::data_local_dir()?;
    for name in ["opencode.db", "opencode-local.db"] {
        let p = local.join("omnicode").join("data").join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub fn import_from_sqlite(store: &OnethyStore, sqlite_path: &Path) -> Result<LegacyImportReport> {
    if !sqlite_path.is_file() {
        return Err(StorageError::Database(format!(
            "legacy database not found: {}",
            sqlite_path.display()
        )));
    }
    let conn = Connection::open_with_flags(
        sqlite_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| StorageError::Database(format!("sqlite open failed: {e}")))?;

    let mut report = LegacyImportReport {
        source_path: sqlite_path.display().to_string(),
        ..Default::default()
    };

    report.credentials = import_credentials(&conn, store);
    report.projects = import_projects(&conn, store);
    report.sessions = import_sessions(&conn, store);
    report.messages = import_messages(&conn, store);
    report.permissions = import_permissions(&conn, store);
    report.schedules = import_schedules(&conn, store);

    Ok(report)
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1",
        [name],
        |_| Ok(1i64),
    )
    .is_ok()
}

fn parse_json_opt(raw: Option<String>) -> Option<Value> {
    raw.and_then(|s| serde_json::from_str::<Value>(&s).ok())
}

fn import_credentials(conn: &Connection, store: &OnethyStore) -> usize {
    if !table_exists(conn, "credential") {
        return 0;
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, integration_id, label, value, active, time_created, time_updated FROM credential",
    ) else {
        return 0;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, Option<i64>>(4)?,
            row.get::<_, Option<i64>>(5)?,
            row.get::<_, Option<i64>>(6)?,
        ))
    }) else {
        return 0;
    };

    let mut count = 0usize;
    for row in rows.flatten() {
        let (id, integration_id, label, raw_val, active, created, updated) = row;
        let Some(integration) = integration_id.filter(|s| !s.is_empty()) else {
            continue;
        };
        let value = serde_json::from_str::<Value>(&raw_val).unwrap_or_else(|_| json!({}));
        let created_ms = created.unwrap_or_else(crate::v2_store::now_ms);
        let updated_ms = updated.unwrap_or(created_ms);
        let entry = CredentialEntry {
            id,
            integration_id: integration,
            label,
            value,
            active: active.unwrap_or(1) != 0,
            time: ProjectTimeV2 {
                created: created_ms,
                updated: updated_ms,
                active: Some(updated_ms),
                archived: None,
            },
        };
        if store.put_credential(&entry).is_ok() {
            count += 1;
        }
    }
    count
}

fn import_projects(conn: &Connection, store: &OnethyStore) -> usize {
    if !table_exists(conn, "project") {
        return 0;
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, worktree, vcs, name, time_created, time_updated, time_active, time_archived, sandboxes, commands FROM project",
    ) else {
        return 0;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<i64>>(4)?,
            row.get::<_, Option<i64>>(5)?,
            row.get::<_, Option<i64>>(6)?,
            row.get::<_, Option<i64>>(7)?,
            row.get::<_, Option<String>>(8)?,
            row.get::<_, Option<String>>(9)?,
        ))
    }) else {
        return 0;
    };

    let mut count = 0usize;
    for row in rows.flatten() {
        let (id, worktree, vcs, name, created, updated, active, archived, sandboxes_raw, cmd_raw) = row;
        let created_ms = created.unwrap_or_else(crate::v2_store::now_ms);
        let sandboxes: Vec<String> = sandboxes_raw
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let project = ProjectInfoV2 {
            id,
            canonical: worktree,
            name,
            vcs,
            icon: None,
            commands: parse_json_opt(cmd_raw),
            time: ProjectTimeV2 {
                created: created_ms,
                updated: updated.unwrap_or(created_ms),
                active,
                archived,
            },
            sandboxes,
        };
        if store.upsert_project_v2(&project).is_ok() {
            count += 1;
        }
    }
    count
}

fn import_sessions(conn: &Connection, store: &OnethyStore) -> usize {
    if !table_exists(conn, "session_v2") {
        return 0;
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, project_id, parent_id, directory, title, agent, model, cost,
                tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write,
                time_created, time_updated, time_busy, time_idle, time_viewed, time_archived,
                idle_outcome, metadata, permission
         FROM session_v2",
    ) else {
        return 0;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, Option<String>>(4)?,
            row.get::<_, Option<String>>(5)?,
            row.get::<_, Option<String>>(6)?,
            row.get::<_, Option<f64>>(7)?,
            row.get::<_, Option<i64>>(8)?,
            row.get::<_, Option<i64>>(9)?,
            row.get::<_, Option<i64>>(10)?,
            row.get::<_, Option<i64>>(11)?,
            row.get::<_, Option<i64>>(12)?,
            row.get::<_, Option<i64>>(13)?,
            row.get::<_, Option<i64>>(14)?,
            row.get::<_, Option<i64>>(15)?,
            row.get::<_, Option<i64>>(16)?,
            row.get::<_, Option<i64>>(17)?,
            row.get::<_, Option<i64>>(18)?,
            row.get::<_, Option<String>>(19)?,
            row.get::<_, Option<String>>(20)?,
            row.get::<_, Option<String>>(21)?,
        ))
    }) else {
        return 0;
    };

    let mut count = 0usize;
    for row in rows.flatten() {
        let (
            id,
            project_id,
            parent_id,
            directory,
            title,
            agent,
            model_raw,
            cost,
            t_in,
            t_out,
            t_reas,
            t_cr,
            t_cw,
            created,
            updated,
            busy,
            idle,
            viewed,
            archived,
            outcome,
            meta_raw,
            perm_raw,
        ) = row;
        let model: Option<ModelRef> = model_raw.and_then(|s| serde_json::from_str(&s).ok());
        let permissions: Option<Vec<PermissionRuleV2>> =
            perm_raw.and_then(|s| serde_json::from_str(&s).ok());
        let created_ms = created.unwrap_or_else(crate::v2_store::now_ms);
        let session = PublicSessionInfo {
            id,
            parent_id,
            fork: None,
            project_id,
            agent,
            model,
            cost: cost.unwrap_or(0.0),
            tokens: TokenUsageInfo {
                input: t_in.unwrap_or(0).max(0) as u64,
                output: t_out.unwrap_or(0).max(0) as u64,
                reasoning: t_reas.unwrap_or(0).max(0) as u64,
                cache: TokenCacheInfo {
                    read: t_cr.unwrap_or(0).max(0) as u64,
                    write: t_cw.unwrap_or(0).max(0) as u64,
                },
            },
            outcome,
            time: SessionTimeInfo {
                created: created_ms,
                updated: updated.unwrap_or(created_ms),
                busy,
                idle,
                viewed,
                archived,
            },
            title,
            location: LocationPublicRef { directory },
            subpath: None,
            metadata: parse_json_opt(meta_raw),
            permissions,
            revert: None,
        };
        if store.put_session_v2(&session).is_ok() {
            count += 1;
        }
    }
    count
}

fn import_messages(conn: &Connection, store: &OnethyStore) -> usize {
    if !table_exists(conn, "session_message") {
        return 0;
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, session_id, \"type\", time_created, data FROM session_message ORDER BY time_created ASC, seq ASC",
    ) else {
        return 0;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<i64>>(3)?,
            row.get::<_, String>(4)?,
        ))
    }) else {
        return 0;
    };

    let mut count = 0usize;
    for row in rows.flatten() {
        let (id, session_id, msg_type, created, data_raw) = row;
        let Ok(mut obj) = serde_json::from_str::<Value>(&data_raw) else {
            continue;
        };
        let created_ms = created.unwrap_or_else(crate::v2_store::now_ms);
        if let Some(map) = obj.as_object_mut() {
            map.insert("id".to_string(), json!(id));
            map.insert("type".to_string(), json!(msg_type));
            if !map.contains_key("time") {
                map.insert("time".to_string(), json!({ "created": created_ms }));
            }
        }
        let msg = serde_json::from_value::<PublicSessionMessage>(obj).unwrap_or_else(|_| {
            PublicSessionMessage::System {
                id,
                text: data_raw,
                description: Some(format!("Imported legacy message ({msg_type})")),
                time: MessageTimeV2 {
                    created: created_ms,
                    streamed: None,
                    completed: Some(created_ms),
                },
            }
        });
        if store.upsert_message_v2(&session_id, &msg).is_ok() {
            count += 1;
        }
    }
    count
}

fn import_permissions(conn: &Connection, store: &OnethyStore) -> usize {
    if !table_exists(conn, "permission") {
        return 0;
    }
    let Ok(mut stmt) = conn.prepare("SELECT id, project_id, action, resource FROM permission")
    else {
        return 0;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    }) else {
        return 0;
    };

    let mut count = 0usize;
    for row in rows.flatten() {
        let (id, project_id, action, resource) = row;
        let perm = SavedPermissionV2 {
            id,
            project_id,
            action,
            resource,
            effect: "allow".to_string(),
        };
        if store.put_saved_permission(&perm).is_ok() {
            count += 1;
        }
    }
    count
}

fn import_schedules(conn: &Connection, store: &OnethyStore) -> usize {
    if !table_exists(conn, "schedule") {
        return 0;
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, session_id, name, action, \"when\", tz, status, next_due_at,
                run_count, last_fired_at, last_outcome, time_created, time_updated
         FROM schedule",
    ) else {
        return 0;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, String>(6)?,
            row.get::<_, Option<i64>>(7)?,
            row.get::<_, Option<i64>>(8)?,
            row.get::<_, Option<i64>>(9)?,
            row.get::<_, Option<String>>(10)?,
            row.get::<_, Option<i64>>(11)?,
            row.get::<_, Option<i64>>(12)?,
        ))
    }) else {
        return 0;
    };

    let mut count = 0usize;
    for row in rows.flatten() {
        let (
            id,
            session_id,
            name,
            action_raw,
            when_raw,
            tz,
            status,
            next_due_at,
            run_count,
            last_fired_at,
            last_outcome,
            created,
            updated,
        ) = row;
        let created_ms = created.unwrap_or_else(crate::v2_store::now_ms);
        let item = ScheduleInfoV2 {
            id,
            session_id,
            name,
            when: serde_json::from_str(&when_raw).unwrap_or_else(|_| json!({})),
            tz,
            action: serde_json::from_str(&action_raw).ok(),
            status,
            next_due_at,
            run_count: run_count.unwrap_or(0).max(0) as u64,
            last_fired_at,
            last_outcome,
            last_output: None,
            time: ProjectTimeV2 {
                created: created_ms,
                updated: updated.unwrap_or(created_ms),
                active: Some(created_ms),
                archived: None,
            },
        };
        if store.put_schedule(&item).is_ok() {
            count += 1;
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn imports_all_legacy_sqlite_tables_into_redb() {
        let root = std::env::temp_dir().join(format!("onethy-import-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let sqlite_path = root.join("legacy.db");
        let redb_path = root.join("target.redb");

        let conn = Connection::open(&sqlite_path).unwrap();
        conn.execute_batch(
            "
            CREATE TABLE credential (id TEXT PRIMARY KEY, integration_id TEXT, label TEXT, value TEXT NOT NULL, active INTEGER, time_created INTEGER, time_updated INTEGER);
            CREATE TABLE project (id TEXT PRIMARY KEY, worktree TEXT NOT NULL, vcs TEXT, name TEXT, time_created INTEGER, time_updated INTEGER, time_active INTEGER, time_archived INTEGER, sandboxes TEXT NOT NULL, commands TEXT);
            CREATE TABLE session_v2 (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, parent_id TEXT, directory TEXT NOT NULL, title TEXT, agent TEXT, model TEXT, cost REAL, tokens_input INTEGER, tokens_output INTEGER, tokens_reasoning INTEGER, tokens_cache_read INTEGER, tokens_cache_write INTEGER, time_created INTEGER, time_updated INTEGER, time_busy INTEGER, time_idle INTEGER, time_viewed INTEGER, time_archived INTEGER, idle_outcome TEXT, metadata TEXT, permission TEXT);
            CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \"type\" TEXT NOT NULL, seq INTEGER NOT NULL, time_created INTEGER, data TEXT NOT NULL);
            CREATE TABLE permission (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, action TEXT NOT NULL, resource TEXT NOT NULL);
            CREATE TABLE schedule (id TEXT PRIMARY KEY, session_id TEXT, name TEXT, action TEXT NOT NULL, \"when\" TEXT NOT NULL, tz TEXT NOT NULL, status TEXT NOT NULL, next_due_at INTEGER, run_count INTEGER, last_fired_at INTEGER, last_outcome TEXT, time_created INTEGER, time_updated INTEGER);

            INSERT INTO credential VALUES ('cred_1', 'openai', 'Work', '{\"type\":\"key\",\"key\":\"sk-test\"}', 1, 1000, 1000);
            INSERT INTO project VALUES ('proj_1', 'C:/repo', 'git', 'Repo', 1000, 1000, 1000, NULL, '[]', NULL);
            INSERT INTO session_v2 VALUES ('ses_1', 'proj_1', NULL, 'C:/repo', 'Legacy Chat', 'omni', '{\"id\":\"gpt-5\",\"providerID\":\"openai\"}', 0.12, 10, 20, 0, 0, 0, 1000, 2000, NULL, 2000, 2000, NULL, 'succeeded', NULL, NULL);
            INSERT INTO session_message VALUES ('msg_1', 'ses_1', 'user', 1, 1000, '{\"text\":\"ola legado\"}');
            INSERT INTO permission VALUES ('per_1', 'proj_1', 'shell', '*');
            INSERT INTO schedule VALUES ('sch_1', 'ses_1', 'Daily', '{\"type\":\"prompt\",\"prompt\":\"check\"}', '{\"type\":\"every\",\"ms\":60000}', 'UTC', 'active', 2000, 1, 1000, 'ok', 1000, 1000);
            ",
        )
        .unwrap();
        drop(conn);

        let store = OnethyStore::open(&redb_path).unwrap();
        let report = import_from_sqlite(&store, &sqlite_path).unwrap();
        assert_eq!(report.credentials, 1);
        assert_eq!(report.projects, 1);
        assert_eq!(report.sessions, 1);
        assert_eq!(report.messages, 1);
        assert_eq!(report.permissions, 1);
        assert_eq!(report.schedules, 1);

        assert_eq!(store.list_sessions_v2().unwrap().len(), 1);
        assert_eq!(store.list_messages_v2("ses_1").unwrap().len(), 1);
        assert_eq!(store.active_api_keys_map().unwrap().get("openai").map(String::as_str), Some("sk-test"));

        let _ = fs::remove_dir_all(root);
    }
}
