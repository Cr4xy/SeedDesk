use crate::page::Preclose;
use crate::pages::startup::{
    background::{self, ActionTarget},
    intents::{self, Intents, Outcome, Settled},
    layout,
    order::OrderLane,
    service::{self, Answer, EntryRef, Request, View},
    widget::WidgetSource,
};
use crate::service_locale::{self as locale, deferred, DeferredText};
use seeddesk_app_drawing::text::Text;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_storage::owned_work::{AdmissionError, Completion, OwnedWorkSlot, WorkerReply};
use seeddesk_app_storage::{homes::Home, saved::Document};
use seeddesk_app_ui::ButtonState;
use seeddesk_app_widgets::scroll_view::{ScrollView, Wheel};
use seeddesk_app_widgets::{
    choice,
    split_pane::{Kept, Orientation, SplitPane},
    status_line::{Status, Tone, Words},
};
use seeddesk_ui::stable_list::StableList;
use seeddesk_ui::TextFieldModifiers;
use std::{
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};
pub const ACTION: WidgetSource = widget_source!(Action);
pub const STATUS_DEFINITION: WidgetSource = widget_source!(Definition);
pub use seeddesk_control_ui::form::Key;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollPane {
    List,
    Detail,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Row(usize),
    PermissionRow(usize),
    Background(background::Action),
    Once,
    Separate,
    Disabled,
    DesktopTool,
    Start,
    Refresh,
    Rescan,
    RetryOrderSave,
    Scrollbar(ScrollPane),
}
impl Target {
    pub const fn is_mode(self) -> bool {
        matches!(self, Self::Once | Self::Separate | Self::Disabled)
    }

    pub const fn role(self) -> &'static str {
        match self {
            Self::Scrollbar(_) => "scrollbar",
            Self::Once | Self::Separate | Self::Disabled => choice::ROLE,
            Self::DesktopTool => "checkbox",
            _ => "button",
        }
    }
}
#[cfg(test)]
type HeldRequest = (
    Request,
    std::sync::mpsc::SyncSender<Result<Answer, DeferredText>>,
);
#[cfg(test)]
type HeldMutation = (intents::Job, std::sync::mpsc::SyncSender<intents::Reply>);

/// How long controls that moved or changed meaning stay unpressable, so a
/// press aimed at what was there cannot land on what is there now.
const SETTLE: Duration = Duration::from_millis(500);

pub struct App {
    pub text: Text,
    pub width: i32,
    pub height: i32,
    pub view: View,
    pub selected: usize,
    pub background: background::Background,
    pub background_result: Status,
    pub selected_background:
        Option<seeddesk_app_services::background_portal::RegisteredPrincipalId>,
    pressed_background: Option<ActionTarget>,
    shown: bool,
    pub detail_scroll: ScrollView,
    pub list_scroll: ScrollView,
    pub list_split: SplitPane,
    pub reorder: seeddesk_app_widgets::reorder::Reorder,
    /// The order of the rows, read and written off the window's thread.
    order: OrderLane,
    /// Bottom status message showing read/save progress or errors; persists until replaced or
    /// cleared by the next desktop answer.
    pub message: Status,
    pub hover: Option<Target>,
    pressed: Option<Target>,
    /// A new list waits while a press is held, so the press keeps the entry
    /// it was made on. The press carries that entry's name.
    stable: StableList<View, Option<(String, Option<String>)>>,
    pub confirm: Option<EntryRef>,
    /// False for a moment after the rows moved under the pointer.
    pub armed: bool,
    arm_at: Instant,
    /// False for a moment after Start changed into its confirmation.
    start_armed: bool,
    start_at: Instant,
    work: OwnedWorkSlot<Result<Answer, DeferredText>>,
    mutations: OwnedWorkSlot<intents::Reply>,
    intents: Intents,
    /// Counts choices the desktop accepted. A list asked for before the
    /// newest of them may be older than it and is asked for again.
    epoch: u64,
    asked_epoch: u64,
    /// Only a terminal scan accepted by this App populates this fact. Launch
    /// acceptance and pending preference saves are separate operations.
    pub scan: Option<service::ScanCompletion>,
    pub saved: Option<service::SetCompletion>,
    expected: Option<ExpectedAnswer>,
    next_query: Option<Instant>,
    locale_refresh: bool,
    #[cfg(test)]
    test_requests: Option<Vec<HeldRequest>>,
    #[cfg(test)]
    test_mutations: Option<Vec<HeldMutation>>,
}

/// `Press` is foreground user work; `Poll` checks a busy entry at 2 Hz in the background without
/// blocking or holding up controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Press,
    Poll,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExpectedAnswer {
    View,
    Scan,
}

fn list_split() -> SplitPane {
    SplitPane::new(
        "startup",
        Orientation::SideBySide,
        Kept::First,
        layout::list_sizes,
    )
}

