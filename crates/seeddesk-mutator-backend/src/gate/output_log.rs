//! Each authoritative gate attempt's output, retained read-only for every chat.
//!
//! A gate's output used to exist only on its client's stream and in the small
//! tail the broker keeps in memory for inspection. Neither outlived much.
//! Parking reaps the client, and with it whatever file an agent redirected the
//! stream into, at the moment the broker takes the gate over; an agent's
//! `/tmp` is wiped when it resumes; a SeedDesk restart drops the tail. The one
//! line naming why a gate failed — a Cargo error, the refusal a VM read
//! classified — then survived nowhere, and deciding whether a failure was a
//! chat's own or one other commits had already met rested on some sibling
//! having happened to redirect its gate into its own worktree.
//!
//! The broker therefore writes exactly what its client receives into one log
//! per attempt, and links it into the agent chat-history view the moment it
//! exists. There it sits beside its chat's transcript, as
//! `$SEEDDESK_MUTATOR_CHAT_LOGS/<chat>.gate-<attempt>.log`, readable by every
//! chat without a consent card, and the same `grep -r` that searches the
//! transcripts searches it. It carries what the chat's own `make check` client
//! was sent — the evidence class transcripts already hold as tool output —
//! and never a private sidecar. The logs live in a directory of their own
//! rather than in the store, so the store's listings (chat discovery, draft
//! scans) do not grow with them; the view is what puts them beside the
//! transcripts.
//!
//! Authoritative and Flake Gate attempts retain their output there. A
//! diagnostic operation — `make focused`, `make test-vm`, `make vm-build`,
//! `make test-all-profile` — answers only the chat that ran it, so it keeps
//! its output in that chat's own worktree instead, below
//! [`DIAGNOSTIC_LOG_DIRECTORY`], where a parked wait's continuation names it
//! once parking has reaped the client that was reading it. Children can declare
//! completed diagnostics for durable handoff (`super::handoff`) before reporting.
//! Those copies share this store and view, with distinct evidence names.
//! A refused revision
//! runs nothing and leaves nothing.

use crate::create_or_verify_real_subdirectory;
use crate::diagnostic_line;
use crate::is_chat_identity;
use crate::publish_gate_log_to_agent_view;
use crate::require_owned_real_directory;
use crate::validate_chat_identity;
use crate::CHAT_STORE_DIRECTORY_NAME;
use anyhow::{Context, Result};
use seeddesk_core::lock_diagnostics::{
    CrossProcessLockPurpose, HeldFlock, LockAcquisitionContext, LockMode, LockProvenance,
};
use seeddesk_core::repository_apps::PreviewScope;
use serde_json::json;
use std::{
    collections::VecDeque,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

/// The broker-owned directory the logs live in, beside the chat-history store
/// in the shared state tree every sandbox masks. Agents reach its files only
/// through the chat-history view.
pub const GATE_LOG_DIRECTORY_NAME: &str = "mutator-gate-logs";
const GATE_LOG_INFIX: &str = ".gate-";
const GATE_LOG_SUFFIX: &str = ".log";
/// The marker that opens a log's first line and the one that opens its last,
/// once the attempt has ended. Each is followed by one JSON object, and the
/// markers make both easy to find across every chat's logs with grep.
pub const GATE_LOG_HEADER_MARKER: &str = "SEEDDESK_GATE_LOG";
pub const GATE_LOG_FOOTER_MARKER: &str = "SEEDDESK_GATE_LOG_END";
const GATE_LOG_SCHEMA: u32 = 1;
const LABEL: &str = "retained gate output directory";

/// Output one attempt retains from its start. A gate prints far less than
/// this, whatever it runs, so this bound only ever meets runaway output.
const MAX_RETAINED_LEADING_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
/// What an attempt that outgrew that bound keeps of its end, which is where
/// the verdict and the summary of every failure it met are printed.
const RETAINED_TRAILING_OUTPUT_BYTES: usize = 1024 * 1024;
/// Bound on one log's existing leading/trailing capture, never retention.
pub(super) const MAX_RETAINED_LOG_BYTES: u64 =
    (MAX_RETAINED_LEADING_OUTPUT_BYTES + RETAINED_TRAILING_OUTPUT_BYTES + 64 * 1024) as u64;
const RETENTION_LEASE_FORMAT: u32 = 1;
const REPLACEMENT_CHARACTER: &[u8] = "\u{FFFD}".as_bytes();

/// Where in a chat's worktree each diagnostic attempt's output is kept, one
/// `<attempt>.log` each. Below `.artifacts/`, which Git ignores, so retaining
/// it never makes the worktree dirty.
// gate-output: the host writes diagnostic logs here
pub const DIAGNOSTIC_LOG_DIRECTORY: &str = ".artifacts/diagnostic-output";
const DIAGNOSTIC_LABEL: &str = "retained diagnostic output directory";

fn diagnostic_log_name(attempt: &str) -> String {
    format!("{attempt}{GATE_LOG_SUFFIX}")
}

/// Where a diagnostic attempt's output is kept in `worktree`, while it is.
/// The worktree has the same path inside the agent's sandbox.
pub fn retained_diagnostic_log(worktree: &Path, attempt: &str) -> Option<PathBuf> {
    if !is_chat_identity(attempt) {
        return None;
    }
    let path = worktree
        .join(DIAGNOSTIC_LOG_DIRECTORY)
        .join(diagnostic_log_name(attempt));
    fs::symlink_metadata(&path)
        .ok()
        .filter(is_owned_regular_file)
        .map(|_| path)
}

pub fn gate_log_name(chat: &str, attempt: &str) -> String {
    format!("{chat}{GATE_LOG_INFIX}{attempt}{GATE_LOG_SUFFIX}")
}

pub fn gate_log_name_parts(name: &str) -> Option<(&str, &str)> {
    if let Some(parts) = super::handoff::handoff_name_parts(name) {
        return Some(parts);
    }
    let (chat, rest) = name.split_once(GATE_LOG_INFIX)?;
    let attempt = rest.strip_suffix(GATE_LOG_SUFFIX)?;
    (is_chat_identity(chat) && is_chat_identity(attempt)).then_some((chat, attempt))
}

pub fn is_gate_log_name(name: &str) -> bool {
    gate_log_name_parts(name).is_some()
}

fn gate_log_directory(shared_state_directory: &Path) -> PathBuf {
    shared_state_directory.join(GATE_LOG_DIRECTORY_NAME)
}

/// Agent-visible log path inside the chat-history store mount (linked beside the transcript);
/// outside a sandbox the real file lives under `GATE_LOG_DIRECTORY_NAME`.
pub fn agent_gate_log_path(shared_state_directory: &Path, name: &str) -> PathBuf {
    shared_state_directory
        .join(CHAT_STORE_DIRECTORY_NAME)
        .join(name)
}

pub fn retained_gate_log(
    shared_state_directory: &Path,
    chat: &str,
    attempt: &str,
) -> Option<PathBuf> {
    if !is_chat_identity(chat) || !is_chat_identity(attempt) {
        return None;
    }
    let name = gate_log_name(chat, attempt);
    fs::symlink_metadata(gate_log_directory(shared_state_directory).join(&name))
        .ok()
        .filter(is_owned_regular_file)
        .map(|_| agent_gate_log_path(shared_state_directory, &name))
}

pub fn latest_gate_log(shared_state_directory: &Path, chat: &str) -> Option<PathBuf> {
    listed_gate_logs(&gate_log_directory(shared_state_directory))
        .ok()?
        .into_iter()
        .filter(|log| log.chat == chat && log.name.contains(GATE_LOG_INFIX))
        .max_by(|first, second| (first.modified, &first.name).cmp(&(second.modified, &second.name)))
        .map(|log| agent_gate_log_path(shared_state_directory, &log.name))
}

/// Real paths of all retained logs for the agent launch view; logs are diagnostic only, so an
/// untrusted or unreadable directory is reported and skipped rather than blocking agent launch.
pub fn retained_gate_log_paths(shared_state_directory: &Path) -> Vec<PathBuf> {
    let directory = gate_log_directory(shared_state_directory);
    match listed_gate_logs(&directory) {
        Ok(logs) => logs
            .into_iter()
            .map(|log| directory.join(log.name))
            .collect(),
        Err(error) => {
            let _ = diagnostic_line(format!(
                "mutator_gate_logs_unlisted reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
            Vec::new()
        }
    }
}

#[derive(Debug)]
struct ListedGateLog {
    name: String,
    chat: String,
    modified: SystemTime,
}

fn is_owned_regular_file(metadata: &Metadata) -> bool {
    metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() }
}

fn listed_gate_logs(directory: &Path) -> Result<Vec<ListedGateLog>> {
    match fs::symlink_metadata(directory) {
        Ok(_) => require_owned_real_directory(directory, LABEL)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("inspect {LABEL} {}", directory.display()))
        }
    }
    let entries =
        fs::read_dir(directory).with_context(|| format!("list {LABEL} {}", directory.display()))?;
    let mut logs = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name();
        let Some((chat, _)) = name.to_str().and_then(gate_log_name_parts) else {
            continue;
        };
        let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !is_owned_regular_file(&metadata) {
            continue;
        }
        logs.push(ListedGateLog {
            name: name.to_string_lossy().into_owned(),
            chat: chat.to_owned(),
            modified: metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        });
    }
    Ok(logs)
}

