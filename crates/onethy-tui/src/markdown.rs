use crate::theme::Theme;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

pub fn render_markdown(
    text: &str,
    theme: &Theme,
    indent: &str,
    max_width: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut in_code = false;
    let mut code_lang = String::new();
    let content_width = max_width.saturating_sub(indent.chars().count()).max(16);

    for raw in text.lines() {
        let trimmed = raw.trim_start();
        if let Some(rest) = trimmed.strip_prefix("```") {
            if !in_code {
                in_code = true;
                code_lang = rest.trim().to_string();
                let label = if code_lang.is_empty() {
                    "code".to_string()
                } else {
                    code_lang.clone()
                };
                let bar_len = content_width.saturating_sub(label.len() + 3).max(4);
                lines.push(Line::from(vec![
                    Span::raw(indent.to_string()),
                    Span::styled(
                        format!("┌─ {label} {}", "─".repeat(bar_len)),
                        Style::default().fg(theme.border_active).bg(theme.bg_panel),
                    ),
                ]));
            } else {
                in_code = false;
                code_lang.clear();
                let bar_len = content_width.saturating_sub(1).max(4);
                lines.push(Line::from(vec![
                    Span::raw(indent.to_string()),
                    Span::styled(
                        format!("└{}", "─".repeat(bar_len)),
                        Style::default().fg(theme.border).bg(theme.bg_panel),
                    ),
                ]));
            }
            continue;
        }

        if in_code {
            let color = code_line_color(raw, theme);
            lines.push(Line::from(vec![
                Span::raw(indent.to_string()),
                Span::styled("│ ", Style::default().fg(theme.border).bg(theme.bg_panel)),
                Span::styled(
                    raw.to_string(),
                    Style::default().fg(color).bg(theme.bg_panel),
                ),
            ]));
            continue;
        }

        if is_hr(trimmed) {
            lines.push(Line::from(vec![
                Span::raw(indent.to_string()),
                Span::styled(
                    "─".repeat(content_width.min(60)),
                    Style::default().fg(theme.border),
                ),
            ]));
            continue;
        }

        if let Some(heading) = strip_heading(trimmed) {
            for wrapped in wrap_text(heading, content_width) {
                lines.push(Line::from(vec![
                    Span::raw(indent.to_string()),
                    Span::styled(
                        wrapped,
                        Style::default()
                            .fg(theme.md_heading)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]));
            }
            continue;
        }

        if let Some(quote) = trimmed.strip_prefix("> ") {
            for wrapped in wrap_text(quote, content_width.saturating_sub(2).max(12)) {
                let mut spans = vec![
                    Span::raw(indent.to_string()),
                    Span::styled("┃ ", Style::default().fg(theme.border_active)),
                ];
                spans.extend(parse_inline(&wrapped, theme, theme.md_quote));
                lines.push(Line::from(spans));
            }
            continue;
        }

        if let Some(bullet) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            let lead_spaces = raw.len().saturating_sub(trimmed.len()).min(8);
            let pad = " ".repeat(lead_spaces);
            let sub_width = content_width.saturating_sub(lead_spaces + 2).max(12);
            for (idx, wrapped) in wrap_text(bullet, sub_width).into_iter().enumerate() {
                let mut spans = vec![Span::raw(format!("{indent}{pad}"))];
                if idx == 0 {
                    spans.push(Span::styled("• ", Style::default().fg(theme.primary)));
                } else {
                    spans.push(Span::raw("  "));
                }
                spans.extend(parse_inline(&wrapped, theme, theme.text));
                lines.push(Line::from(spans));
            }
            continue;
        }

        if let Some((num, rest)) = strip_numbered(trimmed) {
            let prefix = format!("{num}. ");
            let sub_width = content_width.saturating_sub(prefix.len()).max(12);
            for (idx, wrapped) in wrap_text(rest, sub_width).into_iter().enumerate() {
                let mut spans = vec![Span::raw(indent.to_string())];
                if idx == 0 {
                    spans.push(Span::styled(
                        prefix.clone(),
                        Style::default().fg(theme.secondary),
                    ));
                } else {
                    spans.push(Span::raw(" ".repeat(prefix.len())));
                }
                spans.extend(parse_inline(&wrapped, theme, theme.text));
                lines.push(Line::from(spans));
            }
            continue;
        }

        if raw.trim().is_empty() {
            lines.push(Line::from(""));
            continue;
        }

        for wrapped in wrap_text(raw, content_width) {
            let mut spans = vec![Span::raw(indent.to_string())];
            spans.extend(parse_inline(&wrapped, theme, theme.text));
            lines.push(Line::from(spans));
        }
    }

    lines
}

