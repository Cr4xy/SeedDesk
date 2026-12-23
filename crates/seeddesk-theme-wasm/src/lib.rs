//! Themes' WebAssembly modules, compiled from Rust.
//!
//! A theme's module is one crate, written with `seeddesk-theme-sdk` and
//! `seeddesk-theme-kit` and compiled straight by `rustc`
//! ([`compile_theme_wasm_source`]). A built-in theme ships that source as
//! `themes/<name>/wasm-src/lib.rs`; the build script finds and compiles it, and
//! [`shipped_theme_wasm`] hands the module out. Any other theme's source is
//! compiled by the same code with the same flags, to the same bytes.

mod compiler;
#[cfg(test)]
mod discovery;
mod module;

#[cfg(test)]
mod tests;

use std::path::Path;

pub use compiler::{
    CompileError, CompiledThemeWasm, Result, ThemeLibraries, ThemeWasmCompiler, HOST_MODULE,
};
pub use module::{read_interface, ModuleInterface};

/// The module of one built-in theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShippedThemeWasm {
    pub theme_name: &'static str,
    /// Where in the theme's bundle its manifest expects the module.
    pub wasm_path: &'static str,
    pub bytes: &'static [u8],
    /// Of `bytes`, in 64 lowercase hexadecimal digits.
    pub sha256: &'static str,
}

/// Every module compiled from a built-in theme's source, by the theme's name.
pub const SHIPPED_THEME_WASMS: &[ShippedThemeWasm] =
    include!(concat!(env!("OUT_DIR"), "/shipped_wasm.rs"));

/// The module compiled from a built-in theme's own source, or none when it
/// ships none.
#[must_use]
pub fn shipped_theme_wasm(theme_name: &str) -> Option<&'static ShippedThemeWasm> {
    SHIPPED_THEME_WASMS
        .iter()
        .find(|shipped| shipped.theme_name == theme_name)
}

/// Compiles the module whose crate root is `lib_rs` to `out_wasm`, against the
/// SDK and the kit in these crates' folders. Nothing else is left behind, and
/// after an error `out_wasm` is as it was.
///
/// Uses the compiler `RUSTC` names, or else the `rustc` in `PATH`. To choose
/// another, or to compile several modules at less cost, use
/// [`ThemeWasmCompiler`].
pub fn compile_theme_wasm_source(
    lib_rs: &Path,
    sdk_dir: &Path,
    kit_dir: &Path,
    out_wasm: &Path,
) -> Result<CompiledThemeWasm> {
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    ThemeWasmCompiler::new(rustc).compile(lib_rs, sdk_dir, kit_dir, out_wasm)
}

impl ThemeWasmCompiler {
    /// [`compile_theme_wasm_source`] with this compiler.
    pub fn compile(
        &self,
        lib_rs: &Path,
        sdk_dir: &Path,
        kit_dir: &Path,
        out_wasm: &Path,
    ) -> Result<CompiledThemeWasm> {
        let scratch = compiler::Scratch::beside(out_wasm)?;
        let libraries = self.libraries(sdk_dir, kit_dir, &scratch.0)?;
        self.module(lib_rs, &libraries, out_wasm)
    }
}
