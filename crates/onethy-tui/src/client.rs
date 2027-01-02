use anyhow::{anyhow, Result};
use futures_util::StreamExt;
use onethy_core::automode::AutoTier;
use onethy_core::OnethyEngine;
use onethy_protocol::v2::{
    AgentInfoV2, CommandInfoV2, CreateSessionRequestV2, EventEnvelopeV2, FileDiffInfoV2,
    McpServerV2, ModelInfoV2, ModelRef, PermissionRequestV2, ProjectInfoV2, PromptRequestV2,
    ProviderInfoV2, PublicSessionInfo, PublicSessionMessage, SkillInfoV2,
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;

pub async fn probe_live_server(explicit: Option<&str>) -> Option<String> {
    if explicit.is_none() {
        if let Some(elected) = onethy_core::daemon::probe_elected_service().await {
            return Some(elected.url);
        }
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(600))
        .build()
        .ok()?;
    let candidates: Vec<String> = if let Some(url) = explicit {
        vec![url.trim_end_matches('/').to_string()]
    } else {
        vec![
            "http://127.0.0.1:4097".to_string(),
            "http://127.0.0.1:4096".to_string(),
        ]
    };
    for base in candidates {
        let probe_url = format!("{base}/api/info");
        if let Ok(resp) = client.get(&probe_url).send().await {
            if resp.status().is_success() {
                return Some(base);
            }
        }
    }
    None
}

#[derive(Clone)]
pub struct RemoteClient {
    base_url: String,
    http: reqwest::Client,
    events: broadcast::Sender<EventEnvelopeV2>,
}

impl RemoteClient {
    pub fn connect(base_url: String) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_default();
        // Keep a dedicated client without a total request timeout so long-lived SSE
        // streams are not disconnected every 30s mid-generation.
        let sse_http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .http1_only()
            .build()
            .unwrap_or_default();
        let (tx, _) = broadcast::channel(512);
        let sse_url = format!("{}/api/event", base_url.trim_end_matches('/'));
        let sse_tx = tx.clone();

        tokio::spawn(async move {
            loop {
                let Ok(resp) = sse_http.get(&sse_url).send().await else {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                };
                if !resp.status().is_success() {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }
                let mut stream = resp.bytes_stream();
                let mut buf = String::new();
                while let Some(Ok(chunk)) = stream.next().await {
                    buf.push_str(&String::from_utf8_lossy(&chunk));
                    while let Some(pos) = buf.find('\n') {
                        let line = buf[..pos].trim_end_matches('\r').to_string();
                        buf.drain(..=pos);
                        if let Some(data) = line.strip_prefix("data:") {
                            if let Ok(evt) =
                                serde_json::from_str::<EventEnvelopeV2>(data.trim())
                            {
                                let _ = sse_tx.send(evt);
                            }
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });

        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            http,
            events: tx,
        }
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }
}

#[derive(Clone)]
pub enum TuiBackend {
    Local(Arc<OnethyEngine>),
    Remote(RemoteClient),
}

impl TuiBackend {
    pub fn connection_label(&self) -> String {
        match self {
            Self::Local(_) => "LOCAL".to_string(),
            Self::Remote(r) => format!("REMOTE {}", r.base_url()),
        }
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<EventEnvelopeV2> {
        match self {
            Self::Local(engine) => engine.subscribe_v2(),
            Self::Remote(remote) => remote.events.subscribe(),
        }
    }

    pub async fn list_sessions(&self) -> Result<Vec<PublicSessionInfo>> {
        match self {
            Self::Local(engine) => Ok(engine.list_sessions_v2(Some(false), None, None, 100)?),
            Self::Remote(remote) => {
                let val: Value = remote
                    .http
                    .get(remote.url("/api/session?archived=false&limit=100"))
                    .send()
                    .await?
                    .json()
                    .await?;
                Ok(serde_json::from_value(val["data"].clone()).unwrap_or_default())
            }
        }
    }

    pub async fn create_session(&self, dir: &str, title: Option<String>) -> Result<PublicSessionInfo> {
        let req = CreateSessionRequestV2 {
            title,
            ..Default::default()
        };
        match self {
            Self::Local(engine) => Ok(engine.create_session_v2(dir, req)?),
            Self::Remote(remote) => {
                let mut last_err = None;
                for attempt in 0..4 {
                    match remote
                        .http
                        .post(remote.url("/api/session"))
                        .header("x-onethy-directory", dir)
                        .json(&req)
                        .send()
                        .await
                    {
                        Ok(resp) => {
                            if !resp.status().is_success() {
                                return Err(anyhow!("create session returned {}", resp.status()));
                            }
                            let val: Value = resp.json().await?;
                            return Ok(serde_json::from_value(val["data"].clone())?);
                        }
                        Err(err) if err.is_connect() && attempt < 3 => {
                            last_err = Some(err);
                            tokio::time::sleep(Duration::from_millis(350)).await;
                        }
                        Err(err) => {
                            if err.is_connect() {
                                return Err(anyhow!(
                                    "Servidor {} indisponivel ({err}). Reinicie o onethydev ou reabra a TUI em modo local.",
                                    remote.base_url()
                                ));
                            }
                            return Err(err.into());
                        }
                    }
                }
                let err = last_err.expect("connect retry error");
                Err(anyhow!(
                    "Servidor {} indisponivel ({err}). Reinicie o onethydev ou reabra a TUI em modo local.",
                    remote.base_url()
                ))
            }
        }
    }

    pub async fn delete_session(&self, session_id: &str) -> Result<()> {
        match self {
            Self::Local(engine) => {
                let _ = engine.delete_session_v2(session_id)?;
                Ok(())
            }
            Self::Remote(remote) => {
                let resp = remote
                    .http
                    .delete(remote.url(&format!("/api/session/{session_id}")))
                    .send()
                    .await?;
                if !resp.status().is_success() {
                    return Err(anyhow!("DELETE session returned {}", resp.status()));
                }
                Ok(())
            }
        }
    }

    pub async fn list_messages(&self, session_id: &str) -> Result<Vec<PublicSessionMessage>> {
        match self {
            Self::Local(engine) => Ok(engine.list_messages_v2(session_id)?),
            Self::Remote(remote) => {
                let val: Value = remote
                    .http
                    .get(remote.url(&format!("/api/session/{session_id}/message?order=asc&limit=500")))
                    .send()
                    .await?
                    .json()
                    .await?;
                Ok(serde_json::from_value(val["data"].clone()).unwrap_or_default())
            }
        }
    }

    pub async fn prompt(&self, session_id: &str, text: String, files: Option<Vec<Value>>) -> Result<()> {
        let req = PromptRequestV2 {
            text,
            files,
            ..Default::default()
        };
        match self {
            Self::Local(engine) => {
                let _ = engine.prompt_v2(session_id, req)?;
                Ok(())
            }
            Self::Remote(remote) => {
                let mut last_err = None;
                for attempt in 0..4 {
                    match remote
                        .http
                        .post(remote.url(&format!("/api/session/{session_id}/prompt")))
                        .json(&req)
                        .send()
                        .await
                    {
                        Ok(resp) => {
                            if !resp.status().is_success() {
                                return Err(anyhow!("prompt returned {}", resp.status()));
                            }
                            return Ok(());
                        }
                        Err(err) if err.is_connect() && attempt < 3 => {
                            last_err = Some(err);
                            tokio::time::sleep(Duration::from_millis(350)).await;
                        }
                        Err(err) => {
                            if err.is_connect() {
                                return Err(anyhow!(
                                    "Servidor {} indisponivel ({err}). Reinicie o onethydev ou reabra a TUI em modo local.",
                                    remote.base_url()
                                ));
                            }
                            return Err(err.into());
                        }
                    }
                }
                let err = last_err.expect("connect retry error");
                Err(anyhow!(
                    "Servidor {} indisponivel ({err}). Reinicie o onethydev ou reabra a TUI em modo local.",
                    remote.base_url()
                ))
            }
        }
    }

    pub async fn interrupt(&self, session_id: &str) {
        match self {
            Self::Local(engine) => engine.interrupt_session_v2(session_id),
            Self::Remote(remote) => {
                let _ = remote
                    .http
                    .post(remote.url(&format!("/api/session/{session_id}/interrupt")))
                    .send()
                    .await;
            }
        }
    }

    pub async fn switch_agent(&self, session_id: &str, agent: String) -> Result<()> {
        match self {
            Self::Local(engine) => {
                let _ = engine.switch_session_agent_v2(session_id, agent)?;
                Ok(())
            }
            Self::Remote(remote) => {
                let resp = remote
                    .http
                    .post(remote.url(&format!("/api/session/{session_id}/agent")))
                    .json(&json!({ "agent": agent }))
                    .send()
                    .await?;
                if !resp.status().is_success() {
                    return Err(anyhow!("switch agent returned {}", resp.status()));
                }
                Ok(())
            }
        }
    }

    pub async fn switch_model(&self, session_id: &str, model: ModelRef) -> Result<()> {
        match self {
            Self::Local(engine) => {
                let _ = engine.switch_session_model_v2(session_id, model)?;
                Ok(())
            }
            Self::Remote(remote) => {
                let resp = remote
                    .http
                    .post(remote.url(&format!("/api/session/{session_id}/model")))
                    .json(&json!({ "model": model }))
                    .send()
                    .await?;
                if !resp.status().is_success() {
                    return Err(anyhow!("switch model returned {}", resp.status()));
                }
                Ok(())
            }
        }
    }

    pub async fn set_permission_mode(&self, mode: &str) -> Result<()> {
        let payload = json!({ "permissionMode": mode });
        match self {
            Self::Local(engine) => {
                engine.patch_config_v2(&payload)?;
                Ok(())
            }
            Self::Remote(remote) => {
                let resp = remote
                    .http
                    .patch(remote.url("/api/experimental/config"))
                    .json(&payload)
                    .send()
                    .await?;
                if !resp.status().is_success() {
                    return Err(anyhow!("config patch returned {}", resp.status()));
                }
                Ok(())
            }
        }
    }

    /// Persist AutoMode (Omni Fusion) to the shared config, same path the
    /// Web UI uses, so the engine routes identically for every client.
    pub async fn set_automode(&self, enabled: bool, tier: AutoTier) -> Result<()> {
        let payload = json!({ "automode": { "enabled": enabled, "tier": tier.as_str() } });
        match self {
            Self::Local(engine) => {
                engine.patch_config_v2(&payload)?;
                Ok(())
            }
            Self::Remote(remote) => {
                let resp = remote
                    .http
                    .patch(remote.url("/api/experimental/config"))
                    .json(&payload)
                    .send()
                    .await?;
                if !resp.status().is_success() {
                    return Err(anyhow!("config patch returned {}", resp.status()));
                }
                Ok(())
            }
        }
    }

    /// Current persisted AutoMode state, for boot-time initialization.
    /// Remote reads the existing GET /api/config entries
    /// (info.experimental.automode); any failure falls back to OFF/Auto.
    pub async fn automode(&self) -> (bool, AutoTier) {
        match self {
            Self::Local(engine) => {
                let cfg = engine.config().automode;
                (cfg.enabled, AutoTier::parse(&cfg.tier))
            }
            Self::Remote(remote) => {
                let parsed = async {
                    let resp = remote.http.get(remote.url("/api/config")).send().await.ok()?;
                    if !resp.status().is_success() {
                        return None;
                    }
                    let v = resp.json::<Value>().await.ok()?;
                    let am = v
                        .as_array()?
                        .iter()
                        .find_map(|e| e.pointer("/info/experimental/automode"))?;
                    let enabled = am.get("enabled").and_then(Value::as_bool).unwrap_or(false);
                    let tier = am.get("tier").and_then(Value::as_str).unwrap_or("auto");
                    Some((enabled, AutoTier::parse(tier)))
                }
                .await;
                parsed.unwrap_or((false, AutoTier::Auto))
            }
        }
    }

    pub async fn compact_session(&self, session_id: &str) -> Result<()> {
        match self {
            Self::Local(engine) => {
                let _ = engine.compact_session_v2(session_id, None, None)?;
                Ok(())
            }
            Self::Remote(remote) => {
                let _ = remote
                    .http
                    .post(remote.url(&format!("/api/session/{session_id}/compact")))
                    .json(&json!({}))
                    .send()
                    .await?;
                Ok(())
            }
        }
    }

    pub async fn list_agents(&self) -> Vec<AgentInfoV2> {
        match self {
            Self::Local(engine) => engine.agents_v2(None),
            Self::Remote(remote) => match remote.http.get(remote.url("/api/agent")).send().await {
                Ok(resp) => resp
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value(v["data"].clone()).ok())
                    .unwrap_or_default(),
                Err(_) => Vec::new(),
            },
        }
    }

    pub async fn list_models(&self) -> Vec<ModelInfoV2> {
        match self {
            Self::Local(engine) => engine.models_v2(None),
            Self::Remote(remote) => match remote.http.get(remote.url("/api/model")).send().await {
                Ok(resp) => resp
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value(v["data"].clone()).ok())
                    .unwrap_or_default(),
                Err(_) => Vec::new(),
            },
        }
    }

    pub async fn default_model(&self) -> ModelRef {
        let found = match self {
            Self::Local(engine) => engine.default_model_v2(),
            Self::Remote(remote) => match remote
                .http
                .get(remote.url("/api/model/default"))
                .send()
                .await
            {
                Ok(resp) => resp
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value(v["data"].clone()).ok()),
                Err(_) => None,
            },
        };
        found
            .map(|m| ModelRef {
                id: m.id,
                provider_id: m.provider_id,
                variant: None,
            })
            .unwrap_or(ModelRef {
                id: String::new(),
                provider_id: String::new(),
                variant: None,
            })
    }

    pub async fn list_skills(&self) -> Vec<SkillInfoV2> {
        match self {
            Self::Local(engine) => engine.skills_v2(None),
            Self::Remote(remote) => match remote.http.get(remote.url("/api/skill")).send().await {
                Ok(resp) => resp
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value(v["data"].clone()).ok())
                    .unwrap_or_default(),
                Err(_) => Vec::new(),
            },
        }
    }

    pub async fn list_mcp(&self) -> Vec<McpServerV2> {
        match self {
            Self::Local(engine) => engine.mcp_servers_v2(None),
            Self::Remote(remote) => match remote.http.get(remote.url("/api/mcp")).send().await {
                Ok(resp) => resp
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value(v["data"].clone()).ok())
                    .unwrap_or_default(),
                Err(_) => Vec::new(),
            },
        }
    }

    pub async fn list_diffs(&self, session_id: &str) -> Vec<String> {
        match self {
            Self::Local(engine) => {
                let cwd = engine
                    .get_session_v2(session_id)
                    .ok()
                    .flatten()
                    .map(|s| s.location.directory)
                    .unwrap_or_else(|| ".".to_string());
                let diffs = onethy_core::git::vcs_diff(std::path::Path::new(&cwd), "uncommitted", None).await;
                diffs
                    .into_iter()
                    .flat_map(|d| {
                        let mut out = vec![format!("=== {} (+{} / -{}) ===", d.file, d.additions, d.deletions)];
                        out.extend(d.patch.lines().map(ToString::to_string));
                        out
                    })
                    .collect()
            }
            Self::Remote(remote) => match remote
                .http
                .get(remote.url(&format!("/api/session/{session_id}/diff")))
                .send()
                .await
            {
                Ok(resp) => {
                    let val = resp.json::<Value>().await.unwrap_or_default();
                    val["data"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .flat_map(|d| {
                                    let file = d["file"].as_str().unwrap_or("");
                                    let patch = d["patch"].as_str().unwrap_or("");
                                    let mut out = vec![format!("=== {file} ===")];
                                    out.extend(patch.lines().map(ToString::to_string));
                                    out
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                }
                Err(_) => Vec::new(),
            },
        }
    }

    pub async fn list_pending_permissions(&self) -> Vec<PermissionRequestV2> {
        match self {
            Self::Local(engine) => engine.list_pending_permissions_v2(),
            Self::Remote(remote) => match remote
                .http
                .get(remote.url("/api/permission/request"))
                .send()
                .await
            {
                Ok(resp) => resp
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value(v["data"].clone()).ok())
                    .unwrap_or_default(),
                Err(_) => Vec::new(),
            },
        }
    }

    pub async fn reply_permission(&self, session_id: &str, request_id: &str, decision: &str) {
        match self {
            Self::Local(engine) => {
                let _ = engine.reply_permission_v2(session_id, request_id, decision.to_string(), None);
            }
            Self::Remote(remote) => {
                let _ = remote
                    .http
                    .post(remote.url(&format!(
                        "/api/session/{session_id}/permission/{request_id}/reply"
                    )))
                    .json(&json!({ "decision": decision }))
                    .send()
                    .await;
            }
        }
    }

    pub async fn list_forms(&self) -> Vec<Value> {
        match self {
            Self::Local(engine) => engine.list_forms_v2(None),
            Self::Remote(remote) => match remote.http.get(remote.url("/api/form")).send().await {
                Ok(resp) => resp
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| v["data"].as_array().cloned())
                    .unwrap_or_default(),
                Err(_) => Vec::new(),
            },
        }
    }

    pub async fn reply_form(&self, session_id: &str, form_id: &str, answer: Value) {
        match self {
            Self::Local(engine) => {
                let _ = engine.reply_form_v2(session_id, form_id, answer);
            }
            Self::Remote(remote) => {
                let _ = remote
                    .http
                    .post(remote.url(&format!(
                        "/api/session/{session_id}/form/{form_id}/reply"
                    )))
                    .json(&json!({ "answer": answer }))
                    .send()
                    .await;
            }
        }
    }

    pub async fn read_logs(&self, lines: usize) -> Vec<String> {
        match self {
            Self::Local(_) => onethy_core::logging::hub().read(None, None, None, lines).1,
            Self::Remote(remote) => match remote
                .http
                .get(remote.url(&format!("/api/experimental/logs?lines={lines}")))
                .send()
                .await
            {
                Ok(resp) => resp
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value(v["lines"].clone()).ok())
                    .unwrap_or_default(),
                Err(_) => Vec::new(),
            },
        }
    }

    pub async fn list_commands(&self) -> Vec<CommandInfoV2> {
        match self {
            Self::Local(engine) => engine.commands_v2(None),
            Self::Remote(remote) => match remote.http.get(remote.url("/api/command")).send().await {
                Ok(resp) => resp
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value(v["data"].clone()).ok())
                    .unwrap_or_default(),
                Err(_) => Vec::new(),
            },
        }
    }

    pub async fn list_providers(&self) -> Vec<ProviderInfoV2> {
        match self {
            Self::Local(engine) => engine.providers_v2(),
            Self::Remote(remote) => match remote.http.get(remote.url("/api/provider")).send().await {
                Ok(resp) => resp
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value(v["data"].clone()).ok())
                    .unwrap_or_default(),
                Err(_) => Vec::new(),
            },
        }
    }

    pub async fn list_projects(&self, cwd: &str) -> Vec<ProjectInfoV2> {
        match self {
            Self::Local(engine) => engine.projects_v2(cwd),
            Self::Remote(remote) => match remote.http.get(remote.url("/api/project")).send().await {
                Ok(resp) => resp.json::<Vec<ProjectInfoV2>>().await.unwrap_or_default(),
                Err(_) => Vec::new(),
            },
        }
    }

    pub async fn vcs_branch(&self, dir: &str) -> Option<String> {
        match self {
            Self::Local(_) => onethy_core::git::vcs_info(std::path::Path::new(dir))
                .await
                .branch
                .current,
            Self::Remote(remote) => match remote
                .http
                .get(remote.url("/api/vcs"))
                .header("x-onethy-directory", dir)
                .send()
                .await
            {
                Ok(resp) => resp
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| {
                        v["data"]["branch"]["current"]
                            .as_str()
                            .map(ToString::to_string)
                    }),
                Err(_) => None,
            },
        }
    }

    pub async fn diff_files(&self, session_id: &str) -> Vec<FileDiffInfoV2> {
        match self {
            Self::Local(engine) => {
                let cwd = engine
                    .get_session_v2(session_id)
                    .ok()
                    .flatten()
                    .map(|s| s.location.directory)
                    .unwrap_or_else(|| ".".to_string());
                onethy_core::git::vcs_diff(std::path::Path::new(&cwd), "working", None).await
            }
            Self::Remote(remote) => match remote
                .http
                .get(remote.url(&format!("/api/session/{session_id}/diff")))
                .send()
                .await
            {
                Ok(resp) => resp
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value(v["data"].clone()).ok())
                    .unwrap_or_default(),
                Err(_) => Vec::new(),
            },
        }
    }

    pub async fn rename_session(&self, session_id: &str, title: String) -> Result<()> {
        match self {
            Self::Local(engine) => {
                if let Some(mut s) = engine.get_session_v2(session_id)? {
                    s.title = Some(title.clone());
                    s.time.updated = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    engine.store.put_session_v2(&s)?;
                    engine.emit_v2(
                        "session.renamed",
                        Some(&s.location.directory),
                        json!({ "sessionID": session_id, "title": title }),
                    );
                }
                Ok(())
            }
            Self::Remote(remote) => {
                let resp = remote
                    .http
                    .patch(remote.url(&format!("/api/session/{session_id}")))
                    .json(&json!({ "title": title }))
                    .send()
                    .await?;
                if !resp.status().is_success() {
                    return Err(anyhow!("PATCH session returned {}", resp.status()));
                }
                Ok(())
            }
        }
    }

    pub async fn fork_session(&self, session_id: &str) -> Result<PublicSessionInfo> {
        match self {
            Self::Local(engine) => Ok(engine.fork_session_v2(session_id)?),
            Self::Remote(remote) => {
                let val: Value = remote
                    .http
                    .post(remote.url(&format!("/api/session/{session_id}/fork")))
                    .send()
                    .await?
                    .json()
                    .await?;
                Ok(serde_json::from_value(val["data"].clone())?)
            }
        }
    }

    pub async fn stage_revert(&self, session_id: &str, message_id: &str) -> Result<()> {
        match self {
            Self::Local(engine) => {
                let _ = engine.stage_revert_v2(session_id, message_id, true)?;
                Ok(())
            }
            Self::Remote(remote) => {
                let resp = remote
                    .http
                    .post(remote.url(&format!("/api/session/{session_id}/revert/stage")))
                    .json(&json!({ "messageID": message_id, "files": true }))
                    .send()
                    .await?;
                if !resp.status().is_success() {
                    return Err(anyhow!("revert/stage returned {}", resp.status()));
                }
                Ok(())
            }
        }
    }

    pub async fn commit_revert(&self, session_id: &str) -> Result<()> {
        match self {
            Self::Local(engine) => {
                engine.commit_revert_v2(session_id)?;
                Ok(())
            }
            Self::Remote(remote) => {
                let resp = remote
                    .http
                    .post(remote.url(&format!("/api/session/{session_id}/revert/commit")))
                    .send()
                    .await?;
                if !resp.status().is_success() {
                    return Err(anyhow!("revert/commit returned {}", resp.status()));
                }
                Ok(())
            }
        }
    }

    pub async fn clear_revert(&self, session_id: &str) -> Result<()> {
        match self {
            Self::Local(engine) => {
                engine.clear_revert_v2(session_id)?;
                Ok(())
            }
            Self::Remote(remote) => {
                let resp = remote
                    .http
                    .delete(remote.url(&format!("/api/session/{session_id}/revert")))
                    .send()
                    .await?;
                if !resp.status().is_success() {
                    return Err(anyhow!("DELETE revert returned {}", resp.status()));
                }
                Ok(())
            }
        }
    }

    pub async fn toggle_mcp(&self, name: &str, connect: bool) -> Result<()> {
        match self {
            Self::Local(engine) => {
                let _ = engine.set_mcp_connected_v2(name, connect, None).await?;
                Ok(())
            }
            Self::Remote(remote) => {
                let action = if connect { "connect" } else { "disconnect" };
                let resp = remote
                    .http
                    .post(remote.url(&format!("/api/experimental/mcp/{name}/{action}")))
                    .send()
                    .await?;
                if !resp.status().is_success() {
                    return Err(anyhow!("MCP {action} returned {}", resp.status()));
                }
                Ok(())
            }
        }
    }

    pub async fn list_memory(&self) -> Vec<(String, String)> {
        match self {
            Self::Local(engine) => engine
                .memory_list()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|d| {
                    engine
                        .memory_read(&d.name)
                        .ok()
                        .flatten()
                        .map(|full| (d.name, full.content))
                })
                .collect(),
            Self::Remote(remote) => match remote
                .http
                .get(remote.url("/api/experimental/memory"))
                .send()
                .await
            {
                Ok(resp) => {
                    let val = resp.json::<Value>().await.unwrap_or_default();
                    val["files"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|f| {
                                    let name = f["name"].as_str()?.to_string();
                                    let content =
                                        f["content"].as_str().unwrap_or_default().to_string();
                                    Some((name, content))
                                })
                                .collect()
                        })
                        .unwrap_or_default()
                }
                Err(_) => Vec::new(),
            },
        }
    }

    pub async fn run_shell_command(&self, dir: &str, command: &str) -> Result<String> {
        let output = if cfg!(windows) {
            let mut c = tokio::process::Command::new("cmd");
            c.args(["/C", command]).current_dir(dir);
            #[cfg(windows)]
            c.creation_flags(0x0800_0000);
            c.output().await?
        } else {
            tokio::process::Command::new("sh")
                .args(["-c", command])
                .current_dir(dir)
                .output()
                .await?
        };
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let mut combined = String::new();
        if !stdout.is_empty() {
            combined.push_str(stdout.trim_end());
        }
        if !stderr.is_empty() {
            if !combined.is_empty() {
                combined.push('\n');
            }
            combined.push_str(stderr.trim_end());
        }
        if combined.is_empty() {
            combined = format!("(exit code: {})", output.status.code().unwrap_or(-1));
        }
        Ok(combined)
    }

    pub async fn server_version(&self) -> String {
        match self {
            Self::Local(_) => env!("CARGO_PKG_VERSION").to_string(),
            Self::Remote(remote) => match remote.http.get(remote.url("/api/info")).send().await {
                Ok(resp) => resp
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| v["version"].as_str().map(ToString::to_string))
                    .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string()),
                Err(_) => env!("CARGO_PKG_VERSION").to_string(),
            },
        }
    }

    pub async fn start_goal(
        &self,
        session_id: &str,
        cwd: &str,
        objective: &str,
    ) -> Result<String> {
        match self {
            Self::Local(engine) => {
                let rec = engine.goals.create(session_id, cwd, objective, None, 5);
                engine.spawn_goal_runner(rec.id.clone());
                Ok(rec.id)
            }
            Self::Remote(remote) => {
                let resp = remote
                    .http
                    .post(remote.url("/api/experimental/goal"))
                    .header("x-onethy-directory", cwd)
                    .json(&json!({
                        "sessionID": session_id,
                        "directory": cwd,
                        "objective": objective,
                        "maxIterations": 5
                    }))
                    .send()
                    .await?;
                if !resp.status().is_success() {
                    return Err(anyhow!("goal API returned {}", resp.status()));
                }
                let val: Value = resp.json().await?;
                Ok(val["data"]["id"].as_str().unwrap_or("goal").to_string())
            }
        }
    }

    pub async fn export_session_markdown(&self, session_id: &str) -> Result<String> {
        match self {
            Self::Local(engine) => Ok(engine.export_session_markdown(session_id)?),
            Self::Remote(remote) => {
                let resp = remote
                    .http
                    .get(remote.url(&format!(
                        "/api/experimental/session/{session_id}/export?format=markdown"
                    )))
                    .send()
                    .await?;
                if !resp.status().is_success() {
                    return Err(anyhow!("export API returned {}", resp.status()));
                }
                Ok(resp.text().await?)
            }
        }
    }

    pub async fn share_session(&self, session_id: &str) -> Result<String> {
        match self {
            Self::Local(engine) => {
                let md = engine.export_session_markdown(session_id)?;
                let title = engine
                    .get_session_v2(session_id)?
                    .and_then(|s| s.title)
                    .unwrap_or_else(|| "Sessão OnethyCode".to_string());
                let snap = engine.shares.create(session_id, &title, md);
                Ok(format!("/share/{}", snap.id))
            }
            Self::Remote(remote) => {
                let resp = remote
                    .http
                    .post(remote.url(&format!("/api/experimental/session/{session_id}/share")))
                    .send()
                    .await?;
                if !resp.status().is_success() {
                    return Err(anyhow!("share API returned {}", resp.status()));
                }
                let val: Value = resp.json().await?;
                Ok(val["data"]["url"]
                    .as_str()
                    .unwrap_or("/share")
                    .to_string())
            }
        }
    }

    pub async fn lsp_status(&self) -> Result<String> {
        let val = match self {
            Self::Local(engine) => engine.lsp.status().await,
            Self::Remote(remote) => {
                let resp = remote
                    .http
                    .get(remote.url("/api/experimental/lsp/status"))
                    .send()
                    .await?;
                let body: Value = resp.json().await?;
                body["data"].clone()
            }
        };
        let active = val["activeCount"].as_u64().unwrap_or(0);
        let available: Vec<&str> = val["servers"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter(|i| i["installed"].as_bool().unwrap_or(false))
                    .filter_map(|i| i["binary"].as_str())
                    .collect()
            })
            .unwrap_or_default();
        Ok(format!(
            "LSP ativos: {active} | instalados: {}",
            if available.is_empty() {
                "nenhum".to_string()
            } else {
                available.join(", ")
            }
        ))
    }

    pub async fn semantic_search(&self, cwd: &str, query: &str) -> Result<String> {
        let results: Value = match self {
            Self::Local(engine) => {
                if engine.semantic.stats()["chunks"].as_u64().unwrap_or(0) == 0 {
                    let mems: Vec<(String, String)> = engine
                        .memory_list()
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|m| {
                            engine
                                .memory_read(&m.name)
                                .ok()
                                .flatten()
                                .map(|d| (d.name, d.content))
                        })
                        .collect();
                    engine.semantic.index_workspace(std::path::Path::new(cwd), &mems);
                }
                serde_json::to_value(engine.semantic.search(query, 6, None))?
            }
            Self::Remote(remote) => {
                let resp = remote
                    .http
                    .post(remote.url("/api/experimental/semantic/search"))
                    .json(&json!({ "query": query, "limit": 6 }))
                    .send()
                    .await?;
                let body: Value = resp.json().await?;
                body["data"]["results"].clone()
            }
        };
        let arr = results.as_array().cloned().unwrap_or_default();
        if arr.is_empty() {
            return Ok(format!("Sem resultados semânticos para \"{query}\"."));
        }
        let lines: Vec<String> = arr
            .iter()
            .map(|r| {
                format!(
                    "{}:{} ({:.2}) {}",
                    r["path"].as_str().unwrap_or("?"),
                    r["lineStart"].as_u64().unwrap_or(1),
                    r["score"].as_f64().unwrap_or(0.0),
                    r["snippet"]
                        .as_str()
                        .unwrap_or("")
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(90)
                        .collect::<String>()
                )
            })
            .collect();
        Ok(lines.join("\n"))
    }
}
