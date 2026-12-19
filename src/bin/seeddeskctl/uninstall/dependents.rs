//! Read-only systemd, display-manager, and session-configuration syntax helpers
//! used by account-side advisory discovery.
use super::{Root, CONFIG_LIMIT, SOCKET};
use anyhow::{ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

pub(super) const UNIT_DIRECTORIES: &[&str] = &[
    "/etc/systemd/system",
    "/run/systemd/system",
    "/usr/lib/systemd/system",
    "/usr/local/lib/systemd/system",
    "/lib/systemd/system",
    "/run/systemd/generator",
    "/run/systemd/generator.early",
    "/run/systemd/generator.late",
    "/run/systemd/transient",
];

pub(super) fn unit_reference(text: &str) -> bool {
    text.split(|ch: char| !(ch.is_ascii_alphanumeric() || "@_.:-%\\".contains(ch)))
        .any(|word| {
            word == SOCKET
                || ((word.starts_with("seeddesk-launcher@") || word.starts_with("seeddesk-login@"))
                    && word.ends_with(".service"))
        })
}

pub(super) fn own_unit(unit: &str) -> bool {
    matches!(
        unit,
        SOCKET
            | "seeddesk-launcher@.service"
            | "seeddesk.service"
            | "seeddesk-login.service"
            | "seeddesk-background-work.service"
            | "seeddesk-restart.service"
    ) || ((unit.starts_with("seeddesk-launcher@") || unit.starts_with("seeddesk-login@"))
        && unit.ends_with(".service"))
}

fn utf8(bytes: Option<Vec<u8>>, absolute: &str) -> Result<Option<String>> {
    bytes
        .map(|bytes| {
            String::from_utf8(bytes)
                .map_err(|_| anyhow::anyhow!("{absolute} is not readable UTF-8 text"))
        })
        .transpose()
}

// Resolve manually instead of canonicalize/open so links cannot escape no-follow/root fences.
pub(super) fn unit_path(root: &Root<'_>, path: &Path) -> Result<String> {
    let mut normalized = PathBuf::from("/");
    for part in path.components() {
        match part {
            Component::RootDir | Component::CurDir => {}
            Component::Normal(name) => normalized.push(name),
            Component::ParentDir => {
                // Do not erase a directory symlink with lexical "..": the
                // actual target may escape even if the normalized path does not.
                if root
                    .directory(
                        normalized
                            .to_str()
                            .context("unit link target is not UTF-8")?,
                    )?
                    .is_none()
                {
                    return normalized
                        .to_str()
                        .map(str::to_owned)
                        .context("unit link target is not UTF-8");
                }
                normalized.pop();
            }
            _ => anyhow::bail!("invalid unit link target"),
        }
    }
    // Distribution unit links still name /lib on merged-/usr hosts. Accept
    // only this exact root-owned compatibility link, never arbitrary parents.
    if normalized.starts_with("/lib/systemd/system") {
        match fs::symlink_metadata(root.at("/lib")?) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                ensure!(
                    (root.owner)(metadata.uid()),
                    "/lib is not a root-owned compatibility link"
                );
                let target = match fs::read_link(root.at("/lib")?) {
                    Ok(target) => target,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        return Ok(normalized
                            .to_str()
                            .context("unit path is not UTF-8")?
                            .to_owned())
                    }
                    Err(error) => {
                        return Err(error).context("read the system unit compatibility link")
                    }
                };
                ensure!(
                    matches!(target.to_str(), Some("usr/lib" | "/usr/lib")),
                    "/lib does not name the system unit directory"
                );
                normalized = Path::new("/usr/lib").join(normalized.strip_prefix("/lib")?);
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).context("inspect the system unit compatibility directory")
            }
        }
    }
    normalized
        .to_str()
        .map(str::to_owned)
        .context("unit link target is not UTF-8")
}

pub(super) enum UnitConfig {
    Text(String),
    LauncherAlias(#[allow(dead_code)] String),
}

#[cfg(test)]
pub(super) fn unit_text(root: &Root<'_>, absolute: &str) -> Result<Option<UnitConfig>> {
    unit_text_guarded(root, absolute, &mut |_| Ok(()))
}

pub(super) fn unit_text_guarded(
    root: &Root<'_>,
    absolute: &str,
    inspect: &mut impl FnMut(&Path) -> Result<()>,
) -> Result<Option<UnitConfig>> {
    inspect(Path::new(absolute))?;
    let mut path = unit_path(root, Path::new(absolute))?;
    let mut visited = BTreeSet::new();
    loop {
        // Check raw targets before normalization can inspect parents, and the
        // resolved path before access: merged-/usr can add a component.
        inspect(Path::new(&path))?;
        // A mask is not a unit file and has no configuration to inspect.
        if path == "/dev/null" {
            return Ok(None);
        }
        ensure!(
            UNIT_DIRECTORIES
                .iter()
                .any(|dir| Path::new(&path).starts_with(dir)),
            "unit link leaves the systemd unit directories; it could hide a launcher reference"
        );
        ensure!(
            visited.len() < 40 && visited.insert(path.clone()),
            "unit link is cyclic or exceeds the inspection limit"
        );
        if !root.fence(&path)? {
            return Ok(None);
        }
        let metadata = match fs::symlink_metadata(root.at(&path)?) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("inspect a possible launcher consumer"),
        };
        if path != absolute
            && Path::new(&path)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(own_unit)
        {
            return Ok(Some(UnitConfig::LauncherAlias(path)));
        }
        if !metadata.file_type().is_symlink() {
            return Ok(
                utf8(root.read_regular(&path, CONFIG_LIMIT, true)?, &path)?.map(UnitConfig::Text)
            );
        }
        ensure!(
            (root.owner)(metadata.uid()),
            "unit link is not root-owned; it could hide a launcher reference"
        );
        let target = match fs::read_link(root.at(&path)?) {
            Ok(target) => target,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("read a possible launcher alias"),
        };
        let target = if target.is_absolute() {
            target
        } else {
            Path::new(&path).parent().unwrap().join(target)
        };
        inspect(&target)?;
        path = unit_path(root, &target)?;
    }
}

pub(super) fn seeddesk_session(value: &str) -> bool {
    value.eq_ignore_ascii_case("seeddesk")
        || value.eq_ignore_ascii_case("seeddesk.desktop")
        || (Path::new(value).is_absolute()
            && Path::new(value)
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("seeddesk.desktop")))
        || value.contains(concat!(
            seeddesk::seeddesk_location!(SESSION_PROGRAM_DIRECTORY),
            "/"
        ))
}

pub(super) fn uncommented(contents: &str) -> String {
    contents
        .lines()
        .filter(|line| !matches!(line.trim().chars().next(), Some('#' | ';')))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn sddm_values(contents: &str, wanted_section: &str) -> BTreeMap<String, String> {
    let mut section = "";
    let mut values = BTreeMap::new();
    for line in contents.lines() {
        // SDDM's ConfigReader strips inline # comments, uses exact key/section
        // names and overwrites earlier values, including an empty string.
        let line = line.split('#').next().unwrap_or("").trim();
        if let Some((key, value)) = line.split_once('=') {
            if section == wanted_section {
                values.insert(key.trim().to_owned(), value.trim().to_owned());
            }
        } else if let Some(name) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = name;
        }
    }
    values
}
