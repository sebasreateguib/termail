//! Backend de datos de prueba.
//!
//! Nada de esto viene de un servidor: son correos inventados para ver cómo se
//! ve la interfaz. Se usa mientras no haya una cuenta real configurada.

use jiff::civil::date;
use jiff::tz::{Offset, TimeZone};
use jiff::{Timestamp, ZonedDateTime};

use crate::backend::{BackendError, FolderState, MailBackend, Mark, Outgoing, Overview, Page, Result, Source, Text};
use crate::model::*;
use crate::theme;

const ACCOUNT: &str = "yo@ejemplo.com";

/// Zona horaria de los datos de prueba: UTC-5, sin horario de verano.
fn tz() -> TimeZone {
    Offset::constant(-5).to_time_zone()
}

/// "Ahora" en los datos de prueba: lunes 7 de diciembre de 2026, 12:30.
pub fn now() -> ZonedDateTime {
    date(2026, 12, 7).at(12, 30, 0, 0).to_zoned_datetime(tz()).expect("fecha válida")
}

/// Un instante de los datos de prueba: mes, día, hora y minuto de 2026.
fn at(month: i8, day: i8, hour: i8, minute: i8) -> Timestamp {
    date(2026, month, day).at(hour, minute, 0, 0).to_zoned_datetime(tz()).expect("fecha válida").timestamp()
}

/// Correos recibidos cada día durante las últimas dos semanas (el último es hoy).
const ACTIVITY: [u32; 14] = [12, 18, 9, 4, 3, 15, 22, 19, 11, 25, 17, 6, 8, 14];

#[allow(clippy::too_many_arguments)]
fn mail(
    folder: Folder,
    from: String,
    addr: String,
    subject: String,
    preview: String,
    received_at: Timestamp,
    unread: bool,
    body: Vec<Block>,
) -> Email {
    Email {
        id: 0,
        folder,
        uid: 0,
        from,
        addr,
        to: ACCOUNT.to_string(),
        subject,
        preview,
        received_at,
        unread,
        starred: false,
        labels: vec![],
        attachments: vec![],
        newsletter: false,
        body,
        partial: None,
        message_id: None,
        in_reply_to: None,
    }
}

fn att(name: &str, size: &str) -> Attachment {
    Attachment { name: name.to_string(), size: size.to_string(), part: vec![] }
}

