//! Volume state and filesystem space reporting; volumes come from the session's device service via
//! `crate::removable`. This module never mounts, unmounts, or enumerates disks directly.

use crate::explorer_locale as ui;

use crate::widget::WidgetSource;
use crate::widget_source;

const DF: &str = "/usr/bin/df";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Space {
    /// The directory this was asked about, so an answer that arrives after
    /// the window has moved on can be recognised as stale.
    pub path: std::path::PathBuf,
    pub mount: String,
    pub total: u64,
    pub available: u64,
}

impl Space {
    /// Fraction of space unavailable to the user (`total - available`), intentionally differing
    /// from `df`'s `used` because filesystem reserved blocks are not spendable.
    pub fn used_fraction(&self) -> f64 {
        if self.total == 0 {
            return 0.0;
        }
        let used = self.total.saturating_sub(self.available);
        (used as f64 / self.total as f64).clamp(0.0, 1.0)
    }

    pub fn summary(&self) -> String {
        ui::format(
            "{free} free of {total}",
            &[
                (
                    "free",
                    &(crate::files::format_size(self.available)).to_string(),
                ),
                (
                    "total",
                    &(crate::files::format_size(self.total)).to_string(),
                ),
            ],
        )
    }
}

pub fn read_space(path: &std::path::Path) -> Result<Space, String> {
    let stopped = std::sync::Arc::new(crate::wait::Flag::new().map_err(|error| {
        ui::format(
            "cannot measure this filesystem: {error}",
            &[("error", &error.to_string())],
        )
    })?);
    read_space_cancellable(path, stopped)
}

pub(crate) fn read_space_cancellable(
    path: &std::path::Path,
    stopped: std::sync::Arc<crate::wait::Flag>,
) -> Result<Space, String> {
    use crate::owned_child::{CommandSpec, OwnedChild};

    let mut command = CommandSpec::new(DF).map_err(|error| error.to_string())?;
    command
        .args(["--block-size=1", "--output=size,avail,target", "--"])
        .arg(path)
        .stdout(std::process::Stdio::piped());
    let child = OwnedChild::spawn_stoppable(command, stopped).map_err(|error| {
        ui::format(
            "cannot measure this filesystem: {error}",
            &[("error", &error.to_string())],
        )
    })?;
    read_space_report(path, child)
}

/// Drain and reap the owned reporter before returning its measurement.
/// Kept separate from command construction so tests can supply a fixed report
/// through the same pipe, completion receipt and cleanup as the real helper.
pub(crate) fn read_space_report(
    path: &std::path::Path,
    mut child: crate::owned_child::OwnedChild,
) -> Result<Space, String> {
    use std::io::Read;

    let mut output = Vec::new();
    let read = child
        .take_stdout()
        .expect("the filesystem report has a stdout pipe")
        .read_to_end(&mut output);
    // Even a pipe failure must retain this lane until its exact child retires.
    if read.is_err() {
        child.request_stop();
    }
    let status = child.wait();
    read.map_err(|error| {
        ui::format(
            "cannot read this filesystem report: {error}",
            &[("error", &error.to_string())],
        )
    })?;
    if !status
        .map_err(|error| {
            ui::format(
                "cannot measure this filesystem: {error}",
                &[("error", &error.to_string())],
            )
        })?
        .success()
    {
        return Err(ui::format(
            "cannot measure {path}",
            &[("path", &path.display().to_string())],
        ));
    }
    let text = String::from_utf8_lossy(&output);
    let (total, available, mount) = parse_space(&text)
        .ok_or_else(|| ui::text("the filesystem report could not be read").to_owned())?;
    Ok(Space {
        path: path.to_path_buf(),
        mount,
        total,
        available,
    })
}

/// Parse one `df --block-size=1 --output=size,avail,target` report. Because mount points may
/// contain spaces, `target` is last and takes the remainder of the line.
pub fn parse_space(report: &str) -> Option<(u64, u64, String)> {
    let line = report.lines().nth(1)?.trim_start();
    let (total, rest) = line.split_once(char::is_whitespace)?;
    let (available, mount) = rest.trim_start().split_once(char::is_whitespace)?;
    let mount = mount.trim();
    (!mount.is_empty()).then(|| {
        Some((
            total.parse().ok()?,
            available.parse().ok()?,
            mount.to_owned(),
        ))
    })?
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Locked,
    UnlockedIdle,
    UnlockedMounted,
    Idle,
    Mounted,
}

impl State {
    pub const fn encrypted(self) -> bool {
        matches!(
            self,
            Self::Locked | Self::UnlockedIdle | Self::UnlockedMounted
        )
    }

    pub const fn mounted(self) -> bool {
        matches!(self, Self::UnlockedMounted | Self::Mounted)
    }

