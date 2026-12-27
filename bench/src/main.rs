//! Mide Rastro con el PC quieto: sin teclado ni ratón, sobre un fondo liso y esperando a que el procesador descanse.
//! Mide otro proceso de este mismo programa (`--parte`): así cancelar lo corta todo y atender el bloqueo no estorba a los tiempos.
//!
//!     rastro-bench                        las dos últimas versiones publicadas
//!     rastro-bench nueva.exe vieja.exe    solo abrir ventanas, con esos programas
//!     rastro-bench --bot [...]            sin ventana ni bloquear nada
//!     rastro-bench --solo ventanas|tareas una de las dos partes
//!     rastro-bench --grande rastro.exe    carpetas de hasta 100.000 archivos: solo lo enseña, en la consola
//!
//! La franja de arriba dice cuánto falta, y al acabar enseña los tiempos. Se desbloquea solo al terminar, con Esc
//! durante dos segundos, con Ctrl+Alt+Supr y, pase lo que pase, a los 20 minutos.

#![windows_subsystem = "windows"]

mod guard;
mod tasks;
mod ui;
mod web;
mod windows;

use std::{
    cell::Cell,
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    sync::mpsc::{Receiver, channel},
    thread,
    time::Instant,
};

use guard::{Guard, Job};
use windows_sys::Win32::{
    Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation},
    System::{
        Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE},
        SystemInformation::GetLocalTime,
    },
};
use ui::{Action, Row, View, Window};

type Res<T> = Result<T, String>;

pub fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
}

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Lanza algo sin consola, espera y devuelve lo que dijo. Si falla, el final de sus quejas.
pub fn call(command: &mut Command) -> Res<String> {
    let name = Path::new(command.get_program()).file_stem().unwrap_or_default().to_string_lossy().into_owned();
    guard::without_console(command);
    let done = command.stdin(Stdio::null()).output().map_err(|e| format!("No se pudo abrir {name}: {e}"))?;
    if done.status.success() {
        return Ok(String::from_utf8_lossy(&done.stdout).into_owned());
    }
    let said = String::from_utf8_lossy(&done.stderr);
    let mut last: Vec<&str> = said.lines().filter(|l| !l.trim().is_empty()).rev().take(6).collect();
    last.reverse();
    Err(format!("{name}: {}", if last.is_empty() { "falló sin decir por qué".into() } else { last.join("\n") }))
}

/// Abre algo y sigue, sin esperar a que se cierre.
pub fn open(command: &mut Command) -> std::io::Result<u32> {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map(|child| child.id())
}

/// Lo que se abre no hereda por dónde habla este programa: mientras siguiera abierto, quien escucha esperaría más.
fn keep_voice() {
    for which in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        unsafe { SetHandleInformation(GetStdHandle(which), HANDLE_FLAG_INHERIT, 0) };
    }
}

pub fn median(times: &[f64]) -> f64 {
    let mut sorted = times.to_vec();
    sorted.sort_by(f64::total_cmp);
    let middle = sorted.len() / 2;
    if sorted.len() % 2 == 1 { sorted[middle] } else { (sorted[middle - 1] + sorted[middle]) / 2.0 }
}

/// La mediana y cuánto se aparta de ella una vuelta típica, en porcentaje.
pub fn summary(times: &[f64]) -> String {
    let middle = median(times);
    let away: Vec<f64> = times.iter().map(|t| (t - middle).abs()).collect();
    format!("{middle:.0}|{:.0}", if middle > 0.0 { median(&away) / middle * 100.0 } else { 0.0 })
}

pub fn today() -> String {
    let mut now = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut now) };
    format!("{}-{:02}-{:02}", now.wYear, now.wMonth, now.wDay)
}

/// Por dónde va la barra.
#[derive(Clone, Copy)]
enum Phase {
    /// Nadie dice cuánto falta: avanza cada vez más despacio hacia `to`. `pace` son los segundos que suele tardar.
    Prepare { since: Instant, from: f32, to: f32, pace: f32 },
    /// Las medidas dicen por dónde van, y ocupan este trozo.
    Measure { from: f32, size: f32 },
}

struct Bench {
    /// Con `--bot` no la hay.
    window: Option<Window>,
    guard: Guard,
    phase: Cell<Phase>,
    drawn: Cell<f32>,
}

impl Bench {
    fn new(window: Option<Window>) -> Bench {
        Bench { window, guard: Guard::new(), phase: Cell::new(Phase::Measure { from: 0.0, size: 1.0 }), drawn: Cell::new(0.0) }
    }

