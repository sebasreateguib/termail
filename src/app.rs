//! Estado de la aplicación y manejo del teclado.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::fuzzy;
use jiff::ZonedDateTime;

use crate::backend::{Mailbox, Mark};
use crate::changes::Changes;
use crate::dates;
use crate::model::{Account, Attachment, Block, Email, Folder, Label, Newsletter, SubStatus};
use crate::sync::{FullTexts, Sync};
use crate::worker::Worker;

/// Tiempo que tienes para deshacer un envío.
pub const UNDO_WINDOW: Duration = Duration::from_secs(5);

/// Duración de la pantalla de inicio con datos de prueba. Con una cuenta real dura
/// lo que tarde en llegar el primer trozo de la bandeja.
pub const SPLASH_TIME: Duration = Duration::from_millis(2200);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Sidebar,
    List,
    Reader,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SidebarItem {
    Folder(Folder),
    Label(Label),
}

pub struct SearchHit {
    pub email: usize,
    pub score: i32,
    pub from_hits: Vec<usize>,
    pub subject_hits: Vec<usize>,
    /// Encontrado solo en el cuerpo del correo, no en remitente ni asunto.
    pub in_body: bool,
}

pub struct SearchState {
    pub query: String,
    pub selected: usize,
    pub results: Vec<SearchHit>,
}

pub struct NewslettersState {
    pub selected: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ComposeField {
    To,
    Subject,
    Body,
}

#[derive(Clone)]
pub struct ComposeState {
    pub to: String,
    pub subject: String,
    pub body: String,
    pub field: ComposeField,
    pub attachments: Vec<Attachment>,
    /// Si es una respuesta, el `Message-ID` del correo al que responde.
    pub in_reply_to: Option<String>,
}

pub enum Overlay {
    None,
    Search(SearchState),
    Newsletters(NewslettersState),
    Compose(ComposeState),
    Help,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ToastKind {
    Info,
    Success,
    Warning,
}

pub struct Toast {
    pub message: String,
    pub kind: ToastKind,
    pub until: Instant,
}

pub struct PendingSend {
    pub draft: ComposeState,
    pub started: Instant,
}

pub struct App {
    pub account: Account,
    /// La hora actual, en la zona horaria del usuario. Se fija al arrancar.
    pub now: ZonedDateTime,
    /// Correos recibidos cada uno de los últimos 14 días (el último es hoy).
    pub activity: [u32; 14],
    /// Cuántos correos hay en la bandeja de entrada, para la pantalla de inicio.
    pub total_mails: u32,
    pub emails: Vec<Email>,
    pub newsletters: Vec<Newsletter>,
    /// Las newsletters ya vienen dadas (datos de prueba); si no, se calculan de los correos.
    pub newsletters_fixed: bool,
    /// El hilo que habla con el servidor, si hay una cuenta real.
    pub worker: Option<Worker>,
    pub sync: Sync,
    pub fulltext: FullTexts,
    /// Los cambios del usuario que van camino del servidor.
    pub changes: Changes,
    /// El último identificador local que se dio a un correo.
    last_email_id: u64,
    pub sidebar: Vec<SidebarItem>,
    pub sidebar_idx: usize,
    pub focus: Focus,
    pub list_idx: usize,
    /// Primera línea visible de la lista. La actualiza el dibujado.
    pub list_offset: usize,
    pub reader_scroll: u16,
    /// Máximo desplazamiento del lector. Lo actualiza el dibujado.
    pub reader_max_scroll: u16,
    pub overlay: Overlay,
    pub toast: Option<Toast>,
    pub pending: Option<PendingSend>,
    /// Momento en que empezó la pantalla de inicio, mientras se muestra.
    pub splash: Option<Instant>,
    pub started: Instant,
    /// Fotograma actual de las animaciones (GIFs).
    pub frame: u64,
    pub quit: bool,
}

impl App {
    pub fn new(mailbox: Mailbox) -> Self {
        // Los más recientes primero, sea cual sea el orden en que los dé el backend.
        let mut emails = mailbox.emails;
        emails.sort_by_key(|e| std::cmp::Reverse(e.received_at));
        for (n, e) in emails.iter_mut().enumerate() {
            e.id = n as u64 + 1;
        }
        let last_email_id = emails.len() as u64;
        // Solo se muestran las etiquetas que tienen algún correo.
        let sidebar = Folder::ALL
            .iter()
            .map(|&f| SidebarItem::Folder(f))
            .chain(Label::ALL.iter().filter(|l| emails.iter().any(|e| e.labels.contains(l))).map(|&l| SidebarItem::Label(l)))
            .collect();
        Self {
            account: mailbox.account,
            now: mailbox.overview.now,
            activity: mailbox.overview.activity,
            total_mails: mailbox.overview.total_mails,
            emails,
            newsletters: mailbox.newsletters,
            newsletters_fixed: true,
            worker: None,
            sync: Sync::demo(),
            fulltext: FullTexts::default(),
            changes: Changes::default(),
            last_email_id,
            sidebar,
            sidebar_idx: 0,
            focus: Focus::List,
            list_idx: 0,
            list_offset: 0,
            reader_scroll: 0,
            reader_max_scroll: 0,
            overlay: Overlay::None,
            toast: None,
            pending: None,
            splash: Some(Instant::now()),
            started: Instant::now(),
            frame: 0,
            quit: false,
        }
    }

