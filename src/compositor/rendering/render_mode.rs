//! The developer switch choosing how the desktop is rendered
//! (`docs/agents/reference/RENDER_ENGINE.md`, "Choosing the render mode").
//!
//! One word in `$XDG_CONFIG_HOME/seeddesk/render-mode`: `auto` (the render
//! daemon walks its tier ladder), `vulkan`, `gles` or `cpu` (the daemon runs
//! exactly that tier, or fails to start), or `broker` (no daemon: the
//! broker's own renderer draws everything). A missing or empty file is
//! `auto`; so is one that cannot be read or holds anything else, which is
//! reported. The broker reads it at startup and whenever it changes
//! ([`RenderModeWatch`]), so every daemon it starts afterwards, first start,
//! respawn, hot-reload candidate and restart alike, runs in the mode the
//! file names.

use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use seeddesk_core::renderer_protocol::RendererBackendKind;

pub(in crate::compositor) const FILE_NAME: &str = "render-mode";

const DIRECTORY_BELOW_CONFIG: &str = "seeddesk";

/// The most of the file read: one word and a line ending, with room to spare.
const MAX_BYTES: u64 = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::compositor) enum RenderMode {
    /// The render daemon walks `RenderTier::LADDER`: Vulkan, then GLES,
    /// then the CPU.
    #[default]
    Auto,
    /// The render daemon runs exactly this tier, with no ladder below it.
    Tier(RendererBackendKind),
    /// No render daemon runs; the broker's own GLES path draws every frame.
    Broker,
}

impl RenderMode {
    #[must_use]
    pub(in crate::compositor) const fn word(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Tier(tier) => tier.word(),
            Self::Broker => "broker",
        }
    }

    pub(in crate::compositor) fn parse(contents: &str) -> Result<Self, String> {
        let word = contents.trim().to_ascii_lowercase();
        match word.as_str() {
            "" | "auto" => Ok(Self::Auto),
            "broker" => Ok(Self::Broker),
            other => RendererBackendKind::from_word(other)
                .map(Self::Tier)
                .ok_or_else(|| {
                    format!(
                        "it holds {:?}, which is not one of auto, vulkan, gles, cpu or broker",
                        contents.trim()
                    )
                }),
        }
    }

    #[must_use]
    pub(in crate::compositor) const fn forced_tier(self) -> Option<RendererBackendKind> {
        match self {
            Self::Tier(tier) => Some(tier),
            Self::Auto | Self::Broker => None,
        }
    }

    #[must_use]
    pub(in crate::compositor) const fn runs_daemon(self) -> bool {
        !matches!(self, Self::Broker)
    }
}

#[must_use]
pub(in crate::compositor) fn directory() -> Option<PathBuf> {
    seeddesk_core::base_directories::Home::Config
        .of_session()
        .map(|config| config.join(DIRECTORY_BELOW_CONFIG))
}

/// Refuse FIFOs/devices without blocking so the broker thread never stalls on a non-regular file.
#[must_use]
pub(in crate::compositor) fn read_in(directory: &Path) -> (RenderMode, Option<String>) {
    use std::os::unix::fs::OpenOptionsExt;
    let path = directory.join(FILE_NAME);
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return (RenderMode::Auto, None),
        Err(error) => {
            return (
                RenderMode::Auto,
                Some(format!("it cannot be opened: {error}")),
            )
        }
    };
    match file.metadata() {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => {
            return (
                RenderMode::Auto,
                Some("it is not a regular file".to_owned()),
            )
        }
        Err(error) => {
            return (
                RenderMode::Auto,
                Some(format!("it cannot be read: {error}")),
            )
        }
    }
    let mut bytes = Vec::new();
    if let Err(error) = file.take(MAX_BYTES + 1).read_to_end(&mut bytes) {
        return (
            RenderMode::Auto,
            Some(format!("it cannot be read: {error}")),
        );
    }
    if bytes.len() as u64 > MAX_BYTES {
        return (
            RenderMode::Auto,
            Some(format!("it is longer than {MAX_BYTES} bytes")),
        );
    }
    let Ok(contents) = String::from_utf8(bytes) else {
        return (RenderMode::Auto, Some("it is not text".to_owned()));
    };
    match RenderMode::parse(&contents) {
        Ok(mode) => (mode, None),
        Err(problem) => (RenderMode::Auto, Some(problem)),
    }
}

