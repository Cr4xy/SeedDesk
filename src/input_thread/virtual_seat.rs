//! The seat a headless session plugs virtual input devices into.
//!
//! A live session's input thread holds libinput's devices; the one a headless
//! session starts ([`InputThread::headless`]) holds [`VirtualDevice`]s in the
//! very same [`Seat`], so everything SeedDesk decides about a device — what
//! kind of pointer it is, the generation's acceleration policy on it, a
//! person's choices for it and their readback, the seat's keyboard lights on
//! it — is the product's own code running over a device the test can read.
//!
//! What stands in for libinput here is only what libinput itself does with
//! the devices of a seat: a device is taken in when it is plugged in, with a
//! configuration fresh from its defaults, as every device libinput adds
//! starts; one unplugged is let go of; suspending the seat lets go of every
//! device and resuming takes every one still plugged in back, fresh again,
//! exactly as `libinput_suspend` and `libinput_resume` remove and re-add
//! them. A device's lights are the kernel's, not libinput's, so they stay
//! what they were across all of that, and a test can change them behind the
//! session's back as another VT does.
//!
//! Input itself does not pass through here: the headless session hands the
//! broker the [`InputMessage`]s a device's events become directly, naming the
//! device they came from.

use super::seat::{Seat, SeatDevice};
use super::*;
use smithay::reexports::input::{DeviceConfigError, DeviceConfigResult};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Mouse,
    /// A touchpad, which udev marks as one: a mouse's settings and tapping
    /// and typing suppression besides.
    Touchpad,
    /// A pointer that reports where it is rather than how far it moved, the
    /// way an emulated tablet does: nothing of it can be configured.
    AbsolutePointer,
    Keyboard,
    Touch,
    Tablet,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum VirtualSetting {
    Enabled,
    Speed,
    Profile,
    LeftHanded,
    NaturalScroll,
    Tap,
    DisableWhileTyping,
}

#[derive(Clone, Debug, PartialEq)]
struct Configuration {
    enabled: bool,
    speed: f64,
    profile: Option<AccelProfile>,
    left_handed: bool,
    natural_scroll: bool,
    tap: bool,
    disable_while_typing: bool,
}

struct Hardware {
    kind: Kind,
    name: String,
    vendor: u32,
    product: u32,
    properties: BTreeMap<String, String>,
    attributes: BTreeMap<String, String>,
    defaults: Configuration,
    configuration: Configuration,
    leds: Led,
    lost_led_writes: usize,
    led_writes: Vec<Led>,
    /// Settings whose setter answers success and changes nothing, as a
    /// device that does not keep what it is told.
    unkept: BTreeSet<VirtualSetting>,
    setting_writes: Vec<VirtualSetting>,
}

/// One virtual input device. Clones are the same device: the one the seat
/// holds and the one the test reads are one piece of hardware.
#[derive(Clone)]
pub(crate) struct VirtualDevice {
    hardware: Arc<Mutex<Hardware>>,
}

impl std::fmt::Debug for VirtualDevice {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hardware = self.hardware();
        formatter
            .debug_struct("VirtualDevice")
            .field("kind", &hardware.kind)
            .field("name", &hardware.name)
            .finish_non_exhaustive()
    }
}

impl VirtualDevice {
    fn new(kind: Kind, name: &str) -> Self {
        let pointer = kind == Kind::Mouse || kind == Kind::Touchpad;
        let defaults = Configuration {
            enabled: true,
            speed: 0.0,
            profile: pointer.then_some(AccelProfile::Adaptive),
            left_handed: false,
            natural_scroll: false,
            tap: false,
            disable_while_typing: kind == Kind::Touchpad,
        };
        let mut properties = BTreeMap::from([("ID_BUS".to_owned(), "usb".to_owned())]);
        if kind == Kind::Touchpad {
            properties.insert("ID_INPUT_TOUCHPAD".to_owned(), "1".to_owned());
        }
        Self {
            hardware: Arc::new(Mutex::new(Hardware {
                kind,
                name: name.to_owned(),
                vendor: 0x1234,
                product: 0x5678,
                properties,
                attributes: BTreeMap::new(),
                configuration: defaults.clone(),
                defaults,
                leds: Led::empty(),
                lost_led_writes: 0,
                led_writes: Vec::new(),
                unkept: BTreeSet::new(),
                setting_writes: Vec::new(),
            })),
        }
    }

