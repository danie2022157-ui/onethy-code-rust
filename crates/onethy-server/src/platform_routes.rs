use crate::preview;
use crate::{ApiError, AppState};
use axum::extract::{Path, RawQuery, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use onethy_core::failover::FailoverConfig;
use onethy_core::git;
use onethy_protocol::v2::{DataEnvelope, PromptRequestV2};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

const REVIEW_UI_HTML: &str = include_str!("review_ui.html");

static REVIEW_COMMENTS: OnceLock<RwLock<HashMap<String, Vec<Value>>>> = OnceLock::new();

fn review_comments_store() -> &'static RwLock<HashMap<String, Vec<Value>>> {
    REVIEW_COMMENTS.get_or_init(|| RwLock::new(HashMap::new()))
}

pub fn platform_router() -> Router<AppState> {
    Router::new()
        // LSP
        .route("/api/experimental/lsp/status", get(lsp_status))
        .route(
            "/api/experimental/lsp/diagnostics",
            get(lsp_diagnostics_get).post(lsp_diagnostics_post),
        )
        .route("/api/experimental/lsp/hover", post(lsp_hover))
        // Code Mode
        .route("/api/experimental/codemode/tool", post(codemode_tool))
        .route("/api/experimental/codemode/exec", post(codemode_exec))
        // Failover & Usage Limits
        .route(
            "/api/experimental/failover",
            get(failover_get).put(failover_put),
        )
        .route("/api/experimental/usage-limits", get(usage_limits_detailed))
        // Persistent /goal Mode
        .route("/api/experimental/goal", get(goal_list).post(goal_create))
        .route("/api/rpc/opencode.goal/get", get(goal_list).post(goal_list))
        .route("/api/rpc/opencode.goal/create", post(goal_create_rpc))
        .route("/api/rpc/opencode.goal/pause", post(goal_rpc_action))
        .route("/api/rpc/opencode.goal/resume", post(goal_rpc_action))
        .route("/api/rpc/opencode.goal/clear", post(goal_rpc_action))
        .route("/api/experimental/goal/:id", get(goal_get))
        .route("/api/experimental/goal/:id/pause", post(goal_pause))
        .route("/api/experimental/goal/:id/resume", post(goal_resume))
        .route("/api/experimental/goal/:id/cancel", post(goal_cancel))
        // Local Semantic Vector Search
        .route("/api/experimental/semantic/stats", get(semantic_stats))
        .route("/api/experimental/semantic/index", post(semantic_index))
        .route("/api/experimental/semantic/search", post(semantic_search))
        // Voice Transcription (Whisper)
        .route("/api/experimental/voice/transcribe", post(voice_transcribe))
        // Runtime Hooks & GUI Plugins
        .route("/api/experimental/hooks/run", post(hooks_run))
        .route("/api/experimental/gui-plugins", get(gui_plugins_list))
        .route(
            "/api/experimental/gui-plugins/:id/panel",
            get(gui_plugin_panel),
        )
        // Line-by-line Code Review UI & Live Logs UI
        .route("/api/review/ui", get(review_ui_page))
        .route("/api/logs/ui", get(logs_ui_page))
        .route(
            "/api/experimental/session/:id/review/diff",
            get(review_diff_get),
        )
        .route(
            "/api/experimental/session/:id/review/comment",
            post(review_comment_post),
        )
        // Rich & Office File Preview
        .route("/api/experimental/preview", get(preview_page))
        .route("/api/experimental/preview/raw", get(preview_raw))
        // WSL Integration
        .route("/api/experimental/wsl/distros", get(wsl_distros))
        .route("/api/experimental/wsl/exec", post(wsl_exec))
        // Mobile / Remote Pairing
        .route("/api/experimental/pairing/create", post(pairing_create))
        .route("/api/experimental/pairing/status", get(pairing_status))
        .route("/api/experimental/pairing/redeem", post(pairing_redeem))
        // Session Share & Viewer
        .route(
            "/api/experimental/session/:id/share",
            post(session_share_create).delete(session_share_delete),
        )
        .route("/share/:share_id", get(session_share_view))
        // Elected Single-Service Daemon Status
        .route("/api/experimental/service/status", get(service_status))
}

