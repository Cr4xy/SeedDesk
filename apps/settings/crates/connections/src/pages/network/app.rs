//! Pure UI state machine (no D-Bus I/O): Machine arrives via App::describe and actions leave as
//! sequenced Orders in App::outbox. Optimistic switch positions override machine state only until
//! applied >= order sequence, preventing stale snapshots from reverting user toggles.

use std::time::Instant;

use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::whole_pixel;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::field::{Field, Outcome as FieldOutcome};
use seeddesk_app_widgets::field_input::PasteFailure;
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView, Wheel};
use seeddesk_app_widgets::split_pane::{Kept, Orientation, SplitPane};
use seeddesk_app_widgets::status_line::{Status, Tone, Words};
use seeddesk_ui::stable_list::StableList;
use seeddesk_ui::{ButtonInteraction, ButtonState, TextFieldCommand, TextFieldModifiers};

pub use seeddesk_app_widgets::keys::{text_field_key, Key};

use super::client::{Command, Intent, Joined, Profile};
use super::configuration_app::CloseState;
use super::enterprise_ui::Control as EnterpriseControl;
use super::geom::Rect;
use super::host::Order;
use super::layout::{self, Layout};
use super::model::{
    Device, DevicePresentation as _, Kind, Machine, Network, Reach, ReachPresentation as _,
    Security, State,
};
use super::paint;
use super::sheets;
use super::theme;
use super::traffic::Traffic;
use super::widget::WidgetSource;
use crate::service_locale as loc;

const MANAGER_LOST_JOIN: &str = "NetworkManager stopped answering, so this network may or may not have been joined. Check the list before joining again.";

pub const HIT_TEST: WidgetSource = widget_source!(HitTest);
pub const SWITCH_ACTION: WidgetSource = widget_source!(Action);
pub const DEVICE_ACTION: WidgetSource = widget_source!(Action);
pub const SELECT_ACTION: WidgetSource = widget_source!(Action);
pub const NETWORK_ACTION: WidgetSource = widget_source!(Action);
pub const SHEET_ACTION: WidgetSource = widget_source!(Action);
pub const TYPING: WidgetSource = widget_source!(Action);
pub const STATUS_DEFINITION: WidgetSource = widget_source!(Definition);

/// NetworkManager emits no scan-done signal, so hold the indicator for a full channel sweep.
const SCAN_SHOWS_FOR: std::time::Duration = std::time::Duration::from_secs(6);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Connect,
    Disconnect,
    Scan,
    Share,
    Sim,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Focus {
    #[default]
    Devices,
    Networks,
    Passphrase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Networking,
    Wireless,
    Refresh,
    Configure,
    Device(usize),
    Action(Action),
    Network(usize),
    Forget(usize),
    EditEnterprise(usize),
    Enterprise(EnterpriseControl),
    Thumb,
    DeviceThumb,
    SheetField,
    SheetShow,
    SheetJoin,
    SheetCancel,
    Open(sheets::Kind),
    Panel(sheets::Control),
}

