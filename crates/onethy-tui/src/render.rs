use crate::logo::render_logo_lines;
use crate::markdown::{render_diff_line, render_markdown};
use crate::state::{
    ClickAction, Dialog, HitRegion, PromptMode, Route, ToastKind, TuiState,
};
use crate::theme::{all_themes, hex, tint, Theme, CLASSIC_CATEGORY, OFFICIAL_CATEGORY};
use onethy_protocol::v2::{
    AssistantContentPart, AssistantToolState, McpStatusV2, PublicSessionMessage,
};
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;

const SIDEBAR_WIDTH: u16 = 42;
const SPINNER_BRAILLE: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn draw_ui(frame: &mut Frame<'_>, state: &mut TuiState) {
    state.hit_regions.clear();
    let area = frame.area();
    let theme = state.theme;

    frame.render_widget(
        Block::default().style(Style::default().bg(theme.bg).fg(theme.text)),
        area,
    );

    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(4), Constraint::Length(1)])
        .split(area);

    let autocomplete_anchor = match state.route.clone() {
        Route::Home => draw_home(frame, root[0], state),
        Route::Session(_) => draw_session(frame, root[0], state),
    };

    draw_global_bar(frame, root[1], state);

    if state.autocomplete_open && matches!(state.dialog, Dialog::None) {
        let items = state.autocomplete_items();
        if !items.is_empty() {
            if let Some(anchor) = autocomplete_anchor {
                draw_autocomplete(frame, anchor, &items, state);
            }
        }
    }

    if !matches!(state.dialog, Dialog::None) {
        draw_dialog(frame, area, state);
    }

    if state.toast.is_some() {
        draw_toast(frame, area, state);
    }
}

fn draw_home(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) -> Option<Rect> {
    let theme = state.theme;
    let w = area.width;
    let h = area.height;
    let side_pad = if w < 44 { 1 } else { 2 };
    let inner = inset_rect(area, side_pad, 0);

    let logo_lines = render_logo_lines(inner.width, h, &theme);
    let logo_h = logo_lines.len() as u16;
    let show_badges = h >= 22 && w >= 64;
    let show_quick = h >= 26 && w >= 64;
    let show_home_footer = h >= 14 && w >= 44;

    let prompt_h: u16 = 5; // 4-row rounded box + 1-row prompt footer
    let badges_h: u16 = if show_badges { 4 } else { 0 };
    let quick_h: u16 = if show_quick { 3 } else { 0 };
    let footer_h: u16 = if show_home_footer { 2 } else { 0 };
    let gap_after_logo: u16 = if logo_h > 0 { 1 } else { 0 };

    let content_total = logo_h + gap_after_logo + prompt_h + badges_h + quick_h;
    let usable_h = h.saturating_sub(footer_h);
    let top_spacer = usable_h.saturating_sub(content_total) / 2;

    let mut y = inner.y + top_spacer;

    if logo_h > 0 {
        let logo_rect = Rect::new(inner.x, y, inner.width, logo_h.min(inner.bottom().saturating_sub(y)));
        let logo_widget = Paragraph::new(logo_lines)
            .alignment(Alignment::Center)
            .style(Style::default().bg(theme.bg));
        frame.render_widget(logo_widget, logo_rect);
        y = y.saturating_add(logo_h + gap_after_logo);
    }

    // Centered Prompt box (maxWidth 78)
    let prompt_w = inner.width.min(78);
    let prompt_x = inner.x + inner.width.saturating_sub(prompt_w) / 2;
    let prompt_box_rect = Rect::new(prompt_x, y, prompt_w, 4.min(area.bottom().saturating_sub(y)));
    draw_prompt_box(frame, prompt_box_rect, state);
    y = y.saturating_add(4);

    if y < area.bottom() {
        let footer_rect = Rect::new(prompt_x, y, prompt_w, 1);
        draw_prompt_footer(frame, footer_rect, state);
        y = y.saturating_add(1);
    }

    // Ecosystem stat badges
    if show_badges && y + 3 < area.bottom() {
        y = y.saturating_add(1);
        let counts = state.ecosystem_counts();
        let tier_label = if state.fusion_enabled {
            state.fusion_tier.label()
        } else {
            "Manual"
        };
        let badges: Vec<(&str, String, &str, Color, ClickAction)> = vec![
            (
                "●",
                counts.agents.to_string(),
                "Agents",
                hex(0x00F5FF),
                ClickAction::OpenDialog(Dialog::Agents),
            ),
            (
                "◈",
                counts.skills.to_string(),
                "Skills",
                hex(0xA855F7),
                ClickAction::OpenDialog(Dialog::Customizations { tab: 1 }),
            ),
            (
                "◆",
                counts.mods.to_string(),
                "Mods",
                hex(0x10B981),
                ClickAction::OpenDialog(Dialog::Customizations { tab: 2 }),
            ),
            (
                "</>",
                counts.hooks.to_string(),
                "Hooks",
                hex(0xF59E0B),
                ClickAction::OpenDialog(Dialog::Customizations { tab: 3 }),
            ),
            (
                "◆",
                counts.commands.to_string(),
                "Commands",
                hex(0xF43F5E),
                ClickAction::OpenDialog(Dialog::Customizations { tab: 4 }),
            ),
            (
                "⊙",
                counts.mcps.to_string(),
                "MCPs",
                hex(0x06B6D4),
                ClickAction::OpenDialog(Dialog::Mcp),
            ),
            (
                "◆",
                tier_label.to_string(),
                "Omni Fusion",
                hex(0x8B5CF6),
                ClickAction::OpenDialog(Dialog::Models),
            ),
        ];
        render_badge_row(frame, Rect::new(inner.x, y, inner.width, 1), &badges[..5], state);
        y = y.saturating_add(2);
        render_badge_row(frame, Rect::new(inner.x, y, inner.width, 1), &badges[5..], state);
        y = y.saturating_add(2);
    }

    // Quick Command Chips
    if show_quick && y + 2 < area.bottom() {
        let row1 = [
            ("/ulw", "UltraWork", hex(0x00F5FF)),
            ("/arena", "Multi-Model", hex(0x10B981)),
            ("/ralph", "Self-Healing Loop", hex(0xF43F5E)),
            ("/omni", "Orchestration", hex(0x00D2FF)),
        ];
        let row2 = [
            ("/auto", "Omni Fusion", hex(0xA855F7)),
            ("/diff", "Git Diff", hex(0x38BDF8)),
            ("/sessions", "Sessions", hex(0xF59E0B)),
        ];
        render_chip_row(frame, Rect::new(inner.x, y, inner.width, 1), &row1, state);
        y = y.saturating_add(1);
        render_chip_row(frame, Rect::new(inner.x, y, inner.width, 1), &row2, state);
    }

    // Home footer row (MCP status left, connection + version right)
    if show_home_footer {
        let hf_rect = Rect::new(inner.x, area.bottom().saturating_sub(2), inner.width, 1);
        let (connected, failed) = state.mcp_summary();
        let left_spans = if failed > 0 {
            vec![
                Span::styled("⊙ ", Style::default().fg(theme.error)),
                Span::styled(
                    format!("{failed} MCP failed"),
                    Style::default().fg(theme.text),
                ),
                Span::styled("  /mcps", Style::default().fg(theme.text_muted)),
            ]
        } else {
            let dot_color = if connected > 0 {
                theme.success
            } else {
                theme.text_muted
            };
            vec![
                Span::styled("⊙ ", Style::default().fg(dot_color)),
                Span::styled(
                    format!("{connected} MCP"),
                    Style::default().fg(theme.text),
                ),
                Span::styled("  /mcps", Style::default().fg(theme.text_muted)),
            ]
        };
        let right_text = format!("{}  v{}", state.connection_label, state.version);
        let left_w = hf_rect.width.saturating_sub(right_text.len() as u16 + 2);
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(left_w), Constraint::Length(right_text.len() as u16 + 1)])
            .split(hf_rect);
        frame.render_widget(Paragraph::new(Line::from(left_spans)), cols[0]);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                right_text,
                Style::default().fg(theme.text_muted),
            )))
            .alignment(Alignment::Right),
            cols[1],
        );
        state.hit_regions.push(HitRegion {
            rect: cols[0],
            action: ClickAction::OpenDialog(Dialog::Mcp),
        });
    }

    Some(prompt_box_rect)
}

