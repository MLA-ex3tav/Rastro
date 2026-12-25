//! Imágenes de disco (ISO, IMG, VHD, VHDX): montar, desmontar, expulsar unidades y crear ISO (ISO-9660 + Joliet).

use std::{
    ffi::c_void,
    fs::{self, File},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    thread,
    time::Duration,
};

use windows::{
    Win32::{
        Foundation::HWND as WinHwnd,
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        UI::Shell::{FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog, SIGDN_FILESYSPATH},
    },
    core::HSTRING,
};
use windows_sys::{
    Win32::{
        Foundation::{CloseHandle, ERROR_SUCCESS, GENERIC_READ, GENERIC_WRITE, HANDLE, HWND, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{
            CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW, GetLogicalDrives, OPEN_EXISTING, QueryDosDeviceW,
        },
        System::{
            IO::DeviceIoControl,
            LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        },
    },
    s, w,
};

use crate::{copy, folder::wide};

const VIRTUAL_DISK_ACCESS_ATTACH_RO: u32 = 0x0001_0000;
const VIRTUAL_DISK_ACCESS_ATTACH_RW: u32 = 0x0002_0000;
const VIRTUAL_DISK_ACCESS_DETACH: u32 = 0x0004_0000;
const VIRTUAL_DISK_ACCESS_GET_INFO: u32 = 0x0008_0000;
const ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY: u32 = 0x0000_0001;
const ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME: u32 = 0x0000_0004;

const FSCTL_LOCK_VOLUME: u32 = 0x0009_0018;
const FSCTL_DISMOUNT_VOLUME: u32 = 0x0009_0020;
const IOCTL_STORAGE_MEDIA_REMOVAL: u32 = 0x002D_4804;
const IOCTL_STORAGE_EJECT_MEDIA: u32 = 0x002D_4808;

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_CDROM: u32 = 5;

#[repr(C)]
#[derive(Clone, Copy)]
struct VirtualStorageType {
    device_id: u32,
    vendor_id: [u8; 16],
}

type OpenVirtualDiskFn = unsafe extern "system" fn(*const VirtualStorageType, *const u16, u32, u32, *const c_void, *mut HANDLE) -> u32;
type AttachVirtualDiskFn = unsafe extern "system" fn(HANDLE, *const c_void, u32, u32, *const c_void, *const c_void) -> u32;
type DetachVirtualDiskFn = unsafe extern "system" fn(HANDLE, u32, u32) -> u32;
type GetVirtualDiskPhysicalPathFn = unsafe extern "system" fn(HANDLE, *mut u32, *mut u16) -> u32;

struct VirtDisk {
    open: OpenVirtualDiskFn,
    attach: AttachVirtualDiskFn,
    detach: DetachVirtualDiskFn,
    physical_path: GetVirtualDiskPhysicalPathFn,
}

impl VirtDisk {
    fn load() -> Result<Self, &'static str> {
        unsafe {
            let lib = LoadLibraryExW(w!("virtdisk.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if lib.is_null() {
                return Err(t!("Windows no tiene disponible el soporte de discos virtuales", "Virtual disk support isn't available in this Windows"));
            }
            let get = |name: *const u8| GetProcAddress(lib, name).ok_or(t!("No se encontró la función de discos virtuales", "The virtual disk function wasn't found"));
            Ok(Self {
                open: std::mem::transmute(get(s!("OpenVirtualDisk"))?),
                attach: std::mem::transmute(get(s!("AttachVirtualDisk"))?),
                detach: std::mem::transmute(get(s!("DetachVirtualDisk"))?),
                physical_path: std::mem::transmute(get(s!("GetVirtualDiskPhysicalPath"))?),
            })
        }
    }

    fn open_handle(&self, path: &str, access: u32) -> Result<HANDLE, u32> {
        let storage = VirtualStorageType { device_id: 0, vendor_id: [0; 16] };
        let path_w = wide(path);
        let mut handle: HANDLE = INVALID_HANDLE_VALUE;
        let code = unsafe { (self.open)(&storage, path_w.as_ptr(), access, 0, null(), &mut handle) };
        if code == ERROR_SUCCESS { Ok(handle) } else { Err(code) }
    }
}

struct OwnedHandle(HANDLE);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe { CloseHandle(self.0) };
        }
    }
}

