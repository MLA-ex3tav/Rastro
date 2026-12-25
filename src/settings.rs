//! La ventana de ajustes: pequeña, sin guardar ni aceptar. Cada casilla se aplica al pulsarla.

use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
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
    w,
};

use crate::{
    folder::wide,
    install::{self, SETTINGS, VERSION},
    style::{self, Theme, draw, fill, round},
    window,
};

// El número que Windows usa para Escape.
const CLOSE: usize = 2;
const ACTION: usize = 3;
const FIRST: usize = 10;

const WIDTH: i32 = 460;
const HEIGHT: i32 = 556;
const MARGIN: i32 = 24;
const FOOT: i32 = 484;

#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Resume,
    Thumbs,
    Panel,
    AutoPanel,
    FastCopy,
    Verify,
    Folders,
    Menu,
    Desktop,
    AutoCheck,
}

/// Cada casilla con su altura en la ventana.
const CHOICES: [(Choice, &str, i32); 10] = [
    (Choice::Resume, "Seguir donde lo dejé, con las mismas pestañas", 42),
    (Choice::Thumbs, "Ver los archivos en miniaturas", 72),
    (Choice::Panel, "Mostrar siempre el panel de vista previa", 102),
    (Choice::AutoPanel, "Abrirlo solo al elegir algo que se pueda ver", 132),
    (Choice::FastCopy, "Copiar con Rastro: más rápido, con cola y pausa", 196),
    (Choice::Verify, "Comprobar cada archivo después de copiarlo (tarda más)", 226),
    (Choice::Folders, "Abrir las carpetas con Rastro", 290),
    (Choice::Menu, "«Abrir en Rastro» en el clic derecho de las carpetas", 320),
    (Choice::Desktop, "Acceso directo en el escritorio", 350),
    (Choice::AutoCheck, "Buscar versiones nuevas y avisarme", 414),
];
const TITLES: [(&str, i32); 4] = [("Al abrir Rastro", 16), ("Copiar y mover", 170), ("Windows", 264), ("Actualizaciones", 388)];

/// Qué hace el botón de abajo.
#[derive(Clone, Copy, PartialEq)]
pub enum Action {
    Check,
    Update,
    /// Hay algo en marcha.
    Wait,
}

/// Abrir con las pestañas de la última vez.
pub fn resumes() -> bool {
    install::read_number(SETTINGS, "Resume") != Some(0)
}

/// Las pestañas de la última vez, como las escribe `window`.
pub fn session() -> String {
    install::read_text(SETTINGS, "Session").unwrap_or_default()
}

pub fn keep_session(text: &str) {
    let _ = install::write_text(SETTINGS, "Session", text);
}

/// Carpetas fijadas en el panel de la izquierda. Ninguna ruta puede llevar `|`.
pub fn favorites() -> Vec<String> {
    install::read_text(SETTINGS, "Favorites").unwrap_or_default().split('|').filter(|p| !p.is_empty()).map(str::to_owned).collect()
}

/// Añade o quita una. Dice si se pudo guardar.
pub fn set_favorite(path: &str, on: bool) -> bool {
    // Se vuelve a leer: puede haberla cambiado otra ventana.
    let mut all = favorites();
    all.retain(|p| !p.eq_ignore_ascii_case(path));
    if on {
        all.push(path.to_owned());
    }
    install::write_text(SETTINGS, "Favorites", &all.join("|")).is_ok()
}

pub fn thumbs() -> bool {
    install::read_number(SETTINGS, "Thumbs") == Some(1)
}

pub fn panel() -> bool {
    install::read_number(SETTINGS, "Panel") == Some(1)
}

/// Si el panel sale solo. Sí, salvo que se quite.
pub fn auto_panel() -> bool {
    install::read_number(SETTINGS, "AutoPanel") != Some(0)
}

/// Ancho del panel, si la persona lo ha cambiado.
pub fn panel_width() -> Option<i32> {
    install::read_number(SETTINGS, "PanelWidth").map(|units| units.min(10_000) as i32)
}

pub fn keep_panel_width(units: i32) {
    let _ = install::write_number(SETTINGS, "PanelWidth", units.max(0) as u32);
}

/// Volumen del reproductor, de 0 a 1.
pub fn volume() -> f64 {
    install::read_number(SETTINGS, "Volume").map_or(1.0, |v| v.min(100) as f64 / 100.0)
}

