//! La ventana de la app y la franja que se ve mientras mide. Todo se dibuja aquí, con GDI+ para las curvas y GDI para el texto.

use std::{
    cell::RefCell,
    mem::{size_of, zeroed},
    ptr::{null, null_mut},
};

use crate::wide;
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::DwmSetWindowAttribute, Gdi::*, GdiPlus::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    w,
};

const BACK: u32 = 0x12161C;
const CARD: u32 = 0x1C222B;
const TRACK: u32 = 0x2A323E;
const LINE: u32 = 0x39434F;
const WHITE: u32 = 0xF3F6FA;
const MUTED: u32 = 0x9BA8B9;
const BLUE: u32 = 0x1A7CFF;
const SKY: u32 = 0x45C4FF;
const DEEP: u32 = 0x3563A8;
const GREY: u32 = 0x748092;

const WIDTH: f32 = 1040.0;
const HEIGHT: f32 = 780.0;
const STRIP: f32 = 78.0;

/// Una medida ya hecha: qué, con quién, cuánto y cuánto se aparta una vuelta típica.
#[derive(Clone)]
pub struct Row {
    pub group: String,
    pub name: String,
    pub ms: f32,
    pub spread: u32,
}

impl Row {
    pub fn read(line: &str) -> Option<Row> {
        let mut parts = line.strip_prefix("= ")?.split('|');
        let (group, name) = (parts.next()?.to_owned(), parts.next()?.to_owned());
        Some(Row { group, name, ms: parts.next()?.parse().ok()?, spread: parts.next()?.parse().ok()? })
    }

    pub fn told(&self) -> String {
        format!("{} · {}: {} (±{} %)", self.group, self.name, time(self.ms), self.spread)
    }
}

/// `4.972 ms`, con el punto de los miles.
fn time(ms: f32) -> String {
    let n = ms.round() as u32;
    if n < 1000 { format!("{n} ms") } else { format!("{}.{:03} ms", n / 1000, n % 1000) }
}

pub enum View {
    /// Qué se va a medir, si hay medidas de otra vez y, si no son las publicadas, con qué programas.
    Home { parts: [bool; 2], last: bool, apps: Option<String> },
    Prepare { title: &'static str, under: &'static str, step: String, done: f32 },
    /// `note`: cómo fue la subida. `upload`: se pueden subir a la web.
    Results { rows: Vec<Row>, note: Option<String>, upload: bool },
    Problem(String),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Action {
    Start,
    Toggle(usize),
    Last,
    Upload,
    Cancel,
    Back,
    Folder,
    Close,
}

struct State {
    view: View,
    /// Lo que se puede pulsar, donde se dibujó la última vez.
    hits: Vec<([f32; 4], Action)>,
    hover: Option<Action>,
    clicked: Option<Action>,
    step: String,
    done: f32,
    left: String,
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State { view: View::Problem(String::new()), hits: Vec::new(), hover: None, clicked: None, step: String::new(), done: 0.0, left: String::new() }) };
}

struct Canvas {
    dc: HDC,
    pen: *mut GpGraphics,
    scale: f32,
}

impl Canvas {
    fn round(&self, [x, y, w, h]: [f32; 4], radius: f32, from: u32, to: u32) {
        if w <= 0.0 {
            return;
        }
        let s = self.scale;
        let (x, y, w, h) = (x * s, y * s, w * s, h * s);
        let d = (radius * 2.0 * s).min(w).min(h);
        unsafe {
            let (mut path, mut brush) = (null_mut(), null_mut());
            GdipCreatePath(FillModeAlternate, &mut path);
            for (left, top, angle) in [(x, y, 180.0), (x + w - d, y, 270.0), (x + w - d, y + h - d, 0.0), (x, y + h - d, 90.0)] {
                GdipAddPathArc(path, left, top, d, d, angle, 90.0);
            }
            GdipClosePathFigure(path);
            let (start, end) = (Point { X: x as i32 - 1, Y: 0 }, Point { X: (x + w) as i32 + 1, Y: 0 });
            GdipCreateLineBrushI(&start, &end, 0xFF00_0000 | from, 0xFF00_0000 | to, WrapModeTileFlipXY, &mut brush);
            GdipFillPath(self.pen, brush.cast(), path);
            GdipDeleteBrush(brush.cast());
            GdipDeletePath(path);
        }
    }

