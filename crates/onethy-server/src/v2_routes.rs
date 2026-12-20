use crate::{ApiError, AppState};
use axum::body::Body;
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, RawQuery, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post, put};
use axum::{Json, Router};
use futures_util::stream::{self, Stream};
use onethy_core::git;
use onethy_protocol::v2::{
    CreatePtyRequestV2, CreateSessionRequestV2, CursorPage, DataEnvelope, EventEnvelopeV2,
    FsEntryV2, LocationEnvelope, LocationPublicRef, MigrationStatusV2,
    ModelRef, PageCursor, PermissionReplyRequestV2, PromptRequestV2, PtyConnectTokenResponse,
    ScheduleInfoV2, ServerCapabilities, ServerInfoResponse, ServerPaths, UpdatePtyRequestV2,
    ProjectTimeV2,
};
use serde_json::{json, Value};
use std::convert::Infallible;
use std::fs;
use std::path::{Path as FsPath, PathBuf};
use std::time::Duration;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;

pub fn v2_router() -> Router<AppState> {
    Router::new()
        // Boot, SSE, migration, health
        .route("/api/info", get(api_info))
        .route("/api/event", get(api_event))
        .route("/api/experimental/migration/v1", get(migration_v1))
        // Location, project, worktree, config
        .route("/api/location", get(location_get))
        .route("/api/location/reload", post(location_reload))
        .route("/api/project", get(project_list))
        .route("/api/project/:id", patch(project_update).delete(project_delete))
        .route("/api/worktree", get(worktree_list).post(worktree_create).delete(worktree_remove))
        .route("/api/worktree/refresh", post(worktree_refresh))
        .route("/api/config", get(config_v2_get).put(crate::put_config))
        .route("/api/config/shell", get(config_shells))
        .route("/api/experimental/config", patch(config_v2_patch))
        .route("/api/debug/location", get(debug_locations).delete(debug_location_reset))
        .route("/api/pair", post(server_pair))
        // Providers, models, integrations, credentials
        .route("/api/provider", get(provider_list))
        .route("/api/provider/:id", get(provider_get))
        .route("/api/model", get(model_list))
        .route("/api/model/default", get(model_default))
        .route("/api/integration", get(integration_list))
        .route("/api/integration/:id", get(integration_get))
        .route("/api/integration/:id/connect/key", post(integration_connect_key))
        .route("/api/integration/:id/connect/oauth", post(integration_oauth_start))
        .route(
            "/api/integration/:id/connect/oauth/:attempt_id",
            get(integration_oauth_status).delete(integration_oauth_cancel),
        )
        .route(
            "/api/integration/:id/connect/oauth/:attempt_id/complete",
            post(integration_oauth_complete),
        )
        .route("/api/credential", get(credential_list).post(credential_create))
        .route("/api/credential/:id", patch(credential_update).delete(credential_delete))
        .route("/api/credential/:id/activate", post(credential_activate))
        // Agents, commands, skills, plugins, mcp, references
        .route("/api/agent", get(agent_list))
        .route("/api/agent/:id", get(agent_get))
        .route("/api/command", get(command_list))
        .route("/api/skill", get(skill_list))
        .route("/api/plugin", get(plugin_list))
        .route("/api/plugin/check", post(plugin_check))
        .route("/api/plugin/update", post(plugin_update))
        .route("/api/reference", get(reference_list))
        .route("/api/mcp", get(mcp_list).post(crate::add_mcp))
        .route("/api/mcp/resource", get(mcp_resources))
        .route("/api/experimental/mcp/:server", put(mcp_upsert).delete(mcp_remove))
        .route("/api/experimental/mcp/:server/connect", post(mcp_connect))
        .route("/api/experimental/mcp/:server/disconnect", post(mcp_disconnect))
        .route("/api/experimental/client-mcp/token", post(mcp_client_token))
        .route("/api/experimental/client-mcp", get(mcp_client_ws))
        // Sessions, messages, prompt, permissions, forms
        .route("/api/session", get(session_list).post(session_create))
        .route("/api/session/active", get(session_active))
        .route("/api/experimental/session/stats", get(session_stats))
        .route("/api/experimental/session/import", post(session_import))
        .route("/api/experimental/session/:id/export", get(session_export))
        .route("/api/experimental/session/:id/log", get(session_log_sse))
        .route("/api/experimental/session/:id/wait", post(session_wait))
        .route(
            "/api/experimental/session/:id/review",
            get(session_review_list).put(session_review_decide),
        )
        .route(
            "/api/experimental/session/:id/terminal",
            get(persistent_pty_list).post(persistent_pty_create),
        )
        .route("/api/experimental/session/:id/terminal/read", get(persistent_pty_read))
        .route("/api/session/:id", get(session_get).patch(session_patch).delete(session_delete))
        .route("/api/session/:id/fork", post(session_fork))
        .route("/api/session/:id/move", post(session_move))
        .route("/api/session/:id/shell", post(session_shell))
        .route("/api/session/:id/synthetic", post(session_synthetic))
        .route("/api/session/:id/background", post(session_background))
        .route("/api/session/:id/environment", put(session_environment_put))
        .route("/api/session/:id/generate", post(session_generate))
        .route("/api/session/:id/agent", post(session_switch_agent))
        .route("/api/session/:id/model", post(session_switch_model))
        .route("/api/session/:id/prompt", post(session_prompt))
        .route("/api/session/:id/command", post(session_command))
        .route("/api/experimental/session/:id/skill", post(session_attach_skill))
        .route("/api/session/:id/interrupt", post(session_interrupt))
        .route("/api/session/:id/view", post(session_view))
        .route("/api/session/:id/compact", post(session_compact))
        .route("/api/session/:id/revert", axum::routing::delete(session_revert_clear))
        .route("/api/session/:id/revert/stage", post(session_revert_stage))
        .route("/api/session/:id/revert/commit", post(session_revert_commit))
        .route("/api/session/:id/diff", get(session_diff))
        .route("/api/session/:id/context", get(session_context))
        .route("/api/session/:id/inbox", get(session_inbox_list))
        .route(
            "/api/session/:id/inbox/:inbox_id",
            patch(session_inbox_update).delete(session_inbox_cancel),
        )
        .route("/api/session/:id/message", get(session_messages))
        .route("/api/session/:id/message/:msg_id", get(session_message_get))
        .route(
            "/api/experimental/session/:id/instructions/entries",
            get(session_instructions_list),
        )
        .route(
            "/api/experimental/session/:id/instructions/entries/:key",
            put(session_instructions_put).delete(session_instructions_delete),
        )
        .route("/api/session/:id/form", get(session_form_list).post(session_form_create))
        .route(
            "/api/session/:id/form/:form_id",
            get(session_form_get).delete(session_form_cancel),
        )
        .route("/api/session/:id/form/:form_id/reply", post(session_form_reply))
        .route("/api/form", get(form_list))
        // Permissions
        .route("/api/permission/request", get(permission_request_list))
        .route("/api/permission/saved", get(permission_saved_list))
        .route("/api/permission/saved/:id", patch(permission_saved_patch).delete(permission_saved_delete))
        .route(
            "/api/session/:id/permission",
            get(permission_session_list).post(session_permission_create),
        )
        .route("/api/session/:id/permission/:req_id", get(session_permission_get))
        .route("/api/session/:id/permission/:req_id/reply", post(permission_reply))
        // Filesystem & VCS & Git
        .route("/api/fs/list", get(fs_list))
        .route("/api/fs/find", get(fs_find))
        .route("/api/fs/read/*path", get(fs_read))
        .route("/api/experimental/fs/write", post(fs_write))
        .route("/api/experimental/fs/mkdir", post(fs_mkdir))
        .route("/api/experimental/fs/watch", post(fs_watch_start).delete(fs_watch_stop))
        .route("/api/vcs", get(vcs_get))
        .route("/api/vcs/init", post(vcs_init))
        .route("/api/vcs/base", get(vcs_base))
        .route("/api/vcs/status", get(vcs_status))
        .route("/api/vcs/branch", get(vcs_branch))
        .route("/api/vcs/diff", get(vcs_diff))
        .route("/api/experimental/git/summary", get(git_summary))
        .route("/api/experimental/git/diff", get(git_diff))
        .route("/api/experimental/git/log", get(git_log))
        .route("/api/experimental/git/commit", get(git_commit_get).post(git_commit))
        .route("/api/experimental/git/branches", get(git_branches))
        .route("/api/experimental/git/stashes", get(git_stashes))
        .route("/api/experimental/git/remotes", get(git_remotes))
        .route("/api/experimental/git/stage", post(git_stage))
        .route("/api/experimental/git/unstage", post(git_unstage))
        .route("/api/experimental/git/discard", post(git_discard))
        .route("/api/experimental/git/commit/undo", post(git_commit_undo))
        .route("/api/experimental/git/fetch", post(git_fetch))
        .route("/api/experimental/git/pull", post(git_pull))
        .route("/api/experimental/git/push", post(git_push))
        .route("/api/experimental/git/branch/checkout", post(git_branch_checkout))
        .route("/api/experimental/git/branch/delete", post(git_branch_delete))
        .route("/api/experimental/git/branch/rename", post(git_branch_rename))
        .route("/api/experimental/git/branch/merge", post(git_branch_merge))
        .route("/api/experimental/git/stash/save", post(git_stash_save))
        .route("/api/experimental/git/stash/apply", post(git_stash_apply))
        .route("/api/experimental/git/stash/pop", post(git_stash_pop))
        .route("/api/experimental/git/stash/drop", post(git_stash_drop))
        .route("/api/experimental/git/remote/add", post(git_remote_add))
        .route("/api/experimental/git/remote/remove", post(git_remote_remove))
        .route("/api/experimental/git/clone", post(git_clone))
        // PTY, Persistent PTY, Terminals, Shell
        .route("/api/pty", get(pty_list).post(pty_create))
        .route("/api/pty/:id", get(pty_get).put(pty_update).delete(pty_delete))
        .route("/api/pty/:id/connect-token", post(pty_connect_token))
        .route("/api/pty/:id/connect", get(pty_connect_ws))
        .route("/api/experimental/persistent-pty/handoff", post(persistent_pty_handoff))
        .route("/api/experimental/persistent-pty/shutdown", post(persistent_pty_shutdown))
        .route(
            "/api/experimental/persistent-pty/:id",
            get(persistent_pty_get)
                .put(persistent_pty_update)
                .delete(persistent_pty_remove),
        )
        .route("/api/experimental/persistent-pty/:id/snapshot", get(persistent_pty_snapshot))
        .route(
            "/api/experimental/persistent-pty/:id/connect-token",
            post(persistent_pty_connect_token),
        )
        .route("/api/experimental/persistent-pty/:id/connect", get(pty_connect_ws))
        .route("/api/experimental/terminals", get(terminals_inventory))
        .route("/api/experimental/terminals/profiles", get(terminal_profiles))
        .route("/api/shell", get(shell_list).post(shell_create))
        .route("/api/shell/:id", get(shell_get).delete(shell_remove))
        .route("/api/shell/:id/output", get(shell_output))
        // Schedules (Automations), Memory, Usage, WebSearch, Voice, Generate, Media
        .route("/api/experimental/schedule", get(schedule_list).post(schedule_create))
        .route("/api/experimental/schedule/:id", get(schedule_get).delete(schedule_delete))
        .route("/api/experimental/schedule/:id/pause", post(schedule_pause))
        .route("/api/experimental/schedule/:id/resume", post(schedule_resume))
        .route("/api/experimental/memory", get(memory_v2_get).put(memory_v2_put))
        .route("/api/experimental/usage/limits", get(usage_limits))
        .route("/api/websearch/provider", get(websearch_providers))
        .route("/api/websearch", post(websearch_run))
        .route("/api/experimental/voice/models", get(voice_models))
        .route("/api/experimental/voice/session", post(voice_session))
        .route("/api/experimental/generate", post(generate_text))
        .route("/api/experimental/generate/text", post(generate_text))
        .route("/api/experimental/generate/image", post(generate_image))
        .route("/api/experimental/generate/decisions", post(generate_decisions))
        .route("/api/experimental/media/:hash", get(media_get))
        .route("/api/experimental/logs", get(logs_read).delete(logs_clear))
        .route("/api/experimental/logs/export", post(logs_export))
        .route("/api/experimental/logs/stream", get(logs_stream_sse))
        .route("/api/experimental/ssh/hosts", get(ssh_hosts))
        .route("/api/experimental/ssh/tunnels", get(ssh_tunnels))
        .route("/api/experimental/ssh/connect", post(ssh_connect))
        .route("/api/experimental/ssh/disconnect", post(ssh_disconnect))
        .route("/api/experimental/desktop/pick-directory", post(desktop_pick_directory))
        .route("/api/experimental/desktop/pick-files", post(desktop_pick_files))
        .route("/api/experimental/desktop/open-path", post(desktop_open_path))
        .route("/api/experimental/desktop/reveal-path", post(desktop_reveal_path))
        .route("/api/experimental/desktop/check-updates", get(desktop_check_updates))
        .route("/api/experimental/desktop/download-update", post(desktop_download_update))
        .route("/api/experimental/desktop/notify", post(desktop_notify))
        .route("/api/experimental/desktop/register-deeplink", post(desktop_register_deeplink))
}

