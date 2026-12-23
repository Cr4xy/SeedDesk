//! Child news uses the landing park's lifecycle, durability and window graph.
use super::*;
use crate::children_wait::{ChildChange, Counts};
use crate::ChatStore;

/// What the item of a children wait's own resume begins with. A child's
/// report or takeover that ended the wait is its resume instead.
pub(in crate::host::runtime) const CHILDREN_RESUME_ITEM_PREFIX: &str = "children-wait-resume:";

const NO_WAITABLE_CHILDREN: &str = "There are no child chats left to wait for. Review the reports and finish any remaining work. If your parent asked you to hold for instructions, use park_until_coordinator.";

impl ChatHostRuntime {
    pub(in crate::host::runtime) fn waiting_for_children(&self) -> bool {
        self.suspension
            .landing()
            .is_some_and(|wait| wait.durable.children)
            || self
                .suspension
                .pending_landing()
                .is_some_and(|wait| wait.children)
    }

    pub(super) fn children_wait_wire(&self, parked: bool) -> LandingWaitWire {
        let store = &self.host.session.ownership.store;
        let mut chats = self.own_children().unwrap_or_default();
        chats.sort();
        // Only a child that can still bring news is watched, so a rest or
        // report of every watched chat reaches the wait. A read failure keeps
        // the edge conservatively.
        chats
            .retain(|chat| crate::children_wait::child_may_bring_news(store, chat).unwrap_or(true));
        LandingWaitWire {
            coordinator: false,
            children: true,
            parked,
            wake_on: WakeOn::Any,
            until: crate::landing_wait::Until::Landed,
            chats: chats.iter().map(|chat| WaitedChat::waiting(chat)).collect(),
        }
    }

    /// The news every child has ready now, one change of each, up to what one wake hands over.
    /// Nothing waits for more news to arrive: the first change ends the wait.
    fn ready_child_changes(&self) -> Result<Vec<ChildChange>> {
        let store = &self.host.session.ownership.store;
        let mut children = self.own_children()?;
        children.sort();
        let mut changes = Vec::new();
        for chat in children {
            if changes.len() == crate::children_wait::MAX_CHILD_CHANGES_PER_WAKE {
                break;
            }
            let Some(setting) = store.read_child_setting(&chat)? else {
                continue;
            };
            if setting.is_taken_over() {
                if !setting.takeover_told {
                    changes.push(ChildChange::TakenOver { chat });
                }
                continue;
            }
            let report = store.read_child_report(&chat)?;
            let integrated = report
                .as_ref()
                .is_some_and(|report| report.is_integrated(&setting));
            let has_final_report = report.as_ref().is_some_and(|report| !report.interim);
            let report_is_review = report
                .as_ref()
                .is_some_and(|report| report.is_findings_only());
            if let Some(report) = report {
                if setting.acknowledged != Some(report.reported_unix_ms) {
                    changes.push(ChildChange::Report { chat, report });
                    continue;
                }
            }
            if store.read_chat_archived(&chat) {
                if !setting.archive_told
                    && !setting.archive_requested
                    && !integrated
                    && !report_is_review
                {
                    changes.push(ChildChange::Archived { chat });
                }
                continue;
            }
            if let Some(record) = self.suspension.reports().records.get(&chat) {
                if let Some(reason) = &record.stopped {
                    if reason.starts_with(crate::wait_graph::RING_REASON) {
                        changes.push(ChildChange::Stopped {
                            chat,
                            reason: reason.clone(),
                        });
                        continue;
                    }
                    if reason.starts_with(landing_wait::AGENT_STOPPED_REASON)
                        && !setting.rest_told
                        && !self.follow_up_on_its_way(&chat)
                    {
                        let reason = child_rest_cause(store, &chat, reason);
                        changes.push(ChildChange::Rest { chat, reason });
                    }
                } else if setting.rest_told && !has_final_report {
                    store.change_child_setting(&chat, |setting| setting.rest_told = false)?;
                }
            }
        }
        Ok(changes)
    }

    /// Add what became ready between the request and the end of the turn that made it.
    pub(super) fn gather_ready_child_news(&mut self) -> Result<()> {
        let changes = self.ready_child_changes()?;
        if !changes.is_empty() {
            let wait = self.suspension.landing_mut().context("no child wait")?;
            wait.durable.set_child_changes(changes);
        }
        Ok(())
    }

    /// Only an archive that happens during the wait is news to it. Older
    /// child records may predate archive receipts altogether.
    fn remember_existing_child_archives(&self) -> Result<()> {
        let store = &self.host.session.ownership.store;
        for chat in self.own_children()? {
            if store.read_chat_archived(&chat)
                && store
                    .read_child_setting(&chat)?
                    .is_some_and(|setting| !setting.archive_told)
            {
                store.change_child_setting(&chat, |setting| setting.archive_told = true)?;
            }
        }
        Ok(())
    }

    /// Whether a message this chat wrote to `chat` that starts its work is
    /// still on its way. Until it was taken, the child's rest is the one from
    /// before the follow-up and no news.
    fn follow_up_on_its_way(&self, chat: &str) -> bool {
        self.question_routing.outgoing.iter().any(|message| {
            message.chat == chat
                && message.options.delivery
                    != crate::question_routing::MessageDelivery::Informational
        })
    }

    /// Record a follow-up before writing it so the child rejoins watched news; informational
    /// updates are ignored.
    /// Prior window rest records are forgotten until a new rest arrives after the message is taken.
    pub(in crate::host::runtime) fn record_child_follow_up(
        &mut self,
        chat: &str,
        delivery: crate::question_routing::MessageDelivery,
    ) -> Result<()> {
        if delivery == crate::question_routing::MessageDelivery::Informational {
            return Ok(());
        }
        let store = &self.host.session.ownership.store;
        let own = self.own_identity();
        if !store
            .read_child_setting(chat)?
            .is_some_and(|setting| setting.parent == own && !setting.is_taken_over())
        {
            return Ok(());
        }
        store.change_child_setting(chat, |setting| setting.rest_told = false)?;
        self.suspension.reports_mut().records.remove(chat);
        Ok(())
    }

    fn has_waitable_children(&self) -> Result<bool> {
        self.has_waitable_children_from(self.own_children()?)
    }

    fn has_waitable_children_from(&self, children: Vec<String>) -> Result<bool> {
        let store = &self.host.session.ownership.store;
        for chat in &children {
            // A handed report or rest proves nothing is left to hear from an
            // open child, until a follow-up gives it work again.
            if crate::children_wait::child_may_bring_news(store, chat)? {
                return Ok(true);
            }
        }
        // Re-check membership to avoid a TOCTOU race where a new child is published after
        // enumeration.
        let mut current = store.coordinator_children(&self.own_identity())?;
        let mut before = children;
        current.sort();
        before.sort();
        Ok(current != before)
    }

    pub(super) fn answer_children_park(&mut self) -> Result<()> {
        if !self.conversation_is_saved()? {
            return Ok(());
        }
        // Even news already available uses the durable wake's receipt.
        // A tool answer alone cannot recover a handoff interrupted by a restart.
        self.remember_existing_child_archives()?;
        let changes = self.ready_child_changes()?;
        // Deliver pending news before deciding that the fleet has finished.
        if changes.is_empty() && !self.has_waitable_children()? {
            let pending = self.suspension.take_pending_landing().unwrap();
            let mut reply = landing_wait::refused(NO_WAITABLE_CHILDREN);
            reply.data["tool"] = json!(crate::coordinator_tools::CHILDREN_WAIT_TOOL);
            let _ = pending.reply.try_send(reply);
            self.revision = self.revision.wrapping_add(1).max(1);
            return Ok(());
        }
        let woke = (!changes.is_empty()).then_some(LandingWake::Landed);
        let model = self
            .host
            .session
            .runner
            .as_ref()
            .context("no requesting provider")?
            .identity
            .model;
        let mut durable = DurableLandingWait {
            coordinator: false,
            children: true,
            child_change: None,
            child_changes: Vec::new(),
            id: uuid::Uuid::new_v4().simple().to_string(),
            model,
            wake_on: WakeOn::Any,
            until: crate::landing_wait::Until::Landed,
            chats: Vec::new(),
            woke,
            restarted: false,
        };
        durable.set_child_changes(changes);
        self.commit_landing_admission(durable)
    }

    pub(super) fn follow_children_wait(&mut self) -> Result<()> {
        let changes = self.ready_child_changes()?;
        let woke = if !changes.is_empty() {
            Some(LandingWake::Landed)
        } else if !self.has_waitable_children()? {
            Some(LandingWake::Stopped)
        } else {
            None
        };
        if let Some(woke) = woke {
            let wait = self.suspension.landing_mut().unwrap();
            wait.durable.set_child_changes(changes);
            wait.durable.woke = Some(woke);
            let durable = wait.durable.clone();
            self.persist_landing_wait(&durable)?;
        }
        // A newly started child joins the window's wait graph on its next snapshot.
        self.revision = self.revision.wrapping_add(1).max(1);
        Ok(())
    }

    pub(super) fn children_continuation(
        &self,
        durable: &DurableLandingWait,
    ) -> Result<(String, String)> {
        let store = &self.host.session.ownership.store;
        let changes = durable.all_child_changes().collect::<Vec<_>>();
        let item = match changes.as_slice() {
            [ChildChange::Report { chat, report }] => {
                super::super::children::report_item(chat, report)
            }
            [ChildChange::TakenOver { chat }] => {
                format!("child-taken-over:{chat}:{}", durable.id)
            }
            _ => format!("{CHILDREN_RESUME_ITEM_PREFIX}{}", durable.id),
        };
        if let Some(text) = self.saved_wait_instruction(&item)? {
            return Ok((item, text));
        }
        let changed = match changes.as_slice() {
            [] => match durable.woke {
                Some(LandingWake::Person) => {
                    "The person wrote to this chat, ending the wait.".to_owned()
                }
                Some(LandingWake::Stopped) => NO_WAITABLE_CHILDREN.to_owned(),
                _ => "The Mutator wrote to this chat, ending the wait.".to_owned(),
            },
            [change] => child_change_text(store, change)?,
            changes => {
                let count = changes.len();
                let mut text = format!("{count} children have news. All of it follows.");
                for (index, change) in changes.iter().enumerate() {
                    let news = match change {
                        // An ordinary report message whose receipt a crash cut off.
                        ChildChange::Report { chat, report }
                            if self
                                .saved_wait_instruction(&super::super::children::report_item(
                                    chat, report,
                                ))?
                                .is_some() =>
                        {
                            format!("[Child chat](chat:{chat}) reported; that report is already in this conversation as its own message.")
                        }
                        change => child_change_text(store, change)?,
                    };
                    text.push_str(&format!("\n\n**{} of {count}:** {news}", index + 1));
                }
                text.push('\n');
                text
            }
        };
        Ok((item, format!("Mutator resumed this conversation from its wait for children.\n{}{changed}\n{}\nThe wait ended; call park_until_children again only while children still have work to finish.",
            if durable.restarted { "SeedDesk restarted while the chat waited.\n" } else { "" }, Counts::read(store, &self.own_identity())?.line())))
    }

