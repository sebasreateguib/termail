//! Panel de lectura: cabecera del correo, cuerpo (texto, HTML, imágenes) y
//! adjuntos.

use ratatui::Frame;
use ratatui::layout::{Alignment, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState};

use super::{image, logo, panel, text};
use crate::app::{App, Focus};
use jiff::ZonedDateTime;

use crate::dates;
use crate::model::{Block, Email, Folder};
use crate::sync::TextNote;
use super::splash::SPINNER;
use crate::theme::*;

pub fn draw(frame: &mut Frame, area: Rect, app: &mut App) {
    let focused = app.focus == Focus::Reader;
    let visible = app.visible();
    let position = if visible.is_empty() {
        String::new()
    } else {
        format!(" {} of {} ", app.list_idx + 1, visible.len())
    };
    let block = panel("Reader", focused)
        .title_top(Line::from(Span::styled(position, Style::new().fg(MUTED))).right_aligned());
    let inner = block.inner(area).inner(Margin::new(1, 0));
    frame.render_widget(block, area);

    let Some(email) = app.current() else {
        draw_empty(frame, inner);
        return;
    };

    let lines = build(email, &app.now, app.text_note(email), inner.width as usize, app.frame);
    let content_h = lines.len();
    let view_h = inner.height as usize;

    app.reader_max_scroll = content_h.saturating_sub(view_h) as u16;
    app.reader_scroll = app.reader_scroll.min(app.reader_max_scroll);

    frame.render_widget(Paragraph::new(lines).scroll((app.reader_scroll, 0)), inner);

    if content_h > view_h {
        let mut state = ScrollbarState::new(app.reader_max_scroll as usize).position(app.reader_scroll as usize);
        let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None)
            .track_symbol(Some("│"))
            .track_style(Style::new().fg(BORDER))
            .thumb_symbol("┃")
            .thumb_style(Style::new().fg(if focused { ACCENT } else { MUTED }));
        frame.render_stateful_widget(bar, area.inner(Margin::new(0, 1)), &mut state);
    }
}

/// Sin correo que mostrar: el logo y una pista de qué hacer.
fn draw_empty(frame: &mut Frame, area: Rect) {
    let mut lines = if area.width >= logo::width(&logo::BIG) + 2 && area.height >= 14 {
        logo::render(&logo::BIG)
    } else if area.width >= logo::width(&logo::SMALL) + 2 && area.height >= 9 {
        logo::render(&logo::SMALL)
    } else {
        vec![]
    };
    let key = Style::new().fg(ACCENT).add_modifier(Modifier::BOLD);
    let muted = Style::new().fg(MUTED);
    lines.extend([
        Line::raw(""),
        Line::from(Span::styled("There is no email to show", Style::new().fg(SUBTEXT))),
        Line::from(vec![
            Span::styled("h", key),
            Span::styled(" pick another folder   ", muted),
            Span::styled("/", key),
            Span::styled(" search   ", muted),
            Span::styled("c", key),
            Span::styled(" compose", muted),
        ]),
    ]);
    let h = (lines.len() as u16).min(area.height);
    let y = area.y + area.height.saturating_sub(h) / 2;
    frame.render_widget(
        Paragraph::new(lines).alignment(Alignment::Center),
        Rect::new(area.x, y, area.width, h),
    );
}