fn render_badge_row(
    frame: &mut Frame<'_>,
    area: Rect,
    badges: &[(&str, String, &str, Color, ClickAction)],
    state: &mut TuiState,
) {
    let theme = state.theme;
    let total_w: u16 = badges
        .iter()
        .map(|(icon, count, label, _, _)| {
            (icon.chars().count() + 1 + count.chars().count() + 1 + label.chars().count() + 2) as u16
        })
        .sum::<u16>()
        + badges.len().saturating_sub(1) as u16;
    let mut x = area.x + area.width.saturating_sub(total_w) / 2;

    for (icon, count, label, color, action) in badges {
        let text_len =
            (icon.chars().count() + 1 + count.chars().count() + 1 + label.chars().count() + 2) as u16;
        if x + text_len > area.right() {
            break;
        }
        let bg = tint(theme.bg, *color, 0.18);
        let rect = Rect::new(x, area.y, text_len, 1);
        let line = Line::from(vec![
            Span::styled(" ", Style::default().bg(bg)),
            Span::styled(
                format!("{icon} {count} "),
                Style::default()
                    .fg(*color)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(*label, Style::default().fg(theme.text).bg(bg)),
            Span::styled(" ", Style::default().bg(bg)),
        ]);
        frame.render_widget(Paragraph::new(line), rect);
        state.hit_regions.push(HitRegion {
            rect,
            action: action.clone(),
        });
        x = x.saturating_add(text_len + 1);
    }
}

fn render_chip_row(
    frame: &mut Frame<'_>,
    area: Rect,
    chips: &[(&str, &str, Color)],
    state: &mut TuiState,
) {
    let theme = state.theme;
    let total_w: u16 = chips
        .iter()
        .map(|(cmd, desc, _)| (cmd.chars().count() + 1 + desc.chars().count()) as u16)
        .sum::<u16>()
        + (chips.len().saturating_sub(1) * 2) as u16;
    let mut x = area.x + area.width.saturating_sub(total_w) / 2;

    for (cmd, desc, color) in chips {
        let len = (cmd.chars().count() + 1 + desc.chars().count()) as u16;
        if x + len > area.right() {
            break;
        }
        let rect = Rect::new(x, area.y, len, 1);
        let line = Line::from(vec![
            Span::styled(
                *cmd,
                Style::default().fg(*color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" {desc}"), Style::default().fg(theme.text_muted)),
        ]);
        frame.render_widget(Paragraph::new(line), rect);
        state.hit_regions.push(HitRegion {
            rect,
            action: ClickAction::QuickCommand(format!("{cmd} ")),
        });
        x = x.saturating_add(len + 2);
    }
}

fn draw_session(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) -> Option<Rect> {
    let show_sidebar = state.is_sidebar_visible(area.width);
    let panes = if show_sidebar {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(30), Constraint::Length(SIDEBAR_WIDTH)])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(30)])
            .split(area)
    };

    let side_pad = if panes[0].width < 44 { 1 } else { 2 };
    let session_inner = Rect::new(
        panes[0].x + side_pad,
        panes[0].y,
        panes[0].width.saturating_sub(side_pad * 2),
        panes[0].height,
    );

    let review_h: u16 = if !state.review_dismissed && !state.diff_files.is_empty() {
        if state.review_expanded {
            (state.diff_files.len().min(6) + 2) as u16
        } else {
            3
        }
    } else {
        0
    };

    let bottom_widget_h: u16 = if state.pending_perm.is_some() {
        8
    } else if state.pending_form.is_some() {
        7
    } else {
        5 // 4-row rounded prompt + 1-row prompt footer
    };

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(3),
            Constraint::Length(1),
            Constraint::Length(review_h),
            Constraint::Length(bottom_widget_h),
        ])
        .split(session_inner);

    draw_transcript(frame, sections[0], state);
    draw_jump_row(frame, sections[1], state);
    if review_h > 0 {
        draw_review_bar(frame, sections[2], state);
    }

    let anchor = if state.pending_perm.is_some() {
        draw_permission_prompt(frame, sections[3], state);
        None
    } else if state.pending_form.is_some() {
        draw_form_prompt(frame, sections[3], state);
        None
    } else {
        let prompt_box = Rect::new(sections[3].x, sections[3].y, sections[3].width, 4);
        let footer_row = Rect::new(sections[3].x, sections[3].y + 4, sections[3].width, 1);
        draw_prompt_box(frame, prompt_box, state);
        draw_prompt_footer(frame, footer_row, state);
        Some(prompt_box)
    };

    if show_sidebar && panes.len() > 1 {
        draw_sidebar(frame, panes[1], state);
    }

    anchor
}

fn draw_transcript(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let theme = state.theme;
    let width = area.width as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    let spinner = SPINNER_BRAILLE[(state.frame_tick as usize / 2) % SPINNER_BRAILLE.len()];

    if state.messages.is_empty() && state.shell_outputs.is_empty() && !state.busy {
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::raw("   "),
            Span::styled(
                "Session ready.",
                Style::default()
                    .fg(theme.primary)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                " Ask anything, type / for commands, or ! for shell mode.",
                Style::default().fg(theme.text_muted),
            ),
        ]));
    }

    for msg in &state.messages {
        lines.push(Line::from(""));
        match msg {
            PublicSessionMessage::User { text, .. } => {
                // Thick left accent bar on raised bg (exact legacy UserMessage look)
                let pad_line = Line::from(Span::styled(
                    format!("┃{}", " ".repeat(width.saturating_sub(1))),
                    Style::default().fg(theme.primary).bg(theme.bg_panel),
                ));
                lines.push(pad_line.clone());
                for uline in wrap_simple(text, width.saturating_sub(4)) {
                    lines.push(Line::from(vec![
                        Span::styled(
                            "┃ ",
                            Style::default().fg(theme.primary).bg(theme.bg_panel),
                        ),
                        Span::styled(
                            uline,
                            Style::default().fg(theme.text).bg(theme.bg_panel),
                        ),
                    ]));
                }
                lines.push(pad_line);
            }
            PublicSessionMessage::Assistant {
                agent,
                model,
                content,
                time,
                error,
                ..
            } => {
                for part in content {
                    match part {
                        AssistantContentPart::Reasoning { text, .. } => {
                            let clean = text.replace("[REDACTED]", "");
                            if clean.trim().is_empty() {
                                continue;
                            }
                            let prefix = if state.show_thinking { "- " } else { "+ " };
                            let first_line = clean
                                .lines()
                                .find(|l| !l.trim().is_empty())
                                .unwrap_or("Reasoning");
                            let snippet: String = first_line.chars().take(60).collect();
                            lines.push(Line::from(vec![
                                Span::raw("   "),
                                Span::styled(
                                    format!("{prefix}Thought: {snippet}"),
                                    Style::default().fg(theme.warning),
                                ),
                            ]));
                            if state.show_thinking {
                                for rline in clean.lines().take(12) {
                                    lines.push(Line::from(vec![
                                        Span::raw("   "),
                                        Span::styled("┃ ", Style::default().fg(theme.border)),
                                        Span::styled(
                                            rline.to_string(),
                                            Style::default().fg(theme.text_muted),
                                        ),
                                    ]));
                                }
                            }
                        }
                        AssistantContentPart::Text { text } => {
                            if !text.trim().is_empty() {
                                lines.extend(render_markdown(text.trim(), &theme, "   ", width));
                            }
                        }
                        AssistantContentPart::Tool { name, state: ts, .. } => {
                            render_tool_part(&mut lines, name, ts, &theme, spinner, width);
                        }
                    }
                }
                if let Some(err) = error {
                    lines.push(Line::from(vec![
                        Span::raw("   "),
                        Span::styled(
                            format!("Error: {}", err.message),
                            Style::default().fg(theme.error),
                        ),
                    ]));
                }
                let dur = time
                    .completed
                    .map(|c| format!(" · {:.1}s", (c - time.created).max(0) as f64 / 1000.0))
                    .unwrap_or_default();
                let fusion = if state.fusion_enabled {
                    format!("◆ Omni Fusion ({}) → ", state.fusion_tier.label())
                } else {
                    String::new()
                };
                lines.push(Line::from(vec![
                    Span::raw("   "),
                    Span::styled(
                        TuiState::titlecase(agent),
                        Style::default().fg(hex(0x10B981)),
                    ),
                    Span::styled(
                        format!(" · {fusion}{}/{}{dur}", model.provider_id, model.id),
                        Style::default().fg(theme.text_muted),
                    ),
                ]));
            }
            PublicSessionMessage::AgentSwitched { agent, previous, .. } => {
                let text = match previous {
                    Some(prev) if prev != agent => format!(
                        "Switched agent from {} to {}",
                        TuiState::titlecase(prev),
                        TuiState::titlecase(agent)
                    ),
                    _ => format!("Switched agent to {}", TuiState::titlecase(agent)),
                };
                lines.push(Line::from(vec![
                    Span::raw("   "),
                    Span::styled(text, Style::default().fg(theme.text_muted)),
                ]));
            }
            PublicSessionMessage::ModelSwitched { model, .. } => {
                lines.push(Line::from(vec![
                    Span::raw("   "),
                    Span::styled(
                        format!("Switched model to {}/{}", model.provider_id, model.id),
                        Style::default().fg(theme.text_muted),
                    ),
                ]));
            }
            PublicSessionMessage::System { text, description, .. } => {
                let label = description.as_deref().unwrap_or(text.as_str());
                lines.push(Line::from(vec![
                    Span::raw("   "),
                    Span::styled("◈ ", Style::default().fg(theme.text_muted)),
                    Span::styled(label.to_string(), Style::default().fg(theme.text_muted)),
                ]));
            }
            PublicSessionMessage::Synthetic { text, description, .. } => {
                let label = description.as_deref().unwrap_or(text.as_str());
                lines.push(Line::from(vec![
                    Span::raw("   "),
                    Span::styled("↳ ", Style::default().fg(theme.info)),
                    Span::styled(label.to_string(), Style::default().fg(theme.text_muted)),
                ]));
            }
            PublicSessionMessage::Skill { name, .. } => {
                lines.push(Line::from(vec![
                    Span::raw("   "),
                    Span::styled("→ ", Style::default().fg(theme.text_muted)),
                    Span::styled(format!("Skill {name}"), Style::default().fg(theme.text_muted)),
                ]));
            }
            PublicSessionMessage::Idle {
                error: Some(err), ..
            } => {
                lines.push(Line::from(vec![
                    Span::raw("   "),
                    Span::styled(
                        format!("Error: {}", err.message),
                        Style::default().fg(theme.error),
                    ),
                ]));
            }
            _ => {}
        }
    }

    // Inline local `!` shell outputs
    for (cmd, out) in &state.shell_outputs {
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled("┃ ", Style::default().fg(theme.warning).bg(theme.bg_panel)),
            Span::styled(
                format!("$ {cmd}"),
                Style::default()
                    .fg(theme.text)
                    .bg(theme.bg_panel)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        for oline in out.lines().take(12) {
            lines.push(Line::from(vec![
                Span::styled("┃ ", Style::default().fg(theme.border).bg(theme.bg_panel)),
                Span::styled(
                    oline.to_string(),
                    Style::default().fg(theme.text_muted).bg(theme.bg_panel),
                ),
            ]));
        }
    }

    // Live streaming reasoning / text / tool
    if !state.streaming_reasoning.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::raw("   "),
            Span::styled(format!("{spinner} Thinking"), Style::default().fg(theme.warning)),
        ]));
        if state.show_thinking {
            let tail: Vec<&str> = state.streaming_reasoning.lines().collect();
            let start = tail.len().saturating_sub(6);
            for rline in &tail[start..] {
                lines.push(Line::from(vec![
                    Span::raw("   "),
                    Span::styled("┃ ", Style::default().fg(theme.border)),
                    Span::styled((*rline).to_string(), Style::default().fg(theme.text_muted)),
                ]));
            }
        }
    }
    if let Some(ref tool) = state.active_tool_note {
        lines.push(Line::from(vec![
            Span::raw("   "),
            Span::styled(format!("{spinner} {tool}"), Style::default().fg(theme.info)),
        ]));
    }
    if !state.streaming_text.is_empty() {
        lines.push(Line::from(""));
        lines.extend(render_markdown(&state.streaming_text, &theme, "   ", width));
    } else if state.busy && state.streaming_reasoning.is_empty() && state.active_tool_note.is_none() {
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::raw("   "),
            Span::styled(format!("{spinner} Generating..."), Style::default().fg(theme.primary)),
        ]));
    }

    let visible_h = area.height as usize;
    let total = lines.len();
    let max_scroll = total.saturating_sub(visible_h);
    let offset_from_bottom = state.transcript_scroll_from_bottom.min(max_scroll);
    let start = max_scroll.saturating_sub(offset_from_bottom);
    let slice: Vec<Line<'static>> = lines.into_iter().skip(start).take(visible_h).collect();

    frame.render_widget(
        Paragraph::new(slice).style(Style::default().bg(theme.bg)),
        area,
    );
}

