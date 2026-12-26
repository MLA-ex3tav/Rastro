//! Vista previa: fotos, texto, documentos y, para lo demás, los visores instalados en Windows.
//!
//! Vive en su propio hilo con su propia ventana: un visor lento o colgado no para el explorador.

use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::HashMap,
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
    archive,
    document::{Document, Page, Painter},
    folder::{Row, wide},
    media::{self, News, Player, WM_MEDIA, clock},
    office,
    pdf::{self, Pdf, Problem, Requests},
    picture::{self, Picture},
    raster, shell,
    style::{self, Bitmap, Photo, Theme, draw, fill, round},
    vector,
};

mod deck;
mod listing;

/// Aviso a la ventana principal: 0 cerrar la vista grande, 1 cambiar entre panel y vista grande, 2 cerrar el reproductor.
pub const WM_VIEW: u32 = WM_APP + 3;
const WM_COMMANDS: u32 = WM_APP;
const WM_FIT: u32 = WM_APP + 1;
const LIMIT: u32 = 4096;
const TEXT_LIMIT: usize = 256 * 1024;
const TABLE_LIMIT: usize = 4 * 1024 * 1024;
const OFFICE_LIMIT: u64 = 300 * 1024 * 1024;
const HANDLER_LIMIT: u64 = 100 * 1024 * 1024;

enum Command {
    /// El archivo, y el que quizá se pida después.
    Show(Box<Row>, Option<Box<Row>>),
    Clear(&'static str),
    Look(Theme, u32),
    Loaded(u64, Loaded),
    /// Una página de un PDF, a un ancho.
    Sheet(u64, usize, u32, Picture),
}

enum Content {
    Empty,
    Photo(Photo),
    /// Icono o miniatura con una explicación debajo.
    Badge(Option<Bitmap>, String),
    Text,
    Pages(Box<Pages>),
    Handler(IPreviewHandler),
    /// Carátula o fotograma, y el reproductor desde que se pulsa.
    Media(Option<Bitmap>, Option<Player>),
}

/// Un documento por páginas, una debajo de otra.
struct Pages {
    sizes: Vec<(f32, f32)>,
    drawn: Vec<Page>,
    images: Vec<Option<Bitmap>>,
    painter: Painter,
    /// A su tamaño, aunque no quepa a lo ancho.
    natural: bool,
    listing: Option<listing::Listing>,
    /// Las páginas de un PDF llegan de una en una.
    pdf: Option<Requests>,
    ready: RefCell<HashMap<usize, (u32, Bitmap)>>,
    asked: RefCell<Vec<(usize, u32)>>,
}

impl Pages {
    fn new(sizes: Vec<(f32, f32)>) -> Pages {
        Pages {
            sizes, drawn: Vec::new(), images: Vec::new(), painter: Painter::new(), natural: false, listing: None, pdf: None, ready: RefCell::default(), asked: RefCell::default(),
        }
    }
}

struct Loaded {
    info: String,
    found: Found,
}

enum Found {
    Photo(Picture),
    /// Una foto lista para pintar.
    Ready(Photo),
    Badge(Option<Picture>, String),
    Text(String),
    Document(Document),
    Listing(listing::Listing),
    Pdf(Pdf),
    Handler(GUID, Vec<u8>),
    Media(Option<Picture>),
}

/// Lo que ve la ventana principal.
pub struct Preview {
    window: Cell<HWND>,
    /// Lo que espera su hilo hasta que arranca.
    waiting: Cell<Option<Receiver<Command>>>,
    send: Sender<Command>,
    /// Un visor tiene abierto el archivo: hay que soltarlo antes de borrarlo o moverlo.
    pub holds: Arc<AtomicBool>,
    /// Hay un vídeo o una canción puestos, aunque estén en pausa.
    plays: Arc<AtomicBool>,
}

impl Preview {
    pub fn new() -> Preview {
        let (send, commands) = channel();
        Preview { window: Cell::new(null_mut()), waiting: Cell::new(Some(commands)), send, holds: Arc::default(), plays: Arc::default() }
    }

    /// Nula hasta que arranca.
    pub fn window(&self) -> HWND {
        self.window.get()
    }

    /// Crea su ventana, si aún no está. Va aparte para no retrasar la lista al abrir Rastro. Lo pedido antes no se pierde.
    pub fn start(&self, parent: HWND, theme: Theme, dpi: u32) -> bool {
        let Some(commands) = self.waiting.take() else { return false };
        let (ready, window) = channel();
        let (parent, again, held, plays) = (parent as isize, self.send.clone(), self.holds.clone(), self.plays.clone());
        thread::spawn(move || run(parent, theme, dpi, again, commands, [held, plays], ready));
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
        self.window.set(window as HWND);
        unsafe { PostMessageW(self.window.get(), WM_COMMANDS, 0, 0) };
        true
    }

