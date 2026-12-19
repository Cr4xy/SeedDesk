//! Native package identity and validation, without profiles, queries or update workers.
use serde::Deserialize;

pub use seeddesk_host_paths::package_paths;

macro_rules! native_backends {
    ($($variant:ident => $paths:ident),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
        #[serde(rename_all = "lowercase")]
        pub enum Backend { $($variant),+ }
        impl Backend {
            pub fn all() -> &'static [Self] { &[$(Self::$variant),+] }
            pub fn paths(self) -> &'static package_paths::PackagePaths {
                match self { $(Self::$variant => &package_paths::$paths),+ }
            }
        }
    };
}

native_backends! { Dpkg => DPKG, Pacman => PACMAN, Dnf => DNF }

/// Database discovery is evidence of a native backend, independent of os-release.
/// Callers still validate package records before treating them as ownership.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackageDatabase {
    pub path: &'static str,
    pub directory: bool,
}

impl PackageDatabase {
    pub fn present_at(self, root: &std::path::Path) -> bool {
        let path = root.join(self.path.trim_start_matches('/'));
        if self.directory {
            path.is_dir()
        } else {
            path.is_file()
        }
    }
}

impl Backend {
    pub fn database(self) -> PackageDatabase {
        let database = self.paths().database.expect("registered backend database");
        PackageDatabase {
            path: database.path,
            directory: database.directory,
        }
    }
    pub fn valid_name(self, name: &str) -> bool {
        match self {
            Self::Dpkg => {
                let mut bytes = name.bytes();
                bytes
                    .next()
                    .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                    && bytes.all(|b| {
                        b.is_ascii_lowercase()
                            || b.is_ascii_digit()
                            || matches!(b, b'+' | b'.' | b'-')
                    })
            }
            // Fedora's naming guidelines: ASCII letters, digits and -._+,
            // never beginning with a separator, so no name reads as an option.
            Self::Dnf => {
                let mut bytes = name.bytes();
                bytes
                    .next()
                    .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
                    && bytes.all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-' | b'_')
                    })
            }
            Self::Pacman => {
                let mut bytes = name.bytes();
                bytes
                    .next()
                    .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'@' | b'+'))
                    && bytes.all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-' | b'_' | b'@')
                    })
            }
        }
    }
    pub fn valid_version(self, version: &str) -> bool {
        match self {
            Self::Dpkg => {
                version.as_bytes().first().is_some_and(u8::is_ascii_digit)
                    && version.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b':' | b'~' | b'-')
                    })
            }
            // rpm's [epoch:]version[-release]: an unsigned epoch, and a version
            // and release that contain no hyphen.
            Self::Dnf => {
                let (epoch, rest) = version.split_once(':').unwrap_or(("0", version));
                let (upstream, release) = rest.split_once('-').unwrap_or((rest, "x"));
                let part = |text: &str| {
                    text.as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_alphanumeric)
                        && text.bytes().all(|b| {
                            b.is_ascii_alphanumeric()
                                || matches!(b, b'.' | b'+' | b'~' | b'^' | b'_')
                        })
                };
                !epoch.is_empty()
                    && epoch.bytes().all(|b| b.is_ascii_digit())
                    && part(upstream)
                    && part(release)
            }
            Self::Pacman => {
                version
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                    && version.bytes().all(|b| {
                        b.is_ascii_alphanumeric()
                            || matches!(b, b'.' | b'+' | b':' | b'~' | b'^' | b'-' | b'_')
                    })
            }
        }
    }
}
