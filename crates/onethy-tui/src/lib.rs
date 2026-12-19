pub mod client;

use anyhow::Result;
use client::TuiBackend;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use onethy_core::OnethyEngine;
use onethy_protocol::v2::{
    AgentInfoV2, AssistantContentPart, AssistantToolState, McpServerV2, ModelInfoV2, ModelRef,
    PermissionRequestV2, PublicSessionInfo, PublicSessionMessage, SkillInfoV2,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};
use ratatui::Terminal;
use serde_json::{json, Value};
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::TryRecvError;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Overlay {
    None,
    Palette,
    Agents,
    Models,
    Diffs,
    Skills,
    Mcp,
    Logs,
    Permission,
    Form,
}

#[derive(Clone, Copy)]
struct Theme {
    bg: Color,
    fg: Color,
    muted: Color,
    accent: Color,
    success: Color,
    danger: Color,
    warn: Color,
}

impl Theme {
    fn dark() -> Self {
        Self {
            bg: Color::Reset,
            fg: Color::White,
            muted: Color::DarkGray,
            accent: Color::Cyan,
            success: Color::Green,
            danger: Color::Red,
            warn: Color::Yellow,
        }
    }

    fn light() -> Self {
        Self {
            bg: Color::White,
            fg: Color::Black,
            muted: Color::Gray,
            accent: Color::Blue,
            success: Color::Green,
            danger: Color::Red,
            warn: Color::Magenta,
        }
    }
}

const PALETTE_COMMANDS: &[(&str, &str)] = &[
    ("new", "Nova Sessao"),
    ("delete", "Excluir Sessao Atual"),
    ("agent", "Trocar Agente (Ctrl+A)"),
    ("model", "Trocar Modelo (Ctrl+M)"),
    ("diff", "Ver Diffs Git (Ctrl+D)"),
    ("skills", "Explorar Skills"),
    ("mcp", "Ver MCP Servers"),
    ("logs", "Ver Logs ao Vivo (Ctrl+L)"),
    ("compact", "Compactar Sessao"),
    ("sidebar", "Alternar Sidebar (Ctrl+B)"),
    ("theme", "Alternar Tema Dark/Light (Ctrl+T)"),
    ("quit", "Sair (Ctrl+Q)"),
];

struct TuiState {
    connection_label: String,
    sessions: Vec<PublicSessionInfo>,
    selected_idx: usize,
    transcript: Vec<String>,
    streaming_line: String,
    streaming_reasoning: String,
    input: String,
    agent_id: String,
    model: ModelRef,
    show_sidebar: bool,
    dark_theme: bool,
    busy: bool,
    status_note: String,
    overlay: Overlay,
    overlay_search: String,
    overlay_idx: usize,
    overlay_scroll: usize,
    agents: Vec<AgentInfoV2>,
    models: Vec<ModelInfoV2>,
    skills: Vec<SkillInfoV2>,
    mcp_servers: Vec<McpServerV2>,
    diff_lines: Vec<String>,
    log_lines: Vec<String>,
    pending_perm: Option<PermissionRequestV2>,
    pending_form: Option<Value>,
}

pub async fn run_tui(engine: Arc<OnethyEngine>) -> Result<()> {
    run_tui_with_backend(TuiBackend::Local(engine)).await
}

pub async fn run_tui_with_backend(backend: TuiBackend) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let crossterm_backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(crossterm_backend)?;

    let res = run_loop(&mut terminal, backend).await;

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    res
}

fn cwd_string() -> String {
    std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".to_string())
}

