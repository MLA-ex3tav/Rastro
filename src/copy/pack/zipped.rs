//! Un ZIP escrito aquí: así un archivo grande se comprime por trozos, varios a la vez, y se juntan en uno normal que
//! abre cualquier programa.

use std::io::{self, Seek, SeekFrom, Write};

use flate2::{Compress, Compression, Crc, FlushCompress};

/// Cada trozo aprovecha lo último del anterior, como si se comprimiera seguido.
const WINDOW: usize = 32 << 10;
/// Comprime casi igual que el nivel 6 y va el doble de rápido.
const LEVEL: u32 = 3;
const FULL: u32 = u32::MAX;

/// Comprime un trozo. `before` es lo que iba delante; el último cierra.
pub fn deflate(before: &[u8], bytes: &[u8], last: bool) -> io::Result<Vec<u8>> {
    let mut press = Compress::new(Compression::new(LEVEL), false);
    if !before.is_empty() {
        press.set_dictionary(&before[before.len().saturating_sub(WINDOW)..]).map_err(io::Error::other)?;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2 + 256);
    let flush = if last { FlushCompress::Finish } else { FlushCompress::Sync };
    loop {
        let status = press.compress_vec(&bytes[press.total_in() as usize..], &mut out, flush).map_err(io::Error::other)?;
        let done = if last { status == flate2::Status::StreamEnd } else { press.total_in() as usize == bytes.len() && out.len() < out.capacity() };
        if done {
            return Ok(out);
        }
        out.reserve(bytes.len() / 4 + 256);
    }
}

pub fn crc(bytes: &[u8]) -> Crc {
    let mut crc = Crc::new();
    crc.update(bytes);
    crc
}

/// Cómo es algo de dentro, antes de saber lo que ocupa.
#[derive(Clone)]
pub struct Head {
    pub name: String,
    pub dir: bool,
    pub tight: bool,
    /// Fecha y hora de MS-DOS.
    pub time: (u16, u16),
    /// Puede pasar de 4 GB.
    pub large: bool,
}

struct Entry {
    head: Head,
    at: u64,
    crc: u32,
    packed: u64,
    size: u64,
}

pub struct Zipped<W> {
    out: W,
    at: u64,
    entries: Vec<Entry>,
    open: Option<Entry>,
}

fn put(to: &mut Vec<u8>, short: &[u16]) {
    short.iter().for_each(|n| to.extend(n.to_le_bytes()));
}

fn put4(to: &mut Vec<u8>, long: &[u32]) {
    long.iter().for_each(|n| to.extend(n.to_le_bytes()));
}

impl Entry {
    /// Lo que comparten la ficha de delante y la del índice: desde la versión hasta el largo del nombre.
    fn common(&self, version: u16, sizes: [u32; 2]) -> Vec<u8> {
        let mut out = Vec::new();
        let utf8 = if self.head.name.is_ascii() { 0 } else { 1 << 11 };
        put(&mut out, &[version, utf8, if self.head.tight { 0 } else { 8 }, self.head.time.1, self.head.time.0]);
        put4(&mut out, &[self.crc, sizes[0], sizes[1]]);
        put(&mut out, &[self.head.name.len() as u16]);
        out
    }

    fn local(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.head.name.len());
        put4(&mut out, &[0x0403_4B50]);
        let large = self.head.large;
        out.extend(self.common(if large { 45 } else { 20 }, if large { [FULL; 2] } else { [self.packed as u32, self.size as u32] }));
        put(&mut out, &[if large { 20 } else { 0 }]);
        out.extend(self.head.name.as_bytes());
        if large {
            put(&mut out, &[1, 16]);
            out.extend(self.size.to_le_bytes());
            out.extend(self.packed.to_le_bytes());
        }
        out
    }

    fn central(&self) -> Vec<u8> {
        let mut extra = Vec::new();
        let mut short = |n: u64| {
            if n >= FULL as u64 {
                extra.extend(n.to_le_bytes());
                FULL
            } else {
                n as u32
            }
        };
        // En este orden, y solo los que no caben.
        let (size, packed, at) = (short(self.size), short(self.packed), short(self.at));
        let version = if extra.is_empty() && !self.head.large { 20 } else { 45 };
        let mut out = Vec::with_capacity(80 + self.head.name.len());
        put4(&mut out, &[0x0201_4B50]);
        // Hecho en Unix: así los permisos valen en cualquier sitio.
        put(&mut out, &[3 << 8 | version]);
        out.extend(self.common(version, [packed, size]));
        put(&mut out, &[if extra.is_empty() { 0 } else { extra.len() as u16 + 4 }, 0, 0, 0]);
        put4(&mut out, &[if self.head.dir { 0o40755 << 16 | 0x10 } else { 0o100_644 << 16 }, at]);
        out.extend(self.head.name.as_bytes());
        if !extra.is_empty() {
            put(&mut out, &[1, extra.len() as u16]);
            out.extend(extra);
        }
        out
    }
}

