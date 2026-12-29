//! Executor do navegador nativo no processo desktop Rust.
//!
//! Diagnóstico 2026-12-29: nenhum global Tauri (`__TAURI__`,
//! `__ONETHY_TAURI_INVOKE__`, `isTauri`) chega ao iframe do painel —
//! depender de ponte JS é caminho morto. Então quem executa a fila da
//! ponte é este processo: heartbeat POST a cada 3s + long-poll GET
//! pending, comandos executados direto nos WebViews filhos gerenciados
//! aqui (criar/navegar/abas/screenshot/pdf/zoom/show/close na thread
//! principal via `run_on_main_thread`), ações de página via
//! `webview.eval` do script estruturado (que posta o resultado na rota
//! result). O painel só mostra estado e manda ações do usuário pela
//! mesma fila (origin="user"/"ui").

use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

#[derive(Clone)]
struct TabState {
    url: String,
    title: String,
    owner: String,
    group: String,
    zoom: f64,
    open: bool,
}

struct Registry {
    tabs: HashMap<u32, TabState>,
    active: Option<u32>,
    next_id: u32,
    bounds: (f64, f64, f64, f64),
    visible: bool,
    event_seq: u64,
    last_event: Option<Value>,
    popups: Vec<String>,
    settings: Option<Value>,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            tabs: HashMap::new(),
            active: None,
            next_id: 0,
            bounds: (0.0, 0.0, 900.0, 650.0),
            visible: false,
            event_seq: 0,
            last_event: None,
            popups: Vec::new(),
            settings: None,
        }
    }
}

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Registry::default()))
}

fn with_registry<T>(f: impl FnOnce(&mut Registry) -> T) -> T {
    let mut guard = registry().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

/// Eventos vindos dos handlers do WebView filho (main.rs).
pub fn note_navigation(tab: u32, url: &str) {
    with_registry(|r| {
        if let Some(state) = r.tabs.get_mut(&tab) {
            state.url = url.to_string();
            state.open = true;
        }
    });
}

pub fn note_title(tab: u32, title: &str) {
    with_registry(|r| {
        if let Some(state) = r.tabs.get_mut(&tab) {
            state.title = title.to_string();
        }
    });
}

pub fn note_event(mut payload: Value) {
    with_registry(|r| {
        r.event_seq += 1;
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("seq".to_string(), json!(r.event_seq));
        }
        r.last_event = Some(payload);
    });
}

pub fn queue_popup(url: String) {
    with_registry(|r| r.popups.push(url));
}

fn tabs_json(r: &Registry) -> Vec<Value> {
    let mut ids: Vec<u32> = r.tabs.keys().copied().collect();
    ids.sort_unstable();
    ids.iter()
        .map(|id| {
            let tab = &r.tabs[id];
            json!({
                "id": id,
                "url": tab.url,
                "title": if tab.title.is_empty() { tab.url.clone() } else { tab.title.clone() },
                "owner": tab.owner,
                "group": tab.group,
                "zoom": tab.zoom,
                "open": tab.open,
                "active": r.active == Some(*id),
            })
        })
        .collect()
}

fn heartbeat_body() -> Value {
    with_registry(|r| {
        let active = r.active.and_then(|id| r.tabs.get(&id));
        json!({
            "open": active.map(|t| t.open).unwrap_or(false),
            "url": active.map(|t| t.url.clone()).unwrap_or_default(),
            "executor": "desktop-rust",
            "tabs": tabs_json(r),
            "active_tab": r.active,
            "browser_event": r.last_event,
        })
    })
}

// --- Cliente HTTP mínimo pra ponte local (127.0.0.1, sem dependência) ---

fn http_json(
    server_url: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
    timeout: Duration,
) -> Option<Value> {
    let authority = server_url
        .trim_start_matches("http://")
        .trim_end_matches('/');
    let mut stream = std::net::TcpStream::connect(authority).ok()?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let payload = body.map(|b| b.to_string()).unwrap_or_default();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nhost: {authority}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
        payload.len()
    );
    stream.write_all(request.as_bytes()).ok()?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).ok()?;
    let text = String::from_utf8_lossy(&raw);
    let (head, mut body_text) = text.split_once("\r\n\r\n")?;
    if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        body_text = Box::leak(decode_chunked(body_text).into_boxed_str());
    }
    serde_json::from_str(body_text.trim()).ok()
}

