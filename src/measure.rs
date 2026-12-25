//! Qué ocupa espacio y qué está repetido. Solo lee: borrar es cosa de la persona.

use std::{
    cmp::Reverse,
    collections::HashMap,
    fs,
    io::Read,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    ptr::null_mut,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use rayon::prelude::*;
use windows_sys::Win32::{Security::Cryptography::*, Storage::FileSystem::*, System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN}, UI::Shell::*};

use crate::{
    copy::{disk_of, jobs_folder, long, place, plain},
    folder::Row,
    style::{short_size, thousands},
    window::known_folder,
};

/// Los más pequeños no merecen el rato.
const SMALLEST: u64 = 10 << 10;
const FIRST_PIECE: usize = 64 << 10;
/// Solo se recuerdan las carpetas que cuesta medir.
const WORTH_KEEPING: u64 = 1 << 20;

/// Lo que miden las carpetas ya recorridas: entrar en ellas es inmediato.
pub type Known = Mutex<HashMap<String, Weighed>>;

#[derive(Clone, Copy)]
pub struct Weighed {
    pub size: u64,
    /// Nada: es de otro día. Se enseña, pero se vuelve a medir.
    at: Option<Instant>,
}

impl Weighed {
    fn now(size: u64) -> Weighed {
        Weighed { size, at: Some(Instant::now()) }
    }

    fn fresh(&self) -> bool {
        self.at.is_some_and(|at| at.elapsed() < STILL_GOOD)
    }
}

/// Lo medido vale un rato: lo que cambie dentro de una carpeta no avisa.
const STILL_GOOD: Duration = Duration::from_secs(300);
/// En un disco mecánico no se empieza hasta que la persona se queda en la carpeta.
const SETTLED: Duration = Duration::from_millis(1500);
/// Las que se recuerdan de un día para otro, empezando por las más grandes.
const REMEMBERED: usize = 20_000;

/// Junto a las copias, para que se vaya con ellas al desinstalar.
pub fn memory() -> Option<PathBuf> {
    Some(jobs_folder()?.parent()?.join("Tamaños.txt"))
}

pub fn remember(known: &Known, from: &Path) {
    let text = fs::read_to_string(from).unwrap_or_default();
    let mut known = known.lock().unwrap();
    for (size, path) in text.lines().filter_map(|l| l.split_once('\t')) {
        if let Ok(size) = size.parse() {
            known.entry(path.to_owned()).or_insert(Weighed { size, at: None });
        }
    }
}

pub fn write_down(known: &Known, to: &Path) {
    let mut all: Vec<(String, u64)> = known.lock().unwrap().iter().map(|(path, w)| (path.clone(), w.size)).collect();
    all.sort_unstable_by_key(|(_, size)| Reverse(*size));
    all.truncate(REMEMBERED);
    let text: String = all.iter().map(|(path, size)| format!("{size}\t{path}\n")).collect();
    // Con otro nombre primero: otra ventana puede estar leyéndolo.
    let part = to.with_extension(format!("{}", std::process::id()));
    let _ = to.parent().map(fs::create_dir_all);
    if fs::write(&part, text).and_then(|()| fs::rename(&part, to)).is_err() {
        let _ = fs::remove_file(&part);
    }
}

fn hands(folder: &Path) -> rayon::ThreadPool {
    let count = if disk_of(folder).solid { 8 } else { 3 };
    // Aparte de los que ordenan la lista: así la ventana no espera al disco.
    rayon::ThreadPoolBuilder::new().num_threads(count).build().unwrap()
}

/// Está en la nube y no en el disco: ni ocupa ni hay que descargarlo.
pub fn elsewhere(attributes: u32) -> bool {
    attributes & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN) != 0
}

/// Apunta lo que mide una carpeta, si merece la pena.
pub fn keep(known: &Known, folder: &Path, size: u64) {
    if size >= WORTH_KEEPING {
        known.lock().unwrap().insert(plain(folder).to_lowercase(), Weighed::now(size));
    }
}

struct Scale<'a> {
    stop: &'a AtomicBool,
    known: &'a Known,
    files: AtomicUsize,
    closed: AtomicUsize,
}

