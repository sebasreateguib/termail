//! El hilo que habla con el servidor.
//!
//! La interfaz nunca espera a la red: le manda [`Request`]s a este hilo y lee sus
//! [`Event`]s cuando le toca dibujar. El hilo tiene su propio runtime de tokio y es
//! dueño de la sesión con el servidor.
//!
//! Primero carga la pestaña principal de la bandeja, para que la interfaz pueda
//! mostrarse enseguida; después el resto, a trozos. Entre un trozo y otro
//! atiende las peticiones que hayan llegado (por ejemplo, el texto completo de un
//! correo que se acaba de abrir, o archivar uno).
//!
//! Con todo cargado, revisa cada poco qué cambió en el servidor (lo que se hizo desde la
//! web o el móvil, los correos nuevos). Si el servidor avisa de algo, no espera.
//!
//! El orden de los eventos es el orden en que pasaron las cosas en el servidor: si al
//! llegar un [`Event::Folder`] la interfaz aún espera la respuesta a un cambio, es que
//! esa foto de la carpeta se hizo antes del cambio.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::backend::{BackendError, MailBackend, Mark, MessageState, Outgoing, Overview, Source, Text, set_tabs};
use crate::cache::Cache;
use crate::model::{Account, Email, Folder};

#[derive(Debug)]
pub enum Request {
    /// El texto completo de un correo.
    FullText { folder: Folder, uid: u32 },
    /// Los bytes de un adjunto. La respuesta llega como [`Event::Attachment`] con el mismo `id`.
    Attachment { id: u64, folder: Folder, uid: u32, part: Vec<u32> },
    /// Un cambio que pidió el usuario. La respuesta llega como [`Event::Changed`] con el mismo `id`.
    Change { id: u64, change: Change },
    /// El usuario abrió este correo desde la búsqueda: hay que seguir sus cambios como los
    /// de los que salen en las listas.
    Track { folder: Folder, uid: u32 },
    /// Mirar ya qué cambió en el servidor. Responde con [`Event::Synced`] o [`Event::SyncFailed`].
    Refresh,
}

impl Request {
    /// ¿Se refiere a algún mensaje de esta carpeta por su uid?
    fn uses(&self, f: Folder) -> bool {
        match self {
            Request::FullText { folder, .. } | Request::Attachment { folder, .. } | Request::Track { folder, .. } => *folder == f,
            Request::Change { change, .. } => match change {
                Change::Mark { folder, .. } | Change::Move { from: folder, .. } => *folder == f,
                Change::Send(m) | Change::SaveDraft(m) => {
                    (f == Folder::Drafts && m.replaces_draft.is_some()) || m.attachments.iter().any(|a| matches!(a.source, Source::Part { folder, .. } if folder == f))
                }
                Change::DeleteDraft { .. } => f == Folder::Drafts,
            },
            Request::Refresh => false,
        }
    }

    /// La respuesta si no se puede atender.
    fn failed(self, why: &str) -> Option<Event> {
        match self {
            Request::FullText { folder, uid } => Some(Event::FullText { folder, uid, result: Err(why.into()) }),
            Request::Attachment { id, .. } => Some(Event::Attachment { id, result: Err(why.into()) }),
            Request::Change { id, .. } => Some(Event::Changed { id, result: Err(why.into()) }),
            Request::Refresh | Request::Track { .. } => None,
        }
    }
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
    /// Correos que la interfaz no tenía. `target` son los que se van a mandar de esta
    /// carpeta entre todos los trozos.
    Emails { folder: Folder, emails: Vec<Email>, target: u32 },
    /// Terminó la carga inicial.
    Done,
    /// Cómo están ahora los correos de una carpeta en el servidor, y cuáles de los que ya
    /// se mandaron no están. Los que falten llegan después, en [`Event::Emails`].
    Folder { folder: Folder, messages: Vec<MessageState>, gone: HashSet<u32> },
    /// Cuántos correos se pueden buscar ya en el equipo, y cuántos hay.
    Searchable { stored: u32, total: u32 },
    /// Se revisaron todas las carpetas.
    Synced,
    /// No se pudo revisar. Se volverá a intentar solo.
    SyncFailed(String),
    FullText { folder: Folder, uid: u32, result: Result<Text, String> },
    Attachment { id: u64, result: Result<Vec<u8>, String> },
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
    /// La descarga del resto del correo, para buscar en él: cuántos por tanda y cuánto se
    /// descansa entre tandas.
    pub search_chunk: u32,
    pub search_pause: Duration,
    /// Cuánto se espera para volver a intentarlo tras el primer fallo.
    pub retry: Duration,
}