    /// Un identificador local para un correo nuevo.
    pub(crate) fn new_email_id(&mut self) -> u64 {
        self.last_email_id += 1;
        self.last_email_id
    }

    // ── Consultas ───────────────────────────────────────────────────────

    pub fn current_view(&self) -> SidebarItem {
        self.sidebar[self.sidebar_idx]
    }

    /// Índices de los correos que se ven en la lista según la carpeta o
    /// etiqueta seleccionada.
    pub fn visible(&self) -> Vec<usize> {
        self.visible_in(self.current_view())
    }

    pub fn visible_in(&self, item: SidebarItem) -> Vec<usize> {
        let hidden = |e: &Email| matches!(e.folder, Folder::Trash | Folder::Spam);
        self.emails
            .iter()
            .enumerate()
            .filter(|(_, e)| match item {
                SidebarItem::Folder(Folder::Starred) => e.starred && !hidden(e),
                SidebarItem::Folder(f) => e.folder == f,
                SidebarItem::Label(l) => e.labels.contains(&l) && !hidden(e),
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Cuántos correos de `folder` llegaron hoy.
    pub fn received_today(&self, in_folders: &[Folder]) -> usize {
        self.emails
            .iter()
            .filter(|e| in_folders.contains(&e.folder) && dates::group(e.received_at, &self.now) == crate::model::Group::Today)
            .count()
    }

    pub fn unread_in(&self, item: SidebarItem) -> usize {
        self.visible_in(item).iter().filter(|&&i| self.emails[i].unread).count()
    }

    pub fn total_unread(&self) -> usize {
        self.emails
            .iter()
            .filter(|e| e.unread && matches!(e.folder, Folder::Inbox | Folder::Screener))
            .count()
    }

    pub fn current_index(&self) -> Option<usize> {
        self.visible().get(self.list_idx).copied()
    }

    pub fn current(&self) -> Option<&Email> {
        self.current_index().map(|i| &self.emails[i])
    }

    pub fn undo_remaining(&self) -> Option<f32> {
        self.pending.as_ref().map(|p| {
            let left = UNDO_WINDOW.saturating_sub(p.started.elapsed());
            left.as_secs_f32()
        })
    }

    // ── Tiempo ──────────────────────────────────────────────────────────

    /// Se llama en cada vuelta del bucle principal.
    pub fn tick(&mut self) {
        self.frame = (self.started.elapsed().as_millis() / 90) as u64;

        self.poll_worker();
        self.request_full_text();

        if self.splash.is_some_and(|s| self.splash_finished(s)) {
            self.splash = None;
        }

        if self.toast.as_ref().is_some_and(|t| Instant::now() >= t.until) {
            self.toast = None;
        }

        if self.pending.as_ref().is_some_and(|p| p.started.elapsed() >= UNDO_WINDOW) {
            let pending = self.pending.take().unwrap();
            self.deliver(pending.draft);
        }

        self.reopen_unsent();
    }

    pub(crate) fn toast(&mut self, message: impl Into<String>, kind: ToastKind) {
        self.toast = Some(Toast {
            message: message.into(),
            kind,
            until: Instant::now() + Duration::from_millis(2800),
        });
    }

    // ── Teclado ─────────────────────────────────────────────────────────

    pub fn on_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.quit = true;
            return;
        }

        // Cualquier tecla se salta la pantalla de inicio.
        if self.splash.take().is_some() {
            return;
        }

        // Las ventanas flotantes reciben el teclado primero.
        match std::mem::replace(&mut self.overlay, Overlay::None) {
            Overlay::None => self.on_key_main(key),
            Overlay::Search(state) => self.on_key_search(state, key),
            Overlay::Newsletters(state) => self.on_key_newsletters(state, key),
            Overlay::Compose(state) => self.on_key_compose(state, key),
            Overlay::Help => {
                if !matches!(key.code, KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q')) {
                    self.overlay = Overlay::Help;
                }
            }
        }
    }

    fn on_key_main(&mut self, key: KeyEvent) {
        let visible_len = self.visible().len();

        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('?') => self.overlay = Overlay::Help,
            KeyCode::Char('/') => self.open_search(),
            KeyCode::Char('c') => self.open_compose(None),
            KeyCode::Char('r') => {
                if let Some(i) = self.current_index() {
                    self.open_compose(Some(i));
                }
            }
            KeyCode::Char('U') => {
                self.overlay = Overlay::Newsletters(NewslettersState { selected: 0 })
            }
            KeyCode::Char('z') => self.undo_send(),

            KeyCode::Tab => self.focus_next(),
            KeyCode::BackTab => self.focus_prev(),
            KeyCode::Char('h') | KeyCode::Left => self.focus_prev(),
            KeyCode::Char('l') | KeyCode::Right => self.focus_next(),
            KeyCode::Esc => self.focus_prev(),

            KeyCode::Char('j') | KeyCode::Down => self.move_by(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_by(-1),
            KeyCode::PageDown | KeyCode::Char(' ') => self.move_by(10),
            KeyCode::PageUp => self.move_by(-10),
            KeyCode::Char('g') | KeyCode::Home => self.move_by(-10_000),
            KeyCode::Char('G') | KeyCode::End => self.move_by(10_000),

            KeyCode::Enter => match self.focus {
                Focus::Sidebar => self.focus = Focus::List,
                Focus::List if visible_len > 0 => self.open_reader(),
                _ => {}
            },

            KeyCode::Char('s') => self.with_current(|app, i| {
                if app.busy(i) {
                    return;
                }
                let star = !app.emails[i].starred;
                app.set_mark(i, Mark::Flagged, star);
                app.toast(if star { "Destacado ★" } else { "Ya no está destacado" }, ToastKind::Info);
            }),
            KeyCode::Char('u') => self.with_current(|app, i| {
                if app.busy(i) {
                    return;
                }
                let read = app.emails[i].unread;
                app.set_mark(i, Mark::Seen, read);
                app.toast(if read { "Marcado como leído" } else { "Marcado como no leído" }, ToastKind::Info);
            }),
            KeyCode::Char('e') => self.move_current(Folder::Archive, "Archivado"),
            KeyCode::Char('d') | KeyCode::Char('#') => {
                self.move_current(Folder::Trash, "Movido a la papelera")
            }

            // Filtro de remitentes nuevos.
            KeyCode::Char('a') if self.in_screener() => self.screen(true),
            KeyCode::Char('b') if self.in_screener() => self.screen(false),
            _ => {}
        }
    }

    // ── Navegación ──────────────────────────────────────────────────────

    fn focus_next(&mut self) {
        self.focus = match self.focus {
            Focus::Sidebar => Focus::List,
            Focus::List if self.current().is_some() => {
                self.mark_current_read();
                Focus::Reader
            }
            other => other,
        };
    }

    fn focus_prev(&mut self) {
        self.focus = match self.focus {
            Focus::Reader => Focus::List,
            _ => Focus::Sidebar,
        };
    }

    fn open_reader(&mut self) {
        self.mark_current_read();
        self.focus = Focus::Reader;
        self.reader_scroll = 0;
    }

    fn mark_current_read(&mut self) {
        // Si se está moviendo, se queda como está (sin avisar: solo se abrió).
        if let Some(i) = self.current_index()
            && self.emails[i].unread
            && !self.changes.is_moving(self.emails[i].id)
        {
            self.set_mark(i, Mark::Seen, true);
        }
    }

    fn move_by(&mut self, delta: i32) {
        match self.focus {
            Focus::Sidebar => {
                let max = self.sidebar.len() as i32 - 1;
                self.sidebar_idx = (self.sidebar_idx as i32 + delta).clamp(0, max) as usize;
                self.list_idx = 0;
                self.list_offset = 0;
                self.reader_scroll = 0;
            }
            Focus::List => {
                let max = self.visible().len() as i32 - 1;
                self.list_idx = (self.list_idx as i32 + delta).clamp(0, max.max(0)) as usize;
                self.reader_scroll = 0;
            }
            Focus::Reader => {
                let step = if delta.abs() == 1 { delta * 2 } else { delta };
                let max = self.reader_max_scroll as i32;
                self.reader_scroll = (self.reader_scroll as i32 + step).clamp(0, max) as u16;
            }
        }
    }

    fn with_current(&mut self, f: impl FnOnce(&mut App, usize)) {
        if let Some(i) = self.current_index() {
            f(self, i);
        }
    }

    pub(crate) fn clamp_list(&mut self) {
        let len = self.visible().len();
        if self.list_idx >= len {
            self.list_idx = len.saturating_sub(1);
        }
        if len == 0 && self.focus == Focus::Reader {
            self.focus = Focus::List;
        }
        self.reader_scroll = 0;
    }

    fn move_current(&mut self, folder: Folder, message: &str) {
        self.with_current(|app, i| {
            if app.emails[i].folder == folder {
                app.toast(format!("Ya está en {}", folder.name()), ToastKind::Info);
            } else if app.move_emails(&[i], folder) > 0 {
                app.toast(message, ToastKind::Info);
            }
        });
    }

    // ── Filtro de remitentes nuevos ─────────────────────────────────────

    fn in_screener(&self) -> bool {
        self.current().is_some_and(|e| e.folder == Folder::Screener)
    }

    fn screen(&mut self, accept: bool) {
        self.with_current(|app, i| {
            let name = app.emails[i].from.clone();
            let to = if accept { Folder::Inbox } else { Folder::Trash };
            if app.move_emails(&[i], to) == 0 {
                return;
            }
            if accept {
                app.toast(format!("{name} ahora llega a tu bandeja"), ToastKind::Success);
            } else {
                app.toast(format!("{name} bloqueado: no volverás a verlo"), ToastKind::Warning);
            }
        });
    }

    // ── Búsqueda ────────────────────────────────────────────────────────

    fn open_search(&mut self) {
        let mut state = SearchState { query: String::new(), selected: 0, results: vec![] };
        self.run_search(&mut state);
        self.overlay = Overlay::Search(state);
    }

    fn run_search(&self, state: &mut SearchState) {
        let q = state.query.trim();
        let mut results = Vec::new();

        for (i, e) in self.emails.iter().enumerate() {
            if e.folder == Folder::Trash {
                continue;
            }
            if q.is_empty() {
                results.push(SearchHit { email: i, score: 0, from_hits: vec![], subject_hits: vec![], in_body: false });
                continue;
            }
            let from = fuzzy::fuzzy_match(q, &e.from);
            let subject = fuzzy::fuzzy_match(q, &e.subject);
            if from.is_some() || subject.is_some() {
                let score = from.as_ref().map_or(i32::MIN, |m| m.0).max(subject.as_ref().map_or(i32::MIN, |m| m.0));
                results.push(SearchHit {
                    email: i,
                    score,
                    from_hits: from.map(|m| m.1).unwrap_or_default(),
                    subject_hits: subject.map(|m| m.1).unwrap_or_default(),
                    in_body: false,
                });
            } else if fuzzy::contains(&plain_text(e), q) {
                results.push(SearchHit { email: i, score: -1000, from_hits: vec![], subject_hits: vec![], in_body: true });
            }
        }

        results.sort_by(|a, b| b.score.cmp(&a.score).then(a.email.cmp(&b.email)));
        state.results = results;
        state.selected = 0;
    }

    fn on_key_search(&mut self, mut state: SearchState, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => return,
            KeyCode::Enter => {
                if let Some(hit) = state.results.get(state.selected) {
                    self.jump_to(hit.email);
                }
                return;
            }
            KeyCode::Down | KeyCode::Tab => {
                state.selected = (state.selected + 1).min(state.results.len().saturating_sub(1))
            }
            KeyCode::Char('j') | KeyCode::Char('n') if ctrl => {
                state.selected = (state.selected + 1).min(state.results.len().saturating_sub(1))
            }
            KeyCode::Up | KeyCode::BackTab => state.selected = state.selected.saturating_sub(1),
            KeyCode::Char('k') | KeyCode::Char('p') if ctrl => {
                state.selected = state.selected.saturating_sub(1)
            }
            KeyCode::Backspace => {
                state.query.pop();
                self.run_search(&mut state);
            }
            KeyCode::Char('u') if ctrl => {
                state.query.clear();
                self.run_search(&mut state);
            }
            KeyCode::Char(c) if !ctrl => {
                state.query.push(c);
                self.run_search(&mut state);
            }
            _ => {}
        }
        self.overlay = Overlay::Search(state);
    }

