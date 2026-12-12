//! Modo de desarrollo: dibuja una pantalla en memoria y la guarda como JSON
//! (símbolo y colores de cada celda) para poder generar capturas.
//!
//! Uso: `termail --snapshot <escena> <ancho> <alto> <salida.json>`

use std::fmt::Write as _;
use std::io;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};

use crate::app::{App, Focus};
use crate::ui;

pub const SCENES: &[&str] = &[
    "splash", "empty", "main", "photo", "newsletter", "screener", "search", "newsletters", "compose", "attach", "forward", "sending", "help", "medium", "connecting", "syncing", "offline",
];

fn press(app: &mut App, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn typing(app: &mut App, s: &str) {
    for c in s.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn setup(scene: &str) -> App {
    let mailbox = crate::backend::load_blocking(&crate::mock::MockBackend).expect("datos de prueba");
    let mut app = App::new(mailbox);
    app.splash = None;
    match scene {
        "splash" => {
            app.splash = Instant::now().checked_sub(Duration::from_millis(1300));
        }
        "empty" => {
            // La carpeta Spam está vacía.
            app.focus = Focus::Sidebar;
            for _ in 0..6 {
                press(&mut app, KeyCode::Char('j'));
            }
        }
        "photo" => {
            press(&mut app, KeyCode::Char('j'));
            press(&mut app, KeyCode::Enter);
        }
        "newsletter" => {
            press(&mut app, KeyCode::Char('j'));
            press(&mut app, KeyCode::Char('j'));
            press(&mut app, KeyCode::Enter);
        }
        "screener" => {
            app.focus = Focus::Sidebar;
            press(&mut app, KeyCode::Char('j'));
            press(&mut app, KeyCode::Enter);
        }
        "search" => {
            press(&mut app, KeyCode::Char('/'));
            typing(&mut app, "rust");
        }
        "newsletters" => {
            press(&mut app, KeyCode::Char('U'));
            press(&mut app, KeyCode::Char(' '));
            press(&mut app, KeyCode::Char(' '));
            press(&mut app, KeyCode::Char(' '));
            press(&mut app, KeyCode::Char('k'));
            app.toast = None;
        }
        "compose" => {
            press(&mut app, KeyCode::Char('c'));
            typing(&mut app, "andrea.salas@estudionorte.pe");
            press(&mut app, KeyCode::Tab);
            typing(&mut app, "Prototipo de la interfaz");
            press(&mut app, KeyCode::Tab);
            typing(&mut app, "¡Hola Andrea!");
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Enter);
            typing(&mut app, "Te paso el prototipo de termail para que lo revises antes del viernes. Adjunto una captura de la vista principal.");
            if let crate::app::Overlay::Compose(s) = &mut app.overlay {
                s.attachments.push(crate::backend::Attached {
                    name: "captura-termail.png".into(),
                    size: "1.2 MB".into(),
                    bytes: 1_258_291,
                    source: crate::backend::Source::File("/tmp/captura-termail.png".into()),
                });
            }
        }
        "attach" => {
            press(&mut app, KeyCode::Char('c'));
            typing(&mut app, "andrea.salas@estudionorte.pe");
            app.on_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
            typing(&mut app, "~/Documentos/prototipo-term");
        }
        "forward" => {
            press(&mut app, KeyCode::Char('f'));
            typing(&mut app, "andrea.salas@estudionorte.pe");
            press(&mut app, KeyCode::Tab);
            press(&mut app, KeyCode::Tab);
            typing(&mut app, "Andrea, mira lo que nos manda Lucía.");
            app.toast = None;
        }
        "sending" => {
            press(&mut app, KeyCode::Char('c'));
            typing(&mut app, "lucia@estudionorte.pe");
            press(&mut app, KeyCode::Tab);
            typing(&mut app, "Re: Revisión del diseño");
            press(&mut app, KeyCode::Tab);
            typing(&mut app, "¡Perfecto, nos vemos el jueves!");
            app.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
            if let Some(p) = app.pending.as_mut() {
                p.started = Instant::now().checked_sub(Duration::from_millis(2200)).unwrap();
            }
        }
        "help" => press(&mut app, KeyCode::Char('?')),
        // Con cuenta real: la pantalla de inicio mientras llegan los primeros correos.
        "connecting" => {
            let worker = crate::worker::spawn::<crate::mock::MockBackend, _, _>(crate::worker::Plan::default(), std::future::pending);
            app = App::connecting(app.account.clone(), worker);
            app.sync.status = "Descargando Bandeja de entrada…".into();
            app.sync.inbox_loaded = 50;
            app.sync.inbox_target = 200;
            app.splash = Instant::now().checked_sub(Duration::from_millis(1300));
        }
        // La interfaz ya usable mientras sigue descargando el resto.
        "syncing" => {
            app.sync.phase = crate::sync::Phase::Loading;
            app.sync.status = "Descargando Enviados…".into();
        }
        "offline" => app.sync.phase = crate::sync::Phase::Failed("no se pudo conectar con imap.gmail.com".into()),
        _ => {}
    }
    app.frame = 24;
    app
}

fn color(c: Color) -> String {
    match c {
        Color::Rgb(r, g, b) => format!("\"#{r:02x}{g:02x}{b:02x}\""),
        _ => "null".into(),
    }
}

pub fn run(args: &[String]) -> io::Result<()> {
    let usage = || io::Error::other(format!("uso: --snapshot <{}> <ancho> <alto> <salida.json>", SCENES.join("|")));
    let [scene, w, h, out] = args else { return Err(usage()) };
    let w: u16 = w.parse().map_err(|_| usage())?;
    let h: u16 = h.parse().map_err(|_| usage())?;

    let mut app = setup(scene);
    let Ok(mut terminal) = Terminal::new(TestBackend::new(w, h));
    // Dos pasadas: el desplazamiento de la lista se calcula al dibujar.
    for _ in 0..2 {
        let Ok(_) = terminal.draw(|f| ui::draw(f, &mut app));
    }

    let buf = terminal.backend().buffer();
    let mut json = format!("{{\"w\":{w},\"h\":{h},\"cells\":[");
    for y in 0..h {
        for x in 0..w {
            let cell = &buf[(x, y)];
            let sym = cell.symbol().replace('\\', "\\\\").replace('"', "\\\"");
            let mut m = 0;
            if cell.modifier.contains(Modifier::BOLD) {
                m |= 1;
            }
            if cell.modifier.contains(Modifier::ITALIC) {
                m |= 2;
            }
            if cell.modifier.contains(Modifier::UNDERLINED) {
                m |= 4;
            }
            if cell.modifier.contains(Modifier::CROSSED_OUT) {
                m |= 8;
            }
            if x > 0 || y > 0 {
                json.push(',');
            }
            let _ = write!(json, "[\"{sym}\",{},{},{m}]", color(cell.fg), color(cell.bg));
        }
    }
    json.push_str("]}");
    std::fs::write(out, json)
}
