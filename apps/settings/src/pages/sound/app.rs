//! Pure state/command model (no socket/compositor I/O). Optimistic edits update a local copy until
//! a server snapshot whose sequence includes them arrives, automatically dropping refused or
//! altered changes.

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_ui::ButtonState;
use seeddesk_app_widgets::keys::Key;
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView, Wheel};
use seeddesk_app_widgets::slider;
use seeddesk_ui::stable_list::StableList;
use seeddesk_ui::ButtonInteraction;

use crate::pages::sound::hardware::{self, DeviceKey, Offered, Placement, Report, Request};
use crate::pages::sound::host::{Address, Order, Resource, Update, World};
use crate::pages::sound::layout::{
    balance_of, steps, volume_at_balance, volume_at_percent, Channel, Layout, Subject, Tab, Target,
    View,
};
use crate::pages::sound::paint::Feedback;
use crate::pages::sound::theme;
use seeddesk_app_services::device_controls::{Kind, Value};
use seeddesk_sound::protocol::{peak, percent_of, volume_of};
use seeddesk_sound::{Command, DeviceKind, StreamKind};

const BALANCE_SNAP: i32 = 6;

pub(super) const EVENT_SOUNDS_SAVE_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);

/// Follows appearance service Pending->Poll protocol until settled. Once `more()` expires, reports
/// Pending then final result; stops polling if `listening` becomes false.
pub(super) fn save_event_sounds(
    operation: seeddesk_ui::appearance::service::Operation,
    mut call: impl FnMut(&[u8]) -> Result<Vec<u8>, String>,
    mut more: impl FnMut() -> bool,
    listening: impl Fn() -> bool,
    mut report: impl FnMut(Result<seeddesk_ui::appearance::service::Reply, String>),
) {
    use seeddesk_ui::appearance::service::{self, Operation, Reply};
    let mut ask = |operation| {
        let body = serde_json::to_vec(&service::Request::new(operation))
            .map_err(|error| error.to_string())?;
        serde_json::from_slice(&call(&body)?)
            .map_err(|_| "The desktop's answer could not be read. Try again.".to_owned())
    };
    let answer = service::exchange(operation, &mut ask, || listening() && more());
    if !listening() {
        return;
    }
    let Ok(Reply::Pending { job }) = answer else {
        report(answer);
        return;
    };
    report(Ok(Reply::Pending { job }));
    // Desktop holds each Poll until the save finishes, so polling does not busy-wait.
    let answer = service::exchange(Operation::Poll { job }, &mut ask, &listening);
    if listening() {
        report(answer);
    }
}

fn event_sounds_still_saving() -> crate::service_locale::DeferredText {
    crate::service_locale::deferred(
        "The event sound setting is still being saved. If this does not finish, close and reopen Settings.",
        &[],
    )
}

pub enum TestOperation {
    Microphone(seeddesk_sound::diagnostics::Device),
    Speaker(seeddesk_sound::diagnostics::Device, u8),
    Stop,
}
pub struct TestOrder {
    pub token: u64,
    pub operation: TestOperation,
}
#[derive(Clone, Debug, PartialEq)]
pub struct TestState {
    pub token: u64,
    pub kind: DeviceKind,
    pub index: u32,
    pub position: Option<u8>,
    pub signal: Option<seeddesk_sound::diagnostics::Signal>,
    pub active: bool,
    pub failed: bool,
}

/// One key this window does something with, as the window means it rather than
/// as the keymap spells it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Delete,
    Escape,
    NextTab,
    PreviousTab,
    Letter(char),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Requested {
    /// Awaits reply to structural order `u64` (e.g. mono output added/removed) rather than a row
    /// value.
    Numbered(u64),
    Reread,
}

