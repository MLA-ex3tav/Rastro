//! Lo que muestra la lista: carpetas, discos y resultados, con su orden y su historial.

use std::{
    cmp::Ordering,
    io,
    os::windows::fs::MetadataExt,
    path::Path,
    ptr::null_mut,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use rayon::prelude::*;
use windows_sys::Win32::{
    Storage::FileSystem::{
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives,
        GetVolumeInformationW,
    },
    UI::Shell::StrCmpLogicalW,
};

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[derive(Clone, PartialEq, Debug)]
pub enum Place {
    Computer,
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
            Place::Folder(path) => path,
            Place::Search { folder, .. } => folder,
            Place::Sizes(folder) | Place::Twins(folder) => folder,
        }
    }

    pub fn of(folder: &str) -> Place {
        if folder.is_empty() { Place::Computer } else { Place::Folder(folder.to_owned()) }
    }

    pub fn title(&self) -> String {
        match self {
            Place::Computer => "Este equipo".into(),
            Place::Folder(path) => crumbs(path).pop().unwrap().0,
            Place::Search { query, .. } => format!("{query}: resultados"),
            Place::Sizes(folder) => format!("Espacio en {}", crumbs(folder).pop().unwrap().0),
            Place::Twins(folder) => format!("Duplicados en {}", crumbs(folder).pop().unwrap().0),
        }
    }

    pub fn up(&self) -> Option<Place> {
        let folder = self.folder();
        if folder.is_empty() {
            return None;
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
    if !folder.is_empty() {
        for step in Path::new(folder).ancestors() {
            let name = step.file_name().map_or_else(|| step.to_string_lossy().trim_end_matches('\\').to_owned(), |n| n.to_string_lossy().into_owned());
            out.push((name, step.to_string_lossy().into_owned()));
        }
    }
    out.push(("Este equipo".into(), String::new()));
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

pub fn read(folder: &str, show_hidden: bool) -> io::Result<Vec<Row>> {
    let base = if folder.ends_with('\\') { folder.to_owned() } else { format!("{folder}\\") };
    let mut rows = Vec::new();
    for item in std::fs::read_dir(&base)? {
        // Los datos vienen con el propio listado: no hay una consulta por archivo.
        let Ok(item) = item else { continue };
        let Ok(meta) = item.metadata() else { continue };
        let attributes = meta.file_attributes();
        let system = attributes & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) == FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM;
        if system || (!show_hidden && attributes & FILE_ATTRIBUTE_HIDDEN != 0) {
            continue;
        }
        let mut row = Row { name: item.file_name().to_string_lossy().into_owned(), folder: base.clone(), seq: rows.len() as u32, ..Default::default() };
        row.fill(&meta);
        rows.push(row);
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
        ("", 2) => "Disco extraíble",
        ("", 4) => "Unidad de red",
        ("", 5) => "Unidad de CD",
        ("", _) => "Disco local",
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
        rows.push(Row { label: format!("Disco ({})", &name[..2]), name: name.clone(), dir: true, seq: seq as u32, ..Default::default() });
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

/// El orden de Windows: "foto2" va antes que "foto10".
fn natural(a: &[u16], b: &[u16]) -> Ordering {
    unsafe { StrCmpLogicalW(a.as_ptr(), b.as_ptr()) }.cmp(&0)
}

/// Carpetas primero, como el Explorador; al invertir, después.
pub fn sort(rows: &mut Vec<Row>, key: Key, descending: bool) {
    let mut keyed: Vec<_> = std::mem::take(rows)
        .into_par_iter()
        .map(|row| {
            let name = wide(&row.name);
            let extra = match key {
                Key::Folder => wide(&row.folder),
                Key::Kind => wide(&row.extension()),
                _ => vec![0],
            };
            (name, extra, row)
        })
        .collect();
    keyed.par_sort_unstable_by(|(name_a, extra_a, a), (name_b, extra_b, b)| {
        if key == Key::Relevance {
            return a.seq.cmp(&b.seq);
        }
        let by_key = match key {
            Key::Folder | Key::Kind => natural(extra_a, extra_b),
            Key::Modified => a.modified.cmp(&b.modified),
            Key::Size | Key::Weight | Key::Share => a.size.cmp(&b.size),
            Key::Free => a.free.cmp(&b.free),
            Key::Group => a.free.cmp(&b.free).then(a.seq.cmp(&b.seq)),
            _ => Ordering::Equal,
        };
        let dirs = if matches!(key, Key::Weight | Key::Share) { Ordering::Equal } else { b.dir.cmp(&a.dir) };
        let order = dirs.then(by_key).then_with(|| natural(name_a, name_b)).then(a.seq.cmp(&b.seq));
        if descending { order.reverse() } else { order }
    });
    rows.extend(keyed.into_iter().map(|k| k.2));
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

    pub fn commit(&mut self, step: Move, place: Place) {
        let searching = matches!(self.now, Place::Search { .. });
        let old = std::mem::replace(&mut self.now, place);
        match step {
            Move::Back => {
                self.past.pop();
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
