//! Ventanas flotantes: búsqueda, redactar, ayuda y avisos.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Padding, Paragraph};

use super::text;
use super::reader::file_icon;
use crate::attachments::{FileAction, PickerState};
use crate::app::{App, ComposeField, ComposeState, Overlay, SearchState, ToastKind};
use crate::dates;
use crate::theme::*;

/// Oscurece lo que hay detrás de una ventana flotante.
pub fn dim(buf: &mut Buffer, area: Rect) {
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                if let Color::Rgb(..) = cell.fg {
                    cell.fg = blend(cell.fg, BG, 0.65);
                }
                if let Color::Rgb(..) = cell.bg {
                    cell.bg = blend(cell.bg, BG, 0.65);
                }
            }
        }
    }
}

/// Dibuja el marco de una ventana flotante y devuelve su interior.
fn window(frame: &mut Frame, area: Rect, title: &str, color: Color) -> Rect {
    frame.render_widget(Clear, area);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(color))
        .title(Line::from(Span::styled(
            format!(" {title} "),
            Style::new().fg(color).add_modifier(Modifier::BOLD),
        )))
        .padding(Padding::new(2, 2, 1, 0))
        .style(Style::new().bg(BG_RAISED));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    inner
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    area.centered(
        Constraint::Length(w.min(area.width.saturating_sub(4))),
        Constraint::Length(h.min(area.height.saturating_sub(2))),
    )
}

pub fn draw(frame: &mut Frame, area: Rect, app: &App) {
    // En una terminal diminuta no caben las ventanas flotantes.
    if area.width < 40 || area.height < 12 {
        return;
    }
    match &app.overlay {
        Overlay::None => {}
        Overlay::Search(s) => search(frame, area, app, s),
        Overlay::Compose(s) => compose(frame, area, app, s),
        Overlay::Files(s) => files(frame, area, app, s),
        Overlay::Help => help(frame, area),
    }
}

fn cursor(app: &App) -> Span<'static> {
    // Cursor que parpadea.
    let on = (app.frame / 6).is_multiple_of(2);
    Span::styled(if on { "▏" } else { " " }, Style::new().fg(ACCENT))
}

// ── Búsqueda ─────────────────────────────────────────────────────────────

