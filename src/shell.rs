//! Operaciones que hace el propio Windows: menú contextual, portapapeles, papelera y arrastre.

use std::cell::RefCell;

use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::{
            Com::{CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IDataObject, IPersistFile},
            Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, OleFlushClipboard, OleInitialize},
        },
        UI::{
            Shell::{Common::ITEMIDLIST, *},
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, Interface, PCSTR, PCWSTR, PSTR, Result},
};

const FIRST: u32 = 1;
const LAST: u32 = 0x7FFF;
/// `GCS_VERBW`: pide el nombre interno de una orden del menú.
const VERB_NAME: u32 = 4;
const CMIC_MASK_UNICODE: u32 = 0x4000;
const CMIC_MASK_ASYNCOK: u32 = 0x0010_0000;

pub fn start() {
    let _ = unsafe { OleInitialize(None) };
}

/// Lo copiado sigue disponible después de cerrar la ventana.
pub fn finish() {
    let _ = unsafe { OleFlushClipboard() };
}

/// Crea o renueva un acceso directo.
pub fn link(at: &std::path::Path, target: &std::path::Path) -> Result<()> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(target))?;
        link.SetDescription(&HSTRING::from("Explorador de archivos"))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(at), true)
    }
}

fn items(paths: &[String]) -> Result<IShellItemArray> {
    let mut ids: Vec<*const ITEMIDLIST> = Vec::new();
    let mut parsed = Ok(());
    for path in paths {
        let mut id = std::ptr::null_mut();
        parsed = unsafe { SHParseDisplayName(&HSTRING::from(path.as_str()), None, &mut id, 0, None) };
        if parsed.is_err() {
            break;
        }
        ids.push(id);
    }
    // Si falta uno no se hace nada: nunca se actúa sobre parte de lo elegido.
    let array = parsed.and_then(|()| unsafe { SHCreateShellItemArrayFromIDLists(&ids) });
    ids.iter().for_each(|id| unsafe { CoTaskMemFree(Some(*id as *const _)) });
    array
}

