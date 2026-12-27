//! Lector de bases de datos SQLite 3 en Rust puro, solo lectura y sin dependencias.
//!
//! No carga ninguna DLL al arrancar, no crea archivos `-wal`/`-shm` ni bloquea bases abiertas por otros programas.
//! Lee página a página bajo demanda, así que una base de varios gigabytes se abre en milisegundos.

use std::{
    collections::{HashMap, HashSet},
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::windows::fs::OpenOptionsExt,
    sync::Arc,
};

use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};

use crate::{
    document::{Document, Measure},
    grid::{Cell, Grid, Look, Sheet},
    style::rgb,
};

const MAGIC: &[u8; 16] = b"SQLite format 3\0";
const MAX_TABLES: usize = 40;
const MAX_ROWS: usize = 10_000;
const MAX_COLUMNS: usize = 256;
const MAX_PAGES: usize = 20_000;
const MAX_DEPTH: usize = 32;
const MAX_CACHE: usize = 256;
const MAX_CELL_CHARS: usize = 500;
const MAX_OVERFLOW_READ: usize = 64 * 1024;
const MAX_WAL_BYTES: u64 = 64 * 1024 * 1024;

/// Extensiones habituales de bases de datos SQLite.
pub fn is_extension(extension: &str) -> bool {
    matches!(extension, "db" | "sqlite" | "sqlite3" | "db3" | "s3db" | "sl3" | "sq3" | "sq" | "gpkg" | "mbtiles" | "vscdb")
}

/// Comprueba por la cabecera si un archivo cualquiera es una base de datos SQLite 3.
pub fn is_sqlite(path: &str) -> bool {
    let Ok(mut file) = open_shared(path) else { return false };
    let mut head = [0u8; 16];
    file.read_exact(&mut head).is_ok() && &head == MAGIC
}

fn open_shared(path: &str) -> std::io::Result<File> {
    OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).open(path)
}

/// Abre una base de datos SQLite 3 y devuelve sus tablas como hojas de `Grid`, más una pestaña de esquema.
pub fn open(path: &str) -> Option<Document> {
    let mut db = Database::open(path)?;
    let schema = db.read_schema();
    let mut tables = Vec::new();
    let mut internal = Vec::new();
    for entry in &schema {
        if entry.kind.eq_ignore_ascii_case("table") && entry.root > 0 {
            if entry.name.starts_with("sqlite_") {
                internal.push(entry);
            } else {
                tables.push(entry);
            }
        }
    }
    if tables.is_empty() {
        tables = internal;
    }
    let total_tables = tables.len();
    let looks = table_looks();
    let m = Measure::new();
    let mut grids = Vec::new();
    for entry in tables.into_iter().take(MAX_TABLES) {
        let info = parse_columns(&entry.sql);
        let (rows, cut) = db.read_table(entry.root, &info, MAX_ROWS);
        let grid = build_grid(&m, &looks, &entry.name, &info.names, rows, cut);
        grids.push(grid);
    }
    if !schema.is_empty() {
        let headers = vec![
            t!("Tipo", "Type").to_owned(),
            t!("Nombre", "Name").to_owned(),
            t!("Tabla", "Table").to_owned(),
            "SQL".to_owned(),
        ];
        let rows: Vec<Vec<Value>> = schema
            .into_iter()
            .take(MAX_ROWS)
            .map(|e| {
                vec![
                    Value::Text(e.kind),
                    Value::Text(e.name),
                    Value::Text(e.table),
                    if e.sql.is_empty() { Value::Null } else { Value::Text(collapse_ws(&e.sql)) },
                ]
            })
            .collect();
        grids.push(build_grid(&m, &looks, t!("Esquema", "Schema"), &headers, rows, false));
    }
    if grids.is_empty() {
        return None;
    }
    let count = match total_tables {
        0 => t!("Base de datos vacía", "Empty database").to_owned(),
        1 => t!("1 tabla · SQLite 3", "1 table · SQLite 3").to_owned(),
        n => tf!("{n} tablas · SQLite 3", "{n} tables · SQLite 3", n = n),
    };
    let summary = if grids.iter().any(|g| g.cut) || total_tables > MAX_TABLES {
        tf!("{summary} (solo el principio)", "{summary} (only the beginning)", summary = count)
    } else {
        count
    };
    Some(Document { grids, summary, ..Document::default() })
}

