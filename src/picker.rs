//! La ventana de elegir una carpeta. La de Windows carga medio Explorador antes de salir; esta solo lee la carpeta.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    ffi::c_void,
    mem::{size_of, zeroed},
    fs, io,
    path::Path,
    ptr::{null, null_mut},
    rc::Rc,
    thread,
};

use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL},
        System::LibraryLoader::GetModuleHandleW,
        UI::{Controls::*, HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
    core::PCWSTR,
    w,
};

use crate::{
    app::{App, Event},
    disk,
    folder::{self, Key, Place, Row, wide},
    guard, settings, shell,
    style::{self, Theme, date, draw, fill, round, short_size},
    undo::{self, Undo},
    window::{desktop_icon, known_folder, text_at, text_in, tidy},
};

const DO: usize = 1;
const CLOSE: usize = 2;
const LIST: usize = 10;
const PLACES: usize = 11;
const PATH: usize = 12;
const BACK: usize = 13;
const UP: usize = 14;
const NEW: usize = 15;
/// Solo en el clic derecho.
const OPEN_IT: usize = 20;
const TAKE_IT: usize = 21;
const RENAME: usize = 22;
const DELETE: usize = 23;
const REFRESH: usize = 24;
const COPY_PATH: usize = 25;
const PROPERTIES: usize = 26;
const WM_NEWS: u32 = WM_APP;
/// Cambiar el nombre, ya fuera del aviso de la lista.
const WM_NAME: u32 = WM_APP + 1;

const WIDTH: i32 = 820;
const HEIGHT: i32 = 560;
const SMALLEST: (i32, i32) = (620, 380);
const TOP: i32 = 64;
const FOOT: i32 = 64;
const SIDE: i32 = 210;
const ROW: i32 = 32;

/// Lo que cuentan los otros hilos.
enum News {
    /// Las carpetas de la que se pidió con ese número, o por qué no se pudo entrar.
    Read(u32, String, Result<Vec<Row>, String>),
    Drives(Vec<Row>),
    /// Icono de una ruta. El de la vacía es el del equipo, y el de `*`, el de cualquier carpeta.
    Icon(String, isize),
    /// Se ha borrado algo de esta carpeta.
    Changed(String),
}

/// Para mandar noticias a la ventana desde otro hilo.
#[derive(Clone, Copy)]
struct Teller(isize);

impl Teller {
    fn say(self, news: News) {
        let news = Box::into_raw(Box::new(news));
        unsafe {
            if PostMessageW(self.0 as HWND, WM_NEWS, 0, news as isize) == 0 {
                drop(Box::from_raw(news));
            }
        }
    }
}

type Then = Box<dyn FnOnce(String)>;

struct Picker {
    app: &'static App,
    window: HWND,
    owner: HWND,
    /// Qué hacer con la elegida.
    then: Cell<Option<Then>>,
    /// Vacía en «Este equipo».
    now: RefCell<String>,
    rows: RefCell<Vec<Row>>,
    /// Nombre y ruta de cada sitio de la izquierda.
    places: RefCell<Vec<(String, String)>>,
    /// Cuántos no son discos.
    fixed: usize,
    before: RefCell<Vec<String>>,
    /// Lo pedido es volver a la anterior.
    returning: Cell<bool>,
    /// El número de lo último que se ha pedido, y si aún no ha llegado.
    asked: Cell<u32>,
    waiting: Cell<bool>,
    /// La que hay que dejar elegida al llegar, y si hay que ponerle nombre.
    next: RefCell<String>,
    name_next: Cell<bool>,
    naming: Cell<bool>,
    /// La fila a la que se está poniendo nombre.
    editing: Cell<Option<usize>>,
    /// Fila y nombre nuevo.
    named: RefCell<Option<(usize, String)>>,
    /// Lo que tenía el teclado al irse a otra ventana.
    focus: Cell<HWND>,
    problem: RefCell<String>,
    icons: RefCell<HashMap<String, isize>>,
    theme: Theme,
    dpi: u32,
    fonts: [HFONT; 3],
    field: HBRUSH,
}

thread_local!(static OPEN: RefCell<Option<Rc<Picker>>> = const { RefCell::new(None) });

fn current() -> Option<Rc<Picker>> {
    OPEN.with(|o| o.borrow().clone())
}

pub fn takes(message: &MSG) -> bool {
    let Some(picker) = current() else { return false };
    unsafe {
        if message.hwnd != picker.window && IsChild(picker.window, message.hwnd) == 0 {
            return false;
        }
        if SendMessageW(picker.control(LIST), LVM_GETEDITCONTROL, 0, 0) != 0 {
            // Entrar y Esc son del nombre que se está escribiendo.
            TranslateMessage(message);
            DispatchMessageW(message);
            return true;
        }
        (matches!(message.message, WM_KEYDOWN | WM_SYSKEYDOWN) && picker.key(message.hwnd, message.wParam as u16)) || IsDialogMessageW(picker.window, message) != 0
    }
}

/// Se dibujan en la otra ventana y en esta: aquí, del tamaño justo.
fn icon(system: i32) -> isize {
    unsafe {
        let mut info: SHFILEINFOW = zeroed();
        let list = SHGetFileInfoW(w!("a"), FILE_ATTRIBUTE_NORMAL, &mut info, size_of::<SHFILEINFOW>() as u32, SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES | SHGFI_SMALLICON);
        ImageList_GetIcon(list as HIMAGELIST, system, ILD_TRANSPARENT) as isize
    }
}

