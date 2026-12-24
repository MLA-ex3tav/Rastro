//! Trabajo en segundo plano. La ventana solo recibe avisos con el resultado ya hecho.

use std::{
    io,
    ptr::null_mut,
    sync::{Arc, Condvar, Mutex, RwLock, atomic::{AtomicBool, Ordering}, mpsc},
    thread,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0},
    Storage::FileSystem::*,
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx},
        Threading::WaitForSingleObject,
    },
    UI::Shell::{SHFILEINFOW, SHGFI_SMALLICON, SHGFI_SYSICONINDEX, SHGetFileInfoW},
};

use crate::{
    feed,
    folder::{self, Move, Place, Row, wide},
    index::Index,
    measure,
    picture::{self, Picture},
    update::News,
    wire::Message,
};

const MAX_RESULTS: usize = 500;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Phase {
    /// Nadie ha buscado todavía: abrir una ventana no recorre el disco.
    Idle,
    Asking,
    Reading,
    /// Todos los discos, con los cambios al momento.
    Ready,
    /// Solo la carpeta personal, sin seguir los cambios.
    Limited,
}

#[derive(Clone)]
pub struct Status {
    pub phase: Phase,
    pub reading: Vec<String>,
}

/// Contenido de un lugar, listo para mostrar.
pub struct Listing {
    pub place: Place,
    pub step: Move,
    /// Ruta que debe quedar elegida.
    pub choose: Option<String>,
    pub rows: io::Result<Vec<Row>>,
    pub total: usize,
}

pub enum Event {
    Status,
    Listed { turn: u64, listing: Listing },
    /// Tamaños y fechas de resultados ya mostrados.
    Details { turn: u64, rows: Vec<Row>, gone: Vec<u32> },
    /// Algo cambió en la carpeta a la vista.
    Changed { turn: u64 },
    Icon { path: String, icon: i32 },
    /// Subcarpetas para el panel lateral: nombre visible y ruta.
    Branch { item: isize, children: Vec<(String, String)> },
    Opened { problem: Option<&'static str> },
    /// Cómo va un informe.
    Note { turn: u64, text: String },
    /// Miniatura pedida; `None` si se descartó por ir demasiado atrasada y puede volver a pedirse.
    Thumb { key: ThumbKey, picture: Option<Picture> },
    Update(News),
    /// Mejor que pegue Windows en esa carpeta.
    PasteByWindows { folder: String },
}

/// Ruta y fecha: si el archivo cambia, su miniatura es otra.
pub type ThumbKey = (String, u64);

pub struct Query {
    pub turn: u64,
    pub step: Move,
    pub folder: String,
    pub text: String,
}

pub struct App {
    index: RwLock<Index>,
    status: Mutex<Status>,
    known: measure::Known,
    notify: Box<dyn Fn(Event) + Send + Sync>,
}

/// Detiene la vigilancia de una carpeta al soltarse.
pub struct Watch(Arc<AtomicBool>);

impl Drop for Watch {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl App {
    pub fn new(notify: impl Fn(Event) + Send + Sync + 'static) -> &'static App {
        Box::leak(Box::new(App {
            index: RwLock::default(),
            status: Mutex::new(Status { phase: Phase::Idle, reading: vec![] }),
            known: measure::Known::default(),
            notify: Box::new(notify),
        }))
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn send(&self, event: Event) {
        (self.notify)(event);
    }

    fn update(&self, change: impl FnOnce(&mut Status)) {
        change(&mut self.status.lock().unwrap());
        self.send(Event::Status);
    }

    /// Un hilo por lectura: una red caída no bloquea la siguiente carpeta.
    pub fn list(&'static self, turn: u64, place: Place, step: Move, choose: Option<String>) {
        thread::spawn(move || {
            let Place::Folder(path) = &place else {
                let mut step = step;
                return folder::drives(|rows| {
                    let (total, choose) = (rows.len(), if step == Move::Stay { None } else { choose.clone() });
                    self.send(Event::Listed { turn, listing: Listing { place: Place::Computer, step, choose, rows: Ok(rows), total } });
                    // Las siguientes entregas solo completan los datos.
                    step = Move::Stay;
                });
            };
            let rows = folder::read(path, folder::shows_hidden());
            let total = rows.as_ref().map_or(0, Vec::len);
            self.send(Event::Listed { turn, listing: Listing { place, step, choose, rows, total } });
        });
    }

    /// Mide o compara sin parar la ventana. Al soltar lo que devuelve, lo deja.
    pub fn report(&'static self, turn: u64, place: Place, step: Move, choose: Option<String>) -> Watch {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        thread::spawn(move || {
            let send = |step, choose, rows: io::Result<Vec<Row>>| {
                let total = rows.as_ref().map_or(0, Vec::len);
                self.send(Event::Listed { turn, listing: Listing { place: place.clone(), step, choose, rows, total } });
            };
            let folder = place.folder().to_owned();
            let rows = match folder::read(&folder, true) {
                Ok(rows) => rows,
                Err(error) => return send(step, None, Err(error)),
            };
            if matches!(place, Place::Twins(_)) {
                send(step, None, Ok(vec![]));
                self.send(Event::Note { turn, text: "Buscando duplicados…".into() });
                return measure::twins(&folder, folder::shows_hidden(), &stopped, |rows, text| {
                    if !rows.is_empty() {
                        send(Move::Stay, None, Ok(rows));
                    }
                    self.send(Event::Note { turn, text });
                });
            }
            send(step, choose, Ok(rows.clone()));
            let mut rows = rows;
            measure::sizes(&mut rows, step == Move::Stay, &self.known, &stopped, |rows, text| {
                send(Move::Stay, None, Ok(rows.to_vec()));
                self.send(Event::Note { turn, text });
            });
        });
        Watch(stop)
    }

