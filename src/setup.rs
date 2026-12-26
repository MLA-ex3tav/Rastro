//! La ventana del instalador y del desinstalador, con los colores del icono de Rastro.

use std::{
    cell::{Cell, OnceCell, RefCell},
    ffi::c_void,
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
};

use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::{Controls::*, HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    w,
};

use crate::{
    folder::wide,
    install::{self, Options, VERSION},
    style::{self, Theme, draw, fill, rgb, round},
    update::newer,
    window,
};

const NAVY: COLORREF = rgb(0x0C192E);
const PAPER: COLORREF = rgb(0xF8F9FF);
const PALE: COLORREF = rgb(0xB9C1D9);
const BLUE: COLORREF = rgb(0x0085FF);
const PRIMARY: COLORREF = rgb(0x0867D5);
const PRIMARY_HOT: COLORREF = rgb(0x0872E4);
const PRIMARY_PRESSED: COLORREF = rgb(0x064FA9);

// Los números que Windows usa para Entrar y Escape.
const ACCEPT: usize = 1;
const CANCEL: usize = 2;
const DESKTOP: usize = 3;
const MENU: usize = 4;

const WIDTH: i32 = 740;
const HEIGHT: i32 = 392;
const BAND: i32 = 238;
const MARGIN: i32 = 32;

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Install,
    /// Solo la primera vez: si las carpetas se abren con Rastro.
    Ask,
    Installed,
    Remove,
    Removed,
}

#[derive(Clone, Copy)]
struct Fonts {
    name: HFONT,
    lead: HFONT,
    text: HFONT,
    glyph: HFONT,
}

struct Setup {
    window: HWND,
    accept: HWND,
    cancel: HWND,
    checks: [HWND; 2],
    page: Cell<Page>,
    only_ask: bool,
    problem: RefCell<String>,
    before: Option<String>,
    theme: Theme,
    dpi: Cell<u32>,
    fonts: Cell<Fonts>,
    icon: Cell<HICON>,
}

thread_local!(static SETUP: OnceCell<&'static Setup> = const { OnceCell::new() });

pub fn run(remove: bool) {
    open(if remove { Page::Remove } else { Page::Install });
}

/// Solo la pregunta de las carpetas, para la copia de la Microsoft Store.
pub fn ask() {
    open(Page::Ask);
}

fn open(first: Page) {
    unsafe {
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hIcon: LoadIconW(instance, 1 as _),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: w!("RastroInstalador"),
            ..zeroed()
        };
        RegisterClassExW(&class);
        let title = match first {
            Page::Remove => tw!("Desinstalar Rastro", "Uninstall Rastro"),
            Page::Ask => w!("Rastro"),
            _ => tw!("Instalar Rastro", "Install Rastro"),
        };
        let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let window = CreateWindowExW(0, class.lpszClassName, title, style, CW_USEDEFAULT, CW_USEDEFAULT, 100, 100, null_mut(), null_mut(), instance, null());
        assert!(!window.is_null(), "no se pudo crear la ventana");
        let button = |text, style: i32, id: usize| {
            CreateWindowExW(0, w!("BUTTON"), text, WS_CHILD | WS_TABSTOP | style as u32, 0, 0, 0, 0, window, id as HMENU, instance, null())
        };
        let checks = [
            button(tw!("Crear un acceso directo en el escritorio", "Create a desktop shortcut"), BS_AUTOCHECKBOX, DESKTOP),
            button(tw!("Añadir «Abrir en Rastro» al menú contextual", "Add “Open in Rastro” to the right-click menu"), BS_AUTOCHECKBOX, MENU),
        ];
        let options = install::options();
        for (check, on) in checks.iter().zip([options.desktop, options.menu]) {
            SendMessageW(*check, BM_SETCHECK, on as usize, 0);
        }
        let dpi = GetDpiForWindow(window);
        let setup: &'static Setup = Box::leak(Box::new(Setup {
            window,
            checks,
            accept: button(w!(""), BS_DEFPUSHBUTTON, ACCEPT),
            cancel: button(w!(""), BS_PUSHBUTTON, CANCEL),
            page: Cell::new(first),
            only_ask: first == Page::Ask,
            problem: RefCell::default(),
            before: install::installed_version(),
            theme: style::theme(),
            dpi: Cell::new(dpi),
            fonts: Cell::new(zeroed()),
            icon: Cell::new(null_mut()),
        }));
        SETUP.with(|s| s.set(setup).ok().unwrap());
        // La barra de título continúa la franja del icono.
        for (what, value) in [(DWMWA_USE_IMMERSIVE_DARK_MODE, 1), (DWMWA_CAPTION_COLOR, NAVY), (DWMWA_TEXT_COLOR, PALE)] {
            DwmSetWindowAttribute(window, what as u32, &value as *const _ as *const c_void, 4);
        }
        setup.scale();
        let mut area = RECT { left: 0, top: 0, right: setup.px(WIDTH), bottom: setup.px(HEIGHT) };
        AdjustWindowRectExForDpi(&mut area, style, 0, 0, dpi);
        let (wide, tall) = (area.right - area.left, area.bottom - area.top);
        let mut screen = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..zeroed() };
        GetMonitorInfoW(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST), &mut screen);
        let work = screen.rcWork;
        SetWindowPos(window, null_mut(), (work.left + work.right - wide) / 2, (work.top + work.bottom - tall) / 2, wide, tall, SWP_NOZORDER);
        setup.show(first);
        ShowWindow(window, SW_SHOWNORMAL);

        let mut message: MSG = zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(window, &message) == 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        if setup.page.get() == Page::Removed {
            install::erase();
        }
    }
}

