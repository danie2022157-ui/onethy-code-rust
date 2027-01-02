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
use onethy_core::{git, OnethyEngine};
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
use std::sync::Arc;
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
        .route(
            "/api/config",
            get(config_v2_get)
                .put(crate::put_config)
                .patch(config_v2_patch),
        )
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
        .route("/api/tools", get(tools_list))
        .route("/api/experimental/hooks", get(hooks_list))
        .route("/api/experimental/mods", get(mods_list))
        .route("/api/reference", get(reference_list))
        .route("/api/mcp", get(mcp_list).post(crate::add_mcp))
        .route("/api/mcp/resource", get(mcp_resources))
        .route("/api/experimental/mcp", axum::routing::delete(mcp_remove_all))
        .route(
            "/api/experimental/mcp/:server",
            get(mcp_get).put(mcp_upsert).delete(mcp_remove),
        )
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
        .route("/api/session/:id/context/breakdown", get(session_context_breakdown))
        .route("/api/context/ui", get(context_ui_page))
        .route("/api/btw/ui", get(btw_ui_page))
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
        .route("/api/experimental/desktop/open-external", post(desktop_open_external))
        .route("/api/experimental/desktop/reveal-path", post(desktop_reveal_path))
        .route("/api/experimental/desktop/check-updates", get(desktop_check_updates))
        .route("/api/experimental/desktop/download-update", post(desktop_download_update))
        .route("/api/experimental/desktop/apply-update", post(desktop_apply_update))
        .route("/api/experimental/desktop/notify", post(desktop_notify))
        .route("/api/experimental/desktop/register-deeplink", post(desktop_register_deeplink))
        .route("/api/experimental/desktop/control/status", get(desktop_control_status))
        .route("/api/experimental/desktop/control/action", post(desktop_control_action))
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

fn extract_explicit_directory(headers: &HeaderMap, raw_query: Option<&str>) -> Option<String> {
    for hdr_name in ["x-onethy-directory", "x-opencode-directory"] {
        if let Some(raw_hdr) = headers.get(hdr_name).and_then(|v| v.to_str().ok()) {
            if let Ok(decoded) = url::form_urlencoded::parse(format!("d={raw_hdr}").as_bytes())
                .next()
                .map(|(_, v)| v.into_owned())
                .ok_or(())
            {
                if !decoded.trim().is_empty() {
                    return Some(decoded);
                }
            }
        }
    }
    let params = parse_query_params(raw_query);
    if let Some(dir) = query_param(&params, "location[directory]")
        .or_else(|| query_param(&params, "directory"))
    {
        if !dir.trim().is_empty() {
            return Some(dir.to_string());
        }
    }
    None
}

fn extract_directory(headers: &HeaderMap, raw_query: Option<&str>) -> String {
    extract_explicit_directory(headers, raw_query).unwrap_or_else(default_workspace_dir)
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
    if !git::has_git_repo(FsPath::new(&dir)) {
        return StatusCode::NO_CONTENT;
    }

    // Throttle: ignora chamadas muito próximas (mínimo 2s) para quebrar
    // feedback loops do frontend que chamam refresh em loop infinito.
    {
        let mut last = state.worktree_last_refresh.lock().unwrap();
        let now = std::time::Instant::now();
        if let Some(prev) = *last {
            if now.duration_since(prev) < std::time::Duration::from_secs(2) {
                return StatusCode::NO_CONTENT;
            }
        }
        *last = Some(now);
    }

    let output = git::git_run_simple(
        FsPath::new(&dir),
        &["worktree".into(), "list".into(), "--porcelain".into()],
    )
    .await
    .unwrap_or_default();

    // Só emite evento se o output realmente mudou (evita re-render infinito)
    {
        let mut last_out = state.worktree_last_output.lock().unwrap();
        if last_out.as_ref() == Some(&output) {
            return StatusCode::NO_CONTENT;
        }
        *last_out = Some(output.clone());
    }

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
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let engine = Arc::clone(&state.engine);
    match tokio::task::spawn_blocking(move || build_reference_list(&engine, dir, q)).await {
        Ok(items) => ([(header::CONTENT_TYPE, "application/json; charset=utf-8")], items.to_string()).into_response(),
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, format!("reference discovery failed: {error}")).into_response(),
    }
}

fn reference_cache() -> &'static std::sync::Mutex<
    std::collections::HashMap<String, (std::time::Instant, Value)>,
> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, Value)>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

pub(crate) fn build_reference_list(state: &OnethyEngine, dir: String, q: Option<String>) -> Value {
    // Cache 30s por diretório+query+fingerprint de discovery+mtime do
    // diretório: /api/reference reconstruía agents+skills+commands+arquivos
    // a cada tecla/chamada.
    let dir_mtime = std::fs::metadata(&dir)
        .and_then(|m| m.modified()).ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis()).unwrap_or(0);
    // Só o filtro `query` entra na chave (não a query string crua, que
    // carrega location[directory]=... e nunca batia com o prewarm q=None).
    let params = parse_query_params(q.as_deref());
    let filter = query_param(&params, "query")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let cache_key = format!(
        "{}|{}|{}|{dir_mtime}",
        git::normalize_dir_key(&dir),
        filter,
        state.discovery_fingerprint(Some(FsPath::new(&dir)))
    );
    if let Ok(guard) = reference_cache().lock() {
        if let Some((ts, value)) = guard.get(&cache_key) {
            if ts.elapsed() <= std::time::Duration::from_secs(30) {
                return value.clone();
            }
        }
    }
    let value = build_reference_list_uncached(state, dir, q);
    if let Ok(mut guard) = reference_cache().lock() {
        if guard.len() > 64 { guard.clear(); }
        guard.insert(cache_key, (std::time::Instant::now(), value.clone()));
    }
    value
}

fn build_reference_list_uncached(state: &OnethyEngine, dir: String, q: Option<String>) -> Value {
    let params = parse_query_params(q.as_deref());
    let filter = query_param(&params, "query").unwrap_or("").trim().to_ascii_lowercase();
    let ws_path = FsPath::new(&dir);
    let mut items: Vec<Value> = Vec::new();
    let ws_str = ws_path.to_string_lossy().replace('\\', "/");

    for a in state.agents_v2_arc(Some(ws_path)).iter() {
        if filter.is_empty()
            || a.id.to_ascii_lowercase().contains(&filter)
            || a.name.to_ascii_lowercase().contains(&filter)
        {
            items.push(json!({
                "name": format!("@{}", a.id),
                "path": ws_str,
                "description": a.description,
                "hidden": false,
                "source": { "type": "local", "path": ws_str },
                "kind": "agent",
                "value": a.id
            }));
        }
    }
    for s in state.skills_v2_arc(Some(ws_path)).iter() {
        if items.len() >= 60 { break; }
        if filter.is_empty()
            || s.name.to_ascii_lowercase().contains(&filter)
            || s.description
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase()
                .contains(&filter)
        {
            let sp = s.path.replace('\\', "/");
            items.push(json!({
                "name": format!("skill:{}", s.name),
                "path": sp,
                "description": s.description,
                "hidden": false,
                "source": { "type": "local", "path": sp },
                "kind": "skill",
                "value": s.name
            }));
        }
    }
    for c in state.commands_v2_arc(Some(ws_path)).iter() {
        if items.len() >= 60 { break; }
        if filter.is_empty() || c.name.to_ascii_lowercase().contains(&filter) {
            items.push(json!({
                "name": format!("/{}", c.name),
                "path": ws_str,
                "description": c.description,
                "hidden": false,
                "source": { "type": "local", "path": ws_str },
                "kind": "command",
                "value": c.name
            }));
        }
    }
    let is_home = dirs::home_dir().is_some_and(|h| {
        h.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .eq_ignore_ascii_case(
                dir.replace('/', "\\").trim_end_matches('\\'),
            )
    });
    if items.len() < 60 && !is_home {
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
                    let ep = entry.path().to_string_lossy().replace('\\', "/");
                    items.push(json!({
                        "name": name,
                        "path": ep,
                        "description": if is_dir { "Workspace directory" } else { "Workspace file" },
                        "hidden": false,
                        "source": { "type": "local", "path": ep },
                        "kind": if is_dir { "directory" } else { "file" },
                        "value": ep
                    }));
                }
            }
        }
    }
    items.truncate(60);
    serde_json::to_value(LocationEnvelope { location: LocationPublicRef { directory: dir }, data: items }).unwrap_or(Value::Null)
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
    let Ok(skill) = onethy_storage::v2_store::WindowsCustomizations::find_skill_v2(
        &onethy_storage::default_config_dir(),
        Some(ws),
        skill_name,
    ) else {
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
    let explicit = extract_explicit_directory(&headers, q.as_deref());
    let unarchive = explicit.is_some();
    let dir = explicit.unwrap_or_else(default_workspace_dir);
    Json(state.engine.location_info_v2_ex(&dir, unarchive))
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
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let engine = Arc::clone(&state.engine);
    match tokio::task::spawn_blocking(move || {
        let items = engine.agents_v2_arc(Some(FsPath::new(&dir)));
        loc_env(&dir, &*items).into_response()
    }).await {
        Ok(response) => response,
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, format!("agent discovery failed: {error}")).into_response(),
    }
}

async fn agent_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let engine = Arc::clone(&state.engine);
    match tokio::task::spawn_blocking(move || {
        let found = engine.agents_v2_arc(Some(FsPath::new(&dir))).iter().find(|a| a.id == id).cloned();
        match found {
            Some(agent) => loc_env(&dir, agent).into_response(),
            None => tagged_error(StatusCode::NOT_FOUND, "AgentNotFoundError", &[("agentID", &id)], format!("Agent not found: {id}")),
        }
    }).await {
        Ok(response) => response,
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, format!("agent lookup failed: {error}")).into_response(),
    }
}

async fn command_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let engine = Arc::clone(&state.engine);
    match tokio::task::spawn_blocking(move || {
        let items = engine.commands_v2_arc(Some(FsPath::new(&dir)));
        loc_env(&dir, &*items).into_response()
    }).await {
        Ok(response) => response,
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, format!("command discovery failed: {error}")).into_response(),
    }
}

async fn skill_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let engine = Arc::clone(&state.engine);
    match tokio::task::spawn_blocking(move || {
        let items = engine.skills_v2_arc(Some(FsPath::new(&dir)));
        loc_env(&dir, &*items).into_response()
    }).await {
        Ok(response) => response,
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, format!("skill discovery failed: {error}")).into_response(),
    }
}

async fn plugin_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let engine = Arc::clone(&state.engine);
    match tokio::task::spawn_blocking(move || {
        let items = engine.plugins_v2(Some(FsPath::new(&dir)));
        loc_env(&dir, items).into_response()
    }).await {
        Ok(response) => response,
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, format!("plugin discovery failed: {error}")).into_response(),
    }
}

async fn plugin_check(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, Vec::<Value>::new())
}

async fn mcp_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let engine = Arc::clone(&state.engine);
    match tokio::task::spawn_blocking(move || {
        let items = engine.mcp_servers_v2(Some(FsPath::new(&dir)));
        loc_env(&dir, items).into_response()
    }).await {
        Ok(response) => response,
        Err(error) => (StatusCode::INTERNAL_SERVER_ERROR, format!("MCP discovery failed: {error}")).into_response(),
    }
}

async fn mcp_resources(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let resources = state.engine.mcp_resources_v2().await;
    loc_env(&dir, resources)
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
    let usage = state.engine.tool_stats_v2();
    Json(DataEnvelope {
        data: json!({
            "sessions": sessions.len(),
            "totalCost": total_cost,
            "tools": {
                "mode": "detail",
                "usage": usage,
            }
        }),
    })
}

async fn tools_list(State(state): State<AppState>) -> impl IntoResponse {
    Json(DataEnvelope {
        data: state.engine.tool_definitions_v2(),
    })
}

async fn hooks_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, state.engine.hooks_v2(Some(FsPath::new(&dir))))
}

async fn mods_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    loc_env(&dir, state.engine.mods_v2(Some(FsPath::new(&dir))))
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

fn expand_command_template(template: &str, args: &str) -> String {
    let mut positional = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    for ch in args.chars() {
        match (quote, ch) {
            (Some(active), c) if c == active => quote = None,
            (Some(_), c) => current.push(c),
            (None, '\'' | '"') => quote = Some(ch),
            (None, c) if c.is_whitespace() => {
                if !current.is_empty() { positional.push(std::mem::take(&mut current)); }
            }
            (None, c) => current.push(c),
        }
    }
    if !current.is_empty() { positional.push(current); }

    let mut expanded = template.replace("$ARGUMENTS", args);
    let highest = (1..=positional.len()).rev().find(|index| expanded.contains(&format!("${index}"))).unwrap_or(0);
    for index in (1..=highest).rev() {
        let value = positional.iter().skip(index - 1).cloned().collect::<Vec<_>>().join(" ");
        expanded = expanded.replace(&format!("${index}"), &value);
    }
    if !template.contains("$ARGUMENTS") && highest == 0 && !args.is_empty() {
        expanded = format!("{}\n\n{}", template.trim(), args);
    }
    expanded.trim().to_string()
}

