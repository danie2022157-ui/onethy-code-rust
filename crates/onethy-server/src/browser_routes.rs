use crate::{ApiError, AppState};
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use onethy_browser::cdp_hub::HubEvent;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::Duration;

const BROWSER_UI_HTML: &str = include_str!("browser_ui.html");

#[derive(Deserialize)]
struct NavigateApiRequest {
    url: String,
    #[serde(default, alias = "tabID")]
    tab_id: Option<String>,
    #[serde(default)]
    fast: bool,
}

#[derive(Deserialize)]
struct FaviconQuery {
    url: Option<String>,
}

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
    dpr: Option<f64>,
    tab_id: Option<String>,
}

#[derive(Deserialize)]
struct ProfileRequest {
    action: String,
    id: Option<String>,
    name: Option<String>,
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

#[derive(Deserialize)]
struct ZoomRequest {
    zoom: Option<f64>,
    direction: Option<String>,
    tab_id: Option<String>,
}

#[derive(Deserialize)]
struct ColorSchemeRequest {
    scheme: String,
    tab_id: Option<String>,
}

#[derive(Deserialize)]
struct ThrottleRequest {
    preset: String,
    tab_id: Option<String>,
}

#[derive(Deserialize)]
struct NetworkMockRequest {
    #[serde(rename = "urlPattern")]
    url_pattern: String,
    status: Option<u16>,
    #[serde(rename = "contentType")]
    content_type: Option<String>,
    body: Option<String>,
    tab_id: Option<String>,
}

#[derive(Deserialize)]
struct DialogRequest {
    action: String,
    #[serde(rename = "promptText")]
    prompt_text: Option<String>,
    tab_id: Option<String>,
}

#[derive(Deserialize)]
struct ControlRequest {
    mode: String,
}

#[derive(Deserialize)]
struct RecordRequest {
    action: String,
    tab_id: Option<String>,
}

#[derive(Deserialize)]
struct OverlayRequest {
    kind: String,
    x: Option<f64>,
    y: Option<f64>,
    label: Option<String>,
    tab_id: Option<String>,
}

pub fn browser_router() -> Router<AppState> {
    #[cfg(windows)]
    let native_routes = Router::new()
        .route("/api/browser/native-preview/status", get(native_preview_status))
        .route("/api/browser/native-preview/cookie-count", get(native_cookie_count))
        .route("/api/browser/native-preview", get(native_preview_ui))
        .route("/api/browser/native-preview/ws", get(native_preview_ws))
        .route("/api/browser/native-preview/select", post(native_preview_select))
        .route("/api/browser/native-preview/close", post(native_preview_close));
    #[cfg(not(windows))]
    let native_routes = Router::new();
    Router::new()
        .merge(native_routes)
        .route("/api/browser/ui", get(browser_ui))
        .route("/api/browser/status", get(browser_status))
        .route("/api/browser/state", get(browser_state))
        .route("/api/browser/ports", get(browser_ports))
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
        .route("/api/browser/viewport/reset", post(browser_viewport_reset))
        .route("/api/browser/zoom", post(browser_zoom))
        .route("/api/browser/color-scheme", post(browser_color_scheme))
        .route("/api/browser/throttle", post(browser_throttle))
        .route("/api/browser/evaluate", post(browser_evaluate))
        .route("/api/browser/find", post(browser_find))
        .route("/api/browser/inspect", post(browser_inspect))
        .route("/api/browser/pick-rects", get(browser_pick_rects))
        .route("/api/browser/favicon", get(browser_favicon))
        .route("/api/browser/console", get(browser_console))
        .route("/api/browser/network", get(browser_network))
        .route("/api/browser/network/mocks", get(browser_network_mocks))
        .route("/api/browser/network/mock", post(browser_network_mock))
        .route("/api/browser/network/mocks/clear", post(browser_network_mocks_clear))
        .route("/api/browser/network/:id", get(browser_network_detail))
        .route("/api/browser/storage", get(browser_storage))
        .route("/api/browser/storage/:kind", get(browser_storage_kind).delete(browser_storage_clear_kind))
        .route("/api/browser/storage/clear", post(browser_storage_clear))
        .route("/api/browser/bookmarks", get(browser_bookmarks))
        .route("/api/browser/bookmarks/toggle", post(browser_bookmarks_toggle))
        .route("/api/browser/history/clear", post(browser_history_clear))
        .route("/api/browser/dialog", post(browser_dialog))
        .route("/api/browser/control", post(browser_control))
        .route("/api/browser/record", post(browser_record))
        .route("/api/browser/overlay", post(browser_overlay))
        .route("/api/browser/handoff/resolve", post(browser_handoff_resolve))
        .route("/api/browser/profiles", get(browser_profiles_list).post(browser_profiles_action))
        .route("/api/browser/access", get(browser_access_get))
        .route("/api/browser/access/approve", post(browser_access_approve))
        .route("/api/browser/access/permission", post(browser_access_permission))
        .route("/api/browser/mode", get(browser_mode_get).post(browser_mode_set))
        .route("/api/browser/session", get(browser_session_get))
        .route("/api/browser/session/restore", post(browser_session_restore))
        .route("/api/browser/frames", get(browser_frames))
        .route("/api/browser/find-refs", post(browser_find_refs))
        .route("/api/browser/check", post(browser_check))
        .route("/api/browser/scroll", post(browser_scroll))
        .route("/api/browser/files", get(browser_files_list))
        .route("/api/browser/files/drop", post(browser_files_drop))
        .route("/api/browser/files/:id", get(browser_files_get))
        .route("/api/browser/storage/set", post(browser_storage_set))
        .route("/api/browser/network/unmock", post(browser_network_unmock))
        .route("/api/browser/permissions/set", post(browser_permissions_set))
        .route("/api/browser/trace/start", post(browser_trace_start))
        .route("/api/browser/trace/stop", post(browser_trace_stop))
        .route("/api/browser/trace/analyze", post(browser_trace_analyze))
        .route("/api/browser/cpu/start", post(browser_cpu_start))
        .route("/api/browser/cpu/stop", post(browser_cpu_stop))
        .route("/api/browser/cpu/analyze", post(browser_cpu_analyze))
        .route("/api/browser/heap/snapshot", post(browser_heap_snapshot))
        .route("/api/browser/heap/summary", post(browser_heap_summary))
        .route("/api/browser/heap/query", post(browser_heap_query))
        .route("/api/browser/heap/object", post(browser_heap_object))
        .route("/api/browser/heap/compare", post(browser_heap_compare))
        .route("/api/browser/audit", post(browser_audit))
        .route("/api/browser/comments", get(browser_comments_list).post(browser_comments_add))
        .route("/api/browser/extension/status", get(browser_extension_status))
        .route("/api/browser/extension/ws", get(browser_extension_ws))
        .route("/api/browser/extension/command", post(browser_extension_command))
        .route("/api/browser/open-external", post(browser_open_external))
}

async fn browser_ui() -> Response {
    #[cfg(windows)]
    if std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
        return native_preview_ui().await;
    }
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        BROWSER_UI_HTML,
    )
        .into_response()
}