impl App {
    pub fn new(text: Text) -> Self {
        let mut message = Status::new();
        locale::say(
            &mut message,
            deferred("Reading startup entries…", &[]),
            Tone::Quiet,
        );
        let mut app = Self {
            text,
            width: layout::INITIAL_WIDTH,
            height: layout::INITIAL_HEIGHT,
            view: View::default(),
            selected: 0,
            background: background::Background::default(),
            background_result: Status::new(),
            selected_background: None,
            pressed_background: None,
            shown: false,
            detail_scroll: ScrollView::new(),
            list_scroll: ScrollView::new(),
            list_split: list_split(),
            message,
            reorder: Default::default(),
            order: OrderLane::new(Document::of_session(
                Home::State,
                "seeddesk-settings",
                "startup-row-order.json",
            )),
            hover: None,
            pressed: None,
            stable: StableList::press_only(),
            confirm: None,
            armed: false,
            arm_at: Instant::now(),
            start_armed: true,
            start_at: Instant::now(),
            work: OwnedWorkSlot::default(),
            mutations: OwnedWorkSlot::default(),
            intents: Intents::default(),
            epoch: 0,
            asked_epoch: 0,
            scan: None,
            saved: None,
            expected: None,
            next_query: None,
            locale_refresh: false,
            #[cfg(test)]
            test_requests: None,
            #[cfg(test)]
            test_mutations: None,
        };
        // A window with no list yet is a window with nothing to press, so the
        // first read is asked for the same way a press is.
        app.send("refresh", Asked::Press);
        // The stored row order arrives later; the window never waits for it.
        if let Err(error) = app.order.load() {
            app.order_unreadable(error);
        }
        app
    }
    fn say_trouble(&mut self, text: impl Into<DeferredText>) {
        locale::say(&mut self.message, text, Tone::Trouble);
    }
    fn order_unreadable(&mut self, error: String) {
        self.say_trouble(locale::with_detail(
            "The startup row order could not be read.",
            error,
        ));
    }
    fn send(&mut self, operation: &str, asked: Asked) {
        self.send_request(Request::new(operation, 0, "", None), asked);
    }
    fn send_request(&mut self, request: Request, asked: Asked) {
        #[cfg(test)]
        if self.test_requests.is_some() {
            let (send, receive) = std::sync::mpsc::sync_channel(1);
            let mut admitted = None;
            self.send_using(request, asked, |request| {
                admitted = Some(request);
                receive
            });
            if let Some(request) = admitted {
                self.test_requests.as_mut().unwrap().push((request, send));
            }
            return;
        }
        self.send_using(request, asked, service::start);
    }
    fn send_using(
        &mut self,
        request: Request,
        asked: Asked,
        start: impl FnOnce(Request) -> Receiver<Result<Answer, DeferredText>>,
    ) {
        let expected = match request.operation.as_str() {
            "refresh" | "rescan" => ExpectedAnswer::Scan,
            _ => ExpectedAnswer::View,
        };
        let admitted = match asked {
            Asked::Press => self.work.start_foreground(|| start(request)),
            Asked::Poll => self.work.start_observation(|| start(request)),
        };
        match admitted {
            Ok(()) => {
                self.asked_epoch = self.epoch;
                if asked == Asked::Press {
                    self.expected = Some(expected);
                    self.next_query = None;
                }
            }
            Err(AdmissionError::Busy) => {}
            Err(AdmissionError::IdentityExhausted) => self.request_limit(),
        }
    }
    fn request_limit(&mut self) {
        self.say_trouble(deferred(
            "This window has reached its request limit. Close and reopen the app.",
            &[],
        ));
    }
    pub fn scanning(&self) -> bool {
        self.work.is_busy() && !self.work.is_observation()
    }
    fn selected_row(&self) -> Option<&service::Row> {
        self.selected_background
            .is_none()
            .then(|| self.view.rows.get(self.selected))
            .flatten()
    }
    pub fn selected_row_target(&self) -> Target {
        if let Some(principal) = &self.selected_background {
            Target::PermissionRow(
                self.permission_principals()
                    .iter()
                    .position(|p| p == principal)
                    .unwrap_or(usize::MAX),
            )
        } else {
            Target::Row(self.selected)
        }
    }
    fn selected_entry(&self) -> Option<EntryRef> {
        let row = self.selected_row()?;
        Some(EntryRef {
            id: row.id.clone(),
            incarnation: row.incarnation.clone()?,
        })
    }
    fn row_matches(row: &service::Row, entry: &EntryRef) -> bool {
        row.id == entry.id && row.incarnation.as_deref() == Some(entry.incarnation.as_str())
    }
    fn listed(rows: &[service::Row], entry: &EntryRef) -> bool {
        rows.iter().any(|row| Self::row_matches(row, entry))
    }
    fn sort_rows(rows: &mut [service::Row], order: &[String]) {
        rows.sort_by_key(|row| {
            order
                .iter()
                .position(|id| id == &row.id)
                .unwrap_or(usize::MAX)
        });
    }
    fn disarm_for_move(&mut self) {
        self.pointer_left();
        self.armed = false;
        self.arm_at = Instant::now() + SETTLE;
    }
    fn reset_detail(&mut self) {
        self.detail_scroll.reset();
        self.confirm = None;
    }
    fn clear_pointer_press(&mut self) {
        self.hover = None;
        self.pressed = None;
        self.pressed_background = None;
        self.stable.release();
    }
    /// Send the next waiting choice, start or receipt read, when the worker
    /// for them is free.
    fn pump(&mut self, now: Instant) {
        if self.mutations.is_busy() {
            return;
        }
        let rows = &self.view.rows;
        let (job, refused) = self.intents.next(now, |entry| Self::listed(rows, entry));
        for reason in refused {
            self.say_trouble(reason);
        }
        let Some(job) = job else {
            return;
        };
        #[cfg(test)]
        if let Some(held) = &mut self.test_mutations {
            let (send, receive) = std::sync::mpsc::sync_channel(1);
            if self.mutations.start_foreground(|| receive).is_ok() {
                held.push((job, send));
            } else {
                self.intents.answered(None, now);
            }
            return;
        }
        if self
            .mutations
            .start_foreground(|| service::off_thread(move || job.run()))
            .is_err()
        {
            self.intents.answered(None, now);
            self.request_limit();
        }
    }
    fn offer_view(&mut self, view: View) {
        if let Some(view) = self.stable.offer(view) {
            self.accept_view(view);
        }
    }
    fn accept_view(&mut self, mut view: View) {
        self.pressed_background = None;
        Self::sort_rows(&mut view.rows, &self.order.ids);
        let moved = self
            .view
            .rows
            .iter()
            .map(|r| &r.id)
            .ne(view.rows.iter().map(|r| &r.id));
        if moved {
            self.reorder.cancel();
            self.pressed = None;
        }
        let old = self.view.rows.get(self.selected).cloned();
        self.selected = old
            .as_ref()
            .and_then(|old| view.rows.iter().position(|r| r.id == old.id))
            .unwrap_or(0);
        let now_selected = view.rows.get(self.selected);
        if now_selected.map(|r| &r.id) != old.as_ref().map(|r| &r.id) {
            self.reset_detail();
        }
        let changed_meaning = now_selected.is_some_and(|new| {
            old.as_ref().is_some_and(|old| {
                old.incarnation != new.incarnation || old.eligible != new.eligible
            })
        });
        self.next_query = view
            .busy
            .then(|| Instant::now() + Duration::from_millis(500));
        match view.notice.clone() {
            Some(notice) => self.message.say(desktop_notice(notice)),
            None => {
                self.message.clear();
            }
        }
        if changed_meaning {
            self.confirm = None;
        }
        if moved || changed_meaning {
            self.disarm_for_move();
        }
        self.view = view;
        let rows = &self.view.rows;
        self.intents
            .forget_missing(|entry| Self::listed(rows, entry));
        self.clamp_scroll();
    }
    fn apply_order(&mut self) {
        let selected = self.view.rows.get(self.selected).map(|r| r.id.clone());
        let before: Vec<_> = self.view.rows.iter().map(|r| r.id.clone()).collect();
        Self::sort_rows(&mut self.view.rows, &self.order.ids);
        self.selected = selected
            .and_then(|id| self.view.rows.iter().position(|r| r.id == id))
            .unwrap_or(0);
        if self.view.rows.iter().map(|r| &r.id).ne(before.iter()) {
            self.reorder.cancel();
            self.disarm_for_move();
        }
    }
    pub fn poll(&mut self) -> bool {
        self.poll_at(Instant::now())
    }
    pub fn poll_at(&mut self, now: Instant) -> bool {
        let mutation_pending = self
            .background
            .model
            .action
            .as_ref()
            .is_some_and(|action| action.state == background::ActionState::Pending);
        let mut changed = self.background.poll();
        if changed {
            self.pointer_left();
            if self
                .selected_background
                .as_ref()
                .is_some_and(|principal| self.background.model.panel(principal).is_none())
            {
                self.selected_background = None;
                self.detail_scroll.reset();
            }
            if mutation_pending && self.background.message.is_trouble() {
                self.background_result = self.background.message.clone();
            }
            // Reconcile after one terminal mutation, never retransmit it.
            if mutation_pending && self.shown {
                self.background.refresh();
            }
            self.clamp_scroll();
        }
        if let Some(view) = self.stable.take_ready() {
            self.accept_view(view);
            changed = true;
        }
        let order = self.order.poll(now);
        if order.reordered {
            self.apply_order();
        }
        if let Some(error) = order.unreadable {
            self.order_unreadable(error);
        }
        changed |= order.changed;
        if let Some(received) = self.work.try_receive() {
            let foreground = !received.token.is_observation();
            let stale = self.asked_epoch != self.epoch;
            let result = match received.reply {
                WorkerReply::Answer(result) => result,
                WorkerReply::Disconnected => Err(deferred(
                    "The startup request was interrupted. Refresh to try again.",
                    &[],
                )),
            };
            let expected = if foreground {
                self.expected.take()
            } else {
                Some(ExpectedAnswer::View)
            };
            let result = result.and_then(|answer| {
                let matches = matches!(
                    (&answer, expected),
                    (Answer::View(_), Some(ExpectedAnswer::View))
                        | (Answer::Scan(_), Some(ExpectedAnswer::Scan))
                );
                if matches {
                    Ok(answer)
                } else {
                    Err(deferred("The desktop did not complete the requested startup operation. Refresh and check it before trying again.", &[]))
                }
            });
            let completion = match result {
                Ok(Answer::View(view)) => {
                    if stale {
                        self.next_query = Some(now);
                    } else {
                        self.offer_view(view);
                    }
                    Completion::Succeeded
                }
                Ok(Answer::Scan(scan)) if scan.state != service::ScanState::Pending => {
                    if let Some(view) = scan.view.as_ref().filter(|_| !stale) {
                        self.offer_view(view.clone());
                    }
                    let completion = if scan.state == service::ScanState::Succeeded {
                        Completion::Succeeded
                    } else {
                        self.next_query = None;
                        self.say_trouble(
                            scan.error
                                .clone()
                                .map(DeferredText::from)
                                .unwrap_or_else(|| {
                                    deferred(
                                        "Startup inspection did not finish. Refresh to try again.",
                                        &[],
                                    )
                                }),
                        );
                        Completion::Failed
                    };
                    if stale {
                        self.next_query = Some(now);
                    }
                    self.scan = Some(scan);
                    completion
                }
                Ok(Answer::Scan(_)) => {
                    self.say_trouble(deferred(
                        "The desktop has not finished startup inspection. Refresh to try again.",
                        &[],
                    ));
                    self.next_query = None;
                    Completion::Failed
                }
                Ok(Answer::Set(_)) => unreachable!("only the choices' worker saves choices"),
                Err(error) => {
                    self.say_trouble(error);
                    self.next_query = None;
                    Completion::Failed
                }
            };
            self.work
                .accept(&received.token, completion)
                .expect("the App accepts only its delivered startup request");
            changed = true;
        }
        if let Some(received) = self.mutations.try_receive() {
            let reply = match received.reply {
                WorkerReply::Answer(reply) => Some(reply),
                WorkerReply::Disconnected => None,
            };
            let disconnected = reply.is_none();
            let completion = match self.intents.answered(reply, now) {
                Settled::Quiet => Completion::Succeeded,
                Settled::Admitted => {
                    self.epoch += 1;
                    self.stable.discard_pending();
                    Completion::Succeeded
                }
                Settled::Saved {
                    completion,
                    current,
                } => {
                    // A receipt proves its own choice, never the freshness
                    // of the whole overview captured alongside it.
                    self.epoch += 1;
                    self.stable.discard_pending();
                    if current {
                        if let Some(row) = self
                            .view
                            .rows
                            .iter_mut()
                            .find(|row| Self::row_matches(row, &completion.entry))
                        {
                            row.mode.clone_from(&completion.mode);
                        }
                    }
                    self.next_query = Some(now);
                    self.saved = Some(completion);
                    Completion::Succeeded
                }
                Settled::NotSaved(reason) => {
                    self.epoch += 1;
                    self.stable.discard_pending();
                    self.say_trouble(reason);
                    self.next_query = Some(now);
                    Completion::Failed
                }
                Settled::Launched(Ok(Answer::View(view))) => {
                    self.offer_view(view);
                    Completion::Succeeded
                }
                Settled::Launched(result) => {
                    let reason = result.err().unwrap_or_else(|| {
                        deferred("The desktop did not complete the requested startup operation. Refresh and check it before trying again.", &[])
                    });
                    self.say_trouble(reason);
                    Completion::Failed
                }
            };
            let completion = if disconnected {
                Completion::Failed
            } else {
                completion
            };
            self.mutations
                .accept(&received.token, completion)
                .expect("the App accepts only its delivered startup choice");
            changed = true;
        }
        for reason in self.intents.expire(now) {
            self.say_trouble(reason);
            changed = true;
        }
        self.pump(now);
        if self.locale_refresh && !self.work.is_busy() {
            self.locale_refresh = false;
            self.send("query", Asked::Poll);
            changed = true;
        }
        if !self.work.is_busy() && self.next_query.is_some_and(|at| now >= at) {
            self.next_query = None;
            self.send("query", Asked::Poll);
            changed = true;
        }
        if !self.armed && now >= self.arm_at {
            self.armed = true;
            changed = true;
        }
        if !self.start_armed && now >= self.start_at {
            self.start_armed = true;
            changed = true;
        }
        changed
    }
    pub fn next_deadline(&self) -> Option<Instant> {
        [
            self.next_query.filter(|_| !self.work.is_busy()),
            (!self.armed).then_some(self.arm_at),
            (!self.start_armed).then_some(self.start_at),
            self.intents.next_deadline(),
            self.order.next_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }
    pub fn enabled(&self, target: Target) -> bool {
        if target == Target::RetryOrderSave {
            return self.order.failure().is_some()
                && !self.order.writing()
                && !seeddesk_ui::appearance::settling();
        }
        if !self.armed || seeddesk_ui::appearance::settling() {
            return false;
        }
        match target {
            Target::Scrollbar(pane) => layout::scrollbar(self, pane).is_some(),
            Target::PermissionRow(i) => i < self.permission_principals().len(),
            Target::Background(action) => {
                self.background_control(action).is_some_and(|c| c.enabled)
            }
            Target::Once | Target::Separate | Target::Disabled => self
                .selected_row()
                .is_some_and(|row| row.incarnation.is_some()),
            Target::DesktopTool => {
                !self.scanning()
                    && self
                        .selected_row()
                        .is_some_and(|row| row.incarnation.is_some())
            }
            Target::Start => {
                self.start_armed
                    && !self.intents.launching()
                    && self
                        .selected_row()
                        .is_some_and(|r| r.eligible && r.incarnation.is_some())
            }
            // Only the read under way is busy: everything else stays usable.
            Target::Refresh | Target::Rescan => !self.scanning(),
            Target::Row(i) => i < self.view.rows.len(),
            Target::RetryOrderSave => unreachable!("answered above"),
        }
    }
    /// Returns whether `target` is the active startup mode: uses the latest user choice while
    /// saving, otherwise the desktop's reported mode.
    pub fn chosen(&self, target: Target) -> bool {
        self.view.rows.get(self.selected).is_some_and(|row| {
            let mode = self
                .selected_entry()
                .and_then(|entry| self.intents.desired(&entry).map(str::to_owned))
                .unwrap_or_else(|| row.mode.clone());
            matches!(
                (target, mode.as_str()),
                (Target::Once, "once")
                    | (Target::Separate, "separate")
                    | (Target::Disabled, "disabled")
            )
        })
    }
    /// Returns the save status note under the selected entry's controls; the `bool` is `true` when
    /// reporting an error.
    pub fn choice_note(&self) -> Option<(String, bool)> {
        let entry = self.selected_entry()?;
        if self.intents.pending(&entry) {
            return Some((
                crate::service_locale::text("Saving this choice…").to_owned(),
                false,
            ));
        }
        let language = seeddesk_app_services::regional::preferences().language;
        match self.intents.outcome(&entry)? {
            Outcome::Failed(reason) => Some((
                crate::service_locale::format(
                    "This choice was not saved: {reason}",
                    &[("reason", &reason.for_language(language))],
                ),
                true,
            )),
            Outcome::Unconfirmed(reason) => Some((reason.for_language(language), true)),
        }
    }
    pub fn desktop_tool(&self) -> bool {
        self.view
            .rows
            .get(self.selected)
            .is_some_and(|row| row.desktop_tool)
    }
    fn toggle_desktop_tool(&mut self) {
        self.confirm = None;
        let request = self
            .selected_entry()
            .ok_or_else(|| deferred("Rescan before changing this startup entry.", &[]))
            .and_then(|entry| Request::desktop_tool(self.view.page, &entry, !self.desktop_tool()));
        match request {
            Ok(request) => self.send_request(request, Asked::Press),
            Err(reason) => self.say_trouble(reason),
        }
    }
    fn choose(&mut self, mode: &str) {
        self.confirm = None;
        let Some(entry) = self.selected_entry() else {
            self.say_trouble(deferred("Rescan before changing this startup entry.", &[]));
            return;
        };
        self.intents.choose(&entry, mode);
        self.pump(Instant::now());
    }
    fn act(&mut self, target: Target) {
        if !self.enabled(target) {
            return;
        }
        match target {
            Target::PermissionRow(i) => {
                self.selected_background = self.permission_principals().get(i).cloned();
                self.reset_detail();
                self.pointer_left();
            }
            Target::Background(action) => {
                // Pointer dispatch supplies the exact rendered target. Commands
                // capture the current target once before entering this path.
                if let Some(target) = self.pressed_background.take().filter(|held| {
                    held.action == action
                        && self
                            .background_control(action)
                            .is_some_and(|control| control.enabled && control.target == *held)
                }) {
                    self.background_result.clear();
                    self.background.mutate(target);
                    self.pointer_left();
                }
            }
            Target::Row(i) => {
                self.selected_background = None;
                self.selected = i;
                self.reset_detail();
            }
            Target::Once => self.choose("once"),
            Target::Separate => self.choose("separate"),
            Target::Disabled => self.choose("disabled"),
            Target::DesktopTool => self.toggle_desktop_tool(),
            Target::Start if self.confirm.is_none() => {
                self.confirm = self.selected_entry();
                self.start_armed = false;
                self.start_at = Instant::now() + SETTLE;
            }
            Target::Start => {
                if let Some(entry) = self.confirm.take() {
                    if self.intents.launch(&entry) {
                        self.pump(Instant::now());
                    }
                }
            }
            Target::Refresh => {
                self.pointer_left();
                self.background_result.clear();
                self.background.refresh();
                self.send("refresh", Asked::Press);
            }
            Target::Rescan => {
                self.confirm = None;
                self.send("rescan", Asked::Press);
            }
            Target::RetryOrderSave => self.order.retry(Instant::now()),
            Target::Scrollbar(_) => {}
        }
        self.clamp_scroll();
    }
    pub fn pointer_moved(&mut self, x: f64, y: f64) -> bool {
        let rows = layout::reorder_rows(self);
        let reordering = self.reorder.motion(
            seeddesk_app_widgets::reorder::Axis::Vertical,
            layout::list_viewport(self),
            &rows,
            x,
            y,
        );
        if self.reorder.dragging() {
            self.pressed = None;
            return reordering;
        }
        let held = [ScrollPane::List, ScrollPane::Detail]
            .into_iter()
            .find(|pane| self.scroll(*pane).held());
        if let Some(pane) = held {
            let Some(bar) = layout::scrollbar(self, pane) else {
                return false;
            };
            let extent = layout::extent(self, pane);
            let moved = self.scroll_mut(pane).drag(bar, x, y, extent);
            return self.scrolled(moved);
        }
        let target = layout::controls(self)
            .into_iter()
            .find(|c| c.visible.holds(x, y))
            .map(|c| c.target);
        let changed = target != self.hover;
        self.hover = target;
        changed
    }
    pub fn pointer_left(&mut self) -> bool {
        self.reorder.cancel();
        self.clear_pointer_press();
        true
    }
    /// The entry a press on `target` acts on, by name rather than position.
    fn press_identity(&self, target: Target) -> Option<(String, Option<String>)> {
        let index = match target {
            Target::Row(i) => i,
            Target::Once
            | Target::Separate
            | Target::Disabled
            | Target::DesktopTool
            | Target::Start => self.selected,
            _ => return None,
        };
        self.view
            .rows
            .get(index)
            .map(|row| (row.id.clone(), row.incarnation.clone()))
    }
    pub fn press(&mut self, x: f64, y: f64) -> bool {
        self.pointer_moved(x, y);
        self.pressed = self.hover.filter(|t| self.enabled(*t));
        self.pressed_background = self.pressed.and_then(|target| match target {
            Target::Background(action) => self
                .background_control(action)
                .map(|control| control.target),
            _ => None,
        });
        if let Some(target) = self.pressed {
            self.stable.press(self.press_identity(target));
        }
        if let Some(Target::Row(index)) = self.pressed {
            self.reorder.press(index, self.view.rows.len(), x, y);
        }
        if let Some(Target::Scrollbar(pane)) =
            self.pressed.take_if(|t| matches!(t, Target::Scrollbar(_)))
        {
            if let Some(bar) = layout::scrollbar(self, pane) {
                let extent = layout::extent(self, pane);
                let moved = self.scroll_mut(pane).press(bar, x, y, extent);
                self.scrolled(moved);
            }
        }
        true
    }
    pub fn release(&mut self, x: f64, y: f64) -> bool {
        self.pointer_moved(x, y);
        let held = self.stable.release();
        let reordered = self.reorder.dragging();
        if let Some(m) = self.reorder.release(self.view.rows.len()) {
            self.reorder_rows(m);
        }
        if reordered {
            self.pressed = None;
            return true;
        }
        if self.list_scroll.release() | self.detail_scroll.release() {
            return true;
        }
        if let Some(target) = self.pressed.take().filter(|t| Some(*t) == self.hover) {
            if held.is_none_or(|entry| entry == self.press_identity(target)) {
                self.act(target);
            }
        }
        self.pressed_background = None;
        true
    }
    fn reorder_rows(&mut self, m: seeddesk_app_widgets::reorder::Move) {
        self.reorder.cancel();
        if m.apply(&mut self.view.rows) {
            self.selected = m.index(self.selected);
            let ids = self.view.rows.iter().map(|r| r.id.clone()).collect();
            self.order.reordered(ids, Instant::now());
            self.reveal_selected();
        }
    }
    pub fn order_failure_words(&self) -> Option<Words> {
        self.order.failure().map(|reason| {
            Words::trouble(crate::service_locale::format(
                "The startup row order is not saved: {reason} Press Retry.",
                &[(
                    "reason",
                    &reason.for_language(seeddesk_app_services::regional::preferences().language),
                )],
            ))
        })
    }
    pub fn preclose(&self) -> Preclose<'static> {
        let name = locale::text("the startup applications");
        if self.intents.unsaved() || self.order.unsaved() {
            Preclose::Unsaved(name)
        } else if self.intents.saving() || self.order.saving() {
            Preclose::Saving(name)
        } else {
            Preclose::Clean
        }
    }
    /// Save what could not be saved, once more. Nothing being saved now is
    /// sent again.
    pub fn save_before_close(&mut self) {
        let now = Instant::now();
        self.intents.retry_unsaved(now);
        self.order.retry(now);
        self.pump(now);
    }
    pub fn discard_before_close(&mut self) {
        self.intents.discard();
        self.order.discard();
    }
    pub fn reveal_unsaved(&mut self) -> bool {
        let Some(index) = self.view.rows.iter().position(|row| {
            row.incarnation.as_ref().is_some_and(|incarnation| {
                self.intents
                    .outcome(&EntryRef {
                        id: row.id.clone(),
                        incarnation: incarnation.clone(),
                    })
                    .is_some()
            })
        }) else {
            return false;
        };
        self.selected_background = None;
        self.selected = index;
        self.reset_detail();
        self.reveal_selected();
        true
    }
    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        self.hover
            .filter(|t| !matches!(t, Target::Scrollbar(_)))
            .map(|t| self.button_state(t))
    }
    pub fn button_state(&self, target: Target) -> ButtonState {
        if !self.enabled(target) {
            ButtonState::Disabled
        } else if self.pressed == Some(target) {
            ButtonState::Pressed
        } else if self.hover == Some(target) {
            ButtonState::Hovered
        } else {
            ButtonState::Idle
        }
    }
    /// Ignore same-size configures (e.g. click-to-activate) arriving mid-press so the first click
    /// is not swallowed.
    pub fn resized(&mut self, width: i32, height: i32) {
        if (width, height) == (self.width, self.height) {
            return;
        }
        self.width = width;
        self.height = height;
        // The controls have moved, so the press no longer aims at what it hit.
        self.pointer_left();
        self.clamp_scroll();
    }
    pub fn keyboard_left(&mut self) -> bool {
        self.list_scroll.release();
        self.detail_scroll.release();
        self.pressed = None;
        self.pressed_background = None;
        true
    }
    pub fn appearance_changed(&mut self) {
        self.message
            .refresh_language()
            .expect("validated retained startup message");
        self.locale_refresh = true;
        self.background.refresh_locale();
        self.background_result
            .refresh_language()
            .expect("validated retained background result");
        self.pointer_left();
        self.clamp_scroll();
    }
    fn clamp_scroll(&mut self) {
        let list = layout::extent(self, ScrollPane::List);
        let detail = layout::extent(self, ScrollPane::Detail);
        self.list_scroll.clamp(list);
        self.detail_scroll.clamp(detail);
    }
    fn reveal_selected(&mut self) {
        let metric = |pixels: i32| usize::try_from(seeddesk_ui::appearance::metric(pixels));
        let top = self
            .selected_list_index()
            .saturating_mul(metric(36).unwrap_or(0));
        let extent = layout::extent(self, ScrollPane::List);
        self.list_scroll
            .reveal(top, metric(34).unwrap_or(0), extent);
    }
    fn scroll(&self, pane: ScrollPane) -> ScrollView {
        match pane {
            ScrollPane::List => self.list_scroll,
            ScrollPane::Detail => self.detail_scroll,
        }
    }
    fn scroll_mut(&mut self, pane: ScrollPane) -> &mut ScrollView {
        match pane {
            ScrollPane::List => &mut self.list_scroll,
            ScrollPane::Detail => &mut self.detail_scroll,
        }
    }
    /// A pane that moved has moved its controls out from under the pointer.
    fn scrolled(&mut self, moved: bool) -> bool {
        if moved {
            self.clear_pointer_press();
        }
        moved
    }
    /// Scrolls the hovered pane or scrollbar (one row per wheel notch, raw delta for touchpads);
    /// ongoing background work never blocks scrolling.
    pub fn scroll_at(&mut self, x: f64, y: f64, wheel: Wheel) -> bool {
        if seeddesk_ui::appearance::settling() {
            return false;
        }
        for pane in [ScrollPane::List, ScrollPane::Detail] {
            if layout::viewport(self, pane).holds(x, y)
                || layout::scrollbar(self, pane).is_some_and(|b| b.track.holds(x, y))
            {
                let notch = seeddesk_ui::appearance::metric(crate::theme::spacing(|s| {
                    s.page_startup_row_height
                }));
                let notch = usize::try_from(notch).unwrap_or(0);
                let extent = layout::extent(self, pane);
                let moved = self.scroll_mut(pane).wheel(wheel, notch, 1.0, extent);
                return self.scrolled(moved);
            }
        }
        false
    }
    fn select_by(&mut self, rows: isize) -> bool {
        if seeddesk_ui::appearance::settling() {
            return false;
        }
        let current = self.selected_list_index();
        let next = current
            .saturating_add_signed(rows)
            .min(self.list_len().saturating_sub(1));
        if next == current {
            return false;
        }
        self.pointer_left();
        if next < self.view.rows.len() {
            self.selected = next;
            self.selected_background = None;
        } else {
            self.selected_background = self
                .permission_principals()
                .get(next - self.view.rows.len())
                .cloned();
        }
        self.reset_detail();
        self.reveal_selected();
        true
    }

    pub fn key(&mut self, key: Key, modifiers: TextFieldModifiers, _: Option<&str>) -> bool {
        let common = match key {
            Key::Up => seeddesk_app_widgets::keys::Key::Up,
            Key::Down => seeddesk_app_widgets::keys::Key::Down,
            _ => seeddesk_app_widgets::keys::Key::Character,
        };
        let (press, symbol) = seeddesk_app_widgets::commands::press(common, None, modifiers);
        if let Some(entry) = self.command_table().matching(&press, symbol) {
            if entry.enabled {
                self.run_table_command(entry.action);
            }
            return true;
        }
        if key == Key::Escape {
            self.reorder.cancel();
        }
        match key {
            Key::Escape => {
                self.confirm = None;
                self.clamp_scroll();
                true
            }
            Key::Up => self.select_by(-1),
            Key::Down => self.select_by(1),
            Key::Home => self.select_by(-(self.selected_list_index() as isize)),
            Key::End => self.select_by(self.list_len() as isize),
            Key::PageUp | Key::PageDown => {
                let pane = if modifiers.shift {
                    ScrollPane::Detail
                } else {
                    ScrollPane::List
                };
                if seeddesk_ui::appearance::settling() {
                    return false;
                }
                let pages = if key == Key::PageUp { -1 } else { 1 };
                let extent = layout::extent(self, pane);
                let moved = self.scroll_mut(pane).page_by(pages, 0, extent);
                self.scrolled(moved)
            }
            // Enter cannot confirm a second launch: the labelled button is explicit.
            _ => false,
        }
    }
}

