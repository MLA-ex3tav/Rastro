//! Borrar deprisa. A la papelera va cada cosa entera, con un solo cambio de nombre y la misma ficha que deja Windows, que
//! así puede devolverla. Para siempre, repartido entre varios hilos. Lo que se salga de lo normal lo hace Windows.

use std::{
    ffi::{OsString, c_void},
    fs, io,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use rayon::prelude::*;
use windows_sys::{Win32::{
    Foundation::CloseHandle,
    Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
    Storage::FileSystem::*,
    System::{
        LibraryLoader::{GetModuleHandleW, GetProcAddress},
        Registry::*,
        RestartManager::*,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
    UI::Shell::{SHCNE_CREATE, SHCNE_DELETE, SHCNE_MKDIR, SHCNE_RMDIR, SHCNF_PATHW, SHChangeNotify},
}, w};

use crate::{
    copy::{self, disk_of, long, plain},
    folder::{Row, wide},
    measure::elsewhere,
    progress::watched,
    style::{short_size, text_of, thousands},
    undo::{Step, recycles},
};

const POLICIES: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
const BINS: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume";
/// Segundos entre 1601, donde empiezan las fechas de Windows, y 1970.
const EPOCH: u64 = 11_644_473_600;
/// Lo que contesta Windows cuando otro programa lo tiene abierto.
const IN_USE: [i32; 2] = [32, 33];
/// Hay algo dentro.
const NOT_EMPTY: i32 = 145;

/// Que el icono del escritorio diga si está llena. La función existe, pero no en las bibliotecas de compilar.
fn update_icon() {
    unsafe {
        if let Some(update) = GetProcAddress(GetModuleHandleW(w!("shell32.dll")), c"SHUpdateRecycleBinIcon".as_ptr().cast()) {
            let update: unsafe extern "system" fn() = std::mem::transmute(update);
            update();
        }
    }
}

fn number(hive: HKEY, key: &str, name: &str) -> Option<u32> {
    let (mut out, mut size) = (0u32, 4);
    let code = unsafe { RegGetValueW(hive, wide(key).as_ptr(), wide(name).as_ptr(), RRF_RT_REG_DWORD, null_mut(), (&raw mut out).cast(), &mut size) };
    (code == 0).then_some(out)
}

/// La persona de este proceso, como la escribe Windows: "S-1-5-21-…".
fn person() -> Option<String> {
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        // En números de 8 bytes para que quede alineado.
        let (mut room, mut used) = ([0u64; 32], 0);
        let ok = GetTokenInformation(token, TokenUser, room.as_mut_ptr().cast(), 256, &mut used) != 0;
        CloseHandle(token);
        if !ok {
            return None;
        }
        let sid = (*room.as_ptr().cast::<TOKEN_USER>()).User.Sid.cast::<u8>();
        let part = |at: usize| sid.add(8 + at * 4).cast::<u32>().read_unaligned();
        let owner = (2..8).fold(0u64, |all, at| all << 8 | *sid.add(at) as u64);
        let parts: String = (0..*sid.add(1) as usize).map(|at| format!("-{}", part(at))).collect();
        Some(format!("S-{}-{owner}{parts}", *sid))
    }
}

/// La papelera de esta persona en un disco ("C:\"). La crea Windows la primera vez que la usa.
fn bin_of(root: &str) -> Option<PathBuf> {
    Some(long(&format!(r"{root}$Recycle.Bin\{}", person()?))).filter(|bin| bin.is_dir())
}

/// En ese disco se eligió borrar sin pasar por la papelera.
fn off(root: &str) -> bool {
    bin_key(root).is_some_and(|key| number(HKEY_CURRENT_USER, &key, "NukeOnDelete") == Some(1))
}

fn bin_key(root: &str) -> Option<String> {
    let mut volume = [0u16; 64];
    if unsafe { GetVolumeNameForVolumeMountPointW(wide(root).as_ptr(), volume.as_mut_ptr(), 64) } == 0 {
        return None;
    }
    let volume = text_of(&volume);
    Some(format!(r"{BINS}\{}", &volume[volume.find('{')?..=volume.find('}')?]))
}

/// Lo que cabe en la papelera de un disco. Nada si está apagada o no se sabe.
fn room_in(root: &str) -> Option<u64> {
    let key = bin_key(root)?;
    if number(HKEY_CURRENT_USER, &key, "NukeOnDelete") != Some(0) {
        return None;
    }
    number(HKEY_CURRENT_USER, &key, "MaxCapacity").map(|megas| (megas as u64) << 20)
}

/// Quien administra el equipo puede haber quitado la papelera o cambiado su tamaño.
fn managed() -> bool {
    [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].into_iter().any(|hive| ["NoRecycleFiles", "RecycleBinSize"].into_iter().any(|name| number(hive, POLICIES, name).is_some()))
}

/// La ficha de Windows: versión, tamaño, cuándo se borró y dónde estaba.
fn card(was: &str, size: u64, when: u64) -> Vec<u8> {
    let path: Vec<u16> = was.encode_utf16().chain([0]).collect();
    let mut out = Vec::with_capacity(28 + path.len() * 2);
    out.extend(2u64.to_le_bytes());
    out.extend(size.to_le_bytes());
    out.extend(when.to_le_bytes());
    out.extend((path.len() as u32).to_le_bytes());
    path.iter().for_each(|unit| out.extend(unit.to_le_bytes()));
    out
}

fn number_at(card: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(card.get(at..at + 8)?.try_into().unwrap()))
}

