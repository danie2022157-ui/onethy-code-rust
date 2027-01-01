use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub async fn list_wsl_distros() -> Value {
    if !cfg!(windows) {
        return json!({ "supported": false, "distros": [] });
    }
    let mut wsl_list = tokio::process::Command::new("wsl.exe");
    wsl_list.args(["-l", "-v"]).stdin(std::process::Stdio::null());
    #[cfg(windows)]
    wsl_list.creation_flags(0x0800_0000);
    let out = tokio::time::timeout(Duration::from_secs(5), wsl_list.output()).await;
    let Ok(Ok(output)) = out else {
        return json!({ "supported": true, "installed": false, "distros": [] });
    };
    if !output.status.success() {
        return json!({ "supported": true, "installed": false, "distros": [] });
    }
    // wsl.exe often outputs UTF-16LE on Windows; decode cleanly.
    let decoded = decode_wsl_output(&output.stdout);
    let mut distros = Vec::new();
    for line in decoded.lines().skip(1) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let default = trimmed.starts_with('*');
        let cleaned = trimmed.trim_start_matches('*').trim();
        let parts: Vec<&str> = cleaned.split_whitespace().collect();
        if parts.len() < 3 {
            continue;
        }
        let version = parts[parts.len() - 1];
        if version != "1" && version != "2" {
            continue;
        }
        let state = parts[parts.len() - 2];
        let name = parts[..parts.len() - 2].join(" ");
        distros.push(json!({
            "name": name,
            "default": default,
            "state": state,
            "version": version,
            "uncRoot": format!("\\\\wsl$\\{name}"),
        }));
    }
    json!({ "supported": true, "installed": !distros.is_empty(), "distros": distros })
}

pub async fn exec_wsl(distro: Option<&str>, command: &str) -> Result<Value, String> {
    if !cfg!(windows) {
        return Err("WSL is only available on Windows".to_string());
    }
    let mut cmd = tokio::process::Command::new("wsl.exe");
    if let Some(d) = distro.filter(|s| !s.trim().is_empty()) {
        cmd.args(["-d", d.trim()]);
    }
    cmd.args(["--", "sh", "-lc", command])
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| "WSL command timed out".to_string())?
        .map_err(|e| format!("failed to invoke wsl.exe: {e}"))?;
    Ok(json!({
        "ok": out.status.success(),
        "exitCode": out.status.code().unwrap_or(-1),
        "stdout": String::from_utf8_lossy(&out.stdout).chars().take(12_000).collect::<String>(),
        "stderr": String::from_utf8_lossy(&out.stderr).chars().take(4_000).collect::<String>(),
    }))
}

fn decode_wsl_output(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes.iter().skip(1).step_by(2).take(16).filter(|&&b| b == 0).count() >= 4 {
        let u16s: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s).trim_start_matches('\u{feff}').to_string()
    } else {
        String::from_utf8_lossy(bytes).to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingSession {
    pub code: String,
    pub token: String,
    pub url: String,
    pub expires_at: u64,
    pub redeemed: bool,
    pub device_name: Option<String>,
}

pub struct PairingManager {
    sessions: RwLock<HashMap<String, PairingSession>>,
}

impl Default for PairingManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PairingManager {
    pub fn new() -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
        }
    }

    pub fn detect_lan_ip() -> String {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            if sock.connect("8.8.8.8:80").is_ok() {
                if let Ok(addr) = sock.local_addr() {
                    return addr.ip().to_string();
                }
            }
        }
        "127.0.0.1".to_string()
    }

    pub fn create(&self, port: u16, ttl_secs: u64) -> Value {
        let raw = uuid::Uuid::new_v4().as_u128();
        let code = format!("{:06}", raw % 1_000_000);
        let token = format!("onp_{}", uuid::Uuid::new_v4().simple());
        let host = Self::detect_lan_ip();
        let url = format!("http://{host}:{port}/?pair={code}&token={token}");
        let expires_at = now_secs() + ttl_secs.clamp(60, 3600);
        let rec = PairingSession {
            code: code.clone(),
            token: token.clone(),
            url: url.clone(),
            expires_at,
            redeemed: false,
            device_name: None,
        };
        if let Ok(mut g) = self.sessions.write() {
            let now = now_secs();
            g.retain(|_, v| v.expires_at > now);
            g.insert(code.clone(), rec.clone());
        }
        let svg = build_pairing_badge_svg(&code, &host, port);
        json!({
            "code": code,
            "token": token,
            "url": url,
            "host": host,
            "port": port,
            "expiresAt": expires_at,
            "svg": svg,
        })
    }

    pub fn redeem(&self, code: &str, device_name: Option<&str>) -> Option<PairingSession> {
        let now = now_secs();
        let mut g = self.sessions.write().ok()?;
        let rec = g.get_mut(code.trim())?;
        if rec.expires_at <= now {
            return None;
        }
        rec.redeemed = true;
        rec.device_name = device_name.map(|s| s.trim().to_string());
        Some(rec.clone())
    }

    pub fn list(&self) -> Vec<PairingSession> {
        let now = now_secs();
        self.sessions
            .read()
            .map(|g| g.values().filter(|v| v.expires_at > now).cloned().collect())
            .unwrap_or_default()
    }
}

