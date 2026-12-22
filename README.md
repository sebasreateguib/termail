```text
████████╗███████╗██████╗ ███╗   ███╗ █████╗ ██╗██╗
╚══██╔══╝██╔════╝██╔══██╗████╗ ████║██╔══██╗██║██║
   ██║   █████╗  ██████╔╝██╔████╔██║███████║██║██║
   ██║   ██╔══╝  ██╔══██╗██║╚██╔╝██║██╔══██║██║██║
   ██║   ███████╗██║  ██║██║ ╚═╝ ██║██║  ██║██║███████╗
   ╚═╝   ╚══════╝╚═╝  ╚═╝╚═╝     ╚═╝╚═╝  ╚═╝╚═╝╚══════╝
```

Un cliente de correo para la terminal, escrito en Rust.

termail quiere ser **el lazygit del correo**: fácil de usar desde el primer minuto, con búsqueda instantánea, herramientas para vaciar la bandeja de entrada e imágenes de verdad dentro de la terminal.

> 🚧 **Estado:** en desarrollo inicial. Todavía no es usable.

---

## Cómo funciona

termail usa los protocolos estándar del correo, así que no depende de la API de ningún proveedor:

```
termail ──IMAP──▶ servidor IMAP (puerto 993, TLS)   → leer y organizar
termail ──SMTP──▶ servidor SMTP (puerto 465, TLS)   → enviar
```

Para iniciar sesión se usa una **contraseña de aplicación**, que se guarda en el llavero del sistema (en macOS, Keychain) y nunca en un archivo de texto.

### Proveedores

| Proveedor | Soporte | Notas |
|---|---|---|
| Gmail | ✅ Contraseña de aplicación | Requiere la verificación en dos pasos activada |
| iCloud | ✅ Contraseña de aplicación | Se genera en appleid.apple.com |
| Fastmail | ✅ Contraseña de aplicación | |
| Yahoo | ✅ Contraseña de aplicación | |
| Zoho, GMX, servidores propios | ✅ Usuario y contraseña | |
| Proton Mail | ⚠️ A través de Proton Bridge | |
| Outlook / Microsoft 365 | 🔜 Más adelante | Microsoft exige OAuth2 (XOAUTH2) |

---

## Librerías

### Base

| Crate | Para qué |
|---|---|
| `tokio` | Runtime async: ejecuta las tareas de red sin bloquear la interfaz |
| `async-imap` | Leer y organizar correo (IMAP) |
| `tokio-rustls` | La conexión TLS que necesita `async-imap` |
| `lettre` | Enviar correo (SMTP), adjuntos incluidos |
| `mail-parser` | Separar el mensaje MIME en texto, HTML y adjuntos para mostrarlo |
| `ratatui` + `crossterm` | Dibujar la interfaz en la terminal y leer el teclado |
| `keyring` | Guardar la contraseña de aplicación en el llavero del sistema, no en un archivo de texto |
| `jiff` | Fechas y zonas horarias: "hoy, 10:42", "ayer", agrupar por día |
| `mime_guess` | Deducir el tipo de un adjunto por su extensión |

### Previstas para las funcionalidades

Se añadirán cuando se implemente cada funcionalidad:

| Crate | Para qué |
|---|---|
| `rusqlite` (con FTS5) | Caché local de los correos y búsqueda de texto completo |
| `ratatui-image` | Mostrar imágenes dentro de la interfaz |
| `image` | Decodificar imágenes, incluidos los fotogramas de los GIF animados |

---

## Funcionalidades

### 🔎 1. Búsqueda instantánea, con todo guardado en local

- Todos los correos se guardan en una base de datos **SQLite** local con búsqueda de texto completo (**FTS5**).
- Las búsquedas tardan milisegundos y funcionan **sin conexión**.
- Los resultados se filtran mientras escribes, al estilo **fzf**.
- No hace falta montar notmuch ni un programa de sincronización aparte: viene incluido.

### 🧹 2. Herramientas para ordenar la bandeja

- **Filtro de remitentes nuevos:** los correos de gente que nunca te ha escrito van a una bandeja aparte, y tú decides si los aceptas o los bloqueas.
- **Deshacer envío:** unos segundos de espera antes de enviar de verdad, con una tecla para cancelar.
- **Posponer correos:** *más adelante*.

### 🖼️ 3. Imágenes y HTML de verdad en la terminal

- **Imágenes dentro del lector:** fotos adjuntas e imágenes del cuerpo del correo, sin abrir otro programa.
- **GIFs animados:** se reproducen fotograma a fotograma dentro de la terminal.
- **Visor de HTML propio:** respeta tablas, negritas y enlaces numerados, para que las newsletters se vean bien en vez del texto plano roto que da `w3m`/`lynx`.

Las imágenes se ven en las terminales con soporte gráfico: **Kitty, WezTerm, iTerm2, Ghostty** y las compatibles con **Sixel**. En las demás, se dibujan con caracteres de bloque (menos detalle, pero se ven).

