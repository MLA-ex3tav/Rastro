//! Pruebas de rendimiento reproducibles y autolimpiables.
//!
//! Se compilan solo en modo test (`#[cfg(test)]`), así que no añaden ni un byte al ejecutable final.
//! Para ejecutarlas:
//!   cargo test --release perf:: -- --ignored --nocapture --test-threads=1

use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    os::windows::fs::OpenOptionsExt,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    time::Instant,
};

use rayon::prelude::*;

use crate::{
    copy::{self, Job, Order, Phase, REAL_LIMITS},
    filter::Filter,
    folder::{self, Key, Row},
    index::Index,
    measure::{self, Known},
    mount,
    picture::Picture,
    trash,
};

fn remove_tree_fast(path: &Path) {
    if !path.exists() {
        return;
    }
    if copy::disk_of(path).solid {
        let _ = trash::wipe(0, &[copy::long(&path.to_string_lossy())]);
        if !path.exists() {
            return;
        }
    }
    let _ = fs::remove_dir_all(path);
}

fn write_many<F: Fn(usize) + Sync + Send>(dir: &Path, count: usize, f: F) {
    if copy::disk_of(dir).solid {
        (0..count).into_par_iter().for_each(f);
    } else {
        for i in 0..count {
            f(i);
        }
    }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let base = std::env::var_os("RASTRO_PERF_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = base.join(format!("rastro-perf-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn join(&self, rel: &str) -> PathBuf {
        self.path.join(rel)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        remove_tree_fast(&self.path);
    }
}

fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn emit(name: &str, label: &str, kind: &str, mut samples_ms: Vec<f64>, detail: &str) {
    assert!(!samples_ms.is_empty());
    samples_ms.sort_by(|a, b| a.total_cmp(b));
    let n = samples_ms.len();
    let min_ms = samples_ms[0];
    let median_ms = if n % 2 == 1 {
        samples_ms[n / 2]
    } else {
        (samples_ms[n / 2 - 1] + samples_ms[n / 2]) / 2.0
    };
    let mean_ms = samples_ms.iter().sum::<f64>() / n as f64;

    let json = format!(
        r#"{{"name":"{}","label":"{}","kind":"{}","median_ms":{:.3},"min_ms":{:.3},"mean_ms":{:.3},"iterations":{},"detail":"{}"}}"#,
        escape_json(name),
        escape_json(label),
        escape_json(kind),
        median_ms,
        min_ms,
        mean_ms,
        n,
        escape_json(detail),
    );
    println!("PERF_JSON:{json}");

    if let Ok(path) = std::env::var("RASTRO_PERF_OUT")
        && !path.is_empty()
    {
        if let Some(parent) = Path::new(&path).parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
            let _ = writeln!(file, "{json}");
        }
    }
}

fn bench(name: &str, label: &str, kind: &str, warmup: usize, iterations: usize, detail: &str, mut f: impl FnMut()) {
    for _ in 0..warmup {
        f();
    }
    let mut samples = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        f();
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    emit(name, label, kind, samples, detail);
}

fn build_synthetic_index(total: usize) -> Index {
    const ROOT: u64 = 0x0005_0000_0000_0005;
    let mut ix = Index::default();
    let vol = ix.open_volume("C:\\");
    let folders = 200u64;
    for d in 1..=folders {
        ix.upsert(vol, 100 + d, ROOT, true, &format!("Proyecto_{d:03}"));
    }
    let exts = ["pdf", "jpg", "mp4", "docx", "txt", "zip", "rs", "png", "mp3", "xlsx"];
    let stems = ["informe", "factura", "foto", "respaldo", "presupuesto", "contrato", "video", "nota", "archivo", "datos"];
    for i in 0..total {
        let parent = 100 + ((i as u64 % folders) + 1);
        let stem = stems[i % stems.len()];
        let ext = exts[(i / 7) % exts.len()];
        let year = 2020 + (i % 7);
        let name = format!("{stem}_{year}_{i:06}.{ext}");
        ix.upsert(vol, 1000 + i as u64, parent, false, &name);
    }
    ix
}

