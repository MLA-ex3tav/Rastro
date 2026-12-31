//! Lo que hace Windows con los archivos (borrar, mover, copiar, cambiar nombres), apuntando qué pasó de verdad para
//! poder deshacerlo. Al deshacer no se sustituye ni se destruye nada: lo que sobra va a la papelera.

use std::{
    cell::RefCell,
    collections::HashSet,
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering::SeqCst},
};

use windows::{
    Win32::{
        Foundation::HWND,
        Storage::FileSystem::GetDriveTypeW,
        System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree},
        UI::{
            Shell::{Common::ITEMIDLIST, *},
            WindowsAndMessaging::{IDCONTINUE, IDIGNORE, IDRETRY, IDTRYAGAIN, IDYES, MB_CANCELTRYCONTINUE, MB_DEFBUTTON2, MB_ICONQUESTION, MB_ICONWARNING, MB_RETRYCANCEL, MB_YESNO, MessageBoxW},
        },
    },
    core::{HRESULT, HSTRING, PCWSTR, Result},
};
use windows_core::{Ref, implement};
use windows_sys::Win32::UI::Controls::{TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0, TASKDIALOGCONFIG_1, TD_WARNING_ICON, TDF_ALLOW_DIALOG_CANCELLATION, TaskDialogIndirect};

use crate::{copy, folder::wide, rename, shell, style::thousands, trash};

const SSF_NOCONFIRMRECYCLE: SSF_MASK = SSF_MASK(0x8000);
const FIXED: u32 = 3;

/// Cómo se deshace una cosa.
#[derive(Clone, PartialEq, Debug)]
pub enum Step {
    /// Se creó: a la papelera.
    Remove(String),
    /// Está en un sitio y estaba en otro.
    Back { now: String, was: String },
    /// Se creó una carpeta al juntar dos: se quita si queda vacía. `was`: la original, si ya no está.
    Folder { now: String, was: Option<String> },
    /// Está en la papelera, con la identidad que le da Windows allí.
    Restore { id: Vec<u8>, was: String },
    /// Está en la papelera y lo pusimos nosotros: `now` es su sitio allí.
    Binned { now: String, was: String },
}

pub enum Deed {
    Steps(Vec<Step>),
    /// Un encargo de la ventana de copias: al terminar deja escrito qué hizo.
    Job(String),
    /// Varios nombres a la vez: cómo son ahora y cómo eran.
    Names(Vec<rename::Item>, Vec<String>),
}

pub struct Undo {
    /// "copiar", "mover"…
    pub what: &'static str,
    pub deed: Deed,
}

impl Undo {
    /// Si de verdad pasó algo.
    pub fn of(what: &'static str, steps: Vec<Step>) -> Option<Undo> {
        (!steps.is_empty()).then_some(Undo { what, deed: Deed::Steps(steps) })
    }
}

// Mientras Windows trabaja, el programa no puede terminar.

static BUSY: AtomicUsize = AtomicUsize::new(0);

struct Busy;

impl Busy {
    fn start() -> Busy {
        BUSY.fetch_add(1, SeqCst);
        Busy
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.fetch_sub(1, SeqCst);
    }
}

pub fn busy() -> bool {
    BUSY.load(SeqCst) > 0
}

/// En otro hilo y sin que cerrar la ventana lo corte.
pub fn apart(work: impl FnOnce() + Send + 'static) {
    let busy = Busy::start();
    std::thread::spawn(move || {
        shell::start();
        work();
        drop(busy);
    });
}

// Quien mira lo que hace Windows.

#[derive(Default)]
struct Log {
    steps: Vec<Step>,
    /// Lo que ya estaba en el destino: ni se quita ni se mueve al deshacer.
    had: HashSet<String>,
}

#[implement(IFileOperationProgressSink)]
struct Watcher(Rc<RefCell<Log>>);

