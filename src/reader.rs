//! Proceso elevado: lee la MFT y el diario USN de cada disco NTFS y envía solo nombres.
//! No escribe en ningún disco ni recibe órdenes; termina cuando la aplicación se cierra.

use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    io::{self, BufWriter, Write},
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    ptr::{null, null_mut},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use windows_sys::Win32::{
    Foundation::ERROR_HANDLE_EOF,
    Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW, SECURITY_IDENTIFICATION},
    System::{
        IO::DeviceIoControl,
        Ioctl::{
            FSCTL_ENUM_USN_DATA, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL, MFT_ENUM_DATA_V0, READ_USN_JOURNAL_DATA_V0,
            USN_JOURNAL_DATA_V0, USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE, USN_REASON_RENAME_NEW_NAME,
        },
    },
};

use crate::wire::{self, Change, Message};

pub const PIPE_PREFIX: &str = r"\\.\pipe\rastro-";
const DRIVE_FIXED: u32 = 3;
const BUFFER: usize = 1 << 20;

type Out = Arc<Mutex<BufWriter<File>>>;

pub fn run(pipe: &str) -> i32 {
    if !pipe.starts_with(PIPE_PREFIX) {
        return 2;
    }
    // Identification: el otro extremo puede saber quiénes somos, pero no actuar como administrador.
    let Ok(file) = OpenOptions::new().write(true).security_qos_flags(SECURITY_IDENTIFICATION).open(pipe) else {
        return 3;
    };
    let out: Out = Arc::new(Mutex::new(BufWriter::new(file)));
    for root in ntfs_roots() {
        let out = out.clone();
        thread::spawn(move || follow(&root, &out));
    }
    while send(&out, &Message::Ping).is_ok() {
        thread::sleep(Duration::from_secs(1));
    }
    0
}

fn send(out: &Out, message: &Message) -> io::Result<()> {
    let mut out = out.lock().unwrap();
    wire::write(&mut *out, message)?;
    out.flush()
}

fn ntfs_roots() -> Vec<String> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:\\", (b'A' + i) as char))
        .filter(|root| {
            let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
            let mut fs = [0u16; 16];
            unsafe {
                GetDriveTypeW(wide.as_ptr()) == DRIVE_FIXED
                    && GetVolumeInformationW(wide.as_ptr(), null_mut(), 0, null_mut(), null_mut(), null_mut(), fs.as_mut_ptr(), 16) != 0
                    && String::from_utf16_lossy(&fs).trim_end_matches('\0') == "NTFS"
            }
        })
        .collect()
}

/// Lee el volumen y sigue sus cambios. Si el diario se pierde, vuelve a leerlo entero.
fn follow(root: &str, out: &Out) {
    loop {
        match read_volume(root, out) {
            Ok(Some((volume, journal))) => {
                let _ = watch(root, &volume, journal, out);
            }
            Ok(None) => return,
            Err(_) => {
                if send(out, &Message::Failed { root: root.into() }).is_err() {
                    return;
                }
            }
        }
        thread::sleep(Duration::from_secs(10));
    }
}

fn control<I, O>(volume: &File, code: u32, input: Option<&I>, output: *mut O, size: usize) -> io::Result<usize> {
    let mut got = 0;
    let (ptr, len) = input.map_or((null(), 0), |i| (i as *const I as *const c_void, size_of::<I>() as u32));
    let ok = unsafe { DeviceIoControl(volume.as_raw_handle(), code, ptr, len, output.cast(), size as u32, &mut got, null_mut()) };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(got as usize) }
}

fn read_volume(root: &str, out: &Out) -> io::Result<Option<(File, USN_JOURNAL_DATA_V0)>> {
    let volume = OpenOptions::new().read(true).share_mode(7).open(format!(r"\\.\{}", &root[..2]))?;
    let mut journal: USN_JOURNAL_DATA_V0 = unsafe { std::mem::zeroed() };
    // Se anota la posición del diario antes de leer: lo que cambie durante la lectura se aplicará después.
    let live = control::<(), _>(&volume, FSCTL_QUERY_USN_JOURNAL, None, &mut journal, size_of::<USN_JOURNAL_DATA_V0>()).is_ok();
    send(out, &Message::Volume { root: root.into() })?;
    let mut buffer = vec![0u64; BUFFER / 8];
    let mut ask = MFT_ENUM_DATA_V0 { StartFileReferenceNumber: 0, LowUsn: 0, HighUsn: i64::MAX };
    loop {
        let got = match control(&volume, FSCTL_ENUM_USN_DATA, Some(&ask), buffer.as_mut_ptr(), BUFFER) {
            Ok(got) => got,
            Err(e) if e.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) => break,
            Err(e) => return Err(e),
        };
        let (next, records) = parse(bytes(&buffer, got), false);
        send(out, &Message::Changes { root: root.into(), records })?;
        if next <= ask.StartFileReferenceNumber {
            break;
        }
        ask.StartFileReferenceNumber = next;
    }
    send(out, &Message::Ready { root: root.into(), live })?;
    Ok(live.then_some((volume, journal)))
}

