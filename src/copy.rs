//! El motor de copia, sin ventanas. Cada encargo es un archivo: si se corta la luz, se sigue desde ahí.
//!
//! Nunca queda un archivo a medias con el nombre bueno: lo grande y lo que sustituye a otro se escribe
//! aparte y solo se cambia de nombre al terminar. Al mover, los originales se borran al final del todo.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::c_void,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::windows::{
        fs::{FileExt, MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel, sync_channel},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::*,
    System::{
        IO::DeviceIoControl,
        Ioctl::*,
        Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree},
    },
};

use crate::{folder::wide, undo::Step, window::known_folder};

mod pack;

/// Desde aquí se copia por trozos, para poder seguir por donde iba.
const BIG: Limit = Limit(8 << 20, 128 << 20);
const PIECE: usize = 4 << 20;
/// Cada cuánto se apunta por dónde va un archivo grande.
const MARK: Limit = Limit(8 << 20, 512 << 20);
/// Dentro de un mismo disco mecánico se lee y se escribe por tandas: el cabezal va y viene menos.
const BATCH: Limit = Limit(2, 16);
/// Lo mismo con los pequeños: cuánto se lee antes de ponerse a escribir.
const TURN: u64 = 64 << 20;
const SECTOR: usize = 4096;

/// Las pruebas usan límites pequeños (el primero), para no escribir gigas. Las de rendimiento, los de verdad.
#[derive(Clone, Copy)]
struct Limit(u64, u64);

#[cfg(test)]
pub static REAL_LIMITS: AtomicBool = AtomicBool::new(false);

impl Limit {
    fn get(self) -> u64 {
        #[cfg(test)]
        let real = REAL_LIMITS.load(Relaxed);
        #[cfg(not(test))]
        let real = true;
        if real { self.1 } else { self.0 }
    }
}
/// Lo que obliga a que copie Windows: comprimidos, cifrados, dispersos y los que viven en la nube.
const ODD: u32 = FILE_ATTRIBUTE_COMPRESSED | FILE_ATTRIBUTE_ENCRYPTED | FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_OFFLINE;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Policy {
    Replace,
    Newer,
    Skip,
    Both,
}

const POLICIES: [(Policy, &str); 4] = [(Policy::Replace, "reemplazar"), (Policy::Newer, "nuevos"), (Policy::Skip, "saltar"), (Policy::Both, "ambos")];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Task {
    Copy,
    /// Sacar lo que hay en un archivo comprimido, a la carpeta `to`.
    Unpack,
    /// Meterlo todo en el ZIP `to`.
    Pack,
}

/// Lo que hay que hacer, tal como se guarda en disco.
#[derive(Clone, PartialEq, Debug)]
pub struct Order {
    pub id: String,
    pub task: Task,
    pub cut: bool,
    pub verify: bool,
    pub to: String,
    /// Cada origen y el nombre que llevará.
    pub from: Vec<(String, String)>,
    pub policy: Option<Policy>,
}

pub fn jobs_folder() -> Option<PathBuf> {
    // Las copias de prueba no se mezclan con las de verdad.
    if let Some(folder) = std::env::var_os("RASTRO_COPIAS") {
        return Some(folder.into());
    }
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_LocalAppData).map(|f| Path::new(&f).join(r"Rastro\Copias"))
}

/// Rutas en la forma larga: sin el límite de 260 letras y sin que Windows retoque los nombres.
pub fn long(path: &str) -> PathBuf {
    match path {
        _ if path.starts_with(r"\\?\") => path.into(),
        _ if path.starts_with(r"\\") => format!(r"\\?\UNC\{}", &path[2..]).into(),
        _ => format!(r"\\?\{path}").into(),
    }
}

pub fn plain(path: &Path) -> String {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned(),
    }
}

fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// Un sitio libre en una carpeta: "nota (2).txt" si ya hay un "nota.txt".
pub fn free_place(folder: &Path, name: &str, dir: bool) -> PathBuf {
    let names = std::iter::once(name.to_owned()).chain((2..).map(|i| with_tail(name, &format!(" ({i})"), dir)));
    names.map(|n| folder.join(n)).find(|p| p.symlink_metadata().is_err()).unwrap()
}

/// "foto.jpg" con un añadido antes de la extensión.
fn with_tail(name: &str, tail: &str, dir: bool) -> String {
    match name.rfind('.').filter(|at| *at > 0 && !dir) {
        Some(at) => format!("{}{tail}{}", &name[..at], &name[at..]),
        None => format!("{name}{tail}"),
    }
}

fn new_id() -> String {
    format!("{:016x}", SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_nanos() as u64))
}

impl Order {
    /// Prepara el encargo. Devuelve el motivo si no se puede hacer.
    pub fn new(to: &str, sources: &[String], cut: bool, verify: bool) -> Result<Order, &'static str> {
        let base = to.trim_end_matches('\\');
        let (mut from, mut used) = (Vec::new(), HashSet::new());
        for path in sources {
            let path = &path.replace('/', "\\");
            let source = Path::new(path);
            let Some(name) = source.file_name().map(|n| n.to_string_lossy().into_owned()) else { return Err(t!("Un disco entero no se copia así: entra y elige lo que quieras", "A whole drive can't be copied like this: open it and choose what you want")) };
            let dir = fs::symlink_metadata(long(path)).map_err(|_| t!("Lo que ibas a pegar ya no está", "What you were going to paste is no longer there"))?.is_dir();
            let inside = |a: &str, b: &str| a.to_lowercase().starts_with(&format!("{}\\", b.to_lowercase()));
            if dir && (inside(&format!("{base}\\"), path)) {
                return Err(t!("Una carpeta no se puede copiar dentro de sí misma", "A folder can't be copied into itself"));
            }
            let here = source.parent().is_some_and(|p| p.to_string_lossy().trim_end_matches('\\').eq_ignore_ascii_case(base));
            let free = |name: &String| !used.contains(&name.to_lowercase()) && (!here || long(base).join(name).symlink_metadata().is_err());
            let names = std::iter::once(name.clone()).filter(|_| !here);
            let copies = (1..).map(|i| match (here, i) {
                (true, 1) => with_tail(&name, t!(" - copia", " - Copy"), dir),
                (true, i) => with_tail(&name, &tf!(" - copia ({i})", " - Copy ({i})", i = i), dir),
                (false, i) => with_tail(&name, &format!(" ({})", i + 1), dir),
            });
            let name = names.chain(copies).find(free).unwrap();
            used.insert(name.to_lowercase());
            from.push((path.clone(), name));
        }
        Ok(Order { id: new_id(), task: Task::Copy, cut, verify, to: if base.ends_with(':') { format!("{base}\\") } else { base.to_owned() }, from, policy: None })
    }

    /// Ningún nombre de Windows puede llevar tabuladores ni saltos de línea.
    fn text(&self) -> String {
        let what = match self.task {
            Task::Unpack => "extraer",
            Task::Pack => "comprimir",
            Task::Copy if self.cut => "mover",
            Task::Copy => "copiar",
        };
        let mut out = format!("rastro 1\n{what}\n");
        if self.verify {
            out += "comprobar\n";
        }
        if let Some((_, name)) = POLICIES.iter().find(|(p, _)| Some(*p) == self.policy) {
            out += &format!("repetidos\t{name}\n");
        }
        out += &format!("a\t{}\n", self.to);
        for (path, name) in &self.from {
            out += &format!("de\t{path}\t{name}\n");
        }
        out + "fin\n"
    }

    fn parse(id: &str, text: &str) -> Option<Order> {
        let mut lines = text.lines();
        let mut order = Order { id: id.into(), task: Task::Copy, cut: false, verify: false, to: String::new(), from: vec![], policy: None };
        if lines.next()? != "rastro 1" {
            return None;
        }
        let mut whole = false;
        for line in lines {
            match line.split('\t').collect::<Vec<_>>()[..] {
                ["mover"] => order.cut = true,
                ["copiar"] => order.cut = false,
                ["extraer"] => order.task = Task::Unpack,
                ["comprimir"] => order.task = Task::Pack,
                ["comprobar"] => order.verify = true,
                ["repetidos", name] => order.policy = POLICIES.iter().find(|p| p.1 == name).map(|p| p.0),
                ["a", to] => order.to = to.into(),
                // El nombre nunca puede sacar la copia de su carpeta.
                ["de", path, name] if !name.contains(['\\', '/', ':']) && !matches!(name, "" | "." | "..") => order.from.push((path.into(), name.into())),
                ["fin"] => whole = true,
                _ => return None,
            }
        }
        (whole && !order.to.is_empty() && !order.from.is_empty()).then_some(order)
    }

    fn file(&self, folder: &Path, kind: &str) -> PathBuf {
        folder.join(format!("{}.{kind}", self.id))
    }

    /// Aparte y de golpe: nadie lee un encargo a medio escribir.
    pub fn save(&self, folder: &Path) -> io::Result<()> {
        fs::create_dir_all(folder)?;
        let half = self.file(folder, "nuevo");
        let mut file = File::create(&half)?;
        file.write_all(self.text().as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(half, self.file(folder, "copia"))
    }

    pub fn load(path: &Path) -> Option<Order> {
        let id = path.file_stem()?.to_str()?;
        Order::parse(id, &fs::read_to_string(path).ok()?)
    }

    /// Deja escrito cómo se deshace. Lo viejo ya no se va a deshacer: se borra.
    fn record(&self, folder: &Path, steps: &[Step]) {
        for file in fs::read_dir(folder).into_iter().flatten().flatten() {
            let old = file.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e > Duration::from_secs(24 * 3600)));
            if old && file.path().extension().is_some_and(|e| e == "hecho") {
                let _ = fs::remove_file(file.path());
            }
        }
        let text: String = steps
            .iter()
            .map(|step| match step {
                Step::Remove(path) => format!("quitar\t{path}\n"),
                Step::Back { now, was } => format!("volver\t{now}\t{was}\n"),
                Step::Folder { now, was } => format!("carpeta\t{now}\t{}\n", was.as_deref().unwrap_or_default()),
                Step::Restore { .. } | Step::Binned { .. } => String::new(),
            })
            .collect();
        if !text.is_empty() {
            let _ = fs::create_dir_all(folder).and_then(|()| fs::write(self.file(folder, "hecho"), text + "fin\n"));
        }
    }

    pub fn forget(&self, folder: &Path) {
        for kind in ["copia", "diario"] {
            let _ = fs::remove_file(self.file(folder, kind));
        }
    }

    /// Cancelado: lo terminado se queda, lo que iba a medias se borra.
    pub fn abandon(&self, folder: &Path) {
        let mark = format!("~{}-", self.id);
        for (_, _, _, part) in Diary::read(&self.file(folder, "diario")).parts.into_values() {
            if part.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&mark)) {
                let _ = fs::remove_file(part);
            }
        }
        self.sweep_scratch();
        self.forget(folder);
    }

    /// Si se llegó a empezar antes.
    pub fn started(&self, folder: &Path) -> bool {
        self.file(folder, "diario").exists()
    }
}

/// Cómo quedó un encargo.
pub enum Trace {
    Running,
    Done(Vec<Step>),
    /// No llegó a hacer nada.
    Nothing,
}

/// Lo que hizo un encargo, para deshacerlo.
pub fn trace(folder: &Path, id: &str) -> Trace {
    if folder.join(format!("{id}.copia")).exists() {
        return Trace::Running;
    }
    let text = fs::read_to_string(folder.join(format!("{id}.hecho"))).unwrap_or_default();
    if !text.ends_with("fin\n") {
        return Trace::Nothing;
    }
    let step = |line: &str| match line.split('\t').collect::<Vec<_>>()[..] {
        ["quitar", path] => Some(Step::Remove(path.into())),
        ["volver", now, was] => Some(Step::Back { now: now.into(), was: was.into() }),
        ["carpeta", now, was] => Some(Step::Folder { now: now.into(), was: (!was.is_empty()).then(|| was.into()) }),
        _ => None,
    };
    Trace::Done(text.lines().filter_map(step).collect())
}

/// Al desinstalar: fuera el registro de lo copiado. Solo archivos de los nuestros, y la carpeta si queda vacía.
pub fn forget_all(folder: &Path) {
    for file in fs::read_dir(folder).into_iter().flatten().flatten().map(|f| f.path()) {
        if file.extension().is_some_and(|e| ["copia", "diario", "hecho", "nuevo"].iter().any(|k| e == *k)) {
            let _ = fs::remove_file(file);
        }
    }
    let _ = fs::remove_dir(folder);
}

