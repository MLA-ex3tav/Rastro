//! La ventana de propiedades de un disco: lo que dice Windows a la izquierda y qué lo llena a la derecha.

use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
    rc::Rc,
    sync::{Arc, atomic::Ordering::Relaxed},
    thread,
};

use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        Storage::FileSystem::GetDriveTypeW,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Controls::*, HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    w,
};

use super::{Kind, Part, Usage, before};
use crate::{
    app::App,
    folder::wide,
    picture::Picture,
    shell,
    style::{self, Bitmap, Theme, draw, fill, round, short_size, thousands},
    window,
};

// El número que Windows usa para Escape.
const CLOSE: usize = 2;
const FOLDERS: usize = 3;
const MORE: usize = 4;
const NAME: usize = 5;
const TICK: usize = 1;
/// El nombre ya se ha cambiado, o no: en `wparam`, el error.
const WM_NAMED: u32 = WM_APP;

const SIDE: i32 = 290;
const WIDTH: i32 = 770;
const HEIGHT: i32 = 540;
const MARGIN: i32 = 24;
const TOP: i32 = 58;
const ROW: i32 = 48;
const RING: i32 = 132;

#[derive(Clone, Copy)]
struct Fonts {
    title: HFONT,
    text: HFONT,
    small: HFONT,
    icon: HFONT,
    drive: HFONT,
}

struct View {
    window: HWND,
    name: HWND,
    buttons: [HWND; 2],
    usage: Arc<Usage>,
    before: Vec<Part>,
    parts: RefCell<Vec<Part>>,
    /// El nombre que tiene ahora, cuando ya se sabe.
    label: RefCell<Option<String>>,
    note: RefCell<String>,
    ring: RefCell<Option<Bitmap>>,
    /// La línea bajo el ratón o elegida con el teclado.
    hot: Cell<Option<usize>>,
    scroll: Cell<i32>,
    theme: Cell<Theme>,
    dpi: Cell<u32>,
    fonts: Cell<Fonts>,
}

thread_local!(static OPEN: RefCell<Option<Rc<View>>> = const { RefCell::new(None) });

fn current() -> Option<Rc<View>> {
    OPEN.with(|o| o.borrow().clone())
}

fn name_of(part: &Part) -> &str {
    match part.kind {
        Kind::Folder => &part.path,
        Kind::Apps => t!("Aplicaciones", "Apps"),
        Kind::AppData => t!("Datos de aplicaciones", "App data"),
        Kind::System => t!("Sistema", "System"),
        Kind::Documents => t!("Documentos", "Documents"),
        Kind::Pictures => t!("Imágenes", "Pictures"),
        Kind::Videos => t!("Vídeos", "Videos"),
        Kind::Music => t!("Música", "Music"),
        Kind::Downloads => t!("Descargas", "Downloads"),
        Kind::Desktop => t!("Escritorio", "Desktop"),
        Kind::OneDrive => "OneDrive",
        Kind::Temporary => t!("Archivos temporales", "Temporary files"),
        Kind::Bin => t!("Papelera: pulsa para vaciarla", "Recycle Bin: click to empty it"),
        Kind::People => t!("Otras personas", "Other people"),
        Kind::Other => t!("Otros", "Other"),
        Kind::Closed => t!("Reservado o sin permiso para verlo", "Reserved or no permission to see it"),
    }
}

fn icon_of(kind: Kind) -> &'static str {
    match kind {
        Kind::Folder => "\u{E8B7}",
        Kind::Apps => "\u{E71D}",
        Kind::AppData => "\u{E74C}",
        Kind::System => "\u{E770}",
        Kind::Documents => "\u{E8A5}",
        Kind::Pictures => "\u{EB9F}",
        Kind::Videos => "\u{E714}",
        Kind::Music => "\u{E8D6}",
        Kind::Downloads => "\u{E896}",
        Kind::Desktop => "\u{E7F4}",
        Kind::OneDrive => "\u{E753}",
        Kind::Temporary => "\u{E823}",
        Kind::Bin => "\u{E74D}",
        Kind::People => "\u{E716}",
        Kind::Other => "\u{E712}",
        Kind::Closed => "\u{E72E}",
    }
}

