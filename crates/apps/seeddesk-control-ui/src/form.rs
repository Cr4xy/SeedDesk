//! Model runs on a dedicated thread so service I/O never blocks a frame.
//! Rows that just moved, appeared, or changed meaning ignore presses for 500ms so async replies
//! under the pointer cannot trigger unintended clicks.

use crate::dropdown::DropdownRow;
use crate::leaving::{Leaving, UnsavedForm};
use crate::picker::PickerRow;
use crate::shared::document::{question, Unsaved};
use crate::shared::scroll_view::{Extent, ScrollView, Wheel, WheelAccumulator};
use crate::shared::scrollbar::Scrollbar;
use crate::shared::{
    date_picker::Picker,
    field::Field,
    geom::Rect,
    keys,
    number_field::{self, Format, NumberField, NumberStyle, Part},
    text::Text,
    wait::{Forever, Interest, Once, Shared, Wake},
    watch::Watcher,
    widget::WidgetSource,
    widget_source,
};
use crate::theme::{self, Style};
use seeddesk_ui::{ButtonState, TextFieldKey, TextFieldModifiers};
use std::{
    cell::{Ref, RefCell},
    collections::BTreeMap,
    hash::{Hash, Hasher},
    os::fd::{AsFd, BorrowedFd},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
        Arc,
    },
    time::{Duration, Instant},
};

#[path = "form_pointer_assist.rs"]
mod pointer_assist;
#[path = "form_press.rs"]
mod press;

pub const DEFINITION: WidgetSource = widget_source!(Definition);
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowKind {
    Text,
    Warning,
    Heading,
    GroupHeading,
    Button,
    Choice(bool),
    Check(bool),
    Field(String),
    Picker(Box<PickerRow>),
    Number(NumberRow),
    Dropdown(Box<DropdownRow>),
}

/// Form sends the row's text to the model like a field row, clamping it to [low, high] on blur,
/// Enter, or button press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NumberRow {
    pub value: i64,
    pub low: i64,
    pub high: i64,
    pub unit: &'static str,
}

impl NumberRow {
    fn field(self) -> NumberField {
        let mut number = NumberField::whole(self.value, self.low, self.high);
        number.set_format(Format::whole().with_unit(self.unit));
        number
    }
}

pub const CHECK_BOX_ROLE: &str = "checkbox";

/// Screen-reader outline starts form headings at level 2 (window/page title is level 1); headings
/// inside a group step down to heading-3.
pub const HEADING_ROLE: &str = "heading-2";
pub const GROUP_HEADING_ROLE: &str = "heading-2";
pub const HEADING_IN_GROUP_ROLE: &str = "heading-3";

impl RowKind {
    pub const fn is_field(&self) -> bool {
        matches!(self, RowKind::Field(_) | RowKind::Picker(_))
    }

    pub fn field_value(&self) -> Option<&str> {
        match self {
            RowKind::Field(value) => Some(value),
            RowKind::Picker(row) => Some(&row.value),
            _ => None,
        }
    }

    pub const fn pressable(&self) -> bool {
        matches!(
            self,
            RowKind::Button | RowKind::Choice(_) | RowKind::Check(_)
        )
    }

    /// Whether the row's words stand after a mark of its own — a radio ring
    /// or a check box — and wrap in what is left beside it.
    pub const fn marked(&self) -> bool {
        matches!(self, RowKind::Choice(_) | RowKind::Check(_))
    }

    pub const fn control(&self) -> bool {
        !matches!(
            self,
            RowKind::Text | RowKind::Warning | RowKind::Heading | RowKind::GroupHeading
        )
    }

    pub const fn is_heading(&self) -> bool {
        matches!(self, RowKind::Heading | RowKind::GroupHeading)
    }

    /// Standalone role for Point at...; use [`App::role`] to resolve heading outline levels.
    pub const fn role(&self) -> &'static str {
        match self {
            RowKind::Text => "text",
            RowKind::Warning => "warning",
            RowKind::Heading => HEADING_ROLE,
            RowKind::GroupHeading => GROUP_HEADING_ROLE,
            RowKind::Button => "button",
            RowKind::Choice(_) => crate::shared::choice::ROLE,
            RowKind::Check(_) => CHECK_BOX_ROLE,
            RowKind::Field(_) | RowKind::Picker(_) => "text-field",
            RowKind::Number(_) => number_field::ROLE,
            RowKind::Dropdown(_) => "combobox",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub command: Option<crate::shared::commands::Command<()>>,
    pub id: String,
    /// An operation bound to the displayed state, separate from control focus.
    pub action_id: Option<String>,
    /// Only an input confirmed by the desktop may activate this control.
    pub personal: bool,
    pub label: String,
    pub kind: RowKind,
    pub enabled: bool,
    /// Radio group name for Choice rows: arrow keys move selection within the group, while
    /// ungrouped choices act like standalone rows.
    pub group: Option<String>,
    pub indent: u8,
}
impl Row {
    pub fn text(id: &str, label: impl Into<String>) -> Self {
        Self {
            command: None,
            id: id.into(),
            action_id: None,
            personal: false,
            label: label.into(),
            kind: RowKind::Text,
            enabled: false,
            group: None,
            indent: 0,
        }
    }
    pub fn warning(id: &str, label: impl Into<String>) -> Self {
        Self {
            kind: RowKind::Warning,
            ..Self::text(id, label)
        }
    }
    pub fn heading(id: &str, label: impl Into<String>) -> Self {
        Self {
            command: None,
            id: id.into(),
            action_id: None,
            personal: false,
            label: label.into(),
            kind: RowKind::Heading,
            enabled: false,
            group: None,
            indent: 0,
        }
    }
    pub fn group_heading(id: &str, label: impl Into<String>) -> Self {
        Self {
            kind: RowKind::GroupHeading,
            ..Self::heading(id, label)
        }
    }
    pub fn choice(
        id: impl Into<String>,
        label: impl Into<String>,
        chosen: bool,
        enabled: bool,
    ) -> Self {
        Self {
            command: None,
            id: id.into(),
            action_id: None,
            personal: false,
            label: label.into(),
            kind: RowKind::Choice(chosen),
            enabled,
            group: None,
            indent: 0,
        }
    }
    pub fn check(id: impl Into<String>, label: impl Into<String>, on: bool, enabled: bool) -> Self {
        Self {
            kind: RowKind::Check(on),
            ..Self::choice(id, label, on, enabled)
        }
    }
    /// Indents this row one step under a parent setting; visual only, so the model must still
    /// control enabled state when the parent is off.
    pub fn indented(mut self) -> Self {
        self.indent = self.indent.saturating_add(1);
        self
    }
    pub fn button(id: impl Into<String>, label: impl Into<String>, enabled: bool) -> Self {
        Self {
            command: None,
            id: id.into(),
            action_id: None,
            personal: false,
            label: label.into(),
            kind: RowKind::Button,
            enabled,
            group: None,
            indent: 0,
        }
    }
    pub fn with_action(mut self, action: impl Into<String>) -> Self {
        self.action_id = Some(action.into());
        self
    }
    pub fn in_group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }
    pub fn field(id: &str, label: impl Into<String>, value: &str) -> Self {
        Self {
            command: None,
            id: id.into(),
            action_id: None,
            personal: false,
            label: label.into(),
            kind: RowKind::Field(value.into()),
            enabled: true,
            group: None,
            indent: 0,
        }
    }
    pub fn number(
        id: &str,
        label: impl Into<String>,
        value: i64,
        (low, high): (i64, i64),
        unit: &'static str,
    ) -> Self {
        Self {
            id: id.into(),
            action_id: None,
            personal: false,
            label: label.into(),
            command: None,
            kind: RowKind::Number(NumberRow {
                value,
                low,
                high,
                unit,
            }),
            enabled: true,
            group: None,
            indent: 0,
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub title: String,
    pub rows: Vec<Row>,
    pub notice: Option<String>,
}
#[derive(Clone, Debug)]
pub enum Action {
    Activate {
        id: String,
        fields: BTreeMap<String, String>,
    },
    Edit {
        id: String,
        value: String,
    },
}
/// Service code runs only in the actor, never in a Wayland input/render call.
pub trait Model: Send + 'static {
    fn view(&self) -> View;
    fn action(&mut self, action: Action);
    fn refresh(&mut self);
    /// Files watched to trigger immediate refresh instead of polling every [`REFRESH_EVERY`];
    /// return empty for models that query services without file notifications.
    fn followed(&self) -> Vec<PathBuf> {
        Vec::new()
    }
    /// Pending unsaved state that triggers a close-confirmation prompt ([`crate::leaving`]); leave
    /// None for instant-apply models.
    fn unsaved(&self) -> Option<UnsavedForm> {
        None
    }
    /// Poll interval override when not following files (e.g. shorter during enrollment; None
    /// disables idle timer refreshes). Polled no faster than press checks.
    fn refresh_within(&self) -> Option<Duration> {
        Some(REFRESH_EVERY)
    }
}

pub const REFRESH_EVERY: Duration = Duration::from_secs(2);

/// Tracks refresh cadence via file watcher, falling back to [`Model::refresh_within`] timer if no
/// files are watched or watching fails.
struct Refreshing {
    following: Option<Watcher>,
    last: Instant,
}

impl Refreshing {
    fn of(model: &dyn Model, now: Instant) -> Self {
        let followed = model.followed();
        let following = if followed.is_empty() {
            None
        } else {
            Watcher::new()
                .and_then(|watcher| {
                    for path in &followed {
                        watcher.file(path)?;
                    }
                    Ok(watcher)
                })
                .ok()
        };
        Self {
            following,
            last: now,
        }
    }

    #[cfg(test)]
    fn due(&mut self, now: Instant) -> bool {
        self.due_within(now, Some(REFRESH_EVERY))
    }

    fn due_within(&mut self, now: Instant, within: Option<Duration>) -> bool {
        if let Some(watcher) = &self.following {
            let changed = watcher.changes().is_ok_and(|changes| !changes.is_empty());
            if !watcher.stopped() {
                return changed;
            }
            // A watcher that stopped answering follows nothing more: from
            // here the timer refreshes.
            self.following = None;
            return true;
        }
        within.is_some_and(|within| now.duration_since(self.last) >= within)
    }

    fn refreshed(&mut self, now: Instant) {
        self.last = now;
    }

    fn watcher_fd(&self) -> Option<BorrowedFd<'_>> {
        self.following
            .as_ref()
            .filter(|watcher| !watcher.stopped())
            .map(Watcher::as_fd)
    }

    /// How long the actor may sleep before its next timed refresh, or `None`
    /// when a live file watcher or idle model needs no periodic wakeup.
    fn next_wait(&self, now: Instant, within: Option<Duration>) -> Option<Duration> {
        if self
            .following
            .as_ref()
            .is_some_and(|watcher| !watcher.stopped())
        {
            return None;
        }
        within.map(|within| within.saturating_sub(now.duration_since(self.last)))
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Tab(bool),
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Escape,
    Character,
    Field(TextFieldKey),
}
type Reply = (u64, View, Option<UnsavedForm>);
const WORKER_STOPPED: &str = "The settings worker stopped before confirming your changes. Your input remains in this window.";

fn presentation_reply(
    model: &dyn Model,
    sequence: u64,
    preferences: &crate::shared::regional::Preferences,
) -> Reply {
    crate::shared::regional::with_preferences(preferences, || {
        (sequence, model.view(), model.unsaved())
    })
}

fn publish(replies: &Shared<Option<Reply>>, reply: Reply, wake: &dyn Fn()) {
    // Drop the displaced view after releasing the shared slot's lock.
    drop(replies.update(|pending| pending.replace(reply)));
    wake();
}

// Only measurements are retained: labels stay owned by the model's view.
#[derive(Default)]
struct Measurements {
    metrics: Vec<i32>,
    rows: Vec<MeasuredRow>,
    source_offset: usize,
    offset: usize,
    measured: usize,
}
struct MeasuredRow {
    key: (u8, u8, usize, u64),
    lines: usize,
    /// How tall the row is, with the room left above it ([`Self::lead`]).
    height: i32,
    /// Top spacing counted in height; separates adjacent radio groups so they do not read as one
    /// list.
    lead: i32,
    start: usize,
    units: usize,
}
impl Measurements {
    fn anchor(&self) -> (usize, usize) {
        let index = self
            .rows
            .partition_point(|row| row.start <= self.offset)
            .saturating_sub(1);
        (
            index,
            self.rows
                .get(index)
                .map_or(0, |row| self.offset.saturating_sub(row.start)),
        )
    }
    fn total(&self) -> usize {
        self.rows.last().map_or(0, |row| row.start + row.units)
    }
}

pub struct App {
    pointer_assist: RefCell<Option<pointer_assist::PointerMap>>,
    pointer_assistance_controls: [Option<String>; 2],
    pub text: Text,
    pub width: i32,
    pub height: i32,
    pub view: View,
    pub focus: Option<String>,
    pub fields: BTreeMap<String, Field>,
    pub numbers: BTreeMap<String, NumberField>,
    pub pointer: Option<(f64, f64)>,
    pub pressed: Option<String>,
    personal: Option<press::PersonalPress>,
    press_notice: Option<&'static str>,
    /// How far the form is scrolled, in rows and oversized text lines. Its
    /// scrollbar's thumb while the pointer holds it.
    pub scroll: ScrollView,
    pub style: Style,
    theme_style: Option<fn() -> Style>,
    pub leaving: Leaving,
    pub(crate) picker: Option<(String, Picker)>,
    pub(crate) dropdown: Option<(String, crate::shared::combobox::Combobox)>,
    request: SyncSender<(u64, Action)>,
    replies: Arc<Shared<Option<Reply>>>,
    presentation_request: Arc<Shared<Option<crate::shared::regional::Preferences>>>,
    presentation_replies: Arc<Shared<Option<Reply>>>,
    pub(crate) sequence: u64,
    acknowledged: u64,
    close_waiting: bool,
    /// Enclosing window confirmed "Don't save": suppresses this form's unsaved-changes check
    /// regardless of model state until that close attempt is withdrawn.
    parent_discarded: bool,
    actor_done: Arc<AtomicBool>,
    actor_failed: bool,
    worker_notice: bool,
    deferred_edits: BTreeMap<String, String>,
    deferred_activation: Option<(u64, Action)>,
    busy: Option<u64>,
    cancel: Arc<AtomicBool>,
    actor_wake: Option<Arc<Wake>>,
    unstable: BTreeMap<String, Instant>,
    measurements: RefCell<Measurements>,
    /// Accumulates fractional touchpad scroll separately from scroll position (which layout resets)
    /// so slow strokes add up.
    wheel_rows: WheelAccumulator,
    wheel_destination: Option<WheelDestination>,
    pub(crate) command_ids: RefCell<crate::shared::commands::Identities<crate::commands::Binding>>,
}
/// Target of an active sub-unit touchpad scroll; accumulated distance never carries across
/// different targets.
#[derive(Clone, Debug, PartialEq, Eq)]
enum WheelDestination {
    Form,
    List(String),
    Calendar(String),
    Clock(String, crate::shared::date_picker::Unit),
    Picker(String),
}
impl Drop for App {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.wake_actor();
    }
}
impl App {
    pub fn with_theme_style(mut self, read: fn() -> Style) -> Self {
        self.theme_style = Some(read);
        self
    }

    pub(crate) fn current_style(&self) -> Style {
        self.theme_style.map_or(self.style, |read| read())
    }

