//! Instala, registra y quita Rastro para la persona actual, sin permiso de administrador.
//! El instalador es este mismo ejecutable: instalar es copiarse.

use std::{
    ffi::c_void,
    fs, io,
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    ptr::{null, null_mut},
    time::{SystemTime, UNIX_EPOCH},
};

use windows_sys::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM},
    Storage::Packaging::Appx::{GetCurrentPackageFamilyName, GetCurrentPackagePath, GetPackagesByPackageFamily},
    Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
    System::{
        Registry::*,
        Threading::{
            CREATE_NO_WINDOW, GetCurrentProcess, GetExitCodeProcess, INFINITE, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW, WaitForSingleObject,
        },
    },
    UI::{
        Shell::{
            FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_LocalAppData, FOLDERID_ProgramFiles, FOLDERID_Programs, FOLDERID_PublicDesktop,
            SEE_MASK_NOCLOSEPROCESS, SHCNE_ASSOCCHANGED, SHCNE_UPDATEITEM, SHCNF_FLUSH, SHCNF_IDLIST, SHCNF_PATHW, SHChangeNotify, SHDeleteEmptyKeyW,
            SHELLEXECUTEINFOW, ShellExecuteExW,
        },
        WindowsAndMessaging::{
            EnumWindows, GetClassNameW, GetWindowThreadProcessId, PostMessageW, SMTO_NORMAL, SW_HIDE, SendMessageTimeoutW, WM_CLOSE,
        },
    },
};

use crate::{
    copier, copy,
    folder::wide,
    measure, settings, shell, standby,
    style::text_of,
    window::{CLASS, known_folder},
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const WARM: &str = "--warm";
/// Datos propios: cuándo se buscó la última actualización.
pub const SETTINGS: &str = r"Software\Rastro";
const ENTRY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Rastro";
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Carpetas, discos y el fondo de una carpeta abierta.
const MENUS: [(&str, &str); 3] = [
    (r"Software\Classes\Directory\shell\Rastro", "%1"),
    (r"Software\Classes\Drive\shell\Rastro", "%1"),
    (r"Software\Classes\Directory\Background\shell\Rastro", "%V"),
];
const CLASSES: &str = r"Software\Classes";
/// Lo que había antes de abrir las carpetas con Rastro, para dejarlo igual.
const BEFORE: &str = r"Software\Rastro\Before";
/// Lo mismo, para la copia de la Microsoft Store: las dos pueden estar a la vez.
const BEFORE_STORE: &str = r"Software\Rastro\BeforeStore";
const OLD: &str = "rastro-viejo-";
const DELEGATE_CLSID: &str = "{8B6F4C2A-3E19-4F0D-9A7B-5C8D2E1F4A60}";
const OPEN_DLL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/rastro_open.dll"));
/// La lleva quien ya se ha lanzado pidiendo permiso de administrador.
pub const ELEVATED: &str = "--elevated";

#[derive(Clone, Copy)]
pub struct Options {
    pub desktop: bool,
    pub menu: bool,
}

pub fn home() -> PathBuf {
    PathBuf::from(known_folder(&FOLDERID_LocalAppData).unwrap_or_default()).join(r"Programs\Rastro")
}

/// La copia para todos los usuarios: la que instala la Microsoft Store.
pub fn machine_home() -> PathBuf {
    PathBuf::from(known_folder(&FOLDERID_ProgramFiles).unwrap_or_default()).join("Rastro")
}

fn target() -> PathBuf {
    home().join("rastro.exe")
}

fn machine_target() -> PathBuf {
    machine_home().join("rastro.exe")
}

/// La copia en marcha: la de todos si esta ventana es esa, si no la de este usuario.
fn installed_target() -> PathBuf {
    if let Some(exe) = launcher() {
        return exe;
    }
    if is_machine_copy() { machine_target() } else { target() }
}

/// Un texto de Windows sobre el paquete en marcha; nada si no va en uno.
fn package_text(ask: unsafe extern "system" fn(*mut u32, *mut u16) -> u32) -> Option<String> {
    let (mut out, mut len) = ([0u16; 1024], 1024);
    (unsafe { ask(&mut len, out.as_mut_ptr()) } == 0).then(|| text_of(&out))
}

/// Si esta ventana es la de la Microsoft Store. No basta con tener paquete: lo heredan los programas que se abren desde ella.
pub fn is_store_copy() -> bool {
    package_text(GetCurrentPackagePath).is_some_and(|home| std::env::current_exe().is_ok_and(|exe| Path::new(&exe.to_string_lossy().to_lowercase()).starts_with(home.to_lowercase())))
}

fn launchers() -> PathBuf {
    PathBuf::from(known_folder(&FOLDERID_LocalAppData).unwrap_or_default()).join(r"Rastro\Store")
}

/// La familia del paquete, si este programa es la copia que abre las carpetas en nombre de la de la Store.
fn launcher_family() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let folder = exe.parent()?;
    let ours = folder.parent()?.to_string_lossy().eq_ignore_ascii_case(&launchers().to_string_lossy());
    ours.then(|| folder.file_name().map(|name| name.to_string_lossy().into_owned())).flatten()
}

