//! Actualizaciones desde las publicaciones de GitHub. Avisa; solo descarga cuando la persona lo pide.
//!
//! Cada publicación lleva el instalador y `version.txt`, con la versión y el SHA-256 del instalador.

use std::{
    ffi::c_void,
    io,
    ptr::{null, null_mut},
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

use windows_sys::{
    Win32::{
        Networking::WinHttp::*,
        Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash},
    },
    w,
};

use crate::{
    app::{App, Event},
    folder::wide,
    install::{self, SETTINGS, VERSION},
    settings,
};

const RELEASES: &str = "/MLA-ex3tav/Rastro/releases";
/// Con «Más tarde» el aviso no vuelve a salir hasta el día siguiente.
const HOURS_OF_SILENCE: u32 = 24;
const MAX_SIZE: usize = 64 << 20;

pub enum News {
    /// `notify`: si toca enseñar el aviso, y no solo el botón de la barra.
    Available { version: String, notify: bool },
    UpToDate,
    Installed,
    /// Esta ventana es la primera de una versión recién instalada.
    Updated,
    Failed(&'static str),
}

struct Release {
    version: String,
    hash: String,
}

fn hour() -> u32 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs() / 3600) as u32
}

/// Al abrir la ventana. Solo aquí: una ventana antigua que siga abierta no debe apuntar su versión.
pub fn start(app: &'static App) {
    thread::spawn(move || {
        if install::settle() {
            app.send(Event::Update(News::Updated));
        }
        check(app, false);
    });
}

/// La persona prefiere dejarlo para otro momento.
pub fn postpone() {
    let _ = install::write_number(SETTINGS, "Postponed", hour());
}

/// Mira si hay una versión nueva. `asked` indica si lo pidió la persona y espera respuesta.
pub fn check(app: &'static App, asked: bool) {
    thread::spawn(move || {
        let hour = hour();
        let quiet = install::read_number(SETTINGS, "Postponed").is_some_and(|at| hour.abs_diff(at) < HOURS_OF_SILENCE);
        let available = |version| app.send(Event::Update(News::Available { version, notify: asked || !quiet }));
        if !asked {
            if !settings::auto_check() {
                return;
            }
            let known = install::read_text(SETTINGS, "Latest").filter(|v| newer(v, VERSION));
            if let Some(version) = known {
                available(version);
            }
            // Cada ventana es un programa aparte: sin esto, cada una preguntaría a GitHub. Basta una vez por hora.
            if install::read_number(SETTINGS, "LastCheck") == Some(hour) {
                return;
            }
        }
        match latest() {
            Ok(release) => {
                let _ = install::write_number(SETTINGS, "LastCheck", hour);
                let _ = install::write_text(SETTINGS, "Latest", &release.version);
                if newer(&release.version, VERSION) {
                    available(release.version);
                } else if asked {
                    app.send(Event::Update(News::UpToDate));
                }
            }
            Err(_) if asked => app.send(Event::Update(News::Failed(t!("No se pudo consultar si hay actualizaciones", "Couldn't check for updates")))),
            Err(_) => {}
        }
    });
}

/// Descarga la última versión, comprueba que llegó intacta y la pone en su sitio.
pub fn install(app: &'static App) {
    thread::spawn(move || {
        let news = match download() {
            Err(_) => News::Failed(t!("No se pudo descargar la actualización", "Couldn't download the update")),
            Ok(bytes) => match if install::is_machine_copy() { install::replace_elevated(&bytes) } else { install::replace(&bytes) } {
                Err(_) => News::Failed(t!("No se pudo guardar la actualización", "Couldn't save the update")),
                Ok(()) => News::Installed,
            },
        };
        app.send(Event::Update(news));
    });
}

fn latest() -> io::Result<Release> {
    let text = get(&format!("{RELEASES}/latest/download/version.txt"), 1024)?;
    parse(&String::from_utf8_lossy(&text)).ok_or_else(|| io::ErrorKind::InvalidData.into())
}