fn tagged_error(
    status: StatusCode,
    tag: &str,
    id_fields: &[(&str, &str)],
    message: impl Into<String>,
) -> Response {
    ApiError::tagged(status, tag, id_fields, message).into_response()
}

fn parse_query_params(raw_query: Option<&str>) -> Vec<(String, String)> {
    let Some(q) = raw_query else {
        return Vec::new();
    };
    url::form_urlencoded::parse(q.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn query_param<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn extract_directory(headers: &HeaderMap, raw_query: Option<&str>) -> String {
    if let Some(raw_hdr) = headers.get("x-opencode-directory").and_then(|v| v.to_str().ok()) {
        if let Ok(decoded) = url::form_urlencoded::parse(format!("d={raw_hdr}").as_bytes())
            .next()
            .map(|(_, v)| v.into_owned())
            .ok_or(())
        {
            if !decoded.trim().is_empty() {
                return decoded;
            }
        }
    }
    let params = parse_query_params(raw_query);
    if let Some(dir) = query_param(&params, "location[directory]")
        .or_else(|| query_param(&params, "directory"))
    {
        if !dir.trim().is_empty() {
            return dir.to_string();
        }
    }
    default_workspace_dir()
}

fn default_workspace_dir() -> String {
    std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".to_string())
}

fn loc_env<T: serde::Serialize>(directory: &str, data: T) -> Json<LocationEnvelope<T>> {
    Json(LocationEnvelope {
        location: LocationPublicRef {
            directory: directory.to_string(),
        },
        data,
    })
}

async fn worktree_refresh(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> StatusCode {
    let dir = extract_directory(&headers, q.as_deref());
    let output = git::git_run_simple(
        FsPath::new(&dir),
        &["worktree".into(), "list".into(), "--porcelain".into()],
    )
    .await
    .unwrap_or_default();
    state
        .engine
        .emit_v2("worktree.updated", Some(&dir), json!({ "output": output }));
    StatusCode::NO_CONTENT
}

async fn debug_location_reset(State(state): State<AppState>) -> StatusCode {
    state.engine.invalidate_discovery_cache();
    StatusCode::NO_CONTENT
}

async fn plugin_update(State(state): State<AppState>) -> StatusCode {
    state.engine.invalidate_discovery_cache();
    state.engine.refresh_catalog_background();
    state.engine.emit_v2("plugin.updated", None, json!({}));
    StatusCode::NO_CONTENT
}

async fn reference_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let params = parse_query_params(q.as_deref());
    let filter = query_param(&params, "query")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let ws_path = FsPath::new(&dir);
    let mut items: Vec<Value> = Vec::new();

    for a in state.engine.agents_v2(Some(ws_path)) {
        let candidate = format!("@{}", a.id);
        if filter.is_empty()
            || a.id.to_ascii_lowercase().contains(&filter)
            || a.name.to_ascii_lowercase().contains(&filter)
        {
            items.push(json!({
                "id": candidate,
                "kind": "agent",
                "name": a.name,
                "description": a.description,
                "value": a.id
            }));
        }
    }
    for s in state.engine.skills_v2(Some(ws_path)) {
        if filter.is_empty()
            || s.name.to_ascii_lowercase().contains(&filter)
            || s.description
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase()
                .contains(&filter)
        {
            items.push(json!({
                "id": format!("skill:{}", s.name),
                "kind": "skill",
                "name": s.name,
                "description": s.description,
                "value": s.name
            }));
        }
    }
    for c in state.engine.commands_v2(Some(ws_path)) {
        if filter.is_empty() || c.name.to_ascii_lowercase().contains(&filter) {
            items.push(json!({
                "id": format!("/{}", c.name),
                "kind": "command",
                "name": c.name,
                "description": c.description,
                "value": c.name
            }));
        }
    }
    if items.len() < 60 {
        if let Ok(entries) = fs::read_dir(ws_path) {
            for entry in entries.flatten() {
                if items.len() >= 60 {
                    break;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with('.') || name == "target" || name == "node_modules" {
                    continue;
                }
                if filter.is_empty() || name.to_ascii_lowercase().contains(&filter) {
                    let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
                    items.push(json!({
                        "id": name,
                        "kind": if is_dir { "directory" } else { "file" },
                        "name": name,
                        "description": if is_dir { "Workspace directory" } else { "Workspace file" },
                        "value": entry.path().to_string_lossy()
                    }));
                }
            }
        }
    }
    items.truncate(60);
    loc_env(&dir, items)
}

async fn session_background(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let Some(mut s) = state.engine.get_session_v2(&id)? else {
        return Ok(tagged_error(
            StatusCode::NOT_FOUND,
            "SessionNotFoundError",
            &[("sessionID", &id)],
            format!("Session not found: {id}"),
        ));
    };
    let mut meta = s
        .metadata
        .take()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    meta.insert("background".to_string(), json!(true));
    s.metadata = Some(Value::Object(meta));
    s.time.updated = onethy_storage::v2_store::now_ms();
    state.engine.store.put_session_v2(&s)?;
    state.engine.emit_v2(
        "session.updated",
        Some(&s.location.directory),
        serde_json::to_value(&s).unwrap_or_default(),
    );
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn session_attach_skill(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Response, ApiError> {
    let Some(s) = state.engine.get_session_v2(&id)? else {
        return Ok(tagged_error(
            StatusCode::NOT_FOUND,
            "SessionNotFoundError",
            &[("sessionID", &id)],
            format!("Session not found: {id}"),
        ));
    };
    let skill_name = body
        .get("skill")
        .or_else(|| body.get("name"))
        .or_else(|| body.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let ws = FsPath::new(&s.location.directory);
    let Some(skill) = state
        .engine
        .skills_v2(Some(ws))
        .into_iter()
        .find(|sk| sk.name == skill_name)
    else {
        return Ok(tagged_error(
            StatusCode::NOT_FOUND,
            "SkillNotFoundError",
            &[("skill", skill_name)],
            format!("Skill not found: {skill_name}"),
        ));
    };
    let _ = state.engine.store.put_session_instruction(
        &id,
        &format!("skill:{}", skill.name),
        &skill.content,
    );
    state.engine.emit_v2(
        "session.skill.loaded",
        Some(&s.location.directory),
        json!({ "sessionID": id, "skill": skill.name }),
    );
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn persistent_pty_shutdown(State(state): State<AppState>) -> StatusCode {
    let stopped = state.engine.pty().shutdown_all().await;
    state
        .engine
        .emit_v2("pty.shutdown", None, json!({ "stopped": stopped }));
    StatusCode::NO_CONTENT
}

async fn usage_limits(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, state.engine.usage_limits_v2())
}

async fn api_info(headers: HeaderMap) -> Json<ServerInfoResponse> {
    let host_hdr = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("127.0.0.1:4096");
    Json(ServerInfoResponse {
        version: env!("CARGO_PKG_VERSION").to_string(),
        pid: std::process::id(),
        hostname: "local".to_string(),
        urls: vec![format!("http://{host_hdr}")],
        paths: ServerPaths {
            tmp: std::env::temp_dir().to_string_lossy().to_string(),
        },
        capabilities: ServerCapabilities {
            persistent_pty: true,
        },
    })
}

async fn migration_v1() -> Json<MigrationStatusV2> {
    Json(MigrationStatusV2 {
        status: "completed".to_string(),
    })
}

async fn api_event(
    State(state): State<AppState>,
    RawQuery(q): RawQuery,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let params = parse_query_params(q.as_deref());
    let filter_types: Vec<String> = params
        .into_iter()
        .filter(|(k, _)| k == "types")
        .map(|(_, v)| v)
        .collect();

    let hello = EventEnvelopeV2 {
        id: format!("evt_{}", uuid::Uuid::new_v4().simple()),
        event_type: "server.connected".to_string(),
        created: None,
        data: json!({}),
        location: None,
        metadata: None,
    };
    let initial = stream::once(async move {
        let txt = serde_json::to_string(&hello).unwrap_or_else(|_| "{}".to_string());
        Ok::<Event, Infallible>(Event::default().data(txt))
    });

    let rx = state.engine.subscribe_v2();
    tracing::debug!("[sse] Event stream client connected (filter={:?})", filter_types);
    let updates = BroadcastStream::new(rx).filter_map(move |item| {
        let allowed = &filter_types;
        match item {
            Ok(evt) if allowed.is_empty() || allowed.iter().any(|t| t == &evt.event_type) => {
                let txt = serde_json::to_string(&evt).ok()?;
                Some(Ok::<Event, Infallible>(Event::default().data(txt)))
            }
            _ => None,
        }
    });

    Sse::new(initial.chain(updates))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("heartbeat"))
}

async fn location_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    Json(state.engine.location_info_v2(&dir))
}

async fn project_list(State(state): State<AppState>, RawQuery(q): RawQuery) -> impl IntoResponse {
    let params = parse_query_params(q.as_deref());
    let include_archived = query_param(&params, "archived")
        .map(|v| v == "true")
        .unwrap_or(false);
    let mut projects = state.engine.projects_v2(&default_workspace_dir());
    if !include_archived {
        projects.retain(|p| p.time.archived.is_none());
    }
    Json(projects)
}

async fn project_update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let projects = state.engine.store.list_projects_v2().unwrap_or_default();
    if let Some(mut p) = projects.into_iter().find(|p| p.id == id) {
        if let Some(name) = body.get("name").and_then(Value::as_str) {
            p.name = Some(name.to_string());
        }
        if let Some(canonical) = body.get("canonical").and_then(Value::as_str) {
            p.canonical = canonical.to_string();
        }
        if let Some(icon) = body.get("icon") {
            p.icon = if icon.is_null() { None } else { Some(icon.clone()) };
        }
        if let Some(commands) = body.get("commands") {
            p.commands = if commands.is_null() {
                None
            } else {
                Some(commands.clone())
            };
        }
        if let Some(archived) = body.get("archived").and_then(Value::as_bool) {
            p.time.archived = archived.then(onethy_storage::v2_store::now_ms);
        }
        p.time.updated = onethy_storage::v2_store::now_ms();
        let _ = state.engine.store.upsert_project_v2(&p);
        tracing::info!("[project] Updated id={} archived={:?}", p.id, p.time.archived);
        state
            .engine
            .emit_v2("project.updated", None, serde_json::to_value(&p).unwrap_or_default());
        return Json(p).into_response();
    }
    tagged_error(
        StatusCode::NOT_FOUND,
        "ProjectNotFoundError",
        &[("projectID", &id)],
        format!("Project not found: {id}"),
    )
}

async fn project_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let projects = state.engine.store.list_projects_v2().unwrap_or_default();
    if let Some(mut p) = projects.into_iter().find(|p| p.id == id) {
        let now = onethy_storage::v2_store::now_ms();
        p.time.archived = Some(now);
        p.time.updated = now;
        let _ = state.engine.store.upsert_project_v2(&p);
        state
            .engine
            .emit_v2("project.updated", None, serde_json::to_value(&p).unwrap_or_default());
    }
    let sessions = state.engine.store.list_sessions_v2()?;
    for s in sessions {
        if s.project_id == id {
            let _ = state.engine.delete_session_v2(&s.id)?;
        }
    }
    tracing::info!("[project] Deleted/archived id={} and its sessions", id);
    Ok(StatusCode::NO_CONTENT)
}

async fn worktree_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let params = parse_query_params(q.as_deref());
    let project_id = query_param(&params, "projectID");
    let mut items: Vec<Value> = Vec::new();
    if let Some(pid) = project_id {
        if let Some(project) = state
            .engine
            .projects_v2(&dir)
            .into_iter()
            .find(|p| p.id == pid)
        {
            items.push(json!({ "directory": project.canonical }));
            for sandbox in project.sandboxes {
                if !sandbox.eq_ignore_ascii_case(&project.canonical) {
                    items.push(json!({ "directory": sandbox, "strategy": "git" }));
                }
            }
        }
    }
    Json(items)
}

async fn worktree_create(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let name = body.get("name").and_then(Value::as_str).unwrap_or("wt");
    let wt_dir = PathBuf::from(&dir).join(".onethy").join("worktrees").join(name);
    let _ = git::git_run_simple(
        FsPath::new(&dir),
        &["worktree".into(), "add".into(), wt_dir.to_string_lossy().into()],
    )
    .await;
    Json(json!({ "directory": wt_dir.to_string_lossy() }))
}

async fn worktree_remove(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(body): Json<Value>,
) -> StatusCode {
    let dir = extract_directory(&headers, q.as_deref());
    if let Some(target) = body.get("directory").and_then(Value::as_str) {
        let _ = git::git_run_simple(
            FsPath::new(&dir),
            &["worktree".into(), "remove".into(), target.into()],
        )
        .await;
    }
    StatusCode::NO_CONTENT
}

async fn config_v2_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    Json(state.engine.config_entries_v2(Some(&dir)))
}

async fn config_shells() -> impl IntoResponse {
    let shells = if cfg!(windows) {
        vec![
            json!({ "name": "PowerShell", "path": "powershell.exe", "acceptable": true }),
            json!({ "name": "Command Prompt", "path": "cmd.exe", "acceptable": true }),
        ]
    } else {
        vec![json!({ "name": "sh", "path": "/bin/sh", "acceptable": true })]
    };
    Json(shells)
}

