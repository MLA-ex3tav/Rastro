//! Extraer y comprimir. Se trabaja aparte, en algo oculto junto al destino, y solo al acabar se le pone el nombre:
//! nunca se sustituye nada ni queda a medias con el nombre bueno.

use std::io::{BufWriter, Cursor, Read, Seek, SeekFrom};

use rayon::prelude::*;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter, result::ZipError, write::SimpleFileOptions};

use super::*;
use crate::{
    archive::{self, Event, Kind, Reading, State},
    style,
};

/// Hasta aquí se prepara en memoria, y varios a la vez.
const SMALL: u64 = 8 << 20;
/// Lo que se comprime de una tanda.
const LOAD: u64 = 64 << 20;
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
        let locked = match self.pour(&source, file, &room, stem) {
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
        let (send, small) = sync_channel::<Small>(64);
        let small = Mutex::new(small);
        let over = AtomicBool::new(false);
        let hands = if disk_of(room).solid { SOLID_HANDS } else { MOVING_HANDS };
        thread::scope(|scope| {
            for _ in 0..hands {
                scope.spawn(|| {
                    loop {
                        let next = small.lock().unwrap().recv();
                        let Ok(Small { name, to, bytes, modified }) = next else { return };
                        let _ = self.keep(&name, &to, modified, mark, |out| out.write_all(&bytes).map(|()| true));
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
            let result = self.receive(&mut reading, source, room, stem, mark, &send);
            over.store(true, Relaxed);
            drop(send);
            result
        })
    }

    fn receive(&self, reading: &mut Reading, source: &Path, room: &Path, stem: &str, mark: Option<&[u8]>, send: &std::sync::mpsc::SyncSender<Small>) -> Result<bool, Trouble> {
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
            let state = match (to, read(None, &mut bytes, 1 << 20)) {
                (_, Err(_)) => None,
                (Some(to), Ok(Some(State::Fine))) => {
                    let _ = send.send(Small { name, to, bytes, modified });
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
                return self.refuse(&to, tell(&error));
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

    /// Escribe el ZIP y dice cuántas cosas lleva. Los pequeños se comprimen a la vez y se añaden en orden.
    fn press(&self, pieces: &[Piece], out: Patient) -> Result<usize, ZipError> {
        let solid = disk_of(&pieces[0].from).solid;
        let mut zip = ZipWriter::new(BufWriter::with_capacity(1 << 20, out));
        let (mut at, mut kept) = (0, 0);
        while let Some(piece) = pieces.get(at) {
            if !self.go_on() {
                return Err(io::Error::other(t!("Cancelado", "Cancelled")).into());
            }
            if piece.dir {
                zip.add_directory(&*piece.name, options(piece))?;
                (at, kept) = (at + 1, kept + 1);
                continue;
            }
            if piece.size > SMALL {
                at += 1;
                match self.press_big(piece, &mut zip)? {
                    None => kept += 1,
                    Some(reason) => self.fail(&piece.from, reason),
                }
                self.files_done.fetch_add(1, Relaxed);
                continue;
            }
            let mut load = 0;
            let fits = |p: &&Piece| {
                load += p.size;
                !p.dir && p.size <= SMALL && load <= LOAD
            };
            let count = pieces[at..].iter().take(COUNT).take_while(fits).count();
            let batch = &pieces[at..at + count];
            at += count;
            // En SSD cada hilo lee y comprime seguido; un disco mecánico lee mejor de uno en uno.
            let compress_one = |piece: &Piece, bytes: io::Result<Vec<u8>>| -> Result<Vec<u8>, ZipError> {
                let mut one = ZipWriter::new(Cursor::new(Vec::new()));
                one.start_file(&*piece.name, options(piece))?;
                one.write_all(&bytes?)?;
                self.bytes_done.fetch_add(piece.size, Relaxed);
                Ok(one.finish()?.into_inner())
            };
            let pressed: Vec<_> = if solid {
                batch.par_iter().map(|piece| compress_one(piece, fs::read(&piece.from))).collect()
            } else {
                let bytes: Vec<_> = batch.iter().map(|p| fs::read(&p.from)).collect();
                batch.par_iter().zip(bytes).map(|(piece, bytes)| compress_one(piece, bytes)).collect()
            };
            for (piece, pressed) in batch.iter().zip(pressed) {
                match pressed {
                    Ok(bytes) => {
                        zip.raw_copy_file(ZipArchive::new(Cursor::new(bytes))?.by_index_raw(0)?)?;
                        kept += 1;
                    }
                    Err(error) => self.fail(&piece.from, tell(&error)),
                }
                self.files_done.fetch_add(1, Relaxed);
            }
        }
        zip.finish()?.flush()?;
        Ok(kept)
    }

    /// Uno grande, poco a poco. Devuelve el motivo si no se pudo leer.
    fn press_big<W: Write + Seek>(&self, piece: &Piece, zip: &mut ZipWriter<W>) -> Result<Option<String>, ZipError> {
        let mut file = match File::open(&piece.from) {
            Ok(file) => file,
            Err(error) => return Ok(Some(describe(&error))),
        };
        zip.start_file(&*piece.name, options(piece))?;
        let mut buffer = vec![0; 1 << 20];
        loop {
            match file.read(&mut buffer) {
                Ok(0) => return Ok(None),
                Ok(n) => {
                    zip.write_all(&buffer[..n])?;
                    self.bytes_done.fetch_add(n as u64, Relaxed);
                }
                Err(error) => {
                    zip.abort_file()?;
                    return Ok(Some(describe(&error)));
                }
            }
        }
    }
}

fn tell(error: &ZipError) -> String {
    match error {
        ZipError::Io(error) => describe(error),
        error => error.to_string(),
    }
}

fn options(piece: &Piece) -> SimpleFileOptions {
    let extension = piece.from.extension().unwrap_or_default().to_string_lossy().to_lowercase();
    let method = if piece.dir || TIGHT.contains(&extension.as_str()) { CompressionMethod::Stored } else { CompressionMethod::Deflated };
    let time = style::local_time(piece.modified).and_then(|t| DateTime::from_date_and_time(t.wYear, t.wMonth as u8, t.wDay as u8, t.wHour as u8, t.wMinute as u8, t.wSecond as u8).ok());
    // Nivel 3 comprime casi igual que el 6 y va el doble de rápido.
    let level = (method == CompressionMethod::Deflated).then_some(3);
    SimpleFileOptions::default().compression_method(method).compression_level(level).last_modified_time(time.unwrap_or_default()).large_file(piece.size > 3 << 30)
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
}