    fn tell(&self, command: Command) {
        if self.send.send(command).is_ok() {
            let window = self.window.get();
            // Sin ventana, el aviso caería en la cola de este hilo.
            if !window.is_null() {
                unsafe { PostMessageW(window, WM_COMMANDS, 0, 0) };
            }
        }
    }

    pub fn plays(&self) -> bool {
        self.plays.load(Ordering::SeqCst)
    }

    pub fn show(&self, row: Row, next: Option<Row>) {
        // Desde ya: el vídeo se va, aunque siga hasta que llegue lo nuevo.
        self.plays.store(false, Ordering::SeqCst);
        self.tell(Command::Show(Box::new(row), next.map(Box::new)));
    }

    pub fn clear(&self, note: &'static str) {
        self.plays.store(false, Ordering::SeqCst);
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
    loader: Sender<Job>,
    again: Sender<Command>,
    holds: Arc<AtomicBool>,
    plays: Arc<AtomicBool>,
    content: RefCell<Content>,
    name: RefCell<String>,
    path: RefCell<String>,
    info: RefCell<String>,
    turn: Cell<u64>,
    /// Zoom sobre el tamaño ajustado y desplazamiento desde el centro.
    zoom: Cell<f64>,
    shift: Cell<(f64, f64)>,
    /// Lo que se ha bajado y movido a la derecha en un documento.
    scroll: Cell<(f64, f64)>,
    grab: Cell<Option<(i32, i32)>>,
    deck: deck::Deck,
    theme: Cell<Theme>,
    dpi: Cell<u32>,
    font: Cell<HFONT>,
    fixed: Cell<HFONT>,
    brush: Cell<HBRUSH>,
}

thread_local!(static VIEW: OnceCell<&'static View> = const { OnceCell::new() });

fn run(parent: isize, theme: Theme, dpi: u32, send: Sender<Command>, commands: Receiver<Command>, [holds, plays]: [Arc<AtomicBool>; 2], ready: Sender<isize>) {
    shell::start();
    unsafe {
        BufferedPaintInit();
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
        let loader = loader(window as isize, send.clone());
        let view: &'static View = Box::leak(Box::new(View {
            window,
            parent: parent as HWND,
            text,
            host,
            commands,
            loader,
            again: send,
            holds,
            plays,
            content: RefCell::new(Content::Empty),
            name: RefCell::default(),
            path: RefCell::default(),
            info: RefCell::default(),
            turn: Cell::new(0),
            zoom: Cell::new(1.0),
            shift: Cell::default(),
            scroll: Cell::default(),
            grab: Cell::default(),
            deck: deck::Deck::new(),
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
            let key = if message.message == WM_KEYDOWN { message.wParam as u16 } else { 0 };
            if key == VK_ESCAPE || key == VK_SPACE && !view.is_media() {
                PostMessageW(view.parent, WM_VIEW, 0, 0);
                continue;
            }
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        BufferedPaintUnInit();
    }
}

/// Turno, archivo, color del fondo y el siguiente. Sin archivo, se suelta lo guardado.
type Job = (u64, Option<Row>, u32, Option<Row>);
/// Lo que identifica a una foto ya leída: si el archivo cambia, no vale.
type Mark = (String, Option<u64>, Option<u64>, u32);

/// Lee los archivos aparte. Si se pasa rápido de uno a otro, salta al último.
fn loader(window: isize, send: Sender<Command>) -> Sender<Job> {
    let (ask, jobs) = channel::<Job>();
    thread::spawn(move || {
        shell::start();
        let mark = |row: &Row, back: u32| -> Mark { (row.path(), row.modified, row.size, back) };
        // La foto siguiente, ya leída: al pasar de una a otra no se espera.
        let mut ready: Option<(Mark, String, Photo)> = None;
        let mut waiting = None;
        while let Some(job) = waiting.take().or_else(|| jobs.recv().ok()) {
            let (turn, row, back, next) = jobs.try_iter().last().unwrap_or(job);
            let Some(row) = row else {
                ready = None;
                continue;
            };
            let known = ready.take().filter(|r| r.0 == mark(&row, back) && row.modified.is_some());
            let loaded = match known {
                Some((_, info, photo)) => Loaded { info, found: Found::Ready(photo) },
                None => prepare(&row, back),
            };
            if send.send(Command::Loaded(turn, loaded)).is_ok() {
                unsafe { PostMessageW(window as HWND, WM_COMMANDS, 0, 0) };
            }
            // Solo se adelanta si no hay nada pedido.
            waiting = jobs.try_recv().ok();
            if waiting.is_none()
                && let Some(next) = next.filter(|n| picture::is_photo(&n.extension()) && n.size.is_some_and(|s| s < 64 << 20))
                && let Loaded { info, found: Found::Ready(photo) } = prepare(&next, back)
            {
                ready = Some((mark(&next, back), info, photo));
            }
        }
    });
    ask
}

fn prepare(row: &Row, back: u32) -> Loaded {
    // Un documento que rompa un lector solo se queda sin vista previa.
    let mut loaded = std::panic::catch_unwind(|| load(row))
        .unwrap_or_else(|_| Loaded { info: String::new(), found: Found::Badge(None, t!("Este archivo parece dañado", "This file seems to be damaged").into()) });
    loaded.found = match loaded.found {
        Found::Photo(mut p) => {
            p.flatten(p.legible(back));
            Photo::new(p).map_or(Found::Badge(None, t!("No hay memoria para verla", "Not enough memory to show it").into()), Found::Ready)
        }
        Found::Badge(Some(mut p), note) => {
            p.flatten(back);
            Found::Badge(Some(p), note)
        }
        Found::Media(Some(mut p)) => {
            p.flatten(back);
            Found::Media(Some(p))
        }
        other => other,
    };
    loaded
}

/// Descargado de Internet: los visores de Windows no deben abrirlo sin que la persona lo decida.
fn from_internet(path: &str) -> bool {
    std::fs::read_to_string(format!("{path}:Zone.Identifier")).is_ok_and(|zone| zone.contains("ZoneId=3") || zone.contains("ZoneId=4"))
}

/// Las fotos y dibujos que se abren dentro. Los de Photoshop no: se abren para editarlos.
pub fn is_picture(extension: &str) -> bool {
    picture::is_photo(extension) || vector::is_drawing(extension) || raster::is_image(extension) && !matches!(extension, "psd" | "psb")
}

/// Lo que la vista previa enseña de verdad, mirando solo la extensión: el panel sale solo con esto.
pub fn viewable(extension: &str) -> bool {
    picture::is_photo(extension)
        || raster::is_image(extension)
        || vector::is_drawing(extension)
        || vector::is_font(extension)
        || archive::is_archive(extension)
        // «ts» no necesita leer el archivo: sea vídeo o código, se ve.
        || extension == "ts"
        || media::is_media(extension, "")
        || matches!(
            extension,
            "pdf" | "ai" | "docx" | "docm" | "dotx" | "dotm" | "xlsx" | "xlsm" | "xltx" | "xltm" | "pptx" | "pptm" | "ppsx" | "ppsm" | "potx" | "potm"
                | "epub" | "fb2" | "odt" | "ott" | "ods" | "ots" | "odp" | "otp" | "rtf" | "csv" | "tsv" | "zip" | "nupkg" | "vsix" | "whl"
                | "txt" | "log" | "md" | "markdown" | "mkd" | "json" | "xml" | "yml" | "yaml" | "toml" | "ini" | "cfg" | "conf"
                | "html" | "htm" | "css" | "js" | "jsx" | "tsx" | "rs" | "py" | "java" | "c" | "h" | "cpp" | "hpp" | "cs" | "go" | "php" | "rb" | "sql" | "sh" | "bat" | "cmd" | "ps1" | "srt"
        )
}

fn load(row: &Row) -> Loaded {
    let (path, extension) = (row.path(), row.extension());
    let kind = row.modified.map(style::date).unwrap_or_default();
    let size = row.size.map(style::short_size).unwrap_or_default();
    let mut info = [size.as_str(), kind.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("   ");
    let badge = |note: &str| Found::Badge(picture::thumbnail(&path, 256, true).ok(), note.to_owned());
    let found = (|| {
        if row.dir {
            // Un disco se deja como está: mirarlo despertaría a uno dormido.
            if !row.label.is_empty() {
                return badge("");
            }
            return match listing::Listing::folder(&path) {
                Ok(list) => {
                    info = format!("{}   {info}", list.summary);
                    Found::Listing(list)
                }
                Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => badge(t!("Windows no te deja entrar en esa carpeta", "Windows doesn't let you open that folder")),
                Err(_) => badge(""),
            };
        }
        let Ok(meta) = std::fs::metadata(&path) else { return badge(t!("No se puede leer este archivo", "This file can't be read")) };
        // Leerlo lo descargaría entero. 0x400000 es FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.
        if meta.file_attributes() & 0x40_0000 != 0 {
            return badge(t!("Está solo en la nube: ábrelo para descargarlo", "It's only in the cloud: open it to download it"));
        }
        if picture::is_photo(&extension)
            && let Ok(photo) = picture::photo(&path, LIMIT)
        {
            info = format!("{} × {}   {info}", photo.original.0, photo.original.1);
            return Found::Photo(photo);
        }
        if raster::is_image(&extension)
            && meta.len() < OFFICE_LIMIT
            && let Some(photo) = raster::open(&path, &extension, LIMIT)
        {
            info = format!("{} × {}   {info}", photo.original.0, photo.original.1);
            return Found::Photo(photo);
        }
        // Si no se puede dibujar, abajo sale como texto.
        if vector::is_drawing(&extension)
            && meta.len() < vector::LIMIT
            && let Some(photo) = std::fs::read(&path).ok().and_then(|bytes| vector::drawing(&bytes, 2048))
        {
            info = format!("{} × {}   {info}", photo.original.0, photo.original.1);
            return Found::Photo(photo);
        }
        if vector::is_font(&extension)
            && meta.len() < vector::LIMIT
            && let Some((sample, name)) = std::fs::read(&path).ok().and_then(|bytes| vector::letters(&bytes))
        {
            info = format!("{name}   {info}");
            return Found::Photo(sample);
        }
        if media::is_media(&extension, &path) {
            return Found::Media(picture::thumbnail(&path, 1024, true).ok());
        }
        // Los de Illustrator llevan un PDF dentro, si se guardaron con «compatible con PDF».
        let inside = || File::open(&path).is_ok_and(|mut f| { let mut mark = [0; 5]; f.read_exact(&mut mark).is_ok() && &mark == b"%PDF-" });
        if extension == "pdf" || extension == "ai" && inside() {
            if meta.len() > pdf::LIMIT {
                return badge(t!("Es demasiado grande para la vista previa", "It's too large to preview"));
            }
            return match std::fs::read(&path).map(|bytes| Pdf::open(&bytes)) {
                Ok(Ok(pdf)) => {
                    let count = pdf.sizes.len();
                    info = format!("{count} {}   {info}", if count == 1 { t!("página", "page") } else { t!("páginas", "pages") });
                    Found::Pdf(pdf)
                }
                Ok(Err(Problem::Locked)) => badge(t!("Está protegido con contraseña", "It's password protected")),
                _ => badge(t!("Este PDF está dañado o no se puede leer", "This PDF is damaged or can't be read")),
            };
        }
        let title = row.shown();
        let document = match extension.as_str() {
            "csv" | "tsv" => read_text(&path, TABLE_LIMIT, false).and_then(|text| office::table(&text, title)),
            "zip" | "jar" | "apk" | "cbz" | "nupkg" | "vsix" | "whl" => {
                if let Some(list) = listing::Listing::read(&path) {
                    info = format!("{}   {info}", list.summary);
                    return Found::Listing(list);
                }
                None
            }
            "md" | "markdown" | "mkd" => read_text(&path, TEXT_LIMIT, true).and_then(|text| office::markdown(&text.replace("\r\n", "\n"))),
            "fb2" => read_text(&path, 32 << 20, false).and_then(|text| office::fiction(&text)),
            extension if archive::is_archive(extension) => archive::listing(&path),
            extension if meta.len() < OFFICE_LIMIT => office::open(&path, extension),
            _ => None,
        };
        if let Some(document) = document {
            info = format!("{}   {info}", document.summary);
            return Found::Document(document);
        }
        if !matches!(extension.as_str(), "rtf" | "eml")
            && let Some(text) = read_text(&path, TEXT_LIMIT, true)
        {
            return Found::Text(text);
        }
        if let Some(handler) = handler_for(&extension) {
            if from_internet(&path) {
                return badge(t!("Viene de Internet: ábrelo si confías en quien te lo envió", "It came from the Internet: open it if you trust who sent it"));
            }
            if meta.len() > HANDLER_LIMIT {
                return badge(t!("Es demasiado grande para la vista previa", "It's too large to preview"));
            }
            if let Ok(bytes) = std::fs::read(&path) {
                return Found::Handler(handler, bytes);
            }
        }
        match picture::thumbnail(&path, 1024, false) {
            Ok(thumbnail) => Found::Badge(Some(thumbnail), String::new()),
            Err(_) => badge(t!("Sin vista previa para este tipo de archivo", "No preview for this type of file")),
        }
    })();
    Loaded { info, found }
}

/// El principio de un archivo de texto, o `None` si es otra cosa.
fn read_text(path: &str, limit: usize, note: bool) -> Option<String> {
    let mut bytes = Vec::new();
    File::open(path).ok()?.take(limit as u64 + 1).read_to_end(&mut bytes).ok()?;
    let cut = bytes.len() > limit;
    let mut out = as_text(&bytes, cut)?.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n");
    if cut && note {
        out += t!("\r\n\r\n[Solo se muestra el principio]", "\r\n\r\n[Only the beginning is shown]");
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
            self.deck_look();
            for control in [self.text, self.window] {
                style::dress(control, theme.dark, (w!("DarkMode_Explorer"), w!("Explorer")));
            }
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
            // Lo que se está viendo no pasa por otro tamaño.
            let host = if self.is_media() { null_mut() } else { self.host };
            for control in [self.text, host].into_iter().filter(|c| !c.is_null()) {
                SetWindowPos(control, null_mut(), gap, gap, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            InvalidateRect(self.window, null(), 0);
        }
        self.move_to(self.scroll.get());
        let handler = if let Content::Handler(h) = &*self.content.borrow() { Some(h.clone()) } else { None };
        if let Some(handler) = handler {
            let _ = unsafe { handler.SetRect(&Area { left: 0, top: 0, right: w, bottom: h }) };
        }
        if let Content::Media(_, Some(player)) = &*self.content.borrow() {
            // Con la forma justa del vídeo: al cambiar de tamaño, Windows estira lo que haya hasta llenar el hueco.
            let head = self.px(deck::HEAD);
            let (room, tall) = ((w - gap).max(1) as f64, (area.bottom - head - self.px(deck::DECK)).max(1) as f64);
            let (wide, high) = player.shape().map_or((room, tall), |(x, y)| { let scale = (room / x).min(tall / y); (x * scale, y * scale) });
            let (left, top) = (gap + ((room - wide) / 2.0) as i32, head + ((tall - high) / 2.0) as i32);
            unsafe { SetWindowPos(self.host, null_mut(), left, top, wide as i32, high as i32, SWP_NOZORDER | SWP_NOACTIVATE) };
            player.refresh();
        }
    }

    /// No puede con el archivo: se prueba con el otro reproductor antes de rendirse.
    fn played_badly(&self) {
        let player = if let Content::Media(_, player) = &mut *self.content.borrow_mut() { player.take() } else { return };
        let modern = player.as_ref().is_some_and(|p| p.is_modern());
        drop(player);
        if modern { self.start(true) } else { self.cannot_play() }
    }

    fn cannot_play(&self) {
        let picture = if let Content::Media(picture, _) = &mut *self.content.borrow_mut() { picture.take() } else { return };
        self.set(Content::Badge(picture, t!("Windows no tiene con qué reproducir este archivo", "Windows has nothing to play this file with").into()));
    }

    /// Se escondió la vista previa: que no siga sonando.
    fn hush(&self) {
        let player = if let Content::Media(_, player) = &mut *self.content.borrow_mut() { player.take() } else { None };
        if player.is_some() {
            drop(player);
            self.holds.store(false, Ordering::SeqCst);
            self.plays.store(false, Ordering::SeqCst);
            unsafe {
                KillTimer(self.window, 1);
                ShowWindow(self.host, SW_HIDE);
            }
        }
    }

    fn set(&self, content: Content) {
        let old = self.content.replace(content);
        if let Content::Handler(handler) = old {
            let _ = unsafe { handler.Unload() };
        }
        self.holds.store(false, Ordering::SeqCst);
        self.plays.store(false, Ordering::SeqCst);
        unsafe { KillTimer(self.window, 1) };
        self.deck_reset();
        self.zoom.set(1.0);
        self.shift.set((0.0, 0.0));
        self.move_to((0.0, 0.0));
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
                let _ = self.loader.send((self.turn.get(), None, 0, None));
                self.set(if note.is_empty() { Content::Empty } else { Content::Badge(None, note.into()) });
            }
            Command::Show(row, next) => {
                self.turn.set(self.turn.get() + 1);
                *self.name.borrow_mut() = row.shown().to_owned();
                *self.path.borrow_mut() = row.path();
                self.info.borrow_mut().clear();
                // La foto anterior se queda hasta que llega la nueva: sin parpadeo al pasar de una a otra.
                let _ = self.loader.send((self.turn.get(), Some(*row), self.theme.get().content, next.map(|n| *n)));
                // Solo cambia el nombre: repintar la foto que se va retrasaría la que llega.
                self.repaint_from(self.area().bottom);
            }
            Command::Loaded(turn, loaded) if turn == self.turn.get() => {
                *self.info.borrow_mut() = loaded.info;
                match loaded.found {
                    Found::Photo(p) => self.set(Photo::new(p).map_or(Content::Empty, Content::Photo)),
                    Found::Ready(photo) => self.set(Content::Photo(photo)),
                    Found::Badge(p, note) => self.set(Content::Badge(p.and_then(|p| Bitmap::new(&p)), note)),
                    Found::Text(text) => {
                        unsafe { SetWindowTextW(self.text, wide(&text).as_ptr()) };
                        self.set(Content::Text);
                    }
                    Found::Listing(list) => {
                        let mut pages = Pages::new(Vec::new());
                        pages.listing = Some(list);
                        self.set(Content::Pages(Box::new(pages)));
                    }
                    Found::Document(document) => {
                        let mut pages = Pages::new(document.pages.iter().map(|p| (p.width, p.height)).collect());
                        pages.images = document.images.iter().map(Bitmap::new).collect();
                        (pages.drawn, pages.natural) = (document.pages, document.natural);
                        self.set(Content::Pages(Box::new(pages)));
                    }
                    Found::Pdf(pdf) => {
                        let mut pages = Pages::new(pdf.sizes.clone());
                        let (send, window) = (self.again.clone(), self.window as isize);
                        pages.pdf = Some(pdf.serve(move |page, width, picture| {
                            if send.send(Command::Sheet(turn, page, width, picture)).is_ok() {
                                unsafe { PostMessageW(window as HWND, WM_COMMANDS, 0, 0) };
                            }
                        }));
                        self.set(Content::Pages(Box::new(pages)));
                    }
                    Found::Handler(id, bytes) => {
                        self.layout();
                        self.start_handler(id, &bytes);
                    }
                    Found::Media(p) => self.set(Content::Media(p.and_then(|p| Bitmap::new(&p)), None)),
                }
            }
            Command::Sheet(turn, page, width, picture) if turn == self.turn.get() => {
                if let (Content::Pages(pages), Some(bitmap)) = (&*self.content.borrow(), Bitmap::new(&picture)) {
                    pages.ready.borrow_mut().insert(page, (width, bitmap));
                    unsafe { InvalidateRect(self.window, null(), 0) };
                }
            }
            Command::Loaded(..) | Command::Sheet(..) => {}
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
            Err(_) => self.set(Content::Badge(None, t!("El visor de este tipo de archivo no pudo abrirlo", "The viewer for this type of file couldn't open it").into())),
        }
    }

    /// Escala y posición de la foto dentro del hueco.
    fn placement(&self, photo: &Photo) -> (f64, f64, f64) {
        let area = self.area();
        let ((w, h), (width, height)) = ((area.right as f64, area.bottom as f64), photo.size());
        let gap = self.px(20) as f64;
        let fit = ((w - gap).max(1.0) / width).min((h - gap).max(1.0) / height).min(1.0);
        let scale = fit * self.zoom.get();
        let (x, y) = self.shift.get();
        (scale, (w - width * scale) / 2.0 + x, (h - height * scale) / 2.0 + y)
    }

    /// Escala de un documento y lo que ocupa entero.
    fn extent(&self, pages: &Pages) -> (f64, f64, f64) {
        let (area, gap, base) = (self.area(), self.px(12) as f64, self.dpi.get() as f64 / 96.0);
        if let Some(list) = &pages.listing {
            let scale = base * self.zoom.get();
            return (scale, (area.right as f64).max(300.0 * scale), list.height(scale));
        }
        let widest = pages.sizes.iter().map(|s| s.0).fold(1.0, f32::max) as f64;
        let fit = if pages.natural { base } else { ((area.right as f64 - gap * 2.0).max(20.0) / widest).min(base * 1.35) };
        let scale = fit * self.zoom.get();
        let tall: f64 = pages.sizes.iter().map(|s| s.1 as f64 * scale + gap).sum();
        (scale, widest * scale + gap * 2.0, tall + gap)
    }

    /// Mueve un documento a ese punto, sin pasarse, y pone las barras al día.
    fn move_to(&self, (x, y): (f64, f64)) {
        let content = self.content.borrow();
        let Content::Pages(pages) = &*content else {
            drop(content);
            unsafe { ShowScrollBar(self.window, SB_BOTH, 0) };
            return;
        };
        let (_, wide, tall) = self.extent(pages);
        drop(content);
        let area = self.area();
        let to = (x.clamp(0.0, (wide - area.right as f64).max(0.0)), y.clamp(0.0, (tall - area.bottom as f64).max(0.0)));
        self.scroll.set(to);
        // Windows cuenta con enteros de 32 bits: un documento larguísimo se cuenta a menor escala.
        for (bar, whole, seen, at) in [(SB_HORZ, wide, area.right, to.0), (SB_VERT, tall, area.bottom, to.1)] {
            let info = SCROLLINFO {
                cbSize: size_of::<SCROLLINFO>() as u32,
                fMask: SIF_RANGE | SIF_PAGE | SIF_POS | if bar == SB_VERT { SIF_DISABLENOSCROLL } else { 0 },
                nMin: 0,
                nMax: (whole.min(2e9) as i32 - 1).max(0),
                nPage: seen.max(1) as u32,
                nPos: at.min(2e9) as i32,
                nTrackPos: 0,
            };
            unsafe { SetScrollInfo(self.window, bar, &info, 1) };
        }
        unsafe { InvalidateRect(self.window, null(), 0) };
    }

    fn scroll_by(&self, x: f64, y: f64) {
        let at = self.scroll.get();
        self.move_to((at.0 + x, at.1 + y));
    }

    fn scroll_bar(&self, bar: i32, code: i32) {
        let area = self.area();
        let (at, seen) = if bar == SB_VERT { (self.scroll.get().1, area.bottom) } else { (self.scroll.get().0, area.right) };
        let mut info = SCROLLINFO { cbSize: size_of::<SCROLLINFO>() as u32, fMask: SIF_TRACKPOS, ..unsafe { std::mem::zeroed() } };
        unsafe { GetScrollInfo(self.window, bar, &mut info) };
        let (line, page) = (self.px(60) as f64, (seen - self.px(40)).max(10) as f64);
        let to = match code {
            SB_LINEUP => at - line,
            SB_LINEDOWN => at + line,
            SB_PAGEUP => at - page,
            SB_PAGEDOWN => at + page,
            SB_TOP => 0.0,
            SB_BOTTOM => f64::MAX,
            SB_THUMBTRACK | SB_THUMBPOSITION => info.nTrackPos as f64,
            _ => return,
        };
        self.move_to(if bar == SB_VERT { (self.scroll.get().0, to) } else { (to, self.scroll.get().1) });
    }

    /// Teclas de un documento. Dice si era una de ellas.
    fn key(&self, key: u16) -> bool {
        let (bar, code) = match key {
            VK_PRIOR => (SB_VERT, SB_PAGEUP),
            VK_NEXT => (SB_VERT, SB_PAGEDOWN),
            VK_HOME => (SB_VERT, SB_TOP),
            VK_END => (SB_VERT, SB_BOTTOM),
            VK_UP => (SB_VERT, SB_LINEUP),
            VK_DOWN => (SB_VERT, SB_LINEDOWN),
            VK_LEFT => (SB_HORZ, SB_LINEUP),
            VK_RIGHT => (SB_HORZ, SB_LINEDOWN),
            _ => return false,
        };
        let is = matches!(&*self.content.borrow(), Content::Pages(_));
        if is {
            self.scroll_bar(bar, code);
        }
        is
    }

    fn paint_pages(&self, dc: HDC, pages: &Pages, area: &RECT) -> usize {
        let (scale, wide, _) = self.extent(pages);
        let gap = self.px(12) as f64;
        let at = self.scroll.get();
        if let Some(list) = &pages.listing {
            list.paint(self, dc, area, scale, wide as i32, at);
            return 0;
        }
        let middle = if wide < area.right as f64 { area.right as f64 / 2.0 } else { wide / 2.0 - at.0 };
        fill(dc, area, if self.theme.get().dark { style::rgb(0x202020) } else { style::rgb(0xE8E8E8) });
        let (mut y, mut wanted, mut current) = (gap - at.1, Vec::new(), 0);
        for (i, (w, h)) in pages.sizes.iter().enumerate() {
            let (w, h) = (*w as f64 * scale, *h as f64 * scale);
            if y < area.bottom as f64 / 2.0 {
                current = i;
            }
            if y + h >= 0.0 && y <= area.bottom as f64 {
                let x = middle - w / 2.0;
                if let Some(page) = pages.drawn.get(i) {
                    pages.painter.page(dc, page, &pages.images, x, y, scale, area);
                } else {
                    let place = RECT { left: x.round() as i32, top: y.round() as i32, right: (x + w).round() as i32, bottom: (y + h).round() as i32 };
                    let width = (w.round() as u32).max(1);
                    match pages.ready.borrow().get(&i) {
                        Some((_, bitmap)) => bitmap.fit(dc, &place),
                        None => fill(dc, &place, 0xFF_FFFF),
                    }
                    if pages.ready.borrow().get(&i).is_none_or(|(known, _)| *known != width) {
                        wanted.push((i, width));
                    }
                }
            }
            y += h + gap;
        }
        if let Some(pdf) = &pages.pdf {
            // Lejos de lo que se ve, fuera de la memoria.
            pages.ready.borrow_mut().retain(|i, _| i.abs_diff(current) < 8);
            if !wanted.is_empty() && *pages.asked.borrow() != wanted {
                pdf.want(wanted.clone());
            }
            *pages.asked.borrow_mut() = wanted;
        }
        current
    }

    fn zoom_at(&self, steps: f64, x: f64, y: f64) {
        let content = self.content.borrow();
        if let Content::Pages(_) = &*content {
            drop(content);
            let old = self.zoom.get();
            let new = (old * 1.2f64.powf(steps)).clamp(0.3, 6.0);
            self.zoom.set(new);
            let at = self.scroll.get();
            // El punto bajo el ratón se queda donde está.
            return self.move_to(((at.0 + x) * new / old - x, (at.1 + y) * new / old - y));
        }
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

    /// Repinta desde esa altura hasta abajo al instante, sin esperar a que pare el ratón.
    fn repaint_from(&self, top: i32) {
        unsafe {
            let mut all: RECT = std::mem::zeroed();
            GetClientRect(self.window, &mut all);
            InvalidateRect(self.window, &RECT { top, ..all }, 0);
            UpdateWindow(self.window);
        }
    }

    unsafe fn paint(&self) {
        unsafe {
            let mut paint: PAINTSTRUCT = std::mem::zeroed();
            let target = BeginPaint(self.window, &mut paint);
            let mut all: RECT = std::mem::zeroed();
            GetClientRect(self.window, &mut all);
            let mut dc: HDC = null_mut();
            // Con algo sonando se repintan los mandos diez veces por segundo: solo ese trozo.
            let part = if self.is_media() { paint.rcPaint } else { all };
            let buffer = BeginBufferedPaint(target, &part, BPBF_COMPATIBLEBITMAP, null(), &mut dc);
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
        let mut info = self.info.borrow().clone();
        match &*self.content.borrow() {
            Content::Pages(pages) => {
                let current = self.paint_pages(dc, pages, &area);
                if pages.sizes.len() > 1 && !pages.natural {
                    info = tf!("{current} de {info}", "{current} of {info}", current = current + 1, info = info);
                }
            }
            Content::Photo(photo) => {
                let (scale, x, y) = self.placement(photo);
                photo.stretch(dc, x, y, scale);
            }
            Content::Media(picture, _) => {
                if let Some(picture) = picture {
                    let (w, h) = ((area.right - self.px(20)).max(1) as f64, (area.bottom - self.px(deck::DECK + deck::HEAD)).max(1) as f64);
                    let scale = (w / picture.width as f64).min(h / picture.height as f64).min(1.0);
                    let (left, top) = ((area.right as f64 - picture.width as f64 * scale) / 2.0, self.px(deck::HEAD) as f64 + (h - picture.height as f64 * scale) / 2.0);
                    picture.stretch(dc, left, top, scale);
                }
                self.paint_deck(dc);
                info = self.deck_hint().unwrap_or(info);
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
        draw(dc, self.font.get(), t.quiet, &info, line(area.bottom + self.px(26)), DT_CENTER | DT_END_ELLIPSIS);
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
            // El tamaño lo cambia el hilo de la ventana, y mientras espera el reproductor no admite nada: se hace justo después.
            WM_SIZE if view.is_media() => {
                InvalidateRect(window, null(), 0);
                PostMessageW(window, WM_FIT, 0, 0);
            }
            WM_SIZE | WM_FIT => view.layout(),
            WM_SHOWWINDOW if wparam == 0 => {
                view.hush();
                return DefWindowProcW(window, message, wparam, lparam);
            }
            WM_TIMER => view.deck_tick(),
            // Lo último que dijera un reproductor ya cerrado no va con lo que se ve ahora.
            WM_MEDIA if !matches!(&*view.content.borrow(), Content::Media(_, Some(player)) if player.id == lparam) => {}
            WM_MEDIA if News::read(wparam) == News::Failed => view.played_badly(),
            WM_MEDIA => {
                // Con imagen, el vídeo tapa el fotograma; una canción deja su carátula.
                let picture = matches!(&*view.content.borrow(), Content::Media(_, Some(player)) if player.shape().is_some());
                if picture && IsWindowVisible(view.host) == 0 {
                    ShowWindow(view.host, SW_SHOWNA);
                    view.layout();
                }
                view.deck_news(News::read(wparam));
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                SetTextColor(wparam as HDC, view.theme.get().text);
                SetBkColor(wparam as HDC, view.theme.get().content);
                return view.brush.get() as LRESULT;
            }
            WM_MOUSEWHEEL => {
                let mut point = POINT { x: at.0, y: at.1 };
                ScreenToClient(window, &mut point);
                // Entre las teclas, 4 es Mayús y 8 es Control.
                let (steps, keys) = ((wparam >> 16) as i16 as f64 / 120.0, wparam as u32 & 0xFFFF);
                let document = matches!(&*view.content.borrow(), Content::Pages(_));
                let far = view.px(110) as f64 * -steps;
                match () {
                    _ if view.is_media() => view.louder(steps),
                    _ if document && keys & 4 != 0 => view.scroll_by(far, 0.0),
                    _ if document && keys & 8 == 0 => view.scroll_by(0.0, far),
                    _ => view.zoom_at(steps, point.x as f64, point.y as f64),
                }
            }
            WM_MOUSEHWHEEL => view.scroll_by(view.px(110) as f64 * ((wparam >> 16) as i16 as f64 / 120.0), 0.0),
            WM_VSCROLL => view.scroll_bar(SB_VERT, wparam as i32 & 0xFFFF),
            WM_HSCROLL => view.scroll_bar(SB_HORZ, wparam as i32 & 0xFFFF),
            WM_KEYDOWN if view.key(wparam as u16) || view.deck_key(wparam as u16) => {}
            WM_LBUTTONDOWN if view.is_media() => view.deck_press(at.0, at.1),
            WM_LBUTTONDBLCLK if view.is_media() => view.deck_twice(at.0, at.1),
            WM_MOUSEMOVE if view.is_media() => view.deck_move(at.0, at.1),
            WM_MOUSELEAVE => view.deck_leave(),
            WM_CAPTURECHANGED => view.deck_release(),
            WM_LBUTTONDOWN => {
                if matches!(&*view.content.borrow(), Content::Pages(_)) {
                    SetFocus(window);
                }
                view.grab.set(Some(at));
                SetCapture(window);
            }
            WM_MOUSEMOVE => {
                let document = matches!(&*view.content.borrow(), Content::Pages(_));
                if let Some(from) = view.grab.get().filter(|_| document) {
                    view.scroll_by((from.0 - at.0) as f64, (from.1 - at.1) as f64);
                    view.grab.set(Some(at));
                } else if let Some(from) = view.grab.get()
                    && view.zoom.get() > 1.0
                {
                    let (x, y) = view.shift.get();
                    view.shift.set((x + (at.0 - from.0) as f64, y + (at.1 - from.1) as f64));
                    view.grab.set(Some(at));
                    InvalidateRect(window, null(), 0);
                }
            }
            WM_LBUTTONUP => {
                view.deck_up();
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