pub fn emails() -> Vec<Email> {
    use Block::*;
    use Folder::*;

    let mut v = Vec::new();

    // ── Bandeja de entrada ──────────────────────────────────────────────
    let mut e = mail(
        Inbox,
        "Lucía Fernández".into(),
        "lucia@estudionorte.pe".into(),
        "Revisión del diseño de la landing".into(),
        "Te paso los cambios que comentamos ayer. Adjunto el PDF con la propuesta…".into(),
        at(12, 7, 10, 42),
        true,
        vec![
            Text("¡Hola!".into()),
            Text("Te paso los cambios que comentamos ayer en la llamada. Ajusté la jerarquía del hero, el titular ahora tiene más aire y los botones usan el color de acento de la marca.".into()),
            List(vec![
                "Titular más corto: «Tu correo, a la velocidad del teclado».".into(),
                "Capturas reales de la app en lugar de ilustraciones.".into(),
                "Sección de atajos de teclado con una mini demo animada.".into(),
            ]),
            Text("Adjunto el PDF con la propuesta completa y los wireframes. ¿Lo vemos el jueves con el resto del equipo?".into()),
            Text("Un abrazo,\nLucía".into()),
        ],
    );
    e.labels = vec![Label::Work];
    e.attachments = vec![att("propuesta-v3.pdf", "2.4 MB"), att("wireframes.png", "840 KB")];
    v.push(e);

    let mut e = mail(
        Inbox,
        "Mamá".into(),
        "rosa.mendez@correo.pe".into(),
        "Fotos del viaje a Paracas".into(),
        "Hijito, mira qué lindo estuvo el atardecer. Te mando el video que grabó tu papá…".into(),
        at(12, 7, 9, 15),
        true,
        vec![
            Text("Hijito, mira qué lindo estuvo el atardecer en Paracas. Tu papá lo grabó desde el malecón:".into()),
            Image { name: "atardecer.gif".into(), picture: Picture::Sunset, rows: 16, animated: true },
            Text("¿Viste cómo se mueven las olas? Para la próxima vienes con nosotros, ya no hay excusa.".into()),
            Text("Besos,\nMamá".into()),
        ],
    );
    e.starred = true;
    e.labels = vec![Label::Personal];
    e.attachments = vec![att("atardecer.gif", "3.1 MB")];
    v.push(e);

    let mut e = mail(
        Inbox,
        "Oxidado Weekly".into(),
        "hola@oxidado.dev".into(),
        "#212: closures async, ratatui 0.30 y más".into(),
        "Esta semana: lo nuevo de ratatui, un repaso a las closures async y los crates…".into(),
        at(12, 7, 8, 0),
        true,
        vec![
            Banner { title: "OXIDADO WEEKLY".into(), subtitle: "Edición #212 · Lo mejor de Rust en español".into(), color: theme::PEACH },
            Heading("Ratatui 0.30 ya está aquí".into()),
            Text("La nueva versión divide el proyecto en varios crates más pequeños, mejora el rendimiento del renderizado y añade nuevos widgets. Si tienes una TUI, la migración es casi directa [1].".into()),
            Heading("Crates de la semana".into()),
            Table {
                headers: vec!["Crate".into(), "Para qué sirve".into(), "★".into()],
                rows: vec![
                    vec!["ratatui-image".into(), "Imágenes en la terminal".into(), "1.2k".into()],
                    vec!["mail-parser".into(), "Parser MIME muy rápido".into(), "340".into()],
                    vec!["async-imap".into(), "Cliente IMAP asíncrono".into(), "190".into()],
                    vec!["lettre".into(), "Envío de correo por SMTP".into(), "2.1k".into()],
                ],
            },
            Heading("Artículo destacado".into()),
            Text("«Closures async en la práctica»: cuándo usarlas, qué problemas resuelven y por qué ya no necesitas tantos Box<dyn Future> [2].".into()),
            Button("Leer la edición completa".into(), 3),
            Links(vec![
                "https://oxidado.dev/212/ratatui".into(),
                "https://oxidado.dev/212/async-closures".into(),
                "https://oxidado.dev/212".into(),
            ]),
        ],
    );
    e.newsletter = true;
    v.push(e);

    let mut e = mail(
        Inbox,
        "Banco Andino".into(),
        "avisos@bancoandino.pe".into(),
        "Tu estado de cuenta de noviembre".into(),
        "Ya está disponible tu estado de cuenta. Fecha de pago: 15 de diciembre…".into(),
        at(12, 7, 7, 30),
        false,
        vec![
            Text("Estimado cliente:".into()),
            Text("Ya está disponible tu estado de cuenta de noviembre. Lo encontrarás adjunto a este correo, protegido con tu número de documento.".into()),
            Table {
                headers: vec!["Concepto".into(), "Monto".into()],
                rows: vec![
                    vec!["Saldo anterior".into(), "S/ 1,240.00".into()],
                    vec!["Consumos del mes".into(), "S/ 860.50".into()],
                    vec!["Pago mínimo".into(), "S/ 95.00".into()],
                    vec!["Fecha de pago".into(), "15/12/2026".into()],
                ],
            },
            Text("Este es un correo automático, por favor no respondas a este mensaje.".into()),
        ],
    );
    e.labels = vec![Label::Bills];
    e.attachments = vec![att("estado-cuenta-nov.pdf", "312 KB")];
    v.push(e);

    let mut e = mail(
        Inbox,
        "Diego Ramírez".into(),
        "diego.rmz@correo.pe".into(),
        "Re: ¿Partido el sábado?".into(),
        "Confirmado, somos 9. Falta uno, ¿le dices a tu primo?".into(),
        at(12, 6, 21, 8),
        false,
        vec![
            Text("Confirmado, ya somos 9. Falta uno, ¿le dices a tu primo? La cancha está reservada de 4 a 6.".into()),
            Text("Diego".into()),
            Quote("El vie, 4 dic 2026, tú escribiste:\n¿Partido el sábado? Yo llevo la pelota.".into()),
        ],
    );
    e.labels = vec![Label::Personal];
    v.push(e);

    let mut e = mail(
        Inbox,
        "Forja".into(),
        "notificaciones@forja.dev".into(),
        "[termail] Nueva issue #12: soporte para Outlook".into(),
        "valeria-t abrió una issue: «¿Hay planes para soportar cuentas de Outlook?»".into(),
        at(12, 6, 18, 30),
        true,
        vec![
            Heading("#12 · Soporte para Outlook".into()),
            Text("valeria-t abrió una nueva issue en termail:".into()),
            Quote("¡Hola! Me encanta el proyecto. ¿Hay planes para soportar cuentas de Outlook? Entiendo que Microsoft ya no permite contraseñas de aplicación y que haría falta OAuth2.".into()),
            Text("Responde a este correo o mira la issue en la web [1].".into()),
            Links(vec!["https://forja.dev/termail/issues/12".into()]),
        ],
    );
    e.labels = vec![Label::Work];
    v.push(e);

    let mut e = mail(
        Inbox,
        "Viajes Cóndor".into(),
        "ofertas@viajescondor.pe".into(),
        "Ofertas de diciembre: Cusco desde S/ 199".into(),
        "Escápate estas fiestas. Vuelos a Cusco, Arequipa y Huaraz con hasta 40% de descuento…".into(),
        at(12, 6, 11, 2),
        false,
        vec![
            Banner { title: "VIAJES CÓNDOR".into(), subtitle: "Ofertas de diciembre".into(), color: theme::TEAL },
            Image { name: "andes.jpg".into(), picture: Picture::Andes, rows: 10, animated: false },
            Heading("Escápate estas fiestas".into()),
            Table {
                headers: vec!["Destino".into(), "Desde".into(), "Fechas".into()],
                rows: vec![
                    vec!["Cusco".into(), "S/ 199".into(), "10 – 20 dic".into()],
                    vec!["Arequipa".into(), "S/ 159".into(), "12 – 22 dic".into()],
                    vec!["Huaraz".into(), "S/ 89".into(), "Todo diciembre".into()],
                ],
            },
            Button("Ver todas las ofertas".into(), 1),
            Links(vec!["https://viajescondor.pe/diciembre".into()]),
        ],
    );
    e.newsletter = true;
    v.push(e);

    let mut e = mail(
        Inbox,
        "Andrea Salas".into(),
        "andrea.salas@estudionorte.pe".into(),
        "Acta de la reunión del lunes".into(),
        "Adjunto el acta con los acuerdos y los responsables de cada tarea…".into(),
        at(12, 4, 16, 45),
        false,
        vec![
            Text("Hola a todos:".into()),
            Text("Adjunto el acta de la reunión del lunes con los acuerdos y los responsables de cada tarea. Revisen que sus fechas estén bien.".into()),
            List(vec![
                "Lucía: propuesta de landing (jueves).".into(),
                "Tú: prototipo de la interfaz de termail (viernes).".into(),
                "Andrea: plan de lanzamiento (próxima semana).".into(),
            ]),
            Text("Gracias,\nAndrea".into()),
        ],
    );
    e.labels = vec![Label::Work];
    e.attachments = vec![att("acta-30-nov.docx", "48 KB")];
    v.push(e);

    let mut e = mail(
        Inbox,
        "Tienda Nimbus".into(),
        "pedidos@nimbus.pe".into(),
        "Tu pedido #48213 está en camino".into(),
        "Tu teclado mecánico salió del almacén. Llegará entre el 8 y el 9 de diciembre…".into(),
        at(12, 3, 12, 10),
        false,
        vec![
            Heading("¡Tu pedido está en camino!".into()),
            Text("Tu pedido #48213 salió de nuestro almacén y llegará entre el 8 y el 9 de diciembre.".into()),
            Table {
                headers: vec!["Producto".into(), "Cant.".into(), "Precio".into()],
                rows: vec![
                    vec!["Teclado mecánico 75%".into(), "1".into(), "S/ 389.00".into()],
                    vec!["Keycaps PBT".into(), "1".into(), "S/ 79.00".into()],
                    vec!["Envío".into(), "".into(), "Gratis".into()],
                ],
            },
            Button("Seguir mi pedido".into(), 1),
            Links(vec!["https://nimbus.pe/pedidos/48213".into()]),
        ],
    );
    e.starred = true;
    v.push(e);

    let mut e = mail(
        Inbox,
        "Café Dev Semanal".into(),
        "boletin@cafedev.io".into(),
        "Cómo diseñar una buena CLI, en 7 reglas".into(),
        "Las herramientas de terminal que más gente usa tienen algo en común…".into(),
        at(12, 5, 9, 0),
        false,
        vec![
            Banner { title: "CAFÉ DEV".into(), subtitle: "El boletín de los sábados".into(), color: theme::MAUVE },
            Heading("Cómo diseñar una buena CLI, en 7 reglas".into()),
            Text("Las herramientas de terminal que más gente usa tienen algo en común: se pueden aprender sin leer el manual. Esta semana repasamos las reglas que siguen [1].".into()),
            List(vec![
                "Muestra siempre qué teclas puedes pulsar.".into(),
                "Responde en menos de 100 ms.".into(),
                "Nunca pierdas el trabajo del usuario.".into(),
            ]),
            Links(vec!["https://cafedev.io/cli-7-reglas".into()]),
        ],
    );
    e.newsletter = true;
    v.push(e);

    let mut e = mail(
        Inbox,
        "Carlos Mendoza".into(),
        "carlos@mendoza.studio".into(),
        "Factura #0231: diseño de logo".into(),
        "Te envío la factura del diseño del logo de termail. ¡Gracias por la confianza!".into(),
        at(11, 26, 10, 20),
        false,
        vec![
            Text("¡Hola!".into()),
            Text("Te envío la factura #0231 por el diseño del logo de termail. Puedes pagarla por transferencia cuando te venga bien.".into()),
            Text("¡Gracias por la confianza!\nCarlos".into()),
        ],
    );
    e.labels = vec![Label::Bills, Label::Work];
    e.attachments = vec![att("factura-0231.pdf", "96 KB"), att("logo-termail.svg", "12 KB")];
    v.push(e);

    // ── Nuevos remitentes ───────────────────────────────────────────────
    v.push(mail(
        Screener,
        "Valeria Torres".into(),
        "valeria.t@correo.pe".into(),
        "Hola, te escribo por tu proyecto open source".into(),
        "Vi termail en Forja y me encantaría colaborar con el soporte para Outlook…".into(),
        at(12, 7, 11, 58),
        true,
        vec![
            Text("¡Hola! Vi termail en Forja y me encantaría colaborar. Tengo experiencia con OAuth2 y Microsoft Entra, así que podría encargarme del soporte para Outlook.".into()),
            Text("¿Te parece si lo hablamos en la issue #12?".into()),
            Text("Saludos,\nValeria".into()),
        ],
    ));
    v.push(mail(
        Screener,
        "Martín Quispe".into(),
        "martin@talentoremoto.io".into(),
        "Oportunidad: Rust developer, 100% remoto".into(),
        "Estamos buscando personas con experiencia en Rust y async para un equipo…".into(),
        at(12, 6, 15, 20),
        true,
        vec![
            Text("Hola, ¿qué tal?".into()),
            Text("Estamos buscando personas con experiencia en Rust y programación asíncrona para un equipo de infraestructura. Es 100% remoto y con horario flexible.".into()),
            Text("¿Tendrías 20 minutos esta semana para conversar?".into()),
        ],
    ));
    v.push(mail(
        Screener,
        "Súper Premios".into(),
        "ganador@super-premios.biz".into(),
        "¡¡Has sido seleccionado para un premio!!".into(),
        "Felicidades, solo tienes que confirmar tus datos en las próximas 24 horas…".into(),
        at(12, 2, 3, 12),
        true,
        vec![Text("¡¡FELICIDADES!! Has sido seleccionado. Solo tienes que confirmar tus datos en las próximas 24 horas para reclamar tu premio.".into())],
    ));

    // ── Enviados, borradores y archivo ──────────────────────────────────
    let mut e = mail(
        Sent,
        "Lucía Fernández".into(),
        "lucia@estudionorte.pe".into(),
        "Re: Revisión del diseño de la landing".into(),
        "¡Me encanta! Solo cambiaría el color de los botones secundarios…".into(),
        at(12, 7, 10, 58),
        false,
        vec![Text("¡Me encanta! Solo cambiaría el color de los botones secundarios. El jueves me viene perfecto.".into())],
    );
    e.to = "lucia@estudionorte.pe".into();
    v.push(e);

    let mut e = mail(
        Drafts,
        "Andrea Salas".into(),
        "andrea.salas@estudionorte.pe".into(),
        "Prototipo de termail".into(),
        "Te comparto el prototipo de la interfaz para que lo revises antes del viernes…".into(),
        at(12, 7, 9, 40),
        false,
        vec![Text("Te comparto el prototipo de la interfaz para que lo revises antes del viernes…".into())],
    );
    e.to = "andrea.salas@estudionorte.pe".into();
    v.push(e);

    v.push(mail(
        Archive,
        "Forja".into(),
        "notificaciones@forja.dev".into(),
        "[termail] Bienvenida a tu nuevo repositorio".into(),
        "Tu repositorio termail está listo. Estos son los siguientes pasos…".into(),
        at(11, 24, 8, 0),
        false,
        vec![Text("Tu repositorio termail está listo. Estos son los siguientes pasos para empezar.".into())],
    ));

    v
}

