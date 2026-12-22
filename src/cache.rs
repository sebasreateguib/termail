//! Los correos ya descargados, guardados en el equipo (SQLite), para que termail abra
//! al instante, se puedan leer sin conexión y se pueda buscar en todos.
//!
//! Hay dos clases: los que salen en las listas (`listed`), que son los más recientes, y
//! el resto del correo, que solo sale al buscar ([`Searcher`]).
//!
//! Es solo una copia: manda el servidor. Lo escribe el hilo del worker, y únicamente con
//! lo que el servidor ya dijo o confirmó. Por eso un fallo aquí nunca es grave: lo que
//! falte se descarga otra vez, y lo que sobre se quita en la siguiente revisión.
//!
//! Los correos quedan sin cifrar, como en cualquier cliente de correo: la carpeta y el
//! archivo solo los puede leer el usuario, y `termail logout` los borra.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, Row, params};

use crate::backend::{Mark, MessageState};
use crate::model::{Attachment, Block, Email, Folder, Tab};

type Result<T> = rusqlite::Result<T>;

/// Si cambia lo que se guarda, se sube: la caché vieja se tira y se descarga de nuevo.
const VERSION: i64 = 2;
const FILE: &str = "mail.db";

const SCHEMA: &str = "
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
-- Los uid solo valen mientras no cambie `validity` (UIDVALIDITY).
CREATE TABLE folders (folder TEXT PRIMARY KEY, validity INTEGER NOT NULL);
-- `id` crece con la fecha (ver `date_id`): buscar «lo más reciente» es recorrer el índice
-- al revés. `body` va al final para no leerlo cuando solo se quiere lo demás.
CREATE TABLE messages (
    id INTEGER PRIMARY KEY, listed INTEGER NOT NULL,
    folder TEXT NOT NULL, uid INTEGER NOT NULL, tab TEXT NOT NULL,
    unread INTEGER NOT NULL, starred INTEGER NOT NULL, received_at INTEGER NOT NULL,
    sender TEXT NOT NULL, addr TEXT NOT NULL, recipients TEXT NOT NULL,
    subject TEXT NOT NULL, preview TEXT NOT NULL, partial INTEGER,
    attachments TEXT NOT NULL, message_id TEXT, in_reply_to TEXT, body TEXT NOT NULL,
    UNIQUE (folder, uid)
);
CREATE INDEX listed ON messages (id) WHERE listed;
-- Solo el índice, sin otra copia del texto. Sin tildes: «lucia» encuentra «Lucía».
CREATE VIRTUAL TABLE search USING fts5(
    sender, subject, body, content='', contentless_delete=1, tokenize='unicode61 remove_diacritics 2', prefix='2 3'
);
CREATE TRIGGER forget AFTER DELETE ON messages BEGIN DELETE FROM search WHERE rowid = old.id; END;";

/// Cuántos resultados se miran como mucho en cada búsqueda.
const MAX_HITS: u32 = 300;

/// Lo que había guardado al arrancar.
#[derive(Default)]
pub struct Saved {
    pub emails: Vec<Email>,
    /// Las cifras del resumen, si se guardaron: (actividad, total de la bandeja).
    pub figures: Option<([u32; 14], u32)>,
}

pub struct Cache {
    db: Connection,
    path: PathBuf,
}

/// Busca en todo lo guardado. Lo usa la interfaz, con su propia conexión de solo
/// lectura: no espera al hilo del worker, ni este a ella.
pub struct Searcher {
    db: Connection,
}

/// Un correo encontrado, sin su texto (se lee al abrirlo).
pub struct Found {
    pub email: Email,
    /// Las palabras están en el remitente o el asunto, no solo en el texto.
    pub in_header: bool,
}

/// La carpeta de cachés del sistema: no entra en las copias de seguridad.
fn default_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let base = if cfg!(target_os = "macos") {
        home.join("Library/Caches")
    } else {
        std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(".cache"))
    };
    Some(base.join("termail"))
}

/// La caché de esta cuenta y lo que tenía guardado. `None` si no se puede usar: termail
/// funciona igual, solo que descarga todo al abrir.
pub fn open_default(address: &str, keep: u32) -> Option<(Cache, Saved)> {
    open(&default_dir()?, address, keep)
}

/// Borra del equipo todos los correos guardados. `false` si no había ninguno.
pub fn erase_default() -> io::Result<bool> {
    default_dir().map_or(Ok(false), |dir| erase(&dir))
}

