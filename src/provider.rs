//! Proveedores de correo conocidos: a qué servidor conectarse y cómo
//! conseguir la contraseña de aplicación.

pub struct Provider {
    pub name: &'static str,
    pub imap_host: &'static str,
    pub imap_port: u16,
    /// Servidor de envío. El puerto es de TLS directo (465), no STARTTLS.
    pub smtp_host: &'static str,
    pub smtp_port: u16,
    /// Cómo conseguir la contraseña de aplicación, para mostrarlo al iniciar sesión.
    pub password_help: &'static str,
}

pub const GMAIL: Provider = Provider {
    name: "Gmail",
    imap_host: "imap.gmail.com",
    imap_port: 993,
    smtp_host: "smtp.gmail.com",
    smtp_port: 465,
    password_help: "Gmail no acepta tu contraseña normal. Necesitas una contraseña de aplicación:\n\
                    \x20 1. Activa la verificación en dos pasos en tu cuenta de Google.\n\
                    \x20 2. Créala en https://myaccount.google.com/apppasswords\n\
                    \x20 3. Pega aquí las 16 letras (con o sin espacios).",
};

/// Qué proveedor corresponde a una dirección, según su dominio.
pub fn detect(address: &str) -> Option<&'static Provider> {
    let (_, domain) = address.rsplit_once('@')?;
    match domain.to_ascii_lowercase().as_str() {
        "gmail.com" | "googlemail.com" => Some(&GMAIL),
        _ => None,
    }
}

/// Comprobación mínima: algo@dominio.tld, sin espacios.
pub fn looks_like_address(address: &str) -> bool {
    let Some((user, domain)) = address.split_once('@') else { return false };
    !user.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.') && !address.contains(char::is_whitespace) && !domain.contains('@')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_gmail_case_insensitively() {
        assert_eq!(detect("yo@gmail.com").map(|p| p.name), Some("Gmail"));
        assert_eq!(detect("yo@GMail.COM").map(|p| p.name), Some("Gmail"));
        assert_eq!(detect("yo@googlemail.com").map(|p| p.name), Some("Gmail"));
    }

    #[test]
    fn unknown_or_malformed_domains_are_not_detected() {
        assert!(detect("yo@ejemplo.com").is_none());
        assert!(detect("sin-arroba").is_none());
        assert!(detect("yo@notgmail.com").is_none());
    }

    #[test]
    fn address_validation() {
        assert!(looks_like_address("yo@gmail.com"));
        assert!(!looks_like_address("yo@gmail"));
        assert!(!looks_like_address("@gmail.com"));
        assert!(!looks_like_address("yo @gmail.com"));
        assert!(!looks_like_address("yo@@gmail.com"));
        assert!(!looks_like_address(""));
    }
}
