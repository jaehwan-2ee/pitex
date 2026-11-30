//! Compiles the vendored upstream SyncTeX parser and pitex's query shim,
//! shared with the Swift package (Packages/TexCore/Sources/CSyncTeX).
use std::path::PathBuf;

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
        .join("../../../Packages/TexCore/Sources/CSyncTeX");
    println!("cargo:rerun-if-changed={}", dir.display());
    cc::Build::new()
        .define("SYNCTEX_USE_LOCAL_HEADER", None)
        .include(&dir)
        .include(dir.join("include"))
        .include(dir.join("upstream"))
        .file(dir.join("pitex_synctex.c"))
        .file(dir.join("upstream/synctex_parser.c"))
        .file(dir.join("upstream/synctex_parser_utils.c"))
        .warnings(false)
        .compile("pitex_synctex");
    println!("cargo:rustc-link-lib=z");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rustc-link-lib=shlwapi");
    }
}
