use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use onethy_core::OnethyEngine;
use onethy_protocol::v2::{
    AssistantContentPart, AssistantToolState, CreateSessionRequestV2, ModelRef, PromptRequestV2,
    PublicSessionInfo, PublicSessionMessage,
};
use onethy_protocol::PermissionMode;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, Paragraph, Wrap};
use ratatui::Terminal;
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::TryRecvError;

struct TuiState {
    sessions: Vec<PublicSessionInfo>,
    selected_idx: usize,
    transcript: Vec<String>,
    streaming_line: String,
    streaming_reasoning: String,
    input: String,
    agent_id: String,
    model: ModelRef,
    permission_mode: PermissionMode,
    show_sidebar: bool,
    busy: bool,
    status_note: String,
}

pub async fn run_tui(engine: Arc<OnethyEngine>) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let res = run_loop(&mut terminal, engine).await;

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

fn load_transcript(engine: &OnethyEngine, session_id: &str) -> Vec<String> {
    let Ok(messages) = engine.list_messages_v2(session_id) else {
        return Vec::new();
    };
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
    engine: Arc<OnethyEngine>,
) -> Result<()> {
    let cfg = engine.config();
    let dir = cwd_string();
    let mut sessions = engine.list_sessions_v2(Some(false), None, None, 100)?;
    if sessions.is_empty() {
        let first = engine.create_session_v2(
            &dir,
            CreateSessionRequestV2 {
                title: Some("Nova Sessao".to_string()),
                ..Default::default()
            },
        )?;
        sessions.push(first);
    }

    let default_model = engine
        .default_model_v2()
        .map(|m| ModelRef {
            id: m.id,
            provider_id: m.provider_id,
            variant: None,
        })
        .unwrap_or(ModelRef {
            id: "big-pickle".to_string(),
            provider_id: "opencode".to_string(),
            variant: None,
        });

    let initial_transcript = sessions
        .first()
        .map(|s| load_transcript(&engine, &s.id))
        .unwrap_or_default();

    let mut state = TuiState {
        sessions,
        selected_idx: 0,
        transcript: initial_transcript,
        streaming_line: String::new(),
        streaming_reasoning: String::new(),
        input: String::new(),
        agent_id: "omni".to_string(),
        model: default_model,
        permission_mode: cfg.permission_mode,
        show_sidebar: true,
        busy: false,
        status_note: "Comandos: /new /agent <id> /model <prov/id> /mode /skills /mcp /help | Ctrl+B sidebar | Esc sair".to_string(),
    };

    let mut rx = engine.subscribe_v2();

    loop {
        loop {
            match rx.try_recv() {
                Ok(ev) => match ev.event_type.as_str() {
                    "session.reasoning.delta" => {
                        if let Some(d) = ev.data.get("delta").and_then(|v| v.as_str()) {
                            state.streaming_reasoning.push_str(d);
                        }
                    }
                    "session.text.delta" => {
                        if let Some(d) = ev.data.get("delta").and_then(|v| v.as_str()) {
                            state.streaming_line.push_str(d);
                        }
                    }
                    "session.tool.called" => {
                        if let Some(id) = ev.data.get("id").and_then(|v| v.as_str()) {
                            state.transcript.push(format!("[Tool] chamando {id}..."));
                        }
                    }
                    "session.execution.succeeded" => {
                        state.busy = false;
                        state.streaming_line.clear();
                        state.streaming_reasoning.clear();
                        if let Some(s) = state.sessions.get(state.selected_idx) {
                            state.transcript = load_transcript(&engine, &s.id);
                        }
                        state.status_note = "Execucao concluida".to_string();
                    }
                    "session.execution.failed" => {
                        state.busy = false;
                        state.streaming_line.clear();
                        state.streaming_reasoning.clear();
                        let msg = ev
                            .data
                            .pointer("/error/message")
                            .and_then(|v| v.as_str())
                            .unwrap_or("erro desconhecido");
                        state.transcript.push(format!("[Erro] {msg}"));
                        state.status_note = "Falha na execucao".to_string();
                    }
                    "session.created" | "session.deleted" | "session.renamed" => {
                        if let Ok(updated) = engine.list_sessions_v2(Some(false), None, None, 100) {
                            state.sessions = updated;
                        }
                    }
                    _ => {}
                },
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Lagged(_)) => continue,
                Err(TryRecvError::Closed) => break,
            }
        }

        terminal.draw(|frame| {
            let root = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(3),
                    Constraint::Min(10),
                    Constraint::Length(4),
                ])
                .split(frame.area());

            let mode_label = match state.permission_mode {
                PermissionMode::Autopilot => "Autopilot · Permitir tudo",
                PermissionMode::Interactive => "Interativo · Perguntar",
            };
            let header = Paragraph::new(Line::from(vec![
                Span::styled(
                    " OnethyCode ",
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(" [{} · {}/{}] ", state.agent_id, state.model.provider_id, state.model.id),
                    Style::default().fg(Color::Cyan),
                ),
                Span::styled(format!(" {mode_label} | "), Style::default().fg(Color::White)),
                Span::styled(&state.status_note, Style::default().fg(Color::DarkGray)),
            ]))
            .block(Block::default().borders(Borders::ALL).title("OnethyCode 100% Rust"));
            frame.render_widget(header, root[0]);

            let body = if state.show_sidebar {
                Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Length(30), Constraint::Min(40)])
                    .split(root[1])
            } else {
                Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Length(0), Constraint::Min(40)])
                    .split(root[1])
            };

            if state.show_sidebar {
                let items: Vec<ListItem> = state
                    .sessions
                    .iter()
                    .enumerate()
                    .map(|(i, s)| {
                        let marker = if i == state.selected_idx { "> " } else { "  " };
                        let title = s.title.as_deref().unwrap_or("Nova Sessao");
                        let style = if i == state.selected_idx {
                            Style::default()
                                .fg(Color::Green)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default()
                        };
                        ListItem::new(format!("{marker}{title}")).style(style)
                    })
                    .collect();
                let sidebar = List::new(items)
                    .block(Block::default().borders(Borders::ALL).title("Sessoes"));
                frame.render_widget(sidebar, body[0]);
            }

            let mut all_lines: Vec<Line> = state
                .transcript
                .iter()
                .map(|l| Line::from(l.as_str()))
                .collect();
            if !state.streaming_reasoning.is_empty() {
                all_lines.push(Line::styled(
                    format!("[Pensando] {}", state.streaming_reasoning),
                    Style::default().fg(Color::Yellow),
                ));
            }
            if !state.streaming_line.is_empty() {
                all_lines.push(Line::styled(
                    format!("[Onethy] {}", state.streaming_line),
                    Style::default().fg(Color::Green),
                ));
            }
            if all_lines.is_empty() {
                all_lines.push(Line::styled(
                    "Vamos construir algo incrivel. Digite sua mensagem ou /help.",
                    Style::default().fg(Color::DarkGray),
                ));
            }
            let chat = Paragraph::new(all_lines)
                .wrap(Wrap { trim: false })
                .block(Block::default().borders(Borders::ALL).title("Conversa"));
            frame.render_widget(chat, body[1]);

            let prompt_title = if state.busy {
                "Executando em Rust..."
            } else {
                "Pergunte qualquer coisa, / para comandos (Enter para enviar)"
            };
            let composer = Paragraph::new(state.input.as_str())
                .block(Block::default().borders(Borders::ALL).title(prompt_title));
            frame.render_widget(composer, root[2]);
        })?;

        if event::poll(Duration::from_millis(60))? {
            if let Event::Key(key) = event::read()? {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                if key.code == KeyCode::Esc
                    || (key.code == KeyCode::Char('c')
                        && key.modifiers.contains(KeyModifiers::CONTROL))
                {
                    break;
                }
                if key.code == KeyCode::Char('b') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    state.show_sidebar = !state.show_sidebar;
                    continue;
                }
                if key.code == KeyCode::F(2) {
                    state.permission_mode = match state.permission_mode {
                        PermissionMode::Autopilot => PermissionMode::Interactive,
                        PermissionMode::Interactive => PermissionMode::Autopilot,
                    };
                    continue;
                }
                if key.code == KeyCode::Char('n') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    let created = engine.create_session_v2(&dir, CreateSessionRequestV2::default())?;
                    state.sessions = engine.list_sessions_v2(Some(false), None, None, 100)?;
                    state.selected_idx = state
                        .sessions
                        .iter()
                        .position(|s| s.id == created.id)
                        .unwrap_or(0);
                    state.transcript.clear();
                    continue;
                }
                if key.code == KeyCode::Up && !state.sessions.is_empty() {
                    state.selected_idx = state.selected_idx.saturating_sub(1);
                    if let Some(s) = state.sessions.get(state.selected_idx) {
                        state.transcript = load_transcript(&engine, &s.id);
                    }
                    continue;
                }
                if key.code == KeyCode::Down && state.selected_idx + 1 < state.sessions.len() {
                    state.selected_idx += 1;
                    if let Some(s) = state.sessions.get(state.selected_idx) {
                        state.transcript = load_transcript(&engine, &s.id);
                    }
                    continue;
                }
                match key.code {
                    KeyCode::Backspace => {
                        state.input.pop();
                    }
                    KeyCode::Char(ch) => {
                        state.input.push(ch);
                    }
                    KeyCode::Enter if !state.busy && !state.input.trim().is_empty() => {
                        let text = state.input.trim().to_string();
                        state.input.clear();
                        if text == "/quit" || text == "/exit" {
                            break;
                        }
                        if text == "/clear" {
                            state.transcript.clear();
                            continue;
                        }
                        if text == "/mode" {
                            state.permission_mode = match state.permission_mode {
                                PermissionMode::Autopilot => PermissionMode::Interactive,
                                PermissionMode::Interactive => PermissionMode::Autopilot,
                            };
                            continue;
                        }
                        if text == "/help" {
                            state.transcript.push("[Sistema] /new, /agent <id>, /model <prov/id>, /mode, /skills, /mcp, /clear, /quit".to_string());
                            continue;
                        }
                        if text == "/skills" {
                            let skills = engine.skills_v2(Some(std::path::Path::new(&dir)));
                            state.transcript.push(format!("[Skills] {} disponiveis", skills.len()));
                            continue;
                        }
                        if text == "/mcp" {
                            let mcps = engine.mcp_servers_v2(Some(std::path::Path::new(&dir)));
                            let names: Vec<String> = mcps.into_iter().map(|m| m.name).collect();
                            state.transcript.push(format!("[MCP] {}", names.join(", ")));
                            continue;
                        }
                        if let Some(rest) = text.strip_prefix("/agent ") {
                            state.agent_id = rest.trim().to_string();
                            if let Some(s) = state.sessions.get(state.selected_idx) {
                                let _ = engine.switch_session_agent_v2(&s.id, state.agent_id.clone());
                            }
                            continue;
                        }
                        if let Some(rest) = text.strip_prefix("/model ") {
                            if let Some((p, m)) = rest.trim().split_once('/') {
                                state.model = ModelRef {
                                    id: m.to_string(),
                                    provider_id: p.to_string(),
                                    variant: None,
                                };
                                if let Some(s) = state.sessions.get(state.selected_idx) {
                                    let _ = engine.switch_session_model_v2(&s.id, state.model.clone());
                                }
                            }
                            continue;
                        }
                        if text == "/new" {
                            let created =
                                engine.create_session_v2(&dir, CreateSessionRequestV2::default())?;
                            state.sessions = engine.list_sessions_v2(Some(false), None, None, 100)?;
                            state.selected_idx = state
                                .sessions
                                .iter()
                                .position(|s| s.id == created.id)
                                .unwrap_or(0);
                            state.transcript.clear();
                            continue;
                        }
                        if let Some(session) = state.sessions.get(state.selected_idx).cloned() {
                            state.busy = true;
                            state.transcript.push(format!("[Voce] {text}"));
                            let _ = engine.prompt_v2(
                                &session.id,
                                PromptRequestV2 {
                                    text,
                                    ..Default::default()
                                },
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(())
}
