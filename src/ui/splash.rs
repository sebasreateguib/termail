//! Pantalla de inicio: el logo grande mientras se hace la primera
//! sincronización. Cualquier tecla la salta.

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use super::{logo, text};
use crate::app::App;
use crate::sync::SplashView;
use crate::theme::*;

pub const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn draw(frame: &mut Frame, area: Rect, app: &App, view: &SplashView) {
    frame.buffer_mut().set_style(area, Style::new().bg(BG));

    let p = view.bar.clamp(0.0, 1.0);

    let mut lines = if area.width >= logo::width(&logo::BIG) + 4 && area.height >= 18 {
        logo::render(&logo::BIG)
    } else if area.width >= logo::width(&logo::SMALL) + 2 && area.height >= 10 {
        logo::render(&logo::SMALL)
    } else {
        vec![]
    };

    let phase = if view.done && app.worker.is_some() { "Todo listo" } else { view.phase.as_str() };
    let status_icon = if view.done {
        Span::styled("✓ ", Style::new().fg(GREEN).add_modifier(Modifier::BOLD))
    } else {
        Span::styled(format!("{} ", SPINNER[(app.frame % 10) as usize]), Style::new().fg(ACCENT))
    };

    // Barra de progreso con el mismo degradado que el logo.
    let bar_w = 46.min(area.width.saturating_sub(4) as usize);
    let filled = (p * bar_w as f32).round() as usize;
    let mut bar: Vec<Span> = (0..filled)
        .map(|i| Span::styled("━", Style::new().fg(blend(ACCENT, MAUVE, i as f32 / bar_w as f32))))
        .collect();
    bar.push(Span::styled("━".repeat(bar_w - filled), Style::new().fg(BORDER)));

    lines.extend([
        Line::raw(""),
        Line::from(Span::styled(
            "tu correo, a la velocidad del teclado",
            Style::new().fg(SUBTEXT).add_modifier(Modifier::ITALIC),
        )),
        Line::raw(""),
        Line::raw(""),
        Line::from(vec![status_icon, Span::styled(phase, Style::new().fg(TEXT))]),
        Line::raw(""),
        Line::from(bar),
        Line::from(vec![
            Span::styled(text::thousands(view.count), Style::new().fg(TEXT)),
            Span::styled(format!(" / {} correos · {}", text::thousands(view.total), app.account.address), Style::new().fg(MUTED)),
        ]),
    ]);

    let h = (lines.len() as u16).min(area.height);
    let y = area.y + area.height.saturating_sub(h) / 2;
    frame.render_widget(
        Paragraph::new(lines).alignment(Alignment::Center),
        Rect::new(area.x, y, area.width, h),
    );

    // Pie: versión y cómo saltar la pantalla.
    if area.height >= 6 {
        let footer = Line::from(vec![
            Span::styled(concat!("v", env!("CARGO_PKG_VERSION")), Style::new().fg(MUTED)),
            Span::styled(" · cualquier tecla para continuar", Style::new().fg(BORDER)),
        ])
        .alignment(Alignment::Center);
        frame.render_widget(footer, Rect::new(area.x, area.bottom() - 2, area.width, 1));
    }
}
