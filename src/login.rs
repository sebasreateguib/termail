//! Los comandos `termail login` y `termail logout`.

use std::io::{self, IsTerminal, Write};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{self, ClearType};
use crossterm::{cursor, execute, queue};

use crate::credentials;
use crate::imap;
use crate::provider::{self, Provider};

/// Imprime el error y termina con código 1.
pub fn fail(message: impl std::fmt::Display) -> ! {
    eprintln!("✗ {message}");
    std::process::exit(1);
}

pub fn run(args: &[String]) -> io::Result<()> {
    if !io::stdin().is_terminal() {
        fail("login needs an interactive terminal to ask for the password");
    }

    let address = match args.first() {
        Some(a) => a.trim().to_string(),
        None => prompt_line("Email: ")?,
    };
    if !provider::looks_like_address(&address) {
        fail(format!("“{address}” doesn't look like an email address"));
    }
    let Some(provider) = provider::detect(&address) else {
        fail("only Gmail (@gmail.com) works for now. iCloud, Fastmail and Yahoo will come later");
    };

    println!("\n{}\n", provider.password_help);
    let Some(password) = read_secret("App password: ")? else {
        fail("canceled");
    };
    let password = normalize_password(&password);
    if password.is_empty() {
        fail("the password is empty");
    }

    println!("Connecting to {} ({})…", provider.name, provider.imap_host);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let summary = match rt.block_on(verify(provider, &address, &password)) {
        Ok(s) => s,
        Err(e) => fail(e),
    };

    if let Err(e) = credentials::save(&address, &password) {
        fail(format!("the password works, but it couldn't be saved to the keychain: {e}"));
    }
    // Se vuelve a leer para asegurar que el llavero la devuelve de verdad.
    match credentials::load_default() {
        Ok(Some(c)) if c.address == address && c.password == password => {}
        Ok(_) => fail("it was saved to the keychain, but reading it back gives something different"),
        Err(e) => fail(format!("it was saved to the keychain, but couldn't be read back: {e}")),
    }

    println!("✓ Signed in as {address}");
    println!("  {summary}");
    println!("  The password was saved to the system keychain.");
    Ok(())
}

pub fn logout() -> io::Result<()> {
    // Primero los correos: si algo falla, que no queden en el equipo sin sesión.
    match crate::cache::erase_default() {
        Ok(true) => println!("✓ Deleted the emails saved on this computer"),
        Ok(false) => {}
        Err(e) => fail(format!("couldn't delete the emails saved on this computer: {e}")),
    }
    match credentials::forget_default() {
        Ok(Some(address)) => println!("✓ Signed out: the password for {address} was removed from the keychain"),
        Ok(None) => println!("You weren't signed in"),
        Err(e) => fail(format!("couldn't remove it from the keychain: {e}")),
    }
    Ok(())
}

/// Comprueba la contraseña iniciando sesión de verdad y abriendo la bandeja.
async fn verify(provider: &Provider, address: &str, password: &str) -> Result<String, String> {
    let mut session = imap::login(provider, address, password).await.map_err(|e| {
        let hint = match e {
            imap::ConnectError::BadPassword | imap::ConnectError::NeedsAppPassword => {
                "\n  Check that it's an app password (https://myaccount.google.com/apppasswords), not your account password."
            }
            _ => "",
        };
        format!("{e}{hint}")
    })?;
    let inbox = session.select("INBOX").await.map_err(|e| format!("couldn't open the inbox: {e}"))?;
    let unseen = inbox.unseen.map(|n| format!(" (the first unread one is #{n})")).unwrap_or_default();
    let summary = format!("Inbox: {} emails{unseen}", inbox.exists);
    let _ = session.logout().await;
    Ok(summary)
}

/// Google muestra las contraseñas de aplicación en grupos de cuatro con espacios.
fn normalize_password(raw: &str) -> String {
    raw.chars().filter(|c| !c.is_whitespace()).collect()
}

fn prompt_line(prompt: &str) -> io::Result<String> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

// ── Entrada oculta ──────────────────────────────────────────────────────