fn render_tool_part(
    lines: &mut Vec<Line<'static>>,
    name: &str,
    ts: &AssistantToolState,
    theme: &Theme,
    spinner: &str,
    width: usize,
) {
    let lower = name.to_ascii_lowercase();
    let (is_running, is_err, input_val, err_msg) = match ts {
        AssistantToolState::Streaming { .. } => (true, false, None, None),
        AssistantToolState::Running { input, .. } => (true, false, Some(input), None),
        AssistantToolState::Completed { input, .. } => (false, false, Some(input), None),
        AssistantToolState::Error { input, error, .. } => {
            (false, true, Some(input), Some(error.message.as_str()))
        }
    };
    let arg = input_val
        .and_then(|v| {
            ["filePath", "path", "command", "pattern", "url", "query", "description"]
                .iter()
                .find_map(|k| v.get(*k).and_then(|x| x.as_str()))
        })
        .unwrap_or("");
    let short_arg: String = arg.chars().take(width.saturating_sub(18).max(16)).collect();

    if lower == "shell" || lower == "bash" || lower == "exec" {
        let bar_color = if is_err { theme.error } else { theme.border };
        let icon = if is_running { spinner } else if is_err { "✗" } else { "$" };
        lines.push(Line::from(vec![
            Span::styled("┃ ", Style::default().fg(bar_color).bg(theme.bg_panel)),
            Span::styled(
                format!("{icon} {short_arg}"),
                Style::default()
                    .fg(if is_err { theme.error } else { theme.text })
                    .bg(theme.bg_panel),
            ),
        ]));
        if let Some(msg) = err_msg {
            lines.push(Line::from(vec![
                Span::styled("┃ ", Style::default().fg(theme.error).bg(theme.bg_panel)),
                Span::styled(msg.to_string(), Style::default().fg(theme.error).bg(theme.bg_panel)),
            ]));
        }
        return;
    }

    if lower == "edit" || lower == "write" || lower == "patch" {
        let verb = if lower == "write" { "# Wrote" } else { "← Edit" };
        let fg = if is_err { theme.error } else { theme.text };
        lines.push(Line::from(vec![
            Span::styled("┃ ", Style::default().fg(theme.secondary).bg(theme.bg_panel)),
            Span::styled(
                format!("{verb} {short_arg}"),
                Style::default().fg(fg).bg(theme.bg_panel),
            ),
        ]));
        if let Some(msg) = err_msg {
            lines.push(Line::from(vec![
                Span::styled("┃ ", Style::default().fg(theme.error).bg(theme.bg_panel)),
                Span::styled(msg.to_string(), Style::default().fg(theme.error).bg(theme.bg_panel)),
            ]));
        }
        return;
    }

    let (icon, label) = match lower.as_str() {
        "read" => ("→", "Read"),
        "glob" => ("✱", "Glob"),
        "grep" => ("✱", "Grep"),
        "webfetch" => ("%", "WebFetch"),
        "websearch" => ("◈", "Web Search"),
        "skill" => ("→", "Skill"),
        _ => (if is_err { "✗" } else { "✓" }, name),
    };
    let display_icon = if is_running { spinner } else { icon };
    let color = if is_err {
        theme.error
    } else if is_running {
        theme.info
    } else {
        theme.text_muted
    };
    let suffix = if short_arg.is_empty() {
        String::new()
    } else {
        format!(" {short_arg}")
    };
    lines.push(Line::from(vec![
        Span::raw("   "),
        Span::styled(format!("{display_icon} "), Style::default().fg(color)),
        Span::styled(format!("{label}{suffix}"), Style::default().fg(color)),
    ]));
}

fn draw_jump_row(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) {
    if state.transcript_scroll_from_bottom == 0 {
        return;
    }
    let theme = state.theme;
    let label = "Jump to latest ↓";
    let rect = Rect::new(
        area.right().saturating_sub(label.chars().count() as u16 + 1),
        area.y,
        label.chars().count() as u16 + 1,
        1,
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(label, Style::default().fg(theme.info))))
            .alignment(Alignment::Right),
        rect,
    );
    state.hit_regions.push(HitRegion {
        rect,
        action: ClickAction::JumpLatest,
    });
}