/// Formatos de imagen de disco que Windows puede montar como unidad virtual.
pub fn is_mountable(extension: &str) -> bool {
    matches!(extension, "iso" | "img" | "vhd" | "vhdx")
}

/// Comprueba si una imagen de disco está montada actualmente.
pub fn is_mounted(path: &str) -> bool {
    let Ok(api) = VirtDisk::load() else { return false };
    let Ok(handle) = api.open_handle(path, VIRTUAL_DISK_ACCESS_GET_INFO) else { return false };
    let _guard = OwnedHandle(handle);
    let mut size = 512u32;
    let mut buf = [0u16; 256];
    unsafe { (api.physical_path)(handle, &mut size, buf.as_mut_ptr()) == ERROR_SUCCESS }
}

/// Monta un ISO, IMG, VHD o VHDX y devuelve la letra de unidad nueva (ej. `E:\`), si apareció.
pub fn mount(path: &str) -> Result<Option<String>, &'static str> {
    let api = VirtDisk::load()?;
    let ext = Path::new(path).extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let read_only = matches!(ext.as_str(), "iso" | "img");
    let before = unsafe { GetLogicalDrives() };

    let (handle, attach_flags) = if read_only {
        let h = api.open_handle(path, VIRTUAL_DISK_ACCESS_ATTACH_RO | VIRTUAL_DISK_ACCESS_GET_INFO).map_err(|_| t!("No se pudo abrir la imagen de disco", "Couldn't open the disk image"))?;
        (h, ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY | ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME)
    } else {
        // VHD/VHDX: intenta lectura/escritura y, si falta permiso, solo lectura.
        match api.open_handle(path, VIRTUAL_DISK_ACCESS_ATTACH_RW | VIRTUAL_DISK_ACCESS_GET_INFO) {
            Ok(h) => (h, ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME),
            Err(_) => {
                let h = api
                    .open_handle(path, VIRTUAL_DISK_ACCESS_ATTACH_RO | VIRTUAL_DISK_ACCESS_GET_INFO)
                    .map_err(|_| t!("No se pudo abrir la imagen de disco", "Couldn't open the disk image"))?;
                (h, ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY | ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME)
            }
        }
    };
    let _guard = OwnedHandle(handle);
    let code = unsafe { (api.attach)(handle, null(), attach_flags, 0, null(), null()) };
    if code != ERROR_SUCCESS {
        // Si ya estaba montada o necesita solo lectura, intentamos con solo lectura si no lo era.
        if !read_only && attach_flags & ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY == 0 {
            let code_ro = unsafe { (api.attach)(handle, null(), ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY | ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME, 0, null(), null()) };
            if code_ro != ERROR_SUCCESS {
                return Err(t!("No se pudo montar la imagen (puede requerir permisos de administrador o estar dañada)", "Couldn't mount the image (it may need administrator permission or be damaged)"));
            }
        } else {
            return Err(t!("No se pudo montar la imagen (puede que ya esté montada o dañada)", "Couldn't mount the image (it may be already mounted or damaged)"));
        }
    }

    // Qué lector le ha tocado: el que se acaba de desmontar conserva su letra un momento, y con «una letra nueva» no bastaba.
    let mut name = [0u16; 256];
    let mut size = size_of_val(&name) as u32;
    let known = unsafe { (api.physical_path)(handle, &mut size, name.as_mut_ptr()) } == ERROR_SUCCESS;
    let reader = known.then(|| text(&name)).and_then(|n| n.to_lowercase().strip_prefix(r"\\.\cdrom").map(|n| format!(r"\device\cdrom{n}")));
    // Windows no asigna la letra hasta que se suelta la imagen.
    drop(_guard);

    // Hasta 5 s, mirando cada 5 ms.
    for _ in 0..1000 {
        let now = unsafe { GetLogicalDrives() };
        let is_it = |letter: &u8| match &reader {
            Some(reader) => now & (1 << letter) != 0 && device_of(*letter).is_some_and(|d| d == *reader),
            None => now & !before & (1 << letter) != 0,
        };
        if let Some(letter) = (0..26u8).find(is_it) {
            return Ok(Some(format!("{}:\\", (b'A' + letter) as char)));
        }
        thread::sleep(Duration::from_millis(5));
    }
    Ok(None)
}

fn text(units: &[u16]) -> String {
    String::from_utf16_lossy(&units[..units.iter().position(|u| *u == 0).unwrap_or(units.len())])
}