fn synthetic_bytes(len: usize, seed: usize) -> Vec<u8> {
    (0..len).map(|i| ((i.wrapping_mul(31) ^ (i >> 9) ^ seed) & 0xFF) as u8).collect()
}

fn run_job(order: Order, jobs_dir: &Path) {
    REAL_LIMITS.store(true, Relaxed);
    order.save(jobs_dir).unwrap();
    let job = Job::new(order, jobs_dir.to_path_buf());
    job.run();
    assert_eq!(*job.phase.lock().unwrap(), Phase::Done);
    assert!(job.failures.into_inner().unwrap().is_empty());
}

#[test]
#[ignore]
fn folder_read_5000() {
    let tmp = TempDir::new("folder-read");
    write_many(&tmp.path, 5_000, |i| {
        let p = tmp.join(&format!("archivo_{i:04}.txt"));
        fs::write(&p, b"rastro").unwrap();
    });
    let dir = tmp.path.to_string_lossy().into_owned();
    bench("folder_read_5000", "Leer carpeta (5.000 archivos)", "io", 1, 5, "5.000 archivos", || {
        let rows = folder::read(&dir, false).unwrap();
        assert_eq!(rows.len(), 5_000);
    });
}

/// Leer y ordenar, que es lo que se espera antes de ver la lista.
#[test]
#[ignore]
fn big_folder_100000() {
    let tmp = TempDir::new("folder-big");
    write_many(&tmp.path, 100_000, |i| {
        fs::File::create(tmp.join(&format!("archivo_{i:06}.txt"))).unwrap();
    });
    let dir = tmp.path.to_string_lossy().into_owned();
    bench("big_folder_100000", "Leer y ordenar carpeta (100.000 archivos)", "io", 1, 5, "100.000 archivos vacíos", || {
        let mut rows = folder::read(&dir, false).unwrap();
        folder::sort(&mut rows, Key::Name, false);
        assert_eq!(rows.len(), 100_000);
    });
}

#[test]
#[ignore]
fn folder_sort_5000() {
    let base: Vec<Row> = (0..5_000u32)
        .map(|i| Row {
            name: format!("foto_{}.jpg", (i.wrapping_mul(2654435761)) % 50_000),
            folder: "C:\\Datos\\".into(),
            dir: i % 25 == 0,
            size: Some((i as u64) * 1024),
            modified: Some(133_000_000_000_000_000 + i as u64),
            seq: i,
            ..Default::default()
        })
        .collect();
    bench("folder_sort_5000", "Orden natural (5.000 filas)", "cpu", 1, 7, "5.000 filas por nombre", || {
        let mut rows = base.clone();
        folder::sort(&mut rows, Key::Name, false);
        assert_eq!(rows.len(), 5_000);
    });
}

#[test]
#[ignore]
fn index_build_100k() {
    const ROOT: u64 = 0x0005_0000_0000_0005;
    let folders = 200u64;
    let folder_names: Vec<String> = (1..=folders).map(|d| format!("Proyecto_{d:03}")).collect();
    let exts = ["pdf", "jpg", "mp4", "docx", "txt", "zip", "rs", "png", "mp3", "xlsx"];
    let stems = ["informe", "factura", "foto", "respaldo", "presupuesto", "contrato", "video", "nota", "archivo", "datos"];
    let items: Vec<(u64, u64, String)> = (0..100_000usize)
        .map(|i| {
            let parent = 100 + ((i as u64 % folders) + 1);
            let stem = stems[i % stems.len()];
            let ext = exts[(i / 7) % exts.len()];
            let year = 2020 + (i % 7);
            (1000 + i as u64, parent, format!("{stem}_{year}_{i:06}.{ext}"))
        })
        .collect();
    bench("index_build_100k", "Construir índice (100k entradas)", "cpu", 1, 5, "100.000 entradas", || {
        let mut ix = Index::default();
        let vol = ix.open_volume("C:\\");
        for (d, name) in folder_names.iter().enumerate() {
            ix.upsert(vol, 101 + d as u64, ROOT, true, name);
        }
        for (id, parent, name) in &items {
            ix.upsert(vol, *id, *parent, false, name);
        }
        assert!(ix.len() >= 100_000);
    });
}

