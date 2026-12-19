use crate::{ApiError, AppState};
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use onethy_protocol::BrowserNavigateRequest;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::Duration;

const BROWSER_UI_HTML: &str = include_str!("browser_ui.html");

#[derive(Deserialize)]
struct BrowserTabQuery {
    tab_id: Option<String>,
    only_errors: Option<bool>,
    url_contains: Option<String>,
}

#[derive(Deserialize)]
struct NewTabRequest {
    url: Option<String>,
}

#[derive(Deserialize)]
struct TabIdRequest {
    tab_id: Option<String>,
}

#[derive(Deserialize)]
struct EvaluateRequest {
    expression: String,
    #[serde(rename = "ref")]
    target_ref: Option<String>,
    tab_id: Option<String>,
}

#[derive(Deserialize)]
struct FindRequest {
    query: String,
    tab_id: Option<String>,
}

#[derive(Deserialize)]
struct InspectRequest {
    x: f64,
    y: f64,
    tab_id: Option<String>,
}

#[derive(Deserialize)]
struct ViewportRequest {
    width: u32,
    height: u32,
    mobile: Option<bool>,
    tab_id: Option<String>,
}

#[derive(Deserialize)]
struct BookmarkToggleRequest {
    url: String,
    title: Option<String>,
}

#[derive(Deserialize)]
struct HandoffResolveRequest {
    note: Option<String>,
}

#[derive(Deserialize)]
struct OpenExternalRequest {
    url: String,
}

pub fn browser_router() -> Router<AppState> {
    Router::new()
        .route("/api/browser/ui", get(browser_ui))
        .route("/api/browser/status", get(browser_status))
        .route("/api/browser/state", get(browser_state))
        .route("/api/browser/tabs", get(browser_tabs))
        .route("/api/browser/tabs/new", post(browser_tabs_new))
        .route("/api/browser/tabs/select", post(browser_tabs_select))
        .route("/api/browser/tabs/close", post(browser_tabs_close))
        .route("/api/browser/navigate", post(browser_navigate))
        .route("/api/browser/back", post(browser_back))
        .route("/api/browser/forward", post(browser_forward))
        .route("/api/browser/reload", post(browser_reload))
        .route("/api/browser/stop", post(browser_stop))
        .route("/api/browser/snapshot", post(browser_snapshot))
        .route("/api/browser/screenshot", post(browser_screenshot))
        .route("/api/browser/pdf", post(browser_pdf))
        .route("/api/browser/frame.jpg", get(browser_frame_jpg))
        .route("/api/browser/ws", get(browser_ws))
        .route("/api/browser/input", post(browser_input))
        .route("/api/browser/viewport", post(browser_viewport))
        .route("/api/browser/evaluate", post(browser_evaluate))
        .route("/api/browser/find", post(browser_find))
        .route("/api/browser/inspect", post(browser_inspect))
        .route("/api/browser/console", get(browser_console))
        .route("/api/browser/network", get(browser_network))
        .route("/api/browser/storage", get(browser_storage))
        .route("/api/browser/storage/clear", post(browser_storage_clear))
        .route("/api/browser/bookmarks", get(browser_bookmarks))
        .route("/api/browser/bookmarks/toggle", post(browser_bookmarks_toggle))
        .route("/api/browser/handoff/resolve", post(browser_handoff_resolve))
        .route("/api/browser/open-external", post(browser_open_external))
}

async fn browser_ui() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        BROWSER_UI_HTML,
    )
        .into_response()
}

async fn browser_status(State(state): State<AppState>) -> Json<impl serde::Serialize> {
    Json(state.engine.browser().status().await)
}

async fn browser_state(State(state): State<AppState>) -> Json<Value> {
    let browser = state.engine.browser();
    let status = browser.status().await;
    let tabs = if status.running {
        browser.list_tabs().await.unwrap_or_default()
    } else {
        Vec::new()
    };
    let (vw, vh) = browser.get_viewport();
    Json(json!({
        "status": status,
        "tabs": tabs,
        "activeTabId": browser.active_tab_id(),
        "viewport": { "width": vw, "height": vh },
        "zoom": browser.get_zoom(),
        "bookmarks": browser.bookmarks_list(),
        "history": browser.history_list(),
        "handoff": browser.current_handoff(),
        "mcp": {
            "name": "onethy-playwright",
            "status": "connected",
            "tools": 22
        }
    }))
}

async fn browser_tabs(State(state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    let tabs = state
        .engine
        .browser()
        .list_tabs()
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(tabs))
}

