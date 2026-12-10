//! Los cambios del usuario (leído, destacado, mover, enviar) y su viaje al servidor.
//!
//! Cada cambio se ve al instante y se manda al worker. Si el servidor lo rechaza, o
//! se pierde la conexión antes de que conteste, se deshace y se avisa: la interfaz
//! nunca se queda distinta del servidor sin decirlo.
//!
//! Los correos sin uid (los de prueba, o la copia local de uno recién enviado) no se
//! pueden señalar en el servidor: con ellos los cambios son solo locales.

use std::collections::{HashMap, HashSet};

use crate::app::{App, ComposeState, ToastKind};
use crate::backend::{Mark, Outgoing};
use crate::model::{Email, Folder};
use crate::worker::{Change, Request};

const BUSY: &str = "Un momento: este correo todavía se está moviendo";

#[derive(Default)]
pub struct Changes {
    last_id: u64,
    /// Lo enviado al servidor que aún no tiene respuesta, y cómo deshacerlo.
    pending: HashMap<u64, Undo>,
    /// Correos cuyo movimiento no ha confirmado el servidor. Hasta entonces no se
    /// sabe su uid nuevo, así que no se pueden tocar.
    moving: HashSet<u64>,
    /// De dónde salieron los correos movidos: si un trozo que se estaba cargando los
    /// trae otra vez de su carpeta vieja, no se vuelven a meter.
    gone: HashSet<(Folder, u32)>,
    /// Un correo que no se pudo enviar: se reabre en cuanto no haya otra ventana.
    unsent: Option<ComposeState>,
}

impl Changes {
    pub fn is_moving(&self, id: u64) -> bool {
        self.moving.contains(&id)
    }

    pub fn is_gone(&self, folder: Folder, uid: u32) -> bool {
        self.gone.contains(&(folder, uid))
    }

    /// Cuántos cambios esperan respuesta del servidor.
    pub fn in_flight(&self) -> usize {
        self.pending.len()
    }
}

enum Undo {
    Mark { ids: Vec<u64>, mark: Mark, on: bool },
    Move { to: Folder, emails: Vec<Moved> },
    /// `id` es la copia local en Enviados.
    Send { id: u64, draft: ComposeState },
}

struct Moved {
    id: u64,
    from: Folder,
    uid: u32,
}

fn mark_of(e: &Email, mark: Mark) -> bool {
    match mark {
        Mark::Seen => !e.unread,
        Mark::Flagged => e.starred,
    }
}

fn set_mark_of(e: &mut Email, mark: Mark, on: bool) {
    match mark {
        Mark::Seen => e.unread = !on,
        Mark::Flagged => e.starred = on,
    }
}

impl App {
    fn index_of(&self, id: u64) -> Option<usize> {
        self.emails.iter().position(|e| e.id == id)
    }

    /// `true` (y lo avisa) si el correo `i` se está moviendo y no se puede tocar.
    pub(crate) fn busy(&mut self, i: usize) -> bool {
        let busy = self.changes.is_moving(self.emails[i].id);
        if busy {
            self.toast(BUSY, ToastKind::Warning);
        }
        busy
    }

    /// Lo hace y deja seleccionado el mismo correo, aunque se muevan los de alrededor.
    fn keeping_selection(&mut self, f: impl FnOnce(&mut Self)) {
        let selected = self.current().map(|e| e.id);
        f(self);
        match selected.and_then(|id| self.visible().iter().position(|&i| self.emails[i].id == id)) {
            Some(pos) => self.list_idx = pos,
            None => self.clamp_list(),
        }
    }

    /// Manda un cambio al servidor. Si el hilo ya terminó, se deshace en el acto.
    fn submit(&mut self, change: Change, undo: Undo) {
        let Some(worker) = &self.worker else { return };
        self.changes.last_id += 1;
        let id = self.changes.last_id;
        if worker.request(Request::Change { id, change }) {
            self.changes.pending.insert(id, undo);
        } else {
            self.revert(undo, "no hay conexión con el servidor");
        }
    }