/// Un anillo con los bordes suaves, que GDI no sabe hacer. Lo usado, desde arriba y como las agujas del reloj.
fn ring(side: usize, used: f64, on: COLORREF, off: COLORREF) -> Picture {
    let (middle, outer) = (side as f64 / 2.0, side as f64 / 2.0 - 1.0);
    let inner = outer * 0.68;
    let part = |color: COLORREF, shift: u32| ((color >> shift) & 0xFF) as f64;
    let pixel = |at: usize| {
        let (x, y) = ((at % side) as f64 + 0.5 - middle, (at / side) as f64 + 0.5 - middle);
        let far = x.hypot(y);
        let cover = (outer - far + 0.5).clamp(0.0, 1.0) * (far - inner + 0.5).clamp(0.0, 1.0);
        let turn = x.atan2(-y).rem_euclid(std::f64::consts::TAU);
        let share = ((used * std::f64::consts::TAU - turn) * far + 0.5).clamp(0.0, 1.0);
        let mix = |shift| ((part(on, shift) * share + part(off, shift) * (1.0 - share)) * cover).round() as u32;
        // COLORREF lleva el rojo abajo.
        ((cover * 255.0).round() as u32) << 24 | mix(0) << 16 | mix(8) << 8 | mix(16)
    };
    Picture { width: side, height: side, pixels: (0..side * side).map(pixel).collect(), original: (side as u32, side as u32) }
}

/// Abre las propiedades de un disco ("C:\"), o las trae delante si ya lo están.
pub fn open(owner: HWND, app: &'static App, root: &str) {
    if let Some(view) = current() {
        if view.usage.root.eq_ignore_ascii_case(root) {
            unsafe { SetForegroundWindow(view.window) };
            return;
        }
        unsafe { DestroyWindow(view.window) };
    }
    unsafe {
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hIcon: LoadIconW(instance, 1 as _),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: w!("RastroDisco"),
            ..zeroed()
        };
        // Las siguientes veces ya existe, y no pasa nada.
        RegisterClassExW(&class);
        let style = WS_CAPTION | WS_SYSMENU | WS_POPUP | WS_CLIPCHILDREN | WS_VSCROLL;
        let title = tf!("Propiedades de {drive}", "{drive} Properties", drive = &root[..2]);
        let window = CreateWindowExW(0, class.lpszClassName, wide(&title).as_ptr(), style, 0, 0, 100, 100, owner, null_mut(), instance, null());
        if window.is_null() {
            return;
        }
        let child = |class, text: &str, style: u32, id: usize| {
            CreateWindowExW(0, class, wide(text).as_ptr(), WS_CHILD | WS_VISIBLE | WS_TABSTOP | style, 0, 0, 0, 0, window, id as HMENU, instance, null())
        };
        let name = child(w!("EDIT"), "", ES_AUTOHSCROLL as u32 | WS_DISABLED, NAME);
        SendMessageW(name, EM_SETLIMITTEXT, 32, 0);
        SendMessageW(name, EM_SETCUEBANNER, 1, tw!("Sin nombre", "No name") as LPARAM);
        let buttons = [
            child(w!("BUTTON"), t!("Ver todas las carpetas", "See all folders"), BS_PUSHBUTTON as u32, FOLDERS),
            child(w!("BUTTON"), t!("Propiedades de Windows…", "Windows properties…"), BS_PUSHBUTTON as u32, MORE),
        ];
        let dpi = GetDpiForWindow(owner);
        let before = before(root);
        let view = Rc::new(View {
            window,
            name,
            buttons,
            usage: Usage::start(app, root),
            parts: RefCell::new(before.clone()),
            before,
            label: RefCell::default(),
            note: RefCell::default(),
            ring: RefCell::default(),
            hot: Cell::default(),
            scroll: Cell::default(),
            theme: Cell::new(style::theme()),
            dpi: Cell::new(dpi),
            fonts: Cell::new(zeroed()),
        });
        OPEN.with(|o| *o.borrow_mut() = Some(view.clone()));
        view.dress();
        view.scale();

        let mut area = RECT { left: 0, top: 0, right: view.px(WIDTH), bottom: view.px(HEIGHT) };
        AdjustWindowRectExForDpi(&mut area, style, 0, 0, dpi);
        let (wide, tall) = (area.right - area.left, area.bottom - area.top);
        // Centrada sobre Rastro, sin salirse de la pantalla.
        let mut screen = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..zeroed() };
        GetMonitorInfoW(MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST), &mut screen);
        let (work, mut over): (RECT, RECT) = (screen.rcWork, zeroed());
        GetWindowRect(owner, &mut over);
        let x = ((over.left + over.right - wide) / 2).min(work.right - wide).max(work.left);
        let y = ((over.top + over.bottom - tall) / 2).min(work.bottom - tall).max(work.top);
        SetWindowPos(window, null_mut(), x, y, wide, tall, SWP_NOZORDER);
        view.measure_scroll();
        SetTimer(window, TICK, 100, None);
        ShowWindow(window, SW_SHOWNORMAL);
        SetFocus(window);
    }
}

