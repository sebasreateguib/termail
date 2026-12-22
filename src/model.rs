//! Tipos de dominio: lo que la interfaz sabe del correo.
//!
//! No dependen de ningún backend. Cada backend (IMAP, datos de prueba…) se
//! encarga de traducir lo suyo a estos tipos.

use jiff::Timestamp;
use ratatui::style::Color;

use crate::theme;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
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

/// Las pestañas en que se reparte la bandeja de entrada. Las decide Gmail. El orden es
/// el de la interfaz y el de la descarga.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub enum Tab {
    #[default]
    Primary,
    Promotions,
    Social,
    Updates,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::Primary, Tab::Promotions, Tab::Social, Tab::Updates];

    pub fn name(self) -> &'static str {
        match self {
            Tab::Primary => "Principal",
            Tab::Promotions => "Promociones",
            Tab::Social => "Social",
            Tab::Updates => "Notificaciones",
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
    pub size: String,
    /// Su número en la estructura MIME del mensaje (`[2]`, `[1, 3]`…), para poder
    /// descargarlo al reenviar. Vacío si no se sabe (datos de prueba, copias locales).
    pub part: Vec<u32>,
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
    Text(String),
    Heading(String),
    /// Cabecera de color de una newsletter en HTML.
    Banner { title: String, subtitle: String, color: Color },
    Image { name: String, picture: Picture, rows: u16, animated: bool },
    Table { headers: Vec<String>, rows: Vec<Vec<String>> },
    Quote(String),
    /// Botón de un correo HTML; el número es el enlace al que apunta.
    Button(String, usize),
    Links(Vec<String>),
    List(Vec<String>),
}

#[derive(Clone, Debug)]
pub struct Email {
    /// Identificador local, único mientras la aplicación está abierta. Lo pone la
    /// interfaz (los backends dejan 0): no cambia aunque el correo cambie de carpeta.
    pub id: u64,
    pub folder: Folder,
    /// En qué pestaña está, si está en la bandeja de entrada.
    pub tab: Tab,
    /// Identificador del mensaje en su carpeta del servidor (0 si aún no se sabe).
    pub uid: u32,
    /// Nombre y dirección de quien escribe. En Enviados y Borradores, de a quien
    /// se escribe (así se muestran en la lista).
    pub from: String,
    pub addr: String,
    pub to: String,
    pub subject: String,
    pub preview: String,
    /// Cuándo llegó. La interfaz calcula de aquí "10:42", "ayer" y el grupo.
    pub received_at: Timestamp,
    pub unread: bool,
    pub starred: bool,
    pub labels: Vec<Label>,
    pub attachments: Vec<Attachment>,
    pub body: Vec<Block>,
    /// Si `body` es solo el principio del texto: cuánto pesa el texto entero.
    pub partial: Option<u32>,
    /// La cabecera `Message-ID` (sin `<>`), para que una respuesta quede en el mismo hilo.
    pub message_id: Option<String>,
    /// La cabecera `In-Reply-To` (sin `<>`): al seguir un borrador de respuesta, la
    /// respuesta sigue en su hilo.
    pub in_reply_to: Option<String>,
}

/// La cuenta con la que se inició sesión.
#[derive(Clone, Debug)]
pub struct Account {
    pub address: String,
}
