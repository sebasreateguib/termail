//! El backend real: lee el correo de un servidor IMAP (hoy, Gmail).
//!
//! Solo lectura. Las carpetas se abren con `EXAMINE` y los mensajes se piden con
//! `BODY.PEEK`, así que nada de lo que hace esto marca correos como leídos ni
//! cambia nada en el servidor.

use async_imap::imap_proto::{BodyContentCommon, BodyContentSinglePart, BodyStructure, ContentEncoding, SectionPath};
use async_imap::types::NameAttribute;
use async_imap::types::Flag;
use std::collections::{BTreeMap, HashMap};

use futures::TryStreamExt;
use jiff::{Timestamp, ToSpan, ZonedDateTime};
use tokio::sync::Mutex;

use crate::backend::{BackendError, MailBackend, Overview, Page, Result, Text};
use crate::credentials::Credentials;
use crate::imap::{self, ImapSession};
use crate::mime;
use crate::model::{Account, Attachment, Email, Folder};
use crate::provider;
use crate::dates;

/// De la parte de texto de cada mensaje se descargan como mucho estos bytes.
/// Los adjuntos no dependen de esto: se leen de BODYSTRUCTURE.
const TEXT_CAP: u32 = 64 * 1024;
/// Tope del texto cuando se pide entero, para no bajar decenas de MB por un newsletter enorme.
const FULL_TEXT_CAP: u32 = 4 * 1024 * 1024;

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
    fn walk(s: &BodyStructure<'_>, out: &mut Vec<Attachment>) {
        match s {
            BodyStructure::Multipart { bodies, .. } => bodies.iter().for_each(|b| walk(b, out)),
            BodyStructure::Basic { common, other, .. } | BodyStructure::Text { common, other, .. } | BodyStructure::Message { common, other, .. } => {
                out.extend(attachment_of(common, other));
            }
        }
    }
    let mut out = Vec::new();
    walk(structure, &mut out);
    out
}

