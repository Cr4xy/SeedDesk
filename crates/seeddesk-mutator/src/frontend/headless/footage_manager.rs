//! Synthesizes MergeManagerModel snapshots and events without a live daemon, matching
//! seeddesk-merge-manager's order (integration, validation, landing, conflicts) with deterministic
//! IDs and commits.
//! Also handles approve-dependency card presses via Manager::answer: approvals drop releases until
//! the last lands, while declines hand to repair.

use crate::frontend::manager_operations::ManagerAction;
use seeddesk_workflow::merge_manager_protocol::{
    CanonicalState, DependencyApprovalKind, DependencyApprovalQuestion, DependencyApprovalRelease,
    GitOperationKind, ManagerEvent, ManagerEventKind, ManagerPhase, ManagerSnapshot,
    ProposalRecord, ProposalStatus,
};
use serde::Deserialize;
use std::path::{Path, PathBuf};

const BRANCH: &str = "main";
const QUIET_BEFORE_NOW_MS: u64 = 90_000;
const GATE_MS: u64 = 9 * 60_000;

#[derive(Clone, Debug, Deserialize)]
pub(super) struct ManagerLine {
    did: String,
    #[serde(default)]
    chat: Option<String>,
    #[serde(default)]
    release: Option<HeldRelease>,
    #[serde(default)]
    line: usize,
}

#[derive(Clone, Debug, Deserialize)]
struct HeldRelease {
    kind: DependencyApprovalKind,
    name: String,
    version: String,
    sha256: String,
    reason: String,
    #[serde(default)]
    eligible_date: Option<String>,
    #[serde(default)]
    criteria: Option<String>,
}

impl HeldRelease {
    /// The release as the dependency check reports it: on the candidate's
    /// exception list or audits, so the card offers Approve.
    fn reported(&self) -> DependencyApprovalRelease {
        DependencyApprovalRelease {
            kind: self.kind,
            ecosystem: "crates.io".to_owned(),
            name: self.name.clone(),
            version: self.version.clone(),
            sha256: self.sha256.clone(),
            reason: self.reason.clone(),
            eligible_date: self.eligible_date.clone(),
            listed: true,
            criteria: self.criteria.iter().cloned().collect(),
        }
    }
}

pub(super) struct Manager {
    history: History,
    proposals: Vec<ProposalRecord>,
}

impl Manager {
    pub(super) fn asks(&self) -> bool {
        self.history.question.is_some()
    }

    /// Answers window actions at now_unix_ms with feed events or socket refusals.
    /// Any press other than the dependency card cannot be answered by the recording's manager and
    /// ends the recording.
    pub(super) fn answer(
        &mut self,
        action: &ManagerAction,
        now_unix_ms: u64,
    ) -> Result<Result<Vec<ManagerEvent>, String>, String> {
        let first = self.history.events.len();
        self.history.elapsed_ms = self
            .history
            .elapsed_ms
            .max(now_unix_ms.saturating_sub(self.history.base_unix_ms));
        let answered = match action {
            ManagerAction::ApproveDependency {
                commit_oid,
                kind,
                ecosystem,
                name,
                version,
                sha256,
                ..
            } => self.approve(commit_oid, |release| {
                release.kind == *kind
                    && release.ecosystem == *ecosystem
                    && release.name == *name
                    && release.version == *version
                    && release.sha256 == *sha256
            }),
            ManagerAction::DeclineDependency { commit_oid } => self.decline(commit_oid),
            other => {
                return Err(format!(
                    "the recording's merge manager answers only Approve and Decline on its \
                     dependency card, not {other:?}"
                ))
            }
        };
        let events = self.history.events[first..]
            .iter()
            .cloned()
            .map(|mut event| {
                event.timestamp_unix_ms = self.history.now();
                event
            })
            .collect();
        Ok(answered.map(|()| events))
    }

    fn question(&self, commit_oid: &str) -> Result<DependencyApprovalQuestion, String> {
        let question = self
            .history
            .question
            .clone()
            .ok_or("there is no open dependency approval question")?;
        if question.commit_oid != commit_oid {
            return Err(format!(
                "dependency approval question is for {}, not requested commit {commit_oid}",
                question.commit_oid
            ));
        }
        Ok(question)
    }

    fn approve(
        &mut self,
        commit_oid: &str,
        chosen: impl Fn(&DependencyApprovalRelease) -> bool,
    ) -> Result<(), String> {
        let mut question = self.question(commit_oid)?;
        let Some(index) = question.releases.iter().position(chosen) else {
            return Err("the release is not in the current dependency approval question".into());
        };
        question.releases.remove(index);
        if !question.releases.is_empty() {
            self.history.ask(Some(question));
            return Ok(());
        }
        if question.decline_operation_id.is_some() {
            // The declined landing goes ahead after all.
            self.history.change_phase(ManagerPhase::ReadyToLand {
                integration_oid: commit_oid.to_owned(),
            });
        }
        self.history.ask(None);
        self.history.land(&mut self.proposals);
        Ok(())
    }

