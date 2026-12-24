//! Soltar archivos sobre una lista. Windows decide si es copiar o mover; copiar lo hace el motor propio.

use std::cell::{OnceCell, RefCell};

use windows::Win32::{
    Foundation::{HWND, POINTL},
    System::{
        Com::{CLSCTX_ALL, CoCreateInstance, DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL},
        Ole::*,
        SystemServices::{MK_RBUTTON, MODIFIERKEYS_FLAGS},
    },
    UI::Shell::{CLSID_DragDropHelper, HDROP, IDropTargetHelper},
};
use windows_core::{Ref, Result, implement};

use crate::{settings, shell, window};

#[implement(IDropTarget)]
struct Target {
    list: HWND,
    pane: usize,
    /// Dibuja lo que se arrastra bajo el ratón.
    picture: OnceCell<Option<IDropTargetHelper>>,
    held: RefCell<Held>,
}

#[derive(Default)]
struct Held {
    data: Option<IDataObject>,
    folder: Option<String>,
    windows: Option<IDropTarget>,
}

/// La lista acepta archivos soltados.
pub fn accept(list: isize, pane: usize) {
    unsafe {
        let list = HWND(list as _);
        let target: IDropTarget = Target { list, pane, picture: OnceCell::new(), held: RefCell::default() }.into();
        let _ = RegisterDragDrop(list, &target);
    }
}

impl Target {
    /// Tarda en crearse, y la mayoría de las veces no se arrastra nada: solo cuando hace falta.
    fn picture(&self) -> Option<&IDropTargetHelper> {
        self.picture.get_or_init(|| unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_ALL) }.ok()).as_ref()
    }

    /// Pasa el arrastre a la carpeta que haya debajo y devuelve lo que ocurriría al soltar.
    fn over(&self, keys: MODIFIERKEYS_FLAGS, at: &POINTL, offered: DROPEFFECT) -> DROPEFFECT {
        let folder = window::drop_folder(self.pane, at.x, at.y, keys.0);
        let changed = self.held.borrow().folder != folder;
        let mut effect = offered;
        if changed {
            self.leave();
            let windows = folder.as_deref().and_then(shell::drop_target);
            let data = self.held.borrow().data.clone();
            if let (Some(windows), Some(data)) = (&windows, &data) {
                let _ = unsafe { windows.DragEnter(data, keys, *at, &mut effect) };
            }
            let mut held = self.held.borrow_mut();
            (held.folder, held.windows) = (folder, windows);
        }
        let windows = self.held.borrow().windows.clone();
        let mut effect = offered;
        match windows {
            Some(windows) if unsafe { windows.DragOver(keys, *at, &mut effect) }.is_ok() => {}
            _ => effect = DROPEFFECT_NONE,
        }
        effect
    }

    fn leave(&self) {
        let windows = {
            let mut held = self.held.borrow_mut();
            held.folder = None;
            held.windows.take()
        };
        if let Some(windows) = windows {
            let _ = unsafe { windows.DragLeave() };
        }
    }
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        self.held.borrow_mut().data = data.cloned();
        unsafe {
            *effect = self.over(keys, at, *effect);
            if let (Some(picture), Some(data)) = (self.picture(), data.as_ref()) {
                let _ = picture.DragEnter(self.list, data, &windows::Win32::Foundation::POINT { x: at.x, y: at.y }, *effect);
            }
        }
        Ok(())
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        unsafe {
            *effect = self.over(keys, at, *effect);
            if let Some(picture) = self.picture() {
                let _ = picture.DragOver(&windows::Win32::Foundation::POINT { x: at.x, y: at.y }, *effect);
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.leave();
        self.held.borrow_mut().data = None;
        window::drop_over(self.pane);
        if let Some(picture) = self.picture() {
            let _ = unsafe { picture.DragLeave() };
        }
        Ok(())
    }

    fn Drop(&self, data: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, at: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        let Some(data) = data.as_ref() else { return Ok(()) };
        unsafe {
            if let Some(picture) = self.picture() {
                let _ = picture.Drop(data, &windows::Win32::Foundation::POINT { x: at.x, y: at.y }, *effect);
            }
            let wanted = self.over(keys, at, *effect);
            // Con el botón derecho, Windows pregunta con su menú; al soltar ya no se ve qué botón era.
            let asked = window::drop_by_right();
            let (folder, windows) = {
                let held = self.held.borrow();
                (held.folder.clone(), held.windows.clone())
            };
            window::drop_over(self.pane);
            let cut = wanted == DROPEFFECT_MOVE;
            let files = files_in(data).filter(|_| settings::fast_copy() && !asked && (cut || wanted == DROPEFFECT_COPY));
            match (folder, windows, files) {
                (Some(folder), _, Some(files)) => {
                    self.leave();
                    window::drop_files(folder, files, cut);
                    // De borrar el origen se encarga quien mueve.
                    *effect = if cut { DROPEFFECT_NONE } else { DROPEFFECT_COPY };
                }
                (_, Some(windows), None) => {
                    let _ = windows.Drop(data, keys, *at, &mut *effect);
                }
                _ => *effect = DROPEFFECT_NONE,
            }
            *self.held.borrow_mut() = Held::default();
        }
        Ok(())
    }
}

pub const RIGHT: u32 = MK_RBUTTON.0;

fn files_in(data: &IDataObject) -> Option<Vec<String>> {
    unsafe {
        let format = FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
        let mut medium = data.GetData(&format).ok()?;
        let files = shell::dropped(HDROP(medium.u.hGlobal.0));
        ReleaseStgMedium(&mut medium);
        Some(files).filter(|f| !f.is_empty())
    }
}
