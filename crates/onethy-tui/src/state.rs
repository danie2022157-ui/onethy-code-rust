use crate::theme::{default_theme, Theme};
use onethy_protocol::v2::{
    AgentInfoV2, CommandInfoV2, FileDiffInfoV2, McpServerV2, McpStatusV2, ModelInfoV2, ModelRef,
    PermissionRequestV2, ProviderInfoV2, PublicSessionInfo, PublicSessionMessage, SkillInfoV2,
};
use ratatui::layout::Rect;
use serde_json::Value;
use std::time::{Duration, Instant};

pub const NORMAL_PLACEHOLDERS: &[&str] = &[
    "Resolve a TODO in the codebase",
    "What is the tech stack of this project?",
    "Fix broken tests",
    "Plan a new feature with /ulw",
];

pub const SHELL_PLACEHOLDERS: &[&str] = &["ls -la", "git status", "pwd"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    Home,
    Session(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromptMode {
    Normal,
    Shell,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarMode {
    Auto,
    Shown,
    Hidden,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoTier {
    Auto,
    Efficiency,
    Balanced,
    Intelligence,
}

impl AutoTier {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Efficiency => "Efficiency",
            Self::Balanced => "Balanced",
            Self::Intelligence => "Intelligence",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::Efficiency,
            Self::Efficiency => Self::Balanced,
            Self::Balanced => Self::Intelligence,
            Self::Intelligence => Self::Auto,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dialog {
    None,
    CommandPalette,
    Sessions,
    Agents,
    Models,
    Themes,
    Mcp,
    Customizations { tab: usize },
    Diffs,
    Logs,
    Status,
    Memory,
    Help,
    RenameSession { session_id: String, input: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Clone, Debug)]
pub struct Toast {
    pub message: String,
    pub kind: ToastKind,
    pub expires_at: Instant,
}

#[derive(Clone, Debug)]
pub enum ClickAction {
    OpenDialog(Dialog),
    CycleAgent,
    ToggleSidebar,
    QuickCommand(String),
    JumpLatest,
    ReviewKeep,
    ReviewUndo,
    ReviewToggleFiles,
    PermDecision(&'static str),
}

#[derive(Clone, Debug)]
pub struct HitRegion {
    pub rect: Rect,
    pub action: ClickAction,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct EcosystemCounts {
    pub agents: usize,
    pub skills: usize,
    pub mods: usize,
    pub hooks: usize,
    pub commands: usize,
    pub mcps: usize,
}

#[derive(Clone, Debug)]
pub struct PaletteItem {
    pub id: &'static str,
    pub category: &'static str,
    pub title: &'static str,
    pub shortcut: &'static str,
}

#[derive(Clone, Debug)]
pub struct AutocompleteItem {
    pub insert: String,
    pub label: String,
    pub description: String,
    pub kind: &'static str,
}

pub const PALETTE_ITEMS: &[PaletteItem] = &[
    PaletteItem { id: "new", category: "Session", title: "New session (Home)", shortcut: "Ctrl+X N" },
    PaletteItem { id: "sessions", category: "Session", title: "Switch session", shortcut: "Ctrl+O" },
    PaletteItem { id: "rename", category: "Session", title: "Rename session", shortcut: "Ctrl+R" },
    PaletteItem { id: "fork", category: "Session", title: "Fork session", shortcut: "/fork" },
    PaletteItem { id: "compact", category: "Session", title: "Compact session", shortcut: "Ctrl+X C" },
    PaletteItem { id: "undo", category: "Session", title: "Undo last turn", shortcut: "Ctrl+X U" },
    PaletteItem { id: "redo", category: "Session", title: "Redo reverted turn", shortcut: "Ctrl+X R" },
    PaletteItem { id: "delete", category: "Session", title: "Delete current session", shortcut: "/delete" },
    PaletteItem { id: "agent", category: "Agent & Model", title: "Switch agent", shortcut: "Ctrl+X A" },
    PaletteItem { id: "agent_cycle", category: "Agent & Model", title: "Cycle next agent", shortcut: "Shift+Tab" },
    PaletteItem { id: "model", category: "Agent & Model", title: "Switch model", shortcut: "Ctrl+M" },
    PaletteItem { id: "effort_cycle", category: "Agent & Model", title: "Cycle reasoning effort (variant)", shortcut: "Ctrl+E" },
    PaletteItem { id: "fusion", category: "Agent & Model", title: "Toggle Omni Fusion / cycle tier", shortcut: "/auto" },
    PaletteItem { id: "autopilot", category: "Agent & Model", title: "Toggle Autopilot (autoaccept)", shortcut: "/autopilot" },
    PaletteItem { id: "export", category: "Session", title: "Export session to Markdown", shortcut: "/export" },
    PaletteItem { id: "share", category: "Session", title: "Share session link", shortcut: "/share" },
    PaletteItem { id: "diff", category: "Tools", title: "View Git diffs", shortcut: "Ctrl+D" },
    PaletteItem { id: "lsp", category: "Tools", title: "LSP language servers status", shortcut: "/lsp" },
    PaletteItem { id: "mcp", category: "Tools", title: "Manage MCP servers", shortcut: "/mcps" },
    PaletteItem { id: "customizations", category: "Tools", title: "Browse Skills / Mods / Hooks / Commands", shortcut: "/skills" },
    PaletteItem { id: "memory", category: "Tools", title: "Memory Bank (.omnicode/)", shortcut: "/memory" },
    PaletteItem { id: "logs", category: "Tools", title: "View live logs", shortcut: "Ctrl+L" },
    PaletteItem { id: "status", category: "Tools", title: "System & MCP status", shortcut: "Ctrl+X S" },
    PaletteItem { id: "sidebar", category: "View", title: "Toggle sidebar", shortcut: "Ctrl+B" },
    PaletteItem { id: "thinking", category: "View", title: "Toggle thinking blocks", shortcut: "/thinking" },
    PaletteItem { id: "theme", category: "View", title: "Switch theme", shortcut: "Ctrl+T" },
    PaletteItem { id: "help", category: "System", title: "Help & keybindings", shortcut: "Ctrl+H" },
    PaletteItem { id: "quit", category: "System", title: "Exit OnethyCode", shortcut: "Ctrl+Q" },
];

pub const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("/new", "New session (go to Home)"),
    ("/home", "Return to Home screen"),
    ("/sessions", "List and switch sessions"),
    ("/models", "Select model"),
    ("/agents", "Select agent"),
    ("/themes", "Switch theme (live preview)"),
    ("/mcps", "Manage MCP servers"),
    ("/skills", "Browse skills & customizations"),
    ("/customizations", "Open customizations hub"),
    ("/hooks", "List discovered hooks"),
    ("/mods", "List discovered mods & plugins"),
    ("/commands", "List slash commands"),
    ("/diff", "View uncommitted git diffs"),
    ("/logs", "View live runtime logs"),
    ("/status", "View runtime & MCP status"),
    ("/memory", "View Memory Bank files"),
    ("/compact", "Compact current session"),
    ("/undo", "Revert last turn & restore files"),
    ("/regenerate", "Regenerate last response"),
    ("/edit", "Edit last user message and regenerate (/edit <text>)"),
    ("/redo", "Clear staged revert"),
    ("/fork", "Fork current session"),
    ("/rename", "Rename current session"),
    ("/thinking", "Toggle thinking blocks visibility"),
    ("/effort", "Set reasoning effort (default|none|low|medium|high|max)"),
    ("/variant", "Cycle or set reasoning effort variant (Ctrl+E)"),
    ("/goal", "Start persistent goal loop (/goal <objective>)"),
    ("/attach", "Attach a file to the next prompt (/attach <path>)"),
    ("/voice", "Create a realtime voice session"),
    ("/attachments", "Clear pending file attachments"),
    ("/export", "Export current session as Markdown file"),
    ("/share", "Generate shareable session viewer link"),
    ("/lsp", "Show integrated LSP language servers status"),
    ("/search", "Local semantic search across workspace"),
    ("/auto", "Toggle Omni Fusion / cycle tier"),
    ("/autopilot", "Switch to Autopilot (auto-approve)"),
    ("/interactive", "Switch to Interactive (ask before actions)"),
    ("/keep", "Keep reviewed file changes"),
    ("/omni", "Switch to Omni orchestrator"),
    ("/plan", "Switch to Plan agent"),
    ("/reviewer", "Switch to Reviewer agent"),
    ("/architect", "Switch to Architect agent"),
    ("/coder", "Switch to Coder agent"),
    ("/librarian", "Switch to Librarian agent"),
    ("/ulw", "UltraWork orchestration mode"),
    ("/arena", "Multi-model arena mode"),
    ("/ralph", "Self-healing loop mode"),
    ("/help", "Show keybindings & commands"),
    ("/exit", "Exit OnethyCode"),
];

pub struct TuiState {
    pub route: Route,
    pub connection_label: String,
    pub version: String,
    pub cwd: String,
    pub git_branch: Option<String>,
    pub sessions: Vec<PublicSessionInfo>,
    pub active_session_id: Option<String>,
    pub messages: Vec<PublicSessionMessage>,
    pub streaming_text: String,
    pub streaming_reasoning: String,
    pub active_tool_note: Option<String>,
    pub shell_outputs: Vec<(String, String)>,
    pub input: String,
    pub cursor: usize,
    pub pending_files: Vec<Value>,
    pub prompt_mode: PromptMode,
    pub prompt_history: Vec<String>,
    pub history_idx: Option<usize>,
    pub placeholder_idx: usize,
    pub autocomplete_open: bool,
    pub autocomplete_idx: usize,
    pub agent_id: String,
    pub model: ModelRef,
    pub autopilot: bool,
    pub fusion_enabled: bool,
    pub fusion_tier: AutoTier,
    pub manual_effort: Option<String>,
    pub theme: Theme,
    pub theme_before_preview: Option<Theme>,
    pub sidebar_mode: SidebarMode,
    pub show_thinking: bool,
    pub review_expanded: bool,
    pub review_dismissed: bool,
    pub transcript_scroll_from_bottom: usize,
    pub busy: bool,
    pub frame_tick: u64,
    pub leader_until: Option<Instant>,
    pub esc_interrupt_until: Option<Instant>,
    pub delete_confirm_id: Option<String>,
    pub agents: Vec<AgentInfoV2>,
    pub models: Vec<ModelInfoV2>,
    pub providers: Vec<ProviderInfoV2>,
    pub skills: Vec<SkillInfoV2>,
    pub commands: Vec<CommandInfoV2>,
    pub mcp_servers: Vec<McpServerV2>,
    pub diff_files: Vec<FileDiffInfoV2>,
    pub diff_lines: Vec<String>,
    pub log_lines: Vec<String>,
    pub memory_items: Vec<(String, String)>,
    pub pending_perm: Option<PermissionRequestV2>,
    pub perm_selected_btn: usize,
    pub pending_form: Option<Value>,
    pub form_selected_idx: usize,
    pub dialog: Dialog,
    pub dialog_search: String,
    pub dialog_idx: usize,
    pub dialog_scroll: usize,
    pub toast: Option<Toast>,
    pub hit_regions: Vec<HitRegion>,
}

impl TuiState {
    pub fn new(
        connection_label: String,
        version: String,
        cwd: String,
        git_branch: Option<String>,
        sessions: Vec<PublicSessionInfo>,
        default_model: ModelRef,
    ) -> Self {
        let env_theme = std::env::var("OPENCODE_THEME").unwrap_or_else(|_| "onethy".to_string());
        let theme = crate::theme::theme_by_name(&env_theme);
        Self {
            route: Route::Home,
            connection_label,
            version,
            cwd,
            git_branch,
            sessions,
            active_session_id: None,
            messages: Vec::new(),
            streaming_text: String::new(),
            streaming_reasoning: String::new(),
            active_tool_note: None,
            shell_outputs: Vec::new(),
            input: String::new(),
            cursor: 0,
            pending_files: Vec::new(),
            prompt_mode: PromptMode::Normal,
            prompt_history: Vec::new(),
            history_idx: None,
            placeholder_idx: 0,
            autocomplete_open: false,
            autocomplete_idx: 0,
            agent_id: "omni".to_string(),
            model: default_model,
            autopilot: true,
            fusion_enabled: false,
            fusion_tier: AutoTier::Auto,
            manual_effort: None,
            theme: if theme.name.is_empty() {
                default_theme()
            } else {
                theme
            },
            theme_before_preview: None,
            sidebar_mode: SidebarMode::Auto,
            show_thinking: true,
            review_expanded: false,
            review_dismissed: false,
            transcript_scroll_from_bottom: 0,
            busy: false,
            frame_tick: 0,
            leader_until: None,
            esc_interrupt_until: None,
            delete_confirm_id: None,
            agents: Vec::new(),
            models: Vec::new(),
            providers: Vec::new(),
            skills: Vec::new(),
            commands: Vec::new(),
            mcp_servers: Vec::new(),
            diff_files: Vec::new(),
            diff_lines: Vec::new(),
            log_lines: Vec::new(),
            memory_items: Vec::new(),
            pending_perm: None,
            perm_selected_btn: 0,
            pending_form: None,
            form_selected_idx: 0,
            dialog: Dialog::None,
            dialog_search: String::new(),
            dialog_idx: 0,
            dialog_scroll: 0,
            toast: None,
            hit_regions: Vec::new(),
        }
    }

    pub fn notify(&mut self, kind: ToastKind, message: impl Into<String>) {
        self.toast = Some(Toast {
            message: message.into(),
            kind,
            expires_at: Instant::now() + Duration::from_secs(4),
        });
    }

    pub fn tick_timers(&mut self) {
        self.frame_tick = self.frame_tick.wrapping_add(1);
        let now = Instant::now();
        if self.toast.as_ref().is_some_and(|t| now >= t.expires_at) {
            self.toast = None;
        }
        if self.leader_until.is_some_and(|t| now >= t) {
            self.leader_until = None;
        }
        if self.esc_interrupt_until.is_some_and(|t| now >= t) {
            self.esc_interrupt_until = None;
        }
    }

    pub fn is_sidebar_visible(&self, width: u16) -> bool {
        if !matches!(self.route, Route::Session(_)) {
            return false;
        }
        match self.sidebar_mode {
            SidebarMode::Auto => width > 120,
            SidebarMode::Shown => true,
            SidebarMode::Hidden => false,
        }
    }

    pub fn active_session(&self) -> Option<&PublicSessionInfo> {
        let id = self.active_session_id.as_deref()?;
        self.sessions.iter().find(|s| s.id == id)
    }

    pub fn abbreviated_cwd(&self) -> String {
        let home = std::env::var("USERPROFILE")
            .or_else(|_| std::env::var("HOME"))
            .unwrap_or_default();
        if !home.is_empty() && self.cwd.starts_with(&home) {
            format!("~{}", &self.cwd[home.len()..])
        } else {
            self.cwd.clone()
        }
    }

    pub fn location_label(&self) -> String {
        let dir = self.abbreviated_cwd();
        match self.git_branch.as_deref() {
            Some(b) if !b.is_empty() => format!("{dir}:{b}"),
            _ => dir,
        }
    }

    pub fn ecosystem_counts(&self) -> EcosystemCounts {
        let mut skills = 0;
        let mut mods = 0;
        let mut hooks = 0;
        for s in &self.skills {
            let p = s.path.replace('\\', "/").to_ascii_lowercase();
            let n = s.name.to_ascii_lowercase();
            if p.contains("/hooks/") || n.starts_with("hook-") {
                hooks += 1;
            } else if p.contains("/mods/") || p.contains("/plugins/") || n.starts_with("mod-") {
                mods += 1;
            } else if !p.contains("/settings/") && !n.starts_with("setting-") {
                skills += 1;
            }
        }
        EcosystemCounts {
            agents: self.agents.iter().filter(|a| !a.hidden).count(),
            skills,
            mods,
            hooks,
            commands: self.commands.len(),
            mcps: self.mcp_servers.len(),
        }
    }

    pub fn mcp_summary(&self) -> (usize, usize) {
        let connected = self
            .mcp_servers
            .iter()
            .filter(|m| matches!(m.status, McpStatusV2::Connected))
            .count();
        let failed = self
            .mcp_servers
            .iter()
            .filter(|m| matches!(m.status, McpStatusV2::Failed { .. }))
            .count();
        (connected, failed)
    }

    pub fn context_usage(&self) -> (u64, u64, u8, f64) {
        let Some(session) = self.active_session() else {
            return (0, 200_000, 0, 0.0);
        };
        let total = session.tokens.input
            + session.tokens.output
            + session.tokens.reasoning
            + session.tokens.cache.read
            + session.tokens.cache.write;
        let limit = self
            .models
            .iter()
            .find(|m| m.provider_id == self.model.provider_id && m.id == self.model.id)
            .map(|m| m.limit.context)
            .filter(|&c| c > 0)
            .unwrap_or(200_000);
        let pct = ((total as f64 / limit as f64) * 100.0).round().clamp(0.0, 100.0) as u8;
        (total, limit, pct, session.cost)
    }

    pub fn model_display_name(&self) -> String {
        self.models
            .iter()
            .find(|m| m.provider_id == self.model.provider_id && m.id == self.model.id)
            .map(|m| m.name.clone())
            .unwrap_or_else(|| self.model.id.clone())
    }

    pub fn provider_display_name(&self) -> String {
        self.providers
            .iter()
            .find(|p| p.id == self.model.provider_id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| self.model.provider_id.clone())
    }

    pub fn fusion_tier_models(&self) -> (String, String, String) {
        let pick = |target: &str| -> String {
            self.models
                .iter()
                .find(|m| classify_model_tier(&m.id, &m.name) == target)
                .map(|m| format!("{} ({})", m.name, m.provider_id))
                .unwrap_or_else(|| self.model_display_name())
        };
        (pick("efficiency"), pick("balanced"), pick("intelligence"))
    }

    pub fn route_for_prompt(&self, prompt: &str) -> ModelRef {
        // When AutoMode / Fusion is disabled, strictly preserve the user's selected model & effort.
        if !self.fusion_enabled {
            return ModelRef {
                id: self.model.id.clone(),
                provider_id: self.model.provider_id.clone(),
                variant: self
                    .manual_effort
                    .clone()
                    .or_else(|| self.model.variant.clone()),
            };
        }

        let (target_tier, auto_effort) = match self.fusion_tier {
            AutoTier::Efficiency => ("efficiency", "low"),
            AutoTier::Balanced => ("balanced", "medium"),
            AutoTier::Intelligence => ("intelligence", "high"),
            AutoTier::Auto => {
                let lower = prompt.trim().to_ascii_lowercase();
                let complex_keywords = [
                    "arquitetura",
                    "refator",
                    "migra",
                    "debug",
                    "corrija",
                    "implement",
                    "otimiz",
                    "security",
                    "plan",
                    "design",
                    "stack",
                    "error",
                    "crash",
                    "bug",
                    "test",
                    "async",
                    "sql",
                    "rust",
                ];
                let is_complex = prompt.chars().count() >= 240
                    || prompt.contains('\n')
                    || complex_keywords.iter().any(|k| lower.contains(k));
                if is_complex {
                    ("intelligence", "high")
                } else if prompt.chars().count() <= 64 {
                    ("efficiency", "low")
                } else {
                    ("balanced", "medium")
                }
            }
        };

        let chosen = if self.fusion_enabled {
            self.models
                .iter()
                .find(|m| {
                    m.enabled
                        && m.provider_id == self.model.provider_id
                        && classify_model_tier(&m.id, &m.name) == target_tier
                })
                .or_else(|| {
                    self.models
                        .iter()
                        .find(|m| m.enabled && classify_model_tier(&m.id, &m.name) == target_tier)
                })
                .or_else(|| {
                    self.models
                        .iter()
                        .find(|m| m.provider_id == self.model.provider_id && m.id == self.model.id)
                })
        } else {
            self.models
                .iter()
                .find(|m| m.provider_id == self.model.provider_id && m.id == self.model.id)
        };

        let (provider_id, id, variants) = match chosen {
            Some(m) => (m.provider_id.clone(), m.id.clone(), m.variants.as_slice()),
            None => (self.model.provider_id.clone(), self.model.id.clone(), &[][..]),
        };

        let variant = if let Some(ref manual) = self.manual_effort {
            Some(manual.clone())
        } else {
            resolve_model_variant(variants, auto_effort)
        };

        ModelRef {
            id,
            provider_id,
            variant,
        }
    }

    pub fn autocomplete_items(&self) -> Vec<AutocompleteItem> {
        if self.prompt_mode == PromptMode::Shell || self.input.is_empty() {
            return Vec::new();
        }
        if let Some(after_slash) = self.input.strip_prefix('/') {
            if after_slash.contains(' ') {
                return Vec::new();
            }
            let needle = after_slash.to_ascii_lowercase();
            let mut items: Vec<AutocompleteItem> = SLASH_COMMANDS
                .iter()
                .filter(|(cmd, desc)| {
                    needle.is_empty()
                        || cmd.to_ascii_lowercase().contains(&needle)
                        || desc.to_ascii_lowercase().contains(&needle)
                })
                .map(|(cmd, desc)| AutocompleteItem {
                    insert: format!("{cmd} "),
                    label: (*cmd).to_string(),
                    description: (*desc).to_string(),
                    kind: "cmd",
                })
                .collect();
            for c in &self.commands {
                let slash = format!("/{}", c.name);
                if (needle.is_empty() || slash.to_ascii_lowercase().contains(&needle))
                    && !items.iter().any(|i| i.label == slash)
                {
                    items.push(AutocompleteItem {
                        insert: format!("{slash} "),
                        label: slash,
                        description: c.description.clone().unwrap_or_default(),
                        kind: "cmd",
                    });
                }
            }
            items.truncate(10);
            return items;
        }
        if let Some(last_word) = self.input.split_whitespace().last() {
            if let Some(query) = last_word.strip_prefix('@') {
                let needle = query.to_ascii_lowercase();
                let mut items: Vec<AutocompleteItem> = self
                    .agents
                    .iter()
                    .filter(|a| {
                        !a.hidden
                            && (needle.is_empty()
                                || a.id.to_ascii_lowercase().contains(&needle)
                                || a.name.to_ascii_lowercase().contains(&needle))
                    })
                    .take(6)
                    .map(|a| AutocompleteItem {
                        insert: format!("@{} ", a.id),
                        label: format!("@{}", a.id),
                        description: a.name.clone(),
                        kind: "agent",
                    })
                    .collect();
                for s in self
                    .skills
                    .iter()
                    .filter(|s| needle.is_empty() || s.name.to_ascii_lowercase().contains(&needle))
                    .take(4)
                {
                    items.push(AutocompleteItem {
                        insert: format!("@{} ", s.name),
                        label: format!("@{}", s.name),
                        description: s.description.clone().unwrap_or_default(),
                        kind: "skill",
                    });
                }
                items.truncate(10);
                return items;
            }
        }
        Vec::new()
    }

    pub fn filtered_palette(&self) -> Vec<&'static PaletteItem> {
        let needle = self.dialog_search.to_ascii_lowercase();
        PALETTE_ITEMS
            .iter()
            .filter(|p| {
                needle.is_empty()
                    || p.title.to_ascii_lowercase().contains(&needle)
                    || p.category.to_ascii_lowercase().contains(&needle)
                    || p.id.to_ascii_lowercase().contains(&needle)
            })
            .collect()
    }

    pub fn current_placeholder(&self) -> &'static str {
        let list = match self.prompt_mode {
            PromptMode::Normal => NORMAL_PLACEHOLDERS,
            PromptMode::Shell => SHELL_PLACEHOLDERS,
        };
        list[self.placeholder_idx % list.len()]
    }

    pub fn titlecase(s: &str) -> String {
        let mut chars = s.chars();
        match chars.next() {
            Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
            None => String::new(),
        }
    }

    pub fn open_dialog(&mut self, dialog: Dialog) {
        if matches!(dialog, Dialog::Themes) {
            self.theme_before_preview = Some(self.theme);
            let idx = crate::theme::all_themes()
                .iter()
                .position(|t| t.name == self.theme.name)
                .unwrap_or(0);
            self.dialog_idx = idx;
        } else {
            self.dialog_idx = 0;
        }
        self.dialog_search.clear();
        self.dialog_scroll = 0;
        self.delete_confirm_id = None;
        self.dialog = dialog;
    }

    pub fn close_dialog(&mut self, restore_theme: bool) {
        if restore_theme && matches!(self.dialog, Dialog::Themes) {
            if let Some(prev) = self.theme_before_preview.take() {
                self.theme = prev;
            }
        } else {
            self.theme_before_preview = None;
        }
        self.dialog = Dialog::None;
        self.dialog_search.clear();
        self.dialog_idx = 0;
        self.dialog_scroll = 0;
        self.delete_confirm_id = None;
    }
}

pub fn classify_model_tier(id: &str, name: &str) -> &'static str {
    let t = format!("{id} {name}").to_ascii_lowercase();
    if ["flash", "mini", "haiku", "nano", "lite", "small", "fast"]
        .iter()
        .any(|k| t.contains(k))
    {
        "efficiency"
    } else if [
        "opus", "gpt-5", "gpt-6", "o3", "o1", "pro", "sonnet-4", "sonnet-5", "r1", "max", "large",
    ]
    .iter()
    .any(|k| t.contains(k))
    {
        "intelligence"
    } else {
        "balanced"
    }
}

fn resolve_model_variant(
    variants: &[onethy_protocol::v2::ModelVariant],
    target: &str,
) -> Option<String> {
    if variants.is_empty() {
        return None;
    }
    if variants.iter().any(|v| v.id == target) {
        return Some(target.to_string());
    }
    let fallbacks: &[&str] = match target {
        "high" => &["xhigh", "max", "medium"],
        "low" => &["minimal", "medium"],
        "medium" => &["low", "high"],
        _ => &[],
    };
    for fb in fallbacks {
        if variants.iter().any(|v| v.id == *fb) {
            return Some((*fb).to_string());
        }
    }
    Some(variants[0].id.clone())
}
