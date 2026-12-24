fn main() {
    println!("cargo:rerun-if-changed=assets");
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let macros = [format!("VERSION_NUMBERS={},0", version.replace('.', ",")), format!("VERSION_TEXT=\"{version}\"")];
    embed_resource::compile("assets/rastro.rc", macros).manifest_required().unwrap();
}