#[test]
#[ignore]
fn index_search_100k() {
    let ix = build_synthetic_index(100_000);
    bench("index_search_100k", "Buscar en índice (100k entradas)", "cpu", 2, 15, "consulta multipalabra", || {
        let found = ix.search("informe 2026", 100);
        assert!(found.total > 0);
    });
}

#[test]
#[ignore]
fn index_filter_gather_100k() {
    let ix = build_synthetic_index(100_000);
    let filter = Filter::parse("informe tipo:documentos");
    bench("index_filter_gather_100k", "Buscar con filtro (100k entradas)", "cpu", 1, 9, "tipo:documentos", || {
        let groups = ix.gather("", &filter.words, &|name, dir| filter.accepts(name, dir)).unwrap();
        assert!(!groups.is_empty());
    });
}

fn copy_small(name: &str, label: &str, count: usize, runs: usize, detail: &str) {
    let tmp = TempDir::new("copy-small");
    let src = tmp.join("src");
    let jobs = tmp.join("jobs");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&jobs).unwrap();
    let payload = synthetic_bytes(4096, 17);
    write_many(&src, count, |i| {
        fs::write(src.join(format!("f_{i:04}.bin")), &payload).unwrap();
    });
    let sources = vec![src.to_string_lossy().into_owned()];

    let mut samples = Vec::new();
    for run in 0..=runs {
        let dst = tmp.join(&format!("dst_{run}"));
        fs::create_dir_all(&dst).unwrap();
        let order = Order::new(&dst.to_string_lossy(), &sources, false, false).unwrap();
        let start = Instant::now();
        run_job(order, &jobs);
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        if run > 0 {
            samples.push(ms);
        }
        remove_tree_fast(&dst);
    }
    emit(name, label, "io", samples, detail);
}

#[test]
#[ignore]
fn copy_small_1000() {
    copy_small("copy_small_1000", "Copiar 1.000 archivos pequeños", 1_000, 5, "1.000 x 4 KB");
}

/// Las pruebas `big_` son las que publican otros exploradores; el bot solo las corre con `-Big`.
#[test]
#[ignore]
fn big_copy_10000() {
    copy_small("big_copy_10000", "Copiar 10.000 archivos pequeños", 10_000, 3, "10.000 x 4 KB (40 MB)");
}

#[test]
#[ignore]
fn copy_large_32mb() {
    let tmp = TempDir::new("copy-large");
    let src = tmp.join("grande.bin");
    let jobs = tmp.join("jobs");
    fs::create_dir_all(&jobs).unwrap();
    fs::write(&src, synthetic_bytes(32 << 20, 42)).unwrap();
    let sources = vec![src.to_string_lossy().into_owned()];

    let mut samples = Vec::new();
    for run in 0..6 {
        let dst = tmp.join(&format!("dst_{run}"));
        fs::create_dir_all(&dst).unwrap();
        let order = Order::new(&dst.to_string_lossy(), &sources, false, false).unwrap();
        let start = Instant::now();
        run_job(order, &jobs);
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        if run > 0 {
            samples.push(ms);
        }
        let _ = fs::remove_dir_all(&dst);
    }
    emit("copy_large_32mb", "Copiar archivo grande (32 MB)", "io", samples, "32 MB");
}

/// Cada archivo de una carpeta, bajando por las de dentro.
fn files_in(folder: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in fs::read_dir(folder).unwrap().flatten() {
        if entry.file_type().unwrap().is_dir() { out.extend(files_in(&entry.path())) } else { out.push(entry.path()) }
    }
    out
}

fn settle(folder: &Path) {
    let files = files_in(folder);
    assert!(copy::flush(&files.iter().map(PathBuf::as_path).collect::<Vec<_>>()).is_empty());
}

/// Que Windows olvide lo que tiene en memoria: abrir un archivo sin caché la vacía.
fn chill(folder: &Path) {
    for file in files_in(folder) {
        drop(OpenOptions::new().read(true).custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_NO_BUFFERING).open(file).unwrap());
    }
}