impl Scale<'_> {
    /// Suma una carpeta entera y va contándolo en `running`.
    fn weigh(&self, folder: &Path, running: &AtomicU64) -> u64 {
        if self.stop.load(Relaxed) {
            return 0;
        }
        let Ok(items) = fs::read_dir(folder) else {
            self.closed.fetch_add(1, Relaxed);
            return 0;
        };
        let (mut here, mut count, mut inside) = (0, 0, Vec::new());
        for item in items.flatten() {
            let Ok(meta) = item.metadata() else { continue };
            if meta.is_dir() {
                inside.push(item.path());
            } else if !meta.is_symlink() {
                count += 1;
                here += if elsewhere(meta.file_attributes()) { 0 } else { meta.file_size() };
            }
        }
        self.files.fetch_add(count, Relaxed);
        running.fetch_add(here, Relaxed);
        let total = here + inside.par_iter().map(|f| self.weigh(f, running)).sum::<u64>();
        if !self.stop.load(Relaxed) {
            keep(self.known, folder, total);
        }
        total
    }
}

/// Rellena el tamaño de cada carpeta y su parte del total. `tell` recibe las filas según avanza y una nota.
pub fn sizes(rows: &mut [Row], again: bool, known: &Known, stop: &AtomicBool, mut tell: impl FnMut(&[Row], String)) {
    if again {
        for row in rows.iter() {
            let base = format!("{}\\", row.path().to_lowercase());
            known.lock().unwrap().retain(|path, _| !path.starts_with(&base) && *path != base[..base.len() - 1]);
        }
    }
    let running: Vec<AtomicU64> = rows.iter().map(|r| AtomicU64::new(r.size.unwrap_or(0))).collect();
    let mut left = Vec::new();
    for (i, row) in rows.iter().enumerate().filter(|(_, r)| r.dir) {
        match known.lock().unwrap().get(&row.path().to_lowercase()) {
            Some(Weighed { size, at: Some(_) }) => running[i].store(*size, Relaxed),
            _ => left.push((i, long(&row.path()))),
        }
    }
    let share = |rows: &mut [Row]| {
        let total: u64 = running.iter().map(|r| r.load(Relaxed)).sum();
        for (row, size) in rows.iter_mut().zip(&running) {
            let size = size.load(Relaxed);
            row.size = Some(size);
            // En milésimas.
            row.free = Some((size as u128 * 1000 / total.max(1) as u128) as u64);
        }
        total
    };
    let scale = Scale { stop, known, files: AtomicUsize::new(0), closed: AtomicUsize::new(0) };
    if let Some((_, first)) = left.first() {
        let pool = hands(first);
        let (done_tx, done_rx) = mpsc::channel::<()>();
        thread::scope(|scope| {
            scope.spawn(|| {
                pool.install(|| {
                    // Los enlaces a otras carpetas no se siguen: se contaría dos veces.
                    left.par_iter().filter(|(_, path)| !fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink())).for_each(|(i, path)| {
                        scale.weigh(path, &running[*i]);
                    });
                });
                drop(done_tx);
            });
            while matches!(done_rx.recv_timeout(Duration::from_millis(400)), Err(mpsc::RecvTimeoutError::Timeout)) {
                if !stop.load(Relaxed) {
                    let total = share(rows);
                    tell(rows, tf!("Midiendo… {size} en {files} archivos", "Measuring… {size} in {files} files", size = short_size(total), files = thousands(scale.files.load(Relaxed))));
                }
            }
        });
    }
    if stop.load(Relaxed) {
        return;
    }
    let total = share(rows);
    let closed = match scale.closed.load(Relaxed) {
        0 => String::new(),
        1 => t!(". Una carpeta no se pudo medir: Windows no da permiso", ". One folder couldn't be measured: Windows denies access").into(),
        n => tf!(". {n} carpetas no se pudieron medir: Windows no da permiso", ". {n} folders couldn't be measured: Windows denies access", n = thousands(n)),
    };
    tell(rows, tf!("Ocupa {size} en total{closed}", "{size} in total{closed}", size = short_size(total), closed = closed));
}

