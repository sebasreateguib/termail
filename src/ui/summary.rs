//! Tarjeta "Resumen": lo importante de un vistazo, junto al logo.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Padding, Paragraph};

use super::text;
use crate::app::{App, SidebarItem};
use crate::dates;
use crate::model::{Folder, SubStatus};
use crate::theme::*;

const BARS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];

pub fn draw(frame: &mut Frame, area: Rect, app: &App) {
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(BORDER))
        .title(Line::from(Span::styled(" Resumen ", Style::new().fg(SUBTEXT))))
        .title_top(Line::from(Span::styled(format!(" {} ", dates::today(&app.now)), Style::new().fg(MUTED))).right_aligned())
        .padding(Padding::horizontal(1))
        .style(Style::new().bg(BG));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let w = inner.width as usize;

    // ── Contadores ──────────────────────────────────────────────────────
    let unread = app.total_unread();
    let screener = app.unread_in(SidebarItem::Folder(Folder::Screener));
    let today = app.received_today(&[Folder::Inbox, Folder::Screener]);
    let sent = app.received_today(&[Folder::Sent]);

    let groups: Vec<Vec<Span>> = [
        (unread, "sin leer", PEACH),
        (screener, "nuevos", PEACH),
        (today, "hoy", ACCENT),
        (sent, "enviados", GREEN),
    ]
    .iter()
    .map(|&(n, label, color)| {
        vec![
            Span::styled(n.to_string(), Style::new().fg(color).add_modifier(Modifier::BOLD)),
            Span::styled(format!(" {label}"), Style::new().fg(MUTED)),
        ]
    })
    .collect();
    // El espacio entre contadores se ajusta al ancho disponible.
    let used: usize = groups.iter().flatten().map(|s| text::width(&s.content)).sum();
    let gap = (w.saturating_sub(used) / 4).clamp(2, 6);
    let mut stats = Vec::new();
    for (i, g) in groups.into_iter().enumerate() {
        if i > 0 {
            stats.push(Span::raw(" ".repeat(gap)));
        }
        stats.extend(g);
    }

    // ── Actividad: barras de dos filas de alto (16 niveles) ─────────────
    let days = app.activity;
    let max = *days.iter().max().unwrap_or(&1) as f32;
    // Barras de 2 columnas si hay sitio, si no de 1.
    let bar_w = if w >= days.len() * 3 + 22 { 2 } else { 1 };
    let mut top = Vec::new();
    let mut bottom = Vec::new();
    for (i, &v) in days.iter().enumerate() {
        let level = ((v as f32 / max) * 16.0).round().max(1.0) as usize;
        let color = blend(ACCENT, MAUVE, i as f32 / (days.len() - 1) as f32);
        let style = Style::new().fg(color);
        top.push(Span::styled(BARS[level.saturating_sub(8)].repeat(bar_w), style));
        bottom.push(Span::styled(BARS[level.min(8)].repeat(bar_w), style));
        top.push(Span::raw(" "));
        bottom.push(Span::raw(" "));
    }
    let chart_w = days.len() * (bar_w + 1);
    if w >= chart_w + 22 {
        let total: u32 = days.iter().sum();
        top.push(Span::styled("  ACTIVIDAD", Style::new().fg(MUTED).add_modifier(Modifier::BOLD)));
        bottom.push(Span::styled(format!("  {total} correos · 14 días"), Style::new().fg(MUTED)));
    }

    // ── Newsletters ─────────────────────────────────────────────────────
    let pending: u32 = app
        .newsletters
        .iter()
        .filter(|n| n.status == SubStatus::Subscribed)
        .map(|n| n.count)
        .sum();
    // Con una cuenta real solo se cuentan los correos cargados, no los de todo el año.
    let label = match (app.newsletters_fixed, w >= 52) {
        (true, true) => " correos de newsletters este año   ",
        (true, false) => " de newsletters este año  ",
        (false, true) => " newsletters entre los cargados   ",
        (false, false) => " newsletters cargadas  ",
    };
    let newsletters = vec![
        Span::styled(text::thousands(pending), Style::new().fg(TEXT).add_modifier(Modifier::BOLD)),
        Span::styled(label, Style::new().fg(MUTED)),
        Span::styled(" U ", Style::new().fg(ACCENT).bg(SELECTION).add_modifier(Modifier::BOLD)),
        Span::styled(" limpiar", Style::new().fg(MUTED)),
    ];

    let lines = vec![
        Line::from(text::truncate_spans(stats, w)),
        Line::raw(""),
        Line::from(text::truncate_spans(top, w)),
        Line::from(text::truncate_spans(bottom, w)),
        Line::from(text::truncate_spans(newsletters, w)),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}
