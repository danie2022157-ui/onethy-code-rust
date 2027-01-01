#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use onethy_core::ssh::SshManager;
use onethy_core::OnethyEngine;
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::Manager;



struct DesktopState {
    server_url: String,
    engine: Arc<OnethyEngine>,
    pending_deep_link: std::sync::Mutex<Option<String>>,
}

#[tauri::command]
fn get_server_url(state: tauri::State<'_, DesktopState>) -> String {
    state.server_url.clone()
}

#[tauri::command]
async fn pick_directory() -> Option<String> {
    tokio::task::spawn_blocking(|| {
        #[cfg(windows)]
        {
            let script = "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; $d.ShowNewFolderButton = $true; if ($d.ShowDialog() -eq 'OK') { Write-Output $d.SelectedPath }";
            let out = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-STA", "-Command", script])
                .output()
                .ok()?;
            let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return (!path.is_empty()).then_some(path);
        }
        #[cfg(not(windows))]
        {
            None
        }
    })
    .await
    .ok()
    .flatten()
}

#[tauri::command]
async fn pick_files() -> Vec<String> {
    tokio::task::spawn_blocking(|| {
        #[cfg(windows)]
        {
            let script = "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Multiselect = $true; if ($d.ShowDialog() -eq 'OK') { $d.FileNames | ForEach-Object { Write-Output $_ } }";
            let Ok(out) = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-STA", "-Command", script])
                .output()
            else {
                return Vec::new();
            };
            return String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();
        }
        #[cfg(not(windows))]
        {
            Vec::new()
        }
    })
    .await
    .unwrap_or_default()
}

#[tauri::command]
fn open_path(path: String, app: Option<String>) -> bool {
    #[cfg(windows)]
    {
        let prog = match app.as_deref().unwrap_or("explorer") {
            "vscode" | "code" => "code",
            "cursor" => "cursor",
            "terminal" | "wt" => "wt.exe",
            _ => "explorer.exe",
        };
        let mut cmd = std::process::Command::new(prog);
        if prog == "wt.exe" {
            cmd.args(["-d", &path]);
        } else {
            cmd.arg(&path);
        }
        return cmd.spawn().is_ok();
    }
    #[cfg(not(windows))]
    {
        let _ = app;
        std::process::Command::new("xdg-open")
            .arg(&path)
            .spawn()
            .is_ok()
    }
}

#[tauri::command]
fn reveal_path(path: String) -> bool {
    #[cfg(windows)]
    {
        std::process::Command::new("explorer.exe")
            .arg(format!("/select,{path}"))
            .spawn()
            .is_ok()
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open")
            .arg(&path)
            .spawn()
            .is_ok()
    }
}

#[tauri::command]
fn open_external(url: String) -> bool {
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
    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open")
            .arg(trimmed)
            .spawn()
            .is_ok()
    }
}

#[tauri::command]
fn read_logs(
    source: Option<String>,
    level: Option<String>,
    search: Option<String>,
    lines: Option<usize>,
) -> Value {
    let (file, items) = onethy_core::logging::hub().read(
        source.as_deref(),
        level.as_deref(),
        search.as_deref(),
        lines.unwrap_or(250),
    );
    json!({ "file": file, "lines": items })
}

#[tauri::command]
fn export_debug_logs() -> Result<String, String> {
    onethy_core::logging::hub().export_bundle()
}

#[tauri::command]
fn ssh_list_hosts() -> Vec<Value> {
    SshManager::list_hosts()
}

#[tauri::command]
fn ssh_list_tunnels(state: tauri::State<'_, DesktopState>) -> Vec<Value> {
    state.engine.ssh().list_tunnels()
}

#[tauri::command]
async fn ssh_connect(
    state: tauri::State<'_, DesktopState>,
    host: String,
    remote_port: Option<u16>,
    local_port: Option<u16>,
) -> Result<Value, String> {
    state
        .engine
        .ssh()
        .connect(&host, remote_port.unwrap_or(4096), local_port)
        .await
}

#[tauri::command]
async fn ssh_disconnect(state: tauri::State<'_, DesktopState>, id: String) -> Result<bool, String> {
    Ok(state.engine.ssh().disconnect(&id).await)
}

