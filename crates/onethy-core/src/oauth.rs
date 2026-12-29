use crate::OnethyEngine;
use base64::Engine;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::time::Instant;

const DEFAULT_OAUTH_TIMEOUT_SECS: u64 = 300;
const OPENAI_DEFAULT_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const GITLAB_DEFAULT_CLIENT_ID: &str =
    "fd180700a8f9c5d5557aca231632dd0611a1135a3bb510a741d5a988a3394fa7";

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Debug, Clone)]
pub struct OAuthAttempt {
    pub id: String,
    pub integration_id: String,
    pub status: String,
    pub mode: String,
    pub instructions: String,
    pub verification_uri: String,
    pub created_ms: u64,
    pub expires_ms: u64,
    pub error: Option<String>,
}

impl OAuthAttempt {
    pub fn to_attempt_json(&self) -> Value {
        json!({
            "attemptID": self.id,
            "url": self.verification_uri,
            "instructions": self.instructions,
            "mode": self.mode,
            "time": {
                "created": self.created_ms,
                "expires": self.expires_ms
            }
        })
    }

    pub fn to_status_json(&self) -> Value {
        let time = json!({
            "created": self.created_ms,
            "expires": self.expires_ms
        });
        match self.status.as_str() {
            "pending" => json!({
                "status": "pending",
                "time": time
            }),
            "complete" => json!({
                "status": "complete",
                "time": time
            }),
            "expired" => json!({
                "status": "expired",
                "time": time
            }),
            _ => json!({
                "status": "failed",
                "message": self.error.clone().unwrap_or_else(|| "Autorização falhou".to_string()),
                "time": time
            }),
        }
    }
}

pub struct OAuthManager {
    attempts: Arc<RwLock<HashMap<String, OAuthAttempt>>>,
    cancel_senders: Arc<RwLock<HashMap<String, watch::Sender<bool>>>>,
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
            cancel_senders: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    pub fn get_status(&self, attempt_id: &str) -> Option<Value> {
        self.attempts
            .read()
            .ok()?
            .get(attempt_id)
            .map(OAuthAttempt::to_status_json)
    }

