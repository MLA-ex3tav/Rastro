//! Qué ocupa espacio y qué está repetido. Solo lee: borrar es cosa de la persona.

use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::HashMap,
    fs,
    io::{Read, Seek, SeekFrom},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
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
use rustc_hash::{FxHashMap, FxHashSet};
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

/// Lo que medía una carpeta la última vez, aunque sea de otro día.
pub fn had(known: &Known, folder: &str) -> Option<u64> {
    known.lock().unwrap().get(&folder.to_lowercase()).map(|w| w.size)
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
    disk_pos: u64,
    id: Option<(u32, u64)>,
}

/// A partir de este tamaño, la pasada rápida también mira el medio y el final para descartar falsos positivos antes de leer gigas.
const SAMPLE_ENDS: u64 = 4 << 20;
const END_SAMPLE: usize = 4096;
const HASH_BUF: usize = 4 << 20;

/// Carpetas donde lo repetido hace falta: programas y el propio Windows.
fn untouchable() -> Vec<String> {
    [&FOLDERID_Windows, &FOLDERID_ProgramFilesX64, &FOLDERID_ProgramFilesX86, &FOLDERID_ProgramData]
        .into_iter()
        .filter_map(known_folder)
        .map(|f| long(&f).to_string_lossy().to_lowercase())
        .collect()
}

fn gather(folder: &Path, hidden: bool, avoid: &[String], stop: &AtomicBool, seen: &AtomicUsize, out: &Mutex<Vec<Candidate>>) {
    if stop.load(Relaxed) || (!avoid.is_empty() && avoid.contains(&folder.to_string_lossy().to_lowercase())) {
        return;
    }
    let (mut found, mut inside) = (Vec::new(), Vec::new());
    for item in fs::read_dir(folder).into_iter().flatten().flatten() {
        let Ok(meta) = item.metadata() else { continue };
        let attributes = meta.file_attributes();
        if meta.is_symlink() || attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 || elsewhere(attributes) || attributes & FILE_ATTRIBUTE_SYSTEM != 0 || (!hidden && attributes & FILE_ATTRIBUTE_HIDDEN != 0) {
            continue;
        }
        if meta.is_dir() {
            inside.push(item.path());
        } else if meta.file_size() >= SMALLEST {
            found.push(Candidate { path: item.path(), size: meta.file_size(), modified: meta.last_write_time(), disk_pos: 0, id: None });
        }
    }
    seen.fetch_add(found.len(), Relaxed);
    out.lock().unwrap().append(&mut found);
    inside.par_iter().for_each(|f| gather(f, hidden, avoid, stop, seen, out));
}

fn file_id_of(file: &fs::File) -> Option<(u32, u64)> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    (unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0)
        .then_some((info.dwVolumeSerialNumber, (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64))
}

fn read_up_to(file: &mut fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut got = 0;
    while got < buf.len() {
        match file.read(&mut buf[got..])? {
            0 => break,
            n => got += n,
        }
    }
    Ok(got)
}

