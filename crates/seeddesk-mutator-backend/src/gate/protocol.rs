//! Authenticated build-broker and generation-control wire protocols.

pub use super::broker::fresh_install::FreshInstallArguments;
use super::diagnostic_inputs::DiagnosticInputs;
use crate::BUILD_BROKER_CREDENTIAL_ENV;
use crate::BUILD_BROKER_SOCKET_ENV;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{net::UnixStream, process::ExitStatusExt},
    },
    path::PathBuf,
    time::Duration,
};

/// The one generation-control wire contract, and the largest message either
/// side reads, defined once beside the user application layer's wire, which
/// Settings speaks too.
pub use seeddesk_asset_repositories::user_layer::{
    GENERATION_CONTROL_VERSION, MAX_GENERATION_CONTROL_MESSAGE_BYTES,
};
pub const GENERATION_CONTROL_PATH: &str = seeddesk_core::locations::GENERATION_CONTROL_PATH;
pub const GENERATION_CONTROL_IO_TIMEOUT: Duration = Duration::from_secs(2);

pub const NESTED_VM_MARKER_ENV: &str = "SEEDDESK_MUTATOR_NESTED_VM";
pub const BUILD_BROKER_PROTOCOL_MAGIC: &str = "seeddesk-mutator-build-v2";
/// The longest command line `make focused` hands the broker. Room for any
/// focused Cargo, `make job` or application command an agent writes, and
/// small enough that a request is still read whole before it is judged.
pub const FOCUSED_COMMAND_MAX_BYTES: usize = 4096;
/// 6x multiplier accounts for JSON \u00xx escaping of control bytes before whole-request auth.
pub const BUILD_BROKER_REQUEST_MAX_BYTES: usize =
    6 * FOCUSED_COMMAND_MAX_BYTES + super::diagnostic_inputs::MANIFEST_MAX_BYTES + 1024;
pub const BUILD_BROKER_FRAME_MAX_BYTES: usize = 64 * 1024;
pub const BUILD_BROKER_IO_CHUNK_BYTES: usize = 16 * 1024;
/// Bounds cancel drain so escaped descendants holding descriptors open cannot hang workers.
pub const BUILD_BROKER_CANCEL_DRAIN_MAX_BYTES: usize = 1024 * 1024;
// These bound individual peer I/O operations, never the gate's runtime. A
// low-priority consumer can be descheduled while other chats compile.
pub const BUILD_BROKER_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
pub const BUILD_BROKER_STREAM_TIMEOUT: Duration = Duration::from_secs(60);
pub const BUILD_BROKER_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);
/// How often the broker re-reads the gate's retained output to see whether
/// it is waiting for shared host capacity. The gate repeats that line every
/// half minute, so this is already far more often than the answer changes.
pub const BUILD_BROKER_QUEUE_OBSERVATION_INTERVAL: Duration = Duration::from_secs(1);
pub const BUILD_FRAME_STDOUT: u8 = 1;
pub const BUILD_FRAME_STDERR: u8 = 2;
pub const BUILD_FRAME_STATUS: u8 = 3;
pub const BUILD_FRAME_ERROR: u8 = 4;
pub const BUILD_FRAME_HEARTBEAT: u8 = 5;
pub const BUILD_FRAME_TIMING: u8 = 6;
pub const VM_TEST_CASE_MAX_BYTES: usize = 64;

