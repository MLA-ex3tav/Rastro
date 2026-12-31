//! La ventana del explorador, con controles del propio Windows. Aquí nunca se espera al disco.

use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::{HashMap, HashSet},
    ffi::c_void,
    io,
    mem::{size_of, zeroed},
    os::windows::io::AsRawHandle,
    path::Path,
    ptr::{null, null_mut},
    sync::mpsc::{Receiver, Sender, channel},
    thread,
    time::{Duration, Instant},
};

use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL},
        System::{
            Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree},
            DataExchange::{AddClipboardFormatListener, GetClipboardSequenceNumber, IsClipboardFormatAvailable, RegisterClipboardFormatW},
            LibraryLoader::GetModuleHandleW,
            Threading::WaitForInputIdle,
        },
        UI::{
            Controls::*,
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::*,
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
    core::{GUID, PCWSTR},
    w,
};

use crate::{
    lang::Text,
    archive, filter,
    chores::{self, Chore},
    app::{self, App, Event, Listing, Phase, Query, ThumbKey, Watch},
    copier, copy, disk, drop,
    folder::{self, History, Key, Move, Place, Row, crumbs, wide},
    guard,
    install, media, mount, picker, rename, standby,
    shell::{self, Chosen},
    preview::{Preview, WM_VIEW, ask},
    settings::{self, Action},
    trash,
    style::{self, Bitmap, Theme, draw, fill, round, text_of, text_width, thousands},
    undo::{self, Deed, Undo},
    update::{self, News},
};

mod peek;
mod sweep;

pub const CLASS: &str = "RastroVentana";
const WM_EVENT: u32 = WM_APP;
/// Cambios de nombre pendientes: se hacen fuera del aviso de la lista.
const WM_TASK: u32 = WM_APP + 1;
const WM_STEM: u32 = WM_APP + 2;
/// La ventana que esperaba ya sabe qué enseñar.
const WM_OPEN: u32 = WM_APP + 4;
/// Un paso más de lo que se adelanta mientras se espera.
const WM_READY: u32 = WM_APP + 5;
const WM_COUNT: u32 = WM_APP + 6;
/// Preguntar a Windows el icono y el nombre de cada tipo es lo que más tarda al pintar la primera lista.
const COMMON: [&str; 40] = [
    "/", "", "txt", "pdf", "docx", "xlsx", "pptx", "csv", "jpg", "jpeg", "png", "gif", "webp", "svg", "mp4", "mkv", "mp3", "wav", "zip", "rar",
    "7z", "iso", "exe", "msi", "lnk", "url", "html", "css", "js", "ts", "json", "xml", "md", "py", "rs", "toml", "dll", "ini", "log", "bat",
];
const TIMER_RETRY: usize = 2;
const TIMER_SLOW: usize = 3;
const TIMER_DELETE: usize = 4;
const TIMER_CHECK: usize = 5;
/// Lo que puede esperar a que la ventana ya se vea.
const TIMER_SETTLE: usize = 6;
/// Se ha cerrado la ventana, pero Windows aún está moviendo o borrando algo.
const TIMER_LEAVE: usize = 7;
/// Una ventana puede quedarse abierta días: también mira de vez en cuando si hay versión nueva.
const CHECK_EVERY: u32 = 30 * 60 * 1000;
/// Lado de las miniaturas.
const THUMB: i32 = 96;
/// Lo que ocupa un disco con su barra, y el lado de su dibujo.
const TILE: (i32, i32) = (290, 76);
const DRIVE: i32 = 48;
const CF_HDROP: u32 = 15;

const ID_ADDRESS: usize = 1;
const ID_SEARCH: usize = 2;
const ID_LIST: usize = 3;
const ID_TREE: usize = 4;
const ID_SECOND: usize = 5;

const BACK: usize = 10;
const FORWARD: usize = 11;
const UP: usize = 12;
const REFRESH: usize = 13;
const NEW_FOLDER: usize = 14;
const CUT: usize = 15;
const COPY: usize = 16;
const PASTE: usize = 17;
const RENAME: usize = 18;
const DELETE: usize = 19;
const THUMBS: usize = 20;
const PANEL: usize = 21;
const SPLIT: usize = 22;
const NEW_TAB: usize = 23;
const SETTINGS: usize = 24;
const EVERYWHERE: usize = 25;
const UPDATE: usize = 26;
// Los del aviso.
const NOW: usize = 27;
const LATER: usize = 28;
const FILTER: usize = 29;
const RESTORE: usize = 30;
const EMPTY_BIN: usize = 31;
// Solo en menús y teclado.
const DELETE_FOREVER: usize = 32;
const COPY_PATH: usize = 33;
const OPEN: usize = 34;
const CHECK_UPDATE: usize = 35;
const OPEN_TAB: usize = 36;
/// El «Abrir en Rastro» del clic derecho: estando ya dentro, no abre otra ventana.
const OWN_VERB: &str = "rastro";
const CLOSE_TAB: usize = 37;
const COPY_ACROSS: usize = 38;
const MOVE_ACROSS: usize = 39;
const RENAME_MANY: usize = 40;
const SIZES: usize = 41;
const TWINS: usize = 42;
const PICK_COPIES: usize = 43;
const UNPACK: usize = 44;
const PACK: usize = 45;
const PIN: usize = 46;
const UNDO: usize = 47;
const UNPACK_TO: usize = 48;
const MOUNT: usize = 49;
const UNMOUNT: usize = 50;
const EJECT: usize = 51;
const MAKE_ISO: usize = 52;
const TERMINAL: usize = 53;
/// El menú de Windows, con lo que añaden los demás programas.
const MORE: usize = 54;
const OPEN_WITH: usize = 55;
const AS_ADMIN: usize = 56;
const PASTE_INTO: usize = 57;
const CLEAN: usize = 58;
const PROGRAMS: usize = 59;
const PROPERTIES: usize = 60;
/// La carpeta en la que estaba algo borrado.
const ORIGIN: usize = 61;

struct Button {
    id: usize,
    glyph: &'static str,
    name: Text,
    tip: Text,
    /// Con el nombre escrito al lado del icono.
    wide: bool,
}

const fn icon_button(id: usize, glyph: &'static str, name: Text, tip: Text) -> Button {
    Button { id, glyph, name, tip, wide: false }
}

const BUTTONS: [Button; 22] = [
    icon_button(BACK, "\u{E72B}", Text("Atrás", "Back"), Text("Atrás (Alt+Izquierda)", "Back (Alt+Left)")),
    icon_button(FORWARD, "\u{E72A}", Text("Adelante", "Forward"), Text("Adelante (Alt+Derecha)", "Forward (Alt+Right)")),
    icon_button(UP, "\u{E74A}", Text("Subir", "Up"), Text("Subir una carpeta (Alt+Arriba)", "Up one folder (Alt+Up)")),
    icon_button(REFRESH, "\u{E72C}", Text("Actualizar", "Refresh"), Text("Actualizar (F5)", "Refresh (F5)")),
    Button { id: NEW_FOLDER, glyph: "\u{E8F4}", name: Text("Nueva carpeta", "New folder"), tip: Text("Nueva carpeta (Ctrl+Mayús+N)", "New folder (Ctrl+Shift+N)"), wide: true },
    icon_button(CUT, "\u{E8C6}", Text("Cortar", "Cut"), Text("Cortar (Ctrl+X)", "Cut (Ctrl+X)")),
    icon_button(COPY, "\u{E8C8}", Text("Copiar", "Copy"), Text("Copiar (Ctrl+C)", "Copy (Ctrl+C)")),
    icon_button(PASTE, "\u{E77F}", Text("Pegar", "Paste"), Text("Pegar (Ctrl+V)", "Paste (Ctrl+V)")),
    icon_button(RENAME, "\u{E8AC}", Text("Cambiar nombre", "Rename"), Text("Cambiar nombre (F2)", "Rename (F2)")),
    icon_button(DELETE, "\u{E74D}", Text("Eliminar", "Delete"), Text("Eliminar (Supr)", "Delete (Del)")),
    icon_button(THUMBS, "\u{E8A9}", Text("Miniaturas", "Thumbnails"), Text("Miniaturas o lista (Ctrl+Mayús+2 y Ctrl+Mayús+6)", "Thumbnails or list (Ctrl+Shift+2 and Ctrl+Shift+6)")),
    icon_button(PANEL, "\u{E89F}", Text("Vista previa", "Preview"), Text("Panel de vista previa (Alt+P). Espacio: verlo en grande", "Preview panel (Alt+P). Space: large view")),
    icon_button(SPLIT, "\u{E89A}", Text("Dos carpetas", "Two folders"), Text("Dos carpetas lado a lado (Alt+S). F6 cambia de lado", "Two folders side by side (Alt+S). F6 switches sides")),
    icon_button(NEW_TAB, "\u{E710}", Text("Nueva pestaña", "New tab"), Text("Nueva pestaña (Ctrl+T)", "New tab (Ctrl+T)")),
    icon_button(SETTINGS, "\u{E713}", Text("Ajustes", "Settings"), Text("Ajustes (Ctrl+,)", "Settings (Ctrl+,)")),
    Button { id: EVERYWHERE, glyph: "\u{E721}", name: Text("Buscar en todos los discos", "Search all drives"), tip: Text("Pide permiso de administrador para leer los nombres", "Asks for administrator permission to read the names"), wide: true },
    Button { id: UPDATE, glyph: "\u{E896}", name: Text("Actualizar Rastro", "Update Rastro"), tip: Text("Descarga la versión nueva y vuelve a abrir esta carpeta", "Downloads the new version and reopens this folder"), wide: true },
    Button { id: NOW, glyph: "", name: Text("Actualizar ahora", "Update now"), tip: Text("Descarga la versión nueva y vuelve a abrir esta carpeta", "Downloads the new version and reopens this folder"), wide: true },
    Button { id: LATER, glyph: "", name: Text("Más tarde", "Later"), tip: Text("Vuelve a avisar mañana", "Reminds you again tomorrow"), wide: true },
    icon_button(FILTER, "\u{E71C}", Text("Filtros", "Filters"), Text("Buscar por tipo, tamaño o fecha", "Search by type, size or date")),
    Button { id: RESTORE, glyph: "\u{E7A7}", name: Text("Restaurar", "Restore"), tip: Text("Devuelve lo elegido a la carpeta en la que estaba", "Puts what you selected back in the folder it was in"), wide: true },
    Button { id: EMPTY_BIN, glyph: "\u{E74D}", name: Text("Vaciar papelera", "Empty bin"), tip: Text("Elimina para siempre todo lo que hay en la papelera", "Deletes everything in the Recycle Bin forever"), wide: true },
];

/// El aviso de versión nueva, sobre la esquina de la lista.
#[derive(Clone, Copy, PartialEq)]
enum Notice {
    Offer,
    Working,
    Failed(&'static str),
    /// No es una versión: Windows no deja entrar en una carpeta.
    Locked,
}

struct Column {
    key: Key,
    title: Text,
    width: i32,
    right: bool,
}

const fn column(key: Key, title: Text, width: i32, right: bool) -> Column {
    Column { key, title, width, right }
}

/// Tipos de lista, cada uno con sus columnas y su orden.
const KINDS: usize = 6;
/// Columnas de una carpeta, de una búsqueda, de "Este equipo", del espacio, de los duplicados y de la papelera.
const COLUMNS: [&[Column]; KINDS] = [
    &[
        column(Key::Name, Text("Nombre", "Name"), 360, false),
        column(Key::Modified, Text("Fecha de modificación", "Date modified"), 150, false),
        column(Key::Kind, Text("Tipo", "Type"), 190, false),
        column(Key::Size, Text("Tamaño", "Size"), 100, true),
    ],
    &[
        column(Key::Name, Text("Nombre", "Name"), 270, false),
        column(Key::Folder, Text("Carpeta", "Folder"), 270, false),
        column(Key::Modified, Text("Fecha de modificación", "Date modified"), 140, false),
        column(Key::Size, Text("Tamaño", "Size"), 90, true),
    ],
    &[
        column(Key::Name, Text("Nombre", "Name"), 360, false),
        column(Key::Size, Text("Tamaño total", "Total size"), 130, true),
        column(Key::Free, Text("Espacio disponible", "Free space"), 150, true),
    ],
    &[
        column(Key::Name, Text("Nombre", "Name"), 360, false),
        column(Key::Weight, Text("Tamaño", "Size"), 110, true),
        column(Key::Share, Text("Parte del total", "Share of total"), 220, false),
        column(Key::Modified, Text("Fecha de modificación", "Date modified"), 150, false),
    ],
    &[
        column(Key::Name, Text("Nombre", "Name"), 270, false),
        column(Key::Group, Text("Grupo", "Group"), 70, true),
        column(Key::Folder, Text("Carpeta", "Folder"), 300, false),
        column(Key::Size, Text("Tamaño", "Size"), 90, true),
        column(Key::Modified, Text("Fecha de modificación", "Date modified"), 140, false),
    ],
    &[
        column(Key::Name, Text("Nombre", "Name"), 300, false),
        column(Key::Folder, Text("Dónde estaba", "Original location"), 300, false),
        column(Key::Modified, Text("Fecha de eliminación", "Date deleted"), 150, false),
        column(Key::Size, Text("Tamaño", "Size"), 100, true),
        column(Key::Kind, Text("Tipo", "Type"), 170, false),
    ],
];

fn layout_of(place: &Place) -> usize {
    match place {
        Place::Folder(_) => 0,
        Place::Search { folder, .. } if folder::is_bin(folder) => 5,
        Place::Search { .. } => 1,
        Place::Computer => 2,
        Place::Sizes(_) => 3,
        Place::Twins(_) => 4,
        Place::Bin => 5,
    }
}

struct Node {
    path: String,
    label: String,
    item: HTREEITEM,
    parent: Option<usize>,
    loaded: bool,
    /// Fijada por la persona.
    pinned: bool,
}

struct Fonts {
    text: HFONT,
    glyph: HFONT,
    small: HFONT,
}

struct Areas {
    all: RECT,
    address: RECT,
    search: RECT,
    /// Donde acaban las barras y empieza el contenido.
    top: i32,
    foot: i32,
    side: i32,
    /// Ancho del panel de vista previa.
    panel: i32,
    /// Entre las dos carpetas; 0 si solo hay una.
    middle: i32,
}

impl Areas {
    fn left(&self) -> i32 {
        if self.side > 0 { self.side + 1 } else { 0 }
    }
}

/// Bordes que se pueden arrastrar.
#[derive(Clone, Copy, PartialEq)]
enum Edge {
    Panel,
    Middle,
}

/// Ruta, fecha y tamaño: si algo cambia, se vuelve a leer.
type Viewed = (String, Option<u64>, Option<u64>);

/// Lo que tarda un visor en soltar su archivo.
const LET_GO: std::time::Duration = std::time::Duration::from_millis(300);

/// Una ruta es una de esas, o está dentro de una.
/// Lo que no se puede hacer donde se ha entrado como administrador: solo se mira y se copia.
fn needs_more(command: usize) -> bool {
    matches!(command, NEW_FOLDER | PASTE | CUT | DELETE | DELETE_FOREVER | RENAME | RENAME_MANY | MOVE_ACROSS | PACK | UNPACK | UNPACK_TO | MAKE_ISO | MOUNT | UNMOUNT | SIZES | TWINS | TERMINAL | PROPERTIES)
}

/// El disco de Windows, donde están los programas y los temporales.
fn is_system(drive: &str) -> bool {
    std::env::var("SystemDrive").is_ok_and(|d| drive.trim_end_matches('\\').eq_ignore_ascii_case(&d))
}

/// Lo que tiene sentido con cosas ya borradas. Para sacarlas está «Restaurar».
fn in_bin_too(command: usize) -> bool {
    matches!(command, BACK | FORWARD | UP | REFRESH | DELETE | DELETE_FOREVER | THUMBS | PANEL | SPLIT | NEW_TAB | CLOSE_TAB | SETTINGS | EVERYWHERE | UPDATE | CHECK_UPDATE | NOW | LATER | FILTER | RESTORE | EMPTY_BIN | ORIGIN | OPEN | UNDO | CLEAN | PROGRAMS)
}

/// Sin nada elegido ni recorrido no se pueden usar: nacen apagados, que apagarlos después cuesta más.
fn resting(command: usize) -> u32 {
    if matches!(command, BACK | FORWARD | CUT | COPY | RENAME | DELETE | UNDO | RESTORE) { WS_DISABLED } else { 0 }
}

fn can_paste() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_HDROP) != 0 || IsClipboardFormatAvailable(RegisterClipboardFormatW(w!("FileGroupDescriptorW"))) != 0 }
}

/// Las entradas que tocan, sin rayas al principio, al final ni seguidas.
pub fn tidy<'a>(entries: &[(bool, usize, &'a str)]) -> Vec<(usize, &'a str)> {
    let mut out: Vec<(usize, &str)> = Vec::new();
    for &(_, id, text) in entries.iter().filter(|e| e.0) {
        if id != 0 || out.last().is_some_and(|e| e.0 != 0) {
            out.push((id, text));
        }
    }
    if out.last().is_some_and(|e| e.0 == 0) {
        out.pop();
    }
    out
}

fn only_look() -> &'static str {
    t!("Aquí has entrado como administrador: solo puedes mirar y copiar", "You're here as an administrator: you can only look and copy")
}

fn within(path: &str, folders: &[String]) -> bool {
    let path = path.to_lowercase();
    folders.iter().any(|f| path.strip_prefix(f.to_lowercase().trim_end_matches('\\')).is_some_and(|rest| rest.is_empty() || rest.starts_with('\\')))
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum View {
    List,
    Thumbs,
    /// Los discos, cada uno con su barra.
    Tiles,
}

/// Una lista de archivos con todo lo suyo. Hay dos: la segunda solo se ve al partir la ventana.
struct Pane {
    list: HWND,
    header: HWND,
    /// En miniaturas, donde se pueda elegir.
    as_thumbs: Cell<bool>,
    /// Cómo se está dibujando.
    view: Cell<View>,
    rows: RefCell<Vec<Row>>,
    total: Cell<usize>,
    history: RefCell<History>,
    sorts: Cell<[(Key, bool); KINDS]>,
    columns: Cell<Option<usize>>,
    note: RefCell<String>,
    count_text: RefCell<String>,
    turn: Cell<u64>,
    loading: Cell<bool>,
    /// Hubo cambios mientras no se podía releer.
    dirty: Cell<bool>,
    /// A dónde va, mientras no ha llegado.
    heading: RefCell<Option<Place>>,
    /// Qué se está abriendo y si ya se avisó de que tarda.
    opening: RefCell<String>,
    slow: Cell<bool>,
    watch: RefCell<Option<Watch>>,
    watched: Cell<u64>,
    next_watch: RefCell<Option<Watch>>,
    /// Medición en segundo plano del tamaño de las carpetas visibles.
    size_watch: RefCell<Option<Watch>>,
}

const SORTS: [(Key, bool); KINDS] = [(Key::Name, false), (Key::Relevance, false), (Key::Name, false), (Key::Weight, true), (Key::Group, false), (Key::Modified, true)];

impl Pane {
    fn new(list: HWND) -> Pane {
        Pane {
            list,
            header: unsafe { SendMessageW(list, LVM_GETHEADER, 0, 0) } as HWND,
            as_thumbs: Cell::new(false),
            view: Cell::new(View::List),
            rows: RefCell::default(),
            total: Cell::new(0),
            history: RefCell::new(History::new()),
            sorts: Cell::new(SORTS),
            columns: Cell::new(None),
            note: RefCell::default(),
            count_text: RefCell::default(),
            turn: Cell::new(0),
            loading: Cell::new(false),
            dirty: Cell::new(false),
            heading: RefCell::default(),
            opening: RefCell::default(),
            slow: Cell::new(false),
            watch: RefCell::default(),
            watched: Cell::new(0),
            next_watch: RefCell::default(),
            size_watch: RefCell::default(),
        }
    }

    /// En la papelera, o buscando en ella.
    fn in_bin(&self) -> bool {
        folder::is_bin(self.history.borrow().now.folder())
    }
}

/// Lo que se guarda de una lista mientras se mira otra pestaña.
struct Kept {
    history: History,
    heading: Option<Place>,
    rows: Vec<Row>,
    total: usize,
    sorts: [(Key, bool); KINDS],
    as_thumbs: bool,
    selection: (HashSet<String>, Option<String>, usize),
    top: usize,
}

impl Kept {
    /// Una lista que aún no se ha leído: se lee al mirarla.
    fn waiting(folder: &str) -> Kept {
        Kept {
            history: History::new(),
            heading: Some(Place::of(folder)),
            rows: vec![],
            total: 0,
            sorts: SORTS,
            as_thumbs: settings::thumbs(),
            selection: (HashSet::new(), None, 0),
            top: 0,
        }
    }

    fn place(&self) -> &Place {
        self.heading.as_ref().unwrap_or(&self.history.now)
    }
}

/// Lo que se recuerda de una pestaña al actualizar Rastro.
#[derive(Clone, PartialEq, Debug)]
struct Visit {
    folders: [String; 2],
    split: bool,
    front: usize,
}

/// Una línea por pestaña: si es la que se veía, si estaba partida, qué lado mandaba y las dos carpetas.
fn write_session(visits: &[Visit], active: usize) -> String {
    let line = |(i, v): (usize, &Visit)| format!("{}|{}|{}|{}|{}\n", (i == active) as u8, v.split as u8, v.front, v.folders[0], v.folders[1]);
    visits.iter().enumerate().map(line).collect()
}

fn read_session(text: &str) -> (Vec<Visit>, usize) {
    let (mut visits, mut active) = (Vec::new(), 0);
    for line in text.lines().take(100) {
        let [now, split, front, left, right] = line.split('|').collect::<Vec<_>>()[..] else { continue };
        if now == "1" {
            active = visits.len();
        }
        visits.push(Visit { folders: [left.into(), right.into()], split: split == "1", front: (front == "1") as usize });
    }
    (visits, active)
}

struct Tab {
    title: String,
    /// Vacío en la que se está viendo.
    kept: [Option<Kept>; 2],
    split: bool,
    front: usize,
}

struct Ui {
    window: HWND,
    address: HWND,
    search: HWND,
    panes: [OnceCell<Pane>; 2],
    /// La que manda: a ella van el teclado, los botones y la barra de dirección.
    front: Cell<usize>,
    /// De la que se está hablando. Solo es otra mientras se atiende un aviso suyo.
    at: Cell<usize>,
    split: Cell<bool>,
    /// Qué parte se lleva la izquierda, en milésimas.
    share: Cell<i32>,
    turns: Cell<u64>,
    tabs: RefCell<Vec<Tab>>,
    tab: Cell<usize>,
    /// Cada pestaña dibujada y su X.
    tab_areas: RefCell<Vec<(RECT, RECT)>>,
    hot_tab: Cell<Option<(usize, bool)>>,
    /// Los discos, en una lista corriente en vez de con sus barras.
    plain_drives: Cell<bool>,
    /// La barra tiene ahora los botones de la papelera.
    bin_bar: Cell<bool>,
    /// Alto de las pestañas la última vez que se colocó todo.
    strip_was: Cell<i32>,
    /// La carpeta sobre la que se está arrastrando algo: lista y fila.
    drop_row: Cell<Option<(usize, usize)>>,
    /// El arrastre va con el botón derecho.
    drop_right: Cell<bool>,
    /// De qué carpeta sale lo que se arrastra desde aquí.
    drag_from: RefCell<Option<String>>,
    tree: HWND,
    buttons: Vec<HWND>,
    card: HWND,
    app: &'static App,
    events: Receiver<Event>,
    searcher: OnceCell<Sender<Query>>,
    icon_reader: OnceCell<Sender<String>>,
    thumb_reader: OnceCell<Sender<(ThumbKey, i32)>>,

    preview: Preview,
    settling: Cell<u8>,
    count_pending: Cell<bool>,
    /// Panel lateral y vista grande: qué está abierto.
    panel: Cell<bool>,
    /// Ancho elegido para el panel, sin escalar. `None`: el de siempre.
    panel_width: Cell<Option<i32>>,
    /// Mientras se arrastra un borde: cuál y a qué distancia de la línea se agarró.
    dragging: Cell<Option<(Edge, i32)>>,
    large: Cell<bool>,
    /// Dónde se abrió solo el panel, y dónde se cerró a mano.
    auto: RefCell<Option<Place>>,
    dismissed: RefCell<Option<Place>>,
    /// Lo que quedó elegido solo al llegar a una carpeta, hasta que se elige otra cosa.
    arrived: RefCell<Option<String>>,
    /// Lo que se está viendo.
    viewed: RefCell<Option<Viewed>>,
    viewed_row: Cell<usize>,
    /// Las canciones de la carpeta de la que suena, para seguir con la siguiente.
    songs: RefCell<Vec<Row>>,
    /// `None` mientras se leen.
    /// Con el turno en que se dibujó por última vez.
    thumbs: RefCell<HashMap<ThumbKey, (Option<Bitmap>, u32)>>,
    thumb_turn: Cell<u32>,
    blank: Cell<HIMAGELIST>,
    /// Borrado que espera a que un visor suelte el archivo.
    deleting: RefCell<Option<(Vec<String>, bool)>>,
    typed_at: Cell<u32>,

    widths: RefCell<[Vec<i32>; KINDS]>,
    crumbs: RefCell<Vec<(RECT, String)>>,
    hot_crumb: Cell<Option<usize>>,
    /// El texto lo cambia el programa, no la persona.
    quiet: Cell<bool>,

    renaming: RefCell<Option<Row>>,
    tasks: RefCell<Vec<(Row, String)>>,
    /// Lo último que se puede deshacer, al final.
    undo: RefCell<Vec<Undo>>,
    /// Lo último que se supo del índice.
    phase: Cell<Phase>,
    name_next: Cell<bool>,
    cut: RefCell<(u32, HashSet<String>)>,
    last_focus: Cell<HWND>,
    /// El recuadro para elegir varios, y lo que había al pulsar.
    press: RefCell<Option<sweep::Press>>,
    sweep: RefCell<Option<sweep::Sweep>>,
    /// Versión nueva disponible, y si ya se está descargando.
    newer: RefCell<Option<String>>,
    updating: Cell<bool>,
    notice: Cell<Option<Notice>>,
    /// La ventanita con la ayuda de cada botón.
    tip: Cell<HWND>,
    /// La carpeta en la que no dejan entrar, en qué lista, y el aviso que había antes.
    locked: RefCell<Option<(usize, String, Option<Notice>)>>,

    nodes: RefCell<Vec<Option<Node>>>,
    computer: Cell<usize>,

    kinds: RefCell<HashMap<String, (i32, String)>>,
    /// Iconos propios de cada archivo. `None` mientras se leen.
    own_icons: RefCell<HashMap<String, Option<i32>>>,
    images: Cell<HIMAGELIST>,
    /// La de Windows de donde salen: la pequeña o, si no llega al tamaño, la grande.
    system_images: Cell<HIMAGELIST>,
    image_of: RefCell<HashMap<i32, i32>>,

    fonts: Cell<Option<&'static Fonts>>,
    field: Cell<HBRUSH>,
    /// La dirección ya ofrece carpetas al escribir.
    suggests: Cell<bool>,
    theme: Cell<Theme>,
    dpi: Cell<u32>,
    /// Lo que ha pedido quien despertó a la ventana que esperaba.
    asked: RefCell<Option<standby::Ask>>,
}

/// Casi todo el código habla de «la lista»: es la de `at`.
impl std::ops::Deref for Ui {
    type Target = Pane;
    fn deref(&self) -> &Pane {
        self.pane(self.at.get())
    }
}

thread_local!(static UI: OnceCell<&'static Ui> = const { OnceCell::new() });

fn ui() -> Option<&'static Ui> {
    UI.with(|u| u.get().copied())
}

fn pressed(key: u16) -> bool {
    unsafe { GetKeyState(key as i32) < 0 }
}

/// Sin carpeta, abre «Este equipo». Con `resume`, las pestañas que había al actualizarse.
pub fn run(start: Option<&str>, choose: Option<&str>, resume: bool) {
    // Si hay una esperando, ya está todo hecho. Tras actualizar no: sería de la versión anterior.
    if !resume && standby::hand(start, choose) {
        return;
    }
    unsafe {
        let home = prepare();
        if let Some(Place::Folder(path)) = start.filter(|p| !p.is_empty()).map(|p| Place::of(&folder::typed_path(p))) {
            folder::read_ahead(path);
        }
        let session = if resume { settings::take_session() } else { String::new() };
        let (visits, active) = read_session(&session);
        if let Some(visit) = visits.get(active)
            && let Place::Folder(path) = Place::of(&visit.folders[visit.front])
        {
            folder::read_ahead(path);
        }
        let place = match start {
            None | Some("") => Place::Computer,
            Some(p) => Place::of(&folder::typed_path(p)),
        };
        create(home, w!("Rastro")).show_first(place, choose.map(str::to_owned), &session, None);
        pump();
    }
}

/// Lo mismo que `run`, pero sin enseñar nada hasta que alguien pida una carpeta.
pub fn wait() {
    if !standby::claim() {
        return;
    }
    unsafe {
        // Con su título desde que existe: quien abra Rastro mientras se termina la espera, en vez de hacer otra a la vez.
        let ui = create(prepare(), wide(standby::TITLE).as_ptr());
        PostMessageW(ui.window, WM_READY, 0, 0);
        pump();
    }
}

/// Lo que hace falta antes de crear la ventana.
unsafe fn prepare() -> Receiver<Known> {
    shell::start();
    // Mientras se crea la ventana: los iconos de Windows y la carpeta tardan más que ella.
    thread::spawn(warm_icons);
    let home = known_ahead();
    style::allow_dark_menus();
    let controls = INITCOMMONCONTROLSEX {
        dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_LISTVIEW_CLASSES | ICC_TREEVIEW_CLASSES | ICC_BAR_CLASSES | ICC_STANDARD_CLASSES,
    };
    unsafe { InitCommonControlsEx(&controls) };
    home
}

unsafe fn pump() {
    unsafe {
        let mut message: MSG = zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            if !settings::takes(&message) && !rename::takes(&message) && !disk::takes(&message) && !chores::takes(&message) && !picker::takes(&message) && !ui().is_some_and(|ui| ui.key(&message)) {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        shell::finish();
    }
}

/// La ventana con todo dentro, todavía sin enseñar.
unsafe fn create(home: Receiver<Known>, title: PCWSTR) -> &'static Ui {
    unsafe {
        let instance = GetModuleHandleW(null());
        let name = wide(CLASS);
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hIcon: LoadIconW(instance, 1 as _),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: name.as_ptr(),
            ..zeroed()
        };
        RegisterClassExW(&class);
        let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
        let window =
            CreateWindowExW(0, class.lpszClassName, title, style, CW_USEDEFAULT, CW_USEDEFAULT, 1120, 700, null_mut(), null_mut(), instance, null());
        assert!(!window.is_null(), "no se pudo crear la ventana");
        let dpi = GetDpiForWindow(window);
        // Con su tamaño desde el principio, lo de dentro se coloca una sola vez.
        if dpi != 96 {
            let mut r: RECT = zeroed();
            GetWindowRect(window, &mut r);
            SetWindowPos(window, null_mut(), r.left, r.top, 1120 * dpi as i32 / 96, 700 * dpi as i32 / 96, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        let child = |class: PCWSTR, text: &str, style: u32, id: usize| {
            CreateWindowExW(0, class, wide(text).as_ptr(), WS_CHILD | WS_TABSTOP | style, 0, 0, 0, 0, window, id as HMENU, instance, null())
        };
        // El orden de creación es el de la tecla Tab.
        let mut buttons: Vec<HWND> = BUTTONS[..4].iter().map(|b| child(w!("BUTTON"), &b.name, WS_VISIBLE | resting(b.id), b.id)).collect();
        let address = child(w!("EDIT"), "", ES_AUTOHSCROLL as u32, ID_ADDRESS);
        let search = child(w!("EDIT"), "", WS_VISIBLE | ES_AUTOHSCROLL as u32, ID_SEARCH);
        buttons.extend(BUTTONS[4..].iter().map(|b| child(w!("BUTTON"), &b.name, if b.id >= EVERYWHERE && b.id != FILTER { 0 } else { WS_VISIBLE } | resting(b.id), b.id)));
        let tree_style = TVS_HASBUTTONS | TVS_LINESATROOT | TVS_SHOWSELALWAYS | TVS_FULLROWSELECT | TVS_NONEVENHEIGHT | TVS_DISABLEDRAGDROP | TVS_NOHSCROLL;
        let tree = child(WC_TREEVIEWW, t!("Panel de navegación", "Navigation pane"), WS_VISIBLE | WS_CLIPSIBLINGS | tree_style, ID_TREE);
        let list_style = LVS_REPORT | LVS_OWNERDATA | LVS_EDITLABELS | LVS_SHOWSELALWAYS | LVS_SHAREIMAGELISTS;
        let list = child(WC_LISTVIEWW, t!("Archivos", "Files"), WS_VISIBLE | WS_CLIPSIBLINGS | list_style, ID_LIST);

        let card = child(w!("STATIC"), "", WS_CLIPSIBLINGS, 0);
        SetWindowLongPtrW(card, GWL_STYLE, GetWindowLongPtrW(card, GWL_STYLE) & !(WS_TABSTOP as isize));

        let extended = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_HEADERDRAGDROP | LVS_EX_LABELTIP;
        SendMessageW(list, LVM_SETEXTENDEDLISTVIEWSTYLE, extended as usize, extended as isize);
        SendMessageW(list, LVM_SETCALLBACKMASK, LVIS_CUT as usize, 0);
        let extended = TVS_EX_DOUBLEBUFFER | TVS_EX_FADEINOUTEXPANDOS | TVS_EX_AUTOHSCROLL;
        SendMessageW(tree, TVM_SETEXTENDEDSTYLE, extended as usize, extended as isize);
        let target = window as isize;
        let (send, events) = channel();
        let app = App::new(move |event| {
            // El mensaje es solo el timbre: así ningún otro programa puede colar un puntero.
            if send.send(event).is_ok() {
                PostMessageW(target as HWND, WM_EVENT, 0, 0);
            }
        });
        let ui: &'static Ui = Box::leak(Box::new(Ui {
            window,
            address,
            search,
            panes: [OnceCell::from(Pane::new(list)), OnceCell::new()],
            front: Cell::new(0),
            at: Cell::new(0),
            split: Cell::new(false),
            share: Cell::new(500),
            turns: Cell::new(0),
            tabs: RefCell::new(vec![Tab { title: String::new(), kept: [None, None], split: false, front: 0 }]),
            tab: Cell::new(0),
            tab_areas: RefCell::default(),
            hot_tab: Cell::new(None),
            plain_drives: Cell::new(false),
            bin_bar: Cell::new(false),
            strip_was: Cell::new(0),
            drop_row: Cell::new(None),
            drop_right: Cell::new(false),
            drag_from: RefCell::default(),
            tree,
            buttons,
            card,
            app,
            events,
            searcher: OnceCell::new(),
            icon_reader: OnceCell::new(),
            thumb_reader: OnceCell::new(),
            preview: Preview::new(),
            settling: Cell::new(0),
            count_pending: Cell::new(false),
            panel: Cell::new(settings::panel()),
            panel_width: Cell::new(settings::panel_width()),
            dragging: Cell::new(None),
            large: Cell::new(false),
            auto: RefCell::default(),
            dismissed: RefCell::default(),
            arrived: RefCell::default(),
            viewed: RefCell::default(),
            viewed_row: Cell::new(0),
            songs: RefCell::default(),
            thumbs: RefCell::default(),
            thumb_turn: Cell::default(),
            blank: Cell::new(0),
            deleting: RefCell::default(),
            typed_at: Cell::new(0),
            widths: RefCell::new(COLUMNS.map(|c| c.iter().map(|c| c.width).collect())),
            crumbs: RefCell::default(),
            hot_crumb: Cell::new(None),
            quiet: Cell::new(false),
            renaming: RefCell::default(),
            tasks: RefCell::default(),
            undo: RefCell::default(),
            phase: Cell::new(Phase::Idle),
            press: RefCell::default(),
            sweep: RefCell::default(),
            name_next: Cell::new(false),
            cut: RefCell::default(),
            last_focus: Cell::new(list),
            newer: RefCell::default(),
            updating: Cell::new(false),
            notice: Cell::new(None),
            tip: Cell::new(null_mut()),
            locked: RefCell::default(),
            nodes: RefCell::default(),
            computer: Cell::new(0),
            kinds: RefCell::default(),
            own_icons: RefCell::default(),
            images: Cell::new(0),
            system_images: Cell::new(0),
            image_of: RefCell::default(),
            fonts: Cell::new(None),
            field: Cell::new(null_mut()),
            suggests: Cell::new(false),
            theme: Cell::new(style::theme()),
            dpi: Cell::new(dpi),
            asked: RefCell::default(),
        }));
        UI.with(|u| u.set(ui).ok().unwrap());

        SetWindowSubclass(list, Some(list_procedure), 1, 0);
        SetWindowSubclass(card, Some(card_procedure), 1, 0);
        ui.apply_theme_now(false);
        ui.apply_dpi();
        ui.fill_tree(&home);
        ui.update_buttons();
        if settings::thumbs() {
            ui.each(|| ui.as_thumbs.set(true));
        }
        ui
    }
}