fn format_messages(messages: Vec<PublicSessionMessage>) -> Vec<String> {
    let mut lines = Vec::new();
    for msg in messages {
        match msg {
            PublicSessionMessage::User { text, .. } => {
                lines.push(format!("[Voce] {text}"));
            }
            PublicSessionMessage::Assistant { content, .. } => {
                for part in content {
                    match part {
                        AssistantContentPart::Reasoning { text, .. } => {
                            let snippet: String = text.chars().take(160).collect();
                            lines.push(format!("[Pensando] {snippet}"));
                        }
                        AssistantContentPart::Text { text } => {
                            lines.push(format!("[Onethy] {text}"));
                        }
                        AssistantContentPart::Tool { name, state, .. } => match state {
                            AssistantToolState::Completed { .. } => {
                                lines.push(format!("[Tool: {name}] concluida"));
                            }
                            AssistantToolState::Error { error, .. } => {
                                lines.push(format!("[Tool: {name} ERRO] {}", error.message));
                            }
                            _ => lines.push(format!("[Tool: {name}] executando...")),
                        },
                    }
                }
            }
            PublicSessionMessage::System { text, .. } => {
                lines.push(format!("[Sistema] {text}"));
            }
            PublicSessionMessage::Idle {
                outcome,
                error: Some(err),
                ..
            } => {
                lines.push(format!("[{outcome}] {}", err.message));
            }
            _ => {}
        }
    }
    lines
}

async fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    backend: TuiBackend,
) -> Result<()> {
    let dir = cwd_string();
    let mut sessions = backend.list_sessions().await.unwrap_or_default();
    if sessions.is_empty() {
        let first = backend
            .create_session(&dir, Some("Nova Sessao".to_string()))
            .await?;
        sessions.push(first);
    }
    let default_model = backend.default_model().await;
    let first_id = sessions[0].id.clone();
    let initial_transcript = format_messages(backend.list_messages(&first_id).await.unwrap_or_default());

    let mut state = TuiState {
        connection_label: backend.connection_label(),
        sessions,
        selected_idx: 0,
        transcript: initial_transcript,
        streaming_line: String::new(),
        streaming_reasoning: String::new(),
        input: String::new(),
        agent_id: "omni".to_string(),
        model: default_model,
        show_sidebar: true,
        dark_theme: true,
        busy: false,
        status_note: "Ctrl+K paleta | Ctrl+M modelo | Ctrl+A agente | Ctrl+D diff | Ctrl+L logs | Ctrl+Q sair".to_string(),
        overlay: Overlay::None,
        overlay_search: String::new(),
        overlay_idx: 0,
        overlay_scroll: 0,
        agents: Vec::new(),
        models: Vec::new(),
        skills: Vec::new(),
        mcp_servers: Vec::new(),
        diff_lines: Vec::new(),
        log_lines: Vec::new(),
        pending_perm: None,
        pending_form: None,
    };

    let mut rx = backend.subscribe_events();

    loop {
        loop {
            match rx.try_recv() {
                Ok(evt) => {
                    let active_id = state.sessions.get(state.selected_idx).map(|s| s.id.clone());
                    let evt_sid = evt.data.get("sessionID").and_then(|v| v.as_str());
                    match evt.event_type.as_str() {
                        "session.execution.started" => {
                            if evt_sid == active_id.as_deref() {
                                state.busy = true;
                                state.streaming_line.clear();
                                state.streaming_reasoning.clear();
                            }
                        }
                        "session.text.delta" => {
                            if evt_sid == active_id.as_deref() {
                                if let Some(d) = evt.data.get("delta").and_then(|v| v.as_str()) {
                                    state.streaming_line.push_str(d);
                                }
                            }
                        }
                        "session.reasoning.delta" => {
                            if evt_sid == active_id.as_deref() {
                                if let Some(d) = evt.data.get("delta").and_then(|v| v.as_str()) {
                                    state.streaming_reasoning.push_str(d);
                                }
                            }
                        }
                        "session.execution.succeeded" | "session.execution.failed" => {
                            if evt_sid == active_id.as_deref() {
                                state.busy = false;
                                state.streaming_line.clear();
                                state.streaming_reasoning.clear();
                                if let Some(sid) = active_id {
                                    state.transcript = format_messages(
                                        backend.list_messages(&sid).await.unwrap_or_default(),
                                    );
                                }
                            }
                        }
                        "permission.asked" => {
                            let perms = backend.list_pending_permissions().await;
                            if let Some(p) = perms.into_iter().next() {
                                state.pending_perm = Some(p);
                                state.overlay = Overlay::Permission;
                            }
                        }
                        "form.created" => {
                            let forms = backend.list_forms().await;
                            if let Some(f) = forms.into_iter().next() {
                                state.pending_form = Some(f);
                                state.overlay = Overlay::Form;
                            }
                        }
                        "session.deleted" | "session.created" => {
                            let fresh = backend.list_sessions().await.unwrap_or_default();
                            if !fresh.is_empty() {
                                state.sessions = fresh;
                                if state.selected_idx >= state.sessions.len() {
                                    state.selected_idx = state.sessions.len() - 1;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Lagged(_)) => break,
                Err(TryRecvError::Closed) => break,
            }
        }

        terminal.draw(|frame| draw_ui(frame, &state))?;

        if !event::poll(Duration::from_millis(50))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && key.code == KeyCode::Char('q') {
            break;
        }
        if ctrl && key.code == KeyCode::Char('c') && state.busy {
            if let Some(s) = state.sessions.get(state.selected_idx) {
                backend.interrupt(&s.id).await;
                state.busy = false;
                state.status_note = "Execucao interrompida".to_string();
            }
            continue;
        }

        if state.overlay != Overlay::None {
            handle_overlay_key(&mut state, &backend, key.code, &dir).await?;
            continue;
        }

        if ctrl {
            match key.code {
                KeyCode::Char('k') => {
                    state.overlay = Overlay::Palette;
                    state.overlay_search.clear();
                    state.overlay_idx = 0;
                }
                KeyCode::Char('b') => state.show_sidebar = !state.show_sidebar,
                KeyCode::Char('t') => state.dark_theme = !state.dark_theme,
                KeyCode::Char('a') => open_agents(&mut state, &backend).await,
                KeyCode::Char('m') => open_models(&mut state, &backend).await,
                KeyCode::Char('d') => open_diffs(&mut state, &backend).await,
                KeyCode::Char('l') => open_logs(&mut state, &backend).await,
                KeyCode::Char('n') => create_new_session(&mut state, &backend, &dir).await,
                _ => {}
            }
            continue;
        }

        match key.code {
            KeyCode::Enter => {
                let prompt = state.input.trim().to_string();
                state.input.clear();
                if prompt.is_empty() {
                    continue;
                }
                if prompt == "/help" || prompt == "/commands" {
                    state.overlay = Overlay::Palette;
                    state.overlay_search.clear();
                    state.overlay_idx = 0;
                    continue;
                }
                if prompt == "/logs" {
                    open_logs(&mut state, &backend).await;
                    continue;
                }
                if prompt == "/diff" {
                    open_diffs(&mut state, &backend).await;
                    continue;
                }
                if let Some(active) = state.sessions.get(state.selected_idx) {
                    let sid = active.id.clone();
                    state.transcript.push(format!("[Voce] {prompt}"));
                    state.busy = true;
                    if let Err(err) = backend.prompt(&sid, prompt).await {
                        state.busy = false;
                        state.status_note = format!("Erro: {err}");
                    }
                }
            }
            KeyCode::Backspace => {
                state.input.pop();
            }
            KeyCode::Up => {
                if state.selected_idx > 0 {
                    state.selected_idx -= 1;
                    if let Some(s) = state.sessions.get(state.selected_idx) {
                        state.transcript =
                            format_messages(backend.list_messages(&s.id).await.unwrap_or_default());
                    }
                }
            }
            KeyCode::Down => {
                if state.selected_idx + 1 < state.sessions.len() {
                    state.selected_idx += 1;
                    if let Some(s) = state.sessions.get(state.selected_idx) {
                        state.transcript =
                            format_messages(backend.list_messages(&s.id).await.unwrap_or_default());
                    }
                }
            }
            KeyCode::Char(c) => state.input.push(c),
            _ => {}
        }
    }

    Ok(())
}

async fn create_new_session(state: &mut TuiState, backend: &TuiBackend, dir: &str) {
    if let Ok(created) = backend
        .create_session(dir, Some("Nova Sessao".to_string()))
        .await
    {
        state.sessions.insert(0, created);
        state.selected_idx = 0;
        state.transcript.clear();
        state.status_note = "Nova sessao criada".to_string();
    }
}

async fn open_agents(state: &mut TuiState, backend: &TuiBackend) {
    state.agents = backend.list_agents().await;
    state.overlay = Overlay::Agents;
    state.overlay_search.clear();
    state.overlay_idx = 0;
}

async fn open_models(state: &mut TuiState, backend: &TuiBackend) {
    state.models = backend.list_models().await;
    state.overlay = Overlay::Models;
    state.overlay_search.clear();
    state.overlay_idx = 0;
}

async fn open_diffs(state: &mut TuiState, backend: &TuiBackend) {
    if let Some(s) = state.sessions.get(state.selected_idx) {
        state.diff_lines = backend.list_diffs(&s.id).await;
    }
    state.overlay = Overlay::Diffs;
    state.overlay_scroll = 0;
}

async fn open_logs(state: &mut TuiState, backend: &TuiBackend) {
    state.log_lines = backend.read_logs(160).await;
    state.overlay = Overlay::Logs;
    state.overlay_scroll = state.log_lines.len().saturating_sub(20);
}

async fn handle_overlay_key(
    state: &mut TuiState,
    backend: &TuiBackend,
    code: KeyCode,
    dir: &str,
) -> Result<()> {
    match state.overlay {
        Overlay::Permission => {
            if let Some(perm) = state.pending_perm.clone() {
                match code {
                    KeyCode::Char('a') | KeyCode::Char('A') => {
                        backend
                            .reply_permission(&perm.session_id, &perm.id, "once")
                            .await;
                        state.pending_perm = None;
                        state.overlay = Overlay::None;
                        state.status_note = "Permissao aprovada (1x)".to_string();
                    }
                    KeyCode::Char('w') | KeyCode::Char('W') => {
                        backend
                            .reply_permission(&perm.session_id, &perm.id, "always")
                            .await;
                        state.pending_perm = None;
                        state.overlay = Overlay::None;
                        state.status_note = "Permissao aprovada (sempre)".to_string();
                    }
                    KeyCode::Char('d') | KeyCode::Char('D') | KeyCode::Esc => {
                        backend
                            .reply_permission(&perm.session_id, &perm.id, "reject")
                            .await;
                        state.pending_perm = None;
                        state.overlay = Overlay::None;
                        state.status_note = "Permissao negada".to_string();
                    }
                    _ => {}
                }
            } else {
                state.overlay = Overlay::None;
            }
            return Ok(());
        }
        Overlay::Form => {
            if let Some(form) = state.pending_form.clone() {
                let sid = form["sessionID"].as_str().unwrap_or("").to_string();
                let fid = form["id"].as_str().unwrap_or("").to_string();
                let opts = form["options"].as_array().cloned().unwrap_or_default();
                match code {
                    KeyCode::Esc => state.overlay = Overlay::None,
                    KeyCode::Char(c) if c.is_ascii_digit() => {
                        let idx = (c as u8 - b'1') as usize;
                        if let Some(val) = opts.get(idx) {
                            backend
                                .reply_form(&sid, &fid, json!({ "answer": val }))
                                .await;
                            state.pending_form = None;
                            state.overlay = Overlay::None;
                        }
                    }
                    KeyCode::Enter => {
                        let val = opts.first().cloned().unwrap_or_else(|| json!("ok"));
                        backend
                            .reply_form(&sid, &fid, json!({ "answer": val }))
                            .await;
                        state.pending_form = None;
                        state.overlay = Overlay::None;
                    }
                    _ => {}
                }
            } else {
                state.overlay = Overlay::None;
            }
            return Ok(());
        }
        Overlay::Diffs | Overlay::Logs | Overlay::Skills | Overlay::Mcp => {
            match code {
                KeyCode::Esc | KeyCode::Char('q') => state.overlay = Overlay::None,
                KeyCode::Up => state.overlay_scroll = state.overlay_scroll.saturating_sub(1),
                KeyCode::Down => state.overlay_scroll = state.overlay_scroll.saturating_add(1),
                KeyCode::PageUp => state.overlay_scroll = state.overlay_scroll.saturating_sub(10),
                KeyCode::PageDown => state.overlay_scroll = state.overlay_scroll.saturating_add(10),
                KeyCode::Char('r') if state.overlay == Overlay::Logs => {
                    state.log_lines = backend.read_logs(160).await;
                }
                _ => {}
            }
            return Ok(());
        }
        Overlay::Palette => match code {
            KeyCode::Esc => state.overlay = Overlay::None,
            KeyCode::Up => state.overlay_idx = state.overlay_idx.saturating_sub(1),
            KeyCode::Down => state.overlay_idx = state.overlay_idx.saturating_add(1),
            KeyCode::Backspace => {
                state.overlay_search.pop();
                state.overlay_idx = 0;
            }
            KeyCode::Enter => {
                let needle = state.overlay_search.to_ascii_lowercase();
                let filtered: Vec<_> = PALETTE_COMMANDS
                    .iter()
                    .filter(|(_, label)| needle.is_empty() || label.to_ascii_lowercase().contains(&needle))
                    .collect();
                if let Some((cmd, _)) = filtered.get(state.overlay_idx) {
                    let chosen = *cmd;
                    state.overlay = Overlay::None;
                    match chosen {
                        "new" => create_new_session(state, backend, dir).await,
                        "delete" => {
                            if let Some(s) = state.sessions.get(state.selected_idx).cloned() {
                                let _ = backend.delete_session(&s.id).await;
                                state.sessions = backend.list_sessions().await.unwrap_or_default();
                                state.selected_idx = 0;
                                state.transcript.clear();
                                state.status_note = "Sessao excluida".to_string();
                            }
                        }
                        "agent" => open_agents(state, backend).await,
                        "model" => open_models(state, backend).await,
                        "diff" => open_diffs(state, backend).await,
                        "skills" => {
                            state.skills = backend.list_skills().await;
                            state.overlay = Overlay::Skills;
                            state.overlay_scroll = 0;
                        }
                        "mcp" => {
                            state.mcp_servers = backend.list_mcp().await;
                            state.overlay = Overlay::Mcp;
                            state.overlay_scroll = 0;
                        }
                        "logs" => open_logs(state, backend).await,
                        "compact" => {
                            if let Some(s) = state.sessions.get(state.selected_idx) {
                                let _ = backend.compact_session(&s.id).await;
                                state.transcript = format_messages(
                                    backend.list_messages(&s.id).await.unwrap_or_default(),
                                );
                                state.status_note = "Sessao compactada".to_string();
                            }
                        }
                        "sidebar" => state.show_sidebar = !state.show_sidebar,
                        "theme" => state.dark_theme = !state.dark_theme,
                        "quit" => std::process::exit(0),
                        _ => {}
                    }
                }
            }
            KeyCode::Char(c) => {
                state.overlay_search.push(c);
                state.overlay_idx = 0;
            }
            _ => {}
        },
        Overlay::Agents => match code {
            KeyCode::Esc => state.overlay = Overlay::None,
            KeyCode::Up => state.overlay_idx = state.overlay_idx.saturating_sub(1),
            KeyCode::Down => state.overlay_idx = state.overlay_idx.saturating_add(1),
            KeyCode::Backspace => {
                state.overlay_search.pop();
                state.overlay_idx = 0;
            }
            KeyCode::Enter => {
                let needle = state.overlay_search.to_ascii_lowercase();
                let filtered: Vec<_> = state
                    .agents
                    .iter()
                    .filter(|a| {
                        needle.is_empty()
                            || a.id.to_ascii_lowercase().contains(&needle)
                            || a.name.to_ascii_lowercase().contains(&needle)
                    })
                    .collect();
                if let Some(agent) = filtered.get(state.overlay_idx) {
                    let chosen = agent.id.clone();
                    if let Some(s) = state.sessions.get(state.selected_idx) {
                        let _ = backend.switch_agent(&s.id, chosen.clone()).await;
                    }
                    state.agent_id = chosen;
                    state.status_note = format!("Agente: {}", state.agent_id);
                    state.overlay = Overlay::None;
                }
            }
            KeyCode::Char(c) => {
                state.overlay_search.push(c);
                state.overlay_idx = 0;
            }
            _ => {}
        },
        Overlay::Models => match code {
            KeyCode::Esc => state.overlay = Overlay::None,
            KeyCode::Up => state.overlay_idx = state.overlay_idx.saturating_sub(1),
            KeyCode::Down => state.overlay_idx = state.overlay_idx.saturating_add(1),
            KeyCode::Backspace => {
                state.overlay_search.pop();
                state.overlay_idx = 0;
            }
            KeyCode::Enter => {
                let needle = state.overlay_search.to_ascii_lowercase();
                let filtered: Vec<_> = state
                    .models
                    .iter()
                    .filter(|m| {
                        needle.is_empty()
                            || m.id.to_ascii_lowercase().contains(&needle)
                            || m.provider_id.to_ascii_lowercase().contains(&needle)
                    })
                    .collect();
                if let Some(m) = filtered.get(state.overlay_idx) {
                    let mref = ModelRef {
                        id: m.id.clone(),
                        provider_id: m.provider_id.clone(),
                        variant: None,
                    };
                    if let Some(s) = state.sessions.get(state.selected_idx) {
                        let _ = backend.switch_model(&s.id, mref.clone()).await;
                    }
                    state.status_note = format!("Modelo: {}/{}", mref.provider_id, mref.id);
                    state.model = mref;
                    state.overlay = Overlay::None;
                }
            }
            KeyCode::Char(c) => {
                state.overlay_search.push(c);
                state.overlay_idx = 0;
            }
            _ => {}
        },
        Overlay::None => {}
    }
    Ok(())
}

fn draw_ui(frame: &mut ratatui::Frame<'_>, state: &TuiState) {
    let theme = if state.dark_theme {
        Theme::dark()
    } else {
        Theme::light()
    };
    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(5),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .split(frame.area());

    let header = Paragraph::new(Line::from(vec![
        Span::styled(
            " OnethyCode Rust TUI ",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("| {} | ", state.connection_label),
            Style::default().fg(theme.success),
        ),
        Span::styled(
            format!("{} | {}/{}", state.agent_id, state.model.provider_id, state.model.id),
            Style::default().fg(theme.fg),
        ),
    ]))
    .style(Style::default().bg(theme.bg))
    .block(Block::default().borders(Borders::BOTTOM));
    frame.render_widget(header, root[0]);

    let body_constraints = if state.show_sidebar {
        vec![Constraint::Length(28), Constraint::Min(20)]
    } else {
        vec![Constraint::Length(0), Constraint::Min(20)]
    };
    let body = Layout::default()
        .direction(Direction::Horizontal)
        .constraints(body_constraints)
        .split(root[1]);

    if state.show_sidebar {
        let items: Vec<ListItem> = state
            .sessions
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let title = s.title.as_deref().unwrap_or("Sessao");
                let style = if i == state.selected_idx {
                    Style::default()
                        .fg(theme.accent)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg)
                };
                ListItem::new(Line::from(Span::styled(format!(" {title}"), style)))
            })
            .collect();
        let list = List::new(items)
            .block(Block::default().title(" Sessoes ").borders(Borders::ALL))
            .style(Style::default().bg(theme.bg));
        frame.render_widget(list, body[0]);
    }

    let mut chat_lines: Vec<Line> = state
        .transcript
        .iter()
        .map(|l| {
            let color = if l.starts_with("[Voce]") {
                theme.accent
            } else if l.contains("ERRO") || l.starts_with("[failed]") {
                theme.danger
            } else if l.starts_with("[Tool:") {
                theme.warn
            } else {
                theme.fg
            };
            Line::from(Span::styled(l.clone(), Style::default().fg(color)))
        })
        .collect();
    if !state.streaming_reasoning.is_empty() {
        chat_lines.push(Line::from(Span::styled(
            format!("[Pensando] {}", state.streaming_reasoning),
            Style::default().fg(theme.muted),
        )));
    }
    if !state.streaming_line.is_empty() {
        chat_lines.push(Line::from(Span::styled(
            format!("[Onethy] {}", state.streaming_line),
            Style::default().fg(theme.fg),
        )));
    }
    let chat = Paragraph::new(chat_lines)
        .wrap(Wrap { trim: false })
        .block(
            Block::default()
                .title(if state.busy { " Chat (gerando...) " } else { " Chat " })
                .borders(Borders::ALL),
        )
        .style(Style::default().bg(theme.bg));
    frame.render_widget(chat, body[1]);

    let input = Paragraph::new(state.input.as_str())
        .wrap(Wrap { trim: false })
        .block(
            Block::default()
                .title(" Mensagem (/help ou Ctrl+K para comandos) ")
                .borders(Borders::ALL),
        )
        .style(Style::default().fg(theme.fg).bg(theme.bg));
    frame.render_widget(input, root[2]);

    let status = Paragraph::new(format!(" {}", state.status_note))
        .style(Style::default().fg(theme.muted).bg(theme.bg));
    frame.render_widget(status, root[3]);

    if state.overlay != Overlay::None {
        draw_overlay(frame, state, theme);
    }
}

fn draw_overlay(frame: &mut ratatui::Frame<'_>, state: &TuiState, theme: Theme) {
    let area = centered_rect(76, 70, frame.area());
    frame.render_widget(Clear, area);

    let title = match state.overlay {
        Overlay::Palette => " Paleta de Comandos (Enter executar | Esc fechar) ",
        Overlay::Agents => " Agentes (digite para filtrar | Enter selecionar) ",
        Overlay::Models => " Modelos (digite para filtrar | Enter selecionar) ",
        Overlay::Diffs => " Diffs Git (Setas/PgUp/PgDn rolar | Esc fechar) ",
        Overlay::Skills => " Skills (Setas rolar | Esc fechar) ",
        Overlay::Mcp => " MCP Servers (Esc fechar) ",
        Overlay::Logs => " Logs ao Vivo (R atualizar | Esc fechar) ",
        Overlay::Permission => " Aprovacao de Permissao ([A] 1x | [W] Sempre | [D] Negar) ",
        Overlay::Form => " Pergunta Interativa ([1-9] escolher | Enter padrao | Esc fechar) ",
        Overlay::None => "",
    };

    let mut lines: Vec<Line> = Vec::new();
    let needle = state.overlay_search.to_ascii_lowercase();

    match state.overlay {
        Overlay::Palette => {
            lines.push(Line::from(Span::styled(
                format!("Busca: {}", state.overlay_search),
                Style::default().fg(theme.accent),
            )));
            for (i, (_, label)) in PALETTE_COMMANDS
                .iter()
                .filter(|(_, l)| needle.is_empty() || l.to_ascii_lowercase().contains(&needle))
                .enumerate()
            {
                let style = if i == state.overlay_idx {
                    Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg)
                };
                lines.push(Line::from(Span::styled(format!(" {label}"), style)));
            }
        }
        Overlay::Agents => {
            lines.push(Line::from(Span::styled(
                format!("Busca: {}", state.overlay_search),
                Style::default().fg(theme.accent),
            )));
            for (i, a) in state
                .agents
                .iter()
                .filter(|a| {
                    needle.is_empty()
                        || a.id.to_ascii_lowercase().contains(&needle)
                        || a.name.to_ascii_lowercase().contains(&needle)
                })
                .take(40)
                .enumerate()
            {
                let style = if i == state.overlay_idx {
                    Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg)
                };
                lines.push(Line::from(Span::styled(
                    format!(" {} - {}", a.id, a.name),
                    style,
                )));
            }
        }
        Overlay::Models => {
            lines.push(Line::from(Span::styled(
                format!("Busca: {}", state.overlay_search),
                Style::default().fg(theme.accent),
            )));
            for (i, m) in state
                .models
                .iter()
                .filter(|m| {
                    needle.is_empty()
                        || m.id.to_ascii_lowercase().contains(&needle)
                        || m.provider_id.to_ascii_lowercase().contains(&needle)
                })
                .take(40)
                .enumerate()
            {
                let style = if i == state.overlay_idx {
                    Style::default().fg(theme.accent).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg)
                };
                lines.push(Line::from(Span::styled(
                    format!(" {}/{} ({})", m.provider_id, m.id, m.name),
                    style,
                )));
            }
        }
        Overlay::Diffs => {
            for l in state.diff_lines.iter().skip(state.overlay_scroll) {
                let color = if l.starts_with('+') {
                    theme.success
                } else if l.starts_with('-') {
                    theme.danger
                } else if l.starts_with("@@") || l.starts_with("===") {
                    theme.accent
                } else {
                    theme.fg
                };
                lines.push(Line::from(Span::styled(l.clone(), Style::default().fg(color))));
            }
            if lines.is_empty() {
                lines.push(Line::from("Sem alteracoes pendentes."));
            }
        }
        Overlay::Skills => {
            for s in state.skills.iter().skip(state.overlay_scroll).take(60) {
                lines.push(Line::from(Span::styled(
                    format!(" {} ({})", s.name, s.description.as_deref().unwrap_or("")),
                    Style::default().fg(theme.fg),
                )));
            }
        }
        Overlay::Mcp => {
            for m in &state.mcp_servers {
                lines.push(Line::from(Span::styled(
                    format!(" {} -> {:?}", m.name, m.status),
                    Style::default().fg(theme.fg),
                )));
            }
        }
        Overlay::Logs => {
            for l in state.log_lines.iter().skip(state.overlay_scroll) {
                let color = if l.contains("level=ERROR") {
                    theme.danger
                } else if l.contains("level=WARN") {
                    theme.warn
                } else if l.contains("level=DEBUG") {
                    theme.muted
                } else {
                    theme.fg
                };
                lines.push(Line::from(Span::styled(l.clone(), Style::default().fg(color))));
            }
        }
        Overlay::Permission => {
            if let Some(ref perm) = state.pending_perm {
                lines.push(Line::from(format!("Acao: {}", perm.action)));
                lines.push(Line::from(format!("Recursos: {:?}", perm.resources)));
                lines.push(Line::from("[A] Permitir 1x   [W] Sempre   [D] Negar"));
            }
        }
        Overlay::Form => {
            if let Some(ref f) = state.pending_form {
                lines.push(Line::from(
                    f["question"].as_str().unwrap_or("Escolha uma opcao:").to_string(),
                ));
                if let Some(opts) = f["options"].as_array() {
                    for (i, o) in opts.iter().enumerate() {
                        lines.push(Line::from(format!(" [{}] {}", i + 1, o)));
                    }
                }
            }
        }
        Overlay::None => {}
    }

    let popup = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .block(Block::default().title(title).borders(Borders::ALL))
        .style(Style::default().bg(theme.bg).fg(theme.fg));
    frame.render_widget(popup, area);
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}