fn erase(dir: &Path) -> io::Result<bool> {
    let mut found = false;
    // `-wal` y `-shm` son de SQLite: también llevan correos.
    for suffix in ["", "-wal", "-shm"] {
        match fs::remove_file(dir.join(format!("{FILE}{suffix}"))) {
            Ok(()) => found = true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(found)
}

/// Abre la caché de `dir`. Conserva los `keep` correos más recientes de cada carpeta (o
/// pestaña) y olvida el resto, para que no crezca sin fin.
fn open(dir: &Path, address: &str, keep: u32) -> Option<(Cache, Saved)> {
    let attempt = || {
        let mut cache = Cache::open(dir, address)?;
        let saved = cache.load(keep)?;
        Ok((cache, saved))
    };
    match attempt() {
        Ok(ok) => Some(ok),
        // Un archivo estropeado no se arregla solo: se empieza de nuevo. Con otros
        // problemas (disco lleno, otro termail usándolo) no se borra nada.
        Err(rusqlite::Error::SqliteFailure(e, _)) if matches!(e.code, ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt) => {
            erase(dir).ok()?;
            attempt().ok()
        }
        Err(_) => None,
    }
}

impl Cache {
    fn open(dir: &Path, address: &str) -> Result<Self> {
        let path = dir.join(FILE);
        private_file(dir, &path).map_err(|_| rusqlite::Error::InvalidPath(path.clone()))?;
        let mut db = Connection::open(&path)?;
        // Puede haber dos termail abiertos.
        db.busy_timeout(Duration::from_secs(2))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        // Lo borrado se sobrescribe: un correo eliminado no se queda escondido en el archivo.
        db.pragma_update(None, "secure_delete", "ON")?;

        let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let owner: Option<String> =
            if version == VERSION { db.query_row("SELECT value FROM meta WHERE key = 'account'", [], |r| r.get(0)).ok() } else { None };
        // De otra versión o de otra cuenta: no sirve.
        if owner.as_deref() != Some(address) {
            let tx = db.transaction()?;
            tx.execute_batch("DROP TABLE IF EXISTS meta; DROP TABLE IF EXISTS folders; DROP TABLE IF EXISTS messages; DROP TABLE IF EXISTS search;")?;
            tx.execute_batch(SCHEMA)?;
            tx.execute("INSERT INTO meta VALUES ('account', ?1)", [address])?;
            tx.pragma_update(None, "user_version", VERSION)?;
            tx.commit()?;
        }
        Ok(Self { db, path })
    }

    fn load(&mut self, keep: u32) -> Result<Saved> {
        self.write(|tx| {
            tx.execute(
                "UPDATE messages SET listed = 0 WHERE id IN (
                    SELECT id FROM (SELECT id, row_number() OVER (PARTITION BY folder, tab ORDER BY id DESC) AS n FROM messages WHERE listed)
                    WHERE n > ?1)",
                [keep],
            )?;
            // En la papelera y el spam no se busca: lo que ya no sale en la lista sobra.
            tx.execute("DELETE FROM messages WHERE (NOT listed AND folder IN ('trash', 'spam')) OR folder NOT IN (SELECT folder FROM folders)", [])
        })?;
        let mut query = self.db.prepare("SELECT * FROM messages WHERE listed ORDER BY id DESC")?;
        let rows = query.query_map([], |r| Ok(email_from(r)))?;
        // Una fila que no se entienda se salta: se descargará otra vez.
        let emails = rows.filter_map(|r| r.and_then(|e| e).transpose()).collect::<Result<_>>()?;
        Ok(Saved { emails, figures: self.figures(jiff::ZonedDateTime::now().date()) })
    }

    /// El UIDVALIDITY con el que se guardó cada carpeta.
    pub fn validities(&self) -> HashMap<Folder, u32> {
        let read = || -> Result<Vec<(String, u32)>> {
            self.db.prepare("SELECT folder, validity FROM folders")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
        };
        read().unwrap_or_default().into_iter().filter_map(|(f, v)| Some((folder_from(&f)?, v))).collect()
    }

    // ── Escribir ────────────────────────────────────────────────────────
    //
    // Los errores no se miran: ver el comentario del principio.

    /// Anota el UIDVALIDITY de una carpeta. Si `reset`, olvida lo que tuviera de ella.
    pub fn set_validity(&mut self, folder: Folder, validity: u32, reset: bool) {
        let _ = self.write(|tx| {
            if reset {
                tx.execute("DELETE FROM messages WHERE folder = ?1", [folder_key(folder)])?;
            }
            tx.execute("INSERT OR REPLACE INTO folders VALUES (?1, ?2)", params![folder_key(folder), validity])
        });
    }

    /// Olvida una carpeta que ya no existe en la cuenta.
    pub fn forget_folder(&mut self, folder: Folder) {
        let _ = self.write(|tx| {
            tx.execute("DELETE FROM messages WHERE folder = ?1", [folder_key(folder)])?;
            tx.execute("DELETE FROM folders WHERE folder = ?1", [folder_key(folder)])
        });
    }

    /// Guarda correos que salen en las listas.
    pub fn add(&mut self, emails: &[Email]) {
        let _ = self.insert(emails, true);
    }

    /// Guarda correos que solo salen al buscar. Los que ya estaban se quedan como están.
    /// Aquí sí importa si falla: se volvería a descargar lo mismo sin parar.
    pub fn add_for_search(&mut self, emails: &[Email]) -> Result<()> {
        self.insert(emails, false)
    }

    fn insert(&mut self, emails: &[Email], listed: bool) -> Result<()> {
        self.write(|tx| {
            let mut exists = tx.prepare("SELECT 1 FROM messages WHERE folder = ?1 AND uid = ?2")?;
            let mut delete = tx.prepare("DELETE FROM messages WHERE folder = ?1 AND uid = ?2")?;
            let mut insert = tx.prepare("INSERT INTO messages VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)")?;
            for e in emails.iter().filter(|e| e.uid != 0) {
                let key = params![folder_key(e.folder), e.uid];
                if listed {
                    delete.execute(key)?;
                } else if exists.exists(key)? {
                    continue;
                }
                let id = date_id(tx, e)?;
                insert.execute(params![
                    id,
                    listed,
                    folder_key(e.folder),
                    e.uid,
                    tab_key(e.tab),
                    e.unread,
                    e.starred,
                    e.received_at.as_microsecond(),
                    e.from,
                    e.addr,
                    e.to,
                    e.subject,
                    e.preview,
                    e.partial,
                    attachments_text(&e.attachments),
                    e.message_id,
                    e.in_reply_to,
                    body_text(&e.body),
                ])?;
                index(tx, id, &format!("{} {}", e.from, e.addr), &e.subject, &e.body)?;
            }
            Ok(())
        })
    }

    /// Los que ya están guardados de entre estos: pasan a salir en las listas y no hace
    /// falta descargarlos.
    pub fn list(&mut self, folder: Folder, uids: &[u32]) -> Vec<Email> {
        self.write(|tx| {
            let mut update = tx.prepare("UPDATE messages SET listed = 1 WHERE folder = ?1 AND uid = ?2 RETURNING *")?;
            let mut out = vec![];
            for uid in uids {
                out.extend(update.query_row(params![folder_key(folder), uid], email_from).optional()?.flatten());
            }
            Ok(out)
        })
        .unwrap_or_default()
    }

    /// Compara lo guardado de una carpeta con todo lo que hay en ella: quita lo que ya no
    /// está y pone las marcas al día. Devuelve los uid que faltan por guardar.
    pub fn reconcile(&mut self, folder: Folder, all: &[MessageState]) -> Result<Vec<u32>> {
        let stored: HashSet<u32> =
            self.db.prepare("SELECT uid FROM messages WHERE folder = ?1")?.query_map([folder_key(folder)], |r| r.get(0))?.collect::<Result<_>>()?;
        let there: HashSet<u32> = all.iter().map(|m| m.uid).collect();
        self.remove(folder, stored.difference(&there).copied());
        self.update(folder, all);
        Ok(there.difference(&stored).copied().collect())
    }

    /// Anota cuántos correos hay en total, para decir cuánto falta por guardar.
    pub fn set_search_total(&mut self, total: u32) {
        let _ = self.db.execute("INSERT OR REPLACE INTO meta VALUES ('search_total', ?1)", [total.to_string()]);
    }

    pub fn searcher(&self) -> Option<Searcher> {
        let db = Connection::open_with_flags(&self.path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()?;
        db.busy_timeout(Duration::from_millis(200)).ok()?;
        Some(Searcher { db })
    }

    /// Pone las marcas y pestañas como las dice el servidor.
    pub fn update(&mut self, folder: Folder, messages: &[MessageState]) {
        let _ = self.write(|tx| {
            let mut update = tx.prepare(
                "UPDATE messages SET unread = ?3, starred = ?4, tab = ?5
                 WHERE folder = ?1 AND uid = ?2 AND (unread, starred, tab) IS NOT (?3, ?4, ?5)",
            )?;
            for m in messages {
                update.execute(params![folder_key(folder), m.uid, m.unread, m.starred, tab_key(m.tab)])?;
            }
            Ok(())
        });
    }

    pub fn remove(&mut self, folder: Folder, uids: impl IntoIterator<Item = u32>) {
        let _ = self.write(|tx| {
            let mut delete = tx.prepare("DELETE FROM messages WHERE folder = ?1 AND uid = ?2")?;
            for uid in uids {
                delete.execute(params![folder_key(folder), uid])?;
            }
            Ok(())
        });
    }

    pub fn set_mark(&mut self, folder: Folder, uids: &[u32], mark: Mark, on: bool) {
        let (column, value) = match mark {
            Mark::Seen => ("unread", !on),
            Mark::Flagged => ("starred", on),
        };
        let _ = self.write(|tx| {
            let mut update = tx.prepare(&format!("UPDATE messages SET {column} = ?3 WHERE folder = ?1 AND uid = ?2"))?;
            for uid in uids {
                update.execute(params![folder_key(folder), uid, value])?;
            }
            Ok(())
        });
    }

    /// El servidor movió estos mensajes. Solo se conservan los que dijo a qué uid fueron.
    /// `listed`: si la carpeta de destino es de las que salen en las listas.
    pub fn move_to(&mut self, from: Folder, uids: &[u32], to: Folder, pairs: &[(u32, u32)], listed: bool) {
        let _ = self.write(|tx| {
            let mut update = tx.prepare("UPDATE messages SET folder = ?3, uid = ?4, listed = ?5 WHERE folder = ?1 AND uid = ?2")?;
            let mut delete = tx.prepare("DELETE FROM messages WHERE folder = ?1 AND uid = ?2")?;
            for (old, new) in pairs.iter().filter(|(old, new)| (from, old) != (to, new)) {
                delete.execute(params![folder_key(to), new])?;
                update.execute(params![folder_key(from), old, folder_key(to), new, listed])?;
            }
            for uid in uids.iter().filter(|u| !pairs.iter().any(|(old, _)| old == *u)) {
                delete.execute(params![folder_key(from), uid])?;
            }
            Ok(())
        });
    }

    /// El texto entero de un correo que se guardó cortado.
    pub fn set_text(&mut self, folder: Folder, uid: u32, body: &[Block], preview: &str) {
        let _ = self.write(|tx| {
            let row = tx.query_row(
                "UPDATE messages SET body = ?3, preview = ?4, partial = NULL WHERE folder = ?1 AND uid = ?2 RETURNING id, sender || ' ' || addr, subject",
                params![folder_key(folder), uid, body_text(body), preview],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
            );
            let (id, sender, subject) = row?;
            tx.execute("DELETE FROM search WHERE rowid = ?1", [id])?;
            index(tx, id, &sender, &subject, body)
        });
    }

    /// Guarda las cifras del resumen, con el día al que corresponden.
    pub fn set_figures(&mut self, today: Date, activity: &[u32; 14], total: u32) {
        let value = serde_json::json!([today.to_string(), activity, total]).to_string();
        let _ = self.db.execute("INSERT OR REPLACE INTO meta VALUES ('figures', ?1)", [value]);
    }

    /// Las cifras guardadas, corridas los días que hayan pasado desde entonces.
    fn figures(&self, today: Date) -> Option<([u32; 14], u32)> {
        let text: String = self.db.query_row("SELECT value FROM meta WHERE key = 'figures'", [], |r| r.get(0)).ok()?;
        let (day, activity, total): (String, [u32; 14], u32) = serde_json::from_str(&text).ok()?;
        let passed = usize::try_from((today - day.parse::<Date>().ok()?).get_days()).unwrap_or(0);
        Some((std::array::from_fn(|i| activity.get(i + passed).copied().unwrap_or(0)), total))
    }

    fn write<T>(&mut self, f: impl FnOnce(&rusqlite::Transaction) -> Result<T>) -> Result<T> {
        let tx = self.db.transaction()?;
        let out = f(&tx)?;
        tx.commit()?;
        Ok(out)
    }
}

impl Searcher {
    /// Los más recientes que tienen todas las palabras (vale el principio de cada una).
    pub fn search(&self, query: &str) -> Vec<Found> {
        self.try_search(query).unwrap_or_default()
    }

    fn try_search(&self, query: &str) -> Result<Vec<Found>> {
        let Some(words) = fts_query(query) else { return Ok(vec![]) };
        let mut ids = self.db.prepare_cached("SELECT rowid FROM search WHERE search MATCH ?1 ORDER BY rowid DESC LIMIT ?2")?;
        let mut run = |q: &str| -> Result<Vec<i64>> { ids.query_map(params![q, MAX_HITS], |r| r.get(0))?.collect() };
        let header = run(&format!("{{sender subject}} : ({words})"))?;
        let anywhere = run(&words)?;

        let in_header: HashSet<i64> = header.iter().copied().collect();
        let rest = anywhere.into_iter().filter(|id| !in_header.contains(id));
        // Sin `body`: puede ser largo, y para la lista de resultados no hace falta.
        let mut row = self.db.prepare_cached(
            "SELECT folder, uid, tab, unread, starred, received_at, sender, addr, recipients, subject, preview, partial, attachments,
                    message_id, in_reply_to, '[]' AS body FROM messages WHERE id = ?1 AND folder NOT IN ('trash', 'spam')",
        )?;
        let mut out = Vec::new();
        for (id, in_header) in header.iter().map(|&id| (id, true)).chain(rest.map(|id| (id, false))) {
            if let Some(email) = row.query_row([id], email_from).optional()?.flatten() {
                out.push(Found { email, in_header });
            }
        }
        Ok(out)
    }

    /// Un correo entero.
    pub fn email(&self, folder: Folder, uid: u32) -> Option<Email> {
        self.db.query_row("SELECT * FROM messages WHERE folder = ?1 AND uid = ?2", params![folder_key(folder), uid], email_from).ok().flatten()
    }

    /// (cuántos correos se pueden buscar, cuántos hay). `None` si aún no se sabe.
    pub fn coverage(&self) -> Option<(u32, u32)> {
        let total: String = self.db.query_row("SELECT value FROM meta WHERE key = 'search_total'", [], |r| r.get(0)).ok()?;
        let stored = self.db.query_row("SELECT count(*) FROM messages WHERE folder NOT IN ('trash', 'spam')", [], |r| r.get(0)).ok()?;
        Some((stored, total.parse().ok()?))
    }
}

/// `rust "fer` → `"rust"* "fer"*`: cada palabra entre comillas, para que nada de lo que
/// se escriba se tome como parte del lenguaje de búsqueda.
fn fts_query(typed: &str) -> Option<String> {
    let words: Vec<String> = typed
        .split_whitespace()
        .filter(|w| w.chars().any(char::is_alphanumeric))
        .map(|w| format!("\"{}\"*", w.replace('"', "\"\"")))
        .collect();
    (!words.is_empty()).then(|| words.join(" "))
}

/// Un número para la fila que crece con la fecha: los segundos y, detrás, sitio para
/// distinguir los correos que llegaron en el mismo.
fn date_id(tx: &rusqlite::Transaction, e: &Email) -> Result<i64> {
    let first = (e.received_at.as_second().max(0) << 20) | i64::from(e.uid & 0xF_FFFF);
    let mut taken = tx.prepare_cached("SELECT 1 FROM messages WHERE id = ?1")?;
    let mut id = first;
    while taken.exists([id])? {
        id += 1;
    }
    Ok(id)
}

fn index(tx: &rusqlite::Transaction, id: i64, sender: &str, subject: &str, body: &[Block]) -> Result<()> {
    let text = body.iter().map(crate::compose::block_text).collect::<Vec<_>>().join("\n");
    tx.prepare_cached("INSERT INTO search (rowid, sender, subject, body) VALUES (?1, ?2, ?3, ?4)")?.execute(params![id, sender, subject, text])?;
    Ok(())
}

/// Crea la carpeta y el archivo de forma que solo los lea el usuario. SQLite crea los
/// suyos (`-wal`, `-shm`) con los mismos permisos.
fn private_file(dir: &Path, path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    }
    builder.recursive(true).create(dir)?;
    options.append(true).create(true).open(path)?;
    Ok(())
}

// ── De un correo a una fila, y al revés ─────────────────────────────────
//
// Estas claves están escritas en el disco: no son los nombres de la interfaz.

fn folder_key(f: Folder) -> &'static str {
    match f {
        Folder::Inbox => "inbox",
        Folder::Screener => "screener",
        Folder::Starred => "starred",
        Folder::Sent => "sent",
        Folder::Drafts => "drafts",
        Folder::Archive => "archive",
        Folder::Spam => "spam",
        Folder::Trash => "trash",
    }
}