    /// A named wait uses the same full report and receipt as ordinary child
    /// delivery. Those reports are its continuation; do not send a second
    /// summary of them. Other endings still carry their landing evidence.
    pub(super) fn named_children_continuation(
        &mut self,
        durable: &DurableLandingWait,
    ) -> Result<Option<String>> {
        let store = self.host.session.ownership.store.clone();
        let own = self.own_identity();
        let mut others = durable.clone();
        let mut delivered = false;
        for waited in &durable.chats {
            if waited.reported.is_none() && !waited.reviewed {
                continue;
            }
            let Some(setting) = store.read_child_setting(&waited.chat)? else {
                continue;
            };
            if setting.parent != own {
                continue;
            }
            others.chats.retain(|chat| chat.chat != waited.chat);
            delivered = true;
            let Some(report) = store.read_child_report(&waited.chat)? else {
                continue;
            };
            if setting.acknowledged == Some(report.reported_unix_ms) {
                continue;
            }
            let item = super::super::children::report_item(&waited.chat, &report);
            let text = super::super::children::report_message(&waited.chat, &report, &setting);
            self.queue_trusted_portal_continuation(durable.model, &item, &text, "child report")?;
            ChildChange::Report {
                chat: waited.chat.clone(),
                report,
            }
            .acknowledge(&store)?;
        }
        if delivered
            && durable.woke == Some(LandingWake::Landed)
            && others.chats.iter().all(|chat| {
                chat.landed.is_none()
                    && chat.reported.is_none()
                    && !chat.reviewed
                    && chat.stopped.is_none()
            })
        {
            // Reports queued by this handoff survive a restart. A report
            // handed in an earlier turn has no queued continuation: its
            // later integration still needs to end a named wait visibly.
            return if store.read_chat_queued(&own)?.is_empty() {
                Ok(Some(continuation(durable, &|chat| {
                    landing_wait::transcript_path(&store, chat)
                })))
            } else {
                Ok(None)
            };
        }
        let text = continuation(&others, &|chat| landing_wait::transcript_path(&store, chat));
        Ok(Some(if delivered {
            format!("The child reports are delivered as separate Mutator messages. This continuation covers the other named chats.\n{text}")
        } else {
            text
        }))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn test_install_children_wait(&mut self) -> Result<()> {
        self.remember_existing_child_archives()?;
        let durable = DurableLandingWait {
            coordinator: false,
            children: true,
            child_change: None,
            child_changes: Vec::new(),
            id: uuid::Uuid::new_v4().simple().to_string(),
            model: crate::AgentModel::first_offered(crate::Backend::Codex),
            wake_on: WakeOn::Any,
            until: crate::landing_wait::Until::Landed,
            chats: Vec::new(),
            woke: None,
            restarted: false,
        };
        self.host
            .session
            .ownership
            .store
            .write_landing_wait(&self.own_identity(), &durable)?;
        self.suspension
            .set_landing(Some(LandingWait::recovered(durable)))?;
        Ok(())
    }
}

/// What the coordinator is told of one child's change, with the whole report when it is one.
fn child_change_text(store: &ChatStore, change: &ChildChange) -> Result<String> {
    let ChildChange::Report { chat, report } = change else {
        return Ok(change.text());
    };
    let setting = store.read_child_setting(chat)?;
    let mut text = crate::children_wait::report_text(
        chat,
        report,
        setting.as_ref().is_some_and(|setting| setting.lands_itself),
    );
    if store.read_chat_archived(chat)
        && setting.is_some_and(|setting| {
            !setting.archive_requested
                && !report.is_findings_only()
                && !report.is_integrated(&setting)
        })
    {
        text.push_str("\nThis child was archived with its latest report still unmerged.");
    }
    Ok(text)
}

/// Extracts the specific cause for a child rest from the window's `stopped` reason, enriching a
/// plain rest with the child's open plan item count when any items remain open.
fn child_rest_cause(store: &ChatStore, chat: &str, stopped: &str) -> Option<String> {
    if let Some(error) = stopped.strip_prefix(crate::children_wait::PROVIDER_ERROR_REST_PREFIX) {
        let error = error.trim();
        if !error.is_empty() {
            return Some(landing_wait::reason_text(&format!(
                "provider error: {error}"
            )));
        }
    }
    if stopped == crate::children_wait::BACKGROUND_COMMAND_REST_REASON {
        return Some("a background command is still running".to_owned());
    }
    let plain = stopped == crate::children_wait::PLAIN_REST_REASON
        || matches!(
            stopped,
            "its agent stopped without committing anything"
                | "its agent stopped with uncommitted changes and no commit its gate accepted"
                | "its agent stopped without a commit its gate accepted"
        );
    if !plain {
        let bounded = landing_wait::reason_text(stopped);
        return (!bounded.is_empty()).then_some(bounded);
    }
    let open_plan_items = store
        .read_plan(chat)
        .ok()
        .flatten()
        .map(|plan| {
            let summary = plan
                .summary(&|grandchild| super::super::children::store_child_view(store, grandchild));
            summary.total.saturating_sub(summary.done)
        })
        .unwrap_or(0);
    match open_plan_items {
        0 => None,
        1 => Some("1 plan item remains open".to_owned()),
        count => Some(format!("{count} plan items remain open")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::runtime::test_support::*;
    use crate::tests_prelude::*;
    use crate::*;
    const CHILD: &str = "1111111111111111111111111111111a";
    const LATER: &str = "2222222222222222222222222222222b";

    #[track_caller]
    fn fixture() -> (tempfile::TempDir, ChatHostRuntime) {
        fixture_for(false)
    }
    #[track_caller]
    fn fixture_for(mixed: bool) -> (tempfile::TempDir, ChatHostRuntime) {
        fixture_with_child(mixed, true)
    }
    #[track_caller]
    fn fixture_with_child(mixed: bool, child: bool) -> (tempfile::TempDir, ChatHostRuntime) {
        let mut rig = if mixed {
            HostTestRig::mixed_socket(1981, "i-1981-children.sock")
        } else {
            HostTestRig::single_socket(1981, "i-1981-children.sock")
        };
        assert!(rig
            .runtime
            .core
            .push_user_message("Coordinate the children."));
        rig.runtime.core.status = ChatStatus::Ready;
        rig.store
            .write_coordinator_setting(
                &rig.identity,
                &CoordinatorSetting {
                    enabled: true,
                    inherit_subagent_limits: false,
                    allowed: ["mixed".to_owned()].into(),
                    set_by: CoordinatorSetter::Person,
                },
            )
            .unwrap();
        if child {
            add_child(&rig.runtime, CHILD);
        }
        park(&mut rig.runtime);
        (rig.temporary, rig.runtime)
    }
    #[track_caller]
    fn add_child(runtime: &ChatHostRuntime, child: &str) {
        let store = &runtime.host.session.ownership.store;
        drop(
            store
                .create_recorder(&test_created_record(child, 1))
                .unwrap(),
        );
        store
            .write_child_setting(
                child,
                &ChildSetting::new(&runtime.own_identity(), ChildGateMode::NoGates, true),
            )
            .unwrap();
        store
            .write_chat_spawned_by(child, &runtime.own_identity())
            .unwrap();
    }
    fn durable_wait(
        id_char: &str,
        children: bool,
        wake_on: WakeOn,
        chats: Vec<WaitedChat>,
    ) -> DurableLandingWait {
        DurableLandingWait {
            coordinator: false,
            children,
            child_change: None,
            child_changes: Vec::new(),
            id: id_char.repeat(32),
            model: AgentModel::ClaudeOpus,
            wake_on,
            until: crate::landing_wait::Until::Landed,
            chats,
            woke: None,
            restarted: false,
        }
    }
    #[track_caller]
    fn install_wait(runtime: &mut ChatHostRuntime, durable: DurableLandingWait) {
        runtime
            .host
            .session
            .ownership
            .store
            .write_landing_wait(&runtime.own_identity(), &durable)
            .unwrap();
        runtime
            .suspension
            .set_landing(Some(LandingWait::recovered(durable)))
            .unwrap();
    }
    #[track_caller]
    fn park(runtime: &mut ChatHostRuntime) {
        runtime.remember_existing_child_archives().unwrap();
        install_wait(runtime, durable_wait("a", true, WakeOn::Any, Vec::new()));
    }
    #[track_caller]
    fn mark_integrated(store: &ChatStore, child: &str, commit: Option<String>) {
        store
            .change_child_setting(child, |setting| {
                setting.acknowledged = Some(7);
                setting.integrated = commit;
            })
            .unwrap();
    }
    #[track_caller]
    fn acknowledged(store: &ChatStore, child: &str) -> Option<u64> {
        store
            .read_child_setting(child)
            .unwrap()
            .unwrap()
            .acknowledged
    }
    fn landing_record(
        chat: &str,
        landed_oid: Option<String>,
        done: bool,
        stopped: Option<String>,
    ) -> ManagerLandingRecord {
        ManagerLandingRecord {
            submission: None,
            chat: chat.to_owned(),
            landed_oid,
            pending: false,
            done,
            stopped,
            landed_repositories: Vec::new(),
        }
    }
    enum PendingLandingTarget {
        Coordinator,
        Children,
        Named,
    }

    fn pending_landing(
        target: PendingLandingTarget,
        wake_on: WakeOn,
        chats: Vec<String>,
        reply: crate::events::mpsc::SyncSender<VmPortalReply>,
        asked_serial: u64,
    ) -> PendingLandingPark {
        PendingLandingPark {
            submission: None,
            coordinator: matches!(target, PendingLandingTarget::Coordinator),
            children: matches!(target, PendingLandingTarget::Children),
            wake_on,
            until: crate::landing_wait::Until::Landed,
            chats,
            reply,
            asked_serial,
            asked_at: seeddesk_core::clock::behaviour(),
        }
    }
    #[test]
    fn cleanup_retry_reuses_the_published_child_wake_after_counts_change_and_recovery() {
        for mixed in [false, true] {
            let (_temporary, mut runtime) = fixture_for(mixed);
            let store = runtime.host.session.ownership.store.clone();
            let identity = runtime.own_identity();
            store.write_child_report(CHILD, &report()).unwrap();
            store.fail_next_wait_fence_for_test(&identity, crate::WaitKind::Landing, true);
            runtime.poll_landing_wait();
            let durable = runtime.suspension.landing().unwrap().durable.clone();
            assert!(store.read_landing_wait(&identity).unwrap().is_none());
            let queued = serde_json::to_value(store.read_chat_queued(&identity).unwrap()).unwrap();
            assert_eq!(queued.as_array().unwrap().len(), 1);
            let (item, original) = runtime.children_continuation(&durable).unwrap();
            let counts_before = Counts::read(&store, &identity).unwrap().line();
            add_child(&runtime, LATER);
            assert_ne!(
                Counts::read(&store, &identity).unwrap().line(),
                counts_before
            );
            // Recover a saved ending, as after a power loss that resurrected
            // the not-yet-fenced source unlink. No runtime text cache survives.
            store.write_landing_wait(&identity, &durable).unwrap();
            runtime.suspension =
                crate::host::runtime::suspension::SuspensionController::recover(&store, &identity);
            let (retried_item, retried_text) = runtime.children_continuation(&durable).unwrap();
            assert_eq!((retried_item, retried_text), (item.clone(), original));
            runtime.poll_landing_wait();
            assert!(
                runtime.suspension.landing().is_none(),
                "{:?}",
                runtime.core.status
            );
            assert!(runtime.provider_queue_recovery_needed);
            assert_eq!(
                serde_json::to_value(store.read_chat_queued(&identity).unwrap()).unwrap(),
                queued
            );
            assert_eq!(
                runtime
                    .core
                    .messages
                    .iter()
                    .filter(|message| message.item_id.as_deref() == Some(item.as_str()))
                    .count(),
                1
            );
            runtime.poll_landing_wait();
            assert_eq!(
                serde_json::to_value(store.read_chat_queued(&identity).unwrap()).unwrap(),
                queued
            );
        }
    }

    #[test]
    fn landing_cleanup_recovery_reuses_the_published_wake_after_a_new_restart() {
        for mixed in [false, true] {
            for coordinator in [false, true] {
                let (_temporary, mut runtime) = fixture_for(mixed);
                let store = runtime.host.session.ownership.store.clone();
                let identity = runtime.own_identity();
                let mut durable = runtime.suspension.landing().unwrap().durable.clone();
                durable.children = false;
                durable.coordinator = coordinator;
                durable.wake_on = WakeOn::All;
                durable.woke = Some(LandingWake::Mutator);
                if coordinator {
                    attach_parent(&runtime);
                    durable.chats = vec![WaitedChat::waiting(LATER)];
                } else {
                    durable.chats = vec![WaitedChat::waiting(CHILD)];
                    store.write_child_report(CHILD, &report()).unwrap();
                    durable.chats[0].reported = report().commit;
                    durable.chats.push(WaitedChat::waiting(LATER));
                }
                install_wait(&mut runtime, durable.clone());
                store.fail_next_wait_fence_for_test(&identity, crate::WaitKind::Landing, true);
                runtime.poll_landing_wait();
                assert!(runtime.suspension.landing().is_some());
                assert!(store.read_landing_wait(&identity).unwrap().is_none());
                let queued =
                    serde_json::to_value(store.read_chat_queued(&identity).unwrap()).unwrap();
                assert_eq!(
                    queued.as_array().unwrap().len(),
                    if coordinator || mixed { 1 } else { 2 }
                );
                let item = format!("landing-wait-resume:{}", durable.id);
                let original = runtime.saved_wait_instruction(&item).unwrap().unwrap();
                assert!(!original.contains("SeedDesk restarted"));
                if !coordinator {
                    assert_eq!(acknowledged(&store, CHILD), Some(7));
                    // Recover an unacknowledged child receipt too: reusing
                    // the summary must still finish that separate handoff.
                    store
                        .change_child_setting(CHILD, |setting| setting.acknowledged = None)
                        .unwrap();
                }
                // A power loss can resurrect the unfenced source unlink.
                // Neither controller memory nor the old restart state survives.
                store.write_landing_wait(&identity, &durable).unwrap();
                runtime.suspension =
                    crate::host::runtime::suspension::SuspensionController::recover(
                        &store, &identity,
                    );
                let notice = DurableRestartNotice::new("previous-seeddesk-session", durable.model);
                store.write_restart_notice(&identity, &notice).unwrap();
                runtime.restart_notice = Some(notice);
                runtime.poll_landing_wait();
                assert!(
                    runtime.suspension.landing().is_none(),
                    "{:?}",
                    runtime.core.status
                );
                assert!(store.read_landing_wait(&identity).unwrap().is_none());
                assert!(store.read_restart_notice(&identity).unwrap().is_none());
                assert!(runtime.provider_queue_recovery_needed);
                assert_eq!(
                    serde_json::to_value(store.read_chat_queued(&identity).unwrap()).unwrap(),
                    queued
                );
                assert_eq!(
                    runtime.saved_wait_instruction(&item).unwrap(),
                    Some(original)
                );
                assert_eq!(
                    runtime
                        .core
                        .messages
                        .iter()
                        .filter(|message| message.item_id.as_deref() == Some(item.as_str()))
                        .count(),
                    1
                );
                if !coordinator {
                    assert_eq!(acknowledged(&store, CHILD), Some(7));
                }
                runtime.poll_landing_wait();
                assert_eq!(
                    serde_json::to_value(store.read_chat_queued(&identity).unwrap()).unwrap(),
                    queued
                );
            }
        }
    }

    fn report() -> ChildReport {
        ChildReport {
            evidence_manifest: None,
            mode: crate::ChildReportMode::Implementation,
            interim: false,
            reviewed_revision: None,
            repositories: Vec::new(),
            commit: Some("b".repeat(40)),
            summary: "Added the child wait.".to_owned(),
            verified: "Focused diagnostics.".to_owned(),
            open_risks: "Parent gates the integration.".to_owned(),
            accepted: false,
            reported_unix_ms: 7,
        }
    }
    fn queued(runtime: &ChatHostRuntime) -> String {
        serde_json::to_string(
            &runtime
                .host
                .session
                .ownership
                .store
                .read_chat_queued(&runtime.own_identity())
                .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn a_report_is_the_wake_and_is_not_handed_as_a_second_message() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        let mut reported = report();
        reported.commit = Some(crate::test_git::git_head(
            &runtime.host.session.workspace.path,
        ));
        reported.repositories.push(ChildRepositoryCommit {
            repository: "our-apps".to_owned(),
            commit: "c".repeat(40),
        });
        store.write_child_report(CHILD, &reported).unwrap();
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        let text = queued(&runtime);
        for fragment in [
            "Added the child wait.",
            "Focused diagnostics.",
            "Parent gates the integration.",
            "has not accepted",
            "Asset repository our-apps: commit",
            "Children: 0 running, 1 reported, 0 merged, 0 archived.",
        ] {
            assert!(text.contains(fragment), "{text}");
        }
        assert_eq!(acknowledged(&store, CHILD), Some(7));
        runtime.next_children_poll = seeddesk_core::clock::behaviour();
        runtime.poll_children();
        assert_eq!(queued(&runtime), text);
        assert_eq!(
            store
                .read_chat_queued(&runtime.own_identity())
                .unwrap()
                .len(),
            1
        );
        // Recovering after the message was queued also keeps that one receipt.
        let mut durable = durable_wait("a", true, WakeOn::Any, Vec::new());
        durable.child_change = Some(ChildChange::Report {
            chat: CHILD.to_owned(),
            report: reported,
        });
        durable.woke = Some(LandingWake::Landed);
        durable.restarted = true;
        runtime
            .suspension
            .set_landing(Some(LandingWait::recovered(durable)))
            .unwrap();
        runtime.poll_landing_wait();
        assert_eq!(
            store
                .read_chat_queued(&runtime.own_identity())
                .unwrap()
                .len(),
            1
        );
    }

    /// The children waited for, in the order one wake names them.
    const FLEET: [&str; 4] = [
        CHILD,
        LATER,
        "3333333333333333333333333333333c",
        "4444444444444444444444444444444d",
    ];

    /// One report, one rest, one archive and one takeover, all ready at once.
    #[track_caller]
    fn ready_fleet_news(runtime: &mut ChatHostRuntime) {
        let store = runtime.host.session.ownership.store.clone();
        for child in &FLEET[1..] {
            add_child(runtime, child);
        }
        store.write_child_report(FLEET[0], &report()).unwrap();
        runtime
            .suspension
            .reports_mut()
            .receive(&[stopped_record(FLEET[1])]);
        store.write_chat_archived(FLEET[2], true).unwrap();
        store.take_over_child(FLEET[3], 1).unwrap();
    }

    #[track_caller]
    fn assert_fleet_news_was_handed_once(runtime: &mut ChatHostRuntime) {
        let store = runtime.host.session.ownership.store.clone();
        let records = store.read_chat_queued(&runtime.own_identity()).unwrap();
        assert_eq!(records.len(), 1);
        let text = queued(runtime);
        for fragment in [
            "4 children have news. All of it follows.",
            "**1 of 4:** [Child chat](chat:1111111111111111111111111111111a) reported SeedDesk commit",
            "Added the child wait.",
            "**2 of 4:** [Child chat](chat:2222222222222222222222222222222b) came to rest",
            "**3 of 4:** [Child chat](chat:3333333333333333333333333333333c) was archived.",
            "**4 of 4:** The person took over [child chat](chat:4444444444444444444444444444444d)",
        ] {
            assert_eq!(text.matches(fragment).count(), 1, "{fragment}: {text}");
        }
        let setting = |child: &str| store.read_child_setting(child).unwrap().unwrap();
        assert_eq!(setting(FLEET[0]).acknowledged, Some(7));
        assert!(setting(FLEET[1]).rest_told);
        assert!(setting(FLEET[2]).archive_told);
        assert!(setting(FLEET[3]).takeover_told);
        // Neither ordinary delivery nor another wait repeats any of it.
        runtime.next_children_poll = seeddesk_core::clock::behaviour();
        runtime.poll_children();
        assert!(runtime.ready_child_changes().unwrap().is_empty());
        assert_eq!(queued(runtime), text);
    }

    #[test]
    fn news_already_ready_from_several_children_is_one_wake() {
        for mixed in [false, true] {
            let (_temporary, mut runtime) = fixture_for(mixed);
            ready_fleet_news(&mut runtime);
            runtime.poll_landing_wait();
            assert!(runtime.suspension.landing().is_none());
            assert_fleet_news_was_handed_once(&mut runtime);
        }
    }

    #[test]
    fn one_childs_news_ends_the_wait_at_once_while_others_still_work() {
        let (_temporary, mut runtime) = fixture();
        add_child(&runtime, LATER);
        let store = runtime.host.session.ownership.store.clone();
        store.write_child_report(CHILD, &report()).unwrap();
        // The first look after it became ready hands it over; no clock moves in between.
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        let text = queued(&runtime);
        assert!(text.contains(&format!("child-report:{CHILD}:7")), "{text}");
        assert!(!text.contains("children have news"), "{text}");
    }

    #[test]
    fn news_ready_before_the_asking_turn_ends_joins_the_admitted_wake() {
        let (_temporary, mut runtime) = fixture();
        add_child(&runtime, LATER);
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.own_identity();
        store.write_child_report(CHILD, &report()).unwrap();
        assert_eq!(
            request_children_park(&mut runtime).outcome,
            VmPortalOutcome::Ok
        );
        let admitted = store.read_landing_wait(&identity).unwrap().unwrap();
        assert_eq!(admitted.all_child_changes().count(), 1);
        store.write_child_report(LATER, &report()).unwrap();
        runtime.host.session.runner.take();
        runtime.core.status = ChatStatus::Ready;
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        let text = queued(&runtime);
        assert!(text.contains("2 children have news"), "{text}");
        assert_eq!(text.matches("Added the child wait.").count(), 2, "{text}");
        assert_eq!(acknowledged(&store, CHILD), Some(7));
        assert_eq!(acknowledged(&store, LATER), Some(7));
    }

    #[test]
    fn a_restart_at_any_point_of_a_combined_wake_hands_it_once() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.own_identity();
        ready_fleet_news(&mut runtime);
        // Stop after the ending was saved and before anything was handed over.
        runtime.follow_children_wait().unwrap();
        let saved = store.read_landing_wait(&identity).unwrap().unwrap();
        assert_eq!(saved.all_child_changes().count(), 4);
        assert_eq!(acknowledged(&store, CHILD), None);
        assert_eq!(queued(&runtime), "[]");
        // The window's rest report does not survive, and one receipt was already written.
        saved
            .all_child_changes()
            .next()
            .unwrap()
            .acknowledge(&store)
            .unwrap();
        runtime.suspension =
            crate::host::runtime::suspension::SuspensionController::recover(&store, &identity);
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        assert_fleet_news_was_handed_once(&mut runtime);

        // Stop again after the hand-over, with the saved wait back and newer news ready: the
        // message already handed stays as it is, and the newer news keeps its own wake.
        let text = queued(&runtime);
        let mut newer = report();
        newer.reported_unix_ms = 8;
        store.write_child_report(CHILD, &newer).unwrap();
        install_wait(&mut runtime, saved);
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        assert_eq!(queued(&runtime), text);
        assert_eq!(
            runtime.ready_child_changes().unwrap(),
            [ChildChange::Report {
                chat: CHILD.to_owned(),
                report: newer,
            }]
        );
    }

    #[test]
    fn news_beyond_one_wake_stays_unhanded_and_wakes_the_next_park() {
        let (_temporary, mut runtime) = fixture_with_child(false, false);
        let store = runtime.host.session.ownership.store.clone();
        let most = crate::children_wait::MAX_CHILD_CHANGES_PER_WAKE;
        let children = (0..=most).map(|n| format!("{n:032x}")).collect::<Vec<_>>();
        for child in &children {
            add_child(&runtime, child);
            store.write_child_report(child, &report()).unwrap();
        }
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        assert!(queued(&runtime).contains(&format!("{most} children have news")));
        for child in &children[..most] {
            assert_eq!(acknowledged(&store, child), Some(7));
        }
        assert_eq!(acknowledged(&store, &children[most]), None);
        install_wait(
            &mut runtime,
            durable_wait("b", true, WakeOn::Any, Vec::new()),
        );
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        assert_eq!(acknowledged(&store, &children[most]), Some(7));
    }

    #[test]
    fn a_combined_wake_does_not_repeat_a_report_or_wait_for_a_deleted_child() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        add_child(&runtime, LATER);
        for child in [CHILD, LATER] {
            store.write_child_report(child, &report()).unwrap();
        }
        // An ordinary report message was handed, and a crash cut off its receipt.
        let item = super::super::super::children::report_item(CHILD, &report());
        let model = runtime.suspension.landing().unwrap().durable.model;
        runtime
            .queue_trusted_portal_continuation(model, &item, "The earlier report.", "child report")
            .unwrap();
        let mut durable = durable_wait("a", true, WakeOn::Any, Vec::new());
        durable.set_child_changes(vec![
            ChildChange::Report {
                chat: CHILD.to_owned(),
                report: report(),
            },
            ChildChange::Report {
                chat: LATER.to_owned(),
                report: report(),
            },
            // Saved before its chat was deleted.
            ChildChange::Archived {
                chat: FLEET[2].to_owned(),
            },
        ]);
        durable.woke = Some(LandingWake::Landed);
        install_wait(&mut runtime, durable);
        runtime.poll_landing_wait();
        assert!(
            runtime.suspension.landing().is_none(),
            "{:?}",
            runtime.core.status
        );
        let text = queued(&runtime);
        assert_eq!(text.matches("Added the child wait.").count(), 1, "{text}");
        assert!(
            text.contains("that report is already in this conversation"),
            "{text}"
        );
        assert_eq!(acknowledged(&store, CHILD), Some(7));
        assert_eq!(acknowledged(&store, LATER), Some(7));
    }

    #[test]
    fn a_report_between_parks_uses_the_same_handed_receipt() {
        let (_temporary, mut runtime) = fixture();
        runtime.suspension.set_landing(None).unwrap();
        let store = runtime.host.session.ownership.store.clone();
        let mut report = report();
        report.commit = Some(crate::test_git::git_head(
            &runtime.host.session.workspace.path,
        ));
        store.write_child_report(CHILD, &report).unwrap();
        runtime.next_children_poll = seeddesk_core::clock::behaviour();
        runtime.poll_children();
        let handed = queued(&runtime);
        assert!(handed.contains("Added the child wait."));
        assert!(runtime.ready_child_changes().unwrap().is_empty());
        add_child(&runtime, LATER);
        park(&mut runtime);
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_some());
        assert_eq!(queued(&runtime), handed);
    }

    #[test]
    fn integration_does_not_wake_and_input_carries_only_counts() {
        let (_temporary, mut runtime) = fixture();
        add_child(&runtime, LATER);
        let store = runtime.host.session.ownership.store.clone();
        store.write_child_report(CHILD, &report()).unwrap();
        store
            .change_child_setting(CHILD, |setting| {
                setting.acknowledged = Some(7);
                setting.rest_told = true;
                setting.integrated = report().commit;
            })
            .unwrap();
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_some());
        assert_eq!(queued(&runtime), "[]");
        runtime
            .wake_landing_wait_for_input(GateWaitWaker::Person)
            .unwrap();
        let text = queued(&runtime);
        assert!(
            text.contains("Children: 1 running, 1 reported, 1 merged, 0 archived."),
            "{text}"
        );
        assert!(
            !text.contains(CHILD) && !text.contains(LATER),
            "unchanged children are not listed: {text}"
        );
    }

