//! Llena el índice: con el lector elevado o, sin permiso, recorriendo la carpeta personal.

use std::{
    fs::File,
    io::{self, BufReader},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    ptr::{null, null_mut},
    sync::RwLock,
    thread,
    time::Duration,
};

use rayon::prelude::*;
use windows_sys::Win32::{
    Foundation::{ERROR_CANCELLED, ERROR_PIPE_CONNECTED, GetLastError, INVALID_HANDLE_VALUE, WAIT_TIMEOUT},
    Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, PIPE_ACCESS_INBOUND},
    System::{
        Pipes::{
            ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_NOWAIT, PIPE_REJECT_REMOTE_CLIENTS, PIPE_WAIT,
            SetNamedPipeHandleState,
        },
        Threading::{GetProcessId, WaitForSingleObject},
    },
    UI::{
        Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW},
        WindowsAndMessaging::SW_HIDE,
    },
};

use crate::{
    index::Index,
    reader::PIPE_PREFIX,
    wire::{self, Change, Message},
};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Arranca el lector elevado. Devuelve `None` si la persona rechaza el permiso.
pub fn launch_reader() -> io::Result<Option<File>> {
    launch(false, |name| format!("--indexer {name}"))
}

/// Una tubería con un nombre que nadie puede adivinar.
pub fn door(both: bool) -> io::Result<(String, File)> {
    let mut random = [0u8; 16];
    random[..8].copy_from_slice(&std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), 1).to_le_bytes());
    random[8..].copy_from_slice(&std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), 2).to_le_bytes());
    let name = format!("{PIPE_PREFIX}{:032x}", u128::from_le_bytes(random));
    let pipe = unsafe {
        CreateNamedPipeW(
            wide(&name).as_ptr(),
            if both { PIPE_ACCESS_DUPLEX } else { PIPE_ACCESS_INBOUND } | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            0,
            1 << 20,
            0,
            null(),
        )
    };
    if pipe == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    Ok((name, unsafe { File::from_raw_handle(pipe) }))
}

/// Ya hay alguien al otro lado: desde ahora se espera a lo que diga.
pub fn wait_for_data(pipe: &File) -> io::Result<()> {
    let mode = PIPE_WAIT;
    if unsafe { SetNamedPipeHandleState(pipe.as_raw_handle(), &mode, null(), null()) } == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Arranca este mismo programa elevado, unido por una tubería. `both`: también se le puede preguntar.
pub fn launch(both: bool, parameters: impl FnOnce(&str) -> String) -> io::Result<Option<File>> {
    let (name, pipe) = door(both)?;
    let exe = std::env::current_exe()?;
    let (verb, file, args) = (wide("runas"), wide(&exe.to_string_lossy()), wide(&parameters(&name)));
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = args.as_ptr();
    info.nShow = SW_HIDE;
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(ERROR_CANCELLED as i32) { Ok(None) } else { Err(error) };
    }
    let process = unsafe { OwnedHandle::from_raw_handle(info.hProcess) };

    // Espera al lector sin quedarse colgada si este muere antes de conectar.
    while unsafe { ConnectNamedPipe(pipe.as_raw_handle(), null_mut()) } == 0 && unsafe { GetLastError() } != ERROR_PIPE_CONNECTED {
        if unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } != WAIT_TIMEOUT {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        thread::sleep(Duration::from_millis(20));
    }
    let mut client = 0;
    let trusted = unsafe {
        GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut client) != 0 && client == GetProcessId(process.as_raw_handle())
    };
    if !trusted {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    wait_for_data(&pipe)?;
    Ok(Some(pipe))
}

/// Aplica lo que envía el lector hasta que se corta. `notify` recibe cada mensaje ya aplicado.
pub fn receive(from: impl io::Read, index: &RwLock<Index>, mut notify: impl FnMut(&Message)) -> io::Error {
    let mut from = BufReader::with_capacity(1 << 20, from);
    loop {
        let message = match wire::read(&mut from) {
            Ok(message) => message,
            Err(error) => return error,
        };
        match &message {
            Message::Volume { root } => {
                index.write().unwrap().open_volume(root);
            }
            Message::Changes { root, records } => index.write().unwrap().apply(root, records),
            _ => {}
        }
        notify(&message);
    }
}

