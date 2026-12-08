//! Panel de carpetas y etiquetas.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::{panel, text};
use crate::app::{App, Focus, SidebarItem};
use crate::model::Folder;
use crate::theme::*;

pub fn draw(frame: &mut Frame, area: Rect, app: &App) {
    let focused = app.focus == Focus::Sidebar;
    let block = panel("Buzón", focused);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // El indicador de selección va pegado al borde, fuera del relleno.
    let row_x = inner.x - 1;
    let row_w = inner.width + 2;
    let buf = frame.buffer_mut();
    let mut y = inner.y;
    let bottom = inner.y + inner.height;

    let section = |buf: &mut ratatui::buffer::Buffer, y: u16, title: &str| {
        buf.set_line(
            inner.x,
            y,
            &Line::from(Span::styled(title.to_string(), Style::new().fg(MUTED).add_modifier(Modifier::BOLD))),
            inner.width,
        );
    };

    section(buf, y, "CARPETAS");
    y += 1;

    let mut labels_started = false;
    for (i, &item) in app.sidebar.iter().enumerate() {
        if y >= bottom {
            break;
        }
        if matches!(item, SidebarItem::Label(_)) && !labels_started {
            labels_started = true;
            y += 1;
            if y >= bottom {
                break;
            }
            section(buf, y, "ETIQUETAS");
            y += 1;
        }

        let selected = i == app.sidebar_idx;
        if selected && focused {
            buf.set_style(Rect::new(row_x, y, row_w, 1), Style::new().bg(SELECTION));
        }
        if selected {
            buf.set_string(row_x, y, "▌", Style::new().fg(if focused { ACCENT } else { MUTED }));
        }

        let unread = app.unread_in(item);
        let name_style = if selected {
            Style::new().fg(TEXT).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(SUBTEXT)
        };

        let mut left = Vec::new();
        let mut right = Vec::new();
        match item {
            SidebarItem::Folder(f) => {
                left.push(Span::styled(f.name(), name_style));
                if unread > 0 {
                    match f {
                        // Los remitentes nuevos llevan una insignia para que se vean.
                        Folder::Screener => right.push(Span::styled(
                            format!(" {unread} "),
                            Style::new().fg(BG).bg(PEACH).add_modifier(Modifier::BOLD),
                        )),
                        Folder::Inbox => right.push(Span::styled(
                            unread.to_string(),
                            Style::new().fg(PEACH).add_modifier(Modifier::BOLD),
                        )),
                        _ => right.push(Span::styled(unread.to_string(), Style::new().fg(MUTED))),
                    }
                }
            }
            SidebarItem::Label(l) => {
                left.push(Span::styled("● ", Style::new().fg(l.color())));
                left.push(Span::styled(l.name(), name_style));
                let total = app.visible_in(item).len();
                right.push(Span::styled(total.to_string(), Style::new().fg(MUTED)));
            }
        }
        let line = text::spread(left, right, inner.width as usize);
        buf.set_line(inner.x, y, &line, inner.width);
        y += 1;
    }

    // Estado de la caché local, abajo del todo.
    let card = [
        Line::from(Span::styled("─".repeat(inner.width as usize), Style::new().fg(BORDER))),
        Line::from(vec![
            Span::styled("⟳ ", Style::new().fg(GREEN)),
            Span::styled("Todo sincronizado", Style::new().fg(SUBTEXT)),
        ]),
        Line::from(Span::styled("2,341 correos en local", Style::new().fg(MUTED))),
        Line::from(Span::styled("búsqueda sin conexión", Style::new().fg(MUTED))),
    ];
    let card_h = card.len() as u16;
    if bottom > y + card_h {
        for (i, line) in card.iter().enumerate() {
            buf.set_line(inner.x, bottom - card_h + i as u16, line, inner.width);
        }
    }
}
