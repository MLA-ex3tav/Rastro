//! En qué se va el espacio de un disco, de una pasada: cada archivo cuenta en un solo sitio.

use std::{
    cmp::Reverse,
    collections::HashMap,
    fs,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::Path,
    ptr::null_mut,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};

use rayon::prelude::*;
use windows_sys::{
    Win32::{Foundation::*, Storage::FileSystem::*, UI::Shell::*},
    core::GUID,
};

use crate::{
    app::App,
    copy::{disk_of, long, plain, volume_of},
    folder::{self, wide},
    install, measure,
    style::text_of,
    window::known_folder,
};

mod load;
mod view;
pub use view::{open, takes};

/// El resumen de la última vez, por disco. Dentro de los ajustes, para que se vaya con ellos al desinstalar.
const MEMORY: &str = r"Software\Rastro\Disks";
/// Las demás carpetas grandes salen con su nombre; de aquí en adelante van juntas.
const NAMED: usize = 8;
/// Más adentro no hay ninguna carpeta con sitio propio.
const DEEPEST: usize = 9;

// El número se guarda: los nuevos, al final.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Folder,
    Apps,
    AppData,
    System,
    Documents,
    Pictures,
    Videos,
    Music,
    Downloads,
    Desktop,
    OneDrive,
    Temporary,
    Bin,
    People,
    Other,
    /// Lo que está usado y no se pudo ver.
    Closed,
    File,
}

const KINDS: [Kind; 17] = {
    use Kind::*;
    [Folder, Apps, AppData, System, Documents, Pictures, Videos, Music, Downloads, Desktop, OneDrive, Temporary, Bin, People, Other, Closed, File]
};

/// Una línea del resumen. Sin ruta no se puede entrar.
#[derive(Clone, PartialEq, Debug)]
pub struct Part {
    pub kind: Kind,
    pub path: String,
    pub size: u64,
}

pub struct Facts {
    pub label: String,
    pub system: String,
    pub total: u64,
    pub free: u64,
    grain: Grain,
}

/// Cómo reparte el sitio un disco.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Grain {
    /// Lo mínimo que da a un archivo.
    block: u64,
    /// Los que miden menos caben en el índice del propio disco.
    free_below: u64,
}

impl Grain {
    const USUAL: Grain = Grain { block: 4096, free_below: 700 };

    fn of(path: &Path) -> Grain {
        let (root, mut system) = (wide(&volume_of(path)), [0u16; 32]);
        let (mut sectors, mut bytes, mut free, mut all) = (0, 0, 0, 0);
        unsafe {
            if GetDiskFreeSpaceW(root.as_ptr(), &mut sectors, &mut bytes, &mut free, &mut all) == 0 || sectors == 0 || bytes == 0 {
                return Grain::USUAL;
            }
            GetVolumeInformationW(root.as_ptr(), null_mut(), 0, null_mut(), null_mut(), null_mut(), system.as_mut_ptr(), 32);
        }
        Grain { block: sectors as u64 * bytes as u64, free_below: if text_of(&system) == "NTFS" { 700 } else { 1 } }
    }
}

impl Facts {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.free)
    }

    fn of(root: &str) -> Facts {
        let path = wide(root);
        let (mut label, mut system) = ([0u16; 64], [0u16; 64]);
        let (mut free, mut total) = (0, 0);
        unsafe {
            GetVolumeInformationW(path.as_ptr(), label.as_mut_ptr(), 64, null_mut(), null_mut(), null_mut(), system.as_mut_ptr(), 64);
            // Lo libre de verdad: con cuotas, la persona puede tener menos.
            GetDiskFreeSpaceExW(path.as_ptr(), null_mut(), &mut total, &mut free);
        }
        Facts { label: text_of(&label), system: text_of(&system), total, free, grain: Grain::of(Path::new(root)) }
    }
}

struct Spot {
    kind: Kind,
    path: String,
    size: AtomicU64,
}

/// Dónde cuenta cada carpeta: manda la más concreta.
struct Plan {
    spots: Vec<Spot>,
    /// Ruta en minúsculas y su sitio en `spots`.
    places: HashMap<String, usize>,
    /// Aquí casi todo son otros nombres de archivos de Windows, ya contados.
    twice: Option<String>,
}

impl Plan {
    fn put(&mut self, kind: Kind, path: &str) {
        let key = path.to_lowercase();
        if !self.places.contains_key(&key) {
            self.places.insert(key, self.spots.len());
            self.spots.push(Spot { kind, path: path.to_owned(), size: AtomicU64::new(0) });
        }
    }

