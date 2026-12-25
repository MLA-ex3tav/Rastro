//! Cambiar el nombre a varios de una vez, viendo antes cómo quedarán.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    ffi::c_void,
    io,
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
    rc::Rc,
};

use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::{Controls::*, HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::PCWSTR,
    w,
};

use crate::{
    lang::Text,
    copy::{self, long},
    folder::wide,
    style::{self, Theme, draw, fill, round, thousands},
    window::text_in,
};

/// Carpeta terminada en `\`, nombre y si es una carpeta.
pub type Item = (String, String, bool);

#[derive(Default)]
struct Rule {
    /// Vacío: se conserva el que tenga.
    name: String,
    from: usize,
    find: String,
    put: String,
}

impl Rule {
    fn apply(&self, items: &[Item]) -> Vec<String> {
        let digits = (self.from + items.len().saturating_sub(1)).to_string().len();
        items
            .iter()
            .enumerate()
            .map(|(i, (_, old, dir))| {
                // La extensión no se toca.
                let cut = old.rfind('.').filter(|at| *at > 0 && !dir).unwrap_or(old.len());
                let (stem, tail) = old.split_at(cut);
                let stem = if self.name.trim().is_empty() { stem.to_owned() } else { format!("{} {:0digits$}", self.name.trim(), self.from + i) };
                let stem = if self.find.is_empty() { stem } else { replace_any_case(&stem, &self.find, &self.put) };
                format!("{}{tail}", stem.trim())
            })
            .collect()
    }
}

/// Sin distinguir mayúsculas, como busca Windows.
fn replace_any_case(text: &str, find: &str, put: &str) -> String {
    let lower = |c: char| c.to_lowercase().next().unwrap_or(c);
    let (chars, find): (Vec<char>, Vec<char>) = (text.chars().collect(), find.chars().map(lower).collect());
    let (mut out, mut at) = (String::new(), 0);
    while at < chars.len() {
        if chars.len() - at >= find.len() && chars[at..at + find.len()].iter().zip(&find).all(|(a, b)| lower(*a) == *b) {
            out += put;
            at += find.len();
        } else {
            out.push(chars[at]);
            at += 1;
        }
    }
    out
}

/// Por qué no valen estos nombres, y en qué fila.
fn problem(items: &[Item], names: &[String]) -> Option<(usize, &'static str)> {
    let key = |folder: &str, name: &str| format!("{folder}{name}").to_lowercase();
    let leaving: HashSet<String> = items.iter().map(|i| key(&i.0, &i.1)).collect();
    let mut taken = HashSet::new();
    for (row, ((folder, old, _), name)) in items.iter().zip(names).enumerate() {
        let stem = name.split('.').next().unwrap_or_default().to_uppercase();
        if name.is_empty() || name.starts_with('.') && !old.starts_with('.') {
            return Some((row, t!("Alguno se quedaría sin nombre", "One of them would have no name")));
        }
        if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) || name.contains(|c: char| c < ' ') {
            return Some((row, t!("Un nombre no puede llevar  \\ / : * ? \" < > |", "A name can't contain  \\ / : * ? \" < > |")));
        }
        if name.ends_with(['.', ' ']) || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.ends_with(|c: char| c.is_ascii_digit())) {
            return Some((row, t!("Windows no admite alguno de esos nombres", "Windows doesn't allow one of those names")));
        }
        if name.encode_utf16().count() > 255 {
            return Some((row, t!("Alguno es demasiado largo", "One of them is too long")));
        }
        let target = key(folder, name);
        if !taken.insert(target.clone()) {
            return Some((row, t!("Dos se llamarían igual", "Two would have the same name")));
        }
        if !leaving.contains(&target) && long(&format!("{folder}{name}")).symlink_metadata().is_ok() {
            return Some((row, t!("Ya hay otro con ese nombre", "There is already another one with that name")));
        }
    }
    None
}

/// Devuelve sus nombres a varios. Falso si no se pudo, y entonces no ha cambiado ninguno.
pub fn back(items: &[Item], names: &[String]) -> bool {
    problem(items, names).is_none() && change(items, names).is_ok()
}

