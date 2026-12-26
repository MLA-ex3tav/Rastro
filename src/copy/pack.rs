//! Extraer y comprimir. Se trabaja aparte, en algo oculto junto al destino, y solo al acabar se le pone el nombre:
//! nunca se sustituye nada ni queda a medias con el nombre bueno.

use std::{
    io::{BufWriter, Read, Seek, SeekFrom},
    os::windows::fs::FileExt,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, mpsc::SyncSender},
};

use rayon::prelude::*;
use windows_sys::Win32::System::{
    Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL},
    Time::{SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime},
};
use zip::{CompressionMethod, DateTime, ExtraField, ZipArchive, result::ZipError};

use super::*;
use crate::{
    archive::{self, Event, Kind, Reading, State},
    style,
};
use zipped::{Head, Zipped, crc, deflate};

mod zipped;

/// Hasta aquí se prepara en memoria, y varios a la vez.
const SMALL: u64 = 8 << 20;
/// Lo extraído que puede estar esperando a que se escriba.
const WAITING: usize = 128 << 20;
/// Lo que se comprime de una tanda.
const LOAD: u64 = 32 << 20;
/// Los trozos en que se parte uno grande.
const CHUNK: usize = 1 << 20;
const COUNT: usize = 512;
/// Lo que ya viene comprimido solo se guarda: apretarlo más gasta tiempo y no baja nada.
const TIGHT: &[&str] = &[
    "zip", "7z", "rar", "gz", "bz2", "xz", "zst", "cab", "jpg", "jpeg", "png", "gif", "webp", "heic", "avif", "mp3", "m4a", "aac", "ogg", "opus", "flac", "wma", "mp4", "m4v", "mkv",
    "mov", "avi", "webm", "wmv", "docx", "xlsx", "pptx", "odt", "epub", "apk", "jar", "msi", "woff2",
];

impl Order {
    pub fn unpack(path: &str) -> Result<Order, &'static str> {
        let source = Path::new(path);
        let (Some(folder), Some(name)) = (source.parent(), source.file_name()) else { return Err(t!("No se encuentra el archivo", "File not found")) };
        let from = vec![(path.to_owned(), archive::stem(&name.to_string_lossy()))];
        Ok(Order { task: Task::Unpack, to: folder.to_string_lossy().into_owned(), from, ..Order::empty() })
    }

    /// Extrae un archivo comprimido dentro de `folder`.
    pub fn unpack_to(path: &str, folder: &str) -> Result<Order, &'static str> {
        let mut order = Order::unpack(path)?;
        order.to = folder.to_owned();
        Ok(order)
    }

    /// Todo lo elegido, en un ZIP dentro de `folder`.
    pub fn pack(sources: &[String], folder: &str) -> Result<Order, &'static str> {
        let (mut from, mut used) = (Vec::new(), HashSet::new());
        for path in sources {
            let Some(name) = Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()) else { return Err(t!("Un disco entero no se comprime así: entra y elige lo que quieras", "A whole drive can't be compressed like this: open it and choose what you want")) };
            let dir = long(path).is_dir();
            // En los resultados de una búsqueda puede haber varios con el mismo nombre.
            let name = names(&name, dir).find(|n| !used.contains(&n.to_lowercase())).unwrap();
            used.insert(name.to_lowercase());
            from.push((path.clone(), name));
        }
        let base = match sources {
            [] => return Err(t!("No hay nada elegido", "Nothing is selected")),
            [one] if long(one).is_dir() => from[0].1.clone(),
            [_] => Path::new(&from[0].1).file_stem().unwrap_or_default().to_string_lossy().into_owned(),
            _ => Path::new(folder).file_name().map_or(t!("Archivos", "Files").into(), |n| n.to_string_lossy().into_owned()),
        };
        let room = long(folder);
        let name = names(&format!("{base}.zip"), false).find(|n| !exists(&room.join(n))).unwrap();
        Ok(Order { task: Task::Pack, to: plain(&room.join(name)), from, ..Order::empty() })
    }

    fn empty() -> Order {
        Order { id: new_id(), task: Task::Copy, cut: false, verify: false, to: String::new(), from: vec![], policy: None }
    }

    /// Dónde se trabaja hasta que está listo.
    fn scratch(&self) -> Option<PathBuf> {
        let to = long(&self.to);
        match self.task {
            Task::Copy => None,
            Task::Unpack => Some(to.join(format!("~{}-extraer", self.id))),
            Task::Pack => Some(to.with_file_name(format!("~{}-comprimir", self.id))),
        }
    }

    /// Lo que hubiera a medias. Es nuestro: lleva el número del encargo.
    pub(super) fn sweep_scratch(&self) {
        if let Some(path) = self.scratch() {
            let _ = if self.task == Task::Unpack { fs::remove_dir_all(path) } else { fs::remove_file(path) };
        }
    }
}

/// "foto.jpg", "foto (2).jpg", "foto (3).jpg"…
fn names(name: &str, dir: bool) -> impl Iterator<Item = String> {
    std::iter::once(name.to_owned()).chain((2..).map(move |i| with_tail(name, &format!(" ({i})"), dir)))
}

fn show(path: &Path, visible: bool) {
    unsafe { SetFileAttributesW(wide_path(path).as_ptr(), if visible { FILE_ATTRIBUTE_NORMAL } else { FILE_ATTRIBUTE_HIDDEN }) };
}

/// Dónde va algo de un archivo comprimido. `None` si pretende salirse de la carpeta.
fn inside(name: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for part in name.split(['/', '\\']) {
        match part {
            "" | "." => continue,
            ".." => return None,
            _ => {}
        }
        let mut part: String = part.chars().map(|c| if c.is_control() || r#"<>:"|?*"#.contains(c) { '_' } else { c }).collect();
        part.truncate(part.trim_end_matches([' ', '.']).len());
        let device = part.split('.').next().unwrap_or_default().trim_end().to_uppercase();
        let numbered = |kind: &str| device.strip_prefix(kind).is_some_and(|n| n.chars().count() == 1 && n.chars().all(|c| c.is_ascii_digit() || "¹²³".contains(c)));
        if part.is_empty() || matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || numbered("COM") || numbered("LPT") {
            part.insert(0, '_');
        }
        out.push(part);
    }
    Some(out)
}

/// Escribe, y si el disco se llena o se desconecta espera a que la persona lo arregle.
struct Patient<'a> {
    file: File,
    job: &'a Job,
    path: &'a Path,
}

impl Write for Patient<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        loop {
            if !self.job.go_on() {
                return Err(io::Error::other(t!("Cancelado", "Cancelled")));
            }
            let error = match self.file.write(bytes) {
                Err(error) => error,
                done => return done,
            };
            let code = error.raw_os_error().unwrap_or(ERROR_IO_DEVICE as i32);
            let waited = match self.job.trouble(error, self.path, self.path) {
                Trouble::All(reason) => self.job.wait_in(Phase::Halted(reason)).is_ok(),
                _ => false,
            };
            if !waited {
                return Err(io::Error::from_raw_os_error(code));
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Seek for Patient<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.file.seek(to)
    }
}

/// Un archivo extraído que cabe en memoria.
struct Small {
    name: String,
    to: PathBuf,
    bytes: Vec<u8>,
    modified: Option<i64>,
}

