use super::*;

/// Header controls keep their slots while the revision or the recipients
/// change. Bind input to the choices in the buffer the person saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HeaderDecisions {
    candidate: Option<CandidateDecision>,
    vm: Option<(Option<VmControlActionWire>, Vec<String>)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CandidateDecision {
    chat: String,
    action: Option<CandidateAction>,
    // The same "Merge untested" label can send an ordinary request or
    // a Shift override, which the host authorizes separately.
    ordinary: Option<CandidateAction>,
    head: String,
    apps: Vec<(String, String)>,
    preview: Option<String>,
    submission: Option<seeddesk_mutator_backend::keep_going::KeptSubmissionWire>,
    warning: Option<String>,
    build_preview: bool,
}

impl Mutator {
    pub(super) fn header_decisions(&self) -> Option<Box<HeaderDecisions>> {
        if self.vm_screen_window.is_some()
            || self.content_panel_open()
            || (self.active_chat.is_none() && !self.multi_selection_shown())
        {
            return None;
        }
        let header = HeaderLayout::new(self.sidebar_width, self.width);
        if header.collapsed.is_some() && !self.header_panel_shown() {
            return None;
        }
        let candidate = self
            .active_entry()
            .filter(|_| self.active_candidate_control_is_visible())
            .map(|entry| CandidateDecision {
                chat: entry.identity().to_owned(),
                action: self.active_candidate_action(),
                ordinary: entry.candidate_action(),
                head: entry.shared.workspace_head_oid.clone(),
                apps: entry.shared.workspace_app_heads.clone(),
                preview: entry.shared.preview_revision_oid.clone(),
                submission: entry.shared.kept_submission.clone(),
                warning: entry.shared.blocked_try_reason.clone(),
                build_preview: entry.try_builds_preview_first(),
            });
        let vm = if !self.vm_control_is_offered() {
            None
        } else if self.multi_selection_shown() {
            let control = self.selection_vm_control();
            let chats = control
                .chats
                .into_iter()
                .map(|index| self.chats[index].identity().to_owned())
                .collect();
            Some((control.view.action, chats))
        } else {
            self.active_entry().map(|entry| {
                (
                    self.vm_control_view().and_then(|view| view.action),
                    vec![entry.identity().to_owned()],
                )
            })
        };
        (candidate.is_some() || vm.is_some()).then(|| Box::new(HeaderDecisions { candidate, vm }))
    }

    pub(super) fn header_allows(&self, target: ClickTarget) -> bool {
        if !matches!(target, ClickTarget::Candidate(_) | ClickTarget::VmControl) {
            return true;
        }
        let Some(shown) = self
            .submitted_header
            .as_deref()
            .filter(|_| self.header_presented)
        else {
            return false;
        };
        let Some(current) = self.header_decisions() else {
            return false;
        };
        match target {
            ClickTarget::Candidate(action) => {
                shown.candidate == current.candidate
                    && shown
                        .candidate
                        .as_ref()
                        .is_some_and(|offer| offer.action == Some(action))
            }
            ClickTarget::VmControl => shown.vm.is_some() && shown.vm == current.vm,
            _ => false,
        }
    }

    pub(super) fn grants_by_key(&self, target: ClickTarget) -> bool {
        if target == ClickTarget::VmControl {
            return self
                .vm_control_view()
                .is_some_and(|view| view.action == Some(VmControlActionWire::Grant));
        }
        super::accessibility::grants(target)
    }
}

/// An approval card that stands in the trusted card's place over the content.
/// [`Mutator::selected_approval_card`] chooses the one shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ApprovalCard {
    FlakeSignOff,
    Diagnostic,
    Soak,
    PreparedChat,
}

impl Mutator {
    pub(super) fn active_entry(&self) -> Option<&ChatEntry> {
        self.active_chat.and_then(|index| self.chats.get(index))
    }

    /// Single source of truth for which approval card is shown across painting, hit-testing, input,
    /// and frame-presentation tracking.
    /// FlakeSignOff stays latched until closed (and cannot open over a chat card); chat cards
    /// prioritize Diagnostic > Soak > PreparedChat.
    pub(super) fn selected_approval_card(&self) -> Option<ApprovalCard> {
        if self.pending_flake_sign_off.is_some() {
            return Some(ApprovalCard::FlakeSignOff);
        }
        let shared = &self.active_entry()?.shared;
        if shared.pending_diagnostic.is_some() {
            Some(ApprovalCard::Diagnostic)
        } else if shared.pending_soak.is_some() {
            Some(ApprovalCard::Soak)
        } else if shared.unanswered_prepared_chat().is_some() {
            Some(ApprovalCard::PreparedChat)
        } else {
            None
        }
    }