fn path_of(item: &IShellItem) -> Option<String> {
    unsafe {
        let text = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = text.to_string().ok();
        CoTaskMemFree(Some(text.0.cast()));
        path
    }
}

fn id_of(item: &IShellItem) -> Option<Vec<u8>> {
    unsafe {
        let id = SHGetIDListFromObject(item).ok()?;
        let bytes = std::slice::from_raw_parts(id.cast::<u8>(), ILGetSize(Some(id)) as usize).to_vec();
        CoTaskMemFree(Some(id.cast()));
        Some(bytes)
    }
}

impl Watcher {
    /// Antes de copiar o mover: si ya había algo con ese nombre, no es nuestro.
    fn before(&self, item: Ref<IShellItem>, folder: Ref<IShellItem>, name: &PCWSTR) {
        let path = || {
            let folder = path_of(folder.as_ref()?)?;
            let given = if name.is_null() { None } else { unsafe { name.to_string() }.ok().filter(|n| !n.is_empty()) };
            let name = given.or_else(|| Some(Path::new(&path_of(item.as_ref()?)?).file_name()?.to_string_lossy().into_owned()))?;
            Some(Path::new(&folder).join(name).to_string_lossy().into_owned())
        };
        if let Some(path) = path().filter(|p| copy::long(p).symlink_metadata().is_ok()) {
            self.0.borrow_mut().had.insert(path.to_lowercase());
        }
    }

