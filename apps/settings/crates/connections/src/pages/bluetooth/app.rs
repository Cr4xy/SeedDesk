//! Pure value state machine: radio changes go via Ask/Update and time via App::tick (no sockets or
//! clocks here). Reads apply immediately except row order freezes while the pointer is over the
//! list; requests show optimistically until a post-reply read confirms.

use crate::pages::bluetooth::model::{DevicePresentation as _, SnapshotPresentation as _};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use seeddesk_app_documents::document::question::{Choice, Outcome as Answer, Question};
use seeddesk_app_drawing::widget_source;
use seeddesk_ui::stable_list::StableList;

use seeddesk_app_drawing::text::Text;
use seeddesk_app_widgets::controls::Look;
use seeddesk_app_widgets::field::{Field, Outcome as FieldOutcome};
use seeddesk_app_widgets::keys::{text_field_key, Key};
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView};
use seeddesk_app_widgets::status_line::{Status, Words};
use seeddesk_ui::{ButtonInteraction, ButtonState, TextFieldCommand, TextFieldModifiers};

use crate::pages::bluetooth::bluez::link::Update;
use crate::pages::bluetooth::bluez::Ask;
use crate::pages::bluetooth::geom::{whole_pixel, Rect};
use crate::pages::bluetooth::layout;
use crate::pages::bluetooth::model::{Adapter, Device, Snapshot, State};
use crate::pages::bluetooth::theme;
use crate::pages::bluetooth::widget::WidgetSource;
use crate::service_locale::{format as fmt, plural, say, text as tr, DeferredText};
use seeddesk_app_widgets::status_line::Tone;

pub const WHEEL_ROWS: usize = 3;
/// How long a search runs before it is stopped on its own. Searching keeps
/// the radio busy and slows every connection meanwhile.
pub use seeddesk_app_bluetooth::SEARCH_LIMIT;
/// How long a search may hear nothing before the window says so. A crowded
/// place answers within seconds; silence for this long is an adapter that
/// cannot hear.
pub const SILENT_SEARCH: Duration = Duration::from_secs(20);
pub const STILL_TRYING: Duration = Duration::from_secs(5);
/// How long a control goes on showing an answered request that the reads do
/// not show yet, before it shows what the reads say.
pub const CONFIRMING: Duration = Duration::from_secs(3);

pub const ROW_DEFINITION: WidgetSource = widget_source!(Definition);
pub const SELECT_ACTION: WidgetSource = widget_source!(Action);
pub const POWER_ACTION: WidgetSource = widget_source!(Action);
pub const FILES_ACTION: WidgetSource = widget_source!(Action);
pub const ADAPTER_ACTION: WidgetSource = widget_source!(Action);
pub const SEARCH_ACTION: WidgetSource = widget_source!(Action);
pub const FILTER_ACTION: WidgetSource = widget_source!(Action);
pub const UNNAMED_ACTION: WidgetSource = widget_source!(Action);
pub const CONNECT_ACTION: WidgetSource = widget_source!(Action);
pub const REMEMBER_ACTION: WidgetSource = widget_source!(Action);
pub const TRUST_ACTION: WidgetSource = widget_source!(Action);
pub const STATUS_DEFINITION: WidgetSource = widget_source!(Definition);

pub const UNNAMED_LABEL: &str = "Show devices with no name";
pub const TRUST_LABEL: &str = "Let it connect on its own";
pub const FILTER_HINT: &str = "Filter by name or address";

/// The command that clears the filter and the selection.
pub const DISMISS_COMMAND: u32 = 10_000;
/// The first of the commands that answer the question standing in front of
/// the page; the answer's place among the question's answers follows it.
const QUESTION_COMMANDS: u32 = 20_000;
/// The first command that selects one device. Each device keeps the one it
/// was given for as long as the page knows it, whatever row it stands in.
const DEVICE_COMMANDS: u32 = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Power,
    Files,
    Adapter,
    Search,
    Filter,
    Unnamed,
    Row(usize),
    Connect,
    Remember,
    Forget,
    Trust,
}

/// The commands that stand for one fixed control, in the order the command
/// palette lists them.
const COMMANDS: [Target; 9] = [
    Target::Power,
    Target::Adapter,
    Target::Search,
    Target::Unnamed,
    Target::Connect,
    Target::Remember,
    Target::Forget,
    Target::Trust,
    Target::Files,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    Heading(State),
    /// A device, by its place in [`App::visible`].
    Device(usize),
}