/// Which of a gate's two output streams a relayed read came from. Each keeps
/// its own incomplete UTF-8 sequence, so the two interleaving can never
/// splice one stream's character into the other's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateLogStream {
    Stdout,
    Stderr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateLogResult {
    /// Host storage prevented validation; the candidate was not judged.
    HostUnusable,
    /// The gate passed and its acceptance proof was retained.
    Passed,
    /// The gate ran to its end and did not pass, or the broker rejected a
    /// nominally successful run; the reason is in the output above.
    Failed,
    /// `cancel_gate`, or Stop on a parked wait, cancelled this exact attempt.
    Cancelled,
    /// The gate was stopped before it could answer: its client left without
    /// parking, or the chat host was stopping.
    Interrupted,
    /// The broker could not run the gate at all; the output above says why.
    Error,
}

impl GateLogResult {
    fn as_str(self) -> &'static str {
        match self {
            Self::HostUnusable => "host_unusable",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::Error => "error",
        }
    }
}

/// Why the broker stopped a gate before it answered, as a log's `ended_by`
/// records it beside a `cancelled` or `interrupted` result.
pub const GATE_LOG_ENDED_BY_CANCELLATION: &str = "cancellation of this attempt";
pub const GATE_LOG_ENDED_BY_HOST_STOP: &str = "the chat host stopping";
pub const GATE_LOG_ENDED_BY_CLIENT_EXIT: &str = "its make check client leaving without parking";

