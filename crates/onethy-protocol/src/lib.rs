pub mod v2;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    #[default]
    Autopilot,
    Interactive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EffortLevel {
    Low,
    #[default]
    Medium,
    High,
    Max,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    #[default]
    OpenAiCompatible,
    OpenAiResponses,
    Anthropic,
    Gemini,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    pub label: String,
    pub kind: ProviderKind,
    pub base_url: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub api_key_env: Option<String>,
    pub default_model: String,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum McpTransportConfig {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    #[serde(flatten)]
    pub transport: McpTransportConfig,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpConnectionStatus {
    /// Configured and enabled, but not connected/tested yet.
    Configured,
    Connected,
    Disabled,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerStatus {
    pub name: String,
    pub enabled: bool,
    pub status: McpConnectionStatus,
    pub tool_count: usize,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentProfile {
    pub id: String,
    pub name: String,
    pub description: String,
    pub system_prompt: String,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub effort: EffortLevel,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default)]
    pub allowed_tools: Option<Vec<String>>,
    /// "builtin" | "global" | "workspace"
    #[serde(default = "default_agent_source")]
    pub source: String,
}

fn default_agent_source() -> String {
    "builtin".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateAgentRequest {
    pub id: String,
    pub name: String,
    pub description: String,
    pub system_prompt: String,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub effort: Option<EffortLevel>,
    #[serde(default)]
    pub allowed_tools: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillSummary {
    pub name: String,
    pub description: String,
    pub path: String,
    pub source: String,
    /// Trigger phrases from frontmatter (`keywords:`/`triggers:`/`tags:`).
    #[serde(default)]
    pub keywords: Vec<String>,
}

/// A customization file that failed to parse/load. Surfaced in listings
/// (additional `errors` field) instead of silently disappearing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomizationError {
    /// "agent" | "skill" | "instruction"
    pub kind: String,
    pub path: String,
    pub message: String,
}

/// One file inside a customizations export bundle. `path` is relative and
/// restricted to `agents/<id>.md`, `skills/<id>/...` or
/// `instructions/<name>.md` on import.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomizationBundleFile {
    pub path: String,
    pub content: String,
}

/// Portable customizations package (JSON). Never contains provider
/// credentials/API keys; hook commands are redacted on export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomizationBundle {
    pub version: u32,
    #[serde(default)]
    pub agents: Vec<CustomizationBundleFile>,
    #[serde(default)]
    pub skills: Vec<CustomizationBundleFile>,
    #[serde(default)]
    pub instructions: Vec<CustomizationBundleFile>,
    #[serde(default)]
    pub hooks: Vec<HookConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CustomizationImportReport {
    pub agents: usize,
    pub skills: usize,
    pub instructions: usize,
    pub hooks: usize,
    #[serde(default)]
    pub skipped: Vec<String>,
    #[serde(default)]
    pub errors: Vec<String>,
}

/// Built-in gallery template (agent or skill) installable in one click.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomizationTemplate {
    pub id: String,
    /// "agent" | "skill"
    pub kind: String,
    pub name: String,
    pub description: String,
    pub installed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstructionDoc {
    pub name: String,
    pub path: String,
    pub content: String,
    pub scope: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    PreToolUse,
    PostToolUse,
    SessionStart,
    RunFinished,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookConfig {
    pub name: String,
    pub event: HookEvent,
    pub command: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookTestRequest {
    /// Preferred: name of a hook already configured by the user; the
    /// server runs that hook's configured command.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub directory: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookTestResult {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub success: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PendingPermission {
    pub id: String,
    pub session_id: String,
    pub tool: String,
    pub args: Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    AllowOnce,
    AllowAlways,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvePermissionRequest {
    pub decision: PermissionDecision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalInfo {
    pub id: String,
    pub cwd: String,
    pub shell: String,
    pub running: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateTerminalRequest {
    #[serde(default)]
    pub cwd: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalWriteRequest {
    pub input: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnethyConfig {
    pub default_provider: String,
    pub default_model: String,
    pub permission_mode: PermissionMode,
    #[serde(default = "default_max_steps")]
    pub max_steps: usize,
    #[serde(default)]
    pub providers: Vec<ProviderConfig>,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,
    #[serde(default)]
    pub hidden_mcp_servers: Vec<String>,
    #[serde(default)]
    pub hooks: Vec<HookConfig>,
    #[serde(default)]
    pub always_allowed_tools: Vec<String>,
    #[serde(default)]
    pub automode: AutoModeConfig,
}

/// AutoMode (Omni Fusion) persisted setting, shared by every client.
/// The engine routes each prompt when `enabled` (Auto Model) and/or
/// `thinking_routing` (Auto Thinking) is set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoModeConfig {
    #[serde(default)]
    pub enabled: bool,
    /// "auto" | "efficiency" | "balanced" | "intelligence"
    #[serde(default = "default_automode_tier")]
    pub tier: String,
    /// Automatically scale reasoning effort (`variant`) per prompt for agents and subagents.
    #[serde(default, alias = "thinkingRouting")]
    pub thinking_routing: bool,
    /// Optional Fusion Matrix allowlist of `"providerID/modelID"` keys.
    #[serde(
        default,
        alias = "selectedModels",
        skip_serializing_if = "Option::is_none"
    )]
    pub selected_models: Option<Vec<String>>,
}

fn default_automode_tier() -> String {
    "auto".to_string()
}

impl Default for AutoModeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            tier: default_automode_tier(),
            thinking_routing: false,
            selected_models: None,
        }
    }
}

fn default_max_steps() -> usize {
    120
}

impl Default for OnethyConfig {
    fn default() -> Self {
        Self {
            default_provider: "openai".to_string(),
            default_model: "gpt-4.1-mini".to_string(),
            permission_mode: PermissionMode::Autopilot,
            max_steps: default_max_steps(),
            providers: vec![
                ProviderConfig {
                    id: "openai".to_string(),
                    label: "OpenAI".to_string(),
                    kind: ProviderKind::OpenAiCompatible,
                    base_url: "https://api.openai.com/v1".to_string(),
                    api_key: None,
                    api_key_env: Some("OPENAI_API_KEY".to_string()),
                    default_model: "gpt-4.1-mini".to_string(),
                    enabled: true,
                },
                ProviderConfig {
                    id: "anthropic".to_string(),
                    label: "Anthropic".to_string(),
                    kind: ProviderKind::Anthropic,
                    base_url: "https://api.anthropic.com".to_string(),
                    api_key: None,
                    api_key_env: Some("ANTHROPIC_API_KEY".to_string()),
                    default_model: "claude-sonnet-4-20250514".to_string(),
                    enabled: true,
                },
                ProviderConfig {
                    id: "gemini".to_string(),
                    label: "Google Gemini".to_string(),
                    kind: ProviderKind::Gemini,
                    base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
                    api_key: None,
                    api_key_env: Some("GEMINI_API_KEY".to_string()),
                    default_model: "gemini-2.5-flash".to_string(),
                    enabled: true,
                },
                ProviderConfig {
                    id: "ollama".to_string(),
                    label: "Ollama (Local)".to_string(),
                    kind: ProviderKind::OpenAiCompatible,
                    base_url: "http://127.0.0.1:11434/v1".to_string(),
                    api_key: None,
                    api_key_env: None,
                    default_model: "qwen2.5-coder:7b".to_string(),
                    enabled: false,
                },
            ],
            mcp_servers: Vec::new(),
            hidden_mcp_servers: Vec::new(),
            hooks: Vec::new(),
            always_allowed_tools: Vec::new(),
            automode: AutoModeConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub title: String,
    pub directory: String,
    pub provider_id: String,
    pub model: String,
    pub permission_mode: PermissionMode,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub effort: Option<EffortLevel>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text {
        text: String,
    },
    Image {
        mime_type: String,
        data_base64: String,
    },
    Reasoning {
        text: String,
    },
    ToolUse {
        call_id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        call_id: String,
        name: String,
        output: String,
        is_error: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub session_id: String,
    pub role: MessageRole,
    pub parts: Vec<ContentPart>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryDocument {
    pub name: String,
    pub content: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySummary {
    pub name: String,
    pub size_bytes: u64,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub requires_approval: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSessionRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub directory: Option<String>,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub effort: Option<EffortLevel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptRequest {
    pub prompt: String,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub effort: Option<EffortLevel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PutMemoryRequest {
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub runtime: String,
    pub version: String,
    pub engine: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum ServerEvent {
    SessionCreated {
        session: Session,
    },
    SessionDeleted {
        session_id: String,
    },
    MessageAppended {
        message: Message,
    },
    TextDelta {
        session_id: String,
        message_id: String,
        delta: String,
    },
    ReasoningDelta {
        session_id: String,
        message_id: String,
        delta: String,
    },
    ToolStarted {
        session_id: String,
        call_id: String,
        tool: String,
    },
    ToolCompleted {
        session_id: String,
        call_id: String,
        tool: String,
        is_error: bool,
    },
    PermissionRequested {
        permission: PendingPermission,
    },
    PermissionResolved {
        id: String,
        session_id: String,
        decision: PermissionDecision,
    },
    RunFinished {
        session_id: String,
        steps: usize,
    },
    RunError {
        session_id: String,
        error: String,
    },
}
