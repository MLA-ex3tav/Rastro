//! Lo que muestra la lista: carpetas, discos y resultados, con su orden y su historial.

use std::{
    cmp::Ordering,
    io,
    os::windows::fs::MetadataExt,
    path::Path,
    ptr::null_mut,
    sync::{
        Mutex,
        mpsc::{self, Receiver},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime},
};

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, FIND_FIRST_EX_LARGE_FETCH, FindClose, FindExInfoBasic, FindExSearchNameMatch,
        FindFirstFileExW, FindNextFileW, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW, WIN32_FIND_DATAW,
    },
    UI::Shell::StrCmpLogicalW,
};

use crate::guard;

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// La papelera como la llama Windows. Aquí hace de ruta: en pestañas, historial y panel lateral.
pub const BIN: &str = "shell:RecycleBinFolder";

pub fn is_bin(path: &str) -> bool {
    path.eq_ignore_ascii_case(BIN)
}

#[derive(Clone, PartialEq, Debug)]
pub enum Place {
    Computer,
    /// Lo borrado, de todos los discos.
    Bin,
    Folder(String),
    /// Resultados dentro de una carpeta; vacía significa todo el equipo.
    Search { folder: String, query: String },
    /// Qué ocupa espacio en una carpeta.
    Sizes(String),
    /// Archivos repetidos dentro de una carpeta.
    Twins(String),
}

impl Place {
    /// Una lista hecha a propósito, que no se actualiza sola como una carpeta.
    pub fn is_report(&self) -> bool {
        matches!(self, Place::Sizes(_) | Place::Twins(_))
    }

    /// Carpeta en la que se está, o vacío en "Este equipo".
    pub fn folder(&self) -> &str {
        match self {
            Place::Computer => "",
            Place::Bin => BIN,
            Place::Folder(path) => path,
            Place::Search { folder, .. } => folder,
            Place::Sizes(folder) | Place::Twins(folder) => folder,
        }
    }

    pub fn of(folder: &str) -> Place {
        match folder {
            "" => Place::Computer,
            path if is_bin(path) => Place::Bin,
            path => Place::Folder(path.to_owned()),
        }
    }

    pub fn title(&self) -> String {
        match self {
            Place::Computer => t!("Este equipo", "This PC").into(),
            Place::Bin => t!("Papelera", "Recycle Bin").into(),
            Place::Folder(path) => crumbs(path).pop().unwrap().0,
            Place::Search { query, .. } => tf!("{query}: resultados", "{query}: results", query = query),
            Place::Sizes(folder) => tf!("Espacio en {folder}", "Space in {folder}", folder = crumbs(folder).pop().unwrap().0),
            Place::Twins(folder) => tf!("Duplicados en {folder}", "Duplicates in {folder}", folder = crumbs(folder).pop().unwrap().0),
        }
    }

    pub fn up(&self) -> Option<Place> {
        let folder = self.folder();
        if folder.is_empty() {
            return None;
        }
        if is_bin(folder) {
            return Some(if matches!(self, Place::Bin) { Place::Computer } else { Place::Bin });
        }
        // Desde un informe se sube dentro del informe.
        if let (Place::Sizes(_), Some(parent)) = (self, Path::new(folder).parent()) {
            return Some(Place::Sizes(parent.to_string_lossy().into_owned()));
        }
        Some(Path::new(folder).parent().map_or(Place::Computer, |p| Place::Folder(p.to_string_lossy().into_owned())))
    }
}

/// Tramos de la ruta con la carpeta a la que lleva cada uno.
pub fn crumbs(folder: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if is_bin(folder) {
        out.push((Place::Bin.title(), BIN.to_owned()));
    } else if !folder.is_empty() {
        for step in Path::new(folder).ancestors() {
            let name = step.file_name().map_or_else(|| step.to_string_lossy().trim_end_matches('\\').to_owned(), |n| n.to_string_lossy().into_owned());
            out.push((name, step.to_string_lossy().into_owned()));
        }
    }
    out.push((t!("Este equipo", "This PC").into(), String::new()));
    out.reverse();
    out
}

