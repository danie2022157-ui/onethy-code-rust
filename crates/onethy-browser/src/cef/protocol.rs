use crate::backend::{InputEvent, NavigationAction, TabSnapshot};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Capabilities reported by the CEF engine in its `ready` handshake event.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CefReadyInfo {
    pub software_frames: bool,
    pub agent_files: bool,
    pub find: bool,
    pub cpu_shm_version: u32,
}

/// Outbound JSON commands sent to the CEF sidecar over AF_UNIX (newline-delimited JSON).
pub enum CefCommand {
    Hello {
        pid: u32,
        software_frames: bool,
    },
    OpenTab {
        tab_id: u64,
        url: String,
        width: u32,
        height: u32,
        scale: f64,
        focused: bool,
    },
    CloseTab {
        tab_id: u64,
    },
    FocusTab {
        tab_id: u64,
    },
    SetVisibleTabs {
        tab_ids: Vec<u64>,
    },
    Navigate {
        tab_id: u64,
        url: String,
    },
    NavigationAction {
        tab_id: u64,
        action: NavigationAction,
    },
    Resize {
        tab_id: u64,
        width: u32,
        height: u32,
        scale: f64,
    },
    SetZoom {
        tab_id: u64,
        factor: f64,
    },
    Input {
        tab_id: u64,
        event: InputEvent,
    },
    Find {
        tab_id: u64,
        query: String,
        forward: bool,
        match_case: bool,
        find_next: bool,
    },
    StopFind {
        tab_id: u64,
    },
    CdpCall {
        tab_id: u64,
        request_id: u64,
        method: String,
        params: Value,
        session_id: Option<String>,
    },
    UploadFiles {
        tab_id: u64,
        request_id: u64,
        backend_node_id: i64,
        files: Vec<String>,
    },
    DropFiles {
        tab_id: u64,
        request_id: u64,
        x: f64,
        y: f64,
        files: Vec<String>,
    },
    SiteCookies {
        tab_id: u64,
        request_id: u64,
    },
    AnswerPermission {
        tab_id: u64,
        id: u64,
        allow: bool,
        persist: bool,
    },
    AnswerDialog {
        tab_id: u64,
        id: u64,
        accept: bool,
        text: String,
    },
    AnswerAuth {
        tab_id: u64,
        id: u64,
        username: Option<String>,
        password: Option<String>,
    },
    SyncSitePermissions {
        entries: Vec<Value>,
    },
    Shutdown,
}

