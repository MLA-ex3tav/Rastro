//! Vista previa: fotos, texto y los visores instalados en Windows (PDF, Office...).
//!
//! Vive en su propio hilo con su propia ventana: un visor lento o colgado no para el explorador.

use std::{
    cell::{Cell, OnceCell, RefCell},
    fs::File,
    io::Read,
    os::windows::fs::MetadataExt,
    ptr::{null, null_mut},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    thread,
    time::Duration,
};

use windows::{
    Win32::{
        Foundation::{COLORREF, HWND as Window, RECT as Area},
        System::Com::{CLSCTX_LOCAL_SERVER, CLSIDFromString, CoCreateInstance},
        UI::Shell::{
            ASSOCF_INIT_DEFAULTTOSTAR, ASSOCSTR_SHELLEXTENSION, AssocQueryStringW, IInitializeWithItem, IPreviewHandler, IPreviewHandlerVisuals, IShellItem,
            PropertiesSystem::{IInitializeWithFile, IInitializeWithStream},
            SHCreateItemFromParsingName, SHCreateMemStream,
        },
    },
    core::{GUID, HSTRING, Interface, PWSTR, w as text},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Controls::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    w,
};

use crate::{
    folder::{Row, wide},
    picture::{self, Picture},
    shell,
    style::{self, Bitmap, Theme, draw, fill},
};

/// Aviso a la ventana principal: 0 cerrar la vista grande, 1 cambiar entre panel y vista grande.
pub const WM_VIEW: u32 = WM_APP + 3;
const WM_COMMANDS: u32 = WM_APP;
const LIMIT: u32 = 4096;
const TEXT_LIMIT: usize = 256 * 1024;
const HANDLER_LIMIT: u64 = 100 * 1024 * 1024;

enum Command {
    Show(Box<Row>),
    Clear(&'static str),
    Look(Theme, u32),
    Loaded(u64, Loaded),
}

enum Content {
    Empty,
    Photo(Bitmap),
    /// Icono o miniatura con una explicación debajo.
    Badge(Option<Bitmap>, String),
    Text,
    Handler(IPreviewHandler),
}

struct Loaded {
    info: String,
    found: Found,
}

enum Found {
    Photo(Picture),
    Badge(Option<Picture>, String),
    Text(String),
    Handler(GUID, Vec<u8>),
}

/// Lo que ve la ventana principal.
pub struct Preview {
    pub window: HWND,
    send: Sender<Command>,
    /// Un visor tiene abierto el archivo: hay que soltarlo antes de borrarlo o moverlo.
    pub holds: Arc<AtomicBool>,
}

impl Preview {
    pub fn new(parent: HWND, theme: Theme, dpi: u32) -> Preview {
        let (send, commands) = channel();
        let (ready, window) = channel();
        let holds = Arc::new(AtomicBool::new(false));
        let (parent, again, held) = (parent as isize, send.clone(), holds.clone());
        thread::spawn(move || run(parent, theme, dpi, again, commands, held, ready));
        // Crear una ventana hija avisa a la madre: hay que atenderla mientras se espera.
        let window = loop {
            match window.recv_timeout(Duration::from_millis(1)) {
                Ok(window) => break window,
                Err(RecvTimeoutError::Disconnected) => break 0,
                Err(RecvTimeoutError::Timeout) => unsafe {
                    let mut message: MSG = std::mem::zeroed();
                    PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE);
                },
            }
        };
        Preview { window: window as HWND, send, holds }
    }

    fn tell(&self, command: Command) {
        if self.send.send(command).is_ok() {
            unsafe { PostMessageW(self.window, WM_COMMANDS, 0, 0) };
        }
    }

    pub fn show(&self, row: Row) {
        self.tell(Command::Show(Box::new(row)));
    }

    pub fn clear(&self, note: &'static str) {
        self.tell(Command::Clear(note));
    }

    pub fn look(&self, theme: Theme, dpi: u32) {
        self.tell(Command::Look(theme, dpi));
    }
}

