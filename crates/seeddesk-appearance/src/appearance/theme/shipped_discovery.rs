//! Discovers built-in themes and packaged sidecar files under a `themes/` directory.
//!
//! Shared between `crates/seeddesk-appearance/build.rs` and architecture/drop-in tests so tests
//! exercise the exact directory-scanning rules used at build time. Keep this module pure `std`
//! with no external dependencies so `build.rs` compiles it directly via `#[path = "..."]`.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const ORIGINAL: &str = "original";
/// The files beside the themes that are JSON without being a theme: the jobs each file affects,
/// and the name kept for an order.
const NOT_THEMES: [&str; 2] = ["tjm", "order"];
/// The Rust source of a theme's WebAssembly module, which `seeddesk-theme-wasm` compiles for the
/// renderer. The bundle holds the module, never its source.
const MODULE_SOURCE: &str = "wasm-src";

/// One theme discovered under a `themes/` directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredTheme {
    pub name: String,
    pub file: PathBuf,
    pub text: String,
}

/// Complete discovery result for a `themes/` directory: Original first, the remaining themes
/// sorted by name, auto-discovered sidecar files per packaged theme, and every watched input path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredThemes {
    pub themes: Vec<DiscoveredTheme>,
    pub bundle_files: BTreeMap<String, BTreeMap<String, Vec<u8>>>,
    pub rerun_paths: Vec<PathBuf>,
}

/// What lies at `path` itself. A link is refused: it could ship a file this directory lacks.
fn kind(path: &Path) -> Result<Option<fs::FileType>, String> {
    let kind = match fs::symlink_metadata(path) {
        Ok(found) => found.file_type(),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("read {}: {error}", path.display())),
    };
    if kind.is_symlink() {
        return Err(format!(
            "{} is a symbolic link: put the file itself there",
            path.display()
        ));
    }
    Ok(Some(kind))
}

/// The rule `theme::is_file_name` holds a theme's name to.
fn is_theme_name(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|first: char| first.is_ascii_lowercase())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Recursively collects regular, non-dot, non-symlink, non-mapping sidecar files inside a
/// packaged theme directory `themes/<name>/` (excluding top-level `theme.json` and
/// [`MODULE_SOURCE`]).
fn collect_bundle_files(
    root: &Path,
    prefix: &str,
    out: &mut BTreeMap<String, Vec<u8>>,
    rerun_paths: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let dir = if prefix.is_empty() {
        root.to_path_buf()
    } else {
        root.join(prefix)
    };
    rerun_paths.push(dir.clone());
    let mut entries = Vec::new();
    for entry in fs::read_dir(&dir).map_err(|error| format!("read {}: {error}", dir.display()))? {
        let name = entry
            .map_err(|error| format!("read an entry of {}: {error}", dir.display()))?
            .file_name()
            .into_string()
            .map_err(|name| format!("a name in {} is not UTF-8: {name:?}", dir.display()))?;
        if !name.starts_with('.') {
            entries.push(name);
        }
    }
    entries.sort();

    for entry in entries {
        if entry.strip_suffix(".json") == Some(NOT_THEMES[0])
            || (prefix.is_empty() && entry == "theme.json")
        {
            continue;
        }
        let rel = if prefix.is_empty() {
            entry
        } else {
            format!("{prefix}/{entry}")
        };
        let path = root.join(&rel);
        let Some(ft) = kind(&path)? else {
            continue;
        };
        if ft.is_dir() {
            if rel != MODULE_SOURCE {
                collect_bundle_files(root, &rel, out, rerun_paths)?;
            }
        } else if ft.is_file() {
            rerun_paths.push(path.clone());
            let bytes =
                fs::read(&path).map_err(|error| format!("read {}: {error}", path.display()))?;
            out.insert(rel, bytes);
        }
    }
    Ok(())
}

/// Scans `themes_dir` for flat `<name>.json` and packaged `<name>/theme.json` themes and their
/// sidecar bundle files.
pub fn scan_themes_dir(themes_dir: &Path) -> Result<DiscoveredThemes, String> {
    let mut rerun_paths = vec![themes_dir.to_path_buf()];
    let mut entries = Vec::new();
    for entry in fs::read_dir(themes_dir)
        .map_err(|error| format!("read {}: {error}", themes_dir.display()))?
    {
        let name = entry
            .map_err(|error| format!("read an entry of {}: {error}", themes_dir.display()))?
            .file_name()
            .into_string()
            .map_err(|name| format!("a name in {} is not UTF-8: {name:?}", themes_dir.display()))?;
        if !name.starts_with('.') {
            entries.push(name);
        }
    }
    entries.sort();

    let mut themes: BTreeMap<String, (PathBuf, String)> = BTreeMap::new();
    let mut bundle_files: BTreeMap<String, BTreeMap<String, Vec<u8>>> = BTreeMap::new();
    for entry in &entries {
        let path = themes_dir.join(entry);
        let (name, file, is_package) = if kind(&path)?.is_some_and(|ft| ft.is_dir()) {
            rerun_paths.push(path.clone());
            let file = path.join("theme.json");
            if kind(&file)?.is_none() {
                continue;
            }
            (entry.as_str(), file, true)
        } else {
            match entry.strip_suffix(".json") {
                Some(name) if !NOT_THEMES.contains(&name) => (name, path.clone(), false),
                _ => continue,
            }
        };
        if !is_theme_name(name) {
            return Err(format!(
                "{} does not name a theme: use at most 64 lowercase letters, digits and dashes, \
                 starting with a letter",
                file.display()
            ));
        }
        rerun_paths.push(file.clone());
        let text = fs::read_to_string(&file)
            .map_err(|error| format!("read {}: {error}", file.display()))?;
        if let Some((other, _)) = themes.insert(name.to_owned(), (file.clone(), text)) {
            return Err(format!(
                "the theme {name} ships twice, as {} and {}: keep one of them",
                other.display(),
                file.display()
            ));
        }
        if is_package {
            let mut files = BTreeMap::new();
            collect_bundle_files(&path, "", &mut files, &mut rerun_paths)?;
            if !files.is_empty() {
                bundle_files.insert(name.to_owned(), files);
            }
        }
    }
    let original = themes.remove_entry(ORIGINAL).ok_or_else(|| {
        format!(
            "{} holds no original theme, which every build falls back to",
            themes_dir.display()
        )
    })?;

    let ordered = std::iter::once(original)
        .chain(themes)
        .map(|(name, (file, text))| DiscoveredTheme { name, file, text })
        .collect();

    Ok(DiscoveredThemes {
        themes: ordered,
        bundle_files,
        rerun_paths,
    })
}