async fn provider_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, state.engine.providers_v2())
}

async fn provider_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let found = state.engine.providers_v2().into_iter().find(|p| p.id == id);
    match found {
        Some(p) => loc_env(&dir, p).into_response(),
        None => tagged_error(
            StatusCode::NOT_FOUND,
            "ProviderNotFoundError",
            &[("providerID", &id)],
            format!("Provider not found: {id}"),
        ),
    }
}

async fn model_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let params = parse_query_params(q.as_deref());
    let model_type = query_param(&params, "types").or(Some("chat"));
    loc_env(&dir, state.engine.models_v2(model_type))
}

async fn model_default(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, state.engine.default_model_v2())
}

async fn integration_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, state.engine.integrations_v2())
}

async fn integration_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let found = state.engine.integrations_v2().into_iter().find(|i| i.id == id);
    match found {
        Some(i) => loc_env(&dir, i).into_response(),
        None => tagged_error(
            StatusCode::NOT_FOUND,
            "IntegrationNotFoundError",
            &[("integrationID", &id)],
            format!("Integration not found: {id}"),
        ),
    }
}

async fn integration_connect_key(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Response, ApiError> {
    let key = body
        .get("key")
        .or_else(|| body.get("apiKey"))
        .or_else(|| body.pointer("/value/key"))
        .or_else(|| body.get("token"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if key.is_empty() {
        return Ok(tagged_error(
            StatusCode::BAD_REQUEST,
            "InvalidRequestError",
            &[],
            "A chave de API é obrigatória",
        ));
    }
    let label = body.get("label").and_then(Value::as_str).map(ToString::to_string);
    state.engine.connect_integration_key(&id, key, label)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn credential_list(State(state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    let creds = state.engine.store.list_credentials()?;
    Ok(Json(DataEnvelope { data: creds }))
}

async fn credential_create(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let integration_id = body
        .get("integrationID")
        .and_then(Value::as_str)
        .unwrap_or("openai");
    let key = body
        .pointer("/value/key")
        .or_else(|| body.get("key"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let label = body.get("label").and_then(Value::as_str).map(ToString::to_string);
    let entry = state.engine.connect_integration_key(integration_id, key, label)?;
    Ok(Json(DataEnvelope { data: entry }))
}

async fn credential_update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<StatusCode, ApiError> {
    let label = body.get("label").and_then(Value::as_str).unwrap_or("");
    let ok = state.engine.store.update_credential_label(&id, label)?;
    if !ok {
        return Ok(StatusCode::NOT_FOUND);
    }
    state.engine.emit_v2("integration.updated", None, json!({}));
    state.engine.emit_v2("credential.updated", None, json!({}));
    Ok(StatusCode::NO_CONTENT)
}

async fn credential_activate(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let ok = state.engine.store.activate_credential(&id)?;
    if !ok {
        return Ok(StatusCode::NOT_FOUND);
    }
    state.engine.emit_v2("integration.updated", None, json!({}));
    state.engine.emit_v2("credential.updated", None, json!({}));
    state.engine.emit_v2("provider.updated", None, json!({}));
    state.engine.emit_v2("model.updated", None, json!({}));
    Ok(StatusCode::NO_CONTENT)
}

async fn credential_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let _ = state.engine.store.delete_credential(&id)?;
    state.engine.emit_v2("integration.updated", None, json!({}));
    state.engine.emit_v2("credential.updated", None, json!({}));
    state.engine.emit_v2("provider.updated", None, json!({}));
    state.engine.emit_v2("model.updated", None, json!({}));
    Ok(StatusCode::NO_CONTENT)
}

async fn agent_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, state.engine.agents_v2(Some(FsPath::new(&dir))))
}

async fn agent_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let found = state
        .engine
        .agents_v2(Some(FsPath::new(&dir)))
        .into_iter()
        .find(|a| a.id == id);
    match found {
        Some(a) => loc_env(&dir, a).into_response(),
        None => tagged_error(
            StatusCode::NOT_FOUND,
            "AgentNotFoundError",
            &[("agentID", &id)],
            format!("Agent not found: {id}"),
        ),
    }
}

async fn command_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, state.engine.commands_v2(Some(FsPath::new(&dir))))
}

async fn skill_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, state.engine.skills_v2(Some(FsPath::new(&dir))))
}

async fn plugin_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, state.engine.plugins_v2(Some(FsPath::new(&dir))))
}

async fn plugin_check(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, Vec::<Value>::new())
}

async fn mcp_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, state.engine.mcp_servers_v2(Some(FsPath::new(&dir))))
}

async fn mcp_resources(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, state.engine.mcp_resources_v2().await)
}

async fn session_list(
    State(state): State<AppState>,
    RawQuery(q): RawQuery,
) -> Result<impl IntoResponse, ApiError> {
    let params = parse_query_params(q.as_deref());
    let limit = query_param(&params, "limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(120);
    let archived = query_param(&params, "archived").map(|v| v == "true");
    let parent_filter = query_param(&params, "parentID");
    let search = query_param(&params, "search");
    let data = state
        .engine
        .list_sessions_v2(archived, parent_filter, search, limit)?;
    Ok(Json(CursorPage {
        data,
        cursor: PageCursor::default(),
    }))
}

async fn session_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(req): Json<CreateSessionRequestV2>,
) -> Result<impl IntoResponse, ApiError> {
    let dir = extract_directory(&headers, q.as_deref());
    let created = state.engine.create_session_v2(&dir, req)?;
    Ok(Json(DataEnvelope { data: created }))
}

async fn session_active(State(state): State<AppState>) -> impl IntoResponse {
    Json(DataEnvelope {
        data: state.engine.active_sessions_v2(),
    })
}

async fn session_stats(State(state): State<AppState>) -> impl IntoResponse {
    let sessions = state.engine.list_sessions_v2(None, None, None, 500).unwrap_or_default();
    let total_cost: f64 = sessions.iter().map(|s| s.cost).sum();
    Json(DataEnvelope {
        data: json!({
            "sessions": sessions.len(),
            "totalCost": total_cost,
            "tools": {}
        }),
    })
}

async fn session_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let Some(s) = state.engine.get_session_v2(&id)? else {
        return Ok(tagged_error(
            StatusCode::NOT_FOUND,
            "SessionNotFoundError",
            &[("sessionID", &id)],
            format!("Session not found: {id}"),
        ));
    };
    Ok(Json(DataEnvelope { data: s }).into_response())
}

