//! Window holds no local copy of device settings (requiring no compositor); every action is a
//! request returning the next desktop snapshot so external changes are never overwritten by stale
//! UI state.

use crate::localization::{text as t, Failure as UiFailure};
use seeddesk_app_drawing::text::Text;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_storage::owned_work::{Completion, OwnedWorkSlot, WorkerReply};
use seeddesk_app_ui::ButtonState;
use seeddesk_app_widgets::scroll_view::ScrollView;
use seeddesk_app_widgets::slider;
use seeddesk_app_widgets::split_pane::{Kept, Orientation, SplitPane};
use seeddesk_app_widgets::status_line::{Status, Words};
use std::sync::mpsc::{self, Receiver};

use crate::mouse::layout;
use crate::mouse::model::{self, Practice, Switch};
use crate::mouse::service::{self, Authority, Control, Device, Failure, Inventory, Settings};
use crate::mouse::theme;
use crate::mouse::widget::WidgetSource;

pub const DEVICE_ACTION: WidgetSource = widget_source!(Action);
pub const FILTER_ACTION: WidgetSource = widget_source!(Action);
pub const REFRESH_ACTION: WidgetSource = widget_source!(Action);
pub const RESET_ACTION: WidgetSource = widget_source!(Action);
pub const FORGET_HISTORY_ACTION: WidgetSource = widget_source!(Action);
pub const SPEED_ACTION: WidgetSource = widget_source!(Action);
pub const SWITCH_ACTION: WidgetSource = widget_source!(Action);
/// Where turning the selected touchpad on or off is carried out: the press,
/// the command and its key all end in [`App::set_enabled`].
pub const TOUCHPAD_ACTION: WidgetSource = widget_source!(Action);
pub const WHEEL_ACTION: WidgetSource = widget_source!(Action);
pub const SCROLL_ACTION: WidgetSource = widget_source!(Action);
pub const STATUS_DEFINITION: WidgetSource = widget_source!(Definition);

pub const RESTING_MESSAGE: &str =
    "Choose a device, then change it. Every change takes effect at once.";
pub const NOTHING_CONNECTED: &str = "No mouse or touchpad is connected. Plug one in, then refresh.";
pub const NOTHING_CONNECTED_DETAIL: &str =
    "A device that is unplugged keeps whatever was chosen for it.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Target {
    /// One device in the rail, by the desktop's own identity for it.
    Device(u64),
    Refresh,
    Filter,
    Reset,
    /// Forget which devices were seen reporting the same identity. The
    /// header offers it in Reset's place for a device only that refuses.
    ForgetHistory,
    Step(i32),
    Track,
    Answer(Switch, usize),
    /// The selected touchpad's Off or On, by the state it asks for rather
    /// than by toggling whatever it is now.
    Enabled(bool),
    /// An absolute wheel amount, in percent.
    WheelAmount(u16),
    ResetWheelAmount,
    RailScrollbar,
    SettingsScrollbar,
    /// The pad, which does nothing at all and exists to be moved across.
    Pad,
}

impl Target {
    const fn is_button(self) -> bool {
        !matches!(
            self,
            Self::Track | Self::Pad | Self::RailScrollbar | Self::SettingsScrollbar
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Key {
    PreviousDevice,
    NextDevice,
    #[cfg(test)]
    Slower,
    #[cfg(test)]
    Faster,
    SettingsUp,
    SettingsDown,
    #[cfg(test)]
    Refresh,
    #[cfg(test)]
    Filter,
    Dismiss,
}

/// Intents are kept separately from built requests because requests bind to a snapshot of the
/// device list that can move on before the desktop reads them; an Intent can be recomputed against
/// any current list.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Intent {
    Answer(Switch, usize),
    /// Manual event delivery for the selected supported touchpad.
    Enabled(bool),
    /// Exact positive factor bits, or None to inherit neutral wheel travel.
    WheelFactor(Option<u64>),
    Speed(i32),
    Step(i32),
    Reset,
}

#[derive(Clone)]
struct Ask {
    device: u64,
    /// The complete set of choices to save, or nothing to withdraw them all.
    settings: Option<Settings>,
    done: seeddesk_app_services::regional::OwnedMessage,
    done_detail: String,
    /// Where this ask takes the device, named so that no list can move it:
    /// a step becomes the exact notch it was stepping to.
    exact: Intent,
}

/// Whether this device already stands where `exact` takes it: in force, and
/// as the choice saved for it.
fn stands_at(device: &Device, exact: Intent) -> bool {
    match exact {
        Intent::WheelFactor(bits) => {
            device.configured.wheel_scroll_factor.map(f64::to_bits) == bits
                && device.current.wheel_scroll_factor
                    == bits
                        .map(f64::from_bits)
                        .or(device.defaults.wheel_scroll_factor)
        }
        Intent::Enabled(enabled) => {
            device.current.enabled == Some(enabled) && device.configured.enabled == Some(enabled)
        }
        Intent::Answer(switch, answer) => {
            switch.reading(&device.current) == Some(answer)
                && switch.reading(&device.configured) == Some(answer)
        }
        Intent::Speed(notch) => {
            device.current.speed.map(model::notch_of) == Some(notch)
                && device.configured.speed.map(model::notch_of) == Some(notch)
        }
        Intent::Reset => device.configured.is_empty(),
        // How far a step goes depends on where it starts, so no list shows one.
        Intent::Step(_) => false,
    }
}

/// Desktop counters captured at input time; never refresh on retry or stale writes can overwrite
/// other windows' choices.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Basis {
    since: u64,
    epoch: u64,
}

impl Basis {
    const fn of(inventory: &Inventory) -> Self {
        Self {
            since: inventory.choices,
            epoch: inventory.epoch,
        }
    }
}

/// The control an intent sets, as the desktop names it. A reset names none
/// because it sets them all.
fn controls_of(intent: Intent) -> Vec<Control> {
    match intent {
        Intent::Answer(switch, _) => vec![match switch {
            Switch::Acceleration => Control::Acceleration,
            Switch::PrimaryButton => Control::LeftHanded,
            Switch::ScrollDirection => Control::NaturalScroll,
            Switch::Tap => Control::Tap,
            Switch::WhileTyping => Control::DisableWhileTyping,
        }],
        Intent::Enabled(_) => vec![Control::Enabled],
        Intent::WheelFactor(_) => vec![Control::WheelScrollFactor],
        Intent::Speed(_) | Intent::Step(_) => vec![Control::Speed],
        Intent::Reset => Vec::new(),
    }
}

#[derive(Clone)]
struct Pending {
    ask: Ask,
    second: bool,
    basis: Basis,
}

/// Blocking work owns only its request, never the window model.
enum Job {
    Query,
    ForgetHistory,
    Change {
        serial: u64,
        pending: Pending,
        origin: u64,
    },
}
#[derive(Debug)]
struct WorkResult {
    result: Result<Inventory, Failure>,
    fresh: Option<Inventory>,
}
impl Job {
    fn run(self) -> WorkResult {
        let result = match &self {
            Self::Query => service::query(),
            Self::ForgetHistory => service::forget_history(),
            Self::Change {
                serial,
                pending,
                origin,
            } => {
                let authority = Authority {
                    origin: *origin,
                    since: pending.basis.since,
                    epoch: pending.basis.epoch,
                    chosen: controls_of(pending.ask.exact),
                };
                match &pending.ask.settings {
                    Some(settings) => {
                        service::set(*serial, pending.ask.device, settings, &authority)
                    }
                    None => service::reset(*serial, pending.ask.device, &authority),
                }
            }
        };
        // A choice another window replaced is not asked again, but what that
        // window chose is shown in its place.
        let fresh = match (&self, &result) {
            (Self::Change { pending, .. }, Err(failure))
                if (!pending.second && failure.worth_asking_again())
                    || matches!(failure, Failure::Superseded) =>
            {
                service::standing().ok()
            }
            _ => None,
        };
        WorkResult { result, fresh }
    }
}

fn start_worker(job: Job) -> Receiver<WorkResult> {
    let (send, receive) = mpsc::sync_channel(1);
    #[cfg(feature = "test-support")]
    if super::service::has_test_desktop() {
        let _ = send.send(job.run());
        return receive;
    }

    #[cfg(not(test))]
    std::thread::spawn(move || {
        let _ = send.send(job.run());
        seeddesk_settings_ui::wake::ring();
    });
    // The test desktop is a deterministic transport: it publishes its answer
    // directly. Tests may inject a deferred receiver to exercise pending work.
    #[cfg(test)]
    send.send(job.run()).expect("test answer");
    receive
}

fn not_connected() -> UiFailure {
    UiFailure::owned(
        "That device is no longer connected. Choose a device and try again.",
        &[],
    )
}

fn same_control(left: Intent, right: Intent) -> bool {
    match (left, right) {
        (Intent::Answer(a, _), Intent::Answer(b, _)) => a == b,
        (Intent::Enabled(_), Intent::Enabled(_)) => true,
        (Intent::WheelFactor(_), Intent::WheelFactor(_)) => true,
        (Intent::Speed(_) | Intent::Step(_), Intent::Speed(_) | Intent::Step(_)) => true,
        (Intent::Reset, _) | (_, Intent::Reset) => true,
        _ => false,
    }
}

fn window_origin() -> u64 {
    use std::hash::BuildHasher;
    loop {
        let origin = std::collections::hash_map::RandomState::new().hash_one(std::process::id());
        if origin != 0 {
            return origin;
        }
    }
}

fn apply_intent(device: &mut Device, intent: Intent) {
    match intent {
        Intent::WheelFactor(bits) => {
            device.configured.wheel_scroll_factor = bits.map(f64::from_bits);
            device.current.wheel_scroll_factor = device
                .configured
                .wheel_scroll_factor
                .or(device.defaults.wheel_scroll_factor);
        }
        Intent::Enabled(enabled) => {
            device.current.enabled = Some(enabled);
            device.configured.enabled = Some(enabled);
        }
        Intent::Answer(switch, answer) => {
            switch.write(&mut device.current, answer);
            switch.write(&mut device.configured, answer);
        }
        Intent::Speed(notch) => {
            device.current.speed = Some(model::speed_of(notch));
            device.configured.speed = device.current.speed;
        }
        Intent::Reset => {
            device.current = device.defaults.clone();
            device.configured = Settings::default();
        }
        Intent::Step(_) => {}
    }
}

pub struct App {
    pub text: Text,
    pub width: i32,
    pub height: i32,

    pub inventory: Inventory,
    /// Unused interfaces remain available by an explicit choice in the rail.
    pub show_all_devices: bool,
    /// Which device is being changed, by the desktop's identity for it.
    pub selected: Option<u64>,
    /// How far down the rail of devices has been scrolled, in devices.
    pub rail_scroll: ScrollView,
    pub rail_split: SplitPane,
    /// Settings scroll offset in pixels, needed when larger lettering makes the settings taller
    /// than the window.
    pub settings_scroll: ScrollView,
    /// Whether the desktop has ever answered. Until it has, the window says so
    /// rather than showing an empty list as though nothing were plugged in.
    pub answered: bool,

    pub message: Status,

    pub pointer: Option<(f64, f64)>,
    pub pressed: Option<Target>,
    /// The notch the speed handle is being dragged to, which is not asked for
    /// until it is let go of, and where the pointer took hold of it.
    pub dragging: Option<i32>,
    pub hold: Option<slider::Hold>,

    pub practice: Practice,
    work: OwnedWorkSlot<WorkResult>,
    start_worker: Box<dyn Fn(Job) -> Receiver<WorkResult>>,
    active: Option<Pending>,
    queued: Vec<(u64, Intent, Basis)>,
    refresh_queued: bool,
    /// Forgetting the device history was asked for and not yet started, or
    /// started and not yet answered.
    forget_queued: bool,
    forgetting: bool,
    /// This window's identity for the desktop, so that its own earlier
    /// choices never count as another window's later ones.
    origin: u64,
}

impl App {
    /// A window that has already asked the desktop what is plugged in.
    #[must_use]
    pub fn new(text: Text) -> Self {
        let mut app = Self {
            text,
            width: theme::INITIAL_WIDTH,
            height: theme::INITIAL_HEIGHT,
            inventory: Inventory::default(),
            show_all_devices: false,
            selected: None,
            rail_scroll: ScrollView::new(),
            rail_split: SplitPane::new(
                "mouse",
                Orientation::SideBySide,
                Kept::First,
                theme::rail_sizes,
            ),
            settings_scroll: ScrollView::new(),
            answered: false,
            message: Status::new(),
            pointer: None,
            pressed: None,
            dragging: None,
            hold: None,
            practice: Practice::default(),
            work: OwnedWorkSlot::default(),
            start_worker: Box::new(start_worker),
            active: None,
            queued: Vec::new(),
            refresh_queued: false,
            forget_queued: false,
            forgetting: false,
            origin: window_origin(),
        };
        app.refresh();
        if app.answered {
            app.message.clear();
        }
        app
    }

    pub fn visible_devices(&self) -> impl Iterator<Item = (usize, &Device)> {
        self.inventory
            .devices
            .iter()
            .enumerate()
            .filter(|(_, device)| {
                self.show_all_devices
                    || device.motion_observed != Some(false)
                    || device.current.enabled == Some(false)
                    || device.configured.enabled.is_some()
            })
    }

    pub fn filter_label(&self) -> &'static str {
        if self.show_all_devices {
            t("Show used devices")
        } else {
            t("Show all devices")
        }
    }