async fn browser_tabs_new(
    State(state): State<AppState>,
    Json(req): Json<NewTabRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let tab = state
        .engine
        .browser()
        .new_tab(req.url.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(tab))
}

async fn browser_tabs_select(
    State(state): State<AppState>,
    Json(req): Json<TabIdRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let tid = req.tab_id.unwrap_or_default();
    let tab = state
        .engine
        .browser()
        .select_tab(&tid)
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(tab))
}

async fn browser_tabs_close(
    State(state): State<AppState>,
    Json(req): Json<TabIdRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let remaining = state
        .engine
        .browser()
        .close_tab(req.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(remaining))
}

async fn browser_navigate(
    State(state): State<AppState>,
    Json(req): Json<BrowserNavigateRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let tab = state
        .engine
        .browser()
        .navigate(&req.url, req.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(tab))
}

async fn browser_back(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let tab = state
        .engine
        .browser()
        .go_back(query.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(tab))
}

async fn browser_forward(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let tab = state
        .engine
        .browser()
        .go_forward(query.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(tab))
}

async fn browser_reload(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let tab = state
        .engine
        .browser()
        .reload(query.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(tab))
}

async fn browser_stop(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Result<StatusCode, ApiError> {
    state
        .engine
        .browser()
        .stop(query.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn browser_snapshot(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let snap = state
        .engine
        .browser()
        .snapshot(query.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "snapshot": snap })))
}

async fn browser_screenshot(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let path = state
        .engine
        .browser()
        .screenshot(query.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "path": path.display().to_string() })))
}

async fn browser_pdf(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let path = state
        .engine
        .browser()
        .pdf_save(query.tab_id.as_deref(), false, true)
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "path": path.display().to_string() })))
}

