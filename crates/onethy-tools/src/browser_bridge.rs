//! Ponte de controle do agente sobre o navegador nativo (WebView Tauri).
//!
//! Arquitetura: as tools `browser_*` enfileiram comandos neste estado global
//! (mesmo processo do engine/server); o executor no processo desktop Rust
//! faz heartbeat + long-poll em `GET /api/browser-native/pending`, executa o
//! comando direto nos WebViews filhos que ele gerencia e devolve o resultado
//! em `POST /api/browser-native/result`. Nenhum global JS/Tauri no iframe do
//! painel é necessário (diagnóstico 2026-12-29: nenhuma flag chegava lá).
//! Ações do usuário no painel entram pela mesma fila (origin="user").
//! Ações de leitura da página rodam um
//! script gerado internamente (nunca eval arbitrário do modelo) que posta o
//! resultado de volta para o server local.
//!
//! Network/console/demonstrate usam hooks instalados na página (fetch/XHR,
//! console e eventos do usuário): capturam o que passa pelo JavaScript da
//! página, não tudo que um CDP capturaria (documento inicial, imagens,
//! WebSocket e requests de outras origens/frames podem faltar). Recording
//! é uma sequência de frames PNG com manifesto, não vídeo. Páginas com CSP
//! muito restritiva podem bloquear o retorno do script injetado.

use crate::{Tool, ToolContext, ToolError, ToolExecutionResult, ToolRegistry};
use async_trait::async_trait;
use onethy_protocol::ToolDefinition;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(25);
const HEARTBEAT_FRESH: Duration = Duration::from_secs(8);

#[derive(Debug, Clone)]
pub struct BrowserCommand {
    pub id: String,
    pub action: String,
    pub args: Value,
    /// "agent" (tool browser_*), "user" (painel) ou "ui" (bounds/show).
    pub origin: String,
}

#[derive(Default)]
struct BridgeState {
    queue: VecDeque<BrowserCommand>,
    waiters: HashMap<String, oneshot::Sender<Result<Value, String>>>,
    last_heartbeat: Option<Instant>,
    ui_open: bool,
    ui_url: String,
    /// Metadados por aba (título/favicon) reportados pelo script injetado.
    meta: HashMap<u32, Value>,
    agent_state: String,
    active_action: Option<String>,
    active_command: Option<String>,
    active_since_ms: Option<u64>,
    handoff: Option<Value>,
    network_enabled: bool,
    network_started_ms: Option<u64>,
    network_entries: Vec<Value>,
    console_enabled: bool,
    console_entries: Vec<Value>,
    demonstrate_enabled: bool,
    demonstrate_steps: Vec<Value>,
    last_dialog: Option<Value>,
    /// Últimas settings conhecidas (leitura/escrita via desktop), pra
    /// browser_settings de leitura responder sem executor Tauri.
    settings: Value,
    /// Última listagem de abas vinda do desktop, pra browser_tabs list
    /// responder sem executor (meta é o fallback quando nunca listou).
    known_tabs: Vec<Value>,
    known_active_tab: Option<Value>,
    /// Quem executa a fila: "desktop-rust" (processo desktop) ou "ui".
    executor: String,
    /// Último evento do navegador (download/permissão/popup) p/ o painel.
    browser_event: Option<Value>,
}

#[derive(Default)]
struct RecordingState {
    active: bool,
    dir: Option<std::path::PathBuf>,
    frames: Vec<Value>,
    started_ms: Option<u64>,
    interval_ms: u64,
    max_frames: usize,
    error: Option<String>,
    stop: Option<Arc<AtomicBool>>,
}

fn recording_state() -> &'static Mutex<RecordingState> {
    static STATE: OnceLock<Mutex<RecordingState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(RecordingState::default()))
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn state() -> &'static Mutex<BridgeState> {
    static STATE: OnceLock<Mutex<BridgeState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(BridgeState::default()))
}

/// Heartbeat legado da UI JS. Se o executor Rust está vivo, ele é a
/// fonte de verdade (open/url/abas) e o heartbeat JS não sobrescreve.
pub fn heartbeat(open: bool, url: &str) {
    if let Ok(mut s) = state().lock() {
        if s.executor == "desktop-rust" && desktop_connected_state(&s) {
            return;
        }
        s.last_heartbeat = Some(Instant::now());
        s.ui_open = open;
        s.ui_url = url.to_string();
        if s.executor.is_empty() {
            s.executor = "ui".to_string();
        }
    }
}

/// Heartbeat do executor no processo desktop Rust: marca conexão,
/// aba ativa/aberta, listagem de abas e último evento do navegador.
pub fn heartbeat_executor(
    open: bool,
    url: &str,
    tabs: Vec<Value>,
    active_tab: Option<Value>,
    browser_event: Option<Value>,
) {
    if let Ok(mut s) = state().lock() {
        s.last_heartbeat = Some(Instant::now());
        s.ui_open = open;
        s.ui_url = url.to_string();
        s.executor = "desktop-rust".to_string();
        if !tabs.is_empty() || !open {
            s.known_tabs = tabs;
            s.known_active_tab = active_tab;
        }
        if browser_event.is_some() {
            s.browser_event = browser_event;
        }
    }
}

pub fn status() -> Value {
    let recording = recording_status();
    match state().lock() {
        Ok(s) => json!({
            "desktop_connected": s.last_heartbeat.map(|t| t.elapsed() < HEARTBEAT_FRESH).unwrap_or(false),
            "browser_open": s.ui_open,
            "url": s.ui_url,
            "queued": s.queue.len(),
            "agent_state": if s.agent_state.is_empty() { "idle" } else { &s.agent_state },
            "badge": match s.agent_state.as_str() {
                "running" => "RUN",
                "waiting" => "WAIT",
                "paused" => "PAUSED",
                _ if s.ui_open => "ON",
                _ => "OFF",
            },
            "active_action": s.active_action,
            "active_command": s.active_command,
            "active_since_ms": s.active_since_ms,
            "handoff": s.handoff,
            "network": {
                "enabled": s.network_enabled,
                "started_ms": s.network_started_ms,
                "entries": s.network_entries.len(),
            },
            "console": {
                "enabled": s.console_enabled,
                "entries": s.console_entries.len(),
            },
            "demonstrate": {
                "enabled": s.demonstrate_enabled,
                "steps": s.demonstrate_steps.len(),
            },
            "recording": recording,
            "last_dialog": s.last_dialog,
            "meta": s.meta.iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<serde_json::Map<_, _>>(),
            "executor": if s.executor.is_empty() { "none" } else { &s.executor },
            "tabs": s.known_tabs,
            "active_tab": s.known_active_tab,
            "browser_event": s.browser_event,
        }),
        Err(_) => json!({ "desktop_connected": false, "browser_open": false, "url": "", "queued": 0 }),
    }
}

/// Script injetado reporta título/favicon reais da aba.
pub fn set_meta(tab: u32, title: &str, favicon: &str, url: &str) {
    if let Ok(mut s) = state().lock() {
        s.meta.insert(tab, json!({ "title": title, "favicon": favicon, "url": url }));
    }
}

/// UI retira os comandos pendentes (long-poll curto no server).
/// Claim atômico: o drain acontece sob o mesmo lock, então se drawer e
/// painel fizerem long-poll ao mesmo tempo, só um recebe cada comando.
pub fn take_pending() -> Vec<BrowserCommand> {
    match state().lock() {
        Ok(mut s) => s.queue.drain(..).collect(),
        Err(_) => Vec::new(),
    }
}

