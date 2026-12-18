use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use onethy_core::OnethyEngine;
use onethy_protocol::{
    ContentPart, CreateSessionRequest, MessageRole, PermissionMode, PromptRequest, ServerEvent, Session,
};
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
    sessions: Vec<Session>,
    selected_idx: usize,
    transcript: Vec<String>,
    streaming_line: String,
    input: String,
    permission_mode: PermissionMode,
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

fn load_transcript(engine: &OnethyEngine, session_id: &str) -> Vec<String> {
    let Ok(messages) = engine.list_messages(session_id) else {
        return vec!["Falha ao carregar mensagens.".to_string()];
    };
    let mut lines = Vec::new();
    for msg in messages {
        let prefix = match msg.role {
            MessageRole::User => "Voce",
            MessageRole::Assistant => "Onethy",
            MessageRole::Tool => "Tool",
            MessageRole::System => "Sistema",
        };
        for part in msg.parts {
            match part {
                ContentPart::Text { text } => lines.push(format!("[{prefix}] {text}")),
                ContentPart::Reasoning { text } => lines.push(format!("[Pensando] {text}")),
                ContentPart::ToolUse { name, .. } => lines.push(format!("[Tool -> {name}] executando...")),
                ContentPart::ToolResult { name, output, is_error, .. } => {
                    let tag = if is_error { "ERRO" } else { "OK" };
                    let snippet: String = output.chars().take(180).collect();
                    lines.push(format!("[Tool <- {name} ({tag})] {snippet}"));
                }
            }
        }
    }
    lines
}

async fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    engine: Arc<OnethyEngine>,
) -> Result<()> {
    let cfg = engine.config();
    let mut sessions = engine.list_sessions()?;
    if sessions.is_empty() {
        let first = engine.create_session(CreateSessionRequest {
            title: Some("Sessao Principal".to_string()),
            directory: None,
            provider_id: None,
            model: None,
            permission_mode: None,
            agent_id: None,
            effort: None,
        })?;
        sessions.push(first);
    }

    let initial_transcript = sessions
        .first()
        .map(|s| load_transcript(&engine, &s.id))
        .unwrap_or_default();

    let mut state = TuiState {
        sessions,
        selected_idx: 0,
        transcript: initial_transcript,
        streaming_line: String::new(),
        input: String::new(),
        permission_mode: cfg.permission_mode,
        busy: false,
        status_note: "100% Rust Nativo | F2: Modo | Ctrl+N: Nova Sessao | Esc/Ctrl+C: Sair".to_string(),
    };

    let mut rx = engine.subscribe();

    loop {
        loop {
            match rx.try_recv() {
                Ok(ev) => match ev {
                    ServerEvent::TextDelta { delta, .. } => {
                        state.streaming_line.push_str(&delta);
                    }
                    ServerEvent::ToolStarted { tool, .. } => {
                        state.transcript.push(format!("[Tool] executando {tool}..."));
                    }
                    ServerEvent::RunFinished { steps, .. } => {
                        state.busy = false;
                        state.streaming_line.clear();
                        if let Some(s) = state.sessions.get(state.selected_idx) {
                            state.transcript = load_transcript(&engine, &s.id);
                        }
                        state.status_note = format!("Concluido em {steps} passo(s)");
                    }
                    ServerEvent::RunError { error, .. } => {
                        state.busy = false;
                        state.streaming_line.clear();
                        state.transcript.push(format!("[Erro] {error}"));
                        state.status_note = "Erro durante execucao".to_string();
                    }
                    ServerEvent::SessionCreated { .. } | ServerEvent::SessionDeleted { .. } => {
                        if let Ok(updated) = engine.list_sessions() {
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
                PermissionMode::Autopilot => "AUTOPILOT",
                PermissionMode::Interactive => "INTERATIVO",
            };
            let header = Paragraph::new(Line::from(vec![
                Span::styled(" OnethyCode Rust ", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
                Span::raw(format!(" | Modo: {mode_label} | ")),
                Span::styled(&state.status_note, Style::default().fg(Color::DarkGray)),
            ]))
            .block(Block::default().borders(Borders::ALL).title("Engine Nativo Rust"));
            frame.render_widget(header, root[0]);

            let body = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(30), Constraint::Min(40)])
                .split(root[1]);

            let items: Vec<ListItem> = state
                .sessions
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let marker = if i == state.selected_idx { "> " } else { "  " };
                    let style = if i == state.selected_idx {
                        Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                    };
                    ListItem::new(format!("{marker}{}", s.title)).style(style)
                })
                .collect();
            let sidebar = List::new(items)
                .block(Block::default().borders(Borders::ALL).title("Sessoes"));
            frame.render_widget(sidebar, body[0]);

            let mut all_lines: Vec<Line> = state
                .transcript
                .iter()
                .map(|l| Line::from(l.as_str()))
                .collect();
            if !state.streaming_line.is_empty() {
                all_lines.push(Line::styled(
                    format!("[Onethy] {}", state.streaming_line),
                    Style::default().fg(Color::Green),
                ));
            }
            if all_lines.is_empty() {
                all_lines.push(Line::styled(
                    "Digite sua instrucao abaixo e pressione Enter.",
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
                "Mensagem (Enter para enviar)"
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
                    || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
                {
                    break;
                }
                if key.code == KeyCode::F(2) {
                    state.permission_mode = match state.permission_mode {
                        PermissionMode::Autopilot => PermissionMode::Interactive,
                        PermissionMode::Interactive => PermissionMode::Autopilot,
                    };
                    continue;
                }
                if key.code == KeyCode::Char('n') && key.modifiers.contains(KeyModifiers::CONTROL) {
                    let created = engine.create_session(CreateSessionRequest {
                        title: None,
                        directory: None,
                        provider_id: None,
                        model: None,
                        permission_mode: Some(state.permission_mode),
                        agent_id: None,
                        effort: None,
                    })?;
                    state.sessions = engine.list_sessions()?;
                    state.selected_idx = state.sessions.iter().position(|s| s.id == created.id).unwrap_or(0);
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
                        if let Some(session) = state.sessions.get(state.selected_idx).cloned() {
                            state.busy = true;
                            state.transcript.push(format!("[Voce] {text}"));
                            let eng = Arc::clone(&engine);
                            let mode = state.permission_mode;
                            tokio::spawn(async move {
                                let _ = eng
                                    .run_prompt(
                                        &session.id,
                                        PromptRequest {
                                            prompt: text,
                                            provider_id: None,
                                            model: None,
                                            permission_mode: Some(mode),
                                            agent_id: None,
                                            effort: None,
                                        },
                                        None,
                                    )
                                    .await;
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(())
}