    fn prepare(&self, step: &str, from: f32, to: f32, pace: f32) {
        self.phase.set(Phase::Prepare { since: Instant::now(), from, to, pace });
        self.drawn.set(from);
        if let Some(window) = &self.window {
            window.prepare(Some(step), from);
        }
    }

    fn tick(&self) {
        let (Some(window), Phase::Prepare { since, from, to, pace }) = (&self.window, self.phase.get()) else { return };
        let done = from + (to - from) * 0.97 * (1.0 - (-1.6 * since.elapsed().as_secs_f32() / pace).exp());
        if done - self.drawn.get() > 0.002 {
            self.drawn.set(done);
            window.prepare(None, done);
        }
    }

    /// Lo que dicen los medidores: `% 0.25` y `@ qué viene ahora`.
    fn heard(&self, line: &str) {
        let (step, share) = (line.strip_prefix("@ "), line.strip_prefix("% ").and_then(|n| n.parse::<f32>().ok()));
        match (self.phase.get(), &self.window) {
            (Phase::Measure { from, size }, _) if step.is_some() || share.is_some() => {
                if let Some(share) = share {
                    self.drawn.set(from + size * share);
                }
                self.guard.progress(step, self.drawn.get());
            }
            (Phase::Prepare { .. }, Some(window)) if step.is_some() => window.prepare(step, self.drawn.get()),
            _ => {}
        }
    }