impl CefCommand {
    pub fn to_wire_json(&self) -> Value {
        match self {
            Self::Hello {
                pid,
                software_frames,
            } => json!({
                "type": "hello",
                "pid": pid,
                "software_frames": software_frames,
                "cpu_shm_version": 0,
                "prompts": true,
                "extensions": false,
                "download_save": false,
                "tab_lifecycle": false,
            }),
            Self::OpenTab {
                tab_id,
                url,
                width,
                height,
                scale,
                focused,
            } => json!({
                "type": "open_tab",
                "tab_id": tab_id,
                "url": url,
                "width_pt": width,
                "height_pt": height,
                "scale": scale,
                "focused": focused,
            }),
            Self::CloseTab { tab_id } => json!({"type": "close_tab", "tab_id": tab_id}),
            Self::FocusTab { tab_id } => json!({"type": "focus_tab", "tab_id": tab_id}),
            Self::SetVisibleTabs { tab_ids } => {
                json!({"type": "set_visible_tabs", "tab_ids": tab_ids})
            }
            Self::Navigate { tab_id, url } => {
                json!({"type": "navigate", "tab_id": tab_id, "url": url})
            }
            Self::NavigationAction { tab_id, action } => match action {
                NavigationAction::Back => json!({"type": "back", "tab_id": tab_id}),
                NavigationAction::Forward => json!({"type": "forward", "tab_id": tab_id}),
                NavigationAction::Stop => json!({"type": "stop", "tab_id": tab_id}),
                NavigationAction::Reload => {
                    json!({"type": "reload", "tab_id": tab_id, "ignore_cache": false})
                }
                NavigationAction::ReloadIgnoreCache => {
                    json!({"type": "reload", "tab_id": tab_id, "ignore_cache": true})
                }
            },
            Self::Resize {
                tab_id,
                width,
                height,
                scale,
            } => json!({
                "type": "resize",
                "tab_id": tab_id,
                "width_pt": width,
                "height_pt": height,
                "scale": scale,
            }),
            Self::SetZoom { tab_id, factor } => {
                json!({"type": "set_zoom", "tab_id": tab_id, "factor": factor})
            }
            Self::Input { tab_id, event } => match event {
                InputEvent::MouseMove { x, y, mods, leave } => json!({
                    "type": "mouse_move",
                    "tab_id": tab_id,
                    "x": x,
                    "y": y,
                    "mods": mods,
                    "leave": leave,
                }),
                InputEvent::MouseButton {
                    x,
                    y,
                    button,
                    clicks,
                    mods,
                    up,
                } => json!({
                    "type": "mouse_button",
                    "tab_id": tab_id,
                    "x": x,
                    "y": y,
                    "button": button,
                    "clicks": clicks,
                    "mods": mods,
                    "up": up,
                }),
                InputEvent::Wheel {
                    x,
                    y,
                    dx,
                    dy,
                    mods,
                } => json!({
                    "type": "wheel",
                    "tab_id": tab_id,
                    "x": x,
                    "y": y,
                    "dx": dx,
                    "dy": dy,
                    "mods": mods,
                }),
                InputEvent::Key {
                    down,
                    text,
                    named,
                    mods,
                } => json!({
                    "type": "key",
                    "tab_id": tab_id,
                    "down": down,
                    "text": text,
                    "named": named,
                    "mods": mods,
                }),
                InputEvent::Ime { commit, preedit } => json!({
                    "type": "ime",
                    "tab_id": tab_id,
                    "commit": commit,
                    "preedit": preedit,
                }),
            },
            Self::Find {
                tab_id,
                query,
                forward,
                match_case,
                find_next,
            } => json!({
                "type": "find",
                "tab_id": tab_id,
                "query": query,
                "forward": forward,
                "match_case": match_case,
                "find_next": find_next,
                "user_initiated": true,
            }),
            Self::StopFind { tab_id } => {
                json!({"type": "stop_find", "tab_id": tab_id, "clear_selection": true})
            }
            Self::CdpCall {
                tab_id,
                request_id,
                method,
                params,
                session_id,
            } => json!({
                "type": "cdp_call",
                "tab_id": tab_id,
                "request_id": request_id,
                "method": method,
                "params": params,
                "session_id": session_id,
            }),
            Self::UploadFiles {
                tab_id,
                request_id,
                backend_node_id,
                files,
            } => json!({
                "type": "upload_files",
                "tab_id": tab_id,
                "request_id": request_id,
                "backend_node_id": backend_node_id,
                "files": files,
            }),
            Self::DropFiles {
                tab_id,
                request_id,
                x,
                y,
                files,
            } => json!({
                "type": "drop_files",
                "tab_id": tab_id,
                "request_id": request_id,
                "x": x,
                "y": y,
                "files": files,
            }),
            Self::SiteCookies { tab_id, request_id } => {
                json!({"type": "site_cookies", "tab_id": tab_id, "request_id": request_id})
            }
            Self::AnswerPermission {
                tab_id,
                id,
                allow,
                persist,
            } => json!({
                "type": "answer_permission",
                "tab_id": tab_id,
                "id": id,
                "allow": allow,
                "persist": persist,
            }),
            Self::AnswerDialog {
                tab_id,
                id,
                accept,
                text,
            } => json!({
                "type": "answer_dialog",
                "tab_id": tab_id,
                "id": id,
                "accept": accept,
                "text": text,
            }),
            Self::AnswerAuth {
                tab_id,
                id,
                username,
                password,
            } => json!({
                "type": "answer_auth",
                "tab_id": tab_id,
                "id": id,
                "username": username,
                "password": password,
            }),
            Self::SyncSitePermissions { entries } => {
                json!({"type": "sync_site_permissions", "entries": entries})
            }
            Self::Shutdown => json!({"type": "shutdown"}),
        }
    }
}