fn table_looks() -> Arc<Vec<Look>> {
    let mut heading = Look { fill: Some(rgb(0xE9F2EC)), sides: [None, None, None, Some((rgb(0x9FC5AE), 1))], ..Look::plain() };
    heading.style.face.bold = true;
    let mut muted = Look::plain();
    muted.style.color = rgb(0x888888);
    muted.style.face.italic = true;
    Arc::new(vec![Look::plain(), heading, muted])
}

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Null,
    Int(i64),
    Real(f64),
    Text(String),
    Blob(usize, Vec<u8>),
}

impl Value {
    fn display(&self) -> (String, Option<f64>, usize) {
        match self {
            Value::Null => ("NULL".into(), None, 2),
            Value::Int(n) => (n.to_string(), Some(*n as f64), 0),
            Value::Real(f) => {
                let s = if f.is_finite() { format_real(*f) } else { f.to_string() };
                (s, f.is_finite().then_some(*f), 0)
            }
            Value::Text(s) => (truncate_cell(s), None, 0),
            Value::Blob(len, preview) => {
                if *len <= 16 && !preview.is_empty() {
                    let mut hex = String::with_capacity(2 + preview.len() * 2);
                    hex.push_str("0x");
                    for b in preview {
                        use std::fmt::Write;
                        let _ = write!(hex, "{b:02X}");
                    }
                    (hex, None, 2)
                } else {
                    (format!("[BLOB · {}]", format_bytes(*len)), None, 2)
                }
            }
        }
    }

    fn as_text(&self) -> String {
        match self {
            Value::Text(s) => s.clone(),
            Value::Int(n) => n.to_string(),
            Value::Real(f) => f.to_string(),
            _ => String::new(),
        }
    }

    fn as_u32(&self) -> Option<u32> {
        match self {
            Value::Int(n) if *n >= 0 => u32::try_from(*n).ok(),
            _ => None,
        }
    }
}

fn format_real(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let s = format!("{v}");
    s
}

fn format_bytes(len: usize) -> String {
    if len < 1024 {
        format!("{len} B")
    } else if len < 1024 * 1024 {
        format!("{:.1} KB", len as f64 / 1024.0)
    } else {
        format!("{:.1} MB", len as f64 / (1024.0 * 1024.0))
    }
}

fn truncate_cell(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(MAX_CELL_CHARS));
    for (i, c) in s.chars().enumerate() {
        if i >= MAX_CELL_CHARS {
            out.push('…');
            break;
        }
        out.push(if matches!(c, '\r' | '\n' | '\t') { ' ' } else { c });
    }
    out
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(MAX_CELL_CHARS));
    let mut space = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !space && !out.is_empty() {
                out.push(' ');
                space = true;
            }
        } else {
            out.push(c);
            space = false;
        }
        if out.len() >= MAX_CELL_CHARS {
            out.push('…');
            break;
        }
    }
    out
}

fn build_grid(m: &Measure, looks: &Arc<Vec<Look>>, title: &str, headers: &[String], rows: Vec<Vec<Value>>, cut: bool) -> Grid {
    let cols = rows.iter().map(Vec::len).fold(headers.len(), usize::max).min(MAX_COLUMNS);
    let header_row: Vec<String> = (0..cols)
        .map(|i| headers.get(i).filter(|s| !s.is_empty()).cloned().unwrap_or_else(|| format!("col{}", i + 1)))
        .collect();
    let mut all_rows: Vec<Vec<Cell>> = Vec::with_capacity(rows.len() + 1);
    let mut widths: HashMap<usize, f32> = HashMap::new();
    let head_cells: Vec<Cell> = header_row
        .iter()
        .enumerate()
        .map(|(c, name)| {
            let w = (m.width(&looks[1].style, name) + 18.0).clamp(55.0, 360.0);
            widths.insert(c, w);
            Cell { column: c, text: name.clone(), number: None, look: 1 }
        })
        .collect();
    all_rows.push(head_cells);
    for (r, row) in rows.into_iter().enumerate() {
        let mut cells = Vec::with_capacity(row.len().min(cols));
        for (c, value) in row.into_iter().take(cols).enumerate() {
            let (text, number, look) = value.display();
            if r < 200 {
                let sample: String = text.chars().take(80).collect();
                let w = (m.width(&looks[look].style, &sample) + 14.0).clamp(55.0, 360.0);
                widths.entry(c).and_modify(|cur| *cur = cur.max(w)).or_insert(w);
            }
            cells.push(Cell { column: c, text, number, look });
        }
        all_rows.push(cells);
    }
    let sheet = Sheet {
        title: title.to_owned(),
        rows: all_rows,
        widths,
        frozen: (usize::from(cols > 0), 0),
        cut,
        ..Sheet::default()
    };
    Grid::new(m, sheet, looks.clone(), (MAX_ROWS + 1, MAX_COLUMNS))
}

