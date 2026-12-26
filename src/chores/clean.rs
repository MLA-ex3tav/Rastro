//! Qué se puede borrar sin perder nada: temporales y cachés, siempre de una lista cerrada de carpetas.
//! Los enlaces no se siguen ni se tocan, y lo que esté en uso se queda.

use std::{
    collections::HashSet,
    fs::{self, DirEntry},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    time::{Duration, SystemTime},
};

use rayon::prelude::*;
use windows_sys::Win32::{
    Storage::FileSystem::{FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT},
    UI::Shell::{FOLDERID_LocalAppData, FOLDERID_RoamingAppData},
};

use super::running;
use crate::{trash, window::known_folder};

/// Un temporal de hace menos puede ser de algo que sigue en marcha.
const FRESH: Duration = Duration::from_secs(24 * 3600);

pub struct Task {
    pub name: String,
    pub why: &'static str,
    /// Viene marcada: borrarla no se nota.
    pub on: bool,
    what: What,
    /// El programa que la usa. Abierto, no se toca.
    owner: Option<&'static str>,
}

enum What {
    Bin,
    Folders { roots: Vec<PathBuf>, old: bool },
}

#[derive(Default, Clone, Copy, PartialEq, Debug)]
pub struct Sum {
    pub files: usize,
    pub bytes: u64,
}

impl std::ops::Add for Sum {
    type Output = Sum;
    fn add(self, other: Sum) -> Sum {
        Sum { files: self.files + other.files, bytes: self.bytes + other.bytes }
    }
}

/// Las que hay en este equipo.
pub fn tasks() -> Vec<Task> {
    let (Some(local), Some(roaming)) = (known_folder(&FOLDERID_LocalAppData).map(PathBuf::from), known_folder(&FOLDERID_RoamingAppData).map(PathBuf::from)) else { return vec![] };
    let mut out = Vec::new();
    let mut add = |name: String, why, on, owner, old, roots: Vec<PathBuf>| {
        let roots: Vec<PathBuf> = roots.into_iter().filter(|r| r.symlink_metadata().is_ok_and(|m| m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)).collect();
        if !roots.is_empty() {
            out.push(Task { name, why, on, what: What::Folders { roots, old }, owner });
        }
    };
    add(t!("Archivos temporales", "Temporary files").into(), t!("Lo que los programas dejaron atrás hace más de un día", "What programs left behind more than a day ago"), true, None, true, vec![local.join("Temp")]);
    add(
        t!("Informes de errores", "Error reports").into(),
        t!("Copias de memoria de programas que se cerraron solos", "Memory dumps from programs that crashed"),
        true,
        None,
        false,
        [r"CrashDumps", r"Microsoft\Windows\WER\ReportArchive", r"Microsoft\Windows\WER\ReportQueue"].map(|f| local.join(f)).into(),
    );
    let web = t!("Copias de páginas ya vistas. No borra contraseñas, historial ni sesiones", "Copies of pages already seen. Doesn't delete passwords, history or sign-ins");
    for (name, exe, folder) in [
        ("Chrome", "chrome.exe", r"Google\Chrome\User Data"),
        ("Edge", "msedge.exe", r"Microsoft\Edge\User Data"),
        ("Brave", "brave.exe", r"BraveSoftware\Brave-Browser\User Data"),
        ("Vivaldi", "vivaldi.exe", r"Vivaldi\User Data"),
    ] {
        add(tf!("Caché de {app}", "{app} cache", app = name), web, true, Some(exe), false, browser(&local.join(folder)));
    }
    let profiles = below(&local.join(r"Mozilla\Firefox\Profiles")).into_iter().map(|p| p.join("cache2")).collect();
    add(tf!("Caché de {app}", "{app} cache", app = "Firefox"), web, true, Some("firefox.exe"), false, profiles);
    let copies = t!("Copias de imágenes y páginas que el programa vuelve a descargar", "Copies of images and pages the program downloads again");
    for (name, exe, folder) in [("Discord", "discord.exe", "discord"), ("Slack", "slack.exe", "Slack"), ("VS Code", "code.exe", "Code")] {
        add(tf!("Caché de {app}", "{app} cache", app = name), copies, true, Some(exe), false, caches(&roaming.join(folder)));
    }
    add(
        t!("Caché gráfica", "Graphics cache").into(),
        t!("Se rehace sola, pero los juegos pueden ir a tirones la primera vez", "It's rebuilt on its own, but games may stutter the first time"),
        false,
        None,
        false,
        ["D3DSCache", r"NVIDIA\DXCache", r"NVIDIA\GLCache", r"AMD\DxCache", r"AMD\GLCache"].map(|f| local.join(f)).into(),
    );
    add(
        t!("Descargas de programación", "Developer downloads").into(),
        t!("Paquetes de npm, pip, Yarn y NuGet: se vuelven a descargar cuando hagan falta", "npm, pip, Yarn and NuGet packages: downloaded again when needed"),
        false,
        None,
        false,
        [r"npm-cache\_cacache", r"pip\Cache", r"Yarn\Cache", r"NuGet\v3-cache"].map(|f| local.join(f)).into(),
    );
    out.push(Task { name: t!("Papelera", "Recycle Bin").into(), why: t!("Lo que ya eliminaste, de todos los discos", "What you already deleted, from every drive"), on: false, what: What::Bin, owner: None });
    out
}

