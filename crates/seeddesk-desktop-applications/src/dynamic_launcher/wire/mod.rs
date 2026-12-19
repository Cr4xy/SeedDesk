//! Bounded helper-to-generation launcher protocol. Identity is attached by the
//! broker; no field in this envelope authenticates a caller.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

pub const SERVICE: &str = "dynamic_launcher";
pub const VERSION: u32 = 1;
/// Fixed native default APPLICATION recipes; WEBAPP stays unsupported.
pub const SUPPORTED_LAUNCHER_TYPES: u32 = 1;
pub const MAX_CHUNK_BYTES: usize = 8 * 1024;
pub const MAX_ICON_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_ENTRY_BYTES: usize = 64 * 1024;

/// `bus_epoch` is made once by the trusted public helper; `sender` comes from
/// its authenticated D-Bus header. Policy combines both with broker facts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub service: String,
    pub version: u32,
    pub bus_epoch: String,
    pub sender: String,
    pub call: Call,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlobKind {
    Icon,
    DesktopEntry,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Call {
    Capabilities,
    /// A retained authenticated subscription, closed to revoke transient work.
    WatchOwner,
    BeginUpload {
        kind: BlobKind,
        bytes: u32,
    },
    Upload {
        transfer: String,
        offset: u32,
        bytes: Vec<u8>,
    },
    AbortUpload {
        transfer: String,
    },
    PrepareInstall {
        request_handle: String,
        parent_window: String,
        name: String,
        icon_transfer: String,
        launcher_type: u32,
        target: Option<String>,
        editable_name: bool,
        editable_icon: bool,
        modal: bool,
    },
    Install {
        token: String,
        desktop_file_id: String,
        entry_transfer: String,
    },
    Uninstall {
        desktop_file_id: String,
    },
    GetDesktopEntry {
        desktop_file_id: String,
    },
    GetIcon {
        desktop_file_id: String,
    },
    ReadBlob {
        transfer: String,
        offset: u32,
    },
    ReleaseBlob {
        transfer: String,
    },
    Launch {
        desktop_file_id: String,
        activation_token: Option<String>,
    },
    CancelRequest {
        request_handle: String,
    },
    OwnerLost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    Cancelled,
    InvalidArgument,
    NotAllowed,
    Unsupported,
    Limit,
    NotFound,
    SourceChanged,
    Conflict,
    Transport,
    Unconfirmed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    /// Retained transport is acknowledged while current source IO completes.
    /// Operations wait for fresh OwnerWatching; this grants no authority.
    OwnerRevalidating,
    /// Sent as a service event; the internal registration remains open.
    OwnerWatching,
    Capabilities {
        supported_launcher_types: u32,
    },
    UploadReady {
        transfer: String,
    },
    Uploaded {
        next_offset: u32,
    },
    Prepared {
        name: String,
        token: String,
    },
    /// This is an owned-file receipt, never a desktop preference write ID.
    Installed {
        receipt: String,
    },
    Uninstalled {
        receipt: String,
    },
    DesktopEntry {
        transfer: String,
        bytes: u32,
    },
    Icon {
        transfer: String,
        bytes: u32,
        format: String,
        size: u32,
    },
    Blob {
        offset: u32,
        bytes: Vec<u8>,
        done: bool,
    },
    Launched,
    Released,
    Refused {
        reason: Failure,
    },
}

fn opaque(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':'))
}

// Approval adds a persisted serial to unpredictable token entropy. This is a
// wire shape check only; the authority still authenticates and consumes it.
fn install_token(value: &str) -> bool {
    value.split_once('.').is_some_and(|(serial, entropy)| {
        serial.len() == 16
            && serial
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && serial != "0000000000000000"
            && (16..=128).contains(&entropy.len())
            && entropy
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    })
}

