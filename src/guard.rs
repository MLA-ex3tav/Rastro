//! Carpetas que Windows solo enseña a un administrador. Si la persona lo acepta, el mismo `.exe`, elevado, lista y lee dentro
//! de esa carpeta y de ninguna otra. No sabe escribir: lo que se copia lo guarda Rastro, con los permisos de siempre.

use std::{
    ffi::c_void,
    fs::{self, File, FileTimes, OpenOptions},
    io::{self, BufReader, Read, Write},
    os::windows::{
        fs::{FileTimesExt, MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant, SystemTime},
};

use windows_sys::{
    Win32::{
        Foundation::{ERROR_ACCESS_DENIED, ERROR_DISK_FULL, ERROR_NO_MORE_FILES},
        Security::{AdjustTokenPrivileges, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY},
        Storage::FileSystem::{
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FULL_DIR_INFO, FILE_GENERIC_READ,
            FileFullDirectoryInfo, GetFileInformationByHandleEx, GetFinalPathNameByHandleW, SECURITY_IDENTIFICATION,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    },
    w,
};

use crate::{
    copy, feed,
    folder::{self, Row},
    reader::PIPE_PREFIX,
    style::thousands,
    trash,
};

pub const FLAG: &str = "--look";
/// Lo único que se lee de un archivo aparte de su contenido: si vino de Internet.
const ZONE: &str = ":Zone.Identifier";

// Lo que se le puede pedir. No hay nada que cambie el disco.
const LIST: u8 = 1;
const OPEN: u8 = 2;
const NEXT: u8 = 3;

const CHUNK: usize = 1 << 20;
const MAX_ANSWER: usize = 256 << 20;
const MAX_ASK: usize = 1 << 17;

/// Como lo da Windows, antes de decidir si se enseña.
struct Entry {
    name: String,
    attributes: u32,
    size: u64,
    modified: u64,
}

fn inside(path: &str, root: &str) -> bool {
    let path = path.to_lowercase();
    path.strip_prefix(root.to_lowercase().trim_end_matches('\\')).is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

// El ayudante.

fn failure(code: u32) -> io::Error {
    io::Error::from_raw_os_error(code as i32)
}

/// Leer como lo hace una copia de seguridad: hay carpetas que ni un administrador puede ver de otra forma.
fn read_like_a_backup() {
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
            return;
        }
        let _token = OwnedHandle::from_raw_handle(token);
        let mut wanted: TOKEN_PRIVILEGES = std::mem::zeroed();
        wanted.PrivilegeCount = 1;
        wanted.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        if LookupPrivilegeValueW(null(), w!("SeBackupPrivilege"), &mut wanted.Privileges[0].Luid) != 0 {
            AdjustTokenPrivileges(token, 0, &wanted, 0, null_mut(), null_mut());
        }
    }
}

/// Dónde está de verdad lo abierto, pasados todos los enlaces.
fn whereabouts(file: &File) -> io::Result<String> {
    let mut path = vec![0u16; 1 << 15];
    let len = unsafe { GetFinalPathNameByHandleW(file.as_raw_handle(), path.as_mut_ptr(), path.len() as u32, 0) } as usize;
    if len == 0 || len >= path.len() { Err(io::Error::last_os_error()) } else { Ok(String::from_utf16_lossy(&path[..len])) }
}

struct Helper {
    root: String,
    /// La carpeta aceptada, pasados sus enlaces.
    real: String,
    reading: Option<File>,
}

impl Helper {
    fn new(root: &str) -> io::Result<Helper> {
        let folder = OpenOptions::new().access_mode(FILE_GENERIC_READ).share_mode(7).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(copy::long(root))?;
        Ok(Helper { root: root.into(), real: whereabouts(&folder)?, reading: None })
    }

    /// Abre algo de dentro de la carpeta aceptada. Un enlace no sirve para salir de ella: se mira dónde ha llevado.
    fn open(&self, path: &str) -> io::Result<File> {
        let plain = path.strip_suffix(ZONE).unwrap_or(path);
        let odd = plain.contains('/') || plain.split('\\').any(|step| step == ".." || step == ".") || plain.get(2..).is_some_and(|rest| rest.contains(':'));
        if odd || !inside(plain, &self.root) {
            return Err(failure(ERROR_ACCESS_DENIED));
        }
        let own = plain.trim_end_matches('\\').eq_ignore_ascii_case(self.root.trim_end_matches('\\'));
        let flags = FILE_FLAG_BACKUP_SEMANTICS | if own { 0 } else { FILE_FLAG_OPEN_REPARSE_POINT };
        let file = OpenOptions::new().access_mode(FILE_GENERIC_READ).share_mode(7).custom_flags(flags).open(copy::long(path))?;
        if !inside(&whereabouts(&file)?, &self.real) {
            return Err(failure(ERROR_ACCESS_DENIED));
        }
        Ok(file)
    }

    fn list(&self, path: &str) -> io::Result<Vec<u8>> {
        let folder = self.open(path)?;
        let mut out = Vec::new();
        let mut buffer = vec![0u64; 1 << 13];
        loop {
            let size = (buffer.len() * 8) as u32;
            if unsafe { GetFileInformationByHandleEx(folder.as_raw_handle(), FileFullDirectoryInfo, buffer.as_mut_ptr().cast::<c_void>(), size) } == 0 {
                let error = io::Error::last_os_error();
                return if error.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) { Ok(out) } else { Err(error) };
            }
            let mut at = 0;
            loop {
                // Windows garantiza que cada ficha cabe entera en lo que ha llenado.
                let (next, attributes, size, modified, name) = unsafe {
                    let info = buffer.as_ptr().cast::<u8>().add(at).cast::<FILE_FULL_DIR_INFO>();
                    let name = std::slice::from_raw_parts((&raw const (*info).FileName).cast::<u16>(), (*info).FileNameLength as usize / 2);
                    ((*info).NextEntryOffset, (*info).FileAttributes, (*info).EndOfFile as u64, (*info).LastWriteTime as u64, String::from_utf16_lossy(name))
                };
                if name != "." && name != ".." {
                    out.extend(attributes.to_le_bytes());
                    out.extend(size.to_le_bytes());
                    out.extend(modified.to_le_bytes());
                    out.extend((name.len() as u32).to_le_bytes());
                    out.extend(name.as_bytes());
                }
                if next == 0 {
                    break;
                }
                at += next as usize;
            }
        }
    }

    fn answer(&mut self, ask: u8, path: &str) -> io::Result<Vec<u8>> {
        match ask {
            LIST => self.list(path),
            OPEN => {
                self.reading = None;
                let file = self.open(path)?;
                let meta = file.metadata()?;
                if meta.file_attributes() & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                    return Err(failure(ERROR_ACCESS_DENIED));
                }
                self.reading = Some(file);
                Ok([meta.file_size().to_le_bytes(), meta.last_write_time().to_le_bytes()].concat())
            }
            NEXT => {
                let file = self.reading.as_mut().ok_or(io::ErrorKind::InvalidInput)?;
                let mut chunk = vec![0; CHUNK];
                let got = file.read(&mut chunk)?;
                chunk.truncate(got);
                if got == 0 {
                    self.reading = None;
                }
                Ok(chunk)
            }
            _ => Err(io::ErrorKind::InvalidInput.into()),
        }
    }

    /// Contesta hasta que Rastro se cierra.
    fn serve(mut self, from: impl Read, mut to: impl Write) -> io::Result<()> {
        let mut from = BufReader::new(from);
        loop {
            let mut head = [0; 5];
            from.read_exact(&mut head)?;
            let len = u32::from_le_bytes(head[1..].try_into().unwrap()) as usize;
            if len > MAX_ASK {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut path = vec![0; len];
            from.read_exact(&mut path)?;
            let path = String::from_utf8(path).map_err(|_| io::ErrorKind::InvalidData)?;
            let (code, bytes) = match self.answer(head[0], &path) {
                Ok(bytes) => (0, bytes),
                Err(error) => (error.raw_os_error().unwrap_or(ERROR_ACCESS_DENIED as i32), vec![]),
            };
            let mut out = Vec::with_capacity(bytes.len() + 8);
            out.extend(code.to_le_bytes());
            out.extend((bytes.len() as u32).to_le_bytes());
            out.extend(bytes);
            to.write_all(&out)?;
        }
    }
}