async fn browser_frame_jpg(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Result<Response, ApiError> {
    let bytes = state
        .engine
        .browser()
        .screenshot_bytes(query.tab_id.as_deref(), "jpeg", 72, false)
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok((
        [
            (header::CONTENT_TYPE, "image/jpeg"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        bytes,
    )
        .into_response())
}

async fn browser_input(
    State(state): State<AppState>,
    Json(payload): Json<Value>,
) -> Result<StatusCode, ApiError> {
    dispatch_input(&state, payload)
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn dispatch_input(state: &AppState, payload: Value) -> Result<(), String> {
    let browser = state.engine.browser();
    let tab_id = payload["tab_id"].as_str();
    match payload["type"].as_str().unwrap_or("") {
        "mouse" => {
            let kind = payload["kind"].as_str().unwrap_or("mouseMoved");
            let x = payload["x"].as_f64().unwrap_or(0.0);
            let y = payload["y"].as_f64().unwrap_or(0.0);
            let button = payload["button"].as_str().unwrap_or("left");
            let click_count = payload["clickCount"].as_i64().unwrap_or(1) as i32;
            let dx = payload["deltaX"].as_f64().unwrap_or(0.0);
            let dy = payload["deltaY"].as_f64().unwrap_or(0.0);
            browser
                .mouse_event(kind, x, y, button, click_count, dx, dy, tab_id)
                .await
                .map_err(|e| e.to_string())
        }
        "key" => {
            let key = payload["key"].as_str().unwrap_or("");
            browser
                .press_key(key, tab_id)
                .await
                .map_err(|e| e.to_string())
        }
        "text" => {
            let text = payload["text"].as_str().unwrap_or("");
            browser
                .insert_text(text, tab_id)
                .await
                .map_err(|e| e.to_string())
        }
        "resize" => {
            let w = payload["width"].as_u64().unwrap_or(1280) as u32;
            let h = payload["height"].as_u64().unwrap_or(800) as u32;
            let mobile = payload["mobile"].as_bool().unwrap_or(false);
            browser
                .set_viewport(w, h, mobile, tab_id)
                .await
                .map_err(|e| e.to_string())
        }
        "navigate" => {
            let url = payload["url"].as_str().unwrap_or("about:blank");
            browser
                .navigate(url, tab_id)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        }
        "select_tab" => {
            let id = payload["tab_id"].as_str().unwrap_or("");
            browser
                .select_tab(id)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        }
        _ => Ok(()),
    }
}

async fn browser_ws(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_browser_ws(socket, state))
}

async fn handle_browser_ws(mut socket: WebSocket, state: AppState) {
    let mut ticker = tokio::time::interval(Duration::from_millis(140));
    let mut last_hash: u64 = 0;

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                let status = state.engine.browser().status().await;
                if !status.running || status.tab_count == 0 {
                    continue;
                }
                let active = state.engine.browser().active_tab_id();
                if let Ok(bytes) = state.engine.browser().screenshot_bytes(active.as_deref(), "jpeg", 72, false).await {
                    let mut hasher = DefaultHasher::new();
                    bytes.hash(&mut hasher);
                    let h = hasher.finish();
                    if h != last_hash {
                        last_hash = h;
                        if socket.send(WsMessage::Binary(bytes)).await.is_err() {
                            break;
                        }
                    }
                }
            }
            msg = socket.recv() => {
                match msg {
                    Some(Ok(WsMessage::Text(text))) => {
                        if let Ok(val) = serde_json::from_str::<Value>(&text) {
                            if val["type"].as_str() == Some("ping") {
                                let _ = socket.send(WsMessage::Text(json!({ "type": "pong" }).to_string())).await;
                            } else {
                                let _ = dispatch_input(&state, val).await;
                                last_hash = 0;
                            }
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}

async fn browser_viewport(
    State(state): State<AppState>,
    Json(req): Json<ViewportRequest>,
) -> Result<impl IntoResponse, ApiError> {
    state
        .engine
        .browser()
        .set_viewport(
            req.width,
            req.height,
            req.mobile.unwrap_or(false),
            req.tab_id.as_deref(),
        )
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "width": req.width, "height": req.height })))
}

async fn browser_evaluate(
    State(state): State<AppState>,
    Json(req): Json<EvaluateRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let val = state
        .engine
        .browser()
        .evaluate_on_ref(
            &req.expression,
            req.target_ref.as_deref(),
            req.tab_id.as_deref(),
        )
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(val))
}

async fn browser_find(
    State(state): State<AppState>,
    Json(req): Json<FindRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let val = state
        .engine
        .browser()
        .find_text(&req.query, req.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(val))
}

async fn browser_inspect(
    State(state): State<AppState>,
    Json(req): Json<InspectRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let val = state
        .engine
        .browser()
        .inspect_at(req.x, req.y, req.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(val))
}

async fn browser_console(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Json<Value> {
    let entries = state
        .engine
        .browser()
        .console_messages(query.tab_id.as_deref(), query.only_errors.unwrap_or(false))
        .await
        .unwrap_or_default();
    Json(json!({ "entries": entries }))
}

async fn browser_network(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Json<Value> {
    let requests = state
        .engine
        .browser()
        .network_requests(query.tab_id.as_deref(), query.url_contains.as_deref())
        .await
        .unwrap_or_default();
    Json(json!({ "requests": requests }))
}

async fn browser_storage(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Json<Value> {
    let data = state
        .engine
        .browser()
        .get_storage(query.tab_id.as_deref())
        .await
        .unwrap_or_else(|_| json!({ "cookies": [], "localStorage": [], "sessionStorage": [] }));
    Json(data)
}

async fn browser_storage_clear(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> StatusCode {
    let _ = state
        .engine
        .browser()
        .clear_site_data(query.tab_id.as_deref())
        .await;
    StatusCode::NO_CONTENT
}

async fn browser_bookmarks(State(state): State<AppState>) -> Json<Value> {
    Json(json!({ "items": state.engine.browser().bookmarks_list() }))
}

async fn browser_bookmarks_toggle(
    State(state): State<AppState>,
    Json(req): Json<BookmarkToggleRequest>,
) -> Json<Value> {
    let items = state
        .engine
        .browser()
        .bookmarks_toggle(&req.url, req.title.as_deref().unwrap_or(""));
    Json(json!({ "items": items }))
}

async fn browser_handoff_resolve(
    State(state): State<AppState>,
    Json(req): Json<HandoffResolveRequest>,
) -> StatusCode {
    state.engine.browser().resolve_handoff(req.note.as_deref());
    StatusCode::NO_CONTENT
}

async fn browser_open_external(Json(req): Json<OpenExternalRequest>) -> StatusCode {
    let trimmed = req.url.trim();
    let lower = trimmed.to_ascii_lowercase();
    let url = if lower.starts_with("http://") || lower.starts_with("https://") {
        trimmed.to_string()
    } else if lower.starts_with("localhost") || lower.starts_with("127.0.0.1") {
        format!("http://{trimmed}")
    } else {
        format!("https://{trimmed}")
    };
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return StatusCode::BAD_REQUEST;
    }
    #[cfg(windows)]
    let spawned = std::process::Command::new("cmd.exe")
        .args(["/C", "start", "", &url])
        .spawn()
        .is_ok();
    #[cfg(not(windows))]
    let spawned = std::process::Command::new("xdg-open")
        .arg(&url)
        .spawn()
        .is_ok();
    if spawned {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}
