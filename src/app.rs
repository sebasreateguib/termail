//! Estado de la aplicación y manejo del teclado.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::fuzzy;
use jiff::ZonedDateTime;

use crate::attachments::{FileAction, Files, PickerState};
use crate::backend::{Mailbox, Mark};
use crate::cache::Searcher;
use crate::changes::Changes;
use crate::dates;
pub use crate::compose::{ComposeField, ComposeState};
use crate::model::{Account, Block, Email, Folder, Label, Tab};
use crate::sync::{FullTexts, Phase, Sync};
use crate::worker::{Request, Worker};

/// Puntuación de los resultados que solo tienen la palabra en el texto: van los últimos.
const IN_BODY: i32 = -1000;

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
    /// Una pestaña de la bandeja de entrada.
    Tab(Tab),
    Folder(Folder),
    Label(Label),
}

pub enum Hit {
    /// El `id` de uno de los que hay en las listas: su posición puede cambiar con la
    /// búsqueda abierta.
    Listed(u64),
    /// Uno que solo está guardado en el equipo. Sin su texto.
    Stored(Box<Email>),
}

pub struct SearchHit {
    pub email: Hit,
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

pub enum Overlay {
    None,
    Search(SearchState),
    Compose(ComposeState),
    /// Elegir uno de los adjuntos del correo.
    Files(PickerState),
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
    /// El hilo que habla con el servidor, si hay una cuenta real.
    pub worker: Option<Worker>,
    pub sync: Sync,
    pub fulltext: FullTexts,
    /// Los cambios del usuario que van camino del servidor.
    pub changes: Changes,
    /// Para buscar en todo el correo guardado, si hay una cuenta real.
    pub searcher: Option<Searcher>,
    /// Cuántos correos se pueden buscar ahí y cuántos hay, si ya se sabe.
    pub searchable: Option<(u32, u32)>,
    /// Los adjuntos que se están descargando.
    pub files: Files,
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
        // La bandeja de entrada sale repartida en sus pestañas.
        let sidebar = Tab::ALL
            .iter()
            .map(|&t| SidebarItem::Tab(t))
            .chain(Folder::ALL.iter().filter(|&&f| f != Folder::Inbox).map(|&f| SidebarItem::Folder(f)))
            .chain(Label::ALL.iter().filter(|l| emails.iter().any(|e| e.labels.contains(l))).map(|&l| SidebarItem::Label(l)))
            .collect();
        Self {
            account: mailbox.account,
            now: mailbox.overview.now,
            activity: mailbox.overview.activity,
            total_mails: mailbox.overview.total_mails,
            emails,
            worker: None,
            sync: Sync::demo(),
            fulltext: FullTexts::default(),
            changes: Changes::default(),
            searcher: None,
            searchable: None,
            files: Files::default(),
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
                SidebarItem::Tab(t) => e.folder == Folder::Inbox && e.tab == t,
                SidebarItem::Folder(Folder::Starred) => e.starred && !hidden(e),
                SidebarItem::Folder(f) => e.folder == f,
                SidebarItem::Label(l) => e.labels.contains(&l) && !hidden(e),
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Los que piden atención: la pestaña Principal y los remitentes nuevos. El resto de
    /// la bandeja (promociones, avisos) no cuenta.
    fn needs_attention(e: &Email) -> bool {
        matches!((e.folder, e.tab), (Folder::Inbox, Tab::Primary) | (Folder::Screener, _))
    }

    fn is_today(&self, e: &Email) -> bool {
        dates::group(e.received_at, &self.now) == crate::model::Group::Today
    }

    pub fn received_today(&self) -> usize {
        self.emails.iter().filter(|e| Self::needs_attention(e) && self.is_today(e)).count()
    }

    pub fn sent_today(&self) -> usize {
        self.emails.iter().filter(|e| e.folder == Folder::Sent && self.is_today(e)).count()
    }

    pub fn unread_in(&self, item: SidebarItem) -> usize {
        self.visible_in(item).iter().filter(|&&i| self.emails[i].unread).count()
    }

    pub fn total_unread(&self) -> usize {
        self.emails.iter().filter(|e| e.unread && Self::needs_attention(e)).count()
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
        self.sync.untouched = false;
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            // Lo que se estaba escribiendo no se pierde: queda en Borradores.
            if let Overlay::Compose(state) = std::mem::replace(&mut self.overlay, Overlay::None)
                && state.dirty
            {
                self.store_draft(state);
            }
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
            Overlay::Compose(state) => self.on_key_compose(state, key),
            Overlay::Files(state) => self.on_key_files(state, key),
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
            KeyCode::Char('c') => self.open_compose(),
            KeyCode::Char('r') => self.with_current(|app, i| app.open_reply(i)),
            KeyCode::Char('f') => self.with_current(|app, i| app.open_forward(i)),
            KeyCode::Char('z') => self.undo_send(),
            KeyCode::Char('R') => self.refresh(),
            KeyCode::Char('o') => self.attachment_action(FileAction::Open),
            KeyCode::Char('S') => self.attachment_action(FileAction::Save),
            // Las pestañas son lo primero de la barra lateral.
            KeyCode::Char(c @ '1'..='4') => {
                self.focus = Focus::List;
                self.select_sidebar(c as usize - '1' as usize);
            }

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
                // Un borrador se abre para seguir escribiéndolo.
                Focus::List if self.current().is_some_and(|e| e.folder == Folder::Drafts) => self.with_current(|app, i| app.open_draft(i)),
                Focus::List if visible_len > 0 => self.open_reader(),
                _ => {}
            },

            KeyCode::Char('s') => self.with_current(|app, i| {
                if app.busy(i) {
                    return;
                }
                let star = !app.emails[i].starred;
                app.set_mark(i, Mark::Flagged, star);
                app.toast(if star { "Starred ★" } else { "Star removed" }, ToastKind::Info);
            }),
            KeyCode::Char('u') => self.with_current(|app, i| {
                if app.busy(i) {
                    return;
                }
                let read = app.emails[i].unread;
                app.set_mark(i, Mark::Seen, read);
                app.toast(if read { "Marked as read" } else { "Marked as unread" }, ToastKind::Info);
            }),
            KeyCode::Char('e') => self.move_current(Folder::Archive, "Archived"),
            KeyCode::Char('d') | KeyCode::Char('#') => {
                self.move_current(Folder::Trash, "Moved to trash")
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

    fn select_sidebar(&mut self, idx: usize) {
        self.sidebar_idx = idx;
        self.list_idx = 0;
        self.list_offset = 0;
        self.reader_scroll = 0;
    }

    fn move_by(&mut self, delta: i32) {
        match self.focus {
            Focus::Sidebar => {
                let max = self.sidebar.len() as i32 - 1;
                self.select_sidebar((self.sidebar_idx as i32 + delta).clamp(0, max) as usize);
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
                app.toast(format!("Already in {}", folder.name()), ToastKind::Info);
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
                app.toast(format!("{name} now reaches your inbox"), ToastKind::Success);
            } else {
                app.toast(format!("{name} blocked: you won't see them again"), ToastKind::Warning);
            }
        });
    }

    // ── Búsqueda ────────────────────────────────────────────────────────

    fn open_search(&mut self) {
        let mut state = SearchState { query: String::new(), selected: 0, results: vec![] };
        self.run_search(&mut state);
        self.overlay = Overlay::Search(state);
    }

    /// Qué parte del correo se puede buscar, de 0 a 100, mientras se descarga el resto.
    pub fn search_progress(&self) -> Option<u32> {
        let (stored, total) = self.searchable.filter(|(stored, total)| stored < total)?;
        let online = self.sync.phase == Phase::Done && self.sync.trouble.is_none();
        online.then(|| (u64::from(stored) * 100 / u64::from(total)) as u32)
    }

    /// El correo de un resultado. `None` si ya no está.
    pub fn hit_email<'a>(&'a self, hit: &'a SearchHit) -> Option<&'a Email> {
        match &hit.email {
            Hit::Listed(id) => self.emails.iter().find(|e| e.id == *id),
            Hit::Stored(e) => Some(e),
        }
    }

    /// Abre un resultado. Si no estaba en las listas, lo lee del equipo y lo añade.
    fn open_hit(&mut self, hit: &SearchHit) {
        let (folder, uid) = match &hit.email {
            Hit::Listed(id) => return self.jump_to(*id),
            Hit::Stored(e) => (e.folder, e.uid),
        };
        if !self.emails.iter().any(|e| (e.folder, e.uid) == (folder, uid))
            && let Some(email) = self.searcher.as_ref().and_then(|s| s.email(folder, uid))
        {
            self.merge(vec![email]);
            if let Some(worker) = &self.worker {
                worker.request(Request::Track { folder, uid });
            }
        }
        // Si ya no está guardado, `jump_to` lo dice.
        let id = self.emails.iter().find(|e| (e.folder, e.uid) == (folder, uid)).map_or(0, |e| e.id);
        self.jump_to(id);
    }

    fn run_search(&self, state: &mut SearchState) {
        let q = state.query.trim();
        let mut results = Vec::new();

        // Vienen de más reciente a más antiguo, y ordenar por puntos conserva ese orden.
        for e in &self.emails {
            if e.folder == Folder::Trash {
                continue;
            }
            if q.is_empty() {
                results.push(SearchHit { email: Hit::Listed(e.id), score: 0, from_hits: vec![], subject_hits: vec![], in_body: false });
                continue;
            }
            let from = fuzzy::fuzzy_match(q, &e.from);
            let subject = fuzzy::fuzzy_match(q, &e.subject);
            if from.is_some() || subject.is_some() {
                let score = from.as_ref().map_or(i32::MIN, |m| m.0).max(subject.as_ref().map_or(i32::MIN, |m| m.0));
                results.push(SearchHit {
                    email: Hit::Listed(e.id),
                    score,
                    from_hits: from.map(|m| m.1).unwrap_or_default(),
                    subject_hits: subject.map(|m| m.1).unwrap_or_default(),
                    in_body: false,
                });
            } else if fuzzy::contains(&plain_text(e), q) {
                results.push(SearchHit { email: Hit::Listed(e.id), score: IN_BODY, from_hits: vec![], subject_hits: vec![], in_body: true });
            }
        }

        // Del resto del correo, lo que tenga esas palabras.
        let found = self.searcher.as_ref().map(|s| s.search(q)).unwrap_or_default();
        let listed: HashMap<(Folder, u32), u64> = self.emails.iter().map(|e| ((e.folder, e.uid), e.id)).collect();
        let already: HashSet<u64> = results.iter().filter_map(|h| if let Hit::Listed(id) = h.email { Some(id) } else { None }).collect();
        for f in found {
            let e = f.email;
            let id = listed.get(&(e.folder, e.uid)).copied();
            // Los que se acaban de mover aún salen aquí en su sitio de antes.
            if id.is_some_and(|id| already.contains(&id)) || self.changes.is_gone(e.folder, e.uid) {
                continue;
            }
            let from = fuzzy::fuzzy_match(q, &e.from);
            let subject = fuzzy::fuzzy_match(q, &e.subject);
            let score = from.as_ref().map_or(IN_BODY, |m| m.0).max(subject.as_ref().map_or(IN_BODY, |m| m.0));
            results.push(SearchHit {
                email: id.map_or_else(|| Hit::Stored(Box::new(e)), Hit::Listed),
                // Una palabra en el remitente y otra en el asunto: vale más que en el texto.
                score: if f.in_header { score.max(0) } else { score },
                from_hits: from.map(|m| m.1).unwrap_or_default(),
                subject_hits: subject.map(|m| m.1).unwrap_or_default(),
                in_body: !f.in_header && score == IN_BODY,
            });
        }

        // A igual puntuación, lo más reciente.
        results.sort_by_cached_key(|h| std::cmp::Reverse((h.score, self.hit_email(h).map(|e| e.received_at))));
        state.results = results;
        state.selected = 0;
    }

    fn on_key_search(&mut self, mut state: SearchState, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => return,
            KeyCode::Enter => {
                if let Some(hit) = state.results.get(state.selected) {
                    self.open_hit(hit);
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
    fn jump_to(&mut self, id: u64) {
        let Some(email) = self.emails.iter().position(|e| e.id == id) else {
            self.toast("That email is no longer there", ToastKind::Info);
            return;
        };
        let e = &self.emails[email];
        let place = if e.folder == Folder::Inbox { SidebarItem::Tab(e.tab) } else { SidebarItem::Folder(e.folder) };
        self.sidebar_idx = self.sidebar.iter().position(|&s| s == place).unwrap_or(0);
        self.list_idx = self.visible().iter().position(|&i| i == email).unwrap_or(0);
        self.open_reader();
    }

    // ── Enviar ──────────────────────────────────────────────────────────

    fn undo_send(&mut self) {
        if let Some(pending) = self.pending.take() {
            self.overlay = Overlay::Compose(pending.draft);
            self.toast("Sending canceled", ToastKind::Warning);
        }
    }

    /// Pone una copia en Enviados y, con una cuenta real, lo envía. Con datos de
    /// prueba no se envía nada. Si era un borrador, sale de Borradores.
    pub(crate) fn deliver(&mut self, draft: ComposeState) {
        let subject = draft.subject_or_default();
        let body = draft.full_body();
        let preview: String = body.lines().next().unwrap_or("").chars().take(80).collect();
        let draft_copy = draft.draft.and_then(|id| self.take_email(id));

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
                tab: Tab::Primary,
                attachments: draft.local_attachments(),
                body: vec![Block::Text(body)],
                partial: None,
                message_id: None,
                in_reply_to: draft.in_reply_to.clone(),
            },
        );
        // Al insertar al principio, la selección se desplaza una posición.
        if self.current_view() == SidebarItem::Folder(Folder::Sent) {
            self.list_idx += 1;
        }
        if self.worker.is_some() {
            self.send_draft(id, draft, draft_copy);
        } else {
            self.toast(format!("Sent: {subject}"), ToastKind::Success);
        }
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