impl Target {
    /// Whether this is a control that answers the pointer with the standard
    /// pointing hand. A row that only moves the selection is not one.
    const fn is_button(self) -> bool {
        !matches!(
            self,
            Self::Device(_) | Self::Thumb | Self::DeviceThumb | Self::SheetField
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Ask the compositor for whatever is on the clipboard, which arrives back
    /// through [`App::pasted`].
    RequestPaste,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Passphrase {
    /// The service incarnation whose row the sheet was opened from: its
    /// device and access point paths mean nothing to any other.
    pub owner: String,
    pub device: String,
    pub access_point: String,
    pub network_name: String,
    pub ssid: Vec<u8>,
    pub security: Security,
    pub strength: u8,
    pub visible: bool,
    pub pending: Option<u64>,
    pub available: bool,
    pub status: crate::service_locale::DeferredText,
    pub field: Field,
    /// The profile an earlier join stored for this network. Joining again
    /// corrects its passphrase rather than storing another profile.
    pub known: Option<String>,
    /// What NetworkManager accepted, while it is still checking the
    /// passphrase. The sheet and what was typed stay until that ends.
    pub attempt: Option<Joined>,
}

impl Passphrase {
    /// Whether the sheet is waiting on NetworkManager, which is when what was
    /// typed is not to be changed.
    #[must_use]
    pub const fn busy(&self) -> bool {
        self.pending.is_some() || self.attempt.is_some()
    }

    fn toggle(&mut self) {
        self.visible = !self.visible;
        self.field.set_secret(!self.visible);
    }
}

#[derive(Clone, Debug)]
struct HeldPress {
    target: Target,
    device: Option<String>,
    network: Option<String>,
    networking: bool,
    wireless: bool,
}

/// What decides where the networks stand: the device they belong to, and how
/// many rows of facts are over them.
pub(super) type MovedCause = Option<(String, usize)>;

type NetworkMovedControls = seeddesk_ui::moved_controls::MovedControls<Target, Rect, MovedCause>;

pub struct App {
    pub configuration: super::configuration_app::Configuration,
    pub configuration_ui: Option<super::configuration_ui::Panel>,
    pub moved_controls: std::cell::RefCell<NetworkMovedControls>,
    pub(super) moved_cause: std::cell::RefCell<MovedCause>,
    pub text: Text,
    pub machine: Machine,
    pub captive: super::captive::Conversation,
    pub radios: super::radio::Conversation,
    pub sim: super::sim::Conversation,
    sim_target: Option<(String, String)>,
    pub sharing: super::sharing::Conversation,
    stable: StableList<(Machine, u64, Instant), Option<HeldPress>>,
    pub traffic: Traffic,
    pub dirty: bool,
    /// What the window is asking the network manager for, taken by the Wayland
    /// half after every event.
    pub outbox: Vec<Order>,
    pub effects: Vec<Effect>,
    pub sheet: Option<Passphrase>,
    pub sheets: super::sheets::Sheets,
    pub enterprise: Option<crate::pages::network::enterprise_ui::Editor>,
    pub(super) enterprise_sequence: u64,
    pub focus: Focus,
    pub network_cursor: usize,
    pub scroll: ScrollView,
    pub devices_scroll: ScrollView,
    pub buttons: ButtonInteraction<Target>,
    pub sidebar_split: SplitPane,
    width: i32,
    height: i32,
    selected: usize,
    pointer: Option<(f64, f64)>,
    sequence: u64,
    /// The line at the bottom of the window: something that went wrong,
    /// until the next request, and otherwise where the machine's traffic
    /// goes.
    status: Status,
    /// A switch the person has moved but the machine has not confirmed, and
    /// the order number that will confirm it.
    wanted_networking: Option<(bool, u64)>,
    wanted_wireless: Option<(bool, u64)>,
    scanned_at: Option<Instant>,
    /// Whether any description has arrived at all, which is what tells a
    /// machine with no devices from one nobody has asked yet.
    described: bool,
    /// The service incarnation answering now, as the latest description said
    /// on arrival, whether or not the list has shown that description yet.
    /// Rows from any other incarnation stay where they are but act on nothing.
    live_owner: Option<String>,
    /// The last personal join whose passphrase was not accepted. Its network's
    /// row opens the correction sheet again rather than reusing what failed.
    failed_join: Option<FailedJoin>,
    /// A join order whose sheet was cancelled before NetworkManager answered:
    /// whatever attempt it started is stopped when the answer comes.
    withdrawn_join: Option<u64>,
    /// The enterprise save admitted last, until it is settled, whether or not
    /// its form is still open.
    pub(super) enterprise_operation: Option<std::sync::Arc<super::enterprise_custody::Operation>>,
    /// What the last settled enterprise save left behind, for a later setup
    /// of the same network.
    pub(super) last_enterprise: Option<Retained>,
}

#[derive(Clone, Debug)]
pub(super) struct Retained {
    pub owner: String,
    pub ssid: Vec<u8>,
    pub receipt: Option<super::enterprise_client::SavedEdit>,
    pub outcome: super::enterprise_custody::Outcome,
}

#[derive(Clone, Debug)]
struct FailedJoin {
    owner: String,
    saved: String,
    status: crate::service_locale::DeferredText,
}

impl App {
    /// Recompute geometry after adopting a complete appearance snapshot.
    pub fn appearance_changed(&mut self) {
        self.configuration_language(seeddesk_app_services::regional::preferences().language);
        self.status.refresh_language().expect("validated status");
        if let Some(sheet) = &mut self.sheet {
            sheet.status.refresh();
        }
        if let Some(editor) = &mut self.enterprise {
            editor.note.refresh();
        }
        self.pointer_left();
        self.clamp_devices();
        self.dirty = true;
    }

    /// Typed business API for the renderer; actions never perform callback I/O.
    pub fn configuration_action(&mut self, action: super::configuration_app::Action) {
        if matches!(action, super::configuration_app::Action::Refresh) {
            self.refresh();
        }
        let asked = self.configuration_question();
        self.configuration.act(action);
        self.flush_configuration();
        self.configuration_sync();
        self.configuration_asked(asked);
        self.dirty = true;
    }
    pub fn configuration_language(&mut self, language: seeddesk_locale::Language) {
        self.configuration.set_language(language);
        self.configuration_sync();
        self.dirty = true;
    }
    pub fn configuration_event(&mut self, event: super::configuration::Event) {
        self.configuration.absorb(event);
        self.configuration_sync();
        self.dirty = true;
    }
    pub fn flush_configuration(&mut self) {
        for dispatch in self.configuration.take_commands() {
            self.ask(match dispatch.guard {
                Some(guard) => Command::GuardedProfile {
                    command: dispatch.command,
                    guard,
                },
                None => Command::Profile(dispatch.command),
            });
        }
    }
    #[must_use]
    pub fn new(text: Text) -> Self {
        let mut status = Status::new();
        status
            .say_owned(
                loc::message("Asking this machine about its networks…", &[]),
                Tone::Quiet,
            )
            .expect("validated retained service message");
        Self {
            configuration: Default::default(),
            configuration_ui: None,
            text,
            machine: Machine::default(),
            captive: Default::default(),
            radios: Default::default(),
            sim: Default::default(),
            sim_target: None,
            sharing: Default::default(),
            stable: StableList::default(),
            moved_controls: Default::default(),
            moved_cause: Default::default(),
            traffic: Traffic::default(),
            dirty: true,
            outbox: Vec::new(),
            effects: Vec::new(),
            sheet: None,
            sheets: Default::default(),
            enterprise: None,
            enterprise_sequence: 0,
            focus: Focus::Devices,
            network_cursor: 0,
            scroll: ScrollView::new(),
            devices_scroll: ScrollView::new(),
            buttons: ButtonInteraction::new(),
            sidebar_split: SplitPane::new(
                "network",
                Orientation::SideBySide,
                Kept::First,
                theme::sidebar_sizes,
            ),
            width: theme::INITIAL_WIDTH,
            height: theme::INITIAL_HEIGHT,
            selected: 0,
            pointer: None,
            sequence: 0,
            status,
            wanted_networking: None,
            wanted_wireless: None,
            scanned_at: None,
            described: false,
            live_owner: None,
            failed_join: None,
            withdrawn_join: None,
            enterprise_operation: None,
            last_enterprise: None,
        }
    }

    #[must_use]
    pub const fn size(&self) -> (i32, i32) {
        (self.width, self.height)
    }

    pub fn resize(&mut self, width: i32, height: i32) {
        let width = width.max(theme::MINIMUM_WIDTH);
        let height = height.max(theme::MINIMUM_HEIGHT);
        if (width, height) == (self.width, self.height) {
            return;
        }
        self.width = width;
        self.height = height;
        self.clamp_devices();
        self.dirty = true;
    }

    pub fn describe(&mut self, machine: Machine, applied: u64) {
        self.absorb(machine, applied, seeddesk_ui::clock::behaviour());
    }

    pub fn absorb(&mut self, machine: Machine, applied: u64, now: Instant) {
        self.observe(&machine, now);
        match self.offer(machine, applied, now) {
            Some((machine, applied)) => self.adopt(machine, applied),
            None => self.refresh_readings(),
        }
    }

    /// Hand the lists a new description, and take it back if they may change
    /// to it now.
    fn offer(&mut self, machine: Machine, applied: u64, now: Instant) -> Option<(Machine, u64)> {
        let over = self.holds_still(&machine);
        // An older description still waiting is replaced by this one.
        let _ = self.stable.pointer(over);
        self.stable
            .offer((machine, applied, now))
            .map(|(machine, applied, _)| (machine, applied))
    }

    /// Whether the pointer rests on something showing `next` would move or
    /// give another meaning: a row of either list, or a control about the
    /// selected device or beside the Wi-Fi switch once that is gone. Nothing
    /// else on the page waits for the pointer.
    fn holds_still(&self, next: &Machine) -> bool {
        let Some((x, y)) = self.pointer else {
            return false;
        };
        if self.configuration_open() {
            return false;
        }
        let laid = layout::compute(self);
        match self.target_in(&laid, x, y) {
            Some(Target::Action(_) | Target::Panel(_)) => self
                .selected_device()
                .is_some_and(|shown| !next.devices.iter().any(|d| d.path == shown.path)),
            Some(Target::Wireless | Target::Open(_)) => {
                next.has_wireless != self.machine.has_wireless
            }
            _ => self.divider_reachable() && laid.on_a_list(x, y),
        }
    }

    /// While the lists hold still, what is only read goes on changing: how
    /// each device is doing, what it carries and how far the machine reaches.
    /// Rows, their order and everything they would act on wait.
    fn refresh_readings(&mut self) {
        let Some((next, _, _)) = self.stable.pending() else {
            return;
        };
        if next.manager_owner != self.machine.manager_owner {
            return;
        }
        self.machine.reach = next.reach;
        self.machine.captive = next.captive.clone();
        for shown in &mut self.machine.devices {
            let Some(next) = next.devices.iter().find(|next| next.path == shown.path) else {
                continue;
            };
            shown.state = next.state;
            shown.reason = next.reason;
            shown.speed = next.speed;
            shown.counters = next.counters;
            let rows = layout::fact_rows(shown);
            let before = (shown.ipv4.clone(), shown.ipv6.clone());
            shown.ipv4.clone_from(&next.ipv4);
            shown.ipv6.clone_from(&next.ipv6);
            // A fact more or fewer would move the networks under it.
            if layout::fact_rows(shown) != rows {
                (shown.ipv4, shown.ipv6) = before;
            }
        }
        self.dirty = true;
    }

    /// Runs immediately on arrival before hover-freeze (`App::offer`) can defer list updates:
    /// updates live_owner, active sheets, and connection outcomes, which must never be held stale
    /// while the pointer rests on a row.
    fn observe(&mut self, machine: &Machine, now: Instant) {
        // A frozen target list may retain its layout, never a secret whose
        // provider identity stopped matching the current observation.
        self.reconcile_sharing(machine);
        self.reconcile_sim(machine);
        for device in &machine.devices {
            self.traffic.record(&device.interface, device.counters, now);
        }
        let present: Vec<String> = machine
            .devices
            .iter()
            .map(|device| device.interface.clone())
            .collect();
        self.traffic.retain(&present);
        self.live_owner = Some(machine.manager_owner.clone());
        if let Some(sheet) = &mut self.sheet {
            sheet.available = machine.manager_owner == sheet.owner
                && machine.devices.iter().any(|device| {
                    device.path == sheet.device
                        && device
                            .networks
                            .iter()
                            .any(|network| network.path == sheet.access_point)
                });
            self.dirty = true;
        }
        self.personal_described(machine);
        self.enterprise_described(machine, now);
    }

    /// Settle a personal join from one description, when it arrives: success
    /// once its device is connected on exactly the attempt NetworkManager
    /// accepted, failure once that attempt is gone or its manager restarted.
    fn personal_described(&mut self, machine: &Machine) {
        if self
            .failed_join
            .as_ref()
            .is_some_and(|failed| failed.owner != machine.manager_owner)
        {
            self.failed_join = None;
        }
        let Some(sheet) = &mut self.sheet else {
            return;
        };
        let Some(attempt) = sheet.attempt.clone() else {
            return;
        };
        let device = machine.devices.iter().find(|d| d.path == sheet.device);
        if device.is_some_and(|d| {
            d.state == State::Connected
                && d.active.as_ref().is_some_and(|a| a.path == attempt.active)
        }) {
            if self
                .failed_join
                .as_ref()
                .is_some_and(|f| f.saved == attempt.saved)
            {
                self.failed_join = None;
            }
            self.close_sheet();
            return;
        }
        if machine.manager_owner != attempt.owner {
            // Neither the stored profile nor the attempt means anything to the
            // manager answering now.
            sheet.attempt = None;
            sheet.known = None;
            sheet.status = loc::deferred(MANAGER_LOST_JOIN, &[]);
            self.dirty = true;
        } else if !machine.activations.contains(&attempt.active) {
            sheet.attempt = None;
            let mut status = super::configuration_locale::said(
                "The network did not accept this passphrase, or the connection failed. Correct the passphrase and join again.",
            );
            if let Some(reason) = device.and_then(|d| d.reason) {
                status = status.with_raw_detail(loc::text(reason));
            }
            sheet.status = status.clone();
            self.failed_join = Some(FailedJoin {
                owner: attempt.owner,
                saved: attempt.saved,
                status,
            });
            self.dirty = true;
        }
    }

    fn set_machine(&mut self, machine: Machine) {
        self.configuration.devices = machine
            .devices
            .iter()
            .filter(|d| d.kind == Kind::Wireless)
            .map(|d| (d.path.clone(), d.interface.clone()))
            .collect();
        self.machine = machine;
    }

    /// Show one description the list is free to change to. Everything it
    /// says that could not wait was observed when it arrived.
    fn adopt(&mut self, machine: Machine, applied: u64) {
        let selected_path = self.selected_device().map(|d| d.path.clone());
        self.set_machine(machine);
        if let Some(index) = selected_path.and_then(|p| self.devices().position(|d| d.path == p)) {
            self.selected = index;
        }
        self.described = true;
        self.forget_wanted(applied);
        self.settle_selection();
        if !self.status.is_trouble() {
            self.status.clear();
        }
        self.dirty = true;
    }

    pub fn gone(&mut self, reason: &str) {
        self.live_owner = None;
        self.failed_join = None;
        if let Some(sheet) = self.sheet.as_mut().filter(|s| s.attempt.is_some()) {
            sheet.attempt = None;
            sheet.known = None;
            sheet.status = loc::deferred(MANAGER_LOST_JOIN, &[]);
        }
        self.sharing.cancel();
        self.sim.cancel();
        self.sim_target = None;
        self.sim_settled();
        if let Some(sheet) = &mut self.sheet {
            sheet.available = false;
        }
        if let Some(editor) = &mut self.enterprise {
            editor.finish(loc::deferred("NetworkManager is unavailable. Close this form and check the saved network before retrying.", &[]));
            editor.blocked = true;
        }
        if let Some((machine, _)) = self.offer(Machine::default(), 0, Instant::now()) {
            self.set_machine(machine);
            self.settle_selection();
        }
        self.described = true;
        loc::say(
            &mut self.status,
            loc::with_detail("This machine's network manager is not answering.", reason),
            Tone::Trouble,
        );
        self.dirty = true;
    }

    pub fn refused(&mut self, reason: impl Into<loc::DeferredText>) {
        loc::say(&mut self.status, reason, Tone::Trouble);
        self.dirty = true;
    }

    fn forget_wanted(&mut self, applied: u64) {
        if self
            .wanted_networking
            .is_some_and(|(_, sequence)| sequence <= applied)
        {
            self.wanted_networking = None;
        }
        if self
            .wanted_wireless
            .is_some_and(|(_, sequence)| sequence <= applied)
        {
            self.wanted_wireless = None;
        }
    }

    fn settle_selection(&mut self) {
        let devices = self.devices().count();
        if devices == 0 {
            self.selected = 0;
            self.focus = Focus::Devices;
        } else if self.selected >= devices {
            self.selected = devices - 1;
        }
        let networks = self
            .selected_device()
            .map_or(0, |device| device.networks.len());
        if networks == 0 {
            self.network_cursor = 0;
            if self.focus == Focus::Networks {
                self.focus = Focus::Devices;
            }
        } else if self.network_cursor >= networks {
            self.network_cursor = networks - 1;
        }
        if self.sheet.is_some() {
            self.focus = Focus::Passphrase;
        }
        self.clamp_devices();
    }

    fn clamp_devices(&mut self) {
        let extent = layout::compute(self).sidebar.extent;
        self.devices_scroll.clamp(extent);
    }

    /// Every device this window offers, which is every one a person would
    /// switch. The machine talking to itself is not one of them.
    pub fn devices(&self) -> impl Iterator<Item = &Device> {
        self.machine
            .devices
            .iter()
            .filter(|device| device.kind != Kind::Loopback)
    }

    #[must_use]
    pub fn selected_device(&self) -> Option<&Device> {
        self.devices().nth(self.selected)
    }

    #[must_use]
    pub const fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn select(&mut self, index: usize) {
        if index >= self.devices().count() || index == self.selected {
            return;
        }
        self.moved_controls.get_mut().reset();
        self.selected = index;
        self.network_cursor = 0;
        self.scroll.reset();
        self.sheet = None;
        if self.focus != Focus::Devices {
            self.focus = Focus::Devices;
        }
        self.dirty = true;
    }

    #[must_use]
    pub fn networking(&self) -> bool {
        self.wanted_networking
            .map_or(self.machine.networking, |(wanted, _)| wanted)
    }

    #[must_use]
    pub fn wireless(&self) -> bool {
        self.wanted_wireless
            .map_or(self.machine.wireless, |(wanted, _)| wanted)
    }

    #[must_use]
    pub fn scanning(&self) -> bool {
        self.scanned_at
            .is_some_and(|at| at.elapsed() < SCAN_SHOWS_FOR)
    }

    #[must_use]
    pub fn summary(&self) -> String {
        if !self.described {
            return loc::text("Asking…").to_owned();
        }
        if !self.networking() {
            return loc::text("Networking is off").to_owned();
        }
        match self.machine.reach {
            Reach::Unknown if self.machine.is_online() => loc::text("Connected").to_owned(),
            Reach::Unknown => loc::text("Not connected").to_owned(),
            reach => reach.label().to_owned(),
        }
    }

    fn summary_line(&self) -> String {
        let devices = self.devices().count();
        let count = seeddesk_app_services::regional::integer(devices);
        match self.machine.default_route() {
            Some(d) => loc::plural(
                "network.device.route",
                devices as u64,
                &[("count", &count), ("interface", &d.interface)],
            ),
            None => loc::plural(
                "network.device.no_route",
                devices as u64,
                &[("count", &count)],
            ),
        }
    }

    #[must_use]
    pub fn status(&self) -> Words {
        self.status.or_else(|| Words::quiet(self.summary_line()))
    }

    /// Whether the rows and device buttons on show still belong to the
    /// service incarnation answering now. After a restart they keep their
    /// place until the list may change, but name nothing the new one knows.
    #[must_use]
    pub fn authoritative(&self) -> bool {
        self.live_owner.as_deref() == Some(self.machine.manager_owner.as_str())
    }

    #[must_use]
    pub fn can(&self, action: Action) -> bool {
        let Some(device) = self.selected_device() else {
            return false;
        };
        if matches!(action, Action::Connect | Action::Disconnect | Action::Scan)
            && !self.authoritative()
        {
            return false;
        }
        match action {
            Action::Connect => {
                self.networking() && device.state.can_connect() && device.best_saved().is_some()
            }
            Action::Disconnect => device.state.can_disconnect(),
            Action::Scan => device.kind == Kind::Wireless && self.networking() && self.wireless(),
            Action::Share => device.kind == Kind::Wireless && device.joined().is_some(),
            Action::Sim => device.kind == Kind::Modem,
        }
    }

    pub(super) fn ask(&mut self, command: Command) -> u64 {
        self.sequence += 1;
        self.outbox.push(Order {
            sequence: self.sequence,
            command,
        });
        // A new request is a new answer; whatever went wrong last time is no
        // longer what the window is saying.
        self.status.clear();
        self.dirty = true;
        self.sequence
    }

    pub fn refresh(&mut self) {
        self.ask(Command::Reread);
    }

    /// Queue an explicit captive action once. A stale completion never settles
    /// a newer request, and a description is never an action receipt.
    pub fn begin_captive(&mut self, action: super::captive::Action) -> bool {
        if !self.captive.can_begin(action, &self.machine.captive) {
            return false;
        }
        let command = match action {
            super::captive::Action::SignIn => Command::SignIn,
            super::captive::Action::Check => Command::CheckConnectivity,
        };
        let sequence = self.ask(command);
        self.captive.begin(sequence, action, &self.machine.captive)
    }

    pub fn captive_finished(
        &mut self,
        sequence: u64,
        result: Result<super::captive::Outcome, crate::service_locale::DeferredText>,
    ) {
        if self.captive.finish(sequence, result.map_err(Into::into)) {
            self.dirty = true;
        }
    }

    pub fn begin_sim_read(&mut self) -> Result<(), super::sim::Failure> {
        let device = self
            .selected_device()
            .filter(|device| device.kind == Kind::Modem)
            .ok_or(super::sim::Failure::NotModem)?
            .path
            .clone();
        if self.machine.manager_owner.is_empty() {
            return Err(super::sim::Failure::MissingNetworkManager);
        }
        let request = self.sim.read(device.clone())?;
        self.sim_target = Some((self.machine.manager_owner.clone(), device));
        self.ask(Command::Sim(request));
        Ok(())
    }

    pub fn submit_sim(
        &mut self,
        credentials: super::sim::Credentials,
    ) -> Result<(), (super::sim::Failure, super::sim::Credentials)> {
        let request = self.sim.submit(credentials)?;
        self.ask(Command::Sim(request));
        Ok(())
    }

    pub fn sim_finished(&mut self, ticket: super::sim::Ticket, outcome: super::sim::Outcome) {
        let changed = outcome.snapshot().is_some_and(|snapshot| {
            self.sim_target.as_ref().is_none_or(|(owner, device)| {
                snapshot.target.network_owner != *owner || snapshot.target.device != *device
            })
        });
        let outcome = if changed {
            match outcome {
                super::sim::Outcome::Attempted { reply, .. } => super::sim::Outcome::Attempted {
                    reply,
                    current: Err(super::sim::Failure::TargetChanged),
                },
                _ => super::sim::Outcome::NotSent {
                    reason: super::sim::Failure::TargetChanged,
                    current: None,
                },
            }
        } else {
            outcome
        };
        if self.sim.finish(ticket, outcome) {
            self.sim_settled();
            self.dirty = true;
        }
    }

    fn reconcile_sim(&mut self, machine: &Machine) {
        if self.sim_target.as_ref().is_some_and(|(owner, path)| {
            machine.manager_owner != *owner
                || !machine
                    .devices
                    .iter()
                    .any(|device| device.path == *path && device.kind == Kind::Modem)
        }) {
            self.sim.cancel();
            self.sim_target = None;
            self.sim_settled();
            self.dirty = true;
        }
    }

    pub fn begin_radio(&mut self, action: super::radio::Action) -> bool {
        let sequence = self.sequence + 1;
        if !self.radios.begin(sequence, action.clone()) {
            return false;
        }
        self.ask(Command::Radios(action));
        true
    }

    pub fn radio_finished(&mut self, sequence: u64, outcome: super::radio::Outcome) {
        if self.radios.finish(sequence, outcome) {
            self.dirty = true;
        }
    }

    pub fn prepare_sharing(&mut self) -> Result<(), super::sharing::Failure> {
        let device = self
            .selected_device()
            .ok_or(super::sharing::Failure::NotConnected)?;
        let target = super::sharing::Target::current(&self.machine, &device.path)?;
        let sequence = self.sequence + 1;
        let action = self.sharing.prepare(sequence, target);
        self.ask(Command::Sharing(Box::new(action)));
        Ok(())
    }

    pub fn reveal_sharing(&mut self) -> bool {
        let sequence = self.sequence + 1;
        let Some(action) = self.sharing.reveal(sequence) else {
            return false;
        };
        self.ask(Command::Sharing(Box::new(action)));
        true
    }

    pub fn sharing_finished(
        &mut self,
        sequence: u64,
        result: Result<Box<super::sharing::Outcome>, super::sharing::Failure>,
    ) {
        if self
            .sharing
            .finish(sequence, result.map(|outcome| *outcome))
        {
            self.dirty = true;
        }
    }

    fn reconcile_sharing(&mut self, machine: &Machine) {
        let target = self
            .sharing
            .pending
            .as_ref()
            .map(|(_, action)| match action {
                super::sharing::Action::Prepare { target, .. } => target,
                super::sharing::Action::Reveal { candidate, .. } => &candidate.target,
            })
            .or_else(|| {
                self.sharing
                    .candidate
                    .as_ref()
                    .map(|candidate| &candidate.target)
            });
        if target.is_some_and(|target| {
            super::sharing::Target::current(machine, &target.device).as_ref() != Ok(target)
        }) {
            self.sharing.cancel();
            self.dirty = true;
        }
    }

    fn set_networking(&mut self, on: bool) {
        let sequence = self.ask(Command::Networking(on));
        self.wanted_networking = Some((on, sequence));
    }

    fn set_wireless(&mut self, on: bool) {
        let sequence = self.ask(Command::Wireless(on));
        self.wanted_wireless = Some((on, sequence));
    }

    fn act(&mut self, action: Action) {
        if !self.can(action) {
            return;
        }
        let Some(device) = self.selected_device() else {
            return;
        };
        let path = device.path.clone();
        let owner = self.machine.manager_owner.clone();
        match action {
            Action::Connect => {
                let Some(saved) = device.best_saved() else {
                    return;
                };
                let intent = if device.kind == Kind::Wireless {
                    Intent::Infrastructure {
                        access_point: device.network_of_saved(&saved.path).map_or_else(
                            || crate::pages::network::nm::NO_OBJECT.to_owned(),
                            |network| network.path.clone(),
                        ),
                        ssid: saved.ssid.clone(),
                        key_management: saved.key_management.clone(),
                    }
                } else {
                    Intent::Profile
                };
                let profile = Profile {
                    owner,
                    path: saved.path.clone(),
                    uuid: saved.uuid.clone(),
                };
                self.ask(Command::Connect {
                    device: path,
                    profile,
                    intent,
                });
            }
            Action::Disconnect => {
                self.ask(Command::Disconnect {
                    owner,
                    device: path,
                });
            }
            Action::Scan => {
                self.ask(Command::Scan {
                    owner,
                    device: path,
                });
                self.scanned_at = Some(Instant::now());
            }
            Action::Share => self.open_panel(super::sheets::Kind::Sharing),
            Action::Sim => self.open_panel(super::sheets::Kind::Sim),
        }
    }

    fn join(&mut self, index: usize) {
        let Some(device) = self.selected_device() else {
            return;
        };
        let Some(network) = device.networks.get(index) else {
            return;
        };
        if network.active {
            return;
        }
        let device_path = device.path.clone();
        let owner = self.machine.manager_owner.clone();
        if let Some(failed) = network.saved.as_ref().and_then(|saved| {
            self.failed_join
                .as_ref()
                .filter(|failed| failed.owner == owner && failed.saved == saved.path)
        }) {
            // What failed is stored, but reusing it would fail again: the
            // sheet comes back to correct that same profile.
            let (known, status) = (failed.saved.clone(), failed.status.clone());
            let network = network.clone();
            self.open_sheet(owner, device_path, &network, Some(known), status);
            return;
        }
        if let Some(saved) = &network.saved {
            let command = Command::Connect {
                device: device_path,
                profile: Profile {
                    owner,
                    path: saved.path.clone(),
                    uuid: saved.uuid.clone(),
                },
                intent: Intent::Infrastructure {
                    access_point: network.path.clone(),
                    ssid: network.raw_name.clone(),
                    key_management: saved.key_management.clone(),
                },
            };
            self.ask(command);
            return;
        }
        if network.is_hidden() {
            self.refused(loc::deferred(
                "This network does not say its name, so it cannot be joined from a list.",
                &[],
            ));
            return;
        }
        if network.security == Security::Enterprise {
            self.open_enterprise(index, false);
            return;
        }
        if !network.security.wants_passphrase() {
            let (name, ssid, access_point, security) = (
                network.name.clone(),
                network.raw_name.clone(),
                network.path.clone(),
                network.security,
            );
            self.ask(Command::Join {
                owner,
                device: device_path,
                access_point,
                name,
                ssid,
                security,
                secret: String::new(),
            });
            return;
        }
        let network = network.clone();
        self.open_sheet(owner, device_path, &network, None, Default::default());
    }

    fn open_sheet(
        &mut self,
        owner: String,
        device: String,
        network: &Network,
        known: Option<String>,
        status: loc::DeferredText,
    ) {
        self.sheet = Some(Passphrase {
            owner,
            device,
            access_point: network.path.clone(),
            network_name: network.name.clone(),
            ssid: network.raw_name.clone(),
            security: network.security,
            strength: network.strength,
            visible: false,
            pending: None,
            available: true,
            status,
            field: Field::secret(),
            known,
            attempt: None,
        });
        self.focus = Focus::Passphrase;
        self.dirty = true;
    }

    fn forget(&mut self, index: usize) {
        let Some((name, profile)) = self
            .selected_device()
            .and_then(|device| device.networks.get(index))
            .and_then(|network| {
                let saved = network.saved.as_ref()?;
                let profile = Profile {
                    owner: self.machine.manager_owner.clone(),
                    path: saved.path.clone(),
                    uuid: saved.uuid.clone(),
                };
                Some((network.name.clone(), profile))
            })
        else {
            return;
        };
        self.ask_forget(name, profile);
    }

    fn join_from_sheet(&mut self) {
        let Some(sheet) = self.sheet.as_ref() else {
            return;
        };
        if sheet.busy() || !sheet.available {
            return;
        }
        if sheet.field.is_empty() {
            self.refused(loc::deferred(
                "That network cannot be joined without a passphrase.",
                &[],
            ));
            return;
        }
        let command = match &sheet.known {
            Some(saved) => Command::Rejoin {
                owner: sheet.owner.clone(),
                saved: saved.clone(),
                device: sheet.device.clone(),
                access_point: sheet.access_point.clone(),
                ssid: sheet.ssid.clone(),
                security: sheet.security,
                secret: sheet.field.text().to_owned(),
            },
            None => Command::Join {
                owner: sheet.owner.clone(),
                device: sheet.device.clone(),
                access_point: sheet.access_point.clone(),
                name: sheet.network_name.clone(),
                ssid: sheet.ssid.clone(),
                security: sheet.security,
                secret: sheet.field.text().to_owned(),
            },
        };
        let sequence = self.ask(command);
        let sheet = self.sheet.as_mut().expect("the submitting sheet");
        sheet.pending = Some(sequence);
        sheet.status = loc::deferred("Asking NetworkManager to join…", &[]);
    }

    /// What NetworkManager said to one join order. Accepting it is not
    /// joining: the sheet waits until the attempt it started is settled.
    pub fn join_finished(
        &mut self,
        sequence: u64,
        result: Result<Joined, crate::service_locale::DeferredText>,
    ) {
        if self.withdrawn_join == Some(sequence) {
            self.withdrawn_join = None;
            if let Ok(joined) = result {
                self.ask(Command::CancelJoin {
                    owner: joined.owner,
                    active: joined.active,
                });
            }
            return;
        }
        let Some(sheet) = self
            .sheet
            .as_mut()
            .filter(|sheet| sheet.pending == Some(sequence))
        else {
            return;
        };
        sheet.pending = None;
        match result {
            Ok(joined) => {
                sheet.known = Some(joined.saved.clone());
                sheet.attempt = Some(joined);
                sheet.status =
                    super::configuration_locale::said("Checking the passphrase with the network…");
            }
            Err(reason) => {
                sheet.status = reason;
            }
        }
        self.dirty = true;
    }

    fn close_sheet(&mut self) -> bool {
        if self.sheet.take().is_none() {
            return false;
        }
        self.focus = Focus::Networks;
        self.dirty = true;
        true
    }

    /// What the passphrase sheet and the enterprise form hold that closing
    /// the window must account for. An admitted save or join still running is
    /// pending; what was typed and not stored is unsaved.
    #[must_use]
    pub fn legacy_close_state(&self) -> CloseState {
        if self.sheet.as_ref().is_some_and(Passphrase::busy)
            || self
                .enterprise_operation
                .as_ref()
                .is_some_and(|op| !op.settled())
        {
            CloseState::Pending
        } else if self.sheet.as_ref().is_some_and(|s| !s.field.is_empty())
            || self
                .enterprise
                .as_ref()
                .is_some_and(super::enterprise_ui::Editor::dirty)
        {
            CloseState::Unsaved
        } else {
            CloseState::Clean
        }
    }

    /// Save before closing: submit each form holding something unsaved, once,
    /// through its own checks. A form that cannot be submitted stays as it is,
    /// still unsaved, for closing to show.
    pub fn save_legacy_drafts(&mut self) {
        if self
            .sheet
            .as_ref()
            .is_some_and(|s| !s.busy() && !s.field.is_empty())
        {
            self.join_from_sheet();
        }
        if self
            .enterprise
            .as_ref()
            .is_some_and(|e| e.dirty() && e.enabled(EnterpriseControl::Submit))
        {
            self.enterprise_activate(EnterpriseControl::Submit);
        }
    }

    /// Don't save: what was typed and not admitted goes. An admitted save or
    /// join is not undone, and is waited for.
    pub fn discard_legacy_drafts(&mut self) {
        if self.sheet.as_ref().is_some_and(|sheet| !sheet.busy()) {
            self.close_sheet();
        }
        let admitted = self.enterprise_operation.as_ref().is_some_and(|operation| {
            !operation.settled()
                && self
                    .enterprise
                    .as_ref()
                    .is_some_and(|editor| editor.token == operation.token)
        });
        if self.enterprise.is_some() && !admitted {
            self.enterprise = None;
            self.dirty = true;
        }
    }

    /// Show the part of the page a search result is on. A question already
    /// open over the page — a passphrase, an enterprise network — stays.
    pub fn reveal_setting(&mut self, setting: &str) -> bool {
        if self.sheet.is_some() || self.enterprise.is_some() || self.sheets.open.is_some() {
            return false;
        }
        let part = match setting {
            "Profiles and settings" | "Saved profiles" | "Static IP" | "VPN" => "profiles:heading",
            "WireGuard" => "new:wireguard",
            "Hotspot" if self.configuration.devices.is_empty() => "new:heading",
            "Hotspot" => "new:hotspot:",
            "Proxy" => "proxy:heading",
            _ => {
                let closed = self.configuration_ui.is_some();
                self.close_configuration();
                let target = match setting {
                    "Airplane mode" => Target::Open(super::sheets::Kind::Radios),
                    "Share Wi-Fi" => Target::Action(Action::Share),
                    _ => return closed,
                };
                self.activate(target);
                return closed || self.sheets.open.is_some();
            }
        };
        self.open_configuration_at(part);
        true
    }

    pub fn reveal_legacy_draft(&mut self) {
        self.close_configuration();
        if self.sheet.is_some() {
            self.focus = Focus::Passphrase;
        }
        self.dirty = true;
    }

    /// Human dismissal reveals the background immediately; automatic completion
    /// keeps any protection earned by background arrivals.
    fn dismiss_sheet(&mut self) -> bool {
        // Cancelling stops the attempt this sheet started, and only that one.
        let mut cancel = None;
        if let Some(sheet) = &self.sheet {
            if sheet.pending.is_some() {
                self.withdrawn_join = sheet.pending;
            }
            cancel = sheet.attempt.as_ref().map(|attempt| Command::CancelJoin {
                owner: attempt.owner.clone(),
                active: attempt.active.clone(),
            });
        }
        let closed = self.close_sheet();
        if let Some(cancel) = cancel {
            self.ask(cancel);
        }
        if closed {
            self.moved_controls.get_mut().reset();
        }
        closed
    }

    #[must_use]
    pub fn divider_reachable(&self) -> bool {
        self.sheet.is_none()
            && self.enterprise.is_none()
            && self.sheets.open.is_none()
            && !self.configuration_open()
    }

    #[must_use]
    pub fn hovered(&self) -> Option<Target> {
        let (x, y) = self.pointer?;
        self.target_at(x, y)
    }

    #[must_use]
    pub fn target_at(&self, x: f64, y: f64) -> Option<Target> {
        let layout = layout::compute(self);
        self.target_in(&layout, x, y)
    }

    #[must_use]
    pub fn target_in(&self, layout: &Layout, x: f64, y: f64) -> Option<Target> {
        let hit = |r: Rect| r.holds(x, y);
        if let Some(editor) = &self.enterprise {
            return editor
                .target(&self.text, layout.window, x, y)
                .map(Target::Enterprise);
        }
        if let Some(sheet) = &layout.sheet {
            // A sheet takes the whole window: nothing behind it is pressed
            // through it.
            return [
                (sheet.field, Target::SheetField),
                (sheet.show, Target::SheetShow),
                (sheet.join(), Target::SheetJoin),
                (sheet.cancel(), Target::SheetCancel),
            ]
            .into_iter()
            .find_map(|(r, t)| hit(r).then_some(t));
        }
        if let Some(panel) = &layout.panel {
            return panel.control_at(x, y).map(Target::Panel);
        }
        if layout.inactive.iter().any(|&r| hit(r)) {
            return None;
        }
        let tb = &layout.toolbar;
        let toolbar_hits = [
            (Some(tb.networking.area), Target::Networking),
            (tb.wireless.as_ref().map(|s| s.area), Target::Wireless),
            (Some(tb.refresh), Target::Refresh),
            (Some(tb.reach), Target::Open(sheets::Kind::Connectivity)),
            (Some(tb.radios), Target::Open(sheets::Kind::Radios)),
            (Some(tb.configure), Target::Configure),
        ];
        if let Some(t) = toolbar_hits
            .into_iter()
            .find_map(|(r, t)| r.filter(|&r| hit(r)).map(|_| t))
        {
            return Some(t);
        }
        if layout.sidebar.bar.is_shown() && hit(layout.sidebar.bar.track) {
            return Some(Target::DeviceThumb);
        }
        if let Some(row) = layout
            .sidebar
            .rows
            .iter()
            .find(|r| hit(r.area.intersect(layout.sidebar.viewport)))
        {
            return Some(Target::Device(row.index));
        }
        if let Some(btn) = layout.detail.actions.iter().find(|b| hit(b.area)) {
            return Some(Target::Action(btn.action));
        }
        let networks = layout.detail.networks.as_ref()?;
        if networks.bar.is_shown() && hit(networks.bar.track) {
            return Some(Target::Thumb);
        }
        if hit(networks.list) {
            for row in &networks.rows {
                if row.edit.is_some_and(hit) {
                    return Some(Target::EditEnterprise(row.index));
                }
                if row.forget.is_some_and(hit) {
                    return Some(Target::Forget(row.index));
                }
                if hit(row.area) {
                    return Some(Target::Network(row.index));
                }
            }
        }
        None
    }

    /// Whether File Explorer is asking which file for the enterprise sheet.
    #[must_use]
    pub fn asking(&self) -> bool {
        self.enterprise
            .as_ref()
            .is_some_and(super::enterprise_ui::Editor::asking)
            || self.configuration_asking()
    }

    #[must_use]
    pub fn pointer_state(&self) -> Option<ButtonState> {
        if self.configuration_open() {
            return self.configuration_pointer_state();
        }
        if self.asking() {
            return None;
        }
        let target = self.hovered()?;
        if !target.is_button() {
            return None;
        }
        Some(
            self.buttons
                .state(&target, Some(&target), self.enabled(target)),
        )
    }

    #[must_use]
    pub fn enabled(&self, target: Target) -> bool {
        if !self
            .moved_controls
            .borrow()
            .enabled(&target, seeddesk_ui::clock::behaviour())
        {
            return false;
        }
        self.available(target)
    }

    fn available(&self, target: Target) -> bool {
        match target {
            Target::Enterprise(control) => {
                self.enterprise.as_ref().is_some_and(|e| e.enabled(control))
            }
            Target::Action(action) => self.can(action),
            Target::Panel(control) => self.panel_enabled(control),
            Target::Open(_) => {
                self.sheet.is_none() && self.enterprise.is_none() && self.sheets.open.is_none()
            }
            Target::Wireless => self.networking() && self.machine.wireless_hardware,
            Target::Forget(_) | Target::EditEnterprise(_) => self.authoritative(),
            Target::Network(index) => {
                self.authoritative()
                    && self
                        .selected_device()
                        .and_then(|device| device.networks.get(index))
                        .is_some_and(|network| !network.active)
            }
            Target::SheetJoin => self
                .sheet
                .as_ref()
                .is_some_and(|sheet| !sheet.busy() && sheet.available && !sheet.field.is_empty()),
            Target::SheetField => self.sheet.as_ref().is_some_and(|sheet| !sheet.busy()),
            _ => true,
        }
    }

    #[must_use]
    pub fn button_state(&self, target: Target) -> ButtonState {
        self.buttons
            .state(&target, self.hovered().as_ref(), self.enabled(target))
    }

    pub fn pointer_moved(&mut self, x: f64, y: f64) {
        if self.asking() {
            return;
        }
        if self.configuration_open() {
            self.configuration_pointer_moved(x, y);
            return;
        }
        let before = self.hovered();
        self.pointer = Some((x, y));
        self.settle_list();
        if self.devices_scroll.held() {
            let side = layout::compute(self).sidebar;
            self.dirty |= self.devices_scroll.drag(side.bar, x, y, side.extent);
            return;
        }
        if self.scroll.held() {
            let layout = layout::compute(self);
            if !self
                .moved_controls
                .borrow()
                .enabled(&Target::Thumb, seeddesk_ui::clock::behaviour())
            {
                return;
            }
            if let Some(networks) = &layout.detail.networks {
                self.dirty |= self.scroll.drag(networks.bar, x, y, networks.extent);
            }
            return;
        }
        if before != self.hovered() {
            self.dirty = true;
        }
    }

    pub fn pointer_left(&mut self) {
        if self.configuration_open() {
            self.configuration_pointer_left();
        }
        if self.pointer.is_none() {
            return;
        }
        self.pointer = None;
        if self.devices_scroll.held() || self.scroll.held() {
            self.dirty = true;
            return;
        }
        self.buttons.cancel();
        self.stable.release();
        self.settle_list();
        self.dirty = true;
    }

    pub fn pressed(&mut self, x: f64, y: f64) {
        if self.asking() {
            return;
        }
        if self.configuration_open() {
            self.configuration_pressed(x, y);
            return;
        }
        self.pointer = Some((x, y));
        self.settle_list();
        let layout = layout::compute(self);
        let target = self.target_in(&layout, x, y);
        if (self.enterprise.is_none()
            && self.sheet.is_none()
            && layout.panel.is_none()
            && layout.inactive.iter().any(|rect| rect.holds(x, y)))
            || !self
                .moved_controls
                .get_mut()
                .press(target.as_ref(), seeddesk_ui::clock::behaviour())
        {
            self.buttons.cancel();
            return;
        }
        // A sheet's button that could not be pressed when the press began is
        // not pressed by it, even if it comes alive before the release.
        if let Some(target @ (Target::Panel(_) | Target::Open(_))) = target {
            if !self.enabled(target) {
                self.buttons.cancel();
                self.dirty = true;
                return;
            }
        }
        let device = self.selected_device();
        let network = target.and_then(|target| match target {
            Target::Network(index) | Target::Forget(index) | Target::EditEnterprise(index) => {
                device?
                    .networks
                    .get(index)
                    .map(|network| network.path.clone())
            }
            _ => None,
        });
        let identity = target.map(|target| HeldPress {
            target,
            device: match target {
                Target::Device(index) => {
                    self.devices().nth(index).map(|device| device.path.clone())
                }
                // A sheet is about the machine or keeps its own target.
                Target::Panel(_) | Target::Open(_) => None,
                _ => device.map(|device| device.path.clone()),
            },
            network,
            networking: self.networking(),
            wireless: self.wireless(),
        });
        self.stable.press(identity);
        if target == Some(Target::DeviceThumb) {
            self.buttons.press(target);
            let side = layout::compute(self).sidebar;
            self.devices_scroll.press(side.bar, x, y, side.extent);
            self.dirty = true;
            return;
        }
        if target == Some(Target::Thumb) {
            self.buttons.press(target);
            let layout = layout::compute(self);
            if let Some(networks) = &layout.detail.networks {
                self.scroll.press(networks.bar, x, y, networks.extent);
            }
            self.dirty = true;
            return;
        }
        if target == Some(Target::SheetField) && self.enabled(Target::SheetField) {
            self.place_caret(x);
        }
        self.buttons.press(target);
        self.dirty = true;
    }

    pub fn released(&mut self, x: f64, y: f64) {
        if self.asking() {
            self.buttons.cancel();
            return;
        }
        if self.configuration_open() {
            self.configuration_released(x, y);
            return;
        }
        self.pointer = Some((x, y));
        self.scroll.release();
        self.devices_scroll.release();
        let target = self.target_at(x, y);
        let activated = self.buttons.release(target.as_ref()).filter(|target| {
            self.moved_controls
                .get_mut()
                .release(target, seeddesk_ui::clock::behaviour())
        });
        let captured = self.stable.release().flatten();
        if let (Some(_), Some(mut captured)) = (activated, captured) {
            let mut present = true;
            if let Some(path) = captured.device {
                let index = self.devices().position(|device| device.path == path);
                if let Some(index) = index {
                    match captured.target {
                        Target::Device(_) => captured.target = Target::Device(index),
                        Target::Action(_)
                        | Target::Network(_)
                        | Target::Forget(_)
                        | Target::EditEnterprise(_) => self.selected = index,
                        _ => {}
                    }
                } else {
                    present = false;
                }
            }
            if let Some(path) = captured.network {
                if let Some(index) = self.selected_device().and_then(|device| {
                    device
                        .networks
                        .iter()
                        .position(|network| network.path == path)
                }) {
                    captured.target = match captured.target {
                        Target::Network(_) => Target::Network(index),
                        Target::Forget(_) => Target::Forget(index),
                        Target::EditEnterprise(_) => Target::EditEnterprise(index),
                        other => other,
                    };
                } else {
                    present = false;
                }
            }
            let stale = matches!(
                captured.target,
                Target::Network(_)
                    | Target::Forget(_)
                    | Target::EditEnterprise(_)
                    | Target::Action(Action::Connect | Action::Disconnect | Action::Scan)
            ) && !self.authoritative();
            if present && stale {
                self.refused(super::configuration_locale::said(
                    "NetworkManager restarted before that press finished, so nothing was changed. Try again once the list has updated.",
                ));
            } else if present {
                match captured.target {
                    Target::Networking => self.set_networking(!captured.networking),
                    Target::Wireless => self.set_wireless(!captured.wireless),
                    other => self.activate(other),
                }
            }
        }
        self.settle_list();
        self.dirty = true;
    }

    fn settle_list(&mut self) {
        // With nothing waiting, the next description decides for itself.
        let Some((next, _, _)) = self.stable.pending() else {
            return;
        };
        let over = self.holds_still(next);
        if let Some((machine, applied, _)) = self.stable.pointer(over) {
            self.adopt(machine, applied);
        }
    }

    pub(crate) fn activate(&mut self, target: Target) {
        if !self.available(target) {
            return;
        }
        match target {
            Target::Enterprise(control) => self.enterprise_activate(control),
            Target::EditEnterprise(index) => self.open_enterprise(index, true),
            Target::Networking => self.set_networking(!self.networking()),
            Target::Wireless => self.set_wireless(!self.wireless()),
            Target::Refresh => self.refresh(),
            Target::Configure => self.open_configuration(),
            Target::Device(index) => self.select(index),
            Target::Action(action) => self.act(action),
            Target::Network(index) => {
                self.focus = Focus::Networks;
                self.network_cursor = index;
                self.join(index);
            }
            Target::Forget(index) => {
                self.focus = Focus::Networks;
                self.network_cursor = index;
                self.forget(index);
            }
            Target::SheetShow => {
                if let Some(sheet) = &mut self.sheet {
                    sheet.toggle();
                }
            }
            Target::SheetJoin => self.join_from_sheet(),
            Target::SheetCancel => {
                self.dismiss_sheet();
            }
            Target::SheetField => self.focus = Focus::Passphrase,
            Target::Open(kind) => self.open_panel(kind),
            Target::Panel(control) => self.panel_activate(control),
            Target::Thumb | Target::DeviceThumb => {}
        }
    }

    fn place_caret(&mut self, x: f64) {
        let layout = layout::compute(self);
        let (Some(sheet), Some(open)) = (&layout.sheet, &mut self.sheet) else {
            return;
        };
        let index = theme::field().index_at(&self.text, &open.field, sheet.text, whole_pixel(x));
        open.field.place_caret(index, false);
        self.focus = Focus::Passphrase;
    }

    pub fn wheel(&mut self, wheel: Wheel) {
        if self.configuration_open() {
            self.configuration_wheel(wheel);
            return;
        }
        let _ = layout::compute(self);
        if self.pointer.is_some_and(|(x, y)| {
            self.moved_controls
                .borrow()
                .blocked_at(seeddesk_ui::clock::behaviour(), |rect| rect.holds(x, y))
        }) {
            return;
        }
        let row = theme::network_row_height();
        if self.sheets.open.is_some() {
            self.panel_wheel(wheel);
            return;
        }
        if self.enterprise.is_some() {
            return;
        }
        let side = layout::compute(self).sidebar;
        if self.sheet.is_none() && self.pointer.is_some_and(|(x, y)| side.area.holds(x, y)) {
            let notch =
                usize::try_from(theme::WHEEL_ROWS * (theme::device_row_height() + 2)).unwrap_or(0);
            self.dirty |= self.devices_scroll.clamp(side.extent)
                | self.devices_scroll.wheel(wheel, notch, 1.0, side.extent);
            return;
        }
        let extent = self.networks_extent();
        let notch = usize::try_from(theme::WHEEL_ROWS * row).unwrap_or(0);
        // A list read again since it was last moved starts from the rows on
        // the window.
        let moved = self.scroll.clamp(extent) | self.scroll.wheel(wheel, notch, 1.0, extent);
        self.dirty |= moved;
    }

    fn networks_extent(&self) -> Extent {
        layout::compute(self)
            .detail
            .networks
            .map_or(Extent::default(), |networks| networks.extent)
    }

    /// Handles a key event; returns whether window state changed and the Wayland loop must repaint.
    pub fn key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        if self.configuration_open() {
            return self.configuration_key(key, modifiers, typed);
        }
        let (press, symbol) = seeddesk_app_widgets::commands::press(key, typed, modifiers);
        if let Some(c) = self.command_table().matching(&press, symbol) {
            let action = c.action;
            return self.run_table_command(action);
        }
        if self.enterprise.is_some() {
            return self.enterprise_key(key, modifiers, typed);
        }
        if self.sheet.is_some() {
            return self.sheet_key(key, modifiers, typed);
        }
        if self.sheets.open.is_some() {
            return self.panel_key(key, modifiers, typed);
        }

        match key {
            Key::Tab => {
                self.move_focus();
                true
            }
            Key::Escape if self.focus == Focus::Networks => {
                self.focus = Focus::Devices;
                self.dirty = true;
                true
            }
            Key::Up | Key::Down | Key::Home | Key::End | Key::PageUp | Key::PageDown => {
                self.move_cursor(key)
            }
            _ => false,
        }
    }

    fn sheet_key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        match key {
            Key::Escape => return self.dismiss_sheet(),
            Key::Enter => {
                self.join_from_sheet();
                return true;
            }
            _ => {}
        }
        if self.sheet.as_ref().is_some_and(Passphrase::busy) {
            return true;
        }
        if let Some(field_key) = text_field_key(key, typed, modifiers) {
            let Some(sheet) = &mut self.sheet else {
                return false;
            };
            return match sheet.field.key(field_key, modifiers) {
                FieldOutcome::Ignored => false,
                FieldOutcome::Edited => {
                    self.dirty = true;
                    true
                }
                FieldOutcome::Command(command) => self.field_command(command),
            };
        }
        if key == Key::Character && !modifiers.control && !modifiers.logo {
            if let (Some(sheet), Some(typed)) = (&mut self.sheet, typed) {
                if sheet.field.insert(typed) {
                    self.dirty = true;
                    return true;
                }
            }
        }
        false
    }

    fn field_command(&mut self, command: TextFieldCommand) -> bool {
        match command {
            // Security invariant: refuse Copy/Cut on the passphrase box so typed secrets cannot be
            // exfiltrated via the clipboard.
            TextFieldCommand::Copy | TextFieldCommand::Cut => {
                self.refused(loc::deferred(
                    "A passphrase cannot be copied out of its box.",
                    &[],
                ));
                true
            }
            TextFieldCommand::Paste => {
                self.effects.push(Effect::RequestPaste);
                false
            }
            TextFieldCommand::Edit(_) | TextFieldCommand::Undo | TextFieldCommand::Redo => false,
        }
    }

    pub fn paste_failed(&mut self, failure: PasteFailure) {
        self.refused(loc::text(match failure {
            PasteFailure::Unreadable => "What is on the clipboard could not be read.",
            PasteFailure::TooLong => "What is on the clipboard is far longer than a passphrase.",
            PasteFailure::Unsuitable => {
                "What is on the clipboard is not text this page can take in."
            }
        }));
    }

    pub fn pasted(&mut self, text: &str) {
        if let Some(editor) = &mut self.enterprise {
            if !editor.pending && !editor.asking() {
                if let Some(i) = editor.focused.and_then(EnterpriseControl::field) {
                    editor.fields[i].insert(text);
                }
            }
            self.dirty = true;
            return;
        }
        if let Some(sheet) = &mut self.sheet {
            if !sheet.busy() && sheet.field.insert(text) {
                self.dirty = true;
            }
        }
    }

    fn move_focus(&mut self) {
        let has_networks = self
            .selected_device()
            .is_some_and(|device| !device.networks.is_empty());
        self.focus = match (self.focus, has_networks) {
            (Focus::Devices, true) => Focus::Networks,
            (Focus::Networks, _) => Focus::Devices,
            (focus, _) => focus,
        };
        self.dirty = true;
    }

    #[cfg(test)]
    pub fn enter(&mut self) -> bool {
        let (press, symbol) =
            seeddesk_app_widgets::commands::press(Key::Enter, None, Default::default());
        let Some(action) = self
            .command_table()
            .matching(&press, symbol)
            .map(|entry| entry.action)
        else {
            return false;
        };
        self.run_table_command(action)
    }

    fn move_cursor(&mut self, key: Key) -> bool {
        match self.focus {
            Focus::Devices => {
                let devices = self.devices().count();
                let side = layout::compute(self).sidebar;
                let stride = usize::try_from(theme::device_row_height() + 2)
                    .unwrap_or(1)
                    .max(1);
                let page = usize::try_from(side.viewport.height).unwrap_or(0) / stride;
                let Some(index) = step(self.selected, devices, key, page).or_else(|| {
                    (devices > 0
                        && matches!(
                            key,
                            Key::Up
                                | Key::Down
                                | Key::Home
                                | Key::End
                                | Key::PageUp
                                | Key::PageDown
                        ))
                    .then_some(self.selected)
                }) else {
                    return false;
                };
                let changed = index != self.selected;
                self.select(index);
                let revealed = self.devices_scroll.reveal(
                    index.saturating_mul(stride),
                    usize::try_from(theme::device_row_height()).unwrap_or(0),
                    side.extent,
                );
                self.dirty |= changed || revealed;
                changed || revealed
            }
            Focus::Networks => {
                let rows = self
                    .selected_device()
                    .map_or(0, |device| device.networks.len());
                let page = self.rows_on_a_page();
                let Some(index) = step(self.network_cursor, rows, key, page) else {
                    return false;
                };
                self.network_cursor = index;
                self.show_cursor();
                self.dirty = true;
                true
            }
            Focus::Passphrase => false,
        }
    }

    fn rows_on_a_page(&self) -> usize {
        let layout = layout::compute(self);
        layout.detail.networks.as_ref().map_or(1, |networks| {
            usize::try_from(networks.list.height / theme::network_row_height())
                .unwrap_or(1)
                .max(1)
        })
    }

    fn show_cursor(&mut self) {
        let row = usize::try_from(theme::network_row_height()).unwrap_or(0);
        let extent = self.networks_extent();
        self.scroll
            .reveal(self.network_cursor.saturating_mul(row), row, extent);
    }

    pub fn draw(&self, canvas: &mut Canvas) {
        if self.configuration_open() {
            // It takes the whole page, so what it hides is never drawn: text
            // under it could otherwise be selected and copied.
            self.configuration_paint(canvas);
            return;
        }
        paint::frame(canvas, self);
        if let Some(editor) = &self.enterprise {
            let hovered = match self.hovered() {
                Some(Target::Enterprise(c)) => Some(c),
                _ => None,
            };
            editor.paint(
                canvas,
                &self.text,
                Rect::new(0, 0, self.width, self.height),
                hovered,
            );
        }
    }
}

fn step(from: usize, count: usize, key: Key, page: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let last = count - 1;
    let moved = match key {
        Key::Up => from.saturating_sub(1),
        Key::Down => (from + 1).min(last),
        Key::Home => 0,
        Key::End => last,
        Key::PageUp => from.saturating_sub(page.max(1)),
        Key::PageDown => (from + page.max(1)).min(last),
        _ => return None,
    };
    (moved != from).then_some(moved)
}

#[cfg(any(test, feature = "test-support"))]
impl App {
    #[must_use]
    pub fn for_test() -> Self {
        Self::new(Text::new().expect("the shared font"))
    }

