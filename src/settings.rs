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
    lang::{self, Text},
    folder::wide,
    install::{self, SETTINGS, VERSION},
    standby,
    style::{self, Theme, draw, fill, round},
    window,
};

// El número que Windows usa para Escape.
const CLOSE: usize = 2;
const ACTION: usize = 3;
const LANGUAGE: usize = 4;
const FIRST: usize = 10;

const WIDTH: i32 = 510;
const HEIGHT: i32 = FOOT + 72;
const MARGIN: i32 = 24;
const FOOT: i32 = 548;
const BUTTON_WIDTH: i32 = 174;

#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Resume,
    Thumbs,
    Resident,
    Panel,
    AutoPanel,
    FastCopy,
    Verify,
    Folders,
    Menu,
    Desktop,
    AutoCheck,
}

const TITLES: [(Text, &str, i32); 5] = [
    (Text("General", "General"), "\u{E713}", 12),
    (Text("Vista previa", "Preview"), "\u{E7B3}", 166),
    (Text("Transferencia de archivos", "File transfers"), "\u{E8C8}", 262),
    (Text("Integración con Windows", "Windows integration"), "\u{E770}", 358),
    (Text("Actualizaciones", "Updates"), "\u{E72C}", 482),
];

/// Si es la primera vez que se abre; la siguiente ya no.
pub fn first_time() -> bool {
    install::read_number(SETTINGS, "Asked").is_none() && install::write_number(SETTINGS, "Asked", 1).is_ok()
}

/// Posiciones en unidades a 96 ppp, en orden de tabulación.
const CHOICES: [(Choice, Text, i32); 11] = [
    (Choice::Resume, Text("Restaurar las pestañas de la sesión anterior", "Restore tabs from the previous session"), 38),
    (Choice::Thumbs, Text("Mostrar archivos como miniaturas", "Show files as thumbnails"), 66),
    (Choice::Resident, Text("Dejar una ventana preparada para abrir antes", "Keep a window ready so it opens faster"), 94),
    (Choice::Panel, Text("Mostrar siempre el panel de vista previa", "Always show the preview pane"), 192),
    (Choice::AutoPanel, Text("Abrir el panel al seleccionar un archivo compatible", "Open the pane when a supported file is selected"), 220),
    (Choice::FastCopy, Text("Usar Rastro para copiar y mover archivos", "Use Rastro to copy and move files"), 288),
    (Choice::Verify, Text("Verificar la integridad de cada archivo después de copiarlo", "Verify the integrity of each file after copying"), 316),
    (Choice::Folders, Text("Usar Rastro como explorador de carpetas predeterminado", "Use Rastro as the default file manager"), 384),
    (Choice::Menu, Text("Añadir «Abrir en Rastro» al menú contextual de las carpetas", "Add “Open in Rastro” to the folder context menu"), 412),
    (Choice::Desktop, Text("Crear un acceso directo en el escritorio", "Create a desktop shortcut"), 440),
    (Choice::AutoCheck, Text("Buscar actualizaciones automáticamente", "Automatically check for updates"), 508),
];

/// La fila del idioma, con su lista desplegable.
const LANGUAGE_TOP: i32 = 124;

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