struct View {
    window: HWND,
    parent: HWND,
    text: HWND,
    host: HWND,
    commands: Receiver<Command>,
    loader: Sender<(u64, Row, u32)>,
    holds: Arc<AtomicBool>,
    content: RefCell<Content>,
    name: RefCell<String>,
    path: RefCell<String>,
    info: RefCell<String>,
    turn: Cell<u64>,
    /// Zoom sobre el tamaño ajustado y desplazamiento desde el centro.
    zoom: Cell<f64>,
    shift: Cell<(f64, f64)>,
    grab: Cell<Option<(i32, i32)>>,
    theme: Cell<Theme>,
    dpi: Cell<u32>,
    font: Cell<HFONT>,
    fixed: Cell<HFONT>,
    brush: Cell<HBRUSH>,
}

thread_local!(static VIEW: OnceCell<&'static View> = const { OnceCell::new() });

fn run(parent: isize, theme: Theme, dpi: u32, send: Sender<Command>, commands: Receiver<Command>, holds: Arc<AtomicBool>, ready: Sender<isize>) {
    shell::start();
    unsafe {
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: w!("RastroVista"),
            ..std::mem::zeroed()
        };
        RegisterClassExW(&class);
        let child = |class, parent, style: u32| CreateWindowExW(0, class, w!(""), WS_CHILD | style, 0, 0, 0, 0, parent, null_mut(), instance, null());
        let window = child(class.lpszClassName, parent as HWND, WS_CLIPCHILDREN | WS_CLIPSIBLINGS);
        let edit = WS_VSCROLL | WS_HSCROLL | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL | ES_AUTOHSCROLL | ES_NOHIDESEL) as u32;
        let text = child(w!("EDIT"), window, edit);
        SendMessageW(text, EM_SETLIMITTEXT, 0, 0);
        let host = child(w!("STATIC"), window, WS_CLIPCHILDREN);
        let loader = loader(window as isize, send);
        let view: &'static View = Box::leak(Box::new(View {
            window,
            parent: parent as HWND,
            text,
            host,
            commands,
            loader,
            holds,
            content: RefCell::new(Content::Empty),
            name: RefCell::default(),
            path: RefCell::default(),
            info: RefCell::default(),
            turn: Cell::new(0),
            zoom: Cell::new(1.0),
            shift: Cell::default(),
            grab: Cell::default(),
            theme: Cell::new(theme),
            dpi: Cell::new(dpi),
            font: Cell::new(null_mut()),
            fixed: Cell::new(null_mut()),
            brush: Cell::new(null_mut()),
        }));
        VIEW.with(|v| v.set(view).ok().unwrap());
        view.look(theme, dpi);
        let _ = ready.send(window as isize);
        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            if message.message == WM_KEYDOWN && (message.wParam as u16 == VK_ESCAPE || message.wParam as u16 == VK_SPACE) {
                PostMessageW(view.parent, WM_VIEW, 0, 0);
                continue;
            }
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// Lee los archivos aparte. Si se pasa rápido de uno a otro, salta al último.
fn loader(window: isize, send: Sender<Command>) -> Sender<(u64, Row, u32)> {
    let (ask, jobs) = channel::<(u64, Row, u32)>();
    thread::spawn(move || {
        shell::start();
        while let Ok(job) = jobs.recv() {
            let (turn, row, back) = jobs.try_iter().last().unwrap_or(job);
            let mut loaded = load(&row);
            if let Found::Photo(p) | Found::Badge(Some(p), _) = &mut loaded.found {
                p.flatten(back);
            }
            if send.send(Command::Loaded(turn, loaded)).is_ok() {
                unsafe { PostMessageW(window as HWND, WM_COMMANDS, 0, 0) };
            }
        }
    });
    ask
}

/// Descargado de Internet: los visores de Windows no deben abrirlo sin que la persona lo decida.
fn from_internet(path: &str) -> bool {
    std::fs::read_to_string(format!("{path}:Zone.Identifier")).is_ok_and(|zone| zone.contains("ZoneId=3") || zone.contains("ZoneId=4"))
}