    #[must_use]
    pub fn asked(&mut self) -> Vec<Command> {
        std::mem::take(&mut self.outbox)
            .into_iter()
            .map(|order| order.command)
            .collect()
    }
}

impl App {
    fn active_enterprise_field(&self) -> Option<(EnterpriseControl, usize)> {
        let editor = self.enterprise.as_ref().filter(|e| !e.asking())?;
        let control = editor.focused.filter(|&c| editor.enabled(c))?;
        Some((control, control.field()?))
    }
}

impl seeddesk_app_widgets::field_input::Host for App {
    fn text_field(&self) -> Option<seeddesk_app_widgets::field_input::View<'_>> {
        if self.configuration_open() {
            return self.configuration_text_field();
        }
        if let Some(editor) = &self.enterprise {
            let (control, index) = self.active_enterprise_field()?;
            let (w, h) = self.size();
            let area = editor
                .layout(&self.text, Rect::new(0, 0, w, h))
                .rows
                .into_iter()
                .find(|r| r.control == control)?
                .area
                .inset_xy(7, 0);
            return Some(theme::field().view(&self.text, &editor.fields[index], area));
        }
        if self.sheets.open.is_some() {
            let (index, area) = self.sim_field_focus()?;
            return Some(theme::field().view(&self.text, &self.sheets.sim.fields[index], area));
        }
        let sheet = self.sheet.as_ref().filter(|s| !s.busy())?;
        let area = layout::compute(self).sheet?.text;
        Some(theme::field().view(&self.text, &sheet.field, area))
    }
    fn text_field_mut(&mut self) -> Option<&mut Field> {
        if self.configuration_open() {
            return self.configuration_text_field_mut();
        }
        if self.enterprise.is_some() {
            let (_, index) = self.active_enterprise_field()?;
            return self.enterprise.as_mut()?.fields.get_mut(index);
        }
        if self.sheets.open.is_some() {
            let (index, _) = self.sim_field_focus()?;
            return self.sim_field(index);
        }
        self.sheet
            .as_mut()
            .filter(|s| !s.busy())
            .map(|s| &mut s.field)
    }
    fn text_field_changed(&mut self) {
        self.dirty = true;
        if self.configuration_open() {
            self.configuration_field_changed();
        }
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        if self.configuration_open() {
            return self.configuration_focus_field_at(x, y);
        }
        let (w, h) = self.size();
        if let Some(editor) = &mut self.enterprise {
            if editor.asking() {
                return false;
            }
            let window = Rect::new(0, 0, w, h);
            if let Some(c) = editor
                .target(&self.text, window, x, y)
                .filter(|c| c.field().is_some() && editor.enabled(*c))
            {
                editor.focused = Some(c);
                return true;
            }
            return false;
        }
        self.sheets.open.is_some() && self.sim_focus_at(x, y)
    }
}

