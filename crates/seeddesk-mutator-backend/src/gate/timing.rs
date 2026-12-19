//! Bounded diagnostic intervals, never acceptance evidence. All clocks are
//! CLOCK_MONOTONIC on this host; parent and child intervals are non-additive.

use super::protocol::BuildRequestKind;
use crate::ChatWorkspace;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

pub const TIMING_ENV: &str = "SEEDDESK_BUILD_TIMING_ATTEMPT";
const MAX_BYTES: usize = 16 * 1024;

/// CLOCK_MONOTONIC for a diagnostic interval that is only ever reported:
/// measurement time.
pub fn monotonic_ns() -> u64 {
    u64::try_from(seeddesk_core::clock::measurement_monotonic().as_nanos()).unwrap_or(u64::MAX)
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Succeeded,
    Failed,
    Cancelled,
    Skipped,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Admission,
    Preparation,
    SandboxSetup,
    SandboxExecution,
    ArtifactRetention,
    OutputDrain,
    Validation,
    AppComposition,
    ProofPersistence,
    Completion,
}

impl Stage {
    const ALL: [Self; 10] = [
        Self::Admission,
        Self::Preparation,
        Self::SandboxSetup,
        Self::SandboxExecution,
        Self::ArtifactRetention,
        Self::OutputDrain,
        Self::Validation,
        Self::AppComposition,
        Self::ProofPersistence,
        Self::Completion,
    ];
}

#[derive(Clone, Debug, Serialize)]
pub struct Interval {
    start_ns: Option<u64>,
    end_ns: Option<u64>,
    outcome: Outcome,
}