pub fn run(pipe: &str, root: &str) -> i32 {
    if !pipe.starts_with(PIPE_PREFIX) {
        return 2;
    }
    // Identification: el otro extremo puede saber quiénes somos, pero no actuar como administrador.
    let Ok(pipe) = OpenOptions::new().read(true).write(true).security_qos_flags(SECURITY_IDENTIFICATION).open(pipe) else {
        return 3;
    };
    read_like_a_backup();
    let Ok(helper) = Helper::new(root) else { return 4 };
    let _ = helper.serve(&pipe, &pipe);
    0
}

// Quien pregunta.

trait Line: Read + Write + Send {}
impl<T: Read + Write + Send> Line for T {}

struct Link {
    root: String,
    line: Mutex<Box<dyn Line>>,
    /// El ayudante lee un archivo cada vez.
    copying: Mutex<()>,
}

/// Las carpetas aceptadas en este Rastro. Al cerrarlo se acaban.
static LINKS: RwLock<Vec<Arc<Link>>> = RwLock::new(Vec::new());

fn link(path: &str) -> Option<Arc<Link>> {
    LINKS.read().unwrap().iter().find(|l| inside(path, &l.root)).cloned()
}

/// Si se está ahí gracias al permiso: solo se puede mirar y copiar.
pub fn covers(path: &str) -> bool {
    link(path).is_some()
}