impl Row {
    #[must_use]
    pub fn height(self) -> i32 {
        match self {
            Self::Heading(_) => theme::section_height(),
            Self::Device(_) => theme::row_height(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Entry<'a> {
    pub device: &'a Device,
    /// The run it is listed under. A row held still keeps the run it stood in.
    pub group: State,
    /// Whether it has gone since the list was held still. It keeps its place,
    /// drawn faded, and cannot be pressed until the list moves again.
    pub gone: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Linking {
    Unpaired,
    Disconnected,
    Connecting,
    Connected,
    /// A disconnection, or the calling off of a connection, is under way.
    Disconnecting,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Ask(Ask),
    OpenFiles,
}

#[derive(Clone, Debug)]
struct Pressed {
    enabled: bool,
    row: Option<String>,
    ask: Option<Ask>,
}

#[derive(Clone, Debug)]
struct Request {
    id: u64,
    handed: bool,
    ask: Ask,
    /// When it was sent, once the page has been told the time.
    sent: Option<Instant>,
    /// Set once BlueZ accepted it: when, and how many reads have come since.
    answered: Option<(Option<Instant>, u8)>,
}

pub struct Forgetting {
    pub question: Question<bool>,
    /// The device it is about, as it was when the question was asked.
    pub ask: Ask,
}

impl Forgetting {
    fn new(ask: Ask) -> Self {
        let (title, message, labels) = Self::words(ask.label());
        Self {
            question: Question::new(
                title,
                message,
                vec![
                    Choice::new(true, labels[0], Look::Danger),
                    Choice::new(false, labels[1], Look::Plain),
                ],
                1,
            )
            .initially_focused(1),
            ask,
        }
    }

    fn words(label: &str) -> (String, String, [&'static str; 2]) {
        (
            fmt("Forget {label}?", &[("label", label)]),
            fmt(
                "This machine will no longer recognise {label}. To use it again, put it in pairing mode and pair it again.",
                &[("label", label)],
            ),
            [tr("Forget"), tr("Cancel")],
        )
    }

    fn reword(&mut self) {
        let (title, message, labels) = Self::words(self.ask.label());
        self.question.reword(title, message, &labels);
    }
}

pub struct App {
    pub text: Text,
    pub pairing: Option<super::pair_panel::Panel>,
    pub width: i32,
    pub height: i32,
    pub snapshot: Snapshot,
    /// The order of the rows while it is held still: each device as it was
    /// last seen and the run it stood in.
    held: Option<Vec<(Device, State)>>,
    /// Whether the button went down on the list, which holds its order until
    /// the button comes up.
    pressed_in_list: bool,
    pressed: Option<Pressed>,
    filter_queries: StableList<String>,
    applied_filter: String,
    pub trouble: Option<crate::service_locale::DeferredText>,
    adapter_path: Option<String>,
    adapter_owner: String,
    adapter_binding: Option<super::model::ServiceBinding>,
    pub filter: Field,
    pub show_unnamed: bool,
    /// The selected device, by the bus object it is. A row number would not
    /// survive the next refresh; this does.
    pub selected: Option<String>,
    pub scroll: ScrollView,
    pub pointer: Option<(f64, f64)>,
    pub hovered: Option<Target>,
    pub pressing: ButtonInteraction<Target>,
    /// Everything asked for, oldest first, until a read confirms it.
    requests: Vec<Request>,
    next_request: u64,
    owned_searches: HashSet<String>,
    /// The last thing that happened, until the next ask replaces it.
    pub note: Status,
    /// The request the note is about, and whether it was refused.
    note_about: Option<(Ask, bool)>,
    pub effects: Vec<Effect>,
    /// How far round the turning mark is, in turns.
    pub phase: f64,
    pub forgetting: Option<Forgetting>,
    device_commands: BTreeMap<String, u32>,
    next_device_command: u32,
    now: Option<Instant>,
    searching_since: Option<Instant>,
}

impl App {
    pub fn appearance_changed(&mut self) {
        self.note
            .refresh_language()
            .expect("valid Bluetooth status");
        if let Some(message) = &mut self.trouble {
            message.refresh();
        }
        if let Some(forgetting) = &mut self.forgetting {
            forgetting.reword();
        }
        self.pointer_left();
        self.resized(self.width, self.height);
    }

    #[must_use]
    pub fn new(text: Text) -> Self {
        Self {
            text,
            pairing: None,
            width: theme::INITIAL_WIDTH,
            height: theme::INITIAL_HEIGHT,
            snapshot: Snapshot::default(),
            held: None,
            pressed_in_list: false,
            pressed: None,
            filter_queries: StableList::press_only(),
            applied_filter: String::new(),
            trouble: None,
            adapter_path: None,
            adapter_owner: String::new(),
            adapter_binding: None,
            filter: Field::default(),
            show_unnamed: false,
            selected: None,
            scroll: ScrollView::new(),
            pointer: None,
            hovered: None,
            pressing: ButtonInteraction::default(),
            requests: Vec::new(),
            next_request: 1,
            owned_searches: HashSet::new(),
            note: Status::new(),
            note_about: None,
            effects: Vec::new(),
            phase: 0.0,
            forgetting: None,
            device_commands: BTreeMap::new(),
            next_device_command: DEVICE_COMMANDS,
            now: None,
            searching_since: None,
        }
    }

    /// Compositors may size the window below the shell-requested minimum; accept the given size
    /// (clamped to >= 1) and clamp layout boxes to it so a squeezed window never draws past its
    /// edge.
    pub fn resized(&mut self, width: i32, height: i32) {
        self.width = width.max(1);
        self.height = height.max(1);
        self.scroll.clamp(self.list_extent());
        if let Some(panel) = &mut self.pairing {
            panel.resized(Rect::new(0, 0, self.width, self.height));
        }
        self.place_question();
    }

    fn place_question(&mut self) {
        if let Some(forgetting) = &mut self.forgetting {
            forgetting
                .question
                .lay_out(Rect::new(0, 0, self.width, self.height), &self.text);
        }
    }

    #[must_use]
    pub fn adapter(&self) -> Option<&Adapter> {
        (self.adapter_owner == self.snapshot.owner
            && self
                .adapter_binding
                .as_ref()
                .is_none_or(|binding| self.snapshot.binding.as_ref() == Some(binding)))
        .then(|| {
            self.snapshot
                .adapters
                .iter()
                .find(|a| Some(&a.path) == self.adapter_path.as_ref())
        })
        .flatten()
    }

    #[must_use]
    pub fn adapter_at(&self) -> Option<usize> {
        let adapter = self.adapter()?;
        self.snapshot
            .adapters
            .iter()
            .position(|a| a.path == adapter.path)
    }

    #[must_use]
    pub fn adapter_missing(&self) -> bool {
        self.adapter_path.is_some() && self.adapter().is_none()
    }

    pub(super) fn can_change_adapter(&self) -> bool {
        self.snapshot.adapters.len() > 1
            || (self.adapter_missing() && !self.snapshot.adapters.is_empty())
    }

    /// Unnamed devices are omitted unless requested (a crowded environment yields dozens of raw
    /// addresses), except remembered devices are always listed regardless of name.
    fn listed(&self) -> Vec<&Device> {
        let Some(adapter) = self.adapter() else {
            return Vec::new();
        };
        let search = seeddesk_app_ui::search::Query::new(&self.applied_filter);
        self.snapshot
            .ordered(&adapter.path)
            .into_iter()
            .filter(|device| self.show_unnamed || device.named || device.paired)
            .filter(|device| device.matches(&search))
            .collect()
    }

    /// While row order is held, existing devices keep their slots, newly found ones append at the
    /// end, and vanished ones stay in place (faded) until the hold is released.
    #[must_use]
    pub fn entries(&self) -> Vec<Entry<'_>> {
        let listed = self.listed();
        let Some(held) = &self.held else {
            return listed
                .into_iter()
                .map(|device| Entry {
                    device,
                    group: device.state(),
                    gone: false,
                })
                .collect();
        };
        let live = listed
            .iter()
            .map(|device| (device.path.as_str(), *device))
            .collect::<HashMap<_, _>>();
        let kept = held
            .iter()
            .map(|(device, _)| device.path.as_str())
            .collect::<HashSet<_>>();
        let mut entries = held
            .iter()
            .map(|(device, group)| match live.get(device.path.as_str()) {
                Some(live) => Entry {
                    device: live,
                    group: *group,
                    gone: false,
                },
                None => Entry {
                    device,
                    group: *group,
                    gone: true,
                },
            })
            .collect::<Vec<_>>();
        entries.extend(
            listed
                .into_iter()
                .filter(|device| !kept.contains(device.path.as_str()))
                .map(|device| Entry {
                    device,
                    group: device.state(),
                    gone: false,
                }),
        );
        entries
    }

    #[must_use]
    pub fn visible(&self) -> Vec<&Device> {
        self.entries()
            .into_iter()
            .map(|entry| entry.device)
            .collect()
    }

    #[must_use]
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut heading = None;
        for (at, entry) in self.entries().into_iter().enumerate() {
            if heading != Some(entry.group) {
                heading = Some(entry.group);
                rows.push(Row::Heading(entry.group));
            }
            rows.push(Row::Device(at));
        }
        rows
    }

    #[must_use]
    pub fn selection(&self) -> Option<&Device> {
        let adapter = self.adapter()?;
        self.snapshot
            .device(self.selected.as_deref()?)
            .filter(|device| device.adapter == adapter.path)
    }

    #[must_use]
    pub fn selection_at(&self) -> Option<usize> {
        let selected = self.selected.as_deref()?;
        self.visible()
            .iter()
            .position(|device| device.path == selected)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn holding(&self) -> bool {
        self.held.is_some()
    }

    /// Hold the order of the rows still, or let it go. Answers whether the
    /// list moved.
    fn hold(&mut self, hold: bool) -> bool {
        match (hold, self.held.is_some()) {
            (true, false) => {
                let held = self
                    .entries()
                    .into_iter()
                    .map(|entry| (entry.device.clone(), entry.group))
                    .collect();
                self.held = Some(held);
                false
            }
            (false, true) => {
                self.held = None;
                self.scroll.clamp(self.list_extent());
                true
            }
            _ => false,
        }
    }

    /// The person changed what the list is — a filter, another radio, the
    /// unnamed devices — so a held order starts again from the new list.
    fn hold_again(&mut self) {
        if self.held.take().is_some() {
            self.hold(true);
        }
    }

    fn settle_hold(&mut self) -> bool {
        let over = self
            .pointer
            .is_some_and(|(x, y)| layout::compute(self).list.area.holds(x, y));
        self.hold(self.pressed_in_list || over)
    }

    pub(super) fn exchange_snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    pub fn update(&mut self, update: Update) -> bool {
        match update {
            Update::OrdinarySettled { id, ask, refusal } => {
                if !self.requests.iter().any(|r| r.id == id) {
                    return false;
                }
                self.settled_id(Some(id), ask, refusal)
            }
            Update::Superseded(id) => {
                let before = self.requests.len();
                self.requests.retain(|r| r.id != id);
                before != self.requests.len()
            }
            Update::Discovery {
                owner,
                bus_id,
                adapters,
            } => {
                if owner != self.snapshot.owner
                    || self
                        .snapshot
                        .binding
                        .as_ref()
                        .is_some_and(|binding| bus_id.as_ref() != Some(&binding.bus_id))
                {
                    return false;
                }
                self.owned_searches = adapters.into_iter().collect();
                let owned = &self.owned_searches;
                self.requests.retain(|request| request.answered.is_none()
                    || !matches!(&request.ask, Ask::Search { adapter, on, .. } if owned.contains(adapter) != *on));
                self.forget_notes();
                true
            }
            Update::Seen(snapshot) => self.adopt(*snapshot),
            Update::Lost(reason) => {
                let reason = DeferredText::from(reason);
                self.owned_searches.clear();
                let changed = self.trouble.as_ref() != Some(&reason);
                self.trouble = Some(reason);
                // Nothing will confirm an answered request on a radio that
                // cannot be read.
                self.requests.retain(|request| request.answered.is_none());
                if self.snapshot != Snapshot::default() {
                    self.snapshot = Snapshot::default();
                    self.selected = None;
                    self.forgetting = None;
                }
                changed
            }
            Update::Settled { ask, refusal } => self.settled(ask, refusal),
        }
    }

    fn adopt(&mut self, snapshot: Snapshot) -> bool {
        // A radio that came back saying exactly what it said before it went is
        // still news, because the line about it being gone is still on the
        // window.
        let complained = self.trouble.take().is_some();
        if self.snapshot.owner != snapshot.owner || self.snapshot.binding != snapshot.binding {
            self.owned_searches.clear();
            // Ordinary receipts retain their own identity/connection. An old
            // incarnation cannot complete a control on its replacement.
            self.requests.retain(|request| !request.handed);
        }
        self.name_devices(&snapshot);
        let confirmed = self.confirm(&snapshot);
        if self.snapshot == snapshot {
            self.forget_notes();
            return complained | confirmed;
        }
        self.snapshot = snapshot;
        let snapshot = &self.snapshot;
        if let Some(held) = &mut self.held {
            for (device, _) in held.iter_mut() {
                if let Some(now) = snapshot.device(&device.path) {
                    device.clone_from(now);
                }
            }
        }
        if self.adapter_path.is_none() {
            if let Some(adapter) = self.snapshot.adapters.first() {
                self.adapter_path = Some(adapter.path.clone());
                self.adapter_owner.clone_from(&self.snapshot.owner);
                self.adapter_binding.clone_from(&self.snapshot.binding);
            }
        }
        if self.adapter_missing() {
            self.held = None;
            self.pressed = None;
            self.pressed_in_list = false;
            self.pressing.cancel();
        }
        // A device that has been forgotten, or that was never more than an
        // advertisement, stops being selected rather than leaving the buttons
        // pointing at nothing.
        if self.selection().is_none() {
            self.selected = None;
        }
        if self.forgetting.as_ref().is_some_and(|forgetting| {
            !forgetting
                .ask
                .device()
                .and_then(|path| self.snapshot.device(path))
                .is_some_and(|device| device.paired)
        }) {
            self.forgetting = None;
        }
        self.forget_notes();
        self.scroll.clamp(self.list_extent());
        true
    }

    /// Give every device the read names a command of its own, kept for as
    /// long as the page knows the device, and let go of the ones it no longer
    /// does. A number is never given out twice.
    fn name_devices(&mut self, snapshot: &Snapshot) {
        let held = self.held.as_ref();
        self.device_commands.retain(|path, _| {
            snapshot.device(path).is_some()
                || held.is_some_and(|held| held.iter().any(|(device, _)| &device.path == path))
        });
        for device in &snapshot.devices {
            if !self.device_commands.contains_key(&device.path) {
                self.device_commands
                    .insert(device.path.clone(), self.next_device_command);
                self.next_device_command = self.next_device_command.saturating_add(1);
            }
        }
    }

    /// Let go of the answered requests this read confirms, and of those that
    /// two reads since have not. Answers whether any went.
    fn confirm(&mut self, snapshot: &Snapshot) -> bool {
        let before = self.requests.len();
        let owned = &self.owned_searches;
        self.requests.retain_mut(|request| {
            let Some((_, reads)) = &mut request.answered else {
                return true;
            };
            *reads += 1;
            let confirmed = match &request.ask {
                Ask::Search { adapter, on, .. } => owned.contains(adapter) == *on,
                _ => holds(&request.ask, snapshot),
            };
            !confirmed && *reads < 2
        });
        before != self.requests.len()
    }

    /// Let go of every answered request a newer one about the same control
    /// has replaced: the control shows the newest, and an older answer
    /// coming back must not turn it over again.
    fn drop_superseded(&mut self) {
        let controls = self
            .requests
            .iter()
            .map(|request| control(&request.ask).map(|(kind, path)| (kind, path.to_owned())))
            .collect::<Vec<_>>();
        let mut at = 0;
        self.requests.retain(|request| {
            let index = at;
            at += 1;
            request.answered.is_none()
                || controls[index].is_none()
                || !controls[index + 1..].contains(&controls[index])
        });
    }

    fn settled(
        &mut self,
        ask: Ask,
        refusal: Option<seeddesk_locale::message_value::DeferredText>,
    ) -> bool {
        self.settled_id(None, ask, refusal)
    }

    fn settled_id(
        &mut self,
        id: Option<u64>,
        ask: Ask,
        refusal: Option<seeddesk_locale::message_value::DeferredText>,
    ) -> bool {
        // The window's own reads ask for no words about them.
        if ask == Ask::Refresh {
            return false;
        }
        // Only the one occurrence is taken off: the same device may be asked
        // for twice in a row, and both are waiting.
        if let Some(at) = self.requests.iter().position(|request| {
            request.answered.is_none() && id.map_or(request.ask == ask, |id| request.id == id)
        }) {
            if refusal.is_some() {
                self.requests.remove(at);
            } else {
                self.requests[at].answered = Some((self.now, 0));
                self.drop_superseded();
            }
        }
        let refused = refusal.is_some();
        match refusal {
            Some(text) => say(&mut self.note, text, Tone::Trouble),
            None => say(&mut self.note, ask.done(), Tone::Success),
        }
        self.note_about = Some((ask, refused));
        true
    }

    /// Take back the last thing said once the radio says otherwise: a switch
    /// standing on under "Bluetooth is off." is a line nobody can trust.
    fn forget_notes(&mut self) {
        let Some((ask, refused)) = &self.note_about else {
            return;
        };
        if self
            .requests
            .iter()
            .any(|request| control(&request.ask) == control(ask))
        {
            return;
        }
        let confirmed = match ask {
            Ask::Search { adapter, on, .. } => self.owned_searches.contains(adapter) == *on,
            _ => holds(ask, &self.snapshot),
        };
        if confirmed == *refused {
            self.note.clear();
            self.note_about = None;
        }
    }

    pub fn tick(&mut self, now: Instant) -> bool {
        let before = self.status();
        self.now = Some(now);
        let count = self.requests.len();
        self.requests.retain(|request| match request.answered {
            Some((Some(at), _)) => now.saturating_duration_since(at) < CONFIRMING,
            _ => true,
        });
        let expired = count != self.requests.len();
        let running = self.searching();
        if running {
            let since = *self.searching_since.get_or_insert(now);
            let stopping = self.requests.iter().any(|request| {
                request.answered.is_none() && matches!(request.ask, Ask::Search { on: false, .. })
            });
            if now.saturating_duration_since(since) >= SEARCH_LIMIT && !stopping {
                self.stop_search();
            }
        } else {
            self.searching_since = None;
        }
        if expired {
            self.forget_notes();
        }
        expired || before != self.status()
    }

    /// The next moment the window changes on its own, without a read: a
    /// connection that has taken long, a search that has heard nothing or run
    /// long enough, a request no read has confirmed.
    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        let mut moments = Vec::new();
        for request in &self.requests {
            match (request.answered, request.sent) {
                (Some((Some(at), _)), _) => moments.push(at + CONFIRMING),
                (None, Some(sent)) if matches!(request.ask, Ask::Connect { .. }) => {
                    moments.push(sent + STILL_TRYING);
                }
                _ => {}
            }
        }
        if let Some(since) = self.searching_since {
            moments.extend([since + SILENT_SEARCH, since + SEARCH_LIMIT]);
        }
        let now = self.now?;
        moments.into_iter().filter(|moment| *moment > now).min()
    }

    #[must_use]
    pub const fn now(&self) -> Option<Instant> {
        self.now
    }

    #[must_use]
    pub fn wait(&self) -> Option<Duration> {
        Some(self.deadline()?.saturating_duration_since(self.now?))
    }

    pub fn turned(&mut self, seconds: f64) -> bool {
        if !self.is_working() {
            return false;
        }
        self.phase = (self.phase + seconds) % 1.0;
        true
    }

    #[must_use]
    pub fn is_working(&self) -> bool {
        !self.requests.is_empty() || self.searching()
    }

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn pending(&self) -> Vec<&Ask> {
        self.requests
            .iter()
            .filter(|request| request.answered.is_none())
            .map(|request| &request.ask)
            .collect()
    }

    /// Nothing is left to carry the requests still waiting for an answer.
    pub fn abandon(&mut self) {
        self.requests.retain(|request| request.answered.is_some());
    }

    fn shown<T>(&self, of: impl Fn(&Request) -> Option<T>) -> Option<T> {
        self.requests
            .iter()
            .rev()
            .filter(|request| !request.called_off(&self.requests))
            .find_map(of)
    }

    /// Whether the radio this window is about is on, which is where its switch
    /// stands: as asked for, until a read says otherwise.
    #[must_use]
    pub fn powered(&self) -> bool {
        let Some(adapter) = self.adapter() else {
            return false;
        };
        self.shown(|r| match &r.ask {
            Ask::Power { adapter: p, on, .. } if *p == adapter.path => Some(*on),
            _ => None,
        })
        .unwrap_or(adapter.powered)
    }

    #[must_use]
    pub fn searching(&self) -> bool {
        let Some(adapter) = self.adapter() else {
            return false;
        };
        self.shown(|r| match &r.ask {
            Ask::Search { adapter: p, on, .. } if *p == adapter.path => Some(*on),
            _ => None,
        })
        .unwrap_or_else(|| self.owned_searches.contains(&adapter.path))
    }

    #[must_use]
    pub fn trusted(&self, device: &Device) -> bool {
        self.shown(|r| match &r.ask {
            Ask::Trust { device: p, on, .. } if *p == device.path => Some(*on),
            _ => None,
        })
        .unwrap_or(device.trusted)
    }

    #[must_use]
    pub fn linking(&self, device: &Device) -> Linking {
        let resting = if !device.paired {
            Linking::Unpaired
        } else {
            Linking::Disconnected
        };
        self.shown(|request| {
            if request.ask.device() != Some(device.path.as_str()) {
                return None;
            }
            Some(match (&request.ask, request.answered.is_some()) {
                (Ask::Connect { .. }, false) => Linking::Connecting,
                (Ask::Connect { .. }, true) => Linking::Connected,
                (Ask::Disconnect { .. } | Ask::CancelConnect { .. }, false) => {
                    Linking::Disconnecting
                }
                (Ask::Disconnect { .. } | Ask::CancelConnect { .. }, true) => resting,
                _ => return None,
            })
        })
        .unwrap_or(if device.connected {
            Linking::Connected
        } else {
            resting
        })
    }

    /// Whether a control is drawn with the turning mark beside it: what it
    /// shows was asked for and no read has confirmed it yet.
    #[must_use]
    pub fn busy(&self, target: Target) -> bool {
        let about = |ask: &Ask| match target {
            Target::Power | Target::Search => {
                ask.adapter().is_some()
                    && ask.adapter() == self.adapter().map(|adapter| adapter.path.as_str())
                    && matches!(
                        (target, ask),
                        (Target::Power, Ask::Power { .. }) | (Target::Search, Ask::Search { .. })
                    )
            }
            Target::Connect | Target::Trust => {
                ask.device().is_some()
                    && ask.device() == self.selected.as_deref()
                    && matches!(
                        (target, ask),
                        (
                            Target::Connect,
                            Ask::Connect { .. }
                                | Ask::Disconnect { .. }
                                | Ask::CancelConnect { .. }
                                | Ask::Pair { .. }
                        ) | (Target::Trust, Ask::Trust { .. })
                    )
            }
            _ => false,
        };
        self.requests
            .iter()
            .filter(|request| !request.called_off(&self.requests))
            .any(|request| about(&request.ask))
    }

    /// Status line priority: active request, then trouble, then unanswered search, then last note,
    /// otherwise device-count summary.
    #[must_use]
    pub fn status(&self) -> Words {
        if let Some(request) = self
            .requests
            .iter()
            .rev()
            .find(|request| request.answered.is_none() && !request.called_off(&self.requests))
        {
            let long = matches!((request.sent, self.now), (Some(sent), Some(now)) if now.saturating_duration_since(sent) >= STILL_TRYING);
            let msg = if long {
                request.ask.still_doing()
            } else {
                request.ask.doing()
            };
            return Words::quiet(DeferredText::from(msg).to_string());
        }
        if let Some(trouble) = &self.trouble {
            let lang = seeddesk_app_services::regional::preferences().language;
            return Words::trouble(trouble.for_language(lang));
        }
        if self.unanswered_search() && !self.note.is_trouble() {
            return Words::trouble(tr(
                "Nothing has answered the search. If devices nearby are in pairing mode, switch Bluetooth off and on, or replug the adapter.",
            ));
        }
        self.note.or_else(|| Words::quiet(self.summary()))
    }

    fn unanswered_search(&self) -> bool {
        let Some(adapter) = self.adapter() else {
            return false;
        };
        let long = matches!((self.searching_since, self.now), (Some(since), Some(now)) if now.saturating_duration_since(since) >= SILENT_SEARCH);
        long && adapter.discovering
            && self.searching()
            && self.snapshot.answered(&adapter.path) == 0
    }

    fn summary(&self) -> String {
        if self.adapter().is_none() {
            return tr(
                if self.adapter_missing() && !self.snapshot.adapters.is_empty() {
                    "The selected Bluetooth adapter is unavailable."
                } else {
                    "This machine has no Bluetooth adapter."
                },
            )
            .to_owned();
        }
        if !self.powered() {
            return tr("Bluetooth is off. Switch it on to look for devices.").to_owned();
        }
        let searching = self.searching();
        let visible = self.entries();
        let shown = visible.iter().filter(|e| !e.gone).count();
        let connected = visible
            .iter()
            .filter(|e| !e.gone && e.device.connected)
            .count();
        if shown == 0 {
            return tr(if searching {
                "Searching. Nothing found yet."
            } else {
                "Nothing on the list. Press Search for devices."
            })
            .to_owned();
        }
        let key = match (connected > 0, searching) {
            (false, false) => "bluetooth.devices",
            (false, true) => "bluetooth.search.devices",
            (true, false) => "bluetooth.connected.devices",
            (true, true) => "bluetooth.search.connected.devices",
        };
        let count = seeddesk_app_services::regional::integer(shown);
        if connected > 0 {
            let conn = seeddesk_app_services::regional::integer(connected);
            plural(
                key,
                shown as u64,
                &[("count", &count), ("connected", &conn)],
            )
        } else {
            plural(key, shown as u64, &[("count", &count)])
        }
    }

    pub fn pointer_moved(&mut self, x: f64, y: f64) -> bool {
        self.pointer = Some((x, y));
        if let Some(forgetting) = &mut self.forgetting {
            return forgetting
                .question
                .pointer_moved(Some((whole_pixel(x), whole_pixel(y))));
        }
        let mut changed = self.settle_hold();
        let layout = layout::compute(self);
        if self.scroll.held() {
            return self.scroll.drag(layout.list.bar, x, y, layout.list.extent) | changed;
        }
        let hovered = layout.target(x, y);
        changed |= hovered != self.hovered;
        self.hovered = hovered;
        changed
    }

    pub fn pointer_left(&mut self) -> bool {
        self.pointer = None;
        if let Some(forgetting) = &mut self.forgetting {
            forgetting.question.pointer_moved(None);
        }
        let changed = self.hovered.is_some() | self.pressing.cancel();
        self.hovered = None;
        self.pressed = None;
        self.pressed_in_list = false;
        self.filter_queries.release();
        self.apply_pending_filter();
        self.hold(false) | changed
    }

    /// Whatever the pointer is on is on again, which is what a press that
    /// changed the window has to do before the next frame.
    fn refresh_hover(&mut self) {
        if let Some((x, y)) = self.pointer {
            self.hovered = layout::compute(self).target(x, y);
        }
    }

    /// Button state under the pointer for the shared cursor: list rows count as buttons (selecting
    /// a device), while Target::Filter is excluded so it keeps the text/arrow cursor.
    #[must_use]
    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        if let Some(forgetting) = &self.forgetting {
            let hovered = forgetting.question.hovered()?;
            return Some(forgetting.question.state(hovered));
        }
        let target = self.hovered?;
        if target == Target::Filter {
            return None;
        }
        Some(
            self.pressing
                .state(&target, Some(&target), self.enabled(target)),
        )
    }

    pub fn press(&mut self) -> bool {
        if let Some(forgetting) = &mut self.forgetting {
            return forgetting.question.press();
        }
        let Some((x, y)) = self.pointer else {
            return false;
        };
        let layout = layout::compute(self);
        if layout.list.area.holds(x, y) {
            self.filter_queries.press(());
            self.pressed_in_list = true;
            self.hold(true);
        }
        if self.scroll.press(layout.list.bar, x, y, layout.list.extent) {
            self.pressed = Some(Pressed {
                enabled: false,
                row: None,
                ask: None,
            });
            self.hovered = None;
            return true;
        }
        let target = layout.target(x, y);
        self.pressed = Some(Pressed {
            enabled: target.is_some_and(|target| self.enabled(target)),
            row: target.and_then(|target| match target {
                Target::Row(at) => self.visible().get(at).map(|device| device.path.clone()),
                _ => None,
            }),
            ask: target
                .filter(|target| self.enabled(*target))
                .and_then(|target| self.ask_for(target)),
        });
        let mut changed = self.pressing.press(target);
        if target == Some(Target::Filter) {
            let index = theme::field().index_at(
                &self.text,
                &self.filter,
                layout.toolbar.filter_text,
                whole_pixel(x),
            );
            self.filter.place_caret(index, false);
            changed = true;
        }
        changed
    }

    /// Fires only if the control still offers the exact action captured on press; if a read flipped
    /// the control meanwhile, release is a no-op rather than triggering the opposite.
    pub fn release(&mut self) -> bool {
        if self.forgetting.is_some() {
            return self.answer_question(Question::release);
        }
        let captured = self.pressed.take();
        let held = self.pressing.armed().is_some() || self.filter_queries.protected();
        self.refresh_hover();
        let target = self.pressing.release(self.hovered.as_ref());
        let scrolled = self.scroll.release();
        if let (Some(target), Some(captured)) = (target, captured) {
            if captured.enabled && self.enabled(target) {
                match captured.row {
                    Some(path) => {
                        if matches!(target, Target::Row(at) if self.visible().get(at).is_some_and(|device| device.path == path))
                        {
                            self.selected = Some(path);
                            self.show_selection();
                        }
                    }
                    None => {
                        if self.ask_for(target) == captured.ask {
                            self.activate_command_target(target);
                        }
                    }
                }
            }
        }
        self.pressed_in_list = false;
        self.filter_queries.release();
        let filtered = self.apply_pending_filter();
        let settled = self.settle_hold();
        self.refresh_hover();
        held | scrolled | settled | filtered
    }

    fn filter_changed(&mut self) {
        if let Some(query) = self.filter_queries.offer(self.filter.text().to_owned()) {
            self.apply_filter(query);
        }
    }
    fn apply_pending_filter(&mut self) -> bool {
        if let Some(query) = self.filter_queries.take_ready() {
            self.apply_filter(query);
            true
        } else {
            false
        }
    }
    fn apply_filter(&mut self, query: String) {
        if query == self.applied_filter {
            return;
        }
        self.applied_filter = query;
        self.hold_again();
        self.scroll.reset();
        self.scroll.clamp(self.list_extent());
        self.refresh_hover();
    }

    fn ask_for(&self, target: Target) -> Option<Ask> {
        Some(match target {
            Target::Power | Target::Search => {
                let a = self.adapter()?;
                let (adapter, label) = (a.path.clone(), a.name.clone());
                if target == Target::Power {
                    Ask::Power {
                        adapter,
                        label,
                        on: !self.powered(),
                    }
                } else {
                    Ask::Search {
                        adapter,
                        label,
                        on: !self.searching(),
                    }
                }
            }
            Target::Connect | Target::Remember | Target::Forget | Target::Trust => {
                let d = self.selection()?;
                let (device, address, label) = (d.path.clone(), d.address.clone(), d.name.clone());
                match target {
                    Target::Connect => match self.linking(d) {
                        Linking::Unpaired => Ask::Pair {
                            device,
                            address,
                            label,
                        },
                        Linking::Disconnected => Ask::Connect {
                            device,
                            address,
                            label,
                        },
                        Linking::Connected => Ask::Disconnect {
                            device,
                            address,
                            label,
                        },
                        Linking::Connecting => Ask::CancelConnect {
                            device,
                            address,
                            label,
                        },
                        Linking::Disconnecting => return None,
                    },
                    Target::Remember => Ask::Remember {
                        device,
                        address,
                        label,
                    },
                    Target::Forget => Ask::Forget {
                        adapter: d.adapter.clone(),
                        device,
                        address,
                        label,
                    },
                    Target::Trust => Ask::Trust {
                        device,
                        address,
                        label,
                        on: !self.trusted(d),
                    },
                    _ => unreachable!(),
                }
            }
            Target::Files | Target::Adapter | Target::Filter | Target::Unnamed | Target::Row(_) => {
                return None
            }
        })
    }

    fn activate_command_target(&mut self, target: Target) {
        match target {
            Target::Files => self.effects.push(Effect::OpenFiles),
            Target::Filter => {}
            Target::Adapter => self.next_adapter(),
            Target::Unnamed => {
                self.show_unnamed = !self.show_unnamed;
                self.hold_again();
                self.scroll.clamp(self.list_extent());
            }
            Target::Row(at) => self.select_row(at),
            Target::Forget => {
                if let Some(ask) = self.ask_for(target) {
                    self.forgetting = Some(Forgetting::new(ask));
                    self.pressing.cancel();
                    self.hovered = None;
                    self.place_question();
                    if let Some((x, y)) = self.pointer {
                        self.pointer_moved(x, y);
                    }
                }
            }
            Target::Power | Target::Search | Target::Connect | Target::Remember | Target::Trust => {
                if let Some(ask) = self.ask_for(target) {
                    self.request(ask);
                }
            }
        }
    }

    fn answer_question(
        &mut self,
        answer: impl FnOnce(&mut Question<bool>) -> Answer<bool>,
    ) -> bool {
        let Some(forgetting) = &mut self.forgetting else {
            return false;
        };
        match answer(&mut forgetting.question) {
            Answer::Nothing => false,
            Answer::Changed => true,
            Answer::Answered(forget) => {
                if let Some(forgetting) = self.forgetting.take() {
                    if forget {
                        self.request(forgetting.ask);
                    }
                }
                self.refresh_hover();
                true
            }
        }
    }

    pub fn scroll_by(&mut self, rows: isize) -> bool {
        if self.forgetting.is_some() {
            return false;
        }
        let row = isize::try_from(theme::row_height()).unwrap_or(0);
        self.scroll
            .scroll_by(rows.saturating_mul(row), self.list_extent())
    }

    fn list_extent(&self) -> Extent {
        layout::compute(self).list.extent
    }

    /// Key routing precedence: an active modal question takes all keys; otherwise list navigation
    /// (arrows/Enter) runs before the filter, and typing goes to the filter without clicking.
    pub fn key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        if self.forgetting.is_some() {
            return self.answer_question(|question| question.key(key, modifiers));
        }
        let (press, symbol) = seeddesk_app_widgets::commands::press(key, typed, modifiers);
        if let Some(c) = self.command_table().matching(&press, symbol) {
            let action = c.action;
            return self.run_table_command(action);
        }

        match key {
            Key::Up | Key::Down | Key::PageUp | Key::PageDown => return self.walk(key),
            Key::Escape => {
                if self.filter.is_empty() && self.selected.is_none() {
                    return false;
                }
                self.dismiss();
                return true;
            }
            _ => {}
        }
        self.filter_key(key, modifiers, typed)
    }

    fn dismiss(&mut self) {
        self.filter.set("");
        self.selected = None;
        self.filter_changed();
    }

    fn filter_key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        let before = self.filter.text().to_owned();
        let edited = if let Some(field_key) = text_field_key(key, typed, modifiers) {
            match self.filter.key(field_key, modifiers) {
                FieldOutcome::Ignored => false,
                FieldOutcome::Edited => true,
                // The shared window input handles clipboard requests.
                FieldOutcome::Command(
                    TextFieldCommand::Copy
                    | TextFieldCommand::Cut
                    | TextFieldCommand::Paste
                    | TextFieldCommand::Undo
                    | TextFieldCommand::Redo,
                ) => false,
                FieldOutcome::Command(TextFieldCommand::Edit(_)) => true,
            }
        } else if key == Key::Character && !modifiers.control && !modifiers.logo {
            typed.is_some_and(|typed| self.filter.insert(typed))
        } else {
            false
        };
        if self.filter.text() != before {
            self.filter_changed();
        }
        edited
    }

