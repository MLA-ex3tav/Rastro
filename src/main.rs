#![windows_subsystem = "windows"]

mod app;
mod archive;
mod copier;
mod copy;
mod document;
mod drop;
mod feed;
mod filter;
mod folder;
mod index;
mod measure;
mod media;
mod pdf;
mod picture;
mod office;
mod preview;
mod install;
mod raster;
mod reader;
mod rename;
mod settings;
mod setup;
mod shell;
mod style;
mod undo;
mod update;
mod vector;
mod window;
mod wire;
#[cfg(test)]
mod perf;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // El mismo ejecutable, elevado, hace de lector de discos y no abre ninguna ventana.
    if let [_, flag, pipe] = args.as_slice()
        && flag == "--indexer"
    {
        std::process::exit(reader::run(pipe));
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
    let words: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
    match words.as_slice() {
        ["--copy"] => copier::run(false),
        ["--copy", "--pending"] => copier::run(true),
        // Al actualizarse, vuelve con las mismas pestañas.
        ["--resume"] => window::run(None, true),
        ["--install"] => setup::run(false),
        ["--uninstall"] => setup::run(true),
        ["--install", "--silent"] => {
            shell::start();
            std::process::exit(install::install(install::options()).is_err() as i32);
        }
        ["--uninstall", "--silent"] => {
            install::uninstall();
            install::erase();
        }
        // El instalador publicado es este mismo programa con otro nombre.
        [] if is_installer() => setup::run(false),
        words => window::run(words.first().copied(), false),
    }
}

fn is_installer() -> bool {
    let exe = std::env::current_exe().unwrap_or_default();
    exe.file_name().is_some_and(|name| name.to_string_lossy().to_lowercase().starts_with("rastro-instalador"))
}