impl Link {
    fn ask(self: &Arc<Self>, ask: u8, path: &str) -> io::Result<Vec<u8>> {
        let talk = || -> io::Result<(i32, Vec<u8>)> {
            let mut line = self.line.lock().unwrap();
            let mut out = vec![ask];
            out.extend((path.len() as u32).to_le_bytes());
            out.extend(path.as_bytes());
            line.write_all(&out)?;
            let mut head = [0; 8];
            line.read_exact(&mut head)?;
            let [code, len] = [0, 4].map(|at| u32::from_le_bytes(head[at..at + 4].try_into().unwrap()));
            if len as usize > MAX_ANSWER {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut bytes = vec![0; len as usize];
            line.read_exact(&mut bytes)?;
            Ok((code as i32, bytes))
        };
        match talk() {
            Ok((0, bytes)) => Ok(bytes),
            Ok((code, _)) => Err(io::Error::from_raw_os_error(code)),
            Err(_) => {
                // El ayudante ya no está: habrá que volver a pedir permiso.
                LINKS.write().unwrap().retain(|l| !Arc::ptr_eq(l, self));
                Err(failure(ERROR_ACCESS_DENIED))
            }
        }
    }

    fn entries(self: &Arc<Self>, folder: &str) -> io::Result<Vec<Entry>> {
        parse(&self.ask(LIST, folder)?).ok_or_else(|| io::ErrorKind::InvalidData.into())
    }
}

fn parse(mut bytes: &[u8]) -> Option<Vec<Entry>> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let (head, rest) = bytes.split_first_chunk::<24>()?;
        let number = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().unwrap());
        let long = |at: usize| u64::from_le_bytes(head[at..at + 8].try_into().unwrap());
        let (name, rest) = rest.split_at_checked(number(20) as usize)?;
        out.push(Entry { name: String::from_utf8(name.to_vec()).ok()?, attributes: number(0), size: long(4), modified: long(12) });
        bytes = rest;
    }
    Some(out)
}

/// Lo mismo que `folder::read`, para las carpetas aceptadas.
pub fn list(folder: &str, show_hidden: bool) -> Option<io::Result<Vec<Row>>> {
    let link = link(folder)?;
    let base = format!("{}\\", folder.trim_end_matches('\\'));
    Some(link.entries(folder).map(|entries| {
        let mut rows = Vec::with_capacity(entries.len());
        for e in entries {
            rows.extend(folder::entry(&base, e.name, e.attributes, e.size, e.modified, rows.len() as u32, show_hidden));
        }
        rows
    }))
}

/// Pide permiso para entrar en una carpeta. Devuelve `false` si la persona lo rechaza.
pub fn unlock(root: &str) -> io::Result<bool> {
    if covers(root) {
        return Ok(true);
    }
    // Una barra al final se comería las comillas.
    let quoted = if root.ends_with('\\') { format!("{root}\\") } else { root.to_owned() };
    let Some(pipe) = feed::launch(true, |name| format!("{FLAG} {name} \"{quoted}\""))? else { return Ok(false) };
    join(root, Box::new(pipe));
    Ok(true)
}

fn join(root: &str, line: Box<dyn Line>) {
    LINKS.write().unwrap().push(Arc::new(Link { root: root.into(), line: Mutex::new(line), copying: Mutex::new(()) }));
}

/// A dónde lleva un enlace en el que no se deja entrar, como «Documents and Settings»: Windows los tiene por los programas antiguos.
pub fn leads_to(path: &str) -> Option<String> {
    let mut now = PathBuf::from(path);
    for _ in 0..8 {
        let Ok(next) = fs::read_link(copy::long(&now.to_string_lossy())) else { break };
        now = PathBuf::from(copy::plain(&now.parent()?.join(next)));
    }
    let to = now.to_string_lossy().into_owned();
    (!to.eq_ignore_ascii_case(path) && now.is_dir() && fs::read_link(&now).is_err()).then_some(to)
}

