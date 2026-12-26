//! Los programas instalados, como los apunta Windows en el registro, y cómo se quitan: siempre con su propio desinstalador.

use std::{
    collections::HashSet,
    ffi::c_void,
    mem::{size_of, zeroed},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::GetLongPathNameW,
    System::{Registry::*, Threading::*},
    UI::{
        Shell::*,
        WindowsAndMessaging::{HICON, PrivateExtractIconsW, SW_SHOWNORMAL},
    },
};

use super::processes;
use crate::{folder::wide, install::read_text_in, style::text_of, window::known_folder};

const LIST: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
const LIST_32: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";

#[derive(Clone, Debug, Default)]
pub struct Program {
    pub name: String,
    pub maker: String,
    /// Lo que dice el instalador, o lo medido. 0 si no se sabe.
    pub size: u64,
    /// Cuándo se instaló, como AAAAMMDD. 0 si no se sabe.
    pub date: u32,
    pub folder: Option<PathBuf>,
    pub icon: String,
    command: String,
    user: bool,
    key: String,
}

fn hive(user: bool) -> HKEY {
    if user { HKEY_CURRENT_USER } else { HKEY_LOCAL_MACHINE }
}

fn number(hive: HKEY, key: &str, name: &str) -> Option<u32> {
    let (mut out, mut size) = (0u32, 4);
    let code = unsafe { RegGetValueW(hive, wide(key).as_ptr(), wide(name).as_ptr(), RRF_RT_REG_DWORD, null_mut(), (&raw mut out).cast(), &mut size) };
    (code == 0).then_some(out)
}

fn keys(hive: HKEY, path: &str) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let mut key = null_mut();
        if RegOpenKeyExW(hive, wide(path).as_ptr(), 0, KEY_READ, &mut key) != 0 {
            return out;
        }
        for i in 0.. {
            let (mut name, mut len) = ([0u16; 256], 256);
            if RegEnumKeyExW(key, i, name.as_mut_ptr(), &mut len, null(), null_mut(), null_mut(), null_mut()) != 0 {
                break;
            }
            out.push(text_of(&name));
        }
        RegCloseKey(key);
    }
    out
}

pub fn list() -> Vec<Program> {
    let mut out: Vec<Program> = Vec::new();
    let mut seen = HashSet::new();
    for (user, path) in [(false, LIST), (false, LIST_32), (true, LIST)] {
        for name in keys(hive(user), path) {
            let Some(program) = read(user, format!(r"{path}\{name}"), &name) else { continue };
            if seen.insert((program.name.to_lowercase(), program.command.to_lowercase())) {
                out.push(program);
            }
        }
    }
    out
}

fn read(user: bool, key: String, id: &str) -> Option<Program> {
    let hive = hive(user);
    let text = |name: &str| read_text_in(hive, &key, name).map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
    let yes = |name: &str| number(hive, &key, name) == Some(1);
    // Piezas de otros programas y parches: tampoco los enseña Windows.
    if yes("SystemComponent") || yes("NoRemove") || text("ParentKeyName").is_some() {
        return None;
    }
    let command = if yes("WindowsInstaller") && id.starts_with('{') { format!("MsiExec.exe /X{id}") } else { text("UninstallString")? };
    Some(Program {
        name: text("DisplayName")?,
        maker: text("Publisher").unwrap_or_default(),
        size: number(hive, &key, "EstimatedSize").unwrap_or(0) as u64 * 1024,
        date: text("InstallDate").and_then(|d| d.parse().ok()).filter(|d| (1980_01_01..2200_00_00).contains(d)).unwrap_or(0),
        folder: text("InstallLocation").map(|f| PathBuf::from(f.trim_matches('"').trim_end_matches('\\'))).filter(|f| only_its_own(f)),
        icon: text("DisplayIcon").unwrap_or_default(),
        command,
        user,
        key,
    })
}

