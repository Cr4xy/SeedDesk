//! What the Firmware page knows: the devices fwupd can update, the update
//! each one is offered, how its last update went, and what is under way.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// fwupd's identifier for the device, which every call names it by.
    pub id: String,
    pub name: String,
    pub vendor: Option<String>,
    pub version: Option<String>,
    pub flags: u64,
    /// The newest update offered for it, if the catalogue offers one.
    pub update: Option<Release>,
    pub last: Option<LastResult>,
}

impl Device {
    pub fn needs_restart(&self) -> bool {
        self.flags & flags::NEEDS_REBOOT != 0 || matches!(self.last, Some(LastResult::NeedsRestart))
    }

    pub fn needs_shutdown(&self) -> bool {
        self.flags & flags::NEEDS_SHUTDOWN != 0
    }

    /// The device has to run on mains power while it is updated.
    pub fn requires_power(&self) -> bool {
        self.flags & flags::REQUIRE_AC != 0
    }
}

pub mod flags {
    pub const UPDATABLE: u64 = 1 << 1;
    pub const REQUIRE_AC: u64 = 1 << 3;
    pub const NEEDS_REBOOT: u64 = 1 << 8;
    pub const NEEDS_SHUTDOWN: u64 = 1 << 17;
    pub const UPDATABLE_HIDDEN: u64 = 1 << 37;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    /// What the release changes, as plain text.
    pub notes: Option<String>,
    pub size: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LastResult {
    Succeeded,
    Failed(Option<String>),
    /// The update is written and finishes when the computer restarts.
    NeedsRestart,
}

/// Every device the page shows, in fwupd's order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub devices: Vec<Device>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Operation {
    Read,
    /// Have fwupd download its current catalogues, then read again.
    Check,
    /// Have fwupd install exactly this release on exactly this device.
    Update {
        device: String,
        version: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// fwupd's own status while it works.
    Status(u32),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub step: Option<Step>,
    pub percentage: Option<u32>,
    /// What the device asks the person to do, in fwupd's words.
    pub request: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    ServiceUnavailable,
    PermissionDenied,
    /// fwupd refused, in its own words.
    Refused(String),
    InvalidReply,
    Transport,
    /// What the press was made on is no longer what fwupd offers.
    Changed,
}