fn draw_review_bar(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) {
    let adds: u64 = state.diff_files.iter().map(|d| d.additions).sum();
    let dels: u64 = state.diff_files.iter().map(|d| d.deletions).sum();
    let bg = hex(0x080D1A);
    let arrow = if state.review_expanded { "v" } else { ">" };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(hex(0x00D2FF)))
        .style(Style::default().bg(bg));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = vec![Line::from(vec![
        Span::styled(format!("{arrow} "), Style::default().fg(hex(0x00F5FF)).bg(bg)),
        Span::styled(
            format!("{} files changed ", state.diff_files.len()),
            Style::default()
                .fg(hex(0xF8FAFC))
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("+{adds} "), Style::default().fg(hex(0x10B981)).bg(bg)),
        Span::styled(format!("-{dels}   "), Style::default().fg(hex(0xF43F5E)).bg(bg)),
        Span::styled(
            " Keep [Alt+K] ",
            Style::default()
                .fg(hex(0xFFFFFF))
                .bg(hex(0x0066FF))
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            " Undo [Alt+U] ",
            Style::default().fg(hex(0xE2E8F0)).bg(hex(0x1E293B)),
        ),
        Span::raw(" "),
        Span::styled(
            " Files [Alt+D] ",
            Style::default().fg(hex(0x00F5FF)).bg(bg),
        ),
    ])];
    if state.review_expanded {
        for f in state.diff_files.iter().take(6) {
            let tag = match f.status.as_str() {
                "added" => "[A]",
                "deleted" => "[D]",
                _ => "[M]",
            };
            lines.push(Line::from(vec![
                Span::styled(format!("  {tag} "), Style::default().fg(hex(0x00D2FF)).bg(bg)),
                Span::styled(f.file.clone(), Style::default().fg(hex(0xF8FAFC)).bg(bg)),
                Span::styled(
                    format!(" +{}", f.additions),
                    Style::default().fg(hex(0x10B981)).bg(bg),
                ),
                Span::styled(
                    format!(" -{}", f.deletions),
                    Style::default().fg(hex(0xF43F5E)).bg(bg),
                ),
            ]));
        }
    }
    frame.render_widget(Paragraph::new(lines).style(Style::default().bg(bg)), inner);

    if inner.width > 50 {
        let keep_x = inner.x + 28;
        state.hit_regions.push(HitRegion {
            rect: Rect::new(keep_x, inner.y, 14, 1),
            action: ClickAction::ReviewKeep,
        });
        state.hit_regions.push(HitRegion {
            rect: Rect::new(keep_x + 15, inner.y, 14, 1),
            action: ClickAction::ReviewUndo,
        });
        state.hit_regions.push(HitRegion {
            rect: Rect::new(keep_x + 30, inner.y, 15, 1),
            action: ClickAction::ReviewToggleFiles,
        });
    }
}