    /// The landing is declined: the manager hands it to a repair, whose chat
    /// changes the commit, and the card says so; its releases may still be
    /// approved.
    fn decline(&mut self, commit_oid: &str) -> Result<(), String> {
        let mut question = self.question(commit_oid)?;
        if question.decline_operation_id.is_some() {
            return Ok(());
        }
        let owner = self
            .proposals
            .iter()
            .rev()
            .find(|proposal| matches!(proposal.status, ProposalStatus::Integrated { .. }));
        let operation_id = "f007dec1-0000-4000-8000-000000000001".to_owned();
        let operation = GitOperationKind::DeclinedDependencyLanding;
        self.history.change_phase(ManagerPhase::RepairingInChat {
            operation_id: operation_id.clone(),
            operation,
            proposal_id: owner.map(|proposal| proposal.proposal_id.clone()),
            base_oid: commit_oid.to_owned(),
            incoming_oid: None,
            validation_output_path: None,
            model: owner.map_or(
                seeddesk_workflow::merge_manager_protocol::RepairModel::LegacyUnspecified,
                |proposal| proposal.model,
            ),
            attempt: 0,
            instruction_id: None,
            notice: None,
            repair_chat: None,
            repositories: Vec::new(),
        });
        self.history.record(
            0,
            ManagerEventKind::GitOperationStarted {
                operation_id: operation_id.clone(),
                operation,
                before_oid: commit_oid.to_owned(),
                target_oid: commit_oid.to_owned(),
            },
        );
        question.holding = true;
        question.decline_operation_id = Some(operation_id);
        self.history.ask(Some(question));
        Ok(())
    }
}

pub(super) fn history(
    repository: &Path,
    lines: &[ManagerLine],
    now_unix_ms: u64,
) -> Result<(ManagerSnapshot, Vec<ManagerEvent>, Manager), String> {
    let state = repository
        .join(".git")
        .join(seeddesk_workflow::repository_landings::STATE_SUBDIRECTORY);
    // Told once to learn how long it took, and again ending where it ends.
    let length = replay(lines, &state, 0)?.0.elapsed_ms;
    let (history, proposals) = replay(
        lines,
        &state,
        now_unix_ms.saturating_sub(QUIET_BEFORE_NOW_MS + length),
    )?;
    let mut snapshot = crate::tests_prelude::test_manager_snapshot(history.phase.clone());
    snapshot.repository_root = repository.to_path_buf();
    snapshot.socket_path = state.join("manager.sock");
    snapshot.state_directory = state;
    snapshot.canonical = CanonicalState {
        branch: Some(BRANCH.to_owned()),
        observed_oid: Some(history.canonical.clone()),
        integration_base_oid: Some(history.canonical.clone()),
        clean: true,
        observed_unix_ms: Some(history.now()),
    };
    snapshot.integration.oid = Some(history.integration.clone());
    snapshot.proposals = proposals.clone();
    snapshot.dependency_approval = history.question.clone();
    snapshot.oldest_event_id = history.events.first().map(|event| event.event_id);
    snapshot.newest_event_id = history.events.last().map_or(0, |event| event.event_id);
    let events = history.events.clone();
    Ok((snapshot, events, Manager { history, proposals }))
}

