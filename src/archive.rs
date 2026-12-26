//! Lo que hay dentro de un ZIP, RAR, 7z, TAR, ISO… Lo lee la biblioteca de Windows (`archiveint.dll`) en un ayudante
//! sin permisos. El ayudante solo cuenta nombres y datos: en el disco escribe Rastro, después de revisar los nombres.

use std::{
    ffi::{CStr, c_char, c_int, c_void},
    fs::File,
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    os::windows::io::AsHandle,
    path::Path,
    ptr::{null, null_mut},
    time::Duration,
};

use windows_sys::{
    Win32::{
        Globalization::{CP_OEMCP, GetOEMCP, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte},
        System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    },
    w,
};

use crate::{
    document::Document,
    office,
    pdf::{Helper, Listener, drop_rights, number, say},
    style,
    window::text_at,
};

mod fast;

const PATIENCE: Duration = Duration::from_secs(12);
/// Los que se enseñan en la vista previa.
const ROWS: usize = 10_000;
const PIECE: usize = 256 << 10;

pub fn is_archive(extension: &str) -> bool {
    matches!(
        extension,
        "rar" | "7z" | "tar" | "tgz" | "gz" | "tbz" | "tbz2" | "bz2" | "txz" | "xz" | "tzst" | "zst" | "cab" | "iso" | "img" | "vhd" | "vhdx" | "wim" | "esd" | "dmg"
            | "rpm" | "deb" | "cpio" | "lzh" | "lha" | "arj" | "apk" | "jar" | "xpi" | "cbz" | "cbr"
    )
}

/// Los que Rastro ofrece extraer.
pub fn can_unpack(extension: &str) -> bool {
    extension == "zip" || is_archive(extension)
}

/// "fotos.tar.gz" es "fotos".
pub fn stem(name: &str) -> String {
    let (short, extension) = name.rsplit_once('.').unwrap_or((name, ""));
    let twice = matches!(extension.to_lowercase().as_str(), "gz" | "bz2" | "xz" | "zst") && short.to_lowercase().ends_with(".tar");
    let short = if twice { &short[..short.len() - 4] } else { short }.trim_end_matches([' ', '.']);
    if short.is_empty() { t!("Extraído", "Extracted").into() } else { short.to_owned() }
}

// Lo que cuenta el ayudante.

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Folder = 1,
    File = 2,
    /// Un enlace, o algo que Windows no tiene.
    Other = 3,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    Fine = 0,
    Damaged = 1,
    /// Tiene contraseña.
    Locked = 2,
}

pub enum Event {
    /// Empieza algo. Sin nombre si el formato no lo guarda. La fecha, en segundos desde 1970.
    Entry { name: String, kind: Kind, size: u64, modified: Option<i64> },
    /// Un trozo del último archivo, y cuánto se lleva leído del comprimido.
    Data(Vec<u8>, u64),
    /// El último archivo ha terminado.
    Close(State),
    End(State),
}

const DATA: u32 = 4;
const CLOSE: u32 = 5;
const END: u32 = 6;

pub struct Reading {
    helper: Listener<BufReader<std::process::ChildStdout>>,
}

impl Reading {
    /// `whole`: con los datos, y sin prisa.
    pub fn start(file: File, whole: bool) -> io::Result<Reading> {
        let helper = Helper::with_input(if whole { "--unpack" } else { "--list" }, file.into(), (!whole).then_some(PATIENCE))?;
        Ok(Reading { helper: helper.map(|output| BufReader::with_capacity(PIECE, output)) })
    }

    /// Para dejarlo desde otro hilo.
    pub fn leash(&self) -> std::sync::Arc<crate::pdf::Leash> {
        self.helper.leash.clone()
    }

    pub fn next(&mut self) -> io::Result<Event> {
        Event::read(&mut self.helper.output)
    }
}