    pub fn primary_action(self) -> &'static str {
        match self {
            Self::Locked => ui::text("Unlock"),
            Self::UnlockedIdle | Self::Idle => ui::text("Mount"),
            Self::UnlockedMounted | Self::Mounted => ui::text("Open"),
        }
    }

    /// Fallback label when the device service has not answered: uses Unmount (never Eject) so users
    /// are not told it is safe to unplug a still-powered drive; `Volume::secondary_action` replaces
    /// this once known.
    pub fn secondary_action(self) -> Option<&'static str> {
        match self {
            Self::Locked | Self::Idle => None,
            Self::UnlockedIdle | Self::UnlockedMounted => Some(ui::text("Lock")),
            Self::Mounted => Some(ui::text("Unmount")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    /// Where a mounted volume is mounted, as text; empty for a drive row and
    /// for a volume that is not mounted.
    pub device: String,
    pub title: String,
    pub detail: String,
    pub state: State,
    pub mount_point: Option<String>,
    /// Whether its filesystem takes no changes as it is mounted now.
    pub read_only: bool,
    pub removable: bool,
    pub carries_the_system: bool,
    /// Where operations on this row are sent: the session's device service's
    /// own identity for it, never a device node.
    pub attachment: Option<crate::removable_devices_protocol::Attachment>,
    pub drive: Option<crate::removable_devices_protocol::Attachment>,
    /// What putting this row away is honestly called. The label is never
    /// derived from the state once the service has said what this device
    /// actually supports.
    pub removal: Option<crate::removable_devices_protocol::Removal>,
    /// True when this row is the whole drive rather than one volume on it.
    /// Such a row has no way in — there is nothing to open — and its one
    /// button is the drive's own removal.
    pub whole_drive: bool,
    /// What is being done to it right now, so a second press cannot start a
    /// second unmount of the same filesystem.
    pub activity: Option<crate::removable_devices_protocol::Activity>,
    /// What went wrong last time, kept until the next attempt so the row can
    /// still offer that attempt.
    pub failure: Option<String>,
    pub image: Option<std::path::PathBuf>,
}

impl Volume {
    pub fn open_path(&self) -> Option<&str> {
        self.mount_point.as_deref()
    }

    pub fn primary_action(&self) -> Option<&'static str> {
        self.activity
            .is_none()
            .then(|| self.primary_room())
            .flatten()
    }

    /// Button label used to reserve layout width even while busy (where the spinner sits),
    /// preventing row reflow from shifting the next row out from under the pointer.
    pub fn primary_room(&self) -> Option<&'static str> {
        if self.whole_drive {
            return None;
        }
        Some(self.state.primary_action())
    }

    /// Omitted for `carries_the_system` volumes: the kernel refuses to close or unmount the running
    /// root, but only after an admin password prompt and leaving the current directory.
    pub fn secondary_action(&self) -> Option<&'static str> {
        self.activity
            .is_none()
            .then(|| self.secondary_room())
            .flatten()
    }

    /// The word that button carries, or would carry while something is
    /// happening to this row. See [`Volume::primary_room`].
    pub fn secondary_room(&self) -> Option<&'static str> {
        if self.carries_the_system {
            return None;
        }
        if let Some(removal) = self.removal {
            return Some(ui::removal_label(removal));
        }
        self.state.secondary_action()
    }

    pub fn busy_line(&self) -> Option<String> {
        self.activity.map(|activity| {
            ui::format_presented(
                ui::activity_key(activity),
                &[("name", &self.title)],
                "Device information",
                self.title.clone(),
            )
            .text
        })
    }
}

pub const VOLUME_DEFINITION: WidgetSource = widget_source!(Definition);

#[cfg(test)]
mod space_tests {
    use super::{parse_space, read_space, Space};
    use std::path::{Path, PathBuf};

    fn space(total: u64, available: u64) -> Space {
        Space {
            path: PathBuf::from("/"),
            mount: "/".to_owned(),
            total,
            available,
        }
    }

    #[test]
    fn a_filesystem_report_reads_as_the_room_it_states() {
        let report = "         Size        Avail Mounted on\n\
                      1181116968960 212345678901 /\n";
        assert_eq!(
            parse_space(report),
            Some((1_181_116_968_960, 212_345_678_901, "/".to_owned()))
        );
    }

    #[test]
    fn a_mount_point_with_spaces_in_it_is_still_one_mount_point() {
        let report = "  Size  Avail Mounted on\n\
                      1000 400 /media/seeddesk/My Backup Disk\n";
        assert_eq!(
            parse_space(report),
            Some((1000, 400, "/media/seeddesk/My Backup Disk".to_owned()))
        );
    }

    #[test]
    fn a_report_that_says_nothing_useful_is_refused() {
        assert_eq!(parse_space(""), None);
        assert_eq!(parse_space("Size Avail Mounted on\n"), None);
        assert_eq!(parse_space("Size Avail Mounted on\n1000 400\n"), None);
        assert_eq!(parse_space("Size Avail Mounted on\nlots plenty /\n"), None);
    }

    #[test]
    fn what_is_used_is_what_is_not_available() {
        assert_eq!(space(1000, 250).used_fraction(), 0.75);
        assert_eq!(space(1000, 1000).used_fraction(), 0.0);
        assert_eq!(space(1000, 0).used_fraction(), 1.0);
        assert_eq!(
            space(0, 0).used_fraction(),
            0.0,
            "an empty answer fills nothing"
        );
        assert_eq!(
            space(1000, 2000).used_fraction(),
            0.0,
            "and more available than there is fills nothing either"
        );
    }

    #[test]
    fn the_sentence_under_the_bar_says_both_numbers() {
        assert_eq!(
            space(2_000_000_000, 500_000_000).summary(),
            "500 MB free of 2.0 GB"
        );
    }

    #[test]
    fn this_machines_own_root_filesystem_can_be_measured() {
        let measured = read_space(Path::new("/")).expect("the root filesystem is measurable");
        assert!(measured.total > 0);
        assert!(measured.available <= measured.total);
        assert!(!measured.mount.is_empty());
        assert_eq!(measured.path, PathBuf::from("/"));
        let directory = crate::test_support::Directory::new("filesystem-space");
        assert!(read_space(&directory.path.join("not-created")).is_err());
    }
}
