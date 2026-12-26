//! La ventana de las copias. Es un proceso aparte: cerrar Rastro no las corta, y todas las ventanas comparten la cola.

use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::VecDeque,
    ffi::c_void,
    mem::{size_of, zeroed},
    path::PathBuf,
    ptr::{null, null_mut},
    sync::{Arc, OnceLock, atomic::Ordering::Relaxed},
    thread,
    time::{Duration, Instant},
};

use windows::Win32::UI::Shell::{ITaskbarList3, TBPF_ERROR, TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED, TaskbarList};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::*, Gdi::*},
        System::{LibraryLoader::GetModuleHandleW, Threading::CreateMutexW},
        UI::{
            Controls::*,
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::*,
            Shell::ShellExecuteW,
            WindowsAndMessaging::*,
        },
    },
    w,
};

use crate::{
    lang::Text,
    copy::{self, Disk, Job, Order, Phase, Policy, Task},
    folder::wide,
    shell,
    style::{self, Theme, draw, fill, round, short_size, thousands},
    window,
};

pub const CLASS: &str = "RastroCopias";
/// Donde se deja la lista de lo que no salió, en la carpeta temporal.
pub const FAILED_LISTS: Text = Text("Rastro - lo que no salió.txt", "Rastro - what went wrong.txt");
/// Hay encargos nuevos en la carpeta.
const WM_LOOK: u32 = WM_APP;
/// Una copia ha cambiado de estado.
const WM_NEWS: u32 = WM_APP + 1;
/// Parar todo sin preguntar: lo pide el desinstalador.
pub const WM_LEAVE: u32 = WM_APP + 2;
const TIMER_TICK: usize = 1;
const TIMER_SHOW: usize = 2;

const WIDTH: i32 = 500;
const ROW: i32 = 116;
const MARGIN: i32 = 20;
const ROWS: usize = 4;
/// Botones de cada fila; el último es la X.
const SLOTS: usize = 5;
const FIRST: usize = 100;

struct Work {
    job: Arc<Job>,
    disks: Arc<OnceLock<[Disk; 2]>>,
    /// Venía de antes: espera a que la persona diga que siga.
    parked: Cell<bool>,
    begun: Cell<bool>,
    samples: RefCell<VecDeque<(Instant, u64)>>,
}

/// Lo que enseña una fila.
struct Face {
    title: String,
    detail: String,
    /// Avance, y si está parado.
    bar: Option<(f64, bool)>,
    buttons: Vec<(Act, &'static str)>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Pause,
    Go,
    Retry,
    Settle(Policy),
    List,
    Cancel,
}

#[derive(Clone, Copy)]
struct Fonts {
    title: HFONT,
    text: HFONT,
    glyph: HFONT,
}

struct Copier {
    window: HWND,
    folder: PathBuf,
    works: RefCell<Vec<Work>>,
    /// Encargos ya vistos, para no cargarlos dos veces.
    seen: RefCell<Vec<String>>,
    buttons: Vec<HWND>,
    acts: RefCell<Vec<Option<Act>>>,
    fonts: Cell<Fonts>,
    theme: Cell<Theme>,
    dpi: Cell<u32>,
    taskbar: Option<ITaskbarList3>,
    leaving: Cell<bool>,
}

thread_local!(static COPIER: OnceCell<&'static Copier> = const { OnceCell::new() });

/// Encarga una copia y avisa a quien las hace.
fn send(order: &Order) -> std::io::Result<()> {
    let folder = copy::jobs_folder().ok_or(std::io::ErrorKind::NotFound)?;
    order.save(&folder)?;
    launch(false)
}

/// Prepara y encarga lo pegado o soltado, y devuelve su número. Nada si es mejor que lo haga Windows.
pub fn take(to: &str, sources: &[String], cut: bool) -> Result<Option<String>, &'static str> {
    let folder = copy::long(to);
    let volumes = || {
        let home = copy::volume_of(&folder);
        sources.iter().any(|s| copy::volume_of(&copy::long(s)) == home)
    };
    // Mover dentro del mismo disco es solo cambiar el nombre, y para carpetas protegidas Windows pide permiso.
    if !copy::can_write(&folder) || (cut && volumes()) || sources.iter().any(|s| std::path::Path::new(s).file_name().is_none()) {
        return Ok(None);
    }
    let order = Order::new(to, sources, cut, crate::settings::verify())?;
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    send(&order).map(|()| Some(order.id)).map_err(|_| t!("No se pudo empezar la copia", "Couldn't start the copy"))
}

/// Extrae un archivo comprimido en su misma carpeta.
pub fn unpack(path: &str) -> Result<String, &'static str> {
    hire(Order::unpack(path)?, std::path::Path::new(path).parent())
}