impl Event {
    fn read(from: &mut impl Read) -> io::Result<Event> {
        let odd = || io::Error::from(io::ErrorKind::InvalidData);
        let bytes = |from: &mut dyn Read, most: usize| {
            let len = number(from)? as usize;
            if len > most {
                return Err(odd());
            }
            let mut bytes = vec![0; len];
            from.read_exact(&mut bytes).map(|()| bytes)
        };
        let long = |from: &mut dyn Read| {
            let mut eight = [0; 8];
            from.read_exact(&mut eight).map(|()| u64::from_le_bytes(eight))
        };
        let state = |n| match n {
            0 => State::Fine,
            2 => State::Locked,
            _ => State::Damaged,
        };
        Ok(match number(from)? {
            DATA => {
                let read = long(from)?;
                Event::Data(bytes(from, PIECE)?, read)
            }
            CLOSE => Event::Close(state(number(from)?)),
            END => Event::End(state(number(from)?)),
            kind @ 1..=3 => {
                let (size, modified) = (long(from)?, long(from)? as i64);
                let name = String::from_utf8(bytes(from, 1 << 20)?).map_err(|_| odd())?;
                Event::Entry { name, kind: [Kind::Folder, Kind::File, Kind::Other][kind as usize - 1], size, modified: (modified > 0).then_some(modified) }
            }
            _ => return Err(odd()),
        })
    }
}

pub fn listing(path: &str) -> Option<Document> {
    let mut reading = Reading::start(File::open(path).ok()?, false).ok()?;
    let mut rows = vec![vec![t!("Nombre", "Name").to_owned(), t!("Tamaño", "Size").into(), t!("Fecha", "Date").into()]];
    let mut cut = false;
    // Si se corta a medias, vale lo que haya llegado.
    while let Ok(event) = reading.next() {
        match event {
            Event::Entry { name, kind, size, modified } => {
                if rows.len() > ROWS {
                    cut = true;
                    break;
                }
                let name = if name.is_empty() { stem(&Path::new(path).file_name()?.to_string_lossy()) } else { name };
                let size = if kind == Kind::File && size > 0 { style::short_size(size) } else { String::new() };
                if name != "." && name != "./" {
                    rows.push(vec![name, size, modified.map(|s| style::date(ticks(s))).unwrap_or_default()]);
                }
            }
            Event::End(_) => break,
            _ => {}
        }
    }
    let count = rows.len() - 1;
    (count > 0).then(|| office::contents(rows, count, cut))
}

/// De segundos desde 1970 a intervalos de 100 ns desde 1601.
fn ticks(seconds: i64) -> u64 {
    (seconds.clamp(0, 1 << 40) as u64 + 11_644_473_600) * 10_000_000
}

// El ayudante.

type Archive = *mut c_void;
type Entry = *mut c_void;
type Act = unsafe extern "C" fn(Archive) -> c_int;

