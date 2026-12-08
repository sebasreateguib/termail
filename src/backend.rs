//! La frontera entre la interfaz y el correo.
//!
//! La interfaz solo conoce el trait [`MailBackend`] y los tipos de
//! [`crate::model`]. Que detrás haya IMAP, la Gmail API o datos de prueba no
//! le importa.

use std::fmt;

use jiff::ZonedDateTime;

use crate::model::{Account, Email, Newsletter};

#[derive(Debug)]
pub struct BackendError(pub String);

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BackendError {}

pub type Result<T> = std::result::Result<T, BackendError>;

/// Lo que ofrece una fuente de correo.
///
/// Por ahora es solo lectura y entrega todo de golpe, que es lo que necesita el
/// prototipo. Crecerá con el backend IMAP: cabeceras por carpeta, cuerpo bajo
/// demanda, marcas de leído, envío…
pub trait MailBackend {
    async fn account(&self) -> Result<Account>;
    async fn emails(&self) -> Result<Vec<Email>>;
    /// Cifras para la pantalla de inicio y el resumen.
    async fn overview(&self) -> Result<Overview>;
    /// Provisional: con la caché local las newsletters se calcularán con una
    /// consulta y esto saldrá del trait. Hoy se agrupan los correos ya cargados.
    async fn newsletters(&self, emails: &[Email], now: &ZonedDateTime) -> Result<Vec<Newsletter>>;
}

pub struct Overview {
    /// La hora actual, en la zona horaria del usuario.
    pub now: ZonedDateTime,
    /// Correos recibidos en la bandeja cada uno de los últimos 14 días (el último es hoy).
    pub activity: [u32; 14],
    /// Cuántos correos hay en la bandeja de entrada.
    pub total_mails: u32,
}

/// Todo lo que necesita la interfaz para arrancar.
pub struct Mailbox {
    pub account: Account,
    pub emails: Vec<Email>,
    pub newsletters: Vec<Newsletter>,
    pub overview: Overview,
}

pub async fn load(backend: &impl MailBackend) -> Result<Mailbox> {
    let account = backend.account().await?;
    let emails = backend.emails().await?;
    let overview = backend.overview().await?;
    let newsletters = backend.newsletters(&emails, &overview.now).await?;
    Ok(Mailbox { account, emails, newsletters, overview })
}

/// Carga desde código síncrono. Es un puente temporal: cuando la interfaz
/// hable con el backend por canales (con tokio de verdad), desaparece.
pub fn load_blocking(backend: &impl MailBackend) -> std::io::Result<Mailbox> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(load(backend)).map_err(std::io::Error::other)
}
