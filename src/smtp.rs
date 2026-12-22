//! Envío por SMTP (con TLS directo, puerto 465) y la misma contraseña de aplicación
//! que IMAP.
//!
//! Gmail guarda solo una copia en «Enviados» de todo lo que se manda por SMTP, así
//! que aquí no se añade a mano (saldría repetida).

use std::time::Duration;

use lettre::message::header::ContentType;
use lettre::message::{Attachment, Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::address::Envelope;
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

/// Los bytes de un adjunto, ya leídos (de un archivo o del servidor).
#[derive(Debug)]
pub struct Payload {
    pub name: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

/// Gmail no acepta correos con más de 25 MB de adjuntos.
pub const MAX_ATTACHMENTS: u64 = 25 * 1024 * 1024;

/// Qué tipo de archivo es, por su extensión (`application/octet-stream` si no se sabe).
pub fn content_type_of(name: &str) -> String {
    mime_guess::from_path(name).first_or_octet_stream().essence_str().to_string()
}

/// Un `Message-ID` nuevo (sin `<>`), con el dominio de la cuenta. Sirve para
/// encontrar un borrador en el servidor después de guardarlo.
pub fn new_message_id(from: &str) -> String {
    let domain = from.rsplit_once('@').map_or("termail.invalid", |(_, d)| d);
    format!("termail.{}@{domain}", jiff::Timestamp::now().as_nanosecond())
}

/// El mensaje tal como sale: texto plano en UTF-8, con los adjuntos detrás y, si
/// es una respuesta, con las cabeceras que lo meten en el mismo hilo.
///
/// Con adjuntos la estructura es siempre `multipart/mixed` con el texto en la parte
/// 1 y cada adjunto en la siguiente (2, 3…): un borrador guardado así se puede
/// volver a abrir sabiendo dónde está cada adjunto.
///
/// Un borrador puede no tener destinatario todavía (`draft`).
pub fn build(from: &str, m: &Outgoing, files: Vec<Payload>, message_id: Option<&str>, draft: bool) -> Result<Message, String> {
    let from: Mailbox = from.parse().map_err(|_| format!("«{from}» no es una dirección válida"))?;
    let mut builder = Message::builder().from(from.clone()).subject(m.subject.trim());
    // Un borrador se guarda aunque falte el destinatario o esté a medio escribir:
    // se quedan las direcciones que ya son válidas.
    let to: Vec<Mailbox> = if draft { m.to.split([',', ';']).filter_map(|a| a.trim().parse::<Mailbox>().ok()).collect() } else { recipients(&m.to)? };
    if to.is_empty() {
        // lettre no arma un mensaje sin destinatario. Un borrador no se envía, así que
        // basta un sobre SMTP a la propia cuenta: el sobre no se escribe en el mensaje.
        let me = from.email.clone();
        builder = builder.envelope(Envelope::new(Some(me.clone()), vec![me]).map_err(|e| e.to_string())?);
    }
    for to in to {
        builder = builder.to(to);
    }
    if let Some(id) = &m.in_reply_to {
        builder = builder.in_reply_to(format!("<{id}>")).references(format!("<{id}>"));
    }
    if let Some(id) = message_id.or(m.message_id.as_deref()) {
        builder = builder.message_id(Some(format!("<{id}>")));
    }
    if files.is_empty() {
        return builder.header(ContentType::TEXT_PLAIN).body(m.body.clone()).map_err(|e| e.to_string());
    }
    let mut parts = MultiPart::mixed().singlepart(SinglePart::plain(m.body.clone()));
    for f in files {
        let kind = ContentType::parse(&f.content_type).unwrap_or_else(|_| ContentType::parse("application/octet-stream").expect("tipo válido"));
        parts = parts.singlepart(Attachment::new(f.name).body(f.data, kind));
    }
    builder.multipart(parts).map_err(|e| e.to_string())
}

pub async fn send(provider: &Provider, address: &str, password: &str, message: Message) -> Result<(), String> {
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
        Outgoing { to: to.into(), subject: "Re: Revisión del diseño".into(), body: "¡Perfecto, nos vemos el jueves!".into(), in_reply_to: in_reply_to.map(str::to_string), ..Default::default() }
    }

    fn raw(m: &Outgoing, files: Vec<Payload>, message_id: Option<&str>, draft: bool) -> String {
        String::from_utf8(build("yo@gmail.com", m, files, message_id, draft).unwrap().formatted()).unwrap()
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
        let raw = String::from_utf8(build("yo@gmail.com", &outgoing("lucia@estudionorte.pe", Some("CAF3x9@mail.gmail.com")), vec![], None, false).unwrap().formatted()).unwrap();
        assert!(raw.contains("In-Reply-To: <CAF3x9@mail.gmail.com>"), "{raw}");
        assert!(raw.contains("References: <CAF3x9@mail.gmail.com>"), "{raw}");
        assert!(raw.contains("To: lucia@estudionorte.pe"), "{raw}");
        assert!(raw.contains("From: yo@gmail.com"), "{raw}");
        assert!(raw.contains("Content-Type: text/plain; charset=utf-8"), "{raw}");
    }

    #[test]
    fn a_new_message_has_no_threading_headers() {
        let raw = String::from_utf8(build("yo@gmail.com", &outgoing("a@x.com, b@y.com", None), vec![], None, false).unwrap().formatted()).unwrap();
        assert!(!raw.contains("In-Reply-To") && !raw.contains("References"), "{raw}");
        assert!(raw.contains("To: a@x.com, b@y.com"), "{raw}");
    }

    #[test]
    fn attachments_go_after_the_text_in_a_mixed_message() {
        let files = vec![
            Payload { name: "informe.pdf".into(), content_type: content_type_of("informe.pdf"), data: b"%PDF-1.7 hola".to_vec() },
            Payload { name: "foto.png".into(), content_type: content_type_of("foto.png"), data: vec![0x89, b'P', b'N', b'G'] },
        ];
        let raw = raw(&outgoing("a@x.com", None), files, None, false);
        assert!(raw.contains("Content-Type: multipart/mixed"), "{raw}");
        // El texto va primero (parte 1) y los adjuntos después (2 y 3), en orden.
        let text = raw.find("text/plain").unwrap();
        let pdf = raw.find("Content-Type: application/pdf").unwrap();
        let png = raw.find("Content-Type: image/png").unwrap();
        assert!(text < pdf && pdf < png, "{raw}");
        assert!(raw.contains("filename=\"informe.pdf\""), "{raw}");

        // Y quien lo recibe ve lo mismo: el texto y los dos adjuntos con su contenido.
        let parsed = mail_parser::MessageParser::default().parse(raw.as_bytes()).unwrap();
        assert_eq!(parsed.body_text(0).unwrap().trim(), "¡Perfecto, nos vemos el jueves!");
        let atts: Vec<_> = parsed.attachments().map(|a| (mail_parser::MimeHeaders::attachment_name(a).unwrap().to_string(), a.contents().to_vec())).collect();
        assert_eq!(atts, vec![("informe.pdf".to_string(), b"%PDF-1.7 hola".to_vec()), ("foto.png".to_string(), vec![0x89, b'P', b'N', b'G'])]);
    }

    #[test]
    fn unknown_extensions_are_generic_binaries() {
        assert_eq!(content_type_of("notas.txt"), "text/plain");
        assert_eq!(content_type_of("sin-extension"), "application/octet-stream");
    }

    #[test]
    fn a_draft_may_lack_a_recipient_and_carries_our_message_id() {
        let mut m = outgoing("", None);
        assert!(build("yo@gmail.com", &m, vec![], None, false).is_err(), "para enviar hace falta destinatario");
        let saved = raw(&m, vec![], Some("termail.1@gmail.com"), true);
        assert!(saved.contains("Message-ID: <termail.1@gmail.com>"), "{saved}");
        assert!(!saved.contains("To:"), "{saved}");
        // Un destinatario a medio escribir tampoco impide guardar.
        m.to = "luis@y.pe, ana@".into();
        let partial = raw(&m, vec![], None, true);
        assert!(partial.contains("To: luis@y.pe\r\n"), "{partial}");
    }

    #[test]
    fn message_ids_use_the_account_domain() {
        let id = new_message_id("yo@gmail.com");
        assert!(id.starts_with("termail.") && id.ends_with("@gmail.com"), "{id}");
    }
}