    fn text(&self, [x, y, w, h]: [f32; 4], text: &str, size: f32, bold: bool, colour: u32, how: DRAW_TEXT_FORMAT) {
        // Windows lee el texto aunque se le diga que no tiene letras.
        if text.is_empty() {
            return;
        }
        let s = self.scale;
        let mut area = RECT { left: (x * s) as i32, top: (y * s) as i32, right: ((x + w) * s) as i32, bottom: ((y + h) * s) as i32 };
        let words: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let weight = if bold { FW_SEMIBOLD } else { FW_NORMAL } as i32;
            let font = CreateFontW(-(size * s) as i32, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET as u32, 0, 0, CLEARTYPE_QUALITY as u32, 0, w!("Segoe UI Variable Display"));
            let old = SelectObject(self.dc, font);
            SetBkMode(self.dc, TRANSPARENT as i32);
            // Windows guarda los colores al revés.
            SetTextColor(self.dc, colour.swap_bytes() >> 8);
            DrawTextW(self.dc, words.as_ptr(), words.len() as i32, &mut area, how | DT_NOPREFIX);
            SelectObject(self.dc, old);
            DeleteObject(font);
        }
    }

    fn line(&self, area: [f32; 4], text: &str, size: f32, bold: bool, colour: u32) {
        self.text(area, text, size, bold, colour, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
    }

    fn right(&self, area: [f32; 4], text: &str, size: f32, bold: bool, colour: u32) {
        self.text(area, text, size, bold, colour, DT_SINGLELINE | DT_VCENTER | DT_RIGHT);
    }

    fn bar(&self, [x, y, w, h]: [f32; 4], share: f32, from: u32, to: u32) {
        self.round([x, y, w, h], h / 2.0, TRACK, TRACK);
        self.round([x, y, (w * share.clamp(0.0, 1.0)).max(h), h], h / 2.0, from, to);
    }

    fn button(&self, hits: &mut Vec<([f32; 4], Action)>, hover: Option<Action>, area: [f32; 4], label: &str, action: Action, main: bool) {
        let over = hover == Some(action);
        let (from, to) = match (main, over) {
            (true, false) => (BLUE, 0x2B93FF),
            (true, true) => (0x3A8FFF, 0x55A9FF),
            (false, false) => (TRACK, TRACK),
            (false, true) => (LINE, LINE),
        };
        self.round(area, 12.0, from, to);
        self.text(area, label, 16.0, true, WHITE, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
        hits.push((area, action));
    }
}

fn colours(name: &str, newest: bool) -> (u32, u32) {
    if name.contains("Windows") {
        (GREY, GREY)
    } else if name.contains("preparada") {
        (SKY, 0x8CE0FF)
    } else if newest {
        (BLUE, 0x4AA3FF)
    } else {
        (DEEP, DEEP)
    }
}

fn header(c: &Canvas, title: &str, under: &str) {
    c.round([48.0, 44.0, 8.0, 46.0], 4.0, BLUE, SKY);
    c.line([72.0, 34.0, 900.0, 40.0], title, 30.0, true, WHITE);
    c.line([72.0, 72.0, 900.0, 26.0], under, 15.5, false, MUTED);
}

fn results(c: &Canvas, rows: &[Row]) {
    let mut groups: Vec<&str> = Vec::new();
    for row in rows {
        if !groups.contains(&row.group.as_str()) {
            groups.push(&row.group);
        }
    }
    let wide = (WIDTH - 96.0 - 20.0) / 2.0;
    for (i, group) in groups.iter().enumerate() {
        let mine: Vec<&Row> = rows.iter().filter(|r| r.group == *group).collect();
        let (x, y) = (48.0 + (i % 2) as f32 * (wide + 20.0), 116.0 + (i / 2) as f32 * 192.0);
        c.round([x, y, wide, 180.0], 16.0, CARD, CARD);
        c.line([x + 20.0, y + 10.0, wide - 190.0, 28.0], group, 16.0, true, WHITE);
        let windows = mine.iter().find(|r| r.name.contains("Windows"));
        // La primera de Rastro sin ventana preparada es la nueva: es la que se compara.
        let newest = mine.iter().find(|r| !r.name.contains("Windows") && !r.name.contains("preparada"));
        if let (Some(theirs), Some(ours)) = (windows, newest) {
            let times = theirs.ms / ours.ms.max(0.1);
            let (text, colour) = match times {
                0.95..1.05 => ("Igual que Windows".to_owned(), MUTED),
                1.0.. => (format!("{times:.1}× más rápido"), SKY),
                _ => (format!("{:.1}× más lento", 1.0 / times), 0xFFB454),
            };
            c.right([x + wide - 200.0, y + 10.0, 180.0, 28.0], &text.replace('.', ","), 14.5, true, colour);
        }
        let most = mine.iter().map(|r| r.ms).fold(1.0, f32::max);
        // La más rápida, arriba.
        let mut sorted = mine.clone();
        sorted.sort_by(|a, b| a.ms.total_cmp(&b.ms));
        let step = 136.0 / mine.len().max(3) as f32;
        for (n, row) in sorted.iter().enumerate() {
            let y = y + 40.0 + n as f32 * step;
            let (from, to) = colours(&row.name, newest.is_some_and(|r| r.name == row.name));
            c.line([x + 20.0, y, wide - 190.0, 20.0], &row.name, 13.0, false, WHITE);
            c.right([x + wide - 190.0, y, 118.0, 20.0], &time(row.ms), 13.5, true, WHITE);
            c.right([x + wide - 72.0, y, 52.0, 20.0], &format!("±{} %", row.spread), 12.0, false, MUTED);
            c.bar([x + 20.0, y + 21.0, wide - 40.0, 7.0], row.ms / most, from, to);
        }
    }
}

fn draw(c: &Canvas, state: &mut State) {
    let hits = &mut state.hits;
    let hover = state.hover;
    hits.clear();
    let foot = HEIGHT - 72.0;
    match &state.view {
        View::Home { parts, last, apps } => {
            header(c, "Rastro Bench", apps.as_deref().unwrap_or("Las dos últimas versiones publicadas, frente a Windows"));
            let cards = [("Abrir ventanas", "Tres carpetas, seis veces cada una, con la ventana preparada y sin ella.", "Unos 5 minutos"), ("Copiar y extraer", "1.000 archivos pequeños, uno grande y un ZIP. La primera vez compila las dos versiones.", "Unos 5 minutos, más preparar")];
            let wide = (WIDTH - 96.0 - 20.0) / 2.0;
            for (i, (title, about, takes)) in cards.iter().enumerate() {
                let area = [48.0 + i as f32 * (wide + 20.0), 136.0, wide, 190.0];
                let off = i == 1 && apps.is_some();
                if parts[i] {
                    c.round([area[0] - 2.0, area[1] - 2.0, area[2] + 4.0, area[3] + 4.0], 18.0, BLUE, SKY);
                }
                let fill = if hover == Some(Action::Toggle(i)) { 0x232B36 } else { CARD };
                c.round(area, 16.0, fill, fill);
                let [x, y, w, _] = area;
                let (from, to) = if parts[i] { (BLUE, SKY) } else { (TRACK, TRACK) };
                c.round([x + w - 48.0, y + 22.0, 26.0, 26.0], 8.0, from, to);
                if parts[i] {
                    c.text([x + w - 48.0, y + 21.0, 26.0, 26.0], "✓", 16.0, true, WHITE, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                }
                c.line([x + 24.0, y + 18.0, w - 90.0, 34.0], title, 21.0, true, if off { GREY } else { WHITE });
                c.text([x + 24.0, y + 64.0, w - 48.0, 60.0], if off { "Solo con versiones publicadas." } else { about }, 15.0, false, MUTED, DT_WORDBREAK);
                c.line([x + 24.0, y + 142.0, w - 48.0, 24.0], takes, 14.0, true, if off { GREY } else { SKY });
                if !off {
                    hits.push((area, Action::Toggle(i)));
                }
            }
            c.round([48.0, 356.0, WIDTH - 96.0, 236.0], 16.0, CARD, CARD);
            c.line([72.0, 374.0, 800.0, 30.0], "Qué va a pasar", 18.0, true, WHITE);
            let steps = [("1", "Prepara las versiones. Mientras tanto puedes seguir usando el PC."), ("2", "Bloquea el teclado y el ratón, y verás ventanas abrirse y cerrarse. Arriba, una barra dice cuánto falta."), ("3", "Suelta el PC y te enseña los tiempos.")];
            for (i, (n, what)) in steps.iter().enumerate() {
                let y = 416.0 + i as f32 * 40.0;
                c.round([72.0, y + 2.0, 26.0, 26.0], 13.0, TRACK, TRACK);
                c.text([72.0, y + 2.0, 26.0, 26.0], n, 14.0, true, SKY, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                c.line([112.0, y, 850.0, 30.0], what, 15.0, false, WHITE);
            }
            c.line([72.0, 546.0, 880.0, 28.0], "Guarda lo que tengas abierto. Para soltarlo antes, mantén Esc dos segundos.", 14.5, false, MUTED);
            if parts.contains(&true) {
                c.button(hits, hover, [WIDTH - 48.0 - 200.0, foot, 200.0, 48.0], "Empezar", Action::Start, true);
            }
            if *last {
                c.button(hits, hover, [48.0, foot, 230.0, 48.0], "Ver la última medición", Action::Last, false);
            }
        }
        View::Prepare { title, under, step, done } => {
            header(c, title, under);
            c.text([48.0, 230.0, WIDTH - 96.0, 130.0], &format!("{:.0} %", done * 100.0), 96.0, true, WHITE, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
            c.bar([170.0, 390.0, WIDTH - 340.0, 16.0], *done, BLUE, SKY);
            c.text([100.0, 424.0, WIDTH - 200.0, 30.0], step, 17.0, false, MUTED, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_END_ELLIPSIS);
            c.button(hits, hover, [WIDTH / 2.0 - 90.0, 500.0, 180.0, 46.0], "Cancelar", Action::Cancel, false);
        }
        View::Results { rows, note, upload } => {
            header(c, "Listo", note.as_deref().unwrap_or("Cuánto tardó cada cosa: menos es mejor. ± es lo que se aparta una vuelta típica"));
            results(c, rows);
            c.button(hits, hover, [48.0, foot, 200.0, 48.0], "Medir otra vez", Action::Back, false);
            c.button(hits, hover, [264.0, foot, 220.0, 48.0], "Abrir las medidas", Action::Folder, false);
            c.button(hits, hover, [WIDTH - 48.0 - 160.0, foot, 160.0, 48.0], "Cerrar", Action::Close, !upload);
            if *upload {
                c.button(hits, hover, [WIDTH - 48.0 - 376.0, foot, 200.0, 48.0], "Subir a la web", Action::Upload, true);
            }
        }
        View::Problem(why) => {
            header(c, "No se midió todo", "El teclado y el ratón ya están libres");
            c.round([48.0, 136.0, WIDTH - 96.0, 380.0], 16.0, CARD, CARD);
            c.text([76.0, 160.0, WIDTH - 152.0, 336.0], why, 16.0, false, WHITE, DT_WORDBREAK);
            c.button(hits, hover, [48.0, foot, 160.0, 48.0], "Volver", Action::Back, true);
            c.button(hits, hover, [224.0, foot, 160.0, 48.0], "Cerrar", Action::Close, false);
        }
    }
}

fn draw_strip(c: &Canvas, state: &State, wide: f32) {
    c.line([24.0, 8.0, wide * 0.6, 30.0], "Midiendo · no toques el PC", 18.0, true, WHITE);
    c.line([24.0, 36.0, wide * 0.6, 24.0], &state.step, 14.5, false, MUTED);
    c.right([wide - 144.0, 6.0, 120.0, 52.0], &format!("{:.0} %", state.done * 100.0), 34.0, true, WHITE);
    c.right([wide - 540.0, 8.0, 380.0, 30.0], &state.left, 15.0, true, SKY);
    c.right([wide - 540.0, 36.0, 380.0, 24.0], "Mantén Esc 2 segundos para cancelar", 13.5, false, MUTED);
    c.round([0.0, STRIP - 10.0, wide, 10.0], 0.5, TRACK, TRACK);
    c.round([0.0, STRIP - 10.0, wide * state.done.clamp(0.0, 1.0), 10.0], 0.5, BLUE, SKY);
}

/// Cuántos píxeles son una unidad del dibujo. En una pantalla baja, menos: entra siempre entera.
fn scale(window: HWND, strip: bool) -> f32 {
    let dpi = unsafe { GetDpiForWindow(window) }.max(96) as f32 / 96.0;
    if strip { dpi } else { dpi.min(unsafe { GetSystemMetrics(SM_CYSCREEN) } as f32 / (HEIGHT + 100.0)) }
}

fn point(window: HWND, lparam: LPARAM) -> [f32; 2] {
    let s = scale(window, false);
    [(lparam as i16) as f32 / s, ((lparam >> 16) as i16) as f32 / s]
}

fn hit(at: [f32; 2]) -> Option<Action> {
    STATE.with_borrow(|s| s.hits.iter().find(|([x, y, w, h], _)| (*x..x + w).contains(&at[0]) && (*y..y + h).contains(&at[1])).map(|h| h.1))
}

fn paint(window: HWND, strip: bool) {
    unsafe {
        let mut info: PAINTSTRUCT = zeroed();
        let screen = BeginPaint(window, &mut info);
        let mut area: RECT = zeroed();
        GetClientRect(window, &mut area);
        let dc = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, area.right, area.bottom);
        let old = SelectObject(dc, bitmap);
        let brush = CreateSolidBrush(BACK.swap_bytes() >> 8);
        FillRect(dc, &area, brush);
        DeleteObject(brush);
        let mut pen = null_mut();
        GdipCreateFromHDC(dc, &mut pen);
        GdipSetSmoothingMode(pen, SmoothingModeAntiAlias);
        let canvas = Canvas { dc, pen, scale: scale(window, strip) };
        STATE.with_borrow_mut(|state| if strip { draw_strip(&canvas, state, area.right as f32 / canvas.scale) } else { draw(&canvas, state) });
        GdipDeleteGraphics(pen);
        BitBlt(screen, 0, 0, area.right, area.bottom, dc, 0, 0, SRCCOPY);
        SelectObject(dc, old);
        DeleteObject(bitmap);
        DeleteDC(dc);
        EndPaint(window, &info);
    }
}

unsafe extern "system" fn strip_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        WM_PAINT => paint(window, true),
        WM_ERASEBKGND => return 1,
        // Solo la quita quien la puso.
        WM_CLOSE => {}
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    0
}

unsafe extern "system" fn main_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let click = |action: Option<Action>| {
        if action.is_some() {
            STATE.with_borrow_mut(|s| s.clicked = action);
        }
    };
    match message {
        WM_PAINT => paint(window, false),
        WM_ERASEBKGND => return 1,
        WM_MOUSEMOVE => {
            let over = hit(point(window, lparam));
            if STATE.with_borrow_mut(|s| std::mem::replace(&mut s.hover, over)) != over {
                unsafe { InvalidateRect(window, null(), 0) };
            }
        }
        WM_LBUTTONUP => click(hit(point(window, lparam))),
        WM_KEYDOWN => {
            // Entrar pulsa el botón principal y Esc sale: lo mismo que con el ratón.
            let first = |wanted: &[Action]| STATE.with_borrow(|s| wanted.iter().copied().find(|a| s.hits.iter().any(|h| h.1 == *a)));
            click(match wparam as u16 {
                VK_RETURN => first(&[Action::Start, Action::Back]),
                VK_ESCAPE => first(&[Action::Cancel, Action::Close]).or(Some(Action::Close)),
                _ => None,
            });
        }
        WM_SETCURSOR if (lparam & 0xFFFF) as u32 == HTCLIENT => unsafe {
            let hand = STATE.with_borrow(|s| s.hover.is_some());
            SetCursor(LoadCursorW(null_mut(), if hand { IDC_HAND } else { IDC_ARROW }));
            return 1;
        },
        WM_CLOSE => click(Some(Action::Close)),
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    0
}

/// Con las medidas de la pantalla en píxeles de verdad.
pub fn aware() {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

pub fn start() {
    aware();
    unsafe {
        let mut token = 0;
        GdiplusStartup(&mut token, &GdiplusStartupInput { GdiplusVersion: 1, ..zeroed() }, null_mut());
        let instance = GetModuleHandleW(null());
        let icon = wide(&crate::root().join("assets/rastro.ico").to_string_lossy());
        let icon = LoadImageW(null_mut(), icon.as_ptr(), IMAGE_ICON, 0, 0, LR_LOADFROMFILE | LR_DEFAULTSIZE) as HICON;
        let classes: [(_, WNDPROC); 3] = [(w!("RastroBench"), Some(main_proc)), (w!("RastroBenchFranja"), Some(strip_proc)), (w!("RastroBenchFondo"), Some(curtain_proc))];
        for (name, code) in classes {
            RegisterClassW(&WNDCLASSW { lpfnWndProc: code, hInstance: instance, hIcon: icon, hbrBackground: CreateSolidBrush(BACK.swap_bytes() >> 8), lpszClassName: name, ..zeroed() });
        }
    }
}

unsafe extern "system" fn curtain_proc(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == WM_CLOSE { 0 } else { unsafe { DefWindowProcW(window, message, wparam, lparam) } }
}

/// La franja de arriba y el fondo liso, sin enseñar.
pub fn covers() -> [HWND; 2] {
    unsafe {
        let instance = GetModuleHandleW(null());
        let (wide, tall) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let strip = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("RastroBenchFranja"), null(), WS_POPUP, 0, 0, wide, 0, null_mut(), null_mut(), instance, null());
        SetWindowPos(strip, HWND_TOPMOST, 0, 0, wide, (STRIP * scale(strip, true)) as i32, SWP_NOACTIVATE);
        [strip, CreateWindowExW(WS_EX_TOOLWINDOW, w!("RastroBenchFondo"), null(), WS_POPUP, 0, 0, wide, tall, null_mut(), null_mut(), instance, null())]
    }
}

/// Lo que dice la franja.
pub fn progress(strip: HWND, step: Option<&str>, done: f32, left: String) {
    STATE.with_borrow_mut(|s| {
        if let Some(step) = step {
            s.step = step.to_owned();
        }
        (s.done, s.left) = (done, left);
    });
    unsafe {
        InvalidateRect(strip, null(), 0);
        UpdateWindow(strip);
    }
}

pub struct Window(HWND);

impl Window {
    pub fn new() -> Window {
        unsafe {
            let instance = GetModuleHandleW(null());
            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
            let window = CreateWindowExW(0, w!("RastroBench"), w!("Rastro Bench"), style, 0, 0, 10, 10, null_mut(), null_mut(), instance, null());
            let (dark, s) = (1i32, scale(window, false));
            // DWMWA_USE_IMMERSIVE_DARK_MODE
            DwmSetWindowAttribute(window, 20, (&raw const dark).cast(), size_of::<i32>() as u32);
            let mut area = RECT { left: 0, top: 0, right: (WIDTH * s) as i32, bottom: (HEIGHT * s) as i32 };
            AdjustWindowRectExForDpi(&mut area, style, 0, 0, GetDpiForWindow(window));
            let (wide, tall) = (area.right - area.left, area.bottom - area.top);
            let (x, y) = ((GetSystemMetrics(SM_CXSCREEN) - wide) / 2, ((GetSystemMetrics(SM_CYSCREEN) - tall) / 2 - 16).max(0));
            SetWindowPos(window, null_mut(), x, y, wide, tall, SWP_NOZORDER | SWP_NOACTIVATE);
            Window(window)
        }
    }

    pub fn show(&self, view: View) {
        STATE.with_borrow_mut(|s| (s.view, s.hover, s.clicked) = (view, None, None));
        unsafe {
            if IsWindowVisible(self.0) == 0 {
                ShowWindow(self.0, SW_SHOWNORMAL);
                SetForegroundWindow(self.0);
            }
            InvalidateRect(self.0, null(), 0);
            UpdateWindow(self.0);
        }
    }

    pub fn hide(&self) {
        unsafe { ShowWindow(self.0, SW_HIDE) };
    }

    /// Avance de la preparación, sin tocar lo demás.
    pub fn prepare(&self, step: Option<&str>, share: f32) {
        STATE.with_borrow_mut(|s| {
            if let View::Prepare { step: old, done, .. } = &mut s.view {
                if let Some(step) = step {
                    *old = step.to_owned();
                }
                *done = share;
            }
        });
        unsafe { InvalidateRect(self.0, null(), 0) };
    }

    /// Lo que se ha pulsado desde la última vez.
    pub fn clicked(&self) -> Option<Action> {
        STATE.with_borrow_mut(|s| s.clicked.take())
    }

    /// Espera a que se pulse algo.
    pub fn next(&self) -> Action {
        loop {
            if let Some(action) = self.clicked() {
                return action;
            }
            unsafe {
                let mut message: MSG = zeroed();
                if GetMessageW(&mut message, null_mut(), 0, 0) <= 0 {
                    return Action::Close;
                }
                DispatchMessageW(&message);
            }
        }
    }
}