fn draw_prompt_box(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) {
    let theme = state.theme;
    let border_color = match state.prompt_mode {
        PromptMode::Shell => theme.warning,
        PromptMode::Normal => {
            if theme.name == "onethy" {
                hex(0x0099FF)
            } else {
                theme.border_active
            }
        }
    };
    let box_bg = theme.bg_element;
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(box_bg));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height == 0 || inner.width == 0 {
        return;
    }

    // Row 0: prompt input (`> ` or `! `)
    let prefix = if state.prompt_mode == PromptMode::Shell {
        "! "
    } else {
        "> "
    };
    let prefix_color = if state.prompt_mode == PromptMode::Shell {
        theme.warning
    } else {
        theme.primary
    };
    let input_row = Rect::new(inner.x, inner.y, inner.width, 1);
    let input_line = if state.input.is_empty() {
        let ph = match state.prompt_mode {
            PromptMode::Shell => format!("Run a command… \"{}\"", state.current_placeholder()),
            PromptMode::Normal => format!("Ask anything… \"{}\"", state.current_placeholder()),
        };
        Line::from(vec![
            Span::styled(
                prefix,
                Style::default()
                    .fg(prefix_color)
                    .bg(box_bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(ph, Style::default().fg(theme.text_muted).bg(box_bg)),
        ])
    } else {
        let max_vis = inner.width.saturating_sub(3) as usize;
        let chars: Vec<char> = state.input.chars().collect();
        let start = chars.len().saturating_sub(max_vis);
        let visible: String = chars[start..].iter().collect();
        Line::from(vec![
            Span::styled(
                prefix,
                Style::default()
                    .fg(prefix_color)
                    .bg(box_bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(visible, Style::default().fg(theme.text).bg(box_bg)),
            Span::styled("▌", Style::default().fg(theme.primary).bg(box_bg)),
        ])
    };
    frame.render_widget(Paragraph::new(input_line).style(Style::default().bg(box_bg)), input_row);

    // Row 1: PromptMetadataRow (`✦ Agent auto • Model Provider • Tier`)
    if inner.height >= 2 {
        let meta_row = Rect::new(inner.x, inner.y + 1, inner.width, 1);
        let agent_label = TuiState::titlecase(&state.agent_id);
        let model_label = state.model_display_name();
        let prov_label = state.provider_display_name();
        let mut spans = vec![
            Span::styled(
                "✦ ",
                Style::default()
                    .fg(hex(0xE0F2FE))
                    .bg(box_bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                agent_label.clone(),
                Style::default()
                    .fg(hex(0x10B981))
                    .bg(box_bg)
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        if state.autopilot {
            spans.push(Span::styled(
                " auto",
                Style::default().fg(hex(0x34D399)).bg(box_bg),
            ));
        }
        if state.prompt_mode == PromptMode::Normal {
            spans.push(Span::styled(
                " • ",
                Style::default()
                    .fg(hex(0x38BDF8))
                    .bg(box_bg)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                model_label.clone(),
                Style::default()
                    .fg(theme.text)
                    .bg(box_bg)
                    .add_modifier(Modifier::BOLD),
            ));
            if inner.width >= 52 {
                spans.push(Span::styled(
                    format!(" {prov_label}"),
                    Style::default().fg(theme.text_muted).bg(box_bg),
                ));
            }
            if state.fusion_enabled && inner.width >= 60 {
                spans.push(Span::styled(
                    " • ",
                    Style::default()
                        .fg(hex(0x38BDF8))
                        .bg(box_bg)
                        .add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(
                    state.fusion_tier.label(),
                    Style::default()
                        .fg(hex(0xF59E0B))
                        .bg(box_bg)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            if let Some(ref eff) = state.model.variant {
                if inner.width >= 68 {
                    spans.push(Span::styled(
                        format!(" · {eff}"),
                        Style::default().fg(hex(0xA855F7)).bg(box_bg),
                    ));
                }
            }
        }
        frame.render_widget(Paragraph::new(Line::from(spans)).style(Style::default().bg(box_bg)), meta_row);

        let agent_w = (agent_label.chars().count() + 2 + if state.autopilot { 5 } else { 0 }) as u16;
        state.hit_regions.push(HitRegion {
            rect: Rect::new(meta_row.x, meta_row.y, agent_w, 1),
            action: ClickAction::CycleAgent,
        });
        let model_x = meta_row.x + agent_w + 3;
        if model_x < meta_row.right() {
            state.hit_regions.push(HitRegion {
                rect: Rect::new(model_x, meta_row.y, model_label.chars().count() as u16 + 1, 1),
                action: ClickAction::OpenDialog(Dialog::Models),
            });
        }
    }
}

fn draw_prompt_footer(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let theme = state.theme;
    let left_line = if state.prompt_mode == PromptMode::Shell {
        Line::from(vec![
            Span::styled("esc ", Style::default().fg(theme.text)),
            Span::styled("exit shell mode", Style::default().fg(theme.text_muted)),
        ])
    } else if state.busy {
        let cells = 8;
        let idx = (state.frame_tick as usize) % (cells * 2 - 2);
        let pos = if idx < cells { idx } else { cells * 2 - 2 - idx };
        let scanner: String = (0..cells)
            .map(|i| if i == pos { '■' } else { '⬝' })
            .collect();
        let msg = if state.esc_interrupt_until.is_some() {
            "esc again to interrupt"
        } else {
            "esc interrupt"
        };
        let msg_color = if state.esc_interrupt_until.is_some() {
            theme.warning
        } else {
            theme.text_muted
        };
        Line::from(vec![
            Span::styled(format!("{scanner} "), Style::default().fg(theme.primary)),
            Span::styled(msg, Style::default().fg(msg_color)),
        ])
    } else if state.leader_until.is_some() {
        Line::from(Span::styled(
            "LEADER (n:new l:sessions m:model a:agent t:theme b:sidebar c:compact u:undo s:status d:diff)",
            Style::default().fg(theme.warning).add_modifier(Modifier::BOLD),
        ))
    } else {
        Line::from(Span::styled(
            state.location_label(),
            Style::default().fg(theme.text_muted),
        ))
    };

    let mut right_spans: Vec<Span<'static>> = Vec::new();
    if matches!(state.route, Route::Session(_)) {
        let (tokens, _, pct, cost) = state.context_usage();
        if tokens > 0 {
            let cost_str = if cost > 0.0 {
                format!(" · ${cost:.2}")
            } else {
                String::new()
            };
            right_spans.push(Span::styled(
                format!("{tokens} ({pct}%){cost_str}   "),
                Style::default().fg(theme.text_muted),
            ));
        }
    }
    if area.width >= 56 && state.prompt_mode == PromptMode::Normal {
        right_spans.push(Span::styled(
            "[shift+tab]",
            Style::default()
                .fg(hex(0x00D2FF))
                .add_modifier(Modifier::BOLD),
        ));
        right_spans.push(Span::styled(" agents  ", Style::default().fg(theme.text_muted)));
        right_spans.push(Span::styled(
            "[ctrl+p]",
            Style::default()
                .fg(hex(0x00D2FF))
                .add_modifier(Modifier::BOLD),
        ));
        right_spans.push(Span::styled(" commands", Style::default().fg(theme.text_muted)));
    }

    let right_w: u16 = right_spans.iter().map(|s| s.width() as u16).sum();
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(10), Constraint::Length(right_w.min(area.width))])
        .split(area);

    frame.render_widget(Paragraph::new(left_line), cols[0]);
    frame.render_widget(
        Paragraph::new(Line::from(right_spans)).alignment(Alignment::Right),
        cols[1],
    );
}

fn draw_permission_prompt(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) {
    let theme = state.theme;
    let Some(ref perm) = state.pending_perm else {
        return;
    };
    let block = Block::default()
        .borders(Borders::LEFT)
        .border_type(BorderType::Thick)
        .border_style(Style::default().fg(theme.primary))
        .style(Style::default().bg(theme.bg_panel));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let btn = |idx: usize, label: &str| {
        if state.perm_selected_btn == idx {
            Span::styled(
                format!(" {label} "),
                Style::default()
                    .fg(theme.bg)
                    .bg(theme.primary)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled(
                format!(" {label} "),
                Style::default().fg(theme.text_muted).bg(theme.bg_element),
            )
        }
    };

    let lines = vec![
        Line::from(vec![
            Span::styled(" △ ", Style::default().fg(theme.warning)),
            Span::styled(
                "Permission required",
                Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(Span::styled(
            format!(" Action: {}", perm.action),
            Style::default().fg(theme.text_muted),
        )),
        Line::from(Span::styled(
            format!(" Target: {}", perm.resources.join(", ")),
            Style::default().fg(theme.text),
        )),
        Line::from(""),
        Line::from(vec![
            Span::raw(" "),
            btn(0, "[A] Allow once"),
            Span::raw("  "),
            btn(1, "[W] Allow always"),
            Span::raw("  "),
            btn(2, "[D] Reject"),
            Span::raw("  "),
            Span::styled("[N] Never", Style::default().fg(theme.error)),
        ]),
        Line::from(Span::styled(
            " ←/→ select · Enter confirm · Esc reject · N deny-always",
            Style::default().fg(theme.text_dim),
        )),
    ];
    frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.bg_panel)), inner);
    if inner.height >= 5 {
        state.hit_regions.push(HitRegion {
            rect: Rect::new(inner.x + 1, inner.y + 4, 16, 1),
            action: ClickAction::PermDecision("once"),
        });
        state.hit_regions.push(HitRegion {
            rect: Rect::new(inner.x + 19, inner.y + 4, 18, 1),
            action: ClickAction::PermDecision("always"),
        });
        state.hit_regions.push(HitRegion {
            rect: Rect::new(inner.x + 39, inner.y + 4, 12, 1),
            action: ClickAction::PermDecision("reject"),
        });
    }
}

fn draw_form_prompt(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let theme = state.theme;
    let Some(ref form) = state.pending_form else {
        return;
    };
    let block = Block::default()
        .borders(Borders::LEFT)
        .border_type(BorderType::Thick)
        .border_style(Style::default().fg(theme.secondary))
        .style(Style::default().bg(theme.bg_panel));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let question = form["question"].as_str().unwrap_or("Choose an option:");
    let mut lines = vec![Line::from(Span::styled(
        format!(" ? {question}"),
        Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
    ))];
    if let Some(opts) = form["options"].as_array() {
        for (i, o) in opts.iter().take(4).enumerate() {
            let selected = i == state.form_selected_idx;
            let text = o.as_str().unwrap_or_default();
            let style = if selected {
                Style::default()
                    .fg(theme.primary)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.text_muted)
            };
            lines.push(Line::from(Span::styled(
                format!(" {} {}. {text}", if selected { "▌" } else { " " }, i + 1),
                style,
            )));
        }
    }
    lines.push(Line::from(Span::styled(
        " ↑/↓ select · 1-9 quick · Enter confirm · Esc dismiss",
        Style::default().fg(theme.text_dim),
    )));
    frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.bg_panel)), inner);
}

fn draw_sidebar(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) {
    let theme = state.theme;
    frame.render_widget(
        Block::default().style(Style::default().bg(theme.bg_panel).fg(theme.text)),
        area,
    );
    let inner = inset_rect(area, 2, 1);
    let w = inner.width as usize;

    let session_title = state
        .active_session()
        .and_then(|s| s.title.as_deref())
        .unwrap_or("New Session");
    let (tokens, _limit, pct, cost) = state.context_usage();
    let filled = ((pct as usize) * 12) / 100;
    let bar = format!(
        "[{}{}] {pct}%",
        "█".repeat(filled),
        "░".repeat(12usize.saturating_sub(filled))
    );
    let (eff, bal, intel) = state.fusion_tier_models();
    let counts = state.ecosystem_counts();

    let mut lines: Vec<Line<'static>> = vec![
        Line::from(Span::styled(
            trunc(session_title, w),
            Style::default()
                .fg(theme.text)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "Context & Limits",
            Style::default()
                .fg(theme.text)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            format!("{tokens} tokens"),
            Style::default().fg(theme.text_muted),
        )),
        Line::from(Span::styled(bar, Style::default().fg(theme.info))),
    ];
    if cost > 0.0 {
        lines.push(Line::from(Span::styled(
            format!("${cost:.2} spent"),
            Style::default().fg(theme.text_muted),
        )));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Memory Bank",
        Style::default()
            .fg(theme.text)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(vec![
        Span::styled("● ", Style::default().fg(theme.info)),
        Span::styled("Active · .omnicode/", Style::default().fg(theme.info)),
    ]));
    lines.push(Line::from(Span::styled(
        "Use /memory to manage",
        Style::default().fg(theme.text_muted),
    )));

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        format!(
            "▼ Omni Fusion ({} models)",
            state.models.len()
        ),
        Style::default()
            .fg(theme.text)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(Span::styled(
        trunc(&format!("Providers: {}", state.providers.len()), w),
        Style::default().fg(theme.text_muted),
    )));
    lines.push(Line::from(Span::styled(
        trunc(&format!("Efficiency: {eff}"), w),
        Style::default().fg(theme.text_muted),
    )));
    lines.push(Line::from(Span::styled(
        trunc(&format!("Balanced: {bal}"), w),
        Style::default().fg(theme.text_muted),
    )));
    lines.push(Line::from(Span::styled(
        trunc(&format!("Intelligence: {intel}"), w),
        Style::default().fg(theme.text_muted),
    )));

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "MCP",
        Style::default()
            .fg(theme.text)
            .add_modifier(Modifier::BOLD),
    )));
    if state.mcp_servers.is_empty() {
        lines.push(Line::from(Span::styled(
            "No servers configured",
            Style::default().fg(theme.text_muted),
        )));
    } else {
        for m in state.mcp_servers.iter().take(8) {
            let (dot_color, status_text) = match &m.status {
                McpStatusV2::Connected => (theme.success, "Connected"),
                McpStatusV2::Pending => (theme.warning, "Connecting"),
                McpStatusV2::Standby => (theme.text_muted, "Standby"),
                McpStatusV2::Disabled => (theme.text_dim, "Disabled"),
                McpStatusV2::Failed { .. } => (theme.error, "Error"),
            };
            let max_name = w.saturating_sub(status_text.len() + 4);
            lines.push(Line::from(vec![
                Span::styled("• ", Style::default().fg(dot_color)),
                Span::styled(
                    format!("{:<width$}", trunc(&m.name, max_name), width = max_name),
                    Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(" {status_text}"),
                    Style::default().fg(if matches!(m.status, McpStatusV2::Failed { .. }) {
                        theme.error
                    } else {
                        theme.text_muted
                    }),
                ),
            ]));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Customizations",
        Style::default()
            .fg(theme.text)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(Span::styled(
        format!(
            "Agents: {} · Skills: {} · Cmds: {}",
            counts.agents, counts.skills, counts.commands
        ),
        Style::default().fg(theme.text_muted),
    )));
    lines.push(Line::from(Span::styled(
        format!("Mods: {} · Hooks: {} · MCPs: {}", counts.mods, counts.hooks, counts.mcps),
        Style::default().fg(theme.text_muted),
    )));

    let content_h = inner.height.saturating_sub(2);
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme.bg_panel)),
        Rect::new(inner.x, inner.y, inner.width, content_h),
    );

    let footer_rect = Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            trunc(&state.location_label(), w),
            Style::default().fg(theme.text_muted),
        ))),
        footer_rect,
    );
}