    pub(crate) fn mouse(name: &str) -> Self {
        Self::new(Kind::Mouse, name)
    }

    pub(crate) fn touchpad(name: &str) -> Self {
        Self::new(Kind::Touchpad, name)
    }

    pub(crate) fn absolute_pointer(name: &str) -> Self {
        Self::new(Kind::AbsolutePointer, name)
    }

    pub(crate) fn touch(name: &str) -> Self {
        Self::new(Kind::Touch, name)
    }

    pub(crate) fn tablet(name: &str) -> Self {
        Self::new(Kind::Tablet, name)
    }

    pub(crate) fn keyboard(name: &str) -> Self {
        Self::new(Kind::Keyboard, name)
    }

    pub(crate) fn usb(self, vendor: u32, product: u32) -> Self {
        {
            let mut hardware = self.hardware();
            hardware.vendor = vendor;
            hardware.product = product;
        }
        self
    }

    pub(crate) fn property(self, key: &str, value: &str) -> Self {
        self.hardware()
            .properties
            .insert(key.to_owned(), value.to_owned());
        self
    }

    /// The nearest udev attribute `key` of the device is `value`: `uniq` or
    /// `phys`, where a device without the matching property keeps them.
    pub(crate) fn attribute(self, key: &str, value: &str) -> Self {
        self.hardware()
            .attributes
            .insert(key.to_owned(), value.to_owned());
        self
    }

    /// Whatever the device is told about `setting`, it says it took and
    /// keeps what it had.
    pub(crate) fn not_keeping(self, setting: VirtualSetting) -> Self {
        self.hardware().unkept.insert(setting);
        self
    }

    pub(crate) fn settings(&self) -> PointerSettings {
        devices::read(self)
    }

    pub(crate) fn setting_writes(&self) -> Vec<VirtualSetting> {
        self.hardware().setting_writes.clone()
    }

    pub(crate) fn leds(&self) -> Led {
        self.hardware().leds
    }

    /// Changes the device's lights behind the session's back, as another
    /// session on another VT does.
    pub(crate) fn set_leds_elsewhere(&self, leds: Led) {
        self.hardware().leds = leds;
    }

    /// Discards the next `count` writes, as an arrival/reset race can do.
    /// These are virtual faults, not evidence about a kernel or libinput.
    pub(crate) fn lose_led_writes(&self, count: usize) {
        self.hardware().lost_led_writes = count;
    }

    /// Every attempted LED write to this device incarnation, including losses.
    pub(crate) fn led_writes(&self) -> Vec<Led> {
        self.hardware().led_writes.clone()
    }

    fn hardware(&self) -> std::sync::MutexGuard<'_, Hardware> {
        self.hardware
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Libinput has just added the device: its configuration starts from
    /// the device's defaults, whatever an earlier context set.
    fn arrive(&self) {
        let mut hardware = self.hardware();
        hardware.configuration = hardware.defaults.clone();
    }

    fn pointer(&self) -> bool {
        matches!(
            self.hardware().kind,
            Kind::Mouse | Kind::Touchpad | Kind::AbsolutePointer
        )
    }

    fn relative(&self) -> bool {
        matches!(self.hardware().kind, Kind::Mouse | Kind::Touchpad)
    }

    fn is_touchpad(&self) -> bool {
        self.hardware().kind == Kind::Touchpad
    }

    fn set(&self, setting: VirtualSetting, write: impl FnOnce(&mut Configuration)) {
        let mut hardware = self.hardware();
        hardware.setting_writes.push(setting);
        if !hardware.unkept.contains(&setting) {
            write(&mut hardware.configuration);
        }
    }
}

