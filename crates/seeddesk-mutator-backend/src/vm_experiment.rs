//! Portable diagnostic experiments. Documents contain selectors, never live handles.

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::vm_bridge::{parse_tool_call, VmProfile, VmToolRequest};

pub const MAX_EXPERIMENT_BYTES: usize = 64 * 1024;
pub const MAX_EXPERIMENT_STEPS: usize = 32;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureSpec {
    pub duration_ms: u64,
    pub sample_ms: u64,
    #[serde(default)]
    pub frames: bool,
    #[serde(default)]
    pub output: u32,
}

impl CaptureSpec {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (2_000..=30_000).contains(&self.duration_ms),
            "capture duration must be between 2 and 30 seconds"
        );
        ensure!(
            (500..=2_000).contains(&self.sample_ms),
            "capture sampling must be between 0.5 and 2 seconds"
        );
        ensure!(
            self.output <= crate::vm_bridge::MAX_DISPLAY_INDEX,
            "capture output is outside its bound"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExperimentStep {
    /// An existing VM tool, or click_selector with inventory-mode wait_for_ui arguments.
    pub tool: String,
    pub arguments: Value,
    #[serde(default)]
    pub checks: Vec<OutcomeCheck>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OutcomeCheck {
    /// RFC 6901 pointer into the tool's structured data. Missing differs from null.
    pub pointer: String,
    pub equals: Value,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Experiment {
    pub schema: u32,
    pub name: String,
    pub profile: VmProfile,
    pub capture: CaptureSpec,
    /// Re-established on a fresh disposable overlay for every replay.
    pub setup: Vec<ExperimentStep>,
    pub actions: Vec<ExperimentStep>,
    /// Read-only state waits and explicit assertions, after the actions.
    pub outcomes: Vec<ExperimentStep>,
}

pub fn exact_revision(oid: &str) -> Result<()> {
    ensure!(
        oid.len() == 40
            && oid
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "select an exact 40-character lowercase commit identity"
    );
    Ok(())
}

impl ExperimentStep {
    pub fn request(&self) -> Result<VmToolRequest> {
        ensure!(
            self.arguments.is_object(),
            "experiment arguments must be an object"
        );
        // Unknown fields must not smuggle a handle or silently lose a fixture requirement.
        let tool = if self.tool == "click_selector" {
            "wait_for_ui"
        } else {
            &self.tool
        };
        ensure!(
            !matches!(
                tool,
                "run_experiment" | "export_experiment" | "compare_experiments"
            ),
            "experiments cannot nest other experiments"
        );
        let definition = crate::vm_bridge::VM_TOOLS
            .iter()
            .find(|entry| entry.name == tool)
            .context("unknown experiment tool")?;
        let schema = (definition.schema)();
        for key in self.arguments.as_object().expect("checked object").keys() {
            ensure!(
                schema["properties"].get(key).is_some(),
                "unknown experiment argument {key}"
            );
            ensure!(
                !matches!(key.as_str(), "handle" | "window_handle" | "launch_handle"),
                "saved experiments must rebind selectors in the current guest"
            );
        }
        let request = parse_tool_call(tool, &self.arguments)?;
        ensure!(
            matches!(
                request,
                VmToolRequest::LaunchApp { .. }
                    | VmToolRequest::CloseApp { .. }
                    | VmToolRequest::MoveMouse { .. }
                    | VmToolRequest::MoveMouseBy { .. }
                    | VmToolRequest::Click { .. }
                    | VmToolRequest::Scroll { .. }
                    | VmToolRequest::TypeText { .. }
                    | VmToolRequest::PressKey { .. }
                    | VmToolRequest::KeyChord { .. }
                    | VmToolRequest::KeyboardSequence { .. }
                    | VmToolRequest::PointerButton { .. }
                    | VmToolRequest::Touch { .. }
                    | VmToolRequest::TouchpadGesture { .. }
                    | VmToolRequest::FixtureUpload { .. }
                    | VmToolRequest::FixtureDownload { .. }
                    | VmToolRequest::ClipboardWrite { .. }
                    | VmToolRequest::ObserveWindows
                    | VmToolRequest::InventoryUi
                    | VmToolRequest::WaitForObservation { .. }
                    | VmToolRequest::WaitForUi { x: None, .. }
            ),
            "this tool cannot be saved in an experiment"
        );
        if self.tool == "click_selector" {
            ensure!(
                matches!(
                    request,
                    VmToolRequest::WaitForUi {
                        condition: crate::vm_bridge::VmUiCondition::Present,
                        ..
                    }
                ),
                "click_selector requires a present inventory selector"
            );
        }
        if let VmToolRequest::WaitForUi { timeout_ms, .. }
        | VmToolRequest::WaitForObservation { timeout_ms, .. } = request
        {
            ensure!(
                timeout_ms <= 10_000,
                "experiment state waits are limited to 10 seconds"
            );
        }
        ensure!(
            self.checks.len() <= 8,
            "too many checks on one experiment step"
        );
        for check in &self.checks {
            ensure!(
                check.pointer.starts_with('/') && check.pointer.len() <= 256,
                "checks require a bounded JSON pointer"
            );
            ensure!(
                !check.pointer.split('/').any(|part| matches!(
                    part,
                    "handle"
                        | "window_handle"
                        | "launch_handle"
                        | "incarnation"
                        | "session_id"
                        | "epoch"
                )),
                "saved checks must not depend on incarnation-scoped identities"
            );
        }
        Ok(request)
    }

    pub fn check(&self, data: &Value) -> bool {
        self.checks
            .iter()
            .all(|check| data.pointer(&check.pointer) == Some(&check.equals))
    }
}

impl Experiment {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            serde_json::to_vec(self)?.len() <= MAX_EXPERIMENT_BYTES,
            "saved experiment exceeds 64 KiB"
        );
        ensure!(self.schema == 1, "unsupported saved experiment schema");
        ensure!(
            !self.name.is_empty()
                && self.name.len() <= 64
                && self
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "experiment name must use lowercase letters, digits and hyphens"
        );
        ensure!(
            self.name.as_bytes()[0].is_ascii_lowercase()
                && !self.name.ends_with('-')
                && !self.name.contains("--"),
            "experiment name must be a valid scenario identity"
        );
        self.capture.validate()?;
        ensure!(
            !self.actions.is_empty() && !self.outcomes.is_empty(),
            "an experiment needs actions and explicit outcomes"
        );
        ensure!(
            self.setup.len() + self.actions.len() + self.outcomes.len() <= MAX_EXPERIMENT_STEPS,
            "an experiment has at most 32 steps including setup and outcomes"
        );
        for step in self.setup.iter().chain(&self.actions).chain(&self.outcomes) {
            step.request()?;
        }
        ensure!(
            self.actions.iter().any(|s| s.tool == "click_selector"
                || s.request().is_ok_and(|r| r.triggers_screen_recording())),
            "an experiment must perform an interaction"
        );
        for step in &self.outcomes {
            ensure!(
                step.tool != "click_selector",
                "outcomes must observe state without clicking a selector"
            );
            ensure!(
                !step.checks.is_empty(),
                "each outcome needs an explicit check"
            );
            ensure!(
                matches!(
                    step.request()?,
                    VmToolRequest::ObserveWindows
                        | VmToolRequest::InventoryUi
                        | VmToolRequest::WaitForObservation { .. }
                        | VmToolRequest::WaitForUi { x: None, .. }
                        | VmToolRequest::FixtureDownload { .. }
                ),
                "outcomes must observe state"
            );
        }
        Ok(())
    }

    pub fn identity(&self) -> Result<String> {
        self.validate()?;
        Ok(seeddesk_core::digest::hex(Sha256::digest(
            serde_json::to_vec(self)?,
        )))
    }

    pub fn export(&self) -> Result<Value> {
        Ok(json!({
            "schema": 1, "diagnostic_only": true, "experiment_id": self.identity()?,
            "document": self,
            "regression": {"adapter": "vm_acceptance.experiments.experiment_case", "case_id": self.name,
                "registration": "Register experiment_case(document, driver) in the existing VmScenarioGraph; the driver calls the granted Mutator portal. Review the fixture prerequisites and checks before registering. Export does not add or accept a case."}
        }))
    }
}

/// Compact, portable comparison evidence; never an acceptance receipt.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonEvidence {
    pub schema: u32,
    pub diagnostic_only: bool,
    pub experiment_id: String,
    pub revision_oid: String,
    pub machine: Value,
    pub fresh_overlay: bool,
    pub checks_passed: bool,
    pub coverage: Value,
    pub aggregate: Value,
}

