//! Utilidades de texto para dibujar: ancho real en la terminal, recortar,
//! ajustar líneas y resaltar coincidencias.

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Ancho en columnas de la terminal (no en bytes ni en caracteres).
pub fn width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

/// Recorta `s` para que ocupe como mucho `max` columnas, añadiendo "…".
pub fn truncate(s: &str, max: usize) -> String {
    if width(s) <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > max - 1 {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// Ajusta un texto a un ancho dado, partiendo por palabras.
/// Respeta los saltos de línea que ya tenga.
pub fn wrap(s: &str, max: usize) -> Vec<String> {
    let max = max.max(1);
    let mut lines = Vec::new();
    for paragraph in s.split('\n') {
        let mut line = String::new();
        let mut line_w = 0;
        for word in paragraph.split(' ') {
            let w = width(word);
            if line_w > 0 && line_w + 1 + w > max {
                lines.push(std::mem::take(&mut line));
                line_w = 0;
            }
            if line_w > 0 {
                line.push(' ');
                line_w += 1;
            }
            // Palabras más largas que la línea entera (URLs) se cortan.
            if w > max {
                for c in word.chars() {
                    let cw = c.width().unwrap_or(0);
                    if line_w + cw > max {
                        lines.push(std::mem::take(&mut line));
                        line_w = 0;
                    }
                    line.push(c);
                    line_w += cw;
                }
            } else {
                line.push_str(word);
                line_w += w;
            }
        }
        lines.push(line);
    }
    lines
}

/// Una línea con contenido a la izquierda y a la derecha, rellenando el
/// espacio entre ambos.
pub fn spread(mut left: Vec<Span<'static>>, right: Vec<Span<'static>>, total: usize) -> Line<'static> {
    let lw: usize = left.iter().map(|s| width(&s.content)).sum();
    let rw: usize = right.iter().map(|s| width(&s.content)).sum();
    let gap = total.saturating_sub(lw + rw);
    left.push(Span::raw(" ".repeat(gap)));
    left.extend(right);
    Line::from(left)
}

/// Divide `text` en tramos, aplicando `hl` a los caracteres en `hits`.
pub fn highlighted(text: &str, hits: &[usize], base: Style, hl: Style) -> Vec<Span<'static>> {
    if hits.is_empty() {
        return vec![Span::styled(text.to_string(), base)];
    }
    let mut spans = Vec::new();
    let mut current = String::new();
    let mut current_hl = false;
    for (i, c) in text.chars().enumerate() {
        let is_hl = hits.contains(&i);
        if is_hl != current_hl && !current.is_empty() {
            let style = if current_hl { hl } else { base };
            spans.push(Span::styled(std::mem::take(&mut current), style));
        }
        current_hl = is_hl;
        current.push(c);
    }
    if !current.is_empty() {
        spans.push(Span::styled(current, if current_hl { hl } else { base }));
    }
    spans
}

/// Recorta una lista de tramos a un ancho máximo.
pub fn truncate_spans(spans: Vec<Span<'static>>, max: usize) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    let mut used = 0;
    for span in spans {
        let w = width(&span.content);
        if used + w <= max {
            used += w;
            out.push(span);
        } else {
            let rest = max.saturating_sub(used);
            if rest > 0 {
                out.push(Span::styled(truncate(&span.content, rest), span.style));
            }
            break;
        }
    }
    out
}

/// Resalta las referencias a enlaces ("[1]", "[2]"…) dentro de un texto.
pub fn with_link_refs(text: &str, base: Style, link: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('[') {
        let after = &rest[start + 1..];
        let digits = after.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits > 0 && after[digits..].starts_with(']') {
            if start > 0 {
                spans.push(Span::styled(rest[..start].to_string(), base));
            }
            let end = start + 1 + digits + 1;
            spans.push(Span::styled(rest[start..end].to_string(), link));
            rest = &rest[end..];
        } else {
            spans.push(Span::styled(rest[..=start].to_string(), base));
            rest = &rest[start + 1..];
        }
    }
    if !rest.is_empty() {
        spans.push(Span::styled(rest.to_string(), base));
    }
    spans
}

/// 1109 → "1,109".
pub fn thousands(n: u32) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}