    pub(super) fn active_pending_diagnostic(&self) -> Option<&DiagnosticConsentWire> {
        if self.selected_approval_card() != Some(ApprovalCard::Diagnostic) {
            return None;
        }
        self.active_entry()?.shared.pending_diagnostic.as_ref()
    }

    pub(super) fn active_pending_soak(&self) -> Option<&SoakConsentWire> {
        if self.selected_approval_card() != Some(ApprovalCard::Soak) {
            return None;
        }
        self.active_entry()?.shared.pending_soak.as_ref()
    }

    /// Whether a card the open conversation must answer stands over the
    /// content. Keyboard activation stays out of play for all of them; a durable
    /// Prepare-chat card additionally leaves sidebar chat rows pointer-live.
    pub(super) fn modal_consent_open(&self) -> bool {
        self.active_pending_diagnostic().is_some()
            || self.active_pending_soak().is_some()
            || self.active_pending_prepared_chat().is_some()
    }

    /// Returns the PreparedChat request only when no higher-priority card (like Diagnostic, which
    /// shares the same press) outranks it; the request stays durably pending until revealed.
    pub(super) fn active_pending_prepared_chat(&self) -> Option<&PreparedChatConsentWire> {
        if self.selected_approval_card() != Some(ApprovalCard::PreparedChat) {
            return None;
        }
        self.active_entry()?.shared.unanswered_prepared_chat()
    }

    pub(super) fn active_prepared_chat_consent_identity(
        &self,
    ) -> Option<PreparedChatConsentIdentity> {
        let entry = self.active_entry()?;
        let consent = self.active_pending_prepared_chat()?;
        Some(PreparedChatConsentIdentity {
            chat_identity: entry.identity().to_owned(),
            request_id: consent.request_id.clone(),
        })
    }

    pub(super) fn prepared_chat_body_scroll(&self) -> i32 {
        let Some(identity) = self.active_prepared_chat_consent_identity() else {
            return 0;
        };
        self.prepared_chat_body_scroll
            .as_ref()
            .filter(|(known, _)| *known == identity)
            .map_or(0, |(_, offset)| *offset)
    }

    pub(super) fn active_prepared_chat_consent_is_presented(&self) -> bool {
        self.active_prepared_chat_consent_identity().as_ref()
            == self.presented_prepared_chat_consent.as_ref()
    }

    pub(super) fn create_active_prepared_chat(&mut self) {
        self.prepared_chat_body_scroll = None;
        let Some(index) = self.active_chat else {
            return;
        };
        let Some(pending) = self.active_pending_prepared_chat().cloned() else {
            return;
        };
        if !self.active_prepared_chat_consent_is_presented() {
            // The host snapshot and an already-queued press can arrive in the
            // same UI turn. A press must not create a chat out of a card the
            // person has not seen yet.
            self.notice = Some(Notice::navigation_text(
                "notice.no_chat_was_prepared_wait_for_the_request_card_t_0c49c5",
            ));
            self.frames.invalidate();
            return;
        }
        let chat_id = self.next_chat_id;
        let chats = pending.total_chats();
        let chat_identity = self.chats[index].identity().to_owned();
        let request_id = pending.request_id.clone();
        let answer_projected = self.chats[index]
            .shared
            .begin_prepared_chat_answer(&request_id);
        debug_assert!(
            answer_projected,
            "the displayed Prepare-chat card changed during its pointer press"
        );
        self.show_prepared_chat_placeholders(&chat_identity, &pending, chat_id);
        // The temporary rows are laid into the list, right under the asking
        // chat or wherever its arrangement puts them, so the asking chat need
        // no longer stand at the place it held when the card was pressed.
        let Some(index) = self
            .chats
            .iter()
            .position(|entry| entry.identity() == chat_identity)
        else {
            self.remove_prepared_chat_placeholders(&chat_identity, &request_id);
            return;
        };
        // Closes the modal card immediately while temporary sidebar rows keep async creation
        // visible without blocking work; on refusal, the notice band and restored card take over.
        self.notice = None;
        let command = ChatHostWireCommand::PreparedChatDecision {
            prepared_chat_request_id: request_id.clone(),
            decision: PreparedChatDecisionWire::Create { chat_id },
        };
        match self.request_private_chat_host(index, command) {
            Ok(()) => {
                // Advances next_chat_id past the placeholder batch's ID range so new local chats
                // cannot collide before the host finishes creation (saturating_add guards against a
                // buggy host).
                let after_batch = chat_id.saturating_add(u64::try_from(chats).unwrap_or(u64::MAX));
                self.next_chat_id = self.next_chat_id.max(after_batch);
                // Registers awaited chat identities upfront because the host derives each prepared
                // chat's transcript name deterministically from request_id, avoiding a wait for
                // sliced catalog traversal.
                for target in (0..chats).map(|target| {
                    prepared_chat_target_identity_at(&chat_identity, &request_id, target)
                }) {
                    self.await_chat(target);
                }
            }
            Err(error) => {
                // Putting the card back takes the temporary rows out again,
                // which moves the asking chat once more.
                self.reopen_prepared_chat_answer(&chat_identity, &request_id);
                if let Some(index) = self
                    .chats
                    .iter()
                    .position(|entry| entry.identity() == chat_identity)
                {
                    self.report_chat_failure(
                        index,
                        format!("The Prepare chat press could not reach the chat host: {error:#}"),
                    );
                }
            }
        }
        self.frames.invalidate();
    }