impl<W: Write + Seek> Zipped<W> {
    pub fn new(out: W) -> Zipped<W> {
        Zipped { out, at: 0, entries: Vec::new(), open: None }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.at += bytes.len() as u64;
        Ok(())
    }

    /// Algo entero, ya comprimido.
    pub fn add(&mut self, head: Head, crc: u32, size: u64, packed: &[u8]) -> io::Result<()> {
        let entry = Entry { head, at: self.at, crc, packed: packed.len() as u64, size };
        self.put(&entry.local())?;
        self.put(packed)?;
        self.entries.push(entry);
        Ok(())
    }

    /// Algo que llegará por trozos, y del que aún no se sabe lo que ocupa.
    pub fn begin(&mut self, head: Head) -> io::Result<()> {
        let entry = Entry { head, at: self.at, crc: 0, packed: 0, size: 0 };
        self.put(&entry.local())?;
        self.open = Some(entry);
        Ok(())
    }

    pub fn more(&mut self, packed: &[u8]) -> io::Result<()> {
        if let Some(open) = &mut self.open {
            open.packed += packed.len() as u64;
        }
        self.put(packed)
    }

    /// Ya ha llegado entero: se completa su ficha. `false` si resultó más grande de lo que admite.
    pub fn end(&mut self, crc: u32, size: u64) -> io::Result<bool> {
        let Some(mut entry) = self.open.take() else { return Ok(false) };
        if !entry.head.large && size.max(entry.packed) >= FULL as u64 {
            self.open = Some(entry);
            return self.abort().map(|()| false);
        }
        (entry.crc, entry.size) = (crc, size);
        self.out.seek(SeekFrom::Start(entry.at))?;
        self.out.write_all(&entry.local())?;
        self.out.seek(SeekFrom::Start(self.at))?;
        self.entries.push(entry);
        Ok(true)
    }

    /// No se pudo leer entero: como si no hubiera estado.
    pub fn abort(&mut self) -> io::Result<()> {
        if let Some(entry) = self.open.take() {
            self.at = entry.at;
            self.out.seek(SeekFrom::Start(self.at))?;
        }
        Ok(())
    }

    /// Escribe el índice. Devuelve dónde acaba: detrás puede quedar algo de uno que se abandonó.
    pub fn finish(mut self) -> io::Result<(W, u64)> {
        let (start, count) = (self.at, self.entries.len() as u64);
        for some in std::mem::take(&mut self.entries).chunks(1000) {
            self.put(&some.iter().flat_map(Entry::central).collect::<Vec<_>>())?;
        }
        let (end, size) = (self.at, self.at - start);
        let mut tail = Vec::new();
        if count >= 0xFFFF || start >= FULL as u64 || size >= FULL as u64 {
            put4(&mut tail, &[0x0606_4B50]);
            tail.extend(44u64.to_le_bytes());
            put(&mut tail, &[3 << 8 | 45, 45]);
            put4(&mut tail, &[0, 0]);
            [count, count, size, start].iter().for_each(|n| tail.extend(n.to_le_bytes()));
            put4(&mut tail, &[0x0706_4B50, 0]);
            tail.extend(end.to_le_bytes());
            put4(&mut tail, &[1]);
        }
        put4(&mut tail, &[0x0605_4B50]);
        let few = count.min(0xFFFF) as u16;
        put(&mut tail, &[0, 0, few, few]);
        put4(&mut tail, &[size.min(FULL as u64) as u32, start.min(FULL as u64) as u32]);
        put(&mut tail, &[0]);
        self.put(&tail)?;
        self.out.flush()?;
        Ok((self.out, self.at))
    }
}
