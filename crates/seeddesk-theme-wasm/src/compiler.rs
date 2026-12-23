//! The compiler for themes' modules: `rustc` alone, run on the SDK, the kit and
//! the theme's own source.
//!
//! No Cargo runs inside another, so nothing waits for a lock, reaches a network
//! or reads a configuration file. The same source gives the same bytes wherever
//! it and its output lie: `rustc` is given names in place of every folder, and
//! none of the caller's environment but what finds the compiler. Another
//! release of Rust may give others.
//!
//! This is no sandbox. `rustc` runs with the caller's rights, and a source can
//! include any file they may read, so a source nobody has read is compiled
//! where that does no harm.

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

use super::module::{read_interface, ModuleInterface};

/// The one module a theme may import from (`seeddesk_theme_sdk`'s and the
/// sandbox's `HOST_MODULE_NAME`).
pub const HOST_MODULE: &str = "seeddesk_theme_v1";

const TARGET: &str = "wasm32-unknown-unknown";
const SDK: &str = "seeddesk_theme_sdk";
const KIT: &str = "seeddesk_theme_kit";

/// What every one of the three compilations is told.
const COMMON: [&str; 6] = [
    "--edition=2021",
    "--target=wasm32-unknown-unknown",
    "-Copt-level=s",
    "-Cpanic=abort",
    "-Ccodegen-units=1",
    "-Cdebuginfo=0",
];

/// What the theme's own is told besides. As a `cdylib` it has no entry point
/// and exports its memory and its `no_mangle` functions, and only those: with
/// the linker's `--export-dynamic` every function of the kit it calls would be
/// exported too, so none could be merged into its caller or left out.
///
/// Its stack is 128 KiB rather than the linker's own 1 MiB, which every
/// instance would hold: enough for the largest mesh the host takes, built in a
/// local, and as much again for the rest. It lies below everything else, so a
/// call too deep for it traps and overwrites nothing.
const MODULE: [&str; 4] = [
    "--crate-type=cdylib",
    "-Clto=thin",
    "-Cstrip=symbols",
    "-Clink-arg=-zstack-size=131072",
];

/// The variables `rustc` keeps: enough for a rustup proxy to find the pinned
/// compiler, and for that to find its libraries and a place for scratch files.
const KEPT_ENVIRONMENT: [&str; 7] = [
    "PATH",
    "HOME",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "LD_LIBRARY_PATH",
    "TMPDIR",
];

/// Why a module could not be compiled, in a sentence, with what `rustc` said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompileError(pub String);

impl fmt::Display for CompileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for CompileError {}

pub type Result<T> = std::result::Result<T, CompileError>;

pub(crate) fn failed<T>(what: impl fmt::Display, why: impl fmt::Display) -> Result<T> {
    Err(CompileError(format!("{what}: {why}")))
}

/// A compiled module, checked to ask nothing of any host but the sandbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledThemeWasm {
    pub bytes: Vec<u8>,
    /// Of `bytes`, in 64 lowercase hexadecimal digits.
    pub sha256: String,
    pub interface: ModuleInterface,
    /// What `rustc` warned of, one line each.
    pub warnings: Vec<String>,
}

/// The SDK and the kit, compiled for modules to link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeLibraries {
    sdk: PathBuf,
    kit: PathBuf,
}

/// One Rust compiler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThemeWasmCompiler {
    rustc: PathBuf,
}

impl ThemeWasmCompiler {
    /// `rustc` is a path, or a name looked up in `PATH`. It needs the
    /// `wasm32-unknown-unknown` target installed.
    pub fn new(rustc: impl Into<PathBuf>) -> Self {
        Self {
            rustc: rustc.into(),
        }
    }

    /// Compiles the SDK and the kit from their crates' folders into `out`,
    /// once for any number of modules.
    pub fn libraries(&self, sdk: &Path, kit: &Path, out: &Path) -> Result<ThemeLibraries> {
        let built = ThemeLibraries {
            sdk: out.join("libseeddesk_theme_sdk.rlib"),
            kit: out.join("libseeddesk_theme_kit.rlib"),
        };
        // Without its `mock-host` feature, which stands in for the sandbox on
        // ordinary computers.
        let sdk_source = sdk.join("src/lib.rs");
        self.rustc(SDK, &sdk_source, &built.sdk, &["--crate-type=rlib"], &[])?;
        let linked = [(SDK, built.sdk.as_path())];
        let kit_source = kit.join("src/lib.rs");
        self.rustc(
            KIT,
            &kit_source,
            &built.kit,
            &["--crate-type=rlib"],
            &linked,
        )?;
        Ok(built)
    }