    pub fn cancel(&self, attempt_id: &str) -> bool {
        let updated = if let Ok(mut guard) = self.attempts.write() {
            if let Some(a) = guard.get_mut(attempt_id) {
                if a.status == "pending" {
                    a.status = "cancelled".to_string();
                    a.error = Some("Autorização cancelada".to_string());
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        if let Ok(mut senders) = self.cancel_senders.write() {
            if let Some(tx) = senders.remove(attempt_id) {
                let _ = tx.send(true);
            }
        }
        updated
    }

    pub fn complete_manual(
        &self,
        engine: Arc<OnethyEngine>,
        attempt_id: &str,
        code: Option<String>,
    ) -> Result<(), String> {
        let (integration_id, status) = {
            let guard = self.attempts.read().map_err(|_| "oauth lock poisoned".to_string())?;
            let attempt = guard
                .get(attempt_id)
                .ok_or_else(|| "not_found".to_string())?;
            (attempt.integration_id.clone(), attempt.status.clone())
        };

        if status == "complete" {
            return Ok(());
        }

        if let Some(secret) = code.map(|c| c.trim().to_string()).filter(|c| !c.is_empty()) {
            engine
                .connect_integration_secret(
                    &integration_id,
                    secret,
                    Some("OAuth".to_string()),
                    "oauth",
                )
                .map_err(|e| e.to_string())?;
            mark_attempt(&self.attempts, attempt_id, "complete", None);
            if let Ok(mut senders) = self.cancel_senders.write() {
                if let Some(tx) = senders.remove(attempt_id) {
                    let _ = tx.send(true);
                }
            }
            return Ok(());
        }

        Err("Aguardando conclusão da autorização no navegador.".to_string())
    }

    pub async fn start_device_flow(
        &self,
        engine: Arc<OnethyEngine>,
        integration_id: &str,
    ) -> Result<Value, String> {
        let (code_url, token_url, client_id, payload) = match integration_id {
            "github-copilot" => (
                "https://github.com/login/device/code",
                "https://github.com/login/oauth/access_token",
                "Ov23li8tweQw6odWQebz",
                json!({ "client_id": "Ov23li8tweQw6odWQebz", "scope": "read:user" }),
            ),
            "openrouter" | "google" | "antigravity" | "openai" | "chatgpt" | "gitlab" => {
                return self.start_pkce_loopback(engine, integration_id).await;
            }
            other => {
                return Err(format!(
                    "OAuth flow not supported for integration `{other}`; use API key connection."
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
            .header("User-Agent", "opencode/latest/1.4.0/desktop")
            .json(&payload)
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
        let raw_uri = body
            .get("verification_uri_complete")
            .or_else(|| body.get("verification_uri"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let verification_uri = raw_uri.to_string();
        let interval_secs = body.get("interval").and_then(Value::as_u64).unwrap_or(5).max(3);
        let expires_in = body.get("expires_in").and_then(Value::as_u64).unwrap_or(600);

        let created_ms = now_ms();
        let expires_ms = created_ms + expires_in.saturating_mul(1000);
        let attempt_id = format!("oauth_{}", uuid::Uuid::new_v4().simple());
        let attempt = OAuthAttempt {
            id: attempt_id.clone(),
            integration_id: integration_id.to_string(),
            status: "pending".to_string(),
            mode: "auto".to_string(),
            instructions: format!("Enter code: {user_code}"),
            verification_uri,
            created_ms,
            expires_ms,
            error: None,
        };
        let initial_json = attempt.to_attempt_json();
        self.attempts
            .write()
            .expect("oauth lock")
            .insert(attempt_id.clone(), attempt);

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        self.cancel_senders
            .write()
            .expect("oauth cancel lock")
            .insert(attempt_id.clone(), cancel_tx);

        let attempts_map = Arc::clone(&self.attempts);
        let cancel_map = Arc::clone(&self.cancel_senders);
        let iid = integration_id.to_string();
        let aid = attempt_id.clone();
        let cid = client_id.to_string();
        let turl = token_url.to_string();

        tokio::spawn(async move {
            let max_polls = (expires_in / interval_secs).max(1);
            for _ in 0..max_polls {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(interval_secs)) => {}
                    _ = cancel_rx.changed() => {
                        break;
                    }
                }
                if *cancel_rx.borrow() {
                    break;
                }
                let still_pending = attempts_map
                    .read()
                    .ok()
                    .and_then(|g| g.get(&aid).map(|a| a.status == "pending"))
                    .unwrap_or(false);
                if !still_pending {
                    break;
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
                    let _ = engine.connect_integration_secret(
                        &iid,
                        token.to_string(),
                        Some("OAuth".to_string()),
                        "oauth",
                    );
                    mark_attempt(&attempts_map, &aid, "complete", None);
                    break;
                }
                if let Some(err) = val.get("error").and_then(Value::as_str) {
                    if err != "authorization_pending" && err != "slow_down" {
                        let desc = val
                            .get("error_description")
                            .and_then(Value::as_str)
                            .unwrap_or(err)
                            .to_string();
                        mark_attempt(&attempts_map, &aid, "failed", Some(desc));
                        break;
                    }
                }
            }
            mark_attempt(&attempts_map, &aid, "expired", None);
            if let Ok(mut senders) = cancel_map.write() {
                senders.remove(&aid);
            }
        });

        Ok(initial_json)
    }

    async fn start_pkce_loopback(
        &self,
        engine: Arc<OnethyEngine>,
        integration_id: &str,
    ) -> Result<Value, String> {
        let verifier = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let challenge = pkce_challenge_s256(&verifier);
        let state = uuid::Uuid::new_v4().simple().to_string();

        let (listener, callback_path, callback_url, verification_uri, target_integration, token_url, client_id, is_openrouter) =
            match integration_id {
                "openrouter" => {
                    let listener = TcpListener::bind("127.0.0.1:0")
                        .await
                        .map_err(|e| format!("Falha ao abrir porta local OAuth: {e}"))?;
                    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
                    let cb = format!("http://127.0.0.1:{port}/callback");
                    let uri = format!(
                        "https://openrouter.ai/auth?callback_url={}&code_challenge={challenge}&code_challenge_method=S256",
                        url_encode_minimal(&cb)
                    );
                    (
                        listener,
                        "/callback",
                        cb,
                        uri,
                        "openrouter",
                        "https://openrouter.ai/api/v1/auth/keys".to_string(),
                        String::new(),
                        true,
                    )
                }
                "openai" | "chatgpt" => {
                    let listener = match TcpListener::bind("127.0.0.1:1455").await {
                        Ok(l) => l,
                        Err(_) => TcpListener::bind("127.0.0.1:1457").await.map_err(|_| {
                            "O login OAuth da OpenAI precisa da porta local 1455 ou 1457 livre. Feche outros processos usando essas portas ou conecte via API Key.".to_string()
                        })?,
                    };
                    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
                    let cb = format!("http://localhost:{port}/auth/callback");
                    let cid = std::env::var("OPENAI_OAUTH_CLIENT_ID")
                        .ok()
                        .filter(|v| !v.trim().is_empty())
                        .unwrap_or_else(|| OPENAI_DEFAULT_CLIENT_ID.to_string());
                    let uri = format!(
                        "https://auth.openai.com/oauth/authorize?response_type=code&client_id={}&redirect_uri={}&scope={}&code_challenge={challenge}&code_challenge_method=S256&id_token_add_organizations=true&codex_cli_simplified_flow=true&state={state}&originator=opencode",
                        url_encode_minimal(&cid),
                        url_encode_minimal(&cb),
                        url_encode_minimal("openid profile email offline_access"),
                    );
                    (
                        listener,
                        "/auth/callback",
                        cb,
                        uri,
                        integration_id,
                        "https://auth.openai.com/oauth/token".to_string(),
                        cid,
                        false,
                    )
                }
                "gitlab" => {
                    let listener = TcpListener::bind("127.0.0.1:8080").await.map_err(|_| {
                        "O login OAuth do GitLab precisa da porta local 8080 livre. Feche outros processos usando essa porta ou conecte via API Key.".to_string()
                    })?;
                    let cb = "http://127.0.0.1:8080/callback".to_string();
                    let cid = std::env::var("GITLAB_OAUTH_CLIENT_ID")
                        .ok()
                        .filter(|v| !v.trim().is_empty())
                        .unwrap_or_else(|| GITLAB_DEFAULT_CLIENT_ID.to_string());
                    let uri = format!(
                        "https://gitlab.com/oauth/authorize?client_id={}&redirect_uri={}&response_type=code&scope=api&code_challenge={challenge}&code_challenge_method=S256&state={state}",
                        url_encode_minimal(&cid),
                        url_encode_minimal(&cb),
                    );
                    (
                        listener,
                        "/callback",
                        cb,
                        uri,
                        "gitlab",
                        "https://gitlab.com/oauth/token".to_string(),
                        cid,
                        false,
                    )
                }
                "google" | "antigravity" => {
                    let cid = std::env::var("GOOGLE_OAUTH_CLIENT_ID")
                        .ok()
                        .filter(|v| !v.trim().is_empty())
                        .ok_or_else(|| {
                            "Login OAuth do Google exige a variável GOOGLE_OAUTH_CLIENT_ID configurada. Use a opção Chave de API (API Key) para conectar o Gemini agora.".to_string()
                        })?;
                    let listener = TcpListener::bind("127.0.0.1:0")
                        .await
                        .map_err(|e| format!("Falha ao abrir porta local OAuth: {e}"))?;
                    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
                    let cb = format!("http://127.0.0.1:{port}/callback");
                    let uri = format!(
                        "https://accounts.google.com/o/oauth2/v2/auth?client_id={}&redirect_uri={}&response_type=code&scope={}&code_challenge={challenge}&code_challenge_method=S256&state={state}",
                        url_encode_minimal(&cid),
                        url_encode_minimal(&cb),
                        url_encode_minimal("openid email profile"),
                    );
                    (
                        listener,
                        "/callback",
                        cb,
                        uri,
                        integration_id,
                        "https://oauth2.googleapis.com/token".to_string(),
                        cid,
                        false,
                    )
                }
                other => return Err(format!("Unsupported PKCE integration `{other}`")),
            };

        let created_ms = now_ms();
        let expires_ms = created_ms + DEFAULT_OAUTH_TIMEOUT_SECS * 1000;
        let attempt_id = format!("oauth_{}", uuid::Uuid::new_v4().simple());
        let attempt = OAuthAttempt {
            id: attempt_id.clone(),
            integration_id: target_integration.to_string(),
            status: "pending".to_string(),
            mode: "auto".to_string(),
            instructions:
                "Conclua a autorização no navegador. Esta janela será atualizada automaticamente."
                    .to_string(),
            verification_uri,
            created_ms,
            expires_ms,
            error: None,
        };
        let initial_json = attempt.to_attempt_json();
        self.attempts
            .write()
            .expect("oauth lock")
            .insert(attempt_id.clone(), attempt);

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        self.cancel_senders
            .write()
            .expect("oauth cancel lock")
            .insert(attempt_id.clone(), cancel_tx);

        let attempts_map = Arc::clone(&self.attempts);
        let cancel_map = Arc::clone(&self.cancel_senders);
        let aid = attempt_id.clone();
        let iid = target_integration.to_string();

        tokio::spawn(async move {
            let deadline = Instant::now() + Duration::from_secs(DEFAULT_OAUTH_TIMEOUT_SECS);
            let mut received: Option<(tokio::net::TcpStream, String)> = None;

            loop {
                let accept_res = tokio::select! {
                    res = listener.accept() => res,
                    _ = tokio::time::sleep_until(deadline) => {
                        mark_attempt(
                            &attempts_map,
                            &aid,
                            "expired",
                            Some("Tempo esgotado aguardando callback OAuth".to_string()),
                        );
                        break;
                    }
                    _ = cancel_rx.changed() => {
                        break;
                    }
                };
                let Ok((mut socket, _)) = accept_res else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let first_line = req_text.lines().next().unwrap_or("");
                let full_path = first_line.split_whitespace().nth(1).unwrap_or("");
                let (route_path, query) = full_path
                    .split_once('?')
                    .unwrap_or((full_path, ""));

                if route_path != callback_path {
                    let not_found = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = socket.write_all(not_found.as_bytes()).await;
                    continue;
                }

                received = Some((socket, query.to_string()));
                break;
            }

            if let Some((mut socket, query)) = received {
                let mut code: Option<String> = None;
                let mut ret_state: Option<String> = None;
                let mut oauth_error: Option<String> = None;
                let mut oauth_error_desc: Option<String> = None;

                for pair in query.split('&') {
                    if let Some((k, v)) = pair.split_once('=') {
                        match k {
                            "code" => code = Some(url_decode_minimal(v)),
                            "state" => ret_state = Some(url_decode_minimal(v)),
                            "error" => oauth_error = Some(url_decode_minimal(v)),
                            "error_description" => oauth_error_desc = Some(url_decode_minimal(v)),
                            _ => {}
                        }
                    }
                }

                if let Some(err) = oauth_error {
                    let msg = oauth_error_desc.unwrap_or(err);
                    let html = format!(
                        "<html><body style='font-family:sans-serif;background:#02050c;color:#f8fafc;padding:40px;text-align:center'><h2>Falha na autenticação</h2><p>{msg}</p></body></html>"
                    );
                    let http_resp = format!(
                        "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
                        html.len()
                    );
                    let _ = socket.write_all(http_resp.as_bytes()).await;
                    mark_attempt(&attempts_map, &aid, "failed", Some(msg));
                } else {
                    let html = if is_openrouter {
                        "<html><body style='font-family:sans-serif;background:#02050c;color:#f8fafc;padding:40px;text-align:center'><h2>Autenticação OpenRouter concluída!</h2><p>Você pode fechar esta aba e voltar para o OnethyCode.</p></body></html>"
                    } else {
                        "<html><body style='font-family:sans-serif;background:#02050c;color:#f8fafc;padding:40px;text-align:center'><h2>Autenticação concluída!</h2><p>Você pode fechar esta aba e voltar para o OnethyCode.</p></body></html>"
                    };
                    let http_resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
                        html.len()
                    );
                    let _ = socket.write_all(http_resp.as_bytes()).await;

                    let valid_code = code.filter(|c| !c.is_empty());
                    if let Some(auth_code) = valid_code {
                        if !is_openrouter && ret_state.as_deref() != Some(state.as_str()) {
                            mark_attempt(
                                &attempts_map,
                                &aid,
                                "failed",
                                Some("Estado OAuth inválido".to_string()),
                            );
                        } else if let Ok(client) = reqwest::Client::builder()
                            .timeout(Duration::from_secs(20))
                            .build()
                        {
                            let token_res = if is_openrouter {
                                client
                                    .post(&token_url)
                                    .json(&json!({
                                        "code": auth_code,
                                        "code_verifier": verifier,
                                        "code_challenge_method": "S256"
                                    }))
                                    .send()
                                    .await
                            } else {
                                client
                                    .post(&token_url)
                                    .form(&[
                                        ("grant_type", "authorization_code"),
                                        ("code", auth_code.as_str()),
                                        ("redirect_uri", callback_url.as_str()),
                                        ("client_id", client_id.as_str()),
                                        ("code_verifier", verifier.as_str()),
                                    ])
                                    .send()
                                    .await
                            };

                            match token_res {
                                Ok(resp) => {
                                    let status = resp.status();
                                    let val: Value =
                                        resp.json().await.unwrap_or_else(|_| json!({}));
                                    if !status.is_success() {
                                        mark_attempt(
                                            &attempts_map,
                                            &aid,
                                            "failed",
                                            Some(format!("HTTP {status}: {val}")),
                                        );
                                    } else {
                                        let secret = if is_openrouter {
                                            val.get("key").and_then(Value::as_str)
                                        } else {
                                            val.get("access_token").and_then(Value::as_str)
                                        };
                                        if let Some(secret) = secret.filter(|s| !s.is_empty()) {
                                            if iid == "openai" || iid == "chatgpt" {
                                                if let Some(rt) = val
                                                    .get("refresh_token")
                                                    .and_then(Value::as_str)
                                                    .filter(|s| !s.trim().is_empty())
                                                {
                                                    let _ = engine.store.put_setting(
                                                        "openai_oauth_refresh_token",
                                                        rt.trim(),
                                                    );
                                                }
                                            }
                                            let _ = engine.connect_integration_secret(
                                                &iid,
                                                secret.to_string(),
                                                Some("OAuth".to_string()),
                                                "oauth",
                                            );
                                            mark_attempt(&attempts_map, &aid, "complete", None);
                                        } else {
                                            mark_attempt(
                                                &attempts_map,
                                                &aid,
                                                "failed",
                                                Some("Resposta OAuth sem token/chave".to_string()),
                                            );
                                        }
                                    }
                                }
                                Err(err) => {
                                    mark_attempt(
                                        &attempts_map,
                                        &aid,
                                        "failed",
                                        Some(format!("Falha ao trocar código OAuth por token: {err}")),
                                    );
                                }
                            }
                        } else {
                            mark_attempt(
                                &attempts_map,
                                &aid,
                                "failed",
                                Some("Falha ao criar cliente HTTP OAuth".to_string()),
                            );
                        }
                    } else {
                        mark_attempt(
                            &attempts_map,
                            &aid,
                            "failed",
                            Some("Callback OAuth sem parâmetro code".to_string()),
                        );
                    }
                }
            }

            if let Ok(mut senders) = cancel_map.write() {
                senders.remove(&aid);
            }
        });

        Ok(initial_json)
    }

    pub async fn refresh_openai_token(
        refresh_token: &str,
    ) -> Result<(String, Option<String>), String> {
        let client = reqwest::Client::builder()
            .http1_only()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| e.to_string())?;
        let cid = std::env::var("OPENAI_OAUTH_CLIENT_ID")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| OPENAI_DEFAULT_CLIENT_ID.to_string());
        let resp = client
            .post("https://auth.openai.com/oauth/token")
            .header("User-Agent", "opencode/latest/1.4.0/desktop")
            .form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("client_id", cid.as_str()),
            ])
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("OAuth refresh HTTP {}", resp.status()));
        }
        let val: Value = resp.json().await.map_err(|e| e.to_string())?;
        let access = val
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "OAuth refresh missing access_token".to_string())?
            .to_string();
        let next_refresh = val
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string);
        Ok((access, next_refresh))
    }
}