/// Teclado dentro de la ventana: Tab y Escape como siempre, y flechas y Entrar para la lista.
pub fn takes(message: &MSG) -> bool {
    let Some(view) = current() else { return false };
    unsafe {
        if message.hwnd != view.window && IsChild(view.window, message.hwnd) == 0 {
            return false;
        }
        if message.message == WM_KEYDOWN {
            let typing = message.hwnd == view.name;
            match message.wParam as VIRTUAL_KEY {
                VK_RETURN if typing => view.rename(),
                VK_RETURN if message.hwnd != view.window => drop(SendMessageW(message.hwnd, BM_CLICK, 0, 0)),
                VK_RETURN => view.enter(),
                VK_DOWN if !typing => view.step(1),
                VK_UP if !typing => view.step(-1),
                _ => return IsDialogMessageW(view.window, message) != 0,
            }
            return true;
        }
        IsDialogMessageW(view.window, message) != 0
    }
}

impl View {
    fn px(&self, units: i32) -> i32 {
        units * self.dpi.get() as i32 / 96
    }

    fn client(&self) -> RECT {
        let mut all: RECT = unsafe { zeroed() };
        unsafe { GetClientRect(self.window, &mut all) };
        all
    }

    fn repaint(&self) {
        unsafe { InvalidateRect(self.window, null(), 0) };
    }

    unsafe fn dress(&self) {
        let theme = style::theme();
        self.theme.set(theme);
        self.ring.take();
        unsafe {
            for (what, value) in [(DWMWA_USE_IMMERSIVE_DARK_MODE, theme.dark as u32), (DWMWA_CAPTION_COLOR, theme.bar)] {
                DwmSetWindowAttribute(self.window, what as u32, &value as *const _ as *const c_void, 4);
            }
            style::dress(self.window, theme.dark, (w!("DarkMode_Explorer"), w!("Explorer")));
            RedrawWindow(self.window, null(), null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN | RDW_FRAME);
        }
    }

    unsafe fn scale(&self) {
        unsafe {
            let font = |size, faces: &[&str]| style::font(self.window, self.px(size), faces);
            let glyphs = ["Segoe Fluent Icons", "Segoe MDL2 Assets"];
            let old = self.fonts.replace(Fonts {
                title: font(15, &["Segoe UI Semibold"]),
                text: font(13, &["Segoe UI Variable Text", "Segoe UI"]),
                small: font(12, &["Segoe UI Variable Text", "Segoe UI"]),
                icon: font(16, &glyphs),
                drive: font(24, &glyphs),
            });
            old.free();
            self.ring.take();
            let place = |control, x, y, w, h| {
                SetWindowPos(control, null_mut(), self.px(x), self.px(y), self.px(w), self.px(h), SWP_NOZORDER | SWP_NOACTIVATE);
            };
            SendMessageW(self.name, WM_SETFONT, self.fonts.get().text as WPARAM, 0);
            place(self.name, MARGIN + 44, 25, SIDE - MARGIN * 2 - 52, 20);
            for (i, button) in self.buttons.iter().enumerate() {
                place(*button, MARGIN, HEIGHT - 92 + 38 * i as i32, SIDE - MARGIN * 2, 32);
            }
        }
    }

