//! Mide Rastro con el PC quieto: sin teclado ni ratón, sobre un fondo liso y esperando a que el procesador descanse.
//! Las medidas las hacen `scripts/measure-windows.py` y `scripts/measure-tasks.py`, las mismas aquí y en GitHub.
//!
//!     rastro-bench                        las dos últimas versiones publicadas
//!     rastro-bench nueva.exe vieja.exe    solo abrir ventanas, con esos programas
//!     rastro-bench --bot [...]            sin preguntar ni bloquear nada, y escribe en la web: para GitHub
//!     rastro-bench --solo ventanas|tareas una de las dos partes
//!
//! Se desbloquea solo al acabar, con Esc durante dos segundos, con Ctrl+Alt+Supr y, pase lo que pase, a los 20 minutos.

#![windows_subsystem = "windows"]

mod guard;

use std::{
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    sync::mpsc::{Receiver, channel},
    thread,
};

use guard::{Guard, Job, ask, tell};

type Res<T> = Result<T, String>;

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
}

/// Lanza algo y va enseñando lo que dice. Si se cancela, cae con todo lo que haya abierto.
fn run(guard: &Guard, job: &Job, command: &mut Command) -> Res<Vec<String>> {
    let name = command.get_program().to_string_lossy().into_owned();
    command.current_dir(root()).env("PYTHONUTF8", "1").env("PYTHONUNBUFFERED", "1").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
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
            if let Some(step) = line.strip_prefix("@ ") {
                guard.say(step);
            }
            said.push(line);
        }
        guard.breathe();
        if let Some(why) = guard.stopped() {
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
    let last: Vec<&str> = said.iter().rev().take(4).map(String::as_str).collect();
    Err(format!("{name} no terminó bien:\n{}", last.into_iter().rev().collect::<Vec<_>>().join("\n")))
}

/// Las dos últimas versiones publicadas, la nueva primero.
fn published(guard: &Guard, job: &Job, work: &Path) -> Res<[(String, PathBuf); 2]> {
    let list = ["release", "list", "--exclude-drafts", "--exclude-pre-releases", "--limit", "2", "--json", "tagName", "--jq", ".[].tagName"];
    let tags = run(guard, job, Command::new("gh").args(list))?;
    let [new, old] = tags.as_slice() else { return Err("Hacen falta dos versiones publicadas".into()) };
    let get = |tag: &String| -> Res<(String, PathBuf)> {
        let exe = work.join(format!("publicada-{tag}")).join("rastro.exe");
        if !exe.exists() {
            fs::create_dir_all(exe.parent().unwrap()).map_err(|e| e.to_string())?;
            run(guard, job, Command::new("gh").args(["release", "download", tag, "-p", "Rastro-Instalador.exe", "-O"]).arg(&exe))?;
        }
        Ok((tag.clone(), exe))
    };
    Ok([get(new)?, get(old)?])
}

fn python(script: &str, out: Option<&Path>) -> Command {
    let mut command = Command::new("python");
    command.arg(root().join("scripts").join(script));
    if let Some(out) = out {
        command.env("RASTRO_BENCH_OUT", out);
    }
    command
}

fn bench(guard: &mut Guard, bot: bool, only: Option<&str>, exes: &[String]) -> Res<String> {
    let job = Job::new();
    let work = std::env::var_os(if bot { "RUNNER_TEMP" } else { "LOCALAPPDATA" }).map(PathBuf::from).ok_or("Falta la carpeta de trabajo")?;
    let work = work.join("RastroPruebas").join("bench");
    let results = work.join("resultados");
    fs::create_dir_all(&results).map_err(|e| e.to_string())?;
    let out = (!bot).then_some(results.as_path());

    // Lo que tarda y no se mide va antes de bloquear nada.
    let (windows, chores) = (only != Some("tareas"), only != Some("ventanas"));
    let mut tasks = None;
    let apps = match exes {
        [] => {
            guard.say("Descargando las dos últimas versiones… Puedes seguir usando el PC");
            let [(new, exe), (old, previous)] = published(guard, &job, &work)?;
            if chores {
                guard.say("Compilando la prueba de copiar y extraer… Puedes seguir usando el PC");
                run(guard, &job, python("measure-tasks.py", out).args([&old, &new]).arg(&work).arg("--compilar"))?;
                tasks = Some([old, new]);
            }
            vec![exe, previous]
        }
        [_] | [_, _] => exes.iter().map(|e| std::path::absolute(e).map_err(|e| e.to_string())).collect::<Res<Vec<_>>>()?,
        _ => return Err("Como mucho, dos programas: el nuevo y el anterior".into()),
    };

    let waiting = guard::set_aside();
    guard.lock(!bot);
    let measure = || -> Res<Vec<String>> {
        let mut said = Vec::new();
        if windows {
            said.extend(run(guard, &job, python("measure-windows.py", out).args(&apps))?);
        }
        if let Some(tags) = &tasks {
            said.extend(run(guard, &job, python("measure-tasks.py", out).args(tags).arg(&work))?);
        }
        Ok(said)
    };
    let said = measure();
    guard.unlock();
    if let Some(exe) = waiting {
        guard::put_back(&exe);
    }
    let summary: Vec<String> = said?.iter().filter_map(|line| line.strip_prefix("= ").map(str::to_owned)).collect();
    let place = out.map_or(String::new(), |out| format!("\n\nTodas las medidas: {}", out.display()));
    Ok(summary.join("\n") + &place)
}

fn main() -> ExitCode {
    let mut words: Vec<String> = std::env::args().skip(1).collect();
    let bot = words.iter().position(|w| w == "--bot").map(|at| words.remove(at)).is_some();
    let only = words.iter().position(|w| w == "--solo").and_then(|at| words.drain(at..(at + 2).min(words.len())).nth(1));
    let intro = "Rastro Bench va a medir con el PC quieto.\n\n\
        Primero prepara las versiones; mientras tanto puedes seguir. Después bloquea el teclado y el ratón unos minutos y verás ventanas abrirse y cerrarse.\n\n\
        Para cancelar: clic en la franja de arriba mientras prepara, o Esc dos segundos cuando esté midiendo.\n\nGuarda lo que tengas abierto. ¿Empezamos?";
    if !bot && !ask(intro) {
        return ExitCode::SUCCESS;
    }
    let mut guard = Guard::new();
    let done = bench(&mut guard, bot, only.as_deref(), &words);
    drop(guard);
    let (text, code) = match done {
        Ok(text) => (text, ExitCode::SUCCESS),
        Err(why) => (why, ExitCode::FAILURE),
    };
    if bot {
        println!("{text}");
    } else {
        tell(&text);
    }
    code
}
