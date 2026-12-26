//! Operaciones que hace el propio Windows: menú contextual, portapapeles, papelera y arrastre.

use std::cell::RefCell;

use windows::{
    Win32::{
        Foundation::{HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM},
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard, RegisterClipboardFormatW, SetClipboardData},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock},
            Com::{CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CoAllowSetForegroundWindow, CoCreateInstance, CoTaskMemFree, IDataObject, IPersistFile},
            Ole::{CF_HDROP, CF_UNICODETEXT, IDropTarget, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, OleFlushClipboard, OleInitialize},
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

/// Lo que sigue al nombre del programa, con sus comillas tal cual.
pub fn raw_arguments() -> String {
    let line = unsafe { PCWSTR(windows_sys::Win32::System::Environment::GetCommandLineW()).to_string() }.unwrap_or_default();
    let rest = match line.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"').map(|(_, rest)| rest),
        None => line.split_once(' ').map(|(_, rest)| rest),
    };
    rest.unwrap_or_default().trim().to_owned()
}

/// Abre una aplicación de la Microsoft Store con esos argumentos.
pub fn activate(id: &str, arguments: &str) -> windows::core::Result<()> {
    start();
    unsafe {
        let manager: IApplicationActivationManager = CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
        // Sin esto la ventana podría salir detrás.
        let _ = CoAllowSetForegroundWindow(&manager, None);
        manager.ActivateApplication(&HSTRING::from(id), &HSTRING::from(arguments), AO_NONE).map(drop)
    }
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
        link.SetDescription(&HSTRING::from(t!("Explorador de archivos", "File explorer")))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(at), true)
    }
}

pub fn items(paths: &[String]) -> Result<IShellItemArray> {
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

/// Pone en el portapapeles algo que Windows no puede leer por sí mismo: los archivos, para copiarlos, o solo sus rutas.
pub fn offer(paths: &[String], as_text: bool) -> bool {
    if as_text {
        return copy_text(&paths.iter().map(|p| format!("\"{p}\"")).collect::<Vec<_>>().join("\r\n"));
    }
    let run = || -> Result<()> {
        unsafe {
            OpenClipboard(None)?;
            let mut done = EmptyClipboard();
            // `DROPFILES`: dónde empiezan los nombres, y que van en UTF-16.
            let mut files: Vec<u8> = [20u32, 0, 0, 0, 1].iter().flat_map(|n| n.to_le_bytes()).collect();
            files.extend(units(&(paths.iter().map(|p| format!("{p}\0")).collect::<String>() + "\0")));
            done = done.and_then(|()| put(CF_HDROP.0 as u32, &files));
            done = done.and_then(|()| put(RegisterClipboardFormatW(w!("Preferred DropEffect")), &DROPEFFECT_COPY.0.to_le_bytes()));
            let _ = CloseClipboard();
            done
        }
    };
    run().is_ok()
}

fn units(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// Con el portapapeles ya abierto.
unsafe fn put(format: u32, bytes: &[u8]) -> Result<()> {
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes.len())?;
        let at = GlobalLock(memory).cast::<u8>();
        if at.is_null() {
            return Err(windows::core::Error::from_win32());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at, bytes.len());
        let _ = GlobalUnlock(memory);
        // Desde aquí la memoria es de Windows.
        SetClipboardData(format, Some(HANDLE(memory.0))).map(drop)
    }
}

pub fn copy_text(text: &str) -> bool {
    unsafe {
        if OpenClipboard(None).is_err() {
            return false;
        }
        let done = EmptyClipboard().and_then(|()| put(CF_UNICODETEXT.0 as u32, &units(&format!("{text}\0"))));
        let _ = CloseClipboard();
        done.is_ok()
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
    /// Windows no pudo preparar el menú: por ejemplo, porque ya no existe.
    Missing,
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
                    {
                        // Si falla o se cancela, ya lo ha dicho Windows.
                        let _ = invoke(&menu, window, id as *const u8, PCWSTR(id as *const u16), shift);
                        Ok(Chosen::Handled)
                    }
                };
            }
            DestroyMenu(popup)?;
            done
        }
    };
    run().unwrap_or(Chosen::Missing)
}

