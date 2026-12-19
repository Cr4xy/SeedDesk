//! UI projection for the Flake Gate: each changed test needs 5 passing runs (or sign-offs,
//! indistinguishable from observed runs) per `tjm.json` job before the authoritative gate starts.
//! Proofs key on test content in `SDScheduler`'s `proofs_flake.txt` per chat so unrelated edits or
//! reverts keep them; records and execution live elsewhere.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Fallback repetition count when the host omits it; the host owns the real count and sends it with
/// each projection so the window draws the right dot row.
pub const DEFAULT_FLAKE_REPETITIONS: u32 = 5;
/// The most repetitions one test's progress is drawn as. The dots are a row a
/// person reads at a glance, so a host naming more than this is not believed.
pub const MAX_FLAKE_REPETITIONS: u32 = 16;
/// The most tests one projection lists. Everything past it is counted rather
/// than carried, so a range that changed hundreds of tests still draws.
pub const MAX_FLAKE_CHECKS: usize = 512;
const MAX_FLAKE_TEXT_BYTES: usize = 200;
const MAX_FLAKE_DETAIL_BYTES: usize = 2_000;

/// Keep one bounded field inside its limit without inventing a suffix a
/// person would read as part of the name.
fn bounded_flake_text(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// Maps Flake Gate job-tier names to UI labels to keep internal vocabulary out of the panel;
/// unknown kinds fall back to a generic test label instead of printing raw names.
pub fn flake_check_kind_label(tier: &str) -> &'static str {
    match tier {
        "tests-job" => "Test job",
        "vm-job" => "VM job",
        _ => "Test",
    }
}

/// Where a test stands in the Flake Gate; `Repeated` persists until the test's content changes,
/// with no record of when, which commit, or whether a sign-off supplied runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "standing", rename_all = "snake_case")]
pub enum FlakeCheckStanding {
    Outstanding,
    /// Its runs passed, or were signed off, to the full count.
    Repeated,
    Failed {
        attempted: u32,
        passed: u32,
        detail: String,
    },
    Unqualifiable {
        reason: String,
    },
}

impl FlakeCheckStanding {
    pub fn established(&self) -> bool {
        matches!(self, Self::Repeated)
    }

    pub fn remaining(&self) -> bool {
        !self.established()
    }

    pub fn can_be_signed_off(&self) -> bool {
        !self.established()
    }

    pub fn row_text(&self, required: u32) -> String {
        match self {
            Self::Outstanding => "waiting".to_owned(),
            Self::Repeated => format!("repeated {required} times"),
            Self::Failed { attempted, .. } => format!("failed on run {attempted} of {required}"),
            Self::Unqualifiable { .. } => "cannot be repeated here".to_owned(),
        }
    }

    pub fn detail_text(&self) -> Option<&str> {
        match self {
            Self::Failed { detail, .. } if !detail.is_empty() => Some(detail),
            Self::Unqualifiable { reason } if !reason.is_empty() => Some(reason),
            _ => None,
        }
    }

    fn bounded(self) -> Self {
        match self {
            Self::Failed {
                attempted,
                passed,
                detail,
            } => Self::Failed {
                attempted,
                passed,
                detail: bounded_flake_text(&detail, MAX_FLAKE_DETAIL_BYTES),
            },
            Self::Unqualifiable { reason } => Self::Unqualifiable {
                reason: bounded_flake_text(&reason, MAX_FLAKE_DETAIL_BYTES),
            },
            standing => standing,
        }
    }
}

/// One flake proof the Flake Gate has something to say about: one changed
/// test file, and one test job its entry names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlakeCheckWire {
    /// The Flake Gate's exact identity for this row. A sign-off addresses this.
    pub identity: String,
    pub name: String,
    pub tier: String,
    /// The job the runs are made in.
    pub container: String,
    /// Content hash key under which `SDScheduler` records passing runs; sign-offs bind to it so a
    /// decision cannot survive an edit to the test.
    pub fingerprint: String,
    pub standing: FlakeCheckStanding,
    #[serde(default, skip_serializing_if = "count_is_zero")]
    pub passed_runs: u32,
    /// The job and the file the flake proof is for. A row an older Flake Gate
    /// wrote has neither.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