    pub fn empty_message(&self) -> (&'static str, &'static str) {
        if self.inventory.devices.is_empty() {
            (t(NOTHING_CONNECTED), t(NOTHING_CONNECTED_DETAIL))
        } else {
            (
                t("No device has moved the pointer yet."),
                t("Move your mouse or touchpad, then Refresh, or choose Show all devices."),
            )
        }
    }

    pub fn rail_note(&self) -> &'static str {
        if self.inventory.devices.is_empty() {
            t("Nothing is plugged in.")
        } else {
            t("No movement seen yet.")
        }
    }

    pub fn toggle_filter(&mut self) -> bool {
        self.show_all_devices = !self.show_all_devices;
        self.rail_scroll.reset();
        self.dragging = None;
        self.settle_selection();
        self.message.clear();
        true
    }

    #[must_use]
    pub fn device(&self) -> Option<&Device> {
        let selected = self.selected?;
        self.inventory
            .devices
            .iter()
            .find(|device| device.device == selected)
    }

    #[must_use]
    pub fn changeable(&self) -> bool {
        self.device().is_some_and(|device| device.problem.is_none())
    }

    /// Whether the selected device has overrides to reset; also true when inventory.unsaved is set
    /// so an unsaved reset stays explicitly retryable.
    #[must_use]
    pub fn overridden(&self) -> bool {
        self.shown_device()
            .is_some_and(|device| !device.configured.is_empty() || self.inventory.unsaved)
    }

    #[must_use]
    pub fn speed_notch(&self) -> Option<i32> {
        if let Some(notch) = self.dragging {
            return Some(notch);
        }
        match self.wanted(Intent::Speed(0)) {
            Some(Intent::Speed(notch)) => return Some(notch),
            Some(Intent::Reset) => return self.device()?.defaults.speed.map(model::notch_of),
            _ => {}
        }
        self.device()
            .and_then(|device| device.current.speed)
            .map(model::notch_of)
    }

    #[must_use]
    pub fn answer(&self, switch: Switch) -> Option<usize> {
        match self.wanted(Intent::Answer(switch, 0)) {
            Some(Intent::Answer(_, answer)) => return Some(answer),
            Some(Intent::Reset) => return switch.reading(&self.device()?.defaults),
            _ => {}
        }
        switch.reading(&self.device()?.current)
    }

    /// Whether one switch was explicitly chosen rather than inherited.
    #[must_use]
    pub fn chosen(&self, switch: Switch) -> bool {
        self.shown_device()
            .is_some_and(|device| switch.reading(&device.configured).is_some())
    }

    #[must_use]
    pub fn offers(&self, switch: Switch) -> bool {
        self.device()
            .is_some_and(|device| switch.reading(&device.defaults).is_some())
    }

    #[must_use]
    pub fn offers_speed(&self) -> bool {
        self.device()
            .is_some_and(|device| device.defaults.speed.is_some())
    }

    /// Whether stepping stays in bounds; the slow end stops at this window's usable minimum rather
    /// than the device's hardware minimum and disables the step instead of refusing presses.
    #[must_use]
    pub fn can_step(&self, notches: i32) -> bool {
        self.offers_speed()
            && self
                .speed_notch()
                .is_some_and(|notch| model::stepped(notch, notches).is_some())
    }

    pub fn refresh(&mut self) -> bool {
        self.refresh_queued = true;
        self.start_next();
        self.poll();
        true
    }

    /// Drain ready answers only. No relay, waiting or joining happens here.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Some(received) = self.work.try_receive() {
            let answer = match received.reply {
                WorkerReply::Answer(answer) => answer,
                WorkerReply::Disconnected => WorkResult {
                    result: Err(Failure::Unreachable(UiFailure::owned(
                        "The device request stopped before answering. Refresh and try again.",
                        &[],
                    ))),
                    fresh: None,
                },
            };
            let mut succeeded = answer.result.is_ok();
            if let Some(pending) = self.active.take() {
                let superseded = self.queued.iter().any(|(device, intent, _)| {
                    *device == pending.ask.device && same_control(*intent, pending.ask.exact)
                });
                match answer.result {
                    Ok(inventory) => {
                        self.adopt(inventory);
                        if !superseded && self.selected == Some(pending.ask.device) {
                            self.say_quiet(pending.ask.done, pending.ask.done_detail);
                        }
                    }
                    Err(Failure::Superseded) => {
                        if let Some(fresh) = answer.fresh {
                            self.adopt(fresh);
                        }
                        if !superseded && self.selected == Some(pending.ask.device) {
                            self.refuse(Failure::Superseded.ui_failure());
                        }
                    }
                    Err(failure) => {
                        if let Some(fresh) = answer.fresh {
                            self.adopt(fresh);
                            if !superseded {
                                if self.selected != Some(pending.ask.device) {
                                    self.refuse(not_connected());
                                } else {
                                    let intent = pending.ask.exact;
                                    if self.inventory.unsaved
                                        || !self
                                            .device()
                                            .is_some_and(|device| stands_at(device, intent))
                                    {
                                        match self.work_out(intent) {
                                            Ok(Some(ask)) => {
                                                self.active = Some(Pending {
                                                    ask,
                                                    second: true,
                                                    basis: pending.basis,
                                                });
                                            }
                                            Ok(None) => succeeded = true,
                                            Err(reason) => {
                                                self.refuse(reason);
                                            }
                                        }
                                    } else {
                                        succeeded = true;
                                        self.say_quiet(pending.ask.done, pending.ask.done_detail);
                                    }
                                }
                            }
                        } else if !superseded && self.selected == Some(pending.ask.device) {
                            self.refuse(failure.ui_failure());
                        }
                    }
                }
            } else {
                let done = if std::mem::take(&mut self.forgetting) {
                    "Device history forgotten."
                } else {
                    "Device list refreshed."
                };
                match answer.result {
                    Ok(inventory) => {
                        self.adopt(inventory);
                        self.say_quiet(crate::localization::owned(done, &[]), String::new());
                    }
                    Err(failure) => {
                        self.refuse(failure.ui_failure());
                    }
                }
            }
            self.work
                .accept(
                    &received.token,
                    if succeeded {
                        Completion::Succeeded
                    } else {
                        Completion::Failed
                    },
                )
                .expect("owned device reply");
            self.start_next();
            changed = true;
        }
        changed
    }

    fn start_next(&mut self) {
        if self.work.is_busy() {
            return;
        }
        while self.active.is_none() && !self.queued.is_empty() {
            let (device, intent, basis) = self.queued.remove(0);
            let Some(device) = self
                .inventory
                .devices
                .iter()
                .find(|entry| entry.device == device)
            else {
                self.refuse(not_connected());
                continue;
            };
            match Self::work_out_device(
                device,
                intent,
                device.current.speed.map(model::notch_of),
                self.inventory.unsaved,
            ) {
                Ok(Some(ask)) => {
                    self.active = Some(Pending {
                        ask,
                        second: false,
                        basis,
                    })
                }
                Ok(None) => {}
                Err(reason) => {
                    self.refuse(reason);
                }
            }
        }
        if let Some(pending) = &self.active {
            let job = Job::Change {
                serial: self.inventory.serial,
                pending: pending.clone(),
                origin: self.origin,
            };
            self.work
                .start_foreground(|| (self.start_worker)(job))
                .expect("idle device worker");
        } else if self.forget_queued {
            self.forget_queued = false;
            self.forgetting = true;
            self.work
                .start_foreground(|| (self.start_worker)(Job::ForgetHistory))
                .expect("idle device worker");
        } else if self.refresh_queued {
            self.refresh_queued = false;
            self.work
                .start_observation(|| (self.start_worker)(Job::Query))
                .expect("idle device query");
        }
    }

    pub fn foreground_work(&self) -> Option<&seeddesk_app_ui::inventory::WorkSnapshot> {
        self.work.foreground_work()
    }

    fn wanted(&self, control: Intent) -> Option<Intent> {
        let device = self.selected?;
        self.queued
            .iter()
            .rev()
            .find(|(id, intent, _)| *id == device && same_control(*intent, control))
            .map(|(_, intent, _)| *intent)
            .or_else(|| {
                self.active
                    .as_ref()
                    .filter(|p| p.ask.device == device && same_control(p.ask.exact, control))
                    .map(|p| p.ask.exact)
            })
    }

    pub fn saving_switch(&self, switch: Switch) -> bool {
        self.wanted(Intent::Answer(switch, 0)).is_some()
    }
    pub fn saving_enabled(&self) -> bool {
        self.wanted(Intent::Enabled(true)).is_some()
    }

    pub fn saving_speed(&self) -> bool {
        self.wanted(Intent::Speed(0)).is_some()
    }

    pub fn select(&mut self, device: u64) -> bool {
        if self.selected == Some(device)
            || !self
                .visible_devices()
                .any(|(_, entry)| entry.device == device)
        {
            return false;
        }
        self.set_selected(Some(device));
        self.message.clear();
        true
    }

    pub fn choose(&mut self, switch: Switch, answer: usize) -> bool {
        self.carry_out(Intent::Answer(switch, answer))
    }

    pub fn step_speed(&mut self, notches: i32) -> bool {
        self.carry_out(Intent::Step(notches))
    }

    pub fn commit_speed(&mut self, notch: i32) -> bool {
        self.carry_out(Intent::Speed(notch))
    }

    /// The selected touchpad's manual event-delivery state, including intent
    /// already admitted by this window. Unsupported devices report nothing.
    #[must_use]
    pub fn enabled(&self) -> Option<bool> {
        self.shown_device()?.current.enabled
    }

    #[must_use]
    pub fn offers_enabled(&self) -> bool {
        self.device().is_some_and(|device| {
            device.kind == service::Kind::Touchpad
                && device.problem.is_none()
                && device.defaults.enabled.is_some()
        })
    }

    /// The GUI's explicit On/Off and keyboard re-enable actions share this
    /// exact intent path. It never toggles implicitly on retry.
    pub fn set_enabled(&mut self, enabled: bool) -> bool {
        self.carry_out(Intent::Enabled(enabled))
    }

    /// Effective wheel amount, including the latest queued explicit choice.
    /// Finger/continuous scrolling and cursor speed are independent.
    #[must_use]
    pub fn wheel_scroll_factor(&self) -> Option<f64> {
        self.shown_device()?.current.wheel_scroll_factor
    }

    #[must_use]
    pub fn offers_wheel_scroll_factor(&self) -> bool {
        self.device().is_some_and(|device| {
            device.problem.is_none() && device.defaults.wheel_scroll_factor.is_some()
        })
    }

    #[must_use]
    pub fn wheel_scroll_factor_chosen(&self) -> bool {
        self.shown_device()
            .is_some_and(|device| device.configured.wheel_scroll_factor.is_some())
    }

    /// Which of the offered answers stands: the default while nothing was chosen, and none for an
    /// amount set elsewhere that is not one of them.
    #[must_use]
    pub fn wheel_answer(&self) -> Option<usize> {
        let device = self.shown_device()?;
        match device.configured.wheel_scroll_factor {
            None => Some(model::WHEEL_PERCENTS.len()),
            Some(factor) => model::WHEEL_PERCENTS
                .iter()
                .position(|percent| f64::from(*percent) / 100.0 == factor),
        }
    }

    #[must_use]
    pub fn saving_wheel_scroll_factor(&self) -> bool {
        self.wanted(Intent::WheelFactor(None)).is_some()
    }

    /// Admit an absolute factor so readback/retry never multiplies it again.
    pub fn set_wheel_scroll_factor(&mut self, factor: f64) -> bool {
        self.carry_out(Intent::WheelFactor(Some(factor.to_bits())))
    }

    /// Withdraw only the wheel override; all other device choices survive.
    pub fn reset_wheel_scroll_factor(&mut self) -> bool {
        self.carry_out(Intent::WheelFactor(None))
    }

    pub fn reset(&mut self) -> bool {
        self.carry_out(Intent::Reset)
    }

    /// Ask the desktop to forget which devices were seen reporting the same
    /// identity, so devices refused only because of that can be changed
    /// again. Nothing a person chose for any device is forgotten.
    pub fn forget_history(&mut self) -> bool {
        if !self.offers_forget_history() {
            return false;
        }
        self.forget_queued = true;
        self.start_next();
        self.poll();
        true
    }

    #[must_use]
    pub fn offers_forget_history(&self) -> bool {
        self.inventory.history && !self.forgetting_history()
    }

    #[must_use]
    pub fn forgetting_history(&self) -> bool {
        self.forget_queued || self.forgetting
    }

    /// What the header's second button does: reset the selected device or,
    /// for a device only the remembered history refuses, forget that history.
    #[must_use]
    pub fn header_action(&self) -> Target {
        if self.forgetting_history() || self.device().is_some_and(|device| device.forgettable) {
            Target::ForgetHistory
        } else {
            Target::Reset
        }
    }

    /// Retries stale-list refusals once using the exact resolved target (never a relative step)
    /// only if the original device is still selected, refusing if it disappeared. On timeout
    /// ("still working"), queries state instead of re-sending so a slow disk save is not applied
    /// twice, treating an already-applied target as success.
    fn carry_out(&mut self, intent: Intent) -> bool {
        let ask = match self.work_out(intent) {
            Ok(Some(ask)) => ask,
            Ok(None) => return false,
            Err(reason) => return self.refuse(reason),
        };
        let queued_intent = ask.exact;
        self.queued.retain(|(device, queued, _)| {
            *device != ask.device
                || (*queued == Intent::Reset && queued_intent != Intent::Reset)
                || !same_control(*queued, queued_intent)
        });
        self.queued
            .push((ask.device, queued_intent, Basis::of(&self.inventory)));
        self.start_next();
        self.poll();
        true
    }

    /// What one intent asks of the selected device right now, or nothing when
    /// the device is already giving that answer and was told to.
    fn work_out(&self, intent: Intent) -> Result<Option<Ask>, UiFailure> {
        let Some(device) = self.shown_device() else {
            return Err(UiFailure::owned("Choose a device first.", &[]));
        };
        Self::work_out_device(
            &device,
            intent,
            self.speed_notch(),
            self.inventory.unsaved && self.active.is_none() && self.queued.is_empty(),
        )
    }

    fn shown_device(&self) -> Option<Device> {
        let mut device = self.device()?.clone();
        if let Some(pending) = self
            .active
            .as_ref()
            .filter(|p| p.ask.device == device.device)
        {
            apply_intent(&mut device, pending.ask.exact);
        }
        let identity = device.device;
        for (_, intent, _) in self.queued.iter().filter(|(id, _, _)| *id == identity) {
            apply_intent(&mut device, *intent);
        }
        Some(device)
    }

    pub fn resetting(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|p| Some(p.ask.device) == self.selected && p.ask.exact == Intent::Reset)
            || self.queued.iter().any(|(device, intent, _)| {
                Some(*device) == self.selected && *intent == Intent::Reset
            })
    }

    pub fn refreshing(&self) -> bool {
        self.work.is_observation() || self.refresh_queued
    }

    fn work_out_device(
        device: &Device,
        intent: Intent,
        speed: Option<i32>,
        unsaved: bool,
    ) -> Result<Option<Ask>, UiFailure> {
        if let Some(problem) = &device.problem {
            return Err(UiFailure::External(problem.clone()));
        }
        let ask = |settings, done, done_detail, exact| {
            Ok(Some(Ask {
                device: device.device,
                settings,
                done,
                done_detail,
                exact,
            }))
        };
        if intent == Intent::Reset {
            if device.configured.is_empty() && !unsaved {
                return Err(UiFailure::owned(
                    "Nothing has been changed on this device.",
                    &[],
                ));
            }
            let (done, detail) = crate::localization::owned_with_detail(
                "device-reset",
                &[("device", &device.name)],
                "device-reset-heading",
                &device.name,
            );
            return ask(None, done, detail, Intent::Reset);
        }
        let exact = match intent {
            Intent::WheelFactor(bits) => {
                if device.defaults.wheel_scroll_factor.is_none() {
                    return Err(UiFailure::owned(
                        "Wheel scroll amount is unavailable. Refresh the device list.",
                        &[],
                    ));
                }
                if bits
                    .map(f64::from_bits)
                    .is_some_and(|value| !value.is_finite() || value <= 0.0)
                {
                    return Err(UiFailure::owned(
                        "Wheel scroll amount must be a finite number greater than zero.",
                        &[],
                    ));
                }
                intent
            }
            Intent::Enabled(_) => {
                if device.kind != service::Kind::Touchpad || device.defaults.enabled.is_none() {
                    return Err(UiFailure::owned(
                        "This device does not offer manual touchpad enabling.",
                        &[],
                    ));
                }
                intent
            }
            Intent::Answer(switch, _) => {
                if switch.reading(&device.defaults).is_none() {
                    return Err(UiFailure::Owned(switch.unavailable_message()));
                }
                intent
            }
            Intent::Speed(_) | Intent::Step(_) if device.defaults.speed.is_none() => {
                return Err(UiFailure::owned(
                    "This device does not offer a pointer speed. Choose another device.",
                    &[],
                ));
            }
            Intent::Speed(notch) => Intent::Speed(model::settable(notch)),
            Intent::Step(notches) => {
                // Out-of-bounds steps return Ok(None) rather than clamping; sending a clamped value
                // would persist an override for a device currently below the slow end.
                let Some(notch) = model::stepped(speed.unwrap_or(model::NOTCHES / 2), notches)
                else {
                    return Ok(None);
                };
                Intent::Speed(notch)
            }
            Intent::Reset => unreachable!(),
        };
        if stands_at(device, exact) && !unsaved {
            return Ok(None);
        }
        let mut settings = device.configured.clone();
        let done = match exact {
            Intent::WheelFactor(bits) => {
                settings.wheel_scroll_factor = bits.map(f64::from_bits);
                crate::localization::owned("Wheel scroll amount saved.", &[])
            }
            Intent::Enabled(enabled) => {
                settings.enabled = Some(enabled);
                crate::localization::owned(
                    if enabled {
                        "Touchpad enabled."
                    } else {
                        "Touchpad disabled."
                    },
                    &[],
                )
            }
            Intent::Answer(switch, answer) => {
                switch.write(&mut settings, answer);
                switch.saved_message(answer)
            }
            Intent::Speed(notch) => {
                settings.speed = Some(model::speed_of(notch));
                crate::localization::owned(
                    "pointer-speed-saved",
                    &[(
                        "percent",
                        &(notch.clamp(0, model::NOTCHES) * 100 / model::NOTCHES).to_string(),
                    )],
                )
            }
            Intent::Step(_) | Intent::Reset => unreachable!(),
        };
        ask(Some(settings), done, String::new(), exact)
    }

    fn adopt(&mut self, inventory: Inventory) {
        self.inventory = inventory;
        self.answered = true;
        self.settle_selection();
    }

    fn say_quiet(
        &mut self,
        message: seeddesk_app_services::regional::OwnedMessage,
        detail: String,
    ) {
        self.message
            .say_owned_with_detail(
                message,
                seeddesk_app_widgets::status_line::Tone::Quiet,
                detail,
            )
            .expect("validated Settings status message");
    }

    #[cfg(test)]
    fn accept(&mut self, inventory: Inventory, done: &str) -> bool {
        self.adopt(inventory);
        self.message.say(Words::quiet(done));
        true
    }

    /// Say why something did not happen. Nothing about the session changed, so
    /// nothing this window is showing changes either.
    fn refuse(&mut self, reason: impl Into<UiFailure>) -> bool {
        reason.into().publish(&mut self.message);
        true
    }

    fn set_selected(&mut self, selected: Option<u64>) {
        if self.selected != selected {
            self.cancel_gesture();
            self.selected = selected;
        }
    }

    /// Keep pointing at the same device across an answer, and point at
    /// something rather than nothing whenever there is anything to point at.
    fn settle_selection(&mut self) {
        let present = |identity: u64| {
            self.visible_devices()
                .any(|(_, device)| device.device == identity)
        };
        let replaced = !self.selected.is_some_and(present);
        if replaced {
            let first = self
                .visible_devices()
                .next()
                .map(|(_, device)| device.device);
            self.set_selected(first);
        }
        self.reconcile_rail(replaced);
    }

    /// Keep the viewport inside the current list, and reveal a selection when
    /// it changes. A refresh that keeps the same selection preserves a valid
    /// scroll position: looking at another row is not choosing that device.
    fn reconcile_rail(&mut self, reveal_selection: bool) -> bool {
        let before = self.rail_scroll.offset();
        let extent = layout::compute(self).rail.extent;
        self.rail_scroll.clamp(extent);
        if reveal_selection {
            let selected_at = self
                .visible_devices()
                .position(|(_, device)| self.selected == Some(device.device));
            if let Some(at) = selected_at {
                self.rail_scroll.reveal(at, 1, extent);
            }
        }
        self.rail_scroll.offset() != before
    }

    pub fn resized(&mut self, width: i32, height: i32) {
        self.width = width.max(theme::MINIMUM_WIDTH as i32);
        self.height = height.max(theme::MINIMUM_HEIGHT as i32);
        self.reconcile_rail(false);
    }

    pub fn motion_damage(
        &mut self,
        x: f64,
        y: f64,
        at: u32,
    ) -> seeddesk_app_drawing::frames::Damage {
        use seeddesk_app_drawing::frames::Damage;
        let layout = layout::compute(self);
        let before = self.pointer.and_then(|(x, y)| layout.target(x, y));
        let inside = self.practice.inside;
        let trail_before = self.trail_area(layout.practice.pad);
        let peak = self.practice.peak;
        let dragging = self.dragging;
        let scrolled = (self.rail_scroll.offset(), self.settings_scroll.offset());
        self.pointer_moved(x, y, at);
        if scrolled != (self.rail_scroll.offset(), self.settings_scroll.offset()) {
            return Damage::area(layout.window);
        }
        let mut damage = Damage::Nothing;
        let after = layout.target(x, y);
        if before != after {
            for target in before.into_iter().chain(after) {
                damage = damage.with(Damage::area(layout.hover_area(target)));
            }
        }
        if self.device().is_some() && (inside || self.practice.inside) {
            let trail = trail_before.union(self.trail_area(layout.practice.pad));
            damage = damage.with(Damage::area(trail.intersect(layout.settings)));
            if peak != self.practice.peak {
                damage = damage.with(Damage::area(
                    layout.practice.peak.intersect(layout.settings),
                ));
            }
        }
        if dragging != self.dragging {
            damage = damage.with(Damage::area(layout.speed.area.intersect(layout.settings)));
            damage = damage.with(Damage::area(
                layout.acceleration.card.area.intersect(layout.settings),
            ));
        }
        damage
    }

    /// Include every fading segment and the pointer dot. An empty trail has
    /// an instruction centred in the pad which the first movement clears.
    fn trail_area(&self, pad: crate::mouse::geom::Rect) -> crate::mouse::geom::Rect {
        use crate::mouse::geom::Rect;
        if self.practice.trail.is_empty() {
            return pad;
        }
        self.practice
            .trail
            .iter()
            .fold(Rect::EMPTY, |area, trace| {
                area.union(Rect::new(
                    trace.x.floor() as i32 - 6,
                    trace.y.floor() as i32 - 6,
                    13,
                    13,
                ))
            })
            .intersect(pad.inset(1))
    }

    /// The notch the speed handle held by the pointer stands at with the
    /// pointer at `x`, keeping the grip it was taken by.
    fn held_notch(&self, layout: &layout::Layout, x: f64) -> i32 {
        match self.hold {
            Some(hold) => layout::notch(hold.value(&layout.speed.slider, x)),
            None => layout.notch_at(x),
        }
    }

    pub fn pointer_moved(&mut self, x: f64, y: f64, at: u32) -> bool {
        let before = self.pointer;
        self.pointer = Some((x, y));
        let layout = layout::compute(self);
        if self.rail_scroll.held() {
            let rail = &layout.rail;
            return self.rail_scroll.drag(rail.bar, x, y, rail.extent);
        }
        if self.settings_scroll.held() {
            // The pad moves with the rest, so a trail on it is over.
            return self
                .settings_scroll
                .drag(layout.settings_bar, x, y, layout.settings_extent)
                | self.practice.left();
        }
        let mut changed = before != self.pointer;
        if self.pressed == Some(Target::Track) {
            let notch = self.held_notch(&layout, x);
            changed |= self.dragging != Some(notch);
            self.dragging = Some(notch);
        }
        changed |= if layout.practice.pad.holds(x, y) && layout.in_settings(x, y) {
            self.practice.moved(x, y, at)
        } else {
            self.practice.left()
        };
        changed
    }

    /// Clears the practice trail and quickest reading on entry so each visit reflects the current
    /// settings rather than an earlier visit.
    pub fn pointer_entered(&mut self, x: f64, y: f64) -> bool {
        self.practice.clear();
        self.pointer = Some((x, y));
        true
    }

    pub fn pointer_left(&mut self) -> bool {
        let changed = self.pointer.take().is_some();
        changed | self.cancel_gesture()
    }

    fn cancel_gesture(&mut self) -> bool {
        self.pressed.take().is_some()
            | self.dragging.take().is_some()
            | self.hold.take().is_some()
            | self.rail_scroll.release()
            | self.settings_scroll.release()
            | self.practice.left()
    }

    /// A button of the physical device went down or came up, wherever the
    /// pointer happened to be.
    pub fn physical_button(&mut self, which: usize, down: bool) -> bool {
        self.practice.button(which, down)
    }

    pub fn press(&mut self, x: f64, y: f64) -> bool {
        let layout = layout::compute(self);
        let before = self.pressed;
        self.pressed = layout.target(x, y);
        if self.pressed == Some(Target::Track) {
            // The shared slider's hold: a press on the handle takes it where
            // it was pressed, and one beside it brings it there.
            let press = layout.speed.slider.press(x, y);
            self.hold = press.map(|press| press.hold);
            self.dragging = match press.and_then(|press| press.value) {
                Some(value) => Some(layout::notch(value)),
                None => self.speed_notch().or(Some(layout.notch_at(x))),
            };
        }
        match self.pressed {
            Some(Target::RailScrollbar) => {
                let rail = &layout.rail;
                return self.rail_scroll.press(rail.bar, x, y, rail.extent);
            }
            Some(Target::SettingsScrollbar) => {
                return self.settings_scroll.press(
                    layout.settings_bar,
                    x,
                    y,
                    layout.settings_extent,
                );
            }
            _ => {}
        }
        if self.pressed == Some(Target::Pad) {
            self.practice.restart();
            return true;
        }
        before != self.pressed
    }

    pub fn release(&mut self, x: f64, y: f64) -> bool {
        let Some(pressed) = self.pressed.take() else {
            return false;
        };
        self.rail_scroll.release();
        self.settings_scroll.release();
        let layout = layout::compute(self);
        if pressed == Target::Track {
            let notch = self.held_notch(&layout, x);
            self.dragging = None;
            self.hold = None;
            return self.commit_speed(notch);
        }
        if layout.target(x, y) != Some(pressed) {
            return true;
        }
        self.activate_command_target(pressed)
    }

    /// Wheel rows are positive downwards; scroll direction (including natural scroll) is already
    /// applied by the desktop before delivery, and pointer position selects rail vs settings.
    pub fn wheel(&mut self, rows: isize) -> bool {
        let mut changed = self.practice.scrolled(rows < 0);
        let Some((x, y)) = self.pointer else {
            return changed;
        };
        if layout::compute(self).rail.area.holds(x, y) {
            changed |= self.scroll_rail(rows);
        } else {
            changed |= self.scroll_settings(rows);
        }
        changed
    }

    /// Move the rail of devices, never past its last one: a list scrolled into
    /// empty space is a list somebody has to scroll back out of.
    pub fn scroll_rail(&mut self, rows: isize) -> bool {
        let extent = layout::compute(self).rail.extent;
        self.rail_scroll.scroll_by(rows, extent)
    }

    pub fn scroll_settings(&mut self, rows: isize) -> bool {
        let extent = layout::compute(self).settings_extent;
        let step = isize::try_from(theme::device_height()).unwrap_or(0);
        if !self
            .settings_scroll
            .scroll_by(rows.saturating_mul(step), extent)
        {
            return false;
        }
        // The controls moved beneath the pointer, ending its gesture while
        // keeping its position for the next wheel event.
        self.cancel_gesture();
        true
    }

    /// Bring the card of one setting a search named into view.
    pub fn reveal(&mut self, setting: &str) -> bool {
        if !matches!(setting, "Wheel scroll amount" | "Wheel amount") {
            return false;
        }
        let layout = layout::compute(self);
        let Some(wheel) = layout.wheel else {
            return false;
        };
        let top = wheel.area.y - layout.settings.y + self.settings_scroll.pixels();
        self.settings_scroll.reveal(
            usize::try_from(top).unwrap_or(0),
            usize::try_from(wheel.area.height).unwrap_or(0),
            layout.settings_extent,
        )
    }

    /// The session's lettering, its size or its accent changed, so every box
    /// this window worked out is a box of the size it used to be.
    pub fn appearance_changed(&mut self) {
        self.message
            .refresh_language()
            .expect("validated Settings status message");
        self.pointer_left();
        let extent = layout::compute(self).settings_extent;
        self.settings_scroll.clamp(extent);
    }

    #[must_use]
    pub fn state_of(&self, layout: &layout::Layout, target: Target) -> ButtonState {
        ButtonState::from_pointer(
            layout.enabled(self, target),
            self.pointer
                .is_some_and(|(x, y)| layout.target(x, y) == Some(target)),
            self.pressed == Some(target),
        )
    }

    /// What the pointing hand is told about whatever is under it, which is
    /// what makes every button of this window a button without any of them
    /// saying so.
    #[must_use]
    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        let (x, y) = self.pointer?;
        let layout = layout::compute(self);
        let target = layout.target(x, y)?;
        target.is_button().then(|| self.state_of(&layout, target))
    }

    pub fn key(&mut self, key: Key) -> bool {
        match key {
            Key::PreviousDevice => self.walk(-1),
            Key::NextDevice => self.walk(1),
            #[cfg(test)]
            Key::Slower => self.step_speed(-1),
            #[cfg(test)]
            Key::Faster => self.step_speed(1),
            Key::SettingsUp => self.scroll_settings(-3),
            Key::SettingsDown => self.scroll_settings(3),
            #[cfg(test)]
            Key::Refresh => self.refresh(),
            #[cfg(test)]
            Key::Filter => self.toggle_filter(),
            Key::Dismiss => self.message.clear(),
        }
    }

    fn walk(&mut self, by: isize) -> bool {
        let devices: Vec<u64> = self
            .visible_devices()
            .map(|(_, device)| device.device)
            .collect();
        if devices.is_empty() {
            return false;
        }
        let at = self
            .selected
            .and_then(|selected| devices.iter().position(|device| *device == selected))
            .unwrap_or(0);
        let last = devices.len() - 1;
        let next = (at as isize + by).clamp(0, last as isize) as usize;
        let identity = devices[next];
        let moved = self.select(identity);
        // Follow the selection with the rail, so walking a long list with the
        // keyboard does not walk off the bottom of what is drawn.
        self.reconcile_rail(true) || moved
    }

    /// The line the strip along the bottom carries, said as trouble when it
    /// is a refusal. A refusal outranks everything; a standing concern the
    /// desktop raised outranks whatever was last done successfully.
    #[must_use]
    pub fn status(&self) -> Words {
        if let Some(refusal) = self.message.words().filter(|words| words.is_trouble()) {
            return refusal.clone();
        }
        if let Some(notice) = &self.inventory.notice {
            return Words::trouble(notice.clone());
        }
        if self.inventory.truncated {
            return Words::trouble(
                t("Too many pointing devices are connected to list them all. Unplug some, then refresh."),
            );
        }
        self.message.or_else(|| {
            if self.answered {
                Words::quiet(t(RESTING_MESSAGE))
            } else {
                Words::trouble(t(
                    "SeedDesk has not answered about pointing devices yet. Refresh to ask again.",
                ))
            }
        })
    }
}

