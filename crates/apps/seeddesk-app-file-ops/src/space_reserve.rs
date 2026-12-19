//! Guards unknown-size operations (e.g., archive extraction, without trusting declared sizes) by
//! polling held-fd fstatvfs at most once per CHECK_INTERVAL and stopping when free space falls
//! below max(1 GiB, 1%) capped at 1/10 of the FS, or free inodes below 1%.
//! Copy and Move know their size upfront, so they call check_room once with no reserve and report
//! later ENOSPC as not_enough_space.

use std::os::fd::{AsFd, OwnedFd};
use std::time::{Duration, Instant};

use crate::explorer_locale as ui;

/// How often a running operation looks at its filesystem: the interval at
/// which an archive engine's wait wakes anyway.
pub(crate) const CHECK_INTERVAL: Duration = Duration::from_millis(50);

/// The least free space an operation leaves on a filesystem of 10 GiB or
/// more.
pub(crate) const MINIMUM_RESERVE_BYTES: u64 = 1 << 30;

/// Cap reserve at 1/10th of the filesystem so 1 GiB does not lock out small USB drives.
const RESERVE_CAP_DIVISOR: u64 = 10;

pub(crate) use seeddesk_app_storage::free_space::Reading;

pub(crate) trait Reserved: Copy {
    fn reserve_bytes(self) -> u64;
    fn reserve_inodes(self) -> u64;
    fn below_reserve(self) -> bool;
}

impl Reserved for Reading {
    /// A share of it is rounded up, so the reserve is never less than it
    /// states.
    fn reserve_bytes(self) -> u64 {
        MINIMUM_RESERVE_BYTES
            .max(self.total_bytes.div_ceil(100))
            .min(self.total_bytes / RESERVE_CAP_DIVISOR)
    }

    /// 1%, rounded up, so even a filesystem of a few entries keeps one.
    fn reserve_inodes(self) -> u64 {
        self.total_inodes.div_ceil(100)
    }

    /// A filesystem that states no size, or no count of file entries
    /// (Btrfs, FAT), is not judged by the measure it does not state.
    fn below_reserve(self) -> bool {
        let bytes = self.total_bytes > 0 && self.available_bytes < self.reserve_bytes();
        let inodes = self.total_inodes > 0 && self.available_inodes < self.reserve_inodes();
        bytes || inodes
    }
}

/// The sentence every operation stopped by its reserve ends with, the same
/// one a write that met a full disk gives.
pub(crate) fn not_enough_space() -> ui::Presented {
    ui::Presented::from(ui::owned("There is not enough free space to finish.", &[]))
}

/// Pre-check that directory has needed free bytes before writing (used once by Copy and Move; later
/// ENOSPC reports not_enough_space).
/// A filesystem that cannot be measured (fstatvfs error) is not judged.
pub(crate) fn check_room(directory: &impl AsFd, needed: u64) -> Result<(), ui::Presented> {
    match rustix::fs::fstatvfs(directory) {
        Ok(statistics) if !Reading::of(&statistics).holds(needed) => Err(not_enough_space()),
        _ => Ok(()),
    }
}

fn unmeasurable(error: &std::io::Error) -> ui::Presented {
    ui::format_presented(
        "Could not check how much free space is left there: {error}",
        &[("error", &error.to_string())],
        "File operation failed",
        error.to_string(),
    )
}

type Read<'a> = dyn FnMut() -> std::io::Result<Reading> + 'a;
type Clock<'a> = dyn FnMut() -> Instant + 'a;

/// One running operation's watch on the filesystem it writes to. Once it
/// stopped the operation, it stays stopped: the operation is over.
pub(crate) struct Reserve<'a> {
    read: Box<Read<'a>>,
    now: Box<Clock<'a>>,
    next: Option<Instant>,
    stopped: Option<ui::Presented>,
}

impl std::fmt::Debug for Reserve<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Reserve")
            .field("stopped", &self.stopped.as_ref().map(|reason| &reason.text))
            .finish_non_exhaustive()
    }
}

impl Reserve<'static> {
    /// Tests return unmeasured() so outcomes never depend on host disk free space; unit tests
    /// inject readings via new().
    pub(crate) fn of(directory: &impl AsFd) -> Self {
        if cfg!(any(test, feature = "test-support")) {
            return Self::unmeasured();
        }
        let held: std::io::Result<OwnedFd> = directory.as_fd().try_clone_to_owned();
        Self::new(
            move || match &held {
                Ok(held) => rustix::fs::fstatvfs(held)
                    .map(|statistics| Reading::of(&statistics))
                    .map_err(Into::into),
                Err(error) => Err(std::io::Error::new(error.kind(), error.to_string())),
            },
            Instant::now,
        )
    }

    /// A watch on a filesystem that states nothing it could be judged by.
    pub(crate) fn unmeasured() -> Self {
        Self::new(
            || {
                Ok(Reading {
                    total_bytes: 0,
                    available_bytes: 0,
                    total_inodes: 0,
                    available_inodes: 0,
                })
            },
            Instant::now,
        )
    }
}

impl<'a> Reserve<'a> {
    pub(crate) fn new(
        read: impl FnMut() -> std::io::Result<Reading> + 'a,
        now: impl FnMut() -> Instant + 'a,
    ) -> Self {
        Self {
            read: Box::new(read),
            now: Box::new(now),
            next: None,
            stopped: None,
        }
    }

    /// Check the filesystem immediately on the first call and at most once per CHECK_INTERVAL
    /// thereafter; returns not_enough_space or the reason a look failed.
    pub(crate) fn check(&mut self) -> Result<(), ui::Presented> {
        if let Some(reason) = &self.stopped {
            return Err(reason.clone());
        }
        let now = (self.now)();
        if self.next.is_some_and(|next| now < next) {
            return Ok(());
        }
        self.next = now.checked_add(CHECK_INTERVAL);
        let reason = match (self.read)() {
            Err(error) => unmeasurable(&error),
            Ok(reading) if !reading.below_reserve() => return Ok(()),
            Ok(_) => not_enough_space(),
        };
        self.stopped = Some(reason.clone());
        Err(reason)
    }

    pub(crate) fn stopped(&self) -> Option<&ui::Presented> {
        self.stopped.as_ref()
    }

    /// Whether this operation stopped for its reserve, rather than for a
    /// look that failed.
    #[cfg(test)]
    pub(crate) fn reached(&self) -> bool {
        self.stopped == Some(not_enough_space())
    }
}

#[cfg(test)]
#[path = "space_reserve/tests.rs"]
mod tests;