fn attachment_of(common: &BodyContentCommon<'_>, other: &BodyContentSinglePart<'_>) -> Option<Attachment> {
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
    Some(Attachment { name: mime::decode_mime_words(&name.unwrap_or_else(|| "adjunto".into())), size: mime::human_size(bytes) })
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

pub struct ImapBackend {
    address: String,
    session: Mutex<ImapSession>,
    remotes: Vec<Remote>,
}

impl ImapBackend {
    pub async fn connect(creds: &Credentials) -> Result<Self> {
        let provider = provider::detect(&creds.address).ok_or_else(|| BackendError(format!("{}: proveedor no soportado", creds.address)))?;
        let mut session = imap::login(provider, &creds.address, &creds.password).await.map_err(be)?;
        let remotes = discover(&mut session).await?;
        Ok(Self { address: creds.address.clone(), session: Mutex::new(session), remotes })
    }

    pub fn remotes(&self) -> &[Remote] {
        &self.remotes
    }

    /// Cuántos mensajes hay en una carpeta del servidor.
    pub async fn message_count(&self, remote: &str) -> Result<u32> {
        let mut s = self.session.lock().await;
        Ok(s.status(remote, "(MESSAGES)").await.map_err(be)?.exists)
    }

    fn remote_of(&self, folder: Folder) -> Option<&str> {
        self.remotes.iter().find(|r| r.folder == Some(folder)).map(|r| r.name.as_str())
    }
}

async fn discover(session: &mut ImapSession) -> Result<Vec<Remote>> {
    let names: Vec<_> = session.list(Some(""), Some("*")).await.map_err(be)?.try_collect().await.map_err(be)?;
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
    Ok(remotes)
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

/// Carga una página de mensajes de una carpeta (los `skip` más recientes se saltan) en dos fases:
///
/// 1. Cabeceras, marcas, fecha y estructura MIME de todos (barato).
/// 2. Solo la parte de texto de cada uno (`BODY[1]`, `BODY[1.1]`…), agrupando los
///    mensajes que tienen la misma ruta para no hacer una petición por mensaje.
///
/// Pedir el mensaje entero (`BODY[]`) es mucho más lento: Gmail tiene que
/// ensamblarlo, adjuntos incluidos, aunque solo se descarguen los primeros bytes.
async fn fetch_page(session: &mut ImapSession, remote: &str, folder: Folder, skip: u32, take: u32, account: &str) -> Result<Page> {
    let mailbox = session.examine(remote).await.map_err(be)?;
    let total = mailbox.exists;
    if skip >= total || take == 0 {
        return Ok(Page { emails: vec![], total });
    }
    // Los números de secuencia crecen con la antigüedad: el más reciente es `total`.
    let last = total - skip;
    let first = last.saturating_sub(take - 1).max(1);
    let query = "(UID FLAGS INTERNALDATE BODYSTRUCTURE BODY.PEEK[HEADER])";
    let fetched: Vec<_> = session.fetch(format!("{first}:{last}"), query).await.map_err(be)?.try_collect().await.map_err(be)?;

    let items: Vec<Item> = fetched
        .iter()
        .filter_map(|f| {
            let uid = f.uid?;
            let head = mime::parse_headers(f.header().unwrap_or_default());
            let flags: Vec<_> = f.flags().collect();
            Some(Item {
                uid,
                received_at: f
                    .internal_date()
                    .and_then(|d| Timestamp::from_second(d.timestamp()).ok())
                    .or_else(|| head.sent_at.and_then(|s| Timestamp::from_second(s).ok()))
                    .unwrap_or(Timestamp::UNIX_EPOCH),
                head,
                unread: !flags.contains(&Flag::Seen),
                starred: flags.contains(&Flag::Flagged),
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
                folder,
                uid: item.uid,
                from: if from.is_empty() { "(sin destinatario)".into() } else { from },
                addr,
                to: if h.to_addr.is_empty() { account.to_string() } else { h.to_addr },
                subject: h.subject,
                preview,
                received_at: item.received_at,
                unread: item.unread,
                starred: item.starred,
                labels: vec![],
                attachments: item.attachments,
                newsletter: h.newsletter,
                body,
                partial: truncated.get(&item.uid).copied(),
            }
        })
        .collect();
    Ok(Page { emails, total })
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
        let mut session = self.session.lock().await;
        let total = session.examine("INBOX").await.map_err(be)?.exists;
        let activity = inbox_activity(&mut session, &now).await?;
        Ok(Overview { now, activity, total_mails: total, newsletters: None })
    }

    async fn folders(&self) -> Result<Vec<Folder>> {
        let wanted = [Folder::Inbox, Folder::Sent, Folder::Drafts, Folder::Spam, Folder::Trash, Folder::Archive];
        Ok(wanted.into_iter().filter(|&f| self.remote_of(f).is_some()).collect())
    }

    async fn emails(&self, folder: Folder, skip: u32, take: u32) -> Result<Page> {
        let remote = self.remote_of(folder).ok_or_else(|| BackendError(format!("{} no existe en esta cuenta", folder.name())))?;
        let mut session = self.session.lock().await;
        fetch_page(&mut session, remote, folder, skip, take, &self.address).await
    }

    async fn full_text(&self, folder: Folder, uid: u32) -> Result<Text> {
        let remote = self.remote_of(folder).ok_or_else(|| BackendError(format!("{} no existe en esta cuenta", folder.name())))?;
        let mut session = self.session.lock().await;
        session.examine(remote).await.map_err(be)?;

        let structure: Vec<_> = session.uid_fetch(uid.to_string(), "(UID BODYSTRUCTURE)").await.map_err(be)?.try_collect().await.map_err(be)?;
        let part = structure
            .first()
            .and_then(|f| f.bodystructure())
            .and_then(pick_text_part)
            .ok_or_else(|| BackendError("el mensaje no tiene parte de texto".into()))?;

        let section = part.path.iter().map(u32::to_string).collect::<Vec<_>>().join(".");
        let query = format!("(UID BODY.PEEK[{section}]<0.{FULL_TEXT_CAP}>)");
        let fetched: Vec<_> = session.uid_fetch(uid.to_string(), query).await.map_err(be)?.try_collect().await.map_err(be)?;
        let wanted = SectionPath::Part(part.path.clone(), None);
        let bytes = fetched
            .iter()
            .find_map(|f| f.section(&wanted))
            .ok_or_else(|| BackendError("el servidor no devolvió el texto (¿se borró el mensaje?)".into()))?;
        let (body, preview) = mime::text_to_body(&mime::decode_text_part(bytes, part.html, part.charset.as_deref(), part.encoding));
        Ok(Text { body, preview })
    }

    async fn close(self) {
        let _ = self.session.into_inner().logout().await;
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
                                let text = result.expect("texto completo");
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
            println!("sin leer: {}   con adjuntos: {}   newsletters: {}   cortados: {}   duplicados: {dup}", count(&|x| x.unread), count(&|x| !x.attachments.is_empty()), count(&|x| x.newsletter), count(&|x| x.partial.is_some()));
            println!("remitente vacío: {}   sin asunto: {}   ilegibles: {}   sin texto: {}", count(&|x| x.from.is_empty()), count(&|x| x.subject == "(sin asunto)"), count(&|x| x.subject == "(mensaje ilegible)"), count(&|x| matches!(x.body.as_slice(), [Block::Text(t)] if t == "(sin texto)")));
            println!("actividad 14 días: {:?} (suma {})   total en bandeja: {}", o.activity, o.activity.iter().sum::<u32>(), o.total_mails);
            assert!(!e.is_empty());
            assert_eq!(dup, 0, "hay correos repetidos entre trozos");
            assert_eq!(count(&|x| x.subject == "(mensaje ilegible)"), 0, "hay mensajes que mail-parser no pudo leer");
        }
    }

    #[test]
    fn search_dates_use_english_month_abbreviations() {
        assert_eq!(search_date(date(2026, 12, 7)), "7-Dec-2026");
        assert_eq!(search_date(date(2026, 1, 31)), "31-Jan-2026");
    }
}