#[tauri::command]
async fn check_updates() -> Value {
    onethy_core::v2_engine::check_github_updates_v2().await
}


#[tauri::command]
fn daemon_service_status() -> Value {
    json!({
        "serviceFile": onethy_core::daemon::service_file_path().display().to_string(),
        "elected": onethy_core::daemon::read_service_record(),
    })
}

#[tauri::command]
fn send_notification(title: String, body: String) -> bool {
    onethy_core::v2_engine::send_native_notification_v2(&title, &body)
}

#[tauri::command]
fn register_deep_link() -> bool {
    onethy_core::v2_engine::register_deep_link_v2(None)
}

#[tauri::command]
fn take_pending_deep_link(state: tauri::State<'_, DesktopState>) -> Option<String> {
    state.pending_deep_link.lock().ok()?.take()
}

#[tauri::command]
async fn download_update() -> Result<Value, String> {
    onethy_core::v2_engine::download_github_update_v2().await
}

#[tauri::command]
async fn apply_update(restart: Option<bool>) -> Result<Value, String> {
    onethy_core::v2_engine::apply_github_update_v2(restart.unwrap_or(true)).await
}

fn invalidate_stale_webview_cache_if_needed() {
    #[cfg(windows)]
    {
        let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") else {
            return;
        };
        let profile_root = std::path::PathBuf::from(local_app_data).join("com.onethycode.desktop");
        let eb_default = profile_root.join("EBWebView").join("Default");
        if !eb_default.is_dir() {
            return;
        }
        let web_ui_sig = onethy_server::v2_routes::resolve_web_ui_dir()
            .and_then(|d| std::fs::read_to_string(d.join("index.html")).ok())
            .map(|html| {
                let mut h: u64 = 14695981039346656037;
                for b in html.as_bytes() {
                    h ^= *b as u64;
                    h = h.wrapping_mul(1099511628211);
                }
                format!("{}-{}-{h:016x}", env!("CARGO_PKG_VERSION"), html.len())
            })
            .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());

        let stamp_path = profile_root.join(".web-ui-cache-stamp");
        let prev = std::fs::read_to_string(&stamp_path).unwrap_or_default();
        if prev.trim() == web_ui_sig {
            return;
        }
        // Only remove WebView2 HTTP cache and Service Worker cache so stale
        // index.html / hashed asset references from an older release cannot
        // cause a white screen, while preserving Local Storage, IndexedDB,
        // cookies and user settings.
        for sub in ["Cache", "Code Cache", "Service Worker", "CacheStorage"] {
            let dir = eb_default.join(sub);
            if dir.exists() {
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
        let _ = std::fs::write(&stamp_path, web_ui_sig);
    }
}

