//! Coordinator calls are authorized against the chat store, never cached provider state: a
//! coordinator switched off mid-session loses all tool authority, and a person-taken-over child is
//! out of its control until given back (see `ensure_not_taken_over`).

#[path = "children_plan.rs"]
mod plan;
#[path = "children_status.rs"]
mod status;
pub use status::FleetObservation;
#[cfg(test)]
pub(in crate::host::runtime) use status::TestFleetModelCompletion;

pub(in crate::host::runtime) use plan::store_child_view;
/// For a window's tests to hold what they show to what `plan_read` reads.
#[cfg(any(test, feature = "test-support"))]
pub use plan::store_child_view as plan_read_child_view;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::ChatHostRuntime;
use crate::coordination::{controlled_subtree, coordinates, coordinator_authority, subtree};
use crate::coordinator_tools::{
    spawn_child_identity, CoordinatorToolCall, CHILD_OPENING_INTRODUCTION, SPAWN_CHILD_TOOL,
};
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};
use crate::{
    checkout_git_status, create_dormant_prepared_chat_idempotent, existing_commit,
    open_chat_log_header, parse_prepared_chat_model, short_oid, ChatStore, ChildGateMode,
    ChildReport, ChildSetting, CoordinatorSetter, CoordinatorSetting, PickerChoice,
    PreparedChatOrigin,
};
use anyhow::{bail, ensure, Context, Result};
use serde_json::json;

/// Polled every 2s because the person waits on parent reaction; report files are cheap, whereas
/// branch-integration checks spawn a sandboxed Git process, so `ChildIntegrationMemory` only
/// re-checks on tip moves and batches children.
const CHILD_REPORT_POLL: Duration = Duration::from_secs(2);

/// Caches this coordinator's children because listing scans tens of thousands of chat store files
/// per poll/snapshot; refreshed only on `StoreChanges::relationships` when the event loop follows
/// the store (tests without a loop re-read each time).
#[derive(Debug, Default)]
pub struct ChildIndex {
    followed: std::cell::Cell<bool>,
    children: std::cell::RefCell<Option<Vec<String>>>,
}

impl ChildIndex {
    pub(in crate::host::runtime) fn follow(&self) {
        self.followed.set(true);
    }

    pub(in crate::host::runtime) fn invalidate(&self) {
        self.children.borrow_mut().take();
    }

    fn children(&self, store: &ChatStore, parent: &str) -> Result<Vec<String>> {
        if !self.followed.get() {
            return store.coordinator_children(parent);
        }
        if let Some(children) = self.children.borrow().as_ref() {
            return Ok(children.clone());
        }
        let children = store.coordinator_children(parent)?;
        *self.children.borrow_mut() = Some(children.clone());
        Ok(children)
    }
}

const LANDS_ITSELF_SENTENCE: &str = " It lands its own work on canonical instead of handing it \
     back: it started on canonical's newest commit, its gate measures against canonical, and its \
     accepted commits merge automatically while its coordinator's auto merge mode is in effect. \
     Report each accepted commit; the coordinator takes it in by merging canonical once it landed.";

const NOT_A_COORDINATOR: &str = "This chat is not a coordinator now: the person has not switched \
     it into coordinator mode in its Settings card, switched it off since, or switched off a \
     coordinator above it.";

const TAKEN_OVER: &str = "The person wrote into that chat, which took it out of this chat's \
     control until the person chooses Give back to Coordinator in its row menu: this chat can \
     no longer archive it, stop it or change its settings. It \
     can still read that chat's reports, merge its branch and write to it with message_chat.";

/// Refuse a coordinator call that controls `chat` once the person took it
/// over. Every such call asks this after checking that the caller started
/// the chat.
pub(in crate::host::runtime) fn ensure_not_taken_over(store: &ChatStore, chat: &str) -> Result<()> {
    let taken_over = store
        .read_child_setting(chat)?
        .is_some_and(|setting| setting.is_taken_over());
    ensure!(!taken_over, TAKEN_OVER);
    Ok(())
}

impl ChatHostRuntime {
    pub(in crate::host::runtime) fn own_children(&self) -> Result<Vec<String>> {
        self.child_index
            .children(&self.host.session.ownership.store, &self.own_identity())
    }

