//! La ventana de limpiar el disco y la de quitar programas: una lista, un botón y el trabajo en otro hilo.

use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    ffi::c_void,
    mem::{size_of, zeroed},
    path::PathBuf,
    ptr::{null, null_mut},
    rc::Rc,
    sync::{Arc, atomic::{AtomicBool, Ordering::Relaxed}},
    thread,
};

use rayon::prelude::*;
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::{Diagnostics::ToolHelp::*, LibraryLoader::GetModuleHandleW},
        UI::{Controls::*, HiDpi::*, Input::KeyboardAndMouse::*, Shell::ShellExecuteW, WindowsAndMessaging::*},
    },
    core::PCWSTR,
    w,
};

use crate::{
    folder::wide,
    shell,
    style::{self, Theme, draw, fill, round, short_size, text_of, thousands},
    undo,
    window::text_in,
};
use clean::{Sum, Task};
use programs::{Outcome, Program};

mod clean;
mod programs;

struct Process {
    id: u32,
    parent: u32,
    name: String,
}

fn processes() -> Vec<Process> {
    let mut out = Vec::new();
    unsafe {
        let all = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if all == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut one = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..zeroed() };
        let mut more = Process32FirstW(all, &mut one) != 0;
        while more {
            out.push(Process { id: one.th32ProcessID, parent: one.th32ParentProcessID, name: text_of(&one.szExeFile).to_lowercase() });
            more = Process32NextW(all, &mut one) != 0;
        }
        CloseHandle(all);
    }
    out
}

fn running() -> HashSet<String> {
    processes().into_iter().map(|p| p.name).collect()
}

#[derive(Clone, Copy, PartialEq)]
pub enum Chore {
    Clean,
    Programs,
}

const DO: usize = 1;
const CLOSE: usize = 2;
const LIST: usize = 10;
const FIND: usize = 11;
const ORDER: usize = 12;
/// Lo que queda para la herramienta de Windows.
const WINDOWS: usize = 13;
const WM_NEWS: u32 = WM_APP;

const WIDTH: i32 = 680;
const HEIGHT: i32 = 560;
const MARGIN: i32 = 24;
const TOP: i32 = 62;
const FOOT: i32 = 64;
const ROW: i32 = 52;

/// Lo que cuentan los otros hilos.
enum News {
    Programs(Vec<Program>),
    Size(usize, u64),
    Icon(usize, isize),
    Sum(usize, Sum),
    Cleaned(usize, Sum),
    /// Va por este.
    Doing(String),
    /// Ha terminado con uno.
    Left(usize, Outcome),
    Looked,
    Done,
}

