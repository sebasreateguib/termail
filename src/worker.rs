//! El hilo que habla con el servidor.
//!
//! La interfaz nunca espera a la red: le manda [`Request`]s a este hilo y lee sus
//! [`Event`]s cuando le toca dibujar. El hilo tiene su propio runtime de tokio y es
//! dueño de la sesión con el servidor.
//!
//! Primero carga lo más reciente de la bandeja, para que la interfaz pueda
//! mostrarse enseguida; después el resto, poco a poco. Entre un trozo y otro
//! atiende las peticiones que hayan llegado (por ejemplo, el texto completo de un
//! correo que se acaba de abrir, o archivar uno).
//!
//! Con todo cargado, revisa cada poco qué cambió en el servidor (lo que se hizo desde la
//! web o el móvil, los correos nuevos). Si el servidor avisa de algo, no espera.
//!
//! El orden de los eventos es el orden en que pasaron las cosas en el servidor: si al
//! llegar un [`Event::Folder`] la interfaz aún espera la respuesta a un cambio, es que
//! esa foto de la carpeta se hizo antes del cambio.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::backend::{BackendError, FolderState, MailBackend, Mark, Outgoing, Overview, Text};
use crate::model::{Account, Email, Folder};

#[derive(Debug)]
pub enum Request {
    /// El texto completo de un correo.
    FullText { folder: Folder, uid: u32 },
    /// Un cambio que pidió el usuario. La respuesta llega como [`Event::Changed`] con el mismo `id`.
    Change { id: u64, change: Change },
    /// Mirar ya qué cambió en el servidor. Responde con [`Event::Synced`] o [`Event::SyncFailed`].
    Refresh,
}

#[derive(Clone, Debug)]
pub enum Change {
    Mark { folder: Folder, uids: Vec<u32>, mark: Mark, on: bool },
    Move { from: Folder, uids: Vec<u32>, to: Folder },
    Send(Outgoing),
    /// Guarda un borrador. La respuesta trae un par (uid del borrador sustituido o 0,
    /// uid del nuevo o 0 si el servidor no lo dijo).
    SaveDraft(Outgoing),
    DeleteDraft { uid: u32 },
}

#[derive(Debug)]
pub enum Event {
    /// Lo que está haciendo ahora ("Conectando…", "Descargando Enviados…").
    Status(String),
    /// Ya hay sesión.
    Ready { account: Account },
    /// Cifras de la bandeja y del resumen.
    Overview(Overview),
    /// Un trozo de una carpeta. `total` son todos los que tiene; `target` cuántos se van a cargar.
    Emails { folder: Folder, emails: Vec<Email>, total: u32, target: u32 },
    /// Terminó la carga inicial.
    Done,
    /// Cómo está ahora una carpeta en el servidor, con los correos que no se habían mandado.
    Folder { folder: Folder, state: FolderState, fresh: Vec<Email> },
    /// Se revisaron todas las carpetas.
    Synced,
    /// No se pudo revisar. Se volverá a intentar solo.
    SyncFailed(String),
    FullText { folder: Folder, uid: u32, result: Result<Text, String> },
    /// Cómo salió un [`Request::Change`]. Si fue un movimiento, trae los pares
    /// (uid viejo, uid nuevo) que haya dicho el servidor; si no, va vacío.
    Changed { id: u64, result: Result<Vec<(u32, u32)>, String> },
    /// Algo salió mal y no se puede seguir (sin conexión, contraseña rechazada…).
    Failed(String),
    /// El hilo terminó y cerró la sesión.
    Closed,
}

/// Cuánto se carga al arrancar. La bandeja va en trozos para que la interfaz salga
/// pronto con los más recientes.
#[derive(Clone, Copy, Debug)]
pub struct Plan {
    pub inbox_limit: u32,
    pub inbox_chunk: u32,
    pub other_limit: u32,
    /// Cada cuánto se revisa qué cambió en el servidor, si nadie avisa antes.
    pub refresh: Duration,
}

impl Default for Plan {
    fn default() -> Self {
        Self { inbox_limit: 200, inbox_chunk: 50, other_limit: 30, refresh: Duration::from_secs(60) }
    }
}

/// Lo que se espera tras un aviso del servidor antes de revisar: suelen venir varios juntos.
const NEWS_DELAY: Duration = Duration::from_millis(500);

