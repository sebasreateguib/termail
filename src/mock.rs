//! Datos de prueba para el prototipo de la interfaz.
//!
//! Nada de esto viene de un servidor: son correos inventados para ver cómo se
//! ve la interfaz. Cuando exista el backend IMAP, esto desaparece.

use ratatui::style::Color;

use crate::theme;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Folder {
    Inbox,
    Screener,
    Starred,
    Sent,
    Drafts,
    Archive,
    Spam,
    Trash,
}

impl Folder {
    pub const ALL: [Folder; 8] = [
        Folder::Inbox,
        Folder::Screener,
        Folder::Starred,
        Folder::Sent,
        Folder::Drafts,
        Folder::Archive,
        Folder::Spam,
        Folder::Trash,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Folder::Inbox => "Bandeja de entrada",
            Folder::Screener => "Nuevos remitentes",
            Folder::Starred => "Destacados",
            Folder::Sent => "Enviados",
            Folder::Drafts => "Borradores",
            Folder::Archive => "Archivo",
            Folder::Spam => "Spam",
            Folder::Trash => "Papelera",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Folder::Inbox => "Bandeja",
            Folder::Screener => "Nuevos",
            Folder::Starred => "Destacados",
            Folder::Sent => "Enviados",
            Folder::Drafts => "Borradores",
            Folder::Archive => "Archivo",
            Folder::Spam => "Spam",
            Folder::Trash => "Papelera",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Label {
    Work,
    Personal,
    Bills,
}

impl Label {
    pub const ALL: [Label; 3] = [Label::Work, Label::Personal, Label::Bills];

    pub fn name(self) -> &'static str {
        match self {
            Label::Work => "Trabajo",
            Label::Personal => "Personal",
            Label::Bills => "Facturas",
        }
    }

    pub fn color(self) -> Color {
        match self {
            Label::Work => theme::ACCENT,
            Label::Personal => theme::GREEN,
            Label::Bills => theme::YELLOW,
        }
    }
}

/// En qué grupo de fechas aparece el correo en la lista.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    Today,
    Yesterday,
    ThisWeek,
    Earlier,
}

