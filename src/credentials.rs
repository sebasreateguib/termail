//! La contraseña de aplicación vive en el llavero del sistema (en macOS,
//! Keychain), nunca en un archivo de texto.
//!
//! Se guardan dos entradas bajo el servicio `termail`:
//! - `<dirección>` → la contraseña de aplicación de esa cuenta.
//! - `default-account` → la dirección de la cuenta que se usa por defecto
//!   (no es un correo válido, así que no puede chocar con una cuenta).

use keyring::{Entry, Error};

// Los tests usan otro servicio para no tocar las credenciales reales.
#[cfg(not(test))]
const SERVICE: &str = "termail";
#[cfg(test)]
const SERVICE: &str = "termail-test";
const DEFAULT_ACCOUNT: &str = "default-account";

pub struct Credentials {
    pub address: String,
    pub password: String,
}

fn entry(user: &str) -> Result<Entry, Error> {
    Entry::new(SERVICE, user)
}

/// `Ok(None)` si no hay nada guardado; error solo si el llavero falla.
fn read(user: &str) -> Result<Option<String>, Error> {
    read_from(SERVICE, user)
}

fn read_from(service: &str, user: &str) -> Result<Option<String>, Error> {
    match Entry::new(service, user)?.get_password() {
        Ok(v) => Ok(Some(v)),
        Err(Error::NoEntry) => Ok(None),
        Err(e) => Err(e),
    }
}

fn remove(user: &str) -> Result<(), Error> {
    match entry(user)?.delete_credential() {
        Ok(()) | Err(Error::NoEntry) => Ok(()),
        Err(e) => Err(e),
    }
}

pub fn save(address: &str, password: &str) -> Result<(), Error> {
    entry(address)?.set_password(password)?;
    entry(DEFAULT_ACCOUNT)?.set_password(address)
}

/// Las credenciales de la cuenta por defecto, si hay.
pub fn load_default() -> Result<Option<Credentials>, Error> {
    let Some(address) = read(DEFAULT_ACCOUNT)? else { return Ok(None) };
    Ok(read(&address)?.map(|password| Credentials { address, password }))
}

/// Borra la cuenta por defecto y su contraseña. Devuelve la dirección borrada.
pub fn forget_default() -> Result<Option<String>, Error> {
    let Some(address) = read(DEFAULT_ACCOUNT)? else { return Ok(None) };
    remove(&address)?;
    remove(DEFAULT_ACCOUNT)?;
    Ok(Some(address))
}

/// Solo lectura de la sesión REAL (servicio `termail`), para las pruebas que
/// usan la cuenta de verdad. Las demás pruebas usan `termail-test`.
#[cfg(test)]
pub fn load_real_default() -> Result<Option<Credentials>, Error> {
    let Some(address) = read_from("termail", DEFAULT_ACCOUNT)? else { return Ok(None) };
    Ok(read_from("termail", &address)?.map(|password| Credentials { address, password }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Usa el llavero real del sistema (crea y borra entradas del servicio
    /// `termail-test`). Se ejecuta con `cargo test -- --ignored`.
    #[test]
    #[ignore = "usa el llavero del sistema"]
    fn keychain_roundtrip() {
        assert!(load_default().unwrap().is_none(), "queda basura de una ejecución anterior en el servicio termail-test");

        save("prueba@gmail.com", "abcdefghijklmnop").unwrap();
        let c = load_default().unwrap().expect("debería haber credenciales");
        assert_eq!(c.address, "prueba@gmail.com");
        assert_eq!(c.password, "abcdefghijklmnop");

        // Guardar otra vez sobrescribe.
        save("prueba@gmail.com", "ponmlkjihgfedcba").unwrap();
        assert_eq!(load_default().unwrap().unwrap().password, "ponmlkjihgfedcba");

        assert_eq!(forget_default().unwrap().as_deref(), Some("prueba@gmail.com"));
        assert!(load_default().unwrap().is_none());
        assert_eq!(forget_default().unwrap(), None, "borrar dos veces no debe fallar");
    }
}