pub fn newsletters() -> Vec<Newsletter> {
    let n = |name: &str, addr: &str, count, frequency: &str| Newsletter {
        name: name.to_string(),
        addr: addr.to_string(),
        count,
        frequency: frequency.to_string(),
        status: SubStatus::Subscribed,
        marked: false,
    };
    vec![
        n("Tienda Nimbus", "promos@nimbus.pe", 412, "diaria"),
        n("Viajes Cóndor", "ofertas@viajescondor.pe", 318, "diaria"),
        n("Red Laboral", "alertas@redlaboral.com", 241, "varias al día"),
        n("Oxidado Weekly", "hola@oxidado.dev", 52, "semanal"),
        n("Café Dev Semanal", "boletin@cafedev.io", 49, "semanal"),
        n("Cine Lumière", "cartelera@lumiere.pe", 37, "semanal"),
    ]
}


/// Datos de prueba servidos como si fueran un backend real.
///
/// Los cambios (marcas, mover, enviar) no se guardan en ningún sitio, pero contestan
/// como lo haría un servidor, para probar el camino entero. Para probar los fallos:
/// los uid desde [`MockBackend::MISSING_UID`] no existen, y a [`MockBackend::BOUNCES`]
/// no se puede enviar ni guardar un borrador. Los adjuntos de archivo se leen de verdad.
pub struct MockBackend;

