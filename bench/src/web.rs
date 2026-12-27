//! Pone en la web lo medido en este PC. No toca la rama ni los archivos que haya a medias.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{Res, call, root};

fn git(index: Option<&Path>, args: &[&str]) -> Res<String> {
    let mut command = Command::new("git");
    command.args(args).current_dir(root()).env("GIT_TERMINAL_PROMPT", "0");
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    call(&mut command).map(|said| said.trim().to_owned())
}

/// La versión que se midió: la primera que dice el archivo.
fn version(text: &str) -> Option<&str> {
    text.split_once("\"version\": \"")?.1.split('"').next()
}

/// El commit encima de lo que hay publicado, o nada si la web ya dice lo mismo.
fn commit(files: &[PathBuf], version: &str, index: &Path) -> Res<Option<String>> {
    git(None, &["fetch", "--quiet", "origin", "main"])?;
    let base = git(None, &["rev-parse", "FETCH_HEAD"])?;
    // Con un índice propio: lo que haya a medias aquí se queda como está.
    git(Some(index), &["read-tree", &base])?;
    for file in files {
        let blob = git(None, &["hash-object", "-w", "--no-filters", &file.to_string_lossy()])?;
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        git(Some(index), &["update-index", "--cacheinfo", &format!("100644,{blob},web/{name}")])?;
    }
    let tree = git(Some(index), &["write-tree"])?;
    if tree == git(None, &["rev-parse", &format!("{base}^{{tree}}")])? {
        return Ok(None);
    }
    let message = format!("Actualizar mediciones de la web\n\nRastro {version}, medido en un PC con rastro-bench.");
    git(None, &["commit-tree", &tree, "-p", &base, "-m", &message]).map(Some)
}

/// `names`: benchmark.js, tasks.js o los dos. Con `trial` hace el commit, pero no lo sube.
pub fn publish(folder: &Path, names: &[String], trial: bool) -> Res<()> {
    println!("@ Comprobando las medidas");
    let latest = call(Command::new("gh").args(["release", "view", "--json", "tagName", "--jq", ".tagName"]).current_dir(root()))?;
    let latest = latest.trim().trim_start_matches('v');
    // Las de otra versión se quedan fuera: la web compara la última.
    let ours = |file: &PathBuf| fs::read_to_string(file).is_ok_and(|text| version(&text) == Some(latest));
    let files: Vec<PathBuf> = names.iter().filter(|n| ["benchmark.js", "tasks.js"].contains(&n.as_str())).map(|n| folder.join(n)).filter(ours).collect();
    if files.is_empty() {
        return Err(format!("No hay medidas de la {latest}, la última publicada"));
    }
    println!("@ Subiendo los tiempos");
    let index = std::env::temp_dir().join(format!("rastro-bench-indice-{}", std::process::id()));
    let done = send(&files, latest, &index, trial);
    let _ = fs::remove_file(&index);
    println!("{}", done?);
    Ok(())
}

fn send(files: &[PathBuf], version: &str, index: &Path, trial: bool) -> Res<String> {
    let mut left = 2;
    loop {
        let Some(new) = commit(files, version, index)? else { return Ok("La web ya tenía estos tiempos".into()) };
        if trial {
            return git(None, &["show", "--stat", "--format=%H%n%B", &new]);
        }
        match git(None, &["push", "--quiet", "origin", &format!("{new}:refs/heads/main")]) {
            Ok(_) => return Ok(format!("Subido: la web enseñará los tiempos de la {version} en un par de minutos")),
            Err(why) if left == 0 => return Err(why),
            // Alguien subió algo entre medias: otra vez, encima de eso.
            Err(_) => left -= 1,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_the_measured_version_and_not_the_previous_one() {
        for file in ["benchmark.js", "tasks.js"] {
            let text = std::fs::read_to_string(crate::root().join("web").join(file)).unwrap();
            let previous = text.split_once("\"previous\"").unwrap().1;
            assert!(!previous.starts_with(&format!(": \"{}\"", super::version(&text).unwrap())), "{file}");
        }
        assert_eq!(super::version(r#"{"previous": "0.7.4", "version": "0.7.5"}"#), Some("0.7.5"));
        assert_eq!(super::version("{}"), None);
    }
}