/// Deja una ventana hecha y sin enseñar. Sí, salvo que se quite. En la copia de la Store al revés: no se pone al día
/// mientras quede algo suyo abierto.
pub fn resident() -> bool {
    install::read_number(SETTINGS, "Resident").map_or_else(|| !install::is_store_copy(), |on| on == 1)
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

/// Todas las canciones igual de altas. Sí, salvo que se quite.
pub fn even_songs() -> bool {
    install::read_number(SETTINGS, "EvenSongs") != Some(0)
}

pub fn keep_even_songs(on: bool) {
    let _ = install::write_number(SETTINGS, "EvenSongs", on as u32);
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
    icon: HFONT,
}

struct Settings {
    window: HWND,
    checks: [HWND; 11],
    language: HWND,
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
        let window = CreateWindowExW(0, class.lpszClassName, tw!("Ajustes de Rastro", "Rastro settings"), style, 0, 0, 100, 100, owner, null_mut(), instance, null());
        if window.is_null() {
            return;
        }
        let installed = install::is_installed_copy();
        let store = install::is_store_copy();
        let button = |text: &str, style: i32, id: usize, on: bool| {
            let style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | style as u32 | if on { 0 } else { WS_DISABLED };
            CreateWindowExW(0, w!("BUTTON"), wide(text).as_ptr(), style, 0, 0, 0, 0, window, id as HMENU, instance, null())
        };
        let options = install::options();
        let mut checks = [null_mut(); 11];
        for (i, (choice, text, _)) in CHOICES.into_iter().enumerate() {
            let (on, usable) = match choice {
                Choice::Resume => (resumes(), true),
                Choice::Thumbs => (thumbs(), true),
                Choice::Resident => (resident() && (installed || store), installed || store),
                Choice::Panel => (panel(), true),
                Choice::AutoPanel => (auto_panel(), true),
                Choice::FastCopy => (fast_copy(), true),
                Choice::Verify => (verify(), fast_copy()),
                Choice::Folders => ((installed || store) && install::opens_folders(), installed || store),
                Choice::Menu => (options.menu && (installed || store), installed || store),
                Choice::Desktop => (options.desktop && installed, installed),
                Choice::AutoCheck => (auto_check() && installed, installed),
            };
            checks[i] = button(text.get(), BS_AUTOCHECKBOX, FIRST + i, usable);
            SendMessageW(checks[i], BM_SETCHECK, on as usize, 0);
        }
        // El rótulo lo dibuja la ventana.
        let list = WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | (CBS_DROPDOWNLIST | CBS_HASSTRINGS) as u32;
        let language = CreateWindowExW(0, w!("COMBOBOX"), tw!("Idioma", "Language"), list, 0, 0, 0, 0, window, LANGUAGE as HMENU, instance, null());
        let languages = lang::available();
        for name in [t!("Automático (Windows)", "Automatic (Windows)")].into_iter().chain(languages.iter().map(|l| l.1)) {
            SendMessageW(language, CB_ADDSTRING, 0, wide(name).as_ptr() as LPARAM);
        }
        SendMessageW(language, CB_SETCURSEL, lang::chosen_at(), 0);
        // El orden de tabulación sigue al de la pantalla: va detrás de la ventana preparada.
        SetWindowPos(language, checks[2], 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        let dpi = GetDpiForWindow(owner);
        let settings = Rc::new(Settings {
            window,
            checks,
            language,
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
        settings.say(if installed { text } else { t!("Instale Rastro para activar las actualizaciones", "Install Rastro to enable updates") }, action);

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
        let name = if action == Action::Update { tw!("Actualizar ahora", "Update now") } else { tw!("Buscar actualizaciones", "Check for updates") };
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
            style::dress(self.language, theme.dark, (w!("DarkMode_CFD"), w!("CFD")));
            // La lista desplegada es una ventana aparte, con su propia barra.
            let mut parts = COMBOBOXINFO { cbSize: size_of::<COMBOBOXINFO>() as u32, ..zeroed() };
            if GetComboBoxInfo(self.language, &mut parts) != 0 {
                style::dress(parts.hwndList, theme.dark, (w!("DarkMode_Explorer"), w!("Explorer")));
            }
            RedrawWindow(self.window, null(), null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN);
        }
    }

    unsafe fn scale(&self) {
        unsafe {
            let font = |size, faces: &[&str]| style::font(self.window, self.px(size), faces);
            let old = self.fonts.replace(Fonts {
                icon: font(15, &["Segoe Fluent Icons", "Segoe MDL2 Assets"]),
                title: font(15, &["Segoe UI Semibold"]),
                text: font(13, &["Segoe UI Variable Text", "Segoe UI"]),
                glyph: font(11, &["Segoe Fluent Icons", "Segoe MDL2 Assets"]),
            });
            old.free();
            let place = |control, x, y, w, h| {
                SetWindowPos(control, null_mut(), self.px(x), self.px(y), self.px(w), self.px(h), SWP_NOZORDER | SWP_NOACTIVATE);
            };
            for (check, (_, _, top)) in self.checks.iter().zip(CHOICES) {
                place(*check, MARGIN - 4, top, WIDTH - MARGIN * 2 + 8, 28);
            }
            SendMessageW(self.language, WM_SETFONT, self.fonts.get().text as WPARAM, 0);
            // El alto es el de la lista desplegada.
            place(self.language, MARGIN + 100, LANGUAGE_TOP, 220, 200);
            place(self.button, WIDTH - MARGIN - BUTTON_WIDTH, FOOT + 20, BUTTON_WIDTH, 32);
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
            Choice::Resident => keep("Resident").inspect(|_| {
                let _ = install::set_autostart(on);
                if on {
                    standby::prepare();
                } else {
                    standby::dismiss();
                }
            }),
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
            self.say(t!("No se pudo guardar el cambio", "Couldn't save the change"), self.action.get());
        }
    }

    /// El idioma recién elegido en la lista.
    fn choose_language(&self) {
        let at = unsafe { SendMessageW(self.language, CB_GETCURSEL, 0, 0) };
        if at >= 0 && lang::choose_at(at as usize).is_err() {
            unsafe { SendMessageW(self.language, CB_SETCURSEL, lang::chosen_at(), 0) };
            self.say(t!("No se pudo guardar el cambio", "Couldn't save the change"), self.action.get());
        }
    }

    unsafe fn paint(&self) {
        unsafe {
            let mut paint: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(self.window, &mut paint);
            let (t, fonts) = (self.theme.get(), self.fonts.get());
            let mut all: RECT = zeroed();
            GetClientRect(self.window, &mut all);
            fill(dc, &all, t.content);
            let foot = self.px(FOOT);
            fill(dc, &RECT { top: foot, ..all }, t.bar);
            fill(dc, &RECT { top: foot, bottom: foot + 1, ..all }, t.line);
            let line = |y: i32, right: i32| RECT { left: self.px(MARGIN), top: self.px(y), right: self.px(WIDTH - right), bottom: self.px(y + 22) };
            for (title, icon, top) in TITLES {
                let row = line(top, MARGIN);
                if top != TITLES[0].2 {
                    let y = self.px(top - 8);
                    fill(dc, &RECT { top: y, bottom: y + 1, ..row }, t.line);
                }
                draw(dc, fonts.icon, t.accent, icon, RECT { right: row.left + self.px(16), ..row }, DT_CENTER);
                draw(dc, fonts.title, t.text, &title, RECT { left: row.left + self.px(26), ..row }, DT_END_ELLIPSIS);
            }
            let label = RECT { top: self.px(LANGUAGE_TOP), bottom: self.px(LANGUAGE_TOP + 28), ..line(0, MARGIN) };
            draw(dc, fonts.text, t.text, t!("Idioma", "Language"), label, DT_END_ELLIPSIS);
            let hint = RECT { left: self.px(MARGIN + 332), ..label };
            draw(dc, fonts.text, t.quiet, t!("Al reiniciar Rastro", "After restarting"), hint, DT_END_ELLIPSIS);
            let beside = MARGIN + BUTTON_WIDTH + 12;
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
        let text = window::text_in(button);
        if button == self.button {
            fill(dc, &area, t.bar);
            let back = if is(CDIS_SELECTED) { t.pressed } else if is(CDIS_HOT) { t.hot } else { t.field };
            round(dc, &area, self.px(4), back, if focus { t.text } else { t.line });
            return draw(dc, fonts.text, color, &text, area, DT_CENTER);
        }
        fill(dc, &area, t.content);
        if focus || (is(CDIS_HOT) && !is(CDIS_DISABLED)) {
            let background = if is(CDIS_HOT) { t.row_hot } else { t.content };
            round(dc, &area, self.px(4), background, if focus { t.text } else { background });
        }
        let on = unsafe { SendMessageW(button, BM_GETCHECK, 0, 0) } == BST_CHECKED as isize;
        let (side, left) = (self.px(16), area.left + self.px(4));
        let top = (area.top + area.bottom - side) / 2;
        let square = RECT { left, top, right: left + side, bottom: top + side };
        let (back, border) = match (on, is(CDIS_HOT)) {
            _ if is(CDIS_DISABLED) => (t.content, t.disabled),
            (true, false) => (t.accent, t.accent),
            (true, true) => (t.accent_hot, t.accent_hot),
            (false, true) => (t.hot, t.quiet),
            (false, false) => (t.field, t.quiet),
        };
        round(dc, &square, self.px(3), back, border);
        if on {
            draw(dc, fonts.glyph, if is(CDIS_DISABLED) { t.disabled } else { t.on_accent }, "\u{E73E}", square, DT_CENTER);
        }
        draw(dc, fonts.text, color, &text, RECT { left: square.right + self.px(10), ..area }, DT_END_ELLIPSIS);
    }
}

impl Fonts {
    unsafe fn free(self) {
        for font in [self.title, self.text, self.glyph, self.icon] {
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
                LANGUAGE => {
                    if (wparam >> 16) as u32 == CBN_SELCHANGE {
                        settings.choose_language();
                    }
                }
                ACTION => window::update_now(settings.action.get() == Action::Update),
                id if (FIRST..FIRST + CHOICES.len()).contains(&id) => settings.choose(id - FIRST),
                _ => {}
            },
            WM_NOTIFY if (*(lparam as *const NMHDR)).code == NM_CUSTOMDRAW => {
                settings.paint_button(&*(lparam as *const NMCUSTOMDRAW));
                return CDRF_SKIPDEFAULT as LRESULT;
            }
            // La lista desplegada, con los colores del tema.
            WM_CTLCOLORLISTBOX => {
                let (t, dc) = (settings.theme.get(), wparam as HDC);
                SetTextColor(dc, t.text);
                SetBkColor(dc, t.field);
                SetDCBrushColor(dc, t.field);
                return GetStockObject(DC_BRUSH) as LRESULT;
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
