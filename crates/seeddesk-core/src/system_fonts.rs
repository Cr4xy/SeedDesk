//! The system DejaVu faces used by the shell and Mutator.
//!
//! Probe package locations rather than fontconfig: the controller runs as root,
//! and its preflight must agree with the desktop without consulting either
//! account's fontconfig settings or cache. Debian's location stays first so an
//! Ubuntu/Mint host keeps the same face and repair path.
//!
//! Package locations verified against Arch's `ttf-dejavu` file list,
//! Fedora's `dejavu-{sans,serif,sans-mono}-fonts` file lists, and openSUSE's
//! `dejavu-fonts.spec` with the `fontpackages` definition of `_ttfontsdir`.
//! These are location probes, not a distribution or package-name registry.

use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemFont {
    Sans,
    Serif,
    SansMono,
    SansMonoBold,
}

impl SystemFont {
    pub const ALL: [Self; 4] = [Self::Sans, Self::Serif, Self::SansMono, Self::SansMonoBold];

    fn file_name(self) -> &'static str {
        match self {
            Self::Sans => "DejaVuSans.ttf",
            Self::Serif => "DejaVuSerif.ttf",
            Self::SansMono => "DejaVuSansMono.ttf",
            Self::SansMonoBold => "DejaVuSansMono-Bold.ttf",
        }
    }

    /// Ordered package paths, also used by the controller's compatibility
    /// contract. Fedora packages each family in its own directory.
    pub fn candidates(self) -> impl Iterator<Item = PathBuf> {
        [
            "/usr/share/fonts/truetype/dejavu", // Debian / Ubuntu / Mint
            "/usr/share/fonts/TTF",             // Arch
            match self {
                Self::Sans => "/usr/share/fonts/dejavu-sans-fonts",
                Self::Serif => "/usr/share/fonts/dejavu-serif-fonts",
                Self::SansMono | Self::SansMonoBold => "/usr/share/fonts/dejavu-sans-mono-fonts",
            },
            "/usr/share/fonts/truetype", // openSUSE
        ]
        .into_iter()
        .map(move |directory| Path::new(directory).join(self.file_name()))
    }

    /// Returns the first is_file candidate without masking unreadable or unparseable preferred
    /// entries via fallback. If none exists, returns a repair path in the first existing dedicated
    /// font directory (or Debian's) so the caller fails with its existing diagnostic.
    pub fn path(self) -> PathBuf {
        self.path_at(Path::new("/"))
    }

    fn path_at(self, root: &Path) -> PathBuf {
        let candidates = self
            .candidates()
            .map(|path| root.join(path.strip_prefix("/").expect("absolute font candidate")))
            .collect::<Vec<_>>();
        let names = candidates
            .iter()
            .map(|path| path.to_str().expect("UTF-8 font path"))
            .collect::<Vec<_>>();
        let mut refused = None;
        let selected = crate::system_executables::first_verified_path(&names, |path| {
            match std::fs::symlink_metadata(path) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    match std::fs::metadata(path) {
                        Ok(target) if target.is_file() => Ok(Some(path.to_owned())),
                        _ => {
                            refused = Some(path.to_owned());
                            anyhow::bail!("font link {} has no regular target", path.display());
                        }
                    }
                }
                Ok(metadata) if metadata.is_file() => Ok(Some(path.to_owned())),
                Ok(_) => {
                    refused = Some(path.to_owned());
                    anyhow::bail!("font {} is not a regular file", path.display());
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => {
                    refused = Some(path.to_owned());
                    Err(error.into())
                }
            }
        });
        selected.unwrap_or_else(|_| {
            refused.unwrap_or_else(|| {
                // The broad truetype directory also exists on Debian when
                // DejaVu is absent. It cannot identify a package layout.
                candidates[..candidates.len() - 1]
                    .iter()
                    .find(|path| path.parent().is_some_and(Path::is_dir))
                    .unwrap_or(&candidates[0])
                    .clone()
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write_font(root: &Path, relative: &str) -> PathBuf {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&path, b"fixture font bytes").unwrap();
        path
    }

    #[test]
    fn every_required_face_is_found_in_each_package_layout() {
        for directory in [
            "usr/share/fonts/truetype/dejavu",
            "usr/share/fonts/TTF",
            "usr/share/fonts/truetype",
        ] {
            let temporary = tempfile::tempdir().unwrap();
            for font in SystemFont::ALL {
                let expected = write_font(
                    temporary.path(),
                    &format!("{directory}/{}", font.file_name()),
                );
                assert_eq!(font.path_at(temporary.path()), expected);
            }
        }
    }

    #[test]
    fn fedora_families_are_discovered_independently() {
        let temporary = tempfile::tempdir().unwrap();
        for (font, directory) in [
            (SystemFont::Sans, "dejavu-sans-fonts"),
            (SystemFont::Serif, "dejavu-serif-fonts"),
            (SystemFont::SansMono, "dejavu-sans-mono-fonts"),
            (SystemFont::SansMonoBold, "dejavu-sans-mono-fonts"),
        ] {
            let expected = write_font(
                temporary.path(),
                &format!("usr/share/fonts/{directory}/{}", font.file_name()),
            );
            assert_eq!(font.path_at(temporary.path()), expected);
        }
    }

    #[test]
    fn priority_keeps_debian_first_and_does_not_hide_an_invalid_font() {
        let temporary = tempfile::tempdir().unwrap();
        let font = SystemFont::Sans;
        let candidates = font.candidates().collect::<Vec<_>>();
        for candidate in candidates.iter().rev() {
            let relative = candidate.strip_prefix("/").unwrap();
            let expected = write_font(temporary.path(), relative.to_str().unwrap());
            assert_eq!(font.path_at(temporary.path()), expected);
        }
        let first = temporary
            .path()
            .join(candidates[0].strip_prefix("/").unwrap());
        seeddesk_atomic_file::write(&first, b"invalid font").unwrap();
        assert_eq!(font.path_at(temporary.path()), first);
        assert_eq!(
            fs::read(font.path_at(temporary.path())).unwrap(),
            b"invalid font"
        );
    }

    #[test]
    fn missing_fonts_keep_an_expected_repair_path_and_fail_the_file_check() {
        let temporary = tempfile::tempdir().unwrap();
        for font in SystemFont::ALL {
            let missing = font.path_at(temporary.path());
            assert_eq!(
                missing,
                temporary.path().join(format!(
                    "usr/share/fonts/truetype/dejavu/{}",
                    font.file_name()
                ))
            );
            assert!(!missing.is_file());
            assert_eq!(
                fs::read(&missing).unwrap_err().kind(),
                std::io::ErrorKind::NotFound
            );
        }
        fs::create_dir_all(temporary.path().join("usr/share/fonts/truetype")).unwrap();
        assert_eq!(
            SystemFont::Sans.path_at(temporary.path()),
            temporary
                .path()
                .join("usr/share/fonts/truetype/dejavu/DejaVuSans.ttf")
        );
        fs::create_dir_all(temporary.path().join("usr/share/fonts/TTF")).unwrap();
        assert_eq!(
            SystemFont::Sans.path_at(temporary.path()),
            temporary.path().join("usr/share/fonts/TTF/DejaVuSans.ttf")
        );
    }

    #[test]
    fn an_invalid_preferred_entry_stops_font_selection() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary
            .path()
            .join("usr/share/fonts/truetype/dejavu/DejaVuSans.ttf");
        fs::create_dir_all(&directory).unwrap();
        let arch = write_font(temporary.path(), "usr/share/fonts/TTF/DejaVuSans.ttf");
        assert_eq!(SystemFont::Sans.path_at(temporary.path()), directory);
        fs::remove_dir(&directory).unwrap();
        std::os::unix::fs::symlink(&arch, &directory).unwrap();
        assert_eq!(SystemFont::Sans.path_at(temporary.path()), directory);
        fs::remove_file(&directory).unwrap();
        std::os::unix::fs::symlink("missing-font", &directory).unwrap();
        assert_eq!(SystemFont::Sans.path_at(temporary.path()), directory);
    }
}