struct SchemaEntry {
    kind: String,
    name: String,
    table: String,
    root: u32,
    sql: String,
}

#[derive(Default)]
struct TableInfo {
    names: Vec<String>,
    /// Índice de la columna `INTEGER PRIMARY KEY`, cuyo valor real es el `rowid` de la celda.
    rowid_col: Option<usize>,
}

struct Database {
    file: File,
    wal: Option<Wal>,
    page_size: usize,
    usable: usize,
    encoding: u32,
    pages: u32,
    cache: HashMap<u32, Vec<u8>>,
}

struct Wal {
    file: File,
    /// Página -> desplazamiento en el archivo `-wal`.
    frames: HashMap<u32, u64>,
}

impl Wal {
    fn open(db_path: &str, page_size: usize) -> Option<Wal> {
        let mut file = open_shared(&format!("{db_path}-wal")).ok()?;
        let len = file.metadata().ok()?.len();
        if len < 32 || len > MAX_WAL_BYTES {
            return None;
        }
        let mut hdr = [0u8; 32];
        file.read_exact(&mut hdr).ok()?;
        let magic = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let big = match magic {
            0x377F_0682 => false,
            0x377F_0683 => true,
            _ => return None,
        };
        let wal_page = u32::from_be_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]) as usize;
        if wal_page != page_size {
            return None;
        }
        let (s0, s1) = wal_checksum(&hdr[..24], (0, 0), big);
        if (s0, s1) != (u32::from_be_bytes([hdr[24], hdr[25], hdr[26], hdr[27]]), u32::from_be_bytes([hdr[28], hdr[29], hdr[30], hdr[31]])) {
            return None;
        }
        let salt = &hdr[16..24];
        let mut committed = HashMap::new();
        let mut pending = Vec::new();
        let mut sum = (s0, s1);
        let mut offset = 32u64;
        let mut frame_hdr = [0u8; 24];
        let mut page_buf = vec![0u8; page_size];
        let frame_len = 24 + page_size as u64;
        while offset + frame_len <= len {
            if file.read_exact(&mut frame_hdr).is_err() || file.read_exact(&mut page_buf).is_err() {
                break;
            }
            if &frame_hdr[8..16] != salt {
                break;
            }
            let next = wal_checksum(&page_buf, wal_checksum(&frame_hdr[..8], sum, big), big);
            let expected = (
                u32::from_be_bytes([frame_hdr[16], frame_hdr[17], frame_hdr[18], frame_hdr[19]]),
                u32::from_be_bytes([frame_hdr[20], frame_hdr[21], frame_hdr[22], frame_hdr[23]]),
            );
            if next != expected {
                break;
            }
            sum = next;
            let page_no = u32::from_be_bytes([frame_hdr[0], frame_hdr[1], frame_hdr[2], frame_hdr[3]]);
            let db_size = u32::from_be_bytes([frame_hdr[4], frame_hdr[5], frame_hdr[6], frame_hdr[7]]);
            pending.push((page_no, offset + 24));
            if db_size > 0 {
                for (p, pos) in pending.drain(..) {
                    committed.insert(p, pos);
                }
            }
            offset += frame_len;
        }
        if committed.is_empty() {
            return None;
        }
        Some(Wal { file, frames: committed })
    }
}

fn wal_checksum(bytes: &[u8], (mut s0, mut s1): (u32, u32), big: bool) -> (u32, u32) {
    for chunk in bytes.chunks_exact(8) {
        let (x0, x1) = if big {
            (u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]), u32::from_be_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]))
        } else {
            (u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]), u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]))
        };
        s0 = s0.wrapping_add(x0).wrapping_add(s1);
        s1 = s1.wrapping_add(x1).wrapping_add(s0);
    }
    (s0, s1)
}

impl Database {
    fn open(path: &str) -> Option<Database> {
        let mut file = open_shared(path).ok()?;
        let len = file.metadata().ok()?.len();
        if len < 100 {
            return None;
        }
        let mut head = [0u8; 100];
        file.read_exact(&mut head).ok()?;
        if &head[..16] != MAGIC {
            return None;
        }
        let raw_size = u16::from_be_bytes([head[16], head[17]]) as usize;
        let page_size = if raw_size == 1 { 65536 } else { raw_size };
        if !(512..=65536).contains(&page_size) || !page_size.is_power_of_two() {
            return None;
        }
        let reserved = head[20] as usize;
        let usable = page_size.checked_sub(reserved)?;
        if usable < 480 {
            return None;
        }
        let header_pages = u32::from_be_bytes([head[28], head[29], head[30], head[31]]);
        let file_pages = (len / page_size as u64).min(u32::MAX as u64) as u32;
        let pages = if header_pages > 0 { header_pages.max(file_pages) } else { file_pages.max(1) };
        let encoding = u32::from_be_bytes([head[56], head[57], head[58], head[59]]);
        let wal = Wal::open(path, page_size);
        Some(Database { file, wal, page_size, usable, encoding, pages, cache: HashMap::new() })
    }

