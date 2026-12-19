//! What a chat's committed range is offered once a gate accepts it.
//!
//! The Mutator decides that from two answers it already computes for every
//! chat: the workspace assessment's [`HotReloadEligibility`], which is where
//! the chat-range rule and the stable-boundary walk speak, and the preview
//! path rule's [`PreviewScope`]. This is their one projection into the words
//! an agent reads — `make gate-info`, the closing lines of an accepted gate
//! and `inspect_gate` — so a chat can tell the person exactly what they will
//! be offered, and which paths decided it, instead of guessing at the rule.
//! Nothing here decides anything: [`super::candidate_action_for_state`] stays
//! the one place the control itself is chosen, from the same eligibility.

use crate::gate::artifacts::types::BuildReceipt;
use crate::{chat_preview_scope_of, HotReloadEligibility, WorkspaceAssessment};
use crate::{inspect_build_readiness, BaseAdvance, BuildReadiness, ChatWorkspace};
use anyhow::Result;
use seeddesk_core::repository_apps::PreviewScope;
use serde_json::{json, Value};

/// How many paths the plain-language form names before it counts the rest.
/// The JSON form names every one.
const NAMED_PATHS: usize = 40;

/// How many entries of each list `inspect_gate`'s bounded summary keeps.
const COMPACT_ITEMS: usize = 8;

/// What the person is offered for a range once a gate accepts its exact
/// commit, with what decided it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RangeOffer {
    NoWorktree,
    NoChanges,
    CommitRequired {
        worktrees: Vec<String>,
    },
    Try {
        preview: PreviewScope,
    },
    TryUnavailable {
        reason: String,
    },
    /// A previewable range this session cannot preview, because its desktop
    /// handshake is not the running one. `merging` names the base branch the
    /// chat still needs to merge, or is `None` when the chat already has its
    /// base and only a restart can.
    TryDisabled {
        candidate: (u32, u32),
        running: (u32, u32),
        merging: Option<String>,
    },
    /// **Merge documentation**: every changed path is Markdown.
    MergeDocumentation,
    /// Wire word stays "merge_unreviewed" for host/gate tool compatibility.
    MergeUnreviewed {
        stable_paths: Vec<String>,
        source_refusal: Option<String>,
    },
    /// Neither a preview nor a merge: the worktree path is shown for a
    /// person to integrate by hand.
    ManualIntegration {
        reasons: Vec<String>,
    },
    Undetermined {
        reason: String,
    },
}

impl RangeOffer {
    /// The offer for `assessment`. `preview` is the preview path rule's
    /// answer for the same range, asked only where it decides the offer.
    pub fn of(
        assessment: &WorkspaceAssessment,
        base_branch: &str,
        preview: impl FnOnce() -> Result<PreviewScope>,
    ) -> Self {
        match &assessment.eligibility {
            HotReloadEligibility::NoWorktree => Self::NoWorktree,
            HotReloadEligibility::NoChanges => Self::NoChanges,
            HotReloadEligibility::CommitRequired => {
                let mut worktrees = Vec::new();
                if assessment.dirty {
                    worktrees.push(crate::SEEDDESK_REPOSITORY_NAME.to_owned());
                }
                worktrees.extend(
                    assessment
                        .app_work
                        .iter()
                        .filter(|work| work.uncommitted)
                        .map(|work| work.repository.clone()),
                );
                Self::CommitRequired { worktrees }
            }
            HotReloadEligibility::DocumentationOnly => Self::MergeDocumentation,
            HotReloadEligibility::HotReloadable => match preview() {
                Ok(PreviewScope::Documentation) => Self::MergeDocumentation,
                Ok(preview) => Self::Try { preview },
                Err(error) => Self::Undetermined {
                    reason: format!("classify this chat's preview: {error:#}"),
                },
            },
            HotReloadEligibility::PreviewUnavailable { reason } => Self::TryUnavailable {
                reason: reason.clone(),
            },
            HotReloadEligibility::PreviewIncompatible { candidate, running } => Self::TryDisabled {
                candidate: (candidate.api_version, candidate.state_schema),
                running: (running.api_version, running.state_schema),
                merging: (assessment.base_advance != BaseAdvance::Commits(0))
                    .then(|| base_branch.to_owned()),
            },
            HotReloadEligibility::MergeWithoutPreview {
                stable_paths,
                source_refusal,
            } => Self::MergeUnreviewed {
                stable_paths: stable_paths.clone(),
                source_refusal: source_refusal.clone(),
            },
            HotReloadEligibility::ManualRequired { reasons } => Self::ManualIntegration {
                reasons: reasons.clone(),
            },
            HotReloadEligibility::InspectionFailed(reason) => Self::Undetermined {
                reason: reason.clone(),
            },
        }
    }