fn below(folder: &Path) -> Vec<PathBuf> {
    fs::read_dir(folder).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect()
}

fn caches(folder: &Path) -> Vec<PathBuf> {
    ["Cache", "Code Cache", "GPUCache", "DawnGraphiteCache", "DawnWebGPUCache"].map(|f| folder.join(f)).into()
}

/// Las de cada perfil de un navegador hecho con Chromium.
fn browser(folder: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = below(folder).iter().filter(|p| p.join("Preferences").is_file()).flat_map(|p| caches(p)).collect();
    out.extend(["ShaderCache", "GrShaderCache", "GraphiteDawnCache"].map(|f| folder.join(f)));
    out
}

impl Task {
    /// El programa que hay que cerrar antes.
    pub fn busy(&self, running: &HashSet<String>) -> bool {
        self.owner.is_some_and(|exe| running.contains(exe))
    }

    pub fn measure(&self, stop: &AtomicBool) -> Sum {
        match &self.what {
            What::Bin => {
                let (files, bytes) = trash::contents(None);
                Sum { files, bytes }
            }
            What::Folders { roots, old } => sweep(roots, *old, false, stop),
        }
    }

    /// Borra, y dice cuánto se ha liberado de verdad.
    pub fn clean(&self, window: isize, stop: &AtomicBool) -> Sum {
        // Pudo abrirse mientras se miraba la lista.
        if self.busy(&running()) {
            return Sum::default();
        }
        match &self.what {
            What::Bin => {
                let before = self.measure(stop);
                trash::empty(window, None);
                let after = self.measure(stop);
                Sum { files: before.files.saturating_sub(after.files), bytes: before.bytes.saturating_sub(after.bytes) }
            }
            What::Folders { roots, old } => sweep(roots, *old, true, stop),
        }
    }
}

/// Lo que ocupa una carpeta.
pub fn weigh(folder: &Path, stop: &AtomicBool) -> u64 {
    inside(folder, None, false, stop).bytes
}

fn sweep(roots: &[PathBuf], old: bool, delete: bool, stop: &AtomicBool) -> Sum {
    let limit = old.then(|| SystemTime::now() - FRESH);
    // Las carpetas de la lista se quedan, vacías.
    roots.par_iter().map(|root| inside(root, limit, delete, stop)).reduce(Sum::default, |a, b| a + b)
}

fn inside(folder: &Path, limit: Option<SystemTime>, delete: bool, stop: &AtomicBool) -> Sum {
    let entries: Vec<DirEntry> = fs::read_dir(crate::copy::long(&folder.to_string_lossy())).into_iter().flatten().flatten().collect();
    entries.par_iter().map(|entry| one(entry, limit, delete, stop)).reduce(Sum::default, |a, b| a + b)
}