    /// Compiles the module whose crate root is `lib_rs` to `out_wasm`, which
    /// changes only once the module has passed every check.
    pub fn module(
        &self,
        lib_rs: &Path,
        libraries: &ThemeLibraries,
        out_wasm: &Path,
    ) -> Result<CompiledThemeWasm> {
        let linked = [
            (SDK, libraries.sdk.as_path()),
            (KIT, libraries.kit.as_path()),
        ];
        let scratch = Scratch::beside(out_wasm)?;
        let built = scratch.0.join("module.wasm");
        let warnings = self.rustc("theme_module", lib_rs, &built, &MODULE, &linked)?;
        let bytes = match fs::read(&built) {
            Ok(bytes) => bytes,
            Err(error) => return failed(built.display(), error),
        };
        let Some(interface) = read_interface(&bytes) else {
            return failed(lib_rs.display(), "rustc wrote no WebAssembly module");
        };
        // A source may name another host of its own accord.
        let foreign = interface
            .imports
            .iter()
            .find(|(module, _)| module != HOST_MODULE);
        if let Some((module, name)) = foreign {
            return failed(
                lib_rs.display(),
                format_args!("it calls {module}::{name}, but a theme may only call {HOST_MODULE}"),
            );
        }
        // Takes the place of whatever lies there; a link is replaced, never
        // written through.
        if let Err(error) = fs::rename(&built, out_wasm) {
            return failed(out_wasm.display(), error);
        }
        Ok(CompiledThemeWasm {
            sha256: hex(&Sha256::digest(&bytes)),
            bytes,
            interface,
            warnings,
        })
    }

    /// Compiles one crate, returning what `rustc` warned of.
    fn rustc(
        &self,
        name: &str,
        source: &Path,
        out: &Path,
        flags: &[&str],
        linked: &[(&str, &Path)],
    ) -> Result<Vec<String>> {
        // A link could compile what the folder does not hold.
        match fs::symlink_metadata(source) {
            Ok(found) if found.is_file() => {}
            Ok(_) => return failed(source.display(), "it is not a regular file"),
            Err(error) => return failed(source.display(), error),
        }
        let source = resolved(source)?;
        let folder = source.parent().unwrap_or(Path::new("/"));
        let out_folder = match out.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        if let Err(error) = fs::create_dir_all(out_folder) {
            return failed(out_folder.display(), error);
        }
        let out_folder = resolved(out_folder)?;
        let out = match out.file_name() {
            Some(file) => out_folder.join(file),
            None => return failed(out.display(), "it names no file"),
        };

        let mut command = Command::new(&self.rustc);
        command
            .env_clear()
            .envs(
                KEPT_ENVIRONMENT
                    .iter()
                    .filter_map(|name| std::env::var_os(name).map(|value| (*name, value))),
            )
            // A proxy refuses a compiler that is missing rather than fetch it.
            .env("RUSTUP_AUTO_INSTALL", "0")
            .current_dir(&out_folder)
            .args(["--crate-name", name])
            .args(COMMON)
            .args(flags)
            .arg(remapped(&out_folder, "out"))
            .arg(remapped(folder, name));
        for (library, path) in linked {
            let path = resolved(path)?;
            // Where the kit's own use of the SDK is looked up when a source
            // names the kit first.
            let mut beside = OsString::from("-Ldependency=");
            beside.push(path.parent().unwrap_or(Path::new("/")));
            let mut argument = OsString::from(format!("--extern={library}="));
            argument.push(path);
            command.arg(beside).arg(argument);
        }
        command.arg("-o").arg(&out).arg(&source);

        let ran = match command.output() {
            Ok(ran) => ran,
            Err(error) => return failed(self.rustc.display(), error),
        };
        let said = String::from_utf8_lossy(&ran.stderr);
        if !ran.status.success() {
            return failed(
                source.display(),
                format_args!("rustc could not compile it for {TARGET}\n{said}"),
            );
        }
        Ok(said
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(str::to_owned)
            .collect())
    }
}

/// A folder no other compilation uses, gone with whatever is in it when dropped.
pub(crate) struct Scratch(pub(crate) PathBuf);

impl Scratch {
    /// Makes one in the folder `out` goes to, so that a file moves from it to
    /// `out` in one step.
    pub(crate) fn beside(out: &Path) -> Result<Self> {
        static MADE: AtomicU64 = AtomicU64::new(0);
        let parent = match out.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => Path::new("."),
        };
        if let Err(error) = fs::create_dir_all(parent) {
            return failed(parent.display(), error);
        }
        loop {
            let folder = parent.join(format!(
                ".theme-wasm-{}-{}",
                std::process::id(),
                MADE.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&folder) {
                Ok(()) => return Ok(Self(folder)),
                // Left by a process of the same number that was killed.
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return failed(folder.display(), error),
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn resolved(path: &Path) -> Result<PathBuf> {
    match path.canonicalize() {
        Ok(path) => Ok(path),
        Err(error) => failed(path.display(), error),
    }
}

/// Has `rustc` write `name` wherever it would write `folder`.
fn remapped(folder: &Path, name: &str) -> OsString {
    let mut argument = OsString::from("--remap-path-prefix=");
    argument.push(folder);
    argument.push("=");
    argument.push(name);
    argument
}

fn hex(digest: &[u8]) -> String {
    use fmt::Write as _;
    digest.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}