    /// Pone o quita una marca al correo `i`, aquí y en el servidor.
    pub(crate) fn set_mark(&mut self, i: usize, mark: Mark, on: bool) {
        let e = &mut self.emails[i];
        if mark_of(e, mark) == on {
            return;
        }
        set_mark_of(e, mark, on);
        if e.uid != 0 {
            let change = Change::Mark { folder: e.folder, uids: vec![e.uid], mark, on };
            let undo = Undo::Mark { ids: vec![e.id], mark, on };
            self.submit(change, undo);
        }
    }

    /// Mueve correos a otra carpeta, aquí y en el servidor. Devuelve cuántos se
    /// movieron (0 si alguno se estaba moviendo ya: entonces no se mueve ninguno).
    pub(crate) fn move_emails(&mut self, indices: &[usize], to: Folder) -> usize {
        if indices.iter().any(|&i| self.changes.moving.contains(&self.emails[i].id)) {
            self.toast(BUSY, ToastKind::Warning);
            return 0;
        }
        let syncing = self.worker.is_some();
        // El servidor mueve de carpeta en carpeta: una petición por carpeta de origen.
        let mut by_folder: Vec<(Folder, Vec<Moved>)> = Vec::new();
        let mut count = 0;
        for &i in indices {
            let e = &mut self.emails[i];
            if e.folder == to {
                continue;
            }
            count += 1;
            if syncing && e.uid != 0 {
                let moved = Moved { id: e.id, from: e.folder, uid: e.uid };
                self.changes.gone.insert((e.folder, e.uid));
                self.changes.moving.insert(e.id);
                match by_folder.iter_mut().find(|(f, _)| *f == e.folder) {
                    Some((_, list)) => list.push(moved),
                    None => by_folder.push((e.folder, vec![moved])),
                }
                // El uid era de la carpeta vieja; el nuevo lo dirá el servidor.
                e.uid = 0;
            }
            e.folder = to;
        }
        for (from, emails) in by_folder {
            let uids = emails.iter().map(|m| m.uid).collect();
            self.submit(Change::Move { from, uids, to }, Undo::Move { to, emails });
        }
        self.clamp_list();
        count
    }

    /// Envía un correo cuya copia local (`id`) ya está en Enviados.
    pub(crate) fn send_draft(&mut self, id: u64, draft: ComposeState) {
        let message = Outgoing { to: draft.to.clone(), subject: draft.subject.clone(), body: draft.body.clone(), in_reply_to: draft.in_reply_to.clone() };
        self.toast("Enviando…", ToastKind::Info);
        self.submit(Change::Send(message), Undo::Send { id, draft });
    }

    /// La respuesta del servidor a un cambio.
    pub(crate) fn apply_changed(&mut self, id: u64, result: Result<Vec<(u32, u32)>, String>) {
        let Some(undo) = self.changes.pending.remove(&id) else { return };
        match result {
            Ok(new_uids) => self.confirm(undo, new_uids),
            Err(why) => self.revert(undo, &why),
        }
    }