impl Default for Interval {
    fn default() -> Self {
        Self {
            start_ns: None,
            end_ns: None,
            outcome: Outcome::Skipped,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TimingIdentity {
    pub attempt: String,
    pub revision: String,
    pub operation: String,
    pub admitted_ns: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TimingCancellation {
    pub cancelled_attempt: String,
}

impl TimingIdentity {
    pub fn valid(&self) -> bool {
        fixed_hex(&self.attempt, 32)
            && fixed_hex(&self.revision, 40)
            && matches!(
                self.operation.as_str(),
                "acceptance"
                    | "flake_gate"
                    | "profile_light"
                    | "profile_heavy"
                    | "vm_lab"
                    | "focused_vm_vkms"
                    | "focused_vm_full"
                    | "focused_vm_desktop"
                    | "focused_vm_mutator"
                    | "focused_command"
                    | "fresh_install"
                    | "preview_build"
            )
            && self.admitted_ns > 0
    }
}

fn fixed_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Clone, Debug, Serialize)]
struct Record {
    schema: u32,
    clock: &'static str,
    boundary: &'static str,
    intervals_are_inclusive_and_non_additive: bool,
    identity: TimingIdentity,
    diagnostic_only: bool,
    /// The observer level a person asked this attempt to carry, if any. An
    /// observed acceptance is still an acceptance; its intervals include the
    /// observer's cost, and this says so.
    observed: Option<&'static str>,
    end_ns: Option<u64>,
    outcome: Outcome,
    source_may_be_dirty: bool,
    provenance_at_start: Provenance,
    provenance_at_finish: Option<Provenance>,
    stages: BTreeMap<Stage, Interval>,
}

#[derive(Clone, Debug, Serialize)]
struct Provenance {
    host_load_average: Option<[f64; 3]>,
    available_parallelism: Option<usize>,
    root_target_present: Option<bool>,
    shared_and_kernel_caches_uncontrolled: bool,
    observer: &'static str,
}

impl Provenance {
    fn capture(root: &Path) -> Self {
        let mut host_load_average = [0.0; 3];
        // Fixed numeric host evidence only; no process or path inventory.
        let captured = unsafe { libc::getloadavg(host_load_average.as_mut_ptr(), 3) };
        Self {
            host_load_average: (captured == 3).then_some(host_load_average),
            available_parallelism: std::thread::available_parallelism().ok().map(usize::from),
            root_target_present: match fs::metadata(root.join("target")) {
                Ok(metadata) => Some(metadata.is_dir()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(false),
                Err(_) => None,
            },
            shared_and_kernel_caches_uncontrolled: true,
            observer:
                "fixed monotonic stage boundaries, bounded JSON, optional script marker processes",
        }
    }
}

#[derive(Default)]
struct State {
    record: Option<Record>,
    stages: BTreeMap<Stage, Interval>,
    admitted_ns: u64,
    cancelled: bool,
}

#[derive(Clone, Default)]
pub struct BuildTiming(Arc<Mutex<State>>);

impl BuildTiming {
    pub fn admit(&self, admitted_ns: u64, authenticated_ns: u64) {
        if let Ok(mut state) = self.0.lock() {
            state.admitted_ns = admitted_ns;
            state.stages.insert(
                Stage::Admission,
                Interval {
                    start_ns: Some(admitted_ns),
                    end_ns: Some(authenticated_ns),
                    outcome: Outcome::Succeeded,
                },
            );
        }
    }

    pub fn configure(
        &self,
        attempt: &str,
        revision: &str,
        kind: BuildRequestKind,
        root: &Path,
        profile: bool,
    ) -> Option<TimingIdentity> {
        let mut state = self.0.lock().ok()?;
        let identity = TimingIdentity {
            attempt: attempt.to_owned(),
            revision: revision.to_owned(),
            admitted_ns: state.admitted_ns,
            operation: match kind {
                BuildRequestKind::Acceptance => "acceptance",
                BuildRequestKind::FlakeGate => "flake_gate",
                BuildRequestKind::TestAllProfile(super::protocol::TestAllProfileMode::Light) => {
                    "profile_light"
                }
                BuildRequestKind::TestAllProfile(_) => "profile_heavy",
                BuildRequestKind::VmLab { .. } => "vm_lab",
                BuildRequestKind::FocusedVm(super::protocol::VmTestMode::Vkms) => "focused_vm_vkms",
                BuildRequestKind::FocusedVm(super::protocol::VmTestMode::Full) => "focused_vm_full",
                BuildRequestKind::FocusedVm(super::protocol::VmTestMode::Desktop) => {
                    "focused_vm_desktop"
                }
                BuildRequestKind::FocusedVm(super::protocol::VmTestMode::Mutator) => {
                    "focused_vm_mutator"
                }
                BuildRequestKind::FocusedCommand => "focused_command",
                BuildRequestKind::FreshInstall => "fresh_install",
                BuildRequestKind::PreviewBuild => "preview_build",
            }
            .to_owned(),
        };
        if !identity.valid() {
            return None;
        }
        state.record = Some(Record {
            schema: 1, clock: "host CLOCK_MONOTONIC nanoseconds",
            boundary: "socket accepted through response and duration-history epilogue; epilogue may outlive the client wait",
            intervals_are_inclusive_and_non_additive: true,
            identity: identity.clone(), diagnostic_only: true,
            observed: profile.then_some("light"),
            end_ns: None, outcome: Outcome::Failed,
            source_may_be_dirty: matches!(kind, BuildRequestKind::FocusedVm(_) | BuildRequestKind::TestAllProfile(_) | BuildRequestKind::FocusedCommand),
            provenance_at_start: Provenance::capture(root), provenance_at_finish: None,
            stages: BTreeMap::new(),
        });
        // Persist at admission too; end_ns == null denotes unfinished work, never a pass or
        // failure.
        if let Some(record) = state.record.as_ref() {
            if let Ok(encoded) = serde_json::to_vec(record) {
                write_record(root, "broker", &encoded);
            }
        }
        Some(identity)
    }

    pub fn stage(&self, stage: Stage) -> StageGuard {
        if let Ok(mut state) = self.0.lock() {
            state.stages.insert(
                stage,
                Interval {
                    start_ns: Some(monotonic_ns()),
                    end_ns: None,
                    outcome: Outcome::Failed,
                },
            );
        }
        StageGuard {
            timing: self.clone(),
            stage,
            outcome: Outcome::Failed,
        }
    }

    pub fn cancel(&self) {
        if let Ok(mut state) = self.0.lock() {
            state.cancelled = true;
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.lock().is_ok_and(|state| state.cancelled)
    }

    /// Cancels only if the attempt never concluded: in-flight cancellations (stopping broker,
    /// vanished client, lost finalization race, undelivered status) fire from inside, so a later
    /// shutdown must not turn an already-reported failure into a cancellation.
    pub fn cancel_if_cut_short(&self, concluded: bool, stopping: bool, cancelled: bool) {
        if !concluded && (stopping || cancelled) {
            self.cancel();
        }
    }

    pub fn finish(&self, workspace: &ChatWorkspace, succeeded: bool) {
        let Ok(mut state) = self.0.lock() else {
            return;
        };
        let Some(mut record) = state.record.take() else {
            return;
        };
        record.end_ns = Some(monotonic_ns());
        record.provenance_at_finish = Some(Provenance::capture(&workspace.path));
        record.outcome = if state.cancelled {
            Outcome::Cancelled
        } else if succeeded {
            Outcome::Succeeded
        } else {
            Outcome::Failed
        };
        record.stages = Stage::ALL
            .into_iter()
            .map(|stage| (stage, state.stages.remove(&stage).unwrap_or_default()))
            .collect();
        drop(state);
        if let Ok(encoded) = serde_json::to_vec(&record) {
            write_record(&workspace.path, "broker", &encoded);
            let _ = crate::diagnostic_line(format!(
                "mutator_build_timing {}\n",
                String::from_utf8_lossy(&encoded)
            ));
        }
    }
}

pub struct StageGuard {
    timing: BuildTiming,
    stage: Stage,
    outcome: Outcome,
}
impl StageGuard {
    pub fn succeeded(mut self) {
        self.outcome = Outcome::Succeeded;
    }
}
impl Drop for StageGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = self.timing.0.lock() {
            let cancelled = state.cancelled;
            if let Some(interval) = state.stages.get_mut(&self.stage) {
                interval.end_ns = Some(monotonic_ns());
                interval.outcome = if cancelled {
                    Outcome::Cancelled
                } else {
                    self.outcome
                };
            }
        }
    }
}

/// Chat-writable diagnostics never read by acceptance; pair attempt/revision identities since
/// cancelled clients can leave stale leaves.
fn write_record(root: &Path, role: &str, encoded: &[u8]) {
    if encoded.len() > MAX_BYTES {
        return;
    }
    // Chat sandboxes can write the checkout, so use HeldDirectory to avoid following symlinks.
    let write = || -> anyhow::Result<()> {
        let directory = crate::HeldDirectory::open(root, "gated checkout")?
            .child(".artifacts/build-timings", crate::Create::IfMissing)?; // gate-output: the host writes timing records here, through held folders
                                                                           // Two clients can finish relaying in a different order. Serialize only
                                                                           // this tiny diagnostic replacement; never wait on it or stall a gate.
        use seeddesk_core::lock_diagnostics::{CrossProcessLockPurpose, HeldFlock, LockMode};
        let lock = directory.open_or_create_lock(format!("latest-{role}.lock"))?;
        let Ok(_held) = HeldFlock::acquire(
            lock,
            LockMode::Exclusive,
            true,
            CrossProcessLockPurpose::GateDurationRecord,
        )?
        else {
            return Ok(());
        };
        directory.replace(format!("latest-{role}.json"), encoded)?;
        let document: serde_json::Value = serde_json::from_slice(encoded)?;
        if let Some(attempt) = document["identity"]["attempt"]
            .as_str()
            .filter(|attempt| fixed_hex(attempt, 32))
        {
            let history = directory.child("history", crate::Create::IfMissing)?;
            let retained = std::ffi::OsString::from(format!("{attempt}-{role}.json"));
            history.replace(&retained, encoded)?;
            let mut entries = history
                .entries()?
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .ends_with(&format!("-{role}.json"))
                })
                .filter_map(|entry| {
                    Some((entry.metadata().ok()?.modified().ok()?, entry.file_name()))
                })
                .collect::<Vec<_>>();
            entries.sort();
            let expired = entries.len().saturating_sub(512);
            for (_, name) in entries.into_iter().take(expired) {
                if name != retained {
                    history.remove_file(name)?;
                }
            }
        }
        Ok(())
    };
    let _ = write();
}