impl App {
    fn activate_command_target(&mut self, target: Target) -> bool {
        match target {
            Target::Device(device) => {
                self.select(device);
                true
            }
            Target::Refresh => self.refresh(),
            Target::Filter => self.toggle_filter(),
            Target::Reset => self.reset(),
            Target::ForgetHistory => self.forget_history(),
            Target::Step(notches) => self.step_speed(notches),
            Target::Answer(switch, answer) => self.choose(switch, answer),
            Target::Enabled(enabled) => self.set_enabled(enabled),
            Target::WheelAmount(percent) => {
                self.set_wheel_scroll_factor(f64::from(percent) / 100.0)
            }
            Target::ResetWheelAmount => self.reset_wheel_scroll_factor(),
            Target::Track | Target::Pad | Target::RailScrollbar | Target::SettingsScrollbar => true,
        }
    }
}

impl App {
    fn command_targets(&self) -> Vec<(Target, String)> {
        let mut targets = vec![
            (Target::Refresh, t("Refresh devices").into()),
            (Target::Filter, self.filter_label().into()),
            (Target::Reset, t("Reset device settings").into()),
            (Target::Step(-1), t("Slower pointer").into()),
            (Target::Step(1), t("Faster pointer").into()),
            (Target::Enabled(true), t("Turn touchpad on").into()),
            (Target::Enabled(false), t("Turn touchpad off").into()),
        ];
        targets.extend(
            (0..model::WHEEL_ANSWERS)
                .map(|answer| (layout::wheel_target(answer), model::wheel_label(answer))),
        );
        targets.extend(super::model::Switch::ALL.into_iter().flat_map(|switch| {
            (0..2).map(move |answer| (Target::Answer(switch, answer), switch.label(answer)))
        }));
        targets.extend(self.visible_devices().map(|(_, device)| {
            (
                Target::Device(device.device),
                crate::localization::message_with_detail(
                    "device-select",
                    &[("device", &device.name)],
                    "device-select-heading",
                    &device.name,
                ),
            )
        }));
        targets
    }
    pub fn command_table(&self) -> seeddesk_app_widgets::commands::Table<u32> {
        use seeddesk_app_drawing::icon::Common;
        use seeddesk_app_widgets::{
            commands::{Command, Shortcut, Table},
            keys::Key as Shared,
        };
        let placed = layout::compute(self);
        let mut table = Table::new(self.command_targets().into_iter().enumerate().map(
            |(i, (target, name))| {
                let mut entry = Command::new(i as u32, name, Common::Grip)
                    .enabled(placed.enabled(self, target));
                match target {
                    Target::WheelAmount(percent) => {
                        entry = entry.group(t("Wheel amount")).checked(
                            self.wheel_scroll_factor() == Some(f64::from(percent) / 100.0),
                        );
                        if self.saving_wheel_scroll_factor() {
                            entry = entry.detail(t("Saving… You can choose another answer."));
                        }
                    }
                    Target::ResetWheelAmount => {
                        entry = entry
                            .group(t("Wheel amount"))
                            .checked(!self.wheel_scroll_factor_chosen());
                    }
                    Target::Refresh => {
                        entry = entry.shortcut(Shortcut::function(5).any_modifiers());
                        for mask in 0u8..8 {
                            let mut shortcut = Shortcut::letter('r').ctrl();
                            shortcut.shift = mask & 1 != 0;
                            shortcut.alt = mask & 2 != 0;
                            shortcut.logo = mask & 4 != 0;
                            entry.shortcuts.push(shortcut);
                        }
                    }
                    Target::Filter => entry = entry.shortcut(Shortcut::function(6).any_modifiers()),
                    // Keep a keybind only for enabling the touchpad; binding disable risks
                    // accidental pointer lockout.
                    Target::Enabled(true) => {
                        entry = entry.shortcut(Shortcut::function(7).any_modifiers());
                    }
                    Target::Step(-1) => {
                        entry = entry
                            .shortcut(Shortcut::named(Shared::Left).any_modifiers())
                            .shortcut(Shortcut::named(Shared::Minus).any_modifiers())
                    }
                    Target::Step(1) => {
                        entry = entry
                            .shortcut(Shortcut::named(Shared::Right).any_modifiers())
                            .shortcut(Shortcut::named(Shared::Plus).any_modifiers())
                    }
                    _ => {}
                }
                entry
            },
        ));
        table.commands.extend([
            Command::new(10_000, t("Previous device"), Common::ChevronUp)
                .enabled(self.visible_devices().next().is_some())
                .shortcut(Shortcut::named(Shared::Up).any_modifiers()),
            Command::new(10_001, t("Next device"), Common::ChevronDown)
                .enabled(self.visible_devices().next().is_some())
                .shortcut(Shortcut::named(Shared::Down).any_modifiers()),
            Command::new(10_002, t("Dismiss message"), Common::Close)
                .enabled(!self.message.is_empty())
                .shortcut(Shortcut::named(Shared::Escape).any_modifiers()),
            Command::new(10_003, t("Scroll settings up"), Common::ChevronUp)
                .shortcut(Shortcut::named(Shared::PageUp).any_modifiers()),
            Command::new(10_004, t("Scroll settings down"), Common::ChevronDown)
                .shortcut(Shortcut::named(Shared::PageDown).any_modifiers()),
            // A fixed action, so the positions of the commands above never move.
            Command::new(10_005, t("Forget device history"), Common::Grip)
                .enabled(self.offers_forget_history()),
        ]);
        table
    }
    pub fn run_table_command(&mut self, action: u32) -> bool {
        if !self.command_table().get(action).is_some_and(|c| c.enabled) {
            return false;
        }
        match action {
            10_000 => return self.key(Key::PreviousDevice),
            10_001 => return self.key(Key::NextDevice),
            10_002 => return self.key(Key::Dismiss),
            10_003 => return self.key(Key::SettingsUp),
            10_004 => return self.key(Key::SettingsDown),
            10_005 => return self.forget_history(),
            _ => {}
        }
        let Some((target, _)) = self.command_targets().get(action as usize).cloned() else {
            return false;
        };
        self.activate_command_target(target);
        true
    }
}