/// Convierte el correo en líneas listas para dibujar, a un ancho dado.
fn build(e: &Email, now: &ZonedDateTime, note: Option<TextNote>, w: usize, frame: u64) -> Vec<Line<'static>> {
    let date_text = dates::long(e.received_at, now);
    let mut out: Vec<Line<'static>> = Vec::new();
    let blank = || Line::raw("");

    // ── Cabecera ────────────────────────────────────────────────────────
    out.push(blank());
    for l in text::wrap(&e.subject, w) {
        out.push(Line::from(Span::styled(l, Style::new().fg(TEXT).add_modifier(Modifier::BOLD))));
    }
    out.push(blank());

    let initials: String = e
        .from
        .split_whitespace()
        .filter_map(|p| p.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase();
    let avatar = Span::styled(
        format!(" {initials:<2} "),
        Style::new().fg(BG).bg(avatar_color(&e.from)).add_modifier(Modifier::BOLD),
    );
    let mut left = vec![avatar, Span::raw("  "), Span::styled(e.from.to_string(), Style::new().fg(TEXT).add_modifier(Modifier::BOLD))];
    let date = Span::styled(date_text.clone(), Style::new().fg(MUTED));
    let addr = format!("  <{}>", e.addr);
    if text::width(&e.from) + text::width(&addr) + text::width(&date_text) + 8 < w {
        left.push(Span::styled(addr.clone(), Style::new().fg(MUTED)));
        out.push(text::spread(left, vec![date], w));
    } else {
        out.push(Line::from(left));
    }
    out.push(Line::from(vec![
        Span::raw("      "),
        Span::styled("to ", Style::new().fg(MUTED)),
        Span::styled(e.to.to_string(), Style::new().fg(SUBTEXT)),
    ]));

    // Etiquetas.
    if !e.labels.is_empty() || e.starred {
        let mut chips = vec![Span::raw("      ")];
        for l in &e.labels {
            chips.push(Span::styled(
                format!(" {} ", l.name()),
                Style::new().fg(l.color()).bg(blend(BG, l.color(), 0.16)),
            ));
            chips.push(Span::raw(" "));
        }
        if e.starred {
            chips.push(Span::styled(" ★ starred ", Style::new().fg(YELLOW).bg(blend(BG, YELLOW, 0.14))));
        }
        out.push(Line::from(chips));
    }

    out.push(blank());
    out.push(Line::from(Span::styled("─".repeat(w), Style::new().fg(BORDER))));
    out.push(blank());

    // ── Aviso de remitente nuevo ────────────────────────────────────────
    if e.folder == Folder::Screener {
        let bg = blend(BG, PEACH, 0.12);
        let pad = |spans: Vec<Span<'static>>| {
            let used: usize = spans.iter().map(|s| text::width(&s.content)).sum();
            let mut s = spans;
            s.push(Span::raw(" ".repeat(w.saturating_sub(used))));
            Line::from(s).style(Style::new().bg(bg))
        };
        out.push(pad(vec![]));
        out.push(pad(vec![
            Span::styled("  ◆ ", Style::new().fg(PEACH)),
            Span::styled("This is the first time ", Style::new().fg(TEXT)),
            Span::styled(e.addr.to_string(), Style::new().fg(PEACH).add_modifier(Modifier::BOLD)),
            Span::styled(" writes to you", Style::new().fg(TEXT)),
        ]));
        out.push(pad(vec![
            Span::raw("    "),
            Span::styled(" a ", Style::new().fg(BG).bg(GREEN).add_modifier(Modifier::BOLD)),
            Span::styled(" accept     ", Style::new().fg(SUBTEXT)),
            Span::styled(" b ", Style::new().fg(BG).bg(RED).add_modifier(Modifier::BOLD)),
            Span::styled(" block", Style::new().fg(SUBTEXT)),
        ]));
        out.push(pad(vec![]));
        out.push(blank());
    }

    // ── Cuerpo ──────────────────────────────────────────────────────────
    let body = Style::new().fg(TEXT);
    let link = Style::new().fg(ACCENT);

    for block in &e.body {
        match block {
            Block::Text(s) => {
                for l in text::wrap(s, w) {
                    out.push(Line::from(text::with_link_refs(&l, body, link)));
                }
                out.push(blank());
            }
            Block::Heading(s) => {
                for l in text::wrap(s, w.saturating_sub(2)) {
                    out.push(Line::from(vec![
                        Span::styled("▍ ", Style::new().fg(ACCENT)),
                        Span::styled(l, Style::new().fg(TEXT).add_modifier(Modifier::BOLD)),
                    ]));
                }
                out.push(blank());
            }
            Block::Banner { title, subtitle, color } => {
                let style = Style::new().bg(*color).fg(BG);
                let center = |s: &str, extra: Modifier| {
                    let sw = text::width(s);
                    let left = w.saturating_sub(sw) / 2;
                    let right = w.saturating_sub(sw + left);
                    Line::from(vec![
                        Span::styled(" ".repeat(left), style),
                        Span::styled(s.to_string(), style.add_modifier(extra)),
                        Span::styled(" ".repeat(right), style),
                    ])
                };
                out.push(center("", Modifier::empty()));
                out.push(center(title, Modifier::BOLD));
                out.push(center(subtitle, Modifier::empty()));
                out.push(center("", Modifier::empty()));
                out.push(blank());
            }
            Block::Image { name, picture, rows, animated } => {
                let mut rows = *rows;
                let mut cols = image::natural_width(rows);
                if cols as usize > w {
                    cols = w as u16;
                    rows = (cols as f32 * 9.0 / 32.0).round() as u16;
                }
                let indent = (w.saturating_sub(cols as usize)) / 2;
                for line in image::render(*picture, cols, rows, frame) {
                    let mut spans = vec![Span::raw(" ".repeat(indent))];
                    spans.extend(line.spans);
                    out.push(Line::from(spans));
                }
                let caption = if *animated {
                    vec![
                        Span::styled("▶ ", Style::new().fg(GREEN)),
                        Span::styled(format!("{name} · animated GIF"), Style::new().fg(MUTED)),
                    ]
                } else {
                    vec![Span::styled(name.to_string(), Style::new().fg(MUTED))]
                };
                out.push(Line::from(caption).alignment(Alignment::Center));
                out.push(blank());
            }
            Block::Table { headers, rows } => {
                table(&mut out, headers, rows, w);
                out.push(blank());
            }
            Block::Quote(s) => {
                for l in text::wrap(s, w.saturating_sub(2)) {
                    out.push(Line::from(vec![
                        Span::styled("│ ", Style::new().fg(MAUVE)),
                        Span::styled(l, Style::new().fg(MUTED).add_modifier(Modifier::ITALIC)),
                    ]));
                }
                out.push(blank());
            }
            Block::Button(label, n) => {
                out.push(Line::from(vec![
                    Span::styled(format!("  {label}  → "), Style::new().fg(BG).bg(ACCENT).add_modifier(Modifier::BOLD)),
                    Span::styled(format!(" [{n}]"), link),
                ]));
                out.push(blank());
            }
            Block::List(items) => {
                for item in items {
                    for (i, l) in text::wrap(item, w.saturating_sub(4)).into_iter().enumerate() {
                        let bullet = if i == 0 { "  • " } else { "    " };
                        out.push(Line::from(vec![
                            Span::styled(bullet, Style::new().fg(ACCENT)),
                            Span::styled(l, body),
                        ]));
                    }
                }
                out.push(blank());
            }
            Block::Links(urls) => {
                out.push(Line::from(Span::styled("LINKS", Style::new().fg(MUTED).add_modifier(Modifier::BOLD))));
                for (i, url) in urls.iter().enumerate() {
                    out.push(Line::from(vec![
                        Span::styled(format!("[{}] ", i + 1), Style::new().fg(MUTED)),
                        Span::styled(
                            text::truncate(url, w.saturating_sub(5)),
                            Style::new().fg(ACCENT).add_modifier(Modifier::UNDERLINED),
                        ),
                    ]));
                }
                out.push(blank());
            }
        }
    }

    // ── Texto incompleto ────────────────────────────────────────────────
    if let Some(note) = note {
        let (text, color) = match note {
            TextNote::Downloading => (format!("{} Downloading the full text…", SPINNER[(frame % 10) as usize]), ACCENT),
            TextNote::Failed => ("✗ Couldn't download the full text.".to_string(), YELLOW),
            TextNote::Partial(size) => (format!("… {} of text: only the beginning is shown.", crate::mime::human_size(size as usize)), MUTED),
        };
        out.push(Line::from(Span::styled(text, Style::new().fg(color).add_modifier(Modifier::ITALIC))));
        out.push(blank());
    }

    // ── Adjuntos ────────────────────────────────────────────────────────
    if !e.attachments.is_empty() {
        out.push(text::spread(
            vec![Span::styled(
                format!("ATTACHMENTS · {}", e.attachments.len()),
                Style::new().fg(MUTED).add_modifier(Modifier::BOLD),
            )],
            vec![Span::styled("o open   S save", Style::new().fg(MUTED))],
            w,
        ));
        for a in &e.attachments {
            let icon = file_icon(&a.name);
            out.push(Line::from(vec![
                Span::styled(format!(" {} ", icon.0), Style::new().fg(icon.1).bg(SELECTION)),
                Span::styled(format!("{}  ", a.name), Style::new().fg(TEXT).bg(SELECTION)),
                Span::styled(format!("{} ", a.size), Style::new().fg(MUTED).bg(SELECTION)),
            ]));
        }
        out.push(blank());
    }

    out
}