impl Setup {
    fn px(&self, units: i32) -> i32 {
        units * self.dpi.get() as i32 / 96
    }

    unsafe fn scale(&self) {
        unsafe {
            let text = ["Segoe UI Variable Text", "Segoe UI"];
            let font = |size, faces: &[&str]| style::font(self.window, self.px(size), faces);
            let old = self.fonts.replace(Fonts {
                name: font(36, &["Segoe UI Semibold"]),
                lead: font(22, &["Segoe UI Semibold"]),
                text: font(14, &text),
                glyph: font(12, &["Segoe Fluent Icons", "Segoe MDL2 Assets"]),
            });
            for font in [old.name, old.lead, old.text, old.glyph] {
                DeleteObject(font);
            }
            let side = self.px(136);
            DestroyIcon(self.icon.replace(LoadImageW(GetModuleHandleW(null()), 1 as _, IMAGE_ICON, side, side, 0)));
            let place = |control, x, y, w, h| {
                SetWindowPos(control, null_mut(), self.px(x), self.px(y), self.px(w), self.px(h), SWP_NOZORDER | SWP_NOACTIVATE);
            };
            for (i, check) in self.checks.iter().enumerate() {
                place(*check, BAND + MARGIN - 4, 165 + i as i32 * 43, WIDTH - BAND - MARGIN * 2 + 8, 36);
            }
            place(self.accept, WIDTH - MARGIN - 140, HEIGHT - 66, 140, 40);
            place(self.cancel, WIDTH - MARGIN - 140 - 10 - 110, HEIGHT - 66, 110, 40);
        }
    }

    /// Título, explicación y botones de cada paso.
    fn words(&self) -> (String, [String; 2], &'static str, &'static str) {
        let home = install::home().display().to_string();
        match self.page.get() {
            Page::Install => {
                let (lead, accept) = match &self.before {
                    None => (t!("Instalar Rastro", "Install Rastro").into(), t!("Instalar", "Install")),
                    Some(v) if v == VERSION => (tf!("Rastro {v} ya está instalado", "Rastro {v} is already installed", v = v), t!("Reinstalar", "Reinstall")),
                    Some(v) if newer(VERSION, v) => (tf!("Se actualizará Rastro {v} a la {VERSION}", "Rastro {v} will be updated to {VERSION}", v = v, VERSION = VERSION), t!("Actualizar", "Update")),
                    Some(v) => (tf!("Tienes una versión más nueva: la {v}", "You have a newer version: {v}", v = v), t!("Instalar esta", "Install this one")),
                };
                (lead, [t!("Carpeta de instalación para tu usuario", "Install folder for your user").into(), home], accept, t!("Cancelar", "Cancel"))
            }
            Page::Ask => (
                t!("¿Abrir las carpetas con Rastro?", "Open folders with Rastro?").into(),
                [t!("Rastro abrirá las carpetas y los discos de forma predeterminada.", "Rastro will open folders and drives by default.").into(), t!("Puedes cambiarlo cuando quieras en los ajustes de Rastro.", "You can change this at any time in Rastro's settings.").into()],
                t!("Sí, usar Rastro", "Yes, use Rastro"),
                t!("Ahora no", "Not now"),
            ),
            Page::Installed => (
                t!("Rastro está instalado", "Rastro is installed").into(),
                [t!("Lo encontrarás en el menú Inicio.", "You'll find it in the Start menu.").into(), t!("Cuando haya una versión nueva, te avisará en la propia ventana.", "When there's a new version, it will tell you in its own window.").into()],
                t!("Abrir Rastro", "Open Rastro"),
                t!("Cerrar", "Close"),
            ),
            Page::Remove => (
                t!("¿Quitar Rastro de este equipo?", "Remove Rastro from this PC?").into(),
                [t!("Se cerrarán sus ventanas. Tus archivos no se tocan.", "Its windows will close. Your files won't be touched.").into(), String::new()],
                t!("Desinstalar", "Uninstall"),
                t!("Cancelar", "Cancel"),
            ),
            Page::Removed => (t!("Rastro se ha desinstalado", "Rastro has been uninstalled").into(), [t!("Ya puedes cerrar esta ventana.", "You can close this window.").into(), String::new()], t!("Cerrar", "Close"), ""),
        }
    }