// Dos listas en una ventana.
impl Ui {
    /// Pone la carpeta y enseña la ventana. `woken` es cómo la quiere quien despertó a la que esperaba.
    fn show_first(&self, start: Place, choose: Option<String>, session: &str, woken: Option<i32>) {
        let window = self.window;
        match read_session(session) {
            (visits, _) if visits.is_empty() => self.navigate(start, Move::New, choose),
            (visits, active) => self.resume(visits, active),
        }
        unsafe {
            // La lista suele estar ya: así lo primero que se ve es la carpeta, y no una ventana vacía.
            self.wait_list();
            // La animación de Windows al abrir son un cuarto de segundo. Taparla hasta que esté dibujada también la
            // evita, pero sin tarjeta gráfica cuesta hasta 70 ms.
            self.animate(false);
            // Pasar a ser la activa tarda, y puede esperar a que se vea.
            let later = woken == Some(SW_SHOWNORMAL);
            let how = if later { SW_SHOWNA } else { woken.unwrap_or(SW_SHOWNORMAL) };
            ShowWindow(window, how);
            // Con Win+E, Windows pide que la primera orden de mostrarse no valga.
            let again = IsWindowVisible(window) == 0;
            if again {
                ShowWindow(window, how);
            }
            self.wait_list();
            if !later {
                SetFocus(self.list);
            }
            // Dibujada ya: si no, antes del primer dibujado se atendería todo lo que va llegando.
            RedrawWindow(window, null(), null_mut(), RDW_UPDATENOW | RDW_ALLCHILDREN);
            self.animate(true);
            if again || later || woken == Some(SW_SHOWMAXIMIZED) {
                SetForegroundWindow(window);
                SetFocus(self.list);
            }
            SetTimer(window, TIMER_SETTLE, 30, None);
        }
    }

    /// Si Windows anima la ventana al abrirla, minimizarla o cerrarla.
    fn animate(&self, on: bool) {
        let off = !on as i32;
        unsafe { DwmSetWindowAttribute(self.window, DWMWA_TRANSITIONS_FORCEDISABLED as u32, (&raw const off).cast(), size_of::<i32>() as u32) };
    }

    /// Lo que hará falta al enseñarse, de uno en uno: entre medias puede llegar el recado.
    fn get_ready(&self, step: usize) {
        if self.asked.borrow().is_some() || !standby::is_waiting() {
            return;
        }
        let Some(kind) = COMMON.get(step) else { return };
        self.image(self.kind_of(kind).0);
        unsafe { PostMessageW(self.window, WM_READY, step + 1, 0) };
    }

    /// La que esperaba pasa a ser una ventana como las demás.
    fn wake(&self) {
        let Some(ask) = self.asked.borrow_mut().take() else { return };
        standby::release();
        unsafe { SetWindowTextW(self.window, w!("Rastro")) };
        // Pueden haber cambiado mientras esperaba.
        self.each(|| self.as_thumbs.set(settings::thumbs()));
        let panel = (settings::panel(), settings::panel_width());
        if (self.panel.replace(panel.0), self.panel_width.replace(panel.1)) != panel {
            self.layout();
        }
        let place = match ask.start.as_deref() {
            None | Some("") => Place::Computer,
            Some(p) => Place::of(&folder::typed_path(p)),
        };
        self.show_first(place, ask.choose, "", Some(ask.show));
    }

    /// Hace algo como si solo existiera esa lista.
    fn within<R>(&self, pane: usize, act: impl FnOnce() -> R) -> R {
        let (old, front) = (self.at.replace(pane), self.front.get());
        let result = act();
        // Si mientras tanto ha pasado a mandar otra, se queda esa.
        self.at.set(if old == front { self.front.get() } else { old });
        result
    }

    fn pane(&self, index: usize) -> &Pane {
        if index == 1 {
            self.ensure_second()
        } else {
            self.panes[0].get().unwrap()
        }
    }

    fn made_panes(&self) -> impl Iterator<Item = (usize, &Pane)> {
        self.panes.iter().enumerate().filter_map(|(i, p)| p.get().map(|p| (i, p)))
    }

    /// La segunda lista solo se crea la primera vez que se parte la ventana.
    fn ensure_second(&self) -> &Pane {
        if let Some(pane) = self.panes[1].get() {
            return pane;
        }
        let pane = unsafe {
            let instance = GetModuleHandleW(null());
            let list_style = LVS_REPORT | LVS_OWNERDATA | LVS_EDITLABELS | LVS_SHOWSELALWAYS | LVS_SHAREIMAGELISTS;
            let second = CreateWindowExW(
                0,
                WC_LISTVIEWW,
                wide(t!("Archivos del otro lado", "Files on the other side")).as_ptr(),
                WS_CHILD | WS_TABSTOP | WS_CLIPSIBLINGS | list_style,
                0,
                0,
                0,
                0,
                self.window,
                ID_SECOND as HMENU,
                instance,
                null(),
            );
            assert!(!second.is_null(), "no se pudo crear la segunda lista");
            // Mismo orden de tabulación que si se hubiera creado al arrancar.
            SetWindowPos(second, self.panes[0].get().unwrap().list, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            let extended = LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER | LVS_EX_HEADERDRAGDROP | LVS_EX_LABELTIP;
            SendMessageW(second, LVM_SETEXTENDEDLISTVIEWSTYLE, extended as usize, extended as isize);
            SendMessageW(second, LVM_SETCALLBACKMASK, LVIS_CUT as usize, 0);
            SetWindowSubclass(second, Some(list_procedure), 1, 1);
            let pane = Pane::new(second);
            pane.as_thumbs.set(settings::thumbs());
            let theme = self.theme.get();
            style::dress(pane.list, theme.dark, (w!("DarkMode_Explorer"), w!("Explorer")));
            style::dress(pane.header, theme.dark, (w!("DarkMode_ItemsView"), w!("ItemsView")));
            SendMessageW(pane.list, LVM_SETBKCOLOR, 0, theme.content as isize);
            SendMessageW(pane.list, LVM_SETTEXTBKCOLOR, 0, CLR_NONE as isize);
            SendMessageW(pane.list, LVM_SETTEXTCOLOR, 0, theme.text as isize);
            if let Some(fonts) = self.fonts.get() {
                SendMessageW(pane.list, WM_SETFONT, fonts.text as usize, 1);
            }
            let images = self.images.get();
            if images != 0 {
                SendMessageW(pane.list, LVM_SETIMAGELIST, LVSIL_SMALL as usize, images);
            }
            let blank = self.blank.get();
            if blank != 0 {
                SendMessageW(pane.list, LVM_SETIMAGELIST, LVSIL_NORMAL as usize, blank);
            }
            SendMessageW(pane.list, LVM_SETICONSPACING, 0, (self.px(THUMB + 46) << 16 | self.px(THUMB + 32)) as isize);
            drop::accept(pane.list as isize, 1);
            pane
        };
        let _ = self.panes[1].set(pane);
        self.within(1, || self.set_tile_size());
        self.panes[1].get().unwrap()
    }

    fn each(&self, act: impl Fn()) {
        for pane in 0..2 {
            if self.panes[pane].get().is_some() {
                self.within(pane, &act);
            }
        }
    }

    /// La carpeta suele estar ya leída: un momento de espera y la ventana sale llena, en vez de vacía y repintada.
    fn wait_list(&self) {
        let end = Instant::now() + Duration::from_millis(60);
        while self.loading.get() && let Ok(event) = self.events.recv_timeout(end.saturating_duration_since(Instant::now())) {
            self.event(event);
        }
    }

    /// Lo que no hace falta para ver la carpeta, cuando ya se ve. Dice si ya está; un disco lento no lo retrasa sin fin.
    fn settle(&self) -> bool {
        self.settling.set(self.settling.get() + 1);
        if self.loading.get() && self.settling.get() < 10 {
            return false;
        }
        unsafe {
            if self.tip.get().is_null() {
                self.tooltips();
            }
            AddClipboardFormatListener(self.window);
        }
        if (self.panel_open() || self.large.get()) && self.preview.start(self.window, self.theme.get(), self.dpi.get()) {
            self.layout();
        }
        drop::accept(self.pane(0).list as isize, 0);
        true
    }

    /// Lo que no es de esta ventana, con ella ya en reposo: antes, le quitaba tiempo a que se viera.
    fn start_chores(&self) {
        standby::prepare();
        thread::spawn(copier::offer_pending);
        // Una copia suelta o en desarrollo no se actualiza sola.
        if install::is_installed_copy() {
            update::start(self.app);
            unsafe { SetTimer(self.window, TIMER_CHECK, CHECK_EVERY, None) };
        } else if install::is_store_copy() {
            thread::spawn(install::settle_store);
        }
    }

    fn pane_of(&self, list: HWND) -> Option<usize> {
        self.made_panes().find(|(_, p)| p.list == list).map(|(i, _)| i)
    }

    fn pane_with(&self, turn: u64) -> Option<usize> {
        self.made_panes().find(|(_, p)| p.turn.get() == turn || p.watched.get() == turn).map(|(i, _)| i)
    }

    /// Lo de fuera de las listas solo cuenta lo que pasa en la que manda.
    fn leads(&self) -> bool {
        self.at.get() == self.front.get()
    }

    fn next_turn(&self) -> u64 {
        self.turns.set(self.turns.get() + 1);
        self.turns.get()
    }

    fn set_front(&self, pane: usize) {
        if self.front.replace(pane) == pane {
            return;
        }
        self.at.set(pane);
        self.show_place();
    }

    /// Pone en la ventana lo que toca de la lista que manda.
    fn show_place(&self) {
        let place = self.now();
        if !standby::is_waiting() {
            unsafe { SetWindowTextW(self.window, wide(&self.title(&place)).as_ptr()) };
        }
        self.name_tab();
        self.set_search_text(&place);
        self.mark_in_tree(&place);
        self.count_text.borrow_mut().clear();
        self.count();
        unsafe { InvalidateRect(self.window, null(), 0) };
    }

    fn show_split(&self, on: bool) {
        if self.split.replace(on) == on {
            return;
        }
        let other = 1 - self.front.get();
        if on {
            let here = Place::of(self.now().folder());
            self.within(other, || {
                self.sorts.set(SORTS);
                self.navigate(here, Move::New, None);
            });
        } else {
            self.within(other, || self.rest());
        }
        self.layout();
        unsafe { SetFocus(self.list) };
    }

    /// Deja de vigilar y de esperar lo que hubiera en marcha.
    fn rest(&self) {
        self.turn.set(self.next_turn());
        self.watched.set(0);
        self.watch.take();
        self.next_watch.take();
        self.size_watch.take();
        self.heading.take();
        self.loading.set(false);
        self.dirty.set(false);
        self.slow.set(false);
        self.note.borrow_mut().clear();
    }
}

// Pestañas.
impl Ui {
    fn strip(&self) -> i32 {
        if self.tabs.borrow().len() > 1 { self.px(38) } else { 0 }
    }

    fn name_tab(&self) {
        let title = self.title(&self.now());
        self.tabs.borrow_mut()[self.tab.get()].title = title;
    }

    fn keep(&self) -> Kept {
        unsafe { SendMessageW(self.list, LVM_CANCELEDITLABEL, 0, 0) };
        let (selection, heading) = (self.selection(), self.heading.take());
        let top = unsafe { SendMessageW(self.list, LVM_GETTOPINDEX, 0, 0) } as usize;
        self.rest();
        let history = self.history.replace(History::new());
        Kept { history, heading, rows: self.rows.take(), total: self.total.get(), sorts: self.sorts.get(), as_thumbs: self.as_thumbs.get(), selection, top }
    }

    fn bring(&self, kept: Kept) {
        let place = kept.history.now.clone();
        *self.history.borrow_mut() = kept.history;
        self.sorts.set(kept.sorts);
        self.total.set(kept.total);
        let count = kept.rows.len();
        *self.rows.borrow_mut() = kept.rows;
        self.as_thumbs.set(kept.as_thumbs);
        self.apply_view();
        self.set_columns(layout_of(&place));
        self.sort_arrows();
        unsafe {
            SendMessageW(self.list, LVM_SETITEMCOUNT, count, 0);
            self.restore(kept.selection, None, false);
            // Bajar del todo y volver deja arriba la misma fila que antes.
            for row in [count.saturating_sub(1), kept.top] {
                SendMessageW(self.list, LVM_ENSUREVISIBLE, row, 0);
            }
            InvalidateRect(self.list, null(), 0);
        }
        if let Some(place) = kept.heading {
            return self.navigate(place, Move::New, None);
        }
        // Un informe se queda como estaba: repetirlo puede llevar minutos.
        if place.is_report() {
            return self.turn.set(self.next_turn());
        }
        if let Place::Folder(path) = &place {
            let turn = self.next_turn();
            self.watched.set(turn);
            *self.watch.borrow_mut() = Some(self.app.watch(turn, path));
        }
        if place == Place::Bin {
            let turn = self.next_turn();
            self.watched.set(turn);
            *self.watch.borrow_mut() = Some(self.app.watch_bin(turn));
        }
        self.navigate(place, Move::Stay, None);
    }

    /// Apunta las pestañas para la versión nueva, que se abre en lugar de esta.
    fn keep_session(&self) {
        let tabs = self.tabs.borrow();
        let here = |pane: usize| self.panes[pane].get().map_or_else(String::new, |p| p.heading.borrow().clone().unwrap_or_else(|| p.history.borrow().now.clone()).folder().to_owned());
        let visits: Vec<Visit> = tabs
            .iter()
            .enumerate()
            .map(|(i, tab)| {
                if i == self.tab.get() {
                    return Visit { folders: [0, 1].map(here), split: self.split.get(), front: self.front.get() };
                }
                let folders = [0, 1].map(|p| tab.kept[p].as_ref().map_or(String::new(), |k| k.place().folder().to_owned()));
                Visit { folders, split: tab.split, front: tab.front }
            })
            .collect();
        settings::keep_session(&write_session(&visits, self.tab.get()));
    }

    /// Vuelve a poner las pestañas que había al actualizarse. Solo se lee la que se ve.
    fn resume(&self, visits: Vec<Visit>, active: usize) {
        *self.tabs.borrow_mut() = visits
            .into_iter()
            .map(|v| Tab {
                title: self.title(&Place::of(&v.folders[v.front])),
                kept: [0, 1].map(|p| (v.split || p == v.front).then(|| Kept::waiting(&v.folders[p]))),
                split: v.split,
                front: v.front,
            })
            .collect();
        self.load_tab(active);
    }

    /// Guarda la pestaña a la vista.
    fn store_tab(&self) {
        let front = self.front.get();
        let other = self.split.get().then(|| self.within(1 - front, || self.keep()));
        let mine = self.keep();
        let mut tabs = self.tabs.borrow_mut();
        let tab = &mut tabs[self.tab.get()];
        tab.kept = if front == 0 { [Some(mine), other] } else { [other, Some(mine)] };
        (tab.split, tab.front) = (self.split.get(), front);
    }

    fn load_tab(&self, index: usize) {
        self.tab.set(index);
        let (kept, split, front) = {
            let mut tabs = self.tabs.borrow_mut();
            let tab = &mut tabs[index];
            (std::mem::take(&mut tab.kept), tab.split, tab.front)
        };
        self.split.set(split);
        self.front.set(front);
        self.at.set(front);
        for (pane, kept) in kept.into_iter().enumerate() {
            if let Some(kept) = kept {
                self.within(pane, || self.bring(kept));
            }
        }
        self.layout();
        self.show_place();
        unsafe { SetFocus(self.list) };
    }

    fn go_to_tab(&self, index: usize) {
        if index != self.tab.get() && index < self.tabs.borrow().len() && !self.updating.get() {
            self.store_tab();
            self.load_tab(index);
        }
    }

    fn new_tab(&self, place: Place) {
        self.store_tab();
        let index = self.tab.get() + 1;
        self.tabs.borrow_mut().insert(index, Tab { title: self.title(&place), kept: [None, None], split: false, front: 0 });
        self.tab.set(index);
        self.split.set(false);
        self.front.set(0);
        self.at.set(0);
        self.sorts.set(SORTS);
        self.columns.set(None);
        unsafe { SendMessageW(self.list, LVM_SETITEMCOUNT, 0, 0) };
        self.navigate(place, Move::New, None);
        self.layout();
        unsafe { SetFocus(self.list) };
    }

    fn close_tab(&self, index: usize) {
        let count = self.tabs.borrow().len();
        if count == 1 {
            unsafe { PostMessageW(self.window, WM_CLOSE, 0, 0) };
            return;
        }
        let now = self.tab.get();
        if index == now {
            // Se suelta todo lo suyo y se pasa a la de al lado.
            self.store_tab();
            self.tabs.borrow_mut().remove(index);
            self.load_tab(index.min(count - 2));
        } else {
            self.tabs.borrow_mut().remove(index);
            self.tab.set(now - (index < now) as usize);
            self.layout();
        }
        self.hot_tab.set(None);
    }

    /// Qué pestaña hay en un punto, y si es su X.
    fn tab_at(&self, at: LPARAM) -> Option<(usize, bool)> {
        let (x, y) = (at as i16 as i32, (at >> 16) as i16 as i32);
        let inside = |r: &RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
        if self.strip() == 0 {
            return None;
        }
        self.tab_areas.borrow().iter().position(|(r, _)| inside(r)).map(|i| (i, inside(&self.tab_areas.borrow()[i].1)))
    }

    fn paint_tabs(&self, dc: HDC, all: &RECT) {
        let (t, fonts, strip) = (self.theme.get(), self.fonts(), self.strip());
        let mut areas = Vec::new();
        if strip > 0 {
            let tabs = self.tabs.borrow();
            let gap = self.px(8);
            let width = ((all.right - gap * 2) / tabs.len() as i32).min(self.px(220));
            for (i, tab) in tabs.iter().enumerate() {
                let left = gap + i as i32 * width;
                let area = RECT { left, top: self.px(6), right: left + width - self.px(4), bottom: strip };
                let side = self.px(22);
                let middle = (area.top + area.bottom - side) / 2;
                let cross = RECT { left: area.right - side - self.px(5), top: middle, right: area.right - self.px(5), bottom: middle + side };
                let hot = self.hot_tab.get().filter(|h| h.0 == i);
                let back = if i == self.tab.get() { t.content } else if hot.is_some() { t.hot } else { t.bar };
                round(dc, &area, self.px(6), back, if i == self.tab.get() { t.line } else { back });
                draw(dc, fonts.text, if i == self.tab.get() { t.text } else { t.quiet }, &tab.title, RECT { left: area.left + self.px(12), right: cross.left - self.px(4), ..area }, DT_END_ELLIPSIS);
                if i == self.tab.get() || hot.is_some() {
                    if hot.is_some_and(|h| h.1) {
                        round(dc, &cross, self.px(4), t.pressed, t.pressed);
                    }
                    draw(dc, fonts.small, t.quiet, "\u{E711}", cross, DT_CENTER);
                }
                areas.push((area, cross));
            }
        }
        *self.tab_areas.borrow_mut() = areas;
    }
}

// Aspecto y disposición.
impl Ui {
    fn px(&self, units: i32) -> i32 {
        units * self.dpi.get() as i32 / 96
    }

    fn fonts(&self) -> &'static Fonts {
        self.fonts.get().unwrap()
    }

    fn button(&self, id: usize) -> HWND {
        self.buttons[id - BACK]
    }

    fn set_tip(&self, id: usize, text: &str, how: u32) {
        let mut text = wide(text);
        let tool = TTTOOLINFOW {
            cbSize: size_of::<TTTOOLINFOW>() as u32,
            uFlags: TTF_IDISHWND | TTF_SUBCLASS,
            hwnd: self.window,
            uId: self.button(id) as usize,
            lpszText: text.as_mut_ptr(),
            ..unsafe { zeroed() }
        };
        let tip = self.tip.get();
        if tip.is_null() {
            return;
        }
        unsafe { SendMessageW(tip, how, 0, &tool as *const _ as isize) };
    }

    unsafe fn tooltips(&self) {
        unsafe {
            let tip = CreateWindowExW(WS_EX_TOPMOST, TOOLTIPS_CLASSW, null(), WS_POPUP | TTS_ALWAYSTIP | TTS_NOPREFIX, 0, 0, 0, 0, self.window, null_mut(), null_mut(), null());
            self.tip.set(tip);
            for info in &BUTTONS {
                self.set_tip(info.id, &info.tip, TTM_ADDTOOLW);
            }
            style::dress(tip, self.theme.get().dark, (w!("DarkMode_Explorer"), w!("Explorer")));
        }
    }