fn load(row: &Row) -> Loaded {
    let (path, extension) = (row.path(), row.extension());
    let kind = row.modified.map(style::date).unwrap_or_default();
    let size = row.size.map(style::short_size).unwrap_or_default();
    let mut info = [size.as_str(), kind.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("   ");
    let badge = |note: &str| Found::Badge(picture::thumbnail(&path, 256, true).ok(), note.to_owned());
    let found = (|| {
        if row.dir {
            return badge("");
        }
        let Ok(meta) = std::fs::metadata(&path) else { return badge("No se puede leer este archivo") };
        // Leerlo lo descargaría entero. 0x400000 es FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.
        if meta.file_attributes() & 0x40_0000 != 0 {
            return badge("Está solo en la nube: ábrelo para descargarlo");
        }
        if picture::is_photo(&extension)
            && let Ok(photo) = picture::photo(&path, LIMIT)
        {
            info = format!("{} × {}   {info}", photo.original.0, photo.original.1);
            return Found::Photo(photo);
        }
        if !matches!(extension.as_str(), "rtf" | "eml" | "pdf")
            && let Some(text) = read_text(&path)
        {
            return Found::Text(text);
        }
        if let Some(handler) = handler_for(&extension) {
            if from_internet(&path) {
                return badge("Viene de Internet: ábrelo si confías en quien te lo envió");
            }
            if meta.len() > HANDLER_LIMIT {
                return badge("Es demasiado grande para la vista previa");
            }
            if let Ok(bytes) = std::fs::read(&path) {
                return Found::Handler(handler, bytes);
            }
        }
        match picture::thumbnail(&path, 1024, false) {
            Ok(thumbnail) => Found::Badge(Some(thumbnail), String::new()),
            Err(_) => badge("Sin vista previa para este tipo de archivo"),
        }
    })();
    Loaded { info, found }
}

/// El principio de un archivo de texto, o `None` si es otra cosa.
fn read_text(path: &str) -> Option<String> {
    let mut bytes = Vec::new();
    File::open(path).ok()?.take(TEXT_LIMIT as u64 + 1).read_to_end(&mut bytes).ok()?;
    let cut = bytes.len() > TEXT_LIMIT;
    let mut out = as_text(&bytes, cut)?.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n");
    if cut {
        out += "\r\n\r\n[Solo se muestra el principio]";
    }
    Some(out)
}

fn as_text(bytes: &[u8], cut: bool) -> Option<String> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return Some(String::from_utf16_lossy(&rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()));
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if bytes.iter().any(|b| *b < 32 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0C | 0x1B)) {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text.to_owned()),
        // Un carácter partido por el recorte no lo convierte en otra cosa.
        Err(e) if cut && bytes.len() - e.valid_up_to() < 4 => std::str::from_utf8(&bytes[..e.valid_up_to()]).ok().map(str::to_owned),
        // Texto antiguo de Windows: casi todo son letras normales.
        Err(_) if bytes.iter().filter(|b| **b >= 128).count() * 5 < bytes.len() => Some(bytes.iter().map(|b| *b as char).collect()),
        Err(_) => None,
    }
}

fn handler_for(extension: &str) -> Option<GUID> {
    if extension.is_empty() {
        return None;
    }
    unsafe {
        let mut out = [0u16; 64];
        let mut size = 64;
        let kind = HSTRING::from(format!(".{extension}"));
        let interface = text!("{8895b1c6-b41f-4c1c-a562-0d564250836f}");
        AssocQueryStringW(ASSOCF_INIT_DEFAULTTOSTAR, ASSOCSTR_SHELLEXTENSION, &kind, interface, Some(PWSTR(out.as_mut_ptr())), &mut size).ok().ok()?;
        CLSIDFromString(&HSTRING::from(style::text_of(&out))).ok()
    }
}

impl View {
    fn px(&self, units: i32) -> i32 {
        units * self.dpi.get() as i32 / 96
    }

    fn look(&self, theme: Theme, dpi: u32) {
        self.theme.set(theme);
        self.dpi.set(dpi);
        unsafe {
            let fonts = [style::font(self.window, self.px(12), &["Segoe UI Variable Text", "Segoe UI"]), style::font(self.window, self.px(13), &["Cascadia Mono", "Consolas"])];
            DeleteObject(self.font.replace(fonts[0]));
            SendMessageW(self.text, WM_SETFONT, fonts[1] as usize, 1);
            DeleteObject(self.fixed.replace(fonts[1]));
            DeleteObject(self.brush.replace(CreateSolidBrush(theme.content)));
            style::dress(self.text, theme.dark, (w!("DarkMode_Explorer"), w!("Explorer")));
        }
        self.layout();
    }