/// Todos o ninguno: si uno falla, se deshace lo hecho.
fn change(items: &[Item], names: &[String]) -> io::Result<()> {
    let mut done: Vec<(String, String)> = Vec::new();
    let step = |from: String, to: String, done: &mut Vec<(String, String)>| {
        copy::rename(&long(&from), &long(&to), false)?;
        done.push((from, to));
        Ok::<(), io::Error>(())
    };
    let work = |done: &mut Vec<(String, String)>| {
        let olds: HashMap<String, usize> = items.iter().enumerate().map(|(i, item)| (format!("{}{}", item.0, item.1).to_lowercase(), i)).collect();
        let mut last = Vec::new();
        for (i, ((folder, old, _), name)) in items.iter().zip(names).enumerate().filter(|(_, (item, name))| item.1 != **name) {
            let (from, to) = (format!("{folder}{old}"), format!("{folder}{name}"));
            // Si el nombre lo tiene otro de la lista, primero se aparta.
            if olds.get(&to.to_lowercase()).is_some_and(|other| *other != i) {
                let aside = format!("{folder}~rastro-{}-{i}", std::process::id());
                step(from, aside.clone(), done)?;
                last.push((aside, to));
            } else {
                last.push((from, to));
            }
        }
        last.into_iter().try_for_each(|(from, to)| step(from, to, done))
    };
    work(&mut done).inspect_err(|_| {
        for (from, to) in done.iter().rev() {
            let _ = copy::rename(&long(to), &long(from), false);
        }
    })
}

const CLOSE: usize = 2;
const DO: usize = 1;
const NAME: usize = 10;
const FROM: usize = 11;
const FIND: usize = 12;
const PUT: usize = 13;
const LIST: usize = 14;

const WIDTH: i32 = 620;
const HEIGHT: i32 = 480;
const MARGIN: i32 = 24;
const COLUMNS: [Text; 2] = [Text("Ahora", "Now"), Text("Quedará", "Will be")];
const COLUMN: i32 = 278;
/// Cada cuadro: su nombre, dónde va y su ancho.
const FIELDS: [(usize, Text, i32, i32, i32); 4] = [(NAME, Text("Nombre nuevo (vacío: el que tiene)", "New name (empty: keep the current one)"), 24, 16, 420), (FROM, Text("Numerar desde", "Number from"), 460, 16, 136), (FIND, Text("Buscar", "Find"), 24, 80, 278), (PUT, Text("Cambiar por", "Replace with"), 318, 80, 278)];

struct Dialog {
    window: HWND,
    items: RefCell<Vec<Item>>,
    names: RefCell<Vec<String>>,
    /// Los de antes, para poder volver.
    undo: RefCell<Option<Vec<String>>>,
    bad: Cell<Option<usize>>,
    note: RefCell<String>,
    theme: Theme,
    dpi: u32,
    fonts: [HFONT; 2],
    field: HBRUSH,
}

thread_local!(static OPEN: RefCell<Option<Rc<Dialog>>> = const { RefCell::new(None) });

fn current() -> Option<Rc<Dialog>> {
    OPEN.with(|o| o.borrow().clone())
}

pub fn takes(message: &MSG) -> bool {
    current().is_some_and(|d| unsafe { IsDialogMessageW(d.window, message) != 0 })
}

