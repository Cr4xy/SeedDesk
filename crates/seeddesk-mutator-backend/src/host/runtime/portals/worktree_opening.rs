use super::super::ChatHostRuntime;
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};
use crate::worktree_opening::{
    app_opened_reply, opened_reply, SandboxRefresh, MAX_PENDING_OPENINGS,
};
use crate::{
    asset_repository_locations, bounded_chat_control_text, diagnostic_line,
    resolve_asset_repository, ChatWorkspace, ChatWorktreeRecord, WorkspaceLayout,
    MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES, SEEDDESK_REPOSITORY_NAME,
};
use anyhow::{bail, Context, Result};
use serde_json::json;

impl ChatHostRuntime {
    pub(in crate::host::runtime) fn poll_worktree_openings(&mut self) {
        let Some(openings) = self
            .host
            .session
            .build_broker
            .vm_gateway()
            .worktree_openings
            .clone()
        else {
            return;
        };
        for _ in 0..MAX_PENDING_OPENINGS {
            let Some(request) = openings.take() else {
                break;
            };
            let reply = self
                .open_worktree(&request.repository)
                .unwrap_or_else(|error| {
                    VmPortalReply::new(
                        VmPortalOutcome::Refused,
                        bounded_chat_control_text(
                            &format!("No worktree was opened: {error:#}"),
                            MAX_CHAT_CONTROL_RECEIPT_TEXT_BYTES,
                        ),
                        json!({"tool": "open_worktree", "repository": request.repository}),
                    )
                });
            let _ = request.reply.try_send(reply);
        }
    }

    /// Open or return this chat's worktree in repository. Persists the target commit before
    /// creation so crash recovery resumes at the same commit rather than advancing to newer
    /// canonical.
    pub(in crate::host::runtime) fn open_worktree(
        &mut self,
        repository: &str,
    ) -> Result<VmPortalReply> {
        if let Some(reason) = crate::coordination::quarantine_refusal(
            &self.host.session.ownership.store,
            &self.host.session.workspace.identity,
        ) {
            bail!(reason);
        }
        if !repository.eq_ignore_ascii_case(SEEDDESK_REPOSITORY_NAME) {
            return self.open_app_worktree(repository);
        }
        let workspace = &self.host.session.workspace;
        if workspace.has_worktree() {
            return Ok(opened_reply(
                SEEDDESK_REPOSITORY_NAME,
                &workspace.path,
                &workspace.branch,
                &workspace.base_branch,
                &workspace.base_oid,
                true,
            ));
        }
        if workspace.layout != WorkspaceLayout::Workspace {
            bail!("this chat's worktree is missing; the chat cannot open another one");
        }
        let store = self.host.session.ownership.store.clone();
        let identity = workspace.identity.clone();
        let recorded = store
            .read_chat_worktrees(&identity)
            .context("read which worktree this chat opened")?;
        let record = match recorded.repository(SEEDDESK_REPOSITORY_NAME) {
            Some(record) => record.clone(),
            None => {
                // Child chats start at the parent commit/branch frozen in their header; all other
                // chats start at canonical's newest commit regardless of what their header recorded
                // at creation.
                let (start, base_branch) = if workspace.parent_chat().is_some() {
                    (workspace.base_oid.clone(), workspace.base_branch.clone())
                } else {
                    let (_, start, base_branch) =
                        ChatWorkspace::canonical_base(&workspace.canonical_root)?;
                    (start, base_branch)
                };
                let record = ChatWorktreeRecord {
                    repository: SEEDDESK_REPOSITORY_NAME.to_owned(),
                    start_oid: start.clone(),
                    base_branch,
                    base_oid: start,
                    opened: false,
                };
                store
                    .write_chat_worktree(&identity, &record)
                    .context("record the worktree this chat asked for")?;
                record
            }
        };
        let mut opened = if record.opened {
            // The record is ahead of this host: take the worktree up as the
            // next host would.
            ChatWorkspace::attach_or_materialize_directory(
                &workspace.canonical_root,
                self.host.session.id,
                &identity,
                &workspace.directory,
                &workspace.branch,
                &workspace.base_branch,
                &workspace.base_oid,
                Some(&record),
            )?
        } else {
            workspace.open_worktree_at(&record.start_oid, &record.base_branch, &record.base_oid)?
        };
        if !record.opened {
            store
                .write_chat_worktree(
                    &identity,
                    &ChatWorktreeRecord {
                        opened: true,
                        ..record
                    },
                )
                .context("record the opened worktree")?;
        }
        // The SeedDesk worktree opens beside whatever asset repository
        // worktrees the chat already has.
        opened.app_worktrees = workspace.app_worktrees.clone();
        let reply = opened_reply(
            SEEDDESK_REPOSITORY_NAME,
            &opened.path,
            &opened.branch,
            &opened.base_branch,
            &opened.base_oid,
            false,
        );
        self.host.session.adopt_opened_worktree(opened);
        self.revision = self.revision.wrapping_add(1).max(1);
        // Every window shows the chat's worktree and base; this one changed
        // outside them all.
        store.publish_chat_change(&identity);
        let _ = diagnostic_line(format!(
            "mutator_chat_worktree_opened chat={identity} repository={SEEDDESK_REPOSITORY_NAME}\n"
        ));
        Ok(reply)
    }