/// Extrae un archivo comprimido en la carpeta elegida.
pub fn unpack_to(path: &str, folder: &str) -> Result<String, &'static str> {
    hire(Order::unpack_to(path, folder)?, Some(std::path::Path::new(folder)))
}

pub fn pack(sources: &[String], folder: &str) -> Result<String, &'static str> {
    hire(Order::pack(sources, folder)?, Some(std::path::Path::new(folder)))
}

fn hire(order: Order, folder: Option<&std::path::Path>) -> Result<String, &'static str> {
    if !folder.is_some_and(|f| copy::can_write(&copy::long(&f.to_string_lossy()))) {
        return Err(t!("Windows no te deja guardar nada en esta carpeta", "Windows doesn't let you save anything in this folder"));
    }
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    send(&order).map(|()| order.id).map_err(|_| t!("No se pudo empezar", "Couldn't start"))
}

fn launch(pending: bool) -> std::io::Result<()> {
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command.arg("--copy");
    if pending {
        command.arg("--pending");
    }
    command.spawn().map(drop)
}

/// Si quedaron copias a medias la última vez, las ofrece.
pub fn offer_pending() {
    if copy::jobs_folder().is_some_and(|folder| !copy::pending(&folder).is_empty()) {
        let _ = launch(true);
    }
}

pub fn run(pending: bool) {
    let Some(folder) = copy::jobs_folder() else { return };
    unsafe {
        let hash = folder.to_string_lossy().to_lowercase().bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
        let name = wide(&format!(r"Local\RastroCopias-{hash:016x}"));
        let start = Instant::now();
        let mutex = loop {
            let mutex = CreateMutexW(null(), 0, name.as_ptr());
            if mutex.is_null() || GetLastError() != ERROR_ALREADY_EXISTS {
                break mutex;
            }
            CloseHandle(mutex);
            // Ya hay quien copia. Si justo se estaba cerrando, le damos un momento.
            let other = FindWindowW(wide(CLASS).as_ptr(), null());
            if !other.is_null() {
                let mut id = 0;
                GetWindowThreadProcessId(other, &mut id);
                AllowSetForegroundWindow(id);
                if PostMessageW(other, WM_LOOK, 0, 0) != 0 {
                    return;
                }
            }
            if start.elapsed() > Duration::from_secs(10) {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        };
        shell::start();
        style::allow_dark_menus();
        let seen = open(folder.clone(), pending);
        CloseHandle(mutex);
        // Lo que llegó mientras se cerraba.
        if copy::pending(&folder).iter().any(|o| !seen.contains(&o.id)) {
            let _ = launch(false);
        }
    }
}

unsafe fn open(folder: PathBuf, pending: bool) -> Vec<String> {
    unsafe {
        let instance = GetModuleHandleW(null());
        let class_name = wide(CLASS);
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hIcon: LoadIconW(instance, 1 as _),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: class_name.as_ptr(),
            ..zeroed()
        };
        RegisterClassExW(&class);
        let window = CreateWindowExW(0, class.lpszClassName, tw!("Copias", "Copies"), STYLE, 0, 0, 100, 100, null_mut(), null_mut(), instance, null());
        if window.is_null() {
            return vec![];
        }
        let buttons = (0..ROWS * SLOTS)
            .map(|i| CreateWindowExW(0, w!("BUTTON"), w!(""), WS_CHILD | WS_TABSTOP, 0, 0, 0, 0, window, (FIRST + i) as HMENU, instance, null()))
            .collect();
        let copier: &'static Copier = Box::leak(Box::new(Copier {
            window,
            folder,
            works: RefCell::default(),
            seen: RefCell::default(),
            buttons,
            acts: RefCell::new(vec![None; ROWS * SLOTS]),
            fonts: Cell::new(zeroed()),
            theme: Cell::new(style::theme()),
            dpi: Cell::new(GetDpiForWindow(window)),
            taskbar: windows::Win32::System::Com::CoCreateInstance(&TaskbarList, None, windows::Win32::System::Com::CLSCTX_ALL).ok(),
            leaving: Cell::new(false),
        }));
        COPIER.with(|c| c.set(copier).ok().unwrap());
        copier.dress();
        copier.scale();
        copier.centre();
        copier.look(pending);
        // Lo que acaba enseguida no enseña ninguna ventana.
        SetTimer(window, TIMER_SHOW, 600, None);
        SetTimer(window, TIMER_TICK, 250, None);
        let mut message: MSG = zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(window, &message) == 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        copier.seen.take()
    }
}