// «Abrir con».

/// Desde este número, los programas de «Abrir con». El primero abre la ventana para elegir otro.
pub const APPS: usize = 0x9000;
const MOST_APPS: usize = 12;

struct Apps {
    menu: HMENU,
    path: String,
    found: Option<Vec<IAssocHandler>>,
}

thread_local!(static OPEN_WITH: RefCell<Option<Apps>> = const { RefCell::new(None) });

/// Un submenú vacío, que se llena si llega a abrirse. Lo destruye el menú en el que se ponga.
pub fn apps_menu(path: &str) -> *mut std::ffi::c_void {
    let menu = unsafe { CreatePopupMenu() }.unwrap_or_default();
    OPEN_WITH.set(Some(Apps { menu, path: path.to_owned(), found: None }));
    menu.0
}

/// Los programas que Windows recomienda para esa extensión, con su nombre.
fn apps_for(path: &str) -> Vec<(IAssocHandler, String)> {
    let Some(extension) = std::path::Path::new(path).extension() else { return vec![] };
    let run = || -> Result<Vec<(IAssocHandler, String)>> {
        unsafe {
            let all = SHAssocEnumHandlers(&HSTRING::from(format!(".{}", extension.to_string_lossy())), ASSOC_FILTER_RECOMMENDED)?;
            let mut out: Vec<(IAssocHandler, String)> = Vec::new();
            let mut next = [None];
            while out.len() < MOST_APPS && all.Next(&mut next, None).is_ok() {
                let Some(app) = next[0].take() else { break };
                let Ok(text) = app.GetUIName() else { continue };
                let name = text.to_string().unwrap_or_default();
                CoTaskMemFree(Some(text.0.cast()));
                if !name.is_empty() && out.iter().all(|had| had.1 != name) {
                    out.push((app, name));
                }
            }
            Ok(out)
        }
    };
    run().unwrap_or_default()
}

fn fill_apps(menu: HMENU) -> bool {
    OPEN_WITH.with_borrow_mut(|open| {
        let Some(open) = open.as_mut().filter(|o| o.menu == menu) else { return false };
        if open.found.is_none() {
            let (apps, names): (Vec<_>, Vec<_>) = apps_for(&open.path).into_iter().unzip();
            unsafe {
                for (i, name) in names.iter().enumerate() {
                    let _ = AppendMenuW(menu, MF_STRING, APPS + 1 + i, &HSTRING::from(name.replace('&', "&&")));
                }
                if !names.is_empty() {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                }
                let _ = AppendMenuW(menu, MF_STRING, APPS, &HSTRING::from(t!("Elegir otro programa…", "Choose another app…")));
            }
            open.found = Some(apps);
        }
        true
    })
}

/// Abre el archivo con lo elegido en ese submenú.
pub fn open_with(window: isize, id: usize, path: &str) -> bool {
    let apps = OPEN_WITH.take().and_then(|o| o.found).unwrap_or_default();
    if id == APPS {
        let path = HSTRING::from(path);
        // La ventana de Windows no se cierra hasta que se elige: Rastro no espera.
        std::thread::spawn(move || {
            start();
            let ask = OPENASINFO { pcszFile: PCWSTR(path.as_ptr()), pcszClass: PCWSTR::null(), oaifInFlags: OAIF_EXEC | OAIF_ALLOW_REGISTRATION };
            let _ = unsafe { SHOpenWithDialog(Some(HWND(window as _)), &ask) };
        });
        return true;
    }
    let run = || -> Result<()> {
        unsafe {
            let data: IDataObject = items(&[path.to_owned()])?.BindToHandler(None, &BHID_DataObject)?;
            apps.get(id - APPS - 1).ok_or(windows::Win32::Foundation::E_INVALIDARG)?.Invoke(&data)
        }
    };
    run().is_ok()
}

