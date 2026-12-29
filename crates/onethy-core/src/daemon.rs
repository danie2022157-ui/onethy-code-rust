use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceRecord {
    pub pid: u32,
    pub host: String,
    pub port: u16,
    pub url: String,
    pub version: String,
    pub started_at: u64,
}

pub fn service_file_path() -> PathBuf {
    let base = std::env::var("ONETHY_DATA_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::data_local_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("onethycode")
        });
    base.join("service.json")
}

pub fn write_service_record(host: &str, port: u16) -> ServiceRecord {
    let rec = ServiceRecord {
        pid: std::process::id(),
        host: host.to_string(),
        port,
        url: format!("http://{host}:{port}"),
        version: env!("CARGO_PKG_VERSION").to_string(),
        started_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    };
    let path = service_file_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(&rec) {
        let _ = fs::write(&path, text);
    }
    rec
}

pub fn clear_service_record_if_owner() {
    let path = service_file_path();
    if let Some(rec) = read_service_record() {
        if rec.pid == std::process::id() {
            let _ = fs::remove_file(path);
        }
    }
}

pub fn read_service_record() -> Option<ServiceRecord> {
    let raw = fs::read_to_string(service_file_path()).ok()?;
    serde_json::from_str(&raw).ok()
}

pub async fn probe_elected_service() -> Option<ServiceRecord> {
    let rec = read_service_record()?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(800))
        .build()
        .ok()?;
    let resp = client.get(format!("{}/api/info", rec.url)).send().await.ok()?;
    if resp.status().is_success() {
        Some(rec)
    } else {
        None
    }
}