/// Con la copia de la Store, lo que se apunta en Windows es otra copia fuera del paquete: la carpeta del paquete cambia
/// con cada versión, y al quitarlo Windows no avisa a nadie. Esa copia se da cuenta y deja las carpetas como estaban.
fn launcher() -> Option<PathBuf> {
    let family = launcher_family().or_else(|| is_store_copy().then(|| package_text(GetCurrentPackageFamilyName)).flatten())?;
    Some(launchers().join(family).join("rastro.exe"))
}

/// Pone la copia de fuera, o la pone al día.
fn put_launcher() -> io::Result<()> {
    let Some(exe) = launcher().filter(|_| is_store_copy()) else { return Ok(()) };
    if exe.exists() && read_text(SETTINGS, "Launcher").as_deref() == Some(VERSION) {
        return Ok(());
    }
    replace_at(exe.parent().unwrap(), &fs::read(std::env::current_exe()?)?)?;
    write_text(SETTINGS, "Launcher", VERSION)
}

/// Al abrir la copia de la Store: si se ha actualizado, su copia de fuera también.
pub fn settle_store() {
    if opens_folders() || has_menu() {
        let _ = put_launcher();
    }
}

/// La copia de fuera pasa la carpeta a la de la Store. Dice si ya está todo hecho; si no, que la abra ella misma.
pub fn hand_over() -> bool {
    let Some(family) = launcher_family() else { return false };
    let words = shell::raw_arguments();
    // Mientras la Store la actualiza puede faltar un momento.
    for wait in [0, 500, 1000, 2000] {
        std::thread::sleep(std::time::Duration::from_millis(wait));
        if has_package(&family) {
            return shell::activate(&format!("{family}!Rastro"), &words).is_ok();
        }
    }
    if has_menu() {
        let _ = set_menu(false);
    }
    // Si algo sigue apuntando aquí, el Explorador nos lo devolvería sin fin.
    if set_opens_folders(false).is_err() || opens_folders() {
        return false;
    }
    let _ = Command::new("explorer.exe").raw_arg(&words).spawn();
    erase_launcher(&family);
    true
}

fn has_package(family: &str) -> bool {
    let (mut count, mut len) = (0, 0);
    let code = unsafe { GetPackagesByPackageFamily(wide(family).as_ptr(), &mut count, null_mut(), &mut len, null_mut()) };
    // Ante la duda, está: quitar las carpetas sin motivo sería peor.
    code != 0 || count > 0
}

fn erase_launcher(family: &str) {
    let (Some(root), Some(parent)) = (std::env::var_os("SystemRoot"), launchers().parent().map(Path::to_owned)) else { return };
    let folder = format!(r"Store\{family}");
    let script = format!(r"/d /c for /l %i in (1,1,30) do @if exist {folder}\rastro.exe (ping -n 2 127.0.0.1 >nul & del /q {folder}\rastro*.exe) & rd {folder} & rd Store");
    let _ = Command::new(Path::new(&root).join(r"System32\cmd.exe")).raw_arg(script).current_dir(parent).creation_flags(CREATE_NO_WINDOW).spawn();
}

/// Si esta ventana es la copia de todos los usuarios.
pub fn is_machine_copy() -> bool {
    std::env::current_exe().is_ok_and(|exe| exe.to_string_lossy().eq_ignore_ascii_case(&machine_target().to_string_lossy()))
}

/// Si esta ventana es la copia instalada para el usuario actual (no Store ni todos los usuarios).
pub fn is_user_copy() -> bool {
    std::env::current_exe().is_ok_and(|exe| exe.to_string_lossy().eq_ignore_ascii_case(&target().to_string_lossy()))
}

/// Si esta ventana es la de la copia instalada y no una suelta o en desarrollo.
pub fn is_installed_copy() -> bool {
    is_user_copy() || is_machine_copy()
}

/// Versión instalada, si la hay.
pub fn installed_version() -> Option<String> {
    if machine_target().exists()
        && let Some(version) = read_text_in(HKEY_LOCAL_MACHINE, ENTRY, "DisplayVersion")
    {
        return Some(version);
    }
    target().exists().then(|| read_text(ENTRY, "DisplayVersion")).flatten()
}