/// Parsed inbound events from the CEF sidecar process.
#[derive(Debug, Clone)]
pub enum CefEvent {
    Ready(CefReadyInfo),
    TabUpdate(TabSnapshot),
    TabClosed {
        tab_id: u64,
    },
    Refused {
        tab_id: u64,
        reason: String,
    },
    CdpResponse {
        request_id: u64,
        result: Option<Value>,
        error: Option<String>,
        raw: Value,
    },
    CdpEvent {
        tab_id: u64,
        method: String,
        params: Value,
        session_id: Option<String>,
    },
    FindResult {
        tab_id: u64,
        active_match: u32,
        count: u32,
        final_update: bool,
    },
    PermissionRequest {
        id: u64,
        tab_id: u64,
        origin: String,
        permission: String,
    },
    Dialog {
        id: u64,
        tab_id: u64,
        kind: String,
        message: String,
        default_prompt: Option<String>,
    },
    AuthRequest {
        id: u64,
        tab_id: u64,
        host: String,
        realm: Option<String>,
        is_proxy: bool,
    },
    Unknown(Value),
}

impl CefEvent {
    pub fn parse(value: Value) -> Self {
        let kind = value["type"].as_str().unwrap_or("");
        match kind {
            "ready" => Self::Ready(CefReadyInfo {
                software_frames: value["software_frames"].as_bool().unwrap_or(false),
                agent_files: value["agent_files"].as_bool().unwrap_or(false),
                find: value["find"].as_bool().unwrap_or(false),
                cpu_shm_version: value["cpu_shm_version"].as_u64().unwrap_or(0) as u32,
            }),
            "tab_update" => {
                let tab = &value["tab"];
                if let Some(tab_id) = tab["tab_id"].as_u64() {
                    Self::TabUpdate(TabSnapshot {
                        tab_id,
                        url: tab["url"].as_str().unwrap_or("").to_string(),
                        title: tab["title"].as_str().unwrap_or("").to_string(),
                        loading: tab["loading"].as_bool().unwrap_or(false),
                        can_go_back: tab["can_go_back"].as_bool().unwrap_or(false),
                        can_go_forward: tab["can_go_forward"].as_bool().unwrap_or(false),
                        load_error: tab["load_error"].as_str().map(ToString::to_string),
                        document: tab["document"].as_u64().unwrap_or(0),
                    })
                } else {
                    Self::Unknown(value)
                }
            }
            "tab_closed" => {
                if let Some(tab_id) = value["tab_id"].as_u64() {
                    Self::TabClosed { tab_id }
                } else {
                    Self::Unknown(value)
                }
            }
            "refused" => {
                if let Some(tab_id) = value["tab_id"].as_u64() {
                    Self::Refused {
                        tab_id,
                        reason: value["reason"]
                            .as_str()
                            .unwrap_or("navigation refused")
                            .to_string(),
                    }
                } else {
                    Self::Unknown(value)
                }
            }
            "controlled_permission_refused" => {
                if let Some(tab_id) = value["tab_id"].as_u64() {
                    Self::Refused {
                        tab_id,
                        reason: "navigation refused: site has inherited permissions".to_string(),
                    }
                } else {
                    Self::Unknown(value)
                }
            }
            "cdp_response" | "profile_cookies" | "profile_cookies_imported" => {
                if let Some(request_id) = value["request_id"].as_u64() {
                    let error = value
                        .get("error")
                        .and_then(|e| {
                            if e.is_null() {
                                None
                            } else if let Some(s) = e.as_str() {
                                Some(s.to_string())
                            } else {
                                Some(
                                    e.get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("CDP error")
                                        .to_string(),
                                )
                            }
                        });
                    let result = value.get("result").cloned();
                    Self::CdpResponse {
                        request_id,
                        result,
                        error,
                        raw: value,
                    }
                } else {
                    Self::Unknown(value)
                }
            }
            "cdp_event" => {
                if let (Some(tab_id), Some(method)) =
                    (value["tab_id"].as_u64(), value["method"].as_str())
                {
                    Self::CdpEvent {
                        tab_id,
                        method: method.to_string(),
                        params: value.get("params").cloned().unwrap_or(Value::Null),
                        session_id: value["session_id"].as_str().map(ToString::to_string),
                    }
                } else {
                    Self::Unknown(value)
                }
            }
            "find_result" => {
                if let Some(tab_id) = value["tab_id"].as_u64() {
                    Self::FindResult {
                        tab_id,
                        active_match: value["active_match"].as_u64().unwrap_or(0) as u32,
                        count: value["count"].as_u64().unwrap_or(0) as u32,
                        final_update: value["final_update"].as_bool().unwrap_or(true),
                    }
                } else {
                    Self::Unknown(value)
                }
            }
            "permission_request" => {
                if let (Some(tab_id), Some(id)) =
                    (value["tab_id"].as_u64(), value["id"].as_u64())
                {
                    Self::PermissionRequest {
                        id,
                        tab_id,
                        origin: value["origin"].as_str().unwrap_or("").to_string(),
                        permission: value["permission"]
                            .as_str()
                            .unwrap_or("unknown")
                            .to_string(),
                    }
                } else {
                    Self::Unknown(value)
                }
            }
            "dialog" => {
                if let (Some(tab_id), Some(id)) =
                    (value["tab_id"].as_u64(), value["id"].as_u64())
                {
                    Self::Dialog {
                        id,
                        tab_id,
                        kind: value["kind"].as_str().unwrap_or("alert").to_string(),
                        message: value["message"].as_str().unwrap_or("").to_string(),
                        default_prompt: value["default_prompt"].as_str().map(ToString::to_string),
                    }
                } else {
                    Self::Unknown(value)
                }
            }
            "auth_request" => {
                if let (Some(tab_id), Some(id)) =
                    (value["tab_id"].as_u64(), value["id"].as_u64())
                {
                    Self::AuthRequest {
                        id,
                        tab_id,
                        host: value["host"].as_str().unwrap_or("").to_string(),
                        realm: value["realm"].as_str().map(ToString::to_string),
                        is_proxy: value["is_proxy"].as_bool().unwrap_or(false),
                    }
                } else {
                    Self::Unknown(value)
                }
            }
            _ => Self::Unknown(value),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_handshake_and_parses_events() {
        let hello = CefCommand::Hello {
            pid: 1234,
            software_frames: true,
        }
        .to_wire_json();
        assert_eq!(hello["type"], "hello");
        assert_eq!(hello["pid"], 1234);
        assert_eq!(hello["software_frames"], true);

        let ready = CefEvent::parse(json!({
            "type": "ready",
            "software_frames": true,
            "agent_files": true,
            "find": true
        }));
        match ready {
            CefEvent::Ready(info) => {
                assert!(info.software_frames);
                assert!(info.agent_files);
                assert!(info.find);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let update = CefEvent::parse(json!({
            "type": "tab_update",
            "tab": {
                "tab_id": 5,
                "url": "https://example.com",
                "title": "Example",
                "loading": false,
                "can_go_back": true,
                "can_go_forward": false,
                "document": 2
            }
        }));
        match update {
            CefEvent::TabUpdate(snap) => {
                assert_eq!(snap.tab_id, 5);
                assert_eq!(snap.url, "https://example.com");
                assert!(snap.can_go_back);
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }
}