impl Default for Plan {
    fn default() -> Self {
        Self { inbox_limit: 200, inbox_chunk: 50, other_limit: 30, refresh: Duration::from_secs(60), search_chunk: 25, search_pause: Duration::from_millis(200), retry: Duration::from_secs(15) }
    }
}

/// Lo que se espera tras un aviso del servidor antes de revisar: suelen venir varios juntos.
const NEWS_DELAY: Duration = Duration::from_millis(500);
/// Cada cuánto se compara todo lo guardado para buscar con lo que hay en el servidor.
const INVENTORY_EVERY: Duration = Duration::from_secs(30 * 60);
/// Una tanda que falla estas veces seguidas se deja para la próxima comparación.
const CHUNK_ATTEMPTS: u32 = 3;

/// Cuánto esperar para revisar otra vez después de `failures` fallos seguidos.
/// `first` es la espera tras el primero; se dobla cada vez, hasta veinte veces esa.
fn retry_delay(first: Duration, failures: u32) -> Duration {
    first * 2u32.pow(failures.saturating_sub(1).min(5)).min(20)
}

impl Plan {
    /// Cuántos correos de cada carpeta o pestaña se guardan de una vez para otra.
    pub fn keep(&self) -> u32 {
        self.inbox_limit / 2
    }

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
///
/// Sin caché: es lo que usan las pruebas y las capturas.
pub fn spawn<B, Fut, F>(plan: Plan, connect: F) -> Worker
where
    B: MailBackend + 'static,
    Fut: Future<Output = crate::backend::Result<B>>,
    F: FnOnce() -> Fut + Send + 'static,
{
    spawn_with(plan, None, HashMap::new(), connect)
}

/// Como [`spawn`], con los correos que ya había en el equipo: `known` son los que la
/// interfaz tiene desde el principio, y `cache` es donde se guardan los cambios.
pub fn spawn_with<B, Fut, F>(plan: Plan, cache: Option<Cache>, known: HashMap<Folder, HashSet<u32>>, connect: F) -> Worker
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
            let validity = cache.as_ref().map(Cache::validities).unwrap_or_default();
            let mut ch = Channel {
                events: event_tx,
                requests: request_rx,
                queue: VecDeque::new(),
                closed: false,
                unchecked: known.keys().copied().chain(validity.keys().copied()).collect(),
                validity,
                listed: HashSet::new(),
                known,
                cache,
                inbox_total: 0,
                refresh: false,
            };
            runtime.block_on(run(plan, connect, &mut ch));
            // Se cierra el archivo antes de decir que se terminó.
            ch.cache = None;
            ch.send(Event::Closed);
        })
        .expect("hilo del worker");
    Worker { requests: request_tx, events: event_rx }
}

