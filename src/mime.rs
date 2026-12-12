//! De los bytes de un mensaje (RFC 822/MIME) a lo que muestra la interfaz.

use mail_parser::decoders::html::html_to_text;
use mail_parser::{HeaderName, Message, MessageParser};

use crate::model::Block;

/// Lo que dicen las cabeceras de un mensaje.
#[derive(Debug)]
pub struct Headers {
    pub from_name: String,
    pub from_addr: String,
    pub to_name: String,
    pub to_addr: String,
    /// Todas las direcciones de `To`, separadas por comas.
    pub to_all: String,
    pub subject: String,
    /// Trae la cabecera `List-Unsubscribe` o `List-Id`: es de una lista de correo.
    pub newsletter: bool,
    /// Fecha de la cabecera `Date` (segundos desde 1970), por si el servidor no da la suya.
    pub sent_at: Option<i64>,
    /// La cabecera `Message-ID`, sin `<>`.
    pub message_id: Option<String>,
    /// La cabecera `In-Reply-To`, sin `<>`.
    pub in_reply_to: Option<String>,
}

impl Headers {
    fn unreadable() -> Self {
        Self {
            from_name: "(desconocido)".into(),
            from_addr: String::new(),
            to_name: String::new(),
            to_addr: String::new(),
            to_all: String::new(),
            subject: "(mensaje ilegible)".into(),
            newsletter: false,
            sent_at: None,
            message_id: None,
            in_reply_to: None,
        }
    }

    fn of(msg: &Message<'_>) -> Self {
        let who = |a: Option<&mail_parser::Address>| {
            let first = a.and_then(|a| a.first());
            let addr = first.and_then(|f| f.address()).unwrap_or("").to_string();
            let name = first.and_then(|f| f.name()).map(str::trim).filter(|n| !n.is_empty()).map(str::to_string);
            (name.unwrap_or_else(|| addr.clone()), addr)
        };
        let (from_name, from_addr) = who(msg.from());
        let (to_name, to_addr) = who(msg.to());
        let to_all = msg.to().map(|a| a.iter().filter_map(|a| a.address()).collect::<Vec<_>>().join(", ")).unwrap_or_default();
        Self {
            from_name: if from_name.is_empty() { "(desconocido)".into() } else { from_name },
            from_addr,
            to_name,
            to_addr,
            to_all,
            subject: msg.subject().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("(sin asunto)").to_string(),
            newsletter: msg.header_raw(HeaderName::ListUnsubscribe).is_some() || msg.header_raw(HeaderName::ListId).is_some(),
            sent_at: msg.date().map(|d| d.to_timestamp()),
            message_id: msg.message_id().map(str::trim).filter(|id| !id.is_empty()).map(str::to_string),
            in_reply_to: msg.in_reply_to().as_text().map(str::trim).filter(|id| !id.is_empty()).map(str::to_string),
        }
    }
}

/// Las cabeceras de un mensaje (o de un trozo con solo las cabeceras).
pub fn parse_headers(raw: &[u8]) -> Headers {
    MessageParser::default().parse(raw).map(|m| Headers::of(&m)).unwrap_or_else(Headers::unreadable)
}

/// Convierte los bytes de UNA parte de texto (tal como los manda el servidor: con su
/// codificación de transferencia y su juego de caracteres) en texto.
pub fn decode_text_part(bytes: &[u8], html: bool, charset: Option<&str>, encoding: &str) -> String {
    // Los valores vienen del servidor: se limpian antes de meterlos en una cabecera.
    let clean = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.')).collect::<String>();
    let mut raw = format!(
        "Content-Type: text/{}; charset=\"{}\"\r\nContent-Transfer-Encoding: {}\r\n\r\n",
        if html { "html" } else { "plain" },
        charset.map(clean).filter(|c| !c.is_empty()).unwrap_or_else(|| "utf-8".into()),
        Some(clean(encoding)).filter(|e| !e.is_empty()).unwrap_or_else(|| "7bit".into()),
    )
    .into_bytes();
    raw.extend_from_slice(bytes);
    MessageParser::default().parse(&raw).and_then(|m| m.body_text(0).map(|t| t.into_owned())).unwrap_or_default()
}

