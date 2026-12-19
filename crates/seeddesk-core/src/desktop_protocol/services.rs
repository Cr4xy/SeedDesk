use super::*;
use anyhow::ensure;

/// Max pending app-originated service calls held by the broker; EstablishDesktopServiceSubscription
/// moves passive streams to a separate budget, while progress messages alone never release
/// admission.
pub const MAX_DESKTOP_SERVICE_REQUESTS: usize = 16;
/// Max opaque payload per service call/answer (keeps state round trips small under a hostile
/// caller); frame and image bytes deliberately never use this path.
pub const MAX_DESKTOP_SERVICE_MESSAGE_BYTES: usize = 64 * 1024;
/// A single generic service call may offer one destination descriptor.  One
/// descriptor is enough for a byte stream or a still image, and refusing more
/// keeps descriptor ownership unambiguous on every error path.
pub const MAX_DESKTOP_SERVICE_FILE_DESCRIPTORS: usize = 1;
/// Max concurrent non-interactive background jobs; reserved for bounded media/file work off the
/// desktop request loop, not general app launches with unbounded lifetimes.
pub const MAX_BACKGROUND_JOBS: usize = 4;
pub const MIN_BACKGROUND_JOB_TIMEOUT_MILLIS: u64 = 1_000;
pub const MAX_BACKGROUND_JOB_TIMEOUT_MILLIS: u64 = 5 * 60 * 1_000;
/// Validates the deadline on a registered background job. Both sides call
/// this before a process starts; a deadline outside the closed range is an
/// invalid request rather than a value the broker silently changes.
pub fn validate_background_job_timeout(timeout_millis: u64) -> Result<()> {
    if !(MIN_BACKGROUND_JOB_TIMEOUT_MILLIS..=MAX_BACKGROUND_JOB_TIMEOUT_MILLIS)
        .contains(&timeout_millis)
    {
        bail!(
            "a background job timeout is {MIN_BACKGROUND_JOB_TIMEOUT_MILLIS} to \
             {MAX_BACKGROUND_JOB_TIMEOUT_MILLIS} milliseconds, not {timeout_millis}"
        );
    }
    Ok(())
}
/// Cap on `/proc`-derived program descriptions so installer-chosen paths cannot bloat consent
/// prompts or durable state across generation reloads.
pub const MAX_DESKTOP_SERVICE_PROGRAM_BYTES: usize = 256;

/// Kernel-authenticated process description for UI display only (even when launch identity is
/// withheld); carries no authority—scoping and revocation belong solely to
/// [`DesktopApplicationInstance`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopServiceProcess {
    pub pid: u32,
    /// Kernel process start time in clock ticks. This lets a trusted relay
    /// confirm that a description still names the process whose callback it
    /// authenticated, rather than a later reuse of the same PID.
    pub start_ticks: u64,
    /// The file the kernel records the process as running. When that cannot be
    /// read it is instead the command name the process chose for itself, in
    /// brackets so it can never be mistaken for a path.
    pub program: String,
}

/// Immutable policy data attached by the generation to one broker-owned
/// launch. It is returned only on that launch's authenticated service calls.
/// The broker checks its size and never interprets its keys or values.
pub type ApplicationServiceContext = BTreeMap<String, String>;

#[must_use]
pub fn valid_application_service_context(context: &ApplicationServiceContext) -> bool {
    context.len() <= 8
        && context.iter().all(|(key, value)| {
            !key.is_empty()
                && key.len() <= 64
                && key
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
                && !value.is_empty()
                && value.len() <= 256
                && !value.chars().any(char::is_control)
        })
}

/// Kernel-authenticated socket peer and delegated caller captured at call admission (e.g. portal
/// helper vs. requester); later process lookups cannot recover the caller or launch membership.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopServiceOrigin {
    /// Socket-credential peer (often a relay helper, not the requester). Always-relayed services
    /// must read `delegated` and report unknown if absent—never attribute `peer` to the caller.
    pub peer: DesktopServiceProcess,
    /// The process the relay header named, when the broker could read it. This
    /// is the program that asked.
    pub delegated: Option<DesktopServiceProcess>,
    /// The launch whose private bus admitted the peer, when the peer descends
    /// from one the broker still owns. This survives the peer's own launch
    /// ancestry being unrecoverable, which is exactly when it is worth saying.
    pub bus_application_id: Option<String>,
    /// Bounded generation-declared data from the authenticated launch, never
    /// from the service payload or a client surface's claimed application ID.
    #[serde(default)]
    pub service_context: ApplicationServiceContext,
    /// Root-owned, non-user-writable executable path outside any sandbox; guarantees the file
    /// wasn't replaced, not its loaded libraries. Ties remembered screen-sharing choices with a
    /// one-time key only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_program: Option<String>,
    /// Verified sandboxed repo app or Flatpak; mutually exclusive with installed_program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confined_application: Option<Box<ConfinedApplication>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConfinedApplication {
    /// A repository application in SeedDesk's app sandbox: the registry id of
    /// its launch and the sandbox application id that launch carries.
    Sandboxed {
        application_id: String,
        sandbox_id: String,
    },
    /// A Flatpak, by the application id its sandbox metadata names.
    Flatpak { application_id: String },
}