struct Channel {
    events: mpsc::Sender<Event>,
    requests: UnboundedReceiver<Request>,
    /// Lo que pidió la interfaz y aún no se puede atender, en orden.
    queue: VecDeque<Request>,
    /// La interfaz ya no va a pedir nada más.
    closed: bool,
    cache: Option<Cache>,
    /// Con qué UIDVALIDITY valen los uid de cada carpeta.
    validity: HashMap<Folder, u32>,
    /// Carpetas cuyos uid vienen de la caché y aún no se sabe si siguen valiendo. Hasta
    /// saberlo no se atiende nada de ellas: podría tocarse otro correo.
    unchecked: HashSet<Folder>,
    /// Las carpetas que salen en las listas.
    listed: HashSet<Folder>,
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
                Ok(request) => self.queue.push_back(request),
                Err(e) => {
                    self.closed |= e == TryRecvError::Disconnected;
                    // En orden: lo que espera por una carpeta hace esperar a lo de detrás.
                    let Some(next) = self.queue.pop_front_if(|r| !self.unchecked.iter().any(|&f| r.uses(f))) else { break };
                    self.serve(backend, next).await;
                }
            }
        }
        // Si la interfaz se fue, antes de irse se hace lo que dejó pedido.
        !(self.closed && self.queue.is_empty())
    }

    /// Compara la numeración de una carpeta con la que se conocía. Si cambió, olvida todo
    /// lo que hubiera de ella y devuelve `true`.
    fn renumbered(&mut self, folder: Folder, validity: u32) -> bool {
        let before = self.validity.insert(folder, validity);
        // Si es la primera vez que se ve la carpeta, no hay nada que olvidar.
        let renumbered = before.is_some_and(|b| b != validity);
        if before != Some(validity)
            && let Some(cache) = &mut self.cache
        {
            cache.set_validity(folder, validity, renumbered);
        }
        if renumbered {
            self.forget(folder);
        }
        self.unchecked.remove(&folder);
        renumbered
    }

    /// Los uid que se tenían de una carpeta ya no valen (o la carpeta ya no existe): la
    /// interfaz los quita y no se hace nada de lo que hubiera pedido sobre ellos.
    fn forget(&mut self, folder: Folder) {
        while let Ok(request) = self.requests.try_recv() {
            self.queue.push_back(request);
        }
        for request in std::mem::take(&mut self.queue) {
            if request.uses(folder) {
                if let Some(answer) = request.failed("the folder changed on the server") {
                    self.send(answer);
                }
            } else {
                self.queue.push_back(request);
            }
        }
        let gone = self.known.remove(&folder).unwrap_or_default();
        self.send(Event::Folder { folder, messages: vec![], gone });
    }

    async fn serve<B: MailBackend>(&mut self, backend: &B, request: Request) {
        match request {
            Request::FullText { folder, uid } => {
                let result = backend.full_text(folder, uid).await.map_err(|e| e.to_string());
                if let (Ok(text), Some(cache)) = (&result, &mut self.cache) {
                    cache.set_text(folder, uid, &text.body, &text.preview);
                }
                self.send(Event::FullText { folder, uid, result });
            }
            Request::Attachment { id, folder, uid, part } => {
                let result = backend.attachment(folder, uid, &part).await.map_err(|e| e.to_string());
                self.send(Event::Attachment { id, result });
            }
            Request::Change { id, change } => {
                let result = match change {
                    Change::Mark { folder, uids, mark, on } => backend.set_mark(folder, &uids, mark, on).await.map(|()| {
                        if let Some(cache) = &mut self.cache {
                            cache.set_mark(folder, &uids, mark, on);
                        }
                        vec![]
                    }),
                    Change::Move { from, uids, to } => {
                        let moved = backend.move_to(from, &uids, to).await;
                        if let Ok(pairs) = &moved
                            && from != to
                        {
                            // La interfaz ya tiene el correo: solo cambió de sitio.
                            self.known.entry(to).or_default().extend(pairs.iter().map(|&(_, new)| new));
                            if let Some(cache) = &mut self.cache {
                                // De una carpeta que no se revisa no se guarda nada: nadie
                                // se enteraría si cambia.
                                let kept = if self.validity.contains_key(&to) { pairs.as_slice() } else { &[] };
                                cache.move_to(from, &uids, to, kept, self.listed.contains(&to));
                            }
                        }
                        moved
                    }
                    Change::Send(message) => backend.send(&message).await.map(|()| vec![]),
                    Change::SaveDraft(message) => backend.save_draft(&message).await.map(|uid| vec![(message.replaces_draft.unwrap_or(0), uid)]),
                    Change::DeleteDraft { uid } => backend.delete_draft(uid).await.map(|()| vec![]),
                };
                self.send(Event::Changed { id, result: result.map_err(|e| e.to_string()) });
            }
            Request::Track { folder, uid } => {
                self.known.entry(folder).or_default().insert(uid);
            }
            Request::Refresh => self.refresh = true,
        }
    }
}

async fn run<B, Fut, F>(plan: Plan, connect: F, ch: &mut Channel)
where
    B: MailBackend,
    Fut: Future<Output = crate::backend::Result<B>>,
    F: FnOnce() -> Fut,
{
    ch.send(Event::Status("Connecting…".into()));
    let backend = match connect().await {
        Ok(b) => b,
        Err(e) => {
            ch.send(Event::Failed(e.to_string()));
            return;
        }
    };

    let loaded = async {
        ch.send(Event::Ready { account: backend.account().await? });
        sync(&plan, &backend, ch, true).await
    };
    match loaded.await {
        Ok(true) => {
            ch.send(Event::Done);
            keep_in_sync(&plan, &backend, ch).await;
        }
        Ok(false) => {} // la interfaz se fue a mitad de la carga
        Err(e) => ch.send(Event::Failed(e.to_string())),
    }
    backend.close().await;
}