    fn stopped(&self) -> Option<&'static str> {
        let cancel = self.window.as_ref().and_then(Window::clicked).is_some_and(|a| matches!(a, Action::Cancel | Action::Close));
        if cancel { Some("Cancelado.") } else { self.guard.stopped() }
    }

    /// Lanza algo y atiende lo que dice. Si se cancela, cae con todo lo que haya abierto.
    fn run(&self, job: &Job, command: &mut Command) -> Res<Vec<String>> {
        let name = Path::new(command.get_program()).file_stem().unwrap_or_default().to_string_lossy().into_owned();
        command.current_dir(root()).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        guard::without_console(command);
        let mut child = command.spawn().map_err(|e| format!("No se pudo abrir {name}: {e}"))?;
        job.add(&child);
        let (send, lines): (_, Receiver<String>) = channel();
        let pipes: [Box<dyn std::io::Read + Send>; 2] = [Box::new(child.stdout.take().unwrap()), Box::new(child.stderr.take().unwrap())];
        for pipe in pipes {
            let send = send.clone();
            thread::spawn(move || BufReader::new(pipe).lines().map_while(Result::ok).for_each(|line| _ = send.send(line)));
        }
        drop(send);
        let mut said = Vec::new();
        let status = loop {
            for line in lines.try_iter() {
                println!("{line}");
                self.heard(&line);
                said.push(line);
            }
            self.guard.breathe();
            self.tick();
            if let Some(why) = self.stopped() {
                job.end();
                let _ = child.wait();
                return Err(why.into());
            }
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                break status;
            }
        };
        said.extend(lines.iter().inspect(|line| println!("{line}")));
        if status.success() {
            return Ok(said);
        }
        // Sin las líneas de la barra: solo estorbarían para entender el fallo.
        let last: Vec<&str> = said.iter().rev().filter(|l| !l.starts_with("% ") && !l.starts_with("@ ")).take(8).map(String::as_str).collect();
        Err(format!("{name} no terminó bien:\n\n{}", last.into_iter().rev().collect::<Vec<_>>().join("\n")))
    }

    /// Las dos últimas versiones publicadas, la nueva primero.
    fn published(&self, job: &Job, work: &Path) -> Res<[(String, PathBuf); 2]> {
        let list = ["release", "list", "--exclude-drafts", "--exclude-pre-releases", "--limit", "2", "--json", "tagName", "--jq", ".[].tagName"];
        let tags = self.run(job, Command::new("gh").args(list))?;
        let [new, old] = tags.as_slice() else { return Err("Hacen falta dos versiones publicadas".into()) };
        let get = |tag: &String| -> Res<(String, PathBuf)> {
            let exe = work.join(format!("publicada-{tag}")).join("rastro.exe");
            if !exe.exists() {
                fs::create_dir_all(exe.parent().unwrap()).map_err(|e| e.to_string())?;
                // Con otro nombre hasta que esté entera: cancelar no deja media descarga que parezca buena.
                let part = exe.with_extension("parte");
                self.run(job, Command::new("gh").args(["release", "download", tag, "--clobber", "-p", "Rastro-Instalador.exe", "-O"]).arg(&part))?;
                fs::rename(&part, &exe).map_err(|e| e.to_string())?;
            }
            Ok((tag.clone(), exe))
        };
        Ok([get(new)?, get(old)?])
    }

    fn measure(&mut self, [windows, chores]: [bool; 2], exes: &[String]) -> Res<Vec<Row>> {
        let job = Job::new();
        let bot = self.window.is_none();
        let work = work()?;
        let out = results(exes)?;
        fs::create_dir_all(&out).map_err(|e| e.to_string())?;
        let out = out.as_path();

        // Lo que tarda y no se mide va antes de bloquear nada.
        let mut tasks = None;
        let apps = match exes {
            [] => {
                self.prepare("Descargando las dos últimas versiones", 0.0, if chores { 0.1 } else { 1.0 }, 8.0);
                let [(new, exe), (old, previous)] = self.published(&job, &work)?;
                if chores {
                    self.prepare("Preparando la prueba de copiar y extraer", 0.1, 1.0, 420.0);
                    self.run(&job, part("preparar").arg(&work).args([&old, &new]))?;
                    tasks = Some([old, new]);
                }
                vec![exe, previous]
            }
            [_] | [_, _] => exes.iter().map(|e| std::path::absolute(e).map_err(|e| e.to_string())).collect::<Res<Vec<_>>>()?,
            _ => return Err("Como mucho, dos programas: el nuevo y el anterior".into()),
        };

        let waiting = guard::set_aside();
        if let Some(window) = &self.window {
            window.hide();
        }
        self.drawn.set(0.0);
        self.guard.lock(!bot);
        let said = self.take(&job, windows.then_some(&apps), tasks, &work, out);
        self.guard.unlock();
        if let Some(exe) = waiting {
            guard::put_back(&exe);
        }
        let rows: Vec<Row> = said?.iter().filter_map(|line| Row::read(line)).collect();
        if rows.is_empty() { Err("No salió ninguna medida.".into()) } else { Ok(rows) }
    }

    fn take(&self, job: &Job, apps: Option<&Vec<PathBuf>>, tasks: Option<[String; 2]>, work: &Path, out: &Path) -> Res<Vec<String>> {
        let mut said = Vec::new();
        // Las ventanas tardan algo más que copiar y extraer.
        let share = match (apps, &tasks) {
            (None, _) => 0.0,
            (_, None) => 1.0,
            _ => 0.6,
        };
        if let Some(apps) = apps {
            self.phase.set(Phase::Measure { from: 0.0, size: share });
            said.extend(self.run(job, part("ventanas").arg(out).args(apps))?);
        }
        if let Some(tags) = tasks {
            self.phase.set(Phase::Measure { from: share, size: 1.0 - share });
            said.extend(self.run(job, part("tareas").arg(out).arg(work).args(tags))?);
        }
        Ok(said)
    }

    /// Pone en la web lo medido y dice cómo fue, en una línea. Si no salió, el botón sigue ahí.
    fn publish(&self) -> (String, bool) {
        self.prepare("Empezando", 0.0, 1.0, 8.0);
        // Solo lo que se está viendo: en la carpeta puede quedar la otra parte, de otro día.
        let rows = remembered(&[]);
        let windows = |row: &Row| row.group.starts_with("Abrir ");
        let files = [rows.iter().any(windows).then_some("benchmark.js"), rows.iter().any(|r| !windows(r)).then_some("tasks.js")];
        let said = results(&[]).and_then(|folder| self.run(&Job::new(), part("subir").arg(&folder).args(files.into_iter().flatten())));
        let line = |text: &str| text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or_default().to_owned();
        match said {
            Ok(said) => (line(&said.join("\n")), false),
            Err(why) => (format!("No se subió. {}", line(&why)), true),
        }
    }
}

fn work() -> Res<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").ok_or("Falta la carpeta de trabajo")?;
    Ok(PathBuf::from(base).join("RastroPruebas").join("bench"))
}

/// Lo medido con programas elegidos a mano va aparte: a la web solo sube lo publicado.
fn results(exes: &[String]) -> Res<PathBuf> {
    let folder = work()?.join("resultados");
    Ok(if exes.is_empty() { folder } else { folder.join("a-mano") })
}

/// Este mismo programa, haciendo solo una parte y contando por dónde va.
fn part(name: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap_or_default());
    command.args(["--parte", name]);
    command
}

