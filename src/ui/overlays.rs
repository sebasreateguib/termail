//! Ventanas flotantes: búsqueda, newsletters, redactar, ayuda y avisos.

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Padding, Paragraph};

use super::text;
use crate::app::{App, ComposeField, ComposeState, NewslettersState, Overlay, SearchState, ToastKind};
use crate::dates;
use crate::model::SubStatus;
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
        Overlay::Newsletters(s) => newsletters(frame, area, app, s),
        Overlay::Compose(s) => compose(frame, area, app, s),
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
    let inner = window(frame, rect, "Buscar", ACCENT);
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
            "Busca por remitente, asunto o contenido…",
            Style::new().fg(MUTED),
        ));
    } else {
        left.push(Span::styled(s.query.clone(), Style::new().fg(TEXT).add_modifier(Modifier::BOLD)));
        left.push(cursor(app));
    }
    let count = Span::styled(
        format!("{} resultados", s.results.len()),
        Style::new().fg(MUTED),
    );
    frame.render_widget(text::spread(left, vec![count], w), input);
    frame.render_widget(Span::styled("─".repeat(w), Style::new().fg(BORDER)), rule);

    // Resultados.
    if s.results.is_empty() {
        let msg = Paragraph::new(vec![
            Line::raw(""),
            Line::from(Span::styled(format!("Nada coincide con «{}»", s.query), Style::new().fg(SUBTEXT))),
            Line::from(Span::styled("Prueba con otra palabra o con parte de un nombre", Style::new().fg(MUTED))),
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
            let Some(e) = app.emails.iter().find(|e| e.id == hit.email) else { continue };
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
                line2.push(Span::styled("  · coincide en el contenido", Style::new().fg(MUTED).add_modifier(Modifier::ITALIC)));
            }
            buf.set_line(results.x, y + 1, &Line::from(text::truncate_spans(line2, w)), results.width);
        }
    }

    let hint = text::spread(
        vec![
            Span::styled("⚡ ", Style::new().fg(YELLOW)),
            Span::styled("búsqueda local · funciona sin conexión", Style::new().fg(MUTED)),
        ],
        vec![Span::styled("prueba: «lcf», «factura», «rust»", Style::new().fg(MUTED))],
        w,
    );
    frame.render_widget(hint, footer);
}

// ── Newsletters ──────────────────────────────────────────────────────────

