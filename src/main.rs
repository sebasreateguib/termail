mod app;
mod attachments;
mod changes;
mod compose;
mod backend;
mod cache;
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
mod smtp;
mod sync;
mod snapshot;
mod theme;
mod worker;
mod ui;

use std::io;
use std::time::Duration;

use crossterm::event::{self, Event, KeyEventKind};
use ratatui::DefaultTerminal;

use app::App;

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--snapshot") => return snapshot::run(&args[2..]),
        Some("login") => return login::run(&args[2..]),
        Some("logout") => return login::logout(),
        Some("folders") => return folders::run(),
        _ => {}
    }

    let mut app = match build_app(args.iter().any(|a| a == "--mock")) {
        Ok(app) => app,
        Err(e) => login::fail(e),
    };
    let result = ratatui::run(|terminal| run(terminal, &mut app));
    // Cierra la sesión con el servidor (si la hay) antes de salir.
    app.shutdown();
    result
}

/// Con una sesión iniciada, la aplicación se conecta al servidor en segundo plano y
/// se va llenando sola. Sin sesión (o con `--mock`), usa datos de prueba.
fn build_app(force_mock: bool) -> io::Result<App> {
    if !force_mock {
        match credentials::load_default() {
            Ok(Some(creds)) => {
                let account = model::Account { address: creds.address.clone() };
                let plan = worker::Plan::default();
                // Lo que se vio la última vez sale ya; el servidor dirá qué cambió.
                let (cache, saved) = cache::open_default(&creds.address, plan.keep()).unzip();
                let saved = saved.unwrap_or_default();
                let searcher = cache.as_ref().and_then(cache::Cache::searcher);
                let worker = worker::spawn_with(plan, cache, cache::uids_of(&saved.emails), move || async move { imap_backend::ImapBackend::connect(&creds).await });
                let mut app = App::connecting(account, worker);
                app.restore(saved);
                app.searchable = searcher.as_ref().and_then(cache::Searcher::coverage);
                app.searcher = searcher;
                return Ok(app);
            }
            Ok(None) => eprintln!("Not signed in: showing sample data (use `termail login`)."),
            Err(e) => eprintln!("Couldn't read the keychain ({e}): showing sample data."),
        }
    }
    Ok(App::new(backend::load_blocking(&mock::MockBackend)?))
}

fn run(terminal: &mut DefaultTerminal, app: &mut App) -> io::Result<()> {
    while !app.quit {
        app.tick();
        terminal.draw(|frame| ui::draw(frame, app))?;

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