/// Un trozo del ZIP a mano. Cada hilo tiene el suyo sobre el mismo archivo abierto.
struct Window {
    file: Arc<File>,
    len: u64,
    at: u64,
    held: Vec<u8>,
    from: u64,
}

impl Clone for Window {
    fn clone(&self) -> Window {
        Window { file: self.file.clone(), len: self.len, at: self.at, held: Vec::new(), from: 0 }
    }
}

impl Read for Window {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        if self.at < self.from || self.at >= self.from + self.held.len() as u64 {
            self.held.resize(256 << 10, 0);
            let got = self.file.seek_read(&mut self.held, self.at);
            self.held.truncate(*got.as_ref().unwrap_or(&0));
            self.from = self.at;
            got?;
        }
        let ready = &self.held[(self.at - self.from) as usize..];
        let n = ready.len().min(into.len());
        into[..n].copy_from_slice(&ready[..n]);
        self.at += n as u64;
        Ok(n)
    }
}

impl Seek for Window {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
            SeekFrom::End(by) => self.len.checked_add_signed(by),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

/// Un archivo de dentro de un ZIP.
struct Packing {
    index: usize,
    name: String,
    to: PathBuf,
    size: u64,
    packed: u64,
    modified: Option<i64>,
}

/// Uno grande: mientras se escribe un trozo, ya se está descomprimiendo el siguiente.
/// Por fuera, lo que falle al escribir; por dentro, lo que falle al leer.
fn pour_big(zip: &mut ZipArchive<Window>, entry: &Packing, mut write: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<Result<(), Option<io::Error>>> {
    let (send, ready) = sync_channel::<Vec<u8>>(4);
    let (back, spare) = channel::<Vec<u8>>();
    thread::scope(|scope| {
        let reading = scope.spawn(move || {
            let mut from = match zip.by_index(entry.index) {
                Ok(from) => from,
                Err(ZipError::Io(error)) => return Err(Some(error)),
                Err(_) => return Err(None),
            };
            let mut size = 0;
            loop {
                let mut buffer = spare.try_recv().unwrap_or_default();
                buffer.resize(1 << 20, 0);
                let mut full = 0;
                while full < buffer.len() {
                    match from.read(&mut buffer[full..]) {
                        Ok(0) => break,
                        Ok(n) => full += n,
                        Err(error) => return Err(Some(error)),
                    }
                }
                size += full as u64;
                if size > entry.size {
                    return Err(None);
                }
                let last = full < buffer.len();
                buffer.truncate(full);
                // Si quien escribe lo ha dejado, ya da igual.
                if send.send(buffer).is_err() || last {
                    return if size == entry.size { Ok(()) } else { Err(None) };
                }
            }
        });
        let mut wrote = Ok(());
        for buffer in ready {
            wrote = write(&buffer);
            if wrote.is_err() {
                break;
            }
            let _ = back.send(buffer);
        }
        let read = reading.join().unwrap_or(Err(None));
        wrote.map(|()| read)
    })
}

impl Bound for Packing {
    fn folder(&self) -> &Path {
        self.to.parent().unwrap_or(&self.to)
    }
}

/// Lo que hay que sacar de un ZIP corriente.
struct Plan {
    zip: ZipArchive<Window>,
    folders: Vec<PathBuf>,
    files: Vec<Packing>,
    /// Lo que no se saca, y por qué.
    links: Vec<(String, String)>,
    locked: bool,
}

impl Plan {
    /// `None` si tiene algo fuera de lo normal: de eso se ocupa el ayudante, que entiende mucho más.
    fn of(source: &Path) -> Option<Plan> {
        // Lo ha podido hacer cualquiera: si rompe el lector, tampoco pasa nada.
        catch_unwind(|| Plan::read(source)).ok().flatten()
    }

    fn read(source: &Path) -> Option<Plan> {
        let mut file = open_source(source, FILE_FLAG_RANDOM_ACCESS).ok()?;
        let len = file.metadata().ok()?.len();
        let mut mark = [0; 4];
        file.read_exact(&mut mark).ok()?;
        if mark != *b"PK\x03\x04" {
            return None;
        }
        // Cuántas cosas dice que lleva. Si hay nombres repetidos, la biblioteca solo da una de ellas.
        let mut tail = vec![0; len.min(22 + 0xFFFF) as usize];
        file.seek(SeekFrom::End(-(tail.len() as i64))).ok()?;
        file.read_exact(&mut tail).ok()?;
        let end = tail.windows(4).rposition(|w| w == b"PK\x05\x06")?;
        let count = u16::from_le_bytes(tail.get(end + 10..end + 12)?.try_into().ok()?);
        let zip = ZipArchive::new(Window { file: Arc::new(file), len, at: 0, held: Vec::new(), from: 0 }).ok()?;
        if count != 0xFFFF && count as usize != zip.len() {
            return None;
        }
        let mut plan = Plan { zip, folders: vec![], files: vec![], links: vec![], locked: false };
        let (mut folders, mut names) = (HashSet::new(), HashSet::new());
        for index in 0..plan.zip.len() {
            let entry = plan.zip.by_index_data(index).ok()?;
            let name = entry.name().ok()?.into_owned();
            // Los antiguos escriben las tildes como MS-DOS.
            if entry.name_raw() != name.as_bytes() || !matches!(entry.compression(), CompressionMethod::Stored | CompressionMethod::Deflated) {
                return None;
            }
            plan.locked |= entry.encrypted();
            let Some(to) = inside(&name) else {
                plan.links.push((name, t!("Quería salirse de la carpeta", "It tried to write outside the folder").into()));
                continue;
            };
            if entry.is_symlink() {
                plan.links.push((name, t!("Es un enlace, y no se extrae", "It's a link, so it isn't extracted").into()));
                continue;
            }
            let dir = entry.is_dir() || name.ends_with('\\');
            let folder = if dir { Some(to.as_path()) } else { to.parent() };
            for folder in folder.into_iter().flat_map(Path::ancestors).filter(|f| !f.as_os_str().is_empty()) {
                if !folders.insert(folder.to_string_lossy().to_lowercase()) {
                    break;
                }
                plan.folders.push(folder.to_owned());
            }
            if dir || to.as_os_str().is_empty() {
                continue;
            }
            // Dos que aquí serían el mismo ("a.txt" y "A.txt") van en orden, uno detrás de otro.
            if !names.insert(to.to_string_lossy().to_lowercase()) {
                return None;
            }
            let modified = entry.last_modified().and_then(seconds);
            plan.files.push(Packing { index, name, to, size: entry.size(), packed: entry.compressed_size(), modified });
        }
        names.is_disjoint(&folders).then_some(plan)
    }
}

/// De la hora de aquí, como la guarda un ZIP, a segundos desde 1970.
fn seconds(time: DateTime) -> Option<i64> {
    let local = SYSTEMTIME {
        wYear: time.year(), wMonth: time.month() as u16, wDayOfWeek: 0, wDay: time.day() as u16, wHour: time.hour() as u16, wMinute: time.minute() as u16, wSecond: time.second() as u16, wMilliseconds: 0,
    };
    let (mut utc, mut ticks) = (local, FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 });
    let known = unsafe { TzSpecificLocalTimeToSystemTime(null(), &local, &mut utc) != 0 && SystemTimeToFileTime(&utc, &mut ticks) != 0 };
    known.then(|| ((ticks.dwHighDateTime as u64) << 32 | ticks.dwLowDateTime as u64) as i64 / 10_000_000 - 11_644_473_600)
}

/// Lo que se va a comprimir.
struct Piece {
    from: PathBuf,
    name: String,
    size: u64,
    modified: u64,
    dir: bool,
}

impl Job {
    /// Se cuenta por qué no salió, y el encargo termina.
    fn refuse(&self, path: &Path, reason: String) -> Result<(), Trouble> {
        self.fail(path, reason);
        Ok(())
    }

