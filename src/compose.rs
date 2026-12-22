//! Redactar: correos nuevos, respuestas, reenvíos y borradores, con sus adjuntos.
//!
//! El editor es sencillo: se escribe siempre al final del campo activo. Lo que se
//! reenvía va debajo de lo que escribe el usuario y no se edita.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::{App, Overlay, PendingSend, ToastKind};
use crate::backend::{Attached, Outgoing, Source};
use crate::dates;
use crate::mime::human_size;
use crate::model::{Attachment, Block, Email, Folder, Tab};
use crate::smtp::MAX_ATTACHMENTS;
use crate::sync::TextNote;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ComposeField {
    To,
    Subject,
    Body,
}

/// Qué se está escribiendo (cambia el título de la ventana).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ComposeKind {
    New,
    Reply,
    Forward,
    /// Un borrador guardado que se retoma.
    Draft,
}

impl ComposeKind {
    pub fn title(self) -> &'static str {
        match self {
            ComposeKind::New => "New message",
            ComposeKind::Reply => "Reply",
            ComposeKind::Forward => "Forward",
            ComposeKind::Draft => "Draft",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ComposeState {
    pub kind: ComposeKind,
    pub to: String,
    pub subject: String,
    pub body: String,
    pub field: ComposeField,
    pub attachments: Vec<Attached>,
    /// Si es una respuesta, el `Message-ID` del correo al que responde.
    pub in_reply_to: Option<String>,
    /// El correo reenviado: va debajo de lo que se escribe y no se edita.
    pub quoted: Option<String>,
    /// Si retoma un borrador, el id local de su copia en Borradores.
    pub draft: Option<u64>,
    /// Cambió algo desde que se abrió la ventana (si no, cerrarla no guarda nada).
    pub dirty: bool,
    /// La ruta que se está escribiendo para adjuntar un archivo (ctrl+a).
    pub picking: Option<String>,
}

impl ComposeState {
    pub fn new(kind: ComposeKind) -> Self {
        Self {
            kind,
            to: String::new(),
            subject: String::new(),
            body: String::new(),
            field: ComposeField::To,
            attachments: vec![],
            in_reply_to: None,
            quoted: None,
            draft: None,
            dirty: false,
            picking: None,
        }
    }

    /// El texto que sale: lo escrito y, debajo, lo reenviado.
    pub fn full_body(&self) -> String {
        match &self.quoted {
            Some(q) if self.body.trim().is_empty() => q.clone(),
            Some(q) => format!("{}\n\n{q}", self.body.trim_end()),
            None => self.body.clone(),
        }
    }

    pub fn subject_or_default(&self) -> String {
        let s = self.subject.trim();
        if s.is_empty() { "(no subject)".into() } else { s.to_string() }
    }

    pub fn outgoing(&self) -> Outgoing {
        Outgoing {
            to: self.to.clone(),
            subject: self.subject.clone(),
            body: self.full_body(),
            in_reply_to: self.in_reply_to.clone(),
            attachments: self.attachments.clone(),
            replaces_draft: None,
            message_id: None,
        }
    }

    /// Los adjuntos como los muestra la lista (las copias locales no tienen parte MIME).
    pub fn local_attachments(&self) -> Vec<Attachment> {
        self.attachments.iter().map(|a| Attachment { name: a.name.clone(), size: a.size.clone(), part: vec![] }).collect()
    }

    fn field_mut(&mut self) -> &mut String {
        match self.field {
            ComposeField::To => &mut self.to,
            ComposeField::Subject => &mut self.subject,
            ComposeField::Body => &mut self.body,
        }
    }
}

/// `Re: x` / `Fwd: x`, sin repetir el prefijo si ya lo tiene.
fn prefixed(prefix: &str, subject: &str, already: &[&str]) -> String {
    let lower = subject.to_lowercase();
    if already.iter().any(|p| lower.starts_with(p)) { subject.to_string() } else { format!("{prefix} {subject}") }
}

impl App {
    // ── Abrir ───────────────────────────────────────────────────────────

    pub(crate) fn open_compose(&mut self) {
        self.overlay = Overlay::Compose(ComposeState::new(ComposeKind::New));
    }

    pub(crate) fn open_reply(&mut self, i: usize) {
        let e = &self.emails[i];
        let mut state = ComposeState::new(ComposeKind::Reply);
        state.to = e.addr.clone();
        state.subject = prefixed("Re:", &e.subject, &["re:"]);
        state.field = ComposeField::Body;
        state.in_reply_to = e.message_id.clone();
        self.overlay = Overlay::Compose(state);
    }

    /// Reenvía un correo: su texto va debajo y sus adjuntos van con él.
    pub(crate) fn open_forward(&mut self, i: usize) {
        if !self.whole_text_ready(i, "the message") {
            return;
        }
        let e = &self.emails[i];
        let mine = matches!(e.folder, Folder::Sent | Folder::Drafts);
        let from = if mine { self.account.address.clone() } else if e.addr.is_empty() || e.addr == e.from { e.from.clone() } else { format!("{} <{}>", e.from, e.addr) };
        let mut quoted = format!(
            "---------- Forwarded message ----------\nFrom: {from}\nDate: {}\nSubject: {}\nTo: {}\n\n{}",
            dates::full(e.received_at, &self.now),
            e.subject,
            e.to,
            body_text(e)
        );
        if e.partial.is_some() {
            quoted.push_str("\n\n[…] (the rest of the message couldn't be downloaded)");
        }

        // Los adjuntos se descargan del original al enviar: hace falta saber dónde están.
        // Con datos de prueba no se envía nada, así que van todos.
        let reachable = |a: &Attachment| self.worker.is_none() || (e.uid != 0 && !a.part.is_empty());
        let attachments: Vec<Attached> = e
            .attachments
            .iter()
            .filter(|a| reachable(a))
            .map(|a| Attached { name: a.name.clone(), size: a.size.clone(), bytes: 0, source: Source::Part { folder: e.folder, uid: e.uid, part: a.part.clone() } })
            .collect();
        let left_out = e.attachments.len() - attachments.len();

        let mut state = ComposeState::new(ComposeKind::Forward);
        state.subject = prefixed("Fwd:", &e.subject, &["fwd:", "fw:", "rv:"]);
        state.quoted = Some(quoted);
        state.attachments = attachments;
        self.overlay = Overlay::Compose(state);
        match left_out {
            0 => {}
            1 => self.toast("One attachment can't be forwarded: the email isn't on the server yet", ToastKind::Warning),
            n => self.toast(format!("{n} attachments can't be forwarded: the email isn't on the server yet"), ToastKind::Warning),
        }
    }

    /// Retoma un borrador de la carpeta Borradores.
    pub(crate) fn open_draft(&mut self, i: usize) {
        if self.busy(i) || !self.whole_text_ready(i, "the draft") {
            return;
        }
        let e = &self.emails[i];
        let mut state = ComposeState::new(ComposeKind::Draft);
        state.to = e.to.clone();
        state.subject = if e.subject == "(no subject)" { String::new() } else { e.subject.clone() };
        state.body = body_text(e);
        state.in_reply_to = e.in_reply_to.clone();
        state.attachments = e
            .attachments
            .iter()
            .map(|a| Attached { name: a.name.clone(), size: a.size.clone(), bytes: 0, source: Source::Part { folder: Folder::Drafts, uid: e.uid, part: a.part.clone() } })
            .collect();
        state.draft = Some(e.id);
        state.field = if state.to.is_empty() {
            ComposeField::To
        } else if state.subject.is_empty() {
            ComposeField::Subject
        } else {
            ComposeField::Body
        };
        self.overlay = Overlay::Compose(state);
    }

    /// `false` (y lo avisa) si del correo `i` solo está el principio y el resto
    /// todavía se está descargando. Si no se pudo descargar, se sigue con lo que hay.
    fn whole_text_ready(&mut self, i: usize, what: &str) -> bool {
        let waiting = matches!(self.text_note(&self.emails[i]), Some(TextNote::Downloading | TextNote::Partial(_)));
        if waiting {
            self.toast(format!("One moment: {what} is still downloading"), ToastKind::Warning);
        }
        !waiting
    }

    // ── Teclado ─────────────────────────────────────────────────────────

    pub(crate) fn on_key_compose(&mut self, mut state: ComposeState, key: KeyEvent) {
        if state.picking.is_some() {
            self.on_key_picker(&mut state, key);
            self.overlay = Overlay::Compose(state);
            return;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                if state.dirty {
                    self.store_draft(state);
                }
                return;
            }
            KeyCode::Char('d') if ctrl => {
                self.discard(&state);
                return;
            }
            KeyCode::Char('s') if ctrl => match crate::smtp::recipients(&state.to) {
                Err(problem) => {
                    let mut chars = problem.chars();
                    let problem: String = chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default();
                    self.toast(problem, ToastKind::Warning);
                    state.field = ComposeField::To;
                }
                Ok(_) => {
                    self.pending = Some(PendingSend { draft: state, started: std::time::Instant::now() });
                    return;
                }
            },
            KeyCode::Char('a') if ctrl => state.picking = Some(String::new()),
            KeyCode::Char('x') if ctrl => match state.attachments.pop() {
                Some(a) => {
                    state.dirty = true;
                    self.toast(format!("Attachment removed: {}", a.name), ToastKind::Info);
                }
                None => self.toast("There are no attachments to remove", ToastKind::Info),
            },
            KeyCode::Tab => {
                state.field = match state.field {
                    ComposeField::To => ComposeField::Subject,
                    ComposeField::Subject => ComposeField::Body,
                    ComposeField::Body => ComposeField::To,
                }
            }
            KeyCode::BackTab => {
                state.field = match state.field {
                    ComposeField::To => ComposeField::Body,
                    ComposeField::Subject => ComposeField::To,
                    ComposeField::Body => ComposeField::Subject,
                }
            }
            KeyCode::Enter => match state.field {
                ComposeField::To => state.field = ComposeField::Subject,
                ComposeField::Subject => state.field = ComposeField::Body,
                ComposeField::Body => {
                    state.body.push('\n');
                    state.dirty = true;
                }
            },
            KeyCode::Backspace => {
                state.dirty |= state.field_mut().pop().is_some();
            }
            KeyCode::Char(c) if !ctrl => {
                state.field_mut().push(c);
                state.dirty = true;
            }
            _ => {}
        }
        self.overlay = Overlay::Compose(state);
    }

    /// El teclado mientras se escribe la ruta de un archivo para adjuntar.
    fn on_key_picker(&mut self, state: &mut ComposeState, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let Some(input) = state.picking.as_mut() else { return };
        match key.code {
            KeyCode::Esc => state.picking = None,
            KeyCode::Enter => {
                let typed = input.clone();
                match attach_file(&state.attachments, &typed) {
                    Ok(a) => {
                        self.toast(format!("Attached: {} ({})", a.name, a.size), ToastKind::Success);
                        state.attachments.push(a);
                        state.dirty = true;
                        state.picking = None;
                    }
                    Err(problem) => self.toast(problem, ToastKind::Warning),
                }
            }
            KeyCode::Tab => match complete_path(input) {
                Completion::Done(completed) => *input = completed,
                Completion::Several(completed, names) => {
                    *input = completed;
                    let shown: Vec<&str> = names.iter().take(6).map(String::as_str).collect();
                    let more = if names.len() > shown.len() { format!("  (+{})", names.len() - shown.len()) } else { String::new() };
                    self.toast(format!("{}{more}", shown.join("  ")), ToastKind::Info);
                }
                Completion::Nothing => self.toast("No file starts like that", ToastKind::Info),
            },
            KeyCode::Backspace => {
                input.pop();
            }
            KeyCode::Char('u') if ctrl => input.clear(),
            KeyCode::Char(c) if !ctrl => input.push(c),
            _ => {}
        }
    }
}

// ── Adjuntar archivos ───────────────────────────────────────────────────

/// La ruta que escribió (o pegó, o soltó en la terminal) el usuario: sin comillas
/// alrededor ni barras de escape (`Mis\ fotos`), con `~` como la carpeta personal y,
/// si es relativa, desde la carpeta actual.
pub fn clean_path(input: &str) -> PathBuf {
    let t = input.trim();
    let unquoted = ['\'', '"'].iter().find_map(|&q| t.strip_prefix(q).and_then(|r| r.strip_suffix(q)));
    let text = match unquoted {
        Some(inner) => inner.to_string(),
        None => {
            let mut out = String::new();
            let mut chars = t.chars();
            while let Some(c) = chars.next() {
                match c {
                    '\\' => out.extend(chars.next()),
                    c => out.push(c),
                }
            }
            out
        }
    };
    expand_home(&text)
}

fn expand_home(text: &str) -> PathBuf {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let path = match text.strip_prefix('~') {
        Some("") => home().unwrap_or_else(|| PathBuf::from("~")),
        Some(rest) if rest.starts_with('/') => home().map_or_else(|| PathBuf::from(text), |h| h.join(&rest[1..])),
        _ => PathBuf::from(text),
    };
    if path.is_relative() { std::env::current_dir().map(|d| d.join(&path)).unwrap_or(path) } else { path }
}

/// Comprueba el archivo y lo prepara para adjuntarlo. `Err` con el aviso para el usuario.
pub fn attach_file(already: &[Attached], input: &str) -> Result<Attached, String> {
    if input.trim().is_empty() {
        return Err("Type the path of the file".into());
    }
    let path = clean_path(input);
    let shown = path.display().to_string();
    let meta = std::fs::metadata(&path).map_err(|_| format!("“{shown}” doesn't exist"))?;
    if meta.is_dir() {
        return Err(format!("“{shown}” is a folder: choose a file"));
    }
    let path = path.canonicalize().unwrap_or(path);
    if already.iter().any(|a| a.source == Source::File(path.clone())) {
        return Err("That file is already attached".into());
    }
    let total = already.iter().map(|a| a.bytes).sum::<u64>() + meta.len();
    if total > MAX_ATTACHMENTS {
        return Err("Gmail doesn't accept more than 25 MB of attachments per email".into());
    }
    let name = path.file_name().map_or_else(|| "attachment".into(), |n| n.to_string_lossy().into_owned());
    Ok(Attached { name, size: human_size(meta.len() as usize), bytes: meta.len(), source: Source::File(path) })
}

#[derive(Debug, PartialEq)]
pub enum Completion {
    /// Un solo candidato (o el prefijo común no deja dudas): la ruta completada.
    Done(String),
    /// Varios: la ruta hasta donde coinciden todos y sus nombres.
    Several(String, Vec<String>),
    Nothing,
}

/// Completa la ruta con tab, como la terminal. Las carpetas acaban en `/`.
pub fn complete_path(input: &str) -> Completion {
    let (dir_typed, prefix) = match input.rfind('/') {
        Some(i) => (&input[..=i], &input[i + 1..]),
        None => ("", input),
    };
    let dir = if dir_typed.is_empty() { expand_home(".") } else { clean_path(dir_typed) };
    let Ok(entries) = std::fs::read_dir(&dir) else { return Completion::Nothing };
    let mut found: Vec<(String, bool)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            // Los ocultos solo si se empezó a escribir con un punto.
            let wanted = name.starts_with(prefix) && (prefix.starts_with('.') || !name.starts_with('.'));
            wanted.then(|| (name, e.path().is_dir()))
        })
        .collect();
    found.sort();
    match found.as_slice() {
        [] => Completion::Nothing,
        [(name, is_dir)] => Completion::Done(format!("{dir_typed}{name}{}", if *is_dir { "/" } else { "" })),
        _ => {
            let first = &found[0].0;
            let common = found.iter().skip(1).fold(first.len(), |len, (n, _)| {
                first.char_indices().zip(n.chars()).take_while(|((_, a), b)| a == b).last().map_or(0, |((i, c), _)| i + c.len_utf8()).min(len)
            });
            let names = found.iter().map(|(n, d)| if *d { format!("{n}/") } else { n.clone() }).collect();
            Completion::Several(format!("{dir_typed}{}", &first[..common]), names)
        }
    }
}