/// Cuánto esperar para revisar otra vez después de `failures` fallos seguidos.
fn retry_delay(failures: u32) -> Duration {
    Duration::from_secs(15 * 2u64.pow(failures.saturating_sub(1).min(5))).min(Duration::from_secs(5 * 60))
}

impl Plan {
    /// (cuántos cargar en total, de cuántos en cuántos)
    fn for_folder(&self, folder: Folder) -> (u32, u32) {
        if folder == Folder::Inbox { (self.inbox_limit, self.inbox_chunk) } else { (self.other_limit, self.other_limit) }
    }
}

pub struct Worker {
    requests: UnboundedSender<Request>,
    events: mpsc::Receiver<Event>,
}

impl Worker {
    /// `false` si el hilo ya terminó (por ejemplo, porque se perdió la conexión) y
    /// nadie va a atender la petición.
    pub fn request(&self, request: Request) -> bool {
        self.requests.send(request).is_ok()
    }

    /// Todo lo que ha llegado desde la última vez, sin esperar.
    pub fn events(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }

    /// Avisa al hilo de que termine y espera (como mucho `wait`) a que cierre la sesión.
    pub fn shutdown(self, wait: Duration) {
        let Worker { requests, events } = self;
        drop(requests);
        let deadline = Instant::now() + wait;
        while let Ok(event) = events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            if matches!(event, Event::Closed) {
                break;
            }
        }
    }
}

/// Arranca el hilo. `connect` se ejecuta dentro de él, así que abrir la sesión
/// (que puede tardar) tampoco bloquea la interfaz.
pub fn spawn<B, Fut, F>(plan: Plan, connect: F) -> Worker
where
    B: MailBackend + 'static,
    Fut: Future<Output = crate::backend::Result<B>>,
    F: FnOnce() -> Fut + Send + 'static,
{
    let (request_tx, request_rx) = unbounded_channel();
    let (event_tx, event_rx) = mpsc::channel();
    thread::Builder::new()
        .name("termail-worker".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime de tokio");
            runtime.block_on(run(plan, connect, request_rx, event_tx));
        })
        .expect("hilo del worker");
    Worker { requests: request_tx, events: event_rx }
}

struct Channel {
    events: mpsc::Sender<Event>,
    requests: UnboundedReceiver<Request>,
    /// Cuántos correos ha sacado el usuario de cada carpeta mientras se cargaba.
    removed: HashMap<Folder, u32>,
    /// Los uid de cada carpeta que ya tiene la interfaz: no hay que descargarlos otra vez.
    known: HashMap<Folder, HashSet<u32>>,
    /// Cuántos correos tenía la bandeja la última vez que se mandaron las cifras.
    inbox_total: u32,
    /// El usuario pidió revisar ya.
    refresh: bool,
}

impl Channel {
    fn send(&self, event: Event) {
        // Si la interfaz ya no escucha, da igual.
        let _ = self.events.send(event);
    }

    /// Atiende lo que haya pedido la interfaz. `false` si la interfaz ya no está.
    async fn serve_pending<B: MailBackend>(&mut self, backend: &B) -> bool {
        loop {
            match self.requests.try_recv() {
                Ok(request) => self.serve(backend, request).await,
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => return false,
            }
        }
    }

    async fn serve<B: MailBackend>(&mut self, backend: &B, request: Request) {
        match request {
            Request::FullText { folder, uid } => {
                let result = backend.full_text(folder, uid).await.map_err(|e| e.to_string());
                self.send(Event::FullText { folder, uid, result });
            }
            Request::Change { id, change } => {
                let result = match change {
                    Change::Mark { folder, uids, mark, on } => backend.set_mark(folder, &uids, mark, on).await.map(|()| vec![]),
                    Change::Move { from, uids, to } => {
                        let moved = backend.move_to(from, &uids, to).await;
                        if let Ok(pairs) = &moved
                            && from != to
                        {
                            *self.removed.entry(from).or_default() += uids.len() as u32;
                            // La interfaz ya tiene el correo: solo cambió de sitio.
                            self.known.entry(to).or_default().extend(pairs.iter().map(|&(_, new)| new));
                        }
                        moved
                    }
                    Change::Send(message) => {
                        let sent = backend.send(&message).await;
                        if sent.is_ok() && message.replaces_draft.is_some() {
                            *self.removed.entry(Folder::Drafts).or_default() += 1;
                        }
                        sent.map(|()| vec![])
                    }
                    Change::SaveDraft(message) => backend.save_draft(&message).await.map(|uid| vec![(message.replaces_draft.unwrap_or(0), uid)]),
                    Change::DeleteDraft { uid } => {
                        let deleted = backend.delete_draft(uid).await;
                        if deleted.is_ok() {
                            *self.removed.entry(Folder::Drafts).or_default() += 1;
                        }
                        deleted.map(|()| vec![])
                    }
                };
                self.send(Event::Changed { id, result: result.map_err(|e| e.to_string()) });
            }
            Request::Refresh => self.refresh = true,
        }
    }
}