/// UI (ou o script injetado na página) devolve o resultado de um comando.
pub fn complete(id: &str, result: Result<Value, String>) -> bool {
    let waiter = match state().lock() {
        Ok(mut s) => {
            if s.handoff.as_ref().and_then(|h| h.get("id")).and_then(Value::as_str) == Some(id) {
                s.handoff = None;
                s.agent_state = "idle".to_string();
            }
            if s.active_command.as_deref() == Some(id) {
                s.active_command = None;
                s.active_action = None;
                s.active_since_ms = None;
                if s.handoff.is_none() && s.agent_state != "paused" {
                    s.agent_state = "idle".to_string();
                }
            }
            s.waiters.remove(id)
        }
        Err(_) => None,
    };
    if let Ok(value) = &result {
        remember_tabs(value);
        remember_settings(value);
    }
    match waiter {
        Some(tx) => tx.send(result).is_ok(),
        None => false,
    }
}

fn redact_url(raw: &str) -> String {
    let sensitive = ["token", "key", "secret", "password", "passwd", "auth", "session", "code", "signature", "credential"];
    let (base, query) = match raw.split_once('?') {
        Some((base, query)) => (base, Some(query.split('#').next().unwrap_or_default())),
        None => (raw.split('#').next().unwrap_or(raw), None),
    };
    // Segmentos longos/opacos de path costumam ser token de reset/download.
    let base = base.split('/').map(|seg| {
        let tokenish = seg.len() >= 32 && seg.chars().all(|c| c.is_ascii_alphanumeric() || "-_".contains(c));
        if tokenish { "[redacted]".to_string() } else { seg.to_string() }
    }).collect::<Vec<_>>().join("/");
    match query {
        Some(query) if !query.is_empty() => {
            let redacted: Vec<String> = query.split('&').map(|pair| {
                let (k, _) = pair.split_once('=').unwrap_or((pair, ""));
                if sensitive.iter().any(|word| k.to_ascii_lowercase().contains(word)) {
                    format!("{k}=[redacted]")
                } else { pair.to_string() }
            }).collect();
            format!("{base}?{}", redacted.join("&"))
        }
        _ => base,
    }
}

/// Telemetria dos hooks na página: network (fetch/XHR), console, dialog e
/// passos do demonstrate. Sem headers/body: só metadados redigidos.
pub fn record_telemetry(kind: &str, mut entry: Value) {
    if let Some(obj) = entry.as_object_mut() {
        obj.entry("at_ms".to_string()).or_insert_with(|| json!(now_ms()));
        if let Some(url) = obj.get("url").and_then(Value::as_str).map(str::to_string) {
            obj.insert("url".to_string(), json!(redact_url(&url)));
        }
        // Nunca persistir valores sensíveis vindos da página.
        for key in ["headers", "body", "request_body", "response_body", "value", "password"] {
            obj.remove(key);
        }
    }
    if let Ok(mut s) = state().lock() {
        match kind {
            "network" if s.network_enabled => {
                s.network_entries.push(entry);
                if s.network_entries.len() > 1000 { s.network_entries.drain(..200); }
            }
            "console" if s.console_enabled => {
                s.console_entries.push(entry);
                if s.console_entries.len() > 500 { s.console_entries.drain(..100); }
            }
            "demonstrate" if s.demonstrate_enabled => {
                s.demonstrate_steps.push(entry);
                if s.demonstrate_steps.len() > 500 { s.demonstrate_steps.drain(..100); }
            }
            "dialog" => { s.last_dialog = Some(entry); }
            _ => {}
        }
    }
}

pub fn set_capture(kind: &str, enabled: bool, clear: bool) {
    if let Ok(mut s) = state().lock() {
        match kind {
            "network" => {
                s.network_enabled = enabled;
                s.network_started_ms = enabled.then(now_ms);
                if clear { s.network_entries.clear(); }
            }
            "console" => {
                s.console_enabled = enabled;
                if clear { s.console_entries.clear(); }
            }
            "demonstrate" => {
                s.demonstrate_enabled = enabled;
                if clear { s.demonstrate_steps.clear(); }
            }
            _ => {}
        }
    }
}

pub fn capture_entries(kind: &str) -> Vec<Value> {
    state().lock().map(|s| match kind {
        "network" => s.network_entries.clone(),
        "console" => s.console_entries.clone(),
        "demonstrate" => s.demonstrate_steps.clone(),
        _ => Vec::new(),
    }).unwrap_or_default()
}

/// Usuário retoma a aba (kill-switch): completa o comando ativo/handoff
/// com erro claro. O script já injetado pode terminar na página, mas o
/// agente é liberado imediatamente e o estado vira paused.
pub fn cancel_active(reason: &str) -> bool {
    let (id, waiter) = match state().lock() {
        Ok(mut s) => {
            let id = s.handoff.as_ref()
                .and_then(|h| h.get("id")).and_then(Value::as_str).map(str::to_string)
                .or_else(|| s.active_command.clone());
            let waiter = id.as_ref().and_then(|id| s.waiters.remove(id));
            if let Some(id) = &id { s.queue.retain(|c| &c.id != id); }
            s.handoff = None;
            s.agent_state = "paused".to_string();
            s.active_action = None;
            s.active_command = None;
            s.active_since_ms = None;
            (id, waiter)
        }
        Err(_) => (None, None),
    };
    match (id, waiter) {
        (Some(_), Some(tx)) => tx.send(Err(format!("retomado pelo usuário: {reason}"))).is_ok(),
        _ => false,
    }
}

pub fn recording_status() -> Value {
    match recording_state().lock() {
        Ok(r) => json!({
            "active": r.active,
            "dir": r.dir.as_ref().map(|d| d.display().to_string()),
            "frames": r.frames.len(),
            "started_ms": r.started_ms,
            "interval_ms": r.interval_ms,
            "max_frames": r.max_frames,
            "error": r.error,
            "format": "png-frames+manifest",
        }),
        Err(_) => json!({ "active": false, "frames": 0 }),
    }
}

fn write_recording_manifest(dir: &std::path::Path, frames: &[Value], started_ms: Option<u64>, interval_ms: u64) {
    let manifest = json!({
        "format": "onethy-browser-recording",
        "kind": "png-frames",
        "started_ms": started_ms,
        "interval_ms": interval_ms,
        "frames": frames,
        "note": "Sequência de frames PNG do viewport; não é vídeo nem inclui áudio/cursor.",
    });
    let _ = std::fs::write(dir.join("manifest.json"), manifest.to_string());
}

pub async fn start_recording(dir: std::path::PathBuf, interval_ms: u64, max_frames: usize) -> Result<Value, String> {
    if !desktop_connected() {
        return Err("navegador nativo indisponível: abra o OnethyCode desktop e clique em Navegador".to_string());
    }
    let stop = Arc::new(AtomicBool::new(false));
    {
        let mut r = recording_state().lock().map_err(|_| "recording lock poisoned".to_string())?;
        if r.active { return Err("recording já está ativo".to_string()); }
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        *r = RecordingState {
            active: true,
            dir: Some(dir.clone()),
            frames: Vec::new(),
            started_ms: Some(now_ms()),
            interval_ms,
            max_frames,
            error: None,
            stop: Some(Arc::clone(&stop)),
        };
    }
    tokio::spawn(async move {
        let mut index = 0usize;
        while !stop.load(Ordering::SeqCst) && index < max_frames {
            index += 1;
            let frame_name = format!("frame-{index:04}.png");
            let frame_path = dir.join(&frame_name);
            let started = now_ms();
            match dispatch("screenshot", json!({ "path": frame_path.display().to_string() })).await {
                Ok(_) => {
                    let frame = json!({
                        "index": index,
                        "file": frame_name,
                        "path": frame_path.display().to_string(),
                        "at_ms": started,
                    });
                    let snapshot = if let Ok(mut r) = recording_state().lock() {
                        r.frames.push(frame);
                        (r.frames.clone(), r.started_ms)
                    } else { (Vec::new(), None) };
                    write_recording_manifest(&dir, &snapshot.0, snapshot.1, interval_ms);
                }
                Err(err) => {
                    if let Ok(mut r) = recording_state().lock() { r.error = Some(err); }
                    break;
                }
            }
            if index < max_frames {
                tokio::time::sleep(Duration::from_millis(interval_ms)).await;
            }
        }
        if let Ok(mut r) = recording_state().lock() {
            r.active = false;
            r.stop = None;
            write_recording_manifest(&dir, &r.frames.clone(), r.started_ms, interval_ms);
        }
    });
    Ok(recording_status())
}