thread_local! {
    static HASH_SCRATCH: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// La huella de un archivo, o solo la de su principio (y medio/final si es grande).
fn print_of(path: &Path, size: u64, whole: bool, stop: &AtomicBool, read: &AtomicU64) -> Option<([u8; 32], Option<(u32, u64)>)> {
    if stop.load(Relaxed) {
        return None;
    }
    struct Hash(BCRYPT_HASH_HANDLE);
    impl Drop for Hash {
        fn drop(&mut self) {
            unsafe { BCryptDestroyHash(self.0) };
        }
    }
    // En archivos <= 4 MB conviene leer secuencialmente para que Windows precargue el resto.
    // En archivos > 4 MB solo miramos 3 muestras en la pasada 1, sin precargar gigas.
    let flags = if whole || size <= SAMPLE_ENDS { FILE_FLAG_SEQUENTIAL_SCAN } else { 0 };
    let mut file = fs::OpenOptions::new().read(true).share_mode(7).custom_flags(flags).open(path).ok()?;
    let id = if whole { None } else { file_id_of(&file) };
    let mut hash = Hash(null_mut());
    if unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut hash.0, null_mut(), 0, null_mut(), 0, 0) } != 0 {
        return None;
    }
    let ok = HASH_SCRATCH.with(|cell| {
        let mut piece = cell.borrow_mut();
        if whole {
            let want = (size as usize).clamp(FIRST_PIECE, HASH_BUF);
            if piece.len() < want {
                piece.resize(want, 0);
            }
            loop {
                let Ok(got) = file.read(&mut piece[..want]) else { return false };
                read.fetch_add(got as u64, Relaxed);
                if stop.load(Relaxed) || unsafe { BCryptHashData(hash.0, piece.as_ptr(), got as u32, 0) } != 0 {
                    return false;
                }
                if got == 0 {
                    break;
                }
            }
        } else {
            if piece.len() < FIRST_PIECE {
                piece.resize(FIRST_PIECE, 0);
            }
            let Ok(got) = read_up_to(&mut file, &mut piece[..FIRST_PIECE]) else { return false };
            if stop.load(Relaxed) || unsafe { BCryptHashData(hash.0, piece.as_ptr(), got as u32, 0) } != 0 {
                return false;
            }
            if size > SAMPLE_ENDS {
                for pos in [size / 2, size - END_SAMPLE as u64] {
                    if stop.load(Relaxed) || file.seek(SeekFrom::Start(pos)).is_err() {
                        return false;
                    }
                    let Ok(got) = read_up_to(&mut file, &mut piece[..END_SAMPLE]) else { return false };
                    if unsafe { BCryptHashData(hash.0, piece.as_ptr(), got as u32, 0) } != 0 {
                        return false;
                    }
                }
            }
        }
        true
    });
    if !ok {
        return None;
    }
    let mut out = [0u8; 32];
    (unsafe { BCryptFinishHash(hash.0, out.as_mut_ptr(), 32, 0) } == 0).then_some((out, id))
}

fn dedup_hardlinks(group: &mut Vec<Candidate>) {
    let mut ids = FxHashSet::default();
    group.retain(|c| c.id.is_none_or(|id| ids.insert(id)));
}

fn split_by_keys<K: std::hash::Hash + Eq>(group: Vec<Candidate>, keys: Vec<Option<K>>) -> Vec<Vec<Candidate>> {
    let mut parts: FxHashMap<K, Vec<Candidate>> = FxHashMap::default();
    for (key, one) in keys.into_iter().zip(group) {
        if let Some(key) = key {
            parts.entry(key).or_default().push(one);
        }
    }
    parts.into_values().filter(|p| p.len() > 1).collect()
}