    fn halted(&self) -> Result<(), Trouble> {
        if self.go_on() { Ok(()) } else { Err(Trouble::Stopped) }
    }

    /// Repite algo mientras el problema sea del disco entero.
    fn insist<T>(&self, path: &Path, act: impl Fn() -> io::Result<T>) -> Result<T, Trouble> {
        loop {
            match act() {
                Ok(done) => return Ok(done),
                Err(error) => match self.trouble(error, path, path) {
                    Trouble::All(reason) => self.wait_in(Phase::Halted(reason))?,
                    other => return Err(other),
                },
            }
        }
    }

    /// Le pone el nombre bueno, sin sustituir nunca a otro.
    fn settle(&self, order: &Order, from: &Path, folder: &Path, name: &str) -> Result<(), Trouble> {
        let dir = from.is_dir();
        let mut tries = 0;
        for name in names(name, dir) {
            let to = folder.join(&name);
            loop {
                let Err(error) = rename(from, &to, false) else {
                    order.record(&self.folder, &[Step::Remove(plain(&to))]);
                    return Ok(());
                };
                let code = error.raw_os_error().unwrap_or(0) as u32;
                if matches!(code, ERROR_ALREADY_EXISTS | ERROR_FILE_EXISTS) || exists(&to) {
                    break;
                }
                // El antivirus suele estar mirando lo recién escrito.
                if matches!(code, ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION) && tries < 30 {
                    tries += 1;
                    thread::sleep(Duration::from_millis(100));
                    continue;
                }
                match self.trouble(error, from, &to) {
                    Trouble::All(reason) => self.wait_in(Phase::Halted(reason))?,
                    other => return Err(other),
                }
            }
        }
        unreachable!()
    }

    pub(super) fn unpack(&self, order: &Order) -> Result<(), Trouble> {
        let (source, stem) = (long(&order.from[0].0), &order.from[0].1);
        let (to, room) = (long(&order.to), order.scratch().unwrap());
        order.sweep_scratch();
        let file = match File::open(&source) {
            Ok(file) => file,
            Err(error) => return self.refuse(&source, describe(&error)),
        };
        self.bytes.store(file.metadata().map_or(0, |m| m.len()), Relaxed);
        match self.insist(&to, || fs::create_dir(&room)) {
            Err(Trouble::File(reason)) => return self.refuse(&source, reason),
            other => other?,
        }
        show(&room, false);
        self.set(Phase::Copying);
        // Un ZIP corriente se saca aquí, varios archivos a la vez; lo demás, con el ayudante.
        let poured = match Plan::of(&source) {
            Some(plan) => self.pour_zip(&source, plan, &room),
            None => self.pour(&source, file, &room, stem),
        };
        let locked = match poured {
            Ok(locked) => locked,
            Err(trouble) => {
                order.sweep_scratch();
                return Err(trouble);
            }
        };
        if locked {
            order.sweep_scratch();
            return self.refuse(&source, t!("Tiene contraseña: ábrelo con el programa con el que se hizo", "It has a password: open it with the program that created it").into());
        }
        let mut found: Vec<PathBuf> = fs::read_dir(&room).into_iter().flatten().flatten().map(|f| f.path()).collect();
        let done = match (found.pop(), found.is_empty()) {
            (None, _) => {
                order.sweep_scratch();
                if self.failures.lock().unwrap().is_empty() {
                    self.fail(&source, t!("No tiene nada dentro", "There's nothing inside").into());
                }
                return Ok(());
            }
            // Una sola cosa no necesita otra carpeta alrededor.
            (Some(one), true) => self.settle(order, &one, &to, &one.file_name().unwrap_or_default().to_string_lossy()).map(|()| order.sweep_scratch()),
            _ => {
                show(&room, true);
                self.settle(order, &room, &to, stem)
            }
        };
        if let Err(Trouble::File(reason)) = done {
            // Extraído está: que al menos se vea.
            show(&room, true);
            self.fail(&room, tf!("No se le pudo poner su nombre. {reason}", "It couldn't be given its name. {reason}", reason = reason));
            return Ok(());
        }
        done
    }

