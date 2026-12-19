//! Manifest-based discovery shared by repository installers and tooling.
//!
//! Paths in this API are relative to a repository, or to one package. A
//! `Source` can read an immutable committed Git tree instead of live files.

use crate::capabilities::ThemePermissions;
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub const APP_MANIFEST: &str = "seeddesk-app.toml";
pub const ASSET_MANIFEST: &str = "seeddesk-asset.toml";
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
pub const MAX_THEME_BYTES: usize = 512 * 1024;
pub const MAX_PACKAGES: usize = 4096;
pub const MAX_PROBLEM_BYTES: usize = 1024;

/// Avoid toml::de::Error Display because it quotes untrusted manifest lines; callers must still
/// escape quoted key names in the message.
pub(crate) fn manifest_parse_problem(
    manifest: &str,
    written: &str,
    error: &toml::de::Error,
) -> String {
    let message = crate::bounded_text(error.message(), 200);
    let position = error
        .span()
        .and_then(|span| written.get(..span.start))
        .map(|before| {
            let line = before.matches('\n').count() + 1;
            let column = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
            (line, column)
        });
    let text = match position {
        Some((line, column)) => {
            format!("The {manifest} is invalid at line {line}, column {column}: {message}")
        }
        None => format!("The {manifest} is invalid: {message}"),
    };
    crate::bounded_text(&text, MAX_PROBLEM_BYTES)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetKind {
    Application,
    Theme,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    pub id: String,
    pub kind: AssetKind,
    /// Repository-relative top-level directory.
    pub directory: PathBuf,
    /// Package-relative theme file, or the app manifest for an application.
    pub file: PathBuf,
    /// Requested by this theme alone. Always empty for an application.
    pub theme_permissions: ThemePermissions,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageProblem {
    pub directory: PathBuf,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Discovery {
    pub packages: Vec<Package>,
    pub problems: Vec<PackageProblem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Directory,
    File,
    Other,
}

/// Operational failures can clear without changing committed package data.
/// Refusals describe definite source constraints and may remain cached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceError {
    Operational(String),
    Refused(String),
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Operational(message) | Self::Refused(message) => formatter.write_str(message),
        }
    }
}