fn build_twin_rows(groups: &[Vec<Candidate>]) -> (Vec<Row>, usize, u64) {
    let spare = |g: &Vec<Candidate>| g[0].size * (g.len() as u64 - 1);
    let mut order: Vec<usize> = (0..groups.len()).collect();
    order.sort_unstable_by_key(|&i| Reverse(spare(&groups[i])));
    let total: u64 = groups.iter().map(spare).sum();
    let mut rows = Vec::new();
    for (number, gi) in order.into_iter().enumerate() {
        let mut group: Vec<&Candidate> = groups[gi].iter().collect();
        // El más antiguo delante: es el que se suele querer dejar.
        group.sort_unstable_by(|a, b| (a.modified, &a.path).cmp(&(b.modified, &b.path)));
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
    (rows, groups.len(), total)
}

/// Archivos idénticos byte a byte, en grupos: primero los que más espacio gastan.
pub fn twins(folder: &str, hidden: bool, stop: &AtomicBool, mut tell: impl FnMut(Vec<Row>, String)) {
    let root = long(folder);
    let pool = hands(&root);
    let (seen, first_done, first_goal, read, goal) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let confirmed: Mutex<Vec<Vec<Candidate>>> = Mutex::new(Vec::new());
    let confirmed_ver = AtomicUsize::new(0);
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let push_confirmed = |groups: Vec<Vec<Candidate>>| {
        if !groups.is_empty() {
            confirmed.lock().unwrap().extend(groups);
            confirmed_ver.fetch_add(1, Relaxed);
        }
    };
    thread::scope(|scope| {
        let work = scope.spawn(|| {
            pool.install(|| {
                let found = Mutex::new(Vec::new());
                let mut avoid = untouchable();
                // Solo importa evitar carpetas que realmente están dentro de `root`.
                let inside = format!("{}\\", root.to_string_lossy().trim_end_matches('\\').to_lowercase());
                avoid.retain(|a| a.starts_with(&inside) && a.as_str() != &inside[..inside.len() - 1]);
                gather(&root, hidden, &avoid, stop, &seen, &found);
                if stop.load(Relaxed) {
                    return;
                }
                let all = found.into_inner().unwrap();
                let mut by_size: FxHashMap<u64, Vec<Candidate>> = FxHashMap::with_capacity_and_hasher(all.len() / 2, Default::default());
                for c in all {
                    by_size.entry(c.size).or_default().push(c);
                }
                let mut groups: Vec<Vec<Candidate>> = by_size.into_values().filter(|g| g.len() > 1).collect();
                if groups.is_empty() || stop.load(Relaxed) {
                    return;
                }

                let solid = disk_of(&root).solid;
                let total_first: usize = groups.iter().map(Vec::len).sum();
                first_goal.store(total_first.max(1), Relaxed);

                // Pasada 1: primeros 64 KB (+ medio y final en archivos > 4 MB) + file_id sin reabrir.
                let groups: Vec<Vec<Candidate>> = if solid {
                    groups
                        .into_par_iter()
                        .flat_map_iter(|mut group| {
                            let keys: Vec<_> = group
                                .par_iter_mut()
                                .map(|c| {
                                    let res = print_of(&c.path, c.size, false, stop, &AtomicU64::new(0));
                                    first_done.fetch_add(1, Relaxed);
                                    res.map(|(h, id)| {
                                        c.id = id;
                                        h
                                    })
                                })
                                .collect();
                            let mut parts = split_by_keys(group, keys);
                            parts.iter_mut().for_each(dedup_hardlinks);
                            parts.retain(|g| g.len() > 1);
                            parts
                        })
                        .collect()
                } else {
                    // En HDD: obtenemos la posición física una sola vez y leemos en orden de plato.
                    for g in &mut groups {
                        for c in g.iter_mut() {
                            if stop.load(Relaxed) {
                                return;
                            }
                            c.disk_pos = place(&c.path);
                        }
                    }
                    let mut order: Vec<(usize, usize)> = groups.iter().enumerate().flat_map(|(g, all)| (0..all.len()).map(move |i| (g, i))).collect();
                    order.sort_unstable_by_key(|&(g, i)| groups[g][i].disk_pos);
                    let mut keys: Vec<Vec<Option<[u8; 32]>>> = groups.iter().map(|g| vec![None; g.len()]).collect();
                    for (g, i) in order {
                        if stop.load(Relaxed) {
                            return;
                        }
                        let c = &mut groups[g][i];
                        if let Some((h, id)) = print_of(&c.path, c.size, false, stop, &AtomicU64::new(0)) {
                            c.id = id;
                            keys[g][i] = Some(h);
                        }
                        first_done.fetch_add(1, Relaxed);
                    }
                    let mut next = Vec::new();
                    for (group, gkeys) in groups.into_iter().zip(keys) {
                        let mut parts = split_by_keys(group, gkeys);
                        parts.iter_mut().for_each(dedup_hardlinks);
                        parts.retain(|g| g.len() > 1);
                        next.extend(parts);
                    }
                    next
                };
                if stop.load(Relaxed) {
                    return;
                }

                // Los que caben en los primeros 64 KB ya están confirmados: se muestran ya.
                let (small, big): (Vec<_>, Vec<_>) = groups.into_iter().partition(|g| g[0].size <= FIRST_PIECE as u64);
                push_confirmed(small);
                if big.is_empty() {
                    return;
                }

                goal.store(big.iter().flatten().map(|c| c.size).sum::<u64>().max(1), Relaxed);

                // Pasada 2: lectura completa, publicando cada grupo en cuanto termina.
                if solid {
                    // Primero los grupos medianos para que aparezcan resultados rápido.
                    let mut big = big;
                    big.sort_unstable_by_key(|g| g[0].size * g.len() as u64);
                    big.into_par_iter().for_each(|group| {
                        if stop.load(Relaxed) {
                            return;
                        }
                        let keys: Vec<_> = group.par_iter().map(|c| print_of(&c.path, c.size, true, stop, &read).map(|(h, _)| h)).collect();
                        if !stop.load(Relaxed) {
                            push_confirmed(split_by_keys(group, keys));
                        }
                    });
                } else {
                    // En HDD: leemos en orden físico (`disk_pos` ya calculado) y publicamos cada grupo al completarse.
                    let mut slots: Vec<Option<Vec<Candidate>>> = big.into_iter().map(Some).collect();
                    let mut remaining: Vec<usize> = slots.iter().map(|g| g.as_ref().unwrap().len()).collect();
                    let mut keys: Vec<Vec<Option<[u8; 32]>>> = slots.iter().map(|g| vec![None; g.as_ref().unwrap().len()]).collect();
                    let mut order: Vec<(usize, usize)> = slots.iter().enumerate().flat_map(|(g, all)| (0..all.as_ref().unwrap().len()).map(move |i| (g, i))).collect();
                    order.sort_unstable_by_key(|&(g, i)| slots[g].as_ref().unwrap()[i].disk_pos);
                    for (g, i) in order {
                        if stop.load(Relaxed) {
                            return;
                        }
                        let c = &slots[g].as_ref().unwrap()[i];
                        keys[g][i] = print_of(&c.path, c.size, true, stop, &read).map(|(h, _)| h);
                        remaining[g] -= 1;
                        if remaining[g] == 0 {
                            let group = slots[g].take().unwrap();
                            let gkeys = std::mem::take(&mut keys[g]);
                            push_confirmed(split_by_keys(group, gkeys));
                        }
                    }
                }
            });
            drop(done_tx);
        });
        let mut shown_ver = 0usize;
        while matches!(done_rx.recv_timeout(Duration::from_millis(300)), Err(mpsc::RecvTimeoutError::Timeout)) {
            if !stop.load(Relaxed) {
                let ver = confirmed_ver.load(Relaxed);
                let rows = if ver != shown_ver {
                    shown_ver = ver;
                    build_twin_rows(&confirmed.lock().unwrap()).0
                } else {
                    vec![]
                };
                let text = if let Some(part) = (read.load(Relaxed) * 100).checked_div(goal.load(Relaxed)) {
                    tf!("Comparando el contenido… {percent} %", "Comparing contents… {percent}%", percent = part.min(99))
                } else if let Some(part) = (first_done.load(Relaxed) * 100).checked_div(first_goal.load(Relaxed)) {
                    tf!("Comparando el contenido… {percent} %", "Comparing contents… {percent}%", percent = part.min(99))
                } else {
                    tf!("Buscando duplicados… {files} archivos", "Looking for duplicates… {files} files", files = thousands(seen.load(Relaxed)))
                };
                tell(rows, text);
            }
        }
        work.join().unwrap();
    });
    if stop.load(Relaxed) {
        return;
    }
    let groups = confirmed.into_inner().unwrap();
    let (rows, count, total) = build_twin_rows(&groups);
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