/// Lo que hay puesto ahora; la primera vez, todo.
pub fn options() -> Options {
    if launcher().is_some() {
        return Options { desktop: false, menu: has_menu() };
    }
    if installed_version().is_none() {
        return Options { desktop: true, menu: true };
    }
    let desktop = [&FOLDERID_Desktop, &FOLDERID_PublicDesktop].into_iter().any(|folder| shortcut(folder).is_some_and(|p| p.exists()));
    Options { desktop, menu: read_text(MENUS[0].0, "").is_some() }
}

pub fn install(options: Options) -> io::Result<()> {
    // Se copian los bytes y no el archivo: la marca de «descargado de Internet» se queda en el instalador.
    replace(&fs::read(std::env::current_exe()?)?)?;
    register()?;
    let exe = target();
    if let Some(link) = shortcut(&FOLDERID_Programs) {
        shell::link(&link, &exe).map_err(io::Error::other)?;
    }
    set_desktop_at(&FOLDERID_Desktop, &exe, options.desktop)?;
    set_menu_for(&exe, options.menu)?;
    let _ = set_autostart_in(RUN, &exe, settings::resident());
    refresh_icons();
    Ok(())
}

/// Como `install`, pero para todos los usuarios: Archivos de programa y registro del equipo.
/// La Microsoft Store solo reconoce esta copia; la descarga directa sigue siendo la de arriba.
pub fn install_machine(options: Options) -> io::Result<()> {
    replace_at(&machine_home(), &fs::read(std::env::current_exe()?)?)?;
    warm(&machine_target());
    register_machine()?;
    let exe = machine_target();
    if let Some(link) = shortcut(&FOLDERID_CommonPrograms) {
        shell::link(&link, &exe).map_err(io::Error::other)?;
    }
    set_desktop_at(&FOLDERID_PublicDesktop, &exe, options.desktop)?;
    set_menu_for(&exe, options.menu)?;
    // Las dos copias a la vez dejarían dos entradas en «Aplicaciones instaladas».
    delete_key(ENTRY);
    let _ = delete_value(RUN, "Rastro");
    refresh_icons();
    Ok(())
}

/// Deja la ventana en espera al iniciar sesión en Windows, solo para la copia instalada del usuario.
pub fn set_autostart(on: bool) -> io::Result<()> {
    if on && !is_user_copy() {
        return Ok(());
    }
    set_autostart_in(RUN, &target(), on)
}

fn set_autostart_in(key: &str, exe: &Path, on: bool) -> io::Result<()> {
    if on {
        let command = format!("\"{}\" {}", exe.display(), standby::FLAG);
        if read_text(key, "Rastro").as_deref() == Some(command.as_str()) {
            return Ok(());
        }
        write_text(key, "Rastro", &command)
    } else {
        delete_value(key, "Rastro")
    }
}

/// Pone o quita el acceso directo del escritorio.
pub fn set_desktop(on: bool) -> io::Result<()> {
    if is_machine_copy() {
        set_desktop_at(&FOLDERID_PublicDesktop, &machine_target(), on)
    } else {
        set_desktop_at(&FOLDERID_Desktop, &target(), on)
    }
}

fn set_desktop_at(folder: &windows_sys::core::GUID, exe: &Path, on: bool) -> io::Result<()> {
    match shortcut(folder) {
        Some(link) if on => shell::link(&link, exe).map_err(io::Error::other),
        Some(link) if link.exists() => fs::remove_file(link),
        _ => Ok(()),
    }
}

/// Pone o quita «Abrir en Rastro» del clic derecho.
pub fn set_menu(on: bool) -> io::Result<()> {
    if on {
        put_launcher()?;
    }
    set_menu_for(&installed_target(), on)
}

/// Si la entrada del menú es la de esta copia.
fn has_menu() -> bool {
    let (key, folder) = MENUS[0];
    read_text(&format!(r"{key}\command"), "") == Some(menu_command(&installed_target(), folder))
}

fn menu_command(exe: &Path, folder: &str) -> String {
    format!("\"{}\" \"{folder}\"", exe.display())
}

fn register_open_dll(exe: &Path) -> io::Result<()> {
    if let Some(dir) = exe.parent() {
        put_open_dll(dir)?;
    }
    let dll = exe.with_file_name("rastro_open.dll");
    let inproc = format!(r"{CLASSES}\CLSID\{DELEGATE_CLSID}\InprocServer32");
    write_text(&inproc, "", &dll.display().to_string())?;
    write_text(&inproc, "ThreadingModel", "Apartment")
}

