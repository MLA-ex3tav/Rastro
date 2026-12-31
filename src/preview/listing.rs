//! Vista de lo que hay en un ZIP o en una carpeta. Solo se pintan las filas visibles.
use super::*;
use crate::folder::{self, Key};
use std::{collections::{BTreeMap, HashMap, VecDeque}, io::BufReader, os::windows::fs::MetadataExt, time::{Duration, Instant}};

const LIMIT_ROWS: usize = 2000;
/// Lo que se dedica a mirar dentro de las subcarpetas.
const PATIENCE: Duration = Duration::from_millis(250);
const HEAD: f64 = 38.0;
const ROW: f64 = 32.0;

#[derive(Default)]
struct Entry {
    name: String,
    size: String,
    packed: String,
    date: String,
    folder: bool,
}

#[derive(Default)]
struct Group {
    date: String,
    files: Vec<Entry>,
}

pub(super) struct Listing {
    rows: Vec<Entry>,
    /// Es de un comprimido: hay tamaños comprimidos.
    zip: bool,
    pub(super) summary: String,
}

impl Listing {
    pub(super) fn read(path: &str) -> Option<Self> {
        let mut zip = zip::ZipArchive::new(BufReader::new(File::open(path).ok()?)).ok()?;
        Self::from_zip(&mut zip)
    }

    fn from_zip<R: Read + std::io::Seek>(zip: &mut zip::ZipArchive<R>) -> Option<Self> {
        let count = zip.len();
        let mut groups = BTreeMap::<String, Group>::new();
        let mut cut = count > LIMIT_ROWS;
        for i in 0..count.min(LIMIT_ROWS) {
            let Ok(file) = zip.by_index_raw(i) else {
                cut = true;
                continue;
            };
            let Ok(name) = file.name() else {
                cut = true;
                continue;
            };
            let path = name.replace('\\', "/").replace(char::is_control, "�");
            let date =
                file.last_modified().map(|d| format!("{:02}/{:02}/{} {:02}:{:02}", d.day(), d.month(), d.year(), d.hour(), d.minute())).unwrap_or_default();
            if file.is_dir() || path.ends_with('/') {
                groups.entry(path).or_default().date = date;
            } else {
                let (dir, name) = path.split_at(path.rfind('/').map_or(0, |i| i + 1));
                groups.entry(dir.into()).or_default().files.push(Entry {
                    name: name.into(),
                    size: style::short_size(file.size()),
                    packed: style::short_size(file.compressed_size()),
                    date,
                    folder: false,
                });
            }
        }
        let mut rows = Vec::new();
        for (name, mut group) in groups {
            if !name.is_empty() {
                rows.push(Entry { name, date: group.date, folder: true, ..Entry::default() });
            }
            group.files.sort_by_cached_key(|f| f.name.to_lowercase());
            rows.append(&mut group.files);
        }
        if rows.is_empty() && count > 0 {
            return None;
        }
        Some(Self { rows, zip: true, summary: summary(count, cut) })
    }

    /// Lo de dentro de una carpeta. Se abre por niveles mientras haya tiempo y sitio: lo suyo sale siempre, por muy llenas que estén las de dentro.
    pub(super) fn folder(path: &str, solid: bool, stop: &dyn Fn() -> bool) -> std::io::Result<Self> {
        let patience = if solid { PATIENCE } else { Duration::from_millis(80) };
        Self::folder_within(path, folder::shows_hidden(), patience, stop)
    }

    fn folder_within(path: &str, hidden: bool, patience: Duration, stop: &dyn Fn() -> bool) -> std::io::Result<Self> {
        let start = Instant::now();
        let mut top = folder::read(path, hidden)?;
        folder::sort(&mut top, Key::Name, false);
        let count = top.len();
        top.truncate(LIMIT_ROWS);
        let mut left = LIMIT_ROWS - top.len();
        let mut waiting: VecDeque<String> = top.iter().filter(|r| r.dir).map(Row::path).collect();
        let mut inside = HashMap::from([(path.to_owned(), top)]);
        while let Some(next) = waiting.pop_front() {
            if left == 0 || start.elapsed() > patience || stop() {
                break;
            }
            // Ni enlaces, que pueden dar vueltas, ni lo que habría que bajar de la nube.
            if !std::fs::symlink_metadata(&next).is_ok_and(|m| !m.is_symlink() && m.file_attributes() & 0x44_0000 == 0) {
                continue;
            }
            let Ok(mut rows) = folder::read(&next, hidden) else { continue };
            // Una que no cabe entera se queda sin abrir: a medias parecería que no hay más.
            if rows.len() > left {
                continue;
            }
            left -= rows.len();
            folder::sort(&mut rows, Key::Name, false);
            waiting.extend(rows.iter().filter(|r| r.dir).map(Row::path));
            inside.insert(next, rows);
        }
        let mut rows = Vec::new();
        place(&mut inside, path, "", &mut rows);
        Ok(Self { rows, zip: false, summary: if count == 0 { t!("Carpeta vacía", "Empty folder").into() } else { summary(count, count > LIMIT_ROWS) } })
    }

