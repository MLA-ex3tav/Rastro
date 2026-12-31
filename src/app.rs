//! Trabajo en segundo plano. La ventana solo recibe avisos con el resultado ya hecho.

use std::{
    collections::HashMap,
    io,
    ptr::null_mut,
    sync::{Arc, Condvar, Mutex, RwLock, atomic::{AtomicBool, Ordering}, mpsc},
    thread,
    time::{Duration, Instant},
};

use rayon::prelude::*;
use windows_sys::Win32::System::Threading;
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
    copy,
    feed,
    filter::Filter,
    folder::{self, Move, Place, Row, wide},
    guard,
    index::{Group, Index},
    measure,
    picture::{self, Picture},
    trash,
    undo::Undo,
    update::News,
    wire::Message,
};

const MAX_RESULTS: usize = 500;
/// Con filtros se busca para repasar, no para encontrar uno.
const MAX_FILTERED: usize = 5_000;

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
    /// Si ya llega ordenado con esta clave y sentido.
    pub sorted: Option<(folder::Key, bool)>,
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
    /// Se ha hecho algo que se puede deshacer, o se ha intentado: puede faltar algo en las listas.
    Did(Option<Undo>),
    /// Se ha deshecho, y si hay que poder volver a intentarlo.
    Undone { text: String, again: Option<Undo> },
    /// Donde no dejan entrar es un enlace antiguo: esta es la carpeta de verdad.
    Elsewhere { turn: u64, step: Move, to: String },
    /// Respuesta a entrar como administrador; `false` si se ha dicho que no.
    Unlocked { pane: usize, path: String, opened: io::Result<bool> },
    /// Se montó una imagen de disco y apareció esa unidad (o `None` si solo hay que refrescar).
    Mounted { drive: Option<String>, note: String },
}

/// Ruta y fecha: si el archivo cambia, su miniatura es otra.
pub type ThumbKey = (String, u64);

/// Las miniaturas que esperan.
#[derive(Default)]
struct Thumbs {
    waiting: Vec<(ThumbKey, i32)>,
    /// Si están en un disco sólido.
    solid: bool,
    /// Vídeos y música que se están abriendo.
    films: usize,
}

impl Thumbs {
    /// Lo que le toca a esta mano, y si es un vídeo. Los vídeos tardan mucho más: nunca ocupan todas las manos, y así las
    /// fotos que tengan al lado no esperan por ellos.
    fn next(&mut self, hand: usize) -> Option<((ThumbKey, i32), bool)> {
        // Un disco mecánico va peor cuantos más le piden a la vez.
        if hand >= 3 && !self.solid {
            return None;
        }
        let film = |path: &str| path.rsplit_once('.').is_some_and(|e| crate::media::is_media(&e.1.to_lowercase(), ""));
        let full = self.films >= if self.solid { 2 } else { 1 };
        let at = self.waiting.iter().rposition(|w| !full || !film(&w.0.0))?;
        let job = self.waiting.remove(at);
        let film = film(&job.0.0);
        self.films += film as usize;
        Some((job, film))
    }
}

pub struct Query {
    pub turn: u64,
    pub step: Move,
    pub folder: String,
    pub text: String,
    /// Ya no hace falta.
    pub stop: Arc<AtomicBool>,
}

pub struct App {
    index: RwLock<Index>,
    status: Mutex<Status>,
    known: measure::Known,
    notify: Box<dyn Fn(Event) + Send + Sync>,
}

/// Los de una carpeta que pasan el filtro, con sus datos.
fn look_at(group: &Group, filter: &Filter) -> Vec<(Row, u64)> {
    let row = |name: &str, meta: &std::fs::Metadata| {
        let mut row = Row { name: name.to_owned(), folder: group.folder.clone(), ..Default::default() };
        row.fill(meta);
        filter.fits(row.size, row.modified).then_some(row)
    };
    let folder = copy::long(&group.folder);
    if group.names.len() < 4 {
        let one = |(name, _, score): &(String, bool, u32)| Some((row(name, &std::fs::symlink_metadata(folder.join(name)).ok()?)?, (group.noise + score) as u64));
        return group.names.iter().filter_map(one).collect();
    }
    // Muchos juntos: leer la carpeta los trae todos de una vez.
    let wanted: HashMap<&str, u32> = group.names.iter().map(|n| (n.0.as_str(), n.2)).collect();
    let items = std::fs::read_dir(folder).into_iter().flatten().flatten();
    items
        .filter_map(|item| {
            let name = item.file_name();
            let name = name.to_str()?;
            let score = wanted.get(name)?;
            Some((row(name, &item.metadata().ok()?)?, (group.noise + score) as u64))
        })
        .collect()
}