    /// Mira cuáles de estas filas ya no existen.
    pub fn still_there(&'static self, turn: u64, rows: Vec<Row>) {
        thread::spawn(move || {
            let gone: Vec<u32> = rows.iter().filter(|r| std::fs::symlink_metadata(r.path()).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)).map(|r| r.seq).collect();
            if !gone.is_empty() {
                self.send(Event::Details { turn, rows: vec![], gone });
            }
        });
    }

    pub fn watch(&'static self, turn: u64, path: &str) -> Watch {
        let stop = Arc::new(AtomicBool::new(false));
        let (stopped, path) = (stop.clone(), wide(path));
        thread::spawn(move || {
            let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE;
            let handle: HANDLE = unsafe { FindFirstChangeNotificationW(path.as_ptr(), 0, filter) };
            if handle == INVALID_HANDLE_VALUE {
                return;
            }
            let (mut quiet, mut lost) = (0, false);
            while !stopped.load(Ordering::Relaxed) {
                if unsafe { WaitForSingleObject(handle, 250) } == WAIT_OBJECT_0 {
                    // Una copia grande avisa mil veces: se agrupan.
                    thread::sleep(Duration::from_millis(150));
                    if unsafe { FindNextChangeNotification(handle) } == 0 {
                        lost = true;
                        break;
                    }
                    if !stopped.load(Ordering::Relaxed) {
                        self.send(Event::Changed { turn });
                    }
                    thread::sleep(Duration::from_millis(350));
                    continue;
                }
                // Windows no avisa si lo que desaparece es la propia carpeta.
                quiet += 1;
                if quiet % 6 == 0 && unsafe { GetFileAttributesW(path.as_ptr()) } == INVALID_FILE_ATTRIBUTES {
                    lost = true;
                    break;
                }
            }
            // Primero se suelta: mientras alguien la tenga abierta, Windows no termina de borrarla.
            unsafe { FindCloseChangeNotification(handle) };
            if lost {
                self.send(Event::Changed { turn });
            }
        });
        Watch(stop)
    }

    pub fn branch(&'static self, item: isize, path: String) {
        thread::spawn(move || {
            if path.is_empty() {
                return folder::drives(|rows| {
                    self.send(Event::Branch { item, children: rows.into_iter().map(|d| (d.label, d.name)).collect() });
                });
            }
            let mut rows = folder::read(&path, folder::shows_hidden()).unwrap_or_default();
            rows.retain(|r| r.dir);
            folder::sort(&mut rows, folder::Key::Name, false);
            self.send(Event::Branch { item, children: rows.into_iter().map(|r| (r.name.clone(), r.path())).collect() });
        });
    }

    /// Iconos propios de programas y accesos directos: hay que leer cada archivo.
    pub fn icons(&'static self) -> mpsc::Sender<String> {
        let (send, jobs) = mpsc::channel::<String>();
        thread::spawn(move || {
            unsafe { CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED as u32) };
            for path in jobs {
                let mut info: SHFILEINFOW = unsafe { std::mem::zeroed() };
                let size = size_of::<SHFILEINFOW>() as u32;
                let ok = unsafe { SHGetFileInfoW(wide(&path).as_ptr(), 0, &mut info, size, SHGFI_SYSICONINDEX | SHGFI_SMALLICON) };
                if ok != 0 {
                    self.send(Event::Icon { path, icon: info.iIcon });
                }
            }
        });
        send
    }

    /// Miniaturas: primero las últimas pedidas, que son las que están a la vista.
    pub fn thumbs(&'static self) -> mpsc::Sender<(ThumbKey, i32)> {
        let (send, jobs) = mpsc::channel::<(ThumbKey, i32)>();
        let line = Arc::new((Mutex::new(Vec::<(ThumbKey, i32)>::new()), Condvar::new()));
        for _ in 0..3 {
            let line = line.clone();
            thread::spawn(move || {
                crate::shell::start();
                loop {
                    let (key, side) = {
                        let mut waiting = line.1.wait_while(line.0.lock().unwrap(), |w| w.is_empty()).unwrap();
                        waiting.pop().unwrap()
                    };
                    let picture = picture::thumbnail(&key.0, side, true).unwrap_or_default();
                    self.send(Event::Thumb { key, picture: Some(picture) });
                }
            });
        }
        thread::spawn(move || {
            for job in jobs {
                let mut waiting = line.0.lock().unwrap();
                waiting.push(job);
                let dropped = if waiting.len() > 300 { Some(waiting.remove(0)) } else { None };
                drop(waiting);
                line.1.notify_one();
                if let Some((key, _)) = dropped {
                    self.send(Event::Thumb { key, picture: None });
                }
            }
        });
        send
    }