/// Formats a desktop notice: by protocol convention, only an in-progress notice ending in `…` is
/// non-error; any other string indicates a failure or refusal.
fn desktop_notice(notice: String) -> Words {
    if notice.ends_with('…') {
        Words::quiet(notice)
    } else {
        Words::trouble(notice)
    }
}

impl App {
    fn command_targets(&self) -> Vec<(Target, String)> {
        let mut targets: Vec<_> = [
            (Target::Once, crate::service_locale::text("One instance")),
            (
                Target::Separate,
                crate::service_locale::text("Separate instances"),
            ),
            (
                Target::Disabled,
                crate::service_locale::text("Disable startup"),
            ),
            (
                Target::Start,
                if self.confirm.is_some() {
                    crate::service_locale::text("Confirm: start another instance now")
                } else {
                    crate::service_locale::text("Start application")
                },
            ),
            (
                Target::Refresh,
                crate::service_locale::text("Refresh startup applications"),
            ),
            (
                Target::Rescan,
                crate::service_locale::text("Rescan startup applications"),
            ),
            (
                Target::RetryOrderSave,
                crate::service_locale::text("Retry saving startup row order"),
            ),
        ]
        .into_iter()
        .map(|(t, n)| (t, n.into()))
        .collect();
        targets.extend(self.view.rows.iter().enumerate().map(|(i, row)| {
            (
                Target::Row(i),
                crate::service_locale::format(
                    "Select {value}",
                    &[("value", &(row.name).to_string())],
                ),
            )
        }));
        targets.extend(
            self.permission_principals()
                .iter()
                .enumerate()
                .map(|(i, principal)| {
                    (
                        Target::PermissionRow(i),
                        crate::service_locale::format(
                            "Background permissions: {app}",
                            &[("app", principal.as_str())],
                        ),
                    )
                }),
        );
        if let Some(panel) = self.background_panel() {
            targets.extend(panel.controls.into_iter().map(|control| {
                (
                    Target::Background(control.target.action),
                    control.label.to_string(),
                )
            }));
        }
        targets
    }
    pub fn command_table(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        use seeddesk_app_drawing::icon::Common;
        use seeddesk_app_widgets::commands::{Command, Table};
        let mut table = Table::new(self.command_targets().into_iter().enumerate().map(
            |(i, (target, name))| {
                Command::new(i as u32, name, Common::Grip).enabled(self.enabled(target))
            },
        ));
        table.commands.extend(
            seeddesk_app_widgets::commands::ordering::commands(
                seeddesk_app_widgets::reorder::Axis::Vertical,
                (self.armed && self.selected_background.is_none()).then_some(self.selected),
                self.view.rows.len(),
                "startup app",
            )
            .commands,
        );
        table
    }
    pub fn run_table_command(&mut self, action: u32) -> bool {
        if !self.command_table().get(action).is_some_and(|c| c.enabled) {
            return false;
        }
        if let Some(movement) = seeddesk_app_widgets::commands::ordering::movement(
            action,
            seeddesk_app_widgets::reorder::Axis::Vertical,
            self.selected,
            self.view.rows.len(),
        ) {
            self.reorder_rows(movement);
            return true;
        }
        let Some((target, _)) = self.command_targets().get(action as usize).cloned() else {
            return false;
        };
        if let Target::Background(action) = target {
            self.pressed_background = self
                .background_control(action)
                .map(|control| control.target);
        }
        self.act(target);
        true
    }
}