#[derive(Clone, Debug, Default)]
pub struct Row {
    pub name: String,
    /// Carpeta que la contiene, terminada en `\`. Vacía en los discos.
    pub folder: String,
    pub dir: bool,
    pub size: Option<u64>,
    /// Intervalos de 100 ns desde 1601, en hora universal.
    pub modified: Option<u64>,
    pub hidden: bool,
    /// Nombre visible, solo en los discos.
    pub label: String,
    /// Solo en la papelera: la carpeta en la que estaba. Allí `label` es el nombre que tenía.
    pub was: Option<Box<str>>,
    /// Espacio libre en los discos; en los informes, las milésimas del total o el número de grupo.
    pub free: Option<u64>,
    /// Posición original: así se devuelve el orden de relevancia y se casan los datos tardíos.
    pub seq: u32,
}

impl Row {
    pub fn path(&self) -> String {
        if self.folder.is_empty() { self.name.clone() } else { format!("{}{}", self.folder, self.name) }
    }

    pub fn shown(&self) -> &str {
        if self.label.is_empty() { &self.name } else { &self.label }
    }

    /// El nombre por el que se ordena: en la papelera, el que tenía.
    fn sorted(&self) -> &str {
        if self.was.is_some() { &self.label } else { &self.name }
    }

    /// La carpeta que se enseña: en la papelera, donde estaba.
    pub fn place(&self) -> &str {
        self.was.as_deref().unwrap_or(&self.folder)
    }

    pub fn extension(&self) -> String {
        Path::new(&self.name).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
    }

    pub fn fill(&mut self, meta: &std::fs::Metadata) {
        self.dir = meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0;
        self.size = (!self.dir).then(|| meta.file_size());
        self.modified = Some(meta.last_write_time());
        self.hidden = meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0;
    }
}

/// Una carpeta que se empezó a leer antes de tener ventana: cuál, cómo estaba y su lectura.
type Ahead = (String, Receiver<Option<SystemTime>>, JoinHandle<io::Result<Vec<Row>>>);
static AHEAD: Mutex<Option<Ahead>> = Mutex::new(None);

fn changed(folder: &str) -> Option<SystemTime> {
    std::fs::metadata(folder).and_then(|m| m.modified()).ok()
}

pub fn read_ahead(folder: String) {
    // El hilo la mira, la lee y la ordena por nombre mientras se crea la ventana.
    let path = folder.clone();
    let (send, when) = mpsc::channel();
    let reading = thread::spawn(move || {
        let _ = send.send(changed(&path));
        let mut rows = read(&path, shows_hidden());
        if let Ok(rows) = &mut rows {
            let mut kinds: Vec<String> = Vec::new();
            for row in rows.iter().take(500).filter(|r| !r.dir) {
                let kind = row.extension();
                if kinds.len() < 12 && !kinds.contains(&kind) {
                    kinds.push(kind);
                }
            }
            // Mientras se crea la ventana. Lo que Windows ya ha buscado una vez lo da al momento.
            thread::spawn(move || crate::window::ask_kinds(&kinds));
            sort(rows, Key::Name, false);
        }
        rows
    });
    *AHEAD.lock().unwrap() = Some((folder, when, reading));
}

/// Lo leído por adelantado, una sola vez. No vale si la carpeta ha cambiado antes de empezar a vigilarla.
pub fn take_ahead(folder: &str) -> Option<io::Result<Vec<Row>>> {
    let (path, when, reading) = AHEAD.lock().unwrap().take()?;
    if path != folder {
        return None;
    }
    let rows = reading.join().ok()?;
    let before = when.recv().ok().flatten();
    (rows.is_err() || before.is_some() && before == changed(folder)).then_some(rows)
}