    /// Hilo de búsqueda: si se teclea rápido, salta directo a lo último escrito.
    pub fn searcher(&'static self) -> mpsc::Sender<Query> {
        let (send, jobs) = mpsc::channel::<Query>();
        thread::spawn(move || {
            let mut waiting = None;
            while let Some(job) = waiting.take().or_else(|| jobs.recv().ok()) {
                let Query { turn, step, folder, text } = jobs.try_iter().last().unwrap_or(job);
                let found = self.index.read().unwrap().search_in(&folder, &text, MAX_RESULTS);
                let (rows, total) = match found {
                    None => (Err(io::ErrorKind::Unsupported.into()), 0),
                    Some(found) => {
                        let row = |(i, h): (usize, crate::index::Hit)| Row { name: h.name, folder: h.folder, dir: h.dir, seq: i as u32, ..Default::default() };
                        (Ok(found.hits.into_iter().enumerate().map(row).collect::<Vec<_>>()), found.total)
                    }
                };
                let mut pending = rows.as_ref().cloned().unwrap_or_default();
                let place = Place::Search { folder, query: text };
                self.send(Event::Listed { turn, listing: Listing { place, step, choose: None, rows, total } });
                // La MFT resumida no trae tamaños ni fechas: se leen solo para lo encontrado.
                for some in pending.chunks_mut(25) {
                    waiting = jobs.try_recv().ok();
                    if waiting.is_some() {
                        break;
                    }
                    let mut gone = Vec::new();
                    for row in some.iter_mut() {
                        match std::fs::symlink_metadata(row.path()) {
                            Ok(meta) => row.fill(&meta),
                            // El índice puede ir por detrás del disco: no se enseña lo que ya no está.
                            Err(e) if e.kind() == io::ErrorKind::NotFound => gone.push(row.seq),
                            Err(_) => {}
                        }
                    }
                    self.send(Event::Details { turn, rows: some.to_vec(), gone });
                }
            }
        });
        send
    }

    /// Índice de la carpeta personal, sin pedir nada. No hace nada si ya hay una lectura en marcha.
    pub fn start_index(&'static self) {
        {
            let mut status = self.status.lock().unwrap();
            if !matches!(status.phase, Phase::Idle | Phase::Limited) {
                return;
            }
            status.phase = Phase::Reading;
        }
        thread::spawn(move || self.walk_home());
    }

    fn walk_home(&self) {
        self.update(|s| *s = Status { phase: Phase::Reading, reading: vec![] });
        if let Some(home) = std::env::home_dir() {
            if self.index.read().unwrap().len() == 0 {
                // La primera vez se llena a la vista: lo leído ya se puede buscar.
                thread::scope(|scope| {
                    let walk = scope.spawn(|| feed::walk(&home, &self.index));
                    while !walk.is_finished() {
                        thread::sleep(Duration::from_millis(400));
                        self.send(Event::Status);
                    }
                });
            } else {
                // Después se recorre aparte, para que lo ya indexado siga sirviendo.
                let fresh = RwLock::new(Index::default());
                feed::walk(&home, &fresh);
                *self.index.write().unwrap() = fresh.into_inner().unwrap();
            }
        }
        self.update(|s| {
            if s.phase == Phase::Reading && s.reading.is_empty() {
                s.phase = Phase::Limited;
            }
        });
    }

    /// Pide permiso de administrador para leer los nombres de todos los discos.
    pub fn index_everything(&'static self) {
        {
            // Solo desde un índice en reposo: nadie más escribe en él mientras tanto.
            let mut status = self.status.lock().unwrap();
            if !matches!(status.phase, Phase::Idle | Phase::Limited) {
                return;
            }
            status.phase = Phase::Asking;
        }
        thread::spawn(move || {
            self.send(Event::Status);
            if let Ok(Some(pipe)) = feed::launch_reader() {
                *self.index.write().unwrap() = Index::default();
                self.update(|s| *s = Status { phase: Phase::Reading, reading: vec![] });
                let mut last = Instant::now();
                feed::receive(pipe, &self.index, |message| self.received(message, &mut last));
                return self.walk_home();
            }
            if self.index.read().unwrap().len() == 0 {
                return self.walk_home();
            }
            self.update(|s| s.phase = Phase::Limited);
        });
    }

    fn received(&self, message: &Message, last: &mut Instant) {
        match message {
            Message::Volume { root } => self.update(|s| {
                if !s.reading.contains(root) {
                    s.reading.push(root.clone());
                }
            }),
            Message::Ready { root, .. } | Message::Failed { root } => self.update(|s| {
                s.reading.retain(|r| r != root);
                if s.reading.is_empty() {
                    s.phase = Phase::Ready;
                }
            }),
            _ if last.elapsed() > Duration::from_millis(500) => {
                *last = Instant::now();
                self.send(Event::Status);
            }
            _ => {}
        }
    }
}
