//! Exact private-bus endpoint publication. This is broker provenance data,
//! independent of every service protocol carried over the registered bus.
use super::*;
use std::os::unix::net::UnixStream;

pub(super) const REGISTER_LAUNCH_BUS: u8 = 1 << 4;
const MAX_REGISTRATION_BYTES: usize = 1024;
const MAX_ANSWER_BYTES: usize = 512;
const MAX_REASON_BYTES: usize = 256;
pub const REGISTERED_ANSWER: &[u8] = b"registered";
const LEGACY_UNVERIFIED_ANSWER: &[u8] = b"unverified";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    pub socket: Vec<u8>,
    pub guid: String,
}

impl Registration {
    pub fn validate(&self) -> Result<()> {
        let path = Path::new(std::ffi::OsStr::from_bytes(&self.socket));
        anyhow::ensure!(
            !self.socket.is_empty()
                && self.socket.len() <= 107
                && self.socket[0] == b'/'
                && !self.socket.contains(&0)
                && path
                    .components()
                    .skip(1)
                    .all(|part| matches!(part, std::path::Component::Normal(_))),
            "invalid private bus socket name"
        );
        anyhow::ensure!(
            self.guid.len() == 32 && self.guid.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "invalid private bus GUID"
        );
        Ok(())
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        anyhow::ensure!(
            bytes.len() <= MAX_REGISTRATION_BYTES,
            "oversized bus registration"
        );
        let registration: Self = serde_json::from_slice(bytes)?;
        registration.validate()?;
        Ok(registration)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchBusRefusalKind {
    /// Transient broker launch-worker contention; retrying after a bounded pause may succeed.
    Busy,
    DescriptorsExhausted,
    InvalidRegistration,
    AlreadyRegistered,
    LaunchEnded,
    VerificationFailed,
}

impl LaunchBusRefusalKind {
    #[must_use]
    pub const fn is_retryable(self) -> bool {
        matches!(self, Self::Busy)
    }

    #[must_use]
    pub const fn default_reason(self) -> &'static str {
        match self {
            Self::Busy => "too many programs are starting at once",
            Self::DescriptorsExhausted => "SeedDesk has no free file descriptors left",
            Self::InvalidRegistration => "the private bus registration request was invalid",
            Self::AlreadyRegistered => "this launch already registered a private bus",
            Self::LaunchEnded => "the launch or its private bus ended before verification finished",
            Self::VerificationFailed => "SeedDesk could not verify the private bus connection",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchBusRefusal {
    pub kind: LaunchBusRefusalKind,
    pub reason: String,
}

impl LaunchBusRefusal {
    pub fn new(kind: LaunchBusRefusalKind, reason: impl Into<String>) -> Result<Self> {
        let refusal = Self {
            kind,
            reason: reason.into(),
        };
        refusal.validate()?;
        Ok(refusal)
    }

    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            !self.reason.trim().is_empty()
                && self.reason.len() <= MAX_REASON_BYTES
                && !self.reason.bytes().any(|byte| byte < 0x20 || byte == 0x7f),
            "invalid private bus refusal reason"
        );
        Ok(())
    }
}

/// Legacy b"unverified" is still accepted on decode for older broker compatibility.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchBusAnswer {
    Registered,
    Busy(LaunchBusRefusal),
    Refused(LaunchBusRefusal),
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
enum WireRefusal {
    Busy {
        reason: String,
    },
    Refused {
        kind: LaunchBusRefusalKind,
        reason: String,
    },
}

impl LaunchBusAnswer {
    pub fn encode(&self) -> Result<Vec<u8>> {
        match self {
            Self::Registered => Ok(REGISTERED_ANSWER.to_vec()),
            Self::Busy(refusal) => {
                anyhow::ensure!(
                    refusal.kind == LaunchBusRefusalKind::Busy,
                    "busy private bus answer must have Busy kind"
                );
                refusal.validate()?;
                let encoded = serde_json::to_vec(&WireRefusal::Busy {
                    reason: refusal.reason.clone(),
                })?;
                anyhow::ensure!(
                    encoded.len() <= MAX_ANSWER_BYTES,
                    "oversized private bus registration answer"
                );
                Ok(encoded)
            }
            Self::Refused(refusal) => {
                anyhow::ensure!(
                    refusal.kind != LaunchBusRefusalKind::Busy,
                    "permanent private bus refusal cannot have Busy kind"
                );
                refusal.validate()?;
                let encoded = serde_json::to_vec(&WireRefusal::Refused {
                    kind: refusal.kind,
                    reason: refusal.reason.clone(),
                })?;
                anyhow::ensure!(
                    encoded.len() <= MAX_ANSWER_BYTES,
                    "oversized private bus registration answer"
                );
                Ok(encoded)
            }
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes == REGISTERED_ANSWER {
            return Ok(Self::Registered);
        }
        if bytes == LEGACY_UNVERIFIED_ANSWER {
            return Ok(Self::Refused(LaunchBusRefusal {
                kind: LaunchBusRefusalKind::VerificationFailed,
                reason: LaunchBusRefusalKind::VerificationFailed
                    .default_reason()
                    .to_owned(),
            }));
        }
        anyhow::ensure!(
            bytes.len() <= MAX_ANSWER_BYTES,
            "invalid private bus registration answer"
        );
        let wire: WireRefusal = serde_json::from_slice(bytes)
            .map_err(|_| anyhow::anyhow!("invalid private bus registration answer"))?;
        match wire {
            WireRefusal::Busy { reason } => {
                let refusal = LaunchBusRefusal {
                    kind: LaunchBusRefusalKind::Busy,
                    reason,
                };
                refusal.validate()?;
                Ok(Self::Busy(refusal))
            }
            WireRefusal::Refused { kind, reason } => {
                anyhow::ensure!(
                    kind != LaunchBusRefusalKind::Busy,
                    "invalid private bus registration answer"
                );
                let refusal = LaunchBusRefusal { kind, reason };
                refusal.validate()?;
                Ok(Self::Refused(refusal))
            }
        }
    }
}

/// Dropping this control lease revokes the endpoint even if a fork inherited the bus socket.
pub struct LaunchBusRegistration {
    _connection: ClientConnection,
}

impl std::fmt::Debug for LaunchBusRegistration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LaunchBusRegistration")
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub enum LaunchBusRegistrationOutcome {
    Registered(LaunchBusRegistration),
    Busy(LaunchBusRefusal),
    Refused(LaunchBusRefusal),
}

/// Broker takes exclusive I/O ownership of socket (must be Hello-complete with no unread replies);
/// do not read or reuse it.
pub fn register_launch_bus(
    relay: &Path,
    socket: &UnixStream,
    path: &Path,
    guid: &str,
    timeout: Duration,
) -> Result<LaunchBusRegistrationOutcome> {
    let registration = Registration {
        socket: path.as_os_str().as_bytes().to_vec(),
        guid: guid.to_owned(),
    };
    registration.validate()?;
    let body = serde_json::to_vec(&registration)?;
    let mut packet = encoded_packet(&body, 1, None, false)?;
    packet[..8].copy_from_slice(PROCESS_WIRE_MAGIC);
    packet[13] = REGISTER_LAUNCH_BUS;
    packet.splice(HEADER_BYTES..HEADER_BYTES, 0_u64.to_le_bytes());
    let connection = open_connection(relay, timeout, None)?;
    send_encoded_packet(connection.as_raw_fd(), &packet, Some(socket.as_raw_fd()))?;
    wait_fd_watched(
        connection.as_raw_fd(),
        libc::POLLIN,
        SERVICE_CALL,
        timeout,
        None,
    )?;
    let answer = receive_answer(&connection).context("read private bus registration answer")?;
    match LaunchBusAnswer::decode(&answer)? {
        LaunchBusAnswer::Registered => Ok(LaunchBusRegistrationOutcome::Registered(
            LaunchBusRegistration {
                _connection: connection,
            },
        )),
        LaunchBusAnswer::Busy(refusal) => Ok(LaunchBusRegistrationOutcome::Busy(refusal)),
        LaunchBusAnswer::Refused(refusal) => Ok(LaunchBusRegistrationOutcome::Refused(refusal)),
    }
}

#[cfg(test)]
#[path = "launch_bus_tests.rs"]
mod tests;
