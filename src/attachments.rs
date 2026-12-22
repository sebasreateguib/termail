//! Abrir y guardar los adjuntos de un correo recibido.
//!
//! El nombre y el contenido los elige quien envía el correo, así que no se confía en
//! ellos: el nombre se limpia, nunca se sobrescribe un archivo, los archivos quedan
//! marcados como descargados (para que macOS los revise) y solo se abren tipos de
//! documento conocidos. Lo demás se puede guardar, y ya decide el usuario.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use crossterm::event::{KeyCode, KeyEvent};

use crate::app::{App, Overlay, ToastKind};
use crate::model::Attachment;
use crate::worker::Request;

/// Lo que se abre con `o`: documentos, imágenes, audio y vídeo. No están los que pueden
/// llevar programas o macros (`.command`, `.dmg`, `.docm`…) ni las páginas web.
const OPENABLE: &[&str] = &[
    "pdf", "png", "jpg", "jpeg", "gif", "webp", "heic", "bmp", "tif", "tiff", "txt", "md", "csv", "log", "rtf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt",
    "ods", "odp", "pages", "numbers", "key", "epub", "ics", "vcf", "mp3", "m4a", "wav", "aac", "ogg", "mp4", "mov", "m4v", "webm",
];
/// Un nombre de archivo no puede pasar de 255 bytes; se deja sitio para " (2)".
const MAX_NAME: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FileAction {
    Open,
    Save,
}

/// La ventana para elegir uno, cuando el correo trae varios.
pub struct PickerState {
    /// El `id` del correo: su posición puede cambiar con la ventana abierta.
    pub email: u64,
    pub action: FileAction,
    pub selected: usize,
}

#[derive(Debug, PartialEq)]
struct Download {
    email: u64,
    part: Vec<u32>,
    name: String,
    action: FileAction,
}

pub struct Files {
    last_id: u64,
    /// Lo pedido al servidor que aún no llegó.
    pending: HashMap<u64, Download>,
    /// Dónde se guardan. `None` si no se sabe cuál es la carpeta personal.
    downloads: Option<PathBuf>,
    /// Con qué se abre un archivo (las pruebas ponen otra cosa).
    open: fn(&Path) -> io::Result<()>,
}

impl Default for Files {
    fn default() -> Self {
        Self { last_id: 0, pending: HashMap::new(), downloads: std::env::var_os("HOME").map(|h| Path::new(&h).join("Downloads")), open: open_with_system }
    }
}

impl Files {
    pub fn in_flight(&self) -> usize {
        self.pending.len()
    }
}

impl App {
    /// `o` y `S`: con un adjunto lo hace ya; con varios, pregunta cuál.
    pub(crate) fn attachment_action(&mut self, action: FileAction) {
        let Some(e) = self.current() else { return };
        match e.attachments.len() {
            0 => self.toast("This email has no attachments", ToastKind::Info),
            1 => self.fetch_attachment(e.id, 0, action),
            _ => self.overlay = Overlay::Files(PickerState { email: e.id, action, selected: 0 }),
        }
    }