fn one(entry: &DirEntry, limit: Option<SystemTime>, delete: bool, stop: &AtomicBool) -> Sum {
    let Ok(meta) = entry.metadata() else { return Sum::default() };
    if stop.load(Relaxed) || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Sum::default();
    }
    // Lo recién extraído puede traer una fecha antigua: cuenta también cuándo llegó.
    let fresh = limit.is_some_and(|limit| [meta.modified(), meta.created()].iter().any(|t| t.as_ref().is_ok_and(|t| *t > limit)));
    let path = entry.path();
    if meta.is_dir() {
        let sum = inside(&path, limit, delete, stop);
        if delete && !fresh {
            // Solo si se ha quedado vacía.
            let _ = fs::remove_dir(&path);
        }
        return sum;
    }
    if fresh {
        return Sum::default();
    }
    if delete {
        if meta.file_attributes() & FILE_ATTRIBUTE_READONLY != 0 {
            let mut free = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            free.set_readonly(false);
            let _ = fs::set_permissions(&path, free);
        }
        if fs::remove_file(&path).is_err() {
            return Sum::default();
        }
    }
    Sum { files: 1, bytes: meta.len() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::File, os::windows::fs::OpenOptionsExt};

    fn age(path: &Path, created: bool) {
        use std::os::windows::fs::FileTimesExt;
        let old = SystemTime::now() - FRESH * 3;
        let times = fs::FileTimes::new().set_modified(old);
        let file = File::options().access_mode(0x100).custom_flags(0x0200_0000).open(path).unwrap();
        file.set_times(if created { times.set_created(old) } else { times }).unwrap();
    }

    #[test]
    fn only_old_things_and_never_links() {
        let root = std::env::temp_dir().join(format!("rastro-limpiar-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (temp, outside) = (root.join("temp"), root.join("fuera"));
        fs::create_dir_all(temp.join("vieja")).unwrap();
        fs::create_dir_all(temp.join("mezcla")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("mio.txt"), "no se toca").unwrap();
        for (name, old, created) in [(r"vieja\a.tmp", true, true), (r"mezcla\b.tmp", true, true), (r"mezcla\nuevo.tmp", false, false), ("recien-extraido.dll", true, false), ("abierto.tmp", true, true), ("lectura.tmp", true, true)] {
            fs::write(temp.join(name), [0; 100]).unwrap();
            if old {
                age(&temp.join(name), created);
            }
        }
        let mut locked = fs::metadata(temp.join("lectura.tmp")).unwrap().permissions();
        locked.set_readonly(true);
        fs::set_permissions(temp.join("lectura.tmp"), locked).unwrap();
        let link = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(temp.join("enlace")).arg(&outside).output().unwrap();
        assert!(link.status.success());
        age(&outside.join("mio.txt"), true);
        for folder in ["vieja", "mezcla"] {
            age(&temp.join(folder), true);
        }
        let stop = AtomicBool::new(false);
        let roots = [temp.clone()];
        assert_eq!(sweep(&roots, true, false, &stop), Sum { files: 4, bytes: 400 });
        let open = File::options().read(true).share_mode(1).open(temp.join("abierto.tmp")).unwrap();
        assert_eq!(sweep(&roots, true, true, &stop), Sum { files: 3, bytes: 300 });
        drop(open);
        let there = |name: &str| temp.join(name).symlink_metadata().is_ok();
        assert_eq!(["vieja", r"mezcla\b.tmp", "lectura.tmp"].map(there), [false; 3]);
        assert_eq!([r"mezcla\nuevo.tmp", "recien-extraido.dll", "abierto.tmp", "enlace"].map(there), [true; 4]);
        assert!(outside.join("mio.txt").exists());
        fs::remove_dir(temp.join("enlace")).unwrap();
        fs::remove_dir_all(&root).unwrap();
    }

    /// Nada de la lista puede ser una carpeta de la persona ni estar fuera de los datos de programas.
    #[test]
    fn the_list_stays_inside_program_data() {
        let homes = [&FOLDERID_LocalAppData, &FOLDERID_RoamingAppData].map(|f| PathBuf::from(known_folder(f).unwrap()));
        for task in tasks() {
            let What::Folders { roots, .. } = &task.what else { continue };
            for root in roots {
                assert!(homes.iter().any(|h| root.starts_with(h) && root != h), "{root:?}");
            }
        }
    }
}