/// Una carpeta como las de verdad: 1.200 archivos de 1 KB a 360 KB en 30 carpetas, unos 110 MB, ya en el disco.
fn real_tree(folder: &Path) {
    let data = synthetic_bytes(360 << 10, 5);
    for d in 0..30 {
        fs::create_dir_all(folder.join(format!("c{d:02}"))).unwrap();
    }
    write_many(folder, 1_200, |i| {
        let size = 1024 + (i.wrapping_mul(2654435761) >> 7) % (if i % 3 == 0 { 359 << 10 } else { 50 << 10 });
        fs::write(folder.join(format!("c{:02}", i * 7 % 30)).join(format!("f{i:04}.bin")), &data[..size]).unwrap();
    });
    settle(folder);
}

/// Copia leyendo del disco y no de la memoria, y cuenta hasta que todo está escrito.
fn copy_cold(name: &str, label: &str, from: &TempDir, to: &TempDir, make: impl Fn(&Path), detail: &str) {
    let src = from.join("origen");
    let jobs = to.join("encargos");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&jobs).unwrap();
    make(&src);
    let samples = (0..3)
        .map(|run| {
            let dst = to.join(&format!("dst_{run}"));
            fs::create_dir_all(&dst).unwrap();
            let order = Order::new(&dst.to_string_lossy(), &[src.to_string_lossy().into_owned()], false, false).unwrap();
            chill(&src);
            let start = Instant::now();
            run_job(order, &jobs);
            settle(&dst);
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            remove_tree_fast(&dst);
            ms
        })
        .collect();
    emit(name, label, "io", samples, detail);
}

/// El otro disco, para copiar entre los dos: solo al medir un disco mecánico.
fn other_disk(name: &str, here: &TempDir) -> Option<TempDir> {
    if copy::disk_of(&here.path).solid || !copy::disk_of(&std::env::temp_dir()).solid {
        return None;
    }
    let path = std::env::temp_dir().join(format!("rastro-perf-{name}-{}", std::process::id()));
    fs::create_dir_all(&path).unwrap();
    Some(TempDir { path })
}

#[test]
#[ignore]
fn copy_cold_tree() {
    let tmp = TempDir::new("cold-tree");
    copy_cold("copy_cold_tree", "Copiar una carpeta en frío", &tmp, &tmp, real_tree, "1.200 archivos, 110 MB, hasta estar en el disco");
}

#[test]
#[ignore]
fn copy_cold_to_ssd() {
    let tmp = TempDir::new("cold-from");
    if let Some(ssd) = other_disk("cold-from-ssd", &tmp) {
        copy_cold("copy_cold_to_ssd", "Copiar una carpeta de HDD a SSD, en frío", &tmp, &ssd, real_tree, "1.200 archivos, 110 MB");
    }
}

#[test]
#[ignore]
fn copy_cold_from_ssd() {
    let tmp = TempDir::new("cold-to");
    if let Some(ssd) = other_disk("cold-to-ssd", &tmp) {
        copy_cold("copy_cold_from_ssd", "Copiar una carpeta de SSD a HDD, en frío", &ssd, &tmp, real_tree, "1.200 archivos, 110 MB");
    }
}

#[test]
#[ignore]
fn copy_cold_large() {
    let tmp = TempDir::new("cold-large");
    let make = |folder: &Path| {
        fs::write(folder.join("grande.bin"), synthetic_bytes(256 << 20, 3)).unwrap();
        settle(folder);
    };
    copy_cold("copy_cold_large", "Copiar un archivo de 256 MB en frío", &tmp, &tmp, make, "256 MB, hasta estar en el disco");
}