> **Sobre las "animaciones" de los correos:** casi todas son **GIFs animados**, y esos sí se reproducen. Las animaciones hechas con **CSS** o **JavaScript** no se pueden mostrar: la terminal no es un navegador, y los propios clientes de correo bloquean el JavaScript por seguridad. Lo que se muestra en su lugar es el estado final de la animación.

### 🤖 4. IA opcional y privada (después de todo lo anterior)

- Resumir hilos largos, proponer borradores de respuesta y buscar en lenguaje natural.
- Que funcione con **modelos locales** (Ollama), para que tu correo no salga de tu equipo, o con una API externa solo si el usuario lo activa.

---

## Arquitectura

La interfaz no habla directamente con IMAP ni con SMTP, sino con un trait `MailBackend`. Así se pueden añadir otros backends (por ejemplo, la Gmail API, o la autenticación OAuth2 para Outlook) sin tocar la interfaz.

```
┌──────────────┐     ┌──────────────┐     ┌──────────────────┐
│ TUI          │────▶│ MailBackend  │────▶│ ImapBackend      │──▶ IMAP / SMTP
│ (ratatui)    │     │ (trait)      │     │ (async-imap,     │
└──────┬───────┘     └──────────────┘     │  lettre)         │
       │                                  └──────────────────┘
       ▼
┌──────────────┐
│ Caché local  │  SQLite + FTS5
└──────────────┘
```

```rust
enum Auth {
    Password(String),          // Gmail, iCloud, Fastmail, Yahoo…
    XOAuth2 { token: String }, // Outlook (más adelante)
}
```

---

## Hoja de ruta

- [x] **Fase 0, base:** iniciar sesión (contraseña de aplicación en el llavero), listar la bandeja, leer un correo en texto plano. *(Con Gmail. La interfaz sale en cuanto llegan los 50 correos más recientes de Principal; el resto (100 de Principal, 50 de cada una de las otras pestañas y 30 por carpeta) se descarga en segundo plano, y el texto completo de un correo largo se pide al abrirlo.)*
- [x] **Acciones sincronizadas:** leído/no leído, destacar, archivar y papelera se guardan en Gmail.
- [x] **Fase 1, enviar:** redactar, responder y reenviar, con adjuntos, y borradores guardados en el servidor.
- [x] **Actualización automática:** los correos nuevos y lo que haces en la web o el móvil aparecen solos.
- [x] **Pestañas de Gmail:** Principal, Promociones, Social y Notificaciones, como en la web.
- [x] **Adjuntos recibidos:** abrirlos y guardarlos.
- [x] **Fase 2, búsqueda:** caché en SQLite (termail abre con lo que ya tenía) y búsqueda instantánea en todo el correo.
- [ ] **Fase 3, ordenar la bandeja:** filtro de remitentes nuevos, deshacer envío.
- [ ] **Fase 4, visor:** imágenes, GIFs animados y visor de HTML.
- [ ] **Fase 5:** posponer correos.
- [ ] **Fase 6:** IA opcional.
- [ ] **Más adelante:** OAuth2 para Outlook.

---

La interfaz está en inglés; los correos se muestran tal como llegan.

## Iniciar sesión

```sh
cargo run -- login tu@gmail.com   # pide la contraseña de aplicación (no se muestra)
cargo run -- logout               # borra la contraseña del llavero y los correos guardados
cargo run -- folders              # las carpetas del servidor y cuál es cuál en termail
```

`login` comprueba la contraseña entrando de verdad en la bandeja de entrada y solo entonces la guarda en el llavero. Por ahora solo funciona con Gmail.

Con una sesión iniciada, termail abre al instante y habla con el servidor desde un hilo aparte (`src/worker.rs`): la cabecera muestra el avance y, si no hay conexión, lo dice en vez de quedarse esperando. Las acciones se ven al instante y se guardan en Gmail en segundo plano (`src/changes.rs`): leído/no leído (`u`, o al abrir un correo), destacar (`s`), archivar (`e`), papelera (`d`) y enviar (`Ctrl+S`, por SMTP con la misma contraseña de aplicación). Mientras se guardan, la cabecera dice «saving to the server…»; si Gmail rechaza un cambio o se pierde la conexión, se deshace y se avisa, y un correo que no se pudo enviar vuelve a abrirse con su borrador. En Gmail, archivar es quitar la etiqueta de la bandeja (el correo pasa a «Todos»); por seguridad, un correo archivado solo se puede mandar a la papelera o a spam, porque sacarlo de «Todos» lo borraría.

### Correos guardados en el equipo

Los correos descargados se guardan en una base de datos SQLite (`src/cache.rs`), así que la próxima vez termail abre con ellos al instante y solo pide a Gmail lo que cambió. Sin conexión se pueden leer, pero no cambiar.

- **Dónde:** `~/Library/Caches/termail/` en macOS; en Linux, `~/.cache/termail/`.
- **Privacidad:** están **sin cifrar**, aunque solo tu usuario puede leer el archivo. `termail logout` los borra.
- **Cuánto:** el texto de todo tu correo, para buscar en él, salvo el spam y la papelera. Con unos 26.000 correos son unos 200 MB. Los adjuntos no se guardan.
- Es una copia: si se borra o se estropea, se descarga otra vez.