fn replay(
    lines: &[ManagerLine],
    state: &Path,
    base_unix_ms: u64,
) -> Result<(History, Vec<ProposalRecord>), String> {
    let mut history = History::new(state, base_unix_ms);
    history.start();
    let mut proposals: Vec<ProposalRecord> = Vec::new();
    let mut held = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        let chat = || {
            line.chat
                .clone()
                .ok_or_else(|| format!("line {}: `manager {}` names a chat", line.line, line.did))
        };
        match line.did.as_str() {
            "landed" => {
                let mut proposal = history.submit(index, &chat()?);
                history.integrate(&mut proposal);
                history.gate();
                history.finish_gate();
                history.land(std::slice::from_mut(&mut proposal));
                proposals.push(proposal);
            }
            "integrated" => {
                let mut proposal = history.submit(index, &chat()?);
                history.integrate(&mut proposal);
                proposals.push(proposal);
            }
            "conflict" => {
                let mut proposal = history.submit(index, &chat()?);
                history.conflict(&mut proposal);
                proposals.push(proposal);
            }
            "queued" => proposals.push(history.submit(index, &chat()?)),
            "gate" => history.gate(),
            "approve-dependency" => {
                let title = chat()?;
                let release = line.release.as_ref().ok_or_else(|| {
                    format!(
                        "line {}: `manager approve-dependency` names a release",
                        line.line
                    )
                })?;
                if !proposals.iter().any(|proposal| proposal.title == title) {
                    let mut proposal = history.submit(index, &title);
                    history.integrate(&mut proposal);
                    proposals.push(proposal);
                }
                held.push(release.reported());
            }
            other => {
                return Err(format!(
                    "line {}: the manager's history knows no `{other}`",
                    line.line
                ))
            }
        }
    }
    if !held.is_empty() {
        history.gate();
        history.finish_gate();
        let integration_oid = history.integration.clone();
        history.change_phase(ManagerPhase::ReadyToLand {
            integration_oid: integration_oid.clone(),
        });
        history.ask(Some(DependencyApprovalQuestion {
            commit_oid: integration_oid,
            repositories: Vec::new(),
            holding: true,
            releases: held,
            refusals: Vec::new(),
            decline_operation_id: None,
        }));
    } else if !matches!(history.phase, ManagerPhase::Validating { .. }) {
        history.change_phase(ManagerPhase::Idle);
    }
    Ok((history, proposals))
}

struct History {
    events: Vec<ManagerEvent>,
    state: PathBuf,
    base_unix_ms: u64,
    elapsed_ms: u64,
    phase: ManagerPhase,
    canonical: String,
    integration: String,
    integrated: Vec<String>,
    commits: u64,
    question: Option<DependencyApprovalQuestion>,
}

impl History {
    fn new(state: &Path, base_unix_ms: u64) -> Self {
        let mut history = Self {
            events: Vec::new(),
            state: state.to_path_buf(),
            base_unix_ms,
            elapsed_ms: 0,
            phase: ManagerPhase::Starting,
            canonical: String::new(),
            integration: String::new(),
            integrated: Vec::new(),
            commits: 0,
            question: None,
        };
        history.canonical = history.commit();
        history.integration = history.canonical.clone();
        history
    }

    /// The next commit of the fixed sequence: 40 hexadecimal digits that
    /// read as a commit's do and are the same in every recording.
    fn commit(&mut self) -> String {
        self.commits += 1;
        let mut state = 0x5eed_de5c_f007_a9e5_u64.wrapping_add(self.commits);
        (0..3)
            .map(|_| {
                // splitmix64
                state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
                let mut mixed = state;
                mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                format!("{:016x}", mixed ^ (mixed >> 31))
            })
            .collect::<String>()[..40]
            .to_owned()
    }

    fn now(&self) -> u64 {
        self.base_unix_ms + self.elapsed_ms
    }

    fn record(&mut self, after_ms: u64, kind: ManagerEventKind) {
        self.elapsed_ms += after_ms;
        self.events.push(ManagerEvent {
            event_id: self.events.len() as u64 + 1,
            timestamp_unix_ms: self.now(),
            kind,
        });
    }

    fn change_phase(&mut self, to: ManagerPhase) {
        if self.phase == to {
            return;
        }
        let from = std::mem::replace(&mut self.phase, to.clone());
        self.record(
            1_000,
            ManagerEventKind::PhaseChanged {
                from: Box::new(from),
                to: Box::new(to),
            },
        );
    }

    fn ask(&mut self, question: Option<DependencyApprovalQuestion>) {
        if self.question == question {
            return;
        }
        self.question = question.clone();
        self.record(
            0,
            ManagerEventKind::DependencyApprovalChanged {
                question: question.map(Box::new),
            },
        );
    }

    fn start(&mut self) {
        self.record(0, ManagerEventKind::Started);
        self.change_phase(ManagerPhase::InspectingCanonical);
        let oid = self.canonical.clone();
        self.observe_canonical(oid);
        self.change_phase(ManagerPhase::Idle);
    }

    fn observe_canonical(&mut self, oid: String) {
        self.record(
            1_000,
            ManagerEventKind::CanonicalObserved {
                branch: BRANCH.to_owned(),
                oid,
                clean: true,
            },
        );
    }

    fn submit(&mut self, index: usize, title: &str) -> ProposalRecord {
        let number = index as u64 + 1;
        let proposal_id = format!("f007a11c-0000-4000-8000-{number:012x}");
        let identity = format!("{:032x}", 0xa4c1_7e00_0000_u64 + number);
        let commit_oid = self.commit();
        let mut proposal = crate::tests_prelude::test_proposal(
            &format!("mutator/{identity}/chat-{number}"),
            ProposalStatus::Queued,
        );
        proposal.proposal_id = proposal_id.clone();
        proposal.title = title.to_owned();
        proposal.worktree = PathBuf::from(format!("/worktrees/chat-{number}-{identity}"));
        proposal.base_oid = self.canonical.clone();
        proposal.commit_oid = commit_oid.clone();
        self.record(
            4 * 60_000,
            ManagerEventKind::ProposalSubmitted {
                proposal_id: proposal_id.clone(),
                commit_oid,
            },
        );
        proposal.submitted_unix_ms = self.now();
        self.record(
            20_000,
            ManagerEventKind::ProposalStatusChanged {
                proposal_id,
                status: ProposalStatus::Queued,
            },
        );
        proposal.approved_unix_ms = Some(self.now());
        proposal
    }