async fn session_patch(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Response, ApiError> {
    let Some(mut s) = state.engine.get_session_v2(&id)? else {
        return Ok(tagged_error(
            StatusCode::NOT_FOUND,
            "SessionNotFoundError",
            &[("sessionID", &id)],
            format!("Session not found: {id}"),
        ));
    };
    if let Some(title) = body.get("title").and_then(Value::as_str) {
        s.title = Some(title.to_string());
        state.engine.emit_v2(
            "session.renamed",
            Some(&s.location.directory),
            json!({ "sessionID": id, "title": title }),
        );
    }
    if let Some(meta) = body.get("metadata") {
        s.metadata = if meta.is_null() { None } else { Some(meta.clone()) };
    }
    if let Some(perms) = body.get("permissions") {
        if let Ok(parsed) = serde_json::from_value(perms.clone()) {
            s.permissions = Some(parsed);
        }
    }
    if let Some(archived) = body.get("archived").and_then(Value::as_bool) {
        s.time.archived = archived.then(onethy_storage::v2_store::now_ms);
        state.engine.emit_v2(
            if archived { "session.archived" } else { "session.unarchived" },
            Some(&s.location.directory),
            json!({ "sessionID": id }),
        );
    }
    s.time.updated = onethy_storage::v2_store::now_ms();
    state.engine.store.put_session_v2(&s)?;
    state.engine.emit_v2(
        "session.updated",
        Some(&s.location.directory),
        serde_json::to_value(&s).unwrap_or_default(),
    );
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn session_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    tracing::info!("[session] DELETE /api/session/{}", id);
    let _ = state.engine.delete_session_v2(&id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn session_switch_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<StatusCode, ApiError> {
    let agent = body
        .get("agent")
        .or_else(|| body.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("omni")
        .to_string();
    let _ = state.engine.switch_session_agent_v2(&id, agent)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn session_switch_model(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Response, ApiError> {
    let model_val = body.get("model").cloned().unwrap_or(body);
    let mut model: ModelRef = match serde_json::from_value(model_val) {
        Ok(m) => m,
        Err(err) => {
            return Ok(tagged_error(
                StatusCode::BAD_REQUEST,
                "InvalidRequestError",
                &[],
                format!("Invalid model payload: {err}"),
            ));
        }
    };
    model.variant = model
        .variant
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let _ = state.engine.switch_session_model_v2(&id, model)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn session_prompt(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<PromptRequestV2>,
) -> Result<impl IntoResponse, ApiError> {
    let item = state.engine.prompt_v2(&id, req)?;
    Ok(Json(DataEnvelope { data: item }))
}

async fn session_command(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let cmd = body.get("command").and_then(Value::as_str).unwrap_or("");
    let args = body.get("arguments").and_then(Value::as_str).unwrap_or("");
    let text = format!("/{cmd} {args}").trim().to_string();
    let item = state.engine.prompt_v2(
        &id,
        PromptRequestV2 {
            text,
            ..Default::default()
        },
    )?;
    Ok(Json(DataEnvelope { data: item }))
}

async fn session_interrupt(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> StatusCode {
    state.engine.interrupt_session_v2(&id);
    StatusCode::NO_CONTENT
}

async fn session_diff(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let dir = state
        .engine
        .get_session_v2(&id)?
        .map(|s| s.location.directory)
        .unwrap_or_else(default_workspace_dir);
    let diffs = git::vcs_diff(FsPath::new(&dir), "working", None).await;
    Ok(Json(DataEnvelope { data: diffs }))
}

async fn session_messages(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    if state.engine.get_session_v2(&id)?.is_none() {
        return Ok(tagged_error(
            StatusCode::NOT_FOUND,
            "SessionNotFoundError",
            &[("sessionID", &id)],
            format!("Session not found: {id}"),
        ));
    }
    let data = state.engine.list_messages_v2(&id)?;
    Ok(Json(CursorPage {
        data,
        cursor: PageCursor::default(),
    })
    .into_response())
}

async fn session_message_get(
    State(state): State<AppState>,
    Path((id, msg_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    let msgs = state.engine.list_messages_v2(&id)?;
    let found = msgs.into_iter().find(|m| {
        let mid = match m {
            onethy_protocol::v2::PublicSessionMessage::User { id, .. }
            | onethy_protocol::v2::PublicSessionMessage::Assistant { id, .. }
            | onethy_protocol::v2::PublicSessionMessage::Idle { id, .. }
            | onethy_protocol::v2::PublicSessionMessage::AgentSwitched { id, .. }
            | onethy_protocol::v2::PublicSessionMessage::ModelSwitched { id, .. }
            | onethy_protocol::v2::PublicSessionMessage::System { id, .. }
            | onethy_protocol::v2::PublicSessionMessage::Synthetic { id, .. }
            | onethy_protocol::v2::PublicSessionMessage::Skill { id, .. } => id,
        };
        mid == &msg_id
    });
    match found {
        Some(m) => Ok(Json(DataEnvelope { data: m }).into_response()),
        None => Ok(tagged_error(
            StatusCode::NOT_FOUND,
            "MessageNotFoundError",
            &[("sessionID", &id), ("messageID", &msg_id)],
            format!("Message not found: {msg_id}"),
        )),
    }
}

async fn session_instructions_list(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let map = state.engine.store.list_session_instructions(&id)?;
    Ok(Json(DataEnvelope { data: map }))
}

async fn session_instructions_put(
    State(state): State<AppState>,
    Path((id, key)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Result<StatusCode, ApiError> {
    let text = body.get("text").and_then(Value::as_str).unwrap_or("");
    state.engine.store.put_session_instruction(&id, &key, text)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn session_instructions_delete(
    State(state): State<AppState>,
    Path((id, key)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let _ = state.engine.store.delete_session_instruction(&id, &key)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn permission_request_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, state.engine.list_pending_permissions_v2())
}

async fn permission_session_list(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let filtered: Vec<_> = state
        .engine
        .list_pending_permissions_v2()
        .into_iter()
        .filter(|p| p.session_id == id)
        .collect();
    Json(DataEnvelope { data: filtered })
}

async fn permission_reply(
    State(state): State<AppState>,
    Path((id, req_id)): Path<(String, String)>,
    Json(req): Json<PermissionReplyRequestV2>,
) -> Result<StatusCode, ApiError> {
    state
        .engine
        .reply_permission_v2(&id, &req_id, req.decision, req.message)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn permission_saved_list(State(state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    let list = state.engine.store.list_saved_permissions()?;
    Ok(Json(DataEnvelope { data: list }))
}

async fn permission_saved_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let _ = state.engine.store.delete_saved_permission(&id)?;
    Ok(StatusCode::NO_CONTENT)
}

fn safe_join_dir(base: &str, rel: &str) -> Option<PathBuf> {
    let root = FsPath::new(base);
    let candidate = if rel.trim().is_empty() || rel == "." {
        root.to_path_buf()
    } else if FsPath::new(rel).is_absolute() {
        PathBuf::from(rel)
    } else {
        root.join(rel)
    };
    if let (Ok(cr), Ok(cc)) = (root.canonicalize(), candidate.canonicalize()) {
        if cc.starts_with(&cr) {
            return Some(cc);
        }
        return None;
    }
    Some(candidate)
}

async fn fs_list(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let params = parse_query_params(q.as_deref());
    let rel = query_param(&params, "path").unwrap_or("");
    let Some(target) = safe_join_dir(&dir, rel) else {
        return loc_env(&dir, Vec::<FsEntryV2>::new());
    };
    let mut entries = Vec::new();
    if let Ok(rd) = fs::read_dir(&target) {
        let base_canon = FsPath::new(&dir).canonicalize().unwrap_or_else(|_| PathBuf::from(&dir));
        for entry in rd.flatten() {
            let p = entry.path();
            let entry_type = if p.is_dir() { "directory" } else { "file" };
            let shown = p
                .strip_prefix(&base_canon)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            entries.push(FsEntryV2 {
                path: shown,
                entry_type: entry_type.to_string(),
            });
        }
    }
    entries.sort_by(|a, b| a.entry_type.cmp(&b.entry_type).then(a.path.cmp(&b.path)));
    loc_env(&dir, entries)
}

async fn fs_find(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let params = parse_query_params(q.as_deref());
    let needle = query_param(&params, "query").unwrap_or("").to_lowercase();
    let kind_filter = query_param(&params, "type");
    let limit = query_param(&params, "limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(100);

    let mut matches = Vec::new();
    let root = FsPath::new(&dir).canonicalize().unwrap_or_else(|_| PathBuf::from(&dir));
    for entry in ignore::WalkBuilder::new(&root).build().flatten() {
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let et = if is_dir { "directory" } else { "file" };
        if let Some(filter) = kind_filter {
            if filter != et {
                continue;
            }
        }
        let rel = entry
            .path()
            .strip_prefix(&root)
            .unwrap_or(entry.path())
            .to_string_lossy()
            .replace('\\', "/");
        if rel.is_empty() {
            continue;
        }
        if needle.is_empty() || rel.to_lowercase().contains(&needle) {
            matches.push(FsEntryV2 {
                path: rel,
                entry_type: et.to_string(),
            });
            if matches.len() >= limit {
                break;
            }
        }
    }
    loc_env(&dir, matches)
}

async fn fs_read(
    Path(raw_path): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let decoded = url::form_urlencoded::parse(format!("p={raw_path}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or(raw_path);
    let Some(target) = safe_join_dir(&dir, decoded.trim_start_matches('/')) else {
        return tagged_error(
            StatusCode::FORBIDDEN,
            "ForbiddenError",
            &[],
            format!("Forbidden path: {decoded}"),
        );
    };
    let Ok(bytes) = fs::read(&target) else {
        return tagged_error(
            StatusCode::NOT_FOUND,
            "FileNotFoundError",
            &[("path", &decoded)],
            format!("File not found: {decoded}"),
        );
    };
    let mime = guess_mime(&target);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "no-cache, no-transform")
        .body(Body::from(bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn fs_write(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let rel = body.get("path").and_then(Value::as_str).unwrap_or("");
    let content = body.get("content").and_then(Value::as_str).unwrap_or("");
    let Some(target) = safe_join_dir(&dir, rel) else {
        return StatusCode::FORBIDDEN;
    };
    if let Some(parent) = target.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if fs::write(target, content).is_ok() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

async fn fs_mkdir(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(body): Json<Value>,
) -> StatusCode {
    let dir = extract_directory(&headers, q.as_deref());
    let rel = body.get("path").and_then(Value::as_str).unwrap_or("");
    let Some(target) = safe_join_dir(&dir, rel) else {
        return StatusCode::FORBIDDEN;
    };
    if fs::create_dir_all(target).is_ok() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

async fn vcs_get(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, git::vcs_info(FsPath::new(&dir)).await)
}

async fn vcs_init(headers: HeaderMap, RawQuery(q): RawQuery) -> StatusCode {
    let dir = extract_directory(&headers, q.as_deref());
    if git::vcs_init(FsPath::new(&dir)).await.is_ok() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

async fn vcs_base(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, git::vcs_base(FsPath::new(&dir)).await)
}

async fn vcs_status(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, git::vcs_status(FsPath::new(&dir)).await)
}

async fn vcs_branch(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let params = parse_query_params(q.as_deref());
    let search = query_param(&params, "search");
    let limit = query_param(&params, "limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(50);
    loc_env(&dir, git::vcs_branches(FsPath::new(&dir), search, limit).await)
}

async fn vcs_diff(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let params = parse_query_params(q.as_deref());
    let mode = query_param(&params, "mode").unwrap_or("working");
    let base = query_param(&params, "base");
    loc_env(&dir, git::vcs_diff(FsPath::new(&dir), mode, base).await)
}

async fn git_summary(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, git::git_summary(FsPath::new(&dir)).await)
}

async fn git_diff(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let params = parse_query_params(q.as_deref());
    let path = query_param(&params, "path").unwrap_or("");
    let staged = query_param(&params, "staged") == Some("true");
    loc_env(&dir, git::git_diff_file(FsPath::new(&dir), path, staged).await)
}

async fn git_log(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let params = parse_query_params(q.as_deref());
    let limit = query_param(&params, "limit").and_then(|s| s.parse().ok()).unwrap_or(40);
    loc_env(&dir, git::git_log(FsPath::new(&dir), limit).await)
}

async fn git_branches(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, git::git_branches_detailed(FsPath::new(&dir)).await)
}

async fn git_stashes(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, git::git_stashes(FsPath::new(&dir)).await)
}

async fn git_remotes(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, git::git_remotes(FsPath::new(&dir)).await)
}

async fn run_git_post(dir: &str, args: Vec<String>) -> Response {
    match git::git_run_simple(FsPath::new(dir), &args).await {
        Ok(out) => loc_env(dir, json!({ "ok": true, "output": out })).into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response(),
    }
}

async fn git_stage(headers: HeaderMap, RawQuery(q): RawQuery, Json(b): Json<Value>) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let mut args = vec!["add".into(), "--".into()];
    if let Some(paths) = b.get("paths").and_then(Value::as_array) {
        for p in paths {
            if let Some(s) = p.as_str() {
                args.push(s.to_string());
            }
        }
    } else if let Some(p) = b.get("path").and_then(Value::as_str) {
        args.push(p.to_string());
    } else {
        args.push(".".into());
    }
    run_git_post(&dir, args).await
}

async fn git_unstage(headers: HeaderMap, RawQuery(q): RawQuery, Json(b): Json<Value>) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let mut args = vec!["restore".into(), "--staged".into(), "--".into()];
    if let Some(p) = b.get("path").and_then(Value::as_str) {
        args.push(p.to_string());
    } else {
        args.push(".".into());
    }
    run_git_post(&dir, args).await
}

async fn git_discard(headers: HeaderMap, RawQuery(q): RawQuery, Json(b): Json<Value>) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let p = b.get("path").and_then(Value::as_str).unwrap_or(".");
    run_git_post(&dir, vec!["checkout".into(), "--".into(), p.into()]).await
}

async fn git_commit(headers: HeaderMap, RawQuery(q): RawQuery, Json(b): Json<Value>) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let msg = b.get("message").and_then(Value::as_str).unwrap_or("chore: update");
    run_git_post(&dir, vec!["commit".into(), "-m".into(), msg.into()]).await
}

async fn git_commit_undo(headers: HeaderMap, RawQuery(q): RawQuery) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    run_git_post(&dir, vec!["reset".into(), "--soft".into(), "HEAD~1".into()]).await
}

async fn git_fetch(headers: HeaderMap, RawQuery(q): RawQuery) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    run_git_post(&dir, vec!["fetch".into()]).await
}

async fn git_pull(headers: HeaderMap, RawQuery(q): RawQuery) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    run_git_post(&dir, vec!["pull".into()]).await
}

async fn git_push(headers: HeaderMap, RawQuery(q): RawQuery) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    run_git_post(&dir, vec!["push".into()]).await
}

async fn git_branch_checkout(headers: HeaderMap, RawQuery(q): RawQuery, Json(b): Json<Value>) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let name = b.get("name").and_then(Value::as_str).unwrap_or("main");
    let create = b.get("create").and_then(Value::as_bool).unwrap_or(false);
    let args = if create {
        vec!["checkout".into(), "-b".into(), name.into()]
    } else {
        vec!["checkout".into(), name.into()]
    };
    run_git_post(&dir, args).await
}

async fn git_branch_delete(headers: HeaderMap, RawQuery(q): RawQuery, Json(b): Json<Value>) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let name = b.get("name").and_then(Value::as_str).unwrap_or("");
    run_git_post(&dir, vec!["branch".into(), "-d".into(), name.into()]).await
}

async fn git_branch_rename(headers: HeaderMap, RawQuery(q): RawQuery, Json(b): Json<Value>) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let from = b.get("from").and_then(Value::as_str).unwrap_or("");
    let to = b.get("to").and_then(Value::as_str).unwrap_or("");
    run_git_post(&dir, vec!["branch".into(), "-m".into(), from.into(), to.into()]).await
}

async fn git_branch_merge(headers: HeaderMap, RawQuery(q): RawQuery, Json(b): Json<Value>) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let name = b.get("name").and_then(Value::as_str).unwrap_or("");
    run_git_post(&dir, vec!["merge".into(), name.into()]).await
}

async fn git_stash_save(headers: HeaderMap, RawQuery(q): RawQuery, Json(b): Json<Value>) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let msg = b.get("message").and_then(Value::as_str).unwrap_or("WIP");
    run_git_post(&dir, vec!["stash".into(), "push".into(), "-m".into(), msg.into()]).await
}

async fn git_stash_apply(headers: HeaderMap, RawQuery(q): RawQuery) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    run_git_post(&dir, vec!["stash".into(), "apply".into()]).await
}

async fn git_stash_pop(headers: HeaderMap, RawQuery(q): RawQuery) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    run_git_post(&dir, vec!["stash".into(), "pop".into()]).await
}

async fn git_stash_drop(headers: HeaderMap, RawQuery(q): RawQuery) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    run_git_post(&dir, vec!["stash".into(), "drop".into()]).await
}

async fn git_remote_add(headers: HeaderMap, RawQuery(q): RawQuery, Json(b): Json<Value>) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let name = b.get("name").and_then(Value::as_str).unwrap_or("origin");
    let url = b.get("url").and_then(Value::as_str).unwrap_or("");
    run_git_post(&dir, vec!["remote".into(), "add".into(), name.into(), url.into()]).await
}

async fn git_remote_remove(headers: HeaderMap, RawQuery(q): RawQuery, Json(b): Json<Value>) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let name = b.get("name").and_then(Value::as_str).unwrap_or("");
    run_git_post(&dir, vec!["remote".into(), "remove".into(), name.into()]).await
}

async fn git_clone(headers: HeaderMap, RawQuery(q): RawQuery, Json(b): Json<Value>) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let url = b.get("url").and_then(Value::as_str).unwrap_or("");
    run_git_post(&dir, vec!["clone".into(), url.into()]).await
}

async fn pty_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, state.engine.pty().list())
}

async fn pty_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(req): Json<CreatePtyRequestV2>,
) -> Result<impl IntoResponse, ApiError> {
    let dir = extract_directory(&headers, q.as_deref());
    let info = state.engine.pty().spawn(FsPath::new(&dir), req)?;
    Ok(loc_env(&dir, info))
}

async fn pty_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    match state.engine.pty().get(&id) {
        Some(p) => loc_env(&dir, p).into_response(),
        None => tagged_error(
            StatusCode::NOT_FOUND,
            "PtyNotFoundError",
            &[("ptyID", &id)],
            format!("PTY not found: {id}"),
        ),
    }
}

async fn pty_update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(req): Json<UpdatePtyRequestV2>,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    match state.engine.pty().update(&id, req) {
        Some(p) => loc_env(&dir, p).into_response(),
        None => tagged_error(
            StatusCode::NOT_FOUND,
            "PtyNotFoundError",
            &[("ptyID", &id)],
            format!("PTY not found: {id}"),
        ),
    }
}

async fn pty_delete(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    if state.engine.pty().delete(&id).await {
        StatusCode::NO_CONTENT.into_response()
    } else {
        tagged_error(
            StatusCode::NOT_FOUND,
            "PtyNotFoundError",
            &[("ptyID", &id)],
            format!("PTY not found: {id}"),
        )
    }
}

async fn pty_connect_token(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    match state.engine.pty().mint_token(&id) {
        Some(ticket) => loc_env(
            &dir,
            PtyConnectTokenResponse {
                ticket,
                expires_in: 60,
            },
        )
        .into_response(),
        None => tagged_error(
            StatusCode::NOT_FOUND,
            "PtyNotFoundError",
            &[("ptyID", &id)],
            format!("PTY not found: {id}"),
        ),
    }
}

async fn pty_connect_ws(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(q): RawQuery,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    let params = parse_query_params(q.as_deref());
    if let Some(ticket) = query_param(&params, "ticket") {
        let _ = state.engine.pty().validate_token(&id, ticket);
    }
    let cursor = query_param(&params, "cursor")
        .and_then(|s| s.parse::<isize>().ok())
        .unwrap_or(0);
    ws.on_upgrade(move |socket| handle_pty_ws(socket, state, id, cursor))
}

