//! RAR y 7z sin la biblioteca de Windows, que los descomprime con un solo hilo. Corre en el ayudante sin permisos y
//! cuenta lo mismo que ella. Antes de contar nada mira si sabe con todo: si no, `None`, y lo hace la de Windows.

use std::{
    cell::RefCell,
    collections::HashSet,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    os::windows::fs::FileExt,
    rc::Rc,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
    thread,
};

use rars::{ArchiveReadOptions, ArchiveReader, ErrorKind, ExtractionDecision, ExtractionErrorAction};
use sevenz_rust2::{Archive, ArchiveEntry, BlockDecoder, EncoderMethod, Password};

use super::{CLOSE, DATA, Kind, PIECE, State};
use crate::pdf::say;

/// Lo que cada mano descomprime en memoria antes de contarlo.
const HELD: u64 = 32 << 20;
/// Lo que pueden ocupar entre todos los diccionarios.
const ROOM: u64 = 1 << 30;
const HANDS: usize = 8;

pub fn tell(source: &File, out: &mut (impl Write + Send)) -> io::Result<Option<State>> {
    let mut mark = [0; 6];
    if source.seek_read(&mut mark, 0)? < mark.len() {
        return Ok(None);
    }
    let teller = Teller { len: source.metadata()?.len(), out, done: 0, total: 0 };
    let told = match &mark {
        b"Rar!\x1a\x07" => rar(source, teller)?,
        b"7z\xbc\xaf\x27\x1c" => seven(source, teller)?,
        _ => None,
    };
    if told.is_none() {
        // Leer aquí también mueve el sitio por el que va el archivo.
        let mut source = source;
        source.rewind()?;
    }
    Ok(told)
}

/// Cuenta lo que hay, en el mismo idioma que la biblioteca.
struct Teller<W> {
    out: W,
    /// Lo que ocupa el comprimido.
    len: u64,
    done: u64,
    total: u64,
}

impl<W: Write> Teller<W> {
    fn entry(&mut self, name: &str, kind: Kind, size: u64, modified: i64) -> io::Result<()> {
        say(&mut self.out, kind as u32)?;
        self.out.write_all(&size.to_le_bytes())?;
        self.out.write_all(&modified.to_le_bytes())?;
        say(&mut self.out, name.len() as u32)?;
        self.out.write_all(name.as_bytes())
    }

    fn data(&mut self, bytes: &[u8]) -> io::Result<()> {
        for piece in bytes.chunks(PIECE) {
            self.done += piece.len() as u64;
            let read = (self.done as f64 / self.total.max(1) as f64).min(1.0) * self.len as f64;
            say(&mut self.out, DATA)?;
            self.out.write_all(&(read as u64).to_le_bytes())?;
            say(&mut self.out, piece.len() as u32)?;
            self.out.write_all(piece)?;
        }
        Ok(())
    }

    fn close(&mut self, state: State) -> io::Result<()> {
        say(&mut self.out, CLOSE)?;
        say(&mut self.out, state as u32)
    }
}

// RAR.

/// Lo que se va descomprimiendo de un RAR sale por aquí.
struct Spout(std::sync::mpsc::SyncSender<Told>);

/// Del hilo que descomprime al que lo cuenta: así ninguno espera al otro.
enum Told {
    Entry(String, Kind, u64, i64),
    Data(Vec<u8>),
    Close(State),
}