    /// Mira cómo va la medición.
    fn tick(&self) {
        let done = self.usage.done.get().is_some();
        if let Some(facts) = self.usage.facts.get()
            && self.label.borrow().is_none()
        {
            *self.label.borrow_mut() = Some(facts.label.clone());
            unsafe {
                SetWindowTextW(self.name, wide(&facts.label).as_ptr());
                EnableWindow(self.name, 1);
            }
        }
        // Una línea que se mueve no debe llevarse la elección a otra.
        let chosen = self.hot.get().and_then(|at| self.parts.borrow().get(at).map(|p| (p.kind, p.path.clone())));
        let parts = self.usage.parts(&self.before);
        self.hot.set(chosen.and_then(|(kind, path)| parts.iter().position(|p| p.kind == kind && p.path == path)));
        self.parts.replace(parts);
        if done {
            unsafe { KillTimer(self.window, TICK) };
        }
        self.measure_scroll();
        self.repaint();
    }

    fn measure_scroll(&self) {
        let (all, count) = (self.client(), self.parts.borrow().len() as i32);
        let (page, whole) = (all.bottom - self.px(TOP), count * self.px(ROW) + self.px(8));
        self.scroll.set(self.scroll.get().min(whole - page).max(0));
        let info = SCROLLINFO { cbSize: size_of::<SCROLLINFO>() as u32, fMask: SIF_ALL, nMin: 0, nMax: whole - 1, nPage: page.max(0) as u32, nPos: self.scroll.get(), nTrackPos: 0 };
        unsafe { SetScrollInfo(self.window, SB_VERT, &info, 1) };
    }

    fn scroll_to(&self, at: i32) {
        self.scroll.set(at);
        self.measure_scroll();
        self.repaint();
    }

    fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        if x < self.px(SIDE) || y < self.px(TOP) {
            return None;
        }
        let at = ((y - self.px(TOP) + self.scroll.get()) / self.px(ROW)) as usize;
        (at < self.parts.borrow().len()).then_some(at)
    }

    fn step(&self, by: i32) {
        let count = self.parts.borrow().len() as i32;
        if count == 0 {
            return;
        }
        let at = self.hot.get().map_or(0, |at| (at as i32 + by).clamp(0, count - 1));
        self.hot.set(Some(at as usize));
        // Que se vea entera.
        let (top, page) = (at * self.px(ROW), self.client().bottom - self.px(TOP));
        self.scroll_to(self.scroll.get().min(top).max(top + self.px(ROW) - page));
    }

    /// Entra en la línea elegida, con la vista que enseña qué ocupa más.
    fn enter(&self) {
        let part = self.hot.get().and_then(|at| self.parts.borrow().get(at).cloned());
        match part.filter(|p| !p.path.is_empty()) {
            // Por dentro solo hay nombres raros: lo útil es vaciarla.
            Some(part) if part.kind == Kind::Bin => {
                unsafe { DestroyWindow(self.window) };
                window::empty_bin(self.usage.root.clone());
            }
            Some(part) => self.leave_to(part.path),
            None => {}
        }
    }

    fn leave_to(&self, path: String) {
        unsafe { DestroyWindow(self.window) };
        window::show_sizes(path);
    }

    /// Windows puede pedir permiso: se espera en otro hilo.
    fn rename(&self) {
        let name = window::text_in(self.name).trim().to_owned();
        if self.label.borrow().as_ref().is_none_or(|had| *had == name) {
            return;
        }
        *self.note.borrow_mut() = t!("Cambiando el nombre…", "Renaming…").into();
        unsafe { EnableWindow(self.name, 0) };
        self.repaint();
        let (window, drive) = (self.window as isize, self.usage.root[..2].to_owned());
        thread::spawn(move || {
            let code = super::rename(&drive, &name);
            unsafe { PostMessageW(window as HWND, WM_NAMED, code as WPARAM, 0) };
        });
    }

    fn named(&self, code: i32) {
        unsafe { EnableWindow(self.name, 1) };
        if code == 0 {
            *self.label.borrow_mut() = Some(window::text_in(self.name).trim().to_owned());
            self.note.borrow_mut().clear();
            window::drives_changed();
        } else {
            let had = self.label.borrow().clone().unwrap_or_default();
            unsafe { SetWindowTextW(self.name, wide(&had).as_ptr()) };
            *self.note.borrow_mut() = if code == ERROR_CANCELLED as i32 { String::new() } else { t!("No se pudo cambiar el nombre", "Couldn't rename the drive").into() };
        }
        self.repaint();
    }

    /// Se dibuja aparte y se copia de una vez: mientras mide se repinta diez veces por segundo.
    unsafe fn paint(&self) {
        unsafe {
            let mut paint: PAINTSTRUCT = zeroed();
            let screen = BeginPaint(self.window, &mut paint);
            let all = self.client();
            let dc = CreateCompatibleDC(screen);
            let canvas = CreateCompatibleBitmap(screen, all.right, all.bottom);
            let old = SelectObject(dc, canvas);
            self.paint_list(dc, all);
            self.paint_side(dc, RECT { right: self.px(SIDE), ..all });
            BitBlt(screen, 0, 0, all.right, all.bottom, dc, 0, 0, SRCCOPY);
            SelectObject(dc, old);
            DeleteObject(canvas);
            DeleteDC(dc);
            EndPaint(self.window, &paint);
        }
    }

    fn paint_side(&self, dc: HDC, all: RECT) {
        let (t, fonts) = (self.theme.get(), self.fonts.get());
        fill(dc, &all, t.bar);
        fill(dc, &RECT { left: all.right - 1, ..all }, t.line);
        let line = |y: i32, tall: i32| RECT { left: self.px(MARGIN), top: self.px(y), right: self.px(SIDE - MARGIN), bottom: self.px(y + tall) };
        let head = line(20, 30);
        draw(dc, fonts.drive, t.accent, "\u{EDA2}", RECT { right: head.left + self.px(26), ..head }, DT_CENTER);
        let typing = unsafe { GetFocus() } == self.name;
        round(dc, &RECT { left: head.left + self.px(36), ..head }, self.px(4), t.field, if typing { t.accent } else { t.line });
        let hint = match self.note.borrow().as_str() {
            "" if typing => t!("Entrar para cambiar el nombre", "Press Enter to rename").to_owned(),
            note => note.to_owned(),
        };
        draw(dc, fonts.small, t.quiet, &hint, RECT { left: head.left + self.px(36), ..line(52, 18) }, DT_END_ELLIPSIS);

        let pair = |y: i32, name: &str, value: &str| {
            draw(dc, fonts.text, t.quiet, name, line(y, 20), DT_END_ELLIPSIS);
            draw(dc, fonts.text, t.text, value, line(y, 20), DT_RIGHT);
        };
        let kind = if unsafe { GetDriveTypeW(wide(&self.usage.root).as_ptr()) } == 2 { t!("Disco extraíble", "Removable drive") } else { t!("Disco local", "Local disk") };
        pair(80, t!("Tipo", "Type"), kind);
        let Some(facts) = self.usage.facts.get() else { return };
        pair(104, t!("Sistema de archivos", "File system"), &facts.system);
        fill(dc, &RECT { bottom: self.px(135) + 1, ..line(135, 0) }, t.line);
        let used = facts.used();
        let sizes = [(t!("Usado", "Used"), used, Some(t.accent)), (t!("Libre", "Free"), facts.free, Some(t.disabled)), (t!("Capacidad", "Capacity"), facts.total, None)];
        for (i, (name, size, color)) in sizes.into_iter().enumerate() {
            let row = line(146 + 42 * i as i32, 20);
            let left = row.left + self.px(18);
            if let Some(color) = color {
                let top = row.top + self.px(5);
                round(dc, &RECT { left: row.left, top, right: row.left + self.px(10), bottom: top + self.px(10) }, self.px(2), color, color);
            }
            draw(dc, fonts.text, t.text, name, RECT { left, ..row }, DT_END_ELLIPSIS);
            draw(dc, fonts.title, t.text, &short_size(size), row, DT_RIGHT);
            let bytes = format!("{} bytes", thousands(size as usize));
            draw(dc, fonts.small, t.quiet, &bytes, RECT { left, top: row.bottom - self.px(2), bottom: row.bottom + self.px(16), ..row }, DT_END_ELLIPSIS);
        }
        let share = used as f64 / facts.total.max(1) as f64;
        let side = self.px(RING);
        let (x, y) = ((all.right - side) / 2, self.px(290));
        let mut picture = self.ring.borrow_mut();
        if picture.is_none() {
            *picture = Bitmap::new(&ring(side as usize, share, t.accent, t.disabled));
        }
        if let Some(picture) = picture.as_ref() {
            picture.blend(dc, x, y, false);
        }
        draw(dc, fonts.title, t.text, &format!("{:.0} %", share * 100.0), RECT { left: x, top: y, right: x + side, bottom: y + side }, DT_CENTER);
    }

    fn paint_list(&self, dc: HDC, all: RECT) {
        let (t, fonts, parts) = (self.theme.get(), self.fonts.get(), self.parts.borrow());
        fill(dc, &all, t.content);
        let (left, right) = (self.px(SIDE + 20), all.right - self.px(20));
        // Lo mayor llena la barra solo si llena el disco: así se ve cuánto pesa cada cosa.
        let whole = self.usage.facts.get().map_or(0, |f| f.used()).max(1);
        for (i, part) in parts.iter().enumerate() {
            let top = self.px(TOP) + i as i32 * self.px(ROW) - self.scroll.get();
            if top + self.px(ROW) < self.px(TOP) || top > all.bottom {
                continue;
            }
            let opens = !part.path.is_empty();
            if self.hot.get() == Some(i) && opens {
                round(dc, &RECT { left: left - self.px(8), top, right: right + self.px(8), bottom: top + self.px(ROW) - self.px(4) }, self.px(4), t.row_hot, t.row_hot);
            }
            let row = RECT { left, top: top + self.px(5), right, bottom: top + self.px(27) };
            let text = left + self.px(32);
            draw(dc, fonts.icon, if opens { t.accent } else { t.quiet }, icon_of(part.kind), RECT { right: left + self.px(20), bottom: row.bottom + self.px(8), ..row }, DT_CENTER);
            draw(dc, fonts.text, t.text, name_of(part), RECT { left: text, right: right - self.px(84), ..row }, if part.kind == Kind::Folder { DT_PATH_ELLIPSIS } else { DT_END_ELLIPSIS });
            draw(dc, fonts.text, t.text, &short_size(part.size), row, DT_RIGHT);
            let bar = RECT { left: text, top: row.bottom + self.px(3), right, bottom: row.bottom + self.px(7) };
            fill(dc, &bar, t.line);
            let long = ((right - text) as f64 * (part.size as f64 / whole as f64).min(1.0)).round() as i32;
            fill(dc, &RECT { right: text + long.max(1), ..bar }, if opens { t.accent } else { t.quiet });
        }
        // La cabecera, encima de lo que se haya desplazado.
        fill(dc, &RECT { left: self.px(SIDE), bottom: self.px(TOP) - self.px(4), ..all }, t.content);
        let head = RECT { left, top: self.px(16), right, bottom: self.px(44) };
        draw(dc, fonts.title, t.text, t!("Qué ocupa espacio", "What takes up space"), head, DT_END_ELLIPSIS);
        let files = thousands(self.usage.files.load(Relaxed));
        let note = match self.usage.done.get() {
            Some(took) => tf!("{files} archivos en {seconds} s", "{files} files in {seconds} s", files = files, seconds = took.as_secs().max(1)),
            None if self.before.is_empty() => tf!("Midiendo… {files} archivos", "Measuring… {files} files", files = files),
            None => tf!("De la última vez. Actualizando… {files} archivos", "From last time. Updating… {files} files", files = files),
        };
        draw(dc, fonts.small, t.quiet, &note, head, DT_RIGHT);
    }

    unsafe fn paint_button(&self, info: &NMCUSTOMDRAW) {
        let (t, dc, area) = (self.theme.get(), info.hdc, info.rc);
        let is = |state| info.uItemState & state != 0;
        let button = info.hdr.hwndFrom;
        let focus = is(CDIS_FOCUS) && unsafe { SendMessageW(button, WM_QUERYUISTATE, 0, 0) } as u32 & UISF_HIDEFOCUS == 0;
        fill(dc, &area, t.bar);
        let back = if is(CDIS_SELECTED) { t.pressed } else if is(CDIS_HOT) { t.hot } else { t.field };
        round(dc, &area, self.px(4), back, if focus { t.text } else { t.line });
        draw(dc, self.fonts.get().text, t.text, &window::text_in(button), area, DT_CENTER);
    }

    unsafe fn pointer(&self, x: i32, y: i32) {
        let hot = self.row_at(x, y);
        if hot != self.hot.replace(hot) {
            self.repaint();
        }
        let mut leave = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.window, dwHoverTime: 0 };
        unsafe { TrackMouseEvent(&mut leave) };
    }
}