fn newsletters(frame: &mut Frame, area: Rect, app: &App, s: &NewslettersState) {
    let rows = app.newsletters.len() as u16;
    let rect = centered(area, 106, rows * 2 + 9);
    let inner = window(frame, rect, "Newsletters", PEACH);
    let w = inner.width as usize;
    let buf = frame.buffer_mut();

    let total: u32 = app.newsletters.iter().map(|n| n.count).sum();
    let done = app.newsletters.iter().filter(|n| n.status == SubStatus::Unsubscribed).count();
    let max = app.newsletters.iter().map(|n| n.count).max().unwrap_or(1);

    let mut right = vec![];
    if done > 0 {
        right.push(Span::styled(format!("✓ {done} dados de baja"), Style::new().fg(GREEN)));
    }
    let summary = text::spread(
        vec![
            Span::styled(format!("{} remitentes", app.newsletters.len()), Style::new().fg(TEXT).add_modifier(Modifier::BOLD)),
            Span::styled(" te enviaron ", Style::new().fg(SUBTEXT)),
            Span::styled(format!("{} correos", text::thousands(total)), Style::new().fg(PEACH).add_modifier(Modifier::BOLD)),
            Span::styled(if app.newsletters_fixed { " este año" } else { ", contando los cargados" }, Style::new().fg(SUBTEXT)),
        ],
        right,
        w,
    );
    buf.set_line(inner.x, inner.y, &summary, inner.width);

    // Columnas: marca(4) nombre(20) barra(flex) cantidad(7) frecuencia(15) estado(16).
    let name_w = 20;
    let fixed = 4 + name_w + 7 + 18 + 16;
    let bar_w = w.saturating_sub(fixed + 2).max(6);

    let head = Style::new().fg(MUTED).add_modifier(Modifier::BOLD);
    let header = Line::from(vec![
        Span::styled(format!("    {:<name_w$}", "REMITENTE"), head),
        Span::styled(format!("{:<bar_w$}  ", "VOLUMEN"), head),
        Span::styled(format!("{:>7}", "CORREOS"), head),
        Span::styled(format!("   {:<15}", "FRECUENCIA"), head),
        Span::styled(format!("{:>16}", "ESTADO"), head),
    ]);
    if inner.height > 2 {
        buf.set_line(inner.x, inner.y + 2, &header, inner.width);
    }

    for (i, n) in app.newsletters.iter().enumerate() {
        let y = inner.y + 4 + i as u16 * 2;
        if y >= inner.bottom() {
            break;
        }
        let selected = i == s.selected;
        let off = n.status == SubStatus::Unsubscribed;

        if selected {
            let r = Rect::new(inner.x - 1, y, inner.width + 2, 1);
            buf.set_style(r, Style::new().bg(SELECTION));
            buf.set_string(r.x, y, "▌", Style::new().fg(PEACH));
        }

        let mark = if off {
            Span::styled(" ✓  ", Style::new().fg(GREEN))
        } else if n.marked {
            Span::styled(" ◉  ", Style::new().fg(PEACH).add_modifier(Modifier::BOLD))
        } else {
            Span::styled(" ○  ", Style::new().fg(MUTED))
        };
        let name_style = if off {
            Style::new().fg(MUTED).add_modifier(Modifier::CROSSED_OUT)
        } else {
            Style::new().fg(TEXT).add_modifier(Modifier::BOLD)
        };

        // Barra proporcional con bloques parciales para que sea suave.
        let ratio = n.count as f32 / max as f32;
        let cells = ratio * bar_w as f32;
        let full = cells.floor() as usize;
        let partial = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"][((cells.fract()) * 8.0) as usize];
        let bar = format!("{}{}", "█".repeat(full), partial);
        let bar_color = if off { BORDER } else { blend(TEAL, PEACH, ratio) };
        let bar_pad = bar_w.saturating_sub(text::width(&bar));

        let status = if off {
            Span::styled(format!("{:>16}", "dado de baja"), Style::new().fg(GREEN))
        } else if n.marked {
            Span::styled(format!("{:>16}", "se dará de baja"), Style::new().fg(PEACH))
        } else {
            Span::styled(format!("{:>16}", "suscrito"), Style::new().fg(SUBTEXT))
        };

        let line = Line::from(vec![
            mark,
            Span::styled(format!("{:<name_w$}", text::truncate(&n.name, name_w - 1)), name_style),
            Span::styled(bar, Style::new().fg(bar_color)),
            Span::raw(" ".repeat(bar_pad + 2)),
            Span::styled(format!("{:>7}", n.count), Style::new().fg(if off { MUTED } else { TEXT })),
            Span::styled(format!("   {:<15}", n.frequency), Style::new().fg(MUTED)),
            status,
        ]);
        buf.set_line(inner.x, y, &line, inner.width);
    }

    let note_y = inner.y + 4 + rows * 2;
    if note_y < inner.bottom() {
        let note = Line::from(vec![
            Span::styled("↳ ", Style::new().fg(ACCENT)),
            Span::styled(
                "La baja usa la cabecera List-Unsubscribe del correo: sin abrir el navegador.",
                Style::new().fg(MUTED).add_modifier(Modifier::ITALIC),
            ),
        ]);
        buf.set_line(inner.x, note_y, &note, inner.width);
    }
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
            Span::styled(format!("{:<9}", "De"), Style::new().fg(MUTED)),
            Span::styled(app.account.address.clone(), Style::new().fg(SUBTEXT)),
        ]),
        from,
    );
    frame.render_widget(field("Para", &s.to, "nombre@ejemplo.com", s.field == ComposeField::To), to);
    frame.render_widget(field("Asunto", &s.subject, "(sin asunto)", s.field == ComposeField::Subject), subject);
    frame.render_widget(Span::styled("─".repeat(w), Style::new().fg(BORDER)), rule);

    // Cuerpo.
    let active = s.field == ComposeField::Body && s.picking.is_none();
    let mut lines: Vec<Line> = Vec::new();
    if s.body.is_empty() {
        let mut spans = vec![];
        if active {
            spans.push(cursor(app));
        }
        spans.push(Span::styled("Escribe tu mensaje…", Style::new().fg(BORDER)));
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
                Span::styled("▤ Adjuntar ", Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)),
                Span::styled(input.clone(), Style::new().fg(TEXT)),
                cursor(app),
            ]),
            Line::from(Span::styled("  Escribe o arrastra aquí la ruta · tab completa · enter adjunta · esc cancela", Style::new().fg(MUTED))),
        ]
    } else if s.attachments.is_empty() {
        vec![Line::from(vec![
            Span::styled("▤ ", Style::new().fg(MUTED)),
            Span::styled("Sin adjuntos · ", Style::new().fg(MUTED)),
            Span::styled("ctrl+a", Style::new().fg(ACCENT)),
            Span::styled(" para adjuntar un archivo", Style::new().fg(MUTED)),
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
        vec![Span::styled("Podrás deshacer el envío durante 5 segundos", Style::new().fg(MUTED))],
        vec![Span::styled(
            "  Enviar  ctrl+s  ",
            Style::new().fg(BG).bg(ACCENT).add_modifier(Modifier::BOLD),
        )],
        w,
    );
    frame.render_widget(send, actions);
}

// ── Ayuda ────────────────────────────────────────────────────────────────

fn help(frame: &mut Frame, area: Rect) {
    let rect = centered(area, 96, 24);
    let inner = window(frame, rect, "Atajos de teclado", ACCENT);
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
        "NAVEGACIÓN",
        &[
            ("j / k", "bajar / subir"),
            ("h / l", "panel anterior / siguiente"),
            ("tab", "siguiente panel"),
            ("enter", "abrir"),
            ("esc", "volver"),
            ("g / G", "inicio / final"),
        ],
    );
    l.extend(section(
        "AL REDACTAR",
        &[
            ("ctrl+s", "enviar"),
            ("ctrl+a", "adjuntar un archivo"),
            ("ctrl+x", "quitar el último adjunto"),
            ("ctrl+d", "descartar"),
            ("esc", "guardar en Borradores"),
        ],
    ));
    l.extend(section("GENERAL", &[("?", "esta ayuda"), ("q", "salir")]));

    let mut r = section(
        "CORREO",
        &[
            ("c", "redactar"),
            ("r", "responder"),
            ("f", "reenviar"),
            ("e", "archivar"),
            ("d", "a la papelera"),
            ("s", "destacar"),
            ("u", "marcar leído / no leído"),
        ],
    );
    r.extend(section(
        "HERRAMIENTAS",
        &[
            ("/", "buscar"),
            ("U", "newsletters"),
            ("a / b", "aceptar / bloquear remitente"),
            ("z", "deshacer envío"),
            ("R", "actualizar ahora"),
        ],
    ));

    frame.render_widget(Paragraph::new(l), left);
    frame.render_widget(Paragraph::new(r), right);
}

// ── Avisos ───────────────────────────────────────────────────────────────

pub fn draw_toast(frame: &mut Frame, area: Rect, app: &App) {
    // El aviso de envío pendiente tiene prioridad: muestra la cuenta atrás.
    if let (Some(p), Some(left)) = (&app.pending, app.undo_remaining()) {
        let subject = if p.draft.subject.trim().is_empty() { "(sin asunto)" } else { p.draft.subject.trim() };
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
                Span::styled(format!("Enviando «{}»", text::truncate(subject, iw - 20)), Style::new().fg(TEXT)),
            ],
            vec![Span::styled(format!("{:.0}s", left.ceil()), Style::new().fg(YELLOW).add_modifier(Modifier::BOLD))],
            iw,
        );
        let hint = " z deshacer";
        let bar_w = iw.saturating_sub(text::width(hint) + 1);
        let progress = 1.0 - left / crate::app::UNDO_WINDOW.as_secs_f32();
        let filled = (progress * bar_w as f32).round() as usize;
        let line2 = Line::from(vec![
            Span::styled("━".repeat(filled), Style::new().fg(YELLOW)),
            Span::styled("━".repeat(bar_w - filled.min(bar_w)), Style::new().fg(BORDER)),
            Span::raw(" "),
            Span::styled("z", Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)),
            Span::styled(" deshacer", Style::new().fg(MUTED)),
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