/// La fila de algo que hay en una carpeta, si se enseña. Lo oculto del sistema, nunca.
pub fn entry(base: &str, name: String, attributes: u32, size: u64, modified: u64, seq: u32, show_hidden: bool) -> Option<Row> {
    let (hidden, system) = (attributes & FILE_ATTRIBUTE_HIDDEN != 0, attributes & FILE_ATTRIBUTE_SYSTEM != 0);
    if hidden && (system || !show_hidden) {
        return None;
    }
    let dir = attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    Some(Row { name, folder: base.to_owned(), dir, size: (!dir).then_some(size), modified: Some(modified), hidden, seq, ..Default::default() })
}

pub fn read(folder: &str, show_hidden: bool) -> io::Result<Vec<Row>> {
    struct Find(HANDLE);
    impl Drop for Find {
        fn drop(&mut self) {
            unsafe { FindClose(self.0) };
        }
    }
    let base = if folder.ends_with('\\') { folder.to_owned() } else { format!("{folder}\\") };
    let pattern = wide(&format!("{base}*"));
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    let handle = unsafe {
        FindFirstFileExW(pattern.as_ptr(), FindExInfoBasic, (&raw mut data).cast(), FindExSearchNameMatch, null_mut(), FIND_FIRST_EX_LARGE_FETCH)
    };
    if handle == INVALID_HANDLE_VALUE {
        let error = io::Error::last_os_error();
        let allowed = if error.kind() == io::ErrorKind::PermissionDenied { guard::list(folder, show_hidden) } else { None };
        return allowed.unwrap_or(Err(error));
    }
    let _guard = Find(handle);
    // Primero solo se apunta lo que dice Windows, todo seguido; las filas se hacen después, entre varios hilos si son muchas.
    let (mut names, mut found) = (Vec::<u16>::new(), Vec::with_capacity(64));
    loop {
        let raw = &data.cFileName;
        let len = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
        let dots = (len == 1 && raw[0] == b'.' as u16) || (len == 2 && raw[0] == b'.' as u16 && raw[1] == b'.' as u16);
        if !dots {
            let size = ((data.nFileSizeHigh as u64) << 32) | data.nFileSizeLow as u64;
            let modified = ((data.ftLastWriteTime.dwHighDateTime as u64) << 32) | data.ftLastWriteTime.dwLowDateTime as u64;
            found.push((names.len(), len, data.dwFileAttributes, size, modified));
            names.extend_from_slice(&raw[..len]);
        }
        if unsafe { FindNextFileW(handle, &mut data) } == 0 {
            break;
        }
    }
    let row = |&(at, len, attributes, size, modified): &(usize, usize, u32, u64, u64)| {
        entry(&base, String::from_utf16_lossy(&names[at..at + len]), attributes, size, modified, 0, show_hidden)
    };
    let mut rows: Vec<Row> = if found.len() < 4_000 { found.iter().filter_map(row).collect() } else { found.par_iter().filter_map(row).collect() };
    for (seq, row) in rows.iter_mut().enumerate() {
        row.seq = seq as u32;
    }
    Ok(rows)
}

/// Nombre visible de un disco: "Datos (D:)".
pub fn drive_label(root: &str) -> String {
    let mut label = [0u16; 64];
    let path = wide(root);
    unsafe { GetVolumeInformationW(path.as_ptr(), label.as_mut_ptr(), 64, null_mut(), null_mut(), null_mut(), null_mut(), 0) };
    let label = String::from_utf16_lossy(&label);
    let label = match (label.trim_end_matches('\0'), unsafe { GetDriveTypeW(path.as_ptr()) }) {
        ("", 2) => t!("Disco extraíble", "Removable drive"),
        ("", 4) => t!("Unidad de red", "Network drive"),
        ("", 5) => t!("Unidad de CD", "CD drive"),
        ("", _) => t!("Disco local", "Local disk"),
        (label, _) => label,
    };
    format!("{label} ({})", &root[..2])
}