fn parse_query(raw: Option<&str>) -> Vec<(String, String)> {
    let Some(q) = raw else {
        return Vec::new();
    };
    url::form_urlencoded::parse(q.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn qparam<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn resolve_dir(headers: &HeaderMap, raw_query: Option<&str>) -> String {
    for hdr in ["x-onethy-directory", "x-opencode-directory"] {
        if let Some(raw_hdr) = headers.get(hdr).and_then(|v| v.to_str().ok()) {
            if let Some((_, decoded)) =
                url::form_urlencoded::parse(format!("d={raw_hdr}").as_bytes()).next()
            {
                if !decoded.trim().is_empty() {
                    return decoded.into_owned();
                }
            }
        }
    }
    let params = parse_query(raw_query);
    if let Some(dir) =
        qparam(&params, "location[directory]").or_else(|| qparam(&params, "directory"))
    {
        if !dir.trim().is_empty() {
            return dir.to_string();
        }
    }
    std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".to_string())
}

fn custom_plugins_root() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("onethycode")
}

// ---------- LSP ----------

async fn lsp_status(State(state): State<AppState>) -> impl IntoResponse {
    Json(DataEnvelope {
        data: state.engine.lsp.status().await,
    })
}

async fn lsp_diagnostics_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = resolve_dir(&headers, q.as_deref());
    let params = parse_query(q.as_deref());
    let file = qparam(&params, "path")
        .or_else(|| qparam(&params, "file"))
        .unwrap_or("");
    let target = if file.is_empty() {
        PathBuf::from(&dir)
    } else {
        let p = PathBuf::from(file);
        if p.is_absolute() { p } else { PathBuf::from(&dir).join(p) }
    };
    let diags = if target.is_file() {
        state
            .engine
            .lsp
            .notify_file_changed(&PathBuf::from(&dir), &target)
            .await
            .unwrap_or_default()
    } else {
        state.engine.lsp.all_diagnostics().await
    };
    Json(DataEnvelope {
        data: json!({
            "path": target.display().to_string(),
            "diagnostics": diags,
        }),
    })
}

async fn lsp_diagnostics_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let dir = body["directory"]
        .as_str()
        .map(ToString::to_string)
        .unwrap_or_else(|| resolve_dir(&headers, q.as_deref()));
    let file = body["path"]
        .as_str()
        .or_else(|| body["file"].as_str())
        .unwrap_or("");
    let p = PathBuf::from(file);
    let target = if p.is_absolute() {
        p
    } else {
        PathBuf::from(&dir).join(p)
    };
    let diags = state
        .engine
        .lsp
        .notify_file_changed(&PathBuf::from(&dir), &target)
        .await
        .unwrap_or_default();
    Json(DataEnvelope {
        data: json!({
            "path": target.display().to_string(),
            "diagnostics": diags,
        }),
    })
}

async fn lsp_hover(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let dir = body["directory"]
        .as_str()
        .map(ToString::to_string)
        .unwrap_or_else(|| resolve_dir(&headers, q.as_deref()));
    let file = body["path"]
        .as_str()
        .or_else(|| body["file"].as_str())
        .unwrap_or("");
    let line = body["line"].as_u64().unwrap_or(1) as u32;
    let character = body["character"].as_u64().unwrap_or(1) as u32;
    let p = PathBuf::from(file);
    let target = if p.is_absolute() {
        p
    } else {
        PathBuf::from(&dir).join(p)
    };
    match state
        .engine
        .lsp
        .hover(&PathBuf::from(&dir), &target, line, character)
        .await
    {
        Ok(hover) => Json(DataEnvelope {
            data: json!({
                "path": target.display().to_string(),
                "line": line,
                "character": character,
                "hover": hover,
            }),
        }),
        Err(err) => Json(DataEnvelope {
            data: json!({
                "path": target.display().to_string(),
                "line": line,
                "character": character,
                "error": err,
                "hover": Value::Null,
            }),
        }),
    }
}

// ---------- Code Mode ----------

async fn codemode_tool(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let dir = body["directory"]
        .as_str()
        .map(ToString::to_string)
        .unwrap_or_else(|| resolve_dir(&headers, q.as_deref()));
    let name = body["name"]
        .as_str()
        .ok_or_else(|| ApiError::message(StatusCode::BAD_REQUEST, "Campo `name` obrigatório."))?;
    let args = body.get("args").cloned().unwrap_or_else(|| json!({}));
    let result = state
        .engine
        .run_codemode_tool(name, args, &PathBuf::from(dir))
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(result))
}

async fn codemode_exec(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let dir = body["directory"]
        .as_str()
        .map(ToString::to_string)
        .unwrap_or_else(|| resolve_dir(&headers, q.as_deref()));
    let result = state
        .engine
        .run_codemode_tool("codemode_exec", body, &PathBuf::from(dir))
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(DataEnvelope { data: result }))
}

// ---------- Failover & Usage Limits ----------

async fn failover_get(State(state): State<AppState>) -> impl IntoResponse {
    Json(DataEnvelope {
        data: state.engine.failover.config(),
    })
}

async fn failover_put(
    State(state): State<AppState>,
    Json(cfg): Json<FailoverConfig>,
) -> impl IntoResponse {
    let saved = state.engine.failover.set_config(cfg);
    Json(DataEnvelope { data: saved })
}

