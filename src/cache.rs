//! Los correos ya descargados, guardados en el equipo (SQLite), para que termail abra
//! al instante y se puedan leer sin conexión.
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
use rusqlite::{Connection, ErrorCode, Row, params};

use crate::backend::{Mark, MessageState};
use crate::model::{Attachment, Block, Email, Folder, Tab};

type Result<T> = rusqlite::Result<T>;

/// Si cambia lo que se guarda, se sube: la caché vieja se tira y se descarga de nuevo.
const VERSION: i64 = 1;
const FILE: &str = "mail.db";

const SCHEMA: &str = "
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
-- Los uid solo valen mientras no cambie `validity` (UIDVALIDITY).
CREATE TABLE folders (folder TEXT PRIMARY KEY, validity INTEGER NOT NULL);
CREATE TABLE messages (
    folder TEXT NOT NULL, uid INTEGER NOT NULL, tab TEXT NOT NULL,
    unread INTEGER NOT NULL, starred INTEGER NOT NULL, received_at INTEGER NOT NULL,
    sender TEXT NOT NULL, addr TEXT NOT NULL, recipients TEXT NOT NULL,
    subject TEXT NOT NULL, preview TEXT NOT NULL, body TEXT NOT NULL, partial INTEGER,
    attachments TEXT NOT NULL, message_id TEXT, in_reply_to TEXT,
    PRIMARY KEY (folder, uid)
);";

/// Lo que había guardado al arrancar.
#[derive(Default)]
pub struct Saved {
    pub emails: Vec<Email>,
    /// Las cifras del resumen, si se guardaron: (actividad, total de la bandeja).
    pub figures: Option<([u32; 14], u32)>,
}

pub struct Cache {
    db: Connection,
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
            tx.execute_batch("DROP TABLE IF EXISTS meta; DROP TABLE IF EXISTS folders; DROP TABLE IF EXISTS messages;")?;
            tx.execute_batch(SCHEMA)?;
            tx.execute("INSERT INTO meta VALUES ('account', ?1)", [address])?;
            tx.pragma_update(None, "user_version", VERSION)?;
            tx.commit()?;
        }
        Ok(Self { db })
    }

    fn load(&mut self, keep: u32) -> Result<Saved> {
        self.db.execute(
            "DELETE FROM messages WHERE folder NOT IN (SELECT folder FROM folders) OR rowid IN (
                SELECT id FROM (SELECT rowid AS id, row_number() OVER (PARTITION BY folder, tab ORDER BY received_at DESC, uid DESC) AS n FROM messages)
                WHERE n > ?1)",
            [keep],
        )?;
        let mut query = self.db.prepare("SELECT * FROM messages ORDER BY received_at DESC")?;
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

    pub fn add(&mut self, emails: &[Email]) {
        let _ = self.write(|tx| {
            let mut insert = tx.prepare("INSERT OR REPLACE INTO messages VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)")?;
            for e in emails.iter().filter(|e| e.uid != 0) {
                insert.execute(params![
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
                    body_text(&e.body),
                    e.partial,
                    attachments_text(&e.attachments),
                    e.message_id,
                    e.in_reply_to,
                ])?;
            }
            Ok(())
        });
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
    pub fn move_to(&mut self, from: Folder, uids: &[u32], to: Folder, pairs: &[(u32, u32)]) {
        let _ = self.write(|tx| {
            let mut update = tx.prepare("UPDATE OR REPLACE messages SET folder = ?3, uid = ?4 WHERE folder = ?1 AND uid = ?2")?;
            for (old, new) in pairs {
                update.execute(params![folder_key(from), old, folder_key(to), new])?;
            }
            let mut delete = tx.prepare("DELETE FROM messages WHERE folder = ?1 AND uid = ?2")?;
            for uid in uids.iter().filter(|u| !pairs.iter().any(|(old, _)| old == *u)) {
                delete.execute(params![folder_key(from), uid])?;
            }
            Ok(())
        });
    }

    /// El texto entero de un correo que se guardó cortado.
    pub fn set_text(&mut self, folder: Folder, uid: u32, body: &[Block], preview: &str) {
        let _ = self.db.execute(
            "UPDATE messages SET body = ?3, preview = ?4, partial = NULL WHERE folder = ?1 AND uid = ?2",
            params![folder_key(folder), uid, body_text(body), preview],
        );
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
        c.move_to(Folder::Inbox, &[2, 3], Folder::Trash, &[(2, 90)]);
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
        assert_eq!(dir.emails().len(), 4, "también se borraron del disco");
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
