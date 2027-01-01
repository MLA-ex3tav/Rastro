//! Copiar y extraer: Windows, el Rastro anterior y el nuevo, con el código de cada versión publicada más `scripts/versus.rs`.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

use zip::{ZipWriter, write::SimpleFileOptions};

use crate::{Res, call, root, summary, today};

const ROUNDS: usize = 5;
const TIMES: &str = "3";
/// La tarea, cómo se llama y si sale en la web: el archivo grande varía demasiado para comparar versiones.
const TASKS: [(&str, &str, bool); 3] = [("large", "Copiar un archivo grande", false), ("small", "Copiar 1.000 archivos pequeños", true), ("unpack", "Extraer un ZIP de 500 archivos", true)];

fn plain<T>(result: std::io::Result<T>) -> Res<T> {
    result.map_err(|e| e.to_string())
}

fn program(work: &Path, tag: &str) -> PathBuf {
    work.join(format!("rastro-{tag}.exe"))
}

/// El código de una versión publicada, con la opción de medirlo.
pub fn build(work: &Path, tag: &str) -> Res<()> {
    let (copy, exe, versus) = (work.join(tag), program(work, tag), root().join("scripts/versus.rs"));
    let changed = |file: &Path| fs::metadata(file).and_then(|m| m.modified());
    // Lo publicado no cambia; el código que lo mide, puede.
    if changed(&exe).is_ok_and(|exe| changed(&versus).is_ok_and(|versus| exe > versus)) {
        return Ok(());
    }
    println!("@ Compilando {tag}");
    if !copy.join("Cargo.toml").exists() {
        plain(fs::create_dir_all(&copy))?;
        let pack = work.join(format!("{tag}.tar"));
        if call(Command::new("git").args(["rev-parse", "--verify", "--quiet", &format!("{tag}^{{commit}}")]).current_dir(root())).is_err() {
            call(Command::new("git").args(["fetch", "--quiet", "origin", "tag", tag]).env("GIT_TERMINAL_PROMPT", "0").current_dir(root()))?;
        }
        call(Command::new("git").args(["archive", "-o"]).arg(&pack).arg(tag).current_dir(root()))?;
        // El de Windows: el de Git entiende `C:` como el nombre de otra máquina.
        let tar = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into())).join("System32\\tar.exe");
        call(Command::new(tar).arg("-xf").arg(&pack).arg("-C").arg(&copy))?;
        plain(fs::remove_file(&pack))?;
    }
    plain(fs::copy(&versus, copy.join("src/versus.rs")))?;
    let main = copy.join("src/main.rs");
    let text = plain(fs::read_to_string(&main))?;
    if !text.contains("versus") {
        let text = text.replace("\r\n", "\n");
        let (list, start) = ("mod app;\n", "let args: Vec<String> = std::env::args().collect();\n");
        if text.matches(list).count() != 1 || text.matches(start).count() != 1 {
            return Err(format!("El main.rs de la {tag} ha cambiado: no se sabe dónde añadir la medición"));
        }
        let option = "
    if let [_, flag, who, task, base, times] = args.as_slice()
        && flag == \"--versus\"
    {
        return versus::run(who, task, base, times.parse().unwrap());
    }
";
        plain(fs::write(&main, text.replace(list, &format!("{list}mod versus;\n")).replace(start, &format!("{start}{option}"))))?;
    }
    call(Command::new("cargo").args(["build", "--release", "--locked", "--target-dir"]).arg(work.join("target")).current_dir(&copy))?;
    plain(fs::copy(work.join("target/release/rastro.exe"), exe))?;
    Ok(())
}

