#![windows_subsystem = "windows"]

#[macro_use]
mod lang;
mod loudness;
mod app;
mod archive;
mod canvas;
mod chores;
mod copier;
mod copy;
mod disk;
mod document;
mod drop;
mod feed;
mod filter;
mod folder;
mod grep;
mod grid;
mod guard;
mod index;
mod measure;
mod media;
mod mount;
mod pdf;
mod picker;
mod picture;
mod office;
mod preview;
mod progress;
mod install;
mod raster;
mod reader;
mod rename;
mod settings;
mod setup;
mod shell;
mod sqlite;
mod standby;
mod style;
mod syntax;
mod trash;
mod undo;
mod update;
mod vector;
mod window;
mod wire;
#[cfg(test)]
mod perf;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // Recién puesta una versión, Windows la revisa entera la primera vez que se abre: así ya está revisada al enseñarla.
    if let [_, flag] = args.as_slice()
        && flag == install::WARM
    {
        return;
    }
    // El mismo ejecutable, elevado, hace de lector de discos y no abre ninguna ventana.
    if let [_, flag, pipe] = args.as_slice()
        && flag == "--indexer"
    {
        std::process::exit(reader::run(pipe));
    }
    // O enseña una sola carpeta de las que piden permiso.
    if let [_, flag, pipe, root] = args.as_slice()
        && flag == guard::FLAG
    {
        std::process::exit(guard::run(pipe, root));
    }
    // Y sin permisos, de lector de PDF.
    if let [_, flag] = args.as_slice()
        && flag == "--pdf"
    {
        std::process::exit(pdf::run());
    }
    if let [_, flag] = args.as_slice()
        && matches!(flag.as_str(), "--draw" | "--list" | "--unpack")
    {
        std::process::exit(if flag == "--draw" { vector::run() } else { archive::run(flag == "--unpack") });
    }
    let words: Vec<&str> = args.iter().skip(1).map(String::as_str).filter(|word| *word != install::ELEVATED).collect();
    match words.as_slice() {
        // Una ventana hecha y sin enseñar, para la próxima vez.
        [standby::FLAG] => window::wait(),
        ["--copy"] => copier::run(false),
        ["--copy", "--pending"] => copier::run(true),
        // Elevado, solo para cambiar el nombre de un disco.
        ["--label", drive, name] => std::process::exit(disk::set_label(drive, name)),
        // Al actualizarse, vuelve con las mismas pestañas.
        ["--resume"] => window::run(None, None, true),
        ["--install"] => setup::run(false),
        ["--uninstall"] => {
            // La copia de todos los usuarios solo se quita elevado, con su ventana.
            if install::is_machine_copy()
                && let Some(code) = install::ensure_elevated("--uninstall --all-users")
            {
                std::process::exit(code);
            }
            setup::run(true);
        }
        ["--uninstall", "--all-users"] => {
            if let Some(code) = install::ensure_elevated("--uninstall --all-users") {
                std::process::exit(code);
            }
            setup::run(true);
        }
        ["--install", "--silent"] => {
            shell::start();
            std::process::exit(install::install(install::options()).is_err() as i32);
        }
        ["--install", "--silent", "--default"] => {
            shell::start();
            let ok = install::install(install::options()).and_then(|()| install::set_opens_folders(true)).is_ok();
            std::process::exit(!ok as i32);
        }
        ["--install", "--silent", "--all-users"] => install_machine_cli(),
        ["--install", "--all-users"] => install_machine_cli(),
        ["--uninstall", "--silent"] => {
            install::uninstall();
            install::erase();
        }
        ["--uninstall", "--silent", "--all-users"] => {
            if let Some(code) = install::ensure_elevated("--uninstall --silent --all-users") {
                std::process::exit(code);
            }
            install::uninstall();
            install::erase();
        }
        // El instalador publicado es este mismo programa con otro nombre.
        [] if is_installer() => setup::run(false),
        // Quien abre las carpetas en nombre de la copia de la Microsoft Store.
        _ if install::hand_over() => {}
        [] if install::is_store_copy() && settings::first_time() && !install::opens_folders() => {
            // La de la Store no tiene instalador que lo pregunte.
            setup::ask();
            window::run(None, None, false);
        }
        words => open_from_args(words),
    }
}