/// Los submenús ("Enviar a", "Abrir con") se dibujan pidiéndoselo a Windows mientras están abiertos.
pub fn menu_message(message: u32, wparam: usize, lparam: isize) -> Option<isize> {
    if message == WM_INITMENUPOPUP && fill_apps(HMENU(wparam as _)) {
        return Some(0);
    }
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

    /// Por ese nombre se reconoce «Propiedades» en el menú de un disco, para abrir las nuestras.
    #[test]
    fn a_drive_menu_names_its_properties() {
        start();
        unsafe {
            let menu: IContextMenu = items(&["C:\\".to_owned()]).unwrap().BindToHandler(None, &BHID_SFUIObject).unwrap();
            let popup = CreatePopupMenu().unwrap();
            menu.QueryContextMenu(popup, 0, FIRST, LAST, CMF_NORMAL).ok().unwrap();
            let named = |at| {
                let id = GetMenuItemID(popup, at);
                let mut name = [0u16; 80];
                (FIRST..=LAST).contains(&id) && menu.GetCommandString((id - FIRST) as usize, VERB_NAME, None, PSTR(name.as_mut_ptr().cast()), 79).is_ok() && crate::style::text_of(&name).eq_ignore_ascii_case("properties")
            };
            assert!((0..GetMenuItemCount(Some(popup))).any(named));
            DestroyMenu(popup).unwrap();
        }
    }

    #[test]
    fn suggests_programs_to_open_a_file() {
        start();
        let menu = HMENU(apps_menu(r"C:\no\existe.txt"));
        assert_eq!(unsafe { GetMenuItemCount(Some(menu)) }, 0);
        assert_eq!(menu_message(WM_INITMENUPOPUP, menu.0 as usize, 0), Some(0));
        let count = unsafe { GetMenuItemCount(Some(menu)) };
        // Al volver a abrirlo no se repiten.
        menu_message(WM_INITMENUPOPUP, menu.0 as usize, 0);
        assert!(count >= 1 && unsafe { GetMenuItemCount(Some(menu)) } == count);
        assert_eq!(unsafe { GetMenuItemID(menu, count - 1) } as usize, APPS);
        assert!(apps_for("sin extensión").is_empty());
        OPEN_WITH.take();
        unsafe { DestroyMenu(menu) }.unwrap();
    }

    /// Lo que se espera al menú de Windows, y a los programas de «Abrir con»:
    /// `RASTRO_BENCH=C:\\foto.jpg cargo test --release menu_wait -- --ignored --nocapture`
    #[test]
    #[ignore = "medición manual"]
    fn menu_wait() {
        start();
        let path = std::env::var("RASTRO_BENCH").unwrap();
        for _ in 0..4 {
            let now = std::time::Instant::now();
            unsafe {
                let menu: IContextMenu = items(std::slice::from_ref(&path)).unwrap().BindToHandler(None, &BHID_SFUIObject).unwrap();
                let popup = CreatePopupMenu().unwrap();
                menu.QueryContextMenu(popup, 0, FIRST, LAST, CMF_NORMAL).ok().unwrap();
                let windows = now.elapsed();
                DestroyMenu(popup).unwrap();
                let now = std::time::Instant::now();
                let apps = apps_for(&path);
                println!("Windows: {windows:?}   Abrir con: {:?} ({})", now.elapsed(), apps.len());
            }
        }
    }

    #[test]
    fn refuses_partial_selections() {
        start();
        let folder = std::env::temp_dir().join(format!("rastro-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("uno.txt");
        std::fs::write(&file, "x").unwrap();
        let path = file.to_string_lossy().into_owned();
        assert!(items(&[path.clone(), format!("{path}.no")]).is_err());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
