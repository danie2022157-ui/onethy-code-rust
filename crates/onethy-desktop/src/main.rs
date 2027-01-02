#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod gpu_browser;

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
    engine: Option<Arc<OnethyEngine>>,
    #[cfg(windows)]
    gpu_browser: std::sync::Mutex<Option<Arc<gpu_browser::WebView2GpuBackend>>>,
    pending_deep_link: std::sync::Mutex<Option<String>>,
    zoom_level: std::sync::Mutex<f64>,
}

#[tauri::command]
fn browser_gpu_bounds(
    state: tauri::State<'_, DesktopState>,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    visible: bool,
) -> bool {
    #[cfg(windows)]
    {
        if let Ok(guard) = state.gpu_browser.lock() {
            if let Some(ref gpu) = *guard {
                gpu.update_viewport(x, y, width, height, visible);
                return true;
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (state, x, y, width, height, visible);
    }
    false
}

#[tauri::command]
fn browser_gpu_devtools(state: tauri::State<'_, DesktopState>) -> bool {
    #[cfg(windows)]
    {
        if let Ok(guard) = state.gpu_browser.lock() {
            if let Some(ref gpu) = *guard {
                return gpu.open_devtools_active();
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = state;
    }
    false
}

#[tauri::command]
fn desktop_window_drag(window: tauri::WebviewWindow) -> bool {
    window.start_dragging().is_ok()
}

#[tauri::command]
fn desktop_window_state(window: tauri::WebviewWindow) -> Value {
    json!({
        "maximized": window.is_maximized().unwrap_or(false),
        "fullscreen": window.is_fullscreen().unwrap_or(false),
    })
}

#[tauri::command]
fn desktop_menu_action(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, DesktopState>,
    action: String,
) -> Value {
    const ZOOM_STEPS: &[f64] = &[0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0];
    match action.as_str() {
        "window.minimize" => {
            let _ = window.minimize();
            json!({ "ok": true })
        }
        "window.toggleMaximize" => {
            let maximized = window.is_maximized().unwrap_or(false);
            if maximized {
                let _ = window.unmaximize();
            } else {
                let _ = window.maximize();
            }
            json!({ "ok": true, "maximized": !maximized })
        }
        "window.close" => {
            let _ = window.close();
            json!({ "ok": true })
        }
        "window.new" => {
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe).spawn();
            }
            json!({ "ok": true })
        }
        "view.toggleFullscreen" => {
            let next = !window.is_fullscreen().unwrap_or(false);
            let _ = window.set_fullscreen(next);
            json!({ "ok": true, "fullscreen": next })
        }
        "view.reload" => {
            let _ = window.eval("window.location.reload()");
            json!({ "ok": true })
        }
        "view.zoomIn" | "view.zoomOut" | "view.resetZoom" => {
            let mut cur = state.zoom_level.lock().map(|g| *g).unwrap_or(1.0);
            cur = match action.as_str() {
                "view.resetZoom" => 1.0,
                "view.zoomIn" => ZOOM_STEPS
                    .iter()
                    .copied()
                    .find(|&z| z > cur + 0.01)
                    .unwrap_or(2.0),
                _ => ZOOM_STEPS
                    .iter()
                    .rev()
                    .copied()
                    .find(|&z| z < cur - 0.01)
                    .unwrap_or(0.8),
            };
            if let Ok(mut guard) = state.zoom_level.lock() {
                *guard = cur;
            }
            let _ = window.set_zoom(cur);
            json!({ "ok": true, "zoom": cur })
        }
        "app.relaunch" => {
            onethy_core::daemon::clear_service_record_if_owner();
            app.restart();
        }
        _ => json!({ "ok": false, "ignored": action }),
    }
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
            use std::os::windows::process::CommandExt;
            let script = "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.FolderBrowserDialog; $d.ShowNewFolderButton = $true; if ($d.ShowDialog() -eq 'OK') { Write-Output $d.SelectedPath }";
            let out = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-STA", "-Command", script])
                .creation_flags(0x0800_0000)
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
            use std::os::windows::process::CommandExt;
            let script = "Add-Type -AssemblyName System.Windows.Forms; $d = New-Object System.Windows.Forms.OpenFileDialog; $d.Multiselect = $true; if ($d.ShowDialog() -eq 'OK') { $d.FileNames | ForEach-Object { Write-Output $_ } }";
            let Ok(out) = std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-STA", "-Command", script])
                .creation_flags(0x0800_0000)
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
    state
        .engine
        .as_ref()
        .map(|e| e.ssh().list_tunnels())
        .unwrap_or_default()
}

#[tauri::command]
async fn ssh_connect(
    state: tauri::State<'_, DesktopState>,
    host: String,
    remote_port: Option<u16>,
    local_port: Option<u16>,
) -> Result<Value, String> {
    let Some(engine) = state.engine.as_ref() else {
        return Err("SSH local engine unavailable in attached desktop window".to_string());
    };
    engine
        .ssh()
        .connect(&host, remote_port.unwrap_or(4096), local_port)
        .await
}

#[tauri::command]
async fn ssh_disconnect(state: tauri::State<'_, DesktopState>, id: String) -> Result<bool, String> {
    let Some(engine) = state.engine.as_ref() else {
        return Ok(false);
    };
    Ok(engine.ssh().disconnect(&id).await)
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
        let exe_sig = std::env::current_exe()
            .ok()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| {
                let ts = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                format!("{}-{ts}", m.len())
            })
            .unwrap_or_default();
        let web_ui_sig = onethy_server::v2_routes::resolve_web_ui_dir()
            .and_then(|d| std::fs::read_to_string(d.join("index.html")).ok())
            .map(|html| {
                let mut h: u64 = 14695981039346656037;
                for b in html.as_bytes() {
                    h ^= *b as u64;
                    h = h.wrapping_mul(1099511628211);
                }
                format!("{}-{}-{h:016x}-{exe_sig}", env!("CARGO_PKG_VERSION"), html.len())
            })
            .unwrap_or_else(|| format!("{}-{exe_sig}", env!("CARGO_PKG_VERSION")));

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

fn probe_existing_local_server(port: u16) -> Option<String> {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let mut stream =
        std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(450)).ok()?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_millis(500)));
    use std::io::{Read, Write};
    let req = format!("GET /api/info HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).ok()?;
    let mut buf = [0u8; 512];
    let n = stream.read(&mut buf).ok()?;
    let head = String::from_utf8_lossy(&buf[..n]);
    if head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200") {
        return Some(format!("http://127.0.0.1:{port}"));
    }
    None
}