    fn apply_theme(&self) {
        self.apply_theme_now(true);
    }

    fn apply_theme_now(&self, reload: bool) {
        let theme = if reload {
            let theme = style::theme();
            self.theme.set(theme);
            theme
        } else {
            self.theme.get()
        };
        unsafe {
            DeleteObject(self.field.replace(CreateSolidBrush(theme.field)));
            let dark = theme.dark as i32;
            DwmSetWindowAttribute(self.window, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &dark as *const _ as *const c_void, 4);
            DwmSetWindowAttribute(self.window, DWMWA_CAPTION_COLOR as u32, &theme.bar as *const _ as *const c_void, 4);
            for control in [self.tree, self.address, self.search] {
                style::dress(control, theme.dark, (w!("DarkMode_Explorer"), w!("Explorer")));
            }
            for (_, pane) in self.made_panes() {
                style::dress(pane.list, theme.dark, (w!("DarkMode_Explorer"), w!("Explorer")));
                style::dress(pane.header, theme.dark, (w!("DarkMode_ItemsView"), w!("ItemsView")));
                SendMessageW(pane.list, LVM_SETBKCOLOR, 0, theme.content as isize);
                SendMessageW(pane.list, LVM_SETTEXTBKCOLOR, 0, CLR_NONE as isize);
                SendMessageW(pane.list, LVM_SETTEXTCOLOR, 0, theme.text as isize);
            }
            SendMessageW(self.tree, TVM_SETBKCOLOR, 0, theme.content as isize);
            SendMessageW(self.tree, TVM_SETTEXTCOLOR, 0, theme.text as isize);
            self.preview.look(theme, self.dpi.get());
            if IsWindowVisible(self.window) != 0 {
                RedrawWindow(self.window, null(), null_mut(), RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN);
            }
        }
    }

    fn apply_dpi(&self) {
        unsafe {
            let faces = ["Segoe UI Variable Text", "Segoe UI"];
            let glyphs = ["Segoe Fluent Icons", "Segoe MDL2 Assets"];
            let glyph = style::font(self.window, self.px(16), &glyphs);
            let mut got = [0u16; 64];
            let dc = GetDC(self.window);
            let old = SelectObject(dc, glyph);
            GetTextFaceW(dc, 64, got.as_mut_ptr());
            SelectObject(dc, old);
            ReleaseDC(self.window, dc);
            let glyph_face = text_of(&got);
            let fonts: &'static Fonts = Box::leak(Box::new(Fonts {
                text: style::font(self.window, self.px(12), &faces),
                glyph,
                small: style::font(self.window, self.px(9), &[glyph_face.as_str()]),
            }));
            let old_fonts = self.fonts.replace(Some(fonts));
            for control in [self.tree, self.address, self.search].iter().chain(&self.buttons) {
                SendMessageW(*control, WM_SETFONT, fonts.text as usize, 0);
            }
            for (_, pane) in self.made_panes() {
                SendMessageW(pane.list, WM_SETFONT, fonts.text as usize, 0);
            }
            // La lista toma la altura de fila de sus imágenes.
            let images = ImageList_Create(self.px(20), self.px(28), ILC_COLOR32 | ILC_MASK, 32, 64);
            let old_images = self.images.replace(images);
            self.image_of.borrow_mut().clear();
            self.system_images.set(0);
            self.each(|| _ = SendMessageW(self.list, LVM_SETIMAGELIST, LVSIL_SMALL as usize, images));
            SendMessageW(self.tree, TVM_SETIMAGELIST, TVSIL_NORMAL as usize, images);
            SendMessageW(self.tree, TVM_SETITEMHEIGHT, self.px(30) as usize, 0);
            if let Some(old) = old_fonts {
                for font in [old.text, old.glyph, old.small] {
                    DeleteObject(font);
                }
            }
            if old_images != 0 {
                ImageList_Destroy(old_images);
            }
            // En miniaturas la lista solo usa esta para las medidas: el dibujo es propio.
            let blank = ImageList_Create(self.px(THUMB), self.px(THUMB), ILC_COLOR32, 0, 1);
            self.each(|| _ = SendMessageW(self.list, LVM_SETIMAGELIST, LVSIL_NORMAL as usize, blank));
            let old_blank = self.blank.replace(blank);
            if old_blank != 0 {
                ImageList_Destroy(old_blank);
            }
            self.each(|| _ = SendMessageW(self.list, LVM_SETICONSPACING, 0, (self.px(THUMB + 46) << 16 | self.px(THUMB + 32)) as isize));
            self.each(|| self.set_tile_size());
            self.thumbs.borrow_mut().clear();
            self.preview.look(self.theme.get(), self.dpi.get());
            if !self.nodes.borrow().is_empty() {
                self.tree_icons();
            }
            self.each(|| {
                if let Some(kind) = self.columns.take() {
                    self.set_columns(kind);
                }
            });
            self.layout();
        }
    }

    fn areas(&self) -> Areas {
        let mut all: RECT = unsafe { zeroed() };
        unsafe { GetClientRect(self.window, &mut all) };
        let gap = self.px(8);
        let search_width = self.px(260).min(all.right / 3);
        let strip = self.strip();
        let (top, bottom) = (strip + gap, strip + self.px(40));
        let search = RECT { left: all.right - gap - search_width, top, right: all.right - gap, bottom };
        let address = RECT { left: self.px(164), top, right: search.left - gap, bottom };
        let side = if all.right < self.px(680) { 0 } else { self.px(220) };
        let panel = if self.panel_open() && all.right > self.px(760) {
            // Ni el panel ni la lista se quedan sin sitio, aunque la ventana encoja.
            let wanted = self.panel_width.get().map_or((all.right * 2 / 5).min(self.px(420)), |units| self.px(units));
            wanted.min(all.right - side - self.px(300)).max(self.px(220))
        } else {
            0
        };
        let mut areas = Areas { all, address, search, top: strip + self.px(92), foot: all.bottom - self.px(28), side, panel, middle: 0 };
        if self.split.get() {
            let (left, right) = (areas.left(), all.right - panel);
            let least = self.px(120).min((right - left) / 2);
            areas.middle = (left + ((right - left) as i64 * self.share.get() as i64 / 1000) as i32).clamp(left + least, right - least);
        }
        areas
    }

    /// Dónde va cada lista. Con dos, encima de cada una hay sitio para su nombre.
    fn list_area(&self, a: &Areas, pane: usize) -> RECT {
        let grip = |edge: bool| if edge { self.px(2) } else { 0 };
        let mut area = RECT { left: a.left(), top: a.top + 1, right: a.all.right - a.panel - grip(a.panel > 0), bottom: a.foot - 1 };
        if a.middle > 0 {
            area.top += self.px(30);
            if pane == 0 {
                area.right = a.middle - grip(true);
            } else {
                area.left = a.middle + self.px(6);
            }
        }
        area
    }

    /// Si el punto está sobre un borde que se puede mover, cuál y a qué distancia de la línea.
    fn on_edge(&self, x: i32, y: i32) -> Option<(Edge, i32)> {
        let a = self.areas();
        if self.large.get() || y <= a.top || y >= a.foot {
            return None;
        }
        [(Edge::Panel, a.panel > 0, a.all.right - a.panel), (Edge::Middle, a.middle > 0, a.middle)]
            .into_iter()
            .map(|(edge, there, line)| (edge, there, x - line))
            .find(|(_, there, off)| *there && (-self.px(2)..=self.px(6)).contains(off))
            .map(|(edge, _, off)| (edge, off))
    }

    fn drag_edge(&self, edge: Edge, line: i32) {
        let old = self.areas();
        if edge == Edge::Middle {
            let (left, right) = (old.left(), old.all.right - old.panel);
            self.share.set(((line - left) * 1000 / (right - left).max(1)).clamp(0, 1000));
            if self.areas().middle != old.middle {
                self.layout();
                unsafe { UpdateWindow(self.window) };
            }
            return;
        }
        self.panel_width.set(Some(((old.all.right - line) * 96 / self.dpi.get() as i32).max(0)));
        let panel = self.areas().panel;
        // Se guarda lo que de verdad ocupa, no hasta dónde llegó el ratón.
        self.panel_width.set(Some((panel * 96 + self.dpi.get() as i32 - 1) / self.dpi.get() as i32));
        if panel != old.panel {
            self.layout();
            unsafe { UpdateWindow(self.window) };
        }
    }

    fn layout(&self) {
        unsafe {
            let a = self.areas();
            let strip = self.strip();
            // Al salir o quitarse las pestañas todo se mueve de golpe: si Windows arrastrara lo ya pintado, un botón
            // se llevaría la imagen del que acaba de ponerse encima.
            let jumps = self.strip_was.replace(strip) != strip;
            let fresh = if jumps { SWP_NOCOPYBITS } else { 0 };
            let mut batch = BeginDeferWindowPos(32);
            let mut place = |control, x, y, w: i32, h: i32, vis: Option<bool>| {
                let mut flags = SWP_NOZORDER | SWP_NOACTIVATE | fresh;
                if let Some(show) = vis {
                    flags |= if show { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
                }
                if !batch.is_null() {
                    batch = DeferWindowPos(batch, control, null_mut(), x, y, w.max(0), h.max(0), flags);
                } else {
                    SetWindowPos(control, null_mut(), x, y, w.max(0), h.max(0), flags);
                }
            };
            let (size, tall, top) = (self.px(36), self.px(32), strip + self.px(52));
            for (i, button) in self.buttons[..4].iter().enumerate() {
                place(*button, self.px(8) + i as i32 * self.px(38), strip + self.px(8), size, tall, None);
            }
            let line = self.px(18);
            let inside = |r: &RECT| r.top + (r.bottom - r.top - line) / 2;
            place(self.address, a.address.left + self.px(10), inside(&a.address), a.address.right - a.address.left - self.px(20), line, None);
            place(self.search, a.search.left + self.px(34), inside(&a.search), a.search.right - a.search.left - self.px(70), line, None);
            place(self.button(FILTER), a.search.right - self.px(30), a.search.top + self.px(3), self.px(27), a.search.bottom - a.search.top - self.px(6), None);
            let mut x = self.px(8);
            // En la papelera no se crea ni se copia: en su sitio van «Restaurar» y «Vaciar».
            let bin = self.pane(self.front.get()).in_bin();
            self.bin_bar.set(bin);
            place(self.button(NEW_FOLDER), x, top, self.px(130), tall, Some(!bin));
            place(self.button(RESTORE), x, top, self.px(130), tall, Some(bin));
            x += self.px(130) + self.px(13);
            place(self.button(EMPTY_BIN), x, top, self.px(152), tall, Some(bin));
            for id in CUT..=DELETE {
                place(self.button(id), x, top, size, tall, if id == DELETE { None } else { Some(!bin) });
                x += self.px(40);
            }
            x += self.px(13);
            for id in THUMBS..=NEW_TAB {
                // En una ventana estrecha quedan el teclado y los menús.
                let fits = id <= PANEL || a.all.right > self.px(620);
                place(self.button(id), x, top, size, tall, Some(fits));
                x += if fits { self.px(40) } else { 0 };
            }
            // Los ajustes, discretos: en la esquina de la barra de abajo.
            let gear = self.px(24);
            place(self.button(SETTINGS), a.all.right - self.px(6) - gear, a.foot + (a.all.bottom - a.foot - gear) / 2, gear, gear, None);
            let mut right = a.all.right - self.px(8);
            let (update, wanted) = (self.button(UPDATE), self.px(160));
            let updates = self.newer.borrow().is_some() && right - x > wanted;
            place(update, right - wanted, top, wanted, tall, Some(updates));
            if updates {
                right -= wanted + self.px(8);
            }
            let (ask, wanted) = (self.button(EVERYWHERE), self.px(210));
            let asks = self.app.status().phase == Phase::Limited && right - x > wanted + self.px(8);
            place(ask, right - wanted, top, wanted, tall, Some(asks));
            let (first, height) = (a.top + 1, a.foot - a.top - 2);
            place(self.tree, self.px(4), first + self.px(6), a.side - self.px(8), height - self.px(6), Some(a.side > 0));
            // Junto a las líneas queda una franja libre para poder agarrarlas.
            for (i, pane) in self.made_panes() {
                let r = self.list_area(&a, i);
                let shown = self.split.get() || i == self.front.get();
                if shown {
                    place(pane.list, r.left, r.top, r.right - r.left, r.bottom - r.top, Some(true));
                } else {
                    place(pane.list, r.left, r.top, 0, 0, Some(false));
                }
            }
            if !batch.is_null() {
                EndDeferWindowPos(batch);
            }
            let shown = self.large.get() || a.panel > 0;
            if shown && IsWindowVisible(self.window) != 0 {
                self.preview.start(self.window, self.theme.get(), self.dpi.get());
            }
            let preview_window = self.preview.window();
            if !preview_window.is_null() {
                let from = if self.large.get() { 0 } else { a.all.right - a.panel + self.px(6) };
                // La vista previa vive en otro hilo: se le pide que se coloque, sin esperarla.
                let flags = SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS | if shown { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
                SetWindowPos(preview_window, HWND_TOP, from, first, (a.all.right - from).max(0), height.max(0), flags);
            }
            self.place_card(a.all.right - a.panel, a.foot);
            if IsWindowVisible(self.window) != 0 {
                InvalidateRect(self.window, null(), 0);
                if jumps {
                    RedrawWindow(self.window, null(), null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN);
                }
            }
        }
    }

    /// El aviso va encima de la lista, sin tapar su barra de desplazamiento ni la vista previa.
    unsafe fn place_card(&self, right: i32, foot: i32) {
        let notice = self.notice.get().filter(|_| !self.large.get());
        let (width, height) = (self.px(360), self.px(if self.notice.get() == Some(Notice::Working) { 76 } else { 120 }));
        let (x, y) = (right - width - self.px(24), foot - height - self.px(24));
        let show = |control, on: bool, x, y, w, h| unsafe {
            SetWindowPos(control, HWND_TOP, x, y, w, h, SWP_NOACTIVATE | if on { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW });
            InvalidateRect(control, null(), 0);
        };
        show(self.card, notice.is_some(), x, y, width, height);
        let asks = notice.is_some_and(|n| n != Notice::Working);
        let (tall, top) = (self.px(32), y + height - self.px(48));
        // El último queda delante, y es el primero al que llega la tecla Tab.
        let wide = self.px(if notice == Some(Notice::Locked) { 200 } else { 148 });
        show(self.button(LATER), asks, x + self.px(24) + wide, top, self.px(110), tall);
        show(self.button(NOW), asks, x + self.px(16), top, wide, tall);
    }

    fn set_notice(&self, notice: Option<Notice>) {
        self.notice.set(notice);
        let (title, detail) = self.notice_text();
        // Los mismos dos botones sirven para los dos avisos. El de la carpeta ya lo explica todo.
        for id in [NOW, LATER] {
            let tip = BUTTONS.iter().find(|b| b.id == id).filter(|_| notice != Some(Notice::Locked));
            self.set_tip(id, tip.map_or("", |b| &b.tip), TTM_UPDATETIPTEXTW);
        }
        unsafe {
            // Para los lectores de pantalla.
            SetWindowTextW(self.card, wide(&format!("{title}. {detail}")).as_ptr());
            SetWindowTextW(self.button(NOW), wide(self.now_name()).as_ptr());
            SetWindowTextW(self.button(LATER), wide(self.later_name()).as_ptr());
            if notice.is_none_or(|n| n == Notice::Working) && [self.button(NOW), self.button(LATER)].contains(&GetFocus()) {
                SetFocus(self.list);
            }
        }
        self.layout();
    }

    fn now_name(&self) -> &'static str {
        match self.notice.get() {
            Some(Notice::Failed(_)) => t!("Reintentar", "Try again"),
            Some(Notice::Locked) => t!("Entrar como administrador", "Open as administrator"),
            _ => t!("Actualizar ahora", "Update now"),
        }
    }

    fn later_name(&self) -> &'static str {
        if self.notice.get() == Some(Notice::Locked) { t!("Ahora no", "Not now") } else { t!("Más tarde", "Later") }
    }

    /// Ofrece entrar como administrador, sin perder el aviso que hubiera.
    fn offer_entry(&self, path: String) {
        let before = match self.locked.take() {
            Some((.., before)) => before,
            None => self.notice.get(),
        };
        if before == Some(Notice::Working) {
            return;
        }
        *self.locked.borrow_mut() = Some((self.at.get(), path, before));
        self.set_notice(Some(Notice::Locked));
    }

    /// Retira ese aviso y devuelve de qué carpeta era.
    fn close_offer(&self) -> Option<(usize, String)> {
        let (pane, path, before) = self.locked.take()?;
        if self.notice.get() == Some(Notice::Locked) {
            self.set_notice(before);
        }
        Some((pane, path))
    }

    fn notice_text(&self) -> (String, &'static str) {
        let version = self.newer.borrow().clone().unwrap_or_default();
        match self.notice.get() {
            None => (String::new(), ""),
            Some(Notice::Offer) => (tf!("Ya está disponible Rastro {version}", "Rastro {version} is now available", version = version), t!("Tarda unos segundos y vuelve a abrir esta carpeta.", "It takes a few seconds and reopens this folder.")),
            Some(Notice::Working) => (tf!("Actualizando a Rastro {version}…", "Updating to Rastro {version}…", version = version), t!("Se volverá a abrir solo en cuanto termine.", "It will reopen by itself when it's done.")),
            Some(Notice::Locked) => {
                let name = self.locked.borrow().as_ref().map(|l| Place::of(&l.1).title()).unwrap_or_default();
                (tf!("Sin permiso para «{name}»", "No permission for “{name}”", name = name), t!("Como administrador podrás mirar y copiar.", "As an administrator you can look and copy."))
            }
            Some(Notice::Failed(problem)) => (problem.into(), t!("Puedes volver a intentarlo ahora o más tarde.", "You can try again now or later.")),
        }
    }

    unsafe fn paint_card(&self) {
        unsafe {
            let mut paint: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(self.card, &mut paint);
            let mut area: RECT = zeroed();
            GetClientRect(self.card, &mut area);
            let (t, fonts) = (self.theme.get(), self.fonts());
            fill(dc, &area, t.content);
            round(dc, &area, self.px(8), t.card, t.line);
            let (title, detail) = self.notice_text();
            let line = |top: i32| RECT { left: self.px(48), top: self.px(top), right: area.right - self.px(12), bottom: self.px(top + 24) };
            draw(dc, fonts.glyph, t.accent, if self.notice.get() == Some(Notice::Locked) { "\u{E72E}" } else { "\u{E896}" }, RECT { left: self.px(14), right: self.px(42), ..line(14) }, DT_CENTER);
            draw(dc, fonts.text, t.text, &title, line(14), DT_END_ELLIPSIS);
            draw(dc, fonts.text, t.quiet, detail, line(38), DT_END_ELLIPSIS);
            EndPaint(self.card, &paint);
        }
    }

    unsafe fn paint(&self) {
        unsafe {
            let mut paint: PAINTSTRUCT = zeroed();
            let target = BeginPaint(self.window, &mut paint);
            let a = self.areas();
            let mut dc: HDC = null_mut();
            let buffer = BeginBufferedPaint(target, &a.all, BPBF_COMPATIBLEBITMAP, null(), &mut dc);
            self.paint_bars(if buffer == 0 { target } else { dc }, &a);
            if buffer != 0 {
                EndBufferedPaint(buffer, 1);
            }
            EndPaint(self.window, &paint);
        }
    }

    fn paint_bars(&self, dc: HDC, a: &Areas) {
        let (t, fonts) = (self.theme.get(), self.fonts());
        fill(dc, &a.all, t.bar);
        fill(dc, &RECT { top: a.top, bottom: a.foot, ..a.all }, t.content);
        for y in [a.top, a.foot - 1] {
            fill(dc, &RECT { top: y, bottom: y + 1, ..a.all }, t.line);
        }
        if a.side > 0 {
            fill(dc, &RECT { left: a.side, top: a.top, right: a.side + 1, bottom: a.foot }, t.line);
        }
        if a.panel > 0 {
            fill(dc, &RECT { left: a.all.right - a.panel, top: a.top, right: a.all.right - a.panel + 1, bottom: a.foot }, t.line);
        }
        if a.middle > 0 {
            fill(dc, &RECT { left: a.middle, top: a.top, right: a.middle + 1, bottom: a.foot }, t.line);
            for (i, pane) in self.made_panes() {
                let r = self.list_area(a, i);
                let mine = i == self.front.get();
                let head = RECT { left: r.left + self.px(14), top: a.top + 1, right: r.right - self.px(8), bottom: r.top };
                draw(dc, fonts.text, if mine { t.text } else { t.quiet }, &self.title(&pane.history.borrow().now), head, DT_END_ELLIPSIS);
                if mine {
                    fill(dc, &RECT { left: r.left, top: r.top - self.px(2), right: r.right, bottom: r.top }, t.accent);
                }
            }
        }
        self.paint_tabs(dc, &a.all);
        let strip = self.strip();
        for split in [self.px(144), self.px(357)] {
            fill(dc, &RECT { left: split, top: strip + self.px(58), right: split + 1, bottom: strip + self.px(78) }, t.line);
        }
        for field in [&a.address, &a.search] {
            round(dc, field, self.px(4), t.field, t.line);
        }
        let lens = RECT { left: a.search.left + self.px(8), right: a.search.left + self.px(30), ..a.search };
        draw(dc, fonts.glyph, t.quiet, "\u{E721}", RECT { ..lens }, DT_CENTER);
        if unsafe { IsWindowVisible(self.address) } == 0 {
            self.paint_crumbs(dc, a);
        }

        // A la derecha queda el botón de los ajustes.
        let foot = RECT { left: self.px(14), top: a.foot, right: a.all.right - self.px(40), bottom: a.all.bottom };
        let note = self.note.borrow();
        let left = if note.is_empty() { self.count_text.borrow().clone() } else { note.clone() };
        draw(dc, fonts.text, if note.is_empty() { t.quiet } else { t.text }, &left, foot, DT_END_ELLIPSIS);
        let status = self.app.status();
        let right = match status.phase {
            _ if guard::covers(self.now().folder()) => t!("Como administrador: solo mirar y copiar", "As administrator: look and copy only").into(),
            Phase::Idle => String::new(),
            Phase::Asking => t!("Windows te pide permiso para leer los nombres de tus discos", "Windows is asking for permission to read the names on your drives").into(),
            Phase::Reading if status.reading.is_empty() => t!("Leyendo tu carpeta personal para buscar…", "Reading your personal folder for searching…").into(),
            Phase::Reading => tf!("Leyendo {drives}…", "Reading {drives}…", drives = status.reading.iter().map(|r| &r[..2]).collect::<Vec<_>>().join(", ")),
            Phase::Ready => t!("Búsqueda lista en todos los discos", "Search is ready on all drives").into(),
            Phase::Limited => t!("Búsqueda lista en tu carpeta personal", "Search is ready in your personal folder").into(),
        };
        if text_width(dc, fonts.text, &left) + text_width(dc, fonts.text, &right) + self.px(24) < foot.right - foot.left {
            draw(dc, fonts.text, t.quiet, &right, foot, DT_RIGHT);
        }
    }

    fn paint_crumbs(&self, dc: HDC, a: &Areas) {
        let (t, fonts) = (self.theme.get(), self.fonts());
        let (mut steps, searching) = {
            let history = self.history.borrow();
            (crumbs(history.now.folder()), matches!(history.now, Place::Search { .. }))
        };
        for step in &mut steps {
            if let Some(label) = self.nodes.borrow().iter().flatten().find(|n| !step.1.is_empty() && n.path.eq_ignore_ascii_case(&step.1)).map(|n| n.label.clone()) {
                step.0 = label;
            }
        }
        if searching {
            steps.push((t!("Resultados", "Results").into(), steps.last().unwrap().1.clone()));
        }
        let (pad, arrow) = (self.px(8), self.px(16));
        let widths: Vec<i32> = steps.iter().map(|s| text_width(dc, fonts.text, &s.0) + pad * 2).collect();
        // Siempre queda un hueco a la derecha para pulsar y escribir la ruta.
        let room = a.address.right - a.address.left - self.px(48);
        // Si no cabe, se ven los últimos tramos.
        let mut first = steps.len() - 1;
        let mut used = widths[first] + arrow;
        while first > 0 && used + widths[first - 1] + arrow <= room {
            first -= 1;
            used += widths[first] + arrow;
        }
        let mut x = a.address.left + self.px(4);
        let mut areas = Vec::new();
        for i in first..steps.len() {
            if i > 0 {
                let glyph = if i == first { "\u{E712}" } else { "\u{E76C}" };
                draw(dc, fonts.small, t.quiet, glyph, RECT { left: x, right: x + arrow, ..a.address }, DT_CENTER);
                x += arrow;
            }
            let area = RECT { left: x, top: a.address.top + self.px(3), right: (x + widths[i]).min(a.address.right - self.px(4)), bottom: a.address.bottom - self.px(3) };
            if self.hot_crumb.get() == Some(areas.len()) {
                round(dc, &area, self.px(4), t.hot, t.hot);
            }
            draw(dc, fonts.text, t.text, &steps[i].0, RECT { left: area.left + pad, right: area.right - pad / 2, ..area }, DT_END_ELLIPSIS);
            x = area.right;
            areas.push((area, steps[i].1.clone()));
        }
        *self.crumbs.borrow_mut() = areas;
    }

    unsafe fn paint_button(&self, draw_info: &NMCUSTOMDRAW) {
        let Some(info) = BUTTONS.get(draw_info.hdr.idFrom.wrapping_sub(BACK)) else { return };
        let (t, fonts, dc, area) = (self.theme.get(), self.fonts(), draw_info.hdc, draw_info.rc);
        let is = |state| draw_info.uItemState & state != 0;
        if matches!(info.id, NOW | LATER) {
            let on = is(CDIS_HOT) || is(CDIS_SELECTED);
            let (back, color, border) = match info.id {
                NOW => (if on { t.accent_hot } else { t.accent }, t.on_accent, t.accent),
                _ => (if on { t.hot } else { t.card }, t.text, t.line),
            };
            fill(dc, &area, t.card);
            round(dc, &area, self.px(4), back, if is(CDIS_FOCUS) { t.text } else { border });
            return draw(dc, fonts.text, color, if info.id == NOW { self.now_name() } else { self.later_name() }, area, DT_CENTER);
        }
        let floor = if info.id == FILTER { t.field } else { t.bar };
        fill(dc, &area, floor);
        let disabled = is(CDIS_DISABLED);
        let filtering = info.id == FILTER && filter::MENU.iter().any(|m| filter::value(&text_in(self.search), m.1).is_some());
        let back = match () {
            _ if disabled => t.bar,
            _ if is(CDIS_SELECTED) => t.pressed,
            _ if is(CDIS_HOT) => t.hot,
            _ if info.id == THUMBS && self.view.get() != View::List => t.pressed,
            _ if info.id == PANEL && (self.panel_open() || self.large.get()) => t.pressed,
            _ if info.id == SPLIT && self.split.get() => t.pressed,
            _ if filtering => t.pressed,
            _ => floor,
        };
        let border = if is(CDIS_FOCUS) { t.text } else if matches!(info.id, EVERYWHERE | UPDATE) { t.line } else { back };
        round(dc, &area, self.px(4), back, border);
        let color = if disabled { t.disabled } else { t.text };
        if info.wide {
            let icon = RECT { left: area.left + self.px(8), right: area.left + self.px(28), ..area };
            draw(dc, fonts.glyph, color, info.glyph, icon, DT_CENTER);
            draw(dc, fonts.text, color, &info.name, RECT { left: area.left + self.px(36), ..area }, DT_END_ELLIPSIS);
        } else {
            draw(dc, fonts.glyph, if filtering { t.accent } else { color }, info.glyph, area, DT_CENTER);
        }
    }

    fn repaint_bars(&self) {
        let a = self.areas();
        for area in [RECT { bottom: a.top, ..a.all }, RECT { top: a.foot, ..a.all }] {
            unsafe { InvalidateRect(self.window, &area, 0) };
        }
    }

    /// Un disco mecánico dormido tarda segundos en arrancar: se dice, y se puede seguir usando la ventana.
    fn still_opening(&self) {
        if !self.loading.get() {
            return;
        }
        let name = self.opening.borrow().clone();
        if self.slow.replace(true) {
            self.say(&tf!("Abriendo «{name}»… El disco tarda en responder; puedes seguir usando Rastro mientras tanto", "Opening “{name}”… The drive is slow to respond; you can keep using Rastro meanwhile", name = name));
        } else {
            self.say(&tf!("Abriendo «{name}»…", "Opening “{name}”…", name = name));
            unsafe { SetTimer(self.window, TIMER_SLOW, 1500, None) };
        }
    }

    fn say(&self, note: &str) {
        *self.note.borrow_mut() = note.to_owned();
        self.repaint_bars();
    }
}

