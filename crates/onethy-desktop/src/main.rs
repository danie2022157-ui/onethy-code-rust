#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use onethy_core::ssh::SshManager;
use onethy_core::OnethyEngine;
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager};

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
        std::process::Command::new("xdg-open").arg(&path).spawn().is_ok()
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
        std::process::Command::new("xdg-open").arg(&path).spawn().is_ok()
    }
}

#[tauri::command]
fn open_external(url: String) -> bool {
    if !(url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:")) {
        return false;
    }
    #[cfg(windows)]
    {
        std::process::Command::new("cmd.exe")
            .args(["/C", "start", "", &url])
            .spawn()
            .is_ok()
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open").arg(&url).spawn().is_ok()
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
async fn browser_status(state: tauri::State<'_, DesktopState>) -> Result<Value, String> {
    Ok(state.engine.browser_status())
}

// --- Navegador nativo completo: abas (child WebViews), perfil persistente,
// downloads, zoom e eventos de navegação. JS é só a casca da UI. ---

fn browser_tab_label(tab: Option<u32>) -> String {
    format!("native-browser-{}", tab.unwrap_or(0))
}

fn browser_profile_dir(app: &tauri::AppHandle) -> Option<std::path::PathBuf> {
    // Perfil persistente: cookies/logins sobrevivem a fechar/abrir o app.
    // Windows: %APPDATA%\<bundle>\browser-profile · macOS: ~/Library/Application
    // Support/<bundle>/browser-profile · Linux: ~/.local/share/<bundle>/browser-profile
    let dir = app.path().app_data_dir().ok()?.join("browser-profile");
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

fn browser_download_dir(app: &tauri::AppHandle) -> std::path::PathBuf {
    if let Ok(dir) = app.path().download_dir() {
        return dir;
    }
    app.path()
        .home_dir()
        .map(|h| h.join("Downloads"))
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
}

fn emit_browser_event(app: &tauri::AppHandle, payload: Value) {
    let _ = app.emit("browser-native-event", payload);
}

/// Permissões liberadas pelo usuário por origem: { "https://site": ["camera"] }.
/// A UI sincroniza via browser_native_set_permissions; padrão é negar tudo.
fn allowed_permissions() -> &'static std::sync::Mutex<std::collections::HashMap<String, Vec<String>>> {
    static ALLOWED: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, Vec<String>>>,
    > = std::sync::OnceLock::new();
    ALLOWED.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

#[tauri::command]
fn browser_native_set_permissions(allowed: Value) -> bool {
    let mut map = std::collections::HashMap::new();
    if let Some(obj) = allowed.as_object() {
        for (origin, kinds) in obj {
            let list: Vec<String> = kinds
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            map.insert(origin.clone(), list);
        }
    }
    if let Ok(mut guard) = allowed_permissions().lock() {
        *guard = map;
        return true;
    }
    false
}

fn permission_allowed(origin: &str, kind: &str) -> bool {
    allowed_permissions()
        .lock()
        .map(|m| m.get(origin).map(|v| v.iter().any(|k| k == kind)).unwrap_or(false))
        .unwrap_or(false)
}

#[tauri::command]
fn browser_native_open(
    app: tauri::AppHandle,
    url: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    tab: Option<u32>,
) -> Result<bool, String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://") || trimmed == "about:blank") {
        return Err("URL nao permitida no navegador nativo".to_string());
    }
    let parsed: tauri::Url = trimmed.parse().map_err(|e| format!("URL invalida: {e}"))?;
    let w = width.max(200.0);
    let h = height.max(150.0);
    let label = browser_tab_label(tab);
    if let Some(existing) = app.get_webview(&label) {
        let _ = existing.navigate(parsed);
        let _ = existing.set_position(tauri::LogicalPosition::new(x, y));
        let _ = existing.set_size(tauri::LogicalSize::new(w, h));
        let _ = existing.show();
        return Ok(true);
    }
    let win = app
        .get_window("main")
        .ok_or_else(|| "main window not found".to_string())?;
    let tab_id = tab.unwrap_or(0);
    let nav_app = app.clone();
    let load_app = app.clone();
    let dl_app = app.clone();
    let title_app = app.clone();
    let popup_app = app.clone();
    let perm_app = app.clone();
    let mut builder = tauri::webview::WebviewBuilder::new(
        &label,
        tauri::WebviewUrl::External(parsed),
    )
    .on_navigation(move |url| {
        let allowed = matches!(url.scheme(), "http" | "https" | "about");
        if allowed {
            emit_browser_event(
                &nav_app,
                json!({ "type": "navigation", "tab": tab_id, "url": url.to_string() }),
            );
        }
        allowed
    })
    .on_page_load(move |_webview, payload| {
        emit_browser_event(
            &load_app,
            json!({
                "type": "page_load",
                "tab": tab_id,
                "url": payload.url().to_string(),
                "event": format!("{:?}", payload.event()),
            }),
        );
    })
    .on_document_title_changed(move |_webview, title| {
        emit_browser_event(
            &title_app,
            json!({ "type": "title", "tab": tab_id, "title": title }),
        );
    })
    .on_new_window(move |url, _features| {
        // Pop-up / target=_blank vira aba nova na UI (drawer/painel ouvem
        // o evento); janela solta nunca abre. Só http/https.
        if matches!(url.scheme(), "http" | "https") {
            emit_browser_event(
                &popup_app,
                json!({ "type": "new_window", "tab": tab_id, "url": url.to_string() }),
            );
        }
        tauri::webview::NewWindowResponse::Deny
    })
    .on_permission_request(move |webview, kind| {
        // Negar por padrão (câmera/microfone/localização/notificações/...);
        // libera só o que o usuário aprovou por origem na UI. O pedido
        // negado emite evento pra UI oferecer "permitir" (vale no próximo
        // pedido da página).
        let url = webview.url().map(|u| u.to_string()).unwrap_or_default();
        let origin = url
            .split('/')
            .take(3)
            .collect::<Vec<_>>()
            .join("/");
        let kind_name = kind.to_string();
        if permission_allowed(&origin, &kind_name) {
            return tauri::webview::PermissionResponse::Allow;
        }
        emit_browser_event(
            &perm_app,
            json!({
                "type": "permission_request",
                "tab": tab_id,
                "kind": kind_name,
                "origin": origin,
                "url": url,
            }),
        );
        tauri::webview::PermissionResponse::Deny
    })
    .on_download(move |_webview, event| {
        use tauri::webview::DownloadEvent;
        match event {
            DownloadEvent::Requested { url, destination } => {
                let name = destination
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| "download".to_string());
                let dir = browser_download_dir(&dl_app);
                let _ = std::fs::create_dir_all(&dir);
                *destination = dir.join(&name);
                emit_browser_event(
                    &dl_app,
                    json!({
                        "type": "download_started",
                        "tab": tab_id,
                        "url": url.to_string(),
                        "path": destination.display().to_string(),
                    }),
                );
                true
            }
            DownloadEvent::Finished { url, path, success } => {
                emit_browser_event(
                    &dl_app,
                    json!({
                        "type": "download_finished",
                        "tab": tab_id,
                        "url": url.to_string(),
                        "path": path.map(|p| p.display().to_string()),
                        "success": success,
                    }),
                );
                true
            }
        }
    });
    if let Some(profile) = browser_profile_dir(&app) {
        builder = builder.data_directory(profile);
    }
    win.add_child(
        builder,
        tauri::LogicalPosition::new(x, y),
        tauri::LogicalSize::new(w, h),
    )
    .map_err(|e| e.to_string())?;
    Ok(true)
}