impl Requested {
    fn answered_by(self, world: &World) -> bool {
        match self {
            Self::Numbered(sequence) => world.applied >= sequence,
            Self::Reread => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Change {
    DeviceVolume(DeviceKind, u32, Vec<u32>),
    DeviceMute(DeviceKind, u32, bool),
    DeviceSuspended(DeviceKind, u32, bool),
    MadeDefault(DeviceKind, String),
    Port(DeviceKind, u32, String),
    StreamVolume(StreamKind, u32, Vec<u32>),
    StreamMute(StreamKind, u32, bool),
    Attached(StreamKind, u32, u32),
    Profile(u32, String),
}

impl Change {
    fn for_command(command: &Command) -> Option<Self> {
        Some(match command {
            Command::DeviceVolume {
                kind,
                index,
                channels,
            } => Self::DeviceVolume(*kind, *index, channels.clone()),
            Command::DeviceMute { kind, index, muted } => Self::DeviceMute(*kind, *index, *muted),
            Command::Suspend {
                kind,
                index,
                suspended,
            } => Self::DeviceSuspended(*kind, *index, *suspended),
            Command::MakeDefault { kind, name } => Self::MadeDefault(*kind, name.clone()),
            Command::ChoosePort { kind, index, port } => Self::Port(*kind, *index, port.clone()),
            Command::StreamVolume {
                kind,
                index,
                channels,
            } => Self::StreamVolume(*kind, *index, channels.clone()),
            Command::StreamMute { kind, index, muted } => Self::StreamMute(*kind, *index, *muted),
            Command::MoveStream {
                kind,
                index,
                device,
            } => Self::Attached(*kind, *index, *device),
            Command::ChooseProfile { card, profile } => Self::Profile(*card, profile.clone()),
            Command::EndStream { .. } | Command::Mono { .. } | Command::Reread => return None,
        })
    }

    fn apply(&self, world: &mut World) {
        match self {
            Self::DeviceVolume(kind, index, channels) => {
                if let Some(device) = world.device_mut(*kind, *index) {
                    device.volume.clone_from(channels);
                }
            }
            Self::DeviceMute(kind, index, muted) => {
                if let Some(device) = world.device_mut(*kind, *index) {
                    device.muted = *muted;
                }
            }
            Self::DeviceSuspended(kind, index, suspended) => {
                if let Some(device) = world.device_mut(*kind, *index) {
                    device.state = if *suspended {
                        seeddesk_sound::protocol::RunState::Suspended
                    } else {
                        seeddesk_sound::protocol::RunState::Idle
                    };
                }
            }
            Self::MadeDefault(kind, name) => {
                if let Some(server) = world.server.as_mut() {
                    match kind {
                        DeviceKind::Output => server.default_sink = Some(name.clone()),
                        DeviceKind::Input => server.default_source = Some(name.clone()),
                    }
                }
            }
            Self::Port(kind, index, port) => {
                if let Some(device) = world.device_mut(*kind, *index) {
                    device.active_port = Some(port.clone());
                }
            }
            Self::StreamVolume(kind, index, channels) => {
                if let Some(stream) = world.stream_mut(*kind, *index) {
                    stream.volume.clone_from(channels);
                }
            }
            Self::StreamMute(kind, index, muted) => {
                if let Some(stream) = world.stream_mut(*kind, *index) {
                    stream.muted = *muted;
                }
            }
            Self::Attached(kind, index, device) => {
                if let Some(stream) = world.stream_mut(*kind, *index) {
                    stream.device = *device;
                }
            }
            Self::Profile(card, profile) => {
                if let Some(card) = world.card_mut(*card) {
                    card.active_profile = Some(profile.clone());
                }
            }
        }
    }
}

/// Failed device change; persists regardless of later healthy device reports until the same setting
/// is retried/changed, succeeds, or is dismissed.
#[derive(Clone, Debug)]
struct HardwareFailure {
    sequence: u64,
    number: u32,
    key: DeviceKey,
    request: Request,
    said: crate::service_locale::DeferredText,
}

impl HardwareFailure {
    /// Whether Retry may send it again: only to the very device, of the very
    /// connection, that refused it.
    fn retryable(&self, current: Option<&DeviceKey>) -> bool {
        current == Some(&self.key)
    }
}

#[derive(Clone, Debug)]
struct CapturedAction {
    target: Target,
    setter: Option<bool>,
}

/// Matches by resource identity so reused server indices do not inherit another resource's values.
fn project_world(held: &mut World, latest: &World) {
    if held.instance != latest.instance {
        return;
    }
    for kind in [DeviceKind::Output, DeviceKind::Input] {
        for device in held.devices_mut(kind) {
            if let Some(current) = latest
                .device(kind, device.index)
                .filter(|current| current.name == device.name)
            {
                project_channels(
                    &mut device.volume,
                    &device.channel_map,
                    &current.volume,
                    &current.channel_map,
                );
                device.muted = current.muted;
                device.state = current.state;
                device.active_port = current.active_port.clone();
            }
        }
    }
    for kind in [StreamKind::Playback, StreamKind::Recording] {
        for stream in held.streams_mut(kind) {
            if let Some(current) = latest.streams(kind).iter().find(|s| {
                s.index == stream.index
                    && s.client == stream.client
                    && s.owner_module == stream.owner_module
            }) {
                for (held, actual) in stream.volume.iter_mut().zip(&current.volume) {
                    *held = *actual;
                }
                stream.muted = current.muted;
                stream.device = current.device;
                stream.corked = current.corked;
            }
        }
    }
    for card in &mut held.cards {
        if let Some(current) = latest
            .cards
            .iter()
            .find(|c| c.index == card.index && c.name == card.name)
        {
            card.active_profile = current.active_profile.clone();
        }
    }
    if let (Some(server), Some(current)) = (&mut held.server, &latest.server) {
        server.default_sink = current.default_sink.clone();
        server.default_source = current.default_source.clone();
    }
}
fn project_channels(held: &mut [u32], channels: &[u8], values: &[u32], current_channels: &[u8]) {
    for (value, channel) in held.iter_mut().zip(channels) {
        if let Some(current) = current_channels
            .iter()
            .position(|c| c == channel)
            .and_then(|at| values.get(at))
        {
            *value = *current;
        }
    }
}
/// Copies values by identity into devices held still under the pointer,
/// keeping which controls they offer.
fn project_hardware(held: &mut [Offered], latest: &[Offered]) {
    for offered in held {
        let Some(current) = latest
            .iter()
            .find(|other| other.number == offered.number && other.key == offered.key)
        else {
            continue;
        };
        if offered.device.problem.is_some() || current.device.problem.is_some() {
            continue;
        }
        for control in offered
            .device
            .groups
            .iter_mut()
            .flat_map(|group| &mut group.controls)
        {
            if let Some(now) = current
                .device
                .control(&control.id)
                .filter(|now| now.kind == control.kind)
            {
                control.value = now.value.clone();
            }
        }
    }
}

pub struct App {
    pub text: Text,
    world: World,
    live_instance: Option<u64>,
    test_state: Option<TestState>,
    test_token: u64,
    pub test_outbox: Option<TestOrder>,
    stable: StableList<World, Option<CapturedAction>>,
    stable_hardware: StableList<Report>,
    /// User-initiated request (Mono or Refresh) whose reply bypasses the resting-pointer list
    /// freeze immediately on arrival.
    requested: Option<Requested>,
    shown: World,
    /// Each unconfirmed change, with the resources it was asked of: it is
    /// shown only on those, never on whatever the server numbers the same.
    pending: Vec<(u64, Change, Vec<Resource>)>,
    asked: u64,
    hardware: Vec<Offered>,
    /// The same devices beside what the sound server made of their cards,
    /// with this window's own unconfirmed changes on them.
    shown_hardware: Vec<Placement>,
    hardware_pending: Vec<(u64, u32, Request, DeviceKey)>,
    /// Own device requests confirmed by a report that arrived while a pointer
    /// button was held down, so that report takes effect as soon as the button
    /// comes up.
    hardware_confirmed_while_held: Vec<(u64, DeviceKey)>,
    /// The newest failed request for each setting of each device.
    hardware_failures: Vec<HardwareFailure>,
    hardware_applied: std::collections::BTreeMap<u64, u64>,
    hardware_asked: u64,
    pub(super) tab: Tab,
    show_monitors: bool,
    scroll: ScrollView,
    focus: Option<Subject>,
    pointer: Option<(f64, f64)>,
    /// Whether a pointer button is held down over the window; mirrors the
    /// press half of `stable_hardware` so a confirming report waits for the
    /// button to come up before changing what controls are offered.
    pointer_held: bool,
    /// Cached hover target; avoids recomputing/repainting on every motion event unless the target
    /// actually changes.
    hovered: Option<Target>,
    press: ButtonInteraction<Target>,
    dragging: Option<(Target, slider::Hold)>,
    notice: Option<crate::service_locale::DeferredText>,
    /// Why there is nothing to show, when there is no sound server answering.
    trouble: Option<crate::service_locale::DeferredText>,
    width: i32,
    height: i32,
    layout: Layout,
    stale: bool,
    layout_follows_request: bool,
    pub outbox: Vec<Order>,
    pub hardware_outbox: Vec<hardware::Order>,
    pub dirty: bool,
    event_sounds_busy: bool,
    event_sounds_switch: Option<Target>,
    /// The last notice about saving a switch, and which, which a later answer
    /// to that switch's own save replaces or clears while it is the one shown.
    event_sounds_notice: Option<(Option<Target>, crate::service_locale::DeferredText)>,
    pub appearance_outbox: Option<seeddesk_ui::appearance::service::Request>,
}

impl App {
    #[cfg(test)]
    pub fn event_sounds_saving(&self) -> bool {
        self.event_sounds_busy
    }

    #[cfg(test)]
    pub fn test_state(&self) -> Option<&TestState> {
        self.test_state.as_ref()
    }

    pub fn start_microphone_test(&mut self, index: u32) {
        self.start_test(DeviceKind::Input, index, None);
    }
    pub fn start_speaker_test(&mut self, index: u32, position: u8) {
        self.start_test(DeviceKind::Output, index, Some(position));
    }
    fn start_test(&mut self, kind: DeviceKind, index: u32, position: Option<u8>) {
        let Some(device) = self.diagnostic_device(kind, index) else {
            return;
        };
        self.test_token += 1;
        self.test_state = Some(TestState {
            token: self.test_token,
            kind,
            index,
            position,
            signal: None,
            active: true,
            failed: false,
        });
        self.test_outbox = Some(TestOrder {
            token: self.test_token,
            operation: match position {
                Some(position) => TestOperation::Speaker(device, position),
                None => TestOperation::Microphone(device),
            },
        });
        self.invalidate();
    }
    pub fn stop_sound_test(&mut self) {
        if self.test_state.take().is_some() {
            self.test_token += 1;
            self.test_outbox = Some(TestOrder {
                token: self.test_token,
                operation: TestOperation::Stop,
            });
            self.invalidate();
        }
    }
    pub fn sound_test_update(&mut self, token: u64, update: seeddesk_sound::diagnostics::Update) {
        use seeddesk_sound::diagnostics::Update as TestUpdate;
        let Some(state) = self
            .test_state
            .as_mut()
            .filter(|s| s.token == token && s.active)
        else {
            return;
        };
        match update {
            TestUpdate::Signal(signal) => state.signal = Some(signal),
            TestUpdate::Finished => {
                state.active = false;
                state.failed = false;
            }
            TestUpdate::Failed(reason) => {
                state.active = false;
                state.failed = true;
                state.signal = None;
                self.notice = Some(crate::service_locale::with_detail(
                    "The sound test could not finish.",
                    reason,
                ));
            }
        }
        self.invalidate();
    }

    /// Retained rows may remain frozen for geometry while server authority is already revoked.
    pub fn sound_authority_current(&self) -> bool {
        self.live_instance == Some(self.shown.instance)
    }

    /// The newest description of the machine, which rows held still under
    /// the pointer are checked against before anything is asked for them.
    fn latest(&self) -> &World {
        self.stable.pending().unwrap_or(&self.world)
    }

    /// An order for `command`, bound to the resources the rows on screen
    /// stand for — or nothing when this server no longer has one of them,
    /// or has since given its number to something else.
    fn order_for(&self, sequence: u64, command: Command) -> Option<Order> {
        if !self.sound_authority_current() {
            return None;
        }
        Order::named_in(&self.shown, sequence, command)
            .filter(|order| order.still_named_in(self.latest()))
    }

    pub fn diagnostic_device(
        &self,
        kind: DeviceKind,
        index: u32,
    ) -> Option<seeddesk_sound::diagnostics::Device> {
        if !self.sound_authority_current()
            || !self
                .shown
                .still_names(self.latest(), Address::Device(kind, index))
        {
            return None;
        }
        let device = self.shown.device(kind, index)?;
        Some(seeddesk_sound::diagnostics::Device {
            cookie: self.shown.cookie,
            index,
            name: device.name.clone(),
        })
    }

    pub fn channel_gain(&mut self, output: u32, position: u8, volume: u32) {
        let Some(device) = self.shown.device(DeviceKind::Output, output) else {
            return;
        };
        let Ok(channels) = seeddesk_sound::listening::channel_gain(device, position, volume) else {
            return;
        };
        self.send_command(Command::DeviceVolume {
            kind: DeviceKind::Output,
            index: output,
            channels,
        });
    }

    pub fn mono(&mut self, output: u32, enabled: bool) {
        self.send_command(Command::Mono { output, enabled });
    }

    pub fn appearance_changed(&mut self) {
        if let Some(message) = &mut self.notice {
            message.refresh();
        }
        if let Some(message) = &mut self.trouble {
            message.refresh();
        }
        for failure in &mut self.hardware_failures {
            failure.said.refresh();
        }
        self.pointer_left();
        self.stale = true;
        self.dirty = true;
    }

    #[must_use]
    pub fn new(text: Text) -> Self {
        Self {
            text,
            world: World::default(),
            live_instance: None,
            test_state: None,
            test_token: 0,
            test_outbox: None,
            stable: StableList::default(),
            stable_hardware: StableList::default(),
            requested: None,
            shown: World::default(),
            pending: Vec::new(),
            asked: 0,
            hardware: Vec::new(),
            shown_hardware: Vec::new(),
            hardware_pending: Vec::new(),
            hardware_confirmed_while_held: Vec::new(),
            hardware_failures: Vec::new(),
            hardware_applied: std::collections::BTreeMap::new(),
            hardware_asked: 0,
            tab: Tab::Outputs,
            show_monitors: false,
            scroll: ScrollView::new(),
            focus: None,
            pointer: None,
            pointer_held: false,
            hovered: None,
            press: ButtonInteraction::new(),
            dragging: None,
            notice: None,
            trouble: Some(crate::service_locale::deferred(
                "Looking for this machine's sound server…",
                &[],
            )),
            width: theme::INITIAL_WIDTH,
            height: theme::INITIAL_HEIGHT,
            layout: Layout::default(),
            stale: true,
            layout_follows_request: false,
            outbox: Vec::new(),
            hardware_outbox: Vec::new(),
            dirty: true,
            event_sounds_busy: false,
            event_sounds_switch: None,
            event_sounds_notice: None,
            appearance_outbox: None,
        }
    }

    pub fn event_sounds_reply(
        &mut self,
        answer: Result<seeddesk_ui::appearance::service::Reply, String>,
    ) {
        use seeddesk_ui::appearance::service::{self, Reply};
        // A save still going on keeps the switch busy until it settles, so
        // pressing it again is not refused as one still being prepared.
        self.event_sounds_busy = matches!(answer, Ok(Reply::Pending { .. }));
        let own = self
            .event_sounds_notice
            .as_ref()
            .is_some_and(|(switch, said)| {
                *switch == self.event_sounds_switch && self.notice.as_ref() == Some(said)
            });
        let said = match answer {
            Ok(Reply::Pending { .. }) => {
                // Do not overwrite an unread notice or hardware failure with a pending save
                // indicator.
                if !own && (self.notice.is_some() || self.hardware_failure_said().is_some()) {
                    self.invalidate();
                    return;
                }
                event_sounds_still_saving()
            }
            Ok(Reply::Saved { snapshot }) => {
                // The saved choice shows in the switch, so nothing said of
                // saving it holds any more. Whatever else the page said is
                // still unread.
                if own {
                    self.notice = None;
                }
                seeddesk_ui::appearance::adopt(snapshot);
                self.invalidate();
                return;
            }
            // The desktop words these for every caller; the save may have
            // been made, so say how to find out.
            Ok(Reply::Unavailable { reason }) if service::reloaded(&reason) => {
                crate::service_locale::deferred(
                    "The desktop was reloaded before it confirmed the event sound setting. Close and reopen Settings to see whether it was saved.",
                    &[],
                )
            }
            // The save finished, but its answer is gone: a newer change
            // took its place first.
            Ok(Reply::Unavailable { reason }) if service::replaced(&reason) => {
                crate::service_locale::deferred(
                    "Settings could not confirm whether the event sound setting was saved. Close and reopen Settings to check it.",
                    &[],
                )
            }
            Ok(Reply::Unavailable { reason }) | Err(reason) => crate::service_locale::with_detail(
                "The event sound setting could not be saved.",
                reason,
            ),
            _ => crate::service_locale::deferred(
                "The desktop did not save the event sound setting. Try again.",
                &[],
            ),
        };
        self.notice = Some(said.clone());
        self.event_sounds_notice = Some((self.event_sounds_switch.clone(), said));
        self.invalidate();
    }

    pub fn resize(&mut self, width: i32, height: i32) {
        if (self.width, self.height) == (width, height) {
            return;
        }
        self.width = width;
        self.height = height;
        self.invalidate();
    }

    fn view(&self) -> View<'_> {
        View {
            protected: (!self.layout_follows_request
                && (self.stable.protected() || self.stable_hardware.protected()))
            .then_some(&self.layout),
            world: &self.shown,
            hardware: &self.shown_hardware,
            width: self.width,
            height: self.height,
            tab: self.tab,
            show_monitors: self.show_monitors,
            event_sounds_busy: self.event_sounds_busy,
            scroll: self.scroll,
            notice: self.notice.as_deref().or(self.hardware_failure_said()),
            retry: self.notice.is_none() && self.hardware_retry_offered(),
            trouble: self.trouble.as_deref(),
            authority: self.sound_authority_current(),
            latest: self.stable.pending(),
            latest_hardware: self
                .stable_hardware
                .pending()
                .map(|report| report.devices.as_slice()),
            test: self.test_state.as_ref(),
        }
    }

    #[must_use]
    pub fn layout(&mut self) -> &Layout {
        if self.stale {
            self.layout = crate::pages::sound::layout::build(&self.view(), &self.text);
            if !self.stable.protected() {
                self.scroll.clamp(self.layout.extent);
            }
            self.stale = false;
            self.layout_follows_request = false;
        }
        &self.layout
    }

    fn invalidate(&mut self) {
        self.stale = true;
        self.dirty = true;
    }

    pub fn describes(&mut self, update: Update) {
        match update {
            Update::Described(world) => {
                if self.live_instance != Some(world.instance) {
                    self.stop_sound_test();
                    self.pending.clear();
                    self.dragging = None;
                    self.press.cancel();
                }
                self.live_instance = Some(world.instance);
                self.pending
                    .retain(|(number, _, _)| *number > world.applied);
                let answered = self
                    .requested
                    .is_some_and(|requested| requested.answered_by(&world));
                if let Some(world) = self.stable.offer(*world) {
                    self.world = world;
                    if answered {
                        self.requested = None;
                    }
                } else if answered && !self.pointer_held {
                    self.adopt_requested();
                } else {
                    // Held rows stand still, but which of their controls
                    // still name what they show is decided anew.
                    self.invalidate();
                }
                // Every change numbered at or below what this description was
                // asked after is a change it already includes, however it
                // turned out.
                let recovered = self.trouble.take().is_some();
                self.restate();
                if recovered {
                    self.invalidate();
                }
            }
            Update::Refused(mut said) => {
                said.refresh();
                self.notice = Some(said);
                self.invalidate();
            }
            Update::Gone(mut said) => {
                self.stop_sound_test();
                self.requested = None;
                self.live_instance = None;
                self.dragging = None;
                self.press.cancel();
                said.refresh();
                self.pending.clear();
                self.trouble = Some(said);
                if let Some(world) = self.stable.offer(World::default()) {
                    self.world = world;
                    self.restate();
                } else {
                    self.invalidate();
                }
            }
        }
    }

    /// Drivers re-emit full state on every change (including physical buttons); skip redraw when
    /// unchanged.
    pub fn hardware_report(&mut self, report: Report) {
        let pending_before = self.hardware_pending.len();
        let confirmed: Vec<(u64, DeviceKey)> = self
            .hardware_pending
            .iter()
            .filter(|(sequence, _, _, key)| report.confirms(key, *sequence))
            .map(|(sequence, _, _, key)| (*sequence, key.clone()))
            .collect();
        self.hardware_pending.retain(|(sequence, _, _, key)| {
            !report.includes(key, *sequence)
                && report.devices.iter().any(|offered| offered.key == *key)
        });
        let unchanged = match self.stable_hardware.pending() {
            Some(latest) => *latest == report,
            None => self.hardware == report.devices && self.hardware_applied == report.applied,
        };
        if unchanged && pending_before == self.hardware_pending.len() {
            return;
        }
        // Confirming report applies immediately under a resting pointer so control availability
        // updates; defer only while button is held.
        if !confirmed.is_empty() && !self.pointer_held {
            self.adopt_hardware(report);
            return;
        }
        if let Some(report) = self.stable_hardware.offer(report) {
            self.hardware_applied = report.applied;
            self.hardware = report.devices;
            self.hardware_confirmed_while_held.clear();
        } else {
            self.hardware_confirmed_while_held.extend(confirmed);
            if let Some(latest) = self.stable_hardware.pending() {
                self.hardware_confirmed_while_held
                    .retain(|(sequence, key)| latest.confirms(key, *sequence));
            }
        }
        self.restate();
    }

    fn adopt_hardware(&mut self, report: Report) {
        self.hardware_applied = report.applied;
        self.hardware = report.devices;
        self.stable_hardware.discard_pending();
        self.hardware_confirmed_while_held.clear();
        self.layout_follows_request = true;
        self.restate();
        self.invalidate();
    }

    pub fn hardware_outcome(&mut self, outcome: hardware::Outcome) {
        let number = self
            .shown_hardware
            .iter()
            .find(|placement| placement.offered.key == outcome.key)
            .map_or(0, |placement| placement.offered.number);
        let setting = |held: &DeviceKey, request: &Request| {
            *held == outcome.key && request.same_setting(&outcome.request)
        };
        match outcome.failure {
            Some(reason) => {
                // What it was shown as stops being shown: the device's own
                // statement is what it is now.
                self.hardware_pending
                    .retain(|(sequence, _, request, held)| {
                        !(setting(held, request) && *sequence <= outcome.sequence)
                    });
                // A newer choice for the same setting is what the person
                // wants now, whether it is on its way or already failed.
                let superseded =
                    self.hardware_pending
                        .iter()
                        .any(|(sequence, _, request, held)| {
                            setting(held, request) && *sequence > outcome.sequence
                        })
                        || self.hardware_failures.iter().any(|failure| {
                            setting(&failure.key, &failure.request)
                                && failure.sequence > outcome.sequence
                        });
                if !superseded {
                    self.hardware_failures
                        .retain(|failure| !setting(&failure.key, &failure.request));
                    let said = crate::service_locale::composed(
                        "{operation} {reason}",
                        &[
                            (
                                "operation",
                                crate::service_locale::deferred(
                                    "The device setting could not be changed.",
                                    &[],
                                ),
                            ),
                            ("reason", reason),
                        ],
                    );
                    self.hardware_failures.push(HardwareFailure {
                        sequence: outcome.sequence,
                        number,
                        key: outcome.key,
                        request: outcome.request,
                        said,
                    });
                    // The newest thing that went wrong is what the band says.
                    self.notice = None;
                }
            }
            None => self.hardware_failures.retain(|failure| {
                !(setting(&failure.key, &failure.request) && failure.sequence <= outcome.sequence)
            }),
        }
        self.restate();
        self.invalidate();
    }

    fn hardware_failure_said(&self) -> Option<&str> {
        self.hardware_failures
            .iter()
            .max_by_key(|failure| failure.sequence)
            .map(|failure| failure.said.as_str())
    }

    fn hardware_retry_offered(&self) -> bool {
        self.hardware_failures
            .iter()
            .max_by_key(|failure| failure.sequence)
            .is_some_and(|failure| failure.retryable(self.hardware_key(failure.number).as_ref()))
    }

    /// Asks again, exactly, for every failed change whose device is still
    /// the one that refused it. Each failure stays until what became of its
    /// new attempt is known.
    fn retry_hardware(&mut self) {
        let mut failures = std::mem::take(&mut self.hardware_failures);
        failures.sort_by_key(|failure| failure.sequence);
        for failure in failures {
            if failure.retryable(self.hardware_key(failure.number).as_ref()) {
                self.ask_hardware(failure.number, failure.request.clone());
            }
            self.hardware_failures.push(failure);
        }
    }

    /// Takes the notice away: a refusal first, then any failed device
    /// change, which is then no longer offered for Retry.
    fn dismiss(&mut self) -> bool {
        let dismissed = self.notice.take().is_some() || {
            let failed = !self.hardware_failures.is_empty();
            self.hardware_failures.clear();
            failed
        };
        if dismissed {
            self.invalidate();
        }
        dismissed
    }

    /// Rebuilds `shown` from `world` plus `pending`, and pairs `shown_hardware` with each card's
    /// sound-server state plus pending device changes.
    fn restate(&mut self) {
        let before = self.shown.clone();
        let before_hardware = self.shown_hardware.clone();
        self.shown = self.world.clone();
        if let Some(latest) = self.stable.pending() {
            project_world(&mut self.shown, latest);
        }
        if let Some((target, _)) = &self.dragging {
            match target {
                Target::Volume(Subject::Device(kind, index)) | Target::Balance(kind, index) => {
                    if let (Some(old), Some(current)) = (
                        before.device(*kind, *index),
                        self.shown.device_mut(*kind, *index),
                    ) {
                        current.volume.clone_from(&old.volume);
                    }
                }
                Target::ChannelGain(index, _) => {
                    if let (Some(old), Some(current)) = (
                        before.device(DeviceKind::Output, *index),
                        self.shown.device_mut(DeviceKind::Output, *index),
                    ) {
                        current.volume.clone_from(&old.volume);
                    }
                }
                Target::Volume(Subject::Stream(kind, index)) => {
                    if let (Some(old), Some(current)) = (
                        before.stream(*kind, *index),
                        self.shown.stream_mut(*kind, *index),
                    ) {
                        current.volume.clone_from(&old.volume);
                    }
                }
                _ => {}
            }
        }
        for (_, change, resources) in &self.pending {
            if resources.iter().all(|resource| self.shown.holds(resource)) {
                change.apply(&mut self.shown);
            }
        }
        let mut projected_hardware = self.hardware.clone();
        if let Some(latest) = self.stable_hardware.pending() {
            project_hardware(&mut projected_hardware, &latest.devices);
        }
        self.shown_hardware = hardware::place(&projected_hardware, &self.shown, &|card| {
            self.shown.usb_devices.get(&card).cloned()
        });
        // A control being dragged stays where the pointer holds it.
        if let Some((
            Target::HardwareLevel(number, id) | Target::HardwareChannel(number, id, _),
            _,
        )) = &self.dragging
        {
            let held = before_hardware
                .iter()
                .find(|placement| placement.offered.number == *number)
                .and_then(|placement| placement.offered.value(id))
                .cloned();
            if let (Some(held), Some(current)) = (
                held,
                self.shown_hardware
                    .iter_mut()
                    .find(|placement| placement.offered.number == *number),
            ) {
                current.offered.apply(&Request {
                    control: id.clone(),
                    value: held,
                });
            }
        }
        for (_, number, request, key) in &self.hardware_pending {
            if let Some(placement) = self.shown_hardware.iter_mut().find(|placement| {
                placement.offered.number == *number && placement.offered.key == *key
            }) {
                placement.offered.apply(request);
            }
        }
        if before == self.shown && before_hardware == self.shown_hardware {
            return;
        }
        // Invalidate layout before resolving focus so items removed in the replaced snapshot are
        // not matched.
        self.invalidate();
        if self
            .focus
            .is_some_and(|subject| self.subjects().all(|held| held != subject))
        {
            self.focus = None;
        }
    }

    fn send_command(&mut self, command: Command) {
        if let Some(change) = Change::for_command(&command) {
            self.ask(change, command);
        } else {
            self.ask_only(command);
        }
    }

    fn ask(&mut self, change: Change, command: Command) {
        let Some(order) = self.order_for(self.asked + 1, command) else {
            return;
        };
        if matches!(&change, Change::MadeDefault(..)) {
            self.layout_follows_request = true;
        }
        self.asked += 1;
        self.pending
            .push((self.asked, change, order.resources.clone()));
        self.outbox.push(order);
        self.restate();
    }

    /// Increments sequence without tracking a pending delta since server snapshots still reflect
    /// its order.
    fn ask_only(&mut self, command: Command) {
        let Some(order) = self.order_for(self.asked + 1, command) else {
            return;
        };
        self.asked += 1;
        if matches!(order.command, Command::Mono { .. }) {
            self.requested = Some(Requested::Numbered(self.asked));
        }
        self.outbox.push(order);
        self.invalidate();
    }

    /// Asks the server to describe the machine again, which changes nothing
    /// and is therefore not numbered.
    fn reread(&mut self) {
        self.requested = Some(Requested::Reread);
        self.outbox.push(Order {
            instance: self.shown.instance,
            sequence: 0,
            command: Command::Reread,
            resources: Vec::new(),
        });
    }

    fn ask_hardware(&mut self, number: u32, request: Request) {
        let Some(key) = self.hardware_key(number) else {
            return;
        };
        self.hardware_failures
            .retain(|failure| failure.key != key || !failure.request.same_setting(&request));
        self.hardware_asked += 1;
        self.hardware_pending
            .push((self.hardware_asked, number, request.clone(), key.clone()));
        self.hardware_outbox.push(hardware::Order {
            sequence: self.hardware_asked,
            key,
            request,
        });
        self.restate();
    }

    fn hardware_offered(&self, number: u32) -> Option<&Offered> {
        self.shown_hardware
            .iter()
            .map(|placement| &placement.offered)
            .find(|offered| offered.number == number && offered.device.problem.is_none())
    }

    /// Current authority is independent of a held row's geometry and values:
    /// the device shown must still be offered, by the same connection.
    fn hardware_key(&self, number: u32) -> Option<DeviceKey> {
        let key = self.hardware_offered(number)?.key.clone();
        let latest = self
            .stable_hardware
            .pending()
            .map_or(self.hardware.as_slice(), |report| report.devices.as_slice());
        latest
            .iter()
            .any(|offered| offered.device.problem.is_none() && offered.key == key)
            .then_some(key)
    }

    fn maximum_of(&self, target: &Target) -> i32 {
        match target {
            Target::Balance(_, _) => theme::role_balance_range(),
            Target::HardwareLevel(number, id) => self
                .hardware_offered(*number)
                .and_then(|offered| offered.device.control(id))
                .and_then(|control| steps(&control.kind, &control.value))
                .map_or(0, |(_, maximum)| maximum),
            Target::HardwareChannel(_, _, _) => i32::from(u8::MAX),
            _ => theme::MAXIMUM_PERCENT,
        }
    }

    pub fn pointer_moved(&mut self, x: f64, y: f64) {
        self.pointer = Some((x, y));
        self.settle_list();
        if self.scroll.held() {
            let (bar, extent) = (self.layout().bar, self.list_extent());
            if self.scroll.drag(bar, x, y, extent) {
                self.invalidate();
            }
            return;
        }
        if let Some((target, hold)) = self.dragging.clone() {
            self.drag_to(&target, hold, x);
            self.dirty = true;
        }
        self.follow_pointer();
    }

    pub fn pointer_left(&mut self) {
        self.pointer = None;
        self.hovered = None;
        self.dragging = None;
        self.press.cancel();
        self.stable.release();
        self.stable_hardware.release();
        self.pointer_held = false;
        self.hardware_confirmed_while_held.clear();
        self.settle_list();
        self.dirty = true;
    }

    fn follow_pointer(&mut self) {
        let over = match self.pointer {
            Some((x, y)) => self.layout().target_at(x, y).cloned(),
            None => None,
        };
        if self.hovered != over {
            self.hovered = over;
            self.dirty = true;
        }
    }

    pub fn pressed(&mut self, x: f64, y: f64) {
        self.pointer = Some((x, y));
        self.settle_list();
        let captured = self.layout().target_at(x, y).cloned();
        let captured = captured.map(|target| {
            let setter = match &target {
                Target::Mute(Subject::Device(kind, index)) => {
                    self.shown.device(*kind, *index).map(|device| !device.muted)
                }
                Target::Mute(Subject::Stream(kind, index)) => {
                    self.shown.stream(*kind, *index).map(|stream| !stream.muted)
                }
                Target::Switch(kind, index) => self
                    .shown
                    .device(*kind, *index)
                    .map(|device| device.state != seeddesk_sound::protocol::RunState::Suspended),
                _ => None,
            };
            CapturedAction { target, setter }
        });
        self.stable.press(captured);
        self.stable_hardware.press(());
        self.pointer_held = true;
        self.notice = None;
        self.follow_pointer();
        let (bar, extent) = (self.layout().bar, self.list_extent());
        if self.scroll.press(bar, x, y, extent) {
            self.invalidate();
            return;
        }
        let target = self.hovered.clone();
        match target {
            Some(target) if target.is_slider() => {
                self.press.press(Some(target.clone()));
                // The shared slider's hold: a press on the handle takes it
                // where it was pressed, and one beside it brings it there.
                let press = self
                    .layout()
                    .slider_of(&target)
                    .and_then(|slider| slider.press(x, y));
                if let Some(press) = press {
                    self.dragging = Some((target.clone(), press.hold));
                    if let Some(value) = press.value {
                        self.slide_to(&target, value);
                    }
                }
            }
            other => {
                self.press.press(other);
            }
        }
        self.invalidate();
    }

    pub fn released(&mut self, x: f64, y: f64) {
        self.pointer = Some((x, y));
        self.scroll.release();
        self.follow_pointer();
        let under = self.hovered.clone();
        let dragged = self.dragging.take().is_some();
        let activated = self.press.release(under.as_ref());
        let captured = self.stable.release().flatten();
        self.stable_hardware.release();
        self.pointer_held = false;
        if self.requested.is_some_and(|requested| {
            self.stable
                .pending()
                .is_some_and(|latest| requested.answered_by(latest))
        }) {
            self.adopt_requested();
        }
        let acted = activated.and(captured);
        if let (false, Some(target)) = (dragged, acted) {
            match (&target.target, target.setter) {
                (Target::Mute(Subject::Device(kind, index)), Some(muted)) => {
                    self.send_command(Command::DeviceMute {
                        kind: *kind,
                        index: *index,
                        muted,
                    })
                }
                (Target::Mute(Subject::Stream(kind, index)), Some(muted)) => {
                    self.send_command(Command::StreamMute {
                        kind: *kind,
                        index: *index,
                        muted,
                    })
                }
                (Target::Switch(kind, index), Some(suspended)) => {
                    self.send_command(Command::Suspend {
                        kind: *kind,
                        index: *index,
                        suspended,
                    })
                }
                _ => self.act(&target.target),
            }
        }
        let confirmed = std::mem::take(&mut self.hardware_confirmed_while_held);
        if !confirmed.is_empty() {
            if let Some(report) = self
                .stable_hardware
                .pending()
                .filter(|report| {
                    confirmed
                        .iter()
                        .any(|(sequence, key)| report.confirms(key, *sequence))
                })
                .cloned()
            {
                self.adopt_hardware(report);
            }
        }
        self.restate();
        self.settle_list();
        self.invalidate();
    }

    fn settle_list(&mut self) {
        let was_protected = self.stable.protected() || self.stable_hardware.protected();
        let over = self.pointer.is_some_and(|(x, y)| {
            x >= 0.0 && y >= 0.0 && x < f64::from(self.width) && y < f64::from(self.height)
        });
        if let Some(world) = self.stable.pointer(over) {
            self.describes(Update::Described(Box::new(world)));
        }
        if let Some(report) = self.stable_hardware.pointer(over) {
            self.hardware_report(report);
        }
        if was_protected && !self.stable.protected() && !self.stable_hardware.protected() {
            self.invalidate();
        }
    }

    /// Positive wheel moves down the list; over a slider it steps that slider by one notch instead
    /// of scrolling, matching mixer behavior.
    pub fn wheel(&mut self, wheel: Wheel) {
        let step = theme::wheel_rows();
        self.follow_pointer();
        match self.hovered.clone().filter(Target::is_slider) {
            Some(target) => {
                // A touchpad's stroke nudges it once it has gone half a
                // notch's way.
                let notches = if wheel.notches == 0 {
                    (wheel.pixels / f64::from(step)).round() as i32
                } else {
                    wheel.notches
                };
                if notches != 0 {
                    self.nudge(
                        &target,
                        -notches.saturating_mul(theme::role_wheel_percent()),
                    );
                }
            }
            None => {
                let extent = self.list_extent();
                let notch = usize::try_from(step).unwrap_or(0);
                if self.scroll.wheel(wheel, notch, 1.0, extent) {
                    self.invalidate();
                }
            }
        }
    }

    fn drag_to(&mut self, target: &Target, hold: slider::Hold, x: f64) {
        let Some(slider) = self.layout().slider_of(target) else {
            return;
        };
        self.slide_to(target, hold.value(&slider, x));
    }

    fn slide_to(&mut self, target: &Target, value: f64) {
        let maximum = self.maximum_of(target);
        #[allow(clippy::cast_possible_truncation)]
        let value = (value.round() as i32).clamp(0, maximum);
        // A balance somebody is putting back in the middle is a balance they
        // want in the middle, and the middle of a track is one pixel wide.
        let value = match target {
            Target::Balance(_, _) if (value - maximum / 2).abs() <= BALANCE_SNAP => maximum / 2,
            _ => value,
        };
        self.set_slider(target, value);
    }

    fn nudge(&mut self, target: &Target, by: i32) {
        let Some(current) = self.slider_value(target) else {
            return;
        };
        // Hardware controls use arbitrary step counts rather than 0-150%, so scale `by` as a share
        // of `maximum_of(target)`, at least 1 step.
        let by = match target {
            Target::HardwareLevel(_, _) => {
                by.signum() * (by.abs() * self.maximum_of(target) / 100).max(1)
            }
            _ => by,
        };
        self.set_slider(target, (current + by).clamp(0, self.maximum_of(target)));
    }

    fn slider_value(&self, target: &Target) -> Option<i32> {
        match target {
            Target::Volume(Subject::Device(kind, index)) => {
                let device = self.shown.device(*kind, *index)?;
                i32::try_from(percent_of(peak(&device.volume))).ok()
            }
            Target::Volume(Subject::Stream(kind, index)) => {
                let stream = self.shown.stream(*kind, *index)?;
                i32::try_from(percent_of(peak(&stream.volume))).ok()
            }
            Target::Balance(kind, index) => {
                let device = self.shown.device(*kind, *index)?;
                balance_of(&device.volume, &device.channel_map)
            }
            Target::ChannelGain(output, position) => {
                let device = self.shown.device(DeviceKind::Output, *output)?;
                let at = device.channel_map.iter().position(|at| at == position)?;
                i32::try_from(percent_of(*device.volume.get(at)?)).ok()
            }
            Target::HardwareLevel(number, id) => {
                let control = self.hardware_offered(*number)?.device.control(id)?;
                steps(&control.kind, &control.value).map(|(at, _)| at)
            }
            Target::HardwareChannel(number, id, channel) => {
                let Value::Colour(colour) = self.hardware_offered(*number)?.value(id)? else {
                    return None;
                };
                Some(i32::from(match channel {
                    Channel::Red => colour.red,
                    Channel::Green => colour.green,
                    Channel::Blue => colour.blue,
                }))
            }
            _ => None,
        }
    }

    pub const SLIDER_ACTION: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Action);

    fn set_slider(&mut self, target: &Target, value: i32) {
        if self.slider_value(target) == Some(value) {
            return;
        }
        match target {
            Target::Volume(Subject::Device(kind, index)) => {
                let Some(device) = self.shown.device(*kind, *index) else {
                    return;
                };
                self.send_command(Command::DeviceVolume {
                    kind: *kind,
                    index: *index,
                    channels: volume_at_percent(&device.volume, value),
                });
            }
            Target::Volume(Subject::Stream(kind, index)) => {
                let Some(stream) = self
                    .shown
                    .stream(*kind, *index)
                    .filter(|stream| stream.has_volume && stream.volume_writable)
                else {
                    return;
                };
                self.send_command(Command::StreamVolume {
                    kind: *kind,
                    index: *index,
                    channels: volume_at_percent(&stream.volume, value),
                });
            }
            Target::Balance(kind, index) => {
                let Some(device) = self.shown.device(*kind, *index) else {
                    return;
                };
                self.send_command(Command::DeviceVolume {
                    kind: *kind,
                    index: *index,
                    channels: volume_at_balance(&device.volume, value),
                });
            }
            Target::ChannelGain(output, position) => {
                self.channel_gain(
                    *output,
                    *position,
                    volume_of(u32::try_from(value).unwrap_or(0)),
                );
            }
            Target::HardwareLevel(number, id) => {
                let Some(Kind::Integer { minimum, step, .. }) = self
                    .hardware_offered(*number)
                    .and_then(|offered| offered.device.control(id))
                    .map(|control| control.kind.clone())
                else {
                    return;
                };
                let Some(level) = i64::from(value)
                    .checked_mul(step)
                    .and_then(|steps| steps.checked_add(minimum))
                else {
                    return;
                };
                self.ask_hardware(
                    *number,
                    Request {
                        control: id.clone(),
                        value: Value::Integer(level),
                    },
                );
            }
            Target::HardwareChannel(number, id, channel) => {
                let Some(Value::Colour(mut colour)) = self
                    .hardware_offered(*number)
                    .and_then(|offered| offered.value(id))
                    .cloned()
                else {
                    return;
                };
                let level = u8::try_from(value).unwrap_or(0);
                match channel {
                    Channel::Red => colour.red = level,
                    Channel::Green => colour.green = level,
                    Channel::Blue => colour.blue = level,
                }
                self.ask_hardware(
                    *number,
                    Request {
                        control: id.clone(),
                        value: Value::Colour(colour),
                    },
                );
            }
            _ => {}
        }
    }

    /// Ignores unknown sections (desktop shares one section vocabulary across apps) and missing
    /// devices (keeps current selection rather than falling back by index).
    pub fn show_tab(&mut self, tab: Tab) {
        if self.tab != tab {
            self.act(&Target::Show(tab));
        }
        self.dirty = true;
    }

    pub fn show_section(&mut self, ask: &crate::activation::Show) {
        let (tab, kind) = match ask.section.as_str() {
            crate::activation::SECTION_OUTPUTS => (Tab::Outputs, DeviceKind::Output),
            crate::activation::SECTION_INPUTS => (Tab::Inputs, DeviceKind::Input),
            _ => return,
        };
        self.show_tab(tab);
        let Some(device) = ask.device.as_deref() else {
            return;
        };
        // By the server's own identifier, never by where a device stood in a
        // list: the list is the machine's and it changes without this window.
        let found = self
            .shown
            .devices(kind)
            .iter()
            .find(|entry| entry.name == device)
            .map(|entry| entry.index);
        if let Some(index) = found {
            self.focus = Some(Subject::Device(kind, index));
            self.show_focus();
        }
        self.dirty = true;
    }

    pub const ACTION: seeddesk_app_drawing::widget::WidgetSource = widget_source!(Action);

    /// Takes in the description the person asked for, held back under the
    /// resting pointer, as if the pointer had left the list.
    fn adopt_requested(&mut self) {
        self.requested = None;
        if let Some(world) = self.stable.pending().cloned() {
            self.stable.discard_pending();
            self.world = world;
            self.layout_follows_request = true;
            self.restate();
            self.invalidate();
        }
    }

    fn adopt_pending_topology(&mut self) {
        if let Some(world) = self.stable.pending().cloned() {
            self.world = world;
        }
        if let Some(report) = self.stable_hardware.pending().cloned() {
            self.hardware_applied = report.applied;
            self.hardware = report.devices;
        }
        self.stable.discard_pending();
        self.stable_hardware.discard_pending();
        self.hardware_confirmed_while_held.clear();
        self.layout_follows_request = true;
        self.restate();
    }

    fn act(&mut self, target: &Target) {
        match target {
            Target::Show(tab) => {
                if self.tab != *tab {
                    self.stop_sound_test();
                    self.tab = *tab;
                    self.scroll.reset();
                    self.focus = None;
                    self.adopt_pending_topology();
                }
            }
            Target::ShowMonitors => {
                self.show_monitors = !self.show_monitors;
                self.scroll.reset();
                self.adopt_pending_topology();
            }
            // One appearance change is out at a time, whichever switch sent it.
            Target::EventSounds | Target::BackgroundSounds | Target::TypingSounds => {
                if !self.event_sounds_busy {
                    let snapshot = seeddesk_ui::appearance::for_editing();
                    let mut preferences = snapshot.preferences;
                    let switched = match target {
                        Target::BackgroundSounds => &mut preferences.ambient_sounds,
                        Target::TypingSounds => &mut preferences.typing_sounds,
                        _ => &mut preferences.event_sounds,
                    };
                    *switched = !*switched;
                    self.appearance_outbox = Some(seeddesk_ui::appearance::service::Request::new(
                        seeddesk_ui::appearance::service::Operation::Apply {
                            expected: snapshot.revision,
                            preferences,
                        },
                    ));
                    self.event_sounds_busy = true;
                    self.event_sounds_switch = Some(target.clone());
                    self.invalidate();
                }
            }
            Target::Reread => self.reread(),
            Target::Mute(subject) => self.toggle_mute(*subject),
            Target::MakeDefault(kind, index) => {
                let Some(name) = self
                    .shown
                    .device(*kind, *index)
                    .map(|device| device.name.clone())
                else {
                    return;
                };
                self.send_command(Command::MakeDefault { kind: *kind, name });
            }
            Target::Switch(kind, index) => {
                let Some(device) = self.shown.device(*kind, *index) else {
                    return;
                };
                let suspended = device.state != seeddesk_sound::protocol::RunState::Suspended;
                self.send_command(Command::Suspend {
                    kind: *kind,
                    index: *index,
                    suspended,
                });
            }
            Target::Port { kind, index, port } => self.send_command(Command::ChoosePort {
                kind: *kind,
                index: *index,
                port: port.clone(),
            }),
            Target::Attach {
                kind,
                index,
                device,
            } => self.send_command(Command::MoveStream {
                kind: *kind,
                index: *index,
                device: *device,
            }),
            Target::End(kind, index) => self.send_command(Command::EndStream {
                kind: *kind,
                index: *index,
            }),
            Target::Profile { card, profile } => self.send_command(Command::ChooseProfile {
                card: *card,
                profile: profile.clone(),
            }),
            Target::HardwareSet(number, id, value) => self.ask_hardware(
                *number,
                Request {
                    control: id.clone(),
                    value: value.clone(),
                },
            ),
            Target::HardwareRetry => self.retry_hardware(),
            Target::TestMicrophone(index) => self.start_microphone_test(*index),
            Target::TestSpeaker(index, position) => self.start_speaker_test(*index, *position),
            Target::StopTest => self.stop_sound_test(),
            Target::Mono(output, enabled) => self.mono(*output, *enabled),
            Target::Volume(_)
            | Target::Balance(_, _)
            | Target::ChannelGain(_, _)
            | Target::HardwareLevel(_, _)
            | Target::HardwareChannel(_, _, _) => {}
        }
        self.invalidate();
    }

    fn toggle_mute(&mut self, subject: Subject) {
        match subject {
            Subject::Device(kind, index) => {
                if let Some(device) = self.shown.device(kind, index) {
                    let muted = !device.muted;
                    self.send_command(Command::DeviceMute { kind, index, muted });
                }
            }
            Subject::Stream(kind, index) => {
                if let Some(stream) = self.shown.stream(kind, index) {
                    let muted = !stream.muted;
                    self.send_command(Command::StreamMute { kind, index, muted });
                }
            }
            Subject::Hardware(_) | Subject::Card(_) => {}
        }
    }

    pub fn key(&mut self, press: Press, shift: bool) {
        let step = if shift {
            theme::role_coarse_step_percent()
        } else {
            theme::role_step_percent()
        };
        match press {
            Press::Up => self.move_focus(-1),
            Press::Down => self.move_focus(1),
            Press::Left => self.nudge_focus(-step),
            Press::Right => self.nudge_focus(step),
            Press::PageUp => self.scroll_list(Key::PageUp),
            Press::PageDown => self.scroll_list(Key::PageDown),
            Press::Home => self.scroll_list(Key::Home),
            Press::End => self.scroll_list(Key::End),
            Press::NextTab => self.step_tab(seeddesk_app_widgets::tabs::Step::Next),
            Press::PreviousTab => self.step_tab(seeddesk_app_widgets::tabs::Step::Previous),
            Press::Escape => {
                self.dismiss();
            }
            Press::Enter => {
                if let Some(subject) = self.focus {
                    match subject {
                        Subject::Device(kind, index) => {
                            self.act(&Target::MakeDefault(kind, index));
                        }
                        Subject::Stream(_, _) => {
                            self.toggle_mute(subject);
                        }
                        Subject::Hardware(_) | Subject::Card(_) => {}
                    }
                }
            }
            Press::Delete => {
                if let Some(Subject::Stream(kind, index)) = self.focus {
                    self.act(&Target::End(kind, index));
                }
            }
            Press::Letter(letter) => self.letter(letter),
        }
        self.dirty = true;
    }

    fn letter(&mut self, letter: char) {
        let press =
            seeddesk_app_widgets::keys::KeyPress::read(letter as u32, None, Default::default());
        if let Some(entry) = self.command_table().matching(&press, letter as u32) {
            self.run_table_command(entry.action);
            return;
        }
        match letter {
            '+' | '=' => self.nudge_focus(theme::role_step_percent()),
            '-' | '_' => self.nudge_focus(-theme::role_step_percent()),
            _ => {}
        }
    }

    fn subjects(&mut self) -> impl Iterator<Item = Subject> + '_ {
        self.layout()
            .entries
            .iter()
            .map(|entry| entry.subject)
            .collect::<Vec<_>>()
            .into_iter()
    }

