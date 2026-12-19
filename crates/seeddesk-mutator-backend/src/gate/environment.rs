//! Sanitized build environments and provider-state masking.

use anyhow::{bail, Context, Result};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{self},
    io::{self},
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    process::Command,
};

pub const BUILD_BROKER_ENV_ALLOWLIST: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "PATH",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "CARGO_TERM_COLOR",
    "RUST_BACKTRACE",
    "TERM",
    "NO_COLOR",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderStatePlace {
    pub path: PathBuf,
    pub variable: Option<&'static str>,
    /// The person's sign-in or conversations lie here. Antigravity's
    /// configuration folder holds neither: SeedDesk finds the sign-in in the
    /// keyring or below the application data (`accounts/gemini_keyring.rs`).
    pub refused_to_chats: bool,
}

/// Empty env vars (except XDG_CONFIG_HOME) yield empty-path entries so builds refuse them and chats
/// skip them.
pub fn provider_state_places(
    home: &Path,
    variable: impl Fn(&str) -> Option<OsString>,
) -> Vec<ProviderStatePlace> {
    let mut places = Vec::new();
    for provider in crate::AccountProvider::ALL {
        match provider {
            crate::AccountProvider::Codex => {
                places.push(ProviderStatePlace {
                    path: home.join(".codex"),
                    variable: None,
                    refused_to_chats: true,
                });
                if let Some(value) = variable("CODEX_HOME") {
                    places.push(ProviderStatePlace {
                        path: PathBuf::from(value),
                        variable: Some("CODEX_HOME"),
                        refused_to_chats: true,
                    });
                }
            }
            crate::AccountProvider::Claude => {
                for name in [".claude", ".claude.json"] {
                    places.push(ProviderStatePlace {
                        path: home.join(name),
                        variable: None,
                        refused_to_chats: true,
                    });
                }
                if let Some(value) = variable("CLAUDE_CONFIG_DIR") {
                    places.push(ProviderStatePlace {
                        path: PathBuf::from(value),
                        variable: Some("CLAUDE_CONFIG_DIR"),
                        refused_to_chats: true,
                    });
                }
            }
            crate::AccountProvider::Gemini => {
                places.push(ProviderStatePlace {
                    path: home.join(".gemini"),
                    variable: None,
                    refused_to_chats: true,
                });
                for name in ["ANTIGRAVITY_GEMINI_DIR", "ANTIGRAVITY_APP_DATA_DIR"] {
                    if let Some(value) = variable(name) {
                        places.push(ProviderStatePlace {
                            path: PathBuf::from(value),
                            variable: Some(name),
                            refused_to_chats: true,
                        });
                    }
                }
                places.push(ProviderStatePlace {
                    path: home.join(".config/antigravity"),
                    variable: None,
                    refused_to_chats: false,
                });
                if let Some(value) = variable("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
                    places.push(ProviderStatePlace {
                        path: PathBuf::from(value).join("antigravity"),
                        variable: Some("XDG_CONFIG_HOME"),
                        refused_to_chats: false,
                    });
                }
            }
        }
    }
    places
}