pub fn running_inside_nested_vm() -> bool {
    std::env::var(NESTED_VM_MARKER_ENV).as_deref() == Ok("1")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VmTestMode {
    Vkms,
    Full,
    Desktop,
    Mutator,
}

impl VmTestMode {
    pub const ALL: [Self; 4] = [Self::Vkms, Self::Full, Self::Desktop, Self::Mutator];

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "vkms" => Some(Self::Vkms),
            "full" => Some(Self::Full),
            "desktop" => Some(Self::Desktop),
            "mutator" => Some(Self::Mutator),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Vkms => "vkms",
            Self::Full => "full",
            Self::Desktop => "desktop",
            Self::Mutator => "mutator",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VmTestCase(String);

impl VmTestCase {
    pub fn parse(value: &str) -> Option<Self> {
        let bytes = value.as_bytes();
        if bytes.is_empty()
            || bytes.len() > VM_TEST_CASE_MAX_BYTES
            || !bytes[0].is_ascii_lowercase()
            || !bytes[bytes.len() - 1].is_ascii_alphanumeric()
            || !bytes
                .iter()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
            || bytes.windows(2).any(|pair| pair == b"--")
        {
            return None;
        }
        Some(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Command line `make focused` runs in the chat's build sandbox, handed to the broker so the
/// broker—not a transient tool handle—owns the wait.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FocusedCommand(String, pub Option<DiagnosticInputs>);

impl FocusedCommand {
    pub fn parse(value: &str) -> Option<Self> {
        (!value.trim().is_empty()
            && value.len() <= FOCUSED_COMMAND_MAX_BYTES
            && !value.contains('\0'))
        .then(|| Self(value.to_owned(), None))
    }

    pub fn with_inputs(mut self, inputs: DiagnosticInputs) -> Result<Self> {
        inputs.validate()?;
        self.1 = Some(inputs);
        Ok(self)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The most repetitions, and the highest first repetition, `make test-vm`
/// takes, as `scripts/test-vm.sh` bounds them.
pub const VM_TEST_REPETITIONS_MAX: u8 = 64;
const VM_TEST_PROFILE_MAX_BYTES: usize = 64;
const VM_TEST_SEED_MAX_BYTES: usize = 64;
const VM_TEST_REVISION_MAX_BYTES: usize = 256;

/// Selection for `make test-vm` besides mode/case; chats without a SeedDesk worktree cannot write
/// the gate checkout to stage a file, so the makefile sends these in the request instead.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VmTestSelection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_first: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<String>,
    /// As the agent wrote it; the broker resolves it to an exact commit in
    /// the checkout the test runs in before anything reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

impl VmTestSelection {
    /// The variables this selection is read from, in the order
    /// [`Self::variables`] answers them.
    pub const VARIABLES: [&'static str; 5] = [
        "VM_REPEAT",
        "VM_REPEAT_FIRST",
        "VM_PROFILE",
        "VM_SEED",
        "VM_REVISION",
    ];

    /// The selection `NAME=value` arguments make, each of
    /// [`Self::VARIABLES`] at most once and an empty value unset, judged for
    /// `case` as `scripts/test-vm.sh` judges it, in its sentences.
    pub fn from_assignments<'a>(
        assignments: impl IntoIterator<Item = &'a str>,
        case: Option<&VmTestCase>,
    ) -> Result<Self> {
        let mut selection = Self::default();
        let mut seen = Vec::new();
        for assignment in assignments {
            let Some((name, value)) = assignment.split_once('=') else {
                bail!("{assignment} is not a NAME=value selection");
            };
            ensure!(
                Self::VARIABLES.contains(&name),
                "make test-vm takes no {name}; it takes VM_MODE, VM_CASE and {}",
                Self::VARIABLES.join(", ")
            );
            ensure!(!seen.contains(&name), "{name} is given twice");
            seen.push(name);
            if value.is_empty() {
                continue;
            }
            match name {
                "VM_REPEAT" => selection.repeat = Some(Self::repetition(name, value)?),
                "VM_REPEAT_FIRST" => selection.repeat_first = Some(Self::repetition(name, value)?),
                "VM_PROFILE" => selection.profile = Some(value.to_owned()),
                "VM_SEED" => selection.seed = Some(value.to_owned()),
                _ => selection.revision = Some(value.to_owned()),
            }
        }
        selection.validate(case)?;
        Ok(selection)
    }

    fn repetition(name: &str, value: &str) -> Result<u8> {
        value
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then_some(value)
            .filter(|value| !value.starts_with('0'))
            .and_then(|value| value.parse::<u8>().ok())
            .filter(|count| (1..=VM_TEST_REPETITIONS_MAX).contains(count))
            .with_context(|| {
                format!("{name} must be a whole number from 1 through {VM_TEST_REPETITIONS_MAX}.")
            })
    }

    /// Whether every value is one `scripts/test-vm.sh` accepts for `case`.
    pub fn validate(&self, case: Option<&VmTestCase>) -> Result<()> {
        for (name, count) in [
            ("VM_REPEAT", self.repeat),
            ("VM_REPEAT_FIRST", self.repeat_first),
        ] {
            if let Some(count) = count {
                ensure!(
                    (1..=VM_TEST_REPETITIONS_MAX).contains(&count),
                    "{name} must be a whole number from 1 through {VM_TEST_REPETITIONS_MAX}."
                );
            }
        }
        if let Some(profile) = &self.profile {
            ensure!(
                profile.len() <= VM_TEST_PROFILE_MAX_BYTES && VmTestCase::parse(profile).is_some(),
                "VM_PROFILE must name a declared machine profile."
            );
        }
        if let Some(seed) = &self.seed {
            ensure!(
                !seed.is_empty()
                    && seed
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
                "VM_SEED must be lowercase hexadecimal."
            );
            ensure!(
                seed.len() <= VM_TEST_SEED_MAX_BYTES,
                "VM_SEED must be at most {VM_TEST_SEED_MAX_BYTES} characters."
            );
        }
        if let Some(revision) = &self.revision {
            ensure!(
                !revision.is_empty()
                    && revision.len() <= VM_TEST_REVISION_MAX_BYTES
                    && !revision.starts_with('-')
                    && !revision.chars().any(char::is_control),
                "VM_REVISION must name a commit reachable in this repository"
            );
        }
        ensure!(
            self.repeat.is_some()
                || (self.repeat_first.is_none() && self.profile.is_none() && self.seed.is_none()),
            "VM_PROFILE, VM_SEED, and VM_REPEAT_FIRST need VM_REPEAT."
        );
        ensure!(
            self.repeat.is_none() || case.is_some(),
            "VM_REPEAT needs the case to repeat: set VM_CASE."
        );
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Pass only broker-resolved exact commits in revision; make would expand arbitrary text.
    pub fn variables(&self) -> Vec<String> {
        [
            self.repeat.map(|count| count.to_string()),
            self.repeat_first.map(|count| count.to_string()),
            self.profile.clone(),
            self.seed.clone(),
            self.revision.clone(),
        ]
        .into_iter()
        .zip(Self::VARIABLES)
        .filter_map(|(value, name)| value.map(|value| format!("{name}={value}")))
        .collect()
    }

    pub fn with_revision(&self, commit: Option<String>) -> Self {
        Self {
            revision: commit,
            ..self.clone()
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TestAllProfileMode {
    Light,
    Heavy,
}

impl TestAllProfileMode {
    pub(in crate::gate) const ALL: [Self; 2] = [Self::Light, Self::Heavy];
}

#[derive(Debug, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum MutatorGenerationControlResponse {
    Activated {
        version: u64,
        candidate_id: String,
        build_id: String,
        activation_token: String,
    },
    Confirmed {
        version: u64,
        candidate_id: String,
        build_id: String,
        activation_token: String,
    },
    Identity {
        version: u64,
        build_id: String,
    },
    UserApplications {
        version: u64,
        applications: Vec<UserApplicationSummary>,
    },
    Rejected {
        version: u64,
        reason: String,
    },
}

pub use seeddesk_asset_repositories::user_layer::UserApplicationSummary;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BuildRequestKind {
    Acceptance,
    FlakeGate,
    /// When false, app/doc-only ranges compose over canonical runtime without fault twins.
    VmLab {
        fault_twins: bool,
    },
    FocusedVm(VmTestMode),
    TestAllProfile(TestAllProfileMode),
    /// Runs `make focused CMD=...` in a build sandbox exposing no more than the agent's own, giving
    /// Test Worker Pool commands a broker-owned attempt to park on.
    FocusedCommand,
    /// The manual fresh-install tool, run with KVM as a diagnostic.
    FreshInstall,
    /// Host-only via Build preview; clients cannot request this and it accepts nothing.
    PreviewBuild,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthenticatedBuildRequest {
    pub fresh: bool,
    /// Runs `make check` with `GATE_PROFILE=1` without altering jobs, proofs, or verdict; valid
    /// only for Acceptance (`TestAllProfile` is its own operation).
    pub profile: bool,
    /// Continue independent pending jobs after a failure, retaining a failed
    /// verdict ([`BuildRequestKind::takes_keep_going`]); a Flake Gate takes no
    /// other option.
    pub keep_going: bool,
    /// Also continue independent VM cases after a failure. Only a Full
    /// Repository diagnostic that keeps going takes it.
    pub vm_keep_going: bool,
    pub kind: BuildRequestKind,
    pub vm_case: Option<VmTestCase>,
    /// A focused VM test's repetitions and revision, when its client sends
    /// them rather than staging them beside the checkout; never empty.
    pub vm_selection: Option<VmTestSelection>,
    pub focused_command: Option<FocusedCommand>,
    pub fresh_install: Option<FreshInstallArguments>,
}

impl AuthenticatedBuildRequest {
    pub const fn plain(kind: BuildRequestKind) -> Self {
        Self {
            fresh: false,
            profile: false,
            keep_going: false,
            vm_keep_going: false,
            kind,
            vm_case: None,
            vm_selection: None,
            focused_command: None,
            fresh_install: None,
        }
    }

    pub fn focused(command: FocusedCommand) -> Self {
        Self {
            focused_command: Some(command),
            ..Self::plain(BuildRequestKind::FocusedCommand)
        }
    }

    /// The Full Repository diagnostic the client's arguments ask for:
    /// `[light|heavy] [--keep-going [--vm-keep-going]]`.
    pub fn test_all_profile(arguments: &[String]) -> Option<Self> {
        let mut words = arguments.iter().map(String::as_str).peekable();
        let mode = match words.peek() {
            Some(&"light") => words.next().map(|_| TestAllProfileMode::Light),
            Some(&"heavy") => words.next().map(|_| TestAllProfileMode::Heavy),
            _ => None,
        }
        .unwrap_or(TestAllProfileMode::Light);
        let keep_going = words.next_if_eq(&"--keep-going").is_some();
        let vm_keep_going = keep_going && words.next_if_eq(&"--vm-keep-going").is_some();
        words.next().is_none().then(|| Self {
            keep_going,
            vm_keep_going,
            ..Self::plain(BuildRequestKind::TestAllProfile(mode))
        })
    }

    /// Whether every option is one the operation takes.
    pub(in crate::gate) const fn options_fit(&self) -> bool {
        (!self.profile || matches!(self.kind, BuildRequestKind::Acceptance))
            && (!self.keep_going || self.kind.takes_keep_going())
            && (!self.vm_keep_going
                || (self.keep_going && matches!(self.kind, BuildRequestKind::TestAllProfile(_))))
    }
}

impl BuildRequestKind {
    const ALL: [Self; 10] = [
        Self::Acceptance,
        Self::FlakeGate,
        Self::VmLab { fault_twins: false },
        Self::VmLab { fault_twins: true },
        Self::FocusedVm(VmTestMode::Vkms),
        Self::FocusedVm(VmTestMode::Full),
        Self::FocusedVm(VmTestMode::Desktop),
        Self::FocusedVm(VmTestMode::Mutator),
        Self::TestAllProfile(TestAllProfileMode::Light),
        Self::TestAllProfile(TestAllProfileMode::Heavy),
    ];

    const fn wire(self) -> &'static str {
        match self {
            Self::Acceptance => "acceptance",
            Self::FlakeGate => "flake_gate",
            Self::VmLab { fault_twins: false } => "vm_lab",
            Self::VmLab { fault_twins: true } => "vm_lab_fault_twins",
            Self::FocusedVm(VmTestMode::Vkms) => "focused_vm_vkms",
            Self::FocusedVm(VmTestMode::Full) => "focused_vm_full",
            Self::FocusedVm(VmTestMode::Desktop) => "focused_vm_desktop",
            Self::FocusedVm(VmTestMode::Mutator) => "focused_vm_mutator",
            Self::TestAllProfile(TestAllProfileMode::Light) => "test_all_profile",
            Self::TestAllProfile(TestAllProfileMode::Heavy) => "test_all_profile_heavy",
            Self::FocusedCommand => "focused_command",
            Self::FreshInstall => "fresh_install",
            Self::PreviewBuild => "preview_build",
        }
    }

    pub(in crate::gate) const fn operation_label(self) -> &'static str {
        match self {
            Self::Acceptance => "check",
            Self::FlakeGate => "Flake Gate",
            Self::VmLab { .. } => "VM lab build",
            Self::FocusedVm(_) => "focused VM test",
            Self::TestAllProfile(_) => "test-all profile",
            Self::FocusedCommand => "focused command",
            Self::FreshInstall => "fresh-install diagnostic",
            Self::PreviewBuild => "preview build",
        }
    }

    /// Whether this operation is a diagnostic: anything but the authoritative
    /// gate and the Flake Gate. A diagnostic never accepts a revision, never
    /// records a proof and never enables Try or Merge, however it ends.
    pub const fn is_diagnostic(self) -> bool {
        !matches!(self, Self::Acceptance | Self::FlakeGate)
    }

    pub(in crate::gate) const fn takes_keep_going(self) -> bool {
        matches!(
            self,
            Self::Acceptance | Self::FlakeGate | Self::TestAllProfile(_)
        )
    }

    /// True if the operation may boot the host-shared provisioned VM image and wait on its builder;
    /// FlakeGate/PreviewBuild/FocusedCommand/VmLab boot no guest, and FreshInstall uses its own
    /// ISO/base cache.
    pub const fn may_boot_the_shared_vm_image(self) -> bool {
        matches!(
            self,
            Self::Acceptance | Self::FocusedVm(_) | Self::TestAllProfile(_)
        )
    }

    /// Includes host-only PreviewBuild so running-record deserialization recognizes it.
    fn from_wire(wire: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .chain([Self::FocusedCommand, Self::FreshInstall, Self::PreviewBuild])
            .find(|kind| kind.wire() == wire)
    }
}

/// Durable diagnostic record for parked waits and restart recovery; re-validated on read with
/// client request rules so stored records cannot ask for more than a client.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticOperation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<DiagnosticInputs>,
    pub operation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_case: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm_selection: Option<VmTestSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fresh_install: Option<FreshInstallArguments>,
}

/// How much of a focused command line a wake or a notice repeats; the
/// retained log's header and the inspection carry all of it.
const DESCRIBED_COMMAND_BYTES: usize = 240;

impl DiagnosticOperation {
    pub fn new(
        kind: BuildRequestKind,
        vm_case: Option<&VmTestCase>,
        vm_selection: Option<&VmTestSelection>,
        command: Option<&FocusedCommand>,
    ) -> Option<Self> {
        kind.is_diagnostic().then(|| Self {
            operation: kind.wire().to_owned(),
            inputs: command.and_then(|command| command.1.clone()),
            vm_case: vm_case.map(|case| case.as_str().to_owned()),
            vm_selection: vm_selection.cloned(),
            command: command.map(|command| command.as_str().to_owned()),
            fresh_install: None,
        })
    }

    pub fn request(&self) -> Result<AuthenticatedBuildRequest> {
        let kind = BuildRequestKind::from_wire(&self.operation)
            .filter(|kind| kind.is_diagnostic() && *kind != BuildRequestKind::PreviewBuild)
            .context(
                "the parked diagnostic names no diagnostic operation a client could ask for",
            )?;
        let vm_case = self
            .vm_case
            .as_deref()
            .map(|case| VmTestCase::parse(case).context("the parked VM case is malformed"))
            .transpose()?;
        let mut focused_command = self
            .command
            .as_deref()
            .map(|command| {
                FocusedCommand::parse(command).context("the parked command line is malformed")
            })
            .transpose()?;
        if let Some(inputs) = &self.inputs {
            let command = focused_command
                .take()
                .context("only a focused command carries diagnostic inputs")?;
            focused_command = Some(command.with_inputs(inputs.clone())?);
        }
        ensure!(
            (vm_case.is_none() && self.vm_selection.is_none())
                || matches!(kind, BuildRequestKind::FocusedVm(_)),
            "only a focused VM test selects a case, repetitions or a revision"
        );
        if let Some(selection) = &self.vm_selection {
            ensure!(
                !selection.is_empty(),
                "the parked VM test's selection is empty"
            );
            selection
                .validate(vm_case.as_ref())
                .context("the parked VM test's selection is malformed")?;
        }
        ensure!(
            focused_command.is_some() == (kind == BuildRequestKind::FocusedCommand),
            "a focused command, and only a focused command, carries a command line"
        );
        ensure!(
            self.fresh_install.is_some() == (kind == BuildRequestKind::FreshInstall),
            "a fresh-install diagnostic, and only that diagnostic, carries fresh-install arguments"
        );
        if let Some(arguments) = &self.fresh_install {
            ensure!(
                FreshInstallArguments::parse(arguments.words().to_vec()).is_some(),
                "the parked fresh-install arguments are malformed"
            );
        }
        Ok(AuthenticatedBuildRequest {
            fresh_install: self.fresh_install.clone(),
            vm_case,
            vm_selection: self.vm_selection.clone(),
            focused_command,
            ..AuthenticatedBuildRequest::plain(kind)
        })
    }

    pub fn validate(&self) -> Result<()> {
        self.request().map(drop)
    }

    pub fn kind(&self) -> Option<BuildRequestKind> {
        BuildRequestKind::from_wire(&self.operation).filter(|kind| kind.is_diagnostic())
    }

    pub fn title(&self) -> &'static str {
        match self.kind() {
            Some(BuildRequestKind::FocusedCommand) => "Focused command",
            Some(BuildRequestKind::FreshInstall) => "Fresh-install diagnostic",
            Some(BuildRequestKind::FocusedVm(_)) => "Focused VM test",
            Some(BuildRequestKind::VmLab { .. }) => "VM lab build",
            Some(BuildRequestKind::TestAllProfile(_)) => "Full Repository diagnostic",
            _ => "Diagnostic",
        }
    }

    pub fn noun(&self) -> &'static str {
        match self.kind() {
            Some(BuildRequestKind::FocusedCommand) => "focused command",
            Some(BuildRequestKind::FreshInstall) => "fresh-install diagnostic",
            Some(BuildRequestKind::FocusedVm(_)) => "focused VM test",
            Some(BuildRequestKind::VmLab { .. }) => "VM lab build",
            Some(BuildRequestKind::TestAllProfile(_)) => "Full Repository diagnostic",
            _ => "diagnostic",
        }
    }

    pub fn describe(&self) -> String {
        let noun = self.noun();
        match (self.kind(), &self.command, &self.vm_case) {
            (_, Some(command), _) => {
                let mut cut = command.len().min(DESCRIBED_COMMAND_BYTES);
                while !command.is_char_boundary(cut) {
                    cut -= 1;
                }
                let ellipsis = if cut < command.len() { "…" } else { "" };
                format!("{noun} `{}{ellipsis}`", &command[..cut])
            }
            (Some(BuildRequestKind::FocusedVm(mode)), _, case) => {
                let mut described = format!("{noun} ({} mode", mode.as_str());
                if let Some(case) = case {
                    described.push_str(&format!(", case {case}"));
                }
                for variable in self
                    .vm_selection
                    .as_ref()
                    .map(VmTestSelection::variables)
                    .unwrap_or_default()
                {
                    described.push_str(&format!(", {variable}"));
                }
                described.push(')');
                described
            }
            _ => noun.to_owned(),
        }
    }
}

/// Passed via env var rather than CLI arg so older broker clients ignore it safely.
pub const VM_BUILD_FAULT_TWINS_ENV: &str = "SEEDDESK_VM_BUILD_FAULT_TWINS";

pub fn vm_lab_request_from_env() -> BuildRequestKind {
    BuildRequestKind::VmLab {
        fault_twins: std::env::var_os(VM_BUILD_FAULT_TWINS_ENV).is_some_and(|value| value == "1"),
    }
}

pub fn run_build_broker_client_from_env(kind: BuildRequestKind) -> Result<i32> {
    run_build_broker_request_from_env(AuthenticatedBuildRequest::plain(kind))
}

pub fn run_focused_vm_broker_client_from_env(
    mode: VmTestMode,
    vm_case: Option<VmTestCase>,
    vm_selection: VmTestSelection,
) -> Result<i32> {
    run_build_broker_request_from_env(AuthenticatedBuildRequest {
        vm_case,
        vm_selection: (!vm_selection.is_empty()).then_some(vm_selection),
        ..AuthenticatedBuildRequest::plain(BuildRequestKind::FocusedVm(mode))
    })
}

pub fn run_focused_command_broker_client_from_env(command: FocusedCommand) -> Result<i32> {
    let has_inputs = command.1.is_some();
    let result = run_build_broker_request_from_env(AuthenticatedBuildRequest::focused(command));
    match result {
        Err(error) if has_inputs && format!("{error:#}").contains("client authentication failed") => {
            Err(error).context("the installed build broker does not support this input request; land the update and Restart SeedDesk")
        }
        result => result,
    }
}

fn connect_build_broker_from_env() -> Result<(UnixStream, String)> {
    let socket_path = std::env::var_os(BUILD_BROKER_SOCKET_ENV)
        .map(PathBuf::from)
        .context("Mutator build broker socket is not set")?;
    if !socket_path.is_absolute() {
        bail!("Mutator build broker socket is not absolute");
    }
    let credential = std::env::var(BUILD_BROKER_CREDENTIAL_ENV)
        .context("Mutator build broker credential is not set")?;
    validate_build_credential(&credential)?;

    let stream = seeddesk_core::unix_socket::connect(&socket_path).with_context(|| {
        format!(
            "connect to this chat's Mutator build broker at {}",
            socket_path.display()
        )
    })?;
    Ok((stream, credential))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OfferFormat {
    Human,
    Json,
}

impl OfferFormat {
    const ALL: [Self; 2] = [Self::Human, Self::Json];
}

/// The operation word of the offer question. It is no build request: the
/// broker answers it at once, while a gate runs too, and it starts, records
/// and changes nothing.
const OFFER_REQUEST_OPERATION: &str = "offer";

pub fn offer_request(credential: &str, format: OfferFormat) -> Vec<u8> {
    let mut request =
        format!("{BUILD_BROKER_PROTOCOL_MAGIC}\n{credential}\n{OFFER_REQUEST_OPERATION}\n");
    if format == OfferFormat::Json {
        request.push_str("json\n");
    }
    request.into_bytes()
}

pub fn authenticate_offer_request(request: &[u8], credential: &str) -> Option<OfferFormat> {
    OfferFormat::ALL
        .into_iter()
        .find(|format| constant_time_bytes_eq(request, &offer_request(credential, *format)))
}

/// Read-only `SDScheduler` query for this chat's checkouts, forwarded by the broker because the
/// chat sandbox cannot reach `SDScheduler`; answered concurrently while a gate runs.
const SCHEDULER_QUERY_OPERATION: &str = "sdscheduler-query";

/// The `SDScheduler` commands a scheduler question may carry: each only reads
/// what the service selects, keys and has recorded.
pub const SCHEDULER_QUERY_COMMANDS: [&str; 7] = [
    "status",
    "plan",
    "flake-plan",
    "proof-status",
    "flake-status",
    "repository-acceptance",
    "first-build",
];

pub fn scheduler_query_request(credential: &str, query: &serde_json::Value) -> Vec<u8> {
    let mut request =
        format!("{BUILD_BROKER_PROTOCOL_MAGIC}\n{credential}\n{SCHEDULER_QUERY_OPERATION}\n")
            .into_bytes();
    request.extend_from_slice(query.to_string().as_bytes());
    request.push(b'\n');
    request
}

pub fn authenticate_scheduler_query(request: &[u8], credential: &str) -> Option<serde_json::Value> {
    let header =
        format!("{BUILD_BROKER_PROTOCOL_MAGIC}\n{credential}\n{SCHEDULER_QUERY_OPERATION}\n");
    let (given, body) = request.split_at_checked(header.len())?;
    if !constant_time_bytes_eq(given, header.as_bytes()) {
        return None;
    }
    let body = body.strip_suffix(b"\n")?;
    if body.contains(&b'\n') {
        return None;
    }
    let query: serde_json::Value = serde_json::from_slice(body).ok()?;
    let command = query.get("command")?.as_str()?;
    SCHEDULER_QUERY_COMMANDS.contains(&command).then_some(query)
}

/// Bridges stdin/stdout one-line JSON `SDScheduler` queries through the build broker for
/// `scripts/sdscheduler_client.py` inside a sandbox that cannot reach `SDScheduler`.
pub fn run_scheduler_query_client_from_env() -> Result<i32> {
    let mut query = Vec::new();
    io::stdin()
        .lock()
        .take((BUILD_BROKER_REQUEST_MAX_BYTES + 1) as u64)
        .read_to_end(&mut query)
        .context("read the SDScheduler question")?;
    let query: serde_json::Value =
        serde_json::from_slice(&query).context("parse the SDScheduler question as JSON")?;
    let (mut stream, credential) = connect_build_broker_from_env()?;
    let request = scheduler_query_request(&credential, &query);
    ensure!(
        request.len() <= BUILD_BROKER_REQUEST_MAX_BYTES,
        "the SDScheduler question is longer than this chat's build broker reads"
    );
    stream
        .set_write_timeout(Some(crate::host_pressure::dilated(
            BUILD_BROKER_REQUEST_TIMEOUT,
        )))
        .context("bound the SDScheduler question's write")?;
    stream
        .write_all(&request)
        .context("send the authenticated SDScheduler question")?;
    stream
        .shutdown(std::net::Shutdown::Write)
        .context("finish the SDScheduler question")?;
    let stdout = io::stdout();
    let stderr = io::stderr();
    relay_build_frames_observed(
        &mut stream,
        &mut stdout.lock(),
        &mut stderr.lock(),
        &mut None,
        &mut false,
    )
}

/// Ask this chat's build broker what its range is offered, and relay the
/// answer: `make gate-info` and `inspect_gate` speak the same rule as the
/// window's own control because the window's own host answers.
pub fn run_offer_client_from_env(format: OfferFormat) -> Result<i32> {
    let (mut stream, credential) = connect_build_broker_from_env()?;
    stream
        .set_write_timeout(Some(crate::host_pressure::dilated(
            BUILD_BROKER_REQUEST_TIMEOUT,
        )))
        .context("bound Mutator offer request write")?;
    stream
        .write_all(&offer_request(&credential, format))
        .context("send authenticated Mutator offer request")?;
    stream
        .shutdown(std::net::Shutdown::Write)
        .context("finish Mutator offer request")?;
    let stdout = io::stdout();
    let stderr = io::stderr();
    relay_build_frames_observed(
        &mut stream,
        &mut stdout.lock(),
        &mut stderr.lock(),
        &mut None,
        &mut false,
    )
}

pub fn run_build_broker_request_from_env(requested: AuthenticatedBuildRequest) -> Result<i32> {
    let started_ns = super::timing::monotonic_ns();
    let (mut stream, credential) = connect_build_broker_from_env()?;
    let connected_ns = super::timing::monotonic_ns();
    stream
        .set_write_timeout(Some(crate::host_pressure::dilated(
            BUILD_BROKER_REQUEST_TIMEOUT,
        )))
        .context("bound Mutator build broker request write")?;
    let request = build_broker_request_for(&credential, &requested);
    stream
        .write_all(&request)
        .context("send authenticated Mutator build request")?;
    stream
        .shutdown(std::net::Shutdown::Write)
        .context("finish Mutator build request")?;

    let stdout = io::stdout();
    let stderr = io::stderr();
    let mut identity = None;
    let mut cancelled = false;
    let result = relay_build_frames_observed(
        &mut stream,
        &mut stdout.lock(),
        &mut stderr.lock(),
        &mut identity,
        &mut cancelled,
    );
    let ended_ns = super::timing::monotonic_ns();
    // A Markdown-only response carries no timing identity and creates no
    // timing directory or record. Pre-classification failures likewise have
    // no classified workload to measure. Missing evidence is never zero time.
    if let (Some(identity), Ok(root)) = (identity, std::env::current_dir()) {
        let outcome = match &result {
            Ok(status) if std::process::ExitStatus::from_raw(*status).success() => {
                super::timing::Outcome::Succeeded
            }
            _ if cancelled => super::timing::Outcome::Cancelled,
            _ => super::timing::Outcome::Failed,
        };
        super::timing::record_client(
            &root,
            &identity,
            started_ns,
            connected_ns,
            ended_ns,
            outcome,
        );
    }
    result
}

pub fn exit_with_raw_status(raw_status: i32) -> ! {
    let status = std::process::ExitStatus::from_raw(raw_status);
    let code = status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .unwrap_or(1);
    std::process::exit(code);
}

pub fn validate_build_credential(credential: &str) -> Result<()> {
    if credential.len() != 32
        || !credential
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        bail!("Mutator build broker credential is malformed");
    }
    Ok(())
}

pub fn build_broker_request(credential: &str, kind: BuildRequestKind) -> Vec<u8> {
    build_broker_request_for(credential, &AuthenticatedBuildRequest::plain(kind))
}

type AcceptanceOption = (&'static str, fn(&AuthenticatedBuildRequest) -> bool);

/// The acceptance options a request may carry, one per line after the
/// operation and always in this order: `fresh`, `profile`, then `keep-going`.
/// A Flake Gate request carries only `keep-going`, and a Full Repository
/// diagnostic `keep-going` or both it and [`VM_KEEP_GOING_OPTION`].
const ACCEPTANCE_OPTIONS: [AcceptanceOption; 3] = [
    ("fresh", |requested| requested.fresh),
    ("profile", |requested| requested.profile),
    ("keep-going", |requested| requested.keep_going),
];

const VM_KEEP_GOING_OPTION: &str = "vm-keep-going";

pub fn build_broker_request_for(
    credential: &str,
    requested: &AuthenticatedBuildRequest,
) -> Vec<u8> {
    let mut request = format!(
        "{BUILD_BROKER_PROTOCOL_MAGIC}\n{credential}\n{}\n",
        requested.kind.wire()
    );
    for (option, selected) in ACCEPTANCE_OPTIONS {
        if selected(requested) {
            request.push_str(option);
            request.push('\n');
        }
    }
    if requested.vm_keep_going {
        request.push_str(VM_KEEP_GOING_OPTION);
        request.push('\n');
    }
    if let Some(vm_case) = &requested.vm_case {
        request.push_str(vm_case.as_str());
        request.push('\n');
    }
    // One JSON object, which no case can be mistaken for.
    if let Some(selection) = &requested.vm_selection {
        request.push_str(
            &serde_json::to_string(selection).expect("a selection always encodes as JSON"),
        );
        request.push('\n');
    }
    // JSON-encoded so newlines and control bytes stay on one wire line.
    if let Some(command) = &requested.focused_command {
        request.push_str(
            &serde_json::to_string(command.as_str())
                .expect("a string always encodes as a JSON string"),
        );
        request.push('\n');
        if let Some(inputs) = &command.1 {
            request.push_str(
                &serde_json::to_string(inputs).expect("validated diagnostic manifest encodes"),
            );
            request.push('\n');
        }
    }
    if let Some(arguments) = &requested.fresh_install {
        request.push_str(&serde_json::to_string(arguments).expect("arguments encode as JSON"));
        request.push('\n');
    }
    request.into_bytes()
}

pub fn authenticate_build_broker_request(
    request: &[u8],
    credential: &str,
) -> Option<AuthenticatedBuildRequest> {
    let ordinary = BuildRequestKind::ALL
        .into_iter()
        .find(|kind| constant_time_bytes_eq(request, &build_broker_request(credential, *kind)));
    if let Some(kind) = ordinary {
        return Some(AuthenticatedBuildRequest::plain(kind));
    }

    let text = std::str::from_utf8(request).ok()?;
    let lines = text.split('\n').collect::<Vec<_>>();
    let [magic, supplied_credential, operation, options @ .., ""] = lines.as_slice() else {
        return None;
    };
    if !constant_time_bytes_eq(magic.as_bytes(), BUILD_BROKER_PROTOCOL_MAGIC.as_bytes())
        || !constant_time_bytes_eq(supplied_credential.as_bytes(), credential.as_bytes())
    {
        return None;
    }
    if *operation == BuildRequestKind::Acceptance.wire() {
        // Options in declared order, each at most once; anything else is not
        // an acceptance request. The no-option form was answered above.
        let mut requested = AuthenticatedBuildRequest::plain(BuildRequestKind::Acceptance);
        let mut next = 0;
        for option in options {
            let position = ACCEPTANCE_OPTIONS[next..]
                .iter()
                .position(|(name, _)| name == option)?;
            match ACCEPTANCE_OPTIONS[next + position].0 {
                "fresh" => requested.fresh = true,
                "profile" => requested.profile = true,
                "keep-going" => requested.keep_going = true,
                _ => return None,
            }
            next += position + 1;
        }
        return (next > 0).then_some(requested);
    }
    if *operation == BuildRequestKind::FlakeGate.wire() {
        // The no-option form was answered above.
        return (options == ["keep-going"]).then(|| AuthenticatedBuildRequest {
            keep_going: true,
            ..AuthenticatedBuildRequest::plain(BuildRequestKind::FlakeGate)
        });
    }
    if let Some(mode) = TestAllProfileMode::ALL
        .into_iter()
        .find(|mode| *operation == BuildRequestKind::TestAllProfile(*mode).wire())
    {
        // The no-option form was answered above.
        let vm_keep_going = match options {
            ["keep-going"] => false,
            ["keep-going", VM_KEEP_GOING_OPTION] => true,
            _ => return None,
        };
        return Some(AuthenticatedBuildRequest {
            keep_going: true,
            vm_keep_going,
            ..AuthenticatedBuildRequest::plain(BuildRequestKind::TestAllProfile(mode))
        });
    }
    if *operation == BuildRequestKind::FocusedCommand.wire() {
        let (line, inputs) = match options {
            [line] => (*line, None),
            [line, inputs] => (*line, Some(*inputs)),
            _ => return None,
        };
        let line = serde_json::from_str::<String>(line).ok()?;
        let mut command = FocusedCommand::parse(&line)?;
        if let Some(inputs) = inputs {
            command = command
                .with_inputs(serde_json::from_str(inputs).ok()?)
                .ok()?;
        }
        return Some(AuthenticatedBuildRequest::focused(command));
    }
    if *operation == BuildRequestKind::FreshInstall.wire() {
        let [line] = options else {
            return None;
        };
        let words = serde_json::from_str::<Vec<String>>(line).ok()?;
        return Some(AuthenticatedBuildRequest {
            fresh_install: Some(FreshInstallArguments::parse(words)?),
            ..AuthenticatedBuildRequest::plain(BuildRequestKind::FreshInstall)
        });
    }
    let mode = VmTestMode::ALL
        .into_iter()
        .find(|mode| operation == &BuildRequestKind::FocusedVm(*mode).wire())?;
    let selection_line = |line: &str| line.starts_with('{');
    let (case, selection) = match options {
        [line] if selection_line(line) => (None, Some(*line)),
        [case] => (Some(*case), None),
        [case, line] if !selection_line(case) && selection_line(line) => (Some(*case), Some(*line)),
        _ => return None,
    };
    let vm_case = match case {
        Some(case) => Some(VmTestCase::parse(case)?),
        None => None,
    };
    let vm_selection = match selection {
        Some(line) => {
            let selection = serde_json::from_str::<VmTestSelection>(line).ok()?;
            if selection.is_empty() || selection.validate(vm_case.as_ref()).is_err() {
                return None;
            }
            Some(selection)
        }
        None => None,
    };
    Some(AuthenticatedBuildRequest {
        vm_case,
        vm_selection,
        ..AuthenticatedBuildRequest::plain(BuildRequestKind::FocusedVm(mode))
    })
}

pub fn constant_time_bytes_eq(left: &[u8], right: &[u8]) -> bool {
    let mut difference = left.len() ^ right.len();
    for index in 0..left.len().max(right.len()) {
        difference |= usize::from(
            left.get(index).copied().unwrap_or(0) ^ right.get(index).copied().unwrap_or(0),
        );
    }
    difference == 0
}

pub fn write_build_frame(mut writer: impl Write, kind: u8, payload: &[u8]) -> Result<()> {
    if payload.len() > BUILD_BROKER_FRAME_MAX_BYTES {
        bail!("Mutator build broker frame exceeds its protocol limit");
    }
    let length = u32::try_from(payload.len()).context("build broker frame length overflow")?;
    writer
        .write_all(&[kind])
        .context("write Mutator build frame type")?;
    writer
        .write_all(&length.to_be_bytes())
        .context("write Mutator build frame length")?;
    writer
        .write_all(payload)
        .context("write Mutator build frame payload")?;
    Ok(())
}

#[cfg(any(test, feature = "test-support"))]
pub fn relay_build_frames(
    reader: impl Read,
    stdout: impl Write,
    stderr: impl Write,
) -> Result<i32> {
    relay_build_frames_observed(reader, stdout, stderr, &mut None, &mut false)
}

pub(in crate::gate) fn relay_build_frames_observed(
    mut reader: impl Read,
    mut stdout: impl Write,
    mut stderr: impl Write,
    identity: &mut Option<super::timing::TimingIdentity>,
    cancelled: &mut bool,
) -> Result<i32> {
    loop {
        let mut header = [0_u8; 5];
        reader
            .read_exact(&mut header)
            .context("read Mutator build broker frame header")?;
        let length = usize::try_from(u32::from_be_bytes([
            header[1], header[2], header[3], header[4],
        ]))
        .context("build broker frame length does not fit usize")?;
        if length > BUILD_BROKER_FRAME_MAX_BYTES {
            bail!("Mutator build broker sent an oversized frame");
        }
        let mut payload = vec![0_u8; length];
        reader
            .read_exact(&mut payload)
            .context("read Mutator build broker frame payload")?;
        match header[0] {
            BUILD_FRAME_STDOUT => {
                stdout
                    .write_all(&payload)
                    .context("relay Mutator build stdout")?;
                stdout.flush().context("flush Mutator build stdout")?;
            }
            BUILD_FRAME_STDERR => {
                stderr
                    .write_all(&payload)
                    .context("relay Mutator build stderr")?;
                stderr.flush().context("flush Mutator build stderr")?;
            }
            BUILD_FRAME_STATUS => {
                let raw_status = payload
                    .as_slice()
                    .try_into()
                    .map(i32::from_be_bytes)
                    .map_err(|_| {
                        anyhow::anyhow!("Mutator build status frame has invalid length")
                    })?;
                return Ok(raw_status);
            }
            BUILD_FRAME_ERROR => {
                let detail = String::from_utf8_lossy(&payload);
                bail!("Mutator build broker rejected the request: {detail}");
            }
            BUILD_FRAME_HEARTBEAT if payload.is_empty() => {}
            BUILD_FRAME_TIMING => {
                if payload.len() <= 512 {
                    if let (Some(identity), Ok(value)) = (
                        identity.as_ref(),
                        serde_json::from_slice::<super::timing::TimingCancellation>(&payload),
                    ) {
                        *cancelled |= value.cancelled_attempt == identity.attempt;
                    }
                }
                if payload.len() <= 512 && identity.is_none() {
                    if let Ok(value) =
                        serde_json::from_slice::<super::timing::TimingIdentity>(&payload)
                    {
                        if value.valid() {
                            *identity = Some(value);
                        }
                    }
                }
            }
            kind => bail!("Mutator build broker sent unknown frame type {kind}"),
        }
    }
}

pub fn unix_peer_credentials(stream: &UnixStream) -> io::Result<libc::ucred> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length =
        libc::socklen_t::try_from(std::mem::size_of::<libc::ucred>()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "ucred size does not fit socklen_t",
            )
        })?;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &raw mut length,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    if length as usize != std::mem::size_of::<libc::ucred>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "kernel returned an incomplete Unix peer credential",
        ));
    }
    Ok(credentials)
}

pub fn unix_peer_uid(stream: &UnixStream) -> io::Result<u32> {
    unix_peer_credentials(stream).map(|credentials| credentials.uid)
}