    fn page(&mut self, number: u32) -> Option<Vec<u8>> {
        if number == 0 {
            return None;
        }
        if let Some(cached) = self.cache.get(&number) {
            return Some(cached.clone());
        }
        let mut buf = vec![0u8; self.page_size];
        if let Some(wal) = &mut self.wal
            && let Some(&offset) = wal.frames.get(&number)
            && wal.file.seek(SeekFrom::Start(offset)).is_ok()
            && wal.file.read_exact(&mut buf).is_ok()
        {
            self.remember(number, buf.clone());
            return Some(buf);
        }
        if number > self.pages {
            return None;
        }
        let offset = (number as u64 - 1).checked_mul(self.page_size as u64)?;
        self.file.seek(SeekFrom::Start(offset)).ok()?;
        let read = self.file.read(&mut buf).ok()?;
        if read == 0 {
            return None;
        }
        self.remember(number, buf.clone());
        Some(buf)
    }

    fn remember(&mut self, number: u32, buf: Vec<u8>) {
        if self.cache.len() >= MAX_CACHE {
            self.cache.clear();
        }
        self.cache.insert(number, buf);
    }

    fn read_schema(&mut self) -> Vec<SchemaEntry> {
        let (rows, _) = self.read_table(1, &TableInfo::default(), 5_000);
        let mut out = Vec::new();
        for row in rows {
            if row.len() < 5 {
                continue;
            }
            out.push(SchemaEntry {
                kind: row[0].as_text(),
                name: row[1].as_text(),
                table: row[2].as_text(),
                root: row[3].as_u32().unwrap_or(0),
                sql: row[4].as_text(),
            });
        }
        out
    }

