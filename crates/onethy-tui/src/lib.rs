pub mod client;
pub mod logo;
pub mod markdown;
pub mod render;
pub mod state;
pub mod theme;

use anyhow::Result;
use base64::Engine as _;
use client::TuiBackend;
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen, SetTitle,
};
use onethy_core::OnethyEngine;
use onethy_protocol::v2::{McpStatusV2, ModelRef, PublicSessionMessage};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use serde_json::json;
use state::{
    friendly_error, onboarding_hint, prompt_template, sort_pinned_first, AutoTier, ClickAction,
    Dialog, PromptMode, Route, SidebarMode, ToastKind, TuiState, PROMPT_TEMPLATES,
};
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast::error::TryRecvError;

pub async fn run_tui(engine: Arc<OnethyEngine>) -> Result<()> {
    run_tui_with_backend(TuiBackend::Local(engine)).await
}

pub async fn run_tui_with_backend(backend: TuiBackend) -> Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableMouseCapture,
        SetTitle("OnethyCode")
    )?;
    let crossterm_backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(crossterm_backend)?;

    let res = run_loop(&mut terminal, backend).await;

    let _ = disable_raw_mode();
    let _ = execute!(
        terminal.backend_mut(),
        DisableMouseCapture,
        LeaveAlternateScreen
    );
    let _ = terminal.show_cursor();

    res
}

fn cwd_string() -> String {
    std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".to_string())
}

async fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    backend: TuiBackend,
) -> Result<()> {
    let dir = cwd_string();
    let sessions = backend.list_sessions().await.unwrap_or_default();
    let default_model = backend.default_model().await;
    let version = backend.server_version().await;
    let git_branch = backend.vcs_branch(&dir).await;

    let mut state = TuiState::new(
        backend.connection_label(),
        version,
        dir.clone(),
        git_branch,
        sessions,
        default_model,
    );

    // AutoMode state comes from the persisted config (shared with Web UI).
    let (fusion_enabled, fusion_tier) = backend.automode().await;
    state.fusion_enabled = fusion_enabled;
    state.fusion_tier = fusion_tier;

    // Preload catalogs for Home badges, sidebar, and pickers
    state.agents = backend.list_agents().await;
    state.models = backend.list_models().await;
    state.providers = backend.list_providers().await;
    state.skills = backend.list_skills().await;
    state.commands = backend.list_commands().await;
    state.mcp_servers = backend.list_mcp().await;

    sort_pinned_first(&mut state.sessions, &state.pinned_sessions);
    if let Some(hint) = onboarding_hint(state.models.len(), state.providers.len(), state.sessions.len()) {
        state.notify(ToastKind::Info, hint);
    }

    let mut rx = backend.subscribe_events();
    let mut last_title = String::from("OnethyCode");

    loop {
        state.tick_timers();

        // Drain live SSE / local events
        loop {
            match rx.try_recv() {
                Ok(evt) => {
                    handle_sse_event(&mut state, &backend, evt).await;
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Closed) => break,
                Err(TryRecvError::Lagged(_)) => continue,
            }
        }

        // Update terminal title to match legacy branding
        let desired_title = match &state.route {
            Route::Home => "OnethyCode".to_string(),
            Route::Session(_) => {
                let t = state
                    .active_session()
                    .and_then(|s| s.title.as_deref())
                    .unwrap_or("Session");
                format!("OTC | {t}")
            }
        };
        if desired_title != last_title {
            let _ = execute!(terminal.backend_mut(), SetTitle(&desired_title));
            last_title = desired_title;
        }

        terminal.draw(|frame| render::draw_ui(frame, &mut state))?;

        if event::poll(Duration::from_millis(40))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if handle_key(&mut state, &backend, key).await? {
                        break;
                    }
                }
                Event::Mouse(mouse) => {
                    handle_mouse(&mut state, &backend, mouse).await?;
                }
                _ => {}
            }
        }
    }

    Ok(())
}

