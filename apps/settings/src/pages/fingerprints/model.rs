//! Metadata only. Fingerprint images and templates belong exclusively to fprintd.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Finger {
    LeftThumb,
    LeftIndex,
    LeftMiddle,
    LeftRing,
    LeftLittle,
    RightThumb,
    RightIndex,
    RightMiddle,
    RightRing,
    RightLittle,
}
impl Finger {
    pub const ALL: [Self; 10] = [
        Self::LeftThumb,
        Self::LeftIndex,
        Self::LeftMiddle,
        Self::LeftRing,
        Self::LeftLittle,
        Self::RightThumb,
        Self::RightIndex,
        Self::RightMiddle,
        Self::RightRing,
        Self::RightLittle,
    ];
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LeftThumb => "left-thumb",
            Self::LeftIndex => "left-index-finger",
            Self::LeftMiddle => "left-middle-finger",
            Self::LeftRing => "left-ring-finger",
            Self::LeftLittle => "left-little-finger",
            Self::RightThumb => "right-thumb",
            Self::RightIndex => "right-index-finger",
            Self::RightMiddle => "right-middle-finger",
            Self::RightRing => "right-ring-finger",
            Self::RightLittle => "right-little-finger",
        }
    }
    pub(super) fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|finger| finger.as_str() == value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanType {
    Press,
    Swipe,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reader {
    pub name: String,
    pub scan_type: ScanType,
    /// The provider defines this only while the device is claimed.
    pub stages: Option<u32>,
}

/// Capture this with the selected finger when a deliberate action starts.
/// No constructor accepts an app-supplied account or reader pathname.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub(super) uid: u32,
    pub(super) owner: String,
    pub(super) path: String,
    pub(super) revision: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub target: Target,
    pub reader: Reader,
    pub enrolled: Vec<Finger>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Dormant,
    Reading,
    Ready,
    Enrolling {
        finger: Finger,
    },
    Deleting {
        finger: Finger,
    },
    Stopping,
    Unavailable,
    Locked,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnrollStatus {
    Started,
    StagePassed,
    RetryScan,
    SwipeTooShort,
    NotCentered,
    RemoveAndRetry,
    Completed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub status: EnrollStatus,
    pub stages_passed: u32,
    pub stages_total: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    ServiceUnavailable,
    NoReader,
    Unsupported,
    PermissionDenied,
    Busy,
    Locked,
    SessionUnavailable,
    OwnerLost,
    ReaderChanged,
    /// fprintd offers more than one reader, so the page cannot know which one
    /// the person is touching.
    SeveralReaders,
    AccountChanged,
    StaleSelection,
    Cancelled,
    InvalidReply,
    Transport,
    EnrollFailed,
    StorageFull,
    Duplicate,
    Disconnected,
    /// The provider refused, under this exact D-Bus error name.
    Provider(String),
}
impl Failure {
    /// Whether the reader and the fingers read from it can no longer be relied on. Every other
    /// failure is about one attempt, which the person can repeat or change at once.
    pub(super) fn loses_reader(&self) -> bool {
        match self {
            Self::Busy
            | Self::PermissionDenied
            | Self::StaleSelection
            | Self::Cancelled
            | Self::EnrollFailed
            | Self::StorageFull
            | Self::Duplicate
            | Self::Provider(_) => false,
            Self::ServiceUnavailable
            | Self::NoReader
            | Self::Unsupported
            | Self::Locked
            | Self::SessionUnavailable
            | Self::OwnerLost
            | Self::ReaderChanged
            | Self::SeveralReaders
            | Self::AccountChanged
            | Self::InvalidReply
            | Self::Transport
            | Self::Disconnected => true,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub phase: Phase,
    pub snapshot: Option<Snapshot>,
    pub progress: Option<Progress>,
    pub failure: Option<Failure>,
}

#[derive(Clone, Debug)]
pub(super) enum Operation {
    Refresh {
        revision: u64,
    },
    Enroll {
        target: Target,
        finger: Finger,
        revision: u64,
    },
    Delete {
        target: Target,
        finger: Finger,
        revision: u64,
    },
}
impl Operation {
    pub(super) fn revision(&self) -> u64 {
        match self {
            Self::Refresh { revision }
            | Self::Enroll { revision, .. }
            | Self::Delete { revision, .. } => *revision,
        }
    }
    pub(super) fn expected(&self) -> Option<&Target> {
        match self {
            Self::Refresh { .. } => None,
            Self::Enroll { target, .. } | Self::Delete { target, .. } => Some(target),
        }
    }
}
