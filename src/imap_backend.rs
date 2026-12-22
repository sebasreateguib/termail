//! El backend real: el correo de un servidor IMAP (hoy, Gmail).
//!
//! Leer no cambia nada: las carpetas se abren con `EXAMINE` y los mensajes se piden
//! con `BODY.PEEK`, así que cargar no marca nada como leído. Solo cambian algo en el
//! servidor las acciones del usuario (`set_mark`, `move_to`, los borradores), que
//! abren la carpeta con `SELECT`. Enviar va por SMTP ([`crate::smtp`]).
//!
//! Hay dos conexiones: la de trabajo, y otra que solo espera con `IDLE` a que Gmail
//! avise de que algo cambió en la bandeja (`idle_loop`).

use async_imap::imap_proto::rfc4315::UidSetMember;
use async_imap::imap_proto::{BodyContentCommon, BodyContentSinglePart, BodyStructure, ContentEncoding, Response, ResponseCode, SectionPath, Status};
use async_imap::extensions::idle::IdleResponse;
use async_imap::types::{Fetch, Flag, NameAttribute};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use futures::TryStreamExt;
use jiff::{Timestamp, ToSpan, ZonedDateTime};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{Mutex, MutexGuard};
use tokio::time::timeout;

use crate::backend::{BackendError, FolderState, Mark, MailBackend, MessageState, Outgoing, Overview, Result, Source, Text};
use crate::credentials::Credentials;
use crate::imap::{self, ImapSession};
use crate::mime;
use crate::model::{Account, Attachment, Email, Folder, Tab};
use crate::provider::{self, Provider};
use crate::dates;
use crate::smtp::{self, Payload};

/// De la parte de texto de cada mensaje se descargan como mucho estos bytes.
/// Los adjuntos no dependen de esto: se leen de BODYSTRUCTURE.
const TEXT_CAP: u32 = 64 * 1024;
/// Tope del texto cuando se pide entero, para no bajar decenas de MB por un correo enorme.
const FULL_TEXT_CAP: u32 = 4 * 1024 * 1024;
/// Si la sesión lleva este tiempo sin usarse, se comprueba (con `NOOP`) antes de
/// usarla: pudo cortarse la red, o cerrarla Gmail.
const IDLE_CHECK: Duration = Duration::from_secs(30);
const NOOP_TIMEOUT: Duration = Duration::from_secs(10);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(30);
/// Lo que puede tardar cada consulta de la revisión periódica. Sin tope, una conexión
/// que murió sin avisar (al suspender el equipo) la dejaría colgada.
const STATE_TIMEOUT: Duration = Duration::from_secs(60);
const FETCH_TIMEOUT: Duration = Duration::from_secs(120);
/// Un adjunto puede pesar decenas de MB.
const ATTACHMENT_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Cada cuánto se renueva `IDLE` si Gmail no dice nada. El estándar pide menos de 29
/// min; con menos se nota antes que la conexión murió.
const IDLE_RENEW: Duration = Duration::from_secs(5 * 60);
/// Espera antes de volver a conectar la vigilancia de la bandeja. Se dobla con cada
/// fallo seguido, hasta el máximo.
const IDLE_RETRY: Duration = Duration::from_secs(5);
const IDLE_RETRY_MAX: Duration = Duration::from_secs(5 * 60);

fn be(e: impl std::fmt::Display) -> BackendError {
    BackendError(e.to_string())
}

/// Una carpeta del servidor y, si termail la conoce, a cuál de las suyas corresponde.
#[derive(Debug, Clone)]
pub struct Remote {
    pub name: String,
    pub folder: Option<Folder>,
}

/// A qué carpeta de termail corresponde una del servidor.
///
/// Se usan los atributos que marca el servidor (`\Sent`, `\Trash`…), no los
/// nombres: Gmail llama a la misma carpeta «Sent Mail» o «Enviados» según el idioma.
/// `\All` (en Gmail, «Todos»: incluye la bandeja y lo enviado) no se carga:
/// duplicaría correos.
fn classify(name: &str, attrs: &[NameAttribute<'_>]) -> Option<Folder> {
    if attrs.iter().any(|a| matches!(a, NameAttribute::NoSelect)) {
        return None;
    }
    if name.eq_ignore_ascii_case("INBOX") {
        return Some(Folder::Inbox);
    }
    attrs.iter().find_map(|a| match a {
        NameAttribute::Sent => Some(Folder::Sent),
        NameAttribute::Drafts => Some(Folder::Drafts),
        NameAttribute::Trash => Some(Folder::Trash),
        NameAttribute::Junk => Some(Folder::Spam),
        NameAttribute::Archive => Some(Folder::Archive),
        _ => None,
    })
}

/// Los adjuntos de un mensaje, según la estructura MIME que informa el servidor.
fn attachments_of(structure: &BodyStructure<'_>) -> Vec<Attachment> {
    fn walk(s: &BodyStructure<'_>, path: Vec<u32>, out: &mut Vec<Attachment>) {
        match s {
            BodyStructure::Multipart { bodies, .. } => {
                for (i, b) in bodies.iter().enumerate() {
                    let mut p = path.clone();
                    p.push(i as u32 + 1);
                    walk(b, p, out);
                }
            }
            BodyStructure::Basic { common, other, .. } | BodyStructure::Text { common, other, .. } | BodyStructure::Message { common, other, .. } => {
                // Un mensaje de una sola parte es la parte 1.
                out.extend(attachment_of(common, other, if path.is_empty() { vec![1] } else { path }));
            }
        }
    }
    let mut out = Vec::new();
    walk(structure, vec![], &mut out);
    out
}

/// La parte con ese número en la estructura MIME (`[1]` es el propio mensaje si
/// no tiene varias partes).
fn part_at<'a, 'b>(s: &'a BodyStructure<'b>, path: &[u32]) -> Option<&'a BodyStructure<'b>> {
    match (s, path) {
        (_, []) => Some(s),
        (BodyStructure::Multipart { bodies, .. }, [n, rest @ ..]) => part_at(bodies.get((*n as usize).checked_sub(1)?)?, rest),
        (_, [1]) => Some(s),
        _ => None,
    }
}

/// El tipo (`image/png`) y la codificación de transferencia de una parte suelta.
fn part_kind(s: &BodyStructure<'_>) -> Option<(String, &'static str)> {
    match s {
        BodyStructure::Basic { common, other, .. } | BodyStructure::Text { common, other, .. } | BodyStructure::Message { common, other, .. } => {
            Some((format!("{}/{}", common.ty.ty, common.ty.subtype).to_ascii_lowercase(), encoding_name(&other.transfer_encoding)))
        }
        BodyStructure::Multipart { .. } => None,
    }
}

fn attachment_of(common: &BodyContentCommon<'_>, other: &BodyContentSinglePart<'_>, part: Vec<u32>) -> Option<Attachment> {
    let param = body_param;
    let disposition = common.disposition.as_ref();
    let name = disposition.and_then(|d| param(&d.params, "filename")).or_else(|| param(&common.ty.params, "name"));
    let is_attachment = match disposition {
        Some(d) => d.ty.eq_ignore_ascii_case("attachment"),
        // Sin disposición: solo cuenta si trae nombre de archivo.
        None => name.is_some(),
    };
    if !is_attachment {
        return None;
    }
    // `octets` es el tamaño codificado; en base64 el archivo real pesa un 25 % menos.
    let bytes = match other.transfer_encoding {
        ContentEncoding::Base64 => other.octets as usize / 4 * 3,
        _ => other.octets as usize,
    };
    Some(Attachment { name: mime::decode_mime_words(&name.unwrap_or_else(|| "attachment".into())), size: mime::human_size(bytes), part })
}

/// `1,2,3,7,9,10` → `1:3,7,9:10`. Los comandos IMAP largos pueden rechazarse.
fn compress_uids(mut uids: Vec<u32>) -> String {
    uids.sort_unstable();
    uids.dedup();
    let mut parts: Vec<String> = Vec::new();
    let mut iter = uids.into_iter();
    let Some(mut start) = iter.next() else { return String::new() };
    let mut end = start;
    for u in iter {
        if u == end + 1 {
            end = u;
        } else {
            parts.push(range(start, end));
            (start, end) = (u, u);
        }
    }
    parts.push(range(start, end));
    parts.join(",")
}

fn range(a: u32, b: u32) -> String {
    if a == b { a.to_string() } else { format!("{a}:{b}") }
}

/// La fecha como la pide `SEARCH SINCE`: `7-Dec-2026`.
fn search_date(d: jiff::civil::Date) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{}-{}-{}", d.day(), MONTHS[d.month() as usize - 1], d.year())
}

struct Conn {
    session: ImapSession,
    used: Instant,
    /// Se quedó a medias (un error, un tiempo agotado): puede tener respuestas viejas
    /// por leer, así que hay que iniciar otra en vez de seguir con ella.
    broken: bool,
}

pub struct ImapBackend {
    provider: &'static Provider,
    address: String,
    password: String,
    conn: Mutex<Conn>,
    remotes: Vec<Remote>,
    /// La carpeta con todos los correos (`\All`; en Gmail, «Todos»), si la hay. No se
    /// carga, pero en Gmail archivar es moverlo aquí (quitarle la etiqueta de la bandeja).
    all_mail: Option<String>,
}

impl ImapBackend {
    pub async fn connect(creds: &Credentials) -> Result<Self> {
        let provider = provider::detect(&creds.address).ok_or_else(|| BackendError(format!("{}: unsupported provider", creds.address)))?;
        let mut session = imap::login(provider, &creds.address, &creds.password).await.map_err(be)?;
        let (remotes, all_mail) = discover(&mut session).await?;
        Ok(Self {
            provider,
            address: creds.address.clone(),
            password: creds.password.clone(),
            conn: Mutex::new(Conn { session, used: Instant::now(), broken: false }),
            remotes,
            all_mail,
        })
    }

    pub fn remotes(&self) -> &[Remote] {
        &self.remotes
    }

    pub fn all_mail(&self) -> Option<&str> {
        self.all_mail.as_deref()
    }