async fn run<B, Fut, F>(plan: Plan, connect: F, requests: UnboundedReceiver<Request>, events: mpsc::Sender<Event>)
where
    B: MailBackend,
    Fut: Future<Output = crate::backend::Result<B>>,
    F: FnOnce() -> Fut,
{
    let mut ch = Channel { events, requests, removed: HashMap::new(), known: HashMap::new(), inbox_total: 0, refresh: false };
    ch.send(Event::Status("Conectando…".into()));
    let backend = match connect().await {
        Ok(b) => b,
        Err(e) => {
            ch.send(Event::Failed(e.to_string()));
            ch.send(Event::Closed);
            return;
        }
    };

    match load(&plan, &backend, &mut ch).await {
        Ok(true) => {
            ch.send(Event::Done);
            keep_in_sync(&plan, &backend, &mut ch).await;
        }
        Ok(false) => {} // la interfaz se fue a mitad de la carga
        Err(e) => ch.send(Event::Failed(e.to_string())),
    }
    backend.close().await;
    ch.send(Event::Closed);
}

/// Con todo cargado: atiende peticiones y mantiene la interfaz al día hasta que se cierre.
async fn keep_in_sync<B: MailBackend>(plan: &Plan, backend: &B, ch: &mut Channel) {
    let (news_tx, mut news) = unbounded_channel();
    backend.watch(news_tx);
    let mut next = tokio::time::Instant::now() + plan.refresh;
    let mut failures = 0;
    loop {
        tokio::select! {
            biased;
            request = ch.requests.recv() => match request {
                Some(request) => ch.serve(backend, request).await,
                None => return,
            },
            Some(()) = news.recv() => next = next.min(tokio::time::Instant::now() + NEWS_DELAY),
            () = tokio::time::sleep_until(next) => ch.refresh = true,
        }
        if !ch.refresh {
            continue;
        }
        // Los avisos de antes de empezar quedan cubiertos por esta revisión.
        while news.try_recv().is_ok() {}
        let wait = match sync(plan, backend, ch).await {
            Ok(true) => {
                failures = 0;
                ch.send(Event::Synced);
                plan.refresh
            }
            Ok(false) => return,
            Err(e) => {
                failures += 1;
                ch.send(Event::SyncFailed(e.to_string()));
                retry_delay(failures)
            }
        };
        ch.refresh = false;
        next = tokio::time::Instant::now() + wait;
    }
}

/// Mira qué cambió en cada carpeta desde la última vez y descarga solo los correos
/// que faltan. `Ok(false)` si la interfaz se fue antes de terminar.
async fn sync<B: MailBackend>(plan: &Plan, backend: &B, ch: &mut Channel) -> Result<bool, BackendError> {
    for folder in backend.folders().await? {
        let (limit, _) = plan.for_folder(folder);
        let known = ch.known.get(&folder).cloned().unwrap_or_default();
        let state = backend.state(folder, limit, known.iter().min().copied()).await?;
        let missing: Vec<u32> = state.messages.iter().map(|m| m.uid).filter(|u| !known.contains(u)).collect();
        let fresh = if missing.is_empty() { vec![] } else { backend.emails_by_uid(folder, &missing).await? };

        let changed = folder == Folder::Inbox && (!fresh.is_empty() || state.total != ch.inbox_total);
        let total = state.total;
        ch.known.insert(folder, state.messages.iter().map(|m| m.uid).collect());
        ch.send(Event::Folder { folder, state, fresh });
        if changed {
            ch.send(Event::Overview(backend.overview().await?));
            ch.inbox_total = total;
        }
        if !ch.serve_pending(backend).await {
            return Ok(false);
        }
    }
    Ok(true)
}