async fn usage_limits_detailed(State(state): State<AppState>) -> impl IntoResponse {
    Json(DataEnvelope {
        data: json!({
            "failover": state.engine.failover.usage_snapshot(),
            "quotas": state.engine.usage_limits_v2(),
        }),
    })
}

// ---------- Goals (/goal) ----------

async fn goal_create_rpc(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let objective = body.get("objective").or_else(|| body.get("text")).or_else(|| body.get("prompt"))
        .and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty())
        .ok_or_else(|| ApiError::message(StatusCode::BAD_REQUEST, "Campo `objective` obrigatório."))?;
    let session_id = body.get("sessionID").or_else(|| body.get("sessionId"))
        .and_then(Value::as_str).unwrap_or("");
    if session_id.is_empty() {
        return Err(ApiError::message(StatusCode::BAD_REQUEST, "Campo `sessionID` obrigatório."));
    }
    let session = if session_id.is_empty() { None } else { state.engine.get_session_v2(session_id)? };
    let directory = session.as_ref().map(|item| item.location.directory.clone())
        .unwrap_or_else(|| resolve_dir(&headers, q.as_deref()));
    let rec = state.engine.goals.create(session_id, &directory, objective, None, 8);
    state.engine.spawn_goal_runner(rec.id.clone());
    Ok(Json(DataEnvelope { data: rec }))
}

async fn goal_rpc_action(
    State(state): State<AppState>,
    uri: axum::http::Uri,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let action = uri.path().rsplit('/').next().unwrap_or("");
    let id = body.get("id").or_else(|| body.get("goalID")).and_then(Value::as_str).unwrap_or("");
    let rec = match action {
        "pause" => state.engine.goals.set_status(id, "paused", Some("Objetivo pausado pelo usuário.")),
        "resume" => {
            let item = state.engine.goals.set_status(id, "running", Some("Objetivo retomado."));
            if item.is_some() { state.engine.spawn_goal_runner(id.to_owned()); }
            item
        }
        "clear" => state.engine.goals.set_status(id, "cancelled", Some("Objetivo cancelado.")),
        _ => None,
    }.ok_or_else(|| ApiError::message(StatusCode::NOT_FOUND, format!("Goal not found: {id}")))?;
    Ok(Json(DataEnvelope { data: rec }))
}

async fn goal_list(State(state): State<AppState>) -> impl IntoResponse {
    Json(DataEnvelope {
        data: state.engine.goals.list(),
    })
}

async fn goal_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let rec = state
        .engine
        .goals
        .get(&id)
        .ok_or_else(|| ApiError::message(StatusCode::NOT_FOUND, format!("Goal not found: {id}")))?;
    Ok(Json(DataEnvelope { data: rec }))
}

async fn goal_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let objective = body["objective"]
        .as_str()
        .or_else(|| body["prompt"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::message(StatusCode::BAD_REQUEST, "Campo `objective` obrigatório."))?;
    let dir = body["directory"]
        .as_str()
        .or_else(|| body["workspace"].as_str())
        .map(ToString::to_string)
        .unwrap_or_else(|| resolve_dir(&headers, q.as_deref()));
    let session_id = body["sessionID"]
        .as_str()
        .or_else(|| body["sessionId"].as_str())
        .unwrap_or("")
        .to_string();
    let verify_cmd = body["verifyCommand"]
        .as_str()
        .or_else(|| body["verify_command"].as_str())
        .map(ToString::to_string);
    let max_iter = body["maxIterations"]
        .as_u64()
        .or_else(|| body["max_iterations"].as_u64())
        .unwrap_or(5) as u32;
    let rec = state
        .engine
        .goals
        .create(&session_id, &dir, objective, verify_cmd, max_iter);
    if body["autoStart"].as_bool().unwrap_or(true) {
        state.engine.spawn_goal_runner(rec.id.clone());
    }
    Ok(Json(DataEnvelope { data: rec }))
}

async fn goal_pause(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let rec = state
        .engine
        .goals
        .set_status(&id, "paused", Some("Objetivo pausado pelo usuário."))
        .ok_or_else(|| ApiError::message(StatusCode::NOT_FOUND, format!("Goal not found: {id}")))?;
    Ok(Json(DataEnvelope { data: rec }))
}

async fn goal_resume(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let rec = state
        .engine
        .goals
        .set_status(&id, "running", Some("Objetivo retomado."))
        .ok_or_else(|| ApiError::message(StatusCode::NOT_FOUND, format!("Goal not found: {id}")))?;
    state.engine.spawn_goal_runner(id);
    Ok(Json(DataEnvelope { data: rec }))
}

