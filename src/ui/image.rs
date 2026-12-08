//! Imágenes en la terminal.
//!
//! En el prototipo las imágenes se generan por código y se dibujan con
//! "medios bloques" (▀): cada celda de la terminal muestra dos píxeles, el de
//! arriba con el color del texto y el de abajo con el color de fondo. Funciona
//! en cualquier terminal con color verdadero.
//!
//! En la versión real, `ratatui-image` usará el protocolo gráfico de la
//! terminal (Kitty, iTerm2, Sixel) para mostrar las imágenes a resolución
//! completa, y los medios bloques quedarán como alternativa.

use std::f32::consts::PI;

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use crate::model::Picture;

type Rgb = (f32, f32, f32);

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, a.2 + (b.2 - a.2) * t)
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Gradiente con varias paradas: `stops` son (posición, color).
fn gradient(stops: &[(f32, Rgb)], x: f32) -> Rgb {
    for pair in stops.windows(2) {
        let (p0, c0) = pair[0];
        let (p1, c1) = pair[1];
        if x <= p1 {
            return mix(c0, c1, (x - p0) / (p1 - p0));
        }
    }
    stops.last().unwrap().1
}

/// Color de un píxel. `u` y `v` van de 0 a 1; `aspect` es ancho/alto;
/// `t` es el tiempo en fotogramas (para las animaciones).
fn pixel(picture: Picture, u: f32, v: f32, aspect: f32, t: f32) -> Rgb {
    match picture {
        Picture::Sunset => sunset(u, v, aspect, t),
        Picture::Andes => andes(u, v, aspect),
    }
}

fn sunset(u: f32, v: f32, aspect: f32, t: f32) -> Rgb {
    let horizon = 0.60;
    let (sx, sy) = (0.5, 0.52);
    let dx = (u - sx) * aspect;
    let dy = v - sy;
    let dist = (dx * dx + dy * dy).sqrt();

    if v < horizon {
        // Cielo: de violeta oscuro arriba a naranja en el horizonte.
        let mut c = gradient(
            &[
                (0.0, (38.0, 28.0, 82.0)),
                (0.30, (112.0, 52.0, 120.0)),
                (0.48, (214.0, 96.0, 104.0)),
                (0.60, (252.0, 156.0, 96.0)),
            ],
            v,
        );
        // Resplandor del sol.
        let glow = (-dist * 5.0).exp();
        c = mix(c, (255.0, 196.0, 128.0), glow * 0.75);
        // Sol.
        if dist < 0.11 {
            c = mix((255.0, 236.0, 178.0), (255.0, 200.0, 120.0), dist / 0.11);
        }
        // Nubes finas que se desplazan despacio.
        for (cy, speed, len) in [(0.18, 0.0020, 0.35), (0.30, 0.0035, 0.25), (0.40, 0.0015, 0.30)] {
            let cu = (u + t * speed).fract();
            let wobble = 0.012 * (cu * 9.0).sin();
            let thickness = 0.014 * (1.0 - ((cu - 0.5).abs() / len).min(1.0));
            if (v - cy - wobble).abs() < thickness {
                c = mix(c, (255.0, 178.0, 160.0), 0.55);
            }
        }
        // Acantilado a la izquierda y una isla a la derecha.
        let cliff = if u < 0.30 {
            0.16 * (1.0 - u / 0.30).powf(0.6) + 0.012 * (u * 55.0).sin()
        } else {
            0.0
        };
        let island = if (0.74..0.92).contains(&u) {
            0.045 * ((u - 0.74) / 0.18 * PI).sin()
        } else {
            0.0
        };
        if v > horizon - cliff.max(island) {
            return (44.0, 24.0, 52.0);
        }
        c
    } else {
        // Mar.
        let depth = (v - horizon) / (1.0 - horizon);
        let mut c = mix((92.0, 52.0, 96.0), (16.0, 22.0, 52.0), depth.powf(0.7));
        // Olas: brillos que se mueven.
        let waves = (u * 38.0 + v * 140.0 - t * 0.35).sin() * (v * 70.0 + t * 0.22).sin();
        if waves > 0.72 {
            c = mix(c, (190.0, 120.0, 140.0), 0.35);
        }
        // Reflejo del sol: una franja que se ensancha hacia la orilla.
        let half = 0.035 + 0.16 * depth;
        let rx = (u - sx).abs();
        if rx < half {
            let ripple = (v * 110.0 - t * 0.45 + (u * 30.0 + t * 0.12).sin() * 1.6).sin();
            if ripple > 0.15 {
                let strength = (1.0 - rx / half) * (1.0 - depth * 0.55);
                c = mix(c, (255.0, 196.0, 120.0), strength);
            }
        }
        c
    }
}