    fn walk(&mut self, key: Key) -> bool {
        let entries = self.entries();
        let visible = entries.len();
        if visible == 0 {
            return false;
        }
        let last = visible - 1;
        let page = usize::try_from(
            (layout::compute(self).list.rows_area.height / theme::row_height()).max(1),
        )
        .unwrap_or(1);
        let at = match (self.selection_at(), key) {
            (None, Key::Up | Key::PageUp) => last,
            (None, _) => 0,
            (Some(at), Key::Up) => at.saturating_sub(1),
            (Some(at), Key::Down) => (at + 1).min(last),
            (Some(at), Key::PageUp) => at.saturating_sub(page),
            (Some(at), _) => (at + page).min(last),
        };
        self.select_row(at);
        true
    }

    fn select_row(&mut self, at: usize) {
        let Some(device) = self
            .entries()
            .get(at)
            .filter(|entry| !entry.gone)
            .map(|entry| entry.device.path.clone())
        else {
            return;
        };
        self.selected = Some(device);
        self.show_selection();
    }

    fn show_selection(&mut self) {
        let Some(at) = self.selection_at() else {
            return;
        };
        let layout = layout::compute(self);
        let mut top = 0;
        for row in self.rows() {
            if row == Row::Device(at) {
                break;
            }
            top += row.height();
        }
        let pixels = |length: i32| usize::try_from(length).unwrap_or(0);
        self.scroll
            .reveal(pixels(top), pixels(theme::row_height()), layout.list.extent);
    }