/// El dispositivo que hay detrás de una letra, en minúsculas.
fn device_of(letter: u8) -> Option<String> {
    let mut name = [0u16; 256];
    let found = unsafe { QueryDosDeviceW(wide(&format!("{}:", (b'A' + letter) as char)).as_ptr(), name.as_mut_ptr(), name.len() as u32) };
    (found != 0).then(|| text(&name).to_lowercase())
}

/// Desmonta un archivo ISO, IMG, VHD o VHDX previamente montado.
pub fn unmount(path: &str) -> Result<(), &'static str> {
    let api = VirtDisk::load()?;
    let handle = api.open_handle(path, VIRTUAL_DISK_ACCESS_DETACH).map_err(|_| t!("No se pudo abrir la imagen para desmontarla", "Couldn't open the image to unmount it"))?;
    let _guard = OwnedHandle(handle);
    let code = unsafe { (api.detach)(handle, 0, 0) };
    if code == ERROR_SUCCESS { Ok(()) } else { Err(t!("No se pudo desmontar la imagen: cierra los archivos abiertos desde ella", "Couldn't unmount the image: close any files opened from it")) }
}

/// Unidades que se pueden expulsar: CD/DVD, ISOs montados y memorias extraíbles.
pub fn can_eject(root: &str) -> bool {
    let bytes = root.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return false;
    }
    let kind = unsafe { GetDriveTypeW(wide(&format!("{}:\\", bytes[0] as char)).as_ptr()) };
    matches!(kind, DRIVE_CDROM | DRIVE_REMOVABLE)
}

/// Expulsa una unidad (ISO montado, CD/DVD o USB).
pub fn eject(root: &str) -> Result<(), &'static str> {
    let letter = root.as_bytes().first().copied().filter(u8::is_ascii_alphabetic).ok_or(t!("Unidad no válida", "Invalid drive"))? as char;
    let dev = wide(&format!(r"\\.\{letter}:"));
    let handle = unsafe {
        let h = CreateFileW(dev.as_ptr(), GENERIC_READ | GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut());
        if h != INVALID_HANDLE_VALUE {
            h
        } else {
            CreateFileW(dev.as_ptr(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut())
        }
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(t!("No se pudo acceder a la unidad para expulsarla", "Couldn't access the drive to eject it"));
    }
    let _guard = OwnedHandle(handle);
    let mut returned = 0u32;
    unsafe {
        let _ = DeviceIoControl(handle, FSCTL_LOCK_VOLUME, null(), 0, null_mut(), 0, &mut returned, null_mut());
        let _ = DeviceIoControl(handle, FSCTL_DISMOUNT_VOLUME, null(), 0, null_mut(), 0, &mut returned, null_mut());
        let allow = 0u8;
        let _ = DeviceIoControl(handle, IOCTL_STORAGE_MEDIA_REMOVAL, (&raw const allow).cast(), 1, null_mut(), 0, &mut returned, null_mut());
        if DeviceIoControl(handle, IOCTL_STORAGE_EJECT_MEDIA, null(), 0, null_mut(), 0, &mut returned, null_mut()) == 0 {
            return Err(t!("No se pudo expulsar la unidad (puede tener archivos en uso)", "Couldn't eject the drive (it may have files in use)"));
        }
    }
    Ok(())
}

/// Diálogo nativo de Windows para elegir una carpeta de destino (ej. «Extraer en…»).
pub fn pick_folder(owner: HWND, title: &str) -> Option<String> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
        dialog.SetTitle(&HSTRING::from(title)).ok()?;
        dialog.Show(Some(WinHwnd(owner))).ok()?;
        let item = dialog.GetResult().ok()?;
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = raw.to_string().ok()?;
        windows::Win32::System::Com::CoTaskMemFree(Some(raw.0.cast()));
        Some(path)
    }
}

// ---------------------------------------------------------------------------
// Creador nativo de imágenes ISO-9660 + Joliet (UCS-2BE, nombres largos Unicode)
// ---------------------------------------------------------------------------

const SECTOR: usize = 2048;

struct IsoDir {
    name: String,
    iso_name: String,
    parent: usize,
    children: Vec<usize>,
    files: Vec<IsoFile>,
    pvd_lba: u32,
    pvd_len: u32,
    svd_lba: u32,
    svd_len: u32,
}

struct IsoFile {
    src: PathBuf,
    name: String,
    iso_name: String,
    size: u32,
    lba: u32,
}