    pub(super) fn height(&self, scale: f64) -> f64 {
        ((HEAD + ROW * self.rows.len() as f64) * scale).ceil()
    }

    pub(super) fn paint(&self, view: &View, dc: HDC, area: &RECT, scale: f64, width: i32, at: (f64, f64)) {
        let t = view.theme.get();
        let px = |n: f64| (n * scale).round() as i32;
        let left = -at.0.round() as i32;
        let right = left + width;
        let head = px(HEAD);
        let body = style::font(view.window, px(14.), &["Segoe UI"]);
        let bold = style::font(view.window, px(14.), &["Segoe UI Semibold", "Segoe UI"]);
        let small = style::font(view.window, px(13.), &["Segoe UI"]);
        let icons = style::font(view.window, px(17.), &["Segoe Fluent Icons", "Segoe MDL2 Assets"]);
        let date = width >= px(560.);
        let packed = self.zip && width >= px(720.);
        let end = right - px(18.);
        let date_left = end - px(142.);
        let packed_end = if date { date_left - px(24.) } else { end };
        let size_end = if packed { packed_end - px(130.) } else { packed_end };
        let name_end = size_end - px(108.);
        let name_start = left + px(18.);
        let columns = |top, bottom, font, color, size: &str, compressed: &str, when: &str| {
            let cell = |left, right, text, align| draw(dc, font, color, text, RECT { left, top, right, bottom }, align | DT_END_ELLIPSIS);
            cell(size_end - px(96.), size_end, size, DT_RIGHT);
            if packed {
                cell(packed_end - px(118.), packed_end, compressed, DT_RIGHT);
            }
            if date {
                cell(date_left, end, when, DT_LEFT);
            }
        };
        let first = (at.1 / (ROW * scale)) as usize;
        let current = self.rows[..first.min(self.rows.len())].iter().rev().find(|r| r.folder);
        let mut indent = current.is_some();
        for (i, row) in self.rows.iter().enumerate().skip(first) {
            let top = px(HEAD + ROW * i as f64) - at.1.round() as i32;
            if top >= area.bottom {
                break;
            }
            let bottom = px(HEAD + ROW * (i + 1) as f64) - at.1.round() as i32;
            if row.folder {
                fill(dc, &RECT { left, top, right, bottom }, t.row_hot);
                indent = true;
            } else if i % 2 == 1 {
                fill(dc, &RECT { left, top, right, bottom }, t.bar);
            }
            let x = name_start + if indent && !row.folder { px(18.) } else { 0 };
            let (glyph, color) = if row.folder {
                ("\u{E8B7}", if t.dark { style::rgb(0xFFD16B) } else { style::rgb(0xAD6500) })
            } else {
                let ext = row.name.rsplit_once('.').map_or("", |p| p.1);
                match ext.to_ascii_lowercase().as_str() {
                    "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" => ("\u{EB9F}", t.accent),
                    "jar" | "zip" | "7z" | "rar" | "apk" => ("\u{E7B8}", t.accent),
                    "js" | "rs" | "py" | "html" | "json" | "xml" => ("\u{E943}", t.accent),
                    _ => ("\u{E8A5}", t.quiet),
                }
            };
            draw(dc, icons, color, glyph, RECT { left: x, top, right: x + px(21.), bottom }, DT_CENTER);
            draw(dc, if row.folder { bold } else { body }, t.text, &row.name, RECT { left: x + px(30.), top, right: name_end, bottom }, DT_END_ELLIPSIS);
            columns(top, bottom, small, t.quiet, &row.size, &row.packed, &row.date);
        }
        if self.rows.is_empty() {
            draw(dc, body, t.quiet, &self.summary, RECT { top: head, ..*area }, DT_CENTER);
        }
        fill(dc, &RECT { left, top: 0, right, bottom: head }, t.bar);
        fill(dc, &RECT { left, top: head - 1, right, bottom: head }, t.line);
        draw(dc, bold, t.text, t!("Nombre", "Name"), RECT { left: name_start, top: 0, right: name_end, bottom: head }, DT_END_ELLIPSIS);
        if let Some(folder) = current.filter(|_| self.rows.get(first).is_some_and(|r| !r.folder)) {
            let start = name_start + style::text_width(dc, bold, t!("Nombre", "Name")) + px(16.);
            if name_end > start + px(40.) {
                draw(dc, small, t.accent, &folder.name, RECT { left: start, top: 0, right: name_end, bottom: head }, DT_END_ELLIPSIS);
            }
        }
        columns(0, head, bold, t.text, t!("Tamaño", "Size"), t!("Comprimido", "Compressed"), t!("Fecha", "Date"));
        for font in [body, bold, small, icons] {
            unsafe { DeleteObject(font) };
        }
    }
}

