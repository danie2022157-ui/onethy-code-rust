use crate::theme::{hex, tint, Theme};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

const CYBER_PALETTE: [Color; 10] = [
    hex(0x00F5FF), // O - Cyan
    hex(0x00D2FF), // N - Sky Cyan
    hex(0x38BDF8), // E - Cyan Blue
    hex(0x6366F1), // T - Indigo
    hex(0x8B5CF6), // H - Purple Neon
    hex(0xA855F7), // Y - Violet Neon
    hex(0xC084FC), // C - Light Violet
    hex(0xD946EF), // O - Magenta
    hex(0xEC4899), // D - Pink
    hex(0xF43F5E), // E - Rose Neon
];

const CYBER_BEVEL: [Color; 10] = [
    hex(0x0891B2),
    hex(0x0284C7),
    hex(0x0369A1),
    hex(0x4338CA),
    hex(0x6D28D9),
    hex(0x7E22CE),
    hex(0x9333EA),
    hex(0xA21CAF),
    hex(0xBE123C),
    hex(0xE11D48),
];

const BIG_LOGO: [[&str; 6]; 10] = [
    [
        " ██████╗ ",
        "██╔═══██╗",
        "██║   ██║",
        "██║   ██║",
        "╚██████╔╝",
        " ╚═════╝ ",
    ],
    [
        "███╗   ██╗",
        "████╗  ██║",
        "██╔██╗ ██║",
        "██║╚██╗██║",
        "██║ ╚████║",
        "╚═╝  ╚═══╝",
    ],
    [
        "███████╗",
        "██╔════╝",
        "█████╗  ",
        "██╔══╝  ",
        "███████╗",
        "╚══════╝",
    ],
    [
        "████████╗",
        "╚══██╔══╝",
        "   ██║   ",
        "   ██║   ",
        "   ██║   ",
        "   ╚═╝   ",
    ],
    [
        "██╗  ██╗",
        "██║  ██║",
        "███████║",
        "██╔══██║",
        "██║  ██║",
        "╚═╝  ╚═╝",
    ],
    [
        "██╗   ██╗",
        "╚██╗ ██╔╝",
        " ╚████╔╝ ",
        "  ╚██╔╝  ",
        "   ██║   ",
        "   ╚═╝   ",
    ],
    [
        " ██████╗",
        "██╔════╝",
        "██║     ",
        "██║     ",
        "╚██████╗",
        " ╚═════╝",
    ],
    [
        " ██████╗ ",
        "██╔═══██╗",
        "██║   ██║",
        "██║   ██║",
        "╚██████╔╝",
        " ╚═════╝ ",
    ],
    [
        "██████╗ ",
        "██╔══██╗",
        "██║  ██║",
        "██║  ██║",
        "██████╔╝",
        "╚═════╝ ",
    ],
    [
        "███████╗",
        "██╔════╝",
        "█████╗  ",
        "██╔══╝  ",
        "███████╗",
        "╚══════╝",
    ],
];

const GLITCH_GLYPHS: [(&str, &str); 6] = [
    ("  ───  ── ─   ", "   ─ ──  ───  "),
    ("    ─  ─── ─  ", "  ─ ───  ─    "),
    ("  ──── ─ ──   ", "   ── ─ ────  "),
    ("   ── ──── ─  ", "  ─ ──── ──   "),
    ("  ─── ─ ─     ", "     ─ ─ ───  "),
    ("  ──   ─── ─  ", "  ─ ───   ──  "),
];

const COMPACT_LETTERS: [[&str; 4]; 10] = [
    ["    ", "█▀▀█", "█__█", "▀▀▀▀"], // o
    ["    ", "█▀▀▄", "█__█", "▀~~▀"], // n
    ["    ", "█▀▀█", "█^^^", "▀▀▀▀"], // e
    ["   ", "▀█▀", " █ ", " ▀▀"],     // t
    ["    ", "█__█", "█▀▀█", "▀~~▀"], // h
    ["    ", "█__█", "▀▀█ ", " ▀▀ "], // y
    ["    ", "█▀▀▀", "█___", "▀▀▀▀"], // c
    ["    ", "█▀▀█", "█__█", "▀▀▀▀"], // o
    ["   ▄", "█▀▀█", "█__█", "▀▀▀▀"], // d
    ["    ", "█▀▀█", "█^^^", "▀▀▀▀"], // e
];