    /// Saca un ZIP con varias manos. Dice si tenía contraseña.
    fn pour_zip(&self, source: &Path, plan: Plan, room: &Path) -> Result<bool, Trouble> {
        let Plan { zip, folders, files, links, locked } = plan;
        if locked {
            return Ok(true);
        }
        let mark = fs::read(format!("{}:Zone.Identifier", source.display())).ok().filter(|m| m.len() < 64 << 10);
        let mark = mark.as_deref();
        for (name, reason) in links {
            self.fail(Path::new(&name), reason);
        }
        for folder in folders {
            match self.insist(room, || fs::create_dir_all(room.join(&folder))) {
                Err(Trouble::File(reason)) => self.fail(&folder, reason),
                other => other?,
            }
        }
        let len = self.bytes.load(Relaxed);
        let solid = disk_of(room).solid && disk_of(source).solid;
        let one = |zip: &mut ZipArchive<Window>, entry: &Packing, buffer: &mut [u8]| -> Result<(), Trouble> {
            let before = AtomicU64::new(0);
            let mut hurt = None;
            // La fecha exacta, si la trae, va junto al archivo.
            let exact = || zip.by_index_raw(entry.index).ok()?.extra_data_fields().find_map(|f| if let ExtraField::ExtendedTimestamp(t) = f { t.mod_time() } else { None });
            let modified = catch_unwind(AssertUnwindSafe(exact)).ok().flatten().map(i64::from).or(entry.modified);
            let done = self.keep(&entry.name, &room.join(&entry.to), modified, mark, |out| {
                // Lo que falle al leer se cuenta aquí; lo que falle al escribir, en `keep`.
                let mut pour = || -> io::Result<Result<(), Option<io::Error>>> {
                    let count = |n: usize| {
                        // Se cuenta lo leído del ZIP, que es lo que se sabe de antemano.
                        let part = (entry.packed as f64 * n as f64 / entry.size as f64) as u64;
                        before.fetch_add(part, Relaxed);
                        self.bytes_done.fetch_add(part, Relaxed);
                    };
                    if entry.size > SMALL {
                        return pour_big(zip, entry, |bytes| out.write_all(bytes).map(|()| count(bytes.len())));
                    }
                    let mut from = match zip.by_index(entry.index) {
                        Ok(from) => from,
                        Err(ZipError::Io(error)) => return Ok(Err(Some(error))),
                        Err(_) => return Ok(Err(None)),
                    };
                    let mut size = 0;
                    loop {
                        match from.read(buffer) {
                            Ok(0) => return Ok(if size == entry.size { Ok(()) } else { Err(None) }),
                            Ok(n) if size + n as u64 > entry.size => return Ok(Err(None)),
                            Ok(n) => {
                                out.write_all(&buffer[..n])?;
                                size += n as u64;
                                count(n);
                            }
                            Err(error) => return Ok(Err(Some(error))),
                        }
                    }
                };
                let error = match catch_unwind(AssertUnwindSafe(&mut pour)) {
                    Ok(Ok(Ok(()))) => return Ok(true),
                    Ok(Err(error)) => return Err(error),
                    Ok(Ok(Err(error))) => error,
                    Err(_) => None,
                };
                hurt = Some(error.filter(|e| e.raw_os_error().is_some()).map_or(t!("Está dañado", "It's damaged").into(), |e| describe(&e)));
                Ok(false)
            });
            if let Some(reason) = hurt.filter(|_| !self.stopped()) {
                self.fail(Path::new(&entry.name), reason);
            }
            self.bytes_done.fetch_add(entry.packed.saturating_sub(before.load(Relaxed)), Relaxed);
            done
        };
        // Los grandes primero: si quedaran para el final, una mano trabajaría sola.
        let (big, small): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| f.size > SMALL);
        let (mut some, alone) = if solid { (big, vec![]) } else { (vec![], big) };
        some.sort_by_key(|f| std::cmp::Reverse(f.size));
        some.extend(small);
        // Uno grande va solo; los pequeños, juntos los de cada carpeta.
        let (count, line, mut batch) = (some.len(), Line::new(), Vec::new());
        for one in some {
            let big = one.size > SMALL;
            line.gather(&mut batch, one);
            if big {
                line.add(&mut batch);
            }
        }
        line.add(&mut batch);
        line.close();
        let hands = if solid { SOLID_HANDS } else { MOVING_HANDS };
        thread::scope(|scope| {
            let hands: Vec<_> = (0..hands.min(count))
                .map(|_| {
                    let mut zip = zip.clone();
                    let (line, one) = (&line, &one);
                    scope.spawn(move || {
                        let mut buffer = vec![0; 256 << 10];
                        let mut folder = None;
                        while let Some((place, batch)) = line.take(folder.take()) {
                            batch.iter().try_for_each(|entry| one(&mut zip, entry, &mut buffer))?;
                            folder = Some(place);
                        }
                        Ok(())
                    })
                })
                .collect();
            hands.into_iter().map(|h| h.join().unwrap()).collect::<Result<Vec<()>, Trouble>>()
        })?;
        // En un disco mecánico, de uno en uno.
        let (mut zip, mut buffer) = (zip, vec![0; 1 << 20]);
        alone.iter().try_for_each(|entry| one(&mut zip, entry, &mut buffer))?;
        self.halted()?;
        self.bytes_done.store(len, Relaxed);
        Ok(false)
    }