    /// Grants or revokes the VM for the active chat (or all selected chats), binding the exact
    /// action to the phase currently shown to the user.
    pub(super) fn press_active_vm_control(&mut self) {
        if self.multi_selection_shown() {
            self.press_selection_vm_control();
            return;
        }
        let Some(index) = self.active_chat else {
            return;
        };
        let Some(view) = self.vm_control_view() else {
            return;
        };
        // Ignores clicks while a previous VM decision is still in flight; the control label itself
        // shows progress, avoiding false errors in the notice band on double-click.
        if view.decided {
            return;
        }
        let Some(action) = view.action else {
            self.notice = Some(Notice::navigation_text(
                "notice.this_chat_s_vm_is_already_shutting_down_its_slot_c71769",
            ));
            self.frames.invalidate();
            return;
        };
        // Clears any prior notice and updates the control optimistically in this frame because the
        // host round trip exceeds perceived responsiveness.
        self.notice = None;
        self.decide_vm(index, action);
        self.frames.invalidate();
    }

    /// Carry out a press on the VM control while several chats are
    /// selected: the one decision it shows, for every chat it shows it for.
    fn press_selection_vm_control(&mut self) {
        if !self.vm_control_is_offered() {
            return;
        }
        let control = self.selection_vm_control();
        if control.view.decided {
            return;
        }
        let Some(action) = control.view.action else {
            self.notice = Some(Notice::navigation_text(
                "notice.the_selected_chats_vms_are_already_shutting_down_126988",
            ));
            self.frames.invalidate();
            return;
        };
        self.notice = None;
        for index in control.chats {
            self.decide_vm(index, action);
        }
        self.frames.invalidate();
    }

    fn decide_vm(&mut self, index: usize, action: VmControlActionWire) {
        let chat_identity = self.chats[index].identity().to_owned();
        // What the chat says about its VM right now, which is what a later
        // answer to this decision is recognized against.
        let pressed_status = self.chats[index].shared.vm.clone();
        self.vm_control_decisions
            .retain(|decision| decision.chat_identity != chat_identity);
        self.vm_control_decisions.push(VmControlDecision {
            chat_identity: chat_identity.clone(),
            action,
            pressed_status,
            pressed_at: seeddesk_core::clock::behaviour(),
        });
        self.deliver_vm_decision(index, ChatHostWireCommand::VmControl { action });
    }

    /// If the chat has no live host (never messaged or exited), starts a providerless host (like
    /// Take Over) and queues the grant until attached; the first user message's host then inherits
    /// it.
    pub(super) fn deliver_vm_decision(&mut self, index: usize, command: ChatHostWireCommand) {
        let shared = &self.chats[index].shared;
        if shared.host_start_pending
            || chat_operation_route(shared.host.is_some(), shared.owner_active, &shared.liveness)
                == ChatOperationRoute::ResumeLocally
        {
            if let Err(error) = self.start_chat_host(index, FrontendHostStartPurpose::VmControl) {
                self.forget_vm_decision(index);
                self.report_chat_failure(
                    index,
                    unstarted_chat_press_notice(PressedControl::Vm, &error),
                );
                return;
            }
            self.chats[index].shared.vm_decision_awaiting_host = Some(command);
            self.notice = None;
            return;
        }
        // A decision that waited for its host is being carried out from
        // now, so the control's hold on it starts from now as well.
        let identity = self.chats[index].identity().to_owned();
        if let Some(decision) = self
            .vm_control_decisions
            .iter_mut()
            .find(|decision| decision.chat_identity == identity)
        {
            decision.pressed_at = seeddesk_core::clock::behaviour();
        }
        match self.request_private_chat_host(index, command) {
            // The control itself is what reports the outcome: the next
            // snapshot moves it to its new phase, and until it does the
            // control keeps saying what this press asked for.
            Ok(()) => self.notice = None,
            Err(error) => {
                self.forget_vm_decision(index);
                self.report_chat_failure(
                    index,
                    format!("The VM press could not reach the chat host: {error:#}"),
                );
            }
        }
    }