fn icon_index(path: &str) -> Option<i32> {
    unsafe {
        if path.is_empty() {
            let mut info = SHSTOCKICONINFO { cbSize: size_of::<SHSTOCKICONINFO>() as u32, ..zeroed() };
            return (SHGetStockIconInfo(SIID_DESKTOPPC, SHGSI_SYSICONINDEX | SHGSI_SMALLICON, &mut info) >= 0).then_some(info.iSysImageIndex);
        }
        let mut info: SHFILEINFOW = zeroed();
        let any = if path == "*" { SHGFI_USEFILEATTRIBUTES } else { 0 };
        let name = if path == "*" { wide("carpeta") } else { wide(path) };
        let ok = SHGetFileInfoW(name.as_ptr(), FILE_ATTRIBUTE_DIRECTORY, &mut info, size_of::<SHFILEINFOW>() as u32, SHGFI_SYSICONINDEX | SHGFI_SMALLICON | any);
        (ok != 0).then_some(info.iIcon)
    }
}

/// Las carpetas que hay dentro, por nombre.
fn inside(folder: &str) -> Result<Vec<Row>, String> {
    let mut rows = folder::read(folder, folder::shows_hidden()).map_err(|error| match error.kind() {
        std::io::ErrorKind::PermissionDenied => t!("Windows no te deja entrar en esa carpeta", "Windows doesn't let you open that folder").to_owned(),
        _ => tf!("No se encuentra «{name}»", "“{name}” wasn't found", name = folder),
    })?;
    rows.retain(|r| r.dir);
    folder::sort(&mut rows, Key::Name, false);
    Ok(rows)
}

/// Pregunta por una carpeta, empezando en `start`. `then` solo se llama si se elige alguna.
pub fn open(owner: HWND, app: &'static App, title: &str, button: &str, start: &str, then: impl FnOnce(String) + 'static) {
    unsafe {
        if let Some(open) = current() {
            SetForegroundWindow(open.window);
            return;
        }
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hIcon: LoadIconW(instance, 1 as _),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: w!("RastroElegir"),
            ..zeroed()
        };
        RegisterClassExW(&class);
        let (style, dpi) = (WS_CAPTION | WS_SYSMENU | WS_POPUP | WS_THICKFRAME | WS_CLIPCHILDREN, GetDpiForWindow(owner));
        let px = |units: i32| units * dpi as i32 / 96;
        let mut area = RECT { left: 0, top: 0, right: px(WIDTH), bottom: px(HEIGHT) };
        AdjustWindowRectExForDpi(&mut area, style, 0, 0, dpi);
        let mut over: RECT = zeroed();
        GetWindowRect(owner, &mut over);
        let (across, tall) = (area.right - area.left, area.bottom - area.top);
        let window = CreateWindowExW(0, class.lpszClassName, wide(title).as_ptr(), style, (over.left + over.right - across) / 2, ((over.top + over.bottom - tall) / 2).max(0), across, tall, owner, null_mut(), instance, null());
        if window.is_null() {
            return;
        }
        let theme = style::theme();
        for (what, value) in [(DWMWA_USE_IMMERSIVE_DARK_MODE, theme.dark as u32), (DWMWA_CAPTION_COLOR, theme.bar)] {
            DwmSetWindowAttribute(window, what as u32, &value as *const _ as *const c_void, 4);
        }
        let fonts = [
            style::font(window, px(12), &["Segoe UI Variable Text", "Segoe UI"]),
            style::font(window, px(13), &["Segoe UI Variable Text", "Segoe UI"]),
            style::font(window, px(14), &["Segoe Fluent Icons", "Segoe MDL2 Assets"]),
        ];
        // El orden es el del tabulador.
        let child = |class: PCWSTR, text: &str, style: u32, id: usize| {
            let control = CreateWindowExW(0, class, wide(text).as_ptr(), WS_CHILD | WS_VISIBLE | WS_TABSTOP | style, 0, 0, 0, 0, window, id as HMENU, instance, null());
            SendMessageW(control, WM_SETFONT, fonts[1] as usize, 0);
            style::dress(control, theme.dark, (w!("DarkMode_Explorer"), w!("Explorer")));
            control
        };
        child(w!("BUTTON"), t!("Atrás", "Back"), 0, BACK);
        child(w!("BUTTON"), t!("Subir", "Up"), 0, UP);
        let path = child(w!("EDIT"), "", ES_AUTOHSCROLL as u32, PATH);
        SendMessageW(path, EM_SETCUEBANNER, 1, tw!("Escribe una ruta o elige abajo", "Type a path or choose below") as isize);
        child(w!("BUTTON"), t!("Nueva carpeta", "New folder"), 0, NEW);
        for (id, name, edits, color) in [(PLACES, t!("Sitios", "Places"), 0, theme.bar), (LIST, t!("Carpetas", "Folders"), LVS_EDITLABELS, theme.content)] {
            let list = child(WC_LISTVIEWW, name, LVS_REPORT | LVS_OWNERDATA | LVS_NOCOLUMNHEADER | LVS_SHOWSELALWAYS | LVS_SINGLESEL | edits, id);
            SendMessageW(list, LVM_SETEXTENDEDLISTVIEWSTYLE, 0, (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize);
            for (what, color) in [(LVM_SETBKCOLOR, color), (LVM_SETTEXTBKCOLOR, CLR_NONE as u32), (LVM_SETTEXTCOLOR, theme.text)] {
                SendMessageW(list, what, 0, color as isize);
            }
            // El alto de las filas lo manda el tamaño de los iconos, y el ancho, dónde sale el nombre al cambiarlo. La lista los libera.
            SendMessageW(list, LVM_SETIMAGELIST, LVSIL_SMALL as usize, ImageList_Create(px(32), px(ROW), ILC_COLOR32, 1, 0));
            let column = LVCOLUMNW { mask: LVCF_WIDTH, cx: px(100), ..zeroed() };
            SendMessageW(list, LVM_INSERTCOLUMNW, 0, &column as *const _ as isize);
        }
        child(w!("BUTTON"), button, BS_DEFPUSHBUTTON as u32, DO);
        child(w!("BUTTON"), t!("Cancelar", "Cancel"), 0, CLOSE);

        let known = [
            (t!("Escritorio", "Desktop"), &FOLDERID_Desktop),
            (t!("Descargas", "Downloads"), &FOLDERID_Downloads),
            (t!("Documentos", "Documents"), &FOLDERID_Documents),
            (t!("Imágenes", "Pictures"), &FOLDERID_Pictures),
            (t!("Música", "Music"), &FOLDERID_Music),
            (t!("Vídeos", "Videos"), &FOLDERID_Videos),
        ];
        let mut places: Vec<(String, String)> = known.into_iter().filter_map(|(name, id)| Some((name.to_owned(), known_folder(id)?))).collect();
        places.extend(settings::favorites().into_iter().map(|path| (Place::of(&path).title(), path)));
        places.push((Place::Computer.title(), String::new()));
        let picker = Rc::new(Picker {
            app,
            window,
            owner,
            then: Cell::new(Some(Box::new(then))),
            now: RefCell::default(),
            rows: RefCell::default(),
            fixed: places.len(),
            places: RefCell::new(places.clone()),
            before: RefCell::default(),
            returning: Cell::new(false),
            asked: Cell::new(0),
            waiting: Cell::new(false),
            next: RefCell::default(),
            name_next: Cell::new(false),
            naming: Cell::new(false),
            editing: Cell::new(None),
            named: RefCell::default(),
            focus: Cell::new(null_mut()),
            problem: RefCell::default(),
            icons: RefCell::default(),
            theme,
            dpi,
            fonts,
            field: CreateSolidBrush(theme.field),
        });
        OPEN.with(|o| *o.borrow_mut() = Some(picker.clone()));
        SetWindowSubclass(picker.control(LIST), Some(list_procedure), 1, 0);
        picker.layout();
        picker.count(PLACES, places.len());
        picker.go(start);
        let teller = Teller(window as isize);
        thread::spawn(move || {
            shell::start();
            let tell = |path: &str, index: Option<i32>| {
                let icon = index.map_or(0, icon);
                if icon != 0 {
                    teller.say(News::Icon(path.to_owned(), icon));
                }
            };
            tell("*", icon_index("*"));
            // El del escritorio, por su identidad: por su ruta a veces sale como una carpeta corriente.
            let desktop = known_folder(&FOLDERID_Desktop).unwrap_or_default();
            for (_, path) in &places {
                tell(path, if *path == desktop && !path.is_empty() { desktop_icon() } else { icon_index(path) });
            }
            let mut drives = Vec::new();
            folder::drives(|rows| {
                drives = rows.iter().map(|r| r.name.clone()).collect();
                teller.say(News::Drives(rows));
            });
            drives.iter().for_each(|path| tell(path, icon_index(path)));
        });
        EnableWindow(owner, 0);
        ShowWindow(window, SW_SHOWNORMAL);
        SetFocus(picker.control(LIST));
    }
}