#[cfg(test)]
mod tests {
    use seeddesk_settings_ui::test_support::{AppearanceGuard, ControlledLane};

    fn recorded(inventory: Inventory) -> (fixture::Desktop, App) {
        let sent = fixture::recording(inventory);
        let app = fixture::app_recording(&sent);
        sent.forget();
        (sent, app)
    }

    fn recorded_two_devices() -> (fixture::Desktop, App) {
        recorded(fixture::two_devices())
    }

    fn ops_of(requests: &[serde_json::Value]) -> Vec<&str> {
        requests
            .iter()
            .map(|request| request["operation"].as_str().unwrap_or_default())
            .collect()
    }

    fn operations(sent: &fixture::Desktop) -> Vec<String> {
        ops_of(&sent.take())
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    fn finish_next(jobs: &ControlledLane<Job, WorkResult>) {
        let (job, send) = jobs.pop_first();
        send.send(job.run()).unwrap();
    }

    fn click(app: &mut App, area: crate::mouse::geom::Rect) {
        let (x, y) = (f64::from(area.centre_x()), f64::from(area.centre_y()));
        app.press(x, y);
        app.release(x, y);
    }

    fn command_id(app: &App, target: Target) -> u32 {
        app.command_targets()
            .iter()
            .position(|(found, _)| *found == target)
            .unwrap() as u32
    }

    fn stand_devices(inventory: Inventory) {
        service::stand_a_desktop_up(move |_| Ok(service::devices_answer(&inventory)));
    }

    #[test]
    fn wheel_commands_choose_absolute_amount_and_reset_only_that_override() {
        let (sent, mut app) = recorded_two_devices();
        app.select(2);
        app.set_enabled(false);
        sent.forget();
        let action = command_id(&app, Target::WheelAmount(200));
        assert!(app.run_table_command(action));
        let requests = sent.take();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["settings"]["wheel_scroll_factor"], 2.0);
        assert_eq!(requests[0]["settings"]["enabled"], false);
        assert!(app.command_table().get(action).unwrap().checked);
        let reset = command_id(&app, Target::ResetWheelAmount);
        assert!(app.run_table_command(reset));
        let requests = sent.take();
        assert_eq!(requests.len(), 1);
        assert!(requests[0]["settings"]["wheel_scroll_factor"].is_null());
        assert_eq!(requests[0]["settings"]["enabled"], false);
        assert!(app.command_table().get(reset).unwrap().checked);
        assert_eq!(app.wheel_scroll_factor(), Some(1.0));
    }

