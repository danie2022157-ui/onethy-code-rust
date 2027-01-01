use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ControlMode {
    #[default]
    Idle,
    Agent,
    Paused,
    Handoff,
    Readonly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsoleEntry {
    pub id: String,
    pub tab_id: u64,
    pub timestamp_ms: i64,
    pub level: String,
    pub text: String,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub line: Option<u32>,
    #[serde(default)]
    pub column: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkEntry {
    pub id: String,
    pub tab_id: u64,
    pub url: String,
    pub method: String,
    pub resource_type: String,
    pub state: String,
    pub timestamp_ms: i64,
    #[serde(default)]
    pub status_code: Option<u16>,
    #[serde(default)]
    pub status_text: Option<String>,
    #[serde(default)]
    pub mime_type: Option<String>,
    #[serde(default)]
    pub duration_ms: Option<f64>,
    #[serde(default)]
    pub failure: Option<String>,
    #[serde(default)]
    pub request_headers: Value,
    #[serde(default)]
    pub response_headers: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionPrompt {
    pub id: u64,
    pub tab_id: u64,
    pub origin: String,
    pub permission: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DialogPrompt {
    pub id: u64,
    pub tab_id: u64,
    pub kind: String,
    pub message: String,
    #[serde(default)]
    pub default_prompt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthPrompt {
    pub id: u64,
    pub tab_id: u64,
    pub host: String,
    #[serde(default)]
    pub realm: Option<String>,
    pub is_proxy: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffRequest {
    pub id: String,
    pub tab_id: u64,
    pub reason: String,
    pub origin: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PickedElement {
    pub tab_id: u64,
    pub url: String,
    pub title: String,
    pub tag: String,
    pub text: String,
    pub selector: String,
    pub ref_id: String,
    pub attributes: serde_json::Map<String, Value>,
    pub bbox: ElementBox,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
pub struct ElementBox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrowserEvent {
    StateChanged {
        active_tab_id: Option<u64>,
    },
    TabUpdated {
        tab_id: u64,
        url: String,
        title: String,
        loading: bool,
        can_go_back: bool,
        can_go_forward: bool,
        load_error: Option<String>,
        favicon: Option<String>,
        control_mode: ControlMode,
        generation: u64,
    },
    TabClosed {
        tab_id: u64,
    },
    FindResult {
        tab_id: u64,
        active_match: u32,
        count: u32,
        final_update: bool,
    },
    PermissionRequest {
        prompt: PermissionPrompt,
    },
    DialogRequest {
        prompt: DialogPrompt,
    },
    AuthRequest {
        prompt: AuthPrompt,
    },
    HandoffRequested {
        handoff: HandoffRequest,
    },
    HandoffResolved {
        id: String,
        tab_id: u64,
    },
    ConsoleAdded {
        entry: ConsoleEntry,
    },
    NetworkUpdated {
        entry: NetworkEntry,
    },
    ElementPicked {
        element: PickedElement,
    },
    InstallProgress {
        stage: String,
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
        message: String,
    },
    EngineError {
        message: String,
    },
}
