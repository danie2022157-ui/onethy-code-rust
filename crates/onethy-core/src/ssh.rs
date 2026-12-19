use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::net::TcpListener;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, RwLock};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct SshTunnel {
    id: String,
    host: String,
    local_port: u16,
    remote_port: u16,
    pid: u32,
    child: Arc<Mutex<Child>>,
}

impl SshTunnel {
    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "host": self.host,
            "localPort": self.local_port,
            "remotePort": self.remote_port,
            "url": format!("http://127.0.0.1:{}", self.local_port),
            "pid": self.pid,
            "status": "connected"
        })
    }
}

#[derive(Default)]
pub struct SshManager {
    tunnels: RwLock<HashMap<String, Arc<SshTunnel>>>,
}

impl SshManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn list_hosts() -> Vec<Value> {
        let Some(home) = dirs::home_dir() else {
            return Vec::new();
        };
        let cfg_path = home.join(".ssh").join("config");
        let Ok(content) = fs::read_to_string(cfg_path) else {
            return Vec::new();
        };
        parse_ssh_config(&content)
    }

    pub fn list_tunnels(&self) -> Vec<Value> {
        self.tunnels
            .read()
            .expect("ssh tunnels read lock")
            .values()
            .map(|t| t.to_json())
            .collect()
    }

    pub async fn connect(
        &self,
        host: &str,
        remote_port: u16,
        local_port: Option<u16>,
    ) -> Result<Value, String> {
        let trimmed = host.trim();
        if trimmed.is_empty() {
            return Err("SSH host is required".to_string());
        }
        let chosen_local = match local_port {
            Some(p) if p > 0 => p,
            _ => pick_free_port()?,
        };
        let forward = format!("127.0.0.1:{chosen_local}:127.0.0.1:{remote_port}");
        let mut cmd = Command::new("ssh");
        cmd.args([
            "-N",
            "-o",
            "BatchMode=yes",
            "-o",
            "ExitOnForwardFailure=yes",
            "-o",
            "StrictHostKeyChecking=accept-new",
            "-L",
            &forward,
            trimmed,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn ssh tunnel: {e}"))?;
        let pid = child.id().unwrap_or(0);
        let id = format!("ssh_{}", uuid::Uuid::new_v4().simple());
        let tunnel = Arc::new(SshTunnel {
            id: id.clone(),
            host: trimmed.to_string(),
            local_port: chosen_local,
            remote_port,
            pid,
            child: Arc::new(Mutex::new(child)),
        });
        let info = tunnel.to_json();
        self.tunnels
            .write()
            .expect("ssh tunnels write lock")
            .insert(id, tunnel);
        tracing::info!(
            "[ssh] Opened tunnel host={} local={} remote={} pid={}",
            trimmed,
            chosen_local,
            remote_port,
            pid
        );
        Ok(info)
    }

    pub async fn disconnect(&self, id: &str) -> bool {
        let removed = self
            .tunnels
            .write()
            .expect("ssh tunnels write lock")
            .remove(id);
        let Some(tunnel) = removed else {
            return false;
        };
        let mut child = tunnel.child.lock().await;
        let _ = child.kill().await;
        tracing::info!("[ssh] Closed tunnel id={} host={}", id, tunnel.host);
        true
    }
}

fn pick_free_port() -> Result<u16, String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    listener
        .local_addr()
        .map(|a| a.port())
        .map_err(|e| e.to_string())
}

struct ParsedSshHost {
    alias: String,
    hostname: Option<String>,
    user: Option<String>,
    port: Option<u16>,
    identity: Option<String>,
}

pub fn parse_ssh_config(content: &str) -> Vec<Value> {
    let mut hosts = Vec::new();
    let mut current: Option<ParsedSshHost> = None;

    let flush = |hosts: &mut Vec<Value>, item: Option<ParsedSshHost>| {
        let Some(h) = item else {
            return;
        };
        if h.alias.contains('*') || h.alias.contains('?') {
            return;
        }
        hosts.push(json!({
            "host": h.alias,
            "hostname": h.hostname.unwrap_or_else(|| h.alias.clone()),
            "user": h.user,
            "port": h.port.unwrap_or(22),
            "identityFile": h.identity,
        }));
    };

    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        let val = parts.collect::<Vec<_>>().join(" ");
        if val.is_empty() {
            continue;
        }
        match key.to_ascii_lowercase().as_str() {
            "host" => {
                flush(&mut hosts, current.take());
                current = Some(ParsedSshHost {
                    alias: val,
                    hostname: None,
                    user: None,
                    port: None,
                    identity: None,
                });
            }
            "hostname" => {
                if let Some(ref mut c) = current {
                    c.hostname = Some(val);
                }
            }
            "user" => {
                if let Some(ref mut c) = current {
                    c.user = Some(val);
                }
            }
            "port" => {
                if let Some(ref mut c) = current {
                    c.port = val.parse::<u16>().ok();
                }
            }
            "identityfile" => {
                if let Some(ref mut c) = current {
                    c.identity = Some(Path::new(&val).to_string_lossy().to_string());
                }
            }
            _ => {}
        }
    }
    flush(&mut hosts, current);
    hosts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ssh_config_hosts() {
        let cfg = r#"
# Example config
Host *
    ServerAliveInterval 60

Host prod-box
    HostName 10.0.0.15
    User ubuntu
    Port 2222
    IdentityFile ~/.ssh/id_ed25519
"#;
        let hosts = parse_ssh_config(cfg);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0]["host"], "prod-box");
        assert_eq!(hosts[0]["hostname"], "10.0.0.15");
        assert_eq!(hosts[0]["user"], "ubuntu");
        assert_eq!(hosts[0]["port"], 2222);
    }
}