const STYLE: u32 = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;

pub fn time_left(seconds: f64) -> String {
    let seconds = seconds.ceil() as u64;
    match seconds {
        0..5 => t!("quedan unos segundos", "a few seconds left").into(),
        5..60 => tf!("quedan {seconds} s", "{seconds} s left", seconds = seconds.next_multiple_of(5)),
        60..90 => t!("queda 1 min", "1 min left").into(),
        90..3600 => tf!("quedan {minutes} min", "{minutes} min left", minutes = (seconds + 30) / 60),
        _ => tf!("quedan {hours} h {minutes} min", "{hours} h {minutes} min left", hours = seconds / 3600, minutes = seconds % 3600 / 60),
    }
}

impl Work {
    fn face(&self) -> Face {
        let job = &self.job;
        let order = job.order.lock().unwrap().clone();
        let phase = job.phase.lock().unwrap().clone();
        let target = std::path::Path::new(&order.to).file_name().map_or(order.to.clone(), |n| n.to_string_lossy().into_owned());
        let (total, done) = (job.files.load(Relaxed), job.files_done.load(Relaxed));
        let what = match order.from.as_slice() {
            [(path, _)] if total <= 1 || !self.begun.get() => format!("«{}»", std::path::Path::new(path).file_name().unwrap_or_default().to_string_lossy()),
            many if total == 0 => tf!("{many} elementos", "{many} items", many = thousands(many.len())),
            _ => tf!("{total} archivos", "{total} files", total = thousands(total)),
        };
        let title = match order.task {
            Task::Unpack => tf!("Extrayendo {what}", "Extracting {what}", what = what),
            Task::Pack => tf!("Comprimiendo {what} en «{target}»", "Compressing {what} in “{target}”", what = what, target = target),
            Task::Copy if order.cut => tf!("Moviendo {what} a «{target}»", "Moving {what} to “{target}”", what = what, target = target),
            Task::Copy => tf!("Copiando {what} a «{target}»", "Copying {what} to “{target}”", what = what, target = target),
        };
        let (bytes, bytes_done) = (job.bytes.load(Relaxed), job.bytes_done.load(Relaxed));
        let part = if bytes == 0 { 0.0 } else { (bytes_done as f64 / bytes as f64).min(1.0) };
        let percent = format!("{} %", (part * 100.0) as u32);
        if self.parked.get() {
            return Face { title, detail: t!("Se quedó a medias la última vez", "Left unfinished last time").into(), bar: None, buttons: vec![(Act::Go, t!("Reanudar", "Resume"))] };
        }
        if !self.begun.get() {
            return Face { title, detail: t!("En espera: hay otro trabajo usando el mismo disco", "Waiting: another job is using the same drive").into(), bar: None, buttons: vec![] };
        }
        match phase {
            Phase::Looking => Face { title, detail: tf!("Preparando… {total} archivos", "Preparing… {total} files", total = thousands(total)), bar: Some((0.0, false)), buttons: vec![] },
            Phase::Asking { same_name, alike } => {
                let title = if same_name == 1 { tf!("Ya hay un archivo con ese nombre en «{target}»", "There is already a file with that name in “{target}”", target = target) } else { tf!("{same_name} archivos ya existen en «{target}»", "{same_name} files already exist in “{target}”", same_name = thousands(same_name), target = target) };
                let detail = match alike {
                    0 => t!("¿Qué hago con lo que ya existe?", "What should happen to what's already there?").into(),
                    _ if alike == same_name => t!("Mismo tamaño y fecha: parecen iguales. ¿Qué hago?", "Same size and date: they look identical. What now?").into(),
                    1 => t!("Uno tiene el mismo tamaño y fecha. ¿Qué hago con lo que ya existe?", "One has the same size and date. What should happen to what's already there?").into(),
                    _ => tf!("{alike} tienen el mismo tamaño y fecha. ¿Qué hago con lo que ya existe?", "{alike} have the same size and date. What should happen to what's already there?", alike = thousands(alike)),
                };
                let settle = |policy, text| (Act::Settle(policy), text);
                let buttons = vec![settle(Policy::Replace, t!("Reemplazar", "Replace")), settle(Policy::Newer, t!("Si es más nuevo", "If newer")), settle(Policy::Skip, t!("Saltar", "Skip")), settle(Policy::Both, t!("Dejar los dos", "Keep both"))];
                Face { title, detail, bar: None, buttons }
            }
            Phase::Halted(reason) => Face { title, detail: reason, bar: Some((part, true)), buttons: vec![(Act::Retry, t!("Reintentar", "Try again"))] },
            Phase::Copying if job.paused() => {
                let detail = if job.counting.load(Relaxed) {
                    t!("En pausa", "Paused").into()
                } else {
                    tf!("En pausa · {percent}", "Paused · {percent}", percent = percent)
                };
                Face { title, detail, bar: Some((if job.counting.load(Relaxed) { 0.0 } else { part }, true)), buttons: vec![(Act::Go, t!("Reanudar", "Resume"))] }
            }
            Phase::Copying if job.counting.load(Relaxed) => {
                let samples = self.samples.borrow();
                let mut detail = String::from(t!("Contando y copiando…", "Counting and copying…"));
                if let (Some(first), Some(last)) = (samples.front(), samples.back())
                    && last.0 - first.0 >= Duration::from_secs(1)
                {
                    let speed = (last.1.saturating_sub(first.1)) as f64 / (last.0 - first.0).as_secs_f64();
                    detail += &format!(" · {}/s", short_size(speed as u64));
                }
                if done > 0 {
                    detail += &tf!(" · {done} archivos", " · {done} files", done = thousands(done));
                }
                Face { title, detail, bar: Some((0.0, false)), buttons: vec![(Act::Pause, t!("Pausar", "Pause"))] }
            }
            Phase::Copying => {
                let samples = self.samples.borrow();
                let mut detail = percent;
                if let (Some(first), Some(last)) = (samples.front(), samples.back())
                    && last.0 - first.0 >= Duration::from_secs(1)
                {
                    let speed = (last.1.saturating_sub(first.1)) as f64 / (last.0 - first.0).as_secs_f64();
                    detail += &format!(" · {}/s", short_size(speed as u64));
                    if speed > 1.0 {
                        detail += &format!(" · {}", time_left(bytes.saturating_sub(bytes_done) as f64 / speed));
                    }
                }
                if total > 1 {
                    detail += &tf!(" · {done} de {total}", " · {done} of {total}", done = thousands(done), total = thousands(total));
                }
                if order.task == Task::Unpack && done > 1 {
                    detail += &tf!(" · {done} archivos", " · {done} files", done = thousands(done));
                }
                Face { title, detail, bar: Some((part, false)), buttons: vec![(Act::Pause, t!("Pausar", "Pause"))] }
            }
            Phase::Deleting => Face { title, detail: t!("Copiado. Quitando los originales…", "Copied. Removing the originals…").into(), bar: Some((1.0, false)), buttons: vec![] },
            Phase::Done | Phase::Stopped => {
                let failures = job.failures.lock().unwrap();
                let (one, n) = (failures.len() == 1, thousands(failures.len()));
                let title = match order.task {
                    Task::Unpack if one => t!("Un elemento no se extrajo bien", "One item wasn't extracted properly").into(),
                    Task::Unpack => tf!("{n} elementos no se extrajeron bien", "{n} items weren't extracted properly", n = n),
                    Task::Pack if one => t!("Un elemento no se comprimió bien", "One item wasn't compressed properly").into(),
                    Task::Pack => tf!("{n} elementos no se comprimieron bien", "{n} items weren't compressed properly", n = n),
                    Task::Copy if order.cut && one => t!("Un elemento no se movió bien", "One item wasn't moved properly").into(),
                    Task::Copy if order.cut => tf!("{n} elementos no se movieron bien", "{n} items weren't moved properly", n = n),
                    Task::Copy if one => t!("Un elemento no se copió bien", "One item wasn't copied properly").into(),
                    Task::Copy => tf!("{n} elementos no se copiaron bien", "{n} items weren't copied properly", n = n),
                };
                let detail = failures.first().map(|(path, reason)| format!("{}: {reason}", std::path::Path::new(path).file_name().unwrap_or_default().to_string_lossy())).unwrap_or_default();
                Face { title, detail, bar: None, buttons: vec![(Act::List, t!("Ver la lista", "View list"))] }
            }
        }
    }