    pub(super) fn cancel_active_prepared_chat(&mut self) {
        self.prepared_chat_body_scroll = None;
        let Some(index) = self.active_chat else {
            return;
        };
        let Some(pending) = self.active_pending_prepared_chat().cloned() else {
            return;
        };
        let source_chat = self.chats[index].identity().to_owned();
        let request_id = pending.request_id.clone();
        let answer_projected = self.chats[index]
            .shared
            .begin_prepared_chat_answer(&request_id);
        debug_assert!(
            answer_projected,
            "the displayed Prepare-chat card changed during its decline"
        );
        if let Err(error) = self.request_private_chat_host(
            index,
            ChatHostWireCommand::PreparedChatDecision {
                prepared_chat_request_id: request_id.clone(),
                decision: PreparedChatDecisionWire::Cancel,
            },
        ) {
            self.chats[index]
                .shared
                .finish_prepared_chat_answer(&request_id);
            self.report_chat_failure(index, format!("Could not record the refusal: {error:#}"));
        }
        self.remove_prepared_chat_placeholders(&source_chat, &request_id);
        self.frames.invalidate();
    }

    /// Make one exact Prepare-chat card actionable again after its projected
    /// click failed before the host committed a decision.
    pub(super) fn reopen_prepared_chat_answer(&mut self, chat_identity: &str, request_id: &str) {
        if let Some(entry) = self
            .chats
            .iter_mut()
            .find(|entry| entry.identity() == chat_identity)
        {
            entry.shared.finish_prepared_chat_answer(request_id);
        }
        self.remove_prepared_chat_placeholders(chat_identity, request_id);
    }

    pub(super) fn active_diagnostic_consent_identity(&self) -> Option<DiagnosticConsentIdentity> {
        // A frame records the card only while it is the selected one, so a
        // request waiting under another card is never counted as seen.
        let entry = self.active_entry()?;
        let consent = self.active_pending_diagnostic()?;
        Some(DiagnosticConsentIdentity {
            chat_identity: entry.identity().to_owned(),
            request_id: consent.request_id.clone(),
            digest: consent.digest.clone(),
        })
    }

    pub(super) fn active_diagnostic_consent_is_presented(&self) -> bool {
        self.active_diagnostic_consent_identity().as_ref()
            == self.presented_diagnostic_consent.as_ref()
    }

    pub(super) fn active_soak_consent_identity(&self) -> Option<SoakConsentIdentity> {
        let entry = self.active_entry()?;
        let consent = self.active_pending_soak()?;
        Some(SoakConsentIdentity {
            chat_identity: entry.identity().to_owned(),
            operation_id: consent.operation_id.clone(),
            digest: consent.digest.clone(),
        })
    }

    pub(super) fn active_soak_consent_is_presented(&self) -> bool {
        self.active_soak_consent_identity().as_ref() == self.presented_soak_consent.as_ref()
    }

    pub(super) fn start_active_soak(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        let Some(pending) = self.active_pending_soak().cloned() else {
            return;
        };
        if !self.active_soak_consent_is_presented() {
            self.notice = Some(Notice::navigation_text(
                "notice.no_soak_was_started_wait_for_the_resource_reques_797b2d",
            ));
            self.frames.invalidate();
            return;
        }
        let command = ChatHostWireCommand::SoakDecision {
            operation_id: pending.operation_id,
            digest: pending.digest,
            decision: SoakDecisionWire::Start,
        };
        match self.request_private_chat_host(index, command) {
            Ok(()) => {
                self.chats[index].shared.pending_soak = None;
                self.notice = None;
            }
            Err(error) => self.report_chat_failure(
                index,
                format!("The Start soak press could not reach the chat host: {error:#}"),
            ),
        }
        self.frames.invalidate();
    }

