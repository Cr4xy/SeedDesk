//! A coordinator waits for news from its current children, without naming them.
use crate::{ChatStore, ChildReport};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const DESCRIPTION: &str = "Park until a direct child reports, rests without reporting, is taken over, or is archived unintegrated (or person input/interrupt arrives). Takes no args; refused when no controlled child can still bring news (a child whose final report or rest was handed needs a follow-up first). End your turn after parked=true.";
/// Prefix of a window's `stopped` reason when a child's turn ended in a provider error.
/// Starts with [`crate::landing_wait::AGENT_STOPPED_REASON`].
pub const PROVIDER_ERROR_REST_PREFIX: &str = "its agent stopped after a provider error: ";
/// Reason a window sends when a child's turn ended with an overdue background command.
/// Starts with [`crate::landing_wait::AGENT_STOPPED_REASON`].
pub const BACKGROUND_COMMAND_REST_REASON: &str =
    "its agent stopped with a background command still running";
/// Reason a window sends when a child came to rest without reporting work and without a turn
/// error or overdue background command. Starts with [`crate::landing_wait::AGENT_STOPPED_REASON`].
pub const PLAIN_REST_REASON: &str = "its agent stopped without reporting work";
/// The most children whose ready news one wake hands over. It bounds the saved wait, so any
/// further news stays unacknowledged and wakes the next park at once.
pub const MAX_CHILD_CHANGES_PER_WAKE: usize = 8;
pub fn schema() -> Value {
    json!({"type": "object", "properties": {}, "additionalProperties": false})
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChildChange {
    Report {
        chat: String,
        report: ChildReport,
    },
    Rest {
        chat: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Archived {
        chat: String,
    },
    TakenOver {
        chat: String,
    },
    Stopped {
        chat: String,
        reason: String,
    },
}
impl ChildChange {
    pub fn chat(&self) -> &str {
        match self {
            Self::Report { chat, .. }
            | Self::Rest { chat, .. }
            | Self::Archived { chat }
            | Self::TakenOver { chat }
            | Self::Stopped { chat, .. } => chat,
        }
    }
    pub fn validate(&self) -> Result<()> {
        crate::validate_chat_identity(self.chat())?;
        if let Self::Report { report, .. } = self {
            report.validate()?;
        }
        if let Self::Rest {
            reason: Some(reason),
            ..
        } = self
        {
            ensure!(
                !reason.is_empty() && crate::landing_wait::reason_text(reason) == *reason,
                "a child wait's reason is one bounded line"
            );
        }
        if let Self::Stopped { reason, .. } = self {
            ensure!(
                crate::landing_wait::reason_text(reason) == *reason,
                "a child wait's reason is one bounded line"
            );
        }
        Ok(())
    }
    pub fn acknowledge(&self, store: &ChatStore) -> Result<()> {
        // A child deleted since has no receipt to keep, and must not hold back the news of the
        // others handed with it.
        if store.read_child_setting(self.chat())?.is_none() {
            return Ok(());
        }
        store.change_child_setting(self.chat(), |setting| match self {
            Self::Report { report, .. } => {
                setting.acknowledged = Some(report.reported_unix_ms);
                // An interim report leaves the child working on the rest.
                setting.rest_told |= !report.interim;
            }
            Self::Rest { .. } => setting.rest_told = true,
            Self::Archived { .. } => setting.archive_told = true,
            Self::TakenOver { .. } => setting.takeover_told = true,
            Self::Stopped { .. } => {}
        })?;
        Ok(())
    }
    pub fn text(&self) -> String {
        let chat = self.chat();
        match self {
            Self::Report { report, .. } => report_text(chat, report, false),
            Self::Rest {
                reason: Some(reason),
                ..
            } => format!(
                "[Child chat](chat:{chat}) came to rest without reporting work ({}).",
                reason.trim_end_matches('.')
            ),
            Self::Rest { reason: None, .. } => {
                format!("[Child chat](chat:{chat}) came to rest without reporting work.")
            }
            Self::Archived { .. } => format!("[Child chat](chat:{chat}) was archived."),
            Self::TakenOver { .. } => format!("The person took over [child chat](chat:{chat}); it is excluded from this coordinator's wait and control."),
            Self::Stopped { reason, .. } => format!("The wait ended for [child chat](chat:{chat}): {reason}."),
        }
    }
}

/// What the coordinator is told of `report`. A child that lands itself
/// ([`crate::ChildSetting::lands_itself`]) brings its commit through
/// canonical, so it is told to merge canonical rather than the child's commit.
pub fn report_text(chat: &str, report: &ChildReport, lands_itself: bool) -> String {
    let evidence = report.evidence_manifest.as_ref().map(|path| format!("\n\nRetained diagnostic evidence: {path} (manifest with exact attempt/source/verdict, paths, byte counts and SHA-256 hashes; retention grants no acceptance)." )).unwrap_or_default();
    if report.is_findings_only() {
        let revision = report
            .reviewed_revision
            .as_ref()
            .map(|revision| format!("\n\nReviewed revision: {revision}."))
            .unwrap_or_default();
        return format!("[Child chat](chat:{chat}) completed a findings-only review.{revision}{evidence}\n\n{}\n\nVerified: {}\n\nLeft open: {}\n\nNothing is offered for merging; this report carries no gate acceptance.", report.summary, report.verified, report.open_risks);
    }
    let commit = report
        .commit
        .as_deref()
        .expect("validated implementation report");
    let merge = if lands_itself {
        "This child lands its own work on canonical, so do not merge its commit: once it landed, which park_until_landed naming the child waits for, take it in by merging canonical into this chat's SeedDesk worktree.".to_owned()
    } else {
        format!("If this chat's SeedDesk branch lacks it, merge it with `git merge {commit}` in this chat's SeedDesk worktree.")
    };
    let mut text = format!("[Child chat](chat:{chat}) reported SeedDesk commit {}.\n\n{}\n\nVerified: {}\n\nLeft open: {}\n\nIts own make check {} this exact commit. For an app-only chat this is its gated context, or its recorded start when unaccepted. {merge}", commit, report.summary, report.verified, report.open_risks, if report.accepted { "accepted" } else { "has not accepted" });
    text.push_str(&evidence);
    for part in &report.repositories {
        text.push_str(&format!("\nAsset repository {}: commit {}. Merge it with `git merge {}` in this chat's worktree in that repository.", part.repository, part.commit, part.commit));
    }
    if report.interim {
        text.push_str("\nThis is an interim report: the child still has work. You can merge this checkpoint now; it will not automatically archive the child. Wait for its final report before archiving it.");
    }
    text
}

/// True when a child has an unacknowledged report or un-rested work; a handed report or rest clears
/// eligibility until a coordinator follow-up clears `rest_told`.
pub fn may_bring_news(setting: &crate::ChildSetting, report: Option<&ChildReport>) -> bool {
    report.is_some_and(|report| setting.acknowledged != Some(report.reported_unix_ms))
        || !setting.rest_told
}

/// Applies `may_bring_news` while excluding taken-over, archived, or deleting children; single
/// source of truth for park admission, ending parks, window watchers, and running counts.
pub fn child_may_bring_news(store: &ChatStore, chat: &str) -> Result<bool> {
    let Some(setting) = store.read_child_setting(chat)? else {
        return Ok(false);
    };
    if setting.is_taken_over() || store.read_chat_archived(chat) || store.read_chat_deleting(chat) {
        return Ok(false);
    }
    Ok(may_bring_news(
        &setting,
        store.read_child_report(chat)?.as_ref(),
    ))
}

#[derive(Default)]
pub struct Counts {
    pub running: usize,
    pub reported: usize,
    pub merged: usize,
    pub reviewed: usize,
    pub archived: usize,
}
impl Counts {
    pub fn read(store: &ChatStore, parent: &str) -> Result<Self> {
        let mut counts = Self::default();
        for chat in store.coordinator_children(parent)? {
            let Some(setting) = store.read_child_setting(&chat)? else {
                continue;
            };
            if setting.is_taken_over() {
                continue;
            }
            if store.read_chat_archived(&chat) {
                counts.archived += 1;
            }
            if child_may_bring_news(store, &chat)? {
                counts.running += 1;
            }
            if let Some(report) = store.read_child_report(&chat)? {
                counts.reported += 1;
                if report.is_findings_only() {
                    counts.reviewed += 1;
                }
                if report.is_integrated(&setting) {
                    counts.merged += 1;
                }
            }
        }
        Ok(counts)
    }
    pub fn line(&self) -> String {
        let mut line = format!(
            "Children: {} running, {} reported, {} merged, {} archived.",
            self.running, self.reported, self.merged, self.archived
        );
        if self.reviewed > 0 {
            line.push_str(&format!(
                " {} completed {}; nothing to merge from those reports.",
                self.reviewed,
                if self.reviewed == 1 {
                    "review"
                } else {
                    "reviews"
                }
            ));
        }
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_largest_saved_report_wake_fits_the_sidecar() {
        let mut report = ChildReport {
            evidence_manifest: None,
            mode: crate::ChildReportMode::Implementation,
            interim: false,
            reviewed_revision: None,
            commit: Some("b".repeat(64)),
            repositories: (0..8)
                .map(|n| crate::ChildRepositoryCommit {
                    repository: format!("apps-{n}"),
                    commit: "c".repeat(64),
                })
                .collect(),
            summary: "ü".repeat(400),
            verified: "v".repeat(768),
            open_risks: "r".repeat(768),
            accepted: false,
            reported_unix_ms: u64::MAX,
        };
        while serde_json::to_vec(&report).unwrap().len() < 3498 {
            report.summary.push('x');
        }
        report.validate().unwrap();
        let wait = crate::landing_wait::DurableLandingWait {
            coordinator: false,
            children: true,
            child_change: Some(ChildChange::Report {
                chat: "1".repeat(32),
                report,
            }),
            child_changes: Vec::new(),
            id: "a".repeat(32),
            model: crate::AgentModel::ClaudeOpus,
            wake_on: crate::landing_wait::WakeOn::Any,
            until: crate::landing_wait::Until::Landed,
            chats: Vec::new(),
            woke: Some(crate::landing_wait::LandingWake::Landed),
            restarted: true,
        };
        wait.validate().unwrap();
        let bytes = serde_json::to_vec(&wait).unwrap();
        assert!(
            bytes.len() as u64 <= crate::MAX_CHAT_SIDECAR_BYTES,
            "{} bytes",
            bytes.len()
        );
        assert_eq!(
            serde_json::from_slice::<crate::landing_wait::DurableLandingWait>(&bytes).unwrap(),
            wait
        );
    }

    #[test]
    fn a_saved_wait_keeps_every_change_and_reads_records_that_held_one() {
        let (_temporary, store) = crate::tests_prelude::test_chat_store();
        let identity = "00000000000000000000000000000009";
        // Exactly what a host that saved one change at most wrote.
        let single = json!({
            "children": true,
            "child_change": {"kind": "rest", "chat": "1".repeat(32)},
            "id": "a".repeat(32),
            "model": crate::AgentModel::ClaudeOpus,
            "wake_on": "any",
            "chats": [],
            "woke": "landed",
        });
        let mut wait: crate::landing_wait::DurableLandingWait =
            serde_json::from_value(single.clone()).unwrap();
        wait.validate().unwrap();
        assert!(wait.child_changes.is_empty());
        assert_eq!(wait.all_child_changes().count(), 1);
        // One change is still written that way.
        assert_eq!(serde_json::to_value(&wait).unwrap(), single);

        // As many of the longest reports as one wake hands over fit the saved wait.
        let largest = |chat: String| {
            let mut report = ChildReport {
                evidence_manifest: None,
                mode: crate::ChildReportMode::Implementation,
                interim: false,
                reviewed_revision: None,
                commit: Some("b".repeat(64)),
                repositories: Vec::new(),
                summary: "s".repeat(1700),
                verified: "v".repeat(768),
                open_risks: "r".repeat(700),
                accepted: false,
                reported_unix_ms: u64::MAX,
            };
            let spare =
                crate::MAX_CHILD_REPORT_RECORD_BYTES - serde_json::to_vec(&report).unwrap().len();
            report.summary.push_str(&"x".repeat(spare));
            report.validate().unwrap();
            ChildChange::Report { chat, report }
        };
        let changes = |count: usize| {
            (0..count)
                .map(|n| largest(format!("{n:032x}")))
                .collect::<Vec<_>>()
        };
        wait.set_child_changes(changes(MAX_CHILD_CHANGES_PER_WAKE));
        store.write_landing_wait(identity, &wait).unwrap();
        assert_eq!(
            store.read_landing_wait(identity).unwrap(),
            Some(wait.clone())
        );

        wait.set_child_changes(changes(MAX_CHILD_CHANGES_PER_WAKE + 1));
        assert!(wait.validate().is_err(), "more than one wake hands over");
        let rest = || ChildChange::Rest {
            chat: "1".repeat(32),
            reason: None,
        };
        wait.set_child_changes(vec![rest(), rest()]);
        assert!(wait.validate().is_err(), "one child twice");
        wait.child_change = None;
        wait.child_changes = vec![rest()];
        assert!(wait.validate().is_err(), "further changes without a first");
        wait.set_child_changes(vec![rest()]);
        wait.children = false;
        assert!(wait.validate().is_err(), "a named wait carries no changes");
    }

    #[test]
    fn repository_lists_are_bounded_unique_and_full_commits() {
        let part = crate::ChildRepositoryCommit {
            repository: "our-apps".to_owned(),
            commit: "c".repeat(40),
        };
        assert!(crate::validate_report_repositories(std::slice::from_ref(&part)).is_ok());
        assert!(crate::validate_report_repositories(&[part.clone(), part.clone()]).is_err());
        assert!(crate::validate_report_repositories(&vec![part.clone(); 9]).is_err());
        assert!(
            crate::validate_report_repositories(&[crate::ChildRepositoryCommit {
                repository: "../apps".to_owned(),
                ..part.clone()
            }])
            .is_err()
        );
        assert!(
            crate::validate_report_repositories(&[crate::ChildRepositoryCommit {
                commit: "HEAD".to_owned(),
                ..part
            }])
            .is_err()
        );
    }

    #[test]
    fn the_wait_takes_no_identities_and_reports_keep_repository_commits() {
        assert!(matches!(
            crate::vm_bridge::parse_tool_call(
                crate::coordinator_tools::CHILDREN_WAIT_TOOL,
                &json!({})
            )
            .unwrap(),
            crate::vm_bridge::VmToolRequest::ParkUntilChildren
        ));
        assert!(crate::vm_bridge::parse_tool_call(
            crate::coordinator_tools::CHILDREN_WAIT_TOOL,
            &json!({"chats": ["a".repeat(32)]})
        )
        .is_err());
        assert!(matches!(
            crate::vm_bridge::parse_tool_call(
                crate::coordinator_tools::COORDINATOR_WAIT_TOOL,
                &json!({})
            )
            .unwrap(),
            crate::vm_bridge::VmToolRequest::ParkUntilCoordinator
        ));
        assert!(crate::vm_bridge::parse_tool_call(
            crate::coordinator_tools::COORDINATOR_WAIT_TOOL,
            &json!({"chats": ["a".repeat(32)]})
        )
        .is_err());
        let call = crate::coordinator_tools::parse_tool_call(
            crate::coordinator_tools::REPORT_TOOL,
            &json!({
                "commit": "a".repeat(40), "summary": "Updated apps.",
                "repositories": [{"repository": "our-apps", "commit": "b".repeat(40)}]
            }),
        )
        .unwrap()
        .unwrap();
        assert!(
            matches!(call, crate::coordinator_tools::CoordinatorToolCall::Report { repositories, .. }
            if repositories == vec![crate::ChildRepositoryCommit { repository: "our-apps".to_owned(), commit: "b".repeat(40) }])
        );
    }

    #[test]
    fn rest_reason_validates_round_trips_and_formats_in_wake_text() {
        let chat = "1".repeat(32);
        let legacy: ChildChange =
            serde_json::from_value(json!({"kind": "rest", "chat": chat})).unwrap();
        assert_eq!(
            legacy,
            ChildChange::Rest {
                chat: chat.clone(),
                reason: None,
            }
        );
        legacy.validate().unwrap();
        assert_eq!(
            legacy.text(),
            format!("[Child chat](chat:{chat}) came to rest without reporting work.")
        );

        let with_reason = ChildChange::Rest {
            chat: chat.clone(),
            reason: Some("provider error: INVALID_ARGUMENT (code 400)".to_owned()),
        };
        with_reason.validate().unwrap();
        let encoded = serde_json::to_value(&with_reason).unwrap();
        assert_eq!(
            serde_json::from_value::<ChildChange>(encoded).unwrap(),
            with_reason
        );
        assert_eq!(
            with_reason.text(),
            format!(
                "[Child chat](chat:{chat}) came to rest without reporting work \
                 (provider error: INVALID_ARGUMENT (code 400))."
            )
        );

        for invalid in ["", "two\nlines", &"x".repeat(200)] {
            assert!(
                ChildChange::Rest {
                    chat: chat.clone(),
                    reason: Some(invalid.to_owned()),
                }
                .validate()
                .is_err(),
                "expected invalid reason {invalid:?} to fail validation"
            );
        }
    }
}