/// Los bytes de un adjunto tal como los manda el servidor, sin su codificación de
/// transferencia (base64, quoted-printable). `None` si no se pueden decodificar.
pub fn decode_part(bytes: &[u8], encoding: &str) -> Option<Vec<u8>> {
    use mail_parser::decoders::{base64::base64_decode, quoted_printable::quoted_printable_decode};
    match encoding {
        "base64" => base64_decode(bytes),
        "quoted-printable" => quoted_printable_decode(bytes),
        _ => Some(bytes.to_vec()),
    }
}

/// Del texto de un mensaje a los bloques que dibuja el lector y la vista previa de la lista.
pub fn text_to_body(text: &str) -> (Vec<Block>, String) {
    // Hay remitentes que meten HTML dentro de la parte de texto plano.
    let text = if looks_like_html(text) { html_to_text(text) } else { text.to_string() };
    let mut body = blocks(&text);
    if body.is_empty() {
        body.push(Block::Text("(sin texto)".into()));
    }
    (body, preview(&text))
}

/// ¿Es HTML aunque venga como texto plano? Hacen falta varias etiquetas, para no
/// confundir un correo que menciona `<div>` con una página.
fn looks_like_html(text: &str) -> bool {
    const TAGS: [&str; 9] = ["<br", "</", "<div", "<p>", "<p ", "<table", "<span", "<strong", "<a href"];
    TAGS.iter().map(|t| text.matches(t).count()).sum::<usize>() >= 3
}

/// Decodifica un nombre con codificación MIME (`=?UTF-8?B?...?=`), si la tiene.
pub fn decode_mime_words(s: &str) -> String {
    if !s.contains("=?") {
        return s.to_string();
    }
    let fake = format!("Subject: {s}\r\n\r\n");
    MessageParser::default().parse(fake.as_bytes()).and_then(|m| m.subject().map(str::to_string)).unwrap_or_else(|| s.to_string())
}

/// Párrafos del texto. Los que son una cita (todas sus líneas empiezan por `>`) van aparte.
fn blocks(text: &str) -> Vec<Block> {
    let text = text.replace("\r\n", "\n");
    text.split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .take(400)
        .map(|p| {
            let lines: Vec<&str> = p.lines().collect();
            if lines.iter().all(|l| l.trim_start().starts_with('>')) {
                let quoted: Vec<&str> = lines.iter().map(|l| l.trim_start().trim_start_matches('>').trim()).collect();
                Block::Quote(quoted.join("\n"))
            } else {
                Block::Text(p.to_string())
            }
        })
        .collect()
}

/// Las primeras palabras del texto sin citas, en una sola línea.
fn preview(text: &str) -> String {
    let own: Vec<&str> = text.lines().filter(|l| !l.trim_start().starts_with('>')).collect();
    let flat = own.join(" ").split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(160).collect()
}