#[cfg(windows)]
async fn native_preview_status(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let browser = state.engine.browser();
    let running = browser.native_experimental_running().await;
    let tabs = if running {
        browser.native_experimental_tabs().await.map_err(|error| ApiError::message(StatusCode::BAD_GATEWAY, error.to_string()))?
    } else { Vec::new() };
    let active = if running { browser.native_experimental_active().await } else { None };
    Ok(Json(json!({"running":running, "tabs":tabs, "active":active, "foregroundRevision":browser.native_foreground_revision()})))
}

#[cfg(windows)]
async fn native_preview_ui() -> Response {
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], include_str!("native_browser_preview.html")).into_response()
}

#[cfg(windows)]
#[derive(Deserialize)]
struct NativeTabRequest { tab_id: u64 }

#[cfg(windows)]
async fn native_preview_select(State(state): State<AppState>, Json(request): Json<NativeTabRequest>) -> Result<StatusCode, ApiError> {
    state.engine.browser().native_experimental_select(request.tab_id).await
        .map_err(|error| ApiError::message(StatusCode::BAD_REQUEST, error.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(windows)]
async fn native_preview_close(State(state): State<AppState>, Json(request): Json<NativeTabRequest>) -> Result<StatusCode, ApiError> {
    state.engine.browser().native_experimental_close(request.tab_id).await
        .map_err(|error| ApiError::message(StatusCode::BAD_REQUEST, error.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(windows)]
async fn native_preview_ws(ws: WebSocketUpgrade, State(state): State<AppState>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| native_preview_socket(socket, state))
}

#[cfg(windows)]
async fn native_preview_socket(mut socket: WebSocket, state: AppState) {
    let Ok(_lease) = state.native_preview_lease.try_lock() else {
        let _ = socket.send(WsMessage::Text(json!({"type":"error", "message":"A prévia experimental já está aberta em outra conexão."}).to_string())).await;
        return;
    };
    let browser = state.engine.browser();
    if let Err(error) = browser.ensure_native_experimental().await {
        let _ = socket.send(WsMessage::Text(json!({"type":"error", "message":error.to_string()}).to_string())).await;
        return;
    }
    let mut ticker = tokio::time::interval(Duration::from_millis(50));
    let mut last_state = String::new();
    loop {
        tokio::select! {
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(WsMessage::Text(text))) => {
                        if let Ok(value) = serde_json::from_str::<Value>(&text) {
                            let id = value["tab_id"].as_u64().unwrap_or(0);
                            let result = match value["type"].as_str().unwrap_or("") {
                                "open" => browser.native_experimental_open(value["url"].as_str().unwrap_or("about:blank")).await.map(|_| ()),
                                "select" => browser.native_experimental_select(id).await,
                                "close" => browser.native_experimental_close(id).await,
                                "navigate" => browser.native_experimental_navigate(id, value["url"].as_str().unwrap_or("about:blank")).await,
                                "back" | "forward" | "reload" | "stop" => browser.native_navigation_action(id, value["type"].as_str().unwrap_or("")).await.map(|_| ()),
                                "resize" => browser.native_experimental_resize(id, value["width"].as_u64().unwrap_or(0).min(u32::MAX as u64) as u32, value["height"].as_u64().unwrap_or(0).min(u32::MAX as u64) as u32, value["scale"].as_f64().unwrap_or(1.0)).await,
                                "find" => browser.native_find(id, value["query"].as_str().unwrap_or(""), value["forward"].as_bool().unwrap_or(true), value["match_case"].as_bool().unwrap_or(false), value["find_next"].as_bool().unwrap_or(false)).await,
                                "stop_find" => browser.native_stop_find(id).await,
                                "answer_permission" => browser.native_answer_permission(value["id"].as_u64().unwrap_or(0), value["allow"].as_bool().unwrap_or(false), value["persist"].as_bool().unwrap_or(false)).await,
                                "answer_dialog" => browser.native_answer_dialog(value["id"].as_u64().unwrap_or(0), value["accept"].as_bool().unwrap_or(false), value["text"].as_str().unwrap_or("").to_owned()).await,
                                "answer_auth" => browser.native_answer_auth(value["id"].as_u64().unwrap_or(0), value["username"].as_str().map(str::to_owned), value["password"].as_str().map(str::to_owned)).await,
                                "mouse_move" | "mouse_button" | "wheel" | "key" | "ime" => browser.native_experimental_input(id, value.clone()).await,
                                _ => continue,
                            };
                            if let Err(error) = result {
                                if socket.send(WsMessage::Text(json!({"type":"error", "message":error.to_string()}).to_string())).await.is_err() { break; }
                            }
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
            _ = ticker.tick() => {
                match browser.native_experimental_poll().await {
                    Ok((tabs, active, events, frame)) => {
                        for event in events.into_iter().filter(|event| matches!(event["type"].as_str(), Some("find_result" | "permission_request" | "dialog" | "auth_request"))) {
                            if socket.send(WsMessage::Text(event.to_string())).await.is_err() { return; }
                        }
                        let tabs: Vec<Value> = tabs.iter().map(|tab| json!({"id":tab.id,"url":tab.url,"title":tab.title,"loading":tab.loading,"canGoBack":tab.can_go_back,"canGoForward":tab.can_go_forward,"refusal":tab.refusal,"loadError":tab.load_error})).collect();
                        let state_message = json!({"type":"state","tabs":tabs,"active":active}).to_string();
                        if state_message != last_state {
                            if socket.send(WsMessage::Text(state_message.clone())).await.is_err() { break; }
                            last_state = state_message;
                        }
                        if let Some(frame) = frame {
                            let mut bytes = Vec::with_capacity(16 + frame.rgba.len());
                            bytes.extend_from_slice(&frame.tab_id.to_le_bytes());
                            bytes.extend_from_slice(&frame.width.to_le_bytes());
                            bytes.extend_from_slice(&frame.height.to_le_bytes());
                            bytes.extend_from_slice(&frame.rgba);
                            if socket.send(WsMessage::Binary(bytes)).await.is_err() { break; }
                        }
                    }
                    Err(error) => {
                        let _ = socket.send(WsMessage::Text(json!({"type":"error","message":error.to_string()}).to_string())).await;
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
async fn native_cookie_count(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Result<Json<Value>, ApiError> {
    let browser = state.engine.browser();
    let id = match query.tab_id.as_deref() {
        Some(id) => id.strip_prefix("native-").and_then(|id| id.parse::<u64>().ok())
            .ok_or_else(|| ApiError::message(StatusCode::BAD_REQUEST, "invalid native tab ID".to_string()))?,
        None => browser.native_experimental_active().await
            .ok_or_else(|| ApiError::message(StatusCode::BAD_REQUEST, "no active native tab".to_string()))?,
    };
    let count = browser.native_site_cookie_count(id).await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({"tabID": format!("native-{id}"), "count": count})))
}

async fn browser_status(State(state): State<AppState>) -> Json<impl serde::Serialize> {
    Json(state.engine.browser().status().await)
}

async fn browser_state(State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let browser = state.engine.browser();
    let status = browser.status().await;
    let tabs = if status.running {
        browser.list_tabs().await.map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?
    } else {
        Vec::new()
    };
    let (vw, vh) = browser.get_viewport();
    #[cfg(windows)]
    let (can_back, can_fwd) = if std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
        browser.native_active_navigation_flags().await.map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?
    } else { browser.get_nav_flags() };
    #[cfg(not(windows))]
    let (can_back, can_fwd) = browser.get_nav_flags();
    #[cfg(windows)]
    let active_tab = if std::env::var_os("ONETHY_NATIVE_BROWSER_ENGINE").is_some() {
        browser.native_experimental_active().await.map(|id| format!("native-{id}"))
    } else { browser.active_tab_id() };
    #[cfg(not(windows))]
    let active_tab = browser.active_tab_id();
    Ok(Json(json!({
        "status": status,
        "tabs": tabs,
        "activeTabId": active_tab,
        "viewport": { "width": vw, "height": vh },
        "dpr": browser.get_dpr(),
        "profiles": browser.list_profiles(),
        "activeProfile": browser.active_profile_id(),
        "zoom": browser.get_zoom(),
        "colorScheme": browser.get_color_scheme(),
        "throttle": browser.get_throttle(),
        "controlMode": browser.get_control_mode(),
        "timeline": browser.get_timeline(),
        "recording": browser.is_recording(),
        "mocksCount": browser.list_mocks().len(),
        "canGoBack": can_back,
        "canGoForward": can_fwd,
        "bookmarks": browser.bookmarks_list(),
        "history": browser.history_list(),
        "handoff": browser.current_handoff(),
        "access": browser.access.snapshot(),
        "mode": browser.access.get_mode(),
        "savedSession": browser.access.load_session(),
        "artifacts": browser.files_list(),
        "comments": browser.recordings.list_comments(),
        "extension": extension_status_json(),
        "mcp": {
            "name": "onethy-browser",
            "status": "connected",
            "tools": 51
        }
    })))
}

async fn browser_ports(State(state): State<AppState>) -> Json<Value> {
    Json(json!({ "ports": state.engine.browser().scan_ports().await }))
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
    Json(req): Json<NavigateApiRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let browser = state.engine.browser();
    let res = if req.fast {
        browser.navigate_fast(&req.url, req.tab_id.as_deref()).await
    } else {
        browser.navigate(&req.url, req.tab_id.as_deref()).await
    };
    let tab = res.map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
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
                .navigate_fast(url, tab_id)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string())
        }
        "back" => browser
            .go_back(tab_id)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string()),
        "forward" => browser
            .go_forward(tab_id)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string()),
        "reload" => browser
            .reload(tab_id)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string()),
        "stop" => browser
            .stop(tab_id)
            .await
            .map_err(|e| e.to_string()),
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
    let mut ticker = tokio::time::interval(Duration::from_millis(250));
    let mut hub_events = state.engine.browser().subscribe_events();
    let mut last_hash: u64 = 0;
    let mut sc_tab: Option<String> = None;
    let mut sc_rx: Option<tokio::sync::mpsc::Receiver<Vec<u8>>> = None;
    let mut input_tx: Option<tokio::sync::mpsc::Sender<Value>> = None;
    let mut sc_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut sc_got_frame = false;
    let mut sc_started_at = tokio::time::Instant::now() - Duration::from_secs(5);

    loop {
        let sc_frame = async {
            if let Some(rx) = sc_rx.as_mut() {
                rx.recv().await
            } else {
                std::future::pending::<Option<Vec<u8>>>().await
            }
        };

        tokio::select! {
            biased;
            msg = socket.recv() => {
                match msg {
                    Some(Ok(WsMessage::Text(text))) => {
                        if let Ok(val) = serde_json::from_str::<Value>(&text) {
                            match val["type"].as_str().unwrap_or("") {
                                "ping" => {
                                    let _ = socket.send(WsMessage::Text(json!({ "type": "pong" }).to_string())).await;
                                }
                                "mouse" | "key" | "text" | "resize" => {
                                    if let Some(ref tx) = input_tx {
                                        let _ = tx.try_send(val);
                                    } else {
                                        let st = state.clone();
                                        tokio::spawn(async move {
                                            let _ = dispatch_input(&st, val).await;
                                        });
                                    }
                                }
                                "select_tab" => {
                                    let _ = dispatch_input(&state, val).await;
                                    sc_tab = None;
                                    last_hash = 0;
                                }
                                _ => {
                                    let st = state.clone();
                                    tokio::spawn(async move {
                                        let _ = dispatch_input(&st, val).await;
                                    });
                                    last_hash = 0;
                                }
                            }
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | None => break,
                    _ => {}
                }
            }
            maybe_bytes = sc_frame => {
                match maybe_bytes {
                    Some(bytes) => {
                        sc_got_frame = true;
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
                    None => {
                        sc_rx = None;
                        input_tx = None;
                        if let Some(handle) = sc_task.take() {
                            handle.abort();
                        }
                    }
                }
            }
            hub_ev = hub_events.recv() => {
                if let Ok(HubEvent::PageState { target_id, event, url, title, loading, dialog }) = hub_ev {
                    let (can_back, can_fwd) = if matches!(event.as_str(), "frameNavigated" | "navigatedWithinDocument" | "Page.loadEventFired") {
                        state.engine.browser().refresh_nav_flags(Some(&target_id)).await
                    } else {
                        state.engine.browser().get_nav_flags()
                    };
                    let msg = json!({
                        "type": "tab_event",
                        "tabId": target_id,
                        "event": event,
                        "url": url,
                        "title": title,
                        "loading": loading,
                        "canGoBack": can_back,
                        "canGoForward": can_fwd,
                        "dialog": dialog,
                    });
                    if socket.send(WsMessage::Text(msg.to_string())).await.is_err() {
                        break;
                    }
                }
            }
            _ = ticker.tick() => {
                let status = state.engine.browser().status().await;
                if !status.running || status.tab_count == 0 {
                    sc_tab = None;
                    sc_rx = None;
                    input_tx = None;
                    if let Some(handle) = sc_task.take() {
                        handle.abort();
                    }
                    continue;
                }
                let active = state.engine.browser().active_tab_id();
                let need_attach = active != sc_tab
                    || (sc_rx.is_none() && sc_started_at.elapsed() > Duration::from_millis(600));
                if need_attach {
                    if let Some(handle) = sc_task.take() {
                        handle.abort();
                    }
                    sc_tab = active.clone();
                    sc_got_frame = false;
                    last_hash = 0;
                    sc_started_at = tokio::time::Instant::now();
                    let (frame_tx, frame_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(2);
                    let (in_tx, in_rx) = tokio::sync::mpsc::channel::<Value>(128);
                    sc_rx = Some(frame_rx);
                    input_tx = Some(in_tx);
                    let browser = state.engine.browser();
                    let tab_copy = active.clone();
                    sc_task = Some(tokio::spawn(async move {
                        let _ = browser
                            .run_interactive_session(tab_copy.as_deref(), 84, frame_tx, in_rx)
                            .await;
                    }));
                }
                if !sc_got_frame && sc_started_at.elapsed() > Duration::from_millis(550) {
                    if let Ok(bytes) = state.engine.browser().screenshot_bytes(active.as_deref(), "jpeg", 82, false).await {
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
            }
        }
    }
    if let Some(handle) = sc_task.take() {
        handle.abort();
    }
}

async fn browser_viewport(
    State(state): State<AppState>,
    Json(req): Json<ViewportRequest>,
) -> Result<impl IntoResponse, ApiError> {
    state
        .engine
        .browser()
        .set_viewport_with_dpr(
            req.width,
            req.height,
            req.mobile.unwrap_or(false),
            req.dpr,
            req.tab_id.as_deref(),
        )
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({
        "width": req.width,
        "height": req.height,
        "dpr": state.engine.browser().get_dpr()
    })))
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

async fn browser_pick_rects(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Json<Value> {
    let rects = state
        .engine
        .browser()
        .pickable_rects(query.tab_id.as_deref())
        .await
        .unwrap_or_default();
    Json(json!({ "elements": rects }))
}

async fn browser_favicon(Query(query): Query<FaviconQuery>) -> Response {
    const FALLBACK_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none" stroke="#8b8b93" stroke-width="1.35"><circle cx="8" cy="8" r="6"/><path d="M2.3 8h11.4M8 2a9.8 9.8 0 0 1 2.4 6A9.8 9.8 0 0 1 8 14a9.8 9.8 0 0 1-2.4-6A9.8 9.8 0 0 1 8 2Z"/></svg>"##;
    let raw = query.url.unwrap_or_default();
    if let Ok(parsed) = url::Url::parse(&raw) {
        if matches!(parsed.scheme(), "http" | "https") {
            let origin = parsed.origin().ascii_serialization();
            if origin != "null" {
                let fav_url = format!("{origin}/favicon.ico");
                if let Ok(client) = reqwest::Client::builder()
                    .timeout(Duration::from_millis(2200))
                    .build()
                {
                    if let Ok(resp) = client.get(&fav_url).send().await {
                        if resp.status().is_success() {
                            let ct = resp
                                .headers()
                                .get(reqwest::header::CONTENT_TYPE)
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("image/x-icon")
                                .to_string();
                            if ct.starts_with("image/") {
                                if let Ok(bytes) = resp.bytes().await {
                                    if !bytes.is_empty() && bytes.len() <= 256 * 1024 {
                                        return (
                                            [
                                                (header::CONTENT_TYPE, ct),
                                                (
                                                    header::CACHE_CONTROL,
                                                    "public, max-age=3600".to_string(),
                                                ),
                                            ],
                                            bytes.to_vec(),
                                        )
                                            .into_response();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml".to_string()),
            (header::CACHE_CONTROL, "public, max-age=600".to_string()),
        ],
        FALLBACK_SVG.to_vec(),
    )
        .into_response()
}

async fn browser_console(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Result<Json<Value>, ApiError> {
    let entries = state
        .engine
        .browser()
        .console_messages(query.tab_id.as_deref(), query.only_errors.unwrap_or(false))
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "entries": entries })))
}

async fn browser_network(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Result<Json<Value>, ApiError> {
    let requests = state
        .engine
        .browser()
        .network_requests(query.tab_id.as_deref(), query.url_contains.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "requests": requests })))
}

async fn browser_storage(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Result<Json<Value>, ApiError> {
    let data = state
        .engine
        .browser()
        .get_storage(query.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(data))
}

async fn browser_storage_kind(
    State(state): State<AppState>,
    AxumPath(kind): AxumPath<String>,
    Query(query): Query<BrowserTabQuery>,
) -> Result<Json<Value>, ApiError> {
    if !matches!(kind.as_str(), "local" | "localStorage" | "session" | "sessionStorage" | "cookies") {
        return Err(ApiError::message(StatusCode::BAD_REQUEST, "invalid storage kind".to_string()));
    }
    let items = state.engine.browser().storage_get_kind(&kind, query.tab_id.as_deref()).await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({"items": items})))
}

async fn browser_storage_clear_kind(
    State(state): State<AppState>,
    AxumPath(kind): AxumPath<String>,
    Query(query): Query<BrowserTabQuery>,
) -> Result<StatusCode, ApiError> {
    if !matches!(kind.as_str(), "local" | "localStorage" | "session" | "sessionStorage" | "cookies") {
        return Err(ApiError::message(StatusCode::BAD_REQUEST, "invalid storage kind".to_string()));
    }
    state.engine.browser().storage_clear_kind(&kind, query.tab_id.as_deref()).await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn browser_storage_clear(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Result<StatusCode, ApiError> {
    state
        .engine
        .browser()
        .clear_site_data(query.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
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

async fn browser_viewport_reset(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> StatusCode {
    let _ = state
        .engine
        .browser()
        .clear_viewport_override(query.tab_id.as_deref())
        .await;
    StatusCode::NO_CONTENT
}

async fn browser_zoom(
    State(state): State<AppState>,
    Json(req): Json<ZoomRequest>,
) -> Result<impl IntoResponse, ApiError> {
    const STEPS: &[f64] = &[
        0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0,
    ];
    let browser = state.engine.browser();
    let current = browser.get_zoom();
    let next = if let Some(z) = req.zoom {
        z
    } else {
        match req.direction.as_deref() {
            Some("in") => STEPS
                .iter()
                .copied()
                .find(|s| *s > current + 0.005)
                .unwrap_or(5.0),
            Some("out") => STEPS
                .iter()
                .rev()
                .copied()
                .find(|s| *s < current - 0.005)
                .unwrap_or(0.25),
            _ => 1.0,
        }
    };
    let applied = browser
        .set_zoom_cdp(next, req.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "zoom": applied })))
}

async fn browser_color_scheme(
    State(state): State<AppState>,
    Json(req): Json<ColorSchemeRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let scheme = state
        .engine
        .browser()
        .set_color_scheme(&req.scheme, req.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "scheme": scheme })))
}

async fn browser_throttle(
    State(state): State<AppState>,
    Json(req): Json<ThrottleRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let preset = state
        .engine
        .browser()
        .set_throttle(&req.preset, req.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "preset": preset })))
}

async fn browser_network_detail(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<BrowserTabQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let detail = state
        .engine
        .browser()
        .network_detail(&id, query.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(detail))
}

async fn browser_network_mocks(State(state): State<AppState>) -> Json<Value> {
    Json(json!({ "mocks": state.engine.browser().list_mocks() }))
}

async fn browser_network_mock(
    State(state): State<AppState>,
    Json(req): Json<NetworkMockRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let mocks = state
        .engine
        .browser()
        .add_mock(
            &req.url_pattern,
            req.status.unwrap_or(200),
            req.content_type.as_deref().unwrap_or("application/json"),
            req.body.as_deref().unwrap_or("{}"),
            req.tab_id.as_deref(),
        )
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "mocks": mocks })))
}

async fn browser_network_mocks_clear(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> StatusCode {
    let _ = state.engine.browser().clear_mocks(query.tab_id.as_deref()).await;
    StatusCode::NO_CONTENT
}

async fn browser_history_clear(State(state): State<AppState>) -> StatusCode {
    state.engine.browser().clear_history();
    StatusCode::NO_CONTENT
}

async fn browser_dialog(
    State(state): State<AppState>,
    Json(req): Json<DialogRequest>,
) -> Result<StatusCode, ApiError> {
    let accept = !req.action.eq_ignore_ascii_case("dismiss");
    state
        .engine
        .browser()
        .handle_dialog(accept, req.prompt_text.as_deref(), req.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn browser_control(
    State(state): State<AppState>,
    Json(req): Json<ControlRequest>,
) -> Json<Value> {
    let mode = state.engine.browser().set_control_mode(&req.mode);
    Json(json!({ "controlMode": mode }))
}

async fn browser_record(
    State(state): State<AppState>,
    Json(req): Json<RecordRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let browser = state.engine.browser();
    match req.action.as_str() {
        "start" => { browser.set_recording(true, req.tab_id.as_deref()).await.map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?; }
        "stop" => { browser.set_recording(false, req.tab_id.as_deref()).await.map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?; }
        "clear" => { browser.clear_recorded_steps(req.tab_id.as_deref()).await.map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?; }
        _ => {}
    }
    let steps = browser
        .recorded_steps(req.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "recording": browser.is_recording(), "steps": steps })))
}

async fn browser_profiles_list(State(state): State<AppState>) -> Json<Value> {
    let browser = state.engine.browser();
    Json(json!({
        "active": browser.active_profile_id(),
        "profiles": browser.list_profiles(),
    }))
}

async fn browser_profiles_action(
    State(state): State<AppState>,
    Json(req): Json<ProfileRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let browser = state.engine.browser();
    match req.action.as_str() {
        "create" => {
            let name = req.name.as_deref().unwrap_or("Perfil");
            let created = browser.create_profile(name);
            let _ = browser.switch_profile(&created.id).await;
        }
        "switch" => {
            let id = req.id.as_deref().unwrap_or("default");
            browser
                .switch_profile(id)
                .await
                .map_err(|e| ApiError::message(StatusCode::BAD_REQUEST, e.to_string()))?;
        }
        "incognito" => {
            browser
                .switch_profile("incognito")
                .await
                .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
        }
        "delete" => {
            if let Some(id) = req.id.as_deref() {
                browser.delete_profile(id);
            }
        }
        _ => {}
    }
    Ok(Json(json!({
        "active": browser.active_profile_id(),
        "profiles": browser.list_profiles(),
    })))
}

async fn browser_overlay(
    State(state): State<AppState>,
    Json(req): Json<OverlayRequest>,
) -> StatusCode {
    let browser = state.engine.browser();
    if req.kind == "hover_point" {
        if let (Some(x), Some(y)) = (req.x, req.y) {
            browser
                .hover_element_overlay(x, y, req.tab_id.as_deref())
                .await;
        }
        return StatusCode::NO_CONTENT;
    }
    browser
        .show_agent_overlay(
            &req.kind,
            req.x,
            req.y,
            req.label.as_deref(),
            req.tab_id.as_deref(),
        )
        .await;
    StatusCode::NO_CONTENT
}

async fn browser_access_get(State(state): State<AppState>) -> Json<Value> {
    Json(state.engine.browser().access.snapshot())
}

async fn browser_access_approve(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let browser = state.engine.browser();
    if let Some(id) = body.get("id").and_then(Value::as_str) {
        let decision = body.get("decision").and_then(Value::as_str).unwrap_or("once");
        let _ = browser.access.resolve_approval(id, decision);
    } else if let Some(origin) = body.get("origin").and_then(Value::as_str) {
        match body.get("action").and_then(Value::as_str).unwrap_or("approve") {
            "revoke" => browser.access.revoke_origin(origin),
            _ => {
                let always = body.get("always").and_then(Value::as_bool).unwrap_or(true);
                browser.access.approve_origin(origin, always);
            }
        }
    }
    Json(browser.access.snapshot())
}

async fn browser_access_permission(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let origin = body.get("origin").and_then(Value::as_str).unwrap_or("");
    let permission = body.get("permission").and_then(Value::as_str).unwrap_or("");
    let grant = body.get("grant").and_then(Value::as_bool).unwrap_or(true);
    let tab_id = body.get("tab_id").and_then(Value::as_str);
    state
        .engine
        .browser()
        .permissions_set(origin, permission, grant, tab_id)
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(state.engine.browser().access.snapshot()))
}

async fn browser_mode_get(State(state): State<AppState>) -> Json<Value> {
    Json(serde_json::to_value(state.engine.browser().access.get_mode()).unwrap_or(Value::Null))
}

async fn browser_mode_set(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let browser = state.engine.browser();
    let prev = browser.access.get_mode();
    let next_mode = body.get("mode").and_then(Value::as_str).unwrap_or(&prev.mode);
    let next_cdp = body
        .get("cdp_url")
        .or_else(|| body.get("cdpUrl"))
        .and_then(Value::as_str)
        .unwrap_or(&prev.cdp_url);
    let next_exe = body
        .get("executable")
        .and_then(Value::as_str)
        .unwrap_or(&prev.executable);
    let saved = browser.access.set_mode_values(next_mode, next_cdp, next_exe);
    if saved.mode != prev.mode || saved.cdp_url != prev.cdp_url || saved.executable != prev.executable {
        browser.close_browser().await;
    }
    Json(serde_json::to_value(saved).unwrap_or(Value::Null))
}

async fn browser_session_get(State(state): State<AppState>) -> Json<Value> {
    Json(serde_json::to_value(state.engine.browser().access.load_session()).unwrap_or(Value::Null))
}

async fn browser_session_restore(State(state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    let browser = state.engine.browser();
    let saved = browser.access.load_session();
    let mut opened = Vec::new();
    for tab in saved.tabs {
        if let Ok(t) = browser.new_tab(Some(&tab.url)).await {
            opened.push(t);
        }
    }
    Ok(Json(json!({ "restored": opened.len(), "tabs": opened })))
}

async fn browser_frames(
    State(state): State<AppState>,
    Query(query): Query<BrowserTabQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let frames = state
        .engine
        .browser()
        .list_frames(query.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "frames": frames })))
}