#[tauri::command]
fn browser_native_bounds(
    app: tauri::AppHandle,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    tab: Option<u32>,
) -> bool {
    if let Some(view) = app.get_webview(&browser_tab_label(tab)) {
        let _ = view.set_position(tauri::LogicalPosition::new(x, y));
        let _ = view.set_size(tauri::LogicalSize::new(width.max(200.0), height.max(150.0)));
        return true;
    }
    false
}

#[tauri::command]
fn browser_native_show(app: tauri::AppHandle, tab: Option<u32>, visible: bool) -> bool {
    if let Some(view) = app.get_webview(&browser_tab_label(tab)) {
        return if visible { view.show() } else { view.hide() }.is_ok();
    }
    false
}

#[tauri::command]
fn browser_native_navigate(
    app: tauri::AppHandle,
    url: String,
    tab: Option<u32>,
) -> Result<bool, String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://") || trimmed == "about:blank") {
        return Err("URL nao permitida no navegador nativo".to_string());
    }
    let parsed: tauri::Url = trimmed.parse().map_err(|e| format!("URL invalida: {e}"))?;
    if let Some(view) = app.get_webview(&browser_tab_label(tab)) {
        view.navigate(parsed).map_err(|e| e.to_string())?;
        return Ok(true);
    }
    Ok(false)
}