impl App {
    fn command_targets(&self) -> Vec<(Target, String)> {
        let mut targets: Vec<_> = [
            (Target::Networking, "Networking"),
            (Target::Wireless, "Wireless"),
            (Target::Refresh, "Refresh networks"),
            (Target::Action(Action::Connect), "Connect"),
            (Target::Action(Action::Disconnect), "Disconnect"),
            (Target::Action(Action::Scan), "Scan for networks"),
            (Target::Action(Action::Share), "Share Wi-Fi passphrase"),
            (Target::Action(Action::Sim), "Unlock SIM"),
            (
                Target::Open(sheets::Kind::Connectivity),
                "Connectivity and sign-in",
            ),
            (Target::Open(sheets::Kind::Radios), "Airplane mode"),
        ]
        .into_iter()
        .map(|(target, name)| (target, loc::text(name).into()))
        .collect();
        targets.insert(
            3,
            (
                Target::Configure,
                self.configuration
                    .catalog()
                    .text(super::configuration_ui::TITLE),
            ),
        );
        targets.extend(self.devices().enumerate().map(|(i, d)| {
            (
                Target::Device(i),
                loc::format("Select {value}", &[("value", &d.title())]),
            )
        }));
        if let Some(device) = self.selected_device() {
            for (index, net) in device.networks.iter().enumerate() {
                targets.push((
                    Target::Network(index),
                    loc::format("Join {value}", &[("value", &net.name)]),
                ));
                if net.saved.is_some() {
                    targets.push((
                        Target::Forget(index),
                        loc::format("Forget {value}", &[("value", &net.name)]),
                    ));
                    if net.security == Security::Enterprise {
                        targets.push((
                            Target::EditEnterprise(index),
                            loc::format("Edit {value}", &[("value", &net.name)]),
                        ));
                    }
                }
            }
        }
        if self.sheet.is_some() || self.sheets.open.is_some() {
            let laid = layout::compute(self);
            if let Some(sheet) = laid.sheet {
                targets.extend([
                    (Target::SheetShow, sheet.show_label.into()),
                    (Target::SheetJoin, loc::text("Join network").into()),
                    (
                        Target::SheetCancel,
                        loc::text("Cancel joining network").into(),
                    ),
                ]);
            }
            if let Some(panel) = laid.panel {
                targets.extend(
                    panel
                        .commands()
                        .map(|c| (Target::Panel(c), c.label().to_owned())),
                );
            }
        }
        if let Some(editor) = &self.enterprise {
            let laid = editor.layout(&self.text, Rect::new(0, 0, self.width, self.height));
            targets.extend(
                laid.rows
                    .into_iter()
                    .filter(|r| r.control.field().is_none())
                    .map(|r| (Target::Enterprise(r.control), r.label)),
            );
            targets.extend(
                laid.answers
                    .into_iter()
                    .zip(laid.buttons)
                    .map(|(c, b)| (Target::Enterprise(c), b.label.to_owned())),
            );
        }
        targets
    }
    pub fn command_table(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        use seeddesk_app_drawing::icon::Common;
        use seeddesk_app_widgets::commands::{Command, Shortcut, Table};
        // While File Explorer asks which file, nothing of the page's runs:
        // the question is answered there. The saved profiles sheet takes
        // its own keys while it stands in front.
        if self.asking() || self.configuration_open() {
            return Table::new([]);
        }
        let enter = if let Some(editor) = &self.enterprise {
            editor
                .focused
                .filter(|c| c.field().is_none())
                .map(Target::Enterprise)
        } else if self.sheet.is_some() {
            None
        } else if let Some(open) = &self.sheets.open {
            open.focused.map(Target::Panel)
        } else {
            match self.focus {
                Focus::Devices if self.can(Action::Connect) => {
                    Some(Target::Action(Action::Connect))
                }
                Focus::Devices => Some(Target::Action(Action::Disconnect)),
                Focus::Networks => Some(Target::Network(self.network_cursor)),
                Focus::Passphrase => None,
            }
        };
        let mut table = Table::new(self.command_targets().into_iter().enumerate().map(
            |(i, (target, name))| {
                let modal = if self.enterprise.is_some() {
                    matches!(target, Target::Enterprise(_))
                } else if self.sheet.is_some() {
                    matches!(
                        target,
                        Target::SheetShow | Target::SheetJoin | Target::SheetCancel
                    )
                } else if self.sheets.open.is_some() {
                    matches!(target, Target::Panel(_))
                } else {
                    true
                };
                let mut entry = Command::new(i as u32, name, Common::Grip)
                    .enabled(modal && self.available(target));
                if Some(target) == enter {
                    entry = entry.shortcut(Shortcut::named(Key::Enter).any_modifiers());
                    if self.sheet.is_none() {
                        entry = entry.shortcut(Shortcut::named(Key::Space).any_modifiers());
                    }
                }
                match target {
                    Target::Refresh => {
                        entry = entry
                            .shortcut(Shortcut::function(5))
                            .shortcut(Shortcut::letter('r').ctrl())
                    }
                    Target::SheetCancel
                    | Target::Enterprise(EnterpriseControl::Cancel)
                    | Target::Panel(sheets::Control::Close | sheets::Control::Cancel) => {
                        entry = entry.shortcut(Shortcut::named(Key::Escape).any_modifiers())
                    }
                    Target::Forget(index)
                        if self.focus == Focus::Networks
                            && self.sheet.is_none()
                            && self.enterprise.is_none()
                            && self.sheets.open.is_none()
                            && index == self.network_cursor =>
                    {
                        entry = entry.shortcut(Shortcut::named(Key::Delete).any_modifiers())
                    }
                    _ => {}
                }
                entry
            },
        ));
        if self.sheet.is_some() {
            table.commands.push(
                Command::new(10_000, loc::text("Submit passphrase"), Common::Save)
                    .enabled(
                        self.enterprise.is_none()
                            && self
                                .sheet
                                .as_ref()
                                .is_some_and(|s| !s.busy() && s.available),
                    )
                    .shortcut(Shortcut::named(Key::Enter).any_modifiers()),
            );
        }
        table
    }
    pub fn run_table_command(&mut self, action: u32) -> bool {
        if !self.command_table().get(action).is_some_and(|c| c.enabled) {
            return false;
        }
        if action == 10_000 {
            self.join_from_sheet();
            return true;
        }
        let Some((target, _)) = self.command_targets().get(action as usize).cloned() else {
            return false;
        };
        let _ = layout::compute(self);
        if !self.available(target) {
            return false;
        }
        self.activate(target);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{step, Action, App, Effect, Focus, Key, Target};
    use crate::pages::network::client::{Command, Intent, Joined, Profile};
    use crate::pages::network::model::{Machine, Network, Reach, Security, State};
    use crate::pages::network::{fixture, inspect, layout, paint, sheets, theme};
    use crate::service_locale as loc;
    use seeddesk_app_widgets::scroll_view::{ScrollView, Wheel};
    use seeddesk_app_widgets::status_line::Tone;
    use seeddesk_settings_ui::test_support::{rect_centre, CTRL, PLAIN};
    use seeddesk_ui::{ButtonState, TextFieldModifiers};

    const DEV1: &str = "/org/freedesktop/NetworkManager/Devices/1";
    const AP1: &str = "/org/freedesktop/NetworkManager/AccessPoint/1";
    const AP2: &str = "/org/freedesktop/NetworkManager/AccessPoint/2";
    const SAVED1: &str = "/org/freedesktop/NetworkManager/Settings/1";
    const SAVED9: &str = "/org/freedesktop/NetworkManager/Settings/9";

    fn kitchen() -> Profile {
        Profile {
            owner: String::new(),
            path: SAVED1.to_owned(),
            uuid: fixture::KITCHEN_UUID.to_owned(),
        }
    }

    fn accepted(active: &str) -> Joined {
        Joined {
            owner: String::new(),
            saved: SAVED9.to_owned(),
            active: active.to_owned(),
        }
    }

    fn attempting(active: &str, state: State) -> Machine {
        let mut machine = fixture::described();
        machine.activations.push(active.to_owned());
        let radio = &mut machine.devices[0];
        radio.state = state;
        radio.active.as_mut().unwrap().path = active.to_owned();
        machine
    }

    fn window() -> App {
        fixture::window()
    }

    fn window_with(edit: impl FnOnce(&mut Machine)) -> App {
        let mut app = App::for_test();
        let mut machine = fixture::described();
        edit(&mut machine);
        app.describe(machine, 0);
        app
    }

    #[track_caller]
    fn command_id(app: &App, name: &str) -> u32 {
        app.command_table()
            .commands
            .into_iter()
            .find(|e| e.name == name)
            .unwrap()
            .action
    }

    #[track_caller]
    fn forget_button_centre(app: &App) -> (f64, f64) {
        rect_centre(
            layout::compute(app).detail.networks.unwrap().rows[0]
                .forget
                .unwrap(),
        )
    }

    /// Answers the question a Forget asked, which by itself changes nothing.
    #[track_caller]
    fn confirm_forget(app: &mut App) {
        assert!(app.asked().is_empty(), "nothing is forgotten unasked");
        let open = app.sheets.open.as_ref().expect("the question");
        assert_eq!(open.kind, sheets::Kind::Forget);
        assert_eq!(open.focused, Some(sheets::Control::Cancel));
        app.activate(Target::Panel(sheets::Control::Forget));
        assert!(app.sheets.open.is_none());
    }

    #[track_caller]
    fn start_personal_join(app: &mut App, secret: &str) -> u64 {
        app.activate(Target::Network(1));
        app.pasted(secret);
        app.activate(Target::SheetJoin);
        let sequence = app.outbox[0].sequence;
        let _ = app.asked();
        sequence
    }

    /// The machine a moment later: a scan heard one more network and every
    /// order turned round, and the radio went on carrying and dropped off.
    fn later() -> Machine {
        let mut machine = fixture::described();
        machine.reach = Reach::Limited;
        let radio = &mut machine.devices[0];
        radio.state = State::Connecting;
        radio.counters.received += 5_000_000;
        radio.networks.reverse();
        radio.networks.insert(
            0,
            Network {
                path: "/ap/new".into(),
                name: "Newcomer".into(),
                raw_name: b"Newcomer".to_vec(),
                ..Network::default()
            },
        );
        machine.devices.reverse();
        machine
    }

    fn names(app: &App) -> Vec<String> {
        let networks = layout::compute(app).detail.networks.unwrap();
        networks.rows.into_iter().map(|row| row.name_text).collect()
    }

    #[test]
    fn only_a_list_under_the_pointer_holds_the_page_still() {
        let laid = layout::compute(&window());
        let scan = &laid.detail.actions[2];
        assert_eq!(scan.action, Action::Scan);
        for (what, area) in [
            ("the button just pressed", scan.area),
            ("a toolbar button", laid.toolbar.refresh),
            ("what the machine reaches", laid.toolbar.reach),
            ("the facts", laid.detail.facts_panel),
            ("the graph", laid.detail.graph.as_ref().unwrap().area),
            ("the line at the bottom", laid.status),
        ] {
            let mut app = window();
            let (x, y) = rect_centre(area);
            app.pointer_moved(x, y);
            app.pressed(x, y);
            app.released(x, y);
            app.sheets.open = None;
            app.dirty = false;
            app.describe(later(), u64::MAX);
            assert!(app.dirty, "{what}");
            assert_eq!(names(&app)[0], "Newcomer", "{what}");
            assert_eq!(app.machine, later(), "{what}");
            let detail = layout::compute(&app).detail;
            assert!(detail.subtitle_text.contains("Connecting"), "{what}");
        }
    }

    #[test]
    fn a_list_under_the_pointer_keeps_its_rows_while_the_readings_go_on() {
        let laid = layout::compute(&window());
        for (what, area) in [
            (
                "a network",
                laid.detail.networks.as_ref().unwrap().rows[1].area,
            ),
            ("a device", laid.sidebar.rows[0].area),
        ] {
            let mut app = window();
            let (x, y) = rect_centre(area);
            app.pointer_moved(x, y);
            let pointed = app.hovered();
            assert!(pointed.is_some());
            let before = layout::compute(&app);
            let rows = |laid: &layout::Layout| {
                (
                    laid.sidebar.rows.iter().map(|r| r.area).collect::<Vec<_>>(),
                    laid.detail.networks.as_ref().unwrap().rows.clone(),
                )
            };
            let readings = app.traffic.history("wlp2s0").len();
            app.dirty = false;
            app.describe(later(), 0);
            let held = layout::compute(&app);
            assert_eq!(rows(&held), rows(&before), "{what}");
            assert_eq!(app.hovered(), pointed, "{what}");
            assert!(app.dirty, "{what}: the graph is drawn again");
            assert!(app.traffic.history("wlp2s0").len() > readings);
            assert_ne!(
                held.detail.graph.unwrap().received_text,
                before.detail.graph.unwrap().received_text,
                "{what}"
            );
            assert!(held.detail.subtitle_text.contains("Connecting"), "{what}");
            assert_eq!(held.toolbar.reach_text, "No internet", "{what}");

            // Leaving the list for the rest of the page is enough.
            let (x, y) = rect_centre(laid.detail.facts_panel);
            app.pointer_moved(x, y);
            assert_eq!(app.machine, later(), "{what}");
        }
    }

    #[test]
    fn an_address_shows_under_a_held_list_only_where_it_moves_nothing() {
        let mut app = window();
        let laid = layout::compute(&app);
        let (x, y) = rect_centre(laid.detail.networks.as_ref().unwrap().rows[1].area);
        app.pointer_moved(x, y);
        let mut machine = fixture::described();
        machine.devices[0].ipv4.gateway = "192.168.1.254".into();
        app.describe(machine.clone(), 0);
        assert_eq!(app.machine.devices[0].ipv4.gateway, "192.168.1.254");

        // Enough of them to need rows of their own wait for the pointer.
        let shown = app.machine.devices[0].clone();
        app.machine.devices[0].ipv6.gateway.clear();
        machine.devices[0].ipv4.gateway = "192.168.1.253".into();
        machine.devices[0].ipv6.gateway = "fe80::1".into();
        machine.devices[0].driver.clear();
        app.machine.devices[0].driver.clear();
        app.machine.devices[0].hardware_address.clear();
        app.machine.devices[0].mtu = 0;
        let before = layout::compute(&app).detail.networks.unwrap().list;
        app.describe(machine, 0);
        assert_eq!(layout::compute(&app).detail.networks.unwrap().list, before);
        assert_eq!(app.machine.devices[0].ipv4, shown.ipv4);
    }

    #[test]
    fn a_button_never_turns_to_another_device_under_the_pointer() {
        let mut app = window();
        let laid = layout::compute(&app);
        let (x, y) = rect_centre(laid.detail.actions[1].area);
        app.pointer_moved(x, y);
        assert_eq!(app.hovered(), Some(Target::Action(Action::Disconnect)));
        let mut machine = fixture::described();
        machine.devices.retain(|device| device.path != DEV1);
        app.describe(machine.clone(), 0);
        assert_eq!(
            app.selected_device().map(|device| device.path.as_str()),
            Some(DEV1),
            "the button is still about the device that went"
        );
        let (x, y) = rect_centre(laid.detail.facts_panel);
        app.pointer_moved(x, y);
        assert_eq!(app.machine, machine);
    }

    #[test]
    fn the_first_networks_replace_the_words_under_a_resting_pointer() {
        let mut app = window_with(|machine| machine.devices[0].networks.clear());
        app.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        let (x, y) = rect_centre(layout::compute(&app).detail.networks.unwrap().list);
        app.pointer_moved(x, y);
        app.describe(fixture::described(), 0);
        assert_eq!(names(&app).len(), 3);
        // From here on there are rows to keep still.
        app.describe(later(), 0);
        assert_eq!(names(&app).len(), 3);
    }

    #[test]
    fn a_scan_that_fills_the_list_moves_no_button_sideways() {
        let buttons = |app: &App| {
            let networks = layout::compute(app).detail.networks.unwrap();
            let row = &networks.rows[0];
            (networks.bar.is_shown(), row.area, row.forget)
        };
        let mut app = window();
        let (shown, area, forget) = buttons(&app);
        assert!(!shown && forget.is_some());
        app.describe(crowded().machine, 0);
        assert_eq!(buttons(&app), (true, area, forget));
    }

    #[test]
    fn profiles_and_settings_leaves_none_of_the_page_under_it_to_copy() {
        use seeddesk_app_drawing::shown_text;
        use seeddesk_settings_ui::test_support::Frame;
        let shown = |app: &App| -> Vec<String> {
            let (width, height) = app.size();
            let (frame, shown) = shown_text::recording(Vec::new(), (1, (width, height)), || {
                Frame::render(width, height, 1, |canvas| app.draw(canvas))
            });
            frame.keep(seeddesk_app_media::frame_png::keep);
            shown.lines().iter().map(|l| l.text.to_string()).collect()
        };
        let mut app = window();
        let under = ["192.168.1.24/24", "Neighbour", "Devices", "Disconnect"];
        let before = shown(&app);
        for words in under {
            assert!(
                before.iter().any(|line| line == words),
                "{words}: {before:?}"
            );
        }
        app.activate(Target::Configure);
        let over = shown(&app);
        assert!(!over.is_empty());
        for words in under {
            assert!(!over.iter().any(|line| line == words), "{words}: {over:?}");
        }
        app.close_configuration();
        assert_eq!(shown(&app), before);
    }

    fn crowded() -> App {
        let mut app = window_with(|machine| {
            let radio = machine
                .devices
                .iter_mut()
                .find(|d| !d.networks.is_empty())
                .expect("a radio that hears networks");
            let template = Network {
                active: false,
                saved: None,
                ..radio.networks[0].clone()
            };
            for at in 0..30 {
                let name = format!("Network {at:02}");
                radio.networks.push(Network {
                    path: format!("/scan/{at}"),
                    raw_name: name.clone().into_bytes(),
                    name,
                    ..template.clone()
                });
            }
        });
        app.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        let radio = app
            .devices()
            .position(|d| !d.networks.is_empty())
            .expect("the radio is listed");
        app.select(radio);
        app
    }

    #[test]
    fn joining_enhanced_open_needs_no_password_and_preserves_owe() {
        let mut app = window_with(|m| m.devices[0].networks[2].security = Security::Owe);
        app.activate(Target::Network(2));
        assert!(app.sheet.is_none());
        assert!(
            matches!(app.asked().as_slice(), [Command::Join { security: Security::Owe, secret, .. }] if secret.is_empty())
        );
    }

    #[test]
    fn a_paste_that_brought_nothing_says_why() {
        use seeddesk_app_widgets::field_input::PasteFailure;
        for (failure, words) in [
            (PasteFailure::Unreadable, "could not be read"),
            (PasteFailure::TooLong, "far longer than a passphrase"),
            (PasteFailure::Unsuitable, "not text"),
        ] {
            let mut app = window();
            app.paste_failed(failure);
            assert_eq!(app.status().tone, Tone::Trouble, "{failure:?}");
            assert!(
                app.status().text.contains(words),
                "{failure:?}: {}",
                app.status().text
            );
        }
    }

    #[test]
    fn crowded_devices_scroll_independently_and_keyboard_reveals_even_the_same_row() {
        let mut app = window();
        let mut machine = fixture::crowded_devices(40);
        app.describe(machine.clone(), 0);
        let side = layout::compute(&app).sidebar;
        assert!(side.bar.is_shown());
        let stride = usize::try_from(theme::device_row_height() + 2).unwrap();
        let page = usize::try_from(side.viewport.height).unwrap() / stride;
        assert!(app.move_cursor(Key::PageDown));
        assert_eq!(app.selected, page);
        assert!(app.move_cursor(Key::End));
        assert_eq!(app.selected, 39);
        let last = layout::compute(&app).sidebar;
        assert!(last
            .rows
            .iter()
            .any(|row| row.index == 39 && row.area.intersect(last.viewport) == row.area));
        let network_offset = app.scroll.offset();
        app.pointer_moved(
            f64::from(side.viewport.x + 1),
            f64::from(side.viewport.y + 1),
        );
        app.wheel(Wheel::notches(i32::MIN));
        assert_eq!(app.devices_scroll.offset(), 0);
        assert_eq!(app.scroll.offset(), network_offset);
        assert!(app.move_cursor(Key::End), "same selection still reveals");
        assert!(app.devices_scroll.offset() > 0);
        app.devices_scroll.reset();
        let side = layout::compute(&app).sidebar;
        let (x, y) = (
            f64::from(side.bar.track.x + 1),
            f64::from(side.bar.track.bottom() - 1),
        );
        assert_eq!(app.target_at(x, y), Some(Target::DeviceThumb));
        app.pressed(x, y);
        assert_eq!(app.devices_scroll.offset(), side.extent.furthest());
        app.pointer_left();
        app.pointer_moved(x, -200.0);
        assert_eq!(app.devices_scroll.offset(), 0, "held thumb follows outside");
        app.released(x, -200.0);
        assert!(!app.devices_scroll.held());
        app.pointer_left();
        app.devices_scroll = ScrollView::at(17);
        let partial = layout::compute(&app).sidebar;
        let row = &partial.rows[0];
        assert!(row.area.y < partial.viewport.y);
        assert!(!matches!(
            app.target_at(f64::from(row.area.x + 1), f64::from(row.area.y + 1)),
            Some(Target::Device(_))
        ));
        let clipped = row.area.intersect(partial.viewport);
        let payload =
            inspect::payload(&app, f64::from(clipped.x + 1), f64::from(clipped.y + 1)).unwrap();
        assert!(payload.nodes.iter().any(|n| n.role == "list-item"
            && n.region
                .spans
                .iter()
                .all(|s| s.rectangle.y >= partial.viewport.y * 1024)));
        app.devices_scroll = ScrollView::at(300);
        app.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT + 10);
        assert_eq!(
            app.devices_scroll.offset(),
            300,
            "resize clamps without revealing"
        );
        machine.devices.truncate(2);
        app.describe(machine, 0);
        assert_eq!(
            app.devices_scroll.offset(),
            0,
            "removal clamps the smaller list"
        );
        assert_eq!(
            layout::compute(&app).sidebar.viewport.width,
            side.viewport.width,
            "reserved gutter never changes"
        );
    }