async fn goal_cancel(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let rec = state
        .engine
        .goals
        .set_status(&id, "cancelled", Some("Objetivo cancelado."))
        .ok_or_else(|| ApiError::message(StatusCode::NOT_FOUND, format!("Goal not found: {id}")))?;
    Ok(Json(DataEnvelope { data: rec }))
}

// ---------- Semantic Vector Search ----------

async fn semantic_stats(State(state): State<AppState>) -> impl IntoResponse {
    Json(DataEnvelope {
        data: state.engine.semantic.stats(),
    })
}

async fn semantic_index(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    body: Option<Json<Value>>,
) -> impl IntoResponse {
    let dir = body
        .as_ref()
        .and_then(|b| b["directory"].as_str().map(ToString::to_string))
        .unwrap_or_else(|| resolve_dir(&headers, q.as_deref()));
    let engine = state.engine.clone();
    let dir_clone = dir.clone();
    let res = tokio::task::spawn_blocking(move || {
        let mems: Vec<(String, String)> = engine
            .memory_list()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|m| {
                engine
                    .memory_read(&m.name)
                    .ok()
                    .flatten()
                    .map(|d| (d.name, d.content))
            })
            .collect();
        engine
            .semantic
            .index_workspace(&PathBuf::from(&dir_clone), &mems)
    })
    .await
    .unwrap_or_else(|e| json!({ "error": e.to_string() }));
    Json(DataEnvelope { data: res })
}

async fn semantic_search(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let query = body["query"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::message(StatusCode::BAD_REQUEST, "Campo `query` obrigatório."))?;
    let limit = body["limit"].as_u64().unwrap_or(10) as usize;
    let source = body["source"].as_str();
    let hits = state.engine.semantic.search(query, limit, source);
    Ok(Json(DataEnvelope {
        data: json!({
            "query": query,
            "count": hits.len(),
            "results": hits,
        }),
    }))
}

// ---------- Voice Transcription ----------

async fn voice_transcribe(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let audio_b64 = body["audioBase64"]
        .as_str()
        .or_else(|| body["audio"].as_str())
        .ok_or_else(|| ApiError::message(StatusCode::BAD_REQUEST, "Campo `audioBase64` obrigatório."))?;
    let mime = body["mimeType"]
        .as_str()
        .or_else(|| body["mime"].as_str())
        .unwrap_or("audio/webm");
    let language = body["language"].as_str();
    let preferred = body["provider"].as_str().unwrap_or("auto");

    let keys = state.engine.saved_keys_map();
    let openai_key = keys
        .get("openai")
        .cloned()
        .or_else(|| std::env::var("OPENAI_API_KEY").ok())
        .filter(|s| !s.trim().is_empty());
    let groq_key = keys
        .get("groq")
        .cloned()
        .or_else(|| std::env::var("GROQ_API_KEY").ok())
        .filter(|s| !s.trim().is_empty());

    let (api_key, endpoint, default_model) = match preferred {
        "groq" => (
            groq_key.ok_or_else(|| {
                ApiError::message(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Conecte o provedor Groq para transcrição de voz.",
                )
            })?,
            "https://api.groq.com/openai/v1/audio/transcriptions",
            "whisper-large-v3-turbo",
        ),
        "openai" => (
            openai_key.ok_or_else(|| {
                ApiError::message(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Conecte o provedor OpenAI para transcrição de voz.",
                )
            })?,
            "https://api.openai.com/v1/audio/transcriptions",
            "whisper-1",
        ),
        _ => {
            if let Some(k) = groq_key {
                (
                    k,
                    "https://api.groq.com/openai/v1/audio/transcriptions",
                    "whisper-large-v3-turbo",
                )
            } else if let Some(k) = openai_key {
                (
                    k,
                    "https://api.openai.com/v1/audio/transcriptions",
                    "whisper-1",
                )
            } else {
                return Err(ApiError::message(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Nenhum provedor de transcrição (OpenAI ou Groq) conectado.",
                ));
            }
        }
    };
    let model = body["model"].as_str().unwrap_or(default_model);
    let data = onethy_core::voice::transcribe_audio_base64(
        audio_b64, mime, language, &api_key, endpoint, model,
    )
    .await
    .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(DataEnvelope { data }))
}

// ---------- Hooks Runtime & GUI Plugins ----------