// ── Texto de un correo ──────────────────────────────────────────────────

/// El cuerpo de un correo como texto plano, para reenviarlo o retomar un borrador.
pub fn body_text(e: &Email) -> String {
    let parts: Vec<String> = e
        .body
        .iter()
        .map(block_text)
        .collect();
    let text = parts.join("\n\n");
    // Lo que pone el lector cuando el mensaje no tiene texto.
    if text == "(no text)" { String::new() } else { text }
}

pub fn block_text(b: &Block) -> String {
    match b {
        Block::Text(s) | Block::Heading(s) => s.clone(),
        Block::Quote(s) => s.lines().map(|l| format!("> {l}")).collect::<Vec<_>>().join("\n"),
        Block::Banner { title, subtitle, .. } => format!("{title}\n{subtitle}"),
        Block::Image { name, .. } => format!("[image: {name}]"),
        Block::Table { headers, rows } => std::iter::once(headers).chain(rows).map(|r| r.join(" | ")).collect::<Vec<_>>().join("\n"),
        Block::Button(label, n) => format!("[{label}] [{n}]"),
        Block::Links(links) => links.iter().enumerate().map(|(i, l)| format!("[{}] {l}", i + 1)).collect::<Vec<_>>().join("\n"),
        Block::List(items) => items.iter().map(|i| format!("• {i}")).collect::<Vec<_>>().join("\n"),
    }
}