/// Si esa carpeta puede ser de un solo programa: ni un disco, ni Windows, ni una compartida.
fn only_its_own(folder: &Path) -> bool {
    let low = folder.to_string_lossy().to_lowercase();
    if !folder.is_absolute() || low.split('\\').any(|part| part == ".." || part.contains('/')) || low.starts_with(r"\\") {
        return false;
    }
    let shared = [&FOLDERID_Windows, &FOLDERID_ProgramFiles, &FOLDERID_ProgramFilesX86, &FOLDERID_ProgramFilesCommon, &FOLDERID_ProgramFilesCommonX86, &FOLDERID_UserProgramFiles, &FOLDERID_ProgramData, &FOLDERID_LocalAppData, &FOLDERID_RoamingAppData, &FOLDERID_Profile, &FOLDERID_Desktop, &FOLDERID_Documents, &FOLDERID_Downloads, &FOLDERID_Pictures, &FOLDERID_Music, &FOLDERID_Videos, &FOLDERID_Public];
    let shared: Vec<String> = shared.iter().filter_map(|f| known_folder(f)).map(|f| f.to_lowercase()).collect();
    // Ni una de esas, ni una que las contenga, ni nada de dentro de Windows.
    low.len() > 3 && !shared.iter().any(|s| Path::new(s).starts_with(&low)) && !Path::new(&low).starts_with(&shared[0])
}

/// El programa y sus parámetros. Muchos lo escriben sin comillas aunque la ruta tenga espacios.
fn split(command: &str, exists: impl Fn(&str) -> bool) -> (String, String) {
    let command = command.trim();
    if let Some((exe, rest)) = command.strip_prefix('"').and_then(|c| c.split_once('"')) {
        return (exe.to_owned(), rest.trim().to_owned());
    }
    let cuts = command.char_indices().filter(|c| c.1 == ' ').map(|c| c.0).chain([command.len()]);
    let found = cuts.clone().find(|at| {
        let exe = &command[..*at];
        exists(exe) || !exe.to_lowercase().ends_with(".exe") && exists(&format!("{exe}.exe"))
    });
    let at = found.or_else(|| cuts.clone().find(|at| command[..*at].to_lowercase().ends_with(".exe"))).or_else(|| cuts.clone().next()).unwrap_or(command.len());
    (command[..at].to_owned(), command[at..].trim().to_owned())
}

pub enum Outcome {
    Gone,
    /// Sigue instalado: se canceló, o falló.
    Still,
    /// No se pudo ni abrir su desinstalador.
    Failed,
}

impl Program {
    pub fn installed(&self) -> bool {
        read_text_in(hive(self.user), &self.key, "DisplayName").is_some()
    }