impl App {
    pub fn permission_principals(
        &self,
    ) -> Vec<seeddesk_app_services::background_portal::RegisteredPrincipalId> {
        self.background
            .model
            .principals()
            .into_iter()
            .filter(|principal| {
                !self
                    .view
                    .rows
                    .iter()
                    .any(|row| row.managed_principal.as_ref() == Some(principal))
            })
            .collect()
    }
    pub fn background_panel(&self) -> Option<background::Panel> {
        let principal = self.selected_background.as_ref().or_else(|| {
            self.view
                .rows
                .get(self.selected)?
                .managed_principal
                .as_ref()
        })?;
        self.background.model.panel(principal)
    }
    pub fn background_control(&self, action: background::Action) -> Option<background::Control> {
        self.background_panel()?
            .controls
            .into_iter()
            .find(|control| control.target.action == action)
    }
    pub fn list_len(&self) -> usize {
        self.view.rows.len() + self.permission_principals().len()
    }
    pub fn selected_list_index(&self) -> usize {
        self.selected_background
            .as_ref()
            .and_then(|principal| {
                self.permission_principals()
                    .iter()
                    .position(|p| p == principal)
            })
            .map_or(self.selected, |i| self.view.rows.len() + i)
    }
    pub fn shown(&mut self, shown: bool) {
        if shown && !self.shown {
            self.background.refresh();
        }
        if !shown {
            self.cancel_pending();
        }
        self.shown = shown;
    }
    pub fn background_status(&self) -> &Status {
        if self.background_result.is_empty() {
            &self.background.message
        } else {
            &self.background_result
        }
    }
    pub fn cancel_pending(&mut self) {
        self.background.cancel_pending();
        self.pointer_left();
    }
}
impl Drop for App {
    fn drop(&mut self) {
        self.background.cancel_pending();
    }
}

