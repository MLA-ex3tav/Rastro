//! Copiar y extraer con Rastro y con Windows, para la web. No va en el programa: `bench/src/tasks.rs` lo añade a una copia
//! de cada versión publicada, y así se mide el mismo código que usa la gente.
//!   rastro.exe --versus rastro|windows TAREA CARPETA VECES

use std::{
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

use windows::{
    Win32::{
        System::Com::{CLSCTX_ALL, CoCreateInstance},
        UI::Shell::*,
    },
    core::HSTRING,
};

use crate::copy::{Job, Order, Phase};

fn item(path: &Path) -> IShellItem {
    unsafe { SHCreateItemFromParsingName(&HSTRING::from(path), None).unwrap() }
}

/// Lo mismo que hace el Explorador, sin su ventana de progreso.
fn windows_copies(from: &Path, to: &Path) {
    unsafe {
        let work: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).unwrap();
        work.SetOperationFlags(FOF_NO_UI).unwrap();
        work.CopyItem(&item(from), &item(to), None, None).unwrap();
        work.PerformOperations().unwrap();
        assert!(!work.GetAnyOperationsAborted().unwrap().as_bool(), "Windows no lo ha hecho entero");
    }
}

fn rastro_does(order: Order, jobs: &Path) {
    order.save(jobs).unwrap();
    let job = Job::new(order, jobs.to_path_buf());
    job.run();
    assert_eq!(*job.phase.lock().unwrap(), Phase::Done);
    assert!(job.failures.lock().unwrap().is_empty());
}

fn count(folder: &Path) -> usize {
    fs::read_dir(folder).unwrap().flatten().map(|e| if e.path().is_dir() { count(&e.path()) } else { 1 }).sum()
}

pub fn run(who: &str, task: &str, base: &str, times: usize) {
    crate::shell::start();
    let (base, ours) = (PathBuf::from(base), who == "rastro");
    let from = base.join(match task { "large" => "grande.bin", "small" => "pequeños", _ => "carpeta.zip" });
    let files = match task { "large" => 1, "small" => 1000, _ => 500 };
    let mut out = Vec::new();
    // La primera no cuenta: el Explorador ya está en marcha cuando se le pide algo.
    for turn in 0..=times {
        let to = base.join(format!("salida-{}-{turn}", std::process::id()));
        let jobs = to.with_extension("encargos");
        fs::create_dir_all(&to).unwrap();
        fs::create_dir_all(&jobs).unwrap();
        let (source, target) = (from.to_string_lossy().into_owned(), to.to_string_lossy().into_owned());
        let start = Instant::now();
        match (task, ours) {
            ("large" | "small", true) => rastro_does(Order::new(&target, &[source], false, false).unwrap(), &jobs),
            ("unpack", true) => rastro_does(Order::unpack_to(&source, &target).unwrap(), &jobs),
            ("large" | "small", false) => windows_copies(&from, &to),
            _ => windows_copies(&from.join("carpeta"), &to),
        }
        let time = start.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(count(&to), files);
        if turn > 0 {
            out.push(format!("{time:.1}"));
        }
        fs::remove_dir_all(&to).unwrap();
        fs::remove_dir_all(&jobs).unwrap();
    }
    println!("[{}]", out.join(","));
}
