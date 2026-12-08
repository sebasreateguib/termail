//! Conexión IMAP con TLS (puerto 993) y autenticación con contraseña.

use std::fmt;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use async_imap::{Client, Session};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{self, ClientConfig, RootCertStore};

use crate::provider::Provider;

pub type Stream = TlsStream<TcpStream>;
pub type ImapSession = Session<Stream>;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Por qué no se pudo abrir la sesión.
#[derive(Debug)]
pub enum ConnectError {
    /// No hubo conexión (red caída, TLS, tiempo agotado…).
    Network(String),
    /// El servidor rechazó la contraseña.
    BadPassword,
    /// Google exige una contraseña de aplicación y se envió la normal.
    NeedsAppPassword,
    /// Cualquier otra respuesta inesperada del servidor.
    Server(String),
}

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(e) => write!(f, "no se pudo conectar con el servidor: {e}"),
            Self::BadPassword => f.write_str("el servidor rechazó el usuario o la contraseña"),
            Self::NeedsAppPassword => f.write_str("el servidor pide una contraseña de aplicación, no la contraseña normal de la cuenta"),
            Self::Server(e) => write!(f, "respuesta inesperada del servidor: {e}"),
        }
    }
}

impl From<io::Error> for ConnectError {
    fn from(e: io::Error) -> Self {
        Self::Network(e.to_string())
    }
}

/// Traduce el rechazo (`NO ...`) que manda el servidor al iniciar sesión.
fn classify_rejection(message: &str) -> ConnectError {
    let m = message.to_ascii_lowercase();
    if m.contains("application-specific password") || m.contains("app password") {
        ConnectError::NeedsAppPassword
    } else if m.contains("authenticationfailed") || m.contains("invalid credentials") || m.contains("authentication failed") {
        ConnectError::BadPassword
    } else {
        ConnectError::Server(message.to_string())
    }
}

impl From<async_imap::error::Error> for ConnectError {
    fn from(e: async_imap::error::Error) -> Self {
        use async_imap::error::Error as E;
        match e {
            E::No(msg) => classify_rejection(&msg),
            E::Io(e) => Self::Network(e.to_string()),
            E::ConnectionLost => Self::Network("la conexión se cortó".into()),
            other => Self::Server(other.to_string()),
        }
    }
}

fn tls_config() -> io::Result<Arc<ClientConfig>> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    // El proveedor criptográfico se indica a mano: en el árbol de dependencias
    // hay dos (ring y aws-lc-rs) y rustls no sabe elegir solo.
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Abre la conexión TLS y lee el saludo del servidor. Sin autenticar todavía.
pub async fn connect(provider: &Provider) -> Result<Client<Stream>, ConnectError> {
    let open = async {
        let tcp = TcpStream::connect((provider.imap_host, provider.imap_port)).await?;
        let name = ServerName::try_from(provider.imap_host.to_string()).map_err(io::Error::other)?;
        let tls = TlsConnector::from(tls_config()?).connect(name, tcp).await?;
        let mut client = Client::new(tls);
        client
            .read_response()
            .await?
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "el servidor cerró la conexión sin saludar"))?;
        Ok::<_, io::Error>(client)
    };
    match timeout(CONNECT_TIMEOUT, open).await {
        Ok(client) => Ok(client?),
        Err(_) => Err(ConnectError::Network("se agotó el tiempo de espera".into())),
    }
}

pub async fn login(provider: &Provider, address: &str, password: &str) -> Result<ImapSession, ConnectError> {
    let client = connect(provider).await?;
    client.login(address, password).await.map_err(|(e, _client)| e.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::GMAIL;

    #[test]
    fn gmail_rejections_are_classified() {
        assert!(matches!(classify_rejection("[AUTHENTICATIONFAILED] Invalid credentials (Failure)"), ConnectError::BadPassword));
        assert!(matches!(
            classify_rejection("[ALERT] Application-specific password required: https://support.google.com/accounts/answer/185833 (Failure)"),
            ConnectError::NeedsAppPassword
        ));
        assert!(matches!(classify_rejection("Too many login attempts"), ConnectError::Server(_)));
    }

    #[test]
    fn tls_config_builds() {
        assert!(tls_config().is_ok());
    }

    /// Necesita red: comprueba que el certificado de Gmail se valida contra las
    /// raíces incluidas y que el servidor saluda. No envía ninguna credencial.
    /// Se ejecuta con `cargo test -- --ignored`.
    #[tokio::test]
    #[ignore = "usa la red"]
    async fn gmail_tls_handshake_and_greeting() {
        let client = connect(&GMAIL).await.expect("conexión TLS con imap.gmail.com");
        drop(client);
    }
}
