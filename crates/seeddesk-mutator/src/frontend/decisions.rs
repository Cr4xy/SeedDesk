//! Retries person decisions when a host refuses as busy (no partial apply) or the window's
//! chat-host queue is full.
//! Question replies wait while their card is open and coordinator toggles wait indefinitely,
//! whereas Take Over and VM controls use a bounded budget because the user is watching.

use super::*;
use crate::questions::QuestionState;
use seeddesk_core::window_access::WindowSessionCommand;

/// How long a Take Over or VM press a chat refused only because it was busy
/// is offered to it again. Question replies wait for their card to settle and
/// coordinator presses until the chat takes them.
pub(crate) const BUSY_DECISION_RETRY_BUDGET: Duration = Duration::from_secs(15);
pub(crate) const BUSY_DECISION_RETRY_MAX_DELAY: Duration = Duration::from_secs(2);

/// The trusted control a person pressed, for saying what did not happen and
/// what to press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PressedControl {
    Allow,
    Resume,
    /// Another Take Over control: Add window, Stop control, Cancel.
    WindowControl,
    Vm,
    /// The Settings card's coordinator switch or one of its model toggles.
    Coordinator,
}

impl PressedControl {
    fn notice_key(self, busy: bool) -> &'static str {
        match (self, busy) {
            (Self::Allow, true) => "notice.busy_allow",
            (Self::Allow, false) => "notice.unstarted_allow",
            (Self::Resume, true) => "notice.busy_resume",
            (Self::Resume, false) => "notice.unstarted_resume",
            (Self::WindowControl, true) => "notice.busy_control",
            (Self::WindowControl, false) => "notice.unstarted_control",
            (Self::Vm, true) => "notice.busy_vm",
            (Self::Vm, false) => "notice.unstarted_vm",
            (Self::Coordinator, true) => "notice.busy_coordinator",
            (Self::Coordinator, false) => "notice.unstarted_coordinator",
        }
    }

    const fn outcome(self) -> &'static str {
        match self {
            Self::Allow => "the window was not handed over",
            Self::Resume => "control was not resumed",
            Self::WindowControl => "window control was not changed",
            Self::Vm => "the VM was not changed",
            Self::Coordinator => "coordinator mode was not changed",
        }
    }

    const fn again(self) -> &'static str {
        match self {
            Self::Allow => "please press Allow control again",
            Self::Resume => "please press Resume again",
            Self::WindowControl => "please press it again",
            Self::Vm => "please press the VM button again",
            Self::Coordinator => "please press it again in the chat's Settings",
        }
    }

    pub(crate) fn of_command(command: &ChatHostWireCommand) -> Option<Self> {
        match command {
            ChatHostWireCommand::WindowControl {
                request: WindowSessionCommand::Confirm { .. },
            } => Some(Self::Allow),
            ChatHostWireCommand::WindowControl {
                request: WindowSessionCommand::Resume,
            } => Some(Self::Resume),
            // A new name for the badges follows a rename by itself; nobody
            // pressed anything for it.
            ChatHostWireCommand::WindowControl {
                request: WindowSessionCommand::Label { .. },
            } => None,
            ChatHostWireCommand::WindowControl { .. } => Some(Self::WindowControl),
            ChatHostWireCommand::VmControl { .. } => Some(Self::Vm),
            ChatHostWireCommand::CoordinatorDecision { .. } => Some(Self::Coordinator),
            _ => None,
        }
    }

    pub(crate) const fn diagnostic_name(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Resume => "resume",
            Self::WindowControl => "window_control",
            Self::Vm => "vm",
            Self::Coordinator => "coordinator",
        }
    }
}

#[cfg(test)]
pub(crate) fn busy_press_notice(control: PressedControl) -> String {
    format!(
        "This chat was too busy to take that press in time, so {} — {}.",
        control.outcome(),
        control.again()
    )
}

fn busy_press_owned_notice(control: PressedControl) -> Notice {
    Notice::navigation_text(control.notice_key(true))
}