pub fn file_icon(name: &str) -> (&'static str, Color) {
    match name.rsplit('.').next().unwrap_or("").to_lowercase().as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "heic" => ("▣", MAUVE),
        "pdf" => ("▤", RED),
        _ => ("▤", ACCENT),
    }
}

/// Tabla de un correo HTML.
fn table(out: &mut Vec<Line<'static>>, headers: &[String], rows: &[Vec<String>], w: usize) {
    let cols = headers.len();
    let mut widths: Vec<usize> = headers.iter().map(|h| text::width(h)).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(text::width(cell));
        }
    }
    // Si no cabe, se recorta la columna más ancha.
    let pad = 3;
    while widths.iter().sum::<usize>() + pad * cols > w {
        let (i, _) = widths.iter().enumerate().max_by_key(|(_, w)| **w).unwrap();
        if widths[i] <= 4 {
            break;
        }
        widths[i] -= 1;
    }

    let row_line = |cells: Vec<String>, style: Style| {
        let mut spans = Vec::new();
        for (i, cell) in cells.iter().enumerate() {
            let c = text::truncate(cell, widths[i]);
            let fill = widths[i] - text::width(&c);
            spans.push(Span::styled(format!(" {c}{}  ", " ".repeat(fill)), style));
        }
        Line::from(spans)
    };

    out.push(row_line(
        headers.iter().map(|s| s.to_string()).collect(),
        Style::new().fg(TEXT).bg(SELECTION).add_modifier(Modifier::BOLD),
    ));
    // Filas con fondo alterno, como en las tablas HTML.
    for (i, row) in rows.iter().enumerate() {
        let bg = if i % 2 == 1 { blend(BG, SELECTION, 0.45) } else { BG };
        out.push(row_line(row.iter().map(|s| s.to_string()).collect(), Style::new().fg(SUBTEXT).bg(bg)));
    }
}