#[test]
#[ignore]
fn twins_cold() {
    let tmp = TempDir::new("cold-twins");
    for i in 0..40 {
        let data = synthetic_bytes(2 << 20, i + 1);
        for copy in 0..2 {
            fs::write(tmp.join(&format!("g{i:02}_c{copy}.bin")), &data).unwrap();
        }
    }
    settle(&tmp.path);
    let dir = tmp.path.to_string_lossy().into_owned();
    let samples = (0..3)
        .map(|_| {
            chill(&tmp.path);
            let (start, stop, mut found) = (Instant::now(), AtomicBool::new(false), 0);
            measure::twins(&dir, false, &stop, |rows, _| found = rows.len());
            assert_eq!(found, 80);
            start.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    emit("twins_cold", "Buscar duplicados en frío", "io", samples, "80 archivos de 2 MB");
}

#[test]
#[ignore]
fn pack_zip_500() {
    let tmp = TempDir::new("pack-zip");
    let src = tmp.join("carpeta");
    let jobs = tmp.join("jobs");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&jobs).unwrap();
    let text = "Linea de prueba de Rastro para compresion ZIP.\n".repeat(128);
    write_many(&src, 500, |i| {
        fs::write(src.join(format!("doc_{i:04}.txt")), &text).unwrap();
    });
    let sources = vec![src.to_string_lossy().into_owned()];

    let mut samples = Vec::new();
    for run in 0..6 {
        let out_dir = tmp.join(&format!("out_{run}"));
        fs::create_dir_all(&out_dir).unwrap();
        let order = Order::pack(&sources, &out_dir.to_string_lossy()).unwrap();
        let start = Instant::now();
        run_job(order, &jobs);
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        if run > 0 {
            samples.push(ms);
        }
        remove_tree_fast(&out_dir);
    }
    emit("pack_zip_500", "Comprimir ZIP (500 archivos)", "io", samples, "500 archivos de texto");
}

/// Con muchas carpetas, como suelen venir los ZIP.
#[test]
#[ignore]
fn extract_zip_tree() {
    let tmp = TempDir::new("unpack-tree");
    let (src, jobs) = (tmp.join("carpeta"), tmp.join("jobs"));
    fs::create_dir_all(&jobs).unwrap();
    real_tree(&src);
    let order = Order::pack(&[src.to_string_lossy().into_owned()], &tmp.path.to_string_lossy()).unwrap();
    let zip = order.to.clone();
    run_job(order, &jobs);
    let samples = (0..5)
        .map(|run| {
            let out = tmp.join(&format!("out_{run}"));
            fs::create_dir_all(&out).unwrap();
            let start = Instant::now();
            run_job(Order::unpack_to(&zip, &out.to_string_lossy()).unwrap(), &jobs);
            let ms = start.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(files_in(&out).len(), 1_200);
            remove_tree_fast(&out);
            ms
        })
        .collect();
    emit("extract_zip_tree", "Extraer ZIP con 30 carpetas", "io", samples, "1.200 archivos, 110 MB");
}

/// Un archivo grande que se comprime a medias, como los de verdad.
#[test]
#[ignore]
fn zip_large_128mb() {
    let tmp = TempDir::new("zip-large");
    let (src, jobs) = (tmp.join("grande.bin"), tmp.join("jobs"));
    fs::create_dir_all(&jobs).unwrap();
    let mut data = synthetic_bytes(128 << 20, 7);
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    for chunk in data.chunks_exact_mut(16) {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        chunk[..8].copy_from_slice(&seed.to_le_bytes());
    }
    fs::write(&src, &data).unwrap();
    let (mut packing, mut unpacking) = (vec![], vec![]);
    for run in 0..4 {
        let (packed, out) = (tmp.join(&format!("zip_{run}")), tmp.join(&format!("out_{run}")));
        fs::create_dir_all(&packed).unwrap();
        fs::create_dir_all(&out).unwrap();
        let order = Order::pack(&[src.to_string_lossy().into_owned()], &packed.to_string_lossy()).unwrap();
        let zip = order.to.clone();
        let start = Instant::now();
        run_job(order, &jobs);
        let middle = Instant::now();
        run_job(Order::unpack_to(&zip, &out.to_string_lossy()).unwrap(), &jobs);
        if run > 0 {
            packing.push((middle - start).as_secs_f64() * 1000.0);
            unpacking.push(middle.elapsed().as_secs_f64() * 1000.0);
        }
        fs::remove_dir_all(&packed).unwrap();
        fs::remove_dir_all(&out).unwrap();
    }
    emit("zip_large_128mb", "Comprimir un archivo de 128 MB", "io", packing, "128 MB");
    emit("unzip_large_128mb", "Extraer un archivo de 128 MB", "io", unpacking, "128 MB");
}

/// Lo que cuesta poner un dato que llega tarde en una lista de 50.000 filas: pasa muchas veces mientras se mira.
#[test]
#[ignore]
fn late_details_50k() {
    let mut rows: Vec<Row> = (0..50_000).map(|i| Row { name: format!("carpeta_{i:05}"), folder: "C:\\Datos\\".into(), dir: true, seq: i, ..Default::default() }).collect();
    bench("late_details_50k", "Tamaños que llegan (50.000 filas)", "cpu", 1, 9, "20 tandas de 100", || {
        for turn in 0..20u32 {
            let fresh = (0..100).map(|i| rows[(i * 499 + turn * 7) as usize].clone()).collect();
            folder::merge(&mut rows, fresh, &[], Key::Name);
        }
    });
}

fn extract_small(name: &str, label: &str, count: usize, runs: usize, detail: &str) {
    let tmp = TempDir::new("unpack-zip");
    let src = tmp.join("carpeta");
    let jobs = tmp.join("jobs");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&jobs).unwrap();
    let text = "Linea de prueba de Rastro para extraccion ZIP.\n".repeat(128);
    write_many(&src, count, |i| {
        fs::write(src.join(format!("doc_{i:04}.txt")), &text).unwrap();
    });
    let sources = vec![src.to_string_lossy().into_owned()];
    let pack_order = Order::pack(&sources, &tmp.path.to_string_lossy()).unwrap();
    let zip_path = PathBuf::from(&pack_order.to);
    run_job(pack_order, &jobs);

    let mut samples = Vec::new();
    for run in 0..=runs {
        let out_dir = tmp.join(&format!("out_{run}"));
        fs::create_dir_all(&out_dir).unwrap();
        let order = Order::unpack_to(&zip_path.to_string_lossy(), &out_dir.to_string_lossy()).unwrap();
        let start = Instant::now();
        run_job(order, &jobs);
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        if run > 0 {
            samples.push(ms);
        }
        assert_eq!(files_in(&out_dir).len(), count);
        remove_tree_fast(&out_dir);
    }
    emit(name, label, "io", samples, detail);
}