/// Transcript failures keep their original bytes; only the owned notice band
/// retains a descriptor for the current personal language.
pub(crate) fn unstarted_chat_press_notice(
    control: PressedControl,
    error: &anyhow::Error,
) -> String {
    format!(
        "This chat could not be started to take that press, so {} — {}. ({error:#})",
        control.outcome(),
        control.again()
    )
}

pub(crate) const BUSY_QUESTION_REPLY: &str =
    "The chat was too busy to take this reply. Your text is still here; send it again.";

pub(crate) const UNSENT_QUESTION_REPLY: &str =
    "SeedDesk could not get this reply to the chat in time. Your text is still here; send it again.";

/// Whether `command` is one person's decision the chat acts on at once, which
/// a busy chat refuses without applying any of it.
pub(crate) fn is_person_decision(command: &ChatHostWireCommand) -> bool {
    matches!(
        command,
        ChatHostWireCommand::VmControl { .. }
            | ChatHostWireCommand::CoordinatorDecision { .. }
            | ChatHostWireCommand::WindowControl { .. }
            | ChatHostWireCommand::QuestionReply { .. }
    )
}

pub(crate) fn decision_diagnostic_name(command: &ChatHostWireCommand) -> &'static str {
    if matches!(command, ChatHostWireCommand::WithdrawQueued { .. }) {
        "withdraw_queued"
    } else {
        PressedControl::of_command(command)
            .map_or("question_reply", PressedControl::diagnostic_name)
    }
}

/// Whether a reply says the chat was only busy and applied nothing.
pub(crate) fn refused_as_busy(response: &Result<ChatHostWireResponse>) -> bool {
    response
        .as_ref()
        .is_ok_and(|response| !response.ok && response.retryable)
}