    pub const fn word(&self) -> &'static str {
        match self {
            Self::NoWorktree => "no_worktree",
            Self::NoChanges => "no_changes",
            Self::CommitRequired { .. } => "commit_required",
            Self::Try { .. } => "try",
            Self::TryDisabled { .. } | Self::TryUnavailable { .. } => "try_disabled",
            Self::MergeDocumentation => "merge_documentation",
            Self::MergeUnreviewed { .. } => "merge_unreviewed",
            Self::ManualIntegration { .. } => "manual_integration",
            Self::Undetermined { .. } => "undetermined",
        }
    }

    /// Whether an accepted gate makes this offer a control: every offer but
    /// the ones that hold nothing to accept.
    const fn awaits_acceptance(&self) -> bool {
        matches!(
            self,
            Self::Try { .. }
                | Self::TryDisabled { .. }
                | Self::TryUnavailable { .. }
                | Self::MergeDocumentation
                | Self::MergeUnreviewed { .. }
        )
    }

    pub fn summary(&self) -> String {
        match self {
            Self::NoWorktree => "Nothing: this chat has no SeedDesk worktree yet.".to_owned(),
            Self::NoChanges => "Nothing: this range changes nothing.".to_owned(),
            Self::CommitRequired { worktrees } => format!(
                "Nothing until every change is committed: uncommitted changes are in {}.",
                worktrees.join(", ")
            ),
            Self::Try {
                preview:
                    PreviewScope::Registry {
                        application_ids,
                        theme_references,
                    },
            } if !theme_references.is_empty() => format!(
                "Try this version, previewing {} theme{}{}.",
                theme_references.len(),
                if theme_references.len() == 1 { "" } else { "s" },
                if application_ids.is_empty() {
                    String::new()
                } else {
                    format!(
                        " and {} app{}",
                        application_ids.len(),
                        if application_ids.len() == 1 { "" } else { "s" }
                    )
                }
            ),
            Self::Try {
                preview:
                    PreviewScope::Registry {
                        application_ids, ..
                    },
            } => format!(
                "Try this version, previewing {} {} by replacing {} registry {}.",
                if application_ids.len() == 1 {
                    "the application"
                } else {
                    "the applications"
                },
                application_ids.join(", "),
                if application_ids.len() == 1 {
                    "its"
                } else {
                    "their"
                },
                if application_ids.len() == 1 {
                    "entry"
                } else {
                    "entries"
                },
            ),
            Self::Try { .. } => {
                "Try this version, previewing one complete desktop generation.".to_owned()
            }
            Self::TryUnavailable { reason } => {
                format!("Try this version is disabled in this session: {reason}")
            }
            Self::TryDisabled {
                candidate, running, ..
            } if candidate == running =>
                "Try this version is disabled: the compiled desktop contracts differ despite matching API and state-schema versions. Hold Shift for Merge untested, then use Restart SeedDesk after it lands.".to_owned(),
            Self::TryDisabled { candidate, running, .. } => format!(
                "Try this version, but disabled in this session: this revision's desktop handshake \
                 (desktop API {}, state schema {}) is not the running SeedDesk's (desktop API {}, \
                 state schema {}).",
                candidate.0, candidate.1, running.0, running.1
            ),
            Self::MergeDocumentation => {
                "Merge documentation: every changed path is Markdown, so nothing is previewed."
                    .to_owned()
            }
            Self::MergeUnreviewed {
                source_refusal: Some(reason),
                ..
            } => format!(
                "Merge untested, never Try this version: the running Mutator's stable-boundary \
                 walk cannot read this revision ({reason})."
            ),
            Self::MergeUnreviewed { stable_paths, .. } => format!(
                "Merge untested, never Try this version: {} this range changed {} what the \
                 broker, the privileged controller, the merge-manager daemon or the host spawner \
                 is built from, and a preview leaves those running.",
                counted(stable_paths.len(), "path", "paths"),
                if stable_paths.len() == 1 { "is" } else { "are" },
            ),
            Self::ManualIntegration { .. } => {
                "Manual integration: neither a preview nor a merge; the Mutator shows this \
                 worktree's path for a person to integrate."
                    .to_owned()
            }
            Self::Undetermined { reason } => {
                format!("Nothing yet: the Mutator could not inspect this range ({reason}).")
            }
        }
    }

    pub fn details(&self) -> Vec<String> {
        let mut lines = Vec::new();
        match self {
            Self::Try { preview } => {
                lines.push(
                    "Nothing the broker, the privileged controller, the merge-manager daemon or \
                     the host spawner is built from changed in this range."
                        .to_owned(),
                );
                if preview.is_registry() {
                    lines.push(
                        "A running instance keeps its executable; the next launch starts the new \
                         one."
                            .to_owned(),
                    );
                }
            }
            Self::TryUnavailable { reason } => {
                lines.push(reason.clone());
                lines.push("Holding Shift on the disabled control turns it into Merge untested for the exact accepted commit.".to_owned());
            }
            Self::TryDisabled { merging, .. } => {
                lines.push(match merging {
                    Some(base) => format!(
                        "This chat is behind {base}. After Mutator merges the base, read HEAD \
                         and inspect_gate. If the current clean commit has no acceptance and no \
                         gate is running, run make check now. A pass for the earlier commit does \
                         not accept the merged commit."
                    ),
                    None => "This chat already has its base, so a preview needs Restart SeedDesk \
                             in the Mutator title bar."
                        .to_owned(),
                });
                lines.push(
                    "Holding Shift on the disabled control turns it into Merge untested for the \
                     exact accepted commit."
                        .to_owned(),
                );
            }
            Self::MergeUnreviewed {
                stable_paths,
                source_refusal,
            } => {
                lines.extend(named(stable_paths));
                if source_refusal.is_some() {
                    lines.push(
                        "A revision the walk cannot read costs its preview, never its merge."
                            .to_owned(),
                    );
                }
                lines.push(
                    "Once merged, the change takes effect only after Restart SeedDesk in the \
                     Mutator title bar."
                        .to_owned(),
                );
            }
            Self::ManualIntegration { reasons } => lines.extend(named(reasons)),
            Self::NoWorktree
            | Self::NoChanges
            | Self::CommitRequired { .. }
            | Self::MergeDocumentation
            | Self::Undetermined { .. } => {}
        }
        lines
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfferReport {
    pub head_oid: String,
    /// What the range is measured against: the newest commit the chat shares
    /// with its base branch.
    pub base_oid: String,
    pub offer: RangeOffer,
    /// Whether the broker's durable proof stands for exactly this range's
    /// commits; `None` where the question does not arise, as in the gate
    /// that is deciding it.
    pub accepted: Option<bool>,
}

impl OfferReport {
    pub fn of(
        workspace: &ChatWorkspace,
        assessment: &WorkspaceAssessment,
        preview: Option<&PreviewScope>,
        accepted: Option<bool>,
    ) -> Self {
        let mut checked = assessment.clone();
        if accepted == Some(true) {
            if let Some(reason) = super::repository_preview_offer_refusal(workspace, &checked) {
                checked.eligibility = HotReloadEligibility::PreviewUnavailable { reason };
            }
        }
        let offer = RangeOffer::of(&checked, &workspace.base_branch, || match preview {
            Some(preview) => Ok(preview.clone()),
            None => chat_preview_scope_of(workspace, assessment),
        });
        Self {
            head_oid: assessment.head_oid.clone(),
            base_oid: assessment.proposal_base_oid.clone(),
            offer,
            accepted,
        }
    }

    pub fn inspect(workspace: &ChatWorkspace, attestation: Option<&BuildReceipt>) -> Self {
        match workspace.inspect() {
            Ok(assessment) => {
                let accepted = (!assessment.head_oid.is_empty()).then(|| {
                    inspect_build_readiness(workspace, &assessment.head_oid, attestation)
                        == BuildReadiness::Ready
                });
                Self::of(workspace, &assessment, None, accepted)
            }
            Err(error) => Self {
                head_oid: String::new(),
                base_oid: String::new(),
                offer: RangeOffer::Undetermined {
                    reason: format!("inspect this chat's worktree: {error:#}"),
                },
                accepted: None,
            },
        }
    }

    fn range(&self) -> Option<String> {
        (!self.head_oid.is_empty()).then(|| {
            format!(
                "{}..{}",
                short_oid(&self.base_oid),
                short_oid(&self.head_oid)
            )
        })
    }

    fn acceptance_line(&self) -> Option<&'static str> {
        if !self.offer.awaits_acceptance() {
            return None;
        }
        Some(match self.accepted? {
            true => {
                "Accepted: yes. The authoritative gate accepted exactly this, so the control \
                 shows once the agent is idle and no park is waiting."
            }
            false => {
                "Accepted: no. The control appears only once make check accepts this exact \
                 commit."
            }
        })
    }

    /// The offer as `make gate-info` prints it.
    pub fn human(&self) -> String {
        let mut text = String::from("Offer\n");
        if let Some(range) = self.range() {
            text.push_str(&format!("Range: {range}\n"));
        }
        text.push_str(&format!(
            "Offered once accepted: {}\n",
            self.offer.summary()
        ));
        for line in self.offer.details() {
            text.push_str(&format!("  {line}\n"));
        }
        if let Some(line) = self.acceptance_line() {
            text.push_str(line);
            text.push('\n');
        }
        text.push_str(
            "Classified by the running Mutator itself, exactly as its Changes card and offer \
             are; nothing was built, gated or changed.\n",
        );
        text
    }

    /// The lines an accepted gate closes with.
    pub fn closing(&self) -> String {
        let mut text = format!(
            "This chat now offers, for {}: {}\n",
            short_oid(&self.head_oid),
            self.offer.summary()
        );
        for line in self.offer.details() {
            text.push_str(&format!("  {line}\n"));
        }
        text
    }

    /// [`Self::json`] with its lists cut to their first few entries and
    /// counted, for `inspect_gate`'s summary, which every park reads and which
    /// stays near ten kilobytes however many paths a range changed.
    pub fn compact_json(&self) -> Value {
        let mut value = self.json();
        for list in ["stable_paths", "reasons", "details"] {
            if let Some(items) = value.get_mut(list).and_then(Value::as_array_mut) {
                if items.len() > COMPACT_ITEMS {
                    let count = items.len();
                    items.truncate(COMPACT_ITEMS);
                    value[format!("{list}_count")] = json!(count);
                    value["truncated"] = json!(true);
                }
            }
        }
        value
    }

    /// The offer as `make gate-info GATE_INFO_FORMAT=json` and
    /// `inspect_gate` carry it: every path, not a count.
    pub fn json(&self) -> Value {
        let mut value = json!({
            "available": true,
            "offer": self.offer.word(),
            "summary": self.offer.summary(),
            "details": self.offer.details(),
            "head_oid": (!self.head_oid.is_empty()).then_some(&self.head_oid),
            "base_oid": (!self.base_oid.is_empty()).then_some(&self.base_oid),
            "accepted": self.accepted,
        });
        match &self.offer {
            RangeOffer::CommitRequired { worktrees } => {
                value["uncommitted"] = json!(worktrees);
            }
            RangeOffer::Try { preview } => {
                value["preview"] = json!(preview);
            }
            RangeOffer::TryUnavailable { reason } => {
                value["reason"] = json!(reason);
            }
            RangeOffer::TryDisabled {
                candidate,
                running,
                merging,
            } => {
                value["handshake"] = json!({
                    "candidate": {"desktop_api": candidate.0, "state_schema": candidate.1},
                    "running": {"desktop_api": running.0, "state_schema": running.1},
                });
                value["merging_base_branch"] = json!(merging);
            }
            RangeOffer::MergeUnreviewed {
                stable_paths,
                source_refusal,
            } => {
                value["stable_paths"] = json!(stable_paths);
                value["source_refusal"] = json!(source_refusal);
            }
            RangeOffer::ManualIntegration { reasons } => {
                value["reasons"] = json!(reasons);
            }
            RangeOffer::Undetermined { reason } => {
                value["reason"] = json!(reason);
            }
            RangeOffer::NoWorktree | RangeOffer::NoChanges | RangeOffer::MergeDocumentation => {}
        }
        value
    }
}

fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

fn named(items: &[String]) -> Vec<String> {
    let mut lines = items.iter().take(NAMED_PATHS).cloned().collect::<Vec<_>>();
    if items.len() > NAMED_PATHS {
        lines.push(format!(
            "… and {} more; GATE_INFO_FORMAT=json names every one",
            items.len() - NAMED_PATHS
        ));
    }
    lines
}

fn short_oid(oid: &str) -> &str {
    oid.get(..12).unwrap_or(oid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DesktopProtocolCompatibility;
    use seeddesk_workflow::preview_closure::RootCodeChanges;

    fn assessment(eligibility: HotReloadEligibility) -> WorkspaceAssessment {
        WorkspaceAssessment {
            root_code_changes: RootCodeChanges::Known { paths: Vec::new() },
            head_oid: "1".repeat(40),
            proposal_base_oid: "2".repeat(40),
            dirty: false,
            changed_paths: vec!["anything".to_owned()],
            eligibility,
            base_advance: BaseAdvance::Commits(0),
            app_work: Vec::new(),
        }
    }

    fn offer_of(eligibility: HotReloadEligibility, preview: PreviewScope) -> RangeOffer {
        RangeOffer::of(&assessment(eligibility), "main", || Ok(preview))
    }

    #[test]
    fn a_previewable_range_offers_try_with_the_preview_it_classified() {
        let registry = PreviewScope::registry(["notes".to_owned(), "files".to_owned()]).unwrap();
        let offer = offer_of(HotReloadEligibility::HotReloadable, registry.clone());
        assert_eq!(
            offer,
            RangeOffer::Try {
                preview: registry.clone()
            }
        );
        assert!(
            offer.summary().contains("the applications files, notes"),
            "{}",
            offer.summary()
        );
        let bundle = offer_of(HotReloadEligibility::HotReloadable, PreviewScope::Bundle);
        assert!(bundle.summary().contains("one complete desktop generation"));

        let report = OfferReport {
            head_oid: "1".repeat(40),
            base_oid: "2".repeat(40),
            offer,
            accepted: Some(false),
        };
        let json = report.json();
        assert_eq!(json["offer"], "try");
        assert_eq!(json["preview"]["preview"], "registry");
        assert_eq!(
            json["preview"]["application_ids"],
            json!(["files", "notes"])
        );
        assert_eq!(json["accepted"], false);
        assert!(report.human().contains("Accepted: no."));
    }

    #[test]
    fn a_stable_boundary_range_names_every_path_that_withholds_try() {
        let stable_paths = (0..NAMED_PATHS + 3)
            .map(|index| format!("crates/stable/src/m{index:02}.rs"))
            .collect::<Vec<_>>();
        let offer = offer_of(
            HotReloadEligibility::MergeWithoutPreview {
                stable_paths: stable_paths.clone(),
                source_refusal: None,
            },
            PreviewScope::Bundle,
        );
        assert_eq!(offer.word(), "merge_unreviewed");
        assert!(offer
            .summary()
            .starts_with("Merge untested, never Try this version"));
        let details = offer.details();
        assert_eq!(details[0], stable_paths[0]);
        assert!(details.iter().any(|line| line.contains("and 3 more")));
        assert!(details.iter().any(|line| line.contains("Restart SeedDesk")));
        let report = OfferReport {
            head_oid: "1".repeat(40),
            base_oid: "2".repeat(40),
            offer,
            accepted: Some(true),
        };
        assert_eq!(report.json()["stable_paths"], json!(stable_paths));
        let compact = report.compact_json();
        assert_eq!(
            compact["stable_paths"],
            json!(stable_paths[..COMPACT_ITEMS])
        );
        assert_eq!(compact["stable_paths_count"], stable_paths.len());
        assert_eq!(compact["truncated"], true);
        assert!(report.json().get("truncated").is_none());
        assert!(report.human().contains("Accepted: yes."));
        assert!(report.closing().contains(&stable_paths[0]));
    }

    #[test]
    fn a_walk_refusal_is_offered_an_unreviewed_merge_with_its_reason() {
        let offer = offer_of(
            HotReloadEligibility::MergeWithoutPreview {
                stable_paths: Vec::new(),
                source_refusal: Some("revision holds one standing binary twice".to_owned()),
            },
            PreviewScope::Bundle,
        );
        assert!(offer
            .summary()
            .contains("revision holds one standing binary twice"));
    }

    #[test]
    fn every_other_eligibility_names_its_own_offer() {
        let compatibility = |api_version, state_schema| DesktopProtocolCompatibility {
            contract_key: Some(seeddesk_desktop_contract::current()),
            api_version,
            state_schema,
        };
        let cases = [
            (HotReloadEligibility::NoWorktree, "no_worktree"),
            (HotReloadEligibility::NoChanges, "no_changes"),
            (HotReloadEligibility::CommitRequired, "commit_required"),
            (
                HotReloadEligibility::DocumentationOnly,
                "merge_documentation",
            ),
            (
                HotReloadEligibility::PreviewIncompatible {
                    candidate: compatibility(65, 3),
                    running: compatibility(67, 3),
                },
                "try_disabled",
            ),
            (
                HotReloadEligibility::ManualRequired {
                    reasons: vec!["a symlink".to_owned()],
                },
                "manual_integration",
            ),
            (
                HotReloadEligibility::InspectionFailed("git failed".to_owned()),
                "undetermined",
            ),
        ];
        for (eligibility, word) in cases {
            let offer = offer_of(eligibility, PreviewScope::Bundle);
            assert_eq!(offer.word(), word);
            assert!(!offer.summary().is_empty());
        }
        let disabled = offer_of(
            HotReloadEligibility::PreviewIncompatible {
                candidate: compatibility(65, 3),
                running: compatibility(67, 3),
            },
            PreviewScope::Bundle,
        );
        assert!(disabled.summary().contains("desktop API 65"));
        assert!(disabled
            .details()
            .iter()
            .any(|line| line.contains("Restart SeedDesk")));
    }

    #[test]
    fn a_preview_that_cannot_be_classified_offers_nothing_and_says_why() {
        let offer = RangeOffer::of(
            &assessment(HotReloadEligibility::HotReloadable),
            "main",
            || Err(anyhow::anyhow!("unreadable app manifest")),
        );
        assert_eq!(offer.word(), "undetermined");
        assert!(offer.summary().contains("unreadable app manifest"));
    }

    #[test]
    fn nothing_to_accept_says_nothing_about_acceptance() {
        let report = OfferReport {
            head_oid: "1".repeat(40),
            base_oid: "2".repeat(40),
            offer: RangeOffer::NoChanges,
            accepted: Some(false),
        };
        assert!(!report.human().contains("Accepted:"));
    }
}