impl MockBackend {
    pub const MISSING_UID: u32 = 90_000;
    pub const BOUNCES: &str = "rebota@ejemplo.com";
    /// Al mover, el uid nuevo es el viejo más esto.
    pub const MOVED_UID_OFFSET: u32 = 1_000;
    /// Los borradores guardados reciben uids a partir de aquí.
    pub const FIRST_DRAFT_UID: u32 = 50_000;

    fn check_message(message: &Outgoing) -> Result<()> {
        if message.to.contains(Self::BOUNCES) {
            return Err(BackendError(format!("{}: la dirección no existe", Self::BOUNCES)));
        }
        for a in &message.attachments {
            match &a.source {
                Source::File(path) => {
                    std::fs::metadata(path).map_err(|e| BackendError(format!("no se pudo leer «{}»: {e}", path.display())))?;
                }
                Source::Part { uid, .. } => Self::check(&[*uid])?,
            }
        }
        Ok(())
    }

    fn check(uids: &[u32]) -> Result<()> {
        match uids.iter().find(|&&u| u >= Self::MISSING_UID) {
            Some(u) => Err(BackendError(format!("el mensaje {u} ya no existe en el servidor"))),
            None => Ok(()),
        }
    }
}

impl MailBackend for MockBackend {
    async fn account(&self) -> Result<Account> {
        Ok(Account { address: ACCOUNT.to_string() })
    }