async fn handle_pty_ws(mut socket: WebSocket, state: AppState, id: String, cursor: isize) {
    let pty = state.engine.pty();
    let Some((replay, end_cursor, mut rx)) = pty.attach(&id, cursor) else {
        let _ = socket.close().await;
        return;
    };

    for chunk in replay.chunks(65_536) {
        let text = String::from_utf8_lossy(chunk).to_string();
        if socket.send(WsMessage::Text(text)).await.is_err() {
            return;
        }
    }

    let meta_json = json!({ "cursor": end_cursor }).to_string();
    let mut meta_frame = Vec::with_capacity(1 + meta_json.len());
    meta_frame.push(0x00);
    meta_frame.extend_from_slice(meta_json.as_bytes());
    if socket.send(WsMessage::Binary(meta_frame)).await.is_err() {
        return;
    }

    loop {
        tokio::select! {
            chunk = rx.recv() => {
                match chunk {
                    Ok(bytes) => {
                        let text = String::from_utf8_lossy(&bytes).to_string();
                        if socket.send(WsMessage::Text(text)).await.is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            inbound = socket.recv() => {
                match inbound {
                    Some(Ok(WsMessage::Text(text))) => {
                        let _ = pty.write_bytes(&id, text.as_bytes()).await;
                    }
                    Some(Ok(WsMessage::Binary(bytes))) => {
                        let _ = pty.write_bytes(&id, &bytes).await;
                    }
                    _ => break,
                }
            }
        }
    }
}

async fn terminals_inventory(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let ptys: Vec<Value> = state
        .engine
        .pty()
        .list()
        .into_iter()
        .map(|p| json!({ "location": { "directory": dir }, "info": p }))
        .collect();
    Json(DataEnvelope {
        data: json!({
            "ptys": ptys,
            "persistentPtys": [],
            "shells": []
        }),
    })
}

async fn terminal_profiles() -> impl IntoResponse {
    let profiles = if cfg!(windows) {
        vec![
            json!({ "id": "powershell", "label": "PowerShell", "command": "powershell.exe", "args": [], "isDefault": true }),
            json!({ "id": "cmd", "label": "Command Prompt", "command": "cmd.exe", "args": [], "isDefault": false }),
        ]
    } else {
        vec![json!({ "id": "sh", "label": "Shell", "command": "/bin/sh", "args": [], "isDefault": true })]
    };
    Json(DataEnvelope { data: profiles })
}

async fn schedule_list(State(state): State<AppState>, RawQuery(q): RawQuery) -> impl IntoResponse {
    let params = parse_query_params(q.as_deref());
    let sid = query_param(&params, "sessionID");
    Json(DataEnvelope {
        data: state.engine.list_schedules_v2(sid),
    })
}

async fn schedule_create(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let now = onethy_storage::v2_store::now_ms();
    let when = body
        .get("when")
        .cloned()
        .unwrap_or_else(|| json!({ "type": "every", "ms": 3600000 }));
    let next = onethy_core::scheduler::compute_next_due(&when, now);
    let item = ScheduleInfoV2 {
        id: format!("sch_{}", uuid::Uuid::new_v4().simple()),
        session_id: body.get("sessionID").and_then(Value::as_str).map(ToString::to_string),
        name: body.get("name").and_then(Value::as_str).map(ToString::to_string),
        when,
        tz: body.get("tz").and_then(Value::as_str).unwrap_or("UTC").to_string(),
        action: body.get("action").cloned(),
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
    state.engine.store.put_schedule(&item)?;
    Ok(Json(DataEnvelope { data: item }))
}

async fn schedule_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let found = state.engine.list_schedules_v2(None).into_iter().find(|s| s.id == id);
    match found {
        Some(s) => Json(DataEnvelope { data: s }).into_response(),
        None => tagged_error(
            StatusCode::NOT_FOUND,
            "ScheduleNotFoundError",
            &[("scheduleID", &id)],
            format!("Schedule not found: {id}"),
        ),
    }
}

async fn schedule_pause(State(state): State<AppState>, Path(id): Path<String>) -> Result<Response, ApiError> {
    if let Some(mut s) = state.engine.list_schedules_v2(None).into_iter().find(|s| s.id == id) {
        s.status = "paused".to_string();
        state.engine.store.put_schedule(&s)?;
        return Ok(Json(DataEnvelope { data: s }).into_response());
    }
    Ok(tagged_error(
        StatusCode::NOT_FOUND,
        "ScheduleNotFoundError",
        &[("scheduleID", &id)],
        format!("Schedule not found: {id}"),
    ))
}

async fn schedule_resume(State(state): State<AppState>, Path(id): Path<String>) -> Result<Response, ApiError> {
    if let Some(mut s) = state.engine.list_schedules_v2(None).into_iter().find(|s| s.id == id) {
        s.status = "active".to_string();
        state.engine.store.put_schedule(&s)?;
        return Ok(Json(DataEnvelope { data: s }).into_response());
    }
    Ok(tagged_error(
        StatusCode::NOT_FOUND,
        "ScheduleNotFoundError",
        &[("scheduleID", &id)],
        format!("Schedule not found: {id}"),
    ))
}

async fn schedule_delete(State(state): State<AppState>, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    let _ = state.engine.store.delete_schedule(&id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn memory_v2_get(State(state): State<AppState>) -> impl IntoResponse {
    let docs = state.engine.memory_list().unwrap_or_default();
    let mut files: Vec<Value> = Vec::new();
    for d in docs {
        if let Ok(Some(full)) = state.engine.memory_read(&d.name) {
            files.push(json!({
                "id": d.name,
                "name": d.name,
                "exists": true,
                "content": full.content,
            }));
        }
    }
    Json(json!({ "files": files }))
}

async fn memory_v2_put(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    if let (Some(name), Some(content)) = (
        body.get("name").and_then(Value::as_str),
        body.get("content").and_then(Value::as_str),
    ) {
        let _ = state.engine.memory_write(name, content)?;
        return Ok(Json(json!({ "name": name, "exists": true })));
    }
    let mut last_name = String::new();
    if let Some(map) = body.as_object() {
        for (name, val) in map {
            if let Some(content) = val.as_str() {
                let _ = state.engine.memory_write(name, content)?;
                last_name = name.clone();
            }
        }
    }
    Ok(Json(json!({ "name": last_name, "exists": true })))
}

async fn websearch_providers(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, vec![json!({ "id": "duckduckgo", "name": "DuckDuckGo (Rust)", "active": true })])
}

async fn integration_oauth_start(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    match state
        .engine
        .oauth()
        .start_device_flow(std::sync::Arc::clone(&state.engine), &id)
        .await
    {
        Ok(val) => loc_env(&dir, val).into_response(),
        Err(err) => tagged_error(StatusCode::BAD_REQUEST, "InvalidRequestError", &[], err),
    }
}

async fn integration_oauth_complete(
    State(state): State<AppState>,
    Path((id, attempt_id)): Path<(String, String)>,
    body: Option<Json<Value>>,
) -> Response {
    let code = body
        .and_then(|Json(v)| v.get("code").and_then(Value::as_str).map(ToString::to_string));
    match state
        .engine
        .oauth()
        .complete_manual(std::sync::Arc::clone(&state.engine), &attempt_id, code)
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(err) if err == "not_found" => tagged_error(
            StatusCode::NOT_FOUND,
            "IntegrationAttemptNotFoundError",
            &[("integrationID", &id), ("attemptID", &attempt_id)],
            format!("OAuth attempt not found: {attempt_id}"),
        ),
        Err(err) => tagged_error(StatusCode::BAD_REQUEST, "InvalidRequestError", &[], err),
    }
}

async fn integration_oauth_status(
    State(state): State<AppState>,
    Path((id, attempt_id)): Path<(String, String)>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    match state.engine.oauth().get_status(&attempt_id) {
        Some(val) => loc_env(&dir, val).into_response(),
        None => tagged_error(
            StatusCode::NOT_FOUND,
            "IntegrationAttemptNotFoundError",
            &[("integrationID", &id), ("attemptID", &attempt_id)],
            format!("OAuth attempt not found: {attempt_id}"),
        ),
    }
}

async fn integration_oauth_cancel(
    State(state): State<AppState>,
    Path((_id, attempt_id)): Path<(String, String)>,
) -> StatusCode {
    let _ = state.engine.oauth().cancel(&attempt_id);
    StatusCode::NO_CONTENT
}

async fn session_fork(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let forked = state.engine.fork_session_v2(&id)?;
    Ok(Json(DataEnvelope { data: forked }))
}

async fn session_move(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<StatusCode, ApiError> {
    let dir = body
        .get("directory")
        .and_then(Value::as_str)
        .unwrap_or(".")
        .to_string();
    let _ = state.engine.move_session_v2(&id, dir)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn session_shell(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let command = body.get("command").and_then(Value::as_str).unwrap_or("");
    let item = state.engine.prompt_v2(
        &id,
        PromptRequestV2 {
            text: format!("/shell {command}"),
            ..Default::default()
        },
    )?;
    Ok(Json(DataEnvelope { data: item }))
}

async fn session_synthetic(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let text = body.get("text").and_then(Value::as_str).unwrap_or("").to_string();
    let desc = body.get("description").and_then(Value::as_str).map(ToString::to_string);
    let now = onethy_storage::v2_store::now_ms();
    let msg = onethy_protocol::v2::PublicSessionMessage::Synthetic {
        id: format!("msg_{}", uuid::Uuid::new_v4().simple()),
        text: text.clone(),
        description: desc.clone(),
        time: onethy_protocol::v2::MessageTimeV2 {
            created: now,
            streamed: None,
            completed: Some(now),
        },
    };
    state.engine.store.append_message_v2(&id, &msg)?;
    state.engine.emit_v2(
        "session.synthetic",
        None,
        json!({ "sessionID": id, "text": text, "description": desc }),
    );
    Ok(Json(DataEnvelope { data: msg }))
}

async fn session_export(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let exported = state.engine.export_session_v2(&id)?;
    Ok(Json(DataEnvelope { data: exported }))
}

async fn session_import(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let imported = state.engine.import_session_v2(body)?;
    Ok(Json(DataEnvelope { data: imported }))
}

async fn form_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, state.engine.list_forms_v2(None))
}

async fn session_form_list(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    Json(DataEnvelope {
        data: state.engine.list_forms_v2(Some(&id)),
    })
}

async fn session_form_create(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let question = body
        .get("question")
        .or_else(|| body.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("Input required");
    let options: Vec<String> = body
        .get("options")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let (form, _rx) = state.engine.create_form_v2(&id, question, options);
    Json(DataEnvelope { data: form })
}

async fn session_form_get(
    State(state): State<AppState>,
    Path((id, form_id)): Path<(String, String)>,
) -> Response {
    let found = state
        .engine
        .list_forms_v2(Some(&id))
        .into_iter()
        .find(|f| f.get("id").and_then(Value::as_str) == Some(form_id.as_str()));
    match found {
        Some(f) => Json(DataEnvelope { data: f }).into_response(),
        None => tagged_error(
            StatusCode::NOT_FOUND,
            "FormNotFoundError",
            &[("id", &form_id)],
            format!("Form not found: {form_id}"),
        ),
    }
}

async fn session_form_reply(
    State(state): State<AppState>,
    Path((id, form_id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Result<StatusCode, ApiError> {
    let answer = body.get("answer").cloned().unwrap_or(body);
    state.engine.reply_form_v2(&id, &form_id, answer)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn session_form_cancel(
    State(state): State<AppState>,
    Path((id, form_id)): Path<(String, String)>,
) -> StatusCode {
    let _ = state.engine.cancel_form_v2(&id, &form_id);
    StatusCode::NO_CONTENT
}

async fn websearch_run(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(body): Json<Value>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let query = body.get("query").and_then(Value::as_str).unwrap_or("");
    let Ok(client) = reqwest::Client::builder()
        .http1_only()
        .timeout(Duration::from_secs(15))
        .user_agent("Mozilla/5.0 OnethyCode-Rust")
        .build()
    else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "http client init failed" })),
        )
            .into_response();
    };
    let text = match client
        .get("https://lite.duckduckgo.com/lite/")
        .query(&[("q", query)])
        .send()
        .await
    {
        Ok(resp) => resp.text().await.unwrap_or_default(),
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };
    let results = parse_ddg_lite_results(&text, 10);
    loc_env(
        &dir,
        json!({
            "providerID": "duckduckgo",
            "query": query,
            "results": results,
        }),
    )
    .into_response()
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    decode_html_entities(&out)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn decode_html_entities(input: &str) -> String {
    let mut s = input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&nbsp;", " ");
    if let Ok(num_re) = regex::Regex::new(r"&#(\d+);") {
        s = num_re
            .replace_all(&s, |caps: &regex::Captures<'_>| {
                caps[1]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string())
                    .unwrap_or_default()
            })
            .into_owned();
    }
    if let Ok(hex_re) = regex::Regex::new(r"&#x([0-9a-fA-F]+);") {
        s = hex_re
            .replace_all(&s, |caps: &regex::Captures<'_>| {
                u32::from_str_radix(&caps[1], 16)
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string())
                    .unwrap_or_default()
            })
            .into_owned();
    }
    s
}

