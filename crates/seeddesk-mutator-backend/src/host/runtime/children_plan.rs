//! Host handler for `plan_update`/`plan_read`: the host is the sole plan writer and verifies live
//! coordinator/child authority, branch membership of evidence commits, and ownership of bound
//! children. Updates and refusals return bounded receipts unless a reader view is requested.

use std::collections::BTreeSet;

use super::super::ChatHostRuntime;
use crate::coordination::{coordinates, tool_roles};
use crate::plan::tools::{PlanRead, PlanView, PLAN_READ_TOOL, PLAN_UPDATE_TOOL};
use crate::plan::{render, ChildStanding, ChildView, Plan};
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};
use crate::{checkout_git_status, existing_commit, ChatStore};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

const KEEPS_NO_PLAN: &str = "Only a coordinator, or a chat a coordinator started, keeps a plan \
     through the plan tools; this chat is neither now.";

/// The moment `at_unix_ms` as the reader's clock shows it, as a message's
/// timestamp does.
pub(in crate::host::runtime) fn clock_label(at_unix_ms: u64) -> String {
    match (
        crate::local_civil_time(at_unix_ms),
        crate::local_civil_time(crate::now_unix_ms()),
    ) {
        (Some(at), Some(now)) => crate::message_time_label(at, now),
        _ => "an unknown time".to_owned(),
    }
}

/// Reads `child`'s status and its own plan, reading its bound children without their plans so
/// queries never walk a whole tree. Shared by `plan_read` and window views via `ChildView::of`.
pub fn store_child_view(store: &ChatStore, child: &str) -> Option<ChildView> {
    child_view(store, child, true)
}

fn final_report_submission(report: &crate::ChildReport) -> Option<crate::landing_wait::Submission> {
    if report.is_findings_only() || report.interim {
        return None;
    }
    let commit = report.commit.as_ref()?;
    let mut repositories = report
        .repositories
        .iter()
        .map(|part| crate::landing_wait::LandedRepository {
            name: part.repository.clone(),
            commit: part.commit.clone(),
        })
        .collect::<Vec<_>>();
    repositories.sort_by(|left, right| left.name.cmp(&right.name));
    Some(crate::landing_wait::Submission {
        commit: commit.clone(),
        repositories,
    })
}

fn child_view(store: &ChatStore, child: &str, with_plan: bool) -> Option<ChildView> {
    if !crate::is_chat_identity(child) {
        return None;
    }
    let Ok(setting) = store.read_child_setting(child) else {
        return Some(ChildView {
            standing: ChildStanding::Unknown,
            taken_over: false,
            reported_unix_ms: None,
            plan: None,
        });
    };
    let report = store.read_child_report(child).ok().flatten();
    // Whether it is archived matters only to a child that reported nothing.
    let archived = setting.is_some() && report.is_none() && store.read_chat_archived(child);
    // Self-landing children land on canonical rather than their coordinator's branch;
    // check the exact retained landing record for a final implementation report without
    // spawning Git.
    let landed = setting
        .as_ref()
        .filter(|setting| setting.lands_itself)
        .and(report.as_ref())
        .and_then(final_report_submission)
        .is_some_and(|submission| {
            store
                .read_landed_submission(child, &submission)
                .ok()
                .flatten()
                .is_some()
        });
    let plan = if with_plan {
        store
            .read_plan(child)
            .ok()
            .flatten()
            .map(|plan| plan.summary(&|grandchild| child_view(store, grandchild, false)))
    } else {
        None
    };
    Some(ChildView::of(
        setting.as_ref(),
        report.as_ref(),
        archived,
        landed,
        plan,
    ))
}

impl ChatHostRuntime {
    fn ensure_keeps_a_plan(store: &ChatStore, identity: &str) -> Result<()> {
        ensure!(tool_roles(store, identity).keeps_a_plan(), KEEPS_NO_PLAN);
        Ok(())
    }