pub fn human_size(bytes: usize) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < KB * KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{:.1} MB", b / (KB * KB))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Attachment;
    use mail_parser::MimeHeaders;

    /// Un mensaje completo ya interpretado (solo se usa en las pruebas).
    #[derive(Debug)]
    struct Parsed {
        head: Headers,
        preview: String,
        body: Vec<Block>,
        attachments: Vec<Attachment>,
    }

    /// Un mensaje completo.
    fn parse(raw: &[u8]) -> Parsed {
        let Some(msg) = MessageParser::default().parse(raw) else {
            let (body, preview) = text_to_body("No se pudo interpretar este mensaje.");
            return Parsed { head: Headers::unreadable(), preview, body, attachments: vec![] };
        };
        let (body, preview) = text_to_body(&msg.body_text(0).map(|t| t.into_owned()).unwrap_or_default());
        let attachments = msg
            .attachments()
            .filter(|p| match p.content_disposition() {
                Some(cd) => cd.is_attachment(),
                // Sin disposición: es adjunto solo si tiene nombre de archivo.
                None => p.attachment_name().is_some(),
            })
            .map(|p| Attachment { name: p.attachment_name().unwrap_or("adjunto").to_string(), size: human_size(p.len()), part: vec![] })
            .collect();
        Parsed { head: Headers::of(&msg), preview, body, attachments }
    }

    fn text_of(b: &Block) -> &str {
        match b {
            Block::Text(s) | Block::Quote(s) | Block::Heading(s) => s,
            other => panic!("se esperaba texto, no {other:?}"),
        }
    }

    #[test]
    fn plain_message() {
        let raw = "From: Lucía Fernández <lucia@estudionorte.pe>\r\nTo: yo@gmail.com\r\nSubject: Revisión del diseño\r\nDate: Mon, 7 Dec 2026 10:42:00 -0500\r\nMessage-ID: <CAF3x9@mail.gmail.com>\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n¡Hola!\r\n\r\nTe paso los cambios.\r\n\r\n> Sobre la landing\r\n> ¿lo vemos el jueves?\r\n";
        let p = parse(raw.as_bytes());
        assert_eq!(p.head.from_name, "Lucía Fernández");
        assert_eq!(p.head.from_addr, "lucia@estudionorte.pe");
        assert_eq!(p.head.to_addr, "yo@gmail.com");
        assert_eq!(p.head.subject, "Revisión del diseño");
        assert!(!p.head.newsletter);
        assert_eq!(p.body.len(), 3);
        assert_eq!(text_of(&p.body[0]), "¡Hola!");
        assert!(matches!(&p.body[2], Block::Quote(q) if q == "Sobre la landing\n¿lo vemos el jueves?"));
        assert_eq!(p.preview, "¡Hola! Te paso los cambios.");
        assert_eq!(p.head.sent_at, Some(1_796_658_120)); // 2026-12-07 15:42:00 UTC (10:42 en UTC-5)
        assert_eq!(p.head.message_id.as_deref(), Some("CAF3x9@mail.gmail.com"));
    }

    #[test]
    fn encoded_headers_are_decoded() {
        // "Café y reunión" en base64 (RFC 2047) y un nombre con tilde en Q-encoding.
        let raw = "From: =?UTF-8?Q?Mar=C3=ADa_P=C3=A9rez?= <maria@ejemplo.com>\r\nSubject: =?UTF-8?B?Q2Fmw6kgeSByZXVuacOzbg==?=\r\n\r\ncuerpo\r\n";
        let p = parse(raw.as_bytes());
        assert_eq!(p.head.from_name, "María Pérez");
        assert_eq!(p.head.subject, "Café y reunión");
    }

    #[test]
    fn missing_name_falls_back_to_address_and_missing_subject_is_marked() {
        let p = parse(b"From: solo@ejemplo.com\r\n\r\nhola\r\n");
        assert_eq!(p.head.from_name, "solo@ejemplo.com");
        assert_eq!(p.head.subject, "(sin asunto)");
    }

    #[test]
    fn newsletter_headers_and_html_only_body() {
        let raw = "From: Oxidado Weekly <hola@oxidado.dev>\r\nSubject: #212\r\nList-Unsubscribe: <https://oxidado.dev/baja>\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<html><body><h1>Ratatui 0.30</h1><p>La nueva versión llegó.</p></body></html>\r\n";
        let p = parse(raw.as_bytes());
        assert!(p.head.newsletter);
        let all: String = p.body.iter().map(text_of).collect::<Vec<_>>().join(" ");
        assert!(all.contains("Ratatui 0.30") && all.contains("La nueva versión llegó"), "{all}");
        assert!(!all.contains('<'), "quedaron etiquetas HTML: {all}");
    }

    #[test]
    fn html_written_inside_a_plain_text_part_is_converted() {
        let raw = "From: a@b.com\r\nSubject: x\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHola <strong>Sebastián</strong>,<br><br>mira <a href=\"https://x.com\">esto</a> y <u>esto</u>.</div>\r\n";
        let p = parse(raw.as_bytes());
        let all: String = p.body.iter().map(text_of).collect::<Vec<_>>().join(" ");
        assert!(all.contains("Hola") && all.contains("Sebastián") && all.contains("esto"), "{all}");
        assert!(!all.contains("<strong>") && !all.contains("<br>") && !all.contains("</div>"), "{all}");
    }

    #[test]
    fn a_plain_message_mentioning_a_tag_is_left_alone() {
        let p = parse(b"From: a@b.com\r\nSubject: x\r\n\r\nUsa un <div> para eso, y <span> para lo otro.\r\n");
        assert_eq!(text_of(&p.body[0]), "Usa un <div> para eso, y <span> para lo otro.");
    }

    #[test]
    fn mime_encoded_words_are_decoded() {
        assert_eq!(decode_mime_words("=?UTF-8?B?Y2Fmw6kucGRm?="), "café.pdf");
        assert_eq!(decode_mime_words("plano.pdf"), "plano.pdf");
    }

    #[test]
    fn attachments_are_listed_but_inline_images_are_not() {
        let raw = concat!(
            "From: a@b.com\r\nSubject: Adjuntos\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"XX\"\r\n\r\n",
            "--XX\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nMira el PDF.\r\n",
            "--XX\r\nContent-Type: application/pdf; name=\"propuesta.pdf\"\r\nContent-Disposition: attachment; filename=\"propuesta.pdf\"\r\nContent-Transfer-Encoding: base64\r\n\r\nJVBERi0xLjQK\r\n",
            "--XX\r\nContent-Type: image/png\r\nContent-Disposition: inline\r\nContent-ID: <logo>\r\nContent-Transfer-Encoding: base64\r\n\r\niVBORw0KGgo=\r\n",
            "--XX--\r\n"
        );
        let p = parse(raw.as_bytes());
        assert_eq!(p.attachments.len(), 1, "{:?}", p.attachments);
        assert_eq!(p.attachments[0].name, "propuesta.pdf");
        assert_eq!(text_of(&p.body[0]), "Mira el PDF.");
    }

    #[test]
    fn garbage_does_not_panic() {
        let p = parse(b"");
        assert!(!p.head.subject.is_empty());
        let p = parse(&[0xff, 0xfe, 0x00, 0x01]);
        assert!(!p.body.is_empty());
    }

    #[test]
    fn single_text_parts_are_decoded_with_their_charset_and_encoding() {
        // quoted-printable en latin-1: "Hola, ¿qué tal?"
        let qp = decode_text_part(b"Hola, =BFqu=E9 tal?", false, Some("iso-8859-1"), "quoted-printable");
        assert_eq!(qp, "Hola, ¿qué tal?");
        // base64 en utf-8, con saltos de línea como los manda un servidor.
        let b64 = decode_text_part(b"SG9sYSBTZWJhc3Rp\r\nw6Fu", false, Some("utf-8"), "base64");
        assert_eq!(b64, "Hola Sebastián");
        // HTML: se convierte a texto.
        let html = decode_text_part(b"<p>Hola <b>mundo</b></p>", true, None, "7bit");
        assert!(html.contains("Hola") && html.contains("mundo") && !html.contains('<'), "{html}");
    }

    #[test]
    fn a_part_cut_in_the_middle_still_decodes() {
        // Base64 cortado a mitad de un grupo de 4 caracteres, y quoted-printable a mitad de un =XX.
        let cut_b64 = decode_text_part(b"SG9sYSBTZWJhc3Rp\r\nw6F", false, Some("utf-8"), "base64");
        assert!(cut_b64.starts_with("Hola Sebasti"), "{cut_b64:?}");
        let cut_qp = decode_text_part(b"Hola, =BFqu=E", false, Some("iso-8859-1"), "quoted-printable");
        assert!(cut_qp.starts_with("Hola, ¿qu"), "{cut_qp:?}");
    }

    #[test]
    fn hostile_charset_or_encoding_values_cannot_inject_headers() {
        let s = decode_text_part(b"cuerpo", false, Some("utf-8\"\r\nSubject: x"), "7bit\r\nFrom: y");
        assert_eq!(s.trim(), "cuerpo");
    }

    #[test]
    fn sizes_are_human() {
        assert_eq!(human_size(900), "900 B");
        assert_eq!(human_size(2048), "2 KB");
        assert_eq!(human_size(2_516_582), "2.4 MB");
    }

    #[test]
    fn all_recipients_and_the_replied_message_are_read() {
        let raw = "From: yo@gmail.com\r\nTo: Ana <ana@x.com>, luis@y.pe\r\nSubject: Re: Plan\r\nIn-Reply-To: <CAF3x9@mail.gmail.com>\r\n\r\nVale.\r\n";
        let h = parse_headers(raw.as_bytes());
        assert_eq!(h.to_addr, "ana@x.com");
        assert_eq!(h.to_all, "ana@x.com, luis@y.pe");
        assert_eq!(h.in_reply_to.as_deref(), Some("CAF3x9@mail.gmail.com"));
    }

    #[test]
    fn attachment_bytes_lose_their_transfer_encoding() {
        assert_eq!(decode_part(b"aG9sYSDDsQ==\r\n", "base64").unwrap(), "hola ñ".as_bytes());
        assert_eq!(decode_part(b"hola =C3=B1", "quoted-printable").unwrap(), "hola ñ".as_bytes());
        assert_eq!(decode_part(b"tal cual", "7bit").unwrap(), b"tal cual");
    }
}