// Iconos.
impl Ui {
    /// Posición en la lista de imágenes propia de un icono del sistema.
    fn image(&self, system: i32) -> i32 {
        if let Some(image) = self.image_of.borrow().get(&system) {
            return *image;
        }
        let side = self.px(16);
        let image = unsafe {
            // Preguntar por ellas cuesta más que dibujar el icono: una vez por escala.
            if self.system_images.get() == 0 {
                let mut info: SHFILEINFOW = zeroed();
                let [small, large] = [SHGFI_SMALLICON, SHGFI_LARGEICON]
                    .map(|size| SHGetFileInfoW(w!("a"), FILE_ATTRIBUTE_NORMAL, &mut info, size_of::<SHFILEINFOW>() as u32, SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES | size) as HIMAGELIST);
                let (mut wide, mut tall) = (0, 0);
                ImageList_GetIconSize(small, &mut wide, &mut tall);
                self.system_images.set(if wide < side { large } else { small });
            }
            let icon = ImageList_GetIcon(self.system_images.get(), system, ILD_TRANSPARENT);
            let ready = style::centred_icon(icon, side, self.px(20), self.px(28));
            let image = ImageList_ReplaceIcon(self.images.get(), -1, ready);
            DestroyIcon(icon);
            DestroyIcon(ready);
            image
        };
        self.image_of.borrow_mut().insert(system, image);
        image
    }

    /// Icono del sistema y nombre del tipo, sin tocar el disco.
    fn kind(&self, row: &Row) -> (i32, String) {
        if row.dir { self.kind_of("/") } else { self.kind_of(&row.extension()) }
    }

    /// Por su extensión; `/` son las carpetas.
    fn kind_of(&self, key: &str) -> (i32, String) {
        if let Some(kind) = self.kinds.borrow().get(key) {
            return kind.clone();
        }
        let kind = ask_kind(key);
        self.kinds.borrow_mut().insert(key.to_owned(), kind.clone());
        kind
    }

    /// El icono propio si ya se leyó; si no, lo pide y deja el genérico mientras.
    fn own_icon(&self, path: &str) -> Option<i32> {
        let mut icons = self.own_icons.borrow_mut();
        if let Some(icon) = icons.get(path) {
            return *icon;
        }
        if icons.len() > 20_000 {
            icons.clear();
        }
        icons.insert(path.to_owned(), None);
        let _ = self.icon_reader.get_or_init(|| self.app.icons()).send(path.to_owned());
        None
    }

    fn row_image(&self, row: &Row) -> i32 {
        let own = row.folder.is_empty() || (!row.dir && matches!(row.extension().as_str(), "exe" | "ico" | "lnk" | "url" | "scr" | "cur" | "appref-ms"));
        let system = if own { self.own_icon(&row.path()) } else { None };
        self.image(system.unwrap_or_else(|| self.kind(row).0))
    }
}

// Navegación.
impl Ui {
    fn now(&self) -> Place {
        self.history.borrow().now.clone()
    }

    fn navigate(&self, place: Place, step: Move, choose: Option<String>) {
        let turn = self.next_turn();
        self.turn.set(turn);
        self.loading.set(true);
        // Al subir o volver, queda elegida la carpeta de la que se viene.
        let choose = choose.or_else(|| {
            let steps = crumbs(self.history.borrow().now.folder());
            let at = steps.iter().position(|s| s.1.eq_ignore_ascii_case(place.folder()))?;
            (step != Move::Stay).then(|| steps.get(at + 1).map(|s| s.1.clone())).flatten()
        });
        if step != Move::Stay {
            self.note.borrow_mut().clear();
            self.slow.set(false);
            // Las miniaturas de donde se estaba ya no hacen falta, y no deben retrasar lo siguiente.
            if self.thumbs.borrow().values().any(|t| t.0.is_none())
                && let Some(thumbs) = self.thumb_reader.get()
            {
                let _ = thumbs.send(Default::default());
            }
            *self.heading.borrow_mut() = Some(place.clone());
            *self.opening.borrow_mut() = self.title(&place);
            if !matches!(place, Place::Search { .. }) {
                unsafe { SetTimer(self.window, TIMER_SLOW, 300, None) };
            }
            *self.next_watch.borrow_mut() = match &place {
                Place::Folder(path) => Some(self.app.watch(turn, path)),
                Place::Bin => Some(self.app.watch_bin(turn)),
                _ => None,
            };
        }
        match place {
            Place::Search { folder, query } if folder::is_bin(&folder) => self.app.search_bin(turn, step, query),
            Place::Search { folder, query } => {
                self.app_index();
                let stop = Default::default();
                // Al irse a otro sitio o escribir otra cosa, esta búsqueda se deja.
                *(if step == Move::Stay { &self.watch } else { &self.next_watch }).borrow_mut() = Some(Watch::over(&stop));
                let _ = self.searcher.get_or_init(|| self.app.searcher()).send(Query { turn, step, folder, text: query, stop });
            }
            place if place.is_report() => {
                let work = Some(self.app.report(turn, place, step, choose));
                // Al repetirlo, el anterior se deja.
                *(if step == Move::Stay { &self.watch } else { &self.next_watch }).borrow_mut() = work;
            }
            place => self.app.list(turn, self.sorts.get()[layout_of(&place)], place, step, choose),
        }
    }

    /// El índice se prepara la primera vez que alguien va a buscar.
    fn app_index(&self) {
        if self.app.status().phase == Phase::Idle {
            self.app.start_index();
        }
    }

    /// Pedir «ver qué ocupa espacio» ahora es dejar de verlo.
    fn leaves_sizes(&self) -> bool {
        matches!(self.now(), Place::Sizes(_)) && !matches!(self.chosen().as_slice(), [one] if one.dir)
    }

    fn go(&self, step: Move) {
        let place = self.history.borrow().target(step);
        if let Some(place) = place {
            self.navigate(place, step, None);
        }
    }

    fn refresh(&self, choose: Option<String>) {
        if choose.is_none() && (self.loading.get() || self.editing()) {
            self.dirty.set(true);
        } else {
            self.navigate(self.now(), Move::Stay, choose);
        }
    }

    fn event(&self, event: Event) {
        match event {
            Event::Status => {
                self.layout();
                let phase = self.app.status().phase;
                let turned = self.phase.replace(phase) != phase;
                self.each(|| {
                    // Avisa a cada cambio del disco. Buscar por tamaño o fecha cuesta: repetirlo así no acabaría nunca.
                    let light = |query: &str| !filter::Filter::parse(query).needs_disk();
                    if matches!(self.now(), Place::Search { query, .. } if turned || light(&query)) && !self.loading.get() {
                        self.refresh(None);
                    }
                });
            }
            // Lo de una lista se atiende como si solo existiera ella.
            Event::Listed { turn, .. } | Event::Details { turn, .. } | Event::Changed { turn } | Event::Note { turn, .. } | Event::Elsewhere { turn, .. } => {
                if let Some(pane) = self.pane_with(turn) {
                    self.within(pane, || self.pane_event(event));
                }
            }
            Event::Icon { path, icon } => {
                let known = self.own_icons.borrow_mut().insert(path.clone(), Some(icon)) == Some(Some(icon));
                if !known {
                    let node = self.nodes.borrow().iter().flatten().find(|n| n.path == path).map(|n| n.item);
                    if let Some(item) = node {
                        self.set_tree_image(item, self.image(icon));
                    }
                    self.repaint_lists();
                }
            }
            Event::Branch { item, children } => self.branch(item as usize, children),
            Event::Thumb { key, picture } => {
                let bitmap = picture.map(|p| Bitmap::new(&p));
                match bitmap {
                    Some(bitmap) => drop(self.thumbs.borrow_mut().insert(key, (bitmap, self.thumb_turn.get()))),
                    None => drop(self.thumbs.borrow_mut().remove(&key)),
                }
                if self.made_panes().any(|(_, p)| p.view.get() != View::List) {
                    self.repaint_lists();
                }
            }
            Event::Opened { problem: Some(problem) } => self.say(problem),
            Event::Unlocked { pane, path, opened } => match opened {
                Ok(true) => self.within(pane, || self.navigate(Place::Folder(path), Move::New, None)),
                Ok(false) => self.say(t!("No se ha entrado: no se dio el permiso", "Not opened: permission wasn't given")),
                Err(_) => self.say(t!("No se pudo entrar ni como administrador", "It couldn't be opened, even as an administrator")),
            },
            Event::Update(news) => self.update_news(news),
            Event::Did(undo) => {
                undo.into_iter().for_each(|u| self.did(u));
                self.each(|| self.search_again());
            }
            Event::Undone { text, again } => {
                again.into_iter().for_each(|u| self.did(u));
                self.say(&text);
                self.each(|| self.search_again());
            }
            Event::Mounted { drive, note } => {
                if !note.is_empty() {
                    self.say(&note);
                }
                if let Some(drive) = drive {
                    self.navigate(Place::Folder(drive), Move::New, None);
                } else {
                    self.each(|| self.refresh(None));
                }
            }
            _ => {}
        }
    }

    fn repaint_lists(&self) {
        for (_, pane) in self.made_panes() {
            unsafe { InvalidateRect(pane.list, null(), 0) };
        }
    }

    fn pane_event(&self, event: Event) {
        match event {
            Event::Listed { turn, listing } if turn == self.turn.get() => {
                self.loading.set(false);
                unsafe { KillTimer(self.window, TIMER_SLOW) };
                if self.slow.take() {
                    self.note.borrow_mut().clear();
                    self.repaint_bars();
                }
                self.listed(turn, listing);
                if self.dirty.get() && !self.editing() && !self.loading.get() {
                    self.dirty.set(false);
                    self.refresh(None);
                }
            }
            Event::Details { turn, rows, gone } if turn == self.turn.get() => self.details(rows, gone),
            Event::Elsewhere { turn, step, to } if turn == self.turn.get() => self.navigate(Place::Folder(to), step, None),
            Event::Changed { .. } => self.refresh(None),
            Event::Note { turn, text } if turn == self.turn.get() => {
                self.say(&text);
                unsafe { InvalidateRect(self.list, null(), 0) };
            }
            _ => {}
        }
    }

    fn update_news(&self, news: News) {
        match news {
            // Ya se está poniendo.
            News::Available { .. } if self.updating.get() => {}
            News::Available { version, notify } => {
                // Con los ajustes abiertos se cuenta allí, junto al botón.
                let notify = !settings::status(&tf!("Disponible la versión {version}", "Version {version} is available", version = version), Action::Update) && notify;
                *self.newer.borrow_mut() = Some(version);
                if notify {
                    self.say("");
                }
                self.set_notice(if notify { Some(Notice::Offer) } else { self.notice.get() });
            }
            News::Updated => self.say(&tf!("Rastro se ha actualizado a la versión {version}", "Rastro has been updated to version {version}", version = install::VERSION)),
            News::UpToDate => {
                settings::status(t!("Tienes la última versión", "You have the latest version"), Action::Check);
            }
            News::Installed => {
                self.keep_session();
                let again = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg("--resume").spawn());
                if let Ok(child) = again {
                    // Esta se queda hasta que se ve la nueva: así no hay un rato sin ninguna.
                    let window = self.window as isize;
                    thread::spawn(move || unsafe {
                        WaitForInputIdle(child.as_raw_handle(), 5000);
                        PostMessageW(window as HWND, WM_CLOSE, 0, 0);
                    });
                } else {
                    self.set_notice(None);
                    self.say(t!("Rastro se ha actualizado: ciérralo y vuelve a abrirlo", "Rastro has been updated: close it and open it again"));
                }
            }
            News::Failed(problem) if self.updating.replace(false) => {
                self.update_buttons();
                settings::status(problem, Action::Update);
                self.set_notice(Some(Notice::Failed(problem)));
            }
            News::Failed(problem) => {
                settings::status(problem, Action::Check);
            }
        }
    }

    fn listed(&self, turn: u64, listing: Listing) {
        let Listing { place, step, choose, rows, total, sorted } = listing;
        // Las filas cambian de número.
        self.sweep_end();
        if self.editing() {
            if step == Move::Stay {
                return self.dirty.set(true);
            }
            unsafe { SendMessageW(self.list, LVM_CANCELEDITLABEL, 0, 0) };
        }
        let mut rows = match rows {
            Ok(rows) => {
                if matches!(place, Place::Search { .. }) {
                    self.note.borrow_mut().clear();
                }
                rows
            }
            Err(_) if matches!(place, Place::Search { .. }) => {
                *self.note.borrow_mut() = match self.app.status().phase {
                    Phase::Limited => t!("Esa carpeta aún no se puede buscar: pulsa «Buscar en todos los discos»", "That folder can't be searched yet: press “Search all drives”").into(),
                    _ => t!("Preparando la búsqueda…", "Getting search ready…").into(),
                };
                vec![]
            }
            Err(error) => return self.failed(place, step, error),
        };
        let kind = layout_of(&place);
        let same = self.history.borrow().now == place && self.columns.get().is_some();
        let kept = if same { self.selection() } else { (HashSet::new(), None, 0) };
        let (key, down) = self.sorts.get()[kind];
        if sorted != Some((key, down)) {
            folder::sort(&mut rows, key, down);
        }

        self.heading.take();
        self.history.borrow_mut().commit(step, place.clone());
        if step != Move::Stay && place != Place::Computer {
            self.close_offer();
        }
        if step != Move::Stay {
            *self.watch.borrow_mut() = self.next_watch.take();
            self.watched.set(turn);
        }
        self.size_watch.take();
        let pending_dirs: Vec<Row> = match &place {
            Place::Folder(p) if !p.starts_with(r"\\") && !guard::covers(p) => rows.iter().filter(|r| r.dir).cloned().collect(),
            _ => Vec::new(),
        };
        let count = rows.len();
        *self.rows.borrow_mut() = rows;
        self.total.set(total);
        if !pending_dirs.is_empty() {
            *self.size_watch.borrow_mut() = Some(self.app.folder_sizes(turn, pending_dirs));
        }
        unsafe {
            if !same {
                self.set_columns(kind);
                self.apply_view();
            }
            let flags = if same { LVSICF_NOSCROLL | LVSICF_NOINVALIDATEALL } else { 0 };
            SendMessageW(self.list, LVM_SETITEMCOUNT, count, flags as isize);
            if !same {
                *self.arrived.borrow_mut() = choose.clone();
            }
            self.restore(kept, choose.as_deref(), !same);
            InvalidateRect(self.list, null(), 0);
        }
        if !same && self.leads() {
            // Ya cuenta lo que hay.
            self.show_place();
        } else {
            self.count();
        }
        self.repaint_bars();
        if self.name_next.take() && choose.is_some() {
            self.start_rename();
        }
    }

    fn failed(&self, place: Place, step: Move, error: io::Error) {
        self.next_watch.take();
        self.heading.take();
        self.name_next.set(false);
        let missing = error.kind() == io::ErrorKind::NotFound;
        match place {
            // Han escrito la ruta de un archivo.
            Place::Folder(path) if error.kind() == io::ErrorKind::NotADirectory => self.open(vec![(path, false)]),
            // La carpeta a la vista ha desaparecido: se sube a la primera que siga ahí.
            place if step == Move::Stay && missing => {
                self.navigate(place.up().unwrap_or(Place::Computer), Move::New, None);
                self.say(t!("La carpeta en la que estabas ya no existe", "The folder you were in no longer exists"));
            }
            place => {
                let name = place.title();
                // Era lo primero que se abría: al menos se ven los discos.
                if step != Move::Stay && self.now() == Place::Computer && self.rows.borrow().is_empty() {
                    self.navigate(Place::Computer, Move::New, None);
                }
                let denied = error.kind() == io::ErrorKind::PermissionDenied && !place.folder().is_empty();
                let asked = denied && guard::covers(place.folder());
                self.say(&match error.kind() {
                    io::ErrorKind::PermissionDenied if asked => tf!("No se puede entrar en «{name}» ni como administrador", "“{name}” can't be opened, even as an administrator", name = name),
                    io::ErrorKind::PermissionDenied => tf!("Windows no te da permiso para entrar en «{name}»", "Windows doesn't give you permission to open “{name}”", name = name),
                    io::ErrorKind::NotFound => tf!("No se encuentra «{name}»", "“{name}” wasn't found", name = name),
                    _ => tf!("No se pudo abrir «{name}»", "Couldn't open “{name}”", name = name),
                });
                if denied && !asked {
                    self.offer_entry(place.folder().to_owned());
                }
                if self.leads() {
                    let now = self.now();
                    self.set_search_text(&now);
                    self.mark_in_tree(&now);
                }
            }
        }
    }

    fn details(&self, fresh: Vec<Row>, gone: Vec<u32>) {
        let (key, down) = self.sorts.get()[layout_of(&self.now())];
        // Mientras se escribe un nombre, las filas no se mueven.
        let editing = self.editing();
        // Lo elegido va por número de fila: se apunta antes de que cambien.
        let kept = if editing || gone.is_empty() && !matches!(key, Key::Modified | Key::Size) { None } else { Some(self.selection()) };
        let moves = folder::merge(&mut self.rows.borrow_mut(), fresh, if editing { &[] } else { &gone }, key);
        match kept {
            Some(kept) if moves => {
                self.total.set(self.total.get().saturating_sub(gone.len()));
                let rows = self.rows.take();
                self.put_rows(rows, key, down, kept);
                self.count();
            }
            _ => unsafe { _ = InvalidateRect(self.list, null(), 0) },
        }
    }

    /// Cambia las filas o su orden sin perder lo elegido.
    fn replace_rows(&self, rows: Vec<Row>, key: Key, down: bool) {
        self.put_rows(rows, key, down, self.selection());
    }

    fn put_rows(&self, mut rows: Vec<Row>, key: Key, down: bool, kept: (HashSet<String>, Option<String>, usize)) {
        folder::sort(&mut rows, key, down);
        let count = rows.len();
        *self.rows.borrow_mut() = rows;
        unsafe {
            SendMessageW(self.list, LVM_SETITEMCOUNT, count, (LVSICF_NOSCROLL | LVSICF_NOINVALIDATEALL) as isize);
            self.restore(kept, None, false);
            InvalidateRect(self.list, null(), 0);
        }
    }

    fn sort_by(&self, column: usize) {
        let Some(kind) = self.columns.get() else { return };
        let key = COLUMNS[kind][column].key;
        let mut sorts = self.sorts.get();
        // Lo más reciente y lo más grande primero, como el Explorador.
        sorts[kind] = (key, if sorts[kind].0 == key { !sorts[kind].1 } else { matches!(key, Key::Modified | Key::Size | Key::Free | Key::Weight | Key::Share) });
        self.sorts.set(sorts);
        unsafe { SendMessageW(self.list, LVM_CANCELEDITLABEL, 0, 0) };
        let rows = self.rows.borrow().clone();
        self.replace_rows(rows, key, sorts[kind].1);
        self.sort_arrows();
    }

    fn sort_arrows(&self) {
        let Some(kind) = self.columns.get() else { return };
        let (key, down) = self.sorts.get()[kind];
        for (i, column) in COLUMNS[kind].iter().enumerate() {
            unsafe {
                let mut item: HDITEMW = zeroed();
                item.mask = HDI_FORMAT;
                SendMessageW(self.header, HDM_GETITEMW, i, &mut item as *mut _ as isize);
                item.fmt &= !(HDF_SORTUP | HDF_SORTDOWN);
                if column.key == key {
                    item.fmt |= if down { HDF_SORTDOWN } else { HDF_SORTUP };
                }
                SendMessageW(self.header, HDM_SETITEMW, i, &item as *const _ as isize);
            }
        }
    }

    fn set_columns(&self, kind: usize) {
        let old = self.columns.replace(Some(kind));
        if old == Some(kind) {
            return;
        }
        let widths = self.widths.borrow()[kind].clone();
        unsafe {
            while SendMessageW(self.list, LVM_DELETECOLUMN, 0, 0) != 0 {}
            for (i, column) in COLUMNS[kind].iter().enumerate() {
                let mut title = wide(&column.title);
                let info = LVCOLUMNW {
                    mask: LVCF_WIDTH | LVCF_TEXT | LVCF_FMT,
                    fmt: if column.right { LVCFMT_RIGHT } else { LVCFMT_LEFT },
                    cx: self.px(widths[i]),
                    pszText: title.as_mut_ptr(),
                    ..zeroed()
                };
                SendMessageW(self.list, LVM_INSERTCOLUMNW, i, &info as *const _ as isize);
            }
        }
        self.sort_arrows();
    }

    /// Los discos se llaman por su nombre: "Datos (D:)" en vez de "D:".
    fn title(&self, place: &Place) -> String {
        let nodes = self.nodes.borrow();
        let drive = nodes.iter().flatten().find(|n| n.path.len() == 3 && matches!(place, Place::Folder(p) if n.path.eq_ignore_ascii_case(p)));
        drive.map_or_else(|| place.title(), |n| n.label.clone())
    }

    fn set_search_text(&self, place: &Place) {
        let (text, cue) = match place {
            Place::Search { query, folder } => (query.clone(), self.title(&Place::of(folder))),
            place => (String::new(), self.title(&Place::of(place.folder()))),
        };
        if text != text_in(self.search) {
            self.quiet.set(true);
            unsafe {
                SetWindowTextW(self.search, wide(&text).as_ptr());
                InvalidateRect(self.button(FILTER), null(), 0);
            }
            self.quiet.set(false);
        }
        unsafe { SendMessageW(self.search, EM_SETCUEBANNER, 1, wide(&tf!("Buscar en {cue}", "Search {cue}", cue = cue)).as_ptr() as isize) };
    }

    fn search_typed(&self) {
        if self.quiet.get() {
            return;
        }
        let (text, now) = (text_in(self.search), self.now());
        unsafe { InvalidateRect(self.button(FILTER), null(), 0) };
        let folder = now.folder().to_owned();
        if !text.trim().is_empty() {
            self.navigate(Place::Search { folder, query: text }, Move::New, None);
        } else if matches!(now, Place::Search { .. }) || self.loading.get() {
            self.navigate(Place::of(&folder), Move::New, None);
        }
    }

    fn edit_address(&self) {
        unsafe {
            let now = self.now();
            SetWindowTextW(self.address, wide(if self.in_bin() { Place::Bin.title() } else { now.folder().to_owned() }.as_str()).as_ptr());
            // Sugiere, pero no completa sola: "C:\" y Entrar va a C:\, no a la primera carpeta que haya.
            // Tarda lo suyo, y muchas veces no se escribe ninguna dirección: solo la primera vez que hace falta.
            if !self.suggests.replace(true) {
                SHAutoComplete(self.address, SHACF_FILESYS_DIRS | SHACF_AUTOSUGGEST_FORCE_ON | SHACF_AUTOAPPEND_FORCE_OFF);
            }
            ShowWindow(self.address, SW_SHOW);
            SetFocus(self.address);
            SendMessageW(self.address, EM_SETSEL, 0, -1);
        }
        self.repaint_bars();
    }

    fn crumb_at(&self, at: LPARAM) -> Option<usize> {
        let (x, y) = (at as i16 as i32, (at >> 16) as i16 as i32);
        self.crumbs.borrow().iter().position(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
    }
}

// Selección.
impl Ui {
    fn selected(&self) -> Vec<usize> {
        let mut out = Vec::new();
        let mut at = usize::MAX;
        loop {
            let next = unsafe { SendMessageW(self.list, LVM_GETNEXTITEM, at, LVNI_SELECTED as isize) };
            let Ok(next) = usize::try_from(next) else { return out };
            out.push(next);
            at = next;
        }
    }

    fn focused(&self) -> Option<usize> {
        usize::try_from(unsafe { SendMessageW(self.list, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize) }).ok()
    }

    /// Copia de las filas elegidas: lo que se va a tocar no cambia aunque la lista se recargue.
    fn chosen(&self) -> Vec<Row> {
        let selected = self.selected();
        let rows = self.rows.borrow();
        selected.into_iter().filter_map(|i| rows.get(i).cloned()).collect()
    }

    fn chosen_paths(&self) -> Vec<String> {
        self.chosen().iter().map(Row::path).collect()
    }

    /// La lista recuerda números de fila; aquí se guardan rutas.
    fn selection(&self) -> (HashSet<String>, Option<String>, usize) {
        let focus = self.focused();
        let path = focus.and_then(|i| self.rows.borrow().get(i).map(Row::path));
        (self.chosen_paths().into_iter().collect(), path, focus.unwrap_or(0))
    }

    fn set_state(&self, row: usize, state: u32, mask: u32) {
        let item = LVITEMW { state, stateMask: mask, ..unsafe { zeroed() } };
        unsafe { SendMessageW(self.list, LVM_SETITEMSTATE, row, &item as *const _ as isize) };
    }

    fn restore(&self, (chosen, focus, near): (HashSet<String>, Option<String>, usize), choose: Option<&str>, top: bool) {
        let (selected, focus, count) = {
            let rows = self.rows.borrow();
            let find = |path: &str| rows.iter().position(|r| r.path().eq_ignore_ascii_case(path));
            match choose.and_then(find) {
                Some(row) => (vec![row], Some(row), rows.len()),
                None => {
                    let selected = if chosen.is_empty() { vec![] } else { (0..rows.len()).filter(|i| chosen.contains(&rows[*i].path())).collect() };
                    (selected, focus.as_deref().and_then(find), rows.len())
                }
            }
        };
        self.set_state(usize::MAX, 0, LVIS_SELECTED | LVIS_FOCUSED);
        if count == 0 {
            return;
        }
        for row in selected {
            self.set_state(row, LVIS_SELECTED, LVIS_SELECTED);
        }
        let row = focus.unwrap_or(near.min(count - 1));
        self.set_state(row, LVIS_FOCUSED, LVIS_FOCUSED);
        unsafe { SendMessageW(self.list, LVM_SETSELECTIONMARK, 0, row as isize) };
        if top || choose.is_some() {
            unsafe { SendMessageW(self.list, LVM_ENSUREVISIBLE, row, 0) };
        }
    }

    fn count(&self) {
        let (chosen, now) = (self.chosen(), self.now());
        let count = self.rows.borrow().len();
        let plural = |n: usize, one: &str, many: &str| format!("{} {}", thousands(n), if n == 1 { one } else { many });
        let mut text = match now {
            Place::Search { .. } if self.total.get() > count => tf!("{count} de {total} resultados", "{count} of {total} results", count = thousands(count), total = thousands(self.total.get())),
            Place::Search { .. } => plural(count, t!("resultado", "result"), t!("resultados", "results")),
            _ => plural(count, t!("elemento", "item"), t!("elementos", "items")),
        };
        if !chosen.is_empty() {
            text += &format!("     {}", plural(chosen.len(), t!("elemento seleccionado", "item selected"), t!("elementos seleccionados", "items selected")));
            if now != Place::Computer && (self.in_bin() || chosen.iter().all(|r| !r.dir)) {
                text += &format!("  {}", style::short_size(chosen.iter().filter_map(|r| r.size).sum()));
            }
        } else if now == Place::Bin && count > 0 {
            text += &format!("  {}", style::short_size(self.rows.borrow().iter().filter_map(|r| r.size).sum()));
        }
        if *self.count_text.borrow() != text {
            *self.count_text.borrow_mut() = text;
            self.repaint_bars();
        }
        if self.leads() {
            self.update_buttons();
            self.view_chosen();
        }
    }

    fn allowed(&self, command: usize) -> bool {
        let history = self.history.borrow();
        let files = history.now != Place::Computer;
        let chosen = || unsafe { SendMessageW(self.list, LVM_GETSELECTEDCOUNT, 0, 0) } > 0;
        if needs_more(command) && guard::covers(history.now.folder()) || folder::is_bin(history.now.folder()) && !in_bin_too(command) {
            return false;
        }
        match command {
            RESTORE | ORIGIN => folder::is_bin(history.now.folder()) && chosen(),
            BACK => history.peek(Move::Back).is_some(),
            FORWARD => history.peek(Move::Forward).is_some(),
            UP => history.now.up().is_some(),
            NEW_FOLDER | TERMINAL => matches!(history.now, Place::Folder(_)),
            PASTE => {
                matches!(history.now, Place::Folder(_)) && can_paste()
            }
            CUT | DELETE | DELETE_FOREVER | RENAME => files && unsafe { SendMessageW(self.list, LVM_GETSELECTEDCOUNT, 0, 0) } > 0,
            UPDATE | NOW => !self.updating.get(),
            SIZES | TWINS => files || matches!(self.selected().as_slice(), [one] if self.rows.borrow().get(*one).is_some_and(|r| r.dir)),
            UNDO => !self.undo.borrow().is_empty(),
            PACK | MAKE_ISO => files && unsafe { SendMessageW(self.list, LVM_GETSELECTEDCOUNT, 0, 0) } > 0,
            UNPACK | UNPACK_TO => {
                let rows = self.selected();
                files && !rows.is_empty() && rows.len() <= 50 && self.chosen().iter().all(|r| !r.dir && archive::can_unpack(&r.extension()))
            }
            PICK_COPIES => matches!(history.now, Place::Twins(_)) && !self.rows.borrow().is_empty(),
            COPY_ACROSS | MOVE_ACROSS => {
                files
                    && self.split.get()
                    && self.panes[1 - self.at.get()].get().is_some_and(|there| matches!(there.history.borrow().now, Place::Folder(_)))
                    && unsafe { SendMessageW(self.list, LVM_GETSELECTEDCOUNT, 0, 0) } > 0
            }
            COPY | COPY_PATH | OPEN => unsafe { SendMessageW(self.list, LVM_GETSELECTEDCOUNT, 0, 0) > 0 },
            _ => true,
        }
    }