fn main() {
    onethy_core::logging::init_logging("desktop");
    invalidate_stale_webview_cache_if_needed();
    let initial_deep_link = std::env::args().find(|a| a.starts_with("onethycode://"));

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start tokio runtime");

    let engine = OnethyEngine::open_default().expect("failed to open OnethyCode engine");
    {
        let _runtime_guard = runtime.enter();
        engine.refresh_catalog_background();
    }
    // Dev (onethydev): porta fixa pedida (4097) sem fallback silencioso,
    // dados/perfil dev via ONETHY_DATA_DIR, sem registrar deep link nem
    // daemon de produção. Produção segue 4096 com fallback aleatório.
    let dev_mode = std::env::var_os("ONETHY_DEV_MODE").is_some();
    let requested_port = std::env::var("ONETHY_DESKTOP_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok());
    let primary_addr = SocketAddr::new(
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        requested_port.unwrap_or(4096),
    );
    let fallback_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

    let (addr, _handle) = runtime
        .block_on(async {
            match onethy_server::spawn_background(Arc::clone(&engine), primary_addr).await {
                Ok(ok) => Ok(ok),
                Err(err) if requested_port.is_some() => Err(err),
                Err(_) => onethy_server::spawn_background(Arc::clone(&engine), fallback_addr).await,
            }
        })
        .expect("failed to bind embedded OnethyCode HTTP server");

    let server_url = format!("http://{addr}");
    std::env::set_var("ONETHY_CODEMODE_URL", &server_url);
    if !dev_mode {
        let _ = onethy_core::daemon::write_service_record(&addr.ip().to_string(), addr.port());
    }

    // Ponte de invoke pro frame principal mesmo após o redirect pra
    // origem remota (127.0.0.1), onde window.__TAURI__ pode não
    // existir. O painel Navegador (iframe mesma origem) lê esta
    // função do parent. Lazy: __TAURI_INTERNALS__.invoke só existe
    // depois dos scripts de inicialização do Tauri.
    const BRIDGE_SCRIPT: &str = "window.__ONETHY_DESKTOP__ = true;\
         window.__ONETHY_TAURI_INVOKE__ = function (cmd, args) {\
           var label = window.__TAURI_INTERNALS__.metadata\
             && window.__TAURI_INTERNALS__.metadata.currentWebview\
             && window.__TAURI_INTERNALS__.metadata.currentWebview.label;\
           if (label && label !== 'main') {\
             return Promise.reject(new Error('invoke indisponivel nesta webview'));\
           }\
           return window.__TAURI_INTERNALS__.invoke(cmd, args);\
         };";
    let bridge_server_url = server_url.clone();
    tauri::Builder::default()
        .append_invoke_initialization_script(BRIDGE_SCRIPT)
        // Caminho alternativo: se o init script não for aplicado na
        // origem remota, injeta a ponte via eval no frame principal
        // quando a janela main carrega a origem do servidor local.
        .on_page_load(move |webview, payload| {
            if webview.label() != "main" {
                return;
            }
            let url = payload.url();
            let on_server = url.origin().ascii_serialization() == bridge_server_url;
            if on_server {
                let _ = webview.eval(BRIDGE_SCRIPT);
            }
        })
        .manage(DesktopState {
            server_url,
            engine,
            pending_deep_link: std::sync::Mutex::new(initial_deep_link),
        })
        .setup(|app| {
            // Executor do navegador no processo desktop: heartbeat +
            // fila da ponte, sem depender de global JS no painel.

            if std::env::var_os("ONETHY_DEV_MODE").is_none() {
                let _ = onethy_core::v2_engine::register_deep_link_v2(None);
            }

            let open_item = MenuItem::with_id(app, "open", "Abrir OnethyCode", true, None::<&str>)?;
            let updates_item =
                MenuItem::with_id(app, "updates", "Verificar atualizacoes", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Sair", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&open_item, &updates_item, &quit_item])?;

            let mut tray_builder = TrayIconBuilder::new()
                .menu(&menu)
                .tooltip("OnethyCode")
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => {
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.show();
                            let _ = window.unminimize();
                            let _ = window.set_focus();
                        }
                    }
                    "updates" => {
                        tauri::async_runtime::spawn(async {
                            let info = onethy_core::v2_engine::check_github_updates_v2().await;
                            let avail = info
                                .get("updateAvailable")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            if avail {
                                let latest =
                                    info.get("latest").and_then(Value::as_str).unwrap_or("");
                                let _ = onethy_core::v2_engine::send_native_notification_v2(
                                    "OnethyCode",
                                    &format!("Nova versao disponivel: v{latest}"),
                                );
                            } else {
                                let _ = onethy_core::v2_engine::send_native_notification_v2(
                                    "OnethyCode",
                                    "Voce ja esta na versao mais recente.",
                                );
                            }
                        });
                    }
                    "quit" => {
                        onethy_core::daemon::clear_service_record_if_owner();
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        if let Some(window) = tray.app_handle().get_webview_window("main") {
                            let _ = window.show();
                            let _ = window.unminimize();
                            let _ = window.set_focus();
                        }
                    }
                });

            if let Some(icon) = app.default_window_icon() {
                tray_builder = tray_builder.icon(icon.clone());
            }
            let _ = tray_builder.build(app)?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_server_url,
            pick_directory,
            pick_files,
            open_path,
            reveal_path,
            open_external,
            read_logs,
            export_debug_logs,
            ssh_list_hosts,
            ssh_list_tunnels,
            ssh_connect,
            ssh_disconnect,
            check_updates,
            download_update,
            apply_update,
            daemon_service_status,
            send_notification,
            register_deep_link,
            take_pending_deep_link,
        ])
        .run(tauri::generate_context!())
        .expect("error while running OnethyCode Tauri application");
}