pub fn open(owner: HWND, items: Vec<Item>) {
    unsafe {
        if let Some(open) = current() {
            DestroyWindow(open.window);
        }
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hIcon: LoadIconW(instance, 1 as _),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: w!("RastroNombres"),
            ..zeroed()
        };
        RegisterClassExW(&class);
        let (style, dpi) = (WS_CAPTION | WS_SYSMENU | WS_POPUP | WS_CLIPCHILDREN, GetDpiForWindow(owner));
        let px = |units: i32| units * dpi as i32 / 96;
        let mut area = RECT { left: 0, top: 0, right: px(WIDTH), bottom: px(HEIGHT) };
        AdjustWindowRectExForDpi(&mut area, style, 0, 0, dpi);
        let mut over: RECT = zeroed();
        GetWindowRect(owner, &mut over);
        let (wide_, tall) = (area.right - area.left, area.bottom - area.top);
        let title = wide(&tf!("Cambiar nombre a {items}", "Rename {items}", items = thousands(items.len())));
        let window = CreateWindowExW(0, class.lpszClassName, title.as_ptr(), style, (over.left + over.right - wide_) / 2, ((over.top + over.bottom - tall) / 2).max(0), wide_, tall, owner, null_mut(), instance, null());
        if window.is_null() {
            return;
        }
        let theme = style::theme();
        for (what, value) in [(DWMWA_USE_IMMERSIVE_DARK_MODE, theme.dark as u32), (DWMWA_CAPTION_COLOR, theme.bar)] {
            DwmSetWindowAttribute(window, what as u32, &value as *const _ as *const c_void, 4);
        }
        let fonts = [style::font(window, px(12), &["Segoe UI Variable Text", "Segoe UI"]), style::font(window, px(12), &["Segoe UI Semibold"])];
        let child = |class: PCWSTR, text: &str, style: u32, id: usize, (x, y, w, h): (i32, i32, i32, i32)| {
            let control = CreateWindowExW(0, class, wide(text).as_ptr(), WS_CHILD | WS_VISIBLE | WS_TABSTOP | style, px(x), px(y), px(w), px(h), window, id as HMENU, instance, null());
            SendMessageW(control, WM_SETFONT, fonts[0] as usize, 0);
            style::dress(control, theme.dark, (w!("DarkMode_Explorer"), w!("Explorer")));
            control
        };
        for (id, _, x, y, w) in FIELDS {
            let digits = if id == FROM { ES_NUMBER as u32 } else { 0 };
            let edit = child(w!("EDIT"), if id == FROM { "1" } else { "" }, ES_AUTOHSCROLL as u32 | digits, id, (x + 10, y + 27, w - 20, 18));
            SendMessageW(edit, EM_SETCUEBANNER, 1, wide(if id == NAME { t!("Vacaciones", "Holidays") } else { "" }).as_ptr() as isize);
            SendMessageW(edit, EM_LIMITTEXT, if id == FROM { 6 } else { 200 }, 0);
        }
        let list = child(WC_LISTVIEWW, t!("Cómo quedarán", "How they will look"), LVS_REPORT | LVS_OWNERDATA | LVS_NOCOLUMNHEADER | LVS_SINGLESEL, LIST, (MARGIN - 6, 172, WIDTH - MARGIN * 2 + 12, 240));
        SendMessageW(list, LVM_SETEXTENDEDLISTVIEWSTYLE, 0, (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize);
        for (what, color) in [(LVM_SETBKCOLOR, theme.bar), (LVM_SETTEXTBKCOLOR, CLR_NONE as u32), (LVM_SETTEXTCOLOR, theme.text)] {
            SendMessageW(list, what, 0, color as isize);
        }
        for i in 0..COLUMNS.len() {
            let column = LVCOLUMNW { mask: LVCF_WIDTH, cx: px(COLUMN), ..zeroed() };
            SendMessageW(list, LVM_INSERTCOLUMNW, i, &column as *const _ as isize);
        }
        child(w!("BUTTON"), t!("Cambiar nombres", "Rename"), BS_DEFPUSHBUTTON as u32, DO, (WIDTH - MARGIN - 270, HEIGHT - 50, 150, 32));
        child(w!("BUTTON"), t!("Cancelar", "Cancel"), 0, CLOSE, (WIDTH - MARGIN - 110, HEIGHT - 50, 110, 32));
        let count = items.len();
        let dialog = Rc::new(Dialog {
            window,
            names: RefCell::new(items.iter().map(|i| i.1.clone()).collect()),
            items: RefCell::new(items),
            undo: RefCell::default(),
            bad: Cell::new(None),
            note: RefCell::default(),
            theme,
            dpi,
            fonts,
            field: CreateSolidBrush(theme.field),
        });
        OPEN.with(|o| *o.borrow_mut() = Some(dialog.clone()));
        SendMessageW(list, LVM_SETITEMCOUNT, count, 0);
        dialog.plan();
        ShowWindow(window, SW_SHOWNORMAL);
        SetFocus(GetDlgItem(window, NAME as i32));
    }
}