// Copiar hacia fuera.

#[derive(Default)]
pub struct Fetched {
    /// Lo que se ha creado en el destino.
    pub made: Vec<String>,
    /// Archivos copiados, y lo que no se dejó.
    pub files: usize,
    pub missed: usize,
    pub stopped: bool,
    pub full: bool,
}

struct Fetch<'a> {
    link: Arc<Link>,
    done: Fetched,
    /// Avisa de cómo va: archivo, lo leído y su tamaño. Devuelve `false` para dejarlo.
    tell: &'a mut dyn FnMut(&str, usize, u64, u64) -> bool,
}

impl Fetch<'_> {
    fn over(&self) -> bool {
        self.done.stopped || self.done.full
    }

    fn file(&mut self, from: &str, to: &Path) -> io::Result<()> {
        let about = self.link.ask(OPEN, from)?;
        let [size, modified] = [0, 8].map(|at| about.get(at..at + 8).map_or(0, |b| u64::from_le_bytes(b.try_into().unwrap())));
        // Nunca encima de otro.
        let mut file = File::create_new(to)?;
        let mut write = || -> io::Result<()> {
            let mut read = 0;
            loop {
                if !(self.tell)(from, self.done.files, read, size) {
                    self.done.stopped = true;
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let chunk = self.link.ask(NEXT, "")?;
                if chunk.is_empty() {
                    break;
                }
                file.write_all(&chunk)?;
                read += chunk.len() as u64;
            }
            // Si vino de Internet, que Windows siga avisando.
            if self.link.ask(OPEN, &format!("{from}{ZONE}")).is_ok()
                && let Ok(zone) = self.link.ask(NEXT, "")
            {
                let mut mark = to.as_os_str().to_owned();
                mark.push(ZONE);
                let _ = fs::write(mark, zone);
            }
            let when = SystemTime::UNIX_EPOCH + Duration::from_nanos(modified.saturating_sub(116_444_736_000_000_000).saturating_mul(100));
            let _ = file.set_times(FileTimes::new().set_modified(when).set_created(SystemTime::now()));
            Ok(())
        };
        let wrote = write();
        drop(file);
        if wrote.is_err() {
            // A medias no sirve.
            let _ = fs::remove_file(to);
        }
        wrote
    }

    fn take(&mut self, from: &str, attributes: u32, to: &Path) {
        if self.over() {
            return;
        }
        let result = match attributes {
            // Los enlaces no se siguen: llevan fuera de lo elegido.
            _ if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 => Err(failure(ERROR_ACCESS_DENIED)),
            _ if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 => self.link.entries(from).and_then(|inside| {
                fs::create_dir(to)?;
                inside.iter().for_each(|e| self.take(&format!("{from}\\{}", e.name), e.attributes, &to.join(&e.name)));
                Ok(())
            }),
            _ => self.file(from, to).map(|()| self.done.files += 1),
        };
        if let Err(error) = result
            && !self.done.stopped
        {
            self.done.missed += 1;
            self.done.full |= error.raw_os_error() == Some(ERROR_DISK_FULL as i32);
        }
    }
}

fn fetch_with(paths: &[String], folder: &str, tell: &mut dyn FnMut(&str, usize, u64, u64) -> bool) -> Fetched {
    let mut done = Fetched::default();
    for path in paths {
        let from = Path::new(path);
        let (Some(link), Some(above), Some(name)) = (link(path), from.parent(), from.file_name()) else {
            done.missed += 1;
            continue;
        };
        let name = name.to_string_lossy();
        // Si lo elegido es la propia carpeta aceptada, su madre no se puede listar por aquí.
        let attributes = if path.trim_end_matches('\\').eq_ignore_ascii_case(link.root.trim_end_matches('\\')) {
            Ok(FILE_ATTRIBUTE_DIRECTORY)
        } else {
            link.entries(&above.to_string_lossy()).and_then(|all| all.iter().find(|e| e.name.eq_ignore_ascii_case(&name)).map(|e| e.attributes).ok_or(io::ErrorKind::NotFound.into()))
        };
        let Ok(attributes) = attributes else {
            done.missed += 1;
            continue;
        };
        let to = copy::free_place(&copy::long(folder), &name, attributes & FILE_ATTRIBUTE_DIRECTORY != 0);
        let copying = link.clone();
        let _alone = copying.copying.lock().unwrap();
        let mut work = Fetch { link, done, tell: &mut *tell };
        work.take(path, attributes, &to);
        done = work.done;
        if to.symlink_metadata().is_ok() {
            done.made.push(copy::plain(&to));
        }
        if done.stopped || done.full {
            break;
        }
    }
    done
}