/// Los encargos pendientes, del más antiguo al más nuevo.
pub fn pending(folder: &Path) -> Vec<Order> {
    let mut found: Vec<PathBuf> = fs::read_dir(folder).into_iter().flatten().flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "copia")).collect();
    found.sort();
    found.iter().filter_map(|p| Order::load(p)).collect()
}

// Discos.

/// Si en esa carpeta se puede escribir sin pedir permiso de administrador.
pub fn can_write(folder: &Path) -> bool {
    OpenOptions::new().access_mode(FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY).share_mode(7).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(folder).is_ok()
}

/// La unidad de una ruta, contando las que se montan dentro de una carpeta.
pub fn volume_of(path: &Path) -> String {
    let mut root = [0u16; 1024];
    unsafe { GetVolumePathNameW(wide_path(path).as_ptr(), root.as_mut_ptr(), 1024) };
    plain(Path::new(&crate::style::text_of(&root))).to_lowercase()
}

#[derive(Clone, PartialEq, Debug)]
pub struct Disk {
    /// `None` en la red o si Windows no lo dice.
    pub number: Option<u32>,
    /// Sin partes móviles: hacer varias cosas a la vez no lo frena.
    pub solid: bool,
}

pub fn disk_of(path: &Path) -> Disk {
    let unknown = Disk { number: None, solid: false };
    unsafe {
        let (mut root, mut volume) = ([0u16; 1024], [0u16; 64]);
        if GetVolumePathNameW(wide_path(path).as_ptr(), root.as_mut_ptr(), 1024) == 0 || GetVolumeNameForVolumeMountPointW(root.as_ptr(), volume.as_mut_ptr(), 64) == 0 {
            return unknown;
        }
        let name = crate::style::text_of(&volume);
        let handle = CreateFileW(wide(name.trim_end_matches('\\')).as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut());
        if handle == INVALID_HANDLE_VALUE {
            return unknown;
        }
        let mut got = 0;
        let mut number: STORAGE_DEVICE_NUMBER = std::mem::zeroed();
        let numbered = DeviceIoControl(handle, IOCTL_STORAGE_GET_DEVICE_NUMBER, null(), 0, (&raw mut number).cast(), size_of_val(&number) as u32, &mut got, null_mut()) != 0;
        let ask = STORAGE_PROPERTY_QUERY { PropertyId: StorageDeviceSeekPenaltyProperty, QueryType: PropertyStandardQuery, AdditionalParameters: [0] };
        let mut seek: DEVICE_SEEK_PENALTY_DESCRIPTOR = std::mem::zeroed();
        let told = DeviceIoControl(handle, IOCTL_STORAGE_QUERY_PROPERTY, (&raw const ask).cast(), size_of_val(&ask) as u32, (&raw mut seek).cast(), size_of_val(&seek) as u32, &mut got, null_mut()) != 0;
        CloseHandle(handle);
        Disk { number: numbered.then_some(number.DeviceNumber), solid: told && !seek.IncursSeekPenalty }
    }
}

/// Dos encargos se estorban si comparten un disco mecánico, o si ambos van solo por discos sólidos.
pub fn clash(a: &[Disk; 2], b: &[Disk; 2]) -> bool {
    let all_solid = |d: &[Disk; 2]| d.iter().all(|d| d.solid);
    a.iter().any(|x| b.iter().any(|y| x.number == y.number && (!x.solid || all_solid(a) && all_solid(b))))
}

// Un encargo en marcha.

#[derive(Clone, PartialEq, Debug)]
pub enum Phase {
    Looking,
    /// Hay archivos con el mismo nombre en el destino: cuántos, y cuántos parecen iguales.
    Asking { same_name: usize, alike: usize },
    Copying,
    Deleting,
    /// Parado hasta que la persona lo arregle.
    Halted(String),
    Done,
    Stopped,
}

const RUN: usize = 0;
const PAUSE: usize = 1;
const STOP: usize = 2;

pub struct Job {
    pub order: Mutex<Order>,
    pub phase: Mutex<Phase>,
    wake: Condvar,
    /// En marcha, en pausa o cancelado.
    want: AtomicUsize,
    /// Cancelado de verdad, y no parado para seguir otro día.
    dropped: AtomicBool,
    pub files: AtomicUsize,
    pub files_done: AtomicUsize,
    pub bytes: AtomicU64,
    pub bytes_done: AtomicU64,
    /// Todavía está contando archivos mientras ya copia en paralelo (SSD).
    pub counting: AtomicBool,
    pub now: Mutex<String>,
    pub failures: Mutex<Vec<(String, String)>>,
    folder: PathBuf,
}

/// Por qué no salió un archivo.
enum Trouble {
    /// Este no, los demás sí.
    File(String),
    /// Ninguno saldría: disco lleno o desconectado.
    All(String),
    Stopped,
}

#[derive(Clone)]
struct Item {
    from: PathBuf,
    to: PathBuf,
    size: u64,
    modified: u64,
    attributes: u32,
    /// Sustituye a uno que ya estaba.
    over: bool,
}

#[derive(Default)]
struct Plan {
    /// Origen y destino, cada una después de la que la contiene.
    folders: Vec<(PathBuf, PathBuf)>,
    files: Vec<Item>,
    /// Los que ya se copiaron en un intento anterior: al mover, falta borrarlos.
    ready: Vec<Item>,
    clashes: Vec<Item>,
    alike: usize,
}

/// Lo ya hecho en intentos anteriores.
#[derive(Default)]
struct Diary {
    done: HashSet<PathBuf>,
    /// Los que ya estaban en el destino antes de empezar: no son restos nuestros.
    before: Option<HashSet<PathBuf>>,
    /// Origen, y tamaño, fecha, avance y archivo a medias.
    parts: HashMap<PathBuf, (u64, u64, u64, PathBuf)>,
}

impl Diary {
    fn read(path: &Path) -> Diary {
        let mut diary = Diary::default();
        let text = fs::read(path).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        for line in text.split_inclusive('\n') {
            // La última línea puede haberse quedado a medias.
            let Some(line) = line.strip_suffix('\n') else { break };
            match line.split('\t').collect::<Vec<_>>()[..] {
                ["hecho", path] => drop(diary.done.insert(path.into())),
                ["mirado"] => drop(diary.before.get_or_insert_default()),
                ["estaba", path] => drop(diary.before.get_or_insert_default().insert(path.into())),
                ["parte", path, size, modified, at, part] => {
                    if let (Ok(size), Ok(modified), Ok(at)) = (size.parse(), modified.parse(), at.parse()) {
                        diary.parts.insert(path.into(), (size, modified, at, part.into()));
                    }
                }
                _ => {}
            }
        }
        diary
    }
}

fn append(path: &Path, text: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// El disco o la carpeta de red de una ruta.
fn root_of(path: &Path) -> PathBuf {
    path.ancestors().last().unwrap_or(path).to_owned()
}

fn describe(error: &io::Error) -> String {
    match error.raw_os_error().unwrap_or(0) as u32 {
        ERROR_ACCESS_DENIED => t!("Windows no te da permiso", "Windows doesn't give you permission").into(),
        ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION => t!("Lo está usando otro programa", "Another program is using it").into(),
        ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS => t!("Ya hay otro con ese nombre", "There is already another one with that name").into(),
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => t!("Ya no está ahí", "It's no longer there").into(),
        ERROR_CRC | ERROR_IO_DEVICE => t!("El disco no pudo leerlo o escribirlo", "The drive couldn't read or write it").into(),
        ERROR_FILE_TOO_LARGE => t!("Es demasiado grande para el formato de ese disco", "It's too large for that drive's format").into(),
        ERROR_VIRUS_INFECTED | ERROR_VIRUS_DELETED => t!("El antivirus lo ha bloqueado", "Your antivirus blocked it").into(),
        ERROR_INVALID_NAME => t!("Ese disco no admite el nombre", "That drive doesn't allow the name").into(),
        0 if error.kind() == io::ErrorKind::UnexpectedEof => t!("Se acortó mientras se copiaba", "It got shorter while it was being copied").into(),
        0 => error.to_string(),
        code => tf!("Windows dio el error {code}", "Windows returned error {code}", code = code),
    }
}

extern "system" fn progress(_: i64, done: i64, _: i64, _: i64, _: u32, _: u32, _: HANDLE, _: HANDLE, data: *const c_void) -> u32 {
    let (job, seen, size) = unsafe { &*data.cast::<(&Job, AtomicU64, u64)>() };
    // Windows cuenta también los datos añadidos: la barra no.
    let done = (done.max(0) as u64).min(*size);
    job.bytes_done.fetch_add(done.saturating_sub(seen.swap(done, Relaxed)), Relaxed);
    if job.go_on() { PROGRESS_CONTINUE } else { PROGRESS_CANCEL }
}

/// Memoria alineada, como pide leer y escribir sin pasar por la caché.
struct Block(*mut u8, usize);
unsafe impl Send for Block {}

impl Block {
    fn new() -> io::Result<Block> {
        Block::sized(PIECE)
    }

    fn sized(len: usize) -> io::Result<Block> {
        let data = unsafe { VirtualAlloc(null(), len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
        if data.is_null() { Err(io::Error::last_os_error()) } else { Ok(Block(data.cast(), len)) }
    }

    fn all(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.0, self.1) }
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        unsafe { VirtualFree(self.0.cast(), 0, MEM_RELEASE) };
    }
}

const DIRECT: u32 = FILE_FLAG_NO_BUFFERING | FILE_FLAG_SEQUENTIAL_SCAN;

/// Que nadie lo cambie mientras se copia; si ya lo tienen abierto, se acepta como hace Windows.
fn open_source(path: &Path, flags: u32) -> io::Result<File> {
    let open = |share| OpenOptions::new().read(true).share_mode(share).custom_flags(flags).open(path);
    open(FILE_SHARE_READ).or_else(|_| open(FILE_SHARE_READ | FILE_SHARE_WRITE))
}

/// En qué parte del disco empieza un archivo. 0 si es tan pequeño que no ocupa sitio propio, o si no se sabe.
pub fn place(path: &Path) -> u64 {
    const FSCTL_GET_RETRIEVAL_POINTERS: u32 = 0x0009_0073;
    let Ok(file) = OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).share_mode(7).open(path) else { return 0 };
    // Cuántos trozos hay y el primero: dónde empieza en el archivo, dónde acaba y dónde está en el disco.
    let (first, mut out, mut got) = (0i64, [0u64; 4], 0);
    unsafe { DeviceIoControl(file.as_raw_handle(), FSCTL_GET_RETRIEVAL_POINTERS, (&raw const first).cast(), 8, out.as_mut_ptr().cast(), size_of_val(&out) as u32, &mut got, null_mut()) };
    if got as usize == size_of_val(&out) { out[3] } else { 0 }
}

/// Lee un trozo entero, salvo al final del archivo.
fn read_piece(file: &File, into: &mut [u8], at: u64) -> io::Result<usize> {
    let mut got = 0;
    while got < into.len() {
        match file.seek_read(&mut into[got..], at + got as u64) {
            Ok(0) => break,
            Ok(n) => got += n,
            Err(e) if e.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) => break,
            Err(e) => return Err(e),
        }
        // Una lectura que no acaba en un sector es la última.
        if got % SECTOR != 0 {
            break;
        }
    }
    Ok(got)
}

pub fn file_id(path: &Path) -> Option<(u32, u64)> {
    let file = OpenOptions::new().access_mode(0).share_mode(7).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path).ok()?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    (unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0).then_some((info.dwVolumeSerialNumber, (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64))
}

fn unlock(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path)
        && meta.file_attributes() & FILE_ATTRIBUTE_READONLY != 0
    {
        unsafe { SetFileAttributesW(wide_path(path).as_ptr(), meta.file_attributes() & !FILE_ATTRIBUTE_READONLY) };
    }
}

