//! Compiles the vendored upstream SyncTeX parser and pitex's query shim,
//! shared with the Swift package (Packages/TexCore/Sources/CSyncTeX).
use std::path::PathBuf;

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
        .join("../../../Packages/TexCore/Sources/CSyncTeX");
    println!("cargo:rerun-if-changed={}", dir.display());
    let is_windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    let is_msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let mut build = cc::Build::new();
    build
        .define("SYNCTEX_USE_LOCAL_HEADER", None)
        .include(&dir)
        .include(dir.join("include"))
        .include(dir.join("upstream"))
        .file(dir.join("pitex_synctex.c"))
        .file(dir.join("upstream/synctex_parser.c"))
        .file(dir.join("upstream/synctex_parser_utils.c"))
        .warnings(false);
    if is_windows {
        // R14W-17: upstream `SYNCTEX_ARE_PATH_CHARACTERS_EQUAL` passes plain
        // `char` to `toupper()` on Windows. Unsigned `char` prevents UB on
        // UTF-8 bytes >= 0x80 without modifying `Packages/`.
        build.flag_if_supported(if is_msvc { "/J" } else { "-funsigned-char" });
    }
    build.compile("pitex_synctex");
    println!("cargo:rustc-link-lib=z");
    if is_windows {
        println!("cargo:rustc-link-lib=shlwapi");
    }
}