fn search(frame: &mut Frame, area: Rect, app: &App, s: &SearchState) {
    let rect = centered(area, 100, 30);
    let inner = window(frame, rect, "Search", ACCENT);
    let w = inner.width as usize;

    let [input, rule, results, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(inner);

    // Campo de búsqueda.
    let mut left = vec![Span::styled("› ", Style::new().fg(ACCENT).add_modifier(Modifier::BOLD))];
    if s.query.is_empty() {
        left.push(cursor(app));
        left.push(Span::styled(
            "Search by sender, subject or content…",
            Style::new().fg(MUTED),
        ));
    } else {
        left.push(Span::styled(s.query.clone(), Style::new().fg(TEXT).add_modifier(Modifier::BOLD)));
        left.push(cursor(app));
    }
    let count = Span::styled(
        format!("{} results", s.results.len()),
        Style::new().fg(MUTED),
    );
    frame.render_widget(text::spread(left, vec![count], w), input);
    frame.render_widget(Span::styled("─".repeat(w), Style::new().fg(BORDER)), rule);

    // Resultados.
    if s.results.is_empty() {
        let msg = Paragraph::new(vec![
            Line::raw(""),
            Line::from(Span::styled(format!("Nothing matches “{}”", s.query), Style::new().fg(SUBTEXT))),
            Line::from(Span::styled("Try another word or part of a name", Style::new().fg(MUTED))),
        ])
        .alignment(Alignment::Center);
        frame.render_widget(msg, results);
    } else {
        let per_page = (results.height as usize / 3).max(1);
        let offset = s.selected.saturating_sub(per_page - 1);
        let hl = Style::new().fg(PEACH).add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
        let buf = frame.buffer_mut();

        for (row, hit) in s.results.iter().enumerate().skip(offset).take(per_page) {
            // Puede haberse borrado fuera de termail con la búsqueda abierta.
            let Some(e) = app.hit_email(hit) else { continue };
            let y = results.y + ((row - offset) * 3) as u16;
            let selected = row == s.selected;
            if selected {
                let r = Rect::new(results.x - 1, y, results.width + 2, 2);
                buf.set_style(r, Style::new().bg(SELECTION));
                buf.set_string(r.x, y, "▌", Style::new().fg(ACCENT));
                buf.set_string(r.x, y + 1, "▌", Style::new().fg(ACCENT));
            }
            let from_style = if e.unread {
                Style::new().fg(TEXT).add_modifier(Modifier::BOLD)
            } else {
                Style::new().fg(SUBTEXT)
            };
            let mut left = vec![Span::raw(" ")];
            left.extend(text::highlighted(&e.from, &hit.from_hits, from_style, hl));
            let right = vec![
                Span::styled(format!(" {} ", e.folder.short()), Style::new().fg(SUBTEXT).bg(blend(BG_RAISED, MUTED, 0.25))),
                Span::styled(format!("  {:>5}", dates::short(e.received_at, &app.now)), Style::new().fg(MUTED)),
            ];
            buf.set_line(results.x, y, &text::spread(left, right, w), results.width);

            let mut line2 = vec![Span::raw(" ")];
            line2.extend(text::highlighted(&e.subject, &hit.subject_hits, Style::new().fg(SUBTEXT), hl));
            if hit.in_body {
                line2.push(Span::styled("  · matches in the content", Style::new().fg(MUTED).add_modifier(Modifier::ITALIC)));
            }
            buf.set_line(results.x, y + 1, &Line::from(text::truncate_spans(line2, w)), results.width);
        }
    }

    let scope = match app.searchable {
        Some((stored, total)) if stored < total => {
            let rest = if app.search_progress().is_some() { " · downloading the rest" } else { "" };
            format!("searching {} of {} emails{rest}", text::thousands(stored), text::thousands(total))
        }
        Some((_, total)) => format!("searching all your mail ({} emails) · works offline", text::thousands(total)),
        None => "local search · works offline".into(),
    };
    let hint = text::spread(
        vec![
            Span::styled("⚡ ", Style::new().fg(YELLOW)),
            Span::styled(scope, Style::new().fg(MUTED)),
        ],
        vec![Span::styled("try: “lcf”, “invoice”, “rust”", Style::new().fg(MUTED))],
        w,
    );
    frame.render_widget(hint, footer);
}

// ── Redactar ─────────────────────────────────────────────────────────────

fn compose(frame: &mut Frame, area: Rect, app: &App, s: &ComposeState) {
    let rect = centered(area, 96, 30);
    let inner = window(frame, rect, s.kind.title(), ACCENT);
    let w = inner.width as usize;

    let [from, to, subject, rule, body, attachments, actions] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(2),
        Constraint::Length(1),
    ])
    .areas(inner);

    let field = |label: &str, value: &str, placeholder: &str, active: bool| {
        let label_style = if active {
            Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(MUTED)
        };
        let mut spans = vec![Span::styled(format!("{label:<9}"), label_style)];
        if value.is_empty() && !active {
            spans.push(Span::styled(placeholder.to_string(), Style::new().fg(BORDER)));
        } else {
            spans.push(Span::styled(value.to_string(), Style::new().fg(TEXT)));
        }
        if active {
            spans.push(cursor(app));
        }
        Line::from(spans)
    };

    frame.render_widget(
        Line::from(vec![
            Span::styled(format!("{:<9}", "From"), Style::new().fg(MUTED)),
            Span::styled(app.account.address.clone(), Style::new().fg(SUBTEXT)),
        ]),
        from,
    );
    frame.render_widget(field("To", &s.to, "name@example.com", s.field == ComposeField::To), to);
    frame.render_widget(field("Subject", &s.subject, "(no subject)", s.field == ComposeField::Subject), subject);
    frame.render_widget(Span::styled("─".repeat(w), Style::new().fg(BORDER)), rule);

    // Cuerpo.
    let active = s.field == ComposeField::Body && s.picking.is_none();
    let mut lines: Vec<Line> = Vec::new();
    if s.body.is_empty() {
        let mut spans = vec![];
        if active {
            spans.push(cursor(app));
        }
        spans.push(Span::styled("Write your message…", Style::new().fg(BORDER)));
        lines.push(Line::from(spans));
    } else {
        let wrapped = text::wrap(&s.body, w.saturating_sub(1));
        let last = wrapped.len() - 1;
        for (i, l) in wrapped.into_iter().enumerate() {
            let mut spans = vec![Span::styled(l, Style::new().fg(TEXT))];
            if active && i == last {
                spans.push(cursor(app));
            }
            lines.push(Line::from(spans));
        }
    }
    // Lo que se escribe tiene que verse: se baja lo justo para que el cursor quede a
    // la vista. Lo reenviado va debajo, atenuado, y se ve si cabe.
    let skip = lines.len().saturating_sub(body.height as usize);
    if let Some(quoted) = &s.quoted {
        lines.push(Line::raw(""));
        lines.extend(text::wrap(quoted, w.saturating_sub(1)).into_iter().map(|l| Line::from(Span::styled(l, Style::new().fg(MUTED)))));
    }
    frame.render_widget(Paragraph::new(lines).scroll((skip as u16, 0)), body);

    // Adjuntos, o la ruta del archivo que se está adjuntando.
    let att_lines: Vec<Line> = if let Some(input) = &s.picking {
        vec![
            Line::from(vec![
                Span::styled("▤ Attach ", Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)),
                Span::styled(input.clone(), Style::new().fg(TEXT)),
                cursor(app),
            ]),
            Line::from(Span::styled("  Type the path or drop the file here · tab completes · enter attaches · esc cancels", Style::new().fg(MUTED))),
        ]
    } else if s.attachments.is_empty() {
        vec![Line::from(vec![
            Span::styled("▤ ", Style::new().fg(MUTED)),
            Span::styled("No attachments · ", Style::new().fg(MUTED)),
            Span::styled("ctrl+a", Style::new().fg(ACCENT)),
            Span::styled(" to attach a file", Style::new().fg(MUTED)),
        ])]
    } else {
        // Las fichas pasan a la línea de abajo cuando no caben.
        let mut rows: Vec<Vec<Span>> = vec![vec![]];
        let mut used = 0;
        for a in &s.attachments {
            let chip = vec![
                Span::styled(" ▣ ", Style::new().fg(MAUVE).bg(SELECTION)),
                Span::styled(format!("{}  ", a.name), Style::new().fg(TEXT).bg(SELECTION)),
                Span::styled(format!("{} ", a.size), Style::new().fg(MUTED).bg(SELECTION)),
                Span::raw("  "),
            ];
            let cw: usize = chip.iter().map(|s| text::width(&s.content)).sum();
            if used + cw > w && used > 0 {
                rows.push(vec![]);
                used = 0;
            }
            used += cw;
            rows.last_mut().expect("hay una fila").extend(chip);
        }
        rows.into_iter().map(Line::from).collect()
    };
    frame.render_widget(Paragraph::new(att_lines), attachments);

    let send = text::spread(
        vec![Span::styled("You can undo sending for 5 seconds", Style::new().fg(MUTED))],
        vec![Span::styled(
            "  Send  ctrl+s  ",
            Style::new().fg(BG).bg(ACCENT).add_modifier(Modifier::BOLD),
        )],
        w,
    );
    frame.render_widget(send, actions);
}