impl Dialog {
    fn px(&self, units: i32) -> i32 {
        units * self.dpi as i32 / 96
    }

    fn control(&self, id: usize) -> HWND {
        unsafe { GetDlgItem(self.window, id as i32) }
    }

    /// Calcula los nombres nuevos y dice si valen.
    fn plan(&self) {
        let text = |id| text_in(self.control(id));
        let rule = Rule { name: text(NAME), from: text(FROM).parse().unwrap_or(1), find: text(FIND), put: text(PUT) };
        let items = self.items.borrow();
        let names = rule.apply(&items);
        let changed = items.iter().zip(&names).filter(|(i, n)| i.1 != **n).count();
        let wrong = problem(&items, &names);
        self.bad.set(wrong.map(|w| w.0));
        *self.note.borrow_mut() = match (wrong, changed) {
            (Some((_, why)), _) => why.into(),
            (None, 0) => t!("Escribe un nombre, o algo que buscar y cambiar", "Type a name, or something to find and replace").into(),
            (None, 1) => t!("Cambiará 1 nombre", "1 name will change").into(),
            (None, n) => tf!("Cambiarán {n} nombres", "{n} names will change", n = thousands(n)),
        };
        *self.names.borrow_mut() = names;
        unsafe {
            EnableWindow(self.control(DO), (wrong.is_none() && changed > 0) as i32);
            if let Some((row, _)) = wrong {
                SendMessageW(self.control(LIST), LVM_ENSUREVISIBLE, row, 0);
            }
        }
        self.repaint();
    }

    fn repaint(&self) {
        unsafe { RedrawWindow(self.window, null(), null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN) };
    }

    fn go(&self) {
        let undoing = self.undo.borrow().is_some();
        let names = self.undo.take().unwrap_or_else(|| self.names.borrow().clone());
        let mut items = self.items.borrow_mut();
        // Desde que se abrió pueden haber cambiado cosas.
        let done = match problem(&items, &names) {
            Some((_, why)) => Err(why.to_owned()),
            None => change(&items, &names).map_err(|e| match e.kind() {
                io::ErrorKind::PermissionDenied => t!("Windows no da permiso, o alguno está abierto: no se ha cambiado ninguno", "Windows denies access, or one is open: nothing was renamed").into(),
                io::ErrorKind::NotFound => t!("Alguno ya no está ahí: no se ha cambiado ninguno", "One is no longer there: nothing was renamed").into(),
                _ => t!("No se pudo: no se ha cambiado ninguno", "It didn't work: nothing was renamed").to_owned(),
            }),
        };
        *self.note.borrow_mut() = match &done {
            Err(why) => why.clone(),
            Ok(()) if undoing => t!("Los nombres están como antes", "The names are back as they were").into(),
            Ok(()) => t!("Hecho", "Done").into(),
        };
        if done.is_ok() {
            let old: Vec<String> = items.iter_mut().zip(names).map(|(item, name)| std::mem::replace(&mut item.1, name)).collect();
            *self.names.borrow_mut() = items.iter().map(|i| i.1.clone()).collect();
            crate::window::renamed((!undoing).then(|| (items.clone(), old.clone())));
            if !undoing {
                *self.undo.borrow_mut() = Some(old);
            }
            unsafe {
                for (id, ..) in FIELDS {
                    EnableWindow(self.control(id), 0);
                }
                SetWindowTextW(self.control(DO), tw!("Deshacer", "Undo"));
                SetWindowTextW(self.control(CLOSE), tw!("Cerrar", "Close"));
                SetFocus(self.control(CLOSE));
                EnableWindow(self.control(DO), !undoing as i32);
            }
        }
        drop(items);
        self.repaint();
    }