    #[test]
    fn slow_work_keeps_controls_usable_and_only_the_latest_choice_is_sent_next() {
        let mut app = fixture::app(fixture::two_devices());
        let jobs = ControlledLane::new();
        app.start_worker = jobs.starter();
        app.commit_speed(12);
        assert!(app.work.is_busy());
        assert!(app.saving_speed());
        assert!(!app.saving_switch(Switch::PrimaryButton));
        app.commit_speed(14);
        app.commit_speed(16);
        assert_eq!(jobs.len(), 1, "one admitted worker");
        assert_eq!(
            app.queued.len(),
            1,
            "the latest speed replaces the waiting speed"
        );
        assert_eq!(app.speed_notch(), Some(16));
        assert!(!app.poll(), "a slow worker never waits in poll");
        assert!(app.select(2), "device navigation remains usable");
        app.select(1);
        finish_next(&jobs);
        assert!(app.poll());
        assert_eq!(jobs.len(), 1);
        let (job, send) = jobs.pop_first();
        let Job::Change { pending, .. } = &job else {
            panic!("latest mutation");
        };
        assert_eq!(pending.ask.exact, Intent::Speed(16));
        send.send(job.run()).unwrap();
        app.poll();
        assert!(!app.work.is_busy());
        assert_eq!(app.speed_notch(), Some(16));
    }

    #[test]
    fn reset_can_supersede_the_first_pending_override_and_later_choices_survive_reset() {
        let mut app = fixture::app(fixture::two_devices());
        let jobs = ControlledLane::new();
        app.start_worker = jobs.starter();
        app.choose(Switch::PrimaryButton, 1);
        assert!(app.overridden(), "Reset sees the override still saving");
        assert!(app.reset());
        assert!(app.resetting());
        assert_eq!(app.answer(Switch::PrimaryButton), Some(0));
        app.choose(Switch::ScrollDirection, 1);
        assert_eq!(
            app.queued.len(),
            2,
            "a choice after Reset keeps both intentions"
        );
        app.start_worker = Box::new(start_worker);
        finish_next(&jobs);
        app.poll();
        assert_eq!(app.device().unwrap().configured.left_handed, None);
        assert_eq!(app.device().unwrap().configured.natural_scroll, Some(true));
    }

    #[test]
    fn queued_switches_keep_independent_choices_and_a_stale_failure_cannot_replace_them() {
        let mut app = fixture::app(fixture::two_devices());
        let jobs = ControlledLane::new();
        app.start_worker = jobs.starter();
        app.choose(Switch::PrimaryButton, 1);
        app.choose(Switch::ScrollDirection, 1);
        app.choose(Switch::PrimaryButton, 0);
        assert_eq!(app.answer(Switch::PrimaryButton), Some(0));
        assert_eq!(app.answer(Switch::ScrollDirection), Some(1));
        app.start_worker = Box::new(start_worker);
        jobs.reply(
            0,
            WorkResult {
                result: Err(Failure::Unreachable("old save failed".into())),
                fresh: None,
            },
        );
        app.poll();
        assert!(!app.status().text.contains("old save failed"));
        assert_eq!(app.answer(Switch::PrimaryButton), Some(0));
        assert_eq!(app.answer(Switch::ScrollDirection), Some(1));
    }

    #[test]
    fn successive_settings_wheel_events_keep_the_pointer_and_cancel_the_gesture() {
        use seeddesk_ui::appearance::{Snapshot, TextSize};
        let mut appearance = Snapshot::default();
        appearance.preferences.text_size = TextSize::LARGEST;
        let _restore = AppearanceGuard::adopt(appearance);
        let mut app = fixture::app(fixture::two_devices());
        app.select(2);
        app.resized(theme::MINIMUM_WIDTH as i32, theme::MINIMUM_HEIGHT as i32);
        let placed = layout::compute(&app);
        assert!(placed.settings_extent.scrolls());
        let point = (f64::from(placed.rail.area.right() + 30), 100.0);
        app.pointer_moved(point.0, point.1, 0);
        app.pressed = Some(Target::Refresh);
        assert!(app.wheel(1));
        let first = app.settings_scroll.offset();
        assert!(first > 0);
        assert_eq!(app.pointer, Some(point));
        assert!(app.pressed.is_none() && app.dragging.is_none() && app.hold.is_none());
        assert!(app.wheel(-1));
        assert_eq!(app.settings_scroll.offset(), 0);
        assert_eq!(app.pointer, Some(point));
        app.pointer_left();
        assert!(app.pointer.is_none());
    }

    use super::*;
    use crate::mouse::fixture;
    use crate::mouse::service::{Acceleration, Kind, Settings};

    #[test]
    fn unused_interfaces_stay_available_without_stealing_the_selected_mouse() {
        let mut devices = fixture::many_devices(5);
        for device in &mut devices.devices {
            device.motion_observed = Some(device.device == 3);
        }
        let mut app = fixture::app(devices.clone());
        assert_eq!(app.selected, Some(3));
        assert_eq!(layout::compute(&app).rail.rows[0].at, 2);
        assert_eq!(app.visible_devices().count(), 1);
        assert!(!app.select(1));
        assert!(!app.key(Key::NextDevice));
        app.toggle_filter();
        assert_eq!(app.visible_devices().count(), 5);
        assert_eq!(app.selected, Some(3));
        app.select(5);
        app.toggle_filter();
        assert_eq!(app.selected, Some(3));
        devices.devices[4].motion_observed = Some(true);
        app.accept(devices.clone(), "refreshed");
        assert_eq!(app.selected, Some(3));
        assert!(app.key(Key::NextDevice));
        assert_eq!(app.selected, Some(5));
        devices.devices.retain(|device| device.device != 5);
        app.accept(devices, "disconnected");
        assert_eq!(app.selected, Some(3));
    }

    #[test]
    fn an_unused_device_is_not_reported_as_disconnected() {
        let mut devices = fixture::two_devices();
        for device in &mut devices.devices {
            device.motion_observed = Some(false);
        }
        let mut app = fixture::app(devices);
        assert_eq!(app.selected, None);
        assert!(app.empty_message().0.contains("moved the pointer"));
        assert!(app.empty_message().1.contains("Show all devices"));
        app.toggle_filter();
        assert_eq!(app.selected, Some(1));
        assert_eq!(app.visible_devices().count(), 2);
    }

    #[test]
    fn filtered_scrolling_and_keyboard_navigation_use_visible_positions() {
        let mut devices = fixture::many_devices(40);
        for device in &mut devices.devices {
            device.motion_observed = Some(device.device % 2 == 0);
        }
        let mut app = fixture::app(devices);
        app.scroll_rail(100);
        let rows = layout::compute(&app).rail.rows;
        assert_eq!(rows.last().unwrap().device, 40);
        assert!(rows.iter().all(|row| row.device % 2 == 0));
        for _ in 0..30 {
            app.key(Key::NextDevice);
        }
        assert_eq!(app.selected, Some(40));
        assert!(layout::compute(&app)
            .rail
            .rows
            .iter()
            .any(|row| row.device == 40));
    }

    #[test]
    fn a_window_starts_on_the_first_device_the_desktop_named() {
        let app = fixture::app(fixture::two_devices());
        assert_eq!(app.selected, Some(1));
        assert_eq!(app.device().map(|device| device.kind), Some(Kind::Mouse));
        assert!(app.answered);
        assert_eq!(app.status(), Words::quiet(t(RESTING_MESSAGE)));
    }

    #[test]
    fn a_desktop_that_never_answered_says_so_rather_than_showing_an_empty_list() {
        service::stand_a_desktop_up(|_| Err(service::unreachable_answer("nothing is listening")));
        let mut app = App::new(fixture::text());
        assert!(!app.answered);
        let line = app.status();
        assert!(line.is_trouble(), "{line:?}");
        assert!(
            line.text.contains("could not be reached"),
            "the reason it could not ask is kept rather than thrown away: {line:?}"
        );
        // And once that has been taken back, the window still does not pretend
        // that nothing being listed means nothing is plugged in.
        app.key(Key::Dismiss);
        let line = app.status();
        assert!(line.is_trouble(), "{line:?}");
        assert!(line.text.contains("has not answered"), "{line:?}");
    }

    #[test]
    fn choosing_a_switch_sends_only_that_switch_and_keeps_what_was_chosen_before() {
        let (sent, mut app) = recorded_two_devices();
        app.choose(Switch::PrimaryButton, 1);
        app.choose(Switch::ScrollDirection, 1);
        let requests = sent.take();
        let last = requests.last().expect("two changes");
        assert_eq!(last["operation"], "set");
        assert_eq!(last["device"], 1);
        assert_eq!(last["settings"]["left_handed"], true);
        assert_eq!(last["settings"]["natural_scroll"], true);
        assert!(
            last["settings"]["speed"].is_null(),
            "an untouched setting stays the desktop's own"
        );
    }

    /// Each half of a switch's segmented row is pressed like a button: a
    /// press and release on it chooses that answer, and one let go of
    /// somewhere else chooses nothing.
    #[test]
    fn a_press_on_an_answer_of_a_switch_chooses_it() {
        let mut app = fixture::app(fixture::two_devices());
        let card = layout::compute(&app)
            .switches
            .iter()
            .find(|entry| entry.switch == Switch::PrimaryButton)
            .expect("the switch is on the window")
            .card;
        let centre = |area: crate::mouse::geom::Rect| {
            (f64::from(area.centre_x()), f64::from(area.centre_y()))
        };
        assert_eq!(app.answer(Switch::PrimaryButton), Some(0));
        let (x, y) = centre(card.answers[1]);
        app.press(x, y);
        let (away_x, away_y) = centre(card.title);
        app.release(away_x, away_y);
        assert_eq!(
            app.answer(Switch::PrimaryButton),
            Some(0),
            "let go of somewhere else, nothing was pressed"
        );
        click(&mut app, card.answers[1]);
        assert_eq!(app.answer(Switch::PrimaryButton), Some(1));
        click(&mut app, card.answers[0]);
        assert_eq!(app.answer(Switch::PrimaryButton), Some(0));
    }

    #[test]
    fn pressing_a_wheel_answer_saves_it_and_default_withdraws_only_it() {
        let (sent, mut app) = recorded_two_devices();
        app.choose(Switch::PrimaryButton, 1);
        sent.forget();
        let default = model::WHEEL_PERCENTS.len();
        assert_eq!(app.wheel_answer(), Some(default));
        let press = |app: &mut App, answer: usize| {
            let wheel = layout::compute(app).wheel.expect("a wheel to change");
            click(app, wheel.answers[answer]);
        };
        for (answer, percent) in model::WHEEL_PERCENTS.into_iter().enumerate() {
            press(&mut app, answer);
            assert_eq!(app.wheel_answer(), Some(answer));
            assert_eq!(
                crate::mouse::paint::wheel_amount_reading(&app),
                format!("Wheel scroll amount: {percent}%")
            );
            let requests = sent.take();
            assert_eq!(requests.len(), 1);
            assert_eq!(
                requests[0]["settings"]["wheel_scroll_factor"],
                f64::from(percent) / 100.0
            );
        }
        press(&mut app, default);
        assert_eq!(app.wheel_answer(), Some(default));
        let requests = sent.take();
        assert!(requests[0]["settings"]["wheel_scroll_factor"].is_null());
        assert_eq!(requests[0]["settings"]["left_handed"], true);

        app.set_wheel_scroll_factor(0.3);
        assert_eq!(app.wheel_answer(), None, "no answer offered stands");
        assert_eq!(
            crate::mouse::paint::wheel_amount_reading(&app),
            "Wheel scroll amount: 30%"
        );
    }

    #[test]
    fn the_scrollbars_are_dragged_and_change_nothing_else() {
        let (sent, mut app) = recorded(fixture::many_devices(40));
        app.resized(850, 622);
        let drag = |app: &mut App, bar: seeddesk_app_widgets::scrollbar::Scrollbar| {
            let (x, y) = bar.thumb.middle();
            assert!(app.press(x, y));
            let damage = app.motion_damage(x, f64::from(bar.track.bottom()) + 50.0, 10);
            assert_ne!(damage, seeddesk_app_drawing::frames::Damage::Nothing);
            app.release(x, y);
            assert!(!app.rail_scroll.held() && !app.settings_scroll.held());
        };
        let placed = layout::compute(&app);
        drag(&mut app, placed.rail.bar);
        assert_eq!(app.rail_scroll.offset(), placed.rail.extent.furthest());
        assert_eq!(app.settings_scroll.offset(), 0);
        drag(&mut app, placed.settings_bar);
        assert_eq!(
            app.settings_scroll.offset(),
            placed.settings_extent.furthest()
        );
        assert_eq!(app.selected, Some(1));
        assert!(sent.take().is_empty());
    }