### Buscar

`/` busca en todo tu correo, también en lo archivado, sin conexión y sin esperar.

- **La primera vez** hay que descargarlo: termail lo hace en segundo plano, de lo más reciente a lo más antiguo, sin estorbar a lo que hagas. Abajo a la izquierda dice cuánto lleva. Si lo cierras, sigue donde se quedó.
- **Qué encuentra:** los correos con todas las palabras, aunque estén a medias («fact dic» encuentra «Factura de diciembre») y sin importar las tildes. En los correos de las listas vale además escribir solo algunas letras del remitente o del asunto («lcf» encuentra «Lucía Fernández»).
- **En qué orden:** primero lo que coincide en el remitente o el asunto, y luego lo que coincide en el texto; dentro de cada grupo, lo más parecido y lo más reciente.
- Al abrir un correo antiguo, se añade a su lista hasta que cierres termail.

### Pestañas de la bandeja

La bandeja se reparte como en la web de Gmail, y se abre en **Primary** (Principal). Con `1`, `2`, `3` y `4` se salta a Primary, Promotions, Social y Updates (Notificaciones).

- La clasificación es la de Gmail: termail solo la lee. Si mueves un correo de pestaña en la web, aquí también cambia.
- «unread» y «today» cuentan solo Primary y los remitentes nuevos.
- Lo que aún no tiene pestaña sale en Primary. A un correo recién llegado le puede pasar durante un momento, hasta la siguiente revisión.

### Actualización automática

termail se entera solo de lo que pasa fuera: correos nuevos, leídos, destacados, movidos o borrados desde la web o el móvil.

- **La bandeja:** una segunda conexión espera los avisos de Gmail (`IDLE`), así que lo nuevo no espera a la revisión de cada minuto. Gmail puede tardar unos segundos o cerca de medio minuto en avisar.
- **Todas las carpetas:** se revisan cada minuto y con cada aviso. Solo se piden los identificadores y las marcas; se descargan únicamente los correos que faltan.
- **`R`** revisa en el momento.
- **Si se cae la conexión,** la cabecera lo dice y termail sigue intentándolo. Lo cargado se queda a la vista.

En Gmail, «Archive» solo muestra lo que archivaste desde termail en esta sesión, y no se revisa.

### Redactar

| Tecla | Qué hace |
|---|---|
| `c` / `r` / `f` | Redactar, responder (en el mismo hilo) y reenviar |
| `enter` en Drafts | Seguir escribiendo un borrador |
| `ctrl+a` | Adjuntar un archivo: escribe la ruta o arrástralo a la terminal (`tab` completa, como en la shell) |
| `ctrl+x` | Quitar el último adjunto |
| `ctrl+s` | Enviar (con 5 segundos para deshacer con `z`) |
| `esc` | Cerrar y guardar en Borradores (solo si cambiaste algo) |
| `ctrl+d` | Descartar (si era un borrador, se borra también de Gmail) |

- **Reenviar** pone el mensaje original debajo de lo que escribes y lleva sus adjuntos: se descargan de Gmail al enviar, no antes.
- **Borradores:** se guardan en la carpeta Borradores de Gmail, así que también los ves en la web y en el móvil. Guardar otra vez un borrador lo sustituye; enviarlo lo quita de Borradores. Si cierras con `ctrl+c` mientras escribes, lo escrito se guarda como borrador, y si sales durante los segundos para deshacer, el correo se envía igual.
- **Adjuntos:** hasta 25 MB por correo, el límite de Gmail. Los archivos se leen al enviar: si borras uno antes, el envío falla y el borrador vuelve a abrirse.

### Adjuntos recibidos

| Tecla | Qué hace |
|---|---|
| `o` | Descargar el adjunto y abrirlo con la app del sistema |
| `S` | Guardarlo en Descargas (si ya hay uno con ese nombre, le añade un número) |

Si el correo trae varios, se elige cuál. Con `o` solo se abren documentos, imágenes, audio y vídeo; lo demás (programas, comprimidos, páginas web…) solo se puede guardar. Los archivos quedan marcados como descargados, igual que con un navegador, para que macOS los revise antes de abrirlos.

## Desarrollo

```sh
cargo run                    # tu correo (si hay sesión iniciada) o datos de prueba
cargo run -- --mock          # siempre con datos de prueba
cargo test                    # pruebas
cargo test -- --ignored       # además, las que usan red y el llavero
```

Entre las ignoradas, `real_account_changes_roundtrip`, `real_account_sends_to_itself`, `real_account_drafts_roundtrip` y `real_account_sees_outside_changes` escriben en tu cuenta de verdad: crean un correo o un borrador de prueba (o se envían uno), comprueban marcas, archivar, papelera, envío y borradores con adjuntos contra Gmail, y lo borran al terminar.

Requiere Rust 1.93 o superior (edición 2024) y un compilador de C, para SQLite.