/// Describe an early end caused by a disconnected build client, naming the
/// operation that client started rather than always calling it `make check`.
pub fn gate_log_ended_by_client_exit(
    kind: crate::gate::protocol::BuildRequestKind,
    focused_command: Option<&crate::gate::protocol::FocusedCommand>,
) -> String {
    let command = match kind {
        crate::gate::protocol::BuildRequestKind::Acceptance => "make check",
        crate::gate::protocol::BuildRequestKind::FlakeGate => "make flake-gate",
        crate::gate::protocol::BuildRequestKind::FocusedCommand => match focused_command {
            Some(cmd) if focused_command_is_scene(cmd) => "make scene",
            Some(cmd) if focused_command_is_footage(cmd) => "make footage",
            _ => "make focused",
        },
        crate::gate::protocol::BuildRequestKind::FocusedVm(_) => "make test-vm",
        crate::gate::protocol::BuildRequestKind::VmLab { .. } => "make vm-build",
        crate::gate::protocol::BuildRequestKind::TestAllProfile(_) => "make test-all-profile",
        crate::gate::protocol::BuildRequestKind::FreshInstall => "make fresh-install-test",
        crate::gate::protocol::BuildRequestKind::PreviewBuild => "make preview-build",
    };
    format!("its {command} client leaving without parking")
}

fn focused_command_is_footage(command: &crate::gate::protocol::FocusedCommand) -> bool {
    let line = command.as_str();
    line.starts_with("make footage ") || line.contains(" make footage ")
}

fn focused_command_is_scene(command: &crate::gate::protocol::FocusedCommand) -> bool {
    focused_command_is_footage(command)
        && command.1.as_ref().is_some_and(|inputs| {
            inputs
                .files
                .iter()
                .any(|file| file.name == "script.footage")
        })
}

/// What identifies one attempt, written as its log's first line so a reader
/// can pair the log with the commit it gated and the worktree's
/// `.artifacts/gate-progress/<attempt>/` timing record.
pub struct GateLogHeader<'a> {
    pub chat: &'a str,
    pub attempt: &'a str,
    pub commit: &'a str,
    /// Asset repository heads prepared for this acceptance, sorted by name.
    pub expected_repositories: &'a [(String, String)],
    /// What an acceptance attempt's gate hands over; `None` for the Flake
    /// Gate, which hands over nothing.
    pub preview: Option<&'a PreviewScope>,
    pub flake_gate: bool,
    pub worktree: &'a Path,
    pub started_unix_ms: u64,
}

/// Open log for one attempt's output relays: write errors report once and stop writing (disk
/// exhaustion marks host condition; other errors don't judge a gate), and writes omit fsync because
/// page cache outlives failing processes.
#[derive(Debug)]
pub struct GateOutputLog {
    agent_path: PathBuf,
    name: String,
    state: Mutex<GateLogState>,
}

#[derive(Debug, Default)]
struct GateLogState {
    shared: Option<PathBuf>,
    file: Option<File>,
    lease: Option<HeldFlock>,
    /// The incomplete UTF-8 sequence each stream's latest read ended in.
    carry: [Vec<u8>; 2],
    leading: usize,
    /// Set once the leading part is full, so a later short read cannot slip
    /// into the room a longer one left and split the output a second time.
    leading_closed: bool,
    /// The most recent output past the leading part, written when the
    /// attempt ends.
    trailing: VecDeque<u8>,
    /// Every output byte the attempt produced, retained or not.
    total: u64,
    ends_with_newline: bool,
    exit: Option<i32>,
    ended_by: Option<String>,
    storage_exhausted: bool,
}

impl GateOutputLog {
    /// Creates this attempt's log (preserving earlier attempts) and links it into the agent
    /// chat-history view; acceptance headers also include `offer` beside `preview` for chats
    /// reading the log.
    pub fn create(
        shared_state_directory: &Path,
        header: &GateLogHeader<'_>,
        offer: Option<&super::OfferReport>,
    ) -> Result<Arc<Self>> {
        Self::create_with_retention_setup(shared_state_directory, header, offer, |file| {
            let lease = HeldFlock::acquire(
                file.try_clone()?,
                LockMode::Exclusive,
                false,
                CrossProcessLockPurpose::GateOutputRetention,
            )?
            .map_err(|(_, attempt)| {
                io::Error::other(format!("gate log lease was not acquired: {attempt:?}"))
            })?;
            let acquisition = LockAcquisitionContext::capture(
                CrossProcessLockPurpose::GateOutputRetention,
                LockMode::Exclusive,
                LockProvenance::ExclusiveAcquisition,
            )?;
            Ok((lease, acquisition))
        })
    }