/// Mide en segundo plano el tamaño de las carpetas de una vista normal, sin bloquear la navegación.
pub fn folder_sizes(dirs: &mut [Row], known: &Known, memory: Option<&Path>, stop: &AtomicBool, mut tell: impl FnMut(&[Row])) {
    let mut pending = Vec::new();
    let mut ready = Vec::new();
    for (i, row) in dirs.iter_mut().enumerate() {
        let had = known.lock().unwrap().get(&row.path().to_lowercase()).copied();
        if let Some(had) = had {
            row.size = Some(had.size);
            ready.push(row.clone());
        }
        if !had.is_some_and(|w| w.fresh()) {
            pending.push((i, long(&row.path())));
        }
    }
    if !ready.is_empty() && !stop.load(Relaxed) {
        tell(&ready);
    }
    let Some((_, first)) = pending.first() else { return };
    let solid = disk_of(first).solid;
    if !solid {
        let start = Instant::now();
        while start.elapsed() < SETTLED {
            if stop.load(Relaxed) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
    let mut hands = rayon::ThreadPoolBuilder::new().num_threads(if solid { 4 } else { 1 });
    if !solid {
        // Windows atiende antes a cualquier otro que use el disco: abrir carpetas, ver fotos o una copia.
        hands = hands.start_handler(|_| {
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
        });
    }
    let pool = hands.build().unwrap();
    let running: Vec<AtomicU64> = dirs.iter().map(|_| AtomicU64::new(0)).collect();
    let done: Vec<AtomicBool> = dirs.iter().map(|_| AtomicBool::new(false)).collect();
    // El de antes sigue a la vista hasta tener el nuevo entero.
    let had: Vec<bool> = dirs.iter().map(|r| r.size.is_some()).collect();
    let scale = Scale { stop, known, files: AtomicUsize::new(0), closed: AtomicUsize::new(0) };
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let mut sent: Vec<Option<u64>> = dirs.iter().map(|r| r.size).collect();
    let mut flush = |dirs: &mut [Row]| {
        let mut changed = Vec::new();
        for (i, row) in dirs.iter_mut().enumerate() {
            let val = running[i].load(Relaxed);
            if (done[i].load(Relaxed) || val > 0 && !had[i]) && sent[i] != Some(val) {
                row.size = Some(val);
                sent[i] = Some(val);
                changed.push(row.clone());
            }
        }
        if !changed.is_empty() && !stop.load(Relaxed) {
            tell(&changed);
        }
    };
    thread::scope(|scope| {
        scope.spawn(|| {
            pool.install(|| {
                pending.par_iter().filter(|(_, path)| !fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink())).for_each(|(i, path)| {
                    let total = scale.weigh(path, &running[*i]);
                    if !stop.load(Relaxed) {
                        known.lock().unwrap().insert(plain(path).to_lowercase(), Weighed::now(total));
                        done[*i].store(true, Relaxed);
                    }
                });
            });
            drop(done_tx);
        });
        while matches!(done_rx.recv_timeout(Duration::from_millis(250)), Err(mpsc::RecvTimeoutError::Timeout)) {
            if stop.load(Relaxed) {
                return;
            }
            flush(dirs);
        }
    });
    if !stop.load(Relaxed) {
        flush(dirs);
        if let Some(memory) = memory {
            write_down(known, memory);
        }
    }
}

struct Candidate {
    path: PathBuf,
    size: u64,
    modified: u64,
}

/// Carpetas donde lo repetido hace falta: programas y el propio Windows.
fn untouchable() -> Vec<String> {
    [&FOLDERID_Windows, &FOLDERID_ProgramFilesX64, &FOLDERID_ProgramFilesX86, &FOLDERID_ProgramData]
        .into_iter()
        .filter_map(known_folder)
        .map(|f| long(&f).to_string_lossy().to_lowercase())
        .collect()
}

fn gather(folder: &Path, hidden: bool, avoid: &[String], stop: &AtomicBool, seen: &AtomicUsize, out: &Mutex<Vec<Candidate>>) {
    if stop.load(Relaxed) || avoid.contains(&folder.to_string_lossy().to_lowercase()) {
        return;
    }
    let (mut found, mut inside) = (Vec::new(), Vec::new());
    for item in fs::read_dir(folder).into_iter().flatten().flatten() {
        let Ok(meta) = item.metadata() else { continue };
        let attributes = meta.file_attributes();
        if meta.is_symlink() || elsewhere(attributes) || attributes & FILE_ATTRIBUTE_SYSTEM != 0 || (!hidden && attributes & FILE_ATTRIBUTE_HIDDEN != 0) {
            continue;
        }
        if meta.is_dir() {
            inside.push(item.path());
        } else if meta.file_size() >= SMALLEST {
            found.push(Candidate { path: item.path(), size: meta.file_size(), modified: meta.last_write_time() });
        }
    }
    seen.fetch_add(found.len(), Relaxed);
    out.lock().unwrap().append(&mut found);
    inside.par_iter().for_each(|f| gather(f, hidden, avoid, stop, seen, out));
}

/// La huella de un archivo, o solo la de su principio.
fn print_of(path: &Path, whole: bool, stop: &AtomicBool, read: &AtomicU64) -> Option<[u8; 32]> {
    struct Hash(BCRYPT_HASH_HANDLE);
    impl Drop for Hash {
        fn drop(&mut self) {
            unsafe { BCryptDestroyHash(self.0) };
        }
    }
    let mut file = fs::OpenOptions::new().read(true).share_mode(7).custom_flags(FILE_FLAG_SEQUENTIAL_SCAN).open(path).ok()?;
    let mut hash = Hash(null_mut());
    if unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut hash.0, null_mut(), 0, null_mut(), 0, 0) } != 0 {
        return None;
    }
    let mut piece = vec![0u8; if whole { 1 << 20 } else { FIRST_PIECE }];
    loop {
        let got = file.read(&mut piece).ok()?;
        read.fetch_add(got as u64, Relaxed);
        if stop.load(Relaxed) || unsafe { BCryptHashData(hash.0, piece.as_ptr(), got as u32, 0) } != 0 {
            return None;
        }
        if got == 0 || !whole {
            break;
        }
    }
    let mut out = [0u8; 32];
    (unsafe { BCryptFinishHash(hash.0, out.as_mut_ptr(), 32, 0) } == 0).then_some(out)
}