    fn needs_person(&self) -> bool {
        self.parked.get() || matches!(*self.job.phase.lock().unwrap(), Phase::Asking { .. } | Phase::Halted(_) | Phase::Done)
    }

    /// Ocupa sus discos ahora mismo.
    fn busy(&self) -> bool {
        self.begun.get() && !self.job.paused() && matches!(*self.job.phase.lock().unwrap(), Phase::Looking | Phase::Copying | Phase::Deleting)
    }
}

impl Copier {
    fn px(&self, units: i32) -> i32 {
        units * self.dpi.get() as i32 / 96
    }

    /// Recoge los encargos nuevos de la carpeta.
    fn look(&self, pending: bool) {
        for order in copy::pending(&self.folder) {
            if self.seen.borrow().contains(&order.id) {
                continue;
            }
            self.seen.borrow_mut().push(order.id.clone());
            let disks = Arc::new(OnceLock::new());
            let parked = pending || order.started(&self.folder);
            let (known, window, from, to) = (disks.clone(), self.window as isize, copy::long(&order.from[0].0), copy::long(&order.to));
            // Preguntar por un disco dormido o de red puede tardar.
            thread::spawn(move || {
                let _ = known.set([copy::disk_of(&from), copy::disk_of(&to)]);
                unsafe { PostMessageW(window as HWND, WM_NEWS, 0, 0) };
            });
            let job = Arc::new(Job::new(order, self.folder.clone()));
            self.works.borrow_mut().push(Work { job, disks, parked: Cell::new(parked), begun: Cell::new(false), samples: RefCell::default() });
        }
        self.arrange();
    }