    fn read_table(&mut self, root: u32, info: &TableInfo, limit: usize) -> (Vec<Vec<Value>>, bool) {
        let mut out = Vec::new();
        let mut visited = HashSet::new();
        let mut cut = false;
        self.walk_btree(root, 0, info, limit, &mut visited, &mut out, &mut cut);
        (out, cut)
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_btree(
        &mut self,
        page_no: u32,
        depth: usize,
        info: &TableInfo,
        limit: usize,
        visited: &mut HashSet<u32>,
        out: &mut Vec<Vec<Value>>,
        cut: &mut bool,
    ) {
        if depth > MAX_DEPTH || visited.len() >= MAX_PAGES || !visited.insert(page_no) {
            return;
        }
        let Some(page) = self.page(page_no) else { return };
        let base = if page_no == 1 { 100 } else { 0 };
        if page.len() < base + 8 {
            return;
        }
        let kind = page[base];
        let count = u16::from_be_bytes([page[base + 3], page[base + 4]]) as usize;
        let (hdr_len, right_child) = match kind {
            0x0D | 0x0A => (8, None),
            0x05 | 0x02 => {
                if page.len() < base + 12 {
                    return;
                }
                (12, Some(u32::from_be_bytes([page[base + 8], page[base + 9], page[base + 10], page[base + 11]])))
            }
            _ => return,
        };
        let ptrs_start = base + hdr_len;
        if ptrs_start + count * 2 > page.len() {
            return;
        }
        match kind {
            0x05 => {
                // Interior de tabla: hijos de izquierda a derecha, y al final el derecho.
                for i in 0..count {
                    if *cut {
                        return;
                    }
                    let cell = u16::from_be_bytes([page[ptrs_start + i * 2], page[ptrs_start + i * 2 + 1]]) as usize;
                    if cell + 4 > page.len() {
                        continue;
                    }
                    let child = u32::from_be_bytes([page[cell], page[cell + 1], page[cell + 2], page[cell + 3]]);
                    self.walk_btree(child, depth + 1, info, limit, visited, out, cut);
                }
                if !*cut
                    && let Some(right) = right_child
                {
                    self.walk_btree(right, depth + 1, info, limit, visited, out, cut);
                }
            }
            0x0D => {
                // Hoja de tabla.
                for i in 0..count {
                    if out.len() >= limit {
                        *cut = true;
                        return;
                    }
                    let cell = u16::from_be_bytes([page[ptrs_start + i * 2], page[ptrs_start + i * 2 + 1]]) as usize;
                    if let Some(mut values) = self.read_table_leaf_cell(&page, cell, info.rowid_col) {
                        if values.len() > MAX_COLUMNS {
                            values.truncate(MAX_COLUMNS);
                        }
                        out.push(values);
                    }
                }
            }
            0x02 => {
                // Interior de índice (`WITHOUT ROWID`).
                for i in 0..count {
                    if *cut {
                        return;
                    }
                    let cell = u16::from_be_bytes([page[ptrs_start + i * 2], page[ptrs_start + i * 2 + 1]]) as usize;
                    if cell + 4 > page.len() {
                        continue;
                    }
                    let child = u32::from_be_bytes([page[cell], page[cell + 1], page[cell + 2], page[cell + 3]]);
                    self.walk_btree(child, depth + 1, info, limit, visited, out, cut);
                    if out.len() >= limit {
                        *cut = true;
                        return;
                    }
                    if let Some(mut values) = self.read_index_cell(&page, cell + 4) {
                        if values.len() > MAX_COLUMNS {
                            values.truncate(MAX_COLUMNS);
                        }
                        out.push(values);
                    }
                }
                if !*cut
                    && let Some(right) = right_child
                {
                    self.walk_btree(right, depth + 1, info, limit, visited, out, cut);
                }
            }
            0x0A => {
                // Hoja de índice (`WITHOUT ROWID`).
                for i in 0..count {
                    if out.len() >= limit {
                        *cut = true;
                        return;
                    }
                    let cell = u16::from_be_bytes([page[ptrs_start + i * 2], page[ptrs_start + i * 2 + 1]]) as usize;
                    if let Some(mut values) = self.read_index_cell(&page, cell) {
                        if values.len() > MAX_COLUMNS {
                            values.truncate(MAX_COLUMNS);
                        }
                        out.push(values);
                    }
                }
            }
            _ => {}
        }
    }

    fn read_table_leaf_cell(&mut self, page: &[u8], offset: usize, rowid_col: Option<usize>) -> Option<Vec<Value>> {
        let (payload_len, n1) = read_varint(page.get(offset..)?)?;
        let (rowid_raw, n2) = read_varint(page.get(offset + n1..)?)?;
        let payload_start = offset + n1 + n2;
        let payload = self.assemble_payload(page, payload_start, payload_len as usize, true)?;
        let mut values = decode_record(&payload, self.encoding)?;
        if let Some(idx) = rowid_col
            && matches!(values.get(idx), Some(Value::Null))
        {
            values[idx] = Value::Int(rowid_raw as i64);
        }
        Some(values)
    }

    fn read_index_cell(&mut self, page: &[u8], offset: usize) -> Option<Vec<Value>> {
        let (payload_len, n1) = read_varint(page.get(offset..)?)?;
        let payload = self.assemble_payload(page, offset + n1, payload_len as usize, false)?;
        decode_record(&payload, self.encoding)
    }

    fn assemble_payload(&mut self, page: &[u8], start: usize, total: usize, is_table: bool) -> Option<Vec<u8>> {
        let u = self.usable;
        let x = if is_table { u.saturating_sub(35) } else { ((u.saturating_sub(12)) * 64 / 255).saturating_sub(23) };
        let m = ((u.saturating_sub(12)) * 32 / 255).saturating_sub(23);
        let local = if total <= x {
            total
        } else {
            let k = m + ((total - m) % u.saturating_sub(4).max(1));
            if k <= x { k } else { m }
        };
        let slice = page.get(start..start + local)?;
        if local >= total {
            return Some(slice.to_vec());
        }
        let want = total.min(MAX_OVERFLOW_READ);
        let mut out = Vec::with_capacity(want);
        out.extend_from_slice(slice);
        let ovf_bytes = page.get(start + local..start + local + 4)?;
        let mut next = u32::from_be_bytes([ovf_bytes[0], ovf_bytes[1], ovf_bytes[2], ovf_bytes[3]]);
        let chunk_max = u.saturating_sub(4);
        let mut hops = 0;
        while out.len() < want && next != 0 && hops < 64 {
            let Some(ovf) = self.page(next) else { break };
            if ovf.len() < 4 {
                break;
            }
            next = u32::from_be_bytes([ovf[0], ovf[1], ovf[2], ovf[3]]);
            let take = (want - out.len()).min(chunk_max).min(ovf.len() - 4);
            out.extend_from_slice(&ovf[4..4 + take]);
            hops += 1;
        }
        Some(out)
    }
}

fn read_varint(bytes: &[u8]) -> Option<(u64, usize)> {
    let mut val = 0u64;
    for (i, &b) in bytes.iter().take(9).enumerate() {
        if i == 8 {
            val = (val << 8) | b as u64;
            return Some((val, 9));
        }
        val = (val << 7) | (b & 0x7F) as u64;
        if b & 0x80 == 0 {
            return Some((val, i + 1));
        }
    }
    None
}

fn decode_record(payload: &[u8], encoding: u32) -> Option<Vec<Value>> {
    let (hdr_len, mut pos) = read_varint(payload)?;
    let hdr_len = hdr_len as usize;
    if hdr_len > payload.len() || hdr_len < pos {
        return None;
    }
    let mut types = Vec::new();
    while pos < hdr_len {
        let (st, n) = read_varint(payload.get(pos..hdr_len)?)?;
        types.push(st);
        pos += n;
        if types.len() > MAX_COLUMNS {
            break;
        }
    }
    let mut at = hdr_len;
    let mut values = Vec::with_capacity(types.len());
    for st in types {
        let val = match st {
            0 => Value::Null,
            1 => {
                let b = *payload.get(at)? as i8;
                at += 1;
                Value::Int(b as i64)
            }
            2 => {
                let s = payload.get(at..at + 2)?;
                at += 2;
                Value::Int(i16::from_be_bytes([s[0], s[1]]) as i64)
            }
            3 => {
                let s = payload.get(at..at + 3)?;
                at += 3;
                let sign = if s[0] & 0x80 != 0 { 0xFF } else { 0 };
                Value::Int(i32::from_be_bytes([sign, s[0], s[1], s[2]]) as i64)
            }
            4 => {
                let s = payload.get(at..at + 4)?;
                at += 4;
                Value::Int(i32::from_be_bytes([s[0], s[1], s[2], s[3]]) as i64)
            }
            5 => {
                let s = payload.get(at..at + 6)?;
                at += 6;
                let sign = if s[0] & 0x80 != 0 { 0xFF } else { 0 };
                Value::Int(i64::from_be_bytes([sign, sign, s[0], s[1], s[2], s[3], s[4], s[5]]))
            }
            6 => {
                let s = payload.get(at..at + 8)?;
                at += 8;
                Value::Int(i64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
            }
            7 => {
                let s = payload.get(at..at + 8)?;
                at += 8;
                Value::Real(f64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
            }
            8 => Value::Int(0),
            9 => Value::Int(1),
            10 | 11 => Value::Null,
            n if n >= 12 && n % 2 == 0 => {
                let len = ((n - 12) / 2) as usize;
                let preview = if len <= 16 {
                    payload.get(at..at + len).unwrap_or_default().to_vec()
                } else {
                    Vec::new()
                };
                at = at.saturating_add(len);
                Value::Blob(len, preview)
            }
            n => {
                let len = ((n - 13) / 2) as usize;
                let end = at.saturating_add(len).min(payload.len());
                let raw = payload.get(at..end).unwrap_or_default();
                at = at.saturating_add(len);
                Value::Text(decode_text(raw, encoding))
            }
        };
        values.push(val);
    }
    Some(values)
}

fn decode_text(bytes: &[u8], encoding: u32) -> String {
    match encoding {
        2 => {
            let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&units)
        }
        3 => {
            let units: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&units)
        }
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Saca los nombres de las columnas (y si hay `INTEGER PRIMARY KEY`) de un `CREATE TABLE`.
fn parse_columns(sql: &str) -> TableInfo {
    let Some(body_start) = find_outer_open_paren(sql) else { return TableInfo::default() };
    let Some(body_end) = find_matching_paren(sql, body_start) else { return TableInfo::default() };
    let body = &sql[body_start + 1..body_end];
    let tail = sql[body_end + 1..].to_ascii_uppercase();
    let without_rowid = tail.contains("WITHOUT") && tail.contains("ROWID");
    let mut names = Vec::new();
    let mut integer_cols = Vec::new();
    let mut rowid_col = None;
    let mut table_pk_col: Option<String> = None;

    for part in split_top_level(body) {
        let tokens = sql_tokens(part);
        let Some(first) = tokens.first() else { continue };
        let upper = first.to_ascii_uppercase();
        if matches!(upper.as_str(), "CONSTRAINT" | "PRIMARY" | "UNIQUE" | "CHECK" | "FOREIGN") {
            // Busca `PRIMARY KEY (col)` a nivel de tabla.
            if let Some(pos) = tokens.iter().position(|t| t.eq_ignore_ascii_case("PRIMARY"))
                && tokens.get(pos + 1).is_some_and(|t| t.eq_ignore_ascii_case("KEY"))
                && let Some(open) = part.find('(')
                && let Some(close) = find_matching_paren(part, open)
            {
                let inner = split_top_level(&part[open + 1..close]);
                if inner.len() == 1
                    && let Some(col) = sql_tokens(inner[0]).first()
                {
                    table_pk_col = Some(unquote(col));
                }
            }
            continue;
        }
        let col_idx = names.len();
        let col_name = unquote(first);
        let is_integer = tokens.get(1).is_some_and(|t| t.eq_ignore_ascii_case("INTEGER"));
        if is_integer {
            integer_cols.push((col_idx, col_name.clone()));
            if !without_rowid
                && tokens.windows(2).any(|w| w[0].eq_ignore_ascii_case("PRIMARY") && w[1].eq_ignore_ascii_case("KEY"))
            {
                rowid_col = Some(col_idx);
            }
        }
        names.push(col_name);
    }

    if rowid_col.is_none()
        && !without_rowid
        && let Some(pk) = table_pk_col
    {
        rowid_col = integer_cols.iter().find(|(_, n)| n.eq_ignore_ascii_case(&pk)).map(|(i, _)| *i);
    }

    TableInfo { names, rowid_col }
}

fn find_outer_open_paren(sql: &str) -> Option<usize> {
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i += 2;
            }
            b'\'' | b'"' | b'`' => {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == q {
                        if bytes.get(i + 1) == Some(&q) {
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            b'[' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b']' {
                    i += 1;
                }
                i += 1;
            }
            b'(' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

fn find_matching_paren(sql: &str, open: usize) -> Option<usize> {
    let bytes = sql.as_bytes();
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i += 2;
            }
            b'\'' | b'"' | b'`' => {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == q {
                        if bytes.get(i + 1) == Some(&q) {
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            b'[' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b']' {
                    i += 1;
                }
                i += 1;
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

fn split_top_level(body: &str) -> Vec<&str> {
    let bytes = body.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i += 2;
            }
            b'\'' | b'"' | b'`' => {
                let q = bytes[i];
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == q {
                        if bytes.get(i + 1) == Some(&q) {
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            b'[' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b']' {
                    i += 1;
                }
                i += 1;
            }
            b'(' => {
                depth += 1;
                i += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                i += 1;
            }
            b',' if depth == 0 => {
                parts.push(&body[start..i]);
                start = i + 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    if start < body.len() {
        parts.push(&body[start..]);
    }
    parts
}

fn sql_tokens(part: &str) -> Vec<&str> {
    let bytes = part.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b if b.is_ascii_whitespace() => i += 1,
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i += 2;
            }
            b'"' | b'`' | b'\'' => {
                let q = bytes[i];
                let start = i;
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == q {
                        if bytes.get(i + 1) == Some(&q) {
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
                tokens.push(&part[start..i]);
            }
            b'[' => {
                let start = i;
                i += 1;
                while i < bytes.len() && bytes[i] != b']' {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
                tokens.push(&part[start..i]);
            }
            b'(' => {
                // Salta argumentos como `(10, 2)` al sacar palabras clave.
                if let Some(end) = find_matching_paren(part, i) {
                    i = end + 1;
                } else {
                    break;
                }
            }
            _ => {
                let start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && !matches!(bytes[i], b'(' | b')' | b',' | b';') {
                    i += 1;
                }
                if i > start {
                    tokens.push(&part[start..i]);
                } else {
                    i += 1;
                }
            }
        }
    }
    tokens
}

fn unquote(token: &str) -> String {
    if token.len() >= 2 {
        if token.starts_with('"') && token.ends_with('"') {
            return token[1..token.len() - 1].replace("\"\"", "\"");
        }
        if token.starts_with('`') && token.ends_with('`') {
            return token[1..token.len() - 1].replace("``", "`");
        }
        if token.starts_with('[') && token.ends_with(']') {
            return token[1..token.len() - 1].to_owned();
        }
    }
    token.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_create_table_columns() {
        let sql = r#"CREATE TABLE "users" (
            -- identificador
            "id" INTEGER PRIMARY KEY AUTOINCREMENT,
            "full name" TEXT NOT NULL DEFAULT 'a, b',
            price DECIMAL(10, 2),
            [active] BOOLEAN,
            `notes` BLOB,
            CONSTRAINT fk_org FOREIGN KEY (org_id) REFERENCES orgs(id)
        )"#;
        let info = parse_columns(sql);
        assert_eq!(info.names, ["id", "full name", "price", "active", "notes"]);
        assert_eq!(info.rowid_col, Some(0));

        let no_rowid = parse_columns("CREATE TABLE kv (k INTEGER PRIMARY KEY, v TEXT) WITHOUT ROWID");
        assert_eq!(no_rowid.names, ["k", "v"]);
        assert_eq!(no_rowid.rowid_col, None);

        let table_pk = parse_columns("CREATE TABLE items (item_id INTEGER, name TEXT, PRIMARY KEY (item_id))");
        assert_eq!(table_pk.names, ["item_id", "name"]);
        assert_eq!(table_pk.rowid_col, Some(0));
    }

    #[test]
    fn decodes_varints_and_records() {
        assert_eq!(read_varint(&[0x00]), Some((0, 1)));
        assert_eq!(read_varint(&[0x7F]), Some((127, 1)));
        assert_eq!(read_varint(&[0x81, 0x00]), Some((128, 2)));
        assert_eq!(read_varint(&[0x81, 0x80, 0x01]), Some((16385, 3)));

        // Record: header_len=6, types=[0 (NULL), 1 (i8), 8 (0), 9 (1), 19 (TEXT len 3)]
        let record = [6, 0, 1, 8, 9, 19, 42, b'a', b'b', b'c'];
        let vals = decode_record(&record, 1).unwrap();
        assert_eq!(vals, [Value::Null, Value::Int(42), Value::Int(0), Value::Int(1), Value::Text("abc".into())]);
    }

    #[test]
    fn reads_real_sqlite_database_via_python() {
        let path = std::env::temp_dir().join(format!("rastro-sqlite-test-{}.db", std::process::id()));
        let path_str = path.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(&path);
        let script = r#"
import sqlite3, sys
con = sqlite3.connect(sys.argv[1])
cur = con.cursor()
cur.execute('PRAGMA journal_mode=WAL')
cur.execute('CREATE TABLE usuarios (id INTEGER PRIMARY KEY, nombre TEXT, saldo REAL, foto BLOB, nota TEXT)')
cur.execute('INSERT INTO usuarios (nombre, saldo, foto, nota) VALUES (?, ?, ?, ?)', ('Ana', 12.5, b'\xDE\xAD\xBE\xEF', None))
cur.execute('INSERT INTO usuarios (nombre, saldo, foto, nota) VALUES (?, ?, ?, ?)', ('Luis', -3.25, bytes(range(100)), 'hola\nmundo'))
cur.execute('CREATE TABLE kv (k TEXT PRIMARY KEY, v INTEGER) WITHOUT ROWID')
cur.execute('INSERT INTO kv VALUES ("uno", 1), ("dos", 2)')
con.commit()
con.close()
"#;
        let status = std::process::Command::new("python").args(["-c", script, &path_str]).status();
        let Ok(status) = status else { return };
        if !status.success() {
            return;
        }
        assert!(is_sqlite(&path_str));
        let doc = open(&path_str).expect("debe abrir la base SQLite");
        // 2 tablas + pestaña Esquema.
        assert_eq!(doc.grids.len(), 3);
        assert_eq!(doc.grids[0].title, "usuarios");
        assert_eq!(doc.grids[0].texts(), ["id", "nombre", "saldo", "foto", "nota", "1", "Ana", "12.5", "0xDEADBEEF", "NULL", "2", "Luis", "-3.25", "[BLOB · 100 B]", "hola mundo"]);
        assert_eq!(doc.grids[1].title, "kv");
        assert_eq!(doc.grids[1].texts(), ["k", "v", "dos", "2", "uno", "1"]);
        assert_eq!(doc.grids[2].title, "Esquema");
        assert!(doc.summary.contains("2 tablas"));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{path_str}-wal"));
        let _ = std::fs::remove_file(format!("{path_str}-shm"));
    }

    #[test]
    fn rejects_garbage_safely() {
        let path = std::env::temp_dir().join(format!("rastro-sqlite-bad-{}.db", std::process::id()));
        let path_str = path.to_string_lossy().into_owned();
        let mut garbage = vec![0u8; 4096];
        garbage[..16].copy_from_slice(MAGIC);
        garbage[16] = 0x10; // page_size = 4096
        garbage[100] = 0x05; // corrupt interior page pointing to itself
        garbage[103] = 0;
        garbage[104] = 1;
        garbage[112] = 0;
        garbage[113] = 120;
        garbage[123] = 1; // child = page 1 (cycle!)
        std::fs::write(&path, &garbage).unwrap();
        // No debe entrar en bucle ni entrar en pánico.
        let _ = open(&path_str);
        let _ = std::fs::remove_file(&path);
    }
}
