//! Trailing Finish section of a plan card, ticked only from host/store records (never
//! agent-editable). Root chats show Flake Gate (when owed), gate, offer press, and landing; child
//! chats show their `gate_mode` gate, report, and coordinator merge.

use crate::ChildGateMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    Waiting,
    Running,
    /// Waiting for the person.
    Attention,
    Done,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinishStep {
    pub label: &'static str,
    pub state: StepState,
    pub note: String,
}

/// What the Flake Gate still asks of the chat's exact revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlakeFact {
    Owed { remaining: usize },
    Running,
    Satisfied,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateFact {
    NotYet,
    Running { finished: Option<(u32, u32)> },
    Accepted,
}

/// What became of the chat's exact current commit once its gate accepted it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OfferFact {
    Nothing,
    Offered { press: String },
    WithManager,
    Landed { commit: String },
}

/// An earlier version of the chat's work that went on without the commit the
/// chat stands on now. It says nothing about that commit's own gate or offer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EarlierFact {
    WithManager,
    Landed { commit: String },
}

/// An offer, merge-manager hold, or landing can only come from a gate-accepted commit, so it
/// implies `GateFact::Accepted` when no host reports the gate; a running gate is always shown
/// running.
pub fn root_gate_shown(gate: GateFact, offer: &OfferFact) -> GateFact {
    match gate {
        GateFact::NotYet if *offer != OfferFact::Nothing => GateFact::Accepted,
        _ => gate,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReportFact {
    Nothing,
    Reviewed,
    Reported {
        commit: String,
        /// The chat's head is still the reported commit.
        current: bool,
    },
    Merged {
        commit: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FinishFacts {
    Root {
        flake_gate: Option<FlakeFact>,
        gate: GateFact,
        offer: OfferFact,
        /// Shown only while this commit has not landed itself.
        earlier: Option<EarlierFact>,
    },
    Child {
        gate_mode: ChildGateMode,
        flake_gate: Option<FlakeFact>,
        gate: GateFact,
        report: ReportFact,
    },
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

fn flake_step(fact: FlakeFact) -> FinishStep {
    let (state, note) = match fact {
        FlakeFact::Owed { remaining: 1 } => {
            (StepState::Waiting, "1 test still owes runs".to_owned())
        }
        FlakeFact::Owed { remaining } => (
            StepState::Waiting,
            format!("{remaining} tests still owe runs"),
        ),
        FlakeFact::Running => (StepState::Running, "repeating the changed tests".to_owned()),
        FlakeFact::Satisfied => (StepState::Done, "no runs owed".to_owned()),
    };
    FinishStep {
        label: "Flake Gate",
        state,
        note,
    }
}

fn gate_step(fact: GateFact) -> FinishStep {
    let (state, note) = match fact {
        GateFact::NotYet => (StepState::Waiting, String::new()),
        GateFact::Running { finished: None } => (StepState::Running, "running".to_owned()),
        GateFact::Running {
            finished: Some((done, total)),
        } => (StepState::Running, format!("{done} of {total} jobs")),
        GateFact::Accepted => (StepState::Done, "accepted this commit".to_owned()),
    };
    FinishStep {
        label: "Gate",
        state,
        note,
    }
}

pub fn steps(facts: &FinishFacts) -> Vec<FinishStep> {
    let mut steps = Vec::new();
    match facts {
        FinishFacts::Root {
            flake_gate,
            gate,
            offer,
            earlier,
        } => {
            steps.extend(flake_gate.map(flake_step));
            steps.push(gate_step(root_gate_shown(*gate, offer)));
            let (state, note) = match offer {
                OfferFact::Nothing => (StepState::Waiting, String::new()),
                OfferFact::Offered { press } => (
                    StepState::Attention,
                    format!("waiting for your press on {press}"),
                ),
                OfferFact::WithManager => (StepState::Done, "with the merge manager".to_owned()),
                OfferFact::Landed { .. } => (StepState::Done, String::new()),
            };
            steps.push(FinishStep {
                label: "Your press",
                state,
                note,
            });
            steps.push(match offer {
                OfferFact::Landed { commit } => FinishStep {
                    label: "Landed",
                    state: StepState::Done,
                    note: format!("as {}", short(commit)),
                },
                _ => FinishStep {
                    label: "Landed",
                    state: StepState::Waiting,
                    note: match earlier {
                        None => String::new(),
                        Some(EarlierFact::WithManager) => {
                            "an earlier version is with the merge manager".to_owned()
                        }
                        Some(EarlierFact::Landed { commit }) => {
                            format!("an earlier version landed as {}", short(commit))
                        }
                    },
                },
            });
        }
        FinishFacts::Child {
            gate_mode,
            flake_gate,
            gate,
            report,
        } => {
            if matches!(report, ReportFact::Reviewed) {
                steps.push(FinishStep {
                    label: "Review completed",
                    state: StepState::Done,
                    note: "nothing to merge".to_owned(),
                });
                return steps;
            }
            if *gate_mode != ChildGateMode::NoGates {
                steps.extend(flake_gate.map(flake_step));
                let mut step = gate_step(*gate);
                if *gate_mode == ChildGateMode::ChildDecides && step.state == StepState::Waiting {
                    step.note = "the chat decides whether it gates".to_owned();
                }
                steps.push(step);
            }
            steps.push(match report {
                ReportFact::Reviewed => unreachable!("handled above"),
                ReportFact::Nothing => FinishStep {
                    label: "Reported",
                    state: StepState::Waiting,
                    note: String::new(),
                },
                ReportFact::Reported {
                    commit,
                    current: false,
                } => FinishStep {
                    label: "Reported",
                    state: StepState::Waiting,
                    note: format!("reported {}, committed more since", short(commit)),
                },
                ReportFact::Reported { commit, .. } | ReportFact::Merged { commit } => FinishStep {
                    label: "Reported",
                    state: StepState::Done,
                    note: short(commit).to_owned(),
                },
            });
            steps.push(FinishStep {
                label: "Merged by coordinator",
                state: if matches!(report, ReportFact::Merged { .. }) {
                    StepState::Done
                } else {
                    StepState::Waiting
                },
                note: String::new(),
            });
        }
    }
    steps
}