    pub fn answer_coordinator_tool(&mut self, call: &CoordinatorToolCall) -> Result<VmPortalReply> {
        call.validate()?;
        let identity = self.own_identity();
        let store = self.host.session.ownership.store.clone();
        call.validate()?;
        // A child reports, and a child keeps a plan, without being a
        // coordinator; the plan tools check both roles themselves.
        if !matches!(call, CoordinatorToolCall::Report { .. }) && !call.is_plan_call() {
            coordinator_authority(&store, &identity).context(NOT_A_COORDINATOR)?;
        }
        match call {
            CoordinatorToolCall::PlanUpdate { arguments } => {
                self.plan_update(&store, &identity, arguments)
            }
            CoordinatorToolCall::PlanRead { read } => self.plan_read(&store, &identity, read),
            CoordinatorToolCall::FleetStatus(_) => {
                bail!("fleet status must use its background observation")
            }

            CoordinatorToolCall::StopChild { chat } => {
                ensure!(
                    coordinates(&store, &identity, chat),
                    "this chat did not start that chat; you can stop only direct children this chat started"
                );
                ensure_not_taken_over(&store, chat)?;
                let owner = store.read_owner_record(chat)?;
                let Some(owner) = owner else {
                    return Ok(VmPortalReply::new(
                        VmPortalOutcome::Ok,
                        "That child has no running agent to stop.",
                        json!({"tool": call.tool(), "chat": chat, "stopped": false}),
                    ));
                };
                let response = crate::chat_host_round_trip(
                    &store,
                    &owner.host,
                    uuid::Uuid::new_v4().hyphenated().to_string(),
                    crate::ChatHostWireCommand::CoordinatorStop { parent: identity.clone() },
                )
                .context(
                    "The child's host did not confirm coordinator Stop. An older child host cannot take it until SeedDesk is restarted; observe its state before trying again",
                )?;
                ensure!(
                    response.ok
                        && matches!(
                            &response.payload,
                            Some(crate::ChatHostWirePayload::Command { accepted: true, .. })
                        ),
                    "The child's host refused coordinator Stop: {}",
                    response.error.as_deref().unwrap_or("no confirmed outcome")
                );
                self.note(format!("Stopped the agent in [a child chat](chat:{chat})."));
                // The child's host owns its transcript. Record the cause there
                // after Stop was confirmed, without starting another turn.
                let recorded = crate::chat_host_round_trip(
                    &store,
                    &owner.host,
                    uuid::Uuid::new_v4().hyphenated().to_string(),
                    crate::ChatHostWireCommand::SystemNote {
                        text: "Stopped at its coordinator's request.".to_owned(),
                    },
                )
                .is_ok_and(|response| response.ok);
                Ok(VmPortalReply::new(
                    VmPortalOutcome::Ok,
                    if recorded {
                        "The child's host accepted Stop. Its branch and transcript stay."
                    } else {
                        "The child's host accepted Stop, but its transcript could not record that the coordinator requested it. Its branch and transcript stay."
                    },
                    json!({"tool": call.tool(), "chat": chat, "stopped": true, "reason_recorded": recorded}),
                ))
            }

            CoordinatorToolCall::Report {
                mode,
                interim,
                reviewed_revision,
                commit,
                repositories,
                diagnostics,
                summary,
                verified,
                open_risks,
            } => self.report_to_coordinator(
                &store,
                &identity,
                ReportRequest {
                    mode: *mode,
                    interim: *interim,
                    reviewed_revision: reviewed_revision.as_deref(),
                    commit: commit.as_deref(),
                    repositories,
                    diagnostics,
                    summary,
                    verified,
                    open_risks,
                },
            ),
            CoordinatorToolCall::SpawnChildren {
                shared,
                children,
                request_id,
            } => {
                coordinator_authority(&store, &identity).context(NOT_A_COORDINATOR)?;
                let mut results = Vec::new();
                let mut chats = Vec::new();
                let mut refused = Vec::new();
                for (index, arguments) in children.iter().enumerate() {
                    let result = (|| {
                        let mut child_call =
                            crate::coordinator_tools::parse_tool_call(SPAWN_CHILD_TOOL, arguments)?
                                .context(
                                    "the child needs a title, an opening and spawn_child options",
                                )?;
                        let CoordinatorToolCall::SpawnChild {
                            request_id: child_request,
                            opening,
                            ..
                        } = &mut child_call
                        else {
                            unreachable!()
                        };
                        *child_request = request_id.clone();
                        if !shared.is_empty() {
                            let mut complete = String::new();
                            complete
                                .try_reserve_exact(
                                    shared.len().saturating_add(2).saturating_add(opening.len()),
                                )
                                .context("Not enough memory to prepare this child's opening")?;
                            complete.push_str(shared);
                            complete.push_str("\n\n");
                            complete.push_str(opening);
                            *opening = complete;
                        }
                        self.spawn_child_call(&store, &identity, &child_call, index)
                    })();
                    match result {
                        Ok(reply) => {
                            chats.push(reply.data["chat"].clone());
                            results.push(json!({"index": index, "chat": reply.data["chat"], "start_commit": reply.data["start_commit"]}));
                        }
                        Err(error) => {
                            let failure = json!({"index": index, "reason": format!("{error:#}")});
                            results.push(failure.clone());
                            refused.push(failure);
                        }
                    }
                }
                Ok(VmPortalReply::new(
                    if refused.is_empty() { VmPortalOutcome::Ok } else { VmPortalOutcome::Refused },
                    format!("{} children are created or already existed; {} could not be created. Created children stay. Each result below names its position and either its chat or why it was refused.", chats.len(), refused.len()),
                    json!({"tool": call.tool(), "children": results, "chats": chats, "refused": refused}),
                ))
            }
            CoordinatorToolCall::MessageChildren {
                text,
                chats,
                options,
            } => {
                coordinator_authority(&store, &identity).context(NOT_A_COORDINATOR)?;
                let mut selected = match chats {
                    Some(chats) => chats.clone(),
                    None => {
                        let mut all = store.coordinator_children(&identity)?;
                        all.sort();
                        all
                    }
                };
                let mut seen = BTreeSet::new();
                selected.retain(|chat| seen.insert(chat.clone()));
                let mut reached = Vec::new();
                let mut refused = Vec::new();
                for chat in selected {
                    let result = (|| {
                        ensure!(
                            coordinates(&store, &identity, &chat),
                            "this chat did not start that direct child"
                        );
                        self.message_chat_with_options(&chat, text, options)
                    })();
                    match result {
                        Ok(reply) => {
                            reached.push(json!({"chat": chat, "message": reply.data["message"]}))
                        }
                        Err(error) => {
                            refused.push(json!({"chat": chat, "reason": format!("{error:#}")}))
                        }
                    }
                }
                Ok(VmPortalReply::new(
                    if refused.is_empty() { VmPortalOutcome::Ok } else { VmPortalOutcome::Refused },
                    format!("Messages to {} children are recorded for delivery; {} were refused. Delivery is confirmed separately.", reached.len(), refused.len()),
                    json!({"tool": call.tool(), "reached": reached, "refused": refused}),
                ))
            }
            CoordinatorToolCall::SpawnChild { .. } => {
                self.spawn_child_call(&store, &identity, call, 0)
            }
            CoordinatorToolCall::ArchiveChild { chat } => {
                ensure!(
                    coordinates(&store, &identity, chat),
                    "this chat did not start that chat; you can archive only chats this chat \
                     started"
                );
                ensure_not_taken_over(&store, chat)?;
                // A chat below it that the person took over stays, with
                // everything it started.
                let mut archived = Vec::new();
                for member in controlled_subtree(&store, chat) {
                    store.change_child_setting(&member, |setting| {
                        setting.archive_requested = true;
                    })?;
                    archived.push(member);
                }
                let stayed = subtree(&store, chat).len().saturating_sub(archived.len());
                self.note(format!(
                    "Asked for [a chat this one started](chat:{chat}) to be archived{}.",
                    match archived.len() {
                        1 => String::new(),
                        count => format!(", with the {} chats below it", count - 1),
                    }
                ));
                let mut message = "A Mutator window archives it, and every chat it started, \
                                   once none of them is running a turn. Their branches and \
                                   transcripts stay."
                    .to_owned();
                if stayed > 0 {
                    message.push_str(&format!(
                        " {stayed} {} below it stay{}, because the person wrote into {}.",
                        if stayed == 1 { "chat" } else { "chats" },
                        if stayed == 1 { "s" } else { "" },
                        if stayed == 1 {
                            "it or a chat above it"
                        } else {
                            "them or a chat above them"
                        },
                    ));
                }
                Ok(VmPortalReply::new(
                    VmPortalOutcome::Ok,
                    message,
                    json!({"tool": call.tool(), "chats": archived, "stayed": stayed}),
                ))
            }
            CoordinatorToolCall::SetChildGateMode { chat, gate_mode } => {
                ensure!(
                    coordinates(&store, &identity, chat),
                    "this chat did not start that chat; you can change only chats this chat \
                     started"
                );
                ensure_not_taken_over(&store, chat)?;
                ensure!(
                    *gate_mode == ChildGateMode::Mandatory
                        || !store
                            .read_child_setting(chat)?
                            .is_some_and(|setting| setting.lands_itself),
                    "That child lands its own work on canonical, so it keeps mandatory gates: \
                     its own make check is the acceptance its merge carries."
                );
                store.change_child_setting(chat, |setting| setting.gate_mode = *gate_mode)?;
                let mut record = self.question_routing.clone();
                record.write_to_chat(
                    chat,
                    &format!(
                        "Your coordinator changed this chat's gate mode to {}. {}",
                        gate_mode.key(),
                        gate_mode.sentence().replacen("Its parent", "It", 1)
                    ),
                )?;
                self.save_question_routing(record)?;
                self.note(format!(
                    "Changed the gate mode of [a chat this one started](chat:{chat}) to {}.",
                    gate_mode.key()
                ));
                Ok(VmPortalReply::new(
                    VmPortalOutcome::Ok,
                    "The gate mode is changed, and its agent is told.",
                    json!({"tool": call.tool(), "chat": chat, "gate_mode": gate_mode}),
                ))
            }
            CoordinatorToolCall::SetChildCoordinator { chat, models } => {
                let authority =
                    coordinator_authority(&store, &identity).context(NOT_A_COORDINATOR)?;
                ensure!(
                    coordinates(&store, &identity, chat),
                    "this chat did not start that chat; you can change only chats this chat \
                     started"
                );
                ensure_not_taken_over(&store, chat)?;
                let inherit_subagent_limits = store
                    .read_coordinator_setting(chat)?
                    .is_some_and(|setting| setting.inherit_subagent_limits);
                let setting = match models {
                    Some(models) => CoordinatorSetting {
                        enabled: true,
                        inherit_subagent_limits,
                        allowed: allowed_subset(&authority, models)?,
                        set_by: CoordinatorSetter::Parent {
                            chat: identity.clone(),
                        },
                    },
                    None => CoordinatorSetting {
                        enabled: false,
                        inherit_subagent_limits,
                        allowed: store
                            .read_coordinator_setting(chat)?
                            .map(|setting| setting.allowed)
                            .unwrap_or_default(),
                        set_by: CoordinatorSetter::Parent {
                            chat: identity.clone(),
                        },
                    },
                };
                store.write_coordinator_setting(chat, &setting)?;
                self.note(format!(
                    "{} [a chat this one started](chat:{chat}){}.",
                    if setting.enabled {
                        "Made a coordinator of"
                    } else {
                        "Switched coordinator mode off for"
                    },
                    if setting.enabled {
                        format!(
                            ", allowed {}",
                            setting
                                .allowed
                                .iter()
                                .cloned()
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    } else {
                        String::new()
                    }
                ));
                Ok(VmPortalReply::new(
                    VmPortalOutcome::Ok,
                    "Its provider restarts on the same conversation with the tools that come \
                     with the change.",
                    json!({"tool": call.tool(), "chat": chat, "coordinator": setting.enabled}),
                ))
            }
        }
    }

    fn spawn_child_call(
        &mut self,
        store: &ChatStore,
        identity: &str,
        call: &CoordinatorToolCall,
        index: usize,
    ) -> Result<VmPortalReply> {
        call.validate()?;
        let CoordinatorToolCall::SpawnChild {
            request_id,
            title,
            opening,
            model,
            start_commit,
            gate_mode,
            coordinator_models,
            keep_after_integration,
            lands_itself,
            path_access,
        } = call
        else {
            unreachable!()
        };
        self.spawn_child(
            store,
            identity,
            SpawnRequest {
                child: &spawn_child_identity(identity, request_id, index),
                title,
                opening,
                model,
                start_commit: start_commit.as_deref(),
                gate_mode: *gate_mode,
                coordinator_models: coordinator_models.as_ref(),
                keep: *keep_after_integration,
                lands_itself: *lands_itself,
                path_access,
            },
        )
    }

    fn spawn_child(
        &mut self,
        store: &ChatStore,
        identity: &str,
        request: SpawnRequest<'_>,
    ) -> Result<VmPortalReply> {
        let authority = coordinator_authority(store, identity).context(NOT_A_COORDINATOR)?;
        let agent = parse_prepared_chat_model(request.model)?;
        let key = PickerChoice::of_agent(agent).key().to_owned();
        ensure!(
            authority.allows(&key),
            "The person did not allow this coordinator to start chats on {}; it may start \
             them on {}.",
            request.model,
            authority
                .allowed
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        );
        if let Some(model) = agent.model() {
            crate::require_security_model_access(model, crate::now_unix_ms())?;
        }
        let coordinator_models = request
            .coordinator_models
            .map(|models| allowed_subset(&authority, models))
            .transpose()?;
        let path_access = child_path_access(
            store,
            identity,
            &self.host.session.workspace,
            request.path_access,
        )?;
        let workspace = self.host.session.workspace.clone();
        let child = request.child;
        let existing = match open_chat_log_header(&store.log_path(child)) {
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
            {
                None
            }
            result => result?,
        };
        // A self-landing child starts at canonical rather than this chat so its diff holds only its
        // own work and gate acceptance covers everything it merges; only a chat with auto-merge
        // active may grant this.
        let (base_branch, default_start) = if request.lands_itself {
            ensure!(
                crate::parent_chat_of(&workspace.base_branch).is_none(),
                "This chat's work goes to the chat that started it, so a child of it cannot \
                 land on canonical by itself."
            );
            ensure!(
                crate::coordination::auto_merge_in_effect(store, identity),
                "Only a chat whose auto merge mode is in effect may start a child that lands \
                 itself. The person switches it on from this chat's row menu; until then, start \
                 children whose work comes back to this chat."
            );
            let (_, start, branch) =
                crate::ChatWorkspace::canonical_base(&workspace.canonical_root)?;
            (branch, Some(start))
        } else if workspace.has_worktree() {
            (workspace.branch.clone(), None)
        } else {
            // Without a worktree there is no work of this chat's to start from, so the child
            // starts where open_worktree would start this chat. Its base stays this chat's
            // branch, which need not exist yet: that name alone makes it a child whose work
            // returns here, and until the branch exists it is measured from its start.
            let start = if workspace.parent_chat().is_some() {
                workspace.base_oid.clone()
            } else {
                crate::ChatWorkspace::canonical_base(&workspace.canonical_root)?.1
            };
            (workspace.branch.clone(), Some(start))
        };
        let start = match (request.start_commit, default_start) {
            (None, _) if existing.is_some() => existing.as_ref().unwrap().base_oid.clone(),
            (Some(commit), _) => existing_commit(&workspace.canonical_root, commit)?
                .with_context(|| format!("There is no commit {commit} to start the child on."))?,
            (None, Some(start)) => start,
            (None, None) => existing_commit(
                &workspace.canonical_root,
                &format!("refs/heads/{}", workspace.branch),
            )?
            .with_context(|| {
                format!(
                    "This chat's branch {} has no commit for its children to start on.",
                    workspace.branch
                )
            })?,
        };
        let opening = format!(
            "{CHILD_OPENING_INTRODUCTION}{identity} started this chat and wrote its opening; the \
             person did not press anything. Gate mode: {}. {}{} Report the finished work with \
             report_to_coordinator; for a read-only review use mode=findings_only with no commit or worktree.]\n\n{}",
            request.gate_mode.key(),
            request.gate_mode.sentence(),
            if request.lands_itself {
                LANDS_ITSELF_SENTENCE
            } else {
                ""
            },
            request.opening
        );
        // Write child metadata before publishing the transcript so windows do not mistake the new
        // chat for a handoff.
        let recorded = store.read_child_setting(child)?.is_some();
        if !recorded {
            // Write inherited settings before the child record so windows see them when starting
            // the child.
            if authority.inherit_subagent_limits {
                store.write_subagent_limit(child, &store.read_subagent_limit(identity)?)?;
            }
            if !path_access.grants.is_empty() {
                store.write_path_access(child, &path_access)?;
            }
            store.write_chat_name(child, request.title)?;
            if request.lands_itself {
                store.write_chat_auto_merge(child, true)?;
            }
            if let Some(allowed) = coordinator_models {
                store.write_coordinator_setting(
                    child,
                    &CoordinatorSetting {
                        enabled: true,
                        inherit_subagent_limits: authority.inherit_subagent_limits,
                        allowed,
                        set_by: CoordinatorSetter::Parent {
                            chat: identity.to_owned(),
                        },
                    },
                )?;
            }
            store.write_child_setting(
                child,
                &ChildSetting {
                    lands_itself: request.lands_itself,
                    ..ChildSetting::new(identity, request.gate_mode, request.keep)
                },
            )?;
        }
        create_dormant_prepared_chat_idempotent(
            &workspace.canonical_root,
            store,
            match &existing {
                Some(header) => header.chat,
                None => next_chat_number(store)?,
            },
            agent,
            opening,
            child,
            &start,
            &base_branch,
            Some(PreparedChatOrigin::Chat(identity)),
        )?;
        self.note(format!(
            "Started [a child chat](chat:{child}) on {} at {}, gate mode {}{}.",
            request.model,
            short_oid(&start),
            request.gate_mode.key(),
            if request.lands_itself {
                ", landing its own work on canonical"
            } else {
                ""
            }
        ));
        let _ = crate::diagnostic_line(format!(
            "mutator_coordinator_child_spawned chat={identity} child={child}\n"
        ));
        let measured = if request.lands_itself {
            format!(
                "canonical's branch {base_branch}. It lands its own accepted work there by auto \
                 merge while this chat's auto merge mode is in effect; once it landed, take it in \
                 by merging canonical"
            )
        } else if workspace.has_worktree() {
            format!("this chat's branch {base_branch}")
        } else {
            format!(
                "this chat's branch {base_branch}, which begins when you open this chat's \
                 SeedDesk worktree with open_worktree; open it before merging the child's work"
            )
        };
        Ok(VmPortalReply::new(
            VmPortalOutcome::Ok,
            format!(
                "Started child chat {child} on {} at commit {start}, measured against \
                 {measured}. A Mutator window sends its opening at once. Its agent \
                 reports with report_to_coordinator, which reaches you as a message from the \
                 Mutator; wait for child news with park_until_children, which takes no identities.",
                request.model
            ),
            json!({
                "tool": "spawn_child",
                "chat": child,
                "start_commit": start,
                "base_branch": base_branch,
                "gate_mode": request.gate_mode,
                "lands_itself": request.lands_itself,
            }),
        ))
    }

    fn report_to_coordinator(
        &mut self,
        store: &ChatStore,
        identity: &str,
        request: ReportRequest<'_>,
    ) -> Result<VmPortalReply> {
        let ReportRequest {
            mode,
            interim,
            reviewed_revision,
            commit,
            repositories,
            diagnostics,
            summary,
            verified,
            open_risks,
        } = request;
        let setting = store.read_child_setting(identity)?.context(
            "No coordinator started this chat, so there is nobody to report to; say what you \
             did in your answer instead.",
        )?;
        let workspace = self.host.session.workspace.clone();
        let reviewed_revision = reviewed_revision
            .map(|revision| {
                existing_commit(&workspace.canonical_root, revision)?
                    .with_context(|| format!("There is no reviewed revision {revision}."))
            })
            .transpose()?;
        let (commit, accepted) = if mode == crate::ChildReportMode::FindingsOnly {
            (None, false)
        } else {
            let commit = commit.context("An implementation report requires commit.")?;
            let commit = existing_commit(&workspace.canonical_root, commit)?
                .with_context(|| format!("There is no commit {commit}."))?;
            let build = self.host.session.build_broker.build_state();
            let exact_receipt = build.attestation.as_ref().filter(|receipt| {
                repositories.iter().all(|part| {
                    receipt.repositories.iter().any(|(repository, oid)| {
                        repository == &part.repository && oid == &part.commit
                    })
                })
            });
            if workspace.has_worktree() {
                let branch = format!("refs/heads/{}", workspace.branch);
                ensure!(checkout_git_status(&workspace.canonical_root,
                &["merge-base", "--is-ancestor", &commit, &branch],
                "check that the reported commit is on this chat's branch")?,
                "Commit {commit} is not on this chat's branch {}; commit the work here and report that commit.", workspace.branch);
            } else {
                let context = exact_receipt
                    .map(|receipt| receipt.head_oid.as_str())
                    .unwrap_or(&workspace.base_oid);
                ensure!(
                !repositories.is_empty(),
                "An app-only report names at least one asset repository commit and the allowed SeedDesk context {context}."
            );
                ensure!(commit == context,
                "An app-only report names its accepted SeedDesk context, or its recorded base when no exact app acceptance exists: {context}.");
            }
            validate_repository_commits(&workspace, repositories)?;
            let accepted = exact_receipt.is_some_and(|receipt| receipt.head_oid == commit);
            if setting.gate_mode == ChildGateMode::Mandatory {
                ensure!(
                    accepted,
                    "Your coordinator chose mandatory gates, and this chat's final clean-commit \
                 make check has not accepted commit {commit}. Run make check on exactly that \
                 commit, then report it."
                );
            }
            (Some(commit), accepted)
        };
        let mut report = ChildReport {
            evidence_manifest: None,
            mode,
            interim,
            reviewed_revision,
            repositories: repositories.to_vec(),
            commit: commit.clone(),
            summary: summary.to_owned(),
            verified: verified.to_owned(),
            open_risks: open_risks.to_owned(),
            accepted,
            reported_unix_ms: crate::now_unix_ms().max(
                store
                    .read_child_report(identity)?
                    .map_or(0, |earlier| earlier.reported_unix_ms.saturating_add(1)),
            ),
        };
        report.validate()?;
        report.evidence_manifest = crate::retain_child_diagnostics(
            &store.shared_state_directory,
            &workspace.path,
            identity,
            diagnostics,
        )?
        .map(|path| path.to_string_lossy().into_owned());
        // Clears the integrated mark so a window cannot archive the child based on an earlier
        // merge.
        store.write_child_report(identity, &report)?;
        let mut detail = if let Some(commit) = &commit {
            self.note(format!(
                "Reported commit {} to [the coordinator that started this chat](chat:{}).",
                short_oid(commit),
                setting.parent
            ));
            format!(
                "Your report is recorded, and your coordinator is told. It merges commit {} into \
                 its own branch. Report again after any later commit you want merged.",
                short_oid(commit)
            )
        } else {
            self.note(format!(
                "Reported a completed review to [the coordinator that started this chat](chat:{}). Nothing is offered for merging.",
                setting.parent
            ));
            "Your completed review is recorded, and your coordinator is told. Nothing is offered for merging.".to_owned()
        };
        if interim {
            detail.push_str(" This is an interim checkpoint: integration will not automatically archive this chat. Report again with interim false when the remaining work is finished.");
        }
        Ok(VmPortalReply::new(
            VmPortalOutcome::Ok,
            detail,
            json!({
                "tool": "report_to_coordinator",
                "mode": mode,
                "interim": interim,
                "commit": commit,
                "reviewed_revision": report.reviewed_revision,
                "merge_offered": !report.is_findings_only(),
                "accepted": accepted,
                "evidence_manifest": report.evidence_manifest,
                "parent": setting.parent,
            }),
        ))
    }

    /// Delivers new child reports to this chat's agent, records which reported commits this branch
    /// now holds (so the window can archive those children), and notifies the agent once per
    /// person-taken-over child.
    pub(in crate::host::runtime) fn poll_children(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        if self.shutdown_requested_at.is_some()
            || self.transcript_durability_frozen
            || now < self.next_children_poll
        {
            return;
        }
        self.next_children_poll = now + CHILD_REPORT_POLL;
        let result = self.follow_children();
        self.children_retry = result.is_err();
        if let Err(error) = result {
            let _ = crate::diagnostic_line(format!(
                "mutator_coordinator_children_failed chat={} reason={}\n",
                self.host.session.workspace.identity,
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
    }

    fn follow_children(&mut self) -> Result<()> {
        let store = self.host.session.ownership.store.clone();
        let identity = self.own_identity();
        if store.read_coordinator_setting(&identity)?.is_none() {
            return Ok(());
        }
        let workspace = self.host.session.workspace.clone();
        let mut unintegrated = Vec::new();
        for child in self.own_children()? {
            let Some(setting) = store.read_child_setting(&child)? else {
                continue;
            };
            if setting.is_taken_over() && !setting.takeover_told && !self.waiting_for_children() {
                self.tell_takeover(&store, &child, setting.taken_over.unwrap())?;
            }
            if let Some(at) = setting.returned {
                self.tell_return(&store, &child, at)?;
            }
            let Some(report) = store.read_child_report(&child)? else {
                continue;
            };
            if workspace.has_worktree()
                && report.commit.is_some()
                && !report.is_integrated(&setting)
            {
                unintegrated.push((child.clone(), report.clone()));
            }
            // The named wait owns this report's delivery, including while
            // its request still waits for the window's first observation.
            if self.waiting_for_children()
                || self.waiting_for_named_child(&child)
                || setting.acknowledged == Some(report.reported_unix_ms)
            {
                continue;
            }
            self.hand_report(&store, &child, &report, &setting)?;
        }
        let integrated = self
            .child_integration
            .integrated(&workspace, &unintegrated)?;
        for (child, report) in &unintegrated {
            if integrated.contains(child) && store.mark_child_report_integrated(child, report)? {
                self.revision = self.revision.wrapping_add(1).max(1);
            }
        }
        Ok(())
    }

    fn tell_takeover(&mut self, store: &ChatStore, child: &str, at: u64) -> Result<()> {
        self.instruct_own_agent(
            crate::host::wake::WakeCause::ChildChange,
            &format!("child-taken-over:{child}:{at}"),
            &format!(
                "The person wrote into [a chat this one started](chat:{child}), which takes it \
                 out of this chat's control until the person gives it back with Give back to \
                 Coordinator in its row menu. This chat can no longer archive it, stop \
                 it or change its settings, and no Mutator window archives it for you once its \
                 work is integrated. Its reports still reach you, and you can still merge its \
                 branch and write to it with message_chat."
            ),
        )?;
        store.change_child_setting(child, |setting| {
            if setting.taken_over == Some(at) {
                setting.takeover_told = true;
            }
        })?;
        Ok(())
    }

    fn tell_return(&mut self, store: &ChatStore, child: &str, at: u64) -> Result<()> {
        self.instruct_own_agent(
            crate::host::wake::WakeCause::ChildChange,
            &format!("child-returned:{child}:{at}"),
            &format!(
                "The person gave [child chat](chat:{child}) back to this coordinator. \
                You can again stop it, archive it and change its gate and coordinator settings. \
                Mutator again follows your start and archive requests and its existing \
                integration preferences. Writing into it again takes control back for the person. \
                Read fleet_status for its current work and settings."
            ),
        )?;
        store.change_child_setting(child, |setting| {
            if setting.returned == Some(at) {
                setting.returned = None;
            }
        })?;
        Ok(())
    }

    fn hand_report(
        &mut self,
        store: &ChatStore,
        child: &str,
        report: &ChildReport,
        setting: &ChildSetting,
    ) -> Result<()> {
        let item = report_item(child, report);
        let text = report_message(child, report, setting);
        self.instruct_own_agent(crate::host::wake::WakeCause::ChildChange, &item, &text)?;
        store.change_child_setting(child, |setting| {
            setting.acknowledged = Some(report.reported_unix_ms);
            // An interim report leaves the child working on the rest.
            setting.rest_told |= !report.interim;
        })?;
        Ok(())
    }
}

/// The durable item a child's report is handed to its coordinator's agent
/// under, so the same report is never handed twice, across restarts too.
pub(in crate::host::runtime) fn report_item(child: &str, report: &ChildReport) -> String {
    format!("child-report:{child}:{}", report.reported_unix_ms)
}

pub(in crate::host::runtime) fn report_message(
    child: &str,
    report: &ChildReport,
    setting: &ChildSetting,
) -> String {
    let mut text = crate::children_wait::report_text(child, report, setting.lands_itself);
    text.push_str(if setting.is_taken_over() {
        "\nPlease leave the chat to the person, who took it over."
    } else if report.interim {
        "\nKeep the child available for its remaining work."
    } else {
        "\nArchive the child with archive_child once you no longer need it."
    });
    text
}

fn validate_repository_commits(
    workspace: &crate::ChatWorkspace,
    parts: &[crate::ChildRepositoryCommit],
) -> Result<()> {
    if parts.is_empty() {
        return Ok(());
    }
    let locations = crate::asset_repository_locations()
        .context("The asset repository configuration is unavailable.")?;
    let repositories = workspace.asset_repositories(&locations);
    let branch = format!("refs/heads/{}", workspace.branch);
    for part in parts {
        let repository = repositories
            .iter()
            .find(|repository| repository.name.as_str() == part.repository)
            .with_context(|| {
                format!(
                    "Asset repository {} is not configured or opened by this chat.",
                    part.repository
                )
            })?;
        let commit = existing_commit(&repository.clone, &part.commit)?.with_context(|| {
            format!(
                "There is no commit {} in asset repository {}.",
                part.commit, part.repository
            )
        })?;
        ensure!(
            checkout_git_status(
                &repository.clone,
                &["merge-base", "--is-ancestor", &commit, &branch],
                "check the child's asset repository commit"
            )?,
            "Commit {} is not on this chat's branch in asset repository {}.",
            part.commit,
            part.repository
        );
    }
    Ok(())
}

/// Branch tips a child's report was last checked against: this chat's canonical branch and (once
/// the SeedDesk commit is found) each named asset-repo branch, where `None` means the branch does
/// not exist.
#[derive(Clone, Debug, PartialEq, Eq)]
struct IntegrationTips {
    seeddesk: Option<String>,
    apps: BTreeMap<String, Option<String>>,
}

/// Caches negative integration results keyed by branch tips read directly from ref files without
/// spawning Git, re-checking only when a tip moves or the report changes and batching children
/// sharing a SeedDesk tip into one Git process; unreadable tips are not cached.
#[derive(Debug, Default)]
pub struct ChildIntegrationMemory {
    references: Option<crate::ReferenceFiles>,
    missing: BTreeMap<String, (ChildReport, IntegrationTips)>,
}

impl ChildIntegrationMemory {
    fn integrated(
        &mut self,
        workspace: &crate::ChatWorkspace,
        reports: &[(String, ChildReport)],
    ) -> Result<BTreeSet<String>> {
        self.missing
            .retain(|child, _| reports.iter().any(|(reported, _)| reported == child));
        let mut integrated = BTreeSet::new();
        if reports.is_empty() {
            return Ok(integrated);
        }
        let branch = format!("refs/heads/{}", workspace.branch);
        let seeddesk = self.seeddesk_tip(workspace, &branch);
        let mut repositories = None;
        let mut stale = Vec::new();
        for (child, report) in reports {
            let unchanged = match (self.missing.get(child), &seeddesk) {
                (Some((known, tips)), Some(seeddesk)) if known == report => {
                    tips.seeddesk == *seeddesk
                        && tips.apps.iter().all(|(name, tip)| {
                            app_tip(workspace, &mut repositories, name, &branch).as_ref()
                                == Some(tip)
                        })
                }
                _ => false,
            };
            if !unchanged {
                stale.push((child, report));
            }
        }
        if stale.is_empty() {
            return Ok(integrated);
        }
        let commits = stale
            .iter()
            .filter_map(|(_, report)| report.commit.clone())
            .collect::<Vec<_>>();
        let held = commits_on_branch(&workspace.canonical_root, &commits, &branch)?;
        for (child, report) in stale {
            let mut apps = Some(BTreeMap::new());
            let holds = report
                .commit
                .as_ref()
                .is_some_and(|commit| held.contains(commit))
                && app_parts_integrated(workspace, &mut repositories, report, &branch, &mut apps)?;
            if holds {
                self.missing.remove(child);
                integrated.insert(child.clone());
                continue;
            }
            match (&seeddesk, apps) {
                (Some(seeddesk), Some(apps)) => {
                    let tips = IntegrationTips {
                        seeddesk: seeddesk.clone(),
                        apps,
                    };
                    self.missing.insert(child.clone(), (report.clone(), tips));
                }
                _ => {
                    self.missing.remove(child);
                }
            }
        }
        Ok(integrated)
    }

    fn seeddesk_tip(
        &mut self,
        workspace: &crate::ChatWorkspace,
        branch: &str,
    ) -> Option<Option<String>> {
        let references = self.references.get_or_insert_with(|| {
            crate::ReferenceFiles::new(&workspace.common_git_directory, None)
        });
        references.resolve(branch).ok()
    }
}

/// The asset repositories this chat knows, read once per poll that needs them.
type KnownRepositories = Option<Option<Vec<crate::AssetRepository>>>;

fn known_repositories<'a>(
    workspace: &crate::ChatWorkspace,
    repositories: &'a mut KnownRepositories,
) -> Option<&'a [crate::AssetRepository]> {
    repositories
        .get_or_insert_with(|| {
            crate::asset_repository_locations()
                .map(|locations| workspace.asset_repositories(&locations))
        })
        .as_deref()
}

fn app_tip(
    workspace: &crate::ChatWorkspace,
    repositories: &mut KnownRepositories,
    name: &str,
    branch: &str,
) -> Option<Option<String>> {
    let repository = known_repositories(workspace, repositories)?
        .iter()
        .find(|repository| repository.name.as_str() == name)?;
    crate::ReferenceFiles::of_checkout(&repository.clone)
        .and_then(|mut references| references.resolve(branch))
        .ok()
}

/// Whether `branch` holds every asset repository commit `report` names,
/// recording in `apps` each tip that was compared, or leaving `None` there
/// once one could not be read.
fn app_parts_integrated(
    workspace: &crate::ChatWorkspace,
    repositories: &mut KnownRepositories,
    report: &ChildReport,
    branch: &str,
    apps: &mut Option<BTreeMap<String, Option<String>>>,
) -> Result<bool> {
    if report.repositories.is_empty() {
        return Ok(true);
    }
    let Some(known) = known_repositories(workspace, repositories) else {
        return Ok(false);
    };
    let known = known.to_vec();
    for part in &report.repositories {
        let Some(repository) = known
            .iter()
            .find(|repository| repository.name.as_str() == part.repository)
        else {
            return Ok(false);
        };
        match app_tip(workspace, repositories, &part.repository, branch) {
            Some(tip) => {
                if let Some(apps) = apps {
                    apps.insert(part.repository.clone(), tip);
                }
            }
            None => *apps = None,
        }
        if existing_commit(&repository.clone, branch)?.is_none()
            || existing_commit(&repository.clone, &part.commit)?.is_none()
            || !checkout_git_status(
                &repository.clone,
                &["merge-base", "--is-ancestor", &part.commit, branch],
                "check the parent's asset repository integration",
            )?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Batches containment via `git rev-list` (commits reachable from inputs but not branch are
/// missing); if any unknown commit makes Git refuse the whole batch, falls back to checking each
/// commit individually to preserve per-commit error messages.
fn commits_on_branch(
    repository: &std::path::Path,
    commits: &[String],
    branch: &str,
) -> Result<BTreeSet<String>> {
    let ask_each = || -> Result<BTreeSet<String>> {
        let mut held = BTreeSet::new();
        for commit in commits {
            if checkout_git_status(
                repository,
                &["merge-base", "--is-ancestor", commit, branch],
                "check the child's reported commit",
            )? {
                held.insert(commit.clone());
            }
        }
        Ok(held)
    };
    if commits.len() < 2 {
        return ask_each();
    }
    let mut arguments = vec!["rev-list"];
    arguments.extend(commits.iter().map(String::as_str));
    arguments.extend(["--not", branch, "--"]);
    match crate::checkout_git_stdout(
        repository,
        &arguments,
        "check the children's reported commits",
    ) {
        Ok(lacking) => {
            let lacking = lacking.lines().collect::<BTreeSet<_>>();
            Ok(commits
                .iter()
                .filter(|commit| !lacking.contains(commit.as_str()))
                .cloned()
                .collect())
        }
        Err(_) => ask_each(),
    }
}

#[cfg(test)]
fn report_is_integrated(
    workspace: &crate::ChatWorkspace,
    report: &ChildReport,
    branch: &str,
) -> Result<bool> {
    assert_eq!(branch, format!("refs/heads/{}", workspace.branch));
    if report.commit.is_none() {
        return Ok(false);
    }
    let reports = [("child".to_owned(), report.clone())];
    Ok(ChildIntegrationMemory::default()
        .integrated(workspace, &reports)?
        .contains("child"))
}

struct ReportRequest<'a> {
    mode: crate::ChildReportMode,
    interim: bool,
    reviewed_revision: Option<&'a str>,
    commit: Option<&'a str>,
    repositories: &'a [crate::ChildRepositoryCommit],
    diagnostics: &'a [crate::DiagnosticDeclaration],
    summary: &'a str,
    verified: &'a str,
    open_risks: &'a str,
}

struct SpawnRequest<'a> {
    child: &'a str,
    title: &'a str,
    opening: &'a str,
    model: &'a str,
    start_commit: Option<&'a str>,
    gate_mode: ChildGateMode,
    coordinator_models: Option<&'a BTreeSet<String>>,
    keep: bool,
    lands_itself: bool,
    path_access: &'a [crate::coordinator_tools::ChildPathAccess],
}

/// Resolves requested path grants for a child using the same rules as user grants, attenuated so a
/// coordinator can never grant its child paths or permissions its own agent lacks.
fn child_path_access(
    store: &ChatStore,
    parent: &str,
    workspace: &crate::ChatWorkspace,
    requested: &[crate::coordinator_tools::ChildPathAccess],
) -> Result<crate::ChatPathAccess> {
    if requested.is_empty() {
        return Ok(crate::ChatPathAccess::default());
    }
    let own = store.effective_path_access(parent)?;
    let mut grants: Vec<crate::PathGrant> = Vec::with_capacity(requested.len());
    for entry in requested {
        let (path, kind) = crate::resolve_chat_path_grant(
            &entry.path,
            entry.access,
            &workspace.canonical_root,
            &workspace.common_git_directory,
        )
        .with_context(|| format!("path_access cannot give the child {}", entry.path))?;
        let Some(held) = crate::effective_access_within(&own, &path) else {
            bail!(
                "This chat has no access to {} itself, so it cannot give it to a child.",
                path.display()
            );
        };
        let less_message = || {
            format!(
                "This chat may only read {}, or something it was given inside it, so a child \
                 it starts may only read it too. Give it for reading, or name the folders \
                 inside it that this chat may write.",
                path.display()
            )
        };
        ensure!(entry.access <= held, "{}", less_message());
        ensure!(
            entry.access != crate::PathAccess::ReadWrite || !shares_a_place_with_less(&own, &path),
            "{}",
            less_message()
        );
        ensure!(
            !grants.iter().any(|grant| grant.path == path),
            "path_access names {} more than once.",
            path.display()
        );
        grants.push(crate::PathGrant {
            path,
            kind,
            access: entry.access,
            granted_by: crate::PathGrantSetter::Parent {
                chat: parent.to_owned(),
            },
        });
    }
    let access = crate::ChatPathAccess { grants };
    access.validate()?;
    Ok(access)
}

/// Checks by `(dev, ino)` whether `path` has less than RW access in `own` (closing case-folding,
/// hard links, and bind mounts) via `effective_access_within`'s innermost-entry rule (least access
/// on ties; read-only children of `path` also lower it). Returns `true` if `path` cannot be stat'd;
/// skips missing entries/ancestors since they are not bound into the sandbox.
fn shares_a_place_with_less(own: &[crate::EffectivePathGrant], path: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let identity = |target: &std::path::Path| {
        std::fs::metadata(target)
            .ok()
            .map(|metadata| (metadata.dev(), metadata.ino()))
    };
    let Some(path_id) = identity(path) else {
        return true;
    };
    if !own
        .iter()
        .any(|grant| grant.access == Some(crate::PathAccess::Read))
    {
        return false;
    }
    let entry_ids: Vec<(crate::PathAccess, &std::path::Path, (u64, u64))> = own
        .iter()
        .filter_map(|grant| {
            let access = grant.access?;
            let id = identity(&grant.path)?;
            Some((access, grant.path.as_path(), id))
        })
        .collect();
    for ancestor in path.ancestors() {
        let Some(ancestor_id) = identity(ancestor) else {
            continue;
        };
        let matched = entry_ids
            .iter()
            .filter(|(_, _, id)| *id == ancestor_id)
            .map(|(access, _, _)| *access)
            .min();
        if let Some(access) = matched {
            if access < crate::PathAccess::ReadWrite {
                return true;
            }
            break;
        }
    }
    entry_ids.iter().any(|(access, entry_path, _)| {
        *access == crate::PathAccess::Read
            && entry_path
                .ancestors()
                .skip(1)
                .any(|ancestor| identity(ancestor) == Some(path_id))
    })
}

/// The coordinator keys of `models`, each of which `authority` must allow:
/// a coordinator gives its child no model it does not have itself.
fn allowed_subset(
    authority: &CoordinatorSetting,
    models: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    let mut allowed = BTreeSet::new();
    for model in models {
        let key = PickerChoice::of_agent(parse_prepared_chat_model(model)?)
            .key()
            .to_owned();
        if !authority.allows(&key) {
            bail!(
                "This coordinator may not give {model} to a child: it may start chats only on {}.",
                authority
                    .allowed
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        allowed.insert(key);
    }
    Ok(allowed)
}

/// The number the next chat in the store takes: one past the highest any
/// chat's header names, as a window would give it.
fn next_chat_number(store: &ChatStore) -> Result<u64> {
    let mut highest = 0_u64;
    for (_, path) in store.scan_chat_logs()? {
        if let Ok(Some(header)) = open_chat_log_header(&path) {
            highest = highest.max(header.chat);
        }
    }
    Ok(highest.saturating_add(1))
}

#[cfg(test)]
#[path = "children_tests.rs"]
mod tests;