    unsafe fn paint(&self) {
        unsafe {
            let mut paint: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(self.window, &mut paint);
            let (t, mut all): (_, RECT) = (self.theme, zeroed());
            GetClientRect(self.window, &mut all);
            fill(dc, &all, t.bar);
            for (_, name, x, y, w) in FIELDS {
                let area = |top: i32, bottom: i32| RECT { left: self.px(x), top: self.px(y + top), right: self.px(x + w), bottom: self.px(y + bottom) };
                draw(dc, self.fonts[0], t.quiet, &name, area(0, 18), DT_END_ELLIPSIS);
                round(dc, &area(20, 52), self.px(4), t.field, t.line);
            }
            for (i, title) in COLUMNS.into_iter().enumerate() {
                let left = MARGIN + COLUMN * i as i32;
                let area = RECT { left: self.px(left), top: self.px(148), right: self.px(left + COLUMN - 8), bottom: self.px(168) };
                draw(dc, self.fonts[1], t.text, &title, area, 0);
            }
            let note = RECT { left: self.px(MARGIN), top: self.px(HEIGHT - 50), right: self.px(WIDTH - MARGIN - 282), bottom: self.px(HEIGHT - 18) };
            draw(dc, self.fonts[0], if self.bad.get().is_some() { t.text } else { t.quiet }, &self.note.borrow(), note, DT_END_ELLIPSIS);
            EndPaint(self.window, &paint);
        }
    }

