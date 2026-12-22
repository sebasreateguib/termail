//! La frontera entre la interfaz y el correo.
//!
//! La interfaz solo conoce el trait [`MailBackend`] y los tipos de
//! [`crate::model`]. Que detrás haya IMAP, la Gmail API o datos de prueba no
//! le importa.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;

use jiff::ZonedDateTime;
use tokio::sync::mpsc::UnboundedSender;

use crate::model::{Account, Block, Email, Folder, Tab};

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
    /// El texto entero de un mensaje (`emails_by_uid` puede traer solo el principio).
    async fn full_text(&self, folder: Folder, uid: u32) -> Result<Text>;
    /// Los bytes de un adjunto, ya decodificados. `part` es [`crate::model::Attachment::part`].
    async fn attachment(&self, folder: Folder, uid: u32, part: &[u32]) -> Result<Vec<u8>>;
    /// Qué mensajes conviene tener de una carpeta (unos `limit`, los más recientes; en la
    /// bandeja se reparten entre las pestañas) y, además, cuáles de `known` siguen en
    /// ella. Con sus marcas, pero sin descargarlos.
    async fn state(&self, folder: Folder, limit: u32, known: &[u32]) -> Result<FolderState>;
    /// Los correos de una carpeta con esos uid. Los que ya no existan no vienen.
    /// La pestaña no la traen: la dice `state`.
    async fn emails_by_uid(&self, folder: Folder, uids: &[u32]) -> Result<Vec<Email>>;
    /// Las carpetas en las que se busca, en el orden en que conviene descargarlas.
    fn searchable(&self) -> Vec<Folder>;
    /// Como `state`, pero de todos los mensajes de la carpeta.
    async fn inventory(&self, folder: Folder) -> Result<FolderState>;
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

/// Las marcas de un mensaje en el servidor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MessageState {
    pub uid: u32,
    pub unread: bool,
    pub starred: bool,
    /// Solo cuenta en la bandeja de entrada.
    pub tab: Tab,
}

/// Una foto de una carpeta del servidor.
#[derive(Clone, Debug)]
pub struct FolderState {
    pub messages: Vec<MessageState>,
    /// Cuántos correos hay en total en la carpeta.
    pub total: u32,
    /// El UIDVALIDITY de la carpeta (0 si no se sabe). Si cambia, los uid de antes ya no
    /// valen: el servidor la numeró de nuevo.
    pub validity: u32,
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
    let account = backend.account().await?;
    let overview = backend.overview().await?;
    let mut emails = Vec::new();
    for folder in backend.folders().await? {
        let state = backend.state(folder, u32::MAX, &[]).await?;
        let uids: Vec<u32> = state.messages.iter().map(|m| m.uid).collect();
        let mut loaded = backend.emails_by_uid(folder, &uids).await?;
        set_tabs(&mut loaded, &state.messages);
        emails.extend(loaded);
    }
    Ok(Mailbox { account, emails, overview })
}

/// Pone a cada correo la pestaña que dice el servidor.
pub fn set_tabs(emails: &mut [Email], messages: &[MessageState]) {
    let tabs: HashMap<u32, Tab> = messages.iter().map(|m| (m.uid, m.tab)).collect();
    for e in emails {
        e.tab = tabs.get(&e.uid).copied().unwrap_or_default();
    }
}

/// Carga desde código síncrono (la interfaz con datos de prueba y sus pruebas).
pub fn load_blocking(backend: &impl MailBackend) -> std::io::Result<Mailbox> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(load(backend)).map_err(std::io::Error::other)
}