/// The watch key inotify gives the event saying its queue overflowed.
const QUEUE_OVERFLOW_KEY: i32 = -1;

/// Watches render-mode without polling: entry-only dir watches ignore unrelated writes (like
/// graphics.json), while in-place writes trigger on close and new links/files trigger immediately.
/// Creates the directory once on startup if missing, and does not recreate it if removed later.
#[derive(Debug)]
pub(in crate::compositor) struct RenderModeWatch {
    changes: seeddesk_wait::Changes,
    directory: PathBuf,
    /// The configuration directory's watch, while it has one.
    above: std::cell::Cell<Option<i32>>,
    /// The file's directory's watch, while it exists and has one.
    within: std::cell::Cell<Option<i32>>,
    /// The watch of the file now in the file's place, while there is one.
    file: std::cell::Cell<Option<i32>>,
}

impl RenderModeWatch {
    pub(in crate::compositor) fn new(directory: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(directory)?;
        let watch = Self {
            changes: seeddesk_wait::Changes::new()?,
            directory: directory.to_path_buf(),
            above: std::cell::Cell::new(None),
            within: std::cell::Cell::new(None),
            file: std::cell::Cell::new(None),
        };
        watch.resync()?;
        Ok(watch)
    }

    /// Drains pending events and returns whether render-mode may have changed.
    /// Updates directory watches and re-binds the file watch to whatever file or link is now in
    /// place before returning.
    pub(in crate::compositor) fn take(&self) -> io::Result<bool> {
        let mut concerns = false;
        let mut resync = false;
        let mut refile = false;
        for change in self.changes.take()? {
            let key = Some(change.key);
            if change.invalidated {
                // inotify invalidation fires when a watched dir is moved, removed, or unmounted, on
                // queue overflow (key -1), or as the final event after unwatching; unwatching an
                // already-retired watch is a no-op.
                if key == self.within.get() {
                    // A moved directory keeps its watch; unwatch it and the stale file explicitly.
                    let _ = self.changes.unwatch(change.key);
                    self.within.set(None);
                    self.unwatch_file();
                } else if key == self.above.get() {
                    let _ = self.changes.unwatch(change.key);
                    self.above.set(None);
                } else if key == self.file.get() {
                    // The file was deleted once nothing held it any more.
                    self.file.set(None);
                    refile = true;
                    continue;
                } else if change.key != QUEUE_OVERFLOW_KEY {
                    continue;
                }
                concerns = true;
                resync = true;
            } else if key == self.within.get() {
                if change.name.as_deref() == Some(OsStr::new(FILE_NAME)) {
                    refile = true;
                    // Made counts whenever something is there once the
                    // changes are taken: `ln new render-mode && rm new` has
                    // left one link by then.
                    concerns |= change.settled
                        || change.removed
                        || (change.created
                            && std::fs::symlink_metadata(self.directory.join(FILE_NAME)).is_ok());
                }
            } else if key == self.file.get() {
                concerns |= change.settled;
            } else if key == self.above.get()
                && change.name.as_deref() == self.directory.file_name()
            {
                concerns = true;
                resync = true;
            }
        }
        if resync {
            self.resync()?;
        } else if refile {
            self.watch_file()?;
        }
        Ok(concerns)
    }

    fn resync(&self) -> io::Result<()> {
        if self.above.get().is_none() {
            if let Some(parent) = self.directory.parent().filter(|parent| parent.is_dir()) {
                // Only its entries: writes to the many other files there
                // never wake the broker.
                self.above
                    .set(Some(self.changes.watch_entries_key(parent)?));
            }
        }
        if self.within.get().is_none() && self.directory.is_dir() {
            // Only its entries too: the file's own writes are watched on the
            // file, so SeedDesk's other files there never wake the broker.
            self.within
                .set(Some(self.changes.watch_entries_key(&self.directory)?));
        }
        self.watch_file()
    }