fn size_in(card: &[u8]) -> u64 {
    number_at(card, 8).unwrap_or(0)
}

/// Dónde estaba y cuándo se borró. Hasta Windows 8 la ruta ocupaba siempre lo mismo y no decía su largo.
fn origin_in(card: &[u8]) -> Option<(String, u64)> {
    let path = card.get(if number_at(card, 0)? >= 2 { 28 } else { 24 }..)?;
    let units: Vec<u16> = path.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).take_while(|u| *u != 0).collect();
    (!units.is_empty()).then(|| (String::from_utf16_lossy(&units), number_at(card, 16).unwrap_or(0)))
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    (since.as_secs() + EPOCH) * 10_000_000 + since.subsec_nanos() as u64 / 100
}

/// Cosas de la papelera que empiezan así: "$I" las fichas y "$R" lo borrado.
fn entries(bin: &Path, kind: &str) -> Vec<PathBuf> {
    fs::read_dir(bin).into_iter().flatten().flatten().filter(|f| f.file_name().to_string_lossy().starts_with(kind)).map(|f| f.path()).collect()
}

/// La ficha de algo borrado: el mismo nombre con otra letra.
fn card_of(thing: &Path) -> Option<PathBuf> {
    Some(thing.with_file_name(format!("$I{}", thing.file_name()?.to_str()?.strip_prefix("$R")?)))
}

/// Lo que ocupa, según las fichas. Windows deja alguna de cosas que ya devolvió: esas no cuentan.
fn taken(bin: &Path) -> u64 {
    entries(bin, "$R").par_iter().filter_map(|thing| fs::read(card_of(thing)?).ok()).map(|b| size_in(&b)).sum()
}

/// Una mirada que se puede dejar a medias.
#[derive(Default)]
struct Look {
    stop: AtomicBool,
    seen: AtomicUsize,
    now: Mutex<String>,
}

/// Lo que mide, o nada si dentro hay algo que solo está en la nube: Windows avisa antes de quitarlo.
fn weigh(path: &Path, meta: &fs::Metadata, look: &Look) -> Option<u64> {
    look.seen.fetch_add(1, Relaxed);
    if elsewhere(meta.file_attributes()) || look.stop.load(Relaxed) {
        return None;
    }
    if meta.is_symlink() || !meta.is_dir() {
        return Some(meta.file_size());
    }
    let inside: Vec<_> = fs::read_dir(path).ok()?.flatten().collect();
    inside.par_iter().map(|item| weigh(&item.path(), &item.metadata().ok()?, look)).sum()
}