    fn of(root: &str) -> Plan {
        // El primero es la propia raíz.
        let mut plan = Plan { spots: vec![Spot { kind: Kind::Other, path: root.to_owned(), size: AtomicU64::new(0) }], places: HashMap::new(), twice: None };
        let here = |path: &str| path.len() > root.len() && path.to_lowercase().starts_with(&root.to_lowercase());
        let known = |id: &GUID| known_folder(id).filter(|p| here(p));
        let mut wanted = Vec::new();
        let mut add = |kind, path: Option<String>| wanted.extend(path.map(|p| (kind, p)));
        for id in [&FOLDERID_ProgramFilesX64, &FOLDERID_ProgramFilesX86, &FOLDERID_UserProgramFiles] {
            add(Kind::Apps, known(id));
        }
        if let Some(windows) = known(&FOLDERID_Windows) {
            add(Kind::Temporary, Some(format!(r"{windows}\Temp")));
            add(Kind::Temporary, Some(format!(r"{windows}\SoftwareDistribution\Download")));
            plan.twice = Some(format!(r"{windows}\WinSxS").to_lowercase());
            add(Kind::System, Some(windows));
        }
        for name in ["Recovery", "System Volume Information", "$WinREAgent"] {
            add(Kind::System, Some(format!("{root}{name}")));
        }
        add(Kind::Bin, Some(format!("{root}$Recycle.Bin")));
        for (kind, id) in [
            (Kind::Documents, &FOLDERID_Documents),
            (Kind::Pictures, &FOLDERID_Pictures),
            (Kind::Videos, &FOLDERID_Videos),
            (Kind::Music, &FOLDERID_Music),
            (Kind::Downloads, &FOLDERID_Downloads),
            (Kind::Desktop, &FOLDERID_Desktop),
            (Kind::AppData, &FOLDERID_ProgramData),
            (Kind::People, &FOLDERID_UserProfiles),
        ] {
            add(kind, known(id));
        }
        add(Kind::OneDrive, std::env::var("OneDrive").ok().filter(|p| here(p)));
        add(Kind::Temporary, known(&FOLDERID_LocalAppData).map(|p| format!(r"{p}\Temp")));
        let profile = known(&FOLDERID_Profile);
        add(Kind::AppData, profile.as_ref().map(|p| format!(r"{p}\AppData")));
        add(Kind::Other, profile.clone());
        wanted.into_iter().for_each(|(kind, path)| plan.put(kind, &path));
        // Cualquier otra carpeta de la raíz o de la persona, con su nombre.
        for base in [Some(root.to_owned()), profile].into_iter().flatten() {
            for row in folder::read(&base, true).unwrap_or_default().into_iter().filter(|r| r.dir) {
                plan.put(Kind::Folder, &row.path());
            }
        }
        plan
    }
}

/// Un disco que se está midiendo. La ventana mira cómo va; nadie la avisa.
pub struct Usage {
    pub root: String,
    pub facts: OnceLock<Facts>,
    pub files: AtomicUsize,
    pub done: OnceLock<Duration>,
    pub stop: AtomicBool,
    plan: OnceLock<Plan>,
}

/// Lo que ocupa de verdad: por bloques, y menos si está comprimido o tiene huecos.
fn room(path: &Path, attributes: u32, size: u64, grain: Grain) -> u64 {
    if attributes & (FILE_ATTRIBUTE_COMPRESSED | FILE_ATTRIBUTE_SPARSE_FILE) != 0 {
        let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut high = 0;
        let low = unsafe { GetCompressedFileSizeW(name.as_ptr(), &mut high) };
        if low != INVALID_FILE_SIZE || unsafe { GetLastError() } == 0 {
            return (high as u64) << 32 | low as u64;
        }
    }
    if size < grain.free_below { 0 } else { size.next_multiple_of(grain.block) }
}

/// Si es su único nombre. Lo que no se deja mirar no se cuenta: saldrá como no medido.
fn only_name(path: &Path) -> bool {
    let flags = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
    let Ok(file) = fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).share_mode(7).custom_flags(flags).open(path) else { return false };
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) != 0 && info.nNumberOfLinks == 1 }
}

impl Usage {
    pub fn start(app: &'static App, root: &str) -> Arc<Usage> {
        let usage = Arc::new(Usage::new(root));
        let work = usage.clone();
        thread::spawn(move || {
            work.run(app.known());
            if work.done.get().is_some() {
                work.remember();
                if let Some(file) = measure::memory() {
                    measure::write_down(app.known(), &file);
                }
            }
        });
        usage
    }

    fn new(root: &str) -> Usage {
        Usage { root: root.to_owned(), facts: OnceLock::new(), files: AtomicUsize::new(0), done: OnceLock::new(), stop: AtomicBool::new(false), plan: OnceLock::new() }
    }