    fn watch_file(&self) -> io::Result<()> {
        let path = self.directory.join(FILE_NAME);
        let present = self.within.get().is_some()
            && std::fs::symlink_metadata(&path)
                .is_ok_and(|metadata| metadata.is_file() || metadata.is_symlink());
        if !present {
            self.unwatch_file();
            return Ok(());
        }
        let key = match self.changes.watch_writes_key(&path) {
            Ok(key) => key,
            // Gone again since it was looked at: its removal is on its way.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                self.unwatch_file();
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        // The same file again keeps its watch and its key.
        if self.file.get() != Some(key) {
            self.unwatch_file();
            self.file.set(Some(key));
        }
        Ok(())
    }

    fn unwatch_file(&self) {
        if let Some(key) = self.file.take() {
            let _ = self.changes.unwatch(key);
        }
    }

    #[cfg(test)]
    fn watches_directory(&self) -> bool {
        self.within.get().is_some()
    }
}

impl std::os::fd::AsFd for RenderModeWatch {
    fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.changes.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_word_names_its_mode_and_anything_else_is_refused() {
        for (contents, mode) in [
            ("auto", RenderMode::Auto),
            ("vulkan", RenderMode::Tier(RendererBackendKind::Vulkan)),
            ("gles", RenderMode::Tier(RendererBackendKind::Gles3)),
            ("cpu", RenderMode::Tier(RendererBackendKind::Cpu)),
            ("broker", RenderMode::Broker),
            ("gles\n", RenderMode::Tier(RendererBackendKind::Gles3)),
            ("  CPU \r\n", RenderMode::Tier(RendererBackendKind::Cpu)),
            ("Broker", RenderMode::Broker),
            ("", RenderMode::Auto),
            ("\n", RenderMode::Auto),
        ] {
            assert_eq!(RenderMode::parse(contents), Ok(mode), "{contents:?}");
        }
        for mode in [
            RenderMode::Auto,
            RenderMode::Tier(RendererBackendKind::Vulkan),
            RenderMode::Tier(RendererBackendKind::Gles3),
            RenderMode::Tier(RendererBackendKind::Cpu),
            RenderMode::Broker,
        ] {
            assert_eq!(RenderMode::parse(mode.word()), Ok(mode));
        }
        for contents in ["gles3", "opengl", "vulkan cpu", "tier 1", "gles\ncpu"] {
            let problem = RenderMode::parse(contents).unwrap_err();
            assert!(
                problem.contains("not one of auto, vulkan, gles, cpu or broker"),
                "{contents:?}: {problem}"
            );
        }
    }

    #[test]
    fn only_tier_modes_force_a_tier_and_only_broker_runs_no_daemon() {
        assert_eq!(RenderMode::Auto.forced_tier(), None);
        assert_eq!(RenderMode::Broker.forced_tier(), None);
        for tier in RendererBackendKind::ALL {
            assert_eq!(RenderMode::Tier(tier).forced_tier(), Some(tier));
            assert!(RenderMode::Tier(tier).runs_daemon());
        }
        assert!(RenderMode::Auto.runs_daemon());
        assert!(!RenderMode::Broker.runs_daemon());
        assert_eq!(RenderMode::default(), RenderMode::Auto);
    }

    #[test]
    fn a_missing_file_is_auto_quietly_and_a_bad_one_is_auto_with_its_problem() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(FILE_NAME);
        assert_eq!(read_in(directory.path()), (RenderMode::Auto, None));

        seeddesk_atomic_file::write(&path, b"gles\n").unwrap();
        assert_eq!(
            read_in(directory.path()),
            (RenderMode::Tier(RendererBackendKind::Gles3), None)
        );
        seeddesk_atomic_file::write(&path, b"broker").unwrap();
        assert_eq!(read_in(directory.path()), (RenderMode::Broker, None));

        seeddesk_atomic_file::write(&path, b"fast\n").unwrap();
        let (mode, problem) = read_in(directory.path());
        assert_eq!(mode, RenderMode::Auto);
        assert!(problem.unwrap().contains("\"fast\""));

