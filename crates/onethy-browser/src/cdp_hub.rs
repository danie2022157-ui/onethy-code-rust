use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot, Mutex, RwLock};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

type PendingCalls = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

#[derive(Debug, Clone)]
pub enum HubEvent {
    ScreencastFrame {
        target_id: String,
        jpeg: Vec<u8>,
    },
    PageState {
        target_id: String,
        event: String,
        url: Option<String>,
        title: Option<String>,
        loading: Option<bool>,
        dialog: Option<Value>,
    },
}

enum OutboundCmd {
    Call {
        id: u64,
        payload: String,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    Fire {
        payload: String,
    },
}

struct ActiveConnection {
    cdp_url: String,
    tx: mpsc::Sender<OutboundCmd>,
    sessions: Arc<RwLock<HashMap<String, String>>>,
    reverse_sessions: Arc<RwLock<HashMap<String, String>>>,
    initialized_targets: Arc<RwLock<HashMap<String, bool>>>,
    alive: Arc< std::sync::atomic::AtomicBool >,
}

pub struct CdpHub {
    client: reqwest::Client,
    conn: Mutex<Option<Arc<ActiveConnection>>>,
    events_tx: broadcast::Sender<HubEvent>,
    next_id: AtomicU64,
    telemetry_script: String,
}

impl CdpHub {
    pub fn new(client: reqwest::Client, telemetry_script: &str) -> Self {
        let (events_tx, _) = broadcast::channel(256);
        Self {
            client,
            conn: Mutex::new(None),
            events_tx,
            next_id: AtomicU64::new(10_000),
            telemetry_script: telemetry_script.to_string(),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<HubEvent> {
        self.events_tx.subscribe()
    }

    pub async fn reset(&self) {
        let mut guard = self.conn.lock().await;
        *guard = None;
    }

    async fn fetch_browser_ws_url(&self, cdp_url: &str) -> Result<String, String> {
        let ver: Value = self
            .client
            .get(format!("{cdp_url}/json/version"))
            .timeout(Duration::from_millis(1200))
            .send()
            .await
            .map_err(|e| format!("failed to query /json/version: {e}"))?
            .json()
            .await
            .map_err(|e| format!("invalid /json/version json: {e}"))?;
        ver.get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .ok_or_else(|| "missing browser webSocketDebuggerUrl in /json/version".to_string())
    }

    async fn ensure_connection(&self, cdp_url: &str) -> Result<Arc<ActiveConnection>, String> {
        let mut guard = self.conn.lock().await;
        if let Some(existing) = guard.as_ref() {
            if existing.cdp_url == cdp_url && existing.alive.load(Ordering::Relaxed) {
                return Ok(Arc::clone(existing));
            }
        }

        let browser_ws = self.fetch_browser_ws_url(cdp_url).await?;
        let (ws_stream, _) = connect_async(&browser_ws)
            .await
            .map_err(|e| format!("browser CDP websocket connect failed: {e}"))?;
        let (mut ws_sink, mut ws_source) = ws_stream.split();

        let (tx, mut rx) = mpsc::channel::<OutboundCmd>(512);
        let sessions = Arc::new(RwLock::new(HashMap::<String, String>::new()));
        let reverse_sessions = Arc::new(RwLock::new(HashMap::<String, String>::new()));
        let initialized_targets = Arc::new(RwLock::new(HashMap::<String, bool>::new()));
        let alive = Arc::new(std::sync::atomic::AtomicBool::new(true));

        let pending: PendingCalls =
            Arc::new(Mutex::new(HashMap::new()));

        let pending_writer = Arc::clone(&pending);
        let alive_writer = Arc::clone(&alive);
        tokio::spawn(async move {
            while let Some(cmd) = rx.recv().await {
                let text = match cmd {
                    OutboundCmd::Call { id, payload, reply } => {
                        pending_writer.lock().await.insert(id, reply);
                        payload
                    }
                    OutboundCmd::Fire { payload } => payload,
                };
                if ws_sink.send(WsMessage::Text(text)).await.is_err() {
                    break;
                }
            }
            alive_writer.store(false, Ordering::Relaxed);
            let mut map = pending_writer.lock().await;
            for (_, waiter) in map.drain() {
                let _ = waiter.send(Err("CDP browser websocket closed".to_string()));
            }
        });

        let pending_reader = Arc::clone(&pending);
        let sessions_reader = Arc::clone(&sessions);
        let rev_reader = Arc::clone(&reverse_sessions);
        let init_reader = Arc::clone(&initialized_targets);
        let alive_reader = Arc::clone(&alive);
        let ack_tx = tx.clone();
        let events_tx = self.events_tx.clone();
        let ack_seq = AtomicU64::new(9_000_000);

        tokio::spawn(async move {
            while let Some(Ok(frame)) = ws_source.next().await {
                let WsMessage::Text(text) = frame else {
                    continue;
                };
                let Ok(val) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };

                if let Some(id) = val.get("id").and_then(Value::as_u64) {
                    if let Some(waiter) = pending_reader.lock().await.remove(&id) {
                        if let Some(err) = val.get("error") {
                            let msg = err
                                .get("message")
                                .and_then(Value::as_str)
                                .map(ToString::to_string)
                                .unwrap_or_else(|| err.to_string());
                            let _ = waiter.send(Err(msg));
                        } else {
                            let _ = waiter.send(Ok(val.get("result").cloned().unwrap_or(Value::Null)));
                        }
                    }
                    continue;
                }

                let Some(method) = val.get("method").and_then(Value::as_str) else {
                    continue;
                };
                let params = val.get("params").cloned().unwrap_or(Value::Null);
                let session_id = val.get("sessionId").and_then(Value::as_str).unwrap_or("");

                match method {
                    "Page.screencastFrame" => {
                        // Immediate non-blocking ack so Chromium compositor streams at 60 FPS without stalls.
                        if let Some(sid_num) = params.get("sessionId").cloned() {
                            if !session_id.is_empty() {
                                let ack_id = ack_seq.fetch_add(1, Ordering::Relaxed);
                                let ack_payload = json!({
                                    "id": ack_id,
                                    "sessionId": session_id,
                                    "method": "Page.screencastFrameAck",
                                    "params": { "sessionId": sid_num }
                                })
                                .to_string();
                                let _ = ack_tx.try_send(OutboundCmd::Fire { payload: ack_payload });
                            }
                        }
                        let target_id = rev_reader
                            .read()
                            .await
                            .get(session_id)
                            .cloned()
                            .unwrap_or_default();
                        if !target_id.is_empty() {
                            if let Some(b64) = params.get("data").and_then(Value::as_str) {
                                if let Ok(jpeg) = STANDARD.decode(b64) {
                                    let _ = events_tx.send(HubEvent::ScreencastFrame { target_id, jpeg });
                                }
                            }
                        }
                    }
                    "Target.detachedFromTarget" => {
                        if let Some(detached_sid) = params.get("sessionId").and_then(Value::as_str) {
                            if let Some(tid) = rev_reader.write().await.remove(detached_sid) {
                                sessions_reader.write().await.remove(&tid);
                                init_reader.write().await.remove(&tid);
                            }
                        }
                    }
                    "Target.targetDestroyed" => {
                        if let Some(tid) = params.get("targetId").and_then(Value::as_str) {
                            if let Some(sid) = sessions_reader.write().await.remove(tid) {
                                rev_reader.write().await.remove(&sid);
                            }
                            init_reader.write().await.remove(tid);
                        }
                    }
                    "Target.targetInfoChanged" => {
                        if let Some(info) = params.get("targetInfo") {
                            if info.get("type").and_then(Value::as_str) == Some("page") {
                                let tid = info
                                    .get("targetId")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                if !tid.is_empty() {
                                    let _ = events_tx.send(HubEvent::PageState {
                                        target_id: tid,
                                        event: "targetInfoChanged".to_string(),
                                        url: info.get("url").and_then(Value::as_str).map(ToString::to_string),
                                        title: info.get("title").and_then(Value::as_str).map(ToString::to_string),
                                        loading: None,
                                        dialog: None,
                                    });
                                }
                            }
                        }
                    }
                    "Page.frameStartedLoading" => {
                        let tid = rev_reader.read().await.get(session_id).cloned().unwrap_or_default();
                        if !tid.is_empty() {
                            let _ = events_tx.send(HubEvent::PageState {
                                target_id: tid,
                                event: "loadingStarted".to_string(),
                                url: None,
                                title: None,
                                loading: Some(true),
                                dialog: None,
                            });
                        }
                    }
                    "Page.frameStoppedLoading" | "Page.loadEventFired" => {
                        let tid = rev_reader.read().await.get(session_id).cloned().unwrap_or_default();
                        if !tid.is_empty() {
                            let _ = events_tx.send(HubEvent::PageState {
                                target_id: tid,
                                event: method.to_string(),
                                url: None,
                                title: None,
                                loading: Some(false),
                                dialog: None,
                            });
                        }
                    }
                    "Page.frameNavigated" => {
                        if params.pointer("/frame/parentId").is_none() {
                            let tid = rev_reader.read().await.get(session_id).cloned().unwrap_or_default();
                            if !tid.is_empty() {
                                let url = params
                                    .pointer("/frame/url")
                                    .and_then(Value::as_str)
                                    .map(ToString::to_string);
                                let _ = events_tx.send(HubEvent::PageState {
                                    target_id: tid,
                                    event: "frameNavigated".to_string(),
                                    url,
                                    title: None,
                                    loading: None,
                                    dialog: None,
                                });
                            }
                        }
                    }
                    "Page.navigatedWithinDocument" => {
                        let tid = rev_reader.read().await.get(session_id).cloned().unwrap_or_default();
                        if !tid.is_empty() {
                            let url = params.get("url").and_then(Value::as_str).map(ToString::to_string);
                            let _ = events_tx.send(HubEvent::PageState {
                                target_id: tid,
                                event: "navigatedWithinDocument".to_string(),
                                url,
                                title: None,
                                loading: Some(false),
                                dialog: None,
                            });
                        }
                    }
                    "Page.javascriptDialogOpening" => {
                        let tid = rev_reader.read().await.get(session_id).cloned().unwrap_or_default();
                        if !tid.is_empty() {
                            let dlg = json!({
                                "type": params.get("type").and_then(Value::as_str).unwrap_or("alert"),
                                "message": params.get("message").and_then(Value::as_str).unwrap_or(""),
                                "defaultPrompt": params.get("defaultPrompt").and_then(Value::as_str).unwrap_or(""),
                            });
                            let _ = events_tx.send(HubEvent::PageState {
                                target_id: tid,
                                event: "dialogOpening".to_string(),
                                url: None,
                                title: None,
                                loading: None,
                                dialog: Some(dlg),
                            });
                        }
                    }
                    "Page.javascriptDialogClosed" => {
                        let tid = rev_reader.read().await.get(session_id).cloned().unwrap_or_default();
                        if !tid.is_empty() {
                            let _ = events_tx.send(HubEvent::PageState {
                                target_id: tid,
                                event: "dialogClosed".to_string(),
                                url: None,
                                title: None,
                                loading: None,
                                dialog: Some(Value::Null),
                            });
                        }
                    }
                    _ => {}
                }
            }
            alive_reader.store(false, Ordering::Relaxed);
            let mut map = pending_reader.lock().await;
            for (_, waiter) in map.drain() {
                let _ = waiter.send(Err("CDP browser websocket closed".to_string()));
            }
        });

        let active = Arc::new(ActiveConnection {
            cdp_url: cdp_url.to_string(),
            tx,
            sessions,
            reverse_sessions,
            initialized_targets,
            alive,
        });

        // Enable target discovery so title/URL updates stream automatically.
        let disc_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let _ = active
            .tx
            .try_send(OutboundCmd::Fire {
                payload: json!({
                    "id": disc_id,
                    "method": "Target.setDiscoverTargets",
                    "params": { "discover": true }
                })
                .to_string(),
            });

        *guard = Some(Arc::clone(&active));
        Ok(active)
    }

    async fn raw_send_with_reply(
        &self,
        conn: &ActiveConnection,
        session_id: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = if let Some(sid) = session_id {
            json!({
                "id": id,
                "sessionId": sid,
                "method": method,
                "params": params,
            })
        } else {
            json!({
                "id": id,
                "method": method,
                "params": params,
            })
        };
        let (reply_tx, reply_rx) = oneshot::channel();
        conn.tx
            .send(OutboundCmd::Call {
                id,
                payload: payload.to_string(),
                reply: reply_tx,
            })
            .await
            .map_err(|_| "CDP browser channel closed".to_string())?;

        match tokio::time::timeout(timeout, reply_rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(format!("CDP call `{method}` canceled")),
            Err(_) => Err(format!("CDP call `{method}` timed out")),
        }
    }

    async fn ensure_target_session(
        &self,
        conn: &ActiveConnection,
        target_id: &str,
    ) -> Result<String, String> {
        if let Some(existing) = conn.sessions.read().await.get(target_id).cloned() {
            return Ok(existing);
        }

        let res = self
            .raw_send_with_reply(
                conn,
                None,
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                Duration::from_secs(4),
            )
            .await?;
        let sid = res
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("Target.attachToTarget returned no sessionId for `{target_id}`"))?
            .to_string();

        conn.sessions
            .write()
            .await
            .insert(target_id.to_string(), sid.clone());
        conn.reverse_sessions
            .write()
            .await
            .insert(sid.clone(), target_id.to_string());

        let already_init = conn
            .initialized_targets
            .read()
            .await
            .get(target_id)
            .copied()
            .unwrap_or(false);
        if !already_init {
            conn.initialized_targets
                .write()
                .await
                .insert(target_id.to_string(), true);
            let p_id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let _ = conn.tx.try_send(OutboundCmd::Fire {
                payload: json!({
                    "id": p_id,
                    "sessionId": sid,
                    "method": "Page.enable",
                    "params": {}
                })
                .to_string(),
            });
            let s_id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let _ = conn.tx.try_send(OutboundCmd::Fire {
                payload: json!({
                    "id": s_id,
                    "sessionId": sid,
                    "method": "Page.addScriptToEvaluateOnNewDocument",
                    "params": { "source": self.telemetry_script }
                })
                .to_string(),
            });
        }

        Ok(sid)
    }