    fn after(&self, done: HRESULT, made: Ref<IShellItem>, step: impl FnOnce(String) -> Option<Step>) {
        let Some(now) = made.as_ref().filter(|_| done.is_ok()).and_then(path_of) else { return };
        let mut log = self.0.borrow_mut();
        if !log.had.contains(&now.to_lowercase())
            && let Some(step) = step(now)
        {
            log.steps.push(step);
        }
    }
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for Watcher_Impl {
    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostRenameItem(&self, _: u32, item: Ref<IShellItem>, _: &PCWSTR, done: HRESULT, made: Ref<IShellItem>) -> Result<()> {
        let was = item.as_ref().and_then(path_of);
        self.after(done, made, |now| Some(Step::Back { now, was: was? }));
        Ok(())
    }
    fn PreMoveItem(&self, _: u32, item: Ref<IShellItem>, folder: Ref<IShellItem>, name: &PCWSTR) -> Result<()> {
        self.before(item, folder, name);
        Ok(())
    }
    fn PostMoveItem(&self, _: u32, item: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, done: HRESULT, made: Ref<IShellItem>) -> Result<()> {
        let was = item.as_ref().and_then(path_of);
        self.after(done, made, |now| Some(Step::Back { now, was: was? }));
        Ok(())
    }
    fn PreCopyItem(&self, _: u32, item: Ref<IShellItem>, folder: Ref<IShellItem>, name: &PCWSTR) -> Result<()> {
        self.before(item, folder, name);
        Ok(())
    }
    fn PostCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR, done: HRESULT, made: Ref<IShellItem>) -> Result<()> {
        self.after(done, made, |now| Some(Step::Remove(now)));
        Ok(())
    }
    fn PreDeleteItem(&self, _: u32, _: Ref<IShellItem>) -> Result<()> {
        Ok(())
    }
    fn PostDeleteItem(&self, _: u32, item: Ref<IShellItem>, done: HRESULT, made: Ref<IShellItem>) -> Result<()> {
        // Sin nada nuevo es que se borró del todo.
        if let (true, Some(was), Some(id)) = (done.is_ok(), item.as_ref().and_then(path_of), made.as_ref().and_then(id_of)) {
            self.0.borrow_mut().steps.push(Step::Restore { id, was });
        }
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR, _: &PCWSTR, _: u32, done: HRESULT, made: Ref<IShellItem>) -> Result<()> {
        self.after(done, made, |now| Some(Step::Remove(now)));
        Ok(())
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}

/// Lo que va dentro de una carpeta ya apuntada no hace falta apuntarlo.
fn outermost(steps: Vec<Step>) -> Vec<Step> {
    let key = |step: &Step| match step {
        Step::Remove(path) | Step::Back { now: path, .. } | Step::Folder { now: path, .. } | Step::Restore { was: path, .. } | Step::Binned { was: path, .. } => path.to_lowercase(),
    };
    let all: HashSet<String> = steps.iter().map(key).collect();
    let mut seen = HashSet::new();
    steps.into_iter().filter(|s| { let key = key(s); !Path::new(&key).ancestors().skip(1).any(|a| all.contains(&*a.to_string_lossy())) && seen.insert(key) }).collect()
}

/// Encarga a Windows lo que diga `fill`. Dice si se hizo todo, y cómo deshacer lo que se hiciera.
fn perform(window: isize, flags: FILEOPERATION_FLAGS, fill: impl FnOnce(&IFileOperation) -> Result<()>) -> (bool, Vec<Step>) {
    perform_as(window, flags | FOF_ALLOWUNDO | FOFX_ADDUNDORECORD, fill)
}

fn perform_as(window: isize, flags: FILEOPERATION_FLAGS, fill: impl FnOnce(&IFileOperation) -> Result<()>) -> (bool, Vec<Step>) {
    let log = Rc::new(RefCell::new(Log::default()));
    let run = || -> Result<bool> {
        unsafe {
            let work: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            work.SetOwnerWindow(HWND(window as _))?;
            work.SetOperationFlags(flags)?;
            let watcher: IFileOperationProgressSink = Watcher(log.clone()).into();
            work.Advise(&watcher)?;
            fill(&work)?;
            work.PerformOperations()?;
            Ok(!work.GetAnyOperationsAborted()?.as_bool())
        }
    };
    let whole = run().unwrap_or(false);
    let steps = std::mem::take(&mut log.borrow_mut().steps);
    (whole, outermost(steps))
}

fn item(path: &str) -> Result<IShellItem> {
    unsafe { SHCreateItemFromParsingName(&HSTRING::from(path), None) }
}

fn split(path: &str) -> Option<(String, String)> {
    let path = Path::new(path);
    Some((path.parent()?.to_string_lossy().into_owned(), path.file_name()?.to_string_lossy().into_owned()))
}

/// Cambia el nombre con los avisos habituales de Windows (extensión, permisos, duplicados).
pub fn rename(window: isize, path: &str, name: &str) -> (bool, Vec<Step>) {
    perform(window, FILEOPERATION_FLAGS(0), |work| unsafe { work.RenameItem(&item(path)?, &HSTRING::from(name), None) })
}

/// Crea una carpeta; si hace falta permiso, lo pide Windows.
pub fn new_folder(window: isize, folder: &str, name: &str) -> (bool, Vec<Step>) {
    perform(window, FILEOPERATION_FLAGS(0), |work| unsafe { work.NewItem(&item(folder)?, 0x10, &HSTRING::from(name), None, None) })
}

/// Copia o mueve con los avisos de Windows.
pub fn transfer(window: isize, folder: &str, paths: &[String], cut: bool) -> (bool, Vec<Step>) {
    let here = paths.iter().all(|p| split(p).is_some_and(|(parent, _)| parent.trim_end_matches('\\').eq_ignore_ascii_case(folder.trim_end_matches('\\'))));
    if cut && here {
        return (true, vec![]);
    }
    let flags = FOF_NOCONFIRMMKDIR | if here { FOF_RENAMEONCOLLISION } else { FILEOPERATION_FLAGS(0) };
    perform(window, flags, |work| unsafe {
        let (target, items) = (item(folder)?, shell::items(paths)?);
        if cut { work.MoveItems(&items, &target) } else { work.CopyItems(&items, &target) }
    })
}

/// Si ese disco tiene papelera. En los demás, borrar es para siempre y lo pregunta Windows.
pub fn recycles(path: &str) -> bool {
    path.as_bytes().get(1) == Some(&b':') && path.is_char_boundary(2) && unsafe { GetDriveTypeW(&HSTRING::from(format!("{}\\", &path[..2]))) } == FIXED
}

/// El nombre de uno solo, o cuántos son.
fn called(paths: &[String]) -> String {
    match paths {
        [one] => format!("«{}»", split(one).map_or(one.clone(), |s| s.1)),
        all => tf!("{n} elementos", "{n} items", n = thousands(all.len())),
    }
}

/// Una pregunta antes de seguir. Se puede hacer desde cualquier hilo; entrar sin mirar es que no.
pub fn sure(window: isize, question: &str) -> bool {
    unsafe { MessageBoxW(Some(HWND(window as _)), &HSTRING::from(question), &HSTRING::from(t!("Eliminar", "Delete")), MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING) == IDYES }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum BusyChoice {
    Retry,
    Skip,
    Cancel,
}

/// Otro programa tiene abierto algo de lo que se borra: se dice cuál. Permite reintentar, omitir o cancelar.
fn ask_busy(window: isize, files: &[String], can_skip: bool) -> BusyChoice {
    let Some(first) = files.first() else { return BusyChoice::Cancel };
    let (name, who) = (split(first).map_or(first.clone(), |s| s.1), trash::who_has(files).join(", "));
    let text = if who.is_empty() {
        tf!("No se puede eliminar «{name}» porque otro programa lo está usando.\n\nCiérralo y pulsa Reintentar.", "“{name}” can't be deleted because another program is using it.\n\nClose it and press Retry.", name = name)
    } else {
        tf!("No se puede eliminar «{name}» porque está abierto en:\n\n{who}\n\nCiérralo y pulsa Reintentar.", "“{name}” can't be deleted because it's open in:\n\n{who}\n\nClose it and press Retry.", name = name, who = who)
    };
    if !can_skip {
        return if unsafe { MessageBoxW(Some(HWND(window as _)), &HSTRING::from(text), &HSTRING::from(t!("Eliminar", "Delete")), MB_RETRYCANCEL | MB_ICONWARNING) } == IDRETRY {
            BusyChoice::Retry
        } else {
            BusyChoice::Cancel
        };
    }
    let title = wide(t!("Eliminar", "Delete"));
    let body = wide(&text);
    let retry_label = wide(t!("Reintentar", "Try again"));
    let skip_label = wide(t!("Omitir", "Skip"));
    let cancel_label = wide(t!("Cancelar", "Cancel"));
    let buttons = [
        TASKDIALOG_BUTTON { nButtonID: IDRETRY.0, pszButtonText: retry_label.as_ptr() },
        TASKDIALOG_BUTTON { nButtonID: IDIGNORE.0, pszButtonText: skip_label.as_ptr() },
        TASKDIALOG_BUTTON { nButtonID: 2, pszButtonText: cancel_label.as_ptr() },
    ];
    let config = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: window as _,
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION,
        pszWindowTitle: title.as_ptr(),
        Anonymous1: TASKDIALOGCONFIG_0 { pszMainIcon: TD_WARNING_ICON },
        pszContent: body.as_ptr(),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: IDRETRY.0,
        Anonymous2: TASKDIALOGCONFIG_1 { pszFooterIcon: std::ptr::null() },
        ..unsafe { std::mem::zeroed() }
    };
    let mut chosen = 0i32;
    if unsafe { TaskDialogIndirect(&config, &mut chosen, std::ptr::null_mut(), std::ptr::null_mut()) } == 0 {
        return match chosen {
            x if x == IDRETRY.0 => BusyChoice::Retry,
            x if x == IDIGNORE.0 => BusyChoice::Skip,
            _ => BusyChoice::Cancel,
        };
    }
    match unsafe { MessageBoxW(Some(HWND(window as _)), &HSTRING::from(text), &HSTRING::from(t!("Eliminar", "Delete")), MB_CANCELTRYCONTINUE | MB_ICONWARNING) } {
        IDTRYAGAIN => BusyChoice::Retry,
        IDCONTINUE => BusyChoice::Skip,
        _ => BusyChoice::Cancel,
    }
}

/// Al omitir un archivo abierto dentro de una carpeta, baja a sus hijos para borrar todo lo demás salvo lo omitido.
fn expand_busy(busy: &[(String, String)], skipped: &HashSet<String>) -> Vec<String> {
    let mut next = Vec::new();
    for (item, _) in busy {
        if skipped.contains(&item.to_lowercase()) {
            continue;
        }
        let path = copy::long(item);
        if path.is_dir() {
            for entry in std::fs::read_dir(&path).into_iter().flatten().flatten() {
                let child = copy::plain(&entry.path());
                if !skipped.contains(&child.to_lowercase()) {
                    next.push(child);
                }
            }
        }
    }
    next
}

/// A la papelera, preguntando solo si la persona lo tiene así en Windows, o si algo no cabe. A Windows le queda lo suyo:
/// carpetas del sistema, permisos de administrador y lo que solo está en la nube.
pub fn recycle(window: isize, paths: &[String]) -> (bool, Vec<Step>) {
    if asks() && !sure(window, &tf!("¿Mover {what} a la papelera?", "Move {what} to the Recycle Bin?", what = called(paths))) {
        return (false, vec![]);
    }
    let (mut steps, mut paths) = (vec![], paths.to_vec());
    let (mut big, mut left, mut whole) = (vec![], vec![], true);
    let mut skipped: HashSet<String> = HashSet::new();
    loop {
        let done = trash::recycle_all(window, &paths);
        steps.extend(done.steps);
        if done.stopped {
            return (false, steps);
        }
        big.extend(done.big);
        left.extend(done.left);
        if done.busy.is_empty() {
            break;
        }
        // Si todos los bloqueados ya fueron omitidos al bajar por una carpeta, seguimos sin volver a preguntar.
        let new_files: Vec<String> = done.busy.iter().map(|(_, f)| f.clone()).filter(|f| !skipped.contains(&f.to_lowercase())).collect();
        if new_files.is_empty() {
            paths = expand_busy(&done.busy, &skipped);
            if paths.is_empty() {
                break;
            }
            continue;
        }
        let can_skip = !big.is_empty() || !left.is_empty() || done.busy.len() > 1 || done.busy.iter().any(|(p, f)| !p.eq_ignore_ascii_case(f) && copy::long(p).is_dir());
        match ask_busy(window, &new_files, can_skip) {
            BusyChoice::Retry => paths = done.busy.into_iter().map(|(p, _)| p).collect(),
            BusyChoice::Skip => {
                whole = false;
                for f in &new_files {
                    skipped.insert(f.to_lowercase());
                }
                paths = expand_busy(&done.busy, &skipped);
                if paths.is_empty() {
                    break;
                }
            }
            BusyChoice::Cancel => return (false, steps),
        }
    }
    if !big.is_empty() {
        let question = tf!("{what} no cabe en la papelera de ese disco, o está desactivada.\n\n¿Eliminar para siempre? No se puede deshacer.", "{what} won't fit in that drive's Recycle Bin, or it's turned off.\n\nDelete forever? This can't be undone.", what = called(&big));
        if sure(window, &question) {
            erase(window, &big);
        } else {
            whole = false;
        }
    }
    if !left.is_empty() {
        let (all, more) = perform(window, discreet(true), |work| unsafe { work.DeleteItems(&shell::items(&left)?) });
        steps.extend(more);
        whole &= all;
    }
    (whole, steps)
}

/// Saca cosas de la papelera: dónde están y dónde estaban. Devuelve lo devuelto, y cuántas no han podido volver.
pub fn give_back(window: isize, things: &[(String, String)]) -> (Vec<Step>, usize) {
    let (mut steps, mut clash, mut rest, mut lost) = (vec![], vec![], vec![], 0);
    let there = |path: &str| copy::long(path).symlink_metadata().is_ok();
    for (now, was) in things {
        match () {
            _ if was.is_empty() || !there(now) => lost += 1,
            _ if there(was) => clash.push((now, was)),
            _ if trash::restore(now, was).is_ok() => steps.push(Step::Remove(was.clone())),
            _ => rest.push((now, was)),
        }
    }
    if !clash.is_empty() {
        let was: Vec<String> = clash.iter().map(|c| c.1.clone()).collect();
        let question = tf!("En su carpeta ya hay algo con el mismo nombre: {what}.\n\n¿Restaurar con otro nombre?", "Something with the same name is already in its folder: {what}.\n\nRestore with another name?", what = called(&was));
        let other = unsafe { MessageBoxW(Some(HWND(window as _)), &HSTRING::from(question), &HSTRING::from(t!("Restaurar", "Restore")), MB_YESNO | MB_ICONQUESTION) == IDYES };
        for (now, was) in clash {
            let free = split(was).map(|(folder, name)| copy::plain(&copy::free_place(&copy::long(&folder), &name, copy::long(now).is_dir())));
            match free.filter(|_| other) {
                Some(free) if trash::restore(now, &free).is_ok() => steps.push(Step::Remove(free)),
                _ => lost += 1,
            }
        }
    }
    if !rest.is_empty() {
        // Sin permiso, o en otro disco: lo sigue Windows.
        undo(window, &rest.iter().map(|(now, was)| Step::Binned { now: now.to_string(), was: was.to_string() }).collect::<Vec<_>>());
        for (_, was) in rest {
            if there(was) { steps.push(Step::Remove(was.clone())) } else { lost += 1 }
        }
    }
    (steps, lost)
}

#[cfg(test)]
pub fn recycle_by_windows(window: isize, paths: &[String]) -> (bool, Vec<Step>) {
    perform(window, discreet(!asks()), |work| unsafe { work.DeleteItems(&shell::items(paths)?) })
}

pub fn erase_by_windows(window: isize, paths: &[String]) {
    perform_as(window, FOF_NOCONFIRMATION | FOFX_SHOWELEVATIONPROMPT, |work| unsafe { work.DeleteItems(&shell::items(paths)?) });
}

/// Para siempre, y ya se ha preguntado. Lo que pide permiso lo sigue Windows, que lo explica. Dice si se ha borrado todo.
pub fn erase(window: isize, paths: &[String]) -> bool {
    let all: Vec<(String, bool)> = paths.iter().map(|p| (p.clone(), copy::long(p).is_dir())).collect();
    let mut wanted: Vec<PathBuf> = paths.iter().map(|p| copy::long(p)).collect();
    loop {
        let done = trash::wipe_all(window, &wanted);
        if done.stopped || done.left.is_empty() {
            break;
        }
        if done.busy.is_empty() {
            erase_by_windows(window, &done.left.iter().map(|p| copy::plain(p)).collect::<Vec<_>>());
            break;
        }
        let can_skip = done.left.len() > 1 || done.left.iter().any(|p| p.is_dir());
        if ask_busy(window, &done.busy, can_skip) != BusyChoice::Retry {
            break;
        }
        wanted = done.left;
    }
    trash::forget_all(paths);
    trash::tell_gone(&all);
    wanted.iter().all(|p| p.symlink_metadata().is_err())
}

fn discreet(quiet: bool) -> FILEOPERATION_FLAGS {
    FOFX_RECYCLEONDELETE | FOF_WANTNUKEWARNING | if quiet { FOF_NOCONFIRMATION } else { FILEOPERATION_FLAGS(0) }
}

fn asks() -> bool {
    let mut state = SHELLSTATEA::default();
    unsafe { SHGetSetSettings(Some(&mut state), SSF_NOCONFIRMRECYCLE, false) };
    // El tercer bit es «no preguntar».
    state._bitfield1 & 4 == 0
}

#[derive(PartialEq, Debug)]
pub enum Outcome {
    /// Cuántas cosas ya no estaban donde se dejaron.
    Done(usize),
    /// No quedaba nada que deshacer.
    Nothing,
    /// La persona lo canceló, o Windows no pudo.
    Stopped,
}

/// Deshace, empezando por lo último.
pub fn undo(window: isize, steps: &[Step]) -> Outcome {
    let there = |path: &str| copy::long(path).symlink_metadata().is_ok();
    let (mut missing, mut whole, mut any) = (0, true, false);
    let mut gone: [Vec<String>; 2] = Default::default();
    let mut moves = Vec::new();
    for step in steps.iter().rev() {
        match step {
            Step::Remove(path) if there(path) => gone[recycles(path) as usize].push(path.clone()),
            Step::Back { now, was } if there(now) => moves.extend(item(now).ok().zip(split(was)).map(|(i, w)| (i, w, split(now).map(|n| n.0)))),
            Step::Restore { id, was } => {
                let found = unsafe { SHCreateItemFromIDList::<IShellItem>(id.as_ptr().cast::<ITEMIDLIST>()) }.ok();
                match found.filter(|i| path_of(i).is_some_and(|p| there(&p))).zip(split(was)) {
                    Some((item, was)) => moves.push((item, was, None)),
                    None => missing += 1,
                }
            }
            Step::Binned { now, was } if there(now) => {
                if trash::restore(now, was).is_ok() {
                    any = true;
                } else {
                    moves.extend(item(now).ok().zip(split(was)).map(|(i, w)| (i, w, None)));
                }
            }
            Step::Folder { .. } => {}
            _ => missing += 1,
        }
    }
    let [asking, quiet] = gone;
    for (paths, quiet) in [(quiet, true), (asking, false)] {
        if !paths.is_empty() {
            any = true;
            whole &= perform(window, if quiet { discreet(true) } else { FILEOPERATION_FLAGS(0) }, |work| unsafe { work.DeleteItems(&shell::items(&paths)?) }).0;
        }
    }
    if !moves.is_empty() {
        any = true;
        // Sin contestar por la persona: si ahora hay otro con ese nombre, Windows pregunta.
        whole &= perform(window, FOF_NOCONFIRMMKDIR, |work| {
            for (what, (folder, name), from) in &moves {
                if from.as_ref().is_some_and(|f| f.eq_ignore_ascii_case(folder)) {
                    unsafe { work.RenameItem(what, &HSTRING::from(name), None)? };
                    continue;
                }
                let _ = std::fs::create_dir_all(copy::long(folder));
                unsafe { work.MoveItem(what, &item(folder)?, &HSTRING::from(name), None)? };
            }
            Ok(())
        })
        .0;
    }
    // Lo que haya devuelto Windows ya no necesita ficha.
    for step in steps {
        if let Step::Binned { now, .. } = step {
            trash::forget(now);
        }
    }
    // Ya sin lo suyo dentro, y de dentro afuera. Con algo más, Windows no la quita.
    for step in steps.iter().rev() {
        if let Step::Folder { now, was } = step {
            if let Some(was) = was {
                let _ = std::fs::create_dir_all(copy::long(was));
            }
            any |= std::fs::remove_dir(copy::long(now)).is_ok();
        }
    }
    match () {
        _ if !any => Outcome::Nothing,
        _ if whole => Outcome::Done(missing),
        _ => Outcome::Stopped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn zone(name: &str) -> PathBuf {
        shell::start();
        let folder = std::env::temp_dir().join(format!("rastro-deshacer-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(folder.join("a/dentro")).unwrap();
        fs::create_dir_all(folder.join("b/dentro")).unwrap();
        fs::write(folder.join("a/x ñ.txt"), "equis").unwrap();
        fs::write(folder.join("a/dentro/y.txt"), "i griega").unwrap();
        fs::write(folder.join("b/dentro/suyo.txt"), "de antes").unwrap();
        // En Windows CI `temp_dir` puede llevar ruta corta 8.3 (RUNNER~1), mientras el shell devuelve la larga.
        PathBuf::from(crate::copy::plain(&fs::canonicalize(&folder).unwrap()))
    }

    fn text(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn what_windows_does_can_be_undone() {
        let folder = zone("todo");
        let at = |p: &str| text(&folder.join(p.replace('/', "\\")));
        let (done, steps) = rename(0, &at("a/x ñ.txt"), "z.txt");
        assert!(done && folder.join("a/z.txt").exists());
        assert_eq!(undo(0, &steps), Outcome::Done(0));
        assert!(folder.join("a/x ñ.txt").exists() && !folder.join("a/z.txt").exists());

        let (done, steps) = transfer(0, &at("b"), &[at("a/x ñ.txt")], true);
        assert!(done && folder.join("b/x ñ.txt").exists() && !folder.join("a/x ñ.txt").exists());
        assert_eq!(undo(0, &steps), Outcome::Done(0));
        assert!(folder.join("a/x ñ.txt").exists() && !folder.join("b/x ñ.txt").exists());

        let (done, steps) = recycle(0, &[at("a/x ñ.txt"), at("a/dentro")]);
        assert!(done && !folder.join("a/x ñ.txt").exists() && !folder.join("a/dentro").exists(), "{steps:?}");
        assert_eq!(steps.len(), 2);
        assert_eq!(undo(0, &steps), Outcome::Done(0));
        assert_eq!(fs::read(folder.join("a/x ñ.txt")).unwrap(), b"equis");
        assert_eq!(fs::read(folder.join("a/dentro/y.txt")).unwrap(), b"i griega");
        assert_eq!(undo(0, &steps), Outcome::Nothing);

        let (done, steps) = new_folder(0, &at("a"), "Nueva");
        assert!(done && folder.join("a/Nueva").is_dir());
        assert_eq!(undo(0, &steps), Outcome::Done(0));
        assert!(!folder.join("a/Nueva").exists());
        trash::tidy(&folder);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn undoing_never_takes_what_was_there_before() {
        let folder = zone("antes");
        let at = |p: &str| text(&folder.join(p));
        // "dentro" ya existía en el destino: se juntan.
        let (_, steps) = perform(0, FOF_NOCONFIRMATION, |work| unsafe { work.CopyItems(&shell::items(&[at("a\\dentro")])?, &item(&at("b"))?) });
        assert!(folder.join("b/dentro/y.txt").exists());
        assert_eq!(steps, [Step::Remove(at("b\\dentro\\y.txt"))]);
        assert_eq!(undo(0, &steps), Outcome::Done(0));
        assert!(!folder.join("b/dentro/y.txt").exists());
        assert_eq!(fs::read(folder.join("b/dentro/suyo.txt")).unwrap(), b"de antes");
        trash::tidy(&folder);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn only_the_outermost_is_kept() {
        let steps = vec![Step::Remove(r"C:\a\b\c".into()), Step::Remove(r"C:\A\b".into()), Step::Remove(r"C:\a\bc".into())];
        assert_eq!(outermost(steps.clone()), steps[1..]);
    }

    #[test]
    fn skipping_a_busy_file_keeps_deleting_its_siblings() {
        let folder = zone("omitir");
        let locked = text(&folder.join("a\\x ñ.txt"));
        let skipped = HashSet::from([locked.to_lowercase()]);
        let next = expand_busy(&[(text(&folder.join("a")), locked.clone())], &skipped);
        assert_eq!(next, [text(&folder.join("a\\dentro"))]);
        // Un archivo suelto ya omitido no vuelve a entrar.
        assert!(expand_busy(&[(locked.clone(), locked)], &skipped).is_empty());
        fs::remove_dir_all(folder).unwrap();
    }
}