fn draw_global_bar(frame: &mut Frame<'_>, area: Rect, state: &mut TuiState) {
    let theme = state.theme;
    frame.render_widget(
        Block::default().style(Style::default().bg(theme.bg_panel)),
        area,
    );

    let mut x = area.x + 1;
    let items: [(&str, &str, ClickAction); 5] = [
        ("Ctrl+P", "Commands", ClickAction::OpenDialog(Dialog::CommandPalette)),
        ("?", "Help", ClickAction::OpenDialog(Dialog::Help)),
        ("Ctrl+O", "Sessions", ClickAction::OpenDialog(Dialog::Sessions)),
        ("Ctrl+B", "Sidebar", ClickAction::ToggleSidebar),
        ("Shift+Tab", "Agents", ClickAction::CycleAgent),
    ];

    for (key, label, action) in items {
        let len = (key.len() + 1 + label.len()) as u16;
        if x + len + 24 >= area.right() {
            break;
        }
        let rect = Rect::new(x, area.y, len, 1);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    key,
                    Style::default()
                        .fg(theme.text)
                        .bg(theme.bg_panel)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(" {label}"),
                    Style::default().fg(theme.text_muted).bg(theme.bg_panel),
                ),
            ])),
            rect,
        );
        state.hit_regions.push(HitRegion { rect, action });
        x = x.saturating_add(len + 2);
    }

    let theme_label = format!("◆ {}", theme.name);
    let tw = theme_label.chars().count() as u16 + 1;
    let trect = Rect::new(area.right().saturating_sub(tw), area.y, tw, 1);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                "◆ ",
                Style::default()
                    .fg(theme.primary)
                    .bg(theme.bg_panel)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                theme.name,
                Style::default().fg(theme.text_muted).bg(theme.bg_panel),
            ),
        ]))
        .alignment(Alignment::Right),
        trect,
    );
    state.hit_regions.push(HitRegion {
        rect: trect,
        action: ClickAction::OpenDialog(Dialog::Themes),
    });
}