    /// Donde va el contenido; debajo quedan el nombre y los datos.
    fn area(&self) -> RECT {
        let mut area: RECT = unsafe { std::mem::zeroed() };
        unsafe { GetClientRect(self.window, &mut area) };
        area.bottom -= self.px(52);
        area
    }

    fn layout(&self) {
        let (area, gap) = (self.area(), self.px(10));
        let (w, h) = ((area.right - gap).max(0), (area.bottom - gap).max(0));
        unsafe {
            for control in [self.text, self.host] {
                SetWindowPos(control, null_mut(), gap, gap, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            InvalidateRect(self.window, null(), 0);
        }
        let handler = if let Content::Handler(h) = &*self.content.borrow() { Some(h.clone()) } else { None };
        if let Some(handler) = handler {
            let _ = unsafe { handler.SetRect(&Area { left: 0, top: 0, right: w, bottom: h }) };
        }
    }

    fn set(&self, content: Content) {
        let old = self.content.replace(content);
        if let Content::Handler(handler) = old {
            let _ = unsafe { handler.Unload() };
        }
        self.holds.store(false, Ordering::SeqCst);
        self.zoom.set(1.0);
        self.shift.set((0.0, 0.0));
        let content = self.content.borrow();
        unsafe {
            ShowWindow(self.text, if matches!(*content, Content::Text) { SW_SHOWNA } else { SW_HIDE });
            ShowWindow(self.host, if matches!(*content, Content::Handler(_)) { SW_SHOWNA } else { SW_HIDE });
            InvalidateRect(self.window, null(), 0);
        }
    }

    fn command(&self, command: Command) {
        match command {
            Command::Look(theme, dpi) => self.look(theme, dpi),
            Command::Clear(note) => {
                self.turn.set(self.turn.get() + 1);
                self.name.borrow_mut().clear();
                self.info.borrow_mut().clear();
                self.set(if note.is_empty() { Content::Empty } else { Content::Badge(None, note.into()) });
            }
            Command::Show(row) => {
                self.turn.set(self.turn.get() + 1);
                *self.name.borrow_mut() = row.shown().to_owned();
                *self.path.borrow_mut() = row.path();
                self.info.borrow_mut().clear();
                // La foto anterior se queda hasta que llega la nueva: sin parpadeo al pasar de una a otra.
                let _ = self.loader.send((self.turn.get(), *row, self.theme.get().content));
                unsafe { InvalidateRect(self.window, null(), 0) };
            }
            Command::Loaded(turn, loaded) if turn == self.turn.get() => {
                *self.info.borrow_mut() = loaded.info;
                match loaded.found {
                    Found::Photo(p) => self.set(Bitmap::new(&p).map_or(Content::Empty, Content::Photo)),
                    Found::Badge(p, note) => self.set(Content::Badge(p.and_then(|p| Bitmap::new(&p)), note)),
                    Found::Text(text) => {
                        unsafe { SetWindowTextW(self.text, wide(&text).as_ptr()) };
                        self.set(Content::Text);
                    }
                    Found::Handler(id, bytes) => self.start_handler(id, &bytes),
                }
            }
            Command::Loaded(..) => {}
        }
    }

    fn start_handler(&self, id: GUID, bytes: &[u8]) {
        let path = self.path.borrow().clone();
        self.set(Content::Empty);
        let turn = self.turn.get();
        let start = || -> windows::core::Result<IPreviewHandler> {
            unsafe {
                // Siempre en otro proceso: un documento dañado no puede tumbar el explorador.
                let handler: IPreviewHandler = CoCreateInstance(&id, None, CLSCTX_LOCAL_SERVER)?;
                // Desde memoria, el archivo queda libre para moverlo o borrarlo.
                if let Ok(with) = handler.cast::<IInitializeWithStream>() {
                    with.Initialize(&SHCreateMemStream(Some(bytes)).ok_or_else(windows::core::Error::empty)?, 0)?;
                } else if let Ok(with) = handler.cast::<IInitializeWithFile>() {
                    self.holds.store(true, Ordering::SeqCst);
                    with.Initialize(&HSTRING::from(path.as_str()), 0)?;
                } else {
                    self.holds.store(true, Ordering::SeqCst);
                    let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_str()), None)?;
                    handler.cast::<IInitializeWithItem>()?.Initialize(&item, 0)?;
                }
                let theme = self.theme.get();
                if let Ok(visuals) = handler.cast::<IPreviewHandlerVisuals>() {
                    let _ = visuals.SetBackgroundColor(COLORREF(theme.content));
                    let _ = visuals.SetTextColor(COLORREF(theme.text));
                }
                let mut area: RECT = std::mem::zeroed();
                GetClientRect(self.host, &mut area);
                ShowWindow(self.host, SW_SHOWNA);
                handler.SetWindow(Window(self.host), &Area { left: 0, top: 0, right: area.right, bottom: area.bottom })?;
                handler.DoPreview()?;
                Ok(handler)
            }
        };
        let started = start();
        // Mientras el visor arrancaba se pudo elegir otro archivo.
        if turn != self.turn.get() {
            if let Ok(handler) = started {
                let _ = unsafe { handler.Unload() };
            }
            return;
        }
        let holds = self.holds.load(Ordering::SeqCst);
        match started {
            Ok(handler) => {
                self.set(Content::Handler(handler));
                self.holds.store(holds, Ordering::SeqCst);
            }
            Err(_) => self.set(Content::Badge(None, "El visor de este tipo de archivo no pudo abrirlo".into())),
        }
    }