/// La carga inicial. `Ok(false)` si la interfaz se fue antes de terminar.
async fn load<B: MailBackend>(plan: &Plan, backend: &B, ch: &mut Channel) -> Result<bool, BackendError> {
    ch.send(Event::Ready { account: backend.account().await? });
    let folders = backend.folders().await?;

    let mut sent_overview = false;
    for folder in folders {
        let (limit, chunk) = plan.for_folder(folder);
        ch.send(Event::Status(format!("Descargando {}…", folder.name())));
        ch.removed.clear();
        let mut skip = 0;
        while skip < limit {
            let page = backend.emails(folder, skip, chunk.min(limit - skip)).await?;
            let got = page.emails.len() as u32;
            ch.known.entry(folder).or_default().extend(page.emails.iter().map(|e| e.uid).filter(|&u| u != 0));
            if folder == Folder::Inbox {
                ch.inbox_total = page.total;
            }
            ch.send(Event::Emails { folder, emails: page.emails, total: page.total, target: limit.min(page.total) });
            skip += got;

            // Con el primer trozo de la bandeja la interfaz ya puede salir; las cifras llegan después.
            if !sent_overview {
                sent_overview = true;
                ch.send(Event::Overview(backend.overview().await?));
            }
            if !ch.serve_pending(backend).await {
                return Ok(false);
            }
            // Lo que el usuario sacó de esta carpeta ya no ocupa sitio en ella: sin esto,
            // el siguiente trozo se saltaría tantos correos como se movieron.
            let removed = ch.removed.remove(&folder).unwrap_or(0);
            skip = skip.saturating_sub(removed);
            if got == 0 || skip >= page.total.saturating_sub(removed) {
                break;
            }
        }
    }
    if !sent_overview {
        ch.send(Event::Overview(backend.overview().await?));
    }
    Ok(ch.serve_pending(backend).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::MockBackend;

    /// Espera eventos hasta que `stop` diga basta (o pasen 10 s).
    fn collect(worker: &Worker, stop: impl Fn(&Event) -> bool) -> Vec<Event> {
        let mut all = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            for e in worker.events() {
                let done = stop(&e);
                all.push(e);
                if done {
                    return all;
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
        panic!("el worker no terminó; eventos: {all:?}");
    }

    fn mock_worker(plan: Plan) -> Worker {
        spawn(plan, || async { Ok(MockBackend) })
    }

    #[test]
    fn loads_the_inbox_in_chunks_then_the_rest() {
        // El mock tiene 11 correos en la bandeja: con trozos de 4 son 3 trozos (4, 4 y 3).
        let w = mock_worker(Plan { inbox_limit: 100, inbox_chunk: 4, ..Plan::default() });
        let events = collect(&w, |e| matches!(e, Event::Done));

        assert!(matches!(&events[0], Event::Status(s) if s == "Conectando…"), "{events:?}");
        assert!(matches!(&events[1], Event::Ready { account } if account.address == "yo@ejemplo.com"), "{:?}", events[1]);
        assert!(matches!(&events[2], Event::Status(s) if s.contains("Bandeja")), "{:?}", events[2]);

        let inbox: Vec<usize> = events.iter().filter_map(|e| match e {
            Event::Emails { folder: Folder::Inbox, emails, .. } => Some(emails.len()),
            _ => None,
        }).collect();
        assert_eq!(inbox, vec![4, 4, 3], "los trozos de la bandeja");

        // Las cifras llegan justo tras el primer trozo, antes de seguir con la bandeja.
        let first_emails = events.iter().position(|e| matches!(e, Event::Emails { .. })).unwrap();
        assert!(matches!(events[first_emails + 1], Event::Overview(_)), "{:?}", events[first_emails + 1]);

        let total: usize = events.iter().filter_map(|e| match e { Event::Emails { emails, .. } => Some(emails.len()), _ => None }).sum();
        assert_eq!(total, 17, "todos los correos del mock");
        assert!(matches!(events.last(), Some(Event::Done)));
        w.shutdown(Duration::from_secs(2));
    }

    #[test]
    fn the_load_limit_is_respected() {
        let w = mock_worker(Plan { inbox_limit: 5, other_limit: 1, ..Plan::default() });
        let events = collect(&w, |e| matches!(e, Event::Done));
        let per_folder = |f: Folder| -> usize {
            events.iter().filter_map(|e| match e { Event::Emails { folder, emails, .. } if *folder == f => Some(emails.len()), _ => None }).sum()
        };
        assert_eq!(per_folder(Folder::Inbox), 5);
        assert_eq!(per_folder(Folder::Screener), 1);
        // `total` sigue diciendo cuántos hay de verdad.
        assert!(events.iter().any(|e| matches!(e, Event::Emails { folder: Folder::Inbox, total: 11, target: 5, .. })), "{events:?}");
        w.shutdown(Duration::from_secs(2));
    }

    #[test]
    fn requests_are_answered_after_the_load_and_errors_are_reported() {
        let w = mock_worker(Plan::default());
        collect(&w, |e| matches!(e, Event::Done));
        w.request(Request::FullText { folder: Folder::Inbox, uid: 7 });
        let events = collect(&w, |e| matches!(e, Event::FullText { .. }));
        match events.last() {
            Some(Event::FullText { folder: Folder::Inbox, uid: 7, result: Err(msg) }) => assert!(msg.contains("datos de prueba"), "{msg}"),
            other => panic!("{other:?}"),
        }
        w.shutdown(Duration::from_secs(2));
    }

    #[test]
    fn changes_are_answered_with_their_id_and_failures_carry_the_reason() {
        let w = mock_worker(Plan::default());
        collect(&w, |e| matches!(e, Event::Done));
        let change = |id, change| assert!(w.request(Request::Change { id, change }));
        change(1, Change::Mark { folder: Folder::Inbox, uids: vec![5], mark: Mark::Seen, on: true });
        change(2, Change::Move { from: Folder::Inbox, uids: vec![5, 6], to: Folder::Archive });
        change(3, Change::Move { from: Folder::Inbox, uids: vec![MockBackend::MISSING_UID], to: Folder::Trash });
        let events = collect(&w, |e| matches!(e, Event::Changed { id: 3, .. }));
        let results: Vec<_> = events.iter().filter_map(|e| match e { Event::Changed { id, result } => Some((*id, result.clone())), _ => None }).collect();
        assert_eq!(results[0], (1, Ok(vec![])));
        assert_eq!(results[1], (2, Ok(vec![(5, 1005), (6, 1006)])));
        assert!(matches!(&results[2], (3, Err(m)) if m.contains("ya no existe")), "{results:?}");
        w.shutdown(Duration::from_secs(2));
    }

    #[test]
    fn retries_wait_longer_each_time_up_to_five_minutes() {
        assert_eq!([1, 2, 3, 5, 40].map(|n| retry_delay(n).as_secs()), [15, 30, 60, 240, 300]);
    }

    #[test]
    fn a_request_to_a_finished_worker_says_so() {
        let w = spawn::<MockBackend, _, _>(Plan::default(), || async { Err(BackendError("sin red".into())) });
        collect(&w, |e| matches!(e, Event::Closed));
        // El hilo terminó: la petición no la va a atender nadie.
        let deadline = Instant::now() + Duration::from_secs(5);
        while w.request(Request::FullText { folder: Folder::Inbox, uid: 1 }) {
            assert!(Instant::now() < deadline, "el worker sigue aceptando peticiones");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_connection_failure_is_reported_not_swallowed() {
        let w = spawn::<MockBackend, _, _>(Plan::default(), || async { Err(BackendError("sin red".into())) });
        let events = collect(&w, |e| matches!(e, Event::Closed));
        assert!(events.iter().any(|e| matches!(e, Event::Failed(m) if m == "sin red")), "{events:?}");
    }

    #[test]
    fn shutdown_waits_for_the_session_to_close_and_never_hangs() {
        let w = mock_worker(Plan::default());
        let started = Instant::now();
        w.shutdown(Duration::from_secs(5));
        assert!(started.elapsed() < Duration::from_secs(4), "shutdown tardó {:?}", started.elapsed());
    }
}