    #[test]
    fn the_machine_talking_to_itself_is_not_a_device_to_switch() {
        let app = window();
        let names: Vec<_> = app.devices().map(|d| d.interface.as_str()).collect();
        assert_eq!(names, vec!["wlp2s0", "enp1s0"]);
    }

    #[test]
    fn disconnecting_a_device_asks_for_that_device_and_nothing_else() {
        let mut app = window();
        assert!(app.can(Action::Disconnect));
        assert!(!app.can(Action::Connect), "it is already connected");
        app.activate(Target::Action(Action::Disconnect));
        assert_eq!(
            app.asked(),
            vec![Command::Disconnect {
                owner: String::new(),
                device: DEV1.into()
            }]
        );
    }

    #[test]
    fn connecting_a_device_brings_up_the_network_it_has_stored() {
        let mut app = window_with(|m| {
            let radio = &mut m.devices[0];
            radio.state = State::Disconnected;
            radio.active = None;
            radio.networks.iter_mut().for_each(|n| n.active = false);
        });
        assert!(app.can(Action::Connect));
        app.activate(Target::Action(Action::Connect));
        assert_eq!(
            app.asked(),
            vec![Command::Connect {
                device: DEV1.into(),
                profile: kitchen(),
                intent: Intent::Infrastructure {
                    access_point: AP1.into(),
                    ssid: b"Kitchen".to_vec(),
                    key_management: "wpa-psk".into(),
                },
            }]
        );
    }