async fn browser_find_refs(
    State(state): State<AppState>,
    Json(req): Json<FindRequest>,
) -> Result<impl IntoResponse, ApiError> {
    let res = state
        .engine
        .browser()
        .find_refs(&req.query, req.tab_id.as_deref())
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(res))
}

async fn browser_check(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let target = body
        .get("ref")
        .or_else(|| body.get("selector"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let checked = body.get("checked").and_then(Value::as_bool).unwrap_or(true);
    let tab_id = body.get("tab_id").and_then(Value::as_str);
    let status = state
        .engine
        .browser()
        .check_element(target, checked, tab_id)
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "status": status })))
}

async fn browser_scroll(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let dx = body.get("deltaX").and_then(Value::as_f64).unwrap_or(0.0);
    let dy = body.get("deltaY").and_then(Value::as_f64).unwrap_or(0.0);
    let tab_id = body.get("tab_id").and_then(Value::as_str);
    let dir = if dy < 0.0 { "up" } else { "down" };
    let amt = dy.abs().max(dx.abs()) as i32;
    let _ = state.engine.browser().scroll(dir, amt, tab_id).await;
    if dx.abs() > 0.1 {
        let _ = state
            .engine
            .browser()
            .evaluate(&format!("window.scrollBy({dx}, 0); true"), tab_id)
            .await;
    }
    Ok(Json(json!({ "ok": true })))
}