/// Con todo cargado: atiende peticiones y mantiene la interfaz al día hasta que se cierre.
async fn keep_in_sync<B: MailBackend>(plan: &Plan, backend: &B, ch: &mut Channel) {
    let (news_tx, mut news) = unbounded_channel();
    backend.watch(news_tx);
    let mut next = tokio::time::Instant::now() + plan.refresh;
    let mut failures = 0;
    let mut filler = Filler::default();
    loop {
        tokio::select! {
            biased;
            request = ch.requests.recv() => match request {
                Some(request) => ch.serve(backend, request).await,
                None => return,
            },
            Some(()) = news.recv() => next = next.min(tokio::time::Instant::now() + NEWS_DELAY),
            () = tokio::time::sleep_until(next) => ch.refresh = true,
            // Lo último: solo cuando no hay nada más que hacer.
            () = tokio::time::sleep_until(filler.next), if ch.cache.is_some() => {
                filler.step(plan, backend, ch).await;
                if !ch.serve_pending(backend).await {
                    return;
                }
            }
        }
        if !ch.refresh {
            continue;
        }
        // Los avisos de antes de empezar quedan cubiertos por esta revisión.
        while news.try_recv().is_ok() {}
        let wait = match sync(plan, backend, ch, false).await {
            Ok(true) => {
                failures = 0;
                ch.send(Event::Synced);
                plan.refresh
            }
            Ok(false) => return,
            Err(e) => {
                failures += 1;
                ch.send(Event::SyncFailed(e.to_string()));
                retry_delay(plan.retry, failures)
            }
        };
        ch.refresh = false;
        next = tokio::time::Instant::now() + wait;
    }
}

/// Mira qué cambió en cada carpeta desde la última vez y descarga, a trozos, solo los
/// correos que faltan. La primera vez (`first`) faltan todos: es la carga inicial.
/// `Ok(false)` si la interfaz se fue antes de terminar.
async fn sync<B: MailBackend>(plan: &Plan, backend: &B, ch: &mut Channel, first: bool) -> Result<bool, BackendError> {
    let folders = backend.folders().await?;
    ch.listed = folders.iter().copied().collect();
    let searchable = backend.searchable();
    let vanished: Vec<Folder> = ch.unchecked.iter().filter(|f| !folders.contains(f) && !searchable.contains(f)).copied().collect();
    for folder in vanished {
        ch.forget(folder);
        ch.unchecked.remove(&folder);
        if let Some(cache) = &mut ch.cache {
            cache.forget_folder(folder);
        }
    }
    for folder in folders {
        let mut known: Vec<u32> = ch.known.get(&folder).into_iter().flatten().copied().collect();
        if first {
            ch.send(Event::Status(format!("{} {}…", if known.is_empty() { "Downloading" } else { "Updating" }, folder.name())));
        }
        let (limit, chunk) = plan.for_folder(folder);
        let mut state = backend.state(folder, limit, &known).await?;
        if ch.renumbered(folder, state.validity) {
            known.clear();
            state = backend.state(folder, limit, &[]).await?;
        }
        let there: HashSet<u32> = state.messages.iter().map(|m| m.uid).collect();
        let gone: HashSet<u32> = known.iter().copied().filter(|u| !there.contains(u)).collect();

        if let Some(cache) = &mut ch.cache {
            cache.remove(folder, gone.iter().copied());
            cache.update(folder, &state.messages);
        }

        let ours = ch.known.entry(folder).or_default();
        ours.retain(|u| there.contains(u));
        // Primero la pestaña principal; dentro de cada una, lo más reciente.
        let mut missing: Vec<MessageState> = state.messages.iter().filter(|m| !ours.contains(&m.uid)).copied().collect();
        missing.sort_by_key(|m| (m.tab, std::cmp::Reverse(m.uid)));
        let target = missing.len() as u32;

        let mut overview_due = folder == Folder::Inbox && (first || target > 0 || state.total != ch.inbox_total);
        ch.send(Event::Folder { folder, messages: state.messages, gone });
        let mut rest = &missing[..];
        loop {
            let (now, later) = rest.split_at(rest.len().min(chunk.max(1) as usize));
            rest = later;
            let uids: Vec<u32> = now.iter().map(|m| m.uid).collect();
            let mut emails = ch.cache.as_mut().map(|c| c.list(folder, &uids)).unwrap_or_default();
            let stored: HashSet<u32> = emails.iter().map(|e| e.uid).collect();
            let absent: Vec<u32> = uids.iter().copied().filter(|u| !stored.contains(u)).collect();
            if !absent.is_empty() {
                let mut new = backend.emails_by_uid(folder, &absent).await?;
                set_tabs(&mut new, now);
                if let Some(cache) = &mut ch.cache {
                    cache.add(&new);
                }
                emails.extend(new);
            }
            ch.known.entry(folder).or_default().extend(uids);
            // La primera vez se manda aunque venga vacío: la interfaz espera ese aviso.
            if first || !now.is_empty() {
                ch.send(Event::Emails { folder, emails, target });
            }
            // Con el primer trozo la interfaz ya puede salir; las cifras llegan después.
            if std::mem::take(&mut overview_due) {
                let overview = backend.overview().await?;
                if let Some(cache) = &mut ch.cache {
                    cache.set_figures(overview.now.date(), &overview.activity, overview.total_mails);
                }
                ch.send(Event::Overview(overview));
                ch.inbox_total = state.total;
            }
            if !ch.serve_pending(backend).await {
                return Ok(false);
            }
            if rest.is_empty() {
                break;
            }
        }
    }
    // Las que solo salen al buscar (los archivados): basta con saber si sus uid valen.
    for folder in std::mem::take(&mut ch.unchecked) {
        let validity = backend.state(folder, 0, &[]).await?.validity;
        ch.renumbered(folder, validity);
    }
    Ok(ch.serve_pending(backend).await)
}