fn watch(root: &str, volume: &File, journal: USN_JOURNAL_DATA_V0, out: &Out) -> io::Result<()> {
    let mut buffer = vec![0u64; BUFFER / 8];
    let mut ask = READ_USN_JOURNAL_DATA_V0 {
        StartUsn: journal.NextUsn,
        ReasonMask: USN_REASON_FILE_CREATE | USN_REASON_FILE_DELETE | USN_REASON_RENAME_NEW_NAME,
        ReturnOnlyOnClose: 0,
        Timeout: 0,
        BytesToWaitFor: 1,
        UsnJournalID: journal.UsnJournalID,
    };
    loop {
        let got = control(volume, FSCTL_READ_USN_JOURNAL, Some(&ask), buffer.as_mut_ptr(), BUFFER)?;
        let (next, records) = parse(bytes(&buffer, got), true);
        ask.StartUsn = next as i64;
        if !records.is_empty() {
            send(out, &Message::Changes { root: root.into(), records })?;
        }
    }
}

fn bytes(buffer: &[u64], len: usize) -> &[u8] {
    let all = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), size_of_val(buffer)) };
    &all[..len.min(all.len())]
}

/// Interpreta la respuesta: 8 bytes con la posición siguiente y después registros USN v2.
fn parse(data: &[u8], journal: bool) -> (u64, Vec<Change>) {
    let u16_at = |d: &[u8], i: usize| u16::from_le_bytes(d[i..i + 2].try_into().unwrap()) as usize;
    let u32_at = |d: &[u8], i: usize| u32::from_le_bytes(d[i..i + 4].try_into().unwrap());
    let u64_at = |d: &[u8], i: usize| u64::from_le_bytes(d[i..i + 8].try_into().unwrap());
    if data.len() < 8 {
        return (0, Vec::new());
    }
    let (next, mut rest, mut out) = (u64_at(data, 0), &data[8..], Vec::new());
    while rest.len() >= 60 {
        let len = u32_at(rest, 0) as usize;
        if len < 60 || len > rest.len() {
            break;
        }
        let (record, tail) = rest.split_at(len);
        rest = tail;
        let (id, reason) = (u64_at(record, 8), u32_at(record, 40));
        if u16_at(record, 4) != 2 {
            continue;
        }
        if journal && reason & USN_REASON_FILE_DELETE != 0 {
            out.push(Change::Remove { id });
            continue;
        }
        let (size, from) = (u16_at(record, 56), u16_at(record, 58));
        let Some(raw) = record.get(from..from + size) else { continue };
        let wide = raw.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]]));
        let name: String = char::decode_utf16(wide).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect();
        out.push(Change::Upsert { id, parent: u64_at(record, 16), dir: u32_at(record, 52) & FILE_ATTRIBUTE_DIRECTORY != 0, name });
    }
    (next, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: u64, reason: u32, attributes: u32, name: &str) -> Vec<u8> {
        let name: Vec<u8> = name.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let len = (60 + name.len()).next_multiple_of(8);
        let mut r = vec![0; len];
        r[0..4].copy_from_slice(&(len as u32).to_le_bytes());
        r[4] = 2;
        r[8..16].copy_from_slice(&id.to_le_bytes());
        r[16..24].copy_from_slice(&5u64.to_le_bytes());
        r[40..44].copy_from_slice(&reason.to_le_bytes());
        r[52..56].copy_from_slice(&attributes.to_le_bytes());
        r[56..58].copy_from_slice(&(name.len() as u16).to_le_bytes());
        r[58] = 60;
        r[60..60 + name.len()].copy_from_slice(&name);
        r
    }

    #[test]
    fn parses_records_and_stops_at_damaged_ones() {
        let mut data = 77u64.to_le_bytes().to_vec();
        data.extend(record(1, USN_REASON_FILE_CREATE, FILE_ATTRIBUTE_DIRECTORY, "Año"));
        data.extend(record(2, USN_REASON_FILE_DELETE, 0, "x.txt"));
        data.extend([200, 0, 0, 0].iter().chain(&[0; 60]));
        let dir = Change::Upsert { id: 1, parent: 5, dir: true, name: "Año".into() };
        assert_eq!(parse(&data, true), (77, vec![dir, Change::Remove { id: 2 }]));
        assert_eq!(parse(&data, false).1.len(), 2);
        assert_eq!(parse(&[], true), (0, vec![]));
    }

    #[test]
    fn refuses_to_write_anywhere_but_its_own_pipe() {
        assert_eq!(run(r"C:\Windows\algo.txt"), 2);
    }

    #[test]
    fn finds_the_system_drive() {
        assert!(ntfs_roots().contains(&"C:\\".to_string()));
    }
}
