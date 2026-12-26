//! Lo que hay en una carpeta, o en varias cosas elegidas: cuánto mide, cuánto ocupa y qué pesa más.

use std::{
    cmp::Reverse,
    fs::{self, Metadata},
    os::windows::fs::MetadataExt,
    path::Path,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

use rayon::prelude::*;

use super::{Grain, Kind, Part};
use crate::{
    app::App,
    copy::{disk_of, long},
    measure::{self, Known},
};

/// Más líneas no se leen: el resto va junto.
const SHOWN: usize = 200;

struct Item {
    kind: Kind,
    path: String,
    size: AtomicU64,
    /// Lo que medía la vez anterior.
    had: u64,
    done: AtomicBool,
}

impl Item {
    /// Hasta tener el nuevo entero, sigue a la vista el de antes.
    fn size(&self) -> u64 {
        let size = self.size.load(Relaxed);
        if self.done.load(Relaxed) { size } else { size.max(self.had) }
    }
}

/// Una medición en marcha. La ventana mira cómo va; nadie la avisa.
pub struct Load {
    pub paths: Vec<String>,
    /// Los datos de la carpeta. Nada si son varias cosas.
    pub about: OnceLock<Metadata>,
    pub files: AtomicUsize,
    pub folders: AtomicUsize,
    /// Carpetas que Windows no deja ver.
    pub closed: AtomicUsize,
    /// Lo que ocupa en el disco.
    pub taken: AtomicU64,
    /// Lo que está solo en la nube: no ocupa.
    pub cloud: AtomicU64,
    pub done: OnceLock<Duration>,
    pub stop: AtomicBool,
    size: AtomicU64,
    had: OnceLock<u64>,
    /// Lo que se enseña, y lo que suman los archivos que no caben.
    items: OnceLock<(Vec<Item>, u64)>,
    grain: OnceLock<Grain>,
}

impl Load {
    pub fn start(app: &'static App, paths: &[String]) -> Arc<Load> {
        let load = Arc::new(Load::new(paths));
        let work = load.clone();
        thread::spawn(move || {
            work.run(app.known());
            if work.done.get().is_some()
                && let Some(file) = measure::memory()
            {
                measure::write_down(app.known(), &file);
            }
        });
        load
    }

    fn new(paths: &[String]) -> Load {
        Load {
            paths: paths.to_vec(),
            about: OnceLock::new(),
            files: AtomicUsize::new(0),
            folders: AtomicUsize::new(0),
            closed: AtomicUsize::new(0),
            taken: AtomicU64::new(0),
            cloud: AtomicU64::new(0),
            done: OnceLock::new(),
            stop: AtomicBool::new(false),
            size: AtomicU64::new(0),
            had: OnceLock::new(),
            items: OnceLock::new(),
            grain: OnceLock::new(),
        }
    }

    /// Lo que mide todo, o lo que medía si aún no se ha terminado.
    pub fn size(&self) -> u64 {
        let size = self.size.load(Relaxed);
        if self.done.get().is_some() { size } else { size.max(self.had.get().copied().unwrap_or(0)) }
    }

    /// Si lo que se enseña es de la vez anterior.
    pub fn from_before(&self) -> bool {
        self.done.get().is_none() && self.had.get().is_some_and(|had| *had > 0)
    }

    fn run(&self, known: &Known) {
        let start = Instant::now();
        let Some(first) = self.paths.first().map(|p| long(p)) else { return };
        let _ = self.grain.set(Grain::of(&first));
        let mut inside: Vec<(String, Metadata)> = Vec::new();
        if let [one] = self.paths.as_slice() {
            if let Ok(meta) = fs::metadata(&first) {
                let _ = self.about.set(meta);
            }
            let _ = self.had.set(measure::had(known, one).unwrap_or(0));
            let base = format!("{}\\", one.trim_end_matches('\\'));
            match fs::read_dir(&first) {
                Ok(items) => inside.extend(items.flatten().filter_map(|i| Some((format!("{base}{}", i.file_name().to_string_lossy()), i.metadata().ok()?)))),
                Err(_) => drop(self.closed.fetch_add(1, Relaxed)),
            }
        } else {
            inside.extend(self.paths.iter().filter_map(|p| Some((p.clone(), fs::symlink_metadata(long(p)).ok()?))));
        }
        let (mut dirs, mut loose) = (Vec::new(), Vec::new());
        for (path, meta) in inside {
            if meta.is_dir() {
                self.folders.fetch_add(1, Relaxed);
                let had = measure::had(known, &path).unwrap_or(0);
                dirs.push(Item { kind: Kind::Folder, path, size: AtomicU64::new(0), had, done: AtomicBool::new(false) });
            } else {
                let size = self.file(&long(&path), &meta);
                loose.push(Item { kind: Kind::File, path, size: AtomicU64::new(size), had: 0, done: AtomicBool::new(true) });
            }
        }
        let own: u64 = loose.iter().map(Item::size).sum();
        loose.sort_by_key(|i| Reverse(i.size()));
        let rest = loose.drain(loose.len().min(SHOWN)..).map(|i| i.size()).sum();
        dirs.extend(loose);
        let (items, _) = self.items.get_or_init(|| (dirs, rest));

        let hands = if disk_of(&first).solid { thread::available_parallelism().map_or(8, |n| n.get().clamp(4, 16)) } else { 3 };
        let pool = rayon::ThreadPoolBuilder::new().num_threads(hands).build().unwrap();
        let total: u64 = own
            + pool.install(|| {
                let weigh = |item: &Item| {
                    let total = self.walk(known, &long(&item.path), &item.size);
                    item.done.store(!self.stop.load(Relaxed), Relaxed);
                    total
                };
                items.par_iter().filter(|i| i.kind == Kind::Folder).map(weigh).sum::<u64>()
            });
        if self.stop.load(Relaxed) {
            return;
        }
        if self.paths.len() == 1 {
            measure::keep(known, &first, total);
        }
        let _ = self.done.set(start.elapsed());
    }

    /// Cuenta un archivo. Devuelve lo que mide, si está en el disco.
    fn file(&self, path: &Path, meta: &Metadata) -> u64 {
        self.files.fetch_add(1, Relaxed);
        if meta.is_symlink() {
            return 0;
        }
        if measure::elsewhere(meta.file_attributes()) {
            self.cloud.fetch_add(meta.file_size(), Relaxed);
            return 0;
        }
        self.taken.fetch_add(super::room(path, meta.file_attributes(), meta.file_size(), *self.grain.get().unwrap_or(&Grain::USUAL)), Relaxed);
        self.size.fetch_add(meta.file_size(), Relaxed);
        meta.file_size()
    }

    /// Los enlaces a otras carpetas cuentan como una, pero no se entra: llevan a otro sitio.
    fn walk(&self, known: &Known, folder: &Path, running: &AtomicU64) -> u64 {
        if self.stop.load(Relaxed) {
            return 0;
        }
        let Ok(items) = fs::read_dir(folder) else {
            self.closed.fetch_add(1, Relaxed);
            return 0;
        };
        let (mut here, mut inside) = (0, Vec::new());
        for item in items.flatten() {
            let Ok(meta) = item.metadata() else { continue };
            // Un enlace a una carpeta no dice ser carpeta.
            if meta.is_dir() {
                inside.push(item.path());
            } else if meta.file_attributes() & super::FILE_ATTRIBUTE_DIRECTORY != 0 {
                self.folders.fetch_add(1, Relaxed);
            } else {
                here += self.file(&item.path(), &meta);
            }
        }
        self.folders.fetch_add(inside.len(), Relaxed);
        running.fetch_add(here, Relaxed);
        let total = here + inside.par_iter().map(|f| self.walk(known, f, running)).sum::<u64>();
        if !self.stop.load(Relaxed) {
            measure::keep(known, folder, total);
        }
        total
    }

    /// Lo que hay dentro, de mayor a menor.
    pub fn parts(&self) -> Vec<Part> {
        let Some((items, rest)) = self.items.get() else { return vec![] };
        let mut out: Vec<Part> = items.iter().map(|i| Part { kind: i.kind, path: i.path.clone(), size: i.size() }).filter(|p| p.size > 0).collect();
        out.sort_by_key(|p| Reverse(p.size));
        let more: u64 = rest + out.drain(out.len().min(SHOWN)..).map(|p| p.size).sum::<u64>();
        if more > 0 {
            out.push(Part { kind: Kind::Other, path: String::new(), size: more });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_or_several_things_add_up() {
        let root = std::env::temp_dir().join(format!("rastro-carga-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let put = |name: &str, size: usize| {
            fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
            fs::write(root.join(name), vec![1; size]).unwrap();
        };
        put(r"a\uno.bin", 2 << 20);
        put(r"a\hondo\dos.bin", 5000);
        put(r"b\tres.bin", 4096);
        put("suelto.txt", 9000);
        fs::create_dir(root.join("vacía")).unwrap();
        let link = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(root.join(r"b\enlace")).arg(root.join("a")).output().unwrap();
        assert!(link.status.success());
        let at = |name: &str| root.join(name).to_string_lossy().into_owned();
        let known = Known::default();

        let whole = Load::new(&[root.to_string_lossy().into_owned()]);
        whole.run(&known);
        let count = |l: &Load| (l.files.load(Relaxed), l.folders.load(Relaxed), l.size());
        // El enlace cuenta como carpeta, pero lo de dentro no se cuenta dos veces.
        assert_eq!(count(&whole), (4, 5, (2 << 20) + 5000 + 4096 + 9000));
        assert_eq!(whole.taken.load(Relaxed), (2 << 20) + 8192 + 4096 + 12288);
        assert!(whole.about.get().is_some() && !whole.from_before());
        let seen: Vec<(Kind, String, u64)> = whole.parts().into_iter().map(|p| (p.kind, p.path, p.size)).collect();
        assert_eq!(seen, [(Kind::Folder, at("a"), (2 << 20) + 5000), (Kind::File, at("suelto.txt"), 9000), (Kind::Folder, at("b"), 4096)]);

        let some = Load::new(&[at("a"), at("suelto.txt")]);
        some.run(&known);
        assert_eq!(count(&some), (3, 2, (2 << 20) + 5000 + 9000));
        assert!(some.about.get().is_none());

        // La próxima vez, lo de antes sale mientras se mide.
        assert_eq!(measure::had(&known, &at("a")), Some((2 << 20) + 5000));
        let again = Load::new(&[at("a")]);
        let _ = again.had.set(measure::had(&known, &at("a")).unwrap());
        assert!(again.from_before() && again.size() == (2 << 20) + 5000);
        fs::remove_dir(root.join(r"b\enlace")).unwrap();
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn many_files_go_together() {
        let load = Load::new(&["x".into()]);
        let items = (0..SHOWN as u64 + 5).map(|i| Item { kind: Kind::Folder, path: i.to_string(), size: AtomicU64::new(1000 + i), had: 0, done: AtomicBool::new(true) }).collect();
        let _ = load.items.set((items, 7));
        let parts = load.parts();
        assert_eq!((parts.len(), parts[0].size, parts[SHOWN].size), (SHOWN + 1, 1000 + SHOWN as u64 + 4, 7 + 5000 + 10));
    }

    /// `RASTRO_BENCH=C:\\Windows cargo test --release one_folder -- --ignored --nocapture`
    #[test]
    #[ignore = "medición manual"]
    fn one_folder() {
        let load = Load::new(&[std::env::var("RASTRO_BENCH").unwrap()]);
        load.run(&Known::default());
        println!("{:?}: {} archivos, {} carpetas, {} bytes, {} en disco, {} cerradas", load.done.get().unwrap(), load.files.load(Relaxed), load.folders.load(Relaxed), load.size(), load.taken.load(Relaxed), load.closed.load(Relaxed));
    }
}