    /// Starts the model's thread and renders its first view; calls `wake` when a reply arrives so
    /// the host updates immediately instead of polling.
    pub fn new(
        text: Text,
        title: &str,
        model: Box<dyn Model>,
        wake: Box<dyn Fn() + Send>,
        style: Style,
    ) -> Self {
        let view = model.view();
        let unsaved = model.unsaved();
        let (request, requests) = mpsc::sync_channel::<(u64, Action)>(32);
        let replies = Arc::new(Shared::new(None));
        let answers = replies.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let stopped = cancel.clone();
        let actor_wake = Wake::new().ok().map(Arc::new);
        let mut app = Self::from_view(
            text,
            View {
                title: title.into(),
                ..view
            },
            unsaved,
            style,
            request,
            replies,
            cancel,
        );
        app.actor_wake = actor_wake.clone();
        let presentation_request = app.presentation_request.clone();
        let presentation_replies = app.presentation_replies.clone();
        let done = app.actor_done.clone();
        std::thread::spawn(move || {
            struct Finished {
                done: Arc<AtomicBool>,
                wake: Box<dyn Fn() + Send>,
            }
            impl Drop for Finished {
                fn drop(&mut self) {
                    self.done.store(true, Ordering::Release);
                    (self.wake)();
                }
            }
            let finished = Finished { done, wake };
            // Move the capture into a later local: it must also finish cleanup
            // before Finished publishes completion while unwinding.
            let mut model = model;
            let mut refreshing = Refreshing::of(model.as_ref(), Instant::now());
            model.refresh();
            let mut sequence = 0;
            publish(
                &answers,
                (sequence, model.view(), model.unsaved()),
                finished.wake.as_ref(),
            );
            while !stopped.load(Ordering::Acquire) {
                if let Some(wake) = &actor_wake {
                    let _ = wake.clear();
                }
                if stopped.load(Ordering::Acquire) {
                    break;
                }
                if let Some(preferences) = presentation_request.update(Option::take) {
                    // Rebuild cached model presentation only. This invokes neither
                    // refresh nor action, and acknowledges no new user operation.
                    let reply = presentation_reply(model.as_ref(), sequence, &preferences);
                    publish(&presentation_replies, reply, finished.wake.as_ref());
                    continue;
                }
                match requests.try_recv() {
                    Ok((serial, action)) => {
                        sequence = serial;
                        model.action(action);
                        if stopped.load(Ordering::Acquire) {
                            break;
                        }
                        publish(
                            &answers,
                            (sequence, model.view(), model.unsaved()),
                            finished.wake.as_ref(),
                        );
                        continue;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => break,
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                if refreshing.due_within(Instant::now(), model.refresh_within()) {
                    model.refresh();
                    refreshing.refreshed(Instant::now());
                    if stopped.load(Ordering::Acquire) {
                        break;
                    }
                    publish(
                        &answers,
                        (sequence, model.view(), model.unsaved()),
                        finished.wake.as_ref(),
                    );
                    continue;
                }
                if let Some(wake) = &actor_wake {
                    let mut watched = Vec::with_capacity(2);
                    watched.push((wake.as_fd(), Interest::Readable));
                    if let Some(fd) = refreshing.watcher_fd() {
                        watched.push((fd, Interest::Readable));
                    }
                    let result = match refreshing.next_wait(Instant::now(), model.refresh_within())
                    {
                        Some(duration) if duration.is_zero() => continue,
                        Some(duration) => {
                            let bound = Once::after(duration);
                            crate::shared::wait::first_ready(&watched, &bound)
                        }
                        None => crate::shared::wait::first_ready(&watched, &Forever),
                    };
                    if result.is_err() {
                        break;
                    }
                } else {
                    match requests.recv_timeout(Duration::from_millis(100)) {
                        Ok((serial, action)) => {
                            sequence = serial;
                            model.action(action);
                            if stopped.load(Ordering::Acquire) {
                                break;
                            }
                            publish(
                                &answers,
                                (sequence, model.view(), model.unsaved()),
                                finished.wake.as_ref(),
                            );
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            }
            // The model ends before the form hears that its worker has: a
            // model whose own end waits for work it started — a fingerprint
            // reader let go, say — has finished that too by then.
            drop(model);
            drop(finished);
        });
        app
    }

    #[cfg(test)]
    pub(crate) fn detached(rows: Vec<Row>) -> (Self, mpsc::Receiver<(u64, Action)>) {
        let (request, actions) = mpsc::sync_channel(32);
        let app = Self::from_view(
            Text::new().expect("the compiled-in typeface loads"),
            View {
                title: "Test".into(),
                rows,
                notice: None,
            },
            None,
            Style::WINDOW,
            request,
            Arc::new(Shared::new(None)),
            Arc::new(AtomicBool::new(false)),
        );
        (app, actions)
    }

    fn from_view(
        text: Text,
        view: View,
        unsaved: Option<UnsavedForm>,
        style: Style,
        request: SyncSender<(u64, Action)>,
        replies: Arc<Shared<Option<Reply>>>,
        cancel: Arc<AtomicBool>,
    ) -> Self {
        let mut app = Self {
            pointer_assist: RefCell::new(None),
            pointer_assistance_controls: [None, None],
            text,
            width: 780,
            height: 700,
            view,
            focus: None,
            fields: BTreeMap::new(),
            numbers: BTreeMap::new(),
            pointer: None,
            pressed: None,
            personal: None,
            press_notice: None,
            scroll: ScrollView::new(),
            style,
            theme_style: None,
            leaving: Leaving::new(unsaved),
            picker: None,
            dropdown: None,
            request,
            replies,
            presentation_request: Arc::new(Shared::new(None)),
            presentation_replies: Arc::new(Shared::new(None)),
            sequence: 0,
            acknowledged: 0,
            close_waiting: false,
            parent_discarded: false,
            actor_done: Arc::new(AtomicBool::new(false)),
            actor_failed: false,
            worker_notice: false,
            deferred_edits: BTreeMap::new(),
            deferred_activation: None,
            busy: None,
            cancel,
            actor_wake: None,
            unstable: BTreeMap::new(),
            measurements: RefCell::new(Measurements::default()),
            wheel_rows: WheelAccumulator::new(),
            wheel_destination: None,
            command_ids: RefCell::new(Default::default()),
        };
        app.install_fields(None);
        app
    }
    fn install_fields(&mut self, previous: Option<&View>) {
        self.fields.retain(|id, _| {
            self.view
                .rows
                .iter()
                .any(|row| &row.id == id && row.kind.field_value().is_some())
        });
        self.numbers.retain(|id, _| {
            self.view
                .rows
                .iter()
                .any(|row| &row.id == id && matches!(row.kind, RowKind::Number(_)))
        });
        for row in &self.view.rows {
            let old = previous.and_then(|view| view.rows.iter().find(|old| old.id == row.id));
            let unsent = self.deferred_edits.contains_key(&row.id);
            if let RowKind::Number(number) = &row.kind {
                let editor = self
                    .numbers
                    .entry(row.id.clone())
                    .or_insert_with(|| number.field());
                if let Some(RowKind::Number(was)) = old.map(|row| &row.kind) {
                    // Raw, unsettled typing belongs to the person, even when
                    // it happens to parse as the model's last number.
                    if was != number && !unsent && editor.text() == was.field().text() {
                        *editor = number.field();
                    }
                }
            }
            if let Some(value) = row.kind.field_value() {
                let editor = self
                    .fields
                    .entry(row.id.clone())
                    .or_insert_with(|| Field::new(value));
                if let Some(was) = old.and_then(|row| row.kind.field_value()) {
                    if was != value && !unsent && editor.text() == was {
                        editor.set(value);
                    }
                }
            }
        }
    }
    fn wake_actor(&self) {
        if let Some(wake) = &self.actor_wake {
            let _ = wake.wake();
        }
    }

    /// Rebuild model-owned labels from cached data after a locale/theme change.
    /// The actor does not reread a service or settings file; normal view install
    /// retains active drafts, their selection, focus and pending operations.
    pub fn appearance_changed(&mut self) {
        self.press_notice = None;
        if self.actor_failed && self.worker_notice {
            self.view.notice = Some(crate::localization::text(WORKER_STOPPED).into());
        }
        self.presentation_request
            .update(|pending| *pending = Some(crate::shared::regional::preferences()));
        self.wake_actor();
        self.leaving.refresh_language();
        self.sync_scroll();
    }

    fn keep_worker_notice(&mut self) {
        self.press_notice = None;
        if self.view.notice.is_none() {
            self.worker_notice = true;
            self.view.notice = Some(crate::localization::text(WORKER_STOPPED).into());
        }
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        if self.actor_failed
            || (self.actor_done.load(Ordering::Acquire)
                && (self.pending() || self.leaving.unsaved().is_some()))
        {
            changed |= !self.actor_failed || self.view.notice.is_none();
            self.actor_failed = true;
            self.keep_worker_notice();
        }
        if let Some(request) = self.deferred_activation.take() {
            match self.request.try_send(request) {
                Err(mpsc::TrySendError::Full(request)) => self.deferred_activation = Some(request),
                Err(mpsc::TrySendError::Disconnected(_)) => self.actor_failed = true,
                Ok(()) => self.wake_actor(),
            }
        }
        if self.deferred_activation.is_none() && !self.deferred_edits.is_empty() {
            for (id, value) in std::mem::take(&mut self.deferred_edits) {
                self.send(Action::Edit { id, value });
            }
            changed = true;
        }
        if let Some((serial, view, unsaved)) = self.presentation_replies.update(Option::take) {
            let unsaved = if serial < self.sequence {
                self.leaving.unsaved().cloned()
            } else {
                unsaved
            };
            if serial >= self.acknowledged {
                changed |= self.rebuild_presentation(view, unsaved);
            }
        }
        let reply = self.replies.update(Option::take);
        if let Some(reply) = reply {
            changed |= self.apply_reply(reply);
        }
        if self.close_waiting {
            if self.actor_failed || self.actor_done.load(Ordering::Acquire) {
                self.close_waiting = false;
                self.actor_failed = true;
                self.keep_worker_notice();
                changed = true;
            } else if !self.pending() {
                self.close_waiting = false;
                if !self.ask_to_leave() {
                    self.leaving.may_close();
                }
                changed = true;
            }
        }
        let before = self.unstable.len();
        self.unstable
            .retain(|_, at| at.elapsed() < Duration::from_millis(500));
        changed || before != self.unstable.len()
    }
    fn apply_reply(&mut self, (serial, view, unsaved): Reply) -> bool {
        let mut changed = false;
        if self.busy.is_some_and(|pending| serial >= pending) {
            self.busy = None;
            changed = true;
        }
        if serial >= self.sequence {
            self.acknowledged = serial;
            self.leaving.heard(serial, unsaved);
        }
        if serial < self.sequence || view == self.view {
            return changed;
        }
        self.rebuild_presentation(view, self.leaving.unsaved().cloned()) || changed
    }

    /// Install a cached model projection without acknowledging any operation.
    /// Useful to a containing app that owns its model and for deterministic tests.
    pub fn rebuild_presentation(&mut self, mut view: View, unsaved: Option<UnsavedForm>) -> bool {
        if self.actor_failed {
            view.notice = if self.worker_notice {
                Some(crate::localization::text(WORKER_STOPPED).into())
            } else {
                self.view.notice.clone().or(view.notice)
            };
        }
        // Action IDs have room for a bounded 128-byte service resource
        // name and its operation prefix.
        if view.title.len() > 4096
            || view
                .notice
                .as_ref()
                .is_some_and(|notice| notice.len() > 4096)
            || view.rows.len() > 128
            || view.rows.iter().any(|r| {
                r.label.len() > 4096
                    || r.id.len() > 128
                    || r.action_id.as_ref().is_some_and(|id| id.len() > 256)
                    || matches!(&r.kind, RowKind::Dropdown(dropdown)
                    if dropdown.options.len() > crate::dropdown::MAX_OPTIONS
                        || dropdown.placeholder.len() > 4096
                        || dropdown.options.iter().any(|option| {
                            option.label.len() > 4096 || option.id.len() > 256
                        }))
            })
        {
            return false;
        }
        let question_changed = self.leaving.refresh_language_with_unsaved(unsaved);
        if view == self.view {
            return question_changed;
        }
        self.install_view(view);
        true
    }

    fn install_view(&mut self, view: View) {
        self.personal = None;
        let before: BTreeMap<_, _> = self
            .layout()
            .into_iter()
            .map(|(i, r)| (self.view.rows[i].id.clone(), (self.view.rows[i].clone(), r)))
            .collect();
        self.press_notice = None;
        let previous = std::mem::replace(&mut self.view, view);
        // A stroke in progress belongs to the rows it was stroked over; a
        // refresh that keeps them keeps it, different rows start afresh.
        if !previous
            .rows
            .iter()
            .map(|row| &row.id)
            .eq(self.view.rows.iter().map(|row| &row.id))
        {
            self.reset_wheel();
        }
        // Retire the numbers of bindings this view changed now, so a binding
        // that changes and changes back before the next table is still new.
        self.reconcile_commands();
        self.install_fields(Some(&previous));
        self.sync_scroll();
        let now = Instant::now();
        for (index, rect) in self.layout() {
            let row = &self.view.rows[index];
            if row.kind.control()
                && !before.get(&row.id).is_some_and(|(old, old_rect)| {
                    *old_rect == rect
                        && old.id == row.id
                        && old.action_id == row.action_id
                        && old.personal == row.personal
                        && old.label == row.label
                        && old.enabled == row.enabled
                        && std::mem::discriminant(&old.kind) == std::mem::discriminant(&row.kind)
                })
            {
                self.unstable.insert(row.id.clone(), now);
                if self.pressed.as_ref() == Some(&row.id) {
                    self.pressed = None;
                }
                // A selection dragged in an editor that moved ends here; its
                // text, selection and any paste it asked for stay.
                if let Some(field) = self.fields.get_mut(&row.id) {
                    field.pointer_release();
                }
                if let Some(number) = self.numbers.get_mut(&row.id) {
                    number.field_mut().pointer_release();
                }
            }
        }
        self.unstable
            .retain(|id, _| self.view.rows.iter().any(|r| &r.id == id));
        if self.picker.as_ref().is_some_and(|(id, _)| {
            !self
                .view
                .rows
                .iter()
                .any(|row| &row.id == id && row.enabled && matches!(row.kind, RowKind::Picker(_)))
        }) {
            self.picker = None;
        }
        // A list whose answers changed under it closes rather than choose
        // something other than what the person was looking at.
        if self.dropdown.as_ref().is_some_and(|(id, _)| {
            let now = self.view.rows.iter().find(|row| &row.id == id);
            let was = previous.rows.iter().find(|row| &row.id == id);
            !now.is_some_and(|row| {
                row.enabled
                    && matches!(row.kind, RowKind::Dropdown(_))
                    && was.is_some_and(|was| was.kind == row.kind)
            })
        }) {
            self.dropdown = None;
        }
        if self.pressed.as_ref().is_some_and(|id| {
            !self
                .layout()
                .iter()
                .any(|(i, _)| &self.view.rows[*i].id == id)
        }) {
            self.pressed = None;
        }
    }
    /// When the next row that just moved may be pressed again.
    pub fn next_settle(&self) -> Option<Duration> {
        self.unstable
            .values()
            .map(|at| (*at + Duration::from_millis(500)).saturating_duration_since(Instant::now()))
            .min()
    }
    pub fn notice_text(&self) -> Option<&str> {
        self.press_notice.or(self.view.notice.as_deref())
    }
    pub fn notice_layout(&self) -> Option<(Rect, Vec<String>)> {
        let margin = self.current_style().side_margin();
        let padding = theme::notice_padding();
        let inset = theme::notice_inset();
        self.notice_text().map(|notice| {
            let lines = self.wrapped(notice, self.width - margin * 2 - padding * 2);
            let height =
                (theme::line_height() * lines.len() as i32 + inset * 2).min(self.height / 3);
            (
                Rect::new(
                    margin,
                    self.height - height - inset,
                    self.width - margin * 2,
                    height,
                ),
                lines,
            )
        })
    }
    pub fn content_bottom(&self) -> i32 {
        let inset = theme::notice_inset();
        self.notice_layout()
            .map_or(self.height - theme::track_inset(), |(r, _)| r.y - inset)
    }
    /// One wrapping algorithm is used for measurement, painting and hit
    /// geometry, at the size the rows are drawn in. A long unbroken word is
    /// split only at UTF-8 character boundaries.
    pub fn wrapped(&self, value: &str, width: i32) -> Vec<String> {
        crate::shared::text::wrap(&self.text, value, width, theme::body_pixels())
    }
    pub fn wrapped_row(&self, row: &Row, width: i32) -> Vec<String> {
        if row.kind == RowKind::GroupHeading {
            crate::shared::text::wrap(&self.text, &row.label, width, theme::group_heading_pixels())
        } else {
            self.wrapped(&row.label, width)
        }
    }
    pub fn line_of(row: &Row) -> i32 {
        if row.kind == RowKind::GroupHeading {
            theme::group_heading_line_height()
        } else {
            theme::line_height()
        }
    }
    pub fn role(&self, index: usize) -> &'static str {
        let row = &self.view.rows[index];
        if row.kind == RowKind::Heading
            && self.view.rows[..index]
                .iter()
                .any(|above| above.kind == RowKind::GroupHeading)
        {
            HEADING_IN_GROUP_ROLE
        } else {
            row.kind.role()
        }
    }
    fn measurements(&self) -> Ref<'_, Measurements> {
        let room = (self.content_bottom() - self.current_style().content_top()).max(1);
        let metrics = vec![
            crate::shared::field_input::Metrics::layout_key(&self.text) as i32,
            self.text.scale(),
            self.width,
            self.current_style().side_margin(),
            theme::row_padding(),
            theme::choice_inset(),
            theme::body_pixels().to_bits() as i32,
            theme::heading_pixels().to_bits() as i32,
            theme::line_height(),
            theme::text_row_extra(),
            theme::heading_row_extra(),
            theme::button_row_extra(),
            theme::field_row_extra(),
            theme::group_heading_pixels().to_bits() as i32,
            theme::group_heading_row_extra(),
            room,
            theme::row_gap(),
        ];
        let raw = self.scroll.offset();
        let mut cache = self.measurements.borrow_mut();
        if cache.source_offset != raw {
            cache.source_offset = raw;
            cache.offset = raw;
        }
        let anchor = cache.anchor();
        let rewrap = cache.metrics.get(..15) != Some(&metrics[..15]);
        let mut changed = cache.metrics != metrics || cache.rows.len() != self.view.rows.len();
        let mut start = 0;
        for (index, row) in self.view.rows.iter().enumerate() {
            let kind = match row.kind {
                RowKind::Text => 0,
                RowKind::Heading => 1,
                RowKind::Button => 2,
                RowKind::Choice(_) => 3,
                RowKind::Field(_) => 4,
                RowKind::Picker(_) => 5,
                RowKind::Number(_) => 6,
                RowKind::Dropdown(_) => 7,
                RowKind::Check(_) => 8,
                RowKind::GroupHeading => 9,
                RowKind::Warning => 10,
            };
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            row.label.hash(&mut hash);
            let key = (kind, row.indent, row.label.len(), hash.finish());
            let lines = if !rewrap && cache.rows.get(index).is_some_and(|old| old.key == key) {
                cache.rows[index].lines
            } else {
                changed = true;
                cache.measured += 1;
                self.wrapped_row(row, self.label_width(row)).len()
            };
            let extra = match kind {
                0 => theme::text_row_extra(),
                1 => theme::heading_row_extra(),
                2 | 3 | 8 | 10 => theme::button_row_extra(),
                9 => theme::group_heading_row_extra(),
                _ => theme::field_row_extra(),
            };
            let lead = if index > 0 && Self::starts_a_radio_group(&self.view.rows[index - 1], row) {
                theme::text_row_extra()
            } else {
                0
            };
            let height = lines as i32 * Self::line_of(row) + extra + lead;
            let units = if (kind <= 1 || kind == 10) && height > room {
                lines.max(1)
            } else {
                1
            };
            let measured = MeasuredRow {
                key,
                lines,
                height,
                lead,
                start,
                units,
            };
            start += units;
            if index < cache.rows.len() {
                cache.rows[index] = measured;
            } else {
                cache.rows.push(measured);
            }
        }
        cache.rows.truncate(self.view.rows.len());
        if changed {
            cache.offset = cache.rows.get(anchor.0).map_or(start, |row| {
                row.start + anchor.1.min(row.units.saturating_sub(1))
            });
        }
        cache.metrics = metrics;
        drop(cache);
        self.measurements.borrow()
    }
    pub fn label_height(&self, row: &Row) -> i32 {
        if let Some(index) = self
            .view
            .rows
            .iter()
            .position(|candidate| std::ptr::eq(candidate, row))
        {
            return self.measurements().rows[index].lines as i32 * Self::line_of(row);
        }
        self.wrapped_row(row, self.label_width(row)).len() as i32 * Self::line_of(row)
    }
    fn starts_a_radio_group(before: &Row, row: &Row) -> bool {
        matches!(before.kind, RowKind::Choice(_))
            && matches!(row.kind, RowKind::Choice(_))
            && before.group.is_some()
            && row.group.is_some()
            && before.group != row.group
    }
    /// Horizontal indent in pixels: each level shifts by `theme::choice_inset()` so a dependent
    /// row's mark aligns under the parent row's label.
    pub fn indent(row: &Row) -> i32 {
        i32::from(row.indent) * theme::choice_inset()
    }
    fn label_width(&self, row: &Row) -> i32 {
        let lead = if row.kind.marked() || row.kind == RowKind::Warning {
            theme::choice_inset()
        } else {
            0
        };
        self.width
            - self.current_style().side_margin() * 2
            - Self::indent(row)
            - theme::row_padding() * 2
            - lead
    }
    #[cfg(test)]
    fn row_height(&self, row: &Row) -> i32 {
        self.label_height(row)
            + match row.kind {
                RowKind::Text => theme::text_row_extra(),
                RowKind::Heading => theme::heading_row_extra(),
                RowKind::GroupHeading => theme::group_heading_row_extra(),
                RowKind::Button | RowKind::Choice(_) | RowKind::Check(_) | RowKind::Warning => {
                    theme::button_row_extra()
                }
                _ => theme::field_row_extra(),
            }
    }
    /// Ordinary rows are whole units; an oversized reading has one per line.
    pub fn extent(&self) -> Extent {
        let cache = self.measurements();
        let room = cache.metrics[15];
        let mut used = 0;
        let mut fit = 0;
        for row in cache.rows.iter().rev() {
            if used + row.height <= room {
                used += row.height + theme::row_gap();
                fit += row.units;
            } else {
                if row.units > 1 {
                    let extra = row.height - row.lines as i32 * theme::line_height();
                    fit += ((room - used - extra).max(0) / theme::line_height()) as usize;
                }
                break;
            }
        }
        Extent::new(cache.total(), fit.max(1))
    }
    fn sync_scroll(&mut self) {
        let offset = self.measurements().offset;
        let extent = self.extent();
        self.scroll.set(offset, extent);
        let mut cache = self.measurements.borrow_mut();
        cache.source_offset = self.scroll.offset();
        cache.offset = self.scroll.offset();
    }
    pub(crate) fn content_viewport(&self) -> Rect {
        let top = self.current_style().content_top();
        Rect::new(
            self.current_style().side_margin(),
            top,
            self.width - self.current_style().side_margin() * 2,
            (self.content_bottom() - top).max(0),
        )
    }
    pub(crate) fn visible_rect(&self, rect: Rect) -> Rect {
        rect.intersect(self.content_viewport())
    }
    pub fn scrollbar(&self) -> Scrollbar {
        let top = self.current_style().content_top();
        let track = Rect::new(
            self.width - theme::track_inset(),
            top,
            theme::track_width(),
            (self.content_bottom() - top).max(1),
        );
        let offset = self.measurements().offset;
        ScrollView::at(offset).bar(track, self.extent())
    }
    pub fn layout(&self) -> Vec<(usize, Rect)> {
        let margin = self.current_style().side_margin();
        let furthest = self.extent().furthest();
        let cache = self.measurements();
        let offset = cache.offset.min(furthest);
        let first = cache
            .rows
            .partition_point(|row| row.start <= offset)
            .saturating_sub(1);
        let mut y = self.current_style().content_top();
        let bottom = self.content_bottom();
        let mut layout = Vec::new();
        for (index, row) in cache.rows.iter().enumerate().skip(first) {
            if index == first && row.units > 1 {
                y -= (offset - row.start) as i32 * theme::line_height();
            }
            if y >= bottom || (y + row.height > bottom && row.units == 1) {
                break;
            }
            let indent = Self::indent(&self.view.rows[index]);
            layout.push((
                index,
                Rect::new(
                    margin + indent,
                    y + row.lead,
                    self.width - margin * 2 - indent,
                    row.height - row.lead,
                ),
            ));
            y += row.height + theme::row_gap();
        }
        layout
    }
    pub fn number_style(&self) -> NumberStyle {
        let palette = (self.current_style().palette)();
        NumberStyle::standard().with_field(crate::shared::controls::FieldStyle {
            size: theme::body_pixels(),
            ..palette.field
        })
    }
    pub fn number_layout(&self, row: &Row, rect: Rect) -> Option<number_field::Layout> {
        let number = self.numbers.get(&row.id)?;
        Some(number_field::Layout::new(
            self.field_box(row, rect),
            &self.text,
            &number.format(),
            &self.number_style(),
        ))
    }
    fn focused_number(&self) -> Option<String> {
        let id = self.focus.as_ref()?;
        let (index, _) = self
            .layout()
            .into_iter()
            .find(|(index, _)| &self.view.rows[*index].id == id)?;
        let row = &self.view.rows[index];
        (matches!(row.kind, RowKind::Number(_))
            && self.editable(row)
            && self.numbers.contains_key(id))
        .then(|| id.clone())
    }
    fn number_edited(&mut self, id: String) {
        if let Some(number) = self.numbers.get(&id) {
            let value = number.text().to_owned();
            self.send(Action::Edit { id, value });
        }
    }
    pub(crate) fn focus_row(&mut self, id: String) {
        if let Some(left) = self.focus.clone().filter(|left| *left != id) {
            if let Some(number) = self.numbers.get_mut(&left) {
                number.commit();
                self.number_edited(left);
            }
        }
        self.focus = Some(id);
    }
    pub fn wheel_number(&mut self, x: f64, y: f64, notches: i32) -> bool {
        // The form behind **Save changes?** stays as the question found it.
        let Some(index) = self.hit(x, y).filter(|_| !self.leaving.asking()) else {
            return false;
        };
        let row = self.view.rows[index].clone();
        let Some(rect) = self
            .layout()
            .into_iter()
            .find(|(i, _)| *i == index)
            .map(|(_, r)| r)
        else {
            return false;
        };
        if !self.enabled(&row)
            || self
                .number_layout(&row, rect)
                .is_none_or(|layout| layout.hit(x, y).is_none())
        {
            return false;
        }
        if let Some(number) = self.numbers.get_mut(&row.id) {
            number.wheel(notches);
            self.number_edited(row.id);
        }
        true
    }
    pub const HIT_TEST: WidgetSource = widget_source!(HitTest);
    pub fn hit(&self, x: f64, y: f64) -> Option<usize> {
        self.layout()
            .into_iter()
            .find(|(_, r)| r.holds(x, y))
            .map(|(i, _)| i)
    }
    /// Unlike [`Self::enabled`], ignores the post-move pointer guard so keyboard typing and
    /// already-requested pastes still reach the aimed editor.
    fn editable(&self, row: &Row) -> bool {
        row.enabled && !self.close_waiting
    }
    pub fn enabled(&self, row: &Row) -> bool {
        row.enabled
            && !self.close_waiting
            && !self.unstable.contains_key(&row.id)
            && (!(row.kind.pressable() || matches!(row.kind, RowKind::Dropdown(_)))
                || (self.busy.is_none() && self.deferred_edits.is_empty()))
    }
    pub fn state(&self, row: &Row) -> ButtonState {
        ButtonState::from_pointer(
            self.enabled(row),
            self.pointer
                .and_then(|(x, y)| self.hit(x, y))
                .is_some_and(|i| self.view.rows[i].id == row.id),
            self.pressed.as_deref() == Some(&row.id),
        )
    }
    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        if let Some(question) = self.leaving.question() {
            return question.hovered().map(|answer| question.state(answer));
        }
        let i = self.pointer.and_then(|(x, y)| self.hit(x, y))?;
        let row = &self.view.rows[i];
        row.kind.pressable().then(|| self.state(row))
    }
    pub(crate) fn send(&mut self, action: Action) {
        self.personal = None;
        self.press_notice = None;
        // Text edits may arrive while a bounded service read is outstanding.
        // Coalesce a full queue by field so the final keystroke is never lost.
        if self.deferred_activation.is_some() {
            if let Action::Edit { id, value } = action {
                self.deferred_edits.insert(id, value);
            }
            return;
        }
        if let Action::Edit { id, .. } = &action {
            self.deferred_edits.remove(id);
        }
        let activates = matches!(action, Action::Activate { .. });
        let serial = self.sequence + 1;
        match self.request.try_send((serial, action)) {
            Ok(()) => {
                self.sequence = serial;
                if activates {
                    self.busy = Some(serial);
                }
                self.wake_actor();
            }
            Err(mpsc::TrySendError::Full((serial, action))) => match action {
                Action::Edit { id, value } => {
                    self.deferred_edits.insert(id, value);
                }
                action @ Action::Activate { .. } => {
                    self.sequence = serial;
                    self.busy = Some(serial);
                    self.deferred_activation = Some((serial, action));
                }
            },
            Err(mpsc::TrySendError::Disconnected((_, action))) => {
                self.actor_failed = true;
                if let Action::Edit { id, value } = action {
                    self.deferred_edits.insert(id, value);
                }
            }
        }
    }
    pub const ACTION: WidgetSource = widget_source!(Action);
    pub(crate) fn activate(&mut self, index: usize) {
        if !self.layout().iter().any(|(i, _)| *i == index) {
            return;
        }
        let row = &self.view.rows[index];
        if row.personal || !self.enabled(row) {
            return;
        }
        let (id, pressable, action) = (
            row.id.clone(),
            row.kind.pressable(),
            row.action_id.clone().unwrap_or_else(|| row.id.clone()),
        );
        self.focus_row(id.clone());
        if let Some(number) = self.numbers.get_mut(&id) {
            let before = number.text().to_owned();
            number.commit();
            if number.text() != before {
                self.number_edited(id);
            }
        }
        if pressable {
            let fields = self.activation_fields();
            self.send(Action::Activate { id: action, fields });
        }
    }
    fn radio_key(&mut self, key: Key) -> Option<bool> {
        let backwards = match key {
            Key::Up | Key::Field(TextFieldKey::Left) => true,
            Key::Down | Key::Field(TextFieldKey::Right) => false,
            _ => return None,
        };
        let focus = self.focus.as_ref()?;
        let row = self.view.rows.iter().find(|row| &row.id == focus)?;
        let group = row
            .group
            .as_ref()
            .filter(|_| matches!(row.kind, RowKind::Choice(_)))?;
        let members: Vec<usize> = self
            .view
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row.group.as_ref() == Some(group)
                    && matches!(row.kind, RowKind::Choice(_))
                    && row.enabled
            })
            .map(|(index, _)| index)
            .collect();
        let Some(current) = members
            .iter()
            .position(|index| &self.view.rows[*index].id == focus)
        else {
            // Focus is not on an enabled member of this choice group.
            return None;
        };
        let next = if backwards {
            (current + members.len() - 1) % members.len()
        } else {
            (current + 1) % members.len()
        };
        let index = members[next];
        if !self.enabled(&self.view.rows[index]) {
            // The last choice is still being carried out, or the row only
            // just changed: the keys stay in the group, and the arrow waits
            // for the next press, as a press on a row would.
            return Some(true);
        }
        if !self.layout().iter().any(|(i, _)| *i == index) {
            self.scroll_to(index);
        }
        if !matches!(self.view.rows[index].kind, RowKind::Choice(true)) {
            self.activate(index);
        }
        self.focus_row(self.view.rows[index].id.clone());
        Some(true)
    }
    /// Every button, including Save on close, receives settled number text.
    pub(crate) fn activation_fields(&mut self) -> BTreeMap<String, String> {
        for number in self.numbers.values_mut() {
            number.commit();
        }
        self.fields
            .iter()
            .map(|(id, field)| (id.clone(), field.text().into()))
            .chain(
                self.numbers
                    .iter()
                    .map(|(id, number)| (id.clone(), number.text().into())),
            )
            .collect()
    }