/// Copia a una carpeta normal, con la ventana de avance de Windows si tarda. No sustituye nada.
pub fn fetch(window: isize, paths: &[String], folder: &str) -> Fetched {
    let (start, mut dialog, mut tried, mut last) = (Instant::now(), None, false, Instant::now());
    let done = fetch_with(paths, folder, &mut |name, files, read, size| {
        if !tried && start.elapsed() > trash::PATIENCE {
            (dialog, tried) = (trash::show(window, t!("Copiando", "Copying")), true);
        } else if last.elapsed() < Duration::from_millis(100) {
            return true;
        }
        last = Instant::now();
        dialog.as_ref().is_none_or(|d| trash::progress(d, &tf!("{n} archivos copiados", "{n} files copied", n = thousands(files)), name, read, size))
    });
    if let Some(dialog) = dialog {
        trash::hide(&dialog);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Both(io::PipeReader, io::PipeWriter);
    impl Read for Both {
        fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
            self.0.read(to)
        }
    }
    impl Write for Both {
        fn write(&mut self, from: &[u8]) -> io::Result<usize> {
            self.1.write(from)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Un ayudante sin elevar, en otro hilo.
    fn helped(root: &str) {
        let ((from, ask), (hear, to)) = (io::pipe().unwrap(), io::pipe().unwrap());
        let helper = Helper::new(root).unwrap();
        std::thread::spawn(move || helper.serve(from, to));
        join(root, Box::new(Both(hear, ask)));
    }

    fn forget(root: &str) {
        LINKS.write().unwrap().retain(|l| l.root != root);
    }

    fn scratch(name: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("rastro-guard-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        base
    }

    fn junction(at: &Path, to: &Path) {
        let done = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(at).arg(to).output().unwrap();
        assert!(done.status.success());
    }

    #[test]
    fn looks_and_copies_out() {
        let base = scratch("copy");
        let (root, out) = (base.join("cerrada"), base.join("fuera"));
        fs::create_dir_all(root.join("dentro")).unwrap();
        fs::create_dir_all(&out).unwrap();
        let big: Vec<u8> = (0..CHUNK * 2 + 77).map(|i| (i * 7 % 251) as u8).collect();
        fs::write(root.join("dentro\\grande ñ.bin"), &big).unwrap();
        fs::write(root.join("nota.txt"), "hola").unwrap();
        fs::write(root.join("nota.txt:Zone.Identifier"), "[ZoneTransfer]\r\nZoneId=3").unwrap();
        fs::write(root.join("vacío"), "").unwrap();
        junction(&root.join("enlace"), &out);
        fs::write(out.join("nota.txt"), "la de antes").unwrap();
        let (root, to) = (root.to_string_lossy().into_owned(), out.to_string_lossy().into_owned());
        helped(&root);

        let mut rows = list(&root, false).unwrap().unwrap();
        folder::sort(&mut rows, folder::Key::Name, false);
        let mut same = folder::read(&root, false).unwrap();
        folder::sort(&mut same, folder::Key::Name, false);
        let seen = |rows: &[Row]| rows.iter().map(|r| (r.path(), r.dir, r.size, r.modified)).collect::<Vec<_>>();
        assert_eq!(seen(&rows), seen(&same));

        let wanted: Vec<String> = rows.iter().map(Row::path).collect();
        let done = fetch_with(&wanted, &to, &mut |_, _, _, _| true);
        // El enlace no se sigue.
        assert_eq!((done.files, done.missed, done.stopped, done.made.len()), (3, 1, false, 3));
        assert_eq!(fs::read(out.join("dentro\\grande ñ.bin")).unwrap(), big);
        assert_eq!(fs::read_to_string(out.join("nota.txt")).unwrap(), "la de antes");
        assert_eq!(fs::read_to_string(out.join("nota (2).txt")).unwrap(), "hola");
        assert!(fs::read_to_string(out.join("nota (2).txt:Zone.Identifier")).unwrap().contains("ZoneId=3"));
        let when = |p: &Path| p.metadata().unwrap().modified().unwrap();
        assert_eq!(when(&out.join("nota (2).txt")), when(&Path::new(&root).join("nota.txt")));

        // Parado a medias: no queda el trozo.
        let mut asked = 0;
        let whole = format!("{root}\\dentro\\grande ñ.bin");
        let done = fetch_with(&[whole], &to, &mut |_, _, _, _| {
            asked += 1;
            asked < 3
        });
        assert!(done.stopped && done.made.is_empty() && !out.join("grande ñ.bin").exists());
        forget(&root);
        assert!(!covers(&root));
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn never_leaves_the_accepted_folder() {
        let base = scratch("root");
        let (root, other) = (base.join("si"), base.join("sino"));
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join("secreto"), "x").unwrap();
        junction(&root.join("enlace"), &other);
        let at = |p: &Path| p.to_string_lossy().into_owned();
        let root = at(&root);
        let mut helper = Helper::new(&root).unwrap();
        assert!(helper.answer(LIST, &root).is_ok());
        let out = [
            at(&base), at(&other), at(&other.join("secreto")), format!("{root}\\..\\sino\\secreto"), format!("{root}/../sino/secreto"),
            format!("{root}\\enlace\\secreto"), format!("{root}\\enlace\\secreto:Zone.Identifier"), format!("{root}\\enlace:otro"), String::new(),
        ];
        for path in &out {
            assert!(helper.answer(OPEN, path).is_err() && helper.answer(LIST, path).is_err(), "{path}");
            assert!(helper.answer(NEXT, "").is_err());
        }
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn old_links_lead_to_the_real_folder() {
        let base = scratch("link");
        let (real, old, older) = (base.join("real"), base.join("antiguo"), base.join("mas antiguo"));
        fs::create_dir(&real).unwrap();
        junction(&old, &real);
        junction(&older, &old);
        let at = |p: &Path| p.to_string_lossy().into_owned();
        assert_eq!(leads_to(&at(&older)), Some(at(&real)));
        assert_eq!(leads_to(&at(&real)), None);
        fs::remove_dir(&real).unwrap();
        assert_eq!(leads_to(&at(&old)), None);
        fs::remove_dir_all(&base).unwrap();
        // El de verdad, si este Windows lo tiene.
        let old = format!("{}\\Documents and Settings", std::env::var("SystemDrive").unwrap());
        if fs::read_link(&old).is_ok() {
            // Que por él no se pueda entrar no se comprueba: siendo administrador, a veces sí.
            assert!(folder::read(&leads_to(&old).unwrap(), false).is_ok());
        }
    }

    /// Lo mismo que hace el ayudante de verdad, por la misma tubería, pero sin elevar.
    #[test]
    fn talks_through_a_real_pipe() {
        let base = scratch("pipe");
        let big = vec![7u8; CHUNK + 5];
        fs::write(base.join("a.bin"), &big).unwrap();
        let root = base.to_string_lossy().into_owned();
        let (name, pipe) = feed::door(true).unwrap();
        let (there, exit) = (root.clone(), std::sync::mpsc::channel());
        std::thread::spawn(move || exit.0.send(run(&name, &there)));
        // Lo que tarda en conectar un hilo de este mismo programa.
        std::thread::sleep(Duration::from_millis(300));
        feed::wait_for_data(&pipe).unwrap();
        join(&root, Box::new(pipe));
        assert_eq!(list(&root, true).unwrap().unwrap().len(), 1);
        let link = link(&root).unwrap();
        assert_eq!(link.ask(OPEN, &format!("{root}\\a.bin")).unwrap().len(), 16);
        assert_eq!([link.ask(NEXT, "").unwrap(), link.ask(NEXT, "").unwrap()].concat(), big);
        assert!(link.ask(OPEN, "C:\\Windows\\win.ini").is_err());
        // Al irse Rastro, el ayudante termina.
        drop(link);
        forget(&root);
        assert_eq!(exit.1.recv_timeout(Duration::from_secs(5)), Ok(0));
        fs::remove_dir_all(&base).unwrap();
    }

    /// Con permisos de administrador, como en GitHub: lo que ni un administrador ve sin más.
    #[test]
    fn an_administrator_sees_the_closed_ones() {
        let closed = format!("{}\\System Volume Information", std::env::var("SystemDrive").unwrap());
        read_like_a_backup();
        if let Ok(helper) = Helper::new(&closed) {
            assert!(helper.list(&closed).is_ok());
        }
    }
}