    fn run(&self, known: &measure::Known) {
        let start = Instant::now();
        let _ = self.facts.set(Facts::of(&self.root));
        let plan = self.plan.get_or_init(|| Plan::of(&self.root));
        let root = long(&self.root);
        let hands = if disk_of(&root).solid { thread::available_parallelism().map_or(8, |n| n.get().clamp(4, 16)) } else { 3 };
        let pool = rayon::ThreadPoolBuilder::new().num_threads(hands).build().unwrap();
        pool.install(|| self.walk(plan, known, &root, 0, 0, false));
        if !self.stop.load(Relaxed) {
            let _ = self.done.set(start.elapsed());
        }
    }

    /// Reparte lo que hay en una carpeta. Devuelve lo que miden sus archivos, como en «Ver qué ocupa espacio».
    fn walk(&self, plan: &Plan, known: &measure::Known, folder: &Path, depth: usize, spot: usize, twice: bool) -> u64 {
        if self.stop.load(Relaxed) {
            return 0;
        }
        let grain = self.facts.get().map_or(Grain::USUAL, |f| f.grain);
        let (mut plain_size, mut taken, mut system, mut count, mut inside) = (0, 0, 0, 0, Vec::new());
        for item in fs::read_dir(folder).into_iter().flatten().flatten() {
            let Ok(meta) = item.metadata() else { continue };
            if meta.is_dir() {
                inside.push(item.path());
            } else if !meta.is_symlink() && !measure::elsewhere(meta.file_attributes()) {
                count += 1;
                plain_size += meta.file_size();
                let path = item.path();
                if twice && !only_name(&path) {
                    continue;
                }
                let room = room(&path, meta.file_attributes(), meta.file_size(), grain);
                // La memoria virtual y la hibernación, sueltas en la raíz.
                if depth == 0 && meta.file_attributes() & FILE_ATTRIBUTE_SYSTEM != 0 { system += room } else { taken += room }
            }
        }
        self.files.fetch_add(count, Relaxed);
        plan.spots[spot].size.fetch_add(taken, Relaxed);
        if system > 0 {
            let at = plan.spots.iter().position(|s| s.kind == Kind::System).unwrap_or(spot);
            plan.spots[at].size.fetch_add(system, Relaxed);
        }
        let deeper = |path: &std::path::PathBuf| {
            let (mut spot, mut twice) = (spot, twice);
            if depth < DEEPEST {
                let key = plain(path).to_lowercase();
                spot = plan.places.get(&key).copied().unwrap_or(spot);
                twice |= plan.twice.as_ref() == Some(&key);
            }
            self.walk(plan, known, path, depth + 1, spot, twice)
        };
        let total = plain_size + inside.par_iter().map(deeper).sum::<u64>();
        if depth > 0 && !self.stop.load(Relaxed) {
            measure::keep(known, folder, total);
        }
        total
    }

    /// El resumen hasta ahora, de mayor a menor. El de la vez anterior si este aún no está.
    pub fn parts(&self, before: &[Part]) -> Vec<Part> {
        let done = self.done.get().is_some();
        if !done && !before.is_empty() {
            return before.to_vec();
        }
        let Some(plan) = self.plan.get() else { return vec![] };
        let mut all: Vec<Part> = plan.spots.iter().map(|s| Part { kind: s.kind, path: s.path.clone(), size: s.size.load(Relaxed) }).filter(|p| p.size > 0).collect();
        all.sort_by_key(|p| Reverse(p.size));
        let mut out: Vec<Part> = Vec::new();
        let mut named = 0;
        for mut part in all {
            if part.kind == Kind::Folder {
                named += 1;
                if named <= NAMED {
                    out.push(part);
                    continue;
                }
                part.kind = Kind::Other;
            }
            if part.kind == Kind::Other {
                part.path = self.root.clone();
            }
            // Se entra en la mayor de las que van juntas.
            match out.iter_mut().find(|p| p.kind == part.kind) {
                Some(had) => had.size += part.size,
                None => out.push(part),
            }
        }
        if done {
            let seen: u64 = out.iter().map(|p| p.size).sum();
            let left = self.facts.get().map_or(0, |f| f.used().saturating_sub(seen));
            if left > 0 {
                out.push(Part { kind: Kind::Closed, path: String::new(), size: left });
            }
        }
        out.sort_by_key(|p| Reverse(p.size));
        out
    }

    fn remember(&self) {
        let text: Vec<String> = self.parts(&[]).iter().map(|p| format!("{}|{}|{}", p.kind as u8, p.size, p.path)).collect();
        let _ = install::write_text(MEMORY, &self.root[..2], &text.join("\n"));
    }
}

/// El resumen de la última vez, para enseñar algo desde el principio.
pub fn before(root: &str) -> Vec<Part> {
    parse(&install::read_text(MEMORY, &root[..2]).unwrap_or_default())
}

fn parse(text: &str) -> Vec<Part> {
    let line = |line: &str| {
        let mut words = line.splitn(3, '|');
        let kind = *KINDS.get(words.next()?.parse::<usize>().ok()?)?;
        Some(Part { kind, size: words.next()?.parse().ok()?, path: words.next()?.to_owned() })
    };
    text.lines().filter_map(line).collect()
}