pub fn keep_volume(volume: f64) {
    let _ = install::write_number(SETTINGS, "Volume", (volume * 100.0).round() as u32);
}

/// Pegar con el motor propio y no con el de Windows.
pub fn fast_copy() -> bool {
    install::read_number(SETTINGS, "FastCopy") != Some(0)
}

pub fn verify() -> bool {
    install::read_number(SETTINGS, "Verify") == Some(1)
}

pub fn auto_check() -> bool {
    install::read_number(SETTINGS, "AutoCheck") != Some(0)
}

#[derive(Clone, Copy)]
struct Fonts {
    title: HFONT,
    text: HFONT,
    glyph: HFONT,
}

struct Settings {
    window: HWND,
    checks: [HWND; 10],
    button: HWND,
    status: RefCell<String>,
    action: Cell<Action>,
    theme: Cell<Theme>,
    dpi: Cell<u32>,
    fonts: Cell<Fonts>,
}

thread_local!(static OPEN: RefCell<Option<Rc<Settings>>> = const { RefCell::new(None) });

fn current() -> Option<Rc<Settings>> {
    OPEN.with(|o| o.borrow().clone())
}

/// Abre los ajustes, o los trae delante si ya lo están.
pub fn open(owner: HWND, text: &str, action: Action) {
    if let Some(settings) = current() {
        unsafe { SetForegroundWindow(settings.window) };
        return;
    }
    unsafe {
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hIcon: LoadIconW(instance, 1 as _),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: w!("RastroAjustes"),
            ..zeroed()
        };
        // Las siguientes veces ya existe, y no pasa nada.
        RegisterClassExW(&class);
        let style = WS_CAPTION | WS_SYSMENU | WS_POPUP | WS_CLIPCHILDREN;
        let window = CreateWindowExW(0, class.lpszClassName, w!("Ajustes"), style, 0, 0, 100, 100, owner, null_mut(), instance, null());
        if window.is_null() {
            return;
        }
        let installed = install::is_installed_copy();
        let button = |text: &str, style: i32, id: usize, on: bool| {
            let style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | style as u32 | if on { 0 } else { WS_DISABLED };
            CreateWindowExW(0, w!("BUTTON"), wide(text).as_ptr(), style, 0, 0, 0, 0, window, id as HMENU, instance, null())
        };
        let options = install::options();
        let mut checks = [null_mut(); 10];
        for (i, (choice, text, _)) in CHOICES.into_iter().enumerate() {
            let (on, usable) = match choice {
                Choice::Resume => (resumes(), true),
                Choice::Thumbs => (thumbs(), true),
                Choice::Panel => (panel(), true),
                Choice::AutoPanel => (auto_panel(), true),
                Choice::FastCopy => (fast_copy(), true),
                Choice::Verify => (verify(), fast_copy()),
                Choice::Folders => (installed && install::opens_folders(), installed),
                Choice::Menu => (options.menu && installed, installed),
                Choice::Desktop => (options.desktop && installed, installed),
                Choice::AutoCheck => (auto_check() && installed, installed),
            };
            checks[i] = button(text, BS_AUTOCHECKBOX, FIRST + i, usable);
            SendMessageW(checks[i], BM_SETCHECK, on as usize, 0);
        }
        let dpi = GetDpiForWindow(owner);
        let settings = Rc::new(Settings {
            window,
            checks,
            button: button("", BS_PUSHBUTTON, ACTION, installed),
            status: RefCell::default(),
            action: Cell::new(action),
            theme: Cell::new(style::theme()),
            dpi: Cell::new(dpi),
            fonts: Cell::new(zeroed()),
        });
        OPEN.with(|o| *o.borrow_mut() = Some(settings.clone()));
        settings.dress();
        settings.scale();
        settings.say(if installed { text } else { "Copia sin instalar: no se actualiza sola" }, action);

        let mut area = RECT { left: 0, top: 0, right: settings.px(WIDTH), bottom: settings.px(HEIGHT) };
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
        ShowWindow(window, SW_SHOWNORMAL);
        SetFocus(settings.checks[0]);
    }
}

/// Cuenta en los ajustes cómo va la actualización. Dice si estaban abiertos.
pub fn status(text: &str, action: Action) -> bool {
    let open = current();
    if let Some(settings) = &open {
        settings.say(text, action);
    }
    open.is_some()
}