    unsafe fn notify(&self, header: *const NMHDR) -> LRESULT {
        unsafe {
            let id = (*header).idFrom;
            match (*header).code {
                LVN_GETDISPINFOW => {
                    let item = &mut (*(header as *mut NMLVDISPINFOW)).item;
                    if item.mask & LVIF_TEXT != 0 && item.cchTextMax > 0 {
                        let row = item.iItem as usize;
                        let text = if item.iSubItem == 0 { self.items.borrow().get(row).map(|i| i.1.clone()) } else { self.names.borrow().get(row).cloned() };
                        let mut text = wide(&text.unwrap_or_default());
                        text.truncate(item.cchTextMax as usize);
                        *text.last_mut().unwrap() = 0;
                        text.as_ptr().copy_to(item.pszText, text.len());
                    }
                    0
                }
                NM_CUSTOMDRAW if id == LIST => {
                    let info = &mut *(header as *mut NMLVCUSTOMDRAW);
                    (match info.nmcd.dwDrawStage {
                        CDDS_PREPAINT => CDRF_NOTIFYITEMDRAW,
                        CDDS_ITEMPREPAINT => CDRF_NOTIFYSUBITEMDRAW,
                        stage if stage == CDDS_ITEMPREPAINT | CDDS_SUBITEM => {
                            let row = info.nmcd.dwItemSpec;
                            let changes = self.items.borrow().get(row).map(|i| &i.1) != self.names.borrow().get(row);
                            let bad = self.bad.get() == Some(row) && info.iSubItem == 1;
                            info.clrText = match () {
                                _ if bad => style::rgb(if self.theme.dark { 0xFF99A4 } else { 0xC42B1C }),
                                _ if info.iSubItem == 1 && changes => self.theme.accent,
                                _ => self.theme.quiet,
                            };
                            CDRF_DODEFAULT
                        }
                        _ => CDRF_DODEFAULT,
                    }) as LRESULT
                }
                NM_CUSTOMDRAW if id == DO || id == CLOSE => {
                    let (info, t) = (&*(header as *const NMCUSTOMDRAW), self.theme);
                    let is = |state| info.uItemState & state != 0;
                    let main = id == DO && !is(CDIS_DISABLED) && self.undo.borrow().is_none();
                    let focus = is(CDIS_FOCUS) && SendMessageW((*header).hwndFrom, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0;
                    let back = match (main, is(CDIS_HOT) || is(CDIS_SELECTED)) {
                        (true, false) => t.accent,
                        (true, true) => t.accent_hot,
                        (false, true) => t.hot,
                        (false, false) => t.field,
                    };
                    fill(info.hdc, &info.rc, t.bar);
                    round(info.hdc, &info.rc, self.px(4), back, if focus { t.text } else if main { back } else { t.line });
                    let color = if is(CDIS_DISABLED) { t.disabled } else if main { t.on_accent } else { t.text };
                    draw(info.hdc, self.fonts[0], color, &text_in((*header).hwndFrom), info.rc, DT_CENTER);
                    CDRF_SKIPDEFAULT as LRESULT
                }
                _ => 0,
            }
        }
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let Some(dialog) = current().filter(|d| d.window == window) else { return DefWindowProcW(window, message, wparam, lparam) };
        match message {
            WM_PAINT => dialog.paint(),
            WM_ERASEBKGND => return 1,
            WM_COMMAND => match (wparam & 0xFFFF, (wparam >> 16) as u32) {
                (CLOSE, _) => drop(DestroyWindow(window)),
                (DO, _) if IsWindowEnabled(dialog.control(DO)) != 0 => dialog.go(),
                (NAME..=PUT, EN_CHANGE) => dialog.plan(),
                _ => {}
            },
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                SetTextColor(wparam as HDC, if message == WM_CTLCOLOREDIT { dialog.theme.text } else { dialog.theme.disabled });
                SetBkColor(wparam as HDC, dialog.theme.field);
                return dialog.field as LRESULT;
            }
            WM_NOTIFY => return dialog.notify(lparam as *const NMHDR),
            WM_DESTROY => {
                OPEN.with(|o| o.borrow_mut().take());
                for thing in [dialog.fonts[0], dialog.fonts[1], dialog.field] {
                    DeleteObject(thing);
                }
            }
            _ => return DefWindowProcW(window, message, wparam, lparam),
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(folder: &str, names: &[&str]) -> Vec<Item> {
        names.iter().map(|n| (folder.to_owned(), (*n).to_owned(), false)).collect()
    }

    #[test]
    fn builds_names() {
        let list = items(r"C:\no\", &["IMG_1.JPG", "img_2.tar.gz", ".git"]);
        let rule = |name: &str, from, find: &str, put: &str| Rule { name: name.into(), from, find: find.into(), put: put.into() }.apply(&list);
        assert_eq!(rule("Playa", 9, "", ""), ["Playa 09.JPG", "Playa 10.gz", "Playa 11"]);
        assert_eq!(rule("", 1, "img_", "foto "), ["foto 1.JPG", "foto 2.tar.gz", ".git"]);
        assert_eq!(rule("", 1, "", "x"), ["IMG_1.JPG", "img_2.tar.gz", ".git"]);
        let why = |names: [&str; 3]| problem(&list, &names.map(String::from)).map(|p| p.0);
        assert_eq!(why(["a", "b", "c"]), None);
        assert_eq!(why(["a", "A", "c"]), Some(1));
        assert_eq!((why(["a:", "b", "c"]), why(["a", ".gz", "c"]), why(["a", "b", "nul.txt"])), (Some(0), Some(1), Some(2)));
    }

    #[test]
    fn swaps_and_undoes_everything_on_failure() {
        let root = std::env::temp_dir().join(format!("rastro-nombres-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let folder = format!("{}\\", root.display());
        for name in ["1.txt", "2.txt", "3.txt"] {
            std::fs::write(root.join(name), name).unwrap();
        }
        let list = items(&folder, &["1.txt", "2.txt"]);
        let to = |names: [&str; 2]| names.map(String::from);
        change(&list, &to(["2.txt", "1.txt"])).unwrap();
        let read = |name: &str| std::fs::read_to_string(root.join(name)).unwrap_or_default();
        assert_eq!((read("1.txt"), read("2.txt")), ("2.txt".into(), "1.txt".into()));
        assert_eq!(problem(&list, &to(["3.txt", "x.txt"])), Some((0, "Ya hay otro con ese nombre")));
        // El segundo choca: el primero vuelve a su nombre y nada se pisa.
        assert!(change(&list, &to(["9.txt", "3.txt"])).is_err());
        assert_eq!((read("1.txt"), read("2.txt"), read("3.txt"), root.join("9.txt").exists()), ("2.txt".into(), "1.txt".into(), "3.txt".into(), false));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