    pub(crate) fn on_key_files(&mut self, mut state: PickerState, key: KeyEvent) {
        let Some(count) = self.emails.iter().find(|e| e.id == state.email).map(|e| e.attachments.len()) else {
            self.toast("That email is no longer there", ToastKind::Info);
            return;
        };
        let last = count.saturating_sub(1);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return,
            KeyCode::Char('j') | KeyCode::Down | KeyCode::Tab => state.selected = (state.selected + 1).min(last),
            KeyCode::Char('k') | KeyCode::Up | KeyCode::BackTab => state.selected = state.selected.saturating_sub(1),
            // Dentro de la ventana, `o` y `S` valen aunque se abriera con la otra.
            KeyCode::Enter => return self.fetch_attachment(state.email, state.selected, state.action),
            KeyCode::Char('o') => return self.fetch_attachment(state.email, state.selected, FileAction::Open),
            KeyCode::Char('S') => return self.fetch_attachment(state.email, state.selected, FileAction::Save),
            _ => {}
        }
        self.overlay = Overlay::Files(state);
    }

    /// Pide al servidor un adjunto. Al llegar se abre o se guarda.
    fn fetch_attachment(&mut self, email: u64, n: usize, action: FileAction) {
        let Some(i) = self.emails.iter().position(|e| e.id == email) else { return };
        let Some(Attachment { name, part, .. }) = self.emails[i].attachments.get(n).cloned() else { return };
        if action == FileAction::Open && !can_open(&name) {
            self.toast("termail doesn't open this type of file: press S to save it", ToastKind::Warning);
            return;
        }
        let Some(worker) = &self.worker else {
            self.toast("This is sample data: there is no file to download", ToastKind::Info);
            return;
        };
        if self.changes.is_moving(email) {
            self.busy(i);
            return;
        }
        let (folder, uid) = (self.emails[i].folder, self.emails[i].uid);
        if uid == 0 || part.is_empty() {
            self.toast("This email isn't on the server yet: try again in a moment", ToastKind::Warning);
            return;
        }
        let download = Download { email, part: part.clone(), name, action };
        if self.files.pending.values().any(|d| *d == download) {
            return;
        }
        let id = self.files.last_id + 1;
        if worker.request(Request::Attachment { id, folder, uid, part }) {
            self.toast(format!("Downloading {}…", clean_name(&download.name)), ToastKind::Info);
            self.files.last_id = id;
            self.files.pending.insert(id, download);
        } else {
            self.toast("No connection to the server: close termail and open it again", ToastKind::Warning);
        }
    }

    pub(crate) fn apply_attachment(&mut self, id: u64, result: Result<Vec<u8>, String>) {
        let Some(d) = self.files.pending.remove(&id) else { return };
        let done = result.and_then(|data| match d.action {
            FileAction::Save => {
                let dir = self.files.downloads.clone().ok_or("the Downloads folder wasn't found")?;
                let path = store(&dir, &d.name, &data).map_err(|e| e.to_string())?;
                Ok(format!("Saved to Downloads: {}", path.file_name().unwrap_or_default().to_string_lossy()))
            }
            FileAction::Open => {
                let path = private_dir().and_then(|dir| store(&dir, &d.name, &data)).map_err(|e| e.to_string())?;
                (self.files.open)(&path).map_err(|e| e.to_string())?;
                Ok(format!("Opened {}", clean_name(&d.name)))
            }
        });
        match done {
            Ok(message) => self.toast(message, ToastKind::Success),
            Err(why) => {
                let verb = if d.action == FileAction::Save { "save" } else { "open" };
                self.toast(format!("Couldn't {verb} {}: {why}", clean_name(&d.name)), ToastKind::Warning);
            }
        }
    }

    /// Se perdió la conexión: lo que se estaba descargando ya no va a llegar.
    pub(crate) fn fail_downloads(&mut self) {
        self.files.pending.clear();
    }
}

/// ¿Es de un tipo que se puede abrir sin riesgo de ejecutar algo?
fn can_open(name: &str) -> bool {
    let name = clean_name(name);
    Path::new(&name).extension().is_some_and(|e| OPENABLE.contains(&e.to_string_lossy().to_lowercase().as_str()))
}

/// El nombre que propone el correo, convertido en un nombre de archivo sin sorpresas:
/// sin rutas, sin ocultarlo con un punto y sin caracteres invisibles o que inviertan el
/// texto (`fdp.command` podría leerse como otra cosa).
fn clean_name(name: &str) -> String {
    let visible: String = name
        .chars()
        .filter(|c| !matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'))
        .map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':') { '_' } else { c })
        .collect();
    let name = visible.trim_start_matches(|c: char| c == '.' || c.is_whitespace()).trim_end_matches(|c: char| c == '.' || c.is_whitespace());
    if name.is_empty() {
        return "attachment".into();
    }
    if name.len() <= MAX_NAME {
        return name.into();
    }
    // Se acorta por el medio: la extensión dice qué es.
    let (stem, ext) = split_ext(name);
    let ext = if ext.len() <= 20 { ext } else { "" };
    let mut cut = MAX_NAME - ext.len();
    while !stem.is_char_boundary(cut.min(stem.len())) {
        cut -= 1;
    }
    format!("{}{ext}", &stem[..cut.min(stem.len())])
}

/// `("informe", ".pdf")`. Sin extensión, la segunda parte va vacía.
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    }
}

/// Escribe un archivo nuevo en `dir`. Si ya hay uno con ese nombre, prueba con
/// "informe (2).pdf", "informe (3).pdf"…
fn store(dir: &Path, name: &str, data: &[u8]) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let name = clean_name(name);
    let (stem, ext) = split_ext(&name);
    for n in 1..1000 {
        let path = dir.join(if n == 1 { name.clone() } else { format!("{stem} ({n}){ext}") });
        // `create_new` falla si existe: así no se pisa nada, ni siguiendo un enlace.
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        if let Err(e) = file.write_all(data) {
            let _ = fs::remove_file(&path);
            return Err(e);
        }
        quarantine(&path);
        return Ok(path);
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "there are too many files with that name"))
}

