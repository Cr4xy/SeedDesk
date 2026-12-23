//! The build script's search for the built-in themes that ship their module's
//! source, and the table of modules it writes for the library.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use super::compiler::{failed, Result, ThemeWasmCompiler};

/// The folder of a packaged theme its module's source lies in.
const SOURCE_FOLDER: &str = "wasm-src";
const MANIFEST: &str = "theme.json";

/// The folders everything is compiled from.
pub struct Sources<'a> {
    /// Holds one folder per packaged theme.
    pub themes: &'a Path,
    pub sdk: &'a Path,
    pub kit: &'a Path,
}

#[derive(Debug, Default)]
pub struct Shipped {
    /// Every file and folder the table depends on.
    pub inputs: Vec<PathBuf>,
    pub warnings: Vec<String>,
}

/// Compiles every module and writes `shipped_wasm.rs`, the table that names
/// them, into `out`.
pub fn compile_shipped(
    compiler: &ThemeWasmCompiler,
    sources: &Sources<'_>,
    out: &Path,
) -> Result<Shipped> {
    let mut shipped = Shipped::default();
    // This and every theme's folder and manifest are named even without a
    // source to compile, so that the first one is noticed.
    shipped.inputs.push(sources.themes.to_owned());
    let mut table = String::from("&[\n");
    let mut libraries = None;
    for theme in entries(sources.themes)? {
        let folder = sources.themes.join(&theme);
        if !is_folder(&folder)? {
            continue;
        }
        shipped.inputs.push(folder.clone());
        let manifest = folder.join(MANIFEST);
        if kind(&manifest)?.is_some() {
            shipped.inputs.push(manifest);
        }
        let source = folder.join(SOURCE_FOLDER);
        if !is_folder(&source)? {
            continue;
        }
        walk(&source, &mut shipped.inputs)?;
        let wasm_path = module_path(&folder)?;
        if libraries.is_none() {
            for library in [sources.sdk, sources.kit] {
                walk(&library.join("src"), &mut shipped.inputs)?;
            }
            let built = compiler.libraries(sources.sdk, sources.kit, &out.join("wasm-deps"))?;
            libraries = Some(built);
        }
        let Some(libraries) = &libraries else {
            continue;
        };
        let file = format!("themes/{theme}.wasm");
        let module = compiler.module(&source.join("lib.rs"), libraries, &out.join(&file))?;
        let warnings = module.warnings.iter();
        shipped
            .warnings
            .extend(warnings.map(|warning| format!("{theme}: {warning}")));
        let _ = writeln!(
            table,
            "    ShippedThemeWasm {{ theme_name: {theme:?}, wasm_path: {wasm_path:?}, \
             bytes: include_bytes!(concat!(env!(\"OUT_DIR\"), {:?})), sha256: {:?} }},",
            format!("/{file}"),
            module.sha256
        );
    }
    table.push_str("]\n");
    let list = out.join("shipped_wasm.rs");
    // An unchanged table is left as it stands, its time with it.
    if fs::read(&list).ok().as_deref() != Some(table.as_bytes()) {
        // atomic-write: exempt OUT_DIR is private to this build.
        #[allow(clippy::disallowed_methods)]
        if let Err(error) = fs::write(&list, table) {
            return failed(list.display(), error);
        }
    }
    Ok(shipped)
}

/// Where the bundle in `folder` says its module lies.
fn module_path(folder: &Path) -> Result<String> {
    let manifest = folder.join(MANIFEST);
    if !kind(&manifest)?.is_some_and(|kind| kind.is_file()) {
        return failed(manifest.display(), "the theme has no such file");
    }
    let text = match fs::read(&manifest) {
        Ok(text) => text,
        Err(error) => return failed(manifest.display(), error),
    };
    let theme: serde_json::Value = match serde_json::from_slice(&text) {
        Ok(theme) => theme,
        Err(error) => return failed(manifest.display(), error),
    };
    let module = &theme["bundle"]["wasm"];
    if module["origin"]["kind"] != "built_in" {
        return failed(
            manifest.display(),
            format_args!(
                "beside a {SOURCE_FOLDER} folder it must declare bundle.wasm with the origin built_in"
            ),
        );
    }
    let Some(path) = module["path"].as_str() else {
        return failed(manifest.display(), "bundle.wasm names no path");
    };
    if !is_module_path(path) {
        return failed(
            manifest.display(),
            format_args!("bundle.wasm.path must name a .wasm file inside the theme, not {path:?}"),
        );
    }
    // Each folder on the way too, any of which could be a link.
    let mut file = folder.to_owned();
    let mut found = None;
    for segment in path.split('/') {
        file.push(segment);
        found = kind(&file)?;
    }
    if found.is_some() {
        return failed(
            file.display(),
            format_args!("the theme ships this module and its source: keep {SOURCE_FOLDER}"),
        );
    }
    Ok(path.to_owned())
}

/// The rule `seeddesk-appearance`'s `validate_relative_asset_path` holds every
/// bundle path to, for a module's.
fn is_module_path(path: &str) -> bool {
    path.len() <= 256
        && path.ends_with(".wasm")
        && !path.contains(|c: char| c == '\\' || c.is_control())
        && path
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".." | ".wasm"))
}

/// Adds `path`, and everything below a folder, to `inputs`.
fn walk(path: &Path, inputs: &mut Vec<PathBuf>) -> Result<()> {
    inputs.push(path.to_owned());
    if is_folder(path)? {
        for entry in entries(path)? {
            walk(&path.join(entry), inputs)?;
        }
    }
    Ok(())
}

/// The names in `folder`, in order, without hidden ones.
fn entries(folder: &Path) -> Result<Vec<String>> {
    let read = || -> std::io::Result<Vec<_>> {
        fs::read_dir(folder)?
            .map(|entry| Ok(entry?.file_name()))
            .collect()
    };
    let found = match read() {
        Ok(found) => found,
        Err(error) => return failed(folder.display(), error),
    };
    let mut names = Vec::with_capacity(found.len());
    for name in found {
        match name.into_string() {
            Ok(name) if name.starts_with('.') => {}
            Ok(name) => names.push(name),
            Err(name) => return failed(folder.display(), format_args!("{name:?} is not UTF-8")),
        }
    }
    names.sort();
    Ok(names)
}

/// What lies at `path` itself, if anything. A link is refused, wherever it
/// leads: it could ship what its folder does not hold.
fn kind(path: &Path) -> Result<Option<fs::FileType>> {
    match fs::symlink_metadata(path) {
        Ok(found) if found.is_symlink() => failed(
            path.display(),
            "it is a symbolic link: put the file itself there",
        ),
        Ok(found) => Ok(Some(found.file_type())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => failed(path.display(), error),
    }
}

fn is_folder(path: &Path) -> Result<bool> {
    Ok(kind(path)?.is_some_and(|kind| kind.is_dir()))
}