fn decode_chunked(raw: &str) -> String {
    let mut out = String::new();
    let mut rest = raw;
    loop {
        let Some((size_line, after)) = rest.split_once("\r\n") else {
            break;
        };
        let Ok(size) = usize::from_str_radix(size_line.trim(), 16) else {
            break;
        };
        if size == 0 || after.len() < size {
            break;
        }
        out.push_str(&after[..size]);
        rest = after[size..].strip_prefix("\r\n").unwrap_or(&after[size..]);
    }
    out
}

fn post_result(server_url: &str, id: &str, result: Result<Value, String>) {
    let body = match result {
        Ok(output) => json!({ "id": id, "ok": true, "output": output }),
        Err(error) => json!({ "id": id, "ok": false, "error": error }),
    };
    let _ = http_json(
        server_url,
        "POST",
        "/api/browser-native/result",
        Some(&body),
        Duration::from_secs(5),
    );
}

/// Roda na thread principal do Tauri (criar/mover WebView filho exige)
/// e espera o resultado com timeout.
fn run_main<T: Send + 'static>(
    app: &tauri::AppHandle,
    f: impl FnOnce(tauri::AppHandle) -> T + Send + 'static,
) -> Result<T, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let _ = tx.send(f(handle));
    })
    .map_err(|e| e.to_string())?;
    rx.recv_timeout(Duration::from_secs(15))
        .map_err(|_| "timeout na thread principal do desktop".to_string())
}

fn alloc_tab(r: &mut Registry, owner: &str, group: &str) -> u32 {
    let id = r.next_id;
    r.next_id += 1;
    r.tabs.insert(
        id,
        TabState {
            url: String::new(),
            title: String::new(),
            owner: owner.to_string(),
            group: group.to_string(),
            zoom: 1.0,
            open: false,
        },
    );
    id
}

fn show_only_active(app: &tauri::AppHandle) {
    let (active, bounds, visible, ids) = with_registry(|r| {
        (
            r.active,
            r.bounds,
            r.visible,
            r.tabs.keys().copied().collect::<Vec<_>>(),
        )
    });
    let _ = run_main(app, move |app| {
        for id in ids {
            if Some(id) == active && visible {
                crate::bounds_tab(&app, Some(id), bounds.0, bounds.1, bounds.2, bounds.3);
                crate::show_tab(&app, Some(id), true);
            } else {
                crate::show_tab(&app, Some(id), false);
            }
        }
    });
}

/// Garante WebView da aba ativa aberto em `url` (cria ou navega),
/// sempre com os bounds atuais do stage.
fn open_or_navigate(app: &tauri::AppHandle, tab: u32, url: &str) -> Result<(), String> {
    let bounds = with_registry(|r| r.bounds);
    let url_owned = url.to_string();
    let result = run_main(app, move |app| {
        if crate::navigate_tab(&app, Some(tab), &url_owned).unwrap_or(false) {
            crate::bounds_tab(&app, Some(tab), bounds.0, bounds.1, bounds.2, bounds.3);
            Ok(())
        } else {
            crate::open_tab(
                &app,
                &url_owned,
                bounds.0,
                bounds.1,
                bounds.2,
                bounds.3,
                Some(tab),
            )
            .map(|_| ())
        }
    })?;
    result?;
    with_registry(|r| {
        if let Some(state) = r.tabs.get_mut(&tab) {
            state.url = url.to_string();
            state.open = true;
        }
        r.active = Some(tab);
        r.visible = true;
    });
    show_only_active(app);
    Ok(())
}

fn activate_tab(app: &tauri::AppHandle, tab: u32) -> Result<(), String> {
    let (url, open) = with_registry(|r| {
        r.active = Some(tab);
        r.visible = true;
        r.tabs
            .get(&tab)
            .map(|t| (t.url.clone(), t.open))
            .unwrap_or_default()
    });
    if !open && !url.is_empty() && url != "about:blank" {
        return open_or_navigate(app, tab, &url);
    }
    show_only_active(app);
    Ok(())
}