/// Los discos de este equipo que se pueden medir. En la red o en un CD, las propiedades son las de Windows.
pub fn handles(path: &str) -> bool {
    matches!(path.as_bytes(), [letter, b':', b'\\'] if letter.is_ascii_alphabetic()) && matches!(unsafe { GetDriveTypeW(wide(path).as_ptr()) }, 2 | 3)
}

/// Cambia el nombre de un disco ("C:"). Devuelve el error de Windows, o 0.
pub fn set_label(drive: &str, name: &str) -> i32 {
    if !handles(&format!("{drive}\\")) {
        return ERROR_INVALID_PARAMETER as i32;
    }
    match unsafe { SetVolumeLabelW(wide(&format!("{drive}\\")).as_ptr(), wide(name).as_ptr()) } {
        0 => unsafe { GetLastError() as i32 },
        _ => 0,
    }
}

/// Lo mismo, pidiendo permiso de administrador si hace falta: en los discos fijos, siempre.
fn rename(drive: &str, name: &str) -> i32 {
    // Ninguna de las dos vale en un nombre de disco, y las comillas partirían la orden.
    if name.contains(['"', '\\']) {
        return ERROR_INVALID_NAME as i32;
    }
    match set_label(drive, name) {
        code if code == ERROR_ACCESS_DENIED as i32 => {
            let Ok(exe) = std::env::current_exe() else { return code };
            install::run_elevated(&exe, &format!("--label {drive} \"{name}\"")).unwrap_or_else(|e| e.raw_os_error().unwrap_or(code))
        }
        code => code,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_file_counts_once_and_in_its_place() {
        let root = std::env::temp_dir().join(format!("rastro-disco-{}", std::process::id()));
        let put = |name: &str, size: usize| {
            fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
            fs::write(root.join(name), vec![1; size]).unwrap();
        };
        put(r"docs\a.bin", 8192);
        put(r"docs\fotos\b.bin", 4096);
        put(r"juegos\c.bin", 5000);
        put(r"win\sxs\d.bin", 4096);
        put("suelto.bin", 4096);
        fs::hard_link(root.join(r"win\sxs\d.bin"), root.join(r"win\d.bin")).unwrap();
        let base = format!("{}\\", root.to_string_lossy());
        let mut plan = Plan { spots: vec![Spot { kind: Kind::Other, path: base.clone(), size: AtomicU64::new(0) }], places: HashMap::new(), twice: Some(format!(r"{base}win\sxs").to_lowercase()) };
        for (kind, name) in [(Kind::Documents, "docs"), (Kind::Pictures, r"docs\fotos"), (Kind::Folder, "juegos"), (Kind::System, "win")] {
            plan.put(kind, &format!("{base}{name}"));
        }
        let usage = Usage::new(&base);
        let _ = usage.plan.set(plan);
        let known = measure::Known::default();
        let total = usage.walk(usage.plan.get().unwrap(), &known, &long(&root.to_string_lossy()), 0, 0, false);
        assert_eq!(total, 8192 + 4096 + 5000 + 4096 * 3);
        let _ = usage.facts.set(Facts { label: String::new(), system: String::new(), total: 100_000, free: 60_000, grain: Grain::USUAL });
        let _ = usage.done.set(Duration::ZERO);
        let parts = usage.parts(&[]);
        let size = |kind| parts.iter().find(|p| p.kind == kind).map(|p| p.size);
        assert_eq!([Kind::Documents, Kind::Pictures, Kind::Folder, Kind::System, Kind::Other].map(size), [8192, 4096, 8192, 4096, 4096].map(Some));
        // Con lo que no se pudo ver, cuadra con lo usado.
        assert_eq!(parts.iter().map(|p| p.size).sum::<u64>(), 40_000);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_summary_survives_being_written() {
        let parts = parse("0|5|C:\\Juegos\n15|7|\n99|1|x\nroto");
        assert_eq!(parts, [Part { kind: Kind::Folder, path: r"C:\Juegos".into(), size: 5 }, Part { kind: Kind::Closed, path: String::new(), size: 7 }]);
        assert!(KINDS.iter().enumerate().all(|(i, k)| *k as usize == i));
        assert!(handles("C:\\") && !handles("C:\\Windows") && !handles(r"\\a"));
    }

    /// `cargo test --release whole_disk -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn whole_disk() {
        let usage = Usage::new("C:\\");
        usage.run(&measure::Known::default());
        println!("{:?}, {} archivos", usage.done.get().unwrap(), usage.files.load(Relaxed));
        for part in usage.parts(&[]) {
            println!("{:>10} {:?} {}", crate::style::short_size(part.size), part.kind, part.path);
        }
    }
}