/// Una carpeta temporal nueva que solo puede leer el usuario. La vacía el sistema.
fn private_dir() -> io::Result<PathBuf> {
    // El contador hace falta: dos seguidas pueden caer en el mismo instante del reloj.
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let unique = format!("termail-{}-{}-{}", std::process::id(), jiff::Timestamp::now().as_nanosecond(), NEXT.fetch_add(1, Ordering::Relaxed));
    let dir = std::env::temp_dir().join(unique);
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir)?;
    Ok(dir)
}

/// Lo marca como descargado, igual que un navegador: macOS lo revisa antes de abrirlo.
fn quarantine(path: &Path) {
    if cfg!(target_os = "macos") {
        let value = format!("0081;{:x};termail;", jiff::Timestamp::now().as_second());
        let _ = Command::new("/usr/bin/xattr").args(["-w", "com.apple.quarantine", &value]).arg(path).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
}

fn open_with_system(path: &Path) -> io::Result<()> {
    let program = if cfg!(target_os = "macos") { "/usr/bin/open" } else { "xdg-open" };
    // Sin salida: escribiría encima de la interfaz.
    let status = Command::new(program).arg(path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status()?;
    if status.success() { Ok(()) } else { Err(io::Error::other("no app can open it")) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::MockBackend;
    use crate::worker::{self, Plan};
    use crossterm::event::KeyModifiers;
    use std::time::{Duration, Instant};

    fn press(app: &mut App, c: KeyCode) {
        app.on_key(KeyEvent::new(c, KeyModifiers::NONE));
    }

    fn toast(app: &App) -> String {
        app.toast.as_ref().map(|t| t.message.clone()).unwrap_or_default()
    }

    fn tick_until(app: &mut App, done: impl Fn(&App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(app) {
            assert!(Instant::now() < deadline, "no llegó al estado esperado: {}", toast(app));
            app.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn part(name: &str, n: u32) -> Attachment {
        Attachment { name: name.into(), size: "1 KB".into(), part: vec![n] }
    }

    /// Conectada al servidor de prueba, con estos adjuntos en el primer correo.
    fn app_with(attachments: Vec<Attachment>) -> App {
        let account = crate::model::Account { address: "yo@ejemplo.com".into() };
        let mut app = App::connecting(account, worker::spawn(Plan::default(), || async { Ok(MockBackend) }));
        tick_until(&mut app, |a| a.sync.phase == crate::sync::Phase::Done);
        app.splash = None;
        app.toast = None;
        app.files.downloads = Some(private_dir().unwrap());
        let i = app.current_index().unwrap();
        app.emails[i].attachments = attachments;
        app
    }

    fn saved(app: &App) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(app.files.downloads.as_ref().unwrap()).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
        v.sort();
        v
    }

    #[test]
    fn names_from_an_email_are_made_safe() {
        for (given, clean) in [
            ("informe.pdf", "informe.pdf"),
            ("Presupuesto año 2026.xlsx", "Presupuesto año 2026.xlsx"),
            ("../../.zshrc", "_.._.zshrc"),
            ("/etc/passwd", "_etc_passwd"),
            (".bashrc", "bashrc"),
            ("a:b\\c\n.txt", "a_b_c_.txt"),
            ("foto\u{202e}gpj.command", "fotogpj.command"),
            ("  ..  ", "attachment"),
            ("", "attachment"),
        ] {
            assert_eq!(clean_name(given), clean, "{given:?}");
        }
        let long = clean_name(&format!("{}.pdf", "ñ".repeat(300)));
        assert!(long.len() <= MAX_NAME && long.ends_with("ñ.pdf"), "{long}");
    }

    #[test]
    fn only_known_documents_are_opened() {
        for ok in ["a.pdf", "FOTO.JPG", "acta.docx"] {
            assert!(can_open(ok), "{ok}");
        }
        for no in ["a.command", "a.pdf.app", "a.dmg", "a.docm", "a.html", "a.sh", "sinextension", "a.pdf\u{202e}.terminal", ""] {
            assert!(!can_open(no), "{no}");
        }
    }

    #[test]
    fn every_private_folder_is_a_new_one() {
        let dirs: Vec<PathBuf> = (0..200).map(|_| private_dir().unwrap()).collect();
        for d in dirs {
            fs::remove_dir(d).unwrap();
        }
    }

    #[test]
    fn storing_never_overwrites() {
        let dir = private_dir().unwrap();
        fs::write(dir.join("acta.pdf"), "el de antes").unwrap();
        let second = store(&dir, "acta.pdf", b"nuevo").unwrap();
        let third = store(&dir, "acta.pdf", b"otro").unwrap();
        assert_eq!((second.file_name().unwrap(), third.file_name().unwrap()), ("acta (2).pdf".as_ref(), "acta (3).pdf".as_ref()));
        assert_eq!(fs::read(dir.join("acta.pdf")).unwrap(), b"el de antes");
        assert_eq!(fs::read(second).unwrap(), b"nuevo");
        #[cfg(target_os = "macos")]
        {
            let out = Command::new("/usr/bin/xattr").arg("-p").arg("com.apple.quarantine").arg(third).output().unwrap();
            assert!(out.status.success(), "queda marcado como descargado");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn s_saves_the_only_attachment() {
        let mut app = app_with(vec![part("acta.pdf", 2)]);
        press(&mut app, KeyCode::Char('S'));
        assert_eq!(toast(&app), "Downloading acta.pdf…");
        assert_eq!(app.files.in_flight(), 1);
        // Pulsarla otra vez mientras baja no lo guarda dos veces.
        press(&mut app, KeyCode::Char('S'));
        assert_eq!(app.files.in_flight(), 1);
        tick_until(&mut app, |a| a.files.in_flight() == 0);
        assert_eq!(toast(&app), "Saved to Downloads: acta.pdf");
        assert_eq!(saved(&app), vec!["acta.pdf"]);
        fs::remove_dir_all(app.files.downloads.clone().unwrap()).unwrap();
        app.shutdown();
    }

    #[test]
    fn with_several_it_asks_which_one() {
        let mut app = app_with(vec![part("uno.pdf", 2), part("dos.zip", 3)]);
        press(&mut app, KeyCode::Char('o'));
        assert!(matches!(app.overlay, Overlay::Files(PickerState { selected: 0, action: FileAction::Open, .. })));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);
        // Un zip no se abre, pero se puede guardar.
        assert!(toast(&app).contains("press S to save it") && app.files.in_flight() == 0);
        press(&mut app, KeyCode::Char('o'));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('S'));
        assert!(matches!(app.overlay, Overlay::None));
        tick_until(&mut app, |a| a.files.in_flight() == 0);
        assert_eq!(saved(&app), vec!["dos.zip"]);
        fs::remove_dir_all(app.files.downloads.clone().unwrap()).unwrap();
        app.shutdown();
    }

    #[test]
    fn o_opens_a_private_copy() {
        fn check(path: &Path) -> io::Result<()> {
            assert_eq!(fs::read(path)?, b"contenido de prueba");
            fs::remove_dir_all(path.parent().unwrap())
        }
        let mut app = app_with(vec![part("acta.pdf", 2)]);
        app.files.open = check;
        press(&mut app, KeyCode::Char('o'));
        tick_until(&mut app, |a| a.files.in_flight() == 0);
        assert_eq!(toast(&app), "Opened acta.pdf");
        assert!(saved(&app).is_empty(), "abrir no deja nada en Descargas");
        app.files.open = |_| Err(io::Error::other("no app can open it"));
        press(&mut app, KeyCode::Char('o'));
        tick_until(&mut app, |a| a.files.in_flight() == 0);
        assert_eq!(toast(&app), "Couldn't open acta.pdf: no app can open it");
        app.shutdown();
    }

    #[test]
    fn problems_are_explained() {
        let mut app = app_with(vec![]);
        press(&mut app, KeyCode::Char('o'));
        assert_eq!(toast(&app), "This email has no attachments");
        let i = app.current_index().unwrap();
        app.emails[i].attachments = vec![part("acta.pdf", 2)];
        app.emails[i].uid = MockBackend::MISSING_UID;
        press(&mut app, KeyCode::Char('S'));
        tick_until(&mut app, |a| a.files.in_flight() == 0);
        assert!(toast(&app).starts_with("Couldn't save acta.pdf: ") && toast(&app).contains("no longer exists"), "{}", toast(&app));
        app.emails[i].uid = 0;
        press(&mut app, KeyCode::Char('S'));
        assert!(toast(&app).contains("isn't on the server yet"));
        app.shutdown();
    }
}