fn sanitize_iso_name(name: &str, is_dir: bool, idx: usize) -> String {
    let clean = |s: &str, max: usize| -> String {
        s.chars()
            .filter_map(|c| {
                let u = c.to_ascii_uppercase();
                if u.is_ascii_alphanumeric() || u == '_' { Some(u) } else if c == ' ' || c == '-' { Some('_') } else { None }
            })
            .take(max)
            .collect()
    };
    if is_dir {
        let base = clean(name, 24);
        if base.is_empty() { format!("DIR_{idx}") } else { base }
    } else {
        let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
        let s = clean(stem, 20);
        let e = clean(ext, 6);
        let s = if s.is_empty() { format!("F_{idx}") } else { s };
        if e.is_empty() { format!("{s};1") } else { format!("{s}.{e};1") }
    }
}

/// Joliet promete 64 caracteres, pero Windows lee hasta 110. Con más no se corta: dos nombres podrían quedar iguales.
const LONGEST: usize = 103;

fn joliet_name(name: &str, is_dir: bool) -> Vec<u8> {
    let full = if is_dir { name.to_owned() } else { format!("{name};1") };
    let mut out = Vec::with_capacity(full.len() * 2);
    for unit in full.encode_utf16() {
        out.extend_from_slice(&unit.to_be_bytes());
    }
    out
}

fn write_both_u16(buf: &mut [u8], val: u16) {
    buf[0..2].copy_from_slice(&val.to_le_bytes());
    buf[2..4].copy_from_slice(&val.to_be_bytes());
}

fn write_both_u32(buf: &mut [u8], val: u32) {
    buf[0..4].copy_from_slice(&val.to_le_bytes());
    buf[4..8].copy_from_slice(&val.to_be_bytes());
}

fn dir_record(lba: u32, size: u32, is_dir: bool, id: &[u8]) -> Vec<u8> {
    let mut len = 33 + id.len();
    if len % 2 == 1 {
        len += 1;
    }
    let mut rec = vec![0u8; len];
    rec[0] = len as u8;
    write_both_u32(&mut rec[2..10], lba);
    write_both_u32(&mut rec[10..18], size);
    // Fecha fija válida (2026-01-01 00:00:00 UTC).
    rec[18..25].copy_from_slice(&[126, 1, 1, 0, 0, 0, 0]);
    rec[25] = if is_dir { 2 } else { 0 };
    write_both_u16(&mut rec[28..32], 1);
    rec[32] = id.len() as u8;
    rec[33..33 + id.len()].copy_from_slice(id);
    rec
}

fn pack_records(records: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for rec in records {
        let used = out.len() % SECTOR;
        if used + rec.len() > SECTOR {
            out.resize(out.len() + (SECTOR - used), 0);
        }
        out.extend_from_slice(rec);
    }
    if out.is_empty() {
        out.resize(SECTOR, 0);
    } else if out.len() % SECTOR != 0 {
        out.resize(out.len().next_multiple_of(SECTOR), 0);
    }
    out
}

fn build_dir_bytes(dirs: &[IsoDir], idx: usize, joliet: bool) -> Vec<u8> {
    let d = &dirs[idx];
    let p = &dirs[d.parent];
    let (self_lba, self_len, par_lba, par_len) = if joliet {
        (d.svd_lba, d.svd_len, p.svd_lba, p.svd_len)
    } else {
        (d.pvd_lba, d.pvd_len, p.pvd_lba, p.pvd_len)
    };
    let mut recs = Vec::with_capacity(2 + d.children.len() + d.files.len());
    recs.push(dir_record(self_lba, self_len, true, &[0]));
    recs.push(dir_record(par_lba, par_len, true, &[1]));
    for &c in &d.children {
        let child = &dirs[c];
        let (clba, clen) = if joliet { (child.svd_lba, child.svd_len) } else { (child.pvd_lba, child.pvd_len) };
        let id = if joliet { joliet_name(&child.name, true) } else { child.iso_name.as_bytes().to_vec() };
        recs.push(dir_record(clba, clen, true, &id));
    }
    for f in &d.files {
        let id = if joliet { joliet_name(&f.name, false) } else { f.iso_name.as_bytes().to_vec() };
        recs.push(dir_record(f.lba, f.size, false, &id));
    }
    pack_records(&recs)
}