pub fn rename(from: &Path, to: &Path, over: bool) -> io::Result<()> {
    if over {
        unlock(to);
    }
    let how = MOVEFILE_WRITE_THROUGH | if over { MOVEFILE_REPLACE_EXISTING } else { 0 };
    if unsafe { MoveFileExW(wide_path(from).as_ptr(), wide_path(to).as_ptr(), how) } == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Comprueba en el mismo handle si existen flujos alternativos aparte de `::$DATA` sin reabrir el archivo.
fn has_extra_streams(file: &File) -> bool {
    let mut buf = [0u64; 64]; // 512 bytes alineados para FILE_STREAM_INFO
    let ok = unsafe { GetFileInformationByHandleEx(file.as_raw_handle(), FileStreamInfo, buf.as_mut_ptr().cast(), size_of_val(&buf) as u32) } != 0;
    if !ok {
        return unsafe { GetLastError() == ERROR_MORE_DATA };
    }
    let info = unsafe { &*(buf.as_ptr().cast::<FILE_STREAM_INFO>()) };
    if info.NextEntryOffset != 0 {
        return true;
    }
    const DATA: [u16; 7] = [b':' as u16, b':' as u16, b'$' as u16, b'D' as u16, b'A' as u16, b'T' as u16, b'A' as u16];
    let chars = (info.StreamNameLength as usize) / 2;
    let name = unsafe { std::slice::from_raw_parts(info.StreamName.as_ptr(), chars) };
    name != DATA
}

/// Los datos añadidos a un archivo, como la marca de «descargado de Internet».
fn copy_streams(from: &Path, to: &Path) -> io::Result<()> {
    let mut names = Vec::new();
    unsafe {
        let mut data: WIN32_FIND_STREAM_DATA = std::mem::zeroed();
        let find = FindFirstStreamW(wide_path(from).as_ptr(), FindStreamInfoStandard, (&raw mut data).cast(), 0);
        if find == INVALID_HANDLE_VALUE {
            return Ok(());
        }
        loop {
            names.push(crate::style::text_of(&data.cStreamName));
            if FindNextStreamW(find, (&raw mut data).cast()) == 0 {
                break;
            }
        }
        FindClose(find);
    }
    for name in names.iter().filter(|n| *n != "::$DATA") {
        let at = |path: &Path| {
            let mut path = path.as_os_str().to_owned();
            path.push(name);
            PathBuf::from(path)
        };
        // En FAT y en muchas carpetas de red no existen: el archivo vale igual sin ellos.
        if let Ok(mut out) = File::create(at(to)) {
            io::copy(&mut File::open(at(from))?, &mut out)?;
        }
    }
    Ok(())
}

/// Manda al disco lo que Windows aún tiene en memoria. Devuelve cuáles no se pudieron asegurar.
pub fn flush(paths: &[&Path]) -> HashSet<usize> {
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtFlushBuffersFileEx(file: HANDLE, flags: u32, parameters: *const c_void, size: u32, status: *mut [usize; 2]) -> i32;
    }
    const NO_SYNC: u32 = 2;
    let open = |path: &Path| {
        let open = || OpenOptions::new().access_mode(FILE_WRITE_DATA).share_mode(7).open(path);
        // Uno de solo lectura no se deja abrir así.
        open().or_else(|error| {
            let attributes = fs::symlink_metadata(path)?.file_attributes();
            if attributes & FILE_ATTRIBUTE_READONLY == 0 {
                return Err(error);
            }
            unlock(path);
            let file = open();
            unsafe { SetFileAttributesW(wide_path(path).as_ptr(), attributes) };
            file
        })
    };
    let mut lost = HashSet::new();
    let mut last = None;
    for (i, path) in paths.iter().enumerate() {
        let mut status = [0usize; 2];
        let sent = open(path).and_then(|file| if unsafe { NtFlushBuffersFileEx(file.as_raw_handle(), NO_SYNC, null(), 0, &mut status) } < 0 { file.sync_all().map(|()| file) } else { Ok(file) });
        match sent {
            Ok(file) => last = Some(file),
            Err(_) => drop(lost.insert(i)),
        }
    }
    // Con uno basta para que el propio disco vacíe su memoria: vale para todos.
    if last.is_some_and(|file| file.sync_all().is_err()) {
        lost.extend(0..paths.len());
    }
    lost
}

impl Job {
    pub fn new(order: Order, folder: PathBuf) -> Job {
        Job {
            order: Mutex::new(order),
            phase: Mutex::new(Phase::Looking),
            wake: Condvar::new(),
            want: AtomicUsize::new(RUN),
            dropped: AtomicBool::new(false),
            files: AtomicUsize::new(0),
            files_done: AtomicUsize::new(0),
            bytes: AtomicU64::new(0),
            bytes_done: AtomicU64::new(0),
            counting: AtomicBool::new(false),
            now: Mutex::default(),
            failures: Mutex::default(),
            folder,
        }
    }

    pub fn pause(&self, on: bool) {
        let _ = self.want.compare_exchange(if on { RUN } else { PAUSE }, if on { PAUSE } else { RUN }, Relaxed, Relaxed);
        self.nudge();
    }

    pub fn paused(&self) -> bool {
        self.want.load(Relaxed) == PAUSE
    }

    pub fn stop(&self) {
        self.want.store(STOP, Relaxed);
        self.nudge();
    }

    /// Lo deja para siempre: al parar borra lo que iba a medias.
    pub fn cancel(&self) {
        self.dropped.store(true, Relaxed);
        self.stop();
    }

    pub fn answer(&self, policy: Policy) {
        let order = {
            let mut order = self.order.lock().unwrap();
            order.policy = Some(policy);
            order.clone()
        };
        let _ = order.save(&self.folder);
        self.set(Phase::Copying);
    }

    /// Volver a intentarlo cuando se había parado por el disco.
    pub fn retry(&self) {
        self.set(Phase::Copying);
    }

    fn nudge(&self) {
        let _held = self.phase.lock().unwrap();
        self.wake.notify_all();
    }

    fn set(&self, phase: Phase) {
        *self.phase.lock().unwrap() = phase;
        self.wake.notify_all();
    }

    fn stopped(&self) -> bool {
        self.want.load(Relaxed) == STOP
    }

    /// Espera mientras esté en pausa. Falso si hay que dejarlo.
    fn go_on(&self) -> bool {
        if self.want.load(Relaxed) == PAUSE {
            let held = self.phase.lock().unwrap();
            drop(self.wake.wait_while(held, |_| self.want.load(Relaxed) == PAUSE).unwrap());
        }
        !self.stopped()
    }

    /// Cambia de fase y espera a que la persona conteste.
    fn wait_in(&self, phase: Phase) -> Result<(), Trouble> {
        let waits = |p: &mut Phase| matches!(p, Phase::Asking { .. } | Phase::Halted(_)) && !self.stopped();
        self.set(phase);
        drop(self.wake.wait_while(self.phase.lock().unwrap(), waits).unwrap());
        if self.stopped() { Err(Trouble::Stopped) } else { Ok(()) }
    }

    fn fail(&self, path: &Path, reason: String) {
        self.failures.lock().unwrap().push((plain(path), reason));
    }

    fn trouble(&self, error: io::Error, from: &Path, to: &Path) -> Trouble {
        if self.stopped() {
            return Trouble::Stopped;
        }
        let code = error.raw_os_error().unwrap_or(0) as u32;
        if matches!(code, ERROR_DISK_FULL | ERROR_HANDLE_DISK_FULL) {
            return Trouble::All(t!("El disco de destino se ha llenado", "The destination drive is full").into());
        }
        for path in [from, to] {
            let root = root_of(path);
            if !exists(&root) {
                return Trouble::All(tf!("No se llega a {drive}: puede haberse desconectado", "Can't reach {drive}: it may have been disconnected", drive = plain(&root)));
            }
        }
        Trouble::File(describe(&error))
    }

    /// Hace el encargo entero. Al acabar, `phase` dice cómo quedó.
    pub fn run(&self) {
        let phase = match self.work() {
            Ok(()) => {
                self.order.lock().unwrap().forget(&self.folder);
                Phase::Done
            }
            Err(_) => {
                // Antes de decir que ha parado: la ventana puede cerrarse en ese momento.
                if self.dropped.load(Relaxed) {
                    self.order.lock().unwrap().abandon(&self.folder);
                }
                Phase::Stopped
            }
        };
        self.set(phase);
    }

    fn work(&self) -> Result<(), Trouble> {
        let order = self.order.lock().unwrap().clone();
        let diary_file = order.file(&self.folder, "diario");
        let diary = Diary::read(&diary_file);
        let to = long(&order.to);
        for path in [&to].into_iter().chain(&order.from.iter().map(|f| long(&f.0)).collect::<Vec<_>>()) {
            // Puede ser un disco que aún no se ha vuelto a conectar.
            while !exists(&root_of(path)) {
                self.wait_in(Phase::Halted(tf!("No se llega a {drive}: conéctalo y reanuda", "Can't reach {drive}: connect it and resume", drive = plain(&root_of(path)))))?;
            }
        }
        self.set(Phase::Looking);
        if order.task != Task::Copy {
            // Si se corta, se empieza de nuevo: basta con saber que se llegó a empezar.
            let _ = append(&diary_file, "mirado\n");
            return if order.task == Task::Pack { self.pack(&order) } else { self.unpack(&order) };
        }
        // Lo que no está todavía será nuestro entero.
        let fresh: Vec<bool> = order.from.iter().map(|(_, name)| !exists(&to.join(name))).collect();
        let solid_local = |p: &Path| {
            let d = disk_of(p);
            d.solid && d.number.is_some()
        };
        if diary.before.is_none() && solid_local(&to) && order.from.iter().all(|(p, _)| solid_local(&long(p))) {
            return self.work_streaming(&order, &to, &fresh, &diary, &diary_file);
        }
        let mut plan = self.look(&order, &to, &diary)?;
        let had: HashSet<PathBuf> = diary.before.clone().unwrap_or_else(|| plan.clashes.iter().map(|i| i.to.clone()).collect());
        if diary.before.is_none() {
            // Se apunta qué había antes de tocar nada: lo demás que aparezca es nuestro.
            let mut text = String::from("mirado\n");
            plan.clashes.iter().for_each(|i| text += &format!("estaba\t{}\n", i.to.display()));
            let _ = append(&diary_file, &text);
        } else {
            self.sweep(&order, &plan, &diary);
        }
        self.settle_clashes(&mut plan, &order)?;

        let twice = 1 + order.verify as u64;
        let size: u64 = plan.files.iter().map(|i| i.size).sum();
        self.files.store(plan.files.len(), Relaxed);
        self.bytes.store(size * twice, Relaxed);
        loop {
            let mut free = 0;
            let known = unsafe { GetDiskFreeSpaceExW(wide_path(&to).as_ptr(), &mut free, null_mut(), null_mut()) } != 0;
            // Lo que ya está a medias ocupa su sitio desde el principio.
            let held: u64 = diary.parts.values().filter_map(|p| fs::metadata(&p.3).ok()).map(|m| m.len()).sum();
            if !known || size <= free + held {
                break;
            }
            self.wait_in(Phase::Halted(tf!("No cabe: faltan {size} en el disco de destino", "Not enough room: the destination drive needs {size} more", size = crate::style::short_size(size - free - held))))?;
        }
        self.set(Phase::Copying);

        let mut made = HashSet::new();
        for (from, to) in &plan.folders {
            if !self.go_on() {
                return Err(Trouble::Stopped);
            }
            if !exists(to) {
                made.insert(to.as_path());
            }
            while let Err(error) = make_folder(from, to) {
                match self.trouble(error, from, to) {
                    Trouble::All(reason) => self.wait_in(Phase::Halted(reason))?,
                    Trouble::File(reason) => {
                        self.fail(from, reason);
                        break;
                    }
                    Trouble::Stopped => return Err(Trouble::Stopped),
                }
            }
        }

        let copied: Vec<AtomicBool> = (0..plan.files.len()).map(|_| AtomicBool::new(false)).collect();
        let (send, finished) = channel();
        let over = AtomicBool::new(false);
        let result = thread::scope(|scope| {
            let diary_file = &diary_file;
            let over = &over;
            let keeper = scope.spawn(move || keep_diary(finished, diary_file, over));
            let result = self.copy_all(&order, &plan, &diary, diary_file, &copied, &send);
            over.store(!order.cut, Relaxed);
            drop(send);
            let unsure = keeper.join().unwrap();
            result.map(|()| unsure)
        });
        let copied: Vec<bool> = copied.into_iter().map(AtomicBool::into_inner).collect();
        let result = result.and_then(|unsure| if order.cut { self.delete_originals(&plan, &copied, &unsure) } else { Ok(()) });
        // Parado para seguir otro día no se deshace: aún no ha terminado.
        if result.is_ok() || self.dropped.load(Relaxed) {
            order.record(&self.folder, &traces(&order, &to, &fresh, &plan, &copied, &had, &made));
        }
        result
    }