fn set_menu_for(exe: &Path, on: bool) -> io::Result<()> {
    let use_delegate = launcher().is_none();
    if on && use_delegate {
        register_open_dll(exe)?;
    }
    for (key, folder) in MENUS {
        if on {
            write_text(key, "", t!("Abrir en Rastro", "Open in Rastro"))?;
            write_text(key, "Icon", &exe.to_string_lossy())?;
            let command = format!(r"{key}\command");
            write_text(&command, "", &menu_command(exe, folder))?;
            if use_delegate {
                write_text(&command, "DelegateExecute", DELEGATE_CLSID)?;
            }
        } else {
            delete_key(key);
        }
    }
    if !on && !opens_folders() {
        delete_key(&format!(r"{CLASSES}\CLSID\{DELEGATE_CLSID}"));
    }
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) };
    Ok(())
}

/// Lo que hace que Windows abra carpetas, discos y Win+E con Rastro. Las órdenes van antes que quien las usa.
fn takeover(exe: &Path, use_delegate: bool) -> Vec<(String, &'static str, String)> {
    const WIN_E: &str = r"CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command";
    let open = format!("\"{}\" \"%1\"", exe.display());
    let mut entries = Vec::with_capacity(13);
    let delegate_id = if use_delegate {
        let dll = exe.with_file_name("rastro_open.dll");
        let inproc = format!(r"CLSID\{DELEGATE_CLSID}\InprocServer32");
        entries.push((inproc.clone(), "", dll.display().to_string()));
        entries.push((inproc, "ThreadingModel", "Apartment".into()));
        DELEGATE_CLSID.to_owned()
    } else {
        String::new()
    };
    entries.extend([
        (r"Directory\shell\open\command".into(), "", open.clone()),
        (r"Drive\shell\open\command".into(), "", open.clone()),
        (r"Directory\shell".into(), "", "open".into()),
        (r"Drive\shell".into(), "", "open".into()),
        (WIN_E.into(), "", format!("\"{}\"", exe.display())),
        // Con `DelegateExecute` en proceso (`rastro_open.dll`), Explorer despierta la ventana en espera sin crear un proceso nuevo.
        (WIN_E.into(), "DelegateExecute", delegate_id.clone()),
        (r"Folder\shell\open\command".into(), "", open),
        (r"Folder\shell\open\command".into(), "DelegateExecute", delegate_id.clone()),
        (r"Folder\shell".into(), "", "open".into()),
    ]);
    if use_delegate {
        entries.push((r"Directory\shell\open\command".into(), "DelegateExecute", delegate_id.clone()));
        entries.push((r"Drive\shell\open\command".into(), "DelegateExecute", delegate_id));
    }
    entries
}

pub fn opens_folders() -> bool {
    let exe = installed_target();
    let use_delegate = launcher().is_none();
    takeover(&exe, use_delegate).iter().all(|(key, name, ours)| read_text(&format!(r"{CLASSES}\{key}"), name).as_ref() == Some(ours))
}

/// Abre las carpetas con Rastro, o vuelve a lo que hubiera antes.
pub fn set_opens_folders(on: bool) -> io::Result<()> {
    if on {
        put_launcher()?;
    }
    let use_delegate = launcher().is_none();
    let (exe, before) = (installed_target(), if use_delegate { BEFORE } else { BEFORE_STORE });
    if on && use_delegate && let Some(dir) = exe.parent() {
        put_open_dll(dir)?;
    }
    let done = if on { take_folders(CLASSES, before, &exe, use_delegate) } else { give_folders_back(CLASSES, before, &exe, use_delegate) };
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) };
    done
}

fn put_open_dll(home: &Path) -> io::Result<()> {
    fs::create_dir_all(home)?;
    let dll = home.join("rastro_open.dll");
    if fs::read(&dll).ok().as_deref() == Some(OPEN_DLL) {
        return Ok(());
    }
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_nanos());
    let (new, old) = (home.join(format!("rastro-nuevo-{stamp}.dll")), home.join(format!("{OLD}{stamp}.dll")));
    let swap = || {
        fs::write(&new, OPEN_DLL)?;
        let had = dll.exists();
        if had {
            fs::rename(&dll, &old)?;
        }
        fs::rename(&new, &dll).inspect_err(|_| {
            if had {
                let _ = fs::rename(&old, &dll);
            }
        })
    };
    swap().inspect_err(|_| {
        let _ = fs::remove_file(&new);
    })?;
    clean(home);
    Ok(())
}