impl Picker {
    fn px(&self, units: i32) -> i32 {
        units * self.dpi as i32 / 96
    }

    fn control(&self, id: usize) -> HWND {
        unsafe { GetDlgItem(self.window, id as i32) }
    }

    fn area(&self) -> RECT {
        unsafe {
            let mut all: RECT = zeroed();
            GetClientRect(self.window, &mut all);
            all
        }
    }

    /// El recuadro de la ruta.
    fn path_box(&self) -> RECT {
        RECT { left: self.px(92), top: self.px(16), right: self.area().right - self.px(16 + 130 + 8), bottom: self.px(48) }
    }

    fn layout(&self) {
        let (all, path) = (self.area(), self.path_box());
        let (low, high) = (all.bottom - self.px(48), self.px(32));
        let place = |id: usize, x: i32, y: i32, w: i32, h: i32| unsafe { _ = SetWindowPos(self.control(id), null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE) };
        place(BACK, self.px(12), path.top, self.px(36), high);
        place(UP, self.px(50), path.top, self.px(36), high);
        place(PATH, path.left + self.px(10), path.top + self.px(7), path.right - path.left - self.px(20), self.px(18));
        place(NEW, path.right + self.px(8), path.top, self.px(130), high);
        let (top, tall) = (self.px(TOP) + 1, all.bottom - self.px(TOP + FOOT) - 1);
        place(PLACES, self.px(6), top + self.px(6), self.px(SIDE - 12), tall - self.px(8));
        place(LIST, self.px(SIDE) + 1, top, all.right - self.px(SIDE) - 1, tall);
        place(CLOSE, all.right - self.px(16 + 110), low, self.px(110), high);
        place(DO, all.right - self.px(16 + 110 + 8 + 150), low, self.px(150), high);
        self.stretch(PLACES);
        self.stretch(LIST);
        unsafe { RedrawWindow(self.window, null(), null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN) };
    }

    /// La columna, hasta el borde.
    fn stretch(&self, id: usize) {
        unsafe {
            let mut area: RECT = zeroed();
            GetClientRect(self.control(id), &mut area);
            SendMessageW(self.control(id), LVM_SETCOLUMNWIDTH, 0, area.right as isize);
        }
    }

    fn count(&self, id: usize, rows: usize) {
        unsafe { SendMessageW(self.control(id), LVM_SETITEMCOUNT, rows, 0) };
        self.stretch(id);
    }

    /// Deja elegida una fila; ninguna si no la hay.
    fn choose(&self, at: Option<usize>) {
        unsafe {
            let list = self.control(LIST);
            let set = |at: usize, state: u32, mask: u32| {
                let item = LVITEMW { state, stateMask: mask, ..zeroed() };
                SendMessageW(list, LVM_SETITEMSTATE, at, &item as *const _ as isize);
            };
            set(usize::MAX, 0, LVIS_SELECTED);
            // El teclado empieza en la primera, pero sin elegirla: el destino es la carpeta abierta.
            set(at.unwrap_or(0), if at.is_some() { LVIS_SELECTED | LVIS_FOCUSED } else { LVIS_FOCUSED }, LVIS_SELECTED | LVIS_FOCUSED);
            SendMessageW(list, LVM_ENSUREVISIBLE, at.unwrap_or(0), 0);
        }
    }