    fn move_focus(&mut self, by: i32) {
        let subjects = self.subjects().collect::<Vec<_>>();
        if subjects.is_empty() {
            return;
        }
        let at = self
            .focus
            .and_then(|held| subjects.iter().position(|subject| *subject == held));
        let next = match at {
            None if by > 0 => 0,
            None => subjects.len() - 1,
            Some(at) => {
                let moved = i64::try_from(at).unwrap_or(0) + i64::from(by);
                let last = i64::try_from(subjects.len() - 1).unwrap_or(0);
                usize::try_from(moved.clamp(0, last)).unwrap_or(0)
            }
        };
        self.focus = Some(subjects[next]);
        self.invalidate();
        self.show_focus();
    }

    fn show_focus(&mut self) {
        let Some(subject) = self.focus else {
            return;
        };
        let (list, area, scroll, extent) = {
            let layout = self.layout();
            let Some(entry) = layout.entry(subject) else {
                return;
            };
            (layout.list, entry.area, layout.scroll, layout.extent)
        };
        // Where the panel stands in the whole list, with a gap's worth of
        // the list above and below it.
        let start = area.y - list.y + scroll - theme::role_gap();
        let pixels = |length: i32| usize::try_from(length).unwrap_or(0);
        if self.scroll.reveal(
            pixels(start),
            pixels(area.height + theme::role_gap() * 2),
            extent,
        ) {
            self.invalidate();
        }
    }

