//! Host handler for `mark_done` and post-landing auto-completion: checks worktrees, build broker,
//! unanswered questions/cards, plan, and child chats before storing a mark; clearing the mark on
//! incoming agent messages happens exclusively in `session/outbox.rs`.

use super::children::store_child_view;
use super::ChatHostRuntime;
use crate::done::{marked_text, ChatDone, DoneObstacles, TOOL_NAME, UNMARKED_TEXT};
use crate::plan::ChildStanding;
use crate::questions::QuestionState;
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};
use crate::{diagnostic_line, ChatStore, HotReloadEligibility, WorkspaceAssessment};
use anyhow::{bail, Result};
use serde_json::json;

/// True when `assessment` shows no open worktree or an empty diff against the target branch
/// (nothing committed or all commits already in target) and no uncommitted or unlanded
/// asset-repository changes.
pub(in crate::host::runtime) fn nothing_left_to_land(assessment: &WorkspaceAssessment) -> bool {
    matches!(
        assessment.eligibility,
        HotReloadEligibility::NoWorktree | HotReloadEligibility::NoChanges
    ) && !assessment.uncommitted()
        && !assessment.has_app_commits()
}

/// The chats `identity` started that are still at work, or whose reported
/// work has neither been merged nor landed on canonical yet. A chat the person
/// took over is theirs, and an archived one was put away, so neither holds its
/// coordinator back.
fn unfinished_children(store: &ChatStore, identity: &str) -> Result<Vec<String>> {
    let mut unfinished = Vec::new();
    for child in store.coordinator_children(identity)? {
        let Some(view) = store_child_view(store, &child) else {
            continue;
        };
        if view.taken_over || store.read_chat_archived(&child) {
            continue;
        }
        if matches!(
            view.standing,
            ChildStanding::Working | ChildStanding::Reported
        ) {
            unfinished.push(child);
        }
    }
    unfinished.sort();
    Ok(unfinished)
}

impl ChatHostRuntime {
    pub(in crate::host::runtime) fn mark_done(&mut self, done: bool) -> Result<VmPortalReply> {
        let identity = self.own_identity();
        let store = self.host.session.ownership.store.clone();
        if !done {
            store.write_chat_done(&identity, None)?;
            return Ok(VmPortalReply::new(
                VmPortalOutcome::Ok,
                UNMARKED_TEXT,
                json!({"tool": TOOL_NAME, "done": false}),
            ));
        }
        // The agent may have committed a moment ago, so the worktree is read
        // again rather than taken from the last background look.
        if self.host.session.refresh_workspace() {
            self.revision = self.revision.wrapping_add(1).max(1);
        }
        let assessment = &self.host.session.workspace_assessment;
        let open_plan_items = store
            .read_plan(&identity)?
            .map(|plan| {
                let summary = plan.summary(&|child| store_child_view(&store, child));
                summary.total.saturating_sub(summary.done)
            })
            .unwrap_or_default();
        let obstacles = DoneObstacles {
            uncommitted: assessment.uncommitted()
                || matches!(assessment.eligibility, HotReloadEligibility::CommitRequired),
            build_running: self.host.session.build_broker.build_in_progress(),
            pending_card: self.pending_prepared_chat.is_some()
                || self.pending_diagnostic.is_some()
                || self.pending_soak.is_some(),
            open_questions: self
                .core
                .questions
                .cards
                .iter()
                .filter(|card| card.state == QuestionState::Pending)
                .count(),
            subagents: self.core.live_subordinate_agents,
            open_plan_items,
            unfinished_children: unfinished_children(&store, &identity)?,
            departed_checkouts: crate::chat_checkout_departures(&self.host.session.workspace)?
                .into_iter()
                .map(|departure| departure.repository)
                .collect(),
            keep_going: store.keep_going_enabled(&identity),
        };
        let reasons = obstacles.reasons();
        if !reasons.is_empty() {
            bail!(
                "this chat is not done yet: {}. Finish that, or say in your answer what is left, and mark done once nothing is.",
                reasons.join("; ")
            );
        }
        let mark = ChatDone::by_agent(
            crate::now_unix_ms(),
            nothing_left_to_land(assessment),
            &assessment.head_oid,
        );
        store.write_chat_done(&identity, Some(&mark))?;
        if let Some(inspector) = self
            .host
            .session
            .build_broker
            .vm_gateway()
            .gate_inspector
            .as_ref()
        {
            inspector.clear_owed_completion(None);
        }
        Ok(VmPortalReply::new(
            VmPortalOutcome::Ok,
            marked_text(&mark),
            json!({
                "tool": TOOL_NAME,
                "done": true,
                "finished": mark.finished(),
                "revision": mark.revision,
            }),
        ))
    }

