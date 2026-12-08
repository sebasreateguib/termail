//! Logo de termail en ASCII, en dos tamaños, con un degradado de color.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::theme::*;

/// Logo pequeño (3 líneas, 19 columnas), para el panel Buzón.
pub const SMALL: [&str; 3] = [
    "╺┳╸┏━╸┏━┓┏┳┓┏━┓╻╻  ",
    " ┃ ┣╸ ┣┳┛┃┃┃┣━┫┃┃  ",
    " ╹ ┗━╸╹┗╸╹ ╹╹ ╹╹┗━╸",
];

/// Logo grande (6 líneas, 55 columnas), para la pantalla de inicio.
pub const BIG: [&str; 6] = [
    "████████╗███████╗██████╗ ███╗   ███╗ █████╗ ██╗██╗     ",
    "╚══██╔══╝██╔════╝██╔══██╗████╗ ████║██╔══██╗██║██║     ",
    "   ██║   █████╗  ██████╔╝██╔████╔██║███████║██║██║     ",
    "   ██║   ██╔══╝  ██╔══██╗██║╚██╔╝██║██╔══██║██║██║     ",
    "   ██║   ███████╗██║  ██║██║ ╚═╝ ██║██║  ██║██║███████╗",
    "   ╚═╝   ╚══════╝╚═╝  ╚═╝╚═╝     ╚═╝╚═╝  ╚═╝╚═╝╚══════╝",
];

pub fn width(logo: &[&str]) -> u16 {
    logo.iter().map(|l| l.chars().count()).max().unwrap_or(0) as u16
}

/// Pinta el logo con un degradado horizontal del acento al malva.
///
/// En el logo grande, los bloques (█) llevan el color pleno y los bordes
/// (╗ ║ ╚ …) un tono más oscuro, que hace de sombra y le da relieve.
pub fn render(logo: &[&str]) -> Vec<Line<'static>> {
    let w = width(logo).max(1) as f32;
    logo.iter()
        .map(|row| {
            let spans: Vec<Span> = row
                .chars()
                .enumerate()
                .map(|(x, c)| {
                    let color = blend(ACCENT, MAUVE, x as f32 / w);
                    let style = match c {
                        ' ' => Style::new(),
                        '█' => Style::new().fg(color),
                        _ if logo.len() > 3 => Style::new().fg(blend(color, BG, 0.55)),
                        _ => Style::new().fg(color).add_modifier(Modifier::BOLD),
                    };
                    Span::styled(c.to_string(), style)
                })
                .collect();
            Line::from(spans)
        })
        .collect()
}