    /// Saca todo a `room`. Dice si tenía contraseña.
    fn pour(&self, source: &Path, file: File, room: &Path, stem: &str) -> Result<bool, Trouble> {
        let mut reading = match Reading::start(file, true) {
            Ok(reading) => reading,
            Err(_) => {
                self.fail(source, t!("No se pudo empezar a leer", "Couldn't start reading it").into());
                return Ok(false);
            }
        };
        // Si vino de Internet, lo de dentro también.
        let mark = fs::read(format!("{}:Zone.Identifier", source.display())).ok().filter(|m| m.len() < 64 << 10);
        let mark = mark.as_deref();
        let (send, small) = channel::<Small>();
        let (small, room_left) = (Mutex::new(small), (Mutex::new(WAITING), Condvar::new()));
        let over = AtomicBool::new(false);
        let hands = if disk_of(room).solid { SOLID_HANDS } else { MOVING_HANDS };
        thread::scope(|scope| {
            for _ in 0..hands {
                scope.spawn(|| {
                    loop {
                        let next = small.lock().unwrap().recv();
                        let Ok(Small { name, to, bytes, modified }) = next else { return };
                        let _ = self.keep(&name, &to, modified, mark, |out| out.write_all(&bytes).map(|()| true));
                        *room_left.0.lock().unwrap() += bytes.len();
                        room_left.1.notify_one();
                    }
                });
            }
            let leash = reading.leash();
            let over = &over;
            scope.spawn(move || {
                // El ayudante puede estar pensando un buen rato sin decir nada.
                while !over.load(Relaxed) {
                    if self.stopped() {
                        return leash.cut();
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            });
            let result = self.receive(&mut reading, source, room, stem, mark, |small: Small| {
                let mut left = room_left.1.wait_while(room_left.0.lock().unwrap(), |left| *left < small.bytes.len()).unwrap();
                *left -= small.bytes.len();
                let _ = send.send(small);
            });
            over.store(true, Relaxed);
            drop(send);
            result
        })
    }

    fn receive(&self, reading: &mut Reading, source: &Path, room: &Path, stem: &str, mark: Option<&[u8]>, send: impl Fn(Small)) -> Result<bool, Trouble> {
        let len = self.bytes.load(Relaxed);
        let broken = || self.fail(source, t!("Está dañado o incompleto, o Windows no sabe abrirlo", "It's damaged or incomplete, or Windows can't open it").into());
        let mut made = HashSet::new();
        loop {
            self.halted()?;
            let event = reading.next();
            self.halted()?;
            let (name, kind, modified) = match event {
                Ok(Event::Entry { name, kind, modified, .. }) => (if name.is_empty() { stem.to_owned() } else { name }, kind, modified),
                Ok(Event::End(State::Fine)) => return Ok(false),
                Ok(Event::End(State::Locked)) => return Ok(true),
                // El ayudante se ha caído, o cuenta algo sin sentido.
                _ => {
                    broken();
                    return Ok(false);
                }
            };
            let to = inside(&name);
            let folder = match (&to, kind) {
                (Some(to), Kind::Folder) => Some(to.as_path()),
                (Some(to), Kind::File) => to.parent(),
                _ => None,
            };
            let mut problem = match (&to, kind) {
                (None, _) => Some(t!("Quería salirse de la carpeta", "It tried to write outside the folder").to_owned()),
                (_, Kind::Other) => Some(t!("Es un enlace, y no se extrae", "It's a link, so it isn't extracted").into()),
                _ => None,
            };
            if let Some(folder) = folder.filter(|f| !made.contains(*f)) {
                match self.insist(room, || fs::create_dir_all(room.join(folder))) {
                    Ok(()) => drop(made.insert(folder.to_owned())),
                    Err(Trouble::File(reason)) => problem = Some(reason),
                    Err(trouble) => return Err(trouble),
                }
            }
            if kind != Kind::File {
                if let Some(problem) = problem {
                    self.fail(Path::new(&name), problem);
                }
                continue;
            }
            // Lo que no se puede guardar también hay que leerlo, para llegar al siguiente.
            let to = to.filter(|t| problem.is_none() && !t.as_os_str().is_empty()).map(|t| room.join(t));
            let mut read = |out: Option<&mut dyn Write>, held: &mut Vec<u8>, most: usize| -> io::Result<Option<State>> {
                let mut out = out;
                loop {
                    match reading.next()? {
                        Event::Data(bytes, at) => {
                            self.bytes_done.store(at.min(len), Relaxed);
                            match &mut out {
                                Some(out) => out.write_all(&bytes)?,
                                None => held.extend(bytes),
                            }
                            if out.is_none() && held.len() > most {
                                return Ok(None);
                            }
                        }
                        Event::Close(state) => return Ok(Some(state)),
                        _ => return Err(io::ErrorKind::InvalidData.into()),
                    }
                    if !self.go_on() {
                        return Err(io::Error::other(t!("Cancelado", "Cancelled")));
                    }
                }
            };
            let mut bytes = Vec::new();
            let state = match (to, read(None, &mut bytes, SMALL as usize)) {
                (_, Err(_)) => None,
                (Some(to), Ok(Some(State::Fine))) => {
                    send(Small { name, to, bytes, modified });
                    continue;
                }
                (_, Ok(Some(state))) => Some(state),
                (Some(to), Ok(None)) => {
                    let mut last = None;
                    self.keep(&name, &to, modified, mark, |out| {
                        out.write_all(&bytes)?;
                        last = read(Some(out), &mut vec![], 0)?;
                        Ok(last == Some(State::Fine))
                    })?;
                    match last {
                        Some(state) => Some(state),
                        None => {
                            // No se pudo escribir: se lee lo que queda y se sigue con el siguiente.
                            self.halted()?;
                            read(Some(&mut io::sink()), &mut vec![], 0).ok().flatten().map(|_| State::Fine)
                        }
                    }
                }
                (None, Ok(None)) => read(Some(&mut io::sink()), &mut vec![], 0).ok().flatten(),
            };
            self.halted()?;
            match state {
                Some(State::Fine) => {}
                Some(State::Locked) => return Ok(true),
                Some(State::Damaged) => problem = problem.or(Some(t!("Está dañado", "It's damaged").into())),
                None => {
                    broken();
                    return Ok(false);
                }
            }
            if let Some(problem) = problem {
                self.fail(Path::new(&name), problem);
            }
        }
    }

    /// Escribe un archivo extraído. `fill` dice si llegó entero: si no, no se queda.
    fn keep(&self, name: &str, to: &Path, modified: Option<i64>, mark: Option<&[u8]>, fill: impl FnOnce(&mut Patient) -> io::Result<bool>) -> Result<(), Trouble> {
        self.halted()?;
        // Dos nombres distintos dentro pueden ser el mismo aquí ("a.txt" y "A.txt").
        let short = to.file_name().unwrap_or_default().to_string_lossy();
        let mut free = names(&short, false).map(|n| to.with_file_name(n));
        let mut path = free.next().unwrap();
        let create = |path: &Path| OpenOptions::new().write(true).create_new(true).open(path);
        let file = loop {
            match self.insist(&path, || create(&path)) {
                Ok(file) => break file,
                Err(Trouble::File(_)) if exists(&path) => path = free.next().unwrap(),
                Err(Trouble::File(reason)) => return self.refuse(Path::new(name), reason),
                Err(trouble) => return Err(trouble),
            }
        };
        let mut out = Patient { file, job: self, path: &path };
        let whole = fill(&mut out);
        if let (Ok(true), Some(seconds)) = (&whole, modified) {
            let _ = out.file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds.clamp(0, 1 << 37) as u64));
        }
        drop(out);
        match whole {
            Ok(true) => {
                if let Some(mark) = mark {
                    let _ = fs::write(format!("{}:Zone.Identifier", path.display()), mark);
                    if let (Some(seconds), Ok(file)) = (modified, OpenOptions::new().write(true).open(&path)) {
                        let _ = file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds.clamp(0, 1 << 37) as u64));
                    }
                }
                self.files_done.fetch_add(1, Relaxed);
                return Ok(());
            }
            Ok(false) => {}
            Err(_) if self.stopped() => return Err(Trouble::Stopped),
            // Si lo que falló fue leer, ya se cuenta aparte.
            Err(error) if error.raw_os_error().is_some() => self.fail(Path::new(name), describe(&error)),
            Err(_) => {}
        }
        let _ = fs::remove_file(&path);
        Ok(())
    }

    pub(super) fn pack(&self, order: &Order) -> Result<(), Trouble> {
        let (to, part) = (long(&order.to), order.scratch().unwrap());
        order.sweep_scratch();
        let mut pieces = Vec::new();
        for (path, name) in &order.from {
            self.gather(&long(path), name.clone(), &part, &mut pieces)?;
        }
        self.bytes.store(pieces.iter().map(|p| p.size).sum(), Relaxed);
        if pieces.is_empty() {
            return Ok(());
        }
        let create = || OpenOptions::new().read(true).write(true).create_new(true).open(&part);
        let file = match self.insist(&part, create) {
            Ok(file) => file,
            Err(Trouble::File(reason)) => return self.refuse(&to, reason),
            Err(trouble) => return Err(trouble),
        };
        show(&part, false);
        self.set(Phase::Copying);
        match self.press(&pieces, Patient { file, job: self, path: &part }) {
            Err(_) if self.stopped() => {
                order.sweep_scratch();
                return Err(Trouble::Stopped);
            }
            Err(error) => {
                order.sweep_scratch();
                return self.refuse(&to, describe(&error));
            }
            Ok(0) => {
                order.sweep_scratch();
                return Ok(());
            }
            Ok(_) => {}
        }
        show(&part, true);
        match self.settle(order, &part, to.parent().unwrap(), &to.file_name().unwrap_or_default().to_string_lossy()) {
            Err(Trouble::File(reason)) => self.refuse(&part, tf!("No se le pudo poner su nombre. {reason}", "It couldn't be given its name. {reason}", reason = reason)),
            other => other,
        }
    }

    fn gather(&self, from: &Path, name: String, part: &Path, pieces: &mut Vec<Piece>) -> Result<(), Trouble> {
        self.halted()?;
        let meta = match fs::symlink_metadata(from) {
            Ok(meta) => meta,
            Err(error) => return self.refuse(from, describe(&error)),
        };
        if meta.is_symlink() {
            return self.refuse(from, t!("Es un enlace, y no se comprime", "It's a link, so it isn't compressed").into());
        }
        if from == part {
            return Ok(());
        }
        let dir = meta.is_dir();
        pieces.push(Piece { from: from.to_owned(), name: name.clone(), size: if dir { 0 } else { meta.file_size() }, modified: meta.last_write_time(), dir });
        if !dir {
            self.files.fetch_add(1, Relaxed);
            return Ok(());
        }
        match fs::read_dir(from) {
            Ok(items) => {
                for item in items.flatten() {
                    self.gather(&item.path(), format!("{name}/{}", item.file_name().to_string_lossy()), part, pieces)?;
                }
            }
            Err(error) => self.fail(from, describe(&error)),
        }
        Ok(())
    }

    /// Escribe el ZIP y dice cuántas cosas lleva. Mientras se escribe una tanda, se comprime la siguiente con todos los núcleos.
    fn press(&self, pieces: &[Piece], out: Patient) -> io::Result<usize> {
        let mut zip = Zipped::new(BufWriter::with_capacity(1 << 20, out));
        // Por debajo de lo demás: comprimir no debe dejar el equipo atascado.
        let crew = rayon::ThreadPoolBuilder::new().start_handler(|_| unsafe { _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) }).build().map_err(io::Error::other)?;
        let (send, made) = sync_channel::<Made>(1);
        thread::scope(|scope| {
            scope.spawn(|| crew.install(move || self.squeeze(pieces, send)));
            // Si no se puede escribir, se suelta `made` y el que comprime lo deja.
            for made in made {
                if !self.go_on() {
                    return Err(io::Error::other(t!("Cancelado", "Cancelled")));
                }
                match made {
                    Made::Whole(batch) => {
                        for (piece, packed) in batch {
                            match packed {
                                Ok((crc, size, packed)) => zip.add(head(piece), crc, size, &packed)?,
                                Err(reason) => self.fail(&piece.from, reason),
                            }
                            if !piece.dir {
                                self.files_done.fetch_add(1, Relaxed);
                            }
                        }
                    }
                    Made::Begin(piece) => zip.begin(head(piece))?,
                    Made::More(parts) => parts.iter().try_for_each(|p| zip.more(p))?,
                    Made::End(piece, crc, size) => {
                        if !zip.end(crc, size)? {
                            self.fail(&piece.from, t!("Cambió mientras se comprimía", "It changed while being compressed").into());
                        }
                        self.files_done.fetch_add(1, Relaxed);
                    }
                    Made::Broken(piece, reason) => {
                        zip.abort()?;
                        self.fail(&piece.from, reason);
                        self.files_done.fetch_add(1, Relaxed);
                    }
                }
            }
            Ok(())
        })?;
        self.halted().map_err(|_| io::Error::other(t!("Cancelado", "Cancelled")))?;
        let kept = zip.len();
        let (out, end) = zip.finish()?;
        out.into_inner().map_err(|e| e.into_error())?.file.set_len(end)?;
        Ok(kept)
    }

    /// Lee y comprime todo en orden, y lo va entregando.
    fn squeeze<'a>(&self, pieces: &'a [Piece], send: SyncSender<Made<'a>>) {
        let solid = disk_of(&pieces[0].from).solid;
        let mut left = pieces;
        while let Some(first) = left.first() {
            if !self.go_on() {
                return;
            }
            if first.size > SMALL {
                left = &left[1..];
                if !self.squeeze_big(first, &send) {
                    return;
                }
                continue;
            }
            let mut load = 0;
            let fits = |p: &&Piece| {
                load += p.size;
                p.size <= SMALL && load <= LOAD
            };
            let count = left.iter().take(COUNT).take_while(fits).count().max(1);
            let (batch, later) = left.split_at(count);
            left = later;
            let one = |piece: &'a Piece, bytes: io::Result<Vec<u8>>| {
                let packed = bytes.and_then(|bytes| {
                    let packed = if tight(piece) { None } else { Some(deflate(&[], &bytes, true)?) };
                    self.bytes_done.fetch_add(piece.size, Relaxed);
                    Ok((crc(&bytes).sum(), bytes.len() as u64, packed.unwrap_or(bytes)))
                });
                (piece, packed.map_err(|e| describe(&e)))
            };
            let read = |piece: &Piece| if piece.dir { Ok(vec![]) } else { fs::read(&piece.from) };
            // En SSD cada hilo lee y comprime seguido; un disco mecánico lee de uno en uno, en el orden en que está escrito.
            let packed = if solid {
                batch.par_iter().map(|piece| one(piece, read(piece))).collect()
            } else {
                let mut order: Vec<usize> = (0..batch.len()).collect();
                order.sort_by_cached_key(|i| if batch[*i].dir { 0 } else { place(&batch[*i].from) });
                let mut bytes: Vec<_> = batch.iter().map(|_| Ok(vec![])).collect();
                order.into_iter().for_each(|i| bytes[i] = read(&batch[i]));
                batch.par_iter().zip(bytes).map(|(piece, bytes)| one(piece, bytes)).collect()
            };
            if send.send(Made::Whole(packed)).is_err() {
                return;
            }
        }
    }

    /// Uno grande, por trozos: mientras se comprimen unos se leen los siguientes. Dice si hay que seguir.
    fn squeeze_big<'a>(&self, piece: &'a Piece, send: &SyncSender<Made<'a>>) -> bool {
        let mut file = match open_source(&piece.from, FILE_FLAG_SEQUENTIAL_SCAN) {
            Ok(file) => file,
            Err(error) => return send.send(Made::Broken(piece, describe(&error))).is_ok(),
        };
        let mut read = || -> io::Result<Vec<u8>> {
            let mut bytes = Vec::with_capacity(LOAD as usize);
            (&mut file).take(LOAD).read_to_end(&mut bytes).map(|_| bytes)
        };
        let tight = tight(piece);
        let (mut before, mut sum, mut size) = (Vec::new(), crc(&[]), 0);
        let mut now = read();
        if send.send(Made::Begin(piece)).is_err() {
            return false;
        }
        loop {
            if !self.go_on() {
                return false;
            }
            let bytes = match now {
                Ok(bytes) => bytes,
                Err(error) => return send.send(Made::Broken(piece, describe(&error))).is_ok(),
            };
            // Una tanda a medio llenar es la última; vacía también vale: cierra.
            let last = (bytes.len() as u64) < LOAD;
            let press = || -> io::Result<Vec<_>> {
                let count = bytes.len().div_ceil(CHUNK).max(1);
                (0..count)
                    .into_par_iter()
                    .map(|i| {
                        let chunk = &bytes[i * CHUNK..bytes.len().min((i + 1) * CHUNK)];
                        let packed = match (tight, i) {
                            (true, _) => chunk.to_vec(),
                            (_, 0) => deflate(&before, chunk, last && count == 1)?,
                            _ => deflate(&bytes[..i * CHUNK], chunk, last && i + 1 == count)?,
                        };
                        self.bytes_done.fetch_add(chunk.len() as u64, Relaxed);
                        Ok((packed, crc(chunk)))
                    })
                    .collect()
            };
            let (packed, next) = rayon::join(press, || if last { Ok(vec![]) } else { read() });
            let packed = match packed {
                Ok(packed) => packed,
                Err(error) => return send.send(Made::Broken(piece, describe(&error))).is_ok(),
            };
            let (parts, sums): (Vec<_>, Vec<_>) = packed.into_iter().unzip();
            sums.iter().for_each(|s| sum.combine(s));
            size += bytes.len() as u64;
            if send.send(Made::More(parts)).is_err() {
                return false;
            }
            if last {
                return send.send(Made::End(piece, sum.sum(), size)).is_ok();
            }
            (before, now) = (bytes, next);
        }
    }
}