// ── Adjuntos ─────────────────────────────────────────────────────────────

fn files(frame: &mut Frame, area: Rect, app: &App, s: &PickerState) {
    let Some(e) = app.emails.iter().find(|e| e.id == s.email) else { return };
    let rect = centered(area, 64, e.attachments.len() as u16 + 4);
    let inner = window(frame, rect, if s.action == FileAction::Open { "Open attachment" } else { "Save attachment" }, ACCENT);
    let (w, h) = (inner.width as usize, inner.height as usize);
    // Si no caben todos, la lista se desplaza con la selección.
    let first = (s.selected + 1).saturating_sub(h.max(1));
    let lines: Vec<Line> = e
        .attachments
        .iter()
        .enumerate()
        .skip(first)
        .take(h)
        .map(|(i, a)| {
            let on = i == s.selected;
            let bg = if on { SELECTION } else { BG_RAISED };
            let (icon, color) = file_icon(&a.name);
            let name = text::truncate(&a.name, w.saturating_sub(text::width(&a.size) + 7));
            text::spread(
                vec![
                    Span::styled(if on { "▌" } else { " " }, Style::new().fg(ACCENT).bg(bg)),
                    Span::styled(format!("{icon} "), Style::new().fg(color).bg(bg)),
                    Span::styled(name, Style::new().fg(TEXT).bg(bg)),
                ],
                vec![Span::styled(format!("{} ", a.size), Style::new().fg(MUTED).bg(bg))],
                w,
            )
            .style(Style::new().bg(bg))
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

// ── Ayuda ────────────────────────────────────────────────────────────────

fn help(frame: &mut Frame, area: Rect) {
    let rect = centered(area, 96, 24);
    let inner = window(frame, rect, "Keyboard shortcuts", ACCENT);
    let [left, right] = Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)])
        .spacing(4)
        .areas(inner);

    let section = |title: &str, keys: &[(&str, &str)]| {
        let mut lines = vec![Line::from(Span::styled(
            title.to_string(),
            Style::new().fg(MUTED).add_modifier(Modifier::BOLD),
        ))];
        for (k, d) in keys {
            lines.push(Line::from(vec![
                Span::styled(format!("{k:>7}"), Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)),
                Span::styled(format!("   {d}"), Style::new().fg(SUBTEXT)),
            ]));
        }
        lines.push(Line::raw(""));
        lines
    };

    let mut l = section(
        "NAVIGATION",
        &[
            ("j / k", "down / up"),
            ("h / l", "previous / next panel"),
            ("tab", "next panel"),
            ("enter", "open"),
            ("esc", "back"),
            ("g / G", "top / bottom"),
            ("1 - 4", "inbox tabs"),
        ],
    );
    l.extend(section(
        "COMPOSING",
        &[
            ("ctrl+s", "send"),
            ("ctrl+a", "attach a file"),
            ("ctrl+x", "remove the last attachment"),
            ("ctrl+d", "discard"),
            ("esc", "save to Drafts"),
        ],
    ));
    l.extend(section("GENERAL", &[("?", "this help"), ("q", "quit")]));

    let mut r = section(
        "EMAIL",
        &[
            ("c", "compose"),
            ("r", "reply"),
            ("f", "forward"),
            ("e", "archive"),
            ("d", "move to trash"),
            ("s", "star"),
            ("u", "mark read / unread"),
            ("o / S", "open / save attachments"),
        ],
    );
    r.extend(section(
        "TOOLS",
        &[
            ("/", "search"),
            ("a / b", "accept / block sender"),
            ("z", "undo send"),
            ("R", "refresh now"),
        ],
    ));

    frame.render_widget(Paragraph::new(l), left);
    frame.render_widget(Paragraph::new(r), right);
}