    /// Open or return this chat's worktree in the asset repository under requested. Persists the
    /// target commit before creation so crash recovery finishes at the same commit.
    fn open_app_worktree(&mut self, requested: &str) -> Result<VmPortalReply> {
        let workspace = &self.host.session.workspace;
        if workspace.layout != WorkspaceLayout::Workspace {
            bail!(
                "this chat was created before workspaces, so its directory is its SeedDesk \
                 worktree and it cannot open another. Start a new chat to work in an app \
                 repository"
            );
        }
        let locations = asset_repository_locations()
            .context("the asset repositories of this user cannot be found")?;
        let store = self.host.session.ownership.store.clone();
        let identity = workspace.identity.clone();
        let recorded = store
            .read_chat_worktrees(&identity)
            .context("read which worktrees this chat opened")?;
        let repository = resolve_asset_repository(&locations, requested, &recorded)?;
        let name = repository.name.to_string();
        if let Some(open) = workspace.app_worktree(&name) {
            let open = open.clone();
            let branch = workspace.branch.clone();
            let parent = workspace.parent_chat().map(str::to_owned);
            let refresh = self.sandbox_refresh_for(&name);
            return Ok(app_opened_reply(
                &open,
                &branch,
                parent.as_deref(),
                true,
                refresh,
            ));
        }
        let record = match recorded.repository(&name) {
            Some(record) => record.clone(),
            None => {
                let record = workspace.app_worktree_request(&repository)?;
                store
                    .write_chat_worktree(&identity, &record)
                    .context("record the worktree this chat asked for")?;
                record
            }
        };
        let opened = workspace.materialize_app_worktree(&locations, &repository, &record)?;
        if !record.opened {
            store
                .write_chat_worktree(
                    &identity,
                    &ChatWorktreeRecord {
                        opened: true,
                        ..record
                    },
                )
                .context("record the opened worktree")?;
        }
        let parent = workspace.parent_chat().map(str::to_owned);
        let mut updated = workspace.clone();
        updated.app_worktrees.push(opened.clone());
        if let Err(error) = updated.write_workspace_files() {
            let _ = diagnostic_line(format!(
                "mutator_workspace_files_unwritten chat={identity} error={:?}\n",
                format!("{error:#}")
            ));
        }
        self.host.session.adopt_opened_worktree(updated);
        self.revision = self.revision.wrapping_add(1).max(1);
        store.publish_chat_change(&identity);
        let _ = diagnostic_line(format!(
            "mutator_chat_worktree_opened chat={identity} repository={name}\n"
        ));
        let refresh = self.sandbox_refresh_for(&name);
        Ok(app_opened_reply(
            &opened,
            &self.host.session.workspace.branch,
            parent.as_deref(),
            false,
            refresh,
        ))
    }

    /// Running sandboxes only see clones present at startup, so opening a new repo requires a
    /// restart or next-turn sandbox.
    fn sandbox_refresh_for(&mut self, repository: &str) -> SandboxRefresh {
        if self
            .host
            .session
            .agent_asset_repositories
            .contains(repository)
        {
            return SandboxRefresh::None;
        }
        let _ = diagnostic_line(format!(
            "mutator_chat_worktree_unmounted chat={} repository={repository}\n",
            self.host.session.workspace.identity
        ));
        if self.core.agent.model().is_none() {
            return SandboxRefresh::NextTurn;
        }
        self.host.session.unmounted_asset_repository = Some(repository.to_owned());
        self.revision = self.revision.wrapping_add(1).max(1);
        SandboxRefresh::AgentRestart
    }
}