    pub async fn call_target(
        &self,
        cdp_url: &str,
        target_id: &str,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let conn = self.ensure_connection(cdp_url).await?;
        let sid = self.ensure_target_session(&conn, target_id).await?;
        match self
            .raw_send_with_reply(&conn, Some(&sid), method, params.clone(), timeout)
            .await
        {
            Ok(val) => Ok(val),
            Err(err) if err.contains("Session with given id not found") || err.contains("No session") => {
                conn.sessions.write().await.remove(target_id);
                conn.reverse_sessions.write().await.remove(&sid);
                conn.initialized_targets.write().await.remove(target_id);
                let fresh_sid = self.ensure_target_session(&conn, target_id).await?;
                self.raw_send_with_reply(&conn, Some(&fresh_sid), method, params, timeout)
                    .await
            }
            Err(err) => Err(err),
        }
    }

    pub async fn send_target_nowait(
        &self,
        cdp_url: &str,
        target_id: &str,
        method: &str,
        params: Value,
    ) -> Result<(), String> {
        let conn = self.ensure_connection(cdp_url).await?;
        let sid = self.ensure_target_session(&conn, target_id).await?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "id": id,
            "sessionId": sid,
            "method": method,
            "params": params,
        })
        .to_string();
        conn.tx
            .try_send(OutboundCmd::Fire { payload })
            .map_err(|_| "CDP outbound queue full or closed".to_string())
    }
}