pub async fn stop_recording() -> Value {
    let stop = recording_state().lock().ok().and_then(|r| r.stop.clone());
    if let Some(stop) = stop { stop.store(true, Ordering::SeqCst); }
    // Espera o frame em andamento fechar (screenshot tem timeout próprio).
    for _ in 0..100 {
        if !recording_status()["active"].as_bool().unwrap_or(false) { break; }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut out = recording_status();
    if let Ok(r) = recording_state().lock() {
        out["frame_files"] = json!(r.frames);
        if let Some(dir) = &r.dir {
            out["manifest"] = json!(dir.join("manifest.json").display().to_string());
        }
    }
    out
}


fn desktop_connected_state(s: &BridgeState) -> bool {
    s.last_heartbeat
        .map(|t| t.elapsed() < HEARTBEAT_FRESH)
        .unwrap_or(false)
}

fn desktop_connected() -> bool {
    state().lock().map(|s| desktop_connected_state(&s)).unwrap_or(false)
}

const DESKTOP_OFFLINE_HINT: &str = "desktop fechado: abra o OnethyCode desktop e clique em Navegador para dados reais e ações de escrita";

fn default_browser_settings() -> Value {
    json!({ "group": "Agentes", "agent_cursor": true, "collapse_group": false })
}

/// Leitura de settings direto da ponte, sem executor Tauri: últimas
/// conhecidas ou os defaults da UI, sempre com desktop_connected.
fn settings_from_bridge(s: &BridgeState) -> Value {
    let connected = desktop_connected_state(s);
    let mut merged = default_browser_settings();
    let known = s.settings.as_object().is_some_and(|obj| !obj.is_empty());
    if let (Some(dst), Some(src)) = (merged.as_object_mut(), s.settings.as_object()) {
        for (key, value) in src {
            dst.insert(key.clone(), value.clone());
        }
    }
    let mut out = json!({
        "settings": merged,
        "desktop_connected": connected,
        "source": if known { "bridge_last_known" } else { "bridge_defaults" },
    });
    if !connected {
        out["note"] = json!(format!(
            "{DESKTOP_OFFLINE_HINT}; valores são {} e podem diferir do desktop",
            if known { "os últimos conhecidos" } else { "os padrões" }
        ));
    }
    out
}

/// Listagem de abas direto da ponte, sem executor Tauri: última listagem
/// do desktop, ou as abas conhecidas pelo meta (título/favicon/URL), ou
/// lista vazia — sempre com desktop_connected e instrução quando offline.
fn tabs_from_bridge(s: &BridgeState) -> Value {
    let connected = desktop_connected_state(s);
    let (tabs, active, source) = if !s.known_tabs.is_empty() {
        (
            s.known_tabs.clone(),
            s.known_active_tab.clone().unwrap_or(Value::Null),
            "bridge_last_known",
        )
    } else if !s.meta.is_empty() {
        let mut ids: Vec<u32> = s.meta.keys().copied().collect();
        ids.sort_unstable();
        let mut active = Value::Null;
        let tabs: Vec<Value> = ids
            .iter()
            .map(|id| {
                let meta = &s.meta[id];
                let url = meta.get("url").and_then(Value::as_str).unwrap_or_default();
                let is_active = s.ui_open && !url.is_empty() && url == s.ui_url;
                if is_active {
                    active = json!(id);
                }
                json!({
                    "id": id,
                    "url": url,
                    "title": meta.get("title").cloned().unwrap_or(Value::Null),
                    "favicon": meta.get("favicon").cloned().unwrap_or(Value::Null),
                    "active": is_active,
                })
            })
            .collect();
        (tabs, active, "bridge_meta")
    } else {
        (Vec::new(), Value::Null, "bridge_empty")
    };
    let mut out = json!({
        "tabs": tabs,
        "active": active,
        "desktop_connected": connected,
        "browser_open": s.ui_open,
        "url": s.ui_url,
        "source": source,
    });
    if !connected {
        out["note"] = json!(format!(
            "{DESKTOP_OFFLINE_HINT}; lista é a última conhecida da ponte e pode estar desatualizada"
        ));
    }
    out
}

fn remember_settings(value: &Value) {
    if let Some(settings) = value.get("settings").filter(|v| v.is_object()) {
        if let Ok(mut s) = state().lock() {
            s.settings = settings.clone();
        }
    }
}

fn remember_tabs(value: &Value) {
    if let Some(tabs) = value.get("tabs").and_then(Value::as_array) {
        if let Ok(mut s) = state().lock() {
            s.known_tabs = tabs.clone();
            s.known_active_tab = value.get("active").cloned();
        }
    }
}

/// Enfileira uma ação estruturada e aguarda a UI desktop executar.
pub async fn dispatch(action: &str, args: Value) -> Result<Value, String> {
    dispatch_timeout(action, args, COMMAND_TIMEOUT).await
}

pub async fn dispatch_timeout(action: &str, args: Value, timeout: Duration) -> Result<Value, String> {
    if !desktop_connected() {
        return Err(
            "navegador nativo indisponível: abra o OnethyCode desktop (a UI precisa estar rodando) \
             e clique em Navegador; depois tente de novo."
                .to_string(),
        );
    }
    let id = uuid::Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    {
        let mut s = state().lock().map_err(|_| "browser bridge lock poisoned".to_string())?;
        s.waiters.insert(id.clone(), tx);
        s.active_command = Some(id.clone());
        s.active_action = Some(action.to_string());
        s.active_since_ms = Some(now_ms());
        if action == "handoff" {
            s.agent_state = "waiting".to_string();
            s.handoff = Some(json!({
                "id": id,
                "message": args.get("message").and_then(Value::as_str).unwrap_or("Sua vez: conclua a ação na página e clique em Continue."),
                "reason": args.get("reason").and_then(Value::as_str).unwrap_or("human_action"),
                "url": s.ui_url,
                "started_ms": now_ms(),
                "timeout_ms": timeout.as_millis() as u64,
            }));
        } else if s.handoff.is_none() {
            s.agent_state = "running".to_string();
        }
        s.queue.push_back(BrowserCommand {
            id: id.clone(),
            action: action.to_string(),
            args,
            origin: "agent".to_string(),
        });
    }
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("navegador nativo: canal de resultado fechado".to_string()),
        Err(_) => {
            if let Ok(mut s) = state().lock() {
                s.waiters.remove(&id);
                s.queue.retain(|c| c.id != id);
                if s.handoff.as_ref().and_then(|h| h.get("id")).and_then(Value::as_str) == Some(&id) {
                    s.handoff = None;
                }
                if s.active_command.as_deref() == Some(&id) {
                    s.active_command = None;
                    s.active_action = None;
                    s.active_since_ms = None;
                }
                s.agent_state = "idle".to_string();
            }
            if action == "handoff" {
                Err("handoff: timeout esperando o usuário clicar em Continue".to_string())
            } else {
                Err(format!(
                    "navegador nativo: timeout de {}s esperando a UI desktop executar `{action}`. \
                     Verifique se o drawer Navegador está aberto e a página carregou.",
                    timeout.as_secs()
                ))
            }
        }
    }
}