/// Lo que se copia y se extrae, siempre igual.
fn prepare(base: &Path) -> Res<()> {
    let block: Vec<u8> = (0..1usize << 20).map(|i| (i * 31 ^ i >> 9) as u8).collect();
    plain(fs::write(base.join("grande.bin"), block.repeat(256)))?;
    let (small, texts) = (base.join("pequeños"), base.join("carpeta"));
    plain(fs::create_dir(&small))?;
    plain(fs::create_dir(&texts))?;
    for i in 0..1000 {
        plain(fs::write(small.join(format!("f_{i:04}.bin")), (0..4096usize).map(|n| (i + n * 31) as u8).collect::<Vec<_>>()))?;
    }
    let mut pack = ZipWriter::new(plain(fs::File::create(base.join("carpeta.zip")))?);
    for i in 0..500 {
        let name = format!("doc_{i:04}.txt");
        let text: String = (0..160).map(|n| format!("Línea {} de una prueba de Rastro.\r\n", n * i)).collect();
        plain(fs::write(texts.join(&name), &text))?;
        pack.start_file(format!("carpeta/{name}"), SimpleFileOptions::default()).map_err(|e| e.to_string())?;
        plain(pack.write_all(text.as_bytes()))?;
    }
    pack.finish().map_err(|e| e.to_string())?;
    Ok(())
}

/// Mide las tres tareas y escribe tasks.js. `tags`: la anterior y la nueva.
pub fn run(out: &Path, work: &Path, [old, new]: [&str; 2]) -> Res<()> {
    build(work, old)?;
    build(work, new)?;
    // Con nombre fijo: si una vez se cancela, la siguiente quita lo que quedó.
    let base = std::env::temp_dir().join("rastro-bench-tareas");
    let _ = fs::remove_dir_all(&base);
    plain(fs::create_dir_all(&base))?;
    let done = prepare(&base).and_then(|()| take(out, work, &base, old, new));
    let _ = fs::remove_dir_all(&base);
    done
}

fn take(out: &Path, work: &Path, base: &Path, old: &str, new: &str) -> Res<()> {
    let bare = |tag: &str| tag.trim_start_matches('v').to_owned();
    let (old_name, new_name) = (bare(old), bare(new));
    let who = [("Explorador de Windows".to_owned(), "windows", program(work, new)), (format!("Rastro {old_name}"), "rastro", program(work, old)), (format!("Rastro {new_name}"), "rastro", program(work, new))];
    let mut times = [const { [const { Vec::<f64>::new() }; 3] }; TASKS.len()];
    let mut done = 0;
    for turn in 0..ROUNDS {
        for ((task, label, _), times) in TASKS.iter().zip(&mut times) {
            // Cada vuelta empieza por uno distinto.
            for slot in (0..3).map(|n| (turn + n) % 3) {
                let (name, side, exe) = &who[slot];
                println!("% {:.4}\n@ {label}   ·   {name}   ·   vuelta {} de {ROUNDS}", done as f32 / (ROUNDS * TASKS.len() * 3) as f32, turn + 1);
                done += 1;
                let said = call(Command::new(exe).args(["--versus", side, task]).arg(base).arg(TIMES))?;
                let list = said.trim().trim_matches(['[', ']']);
                times[slot].extend(list.split(',').map(|n| n.trim().parse::<f64>().map_err(|_| format!("{label}, {name}: no se entiende «{said}»"))).collect::<Res<Vec<_>>>()?);
            }
        }
    }
    let shown: Vec<String> = TASKS.iter().zip(&times).filter(|((.., web), _)| *web).map(|((_, label, _), t)| format!("[{label:?}, {:?}, {:?}, {:?}]", t[0], t[1], t[2])).collect();
    let text = format!("const measured = {{\"date\": {:?}, \"previous\": {old_name:?}, \"version\": {new_name:?}, \"tasks\": [{}]}};\n", today(), shown.join(", "));
    plain(fs::write(out.join("tasks.js"), text))?;
    for ((_, label, _), times) in TASKS.iter().zip(&times) {
        for slot in [0, 2, 1] {
            println!("= {label}|{}|{}", who[slot].0, summary(&times[slot]));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_median_is_the_middle_one() {
        assert_eq!((crate::median(&[3.0, 1.0, 2.0]), crate::median(&[4.0, 1.0, 3.0, 2.0])), (2.0, 2.5));
        assert_eq!(crate::summary(&[90.0, 100.0, 120.0]), "100|10");
    }
}
