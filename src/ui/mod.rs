//! Dibujado de la interfaz.

mod image;
mod list;
mod logo;
mod overlays;
mod reader;
mod sidebar;
mod splash;
mod summary;
mod text;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Padding};

use crate::app::{App, Focus, Overlay};
use crate::model::Folder;
use crate::sync::{self, Phase};
use crate::theme::*;

pub fn draw(frame: &mut Frame, app: &mut App) {
    let area = frame.area();
    frame.buffer_mut().set_style(area, Style::new().bg(BG).fg(TEXT));

    if let Some(view) = app.splash_view() {
        splash::draw(frame, area, app, &view);
        return;
    }

    let [header, body, footer] =
        Layout::vertical([Constraint::Length(1), Constraint::Fill(1), Constraint::Length(1)]).areas(area);

    draw_header(frame, header, app, shows_band(body));
    draw_body(frame, body, app);
    draw_footer(frame, footer, app);

    if !matches!(app.overlay, Overlay::None) {
        overlays::dim(frame.buffer_mut(), body);
        overlays::draw(frame, body, app);
    }
    overlays::draw_toast(frame, body, app);
}

/// Panel con bordes redondeados. El borde se ilumina cuando tiene el foco.
fn panel(title: &str, focused: bool) -> Block<'static> {
    let border = if focused { ACCENT } else { BORDER };
    let title_style = if focused {
        Style::new().fg(ACCENT).add_modifier(Modifier::BOLD)
    } else {
        Style::new().fg(SUBTEXT)
    };
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(border))
        .title(Line::from(Span::styled(format!(" {title} "), title_style)))
        .padding(Padding::horizontal(1))
        .style(Style::new().bg(BG))
}

/// La franja de arriba (logo + resumen) solo cabe en terminales grandes.
fn shows_band(body: Rect) -> bool {
    body.width >= 120 && body.height >= 32
}

fn draw_body(frame: &mut Frame, area: Rect, app: &mut App) {
    let w = area.width;
    let list_w = (w as f32 * 0.34).clamp(40.0, 62.0) as u16;

    // La interfaz se adapta al ancho de la terminal.
    if w < 80 {
        // Estrecha: un panel a la vez.
        match app.focus {
            Focus::Sidebar => sidebar::draw(frame, area, app),
            Focus::List => list::draw(frame, area, app),
            Focus::Reader => reader::draw(frame, area, app),
        }
    } else if w < 120 {
        // Media: dos paneles.
        if app.focus == Focus::Sidebar {
            let [a, b] = Layout::horizontal([Constraint::Length(28), Constraint::Fill(1)]).areas(area);
            sidebar::draw(frame, a, app);
            list::draw(frame, b, app);
        } else {
            let [a, b] = Layout::horizontal([Constraint::Length(list_w), Constraint::Fill(1)]).areas(area);
            list::draw(frame, a, app);
            reader::draw(frame, b, app);
        }
    } else {
        // Ancha: los tres paneles, con una franja arriba: el logo sobre Buzón
        // y Lista, y la tarjeta de resumen sobre Lectura.
        let area = if shows_band(area) {
            // Una línea de aire arriba y otra abajo del logo.
            let band_h = logo::BIG.len() as u16 + 2;
            let [band, rest] =
                Layout::vertical([Constraint::Length(band_h), Constraint::Fill(1)]).areas(area);
            let [l, r] =
                Layout::horizontal([Constraint::Length(28 + list_w), Constraint::Fill(1)]).areas(band);
            draw_logo_band(frame, l);
            summary::draw(frame, Rect::new(r.x, r.y, r.width, band_h - 1), app);
            rest
        } else {
            area
        };
        let [a, b, c] = Layout::horizontal([
            Constraint::Length(28),
            Constraint::Length(list_w),
            Constraint::Fill(1),
        ])
        .areas(area);
        sidebar::draw(frame, a, app);
        list::draw(frame, b, app);
        reader::draw(frame, c, app);
    }
}