fn draw_autocomplete(
    frame: &mut Frame<'_>,
    anchor: Rect,
    items: &[crate::state::AutocompleteItem],
    state: &TuiState,
) {
    let theme = state.theme;
    let h = (items.len().min(10)) as u16;
    if anchor.y < h {
        return;
    }
    let area = Rect::new(anchor.x, anchor.y - h, anchor.width, h);
    frame.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::LEFT | Borders::RIGHT)
        .border_type(BorderType::Thick)
        .border_style(Style::default().fg(theme.border))
        .style(Style::default().bg(theme.bg_element));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let lines: Vec<Line<'static>> = items
        .iter()
        .enumerate()
        .take(inner.height as usize)
        .map(|(i, item)| {
            let active = i == state.autocomplete_idx;
            let bg = if active {
                tint(theme.bg_element, theme.primary, 0.25)
            } else {
                theme.bg_element
            };
            let fg = if active { theme.primary } else { theme.text };
            Line::from(vec![
                Span::styled(
                    if active { "▌ " } else { "  " },
                    Style::default().fg(theme.primary).bg(bg),
                ),
                Span::styled(
                    format!("{:<16}", item.label),
                    Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    trunc(&item.description, inner.width.saturating_sub(20) as usize),
                    Style::default().fg(theme.text_muted).bg(bg),
                ),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).style(Style::default().bg(theme.bg_element)), inner);
}

fn draw_dialog(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let theme = state.theme;
    let (pct_w, pct_h) = match state.dialog {
        Dialog::Diffs | Dialog::Logs | Dialog::Customizations { .. } | Dialog::Mcp => (82, 76),
        Dialog::Sessions | Dialog::Models | Dialog::Help | Dialog::Memory => (72, 70),
        _ => (62, 64),
    };
    let modal = centered_rect(pct_w, pct_h, area);
    frame.render_widget(Clear, modal);
    frame.render_widget(
        Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.border_active))
            .style(Style::default().bg(theme.bg_panel).fg(theme.text)),
        modal,
    );
    let inner = inset_rect(modal, 2, 1);
    if inner.height < 4 || inner.width < 16 {
        return;
    }

    let title = match &state.dialog {
        Dialog::CommandPalette => "Commands",
        Dialog::Sessions => "Sessions",
        Dialog::Agents => "Select Agent",
        Dialog::Models => "Select Model",
        Dialog::Themes => "Themes (Live Preview)",
        Dialog::Mcp => "MCP Servers",
        Dialog::Customizations { tab } => match tab {
            1 => "Customizations · Skills",
            2 => "Customizations · Mods & Plugins",
            3 => "Customizations · Hooks",
            4 => "Customizations · Commands",
            _ => "Customizations · All",
        },
        Dialog::Diffs => "Git Diff Viewer",
        Dialog::Logs => "Live Logs",
        Dialog::Status => "System Status",
        Dialog::Memory => "Memory Bank (.omnicode/)",
        Dialog::Help => "Help & Keybindings",
        Dialog::RenameSession { .. } => "Rename Session",
        Dialog::None => "",
    };

    // Header
    let header_rect = Rect::new(inner.x, inner.y, inner.width, 1);
    let hcols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(10), Constraint::Length(6)])
        .split(header_rect);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            title,
            Style::default()
                .fg(theme.text)
                .add_modifier(Modifier::BOLD),
        ))),
        hcols[0],
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "esc",
            Style::default().fg(theme.text_muted),
        )))
        .alignment(Alignment::Right),
        hcols[1],
    );

    let body_rect = Rect::new(
        inner.x,
        inner.y + 2,
        inner.width,
        inner.height.saturating_sub(4),
    );
    let footer_rect = Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1);
    let needle = state.dialog_search.to_ascii_lowercase();
    let max_rows = body_rect.height as usize;
    let w = body_rect.width as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut footer_hint = "↑/↓ move · Enter select · Esc close";

    match &state.dialog {
        Dialog::CommandPalette => {
            lines.push(search_line(&state.dialog_search, "Search commands...", &theme));
            lines.push(Line::from(""));
            let mut last_cat = "";
            for (i, item) in state.filtered_palette().into_iter().enumerate() {
                if item.category != last_cat {
                    last_cat = item.category;
                    lines.push(Line::from(Span::styled(
                        format!("  {last_cat}"),
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    )));
                }
                let active = i == state.dialog_idx;
                let bg = if active { theme.bg_element } else { theme.bg_panel };
                let left_w = w.saturating_sub(item.shortcut.len() + 4);
                lines.push(Line::from(vec![
                    Span::styled(
                        if active { "▌ " } else { "  " },
                        Style::default().fg(theme.primary).bg(bg),
                    ),
                    Span::styled(
                        format!("{:<width$}", trunc(item.title, left_w), width = left_w),
                        Style::default()
                            .fg(if active { theme.primary } else { theme.text })
                            .bg(bg)
                            .add_modifier(if active { Modifier::BOLD } else { Modifier::empty() }),
                    ),
                    Span::styled(
                        format!(" {} ", item.shortcut),
                        Style::default().fg(theme.text_muted).bg(bg),
                    ),
                ]));
            }
        }
        Dialog::Sessions => {
            lines.push(search_line(&state.dialog_search, "Search sessions...", &theme));
            lines.push(Line::from(""));
            let filtered: Vec<_> = state
                .sessions
                .iter()
                .filter(|s| {
                    let t = s.title.as_deref().unwrap_or("Session").to_ascii_lowercase();
                    needle.is_empty() || t.contains(&needle)
                })
                .collect();
            for (i, s) in filtered.iter().enumerate() {
                let active = i == state.dialog_idx;
                let is_curr = state.active_session_id.as_deref() == Some(s.id.as_str());
                let is_del = state.delete_confirm_id.as_deref() == Some(s.id.as_str());
                let bg = if active { theme.bg_element } else { theme.bg_panel };
                let marker = if active { "▌ " } else if is_curr { "● " } else { "  " };
                let pin = if state.pinned_sessions.iter().any(|p| p == &s.id) { "📌 " } else { "" };
                let t_owned = format!("{pin}{}", s.title.as_deref().unwrap_or("New Session"));
                let t = t_owned.as_str();
                let suffix = if is_del { " [press Ctrl+D again to DELETE]" } else { "" };
                lines.push(Line::from(vec![
                    Span::styled(
                        marker,
                        Style::default()
                            .fg(if is_del { theme.error } else { theme.primary })
                            .bg(bg),
                    ),
                    Span::styled(
                        format!("{}{}", trunc(t, w.saturating_sub(36)), suffix),
                        Style::default()
                            .fg(if is_del { theme.error } else if active { theme.primary } else { theme.text })
                            .bg(bg),
                    ),
                ]));
            }
            footer_hint = "Enter open · Ctrl+N new · Ctrl+R rename · /pin fixar · Ctrl+D delete (2x)";
        }
        Dialog::Agents => {
            lines.push(search_line(&state.dialog_search, "Filter agents...", &theme));
            lines.push(Line::from(""));
            let filtered: Vec<_> = state
                .agents
                .iter()
                .filter(|a| {
                    needle.is_empty()
                        || a.id.to_ascii_lowercase().contains(&needle)
                        || a.name.to_ascii_lowercase().contains(&needle)
                })
                .skip(state.dialog_scroll)
                .take(max_rows.saturating_sub(2))
                .collect();
            for (i, a) in filtered.iter().enumerate() {
                let global_i = i + state.dialog_scroll;
                let active = global_i == state.dialog_idx;
                let curr = a.id == state.agent_id;
                let bg = if active { theme.bg_element } else { theme.bg_panel };
                lines.push(Line::from(vec![
                    Span::styled(
                        if active { "▌ " } else if curr { "● " } else { "  " },
                        Style::default().fg(theme.primary).bg(bg),
                    ),
                    Span::styled(
                        format!("{:<22}", trunc(&a.id, 21)),
                        Style::default().fg(if active { theme.primary } else { theme.text }).bg(bg),
                    ),
                    Span::styled(
                        trunc(&a.name, w.saturating_sub(26)),
                        Style::default().fg(theme.text_muted).bg(bg),
                    ),
                ]));
            }
        }
        Dialog::Models => {
            lines.push(search_line(&state.dialog_search, "Search models...", &theme));
            lines.push(Line::from(""));
            let filtered: Vec<_> = state
                .models
                .iter()
                .filter(|m| {
                    needle.is_empty()
                        || m.id.to_ascii_lowercase().contains(&needle)
                        || m.provider_id.to_ascii_lowercase().contains(&needle)
                        || m.name.to_ascii_lowercase().contains(&needle)
                })
                .skip(state.dialog_scroll)
                .take(max_rows.saturating_sub(2))
                .collect();
            for (i, m) in filtered.iter().enumerate() {
                let global_i = i + state.dialog_scroll;
                let active = global_i == state.dialog_idx;
                let curr = m.id == state.model.id && m.provider_id == state.model.provider_id;
                let bg = if active { theme.bg_element } else { theme.bg_panel };
                lines.push(Line::from(vec![
                    Span::styled(
                        if active { "▌ " } else if curr { "● " } else { "  " },
                        Style::default().fg(theme.primary).bg(bg),
                    ),
                    Span::styled(
                        format!("{:<32}", trunc(&m.name, 31)),
                        Style::default().fg(if active { theme.primary } else { theme.text }).bg(bg),
                    ),
                    Span::styled(
                        trunc(&m.provider_id, w.saturating_sub(36)),
                        Style::default().fg(theme.text_muted).bg(bg),
                    ),
                ]));
            }
        }
        Dialog::Themes => {
            let mut last_cat = "";
            for (i, t) in all_themes().iter().enumerate() {
                if t.category != last_cat {
                    last_cat = t.category;
                    let header = if last_cat == OFFICIAL_CATEGORY {
                        format!("  ★ {last_cat}")
                    } else {
                        format!("  ◆ {CLASSIC_CATEGORY}")
                    };
                    lines.push(Line::from(Span::styled(
                        header,
                        Style::default()
                            .fg(theme.accent)
                            .add_modifier(Modifier::BOLD),
                    )));
                }
                let active = i == state.dialog_idx;
                let bg = if active { theme.bg_element } else { theme.bg_panel };
                lines.push(Line::from(vec![
                    Span::styled(
                        if active { "▌ " } else { "  " },
                        Style::default().fg(theme.primary).bg(bg),
                    ),
                    Span::styled("■ ", Style::default().fg(t.primary).bg(bg)),
                    Span::styled("■ ", Style::default().fg(t.secondary).bg(bg)),
                    Span::styled("■ ", Style::default().fg(t.accent).bg(bg)),
                    Span::styled(
                        format!(" {}", t.name),
                        Style::default()
                            .fg(if active { theme.primary } else { theme.text })
                            .bg(bg)
                            .add_modifier(if active { Modifier::BOLD } else { Modifier::empty() }),
                    ),
                ]));
            }
            footer_hint = "↑/↓ preview live · Enter apply · Esc revert";
        }
        Dialog::Mcp => {
            for (i, m) in state.mcp_servers.iter().enumerate() {
                let active = i == state.dialog_idx;
                let bg = if active { theme.bg_element } else { theme.bg_panel };
                let (dot_color, status_text) = match &m.status {
                    McpStatusV2::Connected => (theme.success, "Connected ✓"),
                    McpStatusV2::Pending => (theme.warning, "Connecting …"),
                    McpStatusV2::Standby => (theme.text_muted, "Standby"),
                    McpStatusV2::Disabled => (theme.text_dim, "Disabled ○"),
                    McpStatusV2::Failed { .. } => (theme.error, "Failed !"),
                };
                lines.push(Line::from(vec![
                    Span::styled(
                        if active { "▌ " } else { "  " },
                        Style::default().fg(theme.primary).bg(bg),
                    ),
                    Span::styled("• ", Style::default().fg(dot_color).bg(bg)),
                    Span::styled(
                        format!("{:<26}", trunc(&m.name, 25)),
                        Style::default().fg(theme.text).bg(bg).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(status_text, Style::default().fg(dot_color).bg(bg)),
                ]));
            }
            if lines.is_empty() {
                lines.push(Line::from(Span::styled(
                    "  No MCP servers configured.",
                    Style::default().fg(theme.text_muted),
                )));
            }
            footer_hint = "Space connect/disconnect · Esc close";
        }
        Dialog::Customizations { tab } => {
            let tabs = ["All", "Skills", "Mods", "Hooks", "Commands"];
            let tab_spans: Vec<Span<'static>> = tabs
                .iter()
                .enumerate()
                .flat_map(|(i, label)| {
                    let style = if i == *tab {
                        Style::default()
                            .fg(theme.bg)
                            .bg(theme.primary)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(theme.text_muted).bg(theme.bg_element)
                    };
                    vec![Span::styled(format!(" {label} "), style), Span::raw(" ")]
                })
                .collect();
            lines.push(Line::from(tab_spans));
            lines.push(Line::from(""));
            if *tab == 4 {
                for c in state.commands.iter().skip(state.dialog_scroll).take(max_rows.saturating_sub(2)) {
                    lines.push(Line::from(vec![
                        Span::styled(format!("  /{:<18}", c.name), Style::default().fg(theme.primary)),
                        Span::styled(
                            trunc(c.description.as_deref().unwrap_or(""), w.saturating_sub(22)),
                            Style::default().fg(theme.text_muted),
                        ),
                    ]));
                }
            } else {
                for s in state
                    .skills
                    .iter()
                    .filter(|s| {
                        let p = s.path.replace('\\', "/").to_ascii_lowercase();
                        let n = s.name.to_ascii_lowercase();
                        match tab {
                            1 => !p.contains("/hooks/") && !p.contains("/mods/") && !n.starts_with("hook-") && !n.starts_with("mod-"),
                            2 => p.contains("/mods/") || p.contains("/plugins/") || n.starts_with("mod-"),
                            3 => p.contains("/hooks/") || n.starts_with("hook-"),
                            _ => true,
                        }
                    })
                    .skip(state.dialog_scroll)
                    .take(max_rows.saturating_sub(2))
                {
                    lines.push(Line::from(vec![
                        Span::styled(format!("  {:<26}", trunc(&s.name, 25)), Style::default().fg(theme.text)),
                        Span::styled(
                            trunc(s.description.as_deref().unwrap_or(""), w.saturating_sub(30)),
                            Style::default().fg(theme.text_muted),
                        ),
                    ]));
                }
            }
            footer_hint = "Tab switch category · ↑/↓ scroll · Esc close";
        }
        Dialog::Diffs => {
            for l in state.diff_lines.iter().skip(state.dialog_scroll).take(max_rows) {
                lines.push(render_diff_line(l, &theme));
            }
            if lines.is_empty() {
                lines.push(Line::from(Span::styled(
                    "  No uncommitted changes.",
                    Style::default().fg(theme.text_muted),
                )));
            }
            footer_hint = "↑/↓ / PgUp/PgDn scroll · Esc close";
        }
        Dialog::Logs => {
            for l in state.log_lines.iter().skip(state.dialog_scroll).take(max_rows) {
                let color = if l.contains("level=ERROR") {
                    theme.error
                } else if l.contains("level=WARN") {
                    theme.warning
                } else if l.contains("level=DEBUG") {
                    theme.text_dim
                } else {
                    theme.text
                };
                lines.push(Line::from(Span::styled(
                    trunc(l, w),
                    Style::default().fg(color),
                )));
            }
            footer_hint = "R refresh · ↑/↓ scroll · Esc close";
        }
        Dialog::Status => {
            let counts = state.ecosystem_counts();
            let (conn, fail) = state.mcp_summary();
            lines.push(Line::from(Span::styled(
                format!("Connection:  {}", state.connection_label),
                Style::default().fg(theme.success),
            )));
            lines.push(Line::from(Span::styled(
                format!("Version:     v{}", state.version),
                Style::default().fg(theme.text),
            )));
            lines.push(Line::from(Span::styled(
                format!("Directory:   {}", state.location_label()),
                Style::default().fg(theme.text_muted),
            )));
            lines.push(Line::from(Span::styled(
                format!("Theme:       {}", theme.name),
                Style::default().fg(theme.primary),
            )));
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                format!(
                    "Agents: {}  ·  Skills: {}  ·  Mods: {}  ·  Hooks: {}  ·  Commands: {}",
                    counts.agents, counts.skills, counts.mods, counts.hooks, counts.commands
                ),
                Style::default().fg(theme.text),
            )));
            lines.push(Line::from(Span::styled(
                format!("MCP: {conn} connected, {fail} failed ({} total)", counts.mcps),
                Style::default().fg(if fail > 0 { theme.error } else { theme.success }),
            )));
            lines.push(Line::from(""));
            for m in state.mcp_servers.iter().take(12) {
                lines.push(Line::from(Span::styled(
                    format!("  • {} — {:?}", m.name, m.status),
                    Style::default().fg(theme.text_muted),
                )));
            }
            footer_hint = "Esc close";
        }
        Dialog::Memory => {
            if state.memory_items.is_empty() {
                lines.push(Line::from(Span::styled(
                    "  No Memory Bank files found yet.",
                    Style::default().fg(theme.text_muted),
                )));
            } else {
                for (i, (name, content)) in state.memory_items.iter().enumerate() {
                    let active = i == state.dialog_idx;
                    let bg = if active { theme.bg_element } else { theme.bg_panel };
                    let first = content.lines().next().unwrap_or("");
                    lines.push(Line::from(vec![
                        Span::styled(
                            if active { "▌ " } else { "  " },
                            Style::default().fg(theme.primary).bg(bg),
                        ),
                        Span::styled(
                            format!("{:<24}", trunc(name, 23)),
                            Style::default().fg(theme.info).bg(bg).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            trunc(first, w.saturating_sub(28)),
                            Style::default().fg(theme.text_muted).bg(bg),
                        ),
                    ]));
                }
            }
            footer_hint = "↑/↓ browse · Esc close";
        }
        Dialog::Help => {
            let rows = [
                ("Ctrl+P / Ctrl+K", "Command Palette"),
                ("Ctrl+O", "Sessions list"),
                ("Ctrl+M", "Model picker"),
                ("Shift+Tab", "Cycle agent"),
                ("Ctrl+T", "Theme picker (live preview)"),
                ("Ctrl+B", "Toggle right sidebar"),
                ("Ctrl+D", "Git Diff viewer (when input empty)"),
                ("Ctrl+L", "Live logs viewer"),
                ("Ctrl+X <key>", "Leader: n=new l=sessions m=model a=agent t=theme c=compact u=undo s=status"),
                ("! at start", "Toggle shell mode"),
                ("/ at start", "Slash commands autocomplete"),
                ("@ anywhere", "Mention agent or skill"),
                ("Alt+K / U / D", "Review bar: Keep / Undo / Expand files"),
                ("Esc (2x busy)", "Interrupt running generation"),
                ("Ctrl+C / Ctrl+Q", "Clear input / Exit OnethyCode"),
                ("/templates", "Prompt pronto: bug|feature|review|explain|test|refactor"),
                ("/find <texto>", "Buscar em todas as sessões"),
                ("/pin", "Fixar sessão atual (primeira em /sessions)"),
                ("/auto", "AutoMode: modelo certo por complexidade"),
                ("/export", "Salvar conversa em Markdown"),
                ("/tips", "Dicas rápidas de uso"),
            ];
            for (k, v) in rows {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("  {k:<18}"),
                        Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(v, Style::default().fg(theme.text)),
                ]));
            }
            footer_hint = "Esc close";
        }
        Dialog::RenameSession { input, .. } => {
            lines.push(Line::from(Span::styled(
                "Enter new session title:",
                Style::default().fg(theme.text_muted),
            )));
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                Span::styled("> ", Style::default().fg(theme.primary)),
                Span::styled(input.clone(), Style::default().fg(theme.text)),
                Span::styled("▌", Style::default().fg(theme.primary)),
            ]));
            footer_hint = "Enter save · Esc cancel";
        }
        Dialog::None => {}
    }

    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .style(Style::default().bg(theme.bg_panel)),
        body_rect,
    );
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            footer_hint,
            Style::default().fg(theme.text_dim),
        ))),
        footer_rect,
    );
}