fn mark_attempt(
    attempts_map: &Arc<RwLock<HashMap<String, OAuthAttempt>>>,
    attempt_id: &str,
    status: &str,
    error: Option<String>,
) {
    if let Ok(mut g) = attempts_map.write() {
        if let Some(a) = g.get_mut(attempt_id) {
            if a.status == "pending" {
                a.status = status.to_string();
                a.error = error;
            }
        }
    }
}

fn url_encode_minimal(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn url_decode_minimal(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

pub fn pkce_challenge_s256(verifier: &str) -> String {
    let digest = sha256(verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_s256_matches_rfc7636_vector() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(pkce_challenge_s256(verifier), expected);
    }

    #[test]
    fn attempt_and_status_json_match_protocol_schema() {
        let mut attempt = OAuthAttempt {
            id: "oauth_123".to_string(),
            integration_id: "openrouter".to_string(),
            status: "pending".to_string(),
            mode: "auto".to_string(),
            instructions: "Authorize in browser".to_string(),
            verification_uri: "https://openrouter.ai/auth?callback_url=http://127.0.0.1:9999/callback".to_string(),
            created_ms: 1000,
            expires_ms: 2000,
            error: None,
        };
        let initial = attempt.to_attempt_json();
        assert_eq!(initial["attemptID"], "oauth_123");
        assert_eq!(initial["mode"], "auto");
        assert_eq!(initial["instructions"], "Authorize in browser");
        assert!(initial["url"].as_str().unwrap().contains("openrouter.ai/auth"));
        assert_eq!(initial["time"]["created"], 1000);
        assert_eq!(initial["time"]["expires"], 2000);

        let pending = attempt.to_status_json();
        assert_eq!(pending["status"], "pending");
        assert_eq!(pending["time"]["created"], 1000);
        assert_eq!(pending["time"]["expires"], 2000);

        attempt.status = "complete".to_string();
        assert_eq!(attempt.to_status_json()["status"], "complete");

        attempt.status = "expired".to_string();
        assert_eq!(attempt.to_status_json()["status"], "expired");

        attempt.status = "failed".to_string();
        attempt.error = Some("access_denied".to_string());
        let failed = attempt.to_status_json();
        assert_eq!(failed["status"], "failed");
        assert_eq!(failed["message"], "access_denied");
    }

    #[tokio::test]
    async fn cancel_updates_status_and_signals_watcher() {
        let manager = OAuthManager::new();
        let (tx, rx) = watch::channel(false);
        manager.attempts.write().unwrap().insert(
            "oauth_cancel_test".to_string(),
            OAuthAttempt {
                id: "oauth_cancel_test".to_string(),
                integration_id: "openrouter".to_string(),
                status: "pending".to_string(),
                mode: "auto".to_string(),
                instructions: "test".to_string(),
                verification_uri: "https://example.com".to_string(),
                created_ms: 1,
                expires_ms: 2,
                error: None,
            },
        );
        manager
            .cancel_senders
            .write()
            .unwrap()
            .insert("oauth_cancel_test".to_string(), tx);

        assert!(manager.cancel("oauth_cancel_test"));
        assert!(*rx.borrow());
        let st = manager.get_status("oauth_cancel_test").unwrap();
        assert_eq!(st["status"], "failed");
        assert_eq!(st["message"], "Autorização cancelada");
        assert!(manager.cancel_senders.read().unwrap().is_empty());
    }
}