pub fn render_diff_line(line: &str, theme: &Theme) -> Line<'static> {
    if line.starts_with("+++") || line.starts_with("---") || line.starts_with("===") {
        return Line::from(Span::styled(
            line.to_string(),
            Style::default()
                .fg(theme.primary)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if line.starts_with("@@") {
        return Line::from(Span::styled(
            line.to_string(),
            Style::default().fg(theme.diff_hunk),
        ));
    }
    if line.starts_with('+') {
        return Line::from(Span::styled(
            line.to_string(),
            Style::default()
                .fg(theme.diff_added)
                .bg(theme.diff_added_bg),
        ));
    }
    if line.starts_with('-') {
        return Line::from(Span::styled(
            line.to_string(),
            Style::default()
                .fg(theme.diff_removed)
                .bg(theme.diff_removed_bg),
        ));
    }
    Line::from(Span::styled(
        line.to_string(),
        Style::default().fg(theme.text_muted),
    ))
}

fn code_line_color(line: &str, theme: &Theme) -> ratatui::style::Color {
    let t = line.trim_start();
    if t.starts_with("//") || t.starts_with('#') || t.starts_with("/*") || t.starts_with("--") {
        return theme.text_dim;
    }
    if t.starts_with("fn ")
        || t.starts_with("pub ")
        || t.starts_with("struct ")
        || t.starts_with("enum ")
        || t.starts_with("impl ")
        || t.starts_with("use ")
        || t.starts_with("let ")
        || t.starts_with("const ")
        || t.starts_with("function ")
        || t.starts_with("export ")
        || t.starts_with("import ")
        || t.starts_with("return ")
        || t.starts_with("def ")
        || t.starts_with("class ")
    {
        return theme.accent;
    }
    theme.text
}

fn is_hr(s: &str) -> bool {
    let t = s.trim();
    if t.len() < 3 {
        return false;
    }
    t.chars().all(|c| c == '-' || c == ' ')
        && t.chars().filter(|c| *c == '-').count() >= 3
        || t.chars().all(|c| c == '*' || c == ' ')
            && t.chars().filter(|c| *c == '*').count() >= 3
}

fn strip_heading(s: &str) -> Option<&str> {
    let hashes = s.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        let rest = &s[hashes..];
        if let Some(after_space) = rest.strip_prefix(' ') {
            return Some(after_space.trim());
        }
    }
    None
}

fn strip_numbered(s: &str) -> Option<(&str, &str)> {
    let digits = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let rest = s.get(digits..)?;
    let after = rest.strip_prefix(". ")?;
    Some((&s[..digits], after))
}

fn parse_inline(text: &str, theme: &Theme, base_color: ratatui::style::Color) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut buf = String::new();
    let mut i = 0;

    let flush = |buf: &mut String, spans: &mut Vec<Span<'static>>| {
        if !buf.is_empty() {
            spans.push(Span::styled(
                std::mem::take(buf),
                Style::default().fg(base_color),
            ));
        }
    };

    while i < chars.len() {
        // Inline code: `...`
        if chars[i] == '`' {
            if let Some(end) = chars[i + 1..].iter().position(|&c| c == '`') {
                flush(&mut buf, &mut spans);
                let code: String = chars[i + 1..i + 1 + end].iter().collect();
                spans.push(Span::styled(
                    format!(" {code} "),
                    Style::default().fg(theme.md_code).bg(theme.bg_element),
                ));
                i = i + 2 + end;
                continue;
            }
        }
        // Bold: **...**
        if i + 1 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' {
            if let Some(end) = find_pair(&chars, i + 2, '*') {
                flush(&mut buf, &mut spans);
                let bold: String = chars[i + 2..end].iter().collect();
                spans.push(Span::styled(
                    bold,
                    Style::default()
                        .fg(theme.md_strong)
                        .add_modifier(Modifier::BOLD),
                ));
                i = end + 2;
                continue;
            }
        }
        // Italic: *...*
        if chars[i] == '*' {
            if let Some(end) = chars[i + 1..].iter().position(|&c| c == '*') {
                if end > 0 {
                    flush(&mut buf, &mut spans);
                    let emph: String = chars[i + 1..i + 1 + end].iter().collect();
                    spans.push(Span::styled(
                        emph,
                        Style::default()
                            .fg(theme.md_emph)
                            .add_modifier(Modifier::ITALIC),
                    ));
                    i = i + 2 + end;
                    continue;
                }
            }
        }
        buf.push(chars[i]);
        i += 1;
    }

    flush(&mut buf, &mut spans);
    spans
}

fn find_pair(chars: &[char], start: usize, ch: char) -> Option<usize> {
    let mut i = start;
    while i + 1 < chars.len() {
        if chars[i] == ch && chars[i + 1] == ch {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn wrap_text(text: &str, max_width: usize) -> Vec<String> {
    let width = max_width.max(8);
    if text.chars().count() <= width {
        return vec![text.to_string()];
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_len = 0;

    for word in text.split_whitespace() {
        let wlen = word.chars().count();
        if cur.is_empty() {
            cur.push_str(word);
            cur_len = wlen;
        } else if cur_len + 1 + wlen <= width {
            cur.push(' ');
            cur.push_str(word);
            cur_len += 1 + wlen;
        } else {
            out.push(std::mem::take(&mut cur));
            cur.push_str(word);
            cur_len = wlen;
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}