    pub(super) fn next_adapter(&mut self) {
        if !self.can_change_adapter() {
            return;
        }
        let next = self
            .adapter_at()
            .map_or(0, |at| (at + 1) % self.snapshot.adapters.len());
        self.adapter_path = Some(self.snapshot.adapters[next].path.clone());
        self.adapter_owner.clone_from(&self.snapshot.owner);
        self.adapter_binding.clone_from(&self.snapshot.binding);
        self.selected = None;
        self.hold_again();
        self.scroll.reset();
    }

    /// Stop the search this window shows running. The page asks for this when
    /// it is put away, and a search that has run long enough asks on its own.
    pub fn stop_search(&mut self) {
        let mut paths = self.owned_searches.clone();
        for request in &self.requests {
            if let Ask::Search {
                adapter, on: true, ..
            } = &request.ask
            {
                paths.insert(adapter.clone());
            }
        }
        for path in paths {
            let Some(adapter) = self.snapshot.adapters.iter().find(|a| a.path == path) else {
                continue;
            };
            let ask = Ask::Search {
                adapter: adapter.path.clone(),
                label: adapter.name.clone(),
                on: false,
            };
            self.request(ask);
        }
    }

    /// Connect a device that has just been paired, which is the rest of what
    /// pressing Pair asked for.
    pub fn connect_after_pairing(&mut self, paired: &Ask) {
        if let Ask::Pair {
            device,
            address,
            label,
        } = paired
        {
            self.request(Ask::Connect {
                device: device.clone(),
                address: address.clone(),
                label: label.clone(),
            });
        }
    }

    fn request(&mut self, ask: Ask) {
        let Some(next) = self.next_request.checked_add(1) else {
            return;
        };
        let id = self.next_request;
        self.next_request = next;
        self.note.clear();
        self.note_about = None;
        self.requests.push(Request {
            id,
            handed: false,
            ask: ask.clone(),
            sent: self.now,
            answered: None,
        });
        self.drop_superseded();
        self.effects.push(Effect::Ask(ask));
    }