impl Write for Spout {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.send(Told::Data(bytes.to_vec())).map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn rar(source: &File, mut teller: Teller<impl Write + Send>) -> io::Result<Option<State>> {
    let archive = match ArchiveReader::read_reader(At { file: source.try_clone()?, at: 0 }) {
        Ok(archive) => archive,
        Err(error) if matches!(error.kind(), ErrorKind::PasswordRequired | ErrorKind::BadPassword) => return Ok(Some(State::Locked)),
        Err(_) => return Ok(None),
    };
    if archive.is_volume() || archive.has_encrypted_headers() || archive.truncation().is_some() || !archive.header_damage().is_empty() {
        return Ok(None);
    }
    for member in archive.members() {
        if member.meta.is_encrypted {
            return Ok(Some(State::Locked));
        }
        // Los nombres antiguos en la letra de cada país los entiende mejor Windows.
        if !member.name_is_unicode() && !member.meta.name.is_ascii() || std::str::from_utf8(&member.meta.name).is_err() {
            return Ok(None);
        }
        teller.total = teller.total.saturating_add(member.meta.unpacked_size);
    }
    let (send, told) = std::sync::mpsc::sync_channel::<Told>(256);
    thread::scope(|scope| {
        let telling = scope.spawn(move || {
            told.into_iter().try_for_each(|told| match told {
                Told::Entry(name, kind, size, modified) => teller.entry(&name, kind, size, modified),
                Told::Data(bytes) => teller.data(&bytes),
                Told::Close(state) => teller.close(state),
            })
        });
        // Si hay uno abierto, y cómo va.
        let open = Rc::new(RefCell::new(None::<State>));
        let close = || match open.take() {
            Some(state) => send.send(Told::Close(state)).map_err(|_| rars::Error::from(io::Error::from(io::ErrorKind::BrokenPipe))),
            None => Ok(()),
        };
        let done = archive.extract_with_control_and_errors(
            ArchiveReadOptions::new().with_max_rar50_dictionary_bytes(4 << 30),
            |member| {
                close()?;
                let meta = &member.meta;
                let link = member.readable_redirection().is_some() || meta.host_os == Some(3) && !is_new(&archive) && meta.file_attr & 0o170000 == 0o120000;
                let kind = if link { Kind::Other } else if meta.is_directory { Kind::Folder } else { Kind::File };
                let modified = meta.modification_time().map_or(0, |t| t.unix_seconds());
                let name = String::from_utf8_lossy(&meta.name).into_owned();
                send.send(Told::Entry(name, kind, meta.unpacked_size, modified)).map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
                if kind == Kind::File {
                    open.replace(Some(State::Fine));
                    return Ok(ExtractionDecision::Extract(Box::new(Spout(send.clone()))));
                }
                // En uno sólido no se puede saltar nada que tenga datos.
                Ok(if kind == Kind::Other && meta.packed_size > 0 { ExtractionDecision::Extract(Box::new(io::sink())) } else { ExtractionDecision::Skip })
            },
            |_, _| {
                if let Some(state) = &mut *open.borrow_mut() {
                    *state = State::Damaged;
                }
                Ok(ExtractionErrorAction::Continue)
            },
        );
        if done.is_err()
            && let Some(state) = &mut *open.borrow_mut()
        {
            *state = State::Damaged;
        }
        let _ = close();
        drop(send);
        telling.join().unwrap_or_else(|_| Err(io::ErrorKind::Other.into()))?;
        Ok(Some(if done.is_ok() { State::Fine } else { State::Damaged }))
    })
}

fn is_new(archive: &rars::Archive) -> bool {
    matches!(archive, rars::Archive::Rar50Plus(_))
}

// 7z.

/// El mismo archivo abierto, leído desde varios sitios a la vez.
struct At {
    file: File,
    at: u64,
}

impl Read for At {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        let n = self.file.seek_read(into, self.at)?;
        self.at += n as u64;
        Ok(n)
    }
}

impl Seek for At {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
            SeekFrom::End(by) => self.file.metadata()?.len().checked_add_signed(by),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

/// Los métodos que se saben leer.
const KNOWN: &[&[u8]] = &[
    EncoderMethod::ID_COPY, EncoderMethod::ID_LZMA, EncoderMethod::ID_LZMA2, EncoderMethod::ID_PPMD, EncoderMethod::ID_BZIP2, EncoderMethod::ID_DEFLATE, EncoderMethod::ID_DELTA,
    EncoderMethod::ID_BCJ_X86, EncoderMethod::ID_BCJ_ARM64, EncoderMethod::ID_BCJ_ARM, EncoderMethod::ID_BCJ2,
];

/// La memoria que pide para sí cada método.
fn dictionary(id: &[u8], properties: &[u8]) -> u64 {
    let four = |at: usize| properties.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()) as u64);
    match properties {
        [bits, ..] if id == EncoderMethod::ID_LZMA2 => (2 | (*bits & 1) as u64) << (*bits as u32 / 2 + 11).min(31),
        _ if id == EncoderMethod::ID_LZMA || id == EncoderMethod::ID_PPMD => four(1),
        _ => 0,
    }
}

/// La fecha de un 7z, de intervalos de 100 ns desde 1601 a segundos desde 1970.
fn date(entry: &ArchiveEntry) -> i64 {
    if entry.has_last_modified_date { (u64::from(entry.last_modified_date) / 10_000_000) as i64 - 11_644_473_600 } else { 0 }
}