#[cfg(test)]
impl App {
    pub(super) fn fixture() -> Self {
        tests::fixture()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::startup::order;
    use crate::test_support::keep_rendered;
    use seeddesk_settings_ui::test_support::{
        command_by_name, rect_centre, AppearanceGuard, Frame, PLAIN,
    };
    pub(super) fn fixture() -> App {
        App {
            text: Text::new().unwrap(),
            width: 960,
            height: 660,
            view: View {
                rows: vec![service::Row {
                    id: "test.desktop".into(),
                    name: "Test".into(),
                    eligible: true,
                    mode: "once".into(),
                    incarnation: Some("1234567890abcdef1234567890abcdef".into()),
                    ..Default::default()
                }],
                pages: 1,
                ..Default::default()
            },
            selected: 0,
            background: background::Background::default(),
            background_result: Status::new(),
            selected_background: None,
            pressed_background: None,
            shown: false,
            detail_scroll: ScrollView::new(),
            list_scroll: ScrollView::new(),
            list_split: list_split(),
            message: Status::new(),
            reorder: Default::default(),
            order: OrderLane::held(None),
            hover: None,
            pressed: None,
            stable: StableList::press_only(),
            confirm: None,
            armed: true,
            arm_at: Instant::now(),
            start_armed: true,
            start_at: Instant::now(),
            work: OwnedWorkSlot::default(),
            mutations: OwnedWorkSlot::default(),
            intents: Intents::default(),
            epoch: 0,
            asked_epoch: 0,
            scan: None,
            saved: None,
            expected: None,
            next_query: None,
            locale_refresh: false,
            test_requests: Some(Vec::new()),
            test_mutations: Some(Vec::new()),
        }
    }

    /// Complete the actual request channel admitted by this window. A fixture
    /// with no request first admits a real query through the same App path.
    #[track_caller]
    fn answered(app: &mut App, view: crate::pages::startup::service::View, asked: Asked) {
        if !app.work.is_busy() {
            app.send("query", asked);
        }
        let (_, sender) = pop_request(app);
        assert!(sender.send(Ok(Answer::View(view))).is_ok());
    }

    #[track_caller]
    fn pop_request(app: &mut App) -> HeldRequest {
        app.test_requests.as_mut().unwrap().remove(0)
    }

    #[track_caller]
    fn control_area(app: &App, target: Target) -> seeddesk_app_drawing::geom::Rect {
        layout::controls(app)
            .into_iter()
            .find(|control| control.target == target)
            .unwrap_or_else(|| panic!("{target:?} is reachable"))
            .area
    }

    #[track_caller]
    fn finish_receipt(
        app: &mut App,
        request: &Request,
        reference: service::SetRef,
        state: service::SetState,
        reply: std::sync::mpsc::SyncSender<intents::Reply>,
        at: Instant,
    ) -> service::SetCompletion {
        let mut answer = set_answer(request, app.view.clone(), state);
        answer.reference = reference;
        reply
            .send(intents::Reply::Read(Ok(Some(answer.clone()))))
            .unwrap();
        app.poll_at(at);
        answer
    }

    fn set_answer(
        request: &Request,
        view: View,
        state: service::SetState,
    ) -> service::SetCompletion {
        service::SetCompletion {
            reference: service::SetRef {
                session: "a".repeat(32),
                request: "b".repeat(32),
            },
            entry: request
                .entry
                .clone()
                .expect("the actual Set request names its entry"),
            mode: request.mode.clone().unwrap(),
            page: request.page,
            state,
            view: (state != service::SetState::Pending).then_some(view),
            error: matches!(
                state,
                service::SetState::Failed | service::SetState::Unconfirmed
            )
            .then(|| "The save was not confirmed.".into()),
        }
    }

    fn busy_view(app: &App) -> crate::pages::startup::service::View {
        crate::pages::startup::service::View {
            rows: app.view.rows.clone(),
            pages: 1,
            busy: true,
            ..Default::default()
        }
    }

    #[track_caller]
    fn held_mutation(app: &mut App) -> HeldMutation {
        let held = app.test_mutations.as_mut().unwrap();
        assert!(!held.is_empty(), "the choices' worker was given nothing");
        held.remove(0)
    }

    #[track_caller]
    fn admission(app: &mut App) -> (Request, std::sync::mpsc::SyncSender<intents::Reply>) {
        match held_mutation(app) {
            (intents::Job::Admit(request), reply) => (request, reply),
            _ => panic!("expected a choice to be sent"),
        }
    }

    #[track_caller]
    fn receipt_read(
        app: &mut App,
    ) -> (
        Request,
        service::SetRef,
        std::sync::mpsc::SyncSender<intents::Reply>,
    ) {
        match held_mutation(app) {
            (
                intents::Job::Read {
                    request, reference, ..
                },
                reply,
            ) => (request, reference, reply),
            _ => panic!("expected a receipt to be read"),
        }
    }

    #[track_caller]
    fn accept(
        app: &mut App,
        request: &Request,
        reply: &std::sync::mpsc::SyncSender<intents::Reply>,
        serial: char,
        now: Instant,
    ) {
        let mut receipt = set_answer(request, app.view.clone(), service::SetState::Pending);
        receipt.reference.request = serial.to_string().repeat(32);
        reply.send(intents::Reply::Admitted(Ok(receipt))).unwrap();
        app.poll_at(now);
    }

    fn two_rows() -> App {
        let mut app = fixture();
        let mut other = app.view.rows[0].clone();
        other.id = "other.desktop".into();
        other.name = "Other".into();
        other.incarnation = Some("abcdef1234567890abcdef1234567890".into());
        app.view.rows.push(other);
        app
    }

    #[track_caller]
    fn finish_order(app: &mut App, now: Instant) -> usize {
        let held = std::mem::take(app.order.held.as_mut().unwrap());
        let count = held.len();
        for (job, reply) in held {
            reply.send(Ok(job.run())).unwrap();
            app.poll_at(now);
        }
        count
    }

    fn order_file(
        scratch: &seeddesk_app_storage::test_support::Directory,
    ) -> Document<order::DisplayOrder> {
        Document::in_directory(&scratch.path, "order.json")
    }

    fn order_app(
        scratch: &seeddesk_app_storage::test_support::Directory,
    ) -> (App, Document<order::DisplayOrder>) {
        let stored = order_file(scratch);
        let mut app = two_rows();
        app.order = OrderLane::held(Some(stored.clone()));
        (app, stored)
    }

    #[test]
    fn startup_drag_keeps_selection_and_order_across_refresh() {
        let scratch = seeddesk_app_storage::test_support::Directory::new("startup-row-order");
        let (mut app, stored) = order_app(&scratch);
        let rows = layout::reorder_rows(&app);
        let (x, y) = rect_centre(rows[0]);
        app.press(x, y);
        app.release(
            f64::from(rows[1].centre_x()),
            f64::from(rows[1].bottom() - 2),
        );
        assert_eq!(app.view.rows[app.selected].id, "test.desktop");
        assert_eq!(app.selected, 1);
        assert_eq!(finish_order(&mut app, Instant::now()), 1);
        assert_eq!(stored.load().unwrap().unwrap().ids, app.order.ids);
        let mut refresh = app.view.clone();
        refresh.rows.reverse();
        app.accept_view(refresh);
        assert_eq!(app.view.rows[0].id, "other.desktop");
        assert_eq!(app.selected, 1);
    }

    #[test]
    fn the_row_order_is_read_off_the_window_thread_and_a_late_read_cannot_undo_a_reorder() {
        let scratch = seeddesk_app_storage::test_support::Directory::new("startup-order-read");
        let stored = order_file(&scratch);
        stored
            .save(&order::DisplayOrder {
                ids: vec!["other.desktop".into(), "test.desktop".into()],
            })
            .unwrap();
        let mut app = two_rows();
        app.order = OrderLane::held(Some(stored.clone()));
        app.order.load().unwrap();
        assert!(app.order.ids.is_empty(), "nothing was read on this thread");
        assert_eq!(app.view.rows[0].id, "test.desktop");
        let now = Instant::now();
        assert_eq!(finish_order(&mut app, now), 1);
        assert_eq!(app.view.rows[0].id, "other.desktop");
        assert_eq!(app.view.rows[app.selected].id, "test.desktop");
        assert_eq!(app.preclose(), crate::page::Preclose::Clean);

        // A read still under way when the person reorders is older than the
        // reorder: it is set aside, and the newer order is what gets written.
        let mut app = two_rows();
        app.order = OrderLane::held(Some(stored.clone()));
        app.order.load().unwrap();
        app.reorder_rows(seeddesk_app_widgets::reorder::Move { from: 0, to: 1 });
        let order = ["other.desktop", "test.desktop"];
        assert_eq!(app.order.ids, order);
        stored
            .save(&order::DisplayOrder {
                ids: vec!["test.desktop".into(), "other.desktop".into()],
            })
            .unwrap();
        assert!(matches!(app.preclose(), crate::page::Preclose::Saving(_)));
        assert_eq!(finish_order(&mut app, now), 1, "the read");
        assert_eq!(
            app.order.ids, order,
            "the late read did not undo the reorder"
        );
        assert_eq!(app.view.rows[0].id, "other.desktop");
        assert_eq!(finish_order(&mut app, now), 1, "then one write");
        assert_eq!(stored.load().unwrap().unwrap().ids, order);
        assert_eq!(app.preclose(), crate::page::Preclose::Clean);
    }

    #[test]
    fn a_burst_of_reorders_writes_the_first_and_then_only_the_newest_order() {
        let scratch = seeddesk_app_storage::test_support::Directory::new("startup-order-burst");
        let (mut app, stored) = order_app(&scratch);
        let mut third = app.view.rows[0].clone();
        third.id = "third.desktop".into();
        app.view.rows.push(third);
        let now = Instant::now();
        app.reorder_rows(seeddesk_app_widgets::reorder::Move { from: 0, to: 1 });
        let first = app.order.ids.clone();
        app.reorder_rows(seeddesk_app_widgets::reorder::Move { from: 2, to: 0 });
        app.reorder_rows(seeddesk_app_widgets::reorder::Move { from: 1, to: 2 });
        let newest = app.order.ids.clone();
        assert_ne!(first, newest);
        let held = app.order.held.as_ref().unwrap();
        assert_eq!(held.len(), 1, "one write at a time");
        // The first write finishes: it is not the order on show, so the page
        // is still saving, and only the newest order is written next.
        let (job, reply) = app.order.held.as_mut().unwrap().remove(0);
        reply.send(Ok(job.run())).unwrap();
        app.poll_at(now);
        assert_eq!(stored.load().unwrap().unwrap().ids, first);
        assert!(matches!(app.preclose(), crate::page::Preclose::Saving(_)));
        let held = app.order.held.as_ref().unwrap();
        assert_eq!(held.len(), 1);
        assert!(matches!(&held[0].0, order::Job::Save(_, ids) if *ids == newest));
        assert_eq!(finish_order(&mut app, now), 1);
        assert_eq!(stored.load().unwrap().unwrap().ids, newest);
        assert_eq!(app.preclose(), crate::page::Preclose::Clean);
        assert!(app.order.held.as_ref().unwrap().is_empty());
        app.poll_at(now + Duration::from_secs(60));
        assert!(
            app.order.held.as_ref().unwrap().is_empty(),
            "nothing more to write"
        );
    }

    #[test]
    fn a_busy_writer_is_tried_again_on_its_deadline_and_never_on_input() {
        let scratch = seeddesk_app_storage::test_support::Directory::new("startup-order-retry");
        let (mut app, stored) = order_app(&scratch);
        let now = Instant::now();
        let lock = stored.try_write_lock().unwrap().unwrap();
        app.reorder_rows(seeddesk_app_widgets::reorder::Move { from: 0, to: 1 });
        assert_eq!(finish_order(&mut app, now), 1);
        assert!(app
            .order_failure_words()
            .unwrap()
            .text
            .contains("Another window is saving the startup row order."));
        assert!(matches!(app.preclose(), crate::page::Preclose::Saving(_)));
        let retry_at = app.next_deadline().expect("a retry is scheduled");
        assert!(retry_at > now);
        app.key(Key::Down, PLAIN, None);
        app.press(1.0, 1.0);
        app.release(1.0, 1.0);
        app.accept_view(app.view.clone());
        app.poll_at(now);
        assert!(app.order.held.as_ref().unwrap().is_empty());
        drop(lock);
        app.poll_at(retry_at);
        assert_eq!(finish_order(&mut app, retry_at), 1);
        assert!(app.order_failure_words().is_none());
        assert_eq!(stored.load().unwrap().unwrap().ids, app.order.ids);
        assert_eq!(app.preclose(), crate::page::Preclose::Clean);
    }

    #[test]
    fn a_failed_order_save_survives_views_and_retry_saves_the_latest_order() {
        let scratch = seeddesk_app_storage::test_support::Directory::new("startup-order-failure");
        let blocked = scratch.path.join("blocked");
        seeddesk_atomic_file::write(&blocked, b"a file cannot contain the document").unwrap();
        let mut app = two_rows();
        app.order = OrderLane::held(Some(Document::at(blocked.join("order.json"))));
        let retry = layout::retry_area(&app);
        assert!(!app.enabled(Target::RetryOrderSave));
        let now = Instant::now();
        app.reorder_rows(seeddesk_app_widgets::reorder::Move { from: 0, to: 1 });
        assert!(
            !app.enabled(Target::RetryOrderSave),
            "Retry waits while its write is under way"
        );
        assert_eq!(finish_order(&mut app, now), 1);
        assert!(app.order.failure().is_some());
        assert_eq!(app.selected, 1, "the order on show stays");
        assert!(matches!(app.preclose(), crate::page::Preclose::Unsaved(_)));
        for busy in [false, true] {
            let mut view = app.view.clone();
            view.busy = busy;
            view.notice = None;
            app.accept_view(view);
            assert!(app.order.failure().is_some());
            assert!(app.enabled(Target::RetryOrderSave));
            assert_eq!(layout::retry_area(&app), retry);
        }
        app.poll_at(now + Duration::from_secs(60));
        assert!(
            app.order.held.as_ref().unwrap().is_empty(),
            "a failed write is not repeated by itself"
        );
        let mut view = app.view.clone();
        view.notice = Some("Desktop refused this startup choice.".into());
        app.accept_view(view);
        let line = crate::pages::startup::paint::status(&app, layout::status_bar(&app));
        assert!(app
            .order_failure_words()
            .unwrap()
            .text
            .contains("Press Retry."));
        assert!(app.message.text().contains("Desktop refused"));
        assert_eq!(
            line.kept,
            crate::pages::startup::paint::status(&fixture(), layout::status_bar(&fixture())).kept
        );
        std::fs::remove_file(&blocked).unwrap();
        let table = app.command_table();
        let retry_command = command_by_name(&table, "Retry saving startup row order").action;
        assert!(app.run_table_command(retry_command));
        assert_eq!(finish_order(&mut app, now), 1);
        assert!(app.order.failure().is_none());
        assert_eq!(
            Document::<order::DisplayOrder>::at(blocked.join("order.json"))
                .load_or_default()
                .unwrap()
                .ids,
            app.order.ids
        );
        assert!(app.message.text().contains("Desktop refused"));
        assert_eq!(app.preclose(), crate::page::Preclose::Clean);
    }

    #[test]
    fn the_first_click_on_this_window_acts_although_it_is_what_focuses_it() {
        // Clicking an unfocused window sends the press first, then a same-size `Activated`
        // configure before release; that configure must not cancel the held press.
        let mut app = fixture();
        app.view.rows.push(service::Row {
            id: "second.desktop".into(),
            name: "Second".into(),
            eligible: true,
            mode: "once".into(),
            ..Default::default()
        });
        let (width, height) = (app.width, app.height);
        let area = control_area(&app, Target::Row(1));
        let (x, y) = (f64::from(area.x + 4), f64::from(area.y + 4));
        app.pointer_moved(x, y);
        app.press(x, y);
        app.resized(width, height);
        assert_eq!(
            app.pressed,
            Some(Target::Row(1)),
            "being activated by this very press took it away"
        );
        app.release(x, y);
        assert_eq!(
            app.selected, 1,
            "the first click on this window did nothing"
        );
        // A configure that really does move the controls still takes it.
        app.pointer_moved(x, y);
        app.press(x, y);
        app.resized(width, height - 120);
        assert_eq!(app.pressed, None);
    }

    #[test]
    fn larger_typography_keeps_rows_and_actions_reachable() {
        use seeddesk_ui::appearance::{self, InterfaceFont, Snapshot, TextSize};
        let _restore = AppearanceGuard::reset_to_default();
        for size in TextSize::CHECKED {
            for face in InterfaceFont::ALL {
                let mut snapshot = Snapshot::default();
                snapshot.preferences.text_size = size;
                snapshot.preferences.interface_font = face;
                appearance::adopt(snapshot);
                let mut app = fixture();
                app.resized(850, 660);
                app.view.rows = (0..12)
                    .map(|i| service::Row {
                        id: format!("{i}.desktop"),
                        name: format!("Long startup application filename {i}"),
                        eligible: true,
                        ..Default::default()
                    })
                    .collect();
                for i in 0..12 {
                    app.selected = i;
                    app.reveal_selected();
                    assert!(layout::controls(&app)
                        .iter()
                        .any(|c| c.target == Target::Row(i)));
                }
                let mut seen = Vec::new();
                loop {
                    let controls = layout::controls(&app);
                    for (i, c) in controls.iter().enumerate() {
                        assert!(
                            c.visible.x >= 0
                                && c.visible.y >= 0
                                && c.visible.right() <= app.width
                                && c.visible.bottom() <= app.height
                        );
                        assert!(c.visible.height > 0);
                        assert!(
                            matches!(c.target, Target::Scrollbar(_) | Target::RetryOrderSave)
                                || c.area.height >= seeddesk_app_widgets::theme::button_height(),
                            "every control grows with the text"
                        );
                        if c.visible == c.area {
                            seen.push(c.target);
                        }
                        let (x, y) = rect_centre(c.visible);
                        app.pointer_moved(x, y);
                        assert_eq!(app.hover, Some(c.target));
                        for other in controls.iter().skip(i + 1) {
                            assert!(
                                c.visible.right() <= other.visible.x
                                    || other.visible.right() <= c.visible.x
                                    || c.visible.bottom() <= other.visible.y
                                    || other.visible.bottom() <= c.visible.y
                            );
                        }
                    }
                    let details = layout::detail_viewport(&app);
                    let (left, top) = (f64::from(details.x + 1), f64::from(details.y + 1));
                    if !app.scroll_at(left, top, Wheel::pixels(36.0)) {
                        break;
                    }
                }
                for target in [
                    Target::Once,
                    Target::Separate,
                    Target::Disabled,
                    Target::Start,
                    Target::Refresh,
                    Target::Rescan,
                ] {
                    assert!(
                        seen.contains(&target),
                        "{target:?} unreachable at {size:?}/{face:?}"
                    );
                }
            }
        }
    }
    fn long_list() -> App {
        let mut app = fixture();
        let row = app.view.rows[0].clone();
        app.view.rows = (0..40)
            .map(|i| service::Row {
                id: format!("{i}.desktop"),
                name: format!("Program {i}"),
                ..row.clone()
            })
            .collect();
        app
    }

    #[test]
    fn wheel_and_page_keys_scroll_the_overview_without_selecting_or_requesting() {
        let mut app = long_list();
        app.confirm = app.selected_entry();
        let viewport = layout::list_viewport(&app);
        let (x, y) = (f64::from(viewport.x + 5), f64::from(viewport.y + 5));
        assert!(app.scroll_at(x, y, Wheel::pixels(37.5)));
        assert_eq!(app.list_scroll.offset(), 37, "in whole pixels");
        assert_eq!(app.selected, 0);
        assert!(app.confirm.is_some());
        let first = layout::controls(&app)
            .into_iter()
            .find(|c| matches!(c.target, Target::Row(_)))
            .unwrap();
        assert_eq!(first.target, Target::Row(1));
        assert_eq!(first.visible.y, viewport.y);
        app.pointer_moved(x, y);
        assert_eq!(app.hover, Some(Target::Row(1)));
        app.accept_view(app.view.clone());
        assert_eq!(
            app.list_scroll.offset(),
            37,
            "a status update must not snap back to selection"
        );
        app.key(Key::PageDown, PLAIN, None);
        assert!(app.list_scroll.offset() > 37);
        assert_eq!(app.selected, 0);
        assert!(app.test_requests.as_ref().unwrap().is_empty());
        app.scroll_at(x, y, Wheel::pixels(f64::MAX));
        assert_eq!(
            app.list_scroll.offset(),
            layout::extent(&app, ScrollPane::List).furthest()
        );
        assert!(!app.scroll_at(x, y, Wheel::pixels(1.0)));
        assert!(layout::controls(&app)
            .iter()
            .any(|c| c.target == Target::Row(39)));
        assert!(
            !app.scroll_at(x, 5.0, Wheel::pixels(-50.0)),
            "the heading does not scroll the list"
        );
        app.key(Key::Down, PLAIN, None);
        assert_eq!(app.selected, 1);
        assert!(app.confirm.is_none());
        assert!(layout::controls(&app)
            .iter()
            .any(|c| c.target == Target::Row(1)));
    }

    #[test]
    fn dragging_and_clicking_the_scrollbar_reaches_the_last_entry_and_its_settings() {
        let mut app = long_list();
        let bar = layout::scrollbar(&app, ScrollPane::List).unwrap();
        let (x, y) = (f64::from(bar.thumb.x + 1), f64::from(bar.thumb.y + 3));
        app.press(x, y);
        assert_eq!(
            app.list_scroll.offset(),
            0,
            "grabbing the thumb must not jump"
        );
        app.pointer_moved(x, f64::from(bar.track.bottom()));
        app.release(x, f64::from(bar.track.bottom()));
        assert!(!app.list_scroll.held());
        assert_eq!(app.selected, 0);
        assert_eq!(
            app.list_scroll.offset(),
            layout::extent(&app, ScrollPane::List).furthest()
        );
        let last = layout::controls(&app)
            .into_iter()
            .find(|c| c.target == Target::Row(39))
            .unwrap()
            .visible;
        let (x, y) = (f64::from(last.x + 5), f64::from(last.y + 5));
        app.press(x, y);
        app.release(x, y);
        assert_eq!(app.selected, 39);
        app.act(Target::Disabled);
        let (request, _) = admission(&mut app);
        assert_eq!(request.id, "39.desktop");
        assert_eq!(request.entry.unwrap().id, "39.desktop");
        assert_eq!(request.page, 0);
        app.press(f64::from(bar.track.x + 1), f64::from(bar.track.y));
        app.release(f64::from(bar.track.x + 1), f64::from(bar.track.y));
        assert_eq!(app.list_scroll.offset(), 0);
        assert_eq!(app.selected, 39);
        app.resized(app.width, 2000);
        assert!(layout::scrollbar(&app, ScrollPane::List).is_none());
        assert_eq!(app.list_scroll.offset(), 0);
    }

    #[track_caller]
    fn click(app: &mut App, target: Target) {
        let area = control_area(app, target);
        let (x, y) = (f64::from(area.x + 4), f64::from(area.y + 4));
        app.press(x, y);
        app.release(x, y);
    }

    fn painted(app: &App) -> Frame {
        keep_rendered(app.width, app.height, 1, |canvas| {
            crate::pages::startup::paint::frame(canvas, app);
        })
    }

    #[test]
    fn the_desktop_tool_check_box_marks_exactly_the_entry_shown() {
        let mut app = fixture();
        assert!(app.enabled(Target::DesktopTool) && !app.desktop_tool());
        click(&mut app, Target::DesktopTool);
        assert_eq!(app.test_requests.as_ref().unwrap().len(), 1);
        let (request, send) = pop_request(&mut app);
        assert_eq!(request.operation, "tools");
        assert_eq!(request.desktop_tool, Some(true));
        assert_eq!(
            request.entry,
            Some(service::EntryRef {
                id: "test.desktop".into(),
                incarnation: "1234567890abcdef1234567890abcdef".into(),
            })
        );
        assert!(request.mode.is_none());
        assert!(
            !app.enabled(Target::DesktopTool),
            "the box took a second press while the desktop decided the first"
        );
        let mut view = app.view.clone();
        view.rows[0].desktop_tool = true;
        send.send(Ok(Answer::View(view))).unwrap();
        app.poll();
        assert!(app.desktop_tool() && app.enabled(Target::DesktopTool));
        let inventory = crate::pages::startup::inspect::inventory(&app, 256);
        let node = inventory
            .nodes
            .iter()
            .find(|node| node.role == "checkbox")
            .expect("the inventory names the check box");
        assert_eq!(node.interaction.checked, Some(true));

        click(&mut app, Target::DesktopTool);
        let (request, _) = pop_request(&mut app);
        assert_eq!(request.desktop_tool, Some(false));
    }

    #[test]
    fn the_startup_modes_are_one_radio_group_with_the_entrys_own_mode_chosen() {
        use seeddesk_app_widgets::choice::{self, RadioStyle};
        let mut app = fixture();
        let style = RadioStyle::standard();
        let ring = |app: &App, target: Target| choice::ring_in(control_area(app, target), &style);
        let (once, separate) = (ring(&app, Target::Once), ring(&app, Target::Separate));

        let frame = painted(&app);
        assert_eq!(
            frame.pixel(once.centre_x(), once.centre_y()),
            style.dot,
            "the entry's own mode has the dot"
        );
        assert_eq!(frame.pixel(once.centre_x(), once.y), style.chosen_ring);
        assert_eq!(
            frame.pixel(separate.centre_x(), separate.centre_y()),
            style.face
        );
        assert_eq!(frame.pixel(separate.centre_x(), separate.y), style.ring);

        let inventory = crate::pages::startup::inspect::inventory(&app, 128);
        for (label, chosen) in [
            ("Start once across my desktops", true),
            ("Start separately in SeedDesk", false),
            ("Disabled in SeedDesk", false),
        ] {
            let node = inventory
                .nodes
                .iter()
                .find(|node| node.label == label)
                .unwrap_or_else(|| panic!("{label:?} is reported"));
            assert_eq!(node.role, choice::ROLE, "{label}");
            assert_eq!(node.interaction.checked, Some(chosen), "{label}");
            assert_eq!(node.interaction.selected, None, "{label}");
            assert!(
                node.interaction.interactive
                    && node.interaction.enabled
                    && node.interaction.supports_press,
                "{label}"
            );
        }

        click(&mut app, Target::Separate);
        let (request, _) = admission(&mut app);
        assert_eq!(request.operation, "set");
        assert_eq!(request.mode.as_deref(), Some("separate"));
        app.pointer_left();
        assert!(app.enabled(Target::Once) && app.enabled(Target::Disabled));
        let frame = painted(&app);
        assert_eq!(
            frame.pixel(separate.centre_x(), separate.centre_y()),
            style.dot,
            "the answer asked for has the dot while it is saved"
        );
        assert_eq!(frame.pixel(once.centre_x(), once.centre_y()), style.face);
        assert_eq!(frame.pixel(once.centre_x(), once.y), style.ring);
        assert_eq!(
            app.choice_note(),
            Some(("Saving this choice…".to_owned(), false))
        );
        let inventory = crate::pages::startup::inspect::inventory(&app, 128);
        assert!(inventory
            .nodes
            .iter()
            .any(|node| node.role == "status" && node.label == "Saving this choice…"));
    }

    #[test]
    fn manual_start_requires_the_second_explicit_press() {
        let mut app = fixture();
        let captured = app.selected_entry().unwrap();
        click(&mut app, Target::Start);
        assert!(app.confirm.is_some());
        assert!(!app.mutations.is_busy());
        assert!(app.test_mutations.as_ref().unwrap().is_empty());
        app.key(Key::Enter, PLAIN, None);
        assert!(
            !app.mutations.is_busy(),
            "Enter must not accidentally confirm an extra instance"
        );
        app.key(Key::Escape, PLAIN, None);
        assert!(app.confirm.is_none());
        assert!(app.test_mutations.as_ref().unwrap().is_empty());

        // Fast-forward Start's settle deadline without sleeping; only the second physical press
        // sends a start.
        app.start_at = Instant::now();
        app.poll();
        click(&mut app, Target::Start);
        assert!(app.confirm.is_some());
        assert!(app.enabled(Target::Row(0)), "only Start settles");
        assert!(!app.enabled(Target::Start));
        assert!(app.test_mutations.as_ref().unwrap().is_empty());
        app.start_at = Instant::now();
        app.poll();
        click(&mut app, Target::Start);
        assert!(app.confirm.is_none());
        let held = app.test_mutations.as_ref().unwrap();
        assert_eq!(held.len(), 1);
        let intents::Job::Launch(request) = &held[0].0 else {
            panic!("a start was sent");
        };
        assert_eq!(request.entry.as_ref(), Some(&captured));
        assert_eq!(request.operation, "start");
        assert_eq!(request.id, "test.desktop");
        click(&mut app, Target::Start);
        app.start_at = Instant::now();
        app.poll();
        click(&mut app, Target::Start);
        assert_eq!(
            app.test_mutations.as_ref().unwrap().len(),
            1,
            "a pending start must not submit another request"
        );
    }

    #[test]
    fn replacing_an_entry_between_start_confirmation_presses_revokes_the_confirmation() {
        let mut app = fixture();
        click(&mut app, Target::Start);
        let first = app.confirm.clone().unwrap();
        let mut replacement = app.view.clone();
        replacement.rows[0].incarnation = Some("b".repeat(32));
        app.offer_view(replacement);
        assert!(app.confirm.is_none());
        app.poll_at(Instant::now() + SETTLE);
        click(&mut app, Target::Start);
        assert_ne!(app.confirm.as_ref(), Some(&first));
        assert!(
            app.test_mutations.as_ref().unwrap().is_empty(),
            "the replacement needs its own confirmation"
        );
        let mut unknown = app.view.clone();
        unknown.rows[0].incarnation = None;
        app.offer_view(unknown);
        app.poll_at(Instant::now() + SETTLE);
        assert!(!app.enabled(Target::Start));
    }

    #[test]
    fn selecting_reported_outcomes_and_start_failures_uses_the_real_app_route() {
        let mut app = fixture();
        let statuses = [
            "Startup command failed (exit 1).",
            "Startup command finished successfully.",
            "Already running with the same executable and arguments.",
            "Already running: its D-Bus service is owned.",
            "Started. This entry is not restarted when it exits.",
        ];
        let rows = statuses
            .iter()
            .enumerate()
            .map(|(index, status)| service::Row {
                id: format!("entry-{index}.desktop"),
                name: format!("Entry {index}"),
                status: (*status).into(),
                eligible: true,
                mode: "once".into(),
                incarnation: Some("1234567890abcdef1234567890abcdef".into()),
                ..Default::default()
            })
            .collect();
        answered(
            &mut app,
            View {
                rows,
                pages: 1,
                ..Default::default()
            },
            Asked::Press,
        );
        app.poll();
        app.arm_at = Instant::now();
        app.poll();
        for (index, status) in statuses.iter().enumerate() {
            click(&mut app, Target::Row(index));
            assert_eq!(app.selected, index);
            assert!(
                crate::pages::startup::inspect::inventory(&app, 128)
                    .nodes
                    .iter()
                    .any(|node| node.role == "status" && node.label.contains(status)),
                "the selected entry did not publish its outcome {status:?}"
            );
        }
        click(&mut app, Target::Start);
        app.start_at = Instant::now();
        app.poll();
        click(&mut app, Target::Start);
        let (intents::Job::Launch(request), reply) = held_mutation(&mut app) else {
            panic!("a start was sent");
        };
        assert_eq!(request.operation, "start");
        assert_eq!(request.id, "entry-4.desktop");
        reply
            .send(intents::Reply::Launched(Err(
                "Startup failed. Check the command and working directory.".into(),
            )))
            .unwrap();
        app.poll();
        assert!(app.message.text().contains("Startup failed"));
        assert!(app.message.is_trouble(), "a failed start is said as one");
        assert!(!app.mutations.is_busy());
        assert!(
            app.test_mutations.as_ref().unwrap().is_empty(),
            "failure must not silently retry the launch"
        );
    }
    #[test]
    fn a_question_scheduled_for_later_does_not_keep_the_window_disarmed() {
        // Polling a busy entry schedules `next_query` 500 ms ahead; waiting for scheduled polls to
        // finish before arming would leave the window permanently disarmed while the entry stays
        // busy.
        let mut app = fixture();
        app.armed = false;
        app.arm_at = Instant::now();
        app.next_query = Some(Instant::now() + Duration::from_millis(500));
        app.poll();
        assert!(
            app.armed,
            "a question this window has not asked yet left every control dead"
        );
        assert!(app.enabled(Target::Start));
    }

    #[test]
    fn an_answer_this_window_asked_for_itself_does_not_disarm_it() {
        // Disarming guards against pressing a control that changed meaning; a background `Poll`
        // without a press must not disarm the window.
        let mut app = fixture();
        let busy = busy_view(&app);
        answered(&mut app, busy, Asked::Poll);
        app.poll();
        assert!(
            app.armed,
            "looking at a busy entry disabled every control in the window"
        );
        assert!(app.enabled(Target::Start));
        assert!(app.next_query.is_some(), "and the entry is still watched");
    }

    #[test]
    fn a_busy_entry_stays_pressable_however_long_it_is_watched() {
        // An entry with an owned D-Bus name stays busy indefinitely and must not leave the window
        // disabled for its duration.
        let mut app = fixture();
        app.act(Target::Separate);
        assert!(app.armed, "a choice being saved disables nothing else");
        let busy = busy_view(&app);
        answered(&mut app, busy, Asked::Press);
        app.poll();
        assert!(app.next_query.is_some(), "a busy entry is watched");
        app.arm_at = Instant::now();
        for round in 0..8 {
            app.next_query = Some(Instant::now());
            app.poll();
            let busy = busy_view(&app);
            answered(&mut app, busy, Asked::Poll);
            app.poll();
            assert!(
                app.armed && app.enabled(Target::Start),
                "round {round}: watching a busy entry made the window unpressable"
            );
        }
        app.act(Target::Start);
        assert!(
            app.confirm.is_some(),
            "and a press still reaches the window"
        );
    }

    #[test]
    fn new_or_pending_controls_are_visibly_disabled_and_cannot_launch() {
        let mut app = fixture();
        app.armed = false;
        app.arm_at = Instant::now() + Duration::from_secs(1);
        app.act(Target::Start);
        assert!(app.confirm.is_none());
        assert_eq!(app.button_state(Target::Start), ButtonState::Disabled);
        assert!(!app.enabled(Target::Separate));
        let area = control_area(&app, Target::Start);
        let answer = crate::pages::startup::inspect::payload(
            &app,
            f64::from(area.x + 1),
            f64::from(area.y + 1),
        )
        .unwrap();
        assert!(!answer.nodes.last().unwrap().interactive);
        let inventory = crate::pages::startup::inspect::inventory(&app, 128);
        assert!(inventory.nodes_complete);
        // The divider between the list and the details launches nothing, so
        // it stays in reach while everything that could is out of it.
        let (dividers, controls): (Vec<_>, Vec<_>) = inventory
            .nodes
            .iter()
            .partition(|node| node.role == seeddesk_app_widgets::split_pane::ROLE);
        assert_eq!(dividers.len(), 1);
        assert!(dividers[0].interaction.enabled);
        assert!(controls
            .iter()
            .all(|node| !node.interaction.enabled && !node.interaction.supports_press));
    }
    #[test]
    fn ineligible_entries_keep_their_launch_control_inert() {
        let mut app = fixture();
        app.view.rows[0].eligible = false;
        assert!(!app.enabled(Target::Start));
        assert!(app.enabled(Target::Disabled));
        let inventory = crate::pages::startup::inspect::inventory(&app, 128);
        assert!(inventory.nodes.iter().all(|node| {
            !node.interaction.supports_press
                || (node.interaction.interactive && node.interaction.enabled)
        }));
        assert!(inventory
            .nodes
            .iter()
            .any(|node| node.interaction.supports_press));
    }
    fn scan_answer(view: View, state: service::ScanState) -> service::ScanCompletion {
        service::ScanCompletion {
            reference: service::ScanRef {
                scope: "1234567890abcdef1234567890abcdef".into(),
                serial: 19,
            },
            kind: service::ScanKind::Catalog,
            page: view.page,
            state,
            view: Some(view),
            error: (state == service::ScanState::Failed).then(|| "Inspection failed.".into()),
        }
    }

    #[test]
    fn a_real_click_replaces_a_held_read_without_accepting_its_late_reply() {
        let mut app = fixture();
        app.armed = false;
        app.arm_at = Instant::now();
        app.send("query", Asked::Poll);
        let (_, old) = pop_request(&mut app);
        app.poll();
        assert!(
            app.armed,
            "a held read must not postpone foreground readiness"
        );
        click(&mut app, Target::Refresh);
        assert!(
            !app.enabled(Target::Refresh),
            "only the read under way is busy"
        );
        assert!(app.enabled(Target::Row(0)) && app.enabled(Target::Separate));
        assert!(!app.work.is_observation());
        assert_eq!(app.test_requests.as_ref().unwrap().len(), 1);
        let (request, send) = pop_request(&mut app);
        assert_eq!(request.operation, "refresh");
        assert!(old.send(Ok(Answer::View(busy_view(&app)))).is_err());
        let before = app.view.clone();
        let mut view = before.clone();
        view.rows[0].status = "Accepted owned scan".into();
        let answer = scan_answer(view.clone(), service::ScanState::Succeeded);
        send.send(Ok(Answer::Scan(answer.clone()))).unwrap();
        assert_eq!(
            app.view, before,
            "delivery alone does not install the model"
        );
        assert_eq!(
            app.work.foreground_work().unwrap().state,
            seeddesk_app_ui::inventory::WorkState::Pending
        );
        assert!(app.scan.is_none());
        app.poll();
        assert_eq!(app.view, view);
        assert_eq!(app.scan, Some(answer));
        assert_eq!(
            app.work.foreground_work().unwrap().state,
            seeddesk_app_ui::inventory::WorkState::Succeeded
        );
        assert!(!app.work.is_busy());
        assert!(app.test_requests.as_ref().unwrap().is_empty());
    }

    #[test]
    fn a_failed_scan_installs_partial_rows_and_never_publishes_success() {
        let mut app = fixture();
        app.act(Target::Rescan);
        let (_, send) = pop_request(&mut app);
        let mut view = app.view.clone();
        view.rows[0].name = "Partial catalog".into();
        view.busy = true;
        let scan = scan_answer(view.clone(), service::ScanState::Failed);
        send.send(Ok(Answer::Scan(scan.clone()))).unwrap();
        app.poll();
        assert_eq!(app.view, view);
        assert_eq!(app.scan, Some(scan));
        assert_eq!(app.message.text(), "Inspection failed.");
        assert!(app.message.is_trouble());
        assert!(app.next_query.is_none());
        assert_eq!(
            app.work.foreground_work().unwrap().state,
            seeddesk_app_ui::inventory::WorkState::Failed
        );
    }

    #[test]
    fn disconnected_or_pending_answers_cannot_become_an_accepted_scan() {
        for pending_answer in [false, true] {
            let mut app = fixture();
            let before = app.view.clone();
            app.act(Target::Refresh);
            let (_, send) = pop_request(&mut app);
            if pending_answer {
                let mut scan = scan_answer(before.clone(), service::ScanState::Pending);
                scan.view = None;
                send.send(Ok(Answer::Scan(scan))).unwrap();
            }
            drop(send);
            app.poll();
            assert_eq!(app.view, before);
            assert!(app.scan.is_none());
            assert!(app.next_query.is_none());
            assert_eq!(
                app.work.foreground_work().unwrap().state,
                seeddesk_app_ui::inventory::WorkState::Failed
            );
        }
    }

    #[test]
    fn owned_save_stays_pending_until_the_app_accepts_its_exact_completed_model() {
        let mut app = fixture();
        let now = Instant::now();
        click(&mut app, Target::Separate);
        let (request, reply) = admission(&mut app);
        assert_eq!(
            request.entry.as_ref().unwrap().incarnation,
            app.view.rows[0].incarnation.as_ref().unwrap().as_str()
        );
        accept(&mut app, &request, &reply, 'b', now);
        assert!(
            app.test_mutations.as_ref().unwrap().is_empty(),
            "not yet due"
        );
        let due = app.next_deadline().expect("the receipt is read again");
        assert_eq!(due, now + service::FOLLOW_INTERVAL);
        app.poll_at(due);
        let (read, reference, reply) = receipt_read(&mut app);
        assert_eq!(reference.request, "b".repeat(32));
        assert_eq!(read.mode.as_deref(), Some("separate"));
        let before = app.view.clone();
        let mut view = before.clone();
        view.rows[0].mode = "separate".into();
        let mut answer = set_answer(&request, view.clone(), service::SetState::Succeeded);
        answer.reference = reference;
        reply
            .send(intents::Reply::Read(Ok(Some(answer.clone()))))
            .unwrap();
        assert_eq!(
            app.view, before,
            "delivery alone does not install the model"
        );
        assert!(app.saved.is_none());
        app.poll_at(due);
        assert_eq!(app.view, view);
        assert_eq!(app.saved, Some(answer));
        assert_eq!(app.choice_note(), None);
        assert_eq!(app.preclose(), crate::page::Preclose::Clean);
        assert!(app.test_mutations.as_ref().unwrap().is_empty());
    }

    #[test]
    fn refused_failed_and_unconfirmed_saves_stay_with_their_entry_and_the_close_question() {
        for state in [
            None,
            Some(service::SetState::Failed),
            Some(service::SetState::Unconfirmed),
        ] {
            let mut app = fixture();
            let now = Instant::now();
            app.act(Target::Disabled);
            let (request, reply) = admission(&mut app);
            assert!(matches!(app.preclose(), crate::page::Preclose::Saving(_)));
            match state {
                None => {
                    reply
                        .send(intents::Reply::Admitted(Err(
                            "The desktop did not accept the requested startup choice.".into(),
                        )))
                        .unwrap();
                    app.poll_at(now);
                }
                Some(state) => {
                    accept(&mut app, &request, &reply, 'b', now);
                    let at = now + service::FOLLOW_INTERVAL;
                    app.poll_at(at);
                    let (_, reference, reply) = receipt_read(&mut app);
                    finish_receipt(&mut app, &request, reference, state, reply, at);
                }
            }
            assert!(app.message.is_trouble());
            let (note, trouble) = app.choice_note().expect("the entry says what happened");
            assert!(trouble);
            assert!(note.contains("not"), "{note}");
            assert!(
                app.chosen(Target::Once),
                "the desktop's own mode shows again"
            );
            assert!(matches!(app.preclose(), crate::page::Preclose::Unsaved(_)));
            // A known failure can be admitted again. Uncertainty can only
            // follow the old receipt, or stay disclosed if none was received.
            app.save_before_close();
            match state {
                Some(service::SetState::Failed) => {
                    let (again, _) = admission(&mut app);
                    assert_eq!(again.mode.as_deref(), Some("disabled"));
                }
                Some(service::SetState::Unconfirmed) => {
                    let (again, reference, _) = receipt_read(&mut app);
                    assert_eq!(again.mode.as_deref(), Some("disabled"));
                    assert_eq!(reference.request, "b".repeat(32));
                }
                None => assert!(app.test_mutations.as_ref().unwrap().is_empty()),
                _ => unreachable!(),
            }
            app.discard_before_close();
            assert_eq!(
                matches!(app.preclose(), crate::page::Preclose::Saving(_)),
                state.is_some(),
                "what was already sent is still read to its end"
            );
        }
    }

    #[test]
    fn a_slow_save_holds_only_its_own_entry_and_later_choices_wait_in_order() {
        let mut app = long_list();
        for row in &mut app.view.rows {
            row.incarnation = Some(format!("{:0>32}", row.id.len() + 1));
        }
        app.view.rows[1].incarnation = Some("abcdef1234567890abcdef1234567890".into());
        let now = Instant::now();
        click(&mut app, Target::Separate);
        let (first, first_reply) = admission(&mut app);
        assert_eq!(first.id, "0.desktop");
        click(&mut app, Target::Row(1));
        assert_eq!(app.selected, 1);
        let list = layout::list_viewport(&app);
        assert!(app.scroll_at(
            f64::from(list.x + 5),
            f64::from(list.y + 5),
            Wheel::pixels(36.0)
        ));
        app.key(Key::Up, PLAIN, None);
        app.key(Key::Down, PLAIN, None);
        assert_eq!(app.selected, 1);
        assert!(app.enabled(Target::Disabled) && app.enabled(Target::Rescan));
        click(&mut app, Target::Disabled);
        assert!(app.chosen(Target::Disabled), "the new choice shows at once");
        assert_eq!(
            app.choice_note(),
            Some(("Saving this choice…".to_owned(), false))
        );
        app.key(Key::Up, PLAIN, None);
        assert_eq!(app.selected, 0);
        assert!(app.chosen(Target::Separate));
        click(&mut app, Target::Disabled);
        click(&mut app, Target::Once);
        assert!(app.chosen(Target::Once));
        click(&mut app, Target::Rescan);
        let (scan, _) = pop_request(&mut app);
        assert_eq!(scan.operation, "rescan");
        assert!(!app.enabled(Target::Rescan), "the rescan owns its button");
        assert!(app.enabled(Target::Separate));
        assert!(
            app.test_mutations.as_ref().unwrap().is_empty(),
            "one exchange at a time; nothing was dropped"
        );
        // Once the desktop accepts the first, the others go in the order they
        // were made: the second entry's, then the first entry's newest.
        accept(&mut app, &first, &first_reply, 'b', now);
        let (second, reply) = admission(&mut app);
        assert_eq!(
            (second.id.as_str(), second.mode.as_deref()),
            ("1.desktop", Some("disabled"))
        );
        accept(&mut app, &second, &reply, 'c', now);
        let (third, reply) = admission(&mut app);
        assert_eq!(
            (third.id.as_str(), third.mode.as_deref()),
            ("0.desktop", Some("once"))
        );
        accept(&mut app, &third, &reply, 'd', now);
        assert!(matches!(app.preclose(), crate::page::Preclose::Saving(_)));
        // The receipts are read in turn. The first entry's older save fails
        // and the second's succeeds; the failure belongs to no newer choice.
        let later = now + service::FOLLOW_INTERVAL;
        let mut answers = Vec::new();
        for _ in 0..3 {
            app.poll_at(later);
            let (request, reference, reply) = receipt_read(&mut app);
            let state = if reference.request == "b".repeat(32) {
                service::SetState::Failed
            } else if reference.request == "c".repeat(32) {
                service::SetState::Succeeded
            } else {
                service::SetState::Pending
            };
            answers.push(state);
            finish_receipt(&mut app, &request, reference, state, reply, later);
        }
        assert_eq!(answers.len(), 3);
        assert_eq!(app.selected, 0);
        assert!(
            app.chosen(Target::Once),
            "an older failure cannot undo a newer choice"
        );
        assert_eq!(
            app.choice_note(),
            Some(("Saving this choice…".to_owned(), false))
        );
        assert_eq!(
            app.view.rows[1].mode, "disabled",
            "a save older than the newest accepted one marks only its own entry"
        );
        assert_eq!(
            app.next_query,
            Some(later),
            "and the list is asked for again rather than taken from it"
        );
    }

    #[test]
    fn a_list_asked_for_before_an_accepted_choice_is_asked_for_again() {
        let mut app = fixture();
        let now = Instant::now();
        app.send("query", Asked::Poll);
        let (_, old) = pop_request(&mut app);
        click(&mut app, Target::Separate);
        let (request, reply) = admission(&mut app);
        accept(&mut app, &request, &reply, 'b', now);
        let mut stale = app.view.clone();
        stale.rows[0].status = "Before the choice".into();
        old.send(Ok(Answer::View(stale))).unwrap();
        app.poll_at(now);
        assert_ne!(app.view.rows[0].status, "Before the choice");
        let (query, _) = pop_request(&mut app);
        assert_eq!(query.operation, "query");
        assert!(app.chosen(Target::Separate));
    }

    #[test]
    fn a_held_press_keeps_its_entry_while_a_new_list_waits() {
        let mut app = two_rows();
        let area = control_area(&app, Target::Row(1));
        let (x, y) = (f64::from(area.x + 4), f64::from(area.y + 4));
        app.pointer_moved(x, y);
        app.press(x, y);
        let mut reversed = app.view.clone();
        reversed.rows.reverse();
        answered(&mut app, reversed, Asked::Poll);
        app.poll();
        assert_eq!(app.view.rows[1].id, "other.desktop", "the list waits");
        app.release(x, y);
        assert_eq!(app.view.rows[app.selected].id, "other.desktop");
        app.poll();
        assert_eq!(app.view.rows[0].id, "other.desktop", "then takes effect");
        assert_eq!(
            app.view.rows[app.selected].id, "other.desktop",
            "and the entry pressed stays selected"
        );
    }

    #[test]
    fn a_receipt_not_confirmed_in_time_is_disclosed_and_never_sent_again() {
        let mut app = fixture();
        let now = Instant::now();
        click(&mut app, Target::Separate);
        let (request, reply) = admission(&mut app);
        accept(&mut app, &request, &reply, 'b', now);
        let mut at = now;
        while at < now + service::FOLLOW_LIMIT {
            at = app.next_deadline().unwrap();
            app.poll_at(at);
            if let Some((job, reply)) = app.test_mutations.as_mut().unwrap().pop() {
                assert!(matches!(job, intents::Job::Read { .. }), "never resent");
                reply.send(intents::Reply::Read(Ok(None))).unwrap();
                app.poll_at(at);
            }
        }
        assert!(app
            .choice_note()
            .unwrap()
            .0
            .contains("not confirmed in time"));
        assert!(matches!(app.preclose(), crate::page::Preclose::Unsaved(_)));
        assert!(app.reveal_unsaved());
        app.poll_at(at + Duration::from_secs(60));
        assert!(app.test_mutations.as_ref().unwrap().is_empty());
    }

    #[test]
    fn the_line_along_the_bottom_says_what_went_wrong_and_what_is_under_way() {
        use crate::pages::startup::{inspect, paint};
        use seeddesk_app_widgets::status_line::{Style, Tone};

        let mut app = fixture();
        let bar = layout::status_bar(&app);
        assert_eq!(bar.height, Style::document().height);
        assert_eq!((bar.x, bar.bottom(), bar.width), (0, app.height, app.width));
        for control in layout::controls(&app) {
            assert!(
                control.target == Target::RetryOrderSave || control.visible.bottom() <= bar.y,
                "{:?} runs under the bar",
                control.target
            );
        }
        assert!(layout::list_viewport(&app).bottom() <= bar.y);
        assert!(layout::detail_viewport(&app).bottom() <= bar.y);

        let (x, y) = bar.middle();
        let nodes = inspect::payload(&app, x, y).expect("the bar answers").nodes;
        assert_eq!(nodes.len(), 2);
        assert_eq!(
            (nodes[1].label.as_str(), nodes[1].role),
            ("Status bar", "status-bar")
        );

        let reason = "Startup failed. Check the command and working directory.";
        app.act(Target::Refresh);
        let (_, reply) = pop_request(&mut app);
        reply.send(Err(reason.into())).unwrap();
        app.poll();
        assert_eq!(app.message.text(), reason);
        assert_eq!(app.message.tone(), Some(Tone::Trouble));
        let line = paint::status(&app, bar);
        let (x, y) = line.panes[0].middle();
        let nodes = inspect::payload(&app, x, y)
            .expect("the words answer")
            .nodes;
        assert_eq!(nodes[1].role, "status-bar");
        assert_eq!((nodes[2].label.as_str(), nodes[2].role), (reason, "text"));
        assert!(nodes[2].sources.contains(&STATUS_DEFINITION));
        assert!(nodes[2].sources.contains(&layout::DEFINITION));
        let inventory = inspect::inventory(&app, 128);
        let words = inventory
            .nodes
            .iter()
            .find(|node| node.label == reason)
            .expect("the inventory holds what the bar says");
        assert_eq!(words.role, "text");
        let parent = words.parent.map(|at| &inventory.nodes[at]);
        assert_eq!(parent.map(|node| node.role), Some("status-bar"));
        assert_eq!(
            inventory
                .nodes
                .iter()
                .filter(|node| node.role == "status-bar")
                .count(),
            1,
            "the bar is listed once"
        );
        let frame = Frame::render(app.width, app.height, 1, |canvas| {
            paint::frame(canvas, &app)
        });
        assert_eq!(
            Some(frame.pixel(app.width - 1, app.height - 1)),
            Style::document().ground,
            "the bar reaches the corner"
        );
        let trouble = Style::document().inks.of(Tone::Trouble);
        assert!(
            frame.holds(line.panes[0], trouble),
            "the failure is written in the colour of trouble"
        );

        let rows = app.view.rows.clone();
        let view = |notice: Option<&str>| View {
            rows: rows.clone(),
            pages: 1,
            notice: notice.map(str::to_owned),
            ..Default::default()
        };
        answered(&mut app, view(Some("Saving startup choices…")), Asked::Poll);
        app.poll();
        assert_eq!(app.message.text(), "Saving startup choices…");
        assert_eq!(app.message.tone(), Some(Tone::Quiet));
        let (x, y) = paint::status(&app, bar).panes[0].middle();
        let nodes = inspect::payload(&app, x, y)
            .expect("the words answer")
            .nodes;
        assert_eq!(nodes[2].role, "text");

        let refusal = "This session has reached its startup attempt limit. Launch additional applications from the menu.";
        answered(&mut app, view(Some(refusal)), Asked::Poll);
        app.poll();
        assert_eq!(app.message.text(), refusal);
        assert!(app.message.is_trouble());

        answered(&mut app, view(None), Asked::Poll);
        app.poll();
        assert!(app.message.is_empty());
    }

    #[test]
    fn a_legacy_or_incomplete_catalog_cannot_send_an_unowned_preference_change() {
        let mut app = fixture();
        app.view.rows[0].incarnation = None;
        assert!(!app.enabled(Target::Separate));
        app.act(Target::Separate);
        assert!(!app.work.is_busy() && !app.mutations.is_busy());
        assert!(app.test_requests.as_ref().unwrap().is_empty());
        assert!(app.test_mutations.as_ref().unwrap().is_empty());
        assert!(app.enabled(Target::Rescan));
    }

    #[test]
    fn the_list_is_as_wide_as_its_divider_says() {
        let mut app = long_list();
        let before = layout::split(&app);
        assert_eq!(before.divider.x, 318);
        assert_eq!(layout::list_viewport(&app).width, 278);
        assert_eq!(layout::detail_viewport(&app).x, 332);
        assert_eq!(layout::detail_viewport(&app).right(), app.width - 32);

        let (x, y) = rect_centre(before.grip);
        assert!(app.list_split.press(&before, x, y, 0).taken);
        app.list_split.motion(&before, x + 40.0, y);
        assert!(app.list_split.release().taken);
        assert_eq!(layout::list_viewport(&app).width, 278 + 40);
        let details = layout::detail_viewport(&app);
        assert_eq!(details.x, 332 + 40);
        assert_eq!(details.right(), app.width - 32);
        let bar = layout::scrollbar(&app, ScrollPane::List).expect("a long list scrolls");
        assert!(bar.track.right() < layout::split(&app).divider.x);
        for control in layout::controls(&app) {
            if let Target::Row(_) = control.target {
                assert!(control.area.right() <= details.x, "{:?}", control.area);
            }
        }

        let split = layout::split(&app);
        let answer = crate::pages::startup::inspect::payload(
            &app,
            f64::from(split.divider.x),
            f64::from(split.grip.centre_y()),
        )
        .expect("an answer");
        let divider = answer.nodes.last().expect("the divider");
        assert_eq!(
            divider.label,
            "Divider between the startup entries and the selected entry's details"
        );
        assert_eq!(divider.role, seeddesk_app_widgets::split_pane::ROLE);
        let inventory = crate::pages::startup::inspect::inventory(&app, 64);
        let node = inventory
            .nodes
            .iter()
            .find(|node| node.role == seeddesk_app_widgets::split_pane::ROLE)
            .expect("the divider is in the inventory");
        assert!(!node.interaction.supports_press);
        assert_eq!(node.interaction.focused, Some(app.list_split.has_keys()));

        let x = f64::from(split.grip.centre_x());
        app.list_split.press(&split, x, y, 1_000);
        app.list_split.motion(&split, 5_000.0, y);
        app.list_split.release();
        assert_eq!(
            layout::split(&app).second.width,
            layout::list_sizes().other_least,
            "the details keep their least"
        );
        let held = layout::split(&app);
        let x = f64::from(held.grip.centre_x());
        app.list_split.press(&held, x, y, 2_000);
        app.list_split.motion(&held, -5_000.0, y);
        app.list_split.release();
        assert_eq!(layout::split(&app).first.width, layout::list_sizes().least);
    }
    #[test]
    fn german_startup_refresh_only_queries_and_retains_the_pending_choice() {
        use seeddesk_locale::Language;
        let mut app = fixture();
        let now = Instant::now();
        let id = app.view.rows[0].id.clone();
        app.view.rows[0].name = "Save {value} ä Startup".into();
        app.act(Target::Separate);
        let (request, sender) = admission(&mut app);
        crate::service_locale::in_language(Language::German, || {
            app.appearance_changed();
            app.poll();
            let (query, query_reply) = pop_request(&mut app);
            assert_eq!(query.operation, "query");
            assert!(query.mode.is_none());
            assert_eq!(request.operation, "set");
            assert_eq!(request.mode.as_deref(), Some("separate"));
            assert!(app.chosen(Target::Separate), "the pending choice is kept");
            assert!(app
                .command_table()
                .commands
                .iter()
                .any(|c| c.name == "Startprogramme aktualisieren"));
            assert_eq!(
                app.choice_note(),
                Some(("Diese Auswahl wird gespeichert…".to_owned(), false))
            );
            query_reply
                .send(Ok(Answer::View(app.view.clone())))
                .unwrap();
            app.poll_at(now);
            assert!(
                app.chosen(Target::Separate),
                "the query keeps the pending choice"
            );
            // An admission error is unconfirmed. A known failed save is the
            // terminal answer to the exact receipt that was admitted.
            accept(&mut app, &request, &sender, 'b', now);
            let followed_at = now + service::FOLLOW_INTERVAL;
            app.poll_at(followed_at);
            let (follow, reference, reply) = receipt_read(&mut app);
            assert_eq!(follow.entry, request.entry);
            assert_eq!(follow.mode, request.mode);
            let mut failed = set_answer(&request, app.view.clone(), service::SetState::Failed);
            failed.reference = reference;
            failed.error = Some("Rescan before changing this startup entry.".into());
            reply.send(intents::Reply::Read(Ok(Some(failed)))).unwrap();
            app.poll_at(followed_at);
            assert!(app
                .choice_note()
                .unwrap()
                .0
                .starts_with("Diese Auswahl wurde nicht gespeichert:"));
            assert_eq!(
                app.view.rows[0].name.as_bytes(),
                "Save {value} ä Startup".as_bytes()
            );
            assert_eq!(app.view.rows[0].id, id);
        });
    }
}