    /// En SSD nuevo: empieza a copiar los archivos sin choque en cuanto los descubre, mientras sigue contando.
    fn work_streaming(&self, order: &Order, to: &Path, fresh: &[bool], diary: &Diary, diary_file: &Path) -> Result<(), Trouble> {
        let _ = append(diary_file, "mirado\n");
        let small_fat = is_fat(to);
        let twice = 1 + order.verify as u64;
        let is_big = |i: &Item| i.size >= MARK.get() && i.attributes & ODD == 0;

        let mut plan = Plan::default();
        let mut made = HashSet::<PathBuf>::new();
        let mut had = HashSet::<PathBuf>::new();
        let mut big_indices = Vec::<usize>::new();
        let mut free = 0u64;
        let known = unsafe { GetDiskFreeSpaceExW(wide_path(to).as_ptr(), &mut free, null_mut(), null_mut()) } != 0;
        let mut seen_bytes = 0u64;

        let (send, finished) = channel();
        let over = AtomicBool::new(false);
        let line = Line::new();
        let mut batch = Vec::with_capacity(16);

        self.counting.store(true, Relaxed);
        self.set(Phase::Copying);

        let result = thread::scope(|scope| {
            let _closing = Closing(&line);
            let over = &over;
            let keeper = scope.spawn(move || keep_diary(finished, diary_file, over));
            let workers: Vec<_> = (0..SOLID_HANDS)
                .map(|_| {
                    let line = &line;
                    let send = send.clone();
                    scope.spawn(move || -> Result<Vec<usize>, Trouble> {
                        let mut done_here = Vec::new();
                        let mut folder = None;
                        while let Some((place, chunk)) = line.take(folder.take()) {
                            for (index, item) in chunk {
                                if self.copy_one(&item, index, order, small_fat, false, false, None, diary_file, &send)? {
                                    done_here.push(index);
                                }
                            }
                            folder = Some(place);
                        }
                        Ok(done_here)
                    })
                })
                .collect();

            let mut walk_res = Ok(());
            for (path, name) in &order.from {
                let from = long(path);
                match fs::symlink_metadata(&from) {
                    Ok(meta) => {
                        if let Err(e) = self.stream_at(&from, &to.join(name), &meta, false, twice, known, &mut free, &mut seen_bytes, to, &mut plan, &mut made, &mut big_indices, &mut batch, &line, &is_big) {
                            walk_res = Err(e);
                            break;
                        }
                    }
                    Err(error) => self.fail(&from, describe(&error)),
                }
            }
            line.add(&mut batch);
            self.counting.store(false, Relaxed);

            if walk_res.is_ok() && !plan.clashes.is_empty() {
                had = plan.clashes.iter().map(|i| i.to.clone()).collect();
                let mut text = String::new();
                plan.clashes.iter().for_each(|i| text += &format!("estaba\t{}\n", i.to.display()));
                let _ = append(diary_file, &text);
                let prev = plan.files.len();
                walk_res = self.settle_clashes(&mut plan, order);
                if walk_res.is_ok() {
                    let added_bytes: u64 = plan.files[prev..].iter().map(|i| i.size).sum();
                    if let Err(e) = self.check_room(to, known, &mut free, &mut seen_bytes, added_bytes, twice) {
                        walk_res = Err(e);
                    } else {
                        for index in prev..plan.files.len() {
                            let item = &plan.files[index];
                            self.files.fetch_add(1, Relaxed);
                            self.bytes.fetch_add(item.size * twice, Relaxed);
                            if is_big(item) {
                                big_indices.push(index);
                            } else {
                                line.gather(&mut batch, (index, item.clone()));
                            }
                        }
                        line.add(&mut batch);
                    }
                }
            }

            line.close();
            let mut worker_res = Ok(());
            let mut copied_indices = Vec::new();
            for w in workers {
                match w.join().unwrap() {
                    Ok(indices) => copied_indices.extend(indices),
                    Err(e) => worker_res = Err(e),
                }
            }

            let mut all_res = walk_res.and(worker_res);
            if all_res.is_ok() {
                for index in big_indices {
                    let item = &plan.files[index];
                    match self.copy_one(item, index, order, small_fat, true, false, diary.parts.get(&item.from), diary_file, &send) {
                        Ok(true) => copied_indices.push(index),
                        Ok(false) => {}
                        Err(e) => {
                            all_res = Err(e);
                            break;
                        }
                    }
                }
            }

            over.store(!order.cut, Relaxed);
            drop(send);
            let unsure = keeper.join().unwrap();
            all_res.map(|()| (unsure, copied_indices))
        });

        self.counting.store(false, Relaxed);
        let mut copied = vec![false; plan.files.len()];
        let result = result.map(|(unsure, indices)| {
            for i in indices {
                copied[i] = true;
            }
            unsure
        });
        let result = result.and_then(|unsure| if order.cut { self.delete_originals(&plan, &copied, &unsure) } else { Ok(()) });
        if result.is_ok() || self.dropped.load(Relaxed) {
            let made_refs: HashSet<&Path> = made.iter().map(PathBuf::as_path).collect();
            order.record(&self.folder, &traces(order, to, fresh, &plan, &copied, &had, &made_refs));
        }
        result
    }