        seeddesk_atomic_file::write(&path, [0xff, 0xfe, b'\n']).unwrap();
        assert_eq!(
            read_in(directory.path()),
            (RenderMode::Auto, Some("it is not text".to_owned()))
        );

        seeddesk_atomic_file::write(&path, "cpu".repeat(30).as_bytes()).unwrap();
        let (mode, problem) = read_in(directory.path());
        assert_eq!(mode, RenderMode::Auto);
        assert!(problem.unwrap().contains("longer than 64 bytes"));

        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(
            read_in(directory.path()),
            (
                RenderMode::Auto,
                Some("it is not a regular file".to_owned())
            )
        );
    }

    #[test]
    fn a_fifo_in_the_files_place_is_refused_without_waiting_and_a_symlink_to_a_file_is_read() {
        seeddesk_test_seal::seal_test!();
        // A regression would block on the FIFO: fail it instead of hanging.
        let _guard = seeddesk_test_seal::hang_guard::StallGuard::start(
            "read the render mode file over a FIFO",
            std::time::Duration::from_secs(120),
        );
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(FILE_NAME);
        let fifo = directory.path().join("pipe");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `name` is a NUL-terminated path that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        // A FIFO no writer holds would block a plain open forever.
        std::os::unix::fs::symlink(&fifo, &path).unwrap();
        assert_eq!(
            read_in(directory.path()),
            (
                RenderMode::Auto,
                Some("it is not a regular file".to_owned())
            )
        );
        std::fs::remove_file(&path).unwrap();
        std::fs::rename(&fifo, &path).unwrap();
        assert_eq!(
            read_in(directory.path()),
            (
                RenderMode::Auto,
                Some("it is not a regular file".to_owned())
            )
        );
        std::fs::remove_file(&path).unwrap();
        let target = directory.path().join("chosen");
        seeddesk_atomic_file::write(&target, b"cpu\n").unwrap();
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert_eq!(
            read_in(directory.path()),
            (RenderMode::Tier(RendererBackendKind::Cpu), None)
        );
    }