/// Tab, espacio y Escape dentro de los ajustes.
pub fn takes(message: &MSG) -> bool {
    current().is_some_and(|s| unsafe { IsDialogMessageW(s.window, message) != 0 })
}

impl Settings {
    fn px(&self, units: i32) -> i32 {
        units * self.dpi.get() as i32 / 96
    }

    fn say(&self, text: &str, action: Action) {
        *self.status.borrow_mut() = text.to_owned();
        self.action.set(action);
        let name = if action == Action::Update { w!("Actualizar ahora") } else { w!("Buscar actualizaciones") };
        unsafe {
            SetWindowTextW(self.button, name);
            EnableWindow(self.button, (action != Action::Wait && install::is_installed_copy()) as i32);
            InvalidateRect(self.window, null(), 0);
            InvalidateRect(self.button, null(), 0);
        }
    }

    unsafe fn dress(&self) {
        let theme = style::theme();
        self.theme.set(theme);
        unsafe {
            for (what, value) in [(DWMWA_USE_IMMERSIVE_DARK_MODE, theme.dark as u32), (DWMWA_CAPTION_COLOR, theme.bar)] {
                DwmSetWindowAttribute(self.window, what as u32, &value as *const _ as *const c_void, 4);
            }
            RedrawWindow(self.window, null(), null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN);
        }
    }

    unsafe fn scale(&self) {
        unsafe {
            let font = |size, faces: &[&str]| style::font(self.window, self.px(size), faces);
            let old = self.fonts.replace(Fonts {
                title: font(12, &["Segoe UI Semibold"]),
                text: font(12, &["Segoe UI Variable Text", "Segoe UI"]),
                glyph: font(11, &["Segoe Fluent Icons", "Segoe MDL2 Assets"]),
            });
            old.free();
            let place = |control, x, y, w, h| {
                SetWindowPos(control, null_mut(), self.px(x), self.px(y), self.px(w), self.px(h), SWP_NOZORDER | SWP_NOACTIVATE);
            };
            for (check, (_, _, top)) in self.checks.iter().zip(CHOICES) {
                place(*check, MARGIN - 4, top, WIDTH - MARGIN * 2 + 8, 28);
            }
            place(self.button, WIDTH - MARGIN - 160, FOOT + 20, 160, 32);
        }
    }

    /// Una casilla recién pulsada.
    fn choose(&self, at: usize) {
        let on = unsafe { SendMessageW(self.checks[at], BM_GETCHECK, 0, 0) } == BST_CHECKED as isize;
        let keep = |name| install::write_number(SETTINGS, name, on as u32);
        let done = match CHOICES[at].0 {
            Choice::Resume => keep("Resume").inspect(|_| {
                if !on {
                    keep_session("");
                }
            }),
            Choice::Thumbs => keep("Thumbs").inspect(|_| window::use_thumbs(on)),
            Choice::Panel => keep("Panel").inspect(|_| window::use_panel(on)),
            Choice::AutoPanel => keep("AutoPanel"),
            Choice::FastCopy => keep("FastCopy").inspect(|_| unsafe {
                // Comprobar solo sabe hacerlo el motor propio.
                EnableWindow(self.checks[at + 1], on as i32);
            }),
            Choice::Verify => keep("Verify"),
            Choice::Folders => install::set_opens_folders(on),
            Choice::Menu => install::set_menu(on),
            Choice::Desktop => install::set_desktop(on),
            Choice::AutoCheck => keep("AutoCheck"),
        };
        if done.is_err() {
            // Que la casilla no diga lo que no es.
            unsafe { SendMessageW(self.checks[at], BM_SETCHECK, !on as usize, 0) };
            self.say("No se pudo guardar el cambio", self.action.get());
        }
    }