    fn update_buttons(&self) {
        if self.bin_bar.get() != self.in_bin() {
            self.layout();
        }
        for (button, info) in self.buttons.iter().zip(&BUTTONS) {
            unsafe {
                let on = self.allowed(info.id) as i32;
                if IsWindowEnabled(*button) != on {
                    if on == 0 && GetFocus() == *button {
                        SetFocus(self.list);
                    }
                    EnableWindow(*button, on);
                }
            }
        }
    }
}

// Órdenes.
impl Ui {
    fn command(&self, command: usize) {
        if !self.allowed(command) {
            if needs_more(command) && guard::covers(self.now().folder()) {
                self.say(only_look());
            }
            return;
        }
        let window = self.window as isize;
        match command {
            BACK => self.go(Move::Back),
            FORWARD => self.go(Move::Forward),
            UP => {
                if let Some(place) = self.now().up() {
                    self.navigate(place, Move::New, None);
                }
            }
            REFRESH => {
                if matches!(self.now(), Place::Search { .. }) {
                    self.app.start_index();
                }
                self.own_icons.borrow_mut().clear();
                // El dibujo de un disco cambia sin que cambie nada en él: al bloquearlo, por ejemplo.
                self.thumbs.borrow_mut().retain(|key, _| key.0.len() > 3);
                self.refresh(None);
            }
            NEW_FOLDER => {
                let folder = self.now().folder().to_owned();
                let name = folder::free_name(&folder, t!("Nueva carpeta", "New folder"));
                let (done, steps) = undo::new_folder(window, &folder, &name);
                Undo::of(t!("crear la carpeta", "new folder"), steps).into_iter().for_each(|u| self.did(u));
                if !done || self.now().folder() != folder {
                    return self.say(t!("No se pudo crear la carpeta", "Couldn't create the folder"));
                }
                self.name_next.set(true);
                self.refresh(Some(Path::new(&folder).join(&name).to_string_lossy().into_owned()));
            }
            CUT | COPY => {
                let paths = self.chosen_paths();
                let done = if paths.iter().any(|p| guard::covers(p)) { command == COPY && shell::offer(&paths, false) } else { shell::verb(window, &paths, if command == CUT { "cut" } else { "copy" }, false) };
                let cut = if done && command == CUT { paths.into_iter().collect() } else { HashSet::new() };
                *self.cut.borrow_mut() = (unsafe { GetClipboardSequenceNumber() }, cut);
                self.repaint_lists();
                if !done {
                    self.say(t!("Windows no pudo copiarlo", "Windows couldn't copy it"));
                }
            }
            PASTE => self.paste(self.now().folder().to_owned()),
            COPY_PATH if guard::covers(self.now().folder()) => {
                shell::offer(&self.chosen_paths(), true);
            }
            COPY_PATH => {
                shell::verb(window, &self.chosen_paths(), "copyaspath", false);
            }
            DELETE | DELETE_FOREVER => {
                // Las rutas se fijan ahora, aunque haya que esperar a que el visor suelte el archivo.
                let paths = self.chosen_paths();
                let held = self.release_for(&paths);
                *self.deleting.borrow_mut() = Some((paths, command == DELETE_FOREVER || self.in_bin()));
                if held {
                    unsafe { SetTimer(self.window, TIMER_DELETE, 300, None) };
                } else {
                    self.delete_now();
                }
            }
            EMPTY_BIN => self.empty_bin(None),
            RESTORE => self.restore_chosen(),
            ORIGIN => {
                if let Some(folder) = self.chosen().first().and_then(|r| r.was.clone()).filter(|f| !f.is_empty()) {
                    self.navigate(Place::Folder(folder.into()), Move::New, None);
                }
            }
            CLEAN => chores::open(self.window, Chore::Clean),
            PROGRAMS => chores::open(self.window, Chore::Programs),
            THUMBS => self.show_thumbs(self.view.get() == View::List),
            PANEL if self.large.get() => self.show_large(false),
            PANEL => self.toggle_panel(),
            PROPERTIES => {
                let mut paths = self.chosen_paths();
                if paths.is_empty() && !self.now().folder().is_empty() {
                    paths.push(self.now().folder().to_owned());
                }
                // Windows tarda mucho en contar lo que hay dentro. Las de un solo archivo son las suyas.
                if self.own_properties() {
                    disk::open(self.window, self.app, &paths);
                } else if !paths.is_empty() {
                    shell::verb(window, &paths, "properties", false);
                }
            }
            RENAME if self.selected().len() > 1 => self.rename_many(),
            RENAME => self.start_rename(),
            RENAME_MANY => self.rename_many(),
            SPLIT => self.show_split(!self.split.get()),
            NEW_TAB => self.new_tab(Place::of(self.now().folder())),
            CLOSE_TAB => self.close_tab(self.tab.get()),
            OPEN_TAB => {
                if let Some(row) = self.chosen().into_iter().find(|r| r.dir) {
                    self.new_tab(Place::of(&row.path()));
                }
            }
            COPY_ACROSS | MOVE_ACROSS => {
                let there = self.pane(1 - self.at.get()).history.borrow().now.folder().to_owned();
                self.send_files(there, self.chosen_paths(), command == MOVE_ACROSS);
            }
            // Otra vez, sin elegir nada: se deja el modo.
            SIZES if self.leaves_sizes() => self.navigate(Place::of(self.now().folder()), Move::New, None),
            SIZES | TWINS => {
                // De una carpeta elegida, o de la que se está viendo.
                let folder = match self.chosen().as_slice() {
                    [one] if one.dir => one.path(),
                    _ => self.now().folder().to_owned(),
                };
                self.navigate(if command == SIZES { Place::Sizes(folder) } else { Place::Twins(folder) }, Move::New, None);
            }
            PICK_COPIES => self.pick_copies(),
            UNDO => self.undo_last(),
            FILTER => self.filter_menu(),
            PACK | UNPACK | UNPACK_TO => {
                let (app, paths) = (self.app, self.chosen_paths());
                let folder = match self.now() {
                    Place::Folder(folder) => folder,
                    // Lo elegido puede venir de varias carpetas: va con lo primero.
                    _ => Path::new(&paths[0]).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
                };
                let tell = move |done: Result<String, &'static str>, what| {
                    app.send(match done {
                        Ok(id) => Event::Did(Some(Undo { what, deed: Deed::Job(id) })),
                        Err(problem) => Event::Opened { problem: Some(problem) },
                    });
                };
                if command == UNPACK_TO {
                    return picker::open(self.window, app, t!("Elige dónde extraer", "Choose where to extract"), t!("Extraer aquí", "Extract here"), &folder, move |folder| {
                        thread::spawn(move || paths.iter().for_each(|path| tell(copier::unpack_to(path, &folder), t!("extraer", "extract"))));
                    });
                }
                thread::spawn(move || {
                    if command == PACK {
                        tell(copier::pack(&paths, &folder), t!("comprimir", "compress"));
                    } else {
                        paths.iter().for_each(|path| tell(copier::unpack(path), t!("extraer", "extract")));
                    }
                });
            }
            MOUNT => {
                if let [path] = self.chosen_paths().as_slice() {
                    self.mount_image(path.clone());
                }
            }
            UNMOUNT => {
                if let [path] = self.chosen_paths().as_slice() {
                    let (app, path) = (self.app, path.clone());
                    self.say(t!("Desmontando imagen…", "Unmounting image…"));
                    // Soltar la vista previa y cualquier panel que esté mirando dentro de la imagen.
                    let mut held = self.release_viewed();
                    if let Some(drive) = mount::mounted_drive(&path) {
                        held |= self.leave_drive(&drive);
                    }
                    thread::spawn(move || {
                        if held {
                            thread::sleep(LET_GO);
                        }
                        match mount::unmount(&path) {
                            Ok(()) => app.send(Event::Mounted { drive: None, note: t!("Imagen desmontada", "Image unmounted").into() }),
                            Err(problem) => app.send(Event::Opened { problem: Some(problem) }),
                        }
                    });
                }
            }
            EJECT => {
                if let [path] = self.chosen_paths().as_slice() {
                    self.eject(path.clone());
                }
            }
            MAKE_ISO => {
                let (app, paths) = (self.app, self.chosen_paths());
                let folder = match self.now() {
                    Place::Folder(folder) => folder,
                    _ => Path::new(&paths[0]).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
                };
                self.say(t!("Creando imagen ISO…", "Creating ISO image…"));
                thread::spawn(move || match mount::create_iso(&paths, &folder) {
                    Ok(iso) => {
                        let name = Path::new(&iso).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or(iso);
                        app.send(Event::Mounted { drive: None, note: tf!("Imagen creada: {name}", "Image created: {name}", name = name) });
                    }
                    Err(problem) => app.send(Event::Opened { problem: Some(problem) }),
                });
            }
            PIN => {
                if let [one] = self.chosen().as_slice()
                    && one.dir
                {
                    self.turn_pin(&one.path());
                }
            }
            OPEN => self.open_chosen(),
            TERMINAL => {
                let folder = self.now().folder().to_owned();
                let app = self.app;
                thread::spawn(move || {
                    // Con "." y la carpeta aparte, ningún nombre raro se interpreta como argumento.
                    if !execute("wt.exe", "-d .", &folder) && !execute("powershell.exe", "", &folder) {
                        app.send(Event::Opened { problem: Some(t!("No se pudo abrir la terminal", "Couldn't open the terminal")) });
                    }
                });
            }
            EVERYWHERE => self.app.index_everything(),
            NOW if self.notice.get() == Some(Notice::Locked) => {
                if let Some((pane, path)) = self.close_offer() {
                    self.say(t!("Windows te pide permiso para entrar en la carpeta", "Windows is asking for permission to open the folder"));
                    self.app.unlock(pane, path);
                }
            }
            LATER if self.notice.get() == Some(Notice::Locked) => drop(self.close_offer()),
            UPDATE | NOW => {
                self.updating.set(true);
                self.update_buttons();
                self.set_notice(Some(Notice::Working));
                settings::status(t!("Actualizando…", "Updating…"), Action::Wait);
                update::install(self.app);
            }
            LATER => {
                update::postpone();
                self.set_notice(None);
            }
            SETTINGS => {
                let newer = self.newer.borrow().clone();
                let (text, action) = match newer {
                    _ if self.updating.get() => (t!("Actualizando…", "Updating…").into(), Action::Wait),
                    Some(version) => (tf!("Disponible la versión {version}", "Version {version} is available", version = version), Action::Update),
                    None => (t!("Explorador de archivos", "File explorer").into(), Action::Check),
                };
                settings::open(self.window, &text, action);
            }
            CHECK_UPDATE => {
                settings::status(t!("Buscando…", "Searching…"), Action::Wait);
                update::check(self.app, true);
            }
            _ => {}
        }
    }

    fn mount_image(&self, path: String) {
        let app = self.app;
        self.say(t!("Montando imagen…", "Mounting image…"));
        thread::spawn(move || match mount::mount(&path) {
            Ok(Some(drive)) => app.send(Event::Mounted { drive: Some(drive.clone()), note: tf!("Imagen montada en {drive}", "Image mounted at {drive}", drive = drive) }),
            Ok(None) => app.send(Event::Mounted { drive: None, note: t!("Imagen montada", "Image mounted").into() }),
            Err(problem) => app.send(Event::Opened { problem: Some(problem) }),
        });
    }

    /// Suelta la vista previa y saca cualquier panel que esté dentro de `drive` para cerrar sus handles antes de expulsar.
    fn leave_drive(&self, drive: &str) -> bool {
        let prefix = if drive.ends_with('\\') { drive.to_lowercase() } else { format!("{}\\", drive.to_lowercase()) };
        let mut held = self.release_viewed();
        let left = Cell::new(false);
        self.each(|| {
            let here = self.now().folder().to_lowercase();
            let same_root = here == prefix.trim_end_matches('\\') || here.starts_with(&prefix);
            if same_root {
                self.navigate(Place::Computer, Move::New, None);
                left.set(true);
            }
        });
        held |= left.get();
        held
    }

    fn eject(&self, path: String) {
        let app = self.app;
        self.say(t!("Expulsando unidad…", "Ejecting drive…"));
        let held = self.leave_drive(&path);
        thread::spawn(move || {
            if held {
                thread::sleep(LET_GO);
            }
            match mount::eject(&path) {
                Ok(()) => app.send(Event::Mounted { drive: None, note: tf!("Unidad {path} expulsada", "Drive {path} ejected", path = path) }),
                Err(problem) => app.send(Event::Opened { problem: Some(problem) }),
            }
        });
    }

    /// Si las propiedades de lo elegido, o de la carpeta a la vista, son las de Rastro.
    fn own_properties(&self) -> bool {
        match self.chosen().as_slice() {
            [] => self.now().folder().len() > 3 || disk::handles(self.now().folder()),
            [one] if self.now() == Place::Computer => disk::handles(&one.path()),
            [one] => one.dir,
            _ => self.now() != Place::Computer,
        }
    }

    fn paste(&self, folder: String) {
        let sequence = unsafe { GetClipboardSequenceNumber() };
        let Some((paths, cut)) = shell::clipboard_files() else {
            shell::verb(self.window as isize, &[folder], "paste", false);
            return;
        };
        self.transfer(folder, paths, cut, move || {
            if cut {
                shell::empty_clipboard(sequence);
            }
        });
    }

    fn send_files(&self, folder: String, paths: Vec<String>, cut: bool) {
        self.transfer(folder, paths, cut, || {});
    }

    /// Copia o mueve a una carpeta, con el motor propio o con el de Windows.
    fn transfer(&self, folder: String, paths: Vec<String>, cut: bool, then: impl FnOnce() + Send + 'static) {
        if guard::covers(&folder) {
            return self.say(only_look());
        }
        if paths.iter().any(|p| guard::covers(p)) {
            return self.fetch(folder, paths);
        }
        let (app, window, fast) = (self.app, self.window as isize, settings::fast_copy());
        let what = if cut { t!("mover", "move") } else { t!("copiar", "copy") };
        let held = cut && self.release_for(&paths);
        // Fuera de la ventana: el disco puede estar dormido.
        undo::apart(move || {
            if held {
                thread::sleep(LET_GO);
            }
            match if fast { copier::take(&folder, &paths, cut) } else { Ok(None) } {
                Ok(Some(id)) => {
                    then();
                    app.send(Event::Did(Some(Undo { what, deed: Deed::Job(id) })));
                }
                Ok(None) => {
                    let (done, steps) = undo::transfer(window, &folder, &paths, cut);
                    if done {
                        then();
                    }
                    app.send(Event::Did(Undo::of(what, steps)));
                }
                Err(problem) => app.send(Event::Opened { problem: Some(problem) }),
            }
        });
    }

    /// Copia lo que solo ve un administrador. El original no se toca, aunque se pidiera mover.
    fn fetch(&self, folder: String, paths: Vec<String>) {
        let (app, window) = (self.app, self.window as isize);
        self.say(t!("Copiando…", "Copying…"));
        undo::apart(move || {
            let done = guard::fetch(window, &paths, &folder);
            let (files, missed) = (thousands(done.files), thousands(done.missed));
            let text = match () {
                _ if done.full => tf!("El disco está lleno: se han copiado {files} archivos", "The disk is full: {files} files were copied", files = files),
                _ if done.stopped => tf!("Copia parada: se han copiado {files} archivos", "Copy stopped: {files} files were copied", files = files),
                _ if done.missed > 0 => tf!("Copiados {files} archivos. {missed} elementos no se dejaron leer o son enlaces", "{files} files copied. {missed} items couldn't be read or are links", files = files, missed = missed),
                _ => tf!("Copiados {files} archivos", "{files} files copied", files = files),
            };
            let steps = done.made.into_iter().map(undo::Step::Remove).collect();
            app.send(Event::Undone { text, again: Undo::of(t!("copiar", "copy"), steps) });
        });
    }

    fn did(&self, undo: Undo) {
        let mut all = self.undo.borrow_mut();
        all.push(undo);
        if all.len() > 50 {
            all.remove(0);
        }
    }

    /// Deshace lo último que hizo esta ventana.
    fn undo_last(&self) {
        let Some(Undo { what, deed }) = self.undo.borrow_mut().pop() else { return };
        let held = self.release_viewed();
        let (app, window) = (self.app, self.window as isize);
        self.say(&tf!("Deshaciendo {what}…", "Undoing {what}…", what = what));
        undo::apart(move || {
            if held {
                thread::sleep(LET_GO);
            }
            let nothing = || tf!("No se puede deshacer {what}: ya no está donde se dejó", "Can't undo {what}: it's no longer where it was left", what = what);
            let steps = match &deed {
                Deed::Steps(steps) => steps.clone(),
                Deed::Names(items, names) => {
                    let text = if rename::back(items, names) { tf!("Deshecho: {what}", "Undone: {what}", what = what) } else { t!("No se pudo: no ha cambiado ningún nombre", "It didn't work: no names were changed").into() };
                    return app.send(Event::Undone { text, again: None });
                }
                Deed::Job(id) => match copy::jobs_folder().map(|f| copy::trace(&f, id)) {
                    Some(copy::Trace::Done(steps)) => steps,
                    Some(copy::Trace::Running) => {
                        return app.send(Event::Undone { text: t!("Aún no ha terminado: cancélalo en la ventana de copias", "It hasn't finished yet: cancel it in the copies window").into(), again: Some(Undo { what, deed }) });
                    }
                    _ => return app.send(Event::Undone { text: nothing(), again: None }),
                },
            };
            let (text, again) = match undo::undo(window, &steps) {
                undo::Outcome::Done(0) => (tf!("Deshecho: {what}", "Undone: {what}", what = what), None),
                undo::Outcome::Done(1) => (tf!("Deshecho: {what}. 1 ya no estaba donde se dejó", "Undone: {what}. 1 wasn't where it was left", what = what), None),
                undo::Outcome::Done(missing) => (tf!("Deshecho: {what}. {missing} ya no estaban donde se dejaron", "Undone: {what}. {missing} weren't where they were left", what = what, missing = thousands(missing)), None),
                undo::Outcome::Nothing => (nothing(), None),
                undo::Outcome::Stopped => (tf!("No se ha deshecho del todo: {what}", "Not completely undone: {what}", what = what), Some(Undo { what, deed })),
            };
            app.send(Event::Undone { text, again });
        });
    }

    /// Los filtros de la búsqueda, en un menú. Elegir uno lo escribe en el cuadro.
    fn filter_menu(&self) {
        let text = text_in(self.search);
        let chosen = unsafe {
            let menu = CreatePopupMenu();
            let mut id = 1;
            for (title, key, choices) in filter::MENU {
                let part = CreatePopupMenu();
                let now = filter::value(&text, key);
                let mut any = false;
                for (label, value) in [(Text("Cualquiera", "Any"), Text("", ""))].iter().chain(choices) {
                    let on = now.map_or(value.is_empty(), |n| n == value.0 || n == value.1);
                    any |= on && !value.is_empty();
                    AppendMenuW(part, MF_STRING | if on { MF_CHECKED } else { 0 }, id, wide(label).as_ptr());
                    id += 1;
                }
                AppendMenuW(menu, MF_POPUP | if any { MF_CHECKED } else { 0 }, part as usize, wide(&title).as_ptr());
            }
            let mut r: RECT = zeroed();
            GetWindowRect(self.button(FILTER), &mut r);
            let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTALIGN, r.right, r.bottom + self.px(4), 0, self.window, null());
            DestroyMenu(menu);
            chosen as usize
        };
        self.apply_filter(chosen);
    }

    /// `chosen` cuenta las opciones del menú desde 1, con «Cualquiera» al principio de cada grupo.
    fn apply_filter(&self, chosen: usize) {
        let mut left = chosen;
        for (_, key, choices) in filter::MENU {
            if left > 0 && left <= choices.len() + 1 {
                let value = if left == 1 { "" } else { choices[left - 2].1.get() };
                let text = filter::with(&text_in(self.search), key, value);
                unsafe {
                    SetWindowTextW(self.search, wide(&text).as_ptr());
                    SetFocus(self.search);
                    SendMessageW(self.search, EM_SETSEL, usize::MAX, -1);
                    InvalidateRect(self.button(FILTER), null(), 0);
                }
                return;
            }
            left = left.saturating_sub(choices.len() + 1);
        }
    }

    /// En cada grupo de repetidos, elige todos menos el primero.
    fn pick_copies(&self) {
        let copies: Vec<usize> = {
            let rows = self.rows.borrow();
            let mut first: HashMap<Option<u64>, u32> = HashMap::new();
            for row in rows.iter() {
                let seq = first.entry(row.free).or_insert(row.seq);
                *seq = row.seq.min(*seq);
            }
            (0..rows.len()).filter(|i| first[&rows[*i].free] != rows[*i].seq).collect()
        };
        self.set_state(usize::MAX, 0, LVIS_SELECTED);
        copies.into_iter().for_each(|row| self.set_state(row, LVIS_SELECTED, LVIS_SELECTED));
        // Deja ver abajo cuántas son y cuánto ocupan.
        self.say("");
        unsafe { SetFocus(self.list) };
    }

    fn rename_many(&self) {
        let rows = self.chosen();
        self.release_for(&rows.iter().map(Row::path).collect::<Vec<_>>());
        if rows.iter().any(|r| r.folder.is_empty()) || rows.is_empty() {
            return;
        }
        rename::open(self.window, rows.iter().map(|r| (r.folder.clone(), r.name.clone(), r.dir)).collect());
    }

    /// Antes de lo que no tiene vuelta atrás. Entrar sin mirar es que no.
    fn sure(&self, question: &str) -> bool {
        let how = MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING;
        unsafe { MessageBoxW(self.window, wide(question).as_ptr(), tw!("Eliminar", "Delete"), how) == IDYES }
    }

    fn empty_bin(&self, root: Option<String>) {
        self.release_viewed_in_bin();
        let (app, window) = (self.app, self.window as isize);
        // Contar lo que hay puede tardar: la ventana no espera.
        undo::apart(move || {
            let Some(question) = trash::question(root.as_deref()) else {
                return app.send(Event::Undone { text: t!("La papelera está vacía", "The Recycle Bin is empty").into(), again: None });
            };
            if !undo::sure(window, &question) {
                return;
            }
            let text = match trash::empty(window, root.as_deref()) {
                Some(0) => t!("Papelera vaciada", "Recycle Bin emptied").to_owned(),
                Some(n) => tf!("Papelera vaciada, menos {n} en uso o sin permiso", "Recycle Bin emptied, except {n} in use or without permission", n = thousands(n)),
                None => t!("La papelera se quedó a medio vaciar", "The Recycle Bin was only partly emptied").to_owned(),
            };
            app.send(Event::Undone { text, again: None });
        });
    }

    fn release_viewed_in_bin(&self) {
        if self.viewed.borrow().as_ref().is_some_and(|v| v.0.to_lowercase().contains(r"\$recycle.bin\")) {
            self.release_viewed();
        }
    }

    /// Devuelve lo elegido a la carpeta en la que estaba.
    fn restore_chosen(&self) {
        let things: Vec<(String, String)> = self.chosen().iter().filter_map(|r| {
            let was = r.was.as_deref()?;
            let slash = if was.is_empty() || was.ends_with('\\') { "" } else { "\\" };
            Some((r.path(), if was.is_empty() { String::new() } else { format!("{was}{slash}{}", r.label) }))
        }).collect();
        let held = self.release_viewed();
        let (app, window) = (self.app, self.window as isize);
        undo::apart(move || {
            if held {
                thread::sleep(LET_GO);
            }
            let (steps, lost) = undo::give_back(window, &things);
            let count = steps.len();
            app.send(Event::Did(Undo::of(t!("restaurar", "restore"), steps)));
            let text = match (count, lost) {
                (0, _) => t!("No se ha restaurado nada", "Nothing was restored").into(),
                (1, 0) => t!("Restaurado donde estaba", "Restored to where it was").into(),
                (n, 0) => tf!("{n} elementos restaurados donde estaban", "{n} items restored to where they were", n = thousands(n)),
                (n, lost) => tf!("{n} restaurados; {lost} no han podido volver", "{n} restored; {lost} couldn't go back", n = thousands(n), lost = thousands(lost)),
            };
            app.send(Event::Undone { text, again: None });
        });
    }

    fn delete_now(&self) {
        let Some((paths, forever)) = self.deleting.take() else { return };
        let (app, window) = (self.app, self.window as isize);
        // Sin papelera es para siempre.
        if forever || !paths.iter().all(|p| undo::recycles(p)) {
            let question = match paths.as_slice() {
                [one] => {
                    let path = one.trim_end_matches('\\');
                    // En la papelera tiene otro nombre.
                    let label = self.rows.borrow().iter().find(|r| r.was.is_some() && r.path() == *one).map(|r| r.label.clone());
                    let name = label.unwrap_or_else(|| path.rsplit('\\').next().unwrap_or(path).to_owned());
                    tf!("¿Eliminar «{name}» para siempre? No se puede deshacer.", "Delete “{name}” forever? This can't be undone.", name = name)
                }
                all => tf!("¿Eliminar {n} elementos para siempre? No se puede deshacer.", "Delete {n} items forever? This can't be undone.", n = thousands(all.len())),
            };
            if self.sure(&question) {
                undo::apart(move || {
                    let all = undo::erase(window, &paths);
                    app.send(Event::Did(None));
                    if !all {
                        app.send(Event::Undone { text: t!("No se ha eliminado todo", "Not everything was deleted").into(), again: None });
                    }
                });
            }
            return;
        }
        undo::apart(move || app.send(Event::Did(Undo::of(t!("eliminar", "delete"), undo::recycle(window, &paths).1))));
    }

    /// El archivo que se está viendo es uno de esos, o está dentro de uno.
    fn viewed_in(&self, paths: &[String]) -> bool {
        self.viewed.borrow().as_ref().is_some_and(|v| within(&v.0, paths))
    }

    /// Suelta el archivo si un visor lo tiene abierto y se va a tocar. Lo que suena sigue si lo que se toca es otra cosa.
    fn release_for(&self, paths: &[String]) -> bool {
        (!self.preview.plays() || self.viewed_in(paths)) && self.release_viewed()
    }

    /// Suelta el archivo si un visor lo tiene abierto. Devuelve si hay que darle un momento.
    fn release_viewed(&self) -> bool {
        let held = self.preview.holds.load(std::sync::atomic::Ordering::SeqCst);
        if held {
            self.preview.clear("");
            *self.viewed.borrow_mut() = None;
        }
        held
    }

    /// El único elegido, si es un archivo.
    fn chosen_file(&self) -> Option<Row> {
        match self.selected().as_slice() {
            [one] => self.rows.borrow().get(*one).filter(|r| !r.dir).cloned(),
            _ => None,
        }
    }

    /// La X del reproductor: se para y se recoge. El panel que se dejó abierto a propósito se queda.
    fn close_player(&self) {
        // Si siguiera elegido, volvería a salir solo; así basta con elegirlo otra vez.
        if self.chosen_file().is_some() {
            self.set_state(usize::MAX, 0, LVIS_SELECTED);
        }
        self.preview.clear("");
        *self.viewed.borrow_mut() = None;
        self.large.set(false);
        self.auto.take();
        self.layout();
        self.view_chosen();
    }

    /// Lleva a la vista previa lo elegido, si está abierta y ha cambiado.
    fn view_chosen(&self) {
        if self.editing() || self.deleting.borrow().is_some() || self.sweeping() {
            return;
        }
        self.peek();
        if !(self.panel_open() || self.large.get()) {
            return;
        }
        // Lo que está puesto sigue hasta que se elija otro archivo: ni otra carpeta ni quedarse sin nada elegido lo quitan.
        if self.preview.plays() && self.chosen_file().is_none_or(|r| self.viewed.borrow().as_ref().is_some_and(|v| v.0 == r.path())) {
            return;
        }
        let row = match self.selected().as_slice() {
            [one] => self.rows.borrow().get(*one).cloned(),
            _ => None,
        };
        // Lo que ocupa una carpeta llega más tarde: volver a leerla por eso la devolvería al principio.
        let wanted = row.as_ref().map(|r| (r.path(), r.modified, r.size.filter(|_| !r.dir))).or(Some((String::new(), None, None)));
        if *self.viewed.borrow() == wanted {
            return;
        }
        *self.viewed.borrow_mut() = wanted;
        match row {
            Some(row) => {
                let next = self.neighbour();
                if media::is_song(&row.extension()) {
                    self.queue_songs(&row.path());
                }
                self.preview.show(row, next);
            }
            None if self.selected().is_empty() => self.preview.clear(t!("Elige un archivo para verlo", "Select a file to see it")),
            None => self.preview.clear(t!("Hay varios elegidos: elige uno para verlo", "Several files are selected: select one to see it")),
        }
    }

    /// Las canciones de donde está esta, en el orden de la lista: siguen sonando aunque se vaya a otra carpeta.
    fn queue_songs(&self, path: &str) {
        let song = |r: &&Row| !r.dir && media::is_song(&r.extension());
        let rows = self.rows.borrow();
        if rows.iter().filter(song).any(|r| r.path() == path) {
            *self.songs.borrow_mut() = rows.iter().filter(song).cloned().collect();
        }
    }

    /// Pasa a la siguiente o a la anterior, si la hay.
    fn other_song(&self, next: bool) {
        if !self.preview.plays() {
            return;
        }
        let Some(now) = self.viewed.borrow().as_ref().map(|v| v.0.clone()) else { return };
        // Con la carpeta a la vista manda como esté ahora: pudo cambiar el orden o haber canciones nuevas.
        self.queue_songs(&now);
        let songs = self.songs.borrow();
        let Some(at) = songs.iter().position(|r| r.path() == now) else { return };
        let there = |r: &&Row| std::path::Path::new(&r.path()).exists();
        let (row, then) = if next {
            let mut rest = songs[at + 1..].iter().filter(there);
            (rest.next().cloned(), rest.next().cloned())
        } else {
            (songs[..at].iter().rev().find(there).cloned(), None)
        };
        drop(songs);
        let Some(row) = row else { return };
        *self.viewed.borrow_mut() = Some((row.path(), row.modified, row.size));
        // La lista acompaña, salvo que la persona esté con otra cosa.
        let follows = !self.editing() && self.deleting.borrow().is_none() && !self.sweeping() && self.chosen_file().is_some_and(|r| r.path() == now);
        let place = follows.then(|| self.rows.borrow().iter().position(|r| r.path() == row.path())).flatten();
        self.preview.play(row, then);
        if let Some(place) = place {
            self.pick(place);
        }
    }

    /// El que probablemente se mirará después: el siguiente en la dirección en la que se va pasando.
    fn neighbour(&self) -> Option<Row> {
        let now = *self.selected().first()?;
        let back = self.viewed_row.replace(now) == now + 1;
        let next = if back { now.checked_sub(1)? } else { now + 1 };
        self.rows.borrow().get(next).filter(|r| !r.dir).cloned()
    }

    fn show_large(&self, on: bool) {
        if on && !self.preview.plays() && self.selected().len() != 1 {
            let Some(row) = self.focused() else { return };
            self.pick(row);
        }
        self.large.set(on);
        self.view_chosen();
        self.layout();
        self.drop_view();
    }

    /// Cerrada del todo: que no se quede ningún archivo abierto detrás, ni una foto ocupando memoria.
    fn drop_view(&self) {
        if !self.large.get() && !self.panel_open() {
            self.preview.clear("");
            *self.viewed.borrow_mut() = None;
        }
    }

    fn pick(&self, row: usize) {
        self.set_state(usize::MAX, 0, LVIS_SELECTED | LVIS_FOCUSED);
        self.set_state(row, LVIS_SELECTED | LVIS_FOCUSED, LVIS_SELECTED | LVIS_FOCUSED);
        unsafe {
            SendMessageW(self.list, LVM_SETSELECTIONMARK, 0, row as isize);
            SendMessageW(self.list, LVM_ENSUREVISIBLE, row, 0);
        }
    }

    fn show_thumbs(&self, on: bool) {
        if self.now() == Place::Computer {
            self.plain_drives.set(!on);
        } else {
            self.as_thumbs.set(on);
        }
        self.apply_view();
        unsafe {
            if let Some(row) = self.focused() {
                SendMessageW(self.list, LVM_ENSUREVISIBLE, row, 0);
            }
            InvalidateRect(self.list, null(), 1);
        }
        self.repaint_bars();
        unsafe { InvalidateRect(self.button(THUMBS), null(), 0) };
    }

    /// Pone la lista como toca en el sitio en el que está.
    fn apply_view(&self) {
        let view = match self.now() {
            Place::Computer if self.plain_drives.get() => View::List,
            Place::Computer => View::Tiles,
            _ if self.as_thumbs.get() => View::Thumbs,
            _ => View::List,
        };
        if self.view.replace(view) == view {
            return;
        }
        let how = match view {
            View::List => LV_VIEW_DETAILS,
            View::Thumbs => LV_VIEW_ICON,
            View::Tiles => LV_VIEW_TILE,
        };
        unsafe {
            SendMessageW(self.list, LVM_CANCELEDITLABEL, 0, 0);
            SendMessageW(self.list, LVM_SETVIEW, how as usize, 0);
            self.set_tile_size();
            InvalidateRect(self.list, null(), 1);
            InvalidateRect(self.button(THUMBS), null(), 0);
        }
    }

    fn set_tile_size(&self) {
        let info = LVTILEVIEWINFO { cbSize: size_of::<LVTILEVIEWINFO>() as u32, dwMask: LVTVIM_TILESIZE, dwFlags: LVTVIF_FIXEDSIZE, sizeTile: SIZE { cx: self.px(TILE.0), cy: self.px(TILE.1) }, ..unsafe { zeroed() } };
        unsafe { SendMessageW(self.list, LVM_SETTILEVIEWINFO, 0, &info as *const _ as isize) };
    }

    /// Los resultados no se vigilan como una carpeta: se repite la búsqueda tras tocar algo.
    fn search_again(&self) {
        if matches!(self.now(), Place::Search { .. }) || self.now().is_report() || self.in_bin() {
            unsafe { SetTimer(self.window, TIMER_RETRY, 700, None) };
        }
    }

    /// Quita de un informe lo que ya se ha borrado, sin volver a medirlo todo.
    fn check_report(&self) {
        if self.now().is_report() && !self.rows.borrow().is_empty() {
            self.app.still_there(self.turn.get(), self.rows.borrow().clone());
        }
    }

    /// Doble clic, Intro y «Abrir»: una foto se ve en grande aquí. Con «Abrir con» sigue saliendo a otro programa.
    fn open_chosen(&self) {
        let rows = self.chosen();
        // Lo borrado se mira, pero no se abre: para eso se restaura.
        if self.in_bin() {
            return self.show_large(true);
        }
        // Otro programa no podría leerlo, ni otra ventana entrar.
        if guard::covers(self.now().folder()) && !matches!(rows.as_slice(), [one] if one.dir) {
            return self.say(t!("Para abrirlo, cópialo antes a otra carpeta", "To open it, copy it to another folder first"));
        }
        if matches!(rows.as_slice(), [one] if !one.dir && crate::preview::is_picture(&one.extension())) {
            return self.show_large(true);
        }
        if let [one] = rows.as_slice()
            && !one.dir
            && one.extension() == "iso"
        {
            return self.mount_image(one.path());
        }
        self.open(rows.iter().map(|r| (r.path(), r.dir)).collect());
    }

    fn open(&self, targets: Vec<(String, bool)>) {
        if let [(path, true)] = targets.as_slice() {
            let inside = matches!(self.now(), Place::Sizes(_));
            return self.navigate(if inside { Place::Sizes(path.clone()) } else { Place::of(path) }, Move::New, None);
        }
        if targets.len() > 15 {
            return self.say(t!("Son demasiados para abrirlos a la vez: elige 15 como mucho", "Too many to open at once: select 15 at most"));
        }
        let app = self.app;
        // Fuera del hilo de la ventana: un disco dormido puede tardar segundos en responder.
        thread::spawn(move || {
            unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
            for (path, dir) in targets {
                let problem = if std::fs::symlink_metadata(&path).is_err() {
                    Some(t!("Ese archivo ya no está ahí", "That file is no longer there"))
                } else if dir {
                    new_window(&path).err().map(|_| t!("No se pudo abrir otra ventana", "Couldn't open another window"))
                } else {
                    let folder = Path::new(&path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                    (!execute(&path, "", &folder)).then_some(t!("Windows no pudo abrirlo", "Windows couldn't open it"))
                };
                app.send(Event::Opened { problem });
            }
        });
    }

    fn editing(&self) -> bool {
        unsafe { SendMessageW(self.list, LVM_GETEDITCONTROL, 0, 0) != 0 }
    }

    fn start_rename(&self) {
        let row = self.focused().filter(|i| self.selected().contains(i)).or_else(|| self.selected().first().copied());
        if let Some(row) = row {
            let path = self.rows.borrow().get(row).map(Row::path);
            self.release_for(path.as_slice());
            unsafe {
                SetFocus(self.list);
                SendMessageW(self.list, LVM_EDITLABELW, row, 0);
            }
        }
    }

    fn run_tasks(&self) {
        let tasks = self.tasks.take();
        for (row, name) in tasks {
            if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
                self.say(t!("Un nombre no puede llevar ninguno de estos caracteres:  \\ / : * ? \" < > |", "A name can't contain any of these characters:  \\ / : * ? \" < > |"));
                continue;
            }
            let (done, steps) = undo::rename(self.window as isize, &row.path(), &name);
            Undo::of(t!("cambiar el nombre", "rename"), steps).into_iter().for_each(|u| self.did(u));
            if done && self.now() != Place::Computer {
                self.search_again();
                if matches!(self.now(), Place::Folder(_)) {
                    self.refresh(Some(row.folder + &name));
                }
            }
        }
        if self.dirty.replace(false) {
            self.refresh(None);
        }
        self.view_chosen();
    }

    unsafe fn context_menu(&self, from: HWND, at: LPARAM) {
        unsafe {
            let mut point = POINT { x: at as i16 as i32, y: (at >> 16) as i16 as i32 };
            // Desde el teclado, Mayús es parte de la propia tecla: Mayús+F10.
            let shift = at != -1 && pressed(VK_SHIFT);
            if from == self.tree {
                let mut hit = TVHITTESTINFO { pt: point, ..zeroed() };
                ScreenToClient(self.tree, &mut hit.pt);
                SendMessageW(self.tree, TVM_HITTEST, 0, &mut hit as *mut _ as isize);
                let path = self.nodes.borrow().iter().flatten().find(|n| n.item == hit.hItem && hit.hItem != 0).map(|n| n.path.clone());
                let Some(path) = path.filter(|p| !p.is_empty()) else { return };
                self.tree_menu(point, path, shift);
                return;
            }
            let rows = self.chosen();
            if at == -1 {
                // Desde el teclado: junto a la fila activa.
                let mut area: RECT = zeroed();
                if let Some(row) = self.focused() {
                    area.left = LVIR_LABEL as i32;
                    SendMessageW(self.list, LVM_GETITEMRECT, row, &mut area as *mut _ as isize);
                }
                point = POINT { x: area.left + self.px(24), y: area.bottom };
                ClientToScreen(self.list, &mut point);
            } else {
                let mut head: RECT = zeroed();
                GetWindowRect(self.header, &mut head);
                if point.y < head.bottom {
                    return;
                }
            }
            if self.in_bin() {
                return self.bin_menu(point, rows.len());
            }
            if rows.is_empty() {
                return self.background_menu(point);
            }
            if guard::covers(self.now().folder()) {
                return self.guarded_menu(point, matches!(rows.as_slice(), [one] if one.dir));
            }
            self.list_menu(point, rows, shift);
        }
    }

    /// El menú de lo elegido. Sale al momento: no espera a lo que añaden otros programas, que queda en «Más opciones».
    fn list_menu(&self, at: POINT, rows: Vec<Row>, shift: bool) {
        let computer = self.now() == Place::Computer;
        let one = if let [one] = rows.as_slice() { Some((one, one.path(), one.extension())) } else { None };
        let folder = one.as_ref().filter(|o| o.0.dir).map(|o| o.1.as_str());
        let file = one.as_ref().filter(|o| !o.0.dir).map(|o| (o.1.as_str(), o.2.as_str()));
        let image = file.filter(|f| mount::is_mountable(f.1)).map(|f| f.0);
        let mounted = image.is_some_and(mount::is_mounted);
        let pin = folder.and_then(|f| self.pin_text(f));
        let entries = tidy(&[
            (true, OPEN, t!("Abrir\tEntrar", "Open\tEnter")),
            (file.is_some(), OPEN_WITH, t!("Abrir con", "Open with")),
            (file.is_some_and(|f| matches!(f.1, "exe" | "bat" | "cmd")), AS_ADMIN, t!("Ejecutar como administrador", "Run as administrator")),
            (folder.is_some(), OPEN_TAB, t!("Abrir en otra pestaña", "Open in another tab")),
            (true, 0, ""),
            (image.is_some() && !mounted, MOUNT, t!("Montar", "Mount")),
            (mounted, UNMOUNT, t!("Desmontar", "Unmount")),
            (computer && folder.is_some_and(mount::can_eject), EJECT, t!("Expulsar", "Eject")),
            (computer && folder.is_some_and(is_system), CLEAN, t!("Limpiar el disco…", "Clean up the disk…")),
            (computer && folder.is_some_and(is_system), PROGRAMS, t!("Desinstalar programas…", "Uninstall programs…")),
            (self.allowed(UNPACK), UNPACK, t!("Extraer aquí", "Extract here")),
            (self.allowed(UNPACK_TO), UNPACK_TO, t!("Extraer en…", "Extract to…")),
            (true, 0, ""),
            (!computer, CUT, t!("Cortar\tCtrl+X", "Cut\tCtrl+X")),
            (!computer, COPY, t!("Copiar\tCtrl+C", "Copy\tCtrl+C")),
            (folder.is_some() && can_paste(), PASTE_INTO, t!("Pegar dentro", "Paste into it")),
            (true, COPY_PATH, t!("Copiar la ruta\tCtrl+Mayús+C", "Copy path\tCtrl+Shift+C")),
            (self.allowed(COPY_ACROSS), COPY_ACROSS, t!("Copiar al otro lado", "Copy to the other side")),
            (self.allowed(MOVE_ACROSS), MOVE_ACROSS, t!("Mover al otro lado", "Move to the other side")),
            (true, 0, ""),
            (!computer, RENAME, t!("Cambiar nombre\tF2", "Rename\tF2")),
            (!computer, DELETE, t!("Eliminar\tSupr", "Delete\tDel")),
            (true, 0, ""),
            (self.allowed(PACK), PACK, t!("Comprimir en ZIP", "Compress to ZIP")),
            (self.allowed(MAKE_ISO), MAKE_ISO, t!("Crear imagen ISO", "Create ISO image")),
            (folder.is_some(), SIZES, t!("Ver qué ocupa espacio", "See what takes up space")),
            (folder.is_some(), TWINS, t!("Buscar duplicados", "Find duplicates")),
            (self.allowed(PICK_COPIES), PICK_COPIES, t!("Elegir las copias", "Select the copies")),
            (pin.is_some(), PIN, pin.unwrap_or_default()),
            (true, 0, ""),
            (true, PROPERTIES, t!("Propiedades\tAlt+Entrar", "Properties\tAlt+Enter")),
            (true, MORE, t!("Más opciones de Windows…\tMayús+clic derecho", "More Windows options…\tShift+right-click")),
        ]);
        if shift {
            // Lo que ya trae el de Windows no se repite.
            let ours = |id| !matches!(id, 0 | OPEN | OPEN_WITH | AS_ADMIN | CUT | COPY | PASTE_INTO | COPY_PATH | RENAME | DELETE | PROPERTIES | MORE);
            let extras: Vec<(usize, &str)> = entries.into_iter().filter(|e| ours(e.0)).collect();
            return self.windows_menu(at, &rows, true, &extras);
        }
        match self.pick_from(at, &entries, file.map(|f| f.0), &|_| true) {
            0 => {}
            MORE => self.windows_menu(at, &rows, false, &[]),
            PASTE_INTO => self.paste(folder.unwrap_or_default().to_owned()),
            AS_ADMIN => {
                let path = file.unwrap_or_default().0.to_owned();
                // Windows pide permiso: la ventana no espera.
                thread::spawn(move || {
                    let folder = Path::new(&path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                    unsafe { ShellExecuteW(null_mut(), w!("runas"), wide(&path).as_ptr(), null(), wide(&folder).as_ptr(), SW_SHOWNORMAL) };
                });
            }
            id if id >= shell::APPS => {
                if !shell::open_with(self.window as isize, id, file.unwrap_or_default().0) {
                    self.say(t!("Windows no pudo abrirlo", "Windows couldn't open it"));
                }
            }
            command => self.command(command),
        }
    }

    /// El menú de lo borrado, o el del fondo si no hay nada elegido.
    fn bin_menu(&self, at: POINT, chosen: usize) {
        let entries = tidy(&[
            (chosen > 0, RESTORE, t!("Restaurar", "Restore")),
            (chosen == 1, ORIGIN, t!("Ir a la carpeta en la que estaba", "Go to the folder it was in")),
            (chosen == 1, OPEN, t!("Ver\tEspacio", "View\tSpace")),
            (true, 0, ""),
            (chosen > 0, DELETE, t!("Eliminar para siempre\tSupr", "Delete forever\tDel")),
            (true, EMPTY_BIN, t!("Vaciar la papelera…", "Empty Recycle Bin…")),
            (true, 0, ""),
            (chosen == 0, UNDO, t!("Deshacer\tCtrl+Z", "Undo\tCtrl+Z")),
            (chosen == 0, REFRESH, t!("Actualizar\tF5", "Refresh\tF5")),
        ]);
        unsafe { self.own_menu(at, &entries) };
    }

    fn tree_menu(&self, at: POINT, path: String, shift: bool) {
        if folder::is_bin(&path) {
            let entries = [(OPEN, t!("Abrir", "Open")), (OPEN_TAB, t!("Abrir en otra pestaña", "Open in another tab")), (0, ""), (EMPTY_BIN, t!("Vaciar la papelera…", "Empty Recycle Bin…"))];
            return match self.pick_from(at, &entries, None, &|_| true) {
                OPEN => self.navigate(Place::Bin, Move::New, None),
                OPEN_TAB => self.new_tab(Place::Bin),
                EMPTY_BIN => self.empty_bin(None),
                _ => {}
            };
        }
        // Un disco de red o un CD no se miden: las suyas son las de Windows.
        let measured = path.len() > 3 || disk::handles(&path);
        let (pin, looks) = (self.pin_text(&path), guard::covers(&path));
        let entries = tidy(&[
            (true, OPEN, t!("Abrir", "Open")),
            (true, OPEN_TAB, t!("Abrir en otra pestaña", "Open in another tab")),
            (true, 0, ""),
            (path.len() == 3 && mount::can_eject(&path), EJECT, t!("Expulsar", "Eject")),
            (!looks && can_paste(), PASTE_INTO, t!("Pegar dentro", "Paste into it")),
            (true, COPY_PATH, t!("Copiar la ruta", "Copy path")),
            (true, 0, ""),
            (!looks, SIZES, t!("Ver qué ocupa espacio", "See what takes up space")),
            (!looks, TWINS, t!("Buscar duplicados", "Find duplicates")),
            // Una favorita que ya no existe también se tiene que poder quitar.
            (pin.is_some(), PIN, pin.unwrap_or_default()),
            (true, 0, ""),
            (!looks, PROPERTIES, t!("Propiedades", "Properties")),
            (!looks, MORE, t!("Más opciones de Windows…\tMayús+clic derecho", "More Windows options…\tShift+right-click")),
        ]);
        let mut chosen = if shift && !looks { MORE } else { self.pick_from(at, &entries, None, &|_| true) };
        if chosen == MORE {
            let extras: Vec<(usize, &str)> = if shift { entries.into_iter().filter(|e| matches!(e.0, OPEN_TAB | SIZES | TWINS | PIN)).collect() } else { vec![] };
            let own: &[&str] = if measured { &["open", "properties", OWN_VERB] } else { &["open", OWN_VERB] };
            chosen = match shell::popup(self.window as isize, std::slice::from_ref(&path), at.x, at.y, shift, own, &extras) {
                Chosen::Verb(verb) if verb == "properties" => PROPERTIES,
                Chosen::Verb(_) => OPEN,
                Chosen::Extra(id) => id,
                Chosen::Handled => 0,
                Chosen::Missing => return self.say(t!("Esa carpeta ya no está ahí", "That folder is no longer there")),
            };
        }
        match chosen {
            OPEN => self.navigate(Place::of(&path), Move::New, None),
            OPEN_TAB => self.new_tab(Place::of(&path)),
            EJECT => self.eject(path),
            PASTE_INTO => self.paste(path),
            COPY_PATH => drop(shell::offer(&[path], true)),
            SIZES => self.navigate(Place::Sizes(path), Move::New, None),
            TWINS => self.navigate(Place::Twins(path), Move::New, None),
            PIN => self.turn_pin(&path),
            PROPERTIES if measured => disk::open(self.window, self.app, &[path]),
            PROPERTIES => drop(shell::verb(self.window as isize, &[path], "properties", false)),
            _ => {}
        }
    }

    /// El menú completo de Windows. Tarda lo que tarden los programas que se añaden a él.
    fn windows_menu(&self, at: POINT, rows: &[Row], shift: bool, extras: &[(usize, &str)]) {
        let paths: Vec<String> = rows.iter().map(Row::path).collect();
        // El menú sobre el vídeo que se está viendo no lo para: eliminar y cambiar el nombre ya lo sueltan. Con Mayús, elimina Windows.
        let same = matches!(paths.as_slice(), [one] if self.viewed.borrow().as_ref().is_some_and(|v| v.0 == *one));
        if shift || !same || !self.preview.plays() {
            self.release_for(&paths);
        }
        let computer = self.now() == Place::Computer;
        let mine: Vec<&str> = [("open", true), (OWN_VERB, true), ("rename", !computer), ("delete", !computer && !shift), ("properties", self.own_properties())].into_iter().filter(|v| v.1).map(|v| v.0).collect();
        match shell::popup(self.window as isize, &paths, at.x, at.y, shift, &mine, extras) {
            Chosen::Extra(command) => self.command(command),
            Chosen::Verb(verb) if verb == "rename" => self.command(RENAME),
            Chosen::Verb(verb) if verb == "delete" => self.command(DELETE),
            Chosen::Verb(verb) if verb == "properties" => self.command(PROPERTIES),
            Chosen::Verb(_) => self.open_chosen(),
            Chosen::Handled | Chosen::Missing => self.search_again(),
        }
    }

    /// Windows no puede preparar su menú de algo que no ve: sale uno con lo que sí se puede.
    unsafe fn guarded_menu(&self, at: POINT, folder: bool) {
        let entries = [
            (folder, OPEN, t!("Abrir", "Open")),
            (folder, OPEN_TAB, t!("Abrir en otra pestaña", "Open in another tab")),
            (true, COPY, t!("Copiar\tCtrl+C", "Copy\tCtrl+C")),
            (self.allowed(COPY_ACROSS), COPY_ACROSS, t!("Copiar al otro lado", "Copy to the other side")),
            (true, COPY_PATH, t!("Copiar la ruta\tCtrl+Mayús+C", "Copy path\tCtrl+Shift+C")),
        ];
        let entries: Vec<(usize, &str)> = entries.into_iter().filter(|e| e.0).map(|e| (e.1, e.2)).collect();
        unsafe { self.own_menu(at, &entries) };
    }

    unsafe fn background_menu(&self, at: POINT) {
        unsafe {
            let undo = self.undo.borrow().last().map_or(t!("Deshacer\tCtrl+Z", "Undo\tCtrl+Z").into(), |u| tf!("Deshacer {what}\tCtrl+Z", "Undo {what}\tCtrl+Z", what = u.what));
            let entries = [
                (NEW_FOLDER, t!("Nueva carpeta\tCtrl+Mayús+N", "New folder\tCtrl+Shift+N")),
                (PASTE, t!("Pegar\tCtrl+V", "Paste\tCtrl+V")),
                (UNDO, &undo),
                (0, ""),
                (REFRESH, t!("Actualizar\tF5", "Refresh\tF5")),
                (TERMINAL, t!("Abrir terminal aquí", "Open terminal here")),
                (0, ""),
                (SIZES, if self.leaves_sizes() { t!("Dejar de ver qué ocupa espacio", "Stop seeing what takes up space") } else { t!("Ver qué ocupa espacio", "See what takes up space") }),
                (TWINS, t!("Buscar duplicados", "Find duplicates")),
                (0, ""),
                (EMPTY_BIN, t!("Vaciar la papelera…", "Empty Recycle Bin…")),
                (CLEAN, t!("Limpiar el disco…", "Clean up the disk…")),
                (PROGRAMS, t!("Desinstalar programas…", "Uninstall programs…")),
                (0, ""),
                (PROPERTIES, t!("Propiedades\tAlt+Entrar", "Properties\tAlt+Enter")),
                (0, ""),
                (SETTINGS, t!("Ajustes de Rastro\tCtrl+,", "Rastro settings\tCtrl+,")),
            ];
            self.own_menu(at, &entries);
        }
    }

    unsafe fn own_menu(&self, at: POINT, entries: &[(usize, &str)]) {
        let command = self.pick_from(at, entries, None, &|id| self.allowed(id));
        self.command(command);
    }

    /// Enseña un menú y devuelve lo elegido, o 0. `file`: de qué archivo es «Abrir con».
    fn pick_from(&self, at: POINT, entries: &[(usize, &str)], file: Option<&str>, on: &dyn Fn(usize) -> bool) -> usize {
        unsafe {
            let menu = CreatePopupMenu();
            for &(id, text) in entries {
                let (how, id) = match id {
                    0 => (MF_SEPARATOR, 0),
                    // Se llena al abrirlo, que es cuando hace falta.
                    OPEN_WITH => (MF_POPUP, shell::apps_menu(file.unwrap_or_default()) as usize),
                    id => (MF_STRING | if on(id) { 0 } else { MF_GRAYED }, id),
                };
                AppendMenuW(menu, how, id, wide(text).as_ptr());
            }
            let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, at.x, at.y, 0, self.window, null()) as usize;
            DestroyMenu(menu);
            chosen
        }
    }

    /// Atajos de teclado y botones laterales del ratón. Devuelve si el mensaje ya está atendido.
    fn key(&self, message: &MSG) -> bool {
        if message.message == WM_XBUTTONUP {
            self.command(if message.wParam >> 16 == 1 { BACK } else { FORWARD });
            return true;
        }
        if !matches!(message.message, WM_KEYDOWN | WM_SYSKEYDOWN) {
            return false;
        }
        let (key, control, shift, alt) = (message.wParam as u16, pressed(VK_CONTROL), pressed(VK_SHIFT), pressed(VK_MENU));
        if key == VK_ESCAPE && self.sweep_cancel() {
            return true;
        }
        let focus = unsafe { GetFocus() };
        let (in_list, in_text) = (focus == self.list, focus == self.address || focus == self.search);
        // Mientras se escribe un nombre, todo es para ese cuadro.
        if !in_list && !in_text && focus != self.tree && !self.buttons.contains(&focus) {
            return false;
        }
        // Al escribir para saltar a un nombre, el espacio es una letra más.
        let typing = message.time.wrapping_sub(self.typed_at.get()) < 1000;
        if in_list && !control && !alt && (0x30..=0x5A).contains(&key) {
            self.typed_at.set(message.time);
        }
        const P: u16 = b'P' as u16;
        const ICONS: u16 = b'2' as u16;
        const DETAILS: u16 = b'6' as u16;
        const D: u16 = b'D' as u16;
        const F: u16 = b'F' as u16;
        const L: u16 = b'L' as u16;
        const N: u16 = b'N' as u16;
        const A: u16 = b'A' as u16;
        const C: u16 = b'C' as u16;
        const V: u16 = b'V' as u16;
        const X: u16 = b'X' as u16;
        const T: u16 = b'T' as u16;
        const W: u16 = b'W' as u16;
        const Z: u16 = b'Z' as u16;
        const S: u16 = b'S' as u16;
        match key {
            VK_LEFT if alt => self.command(BACK),
            VK_RIGHT if alt => self.command(FORWARD),
            VK_UP if alt => self.command(UP),
            VK_RETURN if alt => self.command(PROPERTIES),
            D if alt => self.edit_address(),
            P if alt => self.command(PANEL),
            S if alt => self.command(SPLIT),
            _ if alt => return false,
            VK_F5 => self.command(REFRESH),
            VK_OEM_COMMA if control => self.command(SETTINGS),
            L if control => self.edit_address(),
            F if control => self.focus_search(),
            VK_F3 => self.focus_search(),
            T if control => self.command(NEW_TAB),
            W if control => self.command(CLOSE_TAB),
            VK_TAB if control => {
                let count = self.tabs.borrow().len();
                self.go_to_tab((self.tab.get() + if shift { count - 1 } else { 1 }) % count);
            }
            VK_F6 if self.split.get() => unsafe {
                SetFocus(self.pane(1 - self.front.get()).list);
            },
            N if control && shift => self.command(NEW_FOLDER),
            N if control => {
                let _ = new_window(self.now().folder());
            }
            VK_TAB => unsafe {
                let next = GetNextDlgTabItem(self.window, focus, shift as i32);
                SetFocus(next);
            },
            VK_RETURN if focus == self.address => {
                let path = folder::typed_path(&text_in(self.address));
                unsafe { SetFocus(self.list) };
                self.navigate(Place::of(&path), Move::New, None);
            }
            VK_ESCAPE if focus == self.address => unsafe {
                SetFocus(self.list);
            },
            VK_ESCAPE if focus == self.search => unsafe {
                SetWindowTextW(self.search, w!(""));
                SetFocus(self.list);
            },
            VK_RETURN | VK_DOWN if focus == self.search => {
                if self.selected().is_empty() && !self.rows.borrow().is_empty() {
                    self.set_state(0, LVIS_SELECTED | LVIS_FOCUSED, LVIS_SELECTED | LVIS_FOCUSED);
                }
                unsafe { SetFocus(self.list) };
            }
            VK_ESCAPE if focus == self.button(NOW) || focus == self.button(LATER) => self.command(LATER),
            VK_RETURN if self.buttons.contains(&focus) => unsafe {
                SendMessageW(focus, BM_CLICK, 0, 0);
            },
            _ if !in_list => return false,
            VK_SPACE if !control && !typing => self.show_large(!self.large.get()),
            VK_ESCAPE if self.large.get() => self.show_large(false),
            VK_PRIOR | VK_NEXT | VK_HOME | VK_END if self.large.get() => unsafe {
                PostMessageW(self.preview.window(), WM_KEYDOWN, key as usize, 0);
            },
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN if self.large.get() => {
                let count = self.rows.borrow().len();
                let step = if matches!(key, VK_LEFT | VK_UP) { -1 } else { 1 };
                if let Some(next) = self.focused().and_then(|at| at.checked_add_signed(step)).filter(|at| *at < count) {
                    self.pick(next);
                }
            }
            ICONS if control && shift => self.show_thumbs(true),
            DETAILS if control && shift => self.show_thumbs(false),
            VK_RETURN => self.command(OPEN),
            VK_BACK => self.command(BACK),
            VK_F2 => self.command(RENAME),
            VK_DELETE => self.command(if shift { DELETE_FOREVER } else { DELETE }),
            VK_ESCAPE => self.set_state(usize::MAX, 0, LVIS_SELECTED),
            A if control => self.set_state(usize::MAX, LVIS_SELECTED, LVIS_SELECTED),
            C if control && shift => self.command(COPY_PATH),
            C if control => self.command(COPY),
            X if control => self.command(CUT),
            V if control => self.command(PASTE),
            Z if control && !shift => self.command(UNDO),
            _ => return false,
        }
        true
    }

    fn focus_search(&self) {
        unsafe {
            SetFocus(self.search);
            SendMessageW(self.search, EM_SETSEL, 0, -1);
        }
    }
}

