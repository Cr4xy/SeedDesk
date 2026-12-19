//! Descriptor handoff and bounded, nonsecret native startup receipts.
use super::*;
use seeddesk_core::spawner::{ChildCommand, ChildValue, Slot};
use serde::{Deserialize, Serialize};
use std::{
    io,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
        unix::{net::UnixStream, process::ExitStatusExt},
    },
    process::ExitStatus,
};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Supervisor,
    Native,
    Packages,
    PrivateBus,
    Daemon,
    Projection,
    Descriptor,
    Libraries,
    Monitor,
    Discovery,
    Serving,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Component {
    PrivateBus,
    GvfsDaemon,
    Projection,
}
impl Component {
    pub fn failure(self, status: i32) -> Failure {
        let name = match self {
            Self::PrivateBus => "private device bus",
            Self::GvfsDaemon => "GVfs daemon",
            Self::Projection => "file bridge",
        };
        Failure {
            kind: FailureKind::Disconnected,
            message: format!("The {name} ended. Refresh the source list to restart it."),
            native: Some(NativeFailure {
                domain: "linux-wait-status".into(),
                code: status,
            }),
        }
    }
}
impl Phase {
    fn description(self) -> &'static str {
        match self {
            Self::Supervisor => "starting the connection supervisor",
            Self::Native => "starting the native worker",
            Self::Packages => "checking the distribution GVfs components",
            Self::PrivateBus => "starting the private device bus",
            Self::Daemon => "starting the GVfs daemon",
            Self::Projection => "starting the file bridge",
            Self::Descriptor => "confirming the inherited FUSE descriptor",
            Self::Libraries => "loading the native GIO operations",
            Self::Monitor => "creating the native device monitor",
            Self::Discovery => "starting native device discovery",
            Self::Serving => "serving the shared connection",
        }
    }
}

pub struct Receipt {
    pub phase: Phase,
    pub specific: bool,
    pub status: Option<i32>,
    pub component: Option<Component>,
    pub ever_ready: bool,
}
impl Default for Receipt {
    fn default() -> Self {
        Self {
            phase: Phase::Supervisor,
            specific: false,
            status: None,
            component: None,
            ever_ready: false,
        }
    }
}
impl Receipt {
    pub fn context(&self, mut failure: Failure) -> Failure {
        failure.message = format!("While {}: {}", self.phase.description(), failure.message);
        failure
    }
    pub fn failure(&self) -> Failure {
        let mut failure = Failure::new(
            FailureKind::Disconnected,
            format!(
                "The connection owner stopped while {}. Refresh the source list to restart it.",
                self.phase.description()
            ),
        );
        if let Some(status) = self.status {
            // This is the actual waitpid status, including signal termination;
            // it is never interpreted as a package or device failure.
            failure.native = Some(NativeFailure {
                domain: "linux-wait-status".into(),
                code: status,
            });
        }
        failure
    }
}

pub fn inherit<'a>(command: &mut ChildCommand<'a>, control: BorrowedFd<'a>, fuse: BorrowedFd<'a>) {
    command
        .env("SEEDDESK_GVFS_PARENT", std::process::id().to_string())
        .env(
            "SEEDDESK_GVFS_CONTROL",
            ChildValue::number(Slot::GVFS_CONTROL),
        )
        .env("SEEDDESK_GVFS_FUSE", ChildValue::number(Slot::FUSE_DEVICE))
        .inherit(control, Slot::GVFS_CONTROL)
        .inherit(fuse, Slot::FUSE_DEVICE);
}

pub fn take_descriptors() -> anyhow::Result<(UnixStream, OwnedFd)> {
    let control: i32 = std::env::var("SEEDDESK_GVFS_CONTROL")?.parse()?;
    let fuse: i32 = std::env::var("SEEDDESK_GVFS_FUSE")?.parse()?;
    if control != Slot::GVFS_CONTROL.number() || fuse != Slot::FUSE_DEVICE.number() {
        anyhow::bail!("invalid inherited connection descriptors");
    }
    // SAFETY: the parent transferred these distinct descriptors exactly once
    // into this dedicated child; neither has another owner in this process.
    Ok(unsafe { (UnixStream::from_raw_fd(control), OwnedFd::from_raw_fd(fuse)) })
}

pub fn phase(control: &mut UnixStream, phase: Phase) -> anyhow::Result<()> {
    wire::write_frame(
        control,
        &Event::Starting { phase },
        None,
        &wire::FRAME_CLOCK,
    )
    .map_err(anyhow::Error::msg)
}

pub fn supervise(
    command: ChildCommand<'_>,
    parent: u32,
    mut control: UnixStream,
    fuse: OwnedFd,
) -> anyhow::Result<i32> {
    phase(&mut control, Phase::Supervisor)?;
    crate::sshfs_helper::supervise(parent, move || {
        let mut command = command;
        inherit(&mut command, control.as_fd(), fuse.as_fd());
        let started = command.prepare().and_then(|prepared| prepared.spawn());
        drop(command);
        drop((control, fuse));
        started
    })
}

pub fn native_descriptors() -> anyhow::Result<(UnixStream, OwnedFd)> {
    let (mut control, fuse) = take_descriptors()?;
    phase(&mut control, Phase::Native)?;
    // SAFETY: these retained descriptors are live. Checking every fcntl
    // prevents unrelated GLib/bus children from retaining a failed handoff.
    for fd in [control.as_raw_fd(), fuse.as_raw_fd()] {
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    Ok((control, fuse))
}

pub fn report(control: &mut UnixStream, failure: Failure) -> anyhow::Result<()> {
    wire::write_frame(control, &Event::Failed(failure), None, &wire::FRAME_CLOCK)
        .map_err(anyhow::Error::msg)
}

impl Service {
    pub fn native_failed(&mut self, failure: Failure, component: Option<Component>) {
        if !self.native_receipt.specific {
            self.native_receipt.specific = true;
            self.native_receipt.component = component;
            let failure = if matches!(self.readiness, Readiness::Starting) {
                self.native_receipt.context(failure)
            } else {
                failure
            };
            self.lost(failure);
        }
    }
    pub fn control_ended(&mut self) {
        if !self.native_receipt.specific {
            self.lost(self.native_receipt.failure());
            self.changed();
        }
    }
    pub fn helper_ended(&mut self, status: ExitStatus) {
        self.native_receipt.status = Some(status.into_raw());
        self.control_ended();
    }
}