fn andes(u: f32, v: f32, aspect: f32) -> Rgb {
    // Cielo.
    let mut c = gradient(&[(0.0, (88.0, 146.0, 214.0)), (0.55, (196.0, 222.0, 244.0))], v);
    let (sx, sy) = (0.78, 0.18);
    let dist = (((u - sx) * aspect).powi(2) + (v - sy).powi(2)).sqrt();
    c = mix(c, (255.0, 250.0, 226.0), (-dist * 9.0).exp());

    // Cordillera del fondo (más clara por la distancia).
    let far = 0.48 - 0.10 * (u * 7.0 + 1.3).sin().abs() - 0.03 * (u * 19.0).sin();
    if v > far {
        c = (150.0, 170.0, 200.0);
        if v < far + 0.03 {
            c = (232.0, 240.0, 250.0);
        }
    }

    // Montañas principales con nieve en las cumbres.
    let ridge = 0.62
        - 0.26 * (u * 4.4 + 0.4).sin().abs().powf(0.8)
        - 0.05 * (u * 13.0 + 2.0).sin()
        - 0.02 * (u * 31.0).sin();
    if v > ridge {
        let face = ((u * 26.0).sin() * 0.5 + 0.5) * 0.35;
        c = mix((92.0, 98.0, 128.0), (54.0, 58.0, 86.0), face);
        let snow = ridge + 0.07 + 0.025 * (u * 47.0).sin();
        if v < snow {
            c = mix((246.0, 249.0, 255.0), (200.0, 212.0, 232.0), face * 1.5);
        }
    }

    // Valle verde en primer plano.
    let valley = 0.80 - 0.035 * (u * 6.0 + 0.7).sin();
    if v > valley {
        let shade = smoothstep(valley, 1.0, v);
        c = mix((92.0, 160.0, 92.0), (40.0, 96.0, 58.0), shade);
    }
    c
}

fn to_color(c: Rgb) -> Color {
    Color::Rgb(c.0 as u8, c.1 as u8, c.2 as u8)
}

/// Columnas que ocupa una imagen 16:9 de `rows` filas.
pub fn natural_width(rows: u16) -> u16 {
    // Cada celda tiene dos píxeles de alto, así que los píxeles son cuadrados.
    (rows as f32 * 2.0 * 16.0 / 9.0).round() as u16
}

/// Dibuja la imagen en `cols` x `rows` celdas.
pub fn render(picture: Picture, cols: u16, rows: u16, frame: u64) -> Vec<Line<'static>> {
    let (w, h) = (cols as f32, rows as f32 * 2.0);
    let aspect = w / h;
    let t = frame as f32;
    (0..rows)
        .map(|row| {
            let spans: Vec<Span> = (0..cols)
                .map(|col| {
                    let u = (col as f32 + 0.5) / w;
                    let top = pixel(picture, u, (row as f32 * 2.0 + 0.5) / h, aspect, t);
                    let bottom = pixel(picture, u, (row as f32 * 2.0 + 1.5) / h, aspect, t);
                    Span::styled("▀", Style::new().fg(to_color(top)).bg(to_color(bottom)))
                })
                .collect();
            Line::from(spans)
        })
        .collect()
}
