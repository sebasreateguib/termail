//! Paleta de colores de termail.
//!
//! Todos los colores de la interfaz salen de aquí, para poder cambiar el
//! tema en un solo sitio (y más adelante, cargarlo desde la configuración).

use ratatui::style::Color;

/// Fondo general.
pub const BG: Color = Color::Rgb(19, 20, 29);
/// Fondo de las ventanas flotantes (búsqueda, redactar…).
pub const BG_RAISED: Color = Color::Rgb(26, 27, 39);
/// Fila seleccionada.
pub const SELECTION: Color = Color::Rgb(39, 42, 61);
/// Bordes de los paneles sin foco.
pub const BORDER: Color = Color::Rgb(64, 68, 94);

/// Texto principal.
pub const TEXT: Color = Color::Rgb(222, 226, 242);
/// Texto secundario.
pub const SUBTEXT: Color = Color::Rgb(165, 171, 199);
/// Texto apagado: fechas, pistas, separadores.
pub const MUTED: Color = Color::Rgb(106, 111, 140);

/// Color principal: foco, teclas, enlaces.
pub const ACCENT: Color = Color::Rgb(137, 170, 245);
/// Correos sin leer y avisos de "nuevo".
pub const PEACH: Color = Color::Rgb(246, 169, 128);
pub const GREEN: Color = Color::Rgb(164, 216, 150);
pub const RED: Color = Color::Rgb(238, 134, 151);
pub const YELLOW: Color = Color::Rgb(238, 211, 158);
pub const MAUVE: Color = Color::Rgb(197, 160, 246);
pub const TEAL: Color = Color::Rgb(139, 213, 202);

/// Colores para los avatares (se elige uno según el nombre).
const AVATARS: [Color; 6] = [ACCENT, PEACH, GREEN, MAUVE, TEAL, YELLOW];

pub fn avatar_color(name: &str) -> Color {
    let hash = name.bytes().fold(0usize, |acc, b| acc.wrapping_mul(31).wrapping_add(b as usize));
    AVATARS[hash % AVATARS.len()]
}

/// Mezcla dos colores RGB. `t = 0.0` devuelve `a`, `t = 1.0` devuelve `b`.
pub fn blend(a: Color, b: Color, t: f32) -> Color {
    match (a, b) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => {
            let mix = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
            Color::Rgb(mix(r1, r2), mix(g1, g2), mix(b1, b2))
        }
        _ => a,
    }
}