fn take_folders(classes: &str, before: &str, exe: &Path, use_delegate: bool) -> io::Result<()> {
    let take = || {
        for (key, name, ours) in takeover(exe, use_delegate) {
            let path = format!(r"{classes}\{key}");
            let old = read_text(&path, name);
            if old.as_ref() == Some(&ours) {
                continue;
            }
            let saved = format!("{key}|{name}");
            match old {
                Some(old) => write_text(before, &saved, &old)?,
                // Hay algo que no se sabría devolver: mejor no tocarlo.
                None if has_value(&path, name) => return Err(io::ErrorKind::Unsupported.into()),
                None => delete_value(before, &saved)?,
            }
            write_text(&path, name, &ours)?;
        }
        Ok(())
    };
    // A medias, las carpetas podrían no abrirse.
    take().inspect_err(|_| drop(give_folders_back(classes, before, exe, use_delegate)))
}

fn give_folders_back(classes: &str, before: &str, exe: &Path, use_delegate: bool) -> io::Result<()> {
    let mut done = Ok(());
    for (key, name, ours) in takeover(exe, use_delegate).into_iter().rev() {
        let path = format!(r"{classes}\{key}");
        // Si otro programa lo ha cambiado después, es suyo.
        if read_text(&path, name) == Some(ours) {
            let back = match read_text(before, &format!("{key}|{name}")) {
                Some(old) => write_text(&path, name, &old),
                None => delete_value(&path, name),
            };
            done = done.and(back);
        }
        // Las claves que se queden vacías, de dentro afuera.
        let mut empty = path.as_str();
        while empty.len() > classes.len() && unsafe { SHDeleteEmptyKeyW(HKEY_CURRENT_USER, wide(empty).as_ptr()) } == 0 {
            empty = empty.rsplit_once('\\').map_or("", |(parent, _)| parent);
        }
    }
    if done.is_ok() {
        delete_key(before);
    }
    done
}

/// Pone otro ejecutable en su sitio. Windows deja renombrar un programa abierto, pero no sobrescribirlo.
pub fn replace(bytes: &[u8]) -> io::Result<()> {
    replace_at(&home(), bytes)?;
    warm(&target());
    Ok(())
}

/// Abre y cierra el programa recién puesto, sin ventana: el antivirus lo revisa ahora y no al volver a abrirse.
fn warm(exe: &Path) {
    let Ok(mut child) = Command::new(exe).arg(WARM).spawn() else { return };
    unsafe { WaitForSingleObject(child.as_raw_handle(), 10_000) };
    let _ = child.try_wait();
}

fn replace_at(home: &Path, bytes: &[u8]) -> io::Result<()> {
    // La que espera es de la versión que se va. En los tests no: sería la del Rastro instalado.
    #[cfg(not(test))]
    standby::dismiss();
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

/// Tras una actualización, la versión nueva pone al día su registro al abrirse. Dice si era el caso.
pub fn settle() -> bool {
    clean(&home());
    clean(&machine_home());
    if is_machine_copy() {
        let updated = read_text_in(HKEY_LOCAL_MACHINE, ENTRY, "DisplayVersion").as_deref() != Some(VERSION);
        if updated {
            let _ = register_machine();
            refresh_icons();
        }
        return updated;
    }
    let updated = read_text(ENTRY, "DisplayVersion").as_deref() != Some(VERSION);
    if updated {
        let _ = register();
        let _ = set_autostart(settings::resident());
        // Si ya era explorador predeterminado de una versión anterior sin `rastro_open.dll`, actualizar las claves.
        let open = format!("\"{}\" \"%1\"", target().display());
        if read_text(&format!(r"{CLASSES}\Folder\shell\open\command"), "").as_deref() == Some(open.as_str()) {
            let _ = set_opens_folders(true);
        }
        if has_menu() {
            let _ = set_menu(true);
        }
        refresh_icons();
    }
    updated
}

/// Windows guarda copias de los iconos: sin avisarle, la barra de tareas y los accesos siguen con el de la versión anterior.
fn refresh_icons() {
    let links = [&FOLDERID_Programs, &FOLDERID_Desktop, &FOLDERID_CommonPrograms, &FOLDERID_PublicDesktop]
        .into_iter()
        .filter_map(shortcut)
        .filter(|l| l.exists());
    for path in [target(), machine_target()].into_iter().chain(links) {
        let path = wide(&path.to_string_lossy());
        unsafe { SHChangeNotify(SHCNE_UPDATEITEM as i32, SHCNF_PATHW | SHCNF_FLUSH, path.as_ptr().cast(), null()) };
    }
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) };
}