async fn handle_sse_event(
    state: &mut TuiState,
    backend: &TuiBackend,
    evt: onethy_protocol::v2::EventEnvelopeV2,
) {
    let active_id = state.active_session_id.clone();
    let evt_sid = evt.data.get("sessionID").and_then(|v| v.as_str());

    match evt.event_type.as_str() {
        "session.execution.started" => {
            if evt_sid == active_id.as_deref() {
                state.busy = true;
                state.busy_since = Some(Instant::now());
                state.streaming_text.clear();
                state.streaming_reasoning.clear();
                state.active_tool_note = None;
            }
        }
        "session.execution.succeeded"
        | "session.execution.completed"
        | "session.execution.failed"
        | "session.execution.interrupted" => {
            if evt_sid == active_id.as_deref() {
                if evt.event_type == "session.execution.failed" {
                    let msg = evt
                        .data
                        .get("error")
                        .and_then(|e| e.get("message"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("Execution failed");
                    state.notify(ToastKind::Error, friendly_error(msg));
                }
                // Long task finished: bell + duration so the user can
                // look away while the agent works.
                if evt.event_type != "session.execution.failed" {
                    if let Some(started) = state.busy_since.take() {
                        let secs = started.elapsed().as_secs();
                        if secs >= 30 {
                            print!("\x07");
                            let _ = io::Write::flush(&mut io::stdout());
                            state.notify(
                                ToastKind::Success,
                                format!("Tarefa concluída em {secs}s — /diff revisa, /undo desfaz"),
                            );
                        }
                    }
                } else {
                    state.busy_since = None;
                }
                state.busy = false;
                state.streaming_text.clear();
                state.streaming_reasoning.clear();
                state.active_tool_note = None;
                state.esc_interrupt_until = None;
                if let Some(ref sid) = active_id {
                    state.messages = backend.list_messages(sid).await.unwrap_or_default();
                    state.diff_files = backend.diff_files(sid).await;
                    state.diff_lines = backend.list_diffs(sid).await;
                    state.review_dismissed = false;
                }
                state.sessions = backend.list_sessions().await.unwrap_or_default();
            }
        }
        "session.step.started" => {
            if evt_sid == active_id.as_deref() {
                state.busy = true;
                if let Some(model_val) = evt.data.get("model") {
                    if let Ok(model) = serde_json::from_value::<ModelRef>(model_val.clone()) {
                        state.model = model;
                    }
                }
            }
        }
        "session.reasoning.started" => {
            if evt_sid == active_id.as_deref() {
                state.busy = true;
                if !state.streaming_reasoning.is_empty() {
                    state.streaming_reasoning.push('\n');
                }
            }
        }
        "session.reasoning.delta" => {
            if evt_sid == active_id.as_deref() {
                let delta = evt.data.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                state.streaming_reasoning.push_str(delta);
            }
        }
        "session.reasoning.ended" => {
            if evt_sid == active_id.as_deref() && state.streaming_reasoning.is_empty() {
                let text = evt.data.get("text").and_then(|v| v.as_str()).unwrap_or("");
                state.streaming_reasoning.push_str(text);
            }
        }
        "session.text.started" => {
            if evt_sid == active_id.as_deref() {
                state.busy = true;
                if !state.streaming_text.is_empty() {
                    state.streaming_text.push('\n');
                }
            }
        }
        "session.text.delta" => {
            if evt_sid == active_id.as_deref() {
                let delta = evt.data.get("delta").and_then(|v| v.as_str()).unwrap_or("");
                state.streaming_text.push_str(delta);
            }
        }
        "session.text.ended" => {
            if evt_sid == active_id.as_deref() && state.streaming_text.is_empty() {
                let text = evt.data.get("text").and_then(|v| v.as_str()).unwrap_or("");
                state.streaming_text.push_str(text);
            }
        }
        "session.delta" => {
            if evt_sid == active_id.as_deref() {
                let kind = evt.data.get("kind").and_then(|v| v.as_str()).unwrap_or("text");
                let text = evt.data.get("text").and_then(|v| v.as_str()).unwrap_or("");
                if kind == "reasoning" {
                    state.streaming_reasoning.push_str(text);
                } else {
                    state.streaming_text.push_str(text);
                }
            }
        }
        "session.tool.input.started" | "session.tool.called" | "session.tool.started" => {
            if evt_sid == active_id.as_deref() {
                let tool = evt
                    .data
                    .get("name")
                    .or_else(|| evt.data.get("tool"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool");
                state.active_tool_note = Some(format!("Running {tool}..."));
            }
        }
        "session.tool.success"
        | "session.tool.failed"
        | "session.tool.completed"
        | "session.tool.error" => {
            if evt_sid == active_id.as_deref() {
                state.active_tool_note = None;
            }
        }
        "permission.asked" | "permission.requested" => {
            if let Ok(req) =
                serde_json::from_value::<onethy_protocol::v2::PermissionRequestV2>(evt.data.clone())
            {
                state.pending_perm = Some(req);
                state.perm_selected_btn = 0;
            }
        }
        "permission.replied" => {
            let reply_id = evt
                .data
                .get("requestID")
                .or_else(|| evt.data.get("id"))
                .and_then(|v| v.as_str());
            if let (Some(reply_id), Some(ref pending)) = (reply_id, &state.pending_perm) {
                if pending.id == reply_id {
                    state.pending_perm = None;
                }
            }
        }
        "form.created" | "form.requested" => {
            let form = evt.data.get("form").cloned().unwrap_or(evt.data);
            state.pending_form = Some(form);
            state.form_selected_idx = 0;
        }
        "form.replied" | "form.cancelled" => {
            let form_id = evt.data.get("id").and_then(|v| v.as_str());
            if let (Some(form_id), Some(ref pending)) = (form_id, &state.pending_form) {
                if pending.get("id").and_then(|v| v.as_str()) == Some(form_id) {
                    state.pending_form = None;
                }
            }
        }
        "session.model.selected" => {
            if evt_sid == active_id.as_deref() {
                if let Some(model_val) = evt.data.get("model") {
                    if let Ok(model) = serde_json::from_value::<ModelRef>(model_val.clone()) {
                        state.model = model;
                    }
                }
            }
        }
        "session.agent.selected" => {
            if evt_sid == active_id.as_deref() {
                if let Some(agent) = evt.data.get("agent").and_then(|v| v.as_str()) {
                    state.agent_id = agent.to_string();
                }
            }
        }
        "model.updated" | "provider.updated" => {
            state.models = backend.list_models().await;
        }
        "mcp.updated" => {
            state.mcp_servers = backend.list_mcp().await;
        }
        "session.created" | "session.updated" | "session.deleted" | "session.renamed" => {
            state.sessions = backend.list_sessions().await.unwrap_or_default();
        }
        _ => {}
    }
}

async fn handle_mouse(
    state: &mut TuiState,
    backend: &TuiBackend,
    mouse: MouseEvent,
) -> Result<()> {
    match mouse.kind {
        MouseEventKind::ScrollUp => {
            if !matches!(state.dialog, Dialog::None) {
                state.dialog_scroll = state.dialog_scroll.saturating_sub(3);
            } else {
                state.transcript_scroll_from_bottom =
                    state.transcript_scroll_from_bottom.saturating_add(3);
            }
        }
        MouseEventKind::ScrollDown => {
            if !matches!(state.dialog, Dialog::None) {
                state.dialog_scroll = state.dialog_scroll.saturating_add(3);
            } else {
                state.transcript_scroll_from_bottom =
                    state.transcript_scroll_from_bottom.saturating_sub(3);
            }
        }
        MouseEventKind::Down(MouseButton::Left) => {
            let col = mouse.column;
            let row = mouse.row;
            let hit = state
                .hit_regions
                .iter()
                .rev()
                .find(|h| {
                    col >= h.rect.x
                        && col < h.rect.x + h.rect.width
                        && row >= h.rect.y
                        && row < h.rect.y + h.rect.height
                })
                .map(|h| h.action.clone());
            if let Some(action) = hit {
                match action {
                    ClickAction::OpenDialog(d) => {
                        open_and_refresh_dialog(state, backend, d).await;
                    }
                    ClickAction::CycleAgent => {
                        cycle_agent(state, backend).await;
                    }
                    ClickAction::ToggleSidebar => {
                        toggle_sidebar(state);
                    }
                    ClickAction::QuickCommand(cmd) => {
                        state.input = cmd;
                        state.cursor = state.input.chars().count();
                        state.autocomplete_open = false;
                    }
                    ClickAction::JumpLatest => {
                        state.transcript_scroll_from_bottom = 0;
                    }
                    ClickAction::ReviewKeep => {
                        state.review_dismissed = true;
                        state.notify(ToastKind::Success, "File changes kept");
                    }
                    ClickAction::ReviewUndo => {
                        undo_last_turn(state, backend).await;
                    }
                    ClickAction::ReviewToggleFiles => {
                        state.review_expanded = !state.review_expanded;
                    }
                    ClickAction::PermDecision(decision) => {
                        if let Some(perm) = state.pending_perm.take() {
                            backend
                                .reply_permission(&perm.session_id, &perm.id, decision)
                                .await;
                            state.notify(ToastKind::Info, format!("Permission: {decision}"));
                        }
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

async fn handle_key(
    state: &mut TuiState,
    backend: &TuiBackend,
    key: KeyEvent,
) -> Result<bool> {
    // 1. Active dialog owns input
    if !matches!(state.dialog, Dialog::None) {
        handle_dialog_key(state, backend, key).await?;
        return Ok(false);
    }

    // 2. Inline permission prompt owns keys while active
    if let Some(perm) = state.pending_perm.clone() {
        match key.code {
            KeyCode::Left | KeyCode::Char('h') => {
                state.perm_selected_btn = state.perm_selected_btn.saturating_sub(1);
                return Ok(false);
            }
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => {
                state.perm_selected_btn = (state.perm_selected_btn + 1) % 3;
                return Ok(false);
            }
            KeyCode::Enter => {
                let dec = match state.perm_selected_btn {
                    0 => "once",
                    1 => "always",
                    _ => "reject",
                };
                backend.reply_permission(&perm.session_id, &perm.id, dec).await;
                state.pending_perm = None;
                state.notify(ToastKind::Info, format!("Permission: {dec}"));
                return Ok(false);
            }
            KeyCode::Char('a') | KeyCode::Char('A') => {
                backend.reply_permission(&perm.session_id, &perm.id, "once").await;
                state.pending_perm = None;
                state.notify(ToastKind::Success, "Allowed once");
                return Ok(false);
            }
            KeyCode::Char('w') | KeyCode::Char('W') => {
                backend.reply_permission(&perm.session_id, &perm.id, "always").await;
                state.pending_perm = None;
                state.notify(ToastKind::Success, "Allowed always");
                return Ok(false);
            }
            KeyCode::Char('d') | KeyCode::Char('D') | KeyCode::Esc => {
                backend.reply_permission(&perm.session_id, &perm.id, "reject").await;
                state.pending_perm = None;
                state.notify(ToastKind::Warning, "Permission rejected");
                return Ok(false);
            }
            KeyCode::Char('n') | KeyCode::Char('N') => {
                backend.reply_permission(&perm.session_id, &perm.id, "never").await;
                state.pending_perm = None;
                state.notify(ToastKind::Warning, "Permission denied always for this tool");
                return Ok(false);
            }
            _ => return Ok(false),
        }
    }

    // 3. Inline form prompt owns keys while active
    if let Some(form) = state.pending_form.clone() {
        let opt_count = form["options"].as_array().map(|a| a.len()).unwrap_or(0);
        match key.code {
            KeyCode::Up if opt_count > 0 => {
                state.form_selected_idx = state.form_selected_idx.saturating_sub(1);
                return Ok(false);
            }
            KeyCode::Down if opt_count > 0 => {
                state.form_selected_idx = (state.form_selected_idx + 1).min(opt_count - 1);
                return Ok(false);
            }
            KeyCode::Char(c) if c.is_ascii_digit() => {
                let idx = (c as u8 - b'1') as usize;
                let answer = form["options"]
                    .as_array()
                    .and_then(|arr| arr.get(idx))
                    .cloned()
                    .unwrap_or_else(|| json!(c.to_string()));
                let sid = form["sessionID"]
                    .as_str()
                    .or(state.active_session_id.as_deref())
                    .unwrap_or_default()
                    .to_string();
                let fid = form["id"].as_str().unwrap_or_default().to_string();
                backend.reply_form(&sid, &fid, answer).await;
                state.pending_form = None;
                return Ok(false);
            }
            KeyCode::Enter => {
                let answer = form["options"]
                    .as_array()
                    .and_then(|arr| arr.get(state.form_selected_idx))
                    .cloned()
                    .unwrap_or_else(|| json!("ok"));
                let sid = form["sessionID"]
                    .as_str()
                    .or(state.active_session_id.as_deref())
                    .unwrap_or_default()
                    .to_string();
                let fid = form["id"].as_str().unwrap_or_default().to_string();
                backend.reply_form(&sid, &fid, answer).await;
                state.pending_form = None;
                return Ok(false);
            }
            KeyCode::Esc => {
                state.pending_form = None;
                return Ok(false);
            }
            _ => return Ok(false),
        }
    }

    // 4. Leader sequence (Ctrl+X <key>)
    if state.leader_until.is_some() {
        state.leader_until = None;
        if let KeyCode::Char(c) = key.code {
            match c.to_ascii_lowercase() {
                'n' => {
                    state.route = Route::Home;
                    state.active_session_id = None;
                    state.messages.clear();
                    state.shell_outputs.clear();
                }
                'l' => open_and_refresh_dialog(state, backend, Dialog::Sessions).await,
                'm' => open_and_refresh_dialog(state, backend, Dialog::Models).await,
                'a' => open_and_refresh_dialog(state, backend, Dialog::Agents).await,
                't' => open_and_refresh_dialog(state, backend, Dialog::Themes).await,
                'b' => toggle_sidebar(state),
                'c' => compact_current_session(state, backend).await,
                'u' => undo_last_turn(state, backend).await,
                'r' => redo_reverted_turn(state, backend).await,
                's' => open_and_refresh_dialog(state, backend, Dialog::Status).await,
                'd' => open_and_refresh_dialog(state, backend, Dialog::Diffs).await,
                _ => {}
            }
        }
        return Ok(false);
    }

    // 5. Global Ctrl shortcuts
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);

    if ctrl {
        match key.code {
            KeyCode::Char('q') => return Ok(true),
            KeyCode::Char('c') => {
                if state.input.is_empty() {
                    return Ok(true);
                }
                state.input.clear();
                state.cursor = 0;
                state.autocomplete_open = false;
                return Ok(false);
            }
            KeyCode::Char('x') => {
                state.leader_until = Some(Instant::now() + Duration::from_secs(2));
                return Ok(false);
            }
            KeyCode::Char('p') | KeyCode::Char('k') => {
                state.open_dialog(Dialog::CommandPalette);
                return Ok(false);
            }
            KeyCode::Char('o') => {
                open_and_refresh_dialog(state, backend, Dialog::Sessions).await;
                return Ok(false);
            }
            KeyCode::Char('m') => {
                open_and_refresh_dialog(state, backend, Dialog::Models).await;
                return Ok(false);
            }
            KeyCode::Char('a') if state.input.is_empty() => {
                open_and_refresh_dialog(state, backend, Dialog::Agents).await;
                return Ok(false);
            }
            KeyCode::Char('t') => {
                open_and_refresh_dialog(state, backend, Dialog::Themes).await;
                return Ok(false);
            }
            KeyCode::Char('b') => {
                toggle_sidebar(state);
                return Ok(false);
            }
            KeyCode::Char('l') => {
                open_and_refresh_dialog(state, backend, Dialog::Logs).await;
                return Ok(false);
            }
            KeyCode::Char('d') if state.input.is_empty() => {
                open_and_refresh_dialog(state, backend, Dialog::Diffs).await;
                return Ok(false);
            }
            KeyCode::Char('r') if matches!(state.route, Route::Session(_)) => {
                if let Some(sid) = state.active_session_id.clone() {
                    let current = state
                        .active_session()
                        .and_then(|s| s.title.clone())
                        .unwrap_or_default();
                    state.open_dialog(Dialog::RenameSession {
                        session_id: sid,
                        input: current,
                    });
                }
                return Ok(false);
            }
            KeyCode::Char('e') => {
                cycle_reasoning_effort(state, backend).await;
                return Ok(false);
            }
            KeyCode::Char('h') => {
                state.open_dialog(Dialog::Help);
                return Ok(false);
            }
            KeyCode::Char('u') => {
                state.input.clear();
                state.cursor = 0;
                state.autocomplete_open = false;
                return Ok(false);
            }
            _ => {}
        }
    }

    if alt {
        match key.code {
            KeyCode::Char('k') | KeyCode::Char('K') => {
                if !state.diff_files.is_empty() {
                    state.review_dismissed = true;
                    state.notify(ToastKind::Success, "File changes kept");
                }
                return Ok(false);
            }
            KeyCode::Char('u') | KeyCode::Char('U') => {
                undo_last_turn(state, backend).await;
                return Ok(false);
            }
            KeyCode::Char('d') | KeyCode::Char('D') => {
                if !state.diff_files.is_empty() {
                    state.review_expanded = !state.review_expanded;
                }
                return Ok(false);
            }
            _ => {}
        }
    }

    // 6. Autocomplete popup navigation
    if state.autocomplete_open {
        let items = state.autocomplete_items();
        if !items.is_empty() {
            match key.code {
                KeyCode::Up => {
                    state.autocomplete_idx = state.autocomplete_idx.saturating_sub(1);
                    return Ok(false);
                }
                KeyCode::Down => {
                    state.autocomplete_idx = (state.autocomplete_idx + 1).min(items.len() - 1);
                    return Ok(false);
                }
                KeyCode::Tab => {
                    if let Some(item) = items.get(state.autocomplete_idx) {
                        apply_autocomplete(state, &item.insert);
                    }
                    return Ok(false);
                }
                KeyCode::Esc => {
                    state.autocomplete_open = false;
                    return Ok(false);
                }
                KeyCode::Enter if state.input.starts_with('/') && items.len() == 1 => {
                    let chosen = items[0].label.clone();
                    state.input.clear();
                    state.cursor = 0;
                    state.autocomplete_open = false;
                    return execute_slash_command(state, backend, &chosen).await;
                }
                _ => {}
            }
        } else {
            state.autocomplete_open = false;
        }
    }

    // 7. Regular navigation & prompt editing
    match key.code {
        KeyCode::BackTab => {
            cycle_agent(state, backend).await;
        }
        KeyCode::PageUp => {
            state.transcript_scroll_from_bottom =
                state.transcript_scroll_from_bottom.saturating_add(10);
        }
        KeyCode::PageDown => {
            state.transcript_scroll_from_bottom =
                state.transcript_scroll_from_bottom.saturating_sub(10);
        }
        KeyCode::Esc => {
            if state.prompt_mode == PromptMode::Shell {
                state.prompt_mode = PromptMode::Normal;
                return Ok(false);
            }
            if state.busy {
                if state.esc_interrupt_until.is_some() {
                    if let Some(ref sid) = state.active_session_id {
                        backend.interrupt(sid).await;
                        state.notify(ToastKind::Warning, "Generation interrupted");
                    }
                    state.esc_interrupt_until = None;
                } else {
                    state.esc_interrupt_until = Some(Instant::now() + Duration::from_secs(5));
                }
            }
        }
        KeyCode::Char('!') if state.input.is_empty() && state.prompt_mode == PromptMode::Normal => {
            state.prompt_mode = PromptMode::Shell;
            state.placeholder_idx = state.placeholder_idx.wrapping_add(1);
        }
        KeyCode::Char('?') if state.input.is_empty() && state.prompt_mode == PromptMode::Normal => {
            state.open_dialog(Dialog::Help);
        }
        KeyCode::Backspace => {
            if state.input.is_empty() && state.prompt_mode == PromptMode::Shell {
                state.prompt_mode = PromptMode::Normal;
            } else {
                state.input.pop();
                state.cursor = state.input.chars().count();
                state.autocomplete_open = !state.autocomplete_items().is_empty();
                state.autocomplete_idx = 0;
            }
        }
        KeyCode::Up if state.input.is_empty() || state.history_idx.is_some() => {
            if !state.prompt_history.is_empty() {
                let next = match state.history_idx {
                    None => state.prompt_history.len() - 1,
                    Some(i) => i.saturating_sub(1),
                };
                state.history_idx = Some(next);
                state.input = state.prompt_history[next].clone();
                state.cursor = state.input.chars().count();
            }
        }
        KeyCode::Down if state.history_idx.is_some() => {
            if let Some(i) = state.history_idx {
                if i + 1 < state.prompt_history.len() {
                    state.history_idx = Some(i + 1);
                    state.input = state.prompt_history[i + 1].clone();
                } else {
                    state.history_idx = None;
                    state.input.clear();
                }
                state.cursor = state.input.chars().count();
            }
        }
        KeyCode::Enter => {
            let text = state.input.trim().to_string();
            if text.is_empty() {
                return Ok(false);
            }
            state.prompt_history.push(text.clone());
            state.history_idx = None;
            state.input.clear();
            state.cursor = 0;
            state.autocomplete_open = false;

            if state.prompt_mode == PromptMode::Shell {
                if let Err(e) = ensure_active_session(state, backend, Some(&text)).await {
                    state.input = text;
                    state.cursor = state.input.chars().count();
                    state.notify(ToastKind::Error, format!("{e}"));
                    return Ok(false);
                }
                let out = backend
                    .run_shell_command(&state.cwd, &text)
                    .await
                    .unwrap_or_else(|e| format!("Error: {e}"));
                state.shell_outputs.push((text, out));
                state.transcript_scroll_from_bottom = 0;
                return Ok(false);
            }

            if text == "exit" || text == "quit" || text == ":q" {
                return Ok(true);
            }

            if text.starts_with('/') {
                return execute_slash_command(state, backend, &text).await;
            }

            let sid = match ensure_active_session(state, backend, Some(&text)).await {
                Ok(id) => id,
                Err(e) => {
                    state.input = text;
                    state.cursor = state.input.chars().count();
                    state.notify(ToastKind::Error, format!("{e}"));
                    return Ok(false);
                }
            };
            let routed = state.route_for_prompt(&text);
            if routed != state.model {
                let _ = backend.switch_model(&sid, routed.clone()).await;
                state.model = routed;
            }
            state.busy = true;
            state.streaming_text.clear();
            state.streaming_reasoning.clear();
            state.transcript_scroll_from_bottom = 0;
            let files = if state.pending_files.is_empty() { None } else { Some(std::mem::take(&mut state.pending_files)) };
            if let Err(e) = backend.prompt(&sid, text, files).await {
                state.busy = false;
                state.notify(ToastKind::Error, friendly_error(&e.to_string()));
            } else {
                state.messages = backend.list_messages(&sid).await.unwrap_or_default();
            }
        }
        KeyCode::Char(c) => {
            state.input.push(c);
            state.cursor = state.input.chars().count();
            state.history_idx = None;
            let has_ac = !state.autocomplete_items().is_empty();
            state.autocomplete_open = has_ac;
            state.autocomplete_idx = 0;
        }
        _ => {}
    }

    Ok(false)
}

async fn handle_dialog_key(
    state: &mut TuiState,
    backend: &TuiBackend,
    key: KeyEvent,
) -> Result<()> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

    if matches!(state.dialog, Dialog::RenameSession { .. }) {
        match key.code {
            KeyCode::Esc => state.close_dialog(false),
            KeyCode::Backspace => {
                if let Dialog::RenameSession { ref mut input, .. } = state.dialog {
                    input.pop();
                }
            }
            KeyCode::Enter => {
                let (sid, new_title) = if let Dialog::RenameSession {
                    ref session_id,
                    ref input,
                } = state.dialog
                {
                    (session_id.clone(), input.trim().to_string())
                } else {
                    return Ok(());
                };
                if !new_title.is_empty() {
                    let _ = backend.rename_session(&sid, new_title.clone()).await;
                    state.sessions = backend.list_sessions().await.unwrap_or_default();
                    state.notify(ToastKind::Success, format!("Renamed to \"{new_title}\""));
                }
                state.close_dialog(false);
            }
            KeyCode::Char(c) => {
                if let Dialog::RenameSession { ref mut input, .. } = state.dialog {
                    input.push(c);
                }
            }
            _ => {}
        }
        return Ok(());
    }

    match key.code {
        KeyCode::Esc => {
            state.close_dialog(true);
            return Ok(());
        }
        KeyCode::PageUp => {
            state.dialog_scroll = state.dialog_scroll.saturating_sub(10);
            return Ok(());
        }
        KeyCode::PageDown => {
            state.dialog_scroll = state.dialog_scroll.saturating_add(10);
            return Ok(());
        }
        _ => {}
    }

    match state.dialog.clone() {
        Dialog::CommandPalette => {
            let items = state.filtered_palette();
            match key.code {
                KeyCode::Up => state.dialog_idx = state.dialog_idx.saturating_sub(1),
                KeyCode::Down if !items.is_empty() => {
                    state.dialog_idx = (state.dialog_idx + 1).min(items.len() - 1);
                }
                KeyCode::Backspace => {
                    state.dialog_search.pop();
                    state.dialog_idx = 0;
                }
                KeyCode::Enter => {
                    if let Some(item) = items.get(state.dialog_idx) {
                        let id = item.id;
                        state.close_dialog(false);
                        run_palette_command(state, backend, id).await?;
                    }
                }
                KeyCode::Char(c) if !ctrl => {
                    state.dialog_search.push(c);
                    state.dialog_idx = 0;
                }
                _ => {}
            }
        }
        Dialog::Sessions => {
            let needle = state.dialog_search.to_ascii_lowercase();
            let filtered: Vec<_> = state
                .sessions
                .iter()
                .filter(|s| {
                    let t = s.title.as_deref().unwrap_or("Session").to_ascii_lowercase();
                    needle.is_empty() || t.contains(&needle)
                })
                .cloned()
                .collect();
            match key.code {
                KeyCode::Up => {
                    state.dialog_idx = state.dialog_idx.saturating_sub(1);
                    state.delete_confirm_id = None;
                }
                KeyCode::Down if !filtered.is_empty() => {
                    state.dialog_idx = (state.dialog_idx + 1).min(filtered.len() - 1);
                    state.delete_confirm_id = None;
                }
                KeyCode::Char('n') if ctrl => {
                    state.close_dialog(false);
                    state.route = Route::Home;
                    state.active_session_id = None;
                    state.messages.clear();
                    state.shell_outputs.clear();
                }
                KeyCode::Char('r') if ctrl => {
                    if let Some(s) = filtered.get(state.dialog_idx) {
                        state.open_dialog(Dialog::RenameSession {
                            session_id: s.id.clone(),
                            input: s.title.clone().unwrap_or_default(),
                        });
                    }
                }
                KeyCode::Char('d') if ctrl => {
                    if let Some(s) = filtered.get(state.dialog_idx) {
                        if state.delete_confirm_id.as_deref() == Some(s.id.as_str()) {
                            let _ = backend.delete_session(&s.id).await;
                            state.sessions = backend.list_sessions().await.unwrap_or_default();
                            if state.active_session_id.as_deref() == Some(s.id.as_str()) {
                                state.active_session_id = None;
                                state.route = Route::Home;
                                state.messages.clear();
                            }
                            state.delete_confirm_id = None;
                            state.dialog_idx = state
                                .dialog_idx
                                .min(state.sessions.len().saturating_sub(1));
                            state.notify(ToastKind::Info, "Session deleted");
                        } else {
                            state.delete_confirm_id = Some(s.id.clone());
                            state.notify(ToastKind::Warning, "Press Ctrl+D again to confirm delete");
                        }
                    }
                }
                KeyCode::Backspace => {
                    state.dialog_search.pop();
                    state.dialog_idx = 0;
                }
                KeyCode::Enter => {
                    if let Some(s) = filtered.get(state.dialog_idx) {
                        let sid = s.id.clone();
                        state.close_dialog(false);
                        open_session(state, backend, &sid).await;
                    }
                }
                KeyCode::Char(c) if !ctrl => {
                    state.dialog_search.push(c);
                    state.dialog_idx = 0;
                }
                _ => {}
            }
        }
        Dialog::Agents => {
            let needle = state.dialog_search.to_ascii_lowercase();
            let filtered: Vec<_> = state
                .agents
                .iter()
                .filter(|a| {
                    needle.is_empty()
                        || a.id.to_ascii_lowercase().contains(&needle)
                        || a.name.to_ascii_lowercase().contains(&needle)
                })
                .cloned()
                .collect();
            match key.code {
                KeyCode::Up => {
                    state.dialog_idx = state.dialog_idx.saturating_sub(1);
                    if state.dialog_idx < state.dialog_scroll {
                        state.dialog_scroll = state.dialog_idx;
                    }
                }
                KeyCode::Down if !filtered.is_empty() => {
                    state.dialog_idx = (state.dialog_idx + 1).min(filtered.len() - 1);
                    if state.dialog_idx >= state.dialog_scroll + 14 {
                        state.dialog_scroll = state.dialog_idx.saturating_sub(13);
                    }
                }
                KeyCode::Backspace => {
                    state.dialog_search.pop();
                    state.dialog_idx = 0;
                    state.dialog_scroll = 0;
                }
                KeyCode::Enter => {
                    if let Some(a) = filtered.get(state.dialog_idx) {
                        state.agent_id = a.id.clone();
                        if let Some(ref sid) = state.active_session_id {
                            let _ = backend.switch_agent(sid, a.id.clone()).await;
                        }
                        state.notify(ToastKind::Success, format!("Agent: {}", a.name));
                        state.close_dialog(false);
                    }
                }
                KeyCode::Char(c) if !ctrl => {
                    state.dialog_search.push(c);
                    state.dialog_idx = 0;
                    state.dialog_scroll = 0;
                }
                _ => {}
            }
        }
        Dialog::Models => {
            let needle = state.dialog_search.to_ascii_lowercase();
            let filtered: Vec<_> = state
                .models
                .iter()
                .filter(|m| {
                    needle.is_empty()
                        || m.id.to_ascii_lowercase().contains(&needle)
                        || m.provider_id.to_ascii_lowercase().contains(&needle)
                        || m.name.to_ascii_lowercase().contains(&needle)
                })
                .cloned()
                .collect();
            match key.code {
                KeyCode::Up => {
                    state.dialog_idx = state.dialog_idx.saturating_sub(1);
                    if state.dialog_idx < state.dialog_scroll {
                        state.dialog_scroll = state.dialog_idx;
                    }
                }
                KeyCode::Down if !filtered.is_empty() => {
                    state.dialog_idx = (state.dialog_idx + 1).min(filtered.len() - 1);
                    if state.dialog_idx >= state.dialog_scroll + 14 {
                        state.dialog_scroll = state.dialog_idx.saturating_sub(13);
                    }
                }
                KeyCode::Backspace => {
                    state.dialog_search.pop();
                    state.dialog_idx = 0;
                    state.dialog_scroll = 0;
                }
                KeyCode::Enter => {
                    if let Some(m) = filtered.get(state.dialog_idx) {
                        let mref = ModelRef {
                            id: m.id.clone(),
                            provider_id: m.provider_id.clone(),
                            variant: None,
                        };
                        if let Some(ref sid) = state.active_session_id {
                            let _ = backend.switch_model(sid, mref.clone()).await;
                        }
                        state.model = mref;
                        state.notify(
                            ToastKind::Success,
                            format!("Model: {}/{}", m.provider_id, m.id),
                        );
                        state.close_dialog(false);
                    }
                }
                KeyCode::Char(c) if !ctrl => {
                    state.dialog_search.push(c);
                    state.dialog_idx = 0;
                    state.dialog_scroll = 0;
                }
                _ => {}
            }
        }
        Dialog::Themes => {
            let themes = theme::all_themes();
            match key.code {
                KeyCode::Up => {
                    state.dialog_idx = state.dialog_idx.saturating_sub(1);
                    state.theme = themes[state.dialog_idx];
                }
                KeyCode::Down => {
                    state.dialog_idx = (state.dialog_idx + 1).min(themes.len() - 1);
                    state.theme = themes[state.dialog_idx];
                }
                KeyCode::Enter => {
                    let chosen = themes[state.dialog_idx];
                    state.theme = chosen;
                    state.close_dialog(false);
                    state.notify(ToastKind::Success, format!("Theme: {}", chosen.name));
                }
                _ => {}
            }
        }
        Dialog::Mcp => match key.code {
            KeyCode::Up => state.dialog_idx = state.dialog_idx.saturating_sub(1),
            KeyCode::Down if !state.mcp_servers.is_empty() => {
                state.dialog_idx = (state.dialog_idx + 1).min(state.mcp_servers.len() - 1);
            }
            KeyCode::Char(' ') => {
                if let Some(m) = state.mcp_servers.get(state.dialog_idx).cloned() {
                    let is_conn = matches!(m.status, McpStatusV2::Connected);
                    let _ = backend.toggle_mcp(&m.name, !is_conn).await;
                    state.mcp_servers = backend.list_mcp().await;
                    state.notify(
                        ToastKind::Info,
                        format!(
                            "MCP {}: {}",
                            m.name,
                            if is_conn { "disconnected" } else { "connected" }
                        ),
                    );
                }
            }
            _ => {}
        },
        Dialog::Customizations { tab } => match key.code {
            KeyCode::Tab | KeyCode::Right => {
                state.dialog = Dialog::Customizations { tab: (tab + 1) % 5 };
                state.dialog_scroll = 0;
            }
            KeyCode::BackTab | KeyCode::Left => {
                state.dialog = Dialog::Customizations { tab: (tab + 4) % 5 };
                state.dialog_scroll = 0;
            }
            KeyCode::Up => state.dialog_scroll = state.dialog_scroll.saturating_sub(1),
            KeyCode::Down => state.dialog_scroll = state.dialog_scroll.saturating_add(1),
            _ => {}
        },
        Dialog::Diffs => match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                state.dialog_scroll = state.dialog_scroll.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                state.dialog_scroll = state.dialog_scroll.saturating_add(1);
            }
            _ => {}
        },
        Dialog::Logs => match key.code {
            KeyCode::Char('r') | KeyCode::Char('R') => {
                state.log_lines = backend.read_logs(200).await;
                state.dialog_scroll = state.log_lines.len().saturating_sub(18);
            }
            KeyCode::Up => state.dialog_scroll = state.dialog_scroll.saturating_sub(2),
            KeyCode::Down => state.dialog_scroll = state.dialog_scroll.saturating_add(2),
            _ => {}
        },
        Dialog::Memory => match key.code {
            KeyCode::Up => state.dialog_idx = state.dialog_idx.saturating_sub(1),
            KeyCode::Down if !state.memory_items.is_empty() => {
                state.dialog_idx = (state.dialog_idx + 1).min(state.memory_items.len() - 1);
            }
            _ => {}
        },
        Dialog::Status | Dialog::Help | Dialog::RenameSession { .. } | Dialog::None => {}
    }

    Ok(())
}

async fn execute_slash_command(
    state: &mut TuiState,
    backend: &TuiBackend,
    raw: &str,
) -> Result<bool> {
    let mut parts = raw.splitn(2, ' ');
    let cmd = parts.next().unwrap_or("").trim().to_ascii_lowercase();
    let arg = parts.next().unwrap_or("").trim();

    match cmd.as_str() {
        "/exit" | "/quit" | "/q" => return Ok(true),
        "/new" | "/home" | "/clear" => {
            state.route = Route::Home;
            state.active_session_id = None;
            state.messages.clear();
            state.shell_outputs.clear();
            state.notify(ToastKind::Info, "New session ready");
        }
        "/sessions" | "/resume" | "/continue" => {
            open_and_refresh_dialog(state, backend, Dialog::Sessions).await;
        }
        "/models" => open_and_refresh_dialog(state, backend, Dialog::Models).await,
        "/agents" | "/agent" => open_and_refresh_dialog(state, backend, Dialog::Agents).await,
        "/themes" | "/theme" => {
            if !arg.is_empty() {
                state.theme = theme::theme_by_name(arg);
                state.notify(ToastKind::Success, format!("Theme: {}", state.theme.name));
            } else {
                open_and_refresh_dialog(state, backend, Dialog::Themes).await;
            }
        }
        "/mcps" | "/mcp" => open_and_refresh_dialog(state, backend, Dialog::Mcp).await,
        "/skills" => open_and_refresh_dialog(state, backend, Dialog::Customizations { tab: 1 }).await,
        "/mods" => open_and_refresh_dialog(state, backend, Dialog::Customizations { tab: 2 }).await,
        "/hooks" => open_and_refresh_dialog(state, backend, Dialog::Customizations { tab: 3 }).await,
        "/commands" => open_and_refresh_dialog(state, backend, Dialog::Customizations { tab: 4 }).await,
        "/customizations" => open_and_refresh_dialog(state, backend, Dialog::Customizations { tab: 0 }).await,
        "/diff" => open_and_refresh_dialog(state, backend, Dialog::Diffs).await,
        "/regenerate" | "/regen" => {
            if let Some(sid) = state.active_session_id.clone() {
                let msgs = backend.list_messages(&sid).await.unwrap_or_default();
                let last_user = msgs.iter().rev().find(|m| matches!(m, PublicSessionMessage::User { .. }));
                if let Some(PublicSessionMessage::User { id, text, .. }) = last_user {
                    let mid = id.clone();
                    let txt = text.clone();
                    let _ = backend.stage_revert(&sid, &mid).await;
                    let _ = backend.commit_revert(&sid).await;
                    state.messages = backend.list_messages(&sid).await.unwrap_or_default();
                    state.busy = true;
                    state.streaming_text.clear();
                    if let Err(e) = backend.prompt(&sid, txt, None).await {
                        state.busy = false;
                        state.notify(ToastKind::Error, format!("Regenerate failed: {e}"));
                    } else {
                        state.messages = backend.list_messages(&sid).await.unwrap_or_default();
                    }
                    state.notify(ToastKind::Success, "Regenerated");
                } else {
                    state.notify(ToastKind::Error, "No user message to regenerate");
                }
            }
        }
        "/edit" => {
            if arg.is_empty() {
                state.notify(ToastKind::Error, "Usage: /edit <new message>");
            } else if let Some(sid) = state.active_session_id.clone() {
                let msgs = backend.list_messages(&sid).await.unwrap_or_default();
                let last_user = msgs.iter().rev().find(|m| matches!(m, PublicSessionMessage::User { .. }));
                if let Some(PublicSessionMessage::User { id, .. }) = last_user {
                    let mid = id.clone();
                    let _ = backend.stage_revert(&sid, &mid).await;
                    let _ = backend.commit_revert(&sid).await;
                    state.messages = backend.list_messages(&sid).await.unwrap_or_default();
                    state.busy = true;
                    state.streaming_text.clear();
                    if let Err(e) = backend.prompt(&sid, arg.to_string(), None).await {
                        state.busy = false;
                        state.notify(ToastKind::Error, format!("Edit failed: {e}"));
                    } else {
                        state.messages = backend.list_messages(&sid).await.unwrap_or_default();
                    }
                } else {
                    state.notify(ToastKind::Error, "No user message to edit");
                }
            }
        }
        "/voice" => {
            state.notify(ToastKind::Info, "Voice: use the Desktop app or /api/experimental/voice/session");
        }
        "/attach" => {
            if arg.is_empty() {
                state.notify(ToastKind::Error, "Usage: /attach <path>");
            } else {
                let path = std::path::Path::new(arg);
                match std::fs::read(path) {
                    Ok(bytes) => {
                        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file").to_string();
                        let mime = match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
                            "png" | "jpg" | "jpeg" | "gif" | "webp" => "image/*",
                            "rs" | "ts" | "js" | "py" | "md" | "txt" | "json" | "toml" | "yaml" | "yml" => "text/*",
                            _ => "application/octet-stream",
                        };
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                        state.pending_files.push(serde_json::json!({
                            "name": name,
                            "mime": mime,
                            "data": b64,
                        }));
                        state.notify(ToastKind::Success, format!("Attached: {name} ({} files pending)", state.pending_files.len()));
                    }
                    Err(e) => state.notify(ToastKind::Error, format!("Attach failed: {e}")),
                }
            }
        }
        "/attachments" | "/files" => {
            if state.pending_files.is_empty() {
                state.notify(ToastKind::Info, "No pending attachments");
            } else {
                state.pending_files.clear();
                state.notify(ToastKind::Success, "Cleared pending attachments");
            }
        }
        "/logs" | "/log" => open_and_refresh_dialog(state, backend, Dialog::Logs).await,
        "/status" => open_and_refresh_dialog(state, backend, Dialog::Status).await,
        "/memory" => open_and_refresh_dialog(state, backend, Dialog::Memory).await,
        "/compact" => compact_current_session(state, backend).await,
        "/undo" => undo_last_turn(state, backend).await,
        "/redo" => redo_reverted_turn(state, backend).await,
        "/keep" => {
            state.review_dismissed = true;
            state.notify(ToastKind::Success, "File changes kept");
        }
        "/fork" => {
            if let Some(sid) = state.active_session_id.clone() {
                match backend.fork_session(&sid).await {
                    Ok(forked) => {
                        state.sessions = backend.list_sessions().await.unwrap_or_default();
                        open_session(state, backend, &forked.id).await;
                        state.notify(ToastKind::Success, "Session forked");
                    }
                    Err(e) => state.notify(ToastKind::Error, format!("Fork failed: {e}")),
                }
            }
        }
        "/rename" => {
            if let Some(sid) = state.active_session_id.clone() {
                if arg.is_empty() {
                    state.open_dialog(Dialog::RenameSession {
                        session_id: sid,
                        input: state
                            .active_session()
                            .and_then(|s| s.title.clone())
                            .unwrap_or_default(),
                    });
                } else {
                    let _ = backend.rename_session(&sid, arg.to_string()).await;
                    state.sessions = backend.list_sessions().await.unwrap_or_default();
                    state.notify(ToastKind::Success, format!("Renamed to \"{arg}\""));
                }
            }
        }
        "/thinking" => {
            state.show_thinking = !state.show_thinking;
            state.notify(
                ToastKind::Info,
                format!("Thinking blocks: {}", if state.show_thinking { "shown" } else { "hidden" }),
            );
        }
        "/effort" | "/variant" => {
            let val = arg.trim().to_ascii_lowercase();
            if val.is_empty() && cmd == "/variant" {
                cycle_reasoning_effort(state, backend).await;
            } else {
                match val.as_str() {
                    "" | "default" | "auto" => {
                        state.manual_effort = None;
                        state.model.variant = None;
                        if let Some(ref sid) = state.active_session_id {
                            let _ = backend.switch_model(sid, state.model.clone()).await;
                        }
                        state.notify(ToastKind::Info, "Reasoning effort: auto/default");
                    }
                    "none" | "low" | "medium" | "high" | "xhigh" | "max" => {
                        state.manual_effort = Some(val.clone());
                        state.model.variant = Some(val.clone());
                        if let Some(ref sid) = state.active_session_id {
                            let _ = backend.switch_model(sid, state.model.clone()).await;
                        }
                        state.notify(ToastKind::Success, format!("Reasoning effort: {val}"));
                    }
                    _ => {
                        state.notify(
                            ToastKind::Warning,
                            "Usage: /effort default|none|low|medium|high|xhigh|max",
                        );
                    }
                }
            }
        }
        "/goal" => {
            if arg.is_empty() {
                state.notify(ToastKind::Warning, "Usage: /goal <objetivo detalhado>");
            } else {
                let sid = match ensure_active_session(state, backend, Some(arg)).await {
                    Ok(id) => id,
                    Err(e) => {
                        state.notify(ToastKind::Error, format!("{e}"));
                        return Ok(false);
                    }
                };
                match backend.start_goal(&sid, &state.cwd, arg).await {
                    Ok(gid) => state.notify(ToastKind::Success, format!("Goal iniciado: {gid}")),
                    Err(e) => state.notify(ToastKind::Error, format!("Goal erro: {e}")),
                }
            }
        }
        "/export" => {
            let Some(ref sid) = state.active_session_id else {
                state.notify(ToastKind::Warning, "Abra uma sessão para exportar");
                return Ok(false);
            };
            match backend.export_session_markdown(sid).await {
                Ok(md) => {
                    let filename = format!("{sid}.md");
                    let dest = std::path::Path::new(&state.cwd).join(&filename);
                    match std::fs::write(&dest, md) {
                        Ok(()) => state.notify(
                            ToastKind::Success,
                            format!("Exportado para {}", dest.display()),
                        ),
                        Err(e) => state.notify(ToastKind::Error, format!("Falha ao salvar: {e}")),
                    }
                }
                Err(e) => state.notify(ToastKind::Error, format!("Export falhou: {e}")),
            }
        }
        "/share" => {
            let Some(ref sid) = state.active_session_id else {
                state.notify(ToastKind::Warning, "Abra uma sessão para compartilhar");
                return Ok(false);
            };
            match backend.share_session(sid).await {
                Ok(url) => state.notify(ToastKind::Success, format!("Link compartilhado: {url}")),
                Err(e) => state.notify(ToastKind::Error, format!("Share falhou: {e}")),
            }
        }
        "/lsp" => match backend.lsp_status().await {
            Ok(summary) => state.notify(ToastKind::Info, summary),
            Err(e) => state.notify(ToastKind::Error, format!("LSP erro: {e}")),
        },
        "/search" => {
            if arg.is_empty() {
                state.notify(ToastKind::Warning, "Usage: /search <consulta semântica>");
            } else {
                match backend.semantic_search(&state.cwd, arg).await {
                    Ok(out) => {
                        state
                            .shell_outputs
                            .push((format!("/search {arg}"), out));
                        state.transcript_scroll_from_bottom = 0;
                    }
                    Err(e) => state.notify(ToastKind::Error, format!("Busca falhou: {e}")),
                }
            }
        }
        "/auto" | "/fusion" => {
            let msg = match arg.trim().to_ascii_lowercase().as_str() {
                "off" | "false" | "disable" | "desativar" => {
                    state.fusion_enabled = false;
                    "AutoMode (Omni Fusion): OFF (Manual)".to_string()
                }
                "on" | "true" | "enable" | "ativar" => {
                    state.fusion_enabled = true;
                    format!("AutoMode (Omni Fusion): ON ({})", state.fusion_tier.label())
                }
                _ => {
                    if !state.fusion_enabled {
                        state.fusion_enabled = true;
                        state.fusion_tier = AutoTier::Auto;
                        "AutoMode (Omni Fusion): ON (Auto)".to_string()
                    } else if state.fusion_tier == AutoTier::Intelligence {
                        state.fusion_enabled = false;
                        state.fusion_tier = AutoTier::Auto;
                        "AutoMode (Omni Fusion): OFF (Manual)".to_string()
                    } else {
                        state.fusion_tier = state.fusion_tier.next();
                        format!("AutoMode (Omni Fusion): {}", state.fusion_tier.label())
                    }
                }
            };
            // Persist to the shared config so the engine (and every other
            // client) routes the same way; local toggle stands either way.
            match backend
                .set_automode(state.fusion_enabled, state.fusion_tier)
                .await
            {
                Ok(()) => state.notify(ToastKind::Info, msg),
                Err(e) => state.notify(
                    ToastKind::Error,
                    format!("{msg} — falha ao persistir na config: {e}"),
                ),
            }
        }
        "/autopilot" => {
            state.autopilot = true;
            let mode = "autopilot";
            match backend.set_permission_mode(mode).await {
                Ok(()) => state.notify(
                    ToastKind::Success,
                    "Autopilot ON (auto-approve tools & commands)",
                ),
                Err(e) => state.notify(ToastKind::Error, format!("Failed to sync mode: {e}")),
            }
        }
        "/interactive" | "/ask" => {
            state.autopilot = false;
            match backend.set_permission_mode("interactive").await {
                Ok(()) => state.notify(
                    ToastKind::Info,
                    "Interactive ON (ask before protected actions)",
                ),
                Err(e) => state.notify(ToastKind::Error, format!("Failed to sync mode: {e}")),
            }
        }
        "/omni" | "/plan" | "/reviewer" | "/architect" | "/coder" | "/librarian" => {
            let id = cmd.trim_start_matches('/').to_string();
            state.agent_id = id.clone();
            if let Some(ref sid) = state.active_session_id {
                let _ = backend.switch_agent(sid, id.clone()).await;
            }
            state.notify(ToastKind::Success, format!("Agent: {}", TuiState::titlecase(&id)));
        }
        "/delete" => {
            if let Some(sid) = state.active_session_id.clone() {
                let _ = backend.delete_session(&sid).await;
                state.sessions = backend.list_sessions().await.unwrap_or_default();
                state.active_session_id = None;
                state.route = Route::Home;
                state.messages.clear();
                state.notify(ToastKind::Info, "Session deleted");
            }
        }
        "/templates" | "/template" => {
            if arg.trim().is_empty() {
                let names: Vec<&str> = PROMPT_TEMPLATES.iter().map(|(k, _)| *k).collect();
                state.notify(
                    ToastKind::Info,
                    format!("Templates: /templates {}", names.join(" | ")),
                );
            } else if let Some(text) = prompt_template(arg) {
                state.input = text.to_string();
                state.cursor = state.input.chars().count();
                state.notify(ToastKind::Info, "Template inserido — preencha <...> e Enter");
            } else {
                state.notify(ToastKind::Warning, format!("Template desconhecido: {arg} (tente /templates)"));
            }
        }
        "/pin" => {
            let Some(sid) = state.active_session_id.clone() else {
                state.notify(ToastKind::Warning, "Abra uma sessão para fixar (/sessions)");
                return Ok(false);
            };
            if state.toggle_pin(&sid) {
                state.notify(ToastKind::Success, "📌 Sessão fixada — aparece primeiro em /sessions");
            } else {
                state.notify(ToastKind::Info, "Sessão desfixada");
            }
        }
        "/tips" => {
            state.notify(
                ToastKind::Info,
                "Dicas: /templates prompts prontos · /auto economiza · /find busca em sessões · /pin fixa sessão · ? atalhos · /export salva Markdown",
            );
        }
        "/find" => {
            if arg.trim().is_empty() {
                state.notify(ToastKind::Warning, "Uso: /find <texto> — busca em todas as sessões");
            } else {
                let needle = arg.trim().to_ascii_lowercase();
                let sessions = backend.list_sessions().await.unwrap_or_default();
                let mut hits: Vec<String> = Vec::new();
                for sess in sessions.iter().take(30) {
                    let title = sess.title.as_deref().unwrap_or("New Session");
                    if title.to_ascii_lowercase().contains(&needle) {
                        hits.push(format!("📌 título: {title} ({})", sess.id));
                    }
                    if let Ok(msgs) = backend.list_messages(&sess.id).await {
                        for m in &msgs {
                            if let PublicSessionMessage::User { text, .. } = m {
                                if text.to_ascii_lowercase().contains(&needle) {
                                    let snippet: String = text.chars().take(90).collect();
                                    hits.push(format!("{title}: {snippet}"));
                                }
                            }
                        }
                    }
                    if hits.len() >= 20 {
                        break;
                    }
                }
                let out = if hits.is_empty() {
                    format!("Nenhuma sessão contém '{arg}'.")
                } else {
                    format!("{} resultado(s) para '{arg}':\n{}", hits.len(), hits.join("\n"))
                };
                state.shell_outputs.push((format!("/find {arg}"), out));
                state.transcript_scroll_from_bottom = 0;
                state.notify(ToastKind::Info, "Busca concluída — resultado no transcript");
            }
        }
        "/help" => state.open_dialog(Dialog::Help),
        _ => {
            // Forward unrecognized slash commands (like /ulw, /arena, /ralph) as prompts
            let sid = match ensure_active_session(state, backend, Some(raw)).await {
                Ok(id) => id,
                Err(e) => {
                    state.notify(ToastKind::Error, format!("{e}"));
                    return Ok(false);
                }
            };
            let routed = state.route_for_prompt(raw);
            if routed != state.model {
                let _ = backend.switch_model(&sid, routed.clone()).await;
                state.model = routed;
            }
            state.busy = true;
            if let Err(e) = backend.prompt(&sid, raw.to_string(), None).await {
                state.busy = false;
                state.notify(ToastKind::Error, friendly_error(&e.to_string()));
            }
        }
    }
    Ok(false)
}

async fn run_palette_command(
    state: &mut TuiState,
    backend: &TuiBackend,
    id: &str,
) -> Result<()> {
    match id {
        "new" => {
            state.route = Route::Home;
            state.active_session_id = None;
            state.messages.clear();
            state.shell_outputs.clear();
        }
        "sessions" => open_and_refresh_dialog(state, backend, Dialog::Sessions).await,
        "rename" => {
            if let Some(sid) = state.active_session_id.clone() {
                state.open_dialog(Dialog::RenameSession {
                    session_id: sid,
                    input: state
                        .active_session()
                        .and_then(|s| s.title.clone())
                        .unwrap_or_default(),
                });
            }
        }
        "fork" => {
            let _ = execute_slash_command(state, backend, "/fork").await;
        }
        "compact" => compact_current_session(state, backend).await,
        "undo" => undo_last_turn(state, backend).await,
        "redo" => redo_reverted_turn(state, backend).await,
        "delete" => {
            let _ = execute_slash_command(state, backend, "/delete").await;
        }
        "agent" => open_and_refresh_dialog(state, backend, Dialog::Agents).await,
        "agent_cycle" => cycle_agent(state, backend).await,
        "model" => open_and_refresh_dialog(state, backend, Dialog::Models).await,
        "effort_cycle" => cycle_reasoning_effort(state, backend).await,
        "export" => {
            let _ = execute_slash_command(state, backend, "/export").await;
        }
        "share" => {
            let _ = execute_slash_command(state, backend, "/share").await;
        }
        "lsp" => {
            let _ = execute_slash_command(state, backend, "/lsp").await;
        }
        "fusion" => {
            let _ = execute_slash_command(state, backend, "/auto").await;
        }
        "autopilot" => {
            let _ = execute_slash_command(state, backend, "/autopilot").await;
        }
        "diff" => open_and_refresh_dialog(state, backend, Dialog::Diffs).await,
        "mcp" => open_and_refresh_dialog(state, backend, Dialog::Mcp).await,
        "customizations" => {
            open_and_refresh_dialog(state, backend, Dialog::Customizations { tab: 0 }).await;
        }
        "memory" => open_and_refresh_dialog(state, backend, Dialog::Memory).await,
        "logs" => open_and_refresh_dialog(state, backend, Dialog::Logs).await,
        "status" => open_and_refresh_dialog(state, backend, Dialog::Status).await,
        "sidebar" => toggle_sidebar(state),
        "thinking" => {
            let _ = execute_slash_command(state, backend, "/thinking").await;
        }
        "theme" => open_and_refresh_dialog(state, backend, Dialog::Themes).await,
        "help" => state.open_dialog(Dialog::Help),
        _ => {}
    }
    Ok(())
}

async fn open_and_refresh_dialog(state: &mut TuiState, backend: &TuiBackend, dialog: Dialog) {
    match &dialog {
        Dialog::Sessions => state.sessions = backend.list_sessions().await.unwrap_or_default(),
        Dialog::Agents if state.agents.is_empty() => state.agents = backend.list_agents().await,
        Dialog::Models if state.models.is_empty() => state.models = backend.list_models().await,
        Dialog::Mcp => state.mcp_servers = backend.list_mcp().await,
        Dialog::Customizations { .. } => {
            state.skills = backend.list_skills().await;
            state.commands = backend.list_commands().await;
        }
        Dialog::Diffs => {
            if let Some(ref sid) = state.active_session_id {
                state.diff_files = backend.diff_files(sid).await;
                state.diff_lines = backend.list_diffs(sid).await;
            }
        }
        Dialog::Logs => {
            state.log_lines = backend.read_logs(200).await;
        }
        Dialog::Memory => {
            state.memory_items = backend.list_memory().await;
        }
        _ => {}
    }
    state.open_dialog(dialog);
    if matches!(state.dialog, Dialog::Logs) {
        state.dialog_scroll = state.log_lines.len().saturating_sub(18);
    }
}

async fn ensure_active_session(
    state: &mut TuiState,
    backend: &TuiBackend,
    title_hint: Option<&str>,
) -> Result<String> {
    if let Some(ref sid) = state.active_session_id {
        return Ok(sid.clone());
    }
    let title = title_hint.map(|t| {
        let trimmed: String = t.chars().take(48).collect();
        trimmed
    });
    let created = backend.create_session(&state.cwd, title).await?;
    let id = created.id.clone();
    state.sessions.insert(0, created);
    state.active_session_id = Some(id.clone());
    state.route = Route::Session(id.clone());
    Ok(id)
}

async fn open_session(state: &mut TuiState, backend: &TuiBackend, session_id: &str) {
    state.active_session_id = Some(session_id.to_string());
    state.route = Route::Session(session_id.to_string());
    state.messages = backend.list_messages(session_id).await.unwrap_or_default();
    state.diff_files = backend.diff_files(session_id).await;
    state.diff_lines = backend.list_diffs(session_id).await;
    state.transcript_scroll_from_bottom = 0;
    state.streaming_text.clear();
    state.streaming_reasoning.clear();
}

async fn cycle_reasoning_effort(state: &mut TuiState, backend: &TuiBackend) {
    let levels: &[Option<&str>] = &[
        None,
        Some("low"),
        Some("medium"),
        Some("high"),
        Some("max"),
        Some("none"),
    ];
    let cur = state.manual_effort.as_deref();
    let idx = levels
        .iter()
        .position(|l| *l == cur)
        .map(|i| (i + 1) % levels.len())
        .unwrap_or(1);
    let next = levels[idx].map(ToString::to_string);
    state.manual_effort = next.clone();
    state.model.variant = next.clone();
    if let Some(ref sid) = state.active_session_id {
        let _ = backend.switch_model(sid, state.model.clone()).await;
    }
    state.notify(
        ToastKind::Info,
        format!(
            "Reasoning effort: {}",
            next.as_deref().unwrap_or("auto")
        ),
    );
}

async fn cycle_agent(state: &mut TuiState, backend: &TuiBackend) {
    let primary = ["omni", "plan", "coder", "architect", "reviewer", "librarian"];
    let pos = primary
        .iter()
        .position(|&a| a == state.agent_id)
        .map(|i| (i + 1) % primary.len())
        .unwrap_or(0);
    let next = primary[pos].to_string();
    state.agent_id = next.clone();
    if let Some(ref sid) = state.active_session_id {
        let _ = backend.switch_agent(sid, next.clone()).await;
    }
    state.notify(ToastKind::Info, format!("Agent: {}", TuiState::titlecase(&next)));
}

fn toggle_sidebar(state: &mut TuiState) {
    state.sidebar_mode = match state.sidebar_mode {
        SidebarMode::Auto | SidebarMode::Shown => SidebarMode::Hidden,
        SidebarMode::Hidden => SidebarMode::Shown,
    };
}

async fn compact_current_session(state: &mut TuiState, backend: &TuiBackend) {
    if let Some(ref sid) = state.active_session_id {
        match backend.compact_session(sid).await {
            Ok(()) => state.notify(ToastKind::Success, "Session compacted"),
            Err(e) => state.notify(ToastKind::Error, format!("Compact failed: {e}")),
        }
    }
}

async fn undo_last_turn(state: &mut TuiState, backend: &TuiBackend) {
    let Some(ref sid) = state.active_session_id else {
        return;
    };
    let last_user_id = state.messages.iter().rev().find_map(|m| match m {
        PublicSessionMessage::User { id, .. } => Some(id.clone()),
        _ => None,
    });
    let Some(mid) = last_user_id else {
        state.notify(ToastKind::Warning, "Nothing to undo");
        return;
    };
    match backend.stage_revert(sid, &mid).await {
        Ok(()) => {
            state.messages = backend.list_messages(sid).await.unwrap_or_default();
            state.diff_files = backend.diff_files(sid).await;
            state.notify(ToastKind::Success, "Last turn reverted");
        }
        Err(e) => state.notify(ToastKind::Error, format!("Undo failed: {e}")),
    }
}

async fn redo_reverted_turn(state: &mut TuiState, backend: &TuiBackend) {
    let Some(ref sid) = state.active_session_id else {
        return;
    };
    match backend.clear_revert(sid).await {
        Ok(()) => {
            state.messages = backend.list_messages(sid).await.unwrap_or_default();
            state.notify(ToastKind::Success, "Revert cleared");
        }
        Err(e) => state.notify(ToastKind::Error, format!("Redo failed: {e}")),
    }
}

fn apply_autocomplete(state: &mut TuiState, insert: &str) {
    if state.input.starts_with('/') {
        state.input = insert.to_string();
    } else if let Some(pos) = state.input.rfind('@') {
        state.input.truncate(pos);
        state.input.push_str(insert);
    }
    state.cursor = state.input.chars().count();
    state.autocomplete_open = false;
}

#[cfg(test)]
mod tests {
    use super::*;
    use onethy_protocol::v2::{
        LocationPublicRef, PublicSessionInfo, SessionTimeInfo, TokenUsageInfo,
    };
    use ratatui::backend::TestBackend;

    fn sample_state() -> TuiState {
        let model = ModelRef {
            id: "big-pickle".to_string(),
            provider_id: "opencode".to_string(),
            variant: None,
        };
        let session = PublicSessionInfo {
            id: "ses_test".to_string(),
            parent_id: None,
            fork: None,
            project_id: "proj_1".to_string(),
            agent: Some("omni".to_string()),
            model: Some(model.clone()),
            cost: 0.12,
            tokens: TokenUsageInfo {
                input: 1200,
                output: 300,
                reasoning: 0,
                cache: Default::default(),
            },
            outcome: None,
            time: SessionTimeInfo {
                created: 1,
                updated: 2,
                busy: None,
                idle: None,
                viewed: None,
                archived: None,
            },
            title: Some("Cosmic TUI Check".to_string()),
            location: LocationPublicRef {
                directory: "C:\\demo".to_string(),
            },
            subpath: None,
            metadata: None,
            permissions: None,
            revert: None,
        };
        TuiState::new(
            "REMOTE http://127.0.0.1:4097".to_string(),
            "0.1.0".to_string(),
            "C:\\demo".to_string(),
            Some("main".to_string()),
            vec![session],
            model,
        )
    }

    #[test]
    fn theme_aliases_and_tint_work() {
        assert_eq!(theme::theme_by_name("onethy-cosmic").name, "onethy");
        assert_eq!(theme::theme_by_name("onethy-dark").name, "onethy");
        assert_eq!(theme::theme_by_name("onethy-lunar").name, "onethy-lunar");
        assert_eq!(theme::theme_by_name("unknown").name, "onethy");
        let t = theme::tint(theme::hex(0x000000), theme::hex(0xFFFFFF), 0.5);
        assert_eq!(t, ratatui::style::Color::Rgb(128, 128, 128));
    }

    #[test]
    fn logo_breakpoints_cover_all_sizes() {
        let th = theme::default_theme();
        assert!(logo::render_logo_lines(120, 10, &th).is_empty());
        assert_eq!(logo::render_logo_lines(18, 25, &th).len(), 3);
        assert_eq!(logo::render_logo_lines(36, 25, &th).len(), 7);
        assert_eq!(logo::render_logo_lines(70, 25, &th).len(), 4);
        assert!(logo::render_logo_lines(120, 35, &th).len() >= 14);
    }

    #[test]
    fn markdown_renders_heading_code_bold_and_bullets() {
        let th = theme::default_theme();
        let md = "# Title\n\n- item with **bold** and `code`\n```rust\nfn main() {}\n```";
        let lines = markdown::render_markdown(md, &th, "   ", 80);
        let text: String = lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Title"));
        assert!(text.contains("• item"));
        assert!(text.contains("bold"));
        assert!(text.contains("code"));
        assert!(text.contains("fn main()"));
    }

    #[test]
    fn renders_home_and_session_without_panicking() {
        let mut state = sample_state();
        let backend = TestBackend::new(124, 38);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| render::draw_ui(frame, &mut state))
            .expect("draw home");
        let home_buf: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(home_buf.contains("ORQUESTRADOR MULTI-AGENTE IA"));
        assert!(home_buf.contains("ONETHY FUSION"));
        assert!(home_buf.contains("Ctrl+P"));

        state.route = Route::Session("ses_test".to_string());
        state.active_session_id = Some("ses_test".to_string());
        terminal
            .draw(|frame| render::draw_ui(frame, &mut state))
            .expect("draw session wide");
        let sess_buf: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(sess_buf.contains("Context & Limits"));
        assert!(sess_buf.contains("Memory Bank"));

        let narrow_backend = TestBackend::new(80, 24);
        let mut narrow = Terminal::new(narrow_backend).expect("narrow");
        narrow
            .draw(|frame| render::draw_ui(frame, &mut state))
            .expect("draw session narrow");
    }

    #[test]
    fn fusion_auto_mode_routes_model_and_effort() {
        use crate::state::AutoTier;
        use onethy_protocol::v2::{
            ModelCapabilities, ModelInfoV2, ModelLimit, ModelTime, ModelVariant,
        };
        let mk = |id: &str, name: &str, efforts: &[&str]| ModelInfoV2 {
            id: id.to_string(),
            model_id: id.to_string(),
            provider_id: "github-copilot".to_string(),
            canonical: None,
            model_type: Some("chat".to_string()),
            family: None,
            name: name.to_string(),
            compatibility: None,
            package: None,
            settings: serde_json::json!({}),
            headers: Default::default(),
            body: serde_json::json!({}),
            capabilities: ModelCapabilities {
                tools: true,
                input: vec!["text".to_string()],
                output: vec!["text".to_string()],
                temperature: None,
            },
            variants: efforts
                .iter()
                .map(|e| ModelVariant {
                    id: (*e).to_string(),
                    settings: Some(serde_json::json!({ "effort": e })),
                    headers: None,
                    body: None,
                })
                .collect(),
            time: ModelTime { released: 0 },
            cost: vec![],
            status: "active".to_string(),
            enabled: true,
            limit: ModelLimit {
                context: 128_000,
                input: None,
                output: Some(16_384),
            },
        };

        let mut state = TuiState::new(
            "local".to_string(),
            "0.2.0".to_string(),
            ".".to_string(),
            None,
            Vec::new(),
            ModelRef {
                id: "claude-sonnet-5".to_string(),
                provider_id: "github-copilot".to_string(),
                variant: None,
            },
        );
        state.models = vec![
            mk("gemini-3.8-flash", "Gemini 3.8 Flash", &["low", "medium"]),
            mk("claude-sonnet-5", "Claude Sonnet 5", &["low", "medium", "high", "max"]),
        ];

        // Default is AutoMode OFF: must strictly keep selected model without auto-routing.
        assert!(!state.fusion_enabled);
        let manual = state.route_for_prompt("oi, tudo bem?");
        assert_eq!(manual.id, "claude-sonnet-5");
        assert_eq!(manual.variant, None);

        // When explicitly enabled, AutoMode routes by complexity/tier.
        state.fusion_enabled = true;
        let simple = state.route_for_prompt("oi, tudo bem?");
        assert_eq!(simple.id, "gemini-3.8-flash");
        assert_eq!(simple.variant.as_deref(), Some("low"));

        let complex = state.route_for_prompt("refatore a arquitetura async em rust e corrija o bug");
        assert_eq!(complex.id, "claude-sonnet-5");
        assert_eq!(complex.variant.as_deref(), Some("high"));

        state.fusion_tier = AutoTier::Intelligence;
        let forced = state.route_for_prompt("oi");
        assert_eq!(forced.id, "claude-sonnet-5");
        assert_eq!(forced.variant.as_deref(), Some("high"));

        state.manual_effort = Some("max".to_string());
        let overridden = state.route_for_prompt("oi");
        assert_eq!(overridden.variant.as_deref(), Some("max"));
    }

    #[tokio::test]
    async fn handle_sse_event_maps_v2_reasoning_tools_perms_forms_and_lifecycle() {
        use onethy_protocol::v2::EventEnvelopeV2;

        let backend = TuiBackend::Remote(client::RemoteClient::connect("http://127.0.0.1:0".to_string()));

        let sid = "ses_sse_test".to_string();
        let mut state = TuiState::new(
            "local".to_string(),
            "0.2.0".to_string(),
            ".".to_string(),
            None,
            Vec::new(),
            ModelRef {
                id: "initial-model".to_string(),
                provider_id: "opencode".to_string(),
                variant: None,
            },
        );
        state.active_session_id = Some(sid.clone());

        let mut seq = 0u64;
        let mut mk_evt = |event_type: &str, data: serde_json::Value| {
            seq += 1;
            EventEnvelopeV2 {
                id: format!("evt_{seq}"),
                event_type: event_type.to_string(),
                location: None,
                metadata: None,
                created: Some(seq as i64),
                data,
            }
        };

        handle_sse_event(
            &mut state,
            &backend,
            mk_evt("session.reasoning.started", json!({ "sessionID": sid })),
        )
        .await;
        assert!(state.busy);

        handle_sse_event(
            &mut state,
            &backend,
            mk_evt(
                "session.reasoning.delta",
                json!({ "sessionID": sid, "delta": "thinking step 1" }),
            ),
        )
        .await;
        assert_eq!(state.streaming_reasoning, "thinking step 1");

        handle_sse_event(
            &mut state,
            &backend,
            mk_evt(
                "session.text.delta",
                json!({ "sessionID": sid, "delta": "hello world" }),
            ),
        )
        .await;
        assert_eq!(state.streaming_text, "hello world");

        handle_sse_event(
            &mut state,
            &backend,
            mk_evt(
                "session.tool.called",
                json!({ "sessionID": sid, "name": "read_file" }),
            ),
        )
        .await;
        assert_eq!(state.active_tool_note.as_deref(), Some("Running read_file..."));

        handle_sse_event(
            &mut state,
            &backend,
            mk_evt("session.tool.success", json!({ "sessionID": sid })),
        )
        .await;
        assert!(state.active_tool_note.is_none());

        handle_sse_event(
            &mut state,
            &backend,
            mk_evt(
                "session.model.selected",
                json!({
                    "sessionID": sid,
                    "model": {
                        "providerID": "github-copilot",
                        "id": "claude-sonnet-5",
                        "variant": "high"
                    }
                }),
            ),
        )
        .await;
        assert_eq!(state.model.provider_id, "github-copilot");
        assert_eq!(state.model.id, "claude-sonnet-5");
        assert_eq!(state.model.variant.as_deref(), Some("high"));

        handle_sse_event(
            &mut state,
            &backend,
            mk_evt(
                "permission.asked",
                json!({
                    "id": "perm_1",
                    "sessionID": sid,
                    "action": "bash",
                    "resources": ["ls"]
                }),
            ),
        )
        .await;
        assert_eq!(
            state.pending_perm.as_ref().map(|p| p.id.as_str()),
            Some("perm_1")
        );

        handle_sse_event(
            &mut state,
            &backend,
            mk_evt(
                "permission.replied",
                json!({ "requestID": "perm_1", "sessionID": sid }),
            ),
        )
        .await;
        assert!(state.pending_perm.is_none());

        handle_sse_event(
            &mut state,
            &backend,
            mk_evt(
                "form.created",
                json!({ "form": { "id": "form_1", "sessionID": sid, "title": "Confirm" } }),
            ),
        )
        .await;
        assert_eq!(
            state
                .pending_form
                .as_ref()
                .and_then(|f| f.get("id"))
                .and_then(|v| v.as_str()),
            Some("form_1")
        );

        handle_sse_event(
            &mut state,
            &backend,
            mk_evt("form.replied", json!({ "id": "form_1", "sessionID": sid })),
        )
        .await;
        assert!(state.pending_form.is_none());

        handle_sse_event(
            &mut state,
            &backend,
            mk_evt(
                "session.execution.failed",
                json!({ "sessionID": sid, "error": { "message": "provider boom" } }),
            ),
        )
        .await;
        assert!(!state.busy);
        assert!(state.streaming_reasoning.is_empty());
        assert!(state.streaming_text.is_empty());
        // Error toast is actionable: original message + next-step hint.
        let toast = state.toast.as_ref().expect("error toast");
        assert_eq!(toast.kind, ToastKind::Error);
        assert!(toast.message.starts_with("provider boom"));
        assert!(toast.message.contains("/logs"));

        state.busy = true;
        state.streaming_reasoning = "r".to_string();
        state.streaming_text = "t".to_string();
        handle_sse_event(
            &mut state,
            &backend,
            mk_evt("session.execution.succeeded", json!({ "sessionID": sid })),
        )
        .await;
        assert!(!state.busy);
        assert!(state.streaming_reasoning.is_empty());
        assert!(state.streaming_text.is_empty());
    }
    #[test]
    fn ux_helpers_templates_errors_onboarding() {
        assert!(crate::state::prompt_template("bug").unwrap().contains("causa raiz"));
        assert!(crate::state::prompt_template("BUG").is_some());
        assert!(crate::state::prompt_template("nope").is_none());
        assert!(crate::state::friendly_error("HTTP 401 unauthorized").contains("/models"));
        assert!(crate::state::friendly_error("429 rate limit").contains("/auto"));
        assert!(crate::state::friendly_error("context length exceeded").contains("/compact"));
        assert!(crate::state::onboarding_hint(0, 0, 0).unwrap().contains("/models"));
        assert!(crate::state::onboarding_hint(3, 2, 0).unwrap().contains("/templates"));
        assert!(crate::state::onboarding_hint(3, 2, 5).is_none());
    }

    #[test]
    fn pinned_sessions_sort_first() {
        let mut state = sample_state();
        let mut second = state.sessions[0].clone();
        second.id = "ses_second".to_string();
        state.sessions.push(second);
        state.pinned_sessions = vec!["ses_second".to_string()];
        crate::state::sort_pinned_first(&mut state.sessions, &state.pinned_sessions);
        assert_eq!(state.sessions[0].id, "ses_second");
    }

}