    /// Fills the done mark once nothing remains to land; returns `false` on store read/write errors
    /// so the next look retries, and `true` when work remains (filled later or when a window
    /// observes Merge Manager landing).
    pub(in crate::host::runtime) fn fill_done_mark_once_landed(&mut self) -> bool {
        if !nothing_left_to_land(&self.host.session.workspace_assessment) {
            return true;
        }
        let identity = self.own_identity();
        match self
            .host
            .session
            .ownership
            .store
            .record_done_work_landed(&identity, None)
        {
            Ok(Some(_)) => {
                let _ = diagnostic_line(format!("mutator_chat_done_landed chat={identity}\n"));
                true
            }
            Ok(None) => true,
            Err(error) => {
                let _ = diagnostic_line(format!(
                    "mutator_chat_done_fill_failed chat={identity} reason={}\n",
                    serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                ));
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::done::DoneBy;
    use crate::tests_prelude::*;

    fn runtime(chat_id: u64) -> (tempfile::TempDir, ChatHostRuntime) {
        let (temporary, host, chat) = test_hosted_single_chat(chat_id);
        let runtime = test_chat_host_runtime(
            host,
            chat,
            "11111111-2222-4333-8444-555555555555",
            "0123456789abcdef0123456789abcdef",
            &format!("i-{chat_id}-0d0e.sock"),
        );
        (temporary, runtime)
    }

    fn commit_work(runtime: &mut ChatHostRuntime) -> String {
        let worktree = runtime.host.session.workspace.path.clone();
        seeddesk_atomic_file::write(worktree.join("work.txt"), "the chat's work\n").unwrap();
        run_git(&worktree, &["add", "work.txt"]);
        run_git(&worktree, &["commit", "-q", "-m", "The chat's work."]);
        runtime.host.session.refresh_workspace();
        crate::test_git::git_head(&worktree)
    }

    #[test]
    fn a_chat_with_nothing_to_land_is_marked_done_filled_and_can_take_it_back() {
        let (_temporary, mut runtime) = runtime(61);
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.own_identity();
        let reply = runtime.mark_done(true).unwrap();
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{reply:?}");
        assert_eq!(reply.data["finished"], true);
        let mark = store.read_chat_done(&identity).unwrap();
        assert_eq!(mark.by, DoneBy::Agent);
        assert!(mark.finished() && mark.revision.is_none());
        let reply = runtime.mark_done(false).unwrap();
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{reply:?}");
        assert_eq!(store.read_chat_done(&identity), None);
    }

    #[test]
    fn a_waiting_mark_fills_once_the_chats_range_is_empty() {
        let (_temporary, mut runtime) = runtime(62);
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.own_identity();
        let head = commit_work(&mut runtime);
        runtime.mark_done(true).unwrap();
        let mark = store.read_chat_done(&identity).unwrap();
        assert_eq!(mark.revision.as_deref(), Some(head.as_str()));
        assert!(!mark.finished());
        assert!(
            runtime.fill_done_mark_once_landed(),
            "a look that finds work still to land settles nothing to retry"
        );
        assert!(!store.read_chat_done(&identity).unwrap().finished());

        let workspace = runtime.host.session.workspace.clone();
        run_git(
            &workspace.canonical_root,
            &[
                "update-ref",
                &format!("refs/heads/{}", workspace.base_branch),
                &head,
            ],
        );
        runtime.host.session.refresh_workspace();
        assert!(nothing_left_to_land(
            &runtime.host.session.workspace_assessment
        ));
        assert!(runtime.fill_done_mark_once_landed());
        let filled = store.read_chat_done(&identity).unwrap();
        assert!(filled.finished());
        assert_eq!(filled.revision, mark.revision);
    }

    #[test]
    fn a_pure_coordinator_marks_done_once_bound_lands_itself_children_land() {
        let (_temporary, mut runtime) = runtime(63);
        let store = runtime.host.session.ownership.store.clone();

        // Switch coordinator to a workspace without a SeedDesk or asset-repo worktree.
        let original = runtime.host.session.workspace.clone();
        let coordinator = "0123456789abcdef0123456789abcde0";
        let workspace = crate::ChatWorkspace::create_workspace_with_identity(
            &original.canonical_root,
            64,
            coordinator,
            &original.base_branch,
            &original.base_oid,
            None,
        )
        .unwrap();
        assert!(!workspace.has_worktree());
        runtime.core.recorder = Some(
            store
                .create_recorder(&test_created_record(coordinator, 64))
                .unwrap(),
        );
        runtime.host.session.workspace = workspace;
        runtime.host.session.refresh_workspace();
        let identity = runtime.own_identity();
        assert_eq!(identity, coordinator);

        let seeddesk_child = "11111111111111111111111111111111";
        let app_child = "22222222222222222222222222222222";
        for child in [seeddesk_child, app_child] {
            store
                .write_child_setting(
                    child,
                    &crate::ChildSetting {
                        lands_itself: true,
                        ..crate::ChildSetting::new(
                            &identity,
                            crate::ChildGateMode::Mandatory,
                            false,
                        )
                    },
                )
                .unwrap();
        }
        let update = crate::plan::tools::parse_update(&json!({
            "title": "Self-landing wave",
            "sections": [{
                "title": "Wave 1",
                "kind": "wave",
                "items": [
                    {"title": "Land SeedDesk fix", "child": seeddesk_child},
                    {"title": "Land app repo fix", "child": app_child}
                ]
            }]
        }))
        .unwrap();
        let checked = crate::plan::Checked {
            now_unix_ms: 100,
            is_own_child: &|candidate| matches!(candidate, s if s == seeddesk_child || s == app_child),
            is_on_branch: &|_| false,
        };
        store
            .change_plan(
                &identity,
                || crate::plan::Plan::new(100),
                |plan| plan.apply(&update, &checked),
            )
            .unwrap();

        // Working children keep wave items open and block mark_done.
        assert!(runtime.mark_done(true).is_err());

        let report_of = |commit: &str,
                         interim: bool,
                         repositories: Vec<crate::ChildRepositoryCommit>,
                         at: u64| crate::ChildReport {
            evidence_manifest: None,
            mode: crate::ChildReportMode::Implementation,
            interim,
            reviewed_revision: None,
            commit: Some(commit.to_owned()),
            repositories,
            summary: "Done.".to_owned(),
            verified: "make check passed.".to_owned(),
            open_risks: String::new(),
            accepted: true,
            reported_unix_ms: at,
        };
        let landed_record = |chat: &str,
                             commit: &str,
                             repositories: Vec<crate::landing_wait::LandedRepository>,
                             canonical: &str| {
            crate::landing_wait::ManagerLandingRecord {
                chat: chat.to_owned(),
                submission: Some(crate::landing_wait::Submission {
                    commit: commit.to_owned(),
                    repositories: repositories.clone(),
                }),
                landed_oid: Some(canonical.to_owned()),
                landed_repositories: repositories,
                pending: false,
                stopped: None,
                done: false,
            }
        };

        // An interim checkpoint that landed must NOT count as done.
        let interim_commit = "a".repeat(40);
        store
            .write_child_report(
                seeddesk_child,
                &report_of(&interim_commit, true, Vec::new(), 200),
            )
            .unwrap();
        store
            .write_landed_submission(&landed_record(
                seeddesk_child,
                &interim_commit,
                Vec::new(),
                &"e".repeat(40),
            ))
            .unwrap();
        assert_eq!(
            store_child_view(&store, seeddesk_child).unwrap().standing,
            ChildStanding::Reported
        );
        assert!(runtime.mark_done(true).is_err());

        // Final unlanded reports still block mark_done.
        let final_seeddesk = "b".repeat(40);
        let app_context = "c".repeat(40);
        let repo_a_commit = "d".repeat(40);
        let repo_b_commit = "f".repeat(40);
        store
            .write_child_report(
                seeddesk_child,
                &report_of(&final_seeddesk, false, Vec::new(), 300),
            )
            .unwrap();
        // Report repositories intentionally unsorted to verify normalization against
        // sorted landed-submission sidecars.
        store
            .write_child_report(
                app_child,
                &report_of(
                    &app_context,
                    false,
                    vec![
                        crate::ChildRepositoryCommit {
                            repository: "repo-b".to_owned(),
                            commit: repo_b_commit.clone(),
                        },
                        crate::ChildRepositoryCommit {
                            repository: "repo-a".to_owned(),
                            commit: repo_a_commit.clone(),
                        },
                    ],
                    310,
                ),
            )
            .unwrap();
        assert_eq!(
            store_child_view(&store, seeddesk_child).unwrap().standing,
            ChildStanding::Reported
        );
        assert_eq!(
            store_child_view(&store, app_child).unwrap().standing,
            ChildStanding::Reported
        );
        let err = runtime.mark_done(true).unwrap_err().to_string();
        assert!(
            err.contains("2 items of this chat's plan are still open"),
            "{err}"
        );
        assert!(
            err.contains(seeddesk_child) && err.contains(app_child),
            "{err}"
        );

        // Landing SeedDesk child marks only that item done; app child still blocks mark_done.
        store
            .write_landed_submission(&landed_record(
                seeddesk_child,
                &final_seeddesk,
                Vec::new(),
                &"1".repeat(40),
            ))
            .unwrap();
        assert_eq!(
            store_child_view(&store, seeddesk_child).unwrap().standing,
            ChildStanding::Landed
        );
        // Landing a different app-repo commit does NOT mark the app child landed.
        store
            .write_landed_submission(&landed_record(
                app_child,
                &app_context,
                vec![
                    crate::landing_wait::LandedRepository {
                        name: "repo-a".to_owned(),
                        commit: "9".repeat(40),
                    },
                    crate::landing_wait::LandedRepository {
                        name: "repo-b".to_owned(),
                        commit: repo_b_commit.clone(),
                    },
                ],
                &"2".repeat(40),
            ))
            .unwrap();
        assert_eq!(
            store_child_view(&store, app_child).unwrap().standing,
            ChildStanding::Reported
        );
        let err = runtime.mark_done(true).unwrap_err().to_string();
        assert!(
            err.contains("one item of this chat's plan is still open"),
            "{err}"
        );
        assert!(
            !err.contains(seeddesk_child) && err.contains(app_child),
            "{err}"
        );

        // Once the exact asset-repo-only submission lands, mark_done succeeds with no
        // manual plan ticks and no coordinator worktrees.
        store
            .write_landed_submission(&landed_record(
                app_child,
                &app_context,
                vec![
                    crate::landing_wait::LandedRepository {
                        name: "repo-a".to_owned(),
                        commit: repo_a_commit,
                    },
                    crate::landing_wait::LandedRepository {
                        name: "repo-b".to_owned(),
                        commit: repo_b_commit,
                    },
                ],
                &"3".repeat(40),
            ))
            .unwrap();
        assert_eq!(
            store_child_view(&store, app_child).unwrap().standing,
            ChildStanding::Landed
        );
        let reply = runtime.mark_done(true).unwrap();
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{reply:?}");
        assert_eq!(reply.data["finished"], true);
        assert!(!runtime.host.session.workspace.has_worktree());
    }
}