/// Ação do usuário no painel (navegar, voltar, abas...): mesma fila e
/// claim do agente, mas sem mexer no estado RUN/WAIT do agente.
pub async fn dispatch_user(action: &str, args: Value) -> Result<Value, String> {
    if !desktop_connected() {
        return Err("desktop fechado: abra o OnethyCode desktop para usar o navegador nativo".to_string());
    }
    let id = uuid::Uuid::new_v4().to_string();
    let (tx, rx) = oneshot::channel();
    {
        let mut s = state().lock().map_err(|_| "browser bridge lock poisoned".to_string())?;
        s.waiters.insert(id.clone(), tx);
        s.queue.push_back(BrowserCommand {
            id: id.clone(),
            action: action.to_string(),
            args,
            origin: "user".to_string(),
        });
    }
    match tokio::time::timeout(COMMAND_TIMEOUT, rx).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("navegador nativo: canal de resultado fechado".to_string()),
        Err(_) => {
            if let Ok(mut s) = state().lock() {
                s.waiters.remove(&id);
                s.queue.retain(|c| c.id != id);
            }
            Err(format!("navegador nativo: timeout esperando o desktop executar `{action}`"))
        }
    }
}

/// Comando de UI sem espera (bounds/show/hide/permissões): enfileira e
/// segue. Bounds/show repetidos da mesma aba são coalescidos pra fila
/// não encher com o sync de 400ms do painel.
pub fn enqueue_ui(action: &str, args: Value) -> bool {
    if !desktop_connected() {
        return false;
    }
    if let Ok(mut s) = state().lock() {
        let tab = args.get("tab").cloned().unwrap_or(Value::Null);
        s.queue.retain(|c| {
            !(c.origin == "ui" && c.action == action
                && c.args.get("tab").cloned().unwrap_or(Value::Null) == tab)
        });
        s.queue.push_back(BrowserCommand {
            id: uuid::Uuid::new_v4().to_string(),
            action: action.to_string(),
            args,
            origin: "ui".to_string(),
        });
        true
    } else {
        false
    }
}

/// Allowlist das ações que o painel pode pedir pela rota de comando.
/// URL de navegação continua validada (só http/https/about:blank).
pub fn validate_user_command(action: &str, args: &Value) -> Result<Value, String> {
    const WAIT_ACTIONS: &[&str] = &["navigate", "back", "forward", "reload", "tabs", "zoom"];
    const UI_ACTIONS: &[&str] = &["ui_bounds", "ui_show", "ui_hide_all", "set_permissions"];
    if !WAIT_ACTIONS.contains(&action) && !UI_ACTIONS.contains(&action) {
        return Err(format!("ação não permitida pelo painel: {action}"));
    }
    let mut args = args.clone();
    let raw_url = match action {
        "navigate" => args.get("url").and_then(Value::as_str).map(str::to_string),
        "tabs" if args.get("action").and_then(Value::as_str) == Some("new") => {
            args.get("url").and_then(Value::as_str).map(str::to_string)
        }
        _ => None,
    };
    if let Some(raw) = raw_url {
        if raw.trim() != "about:blank" {
            let url = validate_http_url(&raw).map_err(|e| e.to_string())?;
            args["url"] = json!(url);
        }
    }
    Ok(args)
}

pub fn is_ui_action(action: &str) -> bool {
    matches!(action, "ui_bounds" | "ui_show" | "ui_hide_all" | "set_permissions")
}

/// Script estruturado da página (fonte única em browser_page_script.js):
/// o executor Rust injeta via webview.eval e o script posta o resultado
/// em {base}/api/browser-native/result.
pub fn page_script(id: &str, action: &str, args: &Value, base: &str) -> String {
    const PAGE_SCRIPT_JS: &str = include_str!("browser_page_script.js");
    format!(
        "{PAGE_SCRIPT_JS}\nbrowserPageScript({}, {}, {}, {});",
        json!(id),
        json!(action),
        args,
        json!(base),
    )
}

fn validate_http_url(raw: &str) -> Result<String, ToolError> {
    let value = raw.trim();
    if value.starts_with("http://") || value.starts_with("https://") {
        Ok(value.to_string())
    } else if !value.is_empty() && !value.contains(char::is_whitespace) && value.contains('.') {
        Ok(format!("https://{value}"))
    } else {
        Err(ToolError::InvalidArgs(format!(
            "url inválida (só http/https): {raw}"
        )))
    }
}

struct BrowserTool {
    name: &'static str,
    description: &'static str,
    schema: Value,
    requires_approval: bool,
}

