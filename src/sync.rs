//! La relación de la aplicación con el worker: carga en segundo plano y texto
//! completo bajo demanda. Y, ya cargado, los cambios hechos fuera de termail.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use jiff::ZonedDateTime;

use crate::app::{Focus, SPLASH_TIME, ToastKind};
use crate::backend::{self, MessageState};
use crate::cache::Saved;
use crate::model::{Account, Email, Folder};
use crate::worker::{Event, Request, Worker};

/// La pantalla de inicio no dura menos que esto, aunque los datos lleguen antes.
const MIN_SPLASH: Duration = Duration::from_millis(900);
/// Cada cuánto se actualiza "ahora" (para que "hoy" cambie a medianoche).
const CLOCK_REFRESH: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Loading,
    Done,
    Failed(String),
}

/// Cómo va la sincronización con el servidor.
pub struct Sync {
    pub phase: Phase,
    /// Lo que está haciendo ahora, mientras carga.
    pub status: String,
    /// Correos de la bandeja ya descargados y cuántos se van a descargar.
    pub inbox_loaded: u32,
    pub inbox_target: u32,
    /// Ya llegó el primer trozo de la bandeja (la interfaz puede salir).
    pub first_chunk: bool,
    pub synced_at: Option<Instant>,
    /// La última revisión falló (y por qué). Se sigue intentando.
    pub trouble: Option<String>,
    /// El usuario pidió actualizar y aún no hay respuesta.
    pub refreshing: bool,
    /// Se abrió con los correos guardados en el equipo.
    pub restored: bool,
    /// Desde que se abrió no se pulsó nada: lo nuevo que llegue se pone a la vista.
    pub untouched: bool,
    clock_at: Instant,
}

impl Sync {
    /// Sin servidor: los datos de prueba, que se dan por sincronizados hace un minuto.
    pub fn demo() -> Self {
        let now = Instant::now();
        Self {
            phase: Phase::Done,
            status: String::new(),
            inbox_loaded: 0,
            inbox_target: 0,
            first_chunk: true,
            synced_at: now.checked_sub(Duration::from_secs(60)),
            trouble: None,
            refreshing: false,
            restored: false,
            untouched: false,
            clock_at: now,
        }
    }

    fn connecting() -> Self {
        Self { phase: Phase::Loading, status: "Connecting…".into(), first_chunk: false, synced_at: None, ..Self::demo() }
    }

    pub fn is_loading(&self) -> bool {
        self.phase == Phase::Loading
    }
}

/// Qué se sabe del texto completo de los correos que vienen cortados.
#[derive(Default)]
pub struct FullTexts {
    requested: HashSet<(Folder, u32)>,
    failed: HashSet<(Folder, u32)>,
}

/// Lo que el lector avisa debajo de un texto incompleto.
#[derive(Debug, PartialEq)]
pub enum TextNote {
    Downloading,
    Failed,
    /// Solo se tiene el principio de un texto de tantos bytes.
    Partial(u32),
}

/// Lo que dibuja la pantalla de inicio.
pub struct SplashView {
    /// Avance de la barra, de 0 a 1.
    pub bar: f32,
    pub count: u32,
    pub total: u32,
    pub phase: String,
    pub done: bool,
}

impl crate::app::App {
    /// Una aplicación vacía que se va llenando con lo que mande el worker.
    pub fn connecting(account: Account, worker: Worker) -> Self {
        let mut app = Self::new(backend::Mailbox {
            account,
            emails: vec![],
            overview: backend::Overview { now: ZonedDateTime::now(), activity: [0; 14], total_mails: 0 },
        });
        app.worker = Some(worker);
        app.sync = Sync::connecting();
        app
    }

    /// Pone los correos guardados la última vez. Con ellos no hace falta pantalla de
    /// inicio: la interfaz se puede usar ya, mientras se pregunta al servidor qué cambió.
    pub fn restore(&mut self, saved: Saved) {
        if let Some((activity, total)) = saved.figures {
            (self.activity, self.total_mails) = (activity, total);
        }
        if saved.emails.is_empty() {
            return;
        }
        self.merge(saved.emails);
        self.sync.first_chunk = true;
        self.sync.restored = true;
        self.sync.untouched = true;
        self.splash = None;
    }

    /// Termina el hilo del servidor y cierra la sesión (espera un poco como mucho).
    ///
    /// Un correo que esperaba su plazo para deshacer el envío se envía ya: salir no es
    /// cancelarlo. Si hay cambios camino del servidor (un envío, un borrador), se
    /// espera más para que lleguen.
    pub fn shutdown(&mut self) {
        if let Some(pending) = self.pending.take() {
            self.deliver(pending.draft);
        }
        if let Some(worker) = self.worker.take() {
            let wait = if self.changes.in_flight() > 0 { Duration::from_secs(30) } else { Duration::from_millis(1500) };
            worker.shutdown(wait);
        }
    }

    // ── Pantalla de inicio ──────────────────────────────────────────────

    pub fn splash_view(&self) -> Option<SplashView> {
        let start = self.splash?;
        if self.worker.is_some() {
            let target = self.sync.inbox_target;
            return Some(SplashView {
                bar: if target > 0 { self.sync.inbox_loaded as f32 / target as f32 } else { 0.02 },
                count: self.sync.inbox_loaded,
                total: target,
                phase: self.sync.status.clone(),
                done: self.sync.first_chunk,
            });
        }
        // Datos de prueba: una animación con el tiempo.
        let progress = (start.elapsed().as_secs_f32() / SPLASH_TIME.as_secs_f32()).min(1.0);
        // Empieza rápido y frena al final, como una descarga real.
        let p = 1.0 - (1.0 - progress).powi(3);
        let (phase, done) = match p {
            p if p < 0.25 => ("Connecting to imap.ejemplo.com…", false),
            p if p < 0.75 => ("Downloading new emails…", false),
            p if p < 0.999 => ("Preparing search…", false),
            _ => ("All set", true),
        };
        Some(SplashView { bar: p, count: (p * self.total_mails as f32).round() as u32, total: self.total_mails, phase: phase.into(), done })
    }