// Panel de navegación.
impl Ui {
    fn fill_tree(&self, home: &Receiver<Known>) {
        let labels = [t!("Escritorio", "Desktop"), t!("Descargas", "Downloads"), t!("Documentos", "Documents"), t!("Imágenes", "Pictures"), t!("Música", "Music"), t!("Vídeos", "Videos")];
        let paths = match home.recv() {
            Ok(Known::Paths(paths, desktop)) => {
                if let (Some(path), Some(icon)) = (&paths[0], desktop) {
                    self.own_icons.borrow_mut().insert(path.clone(), Some(icon));
                }
                paths
            }
            _ => HOME.map(known_folder),
        };
        // Los que ya estén; los demás llegan luego, como cualquier otro.
        for known in home.try_iter() {
            if let Known::Icon(path, icon) = known {
                self.own_icons.borrow_mut().insert(path, Some(icon));
            }
        }
        for (label, path) in labels.into_iter().zip(paths) {
            if let Some(path) = path {
                self.add_node(None, label, path, false);
            }
        }
        for path in settings::favorites() {
            self.add_favorite(path);
        }
        let computer = self.add_node(None, t!("Este equipo", "This PC"), String::new(), true);
        self.computer.set(computer);
        self.add_node(None, &Place::Bin.title(), folder::BIN.into(), false);
        self.app.branch(computer as isize, String::new());
        self.tree_icons();
    }

