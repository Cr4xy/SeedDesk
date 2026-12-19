//! Fixed bridge recipe and failures before native GIO or authentication starts.
use super::*;
use seeddesk_core::session_filesystems::Operation;
use std::io;

pub const BRIDGE_NAME: &str = "47376673627269646765736565646465";

pub fn mount_request() -> Operation {
    Operation::Mount {
        name: BRIDGE_NAME.into(),
        subtype: "gvfs".into(),
        read_only: false,
    }
}

#[derive(Clone, Copy)]
pub enum Stage {
    List,
    Retire,
    Mount,
    Confirm,
    SpawnOwner,
}

impl Stage {
    fn message(self) -> &'static str {
        match self {
            Self::List => "The shared filesystem list could not be read",
            Self::Retire => "The previous shared filesystem could not be disconnected",
            Self::Mount => "The shared filesystem could not be connected",
            Self::Confirm => "The shared filesystem was not confirmed",
            Self::SpawnOwner => "The native connection owner could not be started",
        }
    }
}

pub fn failure(stage: Stage, error: &anyhow::Error) -> Failure {
    let io = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<io::Error>());
    let kind = match io {
        Some(error) if error.kind() == io::ErrorKind::PermissionDenied => FailureKind::Permission,
        Some(error)
            if error.kind() == io::ErrorKind::WouldBlock
                || error.raw_os_error() == Some(libc::EBUSY) =>
        {
            FailureKind::Busy
        }
        _ => FailureKind::Io,
    };
    // These errors concern only the fixed bridge, /dev/fuse and our own
    // executable. User transport URIs and authentication never enter here.
    // Retain the actual cause without publishing unbounded or control text.
    let detail = error
        .root_cause()
        .to_string()
        .chars()
        .filter(|c| !c.is_control())
        .take(384)
        .collect::<String>();
    Failure {
        kind,
        message: format!("{}: {detail}", stage.message()),
        native: io
            .and_then(io::Error::raw_os_error)
            .map(|code| NativeFailure {
                domain: "posix-errno".into(),
                code,
            }),
    }
}