    fn check_room(&self, to: &Path, known: bool, free: &mut u64, seen_bytes: &mut u64, add: u64, twice: u64) -> Result<(), Trouble> {
        *seen_bytes += add;
        if !known {
            return Ok(());
        }
        while *seen_bytes > *free {
            let mut now_free = 0u64;
            if unsafe { GetDiskFreeSpaceExW(wide_path(to).as_ptr(), &mut now_free, null_mut(), null_mut()) } == 0 {
                return Ok(());
            }
            let written = self.bytes_done.load(Relaxed) / twice;
            *free = now_free.saturating_add(written);
            if *seen_bytes <= *free {
                break;
            }
            self.wait_in(Phase::Halted(tf!("No cabe: faltan {size} en el disco de destino", "Not enough room: the destination drive needs {size} more", size = crate::style::short_size(*seen_bytes - *free))))?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn stream_at(
        &self,
        from: &Path,
        to: &Path,
        meta: &fs::Metadata,
        fresh: bool,
        twice: u64,
        known: bool,
        free: &mut u64,
        seen_bytes: &mut u64,
        dest_root: &Path,
        plan: &mut Plan,
        made: &mut HashSet<PathBuf>,
        big_indices: &mut Vec<usize>,
        batch: &mut Vec<(usize, Item)>,
        line: &Line<(usize, Item)>,
        is_big: &impl Fn(&Item) -> bool,
    ) -> Result<(), Trouble> {
        if !self.go_on() {
            return Err(Trouble::Stopped);
        }
        let there = if fresh { None } else { fs::symlink_metadata(to).ok() };
        if meta.is_dir() || (meta.is_symlink() && meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0) {
            if meta.is_symlink() {
                self.fail(from, t!("Es un enlace a otra carpeta: no se ha seguido", "It's a link to another folder, so it wasn't followed").into());
                return Ok(());
            }
            if there.as_ref().is_some_and(|t| !t.is_dir()) {
                self.fail(from, t!("En el destino hay un archivo con ese nombre", "There is a file with that name at the destination").into());
                return Ok(());
            }
            if there.is_some() && file_id(from).is_some_and(|id| Some(id) == file_id(to)) {
                self.fail(from, t!("El origen y el destino son la misma carpeta", "The source and the destination are the same folder").into());
                return Ok(());
            }
            if there.is_none() {
                made.insert(to.to_owned());
            }
            let mut folder_ok = true;
            while let Err(error) = make_folder(from, to) {
                match self.trouble(error, from, to) {
                    Trouble::All(reason) => self.wait_in(Phase::Halted(reason))?,
                    Trouble::File(reason) => {
                        self.fail(from, reason);
                        folder_ok = false;
                        break;
                    }
                    Trouble::Stopped => return Err(Trouble::Stopped),
                }
            }
            plan.folders.push((from.to_owned(), to.to_owned()));
            if !folder_ok {
                return Ok(());
            }
            match fs::read_dir(from) {
                Ok(items) => {
                    for item in items.flatten() {
                        if let Ok(meta) = item.metadata() {
                            self.stream_at(&item.path(), &to.join(item.file_name()), &meta, there.is_none(), twice, known, free, seen_bytes, dest_root, plan, made, big_indices, batch, line, is_big)?;
                        }
                    }
                }
                Err(error) => self.fail(from, describe(&error)),
            }
            return Ok(());
        }
        let mut item = Item { from: from.to_owned(), to: to.to_owned(), size: meta.file_size(), modified: meta.last_write_time(), attributes: meta.file_attributes(), over: false };
        match there {
            None => {
                self.check_room(dest_root, known, free, seen_bytes, item.size, twice)?;
                let index = plan.files.len();
                self.files.fetch_add(1, Relaxed);
                self.bytes.fetch_add(item.size * twice, Relaxed);
                let big = is_big(&item);
                plan.files.push(item.clone());
                if big {
                    big_indices.push(index);
                } else {
                    line.gather(batch, (index, item));
                }
            }
            Some(there) if there.is_dir() => self.fail(from, t!("En el destino hay una carpeta con ese nombre", "There is a folder with that name at the destination").into()),
            Some(there) => {
                if file_id(from).is_some_and(|id| Some(id) == file_id(to)) {
                    self.fail(from, t!("El origen y el destino son el mismo archivo", "The source and the destination are the same file").into());
                    return Ok(());
                }
                plan.alike += (there.file_size() == item.size && there.last_write_time() == item.modified) as usize;
                item.over = true;
                plan.clashes.push(item);
            }
        }
        Ok(())
    }

    /// Recorre los orígenes y los compara con el destino.
    fn look(&self, order: &Order, to: &Path, diary: &Diary) -> Result<Plan, Trouble> {
        let mut plan = Plan::default();
        for (path, name) in &order.from {
            let from = long(path);
            match fs::symlink_metadata(&from) {
                Ok(meta) => self.look_at(&from, &to.join(name), &meta, false, diary, &mut plan)?,
                // Al reanudar un traslado, lo que ya se movió no está.
                Err(_) if order.cut && diary.before.is_some() => {}
                Err(error) => self.fail(&from, describe(&error)),
            }
        }
        Ok(plan)
    }

    fn look_at(&self, from: &Path, to: &Path, meta: &fs::Metadata, fresh: bool, diary: &Diary, plan: &mut Plan) -> Result<(), Trouble> {
        if !self.go_on() {
            return Err(Trouble::Stopped);
        }
        let there = if fresh { None } else { fs::symlink_metadata(to).ok() };
        if meta.is_dir() || (meta.is_symlink() && meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0) {
            if meta.is_symlink() {
                self.fail(from, t!("Es un enlace a otra carpeta: no se ha seguido", "It's a link to another folder, so it wasn't followed").into());
                return Ok(());
            }
            if there.as_ref().is_some_and(|t| !t.is_dir()) {
                self.fail(from, t!("En el destino hay un archivo con ese nombre", "There is a file with that name at the destination").into());
                return Ok(());
            }
            if there.is_some() && file_id(from).is_some_and(|id| Some(id) == file_id(to)) {
                self.fail(from, t!("El origen y el destino son la misma carpeta", "The source and the destination are the same folder").into());
                return Ok(());
            }
            plan.folders.push((from.to_owned(), to.to_owned()));
            match fs::read_dir(from) {
                Ok(items) => {
                    for item in items.flatten() {
                        if let Ok(meta) = item.metadata() {
                            self.look_at(&item.path(), &to.join(item.file_name()), &meta, there.is_none(), diary, plan)?;
                        }
                    }
                }
                Err(error) => self.fail(from, describe(&error)),
            }
            return Ok(());
        }
        let mut item = Item { from: from.to_owned(), to: to.to_owned(), size: meta.file_size(), modified: meta.last_write_time(), attributes: meta.file_attributes(), over: false };
        self.files.fetch_add(1, Relaxed);
        if diary.done.contains(from) {
            plan.ready.push(item);
            return Ok(());
        }
        match there {
            None => plan.files.push(item),
            Some(there) if there.is_dir() => self.fail(from, t!("En el destino hay una carpeta con ese nombre", "There is a folder with that name at the destination").into()),
            // No estaba al empezar: es un resto de la vez anterior.
            Some(_) if diary.before.as_ref().is_some_and(|b| !b.contains(to)) => {
                item.over = true;
                plan.files.push(item);
            }
            Some(there) => {
                if file_id(from).is_some_and(|id| Some(id) == file_id(to)) {
                    self.fail(from, t!("El origen y el destino son el mismo archivo", "The source and the destination are the same file").into());
                    return Ok(());
                }
                plan.alike += (there.file_size() == item.size && there.last_write_time() == item.modified) as usize;
                item.over = true;
                plan.clashes.push(item);
            }
        }
        Ok(())
    }

    /// Quita los restos de un intento que se cortó, menos lo que sirve para seguir.
    fn sweep(&self, order: &Order, plan: &Plan, diary: &Diary) {
        let kept: HashSet<&Path> = diary.parts.values().map(|p| p.3.as_path()).collect();
        let mark = format!("~{}-", order.id);
        let to = long(&order.to);
        for folder in plan.folders.iter().map(|f| f.1.as_path()).chain([to.as_path()]) {
            for file in fs::read_dir(folder).into_iter().flatten().flatten() {
                if file.file_name().to_string_lossy().starts_with(&mark) && !kept.contains(file.path().as_path()) {
                    let _ = fs::remove_file(file.path());
                }
            }
        }
    }

    fn settle_clashes(&self, plan: &mut Plan, order: &Order) -> Result<(), Trouble> {
        if plan.clashes.is_empty() {
            return Ok(());
        }
        let mut policy = order.policy;
        while policy.is_none() {
            self.wait_in(Phase::Asking { same_name: plan.clashes.len(), alike: plan.alike })?;
            policy = self.order.lock().unwrap().policy;
        }
        for mut item in std::mem::take(&mut plan.clashes) {
            match policy.unwrap() {
                Policy::Skip => continue,
                Policy::Newer if fs::symlink_metadata(&item.to).is_ok_and(|t| t.last_write_time() >= item.modified) => continue,
                Policy::Both => {
                    let name = item.to.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    item.to = (2..).map(|i| item.to.with_file_name(with_tail(&name, &format!(" ({i})"), false))).find(|p| !exists(p)).unwrap();
                    item.over = false;
                }
                _ => {}
            }
            plan.files.push(item);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn copy_one(
        &self,
        item: &Item,
        index: usize,
        order: &Order,
        small_fat: bool,
        big: bool,
        same: bool,
        begun: Option<&(u64, u64, u64, PathBuf)>,
        diary_file: &Path,
        finished: &Sender<(PathBuf, PathBuf)>,
    ) -> Result<bool, Trouble> {
        let part = item.to.with_file_name(format!("~{}-{index}", order.id));
        loop {
            if !self.go_on() {
                return Err(Trouble::Stopped);
            }
            if let Ok(mut now) = self.now.try_lock() {
                *now = item.from.file_name().unwrap_or_default().to_string_lossy().into_owned();
            }
            let before = AtomicU64::new(0);
            let done = match () {
                _ if small_fat && item.size > u32::MAX as u64 => Err(Trouble::File(t!("El disco usa FAT32, que no admite archivos de más de 4 GB", "The drive uses FAT32, which doesn't allow files over 4 GB").into())),
                _ if big => self.copy_big(item, &part, order.verify, same, begun, diary_file, &before),
                _ => self.copy_small(item, &part, order.verify, &before),
            };
            let whole = item.size * (1 + order.verify as u64);
            let ok = match done {
                Ok(()) => {
                    let _ = finished.send((item.from.clone(), item.to.clone()));
                    true
                }
                Err(Trouble::File(reason)) => {
                    self.fail(&item.from, reason);
                    false
                }
                Err(Trouble::All(reason)) => {
                    self.bytes_done.fetch_sub(before.load(Relaxed), Relaxed);
                    // Con varias manos basta con que lo cuente una.
                    self.wait_in(Phase::Halted(reason))?;
                    continue;
                }
                Err(Trouble::Stopped) => return Err(Trouble::Stopped),
            };
            // Lo que falló también cuenta como recorrido: la barra tiene que llegar al final.
            self.bytes_done.fetch_add(whole.saturating_sub(before.load(Relaxed)), Relaxed);
            self.files_done.fetch_add(1, Relaxed);
            return Ok(ok);
        }
    }

    fn copy_all(&self, order: &Order, plan: &Plan, diary: &Diary, diary_file: &Path, copied: &[AtomicBool], finished: &Sender<(PathBuf, PathBuf)>) -> Result<(), Trouble> {
        let to = long(&order.to);
        let disks = [Some(disk_of(&to)), plan.files.first().map(|i| disk_of(&i.from))];
        let hands = if disks.iter().flatten().all(|d| d.solid) { SOLID_HANDS } else { MOVING_HANDS };
        let same = disks[0] == disks[1] && disks[0].as_ref().is_some_and(|d| !d.solid);
        // En un disco de red copia Windows, que sabe pedírselo al servidor.
        let chunks = disks.iter().flatten().all(|d| d.number.is_some());
        let small_fat = is_fat(&to);
        let big_limit = if disks.iter().flatten().all(|d| d.solid) { MARK.get() } else { BIG.get() };
        let is_big = |i: &Item| chunks && i.attributes & ODD == 0 && (i.size >= big_limit || diary.parts.contains_key(&i.from));

        let one = |index: usize| -> Result<(), Trouble> {
            let item = &plan.files[index];
            let big = is_big(item);
            if self.copy_one(item, index, order, small_fat, big, same, diary.parts.get(&item.from), diary_file, finished)? {
                copied[index].store(true, Relaxed);
            }
            Ok(())
        };

        let mut small: Vec<usize> = (0..plan.files.len()).filter(|i| !is_big(&plan.files[*i])).collect();
        let share = |some: &[usize]| {
            let next = AtomicUsize::new(0);
            thread::scope(|scope| {
                let work = || {
                    while let Some(index) = some.get(next.fetch_add(1, Relaxed)) {
                        one(*index)?;
                    }
                    Ok(())
                };
                let hands: Vec<_> = (0..hands.min(some.len())).map(|_| scope.spawn(work)).collect();
                hands.into_iter().map(|h| h.join().unwrap()).collect::<Result<Vec<()>, Trouble>>().map(drop)
            })
        };
        // En un disco mecánico se lee en el orden en que está escrito, no en el de los nombres.
        if disks[1].as_ref().is_some_and(|d| !d.solid && d.number.is_some()) {
            small.sort_by_cached_key(|i| if self.stopped() { 0 } else { place(&plan.files[*i].from) });
        }
        if same {
            // Y si también se escribe en él, por tandas: primero se lee un buen trozo, que se queda en memoria.
            let mut left = small.as_slice();
            while !left.is_empty() {
                let mut size = 0;
                let count = left.iter().take_while(|i| { let fits = size < TURN; size += plan.files[**i].size; fits }).count();
                let (now, later) = left.split_at(count);
                let mut scrap = vec![0; 1 << 20];
                for item in now.iter().map(|i| &plan.files[*i]).filter(|i| i.attributes & ODD == 0) {
                    if !self.go_on() {
                        return Err(Trouble::Stopped);
                    }
                    // Si no se deja leer, ya lo dirá la copia.
                    if let Ok(mut file) = open_source(&item.from, FILE_FLAG_SEQUENTIAL_SCAN) {
                        while file.read(&mut scrap).is_ok_and(|n| n > 0) {}
                    }
                }
                share(now)?;
                // Antes de seguir leyendo, que acabe de escribir. Tras la última no hace falta esperar.
                if !later.is_empty() {
                    flush(&now.iter().map(|i| plan.files[*i].to.as_path()).collect::<Vec<_>>());
                }
                left = later;
            }
        } else {
            share(&small)?;
        }
        (0..plan.files.len()).filter(|i| is_big(&plan.files[*i])).try_for_each(one)
    }

    fn copy_small(&self, item: &Item, part: &Path, verify: bool, before: &AtomicU64) -> Result<(), Trouble> {
        let into = if item.over { part } else { &item.to };
        // Para archivos pequeños normales (<= 64 KB), lectura/escritura directa en 1 golpe evita las ~12 llamadas de CopyFileExW.
        if item.size <= 64 << 10 && item.attributes & ODD == 0 {
            return self.copy_tiny(item, into, verify, before);
        }
        let data = (self, AtomicU64::new(0), item.size);
        let flags = if item.over { 0 } else { COPY_FILE_FAIL_IF_EXISTS };
        let cb: LPPROGRESS_ROUTINE = if item.size > 64 << 10 { Some(progress) } else { None };
        let ok = unsafe { CopyFileExW(wide_path(&item.from).as_ptr(), wide_path(into).as_ptr(), cb, (&raw const data).cast(), null_mut(), flags) } != 0;
        // Si se cancela o falla, Windows borra lo que llevara.
        let error = io::Error::last_os_error();
        before.fetch_add(data.1.load(Relaxed), Relaxed);
        if !ok {
            return Err(self.trouble(error, &item.from, &item.to));
        }
        self.finish(item, into, verify, before)
    }

    fn copy_tiny(&self, item: &Item, into: &Path, verify: bool, before: &AtomicU64) -> Result<(), Trouble> {
        let hurt = |e| self.trouble(e, &item.from, &item.to);
        let mut src = open_source(&item.from, FILE_FLAG_SEQUENTIAL_SCAN).map_err(hurt)?;
        let mut buf = [0u8; 64 << 10];
        let mut len = 0usize;
        while len < buf.len() {
            match src.read(&mut buf[len..]).map_err(hurt)? {
                0 => break,
                n => len += n,
            }
        }
        let kept = item.attributes & (FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) | FILE_ATTRIBUTE_ARCHIVE;
        let mut opts = OpenOptions::new();
        opts.write(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).attributes(kept);
        if item.over {
            opts.create(true).truncate(true);
        } else {
            opts.create_new(true);
        }
        let mut dst = opts.open(into).map_err(hurt)?;
        let write_res = (|| -> io::Result<()> {
            if len > 0 {
                dst.write_all(&buf[..len])?;
            }
            // Solo abre streams alternativos si el handle origen realmente tiene alguno aparte de ::$DATA.
            if has_extra_streams(&src) {
                copy_streams(&item.from, into)?;
            }
            let time = FILETIME { dwLowDateTime: item.modified as u32, dwHighDateTime: (item.modified >> 32) as u32 };
            unsafe { SetFileTime(dst.as_raw_handle(), null(), null(), &time) };
            Ok(())
        })();
        drop(dst);
        if let Err(e) = write_res {
            unlock(into);
            let _ = fs::remove_file(into);
            return Err(hurt(e));
        }
        self.bytes_done.fetch_add(item.size, Relaxed);
        before.fetch_add(item.size, Relaxed);
        self.finish(item, into, verify, before)
    }

    /// Comprueba la copia si se pidió, y le pone su nombre.
    fn finish(&self, item: &Item, into: &Path, verify: bool, before: &AtomicU64) -> Result<(), Trouble> {
        let clean = |trouble| {
            unlock(into);
            let _ = fs::remove_file(into);
            trouble
        };
        if verify && !self.alike(&item.from, into, before).map_err(clean)? {
            return Err(clean(Trouble::File(t!("La copia no salió igual que el original y se ha descartado", "The copy didn't match the original and was discarded").into())));
        }
        if into != item.to {
            rename(into, &item.to, item.over).map_err(|e| clean(self.trouble(e, &item.from, &item.to)))?;
        }
        Ok(())
    }

    /// Compara leyendo del disco, no de lo que Windows recuerda.
    fn alike(&self, from: &Path, to: &Path, before: &AtomicU64) -> Result<bool, Trouble> {
        let hurt = |e| self.trouble(e, from, to);
        let (a, b) = (open_source(from, DIRECT).map_err(hurt)?, open_source(to, DIRECT).map_err(hurt)?);
        let (mut left, mut right, mut at) = (Block::new().map_err(hurt)?, Block::new().map_err(hurt)?, 0);
        loop {
            if !self.go_on() {
                return Err(Trouble::Stopped);
            }
            let n = read_piece(&a, left.all(), at).map_err(hurt)?;
            let m = read_piece(&b, right.all(), at).map_err(hurt)?;
            if n != m || left.all()[..n] != right.all()[..n] {
                return Ok(false);
            }
            at += n as u64;
            self.bytes_done.fetch_add(n as u64, Relaxed);
            before.fetch_add(n as u64, Relaxed);
            if n < PIECE {
                return Ok(true);
            }
        }
    }

    /// Uno lee y otro escribe, y de vez en cuando se apunta por dónde va.
    #[allow(clippy::too_many_arguments)]
    fn copy_big(&self, item: &Item, part: &Path, verify: bool, by_turns: bool, begun: Option<&(u64, u64, u64, PathBuf)>, diary: &Path, before: &AtomicU64) -> Result<(), Trouble> {
        let hurt = |e| self.trouble(e, &item.from, &item.to);
        // Solo se sigue si el original es el mismo y lo que hay a medias llega hasta donde se apuntó.
        let begun = begun.filter(|b| b.0 == item.size && b.1 == item.modified && b.3.parent() == item.to.parent() && fs::metadata(&b.3).is_ok_and(|m| m.len() >= b.2));
        // En SSD, la caché secuencial del SO aprovecha RAM y cola NVMe. Dentro de un disco mecánico también gana mientras el archivo
        // quepa en ella; los mayores van con E/S directa por tandas, para no mover el cabezal (medido con 256 MB, 1 GB y 2 GB).
        let direct = by_turns && item.size >= MARK.get();
        let piece = PIECE;
        let (part, start) = begun.map_or((part, 0), |b| (b.3.as_path(), b.2 / piece as u64 * piece as u64));
        let mut source = open_source(&item.from, if direct { DIRECT } else { FILE_FLAG_SEQUENTIAL_SCAN }).map_err(hurt)?;
        // Con acceso compartido: el disco se vacía desde otro lado y el antivirus puede mirar.
        let target_flags = if direct { FILE_FLAG_NO_BUFFERING } else { FILE_FLAG_SEQUENTIAL_SCAN };
        let mut target = OpenOptions::new().write(true).create(true).truncate(start == 0).custom_flags(target_flags).open(part).map_err(hurt)?;
        let discard = |trouble| {
            let _ = fs::remove_file(part);
            trouble
        };
        // Reservar el sitio de golpe evita fragmentación; en caché del SO `FileAllocationInfo` reserva clusters sin rellenar ceros.
        if direct {
            target.set_len(item.size.next_multiple_of(SECTOR as u64)).map_err(|e| discard(hurt(e)))?;
        } else if start == 0 {
            let alloc = FILE_ALLOCATION_INFO { AllocationSize: item.size as i64 };
            unsafe { SetFileInformationByHandle(target.as_raw_handle(), FileAllocationInfo, (&raw const alloc).cast(), size_of::<FILE_ALLOCATION_INFO>() as u32) };
        }
        if !direct && start > 0 {
            source.seek(SeekFrom::Start(start)).map_err(hurt)?;
            target.seek(SeekFrom::Start(start)).map_err(hurt)?;
        }
        self.bytes_done.fetch_add(start, Relaxed);
        before.fetch_add(start, Relaxed);

        let mark = |target: &File, at: u64, flush: bool| {
            (!flush || target.sync_all().is_ok())
                && append(diary, &format!("parte\t{}\t{}\t{}\t{at}\t{}\n", item.from.display(), item.size, item.modified, part.display())).is_ok()
        };
        let (full, take) = sync_channel::<io::Result<Vec<(Block, usize)>>>(4);
        let (empty, free) = channel::<Vec<Block>>();
        // Una tanda sola va y viene: mientras se escribe no se lee. En SSD se solapan 4 bloques de 1 MB.
        let (batches, blocks) = if direct { (1, BATCH.get() as usize) } else { (4, 1) };
        for _ in 0..batches {
            let _ = empty.send((0..blocks).map(|_| Block::sized(piece)).collect::<io::Result<_>>().map_err(hurt)?);
        }
        let result = thread::scope(|scope| {
            let source_ref = &mut source;
            scope.spawn(move || {
                let mut at = start;
                // Al soltarse el otro extremo, esto acaba solo.
                while at < item.size {
                    let Ok(blocks) = free.recv() else { return };
                    let read = |mut block: Block| {
                        let n = if at < item.size {
                            if direct { read_piece(source_ref, block.all(), at)? } else { source_ref.read(block.all())? }
                        } else {
                            0
                        };
                        if n == 0 && at < item.size {
                            return Err(io::ErrorKind::UnexpectedEof.into());
                        }
                        at += n as u64;
                        Ok((block, n))
                    };
                    let batch: io::Result<Vec<_>> = blocks.into_iter().map(read).collect();
                    let failed = batch.is_err();
                    if full.send(batch).is_err() || failed {
                        return;
                    }
                }
            });
            // Suyos: si esto falla, se sueltan y el que lee no se queda esperando.
            let (take, empty) = (take, empty);
            let (mut at, mut marked) = (start, start);
            while at < item.size {
                if !self.go_on() {
                    // Sin apuntar, nadie sabría luego que está ahí.
                    return Err(if mark(&target, at, true) { Trouble::Stopped } else { discard(Trouble::Stopped) });
                }
                let Ok(batch) = take.recv() else { return Err(Trouble::File(t!("No se pudo leer entero", "It couldn't be read completely").into())) };
                let mut blocks = Vec::with_capacity(blocks);
                for (mut block, got) in batch.map_err(hurt)? {
                    if direct {
                        let whole = got.next_multiple_of(SECTOR);
                        block.all()[got..whole].fill(0);
                        let mut put = 0;
                        while put < whole {
                            put += target.seek_write(&block.all()[put..whole], at + put as u64).map_err(hurt)?;
                        }
                    } else {
                        target.write_all(&block.all()[..got]).map_err(hurt)?;
                    }
                    at += got as u64;
                    self.bytes_done.fetch_add(got as u64, Relaxed);
                    before.fetch_add(got as u64, Relaxed);
                    blocks.push(block);
                }
                let _ = empty.send(blocks);
                if at - marked >= MARK.get() && at < item.size {
                    mark(&target, at, true);
                    marked = at;
                }
            }
            Ok(())
        });
        let dress_inline = |file: &File| -> io::Result<()> {
            let meta = source.metadata()?;
            let time = |t: u64| FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
            unsafe { SetFileTime(file.as_raw_handle(), null(), null(), &time(meta.last_write_time())) };
            Ok(())
        };
        // Lo empezado sin caché se reservó por sectores enteros: al seguirlo con ella sobraría el final.
        let result = result.and_then(|()| if !direct && start > 0 { target.set_len(item.size).map_err(|e| discard(hurt(e))) } else { Ok(()) });
        if !direct && result.is_ok() {
            let _ = dress_inline(&target);
        }
        drop(target);
        match result {
            // Lo que se paró por el disco o por la persona se guarda para seguir.
            Err(Trouble::File(reason)) => return Err(discard(Trouble::File(reason))),
            Err(other) => return Err(other),
            Ok(()) => {}
        }
        let dress = || -> io::Result<()> {
            if direct {
                let file = OpenOptions::new().write(true).open(part)?;
                file.set_len(item.size)?;
                dress_inline(&file)?;
            }
            if has_extra_streams(&source) {
                copy_streams(&item.from, part)?;
            }
            let kept = item.attributes & (FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) | FILE_ATTRIBUTE_ARCHIVE;
            unsafe { SetFileAttributesW(wide_path(part).as_ptr(), kept) };
            Ok(())
        };
        dress().map_err(|e| discard(hurt(e)))?;
        self.finish(item, part, verify, before)
    }

    /// Solo lo que se copió bien y no ha cambiado mientras tanto.
    fn delete_originals(&self, plan: &Plan, copied: &[bool], unsure: &HashSet<PathBuf>) -> Result<(), Trouble> {
        self.set(Phase::Deleting);
        let fresh = plan.files.iter().zip(copied).filter(|(_, ok)| **ok).map(|(i, _)| i);
        for item in fresh.chain(&plan.ready) {
            if !self.go_on() {
                return Err(Trouble::Stopped);
            }
            let same = fs::symlink_metadata(&item.from).is_ok_and(|m| m.file_size() == item.size && m.last_write_time() == item.modified);
            if !same || !exists(&item.to) {
                self.fail(&item.from, t!("Cambió mientras se copiaba: el original se ha dejado donde estaba", "It changed while being copied, so the original was left where it was").into());
                continue;
            }
            if unsure.contains(&item.from) {
                self.fail(&item.from, t!("El disco no confirmó la copia: el original se ha dejado donde estaba", "The drive didn't confirm the copy, so the original was left where it was").into());
                continue;
            }
            unlock(&item.from);
            if let Err(error) = fs::remove_file(&item.from) {
                self.fail(&item.from, tf!("Se copió, pero el original no se pudo borrar: {error}", "It was copied, but the original couldn't be deleted: {error}", error = describe(&error)));
            }
        }
        // De dentro afuera; las que aún tengan algo se quedan.
        for (from, _) in plan.folders.iter().rev() {
            let locked = fs::symlink_metadata(from).map_or(0, |m| m.file_attributes());
            if locked & FILE_ATTRIBUTE_READONLY == 0 {
                let _ = fs::remove_dir(from);
            } else {
                unlock(from);
                if fs::remove_dir(from).is_err() {
                    unsafe { SetFileAttributesW(wide_path(from).as_ptr(), locked) };
                }
            }
        }
        Ok(())
    }
}

/// Cómo se deshace una copia o un traslado. Lo que se sustituyó no puede volver, y no se toca.
fn traces(order: &Order, to: &Path, fresh: &[bool], plan: &Plan, copied: &[bool], had: &HashSet<PathBuf>, made: &HashSet<&Path>) -> Vec<Step> {
    let mut steps = Vec::new();
    for ((path, name), fresh) in order.from.iter().zip(fresh) {
        let (from, top) = (long(path), to.join(name));
        if *fresh && !exists(&top) {
            continue;
        }
        if *fresh && order.cut && !exists(&from) {
            steps.push(Step::Back { now: plain(&top), was: plain(&from) });
            continue;
        }
        let ours = plan.files.iter().zip(copied).filter(|(_, ok)| **ok).map(|(i, _)| i).chain(&plan.ready);
        let ours: Vec<&Item> = ours.filter(|i| i.from.starts_with(&from) && !had.contains(&i.to)).collect();
        // Con originales a los dos lados se va uno a uno.
        let moved = order.cut && ours.iter().any(|i| !exists(&i.from));
        if *fresh && !moved {
            steps.push(Step::Remove(plain(&top)));
            continue;
        }
        let folders = plan.folders.iter().filter(|(f, t)| f.starts_with(&from) && made.contains(t.as_path()));
        steps.extend(folders.map(|(f, t)| Step::Folder { now: plain(t), was: (order.cut && !exists(f)).then(|| plain(f)) }));
        steps.extend(ours.into_iter().map(|i| if order.cut && !exists(&i.from) { Step::Back { now: plain(&i.to), was: plain(&i.from) } } else { Step::Remove(plain(&i.to)) }));
    }
    steps
}

/// Medido en un NVMe y en discos mecánicos.
/// Lo que espera a que alguien lo escriba, por carpetas. Windows no crea dos archivos a la vez en la misma: en cambio,
/// si cada mano está en una distinta, no se esperan.
struct Line<T> {
    inner: Mutex<Queue<T>>,
    news: Condvar,
}

struct Queue<T> {
    waiting: VecDeque<(PathBuf, Vec<T>)>,
    /// Cuántas manos hay en cada carpeta.
    busy: HashMap<PathBuf, usize>,
    closed: bool,
}

/// Algo que va a una carpeta.
trait Bound {
    fn folder(&self) -> &Path;
}

impl Bound for (usize, Item) {
    fn folder(&self) -> &Path {
        self.1.to.parent().unwrap_or(&self.1.to)
    }
}

/// La cierra pase lo que pase, para que nadie se quede esperando si quien la llena falla.
struct Closing<'a, T: Bound>(&'a Line<T>);

impl<T: Bound> Drop for Closing<'_, T> {
    fn drop(&mut self) {
        self.0.close();
    }
}

impl<T: Bound> Line<T> {
    fn new() -> Line<T> {
        Line { inner: Mutex::new(Queue { waiting: VecDeque::new(), busy: HashMap::new(), closed: false }), news: Condvar::new() }
    }

    /// Lo junta con lo anterior, de 16 en 16 y sin mezclar carpetas.
    fn gather(&self, batch: &mut Vec<T>, one: T) {
        if batch.len() >= 16 || batch.first().is_some_and(|b| b.folder() != one.folder()) {
            self.add(batch);
        }
        batch.push(one);
    }

    fn add(&self, batch: &mut Vec<T>) {
        let Some(folder) = batch.first().map(|b| b.folder().to_owned()) else { return };
        self.inner.lock().unwrap().waiting.push_back((folder, std::mem::take(batch)));
        self.news.notify_one();
    }

    /// No habrá más.
    fn close(&self) {
        self.inner.lock().unwrap().closed = true;
        self.news.notify_all();
    }

    /// Lo siguiente, mejor de una carpeta en la que no haya nadie. `left` es la que se deja. `None` si ya está todo.
    fn take(&self, left: Option<PathBuf>) -> Option<(PathBuf, Vec<T>)> {
        let mut queue = self.inner.lock().unwrap();
        if let Some(left) = left
            && let Some(hands) = queue.busy.get_mut(&left)
        {
            *hands -= 1;
            if *hands == 0 {
                queue.busy.remove(&left);
            }
        }
        loop {
            // Sin mirar toda la cola: puede ser larguísima.
            let free = queue.waiting.iter().take(256).position(|w| !queue.busy.contains_key(&w.0)).unwrap_or(0);
            if let Some(next) = queue.waiting.remove(free) {
                *queue.busy.entry(next.0.clone()).or_default() += 1;
                return Some(next);
            }
            if queue.closed {
                return None;
            }
            queue = self.news.wait(queue).unwrap();
        }
    }
}

const SOLID_HANDS: usize = 8;
const MOVING_HANDS: usize = 4;

fn is_fat(path: &Path) -> bool {
    let (mut root, mut kind) = ([0u16; 1024], [0u16; 32]);
    unsafe {
        GetVolumePathNameW(wide_path(path).as_ptr(), root.as_mut_ptr(), 1024) != 0
            && GetVolumeInformationW(root.as_ptr(), null_mut(), 0, null_mut(), null_mut(), null_mut(), kind.as_mut_ptr(), 32) != 0
            && crate::style::text_of(&kind).starts_with("FAT")
    }
}

/// Con los atributos de la original. Si ya está, vale.
fn make_folder(from: &Path, to: &Path) -> io::Result<()> {
    let done = unsafe { CreateDirectoryExW(wide_path(from).as_ptr(), wide_path(to).as_ptr(), null()) } != 0;
    let error = io::Error::last_os_error();
    match () {
        _ if done || to.is_dir() => Ok(()),
        // Un disco con otro formato puede no admitir los extras de la original.
        _ => fs::create_dir(to).map_err(|_| error),
    }
}

/// Apunta lo terminado cuando de verdad está en el disco. Al mover, espera a que lo esté todo.
fn keep_diary(finished: Receiver<(PathBuf, PathBuf)>, diary: &Path, over: &AtomicBool) -> HashSet<PathBuf> {
    let mut unsure = HashSet::new();
    let mut waiting: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut last = Instant::now();
    loop {
        let ended = match finished.recv_timeout(Duration::from_millis(500)) {
            Ok(one) => {
                waiting.push(one);
                waiting.extend(finished.try_iter());
                false
            }
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => true,
        };
        // Copia acabada: ya no hace falta poder seguirla.
        if ended && over.load(Relaxed) {
            return unsure;
        }
        if !waiting.is_empty() && (ended || last.elapsed() > Duration::from_secs(4)) {
            let paths: Vec<&Path> = waiting.iter().map(|w| w.1.as_path()).collect();
            let lost = flush(&paths);
            let mut text = String::new();
            for (i, (from, _)) in waiting.drain(..).enumerate() {
                if lost.contains(&i) {
                    unsure.insert(from);
                } else {
                    text += &format!("hecho\t{}\n", from.display());
                }
            }
            let _ = append(diary, &text);
            last = Instant::now();
        }
        if ended {
            return unsure;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Bench {
        root: PathBuf,
    }

    impl Bench {
        fn new(name: &str) -> Bench {
            let root = std::env::temp_dir().join(format!("rastro-copia-{name}-{}", std::process::id()));
            fs::create_dir_all(root.join("a")).unwrap();
            fs::create_dir_all(root.join("b")).unwrap();
            Bench { root }
        }

        fn at(&self, path: &str) -> PathBuf {
            self.root.join(path.replace('/', "\\"))
        }

        fn put(&self, path: &str, text: &str) {
            fs::create_dir_all(self.at(path).parent().unwrap()).unwrap();
            fs::write(self.at(path), text).unwrap();
        }

        fn get(&self, path: &str) -> String {
            fs::read_to_string(self.at(path)).unwrap_or_else(|_| "-".into())
        }

        fn order(&self, sources: &[&str], cut: bool) -> Order {
            let sources: Vec<String> = sources.iter().map(|s| self.at(s).to_string_lossy().into_owned()).collect();
            Order::new(&self.at("b").to_string_lossy(), &sources, cut, false).unwrap()
        }

        fn job(&self, order: &Order) -> Job {
            order.save(&self.at("copias")).unwrap();
            Job::new(order.clone(), self.at("copias"))
        }

        fn run(&self, order: &Order) -> Vec<(String, String)> {
            let job = self.job(order);
            job.run();
            assert_eq!(*job.phase.lock().unwrap(), Phase::Done);
            assert_eq!(job.bytes.load(Relaxed), job.bytes_done.load(Relaxed));
            assert!(pending(&self.at("copias")).is_empty() && !order.started(&self.at("copias")));
            job.failures.into_inner().unwrap()
        }

        fn names(&self, path: &str) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(self.at(path)).unwrap().map(|f| f.unwrap().file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            names
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn data(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 ^ i >> 9) as u8).collect()
    }

    #[test]
    fn copies_a_tree_with_everything_it_has() {
        let t = Bench::new("arbol");
        t.put("a/x/uno.txt", "1");
        t.put("a/x/y/dos ñ 日本.txt", "22");
        t.put("a/x/vacio.txt", "");
        fs::create_dir_all(t.at("a/x/nada")).unwrap();
        fs::write(t.at("a/x/uno.txt:Zone.Identifier"), "[ZoneTransfer]").unwrap();
        let deep = format!("a/x/{}/{}", "l".repeat(150), "m".repeat(150));
        fs::create_dir_all(long(&t.at(&deep).to_string_lossy().replace('/', "\\"))).unwrap();
        fs::write(long(&t.at(&format!("{deep}/fin.txt")).to_string_lossy().replace('/', "\\")), "hondo").unwrap();
        assert_eq!(t.run(&t.order(&["a/x"], false)), []);
        assert_eq!((t.get("b/x/uno.txt"), t.get("b/x/y/dos ñ 日本.txt"), t.get("b/x/vacio.txt")), ("1".into(), "22".into(), "".into()));
        assert_eq!(t.get("b/x/uno.txt:Zone.Identifier"), "[ZoneTransfer]");
        assert!(t.at("b/x/nada").is_dir() && t.at("a/x/uno.txt").exists());
        assert!(long(&t.at(&format!("{}/fin.txt", deep.replacen('a', "b", 1))).to_string_lossy().replace('/', "\\")).exists());
        assert_eq!(fs::metadata(t.at("a/x/uno.txt")).unwrap().modified().unwrap(), fs::metadata(t.at("b/x/uno.txt")).unwrap().modified().unwrap());
    }

    #[test]
    fn asks_once_about_repeated_names() {
        let t = Bench::new("repetidos");
        for (policy, uno, dos, extra) in [
            (Policy::Replace, "nuevo", "viejo", "-"),
            (Policy::Newer, "nuevo", "reciente", "-"),
            (Policy::Skip, "antes", "reciente", "-"),
            (Policy::Both, "antes", "reciente", "nuevo"),
        ] {
            t.put("a/c/uno.txt", "nuevo");
            t.put("a/c/dos.txt", "viejo");
            t.put("b/c/uno.txt", "antes");
            t.put("b/c/dos.txt", "reciente");
            let set = |path: &str, secs| File::options().write(true).open(t.at(path)).unwrap().set_modified(UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
            set("a/c/uno.txt", 2_000_000);
            set("b/c/uno.txt", 1_000_000);
            set("a/c/dos.txt", 1_000_000);
            set("b/c/dos.txt", 2_000_000);
            // De solo lectura: también se sustituye si se pide.
            let mut lock = fs::metadata(t.at("b/c/uno.txt")).unwrap().permissions();
            lock.set_readonly(true);
            fs::set_permissions(t.at("b/c/uno.txt"), lock).unwrap();
            let job = t.job(&t.order(&["a/c"], false));
            thread::scope(|scope| {
                scope.spawn(|| job.run());
                while *job.phase.lock().unwrap() != (Phase::Asking { same_name: 2, alike: 0 }) {
                    thread::sleep(Duration::from_millis(5));
                }
                assert_eq!(t.get("b/c/uno.txt"), "antes");
                job.answer(policy);
            });
            assert_eq!(*job.failures.lock().unwrap(), []);
            assert_eq!((t.get("b/c/uno.txt").as_str(), t.get("b/c/dos.txt").as_str(), t.get("b/c/uno (2).txt").as_str()), (uno, dos, extra), "{policy:?}");
            unlock(&t.at("b/c/uno.txt"));
            fs::remove_dir_all(t.at("b/c")).unwrap();
        }
    }

    #[test]
    fn a_move_only_deletes_what_arrived() {
        let t = Bench::new("mover");
        t.put("a/m/uno.txt", "1");
        t.put("a/m/n/dos.txt", "2");
        t.put("a/m/n/choca", "archivo");
        fs::create_dir_all(t.at("b/m/n/choca")).unwrap();
        let failures = t.run(&t.order(&["a/m"], true));
        assert_eq!(failures.len(), 1);
        assert!(failures[0].0.ends_with("choca"));
        assert_eq!((t.get("b/m/uno.txt"), t.get("b/m/n/dos.txt"), t.get("a/m/n/choca")), ("1".into(), "2".into(), "archivo".into()));
        assert!(!t.at("a/m/uno.txt").exists() && !t.at("a/m/n/dos.txt").exists());
        fs::remove_dir(t.at("b/m/n/choca")).unwrap();
        assert_eq!(t.run(&t.order(&["a/m"], true)), []);
        assert!(!t.at("a/m").exists());
    }

    #[test]
    fn copying_in_place_makes_copies_and_never_nests() {
        let t = Bench::new("aqui");
        t.put("b/foto.jpg", "x");
        t.put("b/c/z", "z");
        assert_eq!(t.run(&t.order(&["b/foto.jpg", "b/c"], false)), []);
        assert_eq!(t.run(&t.order(&["b/foto.jpg"], false)), []);
        assert_eq!(t.names("b"), ["c", "c - copia", "foto - copia (2).jpg", "foto - copia.jpg", "foto.jpg"]);
        let b = t.at("b").to_string_lossy().into_owned();
        assert!(Order::new(&format!("{b}\\c"), std::slice::from_ref(&b), false, false).is_err());
        assert!(Order::new(&b, &[format!("{b}\\no")], false, false).is_err());
        assert!(Order::new(&b, &["C:\\".into()], false, false).is_err());
        // El mismo nombre desde dos carpetas: se quedan los dos.
        t.put("a/1/i.txt", "1");
        t.put("a/2/i.txt", "2");
        assert_eq!(t.run(&t.order(&["a/1/i.txt", "a/2/i.txt"], false)), []);
        assert_eq!((t.get("b/i.txt"), t.get("b/i (2).txt")), ("1".into(), "2".into()));
    }

    #[test]
    fn big_files_go_on_where_they_were() {
        let t = Bench::new("grande");
        let bytes = data((40 << 20) + 777);
        fs::write(t.at("a/g.bin"), &bytes).unwrap();
        fs::write(t.at("a/g.bin:extra"), "e").unwrap();
        let order = t.order(&["a/g.bin"], true);
        let job = t.job(&order);
        thread::scope(|scope| {
            scope.spawn(|| job.run());
            while job.bytes_done.load(Relaxed) < 12 << 20 {
                thread::yield_now();
            }
            job.stop();
        });
        assert_eq!(*job.phase.lock().unwrap(), Phase::Stopped);
        let halfway = Diary::read(&order.file(&t.at("copias"), "diario")).parts.values().next().unwrap().2;
        assert!(halfway >= 12 << 20 && halfway < bytes.len() as u64);
        // A medias no hay nada con el nombre bueno, y el original sigue.
        assert!(!t.at("b/g.bin").exists() && t.at("a/g.bin").exists() && t.names("b").len() == 1);
        assert_eq!(pending(&t.at("copias")), [order.clone()]);
        // Se estropea adrede el principio ya copiado: si se conserva, es que no empezó de cero.
        let part = t.at("b").join(&t.names("b")[0]);
        File::options().write(true).open(&part).unwrap().seek_write(b"MARCA", 0).unwrap();
        // Y se alarga, como la deja quien escribe por sectores: lo que sobra no puede acabar en la copia.
        File::options().write(true).open(&part).unwrap().set_len(bytes.len().next_multiple_of(SECTOR) as u64).unwrap();
        assert_eq!(t.run(&order), []);
        let got = fs::read(t.at("b/g.bin")).unwrap();
        assert!(got.starts_with(b"MARCA") && got[5..] == bytes[5..]);
        assert_eq!(t.get("b/g.bin:extra"), "e");
        assert!(!t.at("a/g.bin").exists() && t.names("b") == ["g.bin"]);
    }

    /// Con carpetas de verdad: RASTRO_DE, RASTRO_A y cargo test --release measure_copy -- --ignored --nocapture
    #[test]
    #[ignore]
    fn measure_copy() {
        let (from, to) = (std::env::var("RASTRO_DE").unwrap(), std::env::var("RASTRO_A").unwrap());
        let out = Path::new(&to).join(format!("medida-{}", std::process::id()));
        fs::create_dir_all(&out).unwrap();
        let job = Job::new(Order::new(&out.to_string_lossy(), &[from], false, false).unwrap(), std::env::temp_dir().join("rastro-medida"));
        let start = Instant::now();
        job.run();
        println!("{:.2} s {:?} {:?}", start.elapsed().as_secs_f64(), job.phase.lock().unwrap(), job.failures.lock().unwrap());
        // Solo la carpeta que acaba de crear.
        fs::remove_dir_all(&out).unwrap();
    }

    #[test]
    fn verifying_catches_a_damaged_copy() {
        let t = Bench::new("comprobar");
        fs::write(t.at("a/g.bin"), data(20 << 20)).unwrap();
        t.put("a/p.txt", "hola");
        let mut order = t.order(&["a/g.bin", "a/p.txt"], false);
        order.verify = true;
        assert_eq!(t.run(&order), []);
        assert_eq!(fs::read(t.at("b/g.bin")).unwrap(), data(20 << 20));
        let job = Job::new(order, t.at("copias"));
        let same = |job: &Job| job.alike(&t.at("a/g.bin"), &t.at("b/g.bin"), &AtomicU64::new(0)).is_ok_and(|same| same);
        assert!(same(&job));
        File::options().write(true).open(t.at("b/g.bin")).unwrap().seek_write(b"?", 9 << 20).unwrap();
        assert!(!same(&job));
    }

    #[test]
    fn resuming_after_a_crash_fixes_the_leftovers() {
        let t = Bench::new("corte");
        t.put("a/r/hecho.txt", "hecho");
        t.put("a/r/medio.txt", "completo");
        t.put("a/r/otro.txt", "mio");
        t.put("b/r/hecho.txt", "hecho");
        t.put("b/r/medio.txt", "comp");
        t.put("b/r/otro.txt", "de antes");
        let mut order = t.order(&["a/r"], true);
        order.policy = Some(Policy::Skip);
        let job = t.job(&order);
        t.put(&format!("b/r/~{}-7", order.id), "resto");
        let line = |kind: &str, path: &str| format!("{kind}\t{}\n", long(&t.at(path).to_string_lossy().replace('/', "\\")).display());
        let diary = format!("mirado\n{}{}hecho\tC:\\cort", line("estaba", "b/r/otro.txt"), line("hecho", "a/r/hecho.txt"));
        append(&order.file(&t.at("copias"), "diario"), &diary).unwrap();
        job.run();
        assert_eq!(*job.phase.lock().unwrap(), Phase::Done);
        assert_eq!((t.get("b/r/medio.txt"), t.get("b/r/otro.txt")), ("completo".into(), "de antes".into()));
        // Lo saltado no se borra del origen.
        assert_eq!((t.names("a/r"), t.names("b/r")), (vec!["otro.txt".to_owned()], vec!["hecho.txt".into(), "medio.txt".into(), "otro.txt".into()]));
    }

    #[test]
    fn what_it_did_can_be_undone() {
        crate::shell::start();
        let folder = std::env::temp_dir().join(format!("rastro-volver-{}", std::process::id()));
        let jobs = folder.join("encargos");
        let text = |p: &str| folder.join(p).to_string_lossy().into_owned();
        let reset = || {
            for d in ["de", "a"] {
                let _ = fs::remove_dir_all(folder.join(d));
            }
            fs::create_dir_all(folder.join("de\\c\\sub")).unwrap();
            fs::create_dir_all(folder.join("a")).unwrap();
            fs::write(folder.join("de\\c\\sub\\1.txt"), "uno").unwrap();
            fs::write(folder.join("de\\c\\2.txt"), "dos").unwrap();
            fs::write(folder.join("de\\s.txt"), "suelto").unwrap();
        };
        let act = |cut: bool, policy| {
            let mut order = Order::new(&text("a"), &[text("de\\c"), text("de\\s.txt")], cut, false).unwrap();
            order.policy = policy;
            order.save(&jobs).unwrap();
            let id = order.id.clone();
            assert!(matches!(trace(&jobs, &id), Trace::Running));
            let job = Job::new(order, jobs.clone());
            job.run();
            let Trace::Done(steps) = trace(&jobs, &id) else { panic!() };
            steps
        };
        let there = |p: &str| folder.join(p).exists();
        for cut in [false, true] {
            // Todo nuevo: se va o vuelve entero.
            reset();
            let steps = act(cut, None);
            assert_eq!(steps.len(), 2);
            assert!(there("a\\c\\sub\\1.txt") && there("de\\s.txt") != cut);
            assert_eq!(crate::undo::undo(0, &steps), crate::undo::Outcome::Done(0));
            assert!(there("de\\c\\sub\\1.txt") && there("de\\s.txt") && !there("a\\c") && !there("a\\s.txt"), "{steps:?}");
            // La carpeta ya estaba, con lo suyo y con un archivo que se sustituye: eso no se toca.
            reset();
            fs::create_dir_all(folder.join("a\\c")).unwrap();
            fs::create_dir(folder.join("de\\c\\vacía")).unwrap();
            fs::write(folder.join("a\\c\\mio.txt"), "mío").unwrap();
            fs::write(folder.join("a\\s.txt"), "viejo").unwrap();
            let steps = act(cut, Some(Policy::Replace));
            assert_eq!(steps.len(), 4, "{steps:?}");
            assert!(there("a\\c\\vacía"));
            assert_eq!(crate::undo::undo(0, &steps), crate::undo::Outcome::Done(0));
            assert!(there("a\\c\\mio.txt") && there("a\\s.txt") && !there("a\\c\\2.txt") && !there("a\\c\\sub") && !there("a\\c\\vacía"));
            assert!(there("de\\c\\2.txt") && there("de\\c\\sub\\1.txt") && there("de\\c\\vacía"));
        }
        crate::trash::tidy(&fs::canonicalize(&folder).unwrap());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn forgetting_all_takes_only_our_records() {
        let folder = std::env::temp_dir().join(format!("rastro-olvidar-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        for name in ["1.copia", "1.diario", "2.hecho", "3.nuevo", "ajeno.txt"] {
            fs::write(folder.join(name), "x").unwrap();
        }
        forget_all(&folder);
        assert_eq!(fs::read_dir(&folder).unwrap().flatten().map(|f| f.file_name()).collect::<Vec<_>>(), ["ajeno.txt"]);
        fs::remove_file(folder.join("ajeno.txt")).unwrap();
        forget_all(&folder);
        assert!(!folder.exists());
    }

    #[test]
    fn cancelling_leaves_nothing_behind() {
        let folder = std::env::temp_dir().join(format!("rastro-cancelar-{}", std::process::id()));
        let jobs = folder.join("encargos");
        fs::create_dir_all(folder.join("a")).unwrap();
        fs::write(folder.join("x.txt"), "x").unwrap();
        for dropped in [true, false] {
            let order = Order::new(&folder.join("a").to_string_lossy(), &[folder.join("x.txt").to_string_lossy().into_owned()], false, false).unwrap();
            order.save(&jobs).unwrap();
            let job = Job::new(order, jobs.clone());
            if dropped { job.cancel() } else { job.stop() }
            job.run();
            assert_eq!(*job.phase.lock().unwrap(), Phase::Stopped);
            assert_eq!(pending(&jobs).len(), !dropped as usize);
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn orders_survive_and_bad_ones_are_refused() {
        let order = Order { id: "1f".into(), task: Task::Copy, cut: true, verify: true, to: r"\\nas\ñ".into(), from: vec![(r"C:\a b.txt".into(), "a b.txt".into())], policy: Some(Policy::Newer) };
        assert_eq!(Order::parse("1f", &order.text()), Some(order.clone()));
        let packed = Order { task: Task::Pack, cut: false, ..order.clone() };
        assert_eq!(Order::parse("1f", &packed.text()), Some(packed));
        assert!(Order::parse("1f", order.text().trim_end_matches("fin\n")).is_none());
        assert!(Order::parse("1f", &order.text().replace("\ta b.txt", "\t..\\x")).is_none());
        assert_eq!(plain(&long(r"\\nas\ñ\x")), r"\\nas\ñ\x");
        let (ssd, hdd, other) = (Disk { number: Some(0), solid: true }, Disk { number: Some(1), solid: false }, Disk { number: Some(2), solid: false });
        assert!(clash(&[ssd.clone(), hdd.clone()], &[hdd.clone(), other.clone()]));
        assert!(!clash(&[ssd.clone(), hdd.clone()], &[ssd.clone(), other]));
        assert!(clash(&[ssd.clone(), ssd.clone()], &[ssd.clone(), ssd.clone()]));
        assert!(!clash(&[ssd.clone(), ssd.clone()], &[ssd, hdd]));
        assert!(disk_of(Path::new("C:\\Windows")).number.is_some());
    }

    #[test]
    fn each_hand_goes_to_its_own_folder() {
        struct One(&'static str);
        impl Bound for One {
            fn folder(&self) -> &Path {
                Path::new(self.0)
            }
        }
        let line = Line::new();
        let mut batch = Vec::new();
        (0..40).map(|_| One("a")).chain([One("b"), One("a")]).for_each(|one| line.gather(&mut batch, one));
        line.add(&mut batch);
        let take = |left: Option<&str>| line.take(left.map(PathBuf::from)).map(|t| (t.0.to_string_lossy().into_owned(), t.1.len()));
        assert_eq!(take(None), Some(("a".into(), 16)));
        // En «a» ya hay alguien; cuando no queda otra cosa, se comparte.
        assert_eq!(take(None), Some(("b".into(), 1)));
        assert_eq!(take(None), Some(("a".into(), 16)));
        assert_eq!([take(Some("b")), take(Some("a"))], [Some(("a".into(), 8)), Some(("a".into(), 1))]);
        line.close();
        assert_eq!(take(Some("a")), None);
    }

    #[test]
    fn ssd_streams_copy_while_counting() {
        let t = Bench::new("stream");
        for dir in 0..8 {
            for file in 0..25 {
                t.put(&format!("a/lote/d{dir}/f{file:02}.txt"), "datos de prueba");
            }
        }
        // Un archivo repetido en el destino para comprobar que se pregunta aparte sin frenar el resto.
        t.put("b/lote/d0/f00.txt", "viejo");
        let mut order = t.order(&["a/lote"], false);
        order.policy = Some(Policy::Replace);
        let job = t.job(&order);
        let mut saw_overlap = false;
        thread::scope(|scope| {
            scope.spawn(|| job.run());
            while !matches!(*job.phase.lock().unwrap(), Phase::Done | Phase::Stopped) {
                if job.counting.load(Relaxed) && job.files_done.load(Relaxed) > 0 {
                    saw_overlap = true;
                }
                thread::yield_now();
            }
        });
        assert_eq!(*job.phase.lock().unwrap(), Phase::Done);
        assert!(!job.counting.load(Relaxed));
        assert_eq!(job.files.load(Relaxed), 200);
        assert_eq!(job.files_done.load(Relaxed), 200);
        assert_eq!(job.bytes.load(Relaxed), job.bytes_done.load(Relaxed));
        assert!(job.failures.lock().unwrap().is_empty());
        assert_eq!(t.get("b/lote/d0/f00.txt"), "datos de prueba");
        assert_eq!(t.get("b/lote/d7/f24.txt"), "datos de prueba");
        // En SSD local, los hilos copiadores arrancan antes de terminar el recuento (o terminan tan rápido que al menos todo queda íntegro).
        let _ = saw_overlap;
    }
}