fn unwrap_ddg_url(raw_href: &str) -> String {
    let href = decode_html_entities(raw_href.trim());
    let normalized = if href.starts_with("//") {
        format!("https:{href}")
    } else if href.starts_with("/l/?") {
        format!("https://duckduckgo.com{href}")
    } else {
        href
    };
    if let Ok(parsed) = url::Url::parse(&normalized) {
        if parsed.path().starts_with("/l/") {
            for (k, v) in parsed.query_pairs() {
                if k == "uddg" && !v.trim().is_empty() {
                    return v.into_owned();
                }
            }
        }
    }
    normalized
}

pub fn parse_ddg_lite_results(html: &str, max_results: usize) -> Vec<Value> {
    let link_re = regex::Regex::new(
        r#"(?is)<a\b[^>]*class=['"][^'"]*result-link[^'"]*['"][^>]*href=['"]([^'"]+)['"][^>]*>(.*?)</a>"#,
    )
    .expect("ddg link regex");
    let link_re_alt = regex::Regex::new(
        r#"(?is)<a\b[^>]*href=['"]([^'"]+)['"][^>]*class=['"][^'"]*result-link[^'"]*['"][^>]*>(.*?)</a>"#,
    )
    .expect("ddg alt link regex");
    let snippet_re = regex::Regex::new(
        r#"(?is)<td\b[^>]*class=['"][^'"]*result-snippet[^'"]*['"][^>]*>(.*?)</td>"#,
    )
    .expect("ddg snippet regex");
    let fallback_re = regex::Regex::new(
        r#"(?is)<a\b[^>]*rel=['"]nofollow['"][^>]*href=['"]((?:https?:|//|/l/\?)[^'"]+)['"][^>]*>(.*?)</a>"#,
    )
    .expect("ddg fallback regex");

    let mut links: Vec<(String, String)> = link_re
        .captures_iter(html)
        .chain(link_re_alt.captures_iter(html))
        .map(|cap| (unwrap_ddg_url(&cap[1]), strip_html_tags(&cap[2])))
        .filter(|(u, t)| !u.is_empty() && !t.is_empty())
        .collect();
    if links.is_empty() {
        links = fallback_re
            .captures_iter(html)
            .map(|cap| (unwrap_ddg_url(&cap[1]), strip_html_tags(&cap[2])))
            .filter(|(u, t)| (u.starts_with("http://") || u.starts_with("https://")) && !t.is_empty())
            .collect();
    }
    let snippets: Vec<String> = snippet_re
        .captures_iter(html)
        .map(|cap| strip_html_tags(&cap[1]))
        .collect();

    links
        .into_iter()
        .enumerate()
        .take(max_results)
        .map(|(i, (url, title))| {
            let content = snippets.get(i).cloned().unwrap_or_default();
            json!({
                "url": url,
                "title": title,
                "content": content,
                "snippet": content,
                "time": {},
            })
        })
        .collect()
}

