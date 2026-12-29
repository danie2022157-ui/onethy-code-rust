//! Rotas da ponte do navegador nativo: a UI desktop faz long-poll de
//! comandos do agente, executa no WebView Tauri e devolve resultados.
//! O script injetado na página posta o resultado direto aqui (origem
//! externa), por isso a rota de resultado responde CORS + Private Network
//! Access para o fetch de uma página https para 127.0.0.1 passar no Chromium.

use crate::AppState;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use onethy_tools::browser_bridge;
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;

/// Painel "Navegador" da sidebar da Web UI (mesma sidebar de Contexto,
/// Arquivos, Logs): iframe com barra de endereço que posiciona o WebView
/// nativo do desktop sobre o stage via comandos Tauri. Fora do desktop,
/// mostra o estado da ponte do navegador nativo.
const BROWSER_PANEL_UI_HTML: &str = include_str!("browser_panel_ui.html");

async fn browser_panel_ui() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        BROWSER_PANEL_UI_HTML,
    )
}

pub fn browser_native_router() -> Router<AppState> {
    Router::new()
        .route("/api/browser-native/ui", get(browser_panel_ui))
        .route("/api/browser-native/pending", get(pending))
        .route("/api/browser-native/heartbeat", post(heartbeat))
        .route(
            "/api/browser-native/result",
            post(result).options(result_preflight),
        )
        .route("/api/browser-native/status", get(status))
        .route("/api/browser-native/meta", post(meta).options(result_preflight))
        .route("/api/browser-native/telemetry", post(telemetry).options(result_preflight))
        .route("/api/browser-native/cancel", post(cancel))
}

async fn pending(State(_state): State<AppState>) -> Json<Value> {
    // Long-poll curto: espera até ~20s por um comando do agente.
    for _ in 0..100 {
        let commands = browser_bridge::take_pending();
        if !commands.is_empty() {
            let list: Vec<Value> = commands
                .into_iter()
                .map(|c| json!({ "id": c.id, "action": c.action, "args": c.args }))
                .collect();
            return Json(json!({ "commands": list }));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Json(json!({ "commands": [] }))
}

#[derive(Deserialize)]
struct HeartbeatBody {
    #[serde(default)]
    open: bool,
    #[serde(default)]
    url: String,
}

async fn heartbeat(Json(body): Json<HeartbeatBody>) -> Json<Value> {
    static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::info!("[browser] browser bridge desktop connected");
    }
    browser_bridge::heartbeat(body.open, &body.url);
    let mut status = browser_bridge::status();
    status["ok"] = json!(true);
    Json(status)
}

#[derive(Deserialize)]
struct MetaBody {
    #[serde(default)]
    tab: u32,
    #[serde(default)]
    title: String,
    #[serde(default)]
    favicon: String,
    #[serde(default)]
    url: String,
}

/// Título/favicon reais reportados pelo script injetado na página
/// (origem externa: mesma resposta CORS/PNA da rota de resultado).
async fn meta(Json(body): Json<MetaBody>) -> impl IntoResponse {
    browser_bridge::set_meta(body.tab, &body.title, &body.favicon, &body.url);
    (pna_headers(), Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct TelemetryBody {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    entry: Value,
}

/// Network/console/dialog/demonstrate dos hooks na página (origem externa:
/// CORS/PNA). A ponte redige URL e descarta headers/body/valores.
async fn telemetry(Json(body): Json<TelemetryBody>) -> impl IntoResponse {
    browser_bridge::record_telemetry(&body.kind, body.entry);
    (pna_headers(), Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct CancelBody {
    #[serde(default)]
    reason: String,
}

/// Kill-switch do usuário (Parar/Retomar/Cancelar handoff) na chrome UI.
async fn cancel(Json(body): Json<CancelBody>) -> Json<Value> {
    let reason = if body.reason.is_empty() { "usuário retomou a aba" } else { &body.reason };
    Json(json!({ "ok": browser_bridge::cancel_active(reason), "status": browser_bridge::status() }))
}

async fn status() -> Json<Value> {
    Json(browser_bridge::status())
}

#[derive(Deserialize)]
struct ResultBody {
    id: String,
    #[serde(default)]
    ok: bool,
    #[serde(default)]
    output: Value,
    #[serde(default)]
    error: Option<String>,
}

fn pna_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("POST, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("content-type"),
    );
    headers.insert(
        "access-control-allow-private-network",
        HeaderValue::from_static("true"),
    );
    headers
}

async fn result_preflight(method: Method) -> impl IntoResponse {
    let _ = method;
    (StatusCode::NO_CONTENT, pna_headers())
}

async fn result(Json(body): Json<ResultBody>) -> impl IntoResponse {
    let outcome = if body.ok {
        Ok(body.output)
    } else {
        Err(body
            .error
            .unwrap_or_else(|| "erro no navegador nativo".to_string()))
    };
    let delivered = browser_bridge::complete(&body.id, outcome);
    (pna_headers(), Json(json!({ "ok": delivered })))
}

#[cfg(test)]
mod tests {
    use super::BROWSER_PANEL_UI_HTML;

    #[test]
    fn browser_panel_ui_wires_tauri_commands_and_fallback() {
        // Painel da sidebar: comandos Tauri do WebView nativo + fallback
        // fora do desktop consultando o status da ponte.
        for marker in [
            "browser_native_open",
            "browser_native_bounds",
            "browser_native_navigate",
            "browser_native_close",
            "browser_native_show",
            "/api/browser-native/status",
            "frameElement",
            // Executor da ponte no painel + recursos compartilhados.
            "/api/browser-native/pending",
            "/api/browser-native/heartbeat",
            "browser_native_screenshot",
            "browser_native_set_permissions",
            "onethy-browser-session",
            "onethy-browser-bookmarks",
            "browser_native_pdf",
            "handoff-continue",
            "agent-badge",
            "browser-group-chip",
            "/api/browser-native/cancel",
            "__ONETHY_TAURI_INVOKE__",
            "__TAURI_INTERNALS__",
            "inDesktop",
            "bridgeDiagnostics",
            "PANEL_BUILD",
            "bridge-diag",
        ] {
            assert!(BROWSER_PANEL_UI_HTML.contains(marker), "missing {marker}");
        }
    }
}