    fn chosen(&self) -> Option<Row> {
        let at = unsafe { SendMessageW(self.control(LIST), LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize) };
        usize::try_from(at).ok().and_then(|at| self.rows.borrow().get(at).cloned())
    }

    /// La carpeta que se entregaría: la elegida en la lista o, si no hay, la abierta.
    fn target(&self) -> Option<String> {
        let path = self.chosen().map_or_else(|| self.now.borrow().clone(), |r| r.path());
        (!self.waiting.get() && !path.is_empty() && !guard::covers(&path)).then_some(path)
    }

    /// Pide lo que hay en una carpeta. Hasta que llega se sigue viendo la de antes.
    fn go(&self, folder: &str) {
        let (number, teller, folder) = (self.asked.get() + 1, Teller(self.window as isize), folder.to_owned());
        self.asked.set(number);
        self.waiting.set(true);
        self.returning.set(false);
        self.problem.borrow_mut().clear();
        thread::spawn(move || {
            if folder.is_empty() {
                return folder::drives(|rows| teller.say(News::Read(number, String::new(), Ok(rows))));
            }
            let rows = inside(&folder);
            teller.say(News::Read(number, folder, rows));
        });
        // Casi siempre llega antes de que dé tiempo a verlo.
        unsafe { SetTimer(self.window, 1, 150, None) };
        self.refresh();
    }

    fn up(&self) {
        let now = self.now.borrow().clone();
        if let Some(up) = Place::of(&now).up() {
            *self.next.borrow_mut() = now;
            self.go(up.folder());
        }
    }

    fn back(&self) {
        let last = self.before.borrow().last().cloned();
        if let Some(last) = last {
            *self.next.borrow_mut() = self.now.borrow().clone();
            self.go(&last);
            self.returning.set(true);
        }
    }

    fn news(&self, news: News) {
        match news {
            News::Read(number, ..) if number != self.asked.get() => {}
            News::Read(_, folder, Ok(rows)) => {
                let kept = self.chosen().map(|r| r.path());
                let before = self.now.replace(folder.clone());
                let moved = self.waiting.replace(false);
                if before != folder {
                    let mut old = self.before.borrow_mut();
                    if self.returning.get() {
                        old.pop();
                    } else if !before.is_empty() || !self.rows.borrow().is_empty() {
                        old.push(before);
                    }
                }
                let next = self.next.take();
                // Los discos llegan otra vez cuando despiertan: que no se pierda el elegido.
                let next = if moved { next } else { kept.unwrap_or_default() };
                let at = rows.iter().position(|r| r.path().eq_ignore_ascii_case(&next));
                let count = rows.len();
                *self.rows.borrow_mut() = rows;
                self.count(LIST, count);
                self.choose(at);
                if moved {
                    // De una ruta larga importa el final.
                    unsafe {
                        SetWindowTextW(self.control(PATH), wide(&folder).as_ptr());
                        SendMessageW(self.control(PATH), EM_SETSEL, i32::MAX as usize, i32::MAX as isize);
                        SendMessageW(self.control(PATH), EM_SCROLLCARET, 0, 0);
                    }
                }
                if let (true, Some(at)) = (self.name_next.take(), at) {
                    self.start_name(at);
                }
            }
            News::Read(_, folder, Err(problem)) => {
                self.waiting.set(false);
                self.next.take();
                self.name_next.set(false);
                // La de empezar no está: algo hay que enseñar.
                if self.now.borrow().is_empty() && self.rows.borrow().is_empty() && !folder.is_empty() {
                    self.go("");
                }
                *self.problem.borrow_mut() = problem;
            }
            News::Drives(rows) => {
                let count = {
                    let mut places = self.places.borrow_mut();
                    places.truncate(self.fixed);
                    places.extend(rows.into_iter().map(|r| (r.label, r.name)));
                    places.len()
                };
                self.count(PLACES, count);
            }
            News::Changed(folder) => {
                // Un nombre a medio escribir no se pierde por esto.
                if self.editing.get().is_none() && !self.waiting.get() && *self.now.borrow() == folder {
                    return self.reload();
                }
            }
            News::Icon(path, icon) => {
                if let Some(old) = self.icons.borrow_mut().insert(path, icon) {
                    unsafe { DestroyIcon(old as HICON) };
                }
            }
        }
        self.refresh();
    }

    /// Pone al día los botones y lo que se lee abajo.
    fn refresh(&self) {
        let (here, target) = (self.now.borrow().clone(), self.target());
        unsafe {
            for (id, on) in [(DO, target.is_some()), (UP, !here.is_empty()), (BACK, !self.before.borrow().is_empty()), (NEW, !here.is_empty() && !guard::covers(&here))] {
                let control = self.control(id);
                if IsWindowEnabled(control) != on as i32 {
                    // Mientras se lee, el foco no se va a ninguna parte.
                    if !on && GetFocus() == control {
                        SetFocus(self.control(LIST));
                    }
                    EnableWindow(control, on as i32);
                }
            }
            let mut foot = self.area();
            foot.top = foot.bottom - self.px(FOOT);
            InvalidateRect(self.window, &foot, 0);
            InvalidateRect(self.control(LIST), null(), 0);
            InvalidateRect(self.control(PLACES), null(), 0);
        }
    }

    fn summary(&self) -> String {
        let problem = self.problem.borrow();
        if !problem.is_empty() {
            return problem.clone();
        }
        match self.target() {
            Some(path) => tf!("Destino: {folder}", "Destination: {folder}", folder = path),
            None if self.waiting.get() => String::new(),
            None if self.now.borrow().is_empty() => t!("Elige un disco o una carpeta", "Choose a drive or a folder").into(),
            None => t!("En esta carpeta solo se puede mirar y copiar", "In this folder you can only look and copy").into(),
        }
    }

