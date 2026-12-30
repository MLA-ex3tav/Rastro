//! Búsqueda rápida dentro del contenido de archivos, independiente del índice de nombres y de Windows Search.
//!
//! Recorre la carpeta en paralelo, descarta binarios mirando los primeros bytes (sin leer archivos gigantes),
//! busca con `memchr::memmem` (SIMD) y también lee texto dentro de `.docx`, `.xlsx` y `.pptx`.

use std::{
    cell::RefCell,
    fs::File,
    io::Read,
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use memchr::{memchr, memmem};
use rayon::prelude::*;

use crate::{
    copy,
    filter::Filter,
    folder::{self, Row},
    index::fold,
};

/// Archivos de texto más grandes que esto se saltan para no leer volcados o logs de gigas.
const MAX_TEXT_BYTES: u64 = 32 * 1024 * 1024;
/// Máximo para documentos Office comprimidos (ZIP/XML).
const MAX_OFFICE_BYTES: u64 = 16 * 1024 * 1024;
/// Tamaño de bloque de lectura: 64 KB caben en caché L1/L2.
const CHUNK: usize = 64 * 1024;

/// Resultado parcial o final de una búsqueda directa en disco.
pub struct Progress {
    pub rows: Vec<Row>,
    pub scanned: usize,
    pub done: bool,
}

/// Busca por nombre (y filtros de tipo/tamaño/fecha) recorriendo `root` en paralelo, sin índice ni permiso de administrador.
/// Útil cuando la carpeta está en otro disco (`D:\`, USB, red) o el índice todavía no la cubre.
pub fn search_names(
    root: &str,
    filter: &Filter,
    max_results: usize,
    stop: &AtomicBool,
    mut report: impl FnMut(Progress),
) {
    let name_words: Vec<Vec<u8>> = filter.words.split_whitespace().map(fold_bytes).collect();
    let show_hidden = folder::shows_hidden();
    let mut dirs = vec![root.to_owned()];
    let mut found: Vec<Row> = Vec::new();
    let scanned = AtomicUsize::new(0);
    let mut last_report = Instant::now();
    let mut first_batch = true;

    while !dirs.is_empty() && !stop.load(Ordering::Relaxed) && found.len() < max_results {
        let take = dirs.len().min(256);
        let batch: Vec<String> = dirs.drain(..take).collect();
        let next_dirs = Mutex::new(Vec::<String>::new());

        let hits: Vec<Row> = batch
            .par_iter()
            .flat_map_iter(|dir| {
                if stop.load(Ordering::Relaxed) {
                    return Vec::new();
                }
                let Ok(rows) = folder::read(dir, show_hidden) else {
                    return Vec::new();
                };
                scanned.fetch_add(rows.len(), Ordering::Relaxed);
                let mut sub = Vec::new();
                let mut matched = Vec::new();
                for row in rows {
                    if row.dir && !Path::new(&row.path()).is_symlink() {
                        sub.push(row.path());
                    }
                    let folded_name = fold_bytes(&row.name);
                    if !name_words.iter().all(|w| memmem::find(&folded_name, w).is_some()) {
                        continue;
                    }
                    if !filter.accepts(&folded_name, row.dir) || !filter.fits(row.size, row.modified) {
                        continue;
                    }
                    matched.push(row);
                }
                if !sub.is_empty() {
                    next_dirs.lock().unwrap().extend(sub);
                }
                matched
            })
            .collect();

        dirs.extend(next_dirs.into_inner().unwrap());

        let grew = !hits.is_empty();
        for mut row in hits {
            if found.len() >= max_results {
                break;
            }
            row.seq = found.len() as u32;
            found.push(row);
        }

        // En el primer nivel (la carpeta actual) enseña al instante lo encontrado; luego cada 150 ms.
        if !stop.load(Ordering::Relaxed) && ((first_batch && grew) || last_report.elapsed() >= Duration::from_millis(150)) {
            first_batch = false;
            report(Progress { rows: found.clone(), scanned: scanned.load(Ordering::Relaxed), done: false });
            last_report = Instant::now();
        }
    }

    if !stop.load(Ordering::Relaxed) {
        report(Progress { rows: found, scanned: scanned.load(Ordering::Relaxed), done: true });
    }
}

/// Busca `needle` dentro del contenido de los archivos bajo `root`, respetando `filter`.
/// Llama a `report` periódicamente con lo encontrado hasta el momento para mostrar resultados sin esperar al final.
pub fn search(
    root: &str,
    needle: &str,
    filter: &Filter,
    max_results: usize,
    stop: &AtomicBool,
    mut report: impl FnMut(Progress),
) {
    let needle_folded = fold_string(needle);
    if needle_folded.is_empty() {
        report(Progress { rows: Vec::new(), scanned: 0, done: true });
        return;
    }
    let finder = memmem::Finder::new(needle_folded.as_bytes());
    let ascii_needle = needle.is_ascii();
    let name_words: Vec<Vec<u8>> = filter.words.split_whitespace().map(fold_bytes).collect();
    let show_hidden = folder::shows_hidden();

    let mut dirs = vec![root.to_owned()];
    let mut found: Vec<Row> = Vec::new();
    let scanned = AtomicUsize::new(0);
    let mut last_report = Instant::now();

    while !dirs.is_empty() && !stop.load(Ordering::Relaxed) && found.len() < max_results {
        // Procesamos un lote de carpetas a la vez para poder cancelar y reportar progreso rápido.
        let take = dirs.len().min(256);
        let batch: Vec<String> = dirs.drain(..take).collect();

        let next_dirs = Mutex::new(Vec::<String>::new());
        let candidates: Vec<Row> = batch
            .par_iter()
            .flat_map_iter(|dir| {
                if stop.load(Ordering::Relaxed) {
                    return Vec::new();
                }
                let Ok(rows) = folder::read(dir, show_hidden) else {
                    return Vec::new();
                };
                let mut sub = Vec::new();
                let mut files = Vec::new();
                for row in rows {
                    if row.dir {
                        // Evita ciclos en enlaces simbólicos / junctions.
                        if !Path::new(&row.path()).is_symlink() {
                            sub.push(row.path());
                        }
                        continue;
                    }
                    let ext = row.extension();
                    let office = is_office_xml(&ext);
                    let limit = if office { MAX_OFFICE_BYTES } else { MAX_TEXT_BYTES };
                    let size = row.size.unwrap_or(0);
                    if size == 0 || size > limit {
                        continue;
                    }
                    if !filter.fits(row.size, row.modified) {
                        continue;
                    }
                    if !name_words.is_empty() || !filter.is_plain() {
                        let folded_name = fold_bytes(&row.name);
                        if !name_words.iter().all(|w| memmem::find(&folded_name, w).is_some()) {
                            continue;
                        }
                        if !filter.accepts(&folded_name, false) {
                            continue;
                        }
                    }
                    files.push(row);
                }
                if !sub.is_empty() {
                    next_dirs.lock().unwrap().extend(sub);
                }
                files
            })
            .collect();

        dirs.extend(next_dirs.into_inner().unwrap());

        if !candidates.is_empty() && !stop.load(Ordering::Relaxed) {
            let hits: Vec<Row> = candidates
                .into_par_iter()
                .filter(|row| {
                    if stop.load(Ordering::Relaxed) {
                        return false;
                    }
                    scanned.fetch_add(1, Ordering::Relaxed);
                    file_matches(&row.path(), &row.extension(), &finder, ascii_needle, stop)
                })
                .collect();
            for mut row in hits {
                if found.len() >= max_results {
                    break;
                }
                row.seq = found.len() as u32;
                found.push(row);
            }
        }

        if last_report.elapsed() >= Duration::from_millis(250) && !stop.load(Ordering::Relaxed) {
            report(Progress { rows: found.clone(), scanned: scanned.load(Ordering::Relaxed), done: false });
            last_report = Instant::now();
        }
    }

    if !stop.load(Ordering::Relaxed) {
        report(Progress { rows: found, scanned: scanned.load(Ordering::Relaxed), done: true });
    }
}

fn is_office_xml(ext: &str) -> bool {
    matches!(ext, "docx" | "xlsx" | "xlsm" | "pptx" | "odt" | "ods" | "odp")
}

fn fold_bytes(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    fold(text, &mut out);
    out
}

fn fold_string(text: &str) -> String {
    String::from_utf8(fold_bytes(text)).unwrap_or_default()
}

fn file_matches(path: &str, ext: &str, finder: &memmem::Finder<'_>, ascii_needle: bool, stop: &AtomicBool) -> bool {
    if is_office_xml(ext) {
        return office_matches(path, finder, ascii_needle, stop);
    }
    text_file_matches(path, finder, ascii_needle, stop)
}

struct Scratch {
    buf: Vec<u8>,
    work: Vec<u8>,
    carry: Vec<u8>,
}

thread_local! {
    static SCRATCH: RefCell<Scratch> = RefCell::new(Scratch {
        buf: vec![0u8; CHUNK],
        work: Vec::with_capacity(CHUNK + 256),
        carry: Vec::with_capacity(256),
    });
}

/// Plegado rápido: los bytes ASCII pasan directo a minúscula y solo se normaliza UTF-8 en bytes >= 0x80.
fn fold_fast(slice: &[u8], out: &mut Vec<u8>) {
    let mut i = 0;
    while i < slice.len() {
        let start = i;
        while i < slice.len() && slice[i] < 0x80 {
            i += 1;
        }
        if i > start {
            let base = out.len();
            out.extend_from_slice(&slice[start..i]);
            out[base..].make_ascii_lowercase();
        }
        if i < slice.len() {
            let non_start = i;
            while i < slice.len() && slice[i] >= 0x80 {
                i += 1;
            }
            let text = String::from_utf8_lossy(&slice[non_start..i]);
            fold(&text, out);
        }
    }
}

/// Busca en un archivo plano por bloques de 64 KB reutilizando buffers por hilo; salta binarios al ver `\0`.
fn text_file_matches(path: &str, finder: &memmem::Finder<'_>, ascii_needle: bool, stop: &AtomicBool) -> bool {
    let Ok(mut file) = File::open(copy::long(path)) else {
        return false;
    };
    let overlap = finder.needle().len().saturating_sub(1);
    SCRATCH.with(|cell| {
        let s = &mut *cell.borrow_mut();
        s.carry.clear();
        let mut first = true;
        loop {
            if stop.load(Ordering::Relaxed) {
                return false;
            }
            let Ok(n) = file.read(&mut s.buf) else {
                return false;
            };
            if n == 0 {
                return false;
            }
            let slice = &s.buf[..n];
            if first {
                first = false;
                // Binario: si hay un byte nulo en los primeros 8 KB, no es texto UTF-8/ANSI.
                if memchr(0, &slice[..slice.len().min(8192)]).is_some() {
                    return false;
                }
            }
            s.work.clear();
            s.work.extend_from_slice(&s.carry);
            if ascii_needle && slice.is_ascii() {
                let base = s.work.len();
                s.work.extend_from_slice(slice);
                s.work[base..].make_ascii_lowercase();
            } else {
                fold_fast(slice, &mut s.work);
            }
            if finder.find(&s.work).is_some() {
                return true;
            }
            s.carry.clear();
            if overlap > 0 {
                let keep = s.work.len().min(overlap);
                s.carry.extend_from_slice(&s.work[s.work.len() - keep..]);
            }
        }
    })
}

/// Busca texto dentro de archivos Office/OpenDocument (son ZIP con XML adentro).
fn office_matches(path: &str, finder: &memmem::Finder<'_>, ascii_needle: bool, stop: &AtomicBool) -> bool {
    let Ok(file) = File::open(copy::long(path)) else {
        return false;
    };
    let Ok(mut archive) = zip::ZipArchive::new(file) else {
        return false;
    };
    for i in 0..archive.len() {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        let Ok(mut entry) = archive.by_index(i) else {
            continue;
        };
        let Ok(name) = entry.name() else {
            continue;
        };
        if !name.ends_with(".xml") || entry.size() > MAX_OFFICE_BYTES {
            continue;
        }
        let mut raw = String::new();
        if entry.read_to_string(&mut raw).is_err() {
            continue;
        }
        // Quita etiquetas `<...>` para no coincidir con nombres de atributos XML y unir palabras partidas.
        let mut plain = String::with_capacity(raw.len() / 2);
        let mut in_tag = false;
        for ch in raw.chars() {
            match ch {
                '<' => in_tag = true,
                '>' => in_tag = false,
                _ if !in_tag => plain.push(ch),
                _ => {}
            }
        }
        if ascii_needle && plain.is_ascii() {
            let mut bytes = plain.into_bytes();
            bytes.make_ascii_lowercase();
            if finder.find(&bytes).is_some() {
                return true;
            }
        } else {
            let mut folded = Vec::with_capacity(plain.len());
            fold_fast(plain.as_bytes(), &mut folded);
            if finder.find(&folded).is_some() {
                return true;
            }
        }
    }
    false
}

/// Resultado de prueba para comprobar búsqueda rápida.
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn finds_text_skips_binaries_and_respects_filters() {
        let root = std::env::temp_dir().join(format!("rastro-grep-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("notas.txt"), "Hola Mundo desde Rastro\nsegunda línea").unwrap();
        fs::write(root.join("sub/espanol.md"), "Aquí hay una canción con tilde").unwrap();
        // Archivo binario con la misma palabra detrás de un byte nulo: debe ignorarse.
        fs::write(root.join("binario.dat"), b"\x00\x01\x02Hola Mundo\x00").unwrap();
        // Coincidencia justo en el borde del bloque de 64 KB.
        let mut big = vec![b'a'; CHUNK - 3];
        big.extend_from_slice(b"clave_borde");
        big.extend_from_slice(&vec![b'b'; 100]);
        fs::write(root.join("borde.txt"), &big).unwrap();

        let stop = AtomicBool::new(false);
        let run = |needle: &str, filter: &Filter| {
            let mut out = Vec::new();
            search(&root.to_string_lossy(), needle, filter, 100, &stop, |p| {
                if p.done {
                    out = p.rows;
                }
            });
            out.into_iter().map(|r| r.name).collect::<Vec<_>>()
        };

        let plain = Filter::default();
        assert_eq!(run("hola mundo", &plain), vec!["notas.txt"]);
        assert_eq!(run("cancion", &plain), vec!["espanol.md"]);
        assert_eq!(run("clave_borde", &plain), vec!["borde.txt"]);
        assert_eq!(run("hola mundo", &Filter::parse("tipo:md")), Vec::<String>::new());

        let mut by_name = Vec::new();
        search_names(&root.to_string_lossy(), &Filter::parse("espanol"), 50, &stop, |p| {
            if p.done {
                by_name = p.rows.into_iter().map(|r| r.name).collect();
            }
        });
        assert_eq!(by_name, vec!["espanol.md"]);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "medición manual"]
    fn bench_grep_repo() {
        let root = std::env::var("GREP_BENCH_DIR").unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_owned());
        let stop = AtomicBool::new(false);
        let filter = Filter::parse("tipo:rs");
        let t0 = Instant::now();
        let mut last = Progress { rows: vec![], scanned: 0, done: false };
        search(&root, "SendMessageTimeoutW", &filter, 500, &stop, |p| last = p);
        println!("grep en {} ({} archivos escaneados, {} coincidencias): {:.2} ms", root, last.scanned, last.rows.len(), t0.elapsed().as_secs_f64() * 1000.0);
    }
}