/// Detiene la vigilancia de una carpeta al soltarse.
pub struct Watch(Arc<AtomicBool>);

impl Watch {
    pub fn over(stop: &Arc<AtomicBool>) -> Watch {
        Watch(stop.clone())
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// El icono propio de algo que está en el disco.
pub fn own_icon(path: &str) -> Option<i32> {
    let mut info: SHFILEINFOW = unsafe { std::mem::zeroed() };
    let size = size_of::<SHFILEINFOW>() as u32;
    let ok = unsafe { SHGetFileInfoW(wide(path).as_ptr(), 0, &mut info, size, SHGFI_SYSICONINDEX | SHGFI_SMALLICON) };
    (ok != 0).then_some(info.iIcon)
}

impl App {
    pub fn new(notify: impl Fn(Event) + Send + Sync + 'static) -> &'static App {
        let app: &App = Box::leak(Box::new(App {
            index: RwLock::default(),
            status: Mutex::new(Status { phase: Phase::Idle, reading: vec![] }),
            known: measure::Known::default(),
            notify: Box::new(notify),
        }));
        // Los tamaños de otros días, para enseñar algo mientras se miden.
        thread::spawn(|| measure::memory().map(|file| measure::remember(&app.known, &file)));
        app
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    pub fn known(&self) -> &measure::Known {
        &self.known
    }

    pub fn send(&self, event: Event) {
        (self.notify)(event);
    }

    fn update(&self, change: impl FnOnce(&mut Status)) {
        change(&mut self.status.lock().unwrap());
        self.send(Event::Status);
    }

    /// Un hilo por lectura: una red caída no bloquea la siguiente carpeta.
    /// Llega ya en orden: con muchísimos archivos, ordenarlos en la ventana se notaría.
    pub fn list(&'static self, turn: u64, (key, down): (folder::Key, bool), place: Place, step: Move, choose: Option<String>) {
        thread::spawn(move || {
            if place == Place::Bin {
                let mut rows = trash::list();
                folder::sort(&mut rows, key, down);
                let total = rows.len();
                return self.send(Event::Listed { turn, listing: Listing { place, step, choose, rows: Ok(rows), total, sorted: Some((key, down)) } });
            }
            let Place::Folder(path) = &place else {
                let mut step = step;
                return folder::drives(|rows| {
                    let (total, choose) = (rows.len(), if step == Move::Stay { None } else { choose.clone() });
                    self.send(Event::Listed { turn, listing: Listing { place: Place::Computer, step, choose, rows: Ok(rows), total, sorted: None } });
                    // Las siguientes entregas solo completan los datos.
                    step = Move::Stay;
                });
            };
            let mut presorted = false;
            let mut rows = match folder::take_ahead(path) {
                Some(rows) => {
                    presorted = (key, down) == (folder::Key::Name, false);
                    rows
                }
                None => folder::read(path, folder::shows_hidden()),
            };
            if rows.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied)
                && let Some(to) = guard::leads_to(path)
            {
                return self.send(Event::Elsewhere { turn, step, to });
            }
            if let Ok(list) = &mut rows {
                let known = self.known.lock().unwrap();
                for row in list.iter_mut().filter(|r| r.dir && r.size.is_none()) {
                    if let Some(had) = known.get(&row.path().to_lowercase()) {
                        row.size = Some(had.size);
                    }
                }
                drop(known);
                if !presorted {
                    folder::sort(list, key, down);
                }
            }
            let total = rows.as_ref().map_or(0, Vec::len);
            self.send(Event::Listed { turn, listing: Listing { place, step, choose, rows, total, sorted: Some((key, down)) } });
        });
    }

    /// Busca entre lo borrado, por el nombre que tenía. El índice no lo conoce.
    pub fn search_bin(&'static self, turn: u64, step: Move, query: String) {
        thread::spawn(move || {
            let filter = Filter::parse(&query);
            let fold = |text: &str| { let mut out = Vec::new(); crate::index::fold(text, &mut out); out };
            let words: Vec<Vec<u8>> = filter.words.split_whitespace().map(fold).collect();
            let mut rows = trash::list();
            rows.retain(|row| {
                let name = fold(&row.label);
                words.iter().all(|w| memchr::memmem::find(&name, w).is_some()) && filter.accepts(&name, row.dir) && filter.fits(row.size, row.modified)
            });
            let total = rows.len();
            self.send(Event::Listed { turn, listing: Listing { place: Place::Search { folder: folder::BIN.into(), query }, step, choose: None, rows: Ok(rows), total, sorted: None } });
        });
    }

    /// Pide entrar en una carpeta como administrador.
    pub fn unlock(&'static self, pane: usize, path: String) {
        thread::spawn(move || {
            let opened = guard::unlock(&path);
            self.send(Event::Unlocked { pane, path, opened });
        });
    }

    /// Calcula el tamaño de las subcarpetas en segundo plano. Al soltar lo que devuelve, se cancela.
    pub fn folder_sizes(&'static self, turn: u64, mut dirs: Vec<Row>) -> Watch {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        thread::spawn(move || {
            measure::folder_sizes(&mut dirs, &self.known, measure::memory().as_deref(), &stopped, |changed| {
                self.send(Event::Details { turn, rows: changed.to_vec(), gone: vec![] });
            });
        });
        Watch(stop)
    }

    /// Mide o compara sin parar la ventana. Al soltar lo que devuelve, lo deja.
    pub fn report(&'static self, turn: u64, place: Place, step: Move, choose: Option<String>) -> Watch {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        thread::spawn(move || {
            let send = |step, choose, rows: io::Result<Vec<Row>>| {
                let total = rows.as_ref().map_or(0, Vec::len);
                self.send(Event::Listed { turn, listing: Listing { place: place.clone(), step, choose, rows, total, sorted: None } });
            };
            let folder = place.folder().to_owned();
            let rows = match folder::read(&folder, true) {
                Ok(rows) => rows,
                Err(error) => return send(step, None, Err(error)),
            };
            if matches!(place, Place::Twins(_)) {
                send(step, None, Ok(vec![]));
                self.send(Event::Note { turn, text: t!("Buscando duplicados…", "Looking for duplicates…").into() });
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

    /// Las papeleras de todos los discos.
    pub fn watch_bin(&'static self, turn: u64) -> Watch {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        thread::spawn(move || trash::folders().iter().for_each(|bin| self.watch_with(turn, &copy::plain(bin), stopped.clone())));
        Watch(stop)
    }

    pub fn watch(&'static self, turn: u64, path: &str) -> Watch {
        let stop = Arc::new(AtomicBool::new(false));
        self.watch_with(turn, path, stop.clone());
        Watch(stop)
    }

    fn watch_with(&'static self, turn: u64, path: &str, stopped: Arc<AtomicBool>) {
        let path = wide(path);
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
                if let Some(icon) = own_icon(&path) {
                    self.send(Event::Icon { path, icon });
                }
            }
        });
        send
    }