    /// Tag the exact occurrence handed to the ordinary dispatcher. Equal
    /// requests and late answers cannot settle a newer occurrence.
    pub(super) fn ordinary_ticket(&mut self, ask: &Ask) -> Option<super::bluez::ordinary::Ticket> {
        let request = self
            .requests
            .iter_mut()
            .find(|r| !r.handed && r.answered.is_none() && &r.ask == ask)?;
        request.handed = true;
        Some(super::bluez::ordinary::Ticket {
            id: request.id,
            ask: ask.clone(),
            owner: self.snapshot.owner.clone(),
            binding: self.snapshot.binding.clone(),
        })
    }

    /// Per-control gating: each control waits only on itself, so a slow Connect does not disable
    /// Power, Search, or other devices.
    #[must_use]
    pub fn enabled(&self, target: Target) -> bool {
        if self.forgetting.is_some() {
            return false;
        }
        let powered = self.powered();
        let device = self.selection();
        let pairing = self.requests.iter().any(|request| request.ask.is_pairing());
        match target {
            Target::Filter | Target::Unnamed | Target::Files => true,
            Target::Power => self.adapter().is_some(),
            Target::Adapter => self.can_change_adapter(),
            Target::Search => powered,
            Target::Row(at) => self.entries().get(at).is_some_and(|entry| !entry.gone),
            Target::Connect => device.is_some_and(|device| match self.linking(device) {
                Linking::Unpaired => powered && !pairing,
                Linking::Disconnected | Linking::Connected => powered,
                Linking::Connecting => true,
                Linking::Disconnecting => false,
            }),
            Target::Remember => powered && !pairing && device.is_some_and(|device| !device.paired),
            Target::Forget | Target::Trust => device.is_some_and(|device| device.paired),
        }
    }

    #[must_use]
    pub fn connect_label(&self) -> &'static str {
        tr(match self.selection().map(|device| self.linking(device)) {
            Some(Linking::Unpaired) => "Pair",
            Some(Linking::Connected) => "Disconnect",
            Some(Linking::Connecting | Linking::Disconnecting) => "Cancel",
            Some(Linking::Disconnected) | None => "Connect",
        })
    }

    #[must_use]
    pub fn search_label(&self) -> &'static str {
        tr(if self.searching() {
            "Stop searching"
        } else {
            "Search for devices"
        })
    }
}

#[cfg(test)]
#[path = "app_residual_tests.rs"]
mod residual_tests;

impl Request {
    /// Whether a later request called this connection off: a Connect that a
    /// Cancel followed no longer says what the button shows.
    fn called_off(&self, requests: &[Request]) -> bool {
        let Ask::Connect { device, .. } = &self.ask else {
            return false;
        };
        self.answered.is_none()
            && requests
                .iter()
                .skip_while(|request| !std::ptr::eq(*request, self))
                .any(|request| matches!(&request.ask, Ask::CancelConnect { device: other, .. } if other == device))
    }
}

/// Which control a request is about, so that the last thing said about it is
/// taken back only when nothing more about it is under way.
fn control(ask: &Ask) -> Option<(u8, &str)> {
    match ask {
        Ask::Refresh => None,
        Ask::Power { adapter, .. } => Some((0, adapter)),
        Ask::Search { adapter, .. } => Some((1, adapter)),
        Ask::Trust { device, .. } => Some((2, device)),
        Ask::Connect { device, .. }
        | Ask::Disconnect { device, .. }
        | Ask::CancelConnect { device, .. }
        | Ask::Remember { device, .. }
        | Ask::Pair { device, .. }
        | Ask::Forget { device, .. } => Some((3, device)),
    }
}

/// Whether one read shows what a request asked for. Something that is no
/// longer there to show it counts as shown: there is nothing left to draw.
fn holds(ask: &Ask, snapshot: &Snapshot) -> bool {
    let adapter = |path: &str| {
        snapshot
            .adapters
            .iter()
            .find(|adapter| adapter.path == path)
    };
    match ask {
        Ask::Refresh => true,
        Ask::Power {
            adapter: path, on, ..
        } => adapter(path).is_none_or(|a| a.powered == *on),
        Ask::Search {
            adapter: path, on, ..
        } => adapter(path).is_none_or(|a| a.discovering == *on),
        Ask::Connect { device, .. } => snapshot.device(device).is_none_or(|d| d.connected),
        Ask::Disconnect { device, .. } | Ask::CancelConnect { device, .. } => {
            snapshot.device(device).is_none_or(|d| !d.connected)
        }
        Ask::Remember { device, .. } | Ask::Pair { device, .. } => {
            snapshot.device(device).is_none_or(|d| d.paired)
        }
        Ask::Forget { device, .. } => snapshot.device(device).is_none_or(|d| !d.paired),
        Ask::Trust { device, on, .. } => snapshot.device(device).is_none_or(|d| d.trusted == *on),
    }
}

impl seeddesk_app_widgets::field_input::Host for App {
    fn text_field(&self) -> Option<seeddesk_app_widgets::field_input::View<'_>> {
        if let Some(panel) = &self.pairing {
            return panel.field_view(&self.text);
        }
        if self.forgetting.is_some() {
            return None;
        }
        let area = super::layout::compute(self).toolbar.filter_text;
        Some(theme::field().view(&self.text, &self.filter, area))
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        if let Some(panel) = &mut self.pairing {
            return panel.field_at(&self.text, x, y);
        }
        self.forgetting.is_none() && super::layout::compute(self).toolbar.filter.holds(x, y)
    }
    fn text_field_mut(&mut self) -> Option<&mut Field> {
        if let Some(panel) = &mut self.pairing {
            return (panel.form.needs_input()
                && panel.form.focus == super::pair_form::Focus::Field)
                .then_some(&mut panel.form.field);
        }
        if self.forgetting.is_some() {
            return None;
        }
        Some(&mut self.filter)
    }
    fn insert_field_text(&mut self, text: &str) -> bool {
        if let Some(panel) = &mut self.pairing {
            panel.form.insert(text)
        } else if self.forgetting.is_some() {
            false
        } else {
            self.filter.insert(text)
        }
    }
    fn text_field_changed(&mut self) {
        if let Some(panel) = &mut self.pairing {
            panel.form.edited();
        } else {
            self.filter_changed();
        }
    }
}

impl App {
    fn command_name(&self, target: Target) -> String {
        match target {
            Target::Power => tr("Bluetooth power"),
            Target::Adapter => tr("Next Bluetooth adapter"),
            Target::Search => self.search_label(),
            Target::Unnamed => tr("Show unnamed devices"),
            Target::Connect => {
                if self
                    .selection()
                    .is_some_and(|d| self.linking(d) == Linking::Connecting)
                {
                    tr("Stop connecting")
                } else {
                    self.connect_label()
                }
            }
            Target::Remember => tr("Remember device"),
            Target::Forget => tr("Forget device"),
            Target::Trust => tr("Trust device"),
            Target::Files => super::exchange::label(),
            Target::Filter | Target::Row(_) => "",
        }
        .to_owned()
    }

    #[must_use]
    pub fn select_command(&self, path: &str) -> Option<u32> {
        self.device_commands.get(path).copied()
    }

    pub fn command_table(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        use seeddesk_app_drawing::icon::Common;
        use seeddesk_app_widgets::commands::{Command, Shortcut, Table};
        if let Some(forgetting) = &self.forgetting {
            return forgetting.question.commands().map(|index| {
                QUESTION_COMMANDS.saturating_add(u32::try_from(index).unwrap_or(u32::MAX))
            });
        }
        let mut table = Table::new(COMMANDS.iter().enumerate().map(|(i, target)| {
            let c = Command::new(
                u32::try_from(i).unwrap_or(u32::MAX),
                self.command_name(*target),
                Common::Grip,
            )
            .enabled(self.enabled(*target));
            match target {
                Target::Search => c.shortcut(Shortcut::function(5)),
                Target::Connect => c.shortcut(Shortcut::named(Key::Enter).any_modifiers()),
                _ => c,
            }
        }));
        for (at, entry) in self.entries().into_iter().enumerate() {
            let Some(action) = self.select_command(&entry.device.path) else {
                continue;
            };
            let name = fmt("Select {value}", &[("value", &entry.device.name)]);
            table.commands.push(
                Command::new(action, name, Common::Grip).enabled(self.enabled(Target::Row(at))),
            );
        }
        table.commands.push(
            Command::new(DISMISS_COMMAND, tr("Clear device search"), Common::Close)
                .enabled(!self.filter.is_empty() || self.selected.is_some())
                .shortcut(Shortcut::named(Key::Escape).any_modifiers()),
        );
        table
    }