    /// Entra en la carpeta señalada.
    fn enter(&self, list: usize) {
        let at = unsafe { SendMessageW(self.control(list), LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize) } as usize;
        let path = if list == LIST { self.rows.borrow().get(at).map(Row::path) } else { self.places.borrow().get(at).map(|p| p.1.clone()) };
        if let Some(path) = path {
            self.go(&path);
        }
    }

    /// La ruta escrita, sin la barra del final salvo en la raíz de un disco.
    fn written(&self) -> String {
        let text = folder::typed_path(&text_in(self.control(PATH)));
        if text.len() > 3 { text.trim_end_matches('\\').to_owned() } else { text }
    }

    fn typed(&self) {
        let text = &self.written();
        if text.is_empty() || Path::new(text).is_absolute() {
            self.go(text);
        } else {
            *self.problem.borrow_mut() = tf!("No se encuentra «{name}»", "“{name}” wasn't found", name = text);
            self.refresh();
        }
    }

    /// Las teclas que un diálogo corriente no tiene.
    fn key(&self, from: HWND, key: u16) -> bool {
        let held = |key: u16| unsafe { GetKeyState(key as i32) < 0 };
        let list = [LIST, PLACES].into_iter().find(|id| self.control(*id) == from);
        match key {
            VK_RETURN if held(VK_CONTROL) => self.finish(),
            VK_RETURN if from == self.control(PATH) => self.typed(),
            VK_RETURN if list.is_some_and(|l| l == PLACES || self.chosen().is_some()) => self.enter(list.unwrap()),
            VK_UP if held(VK_MENU) => self.up(),
            VK_LEFT if held(VK_MENU) => self.back(),
            VK_BACK if list.is_some() => self.up(),
            VK_F5 => self.reload(),
            VK_F2 if list == Some(LIST) => self.command(RENAME),
            VK_DELETE if list == Some(LIST) => self.command(DELETE),
            _ => return false,
        }
        true
    }

    fn reload(&self) {
        let now = self.now.borrow().clone();
        *self.next.borrow_mut() = self.chosen().map(|r| r.path()).unwrap_or_default();
        self.go(&now);
    }

    fn complain(&self, problem: String) {
        *self.problem.borrow_mut() = problem;
        self.refresh();
    }

    fn new_folder(&self) {
        let folder = self.now.borrow().clone();
        if folder.is_empty() {
            return;
        }
        let name = folder::free_name(&folder, t!("Nueva carpeta", "New folder"));
        let path = Path::new(&folder).join(&name);
        // Windows, solo si hay que pedir permiso: su motor tarda más.
        let done = match fs::create_dir(&path) {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => undo::new_folder(self.window as isize, &folder, &name).0,
            result => result.is_ok(),
        };
        if !done {
            return self.complain(t!("No se pudo crear la carpeta", "Couldn't create the folder").into());
        }
        // Mientras se creaba se puede haber cambiado de carpeta.
        if *self.now.borrow() == folder {
            self.go(&folder);
            *self.next.borrow_mut() = path.to_string_lossy().into_owned();
            self.name_next.set(true);
        }
    }

    /// Abre el cuadro del nombre en su fila.
    fn start_name(&self, at: usize) {
        unsafe {
            SetFocus(self.control(LIST));
            self.naming.set(true);
            SendMessageW(self.control(LIST), LVM_EDITLABELW, at, 0);
            self.naming.set(false);
        }
    }

