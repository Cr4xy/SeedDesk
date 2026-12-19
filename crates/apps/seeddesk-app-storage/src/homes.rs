//! The session base directories, shared with the desktop workers.
pub use crate::base_directories::Home;
use std::path::{Path, PathBuf};

pub fn session_home() -> Option<PathBuf> {
    home_named(std::env::var_os("HOME"))
}

pub fn home_named(value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|path| path.is_absolute())
}

/// A browser starts at the filesystem root when no session home is named.
pub fn home() -> PathBuf {
    session_home().unwrap_or_else(|| PathBuf::from("/"))
}

/// One well-known directory as this machine names it — `XDG_DOWNLOAD_DIR` is
/// where a person's downloads go — or `fallback` under home when the machine
/// names none, or names home itself.
pub fn user_directory(home: &Path, key: &str, fallback: &str) -> PathBuf {
    user_directory_in(home, &user_dirs_document(home), key, fallback)
}

pub fn user_directory_in(home: &Path, document: &str, key: &str, fallback: &str) -> PathBuf {
    crate::base_directories::user_dir_in(home, document, key)
        .filter(|path| path != home)
        .unwrap_or_else(|| home.join(fallback))
}

/// The `user-dirs.dirs` document this session's directories are named in,
/// which lives in its configuration home: `$XDG_CONFIG_HOME`, or `.config`
/// under home when the session names none. A missing one names nothing.
pub fn user_dirs_document(home: &Path) -> String {
    std::fs::read_to_string(user_dirs_path(home)).unwrap_or_default()
}

/// Where that document is. Working this out reads the environment only.
pub fn user_dirs_path(home: &Path) -> PathBuf {
    Home::Config.below(home).join("user-dirs.dirs")
}

#[cfg(test)]
mod tests {
    use super::Home;
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    const EVERY: [Home; 4] = [Home::State, Home::Data, Home::Cache, Home::Config];

    #[test]
    fn a_directory_the_session_names_is_the_directory() {
        for home in EVERY {
            assert_eq!(
                home.resolve(
                    Some(OsString::from("/srv/elsewhere")),
                    Some(Path::new("/home/somebody"))
                ),
                Some(PathBuf::from("/srv/elsewhere")),
                "{home:?}"
            );
            assert_eq!(
                home.resolve(Some(OsString::from("/srv/elsewhere")), None),
                Some(PathBuf::from("/srv/elsewhere")),
                "{home:?} needs no home when it is named"
            );
        }
    }

    #[test]
    fn a_session_that_names_none_has_it_at_its_default_below_home() {
        let home = Some(Path::new("/home/somebody"));
        for (kind, expected) in [
            (Home::State, "/home/somebody/.local/state"),
            (Home::Data, "/home/somebody/.local/share"),
            (Home::Cache, "/home/somebody/.cache"),
            (Home::Config, "/home/somebody/.config"),
        ] {
            assert_eq!(kind.resolve(None, home), Some(PathBuf::from(expected)));
        }
    }

    #[test]
    fn an_empty_or_relative_value_is_ignored_rather_than_believed() {
        let home = Some(Path::new("/home/somebody"));
        for kind in EVERY {
            let default = Path::new("/home/somebody").join(kind.default_below_home());
            for ignored in ["", "state", "./state", "relative/state"] {
                assert_eq!(
                    kind.resolve(Some(OsString::from(ignored)), home),
                    Some(default.clone()),
                    "{kind:?} with {ignored:?}"
                );
            }
        }
    }

    #[test]
    fn with_nothing_named_and_no_usable_home_there_is_nowhere() {
        for kind in EVERY {
            assert_eq!(kind.resolve(None, None), None);
            assert_eq!(
                kind.resolve(Some(OsString::from("state")), Some(Path::new("home"))),
                None,
                "a relative home is no home either"
            );
        }
    }

    #[test]
    fn each_directory_has_its_own_variable() {
        let variables = EVERY.map(Home::variable);
        assert_eq!(
            variables,
            [
                "XDG_STATE_HOME",
                "XDG_DATA_HOME",
                "XDG_CACHE_HOME",
                "XDG_CONFIG_HOME"
            ]
        );
    }

    #[test]
    fn one_directory_is_where_this_machine_puts_it_or_where_it_usually_is() {
        let home = Path::new("/home/jane");
        let named = "# comment\nXDG_DOWNLOAD_DIR=\"$HOME/Herunterladen\"\n";
        assert_eq!(
            super::user_directory_in(home, named, "XDG_DOWNLOAD_DIR", "Downloads"),
            PathBuf::from("/home/jane/Herunterladen")
        );
        for unnamed in [
            "",
            "XDG_MUSIC_DIR=\"$HOME/Musik\"\n",
            "XDG_DOWNLOAD_DIR=\"$HOME/\"\n",
        ] {
            assert_eq!(
                super::user_directory_in(home, unnamed, "XDG_DOWNLOAD_DIR", "Downloads"),
                PathBuf::from("/home/jane/Downloads"),
                "{unnamed:?}"
            );
        }
        assert_eq!(
            super::user_directory_in(
                home,
                "XDG_DOWNLOAD_DIR=\"/data/Ablage\"\n",
                "XDG_DOWNLOAD_DIR",
                "Downloads"
            ),
            PathBuf::from("/data/Ablage")
        );
    }
}
