use crate::{ApiError, AppState};
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use onethy_browser::{
    encode_binary_frame, BrowserError, BrowserEvent, BrowserSession, ControlMode, InputEvent,
    NavigationAction, NavigationActor, PickedElement, ViewportConfig,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

const BROWSER_UI_HTML: &str = include_str!("browser_ui.html");
const MAX_INFLIGHT_FRAMES: u32 = 3;

pub fn browser_router() -> Router<AppState> {
    Router::new()
        .route("/api/browser/ui", get(serve_browser_ui))
        .route("/api/browser/ws", get(browser_ws))
        .route("/api/browser/status", get(get_status))
        .route("/api/browser/install", post(install_engine))
        .route("/api/browser/tabs", get(list_tabs).post(open_tab))
        .route("/api/browser/tabs/:id", delete(close_tab))
        .route("/api/browser/tabs/:id/console", get(get_console).delete(clear_console))
        .route("/api/browser/tabs/:id/network", get(get_network).delete(clear_network))
        .route("/api/browser/tabs/:id/network/:req_id", get(get_network_body))
        .route("/api/browser/tabs/:id/cookies", get(get_cookies))
        .route("/api/browser/tabs/:id/storage", get(get_storage))
        .route("/api/browser/tabs/:id/clear-site", post(clear_site))
        .route("/api/browser/profiles", get(list_profiles).post(create_profile))
        .route("/api/browser/profiles/:id", delete(delete_profile))
        .route("/api/browser/incognito", post(open_incognito))
        .route("/api/browser/bookmarks", get(list_bookmarks).post(add_bookmark).delete(remove_bookmark))
        .route("/api/browser/history", get(query_history).delete(clear_history))
        .route("/api/browser/ports", get(scan_ports))
        .route("/api/browser/permission/:id", post(answer_permission))
        .route("/api/browser/dialog/:id", post(answer_dialog))
        .route("/api/browser/auth/:id", post(answer_auth))
        .route("/api/browser/handoff/:id", post(resolve_handoff))
        .route("/api/browser/comment", post(post_element_comment))
}

fn map_browser_err(err: BrowserError) -> ApiError {
    match err {
        BrowserError::SecurityDenied(msg) => ApiError::message(StatusCode::FORBIDDEN, msg),
        BrowserError::InvalidInput(msg) => ApiError::message(StatusCode::BAD_REQUEST, msg),
        BrowserError::TabNotFound(id) => {
            ApiError::message(StatusCode::NOT_FOUND, format!("Tab {id} not found"))
        }
        BrowserError::ProfileNotFound(id) => {
            ApiError::message(StatusCode::NOT_FOUND, format!("Profile `{id}` not found"))
        }
        BrowserError::SessionNotFound(id) => {
            ApiError::message(StatusCode::NOT_FOUND, format!("Session `{id}` not found"))
        }
        BrowserError::NotInstalled(msg) => ApiError::message(StatusCode::SERVICE_UNAVAILABLE, msg),
        BrowserError::ControlDenied(msg) => ApiError::message(StatusCode::CONFLICT, msg),
        BrowserError::Timeout(msg) => ApiError::message(StatusCode::GATEWAY_TIMEOUT, msg),
        other => ApiError::message(StatusCode::BAD_GATEWAY, other.to_string()),
    }
}

fn authenticate_request(
    state: &AppState,
    headers: &HeaderMap,
    query_token: Option<&str>,
) -> Result<BrowserSession, ApiError> {
    let header_token = headers
        .get("x-onethy-browser-token")
        .and_then(|v| v.to_str().ok())
        .or_else(|| {
            headers
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|raw| raw.strip_prefix("Bearer "))
        });
    let token = header_token.or(query_token).ok_or_else(|| {
        ApiError::message(
            StatusCode::UNAUTHORIZED,
            "Missing browser gateway session token",
        )
    })?;
    state
        .engine
        .browser()
        .authenticate_session(token)
        .map_err(|_| ApiError::message(StatusCode::UNAUTHORIZED, "Invalid browser session token"))
}