#[test]
#[ignore]
fn extract_zip_500() {
    extract_small("extract_zip_500", "Extraer ZIP (500 archivos)", 500, 5, "500 archivos");
}

#[test]
#[ignore]
fn big_extract_10000() {
    extract_small("big_extract_10000", "Extraer ZIP (10.000 archivos)", 10_000, 3, "10.000 archivos de 6 KB");
}

/// Extrae el comprimido que se le diga, para compararse con otros programas:
/// `RASTRO_BENCH=C:\\cosas.7z cargo test --release extract_any -- --ignored --nocapture`
#[test]
#[ignore]
fn extract_any() {
    let Some(source) = std::env::var("RASTRO_BENCH").ok().filter(|p| Path::new(p).is_file()) else { return };
    let tmp = TempDir::new("unpack-any");
    let jobs = tmp.join("jobs");
    fs::create_dir_all(&jobs).unwrap();
    let mut samples = Vec::new();
    for run in 0..4 {
        let out = tmp.join(&format!("out_{run}"));
        fs::create_dir_all(&out).unwrap();
        let start = Instant::now();
        run_job(Order::unpack_to(&source, &out.to_string_lossy()).unwrap(), &jobs);
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
        let files = files_in(&out);
        println!("{} archivos, {} bytes", files.len(), files.iter().map(|f| f.metadata().unwrap().len()).sum::<u64>());
        // `RASTRO_SAME`: la carpeta de la que salió, para comprobar que es lo mismo.
        if let (0, Some(same)) = (run, std::env::var_os("RASTRO_SAME")) {
            let root = fs::read_dir(&out).unwrap().next().unwrap().unwrap().path();
            assert_eq!(files.len(), files_in(Path::new(&same)).len());
            for file in &files {
                let from = Path::new(&same).join(file.strip_prefix(&root).unwrap());
                assert!(fs::read(file).unwrap() == fs::read(&from).unwrap(), "{file:?}");
                let time = |p: &Path| p.metadata().unwrap().modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
                assert_eq!(time(file), time(&from), "{file:?}");
            }
            println!("todo igual");
        }
        fs::remove_dir_all(&out).unwrap();
    }
    emit("extract_any", "Extraer un comprimido", "io", samples, &source);
}