    /// Miniaturas: primero las últimas pedidas, que son las que están a la vista. Una sin ruta olvida las que esperan.
    /// Los hilos trabajadores arrancan solo cuando se pide la primera miniatura, para no cargar el inicio.
    pub fn thumbs(&'static self) -> mpsc::Sender<(ThumbKey, i32)> {
        let (send, jobs) = mpsc::channel::<(ThumbKey, i32)>();
        thread::spawn(move || {
            let line = Arc::new((Mutex::new(Thumbs::default()), Condvar::new()));
            let mut started = false;
            let mut disks: HashMap<String, bool> = HashMap::new();
            for job in jobs {
                if job.0.0.is_empty() {
                    let forgotten = std::mem::take(&mut line.0.lock().unwrap().waiting);
                    forgotten.into_iter().for_each(|(key, _)| self.send(Event::Thumb { key, picture: None }));
                    continue;
                }
                if !started {
                    started = true;
                    let (keep, kept) = mpsc::channel::<(String, i32)>();
                    let cores = thread::available_parallelism().map_or(4, |n| n.get());
                    for hand in 0..(cores / 2).clamp(3, 6) {
                        let (line, keep) = (line.clone(), keep.clone());
                        thread::spawn(move || {
                            crate::shell::start();
                            loop {
                                let ((key, side), film) = {
                                    let mut waiting = line.0.lock().unwrap();
                                    loop {
                                        if let Some(job) = waiting.next(hand) {
                                            break job;
                                        }
                                        waiting = line.1.wait(waiting).unwrap();
                                    }
                                };
                                let (picture, missing) = picture::small(&key.0, side);
                                if film {
                                    line.0.lock().unwrap().films -= 1;
                                    line.1.notify_all();
                                }
                                if missing {
                                    let _ = keep.send((key.0.clone(), side));
                                }
                                self.send(Event::Thumb { key, picture: Some(picture) });
                            }
                        });
                    }
                    // Las hechas aquí se guardan después, sin prisa, donde las guarda Windows: la próxima vez salen al momento.
                    thread::spawn(move || {
                        crate::shell::start();
                        unsafe { Threading::SetThreadPriority(Threading::GetCurrentThread(), Threading::THREAD_MODE_BACKGROUND_BEGIN) };
                        for (path, side) in kept {
                            thread::sleep(Duration::from_millis(20));
                            let _ = picture::thumbnail(&path, side, false);
                        }
                    });
                }
                let root: String = job.0.0.chars().take(3).collect();
                let solid = root.ends_with(":\\") && *disks.entry(root.clone()).or_insert_with(|| crate::copy::disk_of(std::path::Path::new(&root)).solid);
                let mut waiting = line.0.lock().unwrap();
                waiting.waiting.push(job);
                waiting.solid = solid;
                let dropped = if waiting.waiting.len() > 300 { Some(waiting.waiting.remove(0)) } else { None };
                drop(waiting);
                line.1.notify_all();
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
                let Query { turn, step, folder, text, stop } = jobs.try_iter().last().unwrap_or(job);
                let filter = Filter::parse(&text);
                if let Some(needle) = &filter.content {
                    waiting = self.by_content(turn, step, folder, text, needle, &filter, &stop, &jobs);
                    continue;
                }
                if !filter.is_plain() {
                    waiting = self.filtered(turn, step, folder, text, &filter, &stop, &jobs);
                    continue;
                }
                let found = self.index.read().unwrap().search_in(&folder, &filter.words, MAX_RESULTS);
                let Some(found) = found else {
                    if !folder.is_empty() {
                        waiting = self.by_walk(turn, step, folder, text, &filter, &stop, &jobs);
                        continue;
                    }
                    let place = Place::Search { folder, query: text };
                    self.send(Event::Listed { turn, listing: Listing { place, step, choose: None, rows: Err(io::ErrorKind::Unsupported.into()), total: 0, sorted: None } });
                    continue;
                };
                let (rows, total) = {
                    let row = |(i, h): (usize, crate::index::Hit)| Row { name: h.name, folder: h.folder, dir: h.dir, seq: i as u32, ..Default::default() };
                    (Ok(found.hits.into_iter().enumerate().map(row).collect::<Vec<_>>()), found.total)
                };
                let mut pending = rows.as_ref().cloned().unwrap_or_default();
                let place = Place::Search { folder, query: text };
                self.send(Event::Listed { turn, listing: Listing { place, step, choose: None, rows, total, sorted: None } });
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

    /// Busca por nombre recorriendo `folder` directamente en paralelo cuando el índice no cubre esa unidad/carpeta.
    #[allow(clippy::too_many_arguments)]
    fn by_walk(
        &self,
        turn: u64,
        mut step: Move,
        folder: String,
        text: String,
        filter: &Filter,
        stop: &AtomicBool,
        jobs: &mpsc::Receiver<Query>,
    ) -> Option<Query> {
        let place = Place::Search { folder: folder.clone(), query: text };
        let send = |step, rows: io::Result<Vec<Row>>, total| {
            self.send(Event::Listed { turn, listing: Listing { place: place.clone(), step, choose: None, rows, total, sorted: None } });
        };
        self.send(Event::Note { turn, text: t!("Buscando…", "Searching…").into() });
        let cancel = Arc::new(AtomicBool::new(false));
        let mut newer: Option<Query> = None;
        let max = if filter.is_plain() { MAX_RESULTS } else { MAX_FILTERED };
        crate::grep::search_names(&folder, filter, max, &cancel, |progress| {
            if stop.load(Ordering::Relaxed) {
                cancel.store(true, Ordering::Relaxed);
                return;
            }
            if let Ok(next) = jobs.try_recv() {
                newer = Some(next);
                cancel.store(true, Ordering::Relaxed);
                return;
            }
            let total = progress.rows.len();
            send(std::mem::replace(&mut step, Move::Stay), Ok(progress.rows), total);
            let note = if progress.done {
                filter
                    .odd
                    .as_ref()
                    .map(|w| tf!("No entiendo «{w}»: no se ha tenido en cuenta", "Didn't understand “{w}”, so it was ignored", w = w))
                    .unwrap_or_default()
            } else {
                tf!("Buscando… ({n} revisados)", "Searching… ({n} scanned)", n = progress.scanned)
            };
            self.send(Event::Note { turn, text: note });
        });
        newer
    }

    /// Busca dentro del contenido de los archivos desde cero, sin depender del índice de nombres.
    #[allow(clippy::too_many_arguments)]
    fn by_content(
        &self,
        turn: u64,
        mut step: Move,
        folder: String,
        text: String,
        needle: &str,
        filter: &Filter,
        stop: &AtomicBool,
        jobs: &mpsc::Receiver<Query>,
    ) -> Option<Query> {
        let place = Place::Search { folder: folder.clone(), query: text };
        let send = |step, rows: io::Result<Vec<Row>>, total| {
            self.send(Event::Listed { turn, listing: Listing { place: place.clone(), step, choose: None, rows, total, sorted: None } });
        };
        if folder.is_empty() {
            send(step, Ok(Vec::new()), 0);
            self.send(Event::Note { turn, text: t!("Entra en una carpeta o disco para buscar dentro de archivos", "Open a folder or drive to search inside files").into() });
            return None;
        }
        self.send(Event::Note { turn, text: t!("Buscando dentro de archivos…", "Searching inside files…").into() });
        let cancel = Arc::new(AtomicBool::new(false));
        let mut newer: Option<Query> = None;
        crate::grep::search(&folder, needle, filter, MAX_RESULTS, &cancel, |progress| {
            if stop.load(Ordering::Relaxed) {
                cancel.store(true, Ordering::Relaxed);
                return;
            }
            if let Ok(next) = jobs.try_recv() {
                newer = Some(next);
                cancel.store(true, Ordering::Relaxed);
                return;
            }
            let total = progress.rows.len();
            send(std::mem::replace(&mut step, Move::Stay), Ok(progress.rows), total);
            let note = if progress.done {
                filter
                    .odd
                    .as_ref()
                    .map(|w| tf!("No entiendo «{w}»: no se ha tenido en cuenta", "Didn't understand “{w}”, so it was ignored", w = w))
                    .unwrap_or_default()
            } else {
                tf!("Buscando dentro de archivos… ({n} revisados)", "Searching inside files… ({n} scanned)", n = progress.scanned)
            };
            self.send(Event::Note { turn, text: note });
        });
        newer
    }

    /// Busca con filtros. El índice solo sabe nombres: tamaño y fecha se preguntan al disco, carpeta por carpeta.
    /// Si mientras tanto llega otra búsqueda, la devuelve.
    #[allow(clippy::too_many_arguments)]
    fn filtered(&self, turn: u64, step: Move, folder: String, text: String, filter: &Filter, stop: &AtomicBool, jobs: &mpsc::Receiver<Query>) -> Option<Query> {
        let groups = self.index.read().unwrap().gather(&folder, &filter.words, &|name, dir| filter.accepts(name, dir));
        let Some(mut groups) = groups else {
            if !folder.is_empty() {
                return self.by_walk(turn, step, folder, text, filter, stop, jobs);
            }
            let place = Place::Search { folder, query: text };
            self.send(Event::Listed { turn, listing: Listing { place, step, choose: None, rows: Err(io::ErrorKind::Unsupported.into()), total: 0, sorted: None } });
            return None;
        };
        let place = Place::Search { folder, query: text };
        if filter.needs_disk() {
            self.send(Event::Note { turn, text: t!("Buscando…", "Searching…").into() });
        }
        let send = |step, rows: io::Result<Vec<Row>>, total| self.send(Event::Listed { turn, listing: Listing { place: place.clone(), step, choose: None, rows, total, sorted: None } });
        let mut total = 0;
        if !filter.needs_disk() {
            total = groups.iter().map(|g| g.names.len()).sum();
            let mut left = MAX_FILTERED;
            for group in &mut groups {
                group.names.truncate(left);
                left -= group.names.len();
            }
            groups.retain(|g| !g.names.is_empty());
        }
        // Menor es mejor: lo más grande, lo más nuevo o lo que más se parece.
        let rank = |row: &Row, score: u64| match filter {
            Filter { size: Some(_), .. } => u64::MAX - row.size.unwrap_or(0),
            Filter { date: Some(_), .. } => u64::MAX - row.modified.unwrap_or(0),
            _ => score,
        };
        let mut best: Vec<(u64, Row)> = Vec::new();
        let (mut step, mut shown, mut counted) = (step, Instant::now(), 0);
        let tidy = |best: &mut Vec<(u64, Row)>| {
            best.sort_by_key(|b| b.0);
            best.truncate(MAX_FILTERED);
        };
        let rows = |best: &[(u64, Row)]| best.iter().enumerate().map(|(i, b)| Row { seq: i as u32, ..b.1.clone() }).collect::<Vec<_>>();
        let first = step != Move::Stay;
        for (done, some) in groups.chunks(128).enumerate() {
            if let Ok(newer) = jobs.try_recv() {
                return Some(newer);
            }
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            let found: Vec<(u64, Row)> = some.par_iter().flat_map_iter(|g| look_at(g, filter).into_iter().map(|(row, score)| (rank(&row, score), row))).collect();
            counted += found.len();
            best.extend(found);
            // La primera vez se va viendo; al repetirla, la lista no se vacía para volver a llenarse.
            if first && shown.elapsed() > Duration::from_millis(400) {
                tidy(&mut best);
                send(std::mem::replace(&mut step, Move::Stay), Ok(rows(&best)), total.max(counted));
                self.send(Event::Note { turn, text: tf!("Buscando… {percent} %", "Searching… {percent}%", percent = (done + 1) * 128 * 100 / groups.len().max(1).next_multiple_of(128)) });
                shown = Instant::now();
            }
            if best.len() > MAX_FILTERED * 4 {
                tidy(&mut best);
            }
        }
        tidy(&mut best);
        send(step, Ok(rows(&best)), if filter.needs_disk() { counted } else { total });
        self.send(Event::Note { turn, text: filter.odd.as_ref().map(|w| tf!("No entiendo «{w}»: no se ha tenido en cuenta", "Didn't understand “{w}”, so it was ignored", w = w)).unwrap_or_default() });
        None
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn films_never_hold_up_the_photos() {
        let job = |name: &str| ((format!(r"E:\{name}"), 0), 96);
        let mut line = Thumbs { waiting: ["1.jpg", "2.mp4", "3.jpg", "4.MKV", "5.mp4"].map(job).into(), ..Default::default() };
        let mut take = |hand| line.next(hand).map(|j| j.0.0.0);
        // En un disco mecánico, un solo vídeo a la vez y tres manos.
        assert_eq!([take(3), take(0), take(1), take(2), take(0)], [None, Some(r"E:\5.mp4".into()), Some(r"E:\3.jpg".into()), Some(r"E:\1.jpg".into()), None]);
        line.solid = true;
        assert_eq!(line.next(5).map(|j| (j.0.0.0, j.1)), Some((r"E:\4.MKV".into(), true)));
        assert!(line.next(0).is_none());
        line.films -= 1;
        assert!(line.next(0).is_some());
    }
}