    /// Escala y posición de la foto dentro del hueco.
    fn placement(&self, photo: &Bitmap) -> (f64, f64, f64) {
        let area = self.area();
        let (w, h) = (area.right as f64, area.bottom as f64);
        let gap = self.px(20) as f64;
        let fit = ((w - gap).max(1.0) / photo.width as f64).min((h - gap).max(1.0) / photo.height as f64).min(1.0);
        let scale = fit * self.zoom.get();
        let (x, y) = self.shift.get();
        (scale, (w - photo.width as f64 * scale) / 2.0 + x, (h - photo.height as f64 * scale) / 2.0 + y)
    }

    fn zoom_at(&self, steps: f64, x: f64, y: f64) {
        let content = self.content.borrow();
        let Content::Photo(photo) = &*content else { return };
        let (old, left, top) = self.placement(photo);
        let zoom = (self.zoom.get() * 1.25f64.powf(steps)).clamp(1.0, 32.0);
        self.zoom.set(zoom);
        if zoom == 1.0 {
            self.shift.set((0.0, 0.0));
        } else {
            // El punto bajo el ratón se queda donde está.
            let (px, py) = ((x - left) / old, (y - top) / old);
            let (new, left, top) = self.placement(photo);
            let shift = self.shift.get();
            self.shift.set((shift.0 + x - (left + px * new), shift.1 + y - (top + py * new)));
        }
        unsafe { InvalidateRect(self.window, null(), 0) };
    }

    unsafe fn paint(&self) {
        unsafe {
            let mut paint: PAINTSTRUCT = std::mem::zeroed();
            let target = BeginPaint(self.window, &mut paint);
            let mut all: RECT = std::mem::zeroed();
            GetClientRect(self.window, &mut all);
            let mut dc: HDC = null_mut();
            let buffer = BeginBufferedPaint(target, &all, BPBF_COMPATIBLEBITMAP, null(), &mut dc);
            self.paint_on(if buffer == 0 { target } else { dc }, all);
            if buffer != 0 {
                EndBufferedPaint(buffer, 1);
            }
            EndPaint(self.window, &paint);
        }
    }