    pub(super) fn deny_active_soak(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        let Some(pending) = self.active_pending_soak().cloned() else {
            return;
        };
        match self.request_private_chat_host(
            index,
            ChatHostWireCommand::SoakDecision {
                operation_id: pending.operation_id,
                digest: pending.digest,
                decision: SoakDecisionWire::Deny,
            },
        ) {
            Ok(()) => {
                self.chats[index].shared.pending_soak = None;
                self.notice = None;
            }
            Err(error) => self.report_chat_failure(
                index,
                format!("Could not record the flake-soak denial: {error:#}"),
            ),
        }
        self.frames.invalidate();
    }

    pub(super) fn review_active_diagnostic(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        let Some(pending) = self.active_pending_diagnostic().cloned() else {
            return;
        };
        if let Err(error) = self.request_private_chat_host(
            index,
            ChatHostWireCommand::DiagnosticReview {
                diagnostic_request_id: pending.request_id,
                digest: pending.digest,
            },
        ) {
            self.report_chat_failure(
                index,
                format!("Could not open the frozen diagnostic snapshot: {error:#}"),
            );
        }
        self.frames.invalidate();
    }

    pub(super) fn share_active_diagnostic(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        let Some(pending) = self.active_pending_diagnostic().cloned() else {
            return;
        };
        if !self.active_diagnostic_consent_is_presented() {
            // This can happen when the host snapshot and an already-queued
            // input press arrive in the same UI turn. The press must not act
            // on a permission card the person has not seen yet.
            self.notice = Some(Notice::navigation_text(
                "notice.nothing_was_shared_wait_for_the_permission_card_c42e0c",
            ));
            self.frames.invalidate();
            return;
        }
        let command = ChatHostWireCommand::DiagnosticDecision {
            diagnostic_request_id: pending.request_id,
            digest: pending.digest,
            decision: DiagnosticDecisionWire::ShareOnce,
        };
        match self.request_private_chat_host(index, command) {
            // The notice band reports refusals in its failure colour. An
            // accepted press is told by the card closing and the turn
            // continuing, so it says nothing there.
            Ok(()) => self.notice = None,
            Err(error) => self.report_chat_failure(
                index,
                format!("The Share once press could not reach the chat host: {error:#}"),
            ),
        }
        self.frames.invalidate();
    }

    pub(super) fn deny_active_diagnostic(&mut self) {
        let Some(index) = self.active_chat else {
            return;
        };
        let Some(pending) = self.active_pending_diagnostic().cloned() else {
            return;
        };
        if let Err(error) = self.request_private_chat_host(
            index,
            ChatHostWireCommand::DiagnosticDecision {
                diagnostic_request_id: pending.request_id,
                digest: pending.digest,
                decision: DiagnosticDecisionWire::Deny,
            },
        ) {
            self.report_chat_failure(index, format!("Could not record the denial: {error:#}"));
        }
        self.frames.invalidate();
    }

    pub(super) fn attach_safe_diagnostics(&mut self) {
        let Some(index) = self.active_chat else {
            self.set_navigation_notice("notice.chat_required", &[]);
            self.frames.invalidate();
            return;
        };
        self.chats[index].chat.follow_newest_after_reader_action();
        if let Err(error) =
            self.request_private_chat_host(index, ChatHostWireCommand::DiagnosticAttachSafe)
        {
            self.report_chat_failure(
                index,
                format!("Could not attach the safe diagnostic feed: {error:#}"),
            );
        }
        self.frames.invalidate();
    }

    pub(super) fn attach_recent_logs(&mut self) {
        let Some(index) = self.active_chat else {
            self.set_navigation_notice("notice.chat_required", &[]);
            self.frames.invalidate();
            return;
        };
        if let Err(error) = self
            .request_private_chat_host(index, ChatHostWireCommand::DiagnosticAttachRecentJournal)
        {
            self.report_chat_failure(
                index,
                format!("Could not freeze recent SeedDesk logs: {error:#}"),
            );
        }
        self.frames.invalidate();
    }

    pub(super) fn active_candidate_action(&self) -> Option<CandidateAction> {
        self.active_entry()?.header_candidate_action(
            self.merge_manager_model.snapshot.as_deref(),
            self.unreviewed_merge_held(),
        )
    }

    pub(super) fn active_blocked_try_reason(&self) -> Option<&str> {
        self.active_entry()?.header_blocked_try_reason(
            self.merge_manager_model.snapshot.as_deref(),
            self.unreviewed_merge_held(),
        )
    }

