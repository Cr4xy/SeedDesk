//! Compiles the WebAssembly module of every built-in theme that ships its Rust
//! source as `themes/<name>/wasm-src/lib.rs`, so adding one there ships it.
//! Without any, nothing is compiled.
//!
//! What a preview leaves standing is read from these declarations:
// seeddesk-build-inputs-dir: ../seeddesk-theme-sdk/src
// seeddesk-build-inputs-dir: ../seeddesk-theme-kit/src
// seeddesk-build-inputs-dir: ../seeddesk-appearance/themes

use std::env;
use std::path::{Path, PathBuf};

#[path = "src/compiler.rs"]
mod compiler;
#[path = "src/discovery.rs"]
mod discovery;
#[path = "src/module.rs"]
mod module;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    for source in ["compiler", "discovery", "module"] {
        println!("cargo:rerun-if-changed=src/{source}.rs");
    }
    let named = |name| PathBuf::from(env::var_os(name).expect("Cargo names it"));
    let compiler = compiler::ThemeWasmCompiler::new(named("RUSTC"));
    let sources = discovery::Sources {
        themes: Path::new("../seeddesk-appearance/themes"),
        sdk: Path::new("../seeddesk-theme-sdk"),
        kit: Path::new("../seeddesk-theme-kit"),
    };
    let shipped = discovery::compile_shipped(&compiler, &sources, &named("OUT_DIR"))
        .unwrap_or_else(|error| panic!("{error}"));
    for input in shipped.inputs {
        println!("cargo:rerun-if-changed={}", input.display());
    }
    for warning in shipped.warnings {
        println!("cargo:warning={warning}");
    }
}