    /// Debajo de las carpetas de siempre y de las otras fijadas.
    fn add_favorite(&self, path: String) {
        let label = Place::of(&path).title();
        let index = self.add_node_after(None, &label, path, false, self.last_top());
        if let Some(Some(node)) = self.nodes.borrow_mut().get_mut(index) {
            node.pinned = true;
        }
    }

    /// La última de arriba, sin contar «Este equipo» ni la papelera.
    fn last_top(&self) -> HTREEITEM {
        let nodes = self.nodes.borrow();
        let mut tops = nodes.iter().flatten().filter(|n| n.parent.is_none() && !n.path.is_empty() && !folder::is_bin(&n.path));
        tops.next_back().map_or(TVI_FIRST, |n| n.item)
    }

    /// Si ya está arriba: la fijó la persona, o es de las de siempre.
    fn pinned(&self, path: &str) -> Option<bool> {
        self.nodes.borrow().iter().flatten().find(|n| n.parent.is_none() && n.path.eq_ignore_ascii_case(path)).map(|n| n.pinned)
    }

    /// Lo que se ofrece para una carpeta: fijarla, soltarla o nada.
    fn pin_text(&self, path: &str) -> Option<&'static str> {
        match self.pinned(path) {
            _ if path.len() <= 3 => None,
            None => Some(t!("Añadir a favoritos", "Add to favorites")),
            Some(true) => Some(t!("Quitar de favoritos", "Remove from favorites")),
            Some(false) => None,
        }
    }

    fn turn_pin(&self, path: &str) {
        let on = match self.pinned(path) {
            None => true,
            Some(true) => false,
            Some(false) => return,
        };
        if !settings::set_favorite(path, on) {
            return self.say(t!("No se pudo guardar el cambio", "Couldn't save the change"));
        }
        if on {
            self.add_favorite(path.to_owned());
        } else {
            let mut nodes = self.nodes.borrow_mut();
            let node = nodes.iter_mut().find(|n| n.as_ref().is_some_and(|n| n.pinned && n.path.eq_ignore_ascii_case(path))).and_then(Option::take);
            // Al borrarla, el árbol avisa de que cambia la selección.
            drop(nodes);
            if let Some(node) = node {
                unsafe { SendMessageW(self.tree, TVM_DELETEITEM, 0, node.item) };
            }
        }
        self.mark_in_tree(&self.now());
    }

    fn add_node(&self, parent: Option<usize>, label: &str, path: String, children: bool) -> usize {
        self.add_node_after(parent, label, path, children, TVI_LAST)
    }

    fn add_node_after(&self, parent: Option<usize>, label: &str, path: String, children: bool, after: HTREEITEM) -> usize {
        let index = self.nodes.borrow().len();
        let above = parent.and_then(|p| self.nodes.borrow()[p].as_ref().map(|n| n.item)).unwrap_or(TVI_ROOT);
        let image = self.image(self.node_icon(&path));
        let mut text = wide(label);
        let item = unsafe {
            let mut insert: TVINSERTSTRUCTW = zeroed();
            insert.hParent = above;
            insert.hInsertAfter = after;
            insert.Anonymous.item = TVITEMW {
                mask: TVIF_TEXT | TVIF_IMAGE | TVIF_SELECTEDIMAGE | TVIF_PARAM | TVIF_CHILDREN,
                pszText: text.as_mut_ptr(),
                iImage: image,
                iSelectedImage: image,
                cChildren: children as i32,
                lParam: index as isize,
                ..zeroed()
            };
            SendMessageW(self.tree, TVM_INSERTITEMW, 0, &insert as *const _ as isize)
        };
        self.nodes.borrow_mut().push(Some(Node { path, label: label.to_owned(), item, parent, loaded: false, pinned: false }));
        index
    }

    /// Las carpetas conocidas y los discos tienen icono propio; las demás, el de carpeta.
    fn node_icon(&self, path: &str) -> i32 {
        if path.is_empty() || folder::is_bin(path) {
            return unsafe {
                let mut info: SHSTOCKICONINFO = zeroed();
                info.cbSize = size_of::<SHSTOCKICONINFO>() as u32;
                SHGetStockIconInfo(if path.is_empty() { SIID_DESKTOPPC } else { SIID_RECYCLER }, SHGSI_SYSICONINDEX | SHGSI_SMALLICON, &mut info);
                info.iSysImageIndex
            };
        }
        let special = path.len() == 3 || self.nodes.borrow().iter().flatten().any(|n| n.parent.is_none() && n.path == path) || self.computer.get() == 0;
        let own = if special { self.own_icon(path) } else { None };
        own.unwrap_or_else(|| self.kind(&Row { dir: true, ..Default::default() }).0)
    }

    fn set_tree_image(&self, item: HTREEITEM, image: i32) {
        let info = TVITEMW { mask: TVIF_IMAGE | TVIF_SELECTEDIMAGE, hItem: item, iImage: image, iSelectedImage: image, ..unsafe { zeroed() } };
        unsafe { SendMessageW(self.tree, TVM_SETITEMW, 0, &info as *const _ as isize) };
    }

    /// Al cambiar la escala, la lista de imágenes es otra.
    fn tree_icons(&self) {
        let nodes: Vec<_> = self.nodes.borrow().iter().flatten().map(|n| (n.item, n.path.clone())).collect();
        for (item, path) in nodes {
            self.set_tree_image(item, self.image(self.node_icon(&path)));
        }
    }

    /// Pone su nombre a los discos que tardaron en decirlo.
    fn relabel(&self, parent: usize, fresh: &[(String, String)]) {
        let mut renamed = Vec::new();
        for node in self.nodes.borrow_mut().iter_mut().flatten().filter(|n| n.parent == Some(parent)) {
            if let Some((label, _)) = fresh.iter().find(|(label, path)| *path == node.path && *label != node.label) {
                node.label = label.clone();
                renamed.push((node.item, label.clone()));
            }
        }
        for (item, label) in &renamed {
            let mut text = wide(label);
            let info = TVITEMW { mask: TVIF_TEXT, hItem: *item, pszText: text.as_mut_ptr(), ..unsafe { zeroed() } };
            unsafe { SendMessageW(self.tree, TVM_SETITEMW, 0, &info as *const _ as isize) };
        }
        if !renamed.is_empty() {
            self.repaint_bars();
        }
    }

    fn branch(&self, node: usize, children: Vec<(String, String)>) {
        if self.nodes.borrow().get(node).and_then(|n| n.as_ref()).is_some_and(|n| n.loaded) {
            return self.relabel(node, &children);
        }
        let Some(item) = self.nodes.borrow().get(node).and_then(|n| n.as_ref()).filter(|n| !n.loaded).map(|n| n.item) else { return };
        unsafe {
            SendMessageW(self.tree, WM_SETREDRAW, 0, 0);
            let some = !children.is_empty();
            for (label, path) in children {
                self.add_node(Some(node), &label, path, true);
            }
            self.set_children(item, some);
            if let Some(Some(node)) = self.nodes.borrow_mut().get_mut(node) {
                node.loaded = true;
            }
            if some {
                SendMessageW(self.tree, TVM_EXPAND, TVE_EXPAND as usize, item);
            }
            SendMessageW(self.tree, WM_SETREDRAW, 1, 0);
            InvalidateRect(self.tree, null(), 1);
        }
        self.mark_in_tree(&self.now());
        self.repaint_bars();
    }

    fn set_children(&self, item: HTREEITEM, some: bool) {
        let info = TVITEMW { mask: TVIF_CHILDREN, hItem: item, cChildren: some as i32, ..unsafe { zeroed() } };
        unsafe { SendMessageW(self.tree, TVM_SETITEMW, 0, &info as *const _ as isize) };
    }

    /// Olvida lo que cuelga de un nodo: al volver a abrirlo se lee de nuevo.
    fn prune(&self, node: usize) {
        let mut nodes = self.nodes.borrow_mut();
        let mut gone = HashSet::from([node]);
        // Los hijos siempre se añaden después que su padre.
        for i in node + 1..nodes.len() {
            if nodes[i].as_ref().and_then(|n| n.parent).is_some_and(|p| gone.contains(&p)) {
                gone.insert(i);
                nodes[i] = None;
            }
        }
        if let Some(node) = &mut nodes[node] {
            node.loaded = false;
        }
    }

    fn reload_drives(&self) {
        let computer = self.computer.get();
        if !standby::is_waiting() {
            self.each(|| {
                if self.now() == Place::Computer {
                    self.refresh(None);
                }
            });
        }
        let Some(item) = self.nodes.borrow()[computer].as_ref().map(|n| n.item) else { return };
        self.prune(computer);
        unsafe { SendMessageW(self.tree, TVM_EXPAND, (TVE_COLLAPSE | TVE_COLLAPSERESET) as usize, item) };
        self.set_children(item, true);
        self.app.branch(computer as isize, String::new());
    }

    fn mark_in_tree(&self, place: &Place) {
        // Si está arriba y también dentro de un disco, se marca arriba.
        let item = self.nodes.borrow().iter().flatten().filter(|n| n.path.eq_ignore_ascii_case(place.folder())).min_by_key(|n| n.parent.is_some()).map_or(0, |n| n.item);
        unsafe { SendMessageW(self.tree, TVM_SELECTITEM, TVGN_CARET as usize, item) };
    }

    unsafe fn tree_notify(&self, header: *const NMHDR) -> LRESULT {
        unsafe {
            let info = &*(header as *const NMTREEVIEWW);
            match (*header).code {
                TVN_ITEMEXPANDINGW if info.action & TVE_EXPAND != 0 => {
                    let node = info.itemNew.lParam as usize;
                    let path = self.nodes.borrow().get(node).and_then(|n| n.as_ref()).filter(|n| !n.loaded).map(|n| n.path.clone());
                    if let Some(path) = path {
                        self.app.branch(node as isize, path);
                        return 1;
                    }
                }
                TVN_ITEMEXPANDEDW if info.action & 3 == TVE_COLLAPSE && info.action & TVE_COLLAPSERESET == 0 => {
                    let node = info.itemNew.lParam as usize;
                    self.prune(node);
                    SendMessageW(self.tree, TVM_EXPAND, (TVE_COLLAPSE | TVE_COLLAPSERESET) as usize, info.itemNew.hItem);
                    self.set_children(info.itemNew.hItem, true);
                }
                // Sin acción de la persona, la selección solo refleja dónde se está.
                TVN_SELCHANGEDW if info.action == TVC_BYMOUSE || info.action == TVC_BYKEYBOARD => {
                    let path = self.nodes.borrow().get(info.itemNew.lParam as usize).and_then(|n| n.as_ref()).map(|n| n.path.clone());
                    if let Some(path) = path {
                        self.navigate(Place::of(&path), Move::New, None);
                    }
                }
                _ => {}
            }
            0
        }
    }
}

// Avisos de los controles.
impl Ui {
    fn cell(&self, row: &Row, column: usize) -> String {
        let Some(column) = self.columns.get().and_then(|kind| COLUMNS[kind].get(column)) else { return String::new() };
        match column.key {
            Key::Name => row.shown().to_owned(),
            Key::Folder if row.place().len() > 3 => row.place().trim_end_matches('\\').to_owned(),
            Key::Folder => row.place().to_owned(),
            Key::Modified => row.modified.map(style::date).unwrap_or_default(),
            Key::Kind => self.kind(row).1,
            Key::Size if !row.folder.is_empty() && !row.dir => row.size.map(style::kilobytes).unwrap_or_default(),
            Key::Size => row.size.map(style::short_size).unwrap_or_default(),
            Key::Free => row.free.map(style::short_size).unwrap_or_default(),
            Key::Weight => row.size.map(style::short_size).unwrap_or_default(),
            Key::Share => row.free.map(|part| format!("{},{} %", part / 10, part % 10)).unwrap_or_default(),
            Key::Group => row.free.map(|group| group.to_string()).unwrap_or_default(),
            Key::Relevance => String::new(),
        }
    }

    unsafe fn list_notify(&self, header: *const NMHDR) -> LRESULT {
        unsafe {
            match (*header).code {
                LVN_GETDISPINFOW => {
                    let item = &mut (*(header as *mut NMLVDISPINFOW)).item;
                    let Some(row) = self.rows.borrow().get(item.iItem as usize).cloned() else { return 0 };
                    if item.mask & LVIF_TEXT != 0 && item.cchTextMax > 0 {
                        let mut text = wide(&self.cell(&row, item.iSubItem as usize));
                        text.truncate(item.cchTextMax as usize);
                        *text.last_mut().unwrap() = 0;
                        text.as_ptr().copy_to(item.pszText, text.len());
                    }
                    if item.mask & LVIF_IMAGE != 0 {
                        item.iImage = self.row_image(&row);
                    }
                    if item.mask & LVIF_STATE != 0 && item.stateMask & LVIS_CUT != 0 {
                        // Ocultos y cortados se ven atenuados.
                        let faded = row.hidden || self.cut.borrow().1.contains(&row.path());
                        item.state = if faded { item.state | LVIS_CUT } else { item.state & !LVIS_CUT };
                    }
                }
                LVN_ODFINDITEMW => {
                    let find = &*(header as *const NMLVFINDITEMW);
                    if find.lvfi.flags & (LVFI_STRING | LVFI_PARTIAL) == 0 || find.lvfi.psz.is_null() {
                        return -1;
                    }
                    let typed = text_at(find.lvfi.psz).to_lowercase();
                    let rows = self.rows.borrow();
                    let start = (find.iStart.max(0) as usize).min(rows.len());
                    let found = (start..rows.len()).chain(0..start).find(|i| rows[*i].shown().to_lowercase().starts_with(&typed));
                    return found.map_or(-1, |i| i as isize);
                }
                LVN_COLUMNCLICK => self.sort_by((*(header as *const NMLISTVIEW)).iSubItem as usize),
                LVN_ITEMCHANGED | LVN_ODSTATECHANGED => {
                    // Elegir mil filas avisa mil veces: se agrupan en un solo mensaje al instante, sin esperar a un temporizador.
                    if !self.count_pending.replace(true) {
                        PostMessageW(self.window, WM_COUNT, 0, 0);
                    }
                }
                LVN_BEGINLABELEDITW => {
                    let item = &(*(header as *const NMLVDISPINFOW)).item;
                    let row = self.rows.borrow().get(item.iItem as usize).filter(|r| !r.folder.is_empty() && r.was.is_none() && !guard::covers(&r.folder)).cloned();
                    let refused = row.is_none();
                    *self.renaming.borrow_mut() = row;
                    PostMessageW(self.window, WM_STEM, 0, 0);
                    return refused as isize;
                }
                LVN_ENDLABELEDITW => {
                    let item = &(*(header as *const NMLVDISPINFOW)).item;
                    if let Some(row) = self.renaming.take()
                        && !item.pszText.is_null()
                    {
                        let name = text_at(item.pszText).trim().trim_end_matches('.').to_owned();
                        if !name.is_empty() && name != row.name {
                            self.tasks.borrow_mut().push((row, name));
                        }
                    }
                    PostMessageW(self.window, WM_TASK, 0, 0);
                }
                LVN_BEGINDRAG if self.sweep_takes_drag() => {}
                LVN_BEGINDRAG if self.in_bin() => self.say(t!("Para sacarlo de la papelera, usa «Restaurar»", "To take it out of the Recycle Bin, use “Restore”")),
                // Quien lo recibiera no podría leerlo.
                LVN_BEGINDRAG if guard::covers(self.now().folder()) => self.say(t!("Aquí no se puede arrastrar: usa Copiar y Pegar", "You can't drag from here: use Copy and Paste")),
                LVN_BEGINDRAG => {
                    let paths = self.chosen_paths();
                    if self.now() != Place::Computer && !paths.is_empty() {
                        let from = matches!(self.now(), Place::Folder(_)).then(|| self.now().folder().to_owned());
                        *self.drag_from.borrow_mut() = from;
                        shell::drag(self.window as isize, &paths);
                        self.drag_from.take();
                        self.search_again();
                    }
                }
                NM_DBLCLK if (*(header as *const NMITEMACTIVATE)).iItem >= 0 => self.command(OPEN),
                NM_CUSTOMDRAW => return self.draw_list(&mut *(header as *mut NMLVCUSTOMDRAW)),
                _ => {}
            }
            0
        }
    }

    /// Fondo de fila como en Windows 11. Tapa también las líneas entre columnas que pone el tema.
    fn draw_row_back(&self, info: &NMCUSTOMDRAW, theme: Theme) {
        fill(info.hdc, &info.rc, theme.content);
        let state = unsafe { SendMessageW(self.list, LVM_GETITEMSTATE, info.dwItemSpec, (LVIS_SELECTED | LVIS_FOCUSED) as isize) } as u32;
        let target = self.drop_row.get() == Some((self.at.get(), info.dwItemSpec));
        let (selected, hot) = (state & LVIS_SELECTED != 0 || target, info.uItemState & CDIS_HOT != 0 || target);
        let focused = !selected && state & LVIS_FOCUSED != 0 && unsafe { GetFocus() } == self.list;
        let back = match () {
            _ if selected && hot => theme.selected_hot,
            _ if selected => theme.selected,
            _ if hot => theme.row_hot,
            _ => theme.content,
        };
        if selected || hot || focused {
            let area = RECT { left: info.rc.left + self.px(4), top: info.rc.top + 1, bottom: info.rc.bottom, ..info.rc };
            round(info.hdc, &area, self.px(4), back, if focused { theme.quiet } else { back });
        }
    }

    fn draw_thumb(&self, info: &NMCUSTOMDRAW, theme: Theme) {
        let index = info.dwItemSpec;
        let Some(row) = self.rows.borrow().get(index).cloned() else { return };
        let mut icon = RECT { left: LVIR_ICON as i32, ..unsafe { zeroed() } };
        unsafe { SendMessageW(self.list, LVM_GETITEMRECT, index, &mut icon as *mut _ as isize) };
        let (side, middle) = (self.px(THUMB), (icon.left + icon.right) / 2);
        let cell = RECT { left: middle - self.px(THUMB / 2 + 12), top: icon.top, right: middle + self.px(THUMB / 2 + 12), bottom: icon.top + self.px(THUMB + 42) };
        let state = unsafe { SendMessageW(self.list, LVM_GETITEMSTATE, index, (LVIS_SELECTED | LVIS_FOCUSED) as isize) } as u32;
        let (selected, hot) = (state & LVIS_SELECTED != 0, info.uItemState & CDIS_HOT != 0);
        let focused = !selected && state & LVIS_FOCUSED != 0 && unsafe { GetFocus() } == self.list;
        let back = match () {
            _ if selected && hot => theme.selected_hot,
            _ if selected => theme.selected,
            _ if hot => theme.row_hot,
            _ => theme.content,
        };
        fill(info.hdc, &cell, theme.content);
        round(info.hdc, &cell, self.px(4), back, if focused { theme.quiet } else { back });

        let faded = row.hidden || self.cut.borrow().1.contains(&row.path());
        let key = (row.path(), row.modified.unwrap_or(0));
        let turn = self.thumb_turn.get().wrapping_add(1);
        self.thumb_turn.set(turn);
        let mut thumbs = self.thumbs.borrow_mut();
        if !thumbs.contains_key(&key) {
            // Con miles de fotos no se guardan todas: se sueltan las que hace más que no se ven, y si vuelven se piden otra vez.
            if thumbs.len() > 1200 {
                let mut ages: Vec<u32> = thumbs.values().map(|t| turn.wrapping_sub(t.1)).collect();
                let half = ages.len() / 2;
                let old = *ages.select_nth_unstable(half).1;
                thumbs.retain(|_, t| t.0.is_none() || turn.wrapping_sub(t.1) < old);
            }
            let _ = self.thumb_reader.get_or_init(|| self.app.thumbs()).send((key.clone(), side));
        }
        let thumb = thumbs.entry(key).or_insert((None, turn));
        thumb.1 = turn;
        if let Some(thumb) = &thumb.0 {
            thumb.blend(info.hdc, middle - thumb.width / 2, icon.top + self.px(4) + (side - thumb.height) / 2, faded);
        }
        drop(thumbs);
        let label = RECT { left: cell.left + self.px(4), top: icon.top + self.px(THUMB + 6), right: cell.right - self.px(4), bottom: cell.bottom - self.px(2) };
        style::draw_lines(info.hdc, self.fonts().text, theme.text, row.shown(), label);
    }

    /// Un disco: su dibujo, su nombre, una barra con lo ocupado y lo que queda.
    fn draw_drive(&self, info: &NMCUSTOMDRAW, theme: Theme) {
        let index = info.dwItemSpec;
        let Some(row) = self.rows.borrow().get(index).cloned() else { return };
        let mut tile = RECT { left: LVIR_BOUNDS as i32, ..unsafe { zeroed() } };
        unsafe { SendMessageW(self.list, LVM_GETITEMRECT, index, &mut tile as *mut _ as isize) };
        fill(info.hdc, &tile, theme.content);
        let area = RECT { left: tile.left + self.px(4), top: tile.top + self.px(2), right: tile.right - self.px(4), bottom: tile.bottom - self.px(2) };
        let state = unsafe { SendMessageW(self.list, LVM_GETITEMSTATE, index, (LVIS_SELECTED | LVIS_FOCUSED) as isize) } as u32;
        let target = self.drop_row.get() == Some((self.at.get(), index));
        let (selected, hot) = (state & LVIS_SELECTED != 0 || target, info.uItemState & CDIS_HOT != 0 || target);
        let focused = !selected && state & LVIS_FOCUSED != 0 && unsafe { GetFocus() } == self.list;
        let back = match () {
            _ if selected && hot => theme.selected_hot,
            _ if selected => theme.selected,
            _ if hot => theme.row_hot,
            _ => theme.content,
        };
        round(info.hdc, &area, self.px(4), back, if focused { theme.quiet } else { back });

        // El mismo dibujo que en Windows: con el candado si está cifrado y con el logotipo si es el del sistema.
        let (key, side) = ((row.path(), 0), self.px(DRIVE));
        let mut thumbs = self.thumbs.borrow_mut();
        if !thumbs.contains_key(&key) {
            let _ = self.thumb_reader.get_or_init(|| self.app.thumbs()).send((key.clone(), side));
        }
        if let Some(picture) = &thumbs.entry(key).or_insert((None, 0)).0 {
            picture.blend(info.hdc, area.left + self.px(8) + (side - picture.width) / 2, (area.top + area.bottom - picture.height) / 2, false);
        }
        drop(thumbs);

        let (font, left) = (self.fonts().text, area.left + self.px(8) + side + self.px(10));
        let line = |y: i32, h: i32| RECT { left, top: area.top + self.px(y), right: area.right - self.px(10), bottom: area.top + self.px(y + h) };
        let Some((all, free)) = row.size.zip(row.free).filter(|s| s.0 > 0) else {
            // Un lector vacío, o un disco dormido que aún no ha contestado.
            return draw(info.hdc, font, theme.text, row.shown(), RECT { bottom: area.bottom, top: area.top, ..line(0, 0) }, DT_END_ELLIPSIS);
        };
        draw(info.hdc, font, theme.text, row.shown(), line(7, 18), DT_END_ELLIPSIS);
        let bar = line(30, 10);
        round(info.hdc, &bar, self.px(3), theme.pressed, theme.pressed);
        let used = all.saturating_sub(free) as f64 / all as f64;
        let width = ((bar.right - bar.left) as f64 * used) as i32;
        if used > 0.0 {
            // Casi lleno, en rojo.
            let color = if used > 0.9 { if theme.dark { 0x5B5BE8 } else { 0x2B2BC4 } } else { theme.accent };
            round(info.hdc, &RECT { right: bar.left + width.max(self.px(4)), ..bar }, self.px(3), color, color);
        }
        let text = tf!("{free} disponibles de {all}", "{free} free of {all}", free = style::short_size(free), all = style::short_size(all));
        draw(info.hdc, font, theme.quiet, &text, line(44, 18), DT_END_ELLIPSIS);
    }