#[test]
#[ignore]
fn measure_sizes_1000() {
    let tmp = TempDir::new("measure-sizes");
    let payload = synthetic_bytes(2048, 9);
    for d in 0..10 {
        let sub = tmp.join(&format!("sub_{d:02}"));
        fs::create_dir_all(&sub).unwrap();
        for f in 0..100 {
            fs::write(sub.join(format!("f_{f:03}.dat")), &payload).unwrap();
        }
    }
    let dir = tmp.path.to_string_lossy().into_owned();
    let base_rows = folder::read(&dir, false).unwrap();

    bench("measure_sizes_1000", "Medir espacio (1.000 archivos)", "io", 1, 5, "10 carpetas, 1.000 archivos", || {
        let mut rows = base_rows.clone();
        let known = Known::default();
        let stop = AtomicBool::new(false);
        measure::sizes(&mut rows, true, &known, &stop, |_, _| {});
        assert!(rows.iter().all(|r| r.size.unwrap_or(0) > 0));
    });
}

#[test]
#[ignore]
fn measure_twins_200() {
    let tmp = TempDir::new("measure-twins");
    for i in 0..50 {
        let data = synthetic_bytes(32 << 10, i + 1);
        for copy in 0..4 {
            fs::write(tmp.join(&format!("g{i:02}_c{copy}.bin")), &data).unwrap();
        }
    }
    let dir = tmp.path.to_string_lossy().into_owned();
    bench("measure_twins_200", "Buscar duplicados (200 archivos)", "io", 1, 5, "50 grupos x 4 x 32 KB", || {
        let stop = AtomicBool::new(false);
        let mut found = 0usize;
        measure::twins(&dir, false, &stop, |rows, _| {
            found = rows.len();
        });
        assert_eq!(found, 200);
    });
}

#[test]
#[ignore]
fn picture_half_4k() {
    let width = 3840usize;
    let height = 2160usize;
    let pixels: Vec<u32> = (0..width * height)
        .map(|i| {
            let a = if i % 5 == 0 { 180u32 } else { 255u32 };
            (a << 24) | (((i * 13) as u32 & 0xFF) << 16) | (((i * 29) as u32 & 0xFF) << 8) | ((i * 7) as u32 & 0xFF)
        })
        .collect();
    let pic = Picture { width, height, pixels, original: (width as u32, height as u32) };

    bench("picture_half_4k", "Reducir y aplanar imagen 4K", "cpu", 1, 7, "3840x2160 -> 1920x1080", || {
        let mut small = pic.half();
        small.flatten(0x20_2020);
        assert_eq!(small.width, 1920);
        assert_eq!(small.height, 1080);
    });
}

#[test]
#[ignore]
fn iso_create_500() {
    let tmp = TempDir::new("iso-create");
    let src = tmp.join("carpeta");
    fs::create_dir_all(&src).unwrap();
    let payload = synthetic_bytes(4096, 13);
    write_many(&src, 500, |i| {
        fs::write(src.join(format!("archivo_{i:04}.bin")), &payload).unwrap();
    });
    let sources = vec![src.to_string_lossy().into_owned()];
    let mut samples = Vec::new();
    for run in 0..6 {
        let out_dir = tmp.join(&format!("out_{run}"));
        fs::create_dir_all(&out_dir).unwrap();
        let start = Instant::now();
        let iso = mount::create_iso(&sources, &out_dir.to_string_lossy()).unwrap();
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        assert!(Path::new(&iso).exists());
        if run > 0 {
            samples.push(ms);
        }
        let _ = fs::remove_dir_all(&out_dir);
    }
    emit("iso_create_500", "Crear imagen ISO (500 archivos)", "io", samples, "500 x 4 KB (ISO-9660 + Joliet)");
}