fn build_path_table(dirs: &[IsoDir], joliet: bool, big_endian: bool) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, d) in dirs.iter().enumerate() {
        let id = if i == 0 {
            vec![0u8]
        } else if joliet {
            joliet_name(&d.name, true)
        } else {
            d.iso_name.as_bytes().to_vec()
        };
        let lba = if joliet { d.svd_lba } else { d.pvd_lba };
        let parent = (d.parent + 1) as u16;
        out.push(id.len() as u8);
        out.push(0);
        if big_endian {
            out.extend_from_slice(&lba.to_be_bytes());
            out.extend_from_slice(&parent.to_be_bytes());
        } else {
            out.extend_from_slice(&lba.to_le_bytes());
            out.extend_from_slice(&parent.to_le_bytes());
        }
        out.extend_from_slice(&id);
        if id.len() % 2 == 1 {
            out.push(0);
        }
    }
    out
}

fn collect_tree(dirs: &mut Vec<IsoDir>, parent_idx: usize, path: &Path) -> Result<(), &'static str> {
    let meta = fs::metadata(path).map_err(|_| t!("No se pudo leer uno de los archivos elegidos", "Couldn't read one of the selected files"))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| t!("Archivo", "File").into());
    if name.encode_utf16().count() + 2 > LONGEST {
        return Err(t!("Hay un nombre demasiado largo para una imagen ISO: el máximo son 100 letras", "A name is too long for an ISO image: the limit is 100 characters"));
    }
    if meta.is_dir() {
        let idx = dirs.len();
        let iso_name = sanitize_iso_name(&name, true, idx);
        dirs.push(IsoDir { name, iso_name, parent: parent_idx, children: Vec::new(), files: Vec::new(), pvd_lba: 0, pvd_len: 0, svd_lba: 0, svd_len: 0 });
        dirs[parent_idx].children.push(idx);
        let mut entries: Vec<PathBuf> = fs::read_dir(path).map_err(|_| t!("No se pudo leer una carpeta", "Couldn't read a folder"))?.flatten().map(|e| e.path()).collect();
        entries.sort();
        // Un enlace a otra carpeta podría volver a esta y no acabar nunca.
        for entry in entries.into_iter().filter(|e| !e.is_symlink()) {
            collect_tree(dirs, idx, &entry)?;
        }
    } else if meta.is_file() {
        if meta.len() > u32::MAX as u64 {
            return Err(t!("ISO-9660 no admite archivos individuales mayores de 4 GB", "ISO-9660 doesn't allow single files over 4 GB"));
        }
        let fidx = dirs[parent_idx].files.len();
        let iso_name = sanitize_iso_name(&name, false, fidx);
        dirs[parent_idx].files.push(IsoFile { src: path.to_owned(), name, iso_name, size: meta.len() as u32, lba: 0 });
    }
    Ok(())
}

fn free_iso_path(folder: &Path, base: &str) -> PathBuf {
    let first = folder.join(format!("{base}.iso"));
    if !first.exists() {
        return first;
    }
    for i in 2.. {
        let cand = folder.join(format!("{base} ({i}).iso"));
        if !cand.exists() {
            return cand;
        }
    }
    unreachable!()
}

