//! Instala, registra y quita Rastro para la persona actual, sin permiso de administrador.
//! El instalador es este mismo ejecutable: instalar es copiarse.

use std::{
    ffi::c_void,
    fs, io,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    ptr::{null, null_mut},
    time::{SystemTime, UNIX_EPOCH},
};

use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM},
    System::{
        Registry::*,
        Threading::{CREATE_NO_WINDOW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
    },
    UI::{
        Shell::{FOLDERID_Desktop, FOLDERID_LocalAppData, FOLDERID_Programs, SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify},
        WindowsAndMessaging::{EnumWindows, GetClassNameW, GetWindowThreadProcessId, PostMessageW, WM_CLOSE},
    },
};

use crate::{
    folder::wide,
    shell,
    style::text_of,
    window::{CLASS, known_folder},
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Datos propios: cuándo se buscó la última actualización.
pub const SETTINGS: &str = r"Software\Rastro";
const ENTRY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Rastro";
/// Carpetas, discos y el fondo de una carpeta abierta.
const MENUS: [(&str, &str); 3] = [
    (r"Software\Classes\Directory\shell\Rastro", "%1"),
    (r"Software\Classes\Drive\shell\Rastro", "%1"),
    (r"Software\Classes\Directory\Background\shell\Rastro", "%V"),
];
const OLD: &str = "rastro-viejo-";

#[derive(Clone, Copy)]
pub struct Options {
    pub desktop: bool,
    pub menu: bool,
}

pub fn home() -> PathBuf {
    PathBuf::from(known_folder(&FOLDERID_LocalAppData).unwrap_or_default()).join(r"Programs\Rastro")
}

fn target() -> PathBuf {
    home().join("rastro.exe")
}

/// Si esta ventana es la de la copia instalada y no una suelta o en desarrollo.
pub fn is_installed_copy() -> bool {
    std::env::current_exe().is_ok_and(|exe| exe.to_string_lossy().eq_ignore_ascii_case(&target().to_string_lossy()))
}

/// Versión instalada, si la hay.
pub fn installed_version() -> Option<String> {
    target().exists().then(|| read_text(ENTRY, "DisplayVersion")).flatten()
}

/// Lo que hay puesto ahora; la primera vez, todo.
pub fn options() -> Options {
    if installed_version().is_none() {
        return Options { desktop: true, menu: true };
    }
    Options { desktop: shortcut(&FOLDERID_Desktop).is_some_and(|p| p.exists()), menu: read_text(MENUS[0].0, "").is_some() }
}

pub fn install(options: Options) -> io::Result<()> {
    // Se copian los bytes y no el archivo: la marca de «descargado de Internet» se queda en el instalador.
    replace(&fs::read(std::env::current_exe()?)?)?;
    register()?;
    let exe = target();
    if let Some(link) = shortcut(&FOLDERID_Programs) {
        shell::link(&link, &exe).map_err(io::Error::other)?;
    }
    if let Some(link) = shortcut(&FOLDERID_Desktop) {
        if options.desktop {
            shell::link(&link, &exe).map_err(io::Error::other)?;
        } else {
            let _ = fs::remove_file(link);
        }
    }
    for (key, folder) in MENUS {
        if options.menu {
            write_text(key, "", "Abrir en Rastro")?;
            write_text(key, "Icon", &exe.to_string_lossy())?;
            write_text(&format!(r"{key}\command"), "", &format!("\"{}\" \"{folder}\"", exe.display()))?;
        } else {
            delete_key(key);
        }
    }
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) };
    Ok(())
}

/// Pone otro ejecutable en su sitio. Windows deja renombrar un programa abierto, pero no sobrescribirlo.
pub fn replace(bytes: &[u8]) -> io::Result<()> {
    replace_at(&home(), bytes)
}

fn replace_at(home: &Path, bytes: &[u8]) -> io::Result<()> {
    fs::create_dir_all(home)?;
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_nanos());
    let (exe, new, old) = (home.join("rastro.exe"), home.join(format!("rastro-nuevo-{stamp}.exe")), home.join(format!("{OLD}{stamp}.exe")));
    let swap = || {
        fs::write(&new, bytes)?;
        let had = exe.exists();
        if had {
            fs::rename(&exe, &old)?;
        }
        fs::rename(&new, &exe).inspect_err(|_| {
            if had {
                let _ = fs::rename(&old, &exe);
            }
        })
    };
    swap().inspect_err(|_| {
        let _ = fs::remove_file(&new);
    })?;
    clean(home);
    Ok(())
}

/// Borra versiones anteriores. Las que sigan abiertas se resisten y caen la próxima vez.
fn clean(home: &Path) {
    for file in fs::read_dir(home).into_iter().flatten().flatten() {
        if file.file_name().to_string_lossy().starts_with(OLD) {
            let _ = fs::remove_file(file.path());
        }
    }
}

/// Tras una actualización, la versión nueva pone al día su registro al abrirse.
pub fn settle() {
    clean(&home());
    if read_text(ENTRY, "DisplayVersion").as_deref() != Some(VERSION) {
        let _ = register();
    }
}