#[tauri::command]
fn browser_native_close(app: tauri::AppHandle, tab: Option<u32>) -> bool {
    if let Some(view) = app.get_webview(&browser_tab_label(tab)) {
        return view.close().is_ok();
    }
    false
}

#[tauri::command]
fn browser_native_eval(
    app: tauri::AppHandle,
    script: String,
    tab: Option<u32>,
) -> Result<bool, String> {
    if let Some(view) = app.get_webview(&browser_tab_label(tab)) {
        view.eval(&script).map_err(|e| e.to_string())?;
        return Ok(true);
    }
    Ok(false)
}

#[tauri::command]
fn browser_native_zoom(app: tauri::AppHandle, tab: Option<u32>, scale: f64) -> bool {
    if let Some(view) = app.get_webview(&browser_tab_label(tab)) {
        return view.set_zoom(scale.clamp(0.25, 5.0)).is_ok();
    }
    false
}

#[tauri::command]
fn browser_native_url(app: tauri::AppHandle, tab: Option<u32>) -> Option<String> {
    app.get_webview(&browser_tab_label(tab))
        .and_then(|view| view.url().ok())
        .map(|url| url.to_string())
}

/// Screenshot PNG da aba. Windows: WebView2 CapturePreview via COM
/// (with_webview -> controller -> CoreWebView2). Outras plataformas:
/// erro claro, sem fingir.
#[tauri::command]
async fn browser_native_screenshot(
    app: tauri::AppHandle,
    tab: Option<u32>,
    path: String,
) -> Result<String, String> {
    let view = app
        .get_webview(&browser_tab_label(tab))
        .ok_or_else(|| "aba do navegador nativo não encontrada".to_string())?;
    #[cfg(windows)]
    {
        capture_preview_png(&view, &path).await
    }
    #[cfg(not(windows))]
    {
        let _ = (view, path);
        Err("screenshot do navegador nativo só no Windows (WebView2 CapturePreview); nesta plataforma não há captura do WebView filho".to_string())
    }
}

#[cfg(windows)]
async fn capture_preview_png(view: &tauri::Webview, path: &str) -> Result<String, String> {
    use webview2_com::CapturePreviewCompletedHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG;
    use windows::Win32::Foundation::HGLOBAL;
    use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
    use windows::Win32::System::Com::{IStream, STREAM_SEEK_SET};

    let (tx, rx) = tokio::sync::oneshot::channel::<Result<Vec<u8>, String>>();
    let tx = std::sync::Mutex::new(Some(tx));
    view.with_webview(move |platform| {
        let send = |result: Result<Vec<u8>, String>| {
            if let Ok(mut guard) = tx.lock() {
                if let Some(tx) = guard.take() {
                    let _ = tx.send(result);
                }
            }
        };
        let controller = platform.controller();
        let core = match unsafe { controller.CoreWebView2() } {
            Ok(core) => core,
            Err(e) => return send(Err(format!("CoreWebView2 indisponível: {e}"))),
        };
        let stream: IStream = match unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true) } {
            Ok(stream) => stream,
            Err(e) => return send(Err(format!("CreateStreamOnHGlobal falhou: {e}"))),
        };
        let stream_for_handler = stream.clone();
        let handler = CapturePreviewCompletedHandler::create(Box::new(move |result| {
            let bytes = (|| -> Result<Vec<u8>, String> {
                result.map_err(|e| format!("CapturePreview falhou: {e}"))?;
                unsafe {
                    stream_for_handler
                        .Seek(0, STREAM_SEEK_SET, None)
                        .map_err(|e| format!("Seek no stream falhou: {e}"))?;
                    let mut out = Vec::new();
                    let mut buf = [0u8; 65536];
                    loop {
                        let mut read = 0u32;
                        stream_for_handler
                            .Read(buf.as_mut_ptr() as *mut _, buf.len() as u32, Some(&mut read))
                            .ok()
                            .map_err(|e| format!("Read no stream falhou: {e}"))?;
                        if read == 0 {
                            break;
                        }
                        out.extend_from_slice(&buf[..read as usize]);
                    }
                    Ok(out)
                }
            })();
            if let Ok(mut guard) = tx.lock() {
                if let Some(tx) = guard.take() {
                    let _ = tx.send(bytes);
                }
            }
            Ok(())
        }));
        if let Err(e) = unsafe {
            core.CapturePreview(
                COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                &stream,
                &handler,
            )
        } {
            send(Err(format!("CapturePreview não iniciou: {e}")));
        }
    })
    .map_err(|e| e.to_string())?;
    let bytes = tokio::time::timeout(std::time::Duration::from_secs(15), rx)
        .await
        .map_err(|_| "screenshot: timeout esperando o WebView2".to_string())?
        .map_err(|_| "screenshot: canal fechado".to_string())??;
    if bytes.is_empty() {
        return Err("screenshot: WebView2 retornou imagem vazia".to_string());
    }
    if let Some(parent) = std::path::Path::new(path).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(path, &bytes).map_err(|e| format!("não consegui salvar {path}: {e}"))?;
    Ok(path.to_string())
}