async fn browser_files_list(State(state): State<AppState>) -> Json<Value> {
    Json(json!({ "files": state.engine.browser().files_list() }))
}

async fn browser_files_get(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Result<impl IntoResponse, ApiError> {
    let item = state
        .engine
        .browser()
        .files_get(&id)
        .map_err(|e| ApiError::message(StatusCode::NOT_FOUND, e.to_string()))?;
    Ok(Json(item))
}

async fn browser_files_drop(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let target = body
        .get("ref")
        .or_else(|| body.get("selector"))
        .and_then(Value::as_str)
        .unwrap_or("body");
    let paths: Vec<String> = body
        .get("paths")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let tab_id = body.get("tab_id").and_then(Value::as_str);
    let res = state
        .engine
        .browser()
        .files_drop(target, &paths, tab_id)
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(res))
}

async fn browser_storage_set(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let kind = body.get("kind").and_then(Value::as_str).unwrap_or("localStorage");
    let name = body.get("name").and_then(Value::as_str).unwrap_or("");
    let value = body.get("value").and_then(Value::as_str).unwrap_or("");
    let domain = body.get("domain").and_then(Value::as_str);
    let path = body.get("path").and_then(Value::as_str);
    let tab_id = body.get("tab_id").and_then(Value::as_str);
    state
        .engine
        .browser()
        .storage_set(kind, name, value, domain, path, tab_id)
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "ok": true })))
}