    /// La sesión, lista para usarse. Si llevaba un rato parada y el servidor la
    /// cerró, se vuelve a iniciar sesión.
    async fn session(&self) -> Result<MutexGuard<'_, Conn>> {
        let mut conn = self.conn.lock().await;
        if !conn.broken && conn.used.elapsed() >= IDLE_CHECK {
            conn.broken = !matches!(timeout(NOOP_TIMEOUT, conn.session.noop()).await, Ok(Ok(())));
        }
        if conn.broken {
            conn.session = login(self.provider, &self.address, &self.password).await?;
            conn.broken = false;
        }
        conn.used = Instant::now();
        Ok(conn)
    }

    /// Hace una consulta con un tiempo máximo. Si falla o se agota el tiempo, la próxima
    /// vez se inicia sesión de nuevo.
    async fn query<T>(&self, limit: Duration, f: impl AsyncFnOnce(&mut ImapSession) -> Result<T>) -> Result<T> {
        let mut conn = self.session().await?;
        conn.broken = true;
        let out = timeout(limit, f(&mut conn.session)).await.map_err(|_| BackendError("the server isn't responding".into()))??;
        conn.broken = false;
        conn.used = Instant::now();
        Ok(out)
    }

    /// Cuántos mensajes hay en una carpeta del servidor.
    pub async fn message_count(&self, remote: &str) -> Result<u32> {
        let mut c = self.session().await?;
        Ok(c.session.status(remote, "(MESSAGES)").await.map_err(be)?.exists)
    }

    /// Los bytes de los adjuntos de un correo: los archivos se leen del disco y las
    /// partes de otros mensajes se descargan.
    ///
    /// Sin sesión (`None`) solo se pueden leer archivos.
    async fn payloads(&self, mut session: Option<&mut ImapSession>, m: &Outgoing) -> Result<Vec<Payload>> {
        let mut out = Vec::new();
        for a in &m.attachments {
            let (content_type, data) = match &a.source {
                Source::File(path) => {
                    let data = tokio::fs::read(path).await.map_err(|e| BackendError(format!("couldn't read “{}”: {e}", path.display())))?;
                    (smtp::content_type_of(&a.name), data)
                }
                Source::Part { folder, uid, part } => {
                    let (Some(session), true) = (session.as_deref_mut(), *uid != 0 && !part.is_empty()) else {
                        return Err(BackendError(format!("“{}” isn't on the server", a.name)));
                    };
                    fetch_part(session, self.location_of(*folder)?, *uid, part).await?
                }
            };
            out.push(Payload { name: a.name.clone(), content_type, data });
        }
        if out.iter().map(|p| p.data.len() as u64).sum::<u64>() > smtp::MAX_ATTACHMENTS {
            return Err(BackendError("the attachments are over 25 MB".into()));
        }
        Ok(out)
    }

    /// La carpeta del servidor que se carga como `folder`.
    fn remote_of(&self, folder: Folder) -> Option<&str> {
        self.remotes.iter().find(|r| r.folder == Some(folder)).map(|r| r.name.as_str())
    }

    /// Dónde están en el servidor los correos que termail tiene en `folder`. Es como
    /// `remote_of`, salvo que sin carpeta de archivo los archivados están en «Todos».
    fn location_of(&self, folder: Folder) -> Result<&str> {
        let found = match folder {
            Folder::Archive => self.remote_of(folder).or(self.all_mail.as_deref()),
            _ => self.remote_of(folder),
        };
        found.ok_or_else(|| BackendError(format!("{} doesn't exist in this account", folder.name())))
    }
}

async fn login(provider: &Provider, address: &str, password: &str) -> Result<ImapSession> {
    timeout(LOGIN_TIMEOUT, imap::login(provider, address, password))
        .await
        .map_err(|_| BackendError("the server isn't responding".into()))?
        .map_err(be)
}

/// Vigila la bandeja mientras alguien escuche en `news`. Si la conexión se cae, la abre
/// otra vez; mientras tanto, la revisión periódica sigue encontrando los cambios.
async fn idle_loop(provider: &'static Provider, address: String, password: String, news: UnboundedSender<()>) {
    let mut wait = IDLE_RETRY;
    while !news.is_closed() {
        let started = Instant::now();
        // Solo vuelve si algo falló.
        let _ = idle(provider, &address, &password, &news).await;
        if started.elapsed() > IDLE_RENEW {
            wait = IDLE_RETRY;
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(IDLE_RETRY_MAX);
    }
}

async fn idle(provider: &Provider, address: &str, password: &str, news: &UnboundedSender<()>) -> Result<()> {
    let mut session = login(provider, address, password).await?;
    timeout(STATE_TIMEOUT, session.examine("INBOX")).await.map_err(be)?.map_err(be)?;
    // Lo que cambió antes de empezar a vigilar no lo va a decir nadie.
    let _ = news.send(());
    loop {
        // Lo que Gmail haya dicho entre un `IDLE` y el siguiente también cuenta.
        while session.unsolicited_responses.try_recv().is_ok() {
            let _ = news.send(());
        }
        let mut handle = session.idle();
        timeout(STATE_TIMEOUT, handle.init()).await.map_err(be)?.map_err(be)?;
        let answer = {
            // `_stop` tiene que seguir vivo: al soltarlo, la espera se cancela.
            let (answer, _stop) = handle.wait_with_timeout(IDLE_RENEW);
            answer.await.map_err(be)?
        };
        if matches!(answer, IdleResponse::NewData(_)) {
            let _ = news.send(());
        }
        session = timeout(STATE_TIMEOUT, handle.done()).await.map_err(be)?.map_err(be)?;
    }
}

/// Las carpetas del servidor y, si la hay, la que tiene todos los correos (`\All`).
async fn discover(session: &mut ImapSession) -> Result<(Vec<Remote>, Option<String>)> {
    let names: Vec<_> = session.list(Some(""), Some("*")).await.map_err(be)?.try_collect().await.map_err(be)?;
    let all_mail = names.iter().find(|n| n.attributes().iter().any(|a| matches!(a, NameAttribute::All))).map(|n| n.name().to_string());
    let mut remotes: Vec<Remote> = names
        .iter()
        .map(|n| Remote { name: n.name().to_string(), folder: classify(n.name(), n.attributes()) })
        .collect();
    // Si dos carpetas del servidor caen en la misma de termail, se queda la primera.
    let mut seen = Vec::new();
    for r in &mut remotes {
        match r.folder {
            Some(f) if seen.contains(&f) => r.folder = None,
            Some(f) => seen.push(f),
            None => {}
        }
    }
    Ok((remotes, all_mail))
}

/// Qué hacer para mover correos de una carpeta del servidor a otra.
#[derive(Debug, PartialEq)]
enum MovePlan {
    /// `UID MOVE` normal.
    Move,
    /// Ya están ahí: nada que hacer.
    Nothing,
    /// No se puede hacer sin riesgo.
    Refuse(&'static str),
}

/// En Gmail, sacar un mensaje de «Todos» lo borra de verdad (o lo manda a la
/// papelera, según la configuración de la cuenta). Desde «Todos» solo se permite
/// moverlo a la papelera o a spam, que es justo lo que se quiere en esos casos.
fn move_plan(from: &str, to: &str, to_folder: Folder, all_mail: Option<&str>) -> MovePlan {
    if from == to {
        MovePlan::Nothing
    } else if Some(from) == all_mail && !matches!(to_folder, Folder::Trash | Folder::Spam) {
        MovePlan::Refuse("an archived email can only be moved to trash or spam")
    } else {
        MovePlan::Move
    }
}

/// Las parejas (uid viejo, uid nuevo) de una respuesta `COPYUID` (RFC 4315): los dos
/// conjuntos van en el mismo orden.
fn copyuid_pairs(src: &[UidSetMember], dst: &[UidSetMember]) -> Vec<(u32, u32)> {
    fn expand(set: &[UidSetMember]) -> impl Iterator<Item = u32> + '_ {
        set.iter().flat_map(|m| match m {
            UidSetMember::UidRange(r) => r.clone(),
            UidSetMember::Uid(u) => *u..=*u,
        })
    }
    expand(src).zip(expand(dst)).collect()
}

/// Un nombre de carpeta entre comillas, como lo espera un comando IMAP.
fn quoted(name: &str) -> Result<String> {
    if name.contains(['\r', '\n']) {
        return Err(BackendError(format!("invalid folder name: {name:?}")));
    }
    Ok(format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\"")))
}

/// `UID MOVE`, quedándose con los uid nuevos.
///
/// `Session::uid_mv` no sirve: el servidor dice los uid nuevos con `COPYUID`
/// (RFC 4315), y Gmail lo pone en la respuesta final del comando
/// (`A1 OK [COPYUID 2 22125 122] (Success)`), que `uid_mv` descarta. Otros
/// servidores lo mandan antes, en una línea suelta (`* OK [COPYUID …]`): se
/// aceptan las dos.
async fn uid_move(session: &mut ImapSession, uids: &str, target: &str) -> Result<Vec<(u32, u32)>> {
    let tag = session.run_command(format!("UID MOVE {uids} {}", quoted(target)?)).await.map_err(be)?;
    let mut pairs = Vec::new();
    loop {
        let response = session.read_response().await.map_err(be)?.ok_or_else(|| BackendError("the connection was lost".into()))?;
        let (status, outcome, done) = match response.parsed() {
            Response::Done { tag: t, status, outcome } if *t == tag => (status, outcome, true),
            Response::Data { status, outcome } => (status, outcome, false),
            // EXPUNGE, EXISTS…: nada que hacer con ellos.
            _ => continue,
        };
        if *status == Status::Ok
            && let Some(ResponseCode::CopyUid(_, src, dst)) = &outcome.code
        {
            pairs.extend(copyuid_pairs(src, dst));
        }
        if done {
            return match status {
                Status::Ok => Ok(pairs),
                _ => Err(BackendError(format!("the server didn't move the email: {}", outcome.information.as_deref().unwrap_or("no reason given")))),
            };
        }
    }
}

