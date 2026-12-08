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
            folder,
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