    fn create_with_retention_setup(
        shared_state_directory: &Path,
        header: &GateLogHeader<'_>,
        offer: Option<&super::OfferReport>,
        setup: impl FnOnce(&File) -> Result<(HeldFlock, LockAcquisitionContext)>,
    ) -> Result<Arc<Self>> {
        validate_chat_identity(header.chat)?;
        validate_chat_identity(header.attempt).context("gate attempt identity")?;
        let directory = create_or_verify_real_subdirectory(
            shared_state_directory,
            Path::new(GATE_LOG_DIRECTORY_NAME),
            LABEL,
        )?;
        require_owned_real_directory(&directory, LABEL)?;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("restrict {LABEL} {}", directory.display()))?;
        let _references = seeddesk_core::lock_diagnostics::diagnostic_reference_publication(
            shared_state_directory,
        )?;
        // The shared evidence lifecycle preserves these original identities.
        // Count/size pressure cannot retire evidence a chat may still need.
        let name = gate_log_name(header.chat, header.attempt);
        let path = directory.join(&name);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)
            .with_context(|| format!("create retained gate output {}", path.display()))?;
        let (lease, acquisition) = match setup(&file) {
            Ok(retention) => retention,
            Err(error) => {
                let _ = fs::remove_file(&path);
                return Err(error).context("prepare retained gate output lease");
            }
        };
        let record = json!({
            "schema": GATE_LOG_SCHEMA,
            "retention_lease": RETENTION_LEASE_FORMAT,
            "lease_acquisition": acquisition,
            "chat": header.chat,
            "attempt": header.attempt,
            "commit": header.commit,
            "expected_repositories": header.expected_repositories,
            "gate": if header.flake_gate { "Flake Gate" } else { "Authoritative gate" },
            "operation": if header.flake_gate { "flake_gate" } else { "acceptance" },
            "preview": header.preview,
            "offer": offer.map(super::OfferReport::json),
            "worktree": header.worktree,
            "gate_progress": header
                .worktree
                // gate-output: names the folder in a log header
                .join(".artifacts/gate-progress")
                .join(header.attempt),
            "started_unix_ms": header.started_unix_ms,
        });
        if let Err(error) =
            file.write_all(format!("{GATE_LOG_HEADER_MARKER} {record}\n").as_bytes())
        {
            let _ = fs::remove_file(&path);
            return Err(error)
                .with_context(|| format!("write retained gate output {}", path.display()));
        }
        if let Err(error) = publish_gate_log_to_agent_view(shared_state_directory, &path) {
            // A launch refreshing the view links it later; only the wait for
            // that launch is lost.
            let _ = diagnostic_line(format!(
                "mutator_gate_log_view_link_failed log={name} reason={}\n",
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
        Ok(Arc::new(Self {
            agent_path: agent_gate_log_path(shared_state_directory, &name),
            name,
            state: Mutex::new(GateLogState {
                shared: Some(shared_state_directory.to_path_buf()),
                file: Some(file),
                lease: Some(lease),
                ends_with_newline: true,
                ..GateLogState::default()
            }),
        }))
    }

    /// Creates a diagnostic log in the chat's worktree after pruning oldest logs to bound; uses
    /// gate log header/footer format naming the diagnostic and is not linked elsewhere since only
    /// this chat reads it.
    pub fn create_diagnostic(
        worktree: &Path,
        header: &GateLogHeader<'_>,
        diagnostic: &crate::gate::protocol::DiagnosticOperation,
    ) -> Result<Arc<Self>> {
        validate_chat_identity(header.chat)?;
        validate_chat_identity(header.attempt).context("diagnostic attempt identity")?;
        // The chat's sandboxes write its worktree: the folder is walked and
        // the log created through held folders, never through a link.
        let directory = crate::HeldDirectory::open(worktree, DIAGNOSTIC_LABEL)?
            .child(DIAGNOSTIC_LOG_DIRECTORY, crate::Create::IfMissing)?;
        let name = diagnostic_log_name(header.attempt);
        let path = directory.path().join(&name);
        let mut file = directory
            .create_new(&name, 0o600)
            .context("create retained diagnostic output")?;
        let mut record = json!({
            "schema": GATE_LOG_SCHEMA,
            "chat": header.chat,
            "attempt": header.attempt,
            "commit": header.commit,
            "gate": diagnostic.title(),
            "operation": diagnostic.operation,
            "vm_case": diagnostic.vm_case,
            "command": diagnostic.command,
            "worktree": header.worktree,
            "started_unix_ms": header.started_unix_ms,
        });
        if let Some(inputs) = &diagnostic.inputs {
            record["inputs"] = serde_json::to_value(inputs)?;
            record["inputs_sha256"] = inputs.manifest_sha256()?.into();
        }
        if let Err(error) =
            file.write_all(format!("{GATE_LOG_HEADER_MARKER} {record}\n").as_bytes())
        {
            let _ = directory.remove_file(&name);
            return Err(error)
                .with_context(|| format!("write retained diagnostic output {}", path.display()));
        }
        Ok(Arc::new(Self {
            agent_path: path,
            name,
            state: Mutex::new(GateLogState {
                shared: None,
                file: Some(file),
                ends_with_newline: true,
                ..GateLogState::default()
            }),
        }))
    }

    pub fn agent_path(&self) -> &Path {
        &self.agent_path
    }

    pub fn append(&self, stream: GateLogStream, bytes: &[u8]) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.file.is_none() {
            return;
        }
        let mut text = Vec::with_capacity(bytes.len() + REPLACEMENT_CHARACTER.len());
        let carry = &mut state.carry[match stream {
            GateLogStream::Stdout => 0,
            GateLogStream::Stderr => 1,
        }];
        decode_into(carry, bytes, &mut text);
        state.retain(&text, &self.name);
    }

    /// Retain text the broker itself sent the client, such as the rejection of
    /// a nominally successful run.
    pub fn record_detail(&self, detail: &str) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let mut text = Vec::with_capacity(detail.len());
        push_text(detail, &mut text);
        state.retain(&text, &self.name);
    }

    pub fn note_exit(&self, raw_status: i32) {
        if let Ok(mut state) = self.state.lock() {
            state.exit = Some(raw_status);
        }
    }

    /// Record why the broker stopped the gate early. The first reason stands:
    /// what follows is cleanup of what that reason began.
    pub fn note_termination(&self, reason: impl Into<String>) {
        if let Ok(mut state) = self.state.lock() {
            state.ended_by.get_or_insert_with(|| reason.into());
        }
    }

    pub fn storage_exhausted(&self) -> bool {
        self.state.lock().is_ok_and(|state| state.storage_exhausted)
    }

    pub fn was_terminated(&self) -> bool {
        self.state
            .lock()
            .is_ok_and(|state| state.ended_by.is_some())
    }

    /// Write the retained end of oversized output and the closing line, and
    /// close the log. A log without that line belongs to an attempt whose
    /// broker stopped before it ended, for example across a SeedDesk restart.
    pub fn finish(&self, result: GateLogResult, elapsed: Duration) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.file.is_none() {
            return;
        }
        // An incomplete character that never got its remaining bytes.
        for index in 0..state.carry.len() {
            if !std::mem::take(&mut state.carry[index]).is_empty() {
                state.retain(REPLACEMENT_CHARACTER, &self.name);
            }
        }
        let mut retained = state.leading;
        if state.leading_closed {
            let trailing: Vec<u8> = state.trailing.drain(..).collect();
            let start = trailing
                .iter()
                .position(|byte| !is_continuation_byte(*byte))
                .unwrap_or(trailing.len());
            let kept = &trailing[start..];
            retained += kept.len();
            let omitted = state.total.saturating_sub(retained as u64);
            state.end_line(&self.name);
            let marker = format!(
                "[SeedDesk retained the first {} and the last {} bytes of this attempt's {} bytes of output; the {omitted} bytes between them were not retained.]\n",
                state.leading,
                kept.len(),
                state.total
            );
            state.write(marker.as_bytes(), &self.name);
            state.write(kept, &self.name);
        }
        state.end_line(&self.name);
        let record = json!({
            "schema": GATE_LOG_SCHEMA,
            "result": result.as_str(),
            "ended_by": state.ended_by,
            "make_exit": state
                .exit
                .map(|raw| std::process::ExitStatus::from_raw(raw).to_string()),
            "elapsed_ms": u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            "output_bytes": state.total,
            "retained_output_bytes": retained,
        });
        state.write(
            format!("{GATE_LOG_FOOTER_MARKER} {record}\n").as_bytes(),
            &self.name,
        );
        state.file = None;
        state.lease = None;
    }
}