/// Descarga poco a poco el resto del correo, para poder buscar en él sin conexión.
///
/// Cada tanto hace inventario de cada carpeta (qué hay, sin descargarlo), quita lo que ya
/// no está y apunta lo que falta; después lo va descargando en tandas, de lo más reciente
/// a lo más antiguo. Lo guardado queda en el disco: si termail se cierra, la próxima vez
/// el inventario dice por dónde seguir.
struct Filler {
    /// Cuándo toca el siguiente paso.
    next: tokio::time::Instant,
    /// Carpetas sin inventario todavía, en esta vuelta.
    folders: VecDeque<Folder>,
    /// Lo que falta por descargar.
    missing: VecDeque<(Folder, Vec<MessageState>)>,
    total: u32,
    left: u32,
    failures: u32,
    running: bool,
}

impl Default for Filler {
    fn default() -> Self {
        Self { next: tokio::time::Instant::now(), folders: VecDeque::new(), missing: VecDeque::new(), total: 0, left: 0, failures: 0, running: false }
    }
}

impl Filler {
    /// Da un paso corto. Si falla, espera y lo vuelve a intentar.
    async fn step<B: MailBackend>(&mut self, plan: &Plan, backend: &B, ch: &mut Channel) {
        if !std::mem::replace(&mut self.running, true) {
            self.folders = backend.searchable().into();
            (self.total, self.left) = (0, 0);
        }
        let wait = match self.advance(plan, backend, ch).await {
            Ok(true) => {
                self.failures = 0;
                plan.search_pause
            }
            Ok(false) => {
                self.running = false;
                INVENTORY_EVERY
            }
            Err(_) => {
                self.failures += 1;
                // Puede que el problema sea un correo de esta tanda: que no pare al resto.
                if self.folders.is_empty() && self.failures.is_multiple_of(CHUNK_ATTEMPTS) {
                    // Siguen contando como pendientes: no se pueden buscar.
                    let _ = self.take_chunk(plan);
                }
                retry_delay(plan.retry, self.failures)
            }
        };
        self.next = tokio::time::Instant::now() + wait;
    }