#[tauri::command]
async fn open_browser_webview(
    app: tauri::AppHandle,
    url: String,
    label: Option<String>,
    title: Option<String>,
    width: Option<f64>,
    height: Option<f64>,
) -> Result<String, String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("URL nao permitida no WebView nativo".to_string());
    }
    let parsed: tauri::Url = trimmed.parse().map_err(|e| format!("URL invalida: {e}"))?;
    let win_label = label
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "onethy-window".to_string());
    if let Some(existing) = app.get_webview_window(&win_label) {
        let _ = existing.navigate(parsed);
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(win_label);
    }
    let w = width.unwrap_or(1180.0).max(400.0);
    let h = height.unwrap_or(780.0).max(320.0);
    let win_title = title.unwrap_or_else(|| "OnethyCode Browser".to_string());
    tauri::WebviewWindowBuilder::new(&app, &win_label, tauri::WebviewUrl::External(parsed))
        .title(&win_title)
        .inner_size(w, h)
        .build()
        .map_err(|e| e.to_string())?;
    Ok(win_label)
}

#[tauri::command]
fn close_browser_webview(app: tauri::AppHandle, label: Option<String>) -> bool {
    let win_label = label
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "onethy-window".to_string());
    if let Some(win) = app.get_webview_window(&win_label) {
        return win.close().is_ok();
    }
    false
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

fn main() {
    onethy_core::logging::init_logging("desktop");
    let initial_deep_link = std::env::args().find(|a| a.starts_with("onethycode://"));

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start tokio runtime");

    let engine = OnethyEngine::open_default().expect("failed to open OnethyCode engine");
    engine.refresh_catalog_background();
    let primary_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4096);
    let fallback_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

    let (addr, _handle) = runtime
        .block_on(async {
            match onethy_server::spawn_background(Arc::clone(&engine), primary_addr).await {
                Ok(ok) => Ok(ok),
                Err(_) => onethy_server::spawn_background(Arc::clone(&engine), fallback_addr).await,
            }
        })
        .expect("failed to bind embedded OnethyCode HTTP server");

    let server_url = format!("http://{addr}");
    std::env::set_var("ONETHY_CODEMODE_URL", &server_url);
    let _ = onethy_core::daemon::write_service_record(&addr.ip().to_string(), addr.port());

    tauri::Builder::default()
        .manage(DesktopState {
            server_url,
            engine,
            pending_deep_link: std::sync::Mutex::new(initial_deep_link),
        })
        .setup(|app| {
            let _ = onethy_core::v2_engine::register_deep_link_v2(None);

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
                                let latest = info
                                    .get("latest")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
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
            browser_status,
            browser_native_open,
            browser_native_bounds,
            browser_native_navigate,
            browser_native_close,
            browser_native_eval,
            browser_native_show,
            browser_native_zoom,
            browser_native_url,
            browser_native_screenshot,
            browser_native_set_permissions,
            open_browser_webview,
            close_browser_webview,
            daemon_service_status,
            send_notification,
            register_deep_link,
            take_pending_deep_link,
        ])
        .run(tauri::generate_context!())
        .expect("error while running OnethyCode Tauri application");
}