fn desktop_file_id(value: &str) -> bool {
    value.len() <= 255
        && value.ends_with(".desktop")
        && value.len() > ".desktop".len()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn bounded_text(value: &str, maximum: usize) -> bool {
    value.len() <= maximum && !value.chars().any(char::is_control)
}

fn sender(value: &str) -> bool {
    value.len() <= 255
        && value.strip_prefix(':').is_some_and(|name| {
            name.split('.').count() >= 2
                && name.split('.').all(|part| {
                    !part.is_empty()
                        && part
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                })
        })
}

fn request_path(value: &str) -> bool {
    value.len() <= 1024
        && value
            .strip_prefix("/org/freedesktop/portal/desktop/request/")
            .is_some_and(|tail| {
                tail.split('/').count() == 2
                    && tail.split('/').all(|part| {
                        !part.is_empty()
                            && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    })
            })
}

impl Envelope {
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let encoded = serde_json::to_vec(self)?;
        if encoded.len() > seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES {
            bail!("launcher policy message exceeds its byte budget");
        }
        Ok(encoded)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES {
            bail!("launcher policy message exceeds its byte budget");
        }
        let decoded: Self = serde_json::from_slice(bytes)?;
        decoded.validate()?;
        Ok(decoded)
    }

    pub fn validate(&self) -> Result<()> {
        if self.service != SERVICE || self.version != VERSION || !opaque(&self.bus_epoch) {
            bail!("unsupported launcher policy envelope");
        }
        if !sender(&self.sender) {
            bail!("invalid launcher policy sender");
        }
        let valid = match &self.call {
            Call::Capabilities | Call::WatchOwner | Call::OwnerLost => true,
            Call::BeginUpload { kind, bytes } => {
                let maximum = match kind {
                    BlobKind::Icon => MAX_ICON_BYTES,
                    BlobKind::DesktopEntry => MAX_ENTRY_BYTES,
                };
                *bytes > 0 && (*bytes as usize) <= maximum
            }
            Call::Upload {
                transfer,
                offset,
                bytes,
            } => {
                opaque(transfer)
                    && !bytes.is_empty()
                    && bytes.len() <= MAX_CHUNK_BYTES
                    && usize::try_from(*offset).is_ok_and(|offset| {
                        offset
                            .checked_add(bytes.len())
                            .is_some_and(|end| end <= MAX_ICON_BYTES)
                    })
            }
            Call::AbortUpload { transfer }
            | Call::ReleaseBlob { transfer }
            | Call::ReadBlob { transfer, .. } => opaque(transfer),
            Call::PrepareInstall {
                request_handle,
                parent_window,
                name,
                icon_transfer,
                launcher_type,
                target,
                ..
            } => {
                request_path(request_handle)
                    && bounded_text(parent_window, 4096)
                    && !name.is_empty()
                    && bounded_text(name, 4096)
                    && opaque(icon_transfer)
                    && matches!(*launcher_type, 1 | 2)
                    && target
                        .as_ref()
                        .is_none_or(|target| bounded_text(target, 8192))
            }
            Call::Install {
                token,
                desktop_file_id: id,
                entry_transfer,
            } => install_token(token) && desktop_file_id(id) && opaque(entry_transfer),
            Call::Uninstall {
                desktop_file_id: id,
            }
            | Call::GetDesktopEntry {
                desktop_file_id: id,
            }
            | Call::GetIcon {
                desktop_file_id: id,
            } => desktop_file_id(id),
            Call::Launch {
                desktop_file_id: id,
                activation_token,
            } => {
                desktop_file_id(id)
                    && activation_token
                        .as_ref()
                        .is_none_or(|token| !token.is_empty() && bounded_text(token, 4096))
            }
            Call::CancelRequest { request_handle } => request_path(request_handle),
        };
        if !valid {
            bail!("invalid launcher policy operation");
        }
        Ok(())
    }
}

impl Reply {
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let encoded = serde_json::to_vec(self)?;
        if encoded.len() > seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES {
            bail!("launcher policy reply exceeds its byte budget");
        }
        Ok(encoded)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES {
            bail!("launcher policy reply exceeds its byte budget");
        }
        let reply: Self = serde_json::from_slice(bytes)?;
        reply.validate()?;
        Ok(reply)
    }

    pub fn validate(&self) -> Result<()> {
        let valid = match self {
            Self::Capabilities {
                supported_launcher_types,
            } => supported_launcher_types & !3 == 0,
            Self::UploadReady { transfer } => opaque(transfer),
            Self::Uploaded { next_offset } => *next_offset as usize <= MAX_ICON_BYTES,
            Self::Prepared { name, token } => {
                !name.is_empty() && bounded_text(name, 4096) && install_token(token)
            }
            Self::Installed { receipt } | Self::Uninstalled { receipt } => opaque(receipt),
            Self::DesktopEntry { transfer, bytes } => {
                opaque(transfer) && *bytes > 0 && *bytes as usize <= MAX_ENTRY_BYTES
            }
            Self::Icon {
                transfer,
                bytes,
                format,
                size,
            } => {
                opaque(transfer)
                    && *bytes > 0
                    && *bytes as usize <= MAX_ICON_BYTES
                    && format == "png"
                    && (1..=512).contains(size)
            }
            Self::Blob {
                offset,
                bytes,
                done,
            } => {
                bytes.len() <= MAX_CHUNK_BYTES
                    && (!bytes.is_empty() || *done)
                    && (*offset as usize)
                        .checked_add(bytes.len())
                        .is_some_and(|end| end <= MAX_ICON_BYTES)
            }
            Self::OwnerRevalidating
            | Self::OwnerWatching
            | Self::Launched
            | Self::Released
            | Self::Refused { .. } => true,
        };
        if !valid {
            bail!("invalid launcher policy reply");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
