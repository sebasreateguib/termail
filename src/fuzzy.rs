//! Búsqueda difusa al estilo fzf: "lcfr" encuentra "LuCía FeRnández".
//!
//! En el prototipo busca sobre los correos en memoria. En la versión real, la
//! búsqueda de texto completo la hará SQLite FTS5 y esto servirá para ordenar
//! y resaltar los resultados.

/// Quita tildes y pasa a minúsculas, para que "lucia" encuentre "Lucía".
pub fn fold(c: char) -> char {
    match c {
        'á' | 'à' | 'ä' | 'â' | 'Á' | 'À' | 'Ä' | 'Â' => 'a',
        'é' | 'è' | 'ë' | 'ê' | 'É' | 'È' | 'Ë' | 'Ê' => 'e',
        'í' | 'ì' | 'ï' | 'î' | 'Í' | 'Ì' | 'Ï' | 'Î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' | 'Ó' | 'Ò' | 'Ö' | 'Ô' => 'o',
        'ú' | 'ù' | 'ü' | 'û' | 'Ú' | 'Ù' | 'Ü' | 'Û' => 'u',
        'ñ' | 'Ñ' => 'n',
        _ => c.to_lowercase().next().unwrap_or(c),
    }
}

/// Busca `query` como subsecuencia de `text`.
///
/// Devuelve la puntuación (más alta = mejor) y las posiciones (en caracteres)
/// que coinciden, para poder resaltarlas.
pub fn fuzzy_match(query: &str, text: &str) -> Option<(i32, Vec<usize>)> {
    let query: Vec<char> = query.chars().filter(|c| !c.is_whitespace()).map(fold).collect();
    if query.is_empty() {
        return Some((0, vec![]));
    }
    let chars: Vec<char> = text.chars().collect();

    let mut positions = Vec::with_capacity(query.len());
    let mut score = 0;
    let mut qi = 0;
    let mut prev: Option<usize> = None;

    for (i, &c) in chars.iter().enumerate() {
        if qi == query.len() {
            break;
        }
        if fold(c) != query[qi] {
            continue;
        }
        score += 1;
        // Letras seguidas valen más: "fact" en "factura".
        if prev == Some(i.wrapping_sub(1)) {
            score += 5;
        }
        // Inicio de palabra también: "lf" en "Lucía Fernández".
        if i == 0 || !chars[i - 1].is_alphanumeric() {
            score += 3;
        }
        positions.push(i);
        prev = Some(i);
        qi += 1;
    }

    if qi < query.len() {
        return None;
    }
    // Penaliza coincidencias muy dispersas.
    let spread = positions.last().unwrap() - positions[0];
    score -= (spread / 4) as i32;
    Some((score, positions))
}

/// Búsqueda simple de una palabra dentro de un texto largo (el cuerpo del
/// correo), ignorando tildes y mayúsculas.
pub fn contains(haystack: &str, needle: &str) -> bool {
    let needle: String = needle.trim().chars().map(fold).collect();
    if needle.is_empty() {
        return false;
    }
    let haystack: String = haystack.chars().map(fold).collect();
    haystack.contains(&needle)
}