/// Descarga una parte de un mensaje (un adjunto) ya decodificada, con su tipo.
async fn fetch_part(session: &mut ImapSession, remote: &str, uid: u32, part: &[u32]) -> Result<(String, Vec<u8>)> {
    let gone = || BackendError("an attachment is no longer on the server (was the original message deleted?)".into());
    session.examine(remote).await.map_err(be)?;
    let structure: Vec<_> = session.uid_fetch(uid.to_string(), "(UID BODYSTRUCTURE)").await.map_err(be)?.try_collect().await.map_err(be)?;
    let (content_type, encoding) = structure.first().and_then(|f| f.bodystructure()).and_then(|s| part_at(s, part)).and_then(part_kind).ok_or_else(gone)?;
    let section = part.iter().map(u32::to_string).collect::<Vec<_>>().join(".");
    let fetched: Vec<_> = session.uid_fetch(uid.to_string(), format!("(UID BODY.PEEK[{section}])")).await.map_err(be)?.try_collect().await.map_err(be)?;
    let wanted = SectionPath::Part(part.to_vec(), None);
    let bytes = fetched.iter().find_map(|f| f.section(&wanted)).ok_or_else(gone)?;
    let data = mime::decode_part(bytes, encoding).ok_or_else(|| BackendError("an attachment from the server couldn't be decoded".into()))?;
    Ok((content_type, data))
}

/// Borra para siempre un mensaje de una carpeta.
async fn expunge(session: &mut ImapSession, remote: &str, uid: u32) -> Result<()> {
    session.select(remote).await.map_err(be)?;
    let _: Vec<_> = session.uid_store(uid.to_string(), "+FLAGS.SILENT (\\Deleted)").await.map_err(be)?.try_collect().await.map_err(be)?;
    let _: Vec<_> = session.uid_expunge(uid.to_string()).await.map_err(be)?.try_collect().await.map_err(be)?;
    Ok(())
}

/// Una parte de texto de un mensaje y cómo leerla.
#[derive(Debug, PartialEq)]
struct TextPart {
    /// Su número en la estructura MIME: `[1]`, `[1, 2]`… (`BODY[1.2]`).
    path: Vec<u32>,
    html: bool,
    charset: Option<String>,
    encoding: &'static str,
    /// Tamaño codificado de la parte.
    octets: u32,
}

fn body_param(params: &Option<Vec<(std::borrow::Cow<'_, str>, std::borrow::Cow<'_, str>)>>, key: &str) -> Option<String> {
    params.as_ref().and_then(|p| p.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v.to_string()))
}

