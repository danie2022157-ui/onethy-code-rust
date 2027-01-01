use crate::{BrowserError, BrowserResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use url::Url;

pub const MAX_UPLOAD_FILES: usize = 16;
pub const MAX_UPLOAD_BYTES: u64 = 25 * 1024 * 1024;
pub const MAX_URL_BYTES: usize = 16_384;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavigationActor {
    /// Human interacting directly with the browser UI (localhost dev servers allowed).
    User,
    /// AI agent navigating autonomously (SSRF and private-network guards enforced unless explicitly allowed).
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SitePermission {
    pub origin: String,
    pub permission: String,
    pub allow: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionDecisionEntry {
    pub origin: String,
    pub permission: String,
    pub allow: bool,
    pub updated_at_ms: i64,
}

/// Normalizes user-entered addresses (adds `https://` or `http://` for localhost, or search URL).
pub fn normalize_address(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return "about:blank".to_string();
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed.to_string();
    }
    if trimmed.starts_with("localhost")
        || trimmed.starts_with("127.0.0.1")
        || trimmed.starts_with("[::1]")
    {
        return format!("http://{trimmed}");
    }
    if !trimmed.contains(' ') && trimmed.contains('.') {
        return format!("https://{trimmed}");
    }
    format!(
        "https://duckduckgo.com/?q={}",
        url::form_urlencoded::byte_serialize(trimmed.as_bytes()).collect::<String>()
    )
}

/// Validates and sanitizes navigation URLs with SSRF and scheme protection.
/// - Blocks dangerous schemes (`javascript:`, `data:`, `vbscript:`, `blob:`, `file:` unless explicitly allowed, `chrome:`).
/// - Blocks cloud metadata IPs (`169.254.169.254`, `169.254.170.2`, `fd00:ec2::254`, `metadata.google.internal`) for ALL actors.
/// - Blocks private LAN / link-local / loopback addresses for `NavigationActor::Agent` unless host is explicitly allowlisted
///   (e.g. local dev server ports explicitly permitted by the user).
pub fn validate_navigation_url(
    raw: &str,
    actor: NavigationActor,
    allow_agent_localhost: bool,
) -> BrowserResult<String> {
    let trimmed = raw.trim();
    if trimmed.len() > MAX_URL_BYTES {
        return Err(BrowserError::SecurityDenied(
            "URL exceeds maximum allowed length".into(),
        ));
    }
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok("about:blank".to_string());
    }
    let parsed = Url::parse(trimmed)
        .map_err(|e| BrowserError::InvalidInput(format!("invalid URL `{trimmed}`: {e}")))?;

    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(BrowserError::SecurityDenied(format!(
                "blocked disallowed URL scheme `{other}:`"
            )));
        }
    }

    let host = parsed
        .host_str()
        .ok_or_else(|| BrowserError::SecurityDenied("URL missing host".into()))?
        .to_ascii_lowercase();

    // Always block cloud metadata endpoints (SSRF critical targets)
    if matches!(
        host.as_str(),
        "169.254.169.254"
            | "169.254.170.2"
            | "metadata.google.internal"
            | "metadata.goog"
            | "instance-data"
    ) {
        return Err(BrowserError::SecurityDenied(format!(
            "blocked cloud metadata host `{host}`"
        )));
    }

    let is_loopback_name = host == "localhost" || host.ends_with(".localhost");
    if let Ok(ip) = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
    {
        if is_cloud_metadata_ip(ip) {
            return Err(BrowserError::SecurityDenied(format!(
                "blocked metadata IP `{ip}`"
            )));
        }
        if actor == NavigationActor::Agent {
            if ip.is_loopback() {
                if !allow_agent_localhost {
                    return Err(BrowserError::SecurityDenied(format!(
                        "agent access to loopback host `{ip}` is blocked by SSRF policy"
                    )));
                }
            } else if is_private_or_internal_ip(ip) {
                return Err(BrowserError::SecurityDenied(format!(
                    "agent access to private/internal IP `{ip}` is blocked by SSRF policy"
                )));
            }
        }
    } else if actor == NavigationActor::Agent {
        if is_loopback_name && !allow_agent_localhost {
            return Err(BrowserError::SecurityDenied(format!(
                "agent access to local host `{host}` is blocked by SSRF policy"
            )));
        }
        if host.ends_with(".internal") || host.ends_with(".local") {
            return Err(BrowserError::SecurityDenied(format!(
                "agent access to internal domain `{host}` is blocked by SSRF policy"
            )));
        }
    }

    // Prevent SSRF against the OnethyCode internal control plane port if configured
    if actor == NavigationActor::Agent && (is_loopback_name || host == "127.0.0.1" || host == "[::1]")
    {
        if let Some(port) = parsed.port() {
            if let Ok(self_port) = std::env::var("ONETHY_DESKTOP_PORT") {
                if self_port.parse::<u16>().ok() == Some(port) {
                    return Err(BrowserError::SecurityDenied(
                        "agent cannot navigate directly to OnethyCode control plane port".into(),
                    ));
                }
            }
            if port == 4096 || port == 4097 {
                return Err(BrowserError::SecurityDenied(format!(
                    "agent cannot navigate directly to OnethyCode internal port {port}"
                )));
            }
        }
    }

    Ok(parsed.to_string())
}