/// El logo ANSI Shadow, centrado en su franja.
fn draw_logo_band(frame: &mut Frame, area: Rect) {
    let w = logo::width(&logo::BIG);
    let x = area.x + area.width.saturating_sub(w) / 2;
    frame.render_widget(
        ratatui::widgets::Paragraph::new(logo::render(&logo::BIG)),
        Rect::new(x, area.y + 1, w.min(area.width), area.height.saturating_sub(2)),
    );
}

/// Barra superior. Con la tarjeta de resumen visible (`compact`), no repite
/// los contadores que ya muestra la tarjeta.
fn draw_header(frame: &mut Frame, area: Rect, app: &App, compact: bool) {
    let unread = app.total_unread();

    let mut left = vec![
        Span::styled(" ◆ termail ", Style::new().fg(BG).bg(ACCENT).add_modifier(Modifier::BOLD)),
        Span::raw("  "),
        Span::styled(app.account.address.clone(), Style::new().fg(SUBTEXT)),
    ];
    let screener = app.unread_in(crate::app::SidebarItem::Folder(Folder::Screener));
    if screener > 0 && !compact {
        left.push(Span::styled("   ◆ ", Style::new().fg(PEACH)));
        left.push(Span::styled(
            format!("{screener} new senders waiting"),
            Style::new().fg(MUTED),
        ));
    }

    let mut right = Vec::new();
    if let Some(left_s) = app.undo_remaining() {
        right.push(Span::styled(
            format!("↑ sending in {:.0}s   ", left_s.ceil()),
            Style::new().fg(YELLOW),
        ));
    }
    if !compact {
        right.extend([
            Span::styled("● ", Style::new().fg(PEACH)),
            Span::styled(format!("{unread} unread   "), Style::new().fg(SUBTEXT)),
        ]);
    }
    match &app.sync.phase {
        Phase::Loading => right.extend([
            Span::styled(format!("{} ", splash::SPINNER[(app.frame % 10) as usize]), Style::new().fg(ACCENT)),
            Span::styled(format!("{} ", app.sync.status), Style::new().fg(SUBTEXT)),
        ]),
        Phase::Done if app.changes.in_flight() > 0 => right.extend([
            Span::styled(format!("{} ", splash::SPINNER[(app.frame % 10) as usize]), Style::new().fg(ACCENT)),
            Span::styled("saving to the server… ", Style::new().fg(SUBTEXT)),
        ]),
        Phase::Done if app.files.in_flight() > 0 => right.extend([
            Span::styled(format!("{} ", splash::SPINNER[(app.frame % 10) as usize]), Style::new().fg(ACCENT)),
            Span::styled("downloading the attachment… ", Style::new().fg(SUBTEXT)),
        ]),
        Phase::Done if app.sync.refreshing => right.extend([
            Span::styled(format!("{} ", splash::SPINNER[(app.frame % 10) as usize]), Style::new().fg(ACCENT)),
            Span::styled("refreshing… ", Style::new().fg(SUBTEXT)),
        ]),
        Phase::Done if app.sync.trouble.is_some() => right.extend([
            Span::styled("✗ ", Style::new().fg(YELLOW)),
            Span::styled(format!("offline, retrying · data from {} ", sync::ago(app.sync.synced_at)), Style::new().fg(YELLOW)),
        ]),
        Phase::Done => right.extend([
            Span::styled("⟳ ", Style::new().fg(GREEN)),
            Span::styled(format!("synced {} ", sync::ago(app.sync.synced_at)), Style::new().fg(MUTED)),
        ]),
        Phase::Failed(message) => right.extend([
            Span::styled("✗ ", Style::new().fg(RED)),
            Span::styled(format!("offline: {} ", text::truncate(message, 48)), Style::new().fg(RED)),
        ]),
    }

    // Si no cabe todo, se quita primero el aviso de remitentes nuevos.
    let width_of = |v: &[Span]| v.iter().map(|s| text::width(&s.content)).sum::<usize>();
    if width_of(&left) + width_of(&right) + 2 > area.width as usize {
        left.truncate(3);
    }
    frame.render_widget(text::spread(left, right, area.width as usize), area);
}