impl Fonts {
    unsafe fn free(self) {
        for font in [self.title, self.text, self.small, self.icon, self.drive] {
            unsafe { DeleteObject(font) };
        }
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let Some(view) = current().filter(|v| v.window == window) else { return DefWindowProcW(window, message, wparam, lparam) };
        let (x, y) = (lparam as i16 as i32, (lparam >> 16) as i16 as i32);
        match message {
            WM_PAINT => view.paint(),
            WM_ERASEBKGND => return 1,
            WM_TIMER => view.tick(),
            WM_NAMED => view.named(wparam as i32),
            WM_MOUSEMOVE => view.pointer(x, y),
            WM_MOUSELEAVE => {
                view.hot.set(None);
                view.repaint();
            }
            WM_LBUTTONDOWN => drop(SetFocus(window)),
            WM_LBUTTONUP => {
                view.hot.set(view.row_at(x, y));
                view.enter();
            }
            WM_MOUSEWHEEL => view.scroll_to(view.scroll.get() - (wparam >> 16) as i16 as i32 * view.px(ROW) / 120),
            WM_VSCROLL => {
                let (row, page) = (view.px(ROW), view.client().bottom - view.px(TOP));
                let at = view.scroll.get();
                view.scroll_to(match (wparam & 0xFFFF) as i32 {
                    SB_LINEUP => at - row,
                    SB_LINEDOWN => at + row,
                    SB_PAGEUP => at - page,
                    SB_PAGEDOWN => at + page,
                    SB_THUMBTRACK | SB_THUMBPOSITION => (wparam >> 16) as u16 as i32,
                    _ => at,
                });
            }
            WM_COMMAND => match wparam & 0xFFFF {
                CLOSE => drop(DestroyWindow(window)),
                FOLDERS => view.leave_to(view.usage.root.clone()),
                MORE => drop(shell::verb(GetWindow(window, GW_OWNER) as isize, std::slice::from_ref(&view.usage.root), "properties", false)),
                NAME if matches!((wparam >> 16) as u32, EN_SETFOCUS | EN_KILLFOCUS) => view.repaint(),
                _ => {}
            },
            WM_NOTIFY if (*(lparam as *const NMHDR)).code == NM_CUSTOMDRAW => {
                view.paint_button(&*(lparam as *const NMCUSTOMDRAW));
                return CDRF_SKIPDEFAULT as LRESULT;
            }
            // Desactivado, Windows lo pide como si fuera un rótulo.
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                let (t, dc) = (view.theme.get(), wparam as HDC);
                SetTextColor(dc, t.text);
                SetBkColor(dc, t.field);
                SetDCBrushColor(dc, t.field);
                return GetStockObject(DC_BRUSH) as LRESULT;
            }
            WM_SETTINGCHANGE => view.dress(),
            WM_DPICHANGED => {
                view.dpi.set(wparam as u32 & 0xFFFF);
                let r = &*(lparam as *const RECT);
                SetWindowPos(window, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                view.scale();
                view.measure_scroll();
                view.repaint();
            }
            WM_DESTROY => {
                view.usage.stop.store(true, Relaxed);
                OPEN.with(|o| o.borrow_mut().take());
                view.fonts.get().free();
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
    fn the_ring_shows_the_used_part() {
        let picture = ring(100, 0.75, 0x0000FF, 0x00FF00);
        let at = |x: usize, y: usize| picture.pixels[y * 100 + x];
        // Rojo a la derecha y abajo, verde arriba a la izquierda, y nada en el centro ni en las esquinas.
        assert_eq!((at(92, 50), at(50, 92), at(20, 20)), (0xFFFF0000, 0xFFFF0000, 0xFF00FF00));
        assert_eq!((at(50, 50), at(0, 0)), (0, 0));
    }

    #[test]
    fn every_kind_has_a_name_and_an_icon() {
        let part = |kind| Part { kind, path: "x".into(), size: 0 };
        assert!(super::super::KINDS.iter().all(|k| !name_of(&part(*k)).is_empty() && !icon_of(*k).is_empty()));
    }
}