    pub fn run_table_command(&mut self, action: u32) -> bool {
        if let Some(index) = action
            .checked_sub(QUESTION_COMMANDS)
            .filter(|_| self.forgetting.is_some())
        {
            let index = usize::try_from(index).unwrap_or(usize::MAX);
            return self.answer_question(|question| question.command(index));
        }
        if !self.command_table().get(action).is_some_and(|c| c.enabled) {
            return false;
        }
        if action == DISMISS_COMMAND {
            self.dismiss();
            return true;
        }
        if action >= DEVICE_COMMANDS {
            let Some(path) = self
                .device_commands
                .iter()
                .find(|(_, command)| **command == action)
                .map(|(path, _)| path.clone())
            else {
                return false;
            };
            let Some(at) = self.visible().iter().position(|device| device.path == path) else {
                return false;
            };
            self.select_row(at);
            self.refresh_hover();
            return true;
        }
        let Some(target) = usize::try_from(action)
            .ok()
            .and_then(|at| COMMANDS.get(at))
            .copied()
        else {
            return false;
        };
        self.activate_command_target(target);
        self.refresh_hover();
        true
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{App, Effect, Key, Linking, Row, Target, DISMISS_COMMAND};
    use crate::pages::bluetooth::bluez::{self, link::Update, Ask};
    use crate::pages::bluetooth::fixture;
    use crate::pages::bluetooth::model::{Device, Snapshot, State};
    use seeddesk_app_widgets::status_line::Tone;
    use seeddesk_settings_ui::test_support::{rect_centre, PLAIN};
    use seeddesk_ui::ButtonState;

    fn press_key(app: &mut App, key: Key) -> bool {
        app.key(key, PLAIN, None)
    }

    fn type_char(app: &mut App, ch: &str) -> bool {
        app.key(Key::Character, PLAIN, Some(ch))
    }

    fn settle(
        app: &mut App,
        ask: Ask,
        refusal: Option<seeddesk_locale::message_value::DeferredText>,
    ) -> bool {
        app.update(Update::Settled { ask, refusal })
    }

    fn asked(app: &mut App) -> Vec<Ask> {
        std::mem::take(&mut app.effects)
            .into_iter()
            .map(|effect| match effect {
                Effect::Ask(ask) => ask,
                Effect::OpenFiles => panic!("a radio action unexpectedly opened file transfers"),
            })
            .collect()
    }

    fn names(app: &App) -> Vec<String> {
        app.visible()
            .iter()
            .map(|device| device.name.clone())
            .collect()
    }

    fn seen(app: &mut App, change: impl FnOnce(&mut Snapshot)) -> bool {
        let mut snapshot = app.snapshot.clone();
        change(&mut snapshot);
        fixture::observe(app, snapshot)
    }

    fn device_mut<'a>(snapshot: &'a mut Snapshot, path: &str) -> &'a mut Device {
        snapshot
            .devices
            .iter_mut()
            .find(|device| device.path == path)
            .expect("a device of the fixture")
    }

    fn mouse_connect() -> Ask {
        Ask::Connect {
            device: fixture::MOUSE.to_owned(),
            address: "77:88:99:AA:BB:CC".to_owned(),
            label: "Desk Mouse".to_owned(),
        }
    }

    fn found(name: &str, path: &str) -> Device {
        Device {
            path: path.to_owned(),
            adapter: "/org/bluez/hci0".to_owned(),
            address: "00:00:00:00:00:01".to_owned(),
            name: name.to_owned(),
            named: true,
            signal: Some(-60),
            ..Device::default()
        }
    }

    fn over_list(app: &mut App) {
        let (x, y) = rect_centre(crate::pages::bluetooth::layout::compute(app).list.rows[0].area);
        app.pointer_moved(x, y);
    }

    /// Settings watched the power switch and the box beside a device for
    /// many seconds after a click, because a resting pointer held back every
    /// read. Every read now reaches every control at once.
    #[test]
    fn a_read_reaches_every_control_at_once_while_the_pointer_rests_on_the_page() {
        let mut app = fixture::app();
        app.selected = Some(fixture::HEADSET.into());
        let (x, y) = fixture::centre_of(&app, Target::Power);
        app.pointer_moved(x, y);
        assert!(app.powered());
        assert!(seen(&mut app, |snapshot| {
            snapshot.adapters[0].powered = false;
            let headset = device_mut(snapshot, fixture::HEADSET);
            headset.trusted = false;
            headset.connected = false;
        }));
        assert!(
            !app.powered(),
            "the switch follows the read under the pointer"
        );
        assert!(!app.trusted(app.selection().unwrap()));
        assert_eq!(app.connect_label(), "Connect");
        assert_eq!(
            app.status().text,
            "Bluetooth is off. Switch it on to look for devices."
        );
        let (x, y) = fixture::centre_of(&app, Target::Trust);
        app.pointer_moved(x, y);
        assert!(seen(&mut app, |snapshot| {
            snapshot.adapters[0].powered = true;
            device_mut(snapshot, fixture::HEADSET).trusted = true;
        }));
        assert!(app.powered() && app.trusted(app.selection().unwrap()));
    }

    /// Over the list, a read changes what each row says but not where the
    /// rows stand: a device found meanwhile goes to the end, and one that
    /// went keeps its place, faded and unpressable, until the pointer leaves.
    #[test]
    fn the_row_order_holds_only_while_the_pointer_is_over_the_list() {
        let mut app = fixture::app();
        over_list(&mut app);
        assert!(app.holding());
        assert!(seen(&mut app, |snapshot| {
            snapshot
                .devices
                .push(found("Aardvark Speaker", "/org/bluez/hci0/dev_found"));
            snapshot
                .devices
                .retain(|device| device.path != fixture::MOUSE);
            device_mut(snapshot, fixture::HEADSET).battery = Some(9);
        }));
        assert_eq!(
            names(&app),
            ["Studio Headset", "Desk Mouse", "Aardvark Speaker"],
            "found at the end, gone in place"
        );
        let entries = app.entries();
        assert!(entries[1].gone && !entries[0].gone && !entries[2].gone);
        assert_eq!(
            entries[0].device.battery,
            Some(9),
            "rows still say what is true"
        );
        assert!(
            !app.enabled(Target::Row(1)),
            "a row that went cannot be pressed"
        );
        assert!(app.enabled(Target::Row(2)));
        assert_eq!(
            app.rows(),
            [
                Row::Heading(State::Connected),
                Row::Device(0),
                Row::Heading(State::Remembered),
                Row::Device(1),
                Row::Heading(State::Nearby),
                Row::Device(2),
            ]
        );

        let (x, y) = fixture::centre_of(&app, Target::Search);
        assert!(
            app.pointer_moved(x, y),
            "leaving the list lets the order go"
        );
        assert!(!app.holding());
        assert_eq!(names(&app), ["Studio Headset", "Aardvark Speaker"]);
    }

    /// A search in a crowded place found nothing on the window while the
    /// mouse rested on the page. What it finds now shows at once.
    #[test]
    fn what_a_search_finds_shows_while_the_pointer_rests_on_the_page() {
        let mut app = fixture::app();
        let (x, y) = fixture::centre_of(&app, Target::Search);
        app.pointer_moved(x, y);
        seen(&mut app, |snapshot| {
            snapshot
                .devices
                .push(found("Kitchen Radio", "/org/bluez/hci0/dev_k"));
        });
        assert_eq!(
            names(&app),
            ["Studio Headset", "Desk Mouse", "Kitchen Radio"]
        );
    }

    #[test]
    fn a_select_command_follows_its_device_and_not_its_row() {
        let mut app = fixture::app();
        let mouse = app
            .select_command(fixture::MOUSE)
            .expect("the mouse's command");
        let headset = app
            .select_command(fixture::HEADSET)
            .expect("the headset's command");
        assert_ne!(mouse, headset);
        seen(&mut app, |snapshot| {
            device_mut(snapshot, fixture::HEADSET).connected = false;
            let mut alpha = found("Alpha Keyboard", "/org/bluez/hci0/dev_alpha");
            alpha.paired = true;
            snapshot.devices.push(alpha);
        });
        assert_eq!(
            names(&app),
            ["Alpha Keyboard", "Desk Mouse", "Studio Headset"]
        );
        assert_eq!(
            app.select_command(fixture::MOUSE),
            Some(mouse),
            "kept across reads"
        );
        assert!(app.run_table_command(mouse));
        assert_eq!(app.selected.as_deref(), Some(fixture::MOUSE));
        let named = app
            .command_table()
            .commands
            .into_iter()
            .find(|command| command.action == headset)
            .expect("the headset's command is listed");
        assert_eq!(named.name, "Select Studio Headset");

        seen(&mut app, |snapshot| {
            snapshot
                .devices
                .retain(|device| device.path != fixture::HEADSET);
        });
        assert_eq!(app.select_command(fixture::HEADSET), None);
        assert!(
            !app.run_table_command(headset),
            "a gone device's command selects nothing"
        );
        assert_eq!(app.selected.as_deref(), Some(fixture::MOUSE));
    }

    /// The switch was pressed twice and sent "off" twice. It now shows the
    /// request with a turning mark, and the next press asks for the opposite.
    #[test]
    fn the_switch_shows_the_request_until_a_read_confirms_it() {
        let mut app = fixture::app();
        fixture::press(&mut app, Target::Power);
        let off = asked(&mut app);
        assert!(matches!(off.as_slice(), [Ask::Power { on: false, .. }]));
        assert!(!app.powered(), "drawn as asked for");
        assert!(app.busy(Target::Power));
        assert_eq!(app.status().text, "Switching Bluetooth off\u{2026}");
        assert!(app.enabled(Target::Power), "a second press is allowed");
        fixture::press(&mut app, Target::Power);
        let on = asked(&mut app);
        assert!(
            matches!(on.as_slice(), [Ask::Power { on: true, .. }]),
            "the second press undoes the first instead of repeating it: {on:?}"
        );
        assert!(app.powered());

        settle(&mut app, off[0].clone(), None);
        assert!(
            app.powered(),
            "the older answer does not turn the switch back"
        );
        settle(&mut app, on[0].clone(), None);
        assert!(app.busy(Target::Power), "answered, not yet read");
        assert_eq!(app.status().text, "Bluetooth is on.");
        seen(&mut app, |_| {});
        assert!(!app.busy(Target::Power), "a read showing it confirms it");
        assert!(app.powered());
    }

    /// The status line said "Bluetooth is off." under a switch drawn on.
    #[test]
    fn the_status_line_never_contradicts_the_switch() {
        let mut app = fixture::app();
        fixture::press(&mut app, Target::Power);
        let off = asked(&mut app).remove(0);
        settle(&mut app, off, None);
        // BlueZ answered before its read caught up: the switch stays off.
        seen(&mut app, |_| {});
        assert!(!app.powered());
        assert_eq!(app.status().text, "Bluetooth is off.");
        // A second read still says on: the switch shows the read, and the
        // line no longer claims otherwise.
        seen(&mut app, |snapshot| {
            snapshot.adapters[0].discovering = false
        });
        fixture::discovery_stopped(&mut app);
        assert!(app.powered());
        assert_ne!(app.status().text, "Bluetooth is off.");
        assert_eq!(app.status().text, "2 devices, 1 connected.");
    }

    #[test]
    fn a_refused_request_shows_what_is_true_again_and_says_why() {
        let mut app = fixture::app();
        app.selected = Some(fixture::HEADSET.into());
        fixture::press(&mut app, Target::Trust);
        let trust = asked(&mut app).remove(0);
        assert!(matches!(trust, Ask::Trust { on: false, .. }));
        assert!(!app.trusted(app.selection().unwrap()));
        assert!(app.busy(Target::Trust));
        settle(
            &mut app,
            trust,
            Some("What Studio Headset may do could not be changed.".into()),
        );
        assert!(app.trusted(app.selection().unwrap()));
        assert!(!app.busy(Target::Trust));
        assert_eq!(app.status().tone, Tone::Trouble);
    }

    #[test]
    fn a_slow_connection_leaves_every_other_control_usable_and_can_be_cancelled() {
        let mut app = fixture::app();
        let start = Instant::now();
        app.tick(start);
        app.selected = Some(fixture::MOUSE.to_owned());
        assert_eq!(app.connect_label(), "Connect");
        assert!(press_key(&mut app, Key::Enter));
        assert_eq!(asked(&mut app), [mouse_connect()]);
        assert_eq!(app.linking(app.selection().unwrap()), Linking::Connecting);
        assert_eq!(app.status().text, "Connecting to Desk Mouse\u{2026}");
        for target in [
            Target::Search,
            Target::Power,
            Target::Trust,
            Target::Forget,
            Target::Row(0),
        ] {
            assert!(app.enabled(target), "{target:?} waits on nothing");
        }
        assert!(app.tick(start + Duration::from_secs(6)));
        assert_eq!(
            app.status().text,
            "Still trying to connect to Desk Mouse\u{2026}"
        );
        assert_eq!(app.connect_label(), "Cancel");
        assert!(app.busy(Target::Connect));
        assert!(app
            .command_table()
            .commands
            .iter()
            .any(|c| c.name == "Stop connecting" && c.enabled));

        fixture::press(&mut app, Target::Connect);
        let cancel = asked(&mut app);
        assert_eq!(
            cancel,
            [Ask::CancelConnect {
                device: fixture::MOUSE.to_owned(),
                address: "77:88:99:AA:BB:CC".to_owned(),
                label: "Desk Mouse".to_owned(),
            }]
        );
        assert_eq!(
            app.linking(app.selection().unwrap()),
            Linking::Disconnecting
        );
        assert!(!app.enabled(Target::Connect), "one cancel at a time");
        settle(&mut app, cancel[0].clone(), None);
        assert_eq!(
            app.linking(app.selection().unwrap()),
            Linking::Disconnected,
            "the connect that was called off no longer shows"
        );
        settle(
            &mut app,
            mouse_connect(),
            Some(bluez::Trouble::Canceled.sentence("Desk Mouse")),
        );
        assert_eq!(
            app.status().text,
            "The connection to Desk Mouse was cancelled."
        );
        assert!(app.pending().is_empty());
    }

    /// Connecting an unpaired headset let BlueZ pair it implicitly without
    /// letting it come back on its own. An unpaired device is paired.
    #[test]
    fn an_unpaired_device_is_paired_rather_than_connected() {
        let mut app = fixture::app();
        app.show_unnamed = true;
        app.selected = Some(fixture::UNNAMED.to_owned());
        assert_eq!(app.connect_label(), "Pair");
        assert!(app.enabled(Target::Connect));
        fixture::press(&mut app, Target::Connect);
        let pair = asked(&mut app);
        assert_eq!(
            pair,
            [Ask::Pair {
                device: fixture::UNNAMED.to_owned(),
                address: "DD:EE:FF:00:11:22".to_owned(),
                label: "DD:EE:FF:00:11:22".to_owned(),
            }]
        );
        assert!(pair.iter().all(Ask::is_pairing));
        assert!(!app.enabled(Target::Connect), "one pairing at a time");
        settle(&mut app, pair[0].clone(), None);
        app.connect_after_pairing(&pair[0]);
        assert!(matches!(
            asked(&mut app).as_slice(),
            [Ask::Connect { device, .. }] if device == fixture::UNNAMED
        ));
    }

    #[test]
    fn a_search_that_hears_nothing_says_so_and_a_long_one_stops() {
        let mut app = fixture::app();
        seen(&mut app, |s| {
            s.devices.iter_mut().for_each(|d| d.signal = None)
        });
        let start = Instant::now();
        app.tick(start);
        assert_eq!(app.status().text, "2 devices, 1 connected, searching.");
        assert_eq!(app.deadline(), Some(start + super::SILENT_SEARCH));
        assert!(app.tick(start + Duration::from_secs(21)));
        assert_eq!(
            app.status().text,
            "Nothing has answered the search. If devices nearby are in pairing mode, switch Bluetooth off and on, or replug the adapter."
        );
        assert_eq!(app.status().tone, Tone::Trouble);
        seen(&mut app, |s| {
            s.devices
                .push(found("Kitchen Radio", "/org/bluez/hci0/dev_k"))
        });
        assert_eq!(app.status().text, "3 devices, 1 connected, searching.");
        assert!(asked(&mut app).is_empty());
        app.tick(start + Duration::from_secs(119));
        assert!(asked(&mut app).is_empty());
        app.tick(start + Duration::from_secs(120));
        assert!(matches!(
            asked(&mut app).as_slice(),
            [Ask::Search { on: false, .. }]
        ));
        assert!(!app.searching());
        app.tick(start + Duration::from_secs(121));
        assert!(asked(&mut app).is_empty(), "asked once");
    }

    #[test]
    fn forgetting_asks_first_and_only_a_yes_forgets() {
        let mut app = fixture::app();
        app.selected = Some(fixture::MOUSE.to_owned());
        fixture::press(&mut app, Target::Forget);
        assert!(asked(&mut app).is_empty());
        let question = &app.forgetting.as_ref().expect("a question").question;
        assert_eq!(question.title(), "Forget Desk Mouse?");
        assert!(!app.enabled(Target::Connect), "nothing behind the question");
        assert!(press_key(&mut app, Key::Escape));
        assert!(app.forgetting.is_none());
        assert!(asked(&mut app).is_empty(), "Escape keeps the device");

        fixture::press(&mut app, Target::Forget);
        assert!(
            press_key(&mut app, Key::Enter),
            "Enter gives the answer that has the keys"
        );
        assert!(asked(&mut app).is_empty(), "which is Cancel until moved");

        fixture::press(&mut app, Target::Forget);
        let forget = app
            .command_table()
            .commands
            .into_iter()
            .find(|c| c.name == "Forget")
            .expect("the question's answers are commands");
        assert!(app.run_table_command(forget.action));
        assert_eq!(
            asked(&mut app),
            [Ask::Forget {
                adapter: "/org/bluez/hci0".to_owned(),
                device: fixture::MOUSE.to_owned(),
                address: "77:88:99:AA:BB:CC".to_owned(),
                label: "Desk Mouse".to_owned(),
            }]
        );
        assert!(app.forgetting.is_none());
    }

    #[test]
    fn a_press_does_only_what_the_control_still_offers_when_it_comes_up() {
        let mut app = fixture::app();
        app.selected = Some(fixture::HEADSET.into());
        let (x, y) = fixture::centre_of(&app, Target::Connect);
        app.pointer_moved(x, y);
        app.press();
        assert_eq!(app.connect_label(), "Disconnect");
        seen(&mut app, |snapshot| {
            device_mut(snapshot, fixture::HEADSET).connected = false;
        });
        assert_eq!(
            app.connect_label(),
            "Connect",
            "the button follows the read"
        );
        app.release();
        assert!(
            asked(&mut app).is_empty(),
            "pressed as Disconnect, released as Connect: neither is done"
        );
        fixture::press(&mut app, Target::Connect);
        assert!(
            matches!(asked(&mut app).as_slice(), [Ask::Connect { device, .. }] if device == fixture::HEADSET)
        );
    }

    /// The scrollbar beside a long list is held like any other: a press on
    /// its track brings the thumb there, and the thumb then follows the
    /// pointer, off the window as well, until the button comes up.
    #[test]
    fn the_scrollbar_beside_a_long_list_can_be_taken_hold_of() {
        let mut app = fixture::crowded(40);
        let layout = crate::pages::bluetooth::layout::compute(&app);
        let bar = layout.list.bar;
        assert!(bar.is_shown());
        let x = f64::from(bar.track.x + bar.track.width / 2);
        let bottom = f64::from(bar.track.bottom() - 1);
        app.pointer_moved(x, bottom);
        assert!(app.press());
        assert_eq!(app.scroll.offset(), layout.list.extent.furthest());
        assert!(app.pointer_moved(x, -500.0));
        assert_eq!(app.scroll.offset(), 0, "the thumb followed the pointer");
        assert!(app.release());
        app.pointer_moved(x, bottom);
        assert_eq!(app.scroll.offset(), 0, "and was let go");
        assert_eq!(app.selected, None, "nothing under the bar was pressed");
    }

    #[test]
    fn a_read_of_the_radio_becomes_the_list_on_the_window() {
        let app = fixture::app();
        assert_eq!(app.adapter().expect("one adapter").name, "seed-desktop");
        assert_eq!(names(&app), ["Studio Headset", "Desk Mouse"]);
        assert_eq!(
            app.rows(),
            [
                Row::Heading(State::Connected),
                Row::Device(0),
                Row::Heading(State::Remembered),
                Row::Device(1),
            ]
        );
    }

    #[test]
    fn the_devices_nobody_named_are_shown_only_when_asked_for() {
        let mut app = fixture::app();
        assert_eq!(app.visible().len(), 2);
        app.show_unnamed = true;
        assert_eq!(app.visible().len(), 3);
        assert!(app
            .visible()
            .iter()
            .any(|device| device.name == "DD:EE:FF:00:11:22"));
    }

    #[test]
    fn typing_filters_the_list_without_anything_being_clicked_first() {
        let mut app = fixture::app();
        assert!(type_char(&mut app, "m"));
        assert!(type_char(&mut app, "o"));
        assert_eq!(names(&app), ["Desk Mouse"]);
        assert!(press_key(&mut app, Key::Backspace));
        assert_eq!(app.filter.text(), "m");
        assert_eq!(app.visible().len(), 1, "the mouse is still the only 'm'");
        assert!(press_key(&mut app, Key::Backspace));
        assert_eq!(app.visible().len(), 2);
    }

    #[test]
    fn escape_clears_the_filter_and_the_selection() {
        let mut app = fixture::app();
        type_char(&mut app, "m");
        press_key(&mut app, Key::Down);
        assert!(app.selected.is_some());
        assert!(press_key(&mut app, Key::Escape));
        assert!(app.filter.is_empty());
        assert_eq!(app.selected, None);
        assert!(
            !press_key(&mut app, Key::Escape),
            "a second Escape has nothing left to clear"
        );
    }

    #[test]
    fn the_arrows_walk_the_devices_and_not_the_headings() {
        let mut app = fixture::app();
        press_key(&mut app, Key::Down);
        assert_eq!(app.selection().expect("a device").name, "Studio Headset");
        press_key(&mut app, Key::Down);
        assert_eq!(app.selection().expect("a device").name, "Desk Mouse");
        press_key(&mut app, Key::Down);
        assert_eq!(
            app.selection().expect("a device").name,
            "Desk Mouse",
            "the end of the list is the end"
        );
        press_key(&mut app, Key::Up);
        assert_eq!(app.selection().expect("a device").name, "Studio Headset");
    }

    #[test]
    fn enter_connects_what_is_selected_and_disconnects_what_is_connected() {
        let mut app = fixture::app();
        press_key(&mut app, Key::Down);
        assert!(press_key(&mut app, Key::Enter));
        assert_eq!(
            asked(&mut app),
            [Ask::Disconnect {
                device: fixture::HEADSET.to_owned(),
                address: "11:22:33:44:55:66".to_owned(),
                label: "Studio Headset".to_owned(),
            }]
        );

        let mut app = fixture::app();
        press_key(&mut app, Key::Down);
        press_key(&mut app, Key::Down);
        press_key(&mut app, Key::Enter);
        assert_eq!(asked(&mut app), [mouse_connect()]);
    }

    #[test]
    fn remembering_is_offered_for_a_device_that_is_not_and_forgetting_for_one_that_is() {
        let mut app = fixture::app();
        app.selected = Some(fixture::MOUSE.to_owned());
        assert!(
            !app.enabled(Target::Remember),
            "the mouse is already paired"
        );
        assert!(app.enabled(Target::Forget));

        app.show_unnamed = true;
        app.selected = Some(fixture::UNNAMED.to_owned());
        assert!(app.enabled(Target::Remember));
        assert!(!app.enabled(Target::Forget), "nothing to forget yet");
        assert!(!app.enabled(Target::Trust));
    }

    #[test]
    fn remembering_a_device_asks_for_exactly_that() {
        let mut app = fixture::app();
        app.show_unnamed = true;
        app.selected = Some(fixture::UNNAMED.to_owned());
        fixture::press(&mut app, Target::Remember);
        assert_eq!(
            asked(&mut app),
            [Ask::Remember {
                device: fixture::UNNAMED.to_owned(),
                address: "DD:EE:FF:00:11:22".to_owned(),
                label: "DD:EE:FF:00:11:22".to_owned(),
            }]
        );
    }

    #[test]
    fn an_answer_takes_the_ask_off_the_queue_and_says_what_happened() {
        let mut app = fixture::app();
        app.selected = Some(fixture::MOUSE.to_owned());
        press_key(&mut app, Key::Enter);
        let ask = asked(&mut app).remove(0);
        assert_eq!(app.status().text, "Connecting to Desk Mouse\u{2026}");

        assert!(settle(&mut app, ask.clone(), None));
        assert!(app.pending().is_empty());
        assert_eq!(app.status().text, "Desk Mouse is connected.");
        assert_eq!(app.status().tone, Tone::Success);

        settle(&mut app, ask, Some("Desk Mouse did not answer.".into()));
        assert_eq!(app.status().text, "Desk Mouse did not answer.");
        assert_eq!(app.status().tone, Tone::Trouble);
    }

    #[test]
    fn a_lost_bus_empties_the_window_and_says_why_once() {
        let mut app = fixture::app();
        let reason = "This machine is not running a Bluetooth service.".to_owned();
        assert!(app.update(Update::Lost(reason.clone().into())));
        assert!(app.visible().is_empty());
        assert_eq!(app.status().text, reason);
        assert_eq!(app.status().tone, Tone::Trouble);
        assert!(
            !app.update(Update::Lost(reason.into())),
            "the same complaint twice is not a new frame"
        );

        // A machine whose radio was unplugged reads as an empty snapshot,
        // which is exactly what the complaint left behind. The window still
        // has to stop complaining.
        assert!(app.update(Update::Seen(Box::default())));
        assert_eq!(app.trouble, None);
        assert!(
            app.adapter_missing(),
            "the missing selection is still retained"
        );
        assert_eq!(app.status().text, "This machine has no Bluetooth adapter.");
    }

    #[test]
    fn a_device_that_goes_away_stops_being_selected() {
        let mut app = fixture::app();
        app.selected = Some(fixture::MOUSE.to_owned());
        seen(&mut app, |s| s.devices.retain(|d| d.path != fixture::MOUSE));
        assert_eq!(app.selected, None);
        assert!(!app.enabled(Target::Connect));
    }

    #[test]
    fn the_words_on_the_switches_say_what_pressing_them_would_do_next() {
        let mut app = fixture::app();
        assert!(app.powered(), "the radio's switch stands on");
        assert_eq!(app.search_label(), "Stop searching");
        app.selected = Some(fixture::HEADSET.to_owned());
        assert_eq!(app.connect_label(), "Disconnect");
        app.selected = Some(fixture::MOUSE.to_owned());
        assert_eq!(app.connect_label(), "Connect");

        app.snapshot.adapters[0].powered = false;
        app.snapshot.adapters[0].discovering = false;
        fixture::discovery_stopped(&mut app);
        assert!(!app.powered());
        assert_eq!(app.search_label(), "Search for devices");
        assert!(!app.enabled(Target::Search), "an off radio finds nothing");
    }

    #[test]
    fn a_machine_with_one_radio_offers_no_way_to_change_which() {
        let mut app = fixture::app();
        assert!(!app.enabled(Target::Adapter));
        fixture::add_second_adapter(&mut app, "usb dongle");
        assert!(app.enabled(Target::Adapter));
        app.selected = Some(fixture::MOUSE.to_owned());
        fixture::press(&mut app, Target::Adapter);
        assert_eq!(app.adapter_at(), Some(1));
        assert_eq!(app.selected, None, "another radio is another list");
        assert!(app.visible().is_empty());
    }

    #[test]
    fn a_machine_with_no_adapter_says_so_rather_than_showing_an_empty_list() {
        let mut app = App::new(fixture::text());
        assert_eq!(app.status().text, "This machine has no Bluetooth adapter.");
        assert!(!app.enabled(Target::Power));
        assert!(!app.enabled(Target::Search));
        assert!(app.visible().is_empty());
        assert!(!press_key(&mut app, Key::Down));
    }

    #[test]
    fn the_pointing_hand_follows_every_button_but_not_the_filter() {
        let mut app = fixture::app();
        assert_eq!(app.hovered_button_state(), None);
        app.hovered = Some(Target::Search);
        assert_eq!(app.hovered_button_state(), Some(ButtonState::Hovered));
        app.hovered = Some(Target::Connect);
        assert_eq!(
            app.hovered_button_state(),
            Some(ButtonState::Disabled),
            "nothing is selected"
        );
        app.hovered = Some(Target::Filter);
        assert_eq!(app.hovered_button_state(), None);
    }

    #[test]
    fn the_summary_counts_what_is_on_the_window() {
        let mut app = fixture::app();
        assert_eq!(app.status().text, "2 devices, 1 connected, searching.");
        app.snapshot.adapters[0].discovering = false;
        assert_eq!(app.status().text, "2 devices, 1 connected, searching.");
        fixture::discovery_stopped(&mut app);
        assert_eq!(app.status().text, "2 devices, 1 connected.");
        app.filter.set("nothing matches this");
        app.filter_changed();
        assert_eq!(
            app.status().text,
            "Nothing on the list. Press Search for devices."
        );
    }

    #[test]
    fn escape_is_the_shortcut_that_clears_the_search() {
        let app = fixture::app();
        let dismiss = app
            .command_table()
            .commands
            .into_iter()
            .find(|command| command.action == DISMISS_COMMAND)
            .expect("the clear command");
        assert!(!dismiss.shortcuts.is_empty());
    }
}