#[derive(Deserialize)]
struct AuthQuery {
    token: Option<String>,
}

async fn serve_browser_ui(State(state): State<AppState>) -> Html<String> {
    let token = state.engine.browser().sessions().primary_token().to_string();
    let injected = format!(
        "<script>window.__ONETHY_BROWSER_TOKEN__ = {};</script></head>",
        serde_json::to_string(&token).unwrap_or_else(|_| "\"\"".to_string())
    );
    Html(BROWSER_UI_HTML.replacen("</head>", &injected, 1))
}

async fn browser_ws(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AuthQuery>,
    ws: Option<WebSocketUpgrade>,
) -> Result<Response, ApiError> {
    let session = authenticate_request(&state, &headers, query.token.as_deref())?;
    let ws = ws.ok_or_else(|| {
        ApiError::message(
            StatusCode::UPGRADE_REQUIRED,
            "WebSocket upgrade required on /api/browser/ws",
        )
    })?;
    let engine = Arc::clone(&state.engine);
    Ok(ws.on_upgrade(move |socket| handle_browser_ws(socket, engine, session)))
}

async fn handle_browser_ws(
    socket: WebSocket,
    engine: Arc<onethy_core::OnethyEngine>,
    session: BrowserSession,
) {
    let rt = engine.browser();
    let (mut ws_tx, mut ws_rx) = socket.split();

    // Send initial full state snapshot on connect (does NOT launch CEF lazily until a tab opens!)
    let init_payload = json!({
        "type": "state",
        "status": rt.status(),
        "tabs": rt.list_tabs(),
        "active_tab_id": rt.active_tab_id(),
        "profiles": rt.list_profiles(),
        "bookmarks": rt.list_bookmarks(),
        "handoffs": rt.list_pending_handoffs().await,
    });
    if ws_tx
        .send(WsMessage::Text(init_payload.to_string()))
        .await
        .is_err()
    {
        return;
    }

    let mut event_rx = rt.subscribe_events();
    let mut frame_rx = rt.subscribe_frames();
    let mut last_sent_seq: u64 = 0;
    let mut last_tab_sent: Option<u64> = None;
    let mut inflight_frames: u32 = 0;
    let mut tick = tokio::time::interval(Duration::from_millis(16));

    loop {
        tokio::select! {
            // 1. Incoming WebSocket commands from Browser UI
            incoming = ws_rx.next() => {
                match incoming {
                    Some(Ok(WsMessage::Text(text))) => {
                        let Ok(cmd) = serde_json::from_str::<Value>(&text) else {
                            continue;
                        };
                        let kind = cmd["type"].as_str().unwrap_or("");
                        if kind == "frame_ack" {
                            inflight_frames = inflight_frames.saturating_sub(1);
                            // Push any pending newer frame IMMEDIATELY instead of waiting for tick!
                            if inflight_frames < MAX_INFLIGHT_FRAMES {
                                if let Some(active_id) = rt.active_tab_id() {
                                    if last_tab_sent != Some(active_id) {
                                        last_sent_seq = 0;
                                        last_tab_sent = Some(active_id);
                                    }
                                    if let Ok(Some(frame)) = rt.latest_frame(active_id).await {
                                        if frame.sequence > last_sent_seq {
                                            last_sent_seq = frame.sequence;
                                            inflight_frames = inflight_frames.saturating_add(1);
                                            if ws_tx.send(WsMessage::Binary(encode_binary_frame(&frame))).await.is_err() {
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                            continue;
                        }
                        if let Err(err) = handle_ws_command(&rt, &session, &cmd).await {
                            let _ = ws_tx.send(WsMessage::Text(json!({
                                "type": "error",
                                "message": err.to_string(),
                            }).to_string())).await;
                        } else if matches!(kind, "open" | "close" | "select" | "navigate" | "control" | "viewport" | "zoom" | "incognito") {
                            if kind == "select" || kind == "open" || kind == "close" {
                                last_sent_seq = 0;
                                inflight_frames = 0;
                            }
                            let snap = json!({
                                "type": "state",
                                "status": rt.status(),
                                "tabs": rt.list_tabs(),
                                "active_tab_id": rt.active_tab_id(),
                                "profiles": rt.list_profiles(),
                                "handoffs": rt.list_pending_handoffs().await,
                            });
                            if ws_tx.send(WsMessage::Text(snap.to_string())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Some(Ok(WsMessage::Ping(p))) => {
                        let _ = ws_tx.send(WsMessage::Pong(p)).await;
                    }
                    Some(Ok(WsMessage::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }

            // 2. Runtime events pushed to UI
            ev = event_rx.recv() => {
                match ev {
                    Ok(event) => {
                        let should_push_state = matches!(
                            event,
                            BrowserEvent::StateChanged { .. }
                                | BrowserEvent::TabUpdated { .. }
                                | BrowserEvent::TabClosed { .. }
                                | BrowserEvent::HandoffRequested { .. }
                                | BrowserEvent::HandoffResolved { .. }
                        );
                        if let Ok(json_str) = serde_json::to_string(&event) {
                            if ws_tx.send(WsMessage::Text(json_str)).await.is_err() {
                                break;
                            }
                        }
                        if should_push_state {
                            let snap = json!({
                                "type": "state",
                                "status": rt.status(),
                                "tabs": rt.list_tabs(),
                                "active_tab_id": rt.active_tab_id(),
                                "profiles": rt.list_profiles(),
                                "handoffs": rt.list_pending_handoffs().await,
                            });
                            if ws_tx.send(WsMessage::Text(snap.to_string())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => break,
                }
            }

            // 3. New CEF frames signaled -> binary WS push with backpressure
            frame_sig = frame_rx.recv() => {
                if let Ok(sig_tab_id) = frame_sig {
                    if let Some(active_id) = rt.active_tab_id() {
                        if sig_tab_id == active_id && inflight_frames < MAX_INFLIGHT_FRAMES {
                            if last_tab_sent != Some(active_id) {
                                last_sent_seq = 0;
                                last_tab_sent = Some(active_id);
                            }
                            if let Ok(Some(frame)) = rt.latest_frame(active_id).await {
                                if frame.sequence > last_sent_seq {
                                    last_sent_seq = frame.sequence;
                                    inflight_frames = inflight_frames.saturating_add(1);
                                    let wire = encode_binary_frame(&frame);
                                    if ws_tx.send(WsMessage::Binary(wire)).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // 4. Periodic fallback frame check (recovers if an ACK freed credit while idle)
            _ = tick.tick() => {
                if inflight_frames < MAX_INFLIGHT_FRAMES {
                    if let Some(active_id) = rt.active_tab_id() {
                        if last_tab_sent != Some(active_id) {
                            last_sent_seq = 0;
                            last_tab_sent = Some(active_id);
                        }
                        if let Ok(Some(frame)) = rt.latest_frame(active_id).await {
                            if frame.sequence > last_sent_seq {
                                last_sent_seq = frame.sequence;
                                inflight_frames = inflight_frames.saturating_add(1);
                                let wire = encode_binary_frame(&frame);
                                if ws_tx.send(WsMessage::Binary(wire)).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

async fn handle_ws_command(
    rt: &Arc<onethy_browser::BrowserRuntime>,
    session: &BrowserSession,
    cmd: &Value,
) -> Result<(), BrowserError> {
    let kind = cmd["type"].as_str().unwrap_or("");
    let tab_id = cmd["tab_id"].as_u64();

    match kind {
        "open" => {
            let url = cmd["url"].as_str().unwrap_or("about:blank");
            let profile = cmd["profile"].as_str().unwrap_or("default");
            let incognito = cmd["incognito"].as_bool().unwrap_or(false);
            if !incognito {
                rt.sessions().authorize_profile(session, profile)?;
            }
            let w = cmd["width"].as_u64().unwrap_or(1280) as u32;
            let h = cmd["height"].as_u64().unwrap_or(800) as u32;
            rt.open_tab(
                url,
                Some(profile),
                incognito,
                w,
                h,
                NavigationActor::User,
                Some(&session.id),
            )
            .await?;
        }
        "incognito" => {
            let url = cmd["url"].as_str().unwrap_or("about:blank");
            let w = cmd["width"].as_u64().unwrap_or(1280) as u32;
            let h = cmd["height"].as_u64().unwrap_or(800) as u32;
            rt.open_tab(
                url,
                None,
                true,
                w,
                h,
                NavigationActor::User,
                Some(&session.id),
            )
            .await?;
        }
        "close" => {
            let id = rt.resolve_tab_id(tab_id)?;
            rt.close_tab(id).await?;
        }
        "select" => {
            let id = rt.resolve_tab_id(tab_id)?;
            rt.select_tab(id).await?;
        }
        "navigate" => {
            let id = rt.resolve_tab_id(tab_id)?;
            let url = cmd["url"].as_str().unwrap_or("about:blank");
            rt.navigate(id, url, NavigationActor::User).await?;
        }
        "back" => {
            let id = rt.resolve_tab_id(tab_id)?;
            rt.navigation_action(id, NavigationAction::Back, NavigationActor::User)
                .await?;
        }
        "forward" => {
            let id = rt.resolve_tab_id(tab_id)?;
            rt.navigation_action(id, NavigationAction::Forward, NavigationActor::User)
                .await?;
        }
        "reload" => {
            let id = rt.resolve_tab_id(tab_id)?;
            let ignore = cmd["ignore_cache"].as_bool().unwrap_or(false);
            let act = if ignore {
                NavigationAction::ReloadIgnoreCache
            } else {
                NavigationAction::Reload
            };
            rt.navigation_action(id, act, NavigationActor::User).await?;
        }
        "stop" => {
            let id = rt.resolve_tab_id(tab_id)?;
            rt.navigation_action(id, NavigationAction::Stop, NavigationActor::User)
                .await?;
        }
        "resize" => {
            let id = rt.resolve_tab_id(tab_id)?;
            let w = cmd["width"].as_u64().unwrap_or(1280) as u32;
            let h = cmd["height"].as_u64().unwrap_or(800) as u32;
            let scale = cmd["scale"].as_f64().unwrap_or(1.0);
            rt.resize(id, w, h, scale).await?;
        }
        "viewport" => {
            let id = rt.resolve_tab_id(tab_id)?;
            let cfg = ViewportConfig {
                preset: cmd["preset"].as_str().unwrap_or("desktop").to_string(),
                width: cmd["width"].as_u64().unwrap_or(1280) as u32,
                height: cmd["height"].as_u64().unwrap_or(800) as u32,
                scale: cmd["scale"].as_f64().unwrap_or(1.0),
                mobile: cmd["mobile"].as_bool().unwrap_or(false),
            };
            rt.set_viewport(id, cfg).await?;
        }
        "zoom" => {
            let id = rt.resolve_tab_id(tab_id)?;
            let factor = cmd["factor"].as_f64().unwrap_or(1.0);
            rt.set_zoom(id, factor).await?;
        }
        "find" => {
            let id = rt.resolve_tab_id(tab_id)?;
            let query = cmd["query"].as_str().unwrap_or("");
            let forward = cmd["forward"].as_bool().unwrap_or(true);
            let match_case = cmd["match_case"].as_bool().unwrap_or(false);
            let find_next = cmd["find_next"].as_bool().unwrap_or(false);
            rt.find(id, query, forward, match_case, find_next).await?;
        }
        "stop_find" => {
            let id = rt.resolve_tab_id(tab_id)?;
            rt.stop_find(id).await?;
        }
        "control" => {
            let id = rt.resolve_tab_id(tab_id)?;
            let mode = match cmd["mode"].as_str().unwrap_or("idle") {
                "agent" => ControlMode::Agent,
                "paused" => ControlMode::Paused,
                "handoff" => ControlMode::Handoff,
                "readonly" => ControlMode::Readonly,
                _ => ControlMode::Idle,
            };
            rt.set_control_mode(id, mode)?;
        }
        "inspect" => {
            let id = rt.resolve_tab_id(tab_id)?;
            let enabled = cmd["enabled"].as_bool().unwrap_or(false);
            rt.set_inspect_mode(id, enabled).await?;
        }
        "pick_at" => {
            let id = rt.resolve_tab_id(tab_id)?;
            let x = cmd["x"].as_f64().unwrap_or(0.0);
            let y = cmd["y"].as_f64().unwrap_or(0.0);
            let _ = rt.pick_element_at(id, x, y).await?;
        }
        "mouse_move" => {
            let id = rt.resolve_tab_id(tab_id)?;
            rt.send_input(
                id,
                InputEvent::MouseMove {
                    x: cmd["x"].as_f64().unwrap_or(0.0),
                    y: cmd["y"].as_f64().unwrap_or(0.0),
                    mods: cmd["mods"].as_u64().unwrap_or(0) as u32,
                    leave: cmd["leave"].as_bool().unwrap_or(false),
                },
            )
            .await?;
        }
        "mouse_button" => {
            let id = rt.resolve_tab_id(tab_id)?;
            rt.send_input(
                id,
                InputEvent::MouseButton {
                    x: cmd["x"].as_f64().unwrap_or(0.0),
                    y: cmd["y"].as_f64().unwrap_or(0.0),
                    button: cmd["button"].as_str().unwrap_or("primary").to_string(),
                    clicks: cmd["clicks"].as_u64().unwrap_or(1) as u32,
                    mods: cmd["mods"].as_u64().unwrap_or(0) as u32,
                    up: cmd["up"].as_bool().unwrap_or(false),
                },
            )
            .await?;
        }
        "wheel" => {
            let id = rt.resolve_tab_id(tab_id)?;
            rt.send_input(
                id,
                InputEvent::Wheel {
                    x: cmd["x"].as_f64().unwrap_or(0.0),
                    y: cmd["y"].as_f64().unwrap_or(0.0),
                    dx: cmd["dx"].as_f64().unwrap_or(0.0),
                    dy: cmd["dy"].as_f64().unwrap_or(0.0),
                    mods: cmd["mods"].as_u64().unwrap_or(0) as u32,
                },
            )
            .await?;
        }
        "key" => {
            let id = rt.resolve_tab_id(tab_id)?;
            rt.send_input(
                id,
                InputEvent::Key {
                    down: cmd["down"].as_bool().unwrap_or(true),
                    text: cmd["text"].as_str().map(ToString::to_string),
                    named: cmd["named"].as_str().map(ToString::to_string),
                    mods: cmd["mods"].as_u64().unwrap_or(0) as u32,
                },
            )
            .await?;
        }
        "ime" => {
            let id = rt.resolve_tab_id(tab_id)?;
            rt.send_input(
                id,
                InputEvent::Ime {
                    commit: cmd["commit"].as_str().map(ToString::to_string),
                    preedit: cmd["preedit"].as_str().map(ToString::to_string),
                },
            )
            .await?;
        }
        "viewport_bounds" => {
            let x = cmd["x"].as_f64().unwrap_or(0.0);
            let y = cmd["y"].as_f64().unwrap_or(0.0);
            let w = cmd["width"].as_f64().unwrap_or(0.0);
            let h = cmd["height"].as_f64().unwrap_or(0.0);
            let visible = cmd["visible"].as_bool().unwrap_or(false);
            rt.set_native_viewport(x, y, w, h, visible).await?;
        }
        "open_devtools" => {
            rt.open_native_devtools().await?;
        }
        _ => {}
    }
    Ok(())
}

// ────────────────────────── REST Admin Endpoints ──────────────────────────

async fn get_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AuthQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    Ok(Json(json!(state.engine.browser().status())))
}

#[derive(Deserialize)]
struct InstallBody {
    manifest_url: Option<String>,
}

async fn install_engine(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AuthQuery>,
    Json(body): Json<InstallBody>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    let exe = state
        .engine
        .browser()
        .provisioner()
        .install_from_manifest(body.manifest_url.as_deref())
        .await
        .map_err(map_browser_err)?;
    Ok(Json(json!({
        "installed": true,
        "executable": exe.to_string_lossy(),
        "status": state.engine.browser().status(),
    })))
}

async fn list_tabs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AuthQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    let rt = state.engine.browser();
    Ok(Json(json!({
        "active_tab_id": rt.active_tab_id(),
        "tabs": rt.list_tabs(),
        "restorable": rt.restorable_tabs(),
    })))
}

#[derive(Deserialize)]
struct OpenTabBody {
    url: Option<String>,
    profile: Option<String>,
    incognito: Option<bool>,
    width: Option<u32>,
    height: Option<u32>,
}

async fn open_tab(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AuthQuery>,
    Json(body): Json<OpenTabBody>,
) -> Result<Json<Value>, ApiError> {
    let ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    let rt = state.engine.browser();
    let profile = body.profile.as_deref().unwrap_or("default");
    let incognito = body.incognito.unwrap_or(false);
    if !incognito {
        rt.sessions()
            .authorize_profile(&ses, profile)
            .map_err(map_browser_err)?;
    }
    let tab = rt
        .open_tab(
            body.url.as_deref().unwrap_or("about:blank"),
            Some(profile),
            incognito,
            body.width.unwrap_or(1280),
            body.height.unwrap_or(800),
            NavigationActor::User,
            Some(&ses.id),
        )
        .await
        .map_err(map_browser_err)?;
    Ok(Json(json!({ "tab": tab })))
}

async fn close_tab(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AuthQuery>,
    Path(id): Path<u64>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    let next = state
        .engine
        .browser()
        .close_tab(id)
        .await
        .map_err(map_browser_err)?;
    Ok(Json(json!({ "closed": id, "active_tab_id": next })))
}

async fn open_incognito(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AuthQuery>,
    Json(body): Json<OpenTabBody>,
) -> Result<Json<Value>, ApiError> {
    let ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    let tab = state
        .engine
        .browser()
        .open_tab(
            body.url.as_deref().unwrap_or("about:blank"),
            None,
            true,
            body.width.unwrap_or(1280),
            body.height.unwrap_or(800),
            NavigationActor::User,
            Some(&ses.id),
        )
        .await
        .map_err(map_browser_err)?;
    Ok(Json(json!({ "tab": tab })))
}

async fn list_profiles(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AuthQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    Ok(Json(json!({ "profiles": state.engine.browser().list_profiles() })))
}

#[derive(Deserialize)]
struct CreateProfileBody {
    name: String,
}

async fn create_profile(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AuthQuery>,
    Json(body): Json<CreateProfileBody>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    let profile = state
        .engine
        .browser()
        .create_profile(&body.name)
        .map_err(map_browser_err)?;
    Ok(Json(json!({ "profile": profile })))
}

async fn delete_profile(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AuthQuery>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    let deleted = state
        .engine
        .browser()
        .delete_profile(&id)
        .await
        .map_err(map_browser_err)?;
    Ok(Json(json!({ "deleted": deleted })))
}

async fn list_bookmarks(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AuthQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    Ok(Json(json!({ "bookmarks": state.engine.browser().list_bookmarks() })))
}

#[derive(Deserialize)]
struct BookmarkBody {
    url: String,
    title: Option<String>,
}

async fn add_bookmark(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AuthQuery>,
    Json(body): Json<BookmarkBody>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    let bm = state
        .engine
        .browser()
        .add_bookmark(&body.url, body.title.as_deref().unwrap_or(""));
    Ok(Json(json!({ "bookmark": bm })))
}

#[derive(Deserialize)]
struct RemoveBookmarkQuery {
    token: Option<String>,
    id: String,
}

async fn remove_bookmark(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<RemoveBookmarkQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    let removed = state.engine.browser().remove_bookmark(&q.id);
    Ok(Json(json!({ "removed": removed })))
}

#[derive(Deserialize)]
struct HistoryQuery {
    token: Option<String>,
    q: Option<String>,
    limit: Option<usize>,
}

async fn query_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HistoryQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, query.token.as_deref())?;
    let entries = state
        .engine
        .browser()
        .query_history(query.q.as_deref(), query.limit.unwrap_or(50));
    Ok(Json(json!({ "history": entries })))
}

async fn clear_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AuthQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    state.engine.browser().clear_history();
    Ok(Json(json!({ "cleared": true })))
}

async fn scan_ports(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AuthQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    let rt = state.engine.browser();
    let ports = tokio::task::spawn_blocking(move || rt.scan_local_ports())
        .await
        .unwrap_or_default();
    Ok(Json(json!({ "ports": ports })))
}

#[derive(Deserialize)]
struct ConsoleQuery {
    token: Option<String>,
    level: Option<String>,
    limit: Option<usize>,
}

async fn get_console(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(q): Query<ConsoleQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    let entries = state
        .engine
        .browser()
        .console_entries(id, q.level.as_deref(), q.limit.unwrap_or(200));
    Ok(Json(json!({ "entries": entries })))
}

async fn clear_console(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(q): Query<AuthQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    state.engine.browser().clear_console(id);
    Ok(Json(json!({ "cleared": true })))
}

async fn get_network(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(q): Query<ConsoleQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    let entries = state
        .engine
        .browser()
        .network_entries(id, q.limit.unwrap_or(200));
    Ok(Json(json!({ "requests": entries })))
}

async fn clear_network(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(q): Query<AuthQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    state.engine.browser().clear_network(id);
    Ok(Json(json!({ "cleared": true })))
}

async fn get_network_body(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, req_id)): Path<(u64, String)>,
    Query(q): Query<AuthQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    let body = state
        .engine
        .browser()
        .network_body(id, &req_id)
        .await
        .map_err(map_browser_err)?;
    Ok(Json(body))
}

async fn get_cookies(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(q): Query<AuthQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    let cookies = state
        .engine
        .browser()
        .cookies(id, false)
        .await
        .map_err(map_browser_err)?;
    Ok(Json(cookies))
}

async fn get_storage(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(q): Query<AuthQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    let storage = state
        .engine
        .browser()
        .storage(id)
        .await
        .map_err(map_browser_err)?;
    Ok(Json(storage))
}

async fn clear_site(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(q): Query<AuthQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    state
        .engine
        .browser()
        .clear_site_data(id)
        .await
        .map_err(map_browser_err)?;
    Ok(Json(json!({ "cleared": true })))
}

#[derive(Deserialize)]
struct PermissionAnswer {
    allow: bool,
    persist: Option<bool>,
}

async fn answer_permission(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(q): Query<AuthQuery>,
    Json(body): Json<PermissionAnswer>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    state
        .engine
        .browser()
        .answer_permission(id, body.allow, body.persist.unwrap_or(false))
        .await
        .map_err(map_browser_err)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct DialogAnswer {
    accept: bool,
    text: Option<String>,
}

async fn answer_dialog(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(q): Query<AuthQuery>,
    Json(body): Json<DialogAnswer>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    state
        .engine
        .browser()
        .answer_dialog(id, body.accept, body.text.unwrap_or_default())
        .await
        .map_err(map_browser_err)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct AuthAnswer {
    username: Option<String>,
    password: Option<String>,
}

async fn answer_auth(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    Query(q): Query<AuthQuery>,
    Json(body): Json<AuthAnswer>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    state
        .engine
        .browser()
        .answer_auth(id, body.username, body.password)
        .await
        .map_err(map_browser_err)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct HandoffAnswer {
    note: Option<String>,
}

async fn resolve_handoff(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<AuthQuery>,
    Json(body): Json<HandoffAnswer>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    state
        .engine
        .browser()
        .resolve_handoff(&id, body.note)
        .await
        .map_err(map_browser_err)?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct CommentBody {
    session_id: Option<String>,
    element: PickedElement,
    comment: String,
}

async fn post_element_comment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<AuthQuery>,
    Json(body): Json<CommentBody>,
) -> Result<Json<Value>, ApiError> {
    let _ses = authenticate_request(&state, &headers, q.token.as_deref())?;
    let el = &body.element;
    let formatted = format!(
        "[Comentario do Navegador]\nPagina: {} ({})\nAba: {} | Ref: {} | Tag: <{}>\nSeletor: `{}`\nTexto: \"{}\"\nBox: x={:.0}, y={:.0}, w={:.0}, h={:.0}\n\nComentario do usuario:\n{}",
        el.title,
        el.url,
        el.tab_id,
        el.ref_id,
        el.tag,
        el.selector,
        el.text,
        el.bbox.x,
        el.bbox.y,
        el.bbox.width,
        el.bbox.height,
        body.comment.trim()
    );

    let mut delivered = false;
    if let Some(ref sid) = body.session_id {
        if !sid.trim().is_empty() {
            let req = onethy_protocol::v2::PromptRequestV2 {
                text: formatted.clone(),
                resume: Some(true),
                ..Default::default()
            };
            if state.engine.prompt_v2(sid, req).is_ok() {
                delivered = true;
            }
        }
    }

    Ok(Json(json!({
        "ok": true,
        "delivered": delivered,
        "formatted": formatted,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use onethy_core::OnethyEngine;

    #[tokio::test]
    async fn browser_gateway_enforces_token_auth_and_clean_branding() {
        let dir = std::env::temp_dir().join(format!("onethy-gw-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(onethy_storage::OnethyStore::open(dir.join("db.redb")).unwrap());
        let mem = Arc::new(onethy_storage::GlobalMemoryBank::new(dir.join("mem")).unwrap());
        let cfg = Arc::new(onethy_storage::ConfigStore::new(dir.join("config.toml")));
        let cust = Arc::new(onethy_storage::CustomizationsStore::new(dir.join("cust")));
        let engine = OnethyEngine::with_dependencies(
            store,
            mem,
            cfg,
            cust,
            Arc::new(onethy_core::default_provider_factory),
        )
        .unwrap();

        let token = engine.browser().sessions().primary_token().to_string();
        let (addr, _handle) = crate::spawn_background(
            Arc::clone(&engine),
            std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        )
        .await
        .unwrap();

        let client = reqwest::Client::new();
        let base = format!("http://{addr}");

        // 1. Unauthenticated status request must be rejected (401)
        let unauth = client
            .get(format!("{base}/api/browser/status"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        // 2. Wrong token must be rejected (401)
        let wrong = client
            .get(format!("{base}/api/browser/status"))
            .header("X-Onethy-Browser-Token", "invalid-token")
            .send()
            .await
            .unwrap();
        assert_eq!(wrong.status(), reqwest::StatusCode::UNAUTHORIZED);

        // 3. Unauthenticated WebSocket endpoint must be rejected (401)
        let ws_unauth = client
            .get(format!("{base}/api/browser/ws"))
            .send()
            .await
            .unwrap();
        assert_eq!(ws_unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        // 4. Authenticated status request succeeds and confirms lazy initialization
        let ok = client
            .get(format!("{base}/api/browser/status"))
            .header("X-Onethy-Browser-Token", &token)
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), reqwest::StatusCode::OK);
        let body: Value = ok.json().await.unwrap();
        assert_eq!(body["lazy"], true);
        assert_eq!(body["initialized"], false);

        // 5. UI HTML serves cleanly with token injected and zero OpenCode branding
        let ui = client
            .get(format!("{base}/api/browser/ui"))
            .send()
            .await
            .unwrap();
        assert_eq!(ui.status(), reqwest::StatusCode::OK);
        let html = ui.text().await.unwrap();
        assert!(html.contains("__ONETHY_BROWSER_TOKEN__"));
        assert!(!html.to_ascii_lowercase().contains("opencode"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