fn do_part(words: &[String]) -> Res<()> {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let owned = |some: &[&str]| -> Vec<String> { some.iter().map(|s| (*s).to_owned()).collect() };
    match words.as_slice() {
        ["preparar", work, tags @ ..] => tags.iter().try_for_each(|tag| tasks::build(Path::new(work), tag)),
        ["ventanas", out, exes @ ..] => windows::run(Path::new(out), &owned(exes)),
        ["tareas", out, work, old, new] => tasks::run(Path::new(out), Path::new(work), [old, new]),
        ["subir", folder, names @ ..] => web::publish(Path::new(folder), &owned(names), names.contains(&"--probar")),
        _ => Err("No existe esa parte".into()),
    }
}

/// Sin ventana: lo que dice va a la consola desde la que se abrió, si la hay.
fn alone(done: Res<()>) -> ExitCode {
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            println!("{why}");
            ExitCode::FAILURE
        }
    }
}

/// Las medidas de la última vez, tal como las dijeron los medidores.
fn last(exes: &[String]) -> Option<PathBuf> {
    Some(results(exes).ok()?.join("ultima.txt"))
}

fn remembered(exes: &[String]) -> Vec<Row> {
    last(exes).and_then(|file| fs::read_to_string(file).ok()).map_or(Vec::new(), |text| text.lines().filter_map(Row::read).collect())
}

fn remember(exes: &[String], rows: &[Row]) {
    let text: String = rows.iter().map(|r| format!("= {}|{}|{}|{}\n", r.group, r.name, r.ms, r.spread)).collect();
    if let Some(file) = last(exes) {
        let _ = fs::write(file, text);
    }
}

/// La app en un PC: elegir, medir y ver los tiempos, las veces que haga falta.
fn desk(exes: &[String], mut parts: [bool; 2]) -> ExitCode {
    let mut bench = Bench::new(Some(Window::new()));
    let apps = (!exes.is_empty()).then(|| format!("Con {}", exes.join("  y  ")));
    if apps.is_some() {
        parts = [true, false];
    }
    let show = |bench: &Bench, view: View| bench.window.as_ref().unwrap().show(view);
    let home = |parts: [bool; 2]| View::Home { parts, last: !remembered(exes).is_empty(), apps: apps.clone() };
    let seen = |rows: Vec<Row>| View::Results { rows, note: None, upload: exes.is_empty() };
    show(&bench, home(parts));
    loop {
        match bench.window.as_ref().unwrap().next() {
            Action::Toggle(i) => {
                parts[i] = !parts[i];
                show(&bench, home(parts));
            }
            Action::Start => {
                show(&bench, View::Prepare { title: "Preparando", under: "Puedes seguir usando el PC: todavía no se mide nada", step: "Empezando".into(), done: 0.0 });
                let view = match bench.measure(parts, exes) {
                    Ok(rows) => {
                        remember(exes, &rows);
                        seen(rows)
                    }
                    Err(why) => View::Problem(why),
                };
                show(&bench, view);
            }
            Action::Last => show(&bench, seen(remembered(exes))),
            Action::Upload => {
                show(&bench, View::Prepare { title: "Subiendo a la web", under: "Los tiempos que acabas de ver", step: String::new(), done: 0.0 });
                let (note, upload) = bench.publish();
                show(&bench, View::Results { rows: remembered(exes), note: Some(note), upload });
            }
            Action::Back | Action::Cancel => show(&bench, home(parts)),
            Action::Folder => _ = results(exes).map(|folder| {
                let _ = fs::create_dir_all(&folder);
                open(Command::new("explorer.exe").arg(folder))
            }),
            Action::Close => return ExitCode::SUCCESS,
        }
    }
}

fn main() -> ExitCode {
    let mut words: Vec<String> = std::env::args().skip(1).collect();
    // Si ya le dieron por dónde hablar, como hace esta app con sus partes, la consola no se lo quita.
    if words.first().is_some_and(|w| w.starts_with("--")) && unsafe { GetStdHandle(STD_OUTPUT_HANDLE) }.is_null() {
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
    keep_voice();
    match words.as_slice() {
        [flag, rest @ ..] if flag == "--parte" => {
            ui::aware();
            return alone(do_part(rest));
        }
        [flag, exe] if flag == "--grande" => {
            ui::aware();
            return alone(work().and_then(|work| windows::big(&work, exe)));
        }
        _ => {}
    }
    let bot = words.iter().position(|w| w == "--bot").map(|at| words.remove(at)).is_some();
    let only = words.iter().position(|w| w == "--solo").and_then(|at| words.drain(at..(at + 2).min(words.len())).nth(1));
    let parts = [only.as_deref() != Some("tareas"), only.as_deref() != Some("ventanas")];
    ui::start();
    if !bot {
        return desk(&words, parts);
    }
    alone(Bench::new(None).measure(parts, &words).map(|rows| rows.iter().for_each(|row| println!("{}", row.told()))))
}