const GO_RIGHT: [&str; 3] = ["█▀▀█", "█__█", "▀▀▀▀"];

fn push_compact_line(spans: &mut Vec<Span<'static>>, line: &str, fg: Color, bg: Color) {
    let shadow = tint(bg, fg, 0.28);
    let bold = Modifier::BOLD;
    for ch in line.chars() {
        let span = match ch {
            '_' => Span::styled(" ", Style::default().fg(fg).bg(shadow).add_modifier(bold)),
            '^' => Span::styled("▀", Style::default().fg(fg).bg(shadow).add_modifier(bold)),
            '~' => Span::styled("▀", Style::default().fg(shadow)),
            ',' => Span::styled("▄", Style::default().fg(shadow)),
            c => Span::styled(c.to_string(), Style::default().fg(fg).add_modifier(bold)),
        };
        spans.push(span);
    }
}

fn push_big_segment(spans: &mut Vec<Span<'static>>, seg: &str, fg: Color, bevel: Color) {
    for ch in seg.chars() {
        let span = match ch {
            '█' => Span::styled("█", Style::default().fg(fg).add_modifier(Modifier::BOLD)),
            ' ' => Span::styled(" ", Style::default().fg(fg)),
            c => Span::styled(c.to_string(), Style::default().fg(bevel).add_modifier(Modifier::BOLD)),
        };
        spans.push(span);
    }
}

fn moon_lines() -> Vec<Line<'static>> {
    let arc = hex(0x38BDF8);
    let white = hex(0xFFFFFF);
    let violet = hex(0xA855F7);
    let indigo = hex(0x818CF8);
    let star = hex(0x49329E);
    let cyan = hex(0x00D2FF);
    let magenta = hex(0xD946EF);
    let b = Modifier::BOLD;

    vec![
        Line::from(vec![
            Span::styled("                      . · ´ ¯ ¯ ", Style::default().fg(arc)),
            Span::styled("▄▄", Style::default().fg(white).add_modifier(b)),
            Span::styled(" ` · .                      ", Style::default().fg(arc)),
        ]),
        Line::from(vec![
            Span::styled("                  . · ´ ", Style::default().fg(arc)),
            Span::styled("▄███", Style::default().fg(white).add_modifier(b)),
            Span::styled("▀", Style::default().fg(violet).add_modifier(b)),
            Span::styled("   °  ·", Style::default().fg(star)),
            Span::styled(" ` · .                  ", Style::default().fg(arc)),
        ]),
        Line::from(vec![
            Span::styled("               . · ´ ", Style::default().fg(arc)),
            Span::styled("▄████", Style::default().fg(white).add_modifier(b)),
            Span::styled("▀", Style::default().fg(violet).add_modifier(b)),
            Span::styled("      ·  *  ", Style::default().fg(star)),
            Span::styled("` · .                ", Style::default().fg(arc)),
        ]),
        Line::from(vec![
            Span::styled("             . ´  ", Style::default().fg(arc)),
            Span::styled("▄████", Style::default().fg(white).add_modifier(b)),
            Span::styled("▀", Style::default().fg(violet).add_modifier(b)),
            Span::styled("   *      ·      ", Style::default().fg(star)),
            Span::styled("` .              ", Style::default().fg(arc)),
        ]),
        Line::from(vec![
            Span::styled("  ─── ─ ──   ", Style::default().fg(cyan).add_modifier(b)),
            Span::styled("/   ", Style::default().fg(arc)),
            Span::styled("▄████", Style::default().fg(white).add_modifier(b)),
            Span::styled("▀", Style::default().fg(violet).add_modifier(b)),
            Span::styled("                   ", Style::default().fg(star)),
            Span::styled("\\", Style::default().fg(arc)),
            Span::styled("   ── ─── ──  ", Style::default().fg(magenta).add_modifier(b)),
        ]),
        Line::from(vec![
            Span::styled("           /   ", Style::default().fg(arc)),
            Span::styled("█████", Style::default().fg(white).add_modifier(b)),
            Span::styled("▌", Style::default().fg(indigo).add_modifier(b)),
            Span::styled("                      ", Style::default().fg(star)),
            Span::styled("\\           ", Style::default().fg(arc)),
        ]),
        Line::from(vec![
            Span::styled("          │   ", Style::default().fg(arc)),
            Span::styled("█████", Style::default().fg(white).add_modifier(b)),
            Span::styled("▌", Style::default().fg(indigo).add_modifier(b)),
            Span::styled("      ·  °              ", Style::default().fg(star)),
            Span::styled("│          ", Style::default().fg(arc)),
        ]),
    ]
}