    /// ¿Ya puede irse la pantalla de inicio?
    pub(crate) fn splash_finished(&self, start: Instant) -> bool {
        if self.worker.is_none() {
            return start.elapsed() >= SPLASH_TIME;
        }
        matches!(self.sync.phase, Phase::Failed(_)) || (self.sync.first_chunk && start.elapsed() >= MIN_SPLASH)
    }

    // ── Eventos del worker ──────────────────────────────────────────────

    pub(crate) fn poll_worker(&mut self) {
        let Some(worker) = &self.worker else { return };
        for event in worker.events() {
            self.apply(event);
        }
        if self.worker.is_some() && self.sync.clock_at.elapsed() >= CLOCK_REFRESH {
            self.sync.clock_at = Instant::now();
            self.now = ZonedDateTime::now();
        }
    }

    fn apply(&mut self, event: Event) {
        match event {
            Event::Status(status) => self.sync.status = status,
            Event::Ready { account } => self.account = account,
            Event::Overview(o) => {
                self.now = o.now;
                self.activity = o.activity;
                self.total_mails = o.total_mails;
            }
            Event::Emails { folder, emails, target } => {
                self.merge(emails);
                if folder == Folder::Inbox {
                    self.sync.inbox_loaded = self.emails.iter().filter(|e| e.folder == Folder::Inbox).count() as u32;
                    self.sync.inbox_target = target;
                    self.sync.first_chunk = true;
                }
            }
            Event::Done => {
                self.sync.phase = Phase::Done;
                self.sync.status.clear();
                self.sync.synced_at = Some(Instant::now());
            }
            Event::Folder { folder, messages, gone } => self.apply_folder(folder, &messages, &gone),
            Event::Searchable { stored, total } => self.searchable = Some((stored, total)),
            Event::Synced => {
                self.sync.synced_at = Some(Instant::now());
                self.sync.trouble = None;
                if std::mem::take(&mut self.sync.refreshing) {
                    self.toast("Up to date", ToastKind::Success);
                }
            }
            Event::SyncFailed(message) => {
                if std::mem::take(&mut self.sync.refreshing) {
                    self.toast(format!("Couldn't refresh: {message}"), ToastKind::Warning);
                }
                self.sync.trouble = Some(message);
            }
            Event::FullText { folder, uid, result } => self.apply_full_text(folder, uid, result),
            Event::Attachment { id, result } => self.apply_attachment(id, result),
            Event::Changed { id, result } => self.apply_changed(id, result),
            Event::Failed(message) => {
                self.fail_pending(&message);
                self.fail_downloads();
                self.toast(format!("Offline: {message}"), ToastKind::Warning);
                self.sync.phase = Phase::Failed(message);
            }
            // El hilo terminó: lo que quedara pendiente ya no lo va a hacer nadie.
            Event::Closed => {
                self.fail_downloads();
                self.fail_pending("the connection to the server was closed");
            }
        }
    }

    /// Añade correos nuevos sin mover la selección de sitio ni repetir ninguno.
    pub(crate) fn merge(&mut self, new: Vec<Email>) {
        let selected = self.current().map(|e| e.id);
        let known: HashSet<(Folder, u32)> = self.emails.iter().map(|e| (e.folder, e.uid)).collect();
        // Si llega correo mientras se carga, los números de posición se corren y un
        // mismo mensaje puede venir en dos trozos. Y uno que el usuario acaba de mover
        // puede llegar todavía desde su carpeta vieja.
        let fresh: Vec<Email> = new
            .into_iter()
            .filter(|e| e.uid == 0 || !(known.contains(&(e.folder, e.uid)) || self.changes.is_gone(e.folder, e.uid)))
            .collect();
        for mut e in fresh {
            // La copia local de uno recién enviado o movido, que no sabía su uid: ya lo sabe.
            let copy = self.emails.iter_mut().find(|c| {
                e.uid != 0 && c.uid == 0 && c.folder == e.folder && c.message_id.is_some() && c.message_id == e.message_id && !self.changes.is_moving(c.id)
            });
            if let Some(copy) = copy {
                e.id = copy.id;
                *copy = e;
                continue;
            }
            e.id = self.new_email_id();
            self.emails.push(e);
        }
        self.emails.sort_by_key(|e| std::cmp::Reverse(e.received_at));
        if self.sync.untouched {
            self.list_idx = 0;
        } else if let Some(id) = selected
            && let Some(pos) = self.visible().iter().position(|&i| self.emails[i].id == id)
        {
            self.list_idx = pos;
        }
    }

    /// Pone una carpeta como está en el servidor: quita los correos que ya no están
    /// y actualiza las marcas y la pestaña de los demás. Lo que el usuario cambió y el servidor
    /// aún no confirmó se queda como lo dejó: la foto es de antes de ese cambio.
    fn apply_folder(&mut self, folder: Folder, messages: &[MessageState], gone: &HashSet<u32>) {
        let there: HashMap<u32, MessageState> = messages.iter().map(|m| (m.uid, *m)).collect();
        let selected = self.current().map(|e| e.id);
        self.keeping_selection(|app| {
            app.emails.retain(|e| e.folder != folder || !gone.contains(&e.uid));
            for e in app.emails.iter_mut().filter(|e| e.folder == folder && e.uid != 0) {
                let Some(m) = there.get(&e.uid) else { continue };
                e.tab = m.tab;
                if !app.changes.is_marking(e.id) {
                    e.unread = m.unread;
                    e.starred = m.starred;
                }
            }
        });
        // Si se estaba leyendo uno que ya no está, no se cambia por otro sin decirlo.
        if self.focus == Focus::Reader && self.current().map(|e| e.id) != selected {
            self.focus = Focus::List;
            self.toast("The email you were reading is no longer here: it changed outside termail", ToastKind::Info);
        }
    }

    /// Pide mirar ya qué cambió en el servidor.
    pub(crate) fn refresh(&mut self) {
        let Some(worker) = &self.worker else {
            self.toast("This is sample data: there is nothing to refresh", ToastKind::Info);
            return;
        };
        // Mientras carga, ya está trayendo lo último.
        if self.sync.is_loading() || self.sync.refreshing {
            return;
        }
        if worker.request(Request::Refresh) {
            self.sync.refreshing = true;
        } else {
            self.toast("No connection to the server: close termail and open it again", ToastKind::Warning);
        }
    }