impl Group {
    pub fn name(self) -> &'static str {
        match self {
            Group::Today => "HOY",
            Group::Yesterday => "AYER",
            Group::ThisWeek => "ESTA SEMANA",
            Group::Earlier => "ANTES",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Attachment {
    pub name: String,
    pub size: &'static str,
}

/// Imágenes de prueba. Se dibujan por código (no son archivos reales) para
/// mostrar cómo se verían las imágenes de los correos en la terminal.
#[derive(Clone, Copy, Debug)]
pub enum Picture {
    /// Un atardecer en el mar, animado como si fuera un GIF.
    Sunset,
    /// Montañas nevadas, imagen fija.
    Andes,
}

/// Bloques del cuerpo de un correo, ya interpretados (texto, HTML, imágenes).
#[derive(Clone, Debug)]
pub enum Block {
    Text(&'static str),
    Heading(&'static str),
    /// Cabecera de color de una newsletter en HTML.
    Banner { title: &'static str, subtitle: &'static str, color: Color },
    Image { name: &'static str, picture: Picture, rows: u16, animated: bool },
    Table { headers: Vec<&'static str>, rows: Vec<Vec<&'static str>> },
    Quote(&'static str),
    /// Botón de un correo HTML; el número es el enlace al que apunta.
    Button(&'static str, usize),
    Links(Vec<&'static str>),
    List(Vec<&'static str>),
}

#[derive(Clone, Debug)]
pub struct Email {
    pub folder: Folder,
    pub from: &'static str,
    pub addr: &'static str,
    pub to: &'static str,
    pub subject: String,
    pub preview: &'static str,
    pub time: &'static str,
    pub date: &'static str,
    pub group: Group,
    pub unread: bool,
    pub starred: bool,
    pub labels: Vec<Label>,
    pub attachments: Vec<Attachment>,
    pub newsletter: bool,
    pub body: Vec<Block>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SubStatus {
    Subscribed,
    Unsubscribed,
}

#[derive(Clone, Debug)]
pub struct Newsletter {
    pub name: &'static str,
    pub addr: &'static str,
    pub count: u32,
    pub frequency: &'static str,
    pub status: SubStatus,
    pub marked: bool,
}

pub const ACCOUNT: &str = "yo@ejemplo.com";

/// Fecha de hoy en los datos de prueba.
pub const TODAY: &str = "lunes 7 dic";

/// Correos recibidos cada día durante las últimas dos semanas (el último es hoy).
pub const ACTIVITY: [u32; 14] = [12, 18, 9, 4, 3, 15, 22, 19, 11, 25, 17, 6, 8, 14];

#[allow(clippy::too_many_arguments)]
fn mail(
    folder: Folder,
    from: &'static str,
    addr: &'static str,
    subject: &str,
    preview: &'static str,
    (time, date, group): (&'static str, &'static str, Group),
    unread: bool,
    body: Vec<Block>,
) -> Email {
    Email {
        folder,
        from,
        addr,
        to: ACCOUNT,
        subject: subject.to_string(),
        preview,
        time,
        date,
        group,
        unread,
        starred: false,
        labels: vec![],
        attachments: vec![],
        newsletter: false,
        body,
    }
}

fn att(name: &str, size: &'static str) -> Attachment {
    Attachment { name: name.to_string(), size }
}

pub fn emails() -> Vec<Email> {
    use Block::*;
    use Folder::*;
    use Group::*;

    let mut v = Vec::new();

    // ── Bandeja de entrada ──────────────────────────────────────────────
    let mut e = mail(
        Inbox,
        "Lucía Fernández",
        "lucia@estudionorte.pe",
        "Revisión del diseño de la landing",
        "Te paso los cambios que comentamos ayer. Adjunto el PDF con la propuesta…",
        ("10:42", "hoy, 10:42", Today),
        true,
        vec![
            Text("¡Hola!"),
            Text("Te paso los cambios que comentamos ayer en la llamada. Ajusté la jerarquía del hero, el titular ahora tiene más aire y los botones usan el color de acento de la marca."),
            List(vec![
                "Titular más corto: «Tu correo, a la velocidad del teclado».",
                "Capturas reales de la app en lugar de ilustraciones.",
                "Sección de atajos de teclado con una mini demo animada.",
            ]),
            Text("Adjunto el PDF con la propuesta completa y los wireframes. ¿Lo vemos el jueves con el resto del equipo?"),
            Text("Un abrazo,\nLucía"),
        ],
    );
    e.labels = vec![Label::Work];
    e.attachments = vec![att("propuesta-v3.pdf", "2.4 MB"), att("wireframes.png", "840 KB")];
    v.push(e);

    let mut e = mail(
        Inbox,
        "Mamá",
        "rosa.mendez@correo.pe",
        "Fotos del viaje a Paracas",
        "Hijito, mira qué lindo estuvo el atardecer. Te mando el video que grabó tu papá…",
        ("09:15", "hoy, 09:15", Today),
        true,
        vec![
            Text("Hijito, mira qué lindo estuvo el atardecer en Paracas. Tu papá lo grabó desde el malecón:"),
            Image { name: "atardecer.gif", picture: Picture::Sunset, rows: 16, animated: true },
            Text("¿Viste cómo se mueven las olas? Para la próxima vienes con nosotros, ya no hay excusa."),
            Text("Besos,\nMamá"),
        ],
    );
    e.starred = true;
    e.labels = vec![Label::Personal];
    e.attachments = vec![att("atardecer.gif", "3.1 MB")];
    v.push(e);

    let mut e = mail(
        Inbox,
        "Oxidado Weekly",
        "hola@oxidado.dev",
        "#212: closures async, ratatui 0.30 y más",
        "Esta semana: lo nuevo de ratatui, un repaso a las closures async y los crates…",
        ("08:00", "hoy, 08:00", Today),
        true,
        vec![
            Banner { title: "OXIDADO WEEKLY", subtitle: "Edición #212 · Lo mejor de Rust en español", color: theme::PEACH },
            Heading("Ratatui 0.30 ya está aquí"),
            Text("La nueva versión divide el proyecto en varios crates más pequeños, mejora el rendimiento del renderizado y añade nuevos widgets. Si tienes una TUI, la migración es casi directa [1]."),
            Heading("Crates de la semana"),
            Table {
                headers: vec!["Crate", "Para qué sirve", "★"],
                rows: vec![
                    vec!["ratatui-image", "Imágenes en la terminal", "1.2k"],
                    vec!["mail-parser", "Parser MIME muy rápido", "340"],
                    vec!["async-imap", "Cliente IMAP asíncrono", "190"],
                    vec!["lettre", "Envío de correo por SMTP", "2.1k"],
                ],
            },
            Heading("Artículo destacado"),
            Text("«Closures async en la práctica»: cuándo usarlas, qué problemas resuelven y por qué ya no necesitas tantos Box<dyn Future> [2]."),
            Button("Leer la edición completa", 3),
            Links(vec![
                "https://oxidado.dev/212/ratatui",
                "https://oxidado.dev/212/async-closures",
                "https://oxidado.dev/212",
            ]),
        ],
    );
    e.newsletter = true;
    v.push(e);

    let mut e = mail(
        Inbox,
        "Banco Andino",
        "avisos@bancoandino.pe",
        "Tu estado de cuenta de noviembre",
        "Ya está disponible tu estado de cuenta. Fecha de pago: 15 de diciembre…",
        ("07:30", "hoy, 07:30", Today),
        false,
        vec![
            Text("Estimado cliente:"),
            Text("Ya está disponible tu estado de cuenta de noviembre. Lo encontrarás adjunto a este correo, protegido con tu número de documento."),
            Table {
                headers: vec!["Concepto", "Monto"],
                rows: vec![
                    vec!["Saldo anterior", "S/ 1,240.00"],
                    vec!["Consumos del mes", "S/ 860.50"],
                    vec!["Pago mínimo", "S/ 95.00"],
                    vec!["Fecha de pago", "15/12/2026"],
                ],
            },
            Text("Este es un correo automático, por favor no respondas a este mensaje."),
        ],
    );
    e.labels = vec![Label::Bills];
    e.attachments = vec![att("estado-cuenta-nov.pdf", "312 KB")];
    v.push(e);

    let mut e = mail(
        Inbox,
        "Diego Ramírez",
        "diego.rmz@correo.pe",
        "Re: ¿Partido el sábado?",
        "Confirmado, somos 9. Falta uno, ¿le dices a tu primo?",
        ("ayer", "ayer, 21:08", Yesterday),
        false,
        vec![
            Text("Confirmado, ya somos 9. Falta uno, ¿le dices a tu primo? La cancha está reservada de 4 a 6."),
            Text("Diego"),
            Quote("El vie, 4 dic 2026, tú escribiste:\n¿Partido el sábado? Yo llevo la pelota."),
        ],
    );
    e.labels = vec![Label::Personal];
    v.push(e);

    let mut e = mail(
        Inbox,
        "Forja",
        "notificaciones@forja.dev",
        "[termail] Nueva issue #12: soporte para Outlook",
        "valeria-t abrió una issue: «¿Hay planes para soportar cuentas de Outlook?»",
        ("ayer", "ayer, 18:30", Yesterday),
        true,
        vec![
            Heading("#12 · Soporte para Outlook"),
            Text("valeria-t abrió una nueva issue en termail:"),
            Quote("¡Hola! Me encanta el proyecto. ¿Hay planes para soportar cuentas de Outlook? Entiendo que Microsoft ya no permite contraseñas de aplicación y que haría falta OAuth2."),
            Text("Responde a este correo o mira la issue en la web [1]."),
            Links(vec!["https://forja.dev/termail/issues/12"]),
        ],
    );
    e.labels = vec![Label::Work];
    v.push(e);

    let mut e = mail(
        Inbox,
        "Viajes Cóndor",
        "ofertas@viajescondor.pe",
        "Ofertas de diciembre: Cusco desde S/ 199",
        "Escápate estas fiestas. Vuelos a Cusco, Arequipa y Huaraz con hasta 40% de descuento…",
        ("ayer", "ayer, 11:02", Yesterday),
        false,
        vec![
            Banner { title: "VIAJES CÓNDOR", subtitle: "Ofertas de diciembre", color: theme::TEAL },
            Image { name: "andes.jpg", picture: Picture::Andes, rows: 10, animated: false },
            Heading("Escápate estas fiestas"),
            Table {
                headers: vec!["Destino", "Desde", "Fechas"],
                rows: vec![
                    vec!["Cusco", "S/ 199", "10 – 20 dic"],
                    vec!["Arequipa", "S/ 159", "12 – 22 dic"],
                    vec!["Huaraz", "S/ 89", "Todo diciembre"],
                ],
            },
            Button("Ver todas las ofertas", 1),
            Links(vec!["https://viajescondor.pe/diciembre"]),
        ],
    );
    e.newsletter = true;
    v.push(e);

    let mut e = mail(
        Inbox,
        "Andrea Salas",
        "andrea.salas@estudionorte.pe",
        "Acta de la reunión del lunes",
        "Adjunto el acta con los acuerdos y los responsables de cada tarea…",
        ("lun", "lunes 30 nov, 16:45", ThisWeek),
        false,
        vec![
            Text("Hola a todos:"),
            Text("Adjunto el acta de la reunión del lunes con los acuerdos y los responsables de cada tarea. Revisen que sus fechas estén bien."),
            List(vec![
                "Lucía: propuesta de landing (jueves).",
                "Tú: prototipo de la interfaz de termail (viernes).",
                "Andrea: plan de lanzamiento (próxima semana).",
            ]),
            Text("Gracias,\nAndrea"),
        ],
    );
    e.labels = vec![Label::Work];
    e.attachments = vec![att("acta-30-nov.docx", "48 KB")];
    v.push(e);

    let mut e = mail(
        Inbox,
        "Tienda Nimbus",
        "pedidos@nimbus.pe",
        "Tu pedido #48213 está en camino",
        "Tu teclado mecánico salió del almacén. Llegará entre el 8 y el 9 de diciembre…",
        ("dom", "domingo 29 nov, 12:10", ThisWeek),
        false,
        vec![
            Heading("¡Tu pedido está en camino!"),
            Text("Tu pedido #48213 salió de nuestro almacén y llegará entre el 8 y el 9 de diciembre."),
            Table {
                headers: vec!["Producto", "Cant.", "Precio"],
                rows: vec![
                    vec!["Teclado mecánico 75%", "1", "S/ 389.00"],
                    vec!["Keycaps PBT", "1", "S/ 79.00"],
                    vec!["Envío", "", "Gratis"],
                ],
            },
            Button("Seguir mi pedido", 1),
            Links(vec!["https://nimbus.pe/pedidos/48213"]),
        ],
    );
    e.starred = true;
    v.push(e);

    let mut e = mail(
        Inbox,
        "Café Dev Semanal",
        "boletin@cafedev.io",
        "Cómo diseñar una buena CLI, en 7 reglas",
        "Las herramientas de terminal que más gente usa tienen algo en común…",
        ("sáb", "sábado 28 nov, 09:00", ThisWeek),
        false,
        vec![
            Banner { title: "CAFÉ DEV", subtitle: "El boletín de los sábados", color: theme::MAUVE },
            Heading("Cómo diseñar una buena CLI, en 7 reglas"),
            Text("Las herramientas de terminal que más gente usa tienen algo en común: se pueden aprender sin leer el manual. Esta semana repasamos las reglas que siguen [1]."),
            List(vec![
                "Muestra siempre qué teclas puedes pulsar.",
                "Responde en menos de 100 ms.",
                "Nunca pierdas el trabajo del usuario.",
            ]),
            Links(vec!["https://cafedev.io/cli-7-reglas"]),
        ],
    );
    e.newsletter = true;
    v.push(e);

    let mut e = mail(
        Inbox,
        "Carlos Mendoza",
        "carlos@mendoza.studio",
        "Factura #0231: diseño de logo",
        "Te envío la factura del diseño del logo de termail. ¡Gracias por la confianza!",
        ("3 dic", "jueves 3 dic, 10:20", Earlier),
        false,
        vec![
            Text("¡Hola!"),
            Text("Te envío la factura #0231 por el diseño del logo de termail. Puedes pagarla por transferencia cuando te venga bien."),
            Text("¡Gracias por la confianza!\nCarlos"),
        ],
    );
    e.labels = vec![Label::Bills, Label::Work];
    e.attachments = vec![att("factura-0231.pdf", "96 KB"), att("logo-termail.svg", "12 KB")];
    v.push(e);

    // ── Nuevos remitentes ───────────────────────────────────────────────
    v.push(mail(
        Screener,
        "Valeria Torres",
        "valeria.t@correo.pe",
        "Hola, te escribo por tu proyecto open source",
        "Vi termail en Forja y me encantaría colaborar con el soporte para Outlook…",
        ("11:58", "hoy, 11:58", Today),
        true,
        vec![
            Text("¡Hola! Vi termail en Forja y me encantaría colaborar. Tengo experiencia con OAuth2 y Microsoft Entra, así que podría encargarme del soporte para Outlook."),
            Text("¿Te parece si lo hablamos en la issue #12?"),
            Text("Saludos,\nValeria"),
        ],
    ));
    v.push(mail(
        Screener,
        "Martín Quispe",
        "martin@talentoremoto.io",
        "Oportunidad: Rust developer, 100% remoto",
        "Estamos buscando personas con experiencia en Rust y async para un equipo…",
        ("ayer", "ayer, 15:20", Yesterday),
        true,
        vec![
            Text("Hola, ¿qué tal?"),
            Text("Estamos buscando personas con experiencia en Rust y programación asíncrona para un equipo de infraestructura. Es 100% remoto y con horario flexible."),
            Text("¿Tendrías 20 minutos esta semana para conversar?"),
        ],
    ));
    v.push(mail(
        Screener,
        "Súper Premios",
        "ganador@super-premios.biz",
        "¡¡Has sido seleccionado para un premio!!",
        "Felicidades, solo tienes que confirmar tus datos en las próximas 24 horas…",
        ("lun", "lunes 30 nov, 03:12", ThisWeek),
        true,
        vec![Text("¡¡FELICIDADES!! Has sido seleccionado. Solo tienes que confirmar tus datos en las próximas 24 horas para reclamar tu premio.")],
    ));

    // ── Enviados, borradores y archivo ──────────────────────────────────
    let mut e = mail(
        Sent,
        "Lucía Fernández",
        "lucia@estudionorte.pe",
        "Re: Revisión del diseño de la landing",
        "¡Me encanta! Solo cambiaría el color de los botones secundarios…",
        ("10:58", "hoy, 10:58", Today),
        false,
        vec![Text("¡Me encanta! Solo cambiaría el color de los botones secundarios. El jueves me viene perfecto.")],
    );
    e.to = "lucia@estudionorte.pe";
    v.push(e);

    let mut e = mail(
        Drafts,
        "Andrea Salas",
        "andrea.salas@estudionorte.pe",
        "Prototipo de termail",
        "Te comparto el prototipo de la interfaz para que lo revises antes del viernes…",
        ("09:40", "hoy, 09:40", Today),
        false,
        vec![Text("Te comparto el prototipo de la interfaz para que lo revises antes del viernes…")],
    );
    e.to = "andrea.salas@estudionorte.pe";
    v.push(e);

    v.push(mail(
        Archive,
        "Forja",
        "notificaciones@forja.dev",
        "[termail] Bienvenida a tu nuevo repositorio",
        "Tu repositorio termail está listo. Estos son los siguientes pasos…",
        ("1 dic", "martes 1 dic, 08:00", Earlier),
        false,
        vec![Text("Tu repositorio termail está listo. Estos son los siguientes pasos para empezar.")],
    ));

    v
}

pub fn newsletters() -> Vec<Newsletter> {
    let n = |name, addr, count, frequency| Newsletter {
        name,
        addr,
        count,
        frequency,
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