impl From<&str> for SourceError {
    fn from(message: &str) -> Self {
        Self::Refused(message.to_owned())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DetailedDiscovery {
    pub discovery: Discovery,
    /// Packages omitted because a source operation failed, rather than
    /// definitively refusing their contents.
    pub retryable: BTreeSet<PathBuf>,
}

/// All methods address repository-relative paths. Implementations must bound
/// reads before allocation, and must never follow a symlink as a regular file.
pub trait Source {
    fn directories(&self) -> Result<Vec<String>, String>;
    fn kind(&self, path: &Path) -> Result<Option<EntryKind>, String>;
    fn read(&self, path: &Path, limit: usize) -> Result<Vec<u8>, String>;

    /// Legacy implementations conservatively retry their unclassified errors.
    fn kind_classified(&self, path: &Path) -> Result<Option<EntryKind>, SourceError> {
        self.kind(path).map_err(SourceError::Operational)
    }

    fn read_classified(&self, path: &Path, limit: usize) -> Result<Vec<u8>, SourceError> {
        self.read(path, limit).map_err(SourceError::Operational)
    }
}

pub use seeddesk_asset_approvals::theme_permissions::valid_theme_id;

/// Normalized portable path inside a package, without empty, dot, parent or
/// platform-specific components.
pub fn valid_file(file: &str) -> bool {
    !file.is_empty()
        && file.len() <= 1024
        && !file.contains(['\\', ':', '\0'])
        && file
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    kind: String,
    file: String,
    #[serde(default)]
    permissions: ThemePermissions,
}

pub fn parse_manifest(id: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    parse_theme_manifest(id, bytes).map(|manifest| manifest.file.into())
}

fn parse_theme_manifest(id: &str, bytes: &[u8]) -> Result<Manifest, String> {
    if !valid_theme_id(id) {
        return Err("The theme package identifier is not valid.".into());
    }
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err("The asset manifest exceeds 64 KiB.".into());
    }
    let written =
        std::str::from_utf8(bytes).map_err(|_| "The asset manifest is not UTF-8.".to_owned())?;
    let manifest: Manifest = toml::from_str(written)
        .map_err(|error| manifest_parse_problem("asset manifest", written, &error))?;
    if manifest.schema != 1 {
        return Err(format!(
            "Asset manifest format {} is unsupported.",
            manifest.schema
        ));
    }
    if manifest.kind != "theme" {
        return Err(format!(
            "Asset kind {:?} is unsupported.",
            crate::bounded_text(&manifest.kind, 128)
        ));
    }
    if !valid_file(&manifest.file) {
        return Err(
            "The declared theme file must be a normalized relative path inside its package.".into(),
        );
    }
    Ok(manifest)
}

pub fn discover(root: &Path) -> Result<Discovery, String> {
    discover_source(&Files(root))
}

pub fn discover_source(source: &impl Source) -> Result<Discovery, String> {
    discover_source_detailed(source).map(|found| found.discovery)
}

pub fn discover_source_detailed(source: &impl Source) -> Result<DetailedDiscovery, String> {
    let mut directories = source.directories()?;
    if directories.len() > MAX_PACKAGES {
        return Err("The repository has more than 4096 top-level directories.".into());
    }
    directories.sort();
    directories.dedup();
    let mut found = Discovery::default();
    let mut retryable = BTreeSet::new();
    for id in directories.into_iter().filter(|id| !id.starts_with('.')) {
        let directory = PathBuf::from(&id);
        let package = || -> Result<Option<Package>, SourceError> {
            // Source implementations return top-level names, never arbitrary paths.
            if id.is_empty() || id.contains(['/', '\\', '\0']) || id == "." || id == ".." {
                return Err("The package directory name is invalid.".into());
            }
            let app = source.kind_classified(&directory.join(APP_MANIFEST))?;
            let asset = source.kind_classified(&directory.join(ASSET_MANIFEST))?;
            if app.is_some() && asset.is_some() {
                return Err("A package cannot declare both an app and an asset manifest.".into());
            }
            if let Some(kind) = asset {
                if kind != EntryKind::File {
                    return Err("The asset manifest must be a regular file.".into());
                }
                let manifest = parse_theme_manifest(
                    &id,
                    &source.read_classified(&directory.join(ASSET_MANIFEST), MAX_MANIFEST_BYTES)?,
                )
                .map_err(SourceError::Refused)?;
                let file = PathBuf::from(manifest.file);
                let mut path = directory.clone();
                let components = file.components().collect::<Vec<_>>();
                for (index, part) in components.iter().enumerate() {
                    path.push(part);
                    let expected = if index + 1 == components.len() {
                        EntryKind::File
                    } else {
                        EntryKind::Directory
                    };
                    if source.kind_classified(&path)? != Some(expected) {
                        return Err("The declared theme file must be regular, with no symlink or missing path component.".into());
                    }
                }
                Ok(Some(Package {
                    id: id.clone(),
                    kind: AssetKind::Theme,
                    directory: directory.clone(),
                    file,
                    theme_permissions: manifest.permissions,
                }))
            } else if let Some(kind) = app {
                if kind != EntryKind::File {
                    return Err("The app manifest must be a regular file.".into());
                }
                Ok(Some(Package {
                    id: id.clone(),
                    kind: AssetKind::Application,
                    directory: directory.clone(),
                    file: APP_MANIFEST.into(),
                    theme_permissions: ThemePermissions::default(),
                }))
            } else {
                Ok(None)
            }
        };
        match package() {
            Ok(Some(package)) => found.packages.push(package),
            Ok(None) => {}
            Err(error) => {
                if matches!(error, SourceError::Operational(_)) {
                    retryable.insert(directory.clone());
                }
                found.problems.push(PackageProblem {
                    directory,
                    message: crate::bounded_text(&error.to_string(), MAX_PROBLEM_BYTES),
                });
            }
        }
    }
    Ok(DetailedDiscovery {
        discovery: found,
        retryable,
    })
}

struct Files<'a>(&'a Path);
impl Source for Files<'_> {
    fn directories(&self) -> Result<Vec<String>, String> {
        let mut names = Vec::new();
        for entry in fs::read_dir(self.0).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            if entry.file_type().map_err(|e| e.to_string())?.is_dir() {
                names.push(
                    entry
                        .file_name()
                        .into_string()
                        .map_err(|_| "A repository directory is not UTF-8.".to_owned())?,
                );
                if names.len() > MAX_PACKAGES {
                    return Err("The repository has more than 4096 top-level directories.".into());
                }
            }
        }
        Ok(names)
    }
    fn kind(&self, path: &Path) -> Result<Option<EntryKind>, String> {
        match fs::symlink_metadata(self.0.join(path)) {
            Ok(m) => Ok(Some(if m.is_file() {
                EntryKind::File
            } else if m.is_dir() {
                EntryKind::Directory
            } else {
                EntryKind::Other
            })),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
    fn read(&self, path: &Path, limit: usize) -> Result<Vec<u8>, String> {
        self.read_classified(path, limit)
            .map_err(|error| error.to_string())
    }
    fn read_classified(&self, path: &Path, limit: usize) -> Result<Vec<u8>, SourceError> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.0.join(path))
            .map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ELOOP)
                {
                    SourceError::Refused(e.to_string())
                } else {
                    SourceError::Operational(e.to_string())
                }
            })?;
        let metadata = file
            .metadata()
            .map_err(|e| SourceError::Operational(e.to_string()))?;
        if !metadata.is_file() || metadata.len() > limit as u64 {
            return Err("The package file is not regular or exceeds its size limit.".into());
        }
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| SourceError::Operational(e.to_string()))?;
        if bytes.len() > limit {
            return Err("The package file exceeds its size limit.".into());
        }
        Ok(bytes)
    }
}

#[cfg(test)]
#[path = "assets_tests.rs"]
mod tests;