type Packed = Result<(u32, u64, Vec<u8>), String>;

/// Lo que se va entregando a quien escribe.
enum Made<'a> {
    Whole(Vec<(&'a Piece, Packed)>),
    Begin(&'a Piece),
    More(Vec<Vec<u8>>),
    End(&'a Piece, u32, u64),
    Broken(&'a Piece, String),
}

fn tight(piece: &Piece) -> bool {
    piece.dir || TIGHT.contains(&piece.from.extension().unwrap_or_default().to_string_lossy().to_lowercase().as_str())
}

fn head(piece: &Piece) -> Head {
    let time = style::local_time(piece.modified).and_then(|t| DateTime::from_date_and_time(t.wYear, t.wMonth as u8, t.wDay as u8, t.wHour as u8, t.wMinute as u8, t.wSecond as u8).ok()).unwrap_or_default();
    let name = if piece.dir { format!("{}/", piece.name) } else { piece.name.clone() };
    Head { name, dir: piece.dir, tight: tight(piece), time: (time.datepart(), time.timepart()), large: piece.size > 3 << 30 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_gets_out_of_its_folder() {
        let at = |name: &str| inside(name).map(|p| p.to_string_lossy().into_owned());
        assert_eq!(at("a/b\\c.txt").unwrap(), r"a\b\c.txt");
        assert_eq!([at("../x"), at(r"a\..\..\x"), at("a/..")], [None, None, None]);
        assert_eq!(at("/abs/./x").unwrap(), r"abs\x");
        assert_eq!(at("C:/Windows/x").unwrap(), r"C_\Windows\x");
        assert_eq!(at("x:flujo").unwrap(), "x_flujo");
        assert_eq!(at("fin. /CON/nul.txt/com1/com10/. .").unwrap(), r"fin\_CON\_nul.txt\_com1\com10\_");
    }

    #[test]
    fn several_things_take_the_name_of_their_folder() {
        let named = |sources: &[&str]| Order::pack(&sources.iter().map(|s| s.to_string()).collect::<Vec<_>>(), r"C:\no existe\viaje").map(|o| (o.to, o.from.into_iter().map(|f| f.1).collect::<Vec<_>>()));
        let (to, names) = named(&[r"C:\no existe\a\x.txt", r"C:\no existe\b\X.txt"]).unwrap();
        assert_eq!((to.as_str(), names.join(",").as_str()), (r"C:\no existe\viaje\viaje.zip", "x.txt,X (2).txt"));
        assert_eq!(named(&[r"C:\no existe\a\x.tar.txt"]).unwrap().0, r"C:\no existe\viaje\x.tar.zip");
        assert!(named(&[r"C:\"]).is_err() && named(&[]).is_err());
    }

    #[test]
    fn packs_what_it_is_given() {
        let folder = std::env::temp_dir().join(format!("rastro-comprimir-{}", std::process::id()));
        let from = folder.join("cosas ñ");
        fs::create_dir_all(from.join("vacía")).unwrap();
        let big: Vec<u8> = (0..(SMALL as usize + 5000)).map(|i| (i / 7) as u8).collect();
        fs::write(from.join("grande.dat"), &big).unwrap();
        for i in 0..30 {
            fs::write(from.join(format!("{i} 日本.txt")), format!("hola {i}")).unwrap();
        }
        let order = Order::pack(&[from.to_string_lossy().into_owned()], &folder.to_string_lossy()).unwrap();
        // El nombre se ocupa mientras tanto: no se pisa.
        fs::write(folder.join("cosas ñ.zip"), "otro").unwrap();
        let job = Job::new(order, folder.join("encargos"));
        job.run();
        assert_eq!(*job.phase.lock().unwrap(), Phase::Done);
        assert!(job.failures.lock().unwrap().is_empty());
        assert_eq!(fs::read(folder.join("cosas ñ.zip")).unwrap(), b"otro");
        let mut zip = ZipArchive::new(File::open(folder.join("cosas ñ (2).zip")).unwrap()).unwrap();
        assert_eq!(zip.len(), 33);
        let mut read = Vec::new();
        zip.by_name("cosas ñ/grande.dat").unwrap().read_to_end(&mut read).unwrap();
        assert_eq!(read, big);
        read.clear();
        zip.by_name("cosas ñ/7 日本.txt").unwrap().read_to_end(&mut read).unwrap();
        assert_eq!(read, b"hola 7");
        assert!(zip.by_name("cosas ñ/vacía/").unwrap().is_dir());
        drop(zip);
        let Trace::Done(steps) = trace(&folder.join("encargos"), &job.order.lock().unwrap().id) else { panic!() };
        assert_eq!(steps, [Step::Remove(folder.join("cosas ñ (2).zip").to_string_lossy().into_owned())]);
        // La carpeta, los dos ZIP y la de encargos: nada a medias.
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 4 - !folder.join("encargos").exists() as usize);
        fs::remove_dir_all(folder).unwrap();
    }

    struct Room(PathBuf);

    impl Room {
        fn new(name: &str) -> Room {
            let room = Room(std::env::temp_dir().join(format!("rastro-zip-{name}-{}", std::process::id())));
            let _ = fs::remove_dir_all(&room.0);
            fs::create_dir_all(&room.0).unwrap();
            room
        }

        fn text(&self, name: &str) -> String {
            self.0.join(name).to_string_lossy().into_owned()
        }

        /// Hace el encargo y devuelve lo que no salió.
        fn run(&self, order: Order) -> Vec<(String, String)> {
            let job = Job::new(order, self.0.join("encargos"));
            job.run();
            assert_eq!(*job.phase.lock().unwrap(), Phase::Done);
            assert_eq!(job.bytes.load(Relaxed), job.bytes_done.load(Relaxed));
            job.failures.into_inner().unwrap()
        }

        fn unpack(&self, zip: &str) -> Vec<(String, String)> {
            fs::create_dir_all(self.0.join("fuera")).unwrap();
            self.run(Order::unpack_to(&self.text(zip), &self.text("fuera")).unwrap())
        }
    }

    impl Drop for Room {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Ni todo igual ni todo al azar.
    fn stuff(len: usize) -> Vec<u8> {
        let mut seed = 7u32;
        (0..len)
            .map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                if i / 5000 % 3 == 0 { (seed >> 24) as u8 } else { b"Rastro comprime por trozos. "[i % 28] }
            })
            .collect()
    }

    fn head_of(name: &str) -> Head {
        Head { name: name.into(), dir: name.ends_with('/'), tight: false, time: (0x5B99, 0x6000), large: false }
    }

    #[test]
    fn what_goes_in_comes_out() {
        let room = Room::new("ida");
        let load = LOAD as usize;
        // Justo lo que cabe en una tanda, y un byte de más o de menos.
        let files = [("a.dat", load), ("b.dat", load + 1), ("c.dat", load - 1), ("d.jpg", load * 2 + CHUNK + 3), ("e.txt", 0), ("ñ/f.txt", 100), ("ñ/日本/g.dat", SMALL as usize)];
        for (name, len) in files {
            let path = room.0.join("todo").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, stuff(len)).unwrap();
        }
        fs::create_dir_all(room.0.join("todo/vacía")).unwrap();
        let date = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        File::options().write(true).open(room.0.join("todo/a.dat")).unwrap().set_modified(date).unwrap();
        assert!(room.run(Order::pack(&[room.text("todo")], &room.text("")).unwrap()).is_empty());
        let zip = fs::metadata(room.0.join("todo.zip")).unwrap().len();
        assert!(zip < files.iter().map(|f| f.1 as u64).sum::<u64>() * 9 / 10);
        assert!(Plan::of(&room.0.join("todo.zip")).is_some());
        assert!(room.unpack("todo.zip").is_empty());
        for (name, len) in files {
            assert!(fs::read(room.0.join("fuera/todo").join(name)).unwrap() == stuff(len), "{name}");
        }
        assert!(room.0.join("fuera/todo/vacía").is_dir());
        assert_eq!(fs::metadata(room.0.join("fuera/todo/a.dat")).unwrap().modified().unwrap(), date);
        assert_eq!(fs::read_dir(room.0.join("fuera")).unwrap().count(), 1);
    }

    #[test]
    fn many_and_abandoned_ones() {
        let mut zip = Zipped::new(std::io::Cursor::new(Vec::new()));
        for i in 0..70_000 {
            zip.add(head_of(&format!("{i}")), crc(b"").sum(), 0, &deflate(&[], b"", true).unwrap()).unwrap();
        }
        // Uno que se quedó a medias no deja rastro.
        zip.begin(head_of("roto")).unwrap();
        zip.more(&[9; 5000]).unwrap();
        zip.abort().unwrap();
        zip.begin(Head { large: true, ..head_of("último ñ") }).unwrap();
        zip.more(&deflate(&[], b"hola ", false).unwrap()).unwrap();
        zip.more(&deflate(b"hola ", b"hola", true).unwrap()).unwrap();
        assert!(zip.end(crc(b"hola hola").sum(), 9).unwrap());
        let (out, end) = zip.finish().unwrap();
        let mut bytes = out.into_inner();
        bytes.truncate(end as usize);
        let mut zip = ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        assert_eq!(zip.len(), 70_001);
        let mut text = String::new();
        zip.by_name("último ñ").unwrap().read_to_string(&mut text).unwrap();
        assert_eq!(text, "hola hola");
    }

    /// Un ZIP hecho a mano con esos nombres y textos.
    fn made_of(files: &[(&str, &str)]) -> Vec<u8> {
        let mut zip = Zipped::new(std::io::Cursor::new(Vec::new()));
        for (name, text) in files {
            zip.add(head_of(name), crc(text.as_bytes()).sum(), text.len() as u64, &deflate(&[], text.as_bytes(), true).unwrap()).unwrap();
        }
        let (out, end) = zip.finish().unwrap();
        let mut bytes = out.into_inner();
        bytes.truncate(end as usize);
        bytes
    }

    #[test]
    fn a_bad_zip_does_no_harm() {
        let room = Room::new("malo");
        let mut bytes = made_of(&[("bien.txt", "todo bien"), ("mal.txt", "esto se va a romper"), ("../../escapa.txt", "x"), ("dir/", ""), ("dir/CON", "y")]);
        // Se estropea lo de dentro de uno.
        let at = bytes.windows(7).position(|w| w == b"mal.txt").unwrap() + 7;
        bytes[at + 3] ^= 0x55;
        fs::write(room.0.join("x.zip"), &bytes).unwrap();
        fs::write(room.0.join("x.zip:Zone.Identifier"), "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        let mut failed: Vec<_> = room.unpack("x.zip").into_iter().map(|f| f.0).collect();
        failed.sort();
        assert_eq!(failed, ["../../escapa.txt", "mal.txt"]);
        assert_eq!(fs::read_to_string(room.0.join("fuera/x/bien.txt")).unwrap(), "todo bien");
        assert_eq!(fs::read_to_string(room.0.join("fuera/x/dir/_CON")).unwrap(), "y");
        assert!(!room.0.join("fuera/x/mal.txt").exists() && !room.0.join("escapa.txt").exists() && !room.0.join("fuera/escapa.txt").exists());
        // Lo que vino de Internet sigue marcado.
        assert!(fs::read_to_string(room.0.join("fuera/x/bien.txt:Zone.Identifier")).unwrap().contains("ZoneId=3"));
    }

    #[test]
    fn a_big_damaged_one_is_not_left_behind() {
        let room = Room::new("grande-malo");
        for (name, seed) in [("sano.dat", 0), ("roto.dat", 1)] {
            fs::write(room.0.join(name), &stuff(SMALL as usize * 2 + 1)[seed..]).unwrap();
        }
        assert!(room.run(Order::pack(&[room.text("sano.dat"), room.text("roto.dat")], &room.text("")).unwrap()).is_empty());
        let zip = fs::read_dir(&room.0).unwrap().flatten().map(|f| f.path()).find(|p| p.extension().is_some_and(|e| e == "zip")).unwrap();
        let mut bytes = fs::read(&zip).unwrap();
        // Hacia el final del segundo, cuando ya se ha escrito mucho.
        let at = bytes.windows(8).rposition(|w| w == b"roto.dat").unwrap() - 4096;
        bytes[at] ^= 0x55;
        fs::write(room.0.join("x.zip"), &bytes).unwrap();
        assert_eq!(room.unpack("x.zip").into_iter().map(|f| f.0).collect::<Vec<_>>(), ["roto.dat"]);
        assert!(fs::read(room.0.join("fuera/sano.dat")).unwrap() == stuff(SMALL as usize * 2 + 1));
        assert_eq!(fs::read_dir(room.0.join("fuera")).unwrap().count(), 1);
    }

    #[test]
    fn odd_ones_go_to_the_helper() {
        let room = Room::new("raro");
        let normal = |bytes: &[u8]| {
            fs::write(room.0.join("y.zip"), bytes).unwrap();
            Plan::of(&room.0.join("y.zip"))
        };
        assert!(normal(&made_of(&[("a.txt", "1"), ("b/a.txt", "2")])).is_some_and(|p| p.files.len() == 2 && p.folders.len() == 1 && !p.locked));
        // Dos que en Windows son el mismo, el mismo dos veces, y un archivo donde hay una carpeta.
        assert!(normal(&made_of(&[("a.txt", "1"), ("A.TXT", "2")])).is_none());
        assert!(normal(&made_of(&[("a.txt", "1"), ("a.txt", "2")])).is_none());
        assert!(normal(&made_of(&[("a", "1"), ("a/b", "2")])).is_none());
        let good = made_of(&[("a.txt", "1"), ("b.txt", "2")]);
        assert!(normal(b"Rar!\x1a\x07 otra cosa").is_none() && normal(&good[..good.len() / 2]).is_none() && normal(b"PK").is_none());
        // Con contraseña: basta con la señal en el índice.
        let mut locked = good.clone();
        let at = locked.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
        locked[at + 8] |= 1;
        assert!(normal(&locked).is_some_and(|p| p.locked));
        // Romper cualquier byte no tumba nada.
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 0xFF;
            drop(normal(&bad));
        }
    }

    #[test]
    fn hours_go_and_come_back() {
        // Invierno y verano.
        for now in [1_700_000_000i64, 1_720_000_000] {
            let t = style::local_time((now + 11_644_473_600) as u64 * 10_000_000).unwrap();
            let time = DateTime::from_date_and_time(t.wYear, t.wMonth as u8, t.wDay as u8, t.wHour as u8, t.wMinute as u8, t.wSecond as u8).unwrap();
            assert_eq!(seconds(time), Some(now));
        }
    }
}