fn close_tab_exec(app: &tauri::AppHandle, tab: u32) {
    let _ = run_main(app, move |app| crate::close_tab(&app, Some(tab)));
    let next = with_registry(|r| {
        r.tabs.remove(&tab);
        if r.active == Some(tab) {
            r.active = r.tabs.keys().max().copied();
        }
        r.active
    });
    if let Some(next) = next {
        let _ = activate_tab(app, next);
    }
}

fn tabs_result() -> Value {
    with_registry(|r| json!({ "tabs": tabs_json(r), "active": r.active, "handoff": Value::Null }))
}

fn settings_file(app: &tauri::AppHandle) -> Option<std::path::PathBuf> {
    crate::browser_profile_dir(app)
        .and_then(|dir| dir.parent().map(|p| p.join("browser-settings.json")))
}

fn load_settings(app: &tauri::AppHandle) -> Value {
    let cached = with_registry(|r| r.settings.clone());
    if let Some(settings) = cached {
        return settings;
    }
    let from_disk = settings_file(app)
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or_else(|| json!({}));
    with_registry(|r| r.settings = Some(from_disk.clone()));
    from_disk
}

fn execute(app: &tauri::AppHandle, server_url: &str, cmd: &Value) {
    let id = cmd
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let action = cmd
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let args = cmd.get("args").cloned().unwrap_or_else(|| json!({}));
    let origin = cmd.get("origin").and_then(Value::as_str).unwrap_or("agent");
    eprintln!("[browser] executor: {action} (origin={origin})");

    let done = |result: Result<Value, String>| {
        match &result {
            Ok(_) => eprintln!("[browser] executor: {action} ok"),
            Err(err) => eprintln!("[browser] executor: {action} erro: {err}"),
        }
        post_result(server_url, &id, result);
    };

    match action.as_str() {
        "ui_bounds" => {
            let bounds = (
                args.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                args.get("y").and_then(Value::as_f64).unwrap_or(0.0),
                args.get("width").and_then(Value::as_f64).unwrap_or(900.0),
                args.get("height").and_then(Value::as_f64).unwrap_or(650.0),
            );
            let visible = args
                .get("visible")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            with_registry(|r| {
                r.bounds = bounds;
                r.visible = visible;
            });
            show_only_active(app);
            done(Ok(json!({ "ok": true })));
        }
        "ui_show" => {
            let visible = args.get("visible").and_then(Value::as_bool).unwrap_or(true);
            with_registry(|r| r.visible = visible);
            show_only_active(app);
            done(Ok(json!({ "ok": true })));
        }
        "ui_hide_all" => {
            with_registry(|r| r.visible = false);
            show_only_active(app);
            done(Ok(json!({ "ok": true })));
        }
        "set_permissions" => {
            let allowed = args.get("allowed").cloned().unwrap_or_else(|| json!({}));
            crate::apply_permissions(&allowed);
            done(Ok(json!({ "ok": true })));
        }
        "navigate" => {
            let url = args
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("about:blank")
                .to_string();
            if let (Some(x), Some(y), Some(w), Some(h)) = (
                args.get("x").and_then(Value::as_f64),
                args.get("y").and_then(Value::as_f64),
                args.get("width").and_then(Value::as_f64),
                args.get("height").and_then(Value::as_f64),
            ) {
                with_registry(|r| r.bounds = (x, y, w, h));
            }
            let owner = args.get("owner").and_then(Value::as_str).unwrap_or("agent");
            let group = args
                .get("group")
                .and_then(Value::as_str)
                .unwrap_or("Agentes");
            let tab = if args
                .get("new_tab")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                with_registry(|r| alloc_tab(r, owner, group))
            } else if let Some(tab) = args.get("tab").and_then(Value::as_u64) {
                let tab = tab as u32;
                with_registry(|r| {
                    r.next_id = r.next_id.max(tab + 1);
                    r.tabs.entry(tab).or_insert_with(|| TabState {
                        url: String::new(),
                        title: String::new(),
                        owner: owner.to_string(),
                        group: group.to_string(),
                        zoom: 1.0,
                        open: false,
                    });
                });
                tab
            } else {
                with_registry(|r| match r.active {
                    Some(active) => active,
                    None => alloc_tab(r, owner, group),
                })
            };
            match open_or_navigate(app, tab, &url) {
                Ok(()) => {
                    std::thread::sleep(Duration::from_millis(900));
                    let current = with_registry(|r| {
                        r.tabs
                            .get(&tab)
                            .map(|t| t.url.clone())
                            .unwrap_or_else(|| url.clone())
                    });
                    done(Ok(json!({ "url": current, "open": true, "tab": tab })));
                }
                Err(err) => done(Err(err)),
            }
        }
        "tabs" => {
            let act = args.get("action").and_then(Value::as_str).unwrap_or("list");
            let result = (|| -> Result<Value, String> {
                match act {
                    "new" => {
                        let owner = args.get("owner").and_then(Value::as_str).unwrap_or("agent");
                        let group = args
                            .get("group")
                            .and_then(Value::as_str)
                            .unwrap_or("Agentes");
                        let tab = with_registry(|r| alloc_tab(r, owner, group));
                        let url = args
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or("about:blank");
                        if url != "about:blank" {
                            open_or_navigate(app, tab, url)?;
                            std::thread::sleep(Duration::from_millis(900));
                        } else {
                            with_registry(|r| {
                                r.active = Some(tab);
                                if let Some(state) = r.tabs.get_mut(&tab) {
                                    state.url = "about:blank".to_string();
                                }
                            });
                            show_only_active(app);
                        }
                    }
                    "close" => {
                        let tab = args
                            .get("tab")
                            .and_then(Value::as_u64)
                            .map(|t| t as u32)
                            .or_else(|| with_registry(|r| r.active));
                        if let Some(tab) = tab {
                            close_tab_exec(app, tab);
                        }
                    }
                    "activate" | "switch" => {
                        if let Some(tab) = args.get("tab").and_then(Value::as_u64) {
                            activate_tab(app, tab as u32)?;
                        }
                    }
                    _ => {}
                }
                Ok(tabs_result())
            })();
            done(result);
        }
        "back" | "forward" | "reload" => {
            let script = match action.as_str() {
                "back" => "history.back()",
                "forward" => "history.forward()",
                _ => "location.reload()",
            };
            let tab = with_registry(|r| r.active);
            let script = script.to_string();
            let _ = run_main(app, move |app| crate::eval_tab(&app, tab, &script));
            std::thread::sleep(Duration::from_millis(700));
            let (url, title) = with_registry(|r| {
                r.active
                    .and_then(|id| r.tabs.get(&id))
                    .map(|t| (t.url.clone(), t.title.clone()))
                    .unwrap_or_default()
            });
            done(Ok(json!({ "url": url, "title": title })));
        }
        "zoom" => {
            let scale = args.get("scale").and_then(Value::as_f64).unwrap_or(1.0);
            let tab = args
                .get("tab")
                .and_then(Value::as_u64)
                .map(|t| t as u32)
                .or_else(|| with_registry(|r| r.active));
            let ok = run_main(app, move |app| crate::zoom_tab(&app, tab, scale)).unwrap_or(false);
            if let Some(tab) = tab {
                with_registry(|r| {
                    if let Some(state) = r.tabs.get_mut(&tab) {
                        state.zoom = scale;
                    }
                });
            }
            done(Ok(json!({ "ok": ok, "scale": scale })));
        }
        "screenshot" | "pdf" => {
            let tab = with_registry(|r| r.active);
            let is_open = tab
                .and_then(|id| with_registry(|r| r.tabs.get(&id).map(|t| t.open)))
                .unwrap_or(false);
            if !is_open {
                done(Err(
                    "navegador nativo fechado: use browser_navigate primeiro".to_string(),
                ));
                return;
            }
            let path = args
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or(if action == "pdf" {
                    "page.pdf"
                } else {
                    "screenshot.png"
                })
                .to_string();
            if action == "screenshot" {
                let _ = run_main(app, move |app| {
                    crate::eval_tab(
                        &app,
                        tab,
                        "document.getElementById('__onethy_cursor')?.remove()",
                    )
                });
            }
            let app_clone = app.clone();
            let path_clone = path.clone();
            let is_pdf = action == "pdf";
            let result = tauri::async_runtime::block_on(async move {
                if is_pdf {
                    crate::pdf_tab(&app_clone, tab, &path_clone).await
                } else {
                    crate::screenshot_tab(&app_clone, tab, &path_clone).await
                }
            });
            let url = with_registry(|r| {
                r.active
                    .and_then(|id| r.tabs.get(&id))
                    .map(|t| t.url.clone())
                    .unwrap_or_default()
            });
            done(result.map(|path| json!({ "path": path, "url": url })));
        }
        "handoff" => {
            // Não completa: a ponte marcou WAIT; só Continue/Cancelar do
            // usuário no painel libera o agente (timeout na ponte).
            eprintln!("[browser] executor: handoff aguardando Continue do usuário");
        }
        "settings" => {
            let mut current = load_settings(app);
            if let Some(patch) = args.get("settings").filter(|v| v.is_object()) {
                if let (Some(dst), Some(src)) = (current.as_object_mut(), patch.as_object()) {
                    for (key, value) in src {
                        dst.insert(key.clone(), value.clone());
                    }
                }
                with_registry(|r| r.settings = Some(current.clone()));
                if let Some(path) = settings_file(app) {
                    let _ = std::fs::write(path, current.to_string());
                }
            }
            let mut merged =
                json!({ "group": "Agentes", "agent_cursor": true, "collapse_group": false });
            if let (Some(dst), Some(src)) = (merged.as_object_mut(), current.as_object()) {
                for (key, value) in src {
                    dst.insert(key.clone(), value.clone());
                }
            }
            done(Ok(json!({ "settings": merged })));
        }
        _ => {
            // Ações de página: script estruturado posta o resultado sozinho.
            let tab = with_registry(|r| r.active);
            let is_open = tab
                .and_then(|id| with_registry(|r| r.tabs.get(&id).map(|t| t.open)))
                .unwrap_or(false);
            if !is_open {
                done(Err(
                    "navegador nativo fechado: use browser_navigate primeiro (abre o painel)"
                        .to_string(),
                ));
                return;
            }
            let script = onethy_tools::browser_bridge::page_script(&id, &action, &args, server_url);
            let eval_result = run_main(app, move |app| crate::eval_tab(&app, tab, &script));
            match eval_result {
                Ok(Ok(true)) => eprintln!("[browser] executor: {action} injetado na página"),
                Ok(Ok(false)) => done(Err("aba do navegador nativo não encontrada".to_string())),
                Ok(Err(err)) => done(Err(err)),
                Err(err) => done(Err(err)),
            }
        }
    }
}

