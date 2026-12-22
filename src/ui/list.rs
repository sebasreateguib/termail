//! Lista de correos, agrupada por fecha.

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::{panel, text};
use crate::app::{App, Focus, SidebarItem};
use crate::dates;
use crate::model::{Folder, Group, Tab};
use crate::theme::*;

enum Row {
    /// Separador de grupo de fechas ("HOY", "AYER"…). `gap` añade una línea
    /// en blanco antes.
    Header { group: Group, gap: bool },
    /// Un correo: posición dentro de la lista visible e índice real.
    Mail { pos: usize, idx: usize },
}

impl Row {
    fn height(&self) -> usize {
        match self {
            Row::Header { gap: true, .. } => 2,
            Row::Header { gap: false, .. } => 1,
            Row::Mail { .. } => 2,
        }
    }
}

pub fn draw(frame: &mut Frame, area: Rect, app: &mut App) {
    let focused = app.focus == Focus::List;
    let view = app.current_view();
    let title = match view {
        SidebarItem::Tab(t) => t.name(),
        SidebarItem::Folder(f) => f.name(),
        SidebarItem::Label(l) => l.name(),
    };
    let visible = app.visible();
    let unread = visible.iter().filter(|&&i| app.emails[i].unread).count();

    let counter = if unread > 0 {
        format!(" {} · {} sin leer ", visible.len(), unread)
    } else {
        format!(" {} ", visible.len())
    };
    let block = panel(title, focused)
        .title_top(Line::from(Span::styled(counter, Style::new().fg(MUTED))).right_aligned());
    let mut inner = block.inner(area);
    frame.render_widget(block, area);

    // Explicación del filtro de remitentes nuevos.
    if view == SidebarItem::Folder(Folder::Screener) && inner.height > 6 {
        let note = [
            Line::from(Span::styled("Primera vez que te escriben.", Style::new().fg(SUBTEXT))),
            Line::from(vec![
                Span::styled("a", Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)),
                Span::styled(" aceptar   ", Style::new().fg(MUTED)),
                Span::styled("b", Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)),
                Span::styled(" bloquear para siempre", Style::new().fg(MUTED)),
            ]),
            Line::from(Span::styled("─".repeat(inner.width as usize), Style::new().fg(BORDER))),
        ];
        for (i, line) in note.iter().enumerate() {
            frame.buffer_mut().set_line(inner.x, inner.y + i as u16, line, inner.width);
        }
        inner.y += 3;
        inner.height -= 3;
    }

    if visible.is_empty() {
        draw_empty(frame, inner, view, app.sync.is_loading().then(|| super::splash::SPINNER[(app.frame % 10) as usize]));
        return;
    }

    // Construye las filas: separadores de fecha + correos.
    let mut rows = Vec::new();
    let mut last_group = None;
    for (pos, &idx) in visible.iter().enumerate() {
        let group = dates::group(app.emails[idx].received_at, &app.now);
        if last_group != Some(group) {
            rows.push(Row::Header { group, gap: last_group.is_some() });
            last_group = Some(group);
        }
        rows.push(Row::Mail { pos, idx });
    }

    // Desplaza la lista para que el correo seleccionado se vea entero.
    let height = inner.height as usize;
    let mut sel_top = 0;
    let mut y = 0;
    for row in &rows {
        if let Row::Mail { pos, .. } = row
            && *pos == app.list_idx
        {
            sel_top = y;
        }
        y += row.height();
    }
    let total = y;
    if sel_top < app.list_offset + 1 {
        // Deja ver también el separador de fecha que hay encima.
        app.list_offset = sel_top.saturating_sub(2);
    }
    if sel_top + 2 > app.list_offset + height {
        app.list_offset = sel_top + 2 - height;
    }
    app.list_offset = app.list_offset.min(total.saturating_sub(height));

    let row_x = inner.x - 1;
    let row_w = inner.width + 2;
    let w = inner.width as usize;
    let buf = frame.buffer_mut();

    let mut y: isize = -(app.list_offset as isize);
    for row in &rows {
        let h = row.height() as isize;
        if y + h <= 0 {
            y += h;
            continue;
        }
        if y >= height as isize {
            break;
        }
        // Escribe una línea si cae dentro del panel.
        let put = |dy: isize, line: &Line, buf: &mut ratatui::buffer::Buffer| {
            let ly = y + dy;
            if ly >= 0 && ly < height as isize {
                buf.set_line(inner.x, inner.y + ly as u16, line, inner.width);
            }
        };

        match row {
            Row::Header { group, gap } => {
                let dy = if *gap { 1 } else { 0 };
                let label = group.name();
                let rule = "─".repeat(w.saturating_sub(text::width(label) + 1));
                let line = Line::from(vec![
                    Span::styled(label, Style::new().fg(MUTED).add_modifier(Modifier::BOLD)),
                    Span::styled(format!(" {rule}"), Style::new().fg(BORDER)),
                ]);
                put(dy, &line, buf);
            }
            Row::Mail { pos, idx } => {
                let e = &app.emails[*idx];
                let selected = *pos == app.list_idx;

                if selected {
                    let bg = if focused { SELECTION } else { blend(BG, SELECTION, 0.55) };
                    for dy in 0..2 {
                        let ly = y + dy;
                        if ly >= 0 && ly < height as isize {
                            let r = Rect::new(row_x, inner.y + ly as u16, row_w, 1);
                            buf.set_style(r, Style::new().bg(bg));
                            buf.set_string(row_x, r.y, "▌", Style::new().fg(if focused { ACCENT } else { MUTED }));
                        }
                    }
                }

                // Línea 1: remitente · iconos · hora.
                let dot = if e.unread {
                    Span::styled("● ", Style::new().fg(PEACH))
                } else {
                    Span::raw("  ")
                };
                let from_style = if e.unread {
                    Style::new().fg(TEXT).add_modifier(Modifier::BOLD)
                } else {
                    Style::new().fg(SUBTEXT)
                };
                let who = if e.folder == Folder::Sent || e.folder == Folder::Drafts {
                    format!("Para: {}", e.from)
                } else {
                    e.from.to_string()
                };

                let mut right = Vec::new();
                if !e.attachments.is_empty() {
                    right.push(Span::styled("▤ ", Style::new().fg(MUTED)));
                }
                if e.starred {
                    right.push(Span::styled("★ ", Style::new().fg(YELLOW)));
                }
                let time_style = if e.unread { Style::new().fg(ACCENT) } else { Style::new().fg(MUTED) };
                right.push(Span::styled(dates::short(e.received_at, &app.now), time_style));

                let right_w: usize = right.iter().map(|s| text::width(&s.content)).sum();
                let from = text::truncate(&who, w.saturating_sub(2 + right_w + 2));
                let line1 = text::spread(vec![dot, Span::styled(from, from_style)], right, w);
                put(0, &line1, buf);

                // Línea 2: asunto — vista previa.
                let subject_style = if e.unread { Style::new().fg(TEXT) } else { Style::new().fg(SUBTEXT) };
                let spans = vec![
                    Span::raw("  "),
                    Span::styled(e.subject.clone(), subject_style),
                    Span::styled(format!("  {}", e.preview), Style::new().fg(MUTED)),
                ];
                put(1, &Line::from(text::truncate_spans(spans, w)), buf);
            }
        }
        y += h;
    }
}