    #[test]
    fn a_button_that_would_do_nothing_does_nothing_when_it_is_pressed() {
        let mut app = window();
        app.activate(Target::Action(Action::Connect));
        assert!(app.asked().is_empty(), "it is already connected");
        app.select(1);
        assert!(
            !app.can(Action::Connect),
            "a socket with no stored connection has nothing to bring up"
        );
        assert!(!app.can(Action::Disconnect));
        assert!(!app.can(Action::Scan), "a cable is not scanned for");
    }

    #[test]
    fn joining_a_stored_network_needs_nothing_typed() {
        let mut app = window();
        app.activate(Target::Network(0));
        assert!(
            app.asked().is_empty(),
            "the network it is already on is not joined again"
        );
        let mut machine = fixture::described();
        machine.devices[0].networks[2].saved = machine.devices[0].networks[0].saved.clone();
        let shown = machine.devices[0].networks[2].clone();
        app.describe(machine, 0);
        app.activate(Target::Network(2));
        assert_eq!(
            app.asked(),
            vec![Command::Connect {
                device: DEV1.into(),
                profile: kitchen(),
                intent: Intent::Infrastructure {
                    access_point: shown.path,
                    ssid: shown.raw_name,
                    key_management: "wpa-psk".into(),
                },
            }]
        );
        assert!(app.sheet.is_none());
    }

    #[test]
    fn joining_an_open_network_needs_nothing_typed_either() {
        let mut app = window();
        app.activate(Target::Network(2));
        assert!(app.sheet.is_none(), "an open network asks for nothing");
        assert!(matches!(
            app.asked().as_slice(),
            [Command::Join {
                security: Security::Open,
                ..
            }]
        ));
    }

    #[test]
    fn command_dispatch_keeps_passphrase_validation_and_blocks_actions_behind_the_sheet() {
        let mut app = window();
        let refresh = command_id(&app, "Refresh networks");
        app.activate(Target::Network(1));
        assert!(!app.command_table().get(refresh).unwrap().enabled);
        assert!(!app.run_table_command(refresh));
        assert!(!app.enabled(Target::SheetJoin));
        assert!(app.key(Key::Enter, PLAIN, None));
        assert!(app.asked().is_empty());
        assert!(app.sheet.is_some(), "a missing passphrase stays editable");
        assert_eq!(app.status().tone, Tone::Trouble);
        app.key(Key::Character, PLAIN, Some("secret"));
        let submit = command_id(&app, "Submit passphrase");
        assert!(app.run_table_command(submit));
        assert!(app.sheet.as_ref().unwrap().pending.is_some());
        assert!(
            matches!(app.asked().as_slice(), [Command::Join { secret, .. }] if secret == "secret")
        );
        let sequence = app.sheet.as_ref().unwrap().pending.unwrap();
        app.join_finished(sequence, Ok(accepted("/active/9")));
        assert!(
            !app.run_table_command(submit),
            "a sheet waiting for authentication submits nothing more"
        );
        app.describe(attempting("/active/9", State::Connected), 0);
        assert!(app.sheet.is_none());
        assert!(
            !app.run_table_command(submit),
            "a closed sheet owns no command"
        );
    }

    #[test]
    fn joining_a_secured_network_asks_for_the_passphrase_first() {
        let mut app = window();
        app.activate(Target::Network(1));
        assert!(app.asked().is_empty(), "nothing is asked for yet");
        let sheet = app.sheet.as_ref().expect("the sheet");
        assert_eq!(sheet.network_name, "Neighbour");
        assert_eq!(sheet.security, Security::Wpa2);
        assert!(sheet.field.is_secret(), "a passphrase is not shown");
        assert_eq!(app.focus, Focus::Passphrase);

        assert!(!app.enabled(Target::SheetJoin), "nothing has been typed");
        app.key(Key::Character, PLAIN, Some("hunter2"));
        assert!(app.enabled(Target::SheetJoin));
        app.activate(Target::SheetJoin);
        assert_eq!(
            app.asked(),
            vec![Command::Join {
                owner: String::new(),
                device: DEV1.into(),
                access_point: AP2.into(),
                name: "Neighbour".into(),
                ssid: b"Neighbour".to_vec(),
                security: Security::Wpa2,
                secret: "hunter2".into(),
            }]
        );
        let sequence = app.sheet.as_ref().unwrap().pending.unwrap();
        app.join_finished(sequence, Ok(accepted("/active/9")));
        assert!(app.sheet.is_some(), "accepting a join is not joining");
        app.describe(attempting("/active/9", State::Connected), 0);
        assert!(app.sheet.is_none());
    }

    #[test]
    fn the_passphrase_can_be_shown_and_hidden_without_losing_what_was_typed() {
        let mut app = window();
        app.activate(Target::Network(1));
        app.key(Key::Character, PLAIN, Some("secret"));
        app.activate(Target::SheetShow);
        let sheet = app.sheet.as_ref().expect("the sheet");
        assert!(sheet.visible);
        assert!(!sheet.field.is_secret());
        assert!(sheet.field.is_sensitive());
        assert!(sheet.field.inventory_value().is_none());
        assert_eq!(sheet.field.text(), "secret");
        app.activate(Target::SheetShow);
        let sheet = app.sheet.as_ref().expect("the sheet");
        assert!(sheet.field.is_secret());
        assert!(sheet.field.is_sensitive());
        assert_eq!(sheet.field.text(), "secret");
    }

    #[test]
    fn a_passphrase_is_never_handed_out_of_its_box() {
        let mut app = window();
        app.activate(Target::Network(1));
        app.key(Key::Character, PLAIN, Some("secret"));
        app.key(Key::Character, CTRL, Some("c"));
        app.sheet.as_mut().unwrap().field.select_all();
        app.activate(Target::SheetShow);
        let field = &mut app.sheet.as_mut().unwrap().field;
        assert!(field.copy_selection().is_none());
        assert!(field.inventory_value().is_none());
        let mut input = seeddesk_app_widgets::field_input::Input::new(
            seeddesk_app_widgets::field_input::Clipboard::in_process(),
        );
        input.clipboard.serial(1);
        assert!(input.clipboard.copy("sentinel".into()));
        input.focus(&mut app, true);
        assert!(input.key(&mut app, 0x63, None, CTRL));
        assert!(input.key(&mut app, 0x78, None, CTRL));
        assert_eq!(
            input.clipboard.held("text/plain").unwrap().as_ref(),
            b"sentinel"
        );
        assert_eq!(app.sheet.as_ref().unwrap().field.text(), "secret");
        assert!(app.effects.is_empty());
    }