fn drain_popups(app: &tauri::AppHandle) {
    let popups = with_registry(|r| std::mem::take(&mut r.popups));
    for url in popups {
        eprintln!("[browser] executor: popup vira aba nova: {url}");
        let tab = with_registry(|r| alloc_tab(r, "agent", "Agentes"));
        let _ = open_or_navigate(app, tab, &url);
    }
}

/// Sobe heartbeat (3s) + long-poll da fila. Chamado no setup do Tauri.
pub fn spawn(app: tauri::AppHandle, server_url: String) {
    {
        let server_url = server_url.clone();
        std::thread::spawn(move || {
            let mut connected = false;
            loop {
                let body = heartbeat_body();
                let ok = http_json(
                    &server_url,
                    "POST",
                    "/api/browser-native/heartbeat",
                    Some(&body),
                    Duration::from_secs(5),
                )
                .is_some();
                if ok && !connected {
                    connected = true;
                    eprintln!("[browser] browser executor connected to bridge ({server_url})");
                } else if !ok && connected {
                    connected = false;
                    eprintln!("[browser] browser executor perdeu a ponte ({server_url})");
                }
                std::thread::sleep(Duration::from_secs(3));
            }
        });
    }
    std::thread::spawn(move || loop {
        drain_popups(&app);
        match http_json(
            &server_url,
            "GET",
            "/api/browser-native/pending",
            None,
            Duration::from_secs(25),
        ) {
            Some(data) => {
                if let Some(commands) = data.get("commands").and_then(Value::as_array) {
                    for cmd in commands {
                        execute(&app, &server_url, cmd);
                    }
                }
            }
            None => std::thread::sleep(Duration::from_secs(2)),
        }
    });
}