fn draw_empty(frame: &mut Frame, area: Rect, view: SidebarItem, loading: Option<&str>) {
    let (title, subtitle) = match view {
        _ if loading.is_some() => ("Cargando…", "Descargando tus correos"),
        SidebarItem::Folder(Folder::Screener) => ("Nadie nuevo por aquí", "Los remitentes nuevos aparecerán aquí"),
        SidebarItem::Tab(Tab::Primary) => ("Bandeja vacía", "Todo al día. Disfruta el momento."),
        SidebarItem::Tab(_) => ("Nada por aquí", "Esta pestaña está vacía"),
        _ => ("Nada por aquí", "Esta carpeta está vacía"),
    };
    let lines = vec![
        match loading {
            Some(spinner) => Line::from(Span::styled(spinner, Style::new().fg(ACCENT).add_modifier(Modifier::BOLD))),
            None => Line::from(Span::styled("✓", Style::new().fg(GREEN).add_modifier(Modifier::BOLD))),
        },
        Line::raw(""),
        Line::from(Span::styled(title, Style::new().fg(TEXT).add_modifier(Modifier::BOLD))),
        Line::from(Span::styled(subtitle, Style::new().fg(MUTED))),
    ];
    let y = area.y + area.height.saturating_sub(lines.len() as u16) / 2;
    let r = Rect::new(area.x, y, area.width, lines.len() as u16);
    frame.render_widget(Paragraph::new(lines).alignment(Alignment::Center), r);
}