/// Seis letras y números que no estén cogidos, como los de Windows.
fn free_name(bin: &Path, tail: &str, seed: &mut u64) -> (PathBuf, PathBuf) {
    loop {
        let mut left = *seed;
        let name: String = (0..6).map(|_| (b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789"[(left % 36) as usize] as char, left /= 36).0).collect();
        *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        let (card, thing) = (bin.join(format!("$I{name}{tail}")), bin.join(format!("$R{name}{tail}")));
        if card.symlink_metadata().is_err() && thing.symlink_metadata().is_err() {
            return (card, thing);
        }
    }
}

fn tell_windows(path: &str, dir: bool) {
    notify(path, if dir { SHCNE_RMDIR } else { SHCNE_DELETE });
}

fn notify(path: &str, what: u32) {
    let path = wide(path);
    unsafe { SHChangeNotify(what as i32, SHCNF_PATHW, path.as_ptr().cast::<c_void>(), null()) };
}

/// Lo que ha pasado al mandar cosas a la papelera.
#[derive(Default)]
pub struct Binned {
    /// Cómo deshacerlo.
    pub steps: Vec<Step>,
    /// No caben, o en ese disco no se usa la papelera.
    pub big: Vec<String>,
    /// Las tiene abiertas otro programa: lo elegido, y qué archivo de dentro es.
    pub busy: Vec<(String, String)>,
    /// Le tocan a Windows.
    pub left: Vec<String>,
    pub stopped: bool,
}

enum Why {
    Big,
    Busy(String),
    Windows,
    Stopped,
}

/// Un archivo de dentro que otro programa no deja tocar. Mira un par de segundos como mucho.
fn busy_inside(path: &Path) -> Option<PathBuf> {
    use std::os::windows::fs::OpenOptionsExt;
    let (limit, mut folders) = (Instant::now() + Duration::from_secs(2), vec![path.to_owned()]);
    while let Some(folder) = folders.pop() {
        for item in fs::read_dir(folder).ok()?.flatten() {
            if Instant::now() > limit {
                return None;
            }
            if item.file_type().is_ok_and(|t| t.is_dir()) {
                folders.push(item.path());
            } else if fs::OpenOptions::new().access_mode(DELETE).open(item.path()).is_err_and(|e| e.raw_os_error().is_some_and(|c| IN_USE.contains(&c))) {
                return Some(item.path());
            }
        }
    }
    None
}

/// Los programas que tienen abiertos esos archivos, por su nombre.
pub fn who_has(files: &[String]) -> Vec<String> {
    let (mut session, mut key) = (0, [0u16; CCH_RM_SESSION_KEY as usize + 1]);
    let names: Vec<Vec<u16>> = files.iter().take(20).map(|f| wide(f)).collect();
    let names: Vec<_> = names.iter().map(|n| n.as_ptr()).collect();
    let mut out = Vec::new();
    unsafe {
        if RmStartSession(&mut session, 0, key.as_mut_ptr()) != 0 {
            return out;
        }
        if RmRegisterResources(session, names.len() as u32, names.as_ptr(), 0, null(), 0, null()) == 0 {
            let mut found: [RM_PROCESS_INFO; 10] = std::mem::zeroed();
            let (mut needed, mut count, mut why) = (0, found.len() as u32, 0);
            if RmGetList(session, &mut needed, &mut count, found.as_mut_ptr(), &mut why) == 0 {
                for program in &found[..count as usize] {
                    let name = text_of(&program.strAppName);
                    if !name.is_empty() && !out.contains(&name) {
                        out.push(name);
                    }
                }
            }
        }
        RmEndSession(session);
    }
    out
}

/// Manda a la papelera lo que pueda de golpe. Devuelve cómo deshacerlo y lo que no ha podido ir.
#[cfg(test)]
pub fn recycle(paths: &[String]) -> (Vec<Step>, Vec<String>) {
    let done = recycle_all(0, paths);
    (done.steps, [done.big, done.busy.into_iter().map(|b| b.0).collect(), done.left].concat())
}

/// A la papelera, con ventana si tarda: antes hay que saber cuánto mide y si cabe.
pub fn recycle_all(window: isize, paths: &[String]) -> Binned {
    if managed() {
        return Binned { left: paths.to_vec(), ..Binned::default() };
    }
    let look = Look::default();
    let tell = || (tf!("{n} elementos comprobados", "{n} items checked", n = thousands(look.seen.load(Relaxed))), look.now.lock().unwrap().clone(), 0, 0);
    watched(window, t!("Moviendo a la papelera", "Moving to the Recycle Bin"), &look.stop, tell, || put_away(paths, &look))
}

fn put_away(paths: &[String], look: &Look) -> Binned {
    let mut out = Binned::default();
    // Lo elegido viene de una carpeta, así que casi siempre es un solo disco.
    let mut bins: Vec<(String, Option<(PathBuf, u64)>)> = Vec::new();
    let mut seed = now() ^ (std::process::id() as u64) << 32;
    for path in paths {
        *look.now.lock().unwrap() = path.clone();
        let done = (|| {
            const ASK: Why = Why::Windows;
            let root = format!("{}\\", path.get(..2).filter(|_| recycles(path)).ok_or(ASK)?).to_uppercase();
            let from = long(path);
            let meta = from.symlink_metadata().map_err(|_| ASK)?;
            let marks = meta.file_attributes();
            // Las carpetas especiales de Windows llevan alguna de estas marcas, y él sabe qué avisar.
            let special = marks & (FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_REPARSE_POINT) != 0 || marks & FILE_ATTRIBUTE_READONLY != 0 && from.join("desktop.ini").exists();
            let inside_bin = path.get(3..).is_some_and(|p| p.to_lowercase().starts_with("$recycle.bin"));
            if special || inside_bin || path.len() < 4 || path.encode_utf16().count() >= 259 || copy::volume_of(from.parent().ok_or(ASK)?) != root.to_lowercase() {
                return Err(ASK);
            }
            if off(&root) {
                return Err(Why::Big);
            }
            let bin = match bins.iter().position(|b| b.0 == root) {
                Some(at) => at,
                None => {
                    let bin = bin_of(&root).zip(room_in(&root)).map(|(bin, room)| (room.saturating_sub(taken(&bin)), bin)).map(|(room, bin)| (bin, room));
                    bins.push((root.clone(), bin));
                    bins.len() - 1
                }
            };
            let (bin, room) = bins[bin].1.as_mut().ok_or(ASK)?;
            let size = weigh(&from, &meta, look);
            if look.stop.load(Relaxed) {
                return Err(Why::Stopped);
            }
            let size = size.ok_or(ASK)?;
            if size > *room {
                return Err(Why::Big);
            }
            let tail = from.extension().map_or(String::new(), |e| format!(".{}", e.to_string_lossy()));
            let (card_file, thing) = free_name(bin, &tail, &mut seed);
            // Primero la ficha: si se corta en medio, sobra una ficha y no se pierde nada.
            let moved = fs::write(&card_file, card(path, size, now())).and_then(|()| copy::rename(&from, &thing, false));
            if let Err(error) = moved {
                let _ = fs::remove_file(&card_file);
                return Err(match error.raw_os_error() {
                    Some(code) if IN_USE.contains(&code) && !meta.is_dir() => Why::Busy(path.clone()),
                    // De una carpeta solo dice que no se puede: puede ser algo abierto dentro, o falta de permiso.
                    _ if meta.is_dir() => busy_inside(&from).map_or(ASK, |file| Why::Busy(plain(&file))),
                    _ => ASK,
                });
            }
            *room -= size;
            tell_windows(path, meta.is_dir());
            Ok(Step::Binned { now: plain(&thing), was: path.clone() })
        })();
        match done {
            Ok(step) => out.steps.push(step),
            Err(Why::Big) => out.big.push(path.clone()),
            Err(Why::Busy(file)) => out.busy.push((path.clone(), file)),
            Err(Why::Windows) => out.left.push(path.clone()),
            Err(Why::Stopped) => {
                out.stopped = true;
                break;
            }
        }
    }
    if !out.steps.is_empty() {
        update_icon();
    }
    out
}

/// Lo que hay en la papelera, de todos los discos. En cada fila, `name` es como se llama allí y `label` como se llamaba.
pub fn list() -> Vec<Row> {
    let things: Vec<(PathBuf, fs::DirEntry)> = folders().into_iter().flat_map(|bin| fs::read_dir(&bin).into_iter().flatten().flatten().map(move |f| (bin.clone(), f))).collect();
    let row = |(bin, file): &(PathBuf, fs::DirEntry)| {
        let name = file.file_name().to_str().filter(|n| n.starts_with("$R"))?.to_owned();
        let meta = file.metadata().ok()?;
        let card = fs::read(card_of(&file.path())?).ok();
        let (was, when) = card.as_deref().and_then(origin_in).unzip();
        let (above, label) = match was.as_deref().and_then(|w| w.rsplit_once('\\')) {
            Some((above, label)) => (if above.len() == 2 { format!("{above}\\") } else { above.to_owned() }, label.to_owned()),
            // Se perdió su ficha: se ve, pero nadie sabe dónde estaba.
            None => (String::new(), name.clone()),
        };
        let size = card.as_deref().map(size_in).or((!meta.is_dir()).then(|| meta.len()));
        Some(Row { name, label, was: Some(above.into()), folder: format!("{}\\", plain(bin)), dir: meta.is_dir(), size, modified: when, ..Row::default() })
    };
    let mut rows: Vec<Row> = things.par_iter().filter_map(row).collect();
    rows.iter_mut().enumerate().for_each(|(i, r)| r.seq = i as u32);
    rows
}

/// Las carpetas donde Windows guarda lo borrado, una por disco.
pub fn folders() -> Vec<PathBuf> {
    bins(None)
}

/// Devuelve algo a su sitio. No si allí ya hay otra cosa.
pub fn restore(now: &str, was: &str) -> io::Result<()> {
    let (from, to) = (long(now), long(was));
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    copy::rename(&from, &to, false)?;
    forget(now);
    notify(was, if to.is_dir() { SHCNE_MKDIR } else { SHCNE_CREATE });
    Ok(())
}

/// Quita la ficha de lo que ya no está en la papelera.
pub fn forget(now: &str) {
    forget_all(&[now.to_owned()]);
}

pub fn forget_all(things: &[String]) {
    let gone = things.iter().map(|now| long(now)).filter(|thing| thing.symlink_metadata().is_err()).filter_map(|thing| card_of(&thing));
    if gone.map(|card| fs::remove_file(card).is_ok()).fold(false, |a, b| a | b) {
        update_icon();
    }
}

/// Quita de la papelera lo que haya dejado una prueba, y nada más: es la de la persona.
#[cfg(test)]
pub fn tidy(folder: &Path) {
    let folder = plain(folder).to_lowercase();
    assert!(folder.contains("\\rastro-"));
    for row in list() {
        let from = row.was.as_deref().unwrap_or_default().to_lowercase();
        if from == folder || from.starts_with(&format!("{folder}\\")) {
            wipe(0, &[long(&row.path())]);
            forget(&row.path());
        }
    }
}

/// Algo que se va a borrar, con lo que dijo su carpeta al leerla: así cada una se lee una sola vez.
struct Item {
    name: OsString,
    marks: u32,
    /// Se entra en ella. Un enlace a otra carpeta no lo es: aquí nunca se sale de lo elegido.
    folder: bool,
    inside: Vec<Item>,
}

#[derive(Default)]
struct Wipe {
    stop: AtomicBool,
    all: AtomicUsize,
    done: AtomicUsize,
    now: Mutex<String>,
    /// Lo que otro programa tiene abierto. Con unos pocos basta.
    busy: Mutex<Vec<String>>,
}

impl Wipe {
    fn look(&self, path: &Path) -> Vec<Item> {
        if self.stop.load(Relaxed) {
            return vec![];
        }
        let one = |file: fs::DirEntry| {
            let meta = file.metadata().ok()?;
            Some(Item { name: file.file_name(), marks: meta.file_attributes(), folder: meta.is_dir(), inside: vec![] })
        };
        let mut items: Vec<Item> = fs::read_dir(path).into_iter().flatten().flatten().filter_map(one).collect();
        self.all.fetch_add(items.len(), Relaxed);
        items.par_iter_mut().filter(|i| i.folder).for_each(|item| item.inside = self.look(&path.join(&item.name)));
        items
    }

    fn top(&self, path: &Path) -> Option<Item> {
        let meta = path.symlink_metadata().ok()?;
        self.all.fetch_add(1, Relaxed);
        Some(Item { name: OsString::new(), marks: meta.file_attributes(), folder: meta.is_dir(), inside: if meta.is_dir() { self.look(path) } else { vec![] } })
    }

    fn inside(&self, path: &Path, items: &[Item]) -> bool {
        items.par_iter().map(|item| self.erase(&path.join(&item.name), item)).reduce(|| true, |a, b| a & b)
    }

    /// Dice si ya no está.
    fn erase(&self, path: &Path, item: &Item) -> bool {
        if self.stop.load(Relaxed) {
            return false;
        }
        if item.folder {
            if let Ok(mut now) = self.now.try_lock() {
                *now = plain(path);
            }
            if !self.inside(path, &item.inside) {
                return false;
            }
        }
        let remove = || if item.marks & FILE_ATTRIBUTE_DIRECTORY != 0 { fs::remove_dir(path) } else { fs::remove_file(path) };
        let mut gone = remove();
        // Mientras tanto ha llegado algo más.
        if item.folder && gone.as_ref().is_err_and(|e| e.raw_os_error() == Some(NOT_EMPTY)) && self.inside(path, &self.look(path)) {
            gone = remove();
        }
        if gone.is_err() && item.marks & FILE_ATTRIBUTE_READONLY != 0 {
            let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
            unsafe { SetFileAttributesW(name.as_ptr(), item.marks & !FILE_ATTRIBUTE_READONLY) };
            gone = remove();
            if gone.is_err() {
                // Como estaba.
                unsafe { SetFileAttributesW(name.as_ptr(), item.marks) };
            }
        }
        self.done.fetch_add(1, Relaxed);
        let Err(error) = gone else { return true };
        if error.raw_os_error().is_some_and(|code| IN_USE.contains(&code)) {
            let mut busy = self.busy.lock().unwrap();
            if busy.len() < 20 {
                busy.push(plain(path));
            }
        }
        error.kind() == io::ErrorKind::NotFound
    }
}

/// Cómo ha acabado un borrado para siempre.
#[derive(Default)]
pub struct Wiped {
    /// De lo elegido, lo que sigue ahí.
    pub left: Vec<PathBuf>,
    /// Los archivos de dentro que tiene abiertos otro programa.
    pub busy: Vec<String>,
    /// La persona lo paró.
    pub stopped: bool,
}

/// Borra para siempre. Quien llama ya ha preguntado. Devuelve lo que no se dejó, o nada si la persona lo paró.
pub fn wipe(window: isize, paths: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let done = wipe_all(window, paths);
    (!done.stopped).then_some(done.left)
}

pub fn wipe_all(window: isize, paths: &[PathBuf]) -> Wiped {
    let Some(first) = paths.first() else { return Wiped::default() };
    let work = Wipe::default();
    let ready = AtomicBool::new(false);
    let tell = || {
        let (done, all) = (work.done.load(Relaxed), work.all.load(Relaxed));
        if !ready.load(Relaxed) {
            return (tf!("{n} elementos encontrados", "{n} items found", n = thousands(all)), String::new(), 0, 0);
        }
        (tf!("{done} de {all} elementos", "{done} of {all} items", done = thousands(done.min(all)), all = thousands(all)), work.now.lock().unwrap().clone(), done as u64, all.max(1) as u64)
    };
    let left = watched(window, t!("Eliminando", "Deleting"), &work.stop, tell, || {
        let hands = if disk_of(first).solid { 8 } else { 4 };
        let pool = rayon::ThreadPoolBuilder::new().num_threads(hands).build().unwrap();
        pool.install(|| {
            let items: Vec<(&PathBuf, Option<Item>)> = paths.par_iter().map(|p| (p, work.top(p))).collect();
            ready.store(true, Relaxed);
            items.par_iter().filter(|(path, item)| item.as_ref().is_some_and(|item| !work.erase(path, item))).map(|(path, _)| (*path).clone()).collect::<Vec<_>>()
        })
    });
    // Si se canceló cuando ya no quedaba nada, está todo borrado.
    Wiped { stopped: work.stop.load(Relaxed) && !left.is_empty(), left, busy: work.busy.into_inner().unwrap() }
}

/// Avisa a las demás ventanas de lo que ya no está.
pub fn tell_gone(paths: &[(String, bool)]) {
    for (path, dir) in paths.iter().filter(|(path, _)| long(path).symlink_metadata().is_err()) {
        tell_windows(path, *dir);
    }
}

/// Las papeleras de los discos con papelera, o la de uno solo.
fn bins(root: Option<&str>) -> Vec<PathBuf> {
    let all: Vec<String> = match root {
        Some(root) => vec![root.to_owned()],
        None => {
            let mask = unsafe { GetLogicalDrives() };
            (0..26u8).filter(|i| mask & 1 << i != 0).map(|i| format!("{}:\\", (b'A' + i) as char)).collect()
        }
    };
    all.iter().filter(|root| recycles(root)).filter_map(|root| bin_of(root)).collect()
}

/// Lo que se va a perder al vaciarla: cuántas cosas y cuánto miden.
pub fn contents(root: Option<&str>) -> (usize, u64) {
    let bins = bins(root);
    (bins.iter().map(|b| entries(b, "$R").len()).sum(), bins.iter().map(|b| taken(b)).sum())
}

/// La pregunta de antes de vaciarla. Nada si ya está vacía.
pub fn question(root: Option<&str>) -> Option<String> {
    let (count, size) = contents(root);
    let size = short_size(size);
    match count {
        0 => None,
        1 => Some(tf!("Hay un elemento en la papelera ({size}). ¿Eliminarlo para siempre? No se puede deshacer.", "There is one item in the Recycle Bin ({size}). Delete it forever? This can't be undone.", size = size)),
        n => Some(tf!("Hay {n} elementos en la papelera ({size}). ¿Eliminarlos para siempre? No se puede deshacer.", "There are {n} items in the Recycle Bin ({size}). Delete them forever? This can't be undone.", n = thousands(n), size = size)),
    }
}

/// Vacía la papelera. Dice cuántas cosas no se dejaron borrar, o nada si se paró.
pub fn empty(window: isize, root: Option<&str>) -> Option<usize> {
    let left = clear(window, &bins(root));
    update_icon();
    left
}

fn clear(window: isize, bins: &[PathBuf]) -> Option<usize> {
    let things: Vec<PathBuf> = bins.iter().flat_map(|b| entries(b, "$R")).collect();
    let cards: Vec<PathBuf> = bins.iter().flat_map(|b| entries(b, "$I")).collect();
    let left = wipe(window, &things);
    // Solo las fichas de lo que ya no está: lo que quede se tiene que poder restaurar.
    let gone = |card: &&PathBuf| {
        let name = card.file_name().unwrap_or_default().to_string_lossy();
        name.strip_prefix("$I").is_some_and(|rest| card.with_file_name(format!("$R{rest}")).symlink_metadata().is_err())
    };
    cards.par_iter().filter(gone).for_each(|card| drop(fs::remove_file(card)));
    left.map(|l| l.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("rastro-borrar-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(folder.join(r"cosas.de\dentro")).unwrap();
        fs::write(folder.join(r"cosas.de\a ñ.txt"), "hola").unwrap();
        fs::write(folder.join(r"cosas.de\dentro\b.txt"), "adiós").unwrap();
        long(&plain(&fs::canonicalize(&folder).unwrap()))
    }

    #[test]
    fn the_card_is_like_the_one_windows_writes() {
        // Copiada de una de verdad.
        let real = [
            2, 0, 0, 0, 0, 0, 0, 0, 0xE6, 0xBC, 0x3B, 4, 0, 0, 0, 0, 0x80, 0xFB, 0x66, 0x80, 0xDB, 0x3C, 0xDD, 1, 11, 0, 0, 0, 0x44, 0, 0x3A, 0, 0x5C, 0, 0x2E, 0, 0x66, 0, 0x61, 0,
            0x62, 0, 0x72, 0, 0x69, 0, 0x63, 0, 0, 0,
        ];
        assert_eq!(card(r"D:\.fabric", 0x043B_BCE6, 0x01DD_3CDB_8066_FB80), real);
        assert_eq!(size_in(&real), 0x043B_BCE6);
        assert_eq!(origin_in(&real), Some((r"D:\.fabric".into(), 0x01DD_3CDB_8066_FB80)));
        // La de antes: sin el largo, y con la ruta rellena de ceros.
        let mut old = [&1u64.to_le_bytes()[..], &real[8..24], &real[28..]].concat();
        old.resize(544, 0);
        assert_eq!(origin_in(&old), Some((r"D:\.fabric".into(), 0x01DD_3CDB_8066_FB80)));
        assert!(origin_in(&real[..20]).is_none() && origin_in(b"").is_none());
        assert_eq!(card_of(Path::new(r"C:\x\$RAB12CD.txt")), Some(PathBuf::from(r"C:\x\$IAB12CD.txt")));
        assert_eq!(card_of(Path::new(r"C:\x\otro.txt")), None);
    }

    /// Lo enseña y lo devuelve el propio Windows, no nosotros.
    #[test]
    fn windows_can_give_back_what_we_recycle() {
        use windows::Win32::{System::Com::{CoTaskMemFree, IBindCtx}, UI::Shell::*};
        crate::shell::start();
        let zone = zone("windows");
        let was = plain(&zone.join("cosas.de"));
        let (steps, left) = recycle(std::slice::from_ref(&was));
        if steps.is_empty() {
            // Un equipo sin papelera, o llena: le toca a Windows, y no se ha tocado nada.
            assert!(left == [was] && zone.join(r"cosas.de\a ñ.txt").exists());
            return fs::remove_dir_all(zone).unwrap();
        }
        let [Step::Binned { now, .. }] = steps.as_slice() else { panic!("{steps:?}") };
        assert!(left.is_empty() && !zone.join("cosas.de").exists() && long(now).is_dir());
        let found = unsafe {
            let bin: IShellItem = SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None).unwrap();
            let all: IEnumShellItems = bin.BindToHandler(None::<&IBindCtx>, &BHID_EnumItems).unwrap();
            std::iter::from_fn(|| {
                let mut one = [None];
                let _ = all.Next(&mut one, None);
                one[0].take()
            })
            .find(|item| {
                item.GetDisplayName(SIGDN_FILESYSPATH).is_ok_and(|text| {
                    let same = text.to_string().is_ok_and(|t| t.eq_ignore_ascii_case(now));
                    CoTaskMemFree(Some(text.0.cast()));
                    same
                })
            })
        };
        let found = found.expect("Windows no lo ve en su papelera");
        let name = unsafe { found.GetDisplayName(SIGDN_NORMALDISPLAY).unwrap().to_string().unwrap() };
        // Windows da aquí la ruta de antes.
        assert!(name == was || name == "cosas.de", "{name}");
        unsafe {
            let menu: IContextMenu = found.BindToHandler(None::<&IBindCtx>, &BHID_SFUIObject).unwrap();
            let holder = windows::Win32::UI::WindowsAndMessaging::CreatePopupMenu().unwrap();
            menu.QueryContextMenu(holder, 0, 1, 0x7FFF, CMF_NORMAL).ok().unwrap();
            let info = CMINVOKECOMMANDINFO { cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32, fMask: 0x400, lpVerb: windows::core::s!("undelete"), ..Default::default() };
            menu.InvokeCommand(&info).unwrap();
        }
        assert_eq!(fs::read(zone.join(r"cosas.de\a ñ.txt")).unwrap(), b"hola");
        assert!(long(now).symlink_metadata().is_err());
        forget(now);
        fs::remove_dir_all(zone).unwrap();
    }

    #[test]
    fn what_goes_to_the_bin_comes_back() {
        let zone = zone("volver");
        let was = plain(&zone.join("cosas.de"));
        let (steps, _) = recycle(std::slice::from_ref(&was));
        if let [Step::Binned { now, .. }] = steps.as_slice() {
            // Se ve en la papelera con su nombre y su sitio de antes.
            let row = list().into_iter().find(|r| r.path().eq_ignore_ascii_case(now)).unwrap();
            assert!(row.shown() == "cosas.de" && row.dir && row.size == Some(10) && row.was.as_deref() == Some(plain(&zone).as_str()));
            // Mientras tanto ha aparecido otra con su nombre: no se pisa.
            fs::create_dir(zone.join("cosas.de")).unwrap();
            assert!(restore(now, &was).is_err() && long(now).is_dir());
            fs::remove_dir(zone.join("cosas.de")).unwrap();
            restore(now, &was).unwrap();
            assert_eq!(fs::read(zone.join(r"cosas.de\dentro\b.txt")).unwrap(), "adiós".as_bytes());
            assert!(!card_of(&long(now)).unwrap().exists());
        }
        // Lo especial es cosa de Windows.
        fs::write(zone.join("fijo.txt"), "x").unwrap();
        let fixed = plain(&zone.join("fijo.txt"));
        unsafe { SetFileAttributesW(wide(&fixed).as_ptr(), FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_READONLY) };
        assert_eq!(recycle(&[fixed.clone(), "C:\\".into()]), (vec![], vec![fixed, "C:\\".into()]));
        assert_eq!(wipe(0, std::slice::from_ref(&zone)), Some(vec![]));
        assert!(!zone.exists());
    }

    #[test]
    fn wiping_never_leaves_the_chosen_folder() {
        use std::os::windows::fs::OpenOptionsExt;
        let zone = zone("enlace");
        let link = zone.join(r"cosas.de\enlace");
        fs::create_dir(zone.join("fuera")).unwrap();
        fs::write(zone.join(r"fuera\mio.txt"), "mío").unwrap();
        let made = std::process::Command::new("cmd").args(["/c", "mklink", "/J", &plain(&link), &plain(&zone.join("fuera"))]).output().unwrap();
        assert!(made.status.success());
        // Con uno abierto, se queda ese y se dice; lo de alrededor sí se va.
        let open = fs::OpenOptions::new().read(true).share_mode(0).open(zone.join(r"cosas.de\dentro\b.txt")).unwrap();
        assert_eq!(wipe(0, &[zone.join("cosas.de")]), Some(vec![zone.join("cosas.de")]));
        // Se sabe cuál es y quién lo tiene, también cuando iba a la papelera: entonces no se mueve nada.
        let mine = [plain(&zone.join("cosas.de"))];
        assert_eq!(wipe_all(0, &[zone.join("cosas.de")]).busy, [plain(&zone.join(r"cosas.de\dentro\b.txt"))]);
        assert_eq!(who_has(&[plain(&zone.join(r"cosas.de\dentro\b.txt"))]).len(), 1);
        let sent = recycle_all(0, &mine);
        assert!(sent.steps.is_empty() && (sent.busy.len() == 1 || !sent.left.is_empty()), "{:?}", sent.busy);
        assert!(zone.join(r"cosas.de\dentro\b.txt").exists() && !zone.join(r"cosas.de\a ñ.txt").exists());
        drop(open);
        assert_eq!(wipe(0, &[zone.join("cosas.de")]), Some(vec![]));
        assert_eq!(fs::read(zone.join(r"fuera\mio.txt")).unwrap(), "mío".as_bytes());
        fs::remove_dir_all(zone).unwrap();
    }

    /// Con una papelera de mentira: la de la persona no se toca.
    #[test]
    fn emptying_keeps_the_cards_of_what_stays() {
        use std::os::windows::fs::OpenOptionsExt;
        let bin = zone("vaciar");
        for name in ["AAAAAA", "BBBBBB.txt"] {
            fs::write(bin.join(format!("$R{name}")), "x").unwrap();
            fs::write(bin.join(format!("$I{name}")), card(r"C:\x", 5, 0)).unwrap();
        }
        fs::write(bin.join("$ICCCCCC"), card(r"C:\huérfana", 7, 0)).unwrap();
        fs::write(bin.join("desktop.ini"), "").unwrap();
        assert_eq!(taken(&bin), 10);
        let open = fs::OpenOptions::new().read(true).share_mode(0).open(bin.join("$RAAAAAA")).unwrap();
        assert_eq!(clear(0, std::slice::from_ref(&bin)), Some(1));
        assert!(bin.join("$IAAAAAA").exists() && !bin.join("$ICCCCCC").exists() && !bin.join("$RBBBBBB.txt").exists() && !bin.join("$IBBBBBB.txt").exists());
        drop(open);
        assert_eq!(clear(0, std::slice::from_ref(&bin)), Some(0));
        assert!(!bin.join("$IAAAAAA").exists() && bin.join("desktop.ini").exists());
        fs::remove_dir_all(bin).unwrap();
    }
}
