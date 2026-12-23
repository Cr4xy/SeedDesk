//! Typed host boundary, shared by the service and its isolated native helper.
use super::wire::*;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeviceFacts {
    pub key: String,
    pub title: String,
    pub uri: String,
    pub transport: Transport,
    pub can_mount: bool,
    pub usb: Option<UsbAddress>,
    pub capabilities: Capabilities,
}
#[derive(Clone, Serialize, Deserialize)]
pub enum Command {
    Discover,
    Mount {
        handle: MountHandle,
        device_key: Option<String>,
        transport: Transport,
        uri: String,
        interactive: bool,
    },
    Unmount {
        ticket: u64,
        handle: MountHandle,
    },
    Enumerate {
        ticket: u64,
        object: ObjectRef,
    },
    Pull {
        handle: Handle,
        source: ObjectRef,
        partial: PathBuf,
    },
    Cancel {
        handle: Handle,
    },
    Answer {
        handle: MountHandle,
        serial: u64,
        answer: AuthAnswer,
    },
    Change {
        ticket: u64,
        object: ObjectRef,
        change: Change,
    },
    /// The source descriptor travels beside this command.
    Write {
        ticket: u64,
        object: ObjectRef,
        length: u64,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Event {
    Starting {
        phase: super::lifecycle::Phase,
    },
    RootConfirmed {
        handle: MountHandle,
        root: PathBuf,
    },
    ImportFinished {
        handle: Handle,
        published: bool,
        failure: Option<Failure>,
    },
    Ready {
        owner: FuseOwner,
    },
    Failed(Failure),
    ChildFailed {
        failure: Failure,
        component: super::lifecycle::Component,
    },
    Devices {
        devices: Vec<DeviceFacts>,
        completeness: Completeness,
    },
    Mounted {
        handle: MountHandle,
        advertised_root: Option<PathBuf>,
        capabilities: Capabilities,
    },
    MountFailed {
        handle: MountHandle,
        retained: bool,
        failure: Failure,
    },
    Gone {
        handle: MountHandle,
    },
    Unmounted {
        ticket: u64,
        handle: MountHandle,
        failure: Option<Failure>,
        #[serde(default)]
        receipt: Option<super::unmount_receipt::NativeResult>,
    },
    /// More of a listing still being read, ahead of its `Enumerated`.
    EnumeratedPart {
        ticket: u64,
        entries: Vec<Entry>,
    },
    /// The end of a listing, with the entries no part carried yet.
    Enumerated {
        ticket: u64,
        enumeration: Enumeration,
    },
    Progress {
        handle: Handle,
        bytes: u64,
        total: Option<u64>,
    },
    Pulled {
        handle: Handle,
        bytes: u64,
        total: Option<u64>,
        failure: Option<Failure>,
    },
    Challenge {
        handle: MountHandle,
        challenge: AuthChallenge,
    },
    /// The backend's terminal answer to one Change or Write.
    Changed {
        ticket: u64,
        failure: Option<Failure>,
    },
}
impl Event {
    pub fn failed(failure: Failure, component: Option<super::lifecycle::Component>) -> Self {
        match component {
            Some(component) => Self::ChildFailed { failure, component },
            None => Self::Failed(failure),
        }
    }
    pub fn terminal(&self) -> bool {
        matches!(self, Self::Failed(_) | Self::ChildFailed { .. })
    }
}