// ── Avisos ───────────────────────────────────────────────────────────────

pub fn draw_toast(frame: &mut Frame, area: Rect, app: &App) {
    // El aviso de envío pendiente tiene prioridad: muestra la cuenta atrás.
    if let (Some(p), Some(left)) = (&app.pending, app.undo_remaining()) {
        let subject = if p.draft.subject.trim().is_empty() { "(no subject)" } else { p.draft.subject.trim() };
        let w: u16 = 50;
        let rect = Rect::new(area.right().saturating_sub(w + 1), area.bottom().saturating_sub(5), w, 4);
        frame.render_widget(Clear, rect);
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().fg(YELLOW))
            .padding(Padding::horizontal(1))
            .style(Style::new().bg(BG_RAISED));
        let inner = block.inner(rect);
        frame.render_widget(block, rect);

        let iw = inner.width as usize;
        let line1 = text::spread(
            vec![
                Span::styled("↑ ", Style::new().fg(YELLOW)),
                Span::styled(format!("Sending “{}”", text::truncate(subject, iw - 20)), Style::new().fg(TEXT)),
            ],
            vec![Span::styled(format!("{:.0}s", left.ceil()), Style::new().fg(YELLOW).add_modifier(Modifier::BOLD))],
            iw,
        );
        let hint = " z undo";
        let bar_w = iw.saturating_sub(text::width(hint) + 1);
        let progress = 1.0 - left / crate::app::UNDO_WINDOW.as_secs_f32();
        let filled = (progress * bar_w as f32).round() as usize;
        let line2 = Line::from(vec![
            Span::styled("━".repeat(filled), Style::new().fg(YELLOW)),
            Span::styled("━".repeat(bar_w - filled.min(bar_w)), Style::new().fg(BORDER)),
            Span::raw(" "),
            Span::styled("z", Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Span::styled(" undo", Style::new().fg(MUTED)),
        ]);
        frame.render_widget(Paragraph::new(vec![line1, line2]), inner);
        return;
    }

    let Some(toast) = &app.toast else { return };
    let (icon, color) = match toast.kind {
        ToastKind::Info => ("●", ACCENT),
        ToastKind::Success => ("✓", GREEN),
        ToastKind::Warning => ("!", YELLOW),
    };
    let w = (text::width(&toast.message) as u16 + 8).min(area.width.saturating_sub(2));
    let rect = Rect::new(area.right().saturating_sub(w + 1), area.bottom().saturating_sub(4), w, 3);
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(color))
        .padding(Padding::horizontal(1))
        .style(Style::new().bg(BG_RAISED));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    frame.render_widget(
        Line::from(vec![
            Span::styled(format!("{icon} "), Style::new().fg(color).add_modifier(Modifier::BOLD)),
            Span::styled(toast.message.clone(), Style::new().fg(TEXT)),
        ]),
        inner,
    );
}