    /// Abre un correo concreto: selecciona su carpeta y lo muestra.
    fn jump_to(&mut self, email: usize) {
        let folder = self.emails[email].folder;
        self.sidebar_idx = self
            .sidebar
            .iter()
            .position(|&s| s == SidebarItem::Folder(folder))
            .unwrap_or(0);
        self.list_idx = self.visible().iter().position(|&i| i == email).unwrap_or(0);
        self.open_reader();
    }

    // ── Newsletters ─────────────────────────────────────────────────────

    fn on_key_newsletters(&mut self, mut state: NewslettersState, key: KeyEvent) {
        let len = self.newsletters.len();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('U') => return,
            KeyCode::Char('j') | KeyCode::Down => state.selected = (state.selected + 1).min(len - 1),
            KeyCode::Char('k') | KeyCode::Up => state.selected = state.selected.saturating_sub(1),
            KeyCode::Char(' ') => {
                let n = &mut self.newsletters[state.selected];
                if n.status == SubStatus::Subscribed {
                    n.marked = !n.marked;
                }
                state.selected = (state.selected + 1).min(len - 1);
            }
            KeyCode::Enter => {
                let mut targets: Vec<usize> =
                    (0..len).filter(|&i| self.newsletters[i].marked).collect();
                if targets.is_empty() && self.newsletters[state.selected].status == SubStatus::Subscribed {
                    targets.push(state.selected);
                }
                for &i in &targets {
                    let n = &mut self.newsletters[i];
                    n.status = SubStatus::Unsubscribed;
                    n.marked = false;
                }
                match targets.len() {
                    0 => {}
                    1 => {
                        let name = self.newsletters[targets[0]].name.clone();
                        self.toast(format!("Te diste de baja de {name}"), ToastKind::Success);
                    }
                    n => self.toast(format!("Te diste de baja de {n} newsletters"), ToastKind::Success),
                }
            }
            KeyCode::Char('A') => {
                let n = &self.newsletters[state.selected];
                let (name, addr) = (n.name.clone(), n.addr.clone());
                let from_sender: Vec<usize> =
                    (0..self.emails.len()).filter(|&i| self.emails[i].folder == Folder::Inbox && (self.emails[i].from == name || self.emails[i].addr == addr)).collect();
                match self.move_emails(&from_sender, Folder::Archive) {
                    0 if from_sender.is_empty() => self.toast(format!("No hay correos de {name} en la bandeja"), ToastKind::Info),
                    0 => {}
                    1 => self.toast(format!("Se archivó 1 correo de {name}"), ToastKind::Info),
                    count => self.toast(format!("Se archivaron {count} correos de {name}"), ToastKind::Info),
                }
            }
            _ => {}
        }
        self.overlay = Overlay::Newsletters(state);
    }

