//! La relación de la aplicación con el worker: carga en segundo plano y texto
//! completo bajo demanda.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use jiff::ZonedDateTime;

use crate::app::{SPLASH_TIME, ToastKind};
use crate::backend::{self, newsletters_from};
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
            clock_at: now,
        }
    }

    fn connecting() -> Self {
        Self { phase: Phase::Loading, status: "Conectando…".into(), first_chunk: false, synced_at: None, ..Self::demo() }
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
            newsletters: vec![],
            overview: backend::Overview { now: ZonedDateTime::now(), activity: [0; 14], total_mails: 0, newsletters: None },
        });
        app.worker = Some(worker);
        app.sync = Sync::connecting();
        app.newsletters_fixed = false;
        app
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
            p if p < 0.25 => ("Conectando con imap.ejemplo.com…", false),
            p if p < 0.75 => ("Descargando correos nuevos…", false),
            p if p < 0.999 => ("Preparando la búsqueda…", false),
            _ => ("Todo listo", true),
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
                if let Some(n) = o.newsletters {
                    self.newsletters = n;
                    self.newsletters_fixed = true;
                }
            }
            Event::Emails { folder, emails, total, target } => {
                self.merge(emails);
                if folder == Folder::Inbox {
                    self.sync.inbox_loaded = self.emails.iter().filter(|e| e.folder == Folder::Inbox).count() as u32;
                    self.sync.inbox_target = target;
                    self.sync.first_chunk = true;
                    if self.total_mails == 0 {
                        self.total_mails = total;
                    }
                }
                self.refresh_newsletters();
            }
            Event::Done => {
                self.sync.phase = Phase::Done;
                self.sync.status.clear();
                self.sync.synced_at = Some(Instant::now());
            }
            Event::FullText { folder, uid, result } => self.apply_full_text(folder, uid, result),
            Event::Changed { id, result } => self.apply_changed(id, result),
            Event::Failed(message) => {
                self.fail_pending(&message);
                self.toast(format!("Sin conexión: {message}"), ToastKind::Warning);
                self.sync.phase = Phase::Failed(message);
            }
            // El hilo terminó: lo que quedara pendiente ya no lo va a hacer nadie.
            Event::Closed => self.fail_pending("se cerró la conexión con el servidor"),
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
            e.id = self.new_email_id();
            self.emails.push(e);
        }
        self.emails.sort_by_key(|e| std::cmp::Reverse(e.received_at));
        if let Some(id) = selected
            && let Some(pos) = self.visible().iter().position(|&i| self.emails[i].id == id)
        {
            self.list_idx = pos;
        }
    }

    /// Mientras el servidor no dé las newsletters, se agrupan los correos cargados.
    fn refresh_newsletters(&mut self) {
        if self.newsletters_fixed {
            return;
        }
        let mut fresh = newsletters_from(&self.emails);
        for n in &mut fresh {
            if let Some(old) = self.newsletters.iter().find(|o| o.addr == n.addr) {
                n.status = old.status;
                n.marked = old.marked;
            }
        }
        self.newsletters = fresh;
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
                self.toast(format!("No se pudo descargar el texto completo: {message}"), ToastKind::Warning);
            }
        }
    }

    /// Qué avisar debajo del texto de un correo, si no se ve entero.
    pub fn text_note(&self, e: &Email) -> Option<TextNote> {
        let size = e.partial?;
        let key = (e.folder, e.uid);
        Some(if self.fulltext.failed.contains(&key) {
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
        0..=9 => "ahora mismo".to_string(),
        s @ 10..=59 => format!("hace {s} s"),
        s @ 60..=3599 => format!("hace {} min", s / 60),
        s => format!("hace {} h", s / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use crate::backend::{BackendError, Mailbox, Overview};
    use crate::mock::MockBackend;
    use crate::model::Block;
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
        let mut app = mock_app(Plan { inbox_limit: 100, inbox_chunk: 4, other_limit: 30 });
        // Al principio está vacía, conectando y con la pantalla de inicio.
        assert!(app.emails.is_empty() && app.sync.is_loading() && app.splash.is_some());

        tick_until(&mut app, |a| a.sync.phase == Phase::Done);
        assert_eq!(app.emails.len(), 17);
        assert!(app.emails.windows(2).all(|w| w[0].received_at >= w[1].received_at), "los más recientes primero");
        assert!(app.sync.synced_at.is_some() && app.sync.status.is_empty());
        // El mock da sus propias newsletters (con totales inventados): no se recalculan.
        assert!(app.newsletters_fixed && app.newsletters.iter().any(|n| n.count == 412));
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
            attachments: vec![],
            newsletter: false,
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
            newsletters: vec![],
            overview: Overview { now: ZonedDateTime::now(), activity: [0; 14], total_mails: 0, newsletters: None },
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
        assert!(app.toast.as_ref().is_some_and(|t| t.message.contains("texto completo")));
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

    #[test]
    fn relative_times() {
        assert_eq!(ago(None), "ahora mismo");
        let at = |s: u64| Instant::now().checked_sub(Duration::from_secs(s));
        assert_eq!(ago(at(30)), "hace 30 s");
        assert_eq!(ago(at(61)), "hace 1 min");
        assert_eq!(ago(at(3 * 60 + 5)), "hace 3 min");
        assert_eq!(ago(at(2 * 3600 + 10)), "hace 2 h");
    }
}