    // ── Texto completo ──────────────────────────────────────────────────

    /// Si el correo seleccionado viene cortado, pide su texto entero (una vez).
    pub(crate) fn request_full_text(&mut self) {
        let Some(worker) = &self.worker else { return };
        let Some(e) = self.current().filter(|e| e.partial.is_some() && e.uid != 0) else { return };
        let key = (e.folder, e.uid);
        if self.fulltext.requested.insert(key) {
            worker.request(Request::FullText { folder: key.0, uid: key.1 });
        }
    }

    fn apply_full_text(&mut self, folder: Folder, uid: u32, result: Result<backend::Text, String>) {
        match result {
            Ok(text) => {
                // Si mientras tanto se movió o se borró el correo, no hay nada que actualizar.
                if let Some(e) = self.emails.iter_mut().find(|e| e.folder == folder && e.uid == uid) {
                    e.body = text.body;
                    e.preview = text.preview;
                    e.partial = None;
                }
            }
            Err(message) => {
                self.fulltext.failed.insert((folder, uid));
                self.toast(format!("Couldn't download the full text: {message}"), ToastKind::Warning);
            }
        }
    }

    /// Qué avisar debajo del texto de un correo, si no se ve entero.
    pub fn text_note(&self, e: &Email) -> Option<TextNote> {
        let size = e.partial?;
        let key = (e.folder, e.uid);
        Some(if self.fulltext.failed.contains(&key) || matches!(self.sync.phase, Phase::Failed(_)) {
            TextNote::Failed
        } else if self.fulltext.requested.contains(&key) {
            TextNote::Downloading
        } else {
            TextNote::Partial(size)
        })
    }
}