async fn session_command(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let cmd = body
        .get("name")
        .or_else(|| body.get("command"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let args = body
        .get("text")
        .or_else(|| body.get("arguments"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let (cmd, args) = if cmd.is_empty() && args.starts_with('/') {
        args.split_once(char::is_whitespace)
            .map(|(name, rest)| (name.trim_start_matches('/'), rest.trim()))
            .unwrap_or((args.trim_start_matches('/'), ""))
    } else {
        (cmd, args)
    };
    if cmd.eq_ignore_ascii_case("goal") {
        let mut words = args.splitn(2, char::is_whitespace);
        let first = words.next().unwrap_or("");
        let rest = words.next().unwrap_or("").trim();
        let action = match first.to_ascii_lowercase().as_str() {
            "start" | "status" | "list" | "pause" | "resume" | "cancel" | "stop" | "clear" => first.to_ascii_lowercase(),
            _ if args.is_empty() => "status".to_string(),
            _ => "start".to_string(),
        };
        let data = match action.as_str() {
            "pause" => {
                if rest.is_empty() {
                    let n = state.engine.goals.set_status_for_session(&id, "paused", "Objetivo pausado pelo usuário.");
                    Some(json!({ "paused": n }))
                } else {
                    state.engine.goals.set_status(rest, "paused", Some("Objetivo pausado pelo usuário.")).map(|rec| serde_json::to_value(rec).unwrap_or(Value::Null))
                }
            }
            "resume" => {
                let rec = state.engine.goals.set_status(rest, "running", Some("Objetivo retomado."));
                if rec.is_some() { state.engine.spawn_goal_runner(rest.to_string()); }
                rec.map(|rec| serde_json::to_value(rec).unwrap_or(Value::Null))
            }
            "clear" | "cancel" | "stop" => {
                if rest.is_empty() {
                    let n = state.engine.goals.set_status_for_session(&id, "cancelled", "Objetivo cancelado pelo usuário.");
                    Some(json!({ "cancelled": n }))
                } else {
                    state.engine.goals.set_status(rest, "cancelled", Some("Objetivo cancelado.")).map(|rec| serde_json::to_value(rec).unwrap_or(Value::Null))
                }
            }
            "status" | "list" => Some(serde_json::to_value(state.engine.goals.list()).unwrap_or(Value::Null)),
            "start" => {
                let objective = if first.eq_ignore_ascii_case("start") { rest } else { args };
                if objective.is_empty() {
                    return Err(ApiError::message(StatusCode::BAD_REQUEST, "Uso: /goal <objetivo> ou /goal start <objetivo>."));
                }
                let session = state.engine.get_session_v2(&id)?;
                let directory = session.as_ref().map(|s| s.location.directory.as_str()).unwrap_or("");
                let rec = state.engine.goals.create(&id, directory, objective, None, 25);
                state.engine.spawn_goal_runner(rec.id.clone());
                Some(serde_json::to_value(rec).unwrap_or(Value::Null))
            }
            _ => None,
        };
        if data.is_some() {
            return Ok(StatusCode::NO_CONTENT.into_response());
        }
        return Err(ApiError::message(StatusCode::BAD_REQUEST, "Comando /goal inválido ou objetivo não encontrado."));
    }
    let mut text = format!("/{cmd} {args}").trim().to_string();
    let workspace = state.engine.get_session_v2(&id)?
        .map(|session| session.location.directory)
        .unwrap_or_else(default_workspace_dir);
    // Keep /grill-me concise in the chat bubble; v2_engine injects GRILL_ME_SYSTEM_DIRECTIVE.
    if !cmd.eq_ignore_ascii_case("grill-me") {
        if let Some(command) = state.engine.commands_v2(Some(FsPath::new(&workspace)))
            .into_iter().find(|command| command.name == cmd)
        {
            if let Some(template) = command.template.filter(|template| !template.trim().is_empty()) {
                text = expand_command_template(&template, args);
            }
        }
    }
    let item = state.engine.prompt_v2(
        &id,
        PromptRequestV2 {
            text,
            ..Default::default()
        },
    )?;
    Ok(Json(DataEnvelope { data: serde_json::to_value(item).unwrap_or(Value::Null) }).into_response())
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
    RawQuery(q): RawQuery,
) -> Result<impl IntoResponse, ApiError> {
    let params = parse_query_params(q.as_deref());
    let from_id = query_param(&params, "from");
    if let Some(from) = from_id {
        let turn_diffs = state.engine.session_diff_from_messages_v2(&id, Some(from));
        if !turn_diffs.is_empty() {
            return Ok(Json(DataEnvelope { data: turn_diffs }));
        }
    }
    let dir = state
        .engine
        .get_session_v2(&id)?
        .map(|s| s.location.directory)
        .unwrap_or_else(default_workspace_dir);
    let mut diffs = git::vcs_diff(FsPath::new(&dir), "working", None).await;
    if diffs.is_empty() {
        diffs = state.engine.session_diff_from_messages_v2(&id, from_id);
    }
    Ok(Json(DataEnvelope { data: diffs }))
}

fn message_id_v2(m: &onethy_protocol::v2::PublicSessionMessage) -> &str {
    match m {
        onethy_protocol::v2::PublicSessionMessage::User { id, .. }
        | onethy_protocol::v2::PublicSessionMessage::Assistant { id, .. }
        | onethy_protocol::v2::PublicSessionMessage::Idle { id, .. }
        | onethy_protocol::v2::PublicSessionMessage::AgentSwitched { id, .. }
        | onethy_protocol::v2::PublicSessionMessage::ModelSwitched { id, .. }
        | onethy_protocol::v2::PublicSessionMessage::System { id, .. }
        | onethy_protocol::v2::PublicSessionMessage::Synthetic { id, .. }
        | onethy_protocol::v2::PublicSessionMessage::Skill { id, .. } => id.as_str(),
    }
}

fn message_type_v2(m: &onethy_protocol::v2::PublicSessionMessage) -> &'static str {
    match m {
        onethy_protocol::v2::PublicSessionMessage::User { .. } => "user",
        onethy_protocol::v2::PublicSessionMessage::Assistant { .. } => "assistant",
        onethy_protocol::v2::PublicSessionMessage::Idle { .. } => "idle",
        onethy_protocol::v2::PublicSessionMessage::AgentSwitched { .. } => "agent-switched",
        onethy_protocol::v2::PublicSessionMessage::ModelSwitched { .. } => "model-switched",
        onethy_protocol::v2::PublicSessionMessage::System { .. } => "system",
        onethy_protocol::v2::PublicSessionMessage::Synthetic { .. } => "synthetic",
        onethy_protocol::v2::PublicSessionMessage::Skill { .. } => "skill",
    }
}

fn paginate_messages_v2(
    mut msgs: Vec<onethy_protocol::v2::PublicSessionMessage>,
    order_param: Option<&str>,
    limit_param: Option<usize>,
    cursor_param: Option<&str>,
    type_param: Option<&str>,
) -> CursorPage<onethy_protocol::v2::PublicSessionMessage> {
    if let Some(kind) = type_param.map(str::trim).filter(|s| !s.is_empty()) {
        msgs.retain(|m| message_type_v2(m) == kind);
    }

    let decoded_cursor = cursor_param.and_then(|raw| {
        let mut parts = raw.splitn(3, ':');
        let ord = parts.next()?;
        let dir = parts.next()?;
        let id = parts.next()?;
        if !matches!(ord, "asc" | "desc") || !matches!(dir, "next" | "previous") || id.is_empty() {
            return None;
        }
        Some((ord, dir, id))
    });

    let order = decoded_cursor
        .map(|(ord, _, _)| ord)
        .or_else(|| order_param.filter(|o| matches!(*o, "asc" | "desc")))
        .unwrap_or("desc");
    let limit = limit_param.unwrap_or(50).clamp(1, 500);

    // `msgs` arrives ascending (oldest -> newest). Flip to newest -> oldest for `order=desc`.
    if order == "desc" {
        msgs.reverse();
    }

    let total = msgs.len();
    let (start, end) = match decoded_cursor {
        Some((_, "next", target_id)) => {
            if let Some(pos) = msgs.iter().position(|m| message_id_v2(m) == target_id) {
                let s = (pos + 1).min(total);
                let e = (s + limit).min(total);
                (s, e)
            } else {
                (total, total)
            }
        }
        Some((_, "previous", target_id)) => {
            if let Some(pos) = msgs.iter().position(|m| message_id_v2(m) == target_id) {
                let e = pos.min(total);
                let s = e.saturating_sub(limit);
                (s, e)
            } else {
                (0, 0)
            }
        }
        _ => (0, limit.min(total)),
    };

    let page: Vec<_> = msgs.into_iter().skip(start).take(end.saturating_sub(start)).collect();
    let previous = if start > 0 {
        page.first().map(|m| format!("{order}:previous:{}", message_id_v2(m)))
    } else {
        None
    };
    let next = if end < total {
        page.last().map(|m| format!("{order}:next:{}", message_id_v2(m)))
    } else {
        None
    };

    CursorPage {
        data: page,
        cursor: PageCursor { previous, next },
    }
}

async fn session_messages(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    if state.engine.get_session_v2(&id)?.is_none() {
        return Ok(tagged_error(
            StatusCode::NOT_FOUND,
            "SessionNotFoundError",
            &[("sessionID", &id)],
            format!("Session not found: {id}"),
        ));
    }
    let params = parse_query_params(q.as_deref());
    let order = query_param(&params, "order");
    let limit = query_param(&params, "limit").and_then(|s| s.parse::<usize>().ok());
    let cursor = query_param(&params, "cursor");
    let msg_type = query_param(&params, "type");
    let msgs = state.engine.list_messages_v2(&id)?;
    let page = paginate_messages_v2(msgs, order, limit, cursor, msg_type);
    Ok(Json(page).into_response())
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
    let list: Vec<Value> = map
        .into_iter()
        .map(|(key, value)| json!({ "key": key, "value": value }))
        .collect();
    Ok(Json(DataEnvelope { data: list }))
}

async fn session_instructions_put(
    State(state): State<AppState>,
    Path((id, key)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Result<StatusCode, ApiError> {
    let text = body
        .get("value")
        .or_else(|| body.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("");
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
    let root = FsPath::new(base).canonicalize().ok()?;
    let relative = FsPath::new(rel);
    if relative.is_absolute()
        || relative.components().any(|component| {
            matches!(component, std::path::Component::ParentDir | std::path::Component::Prefix(_))
        })
    {
        return None;
    }

    let candidate = if rel.trim().is_empty() || rel == "." {
        root.clone()
    } else {
        root.join(relative)
    };

    let mut ancestor = candidate.as_path();
    while !ancestor.exists() {
        ancestor = ancestor.parent()?;
    }
    let canonical_ancestor = ancestor.canonicalize().ok()?;
    if !canonical_ancestor.starts_with(&root) {
        return None;
    }

    if candidate.exists() {
        let canonical = candidate.canonicalize().ok()?;
        return canonical.starts_with(&root).then_some(canonical);
    }

    let suffix = candidate.strip_prefix(ancestor).ok()?;
    Some(canonical_ancestor.join(suffix))
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod path_security_tests {
    use super::safe_join_dir;
    use std::fs;

    #[test]
    fn safe_join_rejects_parent_and_absolute_paths() {
        let temp = std::env::temp_dir().join(format!("onethy-path-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&temp).unwrap();
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let root = root.to_string_lossy().to_string();
        let outside = temp.join("outside").to_string_lossy().to_string();

        assert!(safe_join_dir(&root, "../outside/new.txt").is_none());
        assert!(safe_join_dir(&root, &outside).is_none());
        assert!(safe_join_dir(&root, "nested/new.txt").is_some());

        fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn subagent_renderer_patch_is_registered() {
        let src = include_str!("v2_routes.rs");
        for marker in [
            "pd.register({name:`subagent`",
            "m().agentName||i().agent",
            "m().title||i().description",
            "__onethyFmtEffort",
            "__syncAutoMode",
            "[data-slot=text-part-copy-wrapper]{opacity:1!important",
            "oc_locale=",
        ] {
            assert!(src.contains(marker), "missing patch marker {marker}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn safe_join_rejects_symlink_escape() {
        use std::os::unix::fs::symlink;

        let temp = std::env::temp_dir().join(format!("onethy-path-test-{}", uuid::Uuid::new_v4()));
        let root = temp.join("workspace");
        let outside = temp.join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, root.join("link")).unwrap();

        assert!(safe_join_dir(root.to_str().unwrap(), "link/new.txt").is_none());

        fs::remove_dir_all(temp).unwrap();
    }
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
    let is_home = dirs::home_dir().is_some_and(|h| {
        h.canonicalize().unwrap_or(h) == root
    });
    let walker = ignore::WalkBuilder::new(&root)
        .max_depth(Some(if is_home { 2 } else { 7 }))
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !matches!(
                name.as_ref(),
                "AppData"
                    | "node_modules"
                    | "target"
                    | ".git"
                    | ".cargo"
                    | ".rustup"
                    | ".gemini"
                    | ".cache"
            )
        })
        .build();
    for entry in walker.flatten() {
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
        if fs::create_dir_all(parent).is_err() {
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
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

async fn vcs_init(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    match git::vcs_init(FsPath::new(&dir)).await {
        Ok(()) => {
            let _ = state.engine.ensure_project_v2_ex(&dir, true);
            state.engine.invalidate_discovery_cache();
            StatusCode::NO_CONTENT.into_response()
        }
        Err(err) => tagged_error(StatusCode::BAD_REQUEST, "InvalidRequestError", &[], err),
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
    let context = query_param(&params, "context").and_then(|s| s.parse::<u32>().ok());
    loc_env(&dir, git::git_diff_file(FsPath::new(&dir), path, staged, context).await)
}

async fn git_log(headers: HeaderMap, RawQuery(q): RawQuery) -> impl IntoResponse {
    let dir = extract_directory(&headers, q.as_deref());
    let params = parse_query_params(q.as_deref());
    let limit = query_param(&params, "limit").and_then(|s| s.parse().ok()).unwrap_or(50);
    let skip = query_param(&params, "skip").and_then(|s| s.parse().ok()).unwrap_or(0);
    let branch = query_param(&params, "branch");
    let search = query_param(&params, "search");
    let path_filter = query_param(&params, "path");
    loc_env(
        &dir,
        git::git_log_filtered(FsPath::new(&dir), limit, skip, branch, search, path_filter).await,
    )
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

fn git_action_ok(
    dir: &str,
    output: String,
    summary: Option<&str>,
    commit_hash: Option<String>,
) -> Response {
    let mut obj = serde_json::Map::new();
    obj.insert("ok".to_string(), json!(true));
    if let Some(s) = summary.filter(|s| !s.trim().is_empty()) {
        obj.insert("summary".to_string(), json!(s));
    }
    if !output.trim().is_empty() {
        obj.insert("output".to_string(), json!(output));
    }
    if let Some(h) = commit_hash.filter(|s| !s.trim().is_empty()) {
        obj.insert("commitHash".to_string(), json!(h));
    }
    loc_env(dir, Value::Object(obj)).into_response()
}

fn git_action_err(err: String) -> Response {
    tagged_error(StatusCode::BAD_REQUEST, "InvalidRequestError", &[], err)
}

fn extract_string_paths(body: &Value) -> Vec<String> {
    if let Some(arr) = body.get("paths").and_then(Value::as_array) {
        return arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .collect();
    }
    if let Some(p) = body.get("path").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        return vec![p.to_string()];
    }
    Vec::new()
}

async fn run_git_post(dir: &str, args: Vec<String>) -> Response {
    match git::git_run_simple(FsPath::new(dir), &args).await {
        Ok(out) => git_action_ok(dir, out, None, None),
        Err(err) => git_action_err(err),
    }
}

async fn git_stage(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Option<Json<Value>>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let b = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let all = b.get("all").and_then(Value::as_bool).unwrap_or(false);
    let paths = extract_string_paths(&b);
    let args = if all || paths.is_empty() {
        vec!["add".into(), "-A".into()]
    } else {
        let mut a = vec!["add".into(), "--".into()];
        a.extend(paths);
        a
    };
    run_git_post(&dir, args).await
}

async fn git_unstage(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Option<Json<Value>>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let b = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let all = b.get("all").and_then(Value::as_bool).unwrap_or(false);
    let paths = extract_string_paths(&b);
    match git::git_unstage_paths(FsPath::new(&dir), &paths, all).await {
        Ok(out) => git_action_ok(&dir, out, None, None),
        Err(err) => git_action_err(err),
    }
}

async fn git_discard(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Option<Json<Value>>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let b = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let paths = extract_string_paths(&b);
    let untracked = b.get("untracked").and_then(Value::as_bool).unwrap_or(false);
    match git::git_discard_paths(FsPath::new(&dir), &paths, untracked).await {
        Ok(out) => git_action_ok(&dir, out, None, None),
        Err(err) => git_action_err(err),
    }
}

async fn git_commit(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(b): Json<Value>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let msg = b.get("message").and_then(Value::as_str).unwrap_or("").trim();
    if msg.is_empty() {
        return git_action_err("Commit message is required".to_string());
    }
    let amend = b.get("amend").and_then(Value::as_bool).unwrap_or(false);
    match git::git_commit_create(FsPath::new(&dir), msg, amend).await {
        Ok((out, hash)) => git_action_ok(&dir, out, Some(msg), hash),
        Err(err) => git_action_err(err),
    }
}

async fn git_commit_undo(headers: HeaderMap, RawQuery(q): RawQuery) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    match git::git_commit_undo_safe(FsPath::new(&dir)).await {
        Ok(out) => git_action_ok(&dir, out, Some("Last commit undone"), None),
        Err(err) => git_action_err(err),
    }
}

async fn git_fetch(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Option<Json<Value>>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let b = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let mut args = vec!["fetch".to_string()];
    if b.get("prune").and_then(Value::as_bool).unwrap_or(false) {
        args.push("--prune".to_string());
    }
    if let Some(remote) = b.get("remote").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        args.push(remote.to_string());
    } else {
        args.push("--all".to_string());
    }
    run_git_post(&dir, args).await
}

async fn git_pull(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Option<Json<Value>>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let b = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let mut args = vec!["pull".to_string()];
    if b.get("rebase").and_then(Value::as_bool).unwrap_or(false) {
        args.push("--rebase".to_string());
    }
    if let Some(remote) = b.get("remote").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        args.push(remote.to_string());
    }
    if let Some(branch) = b.get("branch").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        args.push(branch.to_string());
    }
    run_git_post(&dir, args).await
}

async fn git_push(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Option<Json<Value>>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let b = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let remote = b.get("remote").and_then(Value::as_str);
    let branch = b.get("branch").and_then(Value::as_str);
    let set_upstream = b.get("setUpstream").and_then(Value::as_bool).unwrap_or(false);
    match git::git_push_opts(FsPath::new(&dir), remote, branch, set_upstream).await {
        Ok(out) => git_action_ok(&dir, out, None, None),
        Err(err) => git_action_err(err),
    }
}

async fn git_branch_checkout(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(b): Json<Value>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let name = b.get("name").and_then(Value::as_str).unwrap_or("").trim();
    if name.is_empty() {
        return git_action_err("Branch name is required".to_string());
    }
    let create = b.get("create").and_then(Value::as_bool).unwrap_or(false);
    let start_point = b.get("startPoint").and_then(Value::as_str);
    match git::git_branch_checkout_opts(FsPath::new(&dir), name, create, start_point).await {
        Ok(out) => git_action_ok(&dir, out, None, None),
        Err(err) => git_action_err(err),
    }
}

async fn git_branch_delete(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(b): Json<Value>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let name = b.get("name").and_then(Value::as_str).unwrap_or("").trim();
    if name.is_empty() {
        return git_action_err("Branch name is required".to_string());
    }
    let force = b.get("force").and_then(Value::as_bool).unwrap_or(false);
    let flag = if force { "-D" } else { "-d" };
    run_git_post(&dir, vec!["branch".into(), flag.into(), name.into()]).await
}

async fn git_branch_rename(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(b): Json<Value>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let old_name = b
        .get("oldName")
        .or_else(|| b.get("from"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let new_name = b
        .get("newName")
        .or_else(|| b.get("to"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if old_name.is_empty() || new_name.is_empty() {
        return git_action_err("Both oldName and newName are required".to_string());
    }
    run_git_post(
        &dir,
        vec!["branch".into(), "-m".into(), old_name.into(), new_name.into()],
    )
    .await
}

async fn git_branch_merge(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(b): Json<Value>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let source = b
        .get("source")
        .or_else(|| b.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if source.is_empty() {
        return git_action_err("Source branch is required".to_string());
    }
    let no_ff = b.get("noFf").and_then(Value::as_bool).unwrap_or(false);
    let mut args = vec!["merge".to_string()];
    if no_ff {
        args.push("--no-ff".to_string());
    }
    args.push(source.to_string());
    run_git_post(&dir, args).await
}

async fn git_stash_save(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Option<Json<Value>>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let b = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let mut args = vec!["stash".to_string(), "push".to_string()];
    if b.get("includeUntracked").and_then(Value::as_bool).unwrap_or(false) {
        args.push("-u".to_string());
    }
    if let Some(msg) = b.get("message").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        args.push("-m".to_string());
        args.push(msg.to_string());
    }
    run_git_post(&dir, args).await
}

async fn git_stash_apply(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Option<Json<Value>>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let b = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let mut args = vec!["stash".to_string(), "apply".to_string()];
    if let Some(idx) = b.get("index").and_then(Value::as_u64) {
        args.push(format!("stash@{{{idx}}}"));
    }
    run_git_post(&dir, args).await
}

async fn git_stash_pop(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Option<Json<Value>>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let b = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let mut args = vec!["stash".to_string(), "pop".to_string()];
    if let Some(idx) = b.get("index").and_then(Value::as_u64) {
        args.push(format!("stash@{{{idx}}}"));
    }
    run_git_post(&dir, args).await
}

async fn git_stash_drop(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Option<Json<Value>>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let b = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let mut args = vec!["stash".to_string(), "drop".to_string()];
    if let Some(idx) = b.get("index").and_then(Value::as_u64) {
        args.push(format!("stash@{{{idx}}}"));
    }
    run_git_post(&dir, args).await
}

async fn git_remote_add(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(b): Json<Value>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let name = b.get("name").and_then(Value::as_str).unwrap_or("").trim();
    let url = b.get("url").and_then(Value::as_str).unwrap_or("").trim();
    if name.is_empty() || url.is_empty() {
        return git_action_err("Remote name and URL are required".to_string());
    }
    run_git_post(
        &dir,
        vec!["remote".into(), "add".into(), name.into(), url.into()],
    )
    .await
}

async fn git_remote_remove(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(b): Json<Value>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let name = b.get("name").and_then(Value::as_str).unwrap_or("").trim();
    if name.is_empty() {
        return git_action_err("Remote name is required".to_string());
    }
    run_git_post(&dir, vec!["remote".into(), "remove".into(), name.into()]).await
}

async fn git_clone(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(b): Json<Value>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    let url = b.get("url").and_then(Value::as_str).unwrap_or("");
    let parent_dir = b
        .get("parentDir")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&dir);
    let name = b.get("name").and_then(Value::as_str);
    match git::git_clone_repo(url, parent_dir, name).await {
        Ok(directory) => {
            let _ = state.engine.ensure_project_v2_ex(&directory, true);
            loc_env(&dir, json!({ "directory": directory })).into_response()
        }
        Err(err) => git_action_err(err),
    }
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
    let _ = state.engine.pty().delete(&id).await;
    StatusCode::NO_CONTENT.into_response()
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
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let params = parse_query_params(q.as_deref());
    let fmt = query_param(&params, "format").unwrap_or("json");
    if fmt.eq_ignore_ascii_case("markdown") || fmt.eq_ignore_ascii_case("md") {
        let md = state.engine.export_session_markdown(&id)?;
        return Ok(Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "text/markdown; charset=utf-8")
            .header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{id}.md\""),
            )
            .body(Body::from(md))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()));
    }
    let exported = state.engine.export_session_v2(&id)?;
    Ok(Json(DataEnvelope { data: exported }).into_response())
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
        .user_agent("Mozilla/5.0 OnethyCode")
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

async fn server_pair(State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let port = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(|h| h.rsplit(':').next())
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(4096);
    Json(state.engine.pairing.create(port, 300))
}

async fn mcp_get(
    State(state): State<AppState>,
    Path(server): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Json<Value>, ApiError> {
    let dir = extract_directory(&headers, q.as_deref());
    let Some(cfg) = state
        .engine
        .get_mcp_config_v2(&server, Some(FsPath::new(&dir)))
    else {
        return Err(ApiError::message(
            StatusCode::NOT_FOUND,
            format!("MCP server `{server}` not found"),
        ));
    };
    Ok(Json(cfg))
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

async fn mcp_remove_all(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Json<Value>, ApiError> {
    let dir = extract_directory(&headers, q.as_deref());
    let removed = state
        .engine
        .remove_all_mcps_v2(Some(FsPath::new(&dir)))?;
    Ok(Json(json!({ "removed": removed })))
}

async fn mcp_connect(
    State(state): State<AppState>,
    Path(server): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<StatusCode, ApiError> {
    let dir = extract_directory(&headers, q.as_deref());
    let _ = state
        .engine
        .set_mcp_connected_v2(&server, true, Some(FsPath::new(&dir)))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn mcp_disconnect(
    State(state): State<AppState>,
    Path(server): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<StatusCode, ApiError> {
    let dir = extract_directory(&headers, q.as_deref());
    let _ = state
        .engine
        .set_mcp_connected_v2(&server, false, Some(FsPath::new(&dir)))
        .await?;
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
    let restore_files = body.get("files").and_then(Value::as_bool).unwrap_or(true);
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

async fn session_context_breakdown(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<impl IntoResponse, ApiError> {
    let dir = extract_directory(&headers, q.as_deref());
    let engine = Arc::clone(&state.engine);
    let data = tokio::task::spawn_blocking(move || {
        engine.session_context_breakdown_v2(&id, Some(FsPath::new(&dir)))
    })
    .await
    .map_err(|e| ApiError::message(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(DataEnvelope { data }))
}

async fn context_ui_page() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        include_str!("context_ui.html"),
    )
}

async fn btw_ui_page() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        include_str!("btw_ui.html"),
    )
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
        Err(err) => git_action_err(err),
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
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(body): Json<Value>,
) -> Response {
    let dir = extract_directory(&headers, q.as_deref());
    match state
        .engine
        .generate_images_v2(&body, Some(FsPath::new(&dir)))
        .await
    {
        Ok(data) => Json(DataEnvelope { data }).into_response(),
        Err(msg) if msg.contains("prompt is required") => {
            tagged_error(StatusCode::BAD_REQUEST, "InvalidRequestError", &[], msg)
        }
        Err(msg) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "_tag": "ProviderRequestError", "message": msg, "error": msg })),
        )
            .into_response(),
    }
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
            let mime = if file_path.extension().is_some() {
                guess_mime(&file_path)
            } else {
                onethy_core::v2_engine::detect_media_mime(&bytes)
            };
            (
                [
                    (header::CONTENT_TYPE, mime),
                    (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
                ],
                Body::from(bytes),
            )
                .into_response()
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
        [
            (header::CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
            (header::PRAGMA, "no-cache"),
            (header::EXPIRES, "0"),
        ],
        "self.addEventListener('install',()=>self.skipWaiting());self.addEventListener('activate',e=>e.waitUntil((async()=>{try{const ks=await caches.keys();await Promise.all(ks.map(k=>caches.delete(k)));}catch{}try{await self.registration.unregister();}catch{}try{await self.clients.claim();}catch{}})()));",
    )
}

pub async fn serve_web_index() -> Response {
    let Some(web_ui_dir) = resolve_web_ui_dir() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let index_path = web_ui_dir.join("index.html");
    let Ok(raw) = fs::read_to_string(&index_path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let boot_cleanup = r#"<script>(function(){try{if(location.search&&/[?&]_boot=/.test(location.search)){var u=new URL(location.href);u.searchParams.delete("_boot");history.replaceState(null,"",u.pathname+(u.search||"")+(u.hash||""))}}catch(_){}try{if("serviceWorker"in navigator){navigator.serviceWorker.getRegistrations().then(function(rs){rs.forEach(function(r){r.unregister().catch(function(){})})}).catch(function(){})}}catch(_){}try{if("caches"in window){caches.keys().then(function(ks){ks.forEach(function(k){caches.delete(k).catch(function(){})})}).catch(function(){})}}catch(_){}})();</script>"#;
    let html = if raw.contains("</head>") {
        raw.replacen("</head>", &format!("{boot_cleanup}</head>"), 1)
    } else {
        format!("{boot_cleanup}{raw}")
    };
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
            (header::PRAGMA, "no-cache"),
            (header::EXPIRES, "0"),
        ],
        Body::from(html),
    )
        .into_response()
}

pub async fn serve_web_fallback(uri: axum::http::Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if !path.is_empty() && !path.contains("..") && !path.contains('\\') && path != "index.html" && path != "sw.js" {
        if let Some(web_ui_dir) = resolve_web_ui_dir() {
            let candidate = web_ui_dir.join(path);
            if candidate.is_file() {
                if let Ok(bytes) = fs::read(&candidate) {
                    let mime = guess_mime(&candidate);
                    return (
                        [
                            (header::CONTENT_TYPE, mime),
                            (header::CACHE_CONTROL, "no-cache"),
                        ],
                        Body::from(bytes),
                    )
                        .into_response();
                }
            }
        }
    }
    serve_web_index().await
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

    if file.starts_with("current-") && !file.starts_with("current-tool-state-") && file.ends_with(".js") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            let sync_default_from = r#"setAutoApproveDefault(e){t(`permissions`,`autoApprove`,e)}"#;
            let sync_default_to = r#"setAutoApproveDefault(e){t(`permissions`,`autoApprove`,e),fetch("/api/experimental/config",{method:"PATCH",headers:{"Content-Type":"application/json"},body:JSON.stringify({permissionMode:e?"autopilot":"interactive"})}).catch(()=>{})}"#;
            let sync_default_from_dq = r#"setAutoApproveDefault(e){t("permissions","autoApprove",e)}"#;
            let sync_override_from = r#"setAutoApproveOverride(n,r){let i={...e.permissions?.autoApproveProjects};r===void 0?delete i[n]:i[n]=r,t(`permissions`,`autoApproveProjects`,it(i))}"#;
            let sync_override_to = r#"setAutoApproveOverride(n,r){let i={...e.permissions?.autoApproveProjects};r===void 0?delete i[n]:i[n]=r,t(`permissions`,`autoApproveProjects`,it(i)),typeof r=="boolean"&&fetch("/api/experimental/config",{method:"PATCH",headers:{"Content-Type":"application/json"},body:JSON.stringify({permissionMode:r?"autopilot":"interactive"})}).catch(()=>{})}"#;
            let sse_refresh_from = r#"if(!e.location){(e.type===`config.updated`||e.type===`agent.updated`)&&_.refetch();return}"#;
            let sse_refresh_to = r#"if(!e.location){(e.type===`config.updated`||e.type===`agent.updated`)&&_.refetch();if(e.type===`config.updated`||e.type===`provider.updated`||e.type===`model.updated`||e.type===`integration.updated`){const dirs=[void 0,...Object.keys(y.children).map(d=>({directory:d}))];for(const loc of dirs){t.location.provider.invalidate(loc);t.location.model.invalidate(loc);t.location.integration.invalidate(loc);t.location.provider.sync(loc).catch(()=>{});t.location.model.sync(loc).catch(()=>{});t.location.integration.sync(loc).catch(()=>{})}}return}"#;
            let patched = text
                .replace(sync_default_from, sync_default_to)
                .replace(sync_default_from_dq, sync_default_to)
                .replace(sync_override_from, sync_override_to)
                .replace(sse_refresh_from, sse_refresh_to)
                .replace(
                    "[`edit`,`write`,`patch`,`apply_patch`].includes(e.name)?`edit`:",
                    "[`edit`,`edit_file`,`write`,`write_file`,`patch`,`apply_patch`,`delete_file`].includes(e.name)?`edit`:",
                )
                .replace(
                    "function ks(e){return e.queryClient.fetchQuery(Os(e.scope,e.project)).then(t=>e.setGlobalStore(`project`,t.map(t=>Ss(t,e.queryClient.getQueryData(bs(e.scope,t.id))))))}",
                    "function ks(e){return e.queryClient.fetchQuery({...Os(e.scope,e.project),staleTime:0}).then(t=>e.setGlobalStore(`project`,t.map(t=>Ss(t,e.queryClient.getQueryData(bs(e.scope,t.id))))))}",
                )
                .replace(
                    "function y(e){return u.api.location.get({location:{directory:e}}).then(async e=>(await f.project.refresh(),r.touch(e.project.id),h().find(t=>t.id===e.project.id))).catch(e=>{$o({variant:`error`,title:a.t(`common.requestFailed`),description:us(e,a.t)})})}",
                    r#"function y(e){return u.api.location.get({location:{directory:e}}).then(async res=>{await f.project.refresh();const pid=res?.project?.id,canon=res?.project?.canonical||res?.directory||e;pid&&r.touch(pid);return h().find(t=>t.id===pid)||h().find(t=>R(t.worktree)===R(canon))||(pid?{id:pid,canonical:canon,worktree:canon,name:canon.split(/[/\\]/).filter(Boolean).pop()||canon,time:{created:Date.now(),updated:Date.now(),active:Date.now()},sandboxes:[],worktrees:[{directory:canon}]}:void 0)}).catch(e=>{$o({variant:`error`,title:a.t(`common.requestFailed`),description:us(e,a.t)})})}"#,
                );
            if patched.len() != text.len() {
                return (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
                        (header::PRAGMA, "no-cache"),
                    ],
                    Body::from(patched),
                )
                    .into_response();
            }
        }
    }

    if file.starts_with("dialog-custom-") && file.ends_with(".js") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            let patched = text.replace(
                "function J(e){let t=h();return async()=>{let n=e()?{directory:e()}:void 0;await Promise.allSettled([t.location.config.sync(n),t.location.provider.sync(n),t.location.model.sync(n),t.location.integration.sync(n)])}}",
                "function J(e){let t=h();return async()=>{let n=e()?{directory:e()}:void 0;const locs=n?[n,void 0]:[void 0];for(const loc of locs){t.location.config.invalidate(loc);t.location.provider.invalidate(loc);t.location.model.invalidate(loc);t.location.integration.invalidate(loc)}await Promise.allSettled(locs.flatMap(loc=>[t.location.config.sync(loc),t.location.provider.sync(loc),t.location.model.sync(loc),t.location.integration.sync(loc)]))}}",
            );
            if patched.len() != text.len() {
                return (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
                        (header::PRAGMA, "no-cache"),
                    ],
                    Body::from(patched),
                )
                    .into_response();
            }
        }
    }

    if file.starts_with("index-") && file.ends_with(".js") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            let patch = r#"platform:(typeof window!=="undefined"&&(window.__ONETHY_DESKTOP__||window.__TAURI_INTERNALS__)?"desktop":"web"),os:(typeof navigator!=="undefined"&&/Mac/i.test(navigator.platform||"")?"macos":typeof navigator!=="undefined"&&/Linux/i.test(navigator.platform||"")?"linux":"windows"),windowID:"main",version:"0.2.0",webviewZoom:()=>(typeof window!=="undefined"&&window.__ONETHY_ZOOM__)||1,windowFullscreen:()=>!!(typeof window!=="undefined"&&window.__ONETHY_FULLSCREEN__),async runDesktopMenuAction(action){if(!action)return;if(action.startsWith("edit.")){const map={"edit.undo":"undo","edit.redo":"redo","edit.cut":"cut","edit.copy":"copy","edit.paste":"paste","edit.delete":"delete","edit.selectAll":"selectAll"};const cmd=map[action];if(cmd)try{document.execCommand(cmd)}catch(_){}return}if(action==="view.reload"){window.location.reload();return}if(typeof window!=="undefined"&&window.__ONETHY_TAURI_INVOKE__){try{const res=await window.__ONETHY_TAURI_INVOKE__("desktop_menu_action",{action});if(res&&typeof res.zoom==="number")window.__ONETHY_ZOOM__=res.zoom;if(res&&typeof res.fullscreen==="boolean")window.__ONETHY_FULLSCREEN__=res.fullscreen}catch(_){}}},async openDirectoryPickerDialog(o={}){const r=await fetch("/api/experimental/desktop/pick-directory",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({title:o&&o.title,multiple:!!(o&&o.multiple)})});if(!r.ok)return null;const d=await r.json();return o&&o.multiple?(Array.isArray(d.paths)?d.paths:(d.path?[d.path]:null)):(d.path||null)},async openFilePickerDialog(o={}){const r=await fetch("/api/experimental/desktop/pick-files",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({title:o&&o.title,multiple:!!(o&&o.multiple)})});if(!r.ok)return null;const d=await r.json();const paths=Array.isArray(d.paths)?d.paths:[];return o&&o.multiple?paths:(paths[0]||null)},async openFilePathPickerDialog(o={}){const r=await fetch("/api/experimental/desktop/pick-files",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({title:o&&o.title,multiple:!!(o&&o.multiple)})});if(!r.ok)return[];const d=await r.json();return Array.isArray(d.paths)?d.paths:[]},async openBrowser(u){if(!u||!/^https?:|^mailto:/i.test(u))return!1;try{const r=await fetch("/api/experimental/desktop/open-external",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({url:u})});if(r.ok){const d=await r.json().catch(()=>({ok:!0}));if(d&&d.ok!==!1)return!0}}catch(_){}try{if(window.__ONETHY_TAURI_INVOKE__){const ok=await window.__ONETHY_TAURI_INVOKE__("open_external",{url:u});if(ok)return!0}}catch(_){}try{return!!window.open(u,"_blank","noopener,noreferrer")}catch(_){return!1}},openExternal(u){if(!u)return;if(/^https?:|^mailto:/i.test(u)){void this.openBrowser(u);return}fetch("/api/experimental/desktop/open-path",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({path:u})})},openLink(u){return this.openExternal(u)},openLocalFile(p){return this.openPath(p)},async openPath(path,app){await fetch("/api/experimental/desktop/open-path",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({path,app})})},async revealPath(path){const r=await fetch("/api/experimental/desktop/reveal-path",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({path})});return r.ok},async notify(title,body){const r=await fetch("/api/experimental/desktop/notify",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({title,body})});return r.ok},async checkUpdate(){const r=await fetch("/api/experimental/desktop/check-updates");if(!r.ok)return null;return r.json()},async downloadUpdate(){const r=await fetch("/api/experimental/desktop/download-update",{method:"POST"});if(!r.ok)throw new Error("HTTP "+r.status);return r.json()},async applyUpdate(restart=!0){const r=await fetch("/api/experimental/desktop/apply-update",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({restart:!!restart})});if(!r.ok)throw new Error("HTTP "+r.status);return r.json()},async update(){await this.downloadUpdate();return this.applyUpdate(!0)},async restart(){if(typeof window!=="undefined"&&window.__ONETHY_TAURI_INVOKE__){try{await window.__ONETHY_TAURI_INVOKE__("desktop_menu_action",{action:"app.relaunch"});return}catch(_){}}return this.applyUpdate(!0)},async readLogs(o={}){const p=new URLSearchParams();if(o.source)p.set("source",o.source);if(o.level)p.set("level",o.level);if(o.search)p.set("search",o.search);if(o.lines)p.set("lines",String(o.lines));const r=await fetch("/api/experimental/logs?"+p.toString());if(!r.ok)throw new Error("HTTP "+r.status);return r.json()},async exportDebugLogs(){const r=await fetch("/api/experimental/logs/export",{method:"POST"});if(!r.ok)throw new Error("HTTP "+r.status);const d=await r.json();return d.path},draftStore:"#;
            let mut patched = text
                .replace("platform:`web`,draftStore:", patch)
                .replace("platform:\"web\",draftStore:", patch)
                // Remove the duplicate web-only openExternal/restart definitions later in
                // the same platform object literal so they do not overwrite our desktop bridge.
                .replace(
                    r#"openExternal(e){if(!URL.canParse(e))return;let t=new URL(e);(t.protocol===`http:`||t.protocol===`https:`||t.protocol===`mailto:`)&&window.open(t.href,`_blank`,`noopener,noreferrer`)},restart:async()=>window.location.reload(),"#,
                    "",
                )
                // Allow /btw even on narrower windows and never drop non-empty answers.
                .replace(
                    "slash:{name:`btw`,arguments:!0},hidden:!0,enabled:!n.narrow()&&o(),run:e=>a.ask(e)",
                    "slash:{name:`btw`,arguments:!0},hidden:!0,enabled:o(),run:e=>a.ask(e)",
                )
                // Fix sidebar/panel resizing over iframes (Navegador, Contexto, Logs, Revisão):
                // disable iframe pointer-events while dragging, capture mousemove/mouseup on window,
                // handle blur/released-button safely so resize never freezes or gets stuck.
                .replace(
                    "document.body.style.userSelect=`none`,document.body.style.overflow=`hidden`,document.body.style.cursor=t.direction===`horizontal`?`col-resize`:`row-resize`,n?.setAttribute(`data-dragging`,``);let h=e=>{let n=t.direction===`horizontal`?e.clientX:e.clientY,d=t.direction===`vertical`?r===`end`?n-i:i-n:r===`start`===a?n-i:i-n;p=o+d;let h=l>0&&p<l;h!==m&&(m=h,f?.(m)),u(Math.min(c,Math.max(s,p)))},g=()=>{document.body.style.userSelect=``,document.body.style.overflow=``,document.body.style.cursor=``,n?.removeAttribute(`data-dragging`),document.removeEventListener(`mousemove`,h),document.removeEventListener(`mouseup`,g),m?d?.():f?.(!1)};document.addEventListener(`mousemove`,h),document.addEventListener(`mouseup`,g)",
                    "document.documentElement.dataset.onethyResizing=`1`,document.body.style.userSelect=`none`,document.body.style.overflow=`hidden`,document.body.style.cursor=t.direction===`horizontal`?`col-resize`:`row-resize`,n?.setAttribute(`data-dragging`,``);let done=!1,h=e=>{if(e.buttons===0){g();return}let n=t.direction===`horizontal`?e.clientX:e.clientY,d=t.direction===`vertical`?r===`end`?n-i:i-n:r===`start`===a?n-i:i-n;p=o+d;let h=l>0&&p<l;h!==m&&(m=h,f?.(m)),u(Math.min(c,Math.max(s,p)))},g=()=>{if(done)return;done=!0,delete document.documentElement.dataset.onethyResizing,document.body.style.userSelect=``,document.body.style.overflow=``,document.body.style.cursor=``,n?.removeAttribute(`data-dragging`),window.removeEventListener(`mousemove`,h,!0),window.removeEventListener(`mouseup`,g,!0),window.removeEventListener(`blur`,g),m?d?.():f?.(!1)};window.addEventListener(`mousemove`,h,!0),window.addEventListener(`mouseup`,g,!0),window.addEventListener(`blur`,g)",
                );

            // Unify the right sidebar: remove the redundant extra OnethyCode aux sidebar (DI/EI)
            // completely and register ALL OnethyCode side panels (Contexto menu,
            // Logs do Sistema, Revisão Linha a Linha) directly inside the native `region: "side"`
            // panel (the exact same sidebar used by BTW, Arquivos, Contexto, Revisão and Terminal).
            // The Navegador panel registers here too: iframe /api/browser/ui backed by
            // the unified CEF Browser Gateway (WebSocket binary frames + shared BrowserRuntime).
            let hz_start = "Hz=e=>{let t=e.sessions,[n,i]=z(),a=/(Mac|iPhone|iPad)/.test(navigator.platform);if(e.add(Ni,";
            let hz_end = ",Uz=ki(";
            if let Some(a) = patched.find(hz_start) {
                if let Some(rel_b) = patched[a..].find(hz_end) {
                    let b = a + rel_b;
                    let native_side_browser = r#"Hz=e=>{let t=e.sessions,i=e.layout,loc=()=>{try{let m=(document.cookie||"").match(/(?:^|;\s*)oc_locale=([^;]+)/);if(m)return decodeURIComponent(m[1]).toLowerCase()}catch(_){}try{let r=localStorage.getItem("opencode.global.dat:language");if(r){let p=JSON.parse(r);if(p&&p.locale)return String(p.locale).toLowerCase()}}catch(_){}return(document.documentElement.lang||navigator.language||"en").toLowerCase()},tr=d=>{let l=loc();if(l==="br"||l.startsWith("pt"))return d.pt;if(l.startsWith("es"))return d.es||d.en;if(l.startsWith("fr"))return d.fr||d.en;if(l.startsWith("de"))return d.de||d.en;return d.en},lblLogs=()=>tr({pt:"Logs do Sistema",en:"System Logs",es:"Registros del Sistema",fr:"Journaux Système",de:"Systemprotokolle"}),lblReview=()=>tr({pt:"Revisão Linha a Linha",en:"Line Review",es:"Revisión Línea por Línea",fr:"Revue Ligne par Ligne",de:"Zeilen-Review"}),lblCtx=()=>tr({pt:"Contexto",en:"Context",es:"Contexto",fr:"Contexte",de:"Kontext"}),lblBrowser=()=>tr({pt:"Navegador",en:"Browser",es:"Navegador",fr:"Navigateur",de:"Browser"}),openTab=id=>{let s=t.current();s&&i.open(`${e.id}:${id}`,s,{tab:`select`})},openCtx=()=>{let s=t.current();s&&i.open(`context:main`,s,{tab:`select`})};e.add(ji,()=>{let s=t.current();if(!s)return;return{menu:`session.panel`,id:`context-open`,title:lblCtx(),icon:`status`,order:25,opened:i.state(`context:main`,s)!==`closed`,run:openCtx}}),e.add(ji,()=>{let s=t.current();if(!s)return;return{menu:`session.panel`,id:`browser-open`,title:lblBrowser(),icon:`status`,order:30,opened:i.state(`${e.id}:browser`,s)!==`closed`,run:()=>openTab(`browser`)}}),e.add(ji,()=>{let s=t.current();if(!s)return;return{menu:`session.panel`,id:`logs-open`,title:lblLogs(),icon:`terminal`,order:40,opened:i.state(`${e.id}:logs`,s)!==`closed`,run:()=>openTab(`logs`)}}),e.add(ji,()=>{let s=t.current();if(!s)return;return{menu:`session.panel`,id:`codereview-open`,title:lblReview(),icon:`review`,order:45,opened:i.state(`${e.id}:codereview`,s)!==`closed`,run:()=>openTab(`codereview`)}});let mkTab=(id,icon,titleFn)=>({id,get title(){return titleFn()},label:()=>(()=>{var el=Vz(),sp=el.firstChild;return r(el,W(J,{name:icon,class:`shrink-0`}),sp),r(sp,titleFn),el})(),dom:{tab:`session-side-panel-${id}-tab`,panel:`session-side-panel-${id}-tabpanel`}});let mkFrame=(src,title)=>{const f=document.createElement("iframe");f.src=src;f.title=title;f.allow="clipboard-read; clipboard-write";f.style.cssText="width:100%;height:100%;border:0;flex:1;min-height:0;display:block;background:transparent;";return f};let tabLogs=mkTab(`logs`,`terminal`,lblLogs),tabReview=mkTab(`codereview`,`review`,lblReview),tabBrowser=mkTab(`browser`,`status`,lblBrowser);e.add(ta,()=>({id:`browser`,region:`side`,list:x=>x.open.includes(`browser`)?[tabBrowser]:[],closed:()=>({icon:`status`}),render:x=>{const sid=x&&x.session&&x.session.id?encodeURIComponent(x.session.id):"";const dir=x&&x.session&&x.session.directory?encodeURIComponent(x.session.directory):"";return mkFrame(`/api/browser/ui?session=${sid}&directory=${dir}`,lblBrowser())}})),e.add(ta,()=>({id:`logs`,region:`side`,list:x=>x.open.includes(`logs`)?[tabLogs]:[],closed:()=>({icon:`terminal`}),render:()=>mkFrame("/api/logs/ui",lblLogs())})),e.add(ta,()=>({id:`codereview`,region:`side`,list:x=>x.open.includes(`codereview`)?[tabReview]:[],closed:()=>({icon:`review`}),render:x=>{const sid=x&&x.session&&x.session.id?encodeURIComponent(x.session.id):"";const dir=x&&x.session&&x.session.directory?encodeURIComponent(x.session.directory):"";return mkFrame(`/api/review/ui?session=${sid}&directory=${dir}`,lblReview())}}))}"#;
                    patched.replace_range(a..b, native_side_browser);
                }
            }

            // Hard-neutralize EI() (extra icon rail) and DI() (extra OnethyCode aux sidebar)
            // while preserving SolidJS event delegation (`l(['click','input','keydown'])`) and `var OI=...`.
            if let Some(ei_start) = patched.find("function EI(){") {
                if let Some(rel_end) = patched[ei_start..].find("l([`click`,`input`,`keydown`]);var OI=t(") {
                    let di_end = ei_start + rel_end;
                    patched.replace_range(
                        ei_start..di_end,
                        "function EI(){return null}function DI(){return null}",
                    );
                }
            }

            patched = patched
                .replace(
                    "r(a,W(H,{get when(){return!m()},get children(){return[W(EI,{}),W(UA,{})]}}),null),r(i,W(H,{get when(){return!m()},get children(){return W(DI,{})}}),null)",
                    "r(a,W(H,{get when(){return!m()},get children(){return W(UA,{})}}),null)",
                )
                .replace(
                    "e.$$click=()=>g.toggleAuxOpen()",
                    "e.$$click=()=>{const b=document.querySelector('[data-slot=\"session-review-toggle\"] button');if(b)b.click()}",
                )
                .replace(
                    "onSelect:()=>r.toggleAuxOpen()",
                    "onSelect:()=>{const b=document.querySelector('[data-slot=\"session-review-toggle\"] button');if(b)b.click()}",
                )
                .replace(
                    "onSelect:()=>{r.setFilesMode(`tree`),r.openAuxTab(`files`)}",
                    "onSelect:()=>{t.trigger(`file.browse`)}",
                )
                .replace(
                    "onSelect:()=>r.openFilesSearch()",
                    "onSelect:()=>{t.trigger(`file.browse`)}",
                )
                .replace(
                    "n.platform===`desktop`?await e.onAddProject():u(e=>!e)",
                    "(n.platform===`desktop`||!!n.openDirectoryPickerDialog)?await e.onAddProject():u(e=>!e)",
                )
                .replace(
                    "i.platform===`desktop`&&A()",
                    "(i.platform===`desktop`||!!i.revealPath)&&A()",
                )
                .replace(
                    "t.platform===`desktop`&&!!t.revealPath",
                    "!!t.revealPath",
                )
                .replace(
                    ",{id:`extensions`,labelEn:`Extensions`,labelPt:`Extensions`,icon:OE}",
                    "",
                )
                .replace(
                    r#"mN=t(`<span class="text-[10.5px] text-v2-text-text-faint">10`)"#,
                    r#"mN=t(`<span class="text-[10.5px] text-v2-text-text-faint">9`)"#,
                )
                .replace(
                    ",{id:`workbench.customizations.extensions`,title:u(`Manage Extensions`,`Gerenciar Extensões`),category:`OnethyCode`,slash:`extensions`,onSelect:()=>e(`/customizations/extensions`)}",
                    "",
                )
                .replace(
                    "inboxShowAll:!1}),F=0,I=async e=>{",
                    "inboxShowAll:!1,archivedLoaded:!1,hookCount:0}),F=0,I=async e=>{",
                )
                .replace(
                    "P(`agentCount`,0),P(`pluginCount`,0)",
                    "P(`agentCount`,0),P(`pluginCount`,0),P(`hookCount`,0)",
                )
                .replace(
                    "e.sdk.api.plugin.list({location:t}).then(e=>P(`pluginCount`,e.data.length)).catch(()=>void 0)",
                    r#"e.sdk.api.plugin.list({location:t}).then(e=>P(`pluginCount`,e.data.length)).catch(()=>void 0),fetch("/api/experimental/hooks?directory="+encodeURIComponent(t.directory||"")).then(r=>r.json()).then(d=>P(`hookCount`,Array.isArray(d?.data)?d.data.length:0)).catch(()=>void 0)"#,
                )
                .replace(
                    "hooks:a||void 0,",
                    "hooks:(N.hookCount||a)||void 0,",
                )
                .replace(
                    "a&&P(`archivedSessions`,a.data)",
                    "a&&(P(`archivedSessions`,a.data),P(`archivedLoaded`,!0))",
                )
                .replace(
                    "P(`archivedSessions`,[]),P(`loading`,!1)",
                    "P(`archivedSessions`,[]),P(`archivedLoaded`,!1),P(`loading`,!1)",
                )
                .replace(
                    "!e||t!==`connected`||!n||N.archivedSessions.length>0||I({includeArchived:!0})",
                    "!e||t!==`connected`||!n||N.archivedLoaded||N.archivedSessions.length>0||I({includeArchived:!0})",
                )
                .replace(
                    "function GA(){let e={enabled:!1,tier:`default`,thinkingRouting:!0,selectedModels:void 0};if(typeof localStorage>`u`)return e;try{let t=localStorage.getItem(WA);if(!t)return e;let n=JSON.parse(t),r=n.tier===`efficiency`||n.tier===`balanced`||n.tier===`intelligence`?n.tier:`default`,i=Array.isArray(n.selectedModels)&&n.selectedModels.every(e=>typeof e==`string`)&&n.selectedModels.length>0?n.selectedModels:void 0;return{enabled:n.enabled===!0,tier:r,thinkingRouting:n.thinkingRouting!==!1,selectedModels:i}}catch{return e}}var[KA,qA]=$e({...GA(),lastDecision:void 0});function JA(){if(typeof localStorage<`u`)try{let e={enabled:KA.enabled,tier:KA.tier,thinkingRouting:KA.thinkingRouting,selectedModels:KA.selectedModels};localStorage.setItem(WA,JSON.stringify(e))}catch{}}",
                    r#"function GA(){let e={enabled:!1,tier:`default`,thinkingRouting:!1,selectedModels:void 0};if(typeof localStorage>`u`)return e;try{let t=localStorage.getItem(WA);if(!t)return e;let n=JSON.parse(t),r=n.tier===`efficiency`||n.tier===`balanced`||n.tier===`intelligence`?n.tier:`default`,i=Array.isArray(n.selectedModels)&&n.selectedModels.every(e=>typeof e==`string`)&&n.selectedModels.length>0?n.selectedModels:void 0;return{enabled:n.enabled===!0,tier:r,thinkingRouting:n.v2===1?n.thinkingRouting===!0:!1,selectedModels:i}}catch{return e}}var[KA,qA]=$e({...GA(),lastDecision:void 0});function __syncAutoMode(){if(typeof fetch!==`function`)return;fetch(`/api/config`,{method:`PATCH`,headers:{'Content-Type':`application/json`},body:JSON.stringify({automode:{enabled:!!KA.enabled,tier:KA.tier===`default`?`auto`:KA.tier,thinkingRouting:!!KA.thinkingRouting,selectedModels:Array.isArray(KA.selectedModels)&&KA.selectedModels.length>0?KA.selectedModels:null}})}).catch(()=>void 0)}function JA(){if(typeof localStorage<`u`)try{let e={v2:1,enabled:KA.enabled,tier:KA.tier,thinkingRouting:KA.thinkingRouting,selectedModels:KA.selectedModels};localStorage.setItem(WA,JSON.stringify(e))}catch{}__syncAutoMode()}typeof window<`u`&&setTimeout(__syncAutoMode,350);"#,
                )
                .replace(
                    "disable(){U(()=>{qA(`enabled`,!1),JA()})},toggleEnabled(){U(()=>{qA(`enabled`,!KA.enabled),JA()})},",
                    "disable(){U(()=>{qA(`enabled`,!1),qA(`lastDecision`,void 0),JA()})},toggleEnabled(){U(()=>{let n=!KA.enabled;qA(`enabled`,n),n||qA(`lastDecision`,void 0),JA()})},",
                )
                .replace(
                    r#"le=e=>{let t=h.activeServer()??d.visible[0]??d.list[0];if(!t)return;let n=Un.key(t);g.unhideProject(pt(e)),h.activeServerCtx()?.projects.touch(e),f.home.setSelection({server:n,directory:e}),m.newDraft({server:n,directory:e},``)}"#,
                    r#"le=async e=>{let t=h.activeServer()??d.visible[0]??d.list[0];if(!t)return;let n=Un.key(t),ctx=h.activeServerCtx();const added=ctx?await ctx.projects.add(e).catch(()=>void 0):void 0;const dir=added?.worktree||e;g.unhideProject(pt(dir)),ctx?.projects.touch(dir),f.home.setSelection({server:n,directory:dir}),m.newDraft({server:n,directory:dir},``)}"#,
                )
                .replace(
                    r#"we=async()=>{let e=h.activeServer()??y.visible[0]??y.list[0];e?S({server:e,title:T(`Add Project Folder`,`Adicionar Pasta de Projeto`),onSelect:e=>{let t=Array.isArray(e)?e[0]:e;t&&Ce(t)}}):P(`showAddProjectInput`,!N.showAddProjectInput)}"#,
                    r#"we=async()=>{let e=h.activeServer()??y.visible[0]??y.list[0];e?S({server:e,title:T(`Add Project Folder`,`Adicionar Pasta de Projeto`),onSelect:e=>{let t=Array.isArray(e)?e[0]:e;t&&Ce(t)}}):P(`showAddProjectInput`,!N.showAddProjectInput)},__onethyGitHook=(typeof window!=="undefined"&&(window.__onethyAddProjectForGit=async(keepRoute=!0)=>{let srv=h.activeServer()??y.visible[0]??y.list[0],ctx=h.activeServerCtx();if(!srv||!ctx)return!1;const applyDir=async dir=>{let t=String(dir||"").trim();if(!t)return!1;let added=await ctx.projects.add(t).catch(()=>void 0);let work=added?.worktree||t,sk=Un.key(srv);_.unhideProject(pt(work)),ctx.projects.touch(work),b.home.setSelection({server:sk,directory:work});L({variant:`success`,title:T(`Project opened`,`Projeto aberto`),description:added?.name?.trim()||Wi(work)||work});if(!keepRoute)await x.newDraft({server:sk,directory:work},``);return!0};return await new Promise(resolve=>{S({server:srv,title:T(`Add or Open Project Folder`,`Adicionar ou Abrir Pasta de Projeto`),onSelect:sel=>{let p=Array.isArray(sel)?sel[0]:sel;if(!p){resolve(!1);return}applyDir(p).then(resolve).catch(()=>resolve(!1))}})})}))"#,
                )
                .replace(
                    "routeForPrompt(e,t,n){let r=ui({promptText:e,candidates:t,selectedKeys:KA.selectedModels,tier:KA.tier,thinkingRouting:KA.thinkingRouting,activeProviderID:n?.activeProviderID,favorites:n?.favorites,recents:n?.recents});return r&&qA(`lastDecision`,r),r}",
                    "routeForPrompt(e,t,n){if(!KA.enabled)return;let r=ui({promptText:e,candidates:t,selectedKeys:KA.selectedModels,tier:KA.tier,thinkingRouting:KA.thinkingRouting,activeProviderID:n?.activeProviderID,favorites:n?.favorites,recents:n?.recents});return r&&qA(`lastDecision`,r),r}",
                )
                .replace(
                    "l=K(()=>{let t=oa(o(),c()?.revert?.messageID);if(!t)return;let n=PI(e.session,t.model)?.model,r=t.tokens.input+t.tokens.output+t.tokens.reasoning+t.tokens.cache.read+t.tokens.cache.write;return{total:r,usage:n?.limit.context?Math.round(r/n.limit.context*100):null}}),u=K(()=>new Intl.NumberFormat(i.locale(),{notation:`compact`,maximumFractionDigits:0}).format(l()?.total??0).toLocaleLowerCase(i.locale()))",
                    r#"l=K(()=>{let t=oa(o(),c()?.revert?.messageID),st=c()?.tokens,sum=x=>x?Number(x.input||0)+Number(x.output||0)+Number(x.reasoning||0)+Number(x.cache?.read||0)+Number(x.cache?.write||0):0,r=sum(t?.tokens);if(r<=0)r=sum(st);if(r<=0&&!t)return;let mdl=t?.model??c()?.model,n=mdl?PI(e.session,mdl)?.model:void 0,lim=n?.limit?.context||2e5,pct=r>0?Math.max(1,Math.min(100,Math.round(r/lim*100))):0;return{total:r,usage:pct}}),u=K(()=>{let v=l()?.total??0;if(v>=1e6)return(v/1e6).toFixed(1).replace(/\.0$/,"")+"m";if(v>=1e4)return Math.round(v/1e3)+"k";if(v>=1e3)return(v/1e3).toFixed(1).replace(/\.0$/,"")+"k";return String(v)})"#,
                )
                .replace(
                    "get value(){return p(()=>a()===`indicator`)()?v():t.t(`usage.toggle`)}",
                    "get value(){return l()?v():t.t(`usage.toggle`)}",
                );

            if patched.len() != text.len() {
                return (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
                        (header::PRAGMA, "no-cache"),
                    ],
                    Body::from(patched),
                )
                    .into_response();
            }
        }
    }

    if file.starts_with("host-apis-") && file.ends_with(".js") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            let patched = text.replace(
                "if(He(t.platform,r.server)===`native`&&t.platform===`desktop`){",
                r#"if(typeof t.openDirectoryPickerDialog==="function"&&(z.local(r.server)||/^(127\.0\.0\.1|localhost|\[::1\])$/i.test((r.server?.http?.url??"").replace(/^https?:\/\//i,"").split(/[/:]/)[0]))){"#,
            );
            if patched.len() != text.len() {
                return (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
                        (header::PRAGMA, "no-cache"),
                    ],
                    Body::from(patched),
                )
                    .into_response();
            }
        }
    }

    if file.starts_with("current-tool-state-") && file.ends_with(".js") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            let patched = text.replace(
                "if(e.name===`patch`)return n;if(e.name===`read`&&e.state.status===`completed`&&E(f(e)))return!0;if(e.name!==`edit`&&e.name!==`write`)return;if(!n)return!1;let r=p(e).files;return!Array.isArray(r)||r.length===0||!r.every(e=>!!e&&typeof e==`object`&&`status`in e&&e.status===`deleted`)",
                "if([`edit`,`edit_file`,`write`,`write_file`,`patch`,`apply_patch`,`delete_file`].includes(e.name))return!0;if((e.name===`read`||e.name===`read_file`)&&e.state.status===`completed`&&E(f(e)))return!0",
            );
            if patched.len() != text.len() {
                return (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
                        (header::PRAGMA, "no-cache"),
                    ],
                    Body::from(patched),
                )
                    .into_response();
            }
        }
    }

    if file.starts_with("promise-") && file.ends_with(".js") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            let patched = text.replace(
                "function N(e,t){if(!t||t.length===0)return[...e];let n=new Set(t),r=e.filter(e=>n.has(A(e.providerID,e.id)));return r.length>0?r:[...e]}",
                "function N(e,t){if(!t||t.length===0)return[...e];let n=new Set(t);return e.filter(e=>n.has(A(e.providerID,e.id)))}",
            );
            if patched.len() != text.len() {
                return (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
                        (header::PRAGMA, "no-cache"),
                    ],
                    Body::from(patched),
                )
                    .into_response();
            }
        }
    }

    if file.starts_with("server-unavailable-panel-") && file.ends_with(".js") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            let patched = text.replace(
                "flex flex-wrap items-center justify-between gap-2.5 p-3 rounded-lg bg-v2-surface-surface-raised border border-v2-border-border-base shrink-0",
                "onethy-fusion-auto-strip hidden",
            );
            if patched.len() != text.len() {
                return (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
                        (header::PRAGMA, "no-cache"),
                    ],
                    Body::from(patched),
                )
                    .into_response();
            }
        }
    }

    if file.starts_with("view-") && file.ends_with(".js") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            if text.contains("No open project workspace") {
                let patched = text
                    .replace(
                        r#"return(()=>{var e=Le(),t=e.firstChild,r=t.nextSibling;return n(e,h(y,{size:28,class:`text-v2-icon-icon-muted`}),t),n(t,()=>M(`No open project workspace`,`Nenhum projeto aberto`)),n(r,()=>M(`Select or open a project in the sidebar to manage commits, branches, stashes, worktrees, and remotes.`,`Selecione ou abra um projeto na barra lateral para gerenciar commits, branches, stashes, worktrees e remotes.`)),e})()"#,
                        r#"return(()=>{var el=Le(),t=el.firstChild,r=t.nextSibling;n(el,h(y,{size:28,class:`text-v2-icon-icon-muted`}),t);n(t,()=>M(`No open project workspace`,`Nenhum projeto aberto`));n(r,()=>M(`Select or open a project to manage commits, branches, stashes, worktrees, and remotes.`,`Selecione ou adicione um projeto para gerenciar commits, branches, stashes, worktrees e remotes.`));const btn=document.createElement("button");btn.type="button";btn.className="mt-3 inline-flex h-8 items-center gap-2 rounded-[6px] bg-v2-text-text-base px-3.5 text-[12px] font-medium text-v2-background-bg-base hover:opacity-90 cursor-pointer";btn.innerHTML=`<svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 10v6"/><path d="M9 13h6"/><path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/></svg><span>${M("Add Project","Adicionar projeto")}</span>`;btn.onclick=()=>void window.__onethyAddProjectForGit?.(!0);el.appendChild(btn);return el})()"#,
                    )
                    .replace(
                        r#"n(s,()=>M(`Initialize Git Repository`,`Inicializar Repositório Git`)),n(t,h(f,{get when(){return oe()},children:e=>(()=>{var t=Be();return n(t,e),t})()}),null),d(()=>o.disabled=Q()),t})()"#,
                        r#"n(s,()=>M(`Initialize Git Repository`,`Inicializar Repositório Git`)),(()=>{const btn=document.createElement("button");btn.type="button";btn.className="mt-2 inline-flex h-8 items-center gap-1.5 rounded-[6px] border border-v2-border-border-base bg-v2-background-bg-layer-01 px-3 text-[12px] font-medium text-v2-text-text-base hover:bg-v2-overlay-simple-overlay-hover cursor-pointer";btn.innerHTML=`<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 10v6"/><path d="M9 13h6"/><path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/></svg><span>${M("Open Another Project","Abrir / Adicionar outro projeto")}</span>`;btn.onclick=()=>void window.__onethyAddProjectForGit?.(!0);t.appendChild(btn)})(),n(t,h(f,{get when(){return oe()},children:e=>(()=>{var t=Be();return n(t,e),t})()}),null),d(()=>o.disabled=Q()),t})()"#,
                    )
                    .replace(
                        r#"n(b,h(T,{placement:`bottom`,get value(){return M(`Refresh`,`Atualizar`)},get children(){var e=we();return e.$$click=()=>void Hn(),n(e,h(C,{name:`refresh`,size:`small`,class:`size-3.5`})),d(()=>e.disabled=Q()),e}}),null)"#,
                        r#"(()=>{const btn=document.createElement("button");btn.type="button";btn.className="inline-flex h-7 items-center gap-1.5 rounded-[5px] border border-v2-border-border-base bg-v2-background-bg-layer-01 px-2 text-[11.5px] font-medium text-v2-text-text-base hover:bg-v2-overlay-simple-overlay-hover cursor-pointer";btn.title=M("Add or switch project folder","Adicionar ou trocar pasta de projeto");btn.innerHTML=`<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 10v6"/><path d="M9 13h6"/><path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/></svg><span>${M("Project","+ Projeto")}</span>`;btn.onclick=()=>void window.__onethyAddProjectForGit?.(!0);b.appendChild(btn)})(),n(b,h(T,{placement:`bottom`,get value(){return M(`Refresh`,`Atualizar`)},get children(){var e=we();return e.$$click=()=>void Hn(),n(e,h(C,{name:`refresh`,size:`small`,class:`size-3.5`})),d(()=>e.disabled=Q()),e}}),null)"#,
                    );
                if patched.len() != text.len() {
                    return (
                        [
                            (header::CONTENT_TYPE, mime),
                            (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
                            (header::PRAGMA, "no-cache"),
                        ],
                        Body::from(patched),
                    )
                        .into_response();
                }
            }
        }
    }

    if file.starts_with("route-") && file.ends_with(".js") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            let mut patched = text.clone();
            if patched.contains("CustomizationsRoute") {
                patched = patched
                    .replace(
                        ",{id:`extensions`,titleEn:`Extensions`,titlePt:`Extensões`,descEn:`Manage installed extensions, update checks, and runtime modules.`,descPt:`Gerencie extensões instaladas, atualizações e módulos de runtime.`,icon:_}",
                        "",
                    )
                    .replace(
                        "a(o,{get when(){return t()===`extensions`},get children(){return a(Rn,{})}})",
                        "a(o,{get when(){return t()===`extensions`},get children(){return a(Me,{})}})",
                    )
                    .replace(
                        "let n=await e.sdk.api.file.list({path:X,location:t}).then(e=>e.data.filter(e=>e.type===`file`&&e.path.endsWith(`.json`))).catch(()=>[])",
                        r#"let __gh=await fetch("/api/experimental/hooks?directory="+encodeURIComponent(t?.directory||"")).then(r=>r.json()).then(d=>Array.isArray(d?.data)?d.data:[]).catch(()=>[]),n=await e.sdk.api.file.list({path:X,location:t}).then(e=>e.data.filter(e=>e.type===`file`&&e.path.endsWith(`.json`))).catch(()=>[])"#,
                    )
                    .replace(
                        "f(`hooks`,a),f(`logLines`,",
                        "f(`hooks`,[...a,...__gh.filter(x=>!a.some(y=>y.id===x.id))]),f(`logLines`,",
                    )
                    // Full MCP management: Edit existing MCPs, rename, Remove All, hide fake onethy-playwright card, and remove OpenCode hint.
                    .replace(
                        "y=c(()=>{if(!h())return!1;let e=d.query.trim().toLowerCase();return!e||[q,`playwright`,`browser`,`navegador`,`nativo`,`native`,`sempre ativo`,`always active`,`connected`].some(t=>t.includes(e))})",
                        "y=c(()=>!1)",
                    )
                    .replace(
                        "`${_().filter(e=>e.status.status===`connected`).length+ +!!h()}/${_().length+ +!!h()}`",
                        "`${_().filter(e=>e.status.status===`connected`).length}/${_().length}`",
                    )
                    .replace(
                        "showAdd:!1,addMode:`remote`,addName:``,addCommand:``,addUrl:``,adding:!1}",
                        "showAdd:!1,editOriginal:void 0,addMode:`remote`,addName:``,addCommand:``,addUrl:``,adding:!1}",
                    )
                    .replace(
                        "E=async e=>{e.preventDefault();let t=r.activeServerCtx(),n=m();if(!t||!n||d.adding)return;let a=d.addName.trim();if(!a)return;let o=d.addMode===`remote`?{type:`remote`,url:d.addUrl.trim(),enabled:!0}:{type:`local`,command:d.addCommand.trim().split(/\\s+/).filter(Boolean),enabled:!0};f(`adding`,!0);let s=await t.sdk.api.experimental.mcp.add({location:n,server:a,config:o}).then(()=>!0).catch(e=>(p({variant:`error`,title:u(`Failed to add MCP server`,`Falha ao adicionar servidor MCP`),description:e instanceof Error?e.message:String(e)}),!1));f(`adding`,!1),s&&(i(()=>{f(`showAdd`,!1),f(`addName`,``),f(`addCommand`,``),f(`addUrl`,``)}),p({variant:`success`,title:u(`MCP server added`,`Servidor MCP adicionado`),description:a}),await b())},",
                        r#"__editMcp=async srv=>{let n=m();if(!n||d.busyServer)return;f(`busyServer`,srv.name);try{const res=await fetch(`/api/experimental/mcp/${encodeURIComponent(srv.name)}?directory=${encodeURIComponent(n.directory||"")}`);const cfg=res.ok?await res.json():{};i(()=>{f(`editOriginal`,srv.name);f(`addName`,cfg.name||srv.name);f(`addMode`,cfg.type===`local`?`local`:`remote`);f(`addUrl`,cfg.url||``);f(`addCommand`,Array.isArray(cfg.command)?cfg.command.join(` `):(cfg.command||``));f(`showAdd`,!0)})}catch(e){p({variant:`error`,title:u(`Failed to load MCP config`,`Falha ao carregar configuração MCP`),description:e instanceof Error?e.message:String(e)})}finally{f(`busyServer`,void 0)}},__removeAllMcp=async()=>{let n=m();if(!n||d.busyServer)return;if(typeof window!==`undefined`&&!window.confirm(u(`Remove all MCP servers?`,`Remover todos os servidores MCP?`)))return;f(`busyServer`,`__all__`);try{const res=await fetch(`/api/experimental/mcp?directory=${encodeURIComponent(n.directory||"")}`,{method:`DELETE`});if(!res.ok)throw Error(`HTTP `+res.status);p({variant:`default`,title:u(`All MCP servers removed`,`Todos os servidores MCP removidos`)});await b()}catch(e){p({variant:`error`,title:u(`Failed to remove MCP servers`,`Falha ao remover servidores MCP`),description:e instanceof Error?e.message:String(e)})}finally{f(`busyServer`,void 0)}},E=async e=>{e.preventDefault();let t=r.activeServerCtx(),n=m();if(!t||!n||d.adding)return;let a=d.addName.trim();if(!a)return;let o=d.addMode===`remote`?{type:`remote`,url:d.addUrl.trim(),enabled:!0}:{type:`local`,command:d.addCommand.trim().split(/\s+/).filter(Boolean),enabled:!0},wasEdit=!!d.editOriginal,prev=d.editOriginal;f(`adding`,!0);let s=await(wasEdit?fetch(`/api/experimental/mcp/${encodeURIComponent(a)}?directory=${encodeURIComponent(n.directory||"")}`,{method:`PUT`,headers:{'Content-Type':`application/json`},body:JSON.stringify({config:o,enabled:!0,previousName:prev})}).then(r=>{if(!r.ok)throw Error(`HTTP `+r.status);return!0}):t.sdk.api.experimental.mcp.add({location:n,server:a,config:o}).then(()=>!0)).catch(e=>(p({variant:`error`,title:wasEdit?u(`Failed to update MCP server`,`Falha ao atualizar servidor MCP`):u(`Failed to add MCP server`,`Falha ao adicionar servidor MCP`),description:e instanceof Error?e.message:String(e)}),!1));f(`adding`,!1),s&&(i(()=>{f(`showAdd`,!1),f(`editOriginal`,void 0),f(`addName`,``),f(`addCommand`,``),f(`addUrl`,``)}),p({variant:`success`,title:wasEdit?u(`MCP server updated`,`Servidor MCP atualizado`):u(`MCP server added`,`Servidor MCP adicionado`),description:a}),await b())},"#,
                    )
                    .replace(
                        "a(L,{variant:`contrast`,size:`normal`,onClick:()=>f(`showAdd`,!d.showAdd),get children(){return[a(S,{size:14}),(()=>{var e=Re();return j(e,()=>u(`Add MCP Server`,`Adicionar Servidor MCP`)),e})()]}})]}",
                        "a(n,{get when(){return _().length>0},get children(){return a(L,{variant:`ghost-muted`,size:`normal`,class:`text-v2-state-fg-danger`,get disabled(){return!!d.busyServer},onClick:()=>void __removeAllMcp(),get children(){return u(`Remove All`,`Remover Todos`)}})}}),a(L,{variant:`contrast`,size:`normal`,onClick:()=>{i(()=>{f(`editOriginal`,void 0),f(`addName`,``),f(`addCommand`,``),f(`addUrl`,``),f(`showAdd`,!d.showAdd)})},get children(){return[a(S,{size:14}),(()=>{var e=Re();return j(e,()=>u(`Add MCP Server`,`Adicionar Servidor MCP`)),e})()]}})]}",
                    )
                    .replace(
                        "j(i,()=>u(`Add Runtime MCP Server`,`Adicionar Servidor MCP em Tempo de Execução`)),j(o,()=>u(`For permanent config, also declare in opencode.json`,`Para persistir permanentemente, declare em opencode.json`))",
                        "j(i,()=>d.editOriginal?u(`Edit MCP Server`,`Editar Servidor MCP`):u(`Add MCP Server`,`Adicionar Servidor MCP`)),j(o,()=>u(`Saved automatically in OnethyCode configuration`,`Salvo automaticamente na configuração do OnethyCode`))",
                    )
                    .replace(
                        "onClick:()=>f(`showAdd`,!1),get children(){return u(`Cancel`,`Cancelar`)}}),null),j(v,a(L,{type:`submit`,variant:`contrast`,size:`normal`,get disabled(){return d.adding},get children(){return F(()=>!!d.adding)()?u(`Connecting...`,`Conectando...`):u(`Add & Connect`,`Adicionar e Conectar`)}})",
                        "onClick:()=>{i(()=>{f(`showAdd`,!1),f(`editOriginal`,void 0)})},get children(){return u(`Cancel`,`Cancelar`)}}),null),j(v,a(L,{type:`submit`,variant:`contrast`,size:`normal`,get disabled(){return d.adding},get children(){return F(()=>!!d.adding)()?u(`Saving...`,`Salvando...`):d.editOriginal?u(`Save Changes`,`Salvar Alterações`):u(`Add & Connect`,`Adicionar e Conectar`)}})",
                    )
                    .replace(
                        "j(p,a(L,{variant:`ghost-muted`,size:`small`,class:`text-v2-state-fg-danger`,get disabled(){return d.busyServer===r.name},onClick:()=>void T(r),get children(){return u(`Remove`,`Remover`)}}),null)",
                        "j(p,a(L,{variant:`ghost-muted`,size:`small`,get disabled(){return d.busyServer===r.name},onClick:()=>void __editMcp(r),get children(){return u(`Edit`,`Editar`)}}),null),j(p,a(L,{variant:`ghost-muted`,size:`small`,class:`text-v2-state-fg-danger`,get disabled(){return d.busyServer===r.name},onClick:()=>void T(r),get children(){return u(`Remove`,`Remover`)}}),null)",
                    );
            }
            if patched.contains("pd.register({name:`edit`") {
                patched = patched
                    .replace(
                        "c.active||(c.active=!0,document.body.style.userSelect=`none`)",
                        "c.active||(c.active=!0,document.documentElement.dataset.onethyResizing=`1`,document.body.style.userSelect=`none`)",
                    )
                    .replace(
                        "let a=t.target;document.body.style.userSelect=``,document.body.style.cursor=``",
                        "let a=t.target;delete document.documentElement.dataset.onethyResizing,document.body.style.userSelect=``,document.body.style.cursor=``",
                    )
                    .replace(
                        "function sd(e){return e.state.status!==`error`&&(e.name===`edit`||e.name===`write`||e.name===`patch`)}",
                        "function sd(e){return e.state.status!==`error`&&[`edit`,`edit_file`,`write`,`write_file`,`patch`,`apply_patch`,`delete_file`].includes(e.name)}",
                    )
                    .replace(
                        "e.name===`patch`||e.name===`edit`||e.name===`write`",
                        "[`patch`,`apply_patch`,`edit`,`edit_file`,`write`,`write_file`,`delete_file`].includes(e.name)",
                    )
                    .replace(
                        "(e.name===`edit`||e.name===`write`||e.name===`patch`)&&n",
                        "[`edit`,`edit_file`,`write`,`write_file`,`patch`,`apply_patch`,`delete_file`].includes(e.name)&&n",
                    )
                    .replace(
                        "let t=e.tools[0]?.name;return t===`edit`||t===`write`?t:`patch`",
                        "let t=e.tools[0]?.name;return t===`edit`||t===`edit_file`?`edit`:t===`write`||t===`write_file`?`write`:`patch`",
                    )
                    .replace(
                        "if(e.tool===`read`||e.tool===`edit`||e.tool===`write`)return xn(n.path??``)",
                        "if([`read`,`read_file`,`edit`,`edit_file`,`write`,`write_file`,`delete_file`].includes(e.tool))return xn(n.path??``)",
                    )
                    .replace(
                        "function Fs(e,t){let n=e.store.provider?.all?.get(t.providerID)?.models?.[t.id]?.name??t.id;return!t.variant||t.variant===\"default\"?[{label:n}]:[{label:n},{label:t.variant[0]?.toUpperCase()+t.variant.slice(1),variant:!0}]}",
                        r#"function __onethyLang(){try{let m=(document.cookie||"").match(/(?:^|;\s*)oc_locale=([^;]+)/);if(m)return decodeURIComponent(m[1]).toLowerCase()}catch(_){}try{let r=localStorage.getItem("opencode.global.dat:language");if(r){let p=JSON.parse(r);if(p&&p.locale)return String(p.locale).toLowerCase()}}catch(_){}return(document.documentElement.lang||navigator.language||"en").toLowerCase()}function __onethyFmtEffort(v){let l=__onethyLang(),k=String(v||"default").toLowerCase(),pt=l==="br"||l.startsWith("pt"),es=l.startsWith("es"),fr=l.startsWith("fr"),de=l.startsWith("de"),pre=pt?"Pensamento":es?"Pensamiento":fr?"Réflexion":de?"Denken":"Thinking",tbl=pt?{default:"Padrão",none:"Desligado",off:"Desligado",minimal:"Mínimo",low:"Baixo",medium:"Médio",high:"Alto",xhigh:"Muito alto",max:"Máximo"}:es?{default:"Predeterminado",none:"Desactivado",off:"Desactivado",minimal:"Mínimo",low:"Bajo",medium:"Medio",high:"Alto",xhigh:"Muy alto",max:"Máximo"}:fr?{default:"Défaut",none:"Désactivé",off:"Désactivé",minimal:"Minimal",low:"Faible",medium:"Moyen",high:"Élevé",xhigh:"Très élevé",max:"Max"}:de?{default:"Standard",none:"Aus",off:"Aus",minimal:"Minimal",low:"Niedrig",medium:"Mittel",high:"Hoch",xhigh:"Sehr hoch",max:"Max"}:{default:"Default",none:"Off",off:"Off",minimal:"Minimal",low:"Low",medium:"Medium",high:"High",xhigh:"Very High",max:"Max"};return`${pre}: ${tbl[k]||(k[0]?.toUpperCase()+k.slice(1))}`}function Fs(e,t){let n=e.store.provider?.all?.get(t.providerID)?.models?.[t.id]?.name??t.id;return[{label:n},{label:__onethyFmtEffort(t.variant),variant:!0}]}"#,
                    )
                    .replace(
                        "m=H(()=>[...f()?[]:u(),...[d(),l()?n.t(`ui.message.interrupted`):``].flatMap(e=>e?[{label:e}]:[])])",
                        "m=H(()=>[...u(),...[d(),l()?n.t(`ui.message.interrupted`):``].flatMap(e=>e?[{label:e}]:[])])",
                    )
                    .replace(
                        "get when(){return e.showCopy},get children(){return y()}",
                        "get when(){return e.showCopy||e.message.time.completed===void 0},get children(){return y()}",
                    )
                    .replace(
                        "[`edit`,`ui.messagePart.title.edit`],[`write`,`ui.messagePart.title.write`]",
                        "[`edit`,`ui.messagePart.title.edit`],[`edit_file`,`ui.messagePart.title.edit`],[`write`,`ui.messagePart.title.write`],[`write_file`,`ui.messagePart.title.write`],[`delete_file`,`ui.common.delete`],[`apply_patch`,`ui.tool.patch`]",
                    )
                    .replace(
                        "case`edit`:return t.t(`ui.messagePart.title.edit`);case`write`:return t.t(`ui.messagePart.title.write`);case`patch`:return t.t(`ui.tool.patch`);",
                        r#"case`edit`:case`edit_file`:return t.t(`ui.messagePart.title.edit`);case`write`:case`write_file`:return t.t(`ui.messagePart.title.write`);case`patch`:case`apply_patch`:return t.t(`ui.tool.patch`);case`delete_file`:{let l=__onethyLang();return l==="br"||l.startsWith("pt")?"Excluir":l.startsWith("es")?"Eliminar":l.startsWith("fr")?"Supprimer":l.startsWith("de")?"Löschen":"Delete"}"#,
                    )
                    .replace(
                        "r(s,M(k,{get children(){return[M(z,{get when(){return i().type===`add`},get children(){var e=Ou();return r(e,()=>t.t(`ui.patch.action.created`)),e}}),M(z,{get when(){return i().type===`delete`},get children(){var e=ku();return r(e,()=>t.t(`ui.patch.action.deleted`)),e}}),M(z,{when:!0,get children(){return M(Or,{appearance:`standard`,get changes(){return{additions:i().additions,deletions:i().deletions}}})}})]}}),null)",
                        "r(s,M(k,{get children(){return[M(z,{get when(){return i().type===`add`},get children(){return[(()=>{var e=Ou();return r(e,()=>t.t(`ui.patch.action.created`)),e})(),M(O,{get when(){return i().additions>0||i().deletions>0},get children(){return M(Or,{appearance:`standard`,get changes(){return{additions:i().additions,deletions:i().deletions}}})}})]}}),M(z,{get when(){return i().type===`delete`},get children(){return[(()=>{var e=ku();return r(e,()=>t.t(`ui.patch.action.deleted`)),e})(),M(O,{get when(){return i().additions>0||i().deletions>0},get children(){return M(Or,{appearance:`standard`,get changes(){return{additions:i().additions,deletions:i().deletions}}})}})]}}),M(z,{when:!0,get children(){return M(Or,{appearance:`standard`,get changes(){return{additions:i().additions,deletions:i().deletions}}})}})]}}),null)",
                    )
                    .replace(
                        "get children(){return M(hd,{get children(){return M(R,{get each(){return i()},",
                        r#"get children(){return[(()=>{const bar=document.createElement("div");bar.className="onethy-diff-summary";D(()=>{const list=i();let addF=0,delF=0,modF=0,addL=0,delL=0;for(const f of list){if(f.type==="add")addF++;else if(f.type==="delete")delF++;else modF++;addL+=Number(f.additions||0);delL+=Number(f.deletions||0)}const l=__onethyLang(),pt=l==="br"||l.startsWith("pt"),es=l.startsWith("es"),fr=l.startsWith("fr"),de=l.startsWith("de"),w=[];if(addF)w.push(pt?(addF===1?"1 arquivo criado":`${addF} arquivos criados`):es?(addF===1?"1 archivo creado":`${addF} archivos creados`):fr?(addF===1?"1 fichier créé":`${addF} fichiers créés`):de?(addF===1?"1 Datei erstellt":`${addF} Dateien erstellt`):(addF===1?"1 file created":`${addF} files created`));if(modF)w.push(pt?(modF===1?"1 editado":`${modF} editados`):es?(modF===1?"1 editado":`${modF} editados`):fr?(modF===1?"1 modifié":`${modF} modifiés`):de?(modF===1?"1 bearbeitet":`${modF} bearbeitet`):(modF===1?"1 edited":`${modF} edited`));if(delF)w.push(pt?(delF===1?"1 excluído":`${delF} excluídos`):es?(delF===1?"1 eliminado":`${delF} eliminados`):fr?(delF===1?"1 supprimé":`${delF} supprimés`):de?(delF===1?"1 gelöscht":`${delF} gelöscht`):(delF===1?"1 deleted":`${delF} deleted`));bar.innerHTML="";const lbl=document.createElement("span");lbl.className="onethy-diff-summary-lbl";lbl.textContent=w.join(" · ");bar.appendChild(lbl);if(addL>0){const sp=document.createElement("span");sp.className="onethy-diff-add";sp.textContent=`+${addL}`;bar.appendChild(sp)}if(delL>0){const sp=document.createElement("span");sp.className="onethy-diff-del";sp.textContent=`-${delL}`;bar.appendChild(sp)}});return bar})(),M(hd,{get children(){return M(R,{get each(){return i()},"#,
                    )
                    .replace(
                        "get hunkSeparators(){return t.fileDiff.isPartial?`simple`:`line-info-basic`},get onRendered(){return e.onContentRendered}})),i})()})}})}})}})}})}})),a})()}}),",
                        "get hunkSeparators(){return t.fileDiff.isPartial?`simple`:`line-info-basic`},get onRendered(){return e.onContentRendered}})),i})()})}})}})}})}})]}})),a})()}}),",
                    )
                    .replace(
                        "pd.register({name:`generate_image`,render(e){return M(O,{get when(){return!(e.status===`completed`&&(e.images?.length??0)>0)},get children(){return M(no,h(e,{icon:`glasses`,get trigger(){return{title:`Image generation`,subtitle:Fu(e.input).prompt}},hideDetails:!0}))}})}})",
                        r#"pd.register({name:`generate_image`,render(e){return M(O,{get when(){return!(e.status===`completed`&&(e.images?.length??0)>0)},get children(){return M(no,h(e,{icon:`glasses`,get trigger(){return{title:`Image generation`,subtitle:Fu(e.input).prompt}},hideDetails:!0}))}})}}),pd.register({name:`desktop_control`,render(e){let i=()=>Fu(e.input)||{};return M(no,h(e,{icon:`window-cursor`,get trigger(){let l=__onethyLang(),pt=l==="br"||l.startsWith("pt"),act=String(i().action||"status"),detail=i().ref||i().title||i().app||i().keys||i().text||(typeof i().x==="number"&&typeof i().y==="number"?`${i().x},${i().y}`:"");return{title:pt?`Controle Desktop · ${act}`:`Desktop Control · ${act}`,subtitle:detail?String(detail).slice(0,64):""}},hideDetails:!1}))}}),pd.register({name:`browser`,render(e){let i=()=>Fu(e.input)||{};return M(no,h(e,{icon:`globe`,get trigger(){let l=__onethyLang(),pt=l==="br"||l.startsWith("pt"),act=String(i().action||"tabs"),detail=i().url||i().target||i().ref||i().query||i().text||i().selector||i().key||"";return{title:pt?`Navegador · ${act}`:`Browser · ${act}`,subtitle:detail?String(detail).slice(0,64):""}},hideDetails:!1}))}}),pd.register({name:`background_task`,render(e){let i=()=>Fu(e.input)||{};return M(no,h(e,{icon:`console`,get trigger(){let l=__onethyLang(),pt=l==="br"||l.startsWith("pt"),act=String(i().action||"list"),detail=i().command||i().id||"";return{title:pt?`Processo · ${act}`:`Background · ${act}`,subtitle:detail?String(detail).slice(0,64):""}},hideDetails:!1}))}}),pd.register({name:`read_media`,render(e){let i=()=>Fu(e.input)||{};return M(no,h(e,{icon:`glasses`,get trigger(){let l=__onethyLang(),pt=l==="br"||l.startsWith("pt");return{title:pt?`Ler Mídia`:`Read Media`,subtitle:String(i().path||"").slice(0,64)}},hideDetails:!1}))}}),pd.register({name:`lsp`,render(e){let i=()=>Fu(e.input)||{};return M(no,h(e,{icon:`code-lines`,get trigger(){let act=String(i().action||"status"),detail=i().path?(i().line?`${i().path}:${i().line}`:i().path):"";return{title:`LSP · ${act}`,subtitle:detail?String(detail).slice(0,64):""}},hideDetails:!1}))}}),pd.register({name:`git`,render(e){let i=()=>Fu(e.input)||{};return M(no,h(e,{icon:`branch`,get trigger(){let act=String(i().action||"status"),detail=i().message||i().branch||i().name||i().directory||"";return{title:`Git · ${act}`,subtitle:detail?String(detail).slice(0,64):""}},hideDetails:!1}))}}),pd.register({name:`subagent`,render(e){let m=()=>e.metadata||e.state?.metadata||{},i=()=>Fu(e.input)||{};return M(no,h(e,{icon:`status`,get trigger(){let l=__onethyLang(),pt=l==="br"||l.startsWith("pt"),es=l.startsWith("es"),fr=l.startsWith("fr"),de=l.startsWith("de"),defLbl=pt?"Subagente":es?"Subagente":fr?"Sous-agent":de?"Subagent":"Subagent",stLbl=e.status==="running"?(pt?"rodando…":es?"ejecutando…":fr?"en cours…":de?"läuft…":"running…"):e.status==="error"?(pt?"falhou":es?"falló":fr?"échoué":de?"fehlgeschlagen":"failed"):e.status==="completed"?(pt?"concluído":es?"completado":fr?"terminé":de?"abgeschlossen":"completed"):"",t=m().title||i().description||String(i().prompt||"").split(/\s+/).slice(0,8).join(" ")||defLbl,a=m().agentName||i().agent||"",md=m().modelName||m().modelID||"",vr=m().variant?__onethyFmtEffort(m().variant):"",subParts=[md,vr,stLbl].filter(Boolean);return{title:a?`${a} · ${t}`:t,subtitle:subParts.join(" · ")||a}},hideDetails:!1}))}}),[`edit_file`,`write_file`,`delete_file`,`apply_patch`].forEach(n=>{let fn=pd.render(`patch`);fn&&pd.register({name:n,render:fn})})"#,
                    );
            }
            if patched.len() != text.len() {
                return (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
                        (header::PRAGMA, "no-cache"),
                    ],
                    Body::from(patched),
                )
                    .into_response();
            }
        }
    }

    if file.starts_with("index-") && file.ends_with(".css") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            if text.contains("[data-slot=text-part-copy-wrapper]") {
                let mut patched = text;
                patched.push_str(
                    r#"
[data-component=text-part] [data-slot=text-part-copy-wrapper]{opacity:1!important;pointer-events:auto!important;flex-wrap:wrap!important;height:auto!important;min-height:20px;gap:6px!important}
[data-component=text-part] [data-slot=text-part-meta]{flex-wrap:wrap!important;overflow:visible!important;gap:5px!important;color:var(--v2-text-text-muted)!important}
[data-component=text-part] [data-slot=text-part-meta-item][data-variant]{display:inline-flex!important;align-items:center;padding:0 6px;height:18px;border-radius:999px;font-size:11px;font-weight:500;color:#a78bfa!important;background:rgba(139,92,246,.12);border:1px solid rgba(167,139,250,.28)}
.onethy-diff-summary{display:flex;align-items:center;gap:6px;padding:2px 2px 4px;font-size:11.5px;color:var(--v2-text-text-muted);font-variant-numeric:tabular-nums}
.onethy-diff-summary-lbl{font-weight:500}
.onethy-diff-add{font-family:var(--v2-font-family-mono,monospace);font-size:11.5px;font-weight:600;color:#34d399}
.onethy-diff-del{font-family:var(--v2-font-family-mono,monospace);font-size:11.5px;font-weight:600;color:#f87171}
html[data-onethy-resizing="1"] iframe,html[data-onethy-resizing="1"] webview{pointer-events:none!important}
html[data-onethy-resizing="1"],html[data-onethy-resizing="1"] *{user-select:none!important;-webkit-user-select:none!important}
[data-component=resize-handle]{z-index:30!important}
"#,
                );
                return (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
                        (header::PRAGMA, "no-cache"),
                    ],
                    Body::from(patched),
                )
                    .into_response();
            }
        }
    }

    if file.starts_with("tab-") && file.ends_with(".js") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            if text.contains("session-usage-content") {
                let replacement = r#"export default function ContextTab(props){const f=document.createElement("iframe");const build=()=>{const id=props&&props.session&&props.session.id?props.session.id:"";return id?"/api/context/ui?session="+encodeURIComponent(id):"/api/context/ui"};const getTitle=()=>{try{const m=(document.cookie||"").match(/(?:^|;\s*)oc_locale=([^;]+)/);const l=(m?decodeURIComponent(m[1]):document.documentElement.lang||"en").toLowerCase();return l==="br"||l.startsWith("pt")||l.startsWith("es")?"Contexto":l.startsWith("fr")?"Contexte":l.startsWith("de")?"Kontext":"Context"}catch(_){return"Context"}};let last=build();f.src=last;f.title=getTitle();f.style.cssText="width:100%;height:100%;border:0;flex:1;min-height:0;display:block;background:#111111;";let seen=false;const iv=setInterval(()=>{if(f.isConnected)seen=true;else if(seen){clearInterval(iv);return}const next=build();if(next!==last){last=next;f.src=next}},500);return f}"#;
                return (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "no-cache"),
                    ],
                    Body::from(replacement),
                )
                    .into_response();
            }
        }
    }

    if file.starts_with("list-") && file.ends_with(".js") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            let patched = text
                .replace(
                    "var R=e=>e.provider.id===`opencode`&&(!e.cost||e.cost.input===0);",
                    "var R=e=>e.id.endsWith(`:free`)||e.id===`openrouter/free`||e.provider.id===`opencode`&&(!e.cost||e.cost.input===0);",
                )
                .replace(
                    "let h=e=>{let t=L(e),n=d().get(t);return n===`hide`?!1:n===`show`||c().has(t)||u().has(t)?!0:!Number.isFinite(o().get(t)??NaN)}",
                    "let h=e=>{let t=L(e),n=d().get(t);if(n===`hide`)return!1;if(n===`show`)return!0;let k=/-\\d{4}-\\d{2}-\\d{2}$/.exec(e.modelID);return!(k&&a().some(x=>x.provider.id===e.providerID&&x.id===e.modelID.slice(0,k.index)))}",
                );
            if patched.len() != text.len() {
                return (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
                        (header::PRAGMA, "no-cache"),
                    ],
                    Body::from(patched),
                )
                    .into_response();
            }
        }
    }

    if file.starts_with("server-unavailable-panel-") && file.ends_with(".css") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            if text.contains(".model-dialog") {
                let extra_css = r#"
[data-component=dialog-v2]:has(.model-dialog) [data-slot=dialog-container]{width:min(100vw - 24px,460px)!important;max-height:min(540px,calc(100vh - 48px))!important;overflow:visible!important;position:relative!important;border:1px solid var(--v2-border-border-base)!important;border-radius:12px!important;box-shadow:0 20px 56px rgba(0,0,0,.55)!important}
[data-component=dialog-v2]:has(.model-dialog) .model-dialog{overflow:visible!important;position:relative!important}
[data-component=dialog-v2]:has(.model-dialog) .command-palette-body{overflow:visible!important;border-radius:12px}
.model-dialog [data-component=search-list] [data-slot=search-list-header]{padding-inline:12px 10px!important;padding-block:10px 4px!important;font-size:11.5px!important;font-weight:500!important;color:var(--v2-text-text-faint)!important}
.model-dialog [data-component=search-list] [data-slot=search-list-row]{height:32px!important;padding-inline:10px 8px!important;gap:8px!important;border-radius:7px!important;border:1px solid transparent;transition:background-color .1s ease}
.model-dialog [data-component=search-list] [data-slot=search-list-row][aria-current=true],.model-dialog [data-component=search-list] [data-slot=search-list-row][data-active]{background:var(--v2-overlay-simple-overlay-hover)!important}
.onethy-mdl-eff-inline{font-size:11.5px;color:var(--v2-text-text-faint);font-weight:400;margin-inline-start:5px;text-transform:capitalize}
.onethy-mdl-star{display:inline-flex;align-items:center;justify-content:center;width:22px;height:22px;border-radius:5px;color:var(--v2-icon-icon-muted);opacity:0;cursor:pointer;margin-inline-start:auto;flex-shrink:0;transition:opacity .12s,color .12s}
[data-slot=search-list-row]:hover .onethy-mdl-star,[data-slot=search-list-row][data-active] .onethy-mdl-star{opacity:.7}
.onethy-mdl-star:hover{opacity:1!important;color:var(--v2-text-text-base)}
.onethy-mdl-star[data-fav=true]{opacity:1!important;color:#f59e0b}
.onethy-mdl-eff-bar{display:flex;align-items:center;justify-content:space-between;gap:4px;padding:6px 8px;border-top:1px solid var(--v2-border-border-muted);background:var(--v2-surface-surface-raised);border-radius:0 0 12px 12px}
.onethy-mdl-eff-btn{flex:1 1 0;height:26px;padding:0 8px;border-radius:6px;border:1px solid transparent;background:transparent;color:var(--v2-text-text-muted);font-size:11.5px;font-weight:500;cursor:pointer;text-align:center;white-space:nowrap;transition:all .12s ease}
.onethy-mdl-eff-btn:hover{color:var(--v2-text-text-base);background:var(--v2-overlay-simple-overlay-hover)}
.onethy-mdl-eff-btn[data-active=true]{background:var(--v2-overlay-simple-overlay-hover);color:var(--v2-text-text-base);border-color:var(--v2-border-border-base);font-weight:600}
.onethy-mdl-preview{position:absolute;left:calc(100% + 10px);top:50%;transform:translateY(-50%);width:234px;padding:12px 14px;border-radius:10px;border:1px solid var(--v2-border-border-base);background:var(--v2-background-bg-base);box-shadow:0 16px 40px rgba(0,0,0,.5);display:flex;flex-direction:column;gap:8px;z-index:20;pointer-events:none}
@media (max-width:780px){.onethy-mdl-preview{display:none!important}}
.onethy-mdl-prev-head{display:flex;align-items:center;gap:7px;font-size:12.5px;font-weight:600;color:var(--v2-text-text-base);padding-bottom:6px;border-bottom:1px solid var(--v2-border-border-muted);min-width:0}
.onethy-mdl-prev-head span{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.onethy-mdl-prev-kv{display:flex;align-items:center;justify-content:space-between;gap:8px;font-size:11.5px;line-height:1.4}
.onethy-mdl-prev-k{color:var(--v2-text-text-faint)}
.onethy-mdl-prev-v{color:var(--v2-text-text-base);font-weight:500;font-variant-numeric:tabular-nums;text-align:right;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.onethy-mdl-prev-sep{height:1px;background:var(--v2-border-border-muted);margin:2px 0}
.onethy-mdl-prev-cap{display:flex;align-items:center;justify-content:space-between;gap:8px;font-size:11.5px;color:var(--v2-text-text-muted);line-height:1.35}
.onethy-mdl-prev-cap[data-on=true]{color:var(--v2-text-text-base)}
.onethy-mdl-prev-cap-l{display:inline-flex;align-items:center;gap:7px;min-width:0}
.onethy-mdl-prev-cap-l svg{width:12px;height:12px;opacity:.75;flex-shrink:0}
.onethy-mdl-prev-mark{font-size:11px;font-weight:600;color:var(--v2-text-text-faint)}
.onethy-mdl-prev-cap[data-on=true] .onethy-mdl-prev-mark{color:var(--v2-text-text-base)}
.onethy-hub{width:318px;max-width:calc(100vw - 24px);padding:6px;display:flex;flex-direction:column;gap:8px}
.onethy-hub-sec{display:flex;flex-direction:column;gap:7px;padding:8px 9px;border-radius:8px;border:1px solid var(--v2-border-border-muted);background:color-mix(in srgb,var(--v2-surface-surface-raised) 65%,transparent)}
.onethy-hub-head{display:flex;align-items:center;justify-content:space-between;gap:8px;cursor:pointer}
.onethy-hub-title-wrap{display:flex;align-items:flex-start;gap:7px;min-width:0;flex:1}
.onethy-hub-ic{width:22px;height:22px;border-radius:6px;display:inline-flex;align-items:center;justify-content:center;flex-shrink:0;background:var(--v2-background-bg-base);border:1px solid var(--v2-border-border-muted);color:var(--v2-icon-icon-muted);margin-top:1px}
.onethy-hub-ic[data-tone=auto]{color:#34d399;border-color:rgba(16,185,129,.35);background:rgba(16,185,129,.1)}
.onethy-hub-ic[data-tone=think]{color:#a78bfa;border-color:rgba(167,139,250,.35);background:rgba(139,92,246,.11)}
.onethy-hub-ic[data-tone=perm]{color:#38bdf8;border-color:rgba(56,189,248,.3);background:rgba(14,165,233,.09)}
.onethy-hub-t{font-size:12px;font-weight:600;color:var(--v2-text-text-base);line-height:1.25}
.onethy-hub-d{font-size:10.5px;color:var(--v2-text-text-faint);line-height:1.3;margin-top:1px}
.onethy-sw{position:relative;width:32px;height:18px;border-radius:999px;border:1px solid var(--v2-border-border-base);background:var(--v2-background-bg-base);flex-shrink:0;cursor:pointer;transition:all .15s ease;padding:0}
.onethy-sw::after{content:"";position:absolute;top:2px;left:2px;width:12px;height:12px;border-radius:999px;background:var(--v2-text-text-faint);transition:transform .15s ease,background-color .15s ease}
.onethy-sw[data-on=true]{background:rgba(16,185,129,.25);border-color:rgba(16,185,129,.55)}
.onethy-sw[data-on=true]::after{transform:translateX(14px);background:#34d399}
.onethy-sw[data-tone=think][data-on=true]{background:rgba(139,92,246,.26);border-color:rgba(167,139,250,.58)}
.onethy-sw[data-tone=think][data-on=true]::after{background:#a78bfa}
.onethy-tier-grid{display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:5px}
.onethy-tier-btn{display:flex;flex-direction:column;align-items:flex-start;gap:1px;padding:6px 8px;border-radius:6px;border:1px solid var(--v2-border-border-muted);background:var(--v2-background-bg-base);color:var(--v2-text-text-muted);text-align:left;cursor:pointer;transition:all .12s ease}
.onethy-tier-btn:hover{border-color:var(--v2-border-border-strong);color:var(--v2-text-text-base)}
.onethy-tier-btn[data-active=true]{background:rgba(16,185,129,.12);border-color:rgba(16,185,129,.45);color:var(--v2-text-text-base)}
.onethy-tier-lbl{font-size:11.5px;font-weight:600;line-height:1.2}
.onethy-tier-sub{font-size:10px;color:var(--v2-text-text-faint);line-height:1.2}
.onethy-tier-btn[data-active=true] .onethy-tier-lbl{color:#34d399}
.onethy-seg{display:flex;flex-wrap:wrap;gap:4px}
.onethy-seg-btn{flex:1 1 auto;min-width:48px;height:24px;padding:0 7px;border-radius:6px;border:1px solid var(--v2-border-border-muted);background:var(--v2-background-bg-base);color:var(--v2-text-text-muted);font-size:11px;font-weight:500;cursor:pointer;transition:all .12s ease;text-align:center}
.onethy-seg-btn:hover{color:var(--v2-text-text-base);border-color:var(--v2-border-border-strong)}
.onethy-seg-btn[data-active=true]{background:rgba(56,189,248,.14);border-color:rgba(56,189,248,.45);color:#38bdf8;font-weight:600}
.onethy-seg-btn[data-active=auto]{background:rgba(139,92,246,.16);border-color:rgba(167,139,250,.48);color:#a78bfa;font-weight:600}
.onethy-seg-btn[data-active=perm]{background:rgba(16,185,129,.13);border-color:rgba(16,185,129,.42);color:#34d399;font-weight:600}
.onethy-hub-link{display:flex;align-items:center;justify-content:space-between;width:100%;padding:5px 7px;border-radius:6px;border:1px dashed var(--v2-border-border-base);background:transparent;color:var(--v2-text-text-muted);font-size:11px;font-weight:500;cursor:pointer;transition:all .12s ease}
.onethy-hub-link:hover{background:var(--v2-overlay-simple-overlay-hover);color:var(--v2-text-text-base);border-style:solid}
.onethy-opt-col{display:flex;flex-direction:column;gap:1px;min-width:0;padding:1px 0}
.onethy-opt-name{font-size:12px;font-weight:500;color:var(--v2-text-text-base);line-height:1.25}
.onethy-opt-desc{font-size:10.5px;color:var(--v2-text-text-faint);line-height:1.25;white-space:normal}
.onethy-think-pill-on{background:rgba(139,92,246,.14)!important;color:#a78bfa!important;border:1px solid rgba(167,139,250,.38)!important}
[data-action=composer-model],[data-action=composer-fusion],[data-action=composer-effort],[data-action=composer-autopilot]{border-radius:7px!important}
"#;
                let mut patched = text;
                patched.push_str(extra_css);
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

    if file.starts_with("server-unavailable-panel-") && file.ends_with(".js") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            let patched = text
                .replace(
                    "let s=a.thinkingRouting()&&t!==void 0&&e.mode()===`normal`?xt(bt(t),Object.keys(o.variants??{})):void 0;",
                    "let s=a.thinkingRouting()&&!r.variant.current()&&t!==void 0&&e.mode()===`normal`?xt(bt(t),Object.keys(o.variants??{})):void 0;",
                )
                .replace(
                    "P=e=>e.source.type===`git`?e.source.repository:e.source.path,",
                    "P=e=>e?.source?.type===`git`?e.source.repository:e?.source?.path??e?.path??e?.value??``,",
                )
                .replace(
                    "models:e=>{let t=e.trim();return[...t?r().filter(e=>ua(t,[e.name,e.id,e.provider.name])):i()].sort((e,t)=>e.name.localeCompare(t.name))}",
                    r#"models:e=>{let t=e.trim(),rk=m=>{let l=(m.id||"").toLowerCase(),sn=/-\d{4}-\d{2}-\d{2}$/.test(l)?1:0,sc=l.startsWith("gpt-6.3")?960:l.startsWith("gpt-6.2")?950:l.startsWith("gpt-6.1")?940:l.startsWith("gpt-6")?930:l.startsWith("gpt-5.6")?910:l.startsWith("gpt-5")?885:l.includes("opus-4.6")||l.includes("4.6-opus")?955:l.includes("sonnet-4.6")||l.includes("4.6-sonnet")?945:l.includes("opus-4.5")||l.includes("4.5-opus")?935:l.includes("sonnet-4.5")||l.includes("4.5-sonnet")?925:l.includes("opus-4")||l.includes("sonnet-4")?905:l.includes("haiku-4.5")?875:l.startsWith("gemini-3")?945:l.startsWith("gemini-2.5-pro")?920:l.startsWith("gemini-2.5-flash")?880:l.startsWith("o3")||l.startsWith("o4")?895:l.startsWith("gpt-4.1")||l.startsWith("gpt-4o")?820:750;return[sn,-sc,-Object.keys(m.variants||{}).length,-(m.limit?.context||0)]};return[...t?r().filter(e=>ua(t,[e.name,e.id,e.provider.name])):i()].sort((a,b)=>{let ra=rk(a),rb=rk(b);for(let k=0;k<ra.length;k++)if(ra[k]!==rb[k])return ra[k]-rb[k];return a.name.localeCompare(b.name)})}"#,
                )
                .replace(
                    "[m,h]=W({search:``,flyout:``,keyboard:!0,navigated:!1,warm:!1,position:{left:0,top:0}})",
                    "[m,h]=W({search:``,flyout:``,previewKey:``,keyboard:!0,navigated:!1,warm:!1,position:{left:0,top:0}})",
                )
                .replace(
                    "E(s,g(f,{get when(){return i()},get children(){return g(q,{name:`check`,size:`small`})}})),E(u,g(Oe,{get text(){return n().name}}))",
                    r#"E(s,g(dn,{get provider(){return n().provider},class:`size-3.5 shrink-0`})),E(u,g(Oe,{get text(){return n().name}})),(()=>{const ef=document.createElement("span");ef.className="onethy-mdl-eff-inline";d(()=>{const v=I(n());ef.textContent=v?v[0].toUpperCase()+v.slice(1):""});l.insertBefore(ef,u.nextSibling);return null})()"#,
                )
                .replace(
                    "onMouseMove:t=>le(e.model.id,t),",
                    "onMouseEnter:()=>{h(`previewKey`,$(n()))},onMouseMove:t=>{h(`previewKey`,$(n())),le(e.model.id,t)},",
                )
                .replace(
                    "E(o,g(f,{get when(){return p(n())},children:e=>g(oa,{get usage(){return e()}})}),null),E(o,g(f,{get when(){return a()},get children(){var e=Va(),t=e.firstChild;return E(t,()=>I(n())??r.t(`common.default`)),E(e,g(q,{name:`chevron-right`,size:`small`}),null),e}}),null),o})()}",
                    r#"E(o,g(f,{get when(){return p(n())},children:e=>g(oa,{get usage(){return e()}})}),null),(()=>{const st=document.createElement("span");st.className="onethy-mdl-star";st.setAttribute("role","button");d(()=>{const it=n(),fav=F(it);if(a())h("previewKey",$(it));st.setAttribute("data-fav",fav?"true":"false");st.title=fav?i("Remove from favorites","Remover dos favoritos"):i("Pin to favorites","Fixar nos favoritos");st.innerHTML=`<svg width="12" height="12" viewBox="0 0 24 24" fill="${fav?"currentColor":"none"}" stroke="currentColor" stroke-width="2"><polygon points="12 2 15.09 8.26 22 9.27 17 14.14 18.18 21.02 12 17.77 5.82 21.02 7 14.14 2 9.27 8.91 8.26 12 2"/></svg>`});st.onclick=ev=>{ev.stopPropagation();s.toggleFavorite(n())};o.appendChild(st);return null})(),o})()}"#,
                )
                .replace(
                    r#"(()=>{var e=Ka(),t=e.firstChild,r=t.firstChild;return t.$$click=()=>{R.toggleEnabled(),R.enabled()&&n.close()},E(t,g(fa,{class:`size-3.5 shrink-0`}),r),E(r,(()=>{var e=N(()=>!!R.enabled());return()=>e()?i(`Auto Mode (Omni Fusion · {{tier}}) ACTIVE — click to disable`,`Auto Mode (Omni Fusion · {{tier}}) ATIVO — clique para desativar`,{tier:R.tierLabel(void 0,a())}):i(`Enable Auto Mode (Omni Fusion) — automatic selection by complexity`,`Ativar Auto Mode (Omni Fusion) — seleção automática por complexidade`)})()),E(e,g(J,{size:`small`,variant:`neutral`,onClick:oe,get children(){var e=Ga(),t=e.firstChild;return E(e,g(q,{name:`dot-grid`,size:`small`}),t),e}}),null),d(e=>O(t,{"bg-v2-state-bg-success text-v2-state-fg-success font-semibold":R.enabled(),"text-v2-text-text-muted hover:text-v2-text-text-base hover:bg-v2-overlay-simple-overlay-hover":!R.enabled()},e)),e})()"#,
                    r#"(()=>{const frag=document.createDocumentFragment();const bar=document.createElement("div");bar.className="onethy-mdl-eff-bar";const card=document.createElement("div");card.className="onethy-mdl-preview";const findTarget=()=>{const list=ee();const key=m.previewKey||s.current();return list.find(x=>$(x.item)===key)?.item||list[0]?.item||s.all()[0]};const fmtEff=v=>{const k=String(v||"").toLowerCase();return k==="default"?i("Default","Padrão"):k==="none"||k==="off"?i("Off","Desligado"):k==="minimal"?i("Minimal","Mínimo"):k==="low"?i("Low","Baixo"):k==="medium"?i("Medium","Médio"):k==="high"?i("High","Alto"):k==="xhigh"?i("XHigh","Muito alto"):k==="max"?i("Max","Máximo"):k?k[0].toUpperCase()+k.slice(1):""};const capRow=(svg,lbl,on)=>`<div class="onethy-mdl-prev-cap" data-on="${on?"true":"false"}"><span class="onethy-mdl-prev-cap-l">${svg}<span>${lbl}</span></span><span class="onethy-mdl-prev-mark">${on?"✓":"—"}</span></div>`;d(()=>{const it=findTarget();if(!it){bar.style.display="none";card.style.display="none";return}const vars=M(it);const curV=I(it)??"default";if(vars.length>0){const opts=["default",...vars.filter(x=>x!=="default")];bar.style.display="flex";bar.innerHTML="";for(const v of opts){const b=document.createElement("button");b.type="button";b.className="onethy-mdl-eff-btn";b.setAttribute("data-active",curV===v?"true":"false");b.textContent=fmtEff(v);b.onclick=ev=>{ev.stopPropagation();const val=v==="default"?void 0:v;const mdl=e.model??wn().model;y($(it),v==="default"?null:v);R.thinkingRouting()&&R.setThinkingRouting(!1);if(s.current()===$(it)){mdl.variant.set(val)}else{B(it,val)}};bar.appendChild(b)}}else{bar.style.display="none"}card.style.display="flex";const ctx=it.limit?.context?Number(it.limit.context).toLocaleString(r.intl()):"—";const caps=it.capabilities||{};const inp=caps.input||{};const hasImg=!!inp.image,hasPdf=!!inp.pdf,hasAud=!!inp.audio,hasVid=!!inp.video,hasThink=vars.length>0,hasTools=caps.tools!==!1;card.innerHTML=`<div class="onethy-mdl-prev-head"><span>${String(it.name||it.id).replace(/[<>&]/g,"")}</span></div><div class="onethy-mdl-prev-kv"><span class="onethy-mdl-prev-k">${i("Provider","Provedor")}</span><span class="onethy-mdl-prev-v">${String(c.name(it.provider)||"").replace(/[<>&]/g,"")}</span></div><div class="onethy-mdl-prev-kv"><span class="onethy-mdl-prev-k">${i("Context","Contexto")}</span><span class="onethy-mdl-prev-v">${ctx}</span></div><div class="onethy-mdl-prev-sep"></div>${capRow(`<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><rect x="3" y="3" width="18" height="18" rx="2"/><circle cx="8.5" cy="8.5" r="1.5"/><path d="m21 15-5-5L5 21"/></svg>`,i("Image","Imagem"),hasImg)}${capRow(`<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><path d="M14 2v6h6"/></svg>`,"PDF",hasPdf)}${capRow(`<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z"/><path d="M19 10v2a7 7 0 0 1-14 0v-2"/></svg>`,i("Audio","Áudio"),hasAud)}${capRow(`<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><polygon points="23 7 16 12 23 17 23 7"/><rect x="1" y="5" width="15" height="14" rx="2"/></svg>`,i("Video","Vídeo"),hasVid)}${capRow(`<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M12 5a3 3 0 1 0-5.997.125 4 4 0 0 0-2.526 5.77 4 4 0 0 0 .556 6.588A4 4 0 1 0 12 18Z"/><path d="M12 5a3 3 0 1 1 5.997.125 4 4 0 0 1 2.526 5.77 4 4 0 0 1-.556 6.588A4 4 0 1 1 12 18Z"/></svg>`,i("Reasoning","Raciocínio"),hasThink)}${capRow(`<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8"><path d="M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z"/></svg>`,i("Tools","Ferramentas"),hasTools)}`});frag.append(bar,card);return frag})()"#,
                )
                .replace(
                    "g(X.RadioGroup,{get value(){return e.current},get onChange(){return e.onSelect},get children(){return g(u,{get each(){return e.options},children:e=>g(X.RadioItem,{get value(){return e.id},class:`capitalize`,closeOnSelect:!0,get children(){return e.label}})})}})",
                    r#"g(X.RadioGroup,{get value(){return e.current},get onChange(){return e.onSelect},get children(){return g(u,{get each(){return e.options},children:it=>g(X.RadioItem,{get value(){return it.id},closeOnSelect:!0,get children(){const{tr:trAg}=Yt(),k=String(it.id||"").toLowerCase(),descMap={omni:trAg("Full-stack assistant (code, files & web)","Assistente completo (código, arquivos e web)"),build:trAg("Direct implementation and file edits","Implementação direta e alterações no projeto"),plan:trAg("Planning and analysis without editing files","Planejamento e análise sem alterar arquivos"),browser:trAg("Web navigation and browser automation","Navegação e automação no navegador"),explore:trAg("Fast codebase search and reading","Busca e leitura rápida pelo código"),code:trAg("Focused coding and refactoring","Foco em programação e refatoração"),debug:trAg("Error diagnosis, logs and fixes","Diagnóstico de erros, logs e correções"),review:trAg("Technical code and diff review","Revisão técnica de código e diffs"),general:trAg("General-purpose assistant","Assistente geral para tarefas variadas"),research:trAg("Deep research across files and docs","Pesquisa profunda em arquivos e documentação"),architect:trAg("Architecture design and technical decisions","Design de arquitetura e decisões técnicas")};const desc=descMap[k];if(!desc){const sp=document.createElement("span");sp.className="capitalize";sp.textContent=it.label;return sp}const box=document.createElement("div");box.className="onethy-opt-col";const nm=document.createElement("span");nm.className="onethy-opt-name capitalize";nm.textContent=it.label;const ds=document.createElement("span");ds.className="onethy-opt-desc";ds.textContent=desc;box.append(nm,ds);return box}})})}})"#,
                )
                .replace(
                    r#"function vc(e){let{tr:t}=Yt(),n=tn(),r=C(()=>e.loading&&e.preview?e.preview.variants:e.model.variant.list()),i=C(()=>e.loading&&e.preview?e.preview.variant||`default`:e.model.variant.current()??`default`),a=C(()=>[`default`,...r().filter(e=>e!=="default")]),o=()=>i()!=="default";return g(Y,{placement:`top`,get value(){return[N(()=>t(`Reasoning Effort`,`Esforço de Raciocínio`)),g(qt,{get keys(){return e.keybind},variant:`neutral`})]},get children(){return g(X,{gutter:6,modal:!1,placement:`top-start`,get children(){return[g(X.Trigger,{as:J,"data-action":`composer-effort`,variant:`ghost-muted`,size:`normal`,style:{height:`28px`},get class(){return`gap-1 ![font-weight:460] ${o()?`!bg-v2-state-bg-info !text-v2-state-fg-info border border-v2-state-border-info`:``}`},get"aria-label"(){return t(`Reasoning Effort`,`Esforço de Raciocínio`)},get children(){return[g(q,{name:`outline-brain`,size:`small`,get class(){return o()?`shrink-0 text-v2-state-fg-info`:`shrink-0 text-v2-icon-icon-muted`}}),(()=>{var e=nc();return E(e,(()=>{var e=N(()=>!!(i()==="default"&&n.thinkingRouting()));return()=>e()?t(`Auto`,`Auto`):gc(i(),t)})()),e})(),(()=>{var e=rc();return E(e,g(q,{name:`chevron-down`})),e})()]}}),g(X.Portal,{get children(){return g(X.Content,{style:{"min-width":`236px`},get children(){return[g(X.RadioGroup,{get value(){return i()},onChange:t=>{e.loading||(t!=="default"&&n.enabled()&&n.thinkingRouting()&&n.setThinkingRouting(!1),e.model.variant.set(t==="default"?void 0:t))},get children(){return g(u,{get each(){return a()},children:e=>g(X.RadioItem,{value:e,closeOnSelect:!0,get children(){var n=sc(),r=n.firstChild;return E(r,()=>gc(e,t)),E(n,g(f,{when:e!=="default",get children(){var t=oc();return E(t,e),t}}),null),n}})})}}),g(f,{get when(){return r().length===0},get children(){return[g(X.Separator,{}),(()=>{var e=ic();return E(e,()=>t(`Current model exposes only default effort.`,`O modelo atual usa apenas o nível de esforço padrão.`)),e})(),g(X.Item,{get onSelect(){return e.onChooseModel},get children(){var e=ac();return E(e,()=>t(`Switch to reasoning model...`,`Trocar para modelo com raciocínio...`)),e}})]}}),g(X.Separator,{}),g(X.Item,{onSelect:()=>n.toggleThinkingRouting(),get children(){var e=tc(),r=e.firstChild;return E(e,g(q,{get name(){return n.thinkingRouting()?`circle-check`:`outline-brain`},size:`small`,get class(){return n.thinkingRouting()?`text-v2-text-text-accent`:`text-v2-icon-icon-muted`}}),r),E(r,(()=>{var e=N(()=>!!n.thinkingRouting());return()=>e()?t(`Auto Thinking Routing: On`,`Roteamento de Raciocínio: Ligado`):t(`Auto Thinking Routing: Off`,`Roteamento de Raciocínio: Desligado`)})()),e}})]}})}})]}})}})}"#,
                    r#"function vc(e){let{tr:t}=Yt(),n=tn(),r=C(()=>e.loading&&e.preview?e.preview.variants:e.model.variant.list()),i=C(()=>e.loading&&e.preview?e.preview.variant||`default`:e.model.variant.current()??`default`),a=C(()=>[`default`,...r().filter(e=>e!=="default")]),isAuto=()=>i()==="default"&&n.thinkingRouting(),o=()=>i()!=="default",effDesc=v=>{let k=v.toLowerCase();return k==="default"?t("Uses model default behavior","Usa o comportamento padrão do modelo"):k==="none"||k==="off"?t("Disables extra reasoning","Desativa raciocínio extra"):k==="minimal"||k==="low"?t("Fast, direct answers","Respostas rápidas e diretas"):k==="medium"?t("Balanced for daily coding","Equilíbrio ideal para o dia a dia"):k==="high"?t("Deep analysis & complex fixes","Análise detalhada e código complexo"):k==="xhigh"||k==="max"?t("Maximum reasoning depth","Raciocínio profundo para arquitetura"):""};return g(Y,{placement:`top`,get value(){return[N(()=>isAuto()?t("Auto Thinking: ON (effort scales by prompt)","Auto Pensamento: ATIVO (ajusta conforme a pergunta)"):t(`Reasoning Effort`,`Esforço de Raciocínio`)),g(qt,{get keys(){return e.keybind},variant:`neutral`})]},get children(){return g(X,{gutter:6,modal:!1,placement:`top-start`,get children(){return[g(X.Trigger,{as:J,"data-action":`composer-effort`,variant:`ghost-muted`,size:`normal`,style:{height:`28px`},get class(){return`gap-1 ![font-weight:460] ${isAuto()?`onethy-think-pill-on`:o()?`!bg-v2-state-bg-info !text-v2-state-fg-info border border-v2-state-border-info`:``}`},get"aria-label"(){return t(`Reasoning Effort`,`Esforço de Raciocínio`)},get children(){return[g(q,{name:`outline-brain`,size:`small`,get class(){return isAuto()?`shrink-0`:o()?`shrink-0 text-v2-state-fg-info`:`shrink-0 text-v2-icon-icon-muted`}}),(()=>{var el=nc();return E(el,()=>isAuto()?t(`Auto reasoning`,`Raciocínio automático`):gc(i(),t)),el})(),(()=>{var el=rc();return E(el,g(q,{name:`chevron-down`})),el})()]}}),g(X.Portal,{get children(){return g(X.Content,{style:{"min-width":`276px`},get children(){return[(()=>{const box=document.createElement("div");box.style.cssText="padding:6px 6px 4px";const sec=document.createElement("div");sec.className="onethy-hub-sec";const head=document.createElement("div");head.className="onethy-hub-head";const tw=document.createElement("div");tw.className="onethy-hub-title-wrap";const ic=document.createElement("span");ic.className="onethy-hub-ic";ic.setAttribute("data-tone","think");ic.innerHTML=`<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M12 5a3 3 0 1 0-5.997.125 4 4 0 0 0-2.526 5.77 4 4 0 0 0 .556 6.588A4 4 0 1 0 12 18Z"/><path d="M12 5a3 3 0 1 1 5.997.125 4 4 0 0 1 2.526 5.77 4 4 0 0 1-.556 6.588A4 4 0 1 1 12 18Z"/></svg>`;const txt=document.createElement("div");txt.innerHTML=`<div class="onethy-hub-t">${t("Auto Thinking","Auto Pensamento")}</div><div class="onethy-hub-d">${t("Auto-scales effort per message","Ajusta o raciocínio automaticamente")}</div>`;tw.append(ic,txt);const sw=document.createElement("button");sw.type="button";sw.className="onethy-sw";sw.setAttribute("data-tone","think");const flip=()=>{const next=!n.thinkingRouting();n.setThinkingRouting(next);next&&!e.loading&&e.model.variant.set(void 0)};head.onclick=ev=>{ev.stopPropagation();flip()};sw.onclick=ev=>{ev.stopPropagation();flip()};d(()=>{sw.setAttribute("data-on",n.thinkingRouting()?"true":"false")});head.append(tw,sw);sec.appendChild(head);box.appendChild(sec);return box})(),g(X.Separator,{}),g(X.RadioGroup,{get value(){return isAuto()?``:i()},onChange:val=>{e.loading||(n.thinkingRouting()&&n.setThinkingRouting(!1),e.model.variant.set(val==="default"?void 0:val))},get children(){return g(u,{get each(){return a()},children:val=>g(X.RadioItem,{value:val,closeOnSelect:!0,get children(){const col=document.createElement("div");col.className="onethy-opt-col";const row=document.createElement("div");row.style.cssText="display:flex;align-items:center;justify-content:space-between;gap:8px";const nm=document.createElement("span");nm.className="onethy-opt-name";nm.textContent=gc(val,t);row.appendChild(nm);if(val!=="default"){const tg=document.createElement("span");tg.className="font-mono text-[10px] text-v2-text-text-faint";tg.textContent=val;row.appendChild(tg)}col.appendChild(row);const ds=effDesc(val);if(ds){const sub=document.createElement("span");sub.className="onethy-opt-desc";sub.textContent=ds;col.appendChild(sub)}return col}})})}}),g(f,{get when(){return r().length===0},get children(){return[g(X.Separator,{}),(()=>{var el=ic();return E(el,()=>t(`Current model exposes only default effort.`,`O modelo atual usa apenas o nível de esforço padrão.`)),el})(),g(X.Item,{get onSelect(){return e.onChooseModel},get children(){var el=ac();return E(el,()=>t(`Switch to reasoning model...`,`Trocar para modelo com raciocínio...`)),el}})]}})]}})}})]}})}})}"#,
                )
                .replace(
                    r#"o=t=>{e.permissions.setAutoApproveDefault(t);let n=i();n&&e.permissions.autoApproveOverride(n)!==void 0&&e.permissions.setAutoApproveOverride(n,void 0),U({variant:`default`,title:t?r(`Autopilot enabled (Allow all permissions)`,`Autopilot ativado (Permitir ações automaticamente)`):r(`Interactive mode (Ask before sensitive actions)`,`Modo interativo (Pedir aprovação antes de ações)`)})};"#,
                    r#"o=t=>{e.permissions.setAutoApproveDefault(t);let n=i();n&&e.permissions.autoApproveOverride(n)!==void 0&&e.permissions.setAutoApproveOverride(n,void 0),fetch("/api/config",{method:"PATCH",headers:{"Content-Type":"application/json"},body:JSON.stringify({permissionMode:t?"autopilot":"interactive"})}).catch(()=>void 0),U({variant:`default`,title:t?r(`Autopilot enabled (Allow all permissions)`,`Autopilot ativado (Permitir ações automaticamente)`):r(`Interactive mode (Ask before sensitive actions)`,`Modo interativo (Pedir aprovação antes de ações)`)})};"#,
                )
                .replace(
                    r#"function bc(e){let t=tn(),{tr:n,locale:r}=Yt(),i=C(()=>e.model.list().map(e=>({providerID:e.provider.id,id:e.id,name:e.name,providerName:e.provider.name,variants:Object.keys(e.variants??{})}))),a=n=>{t.setTier(n);let r=t.routeForPrompt(``,i());r&&e.model.set({providerID:r.providerID,modelID:r.modelID})},o=()=>{if(t.enabled()){t.disable();return}t.enable();let n=t.routeForPrompt(``,i());n&&e.model.set({providerID:n.providerID,modelID:n.modelID})},s=()=>t.enabled()?`${t.modeName(i())===`Omni Fusion`?`Fusion`:`Auto`} · ${t.tierLabel(void 0,r())}`:`Auto`;return g(Y,{placement:`top`,get value(){return N(()=>!!t.enabled())()?n(`Auto Mode active ({{summary}}) — click to adjust tier or models`,`Auto Mode ativo ({{summary}}) — clique para ajustar nível ou modelos`,{summary:t.allowedSummary(i(),r())}):n(`Enable Auto Mode / Omni Fusion (automatic model and effort routing)`,`Ativar Auto Mode / Omni Fusion (roteamento automático de modelo e esforço)`)},get children(){return g(X,{gutter:6,modal:!1,placement:`top-start`,get children(){return[g(X.Trigger,{as:J,"data-action":`composer-fusion`,variant:`ghost-muted`,size:`normal`,style:{height:`28px`},get class(){return`max-w-[240px] justify-start gap-1 ![font-weight:460] ${t.enabled()?`!bg-v2-state-bg-success !text-v2-state-fg-success border border-v2-state-border-success`:``}`},"aria-label":`Auto Mode / Omni Fusion`,get children(){return[g(fa,{class:`size-3.5 shrink-0`}),(()=>{var e=nc();return E(e,s),e})(),(()=>{var e=rc();return E(e,g(q,{name:`chevron-down`})),e})()]}}),g(X.Portal,{get children(){return g(X.Content,{style:{"min-width":`256px`},get children(){return[g(X.Item,{onSelect:o,get children(){var e=tc(),r=e.firstChild;return E(e,g(fa,{class:`size-3.5 text-v2-icon-icon-muted`}),r),E(r,(()=>{var e=N(()=>!!t.enabled());return()=>e()?n(`Disable Auto Mode`,`Desativar Auto Mode`):n(`Enable Auto Mode (Omni Fusion)`,`Ativar Auto Mode (Omni Fusion)`)})()),e}}),g(X.Separator,{}),g(X.RadioGroup,{get value(){return N(()=>!!t.enabled())()?t.tier():``},onChange:e=>{(e==="default"||e===`efficiency`||e===`balanced`||e===`intelligence`)&&a(e)},get children(){return[g(X.RadioItem,{value:`default`,closeOnSelect:!0,get children(){var e=tc(),t=e.firstChild;return E(e,g(fa,{class:`size-3.5 text-v2-icon-icon-muted`}),t),E(t,()=>n(`Auto (by complexity)`,`Auto (por complexidade)`)),e}}),g(X.RadioItem,{value:`efficiency`,closeOnSelect:!0,get children(){var e=tc(),t=e.firstChild;return E(e,g(fa,{class:`size-3.5 text-v2-state-fg-success`}),t),E(t,()=>n(`Efficiency (Fast & Economical)`,`Eficiência (Rápido & Econômico)`)),e}}),g(X.RadioItem,{value:`balanced`,closeOnSelect:!0,get children(){var e=tc(),t=e.firstChild;return E(e,g(q,{name:`outline-sliders`,size:`small`,class:`text-v2-state-fg-info`}),t),E(t,()=>n(`Balanced (General Purpose)`,`Balanceado (Uso Geral)`)),e}}),g(X.RadioItem,{value:`intelligence`,closeOnSelect:!0,get children(){var e=tc(),t=e.firstChild;return E(e,g(q,{name:`outline-brain`,size:`small`,class:`text-v2-text-text-accent`}),t),E(t,()=>n(`High Intelligence (Reasoning)`,`Alta Inteligência (Raciocínio)`)),e}})]}}),g(X.Separator,{}),g(X.Item,{get onSelect(){return e.onOpenMatrix},get children(){var e=tc(),t=e.firstChild;return E(e,g(q,{name:`dot-grid`,size:`small`,class:`text-v2-icon-icon-muted`}),t),E(t,()=>n(`Configure Pool (Fusion Matrix)...`,`Configurar Pool (Fusion Matrix)...`)),e}})]}})}})]}})}})}"#,
                    r#"function bc(e){let t=tn(),pr=re(),sv=$t(),{tr:n,locale:r}=Yt(),i=C(()=>e.model.list().map(m=>({providerID:m.provider.id,id:m.id,name:m.name,providerName:m.provider.name,variants:Object.keys(m.variants??{})}))),pk=C(()=>{let sc=sv.activeServerCtx();if(!sc)return;let dr=sv.activeDirectory(),pid=sv.activeSession()?.projectID??(dr?sc.projects.forDirectory(dr)?.id:void 0)??`global`;return ue(sc.sdk.scope,pid)}),isAp=()=>pr.permissions.autoApproves(pk()),setAp=v=>{pr.permissions.setAutoApproveDefault(v);let k=pk();k&&pr.permissions.autoApproveOverride(k)!==void 0&&pr.permissions.setAutoApproveOverride(k,void 0);fetch("/api/config",{method:"PATCH",headers:{"Content-Type":"application/json"},body:JSON.stringify({permissionMode:v?"autopilot":"interactive"})}).catch(()=>void 0);U({variant:`default`,title:v?n("Autopilot enabled","Autopilot ativado"):n("Interactive mode (Ask)","Modo Interativo (Perguntar)")})},a=tier=>{t.setTier(tier);fetch("/api/config",{method:"PATCH",headers:{"Content-Type":"application/json"},body:JSON.stringify({automode:{enabled:!!t.enabled(),tier:t.tier()==="default"?"auto":t.tier()}})}).catch(()=>void 0);let res=t.routeForPrompt(``,i());res&&e.model.set({providerID:res.providerID,modelID:res.modelID})},o=()=>{if(t.enabled()){t.disable();fetch("/api/config",{method:"PATCH",headers:{"Content-Type":"application/json"},body:JSON.stringify({automode:{enabled:!!t.enabled(),tier:t.tier()==="default"?"auto":t.tier()}})}).catch(()=>void 0);return}t.enable();fetch("/api/config",{method:"PATCH",headers:{"Content-Type":"application/json"},body:JSON.stringify({automode:{enabled:!!t.enabled(),tier:t.tier()==="default"?"auto":t.tier()}})}).catch(()=>void 0);let res=t.routeForPrompt(``,i());res&&e.model.set({providerID:res.providerID,modelID:res.modelID})},s=()=>t.enabled()?n(`Automatic model`,`Modelo automático`):n(`Manual model`,`Modelo manual`);return g(Y,{placement:`top`,get value(){return t.enabled()?n(`Auto Mode active ({{summary}}) — click to configure`,`Auto Mode ativo ({{summary}}) — clique para configurar`,{summary:t.allowedSummary(i(),r())}):t.thinkingRouting()?n(`Auto Thinking active — click to configure`,`Auto Pensamento ativo — clique para configurar`):n(`Quick Chat Controls: Auto Mode, Auto Thinking & Permissions`,`Controles Rápidos: Auto Mode, Auto Pensamento e Permissões`)},get children(){return g(X,{gutter:6,modal:!1,placement:`top-start`,get children(){return[g(X.Trigger,{as:J,"data-action":`composer-fusion`,variant:`ghost-muted`,size:`normal`,style:{height:`28px`},get class(){return`max-w-[210px] justify-start gap-1 ![font-weight:460] ${t.enabled()?`!bg-v2-state-bg-success !text-v2-state-fg-success border border-v2-state-border-success`:t.thinkingRouting()?`onethy-think-pill-on`:``}`},"aria-label":`Auto Mode e Raciocínio`,get children(){return[g(fa,{class:`size-3.5 shrink-0`}),(()=>{var el=nc();return E(el,s),el})(),(()=>{var el=rc();return E(el,g(q,{name:`chevron-down`})),el})()]}}),g(X.Portal,{get children(){return g(X.Content,{style:{padding:`2px`},get children(){return[(()=>{const hub=document.createElement("div");hub.className="onethy-hub";const s1=document.createElement("div");s1.className="onethy-hub-sec";const h1=document.createElement("div");h1.className="onethy-hub-head";const tw1=document.createElement("div");tw1.className="onethy-hub-title-wrap";const ic1=document.createElement("span");ic1.className="onethy-hub-ic";ic1.setAttribute("data-tone","auto");ic1.innerHTML=`<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2"><polygon points="13 2 3 14 12 14 11 22 21 10 12 10 13 2"/></svg>`;const t1=document.createElement("div");t1.innerHTML=`<div class="onethy-hub-t">${n("Automatic model","Modelo automático")}</div><div class="onethy-hub-d">${n("Automatically picks the best model per task","Escolhe o melhor modelo conforme a dificuldade")}</div>`;tw1.append(ic1,t1);const sw1=document.createElement("button");sw1.type="button";sw1.className="onethy-sw";h1.onclick=ev=>{ev.stopPropagation();o()};sw1.onclick=ev=>{ev.stopPropagation();o()};h1.append(tw1,sw1);const grid=document.createElement("div");grid.className="onethy-tier-grid";const tiers=[["default",n("Automatic","Automático"),n("By complexity","Por complexidade")],["efficiency",n("Fast","Rápido"),n("Light & economical","Leve e econômico")],["balanced",n("Balanced","Balanceado"),n("Daily coding","Uso geral")],["intelligence",n("Intelligence","Inteligência"),n("Heavy reasoning","Raciocínio pesado")]];const tBtns=tiers.map(([id,lbl,sub])=>{const b=document.createElement("button");b.type="button";b.className="onethy-tier-btn";b.innerHTML=`<span class="onethy-tier-lbl">${lbl}</span><span class="onethy-tier-sub">${sub}</span>`;b.onclick=ev=>{ev.stopPropagation();a(id)};grid.appendChild(b);return[id,b]});const poolBtn=document.createElement("button");poolBtn.type="button";poolBtn.className="onethy-hub-link";poolBtn.onclick=ev=>{ev.stopPropagation();poolBtn.dispatchEvent(new KeyboardEvent("keydown",{key:"Escape",bubbles:!0}));e.onOpenMatrix?.()};s1.append(h1,grid,poolBtn);const s2=document.createElement("div");s2.className="onethy-hub-sec";const h2=document.createElement("div");h2.className="onethy-hub-head";const tw2=document.createElement("div");tw2.className="onethy-hub-title-wrap";const ic2=document.createElement("span");ic2.className="onethy-hub-ic";ic2.setAttribute("data-tone","think");ic2.innerHTML=`<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M12 5a3 3 0 1 0-5.997.125 4 4 0 0 0-2.526 5.77 4 4 0 0 0 .556 6.588A4 4 0 1 0 12 18Z"/><path d="M12 5a3 3 0 1 1 5.997.125 4 4 0 0 1 2.526 5.77 4 4 0 0 1-.556 6.588A4 4 0 1 1 12 18Z"/></svg>`;const t2=document.createElement("div");t2.innerHTML=`<div class="onethy-hub-t">${n("Auto Thinking","Auto Pensamento")}</div><div class="onethy-hub-d">${n("Adjusts reasoning depth automatically","Ajusta o nível de raciocínio automaticamente")}</div>`;tw2.append(ic2,t2);const sw2=document.createElement("button");sw2.type="button";sw2.className="onethy-sw";sw2.setAttribute("data-tone","think");const flipThink=()=>{const next=!t.thinkingRouting();t.setThinkingRouting(next);next&&e.model.variant.set(void 0)};h2.onclick=ev=>{ev.stopPropagation();flipThink()};sw2.onclick=ev=>{ev.stopPropagation();flipThink()};h2.append(tw2,sw2);const effBar=document.createElement("div");effBar.className="onethy-seg";s2.append(h2,effBar);const s3=document.createElement("div");s3.className="onethy-hub-sec";const h3=document.createElement("div");h3.className="onethy-hub-head";h3.style.cursor="default";const tw3=document.createElement("div");tw3.className="onethy-hub-title-wrap";const ic3=document.createElement("span");ic3.className="onethy-hub-ic";ic3.setAttribute("data-tone","perm");ic3.innerHTML=`<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M12 22s8-4 8-10V5l-8-3-8 3v7c0 6 8 10 8 10z"/></svg>`;const t3=document.createElement("div");const t3Sub=document.createElement("div");t3Sub.className="onethy-hub-d";t3.innerHTML=`<div class="onethy-hub-t">${n("Execution Mode","Modo de Execução")}</div>`;t3.appendChild(t3Sub);tw3.append(ic3,t3);h3.appendChild(tw3);const permBar=document.createElement("div");permBar.className="onethy-seg";const bAp=document.createElement("button");bAp.type="button";bAp.className="onethy-seg-btn";bAp.textContent=n("Autopilot","Autopilot");bAp.onclick=ev=>{ev.stopPropagation();setAp(!0)};const bAsk=document.createElement("button");bAsk.type="button";bAsk.className="onethy-seg-btn";bAsk.textContent=n("Ask","Perguntar");bAsk.onclick=ev=>{ev.stopPropagation();setAp(!1)};permBar.append(bAp,bAsk);s3.append(h3,permBar);d(()=>{const enA=!!t.enabled(),trT=t.tier(),enT=!!t.thinkingRouting(),curV=e.model.variant.current()??"default",vars=["default",...e.model.variant.list().filter(v=>v!=="default")],ap=!!isAp();sw1.setAttribute("data-on",enA?"true":"false");for(const[id,b]of tBtns)b.setAttribute("data-active",enA&&trT===id?"true":"false");poolBtn.innerHTML=`<span>${n("Allowed models","Modelos permitidos")}</span><span class="font-mono text-[10px]">${t.allowedSummary(i(),r())}</span>`;sw2.setAttribute("data-on",enT?"true":"false");effBar.innerHTML="";for(const v of vars){const b=document.createElement("button");b.type="button";b.className="onethy-seg-btn";b.textContent=gc(v,n);const act=v==="default"?(enT?"auto":curV==="default"?"true":"false"):(!enT&&curV===v?"true":"false");if(act!=="false")b.setAttribute("data-active",act);b.onclick=ev=>{ev.stopPropagation();t.thinkingRouting()&&t.setThinkingRouting(!1);e.model.variant.set(v==="default"?void 0:v)};effBar.appendChild(b)}bAp.setAttribute("data-active",ap?"perm":"false");bAsk.setAttribute("data-active",!ap?"true":"false");t3Sub.textContent=ap?n("Auto-approves tools and shell commands","Aprova ferramentas e comandos automaticamente"):n("Asks confirmation before sensitive actions","Pede confirmação antes de ações sensíveis")});hub.append(s1);return hub})()]}})}})]}})}})}"#,
                );
            if patched.len() != text.len() {
                return (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
                        (header::PRAGMA, "no-cache"),
                    ],
                    Body::from(patched),
                )
                    .into_response();
            }
        }
    }

    if file.starts_with("desktop-control-dialog-") && file.ends_with(".js") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            if let Some(split_at) = text.find("var k=") {
                let imports_prefix = &text[..split_at];
                let native_dialog = format!(
                    "{imports_prefix}{}",
                    r#"var DialogDesktopControl=props=>{const{tr}=ce(),ctx=te(),draft=de();const[status,setStatus]=c(null);const[loading,setLoading]=c("");const[lastRes,setLastRes]=c(null);const[previewUrl,setPreviewUrl]=c(null);const runNative=async(key,payload)=>{if(loading())return;setLoading(key);try{const res=await fetch("/api/experimental/desktop/control/action",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify(payload)});const data=await res.json().catch(()=>({error:"HTTP "+res.status}));if(!res.ok)throw new Error(data.message||data.error||("HTTP "+res.status));if(key==="status")setStatus(data);if(data&&data.dataUrl)setPreviewUrl(data.dataUrl);else if(key!=="screenshot")setPreviewUrl(null);setLastRes({key,ok:!0,data,ranAt:new Date().toLocaleTimeString()});O({variant:"success",title:tr("Desktop Control executed","Controle Desktop executado"),description:key})}catch(err){const msg=String(err&&err.message?err.message:err);setLastRes({key,ok:!1,error:msg,ranAt:new Date().toLocaleTimeString()});O({variant:"error",title:tr("Desktop Control error","Erro no Controle Desktop"),description:msg})}finally{setLoading("")}};const loadInitial=async()=>{try{const r=await fetch("/api/experimental/desktop/control/status");if(r.ok)setStatus(await r.json())}catch(_){}};loadInitial();const insertPrompt=async()=>{const prompt=tr("@omni Use the native desktop_control tool to inspect the active Windows desktop (status/list_windows/snapshot or screenshot) and present a clear plan before clicking or typing.","@omni Use a ferramenta nativa desktop_control para inspecionar a area de trabalho do Windows (status/list_windows/snapshot ou screenshot) e apresentar um plano antes de clicar ou digitar.");if(ctx.bridge()){ctx.setAgent("omni");ctx.insertComposerText(prompt);O({variant:"success",title:tr("@omni prompt inserted","Prompt @omni inserido"),description:tr("Review and send when ready.","Revise e envie quando estiver pronto.")});props.onClose();return}const srv=ctx.activeServer(),dir=ctx.activeDirectory()??ctx.activeServerCtx()?.data.location.default().directory;if(!srv||!dir){O({variant:"error",title:tr("No active workspace","Nenhum workspace ativo"),description:tr("Open a project or session first.","Abra um projeto ou sessao primeiro.")});return}await draft.newDraft({server:ue.key(srv),directory:dir},prompt);O({variant:"success",title:tr("New session prepared","Nova sessao preparada"),description:tr("Desktop control prompt filled into composer.","Prompt de controle desktop preenchido no composer.")});props.onClose()};const mkHeader=()=>{const wrap=document.createElement("div");wrap.className="flex min-w-0 flex-1 items-start justify-between gap-3 pe-2";const left=document.createElement("div");left.className="flex min-w-0 items-start gap-2.5";const ic=document.createElement("div");ic.className="mt-0.5 flex size-8 shrink-0 items-center justify-center rounded-lg border border-v2-border-border-base bg-v2-background-bg-layer-01 text-v2-text-text-accent";ic.innerHTML='<svg width="16" height="16" viewBox="0 0 16 16" fill="none"><rect x="1.75" y="2.5" width="12.5" height="8.5" rx="1.6" stroke="currentColor" stroke-width="1.35"/><path d="M5.5 13.5h5M8 11v2.5" stroke="currentColor" stroke-width="1.35" stroke-linecap="round"/><path d="m6.2 5.7 1.4 1.3-1.4 1.3M8.5 8.3h1.8" stroke="currentColor" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round"/></svg>';left.appendChild(ic);n(left,p(ae,{get title(){return tr("Native Desktop Control & Computer Use","Controle Desktop Nativo & Computer Use")},get description(){return tr("100% native Win32 + UI Automation engine built directly into OnethyCode — zero MCP or external packages required.","Motor 100% nativo Win32 + UI Automation embutido direto no OnethyCode — sem MCP nem pacotes externos.")}}),null);wrap.appendChild(left);n(wrap,p(w,{variant:"accent",class:"mt-1 shrink-0",get children(){return tr("Native · Active","Nativo · Ativo")}}),null);return wrap};const mkBody=()=>{const root=document.createElement("div");root.className="flex flex-col gap-3";const card1=document.createElement("section");card1.className="rounded-lg border border-emerald-500/30 bg-emerald-500/5 p-3.5";const c1Head=document.createElement("div");c1Head.className="flex flex-wrap items-center justify-between gap-2 mb-2";const c1Title=document.createElement("div");c1Title.className="flex items-center gap-2 text-[12.5px] font-semibold text-v2-text-text-base";c1Title.innerHTML='<span class="size-2 rounded-full bg-emerald-500"></span><span></span>';c1Title.lastChild.textContent=tr("OnethyCode Native Engine (Win32 + UIA · No MCP)","Motor Nativo OnethyCode (Win32 + UIA · Sem MCP)");c1Head.appendChild(c1Title);const badge=document.createElement("span");badge.className="rounded bg-emerald-500/15 px-2 py-0.5 font-mono text-[11px] font-medium text-emerald-400";badge.textContent="desktop_control";c1Head.appendChild(badge);card1.appendChild(c1Head);const statsGrid=document.createElement("div");statsGrid.className="grid grid-cols-1 gap-1.5 sm:grid-cols-2 text-[11.5px]";card1.appendChild(statsGrid);const capsLine=document.createElement("p");capsLine.className="mt-2.5 text-[11.5px] leading-4 text-v2-text-text-muted";capsLine.textContent=tr("Full Windows control: screen capture with automatic LLM vision, mouse (move/click/double/right/drag/scroll), Unicode typing & hotkeys, windows/apps/processes, UI Automation @eN refs, clipboard, wait and atomic batch.","Controle total do Windows: captura de tela com visao automatica para IA, mouse (mover/clicar/duplo/direito/arrastar/rolar), digitacao Unicode e atalhos, janelas/apps/processos, elementos UI Automation (@eN), clipboard, espera e lote atomico.");card1.appendChild(capsLine);root.appendChild(card1);const card2=document.createElement("section");card2.className="rounded-lg border border-v2-border-border-muted bg-v2-background-bg-layer-01 p-3.5";const c2Title=document.createElement("div");c2Title.className="mb-2.5 text-[12.5px] font-semibold text-v2-text-text-base";c2Title.textContent=tr("Live Native Diagnostics & Test","Diagnostico e Teste Nativo em Tempo Real");card2.appendChild(c2Title);const btnRow=document.createElement("div");btnRow.className="flex flex-wrap items-center gap-2";const actions=[["status",tr("Native Status","Status Nativo"),{action:"status"}],["list_windows",tr("List Windows","Listar Janelas"),{action:"list_windows"}],["screenshot",tr("Capture Screen","Capturar Tela"),{action:"screenshot",includeDataUrl:!0,maxWidth:1280,cursor:!0}],["snapshot",tr("UIA Snapshot (@eN)","Snapshot UIA (@eN)"),{action:"snapshot",maxDepth:5,maxElements:80}],["clipboard",tr("Read Clipboard","Ler Clipboard"),{action:"clipboard_get"}]];const btnEls=[];for(const[k,lbl,payload]of actions){const b=document.createElement("button");b.type="button";b.className="inline-flex h-7 items-center gap-1.5 rounded-md border border-v2-border-border-base bg-v2-background-bg-base px-2.5 text-[11.5px] font-medium text-v2-text-text-base transition-colors hover:bg-v2-overlay-simple-overlay-hover disabled:opacity-50";b.textContent=lbl;b.onclick=()=>runNative(k,payload);btnRow.appendChild(b);btnEls.push([k,lbl,b])}card2.appendChild(btnRow);const outBox=document.createElement("div");outBox.className="mt-3 hidden flex-col gap-2 rounded-md border border-v2-border-border-muted bg-v2-background-bg-base p-2.5";const outHead=document.createElement("div");outHead.className="flex items-center justify-between gap-2 border-b border-v2-border-border-muted pb-1.5 text-[11.5px]";outBox.appendChild(outHead);const previewWrap=document.createElement("div");previewWrap.className="hidden overflow-hidden rounded border border-v2-border-border-muted bg-black/40";const previewImg=document.createElement("img");previewImg.className="block max-h-64 w-full object-contain";previewWrap.appendChild(previewImg);outBox.appendChild(previewWrap);const outPre=document.createElement("pre");outPre.className="max-h-48 overflow-auto rounded bg-v2-background-bg-deep p-2 font-mono text-[11px] leading-4 text-v2-text-text-muted whitespace-pre-wrap break-words [scrollbar-width:thin]";outBox.appendChild(outPre);card2.appendChild(outBox);root.appendChild(card2);const card3=document.createElement("section");card3.className="rounded-lg border border-v2-border-border-muted bg-v2-background-bg-layer-01 p-3.5 text-[11.5px] text-v2-text-text-muted";card3.innerHTML='<div class="mb-1.5 text-[12px] font-semibold text-v2-text-text-base"></div><ul class="flex flex-col gap-1 list-disc ps-4"></ul>';card3.firstChild.textContent=tr("Windows Native Notes","Notas do Motor Nativo Windows");const ul=card3.lastChild;for(const line of[tr("Zero external dependencies: runs directly through Win32 user32/gdi32/kernel32/shell32 and UI Automation.","Zero dependencias externas: executa direto via Win32 user32/gdi32/kernel32/shell32 e UI Automation."),tr("No extra permissions needed for standard user apps. Run OnethyCode as Administrator only when controlling elevated windows.","Nenhuma permissao extra para apps normais. Execute o OnethyCode como Administrador apenas para controlar janelas elevadas."),tr("Recommended agent flow: status -> list_windows / snapshot / screenshot -> click / type_text / hotkey / batch -> verify.","Fluxo recomendado para agentes: status -> list_windows / snapshot / screenshot -> click / type_text / hotkey / batch -> verificar.")]){const li=document.createElement("li");li.textContent=line;ul.appendChild(li)}root.appendChild(card3);u(()=>{const st=status();statsGrid.innerHTML="";const addRow=(k,v)=>{const d=document.createElement("div");d.className="flex items-center justify-between gap-2 rounded bg-v2-background-bg-base/80 px-2.5 py-1.5";const s1=document.createElement("span");s1.className="text-v2-text-text-muted";s1.textContent=k;const s2=document.createElement("span");s2.className="truncate font-mono font-medium text-v2-text-text-base";s2.textContent=String(v);s2.title=String(v);d.appendChild(s1);d.appendChild(s2);statsGrid.appendChild(d)};if(!st){addRow(tr("Backend","Motor"),tr("Loading...","Carregando..."));return}const vs=st.virtualScreen||{};addRow(tr("Backend","Motor"),st.backend||"native-win32-uia");addRow(tr("Screen","Tela"),vs.width&&vs.height?`${vs.width}x${vs.height} (${(st.monitors||[]).length} mon.)`:"Windows");addRow(tr("Cursor","Cursor"),st.cursor?`${st.cursor.x}, ${st.cursor.y}`:"—");addRow(tr("Active Window","Janela Ativa"),(st.foregroundWindow&&st.foregroundWindow.title)||"—");addRow(tr("Privilege","Privilegio"),st.elevated?tr("Administrator","Administrador"):tr("Standard User","Usuario Padrao"));addRow(tr("MCP Required","MCP Necessario"),tr("No (100% built-in)","Nao (100% nativo)"))});u(()=>{const cur=loading();for(const[k,lbl,b]of btnEls){b.disabled=!!cur;b.textContent=cur===k?tr("Running...","Executando..."):lbl}});u(()=>{const res=lastRes();const img=previewUrl();if(!res){outBox.classList.add("hidden");return}outBox.classList.remove("hidden");outBox.classList.add("flex");outHead.innerHTML="";const l=document.createElement("div");l.className="flex items-center gap-2 font-semibold text-v2-text-text-base";const dot=document.createElement("span");dot.className="size-2 rounded-full "+(res.ok?"bg-emerald-500":"bg-red-500");l.appendChild(dot);const sp=document.createElement("span");sp.textContent=res.key;l.appendChild(sp);const r=document.createElement("span");r.className="font-mono text-[10.5px] text-v2-text-text-faint";r.textContent=res.ranAt;outHead.appendChild(l);outHead.appendChild(r);if(img){previewImg.src=img;previewWrap.classList.remove("hidden")}else{previewWrap.classList.add("hidden")}if(res.error){outPre.textContent=res.error}else{const copy=Object.assign({},res.data);if(copy.dataUrl)copy.dataUrl="[image/png attached — preview above]";outPre.textContent=JSON.stringify(copy,null,2).slice(0,8000)}});return root};const mkFooter=()=>{const wrap=document.createElement("div");wrap.className="flex w-full flex-wrap items-center justify-between gap-2";const left=document.createElement("div");left.className="flex items-center gap-2";n(left,p(T,{size:"small",variant:"neutral",onClick:()=>void insertPrompt(),get children(){return tr("Insert @omni Prompt","Inserir Prompt @omni")}}),null);wrap.appendChild(left);n(wrap,p(T,{size:"small",variant:"submit",get onClick(){return props.onClose},get children(){return tr("Close","Fechar")}}),null);return wrap};return p(se,{size:"large",fit:!0,containerClass:"!w-[min(calc(100vw_-_32px),780px)] !max-h-[min(calc(100vh_-_48px),740px)] !rounded-[12px] !bg-v2-background-bg-base",class:"[font-family:var(--v2-font-family-sans)]",get children(){return[p(re,{get closeLabel(){return tr("Close","Fechar")},get children(){return mkHeader()}}),p(ie,{class:"flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto px-5 py-1 [scrollbar-width:thin]",get children(){return mkBody()}}),p(oe,{get children(){return mkFooter()}})]}})};export{DialogDesktopControl};"#
                );
                return (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
                        (header::PRAGMA, "no-cache"),
                    ],
                    Body::from(native_dialog),
                )
                    .into_response();
            }
        }
    }

    if file.starts_with("manage-") && file.ends_with(".js") {
        if let Ok(text) = String::from_utf8(bytes.clone()) {
            let patched = text
                .replace(
                    "t(a,()=>e.name),o.$$click=e=>e.stopPropagation()",
                    r#"t(a,()=>e.name),(()=>{const sub=document.createElement("div");sub.className="flex items-center gap-1.5 text-[11px] text-v2-text-text-faint font-mono mt-0.5";const ctx=e.limit?.context?e.limit.context>=1e6?`${(e.limit.context/1e6).toFixed(1).replace(/\.0$/,"")}M ctx`:`${Math.round(e.limit.context/1e3)}k ctx`:"";const loc=(()=>{try{const m=(document.cookie||"").match(/(?:^|;\s*)oc_locale=([^;]+)/);return(m?decodeURIComponent(m[1]):document.documentElement.lang||"en").toLowerCase()}catch(_){return"en"}})(),isPt=loc==="br"||loc.startsWith("pt");const tags=[e.id];if(ctx)tags.push(ctx);if(Object.keys(e.variants||{}).length>0)tags.push(isPt?"Raciocínio":"Reasoning");if(e.capabilities?.input?.image)tags.push(isPt?"Visão":"Vision");sub.textContent=tags.join(" · ");i.appendChild(sub)})(),o.$$click=e=>e.stopPropagation()"#,
                )
                .replace(
                    "R=t=>L(t).every(t=>e.model.visible({modelID:t.id,providerID:t.provider.id}))",
                    "R=t=>L(t).every(t=>e.model.visible({modelID:t.id,providerID:t.provider.id})),__visibleCount=t=>L(t).filter(t=>e.model.visible({modelID:t.id,providerID:t.provider.id})).length",
                )
                .replace(
                    "action:e=>m(l,{class:`me-6`,get checked(){return R(e.category)},onChange:t=>z(e.category,t),hideLabel:!0,get children(){return e.items[0].provider.name}})",
                    r#"action:ge=>{const box=document.createElement("div");box.className="flex items-center gap-2.5 me-5";const cnt=document.createElement("span");cnt.className="font-mono text-[11px] text-v2-text-text-faint";t(cnt,()=>`${__visibleCount(ge.category)}/${L(ge.category).length}`);box.appendChild(cnt);t(box,m(l,{get checked(){return R(ge.category)},onChange:v=>z(ge.category,v),hideLabel:!0,get children(){return ge.items[0].provider.name}}));return box}"#,
                );
            if patched.len() != text.len() {
                return (
                    [
                        (header::CONTENT_TYPE, mime),
                        (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
                        (header::PRAGMA, "no-cache"),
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
                                        "name": "OnethyCode",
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

async fn desktop_pick_directory(body: Option<Json<Value>>) -> impl IntoResponse {
    let payload = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let title = payload
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Selecionar pasta do projeto")
        .to_string();
    let multiple = payload
        .get("multiple")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let result = tokio::task::spawn_blocking(move || pick_directory_native(&title, multiple))
        .await
        .ok()
        .unwrap_or_else(|| json!({ "path": Value::Null }));
    Json(result)
}

async fn desktop_pick_files(body: Option<Json<Value>>) -> impl IntoResponse {
    let payload = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let title = payload
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let multiple = payload
        .get("multiple")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let selected = tokio::task::spawn_blocking(move || pick_files_native(title.as_deref(), multiple))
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

async fn desktop_open_external(Json(body): Json<Value>) -> impl IntoResponse {
    let url = body
        .get("url")
        .or_else(|| body.get("path"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let ok = open_external_native(url);
    Json(json!({ "ok": ok }))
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

async fn desktop_apply_update(body: Option<Json<Value>>) -> Result<impl IntoResponse, ApiError> {
    let restart = body
        .as_ref()
        .and_then(|b| b.get("restart"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let res = onethy_core::v2_engine::apply_github_update_v2(restart)
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(res))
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

async fn desktop_control_status(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<impl IntoResponse, ApiError> {
    let dir = extract_directory(&headers, q.as_deref());
    let data = onethy_tools::desktop_control::execute_action(
        &json!({ "action": "status" }),
        FsPath::new(&dir),
    )
    .await
    .map_err(|e| ApiError::message(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(data))
}

async fn desktop_control_action(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let dir = extract_directory(&headers, q.as_deref());
    let data = onethy_tools::desktop_control::execute_action(&body, FsPath::new(&dir))
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(data))
}

fn pick_directory_native(title: &str, multiple: bool) -> Value {
    let dialog = rfd::FileDialog::new().set_title(title);
    if multiple {
        let paths: Vec<String> = dialog
            .pick_folders()
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        let first = paths.first().cloned();
        return json!({ "path": first, "paths": paths });
    }
    let path = dialog.pick_folder().map(|p| p.to_string_lossy().to_string());
    json!({ "path": path })
}

fn pick_files_native(title: Option<&str>, multiple: bool) -> Vec<String> {
    let mut dialog = rfd::FileDialog::new();
    if let Some(t) = title {
        dialog = dialog.set_title(t);
    }
    let files = if multiple {
        dialog.pick_files().unwrap_or_default()
    } else {
        dialog.pick_file().into_iter().collect()
    };
    files
        .into_iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect()
}

fn open_external_native(url: &str) -> bool {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:"))
    {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // rundll32 url.dll,FileProtocolHandler passes query parameters (`&`, `?`, `=`)
        // intact without cmd.exe shell parsing. For very long URLs (>1800 chars), use
        // PowerShell Start-Process via env var to avoid any argument length limit.
        if trimmed.len() <= 1800
            && std::process::Command::new("rundll32.exe")
                .args(["url.dll,FileProtocolHandler", trimmed])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .is_ok()
        {
            return true;
        }
        std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                "Start-Process -FilePath $env:ONETHY_OPEN_URL",
            ])
            .env("ONETHY_OPEN_URL", trimmed)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .is_ok()
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(trimmed)
            .spawn()
            .is_ok()
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(trimmed)
            .spawn()
            .is_ok()
    }
}

fn open_path_native(target: &str, app: Option<&str>) {
    let lower = target.trim().to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
    {
        let _ = open_external_native(target);
        return;
    }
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
        let _ = target;
        false
    }
}

#[cfg(test)]
mod message_pagination_tests {
    use super::*;
    use onethy_protocol::v2::{MessageTimeV2, PublicSessionMessage};

    fn mk_user(id: &str, ts: i64) -> PublicSessionMessage {
        PublicSessionMessage::User {
            id: id.to_string(),
            text: format!("msg {id}"),
            files: None,
            agents: None,
            skills: None,
            metadata: None,
            time: MessageTimeV2 {
                created: ts,
                completed: Some(ts),
                streamed: None,
            },
        }
    }

    #[test]
    fn paginates_desc_and_asc_with_stable_cursors() {
        let msgs = vec![
            mk_user("m1", 100),
            mk_user("m2", 200),
            mk_user("m3", 300),
            mk_user("m4", 400),
            mk_user("m5", 500),
        ];

        // Default / order=desc returns newest first so UI `.toReversed()` gets chronological order
        let p1 = paginate_messages_v2(msgs.clone(), Some("desc"), Some(2), None, None);
        let ids1: Vec<&str> = p1.data.iter().map(message_id_v2).collect();
        assert_eq!(ids1, vec!["m5", "m4"]);
        assert!(p1.cursor.previous.is_none());
        let next1 = p1.cursor.next.as_deref().expect("next cursor");

        let p2 = paginate_messages_v2(msgs.clone(), None, Some(2), Some(next1), None);
        let ids2: Vec<&str> = p2.data.iter().map(message_id_v2).collect();
        assert_eq!(ids2, vec!["m3", "m2"]);
        assert!(p2.cursor.previous.is_some());
        let next2 = p2.cursor.next.as_deref().expect("second next cursor");

        let p3 = paginate_messages_v2(msgs.clone(), None, Some(2), Some(next2), None);
        let ids3: Vec<&str> = p3.data.iter().map(message_id_v2).collect();
        assert_eq!(ids3, vec!["m1"]);
        assert!(p3.cursor.next.is_none());

        // order=asc returns oldest first
        let asc = paginate_messages_v2(msgs, Some("asc"), Some(3), None, None);
        let ids_asc: Vec<&str> = asc.data.iter().map(message_id_v2).collect();
        assert_eq!(ids_asc, vec!["m1", "m2", "m3"]);
        assert!(asc.cursor.next.is_some());
    }
}
