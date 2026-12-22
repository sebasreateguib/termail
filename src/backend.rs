//! La frontera entre la interfaz y el correo.
//!
//! La interfaz solo conoce el trait [`MailBackend`] y los tipos de
//! [`crate::model`]. Que detrás haya IMAP, la Gmail API o datos de prueba no
//! le importa.

use std::fmt;
use std::path::PathBuf;

use jiff::ZonedDateTime;
use tokio::sync::mpsc::UnboundedSender;

use crate::model::{Account, Block, Email, Folder, Newsletter};

#[derive(Debug)]
pub struct BackendError(pub String);

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BackendError {}

pub type Result<T> = std::result::Result<T, BackendError>;

/// Una marca de un mensaje que el usuario puede poner o quitar.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mark {
    /// Leído.
    Seen,
    /// Destacado (en Gmail, la estrella).
    Flagged,
}

/// Un correo para enviar o guardar como borrador.
#[derive(Clone, Debug, Default)]
pub struct Outgoing {
    /// Una o varias direcciones separadas por comas.
    pub to: String,
    pub subject: String,
    pub body: String,
    /// El `Message-ID` (sin `<>`) del correo al que responde, si es una respuesta.
    pub in_reply_to: Option<String>,
    pub attachments: Vec<Attached>,
    /// El uid en Borradores del borrador que este correo sustituye. Se borra del
    /// servidor cuando el correo se envía o se guarda de nuevo.
    pub replaces_draft: Option<u32>,
    /// El `Message-ID` (sin `<>`) con el que sale. La copia local en Enviados lleva el
    /// mismo: así se reconoce cuando llega la del servidor. Si falta, se pone uno.
    pub message_id: Option<String>,
}

/// Un adjunto de un correo que se va a enviar.
#[derive(Clone, Debug, PartialEq)]
pub struct Attached {
    pub name: String,
    /// Para mostrarlo: "1.2 MB".
    pub size: String,
    /// Lo que pesa, si se sabe (los archivos; de las partes del servidor, no).
    pub bytes: u64,
    pub source: Source,
}

/// De dónde salen los bytes de un adjunto. Se leen al enviar, no al adjuntar.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// Un archivo del equipo (ruta absoluta).
    File(PathBuf),
    /// Una parte de un mensaje del servidor: los adjuntos del correo que se reenvía,
    /// o los de un borrador guardado.
    Part { folder: Folder, uid: u32, part: Vec<u32> },
}

/// Lo que ofrece una fuente de correo.
///
/// Está pensado para cargar poco a poco: la interfaz pide primero lo más reciente
/// y el resto después, sin esperar a tenerlo todo.
///
/// Leer nunca cambia nada en el servidor. Solo cambian algo `set_mark`, `move_to`,
/// `send`, `save_draft` y `delete_draft`, y solo porque el usuario lo pidió.
pub trait MailBackend {
    async fn account(&self) -> Result<Account>;
    /// Cifras para la pantalla de inicio y el resumen.
    async fn overview(&self) -> Result<Overview>;
    /// Las carpetas de termail que existen en esta cuenta, en el orden en que
    /// conviene cargarlas (la bandeja de entrada primero).
    async fn folders(&self) -> Result<Vec<Folder>>;
    /// Correos de una carpeta, del más reciente al más antiguo: se saltan los `skip`
    /// primeros (los ya cargados) y se devuelven hasta `take`.
    async fn emails(&self, folder: Folder, skip: u32, take: u32) -> Result<Page>;
    /// El texto entero de un mensaje (`emails` puede traer solo el principio).
    async fn full_text(&self, folder: Folder, uid: u32) -> Result<Text>;
    /// Qué mensajes hay ahora en una carpeta y con qué marcas, sin descargarlos: los
    /// `limit` más recientes y, si `oldest` es más antiguo, todos desde ese uid.
    async fn state(&self, folder: Folder, limit: u32, oldest: Option<u32>) -> Result<FolderState>;
    /// Los correos de una carpeta con esos uid. Los que ya no existan no vienen.
    async fn emails_by_uid(&self, folder: Folder, uids: &[u32]) -> Result<Vec<Email>>;
    /// Vigila la bandeja en segundo plano y avisa por `news` cada vez que algo cambia
    /// en ella. Puede avisar de más. Si la fuente no sabe avisar, no hace nada.
    fn watch(&self, news: UnboundedSender<()>);
    /// Pone (`on`) o quita una marca a unos mensajes de una carpeta.
    async fn set_mark(&self, folder: Folder, uids: &[u32], mark: Mark, on: bool) -> Result<()>;
    /// Mueve unos mensajes a otra carpeta. Devuelve los pares (uid viejo, uid nuevo)
    /// que diga el servidor; puede que no diga todos, o ninguno.
    async fn move_to(&self, from: Folder, uids: &[u32], to: Folder) -> Result<Vec<(u32, u32)>>;
    /// Envía el correo y, si sustituía a un borrador, lo borra.
    async fn send(&self, message: &Outgoing) -> Result<()>;
    /// Guarda el correo en Borradores (y borra el borrador al que sustituye).
    /// Devuelve su uid, o 0 si el servidor no lo dice.
    async fn save_draft(&self, message: &Outgoing) -> Result<u32>;
    /// Borra para siempre un borrador.
    async fn delete_draft(&self, uid: u32) -> Result<()>;
    /// Cierra la sesión.
    async fn close(self);
}