/// Separa cada grupo por lo que diga `key` y se queda con los que siguen acompañados.
fn split<K: std::hash::Hash + Eq + Send>(groups: Vec<Vec<Candidate>>, key: impl Fn(&Candidate) -> Option<K> + Sync) -> Vec<Vec<Candidate>> {
    split_known(groups, |_, _, c| key(c))
}

/// Lo mismo leyendo los archivos en el orden en que están en el disco: el cabezal no va y viene.
fn split_in_order<K: std::hash::Hash + Eq + Send + Copy + Sync>(groups: Vec<Vec<Candidate>>, key: impl Fn(&Candidate) -> Option<K>) -> Vec<Vec<Candidate>> {
    let mut order: Vec<(usize, usize)> = groups.iter().enumerate().flat_map(|(g, all)| (0..all.len()).map(move |i| (g, i))).collect();
    order.sort_by_cached_key(|(g, i)| place(&groups[*g][*i].path));
    let mut keys: Vec<Vec<Option<K>>> = groups.iter().map(|g| vec![None; g.len()]).collect();
    order.into_iter().for_each(|(g, i)| keys[g][i] = key(&groups[g][i]));
    split_known(groups, |g, i, _| keys[g][i])
}

fn split_known<K: std::hash::Hash + Eq + Send>(groups: Vec<Vec<Candidate>>, key: impl Fn(usize, usize, &Candidate) -> Option<K> + Sync) -> Vec<Vec<Candidate>> {
    groups
        .into_par_iter()
        .enumerate()
        .flat_map_iter(|(g, group)| {
            let keys: Vec<_> = group.par_iter().enumerate().map(|(i, c)| key(g, i, c)).collect();
            let mut parts: HashMap<K, Vec<Candidate>> = HashMap::new();
            for (key, one) in keys.into_iter().zip(group) {
                if let Some(key) = key {
                    parts.entry(key).or_default().push(one);
                }
            }
            parts.into_values().filter(|p| p.len() > 1)
        })
        .collect()
}