/// La ficha de «Aplicaciones instaladas» de Windows.
fn register() -> io::Result<()> {
    register_in(HKEY_CURRENT_USER, &target(), false)
}

/// La misma ficha, pero del equipo: es la única que la Microsoft Store sabe encontrar.
fn register_machine() -> io::Result<()> {
    register_in(HKEY_LOCAL_MACHINE, &machine_target(), true)
}

fn register_in(hive: HKEY, exe: &Path, machine: bool) -> io::Result<()> {
    let path = exe.display();
    let suffix = if machine { " --all-users" } else { "" };
    for (name, value) in [
        ("DisplayName", "Rastro".to_owned()),
        ("DisplayVersion", VERSION.to_owned()),
        ("Publisher", "MLA-ex3tav".to_owned()),
        ("DisplayIcon", path.to_string()),
        ("InstallLocation", exe.parent().map_or_else(String::new, |p| p.display().to_string())),
        ("UninstallString", format!("\"{path}\" --uninstall{suffix}")),
        ("QuietUninstallString", format!("\"{path}\" --uninstall --silent{suffix}")),
    ] {
        write_text_in(hive, ENTRY, name, &value)?;
    }
    write_number_in(hive, ENTRY, "EstimatedSize", fs::metadata(exe).map_or(0, |m| m.len() / 1024) as u32)?;
    write_number_in(hive, ENTRY, "NoModify", 1)?;
    write_number_in(hive, ENTRY, "NoRepair", 1)
}

/// Pone la versión descargada en la copia de todos los usuarios, elevando el instalador.
pub fn replace_elevated(bytes: &[u8]) -> io::Result<()> {
    let temp = std::env::temp_dir().join("Rastro-Instalador.exe");
    fs::write(&temp, bytes)?;
    let done = run_elevated(&temp, "--install --silent --all-users");
    let _ = fs::remove_file(&temp);
    match done {
        Ok(0) => Ok(()),
        Ok(code) => Err(io::Error::other(tf!("El instalador salió con el código {code}", "The installer exited with code {code}", code = code))),
        Err(error) => Err(error),
    }
}

/// Si este proceso no va como administrador, se repite elevado y se devuelve su código. Si ya va, `None`.
pub fn ensure_elevated(parameters: &str) -> Option<i32> {
    if elevated() {
        return None;
    }
    // Ya se pidió una vez y sigue sin permiso: repetirlo abriría instaladores sin fin.
    if std::env::args().any(|arg| arg == ELEVATED) {
        return Some(1);
    }
    let exe = std::env::current_exe().ok()?;
    Some(run_elevated(&exe, &format!("{parameters} {ELEVATED}")).unwrap_or(1))
}

pub(crate) fn elevated() -> bool {
    elevation() == Some(true)
}

/// Si este proceso va como administrador, o nada si Windows no lo dice.
fn elevation() -> Option<bool> {
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut elevation: TOKEN_ELEVATION = std::mem::zeroed();
        let size = std::mem::size_of_val(&elevation) as u32;
        // El último no puede ser nulo: sin él falla siempre, y el instalador se creía sin permiso.
        let mut used = 0;
        let ok = GetTokenInformation(token, TokenElevation, (&raw mut elevation).cast(), size, &mut used) != 0;
        CloseHandle(token);
        ok.then_some(elevation.TokenIsElevated != 0)
    }
}

/// Lanza un programa elevado, espera a que termine y devuelve su código de salida.
pub fn run_elevated(exe: &Path, parameters: &str) -> io::Result<i32> {
    let (verb, file, args) = (wide("runas"), wide(&exe.to_string_lossy()), wide(parameters));
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = args.as_ptr();
    info.nShow = SW_HIDE;
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let process = info.hProcess;
    if process.is_null() {
        return Err(io::ErrorKind::NotFound.into());
    }
    unsafe {
        WaitForSingleObject(process, INFINITE);
        let mut code = 1;
        if GetExitCodeProcess(process, &mut code) == 0 {
            code = 1;
        }
        CloseHandle(process);
        Ok(code as i32)
    }
}