    /// Se perdió la conexión: lo que no tuvo respuesta no se hizo.
    pub(crate) fn fail_pending(&mut self, why: &str) {
        let mut ids: Vec<u64> = self.changes.pending.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            self.apply_changed(id, Err(why.to_string()));
        }
    }

    /// Si un envío falló, reabre el borrador en cuanto no haya otra ventana abierta.
    pub(crate) fn reopen_unsent(&mut self) {
        if matches!(self.overlay, crate::app::Overlay::None)
            && self.splash.is_none()
            && let Some(draft) = self.changes.unsent.take()
        {
            self.overlay = crate::app::Overlay::Compose(draft);
        }
    }

    fn confirm(&mut self, undo: Undo, new_uids: Vec<(u32, u32)>) {
        match undo {
            Undo::Mark { .. } => {}
            Undo::Move { emails, .. } => {
                let new: HashMap<u32, u32> = new_uids.into_iter().collect();
                for m in emails {
                    self.changes.moving.remove(&m.id);
                    if let Some(i) = self.index_of(m.id) {
                        // Sin el uid nuevo, el correo sigue a la vista, pero ya solo cambia aquí.
                        self.emails[i].uid = new.get(&m.uid).copied().unwrap_or(0);
                    }
                }
            }
            Undo::Send { draft, .. } => {
                let subject = if draft.subject.trim().is_empty() { "(sin asunto)" } else { draft.subject.trim() };
                self.toast(format!("Enviado: {subject}"), ToastKind::Success);
            }
        }
    }

    fn revert(&mut self, undo: Undo, why: &str) {
        let what = match &undo {
            Undo::Mark { mark: Mark::Seen, on: true, .. } => "marcar como leído",
            Undo::Mark { mark: Mark::Seen, on: false, .. } => "marcar como no leído",
            Undo::Mark { mark: Mark::Flagged, on: true, .. } => "destacar",
            Undo::Mark { mark: Mark::Flagged, on: false, .. } => "quitar el destacado",
            Undo::Move { to: Folder::Archive, .. } => "archivar",
            Undo::Move { to: Folder::Trash, .. } => "mover a la papelera",
            Undo::Move { .. } => "mover",
            Undo::Send { .. } => "enviar",
        };
        self.toast(format!("No se pudo {what}: {why}"), ToastKind::Warning);
        match undo {
            Undo::Mark { ids, mark, on } => {
                for id in ids {
                    if let Some(i) = self.index_of(id) {
                        set_mark_of(&mut self.emails[i], mark, !on);
                    }
                }
            }
            Undo::Move { emails, .. } => self.keeping_selection(|app| {
                for m in emails {
                    app.changes.moving.remove(&m.id);
                    app.changes.gone.remove(&(m.from, m.uid));
                    if let Some(i) = app.index_of(m.id) {
                        app.emails[i].folder = m.from;
                        app.emails[i].uid = m.uid;
                    }
                }
            }),
            Undo::Send { id, draft } => {
                self.keeping_selection(|app| {
                    if let Some(i) = app.index_of(id) {
                        app.emails.remove(i);
                    }
                });
                self.changes.unsent = Some(draft);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use crate::app::{App, Focus, Overlay, SidebarItem};
    use crate::backend::{Mailbox, Overview};
    use crate::mock::MockBackend;
    use crate::model::{Account, Block, Email, Folder};
    use crate::sync::Phase;
    use crate::worker::{self, Plan};

    fn email(uid: u32, minutes_ago: i64) -> Email {
        Email {
            id: 0,
            folder: Folder::Inbox,
            uid,
            from: format!("Remitente {uid}"),
            addr: format!("r{uid}@x.com"),
            to: "yo@ejemplo.com".into(),
            subject: format!("Asunto {uid}"),
            preview: String::new(),
            received_at: jiff::Timestamp::from_second(1_800_000_000 - minutes_ago * 60).unwrap(),
            unread: true,
            starred: false,
            labels: vec![],
            attachments: vec![],
            newsletter: false,
            body: vec![Block::Text("hola".into())],
            partial: None,
            message_id: Some(format!("{uid}@x.com")),
        }
    }

    /// Una aplicación con estos correos y un worker de prueba que ya terminó de cargar.
    /// Los correos de prueba del mock no tienen uid: los que importan aquí son `emails`.
    fn app_with(emails: Vec<Email>) -> App {
        let mut app = App::new(Mailbox {
            account: Account { address: "yo@ejemplo.com".into() },
            emails,
            newsletters: vec![],
            overview: Overview { now: jiff::ZonedDateTime::now(), activity: [0; 14], total_mails: 0, newsletters: None },
        });
        app.worker = Some(worker::spawn(Plan { inbox_limit: 0, inbox_chunk: 1, other_limit: 0 }, || async { Ok(MockBackend) }));
        app.sync.phase = Phase::Loading;
        app.splash = None;
        tick_until(&mut app, |a| a.sync.phase == Phase::Done);
        app
    }

    fn tick_until(app: &mut App, done: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(app) {
            assert!(Instant::now() < deadline, "la aplicación no llegó al estado esperado");
            app.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn settled(app: &mut App) {
        tick_until(app, |a| a.changes.in_flight() == 0);
    }

    fn press(app: &mut App, code: KeyCode) {
        app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    fn by_uid(app: &App, uid: u32) -> &Email {
        app.emails.iter().find(|e| e.uid == uid).unwrap_or_else(|| panic!("no está el uid {uid}"))
    }

    fn toast(app: &App) -> String {
        app.toast.as_ref().map(|t| t.message.clone()).unwrap_or_default()
    }

    #[test]
    fn marks_change_at_once_and_stay_when_the_server_agrees() {
        let mut app = app_with(vec![email(5, 1), email(6, 2)]);
        press(&mut app, KeyCode::Char('s'));
        assert!(by_uid(&app, 5).starred, "se ve al instante");
        assert_eq!(app.changes.in_flight(), 1);
        settled(&mut app);
        assert!(by_uid(&app, 5).starred);

        // Abrir un correo sin leer lo marca como leído también en el servidor.
        press(&mut app, KeyCode::Enter);
        assert!(!by_uid(&app, 5).unread);
        assert_eq!(app.changes.in_flight(), 1);
        settled(&mut app);
        assert!(!by_uid(&app, 5).unread);
        app.shutdown();
    }

    #[test]
    fn a_mark_the_server_rejects_is_undone_and_explained() {
        let mut app = app_with(vec![email(MockBackend::MISSING_UID, 1)]);
        press(&mut app, KeyCode::Char('u'));
        assert!(!app.emails[0].unread);
        settled(&mut app);
        assert!(app.emails[0].unread, "volvió a no leído");
        assert!(toast(&app).starts_with("No se pudo marcar como leído: "), "{}", toast(&app));
        app.shutdown();
    }

    #[test]
    fn archiving_moves_now_and_picks_up_the_new_uid() {
        let mut app = app_with(vec![email(5, 1), email(6, 2)]);
        press(&mut app, KeyCode::Char('e'));
        let e = app.emails.iter().find(|e| e.subject == "Asunto 5").unwrap();
        assert_eq!((e.folder, e.uid), (Folder::Archive, 0), "movido ya; el uid nuevo, aún no");
        assert_eq!(app.current().unwrap().subject, "Asunto 6", "la lista sigue con el siguiente");
        // Mientras se mueve no se puede tocar.
        let i = app.emails.iter().position(|e| e.subject == "Asunto 5").unwrap();
        assert!(app.busy(i));

        settled(&mut app);
        let e = app.emails.iter().find(|e| e.subject == "Asunto 5").unwrap();
        assert_eq!((e.folder, e.uid), (Folder::Archive, 5 + MockBackend::MOVED_UID_OFFSET));
        assert!(!app.busy(i));

        // Si un trozo tardío trae otra vez el correo de su carpeta vieja, no se duplica.
        app.merge(vec![email(5, 1)]);
        assert_eq!(app.emails.iter().filter(|e| e.subject == "Asunto 5").count(), 1);
        app.shutdown();
    }

    #[test]
    fn a_move_the_server_rejects_puts_the_email_back() {
        let mut app = app_with(vec![email(MockBackend::MISSING_UID, 1), email(6, 2)]);
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(app.current().unwrap().uid, 6);
        settled(&mut app);
        let e = by_uid(&app, MockBackend::MISSING_UID);
        assert_eq!(e.folder, Folder::Inbox);
        assert!(toast(&app).starts_with("No se pudo mover a la papelera: "), "{}", toast(&app));
        // La selección sigue en el mismo correo aunque haya vuelto otro por encima.
        assert_eq!(app.current().unwrap().uid, 6);
        app.shutdown();
    }

    #[test]
    fn moving_to_where_it_already_is_does_nothing() {
        let mut app = app_with(vec![email(5, 1)]);
        app.emails[0].folder = Folder::Trash;
        app.sidebar_idx = app.sidebar.iter().position(|&s| s == SidebarItem::Folder(Folder::Trash)).unwrap();
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(app.changes.in_flight(), 0);
        assert_eq!(toast(&app), "Ya está en Papelera");
        app.shutdown();
    }

    fn write(app: &mut App, text: &str) {
        text.chars().for_each(|c| press(app, KeyCode::Char(c)));
    }

    fn send_now(app: &mut App, to: &str) {
        press(app, KeyCode::Char('c'));
        write(app, to);
        press(app, KeyCode::Tab);
        write(app, "Hola");
        app.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        // Sin esperar los segundos para deshacer.
        app.pending.as_mut().expect("en cola para enviar").started = Instant::now() - crate::app::UNDO_WINDOW;
        app.tick();
    }

    #[test]
    fn sending_shows_the_copy_at_once_and_confirms() {
        let mut app = app_with(vec![email(5, 1)]);
        send_now(&mut app, "ana@x.com");
        assert!(app.emails.iter().any(|e| e.folder == Folder::Sent && e.subject == "Hola"));
        assert_eq!(toast(&app), "Enviando…");
        settled(&mut app);
        assert_eq!(toast(&app), "Enviado: Hola");
        app.shutdown();
    }

    #[test]
    fn a_failed_send_removes_the_copy_and_reopens_the_draft() {
        let mut app = app_with(vec![email(5, 1)]);
        send_now(&mut app, MockBackend::BOUNCES);
        settled(&mut app);
        assert!(!app.emails.iter().any(|e| e.folder == Folder::Sent), "la copia local se quitó");
        assert!(toast(&app).starts_with("No se pudo enviar: "), "{}", toast(&app));
        app.tick();
        match &app.overlay {
            Overlay::Compose(d) => assert_eq!((d.to.as_str(), d.subject.as_str()), (MockBackend::BOUNCES, "Hola")),
            _ => panic!("el borrador no se reabrió"),
        }
        app.shutdown();
    }

    #[test]
    fn an_invalid_address_is_caught_before_sending() {
        let mut app = app_with(vec![]);
        press(&mut app, KeyCode::Char('c'));
        write(&mut app, "ana@x.com, no es correo");
        app.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(app.pending.is_none());
        assert!(matches!(app.overlay, Overlay::Compose(_)));
        assert_eq!(toast(&app), "«no es correo» no es una dirección válida");
        app.shutdown();
    }

    #[test]
    fn a_reply_keeps_the_thread() {
        let mut app = app_with(vec![email(5, 1)]);
        app.focus = Focus::List;
        press(&mut app, KeyCode::Char('r'));
        match &app.overlay {
            Overlay::Compose(d) => assert_eq!(d.in_reply_to.as_deref(), Some("5@x.com")),
            _ => panic!("no se abrió la respuesta"),
        }
        app.shutdown();
    }

    #[test]
    fn if_the_connection_drops_pending_changes_are_undone() {
        let mut app = app_with(vec![email(5, 1)]);
        press(&mut app, KeyCode::Char('s'));
        // El worker no llega a contestar: la conexión se cae antes.
        app.fail_pending("se perdió la conexión");
        assert!(!app.emails[0].starred);
        assert_eq!(toast(&app), "No se pudo destacar: se perdió la conexión");
        assert_eq!(app.changes.in_flight(), 0);
        app.shutdown();
    }

    #[test]
    fn without_a_server_changes_are_only_local() {
        let mut app = App::new(crate::backend::load_blocking(&MockBackend).unwrap());
        app.splash = None;
        let (id, starred) = app.current().map(|e| (e.id, e.starred)).unwrap();
        press(&mut app, KeyCode::Char('s'));
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(app.changes.in_flight(), 0);
        let e = app.emails.iter().find(|e| e.id == id).unwrap();
        assert_eq!((e.folder, e.starred), (Folder::Archive, !starred));
    }
}