fn main() {
    onethy_core::logging::init_logging("desktop");
    invalidate_stale_webview_cache_if_needed();
    let initial_deep_link = std::env::args().find(|a| a.starts_with("onethycode://"));

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start tokio runtime");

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

    // Retry opening the embedded database briefly in case a previous instance is still
    // closing; if the lock is held by a live healthy local OnethyCode server, attach
    // cleanly to that server instead of panicking silently under windows_subsystem.
    let mut open_result = OnethyEngine::open_default();
    for _ in 0..8 {
        if open_result.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
        open_result = OnethyEngine::open_default();
    }

    let (engine_opt, server_url, _server_handle) = match open_result {
        Ok(engine) => {
            {
                let _runtime_guard = runtime.enter();
                engine.refresh_catalog_background();
            }
            let (addr, handle) = runtime
                .block_on(async {
                    match onethy_server::spawn_background(Arc::clone(&engine), primary_addr).await {
                        Ok(ok) => Ok(ok),
                        Err(err) if requested_port.is_some() => Err(err),
                        Err(_) => {
                            onethy_server::spawn_background(Arc::clone(&engine), fallback_addr)
                                .await
                        }
                    }
                })
                .expect("failed to bind embedded OnethyCode HTTP server");
            let url = format!("http://{addr}");
            std::env::set_var("ONETHY_CODEMODE_URL", &url);
            if !dev_mode {
                let _ = onethy_core::daemon::write_service_record(
                    &addr.ip().to_string(),
                    addr.port(),
                );
            }
            (Some(engine), url, Some(handle))
        }
        Err(err) => {
            let mut candidate_ports = Vec::new();
            if let Some(p) = requested_port {
                candidate_ports.push(p);
            }
            if let Some(rec) = onethy_core::daemon::read_service_record() {
                if !candidate_ports.contains(&rec.port) {
                    candidate_ports.push(rec.port);
                }
            }
            if !candidate_ports.contains(&4096) {
                candidate_ports.push(4096);
            }
            if let Some(live_url) = candidate_ports
                .into_iter()
                .find_map(probe_existing_local_server)
            {
                eprintln!(
                    "[boot] Database locked by active local server; attaching desktop window to {live_url}"
                );
                std::env::set_var("ONETHY_CODEMODE_URL", &live_url);
                (None, live_url, None)
            } else {
                panic!("failed to open OnethyCode engine: {err}");
            }
        }
    };

    // Ponte de invoke pro frame principal mesmo após o redirect pra
    // origem remota (127.0.0.1), onde window.__TAURI__ pode não
    // existir. O painel Navegador (iframe mesma origem) lê esta
    // função do parent. Lazy: __TAURI_INTERNALS__.invoke só existe
    // depois dos scripts de inicialização do Tauri.
    const BRIDGE_SCRIPT: &str = r#"
(function(){
  if (window.__ONETHY_DESKTOP_BRIDGE_INIT__) return;
  window.__ONETHY_DESKTOP_BRIDGE_INIT__ = true;
  window.__ONETHY_DESKTOP__ = true;
  window.__ONETHY_ZOOM__ = window.__ONETHY_ZOOM__ || 1;
  window.__ONETHY_FULLSCREEN__ = !!window.__ONETHY_FULLSCREEN__;
  window.__ONETHY_TAURI_INVOKE__ = function (cmd, args) {
    var ti = window.__TAURI_INTERNALS__;
    if (!ti || typeof ti.invoke !== 'function') {
      return Promise.reject(new Error('tauri internals indisponivel'));
    }
    var label = ti.metadata && ti.metadata.currentWebview && ti.metadata.currentWebview.label;
    if (label && label !== 'main') {
      return Promise.reject(new Error('invoke indisponivel nesta webview'));
    }
    return ti.invoke(cmd, args);
  };

  function mountNativeChrome() {
    if (!document.body || document.getElementById('onethy-win-controls')) return;
    var style = document.createElement('style');
    style.id = 'onethy-win-controls-style';
    style.textContent =
      '#onethy-win-controls{position:fixed;top:0;right:0;width:138px;height:38px;z-index:2147483000;display:flex;align-items:stretch;pointer-events:auto;-webkit-app-region:no-drag;user-select:none;}' +
      '#onethy-win-controls button{flex:1;height:100%;border:0;margin:0;padding:0;background:transparent;color:var(--v2-icon-icon-muted,#a1a1aa);display:inline-flex;align-items:center;justify-content:center;cursor:default;transition:background-color .12s ease,color .12s ease;outline:none;}' +
      '#onethy-win-controls button:hover{background:rgba(128,128,128,.16);color:var(--v2-text-text-base,#f4f4f5);}' +
      '#onethy-win-controls button[data-win-act="close"]:hover{background:#e81123;color:#ffffff;}' +
      '#onethy-win-controls button[data-win-act="close"]:active{background:#c50f1f;color:#ffffff;}';
    document.head.appendChild(style);

    var bar = document.createElement('div');
    bar.id = 'onethy-win-controls';
    bar.setAttribute('aria-label', 'Controles da janela');
    bar.innerHTML =
      '<button type="button" data-win-act="min" title="Minimizar" aria-label="Minimizar">' +
        '<svg width="10" height="10" viewBox="0 0 10 10" fill="none"><path d="M1 5.5h8" stroke="currentColor" stroke-width="1.1"/></svg>' +
      '</button>' +
      '<button type="button" data-win-act="max" title="Maximizar" aria-label="Maximizar">' +
        '<svg width="10" height="10" viewBox="0 0 10 10" fill="none"><rect x="1.5" y="1.5" width="7" height="7" rx="0.5" stroke="currentColor" stroke-width="1.1"/></svg>' +
      '</button>' +
      '<button type="button" data-win-act="close" title="Fechar" aria-label="Fechar">' +
        '<svg width="10" height="10" viewBox="0 0 10 10" fill="none"><path d="M1.5 1.5l7 7M8.5 1.5l-7 7" stroke="currentColor" stroke-width="1.15" stroke-linecap="round"/></svg>' +
      '</button>';
    document.body.appendChild(bar);

    var maxBtn = bar.querySelector('[data-win-act="max"]');
    function syncMaxIcon(maximized) {
      if (!maxBtn) return;
      maxBtn.title = maximized ? 'Restaurar' : 'Maximizar';
      maxBtn.setAttribute('aria-label', maximized ? 'Restaurar' : 'Maximizar');
      maxBtn.innerHTML = maximized
        ? '<svg width="10" height="10" viewBox="0 0 10 10" fill="none"><path d="M2.5 3.5h5v5h-5z" stroke="currentColor" stroke-width="1.05"/><path d="M3.5 3.5v-1.5h5v5h-1.5" stroke="currentColor" stroke-width="1.05"/></svg>'
        : '<svg width="10" height="10" viewBox="0 0 10 10" fill="none"><rect x="1.5" y="1.5" width="7" height="7" rx="0.5" stroke="currentColor" stroke-width="1.1"/></svg>';
    }
    function refreshWinState() {
      window.__ONETHY_TAURI_INVOKE__('desktop_window_state').then(function(st){
        if (!st) return;
        window.__ONETHY_FULLSCREEN__ = !!st.fullscreen;
        syncMaxIcon(!!st.maximized);
      }).catch(function(){});
    }
    refreshWinState();
    window.addEventListener('resize', refreshWinState);

    bar.addEventListener('click', function(ev) {
      var btn = ev.target && ev.target.closest ? ev.target.closest('button[data-win-act]') : null;
      if (!btn) return;
      ev.stopPropagation();
      var act = btn.getAttribute('data-win-act');
      if (act === 'min') {
        window.__ONETHY_TAURI_INVOKE__('desktop_menu_action', { action: 'window.minimize' }).catch(function(){});
      } else if (act === 'max') {
        window.__ONETHY_TAURI_INVOKE__('desktop_menu_action', { action: 'window.toggleMaximize' })
          .then(function(r){ if (r && typeof r.maximized === 'boolean') syncMaxIcon(r.maximized); })
          .catch(function(){});
      } else if (act === 'close') {
        window.__ONETHY_TAURI_INVOKE__('desktop_menu_action', { action: 'window.close' }).catch(function(){});
      }
    });

    function isDragTarget(target) {
      if (!target || !target.closest) return false;
      if (target.closest('#onethy-win-controls,button,a,input,textarea,select,[role="button"],[role="menuitem"],[role="tab"],[contenteditable="true"],[data-no-drag]')) {
        return false;
      }
      return !!target.closest('[data-slot="agents-titlebar"],[data-slot="titlebar-v2"],[data-tauri-drag-region]');
    }

    document.addEventListener('mousedown', function(ev) {
      if (ev.button !== 0 || ev.detail >= 2) return;
      if (!isDragTarget(ev.target)) return;
      window.__ONETHY_TAURI_INVOKE__('desktop_window_drag').catch(function(){});
    });

    document.addEventListener('dblclick', function(ev) {
      if (ev.button !== 0) return;
      if (!isDragTarget(ev.target)) return;
      window.__ONETHY_TAURI_INVOKE__('desktop_menu_action', { action: 'window.toggleMaximize' })
        .then(function(r){ if (r && typeof r.maximized === 'boolean') syncMaxIcon(r.maximized); })
        .catch(function(){});
    });
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', mountNativeChrome, { once: true });
  } else {
    mountNativeChrome();
  }

  // Failsafe: if the Browser iframe is unmounted/hidden by SolidJS without firing pagehide,
  // automatically hide the native GPU child WebView2 so it never lingers over chat/files.
  var lastParentGpuHidden = true;
  setInterval(function() {
    if (!window.__ONETHY_TAURI_INVOKE__) return;
    var frames = document.querySelectorAll('iframe[src*="/api/browser/ui"]');
    var anyVisible = false;
    for (var i = 0; i < frames.length; i++) {
      var r = frames[i].getBoundingClientRect();
      if (r.width >= 32 && r.height >= 32 && frames[i].offsetParent !== null) {
        anyVisible = true;
        break;
      }
    }
    if (!anyVisible && !lastParentGpuHidden) {
      lastParentGpuHidden = true;
      window.__ONETHY_TAURI_INVOKE__('browser_gpu_bounds', { x: 0, y: 0, width: 0, height: 0, visible: false }).catch(function(){});
    } else if (anyVisible) {
      lastParentGpuHidden = false;
    }
  }, 180);
})();
"#;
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
            engine: engine_opt,
            #[cfg(windows)]
            gpu_browser: std::sync::Mutex::new(None),
            pending_deep_link: std::sync::Mutex::new(initial_deep_link),
            zoom_level: std::sync::Mutex::new(1.0),
        })
        .setup(|app| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_theme(Some(tauri::Theme::Dark));
            }
            // Attach native GPU child WebView2 (Chromium + direct CDP) browser backend on Windows
            // for true 60/120 FPS hardware-accelerated browsing inside the side panel.
            #[cfg(windows)]
            {
                let desktop_state = app.state::<DesktopState>();
                if let Some(ref engine) = desktop_state.engine {
                    let gpu = gpu_browser::WebView2GpuBackend::new(app.handle().clone());
                    engine
                        .browser()
                        .set_backend(Arc::clone(&gpu) as Arc<dyn onethy_browser::BrowserBackend>);
                    if let Ok(mut guard) = desktop_state.gpu_browser.lock() {
                        *guard = Some(gpu);
                    }
                    eprintln!(
                        "[browser] Attached native GPU WebView2 (Chromium + CDP) backend"
                    );
                }
            }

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
            browser_gpu_bounds,
            browser_gpu_devtools,
            desktop_window_drag,
            desktop_window_state,
            desktop_menu_action,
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
        .build(tauri::generate_context!())
        .expect("error while building OnethyCode Tauri application")
        .run(|_app, event| {
            if let tauri::RunEvent::Exit = event {
                onethy_core::daemon::clear_service_record_if_owner();
            }
        });
}