#[derive(Debug)]
pub(crate) struct BusyDecisionRetry {
    pub(crate) command: ChatHostWireCommand,
    pub(crate) window_control_token: Option<u64>,
    first_refused_at: Instant,
    refusals: u32,
    /// When to offer it again; `None` while an offer is out.
    next_attempt: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BusyDecisionStep {
    /// Not a busy refusal of a person's decision: it is answered as ever.
    Settled,
    /// Refused as busy, or not sent for want of room in the queue, and
    /// offered again at this moment.
    RetryAt(Instant),
    GaveUp,
}

pub(super) fn withdrawal_origin(item: &str) -> &str {
    generated_host_command_item_prefix(item).unwrap_or(item)
}

/// Accounts for a reply to command: newer VM or window-control decisions supersede older pending
/// retries of the same kind, whereas question replies coalesce only per card key.
pub(crate) fn step_busy_decision(
    retries: &mut Vec<BusyDecisionRetry>,
    command: &ChatHostWireCommand,
    response: &Result<ChatHostWireResponse>,
    now: Instant,
) -> BusyDecisionStep {
    if !is_person_decision(command)
        && !matches!(command, ChatHostWireCommand::WithdrawQueued { .. })
    {
        return BusyDecisionStep::Settled;
    }
    if !refused_as_busy(response) {
        if let Some(position) = retries.iter().position(|retry| &retry.command == command) {
            retries.remove(position);
        }
        return BusyDecisionStep::Settled;
    }
    hold_decision(retries, command, now)
}

/// Account for a person's decision the window's chat-host queue had no room
/// for. The worker never saw it, so nothing of it was applied, and it is
/// offered again exactly like one the chat refused as busy.
pub(crate) fn hold_unsent_decision(
    retries: &mut Vec<BusyDecisionRetry>,
    command: &ChatHostWireCommand,
    now: Instant,
) -> BusyDecisionStep {
    if !is_person_decision(command)
        && !matches!(command, ChatHostWireCommand::WithdrawQueued { .. })
    {
        return BusyDecisionStep::Settled;
    }
    hold_decision(retries, command, now)
}

/// Keep `command` to be offered again. A question reply is bounded by its
/// card's lifetime and a coordinator press by nothing, rather than the shorter
/// budget for a control press.
fn hold_decision(
    retries: &mut Vec<BusyDecisionRetry>,
    command: &ChatHostWireCommand,
    now: Instant,
) -> BusyDecisionStep {
    let position = retries.iter().position(|retry| &retry.command == command);
    let position = position.unwrap_or_else(|| {
        retries.retain(|retry| match (&retry.command, command) {
            (
                ChatHostWireCommand::QuestionReply { key: previous, .. },
                ChatHostWireCommand::QuestionReply { key, .. },
            ) => previous != key,
            (
                ChatHostWireCommand::WithdrawQueued { item: previous },
                ChatHostWireCommand::WithdrawQueued { item },
            ) => withdrawal_origin(previous) != withdrawal_origin(item),
            _ => std::mem::discriminant(&retry.command) != std::mem::discriminant(command),
        });
        retries.push(BusyDecisionRetry {
            command: command.clone(),
            window_control_token: None,
            first_refused_at: now,
            refusals: 0,
            next_attempt: None,
        });
        retries.len() - 1
    });
    let retry = &mut retries[position];
    retry.refusals = retry.refusals.saturating_add(1);
    if !matches!(
        command,
        ChatHostWireCommand::QuestionReply { .. } | ChatHostWireCommand::CoordinatorDecision { .. }
    ) && now.saturating_duration_since(retry.first_refused_at) >= BUSY_DECISION_RETRY_BUDGET
    {
        retries.remove(position);
        return BusyDecisionStep::GaveUp;
    }
    let at = now + shared_submission_retry_delay(retry.refusals).min(BUSY_DECISION_RETRY_MAX_DELAY);
    retry.next_attempt = Some(at);
    BusyDecisionStep::RetryAt(at)
}

/// The decisions due to be offered again at `now`, each marked as out.
pub(crate) fn take_due_busy_decisions(
    retries: &mut [BusyDecisionRetry],
    now: Instant,
) -> Vec<(ChatHostWireCommand, Option<u64>)> {
    retries
        .iter_mut()
        .filter(|retry| retry.next_attempt.is_some_and(|at| at <= now))
        .map(|retry| {
            retry.next_attempt = None;
            (retry.command.clone(), retry.window_control_token)
        })
        .collect()
}

impl BusyDecisionRetry {
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.next_attempt
    }
}

impl Mutator {
    pub(super) fn settle_busy_decision(&mut self, result: &FrontendHostOperationResult) -> bool {
        if !is_person_decision(&result.command) {
            return false;
        }
        let Some(index) = self
            .chats
            .iter()
            .position(|entry| entry.identity() == result.identity)
        else {
            return false;
        };
        if matches!(result.command, ChatHostWireCommand::WindowControl { .. })
            && result.window_control_token != self.chats[index].shared.latest_window_control_token
        {
            return true;
        }
        let step = step_busy_decision(
            &mut self.chats[index].shared.busy_decisions,
            &result.command,
            &result.response,
            seeddesk_core::clock::behaviour(),
        );
        let action = decision_diagnostic_name(&result.command);
        match step {
            BusyDecisionStep::Settled => false,
            BusyDecisionStep::RetryAt(_) => {
                if let Some(retry) = self.chats[index]
                    .shared
                    .busy_decisions
                    .iter_mut()
                    .find(|retry| retry.command == result.command)
                {
                    retry.window_control_token = result.window_control_token;
                }
                let _ = diagnostic_line(format!(
                    "mutator_person_decision_held chat={} action={action}\n",
                    result.identity
                ));
                true
            }
            BusyDecisionStep::GaveUp => {
                let _ = diagnostic_line(format!(
                    "mutator_person_decision_unapplied chat={} action={action} reason=busy\n",
                    result.identity
                ));
                self.report_unapplied_decision(
                    &result.identity,
                    &result.command,
                    BUSY_QUESTION_REPLY,
                    busy_press_owned_notice,
                );
                if let ChatHostWireCommand::QuestionReply { key, .. } = &result.command {
                    self.retain_owned_question_error(
                        &result.identity,
                        key,
                        crate::ui::view::panels_localization::message(
                            "question.error.busy_reply",
                            &[],
                        ),
                    );
                }
                self.frames.invalidate();
                true
            }
        }
    }

