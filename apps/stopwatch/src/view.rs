//! Per-window drafts, admission and revision-fenced replies. No file I/O.
use super::*;
use crate::clock::{Operation, Request, Snapshot};
use seeddesk_app_documents::document::question::Choice;
use seeddesk_app_documents::document::{Question, Unsaved};
use seeddesk_app_widgets::controls::Look;
use seeddesk_app_widgets::status_line::Tone;
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

const NAME_BATCH: Duration = Duration::from_millis(250);
/// Bounded backlog of user actions accepted while an earlier request is still
/// awaiting its owner reply, so rapid clicks keep the UI responsive without
/// growing unboundedly if the background owner ever stalls.
const MAX_QUEUED: usize = 64;
/// Where the commands that bring back a kept draft are numbered from: far
/// above the countdowns' own, which count up from 1000 two at a time.
pub(super) const KEPT_DRAFT_COMMANDS: u32 = 0x4000_0000;
struct Draft {
    length: Field,
    duration_base: String,
    name: Field,
    /// The name the owner last took for this countdown, which is what the
    /// name line is compared against once the countdown itself is gone.
    name_base: String,
}
struct Pending {
    identity: u64,
    operation: Operation,
    field: (u64, u64),
    moment: Moment,
}
struct Queued {
    operation: Operation,
    field: (u64, u64),
    moment: Moment,
}
fn core_operation(operation: &Operation) -> &Operation {
    match operation {
        Operation::WithNames { then, .. } => core_operation(then),
        other => other,
    }
}
/// Background housekeeping requests that should not unfreeze hover-protected
/// controls if an unrelated expiry arrives in the same snapshot.
fn is_background_operation(operation: &Operation) -> bool {
    matches!(
        core_operation(operation),
        Operation::Rename { .. } | Operation::ConsumeMissed | Operation::RememberCountdown { .. }
    )
}
/// One-shot state transitions that cannot meaningfully repeat back-to-back
/// while the previous request has not updated the window yet.
fn is_duplicate_one_shot(previous: &Operation, next: &Operation) -> bool {
    match (core_operation(previous), core_operation(next)) {
        (Operation::Start, Operation::Start)
        | (Operation::Stop, Operation::Stop)
        | (Operation::Reset, Operation::Reset)
        | (Operation::Silence, Operation::Silence)
        | (Operation::Retry, Operation::Retry)
        | (Operation::ConsumeMissed, Operation::ConsumeMissed) => true,
        (
            Operation::StartCountdown { timer: a, .. },
            Operation::StartCountdown { timer: b, .. },
        )
        | (Operation::Hold(a), Operation::Hold(b))
        | (Operation::Resume(a), Operation::Resume(b))
        | (Operation::Restart(a), Operation::Restart(b))
        | (Operation::Clear(a), Operation::Clear(b))
        | (Operation::Remove(a), Operation::Remove(b)) => a == b,
        (
            Operation::RestartOccurrence { timer: ta, at: aa },
            Operation::RestartOccurrence { timer: tb, at: ab },
        ) => ta == tb && aa == ab,
        (
            Operation::RememberCountdown {
                timer: ta,
                total: a,
            },
            Operation::RememberCountdown {
                timer: tb,
                total: b,
            },
        ) => ta == tb && a == b,
        (Operation::SetChime(a), Operation::SetChime(b)) => a == b,
        _ => false,
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Closing {
    Save,
    Close,
}
pub struct View {
    epoch: Option<u64>,
    revision: u64,
    saved: u64,
    saving: bool,
    next_request: u64,
    pending: Option<Pending>,
    queued: VecDeque<Queued>,
    failure: Option<String>,
    unavailable: Option<String>,
    unavailable_message: Option<seeddesk_app_services::regional::OwnedMessage>,
    unavailable_detail: Option<String>,
    warning: Option<String>,
    refusal: Option<String>,
    refusal_reason: Option<crate::clock::RefusalReason>,
    send: Box<dyn FnMut(Request) -> Result<(), String>>,
    reconnect: Box<dyn FnMut() -> Result<(), String>>,
    names: BTreeMap<(u64, u64), String>,
    name_due: Option<Instant>,
    drafts: BTreeMap<(u64, u64), Draft>,
    pub(super) duration_base: String,
    name_base: String,
    /// A command number for every kept draft, held for as long as the draft
    /// is kept, whatever happens to the list of countdowns meanwhile.
    kept_commands: std::cell::RefCell<seeddesk_app_widgets::commands::Identities<(u64, u64)>>,
    active: Option<(u64, u64)>,
    lap_epoch: Option<u64>,
    delayed: Option<crate::owner::Reply>,
    delayed_pick: Option<u64>,
    suppressed_selection: u64,
    ringing: bool,
    uncertain: bool,
    closing: Option<Closing>,
    pub question: Option<Question<Unsaved>>,
    question_reason: Option<seeddesk_app_services::regional::OwnedMessage>,
    pub exit: bool,
}
fn action_sentence(
    operation: &Operation,
    added: Option<u64>,
    before: &Session,
    old_ids: &[u64],
    after: &Snapshot,
    moment: Moment,
) -> Option<crate::locale::Notice> {
    use crate::locale::{owned, Notice};
    if let Operation::WithNames { then, .. } = operation {
        return action_sentence(then, added, before, old_ids, after, moment);
    }
    let timer = |id| {
        after
            .timers
            .iter()
            .position(|old| *old == id)
            .map(|index| &after.session.countdowns[index])
    };
    let separate = match operation {
        Operation::StartCountdown { timer: id, total } | Operation::SetCountdown { timer: id, total } => timer(*id).filter(|timer| timer.label().len() > 4096).map(|timer| Notice::with_detail(owned("Counting down {duration}.", &[], None).with_message_argument("duration", format::phrase_message(*total)), timer.label().into())),
        Operation::Restart(id) | Operation::RestartOccurrence { timer: id, .. } => timer(*id).filter(|timer| timer.label().len() > 4096).map(|timer| Notice::with_detail(owned("Counting down {duration} again.", &[], None).with_message_argument("duration", format::phrase_message(timer.countdown.total())), timer.label().into())),
        Operation::Clear(id) => timer(*id).filter(|timer| timer.label().len() > 4096).map(|timer| Notice::with_detail(owned("The countdown was cleared.", &[], None), timer.label().into())),
        Operation::Add => added.and_then(timer).filter(|timer| timer.label().len() > 4096).map(|timer| Notice::with_detail(owned("A countdown was added. Type a length of time and press Enter, or press one of the chips.", &[], None), timer.label().into())),
        Operation::Remove(id) => old_ids.iter().position(|old| old == id).map(|index| &before.countdowns[index]).filter(|timer| timer.label().len() > 4096).map(|timer| {
            let message = if timer.countdown.is_running() || timer.countdown.is_held() { owned("The countdown was removed with {time} to go.", &[("time", &format::clock(timer.countdown.remaining_at(moment)))], None) } else { owned("The countdown was removed.", &[], None) };
            Notice::with_detail(message, timer.label().into())
        }),
        Operation::Swap(one, other) => timer(*one).zip(timer(*other)).filter(|(one, other)| one.label().len() > 4096 || other.label().len() > 4096).map(|(one, other)| Notice::with_detail(owned("The countdowns swapped places.", &[], None), format!("{}\n{}", one.label(), other.label()))),
        _ => None,
    };
    separate.or_else(|| {
        action_message(operation, added, before, old_ids, after, moment).map(Notice::bounded)
    })
}

fn finished_notice(timer: &model::Timer, at: Moment, zone: &TimeZone) -> crate::locale::Notice {
    if timer.label().len() > 4096 {
        crate::locale::Notice::with_detail(
            crate::locale::owned(
                "The countdown finished at {time}.",
                &[("time", &format::time_of_day(at, zone))],
                None,
            ),
            timer.label().into(),
        )
    } else {
        crate::locale::Notice::bounded(crate::locale::owned(
            "{name} finished at {time}.",
            &[
                ("name", timer.label()),
                ("time", &format::time_of_day(at, zone)),
            ],
            None,
        ))
    }
}

fn action_message(
    operation: &Operation,
    added: Option<u64>,
    before: &Session,
    old_ids: &[u64],
    after: &Snapshot,
    moment: Moment,
) -> Option<seeddesk_app_services::regional::OwnedMessage> {
    let timer = |id| {
        after
            .timers
            .iter()
            .position(|old| *old == id)
            .map(|index| &after.session.countdowns[index])
    };
    match operation {
        Operation::WithNames { then, .. } => {
            action_message(then, added, before, old_ids, after, moment)
        }
        Operation::Start => Some(crate::locale::owned("Counting.", &[], None)),
        Operation::Stop => Some(crate::locale::owned(
            "Stopped at {time}.",
            &[(
                "time",
                &(crate::paint::with_hundredths(after.session.stopwatch.elapsed_at(moment)))
                    .to_string(),
            )],
            None,
        )),
        Operation::Lap => after.session.stopwatch.laps.last().map(|total| {
            crate::locale::owned(
                "Lap {number} at {time}.",
                &[
                    ("number", &(after.session.stopwatch.laps.len()).to_string()),
                    ("time", &(crate::paint::with_hundredths(*total)).to_string()),
                ],
                None,
            )
        }),
        Operation::Reset => Some(crate::locale::owned("Cleared.", &[], None)),
        Operation::StartCountdown { timer: id, total }
        | Operation::SetCountdown { timer: id, total } => timer(*id).map(|timer| {
            crate::locale::owned(
                "{name}: counting down {duration}.",
                &[("name", timer.label())],
                None,
            )
            .with_message_argument("duration", format::phrase_message(*total))
        }),
        Operation::Hold(_) => Some(crate::locale::owned("Held.", &[], None)),
        Operation::Resume(id) => timer(*id).map(|timer| {
            crate::locale::owned(
                "{time} to go.",
                &[(
                    "time",
                    &(format::clock(timer.countdown.remaining_at(moment))).to_string(),
                )],
                None,
            )
        }),
        Operation::Restart(id) | Operation::RestartOccurrence { timer: id, .. } => {
            timer(*id).map(|timer| {
                crate::locale::owned(
                    "{name}: counting down {duration} again.",
                    &[("name", timer.label())],
                    None,
                )
                .with_message_argument("duration", format::phrase_message(timer.countdown.total()))
            })
        }
        Operation::Extend { timer: id, .. } | Operation::ExtendOccurrence { timer: id, .. } => {
            timer(*id).map(|timer| {
                crate::locale::owned(
                    "Another minute — {time} to go.",
                    &[(
                        "time",
                        &(format::clock(timer.countdown.remaining_at(moment))).to_string(),
                    )],
                    None,
                )
            })
        }
        Operation::Clear(id) => timer(*id)
            .map(|timer| crate::locale::owned("{name} cleared.", &[("name", timer.label())], None)),
        Operation::Add => added.and_then(timer).map(|timer| {
            crate::locale::owned(
                "Added {name}. Type a length of time and press Enter, or press one of the chips.",
                &[("name", timer.label())],
                None,
            )
        }),
        Operation::Remove(id) => old_ids.iter().position(|old| old == id).map(|index| {
            let timer = &before.countdowns[index];
            if timer.countdown.is_running() || timer.countdown.is_held() {
                crate::locale::owned(
                    "Removed {name} with {time} to go.",
                    &[
                        ("name", timer.label()),
                        (
                            "time",
                            &(format::clock(timer.countdown.remaining_at(moment))).to_string(),
                        ),
                    ],
                    None,
                )
            } else {
                crate::locale::owned("Removed {name}.", &[("name", timer.label())], None)
            }
        }),
        Operation::Swap(one, other) => timer(*one).zip(timer(*other)).map(|(one, other)| {
            crate::locale::owned(
                "{first} and {second} swapped places.",
                &[("first", one.label()), ("second", other.label())],
                None,
            )
        }),
        Operation::SetChime(true) => Some(crate::locale::owned("The chime is on.", &[], None)),
        Operation::SetChime(false) => Some(crate::locale::owned(
            "The chime is off. A countdown still finishes; it does so quietly.",
            &[],
            None,
        )),
        Operation::Silence => Some(crate::locale::owned(
            "Quiet. The countdown is still finished.",
            &[],
            None,
        )),
        Operation::RememberCountdown { .. }
        | Operation::Rename { .. }
        | Operation::Retry
        | Operation::ConsumeMissed => None,
    }
}

enum CloseReason<'a> {
    Owned(&'a seeddesk_app_services::regional::OwnedMessage),
    SaveFailure(&'a str),
    Other(&'a str),
}

fn save_question(
    width: i32,
    height: i32,
    text: &Text,
    reason: Option<CloseReason<'_>>,
) -> Question<Unsaved> {
    let plain = crate::locale::text("Close keeps the clocks running and drops this window's remaining drafts, while Save keeps the drafts and closes after saving.");
    let message = match reason {
        Some(CloseReason::Owned(reason)) => format!("{}\n\n{plain}", crate::locale::render(reason)),
        Some(CloseReason::SaveFailure(reason)) => format!("{}\n{reason}", crate::locale::text("The clocks could not be saved. Save tries again and closes once they are saved, Close closes only this window and drops its remaining drafts while the clocks keep running, and Stopwatch tries again at the next change.")),
        Some(CloseReason::Other(reason)) => format!("{reason}\n\n{plain}"),
        None => plain.to_owned(),
    };
    let mut question = Question::new(
        crate::locale::text("Close Stopwatch?"),
        message,
        vec![
            Choice::new(Unsaved::Discard, crate::locale::text("Close"), Look::Danger),
            Choice::new(Unsaved::Cancel, crate::locale::text("Cancel"), Look::Plain),
            Choice::new(Unsaved::Save, crate::locale::text("Save"), Look::Primary),
        ],
        1,
    );
    question.lay_out(
        seeddesk_app_drawing::geom::Rect::new(0, 0, width, height),
        text,
    );
    question
}

impl View {
    pub(super) fn remember_duration_baseline(&mut self, text: &str) {
        self.duration_base = text.to_owned();
    }
    pub(super) fn remember_name_baseline(&mut self, name: &str) {
        self.name_base = name.to_owned();
    }
    fn dirty(&self) -> bool {
        let newest = self.delayed.as_ref().map_or(self.revision, |reply| {
            self.revision.max(reply.snapshot.revision)
        });
        newest != self.saved
            || self.pending.is_some()
            || !self.queued.is_empty()
            || !self.names.is_empty()
    }
}
impl App {
    pub fn language_changed(&mut self) {
        let _ = self.said.refresh_language();
        if let Some(view) = &mut self.view {
            if let Some(message) = &view.unavailable_message {
                view.unavailable = Some(match &view.unavailable_detail {
                    Some(detail) => format!("{}\n{detail}", crate::locale::render(message)),
                    None => crate::locale::render(message),
                });
            }
            if let Some(question) = &mut view.question {
                let refusal = view.refusal.as_ref().map(|raw| {
                    view.refusal_reason.map_or_else(
                        || raw.clone(),
                        |source| crate::locale::text(source.key()).to_owned(),
                    )
                });
                let fresh = save_question(
                    self.width,
                    self.height,
                    &self.text,
                    view.question_reason
                        .as_ref()
                        .map(CloseReason::Owned)
                        .or_else(|| view.unavailable.as_deref().map(CloseReason::Other))
                        .or_else(|| refusal.as_deref().map(CloseReason::Other))
                        .or_else(|| view.failure.as_deref().map(CloseReason::SaveFailure)),
                );
                question.reword(
                    crate::locale::text("Close Stopwatch?"),
                    fresh.message(),
                    &[
                        crate::locale::text("Close"),
                        crate::locale::text("Cancel"),
                        crate::locale::text("Save"),
                    ],
                );
                question.lay_out(
                    seeddesk_app_drawing::geom::Rect::new(0, 0, self.width, self.height),
                    &self.text,
                );
            }
        }
        self.resized(self.width, self.height);
    }
    pub fn connected(&mut self, client: crate::owner::Client) {
        let client = std::rc::Rc::new(client);
        let sending = client.clone();
        self.connect_with(
            move |request| sending.send(request),
            move || client.reconnect(),
        );
    }
    pub fn connect_with(
        &mut self,
        send: impl FnMut(Request) -> Result<(), String> + 'static,
        reconnect: impl FnMut() -> Result<(), String> + 'static,
    ) {
        self.view = Some(View {
            epoch: None,
            revision: 0,
            saved: 0,
            saving: false,
            next_request: 1,
            pending: None,
            queued: VecDeque::new(),
            failure: None,
            warning: None,
            refusal: None,
            refusal_reason: None,
            unavailable: Some(crate::locale::text("Connecting to the clock owner…").into()),
            unavailable_detail: None,
            unavailable_message: Some(crate::locale::owned(
                "Connecting to the clock owner…",
                &[],
                None,
            )),
            send: Box::new(send),
            reconnect: Box::new(reconnect),
            names: BTreeMap::new(),
            name_due: None,
            drafts: BTreeMap::new(),
            duration_base: self.field.text().to_owned(),
            name_base: self.name_field.text().to_owned(),
            kept_commands: std::cell::RefCell::new(
                seeddesk_app_widgets::commands::Identities::with_start(KEPT_DRAFT_COMMANDS),
            ),
            active: None,
            lap_epoch: None,
            delayed: None,
            delayed_pick: None,
            suppressed_selection: 0,
            ringing: false,
            uncertain: false,
            closing: None,
            question: None,
            question_reason: None,
            exit: false,
        });
        #[cfg(test)]
        {
            self.test_owner = None;
        }
        self.sync_retry_moved();
    }
    pub(super) fn discard_automatic_selection(&mut self) {
        self.stable.discard_pending();
        if let Some(view) = &mut self.view {
            view.delayed_pick = None;
            view.suppressed_selection = view.revision.max(
                view.delayed
                    .as_ref()
                    .map_or(0, |reply| reply.snapshot.revision),
            );
        }
    }
    pub(super) fn send_operation(&mut self, operation: Operation) -> bool {
        self.send_operation_captured(operation, self.now, self.field.token())
    }
    fn send_operation_captured(
        &mut self,
        operation: Operation,
        moment: Moment,
        field: (u64, u64),
    ) -> bool {
        #[cfg(test)]
        crate::fixture::connect(self);
        let Some(view) = &mut self.view else {
            return false;
        };
        view.name_due = None;
        if let Some(reason) = &view.unavailable {
            let reason = reason.clone();
            if let Some(message) = &view.unavailable_message {
                crate::locale::say(
                    &mut self.said,
                    message.clone(),
                    Tone::Trouble,
                    view.unavailable_detail.clone().unwrap_or_default(),
                );
            } else {
                self.complain(reason);
            }
            return true;
        }
        let Some(epoch) = view.epoch else {
            return true;
        };
        if view
            .active
            .is_some_and(|active| active.0 != epoch || !self.timer_ids.contains(&active.1))
            && matches!(
                core_operation(&operation),
                Operation::RememberCountdown { .. }
                    | Operation::StartCountdown { .. }
                    | Operation::SetCountdown { .. }
                    | Operation::Extend { .. }
                    | Operation::ExtendOccurrence { .. }
                    | Operation::Hold(_)
                    | Operation::Resume(_)
                    | Operation::Restart(_)
                    | Operation::RestartOccurrence { .. }
                    | Operation::Clear(_)
            )
        {
            view.queued.clear();
            self.complain_owned(crate::locale::owned("The clock owner changed. Your draft is kept; choose its countdown again before applying it.", &[], None));
            return true;
        }
        if let Some(pending) = &view.pending {
            let last = view
                .queued
                .back()
                .map_or(&pending.operation, |queued| &queued.operation);
            if is_duplicate_one_shot(last, &operation) {
                return true;
            }
            if view.queued.len() >= MAX_QUEUED {
                self.complain_owned(crate::locale::owned("The previous clock action is still being answered. Choose the next action after it finishes.", &[], None));
                return true;
            }
            view.queued.push_back(Queued {
                operation,
                field,
                moment,
            });
            return true;
        }
        view.refusal = None;
        view.refusal_reason = None;
        let names: Vec<_> = if matches!(operation, Operation::ConsumeMissed) {
            Vec::new()
        } else {
            view.names
                .iter()
                .filter(|(key, _)| key.0 == epoch && self.timer_ids.contains(&key.1))
                .map(|(key, name)| (key.1, name.clone()))
                .collect()
        };
        let operation = if names.is_empty() {
            operation
        } else {
            Operation::WithNames {
                names,
                then: Box::new(operation),
            }
        };
        let identity = view.next_request;
        let Some(next) = identity.checked_add(1) else {
            view.queued.clear();
            self.complain_owned(crate::locale::owned(
                "The clock request identities are exhausted. Reopen this view.",
                &[],
                None,
            ));
            return true;
        };
        let request = Request {
            protocol: crate::clock::PROTOCOL,
            epoch,
            identity,
            moment,
            operation: operation.clone(),
        };
        match (view.send)(request) {
            Ok(()) => {
                view.next_request = next;
                view.pending = Some(Pending {
                    identity,
                    operation,
                    field,
                    moment,
                });
                view.name_due = None;
            }
            Err(reason) => {
                view.queued.clear();
                view.unavailable = Some(format!(
                    "{}\n{reason}",
                    crate::locale::text("The clock request could not be sent.")
                ));
                view.unavailable_message = Some(crate::locale::owned(
                    "The clock request could not be sent.",
                    &[],
                    None,
                ));
                view.unavailable_detail = Some(reason);
                self.sync_retry_moved();
            }
        }
        #[cfg(test)]
        crate::fixture::pump(self);
        true
    }
    pub(super) fn clock_epoch(&self) -> Option<u64> {
        self.view.as_ref().and_then(|view| view.epoch)
    }
    /// Whether the stopwatch runs in the newest state this view has, including
    /// one held back while the pointer protects the list.
    pub(super) fn stopwatch_running_now(&self) -> bool {
        self.view
            .as_ref()
            .and_then(|view| view.delayed.as_ref())
            .filter(|reply| Some(reply.snapshot.epoch) == self.clock_epoch())
            .map_or(&self.session.stopwatch, |reply| {
                &reply.snapshot.session.stopwatch
            })
            .is_running()
    }
    pub(super) fn timer_id(&self, index: usize) -> Option<u64> {
        self.timer_ids.get(index).copied()
    }
    pub(super) fn current_timer_id(&self) -> Option<u64> {
        self.timer_id(self.picked)
    }
    pub fn clock_event(&mut self, event: crate::owner::Event) {
        match event {
            crate::owner::Event::Divider { memory, chosen } => {
                // A divider the person took hold of while this was read keeps
                // where they put it.
                self.laps_split.adopt_recalled(&memory, chosen);
                self.clamp_scroll();
            }
            crate::owner::Event::Unavailable(reason) => {
                if let Some(view) = &mut self.view {
                    let uncertain = view.pending.take().is_some();
                    view.uncertain |= uncertain;
                    let heading = if view.uncertain {
                        "The last action may have reached the clock. Retry refreshes its state; it does not repeat that action."
                    } else {
                        "The clock is unavailable."
                    };
                    view.unavailable_message = Some(crate::locale::owned(heading, &[], None));
                    view.unavailable_detail = Some(reason.clone());
                    view.unavailable = Some(format!("{}\n{reason}", crate::locale::text(heading)));
                    match view.closing {
                        Some(Closing::Close) => view.exit = true,
                        Some(Closing::Save) => {
                            view.question_reason = None;
                            view.question = Some(save_question(
                                self.width,
                                self.height,
                                &self.text,
                                view.unavailable.as_deref().map(CloseReason::Other),
                            ))
                        }
                        None => {}
                    }
                    view.closing = None;
                    view.queued.clear();
                }
                self.sync_retry_moved();
            }
            crate::owner::Event::State(reply) => self.clock_reply(*reply),
        }
    }
    pub(super) fn clock_reply(&mut self, mut reply: crate::owner::Reply) {
        let before_controls = self.controls_raw();
        let before_countdown = self
            .frozen_controls
            .as_ref()
            .map_or(self.countdown(), |controls| controls.countdown);
        let Some(view) = &mut self.view else {
            return;
        };
        if view.epoch == Some(reply.snapshot.epoch)
            && reply.snapshot.revision
                < view
                    .revision
                    .max(view.delayed.as_ref().map_or(0, |old| old.snapshot.revision))
        {
            return;
        }
        let initial_snapshot = view.epoch.is_none();
        let was_unavailable = view.unavailable.is_some() || initial_snapshot;
        // Keep the actual model/layout held steady while targets are protected.
        // Persistence status and the exact action receipt still settle at once.
        let mut completed = None;
        let mut sentence = None;
        let mut own_control_action = false;
        if let Some(receipt) = &reply.receipt {
            if view
                .pending
                .as_ref()
                .is_some_and(|pending| pending.identity == receipt.identity)
            {
                let pending = view.pending.take().expect("matching request");
                own_control_action = !is_background_operation(&pending.operation);
                if let Some(reason) = &receipt.refusal {
                    view.refusal = Some(reason.clone());
                    view.refusal_reason = receipt.refusal_reason;
                    if let Some(source) = receipt.refusal_reason {
                        crate::locale::say(
                            &mut self.said,
                            crate::locale::owned(source.key(), &[], None),
                            Tone::Trouble,
                            String::new(),
                        );
                    } else {
                        crate::locale::say(
                            &mut self.said,
                            crate::locale::owned(
                                "The clock action could not be completed.",
                                &[],
                                None,
                            ),
                            Tone::Trouble,
                            reason.clone(),
                        );
                    }
                    if view.closing.is_some() {
                        view.question_reason = None;
                        view.question = Some(save_question(
                            self.width,
                            self.height,
                            &self.text,
                            Some(CloseReason::Other(reason)),
                        ));
                    }
                    view.closing = None;
                    view.queued.clear();
                } else {
                    let names = match &pending.operation {
                        Operation::Rename { timer, name } => vec![(*timer, name.clone())],
                        Operation::WithNames { names, .. } => names.clone(),
                        _ => Vec::new(),
                    };
                    for (timer, name) in names {
                        let key = (reply.snapshot.epoch, timer);
                        if view.names.get(&key) == Some(&name) {
                            view.names.remove(&key);
                        }
                        // Only the name the owner took becomes what later
                        // text is compared against.
                        if view.active == Some(key) {
                            view.name_base.clone_from(&name);
                        } else if let Some(draft) = view.drafts.get_mut(&key) {
                            draft.name_base = name;
                        }
                    }
                    if view.names.is_empty() {
                        view.name_due = None;
                    }
                    sentence = action_sentence(
                        &pending.operation,
                        receipt.added,
                        &self.session,
                        &self.timer_ids,
                        &reply.snapshot,
                        pending.moment,
                    );
                    completed = Some((pending.operation, receipt.added, pending.field));
                }
            }
        }
        view.names.retain(|(epoch, id), _| {
            *epoch == reply.snapshot.epoch && reply.snapshot.timers.contains(id)
        });
        if view.names.is_empty() {
            view.name_due = None;
        }
        view.saved = reply.snapshot.saved_revision;
        view.saving = reply.snapshot.saving;
        view.failure.clone_from(&reply.snapshot.failure);
        view.warning.clone_from(&reply.snapshot.warning);
        view.unavailable = None;
        view.unavailable_message = None;
        view.unavailable_detail = None;
        view.uncertain = false;
        view.ringing = reply.snapshot.ringing;
        if view.closing == Some(Closing::Save) && view.failure.is_some() {
            view.closing = None;
            view.question_reason = None;
            view.question = Some(save_question(
                self.width,
                self.height,
                &self.text,
                view.failure.as_deref().map(CloseReason::SaveFailure),
            ));
        }
        if self.stable.protected()
            && !own_control_action
            && completed.is_none()
            && view.epoch == Some(reply.snapshot.epoch)
            && self.timer_ids != reply.snapshot.timers
        {
            // Compare notices with the latest held state, not the older layout.
            let prior = view.delayed.as_ref().map(|held| &held.snapshot);
            for (timer, id) in reply
                .snapshot
                .session
                .countdowns
                .iter()
                .zip(&reply.snapshot.timers)
            {
                let already = prior.map_or_else(
                    || {
                        self.timer_ids
                            .iter()
                            .position(|old| old == id)
                            .is_some_and(|index| {
                                self.session.countdowns[index].countdown == timer.countdown
                            })
                    },
                    |prior| {
                        prior
                            .timers
                            .iter()
                            .position(|old| old == id)
                            .is_some_and(|index| {
                                prior.session.countdowns[index].countdown == timer.countdown
                            })
                    },
                );
                if let Countdown::Ringing(ran_out) = timer.countdown {
                    if !already {
                        let notice = finished_notice(timer, ran_out.at, &self.zone);
                        crate::locale::say(
                            &mut self.said,
                            notice.message,
                            Tone::Quiet,
                            notice.detail,
                        );
                        view.delayed_pick = Some(*id);
                    }
                }
                if let Some(index) = self.timer_ids.iter().position(|old| old == id) {
                    if timer.countdown.is_ringing()
                        || self.session.countdowns[index].countdown.is_ringing()
                    {
                        self.session.countdowns[index].countdown = timer.countdown;
                    }
                }
            }
            view.delayed_pick = view.delayed_pick.filter(|id| {
                reply
                    .snapshot
                    .timers
                    .iter()
                    .position(|timer| timer == id)
                    .is_some_and(|index| {
                        reply.snapshot.session.countdowns[index]
                            .countdown
                            .is_ringing()
                    })
            });
            reply.receipt = None;
            view.delayed = Some(reply);
            if self.controls_live() != before_controls {
                self.frozen_controls = Some(FrozenControls {
                    buttons: before_controls,
                    countdown: before_countdown,
                });
            }
            self.follow_queued();
            self.follow_close();
            self.sync_retry_moved();
            return;
        }
        let field_current = completed
            .as_ref()
            .is_some_and(|(_, _, field)| *field == self.field.token());
        let epoch_changed = view
            .epoch
            .is_some_and(|epoch| epoch != reply.snapshot.epoch);
        let old_ringing: Vec<_> = view.delayed.as_ref().map_or_else(
            || {
                self.session
                    .countdowns
                    .iter()
                    .zip(&self.timer_ids)
                    .filter_map(|(timer, id)| timer.countdown.is_ringing().then_some(*id))
                    .collect()
            },
            |held| {
                held.snapshot
                    .session
                    .countdowns
                    .iter()
                    .zip(&held.snapshot.timers)
                    .filter_map(|(timer, id)| timer.countdown.is_ringing().then_some(*id))
                    .collect()
            },
        );
        let delayed_pick = view.delayed_pick.take();
        view.delayed = None;
        let selected = self.timer_ids.get(self.picked).copied();
        let old_length = format::editable_duration(self.picked_timer().length());
        let old_name = self.picked_timer().name.clone();
        let draft_length = self.focus == Some(Focus::Length) || self.field.text() != old_length;
        let draft_name = self.focus == Some(Focus::Name) || self.name_field.text() != old_name;
        let Snapshot {
            epoch,
            revision,
            session,
            timers,
            ringing,
            lap_epoch,
            ..
        } = reply.snapshot;
        let missed = session.missed.clone();
        self.session = session;
        self.timer_ids = timers;
        if self
            .view
            .as_ref()
            .is_none_or(|view| view.epoch != Some(epoch) || view.lap_epoch != Some(lap_epoch))
        {
            *self.lap_cache.borrow_mut() = model::LapCache::default();
        }
        self.lap_cache
            .borrow_mut()
            .append(&self.session.stopwatch.laps);
        let view = self.view.as_mut().expect("connected view");
        if view.epoch != Some(epoch) {
            view.suppressed_selection = 0;
            view.queued.clear();
        }
        view.epoch = Some(epoch);
        view.lap_epoch = Some(lap_epoch);
        view.revision = revision;
        view.ringing = ringing;
        for ((name_epoch, timer), name) in &view.names {
            if *name_epoch == epoch {
                if let Some(index) = self.timer_ids.iter().position(|id| id == timer) {
                    self.session.countdowns[index].name.clone_from(name);
                }
            }
        }
        let removed = selected.is_some_and(|id| !self.timer_ids.contains(&id));
        if !epoch_changed && !removed {
            self.picked = selected
                .and_then(|id| self.timer_ids.iter().position(|timer| *timer == id))
                .unwrap_or(0);
        } else {
            self.picked = self
                .picked
                .min(self.session.countdowns.len().saturating_sub(1));
        }
        if view.active.is_none() {
            view.active = self.timer_ids.get(self.picked).map(|id| (epoch, *id));
        }
        // Lines holding a kept draft are never refreshed from the countdown
        // the buttons happen to act on.
        let follows = self.fields_follow_picked();
        if !draft_length && !epoch_changed && !removed && follows {
            let length = format::editable_duration(self.picked_timer().length());
            if self.field.text() != length {
                self.field.set(length);
            }
            self.view
                .as_mut()
                .unwrap()
                .remember_duration_baseline(self.field.text());
        }
        if !draft_name && !epoch_changed && !removed && follows {
            let name = self.picked_timer().name.clone();
            if self.name_field.text() != name {
                self.name_field.set(name.clone());
            }
            // A name this view has queued but the owner has not taken yet is
            // shown on the countdown already; it is not yet a baseline.
            let view = self.view.as_mut().unwrap();
            if view
                .active
                .is_none_or(|active| !view.names.contains_key(&active))
            {
                view.remember_name_baseline(&name);
            }
        }
        if epoch_changed || removed {
            self.buttons.cancel();
            self.face_drag.cancel();
            self.stable.discard_pending();
            self.complain_owned(crate::locale::owned(if epoch_changed { "The clock owner changed. Your draft is kept; choose its countdown again before applying it." } else { "That countdown was removed in another view. Your draft is kept; choose a countdown before applying it." }, &[], None));
            // A removed identity can never silently become the replacement.
        }
        if let Some((operation, added, _field)) = completed {
            let action = match operation {
                Operation::WithNames { then, .. } => *then,
                operation => operation,
            };
            match action {
                Operation::RememberCountdown { timer, total } => {
                    let view = self.view.as_mut().unwrap();
                    if view.active == Some((epoch, timer)) && field_current {
                        view.remember_duration_baseline(self.field.text());
                    }
                    if let Some(draft) = view.drafts.get_mut(&(epoch, timer)) {
                        if format::parse_duration(draft.length.text()) == Some(total) {
                            draft.duration_base = draft.length.text().to_owned();
                        }
                    }
                }
                Operation::Add => {
                    if let Some(index) =
                        added.and_then(|id| self.timer_ids.iter().position(|timer| *timer == id))
                    {
                        self.tab = Tab::Countdown;
                        self.pick(index);
                        self.focus = Some(Focus::Length);
                        self.field.select_all();
                    }
                }
                Operation::StartCountdown { .. } | Operation::SetCountdown { .. } => {
                    if field_current {
                        self.field
                            .set(format::editable_duration(self.picked_timer().length()));
                        self.view
                            .as_mut()
                            .unwrap()
                            .remember_duration_baseline(self.field.text());
                        self.focus = None;
                    }
                    self.tab = Tab::Countdown;
                }
                Operation::Remove(_) if removed => {
                    if !self.take_fields() {
                        self.load_fields();
                    }
                }
                Operation::Reset => {
                    self.scroll.reset();
                }
                Operation::Lap => {
                    self.scroll.reset();
                }
                _ => {}
            }
        }
        if let Some(sentence) = sentence {
            crate::locale::say(
                &mut self.said,
                sentence.message,
                seeddesk_app_widgets::status_line::Tone::Quiet,
                sentence.detail,
            );
        }
        let finished = self
            .session
            .countdowns
            .iter()
            .zip(&self.timer_ids)
            .filter_map(|(timer, id)| {
                (timer.countdown.is_ringing() && !old_ringing.contains(id)).then_some(*id)
            })
            .next_back();
        if let Some(id) = finished {
            if let Some(index) = self.timer_ids.iter().position(|timer| *timer == id) {
                let timer = &self.session.countdowns[index];
                if let Countdown::Ringing(ran_out) = timer.countdown {
                    let notice = finished_notice(timer, ran_out.at, &self.zone);
                    crate::locale::say(&mut self.said, notice.message, Tone::Quiet, notice.detail);
                }
            }
        }
        if let Some(id) = finished.or(delayed_pick.filter(|id| {
            self.timer_ids
                .iter()
                .position(|timer| timer == id)
                .is_some_and(|index| self.session.countdowns[index].countdown.is_ringing())
        })) {
            let automatic_allowed = self
                .view
                .as_ref()
                .is_some_and(|view| revision > view.suppressed_selection);
            if automatic_allowed && self.may_pick_automatically() {
                if let Some(id) = self.stable.offer(id) {
                    self.pick_automatically(id);
                }
            } else {
                self.stable.discard_pending();
            }
        }
        if own_control_action || epoch_changed || removed || was_unavailable {
            self.frozen_controls = None;
        } else if self.stable.protected() && self.controls_live() != before_controls {
            self.frozen_controls = Some(FrozenControls {
                buttons: before_controls,
                countdown: before_countdown,
            });
        }
        if !missed.is_empty() {
            let notice = missed_notice(&missed, &self.zone);
            crate::locale::say(&mut self.said, notice.message, Tone::Quiet, notice.detail);
            if self
                .view
                .as_ref()
                .is_some_and(|view| view.pending.is_none() && view.queued.is_empty())
            {
                self.send_operation(Operation::ConsumeMissed);
            }
        }
        if initial_snapshot {
            if !self.tab_chosen && self.pointer.is_none() && self.focus.is_none() {
                let countdown_wants_attention = self.session.stopwatch.is_clear()
                    && (self.session.any_ringing()
                        || !missed.is_empty()
                        || self
                            .session
                            .countdowns
                            .iter()
                            .any(|timer| timer.countdown.is_running()));
                if countdown_wants_attention {
                    self.tab = Tab::Countdown;
                    if let Some(ringing_index) = self
                        .session
                        .countdowns
                        .iter()
                        .position(|timer| timer.countdown.is_ringing())
                    {
                        self.picked = ringing_index;
                        if let Some(view) = &mut self.view {
                            view.active = self.timer_ids.get(self.picked).map(|id| (epoch, *id));
                        }
                        self.load_fields();
                    }
                    self.reveal_picked();
                }
            }
            self.tab_chosen = true;
        }
        self.clamp_scroll();
        self.follow_queued();
        self.follow_close();
        self.sync_retry_moved();
    }
    fn follow_queued(&mut self) {
        while let Some(next) = self
            .view
            .as_mut()
            .filter(|view| view.pending.is_none() && view.unavailable.is_none())
            .and_then(|view| view.queued.pop_front())
        {
            self.send_operation_captured(next.operation, next.moment, next.field);
        }
    }
    pub(super) fn settle_clock_reply(&mut self) {
        if self.stable.protected() {
            return;
        }
        let delayed = self.view.as_ref().and_then(|view| view.delayed.clone());
        if let Some(reply) = delayed {
            self.clock_reply(reply);
        }
    }
    pub(super) fn keep_fields(&mut self) {
        let Some(view) = &mut self.view else {
            return;
        };
        let Some(active) = view.active else {
            return;
        };
        let length = std::mem::replace(&mut self.field, Field::new(String::new()));
        let name = std::mem::replace(
            &mut self.name_field,
            Field::new(String::new()).with_limit(usize::MAX),
        );
        let duration_base = std::mem::take(&mut view.duration_base);
        let name_base = std::mem::take(&mut view.name_base);
        view.drafts.insert(
            active,
            Draft {
                length,
                duration_base,
                name,
                name_base,
            },
        );
    }
    pub(super) fn take_fields(&mut self) -> bool {
        let Some(view) = &mut self.view else {
            return false;
        };
        let Some(epoch) = view.epoch else {
            return false;
        };
        let Some(timer) = self.timer_ids.get(self.picked).copied() else {
            return false;
        };
        let active = (epoch, timer);
        view.active = Some(active);
        if let Some(draft) = view.drafts.remove(&active) {
            self.field = draft.length;
            view.duration_base = draft.duration_base;
            self.name_field = draft.name;
            view.name_base = draft.name_base;
            true
        } else {
            false
        }
    }
    /// Whether a countdown this view no longer has can be the target of
    /// `key`: removed in another view, or one of an owner that was replaced.
    fn gone(&self, key: (u64, u64)) -> bool {
        self.view
            .as_ref()
            .is_none_or(|view| view.epoch != Some(key.0))
            || !self.timer_ids.contains(&key.1)
    }
    /// Kept drafts for gone countdowns with typed text (active one first, then by identity order).
    /// Selecting countdowns never applies or drops them; only explicit apply or drop does.
    pub(super) fn kept_drafts(&self) -> Vec<((u64, u64), String)> {
        let Some(view) = &self.view else {
            return Vec::new();
        };
        let edited = |length: &Field, duration_base: &str, name: &Field, name_base: &str| {
            length.text() != duration_base || name.text() != name_base
        };
        let mut kept = Vec::new();
        if let Some(active) = view.active.filter(|active| self.gone(*active)) {
            if edited(
                &self.field,
                &view.duration_base,
                &self.name_field,
                &view.name_base,
            ) {
                kept.push((active, self.name_field.text().to_owned()));
            }
        }
        for (key, draft) in &view.drafts {
            if self.gone(*key)
                && edited(
                    &draft.length,
                    &draft.duration_base,
                    &draft.name,
                    &draft.name_base,
                )
            {
                kept.push((*key, draft.name.text().to_owned()));
            }
        }
        kept
    }
    /// The command number of each kept draft, numbered once and never again.
    pub(super) fn kept_draft_commands(&self) -> Vec<(u32, (u64, u64), String)> {
        let Some(view) = &self.view else {
            return Vec::new();
        };
        let kept = self.kept_drafts();
        let mut commands = view.kept_commands.borrow_mut();
        commands.reconcile(kept.iter().map(|(key, _)| *key));
        kept.into_iter()
            .filter_map(|(key, name)| commands.action(&key).map(|action| (action, key, name)))
            .collect()
    }
    pub(super) fn kept_draft_shown(&self) -> bool {
        self.view
            .as_ref()
            .and_then(|view| view.active)
            .is_some_and(|active| self.kept_drafts().first().map(|(key, _)| *key) == Some(active))
    }
    pub(super) fn fields_target_live(&self) -> bool {
        self.view
            .as_ref()
            .and_then(|view| view.epoch)
            .zip(self.timer_ids.get(self.picked).copied())
            .is_some_and(|target| !self.gone(target))
    }
    pub(super) fn fields_follow_picked(&self) -> bool {
        self.view.as_ref().is_none_or(|view| {
            view.active.is_none()
                || view.active == view.epoch.zip(self.timer_ids.get(self.picked).copied())
        })
    }
    /// Bring a kept draft back into the lines, putting away what they held.
    /// The buttons go on acting on the countdown they act on.
    pub(super) fn show_kept_draft(&mut self, key: (u64, u64)) -> bool {
        if self
            .view
            .as_ref()
            .is_none_or(|view| view.active == Some(key))
            || !self.kept_drafts().iter().any(|(kept, _)| *kept == key)
        {
            return false;
        }
        self.blur();
        self.picker.close();
        self.keep_fields();
        let view = self.view.as_mut().expect("a connected view");
        let Some(draft) = view.drafts.remove(&key) else {
            return false;
        };
        view.active = Some(key);
        self.field = draft.length;
        view.duration_base = draft.duration_base;
        self.name_field = draft.name;
        view.name_base = draft.name_base;
        true
    }
    /// Applies only the typed fields of the active kept draft to the picked countdown (untyped
    /// fields stay the countdown's own): name queues via the name batch; length becomes its
    /// duration draft for Start or Save.
    pub(super) fn apply_kept_draft(&mut self) -> bool {
        if !self.kept_draft_shown() {
            return false;
        }
        let Some(target) = self
            .view
            .as_ref()
            .and_then(|view| view.epoch)
            .zip(self.timer_ids.get(self.picked).copied())
            .filter(|target| !self.gone(*target))
        else {
            return false;
        };
        let own_draft = self
            .view
            .as_ref()
            .and_then(|view| view.drafts.get(&target))
            .is_some_and(|draft| {
                draft.length.text() != draft.duration_base || draft.name.text() != draft.name_base
            });
        if own_draft {
            self.complain_owned(crate::locale::owned(
                "The selected countdown has a draft of its own. Choose another countdown for the kept draft.",
                &[],
                None,
            ));
            return true;
        }
        self.blur();
        self.picker.close();
        let length = format::editable_duration(self.picked_timer().length());
        let name = self.picked_timer().name.clone();
        let view = self.view.as_mut().expect("a connected view");
        view.drafts.remove(&target);
        let length_typed = self.field.text() != view.duration_base;
        let name_typed = self.name_field.text() != view.name_base;
        view.active = Some(target);
        view.remember_duration_baseline(&length);
        view.remember_name_baseline(&name);
        if !length_typed {
            self.field.set(length);
        }
        if name_typed {
            self.queue_name();
        } else {
            self.name_field.set(name);
        }
        self.said.clear();
        true
    }
    pub(super) fn discard_kept_draft(&mut self) -> bool {
        if !self.kept_draft_shown() {
            return false;
        }
        self.blur();
        self.picker.close();
        if !self.take_fields() {
            self.load_fields();
        }
        self.said.clear();
        true
    }
    pub(super) fn queue_name(&mut self) {
        self.queue_name_at(self.input_now);
    }
    fn queue_name_at(&mut self, now: Instant) {
        let name = self.name_field.text().to_owned();
        if let Some(view) = &mut self.view {
            if let Some(active) = view
                .active
                .filter(|key| view.epoch == Some(key.0) && self.timer_ids.contains(&key.1))
            {
                view.names.insert(active, name.clone());
                view.name_due = Some(now + NAME_BATCH);
                if view.epoch == Some(active.0) {
                    if let Some(index) = self.timer_ids.iter().position(|id| *id == active.1) {
                        self.session.countdowns[index].name = name;
                    }
                }
            }
        }
    }
    pub fn name_wait(&self, now: Instant) -> Option<Duration> {
        self.view
            .as_ref()
            .filter(|view| {
                view.pending.is_none()
                    && view.queued.is_empty()
                    && view.unavailable.is_none()
                    && view.epoch.is_some_and(|epoch| {
                        view.names
                            .keys()
                            .any(|key| key.0 == epoch && self.timer_ids.contains(&key.1))
                    })
            })
            .and_then(|view| view.name_due)
            .map(|due| due.saturating_duration_since(now))
    }
    pub fn flush_name_at(&mut self, now: Instant) {
        if self.name_wait(now) == Some(Duration::ZERO) {
            self.flush_names();
        }
        self.settle_clock_reply();
        self.follow_close();
    }
    pub(super) fn flush_names(&mut self) {
        let name = self
            .view
            .as_ref()
            .filter(|view| {
                view.pending.is_none() && view.queued.is_empty() && view.unavailable.is_none()
            })
            .and_then(|view| {
                view.epoch.and_then(|epoch| {
                    view.names
                        .iter()
                        .find(|(key, _)| key.0 == epoch && self.timer_ids.contains(&key.1))
                        .map(|(key, name)| (key.1, name.clone()))
                })
            });
        if let Some((timer, name)) = name {
            self.send_operation(Operation::Rename { timer, name });
        }
    }
    pub fn retry_clock(&mut self) -> bool {
        if let Some(view) = &mut self.view {
            if view.unavailable.is_some() {
                match (view.reconnect)() {
                    Ok(()) => {
                        view.unavailable =
                            Some(crate::locale::text("Refreshing the clock state…").into());
                        view.unavailable_detail = None;
                        view.unavailable_message = Some(crate::locale::owned(
                            "Refreshing the clock state…",
                            &[],
                            None,
                        ))
                    }
                    Err(reason) => {
                        view.unavailable = Some(format!(
                            "{}\n{reason}",
                            crate::locale::text("The clock could not be reconnected.")
                        ));
                        view.unavailable_message = Some(crate::locale::owned(
                            "The clock could not be reconnected.",
                            &[],
                            None,
                        ));
                        view.unavailable_detail = Some(reason);
                    }
                };
                self.sync_retry_moved();
                return true;
            }
        }
        self.send_operation(Operation::Retry)
    }
    pub fn clock_ringing(&self) -> bool {
        self.view.as_ref().is_some_and(|view| view.ringing)
    }
    pub fn persistent_words(&self) -> Option<Words> {
        let view = self.view.as_ref()?;
        if let Some(reason) = &view.unavailable {
            return Some(Words::trouble(reason));
        }
        if let Some(reason) = &view.refusal {
            return Some(Words::trouble(view.refusal_reason.map_or_else(
                || {
                    format!(
                        "{}\n{reason}",
                        crate::locale::text("The clock action could not be completed.")
                    )
                },
                |source| crate::locale::text(source.key()).to_owned(),
            )));
        }
        if let Some(reason) = &view.warning {
            return Some(Words::trouble(format!(
                "{}\n{reason}",
                crate::locale::text("The clock needs attention.")
            )));
        }
        if let Some(reason) = &view.failure {
            return Some(Words::trouble(format!(
                "{}\n{reason}",
                crate::locale::text("The clocks have not been saved.")
            )));
        }
        if view.closing == Some(Closing::Save) && (view.dirty() || view.saving) {
            return Some(Words::plain(crate::locale::text("Unsaved clocks")));
        }
        None
    }
    pub fn clock_controls_ready(&self) -> bool {
        self.view
            .as_ref()
            .is_none_or(|view| view.unavailable.is_none() && view.epoch.is_some())
    }
    pub fn retry_visible(&self) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| view.failure.is_some() || view.unavailable.is_some())
    }
    pub fn retry_available(&self) -> bool {
        self.view.as_ref().is_some_and(|view| {
            view.pending.is_none()
                && view.queued.is_empty()
                && (view.failure.is_some() || view.unavailable.is_some())
        })
    }
    fn draft_inventory(
        &self,
    ) -> Result<Vec<(u64, Millis)>, seeddesk_app_services::regional::OwnedMessage> {
        let Some(view) = &self.view else {
            return Ok(Vec::new());
        };
        let mut drafts = Vec::new();
        let mut consider = |key: Option<(u64, u64)>,
                            field: &Field,
                            baseline: &str,
                            name: &Field,
                            name_base: &str|
         -> Result<(), seeddesk_app_services::regional::OwnedMessage> {
            let length_typed = field.text() != baseline;
            if !length_typed && name.text() == name_base {
                return Ok(());
            }
            let Some((epoch, timer)) = key else {
                if !length_typed {
                    return Ok(());
                }
                return Err(crate::locale::owned(
                    "The clock has not connected. Your duration draft is kept.",
                    &[],
                    None,
                ));
            };
            let Some(index) = self
                .timer_ids
                .iter()
                .position(|id| *id == timer)
                .filter(|_| view.epoch == Some(epoch))
            else {
                // A name typed for a countdown that is gone has nowhere to
                // go until it is given to another one, so Save cannot close
                // over it.
                return Err(crate::locale::owned(
                    if length_typed {
                        "That countdown is no longer available. Your duration draft is kept."
                    } else {
                        "That countdown is no longer available. Your name draft is kept."
                    },
                    &[],
                    None,
                ));
            };
            // Live names flush via the name batch, which close already awaits.
            if !length_typed {
                return Ok(());
            }
            let total = format::parse_duration(field.text())
                .filter(|total| *total > 0)
                .ok_or_else(|| {
                    crate::locale::owned(
                        format::refusal_key(field.text()).unwrap_or(format::DURATION_REFUSED),
                        &[],
                        None,
                    )
                })?;
            if total != self.session.countdowns[index].set {
                drafts.push((timer, total));
            }
            Ok(())
        };
        consider(
            view.active,
            &self.field,
            &view.duration_base,
            &self.name_field,
            &view.name_base,
        )?;
        for (key, draft) in &view.drafts {
            consider(
                Some(*key),
                &draft.length,
                &draft.duration_base,
                &draft.name,
                &draft.name_base,
            )?;
        }
        Ok(drafts)
    }
    fn has_local_drafts(&self) -> bool {
        let Some(view) = &self.view else {
            return false;
        };
        let names_changed = view
            .active
            .and_then(|(_, id)| self.timer_ids.iter().position(|timer| *timer == id))
            .is_some_and(|index| self.name_field.text() != self.session.countdowns[index].name);
        names_changed
            || match self.draft_inventory() {
                Ok(drafts) => !drafts.is_empty(),
                Err(_) => true,
            }
    }
    pub fn close_clock(&mut self) -> bool {
        self.stable.reset();
        self.buttons.cancel();
        self.face_drag.cancel();
        self.settle_clock_reply();
        self.blur();
        let local_drafts = self.has_local_drafts();
        let Some(view) = &mut self.view else {
            return true;
        };
        if view.unavailable.is_some() {
            if view.names.is_empty()
                && !local_drafts
                && view.pending.is_none()
                && view.queued.is_empty()
                && !view.uncertain
            {
                view.exit = true;
                return true;
            }
        } else if !view.dirty() && !view.saving && view.failure.is_none() && !local_drafts {
            view.exit = true;
            return true;
        } else if view.failure.is_none()
            && !local_drafts
            && (view.saving || view.pending.is_some() || !view.queued.is_empty())
        {
            view.closing = Some(Closing::Save);
            return false;
        }
        if view.question.is_none() {
            view.question_reason = None;
            view.question = Some(save_question(
                self.width,
                self.height,
                &self.text,
                view.unavailable
                    .as_deref()
                    .map(CloseReason::Other)
                    .or_else(|| view.failure.as_deref().map(CloseReason::SaveFailure)),
            ));
        }
        false
    }
    pub fn answer_clock_close(&mut self, answer: Unsaved) {
        if answer == Unsaved::Save {
            if let Err(reason) = self.draft_inventory() {
                if let Some(view) = &mut self.view {
                    view.closing = None;
                    view.question_reason = None;
                    view.question = Some(save_question(
                        self.width,
                        self.height,
                        &self.text,
                        Some(CloseReason::Owned(&reason)),
                    ));
                }
                if let Some(view) = &mut self.view {
                    view.question_reason = Some(reason.clone());
                }
                self.complain_owned(reason);
                return;
            }
        }
        let Some(view) = &mut self.view else {
            return;
        };
        view.question = None;
        view.question_reason = None;
        if answer == Unsaved::Discard && view.unavailable.is_some() {
            view.exit = true;
            view.closing = None;
            return;
        }
        view.closing = match answer {
            Unsaved::Save => Some(Closing::Save),
            Unsaved::Discard => Some(Closing::Close),
            Unsaved::Cancel => None,
        };
        if answer == Unsaved::Save {
            self.retry_clock();
        }
        self.follow_close();
    }
    pub(super) fn follow_close(&mut self) {
        let duration = if self
            .view
            .as_ref()
            .is_some_and(|view| view.closing == Some(Closing::Save))
        {
            Some(
                self.draft_inventory()
                    .map(|drafts| drafts.into_iter().next()),
            )
        } else {
            None
        };
        let Some(view) = &mut self.view else {
            return;
        };
        if view.exit
            || view.unavailable.is_some()
            || view.pending.is_some()
            || !view.queued.is_empty()
        {
            return;
        }
        match duration {
            Some(Ok(Some((timer, total)))) => {
                self.send_operation(Operation::RememberCountdown { timer, total });
                return;
            }
            Some(Err(reason)) => {
                view.closing = None;
                view.question_reason = None;
                view.question = Some(save_question(
                    self.width,
                    self.height,
                    &self.text,
                    Some(CloseReason::Owned(&reason)),
                ));
                view.question_reason = Some(reason);
                return;
            }
            _ => {}
        }
        if view.closing.is_some() && !view.names.is_empty() {
            self.flush_names();
            return;
        }
        match view.closing {
            Some(Closing::Save) if !view.dirty() && !view.saving && view.failure.is_none() => {
                view.exit = true
            }
            Some(Closing::Close) => view.exit = true,
            _ => {}
        }
    }
    pub fn close_question(&self) -> Option<&Question<Unsaved>> {
        self.view.as_ref()?.question.as_ref()
    }
    pub fn close_question_mut(&mut self) -> Option<&mut Question<Unsaved>> {
        self.view.as_mut()?.question.as_mut()
    }
    pub fn clock_exit(&self) -> bool {
        self.view.as_ref().is_some_and(|view| view.exit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::Clock;
    use crate::fixture::{
        click_control, clock_apply, connected, control_area, control_states, deliver, finish_save,
        german, point_at, refresh, AppearanceGuard,
    };
    use crate::owner::{Event, Reply};
    use std::cell::RefCell;
    use std::rc::Rc;

    #[track_caller]
    fn answer(app: &mut App, clock: &mut Clock, requests: &Rc<RefCell<Vec<Request>>>) {
        deliver(clock, 1, app, requests);
    }

    #[test]
    fn completed_clock_actions_restore_the_window_status_sentences() {
        let mut clock = Clock::new(Session::default(), 17);
        clock.views = 1;
        let (mut app, requests) = connected("action-sentences", &clock);
        for (action, expected) in [
            (Operation::Start, "Counting."),
            (Operation::Lap, "Lap 1 at 00:01."),
            (Operation::Stop, "Stopped at 00:01."),
            (Operation::Reset, "Cleared."),
            (Operation::Add, "Added Countdown 2."),
            (Operation::SetChime(false), "The chime is off."),
            (Operation::SetChime(true), "The chime is on."),
        ] {
            if matches!(action, Operation::Lap) {
                app.now = 1_250;
            }
            app.send_operation(action);
            answer(&mut app, &mut clock, &requests);
            assert!(
                app.status().text.starts_with(expected),
                "{}",
                app.status().text
            );
        }
        let timer = clock.timers[1];
        app.send_operation(Operation::StartCountdown {
            timer,
            total: MINUTE,
        });
        answer(&mut app, &mut clock, &requests);
        app.now += 5_000;
        app.send_operation(Operation::Remove(timer));
        answer(&mut app, &mut clock, &requests);
        assert!(app
            .status()
            .text
            .starts_with("Removed Countdown 2 with 00:55 to go."));
        app.pick(0);
        app.run_countdown(MINUTE);
        answer(&mut app, &mut clock, &requests);
        let deadline = app.now + MINUTE;
        clock.settle(deadline);
        refresh(&mut app, &clock);
        assert!(app.status().text.starts_with("Countdown finished at"));
    }

    #[test]
    fn held_structural_expiry_updates_live_ringing_and_does_not_repeat_on_leave() {
        for operation in [Operation::Add, Operation::Remove(1), Operation::Swap(0, 1)] {
            let mut clock = expiry_clock(false);
            let (mut app, _) = connected("held-structural-expiry", &clock);
            app.show(Tab::Countdown);
            app.pointer_moved(20.0, 20.0);
            assert!(app.stable.protected());
            clock_apply(&mut clock, 2, 1, 0, operation);
            refresh(&mut app, &clock);
            assert!(app.view.as_ref().unwrap().delayed.is_some());
            clock.settle(1000);
            refresh(&mut app, &clock);
            assert!(app.session.countdowns[0].countdown.is_ringing());
            assert!(app.clock_ringing());
            assert!(app.status().text.starts_with("Tea finished at"));
            app.say("Kept this sentence.");
            app.pointer_left();
            assert_eq!(app.status().text, "Kept this sentence.");
        }
    }
    #[test]
    fn a_countdown_added_under_hover_announces_its_expiry_once_across_held_replies_and_leave() {
        let mut clock = Clock::new(Session::default(), 8);
        clock.views = 2;
        let (mut app, _) = connected("held-added-expiry", &clock);
        app.show(Tab::Countdown);
        app.pointer_moved(20.0, 20.0);
        assert!(app.stable.protected());
        let added = clock_apply(&mut clock, 2, 1, 0, Operation::Add)
            .added
            .unwrap();
        let label = clock.session.countdowns.last().unwrap().label().to_owned();
        refresh(&mut app, &clock);
        assert!(app.view.as_ref().unwrap().delayed.is_some());
        assert!(!app.timer_ids.contains(&added));
        clock_apply(
            &mut clock,
            2,
            2,
            0,
            Operation::StartCountdown {
                timer: added,
                total: 1000,
            },
        );
        refresh(&mut app, &clock);
        clock.settle(1000);
        refresh(&mut app, &clock);
        assert_eq!(
            app.status().text,
            format!(
                "{label} finished at {}.",
                format::time_of_day(1000, &app.zone)
            )
        );
        assert!(
            !app.timer_ids.contains(&added),
            "the new countdown is still held outside the live layout"
        );
        app.say("Acknowledged the expiry once.");
        refresh(&mut app, &clock);
        assert_eq!(app.status().text, "Acknowledged the expiry once.");
        app.pointer_left();
        assert!(app.timer_ids.contains(&added));
        assert_eq!(app.status().text, "Acknowledged the expiry once.");
    }

    #[test]
    fn close_waits_for_a_held_new_revision_and_reopens_on_its_save_failure() {
        let mut clock = Clock::new(Session::default(), 8);
        clock.views = 2;
        let (mut app, requests) = connected("held-close-revision", &clock);
        app.act(Action::StartStop);
        answer(&mut app, &mut clock, &requests);
        let earlier = clock.begin_save().unwrap();
        refresh(&mut app, &clock);
        assert!(!app.close_clock());
        assert!(app.view.as_ref().unwrap().closing == Some(Closing::Save));
        app.pointer_moved(20.0, 20.0);
        clock_apply(&mut clock, 2, 1, 1, Operation::Add);
        refresh(&mut app, &clock);
        assert!(app.view.as_ref().unwrap().delayed.is_some());
        // Closing is already waiting while the newest model reply stays held.
        clock.saved(earlier.revision, Ok(()));
        refresh(&mut app, &clock);
        assert!(app.view.as_ref().unwrap().dirty());
        assert!(!app.clock_exit());
        finish_save(&mut app, &mut clock, Err("no space"));
        assert!(!app.clock_exit());
        assert!(app.close_question().unwrap().message().contains("no space"));
    }
    #[test]
    fn an_ordinary_action_keeps_its_plain_sentence_while_its_save_runs() {
        let mut clock = Clock::new(Session::default(), 9);
        clock.views = 1;
        let (mut app, requests) = connected("ordinary-save-status", &clock);
        app.act(Action::StartStop);
        answer(&mut app, &mut clock, &requests);
        let save = clock.begin_save().unwrap();
        refresh(&mut app, &clock);
        assert_eq!(app.status().text, "Counting.");
        clock.saved(save.revision, Err("no space".into()));
        refresh(&mut app, &clock);
        assert_eq!(
            app.status().text,
            "The clocks have not been saved.\nno space"
        );
    }

    #[test]
    fn names_keep_one_latest_draft_and_flush_after_a_manual_burst_or_blur() {
        let mut clock = Clock::new(Session::default(), 7);
        let (mut app, requests) = connected("name-burst", &clock);
        app.show(Tab::Countdown);
        app.focus = Some(Focus::Name);
        let now = Instant::now();
        for name in ["T", "Te", "Tea"] {
            app.name_field.set(name);
            app.queue_name_at(now);
        }
        assert!(requests.borrow().is_empty());
        assert_eq!(app.view.as_ref().unwrap().names.len(), 1);
        app.flush_name_at(now + NAME_BATCH - Duration::from_millis(1));
        assert!(requests.borrow().is_empty());
        app.flush_name_at(now + NAME_BATCH);
        assert_eq!(requests.borrow().len(), 1);
        app.name_field.set("Tea at noon");
        app.queue_name_at(now + NAME_BATCH);
        answer(&mut app, &mut clock, &requests);
        assert_eq!(app.name_field.text(), "Tea at noon");
        app.blur();
        assert_eq!(requests.borrow().len(), 1);
        answer(&mut app, &mut clock, &requests);
        assert_eq!(clock.session.countdowns[0].name, "Tea at noon");
        finish_save(&mut app, &mut clock, Err("not writable"));
        assert!(app.retry_available());
        assert!(app.status().text.contains("not writable"));
    }
    #[test]
    fn a_reply_keeps_a_newer_duration_draft_and_its_caret() {
        let mut clock = Clock::new(Session::default(), 7);
        let (mut app, requests) = connected("draft-reply", &clock);
        app.show(Tab::Countdown);
        app.field.set("00:01");
        app.focus = Some(Focus::Length);
        app.start_countdown();
        app.field.set("00:02");
        app.field.place_caret(3, false);
        answer(&mut app, &mut clock, &requests);
        assert_eq!(app.field.text(), "00:02");
        assert_eq!(app.field.caret(), 3);
        assert_eq!(app.focus, Some(Focus::Length));
    }
    #[test]
    fn remote_removal_or_a_new_epoch_keeps_the_draft_and_never_targets_a_replacement() {
        let mut clock = Clock::new(Session::default(), 7);
        let (mut app, requests) = connected("removed-draft", &clock);
        app.show(Tab::Countdown);
        app.field.set("00:09");
        app.focus = Some(Focus::Length);
        clock_apply(&mut clock, 2, 1, 1, Operation::Remove(0));
        refresh(&mut app, &clock);
        app.start_countdown();
        assert!(requests.borrow().is_empty());
        assert_eq!(app.field.text(), "00:09");
        let replacement = Clock::new(Session::default(), 8);
        refresh(&mut app, &replacement);
        app.start_countdown();
        assert!(requests.borrow().is_empty());
        assert_eq!(app.field.text(), "00:09");
    }
    #[test]
    fn recalled_divider_arrival_preserves_a_choice_made_while_starting() {
        let clock = Clock::new(Session::default(), 7);
        let (mut app, _) = connected("divider-startup", &clock);
        let memory = seeddesk_app_widgets::split_pane::Memory::at("/a/path/that/cannot/be/read");
        app.clock_event(Event::Divider {
            memory: memory.clone(),
            chosen: Some(180),
        });
        assert_eq!(app.laps_split.chosen(), Some(180));
        app.laps_split.take_keys();
        app.laps_split.give_keys_back();
        assert!(app.laps_split.touched());
        app.clock_event(Event::Divider {
            memory,
            chosen: Some(200),
        });
        assert_eq!(app.laps_split.chosen(), Some(180));
    }
    #[test]
    fn laps_extend_the_cache_without_scanning_earlier_totals_after_a_reply() {
        let mut clock = Clock::new(Session::default(), 7);
        let (mut app, requests) = connected("lap-cache-replies", &clock);
        app.now = 1;
        app.act(Action::StartStop);
        answer(&mut app, &mut clock, &requests);
        for now in 2..=620 {
            app.now = now;
            app.act(Action::Lap);
            answer(&mut app, &mut clock, &requests);
        }
        assert_eq!(app.session.stopwatch.laps.len(), 619);
        assert_eq!(clock.session.stopwatch.laps.len(), 619);
        let layout = crate::layout::compute(&app);
        let laps = layout.laps().unwrap();
        assert_eq!(
            laps.number_of(0),
            619,
            "the displayed lap number passes 500"
        );
        assert_eq!(app.lap_cache.borrow().extremes(), None);
        app.act(Action::Reset);
        answer(&mut app, &mut clock, &requests);
        assert_eq!(app.lap_cache.borrow().extremes(), None);
    }
    #[test]
    fn an_unavailable_or_connecting_view_without_local_work_closes_at_once() {
        let mut app = crate::fixture::app("connecting-close");
        app.connect_with(|_| panic!("not connected"), || Ok(()));
        let mut window = crate::fixture::window(app);
        let id = window.window();
        window.ask_to_close();
        assert!(!window.is_open(id));

        let mut clock = Clock::new(Session::default(), 7);
        let (mut app, requests) = connected("disconnected-close", &clock);
        app.act(Action::StartStop);
        answer(&mut app, &mut clock, &requests);
        app.clock_event(Event::Unavailable("Clock unavailable".into()));
        let mut window = crate::fixture::window(app);
        let id = window.window();
        window.ask_to_close();
        assert!(
            !window.is_open(id),
            "accepted clock actions belong to the live owner"
        );
        assert!(clock.session.stopwatch.is_running());
    }
    #[test]
    fn unavailable_close_drops_only_local_drafts_and_closes() {
        for draft in ["length", "name", "pending"] {
            let clock = Clock::new(Session::default(), 7);
            let (mut app, requests) = connected(&format!("unavailable-draft-{draft}"), &clock);
            app.show(Tab::Countdown);
            match draft {
                "length" => {
                    app.field.set("00:19");
                    app.focus = Some(Focus::Length);
                }
                "name" => {
                    app.name_field.set("Tea");
                    app.queue_name_at(Instant::now());
                }
                _ => {
                    app.act(Action::StartStop);
                    assert_eq!(requests.borrow().len(), 1);
                }
            }
            app.clock_event(Event::Unavailable("Clock unavailable".into()));
            let mut window = crate::fixture::window(app);
            let id = window.window();
            window.ask_to_close();
            assert!(window.is_open(id));
            let message = window.app.close_question().unwrap().message();
            assert!(message.contains("Clock unavailable"));
            assert!(!message.contains("could not be saved"));
            window.app.answer_clock_close(Unsaved::Discard);
            window.turn();
            assert!(!window.is_open(id));
            assert!(!clock.session.stopwatch.is_running());
            assert_eq!(clock.revision, 0);
        }
    }
    #[test]
    fn close_waits_for_save_and_a_later_failure_reopens_the_question_with_its_reason() {
        let mut clock = Clock::new(Session::default(), 7);
        let (mut app, requests) = connected("save-close-failure", &clock);
        app.act(Action::StartStop);
        answer(&mut app, &mut clock, &requests);
        let save = clock.begin_save().unwrap();
        refresh(&mut app, &clock);
        let mut window = crate::fixture::window(app);
        let id = window.window();
        window.ask_to_close();
        assert!(window.app.close_question().is_none());
        assert!(window.is_open(id));
        assert!(
            window.app.clock_controls_ready(),
            "waiting does not freeze controls"
        );
        clock.saved(save.revision, Err("No space on the drive".into()));
        refresh(&mut window.app, &clock);
        window.turn();
        assert!(window.is_open(id));
        assert!(window
            .app
            .close_question()
            .unwrap()
            .message()
            .contains("No space on the drive"));
        assert!(window.app.view.as_ref().unwrap().closing.is_none());
    }
    #[test]
    fn a_new_revision_and_a_failure_cannot_satisfy_save_close() {
        let mut clock = Clock::new(Session::default(), 7);
        let (mut app, requests) = connected("held-save-close", &clock);
        app.act(Action::StartStop);
        answer(&mut app, &mut clock, &requests);
        let save = clock.begin_save().unwrap();
        refresh(&mut app, &clock);
        let mut window = crate::fixture::window(app);
        let id = window.window();
        window.ask_to_close();
        window.app.stable.pointer(true);
        clock_apply(&mut clock, 2, 1, 100, Operation::Lap);
        clock.saved(save.revision, Ok(()));
        refresh(&mut window.app, &clock);
        window.turn();
        assert!(window.is_open(id));
        assert!(
            window.app.view.as_ref().unwrap().dirty(),
            "the newer revision remains unsaved after the earlier save"
        );
        finish_save(&mut window.app, &mut clock, Err("Permission denied"));
        window.turn();
        assert!(window.is_open(id));
        assert!(window
            .app
            .close_question()
            .unwrap()
            .message()
            .contains("Permission denied"));
    }
    #[test]
    fn failed_save_close_preserves_the_other_window_and_retries_on_the_next_change() {
        let mut clock = Clock::new(Session::default(), 7);
        clock.views = 2;
        let (mut first, first_requests) = connected("failed-close-first", &clock);
        let (mut other, other_requests) = connected("failed-close-other", &clock);
        first.run_countdown(5000);
        answer(&mut first, &mut clock, &first_requests);
        finish_save(&mut first, &mut clock, Err("drive unavailable"));
        refresh(&mut other, &clock);
        let before = clock.snapshot();
        let other_session = other.session.clone();
        let mut window = crate::fixture::window(first);
        let id = window.window();
        window.ask_to_close();
        let question = window.app.close_question().unwrap();
        assert!(question.message().contains("drive unavailable"));
        assert!(question.message().contains("The clocks could not be saved"));
        assert!(question
            .message()
            .contains("Save tries again and closes once they are saved"));
        assert_eq!(
            question
                .choices()
                .iter()
                .map(|choice| choice.label.as_str())
                .collect::<Vec<_>>(),
            ["Close", "Cancel", "Save"]
        );
        window.app.answer_clock_close(Unsaved::Discard);
        window.turn();
        assert!(!window.is_open(id));
        assert!(
            first_requests.borrow().is_empty(),
            "Close sends no clock mutation"
        );
        assert_eq!(clock.session, before.session);
        assert_eq!(clock.timers, before.timers);
        assert_eq!(clock.revision, before.revision);
        assert_eq!(clock.saved_revision, before.saved_revision);
        assert_eq!(clock.failure, before.failure);
        assert_eq!(other.session, other_session);
        assert!(clock.session.countdowns[0].countdown.is_running());
        clock.views = 1;
        let (new_window, _) = connected("after-failed-close", &clock);
        assert!(new_window.status().text.contains("drive unavailable"));
        assert!(new_window.retry_available());
        clock.views += 1;
        assert!(
            clock.begin_save().is_none(),
            "failure does not install a retry timer"
        );
        other.name_field.set("Tea");
        other.queue_name();
        other.flush_names();
        answer(&mut other, &mut clock, &other_requests);
        let retry = clock.begin_save().unwrap();
        assert_eq!(retry.session.countdowns[0].name, "Tea");
        assert!(retry.session.countdowns[0].countdown.is_running());
        clock.saved(retry.revision, Ok(()));
        refresh(&mut other, &clock);
        assert!(!clock.dirty());
        assert!(clock.failure.is_none());
        assert!(!other.status().text.contains("drive unavailable"));
    }
    #[test]
    fn a_failed_save_question_can_retry_then_close_or_cancel_without_changing_the_clock() {
        for save in [false, true] {
            let mut clock = Clock::new(Session::default(), 7);
            clock.views = 2;
            let (mut app, requests) = connected(&format!("failed-close-answer-{save}"), &clock);
            app.run_countdown(5000);
            answer(&mut app, &mut clock, &requests);
            finish_save(&mut app, &mut clock, Err("drive unavailable"));
            let before = clock.session.clone();
            let mut window = crate::fixture::window(app);
            let id = window.window();
            window.ask_to_close();
            assert!(window.app.close_question().is_some());
            window
                .app
                .answer_clock_close(if save { Unsaved::Save } else { Unsaved::Cancel });
            assert_eq!(clock.session, before);
            if save {
                assert_eq!(requests.borrow().len(), 1);
                assert_eq!(requests.borrow()[0].operation, Operation::Retry);
                answer(&mut window.app, &mut clock, &requests);
                let retry = clock.begin_save().unwrap();
                refresh(&mut window.app, &clock);
                window.turn();
                assert!(window.is_open(id), "Save waits for its actual completion");
                clock.saved(retry.revision, Ok(()));
                refresh(&mut window.app, &clock);
                window.turn();
                assert!(!window.is_open(id));
                assert!(clock.failure.is_none());
            } else {
                window.turn();
                assert!(window.is_open(id));
                assert!(window.app.close_question().is_none());
                assert!(window.app.view.as_ref().unwrap().closing.is_none());
                assert!(requests.borrow().is_empty());
                assert!(clock.begin_save().is_none());
                assert_eq!(clock.failure.as_deref(), Some("drive unavailable"));
            }
            assert_eq!(clock.session, before);
        }
    }

    #[test]
    fn close_flushes_a_name_and_waits_for_its_actual_saved_revision() {
        let mut clock = Clock::new(Session::default(), 7);
        let (mut app, requests) = connected("name-flush-close", &clock);
        app.show(Tab::Countdown);
        app.focus = Some(Focus::Name);
        app.name_field.set("Tea");
        app.queue_name_at(Instant::now());
        let mut window = crate::fixture::window(app);
        let id = window.window();
        window.ask_to_close();
        assert!(window.is_open(id));
        assert!(window.app.close_question().is_none());
        assert_eq!(requests.borrow().len(), 1);
        answer(&mut window.app, &mut clock, &requests);
        let save = clock.begin_save().unwrap();
        refresh(&mut window.app, &clock);
        window.turn();
        assert!(window.is_open(id));
        clock.saved(save.revision, Ok(()));
        refresh(&mut window.app, &clock);
        window.turn();
        assert!(!window.is_open(id));
        assert_eq!(clock.session.countdowns[0].name, "Tea");
    }
    #[test]
    fn close_waits_for_the_sent_name_and_a_refusal_keeps_the_window_open() {
        for refused in [false, true] {
            let mut clock = Clock::new(Session::default(), 7);
            clock.views = 1;
            let (mut app, requests) = connected(&format!("close-name-receipt-{refused}"), &clock);
            app.act(Action::StartStop);
            answer(&mut app, &mut clock, &requests);
            finish_save(&mut app, &mut clock, Err("drive unavailable"));
            app.show(Tab::Countdown);
            app.focus = Some(Focus::Name);
            app.name_field.set("Tea");
            app.queue_name();
            let mut window = crate::fixture::window(app);
            let id = window.window();
            window.ask_to_close();
            assert_eq!(requests.borrow().len(), 1, "closing flushes the name first");
            window.app.answer_clock_close(Unsaved::Discard);
            window.turn();
            assert!(window.is_open(id), "Close waits for the sent name receipt");
            assert!(window.app.clock_controls_ready());
            if refused {
                let request = requests.borrow_mut().remove(0);
                window.app.clock_event(Event::State(Box::new(Reply {
                    snapshot: clock.snapshot(),
                    receipt: Some(crate::clock::Receipt {
                        identity: request.identity,
                        revision: clock.revision,
                        added: None,
                        refusal: Some("The name could not be accepted".into()),
                        refusal_reason: None,
                    }),
                })));
                window.turn();
                assert!(window.is_open(id));
                let message = window.app.close_question().unwrap().message();
                assert!(message.starts_with("The name could not be accepted"));
                assert!(!message.contains("could not be saved"));
                assert_eq!(window.app.name_field.text(), "Tea");
            } else {
                answer(&mut window.app, &mut clock, &requests);
                window.turn();
                assert!(!window.is_open(id));
                assert_eq!(clock.session.countdowns[0].name, "Tea");
                assert!(clock.session.stopwatch.is_running());
                assert!(requests.borrow().is_empty());
            }
        }
    }

    #[test]
    fn close_waiting_for_a_name_exits_locally_when_the_owner_becomes_unavailable() {
        let mut clock = Clock::new(Session::default(), 7);
        let (mut app, requests) = connected("close-name-unavailable", &clock);
        app.act(Action::StartStop);
        answer(&mut app, &mut clock, &requests);
        finish_save(&mut app, &mut clock, Err("drive unavailable"));
        app.show(Tab::Countdown);
        app.focus = Some(Focus::Name);
        app.name_field.set("Tea");
        app.queue_name();
        let before = clock.session.clone();
        let mut window = crate::fixture::window(app);
        let id = window.window();
        window.ask_to_close();
        assert_eq!(requests.borrow().len(), 1);
        assert!(window.app.view.as_ref().unwrap().pending.is_some());
        window.app.answer_clock_close(Unsaved::Discard);
        window.turn();
        assert!(window.is_open(id), "Close waits for the name receipt");
        assert!(window.app.clock_controls_ready());
        window
            .app
            .clock_event(Event::Unavailable("Clock unavailable".into()));
        window.turn();
        assert!(!window.is_open(id));
        assert_eq!(
            requests.borrow().len(),
            1,
            "no action is repeated on disconnect"
        );
        assert!(clock.session.stopwatch.is_running());
        assert_eq!(clock.session, before);
    }

    #[test]
    fn an_invalid_duration_on_close_keeps_its_reason_without_claiming_a_save_failure() {
        let clock = Clock::new(Session::default(), 7);
        let (mut app, requests) = connected("close-duration-refusal", &clock);
        app.show(Tab::Countdown);
        app.field.set("not a duration");
        let reason = app.draft_inventory().unwrap_err();
        let mut window = crate::fixture::window(app);
        let id = window.window();
        window.ask_to_close();
        window.app.answer_clock_close(Unsaved::Save);
        window.turn();
        assert!(window.is_open(id));
        let message = window.app.close_question().unwrap().message();
        assert!(message.starts_with(&crate::locale::render(&reason)));
        assert!(!message.contains("could not be saved"));
        assert_eq!(window.app.field.text(), "not a duration");
        assert!(requests.borrow().is_empty());
    }

    #[test]
    fn close_save_remembers_a_duration_draft_without_starting_and_close_drops_it() {
        for save in [false, true] {
            let mut clock = Clock::new(Session::default(), 7);
            let remembered = clock.session.countdowns[0].set;
            let (mut app, requests) = connected(&format!("duration-close-{save}"), &clock);
            app.show(Tab::Countdown);
            app.field.set("00:19");
            let mut window = crate::fixture::window(app);
            let id = window.window();
            window.ask_to_close();
            assert!(window.app.close_question().is_some());
            window.app.answer_clock_close(if save {
                Unsaved::Save
            } else {
                Unsaved::Discard
            });
            if save {
                assert_eq!(requests.borrow().len(), 1);
                answer(&mut window.app, &mut clock, &requests);
                assert_eq!(requests.borrow().len(), 1);
                assert!(matches!(
                    requests.borrow()[0].operation,
                    Operation::RememberCountdown {
                        timer: 0,
                        total: 19_000
                    }
                ));
                answer(&mut window.app, &mut clock, &requests);
                assert_eq!(clock.session.countdowns[0].set, 19_000);
                assert!(matches!(
                    clock.session.countdowns[0].countdown,
                    Countdown::Idle
                ));
                assert!(window.is_open(id));
                finish_save(&mut window.app, &mut clock, Ok(()));
            } else {
                assert_eq!(clock.session.countdowns[0].set, remembered);
            }
            assert!(
                requests.borrow().is_empty(),
                "Close sends no action that changes the owner"
            );
            window.turn();
            assert!(!window.is_open(id));
        }
    }
    #[test]
    fn the_grid_scrollbar_exists_only_for_an_overflowing_connected_grid() {
        for count in [1, 2, 100] {
            let mut session = Session::default();
            while session.countdowns.len() < count {
                session.add().unwrap();
            }
            let clock = Clock::new(session, 7);
            let (mut app, _) = connected(&format!("grid-hit-{count}"), &clock);
            app.resized(520, 400);
            app.show(Tab::Countdown);
            let layout = crate::layout::compute(&app);
            assert_eq!(layout.grid_bar.is_shown(), count == 100);
            let x = f64::from(layout.grid_bar.track.x) + 1.0;
            let y = f64::from(layout.grid_bar.track.y) + 1.0;
            assert_eq!(app.target_at(x, y) == Some(Target::GridThumb), count == 100);
            let inventory = crate::inspect::inventory(&app, 10000);
            assert_eq!(
                inventory
                    .nodes
                    .iter()
                    .any(|node| node.label == "Countdown scrollbar"),
                count == 100
            );
            let payload = crate::inspect::payload(&app, x, y).unwrap();
            assert_eq!(
                format!("{payload:?}").contains("Countdown scrollbar"),
                count == 100
            );
        }
    }
    #[test]
    fn keyboard_reveals_an_unchanged_pick_and_a_tab_round_trip_preserves_the_grid() {
        use seeddesk_app_widgets::scroll_view::ScrollView;
        let mut session = Session::default();
        while session.countdowns.len() < 100 {
            session.add().unwrap();
        }
        let clock = Clock::new(session, 7);
        let (mut app, _) = connected("grid-reveal", &clock);
        app.resized(520, 400);
        app.show(Tab::Countdown);
        app.pick(99);
        let offset = app.grid_scroll.offset();
        assert!(offset > 0);
        app.show(Tab::Stopwatch);
        app.resized(520, 400);
        assert_eq!(app.grid_scroll.offset(), offset);
        app.show(Tab::Countdown);
        assert_eq!(app.grid_scroll.offset(), offset);
        app.grid_scroll = ScrollView::at(0);
        assert!(
            app.pick_by(1),
            "an unchanged last pick is revealed by keyboard navigation"
        );
        assert_eq!(app.picked, 99);
        assert!(app.grid_scroll.offset() > 0);
        app.grid_scroll = ScrollView::at(0);
        app.show(Tab::Stopwatch);
        app.show(Tab::Countdown);
        assert!(app.grid_scroll.offset() > 0);
    }
    fn expiry_clock(muted: bool) -> Clock {
        let mut session = Session {
            muted,
            ..Session::default()
        };
        session.countdowns[0].name = "Tea".into();
        session.countdowns[0].countdown = Countdown::started(1000, 0);
        session.add().unwrap();
        session.countdowns[1].set = 5000;
        let mut clock = Clock::new(session, 7);
        clock.views = 1;
        clock
    }
    fn expire(app: &mut App, clock: &mut Clock) {
        assert_eq!(clock.settle(1000), [0]);
        refresh(app, clock);
    }
    #[test]
    fn connected_expiry_keeps_duration_text_caret_focus_and_hushes_only_the_first_key() {
        for hovered in [false, true] {
            for muted in [false, true] {
                let mut clock = expiry_clock(muted);
                let (mut app, requests) =
                    connected(&format!("expiry-draft-{hovered}-{muted}"), &clock);
                app.show(Tab::Countdown);
                app.pick(1);
                app.focus = Some(Focus::Length);
                app.field.set("00:09");
                app.field.place_caret(3, false);
                if hovered {
                    app.pointer_moved(10.0, 70.0);
                }
                expire(&mut app, &mut clock);
                assert!(app.session.countdowns[0].countdown.is_ringing());
                assert_eq!(app.clock_ringing(), !muted);
                assert!(app.status().text.contains(&format!(
                    "Tea finished at {}.",
                    format::time_of_day(1000, &app.zone)
                )));
                app.pointer_left();
                assert_eq!(app.picked, 1);
                assert_eq!(app.focus, Some(Focus::Length));
                assert_eq!(app.field.text(), "00:09");
                assert_eq!(app.field.caret(), 3);
                app.key(Key::Character, TextFieldModifiers::default(), Some("7"));
                if !muted {
                    assert_eq!(app.field.text(), "00:09");
                    answer(&mut app, &mut clock, &requests);
                    app.key(Key::Character, TextFieldModifiers::default(), Some("7"));
                }
                assert_eq!(app.field.text(), "00:709");
                assert_eq!(app.picked, 1);
            }
        }
    }
    #[test]
    fn connected_expiry_skips_a_blurred_duration_draft_and_an_open_picker() {
        for picker in [false, true] {
            let mut clock = expiry_clock(true);
            let (mut app, requests) = connected(&format!("expiry-picker-{picker}"), &clock);
            app.show(Tab::Countdown);
            app.pick(1);
            if picker {
                assert!(app.open_picker());
            } else {
                app.field.set("00:09");
                app.focus = Some(Focus::Name);
                app.blur();
                if !requests.borrow().is_empty() {
                    answer(&mut app, &mut clock, &requests);
                }
            }
            expire(&mut app, &mut clock);
            assert_eq!(app.picked, 1);
            assert_eq!(app.picker.is_open(), picker);
            if !picker {
                assert_eq!(app.field.text(), "00:09");
            }
        }
    }
    #[test]
    fn an_explicit_action_discards_an_expiry_selection_held_under_hover() {
        for action in 0..6 {
            let mut clock = expiry_clock(true);
            let (mut app, requests) = connected(&format!("expiry-explicit-{action}"), &clock);
            app.show(Tab::Countdown);
            app.pick(1);
            app.pointer_moved(10.0, 70.0);
            expire(&mut app, &mut clock);
            assert_eq!(app.picked, 1);
            match action {
                0 => {
                    app.pick(1);
                }
                1 => {
                    app.act(Action::Clear);
                    answer(&mut app, &mut clock, &requests);
                }
                2 => {
                    app.show(Tab::Stopwatch);
                }
                3 => {
                    app.start_countdown();
                    answer(&mut app, &mut clock, &requests);
                }
                4 => {
                    app.add_countdown();
                    answer(&mut app, &mut clock, &requests);
                }
                _ => {}
            }
            app.pointer_left();
            if action == 5 {
                assert_eq!(app.picked, 0, "an untouched view follows the expiry");
            } else if action == 4 {
                assert_eq!(app.picked, 2);
            } else {
                assert_eq!(
                    app.picked, 1,
                    "an explicit action supersedes automatic selection"
                );
            }
        }
    }
    #[test]
    fn another_view_removing_a_timer_retires_its_name_batch_but_keeps_its_field_draft() {
        for new_epoch in [false, true] {
            let mut clock = expiry_clock(true);
            let (mut app, requests) = connected(&format!("retired-name-{new_epoch}"), &clock);
            app.show(Tab::Countdown);
            app.name_field.set("Unsent name");
            app.queue_name_at(app.input_now);
            assert_eq!(app.view.as_ref().unwrap().names.len(), 1);
            if new_epoch {
                clock = Clock::new(Session::default(), 8);
            } else {
                clock_apply(&mut clock, 2, 1, 10, Operation::Remove(0));
            }
            refresh(&mut app, &clock);
            assert!(app.view.as_ref().unwrap().names.is_empty());
            assert!(app.view.as_ref().unwrap().name_due.is_none());
            assert_eq!(app.name_wait(app.input_now + NAME_BATCH), None);
            assert_eq!(app.name_field.text(), "Unsent name");
            app.flush_name_at(app.input_now + NAME_BATCH);
            assert!(requests.borrow().is_empty());
        }
    }
    #[track_caller]
    fn elsewhere(app: &mut App, clock: &mut Clock, operation: Operation) {
        assert!(clock_apply(clock, 2, 1, app.now, operation)
            .refusal
            .is_none());
        refresh(app, clock);
    }
    fn settle_saves(app: &mut App, clock: &mut Clock) {
        while let Some(save) = clock.begin_save() {
            clock.saved(save.revision, Ok(()));
        }
        refresh(app, clock);
    }
    fn hover_start_stop(app: &mut App) {
        let area = control_area(app, Action::StartStop);
        point_at(app, area);
    }
    #[test]
    fn a_held_start_or_stop_never_turns_into_its_opposite_after_another_view_acts() {
        for running in [false, true] {
            let mut clock = Clock::new(Session::default(), 7);
            clock.views = 2;
            let (mut app, requests) = connected(&format!("held-start-stop-{running}"), &clock);
            if running {
                app.act(Action::StartStop);
                answer(&mut app, &mut clock, &requests);
            }
            hover_start_stop(&mut app);
            app.press();
            app.now = 500;
            elsewhere(
                &mut app,
                &mut clock,
                if running {
                    Operation::Stop
                } else {
                    Operation::Start
                },
            );
            assert_eq!(
                app.controls()[0].label,
                if running { STOP } else { START },
                "the held button keeps saying what it was pressed as"
            );
            app.release();
            assert!(
                requests.borrow().is_empty(),
                "letting go does nothing rather than the opposite"
            );
            assert_eq!(clock.session.stopwatch.is_running(), !running);
            assert_eq!(app.session.stopwatch.is_running(), !running);
        }
        // Without anybody else acting, the held press still does what it says.
        let mut clock = Clock::new(Session::default(), 7);
        let (mut app, requests) = connected("held-start-unchanged", &clock);
        hover_start_stop(&mut app);
        app.press();
        app.release();
        assert!(matches!(requests.borrow()[0].operation, Operation::Start));
        assert!(
            app.clock_controls_ready(),
            "an in-flight start does not gray out the buttons"
        );
        answer(&mut app, &mut clock, &requests);
        assert!(clock.session.stopwatch.is_running());
        assert_eq!(
            control_states(&app),
            vec![(STOP, true), (LAP, true), (RESET, false)],
            "the window's own start immediately updates the hovered controls"
        );
    }
    #[test]
    fn a_fractional_length_survives_start_clear_start_and_reopening() {
        for (typed, total, shown) in [("0:30.5", 30_500, "00:30.5"), ("0.5s", 500, "00:00.5")] {
            let mut clock = Clock::new(Session::default(), 7);
            let (mut app, requests) = connected(&format!("fraction-{total}"), &clock);
            app.show(Tab::Countdown);
            app.field.set(typed);
            app.focus = Some(Focus::Length);
            app.start_countdown();
            answer(&mut app, &mut clock, &requests);
            assert_eq!(app.field.text(), shown);
            assert!(
                app.may_pick_automatically(),
                "the line is the countdown's own"
            );
            app.act(Action::Clear);
            answer(&mut app, &mut clock, &requests);
            assert_eq!(app.field.text(), shown);
            app.act(Action::Countdown);
            assert!(matches!(
                requests.borrow()[0].operation,
                Operation::StartCountdown { total: sent, .. } if sent == total
            ));
            answer(&mut app, &mut clock, &requests);
            assert_eq!(clock.session.countdowns[0].set, total);
            let mut session = clock.session.clone();
            session.countdowns[0].countdown = Countdown::Idle;
            let reopened = crate::fixture::with(&format!("fraction-reopened-{total}"), session);
            assert_eq!(reopened.field.text(), shown);
            assert_eq!(reopened.typed_or_remembered(), total);
        }
    }
    /// One window editing the name of countdown 1 while another removes it,
    /// with every save settled, so nothing but the kept text protects close.
    fn kept_name(name: &str, new_epoch: bool) -> (App, Clock, Rc<RefCell<Vec<Request>>>) {
        let mut clock = Clock::new(Session::default(), 7);
        clock.views = 2;
        assert!(clock_apply(&mut clock, 2, 1, 0, Operation::Add)
            .refusal
            .is_none());
        let (mut app, requests) = connected(name, &clock);
        app.show(Tab::Countdown);
        app.pick(0);
        app.focus = Some(Focus::Name);
        app.name_field.set("Unsent name");
        app.queue_name_at(app.input_now);
        if new_epoch {
            clock = Clock::new(clock.session.clone(), 8);
            clock.views = 2;
            refresh(&mut app, &clock);
        } else {
            elsewhere(&mut app, &mut clock, Operation::Remove(0));
        }
        settle_saves(&mut app, &mut clock);
        assert!(app.view.as_ref().unwrap().names.is_empty());
        assert_eq!(app.name_field.text(), "Unsent name");
        (app, clock, requests)
    }
    #[test]
    fn closing_after_another_view_removes_the_countdown_asks_about_its_kept_name() {
        for new_epoch in [false, true] {
            let (mut app, _clock, requests) =
                kept_name(&format!("kept-name-close-{new_epoch}"), new_epoch);
            assert!(!app.close_clock(), "the kept name is not lost silently");
            assert!(app.close_question().is_some());
            app.answer_clock_close(Unsaved::Save);
            assert!(!app.clock_exit());
            assert!(app
                .close_question()
                .unwrap()
                .message()
                .starts_with("That countdown is no longer available. Your name draft is kept."));
            app.answer_clock_close(Unsaved::Cancel);
            assert!(app.close_question().is_none());
            assert_eq!(app.name_field.text(), "Unsent name");
            // Selecting another countdown puts the draft away, not out.
            app.pick(0);
            assert!(!app.close_clock());
            app.answer_clock_close(Unsaved::Discard);
            assert!(app.clock_exit());
            assert!(requests.borrow().is_empty());
        }
    }
    #[test]
    fn a_kept_draft_goes_only_to_the_countdown_it_is_explicitly_applied_to() {
        for new_epoch in [false, true] {
            let (mut app, mut clock, requests) =
                kept_name(&format!("kept-name-apply-{new_epoch}"), new_epoch);
            app.blur();
            let show = |app: &App| {
                app.command_table()
                    .commands
                    .iter()
                    .find(|command| command.name == "Show kept draft: Unsent name")
                    .map(|command| (command.action, command.checked))
            };
            let (action, checked) = show(&app).unwrap();
            assert!(action >= KEPT_DRAFT_COMMANDS);
            assert!(checked);
            assert!(app.command_table().get(309).unwrap().enabled);
            // Choosing a countdown keeps the draft under its own number.
            let live = if new_epoch { 1 } else { 0 };
            app.pick(live);
            assert_eq!(show(&app), Some((action, false)));
            assert!(!app.command_table().get(309).unwrap().enabled);
            assert_ne!(app.name_field.text(), "Unsent name");
            assert!(app.run_table_command(action));
            assert_eq!(app.name_field.text(), "Unsent name");
            assert!(requests.borrow().is_empty(), "showing applies nothing");
            assert!(app.run_table_command(309));
            app.flush_name_at(app.input_now + NAME_BATCH);
            let target = clock.timers[live];
            assert_eq!(requests.borrow().len(), 1);
            assert_eq!(
                requests.borrow()[0].operation,
                Operation::WithNames {
                    names: vec![(target, "Unsent name".into())],
                    then: Box::new(Operation::Rename {
                        timer: target,
                        name: "Unsent name".into(),
                    }),
                }
            );
            answer(&mut app, &mut clock, &requests);
            settle_saves(&mut app, &mut clock);
            assert_eq!(clock.session.countdowns[live].name, "Unsent name");
            assert_eq!(
                clock.session.countdowns.len(),
                if new_epoch { 2 } else { 1 },
                "the removed countdown is not brought back"
            );
            assert!(show(&app).is_none());
            assert!(app.close_clock());
        }
    }
    #[test]
    fn kept_draft_commands_and_the_no_target_reason_read_in_german_too() {
        use seeddesk_app_services::regional;
        let (mut app, _clock, requests) = kept_name("kept-name-german", false);
        app.blur();
        let english = app
            .command_table()
            .commands
            .iter()
            .find(|command| command.name == "Show kept draft: Unsent name")
            .map(|command| command.action)
            .unwrap();
        regional::with_preferences(&german(), || {
            let table = app.command_table();
            let shown = table
                .commands
                .iter()
                .find(|command| command.name == "Behaltenen Entwurf zeigen: Unsent name")
                .expect("the kept draft under its own name");
            assert_eq!(shown.action, english, "the same draft keeps its number");
            assert!(shown.checked);
            assert_eq!(
                table.get(309).unwrap().name,
                "Behaltenen Entwurf auf den gewählten Countdown anwenden"
            );
            assert_eq!(table.get(310).unwrap().name, "Behaltenen Entwurf verwerfen");
            assert!(!app.close_clock());
            app.answer_clock_close(Unsaved::Save);
            assert!(app.close_question().unwrap().message().starts_with(
                "Dieser Countdown ist nicht mehr verfügbar. Ihr Entwurf für den Namen bleibt erhalten."
            ));
        });
        assert_eq!(app.name_field.text(), "Unsent name");
        assert!(!app.clock_exit());
        assert!(requests.borrow().is_empty());
    }
    #[test]
    fn a_shown_kept_draft_can_be_dropped_on_purpose() {
        let (mut app, clock, requests) = kept_name("kept-name-discard", false);
        app.blur();
        assert!(app.run_table_command(310));
        assert_eq!(app.name_field.text(), clock.session.countdowns[0].name);
        assert!(app.kept_drafts().is_empty());
        assert!(app.close_clock());
        assert!(requests.borrow().is_empty());
    }
    #[test]
    fn a_refused_name_flush_does_not_keep_a_zero_duration_wake() {
        let clock = Clock::new(Session::default(), 7);
        let (mut app, _) = connected("refused-name-wake", &clock);
        app.name_field.set("Keep my draft");
        app.queue_name_at(app.input_now);
        app.view.as_mut().unwrap().next_request = u64::MAX;
        app.flush_name_at(app.input_now + NAME_BATCH);
        assert_eq!(app.name_wait(app.input_now + NAME_BATCH), None);
        assert_eq!(app.name_field.text(), "Keep my draft");
        assert_eq!(app.view.as_ref().unwrap().names.len(), 1);
    }
    #[test]
    fn typing_in_a_test_window_uses_the_shell_clock_for_the_name_batch() {
        let mut clock = Clock::new(Session::default(), 7);
        let (mut app, requests) = connected("shell-name-clock", &clock);
        app.show(Tab::Countdown);
        let mut window = crate::fixture::window(app);
        window.advance(Duration::from_secs(300));
        let layout = crate::layout::compute(&window.app);
        window.click_in(layout.setter().unwrap().name_field());
        window.app.name_field.select_all();
        let typed_at = window.now();
        window.type_text("Tea");
        assert_eq!(
            window.app.view.as_ref().unwrap().name_due,
            Some(typed_at + NAME_BATCH)
        );
        assert!(requests.borrow().is_empty());
        window.advance(NAME_BATCH - Duration::from_millis(1));
        assert!(requests.borrow().is_empty());
        window.advance(Duration::from_millis(1));
        assert_eq!(requests.borrow().len(), 1);
        answer(&mut window.app, &mut clock, &requests);
        assert_eq!(clock.session.countdowns[0].name, "Tea");
    }
    #[test]
    fn the_large_text_preset_view_clips_hits_paint_and_inventory_and_its_thumb_reaches_both_last_lengths(
    ) {
        use seeddesk_app_window::shell::BTN_LEFT;
        use seeddesk_ui::appearance;
        let _restore =
            AppearanceGuard::with(|s| s.preferences.text_size = appearance::TextSize::LARGEST);
        let mut clock = Clock::new(Session::default(), 7);
        clock.views = 1;
        let (mut app, requests) = connected("large-presets-window", &clock);
        app.show(Tab::Countdown);
        let mut window = crate::fixture::window(app);
        window.resize(520, 400);
        window
            .move_to(65.0, 385.0)
            .press(BTN_LEFT)
            .release(BTN_LEFT);
        assert_eq!(window.app.preset_scroll.offset(), 0);
        assert!(requests.borrow().is_empty(), "the status bar is no preset");
        assert!(!window.app.countdown().is_set());
        let before = window.repaint();
        let layout = crate::layout::compute(&window.app);
        let setter = layout.setter().unwrap();
        assert!(setter.preset_bar().is_shown());
        let (view, bar) = (setter.preset_view(), setter.preset_bar());
        window
            .move_to(
                f64::from(bar.thumb.centre_x()),
                f64::from(bar.thumb.centre_y()),
            )
            .press(BTN_LEFT);
        window
            .move_to(
                f64::from(bar.track.centre_x()),
                f64::from(bar.track.bottom()),
            )
            .release(BTN_LEFT);
        assert_eq!(
            window.app.preset_scroll.offset(),
            crate::layout::compute(&window.app)
                .setter()
                .unwrap()
                .preset_extent()
                .furthest()
        );
        let after = window.repaint();
        for y in 0..before.height {
            for x in 0..before.width {
                if !view.holds_pixel(x, y) && !bar.track.holds_pixel(x, y) {
                    assert_eq!(
                        before.pixel(x, y),
                        after.pixel(x, y),
                        "preset painting escaped its view at {x},{y}"
                    );
                }
            }
        }
        for label in ["25 min", "1 hour"] {
            let index = PRESETS
                .iter()
                .position(|(candidate, _)| *candidate == label)
                .unwrap();
            let layout = crate::layout::compute(&window.app);
            let setter = layout.setter().unwrap();
            let shown = setter.shown_chip(index);
            assert!(!shown.is_empty());
            let inventory = crate::inspect::inventory(&window.app, 10000);
            let node = inventory
                .nodes
                .iter()
                .find(|node| node.label == label)
                .unwrap();
            assert!(node.is_rect(shown.x, shown.y, shown.width, shown.height));
            window.click_in(shown);
            assert_eq!(requests.borrow().len(), 1);
            answer(&mut window.app, &mut clock, &requests);
            assert_eq!(
                clock.session.countdowns[0].countdown.total(),
                PRESETS[index].1
            );
        }
    }
    #[test]
    fn preset_offsets_clamp_after_text_and_tab_changes_and_the_picker_takes_the_wheel() {
        use seeddesk_app_widgets::scroll_view::ScrollView;
        use seeddesk_ui::appearance;
        let large =
            AppearanceGuard::with(|s| s.preferences.text_size = appearance::TextSize::LARGEST);
        let clock = Clock::new(Session::default(), 7);
        let (mut app, requests) = connected("preset-clamp-picker", &clock);
        app.resized(520, 400);
        app.show(Tab::Countdown);
        app.preset_scroll = ScrollView::at(usize::MAX);
        app.clamp_scroll();
        assert_eq!(
            app.preset_scroll.offset(),
            crate::layout::compute(&app)
                .setter()
                .unwrap()
                .preset_extent()
                .furthest()
        );
        drop(large);
        app.resized(520, 400);
        assert!(
            app.preset_scroll.offset()
                <= crate::layout::compute(&app)
                    .setter()
                    .unwrap()
                    .preset_extent()
                    .furthest()
        );
        app.show(Tab::Stopwatch);
        app.preset_scroll = ScrollView::at(usize::MAX);
        app.show(Tab::Countdown);
        assert!(
            app.preset_scroll.offset()
                <= crate::layout::compute(&app)
                    .setter()
                    .unwrap()
                    .preset_extent()
                    .furthest()
        );
        app.open_picker();
        let picker = app.picker_layout().unwrap();
        let minutes = picker
            .segments
            .iter()
            .find(|segment| segment.unit == seeddesk_app_widgets::date_picker::Unit::Minutes)
            .unwrap()
            .value;
        app.pointer_moved(f64::from(minutes.centre_x()), f64::from(minutes.centre_y()));
        let offset = app.preset_scroll.offset();
        let lap_offset = app.scroll.offset();
        let value = app.picker.value();
        assert!(app.wheel(seeddesk_app_widgets::scroll_view::Wheel {
            notches: -1,
            pixels: 0.0
        }));
        assert_ne!(app.picker.value(), value);
        assert_eq!(app.preset_scroll.offset(), offset);
        assert_eq!(app.scroll.offset(), lap_offset);
        assert!(requests.borrow().is_empty());
    }
    #[test]
    fn clicking_start_and_clear_under_hover_keeps_controls_responsive_across_replies_and_saves() {
        let mut clock = Clock::new(Session::default(), 7);
        clock.views = 1;
        let (mut app, requests) = connected("hover-start-clear-async", &clock);
        app.show(Tab::Countdown);
        assert_eq!(
            control_states(&app),
            vec![(START, true), (EXTEND, false), (CLEAR, false), (ADD, true)]
        );

        // Clicking Start keeps the pointer inside the window and leaves the
        // request in flight: controls must neither gray out nor freeze.
        click_control(&mut app, Action::Countdown);
        assert!(app.stable.protected());
        assert!(app.clock_controls_ready());
        assert_eq!(
            control_states(&app),
            vec![(START, true), (EXTEND, false), (CLEAR, false), (ADD, true)]
        );
        assert_eq!(requests.borrow().len(), 1);

        answer(&mut app, &mut clock, &requests);
        assert!(app.stable.protected());
        assert!(app.frozen_controls.is_none());
        assert_eq!(
            control_states(&app),
            vec![(HOLD, true), (EXTEND, true), (CLEAR, true), (ADD, true)]
        );

        // Background save-status broadcasts arrive while the pointer stays in
        // the window and must not freeze the controls either.
        let save = clock.begin_save().unwrap();
        refresh(&mut app, &clock);
        assert!(app.frozen_controls.is_none());
        assert_eq!(
            control_states(&app),
            vec![(HOLD, true), (EXTEND, true), (CLEAR, true), (ADD, true)]
        );

        // Click Clear while the earlier save is still running; the save's
        // completion broadcast arriving before Clear's receipt must not freeze
        // the controls disabled.
        click_control(&mut app, Action::Clear);
        assert!(app.clock_controls_ready());
        assert_eq!(requests.borrow().len(), 1);
        clock.saved(save.revision, Ok(()));
        refresh(&mut app, &clock);
        assert!(app.frozen_controls.is_none());
        assert_eq!(
            control_states(&app),
            vec![(HOLD, true), (EXTEND, true), (CLEAR, true), (ADD, true)]
        );

        answer(&mut app, &mut clock, &requests);
        assert!(app.frozen_controls.is_none());
        assert_eq!(
            control_states(&app),
            vec![(START, true), (EXTEND, false), (CLEAR, false), (ADD, true)]
        );

        click_control(&mut app, Action::Countdown);
        answer(&mut app, &mut clock, &requests);
        assert_eq!(
            control_states(&app),
            vec![(HOLD, true), (EXTEND, true), (CLEAR, true), (ADD, true)]
        );
    }
    #[test]
    fn rapid_follow_up_clicks_queue_in_order_deduplicate_one_shots_and_wait_on_close() {
        let mut clock = Clock::new(Session::default(), 7);
        clock.views = 1;
        let (mut app, requests) = connected("rapid-queue", &clock);
        app.show(Tab::Countdown);

        // Double-clicking Start before the first reply arrives does not queue a
        // duplicate StartCountdown (which the owner would refuse), while a
        // follow-up Add queues cleanly behind it.
        click_control(&mut app, Action::Countdown);
        click_control(&mut app, Action::Countdown);
        click_control(&mut app, Action::Add);
        assert_eq!(requests.borrow().len(), 1);
        assert_eq!(app.view.as_ref().unwrap().queued.len(), 1);
        answer(&mut app, &mut clock, &requests);
        assert!(app.view.as_ref().unwrap().refusal.is_none());
        assert_eq!(requests.borrow().len(), 1);
        assert!(matches!(requests.borrow()[0].operation, Operation::Add));
        answer(&mut app, &mut clock, &requests);
        assert_eq!(clock.session.countdowns.len(), 2);
        assert!(clock.session.countdowns[0].countdown.is_running());

        app.pick(0);
        let before = clock.session.countdowns[0].countdown.total();
        click_control(&mut app, Action::Extend);
        click_control(&mut app, Action::Extend);
        click_control(&mut app, Action::Extend);
        assert_eq!(requests.borrow().len(), 1);
        assert_eq!(app.view.as_ref().unwrap().queued.len(), 2);
        for _ in 0..3 {
            answer(&mut app, &mut clock, &requests);
        }
        assert_eq!(
            clock.session.countdowns[0].countdown.total(),
            before + 3 * EXTENSION
        );

        // Rapid Stopwatch Lap/Lap/Stop preserves each click's exact timestamp.
        app.show(Tab::Stopwatch);
        app.now = 0;
        click_control(&mut app, Action::StartStop);
        answer(&mut app, &mut clock, &requests);
        app.now = 1_000;
        click_control(&mut app, Action::Lap);
        app.now = 2_500;
        click_control(&mut app, Action::Lap);
        app.now = 4_000;
        click_control(&mut app, Action::StartStop);
        assert_eq!(requests.borrow().len(), 1);
        assert_eq!(app.view.as_ref().unwrap().queued.len(), 2);
        // Closing while queued actions wait holds the window open until every
        // queued action and its save complete.
        assert!(!app.close_clock());
        assert!(app.close_question().is_none());
        for _ in 0..3 {
            answer(&mut app, &mut clock, &requests);
        }
        assert_eq!(clock.session.stopwatch.laps, vec![1_000, 2_500]);
        assert!(!clock.session.stopwatch.is_running());
        assert_eq!(clock.session.stopwatch.elapsed_at(9_000), 4_000);
        assert!(!app.clock_exit(), "save has not finished yet");
        settle_saves(&mut app, &mut clock);
        assert!(app.clock_exit());
    }
    #[test]
    fn queued_actions_clear_on_refusal_or_disconnect_and_respect_the_queue_bound() {
        let mut clock = Clock::new(Session::default(), 7);
        clock.views = 2;
        let (mut app, requests) = connected("queue-clear", &clock);
        app.show(Tab::Countdown);
        click_control(&mut app, Action::Countdown);
        answer(&mut app, &mut clock, &requests);

        // Another view clears the countdown before our Hold reaches the owner;
        // a queued +1 min behind the refused Hold is discarded rather than sent.
        elsewhere(&mut app, &mut clock, Operation::Clear(0));
        app.pointer_left();
        app.send_operation(Operation::Hold(0));
        app.send_operation(Operation::Extend {
            timer: 0,
            extra: EXTENSION,
        });
        assert_eq!(app.view.as_ref().unwrap().queued.len(), 1);
        answer(&mut app, &mut clock, &requests);
        assert!(app.view.as_ref().unwrap().refusal.is_some());
        assert!(app.view.as_ref().unwrap().queued.is_empty());
        assert!(requests.borrow().is_empty());

        app.send_operation(Operation::Add);
        app.send_operation(Operation::Add);
        assert_eq!(app.view.as_ref().unwrap().queued.len(), 1);
        app.clock_event(Event::Unavailable("Connection lost".into()));
        assert!(!app.clock_controls_ready());
        assert!(app.view.as_ref().unwrap().queued.is_empty());

        let (mut app, requests) = connected("queue-bound", &clock);
        for _ in 0..=MAX_QUEUED {
            app.send_operation(Operation::Add);
        }
        assert_eq!(requests.borrow().len(), 1);
        assert_eq!(app.view.as_ref().unwrap().queued.len(), MAX_QUEUED);
        app.send_operation(Operation::Add);
        assert_eq!(app.view.as_ref().unwrap().queued.len(), MAX_QUEUED);
        assert!(app.status().text.contains("previous clock action"));
    }
    #[test]
    fn initial_connect_under_hover_shows_live_controls_while_unsolicited_expiry_still_freezes() {
        let mut session = Session::default();
        session.countdowns[0].countdown = Countdown::started(1_000, 0);
        let mut clock = Clock::new(session, 7);
        clock.views = 1;
        let mut app = crate::fixture::app("initial-hover-connect");
        app.show(Tab::Countdown);
        let requests = Rc::new(RefCell::new(Vec::new()));
        let sent = requests.clone();
        app.connect_with(
            move |request| {
                sent.borrow_mut().push(request);
                Ok(())
            },
            || Ok(()),
        );
        // Pointer enters before the owner's initial snapshot arrives.
        app.pointer_moved(20.0, 20.0);
        assert!(app.stable.protected());
        assert!(!app.clock_controls_ready());
        refresh(&mut app, &clock);
        assert!(app.clock_controls_ready());
        assert!(app.frozen_controls.is_none());
        assert_eq!(
            control_states(&app),
            vec![(HOLD, true), (EXTEND, true), (CLEAR, true), (ADD, true)]
        );

        // An unsolicited expiry while hovering freezes Hold so it cannot flip
        // to Again under the pointer, including across save broadcasts.
        clock.settle(1_000);
        refresh(&mut app, &clock);
        assert_eq!(
            control_states(&app),
            vec![(HOLD, true), (EXTEND, true), (CLEAR, true), (ADD, true)]
        );
        let save = clock.begin_save().unwrap();
        refresh(&mut app, &clock);
        clock.saved(save.revision, Ok(()));
        refresh(&mut app, &clock);
        assert_eq!(
            control_states(&app),
            vec![(HOLD, true), (EXTEND, true), (CLEAR, true), (ADD, true)]
        );
        app.pointer_left();
        assert_eq!(
            control_states(&app),
            vec![(AGAIN, true), (EXTEND, true), (CLEAR, true), (ADD, true)]
        );
        assert!(requests.borrow().is_empty());
    }

    #[test]
    fn retry_button_is_hidden_when_healthy_and_settles_for_500ms_on_failure() {
        let mut clock = Clock::new(Session::default(), 7);
        clock.views = 1;
        let (mut app, requests) = connected("retry-settle", &clock);
        let healthy = crate::layout::compute(&app);
        assert!(healthy.retry.is_empty());
        assert!(healthy.retry_reserve > 0);
        assert!(
            crate::inspect::inventory(&app, 128)
                .nodes
                .iter()
                .all(|node| node.label != "Retry"),
            "healthy window exposes no Retry button"
        );

        app.act(Action::StartStop);
        answer(&mut app, &mut clock, &requests);
        let t0 = app.input_now;
        finish_save(&mut app, &mut clock, Err("disk full"));
        let failed = crate::layout::compute(&app);
        assert!(!failed.retry.is_empty());
        assert!(
            !app.retry_pointer_enabled(),
            "freshly revealed Retry must settle for 500 ms before accepting clicks"
        );

        // Clicking Retry before 500 ms is blocked.
        point_at(&mut app, failed.retry);
        assert!(!app.press());
        assert!(requests.borrow().is_empty());

        // After 500 ms, Retry activates and dispatches Operation::Retry.
        app.input_now = t0 + Duration::from_millis(500);
        assert!(app.expire_moved(app.input_now));
        assert!(app.retry_pointer_enabled());
        point_at(&mut app, failed.retry);
        assert!(app.press());
        assert!(app.release());
        assert!(matches!(
            requests.borrow().first().map(|r| &r.operation),
            Some(Operation::Retry)
        ));
        answer(&mut app, &mut clock, &requests);
        finish_save(&mut app, &mut clock, Ok(()));
        assert!(
            crate::layout::compute(&app).retry.is_empty(),
            "Retry hides again once the save succeeds"
        );
    }

    #[test]
    fn smart_initial_tab_opens_countdown_once_on_first_snapshot_only() {
        // Ringing countdown with clear stopwatch opens on Countdown and picks the ringing timer.
        let mut session = Session::default();
        session.add().unwrap();
        session.countdowns[1].name = "Tea".into();
        session.countdowns[1].countdown = Countdown::started(1_000, 0);
        session.settle(1_000);
        let clock = Clock::new(session, 7);
        let (app, _) = connected("smart-tab-ringing", &clock);
        assert_eq!(app.tab, Tab::Countdown);
        assert_eq!(app.picked, 1);

        // Running stopwatch keeps Stopwatch even when a countdown also runs.
        let mut both = Session::default();
        both.stopwatch.start(0);
        both.countdowns[0].countdown = Countdown::started(60_000, 0);
        let clock_both = Clock::new(both, 7);
        let (app_both, _) = connected("smart-tab-stopwatch-running", &clock_both);
        assert_eq!(app_both.tab, Tab::Stopwatch);

        // A later expiry never switches tabs away from Stopwatch once already connected.
        let mut late_session = Session::default();
        late_session.countdowns[0].countdown = Countdown::started(1_000, 0);
        let mut late_clock = Clock::new(late_session, 7);
        let mut late = crate::fixture::app("smart-tab-no-later-jump");
        late.show(Tab::Stopwatch);
        late.connect_with(|_| Ok(()), || Ok(()));
        refresh(&mut late, &late_clock);
        assert_eq!(late.tab, Tab::Stopwatch);
        late_clock.settle(1_000);
        refresh(&mut late, &late_clock);
        assert_eq!(
            late.tab,
            Tab::Stopwatch,
            "later expiry must never switch tabs under the user"
        );
    }
}