async fn browser_network_unmock(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let mock_id = body.get("mockID").or_else(|| body.get("id")).and_then(Value::as_str);
    let tab_id = body.get("tab_id").and_then(Value::as_str);
    let cleared = state
        .engine
        .browser()
        .remove_mock(mock_id, tab_id)
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "cleared": cleared, "mocks": state.engine.browser().list_mocks() })))
}

async fn browser_permissions_set(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let origin = body.get("origin").and_then(Value::as_str).unwrap_or("");
    let permission = body.get("permission").and_then(Value::as_str).unwrap_or("");
    let grant = body.get("grant").and_then(Value::as_bool).unwrap_or(true);
    let tab_id = body.get("tab_id").and_then(Value::as_str);
    state
        .engine
        .browser()
        .permissions_set(origin, permission, grant, tab_id)
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "ok": true })))
}

async fn browser_trace_start(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let duration = body.get("durationMs").and_then(Value::as_u64);
    let tab_id = body.get("tab_id").and_then(Value::as_str);
    let res = state
        .engine
        .browser()
        .trace_start(duration, tab_id)
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(res))
}

async fn browser_trace_stop(State(state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    let res = state
        .engine
        .browser()
        .trace_stop()
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(res))
}

async fn browser_trace_analyze(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let file_id = body.get("fileID").or_else(|| body.get("file_id")).and_then(Value::as_str).unwrap_or("");
    let limit = body.get("limit").and_then(Value::as_u64).unwrap_or(30) as usize;
    let res = state
        .engine
        .browser()
        .trace_analyze(file_id, limit)
        .map_err(|e| ApiError::message(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(res))
}

async fn browser_cpu_start(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let tab_id = body.get("tab_id").and_then(Value::as_str);
    let res = state
        .engine
        .browser()
        .cpu_start(tab_id)
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(res))
}