    /// Reports an unapplied decision on the pressed control's notice or question card, and restores
    /// the control's pre-press offering.
    pub(super) fn report_unapplied_decision(
        &mut self,
        chat: &str,
        command: &ChatHostWireCommand,
        question: &str,
        notice: impl Fn(PressedControl) -> Notice,
    ) {
        if let ChatHostWireCommand::QuestionReply { key, .. } = command {
            self.question_reply_not_taken(chat, key, question);
            return;
        }
        let Some(control) = PressedControl::of_command(command) else {
            return;
        };
        if let Some(index) = self.chats.iter().position(|entry| entry.identity() == chat) {
            if control == PressedControl::Vm {
                self.forget_vm_decision(index);
            }
            if control == PressedControl::Coordinator {
                self.forget_coordinator_press(index);
            }
        }
        self.notice = Some(notice(control));
    }

    pub(super) fn dispatch_due_busy_decisions(&mut self) {
        let now = seeddesk_core::clock::behaviour();
        for index in self.chats.retry_candidate_indices() {
            if self.chats[index].shared.busy_decisions.is_empty() {
                continue;
            }
            // A closed card cannot take an answer. Forget its retry so the
            // queue remains bounded by the chat's pending question book.
            let shared = &mut self.chats[index].shared;
            shared.busy_decisions.retain(|retry| match &retry.command {
                ChatHostWireCommand::QuestionReply { key, .. } => shared
                    .questions
                    .iter()
                    .any(|card| card.key == *key && card.state == QuestionState::Pending),
                _ => true,
            });
            let due = take_due_busy_decisions(&mut self.chats[index].shared.busy_decisions, now);
            for (command, window_control_token) in due {
                if matches!(command, ChatHostWireCommand::VmControl { .. }) {
                    // The control keeps saying what the press asked for while
                    // the decision is still on its way.
                    let identity = self.chats[index].identity().to_owned();
                    if let Some(decision) = self
                        .vm_control_decisions
                        .iter_mut()
                        .find(|decision| decision.chat_identity == identity)
                    {
                        decision.pressed_at = now;
                    }
                }
                if let Err(error) = self.request_private_chat_host_with_window_token(
                    index,
                    command.clone(),
                    window_control_token,
                ) {
                    if let ChatHostWireCommand::WithdrawQueued { item } = &command {
                        self.restore_withdrawn_queued_message(index, withdrawal_origin(item));
                        self.chats[index]
                            .shared
                            .busy_decisions
                            .retain(|retry| retry.command != command);
                        self.report_chat_failure(
                            index,
                            format!("The queued message could not be deleted: {error:#}"),
                        );
                        self.frames.invalidate();
                        continue;
                    }
                    let identity = self.chats[index].identity().to_owned();
                    self.chats[index]
                        .shared
                        .busy_decisions
                        .retain(|retry| retry.command != command);
                    let _ = diagnostic_line(format!(
                        "mutator_person_decision_unapplied chat={identity} reason=unsent detail={}\n",
                        serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
                    ));
                    self.report_unapplied_decision(
                        &identity,
                        &command,
                        UNSENT_QUESTION_REPLY,
                        |control| Notice::navigation_text(control.notice_key(false)),
                    );
                    if let ChatHostWireCommand::QuestionReply { key, .. } = &command {
                        self.retain_owned_question_error(
                            &identity,
                            key,
                            crate::ui::view::panels_localization::message(
                                "question.error.unsent_reply",
                                &[],
                            ),
                        );
                    }
                    self.frames.invalidate();
                }
            }
        }
    }
}