/// Archivos idénticos byte a byte, en grupos: primero los que más espacio gastan.
pub fn twins(folder: &str, hidden: bool, stop: &AtomicBool, mut tell: impl FnMut(Vec<Row>, String)) {
    let root = long(folder);
    let pool = hands(&root);
    let (seen, read, goal) = (AtomicUsize::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let groups = thread::scope(|scope| {
        let work = scope.spawn(|| {
            let out = pool.install(|| {
                let found = Mutex::new(Vec::new());
                let mut avoid = untouchable();
                // Si se pide dentro de una de ellas, es que se quiere.
                let inside = format!("{}\\", root.to_string_lossy().trim_end_matches('\\').to_lowercase());
                avoid.retain(|a| !inside.starts_with(&format!("{a}\\")));
                gather(&root, hidden, &avoid, stop, &seen, &found);
                let groups = split(vec![found.into_inner().unwrap()], |c| Some(c.size));
                let solid = disk_of(&root).solid;
                let first = |c: &Candidate| print_of(&c.path, false, stop, &AtomicU64::new(0));
                let groups = if solid { split(groups, first) } else { split_in_order(groups, first) };
                goal.store(groups.iter().flatten().map(|c| c.size).sum::<u64>().max(1), Relaxed);
                // Si cabe entero en el primer trozo, ya se ha visto todo.
                let (small, big): (Vec<_>, Vec<_>) = groups.into_iter().partition(|g| g[0].size <= FIRST_PIECE as u64);
                let whole = |c: &Candidate| print_of(&c.path, true, stop, &read);
                let mut groups = if solid { split(big, whole) } else { split_in_order(big, whole) };
                groups.extend(small);
                // Dos nombres del mismo archivo no gastan el doble.
                groups.iter_mut().for_each(|g| {
                    let mut ids = std::collections::HashSet::new();
                    g.retain(|c| crate::copy::file_id(&c.path).is_none_or(|id| ids.insert(id)));
                });
                groups.retain(|g| g.len() > 1);
                groups
            });
            drop(done_tx);
            out
        });
        while matches!(done_rx.recv_timeout(Duration::from_millis(300)), Err(mpsc::RecvTimeoutError::Timeout)) {
            if !stop.load(Relaxed) {
                tell(vec![], match (read.load(Relaxed) * 100).checked_div(goal.load(Relaxed)) {
                    None => tf!("Buscando duplicados… {files} archivos", "Looking for duplicates… {files} files", files = thousands(seen.load(Relaxed))),
                    Some(part) => tf!("Comparando el contenido… {percent} %", "Comparing contents… {percent}%", percent = part.min(99)),
                });
            }
        }
        work.join().unwrap()
    });
    if stop.load(Relaxed) {
        return;
    }
    let mut groups = groups;
    let spare = |g: &Vec<Candidate>| g[0].size * (g.len() as u64 - 1);
    groups.sort_by_key(|g| Reverse(spare(g)));
    let total: u64 = groups.iter().map(spare).sum();
    let count = groups.len();
    let mut rows = Vec::new();
    for (number, mut group) in groups.into_iter().enumerate() {
        // El más antiguo delante: es el que se suele querer dejar.
        group.sort_by(|a, b| (a.modified, &a.path).cmp(&(b.modified, &b.path)));
        for one in group {
            let path = plain(&one.path);
            let cut = path.rfind('\\').map_or(0, |at| at + 1);
            rows.push(Row {
                name: path[cut..].to_owned(),
                folder: path[..cut].to_owned(),
                size: Some(one.size),
                modified: Some(one.modified),
                free: Some(number as u64 + 1),
                seq: rows.len() as u32,
                ..Default::default()
            });
        }
    }
    let note = match count {
        0 => String::new(),
        1 => tf!("Un grupo repetido: se pueden liberar {size}. Clic derecho › «Elegir las copias» deja uno", "One group of duplicates: {size} can be freed. Right-click › “Select the copies” keeps one", size = short_size(total)),
        n => tf!("{n} grupos repetidos: se pueden liberar {size}. Clic derecho › «Elegir las copias» deja uno de cada", "{n} groups of duplicates: {size} can be freed. Right-click › “Select the copies” keeps one of each", n = thousands(n), size = short_size(total)),
    };
    tell(rows, note);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yesterdays_sizes_are_shown_and_measured_again() {
        let root = std::env::temp_dir().join(format!("rastro-ayer-{}", std::process::id()));
        fs::create_dir_all(root.join("a")).unwrap();
        fs::write(root.join(r"a\uno.bin"), vec![1; 5000]).unwrap();
        let path = root.join("a").to_string_lossy().to_lowercase();
        let (known, file, stop) = (Known::default(), root.join("t.txt"), AtomicBool::new(false));
        known.lock().unwrap().insert(path.clone(), Weighed::now(77));
        write_down(&known, &file);
        let known = Known::default();
        remember(&known, &file);
        assert!(known.lock().unwrap()[&path].size == 77 && !known.lock().unwrap()[&path].fresh());

        let read = || crate::folder::read(&root.to_string_lossy(), true).unwrap().into_iter().filter(|r| r.dir).collect::<Vec<_>>();
        let mut told = Vec::new();
        folder_sizes(&mut read(), &known, None, &stop, |rows| told.push(rows[0].size.unwrap()));
        assert_eq!(told, [77, 5000]);
        // Recién medida: no se vuelve a mirar.
        fs::write(root.join(r"a\dos.bin"), vec![1; 10]).unwrap();
        told.clear();
        folder_sizes(&mut read(), &known, None, &stop, |rows| told.push(rows[0].size.unwrap()));
        assert_eq!(told, [5000]);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn weighs_folders_and_finds_twins() {
        let root = std::env::temp_dir().join(format!("rastro-medir-{}", std::process::id()));
        let put = |name: &str, bytes: &[u8]| {
            fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
            fs::write(root.join(name), bytes).unwrap();
        };
        let big: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let mut late = big.clone();
        // Igual al principio y distinto al final.
        late[199_999] ^= 1;
        put(r"a\uno.bin", &big);
        put(r"a\hondo\dos.bin", &big);
        put(r"b\otro.bin", &late);
        put(r"b\c1.txt", &big[..20_000]);
        put(r"c2.txt", &big[..20_000]);
        put(r"b\pequeño.txt", b"x");
        put(r"pequeño.txt", b"x");
        fs::hard_link(root.join(r"a\uno.bin"), root.join("enlace.bin")).unwrap();
        let folder = root.to_string_lossy().into_owned();

        let (known, stop) = (Known::default(), AtomicBool::new(false));
        let mut rows = crate::folder::read(&folder, true).unwrap();
        let mut notes = Vec::new();
        sizes(&mut rows, false, &known, &stop, |_, note| notes.push(note));
        let size = |rows: &[Row], name: &str| rows.iter().find(|r| r.name == name).unwrap().size.unwrap();
        assert_eq!((size(&rows, "a"), size(&rows, "b"), size(&rows, "c2.txt")), (400_000, 220_001, 20_000));
        assert!(rows.iter().map(|r| r.free.unwrap()).sum::<u64>() <= 1000 && notes.last().unwrap().starts_with("Ocupa "));

        let mut last = Vec::new();
        twins(&folder, true, &stop, |rows, _| last = rows);
        let groups: Vec<(String, u64)> = last.iter().map(|r| (r.name.clone(), r.free.unwrap())).collect();
        assert_eq!(groups.len(), 4, "{groups:?}");
        assert!(groups[..2].iter().all(|g| g.1 == 1) && groups[2..].iter().all(|g| g.1 == 2 && g.0.starts_with('c')));
        assert!(last.iter().all(|r| Path::new(&r.path()).is_file() && r.name != "otro.bin"));
        fs::remove_dir_all(&root).unwrap();
    }
}
