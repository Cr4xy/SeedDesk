//! Wallpaper ingress uses the native disposable image decoder. The temporary
//! native image stays owned by the portal worker until consent and application
//! have completed; no application pathname is reopened as a host pathname.
use super::*;
use std::{
    os::{fd::AsRawFd, unix::fs::DirBuilderExt},
    sync::atomic::{AtomicBool, Ordering},
};

/// Stages wallpaper copies under the user's cache on disk rather than `/tmp` (which some distros
/// back with memory); each request uses a mode-0700 `tempfile` directory.
fn staging_directory() -> Result<PathBuf> {
    let directory = seeddesk_printing::cache_directory("seeddesk-desktop/wallpaper")
        .map_err(|_| anyhow::anyhow!("the account has no cache directory"))?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)
        .context("prepare the background image cache")?;
    Ok(directory)
}

pub const INTERFACE: &str = "org.freedesktop.portal.Wallpaper";
pub const VERSION: u32 = 1;

pub struct WallpaperFile {
    file: fs::File,
    caller: CallerAccess,
}

impl WallpaperFile {
    pub fn from_descriptor(descriptor: OwnedFd, caller: CallerAccess) -> Result<Self> {
        let file = fs::File::from(descriptor);
        if !file.metadata()?.is_file() {
            bail!("the background source must be a regular image file");
        }
        // SAFETY: F_GETFL only inspects the owned live descriptor.
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
        if flags < 0 {
            return Err(std::io::Error::last_os_error())
                .context("inspect background source access");
        }
        if flags & libc::O_PATH != 0 || flags & libc::O_ACCMODE == libc::O_WRONLY {
            bail!("the background source does not grant read access");
        }
        if !caller.still_alive() {
            bail!("the requesting application has ended");
        }
        Ok(Self { file, caller })
    }

    pub fn prepare(self, cancelled: &AtomicBool) -> Result<PreparedWallpaper> {
        if cancelled.load(Ordering::Acquire) || !self.caller.still_alive() {
            bail!("the background request was cancelled");
        }
        let scratch = tempfile::Builder::new()
            .prefix("seeddesk-wallpaper-")
            .tempdir_in(staging_directory()?)
            .context("prepare temporary space for the background image")?;
        // The decoder is a different process. Name this worker's pinned FD,
        // not its own /proc/self/fd, and keep the FD until the decoder exits.
        let source = format!("/proc/{}/fd/{}", std::process::id(), self.file.as_raw_fd());
        crate::appearance_import::prepare(&source, scratch.path()).map_err(anyhow::Error::msg)?;
        if cancelled.load(Ordering::Acquire) || !self.caller.still_alive() {
            bail!("the background request was cancelled");
        }
        Ok(PreparedWallpaper {
            scratch,
            _source: self,
        })
    }
}

pub struct PreparedWallpaper {
    scratch: tempfile::TempDir,
    _source: WallpaperFile,
}

impl PreparedWallpaper {
    pub fn path(&self) -> PathBuf {
        // Portal helper may have private mounts; expose the path via /proc/<pid>/root so the
        // desktop reaches its namespace.
        PathBuf::from(format!("/proc/{}/root", std::process::id()))
            .join(
                self.scratch
                    .path()
                    .strip_prefix("/")
                    .expect("temporary directory is absolute"),
            )
            .join("image.rgba")
    }
}