fn download() -> io::Result<Vec<u8>> {
    let release = latest()?;
    // Por versión y no por «latest»: así el archivo y su huella son siempre de la misma.
    let bytes = get(&format!("{RELEASES}/download/v{}/Rastro-Instalador.exe", release.version), MAX_SIZE)?;
    if sha256(&bytes)? != release.hash {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

fn parse(text: &str) -> Option<Release> {
    let mut words = text.split_whitespace();
    let (version, hash) = (words.next()?, words.next()?.to_lowercase());
    let [a, b, c] = numbers(version)?;
    (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())).then(|| Release { version: format!("{a}.{b}.{c}"), hash })
}

fn numbers(version: &str) -> Option<[u32; 3]> {
    let parts: Option<Vec<u32>> = version.split('.').map(|n| n.parse().ok()).collect();
    parts?.try_into().ok()
}

pub fn newer(version: &str, than: &str) -> bool {
    numbers(version).is_some_and(|v| numbers(than).is_some_and(|t| v > t))
}

fn sha256(bytes: &[u8]) -> io::Result<String> {
    let mut out = [0u8; 32];
    let code = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, null(), 0, bytes.as_ptr(), bytes.len() as u32, out.as_mut_ptr(), 32) };
    if code != 0 {
        return Err(io::Error::other("BCryptHash"));
    }
    Ok(out.iter().map(|b| format!("{b:02x}")).collect())
}

struct Handle(*mut c_void);

impl Handle {
    fn new(handle: *mut c_void) -> io::Result<Handle> {
        if handle.is_null() { Err(io::Error::last_os_error()) } else { Ok(Handle(handle)) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// Pide un archivo a github.com por HTTPS. Windows sigue las redirecciones, pero nunca hacia HTTP.
fn get(path: &str, limit: usize) -> io::Result<Vec<u8>> {
    let check = |ok: i32| if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) };
    unsafe {
        let session = Handle::new(WinHttpOpen(w!("Rastro"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null(), null(), 0))?;
        check(WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000))?;
        let server = Handle::new(WinHttpConnect(session.0, w!("github.com"), 443, 0))?;
        let request = Handle::new(WinHttpOpenRequest(server.0, w!("GET"), wide(path).as_ptr(), null(), null(), null(), WINHTTP_FLAG_SECURE))?;
        check(WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0))?;
        check(WinHttpReceiveResponse(request.0, null_mut()))?;
        let (mut status, mut size) = (0u32, 4);
        let what = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
        check(WinHttpQueryHeaders(request.0, what, null(), (&raw mut status).cast(), &mut size, null_mut()))?;
        if status != 200 {
            return Err(io::ErrorKind::NotFound.into());
        }
        let (mut out, mut part) = (Vec::new(), vec![0u8; 64 << 10]);
        loop {
            let mut got = 0;
            check(WinHttpReadData(request.0, part.as_mut_ptr().cast(), part.len() as u32, &mut got))?;
            if got == 0 {
                return Ok(out);
            }
            out.extend(&part[..got as usize]);
            if out.len() > limit {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_by_number() {
        assert!(newer("0.10.0", "0.9.9") && newer("1.0.0", "0.99.99"));
        assert!(!newer("0.1.0", "0.1.0") && !newer("0.1.0", "0.2.0") && !newer("../x", "0.1.0") && !newer("1.0", "0.1.0"));
    }

    #[test]
    fn a_damaged_release_is_refused() {
        let hash = sha256(b"abc").unwrap();
        assert_eq!(hash, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(parse(&format!("1.2.3 {}\r\n", hash.to_uppercase())).unwrap().hash, hash);
        for bad in ["", "1.2.3", "1.2.3 abc", "<html> no", &format!("1.2/.. {hash}")] {
            assert!(parse(bad).is_none());
        }
    }

    /// Necesita conexión: cargo test published -- --ignored
    #[test]
    #[ignore]
    fn the_published_release_downloads_and_matches() {
        assert!(download().unwrap().starts_with(b"MZ"));
    }
}
