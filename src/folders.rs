//! `termail folders`: las carpetas del servidor y a cuál de termail corresponde cada una.

use std::io;

use crate::backend::MailBackend;
use crate::credentials;
use crate::imap_backend::ImapBackend;
use crate::login::fail;

pub fn run() -> io::Result<()> {
    let creds = match credentials::load_default() {
        Ok(Some(c)) => c,
        Ok(None) => fail("no hay sesión iniciada: usa `termail login`"),
        Err(e) => fail(format!("no se pudo leer el llavero: {e}")),
    };
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    rt.block_on(async {
        let backend = match ImapBackend::connect(&creds).await {
            Ok(b) => b,
            Err(e) => fail(e),
        };
        println!("Carpetas de {}:\n", creds.address);
        for r in backend.remotes() {
            let count = match backend.message_count(&r.name).await {
                Ok(n) => n.to_string(),
                Err(_) => "—".to_string(),
            };
            let mapped = match r.folder {
                Some(f) => f.name(),
                None if backend.all_mail() == Some(r.name.as_str()) => "(no se carga; al archivar, los correos van aquí)",
                None => "(no se carga)",
            };
            println!("  {:<34} {:>7}   →  {mapped}", r.name, count);
        }
        backend.close().await;
    });
    Ok(())
}
