#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use onethy_core::OnethyEngine;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

#[tauri::command]
fn get_server_url(server_url: tauri::State<'_, String>) -> String {
    server_url.inner().clone()
}

fn main() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start tokio runtime");

    let engine = OnethyEngine::open_default().expect("failed to open OnethyCode Rust engine");
    let primary_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4096);
    let fallback_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

    let (addr, _handle) = runtime
        .block_on(async {
            match onethy_server::spawn_background(std::sync::Arc::clone(&engine), primary_addr).await {
                Ok(ok) => Ok(ok),
                Err(_) => onethy_server::spawn_background(engine, fallback_addr).await,
            }
        })
        .expect("failed to bind embedded OnethyCode HTTP server");

    let url = format!("http://{addr}");

    tauri::Builder::default()
        .manage(url)
        .invoke_handler(tauri::generate_handler![get_server_url])
        .run(tauri::generate_context!())
        .expect("error while running OnethyCode Tauri application");
}