    /// Abre su desinstalador y espera a que acabe, él y lo que él abra.
    pub fn uninstall(&self, window: isize) -> Outcome {
        let (exe, arguments) = split(&self.command, |p| Path::new(p).is_file());
        // Algunos apuntan el de reparar: `/I` lo abriría sin quitar nada.
        let msi = exe.to_lowercase().trim_end_matches(".exe").ends_with("msiexec");
        let arguments = if msi { arguments.replacen("/I{", "/X{", 1).replacen("/i{", "/X{", 1) } else { arguments };
        let folder = Path::new(&exe).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let before: HashSet<u32> = processes().iter().map(|p| p.id).collect();
        let (file, parameters, folder) = (wide(&exe), wide(&arguments), wide(&folder));
        unsafe {
            let mut info = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
                hwnd: window as HWND,
                lpFile: file.as_ptr(),
                lpParameters: parameters.as_ptr(),
                lpDirectory: folder.as_ptr(),
                nShow: SW_SHOWNORMAL,
                ..zeroed()
            };
            if ShellExecuteExW(&mut info) == 0 {
                // Decir que no a la pregunta de permiso no es un fallo.
                return if GetLastError() == ERROR_CANCELLED { Outcome::Still } else { Outcome::Failed };
            }
            if !info.hProcess.is_null() {
                self.follow(info.hProcess, &before);
                CloseHandle(info.hProcess);
            }
        }
        // El registro puede tardar un poco en enterarse.
        let start = Instant::now();
        while self.installed() && start.elapsed() < Duration::from_secs(3) {
            thread::sleep(Duration::from_millis(200));
        }
        if self.installed() { Outcome::Still } else { Outcome::Gone }
    }

    /// Muchos desinstaladores se copian a otro sitio, abren esa copia y se cierran: hay que esperar también a la copia.
    /// `before`: lo que ya estaba abierto. Windows repite los números, y uno de esos podría parecer hijo suyo.
    unsafe fn follow(&self, process: HANDLE, before: &HashSet<u32>) {
        let mut family = HashSet::from([unsafe { GetProcessId(process) }]);
        let mut gone = None;
        loop {
            let running = unsafe { WaitForSingleObject(process, 400) } == WAIT_TIMEOUT;
            let all: Vec<_> = processes().into_iter().filter(|p| !before.contains(&p.id)).collect();
            // Una vuelta por generación: el orden de la lista no dice quién abrió a quién.
            while all.iter().filter(|p| family.contains(&p.parent)).map(|p| p.id).collect::<Vec<_>>().into_iter().filter(|id| family.insert(*id)).count() > 0 {}
            if !running && !all.iter().any(|p| family.contains(&p.id)) {
                return;
            }
            // Quitado ya, se le deja acabar, pero no se espera a la página de despedida que abra en el navegador.
            if !running && !self.installed() && gone.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(6) {
                return;
            }
        }
    }

    /// Lo que dejó: su carpeta, y las de sus datos si se llaman justo como él.
    pub fn leftovers(&self, others: &[Program]) -> Vec<PathBuf> {
        let name = plain_name(&self.name);
        let mut out: Vec<PathBuf> = self.folder.iter().cloned().collect();
        if name.chars().count() >= 4 {
            out.extend([&FOLDERID_RoamingAppData, &FOLDERID_LocalAppData, &FOLDERID_ProgramData].iter().filter_map(|f| known_folder(f)).map(|f| Path::new(&f).join(name)));
        }
        let mut seen = HashSet::new();
        out.retain(|folder| {
            let shared = others.iter().any(|o| {
                plain_name(&o.name).eq_ignore_ascii_case(name) || o.folder.as_ref().is_some_and(|f| within(f, folder) || within(folder, f))
            });
            !shared && only_its_own(folder) && folder.symlink_metadata().is_ok_and(|m| m.is_dir()) && seen.insert(folder.to_string_lossy().to_lowercase())
        });
        out
    }
}

fn within(inner: &Path, outer: &Path) -> bool {
    Path::new(&inner.to_string_lossy().to_lowercase()).starts_with(outer.to_string_lossy().to_lowercase())
}

/// "7-Zip 24.08 (x64)" es "7-Zip".
fn plain_name(name: &str) -> &str {
    let mut name = name.trim();
    loop {
        let short = name.strip_suffix(')').and_then(|n| n.rsplit_once('(')).map(|n| n.0.trim_end()).or_else(|| {
            let (rest, last) = name.rsplit_once(' ')?;
            let digits = last.trim_start_matches(['v', 'V']);
            let version = digits.contains('.') && digits.starts_with(|c: char| c.is_ascii_digit()) && digits.chars().all(|c| c.is_ascii_digit() || c == '.');
            (version || last == "-" || last.eq_ignore_ascii_case("version")).then(|| rest.trim_end())
        });
        match short.filter(|s| !s.is_empty()) {
            Some(short) => name = short,
            None => return name,
        }
    }
}