/// La copia local de un borrador en la carpeta Borradores.
pub fn draft_email(id: u64, state: &ComposeState, app: &App) -> Email {
    let body = state.full_body();
    let (blocks, preview) = crate::mime::text_to_body(&body);
    let to = state.to.trim().to_string();
    Email {
        id,
        folder: Folder::Drafts,
        uid: 0,
        from: if to.is_empty() { "(no recipient)".into() } else { to.clone() },
        addr: to.clone(),
        to,
        subject: state.subject_or_default(),
        preview,
        received_at: app.now.timestamp().max(jiff::Timestamp::now()),
        unread: false,
        starred: false,
        labels: vec![],
        tab: Tab::Primary,
        attachments: state.local_attachments(),
        body: if body.trim().is_empty() { vec![Block::Text("(no text)".into())] } else { blocks },
        partial: None,
        message_id: None,
        in_reply_to: state.in_reply_to.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("termail-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn typed_or_dropped_paths_are_cleaned() {
        let home = PathBuf::from(std::env::var("HOME").unwrap());
        assert_eq!(clean_path("~/Fotos/a.png"), home.join("Fotos/a.png"));
        assert_eq!(clean_path("  /tmp/Mis\\ fotos/a\\ b.png "), PathBuf::from("/tmp/Mis fotos/a b.png"));
        assert_eq!(clean_path("'/tmp/Mis fotos/a.png'"), PathBuf::from("/tmp/Mis fotos/a.png"));
        assert_eq!(clean_path("\"/tmp/x y.pdf\""), PathBuf::from("/tmp/x y.pdf"));
        assert!(clean_path("relativo.txt").is_absolute());
    }

    #[test]
    fn attaching_checks_the_file() {
        let dir = scratch("attach");
        let file = dir.join("informe final.pdf");
        std::fs::write(&file, vec![0u8; 2048]).unwrap();

        let a = attach_file(&[], &file.display().to_string()).unwrap();
        assert_eq!((a.name.as_str(), a.size.as_str(), a.bytes), ("informe final.pdf", "2 KB", 2048));
        assert_eq!(attach_file(std::slice::from_ref(&a), &file.display().to_string()).unwrap_err(), "That file is already attached");
        assert!(attach_file(&[], &dir.display().to_string()).unwrap_err().contains("is a folder"));
        assert!(attach_file(&[], &dir.join("no-existe.txt").display().to_string()).unwrap_err().contains("doesn't exist"));
        assert_eq!(attach_file(&[], "  ").unwrap_err(), "Type the path of the file");

        let big = Attached { name: "video.mov".into(), size: "25 MB".into(), bytes: MAX_ATTACHMENTS - 1000, source: Source::File("/x/video.mov".into()) };
        assert!(attach_file(&[big], &file.display().to_string()).unwrap_err().contains("25 MB"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tab_completes_like_a_shell() {
        let dir = scratch("complete");
        std::fs::write(dir.join("informe-enero.pdf"), "x").unwrap();
        std::fs::write(dir.join("informe-febrero.pdf"), "x").unwrap();
        std::fs::write(dir.join(".oculto"), "x").unwrap();
        std::fs::create_dir(dir.join("fotos")).unwrap();
        let base = format!("{}/", dir.display());

        assert_eq!(complete_path(&format!("{base}fo")), Completion::Done(format!("{base}fotos/")));
        match complete_path(&format!("{base}inf")) {
            Completion::Several(path, names) => {
                assert_eq!(path, format!("{base}informe-"));
                assert_eq!(names, vec!["informe-enero.pdf", "informe-febrero.pdf"]);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(complete_path(&format!("{base}zz")), Completion::Nothing);
        // Los ocultos no salen salvo que se pidan.
        match complete_path(&base) {
            Completion::Several(_, names) => assert!(!names.iter().any(|n| n.starts_with('.')), "{names:?}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(complete_path(&format!("{base}.o")), Completion::Done(format!("{base}.oculto")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn forwarded_text_goes_below_what_you_write() {
        let mut s = ComposeState::new(ComposeKind::Forward);
        s.quoted = Some("---------- Forwarded message ----------\nHola".into());
        assert_eq!(s.full_body(), "---------- Forwarded message ----------\nHola");
        s.body = "Mira esto:\n".into();
        assert_eq!(s.full_body(), "Mira esto:\n\n---------- Forwarded message ----------\nHola");
    }

    #[test]
    fn prefixes_are_not_repeated() {
        assert_eq!(prefixed("Fwd:", "Factura", &["fwd:", "fw:", "rv:"]), "Fwd: Factura");
        assert_eq!(prefixed("Fwd:", "FW: Factura", &["fwd:", "fw:", "rv:"]), "FW: Factura");
        assert_eq!(prefixed("Re:", "RE: hola", &["re:"]), "RE: hola");
    }
}
