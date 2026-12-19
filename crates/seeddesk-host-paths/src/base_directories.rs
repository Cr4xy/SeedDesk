//! Session XDG base directories via Home: absolute env values win while empty or relative values
//! are ignored in favor of defaults under HOME.
//! Fixed desktop records retain their own locations rather than these bases.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Home {
    /// `$XDG_STATE_HOME`: what a program needs to carry on where it left off —
    /// a stopwatch's clock, a list of feeds, a measurement — and that is not
    /// worth backing up the way a document is.
    State,
    /// `$XDG_DATA_HOME`: what a person made and would miss — sheets, lists,
    /// notes, a password store.
    Data,
    Cache,
    Config,
}

impl Home {
    #[must_use]
    pub const fn variable(self) -> &'static str {
        match self {
            Self::State => "XDG_STATE_HOME",
            Self::Data => "XDG_DATA_HOME",
            Self::Cache => "XDG_CACHE_HOME",
            Self::Config => "XDG_CONFIG_HOME",
        }
    }

    #[must_use]
    pub const fn default_below_home(self) -> &'static str {
        match self {
            Self::State => ".local/state",
            Self::Data => ".local/share",
            Self::Cache => ".cache",
            Self::Config => ".config",
        }
    }

    /// Pure XDG base-dir resolution from explicit configured and home inputs (falling back to
    /// default_below_home, or None if neither is usable) so callers and tests avoid mutating
    /// process env.
    #[must_use]
    pub fn resolve(self, configured: Option<OsString>, home: Option<&Path>) -> Option<PathBuf> {
        configured
            .map(PathBuf::from)
            .filter(|directory| directory.is_absolute())
            .or_else(|| {
                home.filter(|home| home.is_absolute())
                    .map(|home| home.join(self.default_below_home()))
            })
    }

    /// Resolves from the env var or defaults under the caller-supplied home, for callers with a
    /// fallback root (e.g. /) that must not fail when HOME is unset.
    #[must_use]
    pub fn below(self, home: &Path) -> PathBuf {
        self.resolve(std::env::var_os(self.variable()), None)
            .unwrap_or_else(|| home.join(self.default_below_home()))
    }

    #[must_use]
    pub fn of_session(self) -> Option<PathBuf> {
        self.resolve(
            std::env::var_os(self.variable()),
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|home| home.is_absolute())
                .as_deref(),
        )
    }

    #[must_use]
    pub fn app_directory(self, name: &str) -> Option<PathBuf> {
        self.of_session().map(|directory| directory.join(name))
    }
}

/// Parses a key from xdg user-dirs.dirs without executing shell syntax: accepts only quoted
/// $HOME-relative or absolute paths, returning None for anything else.
pub fn user_dir_in(home: &Path, document: &str, key: &str) -> Option<PathBuf> {
    for line in document.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        if name.trim() != key {
            continue;
        }
        let value = value.trim().trim_matches('"');
        if let Some(relative) = value.strip_prefix("$HOME/") {
            return Some(home.join(relative));
        }
        if value.starts_with('/') {
            return Some(PathBuf::from(value));
        }
        return None;
    }
    None
}