/// Atajos visibles en todo momento, según dónde estés (al estilo lazygit).
fn draw_footer(frame: &mut Frame, area: Rect, app: &App) {
    let in_screener = app.current().is_some_and(|e| e.folder == Folder::Screener);

    let mut keys: Vec<(&str, &str)> = match &app.overlay {
        Overlay::Search(_) => vec![("↑↓", "move"), ("enter", "open"), ("ctrl+u", "clear"), ("esc", "close")],
        Overlay::Compose(s) if s.picking.is_some() => vec![("tab", "complete"), ("enter", "attach"), ("ctrl+u", "clear"), ("esc", "cancel")],
        Overlay::Compose(s) => {
            // Si no caben, se pierden los últimos: lo menos necesario va al final.
            let mut k = vec![("tab", "field"), ("ctrl+s", "send"), ("ctrl+a", "attach"), ("esc", "save draft"), ("ctrl+d", "discard")];
            if !s.attachments.is_empty() {
                k.push(("ctrl+x", "remove attachment"));
            }
            k
        }
        Overlay::Files(_) => vec![("j/k", "move"), ("o", "open"), ("S", "save"), ("esc", "cancel")],
        Overlay::Help => vec![("esc", "close")],
        Overlay::None => match app.focus {
            Focus::Sidebar => vec![
                ("j/k", "move"),
                ("enter", "open folder"),
                ("/", "search"),
                ("c", "compose"),
                ("1-4", "tabs"),
            ],
            Focus::List => {
                let in_drafts = app.current().is_some_and(|e| e.folder == Folder::Drafts);
                let mut k = vec![("j/k", "move"), ("enter", if in_drafts { "keep writing" } else { "read" })];
                if in_screener {
                    k.extend([("a", "accept"), ("b", "block")]);
                } else {
                    k.extend([("e", "archive"), ("s", "star")]);
                }
                k.extend([("/", "search"), ("c", "compose"), ("1-4", "tabs")]);
                k
            }
            Focus::Reader => {
                let mut k = vec![("j/k", "scroll")];
                if app.current().is_some_and(|e| !e.attachments.is_empty()) {
                    k.extend([("o", "open file"), ("S", "save file")]);
                }
                if in_screener {
                    k.extend([("a", "accept"), ("b", "block")]);
                } else {
                    k.extend([("r", "reply"), ("f", "forward"), ("e", "archive"), ("s", "star")]);
                }
                k.extend([("/", "search"), ("esc", "back")]);
                k
            }
        },
    };
    if app.pending.is_some() && matches!(app.overlay, Overlay::None) {
        keys.insert(0, ("z", "undo send"));
    }

    let chip = |key: &str, label: &str| {
        vec![
            Span::styled(format!(" {key} "), Style::new().fg(ACCENT).bg(SELECTION).add_modifier(Modifier::BOLD)),
            Span::styled(format!(" {label}  "), Style::new().fg(MUTED)),
        ]
    };

    let right: Vec<Span> = [("?", "help"), ("q", "quit")]
        .iter()
        .flat_map(|(k, l)| chip(k, l))
        .collect();
    let right_w: usize = right.iter().map(|s| text::width(&s.content)).sum();

    // Si no caben todos los atajos, se quitan los últimos.
    let mut left = vec![Span::raw(" ")];
    let mut used = 1;
    for (k, l) in keys {
        let c = chip(k, l);
        let w: usize = c.iter().map(|s| text::width(&s.content)).sum();
        if used + w + right_w > area.width as usize {
            break;
        }
        used += w;
        left.extend(c);
    }

    frame.render_widget(text::spread(left, right, area.width as usize), area);
}