    fn rename(&self, at: usize, name: &str) {
        let Some(row) = self.rows.borrow().get(at).cloned() else { return };
        let name = name.trim().trim_end_matches(['.', ' ']);
        if name.is_empty() || name == row.name {
            return;
        }
        if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
            return self.complain(t!("Ese nombre no vale", "That name can't be used").into());
        }
        let path = format!("{}{name}", row.folder);
        // Cambiar solo mayúsculas no choca con nadie.
        if name.to_lowercase() != row.name.to_lowercase() && fs::symlink_metadata(&path).is_ok() {
            return self.complain(tf!("Ya existe «{name}»", "“{name}” already exists", name = name));
        }
        let done = match fs::rename(row.path(), &path) {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => undo::rename(self.window as isize, &row.path(), name).0,
            result => result.is_ok(),
        };
        if !done {
            return self.complain(t!("Ese nombre no vale", "That name can't be used").into());
        }
        let now = self.now.borrow().clone();
        self.go(&now);
        *self.next.borrow_mut() = path;
    }

    /// A la papelera; donde no la hay, para siempre y preguntando.
    fn delete(&self, row: &Row) {
        let (paths, app, window, teller) = (vec![row.path()], self.app, self.window as isize, Teller(self.window as isize));
        let bin = undo::recycles(&paths[0]);
        if !bin {
            let question = tf!("¿Eliminar «{name}» para siempre? No se puede deshacer.", "Delete “{name}” forever? This can't be undone.", name = row.name);
            if unsafe { MessageBoxW(self.window, wide(&question).as_ptr(), tw!("Eliminar", "Delete"), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) } != IDYES {
                return;
            }
        }
        let folder = self.now.borrow().clone();
        undo::apart(move || {
            let undo = if bin {
                Undo::of(t!("eliminar", "delete"), undo::recycle(window, &paths).1)
            } else {
                undo::erase(window, &paths);
                None
            };
            app.send(Event::Did(undo));
            teller.say(News::Changed(folder));
        });
    }

    /// Lo del clic derecho y sus teclas, sobre lo elegido en la lista.
    fn command(&self, command: usize) {
        let editable = !self.waiting.get() && !self.now.borrow().is_empty() && !guard::covers(&self.now.borrow());
        let row = self.chosen().filter(|_| editable);
        match (command, row) {
            (NEW, _) if editable => self.new_folder(),
            (REFRESH, _) => self.reload(),
            (TAKE_IT, _) => self.finish(),
            (DELETE, Some(row)) => self.delete(&row),
            (RENAME, Some(_)) => {
                let at = unsafe { SendMessageW(self.control(LIST), LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize) };
                self.start_name(at as usize);
            }
            _ => {}
        }
    }

    /// `at`, en la pantalla; `None` si se pidió con el teclado.
    fn menu(&self, id: usize, at: Option<POINT>) {
        let list = self.control(id);
        let (row, at) = unsafe {
            match at {
                Some(at) => {
                    let mut hit = LVHITTESTINFO { pt: at, ..zeroed() };
                    ScreenToClient(list, &mut hit.pt);
                    (SendMessageW(list, LVM_HITTEST, 0, &mut hit as *mut _ as isize), at)
                }
                None => {
                    let row = SendMessageW(list, LVM_GETNEXTITEM, usize::MAX, if id == LIST { LVNI_SELECTED } else { LVNI_FOCUSED } as isize);
                    let mut area = RECT { left: LVIR_BOUNDS as i32, ..zeroed() };
                    if row >= 0 {
                        SendMessageW(list, LVM_GETITEMRECT, row as usize, &mut area as *mut _ as isize);
                    }
                    let mut at = POINT { x: self.px(40), y: area.bottom };
                    ClientToScreen(list, &mut at);
                    (row, at)
                }
            }
        };
        let row = usize::try_from(row).ok().and_then(|row| self.words(id, row)).map(|w| w.2);
        let (here, on_row) = (self.now.borrow().clone(), row.is_some());
        let path = row.unwrap_or_else(|| here.clone());
        let inside = id == LIST && !here.is_empty();
        let editable = inside && !guard::covers(&here);
        let take = text_in(self.control(DO));
        let entries = tidy(&[
            (on_row, OPEN_IT, t!("Abrir\tEntrar", "Open\tEnter")),
            (id == LIST && self.target().is_some(), TAKE_IT, &take),
            (true, 0, ""),
            (editable, NEW, t!("Nueva carpeta", "New folder")),
            (editable && on_row, RENAME, t!("Cambiar nombre\tF2", "Rename\tF2")),
            (editable && on_row, DELETE, t!("Eliminar\tSupr", "Delete\tDel")),
            (id == LIST && !on_row, REFRESH, t!("Actualizar\tF5", "Refresh\tF5")),
            (true, 0, ""),
            (!path.is_empty(), COPY_PATH, t!("Copiar la ruta", "Copy path")),
            (path.len() > 3 || disk::handles(&path), PROPERTIES, t!("Propiedades", "Properties")),
        ]);
        if entries.is_empty() {
            return;
        }
        let chosen = unsafe {
            let menu = CreatePopupMenu();
            for (id, text) in entries {
                AppendMenuW(menu, if id == 0 { MF_SEPARATOR } else { MF_STRING }, id, wide(text).as_ptr());
            }
            let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, 0, self.window, null()) as usize;
            DestroyMenu(menu);
            chosen
        };
        match chosen {
            OPEN_IT => self.go(&path),
            COPY_PATH => _ = shell::offer(&[path], true),
            PROPERTIES => disk::open(self.window, self.app, &[path]),
            other => self.command(other),
        }
    }

    fn finish(&self) {
        // Con una ruta a medio escribir primero se va a ella: que nada acabe donde no se lee.
        if !self.waiting.get() && !self.written().eq_ignore_ascii_case(&self.now.borrow()) {
            return self.typed();
        }
        if let Some(path) = self.target() {
            let then = self.then.take();
            self.close();
            if let Some(then) = then {
                then(path);
            }
        }
    }

    fn close(&self) {
        unsafe {
            // Antes de irse: si no, Windows pasa delante otro programa.
            EnableWindow(self.owner, 1);
            DestroyWindow(self.window);
        }
    }

    unsafe fn paint(&self) {
        unsafe {
            let mut paint: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(self.window, &mut paint);
            let (t, all) = (self.theme, self.area());
            fill(dc, &all, t.bar);
            round(dc, &self.path_box(), self.px(4), t.field, t.line);
            let (top, low) = (self.px(TOP), all.bottom - self.px(FOOT));
            fill(dc, &RECT { top, bottom: top + 1, ..all }, t.line);
            fill(dc, &RECT { top: low, bottom: low + 1, ..all }, t.line);
            fill(dc, &RECT { left: self.px(SIDE), top, right: self.px(SIDE) + 1, bottom: low }, t.line);
            let text = RECT { left: self.px(16), top: all.bottom - self.px(48), right: all.right - self.px(16 + 110 + 8 + 150 + 12), bottom: all.bottom - self.px(16) };
            draw(dc, self.fonts[1], t.quiet, &self.summary(), text, DT_PATH_ELLIPSIS);
            EndPaint(self.window, &paint);
        }
    }

    /// Lo que se lee de una fila: nombre, dato de la derecha y ruta.
    fn words(&self, id: usize, at: usize) -> Option<(String, String, String)> {
        if id == PLACES {
            return self.places.borrow().get(at).map(|(name, path)| (name.clone(), String::new(), path.clone()));
        }
        self.rows.borrow().get(at).map(|r| {
            let side = match r.free {
                Some(free) => tf!("{size} libres", "{size} free", size = short_size(free)),
                None => r.modified.map(date).unwrap_or_default(),
            };
            (r.shown().to_owned(), side, r.path())
        })
    }

    unsafe fn paint_row(&self, dc: HDC, id: usize, at: usize) {
        let Some((name, side, path)) = self.words(id, at) else { return };
        let (list, t) = (self.control(id), self.theme);
        unsafe {
            let mut area = RECT { left: LVIR_BOUNDS as i32, ..zeroed() };
            SendMessageW(list, LVM_GETITEMRECT, at, &mut area as *mut _ as isize);
            let state = SendMessageW(list, LVM_GETITEMSTATE, at, (LVIS_SELECTED | LVIS_FOCUSED) as isize) as u32;
            let hot = SendMessageW(list, LVM_GETHOTITEM, 0, 0) == at as isize;
            let chosen = if id == LIST { state & LVIS_SELECTED != 0 } else { path.eq_ignore_ascii_case(&self.now.borrow()) };
            let focus = state & LVIS_FOCUSED != 0 && GetFocus() == list && SendMessageW(list, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0;
            let plain = if id == LIST { t.content } else { t.bar };
            let back = match (chosen, hot) {
                (true, true) => t.selected_hot,
                (true, false) => t.selected,
                (false, true) => if id == LIST { t.row_hot } else { t.hot },
                (false, false) => plain,
            };
            fill(dc, &area, plain);
            let gap = if id == LIST { self.px(6) } else { 0 };
            let inner = RECT { left: area.left + gap, top: area.top + self.px(1), right: area.right - gap, bottom: area.bottom - self.px(1) };
            if back != plain || focus {
                round(dc, &inner, self.px(4), back, if focus { t.text } else { back });
            }
            let size = self.px(16);
            let (left, top) = (inner.left + self.px(8), (area.top + area.bottom - size) / 2);
            let icons = self.icons.borrow();
            if let Some(icon) = icons.get(&path).filter(|_| id == PLACES || self.now.borrow().is_empty()).or_else(|| icons.get("*")) {
                DrawIconEx(dc, left, top, *icon as HICON, size, size, 0, null_mut(), DI_NORMAL);
            }
            let right = inner.right - self.px(10);
            let split = if side.is_empty() { right } else { right - self.px(130) };
            // Con el cuadro del nombre encima, el de antes asomaría por detrás.
            let name = if id == LIST && self.editing.get() == Some(at) { "" } else { &name };
            draw(dc, self.fonts[1], t.text, name, RECT { left: left + size + self.px(10), right: split, ..area }, DT_END_ELLIPSIS);
            draw(dc, self.fonts[0], t.quiet, &side, RECT { left: split + self.px(8), right, ..area }, DT_RIGHT);
        }
    }

    unsafe fn notify(&self, header: *const NMHDR) -> LRESULT {
        unsafe {
            let id = (*header).idFrom;
            match (*header).code {
                LVN_GETDISPINFOW => {
                    let item = &mut (*(header as *mut NMLVDISPINFOW)).item;
                    if item.mask & LVIF_TEXT != 0 && item.cchTextMax > 0 {
                        let mut text = wide(&self.words(id, item.iItem as usize).unwrap_or_default().0);
                        text.truncate(item.cchTextMax as usize);
                        *text.last_mut().unwrap() = 0;
                        text.as_ptr().copy_to(item.pszText, text.len());
                    }
                    0
                }
                // Escribir las primeras letras lleva a la carpeta.
                LVN_ODFINDITEMW => {
                    let find = &*(header as *const NMLVFINDITEMW);
                    if find.lvfi.flags & (LVFI_STRING | LVFI_PARTIAL) == 0 {
                        return -1;
                    }
                    let (start, text) = (find.iStart.max(0) as usize, text_at(find.lvfi.psz).to_lowercase());
                    let count = if id == LIST { self.rows.borrow().len() } else { self.places.borrow().len() };
                    (0..count).map(|i| (start + i) % count).find(|at| self.words(id, *at).is_some_and(|w| w.0.to_lowercase().starts_with(&text))).map_or(-1, |at| at as isize)
                }
                // Solo cuando se pide: no por pulsar dos veces despacio.
                LVN_BEGINLABELEDITW => {
                    if self.naming.get() {
                        self.editing.set(Some((*(header as *const NMLVDISPINFOW)).item.iItem as usize));
                    }
                    !self.naming.get() as isize
                }
                LVN_ENDLABELEDITW => {
                    self.editing.set(None);
                    InvalidateRect(self.control(LIST), null(), 0);
                    let item = &(*(header as *const NMLVDISPINFOW)).item;
                    if !item.pszText.is_null() {
                        *self.named.borrow_mut() = Some((item.iItem as usize, text_at(item.pszText)));
                        PostMessageW(self.window, WM_NAME, 0, 0);
                    }
                    0
                }
                LVN_ITEMCHANGED | LVN_ODSTATECHANGED if id == LIST => {
                    // Una vez por elección, y no una por cada fila que cambia.
                    SetTimer(self.window, 2, 10, None);
                    0
                }
                NM_CLICK if id == PLACES && (*(header as *const NMITEMACTIVATE)).iItem >= 0 => {
                    self.enter(PLACES);
                    0
                }
                NM_DBLCLK if id == LIST && (*(header as *const NMITEMACTIVATE)).iItem >= 0 => {
                    self.enter(LIST);
                    0
                }
                NM_CUSTOMDRAW if matches!(id, LIST | PLACES) => {
                    let info = &*(header as *const NMLVCUSTOMDRAW);
                    (match info.nmcd.dwDrawStage {
                        CDDS_PREPAINT => CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT,
                        CDDS_POSTPAINT => {
                            // Tapa la raya que pone el tema donde acaba la columna.
                            let (list, mut all): (_, RECT) = ((*header).hwndFrom, zeroed());
                            GetClientRect(list, &mut all);
                            let count = SendMessageW(list, LVM_GETITEMCOUNT, 0, 0);
                            let mut last = RECT { left: LVIR_BOUNDS as i32, ..zeroed() };
                            if count > 0 && SendMessageW(list, LVM_GETITEMRECT, count as usize - 1, &mut last as *mut _ as isize) != 0 {
                                all.top = last.bottom;
                            }
                            if all.top < all.bottom {
                                fill(info.nmcd.hdc, &all, if id == LIST { self.theme.content } else { self.theme.bar });
                            }
                            CDRF_DODEFAULT
                        }
                        CDDS_ITEMPREPAINT => {
                            self.paint_row(info.nmcd.hdc, id, info.nmcd.dwItemSpec);
                            CDRF_SKIPDEFAULT
                        }
                        _ => CDRF_DODEFAULT,
                    }) as LRESULT
                }
                NM_CUSTOMDRAW => {
                    let (info, t) = (&*(header as *const NMCUSTOMDRAW), self.theme);
                    let is = |state| info.uItemState & state != 0;
                    let (main, glyph) = (id == DO && !is(CDIS_DISABLED), matches!(id, BACK | UP));
                    let focus = is(CDIS_FOCUS) && SendMessageW((*header).hwndFrom, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0;
                    let back = match (main, is(CDIS_HOT) || is(CDIS_SELECTED)) {
                        (true, false) => t.accent,
                        (true, true) => t.accent_hot,
                        (false, true) => t.hot,
                        (false, false) if glyph => t.bar,
                        (false, false) => t.field,
                    };
                    fill(info.hdc, &info.rc, t.bar);
                    round(info.hdc, &info.rc, self.px(4), back, if focus { t.text } else if main || glyph { back } else { t.line });
                    let color = if is(CDIS_DISABLED) { t.disabled } else if main { t.on_accent } else { t.text };
                    let text = match id {
                        BACK => "\u{E72B}".to_owned(),
                        UP => "\u{E74A}".to_owned(),
                        _ => text_in((*header).hwndFrom),
                    };
                    draw(info.hdc, self.fonts[if glyph { 2 } else { 1 }], color, &text, info.rc, DT_CENTER);
                    CDRF_SKIPDEFAULT as LRESULT
                }
                _ => 0,
            }
        }
    }
}

/// El cuadro del nombre pregunta sus colores a la lista, que lo dejaría en blanco.
unsafe extern "system" fn list_procedure(list: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, _: usize, _: usize) -> LRESULT {
    unsafe {
        match current().filter(|_| message == WM_CTLCOLOREDIT) {
            Some(picker) => procedure(picker.window, message, wparam, lparam),
            None => DefSubclassProc(list, message, wparam, lparam),
        }
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if message == WM_NEWS {
            let news = *Box::from_raw(lparam as *mut News);
            match (current().filter(|p| p.window == window), news) {
                (Some(picker), news) => picker.news(news),
                (None, News::Icon(_, icon)) => _ = DestroyIcon(icon as HICON),
                _ => {}
            }
            return 0;
        }
        let Some(picker) = current().filter(|p| p.window == window) else { return DefWindowProcW(window, message, wparam, lparam) };
        match message {
            WM_PAINT => picker.paint(),
            WM_ERASEBKGND => return 1,
            WM_SIZE => picker.layout(),
            // Al volver de otra ventana, el teclado sigue donde estaba.
            WM_ACTIVATE => {
                if wparam as u32 & 0xFFFF == WA_INACTIVE {
                    let focus = GetFocus();
                    picker.focus.set(if IsChild(window, focus) != 0 && GetParent(focus) == window { focus } else { null_mut() });
                } else {
                    let last = picker.focus.get();
                    SetFocus(if last.is_null() || IsWindowEnabled(last) == 0 { picker.control(LIST) } else { last });
                }
            }
            WM_NAME => {
                let named = picker.named.take();
                if let Some((at, name)) = named {
                    picker.rename(at, &name);
                }
            }
            WM_GETMINMAXINFO => {
                let least = &mut (*(lparam as *mut MINMAXINFO)).ptMinTrackSize;
                (least.x, least.y) = (picker.px(SMALLEST.0), picker.px(SMALLEST.1));
            }
            // El cuadro de poner nombre avisa de cada letra con el número del botón principal: solo valen las pulsaciones.
            WM_COMMAND if wparam >> 16 != 0 => {}
            WM_COMMAND => match wparam & 0xFFFF {
                CLOSE => picker.close(),
                DO if IsWindowEnabled(picker.control(DO)) != 0 => picker.finish(),
                BACK => picker.back(),
                UP => picker.up(),
                NEW => picker.new_folder(),
                _ => {}
            },
            WM_TIMER => {
                KillTimer(window, wparam);
                if wparam == 2 && picker.chosen().is_some() {
                    picker.problem.borrow_mut().clear();
                }
                picker.refresh();
            }
            WM_CTLCOLOREDIT => {
                SetTextColor(wparam as HDC, picker.theme.text);
                SetBkColor(wparam as HDC, picker.theme.field);
                return picker.field as LRESULT;
            }
            WM_CONTEXTMENU => {
                let id = [LIST, PLACES].into_iter().find(|id| picker.control(*id) == wparam as HWND);
                let Some(id) = id else { return DefWindowProcW(window, message, wparam, lparam) };
                picker.menu(id, (lparam != -1).then_some(POINT { x: lparam as i16 as i32, y: (lparam >> 16) as i16 as i32 }));
            }
            WM_NOTIFY => return picker.notify(lparam as *const NMHDR),
            WM_CLOSE => picker.close(),
            WM_DESTROY => {
                OPEN.with(|o| o.borrow_mut().take());
                for thing in [picker.fonts[0], picker.fonts[1], picker.fonts[2], picker.field] {
                    DeleteObject(thing);
                }
                picker.icons.borrow().values().for_each(|icon| _ = DestroyIcon(*icon as HICON));
            }
            _ => return DefWindowProcW(window, message, wparam, lparam),
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_folders_in_natural_order() {
        let base = std::env::temp_dir().join(format!("rastro-elegir-{}", std::process::id()));
        for name in ["viaje10", "viaje2", "Álbum"] {
            std::fs::create_dir_all(base.join(name)).unwrap();
        }
        std::fs::write(base.join("archivo.txt"), "x").unwrap();
        let path = base.to_string_lossy().into_owned();
        let names: Vec<String> = inside(&path).unwrap().into_iter().map(|r| r.name).collect();
        std::fs::remove_dir_all(&base).unwrap();
        assert_eq!(names, ["Álbum", "viaje2", "viaje10"]);
        assert!(inside(&path).unwrap_err().contains(&path));
    }
}