fn subtitle_line() -> Line<'static> {
    let b = Modifier::BOLD;
    Line::from(vec![
        Span::styled("◇ ", Style::default().fg(hex(0xD946EF)).add_modifier(b)),
        Span::styled(
            "ORQUESTRADOR MULTI-AGENTE IA",
            Style::default().fg(hex(0xA855F7)).add_modifier(b),
        ),
        Span::styled(" ◇ ", Style::default().fg(hex(0x00F5FF)).add_modifier(b)),
        Span::styled(
            "ONETHY FUSION",
            Style::default().fg(hex(0x00D2FF)).add_modifier(b),
        ),
        Span::styled(" ◇ ", Style::default().fg(hex(0xD946EF)).add_modifier(b)),
        Span::styled(
            "ONETHY BUS ATIVO",
            Style::default().fg(hex(0x00F5FF)).add_modifier(b),
        ),
        Span::styled(" ◇", Style::default().fg(hex(0xA855F7)).add_modifier(b)),
    ])
}

pub fn render_logo_lines(width: u16, height: u16, theme: &Theme) -> Vec<Line<'static>> {
    if height < 12 {
        return Vec::new();
    }

    if width < 22 {
        return GO_RIGHT
            .iter()
            .enumerate()
            .map(|(idx, line)| {
                let mut spans = Vec::new();
                push_compact_line(&mut spans, line, CYBER_PALETTE[idx], theme.bg);
                Line::from(spans)
            })
            .collect();
    }

    if width < 44 {
        let mut lines = Vec::new();
        for row_idx in 1..4 {
            let mut spans = Vec::new();
            for (li, letter) in COMPACT_LETTERS.iter().take(4).enumerate() {
                if li > 0 {
                    spans.push(Span::raw(" "));
                }
                push_compact_line(&mut spans, letter[row_idx], CYBER_PALETTE[li], theme.bg);
            }
            lines.push(Line::from(spans));
        }
        for row_idx in 0..4 {
            let mut spans = Vec::new();
            for (li, letter) in COMPACT_LETTERS.iter().skip(4).enumerate() {
                if li > 0 {
                    spans.push(Span::raw(" "));
                }
                push_compact_line(
                    &mut spans,
                    letter[row_idx],
                    CYBER_PALETTE[(li + 4) % CYBER_PALETTE.len()],
                    theme.bg,
                );
            }
            lines.push(Line::from(spans));
        }
        return lines;
    }

    if width < 78 || height < 22 {
        let mut lines = Vec::new();
        for row_idx in 0..4 {
            let mut spans = Vec::new();
            for (li, letter) in COMPACT_LETTERS.iter().enumerate() {
                if li > 0 {
                    spans.push(Span::raw(" "));
                }
                push_compact_line(&mut spans, letter[row_idx], CYBER_PALETTE[li], theme.bg);
            }
            lines.push(Line::from(spans));
        }
        return lines;
    }

    let mut lines = Vec::new();
    if height >= 28 {
        lines.extend(moon_lines());
    }

    let show_glitch = width >= 118;
    for (row_idx, (left_g, right_g)) in GLITCH_GLYPHS.iter().enumerate() {
        let mut spans = Vec::new();
        if show_glitch {
            spans.push(Span::styled(
                (*left_g).to_string(),
                Style::default()
                    .fg(hex(0x00D2FF))
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw(" "));
        }
        for (li, letter) in BIG_LOGO.iter().enumerate() {
            if li > 0 && width >= 98 {
                spans.push(Span::raw(" "));
            }
            push_big_segment(&mut spans, letter[row_idx], CYBER_PALETTE[li], CYBER_BEVEL[li]);
        }
        if show_glitch {
            spans.push(Span::raw(" "));
            spans.push(Span::styled(
                (*right_g).to_string(),
                Style::default()
                    .fg(hex(0xD946EF))
                    .add_modifier(Modifier::BOLD),
            ));
        }
        lines.push(Line::from(spans));
    }

    if height >= 22 {
        lines.push(Line::from(""));
        lines.push(subtitle_line());
    }

    lines
}