    /// The commits among `commits` that are on this chat's branch. A commit
    /// that is not is left out, which the plan reads as a refusal naming it.
    fn commits_on_branch(&self, commits: &BTreeSet<&str>) -> Result<BTreeSet<String>> {
        let mut found = BTreeSet::new();
        if commits.is_empty() {
            return Ok(found);
        }
        let workspace = &self.host.session.workspace;
        ensure!(
            workspace.has_worktree(),
            "This chat has no SeedDesk worktree, so no commit is on its branch; leave commit out."
        );
        let branch = format!("refs/heads/{}", workspace.branch);
        for commit in commits {
            let commit = commit.trim().to_ascii_lowercase();
            let Some(resolved) = existing_commit(&workspace.canonical_root, &commit)? else {
                continue;
            };
            if resolved == commit
                && checkout_git_status(
                    &workspace.canonical_root,
                    &["merge-base", "--is-ancestor", &commit, &branch],
                    "check that a plan's evidence commit is on this chat's branch",
                )?
            {
                found.insert(commit);
            }
        }
        Ok(found)
    }

    pub(in crate::host::runtime) fn plan_update(
        &mut self,
        store: &ChatStore,
        identity: &str,
        arguments: &Value,
    ) -> Result<VmPortalReply> {
        Self::ensure_keeps_a_plan(store, identity)?;
        let response_view = crate::plan::tools::parse_response_view(arguments).unwrap_or(None);
        let result = (|| {
            let update = crate::plan::tools::parse_update(arguments)?;
            let on_branch = self.commits_on_branch(&update.evidence_commits())?;
            let own_children = update
                .bound_children()
                .into_iter()
                .map(|child| child.trim().to_ascii_lowercase())
                .filter(|child| coordinates(store, identity, child))
                .collect::<BTreeSet<_>>();
            let now = crate::now_unix_ms();
            let checked = crate::plan::Checked {
                now_unix_ms: now,
                is_own_child: &|child| own_children.contains(child),
                is_on_branch: &|commit| on_branch.contains(commit),
            };
            store.change_plan(
                identity,
                || Plan::new(now),
                |plan| plan.apply(&update, &checked),
            )
        })();
        let context = render::Context {
            child: &|child| store_child_view(store, child),
            clock: &clock_label,
        };
        let (outcome, text, mut content) = match result {
            Ok((plan, changed)) => {
                let (text, content) =
                    render::mutation(Some(&plan), Ok(&changed), response_view, &context)?;
                (VmPortalOutcome::Ok, text, content)
            }
            Err(error) => {
                let plan = store.read_plan(identity)?;
                let (text, content) = render::mutation(
                    plan.as_ref(),
                    Err(&format!("{error:#}")),
                    response_view,
                    &context,
                )?;
                (VmPortalOutcome::Refused, text, content)
            }
        };
        content["tool"] = json!(PLAN_UPDATE_TOOL);
        content["chat"] = json!(identity);
        Ok(VmPortalReply::new(outcome, text, content))
    }

    pub(in crate::host::runtime) fn plan_read(
        &mut self,
        store: &ChatStore,
        identity: &str,
        read: &PlanRead,
    ) -> Result<VmPortalReply> {
        Self::ensure_keeps_a_plan(store, identity)?;
        read.validate()?;
        let chat = read.chat.as_deref().unwrap_or(identity);
        let own = chat == identity;
        let context = render::Context {
            child: &|child| store_child_view(store, child),
            clock: &clock_label,
        };
        let Some(plan) = store
            .read_plan(chat)
            .with_context(|| format!("The plan of chat {chat} cannot be read"))?
        else {
            let text = if own {
                "This chat has no plan yet. Write one with plan_update: sections, each with its items."
            } else {
                "That chat keeps no plan."
            };
            return Ok(VmPortalReply::new(
                VmPortalOutcome::Ok,
                text,
                json!({"tool": PLAN_READ_TOOL, "chat": chat, "plan": false,
                    "view": read.view.key(), "text": text}),
            ));
        };
        let text = match read.view {
            PlanView::Full => render::full(&plan, &context),
            PlanView::Remaining => render::remaining(&plan, &context),
            PlanView::Summary => render::summary(&plan, &context),
            PlanView::Item => render::item(
                &plan,
                read.item
                    .as_deref()
                    .context("view item needs the item's name")?,
                &context,
            )?,
        };
        let mut content = render::content(&plan, read.view, read.item.as_deref(), &context)?;
        content["tool"] = json!(PLAN_READ_TOOL);
        content["chat"] = json!(chat);
        content["plan"] = json!(true);
        content["text"] = json!(text);
        Ok(VmPortalReply::new(VmPortalOutcome::Ok, text, content))
    }
}