pub fn record_client(
    root: &Path,
    identity: &TimingIdentity,
    started_ns: u64,
    connected_ns: u64,
    ended_ns: u64,
    outcome: Outcome,
) {
    if !identity.valid()
        || !(started_ns > 0
            && started_ns <= connected_ns
            && connected_ns <= ended_ns
            && started_ns <= identity.admitted_ns
            && identity.admitted_ns <= ended_ns)
    {
        return;
    }
    // accept can race the client's return from connect: only start -> accept
    // is a queue/admission interval. Never subtract connect-return from accept.
    let value = serde_json::json!({
        "schema": 1, "identity": identity, "diagnostic_only": true,
        "clock": "host CLOCK_MONOTONIC nanoseconds",
        "boundary": "build client entry before environment lookup/connect through final status or relay error; excludes invoking make/shell startup and timing record write",
        "outcome": outcome, "start_ns": started_ns, "connected_ns": connected_ns,
        "end_ns": ended_ns, "total_ns": ended_ns - started_ns,
        "queue_and_connect_ns": identity.admitted_ns - started_ns,
        "after_admission_ns": ended_ns - identity.admitted_ns,
        "queue_includes_client_setup_and_socket_admission": true,
        "broker_and_script_stages_are_non_additive_and_epilogue_may_outlive_client": true,
    });
    if let Ok(encoded) = serde_json::to_vec(&value) {
        write_record(root, "client", &encoded);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_closes_an_active_stage_without_inventing_unreached_work() {
        let timing = BuildTiming::default();
        let guard = timing.stage(Stage::SandboxExecution);
        timing.cancel();
        drop(guard);
        let state = timing.0.lock().unwrap();
        let interval = &state.stages[&Stage::SandboxExecution];
        assert_eq!(interval.outcome, Outcome::Cancelled);
        assert!(interval.end_ns >= interval.start_ns);
        assert!(!state.stages.contains_key(&Stage::ProofPersistence));
        assert_eq!(Interval::default().outcome, Outcome::Skipped);
        assert!(
            state.record.is_none(),
            "unclassified work cannot emit a record"
        );
    }

    #[test]
    fn a_shutdown_after_a_gate_answered_its_client_is_not_that_gate_cancellation() {
        let timing = BuildTiming::default();
        timing.cancel_if_cut_short(true, true, false);
        assert!(!timing.is_cancelled());
        let timing = BuildTiming::default();
        timing.cancel_if_cut_short(false, true, false);
        assert!(timing.is_cancelled());
        let timing = BuildTiming::default();
        timing.cancel_if_cut_short(false, false, true);
        assert!(timing.is_cancelled());
        // A broker-internal failure with neither is still a failure.
        let timing = BuildTiming::default();
        timing.cancel_if_cut_short(false, false, false);
        assert!(!timing.is_cancelled());
    }

    #[test]
    fn failure_and_success_close_nested_intervals_without_adding_them() {
        let timing = BuildTiming::default();
        let parent = timing.stage(Stage::SandboxExecution);
        timing.stage(Stage::ArtifactRetention).succeeded();
        drop(parent);
        let state = timing.0.lock().unwrap();
        let parent = &state.stages[&Stage::SandboxExecution];
        let child = &state.stages[&Stage::ArtifactRetention];
        assert_eq!(parent.outcome, Outcome::Failed);
        assert_eq!(child.outcome, Outcome::Succeeded);
        assert!(parent.start_ns <= child.start_ns && child.end_ns <= parent.end_ns);
        // Neither interval's duration is mutated to include its child's length.
        assert!(
            parent.end_ns.unwrap() - parent.start_ns.unwrap()
                >= child.end_ns.unwrap() - child.start_ns.unwrap()
        );
    }

    #[test]
    fn invalid_client_clock_and_identity_emit_no_files() {
        let directory = tempfile::tempdir().unwrap();
        let identity = TimingIdentity {
            attempt: "a".repeat(32),
            revision: "b".repeat(40),
            operation: "acceptance".to_owned(),
            admitted_ns: 10,
        };
        record_client(directory.path(), &identity, 0, 2, 12, Outcome::Succeeded);
        let invalid = TimingIdentity {
            revision: "private content".to_owned(),
            ..identity
        };
        record_client(directory.path(), &invalid, 1, 2, 12, Outcome::Succeeded);
        assert!(!directory.path().join(".artifacts").exists());
    }

    #[test]
    fn a_record_replaces_links_at_its_names_and_never_writes_through_them() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("checkout");
        let directory = root.join(".artifacts/build-timings");
        fs::create_dir_all(directory.join("history")).unwrap();
        let outside = temporary.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let attempt = "a".repeat(32);
        let names = [
            directory.join("latest-client.json"),
            directory
                .join("history")
                .join(format!("{attempt}-client.json")),
        ];
        for (index, name) in names.iter().enumerate() {
            let target = outside.join(index.to_string());
            seeddesk_atomic_file::write(&target, "kept").unwrap();
            std::os::unix::fs::symlink(&target, name).unwrap();
        }
        let encoded = serde_json::to_vec(&serde_json::json!({
            "identity": {"attempt": attempt}
        }))
        .unwrap();
        write_record(&root, "client", &encoded);
        for (index, name) in names.iter().enumerate() {
            assert_eq!(
                fs::read_to_string(outside.join(index.to_string())).unwrap(),
                "kept"
            );
            assert!(!fs::symlink_metadata(name).unwrap().file_type().is_symlink());
            assert_eq!(fs::read(name).unwrap(), encoded);
        }
    }

    #[test]
    fn a_record_below_a_linked_folder_writes_nothing() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("checkout");
        fs::create_dir(&root).unwrap();
        let outside = temporary.path().join("outside");
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join(".artifacts")).unwrap();
        let encoded = serde_json::to_vec(&serde_json::json!({
            "identity": {"attempt": "a".repeat(32)}
        }))
        .unwrap();
        write_record(&root, "client", &encoded);
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    }
}