fn encoding_name(e: &ContentEncoding<'_>) -> &'static str {
    match e {
        ContentEncoding::Base64 => "base64",
        ContentEncoding::QuotedPrintable => "quoted-printable",
        ContentEncoding::EightBit => "8bit",
        ContentEncoding::Binary => "binary",
        ContentEncoding::SevenBit | ContentEncoding::Other(_) => "7bit",
    }
}

fn collect_text_parts(s: &BodyStructure<'_>, path: Vec<u32>, out: &mut Vec<TextPart>) {
    match s {
        BodyStructure::Multipart { bodies, .. } => {
            for (i, b) in bodies.iter().enumerate() {
                let mut p = path.clone();
                p.push(i as u32 + 1);
                collect_text_parts(b, p, out);
            }
        }
        BodyStructure::Text { common, other, .. } => {
            let attached = common.disposition.as_ref().is_some_and(|d| d.ty.eq_ignore_ascii_case("attachment"));
            let sub = common.ty.subtype.to_ascii_lowercase();
            if !attached && (sub == "plain" || sub == "html") {
                out.push(TextPart {
                    // Un mensaje de una sola parte es la parte 1.
                    path: if path.is_empty() { vec![1] } else { path },
                    html: sub == "html",
                    charset: body_param(&common.ty.params, "charset"),
                    encoding: encoding_name(&other.transfer_encoding),
                    octets: other.octets,
                });
            }
        }
        // Imágenes, PDF… no son texto; un mensaje adjunto tampoco se lee aquí.
        BodyStructure::Basic { .. } | BodyStructure::Message { .. } => {}
    }
}

/// La parte de texto que se muestra: el texto plano si lo hay, y si no el HTML.
fn pick_text_part(structure: &BodyStructure<'_>) -> Option<TextPart> {
    let mut parts = Vec::new();
    collect_text_parts(structure, vec![], &mut parts);
    let i = parts.iter().position(|p| !p.html).or(if parts.is_empty() { None } else { Some(0) })?;
    Some(parts.swap_remove(i))
}

/// Lo que se sabe de un mensaje tras la primera fase (sin su texto).
struct Item {
    uid: u32,
    head: mime::Headers,
    received_at: Timestamp,
    unread: bool,
    starred: bool,
    attachments: Vec<Attachment>,
    part: Option<TextPart>,
}

/// Las pestañas de la bandeja y cómo las llama la búsqueda de Gmail. Un correo puede
/// salir en varias (casi todo lo de Principal es también «updates»): vale la primera.
const TAB_SEARCH: [(Tab, &str); 4] = [(Tab::Primary, "primary"), (Tab::Promotions, "promotions"), (Tab::Social, "social"), (Tab::Updates, "updates")];
/// En la bandeja se miran siempre estos últimos, tengan pestaña o no: Gmail tarda un poco
/// en clasificar lo que acaba de llegar.
const JUST_ARRIVED: u32 = 50;
/// Cuántos uid se piden de una vez, para que el comando no sea demasiado largo.
const UIDS_PER_COMMAND: usize = 200;

/// La pestaña de cada correo de la carpeta abierta. Los que no salen no tienen ninguna
/// (o son de «Foros»): la web los enseña en Principal.
async fn search_tabs(session: &mut ImapSession) -> Result<HashMap<u32, Tab>> {
    let mut tabs = HashMap::new();
    for (tab, name) in TAB_SEARCH {
        for uid in session.uid_search(format!("X-GM-RAW \"category:{name}\"")).await.map_err(be)? {
            tabs.entry(uid).or_insert(tab);
        }
    }
    Ok(tabs)
}

/// Los más recientes de cada pestaña: la mitad de `limit` de Principal, y un cuarto de
/// cada una de las demás.
fn newest_per_tab(tabs: &HashMap<u32, Tab>, limit: u32) -> Vec<u32> {
    let mut out = Vec::new();
    for tab in Tab::ALL {
        let mut uids: Vec<u32> = tabs.iter().filter(|&(_, &t)| t == tab).map(|(&u, _)| u).collect();
        uids.sort_unstable_by_key(|&u| std::cmp::Reverse(u));
        out.extend(uids.into_iter().take(limit as usize / if tab == Tab::Primary { 2 } else { 4 }));
    }
    out
}

/// Qué mensajes hay en una carpeta y sus marcas (ver [`MailBackend::state`]).
async fn fetch_state(session: &mut ImapSession, remote: &str, folder: Folder, limit: u32, known: &[u32]) -> Result<FolderState> {
    const QUERY: &str = "(UID FLAGS)";
    type Marks = HashMap<u32, (bool, bool)>;
    let read = |fetched: &[Fetch], into: &mut Marks| into.extend(fetched.iter().filter_map(|f| Some((f.uid?, marks(f)))));

    let opened = session.examine(remote).await.map_err(be)?;
    let (total, validity) = (opened.exists, opened.uid_validity.unwrap_or(0));
    if total == 0 {
        return Ok(FolderState { messages: vec![], total, validity });
    }
    let tabs = if folder == Folder::Inbox && limit > 0 { Some(search_tabs(session).await?) } else { None };

    // Los últimos, por posición: el número de secuencia más alto es el más reciente.
    let mut found = Marks::new();
    let last = if tabs.is_some() { limit.min(JUST_ARRIVED) } else { limit };
    if last > 0 {
        let first = total.saturating_sub(last - 1).max(1);
        let fetched: Vec<_> = session.fetch(format!("{first}:{total}"), QUERY).await.map_err(be)?.try_collect().await.map_err(be)?;
        read(&fetched, &mut found);
        if found.is_empty() {
            // Creérselo borraría la carpeta entera de la pantalla.
            return Err(BackendError("the server didn't return the messages in the folder".into()));
        }
    }

    let mut wanted: HashSet<u32> = known.iter().copied().collect();
    match &tabs {
        Some(tabs) => {
            wanted.extend(newest_per_tab(tabs, limit));
            wanted.extend(found.keys().filter(|u| !tabs.contains_key(u)));
        }
        None => wanted.extend(found.keys()),
    }
    let pending: Vec<u32> = wanted.iter().filter(|u| !found.contains_key(u)).copied().collect();
    for uids in pending.chunks(UIDS_PER_COMMAND) {
        let fetched: Vec<_> = session.uid_fetch(compress_uids(uids.to_vec()), QUERY).await.map_err(be)?.try_collect().await.map_err(be)?;
        read(&fetched, &mut found);
    }

    let messages = found
        .into_iter()
        .filter(|(uid, _)| wanted.contains(uid))
        .map(|(uid, (unread, starred))| MessageState { uid, unread, starred, tab: tabs.as_ref().and_then(|t| t.get(&uid)).copied().unwrap_or_default() })
        .collect();
    Ok(FolderState { messages, total, validity })
}

/// Todos los mensajes de una carpeta con sus marcas. Son unas pocas búsquedas que solo
/// devuelven números: mucho menos que pedir las marcas de cada uno.
///
/// `inside_all`: la carpeta es «Todos», y solo interesan los archivados.
async fn fetch_inventory(session: &mut ImapSession, remote: &str, folder: Folder, inside_all: bool) -> Result<FolderState> {
    let opened = session.examine(remote).await.map_err(be)?;
    let (total, validity) = (opened.exists, opened.uid_validity.unwrap_or(0));
    if total == 0 {
        return Ok(FolderState { messages: vec![], total, validity });
    }
    let which = if inside_all { "X-GM-RAW \"-in:inbox -in:sent -in:drafts\"" } else { "ALL" };
    let all = session.uid_search(which).await.map_err(be)?;
    // Faltan demasiados: la respuesta no es de fiar, y creérsela borraría lo guardado.
    if !inside_all && (all.len() as u32).saturating_add(JUST_ARRIVED) < total {
        return Err(BackendError("the server didn't return the messages in the folder".into()));
    }
    let unread = session.uid_search("UNSEEN").await.map_err(be)?;
    let starred = session.uid_search("FLAGGED").await.map_err(be)?;
    let tabs = if folder == Folder::Inbox { search_tabs(session).await? } else { HashMap::new() };
    let messages: Vec<MessageState> = all
        .into_iter()
        .map(|uid| MessageState { uid, unread: unread.contains(&uid), starred: starred.contains(&uid), tab: tabs.get(&uid).copied().unwrap_or_default() })
        .collect();
    Ok(FolderState { total: messages.len() as u32, messages, validity })
}

/// (sin leer, destacado)
fn marks(f: &Fetch) -> (bool, bool) {
    let flags: Vec<_> = f.flags().collect();
    (!flags.contains(&Flag::Seen), flags.contains(&Flag::Flagged))
}

/// Un correo se descarga en dos fases:
///
/// 1. Cabeceras, marcas, fecha y estructura MIME ([`HEAD_QUERY`], barato).
/// 2. Solo su parte de texto (`BODY[1]`, `BODY[1.1]`…), agrupando los mensajes que
///    tienen la misma ruta para no hacer una petición por mensaje ([`with_texts`]).
///
/// Pedir el mensaje entero (`BODY[]`) es mucho más lento: Gmail tiene que
/// ensamblarlo, adjuntos incluidos, aunque solo se descarguen los primeros bytes.
const HEAD_QUERY: &str = "(UID FLAGS INTERNALDATE BODYSTRUCTURE BODY.PEEK[HEADER])";

/// La segunda fase: descarga el texto de los mensajes pedidos con [`HEAD_QUERY`] en la
/// carpeta abierta y los convierte en correos.
async fn with_texts(session: &mut ImapSession, fetched: &[Fetch], folder: Folder, account: &str) -> Result<Vec<Email>> {
    let items: Vec<Item> = fetched
        .iter()
        .filter_map(|f| {
            let uid = f.uid?;
            let head = mime::parse_headers(f.header().unwrap_or_default());
            let (unread, starred) = marks(f);
            Some(Item {
                uid,
                received_at: f
                    .internal_date()
                    .and_then(|d| Timestamp::from_second(d.timestamp()).ok())
                    .or_else(|| head.sent_at.and_then(|s| Timestamp::from_second(s).ok()))
                    .unwrap_or(Timestamp::UNIX_EPOCH),
                head,
                unread,
                starred,
                attachments: f.bodystructure().map(attachments_of).unwrap_or_default(),
                part: f.bodystructure().and_then(pick_text_part),
            })
        })
        .collect();

    let mut by_path: BTreeMap<Vec<u32>, Vec<u32>> = BTreeMap::new();
    for item in &items {
        if let Some(part) = &item.part {
            by_path.entry(part.path.clone()).or_default().push(item.uid);
        }
    }
    let parts: HashMap<u32, &TextPart> = items.iter().filter_map(|i| i.part.as_ref().map(|p| (i.uid, p))).collect();
    let mut texts: HashMap<u32, String> = HashMap::new();
    let mut truncated: HashMap<u32, u32> = HashMap::new();
    for (path, uids) in by_path {
        let section = path.iter().map(u32::to_string).collect::<Vec<_>>().join(".");
        let query = format!("(UID BODY.PEEK[{section}]<0.{TEXT_CAP}>)");
        let fetched: Vec<_> = session.uid_fetch(compress_uids(uids), query).await.map_err(be)?.try_collect().await.map_err(be)?;
        let wanted = SectionPath::Part(path, None);
        for f in &fetched {
            let (Some(uid), Some(bytes)) = (f.uid, f.section(&wanted)) else { continue };
            let Some(part) = parts.get(&uid) else { continue };
            texts.insert(uid, mime::decode_text_part(bytes, part.html, part.charset.as_deref(), part.encoding));
            if part.octets > TEXT_CAP {
                truncated.insert(uid, part.octets);
            }
        }
    }

    let emails = items
        .into_iter()
        .map(|item| {
            let (body, preview) = mime::text_to_body(texts.get(&item.uid).map_or("", String::as_str));
            let h = item.head;
            // En Enviados y Borradores la lista muestra a quién se escribió.
            let outgoing = matches!(folder, Folder::Sent | Folder::Drafts);
            let (from, addr) = if outgoing { (h.to_name, h.to_addr.clone()) } else { (h.from_name, h.from_addr) };
            Email {
                id: 0,
                folder,
                uid: item.uid,
                from: if from.is_empty() { "(no recipient)".into() } else { from },
                addr,
                // Un borrador puede no tener destinatario todavía: se deja vacío.
                to: if h.to_all.is_empty() && folder != Folder::Drafts { account.to_string() } else { h.to_all },
                subject: h.subject,
                preview,
                received_at: item.received_at,
                unread: item.unread,
                starred: item.starred,
                labels: vec![],
                tab: Tab::Primary,
                attachments: item.attachments,
                body,
                partial: truncated.get(&item.uid).copied(),
                message_id: h.message_id,
                in_reply_to: h.in_reply_to,
            }
        })
        .collect();
    Ok(emails)
}

/// Correos recibidos en la bandeja cada uno de los últimos 14 días (el último es hoy).
async fn inbox_activity(session: &mut ImapSession, now: &ZonedDateTime) -> Result<[u32; 14]> {
    let mut days = [0u32; 14];
    session.examine("INBOX").await.map_err(be)?;
    let since = search_date(now.date() - 13.days());
    let uids: Vec<u32> = session.uid_search(format!("SINCE {since}")).await.map_err(be)?.into_iter().collect();
    if uids.is_empty() {
        return Ok(days);
    }
    let set = compress_uids(uids);
    let dates_: Vec<_> = session.uid_fetch(set, "(UID INTERNALDATE)").await.map_err(be)?.try_collect().await.map_err(be)?;
    for f in &dates_ {
        let Some(ts) = f.internal_date().and_then(|d| Timestamp::from_second(d.timestamp()).ok()) else { continue };
        let ago = dates::day_offset(ts, now);
        if (0..14).contains(&ago) {
            days[13 - ago as usize] += 1;
        }
    }
    Ok(days)
}

impl MailBackend for ImapBackend {
    async fn account(&self) -> Result<Account> {
        Ok(Account { address: self.address.clone() })
    }

    async fn overview(&self) -> Result<Overview> {
        let now = ZonedDateTime::now();
        self.query(FETCH_TIMEOUT, async |session| {
            let total = session.examine("INBOX").await.map_err(be)?.exists;
            let activity = inbox_activity(session, &now).await?;
            Ok(Overview { now, activity, total_mails: total })
        })
        .await
    }

    async fn folders(&self) -> Result<Vec<Folder>> {
        let wanted = [Folder::Inbox, Folder::Sent, Folder::Drafts, Folder::Spam, Folder::Trash, Folder::Archive];
        Ok(wanted.into_iter().filter(|&f| self.remote_of(f).is_some()).collect())
    }

    async fn full_text(&self, folder: Folder, uid: u32) -> Result<Text> {
        let remote = self.location_of(folder)?;
        let mut c = self.session().await?;
        let session = &mut c.session;
        session.examine(remote).await.map_err(be)?;

        let structure: Vec<_> = session.uid_fetch(uid.to_string(), "(UID BODYSTRUCTURE)").await.map_err(be)?.try_collect().await.map_err(be)?;
        let part = structure
            .first()
            .and_then(|f| f.bodystructure())
            .and_then(pick_text_part)
            .ok_or_else(|| BackendError("the message has no text part".into()))?;

        let section = part.path.iter().map(u32::to_string).collect::<Vec<_>>().join(".");
        let query = format!("(UID BODY.PEEK[{section}]<0.{FULL_TEXT_CAP}>)");
        let fetched: Vec<_> = session.uid_fetch(uid.to_string(), query).await.map_err(be)?.try_collect().await.map_err(be)?;
        let wanted = SectionPath::Part(part.path.clone(), None);
        let bytes = fetched
            .iter()
            .find_map(|f| f.section(&wanted))
            .ok_or_else(|| BackendError("the server didn't return the text (was the message deleted?)".into()))?;
        let (body, preview) = mime::text_to_body(&mime::decode_text_part(bytes, part.html, part.charset.as_deref(), part.encoding));
        Ok(Text { body, preview })
    }

    async fn attachment(&self, folder: Folder, uid: u32, part: &[u32]) -> Result<Vec<u8>> {
        let remote = self.location_of(folder)?;
        self.query(ATTACHMENT_TIMEOUT, async |session| Ok(fetch_part(session, remote, uid, part).await?.1)).await
    }

    async fn state(&self, folder: Folder, limit: u32, known: &[u32]) -> Result<FolderState> {
        let remote = self.location_of(folder)?;
        self.query(STATE_TIMEOUT, async |session| fetch_state(session, remote, folder, limit, known).await).await
    }

    async fn emails_by_uid(&self, folder: Folder, uids: &[u32]) -> Result<Vec<Email>> {
        if uids.is_empty() {
            return Ok(vec![]);
        }
        let remote = self.location_of(folder)?;
        self.query(FETCH_TIMEOUT, async |session| {
            session.examine(remote).await.map_err(be)?;
            let fetched: Vec<_> = session.uid_fetch(compress_uids(uids.to_vec()), HEAD_QUERY).await.map_err(be)?.try_collect().await.map_err(be)?;
            with_texts(session, &fetched, folder, &self.address).await
        })
        .await
    }

    fn searchable(&self) -> Vec<Folder> {
        // Los archivados no tienen carpeta en Gmail: son los de «Todos» que no están en otra.
        [Folder::Inbox, Folder::Sent, Folder::Archive, Folder::Drafts].into_iter().filter(|&f| self.location_of(f).is_ok()).collect()
    }

    async fn inventory(&self, folder: Folder) -> Result<FolderState> {
        let remote = self.location_of(folder)?;
        let inside_all = folder == Folder::Archive && self.remote_of(folder).is_none();
        self.query(FETCH_TIMEOUT, async |session| fetch_inventory(session, remote, folder, inside_all).await).await
    }

    fn watch(&self, news: UnboundedSender<()>) {
        // Vive en el runtime del worker: se cancela sola cuando este termina.
        tokio::spawn(idle_loop(self.provider, self.address.clone(), self.password.clone(), news));
    }

    async fn set_mark(&self, folder: Folder, uids: &[u32], mark: Mark, on: bool) -> Result<()> {
        if uids.is_empty() {
            return Ok(());
        }
        let remote = self.location_of(folder)?;
        let flag = match mark {
            Mark::Seen => "\\Seen",
            Mark::Flagged => "\\Flagged",
        };
        let mut c = self.session().await?;
        c.session.select(remote).await.map_err(be)?;
        let query = format!("{}FLAGS.SILENT ({flag})", if on { '+' } else { '-' });
        let _: Vec<_> = c.session.uid_store(compress_uids(uids.to_vec()), query).await.map_err(be)?.try_collect().await.map_err(be)?;
        Ok(())
    }

    async fn move_to(&self, from: Folder, uids: &[u32], to: Folder) -> Result<Vec<(u32, u32)>> {
        let source = self.location_of(from)?;
        let target = self.location_of(to)?;
        match move_plan(source, target, to, self.all_mail.as_deref()) {
            MovePlan::Nothing => return Ok(uids.iter().map(|&u| (u, u)).collect()),
            MovePlan::Refuse(why) => return Err(BackendError(why.into())),
            MovePlan::Move => {}
        }
        if uids.is_empty() {
            return Ok(vec![]);
        }
        let mut c = self.session().await?;
        let session = &mut c.session;
        session.select(source).await.map_err(be)?;
        uid_move(session, &compress_uids(uids.to_vec()), target).await
    }

    async fn send(&self, message: &Outgoing) -> Result<()> {
        // Enviar va por SMTP: IMAP solo hace falta para descargar adjuntos de otros
        // mensajes o borrar el borrador enviado.
        let needs_imap = message.replaces_draft.is_some() || message.attachments.iter().any(|a| matches!(a.source, Source::Part { .. }));
        let mut c = if needs_imap { Some(self.session().await?) } else { None };
        let files = self.payloads(c.as_mut().map(|c| &mut c.session), message).await?;
        let built = smtp::build(&self.address, message, files, None, false).map_err(BackendError)?;
        smtp::send(self.provider, &self.address, &self.password, built).await.map_err(BackendError)?;
        // Ya se envió: si no se puede borrar el borrador, solo queda uno de más.
        if let (Some(c), Some(uid)) = (c.as_mut(), message.replaces_draft.filter(|&u| u != 0))
            && let Ok(drafts) = self.location_of(Folder::Drafts)
        {
            let _ = expunge(&mut c.session, drafts, uid).await;
        }
        Ok(())
    }

    async fn save_draft(&self, message: &Outgoing) -> Result<u32> {
        let drafts = self.location_of(Folder::Drafts)?;
        let mut c = self.session().await?;
        let files = self.payloads(Some(&mut c.session), message).await?;
        let id = message.message_id.clone().unwrap_or_else(|| smtp::new_message_id(&self.address));
        let raw = smtp::build(&self.address, message, files, Some(&id), true).map_err(BackendError)?.formatted();

        // `append` no devuelve el uid nuevo (APPENDUID): se busca entre los que haya a
        // partir del siguiente uid libre, por su Message-ID. Buscar con SEARCH no vale,
        // porque Gmail tarda unos segundos en indexar lo recién guardado.
        let next = c.session.examine(drafts).await.map_err(be)?.uid_next.unwrap_or(1);
        c.session.append(drafts, Some("(\\Draft \\Seen)"), None, &raw).await.map_err(be)?;
        c.session.examine(drafts).await.map_err(be)?;
        let fetched: Vec<_> = c.session.uid_fetch(format!("{next}:*"), "(UID BODY.PEEK[HEADER])").await.map_err(be)?.try_collect().await.map_err(be)?;
        let uid = fetched
            .iter()
            .filter(|f| f.header().is_some_and(|h| mime::parse_headers(h).message_id.as_deref() == Some(id.as_str())))
            .find_map(|f| f.uid)
            .unwrap_or(0);

        // El borrador nuevo ya está guardado: si el viejo no se puede borrar, queda repetido.
        if let Some(old) = message.replaces_draft.filter(|&u| u != 0 && u != uid) {
            let _ = expunge(&mut c.session, drafts, old).await;
        }
        Ok(uid)
    }

    async fn delete_draft(&self, uid: u32) -> Result<()> {
        let drafts = self.location_of(Folder::Drafts)?;
        let mut c = self.session().await?;
        expunge(&mut c.session, drafts, uid).await
    }

    async fn close(self) {
        let _ = self.conn.into_inner().session.logout().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;

    #[test]
    fn folders_are_recognised_by_attribute_not_by_name() {
        use NameAttribute::*;
        assert_eq!(classify("INBOX", &[]), Some(Folder::Inbox));
        assert_eq!(classify("Inbox", &[]), Some(Folder::Inbox));
        // El mismo atributo en dos idiomas.
        assert_eq!(classify("[Gmail]/Sent Mail", &[Sent]), Some(Folder::Sent));
        assert_eq!(classify("[Gmail]/Enviados", &[Sent]), Some(Folder::Sent));
        assert_eq!(classify("[Gmail]/Borradores", &[Drafts]), Some(Folder::Drafts));
        assert_eq!(classify("[Gmail]/Papelera", &[Trash]), Some(Folder::Trash));
        assert_eq!(classify("[Gmail]/Spam", &[Junk]), Some(Folder::Spam));
        assert_eq!(classify("Archive", &[Archive]), Some(Folder::Archive));
        // No se carga: duplicaría correos, o no tiene correos.
        assert_eq!(classify("[Gmail]/Todos", &[All]), None);
        assert_eq!(classify("[Gmail]/Destacados", &[Flagged]), None);
        assert_eq!(classify("[Gmail]", &[NoSelect]), None);
        // Un nombre que parece "Sent" pero sin atributo no cuenta.
        assert_eq!(classify("Sent", &[]), None);
    }

    type Disposition = Option<(&'static str, Option<(&'static str, &'static str)>)>;

    fn leaf(ty: &str, sub: &str, disposition: Disposition, name: Option<&'static str>, octets: u32, enc: ContentEncoding<'static>) -> BodyStructure<'static> {
        use async_imap::imap_proto::{ContentDisposition, ContentType};
        use std::borrow::Cow;
        let mut params = vec![];
        if let Some(n) = name {
            params.push((Cow::Borrowed("name"), Cow::Borrowed(n)));
        }
        if ty == "text" {
            params.push((Cow::Borrowed("charset"), Cow::Borrowed("iso-8859-1")));
        }
        let common = BodyContentCommon {
            ty: ContentType { ty: Cow::Owned(ty.into()), subtype: Cow::Owned(sub.into()), params: Some(params) },
            disposition: disposition.map(|(d, f)| ContentDisposition { ty: Cow::Borrowed(d), params: f.map(|(k, v)| vec![(Cow::Borrowed(k), Cow::Borrowed(v))]) }),
            language: None,
            location: None,
        };
        let other = BodyContentSinglePart { id: None, md5: None, description: None, transfer_encoding: enc, octets };
        if ty == "text" { BodyStructure::Text { common, other, lines: 1, extension: None } } else { BodyStructure::Basic { common, other, extension: None } }
    }

    fn multi(sub: &str, bodies: Vec<BodyStructure<'static>>) -> BodyStructure<'static> {
        use async_imap::imap_proto::ContentType;
        use std::borrow::Cow;
        BodyStructure::Multipart {
            common: BodyContentCommon { ty: ContentType { ty: Cow::Borrowed("multipart"), subtype: Cow::Owned(sub.into()), params: None }, disposition: None, language: None, location: None },
            bodies,
            extension: None,
        }
    }

    fn text(sub: &str) -> BodyStructure<'static> {
        leaf("text", sub, None, None, 500, ContentEncoding::QuotedPrintable)
    }

    fn pdf() -> BodyStructure<'static> {
        leaf("application", "pdf", Some(("attachment", Some(("filename", "propuesta.pdf")))), None, 2_097_152, ContentEncoding::Base64)
    }

    #[test]
    fn attachments_come_from_the_server_structure() {
        let tree = multi(
            "mixed",
            vec![
                // El texto del mensaje: no es adjunto.
                text("plain"),
                // PDF en base64 de 2 MB codificados → ≈1.5 MB reales.
                pdf(),
                // Imagen incrustada sin nombre: no cuenta.
                leaf("image", "png", Some(("inline", None)), None, 4_000, ContentEncoding::Base64),
                // Sin disposición pero con nombre: sí cuenta.
                leaf("application", "zip", None, Some("datos.zip"), 900, ContentEncoding::Binary),
            ],
        );
        let a = attachments_of(&tree);
        assert_eq!(a.iter().map(|a| (a.name.as_str(), a.size.as_str())).collect::<Vec<_>>(), vec![("propuesta.pdf", "1.5 MB"), ("datos.zip", "900 B")]);
        // Cada uno sabe dónde está, para poder descargarlo al reenviar.
        assert_eq!(a.iter().map(|a| a.part.clone()).collect::<Vec<_>>(), vec![vec![2], vec![4]]);
        assert_eq!(part_at(&tree, &[2]).and_then(part_kind), Some(("application/pdf".to_string(), "base64")));
        assert_eq!(part_at(&tree, &[4]).and_then(part_kind), Some(("application/zip".to_string(), "binary")));
        assert!(part_at(&tree, &[9]).is_none() && part_at(&tree, &[0]).is_none());
    }

    #[test]
    fn nested_and_single_part_attachments_have_the_right_path() {
        // multipart/mixed [ multipart/alternative [plain, html], pdf ]
        let tree = multi("mixed", vec![multi("alternative", vec![text("plain"), text("html")]), pdf()]);
        assert_eq!(attachments_of(&tree)[0].part, vec![2]);
        let deep = multi("mixed", vec![text("plain"), multi("mixed", vec![text("plain"), pdf()])]);
        assert_eq!(attachments_of(&deep)[0].part, vec![2, 2]);
        assert_eq!(part_at(&deep, &[2, 2]).and_then(part_kind).map(|k| k.0), Some("application/pdf".into()));
        // Un mensaje que es solo el archivo: la parte 1.
        let alone = pdf();
        assert_eq!(attachments_of(&alone)[0].part, vec![1]);
        assert!(part_at(&alone, &[1]).and_then(part_kind).is_some());
    }

    fn picked(s: &BodyStructure<'_>) -> Option<(String, bool)> {
        pick_text_part(s).map(|p| (p.path.iter().map(u32::to_string).collect::<Vec<_>>().join("."), p.html))
    }

    #[test]
    fn the_text_part_is_found_at_the_right_mime_path() {
        // Un mensaje de una sola parte: la parte 1.
        assert_eq!(picked(&text("plain")), Some(("1".into(), false)));
        // Texto plano + HTML: se prefiere el plano (parte 1).
        assert_eq!(picked(&multi("alternative", vec![text("plain"), text("html")])), Some(("1".into(), false)));
        // Lo habitual en Gmail con adjuntos: mixed[ alternative[plain, html], pdf ] → 1.1
        assert_eq!(picked(&multi("mixed", vec![multi("alternative", vec![text("plain"), text("html")]), pdf()])), Some(("1.1".into(), false)));
        // Solo HTML, dentro de related con una imagen: mixed[ related[html, imagen] ] → 1.1
        let related = multi("related", vec![text("html"), leaf("image", "png", Some(("inline", None)), None, 10, ContentEncoding::Base64)]);
        assert_eq!(picked(&multi("mixed", vec![related])), Some(("1.1".into(), true)));
        // El texto plano puede no ser la primera parte: alternative[ html, plain ] → 2
        assert_eq!(picked(&multi("alternative", vec![text("html"), text("plain")])), Some(("2".into(), false)));
        // Un .txt adjunto no es el cuerpo del mensaje.
        let attached_txt = leaf("text", "plain", Some(("attachment", Some(("filename", "notas.txt")))), None, 100, ContentEncoding::SevenBit);
        assert_eq!(picked(&multi("mixed", vec![pdf(), attached_txt])), None);
        // Sin ninguna parte de texto.
        assert_eq!(picked(&multi("mixed", vec![pdf()])), None);
    }

    #[test]
    fn the_text_part_carries_how_to_decode_it() {
        let p = pick_text_part(&multi("mixed", vec![text("plain"), pdf()])).unwrap();
        assert_eq!((p.charset.as_deref(), p.encoding, p.octets), (Some("iso-8859-1"), "quoted-printable", 500));
    }

    #[test]
    fn moving_out_of_all_mail_is_only_allowed_to_trash_or_spam() {
        let all = Some("[Gmail]/Todos");
        // Archivar en Gmail: de la bandeja a «Todos».
        assert_eq!(move_plan("INBOX", "[Gmail]/Todos", Folder::Archive, all), MovePlan::Move);
        assert_eq!(move_plan("INBOX", "[Gmail]/Papelera", Folder::Trash, all), MovePlan::Move);
        // Un archivado a la papelera o a spam, sí; de vuelta a la bandeja, no (lo borraría).
        assert_eq!(move_plan("[Gmail]/Todos", "[Gmail]/Papelera", Folder::Trash, all), MovePlan::Move);
        assert_eq!(move_plan("[Gmail]/Todos", "[Gmail]/Spam", Folder::Spam, all), MovePlan::Move);
        assert!(matches!(move_plan("[Gmail]/Todos", "INBOX", Folder::Inbox, all), MovePlan::Refuse(_)));
        // Ya está ahí (archivar algo archivado).
        assert_eq!(move_plan("[Gmail]/Todos", "[Gmail]/Todos", Folder::Archive, all), MovePlan::Nothing);
        // Sin «Todos» (otros servidores) no hay restricción.
        assert_eq!(move_plan("Archive", "INBOX", Folder::Inbox, None), MovePlan::Move);
    }

    #[test]
    fn folder_names_are_quoted() {
        assert_eq!(quoted("[Gmail]/All Mail").unwrap(), "\"[Gmail]/All Mail\"");
        assert_eq!(quoted(r#"a"b\c"#).unwrap(), r#""a\"b\\c""#);
        assert!(quoted("a\r\nb").is_err());
    }

    #[test]
    fn copyuid_pairs_follow_the_order_of_both_sets() {
        use UidSetMember::*;
        // `COPYUID 38505 304,319:320 3956:3958`
        assert_eq!(copyuid_pairs(&[Uid(304), UidRange(319..=320)], &[UidRange(3956..=3958)]), vec![(304, 3956), (319, 3957), (320, 3958)]);
        assert_eq!(copyuid_pairs(&[], &[]), vec![]);
    }

    #[test]
    fn each_tab_keeps_its_own_newest_emails() {
        // Muchas promociones recientes no dejan fuera a los de Principal, más antiguos.
        let mut tabs: HashMap<u32, Tab> = (100..200).map(|u| (u, Tab::Promotions)).collect();
        tabs.extend([(3, Tab::Primary), (1, Tab::Primary), (2, Tab::Primary), (50, Tab::Social)]);
        assert_eq!(newest_per_tab(&tabs, 4), vec![3, 2, 199, 50]);
        assert!(newest_per_tab(&tabs, 0).is_empty());
    }

    #[test]
    fn uid_sets_are_compressed() {
        assert_eq!(compress_uids(vec![]), "");
        assert_eq!(compress_uids(vec![5]), "5");
        assert_eq!(compress_uids(vec![3, 1, 2, 7, 9, 10, 10]), "1:3,7,9:10");
    }

    /// Carga el correo REAL de la cuenta con la que se inició sesión, por el mismo camino
    /// que la interfaz (el worker), e imprime solo estadísticas: nunca asuntos,
    /// remitentes ni texto. Después pide el texto completo de un correo cortado.
    /// `cargo test real_account -- --ignored --nocapture`
    #[test]
    #[ignore = "usa la cuenta real y la red"]
    fn real_account_loads_and_parses() {
        use crate::model::Block;
        use crate::worker::{self, Event, Plan, Request};
        use std::time::{Duration, Instant};

        let creds = crate::credentials::load_real_default().unwrap().expect("inicia sesión con `termail login` antes");
        let started = Instant::now();
        let w = worker::spawn(Plan::default(), move || async move { ImapBackend::connect(&creds).await });

        let mut emails: Vec<Email> = vec![];
        let (mut overview, mut first_chunk_at, mut chunks) = (None, None, 0);
        loop {
            assert!(started.elapsed() < Duration::from_secs(180), "la carga no terminó");
            for ev in w.events() {
                match ev {
                    Event::Emails { emails: mut e, .. } => {
                        chunks += 1;
                        first_chunk_at.get_or_insert(started.elapsed());
                        emails.append(&mut e);
                    }
                    Event::Overview(o) => overview = Some(o),
                    Event::Failed(m) => panic!("falló: {m}"),
                    Event::Done => {
                        let o = overview.as_ref().expect("faltó Overview");
                        println!("\nprimer trozo de la bandeja a los {:.1?}; todo cargado a los {:.1?} ({chunks} trozos)", first_chunk_at.unwrap(), started.elapsed());
                        report(&emails, o);
                        // Texto completo bajo demanda de un correo cortado.
                        let Some(cut) = emails.iter().find(|e| e.partial.is_some()) else {
                            println!("ningún correo cortado: nada que descargar");
                            w.shutdown(Duration::from_secs(5));
                            return;
                        };
                        let before: usize = cut.body.iter().map(|b| if let Block::Text(t) = b { t.len() } else { 0 }).sum();
                        let t0 = Instant::now();
                        w.request(Request::FullText { folder: cut.folder, uid: cut.uid });
                        loop {
                            assert!(t0.elapsed() < Duration::from_secs(60), "el texto completo no llegó");
                            if let Some(Event::FullText { result, .. }) = w.events().into_iter().find(|e| matches!(e, Event::FullText { .. })) {
                                let text = result.expect("full text");
                                let after: usize = text.body.iter().map(|b| if let Block::Text(t) = b { t.len() } else { 0 }).sum();
                                println!("texto completo en {:.1?}: {before} → {after} caracteres (corte original: {:?} bytes)", t0.elapsed(), cut.partial);
                                assert!(after > before, "el texto completo no es más largo que el cortado");
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        let t0 = Instant::now();
                        w.shutdown(Duration::from_secs(5));
                        println!("cierre de sesión: {:.1?}", t0.elapsed());
                        return;
                    }
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        fn report(e: &[Email], o: &Overview) {
            for f in Folder::ALL {
                let v: Vec<_> = e.iter().filter(|x| x.folder == f).collect();
                if v.is_empty() {
                    continue;
                }
                let oldest = v.iter().map(|x| x.received_at).min().unwrap();
                let newest = v.iter().map(|x| x.received_at).max().unwrap();
                let tz = o.now.time_zone().clone();
                println!("{:<20} {:>4} correos   {} → {}", f.name(), v.len(), oldest.to_zoned_datetime(tz.clone()).date(), newest.to_zoned_datetime(tz).date());
            }
            let count = |f: &dyn Fn(&Email) -> bool| e.iter().filter(|x| f(x)).count();
            let dup = e.len() - e.iter().map(|x| (x.folder, x.uid)).collect::<std::collections::HashSet<_>>().len();
            println!("sin leer: {}   con adjuntos: {}   cortados: {}   duplicados: {dup}", count(&|x| x.unread), count(&|x| !x.attachments.is_empty()), count(&|x| x.partial.is_some()));
            println!("remitente vacío: {}   sin asunto: {}   ilegibles: {}   sin texto: {}", count(&|x| x.from.is_empty()), count(&|x| x.subject == "(no subject)"), count(&|x| x.subject == "(unreadable message)"), count(&|x| matches!(x.body.as_slice(), [Block::Text(t)] if t == "(no text)")));
            println!("actividad 14 días: {:?} (suma {})   total en bandeja: {}", o.activity, o.activity.iter().sum::<u32>(), o.total_mails);
            assert!(!e.is_empty());
            assert_eq!(dup, 0, "hay correos repetidos entre trozos");
            assert_eq!(count(&|x| x.subject == "(unreadable message)"), 0, "hay mensajes que mail-parser no pudo leer");
        }
    }

    // ── Pruebas de escritura con la cuenta real ─────────────────────────
    //
    // Solo tocan correos que crean ellas mismas (con «termail: prueba» en el asunto)
    // y los borran al terminar. Nunca tocan el correo del usuario.

    fn real_backend() -> (tokio::runtime::Runtime, ImapBackend) {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let creds = crate::credentials::load_real_default().unwrap().expect("inicia sesión con `termail login` antes");
        let backend = rt.block_on(ImapBackend::connect(&creds)).expect("conexión");
        (rt, backend)
    }

    /// Solo lectura: la foto de cada carpeta coincide con lo que se descarga, incluye los
    /// correos antiguos que ya se tenían, y la vigilancia (`IDLE`) se conecta.
    /// `cargo test real_account_state -- --ignored --nocapture`
    #[test]
    #[ignore = "usa la cuenta real y la red (solo lectura)"]
    fn real_account_state_matches_what_is_loaded() {
        let (rt, backend) = real_backend();
        rt.block_on(async {
            for folder in backend.folders().await.unwrap() {
                let t0 = Instant::now();
                let state = backend.state(folder, 40, &[]).await.unwrap();
                let per_tab = Tab::ALL.map(|t| state.messages.iter().filter(|m| m.tab == t).count());
                println!("{:<20} {:>6} en total, foto de {} en {:.1?}; por pestaña: {per_tab:?}", folder.name(), state.total, state.messages.len(), t0.elapsed());
                let sorted = |mut v: Vec<(u32, bool, bool)>| {
                    v.sort_unstable();
                    v
                };
                let seen = sorted(state.messages.iter().map(|m| (m.uid, m.unread, m.starred)).collect());
                let uids: Vec<u32> = seen.iter().map(|m| m.0).collect();
                let loaded = backend.emails_by_uid(folder, &uids).await.unwrap();
                assert_eq!(sorted(loaded.iter().map(|e| (e.uid, e.unread, e.starred)).collect()), seen);

                // El más antiguo sigue en la foto aunque quede fuera de los recientes; uno
                // que no existe, no.
                if let Some(&oldest) = uids.first().filter(|_| uids.len() > 8) {
                    let small = backend.state(folder, 4, &[oldest, u32::MAX - 1]).await.unwrap();
                    assert!(small.messages.len() < uids.len() && small.messages.iter().any(|m| m.uid == oldest));
                    assert!(small.messages.iter().all(|m| m.uid != u32::MAX - 1));
                }
            }
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let t0 = Instant::now();
            backend.watch(tx);
            timeout(Duration::from_secs(30), rx.recv()).await.expect("la vigilancia no se conectó");
            println!("vigilando la bandeja a los {:.1?}", t0.elapsed());

            // Una sesión que quedó a medias se cambia por otra.
            backend.conn.lock().await.broken = true;
            assert!(backend.state(Folder::Inbox, 1, &[]).await.is_ok());
        });
        rt.block_on(backend.close());
    }

    /// Crea un correo en la bandeja desde OTRA sesión (como si fuera la web), lo marca y
    /// lo borra, y comprueba que la primera se entera de cada cosa, aviso incluido.
    /// `cargo test real_account_sees -- --ignored --nocapture`
    #[test]
    #[ignore = "usa la cuenta real y la red (solo lectura)"]
    fn real_account_downloads_an_attachment() {
        let creds = crate::credentials::load_real_default().unwrap().expect("inicia sesión con `termail login` antes");
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let b = ImapBackend::connect(&creds).await.unwrap();
            let state = b.state(Folder::Inbox, 200, &[]).await.unwrap();
            let uids: Vec<u32> = state.messages.iter().map(|m| m.uid).collect();
            let emails = b.emails_by_uid(Folder::Inbox, &uids).await.unwrap();
            // Uno pequeño de cada clase de archivo. No se imprimen los nombres.
            let mut tried = HashSet::new();
            for (e, a) in emails.iter().flat_map(|e| e.attachments.iter().map(move |a| (e, a))) {
                let ext = a.name.rsplit('.').next().unwrap_or("").to_lowercase();
                if a.size.ends_with("MB") || tried.len() >= 4 || !tried.insert(ext.clone()) {
                    continue;
                }
                let data = b.attachment(Folder::Inbox, e.uid, &a.part).await.unwrap();
                println!("adjunto .{ext}: decía {}, llegaron {}; empieza por {:?}", a.size, mime::human_size(data.len()), String::from_utf8_lossy(&data[..data.len().min(4)]));
                assert!(!data.is_empty());
                assert!(ext != "pdf" || data.starts_with(b"%PDF"), "un PDF empieza por %PDF");
            }
            println!("{} correos, {} clases de adjunto probadas", emails.len(), tried.len());
            // Un mensaje que no existe da un error, no se queda colgado, y la sesión sigue valiendo.
            assert!(b.attachment(Folder::Inbox, u32::MAX - 1, &[1]).await.is_err());
            assert!(b.state(Folder::Inbox, 1, &[]).await.is_ok());
            b.close().await;
        });
    }

    #[test]
    #[ignore = "usa la cuenta real y la red (solo lectura)"]
    fn real_account_inventory_covers_all_the_mail() {
        let creds = crate::credentials::load_real_default().unwrap().expect("inicia sesión con `termail login` antes");
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let b = ImapBackend::connect(&creds).await.unwrap();
            let mut total = 0;
            for folder in b.searchable() {
                let started = Instant::now();
                let all = b.inventory(folder).await.unwrap();
                total += all.total;
                let count = |f: &dyn Fn(&MessageState) -> bool| all.messages.iter().filter(|m| f(m)).count();
                println!("{:8} {:>6} correos, {} sin leer, {} destacados, en {:.1?}", folder.name(), all.total, count(&|m| m.unread), count(&|m| m.starred), started.elapsed());
                assert_eq!(all.total as usize, all.messages.len());
                // Una tanda de los más recientes, como en la descarga de verdad.
                let mut uids: Vec<u32> = all.messages.iter().map(|m| m.uid).collect();
                uids.sort_unstable_by_key(|&u| std::cmp::Reverse(u));
                uids.truncate(25);
                let started = Instant::now();
                let emails = b.emails_by_uid(folder, &uids).await.unwrap();
                println!("         una tanda de {} en {:.1?}", emails.len(), started.elapsed());
                assert_eq!(emails.len(), uids.len());
            }
            println!("en total, {total} correos para buscar");
            b.close().await;
        });
    }

    #[test]
    #[ignore = "usa la cuenta real y la red (solo lectura)"]
    fn real_account_opens_from_the_cache() {
        use crate::app::App;
        use crate::cache::{self, tests::TempDir};
        use crate::sync::Phase;
        use crate::worker::{self, Plan};

        // Una caché temporal: se borra al terminar y no toca la de verdad.
        let dir = TempDir::new();
        let mut before: Vec<(Folder, u32, String)> = vec![];
        for round in 1..=2 {
            let creds = crate::credentials::load_real_default().unwrap().expect("inicia sesión con `termail login` antes");
            let started = Instant::now();
            let (cache, saved) = dir.open(&creds.address, Plan::default().keep());
            let known = cache::uids_of(&saved.emails);
            let account = Account { address: creds.address.clone() };
            let w = worker::spawn_with(Plan::default(), Some(cache), known, move || async move { ImapBackend::connect(&creds).await });
            let mut app = App::connecting(account, w);
            app.restore(saved);
            let (usable, shown) = (started.elapsed(), app.emails.len());
            while app.sync.phase == Phase::Loading {
                assert!(started.elapsed() < Duration::from_secs(120), "la carga no terminó");
                app.tick();
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(app.sync.phase, Phase::Done);
            println!("apertura {round}: {shown} correos a la vista en {usable:.1?}; al día en {:.1?} ({} correos)", started.elapsed(), app.emails.len());
            let mut now: Vec<_> = app.emails.iter().map(|e| (e.folder, e.uid, format!("{:?}{:?}{}", e.body, e.tab, e.subject))).collect();
            now.sort_by_key(|(f, u, _)| (f.name(), *u));
            if round == 2 {
                assert!(shown > 0);
                let same = now.iter().filter(|e| before.contains(e)).count();
                println!("iguales a los de la primera: {same} de {}", now.len());
                assert!(same + 20 >= now.len(), "lo guardado no coincide con lo descargado");
            }
            before = now;
            app.shutdown();
        }
    }

    #[test]
    #[ignore = "usa la cuenta real: crea y borra un correo de prueba"]
    fn real_account_sees_outside_changes() {
        let (rt, backend) = real_backend();
        rt.block_on(async {
            let creds = crate::credentials::load_real_default().unwrap().unwrap();
            let web = ImapBackend::connect(&creds).await.unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            backend.watch(tx);
            timeout(Duration::from_secs(30), rx.recv()).await.expect("la vigilancia no se conectó");
            tokio::time::sleep(Duration::from_secs(2)).await; // que llegue a abrir IDLE

            let id = test_message_id();
            let raw = format!("From: {a}\r\nTo: {a}\r\nSubject: termail: prueba de avisos (se borra sola)\r\nMessage-ID: <{id}>\r\n\r\nPrueba.\r\n", a = web.address);
            web.session().await.unwrap().session.append("INBOX", None, None, raw.as_bytes()).await.unwrap();
            let t0 = Instant::now();
            let noticed = timeout(Duration::from_secs(60), rx.recv()).await;
            let uid = find(&web, "INBOX", &id, true).await.expect("el mensaje de prueba está en la bandeja");
            println!("aviso: {:?} a los {:.1?}", noticed.is_ok(), t0.elapsed());

            let seen = backend.state(Folder::Inbox, 20, &[uid]).await.unwrap();
            let there = seen.messages.iter().any(|m| m.uid == uid && m.unread);
            web.set_mark(Folder::Inbox, &[uid], Mark::Flagged, true).await.unwrap();
            let marked = backend.state(Folder::Inbox, 20, &[uid]).await.unwrap().messages.iter().any(|m| m.uid == uid && m.starred);
            let trashed = web.move_to(Folder::Inbox, &[uid], Folder::Trash).await.unwrap()[0].1;
            let left = !backend.state(Folder::Inbox, 20, &[uid]).await.unwrap().messages.iter().any(|m| m.uid == uid);
            let in_trash = backend.state(Folder::Trash, 20, &[trashed]).await.unwrap().messages.iter().any(|m| m.uid == trashed);
            purge(&web, trashed).await;
            let purged = !backend.state(Folder::Trash, 20, &[trashed]).await.unwrap().messages.iter().any(|m| m.uid == trashed);
            web.close().await;
            // Las comprobaciones, al final: así el correo de prueba se borra aunque fallen.
            assert!(noticed.is_ok(), "Gmail no avisó del correo nuevo");
            assert!(there && marked && left && in_trash && purged, "{there} {marked} {left} {in_trash} {purged}");
        });
        rt.block_on(backend.close());
    }

    fn test_message_id() -> String {
        format!("termail-prueba-{}@termail.invalid", Timestamp::now().as_nanosecond())
    }

    /// El uid del mensaje con ese Message-ID en una carpeta (espera un poco a que aparezca).
    async fn find(backend: &ImapBackend, remote: &str, message_id: &str, present: bool) -> Option<u32> {
        let started = Instant::now();
        loop {
            let found = {
                let mut c = backend.session().await.unwrap();
                c.session.examine(remote).await.unwrap();
                c.session.uid_search(format!("HEADER Message-ID \"<{message_id}>\"")).await.unwrap().into_iter().next()
            };
            if found.is_some() == present || started.elapsed() > Duration::from_secs(20) {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn flags(backend: &ImapBackend, remote: &str, uid: u32) -> (bool, bool) {
        let mut c = backend.session().await.unwrap();
        c.session.examine(remote).await.unwrap();
        let f: Vec<_> = c.session.uid_fetch(uid.to_string(), "(UID FLAGS)").await.unwrap().try_collect().await.unwrap();
        let flags: Vec<_> = f[0].flags().collect();
        (flags.contains(&Flag::Seen), flags.contains(&Flag::Flagged))
    }

    /// Borra para siempre un mensaje de la papelera.
    async fn purge(backend: &ImapBackend, uid: u32) {
        let trash = backend.location_of(Folder::Trash).unwrap().to_string();
        let mut c = backend.session().await.unwrap();
        c.session.select(&trash).await.unwrap();
        let _: Vec<_> = c.session.uid_store(uid.to_string(), "+FLAGS.SILENT (\\Deleted)").await.unwrap().try_collect().await.unwrap();
        let _: Vec<_> = c.session.uid_expunge(uid.to_string()).await.unwrap().try_collect().await.unwrap();
    }

    /// Crea un mensaje de prueba en la bandeja, le pone y quita marcas, lo archiva y
    /// lo manda a la papelera, comprobando cada paso en el servidor. Al final lo borra.
    /// `cargo test real_account_changes -- --ignored --nocapture`
    #[test]
    #[ignore = "usa la cuenta real: crea y borra un correo de prueba"]
    fn real_account_changes_roundtrip() {
        let (rt, backend) = real_backend();
        rt.block_on(async {
            let id = test_message_id();
            let raw = format!(
                "From: {a}\r\nTo: {a}\r\nSubject: termail: prueba de sincronización (se borra sola)\r\nMessage-ID: <{id}>\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nCorreo de prueba de termail.\r\n",
                a = backend.address
            );
            {
                let mut c = backend.session().await.unwrap();
                c.session.append("INBOX", None, None, raw.as_bytes()).await.expect("APPEND");
            }
            let uid = find(&backend, "INBOX", &id, true).await.expect("el mensaje de prueba está en la bandeja");
            println!("creado en la bandeja: uid {uid}");

            backend.set_mark(Folder::Inbox, &[uid], Mark::Flagged, true).await.unwrap();
            backend.set_mark(Folder::Inbox, &[uid], Mark::Seen, true).await.unwrap();
            assert_eq!(flags(&backend, "INBOX", uid).await, (true, true), "leído y destacado");
            backend.set_mark(Folder::Inbox, &[uid], Mark::Seen, false).await.unwrap();
            backend.set_mark(Folder::Inbox, &[uid], Mark::Flagged, false).await.unwrap();
            assert_eq!(flags(&backend, "INBOX", uid).await, (false, false), "sin marcas otra vez");
            println!("marcas: ok");

            let archived = backend.move_to(Folder::Inbox, &[uid], Folder::Archive).await.expect("archive");
            println!("archivado: {archived:?}");
            assert_eq!(archived.len(), 1, "el servidor no dijo el uid nuevo (COPYUID)");
            let archive = backend.location_of(Folder::Archive).unwrap().to_string();
            assert_eq!(find(&backend, "INBOX", &id, false).await, None, "ya no está en la bandeja");
            assert_eq!(find(&backend, &archive, &id, true).await, Some(archived[0].1), "está en {archive} con el uid que dijo el servidor");

            // Un archivado solo puede ir a la papelera o a spam.
            assert!(backend.move_to(Folder::Archive, &[archived[0].1], Folder::Inbox).await.is_err());

            let trashed = backend.move_to(Folder::Archive, &[archived[0].1], Folder::Trash).await.expect("move to trash");
            println!("en la papelera: {trashed:?}");
            assert_eq!(trashed.len(), 1);
            let trash = backend.location_of(Folder::Trash).unwrap().to_string();
            assert_eq!(find(&backend, &trash, &id, true).await, Some(trashed[0].1));

            purge(&backend, trashed[0].1).await;
            assert_eq!(find(&backend, &trash, &id, false).await, None, "borrado del todo");
            println!("borrado: ok");
        });
        rt.block_on(backend.close());
    }

    /// Se envía un correo a sí misma por SMTP, comprueba que llega y lo borra.
    /// `cargo test real_account_sends -- --ignored --nocapture`
    #[test]
    #[ignore = "usa la cuenta real: se envía un correo a sí misma y lo borra"]
    fn real_account_sends_to_itself() {
        let (rt, backend) = real_backend();
        rt.block_on(async {
            let started = Instant::now();
            // Gmail busca por palabras enteras: se busca por una palabra única en ASCII.
            let token = format!("tm{}", Timestamp::now().as_millisecond());
            let message = Outgoing {
                to: backend.address.clone(),
                subject: format!("termail: prueba de envío {token} (se borra sola)"),
                body: "Correo de prueba de termail: ñandú, acentos y emoji 📬.".into(),
                ..Default::default()
            };
            backend.send(&message).await.expect("envío por SMTP");
            println!("enviado en {:.1?}", started.elapsed());

            // No se sabe su Message-ID (lo pone lettre): se busca por el asunto.
            let query = format!("SUBJECT \"{token}\"");
            let uid = {
                let deadline = Instant::now() + Duration::from_secs(60);
                loop {
                    let found = {
                        let mut c = backend.session().await.unwrap();
                        c.session.examine("INBOX").await.unwrap();
                        c.session.uid_search(&query).await.unwrap().into_iter().max()
                    };
                    if let Some(uid) = found {
                        break uid;
                    }
                    assert!(Instant::now() < deadline, "el correo no llegó a la bandeja");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            };
            println!("llegó a la bandeja a los {:.1?}", started.elapsed());
            let trashed = backend.move_to(Folder::Inbox, &[uid], Folder::Trash).await.expect("move to trash");
            purge(&backend, trashed[0].1).await;
            println!("borrado: ok");
        });
        rt.block_on(backend.close());
    }

    /// Guarda un borrador con un archivo adjunto, lo sustituye por otro que reutiliza
    /// ese adjunto desde el servidor (como al retomarlo), comprueba los bytes y lo borra.
    /// `cargo test real_account_drafts -- --ignored --nocapture`
    #[test]
    #[ignore = "usa la cuenta real: crea y borra un borrador de prueba"]
    fn real_account_drafts_roundtrip() {
        let (rt, backend) = real_backend();
        let file = std::env::temp_dir().join(format!("termail-prueba-{}.txt", std::process::id()));
        let content = "Adjunto de prueba de termail: ñandú 📎".as_bytes().to_vec();
        std::fs::write(&file, &content).unwrap();
        rt.block_on(async {
            let drafts = backend.location_of(Folder::Drafts).expect("la cuenta tiene Borradores").to_string();
            let attached = |source| crate::backend::Attached { name: "prueba.txt".into(), size: "1 KB".into(), bytes: 0, source };
            let mut message = Outgoing {
                to: backend.address.clone(),
                subject: "termail: prueba de borrador (se borra sola)".into(),
                body: "Primera versión.".into(),
                attachments: vec![attached(Source::File(file.clone()))],
                ..Default::default()
            };
            let first = backend.save_draft(&message).await.expect("save the draft");
            assert_ne!(first, 0, "no se encontró el uid del borrador");
            println!("guardado: uid {first}");

            // El adjunto está donde lo espera la interfaz: la parte 2.
            let structure: Vec<_> = {
                let mut c = backend.session().await.unwrap();
                c.session.examine(&drafts).await.unwrap();
                c.session.uid_fetch(first.to_string(), "(UID FLAGS BODYSTRUCTURE)").await.unwrap().try_collect().await.unwrap()
            };
            assert!(structure[0].flags().any(|f| f == Flag::Draft), "lleva la marca de borrador");
            let atts = attachments_of(structure[0].bodystructure().unwrap());
            assert_eq!(atts.iter().map(|a| (a.name.as_str(), a.part.clone())).collect::<Vec<_>>(), vec![("prueba.txt", vec![2])]);

            // Retomarlo y guardarlo otra vez: el adjunto sale del borrador viejo, que se borra.
            message.body = "Segunda versión.".into();
            message.attachments = vec![attached(Source::Part { folder: Folder::Drafts, uid: first, part: vec![2] })];
            message.replaces_draft = Some(first);
            let second = backend.save_draft(&message).await.expect("sustituir el borrador");
            assert!(second != 0 && second != first);
            let exists = |uid: u32| {
                let backend = &backend;
                let drafts = drafts.clone();
                async move {
                    let mut c = backend.session().await.unwrap();
                    c.session.examine(&drafts).await.unwrap();
                    let f: Vec<_> = c.session.uid_fetch(uid.to_string(), "(UID)").await.unwrap().try_collect().await.unwrap();
                    f.iter().any(|f| f.uid == Some(uid))
                }
            };
            assert!(!exists(first).await, "el borrador viejo se borró");
            println!("sustituido: uid {second}");

            let mut c = backend.session().await.unwrap();
            let (kind, bytes) = fetch_part(&mut c.session, &drafts, second, &[2]).await.expect("descargar el adjunto");
            drop(c);
            assert_eq!(kind, "text/plain");
            assert_eq!(bytes, content, "el adjunto llegó intacto");

            backend.delete_draft(second).await.expect("discard");
            assert!(!exists(second).await, "borrado del todo");
            println!("descartado: ok");
        });
        let _ = std::fs::remove_file(file);
        rt.block_on(backend.close());
    }

    #[test]
    fn search_dates_use_english_month_abbreviations() {
        assert_eq!(search_date(date(2026, 12, 7)), "7-Dec-2026");
        assert_eq!(search_date(date(2026, 1, 31)), "31-Jan-2026");
    }
}