impl FlakeCheckWire {
    pub fn kind_label(&self) -> &'static str {
        flake_check_kind_label(&self.tier)
    }

    pub fn row_text(&self, required: u32) -> String {
        match &self.standing {
            FlakeCheckStanding::Outstanding if self.passed_runs > 0 => format!(
                "{} of {required} runs passed",
                self.passed_runs.min(required)
            ),
            standing => standing.row_text(required),
        }
    }

    fn bounded(self) -> Self {
        Self {
            identity: self.identity,
            name: bounded_flake_text(&self.name, MAX_FLAKE_TEXT_BYTES),
            tier: bounded_flake_text(&self.tier, MAX_FLAKE_TEXT_BYTES),
            container: bounded_flake_text(&self.container, MAX_FLAKE_TEXT_BYTES),
            fingerprint: self.fingerprint,
            standing: self.standing.bounded(),
            passed_runs: self.passed_runs,
            job: self.job,
            path: self.path,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlakeGateRunWire {
    pub elapsed_millis: u64,
    /// Alive but waiting for shared host capacity rather than working.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub queued: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// 1-based index of the repetition in flight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repetition: Option<u32>,
    /// The declared machine the run is on, for the panel alone: the top line
    /// answers what is running, not which machine it is running on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub tests_done: u32,
    pub tests_total: u32,
    /// How many tests of this run have already failed their repetitions. A
    /// long run that has already lost must not read as one going well.
    #[serde(default, skip_serializing_if = "count_is_zero")]
    pub failures: u32,
    /// Estimated finish timestamp from recorded durations of remaining runs and builds; absent
    /// while any lacks measurements or when the Flake Gate is too old to estimate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_unix_ms: Option<u64>,
}

fn count_is_zero(count: &u32) -> bool {
    *count == 0
}

impl FlakeGateRunWire {
    fn bounded(self) -> Self {
        Self {
            profile: self
                .profile
                .map(|profile| bounded_flake_text(&profile, MAX_FLAKE_TEXT_BYTES)),
            ..self
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlakeGateWire {
    pub required_repetitions: u32,
    /// Every test this revision's range selected, established or not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<FlakeCheckWire>,
    #[serde(default, skip_serializing_if = "count_is_zero_usize")]
    pub omitted: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<FlakeGateRunWire>,
}

fn count_is_zero_usize(count: &usize) -> bool {
    *count == 0
}

impl FlakeGateWire {
    /// Applies UI bounds on receipt so the host never decides how many rows the window lays out.
    pub fn bounded(self) -> Self {
        let omitted = self.omitted + self.checks.len().saturating_sub(MAX_FLAKE_CHECKS);
        Self {
            required_repetitions: self.required_repetitions.clamp(1, MAX_FLAKE_REPETITIONS),
            checks: self
                .checks
                .into_iter()
                .take(MAX_FLAKE_CHECKS)
                .map(FlakeCheckWire::bounded)
                .collect(),
            omitted,
            running: self.running.map(FlakeGateRunWire::bounded),
        }
    }

    /// Count of tests still blocking the authoritative gate, including omitted tests past the
    /// display bound so truncation never falsely implies the gate is nearly ready.
    pub fn remaining(&self) -> usize {
        self.checks
            .iter()
            .filter(|check| check.standing.remaining())
            .count()
            + self.omitted
    }

    pub fn required(&self) -> bool {
        self.remaining() > 0
    }

    pub fn running_check(&self) -> Option<&FlakeCheckWire> {
        let identity = self.running.as_ref()?.check.as_deref()?;
        self.checks.iter().find(|check| check.identity == identity)
    }

    /// What the top of the window calls the test being repeated. A run naming
    /// a test this projection does not carry still says a run is going on.
    pub fn running_check_name(&self) -> Option<&str> {
        self.running_check().map(|check| check.name.as_str())
    }

    pub fn signable(&self) -> impl Iterator<Item = &FlakeCheckWire> {
        self.checks
            .iter()
            .filter(|check| check.standing.can_be_signed_off())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlakeSignOffScope {
    /// Each test counts as passed without being repeated at all.
    #[default]
    Tests,
    /// Each test needs one passing run fewer: the run of the pass the Flake
    /// Gate is on, or its next one where that run already passed.
    OnePass,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlakeSignOffTarget {
    pub identity: String,
    /// Test content hash when the card was raised; presses are refused on mismatch so a sign-off
    /// never approves a test edited while the card stood open.
    pub fingerprint: String,
    /// What the card shows for it, so the frozen card can name the tests
    /// without reading a projection that is free to move underneath it.
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlakeSignOffRequest {
    /// The chat whose tests these are. A card never follows the reader to
    /// another chat.
    pub chat: String,
    pub targets: Vec<FlakeSignOffTarget>,
    pub scope: FlakeSignOffScope,
    /// Card identity covering every target and scope; compared against the rendered frame's card so
    /// a press lands only on the exact card the person saw.
    pub digest: String,
}

impl FlakeSignOffRequest {
    pub fn new(chat: String, targets: Vec<FlakeSignOffTarget>, scope: FlakeSignOffScope) -> Self {
        let digest = flake_sign_off_digest(&chat, &targets, scope);
        Self {
            chat,
            targets,
            scope,
            digest,
        }
    }

    /// Checks that the live projection still matches every target and fingerprint from when the
    /// card was raised, enforcing all-or-nothing safety while the agent edits tests concurrently.
    pub fn still_matches(&self, gate: &FlakeGateWire) -> bool {
        self.targets.iter().all(|target| {
            gate.checks.iter().any(|check| {
                check.identity == target.identity
                    && check.fingerprint == target.fingerprint
                    && check.standing.can_be_signed_off()
            })
        })
    }
}

const FLAKE_SIGN_OFF_DIGEST_DOMAIN: &[u8] = b"seeddesk-flake-gate-sign-off-v1\0";
const FLAKE_ONE_PASS_SIGN_OFF_DIGEST_DOMAIN: &[u8] = b"seeddesk-flake-gate-one-pass-sign-off-v1\0";

/// Computes the card digest over target identities, content fingerprints, and a scope-separated
/// domain so neither an edited test body nor a `OnePass` card can authorize a full sign-off.
pub fn flake_sign_off_digest(
    chat: &str,
    targets: &[FlakeSignOffTarget],
    scope: FlakeSignOffScope,
) -> String {
    let mut hash = Sha256::new();
    hash.update(match scope {
        FlakeSignOffScope::Tests => FLAKE_SIGN_OFF_DIGEST_DOMAIN,
        FlakeSignOffScope::OnePass => FLAKE_ONE_PASS_SIGN_OFF_DIGEST_DOMAIN,
    });
    hash.update(chat.as_bytes());
    hash.update([0]);
    for target in targets {
        hash.update(target.identity.as_bytes());
        hash.update([0]);
        hash.update(target.fingerprint.as_bytes());
        hash.update([0]);
    }
    seeddesk_core::digest::hex(hash.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(name: &str, standing: FlakeCheckStanding) -> FlakeCheckWire {
        FlakeCheckWire {
            identity: format!("root:{name}"),
            name: name.to_owned(),
            tier: "root".to_owned(),
            container: "seeddesk-mutator".to_owned(),
            fingerprint: format!("{name}-body"),
            standing,
            passed_runs: 0,
            job: None,
            path: None,
        }
    }

    #[test]
    fn a_one_pass_press_can_never_settle_the_tests_whole() {
        let targets = vec![FlakeSignOffTarget {
            identity: "tests-alpha:test_alpha.py".to_owned(),
            fingerprint: "a".repeat(64),
            name: "test_alpha.py".to_owned(),
        }];
        let whole =
            FlakeSignOffRequest::new("chat".to_owned(), targets.clone(), FlakeSignOffScope::Tests);
        let one_pass =
            FlakeSignOffRequest::new("chat".to_owned(), targets, FlakeSignOffScope::OnePass);
        assert_ne!(whole.digest, one_pass.digest);
        assert_eq!(
            whole.digest,
            flake_sign_off_digest("chat", &whole.targets, FlakeSignOffScope::Tests)
        );
    }

    #[test]
    fn a_row_still_collecting_its_runs_says_how_many_passed() {
        let mut row = check("tests/vm/test_alpha.py", FlakeCheckStanding::Outstanding);
        row.tier = "tests-job".to_owned();
        assert_eq!(row.row_text(5), "waiting");
        row.passed_runs = 3;
        assert_eq!(row.row_text(5), "3 of 5 runs passed");
        row.standing = FlakeCheckStanding::Failed {
            attempted: 4,
            passed: 3,
            detail: String::new(),
        };
        assert_eq!(
            row.row_text(5),
            "failed on run 4 of 5",
            "a failure clears the passes, so none is counted beside it"
        );
    }

    #[test]
    fn a_row_an_older_flake_gate_wrote_still_reads() {
        let row: FlakeCheckWire = serde_json::from_value(serde_json::json!({
            "identity": "root:fixture::one", "name": "one", "tier": "root",
            "container": "fixture", "fingerprint": "a", "standing": {"standing": "outstanding"}}))
        .unwrap();
        assert_eq!((row.passed_runs, row.job, row.path), (0, None, None));
    }

    #[test]
    fn a_repeated_test_names_its_runs() {
        let repeated = FlakeCheckStanding::Repeated;
        assert!(repeated.established());
        assert!(
            !repeated.can_be_signed_off(),
            "an established test must not offer a second decision nobody needs"
        );
        assert_eq!(repeated.row_text(5), "repeated 5 times");
        let row: FlakeCheckWire = serde_json::from_value(serde_json::json!({
            "identity": "root:one", "name": "one", "tier": "root", "container": "fixture",
            "fingerprint": "a", "standing": {"standing": "repeated", "at_unix_ms": 1, "commit": "abc"}}))
        .unwrap();
        assert_eq!(
            row.standing,
            FlakeCheckStanding::Repeated,
            "a row an older Flake Gate wrote with a time and commit still reads"
        );
    }

    #[test]
    fn an_outstanding_or_failed_test_keeps_the_authoritative_gate_shut() {
        let gate = FlakeGateWire {
            required_repetitions: 5,
            checks: vec![
                check("already_done", FlakeCheckStanding::Repeated),
                check("waiting", FlakeCheckStanding::Outstanding),
                check(
                    "broken",
                    FlakeCheckStanding::Failed {
                        attempted: 2,
                        passed: 1,
                        detail: "the pointer never reported the press".to_owned(),
                    },
                ),
            ],
            omitted: 0,
            running: None,
        };
        assert_eq!(gate.remaining(), 2);
        assert!(gate.required());
        assert_eq!(gate.checks[2].standing.row_text(5), "failed on run 2 of 5");
        assert_eq!(
            gate.signable().count(),
            2,
            "an established test is not offered a sign-off"
        );
    }

    #[test]
    fn tests_past_the_projections_bound_are_still_owed() {
        let gate = FlakeGateWire {
            required_repetitions: 5,
            checks: vec![check("done", FlakeCheckStanding::Repeated)],
            omitted: 3,
            running: None,
        };
        assert_eq!(
            gate.remaining(),
            3,
            "a test this window had no room to name is owed all the same"
        );
        assert!(gate.required());
    }

    #[test]
    fn a_host_cannot_decide_how_many_rows_or_dots_this_window_draws() {
        let gate = FlakeGateWire {
            required_repetitions: 10_000,
            checks: (0..MAX_FLAKE_CHECKS + 7)
                .map(|index| check(&format!("test_{index}"), FlakeCheckStanding::Outstanding))
                .collect(),
            omitted: 2,
            running: None,
        }
        .bounded();
        assert_eq!(gate.required_repetitions, MAX_FLAKE_REPETITIONS);
        assert_eq!(gate.checks.len(), MAX_FLAKE_CHECKS);
        assert_eq!(
            gate.omitted, 9,
            "the rows this window dropped join the ones the host had already left out"
        );
        assert_eq!(gate.remaining(), MAX_FLAKE_CHECKS + 9);
    }

    #[test]
    fn flake_gate_keeps_long_test_identities_connected_to_their_names() {
        let identity = "nested_test_module::".repeat(30);
        let mut selected = check(&identity, FlakeCheckStanding::Outstanding);
        selected.name = "the current test".into();
        let gate = FlakeGateWire {
            required_repetitions: 5,
            checks: vec![selected],
            omitted: 0,
            running: Some(FlakeGateRunWire {
                elapsed_millis: 0,
                queued: false,
                check: Some(format!("root:{identity}")),
                repetition: Some(2),
                profile: None,
                tests_done: 0,
                tests_total: 1,
                failures: 0,
                finish_unix_ms: None,
            }),
        }
        .bounded();
        assert_eq!(gate.running_check_name(), Some("the current test"));
    }

    #[test]
    fn a_tier_this_window_does_not_know_is_still_a_test() {
        assert_eq!(flake_check_kind_label("tests-job"), "Test job");
        assert_eq!(flake_check_kind_label("vm-job"), "VM job");
        assert_eq!(
            flake_check_kind_label("something-new"),
            "Test",
            "an unknown tier must never print its own name at a person"
        );
    }

    #[test]
    fn a_running_test_is_named_from_the_identity_the_run_reports() {
        let gate = FlakeGateWire {
            required_repetitions: 5,
            checks: vec![check(
                "focus_follows_keyboard",
                FlakeCheckStanding::Outstanding,
            )],
            omitted: 0,
            running: Some(FlakeGateRunWire {
                elapsed_millis: 1_000,
                queued: false,
                check: Some("root:focus_follows_keyboard".to_owned()),
                repetition: Some(3),
                profile: Some("narrow-paced".to_owned()),
                tests_done: 1,
                tests_total: 4,
                failures: 0,
                finish_unix_ms: None,
            }),
        };
        assert_eq!(gate.running_check_name(), Some("focus_follows_keyboard"));
    }
}