async fn hooks_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
    Json(body): Json<Value>,
) -> impl IntoResponse {
    let dir = body["directory"]
        .as_str()
        .map(ToString::to_string)
        .unwrap_or_else(|| resolve_dir(&headers, q.as_deref()));
    let event_name = body["event"].as_str().unwrap_or("manual");
    let payload = body.get("payload").cloned().unwrap_or_else(|| json!({}));
    let ws = PathBuf::from(&dir);
    let hooks = state.engine.hooks_v2(Some(&ws));
    let results = onethy_core::hooks_runtime::run_matching_hooks(
        &hooks,
        event_name,
        &payload,
        &ws,
    )
    .await;
    Json(DataEnvelope {
        data: json!({
            "event": event_name,
            "executed": results.len(),
            "results": results,
        }),
    })
}

async fn gui_plugins_list(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = resolve_dir(&headers, q.as_deref());
    let list = onethy_core::hooks_runtime::discover_gui_plugins(
        &custom_plugins_root(),
        Some(&PathBuf::from(&dir)),
    );
    let items: Vec<Value> = list.iter().map(|p| p.to_json()).collect();
    Json(DataEnvelope { data: items })
}

async fn gui_plugin_panel(
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Response {
    let dir = resolve_dir(&headers, q.as_deref());
    let list = onethy_core::hooks_runtime::discover_gui_plugins(
        &custom_plugins_root(),
        Some(&PathBuf::from(&dir)),
    );
    let Some(entry) = list.into_iter().find(|p| p.id == id) else {
        return (StatusCode::NOT_FOUND, format!("Plugin GUI não encontrado: {id}")).into_response();
    };
    let Some(panel_path) = entry.panel_path else {
        return (StatusCode::NOT_FOUND, "Este plugin não possui panel.html.").into_response();
    };
    match std::fs::read_to_string(&panel_path) {
        Ok(html) => Html(html).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("Falha ao ler panel.html: {e}")).into_response(),
    }
}

// ---------- Line-by-line Code Review UI ----------

async fn review_ui_page() -> Html<&'static str> {
    Html(REVIEW_UI_HTML)
}