#[async_trait]
impl Tool for BrowserTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.to_string(),
            description: self.description.to_string(),
            input_schema: self.schema.clone(),
            requires_approval: self.requires_approval,
        }
    }

    async fn execute(&self, args: Value, _ctx: &ToolContext) -> Result<ToolExecutionResult, ToolError> {
        if self.name == "browser_status" {
            return Ok(ok_json(status()));
        }
        let action = self.name.strip_prefix("browser_").unwrap_or(self.name);
        let mut args = args;
        let workspace = _ctx.workspace_dir.clone();

        // Ações resolvidas na ponte (sem executor): estado/capturas locais.
        match action {
            "network" | "console" | "demonstrate" => {
                let mode = args.get("mode").and_then(Value::as_str).unwrap_or("list");
                match mode {
                    "start" => {
                        set_capture(action, true, args.get("clear").and_then(Value::as_bool).unwrap_or(true));
                        let installed = dispatch("capture", json!({ "kind": action, "enabled": true })).await;
                        return Ok(ok_json(json!({
                            "capturing": true, "kind": action,
                            "hook": installed.map(|_| "installed").unwrap_or("pending_next_page_load"),
                            "scope": if action == "network" { "fetch/XHR da página (sem documento inicial, imagens, WebSocket ou frames de outra origem)" } else { "eventos da página atual e próximas navegações" },
                        })));
                    }
                    "stop" | "list" => {
                        if mode == "stop" {
                            set_capture(action, false, false);
                            let _ = dispatch("capture", json!({ "kind": action, "enabled": false })).await;
                        }
                        let entries = capture_entries(action);
                        let mut out = json!({
                            "kind": action, "capturing": mode != "stop" && status()[action]["enabled"].as_bool().unwrap_or(false),
                            "count": entries.len(), "entries": entries,
                        });
                        if action == "network" && (args.get("export").and_then(Value::as_bool).unwrap_or(mode == "stop")) {
                            let dir = workspace.join(".onethy-browser");
                            let _ = std::fs::create_dir_all(&dir);
                            let path = dir.join(format!("network-{}.har", now_ms()));
                            let har = har_document(&capture_entries("network"));
                            if std::fs::write(&path, har.to_string()).is_ok() {
                                out["har_path"] = json!(path.display().to_string());
                            }
                        }
                        return Ok(ok_json(out));
                    }
                    "clear" => {
                        set_capture(action, status()[action]["enabled"].as_bool().unwrap_or(false), true);
                        return Ok(ok_json(json!({ "kind": action, "cleared": true })));
                    }
                    _ => return Err(ToolError::InvalidArgs(format!("mode inválido para {action}: {mode}"))),
                }
            }
            "recording" => {
                let mode = args.get("mode").and_then(Value::as_str).unwrap_or("status");
                return Ok(match mode {
                    "start" => {
                        let dir = workspace.join(".onethy-browser")
                            .join(format!("recording-{}", now_ms()));
                        let interval = args.get("interval_ms").and_then(Value::as_u64).unwrap_or(1000).clamp(250, 5000);
                        let max_frames = args.get("max_frames").and_then(Value::as_u64).unwrap_or(120).clamp(1, 600) as usize;
                        match start_recording(dir, interval, max_frames).await {
                            Ok(v) => ok_json(v),
                            Err(e) => err_text(e),
                        }
                    }
                    "stop" => ok_json(stop_recording().await),
                    "status" => ok_json(recording_status()),
                    _ => err_text(format!("mode inválido para recording: {mode}")),
                });
            }
            "screenshot_diff" => {
                return Ok(match screenshot_diff(&workspace, &args).await {
                    Ok(v) => ok_json(v),
                    Err(e) => err_text(e),
                });
            }
            "settings" => {
                // Leitura responde da ponte sem desktop; escrita exige o
                // executor Tauri (erro claro do dispatch quando fechado).
                let writing = args.get("settings").is_some_and(|v| !v.is_null());
                if !writing && !desktop_connected() {
                    return Ok(ok_json(
                        state().lock().map(|s| settings_from_bridge(&s)).unwrap_or_else(|_| {
                            json!({ "settings": default_browser_settings(), "desktop_connected": false })
                        }),
                    ));
                }
                return Ok(match dispatch(action, args).await {
                    Ok(value) => {
                        remember_settings(&value);
                        ok_json(value)
                    }
                    Err(message) if !writing => ok_json(
                        state().lock().map(|s| settings_from_bridge(&s)).unwrap_or_else(|_| {
                            json!({ "settings": default_browser_settings(), "desktop_connected": false, "note": message })
                        }),
                    ),
                    Err(message) => err_text(message),
                });
            }
            "tabs" => {
                // list responde da ponte sem desktop; new/close/activate
                // são escrita e exigem o executor Tauri.
                let act = args
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("list")
                    .to_string();
                if !matches!(act.as_str(), "list" | "new" | "close" | "activate" | "switch") {
                    return Err(ToolError::InvalidArgs(format!(
                        "action inválida para tabs: {act} (use list|new|close|activate)"
                    )));
                }
                if act == "list" && !desktop_connected() {
                    return Ok(ok_json(
                        state().lock().map(|s| tabs_from_bridge(&s)).unwrap_or_else(|_| {
                            json!({ "tabs": [], "active": Value::Null, "desktop_connected": false, "note": DESKTOP_OFFLINE_HINT })
                        }),
                    ));
                }
                return Ok(match dispatch(action, args).await {
                    Ok(value) => {
                        remember_tabs(&value);
                        ok_json(value)
                    }
                    Err(message) if act == "list" => ok_json(
                        state().lock().map(|s| tabs_from_bridge(&s)).unwrap_or_else(|_| {
                            json!({ "tabs": [], "active": Value::Null, "desktop_connected": false, "note": message })
                        }),
                    ),
                    Err(message) => err_text(message),
                });
            }
            "handoff" => {
                let timeout_ms = args.get("timeout_ms").and_then(Value::as_u64).unwrap_or(600_000).clamp(1_000, 600_000);
                return Ok(match dispatch_timeout("handoff", args, Duration::from_millis(timeout_ms)).await {
                    Ok(v) => ok_json(v),
                    Err(e) => err_text(e),
                });
            }
            _ => {}
        }

        if action == "upload" {
            // Um ou vários arquivos: lê no Rust, manda base64 pra UI montar File(s).
            let mut raw_paths: Vec<String> = args.get("paths").and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            if let Some(path) = args.get("path").and_then(Value::as_str) {
                raw_paths.insert(0, path.to_string());
            }
            if raw_paths.is_empty() {
                return Err(ToolError::InvalidArgs("path ou paths é obrigatório".to_string()));
            }
            use base64::Engine as _;
            let mut files = Vec::new();
            let mut total = 0usize;
            for raw_path in raw_paths {
                let path = workspace.join(&raw_path);
                let bytes = std::fs::read(&path).map_err(|e| {
                    ToolError::Execution(format!("não consegui ler {}: {e}", path.display()))
                })?;
                total += bytes.len();
                if bytes.len() > 10 * 1024 * 1024 || total > 20 * 1024 * 1024 {
                    return Err(ToolError::InvalidArgs(
                        "upload acima do limite (10MB por arquivo, 20MB total) no navegador nativo".to_string(),
                    ));
                }
                files.push(json!({
                    "filename": path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "upload.bin".to_string()),
                    "content_b64": base64::engine::general_purpose::STANDARD.encode(bytes),
                }));
            }
            args["files"] = json!(files);
            if let Some(obj) = args.as_object_mut() {
                obj.remove("path");
                obj.remove("paths");
            }
        }
        if action == "screenshot" || action == "pdf" {
            let ext = if action == "pdf" { "pdf" } else { "png" };
            let dir = workspace.join(".onethy-browser");
            let _ = std::fs::create_dir_all(&dir);
            let name = args.get("path").and_then(Value::as_str)
                .map(|p| p.rsplit(['/', '\\']).next().unwrap_or("capture").to_string())
                .filter(|n| n.to_ascii_lowercase().ends_with(&format!(".{ext}")))
                .unwrap_or_else(|| format!("{action}-{}.{ext}", now_ms()));
            args["path"] = json!(dir.join(name).display().to_string());
        }
        if action == "navigate" {
            let raw = args.get("url").and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs("url é obrigatória".to_string()))?;
            args["url"] = json!(validate_http_url(raw)?);
        }
        Ok(match dispatch(action, args).await {
            Ok(value) => ok_json(value),
            Err(message) => err_text(message),
        })
    }
}

fn ok_json(value: Value) -> ToolExecutionResult {
    ToolExecutionResult { output: value.to_string(), is_error: false }
}

fn err_text(message: String) -> ToolExecutionResult {
    ToolExecutionResult { output: message, is_error: true }
}

fn har_document(entries: &[Value]) -> Value {
    let har_entries: Vec<Value> = entries.iter().map(|e| {
        let duration = e.get("duration_ms").and_then(Value::as_f64).unwrap_or(0.0);
        json!({
            "startedDateTime": e.get("started_at").cloned().unwrap_or_else(|| json!(chrono::Utc::now().to_rfc3339())),
            "time": duration,
            "request": {
                "method": e.get("method").cloned().unwrap_or_else(|| json!("GET")),
                "url": e.get("url").cloned().unwrap_or_else(|| json!("")),
                "httpVersion": "HTTP/1.1",
                "headers": [], "queryString": [], "cookies": [], "headersSize": -1, "bodySize": -1,
            },
            "response": {
                "status": e.get("status").cloned().unwrap_or_else(|| json!(0)),
                "statusText": e.get("status_text").cloned().unwrap_or_else(|| json!("")),
                "httpVersion": "HTTP/1.1",
                "headers": [], "cookies": [],
                "content": { "size": e.get("size").cloned().unwrap_or_else(|| json!(-1)), "mimeType": e.get("mime").cloned().unwrap_or_else(|| json!("")) },
                "redirectURL": "", "headersSize": -1, "bodySize": -1,
            },
            "cache": {},
            "timings": { "send": 0, "wait": duration, "receive": 0 },
            "_onethy": { "initiator": e.get("initiator").cloned().unwrap_or(Value::Null), "note": "fetch/XHR hook; headers/body omitidos" },
        })
    }).collect();
    json!({
        "log": {
            "version": "1.2",
            "creator": { "name": "OnethyCode native browser", "version": "1" },
            "pages": [],
            "entries": har_entries,
        }
    })
}