fn folder_from(key: &str) -> Option<Folder> {
    Folder::ALL.into_iter().find(|&f| folder_key(f) == key)
}

fn tab_key(t: Tab) -> &'static str {
    match t {
        Tab::Primary => "primary",
        Tab::Promotions => "promotions",
        Tab::Social => "social",
        Tab::Updates => "updates",
    }
}

/// El texto como `[["t", "un párrafo"], ["q", "una cita"]]`. Los correos de un servidor
/// solo tienen esos dos bloques; los demás (datos de prueba) se guardan como texto.
fn body_text(body: &[Block]) -> String {
    let blocks: Vec<(&str, String)> = body
        .iter()
        .map(|b| match b {
            Block::Quote(s) => ("q", s.clone()),
            other => ("t", crate::compose::block_text(other)),
        })
        .collect();
    serde_json::to_string(&blocks).unwrap_or_default()
}

fn attachments_text(attachments: &[Attachment]) -> String {
    let list: Vec<(&str, &str, &[u32])> = attachments.iter().map(|a| (a.name.as_str(), a.size.as_str(), a.part.as_slice())).collect();
    serde_json::to_string(&list).unwrap_or_default()
}

/// `Ok(None)` si la fila no se entiende.
fn email_from(r: &Row) -> Result<Option<Email>> {
    let (folder, tab): (String, String) = (r.get("folder")?, r.get("tab")?);
    let (body, attachments): (String, String) = (r.get("body")?, r.get("attachments")?);
    let parse = || {
        let blocks: Vec<(String, String)> = serde_json::from_str(&body).ok()?;
        let files: Vec<(String, String, Vec<u32>)> = serde_json::from_str(&attachments).ok()?;
        Some((
            folder_from(&folder)?,
            Tab::ALL.into_iter().find(|&t| tab_key(t) == tab)?,
            blocks.into_iter().map(|(kind, text)| if kind == "q" { Block::Quote(text) } else { Block::Text(text) }).collect(),
            files.into_iter().map(|(name, size, part)| Attachment { name, size, part }).collect(),
        ))
    };
    let Some((folder, tab, body, attachments)) = parse() else { return Ok(None) };
    Ok(Some(Email {
        id: 0,
        folder,
        tab,
        uid: r.get("uid")?,
        from: r.get("sender")?,
        addr: r.get("addr")?,
        to: r.get("recipients")?,
        subject: r.get("subject")?,
        preview: r.get("preview")?,
        received_at: Timestamp::from_microsecond(r.get("received_at")?).unwrap_or(Timestamp::UNIX_EPOCH),
        unread: r.get("unread")?,
        starred: r.get("starred")?,
        labels: vec![],
        attachments,
        body,
        partial: r.get("partial")?,
        message_id: r.get("message_id")?,
        in_reply_to: r.get("in_reply_to")?,
    }))
}