#[derive(Debug)]
pub struct Page {
    pub emails: Vec<Email>,
    /// Cuántos correos hay en total en la carpeta.
    pub total: u32,
}

/// Las marcas de un mensaje en el servidor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MessageState {
    pub uid: u32,
    pub unread: bool,
    pub starred: bool,
}

/// Una foto de una carpeta del servidor.
#[derive(Clone, Debug)]
pub struct FolderState {
    pub messages: Vec<MessageState>,
    /// `messages` tiene todos los que hay con este uid o uno mayor: si falta alguno, es
    /// que ya no está en la carpeta. De los anteriores no se sabe nada.
    pub floor: u32,
    /// Cuántos correos hay en total en la carpeta.
    pub total: u32,
}

#[derive(Debug)]
pub struct Text {
    pub body: Vec<Block>,
    pub preview: String,
}

#[derive(Debug)]
pub struct Overview {
    /// La hora actual, en la zona horaria del usuario.
    pub now: ZonedDateTime,
    /// Correos recibidos en la bandeja cada uno de los últimos 14 días (el último es hoy).
    pub activity: [u32; 14],
    /// Cuántos correos hay en la bandeja de entrada.
    pub total_mails: u32,
    /// Las newsletters, si el backend ya las sabe. Si no (`None`), se agrupan los
    /// correos cargados. Cuando exista la caché local, siempre las dará ella.
    pub newsletters: Option<Vec<Newsletter>>,
}

/// Todo de golpe, para cuando no hace falta cargar poco a poco (pruebas de la interfaz).
/// Sin límite: solo sirve para fuentes pequeñas, como los datos de prueba.
pub struct Mailbox {
    pub account: Account,
    pub emails: Vec<Email>,
    pub newsletters: Vec<Newsletter>,
    pub overview: Overview,
}

pub async fn load(backend: &impl MailBackend) -> Result<Mailbox> {
    const PAGE: u32 = 100;
    let account = backend.account().await?;
    let mut overview = backend.overview().await?;
    let mut emails = Vec::new();
    for folder in backend.folders().await? {
        let mut skip = 0;
        loop {
            let page = backend.emails(folder, skip, PAGE).await?;
            let got = page.emails.len() as u32;
            emails.extend(page.emails);
            skip += got;
            if got == 0 || skip >= page.total {
                break;
            }
        }
    }
    let newsletters = overview.newsletters.take().unwrap_or_else(|| newsletters_from(&emails));
    Ok(Mailbox { account, emails, newsletters, overview })
}

/// Carga desde código síncrono (la interfaz con datos de prueba y sus pruebas).
pub fn load_blocking(backend: &impl MailBackend) -> std::io::Result<Mailbox> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(load(backend)).map_err(std::io::Error::other)
}