async fn browser_cpu_stop(State(state): State<AppState>) -> Result<impl IntoResponse, ApiError> {
    let res = state
        .engine
        .browser()
        .cpu_stop()
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(res))
}

async fn browser_cpu_analyze(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let file_id = body.get("fileID").or_else(|| body.get("file_id")).and_then(Value::as_str).unwrap_or("");
    let limit = body.get("limit").and_then(Value::as_u64).unwrap_or(30) as usize;
    let res = state
        .engine
        .browser()
        .cpu_analyze(file_id, limit)
        .map_err(|e| ApiError::message(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(res))
}

async fn browser_heap_snapshot(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let tab_id = body.get("tab_id").and_then(Value::as_str);
    let art = state
        .engine
        .browser()
        .heap_snapshot(tab_id)
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(json!({ "file": art })))
}

async fn browser_heap_summary(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let file_id = body.get("fileID").or_else(|| body.get("file_id")).and_then(Value::as_str).unwrap_or("");
    let limit = body.get("limit").and_then(Value::as_u64).unwrap_or(30) as usize;
    let res = state
        .engine
        .browser()
        .heap_summary(file_id, limit)
        .map_err(|e| ApiError::message(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(res))
}

async fn browser_heap_query(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let file_id = body.get("fileID").or_else(|| body.get("file_id")).and_then(Value::as_str).unwrap_or("");
    let name = body.get("name").and_then(Value::as_str).unwrap_or("");
    let limit = body.get("limit").and_then(Value::as_u64).unwrap_or(30) as usize;
    let res = state
        .engine
        .browser()
        .heap_query(file_id, name, limit)
        .map_err(|e| ApiError::message(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(res))
}

async fn browser_heap_object(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let file_id = body.get("fileID").or_else(|| body.get("file_id")).and_then(Value::as_str).unwrap_or("");
    let id = body.get("id").and_then(Value::as_u64).unwrap_or(0);
    let limit = body.get("limit").and_then(Value::as_u64).unwrap_or(30) as usize;
    let res = state
        .engine
        .browser()
        .heap_object(file_id, id, limit)
        .map_err(|e| ApiError::message(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(res))
}

async fn browser_heap_compare(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let before = body.get("before").and_then(Value::as_str).unwrap_or("");
    let after = body.get("after").and_then(Value::as_str).unwrap_or("");
    let limit = body.get("limit").and_then(Value::as_u64).unwrap_or(30) as usize;
    let res = state
        .engine
        .browser()
        .heap_compare(before, after, limit)
        .map_err(|e| ApiError::message(StatusCode::BAD_REQUEST, e.to_string()))?;
    Ok(Json(res))
}

async fn browser_audit(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<impl IntoResponse, ApiError> {
    let tab_id = body.get("tab_id").and_then(Value::as_str);
    let res = state
        .engine
        .browser()
        .audit_page(tab_id)
        .await
        .map_err(|e| ApiError::message(StatusCode::BAD_GATEWAY, e.to_string()))?;
    Ok(Json(res))
}

async fn browser_comments_list(State(state): State<AppState>) -> Json<Value> {
    Json(json!({ "comments": state.engine.browser().recordings.list_comments() }))
}

async fn browser_comments_add(
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let url = body.get("url").and_then(Value::as_str).unwrap_or("");
    let selector = body.get("selector").and_then(Value::as_str).unwrap_or("");
    let target_ref = body.get("ref").and_then(Value::as_str).unwrap_or("");
    let note = body.get("note").and_then(Value::as_str).unwrap_or("");
    let item = state
        .engine
        .browser()
        .recordings
        .add_comment(url, selector, target_ref, note);
    Json(serde_json::to_value(item).unwrap_or(Value::Null))
}

struct ExtensionBridge {
    tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    browser_name: String,
    tabs: Vec<Value>,
    pending: std::collections::HashMap<String, tokio::sync::oneshot::Sender<Value>>,
}

fn extension_bridge() -> &'static tokio::sync::Mutex<ExtensionBridge> {
    static BRIDGE: std::sync::OnceLock<tokio::sync::Mutex<ExtensionBridge>> =
        std::sync::OnceLock::new();
    BRIDGE.get_or_init(|| {
        tokio::sync::Mutex::new(ExtensionBridge {
            tx: None,
            browser_name: String::new(),
            tabs: Vec::new(),
            pending: std::collections::HashMap::new(),
        })
    })
}

fn extension_status_json() -> Value {
    extension_bridge()
        .try_lock()
        .map(|g| {
            json!({
                "connected": g.tx.is_some(),
                "browser": g.browser_name,
                "tabs": g.tabs,
            })
        })
        .unwrap_or_else(|_| json!({ "connected": false, "browser": "", "tabs": [] }))
}

async fn browser_extension_status() -> Json<Value> {
    let g = extension_bridge().lock().await;
    Json(json!({
        "connected": g.tx.is_some(),
        "browser": g.browser_name,
        "tabs": g.tabs,
    }))
}

async fn browser_extension_ws(ws: WebSocketUpgrade) -> impl IntoResponse {
    ws.on_upgrade(handle_extension_ws)
}

async fn handle_extension_ws(socket: WebSocket) {
    use futures_util::{SinkExt, StreamExt};
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    {
        let mut g = extension_bridge().lock().await;
        g.tx = Some(tx);
        g.browser_name = "OnethyCode Browse".to_string();
    }
    let send_task = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if sink.send(WsMessage::Text(msg)).await.is_err() {
                break;
            }
        }
    });
    while let Some(Ok(frame)) = stream.next().await {
        if let WsMessage::Text(text) = frame {
            let Ok(val) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            match val.get("type").and_then(Value::as_str) {
                Some("hello") => {
                    let mut g = extension_bridge().lock().await;
                    if let Some(b) = val.get("browser").and_then(Value::as_str) {
                        g.browser_name = b.to_string();
                    }
                }
                Some("tabs") => {
                    let mut g = extension_bridge().lock().await;
                    g.tabs = val.get("tabs").and_then(Value::as_array).cloned().unwrap_or_default();
                }
                Some("result") => {
                    if let Some(id) = val.get("id").and_then(Value::as_str) {
                        let tx = extension_bridge().lock().await.pending.remove(id);
                        if let Some(ch) = tx {
                            let _ = ch.send(val.get("result").cloned().unwrap_or(Value::Null));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    send_task.abort();
    let mut g = extension_bridge().lock().await;
    g.tx = None;
    g.tabs.clear();
    g.pending.clear();
}

async fn browser_extension_command(Json(body): Json<Value>) -> Result<impl IntoResponse, ApiError> {
    let id = format!("ext_{}", uuid::Uuid::new_v4().simple());
    let (resp_tx, resp_rx) = tokio::sync::oneshot::channel::<Value>();
    {
        let mut g = extension_bridge().lock().await;
        let Some(tx) = g.tx.clone() else {
            return Err(ApiError::message(
                StatusCode::SERVICE_UNAVAILABLE,
                "Extensão OnethyCode Browse não está conectada.",
            ));
        };
        g.pending.insert(id.clone(), resp_tx);
        let payload = json!({
            "type": "command",
            "id": id,
            "action": body.get("action").and_then(Value::as_str).unwrap_or("tabs.list"),
            "params": body.get("params").cloned().unwrap_or_else(|| json!({})),
        });
        if tx.send(payload.to_string()).is_err() {
            g.pending.remove(&id);
            return Err(ApiError::message(
                StatusCode::BAD_GATEWAY,
                "Falha ao enviar comando para a extensão.",
            ));
        }
    }
    let result = tokio::time::timeout(Duration::from_secs(15), resp_rx)
        .await
        .map_err(|_| ApiError::message(StatusCode::GATEWAY_TIMEOUT, "Extensão demorou para responder."))?
        .map_err(|_| ApiError::message(StatusCode::BAD_GATEWAY, "Conexão com a extensão foi encerrada."))?;
    Ok(Json(json!({ "ok": true, "result": result })))
}