    async fn overview(&self) -> Result<Overview> {
        // En los datos de prueba las cifras y los totales de newsletters están inventados.
        Ok(Overview { now: now(), activity: ACTIVITY, total_mails: 2341, newsletters: Some(newsletters()) })
    }

    async fn folders(&self) -> Result<Vec<Folder>> {
        Ok(vec![Folder::Inbox, Folder::Screener, Folder::Sent, Folder::Drafts, Folder::Archive])
    }

    async fn emails(&self, folder: Folder, skip: u32, take: u32) -> Result<Page> {
        let mut all: Vec<Email> = emails().into_iter().filter(|e| e.folder == folder).collect();
        all.sort_by_key(|e| std::cmp::Reverse(e.received_at));
        let total = all.len() as u32;
        let emails = all.into_iter().skip(skip as usize).take(take as usize).collect();
        Ok(Page { emails, total })
    }

    async fn full_text(&self, _folder: Folder, _uid: u32) -> Result<Text> {
        Err(BackendError("los datos de prueba no tienen texto completo".into()))
    }

    async fn state(&self, folder: Folder, _limit: u32, _oldest: Option<u32>) -> Result<FolderState> {
        // Los correos de prueba no tienen uid: no hay nada que comparar.
        let total = emails().iter().filter(|e| e.folder == folder).count() as u32;
        Ok(FolderState { messages: vec![], floor: u32::MAX, total })
    }

    async fn emails_by_uid(&self, _folder: Folder, _uids: &[u32]) -> Result<Vec<Email>> {
        Ok(vec![])
    }

    fn watch(&self, _news: tokio::sync::mpsc::UnboundedSender<()>) {}

    async fn set_mark(&self, _folder: Folder, uids: &[u32], _mark: Mark, _on: bool) -> Result<()> {
        Self::check(uids)
    }

    async fn move_to(&self, _from: Folder, uids: &[u32], _to: Folder) -> Result<Vec<(u32, u32)>> {
        Self::check(uids)?;
        Ok(uids.iter().map(|&u| (u, u + Self::MOVED_UID_OFFSET)).collect())
    }

    async fn send(&self, message: &Outgoing) -> Result<()> {
        Self::check_message(message)
    }

    async fn save_draft(&self, message: &Outgoing) -> Result<u32> {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(MockBackend::FIRST_DRAFT_UID);
        Self::check_message(message)?;
        Ok(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    async fn delete_draft(&self, uid: u32) -> Result<()> {
        Self::check(&[uid])
    }

    async fn close(self) {}
}