    /// `Ok(false)` si ya no queda nada por hacer.
    async fn advance<B: MailBackend>(&mut self, plan: &Plan, backend: &B, ch: &mut Channel) -> Result<bool, BackendError> {
        let failed = |e: rusqlite::Error| BackendError(e.to_string());
        if let Some(&folder) = self.folders.front() {
            let all = backend.inventory(folder).await?;
            ch.renumbered(folder, all.validity);
            let Some(cache) = &mut ch.cache else { return Ok(false) };
            let missing: HashSet<u32> = cache.reconcile(folder, &all.messages).map_err(failed)?.into_iter().collect();
            let mut list: Vec<MessageState> = all.messages.into_iter().filter(|m| missing.contains(&m.uid)).collect();
            list.sort_by_key(|m| m.uid); // se saca del final: lo más reciente primero
            self.total += all.total;
            self.left += list.len() as u32;
            self.missing.push_back((folder, list));
            self.folders.pop_front();
            if self.folders.is_empty() {
                cache.set_search_total(self.total);
                self.report(ch);
            }
            return Ok(true);
        }

        let Some((folder, chunk)) = self.peek_chunk(plan) else {
            self.report(ch);
            return Ok(false);
        };
        let uids: Vec<u32> = chunk.iter().map(|m| m.uid).collect();
        let mut emails = backend.emails_by_uid(folder, &uids).await?;
        set_tabs(&mut emails, &chunk);
        if let Some(cache) = &mut ch.cache {
            cache.add_for_search(&emails).map_err(failed)?;
        }
        self.left = self.left.saturating_sub(self.take_chunk(plan));
        self.report(ch);
        Ok(true)
    }

    fn peek_chunk(&mut self, plan: &Plan) -> Option<(Folder, Vec<MessageState>)> {
        while self.missing.front().is_some_and(|(_, list)| list.is_empty()) {
            self.missing.pop_front();
        }
        let (folder, list) = self.missing.front()?;
        Some((*folder, list[list.len().saturating_sub(plan.search_chunk.max(1) as usize)..].to_vec()))
    }

    /// Quita de lo pendiente la tanda que dio `peek_chunk` y dice cuántos eran.
    fn take_chunk(&mut self, plan: &Plan) -> u32 {
        let Some((_, list)) = self.missing.front_mut() else { return 0 };
        let keep = list.len().saturating_sub(plan.search_chunk.max(1) as usize);
        let taken = (list.len() - keep) as u32;
        list.truncate(keep);
        taken
    }

    fn report(&self, ch: &Channel) {
        ch.send(Event::Searchable { stored: self.total.saturating_sub(self.left), total: self.total });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::MockBackend;
    use crate::model::Tab;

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

        assert!(matches!(&events[0], Event::Status(s) if s == "Connecting…"), "{events:?}");
        assert!(matches!(&events[1], Event::Ready { account } if account.address == "yo@ejemplo.com"), "{:?}", events[1]);
        assert!(matches!(&events[2], Event::Status(s) if s.contains("Inbox")), "{:?}", events[2]);

        let inbox: Vec<usize> = events.iter().filter_map(|e| match e {
            Event::Emails { folder: Folder::Inbox, emails, .. } => Some(emails.len()),
            _ => None,
        }).collect();
        assert_eq!(inbox, vec![4, 4, 3], "los trozos de la bandeja");
        // Lo primero que llega es la pestaña principal, y nada se repite entre trozos.
        let mail: Vec<&Email> = events.iter().filter_map(|e| match e { Event::Emails { folder: Folder::Inbox, emails, .. } => Some(emails), _ => None }).flatten().collect();
        assert!(mail.is_sorted_by_key(|e| e.tab) && mail[0].tab == Tab::Primary && mail[10].tab != Tab::Primary);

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
        assert!(events.iter().any(|e| matches!(e, Event::Emails { folder: Folder::Inbox, target: 5, .. })), "{events:?}");
        w.shutdown(Duration::from_secs(2));
    }

    #[test]
    fn requests_are_answered_after_the_load_and_errors_are_reported() {
        let w = mock_worker(Plan::default());
        collect(&w, |e| matches!(e, Event::Done));
        w.request(Request::FullText { folder: Folder::Inbox, uid: 7 });
        let events = collect(&w, |e| matches!(e, Event::FullText { .. }));
        match events.last() {
            Some(Event::FullText { folder: Folder::Inbox, uid: 7, result: Err(msg) }) => assert!(msg.contains("sample data"), "{msg}"),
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
        assert!(matches!(&results[2], (3, Err(m)) if m.contains("no longer exists")), "{results:?}");
        w.shutdown(Duration::from_secs(2));
    }

    #[test]
    fn retries_wait_longer_each_time_up_to_five_minutes() {
        assert_eq!([1, 2, 3, 5, 40].map(|n| retry_delay(Plan::default().retry, n).as_secs()), [15, 30, 60, 240, 300]);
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