/// Qué hacer tras una tecla al escribir la contraseña.
#[derive(Debug, PartialEq, Eq)]
enum Edit {
    Continue,
    Done,
    Cancel,
}

fn apply_key(buf: &mut String, key: KeyEvent) -> Edit {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Enter => Edit::Done,
        KeyCode::Esc => Edit::Cancel,
        KeyCode::Char('c' | 'd') if ctrl => Edit::Cancel,
        KeyCode::Char('u') if ctrl => {
            buf.clear();
            Edit::Continue
        }
        KeyCode::Backspace => {
            buf.pop();
            Edit::Continue
        }
        KeyCode::Char(c) if !ctrl => {
            buf.push(c);
            Edit::Continue
        }
        _ => Edit::Continue,
    }
}

/// Devuelve el modo normal de la terminal pase lo que pase.
struct RawMode;

impl RawMode {
    fn enable() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        Ok(Self)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
    }
}

/// Lee una contraseña sin mostrarla (se dibuja un punto por carácter).
/// `None` si el usuario cancela con Esc o Ctrl+C.
fn read_secret(prompt: &str) -> io::Result<Option<String>> {
    let mut out = io::stdout();
    let mut buf = String::new();
    let _raw = RawMode::enable()?;
    loop {
        let dots = "•".repeat(buf.chars().filter(|c| !c.is_whitespace()).count());
        queue!(out, cursor::MoveToColumn(0), terminal::Clear(ClearType::CurrentLine))?;
        write!(out, "{prompt}{dots}")?;
        out.flush()?;

        if let Event::Key(key) = event::read()?
            && key.kind != KeyEventKind::Release
        {
            match apply_key(&mut buf, key) {
                Edit::Continue => {}
                Edit::Done => {
                    execute!(out, cursor::MoveToColumn(0), terminal::Clear(ClearType::CurrentLine))?;
                    drop(_raw);
                    println!("{prompt}{}", "•".repeat(buf.chars().filter(|c| !c.is_whitespace()).count()));
                    return Ok(Some(buf));
                }
                Edit::Cancel => {
                    execute!(out, cursor::MoveToColumn(0), terminal::Clear(ClearType::CurrentLine))?;
                    drop(_raw);
                    println!();
                    return Ok(None);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(buf: &mut String, code: KeyCode, mods: KeyModifiers) -> Edit {
        apply_key(buf, KeyEvent::new(code, mods))
    }

    #[test]
    fn typing_and_editing() {
        let mut b = String::new();
        for c in "abcd".chars() {
            assert_eq!(press(&mut b, KeyCode::Char(c), KeyModifiers::NONE), Edit::Continue);
        }
        press(&mut b, KeyCode::Backspace, KeyModifiers::NONE);
        assert_eq!(b, "abc");
        press(&mut b, KeyCode::Char('A'), KeyModifiers::SHIFT);
        assert_eq!(b, "abcA");
        press(&mut b, KeyCode::Char('u'), KeyModifiers::CONTROL);
        assert_eq!(b, "");
    }

    #[test]
    fn enter_confirms_and_escape_or_ctrl_c_cancel() {
        let mut b = String::from("x");
        assert_eq!(press(&mut b, KeyCode::Enter, KeyModifiers::NONE), Edit::Done);
        assert_eq!(press(&mut b, KeyCode::Esc, KeyModifiers::NONE), Edit::Cancel);
        assert_eq!(press(&mut b, KeyCode::Char('c'), KeyModifiers::CONTROL), Edit::Cancel);
        // Ctrl+letra no se escribe como carácter.
        assert_eq!(press(&mut b, KeyCode::Char('a'), KeyModifiers::CONTROL), Edit::Continue);
        assert_eq!(b, "x");
    }

    #[test]
    fn google_style_password_loses_its_spaces() {
        assert_eq!(normalize_password("abcd efgh ijkl mnop"), "abcdefghijklmnop");
        assert_eq!(normalize_password("  abcd\tefgh \n"), "abcdefgh");
    }
}