/// Cancellation and the irreversible preference publication have one explicit
/// ordering point. Cleanup never rolls back a publication which already won.
#[derive(Clone, Default)]
pub struct CommitPermit(Arc<std::sync::atomic::AtomicU8>);
impl CommitPermit {
    pub fn cancel(&self) {
        let _ = self
            .0
            .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire);
    }
    pub fn claim(&self) -> bool {
        self.0
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

/// Only which background is changed is policy here. Image validation, display
/// budgets, persistence and conflict checks remain the native appearance path.
pub fn apply_target(
    preferences: &mut seeddesk_ui::appearance::Preferences,
    target: portal::WallpaperTarget,
    background: seeddesk_ui::appearance::Background,
) -> Result<()> {
    use seeddesk_ui::appearance::LockBackground;
    match target {
        portal::WallpaperTarget::Background => {
            // If lock currently follows desktop, preserve its current image
            // when an external application asks for desktop alone.
            if preferences.lock_background == LockBackground::Desktop {
                if preferences
                    .outputs
                    .values()
                    .any(|background| background != &preferences.background)
                {
                    bail!("Choose a separate lock background before changing only the desktop background.");
                }
                preferences.lock_background =
                    LockBackground::Independent(preferences.background.clone());
            }
            preferences.apply_to_all(background);
        }
        portal::WallpaperTarget::Lockscreen => {
            preferences.lock_background = LockBackground::Independent(background)
        }
        portal::WallpaperTarget::Both => {
            preferences.apply_to_all(background);
            preferences.lock_background = LockBackground::Desktop;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallpaper_descriptors_require_regular_readable_files_and_a_live_caller() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("image");
        seeddesk_atomic_file::write(&path, b"image").unwrap();
        let caller = classify_caller(std::process::id()).unwrap();
        assert!(WallpaperFile::from_descriptor(
            fs::File::open(&path).unwrap().into(),
            caller.clone()
        )
        .is_ok());
        let write_only = fs::OpenOptions::new().write(true).open(&path).unwrap();
        assert!(WallpaperFile::from_descriptor(write_only.into(), caller.clone()).is_err());
        assert!(WallpaperFile::from_descriptor(
            fs::File::open(directory.path()).unwrap().into(),
            caller.clone()
        )
        .is_err());
        let dead = match caller {
            CallerAccess::Native { pid, start_ticks } => CallerAccess::Native {
                pid,
                start_ticks: start_ticks + 1,
            },
            _ => unreachable!(),
        };
        assert!(
            WallpaperFile::from_descriptor(fs::File::open(&path).unwrap().into(), dead).is_err()
        );
        let caller = classify_caller(std::process::id()).unwrap();
        let source =
            WallpaperFile::from_descriptor(fs::File::open(&path).unwrap().into(), caller).unwrap();
        assert!(
            source.prepare(&AtomicBool::new(true)).is_err(),
            "cancellation precedes decoding and staging"
        );
    }

    #[test]
    fn wallpaper_targets_change_only_the_consented_backgrounds() {
        use seeddesk_ui::appearance::{Background, LockBackground, Preferences};
        let desktop = Background::Solid { rgb: [1, 2, 3] };
        let lock = Background::Solid { rgb: [4, 5, 6] };
        let chosen = Background::Solid { rgb: [7, 8, 9] };
        let original = Preferences {
            background: desktop.clone(),
            lock_background: LockBackground::Independent(lock.clone()),
            ..Preferences::default()
        };
        let mut background = original.clone();
        apply_target(
            &mut background,
            portal::WallpaperTarget::Background,
            chosen.clone(),
        )
        .unwrap();
        assert_eq!(background.background, chosen);
        assert_eq!(background.lock_background, original.lock_background);
        let mut locked = original.clone();
        apply_target(
            &mut locked,
            portal::WallpaperTarget::Lockscreen,
            chosen.clone(),
        )
        .unwrap();
        assert_eq!(locked.background, desktop);
        assert_eq!(
            locked.lock_background,
            LockBackground::Independent(chosen.clone())
        );
        let mut both = original;
        apply_target(&mut both, portal::WallpaperTarget::Both, chosen.clone()).unwrap();
        assert_eq!(both.background, chosen);
        assert_eq!(both.lock_background, LockBackground::Desktop);
        let mut following = Preferences {
            background: desktop.clone(),
            ..Preferences::default()
        };
        apply_target(
            &mut following,
            portal::WallpaperTarget::Background,
            chosen.clone(),
        )
        .unwrap();
        assert_eq!(
            following.lock_background,
            LockBackground::Independent(desktop.clone())
        );
        let mut per_output = Preferences {
            background: desktop,
            ..Preferences::default()
        };
        per_output.outputs.insert("fixture-output".into(), lock);
        let previous = per_output.clone();
        assert!(
            apply_target(&mut per_output, portal::WallpaperTarget::Background, chosen).is_err()
        );
        assert_eq!(
            per_output, previous,
            "an unrepresentable lock layout is never changed implicitly"
        );
    }

    #[test]
    fn cancellation_and_commit_have_one_ordered_admission() {
        let cancelled = CommitPermit::default();
        cancelled.cancel();
        assert!(!cancelled.claim());
        let committed = CommitPermit::default();
        assert!(committed.claim());
        committed.cancel();
        assert!(!committed.claim(), "publication is admitted at most once");
    }
}