#[test]
#[ignore]
fn iso_mount_unmount() {
    let tmp = TempDir::new("iso-mount");
    let src = tmp.join("disco");
    fs::create_dir_all(&src).unwrap();
    let long = format!("Canción ñ {}.txt", "x".repeat(80));
    fs::write(src.join("hola.txt"), b"prueba de montaje de Rastro").unwrap();
    fs::write(src.join(&long), vec![7; 5000]).unwrap();
    let iso = mount::create_iso(&[src.to_string_lossy().into_owned()], &tmp.path.to_string_lossy()).unwrap();

    let mut mount_samples = Vec::new();
    let mut unmount_samples = Vec::new();
    for run in 0..4 {
        let t0 = Instant::now();
        let drive = mount::mount(&iso).unwrap();
        let m_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let inside = Path::new(&drive.expect("sin letra")).join("disco");
        assert_eq!(fs::read(inside.join("hola.txt")).unwrap(), b"prueba de montaje de Rastro");
        assert_eq!(fs::read(inside.join(&long)).unwrap(), vec![7; 5000]);

        let t1 = Instant::now();
        mount::unmount(&iso).unwrap();
        let u_ms = t1.elapsed().as_secs_f64() * 1000.0;

        if run > 0 {
            mount_samples.push(m_ms);
            unmount_samples.push(u_ms);
        }
    }
    emit("iso_mount", "Montar imagen ISO", "io", mount_samples, "virtdisk.dll nativo");
    emit("iso_unmount", "Desmontar imagen ISO", "io", unmount_samples, "virtdisk.dll nativo");
}

/// Borrar una carpeta como las de `node_modules`: Windows y Rastro, a la papelera y para siempre.
#[test]
#[ignore]
fn delete_tree_5000() {
    use crate::{shell, undo::{self, Step}};
    shell::start();
    let tmp = TempDir::new("delete-tree");
    let make = |name: &str| {
        let root = tmp.join(name);
        for d in 0..200 {
            fs::create_dir_all(root.join(format!("d{d:03}"))).unwrap();
        }
        write_many(&root, 5_000, |i| {
            let folder = root.join(format!("d{:03}", i / 25));
            fs::write(folder.join(format!("f{i}.js")), b"modulo de prueba").unwrap();
        });
        root
    };
    let text = |p: &Path| p.to_string_lossy().into_owned();
    let mut times: [Vec<f64>; 4] = Default::default();
    for run in 0..3 {
        for (at, times) in times.iter_mut().enumerate() {
            let root = make(&format!("borrar_{run}_{at}"));
            let paths = [text(&root)];
            let start = Instant::now();
            let steps = match at {
                0 => undo::recycle_by_windows(0, &paths).1,
                1 => trash::recycle(&paths).0,
                2 => {
                    undo::erase_by_windows(0, &paths);
                    vec![]
                }
                _ => {
                    assert_eq!(trash::wipe(0, &[copy::long(&paths[0])]), Some(vec![]));
                    vec![]
                }
            };
            times.push(start.elapsed().as_secs_f64() * 1000.0);
            assert!(!root.exists() && steps.len() == (at < 2) as usize);
            // Que no se quede nada en la papelera de la persona.
            if !steps.is_empty() {
                assert!(matches!(steps[0], Step::Restore { .. } | Step::Binned { .. }));
                assert_eq!(undo::undo(0, &steps), undo::Outcome::Done(0));
            }
            remove_tree_fast(&root);
        }
    }
    let names = [("recycle_windows", "Papelera con Windows"), ("recycle_rastro", "Papelera con Rastro"), ("erase_windows", "Borrar con Windows"), ("erase_rastro", "Borrar con Rastro")];
    for ((name, label), times) in names.into_iter().zip(times) {
        emit(&format!("delete_{name}_5000"), label, "io", times, "5.000 archivos en 200 carpetas");
    }
}
