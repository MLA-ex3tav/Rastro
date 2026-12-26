//! Borrar deprisa. A la papelera va cada cosa entera, con un solo cambio de nombre y la misma ficha que deja Windows, que
//! así puede devolverla. Para siempre, repartido entre varios hilos. Lo que se salga de lo normal lo hace Windows.

use std::{
    ffi::c_void,
    fs, io,
    os::windows::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use rayon::prelude::*;
use windows::{
    Win32::{
        Foundation::HWND,
        System::Com::{CLSCTX_ALL, CoCreateInstance},
        UI::Shell::{IProgressDialog, PROGDLG_AUTOTIME, PROGDLG_NORMAL},
    },
    core::{GUID, HSTRING},
};
use windows_sys::{Win32::{
    Foundation::CloseHandle,
    Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser},
    Storage::FileSystem::*,
    System::{
        LibraryLoader::{GetModuleHandleW, GetProcAddress},
        Registry::*,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
    UI::Shell::{SHCNE_DELETE, SHCNE_RMDIR, SHCNF_PATHW, SHChangeNotify},
}, w};

use crate::{
    copy::{self, disk_of, long, plain},
    folder::wide,
    measure::elsewhere,
    style::{short_size, text_of, thousands},
    undo::{Step, recycles},
};

const POLICIES: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
const BINS: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume";
/// Segundos entre 1601, donde empiezan las fechas de Windows, y 1970.
const EPOCH: u64 = 11_644_473_600;
/// Lo que se haga antes de esto no necesita ventana.
pub const PATIENCE: Duration = Duration::from_millis(700);

/// `CLSID_ProgressDialog`.
const DIALOG: GUID = GUID::from_u128(0xF8383852_FCD3_11D1_A6B9_006097DF5BD4);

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

/// Lo que cabe en la papelera de un disco. Nada si está apagada o no se sabe.
fn room_in(root: &str) -> Option<u64> {
    let mut volume = [0u16; 64];
    if unsafe { GetVolumeNameForVolumeMountPointW(wide(root).as_ptr(), volume.as_mut_ptr(), 64) } == 0 {
        return None;
    }
    let volume = text_of(&volume);
    let key = format!(r"{BINS}\{}", &volume[volume.find('{')?..=volume.find('}')?]);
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

fn size_in(card: &[u8]) -> u64 {
    card.get(8..16).map_or(0, |b| u64::from_le_bytes(b.try_into().unwrap()))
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

/// Lo que mide, o nada si dentro hay algo que solo está en la nube: Windows avisa antes de quitarlo.
fn weigh(path: &Path, meta: &fs::Metadata) -> Option<u64> {
    if elsewhere(meta.file_attributes()) {
        return None;
    }
    if meta.is_symlink() || !meta.is_dir() {
        return Some(meta.file_size());
    }
    let inside: Vec<_> = fs::read_dir(path).ok()?.flatten().collect();
    inside.par_iter().map(|item| weigh(&item.path(), &item.metadata().ok()?)).sum()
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
    let path = wide(path);
    unsafe { SHChangeNotify(if dir { SHCNE_RMDIR } else { SHCNE_DELETE } as i32, SHCNF_PATHW, path.as_ptr().cast::<c_void>(), null()) };
}

/// Manda a la papelera lo que pueda de golpe. Devuelve cómo deshacerlo y lo que le queda a Windows.
pub fn recycle(paths: &[String]) -> (Vec<Step>, Vec<String>) {
    let (mut steps, mut left) = (Vec::new(), Vec::new());
    if managed() {
        return (steps, paths.to_vec());
    }
    // Lo elegido viene de una carpeta, así que casi siempre es un solo disco.
    let mut bins: Vec<(String, Option<(PathBuf, u64)>)> = Vec::new();
    let mut seed = now() ^ (std::process::id() as u64) << 32;
    for path in paths {
        let done = (|| {
            let root = format!("{}\\", path.get(..2).filter(|_| recycles(path))?).to_uppercase();
            let bin = match bins.iter().position(|b| b.0 == root) {
                Some(at) => at,
                None => {
                    let bin = bin_of(&root).zip(room_in(&root)).map(|(bin, room)| (room.saturating_sub(taken(&bin)), bin)).map(|(room, bin)| (bin, room));
                    bins.push((root.clone(), bin));
                    bins.len() - 1
                }
            };
            let (bin, room) = bins[bin].1.as_mut()?;
            let from = long(path);
            let meta = from.symlink_metadata().ok()?;
            // Las carpetas especiales de Windows llevan alguna de estas marcas, y él sabe qué avisar.
            let special = meta.file_attributes() & (FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_REPARSE_POINT) != 0;
            let inside_bin = path.get(3..).is_some_and(|p| p.to_lowercase().starts_with("$recycle.bin"));
            if special || inside_bin || path.len() < 4 || path.encode_utf16().count() >= 259 || copy::volume_of(from.parent()?) != root.to_lowercase() {
                return None;
            }
            // Si no cabe, Windows tira lo más antiguo o pregunta.
            let size = weigh(&from, &meta).filter(|size| *size <= *room)?;
            let tail = from.extension().map_or(String::new(), |e| format!(".{}", e.to_string_lossy()));
            let (card_file, thing) = free_name(bin, &tail, &mut seed);
            // Primero la ficha: si se corta en medio, sobra una ficha y no se pierde nada.
            let moved = fs::write(&card_file, card(path, size, now())).and_then(|()| copy::rename(&from, &thing, false));
            if moved.is_err() {
                let _ = fs::remove_file(&card_file);
                return None;
            }
            *room -= size;
            tell_windows(path, meta.is_dir());
            Some(Step::Binned { now: plain(&thing), was: path.clone() })
        })();
        match done {
            Some(step) => steps.push(step),
            None => left.push(path.clone()),
        }
    }
    if !steps.is_empty() {
        update_icon();
    }
    (steps, left)
}

/// Devuelve algo a su sitio. No si allí ya hay otra cosa.
pub fn restore(now: &str, was: &str) -> io::Result<()> {
    let (from, to) = (long(now), long(was));
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent)?;
    }
    copy::rename(&from, &to, false)?;
    forget(now);
    Ok(())
}

/// Quita la ficha de lo que ya no está en la papelera.
pub fn forget(now: &str) {
    let thing = long(now);
    if thing.symlink_metadata().is_err()
        && let Some(card) = card_of(&thing)
    {
        let _ = fs::remove_file(card);
        update_icon();
    }
}

#[derive(Default)]
struct Wipe {
    stop: AtomicBool,
    all: AtomicUsize,
    done: AtomicUsize,
    now: Mutex<String>,
}

impl Wipe {
    fn count(&self, path: &Path, dir: bool) {
        self.all.fetch_add(1, Relaxed);
        if dir && !self.stop.load(Relaxed) {
            let inside: Vec<_> = fs::read_dir(path).into_iter().flatten().flatten().collect();
            // Un enlace a otra carpeta no es una carpeta: aquí nunca se sale de lo elegido.
            inside.par_iter().for_each(|item| self.count(&item.path(), item.file_type().is_ok_and(|t| t.is_dir())));
        }
    }

    /// Dice si ya no está.
    fn erase(&self, path: &Path) -> bool {
        if self.stop.load(Relaxed) {
            return false;
        }
        let meta = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(error) => return error.kind() == io::ErrorKind::NotFound,
        };
        let folder = meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0;
        if meta.is_dir() {
            if let Ok(mut now) = self.now.try_lock() {
                *now = plain(path);
            }
            let inside: Vec<_> = fs::read_dir(path).into_iter().flatten().flatten().collect();
            if !inside.par_iter().map(|item| self.erase(&item.path())).reduce(|| true, |a, b| a & b) {
                return false;
            }
        }
        let remove = || if folder { fs::remove_dir(path) } else { fs::remove_file(path) };
        let gone = match remove() {
            Err(_) if meta.file_attributes() & FILE_ATTRIBUTE_READONLY != 0 => {
                let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
                unsafe { SetFileAttributesW(name.as_ptr(), meta.file_attributes() & !FILE_ATTRIBUTE_READONLY) };
                let again = remove();
                if again.is_err() {
                    // Como estaba.
                    unsafe { SetFileAttributesW(name.as_ptr(), meta.file_attributes()) };
                }
                again
            }
            done => done,
        };
        self.done.fetch_add(1, Relaxed);
        gone.is_ok() || gone.is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
    }
}