fn draw_toast(frame: &mut Frame<'_>, area: Rect, state: &TuiState) {
    let theme = state.theme;
    let Some(ref toast) = state.toast else {
        return;
    };
    let accent = match toast.kind {
        ToastKind::Info => theme.info,
        ToastKind::Success => theme.success,
        ToastKind::Warning => theme.warning,
        ToastKind::Error => theme.error,
    };
    let w = (toast.message.chars().count() + 6).min(60).min(area.width as usize) as u16;
    let rect = Rect::new(area.right().saturating_sub(w + 2), area.y + 1, w, 3.min(area.height));
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .borders(Borders::LEFT | Borders::RIGHT)
        .border_type(BorderType::Thick)
        .border_style(Style::default().fg(accent))
        .style(Style::default().bg(theme.bg_element));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!(" {}", trunc(&toast.message, inner.width.saturating_sub(2) as usize)),
            Style::default().fg(theme.text).bg(theme.bg_element),
        )))
        .style(Style::default().bg(theme.bg_element)),
        Rect::new(inner.x, inner.y + inner.height / 2, inner.width, 1),
    );
}

fn search_line(query: &str, placeholder: &str, theme: &Theme) -> Line<'static> {
    if query.is_empty() {
        Line::from(vec![
            Span::styled(" / ", Style::default().fg(theme.primary)),
            Span::styled(placeholder.to_string(), Style::default().fg(theme.text_dim)),
        ])
    } else {
        Line::from(vec![
            Span::styled(" / ", Style::default().fg(theme.primary)),
            Span::styled(query.to_string(), Style::default().fg(theme.text)),
            Span::styled("▌", Style::default().fg(theme.primary)),
        ])
    }
}

fn inset_rect(r: Rect, px: u16, py: u16) -> Rect {
    Rect::new(
        r.x.saturating_add(px),
        r.y.saturating_add(py),
        r.width.saturating_sub(px * 2),
        r.height.saturating_sub(py * 2),
    )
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

fn trunc(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    let cut: String = s.chars().take(max.saturating_sub(1)).collect();
    format!("{cut}…")
}

fn wrap_simple(text: &str, max_width: usize) -> Vec<String> {
    let w = max_width.max(8);
    let mut out = Vec::new();
    for line in text.lines() {
        let chars: Vec<char> = line.chars().collect();
        if chars.is_empty() {
            out.push(String::new());
            continue;
        }
        for chunk in chars.chunks(w) {
            out.push(chunk.iter().collect());
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}