/// Crea una imagen `.iso` (ISO-9660 + Joliet) con los archivos o carpetas elegidos dentro de `folder`.
pub fn create_iso(sources: &[String], folder: &str) -> Result<String, &'static str> {
    if sources.is_empty() {
        return Err(t!("No hay nada elegido", "Nothing is selected"));
    }
    let out_folder = copy::long(folder);
    if !copy::can_write(&out_folder) {
        return Err(t!("Windows no te deja guardar nada en esta carpeta", "Windows doesn't let you save anything in this folder"));
    }

    let base = match sources {
        [one] => Path::new(one).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| t!("Imagen", "Image").into()),
        _ => Path::new(folder).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| t!("Imagen", "Image").into()),
    };
    let final_path = free_iso_path(&out_folder, &base);
    let temp_path = out_folder.join(format!("~rastro-iso-{}.tmp", std::process::id()));

    let mut dirs = vec![IsoDir {
        name: String::new(),
        iso_name: String::new(),
        parent: 0,
        children: Vec::new(),
        files: Vec::new(),
        pvd_lba: 0,
        pvd_len: 0,
        svd_lba: 0,
        svd_len: 0,
    }];
    for src in sources {
        collect_tree(&mut dirs, 0, &copy::long(src))?;
    }

    // 1) Calcular tamaños de directorios (con LBAs temporales, el tamaño no depende del LBA).
    for i in 0..dirs.len() {
        dirs[i].pvd_len = build_dir_bytes(&dirs, i, false).len() as u32;
        dirs[i].svd_len = build_dir_bytes(&dirs, i, true).len() as u32;
    }

    // 2) Asignar LBAs: 0..15 sistema, 16 PVD, 17 SVD (Joliet), 18 terminador, 19.. tablas + dirs + datos.
    let mut lba = 19u32;
    let pt_pvd_size = build_path_table(&dirs, false, false).len() as u32;
    let pt_pvd_sectors = pt_pvd_size.div_ceil(SECTOR as u32).max(1);
    let pt_pvd_l = lba;
    lba += pt_pvd_sectors;
    let pt_pvd_m = lba;
    lba += pt_pvd_sectors;

    let pt_svd_size = build_path_table(&dirs, true, false).len() as u32;
    let pt_svd_sectors = pt_svd_size.div_ceil(SECTOR as u32).max(1);
    let pt_svd_l = lba;
    lba += pt_svd_sectors;
    let pt_svd_m = lba;
    lba += pt_svd_sectors;

    for d in &mut dirs {
        d.pvd_lba = lba;
        lba += d.pvd_len / SECTOR as u32;
    }
    for d in &mut dirs {
        d.svd_lba = lba;
        lba += d.svd_len / SECTOR as u32;
    }
    for d in &mut dirs {
        for f in &mut d.files {
            f.lba = lba;
            lba += (f.size as u64).div_ceil(SECTOR as u64).max(1) as u32;
        }
    }
    let total_sectors = lba;

    let write_all = || -> io::Result<()> {
        let mut out = BufWriter::with_capacity(1 << 20, File::create(&temp_path)?);
        // Sectores 0..15: área de sistema
        out.write_all(&vec![0u8; 16 * SECTOR])?;

        // Sector 16: Primary Volume Descriptor (ISO-9660)
        let mut pvd = [0u8; SECTOR];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[6] = 1;
        pvd[8..40].fill(b' ');
        pvd[40..72].fill(b' ');
        let vol_ascii: String = base.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).take(32).collect();
        let vol_ascii = if vol_ascii.is_empty() { "RASTRO" } else { &vol_ascii };
        pvd[40..40 + vol_ascii.len()].copy_from_slice(vol_ascii.as_bytes());
        write_both_u32(&mut pvd[80..88], total_sectors);
        write_both_u16(&mut pvd[120..124], 1);
        write_both_u16(&mut pvd[124..128], 1);
        write_both_u16(&mut pvd[128..132], SECTOR as u16);
        write_both_u32(&mut pvd[132..140], pt_pvd_size);
        pvd[140..144].copy_from_slice(&pt_pvd_l.to_le_bytes());
        pvd[148..152].copy_from_slice(&pt_pvd_m.to_be_bytes());
        let root_pvd = dir_record(dirs[0].pvd_lba, dirs[0].pvd_len, true, &[0]);
        pvd[156..156 + root_pvd.len()].copy_from_slice(&root_pvd);
        pvd[881] = 1;
        out.write_all(&pvd)?;

        // Sector 17: Supplementary Volume Descriptor (Joliet UCS-2BE Level 3: %/E)
        let mut svd = [0u8; SECTOR];
        svd[0] = 2;
        svd[1..6].copy_from_slice(b"CD001");
        svd[6] = 1;
        let mut vol_u16 = Vec::new();
        for u in base.encode_utf16().take(16) {
            vol_u16.extend_from_slice(&u.to_be_bytes());
        }
        svd[40..40 + vol_u16.len()].copy_from_slice(&vol_u16);
        write_both_u32(&mut svd[80..88], total_sectors);
        svd[88..91].copy_from_slice(b"%/E");
        write_both_u16(&mut svd[120..124], 1);
        write_both_u16(&mut svd[124..128], 1);
        write_both_u16(&mut svd[128..132], SECTOR as u16);
        write_both_u32(&mut svd[132..140], pt_svd_size);
        svd[140..144].copy_from_slice(&pt_svd_l.to_le_bytes());
        svd[148..152].copy_from_slice(&pt_svd_m.to_be_bytes());
        let root_svd = dir_record(dirs[0].svd_lba, dirs[0].svd_len, true, &[0]);
        svd[156..156 + root_svd.len()].copy_from_slice(&root_svd);
        svd[881] = 1;
        out.write_all(&svd)?;

        // Sector 18: Volume Descriptor Set Terminator
        let mut term = [0u8; SECTOR];
        term[0] = 255;
        term[1..6].copy_from_slice(b"CD001");
        term[6] = 1;
        out.write_all(&term)?;

        // Tablas de rutas
        let write_padded = |out: &mut BufWriter<File>, mut data: Vec<u8>| -> io::Result<()> {
            if data.is_empty() {
                data.resize(SECTOR, 0);
            } else if data.len() % SECTOR != 0 {
                data.resize(data.len().next_multiple_of(SECTOR), 0);
            }
            out.write_all(&data)
        };
        write_padded(&mut out, build_path_table(&dirs, false, false))?;
        write_padded(&mut out, build_path_table(&dirs, false, true))?;
        write_padded(&mut out, build_path_table(&dirs, true, false))?;
        write_padded(&mut out, build_path_table(&dirs, true, true))?;

        // Directorios (ISO-9660 y luego Joliet)
        for i in 0..dirs.len() {
            out.write_all(&build_dir_bytes(&dirs, i, false))?;
        }
        for i in 0..dirs.len() {
            out.write_all(&build_dir_bytes(&dirs, i, true))?;
        }

        // Contenido de archivos
        let mut buf = vec![0u8; 256 << 10];
        for d in &dirs {
            for f in &d.files {
                let mut src = File::open(&f.src)?;
                let mut written = 0u64;
                loop {
                    let n = io::Read::read(&mut src, &mut buf)?;
                    if n == 0 {
                        break;
                    }
                    out.write_all(&buf[..n])?;
                    written += n as u64;
                }
                // Si cambió mientras se copiaba, lo que va detrás quedaría descolocado.
                if written != f.size as u64 {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                let pad = if written == 0 { SECTOR } else { (SECTOR - (written as usize % SECTOR)) % SECTOR };
                if pad > 0 {
                    out.write_all(&vec![0u8; pad])?;
                }
            }
        }
        out.flush()
    };

    if write_all().is_err() {
        let _ = fs::remove_file(&temp_path);
        return Err(t!("No se pudo crear la imagen ISO", "Couldn't create the ISO image"));
    }
    if fs::rename(&temp_path, &final_path).is_err() {
        let _ = fs::remove_file(&temp_path);
        return Err(t!("No se pudo guardar la imagen ISO", "Couldn't save the ISO image"));
    }
    Ok(copy::plain(&final_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_mountable_images() {
        assert!(is_mountable("iso") && is_mountable("img") && is_mountable("vhd") && is_mountable("vhdx"));
        assert!(!is_mountable("zip") && !is_mountable("mp4"));
    }

    #[test]
    fn creates_valid_iso_9660_with_joliet() {
        let root = std::env::temp_dir().join(format!("rastro-iso-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let src = root.join("mi carpeta");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("hola ñ.txt"), b"contenido de prueba").unwrap();
        fs::write(src.join("sub/datos.bin"), b"1234567890").unwrap();

        let iso = create_iso(&[src.to_string_lossy().into_owned()], &root.to_string_lossy()).unwrap();
        let bytes = fs::read(&iso).unwrap();
        assert_eq!(bytes.len() % SECTOR, 0);
        // PVD en sector 16
        assert_eq!(bytes[16 * SECTOR], 1);
        assert_eq!(&bytes[16 * SECTOR + 1..16 * SECTOR + 6], b"CD001");
        // Joliet SVD en sector 17
        assert_eq!(bytes[17 * SECTOR], 2);
        assert_eq!(&bytes[17 * SECTOR + 1..17 * SECTOR + 6], b"CD001");
        assert_eq!(&bytes[17 * SECTOR + 88..17 * SECTOR + 91], b"%/E");
        // Terminador en sector 18
        assert_eq!(bytes[18 * SECTOR], 255);
        assert_eq!(&bytes[18 * SECTOR + 1..18 * SECTOR + 6], b"CD001");
        // Los datos están dentro de la imagen
        assert!(bytes.windows(19).any(|w| w == b"contenido de prueba"));
        assert!(bytes.windows(10).any(|w| w == b"1234567890"));
        let _ = fs::remove_dir_all(&root);
    }
}