fn browser_file(workspace: &std::path::Path, raw: Option<&str>, fallback: &str) -> std::path::PathBuf {
    let dir = workspace.join(".onethy-browser");
    let _ = std::fs::create_dir_all(&dir);
    let name = raw
        .map(|p| p.rsplit(['/', '\\']).next().unwrap_or(fallback).to_string())
        .filter(|n| n.to_ascii_lowercase().ends_with(".png"))
        .unwrap_or_else(|| fallback.to_string());
    dir.join(name)
}

fn decode_png_rgba(path: &std::path::Path) -> Result<(u32, u32, Vec<u8>), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let decoder = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; reader.output_buffer_size().ok_or("PNG grande demais")?];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    buf.truncate(info.buffer_size());
    let (w, h) = (info.width, info.height);
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|g| [*g, *g, *g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        png::ColorType::Indexed => return Err("PNG indexado não suportado no diff".to_string()),
    };
    Ok((w, h, rgba))
}

fn write_png_rgba(path: &std::path::Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(rgba).map_err(|e| e.to_string())
}

async fn screenshot_diff(workspace: &std::path::Path, args: &Value) -> Result<Value, String> {
    let baseline = browser_file(workspace, args.get("baseline").and_then(Value::as_str), "baseline.png");
    let current = browser_file(workspace, args.get("current").and_then(Value::as_str), "current.png");
    let threshold = args.get("threshold").and_then(Value::as_f64).unwrap_or(0.1).clamp(0.0, 1.0);
    if !baseline.exists() {
        dispatch("screenshot", json!({ "path": baseline.display().to_string() })).await?;
        return Ok(json!({
            "baseline_created": true, "baseline": baseline.display().to_string(),
            "matches": Value::Null,
            "note": "baseline criado a partir da aba atual; rode de novo para comparar",
        }));
    }
    if args.get("current").is_none() || !current.exists() {
        dispatch("screenshot", json!({ "path": current.display().to_string() })).await?;
    }
    let (bw, bh, base) = decode_png_rgba(&baseline)?;
    let (cw, ch, cur) = decode_png_rgba(&current)?;
    let width = bw.max(cw);
    let height = bh.max(ch);
    let total = (width as u64) * (height as u64);
    let mut changed = 0u64;
    let mut delta_sum = 0f64;
    let mut diff = vec![0u8; (width as usize) * (height as usize) * 4];
    for y in 0..height {
        for x in 0..width {
            let idx = ((y * width + x) as usize) * 4;
            let bp = if x < bw && y < bh {
                let i = ((y * bw + x) as usize) * 4;
                [base[i], base[i + 1], base[i + 2], base[i + 3]]
            } else { [0, 0, 0, 0] };
            let cp = if x < cw && y < ch {
                let i = ((y * cw + x) as usize) * 4;
                [cur[i], cur[i + 1], cur[i + 2], cur[i + 3]]
            } else { [0, 0, 0, 0] };
            let delta: f64 = (0..4).map(|c| (bp[c] as f64 - cp[c] as f64).abs() / 255.0).sum::<f64>() / 4.0;
            delta_sum += delta;
            if delta > threshold {
                changed += 1;
                diff[idx..idx + 4].copy_from_slice(&[255, 0, 64, 255]);
            } else {
                let gray = ((cp[0] as u16 + cp[1] as u16 + cp[2] as u16) / 3) as u8;
                diff[idx..idx + 4].copy_from_slice(&[gray, gray, gray, 255]);
            }
        }
    }
    let diff_path = browser_file(workspace, args.get("diff_path").and_then(Value::as_str), "diff.png");
    write_png_rgba(&diff_path, width, height, &diff)?;
    let ratio = if total == 0 { 0.0 } else { changed as f64 / total as f64 };
    Ok(json!({
        "matches": changed == 0,
        "baseline": baseline.display().to_string(),
        "current": current.display().to_string(),
        "diff_path": diff_path.display().to_string(),
        "width": width, "height": height,
        "baseline_size": [bw, bh], "current_size": [cw, ch],
        "changed_pixels": changed, "total_pixels": total,
        "changed_ratio": ratio,
        "mean_delta": if total == 0 { 0.0 } else { delta_sum / total as f64 },
        "threshold": threshold,
    }))
}