/// Quita accesos y registro. Los archivos se borran en `erase`, cuando este programa termine.
pub fn uninstall() {
    // Lo primero: sin el programa, las carpetas dejarían de abrirse.
    let _ = set_opens_folders(false);
    unsafe { EnumWindows(Some(close_window), 0) };
    // Las copias a medias ya no las va a seguir nadie.
    if let Some(folder) = copy::jobs_folder() {
        copy::pending(&folder).iter().for_each(|order| order.abandon(&folder));
        copy::forget_all(&folder);
        let _ = measure::memory().map(fs::remove_file);
        let _ = folder.parent().map(fs::remove_dir);
    }
    for list in [copier::FAILED_LISTS.0, copier::FAILED_LISTS.1] {
        let _ = fs::remove_file(std::env::temp_dir().join(list));
    }
    for folder in [&FOLDERID_Programs, &FOLDERID_Desktop, &FOLDERID_CommonPrograms, &FOLDERID_PublicDesktop] {
        if let Some(link) = shortcut(folder) {
            let _ = fs::remove_file(link);
        }
    }
    for key in MENUS.map(|m| m.0).into_iter().chain([ENTRY, SETTINGS]) {
        delete_key(key);
    }
    delete_key(&format!(r"{CLASSES}\CLSID\{DELEGATE_CLSID}"));
    let _ = delete_value(RUN, "Rastro");
    delete_key_in(HKEY_LOCAL_MACHINE, ENTRY);
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED as i32, SHCNF_IDLIST, null(), null()) };
}

/// Un programa abierto no puede borrarse: lo hace la consola en cuanto se cierra.
/// Solo borra nuestros ejecutables, y la carpeta si queda vacía.
pub fn erase() {
    let Some(root) = std::env::var_os("SystemRoot") else { return };
    let script = r"/d /c for /l %i in (1,1,30) do @if exist Rastro\rastro*.* (ping -n 2 127.0.0.1 >nul & del /q Rastro\rastro.exe Rastro\rastro_open.dll Rastro\rastro-viejo-*.* Rastro\rastro-nuevo-*.*) & rd Rastro";
    for folder in [home(), machine_home()] {
        if !folder.join("rastro.exe").exists() {
            continue;
        }
        let Some(parent) = folder.parent() else { continue };
        let _ = Command::new(Path::new(&root).join(r"System32\cmd.exe")).raw_arg(script).current_dir(parent).creation_flags(CREATE_NO_WINDOW).spawn();
    }
}

/// Cierra solo las ventanas de la copia instalada.
unsafe extern "system" fn close_window(window: HWND, _: LPARAM) -> i32 {
    unsafe {
        let mut class = [0u16; 32];
        GetClassNameW(window, class.as_mut_ptr(), 32);
        let class = text_of(&class);
        if class == CLASS || class == copier::CLASS {
            let mut id = 0;
            GetWindowThreadProcessId(window, &mut id);
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
            let (mut path, mut len) = ([0u16; 1024], 1024);
            if !process.is_null() {
                let known = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len) != 0;
                CloseHandle(process);
                let running = text_of(&path).to_lowercase();
                let ours = [home(), machine_home()].into_iter().any(|folder| Path::new(&running).starts_with(folder.to_string_lossy().to_lowercase()));
                if known && ours {
                    if class == copier::CLASS {
                        // Espera a que suelte los archivos.
                        SendMessageTimeoutW(window, copier::WM_LEAVE, 0, 0, SMTO_NORMAL, 6000, null_mut());
                    } else {
                        PostMessageW(window, WM_CLOSE, 0, 0);
                    }
                }
            }
        }
    }
    1
}

fn shortcut(folder: &windows_sys::core::GUID) -> Option<PathBuf> {
    known_folder(folder).map(|f| Path::new(&f).join("Rastro.lnk"))
}

fn write_in(hive: HKEY, key: &str, name: &str, kind: u32, data: *const c_void, size: usize) -> io::Result<()> {
    match unsafe { RegSetKeyValueW(hive, wide(key).as_ptr(), wide(name).as_ptr(), kind, data, size as u32) } {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

pub fn write_text(key: &str, name: &str, value: &str) -> io::Result<()> {
    write_text_in(HKEY_CURRENT_USER, key, name, value)
}

pub fn write_text_in(hive: HKEY, key: &str, name: &str, value: &str) -> io::Result<()> {
    let value = wide(value);
    write_in(hive, key, name, REG_SZ, value.as_ptr().cast(), value.len() * 2)
}

pub fn write_number(key: &str, name: &str, value: u32) -> io::Result<()> {
    write_number_in(HKEY_CURRENT_USER, key, name, value)
}

fn write_number_in(hive: HKEY, key: &str, name: &str, value: u32) -> io::Result<()> {
    write_in(hive, key, name, REG_DWORD, (&raw const value).cast(), 4)
}

pub fn read_text(key: &str, name: &str) -> Option<String> {
    read_text_in(HKEY_CURRENT_USER, key, name)
}

pub fn read_text_in(hive: HKEY, key: &str, name: &str) -> Option<String> {
    let (key, name) = (wide(key), wide(name));
    let read = |out: *mut u16, size: &mut u32| unsafe { RegGetValueW(hive, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, null_mut(), out.cast(), size) == 0 };
    let mut size = 0;
    if !read(null_mut(), &mut size) {
        return None;
    }
    let mut out = vec![0u16; size as usize / 2 + 1];
    read(out.as_mut_ptr(), &mut size).then(|| text_of(&out))
}

pub fn read_number(key: &str, name: &str) -> Option<u32> {
    let (mut out, mut size) = (0u32, 4);
    let code = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(name).as_ptr(), RRF_RT_REG_DWORD, null_mut(), (&raw mut out).cast(), &mut size)
    };
    (code == 0).then_some(out)
}