    #[test]
    fn a_search_result_brings_the_wheel_card_into_view() {
        let mut app = fixture::app(fixture::two_devices());
        app.resized(850, theme::MINIMUM_HEIGHT as i32);
        let shown = |app: &App| {
            let layout = layout::compute(app);
            let wheel = layout.wheel.expect("a wheel to change").area;
            layout.settings.intersect(wheel) == wheel
        };
        assert!(!shown(&app));
        assert!(app.reveal("Wheel scroll amount"));
        assert!(shown(&app));
        assert!(!app.reveal("Tap to click"));
    }

    #[test]
    fn a_device_only_the_history_refuses_offers_to_forget_it_in_resets_place() {
        let mut devices = fixture::two_devices();
        devices.history = true;
        devices.devices[0].problem =
            Some("Devices have reported this same identity and connection.".to_owned());
        devices.devices[0].forgettable = true;
        let (desktop, mut app) = recorded(devices);
        app.select(2);
        let placed = layout::compute(&app);
        assert_eq!(
            placed.header_action,
            Target::Reset,
            "a changeable device resets"
        );
        assert!(
            !placed.enabled(&app, Target::Reset),
            "nothing was chosen for it"
        );
        let forget = 10_005;
        assert!(
            app.command_table().get(forget).unwrap().enabled,
            "the command sheet offers it whenever there is history"
        );

        app.select(1);
        assert!(!app.changeable());
        let placed = layout::compute(&app);
        assert_eq!(placed.header_action, Target::ForgetHistory);
        let (x, y) = (
            f64::from(placed.reset.centre_x()),
            f64::from(placed.reset.centre_y()),
        );
        assert_eq!(placed.target(x, y), Some(Target::ForgetHistory));
        assert!(placed.enabled(&app, Target::ForgetHistory));
        assert_eq!(
            crate::mouse::paint::header_action_label(&app, placed.header_action),
            "Forget device history"
        );
        assert_eq!(operations(&desktop), Vec::<String>::new());
        click(&mut app, placed.reset);
        assert_eq!(operations(&desktop), ["forget_history"]);
        assert!(app.changeable());
        assert_eq!(app.status().text, "Device history forgotten.");
        assert!(!app.status().is_trouble());
        let placed = layout::compute(&app);
        assert_eq!(placed.header_action, Target::Reset);
        assert!(!app.command_table().get(forget).unwrap().enabled);
        assert!(!app.forget_history(), "nothing is left to forget");
        assert_eq!(operations(&desktop), Vec::<String>::new());
    }

    #[test]
    fn a_switch_a_device_does_not_offer_is_refused_without_asking_the_desktop() {
        let (sent, mut app) = recorded_two_devices();
        app.choose(Switch::Tap, 1);
        assert!(sent.take().is_empty(), "a plain mouse has no tapping");
        let line = app.status();
        assert!(line.is_trouble());
        assert_eq!(line.text, Switch::Tap.unavailable());
    }

    #[test]
    fn a_touchpad_offers_the_switches_a_mouse_does_not() {
        let mut app = fixture::app(fixture::two_devices());
        app.select(2);
        assert!(app.offers(Switch::Tap));
        assert!(app.offers(Switch::WhileTyping));
        assert!(app.offers(Switch::Acceleration));
        app.select(1);
        assert!(!app.offers(Switch::Tap));
        assert!(!app.offers(Switch::WhileTyping));
    }

    #[test]
    fn acceleration_is_asked_for_as_the_profile_the_desktop_names() {
        let (sent, mut app) = recorded_two_devices();
        app.choose(Switch::Acceleration, 1);
        let requests = sent.take();
        assert_eq!(requests[0]["settings"]["acceleration"], "adaptive");
        app.choose(Switch::Acceleration, 0);
        assert_eq!(sent.take()[0]["settings"]["acceleration"], "flat");
    }

    fn hold_speed(app: &mut App) -> (f64, f64) {
        let rail = layout::compute(app).speed.slider.rail;
        let y = f64::from(rail.centre_y());
        app.press(f64::from(rail.x + rail.width / 2), y);
        let x = f64::from(rail.right() - 1);
        app.pointer_moved(x, y, 10);
        assert_eq!(app.pressed, Some(Target::Track));
        (x, y)
    }