    #[test]
    fn a_failed_join_retains_the_exact_sheet_and_only_its_reply_can_finish_it() {
        let Some(_environment) = seeddesk_app_storage::test_support::isolated_test(
            "a_failed_join_retains_the_exact_sheet_and_only_its_reply_can_finish_it",
        ) else {
            return;
        };
        seeddesk_settings_ui::test_support::install_frozen_clock();
        let mut app = window();
        app.activate(Target::Network(1));
        app.pasted("exact secret");
        app.activate(Target::SheetShow);
        let before = layout::compute(&app).sheet.unwrap();
        app.activate(Target::SheetJoin);
        let sequence = app.outbox[0].sequence;
        app.activate(Target::SheetJoin);
        app.key(Key::Enter, PLAIN, None);
        assert!(!app.run_table_command(10_000));
        app.pasted("late paste");
        app.key(Key::Character, PLAIN, Some("late typing"));
        assert_eq!(app.outbox.len(), 1);
        assert_eq!(app.sheet.as_ref().unwrap().field.text(), "exact secret");
        app.refused("unrelated");
        app.join_finished(sequence + 1, Ok(accepted("/active/9")));
        assert!(app.sheet.as_ref().unwrap().pending.is_some());
        app.join_finished(sequence, Err("A long refusal. ".repeat(40).into()));
        let after = layout::compute(&app).sheet.unwrap();
        assert_eq!(before.field, after.field);
        assert_eq!(before.show, after.show);
        assert_eq!(before.join(), after.join());
        assert_eq!(before.cancel(), after.cancel());
        assert!(app.sheet.as_ref().unwrap().visible);
        assert_eq!(app.sheet.as_ref().unwrap().field.text(), "exact secret");
        assert!(app.enabled(Target::SheetJoin));
        app.activate(Target::SheetJoin);
        let retry = app.outbox[1].sequence;
        app.gone("lost");
        assert!(!app.enabled(Target::SheetJoin));
        app.join_finished(retry, Err("uncertain".into()));
        assert!(app.sheet.is_some());
        app.describe(fixture::described(), retry);
        assert!(app.enabled(Target::SheetJoin));
        let _ = layout::compute(&app);
        assert!(
            app.enabled(Target::Network(1)),
            "a restored description starts with usable rows"
        );
        app.activate(Target::SheetCancel);
        assert!(app.enabled(Target::Network(1)));
        app.activate(Target::Network(1));
        app.pasted("new secret");
        app.join_finished(retry, Ok(accepted("/active/9")));
        assert_eq!(app.sheet.as_ref().unwrap().field.text(), "new secret");
        app.activate(Target::SheetJoin);
        let current = app.outbox.last().unwrap().sequence;
        app.join_finished(current, Ok(accepted("/active/10")));
        app.describe(attempting("/active/10", State::Connected), 0);
        assert!(app.sheet.is_none());
    }

    #[test]
    fn a_passphrase_may_be_pasted_because_nobody_remembers_one() {
        let mut app = window();
        app.activate(Target::Network(1));
        app.key(Key::Character, CTRL, Some("v"));
        assert_eq!(app.effects, vec![Effect::RequestPaste]);
        app.pasted("from the clipboard");
        assert_eq!(
            app.sheet.as_ref().expect("the sheet").field.text(),
            "from the clipboard"
        );
    }

    #[test]
    fn a_network_that_never_says_its_name_cannot_be_joined_from_the_list() {
        let mut app = window_with(|m| {
            let hidden = &mut m.devices[0].networks[1];
            hidden.raw_name.clear();
            hidden.name = "Hidden network".into();
        });
        app.activate(Target::Network(1));
        assert!(app.sheet.is_none());
        assert!(app.asked().is_empty());
        assert_eq!(app.status().tone, Tone::Trouble);
        assert!(app.status().text.contains("does not say its name"));
    }

    #[test]
    fn a_network_that_asks_for_an_account_says_so_rather_than_asking_for_a_word() {
        let mut app = window_with(|m| m.devices[0].networks[1].security = Security::Enterprise);
        app.activate(Target::Network(1));
        assert!(app.sheet.is_none());
        assert!(app.enterprise.is_some());
        assert!(app.asked().is_empty());
    }

    #[test]
    fn an_empty_passphrase_is_refused_by_the_window_rather_than_by_the_machine() {
        let mut app = window();
        app.activate(Target::Network(1));
        assert!(!app.enabled(Target::SheetJoin));
        app.activate(Target::SheetJoin);
        assert!(app.sheet.is_some(), "the sheet stays open");
        assert!(app.asked().is_empty());
        assert_eq!(app.status().tone, Tone::Quiet, "a dead button says nothing");
        // Enter is the way past a dead button, and that is answered in words.
        assert!(app.key(Key::Enter, PLAIN, None));
        assert!(app.sheet.is_some());
        assert!(app.asked().is_empty());
        assert_eq!(app.status().tone, Tone::Trouble);
        assert!(app.status().text.contains("without a passphrase"));
    }

    #[test]
    fn escape_closes_the_sheet_and_asks_for_nothing() {
        let Some(_environment) = seeddesk_app_storage::test_support::isolated_test(
            "escape_closes_the_sheet_and_asks_for_nothing",
        ) else {
            return;
        };
        seeddesk_settings_ui::test_support::install_frozen_clock();
        let mut app = window();
        app.activate(Target::Network(1));
        let _ = layout::compute(&app);
        app.gone("temporarily unavailable");
        let _ = layout::compute(&app);
        app.describe(fixture::described(), 0);
        let _ = layout::compute(&app);
        assert!(
            app.enabled(Target::Network(1)),
            "a restored description starts with usable rows"
        );
        assert!(app.key(Key::Escape, PLAIN, None));
        assert!(app.enabled(Target::Network(1)));
        assert!(app.sheet.is_none());
        assert!(app.asked().is_empty());
        assert_eq!(app.focus, Focus::Networks);
    }

    #[test]
    fn a_clipped_forget_button_cannot_be_pressed_over_the_list_heading() {
        let mut app = crowded();
        app.wheel(Wheel::pixels(f64::from(theme::network_row_height() - 8)));
        let networks = layout::compute(&app).detail.networks.unwrap();
        let button = networks.rows[0].forget.expect("the saved network");
        let (x, y) = (f64::from(button.centre_x()), f64::from(networks.list.y - 1));
        assert!(
            button.holds(x, y),
            "the unclipped button reaches the heading"
        );
        assert!(!networks.list.holds(x, y));
        assert_eq!(app.target_at(x, y), None);
        app.pressed(x, y);
        assert!(app.buttons.armed().is_none());
        app.released(x, y);
        assert!(app.asked().is_empty(), "no invisible control was activated");
    }

    #[test]
    fn forgetting_a_network_forgets_the_stored_connection_behind_it() {
        let mut app = window();
        app.activate(Target::Forget(0));
        confirm_forget(&mut app);
        assert_eq!(app.asked(), vec![Command::Forget { profile: kitchen() }]);
        app.activate(Target::Forget(2));
        assert!(
            app.sheets.open.is_none() && app.asked().is_empty(),
            "a network nobody has joined has nothing to forget"
        );
    }

    #[test]
    fn forget_asks_first_and_every_way_out_but_its_own_button_keeps_the_network() {
        for enterprise in [false, true] {
            let mut app = window_with(|machine| {
                if enterprise {
                    let network = &mut machine.devices[0].networks[0];
                    network.security = Security::Enterprise;
                    network.saved.as_mut().unwrap().key_management = "wpa-eap".into();
                }
            });
            app.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
            app.activate(Target::Forget(0));
            let panel = layout::compute(&app).panel.unwrap();
            assert_eq!(panel.title, "Forget Kitchen?");
            let labels: Vec<_> = panel.buttons.iter().map(|button| button.label).collect();
            assert_eq!(labels, ["Cancel", "Forget"]);
            let (width, height) = app.size();
            seeddesk_settings_ui::test_support::Frame::render(width, height, 1, |canvas| {
                app.draw(canvas);
            })
            .keep(seeddesk_app_media::frame_png::keep);

            // Enter answers with the button the question starts on.
            app.key(Key::Enter, PLAIN, None);
            assert!(app.sheets.open.is_none());
            app.activate(Target::Forget(0));
            app.key(Key::Escape, PLAIN, None);
            assert!(app.sheets.open.is_none());
            app.activate(Target::Forget(0));
            app.page_hidden();
            assert!(app.sheets.open.is_none());
            assert!(app.asked().is_empty(), "the network is kept");

            // The button itself, by pointer.
            app.activate(Target::Forget(0));
            let panel = layout::compute(&app).panel.unwrap();
            let (x, y) = rect_centre(panel.frame.buttons[1]);
            app.pressed(x, y);
            app.released(x, y);
            assert_eq!(app.asked(), vec![Command::Forget { profile: kitchen() }]);
        }
        loc::in_language(seeddesk_locale::Language::German, || {
            let mut app = window();
            app.activate(Target::Forget(0));
            let panel = layout::compute(&app).panel.unwrap();
            assert_eq!(panel.title, "Kitchen vergessen?");
            assert!(panel.message.starts_with("Dadurch wird das gespeicherte"));
        });
    }

    #[test]
    fn a_forget_question_cannot_reach_a_profile_of_a_restarted_manager() {
        let mut machine = fixture::described();
        machine.manager_owner = ":1.5".into();
        let mut app = App::for_test();
        app.describe(machine.clone(), 0);
        app.activate(Target::Forget(0));
        assert!(app.enabled(Target::Panel(sheets::Control::Forget)));
        machine.manager_owner = ":1.9".into();
        app.absorb(machine, 0, std::time::Instant::now());
        assert!(!app.enabled(Target::Panel(sheets::Control::Forget)));
        app.activate(Target::Panel(sheets::Control::Forget));
        assert!(app.asked().is_empty());
        app.activate(Target::Panel(sheets::Control::Cancel));
        assert!(app.sheets.open.is_none());
    }

    #[test]
    fn a_held_forget_keeps_its_saved_network_and_layout_when_networks_reorder() {
        let mut app = window();
        let mut machine = app.machine.clone();
        let mut other = machine.devices[0].networks[0].saved.clone().unwrap();
        other.path = "/org/freedesktop/NetworkManager/Settings/2".into();
        machine.devices[0].networks[1].saved = Some(other.clone());
        let now = std::time::Instant::now();
        app.absorb(machine.clone(), 0, now);
        let (x, y) = forget_button_centre(&app);
        app.pressed(x, y);
        assert_eq!(app.buttons.armed(), Some(&Target::Forget(0)));

        machine.devices[0].networks.swap(0, 1);
        app.absorb(machine, 0, now);
        assert_eq!(app.target_at(x, y), Some(Target::Forget(0)));
        assert_eq!(app.buttons.armed(), Some(&Target::Forget(0)));
        app.released(x, y);
        confirm_forget(&mut app);
        assert_eq!(app.asked(), vec![Command::Forget { profile: kitchen() }]);
        app.pointer_left();
        app.pressed(x, y);
        app.released(x, y);
        confirm_forget(&mut app);
        assert_eq!(
            app.asked(),
            vec![Command::Forget {
                profile: Profile {
                    path: other.path,
                    ..kitchen()
                }
            }],
            "a fresh press may forget the replacement profile"
        );
    }

    #[test]
    fn a_held_forget_keeps_the_original_identity_when_its_profile_or_row_disappears() {
        for gone in 0..3 {
            let mut app = window();
            let (x, y) = forget_button_centre(&app);
            app.pressed(x, y);
            assert_eq!(app.buttons.armed(), Some(&Target::Forget(0)));
            let mut machine = app.machine.clone();
            match gone {
                0 => machine.devices[0].networks[0].saved = None,
                1 => machine.devices[0].networks.clear(),
                _ => machine.devices.clear(),
            }
            app.absorb(machine, 0, std::time::Instant::now());
            assert_eq!(
                app.buttons.armed(),
                Some(&Target::Forget(0)),
                "disappearance {gone}"
            );
            app.released(x, y);
            confirm_forget(&mut app);
            assert_eq!(app.asked(), vec![Command::Forget { profile: kitchen() }]);
            app.pointer_left();
        }
    }

    #[test]
    fn a_held_forget_survives_updates_to_the_same_saved_profile() {
        let mut app = window();
        let (x, y) = forget_button_centre(&app);
        app.pressed(x, y);
        let mut machine = app.machine.clone();
        machine.devices[0].networks[0].strength = 20;
        machine.devices[0].networks[0].path = "/another/access-point".into();
        app.absorb(machine, 0, std::time::Instant::now());
        assert_eq!(app.buttons.armed(), Some(&Target::Forget(0)));
        app.released(x, y);
        confirm_forget(&mut app);
        assert_eq!(app.asked(), vec![Command::Forget { profile: kitchen() }]);
    }

    #[test]
    fn a_switch_shows_where_it_was_put_until_the_machine_says_so_itself() {
        let mut app = window();
        assert!(app.networking());
        app.activate(Target::Networking);
        assert!(!app.networking(), "the switch answers the press");
        assert_eq!(app.asked(), vec![Command::Networking(false)]);
        // A description asked for before the order was carried out does not
        // put the switch back.
        app.describe(fixture::described(), 0);
        assert!(!app.networking());
        app.describe(fixture::described(), 1);
        assert!(app.networking());
    }

    #[test]
    fn the_radio_switch_is_dead_while_networking_itself_is_off() {
        let mut app = window();
        app.activate(Target::Networking);
        assert!(!app.enabled(Target::Wireless));
        app.activate(Target::Wireless);
        assert!(
            app.asked().len() == 1,
            "only the networking switch was carried out"
        );
    }

    #[test]
    fn a_radio_switched_off_in_hardware_cannot_be_switched_on_here() {
        let app = window_with(|m| {
            m.wireless_hardware = false;
            m.wireless = false;
        });
        assert!(!app.enabled(Target::Wireless));
    }

    #[test]
    fn scanning_says_it_is_looking_and_then_stops_saying_it() {
        let mut app = window();
        assert!(!app.scanning());
        app.activate(Target::Action(Action::Scan));
        assert!(app.scanning());
        assert_eq!(
            app.asked(),
            vec![Command::Scan {
                owner: String::new(),
                device: DEV1.into()
            }]
        );
    }

    #[test]
    fn the_keyboard_reaches_both_lists_and_the_things_in_them() {
        let mut app = window();
        assert_eq!(app.focus, Focus::Devices);
        assert!(app.key(Key::Down, PLAIN, None));
        assert_eq!(app.selected_index(), 1);
        assert!(!app.key(Key::Down, PLAIN, None), "there is no third device");
        assert!(app.key(Key::Up, PLAIN, None));
        assert_eq!(app.selected_index(), 0);

        assert!(app.key(Key::Tab, PLAIN, None));
        assert_eq!(app.focus, Focus::Networks);
        assert!(app.key(Key::Down, PLAIN, None));
        assert_eq!(app.network_cursor, 1);
        assert!(app.key(Key::End, PLAIN, None));
        assert_eq!(app.network_cursor, 2);
        assert!(app.key(Key::Home, PLAIN, None));
        assert_eq!(app.network_cursor, 0);
        assert!(app.key(Key::Escape, PLAIN, None));
        assert_eq!(app.focus, Focus::Devices);
    }

    #[test]
    fn enter_on_the_sidebar_does_whichever_of_the_two_buttons_is_live() {
        let mut app = window();
        assert!(app.enter());
        assert_eq!(
            app.asked(),
            vec![Command::Disconnect {
                owner: String::new(),
                device: DEV1.into()
            }],
            "a connected device is disconnected"
        );
        app.select(1);
        assert!(!app.enter(), "a socket with nothing to do does nothing");
    }

    #[test]
    fn space_presses_whatever_enter_would() {
        let mut app = window();
        assert!(app.key(Key::Character, PLAIN, Some(" ")));
        assert_eq!(app.asked().len(), 1);
    }

    #[test]
    fn the_refresh_key_asks_the_machine_again() {
        let mut app = window();
        assert!(app.key(Key::F5, PLAIN, None));
        assert_eq!(app.asked(), vec![Command::Reread]);
        assert!(app.key(Key::Character, CTRL, Some("r")));
        assert_eq!(app.asked(), vec![Command::Reread]);
    }

    #[test]
    fn a_press_and_a_release_on_the_same_control_is_what_carries_it_out() {
        let mut app = window();
        let (x, y) = rect_centre(layout::compute(&app).toolbar.refresh);
        app.pointer_moved(x, y);
        assert_eq!(app.hovered(), Some(Target::Refresh));
        assert_eq!(app.pointer_state(), Some(ButtonState::Hovered));
        app.pressed(x, y);
        assert_eq!(app.button_state(Target::Refresh), ButtonState::Pressed);
        app.released(x, y);
        assert_eq!(app.asked(), vec![Command::Reread]);

        app.pressed(x, y);
        app.released(0.0, f64::from(theme::INITIAL_HEIGHT - 1));
        assert!(app.asked().is_empty());
    }

    #[test]
    fn a_row_that_only_moves_the_selection_is_not_offered_a_pointing_hand() {
        let mut app = window();
        let (x, y) = rect_centre(layout::compute(&app).sidebar.rows[1].area);
        app.pointer_moved(x, y);
        assert_eq!(app.hovered(), Some(Target::Device(1)));
        assert_eq!(app.pointer_state(), None);
    }