/// Agrupa por remitente los correos de listas de correo de la bandeja.
///
/// Solo cuenta los correos ya cargados, no todo el buzón. Cuando exista la caché
/// local, esto será una consulta sobre todos.
pub fn newsletters_from(emails: &[Email]) -> Vec<Newsletter> {
    use std::collections::HashMap;

    use crate::model::{Folder, SubStatus};

    // dirección → (nombre, instantes de llegada)
    let mut senders: HashMap<&str, (&str, Vec<jiff::Timestamp>)> = HashMap::new();
    for e in emails.iter().filter(|e| e.newsletter && e.folder == Folder::Inbox && !e.addr.is_empty()) {
        senders.entry(&e.addr).or_insert((&e.from, vec![])).1.push(e.received_at);
    }
    let mut out: Vec<Newsletter> = senders
        .into_iter()
        .map(|(addr, (name, times))| Newsletter {
            name: name.to_string(),
            addr: addr.to_string(),
            count: times.len() as u32,
            frequency: frequency(&times),
            status: SubStatus::Subscribed,
            marked: false,
        })
        .collect();
    out.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    out
}

/// Cada cuánto escribe un remitente, según el tiempo medio entre sus correos.
fn frequency(times: &[jiff::Timestamp]) -> String {
    if times.len() < 3 {
        return "ocasional".into();
    }
    let first = times.iter().min().expect("no vacío").as_second();
    let last = times.iter().max().expect("no vacío").as_second();
    let gap_days = (last - first) as f64 / 86_400.0 / (times.len() - 1) as f64;
    match gap_days {
        g if g <= 0.5 => "varias al día",
        g if g <= 1.5 => "diaria",
        g if g <= 10.0 => "semanal",
        g if g <= 45.0 => "mensual",
        _ => "ocasional",
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Email, Folder};
    use jiff::civil::date;
    use jiff::tz::Offset;
    use jiff::Timestamp;

    fn mail(addr: &str, name: &str, day: i8, newsletter: bool, folder: Folder) -> Email {
        Email {
            id: 0,
            folder,
            uid: 0,
            from: name.into(),
            addr: addr.into(),
            to: "yo@gmail.com".into(),
            subject: "x".into(),
            preview: String::new(),
            received_at: date(2026, 12, day).at(9, 0, 0, 0).to_zoned_datetime(Offset::constant(-5).to_time_zone()).unwrap().timestamp(),
            unread: false,
            starred: false,
            labels: vec![],
            attachments: vec![],
            newsletter,
            body: vec![],
            partial: None,
            message_id: None,
            in_reply_to: None,
        }
    }

    #[test]
    fn groups_newsletters_by_sender_and_ignores_the_rest() {
        let emails = vec![
            mail("a@x.com", "A", 1, true, Folder::Inbox),
            mail("a@x.com", "A", 3, true, Folder::Inbox),
            mail("a@x.com", "A", 5, true, Folder::Inbox),
            mail("b@x.com", "B", 2, true, Folder::Inbox),
            mail("c@x.com", "C", 2, false, Folder::Inbox),
            mail("d@x.com", "D", 2, true, Folder::Trash),
        ];
        let n = newsletters_from(&emails);
        assert_eq!(n.iter().map(|n| (n.addr.as_str(), n.count)).collect::<Vec<_>>(), vec![("a@x.com", 3), ("b@x.com", 1)]);
        // Días 1, 3 y 5: un correo cada 2 días de media.
        assert_eq!(n[0].frequency, "semanal");
    }

    #[test]
    fn frequency_buckets() {
        let t = |days: &[f64]| -> Vec<Timestamp> { days.iter().map(|d| Timestamp::from_second(1_800_000_000 + (d * 86_400.0) as i64).unwrap()).collect() };
        assert_eq!(frequency(&t(&[0.0, 1.0])), "ocasional");
        assert_eq!(frequency(&t(&[0.0, 0.2, 0.4, 0.6])), "varias al día");
        assert_eq!(frequency(&t(&[0.0, 1.0, 2.0, 3.0])), "diaria");
        assert_eq!(frequency(&t(&[0.0, 7.0, 14.0])), "semanal");
        assert_eq!(frequency(&t(&[0.0, 30.0, 60.0])), "mensual");
        assert_eq!(frequency(&t(&[0.0, 100.0, 200.0])), "ocasional");
    }
}