impl GateLogState {
    fn retain(&mut self, text: &[u8], name: &str) {
        if text.is_empty() {
            return;
        }
        self.total = self.total.saturating_add(text.len() as u64);
        let mut rest = text;
        if !self.leading_closed {
            let room = MAX_RETAINED_LEADING_OUTPUT_BYTES.saturating_sub(self.leading);
            let mut cut = rest.len().min(room);
            while cut > 0 && cut < rest.len() && is_continuation_byte(rest[cut]) {
                cut -= 1;
            }
            let (leading, trailing) = rest.split_at(cut);
            self.write(leading, name);
            self.leading += leading.len();
            if !trailing.is_empty() {
                self.leading_closed = true;
            }
            rest = trailing;
        }
        if !rest.is_empty() {
            self.trailing.extend(rest);
            let excess = self
                .trailing
                .len()
                .saturating_sub(RETAINED_TRAILING_OUTPUT_BYTES);
            self.trailing.drain(..excess);
        }
    }

    fn end_line(&mut self, name: &str) {
        if !self.ends_with_newline {
            self.write(b"\n", name);
        }
    }

    fn write(&mut self, bytes: &[u8], name: &str) {
        if bytes.is_empty() {
            return;
        }
        let Some(file) = self.file.as_mut() else {
            return;
        };
        let publication = self
            .shared
            .as_deref()
            .map(seeddesk_core::lock_diagnostics::diagnostic_reference_publication)
            .transpose();
        let write = publication.and_then(|_lease| file.write_all(bytes));
        if let Err(error) = write {
            self.storage_exhausted |= error.kind() == io::ErrorKind::StorageFull
                || error.raw_os_error() == Some(libc::EDQUOT);
            self.file = None;
            self.lease = None;
            let _ = diagnostic_line(format!(
                "mutator_gate_log_write_failed log={name} reason={}\n",
                serde_json::to_string(&error.to_string()).unwrap_or_default()
            ));
            return;
        }
        self.ends_with_newline = bytes.ends_with(b"\n");
    }
}

fn is_continuation_byte(byte: u8) -> bool {
    byte & 0b1100_0000 == 0b1000_0000
}

/// Appends `bytes` as UTF-8 text, replacing NUL and invalid bytes with U+FFFD so grep and text
/// tools never treat the log as binary, and buffers trailing incomplete sequences in `carry`.
fn decode_into(carry: &mut Vec<u8>, bytes: &[u8], out: &mut Vec<u8>) {
    let mut pending = std::mem::take(carry);
    pending.extend_from_slice(bytes);
    let mut rest = pending.as_slice();
    loop {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                push_text(text, out);
                return;
            }
            Err(error) => {
                let (valid, after) = rest.split_at(error.valid_up_to());
                push_text(
                    std::str::from_utf8(valid).expect("the prefix before an error is UTF-8"),
                    out,
                );
                match error.error_len() {
                    Some(length) => {
                        out.extend_from_slice(REPLACEMENT_CHARACTER);
                        rest = &after[length..];
                    }
                    None => {
                        carry.extend_from_slice(after);
                        return;
                    }
                }
            }
        }
    }
}