impl SeatDevice for VirtualDevice {
    fn size_mm(&self) -> Option<Point> {
        (self.hardware().kind == Kind::Tablet).then_some(Point { x: 200.0, y: 100.0 })
    }
    fn has_capability(&self, capability: LibinputDeviceCapability) -> bool {
        match capability {
            LibinputDeviceCapability::Keyboard => self.hardware().kind == Kind::Keyboard,
            LibinputDeviceCapability::Pointer => self.pointer(),
            LibinputDeviceCapability::Touch => self.hardware().kind == Kind::Touch,
            LibinputDeviceCapability::TabletTool => self.hardware().kind == Kind::Tablet,
            _ => false,
        }
    }
    fn name(&self) -> String {
        self.hardware().name.clone()
    }
    fn id_vendor(&self) -> u32 {
        self.hardware().vendor
    }
    fn id_product(&self) -> u32 {
        self.hardware().product
    }
    fn udev_property(&self, key: &str) -> Option<String> {
        self.hardware().properties.get(key).cloned()
    }
    fn udev_attribute(&self, key: &str) -> Option<String> {
        self.hardware()
            .attributes
            .get(key)
            .filter(|value| !value.is_empty())
            .cloned()
    }
    fn config_send_events_modes(&self) -> SendEventsMode {
        if self.is_touchpad() {
            SendEventsMode::DISABLED
        } else {
            SendEventsMode::ENABLED
        }
    }
    fn config_send_events_mode(&self) -> SendEventsMode {
        if self.hardware().configuration.enabled {
            SendEventsMode::ENABLED
        } else {
            SendEventsMode::DISABLED
        }
    }
    fn config_send_events_set_mode(&mut self, mode: SendEventsMode) -> DeviceConfigResult {
        if !self.is_touchpad() {
            return Err(DeviceConfigError::Unsupported);
        }
        self.set(VirtualSetting::Enabled, |configuration| {
            configuration.enabled = mode == SendEventsMode::ENABLED
        });
        Ok(())
    }
    fn config_accel_is_available(&self) -> bool {
        self.relative()
    }
    fn config_accel_speed(&self) -> f64 {
        self.hardware().configuration.speed
    }
    fn config_accel_default_speed(&self) -> f64 {
        self.hardware().defaults.speed
    }
    fn config_accel_set_speed(&mut self, speed: f64) -> DeviceConfigResult {
        if !self.relative() {
            return Err(DeviceConfigError::Unsupported);
        }
        if !(-1.0..=1.0).contains(&speed) {
            return Err(DeviceConfigError::Invalid);
        }
        self.set(VirtualSetting::Speed, |configuration| {
            configuration.speed = speed;
        });
        Ok(())
    }
    fn config_accel_profile(&self) -> Option<AccelProfile> {
        self.hardware().configuration.profile
    }
    fn config_accel_default_profile(&self) -> Option<AccelProfile> {
        self.hardware().defaults.profile
    }
    fn config_accel_profiles(&self) -> Vec<AccelProfile> {
        if self.relative() {
            vec![AccelProfile::Flat, AccelProfile::Adaptive]
        } else {
            Vec::new()
        }
    }
    fn config_accel_set_profile(&mut self, profile: AccelProfile) -> DeviceConfigResult {
        if !self.config_accel_profiles().contains(&profile) {
            return Err(DeviceConfigError::Unsupported);
        }
        self.set(VirtualSetting::Profile, |configuration| {
            configuration.profile = Some(profile);
        });
        Ok(())
    }
    fn config_left_handed_is_available(&self) -> bool {
        self.relative()
    }
    fn config_left_handed(&self) -> bool {
        self.hardware().configuration.left_handed
    }
    fn config_left_handed_set(&mut self, enabled: bool) -> DeviceConfigResult {
        if !self.relative() {
            return Err(DeviceConfigError::Unsupported);
        }
        self.set(VirtualSetting::LeftHanded, |configuration| {
            configuration.left_handed = enabled;
        });
        Ok(())
    }
    fn config_scroll_has_natural_scroll(&self) -> bool {
        self.relative()
    }
    fn config_scroll_natural_scroll_enabled(&self) -> bool {
        self.hardware().configuration.natural_scroll
    }
    fn config_scroll_set_natural_scroll_enabled(&mut self, enabled: bool) -> DeviceConfigResult {
        if !self.relative() {
            return Err(DeviceConfigError::Unsupported);
        }
        self.set(VirtualSetting::NaturalScroll, |configuration| {
            configuration.natural_scroll = enabled;
        });
        Ok(())
    }
    fn config_tap_finger_count(&self) -> u32 {
        if self.is_touchpad() {
            3
        } else {
            0
        }
    }
    fn config_tap_enabled(&self) -> bool {
        self.hardware().configuration.tap
    }
    fn config_tap_set_enabled(&mut self, enabled: bool) -> DeviceConfigResult {
        if !self.is_touchpad() {
            return Err(DeviceConfigError::Unsupported);
        }
        self.set(VirtualSetting::Tap, |configuration| {
            configuration.tap = enabled;
        });
        Ok(())
    }
    fn config_dwt_is_available(&self) -> bool {
        self.is_touchpad()
    }
    fn config_dwt_enabled(&self) -> bool {
        self.hardware().configuration.disable_while_typing
    }
    fn config_dwt_set_enabled(&mut self, enabled: bool) -> DeviceConfigResult {
        if !self.is_touchpad() {
            return Err(DeviceConfigError::Unsupported);
        }
        self.set(VirtualSetting::DisableWhileTyping, |configuration| {
            configuration.disable_while_typing = enabled;
        });
        Ok(())
    }
    fn led_update(&mut self, leds: Led) {
        // Libinput writes lights only to a device that has them.
        let mut hardware = self.hardware();
        if hardware.kind == Kind::Keyboard {
            hardware.led_writes.push(leds);
            if hardware.lost_led_writes > 0 {
                hardware.lost_led_writes -= 1;
            } else {
                hardware.leds = leds;
            }
        }
    }
}