macro_rules! library {
    ($($name:ident: $kind:ty,)*) => {
        struct Library { $($name: $kind,)* }

        impl Library {
            /// Solo la de Windows, nunca una que haya al lado.
            unsafe fn load() -> Option<Library> {
                unsafe {
                    let module = LoadLibraryExW(w!("archiveint.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
                    if module.is_null() {
                        return None;
                    }
                    Some(Library { $($name: std::mem::transmute::<unsafe extern "system" fn() -> isize, $kind>(GetProcAddress(module, concat!("archive_", stringify!($name), "\0").as_ptr())?),)* })
                }
            }
        }
    };
}

library! {
    read_new: unsafe extern "C" fn() -> Archive,
    read_support_filter_gzip: Act,
    read_support_filter_bzip2: Act,
    read_support_filter_xz: Act,
    read_support_filter_lzma: Act,
    read_support_filter_zstd: Act,
    read_support_filter_compress: Act,
    read_support_format_zip: Act,
    read_support_format_rar: Act,
    read_support_format_rar5: Act,
    read_support_format_7zip: Act,
    read_support_format_tar: Act,
    read_support_format_cab: Act,
    read_support_format_iso9660: Act,
    read_support_format_cpio: Act,
    read_support_format_ar: Act,
    read_support_format_raw: Act,
    read_set_options: unsafe extern "C" fn(Archive, *const c_char) -> c_int,
    read_set_read_callback: unsafe extern "C" fn(Archive, unsafe extern "C" fn(Archive, *mut Source, *mut *const c_void) -> isize) -> c_int,
    read_set_seek_callback: unsafe extern "C" fn(Archive, unsafe extern "C" fn(Archive, *mut Source, i64, c_int) -> i64) -> c_int,
    read_set_callback_data: unsafe extern "C" fn(Archive, *mut Source) -> c_int,
    read_open1: Act,
    read_next_header: unsafe extern "C" fn(Archive, *mut Entry) -> c_int,
    read_data: unsafe extern "C" fn(Archive, *mut u8, usize) -> isize,
    format: Act,
    filter_count: Act,
    error_string: unsafe extern "C" fn(Archive) -> *const c_char,
    entry_pathname_w: unsafe extern "C" fn(Entry) -> *const u16,
    entry_hardlink_w: unsafe extern "C" fn(Entry) -> *const u16,
    entry_filetype: unsafe extern "C" fn(Entry) -> u16,
    entry_size: unsafe extern "C" fn(Entry) -> i64,
    entry_mtime: unsafe extern "C" fn(Entry) -> i64,
    entry_is_encrypted: unsafe extern "C" fn(Entry) -> c_int,
}

const OK: c_int = 0;
const EOF: c_int = 1;
const WARN: c_int = -20;
const FAILED: isize = -30;
/// Un comprimido sin nombres dentro, como un `.gz` suelto.
const RAW: c_int = 0x90000;

struct Source {
    file: File,
    buffer: Vec<u8>,
    read: u64,
}

unsafe extern "C" fn read(_: Archive, source: *mut Source, out: *mut *const c_void) -> isize {
    unsafe {
        let source = &mut *source;
        *out = source.buffer.as_ptr().cast();
        let Ok(n) = source.file.read(&mut source.buffer) else { return FAILED };
        source.read += n as u64;
        n as isize
    }
}

unsafe extern "C" fn seek(_: Archive, source: *mut Source, by: i64, from: c_int) -> i64 {
    let to = match from {
        0 => SeekFrom::Start(by.max(0) as u64),
        1 => SeekFrom::Current(by),
        _ => SeekFrom::End(by),
    };
    unsafe { (*source).file.seek(to).map_or(FAILED as i64, |at| at as i64) }
}

/// El archivo le llega ya abierto por la entrada.
pub fn run(whole: bool) -> i32 {
    let work = || -> io::Result<()> {
        drop_rights()?;
        let source = File::from(io::stdin().as_handle().try_clone_to_owned()?);
        let mut out = BufWriter::with_capacity(PIECE, File::from(io::stdout().as_handle().try_clone_to_owned()?));
        // RAR y 7z se leen aquí, mucho más rápido. Lo que se salga de lo normal, con la biblioteca de Windows.
        if whole && let Some(state) = fast::tell(&source, &mut out)? {
            say(&mut out, END)?;
            say(&mut out, state as u32)?;
            return out.flush();
        }
        let library = unsafe { Library::load() }.ok_or(io::ErrorKind::NotFound)?;
        let state = unsafe { library.tell(source, whole, &mut out)? };
        say(&mut out, END)?;
        say(&mut out, state as u32)?;
        out.flush()
    };
    work().is_err() as i32
}

impl Library {
    unsafe fn tell(&self, file: File, whole: bool, out: &mut impl Write) -> io::Result<State> {
        unsafe {
            let archive = (self.read_new)();
            // Uno a uno: algunos de los que trae abren otros archivos o programas.
            for act in [
                self.read_support_filter_gzip,
                self.read_support_filter_bzip2,
                self.read_support_filter_xz,
                self.read_support_filter_lzma,
                self.read_support_filter_zstd,
                self.read_support_filter_compress,
                self.read_support_format_zip,
                self.read_support_format_rar,
                self.read_support_format_rar5,
                self.read_support_format_7zip,
                self.read_support_format_tar,
                self.read_support_format_cab,
                self.read_support_format_iso9660,
                self.read_support_format_cpio,
                self.read_support_format_ar,
                self.read_support_format_raw,
            ] {
                act(archive);
            }
            // Los ZIP antiguos escriben las tildes como MS-DOS.
            let options = format!("zip:hdrcharset=CP{}\0", GetOEMCP());
            (self.read_set_options)(archive, options.as_ptr().cast());
            let mut source = Source { file, buffer: vec![0; PIECE], read: 0 };
            let source = &raw mut source;
            (self.read_set_callback_data)(archive, source);
            (self.read_set_read_callback)(archive, read);
            (self.read_set_seek_callback)(archive, seek);
            let mut buffer = vec![0u8; PIECE];
            let mut entry = null_mut();
            let mut code = (self.read_open1)(archive);
            while matches!(code, OK | WARN) {
                code = (self.read_next_header)(archive, &mut entry);
                if !matches!(code, OK | WARN) {
                    break;
                }
                let raw = (self.format)(archive) == RAW;
                // Cualquier cosa vale como archivo sin nombre: solo si de verdad estaba comprimida.
                if raw && (self.filter_count)(archive) < 2 {
                    return Ok(State::Damaged);
                }
                let name = (self.entry_pathname_w)(entry);
                let name = if raw || name.is_null() { String::new() } else { untangle(text_at(name)) };
                let kind = match (self.entry_filetype)(entry) {
                    _ if !(self.entry_hardlink_w)(entry).is_null() => Kind::Other,
                    0o040000 => Kind::Folder,
                    0o100000 | 0 => Kind::File,
                    _ => Kind::Other,
                };
                say(out, kind as u32)?;
                out.write_all(&(self.entry_size)(entry).max(0).to_le_bytes())?;
                out.write_all(&(self.entry_mtime)(entry).to_le_bytes())?;
                say(out, name.len() as u32)?;
                out.write_all(name.as_bytes())?;
                if !whole || kind != Kind::File {
                    continue;
                }
                let state = loop {
                    match (self.read_data)(archive, buffer.as_mut_ptr(), buffer.len()) {
                        0 => break State::Fine,
                        n if n > 0 => {
                            say(out, DATA)?;
                            out.write_all(&(*source).read.to_le_bytes())?;
                            say(out, n as u32)?;
                            out.write_all(&buffer[..n as usize])?;
                        }
                        _ if (self.entry_is_encrypted)(entry) != 0 => break State::Locked,
                        _ => break self.why(archive),
                    }
                };
                say(out, CLOSE)?;
                say(out, state as u32)?;
            }
            Ok(if code == EOF { State::Fine } else { self.why(archive) })
        }
    }

    unsafe fn why(&self, archive: Archive) -> State {
        unsafe {
            let text = (self.error_string)(archive);
            let text = if text.is_null() { "".into() } else { CStr::from_ptr(text).to_string_lossy() };
            if text.contains("ncrypt") || text.contains("assphrase") { State::Locked } else { State::Damaged }
        }
    }
}

/// Muchos programas guardan el nombre en UTF-8 sin decirlo, y llega leído letra a letra.
fn untangle(name: String) -> String {
    if name.is_ascii() {
        return name;
    }
    let bytes: Option<Vec<u8>> = name.chars().map(|c| u8::try_from(c as u32).ok()).collect();
    let read = |bytes: Vec<u8>| String::from_utf8(bytes).ok();
    bytes.and_then(read).or_else(|| dos(&name).and_then(read)).unwrap_or(name)
}

/// Los bytes que tendría en MS-DOS, si todas sus letras existen allí.
fn dos(name: &str) -> Option<Vec<u8>> {
    let wide: Vec<u16> = name.encode_utf16().collect();
    let (mut out, mut lost) = (vec![0u8; wide.len() * 2], 0);
    let n = unsafe { WideCharToMultiByte(CP_OEMCP, WC_NO_BEST_FIT_CHARS, wide.as_ptr(), wide.len() as i32, out.as_mut_ptr(), out.len() as i32, null(), &mut lost) };
    out.truncate(n.max(0) as usize);
    (n > 0 && lost == 0).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_out_right() {
        // UTF-8 leído como Latin-1, y nombres que ya estaban bien.
        assert_eq!(untangle("a\u{c3}\u{b1}o".into()), "año");
        assert_eq!(untangle("año 日本".into()), "año 日本");
        assert_eq!(untangle("año".into()), "año");
        assert_eq!(["a.tar.gz", "b.zip", "c .7z", "sin", "TAR.TAR.XZ", ".zip"].map(stem), ["a", "b", "c", "sin", "TAR", "Extraído"]);
    }

    #[test]
    fn the_library_has_everything() {
        assert!(unsafe { Library::load() }.is_some());
    }
}