    /// Empieza lo que puede empezar y coloca la ventana según lo que haya.
    fn arrange(&self) {
        {
            let mut works = self.works.borrow_mut();
            works.retain(|w| !match *w.job.phase.lock().unwrap() {
                Phase::Done => w.job.failures.lock().unwrap().is_empty(),
                Phase::Stopped => true,
                _ => false,
            });
            for i in 0..works.len() {
                let work = &works[i];
                let Some(disks) = work.disks.get().filter(|_| !work.begun.get() && !work.parked.get()) else { continue };
                let before = |(at, other): (usize, &Work)| {
                    let waits = at < i && !other.begun.get() && !other.parked.get();
                    at != i && (other.busy() || waits) && other.disks.get().is_none_or(|d| copy::clash(d, disks))
                };
                if works.iter().enumerate().any(before) {
                    continue;
                }
                work.begun.set(true);
                let (job, window) = (work.job.clone(), self.window as isize);
                thread::spawn(move || {
                    job.run();
                    unsafe { PostMessageW(window as HWND, WM_NEWS, 0, 0) };
                });
            }
        }
        if self.works.borrow().is_empty() {
            unsafe { DestroyWindow(self.window) };
            return;
        }
        if self.leaving.get() {
            return;
        }
        self.refresh();
        // Si hace falta una respuesta, no se espera.
        if self.works.borrow().iter().any(Work::needs_person) {
            self.show(true);
        }
    }

    fn show(&self, ask: bool) {
        unsafe {
            if IsWindowVisible(self.window) == 0 {
                ShowWindow(self.window, if ask { SW_SHOWNORMAL } else { SW_SHOWNOACTIVATE });
                if ask {
                    SetForegroundWindow(self.window);
                }
            }
        }
    }