    fn show(&self, page: Page) {
        self.page.set(page);
        let (_, _, accept, cancel) = self.words();
        unsafe {
            for (button, text) in [(self.accept, accept), (self.cancel, cancel)] {
                SetWindowTextW(button, wide(text).as_ptr());
                ShowWindow(button, if text.is_empty() { SW_HIDE } else { SW_SHOWNA });
            }
            for check in self.checks {
                ShowWindow(check, if page == Page::Install { SW_SHOWNA } else { SW_HIDE });
            }
            SetFocus(self.accept);
            RedrawWindow(self.window, null(), null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN);
        }
    }

    fn accept(&self) {
        match self.page.get() {
            Page::Install => {
                let on = |i: usize| unsafe { SendMessageW(self.checks[i], BM_GETCHECK, 0, 0) == BST_CHECKED as isize };
                let wait = unsafe { SetCursor(LoadCursorW(null_mut(), IDC_WAIT)) };
                let done = install::install(Options { desktop: on(0), menu: on(1) });
                unsafe { SetCursor(wait) };
                match done {
                    Ok(()) if self.before.is_none() && !install::opens_folders() => self.show(Page::Ask),
                    Ok(()) => self.show(Page::Installed),
                    Err(error) => {
                        *self.problem.borrow_mut() = tf!("No se pudo instalar: {error}", "Couldn't install: {error}", error = error);
                        unsafe { InvalidateRect(self.window, null(), 0) };
                    }
                }
            }
            Page::Ask => match install::set_opens_folders(true) {
                Ok(()) if self.only_ask => self.close(),
                Ok(()) => self.show(Page::Installed),
                Err(_) => {
                    *self.problem.borrow_mut() = t!("No se pudo cambiar. Prueba más tarde en los ajustes de Rastro.", "Couldn't change it. Try later in Rastro's settings.").into();
                    if self.only_ask {
                        unsafe { InvalidateRect(self.window, null(), 0) };
                        return;
                    }
                    self.show(Page::Installed);
                }
            },
            Page::Installed => {
                let _ = std::process::Command::new(install::home().join("rastro.exe")).spawn();
                self.close();
            }
            Page::Remove => {
                install::uninstall();
                self.show(Page::Removed);
            }
            Page::Removed => self.close(),
        }
    }

    fn close(&self) {
        unsafe { DestroyWindow(self.window) };
    }

    unsafe fn paint(&self) {
        unsafe {
            let mut paint: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(self.window, &mut paint);
            let (t, fonts) = (self.theme, self.fonts.get());
            let mut all: RECT = zeroed();
            GetClientRect(self.window, &mut all);
            let band = RECT { right: self.px(BAND), ..all };
            let steps: i32 = 64;
            for i in 0..steps {
                let glow = (steps - (2 * i - steps).abs()) as u32;
                let color = rgb(0x0C192E + ((glow / 8) << 16) + ((glow / 3) << 8) + glow / 2);
                fill(dc, &RECT { top: all.bottom * i / steps, bottom: all.bottom * (i + 1) / steps, ..band }, color);
            }
            fill(dc, &RECT { left: band.right, ..all }, t.bar);

            // Estelas afiladas detrás de la carpeta.
            let pen = SelectObject(dc, GetStockObject(NULL_PEN));
            for (x, end, y, h, color) in [
                (0, 112, 103, 3, rgb(0x26436B)), (16, 99, 120, 5, BLUE),
                (0, 100, 134, 7, rgb(0x175FA7)), (0, 85, 150, 4, rgb(0x55BDFF)),
                (20, 98, 165, 5, BLUE), (0, 90, 181, 2, rgb(0x26436B)),
                (0, 64, 198, 3, rgb(0x26436B)),
            ] {
                let points = [(x, y + 8), (end, y), (end, y + h)].map(|(x, y)| POINT { x: self.px(x), y: self.px(y) });
                let brush = CreateSolidBrush(color);
                let old = SelectObject(dc, brush);
                Polygon(dc, points.as_ptr(), 3);
                SelectObject(dc, old);
                DeleteObject(brush);
            }
            SelectObject(dc, pen);
            let side = self.px(136);
            DrawIconEx(dc, self.px(51), self.px(84), self.icon.get(), side, side, 0, null_mut(), DI_NORMAL);
            let label = |y, h| RECT { top: self.px(y), bottom: self.px(y + h), ..band };
            draw(dc, fonts.name, PAPER, "Rastro", label(216, 48), DT_CENTER);
            draw(dc, fonts.text, PALE, &tf!("Versión {VERSION}", "Version {VERSION}", VERSION = VERSION), label(268, 22), DT_CENTER);
            let line = |y: i32, height: i32| RECT { left: self.px(BAND + MARGIN), top: self.px(y), right: all.right - self.px(MARGIN), bottom: self.px(y + height) };
            fill(dc, &line(HEIGHT - 88, 1), t.line);

            let (lead, [first, second], ..) = self.words();
            draw(dc, fonts.lead, t.text, &lead, line(38, 34), DT_END_ELLIPSIS);
            draw(dc, fonts.text, t.quiet, &first, line(82, 22), DT_END_ELLIPSIS);
            draw(dc, fonts.text, t.text, &second, line(109, 22), if self.page.get() == Page::Install { DT_PATH_ELLIPSIS } else { DT_END_ELLIPSIS });
            draw(dc, fonts.text, t.text, &self.problem.borrow(), line(HEIGHT - 118, 24), DT_END_ELLIPSIS);
            EndPaint(self.window, &paint);
        }
    }

