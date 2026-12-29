pub mod browser_native_routes;
pub mod platform_routes;
pub mod preview;
pub mod v2_routes;

use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{header, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use futures_util::stream::Stream;
use onethy_core::{EngineError, OnethyEngine};
use onethy_protocol::{
    CreateAgentRequest, CreateSessionRequest, CreateTerminalRequest, CustomizationBundle,
    HealthResponse, HookTestRequest, McpServerConfig, OnethyConfig, PromptRequest,
    PutMemoryRequest, ResolvePermissionRequest, TerminalWriteRequest,
};
use serde::Deserialize;
use serde_json::json;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;
use tower_http::services::{ServeDir, ServeFile};

const INDEX_HTML: &str = include_str!("../../onethy-desktop/ui/index.html");
const STYLES_CSS: &str = include_str!("../../onethy-desktop/ui/styles.css");
const APP_JS: &str = include_str!("../../onethy-desktop/ui/app.js");

#[derive(Clone)]
pub struct AppState {
    pub engine: Arc<OnethyEngine>,
    pub worktree_last_output: Arc<std::sync::Mutex<Option<String>>>,
    pub worktree_last_refresh: Arc<std::sync::Mutex<Option<std::time::Instant>>>,
    #[cfg(windows)]
    pub native_preview_lease: Arc<tokio::sync::Mutex<()>>,
}

pub(crate) struct ApiError(pub(crate) StatusCode, pub(crate) serde_json::Value);

impl ApiError {
    pub(crate) fn message(status: StatusCode, msg: impl Into<String>) -> Self {
        let message = msg.into();
        let tag = match status {
            StatusCode::BAD_REQUEST => "InvalidRequestError",
            StatusCode::UNAUTHORIZED => "UnauthorizedError",
            StatusCode::FORBIDDEN => "ForbiddenError",
            StatusCode::CONFLICT => "ConflictError",
            StatusCode::SERVICE_UNAVAILABLE => "ServiceUnavailableError",
            _ => "UnknownError",
        };
        Self(
            status,
            json!({
                "_tag": tag,
                "message": message,
                "error": message,
            }),
        )
    }

    pub(crate) fn tagged(
        status: StatusCode,
        tag: &str,
        id_fields: &[(&str, &str)],
        msg: impl Into<String>,
    ) -> Self {
        let message = msg.into();
        let mut obj = serde_json::Map::new();
        obj.insert("_tag".to_string(), json!(tag));
        obj.insert("message".to_string(), json!(message));
        obj.insert("error".to_string(), json!(message));
        for (k, v) in id_fields {
            obj.insert((*k).to_string(), json!(v));
        }
        Self(status, serde_json::Value::Object(obj))
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

impl From<EngineError> for ApiError {
    fn from(err: EngineError) -> Self {
        match err {
            EngineError::SessionNotFound(id) => Self::tagged(
                StatusCode::NOT_FOUND,
                "SessionNotFoundError",
                &[("sessionID", &id)],
                format!("Session not found: {id}"),
            ),
            EngineError::UnknownProvider(id) => Self::tagged(
                StatusCode::NOT_FOUND,
                "ProviderNotFoundError",
                &[("providerID", &id)],
                format!("Provider not found: {id}"),
            ),
            EngineError::PermissionNotFound(id) => Self::tagged(
                StatusCode::NOT_FOUND,
                "PermissionNotFoundError",
                &[("requestID", &id)],
                format!("Permission request not found: {id}"),
            ),
            EngineError::TerminalNotFound(id) => Self::tagged(
                StatusCode::NOT_FOUND,
                "PtyNotFoundError",
                &[("ptyID", &id)],
                format!("PTY not found: {id}"),
            ),
            other => {
                tracing::error!(error = %other, "engine request failed");
                Self::message(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
            }
        }
    }
}

impl From<onethy_storage::StorageError> for ApiError {
    fn from(err: onethy_storage::StorageError) -> Self {
        tracing::error!(error = %err, "storage request failed");
        Self::message(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
    }
}

#[derive(Deserialize)]
struct DirQuery {
    directory: Option<String>,
}

pub fn build_router(engine: Arc<OnethyEngine>) -> Router {
    // Pré-aquece vcs/agent/skill/command/plugin/mcp/reference em
    // background: primeira abertura da UI bate no cache em vez de esperar
    // discovery/git no Windows. O cwd do server nem sempre é o workspace
    // que a UI abre, então os projetos recentes entram junto (dedupe por
    // chave normalizada).
    {
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Ok(cwd) = std::env::current_dir() {
            dirs.push(cwd);
        }
        dirs.extend(engine.recent_project_dirs(4));
        let mut seen = std::collections::HashSet::new();
        dirs.retain(|dir| {
            seen.insert(onethy_core::git::normalize_dir_key(&dir.to_string_lossy()))
        });
        for dir in &dirs {
            engine.prewarm_discovery(dir.clone());
        }
        let engine_ref = Arc::clone(&engine);
        std::thread::spawn(move || {
            // Depois do discovery (que roda nas próprias threads), o
            // reference monta a partir dos caches já quentes.
            for dir in dirs {
                let _ = v2_routes::build_reference_list(
                    &engine_ref,
                    dir.to_string_lossy().to_string(),
                    None,
                );
            }
        });
    }
    let state = AppState {
        engine,
        worktree_last_output: Arc::new(std::sync::Mutex::new(None)),
        worktree_last_refresh: Arc::new(std::sync::Mutex::new(None)),
        #[cfg(windows)]
        native_preview_lease: Arc::new(tokio::sync::Mutex::new(())),
    };
    let api_router = Router::new()
        .route("/api/health", get(health))
        .route("/api/sessions", get(list_sessions).post(create_session))
        .route("/api/sessions/:id", get(get_session).delete(delete_session))
        .route("/api/sessions/:id/messages", get(list_messages))
        .route("/api/sessions/:id/prompt", post(send_prompt))
        .route("/api/events", get(sse_events))
        .route("/api/memory", get(list_memory))
        .route(
            "/api/memory/:name",
            get(read_memory).put(write_memory).delete(delete_memory),
        )
        .route("/api/providers", get(list_providers))
        .route("/api/agents", get(list_agents).post(create_agent))
        .route("/api/agents/:id", delete(delete_agent))
        .route("/api/skills", get(list_skills))
        .route("/api/instructions", get(list_instructions))
        .route("/api/hooks", get(list_hooks))
        .route("/api/hooks/test", post(test_hook))
        .route("/api/customizations/errors", get(customization_errors))
        .route("/api/customizations/templates", get(list_templates))
        .route(
            "/api/customizations/templates/:id/install",
            post(install_template),
        )
        .route("/api/customizations/export", get(export_customizations))
        .route("/api/customizations/import", post(import_customizations))
        .route("/api/mcp/:name/test", post(test_mcp))
        .route("/api/permissions/pending", get(list_pending_permissions))
        .route("/api/permissions/:id/resolve", post(resolve_permission))
        .route("/api/mcp/:name/connect", post(connect_mcp))
        .route("/api/mcp/:name/disconnect", post(disconnect_mcp))
        .route("/api/terminals", get(list_terminals).post(create_terminal))
        .route("/api/terminals/:id", delete(close_terminal))
        .route("/api/terminals/:id/write", post(write_terminal))
        .route("/api/terminals/:id/ws", get(terminal_ws))
        .merge(browser_native_routes::browser_native_router())
        .merge(platform_routes::platform_router())
        .merge(v2_routes::v2_router());

    let combined = if let Some(web_ui_dir) = v2_routes::resolve_web_ui_dir() {
        let index_file = web_ui_dir.join("index.html");
        api_router
            .route("/sw.js", get(v2_routes::noop_service_worker))
            .route("/_assets/:file", get(v2_routes::serve_web_asset))
            .fallback_service(
                ServeDir::new(web_ui_dir).fallback(ServeFile::new(index_file)),
            )
    } else {
        api_router
            .route("/", get(ui_index))
            .route("/styles.css", get(ui_styles))
            .route("/app.js", get(ui_script))
    };

    combined
        .layer(axum::middleware::from_fn(log_http_requests))
        .layer(axum::middleware::from_fn(validate_request_origin))
        .with_state(state)
}

async fn validate_request_origin(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let Some(origin) = req.headers().get(header::ORIGIN) else {
        return next.run(req).await;
    };
    let allowed = origin.to_str().ok().is_some_and(|origin| {
        if matches!(origin, "tauri://localhost" | "https://tauri.localhost" | "http://tauri.localhost") {
            return true;
        }
        let Some(host) = req.headers().get(header::HOST).and_then(|value| value.to_str().ok()) else {
            return false;
        };
        let Ok(parsed) = url::Url::parse(origin) else {
            return false;
        };
        let origin_host = parsed.host_str().unwrap_or_default();
        let Ok(request_host) = url::Url::parse(&format!("{}://{host}", parsed.scheme())) else {
            return false;
        };
        let same_host = origin_host.eq_ignore_ascii_case(request_host.host_str().unwrap_or_default())
            && parsed.port_or_known_default() == request_host.port_or_known_default();
        matches!(parsed.scheme(), "http" | "https") && same_host
    });
    if !allowed {
        return StatusCode::FORBIDDEN.into_response();
    }

    let origin_value = origin.clone();
    if req.method() == axum::http::Method::OPTIONS {
        return Response::builder()
            .status(StatusCode::NO_CONTENT)
            .header(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin_value)
            .header(header::ACCESS_CONTROL_ALLOW_METHODS, "GET, POST, PUT, PATCH, DELETE, OPTIONS")
            .header(header::ACCESS_CONTROL_ALLOW_HEADERS, "content-type, authorization, x-onethy-directory, x-opencode-directory")
            .header(header::VARY, "Origin")
            .body(axum::body::Body::empty())
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }

    let mut response = next.run(req).await;
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        origin_value,
    );
    response.headers_mut().insert(header::VARY, header::HeaderValue::from_static("Origin"));
    response
}

async fn log_http_requests(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let started = std::time::Instant::now();
    let resp = next.run(req).await;
    let status = resp.status().as_u16();
    let ms = started.elapsed().as_secs_f64() * 1000.0;

    // Endpoints /api/rpc/ são internos e não poluem logs.
    // Se for esse o caminho, apenas retornamos o resultado sem logar warning/error.
    if path.starts_with("/api/rpc/") {
        return resp;
    }

    // Assets e sondagens automaticas do navegador (ex.: source maps que nao
    // sao publicados e o probe do Chrome DevTools) geram 404 esperado: ficam
    // em debug mesmo em 4xx, para nao poluir o log com WARN. Erro 5xx nesses
    // caminhos continua sendo error, pois indica falha real do servidor.
    let noisy = path.starts_with("/_assets/")
        || path.starts_with("/api/experimental/logs")
        || path.starts_with("/icons/")
        || path.ends_with(".js.map")
        || path == "/.well-known/appspecific/com.chrome.devtools.json"
        || path == "/sw.js"
        || path == "/favicon.ico";

    // Polling frequente da UI/executor (status do navegador a cada 1s,
    // heartbeat, long-poll, info, breakdown, event): sucesso fica em debug
    // para nao encher o terminal; 4xx/5xx continua warn/error abaixo.
    let polling = path == "/api/browser-native/status"
        || path == "/api/browser-native/heartbeat"
        || path == "/api/browser-native/pending"
        || path == "/api/info"
        || path == "/api/event"
        || path.ends_with("/context/breakdown");

    if status >= 500 {
        tracing::error!("[http] {} {} -> {} ({:.1}ms)", method, path, status, ms);
    } else if polling && status < 400 {
        tracing::debug!("[http] {} {} -> {} ({:.1}ms)", method, path, status, ms);
    } else if noisy {
        tracing::debug!("[http] {} {} -> {} ({:.1}ms)", method, path, status, ms);
    } else if status >= 400 {
        tracing::warn!("[http] {} {} -> {} ({:.1}ms)", method, path, status, ms);
    } else {
        tracing::info!("[http] {} {} -> {} ({:.1}ms)", method, path, status, ms);
    }
    resp
}

pub async fn serve(engine: Arc<OnethyEngine>, addr: SocketAddr) -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    let web_ui = v2_routes::resolve_web_ui_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "embedded".to_string());
    tracing::info!("[boot] HTTP server listening on http://{bound} web_ui={web_ui}");
    onethy_core::scheduler::start_scheduler(Arc::clone(&engine));
    let router = build_router(engine);
    axum::serve(listener, router).await?;
    Ok(bound)
}

pub async fn spawn_background(
    engine: Arc<OnethyEngine>,
    addr: SocketAddr,
) -> std::io::Result<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let listener = TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    let web_ui = v2_routes::resolve_web_ui_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "embedded".to_string());
    tracing::info!("[boot] HTTP server listening on http://{bound} web_ui={web_ui}");
    onethy_core::scheduler::start_scheduler(Arc::clone(&engine));
    let router = build_router(engine);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok((bound, handle))
}