pub fn compare(
    base: &ComparisonEvidence,
    candidate: &ComparisonEvidence,
    base_revision: &str,
    candidate_revision: &str,
) -> Result<Value> {
    exact_revision(base_revision)?;
    exact_revision(candidate_revision)?;
    for evidence in [base, candidate] {
        ensure!(
            serde_json::to_vec(evidence)?.len() <= 32 * 1024
                && evidence.schema == 1
                && evidence.diagnostic_only,
            "comparison evidence is unsupported or too large"
        );
        ensure!(
            evidence.fresh_overlay && evidence.checks_passed,
            "comparison requires successful outcome checks on fresh fixtures"
        );
    }
    ensure!(
        base.revision_oid == base_revision && candidate.revision_oid == candidate_revision,
        "comparison revisions differ from the explicit selection"
    );
    ensure!(
        base.experiment_id == candidate.experiment_id && base.machine == candidate.machine,
        "experiments or machine profiles differ; these runs are not comparable"
    );
    ensure!(base.coverage == candidate.coverage && base.coverage["usable"] == true, "measurement coverage differs or is incomplete; repeat with a longer capture or lower collection load");
    Ok(
        json!({"diagnostic_only":true,"comparable":true,"base":base,"candidate":candidate,
        "interpretation":"compare the reported aggregates and covered durations; one diagnostic pair does not establish statistical significance or acceptance"}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn document() -> Experiment {
        serde_json::from_value(json!({"schema":1,"name":"menu-roundtrip","profile":"normal",
            "capture":{"duration_ms":10000,"sample_ms":500},"setup":[],
            "actions":[{"tool":"press_key","arguments":{"key":"escape"}}],
            "outcomes":[{"tool":"wait_for_observation","arguments":{"condition":"stable","stable_ms":200,"timeout_ms":1000},"checks":[{"pointer":"/matched","equals":true}]}]})).unwrap()
    }

    #[test]
    fn checked_in_example_has_reproducible_setup_and_a_specific_outcome() {
        let example: Experiment =
            serde_json::from_str(include_str!("fixtures/notepad-close-experiment.json")).unwrap();
        example.validate().unwrap();
        assert_eq!(
            serde_json::to_value(&example).unwrap(),
            serde_json::from_str::<Value>(include_str!("fixtures/notepad-close-experiment.json"))
                .unwrap(),
            "the saved example must already have the exported canonical defaults"
        );
        assert_eq!(example.outcomes[0].arguments["condition"], "unmapped");
        assert_eq!(example.outcomes[0].arguments["application_id"], "notepad");
    }

    #[test]
    fn experiment_round_trip_preserves_fixtures_actions_and_outcomes() {
        let original = document();
        original.validate().unwrap();
        let export = original.export().unwrap();
        let restored: Experiment = serde_json::from_value(export["document"].clone()).unwrap();
        assert_eq!(restored, original);
        assert_eq!(restored.identity().unwrap(), original.identity().unwrap());
        assert!(restored.outcomes[0].check(&json!({"matched":true})));
        assert!(!restored.outcomes[0].check(&json!({"matched":false})));
        assert!(!restored.outcomes[0].check(&json!({})));
    }

    #[test]
    fn experiment_rejects_handles_unknown_fields_unbounded_work_and_missing_oracles() {
        let mut document = document();
        document.actions[0] = ExperimentStep {
            tool: "click_ui".into(),
            arguments: json!({"handle":"ui:1:2:session:digest"}),
            checks: vec![],
        };
        assert!(document.validate().is_err());
        document.actions[0] = ExperimentStep {
            tool: "press_key".into(),
            arguments: json!({"key":"escape","ignored":"fixture"}),
            checks: vec![],
        };
        assert!(document.validate().is_err());
        document.actions[0].arguments = json!({"key":"escape"});
        document.capture.duration_ms = 30001;
        assert!(document.validate().is_err());
        document.capture.duration_ms = 30000;
        document.outcomes[0].checks.clear();
        assert!(document.validate().is_err());
    }

    #[test]
    fn semantic_selector_is_saved_as_predicates_and_not_a_handle() {
        let step = ExperimentStep {
            tool: "click_selector".into(),
            arguments: json!({"application_id":"notepad","role":"button","label":"Save","condition":"present","timeout_ms":1000}),
            checks: vec![],
        };
        assert!(matches!(
            step.request().unwrap(),
            VmToolRequest::WaitForUi { .. }
        ));
        let mut changed = step;
        changed.arguments["x"] = json!(3);
        changed.arguments["y"] = json!(4);
        assert!(changed.request().is_err());
    }

    #[test]
    fn outcome_selectors_observe_without_injecting_input() {
        let mut document = document();
        document.outcomes[0] = ExperimentStep {
            tool: "click_selector".into(),
            arguments: json!({"application_id":"notepad","role":"button","label":"Save","condition":"present","timeout_ms":1000}),
            checks: vec![OutcomeCheck {
                pointer: "/matched".into(),
                equals: json!(true),
            }],
        };
        // The initial selector lookup is read-only, but replay would also click.
        assert!(document.validate().is_err());
        document.outcomes[0].tool = "wait_for_ui".into();
        document.validate().unwrap();
    }

    #[test]
    fn comparison_requires_explicit_revisions_identical_fixtures_profiles_and_coverage() {
        let base_oid = "a".repeat(40);
        let candidate_oid = "b".repeat(40);
        let base = ComparisonEvidence {
            schema: 1,
            diagnostic_only: true,
            experiment_id: document().identity().unwrap(),
            revision_oid: base_oid.clone(),
            machine: json!({"cpus":2}),
            fresh_overlay: true,
            checks_passed: true,
            coverage: json!({"usable":true,"included_intervals":8}),
            aggregate: json!({}),
        };
        let mut candidate = base.clone();
        candidate.revision_oid = candidate_oid.clone();
        assert!(compare(&base, &candidate, &base_oid, &candidate_oid).is_ok());
        assert!(compare(&base, &candidate, &candidate_oid, &base_oid).is_err());
        candidate.machine = json!({"cpus":4});
        assert!(compare(&base, &candidate, &base_oid, &candidate_oid).is_err());
        candidate.machine = base.machine.clone();
        candidate.checks_passed = false;
        assert!(compare(&base, &candidate, &base_oid, &candidate_oid).is_err());
    }
}