/// La ficha de «Aplicaciones instaladas» de Windows.
fn register() -> io::Result<()> {
    let exe = target();
    let path = exe.display();
    for (name, value) in [
        ("DisplayName", "Rastro".to_owned()),
        ("DisplayVersion", VERSION.to_owned()),
        ("Publisher", "MLA-ex3tav".to_owned()),
        ("DisplayIcon", path.to_string()),
        ("InstallLocation", home().display().to_string()),
        ("UninstallString", format!("\"{path}\" --uninstall")),
        ("QuietUninstallString", format!("\"{path}\" --uninstall --silent")),
    ] {
        write_text(ENTRY, name, &value)?;
    }
    write_number(ENTRY, "EstimatedSize", fs::metadata(&exe).map_or(0, |m| m.len() / 1024) as u32)?;
    write_number(ENTRY, "NoModify", 1)?;
    write_number(ENTRY, "NoRepair", 1)
}

/// Quita accesos y registro. Los archivos se borran en `erase`, cuando este programa termine.
pub fn uninstall() {
    unsafe { EnumWindows(Some(close_window), 0) };
    for folder in [&FOLDERID_Programs, &FOLDERID_Desktop] {
        if let Some(link) = shortcut(folder) {
            let _ = fs::remove_file(link);
        }
    }
    for key in MENUS.map(|m| m.0).into_iter().chain([ENTRY, SETTINGS]) {
        delete_key(key);
    }
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) };
}

/// Un programa abierto no puede borrarse: lo hace la consola en cuanto se cierra.
/// Solo borra nuestros ejecutables, y la carpeta si queda vacía.
pub fn erase() {
    let home = home();
    let (Some(parent), Some(root)) = (home.parent(), std::env::var_os("SystemRoot")) else { return };
    let script = r"/d /c for /l %i in (1,1,30) do @if exist Rastro\rastro*.exe (ping -n 2 127.0.0.1 >nul & del /q Rastro\rastro.exe Rastro\rastro-viejo-*.exe Rastro\rastro-nuevo-*.exe) & rd Rastro";
    let _ = Command::new(Path::new(&root).join(r"System32\cmd.exe")).raw_arg(script).current_dir(parent).creation_flags(CREATE_NO_WINDOW).spawn();
}

/// Cierra solo las ventanas de la copia instalada.
unsafe extern "system" fn close_window(window: HWND, _: LPARAM) -> i32 {
    unsafe {
        let mut class = [0u16; 32];
        GetClassNameW(window, class.as_mut_ptr(), 32);
        if text_of(&class) == CLASS {
            let mut id = 0;
            GetWindowThreadProcessId(window, &mut id);
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
            let (mut path, mut len) = ([0u16; 1024], 1024);
            if !process.is_null() {
                let known = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len) != 0;
                CloseHandle(process);
                if known && Path::new(&text_of(&path).to_lowercase()).starts_with(home().to_string_lossy().to_lowercase()) {
                    PostMessageW(window, WM_CLOSE, 0, 0);
                }
            }
        }
    }
    1
}

fn shortcut(folder: &windows_sys::core::GUID) -> Option<PathBuf> {
    known_folder(folder).map(|f| Path::new(&f).join("Rastro.lnk"))
}

fn write(key: &str, name: &str, kind: u32, data: *const c_void, size: usize) -> io::Result<()> {
    match unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(name).as_ptr(), kind, data, size as u32) } {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

pub fn write_text(key: &str, name: &str, value: &str) -> io::Result<()> {
    let value = wide(value);
    write(key, name, REG_SZ, value.as_ptr().cast(), value.len() * 2)
}

pub fn write_number(key: &str, name: &str, value: u32) -> io::Result<()> {
    write(key, name, REG_DWORD, (&raw const value).cast(), 4)
}

pub fn read_text(key: &str, name: &str) -> Option<String> {
    let (mut out, mut size) = ([0u16; 512], 1024);
    let code = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(name).as_ptr(), RRF_RT_REG_SZ, null_mut(), out.as_mut_ptr().cast(), &mut size)
    };
    (code == 0).then(|| text_of(&out))
}

pub fn read_number(key: &str, name: &str) -> Option<u32> {
    let (mut out, mut size) = (0u32, 4);
    let code = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(name).as_ptr(), RRF_RT_REG_DWORD, null_mut(), (&raw mut out).cast(), &mut size)
    };
    (code == 0).then_some(out)
}

fn delete_key(key: &str) {
    unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(key).as_ptr()) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_running_program_can_be_replaced() {
        let home = std::env::temp_dir().join(format!("rastro-prueba-{}", std::process::id()));
        let system = std::env::var("SystemRoot").unwrap() + r"\System32\ping.exe";
        replace_at(&home, &fs::read(system).unwrap()).unwrap();
        let exe = home.join("rastro.exe");
        let mut running = Command::new(&exe).args(["-n", "30", "127.0.0.1"]).creation_flags(CREATE_NO_WINDOW).spawn().unwrap();
        replace_at(&home, b"nuevo").unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"nuevo");
        running.kill().unwrap();
        running.wait().unwrap();
        clean(&home);
        assert_eq!(fs::read_dir(&home).unwrap().count(), 1);
        fs::remove_dir_all(&home).unwrap();
    }
}