/// Interpreta rutas normales, `/select,<archivo>` y carpetas virtuales del sistema.
fn open_from_args(words: &[&str]) {
    let (target, select) = parse_open_args(words);
    if let Some(raw) = target {
        let lower = raw.to_ascii_lowercase();
        // «Este equipo» lo abre Rastro directamente.
        if lower == "::{20d04fe0-3aea-1069-a2d8-08002b30309d}" || lower == "shell:mycomputerfolder" {
            return window::run(Some(""), None, false);
        }
        if folder::is_bin(raw) || lower == "::{645ff040-5081-101b-9f08-00aa002f954e}" {
            return window::run(Some(folder::BIN), None, false);
        }
        // Panel de control, Red u otras carpetas virtuales: las abre Windows para no romper nada.
        if raw.starts_with("::") || lower.starts_with("shell:") {
            let _ = std::process::Command::new("explorer.exe").arg(raw).spawn();
            return;
        }
        let path = folder::typed_path(raw);
        if select {
            let p = std::path::Path::new(&path);
            let parent = p.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone());
            return window::run(Some(&parent), Some(&path), false);
        }
        return window::run(Some(&path), None, false);
    }
    window::run(None, None, false);
}

fn parse_open_args<'a>(words: &[&'a str]) -> (Option<&'a str>, bool) {
    let mut select = false;
    for &word in words {
        let trimmed = word.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("/select,") {
            let rest = &trimmed[trimmed.len() - rest.len()..];
            let rest = rest.trim().trim_matches('"');
            if !rest.is_empty() {
                return (Some(rest), true);
            }
            select = true;
            continue;
        }
        if lower == "/select" {
            select = true;
            continue;
        }
        if let Some(rest) = lower.strip_prefix("/e,").or_else(|| lower.strip_prefix("/n,")).or_else(|| lower.strip_prefix("/root,")) {
            let rest = &trimmed[trimmed.len() - rest.len()..];
            let rest = rest.trim().trim_matches('"');
            if !rest.is_empty() {
                return (Some(rest), select);
            }
            continue;
        }
        if matches!(lower.as_str(), "/e" | "/n" | "/separate") {
            continue;
        }
        return (Some(trimmed), select);
    }
    (None, select)
}

#[cfg(test)]
mod cli_tests {
    use super::parse_open_args;

    #[test]
    fn parses_explorer_style_select_and_folder_args() {
        assert_eq!(parse_open_args(&[r"C:\Users\ana"]), (Some(r"C:\Users\ana"), false));
        assert_eq!(parse_open_args(&[r"/select,C:\Users\ana\foto.jpg"]), (Some(r"C:\Users\ana\foto.jpg"), true));
        assert_eq!(parse_open_args(&["/select", r"C:\Users\ana\foto.jpg"]), (Some(r"C:\Users\ana\foto.jpg"), true));
        assert_eq!(parse_open_args(&["/e,", r"C:\Users\ana"]), (Some(r"C:\Users\ana"), false));
        assert_eq!(parse_open_args(&["::{645FF040-5081-101B-9F08-00AA002F954E}"]), (Some("::{645FF040-5081-101B-9F08-00AA002F954E}"), false));
    }
}

/// La instalación para todos los usuarios que pide la Microsoft Store, sin ventana.
fn install_machine_cli() -> ! {
    if let Some(code) = install::ensure_elevated("--install --silent --all-users") {
        std::process::exit(code);
    }
    shell::start();
    std::process::exit(install::install_machine(install::options()).is_err() as i32);
}

fn is_installer() -> bool {
    let exe = std::env::current_exe().unwrap_or_default();
    exe.file_name().is_some_and(|name| name.to_string_lossy().to_lowercase().starts_with("rastro-instalador"))
}