fn summary(count: usize, cut: bool) -> String {
    let summary = if count == 1 { t!("1 elemento", "1 item").to_owned() } else { tf!("{n} elementos", "{n} items", n = style::thousands(count)) };
    if cut { tf!("{summary} (solo el principio)", "{summary} (only the beginning)", summary = summary) } else { summary }
}

/// Primero los archivos de una carpeta y luego cada una de las suyas, como en un ZIP.
fn place(inside: &mut HashMap<String, Vec<Row>>, path: &str, before: &str, out: &mut Vec<Entry>) {
    let (dirs, files): (Vec<Row>, Vec<Row>) = inside.remove(path).unwrap_or_default().into_iter().partition(|r| r.dir);
    let date = |row: &Row| row.modified.map(style::date).unwrap_or_default();
    out.extend(files.iter().map(|f| Entry { name: f.name.clone(), size: f.size.map(style::short_size).unwrap_or_default(), date: date(f), ..Entry::default() }));
    for dir in dirs {
        let (path, name) = (dir.path(), format!("{before}{}/", dir.name));
        // Con «…», las que no se han abierto: no están vacías.
        let size = if inside.contains_key(&path) { "" } else { "…" };
        out.push(Entry { name: name.clone(), size: size.into(), date: date(&dir), folder: true, ..Entry::default() });
        place(inside, &path, &name, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

    fn listing(names: &[&str]) -> Listing {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for name in names {
            if name.ends_with('/') {
                writer.add_directory(*name, SimpleFileOptions::default()).unwrap();
            } else {
                writer.start_file(*name, SimpleFileOptions::default()).unwrap();
            }
        }
        let mut zip = ZipArchive::new(writer.finish().unwrap()).unwrap();
        Listing::from_zip(&mut zip).unwrap()
    }

    #[test]
    fn groups_explicit_and_implicit_paths_without_losing_empty_folders() {
        let list = listing(&["mods/z.jar", "docs/readme.txt", "mods/", "mods/A.jar", "empty/", "root.txt"]);
        assert_eq!(list.rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["root.txt", "docs/", "readme.txt", "empty/", "mods/", "A.jar", "z.jar"]);
        assert_eq!(list.rows.iter().filter(|r| r.folder).count(), 3);
        assert!(!list.rows.last().unwrap().packed.is_empty());
    }

    #[test]
    fn folder_shows_its_own_things_first_and_marks_the_unopened() {
        let base = std::env::temp_dir().join(format!("rastro-lista-{}", std::process::id()));
        for name in ["viaje10/fotos", "viaje2", "vacía"] {
            std::fs::create_dir_all(base.join(name)).unwrap();
        }
        for name in ["z.txt", "viaje2/a.txt", "viaje10/fotos/b.jpg"] {
            std::fs::write(base.join(name), "x").unwrap();
        }
        let path = base.to_string_lossy().into_owned();
        let names = |list: &Listing| list.rows.iter().map(|r| format!("{}{}", r.name, if r.folder { r.size.as_str() } else { "" })).collect::<Vec<_>>();
        let whole = Listing::folder_within(&path, false, Duration::from_secs(60), &|| false).unwrap();
        let hasty = Listing::folder_within(&path, false, Duration::ZERO, &|| false).unwrap();
        let empty = Listing::folder_within(&base.join("vacía").to_string_lossy(), false, Duration::ZERO, &|| false).unwrap();
        std::fs::remove_dir_all(&base).unwrap();
        assert_eq!(names(&whole), ["z.txt", "vacía/", "viaje2/", "a.txt", "viaje10/", "viaje10/fotos/", "b.jpg"]);
        assert_eq!(names(&hasty), ["z.txt", "vacía/…", "viaje2/…", "viaje10/…"]);
        assert_eq!(whole.summary, summary(4, false));
        assert!(empty.rows.is_empty());
        assert!(Listing::folder_within(&path, false, Duration::ZERO, &|| false).is_err());
    }

    #[test]
    fn empty_zip_has_only_a_header() {
        let list = listing(&[]);
        assert!(list.rows.is_empty());
        assert_eq!(list.height(1.5), HEAD * 1.5);
    }
}
