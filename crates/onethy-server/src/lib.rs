use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::Stream;
use onethy_core::{EngineError, OnethyEngine};
use onethy_protocol::{
    CreateSessionRequest, HealthResponse, OnethyConfig, PromptRequest, PutMemoryRequest,
};
use serde_json::json;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;
use tower_http::cors::{Any, CorsLayer};

const INDEX_HTML: &str = include_str!("../../onethy-desktop/ui/index.html");
const STYLES_CSS: &str = include_str!("../../onethy-desktop/ui/styles.css");
const APP_JS: &str = include_str!("../../onethy-desktop/ui/app.js");

#[derive(Clone)]
pub struct AppState {
    pub engine: Arc<OnethyEngine>,
}

struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

impl From<EngineError> for ApiError {
    fn from(err: EngineError) -> Self {
        let status = match &err {
            EngineError::SessionNotFound(_) | EngineError::UnknownProvider(_) => StatusCode::NOT_FOUND,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Self(status, err.to_string())
    }
}

pub fn build_router(engine: Arc<OnethyEngine>) -> Router {
    let state = AppState { engine };
    let cors = CorsLayer::new().allow_origin(Any).allow_methods(Any).allow_headers(Any);

    Router::new()
        .route("/", get(ui_index))
        .route("/styles.css", get(ui_styles))
        .route("/app.js", get(ui_script))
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
        .route("/api/tools", get(list_tools))
        .route("/api/providers", get(list_providers))
        .route("/api/config", get(get_config).put(put_config))
        .route("/api/mcp", get(list_mcp))
        .layer(cors)
        .with_state(state)
}

pub async fn serve(engine: Arc<OnethyEngine>, addr: SocketAddr) -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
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
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("session `{id}` not found")))?;
    Ok(Json(session))
}

async fn delete_session(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let removed = state.engine.delete_session(&id)?;
    if !removed {
        return Err(ApiError(StatusCode::NOT_FOUND, format!("session `{id}` not found")));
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
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, format!("memory `{name}` not found")))?;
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
        return Err(ApiError(StatusCode::NOT_FOUND, format!("memory `{name}` not found")));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn list_tools(State(state): State<AppState>) -> Json<impl serde::Serialize> {
    Json(state.engine.tool_definitions())
}

async fn list_providers(State(state): State<AppState>) -> Json<impl serde::Serialize> {
    Json(state.engine.config().providers)
}

async fn get_config(State(state): State<AppState>) -> Json<OnethyConfig> {
    Json(state.engine.config())
}

async fn put_config(
    State(state): State<AppState>,
    Json(cfg): Json<OnethyConfig>,
) -> Result<impl IntoResponse, ApiError> {
    Ok(Json(state.engine.update_config(cfg)?))
}

async fn list_mcp(State(state): State<AppState>) -> Json<impl serde::Serialize> {
    Json(state.engine.mcp_statuses())
}

#[cfg(test)]
mod tests {
    use super::*;
    use onethy_core::default_provider_factory;
    use onethy_protocol::{MemoryDocument, Session};
    use onethy_storage::{ConfigStore, GlobalMemoryBank, OnethyStore};
    use std::fs;
    use std::net::{IpAddr, Ipv4Addr};

    #[tokio::test]
    async fn server_exposes_health_sessions_and_memory_api() {
        let root = std::env::temp_dir().join(format!("onethy-srv-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("root");
        let store = Arc::new(OnethyStore::open(root.join("db.redb")).expect("db"));
        let memory = Arc::new(GlobalMemoryBank::new(root.join("mem")).expect("mem"));
        let cfg = Arc::new(ConfigStore::new(root.join("config.toml")));
        let engine = OnethyEngine::with_dependencies(store, memory, cfg, Arc::new(default_provider_factory))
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

        handle.abort();
        let _ = fs::remove_dir_all(root);
    }
}
