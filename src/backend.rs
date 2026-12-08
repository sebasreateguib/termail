//! La frontera entre la interfaz y el correo.
//!
//! La interfaz solo conoce el trait [`MailBackend`] y los tipos de
//! [`crate::model`]. Que detrás haya IMAP, la Gmail API o datos de prueba no
//! le importa.

use std::fmt;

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
    /// Provisional: con la caché local las newsletters se calcularán a partir
    /// de los correos (cabecera `List-Unsubscribe`) y esto saldrá del trait.
    async fn newsletters(&self) -> Result<Vec<Newsletter>>;
}

/// Todo lo que necesita la interfaz para arrancar.
pub struct Mailbox {
    pub account: Account,
    pub emails: Vec<Email>,
    pub newsletters: Vec<Newsletter>,
}

pub async fn load(backend: &impl MailBackend) -> Result<Mailbox> {
    Ok(Mailbox {
        account: backend.account().await?,
        emails: backend.emails().await?,
        newsletters: backend.newsletters().await?,
    })
}

/// Carga desde código síncrono. Es un puente temporal: cuando la interfaz
/// hable con el backend por canales (con tokio de verdad), desaparece.
pub fn load_blocking(backend: &impl MailBackend) -> std::io::Result<Mailbox> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(load(backend)).map_err(std::io::Error::other)
}
