//! La frontera entre la interfaz y el correo.
//!
//! La interfaz solo conoce el trait [`MailBackend`] y los tipos de
//! [`crate::model`]. Que detrás haya IMAP, la Gmail API o datos de prueba no
//! le importa.

use std::fmt;
use std::path::PathBuf;

use jiff::ZonedDateTime;
use tokio::sync::mpsc::UnboundedSender;

use crate::model::{Account, Block, Email, Folder};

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
}

/// Todo de golpe, para cuando no hace falta cargar poco a poco (pruebas de la interfaz).
/// Sin límite: solo sirve para fuentes pequeñas, como los datos de prueba.
pub struct Mailbox {
    pub account: Account,
    pub emails: Vec<Email>,
    pub overview: Overview,
}

pub async fn load(backend: &impl MailBackend) -> Result<Mailbox> {
    const PAGE: u32 = 100;
    let account = backend.account().await?;
    let overview = backend.overview().await?;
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
    Ok(Mailbox { account, emails, overview })
}

/// Carga desde código síncrono (la interfaz con datos de prueba y sus pruebas).
pub fn load_blocking(backend: &impl MailBackend) -> std::io::Result<Mailbox> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(load(backend)).map_err(std::io::Error::other)
}