pub fn configure_brokered_build_environment(
    command: &mut Command,
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) {
    let inherited = inherited.into_iter().collect::<BTreeMap<_, _>>();
    command.env_clear();
    for &name in BUILD_BROKER_ENV_ALLOWLIST {
        if let Some(value) = inherited.get(OsStr::new(name)) {
            command.env(name, value);
        }
    }
    // These paths exist inside the broker's private mounts regardless of the
    // Mutator's launch environment. Never inherit a host temporary directory.
    command
        .env("TMPDIR", "/tmp")
        .env("TMP", "/tmp")
        .env("TEMP", "/tmp");
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderStateKind {
    Directory,
    File,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderStateMask {
    pub path: PathBuf,
    pub kind: ProviderStateKind,
}

pub fn brokered_build_provider_state_masks() -> Result<Vec<ProviderStateMask>> {
    let environment = std::env::vars_os().collect::<BTreeMap<_, _>>();
    provider_state_masks_from_environment(&environment)
}

pub fn provider_state_masks_from_environment(
    environment: &BTreeMap<OsString, OsString>,
) -> Result<Vec<ProviderStateMask>> {
    let home = environment
        .get(OsStr::new("HOME"))
        .map(|value| PathBuf::from(value.as_os_str()))
        .context("HOME is required to mask provider state from brokered builds")?;
    if !home.is_absolute() || home == Path::new("/") {
        bail!("HOME must be an absolute non-root path for brokered builds");
    }
    let canonical_home = fs::canonicalize(&home)
        .with_context(|| format!("resolve brokered-build HOME {}", home.display()))?;
    if canonical_home == Path::new("/") {
        bail!("HOME must not resolve to the filesystem root for brokered builds");
    }

    let mut candidates = Vec::new();
    for place in provider_state_places(&home, |name| environment.get(OsStr::new(name)).cloned()) {
        if let Some(name) = place.variable {
            if !place.path.is_absolute() || place.path == Path::new("/") || place.path == home {
                if name == "XDG_CONFIG_HOME" {
                    bail!("XDG_CONFIG_HOME must resolve to an absolute provider-specific path");
                }
                bail!("{name} must be an absolute provider-specific path");
            }
        }
        candidates.push(place.path);
    }

    let mut masks = BTreeMap::new();
    for candidate in candidates {
        let candidate_metadata = match fs::symlink_metadata(&candidate) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("inspect provider state candidate {}", candidate.display())
                });
            }
        };
        if candidate_metadata.file_type().is_symlink() {
            bail!(
                "provider state path {} must not be a final symlink",
                candidate.display()
            );
        }
        let path = fs::canonicalize(&candidate)
            .with_context(|| format!("resolve provider state path {}", candidate.display()))?;
        if path == Path::new("/") || path == canonical_home {
            bail!(
                "provider state path {} is too broad to mask safely",
                path.display()
            );
        }
        let metadata = fs::metadata(&path)
            .with_context(|| format!("inspect provider state path {}", path.display()))?;
        let kind = if metadata.is_dir() {
            ProviderStateKind::Directory
        } else if metadata.is_file() {
            ProviderStateKind::File
        } else if metadata_is_dev_null(&metadata) {
            // Reapply the read-only /dev/null bind even when an enclosing
            // Mutator build sandbox has already masked this file.
            ProviderStateKind::File
        } else {
            bail!(
                "provider state path {} is neither a file nor a directory",
                path.display()
            );
        };
        masks.insert(path.clone(), ProviderStateMask { path, kind });
    }

    let directory_paths = masks
        .values()
        .filter(|mask| mask.kind == ProviderStateKind::Directory)
        .map(|mask| mask.path.clone())
        .collect::<Vec<_>>();
    Ok(masks
        .into_values()
        .filter(|mask| {
            !directory_paths
                .iter()
                .any(|directory| directory != &mask.path && mask.path.starts_with(directory))
        })
        .collect())
}

pub fn metadata_is_dev_null(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_char_device()
        && fs::metadata("/dev/null").is_ok_and(|null| {
            null.file_type().is_char_device()
                && metadata.dev() == null.dev()
                && metadata.ino() == null.ino()
        })
}

pub fn append_provider_state_masks(command: &mut Command, masks: &[ProviderStateMask]) {
    for mask in masks {
        match mask.kind {
            ProviderStateKind::Directory => {
                command
                    .arg("--tmpfs")
                    .arg(&mask.path)
                    .arg("--remount-ro")
                    .arg(&mask.path);
            }
            ProviderStateKind::File => {
                command.arg("--ro-bind").arg("/dev/null").arg(&mask.path);
            }
        }
    }
}

/// Read-only bind for the desktop performance record so chats can diagnose slowness; must be bound
/// after all sandbox masks and require a real non-symlink directory so a replaced path cannot
/// redirect reads.
pub fn performance_record_binding(directory: &Path) -> Option<&Path> {
    fs::symlink_metadata(directory)
        .is_ok_and(|metadata| !metadata.file_type().is_symlink() && metadata.is_dir())
        .then_some(directory)
}