#[derive(Default)]
struct Row {
    name: String,
    detail: String,
    size: Option<u64>,
    files: usize,
    date: u32,
    icon: isize,
    on: bool,
    /// El programa que la usa está abierto.
    busy: bool,
    /// Ya no está instalado. La fila no se quita: los otros hilos la conocen por su sitio.
    gone: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Order {
    Size,
    Date,
    Name,
}

struct Board {
    window: HWND,
    chore: Chore,
    tasks: Arc<Vec<Task>>,
    programs: RefCell<Vec<Program>>,
    rows: RefCell<Vec<Row>>,
    /// Las filas a la vista, por orden.
    shown: RefCell<Vec<usize>>,
    order: Cell<Order>,
    note: RefCell<String>,
    /// Ya está la lista entera.
    ready: Cell<bool>,
    working: Cell<bool>,
    gone: RefCell<Vec<Program>>,
    freed: Cell<u64>,
    /// Se está ordenando: los cambios de selección no son de la persona.
    moving: Cell<bool>,
    stop: Arc<AtomicBool>,
    theme: Theme,
    dpi: u32,
    fonts: [HFONT; 4],
    field: HBRUSH,
}

thread_local!(static OPEN: RefCell<Option<Rc<Board>>> = const { RefCell::new(None) });

fn current() -> Option<Rc<Board>> {
    OPEN.with(|o| o.borrow().clone())
}

pub fn takes(message: &MSG) -> bool {
    current().is_some_and(|b| unsafe { IsDialogMessageW(b.window, message) != 0 })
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

pub fn open(owner: HWND, chore: Chore) {
    unsafe {
        if let Some(open) = current() {
            // Con algo a medias no se cambia de tarea.
            if open.chore == chore || open.working.get() {
                SetForegroundWindow(open.window);
                return;
            }
            DestroyWindow(open.window);
        }
        let instance = GetModuleHandleW(null());
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hIcon: LoadIconW(instance, 1 as _),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: w!("RastroTareas"),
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
        let title = if chore == Chore::Clean { tw!("Limpiar el disco", "Clean up the disk") } else { tw!("Desinstalar programas", "Uninstall programs") };
        let window = CreateWindowExW(0, class.lpszClassName, title, style, ((over.left + over.right - wide_) / 2).max(0), ((over.top + over.bottom - tall) / 2).max(0), wide_, tall, owner, null_mut(), instance, null());
        if window.is_null() {
            return;
        }
        let theme = style::theme();
        for (what, value) in [(DWMWA_USE_IMMERSIVE_DARK_MODE, theme.dark as u32), (DWMWA_CAPTION_COLOR, theme.bar)] {
            DwmSetWindowAttribute(window, what as u32, &value as *const _ as *const c_void, 4);
        }
        let fonts = [
            style::font(window, px(12), &["Segoe UI Variable Text", "Segoe UI"]),
            style::font(window, px(14), &["Segoe UI Variable Text", "Segoe UI"]),
            style::font(window, px(12), &["Segoe Fluent Icons", "Segoe MDL2 Assets"]),
            style::font(window, px(20), &["Segoe Fluent Icons", "Segoe MDL2 Assets"]),
        ];
        let child = |class: PCWSTR, text: &str, style: u32, id: usize, (x, y, w, h): (i32, i32, i32, i32)| {
            let control = CreateWindowExW(0, class, wide(text).as_ptr(), WS_CHILD | WS_VISIBLE | WS_TABSTOP | style, px(x), px(y), px(w), px(h), window, id as HMENU, instance, null());
            SendMessageW(control, WM_SETFONT, fonts[0] as usize, 0);
            style::dress(control, theme.dark, (w!("DarkMode_Explorer"), w!("Explorer")));
            control
        };
        if chore == Chore::Programs {
            let find = child(w!("EDIT"), "", ES_AUTOHSCROLL as u32, FIND, (MARGIN + 10, 23, 380, 18));
            SendMessageW(find, EM_SETCUEBANNER, 1, tw!("Buscar un programa", "Find a program") as isize);
            child(w!("BUTTON"), "", 0, ORDER, (WIDTH - MARGIN - 210, 16, 210, 32));
        }
        let several = if chore == Chore::Clean { LVS_SINGLESEL } else { 0 };
        let name = if chore == Chore::Clean { t!("Qué se puede borrar", "What can be deleted") } else { t!("Programas instalados", "Installed programs") };
        let list = child(WC_LISTVIEWW, name, LVS_REPORT | LVS_OWNERDATA | LVS_NOCOLUMNHEADER | LVS_SHOWSELALWAYS | several, LIST, (MARGIN - 8, TOP, WIDTH - MARGIN * 2 + 16, HEIGHT - TOP - FOOT));
        SendMessageW(list, LVM_SETEXTENDEDLISTVIEWSTYLE, 0, (LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER) as isize);
        for (what, color) in [(LVM_SETBKCOLOR, theme.bar), (LVM_SETTEXTBKCOLOR, CLR_NONE as u32), (LVM_SETTEXTCOLOR, theme.text)] {
            SendMessageW(list, what, 0, color as isize);
        }
        // El alto de las filas lo manda el tamaño de los iconos. La lista se queda con ellos, y los libera.
        let spacer = ImageList_Create(1, px(ROW), ILC_COLOR32, 1, 0);
        SendMessageW(list, LVM_SETIMAGELIST, LVSIL_SMALL as usize, spacer);
        let column = LVCOLUMNW { mask: LVCF_WIDTH, cx: px(WIDTH - MARGIN * 2 + 16) - GetSystemMetricsForDpi(SM_CXVSCROLL, dpi), ..zeroed() };
        SendMessageW(list, LVM_INSERTCOLUMNW, 0, &column as *const _ as isize);
        child(w!("BUTTON"), "", BS_DEFPUSHBUTTON as u32, DO, (WIDTH - MARGIN - 160, HEIGHT - 48, 160, 32));
        let text = if chore == Chore::Clean { t!("Limpieza de Windows…", "Windows cleanup…") } else { t!("Apps de la Store…", "Store apps…") };
        child(w!("BUTTON"), text, 0, WINDOWS, (WIDTH - MARGIN - 160 - 170, HEIGHT - 48, 160, 32));

        let tasks = Arc::new(if chore == Chore::Clean { clean::tasks() } else { vec![] });
        let open = running();
        let rows: Vec<Row> = tasks.iter().map(|t| Row { name: t.name.clone(), detail: t.why.into(), on: t.on && !t.busy(&open), busy: t.busy(&open), ..Row::default() }).collect();
        let board = Rc::new(Board {
            window,
            chore,
            tasks,
            programs: RefCell::default(),
            shown: RefCell::new((0..rows.len()).collect()),
            rows: RefCell::new(rows),
            order: Cell::new(Order::Size),
            note: RefCell::default(),
            ready: Cell::new(false),
            working: Cell::new(false),
            gone: RefCell::default(),
            freed: Cell::new(0),
            moving: Cell::new(false),
            stop: Arc::default(),
            theme,
            dpi,
            fonts,
            field: CreateSolidBrush(theme.field),
        });
        OPEN.with(|o| *o.borrow_mut() = Some(board.clone()));
        board.look();
        board.arrange();
        ShowWindow(window, SW_SHOWNORMAL);
        SetFocus(list);
    }
}

fn day(date: u32) -> String {
    if date == 0 {
        return String::new();
    }
    // Un mediodía: que la hora de aquí no cambie de día.
    let time = SYSTEMTIME { wYear: (date / 10000) as u16, wMonth: (date / 100 % 100) as u16, wDay: (date % 100) as u16, wHour: 12, ..unsafe { zeroed() } };
    let mut out = [0u16; 64];
    use windows_sys::Win32::Globalization::{DATE_SHORTDATE, GetDateFormatEx};
    unsafe { GetDateFormatEx(null(), DATE_SHORTDATE, &time, null(), out.as_mut_ptr(), 64, null()) };
    text_of(&out)
}

impl Board {
    fn px(&self, units: i32) -> i32 {
        units * self.dpi as i32 / 96
    }

    fn control(&self, id: usize) -> HWND {
        unsafe { GetDlgItem(self.window, id as i32) }
    }

    /// Empieza a mirar qué hay.
    fn look(&self) {
        let (teller, stop) = (Teller(self.window as isize), self.stop.clone());
        if self.chore == Chore::Clean {
            let tasks = self.tasks.clone();
            thread::spawn(move || {
                tasks.par_iter().enumerate().for_each(|(i, task)| teller.say(News::Sum(i, task.measure(&stop))));
                teller.say(News::Looked);
            });
            return;
        }
        let side = self.px(28);
        thread::spawn(move || {
            let all = programs::list();
            teller.say(News::Programs(all.clone()));
            for (i, program) in all.iter().enumerate() {
                if stop.load(Relaxed) {
                    return;
                }
                if let Some(icon) = programs::icon(program, side) {
                    teller.say(News::Icon(i, icon));
                }
            }
            // Los que no dicen cuánto ocupan se miden.
            for (i, folder) in all.iter().enumerate().filter(|(_, p)| p.size == 0).filter_map(|(i, p)| Some((i, p.folder.as_ref()?))) {
                let size = clean::weigh(folder, &stop);
                if stop.load(Relaxed) {
                    return;
                }
                if size > 0 {
                    teller.say(News::Size(i, size));
                }
            }
            teller.say(News::Looked);
        });
    }

    fn chosen(&self) -> Vec<usize> {
        if self.chore == Chore::Clean {
            return self.rows.borrow().iter().enumerate().filter(|(_, r)| r.on && !r.busy && r.size != Some(0)).map(|r| r.0).collect();
        }
        let (list, shown, mut out, mut at) = (self.control(LIST), self.shown.borrow(), Vec::new(), -1);
        loop {
            at = unsafe { SendMessageW(list, LVM_GETNEXTITEM, at as usize, LVNI_SELECTED as isize) };
            match shown.get(at as usize) {
                Some(row) if at >= 0 => out.push(*row),
                _ => return out,
            }
        }
    }

    /// Ordena y filtra la lista de programas, sin perder lo elegido.
    fn arrange(&self) {
        let chosen = self.chosen();
        if self.chore == Chore::Programs {
            let find = text_in(self.control(FIND)).to_lowercase();
            let (rows, programs) = (self.rows.borrow(), self.programs.borrow());
            let mut shown: Vec<usize> = (0..rows.len()).filter(|i| !rows[*i].gone).filter(|i| find.split_whitespace().all(|w| programs[*i].name.to_lowercase().contains(w) || programs[*i].maker.to_lowercase().contains(w))).collect();
            shown.sort_by_cached_key(|i| {
                let row = &rows[*i];
                let first = match self.order.get() {
                    Order::Size => u64::MAX - row.size.unwrap_or(0),
                    Order::Date => u64::MAX - row.date as u64,
                    Order::Name => 0,
                };
                (first, row.name.to_lowercase())
            });
            drop(rows);
            *self.shown.borrow_mut() = shown;
        }
        let list = self.control(LIST);
        self.moving.set(true);
        unsafe {
            let count = self.shown.borrow().len();
            SendMessageW(list, LVM_SETITEMCOUNT, count, LVSICF_NOSCROLL as isize);
            // Hasta el borde: si no, se ve la raya donde acaba la columna.
            let mut area: RECT = zeroed();
            GetClientRect(list, &mut area);
            SendMessageW(list, LVM_SETCOLUMNWIDTH, 0, area.right as isize);
            if self.chore == Chore::Programs {
                let mark = |at: usize, on: bool| {
                    let state = LVITEMW { state: if on { LVIS_SELECTED } else { 0 }, stateMask: LVIS_SELECTED, ..zeroed() };
                    SendMessageW(list, LVM_SETITEMSTATE, at, &state as *const _ as isize);
                };
                mark(usize::MAX, false);
                let places: Vec<usize> = self.shown.borrow().iter().enumerate().filter(|(_, r)| chosen.contains(r)).map(|p| p.0).collect();
                places.into_iter().for_each(|at| mark(at, true));
            }
        }
        self.moving.set(false);
        self.refresh();
    }

    /// Pone al día el aviso y los botones.
    fn refresh(&self) {
        let chosen = self.chosen();
        let rows = self.rows.borrow();
        let size: u64 = chosen.iter().filter_map(|i| rows[*i].size).sum();
        let working = self.working.get();
        let button = match self.chore {
            Chore::Clean if size > 0 => tf!("Liberar {size}", "Free up {size}", size = short_size(size)),
            Chore::Clean => t!("Limpiar", "Clean up").into(),
            Chore::Programs if chosen.len() > 1 => tf!("Desinstalar {n}", "Uninstall {n}", n = thousands(chosen.len())),
            Chore::Programs => t!("Desinstalar", "Uninstall").into(),
        };
        unsafe {
            for (id, on) in [(DO, !working && !chosen.is_empty()), (FIND, !working), (ORDER, !working)] {
                let control = self.control(id);
                if !control.is_null() && IsWindowEnabled(control) != on as i32 {
                    EnableWindow(control, on as i32);
                }
            }
            SetWindowTextW(self.control(DO), wide(&button).as_ptr());
            if self.chore == Chore::Programs {
                let order = match self.order.get() {
                    Order::Size => tw!("Primero los más grandes", "Largest first"),
                    Order::Date => tw!("Primero los más nuevos", "Newest first"),
                    Order::Name => tw!("Por orden alfabético", "Alphabetical order"),
                };
                SetWindowTextW(self.control(ORDER), order);
            }
            RedrawWindow(self.window, null(), null_mut(), RDW_INVALIDATE | RDW_ALLCHILDREN);
        }
    }

    /// Lo que se lee abajo a la izquierda.
    fn summary(&self) -> String {
        let note = self.note.borrow();
        if !note.is_empty() {
            return note.clone();
        }
        let rows = self.rows.borrow();
        match self.chore {
            Chore::Clean if !self.ready.get() => t!("Mirando cuánto hay…", "Checking how much there is…").into(),
            Chore::Clean => tf!("Hay {size} en total", "{size} in total", size = short_size(rows.iter().filter_map(|r| r.size).sum())),
            Chore::Programs if rows.is_empty() && !self.ready.get() => t!("Buscando programas…", "Looking for programs…").into(),
            Chore::Programs => tf!("{n} programas", "{n} programs", n = thousands(self.shown.borrow().len())),
        }
    }

    fn news(&self, news: News) {
        match news {
            News::Programs(all) => {
                *self.rows.borrow_mut() = all
                    .iter()
                    .map(|p| {
                        let detail: Vec<String> = [p.maker.clone(), day(p.date)].into_iter().filter(|d| !d.is_empty()).collect();
                        Row { name: p.name.clone(), detail: detail.join("  ·  "), size: (p.size > 0).then_some(p.size), date: p.date, ..Row::default() }
                    })
                    .collect();
                *self.programs.borrow_mut() = all;
                return self.arrange();
            }
            News::Size(at, size) => {
                if let Some(row) = self.rows.borrow_mut().get_mut(at) {
                    row.size = Some(size);
                }
                // Que la fila no se mueva mientras se está eligiendo.
                if self.order.get() == Order::Size && !self.working.get() && self.chosen().is_empty() {
                    return self.arrange();
                }
            }
            News::Icon(at, icon) => match self.rows.borrow_mut().get_mut(at) {
                Some(row) => row.icon = icon,
                None => _ = unsafe { DestroyIcon(icon as HICON) },
            },
            News::Sum(at, sum) => {
                let row = &mut self.rows.borrow_mut()[at];
                (row.size, row.files) = (Some(sum.bytes), sum.files);
            }
            News::Cleaned(at, sum) => {
                self.freed.set(self.freed.get() + sum.bytes);
                let row = &mut self.rows.borrow_mut()[at];
                (row.size, row.files) = (Some(row.size.unwrap_or(0).saturating_sub(sum.bytes)), row.files.saturating_sub(sum.files));
                row.on = false;
            }
            News::Doing(what) => *self.note.borrow_mut() = what,
            News::Left(at, outcome) => {
                let program = self.programs.borrow()[at].clone();
                *self.note.borrow_mut() = match outcome {
                    Outcome::Gone => tf!("{name}: desinstalado", "{name}: uninstalled", name = program.name),
                    Outcome::Still => tf!("{name} sigue instalado", "{name} is still installed", name = program.name),
                    Outcome::Failed => tf!("No se pudo abrir el desinstalador de {name}", "Couldn't open the uninstaller for {name}", name = program.name),
                };
                if matches!(outcome, Outcome::Gone) {
                    self.gone.borrow_mut().push(program);
                }
            }
            News::Looked => self.ready.set(true),
            News::Done => return self.finish(),
        }
        self.refresh();
    }

    fn sure(&self, question: &str) -> bool {
        unsafe { MessageBoxW(self.window, wide(question).as_ptr(), wide(&text_in(self.window)).as_ptr(), MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES }
    }

    /// El botón principal.
    fn go(&self) {
        let chosen = self.chosen();
        if chosen.is_empty() || self.working.get() {
            return;
        }
        let (teller, window) = (Teller(self.window as isize), self.window as isize);
        let names: Vec<String> = chosen.iter().map(|i| self.rows.borrow()[*i].name.clone()).collect();
        if self.chore == Chore::Clean {
            let size: u64 = chosen.iter().filter_map(|i| self.rows.borrow()[*i].size).sum();
            if !self.sure(&tf!("Se borrará para siempre ({size}):\n\n{names}\n\nNo se puede deshacer. ¿Seguir?", "This will be deleted forever ({size}):\n\n{names}\n\nThis can't be undone. Continue?", size = short_size(size), names = names.join("\n"))) {
                return;
            }
            self.begin();
            let (tasks, stop) = (self.tasks.clone(), self.stop.clone());
            undo::apart(move || {
                for at in chosen {
                    teller.say(News::Doing(tf!("Limpiando: {name}…", "Cleaning: {name}…", name = tasks[at].name)));
                    teller.say(News::Cleaned(at, tasks[at].clean(window, &stop)));
                }
                teller.say(News::Done);
            });
            return;
        }
        let question = match names.as_slice() {
            [one] => tf!("Se abrirá el desinstalador de {name}. ¿Seguir?", "The uninstaller for {name} will open. Continue?", name = one),
            all => tf!("Se abrirá el desinstalador de cada uno, en orden:\n\n{names}\n\n¿Seguir?", "The uninstaller for each one will open, in order:\n\n{names}\n\nContinue?", names = all.join("\n")),
        };
        if !self.sure(&question) {
            return;
        }
        self.begin();
        let (all, stop) = (self.programs.borrow().clone(), self.stop.clone());
        thread::spawn(move || {
            shell::start();
            for at in chosen {
                if stop.load(Relaxed) {
                    break;
                }
                teller.say(News::Doing(tf!("Desinstalando {name}…", "Uninstalling {name}…", name = all[at].name)));
                teller.say(News::Left(at, all[at].uninstall(window)));
            }
            teller.say(News::Done);
        });
    }

    fn begin(&self) {
        self.working.set(true);
        self.freed.set(0);
        self.gone.borrow_mut().clear();
        self.refresh();
    }

    fn finish(&self) {
        self.working.set(false);
        if self.chore == Chore::Clean {
            *self.note.borrow_mut() = match self.freed.get() {
                0 => t!("No se pudo borrar nada: está en uso", "Nothing could be deleted: it's in use").into(),
                freed => tf!("Se han liberado {size}", "{size} freed up", size = short_size(freed)),
            };
            crate::window::drives_changed();
            return self.refresh();
        }
        let gone = self.gone.take();
        let programs = self.programs.borrow().clone();
        let mut others = Vec::new();
        for (row, program) in self.rows.borrow_mut().iter_mut().zip(programs) {
            // Se vuelve a mirar: uno puede haberse llevado a otros.
            row.gone = !program.installed();
            if !row.gone {
                others.push(program);
            }
        }
        let left: Vec<PathBuf> = gone.iter().flat_map(|g| g.leftovers(&others)).collect();
        self.arrange();
        crate::window::drives_changed();
        self.offer(left);
    }

    /// Lo que dejaron, a la papelera si la persona quiere.
    fn offer(&self, left: Vec<PathBuf>) {
        if left.is_empty() {
            return;
        }
        let paths: Vec<String> = left.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        if !self.sure(&tf!("Han quedado estas carpetas:\n\n{names}\n\nPueden tener ajustes o partidas guardadas. ¿Llevarlas a la papelera?", "These folders were left behind:\n\n{names}\n\nThey may contain settings or saved games. Move them to the Recycle Bin?", names = paths.join("\n"))) {
            return;
        }
        let window = self.window as isize;
        undo::apart(move || drop(undo::recycle(window, &paths)));
        *self.note.borrow_mut() = t!("Los restos van a la papelera", "The leftovers go to the Recycle Bin").into();
        self.refresh();
    }

    /// Marca o desmarca una fila de la limpieza.
    fn turn(&self, at: i32) {
        if self.chore != Chore::Clean || self.working.get() || at < 0 {
            return;
        }
        if let Some(row) = self.rows.borrow_mut().get_mut(at as usize).filter(|r| !r.busy) {
            row.on = !row.on;
        }
        self.note.borrow_mut().clear();
        self.refresh();
    }

    unsafe fn paint(&self) {
        unsafe {
            let mut paint: PAINTSTRUCT = zeroed();
            let dc = BeginPaint(self.window, &mut paint);
            let (t, mut all): (_, RECT) = (self.theme, zeroed());
            GetClientRect(self.window, &mut all);
            fill(dc, &all, t.bar);
            let area = |left: i32, top: i32, right: i32, bottom: i32| RECT { left: self.px(left), top: self.px(top), right: self.px(right), bottom: self.px(bottom) };
            if self.chore == Chore::Programs {
                round(dc, &area(MARGIN, 16, MARGIN + 400, 48), self.px(4), t.field, t.line);
            } else {
                let text = t!("Solo cosas que los programas vuelven a crear. Tus documentos no se tocan.", "Only things that programs create again. Your documents aren't touched.");
                draw(dc, self.fonts[1], t.text, text, area(MARGIN, 16, WIDTH - MARGIN, 48), DT_END_ELLIPSIS);
            }
            fill(dc, &area(0, HEIGHT - FOOT, WIDTH, HEIGHT - FOOT + 1), t.line);
            draw(dc, self.fonts[0], t.quiet, &self.summary(), area(MARGIN, HEIGHT - 48, WIDTH - MARGIN - 342, HEIGHT - 16), DT_END_ELLIPSIS);
            EndPaint(self.window, &paint);
        }
    }

    unsafe fn paint_row(&self, dc: HDC, at: usize) {
        let (rows, shown, t) = (self.rows.borrow(), self.shown.borrow(), self.theme);
        let Some(row) = shown.get(at).and_then(|i| rows.get(*i)) else { return };
        let list = self.control(LIST);
        unsafe {
            let mut area = RECT { left: LVIR_BOUNDS as i32, ..zeroed() };
            SendMessageW(list, LVM_GETITEMRECT, at, &mut area as *mut _ as isize);
            let state = SendMessageW(list, LVM_GETITEMSTATE, at, (LVIS_SELECTED | LVIS_FOCUSED) as isize) as u32;
            let hot = SendMessageW(list, LVM_GETHOTITEM, 0, 0) == at as isize;
            let chosen = self.chore == Chore::Programs && state & LVIS_SELECTED != 0;
            let focus = state & LVIS_FOCUSED != 0 && GetFocus() == list && SendMessageW(list, WM_QUERYUISTATE, 0, 0) as u32 & UISF_HIDEFOCUS == 0;
            fill(dc, &area, t.bar);
            let back = match (chosen, hot) {
                (true, true) => t.selected_hot,
                (true, false) => t.selected,
                (false, true) => t.row_hot,
                (false, false) => t.bar,
            };
            let inner = RECT { top: area.top + self.px(1), bottom: area.bottom - self.px(1), ..area };
            if back != t.bar || focus {
                round(dc, &inner, self.px(4), back, if focus { t.text } else { back });
            }
            let (left, middle) = (area.left + self.px(8), (area.top + area.bottom) / 2);
            if self.chore == Chore::Clean {
                let side = self.px(18);
                let square = RECT { left: left + self.px(5), top: middle - side / 2, right: left + self.px(5) + side, bottom: middle - side / 2 + side };
                let (back, border) = if row.busy { (t.bar, t.disabled) } else if row.on { (t.accent, t.accent) } else { (t.field, t.quiet) };
                round(dc, &square, self.px(3), back, border);
                if row.on && !row.busy {
                    draw(dc, self.fonts[2], t.on_accent, "\u{E73E}", square, DT_CENTER);
                }
            } else if row.icon != 0 {
                let side = self.px(28);
                DrawIconEx(dc, left, middle - side / 2, row.icon as HICON, side, side, 0, null_mut(), DI_NORMAL);
            } else {
                draw(dc, self.fonts[3], t.quiet, "\u{ECAA}", RECT { left, right: left + self.px(28), ..area }, DT_CENTER);
            }
            let size = match row.size {
                Some(0) if self.chore == Chore::Clean => t!("Nada", "Nothing").into(),
                Some(size) => short_size(size),
                None if self.chore == Chore::Clean => "…".into(),
                None => String::new(),
            };
            let right = area.right - self.px(12);
            draw(dc, self.fonts[1], if row.busy { t.disabled } else { t.text }, &size, RECT { left: right - self.px(100), right, ..area }, DT_RIGHT);
            let text = RECT { left: left + self.px(42), right: right - self.px(108), top: area.top + self.px(6), bottom: middle + self.px(1) };
            draw(dc, self.fonts[1], if row.busy { t.disabled } else { t.text }, &row.name, text, DT_END_ELLIPSIS);
            let below = RECT { top: middle, bottom: area.bottom - self.px(5), ..text };
            draw(dc, self.fonts[0], t.quiet, &self.detail(row), below, DT_END_ELLIPSIS);
        }
    }

    fn detail(&self, row: &Row) -> String {
        if row.busy { t!("Está abierto: ciérralo para poder limpiarlo", "It's open: close it to clean it").into() } else { row.detail.clone() }
    }

    unsafe fn notify(&self, header: *const NMHDR) -> LRESULT {
        unsafe {
            let id = (*header).idFrom;
            match (*header).code {
                // Para los lectores de pantalla: a la vista se dibuja aparte.
                LVN_GETDISPINFOW => {
                    let item = &mut (*(header as *mut NMLVDISPINFOW)).item;
                    if item.mask & LVIF_TEXT != 0 && item.cchTextMax > 0 {
                        let (rows, shown) = (self.rows.borrow(), self.shown.borrow());
                        let text = shown.get(item.iItem as usize).and_then(|i| rows.get(*i)).map(|r| {
                            let mark = match (self.chore, r.on) {
                                (Chore::Programs, _) => "",
                                (_, true) => t!("Marcado: ", "Checked: "),
                                (_, false) => t!("Sin marcar: ", "Not checked: "),
                            };
                            format!("{mark}{}, {}, {}", r.name, r.size.map(short_size).unwrap_or_default(), self.detail(r))
                        });
                        let mut text = wide(&text.unwrap_or_default());
                        text.truncate(item.cchTextMax as usize);
                        *text.last_mut().unwrap() = 0;
                        text.as_ptr().copy_to(item.pszText, text.len());
                    }
                    0
                }
                NM_CUSTOMDRAW if id == LIST => {
                    let info = &*(header as *const NMLVCUSTOMDRAW);
                    (match info.nmcd.dwDrawStage {
                        CDDS_PREPAINT => CDRF_NOTIFYITEMDRAW,
                        CDDS_ITEMPREPAINT => {
                            self.paint_row(info.nmcd.hdc, info.nmcd.dwItemSpec);
                            CDRF_SKIPDEFAULT
                        }
                        _ => CDRF_DODEFAULT,
                    }) as LRESULT
                }
                NM_CLICK | NM_DBLCLK if id == LIST => {
                    self.turn((*(header as *const NMITEMACTIVATE)).iItem);
                    0
                }
                LVN_KEYDOWN if (*(header as *const NMLVKEYDOWN)).wVKey == VK_SPACE => {
                    self.turn(SendMessageW((*header).hwndFrom, LVM_GETNEXTITEM, usize::MAX, LVNI_FOCUSED as isize) as i32);
                    0
                }
                LVN_ITEMCHANGED | LVN_ODSTATECHANGED if self.chore == Chore::Programs && !self.working.get() && !self.moving.get() => {
                    // Se juntan: elegir muchos avisa una vez por cada uno.
                    SetTimer(self.window, 1, 15, None);
                    0
                }
                NM_CUSTOMDRAW => {
                    let (info, t) = (&*(header as *const NMCUSTOMDRAW), self.theme);
                    let is = |state| info.uItemState & state != 0;
                    let main = id == DO && !is(CDIS_DISABLED);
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
        if message == WM_NEWS {
            let news = *Box::from_raw(lparam as *mut News);
            if let Some(board) = current().filter(|b| b.window == window) {
                board.news(news);
            }
            return 0;
        }
        let Some(board) = current().filter(|b| b.window == window) else { return DefWindowProcW(window, message, wparam, lparam) };
        match message {
            WM_PAINT => board.paint(),
            WM_ERASEBKGND => return 1,
            WM_COMMAND => match (wparam & 0xFFFF, (wparam >> 16) as u32) {
                (CLOSE, _) => drop(PostMessageW(window, WM_CLOSE, 0, 0)),
                (DO, _) if IsWindowEnabled(board.control(DO)) != 0 => board.go(),
                (FIND, EN_CHANGE) => board.arrange(),
                (ORDER, _) => {
                    board.order.set(match board.order.get() {
                        Order::Size => Order::Date,
                        Order::Date => Order::Name,
                        Order::Name => Order::Size,
                    });
                    board.arrange();
                }
                (WINDOWS, _) => {
                    let page = if board.chore == Chore::Clean { w!("ms-settings:storagesense") } else { w!("ms-settings:appsfeatures") };
                    ShellExecuteW(window, null(), page, null(), null(), SW_SHOWNORMAL);
                }
                _ => {}
            },
            WM_TIMER => {
                KillTimer(window, 1);
                board.note.borrow_mut().clear();
                board.refresh();
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                SetTextColor(wparam as HDC, if message == WM_CTLCOLOREDIT { board.theme.text } else { board.theme.disabled });
                SetBkColor(wparam as HDC, board.theme.field);
                return board.field as LRESULT;
            }
            WM_NOTIFY => return board.notify(lparam as *const NMHDR),
            WM_DESTROY => {
                board.stop.store(true, Relaxed);
                OPEN.with(|o| o.borrow_mut().take());
                for thing in [board.fonts[0], board.fonts[1], board.fonts[2], board.fonts[3], board.field] {
                    DeleteObject(thing);
                }
                board.rows.borrow().iter().filter(|r| r.icon != 0).for_each(|r| _ = DestroyIcon(r.icon as HICON));
            }
            _ => return DefWindowProcW(window, message, wparam, lparam),
        }
        0
    }
}