fn is_cloud_metadata_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            octets[0] == 169 && octets[1] == 254
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            segs[0] == 0xfe80 || (segs[0] == 0xfd00 && segs[1] == 0x0ec2)
        }
    }
}

fn is_private_or_internal_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64) // CGNAT 100.64.0.0/10
        }
        IpAddr::V6(v6) => {
            v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xfe00) == 0xfc00 // ULA fc00::/7
                || (v6.segments()[0] & 0xffc0) == 0xfe80 // Link-local fe80::/10
        }
    }
}

/// Validates upload file paths against allowed workspace roots, file count, and size caps.
pub fn sanitize_upload_paths(
    paths: &[String],
    allowed_roots: &[PathBuf],
) -> BrowserResult<Vec<String>> {
    if paths.is_empty() {
        return Err(BrowserError::InvalidInput(
            "upload file list cannot be empty".into(),
        ));
    }
    if paths.len() > MAX_UPLOAD_FILES {
        return Err(BrowserError::SecurityDenied(format!(
            "upload exceeds maximum of {MAX_UPLOAD_FILES} files"
        )));
    }
    let canonical_roots: Vec<PathBuf> = allowed_roots
        .iter()
        .filter_map(|r| r.canonicalize().ok())
        .collect();
    let mut total_bytes: u64 = 0;
    let mut sanitized = Vec::with_capacity(paths.len());

    for raw in paths {
        let p = Path::new(raw);
        let canonical = p.canonicalize().map_err(|_| {
            BrowserError::SecurityDenied(format!("upload file does not exist or is unreadable: {raw}"))
        })?;
        let meta = std::fs::metadata(&canonical)?;
        if !meta.is_file() {
            return Err(BrowserError::SecurityDenied(format!(
                "upload target must be a regular file: {raw}"
            )));
        }
        total_bytes = total_bytes.saturating_add(meta.len());
        if total_bytes > MAX_UPLOAD_BYTES {
            return Err(BrowserError::SecurityDenied(format!(
                "upload exceeds maximum total size of {} MB",
                MAX_UPLOAD_BYTES / (1024 * 1024)
            )));
        }
        if !canonical_roots.is_empty()
            && !canonical_roots.iter().any(|root| canonical.starts_with(root))
        {
            return Err(BrowserError::SecurityDenied(format!(
                "upload file escapes allowed workspace roots: {raw}"
            )));
        }
        sanitized.push(canonical.to_string_lossy().to_string());
    }
    Ok(sanitized)
}

type ProfilePermissionsMap = BTreeMap<String, BTreeMap<(String, String), PermissionDecisionEntry>>;

/// Per-profile persisted site permissions store.
pub struct PermissionsStore {
    path: PathBuf,
    entries: RwLock<ProfilePermissionsMap>,
}

impl PermissionsStore {
    pub fn load(state_dir: &Path) -> Self {
        let path = state_dir.join("permissions.json");
        let entries = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        Self {
            path,
            entries: RwLock::new(entries),
        }
    }