    unsafe fn paint(&self) {
        unsafe {
            let mut paint: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(self.window, &mut paint);
            let (t, fonts) = (self.theme.get(), self.fonts.get());
            let mut all: RECT = zeroed();
            GetClientRect(self.window, &mut all);
            fill(dc, &all, t.bar);
            let foot = self.px(FOOT);
            fill(dc, &RECT { top: foot, bottom: foot + 1, ..all }, t.line);
            let line = |y: i32, right: i32| RECT { left: self.px(MARGIN), top: self.px(y), right: self.px(WIDTH - right), bottom: self.px(y + 22) };
            for (title, top) in TITLES {
                draw(dc, fonts.title, t.quiet, title, line(top, MARGIN), DT_END_ELLIPSIS);
            }
            let beside = MARGIN + 160 + 12;
            draw(dc, fonts.text, t.text, &format!("Rastro {VERSION}"), line(FOOT + 14, beside), DT_END_ELLIPSIS);
            draw(dc, fonts.text, t.quiet, &self.status.borrow(), line(FOOT + 36, beside), DT_END_ELLIPSIS);
            EndPaint(self.window, &paint);
        }
    }

    unsafe fn paint_button(&self, info: &NMCUSTOMDRAW) {
        let (t, fonts, dc, area) = (self.theme.get(), self.fonts.get(), info.hdc, info.rc);
        let is = |state| info.uItemState & state != 0;
        let button = info.hdr.hwndFrom;
        // El borde del foco solo aparece si se usa el teclado, como en el resto de Windows.
        let focus = is(CDIS_FOCUS) && unsafe { SendMessageW(button, WM_QUERYUISTATE, 0, 0) } as u32 & UISF_HIDEFOCUS == 0;
        let color = if is(CDIS_DISABLED) { t.disabled } else { t.text };
        fill(dc, &area, t.bar);
        let text = window::text_in(button);
        if button == self.button {
            let back = if is(CDIS_SELECTED) { t.pressed } else if is(CDIS_HOT) { t.hot } else { t.field };
            round(dc, &area, self.px(4), back, if focus { t.text } else { t.line });
            return draw(dc, fonts.text, color, &text, area, DT_CENTER);
        }
        if focus {
            round(dc, &area, self.px(4), t.bar, t.text);
        }
        let on = unsafe { SendMessageW(button, BM_GETCHECK, 0, 0) } == BST_CHECKED as isize;
        let (side, left) = (self.px(16), area.left + self.px(4));
        let top = (area.top + area.bottom - side) / 2;
        let square = RECT { left, top, right: left + side, bottom: top + side };
        let (back, border) = match (on, is(CDIS_HOT)) {
            _ if is(CDIS_DISABLED) => (t.bar, t.disabled),
            (true, false) => (t.accent, t.accent),
            (true, true) => (t.accent_hot, t.accent_hot),
            (false, true) => (t.hot, t.quiet),
            (false, false) => (t.field, t.quiet),
        };
        round(dc, &square, self.px(3), back, border);
        if on {
            draw(dc, fonts.glyph, t.on_accent, "\u{E73E}", square, DT_CENTER);
        }
        draw(dc, fonts.text, color, &text, RECT { left: square.right + self.px(10), ..area }, DT_END_ELLIPSIS);
    }
}

impl Fonts {
    unsafe fn free(self) {
        for font in [self.title, self.text, self.glyph] {
            unsafe { DeleteObject(font) };
        }
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let Some(settings) = current().filter(|s| s.window == window) else { return DefWindowProcW(window, message, wparam, lparam) };
        match message {
            WM_PAINT => settings.paint(),
            WM_ERASEBKGND => return 1,
            WM_COMMAND => match wparam & 0xFFFF {
                CLOSE => drop(DestroyWindow(window)),
                ACTION => window::update_now(settings.action.get() == Action::Update),
                id if (FIRST..FIRST + CHOICES.len()).contains(&id) => settings.choose(id - FIRST),
                _ => {}
            },
            WM_NOTIFY if (*(lparam as *const NMHDR)).code == NM_CUSTOMDRAW => {
                settings.paint_button(&*(lparam as *const NMCUSTOMDRAW));
                return CDRF_SKIPDEFAULT as LRESULT;
            }
            WM_SETTINGCHANGE => settings.dress(),
            WM_DPICHANGED => {
                settings.dpi.set(wparam as u32 & 0xFFFF);
                let r = &*(lparam as *const RECT);
                SetWindowPos(window, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                settings.scale();
                InvalidateRect(window, null(), 0);
            }
            WM_DESTROY => {
                OPEN.with(|o| o.borrow_mut().take());
                settings.fonts.get().free();
            }
            _ => return DefWindowProcW(window, message, wparam, lparam),
        }
        0
    }
}
