use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BrowserModeConfig {
    pub mode: String, // "headless" | "visible" | "cdp"
    #[serde(default)]
    pub cdp_url: String,
    #[serde(default)]
    pub executable: String,
}

impl Default for BrowserModeConfig {
    fn default() -> Self {
        Self {
            mode: "headless".to_string(),
            cdp_url: String::new(),
            executable: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestorableTab {
    pub url: String,
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SavedSessionState {
    pub tabs: Vec<RestorableTab>,
    #[serde(default)]
    pub active_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct StoredAccess {
    #[serde(default)]
    approved_origins: Vec<String>,
    #[serde(default)]
    site_permissions: HashMap<String, HashMap<String, bool>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingApproval {
    pub id: String,
    pub tab_id: String,
    pub origin: String,
    pub action: String,
    pub detail: String,
    pub kind: String, // "origin" | "permission"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission: Option<String>,
}

pub struct AccessState {
    access_path: PathBuf,
    mode_path: PathBuf,
    session_path: PathBuf,
    approved_origins: RwLock<HashSet<String>>,
    site_permissions: RwLock<HashMap<String, HashMap<String, bool>>>,
    once_approvals: RwLock<HashSet<String>>,
    pending_approvals: RwLock<Vec<PendingApproval>>,
    mode: RwLock<BrowserModeConfig>,
    saved_session: RwLock<SavedSessionState>,
}

impl AccessState {
    pub fn load(base_dir: &Path) -> Self {
        let access_path = base_dir.join("browser-access.json");
        let mode_path = base_dir.join("browser-mode.json");
        let session_path = base_dir.join("browser-session.json");

        let stored: StoredAccess = fs::read_to_string(&access_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let mode: BrowserModeConfig = fs::read_to_string(&mode_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let saved_session: SavedSessionState = fs::read_to_string(&session_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

        Self {
            access_path,
            mode_path,
            session_path,
            approved_origins: RwLock::new(stored.approved_origins.into_iter().collect()),
            site_permissions: RwLock::new(stored.site_permissions),
            once_approvals: RwLock::new(HashSet::new()),
            pending_approvals: RwLock::new(Vec::new()),
            mode: RwLock::new(mode),
            saved_session: RwLock::new(saved_session),
        }
    }

    fn persist_access(&self) {
        let mut origins: Vec<String> = self
            .approved_origins
            .read()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default();
        origins.sort();
        let perms = self
            .site_permissions
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let payload = StoredAccess {
            approved_origins: origins,
            site_permissions: perms,
        };
        if let Some(parent) = self.access_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(&payload) {
            let _ = fs::write(&self.access_path, text);
        }
    }

    pub fn get_mode(&self) -> BrowserModeConfig {
        self.mode.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn set_mode(&self, next: BrowserModeConfig) -> BrowserModeConfig {
        let normalized_mode = match next.mode.trim().to_ascii_lowercase().as_str() {
            "visible" | "window" => "visible",
            "cdp" | "external" => "cdp",
            _ => "headless",
        };
        let cfg = BrowserModeConfig {
            mode: normalized_mode.to_string(),
            cdp_url: next.cdp_url.trim().trim_end_matches('/').to_string(),
            executable: next.executable.trim().to_string(),
        };
        if let Ok(mut g) = self.mode.write() {
            *g = cfg.clone();
        }
        if let Some(parent) = self.mode_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(&cfg) {
            let _ = fs::write(&self.mode_path, text);
        }
        cfg
    }

    pub fn set_mode_values(&self, mode: &str, cdp_url: &str, executable: &str) -> BrowserModeConfig {
        self.set_mode(BrowserModeConfig {
            mode: mode.to_string(),
            cdp_url: cdp_url.to_string(),
            executable: executable.to_string(),
        })
    }

    pub fn snapshot(&self) -> Value {
        let mut origins: Vec<String> = self
            .approved_origins
            .read()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default();
        origins.sort();
        let perms = self
            .site_permissions
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let pending = self
            .pending_approvals
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        json!({
            "approvedOrigins": origins,
            "sitePermissions": perms,
            "pendingApprovals": pending,
            "mode": self.get_mode(),
        })
    }

    pub fn is_origin_allowed(&self, raw_url: &str) -> bool {
        if is_local_origin(raw_url) {
            return true;
        }
        let Some(origin) = origin_of(raw_url) else {
            return true;
        };
        if self
            .approved_origins
            .read()
            .is_ok_and(|g| g.contains(&origin))
        {
            return true;
        }
        self.once_approvals
            .read()
            .is_ok_and(|g| g.contains(&origin))
    }

    pub fn approve_origin(&self, origin: &str, always: bool) {
        let norm = origin_of(origin).unwrap_or_else(|| origin.trim().to_string());
        if norm.is_empty() {
            return;
        }
        if always {
            if let Ok(mut g) = self.approved_origins.write() {
                g.insert(norm.clone());
            }
            self.persist_access();
        } else if let Ok(mut g) = self.once_approvals.write() {
            g.insert(norm.clone());
        }
        if let Ok(mut p) = self.pending_approvals.write() {
            p.retain(|item| item.origin != norm || item.kind != "origin");
        }
    }

    pub fn revoke_origin(&self, origin: &str) {
        let norm = origin_of(origin).unwrap_or_else(|| origin.trim().to_string());
        if let Ok(mut g) = self.approved_origins.write() {
            g.remove(&norm);
        }
        if let Ok(mut o) = self.once_approvals.write() {
            o.remove(&norm);
        }
        self.persist_access();
    }

    pub fn set_site_permission(&self, origin: &str, permission: &str, grant: bool) {
        let norm = origin_of(origin).unwrap_or_else(|| origin.trim().to_string());
        let perm = permission.trim().to_ascii_lowercase();
        if norm.is_empty() || perm.is_empty() {
            return;
        }
        if let Ok(mut g) = self.site_permissions.write() {
            g.entry(norm.clone()).or_default().insert(perm.clone(), grant);
        }
        self.persist_access();
        if let Ok(mut p) = self.pending_approvals.write() {
            p.retain(|item| !(item.origin == norm && item.permission.as_deref() == Some(perm.as_str())));
        }
    }

    pub fn queue_approval(
        &self,
        tab_id: &str,
        origin: &str,
        action: &str,
        detail: &str,
        kind: &str,
        permission: Option<&str>,
    ) -> PendingApproval {
        let item = PendingApproval {
            id: format!("apr_{}", uuid::Uuid::new_v4().simple()),
            tab_id: tab_id.to_string(),
            origin: origin.to_string(),
            action: action.to_string(),
            detail: detail.to_string(),
            kind: kind.to_string(),
            permission: permission.map(str::to_string),
        };
        if let Ok(mut g) = self.pending_approvals.write() {
            if !g.iter().any(|x| x.origin == item.origin && x.kind == item.kind && x.permission == item.permission) {
                g.push(item.clone());
                if g.len() > 20 {
                    g.remove(0);
                }
            }
        }
        item
    }

    pub fn resolve_approval(&self, id: &str, decision: &str) -> Option<PendingApproval> {
        let removed = if let Ok(mut g) = self.pending_approvals.write() {
            let pos = g.iter().position(|x| x.id == id)?;
            Some(g.remove(pos))
        } else {
            None
        }?;

        let norm_dec = decision.trim().to_ascii_lowercase();
        match (removed.kind.as_str(), norm_dec.as_str()) {
            ("origin", "always") => self.approve_origin(&removed.origin, true),
            ("origin", "once") => self.approve_origin(&removed.origin, false),
            ("permission", "always" | "once") => {
                if let Some(ref perm) = removed.permission {
                    self.set_site_permission(&removed.origin, perm, true);
                }
            }
            ("permission", "deny") => {
                if let Some(ref perm) = removed.permission {
                    self.set_site_permission(&removed.origin, perm, false);
                }
            }
            _ => {}
        }
        Some(removed)
    }

    pub fn save_session(&self, tabs: Vec<RestorableTab>, active_url: String) {
        let filtered: Vec<RestorableTab> = tabs
            .into_iter()
            .filter(|t| !t.url.is_empty() && t.url != "about:blank")
            .take(20)
            .collect();
        let next = SavedSessionState {
            tabs: filtered,
            active_url,
        };
        if let Ok(mut g) = self.saved_session.write() {
            *g = next.clone();
        }
        if let Some(parent) = self.session_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(&next) {
            let _ = fs::write(&self.session_path, text);
        }
    }

    pub fn load_session(&self) -> SavedSessionState {
        self.saved_session.read().map(|g| g.clone()).unwrap_or_default()
    }
}

pub fn origin_of(raw_url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(raw_url).ok()?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return None;
    }
    Some(parsed.origin().ascii_serialization())
}

pub fn is_local_origin(raw_url: &str) -> bool {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return true;
    }
    let Ok(parsed) = reqwest::Url::parse(trimmed) else {
        return false;
    };
    if parsed.scheme() == "file" {
        return true;
    }
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return false;
    }
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    host == "localhost"
        || host == "127.0.0.1"
        || host == "::1"
        || host == "[::1]"
        || host.ends_with(".localhost")
}

/// Detects login, 2FA, CAPTCHA, or payment pages where automation should pause for user handoff.
pub fn detect_human_handoff_reason(raw_url: &str, title: &str) -> Option<&'static str> {
    let target = format!("{raw_url} {title}").to_ascii_lowercase();
    if [
        "checkout.stripe.com",
        "paypal.com/checkout",
        "checkout.mercadopago",
        "pagseguro.uol.com",
    ]
    .iter()
    .any(|p| target.contains(p))
    {
        return Some("payment");
    }
    if [
        "challenges.cloudflare.com",
        "recaptcha",
        "hcaptcha",
        "arkoselabs",
        "captcha",
    ]
    .iter()
    .any(|p| target.contains(p))
    {
        return Some("captcha");
    }
    if [
        "accounts.google.com/",
        "github.com/login",
        "login.microsoftonline.com",
        "/oauth/authorize",
        "/2fa",
        "/two-factor",
    ]
    .iter()
    .any(|p| target.contains(p))
    {
        return Some("login");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_and_handoff_detection() {
        assert!(is_local_origin("about:blank"));
        assert!(is_local_origin("http://127.0.0.1:4097/"));
        assert!(is_local_origin("http://localhost:5173/app"));
        assert!(!is_local_origin("https://example.com/"));
        assert_eq!(
            origin_of("https://example.com/path?a=1").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            detect_human_handoff_reason("https://github.com/login", "Sign in"),
            Some("login")
        );
        assert_eq!(
            detect_human_handoff_reason("https://challenges.cloudflare.com/turnstile", ""),
            Some("captcha")
        );
        assert_eq!(
            detect_human_handoff_reason("https://checkout.stripe.com/c/pay/cs_test", ""),
            Some("payment")
        );
        assert_eq!(detect_human_handoff_reason("https://example.com", "Home"), None);
    }

    #[test]
    fn access_state_persists_approvals_and_permissions() {
        let dir = std::env::temp_dir().join(format!("onethy-access-test-{}", uuid::Uuid::new_v4().simple()));
        let state = AccessState::load(&dir);
        assert!(!state.is_origin_allowed("https://example.com/page"));
        let pending = state.queue_approval("t1", "https://example.com", "click", "#btn", "origin", None);
        let resolved = state.resolve_approval(&pending.id, "always");
        assert!(resolved.is_some());
        assert!(state.is_origin_allowed("https://example.com/other"));
        state.set_site_permission("https://example.com", "clipboard-read", true);
        let reloaded = AccessState::load(&dir);
        assert!(reloaded.is_origin_allowed("https://example.com/other"));
        let snap = reloaded.snapshot();
        assert_eq!(snap["sitePermissions"]["https://example.com"]["clipboard-read"], true);
        let _ = fs::remove_dir_all(dir);
    }
}