#[derive(Debug)]
pub(crate) enum HarnessCommand {
    Plug {
        id: String,
        device: VirtualDevice,
        reply: mpsc::Sender<()>,
    },
    Unplug {
        id: String,
        reply: mpsc::Sender<()>,
    },
    /// The device reports a tool. The real input-thread inventory allocates
    /// its identity and capabilities before configuration can refer to it.
    TabletTool {
        device: u64,
        descriptor: smithay::backend::input::TabletToolDescriptor,
        unique: bool,
        reply: mpsc::Sender<Option<u64>>,
    },
    Read {
        reply: mpsc::Sender<VirtualSeatReading>,
    },
    /// Answers once every command sent before it has been carried out and
    /// flushes any held command replies into `events`, returning
    /// `(commands, released)`.
    Sync {
        reply: mpsc::Sender<(u64, usize)>,
    },
    /// Holds or releases replies the seat produces for broker commands, to
    /// model a busy machine whose input thread answers after the broker's
    /// nonblocking loop turn.
    HoldAnswers {
        hold: bool,
        reply: mpsc::Sender<()>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct VirtualSeatReading {
    pub(crate) commands: u64,
    pub(crate) keyboard_leds: Led,
    pub(crate) suspended: bool,
    pub(crate) devices: Vec<String>,
    pub(crate) connections: BTreeMap<String, u64>,
}

struct VirtualSeat {
    seat: Seat<VirtualDevice>,
    /// Every device plugged in, whether or not the seat holds it now: a
    /// suspended seat holds none.
    plugged: BTreeMap<String, VirtualDevice>,
    commands: u64,
    events: mpsc::Sender<InputMessage>,
    hold_answers: bool,
    held_events: Vec<InputMessage>,
}

impl VirtualSeat {
    fn send(&self, out: Vec<InputMessage>) {
        for message in out {
            let _ = self.events.send(message);
        }
    }

    fn send_answer(&mut self, out: Vec<InputMessage>) {
        if self.hold_answers {
            self.held_events.extend(out);
            return;
        }
        self.send(out);
    }

    fn flush_held_answers(&mut self) -> usize {
        let held = std::mem::take(&mut self.held_events);
        let count = held.len();
        self.send(held);
        count
    }

    fn add(&mut self, id: &str) {
        let Some(device) = self.plugged.get(id).cloned() else {
            return;
        };
        device.arrive();
        let mut out = Vec::new();
        self.seat.added(id.to_owned(), device, &mut out);
        self.send(out);
    }

    fn remove(&mut self, id: &str) {
        let Some(device) = self.seat.devices.get(id).cloned() else {
            return;
        };
        let mut out = Vec::new();
        self.seat.removed(id.to_owned(), &device, &mut out);
        self.send(out);
    }

    fn harness(&mut self, command: HarnessCommand) {
        match command {
            HarnessCommand::Plug { id, device, reply } => {
                self.remove(&id);
                self.plugged.insert(id.clone(), device);
                if !self.seat.suspended {
                    self.add(&id);
                }
                let _ = reply.send(());
            }
            HarnessCommand::Unplug { id, reply } => {
                self.remove(&id);
                self.plugged.remove(&id);
                let _ = reply.send(());
            }
            HarnessCommand::TabletTool {
                device,
                descriptor,
                unique,
                reply,
            } => {
                let tool = self.seat.tablets.register_tool(device, descriptor, unique);
                if tool.is_some() {
                    self.send(vec![self.seat.tablets.report(None, None, None)]);
                }
                let _ = reply.send(tool);
            }
            HarnessCommand::Read { reply } => {
                // A read is a barrier for the input thread's behaviour-clock
                // work as well as its commands, using the session's one clock.
                if let Some((serial, _)) = self.seat.keyboard_led_restoration() {
                    self.seat.restore_keyboard_leds_due(serial);
                }
                let mut devices = self.seat.devices.keys().cloned().collect::<Vec<_>>();
                devices.sort();
                let connections = self
                    .seat
                    .devices
                    .keys()
                    .filter_map(|id| {
                        self.seat
                            .configurations
                            .connection(id)
                            .map(|device| (id.clone(), device))
                    })
                    .collect();
                let _ = reply.send(VirtualSeatReading {
                    connections,
                    commands: self.commands,
                    keyboard_leds: self.seat.keyboard_leds,
                    suspended: self.seat.suspended,
                    devices,
                });
            }
            HarnessCommand::Sync { reply } => {
                let released = self.flush_held_answers();
                let _ = reply.send((self.commands, released));
            }
            HarnessCommand::HoldAnswers { hold, reply } => {
                self.hold_answers = hold;
                if !hold {
                    self.flush_held_answers();
                }
                let _ = reply.send(());
            }
        }
    }

    fn command(&mut self, command: InputCommand) -> Option<CommandOutcome> {
        self.commands += 1;
        match command {
            InputCommand::Seat(command) => {
                let mut out = Vec::new();
                let outcome = self.seat.command(command, &mut out);
                self.send_answer(out);
                outcome
            }
            InputCommand::Suspend => {
                // `libinput_suspend` removes every device of the seat.
                self.seat.suspend();
                let held = self.seat.devices.keys().cloned().collect::<BTreeSet<_>>();
                for id in held {
                    self.remove(&id);
                }
                Some(CommandOutcome::Completed(Ok(())))
            }
            InputCommand::Resume => {
                // And `libinput_resume` adds every one still plugged in.
                self.seat.suspended = false;
                let plugged = self.plugged.keys().cloned().collect::<Vec<_>>();
                for id in plugged {
                    self.add(&id);
                }
                Some(CommandOutcome::Completed(Ok(())))
            }
            InputCommand::Stop | InputCommand::Harness(_) => None,
        }
    }
}

impl InputThread {
    /// Spawns a headless `InputThread` backed by the same `Seat` logic as live libinput for
    /// commands. Does not emit device input itself; the harness sends events on the returned
    /// sender, drained at the same loop-turn point as a real seat.
    pub(crate) fn headless(
        keyboard_leds: LedState,
        policy: PointerPolicy,
        plugged: &[(String, VirtualDevice)],
    ) -> (Self, mpsc::Sender<InputMessage>) {
        let (events_sender, events) = mpsc::channel();
        let (calls_sender, calls) = mpsc::channel();
        let (commands, received) = channel::channel::<InputCommand>();
        let plugged = plugged.iter().cloned().collect();
        let seat_events = events_sender.clone();
        let thread = thread::Builder::new()
            .name("headless-input".to_owned())
            .spawn(move || {
                // Construct even an empty seat on its owning thread: native
                // tool handles in its tablet inventory must never cross threads.
                let mut seat = VirtualSeat {
                    seat: Seat::new(keyboard_leds.into(), policy),
                    plugged,
                    commands: 0,
                    events: seat_events,
                    hold_answers: false,
                    held_events: Vec::new(),
                };
                // The devices already plugged in when the seat is assigned,
                // which libinput adds before it says input is ready.
                let present = seat.plugged.keys().cloned().collect::<Vec<_>>();
                for id in present {
                    seat.add(&id);
                }
                while let Ok(command) = received.recv() {
                    let outcome = match command {
                        InputCommand::Stop => break,
                        InputCommand::Harness(command) => {
                            seat.harness(command);
                            continue;
                        }
                        command => seat.command(command),
                    };
                    if let Some(outcome) = outcome {
                        if calls_sender.send(InputCall::Completed(outcome)).is_err() {
                            break;
                        }
                    }
                }
            })
            .expect("start the headless input thread");
        (
            Self {
                events,
                calls,
                commands,
                thread: Some(thread),
            },
            events_sender,
        )
    }

    pub(crate) fn plug(&self, id: &str, device: VirtualDevice) {
        self.harness(|reply| HarnessCommand::Plug {
            id: id.to_owned(),
            device,
            reply,
        });
    }

    pub(crate) fn unplug(&self, id: &str) {
        self.harness(|reply| HarnessCommand::Unplug {
            id: id.to_owned(),
            reply,
        });
    }

    /// Register one virtual tool through the input thread's authoritative
    /// inventory, with the same allocation and capability handling as libinput.
    pub(crate) fn register_virtual_tablet_tool(
        &self,
        device: u64,
        descriptor: smithay::backend::input::TabletToolDescriptor,
        unique: bool,
    ) -> u64 {
        self.harness(|reply| HarnessCommand::TabletTool {
            device,
            descriptor,
            unique,
            reply,
        })
        .expect("the virtual tablet tool was not admitted")
    }

    /// Reads the virtual seat once it has carried out everything sent to it
    /// before.
    pub(crate) fn read_virtual_seat(&self) -> VirtualSeatReading {
        self.harness(|reply| HarnessCommand::Read { reply })
    }

    /// Waits for the headless input thread to finish every command already
    /// queued for it, flushes any held replies into `events`, and returns
    /// `(commands, released)`, or `None` once the thread has stopped.
    pub(crate) fn sync_headless_answers(&self) -> Option<(u64, usize)> {
        let (reply, answer) = mpsc::channel();
        self.commands
            .send(InputCommand::Harness(HarnessCommand::Sync { reply }))
            .ok()?;
        answer.recv().ok()
    }

    /// Holds replies produced for broker commands until released or synced,
    /// modelling a busy machine whose input thread answers late.
    pub(crate) fn hold_headless_answers(&self) {
        self.harness(|reply| HarnessCommand::HoldAnswers { hold: true, reply });
    }

    pub(crate) fn release_headless_answers(&self) {
        self.harness(|reply| HarnessCommand::HoldAnswers { hold: false, reply });
    }

    fn harness<T>(&self, command: impl FnOnce(mpsc::Sender<T>) -> HarnessCommand) -> T {
        let (reply, answer) = mpsc::channel();
        self.commands
            .send(InputCommand::Harness(command(reply)))
            .expect("the headless input thread is gone");
        // Answered by the input thread at once, without the broker's loop.
        answer.recv().expect("the headless input thread ended")
    }
}