async fn ui_index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn ui_styles() -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/css; charset=utf-8")], STYLES_CSS)
}

async fn ui_script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "application/javascript; charset=utf-8")],
        APP_JS,
    )
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_string(),
        runtime: "rust".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        engine: "onethy-core".to_string(),
    })
}

async fn list_sessions(State(state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(state.engine.list_sessions()?))
}

async fn create_session(
    State(state): State<AppState>,
    Json(req): Json<CreateSessionRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let session = state.engine.create_session(req)?;
    Ok((StatusCode::CREATED, Json(session)))
}

async fn get_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let session = state
        .engine
        .get_session(&id)?
        .ok_or_else(|| ApiError::tagged(StatusCode::NOT_FOUND, "SessionNotFoundError", &[("sessionID", &id)], format!("Session not found: {id}")))?;
    Ok(Json(session))
}

async fn delete_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let removed = state.engine.delete_session(&id)?;
    if !removed {
        return Err(ApiError::tagged(StatusCode::NOT_FOUND, "SessionNotFoundError", &[("sessionID", &id)], format!("Session not found: {id}")));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn list_messages(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(state.engine.list_messages(&id)?))
}

async fn send_prompt(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<PromptRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let engine = Arc::clone(&state.engine);
    let session_id = id.clone();
    tokio::spawn(async move {
        if let Err(err) = engine.run_prompt(&session_id, req, None).await {
            tracing::warn!(session = %session_id, error = %err, "prompt execution ended with error");
        }
    });
    Ok((StatusCode::ACCEPTED, Json(json!({ "accepted": true, "session_id": id }))))
}