    #[test]
    fn the_watch_reports_finished_changes_of_the_file_and_follows_its_directory() {
        use std::io::Write;
        let home = tempfile::tempdir().unwrap();
        let directory = home.path().join("seeddesk");
        let file = directory.join(FILE_NAME);
        let watch = RenderModeWatch::new(&directory).unwrap();
        assert!(directory.is_dir() && watch.watches_directory());
        assert!(!watch.take().unwrap());

        // SeedDesk's other files there: replacing one is not the file, and
        // writing one in place does not even wake the watch.
        let graphics = directory.join("graphics.json");
        seeddesk_atomic_file::write(&graphics, b"{}").unwrap();
        assert!(!watch.take().unwrap(), "a neighbour is not the file");
        std::fs::OpenOptions::new()
            .append(true)
            .open(&graphics)
            .unwrap()
            .write_all(b" ")
            .unwrap();
        assert!(watch.changes.take().unwrap().is_empty());

        seeddesk_atomic_file::write(&file, b"cpu").unwrap();
        assert!(watch.take().unwrap());
        // Written in place, as `echo gles > render-mode` does: the
        // truncation and the write are not reported, the close is.
        // atomic-write: exempt the person may write in place.
        #[allow(clippy::disallowed_methods)]
        let mut writing = std::fs::File::create(&file).unwrap();
        writing.write_all(b"gles\n").unwrap();
        assert!(!watch.take().unwrap(), "the file is still being written");
        drop(writing);
        assert!(watch.take().unwrap());
        std::fs::remove_file(&file).unwrap();
        assert!(watch.take().unwrap());
        assert!(!watch.take().unwrap());
        // Made in place where there was none: made counts, and so does the
        // close of the write that follows.
        // atomic-write: exempt the person may write in place.
        #[allow(clippy::disallowed_methods)]
        let mut writing = std::fs::File::create(&file).unwrap();
        assert!(watch.take().unwrap(), "a file made counts at once");
        writing.write_all(b"cpu\n").unwrap();
        assert!(!watch.take().unwrap(), "the file is still being written");
        drop(writing);
        assert!(watch.take().unwrap(), "the new file's close counts");
        std::fs::remove_file(&file).unwrap();
        assert!(watch.take().unwrap());

        // The directory moved away: its watch goes with it, and what is
        // written in the moved directory is no longer the file.
        let moved = home.path().join("moved");
        std::fs::rename(&directory, &moved).unwrap();
        assert!(watch.take().unwrap());
        assert!(!watch.watches_directory());
        seeddesk_atomic_file::write(moved.join(FILE_NAME), b"gles").unwrap();
        assert!(!watch.take().unwrap());
        std::fs::OpenOptions::new()
            .append(true)
            .open(moved.join(FILE_NAME))
            .unwrap()
            .write_all(b" ")
            .unwrap();
        assert!(!watch.take().unwrap());

        std::fs::create_dir(&directory).unwrap();
        assert!(watch.take().unwrap());
        assert!(watch.watches_directory());
        seeddesk_atomic_file::write(&file, b"broker").unwrap();
        assert!(watch.take().unwrap());
        std::fs::remove_file(&file).unwrap();
        assert!(watch.take().unwrap());

        // Made as a link, as `ln -s` makes it where there was none: only
        // made, never written, and complete at once.
        let chosen = home.path().join("modes-gles");
        seeddesk_atomic_file::write(&chosen, b"gles").unwrap();
        std::os::unix::fs::symlink(&chosen, &file).unwrap();
        assert!(watch.take().unwrap(), "a symlink made as the file is read");
        std::fs::OpenOptions::new()
            .append(true)
            .open(&chosen)
            .unwrap()
            .write_all(b" ")
            .unwrap();
        assert!(!watch.take().unwrap(), "a symlink's target is not followed");
        // `ln -sf`: a new link made under another name and renamed over the
        // file.
        let other = home.path().join("modes-cpu");
        seeddesk_atomic_file::write(&other, b"cpu").unwrap();
        let made = directory.join(".render-mode.tmp");
        std::os::unix::fs::symlink(&other, &made).unwrap();
        assert!(!watch.take().unwrap(), "another name is not the file");
        std::fs::rename(&made, &file).unwrap();
        assert!(
            watch.take().unwrap(),
            "a link renamed over the file is read"
        );
        std::fs::remove_file(&file).unwrap();
        assert!(watch.take().unwrap());

        // `ln new render-mode && rm new`: by the time the changes are
        // taken, the file is one name again.
        let new = directory.join("new");
        seeddesk_atomic_file::write(&new, b"gles").unwrap();
        assert!(!watch.take().unwrap());
        std::fs::hard_link(&new, &file).unwrap();
        std::fs::remove_file(&new).unwrap();
        assert!(
            watch.take().unwrap(),
            "a hard link made as the file is read"
        );
        std::fs::remove_file(&file).unwrap();
        assert!(watch.take().unwrap());
        std::fs::hard_link(&chosen, &file).unwrap();
        assert!(watch.take().unwrap());
        std::fs::OpenOptions::new()
            .append(true)
            .open(&chosen)
            .unwrap()
            .write_all(b" ")
            .unwrap();
        assert!(
            watch.take().unwrap(),
            "the file written through another hard link is seen"
        );
        std::fs::remove_file(&file).unwrap();
        assert!(watch.take().unwrap());
        std::fs::OpenOptions::new()
            .append(true)
            .open(&chosen)
            .unwrap()
            .write_all(b" ")
            .unwrap();
        assert!(!watch.take().unwrap());

        let neighbour = home.path().join("other-app.conf");
        seeddesk_atomic_file::write(&neighbour, b"x").unwrap();
        assert!(!watch.take().unwrap(), "another entry is not the directory");
        std::fs::OpenOptions::new()
            .append(true)
            .open(&neighbour)
            .unwrap()
            .write_all(b"more")
            .unwrap();
        assert!(watch.changes.take().unwrap().is_empty());

        // Removed by the person, it is not made again.
        std::fs::remove_dir_all(&directory).unwrap();
        assert!(watch.take().unwrap());
        assert!(!watch.watches_directory());
        assert!(!directory.exists());
    }
}