    fn nudge_focus(&mut self, by: i32) {
        match self.focus {
            // A device's first number it offers now is the one the arrows
            // move; one the device is setting by itself is not nudged off it.
            Some(Subject::Hardware(number)) => {
                let first = self.hardware_offered(number).and_then(|offered| {
                    offered
                        .device
                        .groups
                        .iter()
                        .flat_map(|group| &group.controls)
                        .find(|control| {
                            control.enabled && matches!(control.kind, Kind::Integer { .. })
                        })
                        .map(|control| Target::HardwareLevel(number, control.id.clone()))
                });
                if let Some(target) = first {
                    self.nudge(&target, by);
                }
            }
            Some(subject) => self.nudge(&Target::Volume(subject), by),
            None => {}
        }
    }

    fn step_tab(&mut self, step: seeddesk_app_widgets::tabs::Step) {
        let at = Tab::ALL
            .iter()
            .position(|tab| *tab == self.tab)
            .unwrap_or(0);
        let next = seeddesk_app_widgets::tabs::stepped(at, Tab::ALL.len(), step);
        self.act(&Target::Show(Tab::ALL[next]));
    }

    fn list_extent(&mut self) -> Extent {
        self.layout().extent
    }

    fn scroll_list(&mut self, key: Key) {
        let extent = self.list_extent();
        if self.scroll.key(key, 0, extent) == Some(true) {
            self.invalidate();
        }
    }

    /// Reports hover/press state for `seeddesk_app_ui::ButtonCursor` so cursor feedback matches
    /// other SeedDesk windows.
    pub fn pointer_state(&mut self) -> Option<ButtonState> {
        self.follow_pointer();
        let target = self.hovered.clone()?;
        Some(self.press.state(&target, Some(&target), true))
    }

    pub fn draw(&mut self, canvas: &mut Canvas) {
        self.follow_pointer();
        let hovered = self.hovered.clone();
        let pressed = self.press.armed().cloned();
        let focus = self.focus;
        let _placed = self.layout();
        crate::pages::sound::paint::window(
            canvas,
            &self.text,
            &self.layout,
            Feedback {
                hovered: hovered.as_ref(),
                pressed: pressed.as_ref(),
                focus,
            },
        );
        self.dirty = false;
    }
}

impl App {
    /// The panel the cursor is on and the part of it the list shows now,
    /// read from the layout the window last drew; nothing of it shown when it
    /// is scrolled out of the list.
    pub(super) fn focus_area(&self) -> Option<(Subject, Option<seeddesk_app_drawing::geom::Rect>)> {
        let subject = self.focus?;
        let shown = self
            .layout
            .entry(subject)
            .map(|entry| entry.area.intersect(self.layout.list))
            .filter(|area| !area.is_empty());
        Some((subject, shown))
    }

    pub(super) fn focused_subject(&self) -> Option<Subject> {
        self.focus
    }