    pub fn field_start(&self, id: &str) -> usize {
        let Some(field) = self.fields.get(id) else {
            return 0;
        };
        let prefix = &field.text()[..field.caret()];
        prefix
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(prefix.len()))
            .find(|i| self.text.measure(&prefix[*i..], 14.0) < self.width - 72)
            .unwrap_or(0)
    }
    pub fn press(&mut self, x: f64, y: f64) -> bool {
        self.personal = None;
        self.reset_wheel();
        if self.close_waiting {
            return true;
        }
        if let Some(question) = self.leaving.question_mut() {
            question.pointer_moved(Some(whole(x, y)));
            question.press();
            return true;
        }
        if let Some(handled) = self.picker_press(x, y) {
            return handled;
        }
        if let Some(handled) = self.dropdown_press(x, y) {
            return handled;
        }
        self.sync_scroll();
        let (bar, extent) = (self.scrollbar(), self.extent());
        if self.scroll.press(bar, x, y, extent) {
            self.pressed = None;
            return true;
        }
        if let Some(i) = self.hit(x, y) {
            let row = self.view.rows[i].clone();
            if self.enabled(&row) {
                self.focus_row(row.id.clone());
                self.pressed = Some(row.id.clone());
                self.begin_personal_press(i, false);
                let arrow = self
                    .layout()
                    .into_iter()
                    .find(|(index, _)| *index == i)
                    .and_then(|(_, rect)| self.number_layout(&row, rect))
                    .and_then(|layout| layout.hit(x, y));
                if let Some(part @ (Part::Up | Part::Down)) = arrow {
                    if let Some(number) = self.numbers.get_mut(&row.id) {
                        number.press(part);
                    }
                    self.number_edited(row.id.clone());
                }
                if row.kind.is_field() {
                    let start = self.field_start(&row.id);
                    let field = self.fields.get_mut(&row.id).unwrap();
                    field.place_caret(
                        self.text
                            .index_at_offset(&field.text()[start..], 14.0, (x - 30.0) as i32)
                            + start,
                        false,
                    );
                }
            }
        }
        true
    }
    pub fn release(&mut self, x: f64, y: f64) -> bool {
        if self.close_waiting {
            return true;
        }
        if let Some(question) = self.leaving.question_mut() {
            question.pointer_moved(Some(whole(x, y)));
            if let question::Outcome::Answered(answer) = question.release() {
                self.answer_leaving(answer);
            }
            return true;
        }
        self.picker_release();
        if self.scroll.release() {
            return true;
        }
        if let Some(id) = self.pressed.take() {
            if let Some(i) = self.hit(x, y).filter(|i| self.view.rows[*i].id == id) {
                if self.view.rows[i].personal {
                    self.release_personal_press(i);
                } else {
                    self.activate(i);
                }
            }
        }
        true
    }
    pub fn pointer_moved(&mut self, x: f64, y: f64) -> bool {
        self.pointer = Some((x, y));
        if let Some(question) = self.leaving.question_mut() {
            question.pointer_moved(Some(whole(x, y)));
            return true;
        }
        self.picker_hover(Some((x, y)));
        self.dropdown_hover(Some((x, y)));
        if self.scroll.held() {
            self.sync_scroll();
            let (bar, extent) = (self.scrollbar(), self.extent());
            self.scroll.drag(bar, x, y, extent);
        }
        true
    }
    pub fn pointer_left(&mut self) -> bool {
        self.pointer = None;
        if self.pressed.is_some() {
            self.personal = None;
        }
        self.pressed = None;
        self.picker_hover(None);
        true
    }
    pub fn typing_here(&mut self, _: bool) -> bool {
        true
    }
    pub fn keyboard_left(&mut self) -> bool {
        self.personal = None;
        self.pressed = None;
        true
    }
    pub fn resized(&mut self, width: i32, height: i32) {
        self.personal = None;
        self.pressed = None;
        self.width = width.clamp(240, 2048);
        self.height = height.clamp(160, 1600);
        self.sync_scroll();
        self.lay_out_question();
    }

    pub fn request_close(&mut self) -> bool {
        if self.leaving.asking() || self.close_waiting {
            return false;
        }
        if self.pending() || self.actor_failed {
            self.close_waiting = true;
            self.pressed = None;
            self.picker = None;
            self.dropdown = None;
            return false;
        }
        !self.ask_to_leave()
    }

    #[must_use]
    pub fn save_in_progress(&self) -> bool {
        self.pending() && !self.actor_failed && !self.actor_done.load(Ordering::Acquire)
    }

    /// Unsaved settings the last answer reported, or an unavailable model
    /// whose unacknowledged edits cannot be safely discarded implicitly.
    /// Nothing once the enclosing window's close was answered **Don't save**.
    #[must_use]
    pub fn has_unsaved_settings(&self) -> bool {
        !self.parent_discarded
            && (self.leaving.unsaved().is_some()
                || self.actor_failed
                || (self.actor_done.load(Ordering::Acquire) && self.pending()))
    }

    /// Records that the enclosing window's close was answered **Don't save**: the model keeps its
    /// draft until close, and the form reports nothing unsaved until [`App::cancel_parent_close`]
    /// so the window is not re-prompted.
    pub fn discard_before_parent_close(&mut self) {
        self.parent_discarded = true;
    }

    pub fn cancel_parent_close(&mut self) {
        self.parent_discarded = false;
    }

    /// Press the model's existing save action for an enclosing window. The
    /// enclosing window owns its question; this starts no second close flow.
    pub fn save_before_parent_close(&mut self) {
        if self.actor_failed || self.actor_done.load(Ordering::Acquire) {
            self.actor_failed = true;
            self.keep_worker_notice();
            return;
        }
        let Some(save) = self.leaving.unsaved().map(|u| u.save.clone()) else {
            return;
        };
        if self.pending() {
            return;
        }
        let fields = self.activation_fields();
        self.send(Action::Activate { id: save, fields });
    }

    fn pending(&self) -> bool {
        self.sequence > self.acknowledged
            || !self.deferred_edits.is_empty()
            || self.deferred_activation.is_some()
    }

    fn ask_to_leave(&mut self) -> bool {
        if self.leaving.ask() {
            self.pressed = None;
            self.picker = None;
            self.dropdown = None;
            self.lay_out_question();
            return true;
        }
        false
    }

    pub fn take_close(&mut self) -> bool {
        self.leaving.take_close()
    }

    fn lay_out_question(&mut self) {
        let window = Rect::new(0, 0, self.width, self.height);
        if let Some(question) = self.leaving.question_mut() {
            question.lay_out(window, &self.text);
        }
    }

    pub(crate) fn answer_leaving(&mut self, answer: Unsaved) {
        self.leaving.answered();
        match answer {
            Unsaved::Cancel => {}
            Unsaved::Discard => self.leaving.may_close(),
            Unsaved::Save => {
                let Some(save) = self.leaving.unsaved().map(|unsaved| unsaved.save.clone()) else {
                    self.leaving.may_close();
                    return;
                };
                // The save row is pressed on the person's behalf even when it
                // is greyed out: a model that cannot save what was typed
                // refuses in its notice, which says why the window stayed.
                let fields = self.activation_fields();
                self.send(Action::Activate { id: save, fields });
                self.leaving.saving(self.sequence);
            }
        }
    }

    fn question_key(&mut self, key: Key, modifiers: TextFieldModifiers) -> bool {
        let (key, modifiers) = match key {
            Key::Enter => (keys::Key::Enter, modifiers),
            Key::Escape => (keys::Key::Escape, modifiers),
            Key::Tab(backwards) => (
                keys::Key::Tab,
                TextFieldModifiers {
                    shift: backwards,
                    ..modifiers
                },
            ),
            Key::Up => (keys::Key::Left, modifiers),
            Key::Down => (keys::Key::Right, modifiers),
            _ => return true,
        };
        let Some(question) = self.leaving.question_mut() else {
            return false;
        };
        if let question::Outcome::Answered(answer) = question.key(key, modifiers) {
            self.answer_leaving(answer);
        }
        true
    }
    pub fn scroll_by(&mut self, rows: isize) -> bool {
        if let Some(handled) = self.picker_wheel(rows) {
            return handled;
        }
        if let Some(handled) = self.dropdown_wheel(rows) {
            return handled;
        }
        self.pressed = None;
        self.sync_scroll();
        let extent = self.extent();
        if !self.scroll.scroll_by(rows, extent) {
            // Pushing past either end keeps nothing for the way back.
            self.wheel_rows.reset();
        }
        true
    }
    /// Accumulates sub-row touchpad strokes across packets into whole rows as long as the pointer
    /// stays over the same form, list, calendar, or clock part.
    pub fn wheel(&mut self, wheel: Wheel) -> bool {
        if self.leaving.asking() {
            self.reset_wheel();
            return false;
        }
        let unit = f64::from(theme::row_height());
        let Some(destination) = self.wheel_destination() else {
            // Over an open picker or list but nothing it turns: no distance
            // is kept, and the form under it does not move.
            self.reset_wheel();
            let rows = wheel.distance(theme::WHEEL_ROWS, unit);
            return rows != 0 && self.scroll_by(rows);
        };
        if self.wheel_destination.as_ref() != Some(&destination) {
            self.wheel_rows.reset();
            self.wheel_destination = Some(destination);
        }
        let rows = self.wheel_rows.distance(wheel, theme::WHEEL_ROWS, unit);
        rows != 0 && self.scroll_by(rows)
    }
    /// Where a wheel turned now goes, or `None` over an open picker or list
    /// away from anything it turns.
    fn wheel_destination(&self) -> Option<WheelDestination> {
        if let Some((id, _)) = &self.picker {
            let (_, layout) = self.open_picker()?;
            let (x, y) = self.pointer?;
            if !layout.placed.holds(x, y) {
                return None;
            }
            // A picker larger than the window scrolls anywhere over it, as
            // the picker's own wheel does.
            if layout.scrolls() {
                return Some(WheelDestination::Picker(id.clone()));
            }
            if layout.calendar.holds(x, y) {
                return Some(WheelDestination::Calendar(id.clone()));
            }
            return layout
                .segments
                .iter()
                .find(|segment| {
                    Rect::new(
                        segment.value.x,
                        segment.up.y,
                        segment.value.width,
                        segment.down.bottom() - segment.up.y,
                    )
                    .holds(x, y)
                })
                .map(|segment| WheelDestination::Clock(id.clone(), segment.unit));
        }
        if let Some((id, _)) = &self.dropdown {
            let (_, _, list) = self.open_dropdown()?;
            let (x, y) = self.pointer?;
            return Rect::from(list.frame)
                .holds(x, y)
                .then(|| WheelDestination::List(id.clone()));
        }
        Some(WheelDestination::Form)
    }
    fn reset_wheel(&mut self) {
        self.wheel_rows.reset();
        self.wheel_destination = None;
    }
    pub(crate) fn scroll_to(&mut self, index: usize) {
        self.reset_wheel();
        self.sync_scroll();
        let offset = self
            .measurements()
            .rows
            .get(index)
            .map_or(usize::MAX, |row| row.start);
        let extent = self.extent();
        self.scroll.set(offset, extent);
    }
    pub fn key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        self.personal = None;
        self.reset_wheel();
        if self.close_waiting {
            if key == Key::Escape {
                self.close_waiting = false;
            }
            return true;
        }
        if self.leaving.asking() {
            return self.question_key(key, modifiers);
        }
        if let Some(handled) = self.picker_key(key, modifiers, typed) {
            return handled;
        }
        if let Some(handled) = self.dropdown_key(key, modifiers, typed) {
            return handled;
        }
        if let Some(id) = self.focused_number() {
            let stepped = match key {
                Key::Up => Some(keys::Key::Up),
                Key::Down => Some(keys::Key::Down),
                Key::PageUp => Some(keys::Key::PageUp),
                Key::PageDown => Some(keys::Key::PageDown),
                _ => None,
            };
            let number = self.numbers.get_mut(&id).expect("a focused number row");
            let answered = match (stepped, key) {
                (Some(stepped), _) => number.key(stepped).is_some(),
                (None, Key::Escape) => number.revert(),
                (None, Key::Character) if !modifiers.control && !modifiers.logo => {
                    typed.is_some_and(|typed| number.insert(typed))
                        || typed.is_some_and(|typed| !typed.is_empty())
                }
                (None, Key::Field(field_key)) => {
                    number.field_mut().key(field_key, modifiers);
                    true
                }
                _ => false,
            };
            if answered {
                self.number_edited(id);
                return true;
            }
        }
        // Escape belongs to the window around the form, which never closes
        // because of it.
        if key == Key::Escape {
            return false;
        }
        if let Some(handled) = self.radio_key(key) {
            return handled;
        }
        if matches!(key, Key::Tab(_) | Key::Up | Key::Down) {
            let candidates: Vec<_> = self
                .view
                .rows
                .iter()
                .enumerate()
                .filter(|(_, r)| r.kind.control() && self.enabled(r))
                .map(|(i, _)| i)
                .collect();
            if candidates.is_empty() {
                return false;
            }
            let current = candidates
                .iter()
                .position(|i| Some(&self.view.rows[*i].id) == self.focus.as_ref());
            let backwards = matches!(key, Key::Up | Key::Tab(true));
            let next = current.map_or(if backwards { candidates.len() - 1 } else { 0 }, |n| {
                if backwards {
                    (n + candidates.len() - 1) % candidates.len()
                } else {
                    (n + 1) % candidates.len()
                }
            });
            let index = candidates[next];
            self.focus_row(self.view.rows[index].id.clone());
            if !self.layout().iter().any(|(i, _)| *i == index) {
                self.scroll_to(index);
            }
            return true;
        }
        match key {
            Key::PageDown => return self.scroll_by(8),
            Key::PageUp => return self.scroll_by(-8),
            Key::Home => {
                self.scroll_to(0);
                return true;
            }
            Key::End => {
                self.scroll_to(self.view.rows.len());
                return true;
            }
            _ => {}
        }
        if let Some(index) = self
            .view
            .rows
            .iter()
            .position(|r| Some(&r.id) == self.focus.as_ref())
        {
            // A service notice may have moved the focused control offscreen.
            // Reveal it before accepting another edit or activation.
            if !self.layout().iter().any(|(i, _)| *i == index) {
                self.scroll_to(index);
                self.pressed = None;
                return true;
            }
            if key == Key::Enter {
                if self.view.rows[index].personal {
                    if modifiers == TextFieldModifiers::default() {
                        self.begin_personal_press(index, true);
                    }
                    return true;
                }
                let press = keys::KeyPress {
                    named: Some(keys::Key::Enter),
                    letter: None,
                    text: None,
                    modifiers,
                };
                self.table_key(&press, keys::Key::Enter.keysym(None));
                return true;
            }
            if !self.enabled(&self.view.rows[index]) {
                return true;
            }
            let id = self.view.rows[index].id.clone();
            if let Some(field) = self.fields.get_mut(&id) {
                match key {
                    Key::Field(key) => {
                        field.key(key, modifiers);
                    }
                    Key::Character if !modifiers.control && !modifiers.logo => {
                        if let Some(text) = typed {
                            field.insert(text);
                        }
                    }
                    _ => {}
                }
                let value = field.text().to_owned();
                self.send(Action::Edit { id, value });
                return true;
            }
        }
        false
    }
}