    unsafe fn paint_button(&self, info: &NMCUSTOMDRAW) {
        let (t, fonts, dc, area) = (self.theme, self.fonts.get(), info.hdc, info.rc);
        let is = |state| info.uItemState & state != 0;
        let button = info.hdr.hwndFrom;
        // El borde del foco solo aparece si se usa el teclado, como en el resto de Windows.
        let focus = is(CDIS_FOCUS) && unsafe { SendMessageW(button, WM_QUERYUISTATE, 0, 0) } as u32 & UISF_HIDEFOCUS == 0;
        fill(dc, &area, t.bar);
        let text = window::text_in(button);
        if self.checks.contains(&button) {
            let on = unsafe { SendMessageW(button, BM_GETCHECK, 0, 0) } == BST_CHECKED as isize;
            if focus {
                round(dc, &area, self.px(4), t.bar, t.text);
            }
            let (side, left) = (self.px(18), area.left + self.px(4));
            let top = (area.top + area.bottom - side) / 2;
            let square = RECT { left, top, right: left + side, bottom: top + side };
            let back = if on && is(CDIS_HOT) { PRIMARY_HOT } else if on { PRIMARY } else if is(CDIS_HOT) { t.hot } else { t.field };
            round(dc, &square, self.px(5), back, if on { PRIMARY } else { t.quiet });
            if on {
                draw(dc, fonts.glyph, PAPER, "\u{E73E}", square, DT_CENTER);
            }
            return draw(dc, fonts.text, t.text, &text, RECT { left: square.right + self.px(10), ..area }, DT_END_ELLIPSIS);
        }
        let main = button == self.accept;
        let back = match (main, is(CDIS_SELECTED), is(CDIS_HOT)) {
            (true, true, _) => PRIMARY_PRESSED,
            (true, _, true) => PRIMARY_HOT,
            (true, ..) => PRIMARY,
            (_, true, _) => t.pressed,
            (_, _, true) => t.hot,
            _ => t.field,
        };
        let border = if focus { t.text } else if main { back } else { t.line };
        round(dc, &area, self.px(9), back, border);
        draw(dc, fonts.text, if main { PAPER } else { t.text }, &text, area, DT_CENTER);
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let Some(setup) = SETUP.with(|s| s.get().copied()) else { return DefWindowProcW(window, message, wparam, lparam) };
        match message {
            WM_PAINT => setup.paint(),
            WM_ERASEBKGND => return 1,
            WM_COMMAND => match wparam & 0xFFFF {
                ACCEPT => setup.accept(),
                CANCEL if setup.page.get() == Page::Ask && !setup.only_ask => setup.show(Page::Installed),
                CANCEL => setup.close(),
                _ => {}
            },
            WM_NOTIFY if (*(lparam as *const NMHDR)).code == NM_CUSTOMDRAW => {
                setup.paint_button(&*(lparam as *const NMCUSTOMDRAW));
                return CDRF_SKIPDEFAULT as LRESULT;
            }
            WM_DPICHANGED => {
                setup.dpi.set(wparam as u32 & 0xFFFF);
                let r = &*(lparam as *const RECT);
                SetWindowPos(window, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                setup.scale();
                InvalidateRect(window, null(), 0);
            }
            WM_DESTROY => PostQuitMessage(0),
            _ => return DefWindowProcW(window, message, wparam, lparam),
        }
        0
    }
}