    fn command_entries(&self) -> Vec<(Target, seeddesk_app_widgets::commands::Command<()>)> {
        use crate::pages::sound::layout::{self, Piece};
        use seeddesk_app_drawing::icon::Common;
        use seeddesk_app_widgets::commands::{Command, Shortcut};
        let layout = layout::build(&self.view(), &self.text);
        let mut entries: Vec<_> = layout::Tab::ALL
            .into_iter()
            .map(|tab| {
                (
                    Target::Show(tab),
                    Command::new((), tab.label(), Common::Grip).checked(self.tab == tab),
                )
            })
            .collect();
        for placed in layout.all_pieces() {
            let (target, mut command) = match &placed.piece {
                Piece::Button {
                    target,
                    label,
                    look,
                    enabled,
                } => (
                    target.clone(),
                    Command::new((), label, Common::Grip)
                        .enabled(*enabled)
                        .checked(*look == layout::Look::Engaged),
                ),
                Piece::Chip {
                    target,
                    label,
                    chosen,
                    enabled,
                } => (
                    target.clone(),
                    Command::new((), label, Common::Grip)
                        .enabled(*enabled)
                        .checked(*chosen),
                ),
                Piece::Swatch {
                    target,
                    label,
                    chosen,
                    ..
                } => (
                    target.clone(),
                    Command::new((), label, Common::Grip).checked(*chosen),
                ),
                _ => continue,
            };
            if target == Target::Reread {
                command = command
                    .shortcut(Shortcut::function(5))
                    .shortcut(Shortcut::letter('r').ctrl());
                for mask in 3u8..16 {
                    let mut shortcut = Shortcut::letter('r');
                    shortcut.control = mask & 1 != 0;
                    shortcut.shift = mask & 2 != 0;
                    shortcut.alt = mask & 4 != 0;
                    shortcut.logo = mask & 8 != 0;
                    command.shortcuts.push(shortcut);
                }
            }
            entries.push((target, command));
        }
        let with_shift = |shortcut: Shortcut| [shortcut, shortcut.shift()];
        let focused_mute = self
            .focus
            .filter(|subject| !matches!(subject, Subject::Hardware(_)))
            .map(Target::Mute);
        for (target, entry) in &mut entries {
            let (letter, enter) = match target {
                Target::Mute(_) if Some(&*target) == focused_mute.as_ref() => {
                    (Some('m'), matches!(self.focus, Some(Subject::Stream(_, _))))
                }
                Target::MakeDefault(kind, index)
                    if self.focus == Some(Subject::Device(*kind, *index)) =>
                {
                    (Some('d'), true)
                }
                Target::Switch(kind, index)
                    if self.focus == Some(Subject::Device(*kind, *index)) =>
                {
                    (Some('s'), false)
                }
                Target::Reread => (Some('r'), false),
                Target::EventSounds => (Some('e'), false),
                Target::BackgroundSounds => (Some('b'), false),
                Target::TypingSounds => (Some('t'), false),
                Target::ShowMonitors => (Some('h'), false),
                Target::Show(tab) => (
                    Tab::ALL
                        .iter()
                        .position(|at| *at == *tab)
                        .map(|index| char::from(b'1' + index as u8)),
                    false,
                ),
                _ => (None, false),
            };
            if let Some(letter) = letter {
                entry.shortcuts.extend(with_shift(Shortcut::letter(letter)));
            }
            if enter {
                for key in [Key::Enter, Key::Space] {
                    entry.shortcuts.extend(with_shift(Shortcut::named(key)));
                }
            }
            if let Target::End(kind, index) = target {
                if self.focus == Some(Subject::Stream(*kind, *index)) {
                    entry
                        .shortcuts
                        .extend(with_shift(Shortcut::named(Key::Delete)));
                }
            }
        }
        entries
    }
    pub fn command_table(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        let mut next_id = 0u32;
        let mut table = seeddesk_app_widgets::commands::Table::new(
            self.command_entries().into_iter().map(|(_, c)| c),
        )
        .map(|_| {
            let id = next_id;
            next_id += 1;
            id
        });
        use seeddesk_app_drawing::icon::Common;
        use seeddesk_app_widgets::commands::{Command as Entry, Shortcut};
        let enabled = match self.focus {
            Some(Subject::Device(_, _) | Subject::Hardware(_)) => true,
            Some(Subject::Stream(kind, index)) => self
                .shown
                .stream(kind, index)
                .is_some_and(|stream| stream.has_volume && stream.volume_writable),
            _ => false,
        };
        for (action, label, key, shifted) in [
            (
                10_000u32,
                crate::service_locale::text("Lower focused volume"),
                Key::Left,
                false,
            ),
            (
                10_001,
                crate::service_locale::text("Raise focused volume"),
                Key::Right,
                false,
            ),
            (
                10_002,
                crate::service_locale::text("Lower focused volume by a larger step"),
                Key::Left,
                true,
            ),
            (
                10_003,
                crate::service_locale::text("Raise focused volume by a larger step"),
                Key::Right,
                true,
            ),
        ] {
            let mut shortcut = Shortcut::named(key);
            shortcut.shift = shifted;
            table.commands.push(
                Entry::new(
                    action,
                    label,
                    if action.is_multiple_of(2) {
                        Common::Minus
                    } else {
                        Common::Plus
                    },
                )
                .enabled(enabled)
                .shortcut(shortcut),
            );
        }
        for (action, key) in [(10_000, Key::Minus), (10_001, Key::Plus)] {
            if let Some(entry) = table
                .commands
                .iter_mut()
                .find(|entry| entry.action == action)
            {
                entry
                    .shortcuts
                    .extend([Shortcut::named(key), Shortcut::named(key).shift()]);
            }
        }
        table.commands.push(
            Entry::new(
                10_004,
                crate::service_locale::text("Dismiss sound message"),
                Common::Close,
            )
            .enabled(self.notice.is_some() || !self.hardware_failures.is_empty())
            .shortcut(Shortcut::named(Key::Escape))
            .shortcut(Shortcut::named(Key::Escape).shift()),
        );
        table
    }
    pub fn run_table_command(&mut self, action: u32) -> bool {
        if action == 10_004 {
            return self.dismiss();
        }
        if (10_000..=10_003).contains(&action) {
            if !self
                .command_table()
                .get(action)
                .is_some_and(|entry| entry.enabled)
            {
                return false;
            }
            let step = if action >= 10_002 {
                theme::role_coarse_step_percent()
            } else {
                theme::role_step_percent()
            };
            self.nudge_focus(if action.is_multiple_of(2) {
                -step
            } else {
                step
            });
            self.dirty = true;
            return true;
        }
        let Some((target, c)) = self
            .command_entries()
            .get(action as usize)
            .cloned()
            .filter(|(_, c)| c.enabled)
        else {
            return false;
        };
        let _ = c;
        self.act(&target);
        true
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn sound_test_completion_cannot_revive_a_stopped_or_replaced_test() {
        use seeddesk_sound::diagnostics::{Signal, Update as TestUpdate};
        let mut app = window();
        app.start_microphone_test(0);
        let first = app.test_state().unwrap().token;
        assert_eq!(app.test_state().unwrap().position, None);
        assert!(!app.test_state().unwrap().failed);
        app.start_speaker_test(0, 1);
        let second = app.test_state().unwrap().token;
        assert_eq!(app.test_state().unwrap().position, Some(1));
        assert!(!app.test_state().unwrap().failed);
        assert_ne!(first, second);
        app.sound_test_update(
            first,
            TestUpdate::Signal(Signal {
                peak: 1.0,
                ..Signal::default()
            }),
        );
        assert!(app.test_state().unwrap().signal.is_none());
        app.sound_test_update(second, TestUpdate::Finished);
        assert!(!app.test_state().unwrap().active);
        assert!(!app.test_state().unwrap().failed);
        app.sound_test_update(second, TestUpdate::Signal(Signal::default()));
        assert!(app.test_state().unwrap().signal.is_none());
        app.stop_sound_test();
        app.sound_test_update(second, TestUpdate::Finished);
        assert!(app.test_state().is_none());
        app.start_speaker_test(0, 2);
        let failed = app.test_state().unwrap().token;
        app.sound_test_update(
            failed,
            TestUpdate::Failed("The output disconnected.".into()),
        );
        assert!(!app.test_state().unwrap().active);
        assert!(app.test_state().unwrap().failed);
        assert!(app.test_state().unwrap().signal.is_none());
        app.key(Press::Escape, false);
        assert!(app.notice.is_none());
        assert!(
            app.test_state().unwrap().failed,
            "dismissing the notice retains the result"
        );
        assert_eq!(app.test_state().unwrap().position, Some(2));
        app.sound_test_update(failed, TestUpdate::Finished);
        assert!(
            app.test_state().unwrap().failed,
            "late completion cannot replace a failure"
        );
        app.start_microphone_test(0);
        assert!(!app.test_state().unwrap().failed);
        assert_eq!(app.test_state().unwrap().position, None);
        describe_gone(&mut app);
        assert!(app.test_state().is_none());
        assert!(matches!(
            app.test_outbox.unwrap().operation,
            super::TestOperation::Stop
        ));
    }

    #[test]
    fn a_replaced_sound_server_revokes_held_rows_and_queued_numeric_commands() {
        for held_press in [false, true] {
            let mut app = window();
            let target = mute_out(0);
            let (x, y) = middle(&mut app, &target);
            app.pointer_moved(x, y);
            if held_press {
                app.pressed(x, y);
            }
            let before = app.shown.outputs[0].clone();
            describe_gone(&mut app);
            app.act(&target);
            assert!(sent(&mut app).is_empty());
            describe_with(&mut app, |replacement| {
                replacement.instance = 2;
                replacement.outputs[0].name = "another-device".into();
                replacement.outputs[0].muted = true;
            });
            assert_eq!(
                app.shown.outputs[0], before,
                "old geometry and values stay together"
            );
            if held_press {
                app.released(x, y);
            }
            app.act(&target); // a fresh click while the pointer still protects old rows
            assert!(sent(&mut app).is_empty());
            app.pointer_left();
            assert_eq!(app.shown.instance, 2);
            app.act(&target);
            assert_eq!(app.outbox.len(), 1);
            assert_eq!(app.outbox[0].instance, 2);
        }
    }

    #[test]
    fn theme_sound_switches_appear_only_under_a_theme_with_them() {
        use seeddesk_ui::appearance::{self, service::Operation, theme::ThemeName, Snapshot};
        let _guard = AppearanceGuard::reset_to_default();
        let mut app = App::new(Text::new().unwrap());
        let layout = app.layout();
        assert!(layout.area_of(&Target::EventSounds).is_some());
        assert!(
            layout.area_of(&Target::BackgroundSounds).is_none(),
            "Original has no bed"
        );
        assert!(layout.area_of(&Target::TypingSounds).is_none());
        let mut snapshot = Snapshot::default();
        snapshot.preferences.theme = ThemeName::new("paper").unwrap();
        appearance::adopt(snapshot.clone());
        for protected in [false, true] {
            let _trusted = protected.then(appearance::TrustedSurface::enter);
            for (target, chosen) in [
                (Target::BackgroundSounds, (true, false)),
                (Target::TypingSounds, (false, true)),
            ] {
                let mut app = App::new(Text::new().unwrap());
                let layout = app.layout();
                let switch = layout.area_of(&target).expect("Paper offers both switches");
                let events = layout.area_of(&Target::EventSounds).unwrap();
                assert_eq!((switch.y, switch.height), (events.y, events.height));
                assert!(switch.intersect(events).is_empty());
                app.act(&target);
                let Operation::Apply { preferences, .. } =
                    app.appearance_outbox.take().unwrap().operation
                else {
                    panic!()
                };
                assert_eq!(
                    (preferences.ambient_sounds, preferences.typing_sounds),
                    chosen
                );
                assert_eq!(preferences.theme, snapshot.preferences.theme);
                assert!(preferences.event_sounds);
            }
        }
        // Event sounds off silences both, and their switches say so.
        snapshot.preferences.event_sounds = false;
        snapshot.preferences.ambient_sounds = true;
        appearance::adopt(snapshot);
        let mut app = App::new(Text::new().unwrap());
        let layout = app.layout();
        let disabled = layout
            .chrome
            .iter()
            .filter_map(|placed| match &placed.piece {
                Piece::Button {
                    target: Target::BackgroundSounds | Target::TypingSounds,
                    enabled,
                    ..
                } => Some(*enabled),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(disabled, [false, false]);
        assert!(!appearance::ambient_sounds());
    }

    #[test]
    fn event_sounds_switch_waits_for_save_and_preserves_failed_choices() {
        use seeddesk_ui::appearance::{
            self,
            service::{Operation, Reply},
            Snapshot,
        };
        let _guard = AppearanceGuard::reset_to_default();
        let mut app = App::new(Text::new().unwrap());
        app.act(&Target::EventSounds);
        assert!(app.event_sounds_busy);
        assert!(appearance::event_sounds());
        let request = app.appearance_outbox.take().unwrap();
        let Operation::Apply {
            expected,
            preferences,
        } = request.operation
        else {
            panic!()
        };
        assert_eq!(expected, 0);
        assert!(!preferences.event_sounds);
        app.act(&Target::EventSounds);
        assert!(app.appearance_outbox.is_none());
        app.event_sounds_reply(Ok(Reply::Unavailable {
            reason: "The choices changed. Try again.".into(),
        }));
        assert!(appearance::event_sounds());
        assert!(!app.event_sounds_busy);
        assert!(app.notice.as_deref().unwrap().contains("changed"));
        app.act(&Target::EventSounds);
        app.appearance_outbox.take();
        app.event_sounds_reply(Ok(Reply::Saved {
            snapshot: Snapshot {
                revision: 1,
                preferences,
                ..Snapshot::default()
            },
        }));
        assert!(!appearance::event_sounds());
        assert_eq!(
            app.notice.as_deref(),
            None,
            "the earlier failure no longer holds"
        );
        let area = app.layout().area_of(&Target::EventSounds).unwrap();
        assert!(!area.is_empty());
    }

    #[test]
    fn a_saved_switch_leaves_what_was_said_of_another() {
        use seeddesk_ui::appearance::{service::Reply, theme::ThemeName, Snapshot};
        let mut snapshot = Snapshot::default();
        snapshot.preferences.theme = ThemeName::new("paper").unwrap();
        let _guard = AppearanceGuard::adopt(snapshot.clone());
        let saved = || {
            Ok(Reply::Saved {
                snapshot: snapshot.clone(),
            })
        };
        let mut app = App::new(Text::new().unwrap());
        let press = |app: &mut App, letter| {
            app.key(Press::Letter(letter), false);
            assert!(app.appearance_outbox.take().is_some(), "{letter} saves");
        };
        press(&mut app, 'e');
        app.event_sounds_reply(Ok(Reply::Unavailable {
            reason: "The choices changed. Try again.".into(),
        }));
        let refused = app.notice.clone();
        assert!(refused.is_some());
        press(&mut app, 't');
        reply_pending(&mut app, 1);
        assert_eq!(app.notice, refused);
        app.event_sounds_reply(saved());
        assert_eq!(app.notice, refused, "nothing was saved of the other");
        press(&mut app, 'e');
        app.event_sounds_reply(saved());
        assert_eq!(app.notice, None, "its own save makes it good");
    }

    #[test]
    fn a_save_still_going_on_leaves_a_device_failure_shown() {
        let mut app = window_with_microphone();
        press_without_leaving(&mut app, &switch(true));
        let outcome = failed(&app, 1, auto_level(true), "Broken pipe");
        app.hardware_outcome(outcome);
        let said = notice(&mut app);
        assert!(said.is_some());
        reply_pending(&mut app, 1);
        assert!(app.event_sounds_busy);
        assert_eq!(notice(&mut app), said);
        assert!(app.layout().area_of(&Target::HardwareRetry).is_some());
    }

    #[test]
    fn topology_refresh_cannot_move_a_held_control_to_another_device() {
        let mut app = window();
        let target = mute_out(0);
        let (x, y) = middle(&mut app, &target);
        app.pointer_moved(x, y);
        let before = app.layout().clone();
        app.pressed(x, y);
        describe_with(&mut app, |changed| {
            changed.outputs.retain(|device| device.index != 0);
        });
        assert_eq!(
            placed_targets(&mut app),
            placed_targets_of(&before),
            "the held panels keep every control where it was"
        );
        assert_eq!(
            app.layout().area_of(&target),
            None,
            "but the gone output's controls offer nothing"
        );
        app.released(x, y);
        assert!(
            sent(&mut app).is_empty(),
            "nothing is sent for a gone output"
        );
        assert!(app.shown.device(DeviceKind::Output, 0).is_some());
        app.pointer_left();
        assert!(app.shown.device(DeviceKind::Output, 0).is_none());
    }

    fn placed_targets_of(layout: &crate::pages::sound::layout::Layout) -> Vec<(Target, Rect)> {
        layout
            .entries
            .iter()
            .flat_map(|entry| &entry.pieces)
            .filter_map(|placed| match &placed.piece {
                Piece::Button { target, .. }
                | Piece::Chip { target, .. }
                | Piece::Slider { target, .. }
                | Piece::Swatch { target, .. } => Some((target.clone(), placed.area)),
                _ => None,
            })
            .collect()
    }

    fn placed_targets(app: &mut App) -> Vec<(Target, Rect)> {
        placed_targets_of(app.layout())
    }

    #[test]
    fn a_number_reused_for_another_device_cannot_reach_it_through_a_held_control() {
        let mut app = window();
        let mute = mute_out(0);
        let volume = vol_out(0);
        let other = mute_out(1);
        let (x, y) = middle(&mut app, &mute);
        app.pointer_moved(x, y);
        let before = placed_targets(&mut app);
        let shown_before = app.shown.outputs[0].clone();
        // The server dropped the speakers and gave their number to a headset
        // it describes muted and at another level.
        let mut reused = machine();
        reused.outputs[0].name = "usb-headset".into();
        reused.outputs[0].muted = true;
        reused.outputs[0].volume = vec![1_000, 1_000];
        app.describes(Update::Described(Box::new(reused.clone())));
        assert_eq!(placed_targets(&mut app), before, "nothing moved");
        assert_eq!(
            app.shown.outputs[0], shown_before,
            "the headset's state is not shown as the speakers'"
        );
        for gone in [&mute, &volume] {
            assert_eq!(app.layout().area_of(gone), None, "{gone:?} is withdrawn");
        }
        assert!(
            app.layout().area_of(&other).is_some(),
            "the HDMI output is untouched"
        );
        // Every way in reaches the same refusal: a click, a slider, the keys
        // and the shared commands.
        app.act(&mute);
        app.set_slider(&volume, 10);
        app.focus = Some(Subject::Device(DeviceKind::Output, 0));
        app.key(Press::Letter('m'), false);
        app.key(Press::Right, false);
        assert!(app.outbox.is_empty(), "nothing reaches the headset");
        app.act(&other);
        let order = app.outbox.pop().expect("the HDMI output still answers");
        assert_eq!(order.instance, 1);
        assert!(order.still_named_in(&reused));
        assert_eq!(
            order.resources[0].identity,
            crate::pages::sound::host::Identity::Named("alsa_output.hdmi-stereo".into())
        );
        // The speakers come back under the same number: the same resource
        // again, so its held control is offered again in place.
        app.describes(Update::Described(Box::new(machine())));
        assert_eq!(placed_targets(&mut app), before);
        assert!(app.layout().area_of(&mute).is_some());
        app.act(&mute);
        let order = app.outbox.pop().expect("the speakers answer again");
        assert_eq!(
            order.resources[0].identity,
            crate::pages::sound::host::Identity::Named("alsa_output.analog-stereo".into())
        );
        app.outbox.clear();
        app.describes(Update::Described(Box::new(reused)));
        app.pointer_left();
        assert_eq!(app.shown.outputs[0].name, "usb-headset");
        app.act(&mute);
        assert_eq!(
            sent(&mut app),
            vec![Command::DeviceMute {
                kind: DeviceKind::Output,
                index: 0,
                muted: false
            }],
            "the headset's own panel acts on the headset"
        );
    }

    #[test]
    fn a_restarted_server_reusing_a_number_cannot_inherit_a_held_drag_or_stream_control() {
        let mut app = window();
        app.act(&Target::Show(Tab::Playback));
        let stream = Target::Volume(Subject::Stream(StreamKind::Playback, 7));
        let (x, y) = middle(&mut app, &stream);
        app.pressed(x, y);
        sent(&mut app);
        assert!(app.dragging.is_some());
        describe_gone(&mut app);
        describe_with(&mut app, |restarted| {
            restarted.instance = 2;
            restarted.playback[0].client = 99;
            restarted.playback[0].muted = true;
        });
        app.pointer_moved(x + 40.0, y);
        app.set_slider(&stream, 5);
        app.released(x + 40.0, y);
        assert!(
            sent(&mut app).is_empty(),
            "nothing reaches the new program 7"
        );
        assert!(!app.shown.playback[0].muted);
        app.pointer_left();
        assert_eq!(app.shown.instance, 2);
        assert!(app.diagnostic_device(DeviceKind::Output, 0).is_some());
    }
    fn failed(app: &App, sequence: u64, request: Request, reason: &str) -> Outcome {
        Outcome {
            sequence,
            key: app.shown_hardware[0].offered.key.clone(),
            request,
            failure: Some(crate::service_locale::with_detail(
                "The device did not take the change.",
                reason,
            )),
        }
    }
    fn carried_out(app: &App, sequence: u64, request: Request) -> Outcome {
        Outcome {
            failure: None,
            ..failed(app, sequence, request, "")
        }
    }
    fn healthy(app: &App, applied: u64) -> Report {
        report(app.hardware.clone(), applied)
    }

    fn notice(app: &mut App) -> Option<String> {
        app.layout()
            .notice
            .as_ref()
            .map(|notice| notice.line().message.text.clone())
    }

    #[test]
    fn a_failed_device_change_outlives_a_healthy_statement_until_its_retry_succeeds() {
        let mut app = window_with_microphone();
        press_without_leaving(&mut app, &switch(true));
        assert_eq!(asked_of_devices(&mut app), [auto_level(true)]);
        assert_eq!(
            shown(&app, "self-adjust"),
            Value::Boolean(true),
            "shown at once"
        );
        let before = interaction_map(&mut app);
        // The pointer rests on the panel, holding its snapshots; the outcome
        // is not held with them.
        let outcome = failed(&app, 1, auto_level(true), "Broken pipe");
        app.hardware_outcome(outcome);
        let said = "The device setting could not be changed. \
                    The device did not take the change. Broken pipe";
        assert_eq!(notice(&mut app).as_deref(), Some(said));
        assert_eq!(
            shown(&app, "self-adjust"),
            Value::Boolean(false),
            "an unapplied change is not shown as made"
        );
        assert!(app.layout().area_of(&Target::HardwareRetry).is_some());
        for _ in 0..2 {
            app.hardware_report(healthy(&app, 1));
            assert_eq!(notice(&mut app).as_deref(), Some(said));
            assert!(app.layout().area_of(&Target::HardwareRetry).is_some());
        }
        assert_eq!(interaction_map(&mut app), before, "no held control moved");
        // A newer refusal stands over it; dismissing that refusal shows the
        // failed change again, rather than dismissing both.
        app.describes(Update::Refused("The volume could not be changed.".into()));
        assert_eq!(
            notice(&mut app).as_deref(),
            Some("The volume could not be changed.")
        );
        assert_eq!(app.layout().area_of(&Target::HardwareRetry), None);
        app.key(Press::Escape, false);
        app.pointer_left();
        assert_eq!(notice(&mut app).as_deref(), Some(said));
        click(&mut app, &Target::HardwareRetry);
        let retried = std::mem::take(&mut app.hardware_outbox);
        assert_eq!(retried.len(), 1);
        assert_eq!(retried[0].request, auto_level(true));
        assert_eq!(retried[0].key, app.shown_hardware[0].offered.key);
        assert_eq!(
            notice(&mut app).as_deref(),
            Some(said),
            "kept until the retry's own outcome"
        );
        app.hardware_outcome(carried_out(&app, retried[0].sequence, auto_level(true)));
        assert_eq!(notice(&mut app), None, "the later success clears it");
        assert_eq!(app.layout().area_of(&Target::HardwareRetry), None);
    }

    #[test]
    fn an_old_device_failure_never_replaces_a_newer_choice_for_that_setting() {
        let mut app = window_with_microphone();
        let level = gain();
        app.set_slider(&level, 12);
        app.set_slider(&level, 15);
        app.act(&switch(true));
        assert_eq!(asked_of_devices(&mut app).len(), 3);
        // The driver kept only the last gain; an earlier receipt arriving
        // late says nothing about what the person wants now.
        app.hardware_outcome(failed(&app, 1, decibels(1_200), "late"));
        assert_eq!(notice(&mut app), None);
        assert_eq!(shown(&app, "gain"), Value::Integer(1_500));
        app.hardware_outcome(failed(&app, 2, decibels(1_500), "gone"));
        app.hardware_outcome(failed(&app, 3, auto_level(true), "gone"));
        app.hardware_outcome(failed(&app, 1, decibels(1_200), "late"));
        app.hardware_report(healthy(&app, 3));
        assert_eq!(app.hardware_failures.len(), 2, "one per setting, both kept");
        click(&mut app, &Target::HardwareRetry);
        assert_eq!(
            asked_of_devices(&mut app),
            [decibels(1_500), auto_level(true)],
            "each setting's newest failed request, exactly"
        );
        // A new choice for one setting replaces its failure; the other stays.
        app.set_slider(&level, 20);
        assert_eq!(app.hardware_failures.len(), 1);
        app.key(Press::Escape, false);
        assert!(app.hardware_failures.is_empty(), "dismissed");
        assert_eq!(notice(&mut app), None);
    }

    #[test]
    fn a_device_failure_goes_with_its_connection_and_retries_no_replacement() {
        let mut app = window_with_microphone();
        app.act(&switch(true));
        asked_of_devices(&mut app);
        app.hardware_outcome(failed(&app, 1, auto_level(true), "gone"));
        assert!(notice(&mut app).is_some());
        // The driver ended and started again: the same device, offered by a
        // new connection, under the same number.
        let mut replacement = microphone();
        replacement.key.connection += 1;
        app.hardware_report(report_from(
            replacement.key.connection,
            vec![replacement],
            1,
        ));
        assert!(
            !app.hardware_retry_offered(),
            "a device offered by another connection has no retry authority"
        );
        assert!(
            notice(&mut app).is_some(),
            "the original failure stays disclosed"
        );
        click(&mut app, &Target::Show(Tab::Inputs));
        assert!(asked_of_devices(&mut app).is_empty());
    }

    #[test]
    fn a_change_asked_of_a_held_row_reaches_only_the_connection_still_offering_it() {
        let mut app = window_with_microphone();
        press_without_leaving(&mut app, &switch(true));
        let original = app.hardware_outbox.pop().unwrap();
        app.hardware_outcome(failed(&app, original.sequence, original.request, "gone"));
        let mut reopened = microphone();
        reopened.key.connection += 1;
        app.hardware_report(report_from(reopened.key.connection, vec![reopened], 1));
        assert!(notice(&mut app).is_some());
        assert!(
            !app.hardware_retry_offered(),
            "the held row is the old connection's"
        );
        app.ask_hardware(MICROPHONE_NUMBER, auto_level(true));
        assert!(app.hardware_outbox.is_empty());
        app.pointer_left();
        app.retry_hardware();
        assert!(
            app.hardware_outbox.is_empty(),
            "a new connection is a new device, never the one that refused"
        );
        app.ask_hardware(MICROPHONE_NUMBER, auto_level(true));
        assert_eq!(
            app.hardware_outbox.pop().map(|order| order.key.connection),
            Some(MICROPHONE_CONNECTION + 1),
            "a fresh change goes to the connection offering the device now"
        );
        assert!(
            notice(&mut app).is_some(),
            "and never erases the earlier failure"
        );
    }

    #[test]
    fn device_pending_values_and_held_controls_do_not_move_to_a_replacement() {
        let mut app = window_with_microphone();
        let (x, y) = middle(&mut app, &switch(true));
        app.pressed(x, y);
        app.released(x, y);
        app.hardware_outbox.clear();
        let mut replacement = microphone();
        replacement.key.connection += 1;
        app.hardware_report(report_from(
            replacement.key.connection,
            vec![replacement],
            0,
        ));
        assert!(app.hardware_pending.is_empty());
        assert_eq!(shown(&app, "self-adjust"), Value::Boolean(false));
        assert!(
            app.layout().target_at(x, y).is_none(),
            "the old switch is unavailable in place"
        );
        app.released(x, y);
        app.ask_hardware(MICROPHONE_NUMBER, auto_level(true));
        assert!(app.hardware_outbox.is_empty());
    }

    use super::{App, Change, Press};
    use crate::pages::sound::fixture::{
        desk_microphone, machine, machine_with_microphone, MICROPHONE_CONNECTION, MICROPHONE_NUMBER,
    };
    use crate::pages::sound::hardware::{Offered, Outcome, Report, Request};
    use crate::pages::sound::host::{Order, Update, World};
    use crate::pages::sound::layout::{Channel, Piece, Subject, Tab, Target};
    use crate::pages::sound::theme;
    use seeddesk_app_drawing::geom::Rect;
    use seeddesk_app_drawing::text::Text;
    use seeddesk_app_services::device_controls::{Rgb, Value};
    use seeddesk_app_widgets::scroll_view::Wheel;
    use seeddesk_app_widgets::status_line::Words;
    use seeddesk_settings_ui::test_support::{rect_centre, AppearanceGuard};
    use seeddesk_sound::protocol::{peak, percent_of, RunState};
    use seeddesk_sound::wire::NORMAL_VOLUME;
    use seeddesk_sound::{Command, DeviceKind, StreamKind};

    fn mute_out(index: u32) -> Target {
        Target::Mute(Subject::Device(DeviceKind::Output, index))
    }

    fn vol_out(index: u32) -> Target {
        Target::Volume(Subject::Device(DeviceKind::Output, index))
    }

    fn describe_with(app: &mut App, change: impl FnOnce(&mut World)) {
        let mut world = machine();
        change(&mut world);
        app.describes(Update::Described(Box::new(world)));
    }

    fn describe_gone(app: &mut App) {
        app.describes(Update::Gone(crate::service_locale::deferred(
            "There is no sound server answering.",
            &[],
        )));
    }

    fn report_stated(app: &mut App, applied: u64, change: impl FnOnce(&mut Offered)) {
        let offered = stated(app, change);
        app.hardware_report(report(vec![offered], applied));
    }

    fn reply_pending(app: &mut App, job: u64) {
        app.event_sounds_reply(Ok(seeddesk_ui::appearance::service::Reply::Pending { job }));
    }

    fn reply_saved(app: &mut App) {
        app.event_sounds_reply(Ok(seeddesk_ui::appearance::service::Reply::Saved {
            snapshot: Default::default(),
        }));
    }

    fn window() -> App {
        let mut app = App::new(Text::new().expect("the compiled-in font"));
        app.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        app.describes(Update::Described(Box::new(machine())));
        app.outbox.clear();
        app
    }

    fn sent(app: &mut App) -> Vec<Command> {
        std::mem::take(&mut app.outbox)
            .into_iter()
            .map(|order| order.command)
            .collect()
    }

    /// The fixture's microphone with its gain the person's to set, so every
    /// control is offered.
    fn microphone() -> Offered {
        let mut offered = desk_microphone();
        for control in offered
            .device
            .groups
            .iter_mut()
            .flat_map(|group| &mut group.controls)
        {
            match control.id.as_str() {
                "gain" => control.enabled = true,
                "self-adjust" => control.value = Value::Boolean(false),
                _ => {}
            }
        }
        offered
    }

    fn report_from(connection: u64, devices: Vec<Offered>, applied: u64) -> Report {
        Report {
            devices,
            applied: [(connection, applied)].into_iter().collect(),
        }
    }

    fn report(devices: Vec<Offered>, applied: u64) -> Report {
        report_from(MICROPHONE_CONNECTION, devices, applied)
    }

    #[track_caller]
    fn window_with_device(offered: Offered) -> App {
        let mut app = App::new(Text::new().expect("the compiled-in font"));
        app.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        app.describes(Update::Described(Box::new(machine_with_microphone())));
        app.hardware_report(report(vec![offered], 0));
        app.key(Press::Letter('4'), false);
        app.outbox.clear();
        app
    }

    fn window_with_microphone() -> App {
        window_with_device(microphone())
    }

    /// The same window with the fixture microphone as its driver first states
    /// it: `self-adjust` on and `gain` locked.
    fn window_with_locked_microphone() -> App {
        window_with_device(desk_microphone())
    }

    fn switch(on: bool) -> Target {
        Target::HardwareSet(
            MICROPHONE_NUMBER,
            "self-adjust".to_owned(),
            Value::Boolean(on),
        )
    }

    fn gain() -> Target {
        Target::HardwareLevel(MICROPHONE_NUMBER, "gain".to_owned())
    }

    fn auto_level(on: bool) -> Request {
        Request {
            control: "self-adjust".to_owned(),
            value: Value::Boolean(on),
        }
    }

    fn decibels(hundredths: i64) -> Request {
        Request {
            control: "gain".to_owned(),
            value: Value::Integer(hundredths),
        }
    }

    fn stated(app: &App, change: impl FnOnce(&mut Offered)) -> Offered {
        let mut offered = app.hardware[0].clone();
        change(&mut offered);
        offered
    }

    fn set_value(offered: &mut Offered, id: &str, value: Value) {
        for control in offered
            .device
            .groups
            .iter_mut()
            .flat_map(|group| &mut group.controls)
            .filter(|control| control.id == id)
        {
            control.value = value.clone();
        }
    }

    fn set_enabled(offered: &mut Offered, id: &str, enabled: bool) {
        for control in offered
            .device
            .groups
            .iter_mut()
            .flat_map(|group| &mut group.controls)
            .filter(|control| control.id == id)
        {
            control.enabled = enabled;
        }
    }

    fn asked_of_devices(app: &mut App) -> Vec<Request> {
        std::mem::take(&mut app.hardware_outbox)
            .into_iter()
            .map(|order| order.request)
            .collect()
    }
    fn shown(app: &App, control: &str) -> Value {
        app.hardware_offered(MICROPHONE_NUMBER)
            .and_then(|offered| offered.value(control))
            .cloned()
            .expect("a microphone control")
    }

    #[track_caller]
    fn middle(app: &mut App, target: &Target) -> (f64, f64) {
        rect_centre(app.layout().area_of(target).expect("a placed control"))
    }

    fn interaction_map(app: &mut App) -> Vec<(Target, seeddesk_app_drawing::geom::Rect)> {
        app.layout()
            .entries
            .iter()
            .flat_map(|e| &e.pieces)
            .filter_map(|p| p.piece.target().map(|t| (t.clone(), p.area)))
            .collect()
    }
    #[test]
    fn held_sound_values_reconcile_acknowledgments_without_moving_targets() {
        let mut app = window();
        let target = mute_out(0);
        let (x, y) = middle(&mut app, &target);
        let before = interaction_map(&mut app);
        app.pressed(x, y);
        app.released(x, y);
        assert_eq!(app.pending.len(), 1);
        assert!(app.shown.outputs[0].muted);
        let mut actual = machine();
        actual.applied = 0;
        app.describes(Update::Described(Box::new(actual.clone())));
        assert!(app.shown.outputs[0].muted);
        assert_eq!(app.pending.len(), 1);
        app.describes(Update::Refused("Mute was refused".into()));
        assert_eq!(app.pending.len(), 1);
        actual.applied = 1;
        app.describes(Update::Described(Box::new(actual)));
        assert!(app.pending.is_empty());
        assert!(!app.shown.outputs[0].muted);
        assert_eq!(interaction_map(&mut app), before);
        assert!(app.layout().notice.is_some());
        app.ask(
            Change::DeviceVolume(DeviceKind::Output, 0, vec![40_000, 40_000]),
            Command::DeviceVolume {
                kind: DeviceKind::Output,
                index: 0,
                channels: vec![40_000, 40_000],
            },
        );
        app.ask(
            Change::DeviceVolume(DeviceKind::Output, 0, vec![50_000, 50_000]),
            Command::DeviceVolume {
                kind: DeviceKind::Output,
                index: 0,
                channels: vec![50_000, 50_000],
            },
        );
        let mut actual = machine();
        actual.applied = 2;
        actual.outputs[0].volume = vec![12_000, 12_000];
        app.describes(Update::Described(Box::new(actual.clone())));
        assert_eq!(app.pending.len(), 1);
        assert_eq!(app.shown.outputs[0].volume, [50_000, 50_000]);
        actual.applied = 3;
        app.describes(Update::Described(Box::new(actual)));
        assert!(app.pending.is_empty());
        assert_eq!(app.shown.outputs[0].volume, [12_000, 12_000]);
        assert_eq!(interaction_map(&mut app), before);
    }
    #[test]
    fn a_second_held_toggle_sends_the_setter_it_captured_before_readback() {
        for switch in [false, true] {
            let mut app = window();
            let target = if switch {
                Target::Switch(DeviceKind::Output, 0)
            } else {
                mute_out(0)
            };
            let (x, y) = middle(&mut app, &target);
            app.pressed(x, y);
            app.released(x, y);
            sent(&mut app);
            app.pressed(x, y);
            let mut actual = machine();
            actual.applied = 1;
            app.describes(Update::Described(Box::new(actual)));
            app.released(x, y);
            let command = sent(&mut app).remove(0);
            assert_eq!(
                command,
                if switch {
                    Command::Suspend {
                        kind: DeviceKind::Output,
                        index: 0,
                        suspended: false,
                    }
                } else {
                    Command::DeviceMute {
                        kind: DeviceKind::Output,
                        index: 0,
                        muted: false,
                    }
                }
            );
        }
    }
    #[test]
    fn stream_and_microphone_values_project_into_their_held_controls() {
        let mut app = window();
        app.act(&Target::Show(Tab::Playback));
        let index = app.shown.playback[0].index;
        let target = Target::Mute(Subject::Stream(StreamKind::Playback, index));
        let (x, y) = middle(&mut app, &target);
        app.pressed(x, y);
        app.released(x, y);
        let before = interaction_map(&mut app);
        let mut actual = machine();
        actual.applied = 1;
        actual.playback[0].volume = vec![12_000, 13_000];
        actual.playback[0].muted = false;
        actual.playback[0].device = 1;
        app.describes(Update::Described(Box::new(actual)));
        assert!(app.pending.is_empty());
        assert!(!app.shown.playback[0].muted);
        assert_eq!(app.shown.playback[0].volume, [12_000, 13_000]);
        assert_eq!(app.shown.playback[0].device, 1);
        assert_eq!(interaction_map(&mut app), before);
        let mut app = window_with_microphone();
        let target = switch(true);
        let (x, y) = middle(&mut app, &target);
        app.pressed(x, y);
        app.released(x, y);
        asked_of_devices(&mut app);
        app.pressed(x, y);
        let before = interaction_map(&mut app);
        let offered = stated(&app, |offered| {
            set_value(offered, "self-adjust", Value::Boolean(true));
            set_value(offered, "gain", Value::Integer(1_200));
            set_value(offered, "ring", Value::Choice("off".to_owned()));
            set_enabled(offered, "gain", false);
        });
        app.hardware_report(report(vec![offered.clone()], 1));
        assert!(app.hardware_pending.is_empty());
        assert_eq!(shown(&app, "self-adjust"), Value::Boolean(true));
        assert_eq!(shown(&app, "gain"), Value::Integer(1_200));
        assert_eq!(shown(&app, "ring"), Value::Choice("off".to_owned()));
        assert_eq!(interaction_map(&mut app), before);
        assert!(
            app.layout().area_of(&gain()).is_some(),
            "the held panel keeps offering what it offered"
        );
        app.released(x, y);
        assert_eq!(asked_of_devices(&mut app), [auto_level(true)]);
        app.dirty = false;
        app.hardware_report(report(vec![offered], 1));
        assert!(!app.dirty, "unchanged projected reports need no frame");
        app.pointer_left();
        assert!(
            app.layout().area_of(&gain()).is_none(),
            "a gain the device now sets itself is no longer offered"
        );
        assert!(app
            .layout()
            .area_of(&Target::HardwareChannel(
                MICROPHONE_NUMBER,
                "colour".to_owned(),
                Channel::Red
            ))
            .is_some());
    }
    #[test]
    fn an_acknowledged_drag_keeps_its_thumb_until_release_then_shows_the_actual_level() {
        for microphone in [false, true] {
            let mut app = if microphone {
                window_with_microphone()
            } else {
                window()
            };
            let target = if microphone { gain() } else { vol_out(0) };
            let (x, y) = middle(&mut app, &target);
            app.pressed(x, y);
            app.slide_to(&target, 32.0);
            let held = app.slider_value(&target);
            let area = app.layout().area_of(&target);
            assert!(app.dragging.is_some());
            if microphone {
                let hardware_asked = app.hardware_asked;
                report_stated(&mut app, hardware_asked, |offered| {
                    set_value(offered, "gain", Value::Integer(900));
                });
                assert!(app.hardware_pending.is_empty());
            } else {
                let asked = app.asked;
                describe_with(&mut app, |world| {
                    world.applied = asked;
                    world.outputs[0].volume = vec![5_000, 5_000];
                });
                assert!(app.pending.is_empty());
            }
            assert_eq!(app.slider_value(&target), held);
            assert_eq!(app.layout().area_of(&target), area);
            app.released(x, y);
            assert_ne!(app.slider_value(&target), held);
            if microphone {
                assert_eq!(shown(&app, "gain"), Value::Integer(900));
            } else {
                assert_eq!(app.shown.outputs[0].volume, [5_000, 5_000]);
            }
        }
    }

    #[test]
    fn read_only_recording_volume_ignores_keys_and_published_commands() {
        let mut app = window();
        app.act(&Target::Show(Tab::Recording));
        app.key(Press::Down, false);
        assert_eq!(app.focus, Some(Subject::Stream(StreamKind::Recording, 2)));
        let before = app.shown.streams(StreamKind::Recording)[0].volume.clone();
        for shift in [false, true] {
            for press in [
                Press::Left,
                Press::Right,
                Press::Letter('+'),
                Press::Letter('-'),
            ] {
                app.key(press, shift);
                assert!(app.outbox.is_empty(), "{press:?} sent no order");
                assert_eq!(app.shown.streams(StreamKind::Recording)[0].volume, before);
            }
        }
        for action in 10_000..=10_003 {
            assert!(!app.command_table().get(action).unwrap().enabled);
            assert!(!app.run_table_command(action));
        }
        assert!(app.outbox.is_empty());
        assert_eq!(app.shown.streams(StreamKind::Recording)[0].volume, before);
    }

    #[test]
    fn streams_without_volume_cannot_be_written_even_when_marked_writable() {
        let mut app = window();
        let mut description = machine();
        description.playback[0].has_volume = false;
        description.playback[0].volume.clear();
        app.describes(Update::Described(Box::new(description)));
        app.act(&Target::Show(Tab::Playback));
        app.key(Press::Down, false);
        assert_eq!(app.focus, Some(Subject::Stream(StreamKind::Playback, 7)));
        for press in [
            Press::Left,
            Press::Right,
            Press::Letter('+'),
            Press::Letter('-'),
        ] {
            app.key(press, false);
        }
        app.set_slider(
            &Target::Volume(Subject::Stream(StreamKind::Playback, 7)),
            50,
        );
        for action in 10_000..=10_003 {
            assert!(!app.command_table().get(action).unwrap().enabled);
            assert!(!app.run_table_command(action));
        }
        assert!(app.outbox.is_empty());
        assert!(app.shown.streams(StreamKind::Playback)[0].volume.is_empty());
    }

    #[test]
    fn an_asked_for_section_selects_its_tab_and_reveals_the_device_named() {
        let mut app = window();
        assert_eq!(app.tab, Tab::Outputs);
        app.show_section(&crate::activation::Show {
            section: crate::activation::SECTION_INPUTS.to_owned(),
            device: Some("alsa_input.analog-stereo".to_owned()),
        });
        assert_eq!(app.tab, Tab::Inputs);
        let index = app
            .shown
            .devices(DeviceKind::Input)
            .iter()
            .find(|device| device.name == "alsa_input.analog-stereo")
            .expect("the fixture machine has that input")
            .index;
        assert_eq!(app.focus, Some(Subject::Device(DeviceKind::Input, index)));
        // Nothing was asked of the sound server: this is navigation inside
        // one window.
        assert!(sent(&mut app).is_empty());
    }

    /// Guards against selecting a different device by index if the requested device disappeared
    /// between click and delivery.
    #[test]
    fn a_device_that_is_not_there_selects_nothing_at_all() {
        let mut app = window();
        app.show_section(&crate::activation::Show {
            section: crate::activation::SECTION_INPUTS.to_owned(),
            device: Some("alsa_input.a-microphone-that-was-unplugged".to_owned()),
        });
        assert_eq!(app.tab, Tab::Inputs, "the section still opens");
        assert_eq!(app.focus, None, "and nothing was selected by an index");
    }

    /// A section this window does not offer is a request some other
    /// application answers. It changes nothing here.
    #[test]
    fn a_section_this_window_does_not_offer_changes_nothing() {
        let mut app = window();
        click(&mut app, &Target::Show(Tab::Cards));
        app.focus = Some(Subject::Card(0));
        app.show_section(&crate::activation::Show {
            section: "connections".to_owned(),
            device: None,
        });
        assert_eq!(app.tab, Tab::Cards);
        assert_eq!(app.focus, Some(Subject::Card(0)));
    }

    fn click(app: &mut App, target: &Target) {
        let (x, y) = middle(app, target);
        app.pressed(x, y);
        app.released(x, y);
        app.pointer_left();
    }

    #[test]
    fn a_choice_or_a_colour_pressed_on_a_device_is_asked_for_and_shown_at_once() {
        let mut app = window_with_microphone();
        let off = Target::HardwareSet(
            MICROPHONE_NUMBER,
            "ring".to_owned(),
            Value::Choice("off".to_owned()),
        );
        click(&mut app, &off);
        let lights = Request {
            control: "ring".to_owned(),
            value: Value::Choice("off".to_owned()),
        };
        assert_eq!(asked_of_devices(&mut app), vec![lights]);
        assert_eq!(shown(&app, "ring"), Value::Choice("off".to_owned()));
        assert_eq!(
            app.hardware[0].value("ring"),
            Some(&Value::Choice("steady".to_owned())),
            "without pretending the device has answered"
        );

        let blue = Value::Colour(Rgb::new(0, 80, 255));
        click(
            &mut app,
            &Target::HardwareSet(MICROPHONE_NUMBER, "colour".to_owned(), blue.clone()),
        );
        assert_eq!(
            asked_of_devices(&mut app),
            vec![Request {
                control: "colour".to_owned(),
                value: blue.clone(),
            }]
        );
        assert_eq!(shown(&app, "colour"), blue);
        assert_eq!(
            app.hardware_pending.len(),
            2,
            "two changes not yet stated back"
        );
        assert!(
            sent(&mut app).is_empty(),
            "none of it is the sound server's business"
        );
    }

    #[test]
    fn a_device_change_stops_being_shown_once_a_report_that_includes_it_arrives() {
        let mut app = window_with_microphone();
        click(&mut app, &switch(true));
        assert_eq!(asked_of_devices(&mut app), vec![auto_level(true)]);
        assert_eq!(shown(&app, "self-adjust"), Value::Boolean(true));
        assert_eq!(
            app.hardware_pending.first().map(|(sequence, ..)| *sequence),
            Some(1),
            "numbered one, being the first thing asked of a device"
        );

        // A statement made before the change knows nothing of it.
        app.hardware_report(report(vec![microphone()], 0));
        assert_eq!(
            shown(&app, "self-adjust"),
            Value::Boolean(true),
            "still this window's change"
        );

        // One made after it is the answer, whatever it says.
        app.hardware_report(report(vec![microphone()], 1));
        assert_eq!(
            shown(&app, "self-adjust"),
            Value::Boolean(false),
            "the driver stated it off, so off it is shown"
        );
        assert!(app.hardware_pending.is_empty());
    }

    #[test]
    fn a_number_dragged_across_its_track_is_asked_for_in_its_own_steps() {
        let mut app = window_with_microphone();
        let target = gain();
        let track = app.layout().area_of(&target).expect("a track");
        let y = f64::from(track.centre_y());
        app.pressed(f64::from(track.x), y);
        assert_eq!(shown(&app, "gain"), Value::Integer(0));
        app.pointer_moved(f64::from(track.right()), y);
        app.released(f64::from(track.right()), y);
        assert_eq!(
            shown(&app, "gain"),
            Value::Integer(3_600),
            "the far end of the track is the control's maximum"
        );
        let asked = asked_of_devices(&mut app);
        assert_eq!(asked.first(), Some(&decibels(0)));
        assert_eq!(asked.last(), Some(&decibels(3_600)));

        let monitor = Target::HardwareLevel(MICROPHONE_NUMBER, "monitor".to_owned());
        let (x, y) = middle(&mut app, &monitor);
        app.pressed(x, y);
        app.released(x, y);
        assert!(matches!(
            asked_of_devices(&mut app).first(),
            Some(Request { value: Value::Integer(level), .. }) if (45..=55).contains(level)
        ));

        let green = Target::HardwareChannel(MICROPHONE_NUMBER, "colour".to_owned(), Channel::Green);
        // The input's listening controls make this panel taller than the
        // viewport. Reach its colour sliders through the actual list scroll.
        app.pointer_left();
        app.key(Press::End, false);
        let layout = app.layout();
        let track = layout.area_of(&green).expect("a track");
        assert_eq!(track.intersect(layout.list), track);
        assert_eq!(
            layout.target_at(f64::from(track.x), f64::from(track.centre_y())),
            Some(&green)
        );
        app.pressed(f64::from(track.x), f64::from(track.centre_y()));
        app.released(f64::from(track.x), f64::from(track.centre_y()));
        assert_eq!(
            asked_of_devices(&mut app),
            vec![Request {
                control: "colour".to_owned(),
                value: Value::Colour(Rgb::new(0, 0, 80)),
            }],
            "one channel moved, the other two kept"
        );
    }

    #[test]
    fn the_keys_step_a_device_s_first_number_it_offers() {
        let mut app = window_with_microphone();
        app.key(Press::Down, false);
        app.key(Press::Down, false);
        app.key(Press::Down, false);
        assert_eq!(app.focus, Some(Subject::Hardware(MICROPHONE_NUMBER)));
        app.key(Press::Letter('m'), false);
        app.key(Press::Enter, false);
        assert!(
            asked_of_devices(&mut app).is_empty(),
            "a device's controls have no mute of the window's"
        );
        app.key(Press::Left, false);
        assert_eq!(
            asked_of_devices(&mut app),
            vec![decibels(1_900)],
            "a step is a share of the track, and at least one of its own steps"
        );
        app.key(Press::Right, true);
        assert_eq!(
            asked_of_devices(&mut app),
            vec![decibels(2_200)],
            "Shift moves it further"
        );

        click(&mut app, &switch(true));
        assert_eq!(asked_of_devices(&mut app), vec![auto_level(true)]);
        let asked = app.hardware_asked;
        report_stated(&mut app, asked, |offered| {
            set_value(offered, "self-adjust", Value::Boolean(true));
            set_enabled(offered, "gain", false);
        });
        app.key(Press::Left, false);
        assert_eq!(
            asked_of_devices(&mut app),
            vec![Request {
                control: "monitor".to_owned(),
                value: Value::Integer(98),
            }],
            "a gain the device sets itself is passed over for the next number"
        );
        assert!(
            app.layout().area_of(&gain()).is_none(),
            "and its slider is not offered"
        );
    }

    fn press_without_leaving(app: &mut App, target: &Target) {
        let (x, y) = middle(app, target);
        app.pressed(x, y);
        app.released(x, y);
    }
    #[test]
    fn a_covering_statement_under_a_resting_pointer_keeps_the_offered_controls() {
        let mut app = window_with_microphone();
        app.resize(1100, 3000);
        app.focus = Some(Subject::Hardware(MICROPHONE_NUMBER));
        app.key(Press::Left, false);
        assert!(asked_of_devices(&mut app).contains(&decibels(1_900)));
        app.pointer_moved(400.0, 200.0);
        let asked = app.hardware_asked;
        report_stated(&mut app, asked, |offered| {
            set_value(offered, "gain", Value::Integer(1_900));
        });
        assert!(app.hardware_pending.is_empty());
        assert!(app.stable_hardware.protected());
        assert!(app.layout().area_of(&gain()).is_some());
        app.key(Press::Left, false);
        assert_eq!(asked_of_devices(&mut app), [decibels(1_800)]);
    }

    #[test]
    fn a_confirmed_device_request_enables_unlocked_controls_under_a_resting_pointer() {
        let mut app = window_with_locked_microphone();
        assert_eq!(
            app.layout().area_of(&gain()),
            None,
            "gain starts locked while self-adjust is on"
        );
        let (x, y) = middle(&mut app, &switch(false));
        app.pointer_moved(x, y);
        assert!(app.stable_hardware.protected());
        app.pressed(x, y);
        app.released(x, y);
        let request = app.hardware_asked;
        assert_eq!(asked_of_devices(&mut app), [auto_level(false)]);
        assert_eq!(shown(&app, "self-adjust"), Value::Boolean(false));
        assert_eq!(
            app.layout().area_of(&gain()),
            None,
            "gain stays locked until the driver confirms the change"
        );

        app.hardware_outcome(carried_out(&app, request, auto_level(false)));
        report_stated(&mut app, request, |offered| {
            set_value(offered, "self-adjust", Value::Boolean(false));
            set_value(offered, "gain", Value::Integer(2_400));
            set_enabled(offered, "gain", true);
        });

        assert!(app.hardware_pending.is_empty());
        assert!(app.pointer.is_some() && app.stable_hardware.protected());
        assert_eq!(shown(&app, "gain"), Value::Integer(2_400));
        let track = app
            .layout()
            .area_of(&gain())
            .expect("confirmed request unlocks the gain slider while the pointer stays inside");
        let (tx, ty) = rect_centre(track);
        assert_eq!(app.layout().target_at(tx, ty), Some(&gain()));

        // Operating the newly unlocked slider works without leaving the window.
        let gy = f64::from(track.centre_y());
        app.pointer_moved(f64::from(track.x), gy);
        app.pressed(f64::from(track.x), gy);
        app.released(f64::from(track.x), gy);
        assert_eq!(asked_of_devices(&mut app), [decibels(0)]);
        assert_eq!(shown(&app, "gain"), Value::Integer(0));

        // Turning self-adjust back on locks gain again once confirmed, still
        // without the pointer leaving the window.
        let (on_x, on_y) = middle(&mut app, &switch(true));
        app.pointer_moved(on_x, on_y);
        app.pressed(on_x, on_y);
        app.released(on_x, on_y);
        let lock_request = app.hardware_asked;
        assert_eq!(asked_of_devices(&mut app), [auto_level(true)]);
        app.hardware_outcome(carried_out(&app, lock_request, auto_level(true)));
        report_stated(&mut app, lock_request, |offered| {
            set_value(offered, "self-adjust", Value::Boolean(true));
            set_enabled(offered, "gain", false);
        });
        assert!(app.pointer.is_some() && app.stable_hardware.protected());
        assert_eq!(
            app.layout().area_of(&gain()),
            None,
            "confirmed request locks gain again under a resting pointer"
        );
    }

    #[test]
    fn a_background_device_report_keeps_control_availability_held_under_a_resting_pointer() {
        let mut app = window_with_locked_microphone();
        let (x, y) = middle(&mut app, &switch(false));
        app.pointer_moved(x, y);
        assert!(app.stable_hardware.protected());
        report_stated(&mut app, 0, |offered| {
            set_value(offered, "self-adjust", Value::Boolean(false));
            set_value(offered, "gain", Value::Integer(2_400));
            set_enabled(offered, "gain", true);
        });
        assert!(app.stable_hardware.pending().is_some());
        assert_eq!(shown(&app, "self-adjust"), Value::Boolean(false));
        assert_eq!(shown(&app, "gain"), Value::Integer(2_400));
        assert_eq!(
            app.layout().area_of(&gain()),
            None,
            "a background report does not unlock controls under a resting pointer"
        );
        app.pointer_left();
        assert!(
            app.layout().area_of(&gain()).is_some(),
            "the deferred availability takes effect once the pointer leaves"
        );

        // The same holds in reverse: locking controls in the background neither
        // withdraws nor shifts held controls while the pointer rests in the window.
        let mut app = window_with_microphone();
        app.resize(1100, 3000);
        let (x, y) = middle(&mut app, &switch(true));
        app.pointer_moved(x, y);
        let before = interaction_map(&mut app);
        report_stated(&mut app, 0, |offered| {
            set_value(offered, "self-adjust", Value::Boolean(true));
            set_enabled(offered, "gain", false);
            set_enabled(offered, "colour", false);
        });
        assert!(app.stable_hardware.pending().is_some());
        assert_eq!(
            interaction_map(&mut app),
            before,
            "a background report keeps every held control in place"
        );
        assert!(app.layout().area_of(&gain()).is_some());
        app.pointer_left();
        assert_eq!(app.layout().area_of(&gain()), None);
    }

    #[test]
    fn a_confirmed_device_request_waits_for_a_held_press_then_applies_on_release() {
        let mut app = window_with_locked_microphone();
        press_without_leaving(&mut app, &switch(false));
        let request = app.hardware_asked;
        assert_eq!(asked_of_devices(&mut app), [auto_level(false)]);

        let list = app.layout().list;
        let hold = (f64::from(list.x + 2), f64::from(list.y + 2));
        app.pressed(hold.0, hold.1);
        report_stated(&mut app, request, |offered| {
            set_value(offered, "self-adjust", Value::Boolean(false));
            set_value(offered, "gain", Value::Integer(2_400));
            set_enabled(offered, "gain", true);
        });
        assert!(app.hardware_pending.is_empty());
        assert_eq!(
            app.layout().area_of(&gain()),
            None,
            "an active button hold keeps control availability still until release"
        );

        app.released(hold.0, hold.1);
        assert!(app.pointer.is_some() && app.stable_hardware.protected());
        assert!(
            app.layout().area_of(&gain()).is_some(),
            "the confirmed change takes effect as soon as the button is released"
        );
    }
    #[test]
    fn making_a_default_updates_enabled_actions_before_and_after_covering_readback() {
        let mut app = window();
        app.resize(1100, 2000);
        press_without_leaving(&mut app, &Target::MakeDefault(DeviceKind::Output, 1));
        assert!(app
            .layout()
            .area_of(&Target::MakeDefault(DeviceKind::Output, 1))
            .is_none());
        assert!(app
            .layout()
            .area_of(&Target::MakeDefault(DeviceKind::Output, 0))
            .is_some());
        let mut actual = machine();
        actual.applied = app.asked;
        actual.server.as_mut().unwrap().default_sink = Some("alsa_output.hdmi-stereo".into());
        app.describes(Update::Described(Box::new(actual)));
        assert!(app.pending.is_empty() && app.stable.protected());
        assert!(app
            .layout()
            .area_of(&Target::MakeDefault(DeviceKind::Output, 1))
            .is_none());
        assert!(app
            .layout()
            .area_of(&Target::MakeDefault(DeviceKind::Output, 0))
            .is_some());
    }
    #[test]
    fn a_keyboard_tab_switch_keeps_the_resting_pointers_topology_protected() {
        let mut app = window();
        app.pointer_moved(400.0, 200.0);
        app.key(Press::Letter('4'), false);
        assert!(app.stable.protected());
        let before = app.shown.inputs.len();
        let mut actual = machine();
        let mut arrived = actual.inputs[0].clone();
        arrived.index = 200;
        arrived.name = "arrived".into();
        actual.inputs.insert(0, arrived);
        app.describes(Update::Described(Box::new(actual)));
        assert_eq!(app.shown.inputs.len(), before);
        app.pointer_left();
        assert_eq!(app.shown.inputs.len(), before + 1);
    }
    /// The window pairs a device with its card by what the thread following
    /// the server found, and looks nothing up itself.
    #[test]
    fn a_device_is_paired_by_the_usb_devices_the_description_brought() {
        use crate::pages::sound::fixture::{
            machine_with_microphone, MICROPHONE_CARD, MICROPHONE_INPUT,
        };
        let mut world = machine_with_microphone();
        for card in &mut world.cards {
            card.properties.retain(|(name, _)| name != "device.serial");
        }
        let mut offered = microphone();
        let usb = offered.device.usb.as_mut().unwrap();
        usb.sysfs = "/nowhere/usb1/1-4".into();
        let mut app = window_with_device(offered.clone());
        app.describes(Update::Described(Box::new(world.clone())));
        assert_eq!(app.shown_hardware[0].beside, None);
        world
            .usb_devices
            .insert(MICROPHONE_CARD, "/nowhere/usb1/1-4".into());
        app.describes(Update::Described(Box::new(world)));
        assert_eq!(
            app.shown_hardware[0].beside,
            Some((DeviceKind::Input, MICROPHONE_INPUT))
        );
    }

    #[test]
    fn unchanged_applied_and_held_device_reports_do_not_rebuild_the_world_or_placements() {
        for held in [false, true] {
            let mut app = window_with_microphone();
            let mut stated_now = report(app.hardware.clone(), 0);
            if held {
                app.pointer_moved(400.0, 200.0);
                set_value(
                    &mut stated_now.devices[0],
                    "self-adjust",
                    Value::Boolean(true),
                );
                app.hardware_report(stated_now.clone());
                assert!(app.stable_hardware.pending().is_some());
            }
            let world = app.shown.outputs.as_ptr();
            let placed = app.shown_hardware.as_ptr();
            app.dirty = false;
            app.hardware_report(stated_now);
            assert_eq!(app.shown.outputs.as_ptr(), world);
            assert_eq!(app.shown_hardware.as_ptr(), placed);
            assert!(!app.dirty);
        }
    }

    #[test]
    fn a_report_that_says_nothing_new_asks_for_no_new_frame() {
        let mut app = window_with_microphone();
        // Placed once, so the report below is the only thing that could
        // ask for a frame.
        let _placed = app.layout();
        app.dirty = false;
        app.hardware_report(report(vec![microphone()], 0));
        assert!(!app.dirty, "the same device stated again changes nothing");
        let mut changed = microphone();
        set_value(&mut changed, "self-adjust", Value::Boolean(true));
        app.hardware_report(report(vec![changed], 0));
        assert!(
            app.dirty,
            "a change made at the device's own buttons is drawn"
        );
        assert_eq!(shown(&app, "self-adjust"), Value::Boolean(true));
    }

    #[test]
    fn a_device_that_goes_takes_its_panel_and_its_changes_with_it() {
        let mut app = window_with_microphone();
        click(&mut app, &switch(true));
        app.key(Press::Down, false);
        app.key(Press::Down, false);
        app.key(Press::Down, false);
        assert_eq!(app.focus, Some(Subject::Hardware(MICROPHONE_NUMBER)));
        app.hardware_report(report(Vec::new(), 1));
        assert_eq!(app.layout().entries.len(), 2);
        assert_eq!(
            app.focus, None,
            "a cursor on something that has gone is let go of"
        );
        assert!(app.hardware_pending.is_empty());
        click(&mut app, &Target::Show(Tab::Outputs));
        assert!(
            app.layout()
                .entries
                .iter()
                .all(|entry| !matches!(entry.subject, Subject::Hardware(_))),
            "a device whose card carries an input stands among the inputs"
        );
    }

    #[test]
    fn a_window_with_no_sound_server_yet_says_so_and_offers_nothing() {
        let mut app = App::new(Text::new().expect("the compiled-in font"));
        app.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        let layout = app.layout();
        assert!(layout.entries.is_empty());
        assert_eq!(
            layout.empty.as_deref(),
            Some("Looking for this machine's sound server…")
        );
    }

    #[test]
    fn a_mute_is_asked_for_and_shown_before_the_server_has_answered() {
        let mut app = window();
        let target = mute_out(0);
        click(&mut app, &target);
        assert_eq!(
            sent(&mut app),
            vec![Command::DeviceMute {
                kind: DeviceKind::Output,
                index: 0,
                muted: true
            }]
        );
        assert!(
            app.shown.outputs[0].muted,
            "the window shows the change it asked for at once"
        );
        assert!(
            !app.world.outputs[0].muted,
            "without pretending the server has answered"
        );
    }

    #[test]
    fn a_change_stops_being_shown_once_a_description_that_includes_it_arrives() {
        let mut app = window();
        click(&mut app, &mute_out(0));
        assert!(app.shown.outputs[0].muted);

        // A description asked for before the change says nothing about it, so
        // the window keeps showing its own.
        let mut stale = machine();
        stale.applied = 0;
        app.describes(Update::Described(Box::new(stale)));
        assert!(
            app.shown.outputs[0].muted,
            "the change is still this window's"
        );

        // One asked for after it is the answer, whatever it says. Here the
        // server refused, so the mute goes.
        let mut answered = machine();
        answered.applied = 1;
        app.describes(Update::Described(Box::new(answered)));
        assert!(
            !app.shown.outputs[0].muted,
            "a change the server did not make stops being shown"
        );
    }

    #[test]
    fn a_volume_dragged_across_its_track_follows_the_pointer() {
        let mut app = window();
        let target = vol_out(0);
        let track = app.layout().area_of(&target).expect("a track");
        let middle_y = f64::from(track.y + track.height / 2);
        app.pressed(f64::from(track.x), middle_y);
        assert_eq!(percent_of(peak(&app.shown.outputs[0].volume)), 0);
        app.pointer_moved(f64::from(track.right()), middle_y);
        assert_eq!(
            i32::try_from(percent_of(peak(&app.shown.outputs[0].volume))).unwrap_or(0),
            theme::MAXIMUM_PERCENT,
            "the far end of the track is the loudest this window will ask for"
        );
        app.released(f64::from(track.right()), middle_y);
        let asked = sent(&mut app);
        assert!(asked.len() >= 2, "one command per notch it passed through");
        assert!(matches!(
            asked.last(),
            Some(Command::DeviceVolume {
                kind: DeviceKind::Output,
                index: 0,
                ..
            })
        ));
        assert!(
            app.layout()
                .target_at(f64::from(track.right() - 1), middle_y)
                .is_some(),
            "letting go over the track does not press what is under it"
        );
    }

    #[test]
    fn a_drag_that_ends_over_a_button_does_not_press_it() {
        let mut app = window();
        let track = app.layout().area_of(&vol_out(0)).expect("a track");
        let mute = middle(&mut app, &mute_out(0));
        app.pressed(f64::from(track.x), f64::from(track.centre_y()));
        app.pointer_moved(mute.0, mute.1);
        app.released(mute.0, mute.1);
        assert!(
            !sent(&mut app)
                .iter()
                .any(|command| matches!(command, Command::DeviceMute { .. })),
            "a slider let go over a button is still a slider"
        );
    }

    #[test]
    fn a_touchpad_moves_the_list_as_far_as_it_was_stroked() {
        let mut app = window();
        app.resize(theme::INITIAL_WIDTH, 320);
        let corner = f64::from(app.layout().list.x + 4);
        let inside = f64::from(app.layout().list.y + 4);
        app.pointer_moved(corner, inside);
        app.wheel(Wheel::pixels(10.0));
        assert_eq!(app.layout().scroll, 10);
        app.wheel(Wheel::pixels(-25.0));
        assert_eq!(app.layout().scroll, 0, "and stops at the top");
    }

    /// Verifies track-click jumps the thumb and dragging continues even outside window bounds until
    /// release.
    #[test]
    fn the_lists_scrollbar_can_be_taken_hold_of() {
        let mut app = window();
        app.resize(theme::INITIAL_WIDTH, 320);
        let bar = app.layout().bar;
        assert!(bar.is_shown());
        let x = f64::from(bar.track.x + bar.track.width / 2);
        let bottom = f64::from(bar.track.bottom() - 1);
        app.pressed(x, bottom);
        let furthest = app.layout().extent.furthest();
        assert_eq!(usize::try_from(app.layout().scroll).unwrap(), furthest);
        app.pointer_moved(x, -500.0);
        assert_eq!(app.layout().scroll, 0, "the thumb followed the pointer");
        app.released(x, -500.0);
        app.pointer_moved(x, bottom);
        assert_eq!(app.layout().scroll, 0, "and was let go");
        assert!(
            sent(&mut app).is_empty(),
            "holding it asks the server nothing"
        );
    }

    #[test]
    fn the_wheel_moves_a_volume_over_a_slider_and_the_list_everywhere_else() {
        let mut app = window();
        let (x, y) = middle(&mut app, &vol_out(0));
        app.pointer_moved(x, y);
        app.wheel(Wheel::notches(1));
        assert_eq!(
            i32::try_from(percent_of(peak(&app.shown.outputs[0].volume))).unwrap_or(0),
            100 - theme::role_wheel_percent(),
            "the wheel turned towards the bottom of the list turns a volume down"
        );
        assert_eq!(app.layout().scroll, 0, "and the list has not moved");

        let mut app = window();
        app.resize(theme::INITIAL_WIDTH, 320);
        let corner = f64::from(app.layout().list.x + 4);
        let inside = f64::from(app.layout().list.y + 4);
        app.pointer_moved(corner, inside);
        app.wheel(Wheel::notches(1));
        assert_eq!(app.layout().scroll, theme::wheel_rows());
        assert!(
            sent(&mut app).is_empty(),
            "scrolling asks the server nothing"
        );
    }

    #[test]
    fn a_balance_moved_all_the_way_over_leaves_one_channel_silent() {
        let mut app = window();
        let target = Target::Balance(DeviceKind::Output, 0);
        let track = app.layout().area_of(&target).expect("a track");
        app.pressed(f64::from(track.x), f64::from(track.centre_y()));
        assert_eq!(app.shown.outputs[0].volume, vec![NORMAL_VOLUME, 0]);
        assert_eq!(
            percent_of(peak(&app.shown.outputs[0].volume)),
            100,
            "the device is still as loud as it was"
        );
        app.released(f64::from(track.x), f64::from(track.centre_y()));
        assert!(matches!(
            sent(&mut app).first(),
            Some(Command::DeviceVolume { .. })
        ));
    }

    #[test]
    fn a_balance_dragged_near_the_middle_settles_in_it() {
        let mut app = window();
        let target = Target::Balance(DeviceKind::Output, 0);
        let track = app.layout().area_of(&target).expect("a track");
        let middle_x = f64::from(
            track.x
                + (track.width
                    - seeddesk_app_widgets::slider::SliderStyle::standard().handle_width)
                    / 2,
        );
        let y = f64::from(track.centre_y());
        app.pressed(middle_x - 2.0, y);
        assert_eq!(app.shown.outputs[0].volume, vec![NORMAL_VOLUME; 2]);
        assert!(
            sent(&mut app).is_empty(),
            "a balance already in the middle is not set again"
        );

        app.pointer_moved(f64::from(track.x + 20), y);
        assert_ne!(
            app.shown.outputs[0].volume[0],
            app.shown.outputs[0].volume[1]
        );
    }

    #[test]
    fn making_a_device_the_default_asks_for_it_by_name() {
        let mut app = window();
        click(&mut app, &Target::MakeDefault(DeviceKind::Output, 1));
        assert_eq!(
            sent(&mut app),
            vec![Command::MakeDefault {
                kind: DeviceKind::Output,
                name: "alsa_output.hdmi-stereo".to_owned()
            }]
        );
        assert_eq!(
            app.shown.default_name(DeviceKind::Output),
            Some("alsa_output.hdmi-stereo")
        );
    }

    #[test]
    fn the_button_that_makes_a_device_the_default_is_off_on_the_one_that_is() {
        let mut app = window();
        let enabled = |app: &mut App, index: u32| {
            app.layout()
                .entry(Subject::Device(DeviceKind::Output, index))
                .expect("a panel")
                .pieces
                .iter()
                .find_map(|placed| match &placed.piece {
                    Piece::Button {
                        target, enabled, ..
                    } if *target == Target::MakeDefault(DeviceKind::Output, index) => {
                        Some(*enabled)
                    }
                    _ => None,
                })
                .expect("a make-default button")
        };
        assert!(!enabled(&mut app, 0), "the default device is already it");
        assert!(enabled(&mut app, 1));
    }

    #[test]
    fn switching_a_device_off_and_on_asks_for_the_opposite_of_what_it_is() {
        let mut app = window();
        click(&mut app, &Target::Switch(DeviceKind::Output, 0));
        assert_eq!(
            sent(&mut app),
            vec![Command::Suspend {
                kind: DeviceKind::Output,
                index: 0,
                suspended: true
            }]
        );
        assert_eq!(app.shown.outputs[0].state, RunState::Suspended);

        click(&mut app, &Target::Switch(DeviceKind::Output, 1));
        assert_eq!(
            sent(&mut app),
            vec![Command::Suspend {
                kind: DeviceKind::Output,
                index: 1,
                suspended: false
            }]
        );
    }

    #[test]
    fn choosing_a_connector_and_an_arrangement_asks_for_them_by_name() {
        let mut app = window();
        click(
            &mut app,
            &Target::Port {
                kind: DeviceKind::Output,
                index: 0,
                port: "analog-output-headphones".to_owned(),
            },
        );
        assert_eq!(
            sent(&mut app),
            vec![Command::ChoosePort {
                kind: DeviceKind::Output,
                index: 0,
                port: "analog-output-headphones".to_owned()
            }]
        );
        assert_eq!(
            app.shown.outputs[0].active_port.as_deref(),
            Some("analog-output-headphones")
        );

        app.key(Press::Letter('5'), false);
        sent(&mut app);
        click(
            &mut app,
            &Target::Profile {
                card: crate::pages::sound::fixture::CARD,
                profile: "off".to_owned(),
            },
        );
        assert_eq!(
            sent(&mut app),
            vec![Command::ChooseProfile {
                card: crate::pages::sound::fixture::CARD,
                profile: "off".to_owned()
            }]
        );
        assert_eq!(app.shown.cards[0].active_profile.as_deref(), Some("off"));
    }

    #[test]
    fn a_program_can_be_moved_to_another_device_and_ended() {
        let mut app = window();
        app.key(Press::Letter('1'), false);
        click(
            &mut app,
            &Target::Attach {
                kind: StreamKind::Playback,
                index: 7,
                device: 1,
            },
        );
        assert_eq!(
            sent(&mut app),
            vec![Command::MoveStream {
                kind: StreamKind::Playback,
                index: 7,
                device: 1
            }]
        );
        assert_eq!(app.shown.playback[0].device, 1);

        click(&mut app, &Target::End(StreamKind::Playback, 7));
        assert_eq!(
            sent(&mut app),
            vec![Command::EndStream {
                kind: StreamKind::Playback,
                index: 7
            }]
        );
    }

    #[test]
    fn the_tabs_and_the_two_toolbar_buttons_do_what_they_say() {
        let mut app = window();
        click(&mut app, &Target::Show(Tab::Inputs));
        assert_eq!(app.tab, Tab::Inputs);
        assert_eq!(app.layout().entries.len(), 1, "the monitors are kept back");

        click(&mut app, &Target::ShowMonitors);
        assert_eq!(app.layout().entries.len(), 3);
        assert!(
            sent(&mut app).is_empty(),
            "neither asks the server anything"
        );

        click(&mut app, &Target::Reread);
        assert_eq!(
            std::mem::take(&mut app.outbox),
            vec![Order {
                instance: 1,
                sequence: 0,
                command: Command::Reread,
                resources: Vec::new(),
            }],
            "asking to be told again changes nothing, so it is not numbered"
        );
    }

    #[test]
    fn the_keys_walk_the_list_and_act_on_the_panel_the_cursor_is_on() {
        let mut app = window();
        app.key(Press::Down, false);
        assert_eq!(app.focus, Some(Subject::Device(DeviceKind::Output, 0)));
        app.key(Press::Down, false);
        assert_eq!(app.focus, Some(Subject::Device(DeviceKind::Output, 1)));
        app.key(Press::Down, false);
        assert_eq!(
            app.focus,
            Some(Subject::Device(DeviceKind::Output, 1)),
            "the cursor stops at the end rather than wrapping"
        );

        app.key(Press::Letter('m'), false);
        assert_eq!(
            sent(&mut app),
            vec![Command::DeviceMute {
                kind: DeviceKind::Output,
                index: 1,
                muted: false
            }],
            "the screen was muted, so M unmutes it"
        );

        app.key(Press::Left, false);
        let asked = sent(&mut app);
        assert!(matches!(asked.first(), Some(Command::DeviceVolume { .. })));
        assert_eq!(
            i32::try_from(percent_of(peak(&app.shown.outputs[1].volume))).unwrap_or(0),
            50 - theme::role_step_percent()
        );
        app.key(Press::Right, true);
        assert_eq!(
            i32::try_from(percent_of(peak(&app.shown.outputs[1].volume))).unwrap_or(0),
            50 - theme::role_step_percent() + theme::role_coarse_step_percent(),
            "Shift moves it further"
        );

        app.key(Press::Enter, false);
        assert!(sent(&mut app)
            .iter()
            .any(|command| matches!(command, Command::MakeDefault { .. })));
    }

    #[test]
    fn the_cursor_follows_the_list_it_is_in() {
        let mut app = window();
        app.key(Press::NextTab, false);
        assert_eq!(app.tab, Tab::Inputs);
        app.key(Press::PreviousTab, false);
        assert_eq!(app.tab, Tab::Outputs);
        app.key(Press::Letter('2'), false);
        assert_eq!(app.tab, Tab::Recording);

        app.key(Press::Down, false);
        assert_eq!(app.focus, Some(Subject::Stream(StreamKind::Recording, 2)));
        app.key(Press::Letter('3'), false);
        assert_eq!(app.tab, Tab::Outputs);
        assert_eq!(app.focus, None, "a cursor in another list is left behind");
    }

    #[test]
    fn a_cursor_on_something_that_has_gone_is_let_go_of() {
        let mut app = window();
        app.key(Press::Letter('1'), false);
        app.key(Press::Down, false);
        assert_eq!(app.focus, Some(Subject::Stream(StreamKind::Playback, 7)));
        let quiet = World {
            playback: Vec::new(),
            applied: 100,
            ..machine()
        };
        app.describes(Update::Described(Box::new(quiet)));
        assert_eq!(app.focus, None);
    }

    #[test]
    fn a_cursor_moved_past_the_bottom_brings_the_list_with_it() {
        for height in [300, theme::INITIAL_HEIGHT] {
            let mut app = window();
            app.resize(theme::INITIAL_WIDTH, height);
            app.key(Press::Letter('4'), false);
            app.key(Press::Letter('h'), false);
            app.key(Press::Down, false);
            app.key(Press::Down, false);
            app.key(Press::Down, false);
            let focus = app.focus.expect("the cursor selects a panel");
            let layout = app.layout();
            let entry = layout.entries.last().expect("the last panel");
            assert_eq!(entry.subject, focus);
            if height == 300 {
                assert!(
                    layout.extent.scrolls(),
                    "the small viewport exercises scrolling"
                );
            }
            if layout.extent.scrolls() {
                assert!(layout.scroll > 0, "the last panel needs the list to move");
            } else {
                assert_eq!(layout.scroll, 0, "content that fits needs no scrolling");
            }
            if entry.area.height + theme::role_gap() * 2 <= layout.list.height {
                assert!(entry.area.y >= layout.list.y);
                assert!(
                    entry.area.bottom() <= layout.list.bottom() + theme::role_gap(),
                    "a fitting focused panel is wholly inside the list"
                );
            } else {
                let heading = entry
                    .pieces
                    .iter()
                    .find(|piece| {
                        matches!(piece.piece, crate::pages::sound::layout::Piece::Title(_))
                    })
                    .unwrap();
                assert_eq!(
                    heading.area.intersect(layout.list),
                    heading.area,
                    "an oversized focused panel starts with its visible heading"
                );
            }
            // Even when a panel cannot fit at once, normal navigation reaches
            // its end without changing the selected device identity.
            app.key(Press::End, false);
            assert_eq!(app.focus, Some(focus));
            let layout = app.layout();
            let entry = layout.entry(focus).unwrap();
            assert!(entry.area.bottom() <= layout.list.bottom() + theme::role_gap());
            assert!(entry
                .pieces
                .iter()
                .filter(|piece| piece.piece.target().is_some())
                .any(|piece| piece.area.intersect(layout.list) == piece.area));
        }
    }

    #[test]
    fn a_refusal_stands_until_the_person_does_something_else() {
        let mut app = window();
        app.describes(Update::Refused("Could not set that volume.".into()));
        assert!(app.layout().notice.is_some());
        app.key(Press::Escape, false);
        assert!(app.layout().notice.is_none());

        app.describes(Update::Refused("Could not set that volume.".into()));
        assert!(app.layout().notice.is_some());
        let (x, y) = middle(&mut app, &Target::Show(Tab::Cards));
        app.pressed(x, y);
        assert!(
            app.layout().notice.is_none(),
            "the next thing the person does takes it away"
        );
    }

    #[test]
    fn a_sound_server_that_goes_takes_the_machine_with_it() {
        let mut app = window();
        click(&mut app, &mute_out(0));
        app.describes(Update::Gone("There is no sound server answering.".into()));
        assert!(app.shown.outputs.is_empty());
        assert!(
            app.pending.is_empty(),
            "a change nobody is left to make is not still being shown"
        );
        assert_eq!(
            app.layout().status.line().message,
            Words::trouble("There is no sound server answering.")
        );
    }

    #[test]
    fn a_press_outside_every_control_asks_the_server_nothing() {
        let mut app = window();
        let list = app.layout().list;
        let empty = Rect::new(list.x + 2, list.bottom() - 2, 1, 1);
        app.pressed(f64::from(empty.x), f64::from(empty.y));
        app.released(f64::from(empty.x), f64::from(empty.y));
        assert!(sent(&mut app).is_empty());
        app.pointer_left();
        assert!(app.pointer_state().is_none());
    }

    /// Guards against redundant repaints on pointer motion while staying inside the same control.
    #[test]
    fn moving_the_pointer_within_one_control_asks_for_no_new_frame() {
        let mut app = window();
        let area = app.layout().area_of(&mute_out(0)).expect("a button");
        app.pointer_moved(f64::from(area.x + 3), f64::from(area.centre_y()));
        assert!(app.dirty, "crossing into a control changes how it looks");
        app.dirty = false;
        app.pointer_moved(f64::from(area.x + 5), f64::from(area.centre_y()));
        assert!(!app.dirty, "and moving inside it changes nothing");
        app.pointer_moved(f64::from(area.x - 3), f64::from(area.centre_y()));
        assert!(app.dirty, "and crossing out of it changes it back");
    }

    #[test]
    fn the_pointer_takes_the_hand_over_a_control_and_nothing_over_a_panel() {
        let mut app = window();
        let (x, y) = middle(&mut app, &mute_out(0));
        app.pointer_moved(x, y);
        assert_eq!(
            app.pointer_state()
                .map(seeddesk_ui::ButtonState::pointer_icon),
            Some(seeddesk_ui::PointerIcon::Hand)
        );
        let panel = app
            .layout()
            .entry(Subject::Device(DeviceKind::Output, 0))
            .expect("a panel")
            .area;
        app.pointer_moved(f64::from(panel.x + 2), f64::from(panel.y + 2));
        assert_eq!(app.pointer_state(), None);
    }
    #[test]
    fn german_sound_controls_refresh_without_changing_device_content() {
        use seeddesk_locale::Language;
        let mut app = crate::service_locale::in_language(Language::English, window);
        let names: Vec<_> = app
            .shown
            .outputs
            .iter()
            .map(|device| device.description.clone())
            .collect();
        crate::service_locale::in_language(Language::German, || {
            app.appearance_changed();
            let layout = app.layout();
            assert!(layout.chrome.iter().any(|placed| matches!(&placed.piece, Piece::Button { label, .. } if label == "Aktualisieren")));
            for placed in &layout.chrome {
                assert!(placed.area.x >= 0 && placed.area.right() <= theme::INITIAL_WIDTH);
            }
            assert!(app.command_table().commands.iter().any(
                |command| command.name == "Lautstärke des ausgewählten Reglers stärker erhöhen"
            ));
            assert_eq!(
                app.shown
                    .outputs
                    .iter()
                    .map(|device| device.description.clone())
                    .collect::<Vec<_>>(),
                names
            );
            assert!(app.outbox.is_empty());
        });
    }

    /// Verifies Pending->Poll protocol and that when the wait budget expires mid-save, the page
    /// receives Pending followed by the final reply.
    #[test]
    fn saving_event_sounds_follows_pending_until_it_settles() {
        use seeddesk_ui::appearance::service::{Operation, Reply, Request};
        for patient in [true, false] {
            let mut asked = Vec::new();
            let mut polls = 0;
            let mut reports = Vec::new();
            super::save_event_sounds(
                Operation::Apply {
                    expected: 3,
                    preferences: Default::default(),
                },
                |body| {
                    let request: Request = serde_json::from_slice(body).unwrap();
                    let reply = match request.operation {
                        Operation::Apply { .. } => Reply::Pending { job: 9 },
                        Operation::Poll { job: 9 } if polls < 2 => {
                            polls += 1;
                            Reply::Pending { job: 9 }
                        }
                        Operation::Poll { job: 9 } => Reply::Saved {
                            snapshot: Default::default(),
                        },
                        ref other => panic!("unexpected {other:?}"),
                    };
                    asked.push(request.operation);
                    Ok(serde_json::to_vec(&reply).unwrap())
                },
                || patient,
                || true,
                |report| reports.push(report),
            );
            assert_eq!(asked.len(), 4, "{patient}");
            if patient {
                assert!(
                    matches!(reports.as_slice(), [Ok(Reply::Saved { .. })]),
                    "{reports:?}"
                );
            } else {
                assert!(
                    matches!(
                        reports.as_slice(),
                        [Ok(Reply::Pending { job: 9 }), Ok(Reply::Saved { .. })]
                    ),
                    "{reports:?}"
                );
            }
        }
    }

    /// Verifies `RELOADED` and `REPLACED` desktop replies are rewritten in page-specific wording
    /// because the save may still have taken effect.
    #[test]
    fn event_sound_answers_are_told_in_the_page_own_words() {
        use seeddesk_ui::appearance::service::{Reply, RELOADED, REPLACED};
        let mut app = window();
        app.event_sounds_busy = true;
        reply_pending(&mut app, 4);
        assert!(app.event_sounds_busy);
        assert_eq!(
            app.notice.as_deref(),
            Some("The event sound setting is still being saved. If this does not finish, close and reopen Settings.")
        );
        reply_saved(&mut app);
        assert!(!app.event_sounds_busy);
        assert_eq!(app.notice.as_deref(), None);
        // A failure shown meanwhile is not the save's to take away.
        reply_pending(&mut app, 5);
        app.describes(Update::Refused("The volume was refused.".into()));
        reply_saved(&mut app);
        assert!(!app.event_sounds_busy);
        assert_eq!(app.notice.as_deref(), Some("The volume was refused."));
        // Nor is it the still-saving notice's to replace.
        reply_pending(&mut app, 6);
        assert!(app.event_sounds_busy);
        assert_eq!(app.notice.as_deref(), Some("The volume was refused."));
        reply_saved(&mut app);
        assert_eq!(app.notice.as_deref(), Some("The volume was refused."));
        app.notice = None;
        for (reason, said) in [
            (
                RELOADED,
                "The desktop was reloaded before it confirmed the event sound setting. Close and reopen Settings to see whether it was saved.",
            ),
            (
                REPLACED,
                "Settings could not confirm whether the event sound setting was saved. Close and reopen Settings to check it.",
            ),
        ] {
            app.event_sounds_busy = true;
            app.event_sounds_reply(Ok(Reply::Unavailable {
                reason: reason.into(),
            }));
            assert!(!app.event_sounds_busy);
            assert_eq!(app.notice.as_deref(), Some(said));
            // A retry's progress replaces it, and its success clears that.
            reply_pending(&mut app, 7);
            assert!(app.notice.as_deref().unwrap().contains("still being saved"));
            reply_saved(&mut app);
            assert_eq!(app.notice.as_deref(), None);
            app.event_sounds_reply(Ok(Reply::Unavailable {
                reason: reason.into(),
            }));
            reply_saved(&mut app);
            assert_eq!(app.notice.as_deref(), None);
        }
    }
}
