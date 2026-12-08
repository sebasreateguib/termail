mod app;
mod backend;
mod credentials;
mod dates;
mod folders;
mod fuzzy;
mod imap;
mod imap_backend;
mod login;
mod mock;
mod mime;
mod model;
mod provider;
mod snapshot;
mod theme;
mod ui;

use std::io;
use std::time::Duration;

use crossterm::event::{self, Event, KeyEventKind};
use ratatui::DefaultTerminal;

use app::App;
use backend::Mailbox;

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--snapshot") => return snapshot::run(&args[2..]),
        Some("login") => return login::run(&args[2..]),
        Some("logout") => return login::logout(),
        Some("folders") => return folders::run(),
        _ => {}
    }

    let mailbox = match load_mailbox(args.iter().any(|a| a == "--mock")) {
        Ok(m) => m,
        Err(e) => login::fail(e),
    };
    ratatui::run(|terminal| run(terminal, mailbox))
}

/// El correo real si hay una sesión iniciada; si no, datos de prueba.
fn load_mailbox(force_mock: bool) -> io::Result<Mailbox> {
    if !force_mock {
        match credentials::load_default() {
            Ok(Some(creds)) => {
                eprintln!("Cargando el correo de {}…", creds.address);
                return imap_backend::load_blocking(&creds).map_err(|e| {
                    io::Error::other(format!("no se pudo cargar el correo de {}: {e}\n  (con `termail --mock` ves la interfaz con datos de prueba)", creds.address))
                });
            }
            Ok(None) => eprintln!("No hay sesión iniciada: se muestran datos de prueba (usa `termail login`)."),
            Err(e) => eprintln!("No se pudo leer el llavero ({e}): se muestran datos de prueba."),
        }
    }
    backend::load_blocking(&mock::MockBackend)
}

fn run(terminal: &mut DefaultTerminal, mailbox: Mailbox) -> io::Result<()> {
    let mut app = App::new(mailbox);
    while !app.quit {
        app.tick();
        terminal.draw(|frame| ui::draw(frame, &mut app))?;

        // Espera poco para que las animaciones (GIFs, cursor) sigan vivas.
        if event::poll(Duration::from_millis(33))? {
            while event::poll(Duration::ZERO)? {
                if let Event::Key(key) = event::read()?
                    && key.kind == KeyEventKind::Press
                {
                    app.on_key(key);
                }
            }
        }
    }
    Ok(())
}