    #[test]
    fn device_navigation_cancels_a_speed_drag_without_saving_to_its_replacement() {
        for commands in [vec![10_001], vec![10_001, 10_000], vec![10_000]] {
            let sent = fixture::recording(fixture::two_devices());
            let mut app = fixture::app_recording(&sent);
            if commands == [10_000] {
                app.select(2);
            }
            let before = app.inventory.clone();
            let (x, y) = hold_speed(&mut app);
            sent.forget();
            for command in commands {
                app.run_table_command(command);
            }
            assert!(app.pressed.is_none() && app.dragging.is_none() && app.hold.is_none());
            app.pointer_moved(x, y, 20);
            assert!(!app.release(x, y));
            assert!(sent.take().is_empty());
            assert_eq!(app.inventory, before);
            let (x, y) = hold_speed(&mut app);
            app.release(x, y);
            let requests = sent.take();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0]["device"], app.selected.unwrap());
        }
    }

    #[test]
    fn a_refresh_only_cancels_the_drag_when_the_selected_identity_changes() {
        for removed in [false, true] {
            let (sent, mut app) = recorded_two_devices();
            let jobs = ControlledLane::new();
            app.start_worker = jobs.starter();
            app.refresh();
            let (x, y) = hold_speed(&mut app);
            let mut inventory = fixture::two_devices();
            if removed {
                inventory.devices.remove(0);
            }
            jobs.reply(
                0,
                WorkResult {
                    result: Ok(inventory),
                    fresh: None,
                },
            );
            app.poll();
            app.start_worker = Box::new(start_worker);
            sent.forget();
            app.release(x, y);
            let requests = sent.take();
            if removed {
                assert_eq!(app.selected, Some(2));
                assert!(requests.is_empty());
            } else {
                assert_eq!(requests.len(), 1);
                assert_eq!(requests[0]["device"], 1);
            }
        }
        let mut app = fixture::app(fixture::two_devices());
        let (x, y) = hold_speed(&mut app);
        app.accept(Inventory::default(), "disconnected");
        assert_eq!(app.selected, None);
        assert!(!app.release(x, y));

        let mut inventory = fixture::two_devices();
        inventory.devices[0].motion_observed = Some(true);
        inventory.devices[1].motion_observed = Some(false);
        let mut app = fixture::app(inventory);
        app.toggle_filter();
        app.select(2);
        let (x, y) = hold_speed(&mut app);
        app.toggle_filter();
        assert_eq!(app.selected, Some(1));
        assert!(!app.release(x, y));
    }

    #[test]
    fn the_speed_is_asked_for_one_notch_at_a_time() {
        let (sent, mut app) = recorded_two_devices();
        assert_eq!(app.speed_notch(), Some(model::NOTCHES / 2));
        app.step_speed(1);
        let asked = sent.take()[0]["settings"]["speed"]
            .as_f64()
            .expect("a speed");
        assert!((asked - model::speed_of(model::NOTCHES / 2 + 1)).abs() < 1e-12);
    }

    #[test]
    fn the_speed_never_leaves_the_scale_however_often_it_is_stepped() {
        let mut app = fixture::app(fixture::two_devices());
        for _ in 0..(model::NOTCHES + 8) {
            app.step_speed(1);
        }
        assert_eq!(app.speed_notch(), Some(model::NOTCHES));
        for _ in 0..(model::NOTCHES * 2 + 8) {
            app.step_speed(-1);
        }
        assert_eq!(app.speed_notch(), Some(model::SLOWEST_NOTCH));
    }

    /// A pointer slow enough to be unusable is one nobody can use to make it
    /// faster again, so the scale stops above that — everywhere it is driven
    /// from, and whatever the device was left on beforehand.
    #[test]
    fn the_pointer_can_never_be_set_slow_enough_to_stop_being_a_pointer() {
        let sent = fixture::recording(fixture::two_devices());
        let mut app = fixture::app_recording(&sent);
        let track = layout::compute(&app).speed.slider.rail;
        for aimed in [
            f64::from(track.x) - 400.0,
            f64::from(track.x),
            f64::from(track.x) + 1.0,
        ] {
            app.press(
                f64::from(track.x + track.width / 2),
                f64::from(track.centre_y()),
            );
            app.pointer_moved(aimed, f64::from(track.centre_y()), 10);
            app.release(aimed, f64::from(track.centre_y()));
            assert_eq!(app.speed_notch(), Some(model::SLOWEST_NOTCH), "{aimed}");
        }
        for notches in [-1, -model::NOTCHES] {
            app.step_speed(notches);
            assert_eq!(app.speed_notch(), Some(model::SLOWEST_NOTCH));
        }
        app.key(Key::Slower);
        assert_eq!(
            app.speed_notch(),
            Some(model::SLOWEST_NOTCH),
            "the minus key"
        );
        app.commit_speed(0);
        assert_eq!(app.speed_notch(), Some(model::SLOWEST_NOTCH));
        for request in sent.take() {
            if let Some(speed) = request["settings"]["speed"].as_f64() {
                assert!(
                    speed >= model::speed_of(model::SLOWEST_NOTCH) - 1e-12,
                    "the desktop was asked for {speed}"
                );
            }
        }
        let layout = layout::compute(&app);
        assert!(!layout.enabled(&app, Target::Step(-1)));
        assert!(layout.enabled(&app, Target::Step(1)));
    }

    /// Guards against hotplug or desktop reload invalidating the device-list snapshot between press
    /// and delivery, so the user does not have to press controls twice.
    #[test]
    fn a_change_aimed_at_a_device_list_that_moved_on_is_asked_for_again() {
        let (sent, mut app) = recorded_two_devices();
        sent.moved_on();
        app.choose(Switch::PrimaryButton, 1);
        assert_eq!(operations(&sent), ["set", "query", "set"]);
        assert_eq!(app.answer(Switch::PrimaryButton), Some(1));
        assert!(app.chosen(Switch::PrimaryButton));
        let line = app.status();
        assert!(
            !line.is_trouble(),
            "nothing was put to the person: {line:?}"
        );
        assert_eq!(line.text, "Primary button: Right.");
    }

    /// Guards against Window A's automatic retry overwriting Window B's newer speed choice; the
    /// desktop must retire A's stale ask and show B's value.
    #[test]
    fn an_automatic_retry_never_replaces_a_later_choice_from_another_window() {
        use std::cell::RefCell;
        use std::rc::Rc;

        const OTHER_WINDOW: u64 = 4242;
        let mut first = fixture::two_devices();
        first.epoch = 7;
        let mut later = first.clone();
        later.serial += 1;
        later.choices = 1;
        later.devices[0].configured.speed = Some(model::speed_of(2));
        later.devices[0].current.speed = Some(model::speed_of(2));
        let requests = Rc::new(RefCell::new(Vec::new()));
        let recorded = Rc::clone(&requests);
        let state = Rc::new(RefCell::new(first.clone()));
        let shared = Rc::clone(&state);
        service::stand_a_desktop_up(move |body| {
            let request: serde_json::Value = serde_json::from_slice(body).unwrap();
            recorded.borrow_mut().push(request.clone());
            if request["operation"] == "query" {
                return Ok(service::devices_answer(&shared.borrow()));
            }
            let inventory = shared.borrow();
            if request["serial"].as_u64() != Some(inventory.serial) {
                return Ok(service::refusal_answer(
                    "Device settings are changing. Refresh the list and try again.",
                ));
            }
            // The desktop's rule: another window chose speed at count 1.
            let authority = &request["authority"];
            let foreign =
                authority["origin"].as_u64() != Some(OTHER_WINDOW) && inventory.choices >= 1;
            if authority["epoch"].as_u64() != Some(inventory.epoch)
                || (foreign && authority["since"].as_u64().unwrap() < 1)
            {
                return Ok(service::superseded_answer());
            }
            Ok(service::devices_answer(&inventory))
        });
        let mut app = App::new(fixture::text());
        requests.borrow_mut().clear();
        // Window B chooses a different speed; this window is not told.
        *state.borrow_mut() = later.clone();
        app.commit_speed(model::NOTCHES);
        let sent = requests.take();
        assert_eq!(ops_of(&sent), ["set", "query", "set", "query"]);
        for change in [&sent[0], &sent[2]] {
            assert_eq!(change["authority"]["since"], 0, "the press's own basis");
            assert_eq!(change["authority"]["epoch"], 7);
            assert_eq!(change["authority"]["chosen"], serde_json::json!(["speed"]));
        }
        assert_eq!(
            sent[0]["authority"]["origin"],
            sent[2]["authority"]["origin"]
        );
        assert_eq!(
            sent[2]["serial"], later.serial,
            "asked against the fresh list"
        );
        assert_eq!(app.speed_notch(), Some(2), "window B's choice stands");
        assert!(!app.saving_speed());
        let line = app.status();
        assert!(line.is_trouble(), "{line:?}");
        assert!(line.text.contains("changed in another window"), "{line:?}");
        // A new press is the person's own later choice, decided against the
        // count this window has now been told.
        app.commit_speed(model::NOTCHES);
        assert_eq!(requests.borrow()[0]["authority"]["since"], 1);
    }

    #[test]
    fn a_change_is_never_retried_on_a_different_device_after_disconnection() {
        use std::cell::RefCell;
        use std::rc::Rc;

        for intent in [
            Intent::Answer(Switch::PrimaryButton, 1),
            Intent::Step(1),
            Intent::Speed(model::NOTCHES),
            Intent::WheelFactor(Some(0.25_f64.to_bits())),
            Intent::Reset,
        ] {
            let mut before = fixture::two_devices();
            before.devices[0].configured.speed = Some(0.0);
            let mut after = before.clone();
            after.serial += 1;
            after.devices.remove(0);
            let requests = Rc::new(RefCell::new(Vec::new()));
            let recorded = Rc::clone(&requests);
            service::stand_a_desktop_up(move |body| {
                let request: serde_json::Value = serde_json::from_slice(body).unwrap();
                let first = recorded.borrow().is_empty();
                recorded.borrow_mut().push(request.clone());
                if request["operation"] == "query" {
                    Ok(service::devices_answer(if first {
                        &before
                    } else {
                        &after
                    }))
                } else {
                    Ok(service::refusal_answer("The selected device disconnected."))
                }
            });
            let mut app = App::new(fixture::text());
            assert_eq!(app.selected, Some(1));
            assert!(app.carry_out(intent));
            let requests = requests.borrow();
            let operation = if intent == Intent::Reset {
                "reset"
            } else {
                "set"
            };
            assert_eq!(
                ops_of(&requests),
                ["query", operation, "query"],
                "{intent:?} must not send a second change"
            );
            assert_eq!(requests[1]["device"], 1);
            assert_eq!(app.selected, Some(2));
            assert_eq!(app.device().unwrap().configured, Settings::default());
            assert_eq!(
                app.status(),
                Words::trouble(
                    "That device is no longer connected. Choose a device and try again."
                )
            );
        }
    }

    #[test]
    fn a_speed_step_that_had_to_be_asked_for_again_still_moves_one_notch() {
        let (sent, mut app) = recorded_two_devices();
        let before = app.speed_notch().expect("a speed");
        sent.moved_on();
        app.step_speed(1);
        assert_eq!(app.speed_notch(), Some(before + 1));
        assert!(!app.status().is_trouble(), "{:?}", app.status());
    }

    #[test]
    fn a_completed_save_refusal_retries_the_exact_idle_step_without_an_extra_notch() {
        let (sent, mut app) = recorded_two_devices();
        let before = app.speed_notch().unwrap();
        sent.fails_saving(1);
        assert!(app.step_speed(1));
        let requests = sent.take();
        assert_eq!(ops_of(&requests), ["set", "query", "set"]);
        assert_eq!(requests[0]["settings"], requests[2]["settings"]);
        assert_eq!(
            requests[2]["serial"],
            requests[0]["serial"].as_u64().unwrap() + 1
        );
        assert_eq!(app.speed_notch(), Some(before + 1));
        assert!(!app.inventory.unsaved);
        assert!(!app.status().is_trouble());
    }

    #[test]
    fn same_choice_activation_retries_unsaved_answers_speed_and_reset_only_when_requested() {
        for intent in [
            Intent::Answer(Switch::PrimaryButton, 1),
            Intent::Speed(8),
            Intent::WheelFactor(Some(0.25_f64.to_bits())),
            Intent::WheelFactor(None),
            Intent::Reset,
        ] {
            let mut inventory = fixture::two_devices();
            inventory.devices[0].configured.speed = Some(0.0);
            inventory.devices[0].configured.wheel_scroll_factor = Some(2.0);
            inventory.devices[0].current.wheel_scroll_factor = Some(2.0);
            let (sent, mut app) = recorded(inventory);
            sent.fails_saving(2);
            assert!(app.carry_out(intent));
            let requests = sent.take();
            assert_eq!(requests.len(), 3, "one bounded recovery: {intent:?}");
            let operation = if intent == Intent::Reset {
                "reset"
            } else {
                "set"
            };
            assert_eq!(ops_of(&requests), [operation, "query", operation]);
            assert_eq!(requests[0]["settings"], requests[2]["settings"]);
            assert!(app.inventory.unsaved);
            assert!(app.status().is_trouble());
            assert!(!app.poll(), "idle never retries a preference write");
            assert!(sent.take().is_empty());
            if intent == Intent::Reset {
                assert!(app.overridden(), "the failed reset can be requested again");
            }
            assert!(app.carry_out(intent));
            let retry = sent.take();
            // The second failed save advanced the live serial after our last
            // readback. This new explicit activation gets its own one bounded
            // reconciliation, retaining the exact original choice throughout.
            assert_eq!(ops_of(&retry), [operation, "query", operation]);
            assert_eq!(retry[0]["settings"], requests[0]["settings"]);
            assert_eq!(retry[2]["settings"], requests[0]["settings"]);
            assert_eq!(retry[0]["device"], requests[0]["device"]);
            assert_eq!(retry[2]["device"], requests[0]["device"]);
            assert_eq!(retry[0]["serial"], requests[2]["serial"]);
            assert_eq!(retry[2]["serial"], retry[0]["serial"].as_u64().unwrap() + 1);
            assert!(!app.inventory.unsaved);
            assert!(!app.status().is_trouble());
            if intent != Intent::Reset {
                assert!(!app.carry_out(intent));
            }
            assert!(sent.take().is_empty(), "a saved same choice is a no-op");
        }
    }

    #[test]
    fn wheel_amount_is_exact_and_independent_and_reset_only_withdraws_its_choice() {
        let mut inventory = fixture::two_devices();
        inventory.devices[0].configured.speed = Some(0.5);
        inventory.devices[0].current.speed = Some(0.5);
        let (sent, mut app) = recorded(inventory);
        assert_eq!(app.wheel_scroll_factor(), Some(1.0));
        assert!(app.offers_wheel_scroll_factor());
        assert!(!app.wheel_scroll_factor_chosen());
        assert!(app.set_wheel_scroll_factor(0.25));
        assert_eq!(app.wheel_scroll_factor(), Some(0.25));
        assert!(app.wheel_scroll_factor_chosen());
        assert!(!app.saving_wheel_scroll_factor());
        let requests = sent.take();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["settings"]["wheel_scroll_factor"], 0.25);
        assert_eq!(requests[0]["settings"]["speed"], 0.5);
        assert!(!app.set_wheel_scroll_factor(0.25));
        assert!(sent.take().is_empty());
        app.select(2);
        assert_eq!(app.wheel_scroll_factor(), Some(1.0));
        app.select(1);
        assert!(app.reset_wheel_scroll_factor());
        assert_eq!(app.wheel_scroll_factor(), Some(1.0));
        assert!(!app.wheel_scroll_factor_chosen());
        assert_eq!(app.device().unwrap().configured.speed, Some(0.5));
        let requests = sent.take();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0]["operation"], "set",
            "wheel-only reset preserves other choices"
        );
        assert!(requests[0]["settings"].get("wheel_scroll_factor").is_none());
        assert_eq!(requests[0]["settings"]["speed"], 0.5);
        for factor in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -1.0] {
            assert!(app.set_wheel_scroll_factor(factor));
            assert!(app.status().is_trouble());
        }
        assert!(
            sent.take().is_empty(),
            "invalid input is refused before any request"
        );
        assert_eq!(app.wheel_scroll_factor(), Some(1.0));
    }

    #[test]
    fn pending_wheel_changes_coalesce_without_replacing_other_controls() {
        let mut app = fixture::app(fixture::two_devices());
        let jobs = ControlledLane::new();
        app.start_worker = jobs.starter();
        app.set_wheel_scroll_factor(0.5);
        assert!(app.saving_wheel_scroll_factor());
        app.set_wheel_scroll_factor(0.25);
        app.commit_speed(14);
        app.set_wheel_scroll_factor(2.0);
        assert_eq!(
            app.queued.len(),
            2,
            "one newest wheel choice and independent speed"
        );
        assert_eq!(app.wheel_scroll_factor(), Some(2.0));
        assert_eq!(jobs.len(), 1);
        assert!(!app.poll());
        finish_next(&jobs);
        app.start_worker = Box::new(start_worker);
        app.poll();
        assert_eq!(app.wheel_scroll_factor(), Some(2.0));
        assert_eq!(app.speed_notch(), Some(14));
        assert!(!app.saving_wheel_scroll_factor());
        assert!(!app.work.is_busy());
    }

    #[test]
    fn manual_enable_intent_preserves_other_choices_and_retries_the_same_disabled_state() {
        let (sent, mut app) = recorded_two_devices();
        assert!(!app.offers_enabled());
        assert!(app.set_enabled(false));
        assert!(
            sent.take().is_empty(),
            "unsupported devices issue no change"
        );
        app.select(2);
        assert!(app.offers_enabled());
        assert_eq!(app.enabled(), Some(true));
        app.choose(Switch::Tap, 1);
        sent.forget();
        sent.fails_saving(1);
        assert!(app.set_enabled(false));
        let requests = sent.take();
        assert_eq!(ops_of(&requests), ["set", "query", "set"]);
        assert_eq!(requests[0]["settings"], requests[2]["settings"]);
        assert_eq!(requests[2]["settings"]["enabled"], false);
        assert_eq!(requests[2]["settings"]["tap"], true);
        assert_eq!(app.enabled(), Some(false));
        assert!(
            app.offers_enabled(),
            "disabled touchpads remain reachable for keyboard re-enable"
        );
        assert!(app.set_enabled(true));
        assert_eq!(app.enabled(), Some(true));
        assert_eq!(app.answer(Switch::Tap), Some(1));
    }

    #[test]
    fn a_disabled_touchpad_is_reachable_without_moving_it_after_login() {
        let mut inventory = fixture::two_devices();
        inventory.devices[1].current.enabled = Some(false);
        inventory.devices[1].configured.enabled = Some(false);
        inventory.devices[1].motion_observed = Some(false);
        let sent = fixture::recording(inventory);
        let mut app = fixture::app_recording(&sent);
        assert_eq!(app.visible_devices().count(), 2);
        app.key(Key::NextDevice);
        assert_eq!(app.device().unwrap().kind, service::Kind::Touchpad);
        assert_eq!(app.enabled(), Some(false));
        sent.forget();
        assert!(app.set_enabled(true));
        assert_eq!(sent.take()[0]["settings"]["enabled"], true);
        assert_eq!(app.enabled(), Some(true));
    }

    #[test]
    fn a_list_that_never_settles_is_reported_rather_than_asked_about_forever() {
        let (sent, mut app) = recorded_two_devices();
        sent.never_settles();
        sent.moved_on();
        app.choose(Switch::PrimaryButton, 1);
        assert_eq!(
            operations(&sent),
            ["set", "query", "set"],
            "asked again exactly once, not until it gives up"
        );
        let line = app.status();
        assert!(line.is_trouble(), "{line:?}");
        assert_eq!(
            line.text,
            "The device list or settings changed. Refresh and try again."
        );
    }

    #[test]
    fn a_desktop_that_cannot_be_reached_is_not_asked_a_second_time() {
        let mut app = fixture::app(fixture::two_devices());
        let asked = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = std::rc::Rc::clone(&asked);
        service::stand_a_desktop_up(move |_| {
            counted.set(counted.get() + 1);
            Err(service::unreachable_answer("no such socket"))
        });
        app.choose(Switch::PrimaryButton, 1);
        assert_eq!(
            asked.get(),
            1,
            "an unreachable desktop said nothing about whether the change happened"
        );
        assert!(app.status().is_trouble());
    }

    /// Guards against reporting a busy working desktop as unreachable when a change succeeds after
    /// the window's short wait expires; queries state instead.
    #[test]
    fn a_desktop_that_had_not_answered_yet_is_asked_where_things_stand() {
        let inventory = fixture::two_devices();
        let mut app = fixture::app(inventory.clone());
        let asked = std::rc::Rc::new(std::cell::Cell::new(0));
        let counted = std::rc::Rc::clone(&asked);
        let mut applied = inventory.clone();
        applied.devices[0].current.left_handed = Some(true);
        applied.devices[0].configured.left_handed = Some(true);
        service::stand_a_desktop_up(move |_| {
            counted.set(counted.get() + 1);
            // The first request is carried out and its answer misses the
            // window's wait; everything after it answers at once.
            if counted.get() == 1 {
                return Err(service::still_working_answer());
            }
            Ok(service::devices_answer(&applied))
        });
        app.choose(Switch::PrimaryButton, 1);
        assert!(asked.get() > 1, "the busy desktop was never asked again");
        let line = app.status();
        assert!(!line.is_trouble(), "{line:?}");
        assert_eq!(
            app.inventory.devices[0].current.left_handed,
            Some(true),
            "the window kept an idea of the world the desktop had already moved past"
        );
    }

    /// Guards against double-stepping on slow disk saves: re-evaluating a relative step against the
    /// already-updated list would ask for a second notch instead of recognizing the target is in
    /// force.
    #[test]
    fn a_speed_step_the_desktop_was_still_saving_moves_one_notch_and_says_so() {
        let (sent, mut app) = recorded_two_devices();
        let before = app.speed_notch().expect("a speed");
        sent.saves_slowly(0);
        app.step_speed(1);
        assert_eq!(
            operations(&sent),
            ["set", "query"],
            "the notch it asked for was already in force"
        );
        assert_eq!(app.speed_notch(), Some(before + 1), "one notch, not two");
        let line = app.status();
        assert!(!line.is_trouble(), "{line:?}");
        assert_eq!(line.text, format!("{}.", model::speed_reading(before + 1)));
    }

    /// A save can outlast the window's wait for the question about it as well,
    /// so the window asks again while the desktop is still working — and says
    /// what happened once it has finished.
    #[test]
    fn a_desktop_still_saving_is_asked_where_things_stand_until_it_has_finished() {
        let (sent, mut app) = recorded_two_devices();
        sent.saves_slowly(service::STANDING_QUESTIONS - 1);
        app.choose(Switch::PrimaryButton, 1);
        let mut expected = vec!["set"];
        expected.extend(["query"; service::STANDING_QUESTIONS]);
        assert_eq!(operations(&sent), expected);
        let line = app.status();
        assert!(!line.is_trouble(), "{line:?}");
        assert_eq!(line.text, "Primary button: Right.");
    }

    /// A save a starving disk holds for longer than three askings — twelve
    /// seconds — is still waited out: the change was made, and the window
    /// says so instead of telling the person SeedDesk could not be reached.
    #[test]
    fn a_save_a_starved_disk_holds_for_a_quarter_minute_is_still_waited_out() {
        let (sent, mut app) = recorded_two_devices();
        // Seven askings still working: twenty-eight seconds of the relay's
        // wait, past the twenty-two a starved guest's save was seen to take.
        sent.saves_slowly(7);
        app.choose(Switch::PrimaryButton, 1);
        let line = app.status();
        assert!(!line.is_trouble(), "{line:?}");
        assert_eq!(line.text, "Primary button: Right.");
    }

    /// And a desktop that never finishes is asked a few times, not forever:
    /// each asking holds the window for the relay's own wait.
    #[test]
    fn a_desktop_that_never_finishes_saving_is_asked_a_bounded_number_of_times() {
        let (sent, mut app) = recorded_two_devices();
        sent.saves_slowly(usize::MAX);
        app.choose(Switch::PrimaryButton, 1);
        let mut expected = vec!["set"];
        expected.extend(["query"; service::STANDING_QUESTIONS]);
        assert_eq!(operations(&sent), expected);
        assert!(app.status().is_trouble(), "{:?}", app.status());
    }

    #[test]
    fn a_refusal_changes_nothing_and_is_said_in_the_desktops_own_words() {
        let mut app = fixture::app(fixture::two_devices());
        let before = app.inventory.clone();
        service::stand_a_desktop_up(|_| {
            Ok(service::refusal_answer(
                "The selected device disconnected. Refresh the device list.",
            ))
        });
        app.choose(Switch::PrimaryButton, 1);
        assert_eq!(app.inventory, before);
        assert_eq!(
            app.status(),
            Words::trouble("The selected device disconnected. Refresh the device list.")
        );
    }

    #[test]
    fn a_device_the_desktop_cannot_match_is_refused_before_anything_is_sent() {
        let mut inventory = fixture::two_devices();
        inventory.devices[0].problem =
            Some("These devices report the same identity. Disconnect the duplicate.".to_owned());
        let (sent, mut app) = recorded(inventory);
        app.choose(Switch::PrimaryButton, 1);
        app.reset();
        app.step_speed(1);
        assert!(sent.take().is_empty());
        assert!(app.status().is_trouble());
        assert!(!app.changeable());
    }

    #[test]
    fn resetting_is_offered_only_once_something_has_been_chosen() {
        let mut inventory = fixture::two_devices();
        let (sent, mut app) = recorded(inventory.clone());
        assert!(!app.overridden());
        app.reset();
        assert!(sent.take().is_empty(), "there is nothing to give back");

        inventory.devices[0].configured.left_handed = Some(true);
        let (sent, mut app) = recorded(inventory);
        assert!(app.overridden());
        app.reset();
        assert_eq!(sent.take()[0]["operation"], "reset");
    }

    #[test]
    fn a_change_names_the_device_list_it_was_decided_against() {
        let mut inventory = fixture::two_devices();
        inventory.serial = 41;
        let (sent, mut app) = recorded(inventory);
        app.choose(Switch::PrimaryButton, 1);
        assert_eq!(sent.take()[0]["serial"], 41);
    }

    #[test]
    fn an_answer_that_no_longer_holds_the_device_moves_to_one_it_does() {
        let mut app = fixture::app(fixture::two_devices());
        app.select(2);
        let mut remaining = fixture::two_devices();
        remaining.devices.remove(1);
        stand_devices(remaining);
        app.refresh();
        assert_eq!(app.selected, Some(1));

        stand_devices(Inventory::default());
        app.refresh();
        assert_eq!(app.selected, None);
        assert!(app.device().is_none());
    }

    #[test]
    fn removing_selected_devices_reveals_the_fallback_in_the_scrolled_rail() {
        for removed in [1, 2] {
            let mut app = fixture::app(fixture::many_devices(40));
            app.select(40);
            app.scroll_rail(isize::MAX);
            assert!(app.rail_scroll.offset() > 0);
            assert_eq!(
                layout::compute(&app)
                    .rail
                    .rows
                    .last()
                    .expect("a row")
                    .device,
                40
            );

            stand_devices(fixture::many_devices(40 - removed));
            assert!(app.refresh());
            assert_eq!(app.selected, Some(1));
            assert_eq!(app.rail_scroll.offset(), 0);
            let layout = layout::compute(&app);
            assert_eq!(layout.rail.rows.first().expect("a row").device, 1);
            assert_eq!(layout.rail.rows.len(), layout.rail.extent.viewport);
            let inventory = crate::mouse::inspect::inventory(
                &app,
                crate::mouse::widget::MAX_INVENTORY_NODES as u32,
            );
            assert!(inventory.nodes_complete);
            let chosen: Vec<_> = inventory
                .nodes
                .iter()
                .filter(|node| {
                    node.label.starts_with("Mouse:") && node.interaction.selected == Some(true)
                })
                .collect();
            assert_eq!(chosen.len(), 1);
            assert_eq!(chosen[0].label, "Mouse: Fixture Mouse 1");

            stand_devices(Inventory::default());
            assert!(app.refresh());
            assert_eq!(app.selected, None);
            assert_eq!(app.rail_scroll.offset(), 0);
            assert!(layout::compute(&app).rail.rows.is_empty());
        }
    }

    #[test]
    fn refresh_preserves_intentional_scrolling_but_clamps_a_shorter_list() {
        let mut app = fixture::app(fixture::many_devices(40));
        app.scroll_rail(isize::MAX);
        let before = app.rail_scroll.offset();
        assert!(before > 0);
        assert!(app.refresh());
        assert_eq!(app.selected, Some(1));
        assert_eq!(app.rail_scroll.offset(), before);

        stand_devices(fixture::many_devices(38));
        assert!(app.refresh());
        assert_eq!(app.selected, Some(1));
        let layout = layout::compute(&app);
        assert_eq!(app.rail_scroll.offset(), 38 - layout.rail.extent.viewport);
        assert!(
            app.rail_scroll.offset() > 0,
            "refresh must not undo deliberate scrolling"
        );
        assert_eq!(layout.rail.rows.len(), layout.rail.extent.viewport);
        assert_eq!(layout.rail.rows.last().expect("a row").device, 38);
    }

    #[test]
    fn resizing_reconciles_capacity_without_resetting_a_valid_scroll_position() {
        let mut app = fixture::app(fixture::many_devices(40));
        let original_height = app.height;
        let original_capacity = layout::compute(&app).rail.extent.viewport;
        app.scroll_rail(isize::MAX);
        app.resized(app.width, original_height * 2);
        let layout = layout::compute(&app);
        assert!(layout.rail.extent.viewport > original_capacity);
        assert_eq!(app.rail_scroll.offset(), 40 - layout.rail.extent.viewport);
        assert_eq!(layout.rail.rows.len(), layout.rail.extent.viewport);
        assert_eq!(layout.rail.rows.last().expect("a row").device, 40);

        assert!(app.scroll_rail(-1));
        let deliberately_scrolled = app.rail_scroll.offset();
        app.resized(app.width, original_height);
        assert_eq!(app.rail_scroll.offset(), deliberately_scrolled);
        assert_eq!(app.selected, Some(1));
        assert!(app.rail_scroll.offset() > 0);
    }

    #[test]
    fn walking_back_to_an_offscreen_selection_requests_a_redraw() {
        let mut app = fixture::app(fixture::many_devices(40));
        app.scroll_rail(isize::MAX);
        assert!(app.rail_scroll.offset() > 0);
        assert!(app.key(Key::PreviousDevice));
        assert_eq!(app.selected, Some(1));
        assert_eq!(app.rail_scroll.offset(), 0);
        assert_eq!(layout::compute(&app).rail.rows[0].device, 1);
    }

    #[test]
    fn what_the_desktop_wants_said_outranks_what_was_last_done() {
        let mut inventory = fixture::two_devices();
        inventory.notice = Some("Current settings are not confirmed saved.".to_owned());
        let mut app = fixture::app(inventory);
        app.refresh();
        assert_eq!(
            app.status(),
            Words::trouble("Current settings are not confirmed saved.")
        );
    }

    #[test]
    fn a_list_the_desktop_had_to_cut_short_says_so() {
        let mut inventory = fixture::two_devices();
        inventory.truncated = true;
        let app = fixture::app(inventory);
        let line = app.status();
        assert!(line.is_trouble());
        assert!(line.text.contains("Too many pointing devices"), "{line:?}");
    }

    #[test]
    fn the_rail_scrolls_no_further_than_its_last_device() {
        let mut app = fixture::app(fixture::many_devices(40));
        let capacity = layout::compute(&app).rail.extent.viewport;
        let rail = layout::compute(&app).rail.area;
        app.pointer_moved(
            f64::from(rail.x + rail.width / 2),
            f64::from(rail.centre_y()),
            0,
        );
        for _ in 0..80 {
            app.wheel(1);
        }
        assert_eq!(app.rail_scroll.offset(), 40 - capacity);
        assert_eq!(
            layout::compute(&app).rail.rows.last().expect("a row").at,
            39
        );
        for _ in 0..80 {
            app.wheel(-1);
        }
        assert_eq!(app.rail_scroll.offset(), 0);
    }

    #[test]
    fn each_visit_to_the_window_starts_the_pad_again() {
        let mut app = fixture::app(fixture::two_devices());
        let pad = layout::compute(&app).practice.pad;
        let inside = (f64::from(pad.x + 8), f64::from(pad.centre_y()));
        app.pointer_moved(inside.0, inside.1, 1_000);
        app.pointer_moved(inside.0 + 60.0, inside.1, 1_060);
        app.physical_button(1, true);
        assert!(app.practice.peak > 0.0 && !app.practice.trail.is_empty());
        app.pointer_left();
        assert!(
            !app.practice.trail.is_empty(),
            "the movement just made is still there to look at"
        );
        app.pointer_entered(inside.0, inside.1);
        assert!(app.practice.trail.is_empty());
        assert!((app.practice.peak - 0.0).abs() < f64::EPSILON);
        assert_eq!(app.practice.buttons, [false; 3]);
    }

    #[test]
    fn the_keyboard_walks_the_devices_and_moves_the_speed() {
        let mut app = fixture::app(fixture::two_devices());
        app.key(Key::NextDevice);
        assert_eq!(app.selected, Some(2));
        app.key(Key::NextDevice);
        assert_eq!(
            app.selected,
            Some(2),
            "and stops at the end rather than wrapping"
        );
        app.key(Key::PreviousDevice);
        assert_eq!(app.selected, Some(1));
        let before = app.speed_notch().expect("a speed");
        app.key(Key::Faster);
        assert_eq!(app.speed_notch(), Some(before + 1));
    }

    #[test]
    fn dismissing_takes_back_the_line_along_the_bottom() {
        let mut app = fixture::app(fixture::two_devices());
        app.choose(Switch::Tap, 1);
        assert!(app.status().is_trouble());
        assert!(app.key(Key::Dismiss));
        assert_eq!(app.status().text, RESTING_MESSAGE);
        assert!(
            !app.key(Key::Dismiss),
            "and there is nothing left to take back"
        );
    }

    #[test]
    fn the_default_answers_are_the_ones_a_fresh_session_really_gives() {
        let app = fixture::app(fixture::two_devices());
        assert_eq!(
            app.device().and_then(|device| device.defaults.acceleration),
            Some(Acceleration::Flat),
            "SeedDesk's own pointer policy does not accelerate"
        );
        assert_eq!(app.answer(Switch::Acceleration), Some(0));
        assert_eq!(app.answer(Switch::PrimaryButton), Some(0));
        assert!(!app.chosen(Switch::PrimaryButton));
    }

    #[test]
    fn every_setting_of_a_device_reads_back_from_the_answer_rather_than_from_here() {
        let mut inventory = fixture::two_devices();
        inventory.devices[0].current = Settings {
            enabled: None,
            wheel_scroll_factor: Some(0.25),
            speed: Some(0.6),
            acceleration: Some(Acceleration::Adaptive),
            left_handed: Some(true),
            natural_scroll: Some(true),
            tap: None,
            disable_while_typing: None,
        };
        inventory.devices[0].configured.left_handed = Some(true);
        let app = fixture::app(inventory);
        assert_eq!(app.wheel_scroll_factor(), Some(0.25));
        assert_eq!(app.speed_notch(), Some(model::notch_of(0.6)));
        assert_eq!(app.answer(Switch::Acceleration), Some(1));
        assert_eq!(app.answer(Switch::ScrollDirection), Some(1));
        assert!(app.chosen(Switch::PrimaryButton));
        assert!(
            !app.chosen(Switch::ScrollDirection),
            "in force is not the same as chosen"
        );
    }
}