fn whole(x: f64, y: f64) -> (i32, i32) {
    (
        crate::shared::geom::whole_pixel(x),
        crate::shared::geom::whole_pixel(y),
    )
}

impl crate::shared::field_input::Host for App {
    fn text_field(&self) -> Option<crate::shared::field_input::View<'_>> {
        if self.leaving.asking() || self.picker.is_some() || self.dropdown.is_some() {
            return None;
        }
        let id = self.focus.as_ref()?;
        let (index, rect) = self
            .layout()
            .into_iter()
            .find(|(index, _)| &self.view.rows[*index].id == id)?;
        let row = &self.view.rows[index];
        if !self.editable(row) {
            return None;
        }
        if matches!(row.kind, RowKind::Number(_)) {
            return Some(crate::shared::field_input::View {
                field: self.numbers.get(id)?.field(),
                text: &self.text,
                area: self.number_layout(row, rect)?.content,
                size: self.number_style().field.size,
            });
        }
        if !row.kind.is_field() {
            return None;
        }
        Some(crate::shared::field_input::View {
            field: self.fields.get(id)?,
            text: &self.text,
            area: self.field_text_box(row, rect),
            size: theme::body_pixels(),
        })
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        if self.leaving.asking() || self.picker.is_some() || self.dropdown.is_some() {
            return false;
        }
        if let Some((i, rect)) = self.layout().into_iter().find(|(_, r)| r.holds(x, y)) {
            if self
                .picker_button(i, rect)
                .is_some_and(|button| button.holds(x, y))
            {
                return false;
            }
            let row = self.view.rows[i].clone();
            // A number row's line takes the press; its arrows are the
            // form's to step with.
            let on_line = match &row.kind {
                RowKind::Number(_) => self
                    .number_layout(&row, rect)
                    .is_some_and(|layout| layout.hit(x, y) == Some(Part::Text)),
                kind => kind.is_field(),
            };
            if self.enabled(&row) && on_line {
                self.focus_row(row.id);
                self.pressed = None;
                return true;
            }
        }
        false
    }
    fn text_field_mut(&mut self) -> Option<&mut Field> {
        if self.leaving.asking() || self.close_waiting {
            return None;
        }
        let id = self.focus.clone()?;
        if self.fields.contains_key(&id) {
            return self.fields.get_mut(&id);
        }
        self.numbers.get_mut(&id).map(NumberField::field_mut)
    }
    fn insert_field_text(&mut self, text: &str) -> bool {
        let Some(id) = self
            .focus
            .clone()
            .filter(|_| !self.leaving.asking() && !self.close_waiting)
        else {
            return false;
        };
        if let Some(number) = self.numbers.get_mut(&id) {
            return number.insert(text);
        }
        self.fields
            .get_mut(&id)
            .is_some_and(|field| field.insert(text))
    }
    fn prepare_text_key(&mut self) {
        if self.leaving.asking() || self.picker.is_some() || self.dropdown.is_some() {
            return;
        }
        let Some(id) = self.focus.as_ref() else {
            return;
        };
        let Some(index) = self.view.rows.iter().position(|row| &row.id == id) else {
            return;
        };
        let row = &self.view.rows[index];
        let editor = row.kind.is_field() || matches!(row.kind, RowKind::Number(_));
        // A reply that pushed the editor with the keys out of sight brings it
        // back for the key, which then edits it, instead of costing the key.
        if editor && self.editable(row) && !self.layout().iter().any(|(i, _)| *i == index) {
            self.scroll_to(index);
        }
    }
    fn pointer_blocked_at(&self, x: f64, y: f64) -> bool {
        if self.leaving.asking() || self.picker.is_some() || self.dropdown.is_some() {
            return false;
        }
        self.hit(x, y).is_some_and(|index| {
            let row = &self.view.rows[index];
            (row.kind.is_field() || matches!(row.kind, RowKind::Number(_)))
                && self.unstable.contains_key(&row.id)
        })
    }
    fn text_field_changed(&mut self) {
        if let Some(id) = self.focus.clone() {
            if let Some(field) = self.fields.get(&id) {
                let value = field.text().to_owned();
                self.send(Action::Edit { id, value });
            } else {
                self.number_edited(id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Receiver;

    #[test]
    fn model_refresh_reconciles_only_untouched_editors() {
        let (mut app, _) = unthreaded(
            vec![
                Row::field("page", "Page", "old"),
                Row::number("interval", "Interval", 5, (1, 3600), "s"),
            ],
            None,
        );
        app.focus = Some("page".into());
        let mut next = app.view.clone();
        next.rows[0].kind = RowKind::Field("new".into());
        next.rows[1].kind = RowKind::Number(NumberRow {
            value: 7,
            low: 1,
            high: 3600,
            unit: "s",
        });
        assert!(app.apply_reply((0, next.clone(), None)));
        assert_eq!(app.fields["page"].text(), "new");
        assert_eq!(app.numbers["interval"].text(), "7");
        assert_eq!(app.focus.as_deref(), Some("page"));
        app.fields.get_mut("page").unwrap().select_all();
        app.fields.get_mut("page").unwrap().insert("local");
        app.numbers
            .get_mut("interval")
            .unwrap()
            .field_mut()
            .set("007");
        next.rows[0].kind = RowKind::Field("external".into());
        next.rows[1].kind = RowKind::Number(NumberRow {
            value: 9,
            low: 1,
            high: 3600,
            unit: "s",
        });
        app.apply_reply((0, next, None));
        assert_eq!(app.fields["page"].text(), "local");
        assert_eq!(app.numbers["interval"].text(), "007");
        assert!(app.fields.get_mut("page").unwrap().undo());
        assert_eq!(app.fields["page"].text(), "new");
    }

    #[test]
    fn matching_edit_echo_preserves_selection_and_stale_replies_cannot_replace_input() {
        let (mut app, actions) = unthreaded(vec![Row::field("page", "Page", "old")], None);
        app.fields.get_mut("page").unwrap().set("typed");
        app.send(Action::Edit {
            id: "page".into(),
            value: "typed".into(),
        });
        let serial = actions.try_recv().unwrap().0;
        let mut echoed = app.view.clone();
        echoed.rows[0].kind = RowKind::Field("typed".into());
        app.fields.get_mut("page").unwrap().select_all();
        app.apply_reply((serial, echoed.clone(), None));
        assert_eq!(app.fields["page"].selected(), "typed");
        let mut stale = echoed.clone();
        stale.rows[0].kind = RowKind::Field("stale".into());
        app.apply_reply((serial - 1, stale, None));
        assert_eq!(app.fields["page"].text(), "typed");
        // An unsent edit must remain even if its text equals the old model.
        app.deferred_edits.insert("page".into(), "typed".into());
        echoed.rows[0].kind = RowKind::Field("external".into());
        app.apply_reply((serial, echoed, None));
        assert_eq!(app.fields["page"].selected(), "typed");
    }

    #[test]
    fn complete_long_addresses_reach_edit_and_activate_actions() {
        use crate::shared::field_input::{Clipboard, Host, Input};
        let address = format!("https://example.org/{}界", "a".repeat(300));
        let (mut app, actions) = unthreaded(
            vec![
                Row::field("address", "Address", "initial"),
                Row::button("add", "Add", true),
            ],
            None,
        );
        assert_eq!(app.fields["address"].text(), "initial");
        app.focus = Some("address".into());
        let mut input = Input::new(Clipboard::default());
        app.fields.get_mut("address").unwrap().select_all();
        assert!(input.key(
            &mut app,
            0x61,
            Some(&address),
            TextFieldModifiers::default()
        ));
        let (_, Action::Edit { value, .. }) = actions.try_recv().unwrap() else {
            panic!("edit");
        };
        assert_eq!(value, address);
        app.key(Key::Character, TextFieldModifiers::default(), Some("é"));
        let complete = format!("{address}é");
        assert_eq!(app.text_field().unwrap().field.text(), complete);
        let (_, Action::Edit { value, .. }) = actions.try_recv().unwrap() else {
            panic!("edit");
        };
        assert_eq!(value, complete);
        assert!(app.fields.get_mut("address").unwrap().undo());
        assert_eq!(app.fields["address"].text(), address);
        assert!(app.fields.get_mut("address").unwrap().insert("é"));
        app.activate(1);
        let (_, Action::Activate { fields, .. }) = actions.try_recv().unwrap() else {
            panic!("activate");
        };
        assert_eq!(fields["address"], complete);
        let multibyte = "界".repeat(300);
        app.busy = None;
        app.focus = Some("address".into());
        app.fields.get_mut("address").unwrap().select_all();
        assert!(app.key(
            Key::Character,
            TextFieldModifiers::default(),
            Some(&multibyte)
        ));
        assert_eq!(app.fields["address"].text(), multibyte);
        let (_, Action::Edit { value, .. }) = actions.try_recv().unwrap() else {
            panic!("multibyte edit");
        };
        assert_eq!(value, multibyte);
        let overlong = "a".repeat(2049);
        app.fields.get_mut("address").unwrap().select_all();
        assert!(input.key(
            &mut app,
            0x61,
            Some(&overlong),
            TextFieldModifiers::default()
        ));
        let (_, Action::Edit { value, .. }) = actions.try_recv().unwrap() else {
            panic!("overlong edit");
        };
        assert_eq!(value, overlong);
        app.activate(1);
        let (_, Action::Activate { fields, .. }) = actions.try_recv().unwrap() else {
            panic!("overlong activation");
        };
        assert_eq!(fields["address"], overlong);
        let refusal = "an address is at most 2048 bytes long";
        app.install_view(View {
            title: app.view.title.clone(),
            rows: vec![
                Row::field("address", "Address", "initial"),
                Row::button("add", "Add", true),
            ],
            notice: Some(refusal.into()),
        });
        assert_eq!(app.fields["address"].text(), overlong);
        assert_eq!(app.view.notice.as_deref(), Some(refusal));
    }

    #[test]
    fn ordinary_rows_use_mouse_selection_keyboard_replacement_and_undo() {
        use crate::shared::field_input::{Clipboard, Host, Input};
        let mut app = app(vec![Row::field("search", "Search", "é文 text")]);
        let (_, row) = app.layout()[0];
        let mut input = Input::new(Clipboard::default());
        input.focus(&mut app, true);
        assert!(input.press(
            &mut app,
            f64::from(row.x + theme::row_padding()),
            f64::from(row.bottom() - 10),
            false
        ));
        let view = app.text_field().unwrap();
        let x = view.area.x + view.text.caret_offset(view.field.text(), view.size, 5);
        assert!(input.motion(&mut app, f64::from(x)));
        input.release(&mut app);
        assert_eq!(app.fields["search"].selected(), "é文");
        assert!(input.key(&mut app, 0x51, Some("Q"), TextFieldModifiers::default()));
        assert_eq!(app.fields["search"].text(), "Q text");
        assert!(app.sequence > 0, "the edit was sent to the model");
        input.key(
            &mut app,
            0x7a,
            None,
            TextFieldModifiers {
                control: true,
                ..TextFieldModifiers::default()
            },
        );
        assert_eq!(app.fields["search"].text(), "é文 text");
    }

    use super::*;

    struct Reading(Vec<PathBuf>);
    impl Model for Reading {
        fn view(&self) -> View {
            View {
                title: String::new(),
                rows: Vec::new(),
                notice: None,
            }
        }
        fn action(&mut self, _: Action) {}
        fn refresh(&mut self) {}
        fn followed(&self) -> Vec<PathBuf> {
            self.0.clone()
        }
    }

    #[test]
    fn a_model_reading_files_is_refreshed_when_one_changes_and_not_on_a_timer() {
        let scratch = std::env::temp_dir().join(format!(
            "seeddesk-control-ui-followed-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&scratch);
        let status = scratch.join("state").join("status.json");
        let start = Instant::now();
        let mut refreshing = Refreshing::of(&Reading(vec![status.clone()]), start);
        assert!(
            refreshing.following.is_some(),
            "its file is followed, folder and all"
        );
        assert!(
            !refreshing.due(start + REFRESH_EVERY * 10),
            "nothing changed, however long it has been"
        );
        std::fs::create_dir_all(status.parent().unwrap()).unwrap();
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt nothing reads the file while the test writes
        // it; what is tested is that a write to it is noticed
        std::fs::write(&status, "{}").unwrap();
        // The kernel has announced the write by the time it returns.
        assert!(refreshing.due(start), "the write is a reason to read again");
        assert!(!refreshing.due(start), "and only once");
        let _ = std::fs::remove_dir_all(&scratch);

        let mut timed = Refreshing::of(&Reading(Vec::new()), start);
        assert!(timed.following.is_none());
        assert!(!timed.due(start + REFRESH_EVERY / 2));
        assert!(timed.due(start + REFRESH_EVERY));
        timed.refreshed(start + REFRESH_EVERY);
        assert!(!timed.due(start + REFRESH_EVERY + REFRESH_EVERY / 2));
        assert!(!timed.due_within(start + REFRESH_EVERY * 100, None));
        let active = Duration::from_millis(50);
        assert!(!timed.due_within(
            start + REFRESH_EVERY + active - Duration::from_millis(1),
            Some(active)
        ));
        assert!(timed.due_within(start + REFRESH_EVERY + active, Some(active)));
        assert_eq!(timed.next_wait(start + REFRESH_EVERY, None), None);
        assert_eq!(
            timed.next_wait(
                start + REFRESH_EVERY + Duration::from_millis(20),
                Some(active)
            ),
            Some(Duration::from_millis(30))
        );
        let watched = Refreshing::of(&Reading(vec![status]), start);
        assert!(watched.watcher_fd().is_some());
        assert_eq!(watched.next_wait(start, Some(REFRESH_EVERY)), None);
    }

    struct Quiet(View);
    impl Model for Quiet {
        fn view(&self) -> View {
            self.0.clone()
        }
        fn action(&mut self, _: Action) {}
        fn refresh(&mut self) {}
    }
    fn app(rows: Vec<Row>) -> App {
        let view = View {
            title: "Sprache & Region".into(),
            rows,
            notice: None,
        };
        App::new(
            Text::new().unwrap(),
            "Sprache & Region",
            Box::new(Quiet(view)),
            Box::new(|| {}),
            Style::WINDOW,
        )
    }
    fn unthreaded(rows: Vec<Row>, unsaved: Option<UnsavedForm>) -> (App, Receiver<(u64, Action)>) {
        let (request, actions) = mpsc::sync_channel(32);
        let app = App::from_view(
            Text::new().unwrap(),
            View {
                title: "Test".into(),
                rows,
                notice: None,
            },
            unsaved,
            Style::WINDOW,
            request,
            Arc::new(Shared::new(None)),
            Arc::new(AtomicBool::new(false)),
        );
        (app, actions)
    }

    #[test]
    fn the_arrows_move_the_choice_of_a_radio_group() {
        let view = |follow: &str| {
            vec![
                Row::choice("zoom", "Magnify the screen", true, true),
                Row::choice("pointer", "Follow pointer", follow == "pointer", true)
                    .in_group("follow"),
                Row::choice("focus", "Follow keyboard focus", follow == "focus", true)
                    .in_group("follow"),
                Row::choice("caret", "Follow text cursor", follow == "caret", true)
                    .in_group("follow"),
                Row::button("refresh", "Refresh", true),
            ]
        };
        let (mut app, actions) = unthreaded(view("focus"), None);
        app.focus = Some("focus".into());
        let key = |app: &mut App, key: Key, chosen: Option<&str>| {
            assert!(app.key(key, TextFieldModifiers::default(), None));
            match chosen {
                Some(chosen) => {
                    let (serial, Action::Activate { id, .. }) = actions.try_recv().unwrap() else {
                        panic!("an arrow in a radio group chooses");
                    };
                    assert_eq!(id, chosen);
                    let mut next = app.view.clone();
                    next.rows = view(chosen);
                    app.apply_reply((serial, next, None));
                }
                None => assert!(actions.try_recv().is_err(), "nothing was chosen"),
            }
            app.focus.clone().unwrap()
        };
        assert_eq!(key(&mut app, Key::Down, Some("caret")), "caret");
        assert_eq!(app.view.rows[3].kind, RowKind::Choice(true));
        assert_eq!(key(&mut app, Key::Down, Some("pointer")), "pointer");
        assert_eq!(key(&mut app, Key::Up, Some("caret")), "caret");
        assert_eq!(
            key(&mut app, Key::Field(TextFieldKey::Left), Some("focus")),
            "focus"
        );
        assert_eq!(
            key(&mut app, Key::Field(TextFieldKey::Right), Some("caret")),
            "caret"
        );

        assert!(app.key(Key::Down, TextFieldModifiers::default(), None));
        let (serial, _) = actions.try_recv().unwrap();
        assert_eq!(key(&mut app, Key::Down, None), "pointer");
        let mut next = app.view.clone();
        next.rows = view("pointer");
        app.apply_reply((serial, next, None));

        assert_eq!(key(&mut app, Key::Tab(false), None), "focus");
        app.focus = Some("zoom".into());
        assert_eq!(key(&mut app, Key::Down, None), "pointer");
        assert_eq!(app.view.rows[0].kind, RowKind::Choice(true));
    }

    /// A held palette press must do nothing if a service refresh rebinds that row—even with the
    /// same position, label, and settled movement guard—until a fresh press.
    #[test]
    fn a_held_palette_press_never_runs_a_rebound_form_action() {
        use crate::shared::commands::{Mode, Overlay};
        let set = |zone: &str| {
            Row::button("set-time", "Set date and time", true)
                .with_action(format!("set-time:{zone}"))
        };
        let (mut app, actions) =
            unthreaded(vec![Row::text("zone", "Time zone"), set("Old/Zone")], None);
        app.resized(640, 480);
        let mut overlay = Overlay::new().unwrap();
        overlay.open(Mode::Palette);
        let window = Rect::new(0, 0, 640, 480);
        let table = app.command_table();
        assert_eq!(table.commands.len(), 1);
        let old = table.commands[0].action;
        // The palette's first row: its 620-wide panel stands centred in the
        // window, its rows starting 84 pixels down.
        let (x, y) = (f64::from((640 - 620) / 2 + 20), 84.0 + 4.0);
        assert_eq!(overlay.pointer(&table, window, x, y, Some(true)), None);

        let mut view = app.view.clone();
        view.rows[1] = set("New/Zone");
        app.install_view(view);
        app.unstable.clear();
        let table = app.command_table();
        let new = table.commands[0].action;
        assert_ne!(new, old, "the rebound row is a different command");
        assert_eq!(overlay.pointer(&table, window, x, y, Some(false)), None);
        assert!(!app.run_table_command(old), "the old number runs nothing");
        assert!(actions.try_recv().is_err());

        overlay.pointer(&table, window, x, y, Some(true));
        let pressed = overlay.pointer(&table, window, x, y, Some(false));
        assert_eq!(pressed, Some(new));
        assert!(app.run_table_command(new));
        assert!(matches!(
            actions.try_recv(),
            Ok((_, Action::Activate { id, .. })) if id == "set-time:New/Zone"
        ));

        // Changing back is a new binding too, never the first number again,
        // and an unchanged refresh keeps the number it has.
        for zone in ["Old/Zone", "Old/Zone"] {
            let mut view = app.view.clone();
            view.rows[1] = set(zone);
            app.install_view(view);
        }
        let again = app.command_table().commands[0].action;
        assert!(again != old && again != new);
        let mut view = app.view.clone();
        view.rows[0].label = "Time zone: Old/Zone".into();
        app.install_view(view);
        assert_eq!(app.command_table().commands[0].action, again);
    }

    #[test]
    fn typing_and_a_requested_paste_reach_a_field_that_only_moved() {
        use crate::shared::field_input::{Clipboard, Input};
        let (mut app, actions) = unthreaded(
            vec![
                Row::text("status", "Ready"),
                Row::field("address", "Address", ""),
            ],
            None,
        );
        app.resized(400, 700);
        app.focus = Some("address".into());
        let mut input = Input::new(Clipboard::in_process());
        input.clipboard.serial(1);
        input.focus(&mut app, true);
        let now = Instant::now();
        input.poll(&mut app, now);
        let control = TextFieldModifiers {
            control: true,
            ..Default::default()
        };
        assert!(input.clipboard.copy("pasted ".into()));
        assert!(input.key(&mut app, u32::from(b'v'), None, control));

        let old = app.layout()[1].1;
        let mut view = app.view.clone();
        view.rows[0].label = "A longer asynchronous service message that wraps over several lines and moves the field below it.".into();
        app.install_view(view);
        assert!(app.unstable.contains_key("address"));
        let moved = app.layout()[1].1;
        assert_ne!(moved, old);
        input.poll(&mut app, now);
        assert_eq!(app.fields["address"].text(), "pasted ");
        for typed in ["h", "e", "r", "e"] {
            let symbol = u32::from(typed.as_bytes()[0]);
            assert!(input.key(&mut app, symbol, Some(typed), TextFieldModifiers::default()));
        }
        assert_eq!(app.fields["address"].text(), "pasted here");
        let edits: Vec<_> = actions
            .try_iter()
            .filter_map(|(_, action)| match action {
                Action::Edit { id, value } => Some((id, value)),
                _ => None,
            })
            .collect();
        assert_eq!(
            edits.last(),
            Some(&("address".to_owned(), "pasted here".to_owned()))
        );

        // The pointer stays guarded: a press on the moved field is taken but
        // places no caret and starts no selection.
        let caret = app.fields["address"].caret();
        let row = app.view.rows[1].clone();
        let area = app.field_text_box(&row, moved);
        assert!(input.press(
            &mut app,
            f64::from(area.x + 1),
            f64::from(area.y + 2),
            false
        ));
        assert_eq!(app.fields["address"].caret(), caret);
        assert!(!app.fields["address"].dragging());

        assert!(input.key(&mut app, u32::from(b'v'), None, control));
        let mut view = app.view.clone();
        view.rows.pop();
        app.install_view(view);
        input.poll(&mut app, now);
        assert!(!app.fields.contains_key("address"));
    }

    #[test]
    fn the_first_key_for_an_editor_pushed_out_of_sight_types_into_it() {
        use crate::shared::field_input::{Clipboard, Input};
        let mut rows: Vec<_> = (0..4)
            .map(|i| Row::text(&format!("text-{i}"), "Status"))
            .collect();
        rows.push(Row::field("name", "Name", ""));
        let (mut app, _actions) = unthreaded(rows, None);
        app.resized(400, 320);
        app.focus = Some("name".into());
        assert!(app.layout().iter().any(|(i, _)| *i == 4));
        let mut input = Input::new(Clipboard::in_process());
        input.focus(&mut app, true);
        input.poll(&mut app, Instant::now());
        let mut view = app.view.clone();
        view.notice = Some("Die Berechtigung wurde verweigert oder abgebrochen. Es wurde keine Änderung bestätigt.".into());
        app.install_view(view);
        assert!(!app.layout().iter().any(|(i, _)| *i == 4));
        input.poll(&mut app, Instant::now());
        assert!(input.key(
            &mut app,
            u32::from(b'x'),
            Some("x"),
            TextFieldModifiers::default()
        ));
        assert_eq!(app.fields["name"].text(), "x", "applied exactly once");
        assert!(app.layout().iter().any(|(i, _)| *i == 4));
    }

    #[test]
    fn current_focus_geometry_uses_the_actual_row_and_reports_hidden_targets() {
        let rows = (0..40)
            .map(|i| Row::button(format!("row-{i}"), "Same label", true))
            .collect();
        let (mut app, _actions) = unthreaded(rows, None);
        app.width = 800;
        app.height = 300;
        app.focus = Some("row-0".into());
        let geometry = crate::inspect::focus_geometry(&app).unwrap();
        assert_eq!(geometry.target, "row-0");
        assert!(geometry.rectangle.is_some());
        assert!(!geometry.offscreen);
        app.focus = Some("row-39".into());
        let hidden = crate::inspect::focus_geometry(&app).unwrap();
        assert_eq!(hidden.target, "row-39");
        assert!(hidden.rectangle.is_none());
        assert!(hidden.offscreen);
        app.focus = Some("gone".into());
        assert_eq!(
            crate::inspect::focus_geometry(&app).unwrap(),
            seeddesk_ui::accessibility::geometry::FocusGeometry::default()
        );
    }

    #[test]
    fn an_open_form_resolves_theme_geometry_without_replacing_its_original_style() {
        thread_local! { static DIMENSIONS: std::cell::Cell<(i32, i32)> = const { std::cell::Cell::new((20, 0)) }; }
        fn themed() -> Style {
            let (margin, radius) = DIMENSIONS.with(std::cell::Cell::get);
            Style {
                margin,
                radius,
                ..Style::WINDOW
            }
        }
        let (form, _requests) = unthreaded(vec![Row::text("status", "Ready")], None);
        let form = form.with_theme_style(themed);
        let before = form.layout()[0].1;
        DIMENSIONS.with(|held| held.set((48, 9)));
        let after = form.layout()[0].1;
        assert_eq!(
            after.x - before.x,
            seeddesk_ui::appearance::metric(48) - seeddesk_ui::appearance::metric(20)
        );
        assert_eq!(
            form.current_style().corner(),
            seeddesk_ui::appearance::metric(9)
        );
        assert_eq!(form.style.radius, Style::WINDOW.radius);
        assert_eq!(form.style.margin, Style::WINDOW.margin);
        DIMENSIONS.with(|held| held.set((20, 0)));
    }

    #[test]
    fn the_latest_unpolled_snapshot_applies_its_view_unsaved_state_and_acknowledgement() {
        let (mut app, _actions) = unthreaded(vec![], None);
        app.sequence = 4;
        app.busy = Some(3);
        let wakes = std::cell::Cell::new(0);
        for serial in 0..=4 {
            publish(
                &app.replies,
                (
                    serial,
                    View {
                        title: format!("Snapshot {serial}"),
                        rows: vec![Row::button("save", "Save", true)],
                        notice: Some(format!("Notice {serial}")),
                    },
                    (serial == 4).then(|| UnsavedForm {
                        what: "latest edits".into(),
                        save: "save".into(),
                    }),
                ),
                &|| wakes.set(wakes.get() + 1),
            );
        }
        assert_eq!(wakes.get(), 5);
        assert!(app.poll());
        assert_eq!(app.view.title, "Snapshot 4");
        assert_eq!(app.view.notice.as_deref(), Some("Notice 4"));
        assert_eq!(app.leaving.unsaved().unwrap().what, "latest edits");
        assert_eq!(app.busy, None);
        assert!(app.replies.lock().is_none());
        assert!(
            !app.request_close(),
            "the latest dirty state requires a close question"
        );
        assert!(app.leaving.asking());
    }

    fn dirty() -> Option<UnsavedForm> {
        Some(UnsavedForm {
            what: "test settings".into(),
            save: "save".into(),
        })
    }

    fn reply(app: &mut App, serial: u64, unsaved: Option<UnsavedForm>) {
        publish(&app.replies, (serial, app.view.clone(), unsaved), &|| {});
        app.poll();
    }

    #[test]
    fn a_parent_save_uses_the_existing_action_without_a_second_close_question() {
        let (mut app, actions) = unthreaded(
            vec![
                Row::field("name", "Name", "typed"),
                Row::button("save", "Save", true),
            ],
            dirty(),
        );
        assert!(app.has_unsaved_settings());
        assert!(!app.save_in_progress());
        app.save_before_parent_close();
        let (serial, action) = actions.try_recv().unwrap();
        assert!(
            matches!(action, Action::Activate { id, fields } if id == "save" && fields["name"] == "typed")
        );
        assert!(app.save_in_progress());
        assert!(!app.leaving.asking());
        app.save_before_parent_close();
        assert!(actions.try_recv().is_err());
        reply(&mut app, serial - 1, None);
        assert!(app.save_in_progress());
        reply(&mut app, serial, dirty());
        assert!(!app.save_in_progress());
        assert!(app.has_unsaved_settings());
        assert!(!app.take_close());
        app.save_before_parent_close();
        let (serial, _) = actions.try_recv().unwrap();
        reply(&mut app, serial, None);
        assert!(!app.has_unsaved_settings());
        assert!(!app.save_in_progress());
        assert!(!app.take_close());
    }
    #[test]
    fn a_stopped_form_actor_keeps_the_parent_open_with_its_existing_notice() {
        let (mut app, actions) = unthreaded(
            vec![
                Row::field("name", "Name", "typed"),
                Row::button("save", "Save", true),
            ],
            dirty(),
        );
        app.save_before_parent_close();
        let _ = actions.try_recv().unwrap();
        app.actor_done.store(true, Ordering::Release);
        assert!(app.poll());
        assert!(!app.save_in_progress());
        assert!(app.has_unsaved_settings());
        assert_eq!(app.view.notice.as_deref(), Some(WORKER_STOPPED));
        app.save_before_parent_close();
        assert!(actions.try_recv().is_err());
        assert!(!app.leaving.asking() && !app.take_close());
        assert_eq!(app.fields["name"].text(), "typed");
    }

    #[test]
    fn a_parent_discard_holds_against_later_answers_until_the_close_is_withdrawn() {
        let (mut app, actions) = unthreaded(
            vec![
                Row::field("name", "Name", "typed"),
                Row::button("save", "Save", true),
            ],
            dirty(),
        );
        assert!(app.has_unsaved_settings());
        app.discard_before_parent_close();
        assert!(!app.has_unsaved_settings());
        assert!(actions.try_recv().is_err(), "Don't save sends nothing");
        // A model that still holds the draft says so again; the person's
        // answer for this close attempt stands.
        reply(&mut app, 0, dirty());
        assert!(!app.has_unsaved_settings());
        assert!(!app.leaving.asking() && !app.take_close());
        assert_eq!(app.fields["name"].text(), "typed");
        app.cancel_parent_close();
        assert!(app.has_unsaved_settings());
        app.actor_done.store(true, Ordering::Release);
        app.poll();
        assert!(app.has_unsaved_settings());
        app.discard_before_parent_close();
        assert!(!app.has_unsaved_settings());
        assert!(!app.save_in_progress());
    }

    #[test]
    fn closing_before_an_edit_or_toggle_acknowledgement_waits_and_asks_even_for_the_same_view() {
        use crate::shared::field_input::Host;
        for action in [
            Action::Edit {
                id: "name".into(),
                value: "edited".into(),
            },
            Action::Activate {
                id: "toggle".into(),
                fields: BTreeMap::new(),
            },
        ] {
            let (mut app, actions) = unthreaded(
                vec![
                    Row::field("name", "Name", ""),
                    Row::button("save", "Save", true),
                ],
                None,
            );
            app.focus = Some("name".into());
            app.fields.get_mut("name").unwrap().set("edited");
            app.send(action);
            let serial = actions.try_recv().unwrap().0;
            assert!(!app.request_close());
            assert!(app.close_waiting);
            assert!(!app.take_close());
            assert!(app.text_field().is_none());
            assert!(!app.insert_field_text("lost"));
            app.key(Key::Character, TextFieldModifiers::default(), Some("lost"));
            assert_eq!(app.fields["name"].text(), "edited");
            reply(&mut app, serial - 1, None);
            assert!(app.close_waiting, "an older clean snapshot cannot decide");
            reply(&mut app, serial, dirty());
            assert!(!app.close_waiting);
            assert!(app.leaving.asking());
            assert!(!app.take_close());
            app.answer_leaving(Unsaved::Save);
            let (save, action) = actions.try_recv().unwrap();
            assert!(matches!(action, Action::Activate { id, .. } if id == "save"));
            assert!(!app.take_close());
            reply(&mut app, save, None);
            assert!(app.take_close());
        }
    }

    #[test]
    fn a_pending_close_can_be_cancelled_and_a_clean_acknowledgement_closes_once() {
        let (mut app, actions) = unthreaded(vec![], None);
        app.send(Action::Edit {
            id: "name".into(),
            value: "new".into(),
        });
        let serial = actions.try_recv().unwrap().0;
        assert!(!app.request_close());
        app.key(Key::Escape, TextFieldModifiers::default(), None);
        reply(&mut app, serial, dirty());
        assert!(!app.leaving.asking());
        assert!(!app.take_close());
        assert!(!app.request_close());
        app.answer_leaving(Unsaved::Cancel);
        app.send(Action::Edit {
            id: "name".into(),
            value: "saved value".into(),
        });
        let serial = actions.try_recv().unwrap().0;
        assert!(!app.request_close());
        reply(&mut app, serial, None);
        assert!(app.take_close());
        assert!(!app.take_close());
    }

    #[test]
    fn closing_drains_coalesced_edits_and_waits_for_the_final_accepted_request() {
        let (mut app, actions) = unthreaded(vec![], None);
        for i in 0..100 {
            app.send(Action::Edit {
                id: "name".into(),
                value: i.to_string(),
            });
        }
        assert_eq!(app.sequence, 32);
        assert_eq!(app.deferred_edits["name"], "99");
        assert!(!app.request_close());
        let accepted: Vec<_> = actions.try_iter().collect();
        assert_eq!(accepted.len(), 32);
        reply(&mut app, 32, None);
        let (serial, action) = actions.try_recv().unwrap();
        assert_eq!(serial, 33);
        assert!(matches!(action, Action::Edit { value, .. } if value == "99"));
        assert!(app.close_waiting);
        assert!(!app.take_close());
        reply(&mut app, serial, dirty());
        assert!(app.leaving.asking());
        app.answer_leaving(Unsaved::Discard);
        assert!(app.take_close());

        let (mut app, actions) = unthreaded(vec![], None);
        for i in 0..32 {
            app.send(Action::Edit {
                id: "name".into(),
                value: i.to_string(),
            });
        }
        app.send(Action::Activate {
            id: "toggle".into(),
            fields: BTreeMap::new(),
        });
        assert!(app.deferred_activation.is_some());
        assert!(!app.request_close());
        assert_eq!(actions.try_iter().count(), 32);
        reply(&mut app, 32, None);
        let (serial, action) = actions.try_recv().unwrap();
        assert!(matches!(action, Action::Activate { id, .. } if id == "toggle"));
        assert!(app.close_waiting);
        reply(&mut app, serial, dirty());
        assert!(app.leaving.asking());
    }

    #[test]
    fn a_stopped_actor_preserves_local_input_and_reports_an_unacknowledged_close() {
        let (mut app, actions) = unthreaded(vec![Row::field("name", "Name", "")], None);
        app.fields.get_mut("name").unwrap().set("keep this");
        app.send(Action::Edit {
            id: "name".into(),
            value: "keep this".into(),
        });
        assert!(!app.request_close());
        drop(actions);
        app.actor_done.store(true, Ordering::Release);
        assert!(app.poll());
        assert!(!app.take_close());
        assert_eq!(app.fields["name"].text(), "keep this");
        assert!(app.view.notice.as_ref().unwrap().contains("worker stopped"));
        assert!(!app.request_close());
    }

    fn edits_of(actions: &Receiver<(u64, Action)>, row: &str) -> Vec<String> {
        actions
            .try_iter()
            .filter_map(|(_, action)| match action {
                Action::Edit { id, value } if id == row => Some(value),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_number_row_steps_settles_and_tells_the_model_its_text() {
        let plain = TextFieldModifiers::default();
        let mut a = app(vec![
            Row::number("interval", "Seconds between checks", 60, (1, 3600), "s"),
            Row::button("save", "Save", true),
        ]);
        let (request, actions) = mpsc::sync_channel(32);
        a.request = request;
        a.key(Key::Tab(false), plain, None);
        assert_eq!(a.focus.as_deref(), Some("interval"));
        assert!(a.key(Key::Up, plain, None), "Up steps rather than walks");
        assert!(a.key(Key::PageUp, plain, None));
        assert_eq!(a.focus.as_deref(), Some("interval"));
        assert_eq!(a.numbers["interval"].text(), "71");
        assert_eq!(edits_of(&actions, "interval"), ["61", "71"]);
        assert!(
            a.key(Key::Character, plain, Some("x")),
            "a letter is refused rather than handed on"
        );
        assert_eq!(a.numbers["interval"].text(), "71");
        a.key(Key::Character, plain, Some("0"));
        assert_eq!(a.numbers["interval"].text(), "710");
        assert!(
            a.key(Key::Escape, plain, None),
            "Escape gives the value back"
        );
        assert_eq!(a.numbers["interval"].text(), "71");
        assert!(
            !a.key(Key::Escape, plain, None),
            "with nothing typed, Escape is the window's"
        );
        a.key(Key::Character, plain, Some("00"));
        assert_eq!(a.numbers["interval"].text(), "7100");
        let _ = edits_of(&actions, "interval");
        a.key(Key::Tab(false), plain, None);
        assert_eq!(a.focus.as_deref(), Some("save"));
        assert_eq!(
            a.numbers["interval"].text(),
            "3600",
            "settled into its limits"
        );
        assert_eq!(edits_of(&actions, "interval"), ["3600"]);
        a.key(Key::Enter, plain, None);
        let (id, fields) = actions
            .try_iter()
            .find_map(|(_, action)| match action {
                Action::Activate { id, fields } => Some((id, fields)),
                Action::Edit { .. } => None,
            })
            .expect("Enter presses Save");
        assert_eq!(id, "save");
        assert_eq!(fields["interval"], "3600");
    }

    #[test]
    fn the_arrows_of_a_number_row_step_it_and_so_does_the_wheel_over_it() {
        let mut a = app(vec![Row::number("copies", "Copies", 1, (1, 9), "")]);
        let (request, actions) = mpsc::sync_channel(32);
        a.request = request;
        let (_, rect) = a.layout()[0];
        let row = a.view.rows[0].clone();
        let layout = a
            .number_layout(&row, rect)
            .expect("a number row has a field");
        assert!(
            layout.frame.y > rect.y,
            "the field stands under the row's words"
        );
        let centre = |r: Rect| (f64::from(r.centre_x()), f64::from(r.centre_y()));
        let (x, y) = centre(layout.up);
        a.press(x, y);
        a.release(x, y);
        assert_eq!(a.numbers["copies"].value(), 2.0);
        assert_eq!(a.focus.as_deref(), Some("copies"));
        let (x, y) = centre(layout.down);
        for _ in 0..2 {
            a.press(x, y);
            a.release(x, y);
        }
        assert_eq!(a.numbers["copies"].value(), 1.0, "it stops at its lowest");
        let (x, y) = centre(layout.content);
        assert!(a.wheel_number(x, y, -3), "turned away, the wheel raises it");
        assert_eq!(a.numbers["copies"].text(), "4");
        assert!(
            !a.wheel_number(f64::from(rect.x + 2), f64::from(rect.y + 2), 1),
            "over the row's words the wheel scrolls the form"
        );
        assert_eq!(edits_of(&actions, "copies"), ["2", "1", "1", "4"]);
        let answer = crate::inspect::payload(&a, x, y).expect("an answer");
        let field = answer.nodes.last().expect("the row");
        assert_eq!(field.role, number_field::ROLE);
        let (x, y) = centre(layout.up);
        let answer = crate::inspect::payload(&a, x, y).expect("an answer");
        let arrow = answer.nodes.last().expect("the arrow");
        assert_eq!(
            (arrow.role, arrow.label.as_str()),
            (number_field::ARROW_ROLE, number_field::UP_LABEL)
        );
        let inventory = crate::inspect::inventory(&a, 32);
        let node = inventory
            .nodes
            .iter()
            .find(|node| node.control_id.as_deref() == Some("copies"))
            .expect("the number row is in the inventory");
        assert_eq!(
            node.value,
            a.numbers["copies"].inventory_value(),
            "with what is typed in it"
        );
    }

    struct Edited(View);
    impl Model for Edited {
        fn view(&self) -> View {
            self.0.clone()
        }
        fn action(&mut self, _: Action) {}
        fn refresh(&mut self) {}
        fn unsaved(&self) -> Option<UnsavedForm> {
            Some(UnsavedForm {
                what: "the test settings".into(),
                save: "save".into(),
            })
        }
    }

    fn edited() -> App {
        let view = View {
            title: "Test".into(),
            rows: vec![Row::button("save", "Save", true)],
            notice: None,
        };
        App::new(
            Text::new().unwrap(),
            "Test",
            Box::new(Edited(view)),
            Box::new(|| {}),
            Style::WINDOW,
        )
    }

    #[test]
    fn a_focused_command_moved_offscreen_is_revealed_before_it_runs() {
        let mut app = app((0..40)
            .map(|index| Row::button(index.to_string(), "Apply", true))
            .collect());
        app.resized(400, 240);
        app.focus = Some("30".into());
        let before = app.sequence;
        let press = keys::KeyPress {
            named: Some(keys::Key::Enter),
            letter: None,
            text: None,
            modifiers: TextFieldModifiers::default(),
        };
        assert_eq!(
            app.table_key(&press, keys::Key::Enter.keysym(None)),
            Some(true)
        );
        assert_eq!(app.sequence, before);
        assert!(app.layout().iter().any(|(index, _)| *index == 30));
        assert_eq!(
            app.table_key(&press, keys::Key::Enter.keysym(None)),
            Some(true)
        );
        assert_eq!(app.sequence, before + 1);
    }

    #[test]
    fn save_question_commands_disable_the_form_and_expire_when_dismissed() {
        use crate::shared::commands::DOCUMENT_COMMAND_START as START;
        let mut app = edited();
        app.request_close();
        assert!(!app.command_table().get(0).unwrap().enabled);
        assert_eq!(app.command_table().get(START + 2).unwrap().name, "Save");
        assert!(app.run_table_command(START + 1));
        assert!(!app.leaving.asking());
        assert!(!app.run_table_command(START + 2));
        assert!(!app.take_close());
    }

    #[test]
    fn a_form_with_nothing_unsaved_closes_at_once() {
        let mut app = app(vec![Row::button("apply", "Apply", true)]);
        assert!(app.request_close());
        assert!(!app.leaving.asking());
    }

    #[test]
    fn closing_over_unsaved_settings_asks_first() {
        use crate::shared::field_input::Host;
        let plain = TextFieldModifiers::default();
        let mut app = edited();
        assert!(!app.request_close());
        let question = app.leaving.question().expect("asked");
        assert_eq!(question.title(), "Save changes?");
        assert!(
            app.text_field().is_none(),
            "nothing behind the question types"
        );
        assert!(app.key(Key::Escape, plain, None));
        assert!(!app.leaving.asking());
        assert!(!app.take_close());

        assert!(!app.request_close());
        app.key(Key::Tab(false), plain, None);
        app.key(Key::Enter, plain, None);
        assert!(app.take_close(), "Don't save closes");
    }

    #[test]
    fn saving_on_the_way_out_presses_the_save_row_and_waits_for_the_answer() {
        let plain = TextFieldModifiers::default();
        let mut app = edited();
        app.request_close();
        let before = app.sequence;
        app.key(Key::Enter, plain, None);
        assert!(!app.leaving.asking());
        assert_eq!(app.sequence, before + 1, "the save was sent to the model");
        assert!(!app.take_close(), "nothing closes before the model answers");
    }

    #[test]
    fn save_on_close_commits_numbers_and_sends_them_with_text_fields() {
        let (mut app, actions) = unthreaded(
            vec![
                Row::field("name", "Name", "untitled"),
                Row::number("interval", "Seconds between checks", 60, (1, 3600), "s"),
                Row::button("save", "Save", false),
            ],
            Some(UnsavedForm {
                what: "test settings".into(),
                save: "save".into(),
            }),
        );
        app.focus = Some("interval".into());
        app.numbers
            .get_mut("interval")
            .unwrap()
            .field_mut()
            .set("7100");
        app.fields.get_mut("name").unwrap().set("edited name");
        assert!(!app.request_close());
        assert_eq!(
            app.numbers["interval"].text(),
            "7100",
            "asking has not settled the number"
        );
        app.answer_leaving(Unsaved::Save);
        assert_eq!(app.numbers["interval"].text(), "3600");
        let (serial, action) = actions.try_recv().unwrap();
        assert_eq!(serial, app.sequence);
        let Action::Activate { id, fields } = action else {
            panic!("Save did not activate");
        };
        assert_eq!(id, "save");
        assert_eq!(
            fields,
            BTreeMap::from([
                ("name".into(), "edited name".into()),
                ("interval".into(), "3600".into()),
            ])
        );
        assert!(
            !app.take_close(),
            "the save still needs its model acknowledgement"
        );
        assert!(
            actions.try_recv().is_err(),
            "only one save request was sent"
        );
    }

    /// Forms compile as path dependencies where `file!()` becomes an absolute build-machine path,
    /// causing the compositor to reject the whole answer; every reported location must be relative
    /// within this crate.
    #[test]
    fn every_location_a_form_reports_names_a_file_in_this_crate() {
        let app = app(vec![
            Row::field("search", "Search", "text"),
            Row::button("apply", "Apply", true),
        ]);
        let (_, row) = app.layout()[1];
        let answer = crate::inspect::payload(&app, f64::from(row.x + 2), f64::from(row.y + 2))
            .expect("an answer");
        assert_eq!(answer.nodes.len(), 2);
        for source in answer.nodes.iter().flat_map(|node| &node.sources) {
            let path = source.path();
            assert!(
                path.starts_with("crates/apps/seeddesk-control-ui/src/"),
                "{path}"
            );
            assert!(
                std::path::Path::new(&path)
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_))),
                "{path}"
            );
        }
    }

    #[test]
    fn inventory_uses_actual_editor_value_selection_and_stable_model_row_identity() {
        use seeddesk_app_ui::inventory::{TextSelection, Value};
        let value = |text: &str, anchor, cursor| {
            Some(Value::text(text, Some(TextSelection { anchor, cursor })))
        };
        let mut app = app(vec![
            Row::field("first", "Search", "first"),
            Row::field("second", "Search", "é文"),
            Row::button("apply", "Apply", true).with_action("apply:old-value"),
        ]);
        let node = |app: &App, id: &str| {
            let inventory = crate::inspect::inventory(app, 128);
            assert!(inventory.nodes_complete);
            let mut found = inventory
                .nodes
                .into_iter()
                .filter(|node| node.control_id.as_deref() == Some(id));
            let node = found
                .next()
                .expect("the actual visible row has an identity");
            assert!(found.next().is_none());
            node
        };
        let (_, rect) = app.layout()[1];
        app.press(f64::from(rect.right() - 2), f64::from(rect.y + 2));
        app.release(f64::from(rect.right() - 2), f64::from(rect.y + 2));
        assert_eq!(node(&app, "second").interaction.focused, Some(true));
        assert_eq!(node(&app, "first").interaction.focused, Some(false));
        app.key(
            Key::Field(TextFieldKey::SelectAll),
            TextFieldModifiers {
                control: true,
                ..TextFieldModifiers::default()
            },
            None,
        );
        assert_eq!(node(&app, "second").value, value("é文", 0, 5));
        app.key(Key::Character, TextFieldModifiers::default(), Some("画像"));
        assert_eq!(node(&app, "second").value, value("画像", 6, 6));
        assert_eq!(node(&app, "first").value, value("first", 5, 5));

        // A translated/reordered model reply keeps each actual editor with
        // its row rather than adopting the equal label or stale model value.
        app.install_view(View {
            title: "Translated".into(),
            rows: vec![
                Row::field("second", "Suchen", "stale model value"),
                Row::button("apply", "Anwenden", true).with_action("apply:new-value"),
                Row::field("first", "Suchen", "first"),
            ],
            notice: None,
        });
        assert_eq!(node(&app, "second").label, "Suchen");
        assert_eq!(node(&app, "second").value, value("画像", 6, 6));
        assert_eq!(node(&app, "apply").role, "button");
        assert!(node(&app, "apply").value.is_none());
        assert_eq!(node(&app, "apply").control_id.as_deref(), Some("apply"));
    }

    #[test]
    fn inventory_omits_invisible_and_secret_field_values_and_bounds_row_identity() {
        let mut app = app(vec![
            Row::field("secret", "Credential", "private-value"),
            Row::field("plain", "Search", "visible"),
        ]);
        app.fields.get_mut("secret").unwrap().set_secret(true);
        let inventory = crate::inspect::inventory(&app, 128);
        let secret = inventory
            .nodes
            .iter()
            .find(|node| node.control_id.as_deref() == Some("secret"))
            .unwrap();
        assert!(secret.value.is_none());
        assert!(!serde_json::to_string(secret)
            .unwrap()
            .contains("private-value"));
        app.resized(780, 160);
        app.scroll_by(1);
        let inventory = crate::inspect::inventory(&app, 128);
        assert!(inventory
            .nodes
            .iter()
            .all(|node| node.control_id.as_deref() != Some("secret")));
        assert!(inventory
            .nodes
            .iter()
            .any(|node| node.control_id.as_deref() == Some("plain") && node.value.is_some()));
        // Initial model views also pass through the public inventory bounds.
        app.view.rows[1].id = "x".repeat(129);
        assert!(crate::inspect::inventory(&app, 128)
            .nodes
            .iter()
            .all(|node| node.control_id.as_ref().is_none_or(|id| id.len() <= 128)));
    }

    #[test]
    fn inventory_focus_follows_the_pressed_field_even_with_equal_labels() {
        let mut app = app(vec![
            Row::field("first", "Search", ""),
            Row::field("second", "Search", ""),
        ]);
        let focus = |app: &App| {
            crate::inspect::inventory(app, 128)
                .nodes
                .into_iter()
                .filter(|node| node.role == "text-field")
                .map(|node| node.interaction.focused)
                .collect::<Vec<_>>()
        };
        assert_eq!(focus(&app), vec![Some(false), Some(false)]);
        let (_, second) = app.layout()[1];
        let x = f64::from(second.x + second.width / 2);
        let y = f64::from(second.y + second.height / 2);
        app.press(x, y);
        app.release(x, y);
        assert_eq!(focus(&app), vec![Some(false), Some(true)]);
    }
    #[test]
    fn translated_wrapping_and_notice_have_disjoint_input_geometry() {
        let mut a = app(vec![Row::text("scope", "Automatische Zeitsynchronisierung und regionale Einstellungen bleiben nach dem Schließen erhalten."),
            Row::button("apply", "Regionale Standardeinstellungen wiederherstellen", true),
            Row::field("text", "Datum und Uhrzeit manuell einstellen", "ÄÖÜ ß")]);
        a.resized(400, 700);
        a.view.notice = Some("Die Berechtigung wurde verweigert oder abgebrochen. Es wurde keine Änderung bestätigt.".into());
        for scale in [1, 2, 3] {
            a.text.set_scale(scale);
            let layout = a.layout();
            assert_eq!(layout.len(), 3);
            for pair in layout.windows(2) {
                assert!(pair[0].1.bottom() < pair[1].1.y);
            }
            assert!(layout.last().unwrap().1.bottom() < a.notice_layout().unwrap().0.y);
            for (i, r) in layout {
                assert_eq!(a.hit(f64::from(r.x + 1), f64::from(r.y + 1)), Some(i));
                let inspection =
                    crate::inspect::payload(&a, f64::from(r.x + 1), f64::from(r.y + 1)).unwrap();
                let json = serde_json::to_string(&inspection).unwrap();
                assert!(a.view.rows[i]
                    .label
                    .starts_with(inspection.nodes.last().unwrap().label.trim_end_matches('…')));
                assert!(json.contains("form.rs") && json.contains("paint.rs"));
            }
        }
    }
    /// Checks in a small window (where taller rows run out of room first) that every offered text
    /// size grows row height and hit regions together instead of clipping labels.
    #[test]
    fn every_offered_text_size_grows_the_rows_and_what_they_can_be_pressed_on() {
        use seeddesk_ui::appearance::{self, Snapshot, TextSize};
        let mut a = app(vec![
            Row::text(
                "scope",
                "Automatische Zeitsynchronisierung bleibt erhalten.",
            ),
            Row::button(
                "apply",
                "Regionale Standardeinstellungen wiederherstellen",
                true,
            ),
            Row::field("text", "Datum und Uhrzeit manuell einstellen", "ÄÖÜ ß"),
        ]);
        a.resized(480, 700);
        let mut previous: Option<Vec<(usize, Rect)>> = None;
        for size in TextSize::CHECKED {
            appearance::adopt(Snapshot {
                preferences: appearance::Preferences {
                    text_size: size,
                    ..appearance::Preferences::default()
                },
                ..Snapshot::default()
            });
            let layout = a.layout();
            assert_eq!(
                layout.len(),
                3,
                "{size:?} dropped a row from a 480px window"
            );
            for pair in layout.windows(2) {
                assert!(
                    pair[0].1.bottom() < pair[1].1.y,
                    "{size:?} overlapped two rows"
                );
            }
            for (index, rect) in &layout {
                assert!(
                    rect.height >= a.label_height(&a.view.rows[*index]),
                    "{size:?} clipped the label of row {index}"
                );
                assert_eq!(
                    a.hit(f64::from(rect.x + 1), f64::from(rect.bottom() - 1)),
                    Some(*index),
                    "{size:?} left the foot of row {index} outside its own hit region"
                );
            }
            if let Some(smaller) = &previous {
                assert!(
                    layout
                        .iter()
                        .zip(smaller)
                        .all(|(larger, smaller)| larger.1.height >= smaller.1.height),
                    "{size:?} did not grow every row"
                );
                assert!(
                    layout.last().unwrap().1.bottom() > smaller.last().unwrap().1.bottom(),
                    "{size:?} left the form the same height"
                );
            }
            previous = Some(layout);
        }
        appearance::adopt(Snapshot::default());
    }
    #[test]
    fn an_error_cannot_activate_the_focused_button_it_pushed_offscreen() {
        let mut rows: Vec<_> = (0..4)
            .map(|i| Row::text(&format!("text-{i}"), "Status"))
            .collect();
        rows.push(Row::button("apply", "Übernehmen", true));
        let mut a = app(rows);
        a.resized(400, 320);
        a.focus = Some("apply".into());
        assert!(a.layout().iter().any(|(i, _)| *i == 4));
        let mut view = a.view.clone();
        view.notice = Some("Die Berechtigung wurde verweigert oder abgebrochen. Es wurde keine Änderung bestätigt.".into());
        a.install_view(view);
        assert!(!a.layout().iter().any(|(i, _)| *i == 4));
        a.key(Key::Enter, TextFieldModifiers::default(), None);
        assert!(a.busy.is_none());
        assert!(a.layout().iter().any(|(i, _)| *i == 4));
        a.key(Key::Enter, TextFieldModifiers::default(), None);
        assert!(a.busy.is_some());
    }
    #[test]
    fn an_asynchronous_wrapped_status_cannot_activate_the_displaced_button() {
        let mut a = app(vec![
            Row::text("status", "Ready"),
            Row::button("apply", "Apply", true),
        ]);
        a.resized(400, 700);
        let old = a.layout()[1].1;
        a.press(f64::from(old.x + 5), f64::from(old.y + 5));
        let mut view = a.view.clone();
        view.rows[0].label="A longer asynchronous service message that wraps over several lines and moves the action below it.".into();
        a.install_view(view);
        let row = &a.view.rows[1];
        assert!(!a.enabled(row));
        assert!(a.pressed.is_none());
        a.release(f64::from(old.x + 5), f64::from(old.y + 5));
        assert!(a.busy.is_none());
        a.unstable
            .insert("apply".into(), Instant::now() - Duration::from_millis(501));
        // Retire using the same monotonic rule as poll, without racing a worker reply.
        a.unstable
            .retain(|_, at| at.elapsed() < Duration::from_millis(500));
        assert!(a.enabled(&a.view.rows[1]));
    }
    #[test]
    fn a_changed_action_keeps_focus_but_cannot_receive_a_stale_click() {
        let mut a = app(vec![
            Row::button("apply", "Übernehmen", true).with_action("set-time:Europe/Berlin")
        ]);
        let (request, actions) = mpsc::sync_channel(1);
        a.request = request;
        let bounds = a.layout()[0].1;
        let (x, y) = (f64::from(bounds.x + 5), f64::from(bounds.y + 5));
        a.press(x, y);
        assert_eq!(a.focus.as_deref(), Some("apply"));
        let mut view = a.view.clone();
        view.rows[0].action_id = Some("set-time:UTC".into());
        a.install_view(view);
        assert_eq!(a.focus.as_deref(), Some("apply"));
        assert!(a.pressed.is_none());
        a.release(x, y);
        a.key(Key::Enter, TextFieldModifiers::default(), None);
        assert!(matches!(actions.try_recv(), Err(mpsc::TryRecvError::Empty)));
        a.unstable
            .insert("apply".into(), Instant::now() - Duration::from_millis(501));
        a.unstable
            .retain(|_, at| at.elapsed() < Duration::from_millis(500));
        a.key(Key::Enter, TextFieldModifiers::default(), None);
        let (_, Action::Activate { id, .. }) = actions.try_recv().unwrap() else {
            panic!("Enter must activate the settled button");
        };
        assert_eq!(id, "set-time:UTC");
        assert_eq!(a.focus.as_deref(), Some("apply"));
    }

    #[test]
    fn shift_tab_walks_back_over_the_text_to_the_previous_choice_and_enter_chooses_it() {
        let mut a = app(vec![
            Row::text("language-label", "Oberflächensprache"),
            Row::button("english", "○ Englisch", true),
            Row::text("language-help", "Gilt für neue Fenster"),
            Row::button("german", "● Deutsch", true),
            Row::text("region-label", "Region"),
            Row::button("germany", "○ Deutschland", true),
        ]);
        let (request, actions) = mpsc::sync_channel(1);
        a.request = request;
        a.focus = Some("german".into());
        a.key(Key::Tab(true), TextFieldModifiers::default(), None);
        assert_eq!(a.focus.as_deref(), Some("english"));
        assert!(
            matches!(actions.try_recv(), Err(mpsc::TryRecvError::Empty)),
            "walking the focus chose something"
        );
        a.key(Key::Enter, TextFieldModifiers::default(), None);
        let (_, Action::Activate { id, .. }) = actions.try_recv().unwrap() else {
            panic!("Enter must choose the button the focus stands on");
        };
        assert_eq!(id, "english");
    }

    #[test]
    fn the_keyboard_passes_headings_and_chooses_the_option_it_stands_on() {
        let mut a = app(vec![
            Row::heading("language", "Interface language"),
            Row::choice("english", "English", false, true),
            Row::choice("german", "German", true, true),
            Row::heading("region", "Region"),
            Row::button("apply", "Apply", true),
        ]);
        let (request, actions) = mpsc::sync_channel(1);
        a.request = request;
        let mut stops = Vec::new();
        for _ in 0..3 {
            a.key(Key::Tab(false), TextFieldModifiers::default(), None);
            stops.extend(a.focus.clone());
        }
        assert_eq!(stops, ["english", "german", "apply"]);
        a.key(Key::Tab(true), TextFieldModifiers::default(), None);
        a.key(Key::Tab(true), TextFieldModifiers::default(), None);
        assert_eq!(a.focus.as_deref(), Some("english"));
        a.key(Key::Enter, TextFieldModifiers::default(), None);
        let (_, Action::Activate { id, .. }) = actions.try_recv().unwrap() else {
            panic!("Enter must choose the option the focus stands on");
        };
        assert_eq!(id, "english");
        let heading = a.view.rows[0].clone();
        assert!(!heading.kind.pressable() && !heading.kind.control());
        let (_, rect) = a.layout()[0];
        a.pointer_moved(f64::from(rect.x + 2), f64::from(rect.y + 2));
        assert_eq!(a.hovered_button_state(), None, "a heading is not a button");
    }

    #[test]
    fn the_inventory_says_which_option_is_chosen_and_that_a_heading_is_none() {
        let a = app(vec![
            Row::heading("units", "Measurement units"),
            Row::choice("metric", "Metric", true, true),
            Row::choice("imperial", "Imperial", false, true),
        ]);
        let inventory = crate::inspect::inventory(&a, 128);
        let node = |id: &str| {
            inventory
                .nodes
                .iter()
                .find(|node| node.control_id.as_deref() == Some(id))
                .unwrap_or_else(|| panic!("no node for {id}"))
        };
        assert_eq!(node("metric").role, "radio_button");
        assert_eq!(node("metric").interaction.checked, Some(true));
        assert_eq!(node("imperial").interaction.checked, Some(false));
        let (_, heading) = a.layout()[0];
        let inspection =
            crate::inspect::payload(&a, f64::from(heading.x + 1), f64::from(heading.y + 1))
                .unwrap();
        let node = inspection.nodes.last().unwrap();
        assert_eq!(node.role, "heading-2");
    }

    #[test]
    fn a_group_heading_is_one_level_above_the_headings_under_it() {
        let mut a = app(vec![
            Row::heading("intro", "About"),
            Row::group_heading("pointer", "Pointer"),
            Row::heading("swing", "Swing"),
            Row::check("swing-on", "Swing the pointer", false, true),
            Row::group_heading("keyboard", "Keyboard"),
            Row::heading("sparks", "Typing sparks"),
        ]);
        let roles: Vec<_> = (0..a.view.rows.len()).map(|index| a.role(index)).collect();
        assert_eq!(
            roles,
            [
                "heading-2",
                "heading-2",
                "heading-3",
                CHECK_BOX_ROLE,
                "heading-2",
                "heading-3"
            ]
        );
        let inventory = crate::inspect::inventory(&a, 128);
        let role_of = |label: &str| {
            inventory
                .nodes
                .iter()
                .find(|node| node.label == label)
                .unwrap_or_else(|| panic!("no node for {label}"))
                .role
                .clone()
        };
        assert_eq!(role_of("Pointer"), "heading-2");
        assert_eq!(role_of("Swing"), "heading-3");
        assert_eq!(role_of("Typing sparks"), "heading-3");
        let group = &a.view.rows[1];
        assert!(group.kind.is_heading() && !group.kind.control() && !group.kind.pressable());
        a.key(Key::Tab(false), TextFieldModifiers::default(), None);
        assert_eq!(a.focus.as_deref(), Some("swing-on"), "the only stop");
    }

    #[test]
    fn a_group_heading_takes_more_room_than_a_sections_heading() {
        let a = app(vec![
            Row::group_heading("group", "Windows"),
            Row::heading("section", "Windows"),
        ]);
        assert!(theme::group_heading_pixels() > theme::heading_pixels());
        assert!(theme::group_heading_line_height() >= theme::line_height());
        let group = a.view.rows[0].clone();
        let section = a.view.rows[1].clone();
        assert_eq!(
            a.row_height(&group),
            theme::group_heading_line_height() + theme::group_heading_row_extra()
        );
        assert!(a.row_height(&group) > a.row_height(&section));
        let layout = a.layout();
        assert_eq!(layout[0].1.height, a.row_height(&group));
        assert_eq!(layout[1].1.height, a.row_height(&section));
    }

    #[test]
    fn an_on_off_setting_is_a_checkbox_the_keyboard_toggles() {
        let mut a = app(vec![
            Row::check("sticky", "Sticky keys", true, true),
            Row::check("slow", "Slow keys", false, true),
            Row::choice("slow-300", "Held for 300 ms", true, false)
                .in_group("delay")
                .indented(),
        ]);
        let inventory = crate::inspect::inventory(&a, 128);
        let node = |id: &str| {
            inventory
                .nodes
                .iter()
                .find(|node| node.control_id.as_deref() == Some(id))
                .unwrap_or_else(|| panic!("no node for {id}"))
                .clone()
        };
        assert_eq!(node("sticky").role, CHECK_BOX_ROLE);
        assert_eq!(node("sticky").interaction.checked, Some(true));
        assert_eq!(node("slow").interaction.checked, Some(false));
        assert_eq!(node("slow-300").role, "radio_button");
        assert!(RowKind::Check(false).pressable() && RowKind::Check(true).marked());

        let (request, actions) = mpsc::sync_channel(4);
        a.request = request;
        a.key(Key::Tab(false), TextFieldModifiers::default(), None);
        a.key(Key::Tab(false), TextFieldModifiers::default(), None);
        assert_eq!(a.focus.as_deref(), Some("slow"));
        a.key(Key::Enter, TextFieldModifiers::default(), None);
        let (_, Action::Activate { id, .. }) = actions.try_recv().unwrap() else {
            panic!("Enter toggles the setting the focus stands on");
        };
        assert_eq!(id, "slow");
        let checked = a
            .command_table()
            .commands
            .iter()
            .filter(|entry| entry.checked)
            .count();
        assert_eq!(checked, 2, "the palette ticks what is on");
    }

    #[test]
    fn a_radio_group_straight_after_another_stands_apart_from_it() {
        let a = app(vec![
            Row::choice("fast", "Fast", true, true).in_group("speed"),
            Row::choice("slow", "Slow", false, true).in_group("speed"),
            Row::choice("near", "Near", true, true).in_group("reach"),
            Row::choice("far", "Far", false, true).in_group("reach"),
        ]);
        let layout = a.layout();
        let gap = |above: usize, below: usize| layout[below].1.y - layout[above].1.bottom();
        assert_eq!(gap(0, 1), theme::row_gap());
        assert_eq!(gap(2, 3), theme::row_gap());
        assert_eq!(
            gap(1, 2),
            theme::row_gap() + theme::text_row_extra(),
            "the second group stands apart"
        );
        assert_eq!(
            layout[2].1.height, layout[1].1.height,
            "and its answers are as tall as the first group's"
        );
    }

    #[test]
    fn escape_is_left_to_the_window_around_the_form() {
        let mut a = app(vec![Row::field("search", "Search", "typed")]);
        a.focus = Some("search".into());
        assert!(!a.key(Key::Escape, TextFieldModifiers::default(), None));
        assert_eq!(a.fields["search"].text(), "typed");
    }

    #[test]
    fn a_page_starts_its_rows_where_a_window_would_draw_its_title() {
        let window = app(vec![Row::text("status", "Ready")]);
        let mut page = app(vec![Row::text("status", "Ready")]);
        page.style = Style {
            titled: false,
            ..Style::WINDOW
        };
        assert!(page.layout()[0].1.y < window.layout()[0].1.y);
        assert_eq!(page.layout()[0].1.y, page.style.content_top());
        assert_eq!(window.style.role(), "window");
        assert_eq!(page.style.role(), "form");
    }

    #[test]
    fn unicode_selection_and_keyboard_scrolling_keep_the_active_caret() {
        let mut a = app(vec![
            Row::field("edit", "Name", "Grüße"),
            Row::button("apply", "Übernehmen", true),
        ]);
        a.key(Key::Tab(false), TextFieldModifiers::default(), None);
        assert_eq!(a.focus.as_deref(), Some("edit"));
        a.fields.get_mut("edit").unwrap().place_caret(2, true);
        let f = a.fields.get("edit").unwrap();
        assert_eq!(f.caret(), 2);
        assert_eq!(f.selection().1, "Grüße".len());
        a.key(Key::Character, TextFieldModifiers::default(), Some("ö"));
        assert_eq!(a.fields["edit"].text(), "Grö");
        a.key(Key::Tab(false), TextFieldModifiers::default(), None);
        assert_eq!(a.focus.as_deref(), Some("apply"));
        a.key(Key::Tab(true), TextFieldModifiers::default(), None);
        assert_eq!(a.focus.as_deref(), Some("edit"));
        a.view
            .rows
            .extend((0..20).map(|i| Row::button(format!("row-{i}"), "Weiter", true)));
        for _ in 0..21 {
            a.key(Key::Tab(false), TextFieldModifiers::default(), None);
        }
        assert!(a.scroll.offset() > 0);
        assert!(a
            .layout()
            .iter()
            .any(|(i, _)| Some(&a.view.rows[*i].id) == a.focus.as_ref()));
    }
    fn long_form() -> App {
        let mut a = app((0..20)
            .map(|i| Row::button(format!("row-{i}"), "Weiter", true))
            .collect());
        a.resized(400, 320);
        a
    }
    #[test]
    fn the_form_scrolls_no_further_than_its_last_row() {
        let mut a = long_form();
        let extent = a.extent();
        assert!(extent.scrolls());
        a.scroll_by(1000);
        assert_eq!(a.scroll.offset(), extent.furthest());
        let layout = a.layout();
        assert_eq!(layout.last().map(|(index, _)| *index), Some(19));
        assert_eq!(
            layout.len(),
            extent.viewport,
            "the rows above it fill the form"
        );
        a.key(Key::Home, TextFieldModifiers::default(), None);
        assert_eq!(a.scroll.offset(), 0);
        a.key(Key::End, TextFieldModifiers::default(), None);
        assert_eq!(a.scroll.offset(), extent.furthest());
        a.resized(400, 1600);
        assert_eq!(a.scroll.offset(), 0);
        assert_eq!(a.layout().len(), 20);
        let mut short = app(vec![
            Row::text("status", "Ready"),
            Row::button("apply", "Apply", true),
        ]);
        short.scroll_by(5);
        short.key(Key::End, TextFieldModifiers::default(), None);
        assert_eq!(short.scroll.offset(), 0, "a form that fits never scrolls");
        assert!(!short.scrollbar().is_shown());
    }
    fn oversized_form() -> (App, Receiver<(u64, Action)>) {
        use seeddesk_ui::appearance::{self, Snapshot, TextSize};
        appearance::adopt(Snapshot {
            preferences: appearance::Preferences {
                text_size: TextSize::LARGEST,
                ..appearance::Preferences::default()
            },
            ..Snapshot::default()
        });
        let label = (0..48)
            .map(|i| format!("Installed application {i:02}: Editor, viewer and document tools\n"))
            .collect::<String>();
        assert!(label.len() < 4096);
        let (mut app, actions) = unthreaded(
            vec![
                Row::text("installed", label),
                Row::button("apply", "Apply", true),
                Row::field("name", "Name", "draft"),
                Row::number("number", "Number", 4, (0, 10), ""),
            ],
            None,
        );
        app.style.titled = false;
        app.resized(850, 622);
        assert!(app.row_height(&app.view.rows[0]) > app.content_viewport().height);
        (app, actions)
    }
    #[test]
    fn oversized_status_lines_are_reachable_without_partial_controls() {
        let (mut app, actions) = oversized_form();
        let full = app.layout()[0].1;
        assert_eq!(full.y, app.style.content_top());
        assert!(app.scrollbar().is_shown());
        let lines = app.measurements().rows[0].lines;
        assert!(app.wheel(Wheel::notches(1)));
        assert_eq!(app.scroll.offset(), theme::WHEEL_ROWS);
        assert_eq!(
            app.layout()[0].1.y,
            full.y - theme::WHEEL_ROWS as i32 * theme::line_height()
        );
        app.key(Key::PageDown, TextFieldModifiers::default(), None);
        assert_eq!(app.scroll.offset(), theme::WHEEL_ROWS + 8);
        let extent = app.extent();
        app.scroll.set(lines / 2, extent);
        let rect = app.layout()[0].1;
        let visible = app.visible_rect(rect);
        assert_eq!(visible.y, app.style.content_top());
        assert_eq!(visible.height, app.content_viewport().height);
        let inventory = crate::inspect::inventory(&app, 100);
        let node = inventory
            .nodes
            .iter()
            .find(|node| node.control_id.as_deref() == Some("installed"))
            .unwrap();
        assert!(seeddesk_app_ui::inventory_is_rect!(node, visible));
        assert_eq!(
            node.label,
            crate::shared::widget::label_of(&app.view.rows[0].label)
        );
        app.focus = Some("number".into());
        app.key(Key::Up, TextFieldModifiers::default(), None);
        assert_eq!(app.numbers["number"].value(), 4.0);
        let (_, settled) = actions.try_recv().expect("leaving the number settles it");
        assert!(matches!(settled, Action::Edit { id, value } if id == "number" && value == "4"));
        assert!(actions.try_recv().is_err());
        app.scroll.set(lines / 2, extent);
        app.focus = Some("apply".into());
        app.key(Key::Enter, TextFieldModifiers::default(), None);
        assert!(actions.try_recv().is_err());
        assert!(
            app.layout().iter().any(|(index, _)| *index == 1),
            "Enter reveals the focused row"
        );
        app.scroll.set(lines / 2, extent);
        app.activate(1);
        assert!(actions.try_recv().is_err());
        app.key(Key::End, TextFieldModifiers::default(), None);
        assert_eq!(app.scroll.offset(), extent.furthest());
        assert_eq!(app.layout().last().map(|(index, _)| *index), Some(3));
        let reading = app
            .layout()
            .into_iter()
            .find(|(index, _)| *index == 0)
            .expect("the final reading lines stand above the controls")
            .1;
        let padding = theme::row_padding();
        let wrapped = app.wrapped(&app.view.rows[0].label, reading.width - padding * 2);
        let final_content = wrapped
            .iter()
            .rposition(|line| !line.is_empty())
            .expect("the reading keeps its final application");
        assert_eq!(
            wrapped[final_content],
            "Installed application 47: Editor, viewer and document tools"
        );
        let last_line = Rect::new(
            reading.x + padding,
            reading.y + final_content as i32 * theme::line_height(),
            reading.width - padding * 2,
            theme::line_height(),
        );
        assert_eq!(
            app.visible_rect(last_line),
            last_line,
            "the complete final line is reachable in the viewport"
        );
        app.key(Key::Home, TextFieldModifiers::default(), None);
        let bar = app.scrollbar();
        let x = f64::from(bar.track.x + 1);
        app.press(x, f64::from(bar.thumb.y + 1));
        app.pointer_moved(x, f64::from(bar.track.bottom() - 1));
        assert_eq!(app.scroll.offset(), extent.furthest());
        app.release(x, f64::from(bar.track.bottom() - 1));
        app.scroll_to(1);
        assert!(app.layout().iter().any(|(index, _)| *index == 1));
    }
    #[test]
    fn form_measurements_reuse_rows_and_preserve_a_line_anchor() {
        let (mut app, _) = oversized_form();
        let extent = app.extent();
        app.scroll.set(12, extent);
        app.layout();
        let measured = app.measurements().measured;
        app.layout();
        app.extent();
        app.scrollbar();
        assert_eq!(app.measurements().measured, measured);
        app.resized(800, 550);
        assert_eq!(app.scroll.offset(), 12);
        assert!(app.measurements().measured > measured);
        let measured = app.measurements().measured;
        app.view.notice = Some("An exceptional report".into());
        app.sync_scroll();
        assert_eq!(app.scroll.offset(), 12);
        assert_eq!(
            app.measurements().measured,
            measured,
            "room changes only recount units"
        );
        app.view.rows[0].label.push_str("Final application\n");
        app.layout();
        assert_eq!(app.measurements().measured, measured + 1);
        app.view.rows[0].kind = RowKind::Heading;
        app.layout();
        assert_eq!(app.measurements().measured, measured + 2);
        app.view.rows.pop();
        app.layout();
        assert_eq!(app.measurements().rows.len(), 3);
        use seeddesk_ui::appearance::{self, Snapshot};
        let measured = app.measurements().measured;
        appearance::adopt(Snapshot::default());
        app.sync_scroll();
        assert!(
            app.measurements().measured > measured,
            "text size invalidates the measurements"
        );
        assert_eq!(app.scroll.offset(), 12);
        let measured = app.measurements().measured;
        appearance::adopt(Snapshot {
            preferences: appearance::Preferences {
                interface_font: appearance::InterfaceFont::Serif,
                ..Default::default()
            },
            ..Default::default()
        });
        app.sync_scroll();
        assert!(
            app.measurements().measured > measured,
            "font choice invalidates wrapping"
        );
        assert_eq!(app.scroll.offset(), 12);
        let measured = app.measurements().measured;
        app.text.set_scale(2);
        app.sync_scroll();
        assert!(
            app.measurements().measured > measured,
            "render scale invalidates wrapping"
        );
        assert_eq!(app.scroll.offset(), 12);
        let (other, _) = oversized_form();
        assert_eq!(other.scroll.offset(), 0);
        assert_eq!(app.scroll.offset(), 12);
    }
    #[test]
    fn a_wheel_turns_the_form_by_rows_and_a_touchpad_as_far_as_it_went() {
        let mut a = long_form();
        assert!(a.wheel(Wheel::notches(1)));
        assert_eq!(a.scroll.offset(), theme::WHEEL_ROWS);
        let two_rows = f64::from(theme::row_height()) * 2.5;
        assert!(a.wheel(Wheel::pixels(two_rows)));
        assert_eq!(a.scroll.offset(), theme::WHEEL_ROWS + 2);
        assert!(!a.wheel(Wheel::pixels(1.0)), "less than a row");
        assert!(a.wheel(Wheel::notches(-1)));
        assert_eq!(a.scroll.offset(), 2);
    }
    #[test]
    fn slow_touchpad_packets_add_up_to_rows_across_layouts() {
        let mut a = long_form();
        a.scroll_by(5);
        let quarter = f64::from(theme::row_height()) / 4.0;
        for _ in 0..3 {
            assert!(!a.wheel(Wheel::pixels(quarter)));
            a.sync_scroll();
            a.layout();
        }
        assert_eq!(a.scroll.offset(), 5);
        assert!(a.wheel(Wheel::pixels(quarter)));
        assert_eq!(a.scroll.offset(), 6, "four quarters make one row");
        for _ in 0..8 {
            a.wheel(Wheel::pixels(-quarter));
            a.sync_scroll();
        }
        assert_eq!(a.scroll.offset(), 4, "and the same holds upward");
        for _ in 0..4 {
            a.wheel(Wheel::pixels(quarter * 2.0));
            a.wheel(Wheel::pixels(-quarter));
        }
        assert_eq!(a.scroll.offset(), 5, "reversals keep their sum");

        a.wheel(Wheel::pixels(quarter * 3.0));
        a.key(Key::Home, TextFieldModifiers::default(), None);
        assert_eq!(a.scroll.offset(), 0);
        a.wheel(Wheel::pixels(quarter));
        assert_eq!(a.scroll.offset(), 0);
        a.wheel(Wheel::pixels(quarter * 2.0));
        a.press(1.0, 1.0);
        a.release(1.0, 1.0);
        a.wheel(Wheel::pixels(quarter));
        assert_eq!(a.scroll.offset(), 0);

        a.wheel(Wheel::pixels(-quarter * 8.0));
        a.wheel(Wheel::pixels(quarter * 3.0));
        assert_eq!(a.scroll.offset(), 0);
        a.wheel(Wheel::pixels(quarter));
        assert_eq!(a.scroll.offset(), 1);
    }
    #[test]
    fn the_forms_track_can_be_taken_hold_of() {
        let mut a = long_form();
        let bar = a.scrollbar();
        assert!(bar.is_shown());
        let x = f64::from(bar.track.x + bar.track.width / 2);
        assert!(a.press(x, f64::from(bar.track.bottom() - 1)));
        assert_eq!(a.scroll.offset(), a.extent().furthest());
        assert!(a.pressed.is_none(), "no row was pressed");
        a.pointer_moved(-50.0, f64::from(bar.track.y));
        assert_eq!(a.scroll.offset(), 0, "the held thumb followed the pointer");
        assert!(a.release(-50.0, f64::from(bar.track.y)));
        a.pointer_moved(x, f64::from(bar.track.bottom() - 1));
        assert_eq!(a.scroll.offset(), 0, "let go");
    }
    #[test]
    fn clock_ticks_and_field_echoes_do_not_cancel_unchanged_input_targets() {
        let mut a = app(vec![
            Row::text("clock", "12:34:56"),
            Row::field("search", "Search", ""),
            Row::button("apply", "Apply", true),
        ]);
        let button = a.layout()[2].1;
        a.press(f64::from(button.x + 5), f64::from(button.y + 5));
        let mut view = a.view.clone();
        view.rows[0].label = "12:34:57".into();
        a.install_view(view);
        assert_eq!(a.pressed.as_deref(), Some("apply"));
        assert!(a.enabled(&a.view.rows[2]));
        a.focus = Some("search".into());
        a.key(Key::Character, TextFieldModifiers::default(), Some("B"));
        let mut view = a.view.clone();
        view.rows[1].kind = RowKind::Field("B".into());
        a.install_view(view);
        assert!(a.enabled(&a.view.rows[1]));
        a.key(Key::Character, TextFieldModifiers::default(), Some("e"));
        assert_eq!(a.fields["search"].text(), "Be");
    }
    #[test]
    fn service_backpressure_keeps_the_last_field_edit() {
        use crate::shared::wait::Shared;
        struct Slow {
            release: Option<Receiver<()>>,
            taken: Arc<Shared<(usize, String)>>,
        }
        impl Model for Slow {
            fn view(&self) -> View {
                View::default()
            }
            fn refresh(&mut self) {
                if let Some(release) = self.release.take() {
                    let _ = release.recv();
                }
            }
            fn action(&mut self, action: Action) {
                if let Action::Edit { value, .. } = action {
                    self.taken.update(|(count, last)| {
                        *count += 1;
                        *last = value;
                    });
                }
            }
        }
        let (release, wait) = mpsc::channel();
        let taken = Arc::new(Shared::new((0, String::new())));
        let mut a = App::new(
            Text::new().unwrap(),
            "Test",
            Box::new(Slow {
                release: Some(wait),
                taken: taken.clone(),
            }),
            Box::new(|| {}),
            Style::WINDOW,
        );
        for i in 0..100 {
            a.send(Action::Edit {
                id: "search".into(),
                value: i.to_string(),
            });
        }
        assert_eq!(
            a.deferred_edits.get("search").map(String::as_str),
            Some("99")
        );
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let bound = move || deadline.checked_duration_since(Instant::now());
        // The edit the queue could not hold waits in the window until the
        // queue has room, which it has once the service took another edit.
        loop {
            let seen = taken.lock().0;
            a.poll();
            if a.deferred_edits.is_empty() {
                break;
            }
            assert!(
                taken
                    .wait_until(&bound, |(count, _)| *count > seen)
                    .is_some(),
                "the service took no further edit"
            );
        }
        assert!(
            taken.wait_until(&bound, |(_, last)| last == "99").is_some(),
            "the last edit reached the service"
        );
    }
    #[test]
    fn dropping_the_window_cancels_its_actor_without_undoing_settings() {
        struct Lifecycle {
            release: Option<Receiver<bool>>,
            done: Arc<std::sync::Mutex<Option<Arc<AtomicBool>>>>,
            observed: std::sync::mpsc::Sender<bool>,
        }
        impl Drop for Lifecycle {
            fn drop(&mut self) {
                let reported_done = self
                    .done
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .load(Ordering::Acquire);
                let _ = self.observed.send(reported_done);
            }
        }
        impl Model for Lifecycle {
            fn view(&self) -> View {
                View::default()
            }
            fn refresh(&mut self) {
                if let Some(release) = self.release.take() {
                    assert!(!release.recv().unwrap(), "injected model failure");
                }
            }
            fn action(&mut self, _: Action) {
                panic!("close must not request any change");
            }
        }
        for fail_refresh in [false, true] {
            let (release, wait) = mpsc::channel();
            let (sent, received) = mpsc::channel();
            let done = Arc::new(std::sync::Mutex::new(None));
            let a = App::new(
                Text::new().unwrap(),
                "Test",
                Box::new(Lifecycle {
                    release: Some(wait),
                    done: done.clone(),
                    observed: sent,
                }),
                Box::new(|| {}),
                Style::WINDOW,
            );
            *done.lock().unwrap() = Some(a.actor_done.clone());
            drop(a);
            release.send(fail_refresh).unwrap();
            assert!(
                !received.recv().unwrap(),
                "model cleanup precedes actor completion on close and unwind"
            );
        }
    }
}

#[cfg(test)]
#[path = "form_locale_tests.rs"]
mod locale_tests;