async fn logs_ui_page() -> Html<&'static str> {
    Html(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8"/>
<meta name="viewport" content="width=device-width,initial-scale=1"/>
<title>System Logs — OnethyCode</title>
<style>
:root{--bg:#111318;--surf:#171a21;--surf2:#1f232d;--bd:#2a2f3b;--fg:#e6e9ef;--mut:#8e98aa;--acc:#38bdf8;--err:#f87171;--warn:#fbbf24;--ok:#34d399}
:root[data-theme="light"]{--bg:#f8fafc;--surf:#fff;--surf2:#f1f5f9;--bd:#e2e8f0;--fg:#0f172a;--mut:#64748b;--acc:#0284c7;--err:#dc2626;--warn:#b45309;--ok:#059669}
*{box-sizing:border-box}html,body{margin:0;height:100%;background:var(--bg);color:var(--fg);font:12px/1.5 -apple-system,BlinkMacSystemFont,"Segoe UI",Inter,sans-serif;display:flex;flex-direction:column}
.bar{display:flex;flex-wrap:wrap;align-items:center;gap:6px;padding:7px 10px;background:var(--surf);border-bottom:1px solid var(--bd)}
select,input{height:26px;padding:0 8px;border-radius:6px;border:1px solid var(--bd);background:var(--bg);color:var(--fg);font-size:12px;outline:none}
input{flex:1;min-width:120px}
.btn{height:26px;padding:0 9px;border-radius:6px;border:1px solid var(--bd);background:var(--surf2);color:var(--fg);cursor:pointer;font-size:11.5px}
.btn:hover{border-color:var(--acc)}
.body{flex:1;overflow:auto;padding:8px 10px;font-family:ui-monospace,SFMono-Regular,Consolas,monospace;font-size:11.5px;line-height:1.55}
.row{padding:2px 6px;border-radius:4px;white-space:pre-wrap;word-break:break-word}
.row:hover{background:var(--surf)}
.lvl-ERROR{color:var(--err)}.lvl-WARN{color:var(--warn)}.lvl-INFO{color:var(--fg)}.lvl-DEBUG{color:var(--mut)}
</style>
</head>
<body>
<div class="bar">
  <select id="lvl"><option value="" id="optAll">All levels</option><option value="ERROR">ERROR</option><option value="WARN">WARN</option><option value="INFO">INFO</option><option value="DEBUG">DEBUG</option></select>
  <input id="q" placeholder="Filter logs..." />
  <button class="btn" id="btnRef">Refresh</button>
  <button class="btn" id="btnExp">Export</button>
  <button class="btn" id="btnClr">Clear</button>
</div>
<div class="body" id="out">Loading logs...</div>
<script>
const $=id=>document.getElementById(id);
function getLang(){
  try{const m=(document.cookie||'').match(/(?:^|;\s*)oc_locale=([^;]+)/);if(m)return decodeURIComponent(m[1]).toLowerCase()}catch(_){}
  try{const r=localStorage.getItem('opencode.global.dat:language');if(r){const p=JSON.parse(r);if(p&&p.locale)return String(p.locale).toLowerCase()}}catch(_){}
  try{const pl=window.parent&&window.parent.document&&window.parent.document.documentElement.lang;if(pl)return pl.toLowerCase()}catch(_){}
  return(document.documentElement.lang||navigator.language||'en').toLowerCase();
}
const I18N={
  en:{title:'System Logs — OnethyCode',all:'All levels',filter:'Filter logs...',refresh:'Refresh',exp:'Export',clear:'Clear',loading:'Loading logs...',empty:'No logs found.',err:'Error loading logs: ',exported:'Exported: '},
  pt:{title:'Logs do Sistema — OnethyCode',all:'Todos os níveis',filter:'Filtrar logs...',refresh:'Atualizar',exp:'Exportar',clear:'Limpar',loading:'Carregando logs...',empty:'Nenhum log encontrado.',err:'Erro ao carregar logs: ',exported:'Exportado: '},
  es:{title:'Registros del Sistema — OnethyCode',all:'Todos los niveles',filter:'Filtrar registros...',refresh:'Actualizar',exp:'Exportar',clear:'Limpiar',loading:'Cargando registros...',empty:'No se encontraron registros.',err:'Error al cargar registros: ',exported:'Exportado: '},
  fr:{title:'Journaux Système — OnethyCode',all:'Tous les niveaux',filter:'Filtrer les journaux...',refresh:'Actualiser',exp:'Exporter',clear:'Effacer',loading:'Chargement des journaux...',empty:'Aucun journal trouvé.',err:'Erreur de chargement : ',exported:'Exporté : '},
  de:{title:'Systemprotokolle — OnethyCode',all:'Alle Ebenen',filter:'Protokolle filtern...',refresh:'Aktualisieren',exp:'Exportieren',clear:'Leeren',loading:'Protokolle werden geladen...',empty:'Keine Protokolle gefunden.',err:'Fehler beim Laden: ',exported:'Exportiert: '}
};
function curDict(){const l=getLang();if(l==='br'||l.startsWith('pt'))return I18N.pt;if(l.startsWith('es'))return I18N.es;if(l.startsWith('fr'))return I18N.fr;if(l.startsWith('de'))return I18N.de;return I18N.en;}
let lastLang='';
function applyLang(){
  const l=getLang();if(l===lastLang)return;lastLang=l;
  const d=curDict();
  document.documentElement.lang=l;document.title=d.title;
  $('optAll').textContent=d.all;$('q').placeholder=d.filter;
  $('btnRef').textContent=d.refresh;$('btnExp').textContent=d.exp;$('btnClr').textContent=d.clear;
}
function syncTheme(){try{const b=getComputedStyle(window.parent.document.body).backgroundColor;const m=b&&b.match(/rgba?\((\d+),\s*(\d+),\s*(\d+)/);if(m){document.documentElement.setAttribute('data-theme',(0.299*+m[1]+0.587*+m[2]+0.114*+m[3])>150?'light':'dark');}}catch(_){}}
applyLang();syncTheme();setInterval(()=>{applyLang();syncTheme()},1500);
async function load(){
  const d=curDict();
  const p=new URLSearchParams({lines:'300'});
  if($('lvl').value)p.set('level',$('lvl').value);
  if($('q').value.trim())p.set('search',$('q').value.trim());
  try{
    const r=await fetch('/api/experimental/logs?'+p);const j=await r.json();
    const lines=j.lines||[];
    const el=$('out');
    const atBottom=el.scrollHeight-el.scrollTop-el.clientHeight<40;
    el.innerHTML=lines.length?lines.map(l=>{
      const cls=l.includes('level=ERROR')?'lvl-ERROR':l.includes('level=WARN')?'lvl-WARN':l.includes('level=DEBUG')?'lvl-DEBUG':'lvl-INFO';
      return '<div class="row '+cls+'">'+String(l).replace(/[&<>]/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;'}[c]))+'</div>';
    }).join(''):'<div style="color:var(--mut);padding:12px">'+d.empty+'</div>';
    if(atBottom)el.scrollTop=el.scrollHeight;
  }catch(e){$('out').textContent=d.err+e.message}
}
$('btnRef').onclick=load;$('lvl').onchange=load;$('q').oninput=load;
$('btnClr').onclick=async()=>{await fetch('/api/experimental/logs',{method:'DELETE'});load()};
$('btnExp').onclick=async()=>{const r=await fetch('/api/experimental/logs/export',{method:'POST'});const j=await r.json();alert(curDict().exported+(j.path||'ok'))};
load();setInterval(load,4000);
</script>
</body>
</html>"#,
    )
}

async fn review_diff_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> impl IntoResponse {
    let dir = state
        .engine
        .get_session_v2(&id)
        .ok()
        .flatten()
        .map(|s| s.location.directory)
        .unwrap_or_else(|| resolve_dir(&headers, q.as_deref()));
    let diffs = git::vcs_diff(&PathBuf::from(&dir), "working", None).await;
    let saved_comments = review_comments_store()
        .read()
        .ok()
        .and_then(|g| g.get(&id).cloned())
        .unwrap_or_default();
    Json(DataEnvelope {
        data: json!({
            "sessionID": id,
            "directory": dir,
            "files": diffs,
            "comments": saved_comments,
        }),
    })
}

async fn review_comment_post(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let incoming: Vec<Value> = if let Some(arr) = body["comments"].as_array() {
        arr.clone()
    } else if body.get("file").is_some() && body.get("body").is_some() {
        vec![body.clone()]
    } else {
        Vec::new()
    };
    if incoming.is_empty() {
        return Err(ApiError::message(
            StatusCode::BAD_REQUEST,
            "Envie `comments` (array) ou `{ file, line, body }`.",
        ));
    }
    if let Ok(mut guard) = review_comments_store().write() {
        let entry = guard.entry(id.clone()).or_default();
        entry.extend(incoming.iter().cloned());
    }
    let dispatched = if body["dispatchToSession"].as_bool().unwrap_or(false) {
        let mut lines = vec![
            "Comentários de revisão linha a linha do usuário. Aplique as correções pedidas:".to_string(),
            String::new(),
        ];
        for c in &incoming {
            let file = c["file"].as_str().unwrap_or("arquivo");
            let line = c["line"].as_u64().unwrap_or(0);
            let msg = c["body"].as_str().unwrap_or("");
            lines.push(format!("- `{file}:{line}` — {msg}"));
        }
        state
            .engine
            .prompt_v2(
                &id,
                PromptRequestV2 {
                    text: lines.join("\n"),
                    resume: Some(true),
                    ..Default::default()
                },
            )
            .is_ok()
    } else {
        false
    };
    Ok(Json(DataEnvelope {
        data: json!({
            "saved": incoming.len(),
            "dispatched": dispatched,
        }),
    }))
}

// ---------- Rich & Office File Preview ----------

async fn preview_page(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Response {
    let dir = resolve_dir(&headers, q.as_deref());
    let params = parse_query(q.as_deref());
    let file_param = qparam(&params, "path")
        .or_else(|| qparam(&params, "file"))
        .unwrap_or("");
    let theme = qparam(&params, "theme");
    let resolved = match preview::resolve_workspace_file(&dir, file_param) {
        Ok(p) => p,
        Err((status, msg)) => return (status, msg).into_response(),
    };
    let raw_qs: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("path", file_param)
        .append_pair("directory", &dir)
        .finish();
    let raw_url = format!("/api/experimental/preview/raw?{raw_qs}");
    preview::render_preview_html(&resolved, &raw_url, theme)
        .await
        .into_response()
}

async fn preview_raw(
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Response {
    let dir = resolve_dir(&headers, q.as_deref());
    let params = parse_query(q.as_deref());
    let file_param = qparam(&params, "path")
        .or_else(|| qparam(&params, "file"))
        .unwrap_or("");
    let resolved = match preview::resolve_workspace_file(&dir, file_param) {
        Ok(p) => p,
        Err((status, msg)) => return (status, msg).into_response(),
    };
    preview::serve_raw_file(&resolved)
}

// ---------- WSL Integration ----------

async fn wsl_distros() -> impl IntoResponse {
    Json(DataEnvelope {
        data: onethy_core::integrations::list_wsl_distros().await,
    })
}

async fn wsl_exec(Json(body): Json<Value>) -> Result<impl IntoResponse, ApiError> {
    let command = body["command"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::message(StatusCode::BAD_REQUEST, "Campo `command` obrigatório."))?;
    let distro = body["distro"].as_str();
    let res = onethy_core::integrations::exec_wsl(distro, command)
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_REQUEST, e))?;
    Ok(Json(DataEnvelope { data: res }))
}

// ---------- Mobile / Remote Pairing ----------

async fn pairing_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Option<Json<Value>>,
) -> impl IntoResponse {
    let host_hdr = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("127.0.0.1:4096");
    let default_port = host_hdr
        .rsplit(':')
        .next()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(4096);
    let port = body
        .as_ref()
        .and_then(|b| b["port"].as_u64())
        .map(|p| p as u16)
        .unwrap_or(default_port);
    let ttl = body
        .as_ref()
        .and_then(|b| b["ttlSecs"].as_u64())
        .unwrap_or(300);
    Json(DataEnvelope {
        data: state.engine.pairing.create(port, ttl),
    })
}

async fn pairing_status(State(state): State<AppState>) -> impl IntoResponse {
    Json(DataEnvelope {
        data: json!({
            "lanIp": onethy_core::integrations::PairingManager::detect_lan_ip(),
            "sessions": state.engine.pairing.list(),
        }),
    })
}

async fn pairing_redeem(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let code = body["code"]
        .as_str()
        .ok_or_else(|| ApiError::message(StatusCode::BAD_REQUEST, "Campo `code` obrigatório."))?;
    let device = body["deviceName"].as_str();
    let rec = state
        .engine
        .pairing
        .redeem(code, device)
        .ok_or_else(|| ApiError::message(StatusCode::NOT_FOUND, "Código de pareamento inválido ou expirado."))?;
    Ok(Json(DataEnvelope { data: rec }))
}

// ---------- Session Share & Viewer ----------

async fn session_share_create(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    let session = state
        .engine
        .get_session_v2(&id)?
        .ok_or_else(|| ApiError::message(StatusCode::NOT_FOUND, format!("Session not found: {id}")))?;
    let markdown = state.engine.export_session_markdown(&id)?;
    let title = session.title.as_deref().unwrap_or("Sessão OnethyCode");
    let snap = state.engine.shares.create(&id, title, markdown);
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("127.0.0.1:4096");
    let url = format!("http://{host}/share/{}", snap.id);
    Ok(Json(DataEnvelope {
        data: json!({
            "id": snap.id,
            "sessionID": snap.session_id,
            "title": snap.title,
            "url": url,
            "createdAt": snap.created_at,
        }),
    }))
}

async fn session_share_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let removed = state.engine.shares.delete_for_session(&id);
    Json(DataEnvelope {
        data: json!({ "removed": removed }),
    })
}

async fn session_share_view(
    State(state): State<AppState>,
    Path(share_id): Path<String>,
) -> Response {
    let Some(snap) = state.engine.shares.get(&share_id) else {
        return (
            StatusCode::NOT_FOUND,
            Html("<!doctype html><html><body style=\"font-family:sans-serif;padding:40px;background:#0f1115;color:#e6e9ef\"><h2>Compartilhamento não encontrado</h2><p>Este link foi removido ou expirou.</p></body></html>"),
        )
            .into_response();
    };
    let esc_title = snap
        .title
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let esc_md = snap
        .markdown
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let html = format!(
        r#"<!doctype html>
<html lang="pt-BR">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>{esc_title} — OnethyCode Share</title>
<style>
body {{ margin:0; background:#0f1115; color:#e6e9ef; font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Inter,sans-serif; }}
.bar {{ display:flex; align-items:center; justify-content:space-between; padding:12px 20px; border-bottom:1px solid #262b36; background:#161922; }}
.brand {{ font-weight:700; display:flex; align-items:center; gap:8px; }}
.btn {{ padding:6px 12px; border-radius:6px; border:1px solid #2e3545; background:#1f2430; color:#e6e9ef; cursor:pointer; font-size:12px; }}
.wrap {{ max-width:900px; margin:24px auto; padding:24px 28px; background:#161922; border:1px solid #262b36; border-radius:10px; }}
pre.md {{ white-space:pre-wrap; word-break:break-word; font-family:ui-monospace,Menlo,Consolas,monospace; font-size:13px; line-height:1.65; margin:0; }}
</style>
</head>
<body>
<header class="bar">
  <div class="brand">
    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" aria-hidden="true">
      <circle cx="18" cy="5" r="3"/><circle cx="6" cy="12" r="3"/><circle cx="18" cy="19" r="3"/>
      <line x1="8.59" y1="13.51" x2="15.42" y2="17.49"/><line x1="15.41" y1="6.51" x2="8.59" y2="10.49"/>
    </svg>
    <span>OnethyCode · {esc_title}</span>
  </div>
  <button class="btn" onclick="copyMd()">Copiar Markdown</button>
</header>
<main class="wrap"><pre class="md" id="md-src">{esc_md}</pre></main>
<script>
function copyMd() {{
  navigator.clipboard.writeText(document.getElementById('md-src').textContent || '');
}}
</script>
</body>
</html>"#
    );
    Html(html).into_response()
}

// ---------- Service Daemon Status ----------

async fn service_status() -> impl IntoResponse {
    let record = onethy_core::daemon::read_service_record();
    Json(DataEnvelope {
        data: json!({
            "pid": std::process::id(),
            "version": env!("CARGO_PKG_VERSION"),
            "serviceFile": onethy_core::daemon::service_file_path().display().to_string(),
            "elected": record,
        }),
    })
}
