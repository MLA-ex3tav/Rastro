fn main() {
    println!("cargo:rerun-if-changed=assets");
    translations();
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let macros = [format!("VERSION_NUMBERS={},0", version.replace('.', ",")), format!("VERSION_TEXT=\"{version}\"")];
    embed_resource::compile("assets/rastro.rc", macros).manifest_required().unwrap();
}

/// Mete en el programa cada `lang/<código>.txt`: un idioma nuevo no toca el código.
fn translations() {
    println!("cargo:rerun-if-changed=lang");
    let root = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("lang");
    let mut files: Vec<_> = std::fs::read_dir(&root).unwrap().map(|entry| entry.unwrap().path()).collect();
    files.retain(|path| path.extension().is_some_and(|e| e == "txt") && path.file_stem().is_some_and(|n| n != "plantilla"));
    files.sort();
    let list: String = files.iter().map(|path| format!("({:?}, include_str!({:?})),\n", path.file_stem().unwrap().to_string_lossy(), path)).collect();
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("translations.rs");
    std::fs::write(out, format!("&[\n{list}]")).unwrap();
}