fn drive(seq: usize, name: String) -> Row {
    let (mut free, mut total) = (0, 0);
    let ok = unsafe { GetDiskFreeSpaceExW(wide(&name).as_ptr(), &mut free, &mut total, null_mut()) } != 0;
    Row { label: drive_label(&name), name, dir: true, size: ok.then_some(total), free: ok.then_some(free), seq: seq as u32, ..Default::default() }
}

/// Entrega los discos. Si alguno está dormido, primero los entrega sin sus datos y luego completos.
pub fn drives(mut show: impl FnMut(Vec<Row>)) {
    let mask = unsafe { GetLogicalDrives() };
    let roots = (0..26u8).filter(|i| mask & (1 << i) != 0).map(|i| format!("{}:\\", (b'A' + i) as char));
    let (send, ready) = mpsc::channel();
    let mut rows: Vec<Row> = Vec::new();
    // Cada disco por su cuenta: uno lento no retrasa a los demás.
    for (seq, name) in roots.enumerate() {
        rows.push(Row { label: tf!("Disco ({n})", "Drive ({n})", n = &name[..2]), name: name.clone(), dir: true, seq: seq as u32, ..Default::default() });
        let send = send.clone();
        thread::spawn(move || drop(send.send(drive(seq, name))));
    }
    drop(send);
    let (limit, mut left) = (Instant::now() + Duration::from_millis(200), rows.len());
    while let Ok(row) = ready.recv_timeout(limit.saturating_duration_since(Instant::now())) {
        let seq = row.seq as usize;
        rows[seq] = row;
        left -= 1;
    }
    show(rows.clone());
    if left > 0 {
        for row in ready {
            let seq = row.seq as usize;
            rows[seq] = row;
            show(rows.clone());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Key {
    Relevance,
    Name,
    Folder,
    Modified,
    Kind,
    Size,
    Free,
    /// El tamaño, con carpetas y archivos mezclados.
    Weight,
    Share,
    Group,
}

/// Orden natural ASCII sin pasar por FFI: "foto2" va antes que "foto10".
fn natural_ascii(a: &[u8], b: &[u8]) -> Ordering {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let (ca, cb) = (a[i], b[j]);
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let (ia, ib) = (i, j);
            while i < a.len() && a[i].is_ascii_digit() {
                i += 1;
            }
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            let mut sa = &a[ia..i];
            let mut sb = &b[ib..j];
            while sa.len() > 1 && sa[0] == b'0' {
                sa = &sa[1..];
            }
            while sb.len() > 1 && sb[0] == b'0' {
                sb = &sb[1..];
            }
            let ord = sa.len().cmp(&sb.len()).then_with(|| sa.cmp(sb)).then_with(|| (i - ia).cmp(&(j - ib)));
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            let ord = ca.to_ascii_lowercase().cmp(&cb.to_ascii_lowercase());
            if ord != Ordering::Equal {
                return ord;
            }
            i += 1;
            j += 1;
        }
    }
    a.len().cmp(&b.len())
}

/// El orden de Windows: "foto2" va antes que "foto10".
fn natural_str(a: &str, a_wide: &[u16], b: &str, b_wide: &[u16]) -> Ordering {
    if a_wide.is_empty() && b_wide.is_empty() {
        natural_ascii(a.as_bytes(), b.as_bytes())
    } else if a_wide.is_empty() {
        let aw = wide(a);
        unsafe { StrCmpLogicalW(aw.as_ptr(), b_wide.as_ptr()) }.cmp(&0)
    } else if b_wide.is_empty() {
        let bw = wide(b);
        unsafe { StrCmpLogicalW(a_wide.as_ptr(), bw.as_ptr()) }.cmp(&0)
    } else {
        unsafe { StrCmpLogicalW(a_wide.as_ptr(), b_wide.as_ptr()) }.cmp(&0)
    }
}

/// Carpetas primero, como el Explorador; al invertir, después.
pub fn sort(rows: &mut Vec<Row>, key: Key, descending: bool) {
    let any_non_ascii = rows.iter().any(|r| !r.sorted().is_ascii() || (key == Key::Folder && !r.place().is_ascii()));
    if !any_non_ascii && !matches!(key, Key::Kind) {
        rows.par_sort_unstable_by(|a, b| {
            if key == Key::Relevance {
                return a.seq.cmp(&b.seq);
            }
            let by_key = match key {
                Key::Folder => natural_ascii(a.place().as_bytes(), b.place().as_bytes()),
                Key::Modified => a.modified.cmp(&b.modified),
                Key::Size | Key::Weight | Key::Share => a.size.cmp(&b.size),
                Key::Free => a.free.cmp(&b.free),
                Key::Group => a.free.cmp(&b.free).then(a.seq.cmp(&b.seq)),
                _ => Ordering::Equal,
            };
            let dirs = if matches!(key, Key::Weight | Key::Share) { Ordering::Equal } else { b.dir.cmp(&a.dir) };
            let order = dirs.then(by_key).then_with(|| natural_ascii(a.sorted().as_bytes(), b.sorted().as_bytes())).then(a.seq.cmp(&b.seq));
            if descending { order.reverse() } else { order }
        });
        return;
    }
    let mut keyed: Vec<_> = std::mem::take(rows)
        .into_par_iter()
        .map(|row| {
            let name = if row.sorted().is_ascii() { Vec::new() } else { wide(row.sorted()) };
            let extra_str = match key {
                Key::Kind => row.extension(),
                _ => String::new(),
            };
            let extra = match key {
                Key::Folder if !row.place().is_ascii() => wide(row.place()),
                Key::Kind if !extra_str.is_ascii() => wide(&extra_str),
                _ => Vec::new(),
            };
            (name, extra_str, extra, row)
        })
        .collect();
    keyed.par_sort_unstable_by(|(name_a, extra_sa, extra_a, a), (name_b, extra_sb, extra_b, b)| {
        if key == Key::Relevance {
            return a.seq.cmp(&b.seq);
        }
        let by_key = match key {
            Key::Folder => natural_str(a.place(), extra_a, b.place(), extra_b),
            Key::Kind => natural_str(extra_sa, extra_a, extra_sb, extra_b),
            Key::Modified => a.modified.cmp(&b.modified),
            Key::Size | Key::Weight | Key::Share => a.size.cmp(&b.size),
            Key::Free => a.free.cmp(&b.free),
            Key::Group => a.free.cmp(&b.free).then(a.seq.cmp(&b.seq)),
            _ => Ordering::Equal,
        };
        let dirs = if matches!(key, Key::Weight | Key::Share) { Ordering::Equal } else { b.dir.cmp(&a.dir) };
        let order = dirs.then(by_key).then_with(|| natural_str(a.sorted(), name_a, b.sorted(), name_b)).then(a.seq.cmp(&b.seq));
        if descending { order.reverse() } else { order }
    });
    rows.extend(keyed.into_iter().map(|k| k.3));
}

/// Pone los datos nuevos en su fila y quita las que ya no están. Dice si ha cambiado algo de lo que decide el orden `key`.
/// Con miles de filas llegan datos varias veces por segundo: no se copia la lista entera cada vez.
pub fn merge(rows: &mut Vec<Row>, fresh: Vec<Row>, gone: &[u32], key: Key) -> bool {
    let mut moves = false;
    if !fresh.is_empty() {
        let mut leftover = Vec::new();
        for new in fresh {
            if let Some(row) = rows.get_mut(new.seq as usize)
                && row.seq == new.seq
            {
                moves |= match key {
                    Key::Modified => new.modified != row.modified,
                    Key::Size => new.size != row.size,
                    _ => false,
                };
                *row = new;
            } else {
                leftover.push(new);
            }
        }
        if !leftover.is_empty() {
            let (mut min_seq, mut max_seq) = (u32::MAX, 0u32);
            let mut map = FxHashMap::with_capacity_and_hasher(leftover.len(), Default::default());
            for row in leftover {
                min_seq = min_seq.min(row.seq);
                max_seq = max_seq.max(row.seq);
                map.insert(row.seq, row);
            }
            for row in rows.iter_mut() {
                if row.seq < min_seq || row.seq > max_seq {
                    continue;
                }
                if let Some(new) = map.remove(&row.seq) {
                    moves |= match key {
                        Key::Modified => new.modified != row.modified,
                        Key::Size => new.size != row.size,
                        _ => false,
                    };
                    *row = new;
                    if map.is_empty() {
                        break;
                    }
                }
            }
        }
    }
    if !gone.is_empty() {
        if gone.len() <= 8 {
            rows.retain(|r| !gone.contains(&r.seq));
        } else {
            let gone: FxHashSet<u32> = gone.iter().copied().collect();
            rows.retain(|r| !gone.contains(&r.seq));
        }
    }
    moves || !gone.is_empty()
}

#[derive(Clone, Copy, PartialEq)]
pub enum Move {
    New,
    Back,
    Forward,
    /// Volver a leer donde ya se está.
    Stay,
}

pub struct History {
    past: Vec<Place>,
    pub now: Place,
    future: Vec<Place>,
}

impl History {
    pub fn new() -> History {
        History { past: Vec::new(), now: Place::Computer, future: Vec::new() }
    }

    pub fn peek(&self, step: Move) -> Option<&Place> {
        match step {
            Move::Back => self.past.last(),
            Move::Forward => self.future.last(),
            _ => Some(&self.now),
        }
    }

    /// A dónde lleva un paso. Viendo qué ocupa espacio, atrás no quita ese modo: enseña así la carpeta anterior.
    pub fn target(&self, step: Move) -> Option<Place> {
        let place = self.peek(step)?;
        if step != Move::Back || !matches!(self.now, Place::Sizes(_)) {
            return Some(place.clone());
        }
        // La misma carpeta sin el modo sería quitarlo, así que se salta. Si no hay nada antes, sí se vuelve a ella.
        let same = |p: &&Place| p.folder().eq_ignore_ascii_case(self.now.folder());
        Some(match self.past.iter().rev().find(|p| !same(p)) {
            Some(Place::Folder(folder)) => Place::Sizes(folder.clone()),
            Some(other) => other.clone(),
            None => place.clone(),
        })
    }

    pub fn commit(&mut self, step: Move, place: Place) {
        let searching = matches!(self.now, Place::Search { .. });
        let old = std::mem::replace(&mut self.now, place);
        match step {
            Move::Back => {
                // Hasta la que se enseña, que puede no ser la última: ver `target`.
                while self.past.pop().is_some_and(|p| !p.folder().eq_ignore_ascii_case(self.now.folder())) {}
                self.future.push(old);
            }
            Move::Forward => {
                self.future.pop();
                self.past.push(old);
            }
            Move::New if old != self.now => {
                self.future.clear();
                if searching && self.past.last() == Some(&self.now) {
                    // Borrar la búsqueda devuelve a la carpeta de la que salió.
                    self.past.pop();
                } else if !(searching && matches!(self.now, Place::Search { .. })) {
                    // Cada letra de una búsqueda no es un paso del historial.
                    self.past.push(old);
                }
            }
            _ => {}
        }
    }
}

/// Quita comillas y resuelve variables como `%USERPROFILE%`.
pub fn typed_path(text: &str) -> String {
    let text = text.trim().trim_matches('"');
    if is_bin(text) || text.eq_ignore_ascii_case("::{645FF040-5081-101B-9F08-00AA002F954E}") || text.to_lowercase() == t!("Papelera", "Recycle Bin").to_lowercase() {
        return BIN.to_owned();
    }
    let source = wide(text);
    let len = unsafe { windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW(source.as_ptr(), null_mut(), 0) };
    let mut out = vec![0u16; len as usize + 1];
    unsafe { windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW(source.as_ptr(), out.as_mut_ptr(), len) };
    let out = String::from_utf16_lossy(&out).trim_end_matches('\0').replace('/', "\\");
    // "C:" a secas es la carpeta actual de ese disco, no su raíz.
    if out.len() == 2 && out.ends_with(':') { out + "\\" } else { out }
}

/// Nombre libre al estilo de Windows: "Nueva carpeta (2)".
pub fn free_name(folder: &str, base: &str) -> String {
    let taken = |name: &str| Path::new(folder).join(name).symlink_metadata().is_ok();
    std::iter::once(base.to_owned()).chain((2..).map(|i| format!("{base} ({i})"))).find(|n| !taken(n)).unwrap()
}

/// Preferencia del Explorador sobre archivos ocultos.
pub fn shows_hidden() -> bool {
    use windows_sys::{Win32::System::Registry::*, w};
    let (mut value, mut size) = (2u32, 4u32);
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced"),
            w!("Hidden"),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut value).cast(),
            &mut size,
        );
    }
    value == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_ahead_is_dropped_if_the_folder_changed() {
        let folder = std::env::temp_dir().join(format!("rastro-ahead-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("uno"), "").unwrap();
        let path = folder.to_string_lossy().into_owned();
        read_ahead(path.clone());
        assert_eq!(take_ahead(&path).unwrap().unwrap().len(), 1);
        assert!(take_ahead(&path).is_none(), "vale una sola vez");
        read_ahead(path.clone());
        while !AHEAD.lock().unwrap().as_ref().unwrap().2.is_finished() {
            thread::sleep(Duration::from_millis(1));
        }
        thread::sleep(Duration::from_millis(20));
        std::fs::write(folder.join("dos"), "").unwrap();
        assert!(take_ahead(&path).is_none(), "ha cambiado");
        read_ahead(path);
        assert!(take_ahead("otra").is_none());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    fn row(name: &str, dir: bool, size: u64) -> Row {
        Row { name: name.into(), dir, size: (!dir).then_some(size), ..Default::default() }
    }

    #[test]
    fn sorts_like_windows() {
        let mut rows = vec![row("foto10.jpg", false, 1), row("Zeta", true, 0), row("foto2.jpg", false, 9), row("alfa", true, 0)];
        let names = |rows: &[Row]| rows.iter().map(|r| r.name.clone()).collect::<Vec<_>>();
        sort(&mut rows, Key::Name, false);
        assert_eq!(names(&rows), ["alfa", "Zeta", "foto2.jpg", "foto10.jpg"]);
        sort(&mut rows, Key::Size, true);
        assert_eq!(names(&rows), ["foto2.jpg", "foto10.jpg", "Zeta", "alfa"]);
    }

    #[test]
    fn late_details_find_their_row() {
        let mut rows: Vec<Row> = (0..5).map(|i| Row { seq: i, ..row(&i.to_string(), false, 1) }).collect();
        let fresh = |seq: u32, size| vec![Row { seq, ..row(&seq.to_string(), false, size) }];
        assert!(!merge(&mut rows, fresh(3, 9), &[], Key::Name));
        assert_eq!(rows[3].size, Some(9));
        // Si no cambia lo que ordena, la lista no se vuelve a ordenar.
        assert!(!merge(&mut rows, fresh(3, 9), &[], Key::Size));
        assert!(merge(&mut rows, fresh(3, 8), &[], Key::Size));
        assert!(merge(&mut rows, fresh(77, 8), &[0, 4], Key::Name));
        assert_eq!(rows.iter().map(|r| r.seq).collect::<Vec<_>>(), [1, 2, 3]);
    }

    #[test]
    fn paths_split_and_climb() {
        let names = |p: &str| crumbs(p).into_iter().map(|c| c.0).collect::<Vec<_>>();
        assert_eq!(names(r"C:\Users\ana"), ["Este equipo", "C:", "Users", "ana"]);
        assert_eq!(names("C:\\"), ["Este equipo", "C:"]);
        assert_eq!(crumbs(r"C:\Users")[1].1, "C:\\");
        assert_eq!(names(r"\\nas\fotos\2024"), ["Este equipo", r"\\nas\fotos", "2024"]);
        assert_eq!(Place::of(r"C:\Users").up(), Some(Place::of("C:\\")));
        assert_eq!(Place::of("C:\\").up(), Some(Place::Computer));
        assert_eq!(Place::Computer.up(), None);
    }

    #[test]
    fn history_goes_back_and_forth() {
        let mut h = History::new();
        let (a, b) = (Place::of("C:\\a"), Place::of("C:\\b"));
        let find = |q: &str| Place::Search { folder: "C:\\a".into(), query: q.into() };
        h.commit(Move::New, a.clone());
        h.commit(Move::New, find("i"));
        h.commit(Move::New, find("in"));
        assert_eq!(h.peek(Move::Back), Some(&a));
        h.commit(Move::New, b.clone());
        assert_eq!(h.peek(Move::Back), Some(&find("in")));
        h.commit(Move::Back, find("in"));
        assert_eq!(h.peek(Move::Forward), Some(&b));
        // Borrar la búsqueda vuelve a la carpeta sin dejar un paso repetido.
        h.commit(Move::New, a);
        assert_eq!(h.peek(Move::Back), Some(&Place::Computer));
        assert_eq!(h.peek(Move::Forward), None);
    }

    #[test]
    fn going_back_keeps_showing_sizes() {
        let (a, b) = (Place::of("C:\\a"), Place::of("C:\\a\\b"));
        let sizes = |folder: &str| Place::Sizes(folder.into());
        let mut h = History::new();
        let back = |h: &mut History| {
            let to = h.target(Move::Back).unwrap();
            h.commit(Move::Back, to.clone());
            to
        };
        [a.clone(), b.clone(), sizes("C:\\a\\b"), sizes("C:\\a\\b\\c")].into_iter().for_each(|p| h.commit(Move::New, p));
        assert_eq!(back(&mut h), sizes("C:\\a\\b"));
        // Antes estaba la misma carpeta sin el modo: se salta.
        assert_eq!(back(&mut h), sizes("C:\\a"));
        assert_eq!(h.target(Move::Forward), Some(sizes("C:\\a\\b")));
        assert_eq!(back(&mut h), Place::Computer);
        assert_eq!(h.target(Move::Back), None);
        // Sin el modo, atrás es atrás.
        [a.clone(), b].into_iter().for_each(|p| h.commit(Move::New, p));
        assert_eq!(back(&mut h), a);
        // Si no hay nada antes, se vuelve a la carpeta.
        let mut h = History { past: vec![a.clone()], now: sizes("C:\\a"), future: vec![] };
        assert_eq!(back(&mut h), a);
        assert_eq!(h.target(Move::Back), None);
    }

    #[test]
    fn reads_folders_and_typed_paths() {
        let here = env!("CARGO_MANIFEST_DIR");
        let rows = read(here, true).unwrap();
        let toml = rows.iter().find(|r| r.name == "Cargo.toml").unwrap();
        assert!(toml.size.unwrap() > 0 && !toml.dir && Path::new(&toml.path()).is_file());
        assert!(rows.iter().any(|r| r.name == "src" && r.dir && r.size.is_none()));
        assert!(read(r"C:\no\existe", true).is_err());
        let mut disks = Vec::new();
        drives(|rows| disks = rows);
        assert!(disks.iter().any(|d| d.path() == "C:\\" && d.size > d.free));
        assert!(drive_label("C:\\").ends_with("(C:)"));
        assert_eq!(typed_path(" \"C:/Users\" "), r"C:\Users");
        assert_eq!(typed_path("c:"), "c:\\");
        assert_eq!(typed_path("%SystemDrive%\\x").to_lowercase(), "c:\\x");
        assert_eq!(free_name(here, "src"), "src (2)");
        assert_eq!(free_name(here, "nada"), "nada");
    }
}