fn has_value(key: &str, name: &str) -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(name).as_ptr(), RRF_RT_ANY, null_mut(), null_mut(), null_mut()) == 0 }
}

fn delete_value(key: &str, name: &str) -> io::Result<()> {
    match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, wide(key).as_ptr(), wide(name).as_ptr()) } {
        // 2: ya no estaba.
        0 | 2 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

fn delete_key(key: &str) {
    delete_key_in(HKEY_CURRENT_USER, key);
}

fn delete_key_in(hive: HKEY, key: &str) {
    unsafe { RegDeleteTreeW(hive, wide(key).as_ptr()) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_says_if_it_is_elevated() {
        // Sin respuesta, el instalador para todos los usuarios se lanzaría a sí mismo.
        assert!(elevation().is_some());
    }

    #[test]
    fn folders_go_back_to_how_they_were() {
        let root = format!(r"Software\RastroTest-{}", std::process::id());
        let (classes, before) = (format!(r"{root}\Classes"), format!(r"{root}\Before"));
        let exe = Path::new(r"C:\Rastro\rastro.exe");
        let at = |key: &str| format!(r"{classes}\{key}");
        let all = || takeover(exe, true).into_iter().map(|(key, name, _)| (has_value(&at(&key), name), read_text(&at(&key), name))).collect::<Vec<_>>();
        // Otro explorador ya puesto en las carpetas, y otra entrada en los discos.
        write_text(&at(r"Directory\shell"), "", "otro").unwrap();
        write_text(&at(r"Directory\shell\open\command"), "", "otro.exe").unwrap();
        write_text(&at(r"Drive\shell\Otro"), "", "Otro").unwrap();
        let start = all();
        // Activarlo dos veces no debe perder lo que había.
        take_folders(&classes, &before, exe, true).unwrap();
        take_folders(&classes, &before, exe, true).unwrap();
        assert!(takeover(exe, true).iter().all(|(key, name, ours)| read_text(&at(key), name).as_ref() == Some(ours)));
        give_folders_back(&classes, &before, exe, true).unwrap();
        assert_eq!(all(), start);
        assert_eq!(read_text(&at(r"Drive\shell\Otro"), "").as_deref(), Some("Otro"));
        // No quedan claves nuestras vacías: borrarlas daría «no existe».
        for key in [r"CLSID", r"Drive\shell\open", r"Folder\shell\open"] {
            assert_eq!(unsafe { SHDeleteEmptyKeyW(HKEY_CURRENT_USER, wide(&at(key)).as_ptr()) }, 2, "{key}");
        }
        // Lo que otro programa cambie después se respeta.
        take_folders(&classes, &before, exe, true).unwrap();
        write_text(&at(r"Drive\shell"), "", "nuevo").unwrap();
        give_folders_back(&classes, &before, exe, true).unwrap();
        assert_eq!(read_text(&at(r"Drive\shell"), "").as_deref(), Some("nuevo"));
        // Lo que no se sabe devolver no se toca, y no queda nada a medias.
        write_number(&at(r"Drive\shell"), "", 7).unwrap();
        assert!(take_folders(&classes, &before, exe, true).is_err());
        assert_eq!(all()[..3], start[..3]);
        delete_key(&root);
    }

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

    #[test]
    fn autostart_writes_and_cleans_up() {
        let key = format!(r"Software\RastroTestRun-{}", std::process::id());
        let exe = Path::new(r"C:\Rastro\rastro.exe");
        set_autostart_in(&key, exe, true).unwrap();
        assert_eq!(read_text(&key, "Rastro").as_deref(), Some(r#""C:\Rastro\rastro.exe" --standby"#));
        set_autostart_in(&key, exe, false).unwrap();
        assert_eq!(read_text(&key, "Rastro"), None);
        // Borrarlo otra vez cuando ya no está no falla.
        set_autostart_in(&key, exe, false).unwrap();
        delete_key(&key);
    }
}