    // ── Redactar ────────────────────────────────────────────────────────

    fn open_compose(&mut self, reply_to: Option<usize>) {
        let state = match reply_to {
            Some(i) => {
                let e = &self.emails[i];
                let subject = if e.subject.starts_with("Re:") {
                    e.subject.clone()
                } else {
                    format!("Re: {}", e.subject)
                };
                ComposeState {
                    to: e.addr.to_string(),
                    subject,
                    body: String::new(),
                    field: ComposeField::Body,
                    attachments: vec![],
                    in_reply_to: e.message_id.clone(),
                }
            }
            None => ComposeState {
                to: String::new(),
                subject: String::new(),
                body: String::new(),
                field: ComposeField::To,
                attachments: vec![],
                in_reply_to: None,
            },
        };
        self.overlay = Overlay::Compose(state);
    }

    fn on_key_compose(&mut self, mut state: ComposeState, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                if !state.body.trim().is_empty() || !state.subject.trim().is_empty() {
                    self.toast("Borrador guardado", ToastKind::Info);
                }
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
                    self.pending = Some(PendingSend { draft: state, started: Instant::now() });
                    return;
                }
            },
            // Adjuntar de verdad aún no existe: con una cuenta real no se finge.
            KeyCode::Char('a') if ctrl && self.worker.is_some() => {
                self.toast("Adjuntar archivos todavía no está disponible", ToastKind::Warning);
            }
            KeyCode::Char('a') if ctrl => {
                if state.attachments.is_empty() {
                    state.attachments.push(Attachment { name: "captura-termail.png".into(), size: "1.2 MB".into() });
                } else {
                    state.attachments.clear();
                }
            }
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
                ComposeField::Body => state.body.push('\n'),
            },
            KeyCode::Backspace => {
                field_mut(&mut state).pop();
            }
            KeyCode::Char(c) if !ctrl => field_mut(&mut state).push(c),
            _ => {}
        }
        self.overlay = Overlay::Compose(state);
    }

    fn undo_send(&mut self) {
        if let Some(pending) = self.pending.take() {
            self.overlay = Overlay::Compose(pending.draft);
            self.toast("Envío cancelado", ToastKind::Warning);
        }
    }

    /// Pone una copia en Enviados y, con una cuenta real, lo envía. Con datos de
    /// prueba no se envía nada.
    fn deliver(&mut self, draft: ComposeState) {
        let subject = if draft.subject.trim().is_empty() { "(sin asunto)".to_string() } else { draft.subject.clone() };
        let preview: String = draft.body.lines().next().unwrap_or("").chars().take(80).collect();

        let id = self.new_email_id();
        self.emails.insert(
            0,
            Email {
                id,
                folder: Folder::Sent,
                from: draft.to.clone(),
                addr: draft.to.clone(),
                to: draft.to.clone(),
                subject: subject.clone(),
                preview,
                uid: 0,
                received_at: self.now.timestamp(),
                unread: false,
                starred: false,
                labels: vec![],
                attachments: draft.attachments.clone(),
                newsletter: false,
                body: vec![Block::Text(draft.body.clone())],
                partial: None,
                message_id: None,
            },
        );
        // Al insertar al principio, la selección se desplaza una posición.
        if self.current_view() == SidebarItem::Folder(Folder::Sent) {
            self.list_idx += 1;
        }
        if self.worker.is_some() {
            self.send_draft(id, draft);
        } else {
            self.toast(format!("Enviado: {subject}"), ToastKind::Success);
        }
    }
}

fn field_mut(state: &mut ComposeState) -> &mut String {
    match state.field {
        ComposeField::To => &mut state.to,
        ComposeField::Subject => &mut state.subject,
        ComposeField::Body => &mut state.body,
    }
}

/// Todo el texto del cuerpo, para la búsqueda de texto completo.
pub fn plain_text(e: &Email) -> String {
    let mut out = e.preview.clone();
    for block in &e.body {
        match block {
            Block::Text(s) | Block::Heading(s) | Block::Quote(s) => {
                out.push(' ');
                out.push_str(s);
            }
            Block::List(items) => {
                for s in items {
                    out.push(' ');
                    out.push_str(s);
                }
            }
            Block::Table { headers, rows } => {
                for s in headers.iter().chain(rows.iter().flatten()) {
                    out.push(' ');
                    out.push_str(s);
                }
            }
            _ => {}
        }
    }
    out
}
