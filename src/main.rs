mod app;
mod backend;
mod credentials;
mod dates;
mod fuzzy;
mod imap;
mod login;
mod mock;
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
        _ => {}
    }

    // Mientras no haya backend IMAP, la interfaz se alimenta con datos de prueba.
    let mailbox = backend::load_blocking(&mock::MockBackend)?;
    ratatui::run(|terminal| run(terminal, mailbox))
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
