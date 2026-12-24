//! Operaciones que hace el propio Windows: menú contextual, portapapeles, papelera y arrastre.

use std::cell::RefCell;

use windows::{
    Win32::{
        Foundation::{HGLOBAL, HWND, LPARAM, LRESULT, WPARAM},
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW},
            Memory::{GlobalLock, GlobalSize, GlobalUnlock},
            Com::{CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IDataObject, IPersistFile},
            Ole::{CF_HDROP, IDropTarget, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, OleFlushClipboard, OleInitialize},
        },
        UI::{
            Shell::{Common::ITEMIDLIST, *},
            WindowsAndMessaging::*,
        },
    },
    core::{HSTRING, Interface, PCSTR, PCWSTR, PSTR, Result, w},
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

/// Archivos copiados o cortados que esperan en el portapapeles, y si son para mover.
pub fn clipboard_files() -> Option<(Vec<String>, bool)> {
    unsafe {
        OpenClipboard(None).ok()?;
        let files = GetClipboardData(CF_HDROP.0 as u32).ok().map(|data| dropped(HDROP(data.0)));
        let effect = GetClipboardData(RegisterClipboardFormatW(w!("Preferred DropEffect"))).ok().and_then(|data| {
            let memory = HGLOBAL(data.0);
            let at = GlobalLock(memory).cast::<u32>();
            let effect = (!at.is_null() && GlobalSize(memory) >= 4).then(|| at.read_unaligned());
            let _ = GlobalUnlock(memory);
            effect
        });
        let _ = CloseClipboard();
        // Cortar pide mover y nada más.
        files.filter(|f| !f.is_empty()).map(|f| (f, effect.is_some_and(|e| e & (DROPEFFECT_MOVE.0 | DROPEFFECT_COPY.0) == DROPEFFECT_MOVE.0)))
    }
}

pub fn dropped(files: HDROP) -> Vec<String> {
    unsafe {
        let count = DragQueryFileW(files, u32::MAX, None);
        let name = |i| {
            let mut name = vec![0u16; DragQueryFileW(files, i, None) as usize + 1];
            DragQueryFileW(files, i, Some(&mut name));
            crate::style::text_of(&name)
        };
        (0..count).map(name).collect()
    }
}

/// Lo cortado ya se ha pegado: que no se pueda pegar otra vez.
pub fn empty_clipboard(sequence: u32) {
    unsafe {
        if GetClipboardSequenceNumber() == sequence && OpenClipboard(None).is_ok() {
            let _ = EmptyClipboard();
            let _ = CloseClipboard();
        }
    }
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

/// Copia o mueve con los avisos de Windows.
pub fn transfer(window: isize, folder: &str, paths: &[String], cut: bool) -> bool {
    let run = || -> Result<()> {
        unsafe {
            let work: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            work.SetOwnerWindow(HWND(window as _))?;
            work.SetOperationFlags(FOF_ALLOWUNDO | FOFX_ADDUNDORECORD | FOF_NOCONFIRMMKDIR)?;
            let target: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(folder), None)?;
            let items = items(paths)?;
            if cut { work.MoveItems(&items, &target)? } else { work.CopyItems(&items, &target)? }
            work.PerformOperations()
        }
    };
    run().is_ok()
}

/// Quien recibe en Windows lo que se suelta en una carpeta.
pub fn drop_target(folder: &str) -> Option<IDropTarget> {
    unsafe { items(&[folder.to_owned()]).ok()?.BindToHandler(None, &BHID_SFUIObject).ok() }
}

/// Lo que se eligió en un menú.
pub enum Chosen {
    /// Una orden de Windows que le toca a la ventana ("rename", "open").
    Verb(String),
    /// Una de las añadidas.
    Extra(usize),
    /// Ya está hecho, o no se eligió nada.
    Handled,
}

/// Muestra el menú completo de Windows, con algunas entradas propias al final.
pub fn popup(window: isize, paths: &[String], x: i32, y: i32, shift: bool, mine: &[&str], extras: &[(usize, &str)]) -> Chosen {
    let run = || -> Result<Chosen> {
        unsafe {
            let window = HWND(window as _);
            let menu: IContextMenu = items(paths)?.BindToHandler(None, &BHID_SFUIObject)?;
            let popup = CreatePopupMenu()?;
            let flags = if mine.contains(&"rename") { CMF_CANRENAME } else { CMF_NORMAL } | if shift { CMF_EXTENDEDVERBS } else { 0 };
            menu.QueryContextMenu(popup, 0, FIRST, LAST, flags).ok()?;
            if !extras.is_empty() {
                AppendMenuW(popup, MF_SEPARATOR, 0, None)?;
            }
            for (id, text) in extras {
                AppendMenuW(popup, MF_STRING, LAST as usize + id, &HSTRING::from(*text))?;
            }
            OPEN_MENU.set(Some(menu.clone()));
            let chosen = TrackPopupMenuEx(popup, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, x, y, window, None).0 as u32;
            OPEN_MENU.set(None);
            let mut done = Ok(Chosen::Handled);
            if chosen > LAST {
                done = Ok(Chosen::Extra((chosen - LAST) as usize));
            } else if chosen >= FIRST {
                let id = (chosen - FIRST) as usize;
                let mut name = [0u16; 80];
                let named = menu.GetCommandString(id, VERB_NAME, None, PSTR(name.as_mut_ptr().cast()), 79);
                let name = String::from_utf16_lossy(&name).trim_end_matches('\0').to_lowercase();
                done = if named.is_ok() && mine.contains(&name.as_str()) {
                    Ok(Chosen::Verb(name))
                } else {
                    invoke(&menu, window, id as *const u8, PCWSTR(id as *const u16), shift).map(|()| Chosen::Handled)
                };
            }
            DestroyMenu(popup)?;
            done
        }
    };
    run().unwrap_or(Chosen::Handled)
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