async fn sse_events(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.engine.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|item| match item {
        Ok(ev) => {
            let payload = serde_json::to_string(&ev).unwrap_or_default();
            Some(Ok(Event::default().data(payload)))
        }
        Err(_) => None,
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn list_memory(State(state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(state.engine.memory_list()?))
}

async fn read_memory(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let doc = state
        .engine
        .memory_read(&name)?
        .ok_or_else(|| ApiError::tagged(StatusCode::NOT_FOUND, "FileNotFoundError", &[("path", &name)], format!("Memory not found: {name}")))?;
    Ok(Json(doc))
}

async fn write_memory(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<PutMemoryRequest>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(state.engine.memory_write(&name, &req.content)?))
}

async fn delete_memory(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let removed = state.engine.memory_delete(&name)?;
    if !removed {
        return Err(ApiError::tagged(StatusCode::NOT_FOUND, "FileNotFoundError", &[("path", &name)], format!("Memory not found: {name}")));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn list_providers(State(state): State<AppState>) -> Json<impl serde::Serialize> {
    Json(state.engine.config().providers)
}

#[allow(dead_code)]
async fn get_config(State(state): State<AppState>) -> Json<OnethyConfig> {
    Json(state.engine.config())
}

#[allow(dead_code)]
async fn list_mcp(State(state): State<AppState>) -> Json<impl serde::Serialize> {
    Json(state.engine.mcp_statuses())
}

pub(crate) async fn add_mcp(
    State(state): State<AppState>,
    Json(srv): Json<McpServerConfig>,
) -> Result<impl IntoResponse, ApiError> {
    let mut cfg = state.engine.config();
    cfg.mcp_servers.retain(|existing| existing.name != srv.name);
    cfg.mcp_servers.push(srv);
    state.engine.update_config(cfg)?;
    Ok((StatusCode::CREATED, Json(state.engine.mcp_statuses())))
}

pub(crate) async fn put_config(
    State(state): State<AppState>,
    Json(cfg): Json<OnethyConfig>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(state.engine.update_config(cfg)?))
}

async fn list_agents(
    State(state): State<AppState>,
    Query(query): Query<DirQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let ws = query.directory.map(PathBuf::from);
    Ok(Json(state.engine.list_agents_in(ws.as_deref())))
}

async fn customization_errors(
    State(state): State<AppState>,
    Query(query): Query<DirQuery>,
) -> Json<impl serde::Serialize> {
    let ws = query.directory.map(PathBuf::from);
    Json(json!({ "errors": state.engine.customization_errors(ws.as_deref()) }))
}

async fn list_templates(State(state): State<AppState>) -> Json<impl serde::Serialize> {
    Json(state.engine.list_templates())
}

#[derive(Deserialize, Default)]
struct InstallTemplateRequest {
    #[serde(default)]
    overwrite: bool,
}

async fn install_template(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<InstallTemplateRequest>>,
) -> Result<impl IntoResponse, ApiError> {
    let overwrite = body.map(|Json(b)| b.overwrite).unwrap_or(false);
    let path = state.engine.install_template(&id, overwrite)?;
    Ok(Json(json!({ "installed": id, "path": path.display().to_string() })))
}

async fn export_customizations(State(state): State<AppState>) -> Json<impl serde::Serialize> {
    Json(state.engine.export_customizations())
}

#[derive(Deserialize)]
struct ImportCustomizationsRequest {
    bundle: CustomizationBundle,
    #[serde(default)]
    overwrite: bool,
}

async fn import_customizations(
    State(state): State<AppState>,
    Json(req): Json<ImportCustomizationsRequest>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(
        state.engine.import_customizations(&req.bundle, req.overwrite)?,
    ))
}

async fn test_mcp(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Json<impl serde::Serialize> {
    Json(state.engine.test_mcp(&name).await)
}

async fn create_agent(
    State(state): State<AppState>,
    Json(req): Json<CreateAgentRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let agent = state.engine.save_agent(&req)?;
    Ok((StatusCode::CREATED, Json(agent)))
}

async fn delete_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let removed = state.engine.delete_agent(&id)?;
    if !removed {
        return Err(ApiError::tagged(StatusCode::NOT_FOUND, "AgentNotFoundError", &[("agentID", &id)], format!("Agent not found: {id}")));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn list_skills(
    State(state): State<AppState>,
    Query(query): Query<DirQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let ws = query.directory.map(PathBuf::from);
    Ok(Json(state.engine.list_skills(ws.as_deref())?))
}

async fn list_instructions(
    State(state): State<AppState>,
    Query(query): Query<DirQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let ws = query.directory.map(PathBuf::from);
    Ok(Json(state.engine.list_instructions(ws.as_deref())?))
}

async fn list_hooks(State(state): State<AppState>) -> Json<impl serde::Serialize> {
    Json(state.engine.list_hooks())
}

async fn test_hook(
    State(state): State<AppState>,
    Json(req): Json<HookTestRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let dir = req.directory.map(PathBuf::from);
    if let Some(name) = req.name.as_deref().filter(|n| !n.trim().is_empty()) {
        return Ok(Json(state.engine.test_hook_by_name(name, dir.as_deref()).await?));
    }
    Ok(Json(state.engine.test_hook(&req.command, dir.as_deref()).await))
}

async fn list_pending_permissions(State(state): State<AppState>) -> Json<impl serde::Serialize> {
    Json(state.engine.permissions().list_pending())
}

async fn resolve_permission(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ResolvePermissionRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let resolved = state.engine.permissions().resolve(&id, req.decision).await?;
    Ok(Json(resolved))
}

// removed duplicate list_mcp and add_mcp after moving above

async fn connect_mcp(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let status = state.engine.connect_mcp(&name).await?;
    Ok(Json(status))
}

async fn disconnect_mcp(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Json<impl serde::Serialize> {
    state.engine.disconnect_mcp(&name);
    Json(json!({ "disconnected": name }))
}

async fn list_terminals(State(state): State<AppState>) -> Json<impl serde::Serialize> {
    Json(state.engine.terminals().list())
}

async fn create_terminal(
    State(state): State<AppState>,
    Json(req): Json<CreateTerminalRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let cwd = req
        .cwd
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let snap = state.engine.terminals().spawn(&cwd)?;
    Ok((StatusCode::CREATED, Json(snap.info)))
}

async fn write_terminal(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<TerminalWriteRequest>,
) -> Result<impl IntoResponse, ApiError> {
    state.engine.terminals().write(&id, &req.input).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn close_terminal(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    state.engine.terminals().close(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn terminal_ws(
    State(state): State<AppState>,
    Path(id): Path<String>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let (history, rx) = state.engine.terminals().subscribe(&id)?;
    let engine = Arc::clone(&state.engine);
    Ok(ws.on_upgrade(move |socket| handle_terminal_socket(socket, engine, id, history, rx)))
}

async fn handle_terminal_socket(
    mut socket: WebSocket,
    engine: Arc<OnethyEngine>,
    id: String,
    history: String,
    mut rx: tokio::sync::broadcast::Receiver<String>,
) {
    if !history.is_empty() && socket.send(WsMessage::Text(history)).await.is_err() {
        return;
    }

    loop {
        tokio::select! {
            chunk = rx.recv() => {
                match chunk {
                    Ok(text) => {
                        if socket.send(WsMessage::Text(text)).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
            inbound = socket.recv() => {
                match inbound {
                    Some(Ok(WsMessage::Text(text))) => {
                        let _ = engine.terminals().write(&id, &text).await;
                    }
                    Some(Ok(WsMessage::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onethy_core::default_provider_factory;
    use onethy_protocol::{AgentProfile, MemoryDocument, PendingPermission, Session, TerminalInfo};
    use onethy_storage::{ConfigStore, CustomizationsStore, GlobalMemoryBank, OnethyStore};
    use serde_json::Value;
    use std::fs;
    use std::net::{IpAddr, Ipv4Addr};

    #[tokio::test]
    async fn server_exposes_health_sessions_memory_agents_and_terminals_api() {
        let root = std::env::temp_dir().join(format!("onethy-srv-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("root");
        let store = Arc::new(OnethyStore::open(root.join("db.redb")).expect("db"));
        let memory = Arc::new(GlobalMemoryBank::new(root.join("mem")).expect("mem"));
        let cfg = Arc::new(ConfigStore::new(root.join("config.toml")));
        let custom = Arc::new(CustomizationsStore::new(root.join("custom")));
        let engine = OnethyEngine::with_dependencies(
            store,
            memory,
            cfg,
            custom,
            Arc::new(default_provider_factory),
        )
        .expect("engine");

        let (bound, handle) = spawn_background(engine, SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            .await
            .expect("spawn server");

        let client = reqwest::Client::new();
        let base = format!("http://{bound}");

        let health: HealthResponse = client
            .get(format!("{base}/api/health"))
            .send()
            .await
            .expect("health")
            .json()
            .await
            .expect("json");
        assert_eq!(health.runtime, "rust");

        let blocked = client
            .get(format!("{base}/api/health"))
            .header(header::ORIGIN, "https://attacker.example")
            .send()
            .await
            .expect("blocked origin");
        assert_eq!(blocked.status(), StatusCode::FORBIDDEN);

        let local_origin = client
            .get(format!("{base}/api/health"))
            .header(header::ORIGIN, format!("http://{bound}"))
            .send()
            .await
            .expect("local origin");
        assert_eq!(local_origin.status(), StatusCode::OK);
        assert_eq!(
            local_origin.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).unwrap(),
            &format!("http://{bound}")
        );

        let created: Session = client
            .post(format!("{base}/api/sessions"))
            .json(&json!({ "title": "Integration" }))
            .send()
            .await
            .expect("create")
            .json()
            .await
            .expect("session json");
        assert_eq!(created.title, "Integration");

        let v2_created: Value = client
            .post(format!("{base}/api/session"))
            .json(&json!({ "title": "V2 Integration", "directory": root.to_string_lossy() }))
            .send()
            .await
            .expect("create v2")
            .json()
            .await
            .expect("v2 session json");
        let v2_id = v2_created["data"]["id"].as_str().expect("v2 session id");

        let saved_mem: MemoryDocument = client
            .put(format!("{base}/api/memory/global-rules"))
            .json(&json!({ "content": "# Rules\nAlways fast." }))
            .send()
            .await
            .expect("put memory")
            .json()
            .await
            .expect("mem json");

        assert_eq!(saved_mem.name, "global-rules.md");

        let agents: Vec<AgentProfile> = client
            .get(format!("{base}/api/agents"))
            .send()
            .await
            .expect("agents")
            .json()
            .await
            .expect("agents json");
        assert!(agents.len() >= 5);

        let exported: Value = client
            .get(format!("{base}/api/experimental/session/{v2_id}/export?format=json"))
            .send()
            .await
            .expect("export")
            .json()
            .await
            .expect("export json");
        println!("EXPORTED_JSON={exported}");
        println!("EXPORTED_STATUS={}", exported["data"]["session"].is_null());

        let imported: Value = client
            .post(format!("{base}/api/experimental/session/import"))
            .json(&exported["data"])
            .send()
            .await
            .expect("import")
            .json()
            .await
            .expect("import json");
        println!("IMPORTED_JSON={imported}");
        let imported_id = imported["data"]["id"].as_str().unwrap_or("");
        assert!(!imported_id.is_empty());
        assert_ne!(imported_id, created.id);
        let mcp_list: Value = client.get(format!("{base}/api/mcp")).send().await.expect("mcp").json().await.expect("mcp json");
        assert!(mcp_list["data"].is_array());

        let pending: Vec<PendingPermission> = client
            .get(format!("{base}/api/permissions/pending"))
            .send()
            .await
            .expect("permissions")
            .json()
            .await
            .expect("permissions json");
        assert!(pending.is_empty());

        let term: TerminalInfo = client
            .post(format!("{base}/api/terminals"))
            .json(&json!({}))
            .send()
            .await
            .expect("term")
            .json()
            .await
            .expect("term json");
        assert!(term.running);
        let del = client
            .delete(format!("{base}/api/terminals/{}", term.id))
            .send()
            .await
            .expect("del term");
        assert_eq!(del.status(), reqwest::StatusCode::NO_CONTENT);

        // V2 boot parity assertions
        let info: Value = client.get(format!("{base}/api/info")).send().await.unwrap().json().await.unwrap();
        assert_eq!(info["capabilities"]["persistentPty"], true);

        let mut ev_resp = client.get(format!("{base}/api/event")).send().await.unwrap();
        assert_eq!(ev_resp.status(), reqwest::StatusCode::OK);
        let first_chunk = ev_resp.chunk().await.unwrap().unwrap_or_default();
        let ev_text = String::from_utf8_lossy(&first_chunk);
        assert!(ev_text.contains("\"server.connected\""), "unexpected sse: {ev_text}");
        drop(ev_resp);

        // Protocol-tagged 404 error assertions
        let ses_404 = client
            .get(format!("{base}/api/session/ses_missing_123"))
            .send()
            .await
            .expect("session 404");
        assert_eq!(ses_404.status(), reqwest::StatusCode::NOT_FOUND);
        let ses_404_body: Value = ses_404.json().await.expect("session 404 json");
        assert_eq!(ses_404_body["_tag"], "SessionNotFoundError");
        assert_eq!(ses_404_body["sessionID"], "ses_missing_123");
        assert!(ses_404_body["message"].as_str().is_some_and(|m| !m.is_empty()));

        let msg_404 = client
            .get(format!("{base}/api/session/ses_missing_123/message"))
            .send()
            .await
            .expect("session messages 404");
        assert_eq!(msg_404.status(), reqwest::StatusCode::NOT_FOUND);
        let msg_404_body: Value = msg_404.json().await.expect("session messages 404 json");
        assert_eq!(msg_404_body["_tag"], "SessionNotFoundError");
        assert_eq!(msg_404_body["sessionID"], "ses_missing_123");

        let pty_404 = client
            .get(format!("{base}/api/pty/pty_missing_123"))
            .send()
            .await
            .expect("pty 404");
        assert_eq!(pty_404.status(), reqwest::StatusCode::NOT_FOUND);
        let pty_404_body: Value = pty_404.json().await.expect("pty 404 json");
        assert_eq!(pty_404_body["_tag"], "PtyNotFoundError");
        assert_eq!(pty_404_body["ptyID"], "pty_missing_123");

        let fs_404 = client
            .get(format!("{base}/api/fs/read/does_not_exist_12345.txt"))
            .send()
            .await
            .expect("fs 404");
        assert_eq!(fs_404.status(), reqwest::StatusCode::NOT_FOUND);
        let fs_404_body: Value = fs_404.json().await.expect("fs 404 json");
        assert_eq!(fs_404_body["_tag"], "FileNotFoundError");
        assert!(fs_404_body["path"]
            .as_str()
            .is_some_and(|p| p.contains("does_not_exist_12345.txt")));

        let usage: Value = client
            .get(format!("{base}/api/experimental/usage/limits"))
            .send()
            .await
            .expect("usage limits")
            .json()
            .await
            .expect("usage limits json");
        assert!(usage["data"].is_null(), "expected usage limits null when signed out of console: {usage}");

        let refs: Value = client
            .get(format!("{base}/api/reference"))
            .send()
            .await
            .expect("reference list")
            .json()
            .await
            .expect("reference json");
        assert!(refs["data"].as_array().is_some_and(|a| !a.is_empty()));

        let bg_404 = client
            .post(format!("{base}/api/session/ses_missing_bg/background"))
            .send()
            .await
            .expect("bg 404");
        assert_eq!(bg_404.status(), reqwest::StatusCode::NOT_FOUND);
        let bg_404_body: Value = bg_404.json().await.expect("bg 404 json");
        assert_eq!(bg_404_body["_tag"], "SessionNotFoundError");

        let providers: Value = client.get(format!("{base}/api/provider")).send().await.unwrap().json().await.unwrap();
        assert!(!providers["data"].as_array().unwrap().iter().any(|p| p["id"] == "opencode"));

        let models: Value = client.get(format!("{base}/api/model")).send().await.unwrap().json().await.unwrap();
        assert!(!models["data"].as_array().unwrap().iter().any(|m| m["id"] == "big-pickle"));

        let agents_v2: Value = client.get(format!("{base}/api/agent")).send().await.unwrap().json().await.unwrap();
        assert!(agents_v2["data"].as_array().unwrap().iter().any(|a| a["id"] == "omni"));

        let mcp_v2: Value = client.get(format!("{base}/api/mcp")).send().await.unwrap().json().await.unwrap();
        assert!(mcp_v2["data"].is_array());

        let ses_v2: Value = client
            .post(format!("{base}/api/session"))
            .json(&json!({ "title": "V2 Test" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let sid = ses_v2["data"]["id"].as_str().unwrap().to_string();
        let msgs_v2: Value = client
            .get(format!("{base}/api/session/{sid}/message"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(msgs_v2["data"].is_array());

        let git_sum: Value = client
            .get(format!("{base}/api/experimental/git/summary"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(git_sum["data"]["detached"].is_boolean());

        let worktrees: Value = client
            .get(format!("{base}/api/worktree?projectID=global"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(worktrees.is_array(), "expected worktree list array: {worktrees}");

        let wt_refresh = client
            .post(format!("{base}/api/worktree/refresh"))
            .json(&json!({ "projectID": "global" }))
            .send()
            .await
            .unwrap();
        assert_eq!(wt_refresh.status(), reqwest::StatusCode::NO_CONTENT);

        let shells: Value = client
            .get(format!("{base}/api/config/shell"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(shells.is_array(), "expected shells array: {shells}");
        assert_eq!(shells[0]["acceptable"], true);

        let plugin_check: Value = client
            .post(format!("{base}/api/plugin/check"))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(plugin_check["data"].is_array(), "expected plugin check array: {plugin_check}");

        let terminals: Value = client
            .get(format!("{base}/api/experimental/terminals"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(terminals["data"]["ptys"].is_array());
        assert!(terminals["data"]["shells"].is_array());

        let profiles: Value = client
            .get(format!("{base}/api/experimental/terminals/profiles"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(profiles["data"].is_array());
        assert!(profiles["data"][0]["label"].is_string());
        assert!(profiles["data"][0]["isDefault"].is_boolean());

        let memory_v2: Value = client
            .get(format!("{base}/api/experimental/memory"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(memory_v2["files"].is_array(), "expected memory files array: {memory_v2}");

        let usage_limits: Value = client
            .get(format!("{base}/api/experimental/usage/limits"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(usage_limits["data"].is_null(), "expected usage limits null when signed out of console: {usage_limits}");

        let session_stats: Value = client
            .get(format!("{base}/api/experimental/session/stats"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(session_stats["data"]["sessions"].is_number(), "expected session stats number: {session_stats}");

        let syn_msg: Value = client
            .post(format!("{base}/api/session/{sid}/synthetic"))
            .json(&json!({ "text": "checkpoint msg" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let syn_id = syn_msg["data"]["id"].as_str().unwrap().to_string();

        let staged: Value = client
            .post(format!("{base}/api/session/{sid}/revert/stage"))
            .json(&json!({ "messageID": syn_id }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(staged["data"]["messageID"], syn_id);

        let cleared = client
            .delete(format!("{base}/api/session/{sid}/revert"))
            .send()
            .await
            .unwrap();
        assert_eq!(cleared.status(), reqwest::StatusCode::NO_CONTENT);

        let restaged = client
            .post(format!("{base}/api/session/{sid}/revert/stage"))
            .json(&json!({ "messageID": syn_id }))
            .send()
            .await
            .unwrap();
        assert_eq!(restaged.status(), reqwest::StatusCode::OK);

        let committed = client
            .post(format!("{base}/api/session/{sid}/revert/commit"))
            .send()
            .await
            .unwrap();
        assert_eq!(committed.status(), reqwest::StatusCode::NO_CONTENT);

        let compacted: Value = client
            .post(format!("{base}/api/session/{sid}/compact"))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(compacted["data"]["type"], "compaction");

        let context: Value = client
            .get(format!("{base}/api/session/{sid}/context"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(context["data"].is_array(), "expected context array: {context}");
        assert!(
            context["data"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["type"] == "system"
                    && m["text"]
                        .as_str()
                        .unwrap_or("")
                        .starts_with("[Compaction]")),
            "expected compaction system message in context: {context}"
        );

        let viewed = client
            .post(format!("{base}/api/session/{sid}/view"))
            .send()
            .await
            .unwrap();
        assert_eq!(viewed.status(), reqwest::StatusCode::NO_CONTENT);

        let inbox: Value = client
            .get(format!("{base}/api/session/{sid}/inbox"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(inbox["data"].is_array(), "expected inbox array: {inbox}");

        let sh_cmd = if cfg!(windows) {
            "Write-Output 'ok-shell'"
        } else {
            "echo ok-shell"
        };
        let sh_created: Value = client
            .post(format!("{base}/api/shell"))
            .json(&json!({ "command": sh_cmd, "timeout": 10000 }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let sh_id = sh_created["data"]["id"].as_str().unwrap().to_string();
        let sh_out: Value = client
            .get(format!("{base}/api/shell/{sh_id}/output"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(sh_out["data"]["output"].is_string());
        let sh_del = client
            .delete(format!("{base}/api/shell/{sh_id}"))
            .send()
            .await
            .unwrap();
        assert_eq!(sh_del.status(), reqwest::StatusCode::NO_CONTENT);

        let voice_models: Value = client
            .get(format!("{base}/api/experimental/voice/models"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(voice_models["data"]["models"].is_array(), "expected voice models array: {voice_models}");

        let ppty_created: Value = client
            .post(format!("{base}/api/experimental/session/{sid}/terminal"))
            .json(&json!({ "title": "Persistent Test" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let ppty_id = ppty_created["data"]["id"].as_str().unwrap().to_string();
        let ppty_list: Value = client
            .get(format!("{base}/api/experimental/session/{sid}/terminal"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            ppty_list["data"].as_array().map(|a| !a.is_empty()).unwrap_or(false),
            "expected persistent pty list: {ppty_list}"
        );
        let ppty_snap: Value = client
            .get(format!("{base}/api/experimental/persistent-pty/{ppty_id}/snapshot"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ppty_snap["data"]["info"]["id"], ppty_id);
        let ppty_del = client
            .delete(format!("{base}/api/experimental/persistent-pty/{ppty_id}"))
            .send()
            .await
            .unwrap();
        assert_eq!(ppty_del.status(), reqwest::StatusCode::NO_CONTENT);

        let cfg_patch = client
            .patch(format!("{base}/api/experimental/config"))
            .json(&json!({ "maxSteps": 20 }))
            .send()
            .await
            .unwrap();
        assert_eq!(cfg_patch.status(), reqwest::StatusCode::NO_CONTENT);

        let cred_created: Value = client
            .post(format!("{base}/api/credential"))
            .json(&json!({ "integrationID": "openai", "label": "Initial", "value": { "key": "sk-test" } }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let cid = cred_created["data"]["id"].as_str().unwrap().to_string();
        let cred_patch = client
            .patch(format!("{base}/api/credential/{cid}"))
            .json(&json!({ "label": "Updated" }))
            .send()
            .await
            .unwrap();
        assert_eq!(cred_patch.status(), reqwest::StatusCode::NO_CONTENT);
        let cred_act = client
            .post(format!("{base}/api/credential/{cid}/activate"))
            .send()
            .await
            .unwrap();
        assert_eq!(cred_act.status(), reqwest::StatusCode::NO_CONTENT);
        let cred_del = client
            .delete(format!("{base}/api/credential/{cid}"))
            .send()
            .await
            .unwrap();
        assert_eq!(cred_del.status(), reqwest::StatusCode::NO_CONTENT);

        let mcp_put = client
            .put(format!("{base}/api/experimental/mcp/test-srv"))
            .json(&json!({ "enabled": false, "config": { "type": "remote", "url": "http://127.0.0.1:9999/mcp" } }))
            .send()
            .await
            .unwrap();
        assert_eq!(mcp_put.status(), reqwest::StatusCode::NO_CONTENT);
        let mcp_disc = client
            .post(format!("{base}/api/experimental/mcp/test-srv/disconnect"))
            .send()
            .await
            .unwrap();
        assert_eq!(mcp_disc.status(), reqwest::StatusCode::NO_CONTENT);
        let mcp_del = client
            .delete(format!("{base}/api/experimental/mcp/test-srv"))
            .send()
            .await
            .unwrap();
        assert_eq!(mcp_del.status(), reqwest::StatusCode::NO_CONTENT);

        let logs_resp: Value = client
            .get(format!("{base}/api/experimental/logs?source=all&level=all&lines=50"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(logs_resp["file"].as_str().map(|s| !s.is_empty()).unwrap_or(false));
        assert!(logs_resp["lines"].is_array(), "expected logs lines array: {logs_resp}");

        let exp_resp: Value = client
            .post(format!("{base}/api/experimental/logs/export"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let exp_path = exp_resp["path"].as_str().unwrap().to_string();
        assert!(std::path::Path::new(&exp_path).is_file(), "exported bundle missing: {exp_path}");
        let _ = fs::remove_file(&exp_path);

        // Watcher, SSH, location reload, MCP resources
        let watch_on = client
            .post(format!("{base}/api/experimental/fs/watch"))
            .send()
            .await
            .unwrap();
        assert_eq!(watch_on.status(), reqwest::StatusCode::NO_CONTENT);
        let watch_off = client
            .delete(format!("{base}/api/experimental/fs/watch"))
            .send()
            .await
            .unwrap();
        assert_eq!(watch_off.status(), reqwest::StatusCode::NO_CONTENT);

        let ssh_hosts: Value = client
            .get(format!("{base}/api/experimental/ssh/hosts"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(ssh_hosts.is_array());
        let ssh_tunnels: Value = client
            .get(format!("{base}/api/experimental/ssh/tunnels"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(ssh_tunnels.is_array());

        let reloaded = client
            .post(format!("{base}/api/location/reload"))
            .send()
            .await
            .unwrap();
        assert_eq!(reloaded.status(), reqwest::StatusCode::NO_CONTENT);

        let mcp_res: Value = client
            .get(format!("{base}/api/mcp/resource"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(mcp_res["data"]["resources"].is_array());

        // Project archive/unarchive & Session archive + recursive delete
        let projects_before: Value = client
            .get(format!("{base}/api/project"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let pid = projects_before[0]["id"].as_str().unwrap().to_string();
        let archived_proj: Value = client
            .patch(format!("{base}/api/project/{pid}"))
            .json(&json!({ "archived": true }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(archived_proj["time"]["archived"].is_number(), "expected archived timestamp: {archived_proj}");
        let active_after: Value = client
            .get(format!("{base}/api/project"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(
            !active_after
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["id"] == pid),
            "archived project should be hidden by default: {active_after}"
        );
        let with_archived: Value = client
            .get(format!("{base}/api/project?archived=true"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(with_archived
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == pid));
        let unarchived_proj: Value = client
            .patch(format!("{base}/api/project/{pid}"))
            .json(&json!({ "archived": false }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(unarchived_proj["time"]["archived"].is_null());

        let child_ses: Value = client
            .post(format!("{base}/api/session"))
            .json(&json!({ "title": "Child", "parentID": sid }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let child_id = child_ses["data"]["id"].as_str().unwrap().to_string();
        let patch_arch = client
            .patch(format!("{base}/api/session/{sid}"))
            .json(&json!({ "archived": true }))
            .send()
            .await
            .unwrap();
        assert_eq!(patch_arch.status(), reqwest::StatusCode::NO_CONTENT);
        let del_parent = client
            .delete(format!("{base}/api/session/{sid}"))
            .send()
            .await
            .unwrap();
        assert_eq!(del_parent.status(), reqwest::StatusCode::NO_CONTENT);
        let get_parent = client
            .get(format!("{base}/api/session/{sid}"))
            .send()
            .await
            .unwrap();
        assert_eq!(get_parent.status(), reqwest::StatusCode::NOT_FOUND);
        let get_child = client
            .get(format!("{base}/api/session/{child_id}"))
            .send()
            .await
            .unwrap();
        assert_eq!(get_child.status(), reqwest::StatusCode::NOT_FOUND);

        // Integration connect (API Key returns 204 & Connection.Info shape) + OAuth schema
        let connect_key_resp = client
            .post(format!("{base}/api/integration/openrouter/connect/key"))
            .json(&json!({ "key": "sk-or-test-12345", "label": "Test Key" }))
            .send()
            .await
            .unwrap();
        assert_eq!(connect_key_resp.status(), reqwest::StatusCode::NO_CONTENT);

        let openrouter_int: Value = client
            .get(format!("{base}/api/integration/openrouter"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let conns = openrouter_int["data"]["connections"].as_array().unwrap();
        let test_conn = conns
            .iter()
            .find(|c| c["type"] == "credential" && c["method"] == "key" && c["label"] == "Test Key")
            .expect("saved credential connection in protocol shape");
        let test_cred_id = test_conn["id"].as_str().unwrap().to_string();
        let del_cred = client
            .delete(format!("{base}/api/credential/{test_cred_id}"))
            .send()
            .await
            .unwrap();
        assert_eq!(del_cred.status(), reqwest::StatusCode::NO_CONTENT);

        let oauth_start_resp = client
            .post(format!("{base}/api/integration/openrouter/connect/oauth"))
            .json(&json!({ "methodID": "oauth" }))
            .send()
            .await
            .unwrap();
        assert_eq!(oauth_start_resp.status(), reqwest::StatusCode::OK);
        let oauth_start: Value = oauth_start_resp.json().await.unwrap();
        let attempt_id = oauth_start["data"]["attemptID"].as_str().unwrap().to_string();
        assert_eq!(oauth_start["data"]["mode"], "auto");
        assert!(oauth_start["data"]["url"].as_str().unwrap().contains("openrouter.ai/auth"));
        assert!(oauth_start["data"]["instructions"].is_string());
        assert!(oauth_start["data"]["time"]["created"].is_u64());
        assert!(oauth_start["data"]["time"]["expires"].is_u64());

        let oauth_status: Value = client
            .get(format!("{base}/api/integration/openrouter/connect/oauth/{attempt_id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(oauth_status["data"]["status"], "pending");
        assert!(oauth_status["data"]["time"]["created"].is_u64());
        assert!(oauth_status["data"]["time"]["expires"].is_u64());

        let oauth_cancel = client
            .delete(format!("{base}/api/integration/openrouter/connect/oauth/{attempt_id}"))
            .send()
            .await
            .unwrap();
        assert_eq!(oauth_cancel.status(), reqwest::StatusCode::NO_CONTENT);

        // V2 session model/agent/move 204 contract + variant persistence + 400 validation
        let ses_create = client
            .post(format!("{base}/api/session"))
            .json(&json!({ "title": "Model Switch Test" }))
            .send()
            .await
            .unwrap();
        assert!(ses_create.status().is_success());
        let ses_body: Value = ses_create.json().await.unwrap();
        let ses_id = ses_body["data"]["id"].as_str().unwrap().to_string();

        let switch_bad = client
            .post(format!("{base}/api/session/{ses_id}/model"))
            .json(&json!({ "model": { "bad": true } }))
            .send()
            .await
            .unwrap();
        assert_eq!(switch_bad.status(), reqwest::StatusCode::BAD_REQUEST);
        let switch_bad_body: Value = switch_bad.json().await.unwrap();
        assert_eq!(switch_bad_body["_tag"], "InvalidRequestError");

        let switch_ok = client
            .post(format!("{base}/api/session/{ses_id}/model"))
            .json(&json!({
                "model": {
                    "providerID": "github-copilot",
                    "id": "claude-sonnet-5",
                    "variant": "  high  "
                }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(switch_ok.status(), reqwest::StatusCode::NO_CONTENT);

        let ses_get: Value = client
            .get(format!("{base}/api/session/{ses_id}"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ses_get["data"]["model"]["providerID"], "github-copilot");
        assert_eq!(ses_get["data"]["model"]["id"], "claude-sonnet-5");
        assert_eq!(ses_get["data"]["model"]["variant"], "high");

        let switch_agent = client
            .post(format!("{base}/api/session/{ses_id}/agent"))
            .json(&json!({ "agent": "architect" }))
            .send()
            .await
            .unwrap();
        assert_eq!(switch_agent.status(), reqwest::StatusCode::NO_CONTENT);

        let move_resp = client
            .post(format!("{base}/api/session/{ses_id}/move"))
            .json(&json!({ "directory": root.to_string_lossy() }))
            .send()
            .await
            .unwrap();
        assert_eq!(move_resp.status(), reqwest::StatusCode::NO_CONTENT);

        let ses_del = client
            .delete(format!("{base}/api/session/{ses_id}"))
            .send()
            .await
            .unwrap();
        assert_eq!(ses_del.status(), reqwest::StatusCode::NO_CONTENT);

        // V2 config GET/PATCH sync + session log SSE + websearch HTML parser + PTY handoff
        let cfg_patch = client
            .patch(format!("{base}/api/experimental/config"))
            .json(&json!({ "permissionMode": "interactive" }))
            .send()
            .await
            .unwrap();
        assert_eq!(cfg_patch.status(), reqwest::StatusCode::NO_CONTENT);

        let cfg_entries: Value = client
            .get(format!("{base}/api/config"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let cfg_arr = cfg_entries.as_array().expect("config entries array");
        assert!(!cfg_arr.is_empty());
        assert_eq!(cfg_arr[0]["type"], "document");
        assert_eq!(
            cfg_arr[0]["info"]["experimental"]["permissionMode"],
            "interactive"
        );

        let log_404 = client
            .get(format!("{base}/api/experimental/session/ses_missing_log/log?follow=false"))
            .send()
            .await
            .unwrap();
        assert_eq!(log_404.status(), reqwest::StatusCode::NOT_FOUND);

        let ses_for_log: Value = client
            .post(format!("{base}/api/session"))
            .json(&json!({ "title": "Log SSE Test" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let log_sid = ses_for_log["data"]["id"].as_str().unwrap().to_string();
        let log_resp = client
            .get(format!("{base}/api/experimental/session/{log_sid}/log?follow=false"))
            .send()
            .await
            .unwrap();
        assert_eq!(log_resp.status(), reqwest::StatusCode::OK);
        let log_text = log_resp.text().await.unwrap();
        assert!(log_text.contains("\"synced\""), "unexpected log sse: {log_text}");
        let _ = client.delete(format!("{base}/api/session/{log_sid}")).send().await;

        let handoff_empty: Value = client
            .post(format!("{base}/api/experimental/persistent-pty/handoff"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(handoff_empty["handoff"].is_null());

        let ddg_html = r#"
          <table>
            <tr><td><a rel="nofollow" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fdocs&amp;rut=1" class="result-link">Rust &amp; Axum Guide</a></td></tr>
            <tr><td class="result-snippet">Build <b>fast</b> APIs &#39;natively&#39;.</td></tr>
          </table>
        "#;
        let parsed = v2_routes::parse_ddg_lite_results(ddg_html, 5);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0]["url"], "https://example.com/docs");
        assert_eq!(parsed[0]["title"], "Rust & Axum Guide");
        assert_eq!(parsed[0]["content"], "Build fast APIs 'natively'.");

        handle.abort();
        let _ = fs::remove_dir_all(root);
    }
}