/// "hace 1 min", "hace 3 h"… para la cabecera.
pub fn ago(at: Option<Instant>) -> String {
    match at.map_or(0, |t| t.elapsed().as_secs()) {
        0..=9 => "just now".to_string(),
        s @ 10..=59 => format!("{s}s ago"),
        s @ 60..=3599 => format!("{} min ago", s / 60),
        s => format!("{} h ago", s / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use crate::backend::{BackendError, Mailbox, Overview};
    use crate::mock::MockBackend;
    use crate::model::{Block, Tab};
    use crate::worker::{self, Plan};

    fn account() -> Account {
        Account { address: "yo@ejemplo.com".into() }
    }

    /// Da vueltas al bucle principal hasta que `done` se cumpla (o pasan 10 s).
    fn tick_until(app: &mut App, done: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(app) {
            assert!(Instant::now() < deadline, "la aplicación no llegó al estado esperado");
            app.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn mock_app(plan: Plan) -> App {
        App::connecting(account(), worker::spawn(plan, || async { Ok(MockBackend) }))
    }

    #[test]
    fn the_app_fills_itself_in_the_background() {
        let mut app = mock_app(Plan { inbox_limit: 100, inbox_chunk: 4, ..Plan::default() });
        // Al principio está vacía, conectando y con la pantalla de inicio.
        assert!(app.emails.is_empty() && app.sync.is_loading() && app.splash.is_some());

        tick_until(&mut app, |a| a.sync.phase == Phase::Done);
        assert_eq!(app.emails.len(), 17);
        assert!(app.emails.windows(2).all(|w| w[0].received_at >= w[1].received_at), "los más recientes primero");
        assert!(app.sync.synced_at.is_some() && app.sync.status.is_empty());
        assert_eq!(app.total_mails, 2341);

        // La pantalla de inicio se fue sola, sin que nadie pulsara nada.
        tick_until(&mut app, |a| a.splash.is_none());
        app.shutdown();
    }

    #[test]
    fn the_splash_waits_for_the_first_chunk_but_not_for_the_rest() {
        let mut app = mock_app(Plan::default());
        assert!(app.splash_view().is_some_and(|v| !v.done));
        tick_until(&mut app, |a| a.sync.first_chunk);
        let v = app.splash_view();
        // Con el primer trozo ya está "listo", aunque falten carpetas por cargar.
        assert!(v.is_none() || v.unwrap().done);
        app.shutdown();
    }

    #[test]
    fn a_connection_failure_shows_up_instead_of_hanging_on_the_splash() {
        let worker = worker::spawn::<MockBackend, _, _>(Plan::default(), || async { Err(BackendError("sin red".into())) });
        let mut app = App::connecting(account(), worker);
        tick_until(&mut app, |a| matches!(a.sync.phase, Phase::Failed(_)));
        tick_until(&mut app, |a| a.splash.is_none());
        assert_eq!(app.sync.phase, Phase::Failed("sin red".into()));
        assert!(app.toast.as_ref().is_some_and(|t| t.message.contains("sin red")));
        app.shutdown();
    }

    fn email(uid: u32, folder: Folder, minutes_ago: i64) -> Email {
        Email {
            id: 0,
            folder,
            uid,
            from: format!("Remitente {uid}"),
            addr: format!("r{uid}@x.com"),
            to: "yo@ejemplo.com".into(),
            subject: format!("Asunto {uid}"),
            preview: String::new(),
            received_at: jiff::Timestamp::from_second(1_800_000_000 - minutes_ago * 60).unwrap(),
            unread: false,
            starred: false,
            labels: vec![],
            tab: Tab::Primary,
            attachments: vec![],
            body: vec![Block::Text("principio".into())],
            partial: None,
            message_id: None,
            in_reply_to: None,
        }
    }

    fn app_with(emails: Vec<Email>) -> App {
        App::new(Mailbox {
            account: account(),
            emails,
            overview: Overview { now: ZonedDateTime::now(), activity: [0; 14], total_mails: 0 },
        })
    }

    #[test]
    fn merging_never_repeats_an_email_and_keeps_the_selection_on_the_same_one() {
        let mut app = app_with(vec![email(10, Folder::Inbox, 10), email(9, Folder::Inbox, 20), email(8, Folder::Inbox, 30)]);
        app.list_idx = 1; // el correo 9
        assert_eq!(app.current().unwrap().uid, 9);

        // Llega un trozo con uno repetido (el 8) y uno MÁS NUEVO que lo seleccionado (el 11).
        app.merge(vec![email(8, Folder::Inbox, 30), email(11, Folder::Inbox, 5), email(7, Folder::Inbox, 40)]);

        assert_eq!(app.emails.iter().map(|e| e.uid).collect::<Vec<_>>(), vec![11, 10, 9, 8, 7], "ordenados y sin repetir");
        assert_eq!(app.current().unwrap().uid, 9, "la selección sigue en el mismo correo aunque se haya colado uno por encima");
    }

    #[test]
    fn the_same_uid_in_two_folders_is_two_different_emails() {
        let mut app = app_with(vec![email(5, Folder::Inbox, 10)]);
        app.merge(vec![email(5, Folder::Sent, 20)]);
        assert_eq!(app.emails.len(), 2);
    }

    #[test]
    fn a_cut_email_asks_for_its_full_text_once_and_the_failure_is_shown() {
        let mut cut = email(42, Folder::Inbox, 1);
        cut.partial = Some(300_000);
        let mut app = mock_app(Plan::default());
        tick_until(&mut app, |a| a.sync.phase == Phase::Done);
        app.merge(vec![cut]);
        // La selección se queda donde estaba: se elige el correo cortado.
        app.list_idx = app.visible().iter().position(|&i| app.emails[i].uid == 42).unwrap();
        assert_eq!(app.current().unwrap().uid, 42);

        // Aún no se ha pedido: avisa de que solo se ve el principio.
        assert_eq!(app.text_note(app.current().unwrap()), Some(TextNote::Partial(300_000)));
        app.tick();
        assert_eq!(app.text_note(app.current().unwrap()), Some(TextNote::Downloading));
        // El mock no tiene texto completo: el error llega y se muestra.
        tick_until(&mut app, |a| a.text_note(a.current().unwrap()) == Some(TextNote::Failed));
        assert!(app.toast.as_ref().is_some_and(|t| t.message.contains("full text")));
        // Un correo completo no avisa de nada.
        assert_eq!(app.text_note(&email(1, Folder::Inbox, 1)), None);
        app.shutdown();
    }

    #[test]
    fn the_full_text_replaces_the_cut_one() {
        let mut cut = email(7, Folder::Inbox, 1);
        cut.partial = Some(300_000);
        let mut app = app_with(vec![cut]);
        app.apply_full_text(
            Folder::Inbox,
            7,
            Ok(backend::Text { body: vec![Block::Text("principio y también el final".into())], preview: "principio y también el final".into() }),
        );
        let e = app.current().unwrap();
        assert_eq!(e.partial, None);
        assert_eq!(e.preview, "principio y también el final");
        assert!(matches!(&e.body[0], Block::Text(t) if t.ends_with("el final")));
        assert_eq!(app.text_note(e), None);
        // Un texto que llega para un correo que ya no está no rompe nada.
        app.apply_full_text(Folder::Inbox, 999, Ok(backend::Text { body: vec![], preview: String::new() }));
    }

    // ── Cambios hechos fuera de termail ─────────────────────────────────

    use crate::app::SidebarItem;
    use crate::backend::{FolderState, MailBackend, Mark, Outgoing, Text};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::sync::{Arc, Mutex};
    use tokio::sync::mpsc::UnboundedSender;

    /// Un servidor de mentira con estado: las pruebas lo cambian como lo haría la web.
    #[derive(Clone, Default)]
    struct FakeServer(Arc<Mutex<Fake>>);

    #[derive(Default)]
    struct Fake {
        emails: Vec<Email>,
        /// Los uid que se descargaron enteros después de la carga.
        downloaded: Vec<u32>,
        down: bool,
        /// Cuántas veces se volvió a numerar cada carpeta.
        renumbered: u32,
        /// Los uid que el servidor no sabe dar.
        poison: Vec<u32>,
        news: Option<UnboundedSender<()>>,
    }

    impl FakeServer {
        fn with(emails: Vec<Email>) -> Self {
            Self(Arc::new(Mutex::new(Fake { emails, ..Default::default() })))
        }

        fn edit(&self, f: impl FnOnce(&mut Fake)) {
            f(&mut self.0.lock().unwrap());
        }

        /// Los de una carpeta, del más reciente (uid mayor) al más antiguo.
        fn list(&self, folder: Folder) -> backend::Result<Vec<Email>> {
            let s = self.0.lock().unwrap();
            if s.down {
                return Err(BackendError("sin red".into()));
            }
            let mut v: Vec<Email> = s.emails.iter().filter(|e| e.folder == folder).cloned().collect();
            v.sort_by_key(|e| std::cmp::Reverse(e.uid));
            Ok(v)
        }
    }

    impl MailBackend for FakeServer {
        async fn account(&self) -> backend::Result<Account> {
            Ok(account())
        }
        async fn overview(&self) -> backend::Result<Overview> {
            Ok(Overview { now: ZonedDateTime::now(), activity: [0; 14], total_mails: self.list(Folder::Inbox)?.len() as u32 })
        }
        async fn folders(&self) -> backend::Result<Vec<Folder>> {
            Ok(vec![Folder::Inbox, Folder::Sent, Folder::Trash])
        }
        async fn full_text(&self, _: Folder, _: u32) -> backend::Result<Text> {
            Err(BackendError("no".into()))
        }
        async fn attachment(&self, _: Folder, _: u32, _: &[u32]) -> backend::Result<Vec<u8>> {
            Err(BackendError("no".into()))
        }
        async fn state(&self, folder: Folder, limit: u32, known: &[u32]) -> backend::Result<FolderState> {
            let all = self.list(folder)?;
            let messages = all
                .iter()
                .enumerate()
                .filter(|(n, e)| *n < limit as usize || known.contains(&e.uid))
                .map(|(_, e)| MessageState { uid: e.uid, unread: e.unread, starred: e.starred, tab: e.tab })
                .collect();
            Ok(FolderState { messages, total: all.len() as u32, validity: 1 + self.0.lock().unwrap().renumbered })
        }
        async fn emails_by_uid(&self, folder: Folder, uids: &[u32]) -> backend::Result<Vec<Email>> {
            if uids.iter().any(|u| self.0.lock().unwrap().poison.contains(u)) {
                return Err(BackendError("respuesta ilegible".into()));
            }
            let found = self.list(folder)?.into_iter().filter(|e| uids.contains(&e.uid)).collect();
            self.edit(|s| s.downloaded.extend(uids));
            Ok(found)
        }
        fn searchable(&self) -> Vec<Folder> {
            vec![Folder::Inbox, Folder::Sent, Folder::Archive]
        }
        async fn inventory(&self, folder: Folder) -> backend::Result<FolderState> {
            self.state(folder, u32::MAX, &[]).await
        }
        fn watch(&self, news: UnboundedSender<()>) {
            self.edit(|s| s.news = Some(news));
        }
        async fn set_mark(&self, folder: Folder, uids: &[u32], mark: Mark, on: bool) -> backend::Result<()> {
            self.edit(|s| {
                for e in s.emails.iter_mut().filter(|e| e.folder == folder && uids.contains(&e.uid)) {
                    match mark {
                        Mark::Seen => e.unread = !on,
                        Mark::Flagged => e.starred = on,
                    }
                }
            });
            Ok(())
        }
        async fn move_to(&self, from: Folder, uids: &[u32], to: Folder) -> backend::Result<Vec<(u32, u32)>> {
            self.edit(|s| {
                for e in s.emails.iter_mut().filter(|e| e.folder == from && uids.contains(&e.uid)) {
                    e.folder = to;
                    e.uid += 1000;
                }
            });
            Ok(uids.iter().map(|&u| (u, u + 1000)).collect())
        }
        async fn send(&self, m: &Outgoing) -> backend::Result<()> {
            // Como Gmail: guarda en Enviados una copia con el Message-ID con que salió.
            let mut sent = email(500, Folder::Sent, 0);
            sent.subject = m.subject.clone();
            sent.message_id = m.message_id.clone();
            self.edit(|s| s.emails.push(sent));
            Ok(())
        }
        async fn save_draft(&self, _: &Outgoing) -> backend::Result<u32> {
            Ok(0)
        }
        async fn delete_draft(&self, _: u32) -> backend::Result<()> {
            Ok(())
        }
        async fn close(self) {}
    }

    /// Una aplicación ya cargada con lo que tiene el servidor. Solo revisa cuando se le pide.
    fn synced_app(server: &FakeServer, plan: Plan) -> App {
        let s = server.clone();
        let mut app = App::connecting(account(), worker::spawn(plan, || async { Ok(s) }));
        tick_until(&mut app, |a| a.sync.phase == Phase::Done);
        server.edit(|s| s.downloaded.clear());
        app.splash = None;
        app
    }

    fn press(app: &mut App, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    /// Pulsa `R` y espera a que termine.
    fn refresh(app: &mut App) {
        press(app, KeyCode::Char('R'));
        assert!(app.sync.refreshing);
        tick_until(app, |a| !a.sync.refreshing);
    }

    fn uids(app: &App, folder: Folder) -> Vec<u32> {
        app.visible_in(SidebarItem::Folder(folder)).into_iter().map(|i| app.emails[i].uid).collect()
    }

    fn open_folder(app: &mut App, folder: Folder) {
        app.sidebar_idx = app.sidebar.iter().position(|&s| s == SidebarItem::Folder(folder)).unwrap();
        app.list_idx = 0;
    }

    #[test]
    fn an_email_trashed_here_and_deleted_on_the_web_disappears() {
        let server = FakeServer::with(vec![email(5, Folder::Inbox, 1), email(4, Folder::Inbox, 2)]);
        let mut app = synced_app(&server, Plan::default());
        press(&mut app, KeyCode::Char('d'));
        tick_until(&mut app, |a| a.changes.in_flight() == 0);
        refresh(&mut app);
        assert_eq!((uids(&app, Folder::Inbox), uids(&app, Folder::Trash)), (vec![4], vec![1005]), "una sola copia, en la papelera");

        // Se está leyendo en la papelera cuando se elimina del todo en la web.
        open_folder(&mut app, Folder::Trash);
        press(&mut app, KeyCode::Enter);
        tick_until(&mut app, |a| a.changes.in_flight() == 0);
        assert_eq!(app.focus, Focus::Reader);
        server.edit(|s| s.emails.retain(|e| e.folder != Folder::Trash));
        press(&mut app, KeyCode::Char('R'));
        tick_until(&mut app, |a| a.visible_in(SidebarItem::Folder(Folder::Trash)).is_empty());
        assert_eq!(app.focus, Focus::List, "el lector no se queda abierto con otro correo");
        app.shutdown();
    }

    #[test]
    fn new_mail_and_marks_from_the_web_arrive_without_downloading_the_rest_again() {
        let server = FakeServer::with(vec![email(5, Folder::Inbox, 10), email(4, Folder::Inbox, 20)]);
        let mut app = synced_app(&server, Plan::default());
        app.list_idx = 1; // el correo 4
        server.edit(|s| {
            s.emails[0].starred = true;
            s.emails[1].unread = true;
            s.emails.push(email(6, Folder::Inbox, 1));
        });
        refresh(&mut app);
        assert_eq!(uids(&app, Folder::Inbox), vec![6, 5, 4]);
        assert!(app.emails[1].starred && app.emails[2].unread);
        assert_eq!(app.current().unwrap().uid, 4, "la selección no se movió de correo");
        assert_eq!(app.total_mails, 3);
        server.edit(|s| assert_eq!(s.downloaded, vec![6]));
        app.shutdown();
    }

    #[test]
    fn a_notice_from_the_server_triggers_the_check_by_itself() {
        let server = FakeServer::with(vec![email(5, Folder::Inbox, 10)]);
        let mut app = synced_app(&server, Plan::default());
        let deadline = Instant::now() + Duration::from_secs(5);
        while server.0.lock().unwrap().news.is_none() {
            assert!(Instant::now() < deadline, "nadie vigila la bandeja");
            std::thread::sleep(Duration::from_millis(5));
        }
        server.edit(|s| {
            s.emails.push(email(6, Folder::Inbox, 1));
            s.news.as_ref().unwrap().send(()).unwrap();
        });
        tick_until(&mut app, |a| a.emails.len() == 2);
        app.shutdown();
    }

    #[test]
    fn the_check_repeats_and_survives_losing_the_connection() {
        let server = FakeServer::with(vec![email(5, Folder::Inbox, 10)]);
        let mut app = synced_app(&server, Plan { refresh: Duration::from_millis(30), ..Plan::default() });
        server.edit(|s| s.down = true);
        tick_until(&mut app, |a| a.sync.trouble.is_some());
        assert_eq!((app.emails.len(), &app.sync.phase), (1, &Phase::Done), "lo cargado sigue ahí");

        server.edit(|s| {
            s.down = false;
            s.emails.clear();
        });
        refresh(&mut app);
        assert!(app.sync.trouble.is_none() && app.emails.is_empty());
        // Y sin pedirlo, la siguiente revisión llega sola.
        server.edit(|s| s.emails.push(email(7, Folder::Inbox, 1)));
        tick_until(&mut app, |a| a.emails.len() == 1);
        app.shutdown();
    }

    #[test]
    fn a_sent_email_is_not_repeated_when_the_server_copy_arrives() {
        let server = FakeServer::with(vec![]);
        let mut app = synced_app(&server, Plan::default());
        press(&mut app, KeyCode::Char('c'));
        "ana@x.com".chars().for_each(|c| press(&mut app, KeyCode::Char(c)));
        app.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        app.pending.as_mut().unwrap().started = Instant::now() - crate::app::UNDO_WINDOW;
        app.tick();
        tick_until(&mut app, |a| a.changes.in_flight() == 0);
        assert_eq!(uids(&app, Folder::Sent), vec![0]);
        refresh(&mut app);
        assert_eq!(uids(&app, Folder::Sent), vec![500], "la copia local pasó a ser la del servidor");
        app.shutdown();
    }

    #[test]
    fn a_picture_taken_before_a_change_does_not_undo_it() {
        let mut app = synced_app(&FakeServer::with(vec![email(5, Folder::Inbox, 1), email(4, Folder::Inbox, 2)]), Plan::default());
        // Se destaca uno y se mueve otro; la foto de la carpeta es de justo antes.
        press(&mut app, KeyCode::Char('s'));
        app.list_idx = 1;
        press(&mut app, KeyCode::Char('e'));
        app.apply_folder(Folder::Inbox, &[5, 4].map(seen), &HashSet::new());
        app.merge(vec![email(4, Folder::Inbox, 2)]);
        assert_eq!(uids(&app, Folder::Inbox), vec![5]);
        assert!(app.emails.iter().find(|e| e.uid == 5).unwrap().starred);
        assert_eq!(app.emails.len(), 2, "el movido sigue en su carpeta nueva");
        app.shutdown();
    }

    #[test]
    fn only_what_the_server_says_is_gone_disappears() {
        let mut app = app_with(vec![email(9, Folder::Inbox, 1), email(5, Folder::Inbox, 2), email(9, Folder::Sent, 3)]);
        app.apply_folder(Folder::Inbox, &[], &HashSet::from([9]));
        assert_eq!(app.emails.iter().map(|e| (e.folder, e.uid)).collect::<Vec<_>>(), vec![(Folder::Inbox, 5), (Folder::Sent, 9)]);
    }

    /// Las marcas de un correo leído y sin destacar, en Principal.
    fn seen(uid: u32) -> MessageState {
        MessageState { uid, unread: false, starred: false, tab: Tab::Primary }
    }

    #[test]
    fn the_inbox_is_split_in_tabs_and_follows_the_server() {
        let mut promo = email(6, Folder::Inbox, 1);
        promo.tab = Tab::Promotions;
        promo.unread = true;
        let server = FakeServer::with(vec![promo, email(5, Folder::Inbox, 2), email(4, Folder::Inbox, 3)]);
        let mut app = synced_app(&server, Plan::default());
        let tab = |app: &App, t| -> Vec<u32> { app.visible_in(SidebarItem::Tab(t)).into_iter().map(|i| app.emails[i].uid).collect() };
        assert_eq!(app.current_view(), SidebarItem::Tab(Tab::Primary), "se abre en Principal");
        assert_eq!((tab(&app, Tab::Primary), tab(&app, Tab::Promotions)), (vec![5, 4], vec![6]));
        assert_eq!(app.total_unread(), 0, "lo de otras pestañas no cuenta como pendiente");

        // Se cambia de pestaña en la web, sin que cambie nada más.
        server.edit(|s| s.emails[1].tab = Tab::Social);
        refresh(&mut app);
        assert_eq!((tab(&app, Tab::Primary), tab(&app, Tab::Social)), (vec![4], vec![5]));
        server.edit(|s| assert!(s.downloaded.is_empty(), "no hace falta descargarlo otra vez"));

        press(&mut app, KeyCode::Char('2'));
        assert_eq!((app.current_view(), app.current().unwrap().uid), (SidebarItem::Tab(Tab::Promotions), 6));
        // La búsqueda lleva a la pestaña donde está el correo.
        press(&mut app, KeyCode::Char('/'));
        "Asunto 5".chars().for_each(|c| press(&mut app, KeyCode::Char(c)));
        press(&mut app, KeyCode::Enter);
        assert_eq!((app.current_view(), app.current().unwrap().uid), (SidebarItem::Tab(Tab::Social), 5));
        app.shutdown();
    }

    #[test]
    fn an_open_search_survives_changes_in_the_list() {
        let mut app = app_with(vec![email(9, Folder::Inbox, 1), email(5, Folder::Inbox, 2)]);
        app.splash = None;
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Down); // el correo 5
        app.apply_folder(Folder::Inbox, &[seen(5)], &HashSet::from([9]));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.current().unwrap().uid, 5);
        // Y si el elegido ya no está, lo dice.
        press(&mut app, KeyCode::Char('/'));
        app.apply_folder(Folder::Inbox, &[], &HashSet::from([5]));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.toast.as_ref().unwrap().message, "That email is no longer there");
    }

    #[test]
    fn relative_times() {
        assert_eq!(ago(None), "just now");
        let at = |s: u64| Instant::now().checked_sub(Duration::from_secs(s));
        assert_eq!(ago(at(30)), "30s ago");
        assert_eq!(ago(at(61)), "1 min ago");
        assert_eq!(ago(at(3 * 60 + 5)), "3 min ago");
        assert_eq!(ago(at(2 * 3600 + 10)), "2 h ago");
    }

    // ── Caché ───────────────────────────────────────────────────────────

    use crate::cache::{self, tests::TempDir};

    /// Abre termail como lo hace `main`: con lo guardado y conectándose por detrás.
    fn open_app(server: &FakeServer, dir: &TempDir) -> App {
        open_with(server, dir, Plan::default())
    }

    fn open_with(server: &FakeServer, dir: &TempDir, plan: Plan) -> App {
        let (cache, saved) = dir.open("yo@ejemplo.com", plan.keep());
        let searcher = cache.searcher();
        let s = server.clone();
        let worker = worker::spawn_with(plan, Some(cache), cache::uids_of(&saved.emails), move || async move {
            if s.0.lock().unwrap().down { Err(BackendError("sin red".into())) } else { Ok(s) }
        });
        let mut app = App::connecting(account(), worker);
        app.restore(saved);
        app.searchable = searcher.as_ref().and_then(cache::Searcher::coverage);
        app.searcher = searcher;
        app
    }

    fn loaded(app: &mut App) {
        tick_until(app, |a| a.sync.phase == Phase::Done);
    }

    /// Un servidor con tres correos en la bandeja, que termail ya abrió una vez.
    fn opened_once(dir: &TempDir) -> FakeServer {
        let server = FakeServer::with(vec![email(1, Folder::Inbox, 30), email(2, Folder::Inbox, 20), email(3, Folder::Inbox, 10)]);
        let mut app = open_app(&server, dir);
        assert!(app.emails.is_empty() && app.splash.is_some() && !app.sync.restored, "la primera vez no hay nada guardado");
        loaded(&mut app);
        app.shutdown();
        server.edit(|s| s.downloaded.clear());
        server
    }

    #[test]
    fn the_second_time_it_opens_with_what_it_had() {
        let dir = TempDir::new();
        let server = opened_once(&dir);
        server.edit(|s| {
            s.emails.retain(|e| e.uid != 2);
            s.emails[0].unread = !s.emails[0].unread;
            s.emails.push(email(4, Folder::Inbox, 1));
        });
        let read_before = server.0.lock().unwrap().emails[0].unread;

        let mut app = open_app(&server, &dir);
        // Antes de hablar con el servidor ya se ve todo, sin pantalla de inicio.
        assert_eq!(uids(&app, Folder::Inbox), vec![3, 2, 1]);
        assert!(app.splash.is_none() && app.sync.is_loading());
        loaded(&mut app);
        assert_eq!(uids(&app, Folder::Inbox), vec![4, 3, 1]);
        assert_eq!(app.emails.iter().find(|e| e.uid == 1).unwrap().unread, read_before);
        assert_eq!(server.0.lock().unwrap().downloaded, vec![4], "solo se descarga lo que falta");
        assert_eq!(app.current().unwrap().uid, 4, "sin haber tocado nada, lo nuevo queda seleccionado");
        app.shutdown();

        let mut saved: Vec<u32> = dir.emails().iter().map(|e| e.uid).collect();
        saved.sort();
        assert_eq!(saved, vec![1, 3, 4]);
    }

    #[test]
    fn new_mail_does_not_steal_the_selection_from_someone_using_it() {
        let dir = TempDir::new();
        let server = opened_once(&dir);
        server.edit(|s| s.emails.push(email(4, Folder::Inbox, 1)));
        let mut app = open_app(&server, &dir);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.current().unwrap().uid, 2);
        loaded(&mut app);
        assert_eq!(app.current().unwrap().uid, 2);
        app.shutdown();
    }

    #[test]
    fn without_a_connection_the_saved_emails_can_be_read() {
        let dir = TempDir::new();
        let server = opened_once(&dir);
        server.edit(|s| s.down = true);
        let mut app = open_app(&server, &dir);
        app.emails[0].partial = Some(300_000);
        tick_until(&mut app, |a| matches!(a.sync.phase, Phase::Failed(_)));
        assert_eq!(uids(&app, Folder::Inbox), vec![3, 2, 1]);
        // El texto que falta no va a llegar: no se queda «descargando» para siempre.
        assert_eq!(app.text_note(app.current().unwrap()), Some(TextNote::Failed));
        app.shutdown();
        assert_eq!(dir.emails().len(), 3, "y siguen guardados");
    }

    #[test]
    fn what_you_do_is_remembered_the_next_time() {
        let dir = TempDir::new();
        let server = opened_once(&dir);
        let mut app = open_app(&server, &dir);
        // Se puede actuar antes de que termine de conectar, y salir enseguida.
        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('d'));
        app.shutdown();

        assert!(server.list(Folder::Inbox).unwrap()[0].starred, "llegó al servidor");
        let saved = dir.emails();
        assert!(saved.iter().any(|e| e.uid == 3 && e.starred));
        assert!(saved.iter().any(|e| e.folder == Folder::Trash && e.uid == 1002) && !saved.iter().any(|e| e.uid == 2), "{saved:?}");
    }

    #[test]
    fn actions_never_reach_another_email_if_the_folder_was_renumbered() {
        let dir = TempDir::new();
        let server = opened_once(&dir);
        // El uid 3 es ahora otro correo distinto.
        server.edit(|s| {
            s.renumbered += 1;
            let mut other = email(3, Folder::Inbox, 5);
            other.subject = "Otro correo".into();
            other.message_id = Some("otro@x.com".into());
            s.emails = vec![other];
        });
        let mut app = open_app(&server, &dir);
        press(&mut app, KeyCode::Char('d'));
        loaded(&mut app);
        tick_until(&mut app, |a| a.changes.in_flight() == 0);
        assert_eq!(server.list(Folder::Inbox).unwrap().len(), 1, "no se borró el que no era");
        assert!(server.list(Folder::Trash).unwrap().is_empty());
        assert_eq!(app.emails.iter().map(|e| e.subject.as_str()).collect::<Vec<_>>(), vec!["Otro correo"]);
        app.shutdown();
        assert_eq!(dir.emails().iter().map(|e| e.subject.clone()).collect::<Vec<_>>(), vec!["Otro correo"]);
    }

    // ── Buscar en todo el correo ────────────────────────────────────────

    /// Listas cortas y tandas pequeñas, sin descansos.
    fn quick() -> Plan {
        Plan { inbox_limit: 8, inbox_chunk: 8, other_limit: 2, search_chunk: 7, search_pause: Duration::ZERO, ..Plan::default() }
    }

    /// 40 correos en la bandeja (el 1 es el más antiguo) y 5 archivados.
    fn big_server() -> FakeServer {
        let mut emails: Vec<Email> = (1..=40).map(|n| email(n, Folder::Inbox, 1000 - i64::from(n))).collect();
        emails.extend((101..=105).map(|n| email(n, Folder::Archive, 5000 - i64::from(n))));
        emails[2].subject = "Contrato del piso".into();
        emails[41].body = vec![Block::Text("la clave del armario es roja".into())];
        FakeServer::with(emails)
    }

    fn all_searchable(app: &mut App, n: u32) {
        tick_until(app, |a| a.searchable == Some((n, n)));
    }

    fn search(app: &mut App, q: &str) -> Vec<u32> {
        app.splash = None;
        press(app, KeyCode::Char('/'));
        q.chars().for_each(|c| press(app, KeyCode::Char(c)));
        let Overlay::Search(s) = &app.overlay else { panic!("no se abrió la búsqueda") };
        s.results.iter().filter_map(|h| app.hit_email(h)).map(|e| e.uid).collect()
    }

    use crate::app::Overlay;

    #[test]
    fn all_the_mail_can_be_searched_and_opened() {
        let dir = TempDir::new();
        let server = big_server();
        let mut app = open_with(&server, &dir, quick());
        all_searchable(&mut app, 45);
        assert!(app.emails.len() < 45, "las listas siguen siendo cortas");
        assert_eq!(app.search_progress(), None);

        // Uno antiguo de la bandeja: se abre, y lo que se hace con él llega al servidor.
        assert_eq!(search(&mut app, "contrato"), vec![3]);
        press(&mut app, KeyCode::Enter);
        assert_eq!((app.focus, app.current().unwrap().uid), (Focus::Reader, 3));
        assert!(!app.current().unwrap().body.is_empty());
        press(&mut app, KeyCode::Char('s'));
        tick_until(&mut app, |a| a.changes.in_flight() == 0);
        assert!(server.list(Folder::Inbox).unwrap().iter().any(|e| e.uid == 3 && e.starred));

        // Y lo que le pase fuera se ve aquí, como con los demás.
        server.edit(|s| s.emails.iter_mut().filter(|e| e.uid == 3).for_each(|e| e.starred = false));
        press(&mut app, KeyCode::Esc);
        refresh(&mut app);
        assert!(!app.emails.iter().find(|e| e.uid == 3).unwrap().starred);

        // Un archivado, por palabras sueltas de su texto.
        assert_eq!(search(&mut app, "roja clave"), vec![102]);
        press(&mut app, KeyCode::Enter);
        assert_eq!((app.current().unwrap().uid, app.current_view()), (102, SidebarItem::Folder(Folder::Archive)));
        app.shutdown();
    }

    #[test]
    fn words_spread_through_a_listed_email_are_found_too() {
        let dir = TempDir::new();
        let server = big_server();
        server.edit(|s| s.emails[39].body = vec![Block::Text("nos vemos el martes en la oficina nueva".into())]);
        let mut app = open_with(&server, &dir, quick());
        all_searchable(&mut app, 45);
        assert!(app.emails.iter().any(|e| e.uid == 40));
        assert_eq!(search(&mut app, "oficina martes"), vec![40]);
        app.shutdown();
    }

    #[test]
    fn the_next_time_it_only_downloads_what_is_missing() {
        let dir = TempDir::new();
        let server = big_server();
        let mut app = open_with(&server, &dir, quick());
        all_searchable(&mut app, 45);
        app.shutdown();
        server.edit(|s| {
            s.downloaded.clear();
            s.emails.retain(|e| e.uid != 3);
            s.emails.push(email(41, Folder::Inbox, 1));
        });
        let mut app = open_with(&server, &dir, quick());
        // Antes de conectar ya se puede buscar en todo.
        assert_eq!(app.searchable, Some((45, 45)));
        assert_eq!(search(&mut app, "roja"), vec![102]);
        press(&mut app, KeyCode::Esc);
        loaded(&mut app);
        tick_until(&mut app, |a| a.searcher.as_ref().unwrap().search("contrato").is_empty());
        app.shutdown();
        assert_eq!(server.0.lock().unwrap().downloaded, vec![41]);
    }

    #[test]
    fn an_interrupted_download_continues_where_it_was() {
        let dir = TempDir::new();
        let server = big_server();
        let mut app = open_with(&server, &dir, Plan { search_pause: Duration::from_millis(40), ..quick() });
        tick_until(&mut app, |a| a.searchable.is_some_and(|(stored, _)| stored > 15 && stored < 45));
        assert!(app.search_progress().is_some_and(|p| p < 100));
        app.shutdown();
        let mut app = open_with(&server, &dir, quick());
        all_searchable(&mut app, 45);
        app.shutdown();
        let mut downloaded = server.0.lock().unwrap().downloaded.clone();
        let count = downloaded.len();
        downloaded.sort();
        downloaded.dedup();
        assert_eq!((downloaded.len(), count), (45, 45), "ninguno se descargó dos veces");
    }

    #[test]
    fn one_unreadable_email_does_not_stop_the_rest() {
        let dir = TempDir::new();
        let server = big_server();
        server.edit(|s| s.poison = vec![20]);
        let mut app = open_with(&server, &dir, Plan { retry: Duration::from_millis(1), ..quick() });
        // Todos menos los de la tanda del 20, y no dice que estén todos.
        tick_until(&mut app, |a| a.searchable.is_some_and(|(stored, total)| total == 45 && stored == 38));
        assert_eq!(search(&mut app, "roja"), vec![102]);
        assert!(app.searchable.unwrap().0 < 45);
        app.shutdown();
    }
}