fn invoke(menu: &IContextMenu, window: HWND, verb: *const u8, wide: PCWSTR, shift: bool) -> Result<()> {
    let info = CMINVOKECOMMANDINFOEX {
        cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        fMask: CMIC_MASK_UNICODE | CMIC_MASK_ASYNCOK | if shift { CMIC_MASK_SHIFT_DOWN } else { 0 },
        hwnd: window,
        lpVerb: PCSTR(verb),
        lpVerbW: wide,
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { menu.InvokeCommand((&raw const info).cast()) }
}

/// Ejecuta una orden del menú de Windows ("copy", "cut", "paste", "delete", "properties").
pub fn verb(window: isize, paths: &[String], verb: &str, shift: bool) -> bool {
    let run = || -> Result<()> {
        unsafe {
            let menu: IContextMenu = items(paths)?.BindToHandler(None, &BHID_SFUIObject)?;
            // Algunas órdenes no existen hasta que el menú se construye.
            let holder = CreatePopupMenu()?;
            let built = menu.QueryContextMenu(holder, 0, FIRST, LAST, CMF_NORMAL).ok();
            let ansi = format!("{verb}\0");
            let wide = HSTRING::from(verb);
            let done = built.and_then(|()| invoke(&menu, HWND(window as _), ansi.as_ptr(), PCWSTR(wide.as_ptr()), shift));
            DestroyMenu(holder)?;
            done
        }
    };
    run().is_ok()
}

thread_local!(static OPEN_MENU: RefCell<Option<IContextMenu>> = const { RefCell::new(None) });

/// Muestra el menú completo de Windows. Devuelve la orden si le toca a la ventana ("rename", "open").
pub fn popup(window: isize, paths: &[String], x: i32, y: i32, shift: bool, mine: &[&str]) -> Option<String> {
    let run = || -> Result<Option<String>> {
        unsafe {
            let window = HWND(window as _);
            let menu: IContextMenu = items(paths)?.BindToHandler(None, &BHID_SFUIObject)?;
            let popup = CreatePopupMenu()?;
            let flags = if mine.contains(&"rename") { CMF_CANRENAME } else { CMF_NORMAL } | if shift { CMF_EXTENDEDVERBS } else { 0 };
            menu.QueryContextMenu(popup, 0, FIRST, LAST, flags).ok()?;
            OPEN_MENU.set(Some(menu.clone()));
            let chosen = TrackPopupMenuEx(popup, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, x, y, window, None).0 as u32;
            OPEN_MENU.set(None);
            let mut done = Ok(None);
            if chosen >= FIRST {
                let id = (chosen - FIRST) as usize;
                let mut name = [0u16; 80];
                let named = menu.GetCommandString(id, VERB_NAME, None, PSTR(name.as_mut_ptr().cast()), 79);
                let name = String::from_utf16_lossy(&name).trim_end_matches('\0').to_lowercase();
                done = if named.is_ok() && mine.contains(&name.as_str()) {
                    Ok(Some(name))
                } else {
                    invoke(&menu, window, id as *const u8, PCWSTR(id as *const u16), shift).map(|()| None)
                };
            }
            DestroyMenu(popup)?;
            done
        }
    };
    run().ok().flatten()
}

/// Los submenús ("Enviar a", "Abrir con") se dibujan pidiéndoselo a Windows mientras están abiertos.
pub fn menu_message(message: u32, wparam: usize, lparam: isize) -> Option<isize> {
    let menu = OPEN_MENU.with_borrow(|m| m.clone())?;
    unsafe {
        if let Ok(menu) = menu.cast::<IContextMenu3>() {
            let mut result = LRESULT(0);
            menu.HandleMenuMsg2(message, WPARAM(wparam), LPARAM(lparam), Some(&mut result)).ok()?;
            return Some(result.0);
        }
        menu.cast::<IContextMenu2>().ok()?.HandleMenuMsg(message, WPARAM(wparam), LPARAM(lparam)).ok()?;
        Some(0)
    }
}

/// Cambia el nombre con los avisos habituales de Windows (extensión, permisos, duplicados).
pub fn rename(window: isize, path: &str, name: &str) -> bool {
    let run = || -> Result<()> {
        unsafe {
            let work: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            work.SetOwnerWindow(HWND(window as _))?;
            work.SetOperationFlags(FOF_ALLOWUNDO | FOFX_ADDUNDORECORD)?;
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
            work.RenameItem(&item, &HSTRING::from(name), None)?;
            work.PerformOperations()
        }
    };
    run().is_ok()
}

/// Crea una carpeta; si hace falta permiso, lo pide Windows.
pub fn new_folder(window: isize, folder: &str, name: &str) -> bool {
    let run = || -> Result<()> {
        unsafe {
            let work: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            work.SetOwnerWindow(HWND(window as _))?;
            work.SetOperationFlags(FOF_ALLOWUNDO | FOFX_ADDUNDORECORD)?;
            let target: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(folder), None)?;
            work.NewItem(&target, 0x10, &HSTRING::from(name), None, None)?;
            work.PerformOperations()
        }
    };
    run().is_ok()
}

pub fn drag(window: isize, paths: &[String]) {
    let run = || -> Result<()> {
        unsafe {
            let data: IDataObject = items(paths)?.BindToHandler(None, &BHID_DataObject)?;
            SHDoDragDrop(Some(HWND(window as _)), &data, None, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK)?;
            Ok(())
        }
    };
    let _ = run();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renames_and_refuses_partial_selections() {
        start();
        let folder = std::env::temp_dir().join(format!("rastro-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("uno.txt");
        std::fs::write(&file, "x").unwrap();
        let path = file.to_string_lossy().into_owned();
        assert!(items(&[path.clone(), format!("{path}.no")]).is_err());
        assert!(rename(0, &path, "dos ñ.txt"));
        assert!(folder.join("dos ñ.txt").exists() && !file.exists());
        assert!(new_folder(0, &folder.to_string_lossy(), "Nueva carpeta"));
        assert!(folder.join("Nueva carpeta").is_dir());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