    /// Las mismas líneas, por debajo de la última fila.
    fn hide_column_lines(&self, dc: HDC) {
        let count = self.rows.borrow().len();
        let (mut area, mut last, mut head): (RECT, RECT, RECT) = unsafe { zeroed() };
        unsafe {
            GetClientRect(self.list, &mut area);
            GetClientRect(self.header, &mut head);
            if count > 0 {
                last.left = LVIR_BOUNDS as i32;
                SendMessageW(self.list, LVM_GETITEMRECT, count - 1, &mut last as *mut _ as isize);
            }
            area.top = last.bottom.max(head.bottom);
            let mut x = -GetScrollPos(self.list, SB_HORZ);
            for i in 0..self.columns.get().map_or(0, |kind| COLUMNS[kind].len()) {
                x += SendMessageW(self.list, LVM_GETCOLUMNWIDTH, i, 0) as i32;
                if area.top < area.bottom {
                    fill(dc, &RECT { left: x - 3, right: x + 1, ..area }, self.theme.get().content);
                }
            }
        }
    }

    /// La parte del total, con su barra.
    fn draw_share(&self, info: &NMCUSTOMDRAW, column: i32, theme: Theme) {
        let part = self.rows.borrow().get(info.dwItemSpec).and_then(|r| r.free).unwrap_or(0) as i32;
        let mut area = RECT { left: LVIR_BOUNDS as i32, top: column, ..unsafe { zeroed() } };
        unsafe { SendMessageW(self.list, LVM_GETSUBITEMRECT, info.dwItemSpec, &mut area as *mut _ as isize) };
        let text = RECT { left: area.left + self.px(6), right: area.left + self.px(62), ..area };
        draw(info.hdc, self.fonts().text, theme.quiet, &format!("{},{} %", part / 10, part % 10), text, DT_RIGHT);
        let middle = (area.top + area.bottom) / 2;
        let bar = RECT { left: text.right + self.px(10), top: middle - self.px(2), right: area.right - self.px(12), bottom: middle + self.px(3) };
        let full = bar.right - bar.left;
        if full > self.px(10) {
            round(info.hdc, &bar, self.px(2), theme.pressed, theme.pressed);
            let width = full * part / 1000;
            if width > self.px(3) {
                round(info.hdc, &RECT { right: bar.left + width, ..bar }, self.px(2), theme.accent, theme.accent);
            }
        }
    }

    unsafe fn draw_list(&self, info: &mut NMLVCUSTOMDRAW) -> LRESULT {
        let theme = self.theme.get();
        (match info.nmcd.dwDrawStage {
            CDDS_PREPAINT => CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT,
            CDDS_ITEMPREPAINT if self.view.get() == View::Tiles => {
                self.draw_drive(&info.nmcd, theme);
                CDRF_SKIPDEFAULT
            }
            CDDS_ITEMPREPAINT if self.view.get() == View::Thumbs => {
                self.draw_thumb(&info.nmcd, theme);
                CDRF_SKIPDEFAULT
            }
            CDDS_ITEMPREPAINT => {
                self.draw_row_back(&info.nmcd, theme);
                // El fondo ya está puesto: que el tema no dibuje el suyo encima.
                info.nmcd.uItemState &= !(CDIS_SELECTED | CDIS_HOT | CDIS_FOCUS);
                CDRF_NOTIFYSUBITEMDRAW
            }
            stage if stage == CDDS_ITEMPREPAINT | CDDS_SUBITEM => {
                info.clrText = if info.iSubItem == 0 { theme.text } else { theme.quiet };
                info.clrTextBk = CLR_NONE as COLORREF;
                let column = self.columns.get().and_then(|kind| COLUMNS[kind].get(info.iSubItem as usize));
                if column.is_some_and(|c| c.key == Key::Share) {
                    self.draw_share(&info.nmcd, info.iSubItem, theme);
                    return CDRF_SKIPDEFAULT as LRESULT;
                }
                CDRF_DODEFAULT
            }
            CDDS_POSTPAINT => {
                if self.view.get() == View::List {
                    self.hide_column_lines(info.nmcd.hdc);
                }
                self.draw_sweep(info.nmcd.hdc);
                if !self.rows.borrow().is_empty() || self.loading.get() {
                    return CDRF_DODEFAULT as LRESULT;
                }
                let text = match self.now() {
                    Place::Search { .. } if self.app.status().phase == Phase::Reading => t!("Buscando…", "Searching…"),
                    Place::Search { .. } => t!("Ningún nombre contiene esas palabras.", "No name contains those words."),
                    Place::Twins(_) => t!("No hay archivos repetidos de más de 10 KB.", "There are no duplicate files over 10 KB."),
                    Place::Bin => t!("La papelera está vacía.", "The Recycle Bin is empty."),
                    _ => t!("Esta carpeta está vacía.", "This folder is empty."),
                };
                let mut area: RECT = unsafe { zeroed() };
                unsafe { GetClientRect(self.list, &mut area) };
                area.top = self.px(48);
                area.bottom = area.top + self.px(40);
                if self.note.borrow().is_empty() {
                    draw(info.nmcd.hdc, self.fonts().text, theme.quiet, text, area, DT_CENTER);
                }
                CDRF_DODEFAULT
            }
            _ => CDRF_DODEFAULT,
        }) as LRESULT
    }

    unsafe fn notify(&self, header: *const NMHDR) -> LRESULT {
        unsafe {
            let from = (*header).hwndFrom;
            if let Some(pane) = self.pane_of(from) {
                if (*header).code == NM_SETFOCUS {
                    self.set_front(pane);
                }
                return self.within(pane, || self.list_notify(header));
            }
            if from == self.tree {
                return self.tree_notify(header);
            }
            if (*header).code == NM_CUSTOMDRAW && self.buttons.contains(&from) {
                self.paint_button(&*(header as *const NMCUSTOMDRAW));
                return CDRF_SKIPDEFAULT as LRESULT;
            }
            0
        }
    }

    /// Selecciona el nombre sin la extensión, como hace el Explorador.
    fn select_stem(&self) {
        let edit = unsafe { SendMessageW(self.list, LVM_GETEDITCONTROL, 0, 0) } as HWND;
        let stem = self.renaming.borrow().as_ref().filter(|r| !r.dir).and_then(|r| Path::new(&r.name).file_stem().map(|s| s.to_string_lossy().encode_utf16().count()));
        if let (false, Some(stem)) = (edit.is_null(), stem) {
            unsafe { SendMessageW(edit, EM_SETSEL, 0, stem as isize) };
        }
    }
}

/// La cabecera avisa a la lista, no a la ventana: aquí se le pone el color del texto.
unsafe extern "system" fn list_procedure(list: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, _: usize, pane: usize) -> LRESULT {
    unsafe {
        if let Some(ui) = ui() {
            let at = POINT { x: lparam as i16 as i32, y: (lparam >> 16) as i16 as i32 };
            match message {
                WM_LBUTTONDOWN => {
                    if ui.within(pane, || ui.sweep_press(at)) {
                        return 0;
                    }
                    let result = DefSubclassProc(list, message, wparam, lparam);
                    ui.within(pane, || ui.sweep_pressed());
                    return result;
                }
                WM_MOUSEMOVE | WM_LBUTTONUP | WM_CAPTURECHANGED | WM_RBUTTONDOWN | WM_RBUTTONUP if ui.sweeping() => {
                    match message {
                        // Se soltó fuera, donde no se pudo ver.
                        WM_MOUSEMOVE if wparam & 1 != 0 => ui.within(pane, || ui.sweep_to(at)),
                        WM_RBUTTONDOWN | WM_RBUTTONUP => {}
                        _ => ui.sweep_end(),
                    }
                    return 0;
                }
                WM_TIMER if wparam == sweep::TIMER_ROLL => {
                    ui.within(pane, || ui.sweep_roll());
                    return 0;
                }
                // Con la rueda se abre en otra pestaña.
                WM_MBUTTONUP => {
                    let mut hit = LVHITTESTINFO { pt: at, ..zeroed() };
                    let row = SendMessageW(list, LVM_HITTEST, 0, &mut hit as *mut _ as isize);
                    let folder = usize::try_from(row).ok().and_then(|row| ui.pane(pane).rows.borrow().get(row).filter(|r| r.dir).map(Row::path));
                    if let Some(folder) = folder {
                        ui.new_tab(Place::of(&folder));
                        return 0;
                    }
                }
                WM_NOTIFY => {
                    let header = lparam as *const NMHDR;
                    if (*header).hwndFrom == ui.pane(pane).header && (*header).code == NM_CUSTOMDRAW {
                        let info = &*(header as *const NMCUSTOMDRAW);
                        match info.dwDrawStage {
                            CDDS_PREPAINT => return CDRF_NOTIFYITEMDRAW as LRESULT,
                            CDDS_ITEMPREPAINT => {
                                SetTextColor(info.hdc, ui.theme.get().quiet);
                                return CDRF_DODEFAULT as LRESULT;
                            }
                            _ => {}
                        }
                    }
                    if (*header).code == HDN_ENDTRACKW
                        && let Some(kind) = ui.pane(pane).columns.get()
                    {
                        let info = &*(header as *const NMHEADERW);
                        if !info.pitem.is_null() && (*info.pitem).mask & HDI_WIDTH != 0 {
                            let width = (*info.pitem).cxy * 96 / ui.dpi.get() as i32;
                            if let Some(kept) = ui.widths.borrow_mut()[kind].get_mut(info.iItem as usize) {
                                *kept = width;
                            }
                        }
                    }
                }
                WM_CTLCOLOREDIT => return ui.color_field(wparam as HDC),
                _ => {}
            }
        }
        DefSubclassProc(list, message, wparam, lparam)
    }
}

unsafe extern "system" fn card_procedure(card: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, _: usize, _: usize) -> LRESULT {
    unsafe {
        match (message, ui()) {
            (WM_PAINT, Some(ui)) => ui.paint_card(),
            (WM_ERASEBKGND, _) => return 1,
            _ => return DefSubclassProc(card, message, wparam, lparam),
        }
        0
    }
}

impl Ui {
    fn color_field(&self, dc: HDC) -> LRESULT {
        let theme = self.theme.get();
        unsafe {
            SetTextColor(dc, theme.text);
            SetBkColor(dc, theme.field);
        }
        self.field.get() as LRESULT
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let Some(ui) = ui() else { return DefWindowProcW(window, message, wparam, lparam) };
        match message {
            WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR => {
                return shell::menu_message(message, wparam, lparam).unwrap_or_else(|| DefWindowProcW(window, message, wparam, lparam));
            }
            WM_EVENT => {
                while let Ok(event) = ui.events.try_recv() {
                    ui.event(event);
                }
            }
            WM_TASK => ui.run_tasks(),
            WM_STEM => ui.select_stem(),
            WM_COUNT => {
                ui.count_pending.set(false);
                ui.each(|| ui.count());
            }
            WM_VIEW if matches!(wparam, ask::NEXT_SONG | ask::LAST_SONG) => ui.other_song(wparam == ask::NEXT_SONG),
            WM_VIEW => {
                SetFocus(ui.list);
                if wparam == ask::CLOSE {
                    ui.close_player();
                } else {
                    ui.show_large(wparam == ask::LARGE && !ui.large.get());
                }
            }
            WM_TIMER => {
                KillTimer(window, wparam);
                match wparam {
                    TIMER_SLOW => ui.each(|| ui.still_opening()),
                    TIMER_DELETE => ui.delete_now(),
                    peek::TIMER_PEEK => ui.peek_now(),
                    TIMER_SETTLE => {
                        if !ui.settle() {
                            SetTimer(window, TIMER_SETTLE, 30, None);
                        } else {
                            ui.start_chores();
                        }
                    }
                    TIMER_LEAVE if undo::busy() => {
                        SetTimer(window, TIMER_LEAVE, 200, None);
                    }
                    TIMER_LEAVE => {
                        DestroyWindow(window);
                    }
                    TIMER_CHECK => {
                        update::check(ui.app, false);
                        SetTimer(window, TIMER_CHECK, CHECK_EVERY, None);
                    }
                    TIMER_RETRY => ui.each(|| {
                        if matches!(ui.now(), Place::Search { .. } | Place::Bin) {
                            ui.refresh(None);
                        }
                        ui.check_report();
                    }),
                    _ => {}
                }
            }
            WM_COMMAND => {
                let (id, code) = (wparam & 0xFFFF, (wparam >> 16) as u32);
                match (id, code) {
                    (ID_SEARCH, EN_CHANGE) => ui.search_typed(),
                    (ID_SEARCH, EN_SETFOCUS) => ui.app_index(),
                    (ID_ADDRESS, EN_KILLFOCUS) => {
                        ShowWindow(ui.address, SW_HIDE);
                        ui.repaint_bars();
                    }
                    (BACK..=UNDO, BN_CLICKED) => {
                        SetFocus(ui.list);
                        ui.command(id);
                    }
                    _ => {}
                }
            }
            WM_NOTIFY => return ui.notify(lparam as *const NMHDR),
            WM_CONTEXTMENU if ui.pane_of(wparam as HWND).is_some() || wparam as HWND == ui.tree => {
                if let Some(pane) = ui.pane_of(wparam as HWND) {
                    ui.set_front(pane);
                }
                ui.context_menu(wparam as HWND, lparam);
            }
            WM_CTLCOLOREDIT => return ui.color_field(wparam as HDC),
            WM_ERASEBKGND => return 1,
            WM_PAINT => ui.paint(),
            WM_SETCURSOR if wparam as HWND == window && lparam as u32 & 0xFFFF == HTCLIENT => {
                let mut at: POINT = zeroed();
                GetCursorPos(&mut at);
                ScreenToClient(window, &mut at);
                if ui.on_edge(at.x, at.y).is_none() {
                    return DefWindowProcW(window, message, wparam, lparam);
                }
                SetCursor(LoadCursorW(null_mut(), IDC_SIZEWE));
                return 1;
            }
            WM_MOUSEMOVE if ui.dragging.get().is_some() => {
                if let Some((edge, off)) = ui.dragging.get() {
                    ui.drag_edge(edge, lparam as i16 as i32 - off);
                }
            }
            WM_LBUTTONUP if ui.dragging.get().is_some() => {
                ReleaseCapture();
            }
            WM_CAPTURECHANGED => {
                if ui.dragging.take().is_some_and(|(edge, _)| edge == Edge::Panel)
                    && let Some(units) = ui.panel_width.get()
                {
                    settings::keep_panel_width(units);
                }
            }
            WM_MOUSEMOVE => {
                let hot = if IsWindowVisible(ui.address) == 0 { ui.crumb_at(lparam) } else { None };
                let tab = ui.tab_at(lparam);
                if ui.hot_crumb.replace(hot) != hot || ui.hot_tab.replace(tab) != tab {
                    ui.repaint_bars();
                }
                let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: window, dwHoverTime: 0 };
                TrackMouseEvent(&mut track);
            }
            WM_MOUSELEAVE => {
                if ui.hot_crumb.take().is_some() | ui.hot_tab.take().is_some() {
                    ui.repaint_bars();
                }
            }
            WM_LBUTTONDOWN => {
                let a = ui.areas();
                let (x, y) = (lparam as i16 as i32, (lparam >> 16) as i16 as i32);
                let inside = |r: &RECT| x >= r.left && x < r.right && y >= r.top && y < r.bottom;
                if let Some(edge) = ui.on_edge(x, y) {
                    ui.dragging.set(Some(edge));
                    SetCapture(window);
                    return 0;
                }
                if let Some((tab, cross)) = ui.tab_at(lparam) {
                    if cross { ui.close_tab(tab) } else { ui.go_to_tab(tab) }
                    return 0;
                }
                // El nombre de encima de cada carpeta también la elige.
                if a.middle > 0 && y > a.top && y < a.foot && x > a.left() && x < a.all.right - a.panel {
                    SetFocus(ui.pane((x > a.middle) as usize).list);
                    return 0;
                }
                let target = ui.crumb_at(lparam).map(|i| ui.crumbs.borrow()[i].1.clone());
                if let Some(target) = target {
                    SetFocus(ui.list);
                    let sizes = matches!(ui.now(), Place::Sizes(_)) && !target.is_empty();
                    ui.navigate(if sizes { Place::Sizes(target) } else { Place::of(&target) }, Move::New, None);
                } else if inside(&a.address) {
                    ui.edit_address();
                } else if inside(&a.search) {
                    SetFocus(ui.search);
                }
            }
            WM_MBUTTONUP => {
                if let Some((tab, _)) = ui.tab_at(lparam) {
                    ui.close_tab(tab);
                }
            }
            WM_ACTIVATE if wparam & 0xFFFF != WA_INACTIVE as usize => {
                ui.each(|| ui.check_report());
                return DefWindowProcW(window, message, wparam, lparam);
            }
            WM_ACTIVATE => {
                let focus = GetFocus();
                if IsChild(window, focus) != 0 && GetParent(focus) == window {
                    ui.last_focus.set(focus);
                }
            }
            WM_SETFOCUS => {
                let last = ui.last_focus.get();
                SetFocus(if IsWindowVisible(last) != 0 && IsWindowEnabled(last) != 0 { last } else { ui.list });
            }
            WM_SIZE if wparam != SIZE_MINIMIZED as usize => ui.layout(),
            WM_GETMINMAXINFO => {
                let info = &mut *(lparam as *mut MINMAXINFO);
                info.ptMinTrackSize = POINT { x: ui.px(520), y: ui.px(320) };
            }
            WM_DPICHANGED => {
                ui.dpi.set(wparam as u32 & 0xFFFF);
                let r = &*(lparam as *const RECT);
                SetWindowPos(window, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                ui.apply_dpi();
            }
            // Quien abre Rastro pide que enseñe algo la que está esperando.
            WM_COPYDATA => match standby::receive(lparam) {
                standby::Answer::Open(ask) => {
                    if let Some(Place::Folder(path)) = ask.start.as_deref().filter(|p| !p.is_empty()).map(|p| Place::of(&folder::typed_path(p))) {
                        folder::read_ahead(path);
                    }
                    *ui.asked.borrow_mut() = Some(ask);
                    // Se contesta ya y se enseña luego: desde aquí Windows no deja llamar a otros programas.
                    PostMessageW(window, WM_OPEN, 0, 0);
                    return 1;
                }
                standby::Answer::Stale => _ = PostMessageW(window, WM_CLOSE, 0, 0),
                standby::Answer::No => {}
            },
            WM_OPEN => ui.wake(),
            WM_READY => ui.get_ready(wparam),
            WM_SETTINGCHANGE => {
                if style::theme().dark != ui.theme.get().dark {
                    ui.apply_theme();
                }
            }
            WM_CLIPBOARDUPDATE => {
                if ui.cut.borrow().0 != GetClipboardSequenceNumber() {
                    ui.cut.borrow_mut().1.clear();
                    ui.repaint_lists();
                }
                ui.update_buttons();
            }
            // Se ha conectado o quitado un disco.
            WM_DEVICECHANGE if matches!(wparam, 0x8000 | 0x8004) => ui.reload_drives(),
            WM_CLOSE if undo::busy() => {
                ShowWindow(window, SW_HIDE);
                SetTimer(window, TIMER_LEAVE, 200, None);
            }
            WM_DESTROY => PostQuitMessage(0),
            _ => return DefWindowProcW(window, message, wparam, lparam),
        }
        0
    }
}

// Lo que pide quien suelta archivos.

/// La carpeta que recibiría lo soltado en un punto de la pantalla.
pub fn drop_folder(pane: usize, x: i32, y: i32, keys: u32) -> Option<String> {
    let ui = ui()?;
    let target = ui.pane(pane);
    if target.in_bin() {
        return None;
    }
    ui.drop_right.set(ui.drop_right.get() || keys & drop::RIGHT != 0);
    let list = target.list;
    let mut hit = LVHITTESTINFO { pt: POINT { x, y }, ..unsafe { zeroed() } };
    let row = unsafe {
        ScreenToClient(list, &mut hit.pt);
        SendMessageW(list, LVM_HITTEST, 0, &mut hit as *mut _ as isize)
    };
    let row = usize::try_from(row).ok().filter(|row| target.rows.borrow().get(*row).is_some_and(|r| r.dir));
    let mark = row.map(|row| (pane, row));
    if ui.drop_row.replace(mark) != mark {
        unsafe { InvalidateRect(list, null(), 0) };
    }
    if let Some(row) = row {
        return target.rows.borrow().get(row).map(Row::path).filter(|path| !guard::covers(path));
    }
    let Place::Folder(folder) = target.history.borrow().now.clone() else { return None };
    // Soltar donde ya estaba no hace nada, salvo que se pida una copia con Control.
    let same = ui.drag_from.borrow().as_ref().is_some_and(|from| from.eq_ignore_ascii_case(&folder));
    ((!same || pressed(VK_CONTROL)) && !guard::covers(&folder)).then_some(folder)
}

/// Lo arrastrado ya no está encima.
pub fn drop_over(pane: usize) {
    if let Some(ui) = ui() {
        ui.drop_right.set(false);
        if ui.drop_row.take().is_some() {
            unsafe { InvalidateRect(ui.pane(pane).list, null(), 0) };
        }
    }
}

pub fn drop_by_right() -> bool {
    ui().is_some_and(|ui| ui.drop_right.get())
}

pub fn drop_files(folder: String, files: Vec<String>, cut: bool) {
    if let Some(ui) = ui() {
        ui.send_files(folder, files, cut);
    }
}

// Lo que piden los ajustes.
pub fn use_thumbs(on: bool) {
    if let Some(ui) = ui() {
        ui.each(|| {
            ui.as_thumbs.set(on);
            ui.apply_view();
        });
    }
}

pub fn use_panel(on: bool) {
    if let Some(ui) = ui().filter(|ui| ui.panel.get() != on) {
        ui.panel.set(on);
        ui.layout();
        ui.view_chosen();
    }
}

// Lo que piden las propiedades de un disco.
pub fn show_sizes(folder: String) {
    if let Some(ui) = ui() {
        ui.navigate(Place::Sizes(folder), Move::New, None);
    }
}

/// Enseña un archivo en su carpeta, elegido.
pub fn reveal(path: String) {
    if let Some(ui) = ui() {
        let above = Path::new(&path).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        ui.navigate(Place::of(&above), Move::New, Some(path));
    }
}

pub fn empty_bin(root: String) {
    if let Some(ui) = ui() {
        ui.empty_bin(Some(root));
    }
}

pub fn drives_changed() {
    if let Some(ui) = ui().filter(|ui| ui.now() == Place::Computer) {
        ui.command(REFRESH);
    }
}

pub fn update_now(known: bool) {
    if let Some(ui) = ui() {
        ui.command(if known { UPDATE } else { CHECK_UPDATE });
    }
}

pub fn text_in(control: HWND) -> String {
    unsafe {
        let mut text = vec![0u16; GetWindowTextLengthW(control) as usize + 1];
        GetWindowTextW(control, text.as_mut_ptr(), text.len() as i32);
        text_of(&text)
    }
}

/// Texto terminado en NUL que presta Windows durante un aviso.
pub unsafe fn text_at(text: PCWSTR) -> String {
    unsafe {
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
    }
}

pub fn known_folder(id: &GUID) -> Option<String> {
    unsafe {
        let mut path = null_mut();
        let ok = SHGetKnownFolderPath(id, 0, null_mut(), &mut path) >= 0;
        let text = ok.then(|| text_at(path));
        CoTaskMemFree(path as *const c_void);
        text
    }
}

/// Las carpetas de siempre del panel de la izquierda.
const HOME: [&GUID; 6] = [&FOLDERID_Desktop, &FOLDERID_Downloads, &FOLDERID_Documents, &FOLDERID_Pictures, &FOLDERID_Music, &FOLDERID_Videos];

enum Known {
    /// Con el icono del escritorio, por su identidad y no por su ruta: si no, a veces sale como una carpeta corriente.
    Paths([Option<String>; 6], Option<i32>),
    Icon(String, i32),
}

/// Dónde están y sus iconos, mientras se crea la ventana. Lo primero son siempre las rutas.
fn known_ahead() -> Receiver<Known> {
    let (send, known) = channel();
    thread::spawn(move || {
        shell::start();
        let paths = HOME.map(known_folder);
        if send.send(Known::Paths(paths.clone(), desktop_icon())).is_err() {
            return;
        }
        for path in paths.into_iter().skip(1).flatten() {
            if let Some(icon) = app::own_icon(&path)
                && send.send(Known::Icon(path, icon)).is_err()
            {
                return;
            }
        }
    });
    known
}

/// La primera pregunta por un icono carga medio Windows: así ya está hecha cuando la ventana la necesita.
fn warm_icons() {
    shell::start();
    for (attributes, size) in [(FILE_ATTRIBUTE_DIRECTORY, SHGFI_SMALLICON), (FILE_ATTRIBUTE_NORMAL, SHGFI_LARGEICON)] {
        unsafe {
            let mut info: SHFILEINFOW = zeroed();
            let flags = SHGFI_SYSICONINDEX | SHGFI_USEFILEATTRIBUTES | SHGFI_TYPENAME | size;
            SHGetFileInfoW(w!("a"), attributes, &mut info, size_of::<SHFILEINFOW>() as u32, flags);
        }
    }
}

/// Lo que Windows dice de una extensión, sin tocar el disco; `/` son las carpetas.
fn ask_kind(key: &str) -> (i32, String) {
    let (name, attributes) = match key {
        "/" => ("carpeta".to_owned(), FILE_ATTRIBUTE_DIRECTORY),
        "" => ("archivo".to_owned(), FILE_ATTRIBUTE_NORMAL),
        _ => (format!("a.{key}"), FILE_ATTRIBUTE_NORMAL),
    };
    unsafe {
        let mut info: SHFILEINFOW = zeroed();
        let flags = SHGFI_SYSICONINDEX | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES | SHGFI_TYPENAME;
        SHGetFileInfoW(wide(&name).as_ptr(), attributes, &mut info, size_of::<SHFILEINFOW>() as u32, flags);
        (info.iIcon, text_of(&info.szTypeName))
    }
}

/// Las pregunta por adelantado, para que Windows ya las tenga cuando haga falta pintarlas.
pub fn ask_kinds(keys: &[String]) {
    shell::start();
    keys.iter().for_each(|key| drop(ask_kind(key)));
}

pub fn desktop_icon() -> Option<i32> {
    unsafe {
        let mut id = null_mut();
        if SHGetKnownFolderIDList(&FOLDERID_Desktop, 0, null_mut(), &mut id) < 0 {
            return None;
        }
        let mut info: SHFILEINFOW = zeroed();
        let ok = SHGetFileInfoW(id as PCWSTR, 0, &mut info, size_of::<SHFILEINFOW>() as u32, SHGFI_PIDL | SHGFI_SYSICONINDEX | SHGFI_SMALLICON);
        CoTaskMemFree(id as *const c_void);
        (ok != 0).then_some(info.iIcon)
    }
}

fn execute(file: &str, arguments: &str, folder: &str) -> bool {
    unsafe { ShellExecuteW(null_mut(), null(), wide(file).as_ptr(), wide(arguments).as_ptr(), wide(folder).as_ptr(), SW_SHOWNORMAL) as isize > 32 }
}

/// Se han cambiado varios nombres, o se han devuelto desde su propia ventana.
pub fn renamed(change: Option<(Vec<rename::Item>, Vec<String>)>) {
    let Some(ui) = ui() else { return };
    match change {
        Some((items, names)) => ui.did(Undo { what: t!("cambiar los nombres", "rename"), deed: Deed::Names(items, names) }),
        None => {
            ui.undo.borrow_mut().pop_if(|u| matches!(u.deed, Deed::Names(..)));
        }
    }
}

fn new_window(folder: &str) -> io::Result<()> {
    let mut command = std::process::Command::new(std::env::current_exe()?);
    if !folder.is_empty() {
        command.arg(folder);
    }
    command.spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_survive_being_written() {
        let visit = |a: &str, b: &str, split, front| Visit { folders: [a.into(), b.into()], split, front };
        let visits = vec![visit(r"C:\año ñ", "", false, 0), visit(r"D:\", r"\\nas\x", true, 1), visit("", "", false, 0)];
        assert_eq!(read_session(&write_session(&visits, 1)), (visits, 1));
        assert_eq!(read_session("basura\n1|0|9|a|b\n1|2"), (vec![visit("a", "b", false, 0)], 0));
        assert!(read_session("").0.is_empty());
    }

    #[test]
    fn menus_have_no_loose_lines() {
        let line = (true, 0, "");
        let left = tidy(&[line, (false, 1, "a"), line, (true, 2, "b"), line, (false, 3, "c"), line, (true, 4, "d"), line]);
        assert_eq!(left, [(2, "b"), (0, ""), (4, "d")]);
        assert!(tidy(&[line, line]).is_empty());
    }

    #[test]
    fn knows_what_is_inside_a_folder() {
        let is = |folder: &str| within(r"E:\Vídeos\Uno.mp4", &[folder.to_owned()]);
        assert!(is(r"e:\vídeos\uno.mp4") && is(r"E:\VÍDEOS") && is(r"E:\"));
        assert!(!is(r"E:\Víd") && !is(r"E:\Vídeos\Uno.mp4.txt") && !is(r"D:\") && !within(r"E:\a", &[]));
    }
}
