use crate::OnethyEngine;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct OAuthAttempt {
    pub id: String,
    pub integration_id: String,
    pub status: String,
    pub user_code: String,
    pub verification_uri: String,
    pub interval_secs: u64,
    pub expires_in: u64,
    pub error: Option<String>,
}

impl OAuthAttempt {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "attemptID": self.id,
            "integrationID": self.integration_id,
            "status": self.status,
            "userCode": self.user_code,
            "verificationUri": self.verification_uri,
            "verificationUriComplete": self.verification_uri,
            "interval": self.interval_secs,
            "expiresIn": self.expires_in,
            "error": self.error
        })
    }
}

pub struct OAuthManager {
    attempts: Arc<RwLock<HashMap<String, OAuthAttempt>>>,
}

impl Default for OAuthManager {
    fn default() -> Self {
        Self::new()
    }
}

impl OAuthManager {
    pub fn new() -> Self {
        Self {
            attempts: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn get_status(&self, attempt_id: &str) -> Option<Value> {
        self.attempts
            .read()
            .ok()?
            .get(attempt_id)
            .map(OAuthAttempt::to_json)
    }

    pub fn cancel(&self, attempt_id: &str) -> bool {
        if let Ok(mut guard) = self.attempts.write() {
            if let Some(a) = guard.get_mut(attempt_id) {
                a.status = "cancelled".to_string();
                return true;
            }
        }
        false
    }

    pub async fn start_device_flow(
        &self,
        engine: Arc<OnethyEngine>,
        integration_id: &str,
    ) -> Result<Value, String> {
        let (code_url, token_url, client_id) = match integration_id {
            "opencode" => (
                "https://opencode.ai/auth/device/code",
                "https://opencode.ai/auth/device/token",
                "opencode-cli",
            ),
            "github-copilot" => (
                "https://github.com/login/device/code",
                "https://github.com/login/oauth/access_token",
                "Iv1.b507a08c87ecfe98",
            ),
            other => {
                return Err(format!(
                    "OAuth device flow not supported for integration `{other}`; use API key connection."
                ));
            }
        };

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| e.to_string())?;

        let resp = client
            .post(code_url)
            .header("Accept", "application/json")
            .json(&json!({ "client_id": client_id, "scope": "read:user" }))
            .send()
            .await
            .map_err(|e| e.to_string())?;

        if !resp.status().is_success() {
            return Err(format!("OAuth server returned HTTP {}", resp.status()));
        }
        let body: Value = resp.json().await.map_err(|e| e.to_string())?;
        let device_code = body
            .get("device_code")
            .and_then(Value::as_str)
            .ok_or_else(|| "Missing device_code in OAuth response".to_string())?
            .to_string();
        let user_code = body
            .get("user_code")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let verification_uri = body
            .get("verification_uri_complete")
            .or_else(|| body.get("verification_uri"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let interval_secs = body.get("interval").and_then(Value::as_u64).unwrap_or(5).max(3);
        let expires_in = body.get("expires_in").and_then(Value::as_u64).unwrap_or(600);

        let attempt_id = format!("oauth_{}", uuid::Uuid::new_v4().simple());
        let attempt = OAuthAttempt {
            id: attempt_id.clone(),
            integration_id: integration_id.to_string(),
            status: "pending".to_string(),
            user_code,
            verification_uri,
            interval_secs,
            expires_in,
            error: None,
        };
        let initial_json = attempt.to_json();
        self.attempts
            .write()
            .expect("oauth lock")
            .insert(attempt_id.clone(), attempt);

        let attempts_map = Arc::clone(&self.attempts);
        let iid = integration_id.to_string();
        let aid = attempt_id.clone();
        let cid = client_id.to_string();
        let turl = token_url.to_string();

        tokio::spawn(async move {
            let max_polls = (expires_in / interval_secs).max(1);
            for _ in 0..max_polls {
                tokio::time::sleep(Duration::from_secs(interval_secs)).await;
                let still_pending = attempts_map
                    .read()
                    .ok()
                    .and_then(|g| g.get(&aid).map(|a| a.status == "pending"))
                    .unwrap_or(false);
                if !still_pending {
                    return;
                }

                let Ok(res) = client
                    .post(&turl)
                    .header("Accept", "application/json")
                    .json(&json!({
                        "client_id": cid,
                        "device_code": device_code,
                        "grant_type": "urn:ietf:params:oauth:grant-type:device_code"
                    }))
                    .send()
                    .await
                else {
                    continue;
                };
                let Ok(val) = res.json::<Value>().await else {
                    continue;
                };
                if let Some(token) = val.get("access_token").and_then(Value::as_str) {
                    let _ = engine.connect_integration_key(
                        &iid,
                        token.to_string(),
                        Some("OAuth Device".to_string()),
                    );
                    if let Ok(mut g) = attempts_map.write() {
                        if let Some(a) = g.get_mut(&aid) {
                            a.status = "completed".to_string();
                        }
                    }
                    return;
                }
                if let Some(err) = val.get("error").and_then(Value::as_str) {
                    if err != "authorization_pending" && err != "slow_down" {
                        if let Ok(mut g) = attempts_map.write() {
                            if let Some(a) = g.get_mut(&aid) {
                                a.status = "failed".to_string();
                                a.error = Some(err.to_string());
                            }
                        }
                        return;
                    }
                }
            }
            if let Ok(mut g) = attempts_map.write() {
                if let Some(a) = g.get_mut(&aid) {
                    if a.status == "pending" {
                        a.status = "expired".to_string();
                    }
                }
            }
        });

        Ok(initial_json)
    }
}