    fn begin_merge(&mut self, proposal: &mut ProposalRecord) {
        let proposal_id = proposal.proposal_id.clone();
        self.change_phase(ManagerPhase::PreparingProposal {
            proposal_id: proposal_id.clone(),
        });
        proposal.status = ProposalStatus::Integrating;
        self.record(
            1_000,
            ManagerEventKind::ProposalStatusChanged {
                proposal_id: proposal_id.clone(),
                status: ProposalStatus::Integrating,
            },
        );
        self.change_phase(ManagerPhase::MergingProposal {
            proposal_id,
            into_oid: self.integration.clone(),
        });
    }

    fn integrate(&mut self, proposal: &mut ProposalRecord) {
        self.begin_merge(proposal);
        self.integration = self.commit();
        let status = ProposalStatus::Integrated {
            integration_oid: self.integration.clone(),
        };
        proposal.status = status.clone();
        self.integrated.push(proposal.proposal_id.clone());
        self.record(
            3_000,
            ManagerEventKind::ProposalStatusChanged {
                proposal_id: proposal.proposal_id.clone(),
                status,
            },
        );
    }

    fn conflict(&mut self, proposal: &mut ProposalRecord) {
        self.begin_merge(proposal);
        let status = ProposalStatus::Conflict {
            operation_id: format!("conflict-{}", proposal.proposal_id),
            integration_oid: self.integration.clone(),
            notice: None,
            repositories: Vec::new(),
        };
        proposal.status = status.clone();
        self.change_phase(ManagerPhase::Idle);
        let proposal_id = proposal.proposal_id.clone();
        self.record(
            0,
            ManagerEventKind::ProposalStatusChanged {
                proposal_id: proposal_id.clone(),
                status,
            },
        );
        self.record(
            0,
            ManagerEventKind::Diagnostic {
                message: format!(
                    "Proposal {proposal_id} conflicted and was returned to its originating chat; \
                     the integration queue remains available"
                ),
            },
        );
    }

    fn gate(&mut self) {
        let oid = self.integration.clone();
        let output_path = self.state.join("validation").join(format!("{oid}-1.log"));
        self.change_phase(ManagerPhase::Validating {
            oid: oid.clone(),
            attempt: 1,
            started_unix_ms: self.now() + 1_000,
            output_path: output_path.clone(),
            failures_since_merge: 0,
        });
        self.record(
            0,
            ManagerEventKind::ValidationStarted {
                oid,
                attempt: 1,
                output_path,
            },
        );
    }

    fn finish_gate(&mut self) {
        let ManagerPhase::Validating {
            oid, output_path, ..
        } = &self.phase
        else {
            return;
        };
        let (oid, output_path) = (oid.clone(), output_path.clone());
        self.record(
            GATE_MS,
            ManagerEventKind::ValidationFinished {
                oid,
                success: true,
                output_path,
            },
        );
    }

    fn land(&mut self, proposals: &mut [ProposalRecord]) {
        let integration = self.integration.clone();
        self.change_phase(ManagerPhase::Landing {
            expected_canonical_oid: self.canonical.clone(),
            integration_oid: integration.clone(),
        });
        self.canonical = integration;
        let status = ProposalStatus::Landed {
            canonical_oid: self.canonical.clone(),
        };
        for proposal_id in std::mem::take(&mut self.integrated) {
            if let Some(proposal) = proposals
                .iter_mut()
                .find(|proposal| proposal.proposal_id == proposal_id)
            {
                proposal.status = status.clone();
            }
            self.record(
                2_000,
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id,
                    status: status.clone(),
                },
            );
        }
        let oid = self.canonical.clone();
        self.record(0, ManagerEventKind::Landed { oid: oid.clone() });
        self.change_phase(ManagerPhase::PublishingCanonical { oid: oid.clone() });
        self.record(0, ManagerEventKind::PublicationStarted { oid: oid.clone() });
        self.record(
            15_000,
            ManagerEventKind::PublicationFinished { oid: oid.clone() },
        );
        self.change_phase(ManagerPhase::Idle);
        self.observe_canonical(oid);
    }
}