    fn paint_on(&self, dc: HDC, all: RECT) {
        let (t, area) = (self.theme.get(), self.area());
        fill(dc, &all, t.content);
        match &*self.content.borrow() {
            Content::Photo(photo) => {
                let (scale, x, y) = self.placement(photo);
                photo.stretch(dc, x, y, scale);
            }
            Content::Badge(picture, note) => {
                let mut top = area.bottom / 2;
                if let Some(picture) = picture {
                    let room = (area.bottom - self.px(70)).max(1) as f64;
                    let scale = (room / picture.height as f64).min((area.right - self.px(20)).max(1) as f64 / picture.width as f64).min(1.0);
                    let (w, h) = (picture.width as f64 * scale, picture.height as f64 * scale);
                    let y = (room - h) / 2.0 + self.px(10) as f64;
                    picture.stretch(dc, (area.right as f64 - w) / 2.0, y, scale);
                    top = (y + h) as i32 + self.px(8);
                }
                draw(dc, self.font.get(), t.quiet, note, RECT { left: self.px(8), top, right: area.right - self.px(8), bottom: top + self.px(24) }, DT_CENTER | DT_END_ELLIPSIS);
            }
            _ => {}
        }
        // El pie, siempre por encima de una foto ampliada.
        fill(dc, &RECT { top: area.bottom, ..all }, t.content);
        let line = |top: i32| RECT { left: self.px(12), top, right: all.right - self.px(12), bottom: top + self.px(20) };
        draw(dc, self.font.get(), t.text, &self.name.borrow(), line(area.bottom + self.px(6)), DT_CENTER | DT_END_ELLIPSIS);
        draw(dc, self.font.get(), t.quiet, &self.info.borrow(), line(area.bottom + self.px(26)), DT_CENTER | DT_END_ELLIPSIS);
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let Some(view) = VIEW.with(|v| v.get().copied()) else { return DefWindowProcW(window, message, wparam, lparam) };
        let at = (lparam as i16 as i32, (lparam >> 16) as i16 as i32);
        match message {
            WM_COMMANDS => {
                while let Ok(command) = view.commands.try_recv() {
                    view.command(command);
                }
            }
            WM_ERASEBKGND => return 1,
            WM_PAINT => view.paint(),
            WM_SIZE => view.layout(),
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                SetTextColor(wparam as HDC, view.theme.get().text);
                SetBkColor(wparam as HDC, view.theme.get().content);
                return view.brush.get() as LRESULT;
            }
            WM_MOUSEWHEEL => {
                let mut point = POINT { x: at.0, y: at.1 };
                ScreenToClient(window, &mut point);
                view.zoom_at((wparam >> 16) as i16 as f64 / 120.0, point.x as f64, point.y as f64);
            }
            WM_LBUTTONDOWN => {
                view.grab.set(Some(at));
                SetCapture(window);
            }
            WM_MOUSEMOVE => {
                if let Some(from) = view.grab.get()
                    && view.zoom.get() > 1.0
                {
                    let (x, y) = view.shift.get();
                    view.shift.set((x + (at.0 - from.0) as f64, y + (at.1 - from.1) as f64));
                    view.grab.set(Some(at));
                    InvalidateRect(window, null(), 0);
                }
            }
            WM_LBUTTONUP => {
                view.grab.set(None);
                ReleaseCapture();
            }
            WM_LBUTTONDBLCLK => {
                PostMessageW(view.parent, WM_VIEW, 1, 0);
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
    fn tells_text_from_the_rest() {
        assert_eq!(as_text("año".as_bytes(), false).unwrap(), "año");
        assert_eq!(as_text(b"\xEF\xBB\xBFhola", false).unwrap(), "hola");
        assert_eq!(as_text(b"\xFF\xFEh\0i\0", false).unwrap(), "hi");
        assert_eq!(as_text(b"un a\xF1o entero", false).unwrap(), "un año entero");
        assert_eq!(as_text(b"abc\xC3", true).unwrap(), "abc");
        assert!(as_text(b"PK\x03\x04\0\0", false).is_none());
        assert!(as_text(b"\xFF\xD8\xFF\xE0\xAA\xBB", false).is_none());
    }

    #[test]
    fn respects_files_from_the_internet() {
        let path = std::env::temp_dir().join(format!("rastro-zona-{}.pdf", std::process::id())).to_string_lossy().into_owned();
        std::fs::write(&path, "x").unwrap();
        assert!(!from_internet(&path));
        std::fs::write(format!("{path}:Zone.Identifier"), "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        assert!(from_internet(&path));
        std::fs::remove_file(&path).unwrap();
        assert!(handler_for("").is_none());
    }
}