#[cfg(test)]
mod held_filter_tests {
    use super::*;
    use crate::pages::bluetooth::fixture;
    use seeddesk_app_widgets::field_input::Host;
    use seeddesk_settings_ui::test_support::{rect_centre, Frame, PLAIN};
    fn query(app: &mut App, value: &str) {
        app.filter.set(value);
        app.text_field_changed();
    }
    fn row(app: &App) -> (f64, f64) {
        rect_centre(layout::compute(app).list.rows[0].area)
    }
    #[test]
    fn a_held_device_row_resolves_before_the_newest_filter() {
        for release_on_row in [true, false] {
            let mut app = super::super::fixture::app();
            let path = app.visible()[0].path.clone();
            let (x, y) = row(&app);
            app.pointer_moved(x, y);
            app.press();
            query(&mut app, "Headset");
            query(&mut app, "Mouse");
            assert_eq!(app.visible()[0].path, path);
            if !release_on_row {
                app.pointer_moved(-1.0, y);
            }
            app.release();
            assert_eq!(app.selected, release_on_row.then_some(path));
            assert_eq!(app.applied_filter, "Mouse");
            assert_eq!(app.visible().len(), 1);
            assert_eq!(app.visible()[0].name, "Desk Mouse");
        }
    }
    #[test]
    fn leaving_flushes_a_held_filter_and_resting_hover_does_not_defer_it() {
        let mut app = super::super::fixture::app();
        let (x, y) = row(&app);
        app.pointer_moved(x, y);
        query(&mut app, "Mouse");
        assert_eq!(app.visible()[0].name, "Desk Mouse");
        app.press();
        query(&mut app, "no matching device 193857");
        app.pointer_left();
        app.release();
        assert!(app.visible().is_empty());
        assert_eq!(app.selected, None);
        assert!(!app.filter_queries.protected());
        query(&mut app, "Mouse");
        let (x, y) = row(&app);
        app.pointer_moved(x, y);
        app.press();
        app.run_table_command(DISMISS_COMMAND);
        assert_eq!(app.applied_filter, "Mouse");
        app.release();
        assert_eq!(app.applied_filter, "");
    }
    #[test]
    fn typed_characters_and_backspace_wait_for_release_on_the_other_row() {
        let mut app = super::super::fixture::app();
        let rows = layout::compute(&app).list.rows;
        assert!(rows.len() >= 2);
        let first = rows[0].area;
        let other = rows[1].area;
        let (x, y) = rect_centre(first);
        app.pointer_moved(x, y);
        app.press();
        let shown = app
            .visible()
            .iter()
            .map(|d| d.path.clone())
            .collect::<Vec<_>>();
        for typed in ["M", "o", "u", "s", "e", "x"] {
            app.key(Key::Character, PLAIN, Some(typed));
        }
        app.key(Key::Backspace, PLAIN, None);
        assert_eq!(app.filter.text(), "Mouse");
        assert_eq!(
            app.visible()
                .iter()
                .map(|d| d.path.clone())
                .collect::<Vec<_>>(),
            shown
        );
        let (x, y) = rect_centre(other);
        app.pointer_moved(x, y);
        app.release();
        assert!(
            app.selected.is_none(),
            "release over another row cancels the press"
        );
        assert_eq!(app.applied_filter, "Mouse");
        assert_eq!(app.visible().len(), 1);
        assert_eq!(app.visible()[0].name, "Desk Mouse");
    }
    #[test]
    fn german_bluetooth_status_and_controls_keep_opaque_device_names() {
        use seeddesk_locale::Language;
        let raw = "Connect {label} ä Headset";
        let mut app = crate::service_locale::in_language(Language::English, fixture::app);
        let mut ask = Ask::Connect {
            device: fixture::HEADSET.into(),
            address: "11:22:33:44:55:66".into(),
            label: raw.into(),
        };
        app.update(Update::Settled {
            ask: ask.clone(),
            refusal: None,
        });
        crate::service_locale::in_language(Language::German, || {
            app.appearance_changed();
            assert_eq!(app.status().text, format!("{raw} ist verbunden."));
            assert!(app
                .command_table()
                .commands
                .iter()
                .any(|command| command.name == "Suche beenden"));
            app.snapshot.adapters[0].discovering = false;
            fixture::discovery_stopped(&mut app);
            assert!(app
                .command_table()
                .commands
                .iter()
                .any(|command| command.name == "Nach Geräten suchen"));
            let layout = layout::compute(&app);
            assert!(layout.toolbar.search.width > 0);
            assert!(app.effects.is_empty());
            Frame::render(app.width, app.height, 1, |canvas| {
                crate::pages::bluetooth::paint::frame(canvas, &app);
            })
            .keep(seeddesk_app_media::frame_png::keep);
        });
        // The operation still addresses the original device, never its caption.
        if let Ask::Connect { device, label, .. } = &mut ask {
            assert_eq!(device, fixture::HEADSET);
            assert_eq!(label.as_bytes(), raw.as_bytes());
        }
    }
    #[test]
    fn loss_grouping_compares_owned_origin_and_preserves_opaque_equal_words() {
        use seeddesk_locale::Language;
        let mut app = crate::service_locale::in_language(Language::English, fixture::app);
        let owned = crate::service_locale::in_language(Language::English, || {
            crate::service_locale::deferred("This machine is not running a Bluetooth service.", &[])
        });
        assert!(app.update(Update::Lost(owned.clone().into())));
        assert!(!app.update(Update::Lost(owned.clone().into())));
        crate::service_locale::in_language(Language::German, || {
            app.appearance_changed();
            assert!(
                !app.update(Update::Lost(owned.clone().into())),
                "changing presentation does not change error identity"
            );
            assert!(app.status().text.contains("Bluetooth-Dienst"));
            let opaque = "This machine is not running a Bluetooth service.";
            assert!(
                app.update(Update::Lost(opaque.into())),
                "a raw external reply has a different origin"
            );
            assert_eq!(app.status().text.as_bytes(), opaque.as_bytes());
            assert!(!app.update(Update::Lost(opaque.into())));
        });
    }
}