fn push_text(text: &str, out: &mut Vec<u8>) {
    if text.contains('\0') {
        out.extend_from_slice(text.replace('\0', "\u{FFFD}").as_bytes());
    } else {
        out.extend_from_slice(text.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHAT: &str = "0123456789abcdef0123456789abcdef";

    fn attempt(index: u32) -> String {
        format!("{index:032x}")
    }

    fn header<'a>(
        attempt: &'a str,
        preview: &'a PreviewScope,
        worktree: &'a Path,
    ) -> GateLogHeader<'a> {
        GateLogHeader {
            flake_gate: false,
            chat: CHAT,
            attempt,
            commit: "25e25e58a865333f5887c04a91e1df731fa0d952",
            expected_repositories: &[],
            preview: Some(preview),
            worktree,
            started_unix_ms: 1_788_000_000_000,
        }
    }

    fn lines(path: &Path) -> Vec<String> {
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn marked(line: &str, marker: &str) -> serde_json::Value {
        serde_json::from_str(line.strip_prefix(&format!("{marker} ")).unwrap()).unwrap()
    }

    #[test]
    fn retained_diagnostic_header_keeps_input_provenance_after_later_attempts() {
        use crate::gate::diagnostic_inputs::{DiagnosticInputFile, DiagnosticInputs};
        let temporary = tempfile::tempdir().unwrap();
        let worktree = temporary.path();
        let inputs = DiagnosticInputs {
            schema: 1,
            files: vec![DiagnosticInputFile {
                name: "fixture.txt".into(),
                source: "external/fixture.txt".into(),
                size_bytes: 4,
                sha256: "8950abfda7b727630760dd35bcf5c3daa7631aff223a90f7728c0d2521dde10c".into(),
            }],
        };
        let diagnostic = crate::gate::protocol::DiagnosticOperation {
            inputs: Some(inputs.clone()),
            operation: "focused_command".into(),
            command: Some("true".into()),
            vm_case: None,
            vm_selection: None,
            fresh_install: None,
        };
        let first_attempt = attempt(1);
        let second_attempt = attempt(2);
        for id in [&first_attempt, &second_attempt] {
            let header = GateLogHeader {
                preview: None,
                ..header(id, &PreviewScope::Bundle, worktree)
            };
            let mut operation = diagnostic.clone();
            if id == &second_attempt {
                operation.inputs = None;
            }
            let log = GateOutputLog::create_diagnostic(worktree, &header, &operation).unwrap();
            log.note_exit(0);
            log.finish(GateLogResult::Passed, Duration::ZERO);
        }
        // Read only the retained disk file after both live log objects ended.
        let path = retained_diagnostic_log(worktree, &first_attempt).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let written = lines(&path);
        let record = marked(&written[0], GATE_LOG_HEADER_MARKER);
        assert_eq!(record["inputs"], serde_json::to_value(&inputs).unwrap());
        assert_eq!(record["inputs_sha256"], inputs.manifest_sha256().unwrap());
        assert!(!text.contains("data_base64"));
        assert!(
            !text.contains("tiny"),
            "only metadata is retained, never input bytes"
        );
        let next = lines(&retained_diagnostic_log(worktree, &second_attempt).unwrap());
        let no_inputs = marked(&next[0], GATE_LOG_HEADER_MARKER);
        assert!(
            no_inputs.get("inputs").is_none(),
            "old no-input headers stay unchanged"
        );
        assert!(no_inputs.get("inputs_sha256").is_none());
    }

    #[test]
    fn a_diagnostic_log_is_never_created_through_a_link() {
        let temporary = tempfile::tempdir().unwrap();
        let worktree = temporary.path().join("worktree");
        let directory = worktree.join(DIAGNOSTIC_LOG_DIRECTORY);
        fs::create_dir_all(&directory).unwrap();
        let outside = temporary.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let diagnostic = crate::gate::protocol::DiagnosticOperation {
            inputs: None,
            operation: "focused_command".to_owned(),
            vm_case: None,
            vm_selection: None,
            command: Some("make focused".to_owned()),
            fresh_install: None,
        };
        let attempt = attempt(1);
        let header = GateLogHeader {
            preview: None,
            ..header(&attempt, &PreviewScope::Bundle, &worktree)
        };
        let target = outside.join("target");
        seeddesk_atomic_file::write(&target, "kept").unwrap();
        std::os::unix::fs::symlink(&target, directory.join(format!("{attempt}.log"))).unwrap();
        assert!(GateOutputLog::create_diagnostic(&worktree, &header, &diagnostic).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "kept");

        fs::remove_dir_all(worktree.join(".artifacts")).unwrap();
        std::os::unix::fs::symlink(&outside, worktree.join(".artifacts")).unwrap();
        let error = GateOutputLog::create_diagnostic(&worktree, &header, &diagnostic)
            .err()
            .unwrap();
        assert!(
            format!("{error:#}").contains(&format!(
                "{} is in the way",
                worktree.join(".artifacts").display()
            )),
            "{error:#}"
        );
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    }

    #[test]
    fn diagnostic_output_survives_later_attempts() {
        let temporary = tempfile::tempdir().unwrap();
        let worktree = temporary.path();
        let command = "./scripts/cargo.sh check -p seeddesk-mutator \"$x\"";
        let diagnostic = crate::gate::protocol::DiagnosticOperation {
            inputs: None,
            operation: "focused_command".to_owned(),
            vm_case: None,
            vm_selection: None,
            command: Some(command.to_owned()),
            fresh_install: None,
        };
        let mut paths = Vec::new();
        for index in 1..=10 {
            let attempt = attempt(index);
            let header = GateLogHeader {
                preview: None,
                ..header(&attempt, &PreviewScope::Bundle, worktree)
            };
            let log = GateOutputLog::create_diagnostic(worktree, &header, &diagnostic).unwrap();
            let path = worktree
                .join(DIAGNOSTIC_LOG_DIRECTORY)
                .join(format!("{attempt}.log"));
            assert_eq!(log.agent_path(), path);
            assert_eq!(
                retained_diagnostic_log(worktree, &attempt),
                Some(path.clone())
            );
            log.append(GateLogStream::Stderr, b"error[E0308]: mismatched types\n");
            log.note_exit(101 << 8);
            log.finish(GateLogResult::Failed, Duration::from_secs(3));
            // The modification times decide which are newest.
            let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000 * u64::from(index));
            File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(modified)
                .unwrap();
            paths.push(path);
        }
        let written = lines(paths.last().unwrap());
        let first = marked(&written[0], GATE_LOG_HEADER_MARKER);
        assert_eq!(first["gate"], "Focused command");
        assert_eq!(first["operation"], "focused_command");
        assert_eq!(first["command"], command);
        assert_eq!(written[1], "error[E0308]: mismatched types");
        let last = marked(written.last().unwrap(), GATE_LOG_FOOTER_MARKER);
        assert_eq!(last["result"], "failed");
        let kept: Vec<bool> = paths.iter().map(|path| path.exists()).collect();
        assert_eq!(kept, [true; 10]);
        assert_eq!(
            retained_diagnostic_log(worktree, &attempt(1)),
            Some(paths[0].clone())
        );
        assert_eq!(retained_diagnostic_log(worktree, "../escape"), None);
    }

    #[test]
    fn a_full_log_disk_remains_an_in_memory_host_condition() {
        let temporary = tempfile::tempdir().unwrap();
        let log = GateOutputLog::create(
            temporary.path(),
            &header(&attempt(1), &PreviewScope::Bundle, Path::new("/fixture")),
            None,
        )
        .unwrap();
        log.state.lock().unwrap().file =
            Some(OpenOptions::new().write(true).open("/dev/full").unwrap());
        log.append(GateLogStream::Stderr, b"the lane's actual output\n");
        assert!(log.storage_exhausted());
        assert!(log.state.lock().unwrap().lease.is_none());
        log.append(GateLogStream::Stdout, b"later output still drains\n");
        assert!(log.storage_exhausted());
    }

    #[test]
    fn a_log_names_its_attempt_and_commit_holds_both_streams_and_closes_with_its_result() {
        let temporary = tempfile::tempdir().unwrap();
        let shared = temporary.path();
        let attempt = attempt(1);
        let worktree = Path::new("/worktrees/chat-3");
        let repositories = vec![("tools".to_owned(), "a".repeat(40))];
        let log = GateOutputLog::create(
            shared,
            &GateLogHeader {
                expected_repositories: &repositories,
                ..header(&attempt, &PreviewScope::Bundle, worktree)
            },
            None,
        )
        .unwrap();
        let name = gate_log_name(CHAT, &attempt);
        assert_eq!(
            log.agent_path(),
            shared.join(CHAT_STORE_DIRECTORY_NAME).join(&name),
            "an agent reads it beside its chat's transcript"
        );
        let path = shared.join(GATE_LOG_DIRECTORY_NAME).join(&name);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        log.append(GateLogStream::Stdout, b"compiling\n");
        // A character split across two reads of one stream, with the other
        // stream's read landing between them, still arrives whole.
        log.append(GateLogStream::Stdout, &"caf\u{e9}".as_bytes()[..4]);
        log.append(GateLogStream::Stderr, b"warning\n");
        log.append(GateLogStream::Stdout, &"\u{e9}".as_bytes()[1..]);
        log.append(GateLogStream::Stdout, b" done\x00\xff\n");
        log.note_exit(2 << 8);
        log.record_detail("Mutator rejected a nominally successful gate\n");
        log.finish(GateLogResult::Failed, Duration::from_millis(1500));

        let text = fs::read_to_string(&path).expect("the log is always UTF-8 text");
        assert!(!text.contains('\0'), "no NUL makes grep call it binary");
        let written = lines(&path);
        let header = marked(&written[0], GATE_LOG_HEADER_MARKER);
        assert_eq!(header["chat"], CHAT);
        assert_eq!(header["attempt"], attempt);
        assert_eq!(header["commit"], "25e25e58a865333f5887c04a91e1df731fa0d952");
        assert_eq!(header["expected_repositories"], json!(repositories));
        assert_eq!(header["gate"], "Authoritative gate");
        assert_eq!(header["preview"]["preview"], "bundle");
        assert_eq!(
            header["gate_progress"],
            format!("/worktrees/chat-3/.artifacts/gate-progress/{attempt}")
        );
        assert_eq!(
            &written[1..5],
            [
                "compiling",
                "cafwarning",
                "\u{e9} done\u{fffd}\u{fffd}",
                "Mutator rejected a nominally successful gate",
            ]
        );
        let footer = marked(&written[5], GATE_LOG_FOOTER_MARKER);
        assert_eq!(written.len(), 6);
        assert_eq!(footer["result"], "failed");
        assert_eq!(footer["make_exit"], "exit status: 2");
        assert_eq!(footer["ended_by"], serde_json::Value::Null);
        assert_eq!(footer["elapsed_ms"], 1500);
        assert_eq!(footer["output_bytes"], footer["retained_output_bytes"]);

        log.append(GateLogStream::Stdout, b"late\n");
        assert_eq!(lines(&path).len(), 6);
    }

    #[test]
    fn runaway_output_keeps_its_start_and_its_end_and_says_what_it_left_out() {
        let temporary = tempfile::tempdir().unwrap();
        let attempt = attempt(2);
        let log = GateOutputLog::create(
            temporary.path(),
            &header(&attempt, &PreviewScope::Bundle, Path::new("/w")),
            None,
        )
        .unwrap();
        let line = format!("{}\n", "\u{e9}".repeat(511));
        let lines_written =
            (MAX_RETAINED_LEADING_OUTPUT_BYTES + 3 * RETAINED_TRAILING_OUTPUT_BYTES) / line.len();
        for index in 0..lines_written {
            let text = if index + 1 == lines_written {
                "the verdict\n".to_owned()
            } else {
                line.clone()
            };
            log.append(GateLogStream::Stdout, text.as_bytes());
        }
        log.note_termination(GATE_LOG_ENDED_BY_CLIENT_EXIT);
        log.note_termination(GATE_LOG_ENDED_BY_HOST_STOP);
        log.finish(GateLogResult::Interrupted, Duration::ZERO);
        let path = temporary
            .path()
            .join(GATE_LOG_DIRECTORY_NAME)
            .join(gate_log_name(CHAT, &attempt));
        let length = fs::metadata(&path).unwrap().len();
        assert!(length <= MAX_RETAINED_LOG_BYTES, "{length}");
        let text = fs::read_to_string(&path).expect("every cut falls between characters");
        assert!(text.contains("bytes between them were not retained."));
        let lines = text.lines().collect::<Vec<_>>();
        assert_eq!(lines[lines.len() - 2], "the verdict");
        let footer = marked(lines[lines.len() - 1], GATE_LOG_FOOTER_MARKER);
        assert_eq!(footer["result"], "interrupted");
        assert_eq!(
            footer["ended_by"], GATE_LOG_ENDED_BY_CLIENT_EXIT,
            "the first reason the broker stopped the gate stands"
        );
        let total = footer["output_bytes"].as_u64().unwrap();
        let retained = footer["retained_output_bytes"].as_u64().unwrap();
        assert!(retained < total);
        assert!(
            retained <= (MAX_RETAINED_LEADING_OUTPUT_BYTES + RETAINED_TRAILING_OUTPUT_BYTES) as u64
        );
    }

    #[test]
    fn gate_evidence_survives_later_passing_attempts_and_archive() {
        let temporary = tempfile::tempdir().unwrap();
        let shared = temporary.path();
        for index in 0..12 {
            let log = GateOutputLog::create(
                shared,
                &header(&attempt(index), &PreviewScope::Bundle, Path::new("/w")),
                None,
            )
            .unwrap();
            log.append(GateLogStream::Stderr, b"failure evidence\n");
            log.finish(GateLogResult::Passed, Duration::ZERO);
        }
        seeddesk_atomic_file::write(shared.join(format!("{CHAT}.archived")), "").unwrap();
        let logs = retained_gate_log_paths(shared);
        assert_eq!(logs.len(), 12);
        for path in logs {
            assert!(fs::read_to_string(path)
                .unwrap()
                .contains("failure evidence"));
        }
    }

    #[test]
    fn failed_retention_setup_leaves_no_empty_log_or_latest_link() {
        let temporary = tempfile::tempdir().unwrap();
        let shared = temporary.path();
        let result = GateOutputLog::create_with_retention_setup(
            shared,
            &header(&attempt(1), &PreviewScope::Bundle, Path::new("/w")),
            None,
            |_| Err(io::Error::other("retention setup failed").into()),
        );
        assert!(result.is_err());
        assert!(!shared
            .join(GATE_LOG_DIRECTORY_NAME)
            .join(gate_log_name(CHAT, &attempt(1)))
            .exists());
        assert!(latest_gate_log(shared, CHAT).is_none());
    }

    #[test]
    fn only_a_chat_and_an_attempt_identity_make_a_gate_log_name() {
        let name = gate_log_name(CHAT, &attempt(7));
        assert_eq!(name, format!("{CHAT}.gate-{}.log", attempt(7)));
        assert_eq!(
            gate_log_name_parts(&name),
            Some((CHAT, attempt(7).as_str()))
        );
        for other in [
            format!("{CHAT}.jsonl"),
            format!("{CHAT}.gate-{}.log.tmp", attempt(7)),
            format!("{CHAT}.gate-short.log"),
            format!("{}.gate-{}.log", &CHAT[..31], attempt(7)),
            format!("{}.gate-{}.log", CHAT.to_uppercase(), attempt(7)),
        ] {
            assert!(!is_gate_log_name(&other), "{other}");
        }
    }

    #[test]
    fn gate_log_client_exit_reason_names_each_broker_operation() {
        use crate::gate::diagnostic_inputs::{DiagnosticInputFile, DiagnosticInputs};
        use crate::gate::protocol::{
            BuildRequestKind, FocusedCommand, TestAllProfileMode, VmTestMode,
        };

        let scene_command = FocusedCommand::parse(
            "EXPORT=.artifacts/footage/demo make footage SCENES=script.footage",
        )
        .unwrap()
        .with_inputs(DiagnosticInputs {
            schema: 1,
            files: vec![DiagnosticInputFile {
                name: "script.footage".to_owned(),
                source: "scene.footage".to_owned(),
                size_bytes: 12,
                sha256: "a".repeat(64),
            }],
        })
        .unwrap();
        let footage_command = FocusedCommand::parse("make footage SCENES=demo").unwrap();
        let focused_command =
            FocusedCommand::parse("./scripts/cargo.sh test -p seeddesk-core").unwrap();

        assert_eq!(
            gate_log_ended_by_client_exit(BuildRequestKind::Acceptance, None),
            "its make check client leaving without parking"
        );
        assert_eq!(
            gate_log_ended_by_client_exit(BuildRequestKind::FlakeGate, None),
            "its make flake-gate client leaving without parking"
        );
        assert_eq!(
            gate_log_ended_by_client_exit(BuildRequestKind::FocusedCommand, Some(&scene_command)),
            "its make scene client leaving without parking"
        );
        assert_eq!(
            gate_log_ended_by_client_exit(BuildRequestKind::FocusedCommand, Some(&footage_command)),
            "its make footage client leaving without parking"
        );
        assert_eq!(
            gate_log_ended_by_client_exit(BuildRequestKind::FocusedCommand, Some(&focused_command)),
            "its make focused client leaving without parking"
        );
        assert_eq!(
            gate_log_ended_by_client_exit(BuildRequestKind::FocusedVm(VmTestMode::Vkms), None),
            "its make test-vm client leaving without parking"
        );
        assert_eq!(
            gate_log_ended_by_client_exit(BuildRequestKind::VmLab { fault_twins: false }, None,),
            "its make vm-build client leaving without parking"
        );
        assert_eq!(
            gate_log_ended_by_client_exit(
                BuildRequestKind::TestAllProfile(TestAllProfileMode::Light),
                None,
            ),
            "its make test-all-profile client leaving without parking"
        );
        assert_eq!(
            gate_log_ended_by_client_exit(BuildRequestKind::FreshInstall, None),
            "its make fresh-install-test client leaving without parking"
        );
        assert_eq!(
            gate_log_ended_by_client_exit(BuildRequestKind::PreviewBuild, None),
            "its make preview-build client leaving without parking"
        );
    }
}