    pub fn set(&self, profile_id: &str, origin: &str, permission: &str, allow: bool) {
        let entry = PermissionDecisionEntry {
            origin: origin.to_string(),
            permission: permission.to_string(),
            allow,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        if let Ok(mut map) = self.entries.write() {
            map.entry(profile_id.to_string())
                .or_default()
                .insert((origin.to_string(), permission.to_string()), entry);
        }
        self.persist();
    }

    pub fn get(&self, profile_id: &str, origin: &str, permission: &str) -> Option<bool> {
        self.entries
            .read()
            .ok()?
            .get(profile_id)?
            .get(&(origin.to_string(), permission.to_string()))
            .map(|e| e.allow)
    }

    pub fn list_for_profile(&self, profile_id: &str) -> Vec<SitePermission> {
        let Ok(map) = self.entries.read() else {
            return Vec::new();
        };
        map.get(profile_id)
            .map(|entries| {
                entries
                    .values()
                    .map(|e| SitePermission {
                        origin: e.origin.clone(),
                        permission: e.permission.clone(),
                        allow: e.allow,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn clear_profile(&self, profile_id: &str) {
        if let Ok(mut map) = self.entries.write() {
            map.remove(profile_id);
        }
        self.persist();
    }

    fn persist(&self) {
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(map) = self.entries.read() {
            if let Ok(json) = serde_json::to_string_pretty(&*map) {
                let _ = std::fs::write(&self.path, json);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_malicious_schemes_and_ssrf_targets() {
        assert!(validate_navigation_url("javascript:alert(1)", NavigationActor::User, true).is_err());
        assert!(validate_navigation_url("file:///etc/passwd", NavigationActor::User, true).is_err());
        assert!(validate_navigation_url("data:text/html,<script>", NavigationActor::Agent, true).is_err());
        assert!(validate_navigation_url("http://169.254.169.254/latest/meta-data", NavigationActor::User, true).is_err());
        assert!(validate_navigation_url("http://10.0.0.5/admin", NavigationActor::Agent, false).is_err());
        assert!(validate_navigation_url("http://192.168.1.1/", NavigationActor::Agent, false).is_err());
        assert!(validate_navigation_url("http://127.0.0.1:4097/api/config", NavigationActor::Agent, true).is_err());
        assert!(validate_navigation_url("http://localhost:3000", NavigationActor::Agent, false).is_err());
        assert!(validate_navigation_url("http://localhost:3000", NavigationActor::Agent, true).is_ok());
        assert!(validate_navigation_url("http://localhost:3000", NavigationActor::User, false).is_ok());
        assert!(validate_navigation_url("https://example.com/page", NavigationActor::Agent, false).is_ok());
    }

    #[test]
    fn enforces_upload_confinement() {
        let dir = std::env::temp_dir().join(format!("onethy-perm-test-{}", uuid::Uuid::new_v4()));
        let allowed = dir.join("workspace");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&allowed).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let ok_file = allowed.join("ok.txt");
        let bad_file = outside.join("secret.txt");
        std::fs::write(&ok_file, b"hello").unwrap();
        std::fs::write(&bad_file, b"secret").unwrap();

        let res_ok = sanitize_upload_paths(
            &[ok_file.to_string_lossy().to_string()],
            std::slice::from_ref(&allowed),
        );
        assert!(res_ok.is_ok());

        let res_bad = sanitize_upload_paths(
            &[bad_file.to_string_lossy().to_string()],
            std::slice::from_ref(&allowed),
        );
        assert!(res_bad.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn isolates_permissions_per_profile() {
        let dir = std::env::temp_dir().join(format!("onethy-pstore-{}", uuid::Uuid::new_v4()));
        let store = PermissionsStore::load(&dir);
        store.set("default", "https://example.com", "notifications", true);
        store.set("work", "https://example.com", "notifications", false);
        assert_eq!(store.get("default", "https://example.com", "notifications"), Some(true));
        assert_eq!(store.get("work", "https://example.com", "notifications"), Some(false));
        assert_eq!(store.get("incognito", "https://example.com", "notifications"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