    #[test]
    fn finishing_a_reported_turn_does_not_wake_a_second_time() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        store.write_child_report(CHILD, &report()).unwrap();
        runtime.poll_landing_wait();
        let handed = queued(&runtime);
        // Another child keeps the wait; the handed one has no news left.
        add_child(&runtime, LATER);
        park(&mut runtime);
        for stopped in [
            None,
            Some(landing_wait::agent_stopped_reason(
                landing_wait::LeftBehind::Unaccepted,
            )),
        ] {
            runtime
                .suspension
                .reports_mut()
                .receive(&[landing_record(CHILD, None, false, stopped)]);
            runtime.poll_landing_wait();
            assert!(runtime.suspension.landing().is_some());
            assert_eq!(queued(&runtime), handed);
        }
    }

    #[test]
    fn a_child_replacement_during_the_empty_fleet_read_keeps_the_wait() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        let before = store.coordinator_children(&runtime.own_identity()).unwrap();
        // The directory was enumerated before the new child was published,
        // but the old child's status is read after its takeover. There was
        // always a waitable child, despite the first scan seeing neither.
        add_child(&runtime, LATER);
        store.take_over_child(CHILD, 1).unwrap();
        store
            .change_child_setting(CHILD, |setting| setting.takeover_told = true)
            .unwrap();
        assert!(runtime.has_waitable_children_from(before).unwrap());
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_some());
        assert_eq!(queued(&runtime), "[]");
        store.take_over_child(LATER, 2).unwrap();
        assert!(
            !runtime.has_waitable_children().unwrap(),
            "a stable empty fleet still ends the wait"
        );
    }

    #[test]
    fn a_new_child_joins_the_wait_and_a_taken_over_child_leaves_it() {
        let (_temporary, mut runtime) = fixture();
        add_child(&runtime, LATER);
        let store = runtime.host.session.ownership.store.clone();
        store.take_over_child(CHILD, 1).unwrap();
        store
            .change_child_setting(CHILD, |setting| setting.takeover_told = true)
            .unwrap();
        let wire = runtime.landing_wait_wire().unwrap();
        assert!(wire.children && wire.parked);
        assert_eq!(
            wire.chats
                .iter()
                .map(|chat| chat.chat.as_str())
                .collect::<Vec<_>>(),
            [LATER]
        );
        assert!(wire.clone().bounded().is_some());
        let graph =
            crate::wait_graph::WaitGraph::from_waits([(runtime.own_identity().as_str(), &wire)]);
        assert_eq!(graph.waited_chats().collect::<Vec<_>>(), [LATER]);
        let lent = graph.lent_standings(|chat| crate::wait_graph::QueueStanding {
            class: if chat == LATER {
                crate::wait_graph::QueueClass::Chat
            } else {
                crate::wait_graph::QueueClass::HighPriority
            },
            place: Some(if chat == LATER { 9 } else { 1 }),
        });
        assert_eq!(
            lent[LATER].class,
            crate::wait_graph::QueueClass::HighPriority
        );
        assert_eq!(lent[LATER].place, Some(1));
        assert!(!lent.contains_key(CHILD));
        store.write_child_report(CHILD, &report()).unwrap();
        runtime.poll_landing_wait();
        assert!(
            runtime.suspension.landing().is_some(),
            "the taken over child's report is excluded"
        );
        store.write_child_report(LATER, &report()).unwrap();
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        assert!(queued(&runtime).contains(LATER));
        assert!(!queued(&runtime).contains(CHILD));
    }

    #[test]
    fn the_child_wait_has_no_named_wait_limit_and_keeps_ring_detection() {
        let (_temporary, runtime) = fixture();
        let own = runtime.own_identity();
        let wire = runtime.landing_wait_wire().unwrap();
        let child_wait = LandingWaitWire {
            coordinator: false,
            children: false,
            parked: true,
            wake_on: WakeOn::All,
            until: crate::landing_wait::Until::Landed,
            chats: vec![WaitedChat::waiting(&own)],
        };
        let graph =
            crate::wait_graph::WaitGraph::from_waits([(own.as_str(), &wire), (CHILD, &child_wait)]);
        assert_eq!(graph.rings(|_| false).len(), 1);
        for n in 0..20 {
            add_child(&runtime, &format!("{n:032x}"));
        }
        let wire = runtime.landing_wait_wire().unwrap();
        assert_eq!(wire.chats.len(), 21);
        assert!(wire.bounded().is_some());
    }

    #[test]
    fn rests_archives_and_takeovers_wake_once() {
        for event in ["rest", "archived", "taken_over"] {
            let (_temporary, mut runtime) = fixture();
            let store = runtime.host.session.ownership.store.clone();
            match event {
                "rest" => runtime.suspension.reports_mut().receive(&[landing_record(
                    CHILD,
                    None,
                    false,
                    Some(landing_wait::agent_stopped_reason(
                        landing_wait::LeftBehind::Nothing,
                    )),
                )]),
                "archived" => store.write_chat_archived(CHILD, true).unwrap(),
                _ => {
                    store.take_over_child(CHILD, 1).unwrap();
                }
            }
            runtime.poll_landing_wait();
            assert!(runtime.suspension.landing().is_none(), "{event}");
            add_child(&runtime, LATER);
            park(&mut runtime);
            runtime.poll_landing_wait();
            assert!(
                runtime.suspension.landing().is_some(),
                "already handed: {event}"
            );
        }
    }

    #[test]
    fn only_new_unrequested_archives_with_unmerged_work_wake() {
        for before_wait in [false, true] {
            for state in ["integrated", "requested", "unreported", "unmerged"] {
                let (_temporary, mut runtime) = fixture();
                add_child(&runtime, LATER);
                let store = runtime.host.session.ownership.store.clone();
                if state != "unreported" {
                    store.write_child_report(CHILD, &report()).unwrap();
                }
                store
                    .change_child_setting(CHILD, |setting| {
                        setting.acknowledged = Some(7);
                        setting.rest_told = true;
                        setting.archive_requested = state == "requested";
                        if state == "integrated" {
                            setting.integrated = report().commit;
                        }
                    })
                    .unwrap();
                store.write_chat_archived(CHILD, true).unwrap();
                if before_wait {
                    // This also represents old child records that had no
                    // archive receipt when park_until_children was added.
                    park(&mut runtime);
                }
                runtime.poll_landing_wait();
                let wakes = !before_wait && matches!(state, "unreported" | "unmerged");
                assert_eq!(
                    runtime.suspension.landing().is_none(),
                    wakes,
                    "{state}, old={before_wait}"
                );
                let text = queued(&runtime);
                if wakes {
                    assert!(
                        text.contains(CHILD) && text.contains("was archived"),
                        "{text}"
                    );
                    park(&mut runtime);
                    runtime.poll_landing_wait();
                    assert!(runtime.suspension.landing().is_some());
                    assert_eq!(queued(&runtime), text);
                } else {
                    assert_eq!(text, "[]");
                }
            }
        }
    }

    #[test]
    fn an_earlier_integration_does_not_explain_the_latest_report_or_its_archive() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        store.write_child_report(CHILD, &report()).unwrap();
        mark_integrated(&store, CHILD, report().commit);
        let mut later = report();
        later.commit = Some("c".repeat(40));
        later.reported_unix_ms = 8;
        store.write_child_report(CHILD, &later).unwrap();
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        assert!(queued(&runtime).contains(later.commit.as_deref().unwrap()));
        park(&mut runtime);
        store.write_chat_archived(CHILD, true).unwrap();
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        assert!(queued(&runtime).contains("was archived"));
        let counts = Counts::read(&store, &runtime.own_identity()).unwrap();
        assert_eq!((counts.reported, counts.merged, counts.archived), (1, 0, 1));
    }

    #[test]
    fn counts_keep_reports_and_latest_merges_after_archiving() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        add_child(&runtime, LATER);
        for child in [CHILD, LATER] {
            store.write_child_report(child, &report()).unwrap();
            mark_integrated(&store, child, report().commit);
            store.write_chat_archived(child, true).unwrap();
        }
        park(&mut runtime);
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        assert!(queued(&runtime).contains(NO_WAITABLE_CHILDREN));
        assert_eq!(
            Counts::read(&store, &runtime.own_identity())
                .unwrap()
                .line(),
            "Children: 0 running, 2 reported, 2 merged, 2 archived."
        );
        // A newer report retires only that child's latest integration;
        // archiving neither erases the report nor counts it as running.
        let mut later = report();
        later.reported_unix_ms = 8;
        store.write_child_report(LATER, &later).unwrap();
        assert_eq!(
            Counts::read(&store, &runtime.own_identity())
                .unwrap()
                .line(),
            "Children: 0 running, 2 reported, 1 merged, 2 archived."
        );
        let unreported = "3".repeat(32);
        add_child(&runtime, &unreported);
        store.write_chat_archived(&unreported, true).unwrap();
        let running = "4".repeat(32);
        add_child(&runtime, &running);
        let rest = "5".repeat(32);
        add_child(&runtime, &rest);
        store
            .change_child_setting(&rest, |setting| setting.rest_told = true)
            .unwrap();
        let taken_over = "6".repeat(32);
        add_child(&runtime, &taken_over);
        store.take_over_child(&taken_over, 1).unwrap();
        assert_eq!(
            Counts::read(&store, &runtime.own_identity())
                .unwrap()
                .line(),
            "Children: 1 running, 2 reported, 1 merged, 3 archived."
        );
    }

    #[track_caller]
    fn request_children_park(runtime: &mut ChatHostRuntime) -> VmPortalReply {
        runtime.suspension.set_landing(None).unwrap();
        runtime
            .host
            .session
            .ownership
            .store
            .clear_landing_wait(&runtime.own_identity())
            .unwrap();
        requesting_provider(runtime);
        let (reply, answer) = crate::events::mpsc::sync_channel(1);
        let serial = runtime.suspension.reports().serial;
        runtime.suspension.set_pending_landing(Some(pending_landing(
            PendingLandingTarget::Children,
            WakeOn::Any,
            Vec::new(),
            reply,
            serial,
        )));
        runtime.answer_pending_landing_park().unwrap();
        answer.try_recv().unwrap()
    }

    #[test]
    fn a_child_wait_with_no_remaining_children_refuses_without_saving_a_park() {
        for state in ["none", "archived", "taken_over", "deleting"] {
            let (_temporary, mut runtime) = fixture_with_child(false, state != "none");
            let store = runtime.host.session.ownership.store.clone();
            match state {
                "archived" => store.write_chat_archived(CHILD, true).unwrap(),
                "taken_over" => {
                    store.take_over_child(CHILD, 1).unwrap();
                    store
                        .change_child_setting(CHILD, |setting| setting.takeover_told = true)
                        .unwrap();
                }
                "deleting" => store.request_empty_chat_deletion(CHILD).unwrap(),
                _ => {}
            }
            let reply = request_children_park(&mut runtime);
            assert_eq!(reply.outcome, VmPortalOutcome::Refused, "{state}");
            assert_eq!(
                reply.data["tool"],
                crate::coordinator_tools::CHILDREN_WAIT_TOOL
            );
            assert_eq!(reply.data["parked"], false);
            assert!(
                reply.summary.contains(NO_WAITABLE_CHILDREN),
                "{}",
                reply.summary
            );
            assert!(runtime.suspension.pending_landing().is_none());
            assert!(runtime.suspension.landing().is_none());
            assert!(store
                .read_landing_wait(&runtime.own_identity())
                .unwrap()
                .is_none());
            assert_eq!(queued(&runtime), "[]");
        }
    }

    #[test]
    fn archiving_the_last_integrated_child_ends_even_a_recovered_wait_once() {
        for mixed in [false, true] {
            for recover in [false, true] {
                let (_temporary, mut runtime) = fixture_for(mixed);
                let store = runtime.host.session.ownership.store.clone();
                let identity = runtime.own_identity();
                store.write_child_report(CHILD, &report()).unwrap();
                mark_integrated(&store, CHILD, report().commit);
                // Automatic archival of integrated work is not a ChildChange.
                store.write_chat_archived(CHILD, true).unwrap();
                if recover {
                    runtime.suspension =
                        crate::host::runtime::suspension::SuspensionController::recover(
                            &store, &identity,
                        );
                }
                runtime.poll_landing_wait();
                assert!(runtime.suspension.landing().is_none());
                assert!(store.read_landing_wait(&identity).unwrap().is_none());
                let text = queued(&runtime);
                assert!(text.contains(NO_WAITABLE_CHILDREN), "{text}");
                assert!(!text.contains("was archived"), "{text}");
                assert_eq!(store.read_chat_queued(&identity).unwrap().len(), 1);
                runtime.poll_landing_wait();
                assert_eq!(queued(&runtime), text);
            }
        }
    }

    #[test]
    fn a_pending_archived_child_report_is_delivered_before_an_empty_wait_refuses() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.own_identity();
        store.write_child_report(CHILD, &report()).unwrap();
        store.write_chat_archived(CHILD, true).unwrap();
        let reply = request_children_park(&mut runtime);
        assert_eq!(reply.outcome, VmPortalOutcome::Ok);
        assert_eq!(reply.data["parked"], true);
        let durable = store.read_landing_wait(&identity).unwrap().unwrap();
        assert!(matches!(
            durable.child_change,
            Some(ChildChange::Report { .. })
        ));
        runtime.host.session.runner.take();
        runtime.core.status = ChatStatus::Ready;
        runtime.suspension =
            crate::host::runtime::suspension::SuspensionController::recover(&store, &identity);
        runtime.poll_landing_wait();
        let text = queued(&runtime);
        assert_eq!(text.matches("Added the child wait.").count(), 1, "{text}");
        assert!(!text.contains(NO_WAITABLE_CHILDREN), "{text}");
        let reply = request_children_park(&mut runtime);
        assert_eq!(reply.outcome, VmPortalOutcome::Refused);
        assert_eq!(queued(&runtime), text);
    }

    /// Hand `report` of `child` as an ordinary report message or a wake does.
    #[track_caller]
    fn hand(store: &ChatStore, child: &str, report: &ChildReport) {
        store.write_child_report(child, report).unwrap();
        ChildChange::Report {
            chat: child.to_owned(),
            report: report.clone(),
        }
        .acknowledge(store)
        .unwrap();
    }

    fn findings() -> ChildReport {
        let mut review = report();
        review.mode = ChildReportMode::FindingsOnly;
        review.commit = None;
        review.summary = "Reviewed the wait.".to_owned();
        review
    }

    fn stopped_record(chat: &str) -> ManagerLandingRecord {
        landing_record(
            chat,
            None,
            false,
            Some(landing_wait::agent_stopped_reason(
                landing_wait::LeftBehind::Nothing,
            )),
        )
    }

    #[track_caller]
    fn follow_up(
        runtime: &mut ChatHostRuntime,
        child: &str,
        delivery: crate::question_routing::MessageDelivery,
    ) -> String {
        let reply = runtime
            .answer_coordinator_tool(
                &crate::coordinator_tools::CoordinatorToolCall::MessageChildren {
                    options: crate::question_routing::MessageOptions {
                        delivery,
                        progress_key: None,
                    },
                    text: "Check the follow-up case too.".to_owned(),
                    chats: Some(vec![child.to_owned()]),
                },
            )
            .unwrap();
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{}", reply.summary);
        reply.data["reached"][0]["message"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[track_caller]
    fn taken(runtime: &mut ChatHostRuntime, id: &str) {
        runtime.receive_question_routing(&crate::question_routing::QuestionRoutingHold {
            child_message_outcomes: vec![crate::question_routing::ChildMessageOutcome::Taken {
                id: id.to_owned(),
            }],
            ..Default::default()
        });
        assert!(runtime.question_routing.outgoing.is_empty());
    }

    /// The incident this guards: a findings-only child whose report was
    /// handed stays open and at rest, and its sibling was archived. Nothing
    /// watched could ever end such a park, so it is refused at once.
    #[test]
    fn a_handed_report_of_an_open_resting_child_refuses_the_park() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.own_identity();
        add_child(&runtime, LATER);
        hand(&store, CHILD, &findings());
        hand(&store, LATER, &findings());
        store.write_chat_archived(LATER, true).unwrap();
        runtime
            .suspension
            .reports_mut()
            .receive(&[stopped_record(CHILD)]);
        assert!(runtime.children_wait_wire(false).chats.is_empty());
        let reply = request_children_park(&mut runtime);
        assert_eq!(reply.outcome, VmPortalOutcome::Refused);
        assert_eq!(reply.data["parked"], false);
        assert!(
            reply.summary.contains(NO_WAITABLE_CHILDREN),
            "{}",
            reply.summary
        );
        assert!(runtime.suspension.pending_landing().is_none());
        assert!(runtime.suspension.landing().is_none());
        assert!(store.read_landing_wait(&identity).unwrap().is_none());
        assert_eq!(queued(&runtime), "[]");
        assert!(Counts::read(&store, &identity)
            .unwrap()
            .line()
            .starts_with("Children: 0 running, 2 reported, 0 merged, 1 archived."));
    }

    #[test]
    fn a_running_wait_ends_once_its_last_open_childs_report_is_handed() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.own_identity();
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_some());
        // Handed as an ordinary message, outside this wait; the child stays open.
        hand(&store, CHILD, &findings());
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        assert!(store.read_landing_wait(&identity).unwrap().is_none());
        let text = queued(&runtime);
        assert_eq!(text.matches(NO_WAITABLE_CHILDREN).count(), 1, "{text}");
        assert!(!text.contains("came to rest"), "{text}");
        runtime.poll_landing_wait();
        assert_eq!(queued(&runtime), text);
    }

    #[test]
    fn a_follow_up_to_a_reported_child_is_waited_for_until_it_rests_once() {
        for findings_only in [false, true] {
            let (_temporary, mut runtime) = fixture();
            let store = runtime.host.session.ownership.store.clone();
            let identity = runtime.own_identity();
            let reported = if findings_only { findings() } else { report() };
            hand(&store, CHILD, &reported);
            if !findings_only {
                mark_integrated(&store, CHILD, reported.commit.clone());
            }
            runtime
                .suspension
                .reports_mut()
                .receive(&[stopped_record(CHILD)]);
            assert_eq!(
                request_children_park(&mut runtime).outcome,
                VmPortalOutcome::Refused
            );
            // An informational update starts no work, so nothing can come of it.
            follow_up(
                &mut runtime,
                CHILD,
                crate::question_routing::MessageDelivery::Informational,
            );
            assert_eq!(
                request_children_park(&mut runtime).outcome,
                VmPortalOutcome::Refused
            );
            runtime.question_routing.outgoing.clear();
            let id = follow_up(
                &mut runtime,
                CHILD,
                crate::question_routing::MessageDelivery::Interrupt,
            );
            assert!(Counts::read(&store, &identity)
                .unwrap()
                .line()
                .starts_with("Children: 1 running, 1 reported"));
            let reply = request_children_park(&mut runtime);
            assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{}", reply.summary);
            assert_eq!(reply.data["parked"], true);
            assert!(store.read_landing_wait(&identity).unwrap().is_some());
            runtime.host.session.runner.take();
            runtime.core.status = ChatStatus::Ready;
            runtime.suspension =
                crate::host::runtime::suspension::SuspensionController::recover(&store, &identity);
            assert_eq!(
                runtime
                    .landing_wait_wire()
                    .unwrap()
                    .chats
                    .iter()
                    .map(|chat| chat.chat.as_str())
                    .collect::<Vec<_>>(),
                [CHILD]
            );
            // The rest from before the follow-up reached it is no news.
            runtime
                .suspension
                .reports_mut()
                .receive(&[stopped_record(CHILD)]);
            runtime.poll_landing_wait();
            assert!(runtime.suspension.landing().is_some());
            assert_eq!(queued(&runtime), "[]");
            taken(&mut runtime, &id);
            runtime
                .suspension
                .reports_mut()
                .receive(&[landing_record(CHILD, None, false, None)]);
            runtime.poll_landing_wait();
            assert!(runtime.suspension.landing().is_some());
            assert_eq!(queued(&runtime), "[]");
            // Its rest after the follow-up, without a new report, wakes once.
            runtime
                .suspension
                .reports_mut()
                .receive(&[stopped_record(CHILD)]);
            runtime.poll_landing_wait();
            assert!(runtime.suspension.landing().is_none());
            let text = queued(&runtime);
            assert_eq!(
                text.matches("came to rest without reporting work").count(),
                1,
                "{text}"
            );
            assert!(text.contains("Children: 0 running, 1 reported"), "{text}");
            runtime.poll_landing_wait();
            assert_eq!(queued(&runtime), text);
            let reply = request_children_park(&mut runtime);
            assert_eq!(reply.outcome, VmPortalOutcome::Refused);
            assert_eq!(queued(&runtime), text);
        }
    }

    #[test]
    fn an_interim_report_leaves_its_child_waited_for_and_a_final_one_does_not() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        let mut interim = report();
        interim.interim = true;
        hand(&store, CHILD, &interim);
        mark_integrated(&store, CHILD, interim.commit.clone());
        let reply = request_children_park(&mut runtime);
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{}", reply.summary);
        assert_eq!(runtime.children_wait_wire(true).chats.len(), 1);
        let mut last = report();
        last.reported_unix_ms = 8;
        hand(&store, CHILD, &last);
        assert!(runtime.children_wait_wire(true).chats.is_empty());
        assert_eq!(
            request_children_park(&mut runtime).outcome,
            VmPortalOutcome::Refused
        );
    }

    #[track_caller]
    fn park_named(runtime: &mut ChatHostRuntime, wake_on: WakeOn, children: &[&str]) {
        let chats = children
            .iter()
            .map(|child| WaitedChat::waiting(child))
            .collect();
        install_wait(runtime, durable_wait("d", false, wake_on, chats));
    }

    fn refresh_landing_records(runtime: &mut ChatHostRuntime, children: &[&str]) {
        runtime.suspension.reports_mut().receive(
            &children
                .iter()
                .map(|child| landing_record(child, None, false, None))
                .collect::<Vec<_>>(),
        );
    }

    #[test]
    fn named_child_waits_deliver_each_full_report_without_a_summary_message() {
        for mixed in [false, true] {
            for wake_on in [WakeOn::Any, WakeOn::All] {
                let (_temporary, mut runtime) = fixture_for(mixed);
                let store = runtime.host.session.ownership.store.clone();
                add_child(&runtime, LATER);
                park_named(&mut runtime, wake_on, &[CHILD, LATER]);
                let mut first = report();
                first.commit = Some(crate::test_git::git_head(
                    &runtime.host.session.workspace.path,
                ));
                store.write_child_report(CHILD, &first).unwrap();
                refresh_landing_records(&mut runtime, &[CHILD, LATER]);
                runtime.poll_landing_wait();
                if wake_on == WakeOn::All {
                    assert!(runtime.suspension.landing().is_some());
                    assert_eq!(queued(&runtime), "[]");
                    let mut second = first.clone();
                    second.summary = "Finished the second child.".to_owned();
                    store.write_child_report(LATER, &second).unwrap();
                    refresh_landing_records(&mut runtime, &[CHILD, LATER]);
                    runtime.poll_landing_wait();
                }
                assert!(runtime.suspension.landing().is_none());
                let text = queued(&runtime);
                assert_eq!(text.matches("Added the child wait.").count(), 1, "{text}");
                assert!(
                    text.contains("Focused diagnostics.")
                        && text.contains("Parent gates the integration."),
                    "{text}"
                );
                assert!(
                    !text.contains("resumed this conversation"),
                    "no separate report summary: {text}"
                );
                assert_eq!(acknowledged(&store, CHILD), Some(7));
                runtime.next_children_poll = seeddesk_core::clock::behaviour();
                runtime.poll_children();
                assert_eq!(queued(&runtime), text);
                // Restoring an ending whose full reports were already queued
                // neither replays the content nor generates a new summary.
                let mut durable = durable_wait(
                    "d",
                    false,
                    wake_on,
                    vec![WaitedChat::from_record(
                        CHILD,
                        &landing_wait::Standing::Reported(first.commit.clone().unwrap()),
                        &runtime.suspension.reports().records[CHILD],
                    )],
                );
                durable.woke = Some(LandingWake::Landed);
                durable.restarted = true;
                if wake_on == WakeOn::All {
                    durable.chats.push(WaitedChat::from_record(
                        LATER,
                        &landing_wait::Standing::Reported(first.commit.unwrap()),
                        &runtime.suspension.reports().records[LATER],
                    ));
                }
                runtime
                    .suspension
                    .set_landing(Some(LandingWait::recovered(durable)))
                    .unwrap();
                runtime.poll_landing_wait();
                assert!(runtime.suspension.landing().is_none());
                assert_eq!(queued(&runtime), text);
            }
        }
    }

    /// A landing badge can describe earlier work. A child wake during a quota
    /// outage still belongs to this coordinator, including when its current
    /// commit was accepted. No person message or generic retry is needed.
    #[test]
    fn a_parked_coordinator_resumes_its_child_report_when_usage_returns() {
        for stage in [ChatMergeIndicator::Canon, ChatMergeIndicator::Active] {
            let (_temporary, mut runtime) = fixture();
            let store = runtime.host.session.ownership.store.clone();
            runtime.merge_indicator = Some(stage);
            runtime.merge_accepted_revision = Some("c".repeat(40));
            runtime.core.fail_turn_for_usage(
                1,
                Backend::Claude,
                UsageLimitWindowKind::Session,
                "You've hit your session limit",
            );
            let wait = runtime.core.usage_limit.unwrap();
            store.write_child_report(CHILD, &report()).unwrap();
            runtime.poll_landing_wait();
            assert!(runtime.suspension.landing().is_none());
            assert!(runtime.host.session.runner.is_none());
            let owed = store.read_chat_queued(&runtime.own_identity()).unwrap();
            assert_eq!(owed.len(), 1);
            assert!(queued(&runtime).contains("Added the child wait."));
            // The normal recovery loads the durable outbox into the resumed
            // process. This ready CLI double never invokes a real provider.
            requesting_provider(&mut runtime);
            claude_client_mut(&mut runtime).turn_active = false;
            runtime.host.session.runner.as_mut().unwrap().pending = owed
                .into_iter()
                .map(|record| match record {
                    QueuedMessageRecord::Instruction {
                        item,
                        text,
                        recorded,
                        prompt,
                        dispatch_unknown,
                        carried,
                    } => PendingMessage::Instruction {
                        item,
                        text,
                        recorded,
                        prompt,
                        dispatch_unknown,
                        carried,
                    },
                    _ => panic!("a child wake is an instruction"),
                })
                .collect();
            runtime.core.status = ChatStatus::UsageLimited;
            let mut snapshot = UsageSnapshot::default();
            snapshot.claude.record_reading(
                vec![UsageWindow {
                    label: CLAUDE_SESSION_LABEL.to_owned(),
                    scope: None,
                    used_percent: 100,
                    resets_at_unix_ms: None,
                }],
                wait.observed_unix_ms,
            );
            runtime.usage_store.publish(&snapshot).unwrap();
            // Unknown manager state and exhausted usage both keep the turn
            // unopened. A ready CLI is not evidence that usage has returned.
            runtime.poll_usage_limit();
            runtime.merge_indicator_observed = true;
            runtime.next_usage_limit_check = seeddesk_core::clock::behaviour();
            runtime.poll_usage_limit();
            assert_eq!(runtime.core.usage_limit, Some(wait));
            assert_eq!(runtime.host.session.runner.as_ref().unwrap().turn_epoch, 1);
            assert!(!runtime
                .host
                .session
                .runner
                .as_ref()
                .unwrap()
                .client
                .turn_active());
            snapshot.claude.record_reading(
                vec![UsageWindow {
                    label: CLAUDE_SESSION_LABEL.to_owned(),
                    scope: None,
                    used_percent: 0,
                    resets_at_unix_ms: None,
                }],
                wait.observed_unix_ms + 1,
            );
            runtime.usage_store.publish(&snapshot).unwrap();
            runtime.next_usage_limit_check = seeddesk_core::clock::behaviour();
            assert!(runtime.poll_usage_limit());
            assert!(
                runtime.core.usage_limit.is_none(),
                "the child wake stayed behind a historical landing"
            );
            let runner = runtime.host.session.runner.as_ref().unwrap();
            assert!(runner.client.turn_active());
            assert_eq!(runner.turn_epoch, 2);
            assert!(runner
                .pending
                .front()
                .unwrap()
                .text()
                .contains("Added the child wait."));
            assert!(!runtime
                .core
                .messages
                .iter()
                .any(|message| message.text == USAGE_LIMIT_CONTINUATION));
            // Rechecking capacity and replaying the report receipt open no
            // second turn and append no duplicate report to the outbox.
            assert!(!runtime.poll_usage_limit());
            runtime.next_children_poll = seeddesk_core::clock::behaviour();
            runtime.poll_children();
            assert_eq!(runtime.host.session.runner.as_ref().unwrap().turn_epoch, 2);
            assert_eq!(
                store
                    .read_chat_queued(&runtime.own_identity())
                    .unwrap()
                    .len(),
                1
            );
            assert_eq!(acknowledged(&store, CHILD), Some(7));
        }
    }

    #[test]
    fn handed_reports_leave_the_child_dependency_list_and_new_reports_rejoin() {
        let (_temporary, runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        assert_eq!(runtime.children_wait_wire(true).chats.len(), 1);
        let first = report();
        store.write_child_report(CHILD, &first).unwrap();
        assert_eq!(runtime.children_wait_wire(true).chats.len(), 1);
        ChildChange::Report {
            chat: CHILD.to_owned(),
            report: first.clone(),
        }
        .acknowledge(&store)
        .unwrap();
        store
            .change_child_setting(CHILD, |setting| setting.integrated = first.commit.clone())
            .unwrap();
        let wire = runtime.children_wait_wire(true);
        assert!(wire.chats.is_empty());
        assert_eq!(
            crate::localization::landing_wait_status(&wire),
            "Waiting for news from child chats"
        );
        assert!(crate::wait_graph::WaitGraph::from_waits([(
            runtime.own_identity().as_str(),
            &wire
        )])
        .waited_chats()
        .next()
        .is_none());
        let mut next = first;
        next.reported_unix_ms += 1;
        store.write_child_report(CHILD, &next).unwrap();
        assert_eq!(runtime.children_wait_wire(true).chats[0].chat, CHILD);
    }

    fn attach_parent(runtime: &ChatHostRuntime) {
        let store = runtime.host.session.ownership.store.clone();
        drop(
            store
                .create_recorder(&test_created_record(LATER, 1))
                .unwrap(),
        );
        store
            .write_coordinator_setting(
                LATER,
                &CoordinatorSetting {
                    enabled: true,
                    inherit_subagent_limits: false,
                    allowed: ["mixed".to_owned()].into(),
                    set_by: CoordinatorSetter::Person,
                },
            )
            .unwrap();
        store
            .write_child_setting(
                &runtime.own_identity(),
                &ChildSetting::new(LATER, ChildGateMode::NoGates, true),
            )
            .unwrap();
    }

    #[track_caller]
    fn coordinator_park(runtime: &mut ChatHostRuntime) -> DurableLandingWait {
        runtime.suspension.set_landing(None).unwrap();
        requesting_provider(runtime);
        attach_parent(runtime);
        let (reply, answer) = crate::events::mpsc::sync_channel(1);
        let request = LandingParkRequest {
            coordinator: true,
            children: false,
            wake_on: WakeOn::All,
            until: crate::landing_wait::Until::Landed,
            chats: Vec::new(),
            reply: reply.clone(),
        };
        runtime.admit_landing_park(&request).unwrap();
        runtime.suspension.set_pending_landing(Some(pending_landing(
            PendingLandingTarget::Coordinator,
            WakeOn::All,
            vec![LATER.to_owned()],
            reply,
            0,
        )));
        runtime.answer_pending_landing_park().unwrap();
        let response = answer.try_recv().unwrap();
        assert_eq!(
            response.data["tool"],
            crate::coordinator_tools::COORDINATOR_WAIT_TOOL
        );
        assert_eq!(response.data["coordinator"], LATER);
        assert_eq!(response.data["parked"], true);
        let durable = runtime
            .host
            .session
            .ownership
            .store
            .read_landing_wait(&runtime.own_identity())
            .unwrap()
            .unwrap();
        assert!(durable.coordinator);
        // Recover the exact saved wait, as after the requesting provider is reaped.
        runtime.host.session.runner.take();
        runtime.core.status = ChatStatus::Ready;
        runtime
            .suspension
            .set_landing(Some(LandingWait::recovered(durable.clone())))
            .unwrap();
        durable
    }

    #[test]
    fn a_coordinator_park_fence_retry_retains_its_subscription_and_reply_kind() {
        let (temporary, mut runtime) = fixture();
        let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
        runtime.suspension.set_landing(None).unwrap();
        requesting_provider(&mut runtime);
        attach_parent(&runtime);
        let (reply, answer) = crate::events::mpsc::sync_channel(1);
        runtime.suspension.set_pending_landing(Some(pending_landing(
            PendingLandingTarget::Coordinator,
            WakeOn::All,
            vec![LATER.to_owned()],
            reply,
            0,
        )));
        let store = runtime.host.session.ownership.store.clone();
        let identity = runtime.own_identity();
        store.fail_next_wait_fence_for_test(&identity, crate::WaitKind::Landing, false);
        runtime.poll_landing_wait();
        assert!(answer.try_recv().is_err());
        let saved = store.read_landing_wait(&identity).unwrap().unwrap();
        assert!(saved.coordinator);
        assert_eq!(saved.chats[0].chat, LATER);
        clock.advance(std::time::Duration::from_secs(1));
        runtime.poll_landing_wait();
        let response = answer.try_recv().unwrap();
        assert_eq!(response.outcome, VmPortalOutcome::Ok);
        assert_eq!(
            response.data["tool"],
            crate::coordinator_tools::COORDINATOR_WAIT_TOOL
        );
        assert_eq!(response.data["wait"], saved.id);
        assert_eq!(response.data["coordinator"], LATER);
        assert_eq!(store.read_landing_wait(&identity).unwrap(), Some(saved));
        assert!(runtime.host.session.runner.is_some());
        assert!(!runtime.landing_wait_wire().unwrap().parked);
    }

    #[test]
    fn coordinator_message_wait_survives_recovery_and_parent_landings_until_input() {
        let (_temporary, mut runtime) = fixture();
        let durable = coordinator_park(&mut runtime);
        let wire = runtime.landing_wait_wire().unwrap();
        assert_eq!(wire.chats[0].chat, LATER);
        assert!(wire.clone().bounded().is_some());
        assert_eq!(
            crate::localization::landing_wait_status(&wire),
            "Waiting for a message from the coordinator"
        );
        assert_eq!(
            crate::wait_graph::WaitGraph::from_waits([(runtime.own_identity().as_str(), &wire)])
                .waits_for(&runtime.own_identity()),
            &[LATER.to_owned()]
        );
        runtime.suspension.reports_mut().receive(&[landing_record(
            LATER,
            Some("d".repeat(40)),
            true,
            None,
        )]);
        runtime.poll_landing_wait();
        assert_eq!(runtime.suspension.landing().unwrap().durable, durable);
        assert_eq!(queued(&runtime), "[]");
        // Both person input and routed parent messages use the shared wake path.
        let _ = runtime.wake_landing_wait_for_input(GateWaitWaker::Mutator);
        assert!(runtime.suspension.landing().is_none());
        let handed = queued(&runtime);
        assert!(handed.contains("wait for a message from"), "{handed}");
        assert!(handed.contains(LATER), "{handed}");
        assert!(!handed.contains("Every chat you waited for has landed"));
        runtime.poll_landing_wait();
        assert_eq!(queued(&runtime), handed);
    }

    #[test]
    fn a_coordinator_message_wait_wakes_when_the_parent_disappears_or_a_ring_forms() {
        for ring in [false, true] {
            let (_temporary, mut runtime) = fixture();
            coordinator_park(&mut runtime);
            if ring {
                runtime.suspension.reports_mut().receive(&[landing_record(
                    LATER,
                    None,
                    false,
                    Some(format!(
                        "{}: parent and child",
                        crate::wait_graph::RING_REASON
                    )),
                )]);
            } else {
                runtime
                    .host
                    .session
                    .ownership
                    .store
                    .write_chat_archived(LATER, true)
                    .unwrap();
            }
            runtime.poll_landing_wait();
            assert!(runtime.suspension.landing().is_none());
            assert!(queued(&runtime).contains(if ring {
                "waits form a ring"
            } else {
                "no longer available"
            }));
        }
    }

    #[test]
    fn a_coordinator_message_wait_refuses_a_root_or_taken_over_child() {
        let (_temporary, mut runtime) = fixture();
        runtime.suspension.set_landing(None).unwrap();
        requesting_provider(&mut runtime);
        let (reply, _answer) = crate::events::mpsc::sync_channel(1);
        let request = LandingParkRequest {
            coordinator: true,
            children: false,
            wake_on: WakeOn::All,
            until: crate::landing_wait::Until::Landed,
            chats: Vec::new(),
            reply,
        };
        assert!(runtime
            .admit_landing_park(&request)
            .unwrap_err()
            .contains("no parent coordinator"));
        attach_parent(&runtime);
        assert!(runtime.admit_landing_park(&request).is_ok());
        runtime
            .host
            .session
            .ownership
            .store
            .change_child_setting(&runtime.own_identity(), |setting| {
                setting.taken_over = Some(1)
            })
            .unwrap();
        assert!(runtime
            .admit_landing_park(&request)
            .unwrap_err()
            .contains("took over"));
    }

    /// Refuses children park while a background subagent is active (parking would end it with its
    /// provider), naming what is active.
    /// A background shell command alone does not block the park.
    #[test]
    fn a_children_wait_refuses_while_a_background_subagent_still_works() {
        let (_temporary, mut runtime) = fixture();
        runtime.suspension.set_landing(None).unwrap();
        requesting_provider(&mut runtime);
        let (reply, _answer) = crate::events::mpsc::sync_channel(1);
        let request = LandingParkRequest {
            coordinator: false,
            children: true,
            wake_on: WakeOn::All,
            until: crate::landing_wait::Until::Landed,
            chats: Vec::new(),
            reply,
        };
        let task = |id: &str, kind: &str, description: &str| RetainedBackgroundTask {
            task_id: id.to_owned(),
            task_type: kind.to_owned(),
            description: description.to_owned(),
            first_observed_unix_ms: 0,
        };
        runtime.core.adopt_background_tasks(
            vec![
                task("a1", "local_agent", "Draft the next child's opening"),
                task("b1", "local_bash", "Watch the render log"),
            ],
            1,
        );
        let refusal = runtime.admit_landing_park(&request).unwrap_err();
        assert_eq!(
            refusal,
            "1 background subagent of this chat is still working, among them \
             “Draft the next child's opening”. A park ends this turn's provider and every \
             background task with it once the turn is over, so they would stop mid-task. \
             Wait for them to finish, or stop them, then park."
        );
        runtime
            .core
            .adopt_background_tasks(vec![task("b1", "local_bash", "Watch the render log")], 2);
        assert_eq!(runtime.admit_landing_park(&request), Ok(()));
    }

    #[track_caller]
    fn requesting_provider(runtime: &mut ChatHostRuntime) {
        install_claude_runner(runtime, 1);
        runtime.core.status = ChatStatus::Streaming;
        write_runner_session(runtime);
    }

    #[test]
    fn a_report_ready_while_the_named_request_is_pending_uses_durable_delivery() {
        let (_temporary, mut runtime) = fixture();
        runtime.suspension.set_landing(None).unwrap();
        requesting_provider(&mut runtime);
        let store = runtime.host.session.ownership.store.clone();
        let (sender, receiver) = crate::events::mpsc::sync_channel(1);
        let serial = runtime.suspension.reports().serial;
        runtime.suspension.set_pending_landing(Some(pending_landing(
            PendingLandingTarget::Named,
            WakeOn::All,
            vec![CHILD.to_owned()],
            sender,
            serial,
        )));
        let mut report = report();
        report.commit = Some(crate::test_git::git_head(
            &runtime.host.session.workspace.path,
        ));
        store.write_child_report(CHILD, &report).unwrap();
        runtime.next_children_poll = seeddesk_core::clock::behaviour();
        runtime.poll_children();
        assert_eq!(acknowledged(&store, CHILD), None);
        assert_eq!(queued(&runtime), "[]");
        refresh_landing_records(&mut runtime, &[CHILD]);
        runtime.answer_pending_landing_park().unwrap();
        let reply = receiver.try_recv().unwrap();
        assert_eq!(reply.data["parked"], true);
        assert!(
            !reply.summary.contains("reported its work"),
            "{}",
            reply.summary
        );
        let durable = store
            .read_landing_wait(&runtime.own_identity())
            .unwrap()
            .unwrap();
        assert_eq!(durable.woke, Some(LandingWake::Landed));
        // Recover at the durable boundary, without depending on when the
        // provider that made the request finishes its turn.
        runtime.host.session.runner.take();
        runtime.core.status = ChatStatus::Ready;
        runtime
            .suspension
            .set_landing(Some(LandingWait::recovered(durable)))
            .unwrap();
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        let text = queued(&runtime);
        assert_eq!(text.matches("Added the child wait.").count(), 1, "{text}");
        assert!(!text.contains("resumed this conversation"), "{text}");
        runtime.next_children_poll = seeddesk_core::clock::behaviour();
        runtime.poll_children();
        assert_eq!(queued(&runtime), text);
    }

    #[test]
    fn a_new_report_from_an_archived_unmerged_child_says_both_in_one_wake() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        store.write_child_report(CHILD, &report()).unwrap();
        store.write_chat_archived(CHILD, true).unwrap();
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        let text = queued(&runtime);
        assert_eq!(text.matches("Added the child wait.").count(), 1);
        assert!(
            text.contains(CHILD) && text.contains("archived with its latest report still unmerged"),
            "{text}"
        );
        add_child(&runtime, LATER);
        park(&mut runtime);
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_some());
        assert_eq!(queued(&runtime), text);
    }

    #[test]
    fn a_named_wait_keeps_other_landing_evidence_without_repeating_child_reports() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        drop(
            store
                .create_recorder(&test_created_record(LATER, 1))
                .unwrap(),
        );
        park_named(&mut runtime, WakeOn::All, &[CHILD, LATER]);
        store.write_child_report(CHILD, &report()).unwrap();
        runtime.suspension.reports_mut().receive(&[
            landing_record(CHILD, None, false, None),
            landing_record(LATER, Some("e".repeat(40)), false, None),
        ]);
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        let messages = store.read_chat_queued(&runtime.own_identity()).unwrap();
        assert_eq!(messages.len(), 2);
        let text = queued(&runtime);
        assert_eq!(text.matches("Added the child wait.").count(), 1);
        assert_eq!(
            text.matches(CHILD).count(),
            2,
            "one receipt and one link: {text}"
        );
        assert!(
            text.contains(LATER) && text.contains(&"e".repeat(40)),
            "{text}"
        );
        assert!(text.contains("other named chats"), "{text}");
    }

    #[test]
    fn a_named_wait_for_previously_handed_integrated_work_still_answers() {
        let (_temporary, mut runtime) = fixture();
        runtime.suspension.set_landing(None).unwrap();
        requesting_provider(&mut runtime);
        let store = runtime.host.session.ownership.store.clone();
        store.write_child_report(CHILD, &report()).unwrap();
        mark_integrated(&store, CHILD, report().commit);
        store.write_chat_archived(CHILD, true).unwrap();
        let (sender, receiver) = crate::events::mpsc::sync_channel(1);
        let serial = runtime.suspension.reports().serial;
        runtime.suspension.set_pending_landing(Some(pending_landing(
            PendingLandingTarget::Named,
            WakeOn::All,
            vec![CHILD.to_owned()],
            sender,
            serial,
        )));
        refresh_landing_records(&mut runtime, &[CHILD]);
        runtime.answer_pending_landing_park().unwrap();
        let reply = receiver.try_recv().unwrap();
        assert_eq!(reply.data["parked"], false);
        assert!(runtime.suspension.landing().is_none());
        assert!(
            reply.summary.contains("in its parent's branch"),
            "{}",
            reply.summary
        );
        assert_eq!(queued(&runtime), "[]");
        runtime.host.session.runner.take();
        // An existing named wait that observes that same integration also
        // gets a continuation, even though there is no new report to hand.
        park_named(&mut runtime, WakeOn::All, &[CHILD]);
        refresh_landing_records(&mut runtime, &[CHILD]);
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        assert!(queued(&runtime).contains("in its parent's branch"));
        assert!(!queued(&runtime).contains("Added the child wait."));
    }
    #[test]
    fn a_review_wakes_children_wait_once_and_counts_as_reviewed_never_merged() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        let child = "1111111111111111111111111111111a";
        let mut report = report();
        report.mode = ChildReportMode::FindingsOnly;
        report.commit = None;
        report.summary = "Completed the source review.".into();
        report.verified = "Read the bounded adapter path.".into();
        report.open_risks = "Static evidence only.".into();
        store.write_child_report(child, &report).unwrap();
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        let text = queued(&runtime);
        for fragment in [
            "Completed the source review.",
            "Read the bounded adapter path.",
            "Static evidence only.",
            "Nothing is offered for merging",
            "1 completed review",
        ] {
            assert!(text.contains(fragment), "{text}");
        }
        assert!(!text.contains("git merge"));
        runtime.next_children_poll = seeddesk_core::clock::behaviour();
        runtime.poll_children();
        assert_eq!(queued(&runtime), text);
        assert!(store
            .read_child_setting(child)
            .unwrap()
            .unwrap()
            .integrated
            .is_none());
    }

    #[test]
    fn child_with_interim_report_wakes_once_per_provider_error_and_resets_rest_told() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        let mut interim = report();
        interim.interim = true;
        hand(&store, CHILD, &interim);
        mark_integrated(&store, CHILD, interim.commit.clone());

        park(&mut runtime);
        let error_reason = format!(
            "{}INVALID_ARGUMENT (code 400)",
            crate::children_wait::PROVIDER_ERROR_REST_PREFIX
        );
        runtime.suspension.reports_mut().receive(&[landing_record(
            CHILD,
            None,
            false,
            Some(error_reason.clone()),
        )]);
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        let first_wake = queued(&runtime);
        assert_eq!(
            first_wake
                .matches("provider error: INVALID_ARGUMENT (code 400)")
                .count(),
            1,
            "{first_wake}"
        );
        assert!(store.read_child_setting(CHILD).unwrap().unwrap().rest_told);

        // Re-polling or re-parking with the same standing rest wakes no second time.
        add_child(&runtime, LATER);
        runtime.remember_existing_child_archives().unwrap();
        install_wait(
            &mut runtime,
            durable_wait("b", true, WakeOn::Any, Vec::new()),
        );
        runtime.suspension.reports_mut().receive(&[landing_record(
            CHILD,
            None,
            false,
            Some(error_reason),
        )]);
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_some());
        assert_eq!(queued(&runtime), first_wake);

        // Once the child resumes work (`stopped: None`) while it still has no final report,
        // `rest_told` resets so a second provider error wakes the coordinator once again.
        runtime
            .suspension
            .reports_mut()
            .receive(&[landing_record(CHILD, None, false, None)]);
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_some());
        assert!(
            !store.read_child_setting(CHILD).unwrap().unwrap().rest_told,
            "an interim-reported child that resumes work must clear rest_told"
        );

        let second_reason = format!(
            "{}INVALID_ARGUMENT (code 400) again",
            crate::children_wait::PROVIDER_ERROR_REST_PREFIX
        );
        runtime.suspension.reports_mut().receive(&[landing_record(
            CHILD,
            None,
            false,
            Some(second_reason),
        )]);
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        let after_second = queued(&runtime);
        assert_eq!(
            after_second
                .matches("provider error: INVALID_ARGUMENT (code 400) again")
                .count(),
            1,
            "{after_second}"
        );
    }

    #[test]
    fn child_resting_with_background_command_or_open_plan_items_names_the_cause() {
        let (_temporary, mut runtime) = fixture();
        let store = runtime.host.session.ownership.store.clone();
        runtime.suspension.reports_mut().receive(&[landing_record(
            CHILD,
            None,
            false,
            Some(crate::children_wait::BACKGROUND_COMMAND_REST_REASON.to_owned()),
        )]);
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        let bg_wake = queued(&runtime);
        assert!(
            bg_wake.contains(
                "came to rest without reporting work (a background command is still running)"
            ),
            "{bg_wake}"
        );

        add_child(&runtime, LATER);
        let update = crate::plan::PlanUpdate {
            sections: vec![crate::plan::NewSection {
                title: "Work".to_owned(),
                kind: crate::plan::SectionKind::Phase,
                after: None,
                items: vec![
                    crate::plan::NewItem {
                        title: "Finished step".to_owned(),
                        status: crate::plan::Status::Done,
                        ..Default::default()
                    },
                    crate::plan::NewItem {
                        title: "Current step".to_owned(),
                        status: crate::plan::Status::Doing,
                        ..Default::default()
                    },
                    crate::plan::NewItem {
                        title: "Remaining step".to_owned(),
                        status: crate::plan::Status::Todo,
                        ..Default::default()
                    },
                ],
            }],
            ..Default::default()
        };
        let checked = crate::plan::Checked {
            now_unix_ms: 2,
            is_own_child: &|_| false,
            is_on_branch: &|_| false,
        };
        store
            .change_plan(
                LATER,
                || crate::plan::Plan::new(1),
                |current| current.apply(&update, &checked),
            )
            .unwrap();

        runtime.remember_existing_child_archives().unwrap();
        install_wait(
            &mut runtime,
            durable_wait("b", true, WakeOn::Any, Vec::new()),
        );
        runtime.suspension.reports_mut().receive(&[landing_record(
            LATER,
            None,
            false,
            Some(crate::children_wait::PLAIN_REST_REASON.to_owned()),
        )]);
        runtime.poll_landing_wait();
        assert!(runtime.suspension.landing().is_none());
        let plan_wake = queued(&runtime);
        assert!(
            plan_wake.contains("came to rest without reporting work (2 plan items remain open)"),
            "{plan_wake}"
        );
    }
}