impl ConfinedApplication {
    #[must_use]
    pub fn is_bounded(&self) -> bool {
        let text = |value: &str| {
            !value.is_empty()
                && value.len() <= MAX_DESKTOP_SERVICE_PROGRAM_BYTES
                && !value.chars().any(char::is_control)
        };
        match self {
            Self::Sandboxed {
                application_id,
                sandbox_id,
            } => {
                text(application_id) && crate::app_sandbox_launch::valid_application_id(sandbox_id)
            }
            Self::Flatpak { application_id } => {
                crate::app_sandbox_launch::valid_application_id(application_id)
            }
        }
    }
}

impl DesktopServiceOrigin {
    /// Checks every string is within broker bounds; generations re-validate this on restore since
    /// durable state outlives the broker that wrote it.
    #[must_use]
    pub fn is_bounded(&self) -> bool {
        let program = |process: &DesktopServiceProcess| {
            process.pid != 0
                && !process.program.is_empty()
                && process.program.len() <= MAX_DESKTOP_SERVICE_PROGRAM_BYTES
                && !process.program.chars().any(char::is_control)
        };
        valid_application_service_context(&self.service_context)
            && self
                .installed_program
                .as_deref()
                .is_none_or(valid_installed_program)
            && self
                .confined_application
                .as_deref()
                .is_none_or(ConfinedApplication::is_bounded)
            && (self.installed_program.is_none() || self.confined_application.is_none())
            && program(&self.peer)
            && self.delegated.as_ref().is_none_or(program)
            && self.bus_application_id.as_ref().is_none_or(|application| {
                !application.is_empty()
                    && application.len() <= MAX_DESKTOP_SERVICE_PROGRAM_BYTES
                    && !application.chars().any(char::is_control)
            })
    }
}
#[must_use]
pub fn valid_installed_program(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= MAX_DESKTOP_SERVICE_PROGRAM_BYTES
        && !path.chars().any(char::is_control)
}

/// Outcome class of a background job; output is discarded to keep user content out of the protocol
/// while letting generations preserve drafts on failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundJobOutcome {
    Completed,
    Failed,
    TimedOut,
}

#[cfg(test)]
mod context_tests {
    use super::*;
    #[test]
    fn application_service_context_is_small_plain_data_with_no_policy_keys() {
        let mut context = ApplicationServiceContext::new();
        assert!(valid_application_service_context(&context));
        context.insert("future_policy".into(), "Future application".into());
        assert!(valid_application_service_context(&context));
        context.insert("future_policy".into(), "x".repeat(257));
        assert!(!valid_application_service_context(&context));
        context.insert("future_policy".into(), "hidden\nlabel".into());
        assert!(!valid_application_service_context(&context));
        context = (0..9)
            .map(|i| (format!("key_{i}"), "value".into()))
            .collect();
        assert!(!valid_application_service_context(&context));
        context = ApplicationServiceContext::from([("bad.key".into(), "value".into())]);
        assert!(!valid_application_service_context(&context));
    }
}

/// Socket registrations have one endpoint per authenticated request, with a
/// small per-owner limit so one launch cannot occupy the whole broker.
pub const MAX_SERVICE_SOCKET_LEASES: usize = 16;
pub const MAX_SERVICE_SOCKET_LEASES_PER_APPLICATION: usize = 4;

/// Immutable broker custody of one connected Unix stream. The id has no
/// meaning outside this session and is never reused, even after revocation.
/// The request remains an authenticated subscription for the lease's lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopServiceSocketLease {
    pub id: u64,
    pub request: u64,
    pub application_instance: DesktopApplicationInstance,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopServiceSocketFailure {
    RequestUnavailable,
    WrongOwner,
    DescriptorUnavailable,
    InvalidSocket,
    Capacity,
    SessionInactive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopServiceSocketOutcome {
    Adopted { lease: DesktopServiceSocketLease },
    Refused { reason: DesktopServiceSocketFailure },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopServiceSocketRevocation {
    Requested,
    RegistrationClosed,
    OwnerExited,
    HelperExited,
    EndpointClosed,
    SessionInactive,
}

/// Validate canonical facts at the restore boundary. A generation observes
/// this inventory; only broker actions can change endpoint ownership.
pub fn validate_service_socket_leases(leases: &[DesktopServiceSocketLease]) -> Result<()> {
    ensure!(
        leases.len() <= MAX_SERVICE_SOCKET_LEASES,
        "too many service socket leases"
    );
    let mut ids = BTreeSet::new();
    let mut requests = BTreeSet::new();
    let mut owners = BTreeMap::new();
    for lease in leases {
        ensure!(
            lease.id != 0 && ids.insert(lease.id),
            "invalid service socket lease id"
        );
        ensure!(
            lease.request != 0 && requests.insert(lease.request),
            "invalid service socket registration"
        );
        ensure!(
            match lease.application_instance {
                DesktopApplicationInstance::Launch { serial } => serial != 0,
                DesktopApplicationInstance::Process { pid, start_ticks } =>
                    pid != 0 && start_ticks != 0,
            },
            "invalid service socket owner"
        );
        let count = owners.entry(lease.application_instance).or_insert(0);
        *count += 1;
        ensure!(
            *count <= MAX_SERVICE_SOCKET_LEASES_PER_APPLICATION,
            "too many service socket leases for one owner"
        );
    }
    Ok(())
}
