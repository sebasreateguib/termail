//! Los cambios del usuario (leído, destacado, mover, enviar, borradores) y su viaje
//! al servidor.
//!
//! Cada cambio se ve al instante y se manda al worker. Si el servidor lo rechaza, o
//! se pierde la conexión antes de que conteste, se deshace y se avisa: la interfaz
//! nunca se queda distinta del servidor sin decirlo.
//!
//! Los correos sin uid (los de prueba, o la copia local de uno recién enviado) no se
//! pueden señalar en el servidor: con ellos los cambios son solo locales.

use std::collections::{HashMap, HashSet};

use crate::app::{App, ComposeState, ToastKind};
use crate::compose::draft_email;
use crate::backend::{Mark, Outgoing};
use crate::model::{Email, Folder};
use crate::smtp::new_message_id;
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

    /// ¿Hay una marca de este correo camino del servidor?
    pub fn is_marking(&self, id: u64) -> bool {
        self.pending.values().any(|u| matches!(u, Undo::Mark { ids, .. } if ids.contains(&id)))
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
    /// `id` es la copia local en Enviados; `draft_copy`, el borrador que se envió
    /// (salió de Borradores y vuelve si el envío falla).
    Send { id: u64, draft: ComposeState, draft_copy: Option<Email> },
    /// `id` es la copia local en Borradores; `previous`, cómo estaba antes (si ya era
    /// un borrador).
    SaveDraft { id: u64, previous: Option<Email>, draft: ComposeState },
    DeleteDraft { email: Email },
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

    /// Quita un correo de la lista (sin tocar el servidor) y lo devuelve.
    pub(crate) fn take_email(&mut self, id: u64) -> Option<Email> {
        let mut taken = None;
        self.keeping_selection(|app| taken = app.index_of(id).map(|i| app.emails.remove(i)));
        taken
    }

    /// Vuelve a poner un correo en la lista, en su sitio por fecha.
    fn put_back(&mut self, email: Email) {
        self.keeping_selection(|app| {
            app.emails.push(email);
            app.emails.sort_by_key(|e| std::cmp::Reverse(e.received_at));
        });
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
    pub(crate) fn keeping_selection(&mut self, f: impl FnOnce(&mut Self)) {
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

    /// Le pone un `Message-ID` nuevo a la copia local `id` y lo devuelve. El correo sale
    /// con el mismo: así se reconoce al verlo en el servidor y no aparece dos veces.
    fn name_copy(&mut self, id: u64) -> String {
        let message_id = new_message_id(&self.account.address);
        if let Some(i) = self.index_of(id) {
            self.emails[i].message_id = Some(message_id.clone());
        }
        message_id
    }

    /// Envía un correo cuya copia local (`id`) ya está en Enviados. Si era un
    /// borrador (`draft_copy`, ya fuera de la lista), el servidor lo borra al enviar.
    pub(crate) fn send_draft(&mut self, id: u64, draft: ComposeState, draft_copy: Option<Email>) {
        let mut message: Outgoing = draft.outgoing();
        message.message_id = Some(self.name_copy(id));
        message.replaces_draft = draft_copy.as_ref().map(|e| e.uid).filter(|&u| u != 0);
        if let Some(uid) = message.replaces_draft {
            self.changes.gone.insert((Folder::Drafts, uid));
        }
        self.toast(if draft.attachments.is_empty() { "Enviando…" } else { "Enviando con los adjuntos…" }, ToastKind::Info);
        self.submit(Change::Send(message), Undo::Send { id, draft, draft_copy });
    }

    /// Guarda en Borradores lo que se estaba escribiendo, aquí y en el servidor. Si
    /// ya era un borrador, lo sustituye.
    pub(crate) fn store_draft(&mut self, mut draft: ComposeState) {
        let previous = draft.draft.and_then(|id| self.index_of(id)).map(|i| self.emails[i].clone());
        let id = previous.as_ref().map_or_else(|| self.new_email_id(), |e| e.id);
        let email = draft_email(id, &draft, self);
        self.keeping_selection(|app| {
            match app.index_of(id) {
                Some(i) => app.emails[i] = email,
                None => app.emails.push(email),
            }
            app.emails.sort_by_key(|e| std::cmp::Reverse(e.received_at));
        });
        draft.draft = Some(id);
        if self.worker.is_none() {
            self.toast("Borrador guardado", ToastKind::Success);
            return;
        }
        let mut message = draft.outgoing();
        message.message_id = Some(self.name_copy(id));
        message.replaces_draft = previous.as_ref().map(|e| e.uid).filter(|&u| u != 0);
        if let Some(uid) = message.replaces_draft {
            self.changes.gone.insert((Folder::Drafts, uid));
        }
        // Hasta que el servidor diga su uid, el borrador no se puede tocar.
        self.changes.moving.insert(id);
        self.toast("Guardando el borrador…", ToastKind::Info);
        self.submit(Change::SaveDraft(message), Undo::SaveDraft { id, previous, draft });
    }

    /// Descarta lo que se estaba escribiendo y, si era un borrador, lo borra.
    pub(crate) fn discard(&mut self, draft: &ComposeState) {
        let Some(email) = draft.draft.and_then(|id| self.take_email(id)) else {
            self.toast("Mensaje descartado", ToastKind::Info);
            return;
        };
        self.toast("Borrador descartado", ToastKind::Info);
        if email.uid != 0 && self.worker.is_some() {
            self.changes.gone.insert((Folder::Drafts, email.uid));
            self.submit(Change::DeleteDraft { uid: email.uid }, Undo::DeleteDraft { email });
        }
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
            Undo::Send { draft, .. } => self.toast(format!("Enviado: {}", draft.subject_or_default()), ToastKind::Success),
            Undo::SaveDraft { id, .. } => {
                self.changes.moving.remove(&id);
                if let Some(i) = self.index_of(id) {
                    let e = &mut self.emails[i];
                    e.uid = new_uids.first().map_or(0, |&(_, new)| new);
                    // Así guarda los borradores `smtp::build`: el texto es la parte 1 y
                    // cada adjunto la siguiente.
                    for (n, a) in e.attachments.iter_mut().enumerate() {
                        a.part = vec![n as u32 + 2];
                    }
                }
                self.toast("Borrador guardado", ToastKind::Success);
            }
            Undo::DeleteDraft { .. } => {}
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
            Undo::SaveDraft { .. } => "guardar el borrador",
            Undo::DeleteDraft { .. } => "descartar el borrador",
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
            Undo::Send { id, draft, draft_copy } => {
                self.take_email(id);
                if let Some(copy) = draft_copy {
                    self.changes.gone.remove(&(Folder::Drafts, copy.uid));
                    self.put_back(copy);
                }
                self.changes.unsent = Some(draft);
            }
            Undo::SaveDraft { id, previous, mut draft } => {
                self.changes.moving.remove(&id);
                self.take_email(id);
                draft.draft = None;
                if let Some(previous) = previous {
                    self.changes.gone.remove(&(Folder::Drafts, previous.uid));
                    draft.draft = Some(previous.id);
                    self.put_back(previous);
                }
                // Lo escrito no se pierde: la ventana se vuelve a abrir.
                draft.dirty = true;
                self.changes.unsent = Some(draft);
            }
            Undo::DeleteDraft { email } => {
                self.changes.gone.remove(&(Folder::Drafts, email.uid));
                self.put_back(email);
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
            in_reply_to: None,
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
        app.worker = Some(worker::spawn(Plan { inbox_limit: 0, inbox_chunk: 1, other_limit: 0, ..Plan::default() }, || async { Ok(MockBackend) }));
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

    // ── Reenviar, adjuntos y borradores ─────────────────────────────────

    use crate::backend::Source;
    use crate::compose::ComposeKind;
    use crate::model::Attachment;

    fn ctrl(app: &mut App, c: char) {
        app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
    }

    fn compose(app: &App) -> &crate::app::ComposeState {
        match &app.overlay {
            Overlay::Compose(s) => s,
            _ => panic!("no está abierta la ventana de redactar"),
        }
    }

    /// Envía lo que está en la ventana de redactar sin esperar el plazo para deshacer.
    fn send_open(app: &mut App) {
        ctrl(app, 's');
        app.pending.as_mut().expect("en cola para enviar").started = Instant::now() - crate::app::UNDO_WINDOW;
        app.tick();
    }

    fn show(app: &mut App, folder: Folder) {
        app.sidebar_idx = app.sidebar.iter().position(|&s| s == SidebarItem::Folder(folder)).unwrap();
        app.list_idx = 0;
        app.focus = Focus::List;
    }

    fn in_folder(app: &App, folder: Folder) -> Vec<&Email> {
        app.emails.iter().filter(|e| e.folder == folder).collect()
    }

    fn with_attachment(mut e: Email) -> Email {
        e.attachments = vec![Attachment { name: "plano.pdf".into(), size: "2 MB".into(), part: vec![2] }];
        e
    }

    fn scratch_file(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("termail-{}-{name}", std::process::id()));
        std::fs::write(&path, b"contenido de prueba").unwrap();
        path
    }

    #[test]
    fn forwarding_takes_the_text_and_the_attachments() {
        let mut app = app_with(vec![with_attachment(email(5, 1))]);
        press(&mut app, KeyCode::Char('f'));
        let s = compose(&app);
        assert_eq!((s.kind, s.subject.as_str(), s.to.as_str()), (ComposeKind::Forward, "Fwd: Asunto 5", ""));
        let quoted = s.quoted.as_deref().unwrap();
        assert!(quoted.starts_with("---------- Mensaje reenviado ----------\nDe: Remitente 5 <r5@x.com>\n"), "{quoted}");
        assert!(quoted.contains("Asunto: Asunto 5") && quoted.ends_with("\n\nhola"), "{quoted}");
        assert_eq!(s.attachments[0].source, Source::Part { folder: Folder::Inbox, uid: 5, part: vec![2] });

        write(&mut app, "ana@x.com");
        send_open(&mut app);
        let sent = in_folder(&app, Folder::Sent);
        assert_eq!(sent[0].attachments.len(), 1, "la copia en Enviados lleva el adjunto");
        assert_eq!(toast(&app), "Enviando con los adjuntos…");
        settled(&mut app);
        assert_eq!(toast(&app), "Enviado: Fwd: Asunto 5");
        app.shutdown();
    }

    #[test]
    fn if_the_original_is_gone_the_forward_fails_and_comes_back() {
        let mut app = app_with(vec![with_attachment(email(MockBackend::MISSING_UID, 1))]);
        press(&mut app, KeyCode::Char('f'));
        write(&mut app, "ana@x.com");
        send_open(&mut app);
        settled(&mut app);
        assert!(in_folder(&app, Folder::Sent).is_empty());
        assert!(toast(&app).starts_with("No se pudo enviar: "), "{}", toast(&app));
        app.tick();
        assert_eq!(compose(&app).attachments.len(), 1, "el reenvío vuelve con su adjunto");
        app.shutdown();
    }

    #[test]
    fn attachments_of_a_message_not_on_the_server_are_left_out() {
        let mut app = app_with(vec![with_attachment(email(0, 1))]);
        press(&mut app, KeyCode::Char('f'));
        assert!(compose(&app).attachments.is_empty());
        assert_eq!(toast(&app), "Un adjunto no se puede reenviar: el correo aún no está en el servidor");
        app.shutdown();
    }

    #[test]
    fn a_file_is_attached_by_its_path_and_sent() {
        let file = scratch_file("adjunto.txt");
        let mut app = app_with(vec![]);
        press(&mut app, KeyCode::Char('c'));
        write(&mut app, "ana@x.com");
        ctrl(&mut app, 'a');
        write(&mut app, &file.display().to_string());
        press(&mut app, KeyCode::Enter);
        let s = compose(&app);
        assert!(s.picking.is_none() && s.dirty);
        assert_eq!(s.attachments[0].source, Source::File(file.canonicalize().unwrap()));
        assert!(toast(&app).starts_with("Adjuntado: "), "{}", toast(&app));

        // Una ruta que no existe se avisa y se puede corregir.
        ctrl(&mut app, 'a');
        write(&mut app, "/no/existe.pdf");
        press(&mut app, KeyCode::Enter);
        assert_eq!(toast(&app), "No existe «/no/existe.pdf»");
        assert!(compose(&app).picking.is_some());
        press(&mut app, KeyCode::Esc);
        assert!(compose(&app).picking.is_none(), "esc solo cancela el adjunto, no cierra la ventana");

        send_open(&mut app);
        settled(&mut app);
        assert_eq!(toast(&app), "Enviado: (sin asunto)");
        std::fs::remove_file(file).unwrap();
        app.shutdown();
    }

    #[test]
    fn a_file_deleted_before_sending_reopens_the_draft() {
        let file = scratch_file("se-borra.txt");
        let mut app = app_with(vec![]);
        press(&mut app, KeyCode::Char('c'));
        write(&mut app, "ana@x.com");
        ctrl(&mut app, 'a');
        write(&mut app, &file.display().to_string());
        press(&mut app, KeyCode::Enter);
        std::fs::remove_file(&file).unwrap();
        send_open(&mut app);
        settled(&mut app);
        assert!(toast(&app).contains("no se pudo leer"), "{}", toast(&app));
        app.tick();
        assert_eq!(compose(&app).attachments.len(), 1);
        app.shutdown();
    }

    #[test]
    fn the_last_attachment_can_be_removed() {
        let mut app = app_with(vec![with_attachment(email(5, 1))]);
        press(&mut app, KeyCode::Char('f'));
        ctrl(&mut app, 'x');
        assert!(compose(&app).attachments.is_empty());
        assert_eq!(toast(&app), "Adjunto quitado: plano.pdf");
        app.shutdown();
    }

    #[test]
    fn esc_saves_a_draft_that_can_be_resumed_and_sent() {
        let mut app = app_with(vec![email(5, 1)]);
        press(&mut app, KeyCode::Char('c'));
        write(&mut app, "ana@x.com");
        press(&mut app, KeyCode::Tab);
        write(&mut app, "Plan");
        press(&mut app, KeyCode::Tab);
        write(&mut app, "Primera idea");
        press(&mut app, KeyCode::Esc);
        assert!(matches!(app.overlay, Overlay::None));
        let draft = in_folder(&app, Folder::Drafts)[0].clone();
        assert_eq!((draft.subject.as_str(), draft.uid), ("Plan", 0), "se ve ya; el uid, cuando conteste el servidor");
        assert!(app.changes.is_moving(draft.id));
        settled(&mut app);
        assert_eq!(toast(&app), "Borrador guardado");
        let first_uid = in_folder(&app, Folder::Drafts)[0].uid;
        assert!(first_uid >= MockBackend::FIRST_DRAFT_UID);

        // Enter en Borradores lo retoma tal como estaba.
        show(&mut app, Folder::Drafts);
        press(&mut app, KeyCode::Enter);
        let s = compose(&app);
        assert_eq!((s.kind, s.to.as_str(), s.subject.as_str(), s.body.as_str()), (ComposeKind::Draft, "ana@x.com", "Plan", "Primera idea"));
        assert_eq!(s.draft, Some(draft.id));

        // Guardarlo otra vez lo sustituye: sigue habiendo uno, con otro uid.
        write(&mut app, ", y otra");
        press(&mut app, KeyCode::Esc);
        settled(&mut app);
        let drafts = in_folder(&app, Folder::Drafts);
        assert_eq!(drafts.len(), 1);
        assert_ne!(drafts[0].uid, first_uid);
        assert!(app.changes.is_gone(Folder::Drafts, first_uid), "el viejo no vuelve aunque lo traiga un trozo tardío");

        // Enviarlo lo saca de Borradores.
        press(&mut app, KeyCode::Enter);
        send_open(&mut app);
        assert!(in_folder(&app, Folder::Drafts).is_empty());
        assert_eq!(in_folder(&app, Folder::Sent)[0].subject, "Plan");
        settled(&mut app);
        assert_eq!(toast(&app), "Enviado: Plan");
        app.shutdown();
    }

    #[test]
    fn closing_without_changes_saves_nothing() {
        let mut app = app_with(vec![]);
        press(&mut app, KeyCode::Char('c'));
        press(&mut app, KeyCode::Esc);
        assert!(in_folder(&app, Folder::Drafts).is_empty());
        assert_eq!(app.changes.in_flight(), 0);

        let mut d = email(7, 1);
        d.folder = Folder::Drafts;
        let mut app = app_with(vec![d]);
        show(&mut app, Folder::Drafts);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.changes.in_flight(), 0, "un borrador abierto y cerrado tal cual no se vuelve a subir");
        app.shutdown();
    }

    #[test]
    fn a_draft_the_server_rejects_is_undone_and_reopened() {
        let mut app = app_with(vec![]);
        press(&mut app, KeyCode::Char('c'));
        write(&mut app, MockBackend::BOUNCES);
        press(&mut app, KeyCode::Esc);
        settled(&mut app);
        assert!(in_folder(&app, Folder::Drafts).is_empty());
        assert!(toast(&app).starts_with("No se pudo guardar el borrador: "), "{}", toast(&app));
        app.tick();
        let s = compose(&app);
        assert_eq!(s.to, MockBackend::BOUNCES);
        assert!(s.dirty, "cerrarla otra vez lo vuelve a intentar");
        app.shutdown();
    }

    #[test]
    fn discarding_a_draft_deletes_it_and_a_failure_brings_it_back() {
        let mut ok = email(7, 1);
        ok.folder = Folder::Drafts;
        let mut missing = email(MockBackend::MISSING_UID, 2);
        missing.folder = Folder::Drafts;
        let mut app = app_with(vec![ok, missing]);
        show(&mut app, Folder::Drafts);

        press(&mut app, KeyCode::Enter);
        ctrl(&mut app, 'd');
        assert_eq!(toast(&app), "Borrador descartado");
        assert_eq!(in_folder(&app, Folder::Drafts).len(), 1);
        settled(&mut app);
        assert_eq!(in_folder(&app, Folder::Drafts)[0].uid, MockBackend::MISSING_UID);

        press(&mut app, KeyCode::Enter);
        ctrl(&mut app, 'd');
        assert!(in_folder(&app, Folder::Drafts).is_empty());
        settled(&mut app);
        assert_eq!(in_folder(&app, Folder::Drafts).len(), 1, "volvió");
        assert!(toast(&app).starts_with("No se pudo descartar el borrador: "), "{}", toast(&app));
        app.shutdown();
    }

    #[test]
    fn a_draft_that_fails_to_send_goes_back_to_drafts() {
        let mut d = email(7, 1);
        d.folder = Folder::Drafts;
        d.to = MockBackend::BOUNCES.into();
        let mut app = app_with(vec![d]);
        show(&mut app, Folder::Drafts);
        press(&mut app, KeyCode::Enter);
        send_open(&mut app);
        assert!(in_folder(&app, Folder::Drafts).is_empty());
        settled(&mut app);
        assert_eq!(in_folder(&app, Folder::Drafts)[0].uid, 7, "el borrador vuelve con su uid");
        assert!(in_folder(&app, Folder::Sent).is_empty());
        app.tick();
        assert!(compose(&app).draft.is_some(), "y la ventana sigue siendo ese borrador");
        app.shutdown();
    }

    #[test]
    fn ctrl_c_keeps_what_you_were_writing() {
        let mut app = app_with(vec![]);
        press(&mut app, KeyCode::Char('c'));
        write(&mut app, "ana@x.com");
        ctrl(&mut app, 'c');
        assert!(app.quit);
        assert_eq!(in_folder(&app, Folder::Drafts).len(), 1);
        assert_eq!(app.changes.in_flight(), 1);
        app.shutdown();
    }

    #[test]
    fn quitting_sends_what_was_waiting_to_be_sent() {
        let mut app = app_with(vec![]);
        press(&mut app, KeyCode::Char('c'));
        write(&mut app, "ana@x.com");
        ctrl(&mut app, 's');
        assert!(app.pending.is_some());
        app.shutdown();
        assert!(app.pending.is_none());
        assert_eq!(in_folder(&app, Folder::Sent).len(), 1);
    }
}