/// La ventana de avance de Windows, solo si tarda.
pub fn show(window: isize, title: &str) -> Option<IProgressDialog> {
    unsafe {
        let dialog: IProgressDialog = CoCreateInstance(&DIALOG, None, CLSCTX_ALL).ok()?;
        dialog.SetTitle(&HSTRING::from(title)).ok()?;
        dialog.StartProgressDialog(Some(HWND(window as _)), None, PROGDLG_NORMAL | PROGDLG_AUTOTIME, None).ok()?;
        Some(dialog)
    }
}

/// Pone por dónde va. Devuelve `false` si la persona lo ha cancelado.
pub fn progress(dialog: &IProgressDialog, count: &str, now: &str, done: u64, all: u64) -> bool {
    unsafe {
        let _ = dialog.SetLine(1, &HSTRING::from(count), false, None);
        let _ = dialog.SetLine(2, &HSTRING::from(now), true, None);
        let _ = dialog.SetProgress64(done, all.max(1));
        !dialog.HasUserCancelled().as_bool()
    }
}

pub fn hide(dialog: &IProgressDialog) {
    let _ = unsafe { dialog.StopProgressDialog() };
}

/// Borra para siempre. Quien llama ya ha preguntado. Devuelve lo que no se dejó, o nada si la persona lo paró.
pub fn wipe(window: isize, paths: &[PathBuf]) -> Option<Vec<PathBuf>> {
    let Some(first) = paths.first() else { return Some(vec![]) };
    let work = Wipe::default();
    let hands = if disk_of(first).solid { 8 } else { 4 };
    let pool = rayon::ThreadPoolBuilder::new().num_threads(hands).build().unwrap();
    let (over_tx, over_rx) = mpsc::channel::<()>();
    let left = thread::scope(|scope| {
        let hand = scope.spawn(|| {
            let _over = over_tx;
            pool.install(|| {
                paths.par_iter().for_each(|p| work.count(p, p.symlink_metadata().is_ok_and(|m| m.is_dir())));
                paths.par_iter().filter(|p| !work.erase(p)).cloned().collect::<Vec<_>>()
            })
        });
        let (start, mut dialog, mut tried) = (Instant::now(), None, false);
        while matches!(over_rx.recv_timeout(Duration::from_millis(100)), Err(mpsc::RecvTimeoutError::Timeout)) {
            if !tried && start.elapsed() > PATIENCE {
                (dialog, tried) = (show(window, t!("Eliminando", "Deleting")), true);
            }
            let Some(dialog) = &dialog else { continue };
            let (done, all) = (work.done.load(Relaxed), work.all.load(Relaxed));
            let count = tf!("{done} de {all} elementos", "{done} of {all} items", done = thousands(done), all = thousands(all));
            if !progress(dialog, &count, &work.now.lock().unwrap(), done as u64, all as u64) {
                work.stop.store(true, Relaxed);
            }
        }
        if let Some(dialog) = dialog {
            hide(&dialog);
        }
        hand.join().unwrap()
    });
    (!work.stop.load(Relaxed)).then_some(left)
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
        let mut rights = fs::metadata(zone.join("fijo.txt")).unwrap().permissions();
        rights.set_readonly(true);
        fs::set_permissions(zone.join("fijo.txt"), rights).unwrap();
        let fixed = plain(&zone.join("fijo.txt"));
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