pub fn register_browser_tools(registry: &mut ToolRegistry) {
    let tools = vec![
        BrowserTool {
            name: "browser_status",
            description: "Status do navegador nativo embutido (desktop conectado, aberto, URL atual).",
            schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_navigate",
            description: "Abre uma URL http/https no navegador nativo. Sem tab usa a aba ativa; new_tab=true cria aba do grupo Agentes; tab ativa/navega naquela aba.",
            schema: json!({
                "type": "object",
                "properties": { "url": { "type": "string" }, "tab": { "type": "integer" }, "new_tab": { "type": "boolean" }, "group": { "type": "string" } },
                "required": ["url"]
            }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_snapshot",
            description: "Outline da página: URL, título, texto e elementos com refs estáveis e12 para click/fill/type. within limita ao seletor; limit limita itens; valores editáveis/senha não são expostos.",
            schema: json!({ "type": "object", "properties": { "within": { "type": "string" }, "limit": { "type": "integer" } } }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_click",
            description: "Clica por ref e12, seletor, texto ou ponto x/y. Falha nomeando o elemento que cobre o alvo, salvo force=true.",
            schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": ["integer", "string"], "description": "ref do snapshot, ex. e12" },
                    "selector": { "type": "string" },
                    "text": { "type": "string" }, "x": { "type": "number" }, "y": { "type": "number" }, "force": { "type": "boolean" }
                }
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_type",
            description: "Preenche/digita num campo da página do navegador nativo (por ref ou seletor). mode=fill substitui o valor; mode=type digita caractere a caractere. submit=true envia Enter depois.",
            schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": ["integer", "string"], "description": "ref do snapshot, ex. e12" },
                    "selector": { "type": "string" },
                    "text": { "type": "string" },
                    "mode": { "type": "string", "enum": ["fill", "type"] },
                    "submit": { "type": "boolean" }
                },
                "required": ["text"]
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_scroll",
            description: "Rola a página do navegador nativo: direction up/down/top/bottom, amount em pixels, ou ref para rolar até o elemento.",
            schema: json!({
                "type": "object",
                "properties": {
                    "direction": { "type": "string", "enum": ["up", "down", "top", "bottom"] },
                    "amount": { "type": "integer" },
                    "ref": { "type": ["integer", "string"], "description": "ref do snapshot, ex. e12" }
                }
            }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_back",
            description: "Volta no histórico do navegador nativo.",
            schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_forward",
            description: "Avança no histórico do navegador nativo.",
            schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_reload",
            description: "Recarrega a página do navegador nativo.",
            schema: json!({ "type": "object", "properties": {} }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_fill",
            description: "Preenche um campo do navegador nativo substituindo o valor (ref ou seletor), disparando input/change.",
            schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": ["integer", "string"], "description": "ref do snapshot, ex. e12" },
                    "selector": { "type": "string" },
                    "text": { "type": "string" },
                    "submit": { "type": "boolean" }
                },
                "required": ["text"]
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_press",
            description: "Pressiona uma tecla no navegador nativo (Enter, Tab, Escape, ArrowDown, etc.), opcionalmente focando um ref/seletor antes.",
            schema: json!({
                "type": "object",
                "properties": {
                    "key": { "type": "string" },
                    "ref": { "type": ["integer", "string"], "description": "ref do snapshot, ex. e12" },
                    "selector": { "type": "string" }
                },
                "required": ["key"]
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_select",
            description: "Seleciona uma opção de um <select> no navegador nativo por valor ou texto visível.",
            schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": ["integer", "string"], "description": "ref do snapshot, ex. e12" },
                    "selector": { "type": "string" },
                    "value": { "type": "string" }
                },
                "required": ["value"]
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_hover",
            description: "Passa o mouse sobre um elemento do navegador nativo (ref, seletor ou texto).",
            schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": ["integer", "string"], "description": "ref do snapshot, ex. e12" },
                    "selector": { "type": "string" },
                    "text": { "type": "string" }
                }
            }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_drag",
            description: "Arrasta de um elemento a outro no navegador nativo (refs do snapshot ou seletores), via eventos HTML5 drag + mouse.",
            schema: json!({
                "type": "object",
                "properties": {
                    "from_ref": { "type": ["integer", "string"] },
                    "to_ref": { "type": ["integer", "string"] },
                    "from_selector": { "type": "string" },
                    "to_selector": { "type": "string" }
                }
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_wait_for",
            description: "Espera no navegador nativo: texto aparecer, seletor existir, ou timeout_ms fixo (máx 20s).",
            schema: json!({
                "type": "object",
                "properties": {
                    "text": { "type": "string" },
                    "selector": { "type": "string" },
                    "timeout_ms": { "type": "integer" }
                }
            }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_dialog",
            description: "Dialogs JS alert/confirm/prompt: mode=status|accept|dismiss|auto_accept|auto_dismiss; prompt_value responde prompt. Hook instalado no início da página; dialog nativo anterior à instalação não é controlável.",
            schema: json!({
                "type": "object",
                "properties": { "mode": { "type": "string", "enum": ["status", "accept", "dismiss", "auto_accept", "auto_dismiss"] }, "prompt_value": { "type": "string" } }
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_upload",
            description: "Envia arquivo(s) do workspace para input[type=file] ou botão associado (ref/seletor; path ou paths; 10MB/arquivo, 20MB total).",
            schema: json!({
                "type": "object",
                "properties": {
                    "ref": { "type": ["integer", "string"], "description": "ref do snapshot, ex. e12" },
                    "selector": { "type": "string" },
                    "path": { "type": "string" }, "paths": { "type": "array", "items": { "type": "string" } }
                }
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_eval",
            description: "Executa JavaScript na página do navegador nativo e retorna o resultado serializado. Controle total da página; requer aprovação.",
            schema: json!({
                "type": "object",
                "properties": { "script": { "type": "string" } },
                "required": ["script"]
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_execute",
            description: "Alias de browser_eval: executa JavaScript na página do navegador nativo. Requer aprovação.",
            schema: json!({
                "type": "object",
                "properties": { "script": { "type": "string" } },
                "required": ["script"]
            }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_tabs",
            description: "Abas do navegador nativo: action=list|new|close|activate; list sem desktop responde da ponte (últimas conhecidas/meta ou vazia, com desktop_connected:false); new/close/activate exigem desktop. new abre aba e navega para url; close/activate usam tab (id da listagem; sem tab, a ativa).",
            schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "new", "close", "activate"] },
                    "url": { "type": "string" },
                    "tab": { "type": "integer" }
                }
            }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_handoff",
            description: "Handoff de verdade: agente pausa (WAIT), banner pede ação humana (login/2FA/pagamento) e só retoma quando o usuário clica Continue; Cancelar retoma a aba. Timeout padrão 10min.",
            schema: json!({ "type": "object", "properties": { "message": { "type": "string" }, "reason": { "type": "string" }, "timeout_ms": { "type": "integer" } } }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_screenshot",
            description: "Screenshot PNG da aba do navegador nativo (Windows/WebView2 CapturePreview), salvo em .onethy-browser/ no workspace; retorna o caminho. Fora do Windows retorna erro claro.",
            schema: json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_screenshot_diff",
            description: "Compara screenshot atual com baseline PNG em .onethy-browser (cria baseline se faltar), retorna changed_pixels/ratio/mean_delta e PNG diff com mudanças em vermelho.",
            schema: json!({ "type": "object", "properties": { "baseline": { "type": "string" }, "current": { "type": "string" }, "diff_path": { "type": "string" }, "threshold": { "type": "number" } } }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_pdf",
            description: "PDF da aba via WebView2 PrintToPdf no Windows, salvo em .onethy-browser. Fora do Windows retorna erro claro.",
            schema: json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_network",
            description: "Captura network via hook fetch/XHR: mode=start|list|stop|clear, exporta HAR redigido (sem headers/body). Não captura documento inicial/imagens/WebSocket como CDP.",
            schema: json!({ "type": "object", "properties": { "mode": { "type": "string", "enum": ["start", "list", "stop", "clear"] }, "export": { "type": "boolean" } } }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_recording",
            description: "Recording da aba como sequência de frames PNG + manifest.json em .onethy-browser/recording-*: mode=start|stop|status, interval_ms e max_frames. Não é vídeo/áudio.",
            schema: json!({ "type": "object", "properties": { "mode": { "type": "string", "enum": ["start", "stop", "status"] }, "interval_ms": { "type": "integer" }, "max_frames": { "type": "integer" } } }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_console",
            description: "Captura console/erros da página via hook: mode=start|list|stop|clear. Sem redação do conteúdo das mensagens.",
            schema: json!({ "type": "object", "properties": { "mode": { "type": "string", "enum": ["start", "list", "stop", "clear"] } } }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_emulate",
            description: "Emulação parcial na página: color_scheme dark|light, geolocation {latitude,longitude}, viewport_width (meta/CSS). User agent nativo não é alterável no WebView.",
            schema: json!({ "type": "object", "properties": {
                "color_scheme": { "type": "string", "enum": ["dark", "light"] },
                "geolocation": { "type": "object", "properties": { "latitude": { "type": "number" }, "longitude": { "type": "number" } } },
                "viewport_width": { "type": "integer" }
            } }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_demonstrate",
            description: "Usuário demonstra um fluxo: mode=start grava cliques/fills/selects/navegações (valores sensíveis redigidos), stop retorna os passos, list/clear consultam.",
            schema: json!({ "type": "object", "properties": { "mode": { "type": "string", "enum": ["start", "list", "stop", "clear"] } } }),
            requires_approval: false,
        },
        BrowserTool {
            name: "browser_settings",
            description: "Lê/altera configurações do navegador nativo (grupo de abas, cursor do agente, agrupamento). Sem args lê — sem desktop responde da ponte (últimas conhecidas ou padrões, com desktop_connected:false); settings={...} grava e exige desktop.",
            schema: json!({ "type": "object", "properties": { "settings": { "type": "object" } } }),
            requires_approval: true,
        },
        BrowserTool {
            name: "browser_webmcp",
            description: "Lista/chama tools WebMCP oferecidas pela própria página, se existirem (action=list|call, name, args). Resultado vem da página, não verificado.",
            schema: json!({ "type": "object", "properties": {
                "action": { "type": "string", "enum": ["list", "call"] },
                "name": { "type": "string" }, "args": { "type": "object" }
            } }),
            requires_approval: true,
        },
    ];
    for tool in tools {
        registry.register(std::sync::Arc::new(tool));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_url_accepts_http_and_bare_domain() {
        assert_eq!(validate_http_url("https://example.com").unwrap(), "https://example.com");
        assert_eq!(validate_http_url("example.com").unwrap(), "https://example.com");
        assert!(validate_http_url("javascript:alert(1)").is_err());
        assert!(validate_http_url("file:///etc/passwd").is_err());
        assert!(validate_http_url("duas palavras").is_err());
    }

    #[tokio::test]
    async fn dispatch_without_desktop_errors_then_queue_roundtrip() {
        // Um teste só: o estado da ponte é global e testes paralelos brigariam.
        if let Ok(mut s) = state().lock() {
            s.last_heartbeat = None;
            s.queue.clear();
            s.waiters.clear();
        }
        let err = dispatch("snapshot", json!({})).await.unwrap_err();
        assert!(err.contains("desktop"), "{err}");

        heartbeat(true, "https://example.com");
        let handle = tokio::spawn(async { dispatch("snapshot", json!({})).await });
        let mut pending = Vec::new();
        for _ in 0..100 {
            pending = take_pending();
            if !pending.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].action, "snapshot");
        assert!(complete(&pending[0].id, Ok(json!({ "title": "Example" }))));
        let result = handle.await.unwrap().unwrap();
        assert_eq!(result["title"], "Example");

        // Claim atômico: dois executores (drawer + painel) disputando o
        // long-poll — só um recebe o comando, o outro recebe vazio.
        let handle = tokio::spawn(async { dispatch("snapshot", json!({})).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let (a, b) = tokio::join!(
            tokio::task::spawn_blocking(take_pending),
            tokio::task::spawn_blocking(take_pending),
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a.len() + b.len(), 1, "comando entregue uma única vez");
        let winner = if a.is_empty() { &b[0] } else { &a[0] };
        assert!(complete(&winner.id, Ok(json!({ "ok": true }))));
        handle.await.unwrap().unwrap();

        // Meta título/favicon por aba aparece no status.
        set_meta(3, "Exemplo", "https://example.com/favicon.ico", "https://example.com");
        assert_eq!(status()["meta"]["3"]["title"], "Exemplo");

        // Executor Rust + ação do usuário na mesma fila (mesmo teste:
        // estado global não pode ser disputado por testes paralelos).
        if let Ok(mut s) = state().lock() {
            s.queue.clear();
            s.waiters.clear();
            s.agent_state = "idle".to_string();
        }
        heartbeat_executor(
            true,
            "https://example.com",
            vec![json!({ "id": 0, "url": "https://example.com", "active": true })],
            Some(json!(0)),
            None,
        );
        assert_eq!(status()["executor"], "desktop-rust");
        assert_eq!(status()["tabs"][0]["id"], 0);
        assert_eq!(status()["active_tab"], 0);

        // Bounds repetidos coalescem: só o último fica na fila.
        assert!(enqueue_ui("ui_bounds", json!({ "tab": 0, "x": 1 })));
        assert!(enqueue_ui("ui_bounds", json!({ "tab": 0, "x": 2 })));
        let pending = take_pending();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].origin, "ui");
        assert_eq!(pending[0].args["x"], 2);

        // Ação do usuário resolve pela mesma fila sem virar RUN.
        let handle = tokio::spawn(async { dispatch_user("navigate", json!({ "url": "https://example.com" })).await });
        let mut pending = Vec::new();
        for _ in 0..100 {
            pending = take_pending();
            if !pending.is_empty() { break; }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].origin, "user");
        assert_eq!(status()["agent_state"], "idle");
        assert!(complete(&pending[0].id, Ok(json!({ "url": "https://example.com", "open": true, "tab": 0 }))));
        assert_eq!(handle.await.unwrap().unwrap()["open"], true);
    }

    #[test]
    fn redact_url_hides_sensitive_query_and_token_path() {
        let out = redact_url("https://example.com/reset/abcdefghijklmnopqrstuvwxyz123456?token=xyzsecret&page=2");
        assert!(!out.contains("xyzsecret"), "{out}");
        assert!(!out.contains("abcdefghijklmnopqrstuvwxyz"), "{out}");
        assert!(out.contains("page=2"), "{out}");
        assert!(out.contains("[redacted]"), "{out}");
    }

    #[test]
    fn settings_and_tabs_read_from_bridge_without_desktop() {
        // Sem heartbeat = desktop fechado: leitura não pode falhar.
        let mut s = BridgeState::default();
        let out = settings_from_bridge(&s);
        assert_eq!(out["desktop_connected"], false);
        assert_eq!(out["settings"]["group"], "Agentes");
        assert_eq!(out["source"], "bridge_defaults");
        assert!(out["note"].as_str().unwrap().contains("desktop"));

        s.settings = json!({ "group": "Pesquisa", "agent_cursor": false });
        let out = settings_from_bridge(&s);
        assert_eq!(out["settings"]["group"], "Pesquisa");
        assert_eq!(out["settings"]["collapse_group"], false);
        assert_eq!(out["source"], "bridge_last_known");

        let out = tabs_from_bridge(&s);
        assert_eq!(out["desktop_connected"], false);
        assert_eq!(out["tabs"].as_array().unwrap().len(), 0);
        assert!(out["note"].as_str().unwrap().contains("desktop"));

        // Meta conhecida vira listagem; ativa é a da URL do heartbeat.
        s.ui_open = true;
        s.ui_url = "https://example.com".to_string();
        s.meta.insert(2, json!({ "title": "Exemplo", "favicon": "", "url": "https://example.com" }));
        s.meta.insert(1, json!({ "title": "Outra", "favicon": "", "url": "https://other.example" }));
        let out = tabs_from_bridge(&s);
        assert_eq!(out["source"], "bridge_meta");
        assert_eq!(out["tabs"][0]["id"], 1);
        assert_eq!(out["tabs"][1]["active"], true);
        assert_eq!(out["active"], 2);

        // Última listagem do desktop tem prioridade sobre o meta.
        s.known_tabs = vec![json!({ "id": 7, "url": "https://a.example", "active": true })];
        s.known_active_tab = Some(json!(7));
        let out = tabs_from_bridge(&s);
        assert_eq!(out["source"], "bridge_last_known");
        assert_eq!(out["tabs"][0]["id"], 7);
        assert_eq!(out["active"], 7);
    }

    #[test]
    fn png_diff_math_and_har_shape() {
        let dir = std::env::temp_dir().join(format!("onethy-diff-test-{}", now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("base.png");
        let cur = dir.join("cur.png");
        write_png_rgba(&base, 2, 1, &[0, 0, 0, 255, 255, 255, 255, 255]).unwrap();
        write_png_rgba(&cur, 2, 1, &[255, 255, 255, 255, 255, 255, 255, 255]).unwrap();
        let (w, h, rgba) = decode_png_rgba(&cur).unwrap();
        assert_eq!((w, h, rgba.len()), (2, 1, 8));
        let har = har_document(&[json!({"method":"GET","url":"https://example.com/?token=[redacted]","status":200,"duration_ms":12.0})]);
        assert_eq!(har["log"]["entries"][0]["response"]["status"], 200);
        let _ = std::fs::remove_dir_all(dir);
    }
    #[test]
    fn user_command_allowlist_and_url_validation() {
        assert!(validate_user_command("navigate", &json!({ "url": "example.com" })).unwrap()["url"]
            .as_str().unwrap().starts_with("https://"));
        assert!(validate_user_command("navigate", &json!({ "url": "javascript:alert(1)" })).is_err());
        assert!(validate_user_command("eval", &json!({ "script": "1" })).is_err());
        assert!(validate_user_command("ui_bounds", &json!({ "tab": 0 })).is_ok());
        assert!(is_ui_action("ui_bounds") && !is_ui_action("navigate"));
        let script = page_script("id-1", "snapshot", &json!({}), "http://127.0.0.1:4097");
        assert!(script.contains("browserPageScript(\"id-1\", \"snapshot\""));
        assert!(script.contains("/api/browser-native/result"));
    }
}