    /// Require keyboard_focus because modifier state can persist after focus is lost.
    pub(super) fn unreviewed_merge_held(&self) -> bool {
        self.keyboard_focus && self.modifiers.shift
    }

    /// The untested merge the open chat would take under a held Shift,
    /// whether or not it is held. Sending the press names that override
    /// explicitly, so the host authorizes the two kinds of press apart.
    pub(super) fn active_unreviewed_candidate_action(&self) -> Option<CandidateAction> {
        self.active_entry()?.unreviewed_candidate_action()
    }

    pub(super) fn active_candidate_advisory(&self) -> Option<&str> {
        self.active_entry()?.candidate_advisory()
    }

    /// Shows the Build preview tooltip only when hovered without Shift; Shift switches the control
    /// to Merge untested, which builds nothing.
    pub(super) fn build_preview_tooltip_shown(&self) -> bool {
        self.hovered.button == Some(ClickTarget::Candidate(CandidateAction::Try))
            && self
                .active_entry()
                .is_some_and(ChatEntry::try_builds_preview_first)
    }

    pub(super) fn active_candidate_control_is_visible(&self) -> bool {
        self.active_entry().is_some_and(|entry| {
            entry.header_candidate_control_is_visible(self.merge_manager_model.snapshot.as_deref())
        })
    }

    pub(super) fn window_menu_label(&self, entry: WindowMenuEntry) -> &'static str {
        match entry {
            WindowMenuEntry::NewChat => crate::localization::text("New chat"),
            WindowMenuEntry::AttachSafeDiagnostics => {
                crate::localization::text("Attach safe diagnostics")
            }
            WindowMenuEntry::AttachRecentLogs => {
                crate::localization::text("Attach recent SeedDesk logs…")
            }
            WindowMenuEntry::MergeManager => crate::localization::text("Merge manager"),
            WindowMenuEntry::Settings => crate::localization::text("Settings"),
            // The entry names the list it switches to rather than the one it
            // switches away from, so it reads as what picking it does.
            WindowMenuEntry::SwitchChatList if self.archive_open => {
                crate::localization::text("Working chats")
            }
            WindowMenuEntry::SwitchChatList => crate::localization::text("Archived chats"),
        }
    }

    pub(super) fn declare_window_menu(&mut self) {
        let labels = WindowMenuEntry::ALL.map(|entry| self.window_menu_label(entry));
        if self.declared_window_menu == labels {
            return;
        }
        self.window_menu.clear();
        for (entry, label) in WindowMenuEntry::ALL.iter().zip(labels) {
            self.window_menu.add_entry(entry.tag(), label.to_owned());
        }
        self.window_menu.commit();
        self.declared_window_menu = labels.to_vec();
    }

    /// Silently ignores unknown menu tags because the desktop only echoes tags this window
    /// declared; an unknown tag indicates state disagreement.
    pub(crate) fn activate_window_menu_entry(&mut self, tag: u32) {
        let Some(entry) = WindowMenuEntry::from_tag(tag) else {
            return;
        };
        let _ = diagnostic_line(format!("mutator_window_menu_activated tag={tag}\n"));
        if self.active_pending_diagnostic().is_some() {
            self.notice = Some(Notice::navigation_text(
                "notice.choose_review_locally_share_once_or_deny_on_the_5aca4f",
            ));
            self.frames.invalidate();
            return;
        }
        if self.active_pending_soak().is_some() {
            self.notice = Some(Notice::navigation_text(
                "notice.answer_the_pending_full_repository_flake_soak_re_57543b",
            ));
            self.frames.invalidate();
            return;
        }
        if self.active_pending_prepared_chat().is_some() {
            self.notice = Some(Notice::navigation_text(
                "notice.answer_the_pending_request_for_a_new_chat_first_eea59f",
            ));
            self.frames.invalidate();
            return;
        }
        match entry {
            WindowMenuEntry::NewChat => self.open_picker(),
            WindowMenuEntry::AttachSafeDiagnostics => self.attach_safe_diagnostics(),
            WindowMenuEntry::AttachRecentLogs => self.attach_recent_logs(),
            WindowMenuEntry::MergeManager => self.select_merge_manager(),
            WindowMenuEntry::Settings => self.select_settings(),
            WindowMenuEntry::SwitchChatList => self.toggle_archive_view(),
        }
        self.frames.invalidate();
    }
}