/// Recorre una carpeta con los permisos normales. No entra en enlaces ni uniones.
pub fn walk(root: &Path, index: &RwLock<Index>) {
    let text = format!("{}\\", root.to_string_lossy().trim_end_matches('\\'));
    index.write().unwrap().open_volume(&text);
    let next = std::sync::atomic::AtomicU64::new(100);
    let mut level = vec![(root.to_path_buf(), 5u64)];
    // Aparte de los hilos que buscan: así se puede buscar mientras se lee.
    let hands = rayon::ThreadPoolBuilder::new().num_threads(rayon::current_num_threads().div_ceil(2)).build().unwrap();
    while !level.is_empty() {
        let look = |(folder, parent): &(std::path::PathBuf, u64)| {
            let (mut records, mut below) = (Vec::new(), Vec::new());
            for item in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                let Ok(kind) = item.file_type() else { continue };
                let id = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let name = item.file_name().to_string_lossy().into_owned();
                if kind.is_dir() {
                    below.push((item.path(), id));
                }
                records.push(Change::Upsert { id, parent: *parent, dir: kind.is_dir(), name });
            }
            (records, below)
        };
        let read: Vec<_> = hands.install(|| level.par_iter().map(look).collect());
        // Fuera de rayon: una búsqueda tiene el índice mientras espera a esos mismos hilos.
        level = Vec::new();
        for (records, below) in read {
            index.write().unwrap().apply(&text, &records);
            level.extend(below);
        }
    }
}

impl Index {
    pub fn apply(&mut self, root: &str, records: &[Change]) {
        let Some(volume) = self.volume(root) else { return };
        for record in records {
            match record {
                Change::Upsert { id, parent, dir, name } => self.upsert(volume, *id, *parent, *dir, name),
                Change::Remove { id } => self.remove(volume, *id),
            }
        }
        self.compact_if_needed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_and_search_real_files() {
        let index = RwLock::new(Index::default());
        walk(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "\\src")), &index);
        let found = index.read().unwrap().search("feed.rs", 5);
        assert_eq!(found.total, 1);
        assert!(Path::new(&(found.hits[0].folder.clone() + &found.hits[0].name)).exists());
    }

    #[test]
    fn stream_updates_the_index() {
        let up = |id, name: &str| Change::Upsert { id, parent: 5, dir: false, name: name.into() };
        let mut bytes = Vec::new();
        for m in [
            Message::Volume { root: "C:\\".into() },
            Message::Changes { root: "C:\\".into(), records: vec![up(9, "a.txt"), up(10, "b.txt")] },
            Message::Changes { root: "C:\\".into(), records: vec![Change::Remove { id: 9 }] },
        ] {
            wire::write(&mut bytes, &m).unwrap();
        }
        let index = RwLock::new(Index::default());
        let mut seen = 0;
        receive(&bytes[..], &index, |_| seen += 1);
        assert_eq!((seen, index.read().unwrap().len()), (3, 1));
    }

    /// Medición con archivos reales: `RASTRO_BENCH=C:\\Users cargo test --release bench -- --ignored --nocapture`
    #[test]
    #[ignore = "medición manual"]
    fn bench() {
        let root = std::env::var("RASTRO_BENCH").unwrap();
        let index = RwLock::new(Index::default());
        let start = std::time::Instant::now();
        walk(Path::new(&root), &index);
        println!("{} entradas recorridas en {:?}", index.read().unwrap().len(), start.elapsed());
        for q in ["a", "e", "readme", "package json", "informe final", ".pdf", "zzzzqqq"] {
            let index = index.read().unwrap();
            let start = std::time::Instant::now();
            let found = index.search(q, 100);
            println!("{q:15} {:>8} resultados  {:?}", found.total, start.elapsed());
        }
    }
}