async fn config_v2_patch(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<StatusCode, ApiError> {
    state.engine.patch_config_v2(&body)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn debug_locations(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    Json(vec![LocationPublicRef { directory: dir }])
}

async fn server_pair() -> impl IntoResponse {
    let code = format!("{:06}", (onethy_storage::v2_store::now_ms().unsigned_abs() % 1_000_000));
    let expires_at = onethy_storage::v2_store::now_ms() + 300_000;
    Json(json!({ "code": code, "expiresAt": expires_at }))
}

async fn mcp_upsert(
    State(state): State<AppState>,
    Path(server): Path<String>,
    Json(body): Json<Value>,
) -> Result<StatusCode, ApiError> {
    state.engine.upsert_mcp_v2(&server, &body).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn mcp_remove(
    State(state): State<AppState>,
    Path(server): Path<String>,
) -> Result<StatusCode, ApiError> {
    let _ = state.engine.remove_mcp_v2(&server)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn mcp_connect(
    State(state): State<AppState>,
    Path(server): Path<String>,
) -> Result<StatusCode, ApiError> {
    let _ = state.engine.set_mcp_connected_v2(&server, true).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn mcp_disconnect(
    State(state): State<AppState>,
    Path(server): Path<String>,
) -> Result<StatusCode, ApiError> {
    let _ = state.engine.set_mcp_connected_v2(&server, false).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn mcp_client_token(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let ticket = format!("mcp_{}", uuid::Uuid::new_v4().simple());
    loc_env(
        &dir,
        PtyConnectTokenResponse {
            ticket,
            expires_in: 60,
        },
    )
}

async fn session_view(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.engine.mark_session_viewed_v2(&id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn session_compact(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<Value>>,
) -> Result<impl IntoResponse, ApiError> {
    let payload = body.map(|Json(v)| v).unwrap_or_else(|| json!({}));
    let req_id = payload.get("id").and_then(Value::as_str).map(ToString::to_string);
    let delivery = payload.get("delivery").and_then(Value::as_str).map(ToString::to_string);
    let item = state.engine.compact_session_v2(&id, req_id, delivery)?;
    Ok(Json(DataEnvelope { data: item }))
}

async fn session_revert_stage(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let msg_id = body
        .get("messageID")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let restore_files = body.get("files").and_then(Value::as_bool).unwrap_or(false);
    let revert = state.engine.stage_revert_v2(&id, msg_id, restore_files)?;
    Ok(Json(DataEnvelope { data: revert }))
}

async fn session_revert_commit(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.engine.commit_revert_v2(&id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn session_revert_clear(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.engine.clear_revert_v2(&id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn session_context(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let msgs = state.engine.session_context_v2(&id)?;
    Ok(Json(DataEnvelope { data: msgs }))
}

async fn session_inbox_list(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    Json(DataEnvelope {
        data: state.engine.list_inbox_v2(&id),
    })
}

async fn session_inbox_update(
    State(state): State<AppState>,
    Path((id, inbox_id)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> StatusCode {
    let delivery = body.get("delivery").and_then(Value::as_str).unwrap_or("steer");
    let _ = state.engine.update_inbox_v2(&id, &inbox_id, delivery);
    StatusCode::NO_CONTENT
}

async fn session_inbox_cancel(
    State(state): State<AppState>,
    Path((id, inbox_id)): Path<(String, String)>,
) -> StatusCode {
    state.engine.cancel_inbox_v2(&id, &inbox_id);
    StatusCode::NO_CONTENT
}

async fn session_environment_put(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> StatusCode {
    let env_map = body
        .get("env")
        .unwrap_or(&body)
        .as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();
    state.engine.set_session_env_v2(&id, env_map);
    StatusCode::NO_CONTENT
}

async fn session_generate(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let prompt = body.get("prompt").and_then(Value::as_str).unwrap_or("");
    let text = state.engine.generate_text_v2(prompt, None, Some(&id)).await?;
    Ok(Json(DataEnvelope {
        data: json!({ "text": text }),
    }))
}

async fn session_review_list(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    Json(DataEnvelope {
        data: state.engine.list_session_reviews_v2(&id),
    })
}

async fn session_review_decide(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let file = body.get("file").and_then(Value::as_str).unwrap_or("");
    let status = body.get("status").and_then(Value::as_str).unwrap_or("keep");
    let item = state.engine.decide_session_review_v2(&id, file, status);
    Json(DataEnvelope { data: item })
}

async fn session_log_sse(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(q): RawQuery,
) -> Response {
    match state.engine.get_session_v2(&id) {
        Ok(Some(_)) => {}
        Ok(None) => {
            return tagged_error(
                StatusCode::NOT_FOUND,
                "SessionNotFoundError",
                &[("sessionID", &id)],
                format!("Session not found: {id}"),
            );
        }
        Err(e) => return ApiError::from(e).into_response(),
    }
    let params = parse_query_params(q.as_deref());
    let after = query_param(&params, "after")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let follow = query_param(&params, "follow")
        .map(|s| !matches!(s.to_ascii_lowercase().as_str(), "false" | "0" | "no"))
        .unwrap_or(true);

    // Subscribe BEFORE snapshotting so no live events are missed between replay and follow.
    let rx = state.engine.subscribe_v2();
    let messages = state.engine.list_messages_v2(&id).unwrap_or_default();
    let mut initial_items: Vec<Result<Event, Infallible>> = Vec::new();
    let mut last_seq = 0u64;
    for (idx, msg) in messages.into_iter().enumerate() {
        let seq = (idx as u64) + 1;
        last_seq = seq;
        if seq <= after {
            continue;
        }
        let payload = json!({
            "type": "session.message",
            "seq": seq,
            "sessionID": id,
            "data": msg,
        });
        initial_items.push(Ok(Event::default().data(payload.to_string())));
    }
    initial_items.push(Ok(Event::default().data(json!({ "type": "synced" }).to_string())));

    let replay = stream::iter(initial_items);
    let sid_filter = id.clone();
    let live_seq = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(last_seq));
    let live = BroadcastStream::new(rx).filter_map(move |item| {
        if !follow {
            return None;
        }
        let evt = item.ok()?;
        if evt.data.get("sessionID").and_then(Value::as_str) != Some(sid_filter.as_str()) {
            return None;
        }
        let seq = live_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let payload = json!({
            "id": evt.id,
            "type": evt.event_type,
            "seq": seq,
            "created": evt.created,
            "data": evt.data,
        });
        Some(Ok::<Event, Infallible>(Event::default().data(payload.to_string())))
    });

    if follow {
        Sse::new(replay.chain(live))
            .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("heartbeat"))
            .into_response()
    } else {
        Sse::new(replay).into_response()
    }
}

async fn session_wait(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> StatusCode {
    state.engine.wait_session_idle_v2(&id).await;
    StatusCode::NO_CONTENT
}

async fn permission_saved_patch(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Response, ApiError> {
    let ok = state.engine.store.update_saved_permission(&id, &body)?;
    Ok(if ok {
        StatusCode::NO_CONTENT.into_response()
    } else {
        tagged_error(
            StatusCode::NOT_FOUND,
            "PermissionSavedNotFoundError",
            &[("id", &id)],
            format!("Saved permission not found: {id}"),
        )
    })
}

async fn session_permission_create(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let action = body.get("action").and_then(Value::as_str).unwrap_or("bash").to_string();
    let resources: Vec<String> = body
        .get("resources")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(ToString::to_string).collect())
        .unwrap_or_default();
    let req = onethy_protocol::v2::PermissionRequestV2 {
        id: format!("perm_{}", uuid::Uuid::new_v4().simple()),
        session_id: id,
        action,
        resources,
        save: None,
        metadata: body.get("metadata").cloned(),
        source: body.get("source").cloned(),
        message: body.get("message").and_then(Value::as_str).map(ToString::to_string),
    };
    state.engine.emit_v2(
        "permission.asked",
        None,
        serde_json::to_value(&req).unwrap_or_default(),
    );
    Json(DataEnvelope { data: req })
}

async fn session_permission_get(
    State(state): State<AppState>,
    Path((id, req_id)): Path<(String, String)>,
) -> Response {
    let found = state
        .engine
        .list_pending_permissions_v2()
        .into_iter()
        .find(|p| p.session_id == id && p.id == req_id);
    match found {
        Some(p) => Json(DataEnvelope { data: p }).into_response(),
        None => tagged_error(
            StatusCode::NOT_FOUND,
            "PermissionNotFoundError",
            &[("requestID", &req_id)],
            format!("Permission request not found: {req_id}"),
        ),
    }
}

async fn git_commit_get(headers: HeaderMap, RawQuery(q): RawQuery) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let params = parse_query_params(q.as_deref());
    let hash = query_param(&params, "hash").unwrap_or("HEAD");
    match git::git_commit_detail(FsPath::new(&dir), hash).await {
        Ok(detail) => loc_env(&dir, detail).into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response(),
    }
}

async fn shell_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, state.engine.shells().list())
}

async fn shell_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(body): Json<Value>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let command = body.get("command").and_then(Value::as_str).unwrap_or("").to_string();
    let cwd = body.get("cwd").and_then(Value::as_str).map(ToString::to_string);
    let timeout = body.get("timeout").and_then(Value::as_u64);
    let metadata = body.get("metadata").cloned();
    match state
        .engine
        .shells()
        .create(FsPath::new(&dir), command, cwd, timeout, metadata)
        .await
    {
        Ok(info) => loc_env(&dir, info).into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response(),
    }
}

async fn shell_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    match state.engine.shells().get(&id) {
        Some(info) => loc_env(&dir, info).into_response(),
        None => tagged_error(
            StatusCode::NOT_FOUND,
            "ShellNotFoundError",
            &[("id", &id)],
            format!("Shell not found: {id}"),
        ),
    }
}

async fn shell_output(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let params = parse_query_params(q.as_deref());
    let cursor = query_param(&params, "cursor")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let limit = query_param(&params, "limit").and_then(|s| s.parse::<usize>().ok());
    match state.engine.shells().output(&id, cursor, limit) {
        Some(out) => loc_env(&dir, out).into_response(),
        None => tagged_error(
            StatusCode::NOT_FOUND,
            "ShellNotFoundError",
            &[("id", &id)],
            format!("Shell not found: {id}"),
        ),
    }
}

async fn shell_remove(State(state): State<AppState>, Path(id): Path<String>) -> StatusCode {
    let _ = state.engine.shells().remove(&id).await;
    StatusCode::NO_CONTENT
}

async fn persistent_pty_list(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    Json(DataEnvelope {
        data: state.engine.list_persistent_ptys_v2(&id),
    })
}

async fn persistent_pty_create(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let dir = extract_directory(&headers, q.as_deref());
    let info = state
        .engine
        .create_persistent_pty_v2(&id, FsPath::new(&dir), &body)?;
    Ok(Json(DataEnvelope { data: info }))
}

async fn persistent_pty_read(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let params = parse_query_params(q.as_deref());
    let lines = query_param(&params, "lines")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(24);
    Json(DataEnvelope {
        data: state.engine.read_persistent_pty_v2(&id, lines),
    })
}

async fn persistent_pty_handoff(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    Json(json!({ "handoff": state.engine.persistent_pty_handoff_v2(&dir) }))
}

async fn persistent_pty_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.engine.get_persistent_pty_v2(&id) {
        Some(info) => Json(DataEnvelope { data: info }).into_response(),
        None => tagged_error(
            StatusCode::NOT_FOUND,
            "PtyNotFoundError",
            &[("ptyID", &id)],
            format!("Persistent PTY not found: {id}"),
        ),
    }
}

async fn persistent_pty_update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let size = body
        .get("size")
        .and_then(|s| serde_json::from_value(s.clone()).ok());
    let title = body.get("title").and_then(Value::as_str).map(ToString::to_string);
    let _ = state.engine.pty().update(&id, UpdatePtyRequestV2 { title, size });
    match state.engine.get_persistent_pty_v2(&id) {
        Some(info) => Json(DataEnvelope { data: info }).into_response(),
        None => tagged_error(
            StatusCode::NOT_FOUND,
            "PtyNotFoundError",
            &[("ptyID", &id)],
            format!("Persistent PTY not found: {id}"),
        ),
    }
}

async fn persistent_pty_remove(State(state): State<AppState>, Path(id): Path<String>) -> StatusCode {
    let _ = state.engine.remove_persistent_pty_v2(&id).await;
    StatusCode::NO_CONTENT
}

async fn persistent_pty_snapshot(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.engine.snapshot_persistent_pty_v2(&id) {
        Some(snap) => Json(DataEnvelope { data: snap }).into_response(),
        None => tagged_error(
            StatusCode::NOT_FOUND,
            "PtyNotFoundError",
            &[("ptyID", &id)],
            format!("Persistent PTY not found: {id}"),
        ),
    }
}

async fn persistent_pty_connect_token(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    match state.engine.pty().mint_token(&id) {
        Some(ticket) => Json(DataEnvelope {
            data: PtyConnectTokenResponse {
                ticket,
                expires_in: 60,
            },
        })
        .into_response(),
        None => tagged_error(
            StatusCode::NOT_FOUND,
            "PtyNotFoundError",
            &[("ptyID", &id)],
            format!("Persistent PTY not found: {id}"),
        ),
    }
}

async fn voice_models(State(state): State<AppState>) -> impl IntoResponse {
    Json(DataEnvelope {
        data: state.engine.voice_models_v2(),
    })
}

async fn voice_session(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    let model = body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("gpt-4o-realtime-preview");
    let transport = body.get("transport").cloned().unwrap_or_else(|| json!({ "type": "websocket" }));
    let session_cfg = body.get("session");
    match state
        .engine
        .create_voice_session_v2(model, &transport, session_cfg)
        .await
    {
        Ok(data) => Json(DataEnvelope { data }).into_response(),
        Err((code, msg)) => {
            let status = StatusCode::from_u16(code).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
            (status, Json(json!({ "error": msg }))).into_response()
        }
    }
}

async fn generate_text(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let prompt = body.get("prompt").and_then(Value::as_str).unwrap_or("");
    let model_ref: Option<ModelRef> = body
        .get("model")
        .and_then(|m| serde_json::from_value(m.clone()).ok());
    let text = state.engine.generate_text_v2(prompt, model_ref, None).await?;
    Ok(Json(DataEnvelope {
        data: json!({ "text": text }),
    }))
}

async fn generate_image(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    let keys = state.engine.saved_keys_map();
    let requested_provider = body
        .get("model")
        .and_then(|m| m.get("providerID"))
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase);
    let requested_model = body
        .get("model")
        .and_then(|m| m.get("id"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty());
    let prompt = body.get("prompt").and_then(Value::as_str).unwrap_or("");
    if prompt.trim().is_empty() {
        return tagged_error(
            StatusCode::BAD_REQUEST,
            "InvalidRequestError",
            &[],
            "prompt is required for image generation",
        );
    }

    let lookup_key = |provider: &str, envs: &[&str]| -> Option<String> {
        keys.get(provider)
            .cloned()
            .or_else(|| envs.iter().find_map(|e| std::env::var(e).ok()))
            .filter(|k| !k.trim().is_empty())
    };
    let openai_key = lookup_key("openai", &["OPENAI_API_KEY"]);
    let google_key = lookup_key("google", &["GOOGLE_API_KEY", "GEMINI_API_KEY"])
        .or_else(|| lookup_key("gemini", &["GEMINI_API_KEY"]));
    let openrouter_key = lookup_key("openrouter", &["OPENROUTER_API_KEY"]);

    let chosen = match requested_provider.as_deref() {
        Some("google") | Some("gemini") => ("google", google_key.clone()),
        Some("openrouter") => ("openrouter", openrouter_key.clone()),
        Some("openai") => ("openai", openai_key.clone()),
        _ => {
            if openai_key.is_some() {
                ("openai", openai_key.clone())
            } else if google_key.is_some() {
                ("google", google_key.clone())
            } else {
                ("openrouter", openrouter_key.clone())
            }
        }
    };
    let (provider, Some(api_key)) = chosen else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "No API key configured for image generation (supported: openai, google/gemini, openrouter)"
            })),
        )
            .into_response();
    };

    let Ok(client) = reqwest::Client::builder()
        .http1_only()
        .timeout(Duration::from_secs(90))
        .build()
    else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "http client failed" })),
        )
            .into_response();
    };

    let aspect = body.get("aspect").and_then(Value::as_str);
    let size = body
        .get("size")
        .and_then(Value::as_str)
        .unwrap_or(match aspect {
            Some("16:9") | Some("4:3") | Some("3:2") => "1536x1024",
            Some("9:16") | Some("3:4") | Some("2:3") => "1024x1536",
            _ => "1024x1024",
        });

    let images: Vec<Value> = match provider {
        "openai" => {
            let model = requested_model.unwrap_or("gpt-image-1");
            let n = body.get("n").and_then(Value::as_u64).unwrap_or(1).clamp(1, 4);
            let resp = match client
                .post("https://api.openai.com/v1/images/generations")
                .bearer_auth(&api_key)
                .json(&json!({
                    "model": model,
                    "prompt": prompt,
                    "n": n,
                    "size": size,
                    "response_format": "b64_json"
                }))
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    return (
                        StatusCode::BAD_GATEWAY,
                        Json(json!({ "error": e.to_string() })),
                    )
                        .into_response();
                }
            };
            let status = resp.status();
            let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "error": format!("openai image api returned {status}: {val}") })),
                )
                    .into_response();
            }
            val.get("data")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|item| {
                            item.get("b64_json").and_then(Value::as_str).map(|b64| {
                                json!({
                                    "type": "image",
                                    "data": b64,
                                    "mime": "image/png",
                                    "base64": b64,
                                    "mimeType": "image/png",
                                })
                            })
                        })
                        .collect()
                })
                .unwrap_or_default()
        }
        "google" => {
            let model = requested_model.unwrap_or("gemini-2.0-flash-preview-image-generation");
            let url = format!(
                "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"
            );
            let resp = match client
                .post(&url)
                .query(&[("key", api_key.as_str())])
                .json(&json!({
                    "contents": [{ "parts": [{ "text": prompt }] }],
                    "generationConfig": { "responseModalities": ["IMAGE", "TEXT"] }
                }))
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    return (
                        StatusCode::BAD_GATEWAY,
                        Json(json!({ "error": e.to_string() })),
                    )
                        .into_response();
                }
            };
            let status = resp.status();
            let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "error": format!("google image api returned {status}: {val}") })),
                )
                    .into_response();
            }
            val.get("candidates")
                .and_then(Value::as_array)
                .map(|cands| {
                    cands
                        .iter()
                        .flat_map(|c| {
                            c.get("content")
                                .and_then(|ct| ct.get("parts"))
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default()
                        })
                        .filter_map(|part| {
                            let inline = part.get("inlineData")?;
                            let b64 = inline.get("data").and_then(Value::as_str)?;
                            let mime = inline
                                .get("mimeType")
                                .and_then(Value::as_str)
                                .unwrap_or("image/png");
                            Some(json!({
                                "type": "image",
                                "data": b64,
                                "mime": mime,
                                "base64": b64,
                                "mimeType": mime,
                            }))
                        })
                        .collect()
                })
                .unwrap_or_default()
        }
        _ => {
            let model = requested_model.unwrap_or("google/gemini-2.5-flash-image-preview");
            let resp = match client
                .post("https://openrouter.ai/api/v1/chat/completions")
                .bearer_auth(&api_key)
                .header("HTTP-Referer", "https://onethycode.local")
                .header("X-Title", "OnethyCode")
                .json(&json!({
                    "model": model,
                    "messages": [{ "role": "user", "content": prompt }],
                    "modalities": ["image", "text"]
                }))
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    return (
                        StatusCode::BAD_GATEWAY,
                        Json(json!({ "error": e.to_string() })),
                    )
                        .into_response();
                }
            };
            let status = resp.status();
            let val: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({ "error": format!("openrouter image api returned {status}: {val}") })),
                )
                    .into_response();
            }
            val.get("choices")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|ch| ch.get("message"))
                .and_then(|m| m.get("images"))
                .and_then(Value::as_array)
                .map(|imgs| {
                    imgs.iter()
                        .filter_map(|img| {
                            let url = img.get("image_url").and_then(|u| u.get("url")).and_then(Value::as_str)?;
                            let rest = url.strip_prefix("data:")?;
                            let (meta, b64) = rest.split_once(";base64,")?;
                            let mime = if meta.is_empty() { "image/png" } else { meta };
                            Some(json!({
                                "type": "image",
                                "data": b64,
                                "mime": mime,
                                "base64": b64,
                                "mimeType": mime,
                            }))
                        })
                        .collect()
                })
                .unwrap_or_default()
        }
    };

    Json(DataEnvelope {
        data: json!({ "images": images }),
    })
    .into_response()
}

async fn generate_decisions(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Response {
    match state.engine.generate_decisions_v2(&body).await {
        Ok(data) => Json(DataEnvelope { data }).into_response(),
        Err(msg) if msg.contains("questions") || msg.contains("question") => {
            tagged_error(StatusCode::BAD_REQUEST, "InvalidRequestError", &[], msg)
        }
        Err(msg) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "_tag": "ProviderRequestError", "message": msg })),
        )
            .into_response(),
    }
}

async fn media_get(Path(hash): Path<String>) -> Response {
    if hash.is_empty()
        || !hash
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        || hash.contains("..")
    {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid media hash" }))).into_response();
    }
    let data_dir = std::env::var("ONETHY_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            dirs::data_local_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join("onethycode")
        });
    let file_path = data_dir.join("media").join(&hash);
    match fs::read(&file_path) {
        Ok(bytes) => {
            let mime = guess_mime(&file_path);
            ([(header::CONTENT_TYPE, mime)], Body::from(bytes)).into_response()
        }
        Err(_) => (StatusCode::NOT_FOUND, Json(json!({ "error": "media not found" }))).into_response(),
    }
}

fn guess_mime(path: &FsPath) -> &'static str {
    match path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_lowercase)
        .as_deref()
    {
        Some("html") | Some("htm") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("wasm") => "application/wasm",
        Some("pdf") => "application/pdf",
        Some("md") | Some("txt") | Some("rs") | Some("ts") | Some("tsx") | Some("toml") => {
            "text/plain; charset=utf-8"
        }
        _ => "application/octet-stream",
    }
}

pub fn resolve_web_ui_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(env_dir) = std::env::var("ONETHY_WEB_UI_DIR") {
        candidates.push(PathBuf::from(env_dir));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("web-ui"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("web-ui"));
    }
    if let Some(local) = dirs::data_local_dir() {
        candidates.push(local.join("Programs").join("OnethyCode").join("web-ui"));
    }
    candidates
        .into_iter()
        .find(|dir| dir.join("index.html").is_file())
}

pub async fn noop_service_worker() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/javascript; charset=utf-8")],
        "self.addEventListener('install',()=>self.skipWaiting());self.addEventListener('activate',e=>e.waitUntil(self.clients.claim()));",
    )
}

async fn logs_read(RawQuery(q): RawQuery) -> impl IntoResponse {
    let params = parse_query_params(q.as_deref());
    let source = query_param(&params, "source");
    let level = query_param(&params, "level");
    let search = query_param(&params, "search");
    let lines = query_param(&params, "lines")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(250);
    let (file, items) = onethy_core::logging::hub().read(source, level, search, lines);
    Json(json!({ "file": file, "lines": items }))
}

async fn logs_export() -> Response {
    match onethy_core::logging::hub().export_bundle() {
        Ok(path) => Json(json!({ "path": path })).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": err })),
        )
            .into_response(),
    }
}