/// Los uid guardados de cada carpeta.
pub fn uids_of(emails: &[Email]) -> HashMap<Folder, HashSet<u32>> {
    let mut out: HashMap<Folder, HashSet<u32>> = HashMap::new();
    for e in emails {
        out.entry(e.folder).or_default().insert(e.uid);
    }
    out
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Una carpeta temporal que se borra al terminar la prueba.
    pub struct TempDir(PathBuf);

    impl TempDir {
        pub fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            Self(std::env::temp_dir().join(format!("termail-cache-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))))
        }

        pub fn open(&self, address: &str, keep: u32) -> (Cache, Saved) {
            open(&self.0, address, keep).expect("la caché se abre")
        }

        pub fn emails(&self) -> Vec<Email> {
            self.open("yo@ejemplo.com", 1000).1.emails
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const ME: &str = "yo@ejemplo.com";

    fn email(uid: u32, folder: Folder) -> Email {
        Email {
            id: 0,
            folder,
            tab: Tab::Updates,
            uid,
            from: "Lucía «Ñ» Fernández".into(),
            addr: "lucia@x.com".into(),
            to: "yo@ejemplo.com, otra@x.com".into(),
            subject: format!("Asunto {uid}'; DROP TABLE messages; --"),
            preview: "hola".into(),
            received_at: Timestamp::from_second(1_800_000_000 + i64::from(uid)).unwrap(),
            unread: true,
            starred: false,
            labels: vec![],
            attachments: vec![Attachment { name: "acta \"final\".pdf".into(), size: "2 MB".into(), part: vec![1, 3] }],
            body: vec![Block::Text("hola\n\"tú\" 🎉".into()), Block::Quote("lo de antes".into())],
            partial: Some(300_000),
            message_id: Some(format!("{uid}@x.com")),
            in_reply_to: None,
        }
    }

    fn with(dir: &TempDir, emails: &[Email]) -> Cache {
        let (mut cache, _) = dir.open(ME, 100);
        for f in Folder::ALL {
            cache.set_validity(f, 7, false);
        }
        cache.add(emails);
        cache
    }

    #[test]
    fn an_email_comes_back_exactly_as_it_was() {
        let dir = TempDir::new();
        let original = email(5, Folder::Inbox);
        drop(with(&dir, &[original.clone(), email(0, Folder::Sent)]));
        let back = dir.emails();
        // Una copia local sin uid no se guarda.
        assert_eq!(back.len(), 1);
        assert_eq!(format!("{:?}", back[0]), format!("{original:?}"));
    }

    #[test]
    fn changes_confirmed_by_the_server_are_kept() {
        let dir = TempDir::new();
        let mut c = with(&dir, &[email(1, Folder::Inbox), email(2, Folder::Inbox), email(3, Folder::Inbox), email(4, Folder::Inbox)]);
        c.set_mark(Folder::Inbox, &[1], Mark::Seen, true);
        c.set_mark(Folder::Inbox, &[1], Mark::Flagged, true);
        // Del 3 el servidor no dijo el uid nuevo: se olvida, ya se descargará.
        c.move_to(Folder::Inbox, &[2, 3], Folder::Trash, &[(2, 90)], true);
        c.set_text(Folder::Inbox, 1, &[Block::Text("entero".into())], "entero");
        c.update(Folder::Inbox, &[MessageState { uid: 4, unread: false, starred: true, tab: Tab::Social }]);
        drop(c);
        let back = dir.emails();
        let of = |f, uid| back.iter().find(|e| e.folder == f && e.uid == uid).unwrap();
        assert_eq!(back.len(), 3);
        let one = of(Folder::Inbox, 1);
        assert!(!one.unread && one.starred && one.partial.is_none() && one.preview == "entero");
        assert_eq!(of(Folder::Trash, 90).message_id.as_deref(), Some("2@x.com"));
        let four = of(Folder::Inbox, 4);
        assert!(!four.unread && four.starred && four.tab == Tab::Social);
        let (mut c, _) = dir.open(ME, 100);
        c.remove(Folder::Inbox, [1, 4]);
        drop(c);
        assert_eq!(dir.emails().len(), 1);
    }

    #[test]
    fn only_the_most_recent_are_kept() {
        let dir = TempDir::new();
        drop(with(&dir, &(1..=10).map(|n| email(n, Folder::Inbox)).chain([email(1, Folder::Sent)]).collect::<Vec<_>>()));
        let (_, saved) = dir.open(ME, 3);
        assert_eq!(saved.emails.iter().map(|e| (e.folder, e.uid)).collect::<Vec<_>>(), [10, 9, 8].map(|n| (Folder::Inbox, n)).into_iter().chain([(Folder::Sent, 1)]).collect::<Vec<_>>());
        assert_eq!(dir.emails().len(), 4);
    }

    /// Los uid que encuentra, en orden, con un `*` si está en el remitente o el asunto.
    fn search(c: &Cache, q: &str) -> Vec<String> {
        c.searcher().unwrap().search(q).iter().map(|f| format!("{}{}", f.email.uid, if f.in_header { "*" } else { "" })).collect()
    }

    fn about(uid: u32, folder: Folder, subject: &str, text: &str) -> Email {
        Email { subject: subject.into(), body: vec![Block::Text(text.into())], ..email(uid, folder) }
    }

    #[test]
    fn it_searches_everything_stored() {
        let dir = TempDir::new();
        let mut c = with(&dir, &[about(9, Folder::Inbox, "Hola", "la factura de diciembre")]);
        c.add_for_search(&[
            about(1, Folder::Inbox, "Factura de luz", "adjunta"),
            about(2, Folder::Archive, "Reunión", "Te paso la FACTURA\nde marzo"),
            about(3, Folder::Trash, "Factura vieja", ""),
        ])
        .unwrap();
        // Primero las del asunto; dentro de cada grupo, las más recientes.
        assert_eq!(search(&c, "factura"), ["1*", "9", "2"]);
        assert_eq!(search(&c, "fact mar"), ["2"], "todas las palabras, aunque estén a medias");
        assert_eq!(search(&c, "reunion"), ["2*"], "sin tildes");
        assert_eq!(search(&c, "lucia@x.com fernandez factura").len(), 3, "por dirección y nombre");
        // Lo que se escribe nunca se toma como lenguaje de búsqueda.
        for odd in ["", "  ", "\"", "* OR", "factura\"", "NEAR(", "-", "sender:", "a AND", "{x} : y", "(", "🎉"] {
            search(&c, odd);
        }
        assert_eq!(search(&c, "factura\"").len(), 3);
        // De los que no salen en las listas no se carga nada al abrir.
        drop(c);
        assert_eq!(dir.emails().iter().map(|e| e.uid).collect::<Vec<_>>(), [9]);
        let (c, _) = dir.open(ME, 100);
        assert_eq!(search(&c, "factura"), ["1*", "9", "2"], "y sigue ahí la próxima vez");
        let s = c.searcher().unwrap();
        assert!(matches!(&s.email(Folder::Archive, 2).unwrap().body[0], Block::Text(t) if t.contains("de marzo")));
        assert!(s.email(Folder::Inbox, 77).is_none());
    }

    #[test]
    fn the_search_follows_every_change() {
        let dir = TempDir::new();
        let mut c = with(&dir, &[about(1, Folder::Inbox, "uno", "alfa"), about(2, Folder::Inbox, "dos", "alfa"), about(3, Folder::Inbox, "tres", "alfa")]);
        c.set_text(Folder::Inbox, 1, &[Block::Text("alfa omega".into())], "");
        assert_eq!(search(&c, "omega"), ["1"]);
        c.remove(Folder::Inbox, [2]);
        assert_eq!(search(&c, "alfa"), ["3", "1"]);
        c.move_to(Folder::Inbox, &[3], Folder::Archive, &[(3, 50)], false);
        assert_eq!(search(&c, "alfa"), ["50", "1"]);
        // Volver a guardarlo no lo duplica.
        c.add(&[about(1, Folder::Inbox, "uno", "beta")]);
        assert_eq!((search(&c, "alfa"), search(&c, "beta")), (vec!["50".to_string()], vec!["1".to_string()]));

        // Lo que dice el servidor: el 1 ya no está, el 4 y el 5 faltan.
        let state = |uid| MessageState { uid, unread: false, starred: true, tab: Tab::Primary };
        c.add_for_search(&[about(4, Folder::Inbox, "cuatro", "gama")]).unwrap();
        assert_eq!(c.reconcile(Folder::Inbox, &[state(4), state(5)]).unwrap(), [5]);
        assert!(search(&c, "beta").is_empty());
        let four = &c.searcher().unwrap().search("gama")[0].email;
        assert!(!four.unread && four.starred && four.tab == Tab::Primary);
    }

    #[test]
    fn leaving_the_list_does_not_leave_the_search() {
        let dir = TempDir::new();
        drop(with(&dir, &(1..=5).map(|n| about(n, if n == 1 { Folder::Trash } else { Folder::Inbox }, "Acta", "")).collect::<Vec<_>>()));
        let (c, saved) = dir.open(ME, 2);
        assert_eq!(saved.emails.iter().filter(|e| e.folder == Folder::Inbox).count(), 2);
        assert_eq!(search(&c, "acta"), ["5*", "4*", "3*", "2*"]);
    }

    /// Mide con un buzón grande. `cargo test --release big_mailbox -- --ignored --nocapture`
    #[test]
    #[ignore = "tarda unos segundos: mide la búsqueda en 26.000 correos"]
    fn big_mailbox_search_is_instant() {
        use std::time::Instant;
        let dir = TempDir::new();
        let (mut c, _) = dir.open(ME, 100);
        c.set_validity(Folder::Inbox, 1, false);
        // Un vocabulario inventado con frecuencias parecidas a las de un idioma.
        let word = |n: u64| {
            let mut n = n + 7;
            let mut w = String::new();
            while n > 0 {
                w.push_str(["ca", "de", "lo", "mi", "ra", "su", "te", "no", "pi", "ga"][(n % 10) as usize]);
                n /= 10;
            }
            w
        };
        let mut seed = 1u64;
        let mut random = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as f64 / (1u64 << 31) as f64
        };
        let mut text = |words: usize| (0..words).map(|_| word((40_000f64.powf(random())) as u64)).collect::<Vec<_>>().join(" ");
        let started = Instant::now();
        for chunk in 0..1040 {
            let emails: Vec<Email> = (1..=25).map(|n| Email { subject: text(7), ..about(chunk * 25 + n, Folder::Inbox, "", &text(400)) }).collect();
            c.add_for_search(&emails).unwrap();
        }
        println!("guardar 26.000: {:.1?}", started.elapsed());
        let _ = c.db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
        println!("en disco: {}", crate::mime::human_size(fs::metadata(dir.0.join(FILE)).unwrap().len() as usize));
        let s = c.searcher().unwrap();
        let mut worst = Duration::ZERO;
        for q in ["d", "de", "delo", "de lo", "de lo mi ra", "lucia", "raradede", "nadaqueexista", "x"] {
            let started = Instant::now();
            let n = s.search(q).len();
            println!("{q:>14}: {n:>3} en {:.1?}", started.elapsed());
            worst = worst.max(started.elapsed());
        }
        assert!(worst < Duration::from_millis(250), "{worst:?}");
    }

    #[test]
    fn a_renumbered_folder_starts_again() {
        let dir = TempDir::new();
        let mut c = with(&dir, &[email(1, Folder::Inbox), email(1, Folder::Sent)]);
        c.set_validity(Folder::Inbox, 8, true);
        assert_eq!((c.validities()[&Folder::Inbox], c.validities()[&Folder::Sent]), (8, 7));
        c.forget_folder(Folder::Sent);
        assert!(!c.validities().contains_key(&Folder::Sent));
        drop(c);
        assert!(dir.emails().is_empty());
    }

    #[test]
    fn another_account_never_sees_these_emails() {
        let dir = TempDir::new();
        drop(with(&dir, &[email(1, Folder::Inbox)]));
        let (cache, saved) = dir.open("otra@ejemplo.com", 100);
        assert!(saved.emails.is_empty() && cache.validities().is_empty());
        drop((cache, saved));
        assert!(dir.emails().is_empty(), "y no vuelven al regresar a la primera");
    }

    #[test]
    fn a_broken_file_is_replaced() {
        let dir = TempDir::new();
        fs::create_dir_all(&dir.0).unwrap();
        fs::write(dir.0.join(FILE), "esto no es una base de datos ".repeat(200)).unwrap();
        let (mut cache, saved) = dir.open(ME, 100);
        assert!(saved.emails.is_empty());
        cache.set_validity(Folder::Inbox, 1, false);
        cache.add(&[email(1, Folder::Inbox)]);
        drop(cache);
        assert_eq!(dir.emails().len(), 1);
    }

    #[test]
    #[cfg(unix)]
    fn only_the_user_can_read_it_and_erasing_leaves_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let cache = with(&dir, &[email(1, Folder::Inbox)]);
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir.0), 0o700);
        let files: Vec<PathBuf> = fs::read_dir(&dir.0).unwrap().map(|f| f.unwrap().path()).collect();
        assert!(files.len() >= 2, "{files:?}");
        for f in &files {
            assert_eq!(mode(f), 0o600, "{f:?}");
        }
        drop(cache);
        assert!(erase(&dir.0).unwrap());
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0);
        assert!(!erase(&dir.0).unwrap());
    }

    #[test]
    fn the_figures_move_with_the_days() {
        let dir = TempDir::new();
        let (mut c, _) = dir.open(ME, 100);
        assert_eq!(c.figures(jiff::civil::date(2026, 12, 20)), None);
        let mut activity = [0; 14];
        (activity[12], activity[13]) = (4, 9);
        c.set_figures(jiff::civil::date(2026, 12, 20), &activity, 250);
        let (same, total) = c.figures(jiff::civil::date(2026, 12, 20)).unwrap();
        assert_eq!((same, total), (activity, 250));
        let (later, _) = c.figures(jiff::civil::date(2026, 12, 22)).unwrap();
        assert_eq!((later[10], later[11], later[12], later[13]), (4, 9, 0, 0));
        assert_eq!(c.figures(jiff::civil::date(2027, 3, 1)).unwrap().0, [0; 14]);
    }
}
