//! Association I/O for already selected application handlers; no launch policy.
pub use seeddesk_core::associations;
use std::path::{Path, PathBuf};

/// Never call in dispatch (blocks on XDG/filesystem I/O).
pub fn association_sources() -> Result<Vec<associations::Source>, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|home| home.is_absolute())
        .ok_or_else(|| "This session names no home directory.".to_owned())?;
    association_sources_at(&home)
}

pub fn association_sources_at(home: &Path) -> Result<Vec<associations::Source>, String> {
    if !home.is_absolute() {
        return Err("This session names no valid home directory.".to_owned());
    }
    let base = |variable: &str, fallback: &str| {
        std::env::var_os(variable)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(fallback))
    };
    let dirs = |variable: &str, fallback: &str| {
        let value = std::env::var(variable).unwrap_or_default();
        let value = if value.trim().is_empty() {
            fallback
        } else {
            value.as_str()
        };
        value
            .split(':')
            .filter(|path| Path::new(path).is_absolute())
            .map(PathBuf::from)
            .collect::<Vec<_>>()
    };
    let desktops = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .map(str::trim)
        .filter(|desktop| {
            !desktop.is_empty()
                && desktop
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>();
    Ok(associations::chain_for(
        &base("XDG_CONFIG_HOME", ".config"),
        &base("XDG_DATA_HOME", ".local/share"),
        &dirs("XDG_CONFIG_DIRS", "/etc/xdg"),
        &dirs("XDG_DATA_DIRS", "/usr/local/share:/usr/share"),
        &desktops,
    ))
}

/// Persist an already-validated handler after a successful handoff. No launch.
pub fn save_default(types: &[String], id: &str) -> Result<(), String> {
    let sources = association_sources()?;
    let path = sources
        .iter()
        .find(|source| source.scope == associations::Scope::User)
        .map(|source| source.path.clone())
        .ok_or_else(|| "Your application settings could not be found.".to_owned())?;
    associations::set_default_in(&sources, &path, types, id)
}