async fn logs_clear() -> StatusCode {
    onethy_core::logging::hub().clear();
    StatusCode::NO_CONTENT
}

async fn logs_stream_sse() -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = onethy_core::logging::hub().subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|item| match item {
        Ok(line) => Some(Ok::<Event, Infallible>(Event::default().data(line))),
        Err(_) => None,
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("heartbeat"))
}

pub async fn serve_web_asset(Path(file): Path<String>) -> Response {
    if file.is_empty()
        || file.contains("..")
        || file.contains('/')
        || file.contains('\\')
    {
        return (StatusCode::BAD_REQUEST, "invalid asset path").into_response();
    }
    let Some(web_ui_dir) = resolve_web_ui_dir() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let asset_path = web_ui_dir.join("_assets").join(&file);
    let Ok(bytes) = fs::read(&asset_path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = guess_mime(&asset_path);

    if file.starts_with("current-") && file.ends_with(".js") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            let sync_default_from = r#"setAutoApproveDefault(e){t(`permissions`,`autoApprove`,e)}"#;
            let sync_default_to = r#"setAutoApproveDefault(e){t(`permissions`,`autoApprove`,e),fetch("/api/experimental/config",{method:"PATCH",headers:{"Content-Type":"application/json"},body:JSON.stringify({permissionMode:e?"autopilot":"interactive"})}).catch(()=>{})}"#;
            let sync_default_from_dq = r#"setAutoApproveDefault(e){t("permissions","autoApprove",e)}"#;
            let sync_override_from = r#"setAutoApproveOverride(n,r){let i={...e.permissions?.autoApproveProjects};r===void 0?delete i[n]:i[n]=r,t(`permissions`,`autoApproveProjects`,it(i))}"#;
            let sync_override_to = r#"setAutoApproveOverride(n,r){let i={...e.permissions?.autoApproveProjects};r===void 0?delete i[n]:i[n]=r,t(`permissions`,`autoApproveProjects`,it(i)),typeof r=="boolean"&&fetch("/api/experimental/config",{method:"PATCH",headers:{"Content-Type":"application/json"},body:JSON.stringify({permissionMode:r?"autopilot":"interactive"})}).catch(()=>{})}"#;
            let patched = text
                .replace(sync_default_from, sync_default_to)
                .replace(sync_default_from_dq, sync_default_to)
                .replace(sync_override_from, sync_override_to);
            if patched.len() != text.len() {
                return (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "no-cache"),
                    ],
                    Body::from(patched),
                )
                    .into_response();
            }
        }
    }

    if file.starts_with("index-") && file.ends_with(".js") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            let patch = r#"platform:`web`,async openDirectoryPickerDialog(){const r=await fetch("/api/experimental/desktop/pick-directory",{method:"POST"});if(!r.ok)return null;const d=await r.json();return d.path||null},async openFilePickerDialog(o={}){const r=await fetch("/api/experimental/desktop/pick-files",{method:"POST"});if(!r.ok)return null;const d=await r.json();const paths=Array.isArray(d.paths)?d.paths:[];return o&&o.multiple?paths:(paths[0]||null)},openLink(u){if(!u)return;if(/^https?:|^mailto:/i.test(u)){window.open(u,"_blank","noopener,noreferrer");return}fetch("/api/experimental/desktop/open-path",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({path:u})})},async openPath(path,app){await fetch("/api/experimental/desktop/open-path",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({path,app})})},async revealPath(path){const r=await fetch("/api/experimental/desktop/reveal-path",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({path})});return r.ok},async notify(title,body){const r=await fetch("/api/experimental/desktop/notify",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({title,body})});return r.ok},async checkUpdate(){const r=await fetch("/api/experimental/desktop/check-updates");if(!r.ok)return null;return r.json()},async downloadUpdate(){const r=await fetch("/api/experimental/desktop/download-update",{method:"POST"});if(!r.ok)throw new Error("HTTP "+r.status);return r.json()},async readLogs(o={}){const p=new URLSearchParams();if(o.source)p.set("source",o.source);if(o.level)p.set("level",o.level);if(o.search)p.set("search",o.search);if(o.lines)p.set("lines",String(o.lines));const r=await fetch("/api/experimental/logs?"+p.toString());if(!r.ok)throw new Error("HTTP "+r.status);return r.json()},async exportDebugLogs(){const r=await fetch("/api/experimental/logs/export",{method:"POST"});if(!r.ok)throw new Error("HTTP "+r.status);const d=await r.json();return d.path},draftStore:"#;
            let mut patched = text
                .replace("platform:`web`,draftStore:", patch)
                .replace("platform:\"web\",draftStore:", patch);

            // Replace the fallback iframe browser tab with OnethyCode's full Native Browser UI.
            let browser_patterns = [
                (
                    "W(Ke,{get when(){return e.auxActiveTab()===`browser`}",
                    "W(Ke,{get when(){return e.auxActiveTab()===`terminal`}",
                    r#"W(Ke,{get when(){return e.auxActiveTab()===`browser`},get children(){const f=document.createElement("iframe");f.src="/api/browser/ui";f.title="OnethyCode Native Browser";f.style.cssText="width:100%;height:100%;border:0;flex:1;min-height:0;background:#050811;";return f}}),"#,
                ),
                (
                    "b(E,{get when(){return e.auxActiveTab()===`browser`}",
                    "b(E,{get when(){return e.auxActiveTab()===`terminal`}",
                    r#"b(E,{get when(){return e.auxActiveTab()===`browser`},get children(){const f=document.createElement("iframe");f.src="/api/browser/ui";f.title="OnethyCode Native Browser";f.style.cssText="width:100%;height:100%;border:0;flex:1;min-height:0;background:#050811;";return f}}),"#,
                ),
            ];
            for (browser_start, browser_end, native_browser_match) in browser_patterns {
                if let (Some(a), Some(rel_b)) = (
                    patched.find(browser_start),
                    patched
                        .find(browser_start)
                        .and_then(|s| patched[s..].find(browser_end)),
                ) {
                    let b = a + rel_b;
                    patched.replace_range(a..b, native_browser_match);
                    break;
                }
            }

            if patched.len() != text.len() {
                return (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "no-cache"),
                    ],
                    Body::from(patched),
                )
                    .into_response();
            }
        }
    }

    ([(header::CONTENT_TYPE, mime)], Body::from(bytes)).into_response()
}

async fn location_reload(State(state): State<AppState>) -> StatusCode {
    state.engine.invalidate_discovery_cache();
    StatusCode::NO_CONTENT
}

async fn fs_watch_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> StatusCode {
    let dir = extract_directory(&headers, q.as_deref());
    state
        .engine
        .watcher()
        .watch(dir, state.engine.v2.events.clone());
    StatusCode::NO_CONTENT
}

async fn fs_watch_stop(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> StatusCode {
    let dir = extract_directory(&headers, q.as_deref());
    let _ = state.engine.watcher().unwatch(&dir);
    StatusCode::NO_CONTENT
}

async fn mcp_client_ws(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    ws.on_upgrade(move |mut socket| async move {
        tracing::info!("[mcp] Client MCP WebSocket attached dir={dir}");
        while let Some(Ok(msg)) = socket.recv().await {
            match msg {
                WsMessage::Text(txt) => {
                    if let Ok(req) = serde_json::from_str::<Value>(&txt) {
                        let Some(id) = req.get("id").cloned() else {
                            // JSON-RPC notifications (e.g. notifications/initialized) do not receive replies.
                            continue;
                        };
                        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                        let reply = match method {
                            "initialize" => json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": "2024-11-05",
                                    "capabilities": {
                                        "tools": { "listChanged": true },
                                        "resources": {}
                                    },
                                    "serverInfo": {
                                        "name": "OnethyCode-Rust",
                                        "version": env!("CARGO_PKG_VERSION")
                                    }
                                }
                            }),
                            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                            "tools/list" => json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "tools": state.engine.mcp_bridge_tools_v2() }
                            }),
                            "tools/call" => {
                                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                                let args = params
                                    .get("arguments")
                                    .cloned()
                                    .unwrap_or_else(|| json!({}));
                                match state
                                    .engine
                                    .mcp_bridge_call_v2(name, args, FsPath::new(&dir))
                                    .await
                                {
                                    Ok(result) => json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": result
                                    }),
                                    Err(err) => json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "error": { "code": -32000, "message": err }
                                    }),
                                }
                            }
                            "resources/list" => json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "resources": state.engine.mcp_bridge_resources_v2().await }
                            }),
                            _ => json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": {
                                    "code": -32601,
                                    "message": format!("Method not found: {method}")
                                }
                            }),
                        };
                        let _ = socket.send(WsMessage::Text(reply.to_string())).await;
                    }
                }
                WsMessage::Close(_) => break,
                _ => {}
            }
        }
        tracing::info!("[mcp] Client MCP WebSocket detached");
    })
}

async fn ssh_hosts() -> impl IntoResponse {
    Json(onethy_core::ssh::SshManager::list_hosts())
}

async fn ssh_tunnels(State(state): State<AppState>) -> impl IntoResponse {
    Json(state.engine.ssh().list_tunnels())
}

async fn ssh_connect(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let host = body.get("host").and_then(Value::as_str).unwrap_or("");
    let remote_port = body
        .get("remotePort")
        .and_then(Value::as_u64)
        .unwrap_or(4096) as u16;
    let local_port = body
        .get("localPort")
        .and_then(Value::as_u64)
        .map(|p| p as u16);
    match state.engine.ssh().connect(host, remote_port, local_port).await {
        Ok(info) => Json(info).into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))).into_response(),
    }
}

async fn ssh_disconnect(State(state): State<AppState>, Json(body): Json<Value>) -> StatusCode {
    if let Some(id) = body.get("id").and_then(Value::as_str) {
        let _ = state.engine.ssh().disconnect(id).await;
    }
    StatusCode::NO_CONTENT
}

async fn desktop_pick_directory() -> impl IntoResponse {
    let selected = tokio::task::spawn_blocking(pick_directory_native)
        .await
        .ok()
        .flatten();
    Json(json!({ "path": selected }))
}

async fn desktop_pick_files() -> impl IntoResponse {
    let selected = tokio::task::spawn_blocking(pick_files_native)
        .await
        .unwrap_or_default();
    Json(json!({ "paths": selected }))
}

async fn desktop_open_path(Json(body): Json<Value>) -> StatusCode {
    let target = body.get("path").and_then(Value::as_str).unwrap_or("");
    let app = body.get("app").and_then(Value::as_str);
    if !target.is_empty() {
        open_path_native(target, app);
    }
    StatusCode::NO_CONTENT
}

async fn desktop_reveal_path(Json(body): Json<Value>) -> impl IntoResponse {
    let target = body.get("path").and_then(Value::as_str).unwrap_or("");
    let ok = if !target.is_empty() {
        reveal_path_native(target)
    } else {
        false
    };
    Json(json!({ "ok": ok }))
}

async fn desktop_check_updates() -> impl IntoResponse {
    Json(onethy_core::v2_engine::check_github_updates_v2().await)
}

async fn desktop_download_update() -> Result<impl IntoResponse, ApiError> {
    let staged = onethy_core::v2_engine::download_github_update_v2()
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(staged))
}

async fn desktop_notify(Json(body): Json<Value>) -> impl IntoResponse {
    let title = body
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("OnethyCode");
    let message = body
        .get("body")
        .or_else(|| body.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let ok = onethy_core::v2_engine::send_native_notification_v2(title, message);
    Json(json!({ "ok": ok }))
}

async fn desktop_register_deeplink() -> impl IntoResponse {
    let ok = onethy_core::v2_engine::register_deep_link_v2(None);
    Json(json!({ "ok": ok }))
}

fn pick_directory_native() -> Option<String> {
    #[cfg(windows)]
    {
        let script = "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; $d.ShowNewFolderButton = $true; if ($d.ShowDialog() -eq 'OK') { Write-Output $d.SelectedPath }";
        let out = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-STA", "-Command", script])
            .output()
            .ok()?;
        let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!path.is_empty()).then_some(path)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

fn pick_files_native() -> Vec<String> {
    #[cfg(windows)]
    {
        let script = "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Multiselect = $true; if ($d.ShowDialog() -eq 'OK') { $d.FileNames | ForEach-Object { Write-Output $_ } }";
        let Ok(out) = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-STA", "-Command", script])
            .output()
        else {
            return Vec::new();
        };
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

fn open_path_native(target: &str, app: Option<&str>) {
    #[cfg(windows)]
    {
        let prog = match app.unwrap_or("explorer") {
            "vscode" | "code" => "code",
            "cursor" => "cursor",
            "terminal" | "wt" => "wt.exe",
            _ => "explorer.exe",
        };
        let mut cmd = std::process::Command::new(prog);
        if prog == "wt.exe" {
            cmd.args(["-d", target]);
        } else {
            cmd.arg(target);
        }
        let _ = cmd.spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = (target, app);
        let _ = std::process::Command::new("xdg-open").arg(target).spawn();
    }
}

fn reveal_path_native(target: &str) -> bool {
    #[cfg(windows)]
    {
        std::process::Command::new("explorer.exe")
            .arg(format!("/select,{target}"))
            .spawn()
            .is_ok()
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open").arg(target).spawn().is_ok()
    }
}
