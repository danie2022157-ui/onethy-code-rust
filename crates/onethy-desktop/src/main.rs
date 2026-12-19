#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use onethy_core::ssh::SshManager;
use onethy_core::OnethyEngine;
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

struct DesktopState {
    server_url: String,
    engine: Arc<OnethyEngine>,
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
    let status = state.engine.browser().status().await;
    serde_json::to_value(status).map_err(|e| e.to_string())
}

fn main() {
    onethy_core::logging::init_logging("desktop");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start tokio runtime");

    let engine = OnethyEngine::open_default().expect("failed to open OnethyCode Rust engine");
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

    tauri::Builder::default()
        .manage(DesktopState {
            server_url,
            engine,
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
            browser_status,
        ])
        .run(tauri::generate_context!())
        .expect("error while running OnethyCode Tauri application");
}