/// Su icono, a ese tamaño.
pub fn icon(program: &Program, side: i32) -> Option<isize> {
    let text = program.icon.trim();
    let (path, index) = match text.rsplit_once(',') {
        Some((path, index)) if index.trim().parse::<i32>().is_ok() => (path, index.trim().parse().unwrap()),
        _ => (text, 0),
    };
    let path = path.trim().trim_matches('"');
    if path.len() < 4 || path.starts_with(r"\\") {
        return None;
    }
    let mut full = [0u16; 260];
    unsafe {
        let len = GetLongPathNameW(wide(path).as_ptr(), full.as_mut_ptr(), 260);
        if len == 0 || len >= 260 {
            return None;
        }
        let mut icon: HICON = null_mut();
        let found = PrivateExtractIconsW(full.as_ptr(), index, side, side, &mut icon, null_mut(), 1, 0);
        (found != u32::MAX && !icon.is_null()).then_some(icon as *mut c_void as isize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_uninstaller() {
        let real = |p: &str| p == r"C:\Program Files\Cosa\quitar.exe";
        let of = |c: &str| split(c, real);
        let two = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(of(r#""C:\Program Files\Cosa\quitar.exe" /S _?=C:\x"#), two(r"C:\Program Files\Cosa\quitar.exe", r"/S _?=C:\x"));
        assert_eq!(of(r"C:\Program Files\Cosa\quitar.exe /S"), two(r"C:\Program Files\Cosa\quitar.exe", "/S"));
        assert_eq!(of(r"C:\Otra cosa\ya no.exe -u"), two(r"C:\Otra cosa\ya no.exe", "-u"));
        assert_eq!(of("MsiExec.exe /X{AB}"), two("MsiExec.exe", "/X{AB}"));
        assert_eq!(of("rundll32 cosa.dll,Quitar"), two("rundll32", "cosa.dll,Quitar"));
    }

    #[test]
    fn never_calls_a_shared_folder_its_own() {
        for bad in [r"C:\", "C:", r"C:\Windows", r"C:\Windows\System32", r"C:\Program Files", r"C:\Users", r"C:\ProgramData", "Cosa", r"\\servidor\x\y", r"C:\Program Files\..\Windows", ""] {
            assert!(!only_its_own(Path::new(bad)), "{bad}");
        }
        let home = known_folder(&FOLDERID_Documents).unwrap();
        assert!(!only_its_own(Path::new(&home)));
        assert!(only_its_own(Path::new(r"C:\Program Files\Cosa")));
        assert!(only_its_own(Path::new(r"D:\Juegos\Cosa")));
    }

    #[test]
    fn knows_the_name_without_the_version() {
        assert_eq!(["7-Zip 24.08 (x64)", "Git", "Cosa version 1.2", "Python 3.12.1 (64-bit)", "Office 16", "(raro)"].map(plain_name), ["7-Zip", "Git", "Cosa", "Python", "Office 16", "(raro)"]);
    }

    #[test]
    fn leftovers_respect_the_others() {
        let root = std::env::temp_dir().join(format!("rastro-restos-{}", std::process::id()));
        std::fs::create_dir_all(root.join(r"suite\pieza")).unwrap();
        let of = |name: &str, folder: &str| Program { name: name.into(), folder: Some(root.join(folder)), ..Default::default() };
        let (suite, piece) = (of("Rastro suite de prueba", "suite"), of("Rastro pieza de prueba", r"suite\pieza"));
        assert_eq!(suite.leftovers(&[]), [root.join("suite")]);
        assert!(suite.leftovers(std::slice::from_ref(&piece)).is_empty());
        assert!(piece.leftovers(&[suite]).is_empty());
        std::fs::remove_dir_all(&root).unwrap();
        assert!(piece.leftovers(&[]).is_empty());
    }

    #[test]
    fn reads_the_list_of_this_computer() {
        let all = list();
        assert!(all.iter().all(|p| !p.name.is_empty() && !p.command.is_empty() && p.installed()));
    }
}