    fn refresh(&self) {
        let works = self.works.borrow();
        let mut acts = vec![None; ROWS * SLOTS];
        for (row, work) in works.iter().take(ROWS).enumerate() {
            let face = work.face();
            for (slot, (act, text)) in face.buttons.iter().enumerate() {
                acts[row * SLOTS + slot] = Some((*act, *text));
            }
            acts[row * SLOTS + SLOTS - 1] = Some((Act::Cancel, if matches!(*work.job.phase.lock().unwrap(), Phase::Done) { t!("Quitar", "Dismiss") } else { t!("Cancelar", "Cancel") }));
        }
        unsafe {
            for (i, act) in acts.iter().enumerate() {
                let (button, slot) = (self.buttons[i], i % SLOTS);
                let old = self.acts.borrow()[i];
                if act.is_some_and(|a| a.1 != window::text_in(button)) || act.map(|a| a.0) != old {
                    if let Some((_, text)) = act {
                        SetWindowTextW(button, wide(text).as_ptr());
                    } else if GetFocus() == button {
                        SetFocus(self.buttons[i - slot + SLOTS - 1]);
                    }
                    ShowWindow(button, if act.is_some() { SW_SHOWNA } else { SW_HIDE });
                    InvalidateRect(button, null(), 0);
                }
            }
            *self.acts.borrow_mut() = acts.iter().map(|a| a.map(|a| a.0)).collect();
            let rows = works.len().min(ROWS) as i32;
            let more = if works.len() > ROWS { 28 } else { 0 };
            let mut area = RECT { left: 0, top: 0, right: self.px(WIDTH), bottom: self.px(rows * ROW + more) };
            windows_sys::Win32::UI::HiDpi::AdjustWindowRectExForDpi(&mut area, STYLE, 0, 0, self.dpi.get());
            let mut now: RECT = zeroed();
            GetWindowRect(self.window, &mut now);
            let (w, h) = (area.right - area.left, area.bottom - area.top);
            if (now.right - now.left, now.bottom - now.top) != (w, h) && IsIconic(self.window) == 0 {
                SetWindowPos(self.window, null_mut(), 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
            InvalidateRect(self.window, null(), 0);
        }
        let sum = |of: fn(&Work) -> u64| works.iter().map(of).sum::<u64>();
        let (total, done) = (sum(|w| w.job.bytes.load(Relaxed)), sum(|w| w.job.bytes_done.load(Relaxed)));
        let title = if total > 0 { tf!("{percent} % · Copias", "{percent}% · Copies", percent = (done.min(total) as f64 / total as f64 * 100.0) as u32) } else { t!("Copias", "Copies").into() };
        unsafe { SetWindowTextW(self.window, wide(&title).as_ptr()) };
        if let Some(bar) = &self.taskbar {
            let window = windows::Win32::Foundation::HWND(self.window as _);
            let state = match () {
                _ if works.iter().any(Work::needs_person) => TBPF_ERROR,
                _ if works.iter().all(|w| !w.busy()) => TBPF_PAUSED,
                _ if total == 0 => TBPF_NOPROGRESS,
                _ => TBPF_NORMAL,
            };
            unsafe {
                let _ = bar.SetProgressValue(window, done.min(total), total.max(1));
                let _ = bar.SetProgressState(window, state);
            }
        }
    }

    fn tick(&self) {
        for work in self.works.borrow().iter() {
            let mut samples = work.samples.borrow_mut();
            if work.busy() && *work.job.phase.lock().unwrap() == Phase::Copying {
                samples.push_back((Instant::now(), work.job.bytes_done.load(Relaxed)));
                while samples.front().is_some_and(|s| s.0.elapsed() > Duration::from_secs(6)) {
                    samples.pop_front();
                }
            } else {
                samples.clear();
            }
        }
        self.arrange();
    }

    fn act(&self, button: usize) {
        let Some(act) = self.acts.borrow().get(button).copied().flatten() else { return };
        {
            let works = self.works.borrow();
            let Some(work) = works.get(button / SLOTS) else { return };
            let job = &work.job;
            match act {
                Act::Pause => job.pause(true),
                Act::Go => {
                    work.parked.set(false);
                    job.pause(false);
                }
                Act::Retry => job.retry(),
                Act::Settle(policy) => job.answer(policy),
                Act::List => self.list(job),
                Act::Cancel if work.begun.get() && !matches!(*job.phase.lock().unwrap(), Phase::Done | Phase::Stopped) => {
                    job.cancel();
                }
                Act::Cancel => {
                    job.order.lock().unwrap().abandon(&self.folder);
                    drop(works);
                    self.works.borrow_mut().remove(button / SLOTS);
                }
            }
        }
        self.arrange();
    }

    /// Lo que no salió, en un texto que se abre con el programa de siempre.
    fn list(&self, job: &Job) {
        let text: String = job.failures.lock().unwrap().iter().map(|(path, reason)| format!("{path}\r\n    {reason}\r\n")).collect();
        let path = std::env::temp_dir().join(FAILED_LISTS.get());
        if std::fs::write(&path, format!("\u{FEFF}{text}")).is_ok() {
            unsafe { ShellExecuteW(self.window, w!("open"), wide(&path.to_string_lossy()).as_ptr(), null(), null(), SW_SHOWNORMAL) };
        }
    }

    /// Para todo dejando apuntado por dónde iba.
    fn leave(&self) {
        self.leaving.set(true);
        let jobs: Vec<Arc<Job>> = self.works.borrow().iter().filter(|w| w.begun.get()).map(|w| w.job.clone()).collect();
        jobs.iter().for_each(|j| j.stop());
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) && jobs.iter().any(|j| !matches!(*j.phase.lock().unwrap(), Phase::Done | Phase::Stopped)) {
            thread::sleep(Duration::from_millis(20));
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
        let font = |size, faces: &[&str]| style::font(self.window, self.px(size), faces);
        let old = self.fonts.replace(Fonts { title: font(13, &["Segoe UI Semibold"]), text: font(12, &["Segoe UI Variable Text", "Segoe UI"]), glyph: font(10, &["Segoe Fluent Icons", "Segoe MDL2 Assets"]) });
        for font in [old.title, old.text, old.glyph] {
            unsafe { DeleteObject(font) };
        }
        for (i, button) in self.buttons.iter().enumerate() {
            let (row, slot) = ((i / SLOTS) as i32, (i % SLOTS) as i32);
            let (x, y, w, h) = if slot as usize == SLOTS - 1 { (WIDTH - MARGIN - 24, row * ROW + 10, 28, 28) } else { (MARGIN + slot * 116, row * ROW + 72, 110, 30) };
            unsafe { SetWindowPos(*button, null_mut(), self.px(x), self.px(y), self.px(w), self.px(h), SWP_NOZORDER | SWP_NOACTIVATE) };
        }
    }

    unsafe fn centre(&self) {
        unsafe {
            let mut at: POINT = zeroed();
            GetCursorPos(&mut at);
            let mut screen = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..zeroed() };
            GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTOPRIMARY), &mut screen);
            let r = screen.rcWork;
            SetWindowPos(self.window, null_mut(), (r.left + r.right - self.px(WIDTH)) / 2, r.top + (r.bottom - r.top) / 3, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    unsafe fn paint(&self) {
        unsafe {
            let mut paint: PAINTSTRUCT = zeroed();
            let target = BeginPaint(self.window, &mut paint);
            let mut all: RECT = zeroed();
            GetClientRect(self.window, &mut all);
            let mut dc: HDC = null_mut();
            let buffer = BeginBufferedPaint(target, &all, BPBF_COMPATIBLEBITMAP, null(), &mut dc);
            self.paint_on(if buffer == 0 { target } else { dc }, &all);
            if buffer != 0 {
                EndBufferedPaint(buffer, 1);
            }
            EndPaint(self.window, &paint);
        }
    }

    fn paint_on(&self, dc: HDC, all: &RECT) {
        let (t, fonts, works) = (self.theme.get(), self.fonts.get(), self.works.borrow());
        fill(dc, all, t.bar);
        for (i, work) in works.iter().take(ROWS).enumerate() {
            let (face, top) = (work.face(), i as i32 * ROW);
            let line = |y: i32, h: i32, right: i32| RECT { left: self.px(MARGIN), top: self.px(top + y), right: self.px(WIDTH - right), bottom: self.px(top + y + h) };
            if i > 0 {
                fill(dc, &RECT { top: self.px(top), bottom: self.px(top) + 1, ..*all }, t.line);
            }
            draw(dc, fonts.title, t.text, &face.title, line(12, 22, MARGIN + 34), DT_END_ELLIPSIS);
            draw(dc, fonts.text, t.quiet, &face.detail, line(34, 20, MARGIN), DT_END_ELLIPSIS);
            if let Some((part, held)) = face.bar {
                let area = line(60, 4, MARGIN);
                round(dc, &area, self.px(2), t.pressed, t.pressed);
                let width = ((area.right - area.left) as f64 * part) as i32;
                if width > self.px(3) {
                    let color = if held { t.quiet } else { t.accent };
                    round(dc, &RECT { right: area.left + width, ..area }, self.px(2), color, color);
                }
            }
        }
        if works.len() > ROWS {
            let area = RECT { left: self.px(MARGIN), top: self.px(ROWS as i32 * ROW), right: all.right, bottom: all.bottom };
            draw(dc, fonts.text, t.quiet, &tf!("Y {n} más en espera", "And {n} more waiting", n = works.len() - ROWS), area, DT_END_ELLIPSIS);
        }
    }

    fn paint_button(&self, info: &NMCUSTOMDRAW) {
        let (t, fonts, dc, area) = (self.theme.get(), self.fonts.get(), info.hdc, info.rc);
        let is = |state| info.uItemState & state != 0;
        let button = info.hdr.hwndFrom;
        let focus = is(CDIS_FOCUS) && unsafe { SendMessageW(button, WM_QUERYUISTATE, 0, 0) } as u32 & UISF_HIDEFOCUS == 0;
        let cross = (info.hdr.idFrom - FIRST) % SLOTS == SLOTS - 1;
        fill(dc, &area, t.bar);
        let back = if is(CDIS_SELECTED) { t.pressed } else if is(CDIS_HOT) { t.hot } else if cross { t.bar } else { t.field };
        round(dc, &area, self.px(4), back, if focus { t.text } else if cross { back } else { t.line });
        if cross {
            return draw(dc, fonts.glyph, t.text, "\u{E711}", area, DT_CENTER);
        }
        draw(dc, fonts.text, t.text, &window::text_in(button), area, DT_CENTER);
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let Some(copier) = COPIER.with(|c| c.get().copied()) else { return DefWindowProcW(window, message, wparam, lparam) };
        match message {
            WM_LOOK => copier.look(false),
            WM_NEWS => copier.arrange(),
            WM_LEAVE => {
                copier.leave();
                DestroyWindow(window);
            }
            WM_TIMER if wparam == TIMER_SHOW => {
                KillTimer(window, TIMER_SHOW);
                copier.show(false);
            }
            WM_TIMER => copier.tick(),
            WM_PAINT => copier.paint(),
            WM_ERASEBKGND => return 1,
            // 2 es Escape: aquí no cierra nada.
            WM_COMMAND if wparam & 0xFFFF >= FIRST => copier.act((wparam & 0xFFFF) - FIRST),
            WM_NOTIFY if (*(lparam as *const NMHDR)).code == NM_CUSTOMDRAW => {
                copier.paint_button(&*(lparam as *const NMCUSTOMDRAW));
                return CDRF_SKIPDEFAULT as LRESULT;
            }
            WM_CLOSE => {
                let live = copier.works.borrow().iter().any(|w| w.begun.get() && !matches!(*w.job.phase.lock().unwrap(), Phase::Done | Phase::Stopped));
                let text = tw!("Se para aquí y podrás seguir la próxima vez que abras Rastro.\n\n¿Dejarla para luego?", "It stops here and you can continue the next time you open Rastro.\n\nLeave it for later?");
                if !live || MessageBoxW(window, text, tw!("Copias", "Copies"), MB_OKCANCEL | MB_ICONQUESTION) == IDOK {
                    copier.leave();
                    DestroyWindow(window);
                }
            }
            WM_ENDSESSION if wparam != 0 => copier.leave(),
            WM_SETTINGCHANGE => copier.dress(),
            WM_DPICHANGED => {
                copier.dpi.set(wparam as u32 & 0xFFFF);
                let r = &*(lparam as *const RECT);
                SetWindowPos(window, null_mut(), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                copier.scale();
                copier.refresh();
            }
            WM_DESTROY => PostQuitMessage(0),
            _ => return DefWindowProcW(window, message, wparam, lparam),
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_left_reads_like_a_person() {
        assert_eq!([2.0, 12.0, 70.0, 150.0, 7300.0].map(time_left), ["quedan unos segundos", "quedan 15 s", "queda 1 min", "quedan 3 min", "quedan 2 h 1 min"]);
    }
}