fn sort(entry: &ArchiveEntry) -> Kind {
    let unix = if entry.windows_attributes & 0x8000 != 0 { entry.windows_attributes >> 16 & 0o170000 } else { 0 };
    // 0x400: un punto de reanálisis de Windows.
    let link = entry.is_anti_item || entry.has_windows_attributes && (entry.windows_attributes & 0x400 != 0 || unix == 0o120000);
    if link { Kind::Other } else if entry.is_directory { Kind::Folder } else { Kind::File }
}

fn seven(source: &File, teller: Teller<impl Write + Send>) -> io::Result<Option<State>> {
    let open = || io::Result::Ok(io::BufReader::with_capacity(PIECE, At { file: source.try_clone()?, at: 0 }));
    let password = Password::empty();
    let archive = match Archive::read(&mut open()?, &password) {
        Ok(archive) => archive,
        // Con contraseña hasta en los nombres.
        Err(sevenz_rust2::Error::PasswordRequired | sevenz_rust2::Error::MaybeBadPassword(_)) => return Ok(Some(State::Locked)),
        Err(sevenz_rust2::Error::UnsupportedCompressionMethod(name)) if name.contains("AES") => return Ok(Some(State::Locked)),
        Err(_) => return Ok(None),
    };
    let mut most = 1 << 20;
    for coder in archive.blocks.iter().flat_map(|b| &b.coders) {
        let id = coder.encoder_method_id();
        if id == EncoderMethod::ID_AES256_SHA256 {
            return Ok(Some(State::Locked));
        }
        if !KNOWN.contains(&id) {
            return Ok(None);
        }
        most = most.max(dictionary(id, coder.properties()));
    }
    // Si un nombre se repite, cuenta el orden: de eso se ocupa Windows.
    let mut names = HashSet::new();
    if !archive.files.iter().filter(|f| !f.is_directory).all(|f| names.insert(f.name.to_lowercase())) {
        return Ok(None);
    }
    let teller = Mutex::new(Teller { total: archive.files.iter().fold(0, |sum, f| sum.saturating_add(f.size)), ..teller });
    let tell = |entry: &ArchiveEntry, from: &mut dyn Read| -> io::Result<()> {
        let kind = sort(entry);
        let first = |teller: &mut Teller<_>| teller.entry(&entry.name, kind, entry.size, date(entry));
        if kind != Kind::File {
            return first(&mut teller.lock().unwrap());
        }
        let mut held = Vec::new();
        let mut read = from.take(HELD).read_to_end(&mut held);
        // Desde aquí nadie más cuenta nada hasta que este acaba.
        let mut teller = teller.lock().unwrap();
        first(&mut teller)?;
        teller.data(&held)?;
        if held.len() as u64 == HELD {
            held.truncate(PIECE);
            read = loop {
                match from.read(&mut held) {
                    Ok(0) => break Ok(0),
                    Ok(n) => teller.data(&held[..n])?,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => break Err(error),
                }
            };
        }
        teller.close(if read.is_ok() { State::Fine } else { State::Damaged })?;
        read.map(drop)
    };
    for (entry, _) in archive.files.iter().zip(&archive.stream_map.file_block_index).filter(|(_, block)| block.is_none()) {
        tell(entry, &mut io::empty())?;
    }
    let cores = thread::available_parallelism().map_or(1, |n| n.get());
    let hands = archive.blocks.len().min(cores).min(HANDS).min((ROOM / most) as usize).max(1);
    let (next, hurt) = (AtomicUsize::new(0), AtomicBool::new(false));
    thread::scope(|scope| {
        for _ in 0..hands {
            scope.spawn(|| {
                let Ok(mut source) = open() else { return hurt.store(true, Relaxed) };
                loop {
                    let block = next.fetch_add(1, Relaxed);
                    if block >= archive.blocks.len() {
                        return;
                    }
                    let decoder = BlockDecoder::new((cores / hands).max(1) as u32, block, &archive, &password, &mut source);
                    if decoder.for_each_entries(&mut |entry, from| Ok(tell(entry, from).map(|()| true)?)).is_err() {
                        hurt.store(true, Relaxed);
                    }
                }
            });
        }
    });
    Ok(Some(if hurt.into_inner() { State::Damaged } else { State::Fine }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::Event;

    /// Lo que se cuenta de un comprimido: cada cosa con su tamaño y cómo salió, por orden de nombre.
    fn told(name: &str, bytes: &[u8]) -> Option<(Vec<(String, Kind, Vec<u8>, Option<State>)>, State)> {
        static TURN: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!("rastro-{}-{}-{name}", std::process::id(), TURN.fetch_add(1, Relaxed)));
        std::fs::write(&path, bytes).unwrap();
        let mut out = Vec::new();
        let state = tell(&File::open(&path).unwrap(), &mut out);
        std::fs::remove_file(&path).unwrap();
        let state = state.unwrap()?;
        let (mut from, mut found) = (out.as_slice(), Vec::<(String, Kind, Vec<u8>, Option<State>)>::new());
        while !from.is_empty() {
            match Event::read(&mut from).unwrap() {
                Event::Entry { name, kind, size, modified } => {
                    assert!(modified.is_some_and(|m| m > 1_700_000_000), "{name}");
                    found.push((name.replace('\\', "/"), kind, Vec::with_capacity(size as usize), None));
                }
                Event::Data(bytes, _) => found.last_mut().unwrap().2.extend(bytes),
                Event::Close(state) => found.last_mut().unwrap().3 = Some(state),
                Event::End(_) => unreachable!(),
            }
        }
        found.sort_by(|a, b| a.0.cmp(&b.0));
        Some((found, state))
    }

    const GOOD: [(&str, &[u8]); 4] = [
        ("suelto.rar", include_bytes!("muestras/suelto.rar")),
        ("seguido.rar", include_bytes!("muestras/seguido.rar")),
        ("suelto.7z", include_bytes!("muestras/suelto.7z")),
        ("seguido.7z", include_bytes!("muestras/seguido.7z")),
    ];

    #[test]
    fn reads_rar_and_7z() {
        for (name, bytes) in GOOD {
            let (found, state) = told(name, bytes).unwrap();
            assert_eq!(state, State::Fine, "{name}");
            let names: Vec<_> = found.iter().map(|f| (f.0.trim_end_matches('/'), f.1)).collect();
            let expected = [("caja", Kind::Folder), ("caja/año.txt", Kind::File), ("caja/dentro", Kind::Folder), ("caja/dentro/b.bin", Kind::File), ("caja/nada.txt", Kind::File), ("caja/vacia", Kind::Folder)];
            for one in expected {
                assert!(names.contains(&one), "{name}: {one:?} {names:?}");
            }
            assert_eq!(names.len(), expected.len(), "{name}");
            let file = |n: &str| found.iter().find(|f| f.0 == n).unwrap();
            assert_eq!(file("caja/dentro/b.bin").2, (0..3000u32).map(|i| (i * i >> 3) as u8).collect::<Vec<_>>(), "{name}");
            assert!(file("caja/nada.txt").2.is_empty());
            assert!(found.iter().all(|f| f.3 == (f.1 == Kind::File).then_some(State::Fine)), "{name}");
        }
    }

    #[test]
    fn asks_for_the_password() {
        for (name, bytes) in [("clave.rar", &include_bytes!("muestras/clave.rar")[..]), ("clave.7z", include_bytes!("muestras/clave.7z")), ("oculto.7z", include_bytes!("muestras/oculto.7z"))] {
            assert_eq!(told(name, bytes), Some((vec![], State::Locked)), "{name}");
        }
    }

    /// Un byte cambiado en cualquier sitio, o el final cortado: nunca se da por bueno algo distinto.
    #[test]
    fn a_damaged_one_never_passes_for_good() {
        for (name, bytes) in GOOD {
            let whole = told(name, bytes).unwrap().0;
            let check = |bytes: &[u8]| {
                let Some((found, state)) = told(name, bytes) else { return };
                for file in found.iter().filter(|f| f.1 == Kind::File && state == State::Fine && f.3 == Some(State::Fine)) {
                    // El nombre no siempre lo protege el formato, pero los datos sí.
                    assert!(whole.iter().any(|w| w.2 == file.2), "{name}: {}", file.0);
                }
            };
            for at in (0..bytes.len()).step_by(29) {
                let mut hurt = bytes.to_vec();
                hurt[at] ^= 0x55;
                check(&hurt);
            }
            for cut in (6..bytes.len()).step_by(97) {
                check(&bytes[..cut]);
            }
        }
    }

    #[test]
    fn leaves_the_rest_to_windows() {
        assert!(told("otro.tar", b"no es ni uno ni otro").is_none());
        assert!(told("corto.7z", b"7z").is_none());
    }
}