fn build_pairing_badge_svg(code: &str, host: &str, port: u16) -> String {
    // Visual deterministic matrix + human-readable pairing code SVG (zero external deps).
    let mut cells = String::new();
    let seed = format!("{code}:{host}:{port}");
    let bytes = seed.as_bytes();
    for r in 0..11 {
        for c in 0..11 {
            let corner = (r < 3 && c < 3) || (r < 3 && c >= 8) || (r >= 8 && c < 3);
            let idx = (r * 11 + c) % bytes.len().max(1);
            let bit = ((bytes[idx].wrapping_mul(31).wrapping_add((r * 7 + c * 13) as u8)) & 1) == 1;
            if corner || bit {
                let x = 16 + c * 12;
                let y = 16 + r * 12;
                cells.push_str(&format!("<rect x=\"{x}\" y=\"{y}\" width=\"10\" height=\"10\" rx=\"2\" fill=\"currentColor\"/>"));
            }
        }
    }
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 164 188\" width=\"164\" height=\"188\">{cells}<text x=\"82\" y=\"174\" text-anchor=\"middle\" font-family=\"monospace\" font-size=\"15\" font-weight=\"700\" fill=\"currentColor\">{code}</text></svg>"
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharedSessionSnapshot {
    pub id: String,
    pub session_id: String,
    pub title: String,
    pub created_at: u64,
    pub markdown: String,
}

pub struct ShareStore {
    path: PathBuf,
    items: RwLock<HashMap<String, SharedSessionSnapshot>>,
}

impl ShareStore {
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("shares.json");
        let list: Vec<SharedSessionSnapshot> = fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let items = list.into_iter().map(|i| (i.id.clone(), i)).collect();
        Self {
            path,
            items: RwLock::new(items),
        }
    }

    fn persist(&self) {
        let list: Vec<SharedSessionSnapshot> = self
            .items
            .read()
            .map(|g| g.values().cloned().collect())
            .unwrap_or_default();
        if let Some(parent) = self.path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(&list) {
            let _ = fs::write(&self.path, text);
        }
    }

    pub fn create(&self, session_id: &str, title: &str, markdown: String) -> SharedSessionSnapshot {
        let snap = SharedSessionSnapshot {
            id: format!("shr_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
            session_id: session_id.to_string(),
            title: title.to_string(),
            created_at: now_secs(),
            markdown,
        };
        if let Ok(mut g) = self.items.write() {
            g.insert(snap.id.clone(), snap.clone());
        }
        self.persist();
        snap
    }

    pub fn get(&self, id: &str) -> Option<SharedSessionSnapshot> {
        self.items.read().ok()?.get(id).cloned()
    }

    pub fn delete_for_session(&self, session_id: &str) -> usize {
        let removed = if let Ok(mut g) = self.items.write() {
            let before = g.len();
            g.retain(|_, v| v.session_id != session_id);
            before.saturating_sub(g.len())
        } else {
            0
        };
        if removed > 0 {
            self.persist();
        }
        removed
    }
}
