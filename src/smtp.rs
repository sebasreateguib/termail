//! Envío por SMTP (con TLS directo, puerto 465) y la misma contraseña de aplicación
//! que IMAP.
//!
//! Gmail guarda solo una copia en «Enviados» de todo lo que se manda por SMTP, así
//! que aquí no se añade a mano (saldría repetida).

use std::time::Duration;

use lettre::message::header::ContentType;
use lettre::message::Mailbox;
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

use crate::backend::Outgoing;
use crate::provider::Provider;

const SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// Las direcciones del campo «Para» (separadas por comas o punto y coma).
/// `Err` con un mensaje para el usuario si alguna no es válida o no hay ninguna.
pub fn recipients(to: &str) -> Result<Vec<Mailbox>, String> {
    let list: Vec<Mailbox> = to
        .split([',', ';'])
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .map(|a| a.parse::<Mailbox>().map_err(|_| format!("«{a}» no es una dirección válida")))
        .collect::<Result<_, _>>()?;
    if list.is_empty() {
        return Err("falta el destinatario".into());
    }
    Ok(list)
}

/// El mensaje tal como sale: texto plano en UTF-8 y, si es una respuesta, con las
/// cabeceras que lo meten en el mismo hilo.
pub fn build(from: &str, m: &Outgoing) -> Result<Message, String> {
    let from: Mailbox = from.parse().map_err(|_| format!("«{from}» no es una dirección válida"))?;
    let mut builder = Message::builder().from(from).subject(m.subject.trim());
    for to in recipients(&m.to)? {
        builder = builder.to(to);
    }
    if let Some(id) = &m.in_reply_to {
        builder = builder.in_reply_to(format!("<{id}>")).references(format!("<{id}>"));
    }
    builder.header(ContentType::TEXT_PLAIN).body(m.body.clone()).map_err(|e| e.to_string())
}

pub async fn send(provider: &Provider, address: &str, password: &str, m: &Outgoing) -> Result<(), String> {
    let message = build(address, m)?;
    let mailer = AsyncSmtpTransport::<Tokio1Executor>::relay(provider.smtp_host)
        .map_err(|e| e.to_string())?
        .port(provider.smtp_port)
        .credentials(Credentials::new(address.to_string(), password.to_string()))
        .timeout(Some(SEND_TIMEOUT))
        .build();
    mailer.send(message).await.map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outgoing(to: &str, in_reply_to: Option<&str>) -> Outgoing {
        Outgoing { to: to.into(), subject: "Re: Revisión del diseño".into(), body: "¡Perfecto, nos vemos el jueves!".into(), in_reply_to: in_reply_to.map(str::to_string) }
    }

    #[test]
    fn recipients_are_split_and_checked() {
        let r = recipients(" ana@x.com, Luis Pérez <luis@y.pe>; ").unwrap();
        assert_eq!(r.iter().map(|m| m.email.to_string()).collect::<Vec<_>>(), vec!["ana@x.com", "luis@y.pe"]);
        assert_eq!(recipients(" , ").unwrap_err(), "falta el destinatario");
        assert_eq!(recipients("ana@x.com, no es correo").unwrap_err(), "«no es correo» no es una dirección válida");
    }

    #[test]
    fn a_reply_carries_the_threading_headers() {
        let raw = String::from_utf8(build("yo@gmail.com", &outgoing("lucia@estudionorte.pe", Some("CAF3x9@mail.gmail.com"))).unwrap().formatted()).unwrap();
        assert!(raw.contains("In-Reply-To: <CAF3x9@mail.gmail.com>"), "{raw}");
        assert!(raw.contains("References: <CAF3x9@mail.gmail.com>"), "{raw}");
        assert!(raw.contains("To: lucia@estudionorte.pe"), "{raw}");
        assert!(raw.contains("From: yo@gmail.com"), "{raw}");
        assert!(raw.contains("Content-Type: text/plain; charset=utf-8"), "{raw}");
    }

    #[test]
    fn a_new_message_has_no_threading_headers() {
        let raw = String::from_utf8(build("yo@gmail.com", &outgoing("a@x.com, b@y.com", None)).unwrap().formatted()).unwrap();
        assert!(!raw.contains("In-Reply-To") && !raw.contains("References"), "{raw}");
        assert!(raw.contains("To: a@x.com, b@y.com"), "{raw}");
    }
}