    #[test]
    fn nothing_behind_the_sheet_is_pressed_through_it() {
        let mut app = window();
        app.activate(Target::Network(1));
        let laid = layout::compute(&app);
        let (rx, ry) = rect_centre(laid.toolbar.refresh);
        assert_eq!(app.target_at(rx, ry), None);
        let (jx, jy) = rect_centre(laid.sheet.expect("the sheet").join());
        assert_eq!(app.target_at(jx, jy), Some(Target::SheetJoin));
    }

    #[test]
    fn a_manager_that_stops_answering_leaves_the_window_saying_so() {
        let mut app = window();
        app.gone("cannot reach the system message bus");
        assert_eq!(app.status().tone, Tone::Trouble);
        assert!(app.devices().next().is_none());
        assert_eq!(app.summary(), "Networking is off");
        assert!(app.selected_device().is_none());
        assert_eq!(app.selected_index(), 0);
    }

    #[test]
    fn a_window_nobody_has_described_a_machine_to_says_it_is_asking() {
        let app = App::for_test();
        assert_eq!(app.summary(), "Asking…");
        assert_eq!(app.status().tone, Tone::Quiet);
    }

    #[test]
    fn a_machine_on_a_network_that_reaches_nothing_says_which_it_is() {
        let mut machine = fixture::described();
        machine.reach = Reach::Limited;
        let mut app = App::for_test();
        app.describe(machine.clone(), 0);
        assert_eq!(app.summary(), "No internet");
        machine.reach = Reach::Unknown;
        app.describe(machine, 0);
        assert_eq!(
            app.summary(),
            "Connected",
            "a machine that never checks still knows whether it is connected"
        );
        app.describe(Machine::default(), 0);
        assert_eq!(app.summary(), "Networking is off");
    }

    #[test]
    fn the_selection_survives_a_device_going_away() {
        let mut app = window();
        app.select(1);
        assert_eq!(app.selected_index(), 1);
        let mut machine = fixture::described();
        machine.devices.retain(|d| d.interface != "enp1s0");
        app.describe(machine, 0);
        assert_eq!(app.selected_index(), 0);
        assert_eq!(
            app.selected_device().map(|d| d.interface.as_str()),
            Some("wlp2s0")
        );
    }

    #[test]
    fn a_sheet_about_a_missing_network_keeps_its_passphrase_and_disables_join() {
        let mut app = window();
        app.activate(Target::Network(1));
        assert!(app.sheet.is_some());
        let mut machine = fixture::described();
        machine.devices[0]
            .networks
            .retain(|n| n.name != "Neighbour");
        app.describe(machine, 0);
        assert!(app.sheet.is_some());
        assert_eq!(app.focus, Focus::Passphrase);
        assert!(!app.enabled(Target::SheetJoin));
    }

    #[test]
    fn one_key_takes_a_cursor_exactly_one_place() {
        for (from, count, key, page, want) in [
            (0, 0, Key::Down, 1, None),
            (0, 3, Key::Down, 1, Some(1)),
            (2, 3, Key::Down, 1, None),
            (0, 3, Key::Up, 1, None),
            (2, 3, Key::Home, 1, Some(0)),
            (0, 9, Key::PageDown, 4, Some(4)),
            (7, 9, Key::PageDown, 4, Some(8)),
            (1, 9, Key::PageUp, 4, Some(0)),
            (1, 9, Key::Enter, 4, None),
        ] {
            assert_eq!(step(from, count, key, page), want);
        }
    }

    #[test]
    fn the_wheel_moves_the_list_of_networks_and_stops_at_its_ends() {
        let mut app = crowded();
        app.wheel(Wheel::notches(-4));
        assert_eq!(app.scroll.offset(), 0, "it is already at the top");
        app.wheel(Wheel::notches(40));
        let bottom = app.scroll.offset();
        assert!(bottom > 0);
        app.wheel(Wheel::notches(40));
        assert_eq!(app.scroll.offset(), bottom, "it stops at the bottom");
    }

    #[test]
    fn the_passphrase_sheet_keeps_the_existing_wifi_wheel_behavior() {
        let mut app = crowded();
        let mut machine = app.machine.clone();
        fixture::add_wired_devices(&mut machine, 40);
        app.describe(machine, 0);
        app.activate(Target::Network(1));
        assert!(app.sheet.is_some());
        let laid = layout::compute(&app);
        assert!(laid.sidebar.bar.is_shown());
        let networks = laid.detail.networks.unwrap().area;
        app.pointer_moved(f64::from(networks.x + 1), f64::from(networks.y + 1));
        app.wheel(Wheel::pixels(10.0));
        assert_eq!(app.scroll.offset(), 10);
        let sidebar = laid.sidebar.area;
        app.pointer_moved(f64::from(sidebar.x + 1), f64::from(sidebar.y + 1));
        app.wheel(Wheel::pixels(10.0));
        assert_eq!(
            app.scroll.offset(),
            20,
            "the existing wheel path still moves Wi-Fi"
        );
        assert_eq!(
            app.devices_scroll.offset(),
            0,
            "the sidebar holds behind the sheet"
        );
    }

    #[test]
    fn a_touchpad_stroke_moves_the_list_of_networks_as_far_as_it_went() {
        let mut app = crowded();
        app.wheel(Wheel::pixels(10.0));
        assert_eq!(app.scroll.offset(), 10);
        app.wheel(Wheel::pixels(-4.5));
        assert_eq!(app.scroll.offset(), 6);
        app.wheel(Wheel::notches(1));
        let row = usize::try_from(theme::network_row_height()).unwrap();
        assert_eq!(app.scroll.offset(), 6 + 3 * row, "a notch is three rows");
    }

    #[test]
    fn the_keys_keep_the_cursor_in_view_without_scrolling_past_the_end() {
        let mut app = crowded();
        app.focus = Focus::Networks;
        let extent = layout::compute(&app).detail.networks.unwrap().extent;
        assert!(extent.scrolls());
        app.key(Key::End, TextFieldModifiers::default(), None);
        assert_eq!(app.scroll.offset(), extent.furthest());
        app.key(Key::Home, TextFieldModifiers::default(), None);
        assert_eq!(app.scroll.offset(), 0);
    }

    #[test]
    fn the_status_line_says_where_the_machines_traffic_goes() {
        let mut app = window();
        assert_eq!(app.status().tone, Tone::Quiet);
        assert!(
            app.status().text.contains("wlp2s0"),
            "{}",
            app.status().text
        );
        let refusal = "Could not join that network: it went away";
        app.refused(refusal);
        assert_eq!(app.status().tone, Tone::Trouble);
        app.describe(fixture::described(), 0);
        assert_eq!(app.status().tone, Tone::Trouble);
        assert_eq!(app.status().text, refusal);
        app.refresh();
        assert_eq!(app.status().tone, Tone::Quiet);
        assert!(
            app.status().text.contains("wlp2s0"),
            "{}",
            app.status().text
        );
        app.describe(Machine::default(), 0);
        assert_eq!(app.status().tone, Tone::Quiet);
        assert!(
            app.status().text.contains("nothing is carrying"),
            "{}",
            app.status().text
        );
    }

    #[test]
    fn german_wifi_sheet_reflows_and_keeps_ssid_and_passphrase_bytes() {
        use seeddesk_locale::Language;
        let mut app = loc::in_language(Language::English, window);
        app.activate(Target::Network(1));
        let raw = "Save {value} ä Network";
        app.sheet.as_mut().unwrap().network_name = raw.into();
        app.sheet.as_mut().unwrap().field.set("{detail} Secret ä");
        let actions: Vec<_> = app
            .command_table()
            .commands
            .iter()
            .map(|c| c.action)
            .collect();
        loc::in_language(Language::German, || {
            app.appearance_changed();
            let sheet = layout::compute(&app).sheet.unwrap();
            assert_eq!(sheet.heading_text, format!("Mit {raw} verbinden"));
            assert_eq!(sheet.show_label, "Passphrase anzeigen");
            assert!(sheet.show.width >= app.text.measure(sheet.show_label, theme::text_size()));
            assert!(sheet.show.right() <= sheet.area().right());
            let s = app.sheet.as_ref().unwrap();
            assert_eq!(s.field.text().as_bytes(), "{detail} Secret ä".as_bytes());
            assert_eq!(s.network_name.as_bytes(), raw.as_bytes());
            assert_eq!(
                app.command_table()
                    .commands
                    .iter()
                    .map(|c| c.action)
                    .collect::<Vec<_>>(),
                actions
            );
            assert!(app.outbox.is_empty());
            let (width, height) = app.size();
            seeddesk_settings_ui::test_support::Frame::render(width, height, 1, |canvas| {
                paint::frame(canvas, &app);
            })
            .keep(seeddesk_app_media::frame_png::keep);
        });
    }

    #[test]
    fn live_german_context_and_service_detail_preserve_wifi_credentials() {
        use seeddesk_locale::Language;
        let mut app = loc::in_language(Language::English, window);
        app.activate(Target::Network(1));
        let ssid = "Save {value} ä SSID";
        let secret = "secret 🦀 {reason}";
        app.sheet.as_mut().unwrap().network_name = ssid.into();
        app.sheet.as_mut().unwrap().field.set(secret);
        let raw = "  External {reason} 🦀\nä\n".repeat(700);
        loc::in_language(Language::English, || {
            app.refused(loc::composed(
                "{operation} {reason}",
                &[
                    (
                        "operation",
                        loc::deferred("Could not join that network.", &[]),
                    ),
                    (
                        "reason",
                        loc::with_detail("NetworkManager is not running.", raw.clone()),
                    ),
                ],
            ))
        });
        for (lang, prefix) in [
            (Language::German, "Die Verbindung zu diesem Netzwerk konnte nicht hergestellt werden. NetworkManager läuft nicht."),
            (Language::English, "Could not join that network. NetworkManager is not running."),
        ] {
            loc::in_language(lang, || {
                app.appearance_changed();
                assert_eq!(app.status().text, format!("{prefix}\n{raw}"));
                assert_eq!(app.status.owned_source().unwrap().1.as_bytes(), raw.as_bytes());
                let sheet = app.sheet.as_ref().unwrap();
                assert_eq!(sheet.network_name.as_bytes(), ssid.as_bytes());
                assert_eq!(sheet.field.text().as_bytes(), secret.as_bytes());
                assert!(app.outbox.is_empty());
            });
        }
    }

    #[test]
    fn rows_shown_by_a_restarted_manager_act_on_nothing_until_the_list_updates() {
        let mut machine = fixture::described();
        machine.manager_owner = ":1.5".into();
        let mut app = App::for_test();
        app.describe(machine.clone(), 0);
        app.resize(theme::INITIAL_WIDTH, theme::INITIAL_HEIGHT);
        let (x, y) = forget_button_centre(&app);
        app.pressed(x, y);
        assert_eq!(app.buttons.armed(), Some(&Target::Forget(0)));

        // The restarted manager gives the same path to another profile.
        let mut replaced = machine;
        replaced.manager_owner = ":1.9".into();
        replaced.devices[0].networks[0].saved.as_mut().unwrap().uuid = "replacement".into();
        app.absorb(replaced, 0, std::time::Instant::now());
        assert_eq!(
            app.target_at(x, y),
            Some(Target::Forget(0)),
            "the row keeps its place under the pointer"
        );
        assert!(!app.authoritative());
        assert!(!app.enabled(Target::Forget(0)));
        assert!(!app.enabled(Target::Network(1)));
        assert!(!app.can(Action::Disconnect));
        assert!(!app.can(Action::Scan));
        app.released(x, y);
        assert!(app.asked().is_empty(), "the held press forgets nothing");
        assert_eq!(app.status().tone, Tone::Trouble);
        assert!(app.status().text.contains("restarted"));

        app.pointer_left();
        assert!(app.authoritative());
        app.activate(Target::Forget(0));
        confirm_forget(&mut app);
        assert_eq!(
            app.asked(),
            vec![Command::Forget {
                profile: Profile {
                    owner: ":1.9".into(),
                    path: SAVED1.into(),
                    uuid: "replacement".into()
                }
            }],
            "the updated row names the replacement profile and its manager"
        );

        app.pointer_moved(x, y);
        app.gone("lost");
        assert!(!app.enabled(Target::Forget(0)));
        assert!(!app.enabled(Target::EditEnterprise(0)));
        app.activate(Target::Network(1));
        assert!(app.asked().is_empty());
    }

    #[test]
    fn a_personal_join_keeps_its_sheet_until_the_passphrase_is_settled() {
        let mut app = window();
        let sequence = start_personal_join(&mut app, "wrong secret");
        app.join_finished(sequence, Ok(accepted("/active/9")));
        let sheet = app.sheet.as_ref().expect("the sheet stays");
        assert!(sheet.busy());
        assert_eq!(sheet.field.text(), "wrong secret");
        assert!(!app.enabled(Target::SheetJoin));
        assert!(!app.enabled(Target::SheetField));
        app.describe(attempting("/active/9", State::NeedsAuthentication), 0);
        assert!(app.sheet.as_ref().unwrap().attempt.is_some());

        let mut refused = fixture::described();
        refused.devices[0].state = State::Disconnected;
        refused.devices[0].active = None;
        refused.devices[0].reason = Some("Credentials are required or were not accepted");
        app.describe(refused.clone(), 0);
        let sheet = app.sheet.as_ref().expect("a failed join keeps its sheet");
        assert!(sheet.attempt.is_none());
        assert_eq!(sheet.field.text(), "wrong secret");
        assert!(sheet.status.contains("did not accept"));
        assert!(sheet.status.contains("Credentials"));
        assert!(app.enabled(Target::SheetJoin));

        app.activate(Target::SheetJoin);
        let retry = app.outbox[0].sequence;
        assert_eq!(
            app.asked(),
            vec![Command::Rejoin {
                owner: String::new(),
                saved: SAVED9.into(),
                device: DEV1.into(),
                access_point: AP2.into(),
                ssid: b"Neighbour".to_vec(),
                security: Security::Wpa2,
                secret: "wrong secret".into(),
            }]
        );
        app.join_finished(retry, Err("refused".into()));
        app.activate(Target::SheetCancel);
        assert!(app.asked().is_empty(), "nothing was left to cancel");

        // The stored profile now names the row, but reusing it would fail
        // again: the row opens the correction sheet for that same profile.
        let mut stored = refused;
        let mut profile = stored.devices[0].networks[0].saved.clone().unwrap();
        profile.path = SAVED9.into();
        profile.ssid = b"Neighbour".to_vec();
        stored.devices[0].networks[1].saved = Some(profile);
        app.describe(stored, 0);
        app.activate(Target::Network(1));
        assert!(app.asked().is_empty(), "no blind Connect");
        let sheet = app.sheet.as_ref().unwrap();
        assert_eq!(sheet.known.as_deref(), Some(SAVED9));
        assert!(sheet.status.contains("did not accept"));
    }

    #[test]
    fn cancelling_a_personal_join_stops_exactly_its_own_attempt() {
        let mut app = window();
        let sequence = start_personal_join(&mut app, "secret");
        app.join_finished(sequence, Ok(accepted("/active/11")));
        app.activate(Target::SheetCancel);
        assert!(app.sheet.is_none());
        assert_eq!(
            app.asked(),
            vec![Command::CancelJoin {
                owner: String::new(),
                active: "/active/11".into()
            }]
        );

        // Cancelled before NetworkManager answered: the attempt is stopped
        // when the answer comes, and nothing else is.
        let sequence = start_personal_join(&mut app, "secret");
        app.activate(Target::SheetCancel);
        assert!(app.asked().is_empty());
        app.join_finished(sequence, Ok(accepted("/active/12")));
        assert_eq!(
            app.asked(),
            vec![Command::CancelJoin {
                owner: String::new(),
                active: "/active/12".into()
            }]
        );
        app.join_finished(sequence, Ok(accepted("/active/12")));
        assert!(app.asked().is_empty(), "one answer, one cancellation");
    }
}
