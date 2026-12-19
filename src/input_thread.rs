//! The thread that follows the physical input devices.
//!
//! Every event libinput reports arrives through one file descriptor, and the
//! kernel buffers what it has not been given yet per open device. Reading that
//! descriptor from the thread that also renders means not reading it for as
//! long as a frame takes, and a mouse reporting every millisecond fills the
//! kernel's buffer long before a heavy frame is done. What overflows is not
//! delayed but lost: the kernel drops the buffered events and resynchronizes,
//! and every relative motion inside them is gone, so the pointer resumes
//! somewhere behind where the hand actually put it.
//!
//! So libinput lives here instead, on a thread that never composes, never
//! talks to a display, and never waits for the desktop generation. It applies
//! motion straight to the [`SharedPointer`] the renderer draws from, and hands
//! the loop thread everything that needs canonical Wayland state — buttons,
//! keys, scrolling, device arrivals — in the order it observed them.
//!
//! ## Which thread owns what
//!
//! The libinput context is owned exclusively by this thread: libinput is not
//! thread-safe, and a device's acceleration settings are configured through
//! the same context that reads its events. The loop thread therefore reaches
//! libinput only by [`InputCommand`]. Lifecycle and policy commands receive
//! exactly one [`CommandOutcome`]; LED notifications never block the sender.
//!
//! Opening a device is the other way round. Devices are opened through libseat,
//! whose smithay session handle is single-threaded and stays with the loop
//! thread that also opens DRM nodes with it, so libinput's requests to open and
//! close devices are sent back as [`InputCall`]s and answered there. That
//! happens on device hotplug, on suspend, and on resume — never on the path an
//! ordinary mouse packet takes.
//!
//! Only the loop thread ever blocks on the other: it serves open and close
//! requests while it waits for a command's outcome, so a command that itself
//! opens devices — resuming after a VT switch — cannot deadlock against the
//! session handle it needs.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{anyhow, bail, Context, Result};
use smithay::{
    backend::{
        input::{
            AbsolutePositionEvent, Axis as BackendAxis, AxisSource as BackendAxisSource,
            ButtonState, Device as _, Event as _, GestureBeginEvent, GestureEndEvent,
            GesturePinchUpdateEvent, GestureSwipeUpdateEvent, InputEvent, KeyState,
            KeyboardKeyEvent, Keycode, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
            TouchEvent, TouchSlot,
        },
        libinput::LibinputInputBackend,
        session::{libseat::LibSeatSession, AsErrno, Session},
    },
    input::{keyboard::LedState, pointer::AxisFrame},
    reexports::{
        calloop::{
            channel::{self, Event as ChannelEvent},
            generic::Generic,
            ping::Ping,
            timer::{TimeoutAction, Timer},
            EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction,
        },
        input::{
            AccelProfile, Device as LibinputDevice, DeviceCapability as LibinputDeviceCapability,
            Led, Libinput, LibinputInterface, SendEventsMode,
        },
        rustix::fs::OFlags,
    },
};
use tracing::{error, info, warn};

mod devices;
#[cfg(test)]
mod keyboard_leds_tests;
#[cfg(test)]
mod pointer_buttons_tests;
mod receipts;
#[cfg(test)]
mod receipts_tests;
mod seat;
mod tablet;
#[cfg(test)]
mod virtual_seat;

use crate::desktop_observation::{ObservedInputEvent, ObservedInputKind};
pub(crate) use receipts::InputConsumption;
use receipts::InputSource;
use seat::Seat;
#[cfg(test)]
pub(crate) use virtual_seat::{VirtualDevice, VirtualSeatReading, VirtualSetting};

use crate::desktop_protocol::{
    InputTime, PointerDeviceConfiguration, PointerDeviceInventory, PointerSettings,
};

use crate::{
    desktop_protocol::{DesktopActivity, PointerAccelerationProfile, PointerPolicy},
    model::{Point, PointerMove, SharedPointer},
    performance::{self, Counter, Phase},
};

/// Kernel thread name (<15-byte `/proc/<pid>/task/*/comm` truncation limit) so session checks can
/// verify live input apart from rendering.
pub const INPUT_THREAD_NAME: &str = "seeddesk-input";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PhysicalActivityKind {
    Keyboard,
    PointerMotion,
    PointerButton,
    PointerScroll,
    Touch,
    Gesture,
}

/// Content-free physical activity shared with broker desktop snapshots (serial and monotonic age
/// only; no payloads cross). Lives beside libinput so edge-clamped motion and app-routed input
/// still count.
#[derive(Debug)]
pub struct PhysicalActivity {
    reading: Mutex<PhysicalActivityReading>,
    /// How many physical pointer, key, touch and pen presses have been
    /// numbered. Every press takes the next number as it arrives, so a press
    /// numbered at or below a reading of this was made before that reading.
    presses: AtomicU64,
}

#[derive(Debug)]
struct PhysicalActivityReading {
    serial: u64,
    last: Instant,
}

impl Default for PhysicalActivity {
    fn default() -> Self {
        Self {
            reading: Mutex::new(PhysicalActivityReading {
                serial: 0,
                last: crate::clock::behaviour(),
            }),
            presses: AtomicU64::new(0),
        }
    }
}

impl PhysicalActivity {
    #[cfg(test)]
    pub(crate) fn note_headless(&self) {
        self.note(PhysicalActivityKind::Keyboard);
    }

    pub(crate) fn number_press(&self) -> u64 {
        self.presses
            .fetch_add(1, Ordering::AcqRel)
            .checked_add(1)
            .expect("physical press numbering exhausted")
    }

    pub(crate) fn numbered_presses(&self) -> u64 {
        self.presses.load(Ordering::Acquire)
    }

    fn note(&self, _kind: PhysicalActivityKind) {
        let mut reading = self
            .reading
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reading.serial = reading.serial.wrapping_add(1);
        reading.last = crate::clock::behaviour();
    }

    /// Hold the lock across age and serial so a new serial cannot pair with a stale event age.
    pub fn snapshot(&self) -> DesktopActivity {
        let reading = self
            .reading
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        DesktopActivity {
            serial: reading.serial,
            idle_micros: u64::try_from(crate::clock::behaviour_since(reading.last).as_micros())
                .unwrap_or(u64::MAX),
        }
    }
}

struct PhysicalInputState {
    pointer: Arc<SharedPointer>,
    activity: Arc<PhysicalActivity>,
    keyboard_leds: Led,
}

#[derive(Clone, Debug)]
pub struct PointerDeviceSettings {
    profile: Option<AccelProfile>,
    settings: PointerSettings,
    defaults: Option<PointerSettings>,
    connection: Option<u64>,
}

/// Relative hand motion carrying both accelerated and raw device deltas (mouselook clients need raw
/// so only their sensitivity applies). Microsecond timestamps follow the client protocol because ms
/// rounding collapses 1000 Hz reports.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RelativePointerMotion {
    pub dx: f64,
    pub dy: f64,
    pub dx_unaccelerated: f64,
    pub dy_unaccelerated: f64,
    pub micros: u64,
}

impl RelativePointerMotion {
    /// Sums batched relative motions; unlike position coalescing, keeping only the last report
    /// drops hand travel distance.
    fn followed_by(self, next: Self) -> Self {
        Self {
            dx: self.dx + next.dx,
            dy: self.dy + next.dy,
            dx_unaccelerated: self.dx_unaccelerated + next.dx_unaccelerated,
            dy_unaccelerated: self.dy_unaccelerated + next.dy_unaccelerated,
            micros: next.micros,
        }
    }

    pub fn accumulate(owed: &mut Option<Self>, next: Self) {
        *owed = Some(owed.map_or(next, |owed| owed.followed_by(next)));
    }
}

/// Ordered pointer-thread events; motion is emitted despite SharedPointer so clicks route to the
/// button-down position, traversed displays update, and raw movement isn't lost to edge clamping or
/// pointer locks.
#[derive(Debug)]
pub enum InputMessage {
    TabletDevices {
        event: crate::desktop_protocol::TabletDevicesEvent,
    },
    TabletTool {
        input: crate::desktop_protocol::DesktopTabletEvent,
        output: Option<String>,
    },
    /// Captures a direct-input connection and source clock without changing
    /// the legacy virtual-seat touch helpers' payload shape.
    TouchSource {
        device: u64,
        time: InputTime,
        input: Box<InputMessage>,
    },
    InputDeviceRemoved {
        device: u64,
    },
    /// Source provenance travels with its actual payload, never as a separate
    /// acknowledgement which could overtake the event it describes.
    Observed {
        event: ObservedInputEvent,
        messages: Vec<InputMessage>,
    },
    PointerDevices {
        request: Option<u64>,
        inventory: PointerDeviceInventory,
        error: Option<String>,
    },
    PointerMoved {
        /// Where the pointer ended up, when it went anywhere at all. A hand
        /// pushing against a screen edge — or against a program holding the
        /// pointer still — moves the mouse without moving the pointer.
        moved: Option<PointerMove>,
        /// Raw hand motion for relative devices (absent for absolute ones); diverges from pointer
        /// position at screen edges and is required by mouselook clients.
        relative: Option<RelativePointerMotion>,
        time: u32,
    },
    PointerButton {
        origin: crate::desktop_protocol::PointerButtonOrigin,
        position: Point,
        button: u32,
        state: ButtonState,
        time: u32,
        source_time: InputTime,
        press_sequence: u64,
    },
    PointerAxis {
        frame: AxisFrame,
    },
    TouchDown {
        slot: TouchSlot,
        position: Point,
        time: u32,
        /// The touch-down's number among physical presses
        /// ([`PhysicalActivity::number_press`]).
        press_sequence: u64,
    },
    TouchMotion {
        slot: TouchSlot,
        position: Point,
        time: u32,
    },
    TouchUp {
        slot: TouchSlot,
        time: u32,
    },
    TouchCancel,
    TouchFrame,
    GestureSwipeBegin {
        fingers: u32,
        time: u32,
    },
    GestureSwipeUpdate {
        delta: Point,
        time: u32,
    },
    GestureSwipeEnd {
        cancelled: bool,
        time: u32,
    },
    GesturePinchBegin {
        fingers: u32,
        time: u32,
    },
    GesturePinchUpdate {
        delta: Point,
        scale: f64,
        rotation: f64,
        time: u32,
    },
    GesturePinchEnd {
        cancelled: bool,
        time: u32,
    },
    Key {
        device: String,
        key: Keycode,
        state: KeyState,
        time: u32,
        /// Zero for a release.
        press_sequence: u64,
    },
    DeviceRemoved {
        device: String,
        keyboard: bool,
    },
    /// A device arrived that the current generation's pointer policy cannot be
    /// applied to, which the loop thread answers the same way it answers any
    /// other policy it cannot honour.
    DevicePolicyFailed {
        device: String,
        error: String,
    },
}

/// Work only the libinput context can carry out, sent from the loop thread.
#[derive(Debug)]
enum InputCommand {
    Seat(SeatCommand),
    Suspend,
    Resume,
    Stop,
    /// What a headless session does to its virtual seat: plugging a device
    /// in or out, and waiting for everything sent before to be carried out.
    /// Only the headless input thread is ever sent one.
    #[cfg(test)]
    Harness(virtual_seat::HarnessCommand),
}

#[derive(Debug)]
enum SeatCommand {
    QueryTabletDevices(u64),
    ConfigureTabletDevices {
        request: u64,
        serial: u64,
        configurations: Vec<crate::desktop_protocol::TabletDeviceConfiguration>,
    },
    QueryPointerDevices(u64),
    ConfigurePointerDevices {
        request: u64,
        serial: u64,
        configurations: Vec<PointerDeviceConfiguration>,
    },
    SetKeyboardLeds(Led),
    ValidatePointerPolicy(PointerPolicy),
    ApplyPointerPolicyTransactionally(PointerPolicy),
    RestorePointerDeviceSettings {
        settings: BTreeMap<String, PointerDeviceSettings>,
        policy: PointerPolicy,
    },
}

/// What one lifecycle or policy command produced. LED notifications have no reply.
#[derive(Debug)]
enum CommandOutcome {
    Started(Result<()>),
    Completed(Result<()>),
    Settings(Result<BTreeMap<String, PointerDeviceSettings>>),
}

/// Something the pointer thread needs the loop thread to do, because the loop
/// thread owns the libseat session every device is opened through.
enum InputCall {
    OpenDevice {
        path: PathBuf,
        flags: i32,
        reply: mpsc::Sender<std::result::Result<std::os::fd::OwnedFd, i32>>,
    },
    CloseDevice {
        fd: std::os::fd::OwnedFd,
        reply: mpsc::Sender<()>,
    },
    Completed(CommandOutcome),
}

pub struct InputThread {
    events: mpsc::Receiver<InputMessage>,
    calls: mpsc::Receiver<InputCall>,
    commands: channel::Sender<InputCommand>,
    thread: Option<thread::JoinHandle<()>>,
}

/// Sends the physical seat's XKB indicators to their libinput owner without
/// waiting in a Wayland callback. No libinput handle leaves the input thread.
#[derive(Clone)]
pub struct KeyboardLedSender {
    commands: channel::Sender<InputCommand>,
}

impl KeyboardLedSender {
    pub fn update(&self, state: LedState) -> Result<()> {
        self.commands
            .send(InputCommand::Seat(SeatCommand::SetKeyboardLeds(
                state.into(),
            )))
            .map_err(|_| anyhow!("the input thread ended before keyboard lights could be updated"))
    }
}

impl InputThread {
    /// Starts the thread and waits until libinput watches the seat. Borrows `session` because seat
    /// assignment opens existing devices immediately and those requests are answered here.
    pub fn start(
        session: &mut impl SeatDevices,
        seat: String,
        pointer: Arc<SharedPointer>,
        activity: Arc<PhysicalActivity>,
        keyboard_leds: LedState,
        policy: PointerPolicy,
        wake: Ping,
    ) -> Result<Self> {
        let (events_sender, events) = mpsc::channel();
        let (calls_sender, calls) = mpsc::channel();
        let (commands, commands_channel) = channel::channel();
        let input = PhysicalInputState {
            pointer,
            activity,
            keyboard_leds: keyboard_leds.into(),
        };
        let thread = thread::Builder::new()
            .name(INPUT_THREAD_NAME.to_owned())
            .spawn(move || {
                promote_input_thread();
                run(
                    &seat,
                    input,
                    policy,
                    &events_sender,
                    &calls_sender,
                    commands_channel,
                    &wake,
                );
            })
            .context("spawn the pointer input thread")?;
        let mut started = Self {
            events,
            calls,
            commands,
            thread: Some(thread),
        };
        match started.await_outcome(session) {
            Ok(CommandOutcome::Started(result)) => match result {
                Ok(()) => Ok(started),
                Err(error) => {
                    started.stop(session);
                    Err(error)
                }
            },
            Ok(other) => {
                started.stop(session);
                bail!("the pointer input thread answered its startup with {other:?}")
            }
            Err(error) => {
                started.stop(session);
                Err(error)
            }
        }
    }

    pub fn keyboard_led_sender(&self) -> KeyboardLedSender {
        KeyboardLedSender {
            commands: self.commands.clone(),
        }
    }

    /// Pop one message at a time so a release arriving mid-dispatch stays eligible in the same
    /// drain.
    pub fn next_message(&self) -> std::result::Result<InputMessage, mpsc::TryRecvError> {
        self.events.try_recv()
    }

    pub fn serve(&self, session: &mut impl SeatDevices) {
        while let Ok(call) = self.calls.try_recv() {
            if let Some(outcome) = answer(call, session) {
                error!(
                    event = "unrequested_input_thread_outcome",
                    outcome = ?outcome,
                    "the pointer input thread completed a command nothing was waiting for"
                );
            }
        }
    }

    /// Enqueues bounded work without waiting on discovery or hardware from the
    /// rendering thread. Results share the physical event stream's ordering.
    pub fn tablet_input(&self, input: crate::desktop_protocol::TabletInputAction) -> Result<()> {
        use crate::desktop_protocol::TabletInputAction;
        input.validate()?;
        let command = match input {
            TabletInputAction::Query { request } => SeatCommand::QueryTabletDevices(request),
            TabletInputAction::Configure {
                request,
                serial,
                configurations,
            } => SeatCommand::ConfigureTabletDevices {
                request,
                serial,
                configurations,
            },
        };
        self.commands
            .send(InputCommand::Seat(command))
            .map_err(|_| anyhow!("The input service is unavailable. Restart SeedDesk."))
    }

    pub fn query_pointer_devices(&self, request: u64) -> Result<()> {
        self.commands
            .send(InputCommand::Seat(SeatCommand::QueryPointerDevices(
                request,
            )))
            .map_err(|_| anyhow!("The input service is unavailable. Restart SeedDesk."))
    }

    pub fn configure_pointer_devices(
        &self,
        request: u64,
        serial: u64,
        configurations: Vec<PointerDeviceConfiguration>,
    ) -> Result<()> {
        crate::desktop_protocol::validate_pointer_configurations(&configurations)?;
        self.commands
            .send(InputCommand::Seat(SeatCommand::ConfigurePointerDevices {
                request,
                serial,
                configurations,
            }))
            .map_err(|_| anyhow!("The input service is unavailable. Restart SeedDesk."))
    }

    pub fn suspend(&self, session: &mut impl SeatDevices) -> Result<()> {
        self.complete(session, InputCommand::Suspend)
    }

    pub fn resume(&self, session: &mut impl SeatDevices) -> Result<()> {
        self.complete(session, InputCommand::Resume)
    }

    pub fn validate_pointer_policy(
        &self,
        session: &mut impl SeatDevices,
        policy: PointerPolicy,
    ) -> Result<()> {
        self.complete(
            session,
            InputCommand::Seat(SeatCommand::ValidatePointerPolicy(policy)),
        )
    }

    /// Applies `policy` to every device, restoring the exact settings each one
    /// had if any of them refuses it, and returns those settings so a later
    /// step of the same reload can roll the whole policy back.
    pub fn apply_pointer_policy_transactionally(
        &self,
        session: &mut impl SeatDevices,
        policy: PointerPolicy,
    ) -> Result<BTreeMap<String, PointerDeviceSettings>> {
        let outcome = self.request(
            session,
            InputCommand::Seat(SeatCommand::ApplyPointerPolicyTransactionally(policy)),
        )?;
        match outcome {
            CommandOutcome::Settings(result) => result,
            other => bail!("the pointer input thread answered a policy application with {other:?}"),
        }
    }

    /// Puts every device back to `settings`, and puts `policy` back in front of
    /// the devices that arrive from now on.
    pub fn restore_pointer_device_settings(
        &self,
        session: &mut impl SeatDevices,
        settings: BTreeMap<String, PointerDeviceSettings>,
        policy: PointerPolicy,
    ) -> Result<()> {
        self.complete(
            session,
            InputCommand::Seat(SeatCommand::RestorePointerDeviceSettings { settings, policy }),
        )
    }

    /// Ends the thread and waits for it, answering the device closes that
    /// dropping the libinput context asks for.
    pub fn stop(&mut self, session: &mut impl SeatDevices) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        // Ignore send error if the thread already exited; still drain calls so held devices close.
        let _ = self.commands.send(InputCommand::Stop);
        while let Ok(call) = self.calls.recv() {
            if let Some(outcome) = answer(call, session) {
                warn!(
                    event = "input_thread_outcome_during_stop",
                    outcome = ?outcome,
                    "a command completed while the pointer input thread was stopping"
                );
            }
        }
        if thread.join().is_err() {
            error!(
                event = "input_thread_panicked",
                "the pointer input thread ended in a panic"
            );
        }
    }

    fn complete(&self, session: &mut impl SeatDevices, command: InputCommand) -> Result<()> {
        match self.request(session, command)? {
            CommandOutcome::Completed(result) => result,
            other => bail!("the pointer input thread answered a command with {other:?}"),
        }
    }

    fn request(
        &self,
        session: &mut impl SeatDevices,
        command: InputCommand,
    ) -> Result<CommandOutcome> {
        self.commands
            .send(command)
            .map_err(|error| anyhow!("the pointer input thread is gone: {error}"))?;
        self.await_outcome(session)
    }

    /// Waits for the outcome of the one outstanding command, serving the
    /// device opens and closes that carrying it out may need.
    fn await_outcome(&self, session: &mut impl SeatDevices) -> Result<CommandOutcome> {
        loop {
            let call = self
                .calls
                .recv()
                .context("await an answer from the pointer input thread")?;
            if let Some(outcome) = answer(call, session) {
                return Ok(outcome);
            }
        }
    }
}

/// The seat the loop thread opens and closes the pointer thread's devices
/// through: the libseat session a real desktop holds.
pub trait SeatDevices {
    /// Opens `path` for libinput, or says which errno refused it.
    fn open_device(
        &mut self,
        path: &Path,
        flags: i32,
    ) -> std::result::Result<std::os::fd::OwnedFd, i32>;
    fn close_device(&mut self, fd: std::os::fd::OwnedFd) -> Result<()>;
}

impl SeatDevices for LibSeatSession {
    fn open_device(
        &mut self,
        path: &Path,
        flags: i32,
    ) -> std::result::Result<std::os::fd::OwnedFd, i32> {
        self.open(path, OFlags::from_bits_truncate(flags as u32))
            .map_err(|error| error.as_errno().unwrap_or(libc::EPERM))
    }

    fn close_device(&mut self, fd: std::os::fd::OwnedFd) -> Result<()> {
        self.close(fd).map_err(|error| anyhow!("{error}"))
    }
}

fn answer(call: InputCall, session: &mut impl SeatDevices) -> Option<CommandOutcome> {
    match call {
        InputCall::OpenDevice { path, flags, reply } => {
            let opened = session.open_device(&path, flags);
            if let Err(errno) = &opened {
                warn!(event = "input_device_open_failed", path = %path.display(), errno);
            }
            let _ = reply.send(opened);
            None
        }
        InputCall::CloseDevice { fd, reply } => {
            if let Err(error) = session.close_device(fd) {
                warn!(event = "input_device_close_failed", %error);
            }
            let _ = reply.send(());
            None
        }
        InputCall::Completed(outcome) => Some(outcome),
    }
}

struct SessionDevices {
    calls: mpsc::Sender<InputCall>,
    wake: Ping,
}

impl LibinputInterface for SessionDevices {
    fn open_restricted(
        &mut self,
        path: &Path,
        flags: i32,
    ) -> std::result::Result<std::os::fd::OwnedFd, i32> {
        let (reply, answer) = mpsc::channel();
        self.calls
            .send(InputCall::OpenDevice {
                path: path.to_path_buf(),
                flags,
                reply,
            })
            .map_err(|_| libc::ENODEV)?;
        self.wake.ping();
        answer.recv().map_err(|_| libc::ENODEV)?
    }

    fn close_restricted(&mut self, fd: std::os::fd::OwnedFd) {
        let (reply, answer) = mpsc::channel();
        if self
            .calls
            .send(InputCall::CloseDevice { fd, reply })
            .is_err()
        {
            return;
        }
        self.wake.ping();
        // Waited for, because libinput may reopen the same device as soon as
        // this returns and the session must have let go of it by then.
        let _ = answer.recv();
    }
}

/// Kernel drops EV_LED writes matching its current state, so one early restore on arrival can be
/// lost to device reset.
const LED_RESTORE_DELAYS: [Duration; 4] = [
    Duration::from_millis(50),
    Duration::from_millis(250),
    Duration::from_millis(1000),
    Duration::from_millis(3000),
];

/// Returns LED restore retry delays, or `&[]` when suspended or unlit so ordinary boots and VT
/// switches schedule no timers.
fn led_restore_delays(leds: Led, suspended: bool) -> &'static [Duration] {
    if suspended || leds.is_empty() {
        return &[];
    }
    &LED_RESTORE_DELAYS
}

struct State {
    libinput: Libinput,
    pointer: Arc<SharedPointer>,
    activity: Arc<PhysicalActivity>,
    seat: Seat<LibinputDevice>,
    pending_commands: Vec<ChannelEvent<InputCommand>>,
    source_epoch: u64,
    input_source: InputSource,
    pointer_press_sequence: u64,
    events: mpsc::Sender<InputMessage>,
    calls: mpsc::Sender<InputCall>,
    wake: Ping,
    signal: LoopSignal,
    handle: LoopHandle<'static, State>,
}

fn promote_input_thread() {
    let role = seeddesk_core::realtime::RealtimeRole::InputThread;
    match seeddesk_core::realtime::promote_current_thread(role) {
        seeddesk_core::realtime::PromotionOutcome::Realtime {
            priority,
            rttime_us,
        } => {
            info!(
                event = "thread_realtime_promoted",
                role = role.name(),
                priority,
                rttime_us
            );
        }
        seeddesk_core::realtime::PromotionOutcome::HighPriority { nice } => {
            info!(
                event = "thread_high_priority_fallback",
                role = role.name(),
                nice
            );
        }
        seeddesk_core::realtime::PromotionOutcome::Unchanged { reason } => {
            tracing::debug!(
                event = "thread_priority_unchanged",
                role = role.name(),
                reason
            );
        }
    }
}

fn run(
    seat: &str,
    input: PhysicalInputState,
    policy: PointerPolicy,
    events: &mpsc::Sender<InputMessage>,
    calls: &mpsc::Sender<InputCall>,
    commands: channel::Channel<InputCommand>,
    wake: &Ping,
) {
    let started = start_libinput(seat, calls, wake);
    let libinput = match started {
        Ok(libinput) => libinput,
        Err(error) => {
            report(calls, wake, CommandOutcome::Started(Err(error)));
            return;
        }
    };
    let mut event_loop: EventLoop<'static, State> = match EventLoop::try_new() {
        Ok(event_loop) => event_loop,
        Err(error) => {
            report(
                calls,
                wake,
                CommandOutcome::Started(Err(anyhow!("create the pointer thread loop: {error}"))),
            );
            return;
        }
    };
    let mut state = State {
        libinput: libinput.clone(),
        pointer: input.pointer,
        activity: input.activity,
        seat: Seat::new(input.keyboard_leds, policy),
        pending_commands: Vec::new(),
        source_epoch: 1,
        input_source: InputSource::default(),
        pointer_press_sequence: 0,
        events: events.clone(),
        calls: calls.clone(),
        wake: wake.clone(),
        signal: event_loop.get_signal(),
        handle: event_loop.handle(),
    };
    let sources = event_loop
        .handle()
        .insert_source(
            Generic::new(libinput, Interest::READ, Mode::Level),
            |_, _, state| state.dispatch_libinput().map(|()| PostAction::Continue),
        )
        .map_err(|error| anyhow!("watch libinput from the pointer thread: {error}"))
        .and_then(|_| {
            event_loop
                .handle()
                .insert_source(commands, |event, (), state| {
                    state.pending_commands.push(event)
                })
                .map_err(|error| anyhow!("watch pointer thread commands: {error}"))
        });
    if let Err(error) = sources {
        report(calls, wake, CommandOutcome::Started(Err(error)));
        return;
    }
    // Assigning the seat queues arrivals without necessarily making the fd
    // readable. Initialize devices before reporting that input is ready.
    if let Err(error) = state.dispatch_libinput() {
        report(calls, wake, CommandOutcome::Started(Err(error.into())));
        return;
    }
    report(calls, wake, CommandOutcome::Started(Ok(())));
    info!(event = "input_thread_started", seat);
    if let Err(error) = event_loop.run(None, &mut state, |state| {
        for command in std::mem::take(&mut state.pending_commands) {
            state.command(command);
        }
    }) {
        error!(event = "input_thread_loop_failed", %error);
    }
    info!(event = "input_thread_stopped");
}

fn start_libinput(seat: &str, calls: &mpsc::Sender<InputCall>, wake: &Ping) -> Result<Libinput> {
    let mut libinput = Libinput::new_with_udev(SessionDevices {
        calls: calls.clone(),
        wake: wake.clone(),
    });
    libinput
        .udev_assign_seat(seat)
        .map_err(|()| anyhow!("libinput rejected discovered seat {seat:?}"))?;
    Ok(libinput)
}

fn report(calls: &mpsc::Sender<InputCall>, wake: &Ping, outcome: CommandOutcome) {
    if calls.send(InputCall::Completed(outcome)).is_ok() {
        wake.ping();
    }
}

impl State {
    /// Drain events already queued by startup/resume as well as fd readiness.
    /// Keep every supported input event on this same ordered delivery path;
    /// consuming only device events here would lose keys queued beside them.
    fn dispatch_libinput(&mut self) -> std::io::Result<()> {
        use smithay::backend::libinput::PointerScrollAxis;
        use smithay::reexports::input::event::EventTrait;
        use smithay::reexports::input::{event, Event};

        self.libinput.dispatch()?;
        while let Some(event) = self.libinput.next() {
            let event = match event {
                Event::Device(event::DeviceEvent::Added(event)) => InputEvent::DeviceAdded {
                    device: event.device(),
                },
                Event::Device(event::DeviceEvent::Removed(event)) => InputEvent::DeviceRemoved {
                    device: event.device(),
                },
                Event::Keyboard(event::KeyboardEvent::Key(event)) => InputEvent::Keyboard { event },
                Event::Pointer(event::PointerEvent::Motion(event)) => {
                    InputEvent::PointerMotion { event }
                }
                Event::Pointer(event::PointerEvent::MotionAbsolute(event)) => {
                    InputEvent::PointerMotionAbsolute { event }
                }
                Event::Pointer(event::PointerEvent::Button(event)) => {
                    InputEvent::PointerButton { event }
                }
                Event::Pointer(event::PointerEvent::ScrollWheel(event)) => {
                    InputEvent::PointerAxis {
                        event: PointerScrollAxis::Wheel(event),
                    }
                }
                Event::Pointer(event::PointerEvent::ScrollFinger(event)) => {
                    InputEvent::PointerAxis {
                        event: PointerScrollAxis::Finger(event),
                    }
                }
                Event::Pointer(event::PointerEvent::ScrollContinuous(event)) => {
                    InputEvent::PointerAxis {
                        event: PointerScrollAxis::Continuous(event),
                    }
                }
                Event::Touch(event::TouchEvent::Down(event)) => InputEvent::TouchDown { event },
                Event::Touch(event::TouchEvent::Motion(event)) => InputEvent::TouchMotion { event },
                Event::Touch(event::TouchEvent::Up(event)) => InputEvent::TouchUp { event },
                Event::Touch(event::TouchEvent::Cancel(event)) => InputEvent::TouchCancel { event },
                Event::Touch(event::TouchEvent::Frame(event)) => InputEvent::TouchFrame { event },
                Event::Gesture(event::GestureEvent::Swipe(
                    event::gesture::GestureSwipeEvent::Begin(event),
                )) => InputEvent::GestureSwipeBegin { event },
                Event::Gesture(event::GestureEvent::Swipe(
                    event::gesture::GestureSwipeEvent::Update(event),
                )) => InputEvent::GestureSwipeUpdate { event },
                Event::Gesture(event::GestureEvent::Swipe(
                    event::gesture::GestureSwipeEvent::End(event),
                )) => InputEvent::GestureSwipeEnd { event },
                Event::Gesture(event::GestureEvent::Pinch(
                    event::gesture::GesturePinchEvent::Begin(event),
                )) => InputEvent::GesturePinchBegin { event },
                Event::Gesture(event::GestureEvent::Pinch(
                    event::gesture::GesturePinchEvent::Update(event),
                )) => InputEvent::GesturePinchUpdate { event },
                Event::Gesture(event::GestureEvent::Pinch(
                    event::gesture::GesturePinchEvent::End(event),
                )) => InputEvent::GesturePinchEnd { event },
                Event::Gesture(event::GestureEvent::Hold(
                    event::gesture::GestureHoldEvent::Begin(event),
                )) => InputEvent::GestureHoldBegin { event },
                Event::Gesture(event::GestureEvent::Hold(
                    event::gesture::GestureHoldEvent::End(event),
                )) => InputEvent::GestureHoldEnd { event },
                Event::Tablet(event::TabletToolEvent::Axis(event)) => {
                    InputEvent::TabletToolAxis { event }
                }
                Event::Tablet(event::TabletToolEvent::Proximity(event)) => {
                    InputEvent::TabletToolProximity { event }
                }
                Event::Tablet(event::TabletToolEvent::Tip(event)) => {
                    InputEvent::TabletToolTip { event }
                }
                Event::Tablet(event::TabletToolEvent::Button(event)) => {
                    InputEvent::TabletToolButton { event }
                }
                Event::Switch(event::SwitchEvent::Toggle(event)) => {
                    InputEvent::SwitchToggle { event }
                }
                _ => continue,
            };
            self.process(event);
        }
        Ok(())
    }

    fn process(&mut self, event: InputEvent<LibinputInputBackend>) {
        let _span = performance::span(Phase::InputEvent);
        let recorder = performance::recorder();
        recorder.increment(Counter::InputEvents);
        match event {
            InputEvent::PointerMotion { event } => {
                if !self.seat.pointer_enabled(event.device().sysname()) {
                    return;
                }
                recorder.increment(Counter::PointerMotions);
                self.activity.note(PhysicalActivityKind::PointerMotion);
                let delta = event.delta();
                let unaccelerated = event.delta_unaccel();
                if unaccelerated.x != 0.0 || unaccelerated.y != 0.0 {
                    self.seat.configurations.motion(event.device().sysname());
                }
                // Always sent even when `moved` is None (edge clamp or pointer lock), so mouselook
                // programs still receive raw hand motion.
                let moved = self.pointer.move_by(delta.x, delta.y);
                self.send_device_event(
                    &event,
                    ObservedInputKind::PointerMotion,
                    InputMessage::PointerMoved {
                        moved,
                        relative: Some(RelativePointerMotion {
                            dx: delta.x,
                            dy: delta.y,
                            dx_unaccelerated: unaccelerated.x,
                            dy_unaccelerated: unaccelerated.y,
                            micros: event.time(),
                        }),
                        time: event.time_msec(),
                    },
                );
            }
            InputEvent::PointerMotionAbsolute { event } => {
                if !self.seat.pointer_enabled(event.device().sysname()) {
                    return;
                }
                recorder.increment(Counter::PointerMotions);
                self.activity.note(PhysicalActivityKind::PointerMotion);
                let device = event.device();
                let normalized = event.position_transformed((1, 1).into());
                self.seat.configurations.motion(device.sysname());
                let Some(position) = self.pointer.direct_pointer_position(
                    device.output_name().as_deref(),
                    Point {
                        x: normalized.x,
                        y: normalized.y,
                    },
                ) else {
                    return;
                };
                // Omit relative motion for absolute devices: distance between sampled positions
                // reflects polling rate, not hand movement.
                if let Some(moved) = self.pointer.set_absolute(position.x, position.y) {
                    self.send_device_event(
                        &event,
                        ObservedInputKind::PointerMotion,
                        InputMessage::PointerMoved {
                            moved: Some(moved),
                            relative: None,
                            time: event.time_msec(),
                        },
                    );
                }
            }
            InputEvent::PointerButton { event } => {
                recorder.increment(Counter::PointerButtons);
                self.activity.note(PhysicalActivityKind::PointerButton);
                if event.state() == ButtonState::Pressed {
                    // Pointer and key presses share one numbering.
                    self.pointer_press_sequence = self.activity.number_press();
                }
                // Aggregate mapped codes before the broker or Smithay sees them.
                // Every physical report still gets its observation receipt, even
                // when another device already holds this logical button.
                let message = self.seat.pointer_button(
                    &event.device().id(),
                    InputMessage::PointerButton {
                        origin: crate::desktop_protocol::PointerButtonOrigin::Native,
                        position: self.pointer.position(),
                        button: event.button_code(),
                        state: event.state(),
                        time: event.time_msec(),
                        source_time: InputTime {
                            epoch: self.source_epoch,
                            micros: event.time(),
                        },
                        press_sequence: self.pointer_press_sequence,
                    },
                );
                let observed = self.input_source.event(
                    self.source_epoch,
                    &event.device().id(),
                    Some(event.time()),
                    ObservedInputKind::PointerButton,
                );
                match observed {
                    Some(event) => self.send(InputMessage::Observed {
                        event,
                        messages: message.into_iter().collect(),
                    }),
                    None => self.send_all(message.into_iter().collect()),
                }
            }
            InputEvent::PointerAxis { event } => {
                if !self.seat.pointer_enabled(event.device().sysname()) {
                    return;
                }
                recorder.increment(Counter::PointerScrolls);
                self.activity.note(PhysicalActivityKind::PointerScroll);
                let source = event.source();
                let mut frame = AxisFrame::new(event.time_msec()).source(source);
                for axis in [BackendAxis::Horizontal, BackendAxis::Vertical] {
                    frame = frame.relative_direction(axis, event.relative_direction(axis));
                    let (amount, v120) = self.seat.configurations.wheel_axis(
                        event.device().sysname(),
                        source,
                        axis,
                        event.amount(axis),
                        event.amount_v120(axis),
                    );
                    if let Some(amount) = amount {
                        if amount == 0.0 && source == BackendAxisSource::Finger {
                            frame = frame.stop(axis);
                        } else {
                            frame = frame.value(axis, amount);
                        }
                    }
                    if let Some(v120) = v120 {
                        frame = frame.v120(axis, v120);
                    }
                }
                self.send_device_event(
                    &event,
                    ObservedInputKind::PointerAxis,
                    InputMessage::PointerAxis { frame },
                );
            }
            InputEvent::TabletToolAxis { event } => self.tablet_event(&event, None),
            InputEvent::TabletToolProximity { event } => {
                use smithay::backend::input::{ProximityState, TabletToolProximityEvent};
                let change = if event.state() == ProximityState::In {
                    crate::desktop_protocol::DesktopTabletChange::ProximityIn {
                        axes: Default::default(),
                    }
                } else {
                    crate::desktop_protocol::DesktopTabletChange::ProximityOut
                };
                self.tablet_event(&event, Some(change));
            }
            InputEvent::TabletToolTip { event } => {
                use smithay::backend::input::{TabletToolTipEvent, TabletToolTipState};
                let change = crate::desktop_protocol::DesktopTabletChange::Tip {
                    down: TabletToolTipEvent::tip_state(&event) == TabletToolTipState::Down,
                };
                self.tablet_event(&event, Some(change));
            }
            InputEvent::TabletToolButton { event } => {
                use smithay::backend::input::TabletToolButtonEvent;
                let change = crate::desktop_protocol::DesktopTabletChange::Button {
                    button: event.button(),
                    state: if TabletToolButtonEvent::button_state(&event) == ButtonState::Pressed {
                        crate::desktop_protocol::DesktopPointerButtonState::Pressed
                    } else {
                        crate::desktop_protocol::DesktopPointerButtonState::Released
                    },
                };
                self.tablet_event(&event, Some(change));
            }
            InputEvent::TouchDown { event } => {
                self.activity.note(PhysicalActivityKind::Touch);
                let device = event.device();
                let normalized = event.position_transformed((1, 1).into());
                let Some(position) = self.pointer.direct_position(
                    device.output_name().as_deref(),
                    Point {
                        x: normalized.x,
                        y: normalized.y,
                    },
                ) else {
                    return;
                };
                let press_sequence = self.activity.number_press();
                self.send_device_event(
                    &event,
                    ObservedInputKind::Touch,
                    InputMessage::TouchDown {
                        slot: event.slot(),
                        position,
                        time: event.time_msec(),
                        press_sequence,
                    },
                );
            }
            InputEvent::TouchMotion { event } => {
                self.activity.note(PhysicalActivityKind::Touch);
                let device = event.device();
                let normalized = event.position_transformed((1, 1).into());
                let Some(position) = self.pointer.direct_position(
                    device.output_name().as_deref(),
                    Point {
                        x: normalized.x,
                        y: normalized.y,
                    },
                ) else {
                    // A contact leaving the shared picture must not release
                    // over its last valid control. Wayland cancels a touch
                    // gesture as a whole; later unmatched motion/up is ignored.
                    self.send_device_event(
                        &event,
                        ObservedInputKind::Touch,
                        InputMessage::TouchCancel,
                    );
                    return;
                };
                self.send_device_event(
                    &event,
                    ObservedInputKind::Touch,
                    InputMessage::TouchMotion {
                        slot: event.slot(),
                        position,
                        time: event.time_msec(),
                    },
                );
            }
            InputEvent::TouchUp { event } => {
                self.activity.note(PhysicalActivityKind::Touch);
                self.send_device_event(
                    &event,
                    ObservedInputKind::Touch,
                    InputMessage::TouchUp {
                        slot: event.slot(),
                        time: event.time_msec(),
                    },
                );
            }
            InputEvent::TouchCancel { event } => {
                self.activity.note(PhysicalActivityKind::Touch);
                self.send_device_event(&event, ObservedInputKind::Touch, InputMessage::TouchCancel);
            }
            InputEvent::TouchFrame { event } => {
                self.send_device_event(&event, ObservedInputKind::Touch, InputMessage::TouchFrame);
            }
            InputEvent::GestureSwipeBegin { event } => {
                if !self.seat.pointer_enabled(event.device().sysname()) {
                    return;
                }
                self.activity.note(PhysicalActivityKind::Gesture);
                self.send_device_event(
                    &event,
                    ObservedInputKind::Gesture,
                    InputMessage::GestureSwipeBegin {
                        fingers: event.fingers(),
                        time: event.time_msec(),
                    },
                );
            }
            InputEvent::GestureSwipeUpdate { event } => {
                if !self.seat.pointer_enabled(event.device().sysname()) {
                    return;
                }
                self.activity.note(PhysicalActivityKind::Gesture);
                let delta = event.delta();
                self.send_device_event(
                    &event,
                    ObservedInputKind::Gesture,
                    InputMessage::GestureSwipeUpdate {
                        delta: Point {
                            x: delta.x,
                            y: delta.y,
                        },
                        time: event.time_msec(),
                    },
                );
            }
            InputEvent::GestureSwipeEnd { event } => {
                // Keep libinput's neutralization/cancel when disabling a device.
                self.activity.note(PhysicalActivityKind::Gesture);
                self.send_device_event(
                    &event,
                    ObservedInputKind::Gesture,
                    InputMessage::GestureSwipeEnd {
                        cancelled: event.cancelled(),
                        time: event.time_msec(),
                    },
                );
            }
            InputEvent::GesturePinchBegin { event } => {
                if !self.seat.pointer_enabled(event.device().sysname()) {
                    return;
                }
                self.activity.note(PhysicalActivityKind::Gesture);
                self.send_device_event(
                    &event,
                    ObservedInputKind::Gesture,
                    InputMessage::GesturePinchBegin {
                        fingers: event.fingers(),
                        time: event.time_msec(),
                    },
                );
            }
            InputEvent::GesturePinchUpdate { event } => {
                if !self.seat.pointer_enabled(event.device().sysname()) {
                    return;
                }
                self.activity.note(PhysicalActivityKind::Gesture);
                let delta = event.delta();
                self.send_device_event(
                    &event,
                    ObservedInputKind::Gesture,
                    InputMessage::GesturePinchUpdate {
                        delta: Point {
                            x: delta.x,
                            y: delta.y,
                        },
                        scale: event.scale(),
                        rotation: event.rotation(),
                        time: event.time_msec(),
                    },
                );
            }
            InputEvent::GesturePinchEnd { event } => {
                // Keep libinput's neutralization/cancel when disabling a device.
                self.activity.note(PhysicalActivityKind::Gesture);
                self.send_device_event(
                    &event,
                    ObservedInputKind::Gesture,
                    InputMessage::GesturePinchEnd {
                        cancelled: event.cancelled(),
                        time: event.time_msec(),
                    },
                );
            }
            InputEvent::Keyboard { event } => {
                recorder.increment(Counter::KeyboardEvents);
                self.activity.note(PhysicalActivityKind::Keyboard);
                self.send_device_event(
                    &event,
                    ObservedInputKind::Key,
                    InputMessage::Key {
                        device: event.device().id(),
                        key: event.key_code(),
                        state: event.state(),
                        time: event.time_msec(),
                        press_sequence: match event.state() {
                            KeyState::Pressed => self.activity.number_press(),
                            KeyState::Released => 0,
                        },
                    },
                );
            }
            InputEvent::DeviceAdded { device } => {
                let mut out = Vec::new();
                // Re-write LEDs after `DeviceAdded` because the immediate seat write races the
                // arrival reset and is dropped if it arrives first.
                let id = device.id();
                // SAFETY: this udev handle remains on libinput's owning thread.
                let (kernel_device, kernel_input_id) = unsafe { device.udev_device() }
                    .map(|node| (node.devnum(), receipts::kernel_input_id(node.syspath())))
                    .unwrap_or_default();
                if self.seat.added(id.clone(), device, &mut out) {
                    let event = self.input_source.added(
                        self.source_epoch,
                        &id,
                        kernel_device,
                        kernel_input_id,
                    );
                    out = vec![InputMessage::Observed {
                        event,
                        messages: out,
                    }];
                    self.restore_keyboard_leds_again();
                }
                self.send_all(out);
            }
            InputEvent::DeviceRemoved { device } => {
                let mut out = Vec::new();
                let event = self.input_source.removed(self.source_epoch, &device.id());
                self.seat.synchronize_pointer(
                    self.pointer.position(),
                    self.source_epoch,
                    self.pointer_press_sequence,
                );
                self.seat.removed(device.id(), &device, &mut out);
                if let Some(event) = event {
                    out = vec![InputMessage::Observed {
                        event,
                        messages: out,
                    }];
                }
                self.send_all(out);
            }
            _ => {}
        }
    }

    fn command(&mut self, event: ChannelEvent<InputCommand>) {
        let command = match event {
            ChannelEvent::Msg(command) => command,
            ChannelEvent::Closed => {
                self.signal.stop();
                return;
            }
        };
        let outcome = match command {
            InputCommand::Seat(command) => {
                let mut out = Vec::new();
                self.seat.synchronize_pointer(
                    self.pointer.position(),
                    self.source_epoch,
                    self.pointer_press_sequence,
                );
                let outcome = self.seat.command(command, &mut out);
                self.send_all(out);
                match outcome {
                    Some(outcome) => outcome,
                    None => return,
                }
            }
            InputCommand::Suspend => {
                self.source_epoch = self
                    .source_epoch
                    .checked_add(1)
                    .expect("physical input stream epoch exhausted");
                self.seat.suspend();
                self.libinput.suspend();
                CommandOutcome::Completed(self.dispatch_libinput().map_err(Into::into))
            }
            InputCommand::Resume => {
                let result = self
                    .libinput
                    .resume()
                    .map_err(|()| anyhow!("libinput refused to resume the seat's devices"))
                    .and_then(|()| {
                        self.seat.suspended = false;
                        self.dispatch_libinput().map_err(Into::into)
                    });
                CommandOutcome::Completed(result)
            }
            InputCommand::Stop => {
                self.signal.stop();
                return;
            }
            // Only the headless session's input thread has a virtual seat
            // to plug anything into; this one's devices are libinput's.
            #[cfg(test)]
            InputCommand::Harness(command) => {
                error!(
                    event = "input_harness_command_refused",
                    command = ?command,
                    "a libinput seat has no virtual devices"
                );
                return;
            }
        };
        report(&self.calls, &self.wake, outcome);
    }

    /// Schedules bounded LED re-writes after device arrival; the arrival serial keeps stale wakes
    /// after suspend or replacement from writing.
    fn restore_keyboard_leds_again(&mut self) {
        let Some((serial, due)) = self.seat.keyboard_led_restoration() else {
            return;
        };
        let scheduled = self.handle.insert_source(
            Timer::from_deadline(due),
            move |_instant, (), state: &mut State| {
                state
                    .seat
                    .restore_keyboard_leds_due(serial)
                    .map_or(TimeoutAction::Drop, TimeoutAction::ToInstant)
            },
        );
        if let Err(error) = scheduled {
            // Losing a repeat costs another chance at a light, never a
            // device or an event, so it is reported and not fatal.
            warn!(event = "keyboard_led_restore_unscheduled", %error);
        }
    }

    fn send_device_event<E: smithay::backend::input::Event<LibinputInputBackend>>(
        &mut self,
        event: &E,
        kind: ObservedInputKind,
        message: InputMessage,
    ) {
        let message = if matches!(
            message,
            InputMessage::TouchDown { .. }
                | InputMessage::TouchMotion { .. }
                | InputMessage::TouchUp { .. }
                | InputMessage::TouchCancel
                | InputMessage::TouchFrame
        ) {
            let Some(device) = self.seat.configurations.connection(&event.device().id()) else {
                return;
            };
            InputMessage::TouchSource {
                device,
                time: InputTime {
                    epoch: self.source_epoch,
                    micros: event.time(),
                },
                input: Box::new(message),
            }
        } else {
            message
        };
        let observed = self.input_source.event(
            self.source_epoch,
            &event.device().id(),
            Some(event.time()),
            kind,
        );
        self.send(match observed {
            Some(event) => InputMessage::Observed {
                event,
                messages: vec![message],
            },
            None => message,
        });
    }

    fn send(&self, message: InputMessage) {
        if self.events.send(message).is_err() {
            self.signal.stop();
            return;
        }
        self.wake.ping();
    }

    fn send_all(&self, messages: Vec<InputMessage>) {
        for message in messages {
            self.send(message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoDevices;

    impl LibinputInterface for NoDevices {
        fn open_restricted(
            &mut self,
            _path: &Path,
            _flags: i32,
        ) -> std::result::Result<std::os::fd::OwnedFd, i32> {
            panic!("the LED command test must not open a physical device")
        }

        fn close_restricted(&mut self, _fd: std::os::fd::OwnedFd) {
            panic!("the LED command test must not own a physical device")
        }
    }

    #[test]
    fn a_release_arriving_during_press_handling_is_part_of_the_same_drain() {
        let (sender, events) = mpsc::channel();
        let (_calls, calls) = mpsc::channel();
        let (commands, _commands) = channel::channel();
        let input = InputThread {
            events,
            calls,
            commands,
            thread: None,
        };
        let message = |state| InputMessage::Key {
            device: "fixture-keyboard".into(),
            key: Keycode::new(40),
            state,
            time: 17,
            press_sequence: 0,
        };
        sender.send(message(KeyState::Pressed)).unwrap();
        let mut states = Vec::new();
        while let Ok(InputMessage::Key { state, .. }) = input.next_message() {
            states.push(state);
            if state == KeyState::Pressed {
                // This is the producer's release while the consumer is inside
                // the press handler. A pre-collected Vec misses it this turn.
                sender.send(message(KeyState::Released)).unwrap();
            }
        }
        assert_eq!(states, vec![KeyState::Pressed, KeyState::Released]);
        assert!(matches!(
            input.next_message(),
            Err(mpsc::TryRecvError::Empty)
        ));
        drop(sender);
        assert!(matches!(
            input.next_message(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }

    #[test]
    fn a_device_arrival_writes_the_lit_indicators_more_than_once() {
        // Guards against the kernel `EV_LED` dedup flake: if the single arrival write lands before
        // the keyboard resets LEDs, the kernel drops it as unchanged and the light stays out.
        let delays = led_restore_delays(Led::CAPSLOCK, false);
        assert!(
            delays.len() > 1,
            "a restore asserted once is the defect: {delays:?}"
        );
        assert!(
            delays.windows(2).all(|pair| pair[0] < pair[1]),
            "the repeats must spread rather than burst: {delays:?}"
        );
        assert!(
            delays
                .last()
                .is_some_and(|last| *last >= Duration::from_secs(1)),
            "the last repeat has to outlast a loaded machine's arrival: {delays:?}"
        );
    }

    #[test]
    fn a_device_arrival_schedules_nothing_when_no_indicator_could_be_lost() {
        // An ordinary boot and an ordinary VT switch must cost no timers: a
        // seat with nothing lit has nothing to restore, and a suspended
        // session's writes reach no device at all.
        assert!(led_restore_delays(Led::empty(), false).is_empty());
        assert!(led_restore_delays(Led::CAPSLOCK, true).is_empty());
        assert!(led_restore_delays(Led::empty(), true).is_empty());
    }

    #[test]
    fn led_notifications_retain_all_indicators_without_answering_a_policy_waiter() {
        let event_loop = EventLoop::<State>::try_new().unwrap();
        let (wake, _source) = smithay::reexports::calloop::ping::make_ping().unwrap();
        let (calls, received) = mpsc::channel();
        let (events, _events) = mpsc::channel();
        let mut state = State {
            libinput: Libinput::new_from_path(NoDevices),
            pointer: Arc::new(SharedPointer::new(Vec::new())),
            activity: Arc::new(PhysicalActivity::default()),
            seat: {
                let mut seat = Seat::new(Led::empty(), PointerPolicy::DeviceDefaults);
                seat.suspend();
                seat
            },
            pending_commands: Vec::new(),
            source_epoch: 1,
            input_source: InputSource::default(),
            pointer_press_sequence: 0,
            events,
            calls,
            wake,
            signal: event_loop.get_signal(),
            handle: event_loop.handle(),
        };
        for (xkb, expected) in [
            (
                LedState {
                    caps: Some(true),
                    num: Some(false),
                    scroll: Some(false),
                },
                Led::CAPSLOCK,
            ),
            (
                LedState {
                    caps: Some(true),
                    num: Some(true),
                    scroll: Some(true),
                },
                Led::CAPSLOCK | Led::NUMLOCK | Led::SCROLLLOCK,
            ),
            (LedState::default(), Led::empty()),
        ] {
            state.command(ChannelEvent::Msg(InputCommand::Seat(
                SeatCommand::SetKeyboardLeds(xkb.into()),
            )));
            assert_eq!(state.seat.keyboard_leds, expected);
            assert!(matches!(
                received.try_recv(),
                Err(mpsc::TryRecvError::Empty)
            ));
        }
        state.command(ChannelEvent::Msg(InputCommand::Seat(
            SeatCommand::ValidatePointerPolicy(PointerPolicy::DeviceDefaults),
        )));
        assert!(matches!(
            received.try_recv(),
            Ok(InputCall::Completed(CommandOutcome::Completed(Ok(()))))
        ));
        assert!(matches!(
            received.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }

    #[test]
    fn led_notifications_report_a_disconnected_input_thread() {
        let (commands, receiver) = channel::channel();
        let sender = KeyboardLedSender { commands };
        drop(receiver);
        assert!(sender.update(LedState::default()).is_err());
    }

    #[test]
    fn a_libinput_seat_takes_in_no_virtual_device() {
        let event_loop = EventLoop::<State>::try_new().unwrap();
        let (wake, _source) = smithay::reexports::calloop::ping::make_ping().unwrap();
        let (calls, received) = mpsc::channel();
        let (events, reports) = mpsc::channel();
        let mut state = State {
            libinput: Libinput::new_from_path(NoDevices),
            pointer: Arc::new(SharedPointer::new(Vec::new())),
            activity: Arc::new(PhysicalActivity::default()),
            seat: Seat::new(Led::empty(), PointerPolicy::DeviceDefaults),
            pending_commands: Vec::new(),
            source_epoch: 1,
            input_source: InputSource::default(),
            pointer_press_sequence: 0,
            events,
            calls,
            wake,
            signal: event_loop.get_signal(),
            handle: event_loop.handle(),
        };
        let (plugged, plug_answer) = mpsc::channel();
        state.command(ChannelEvent::Msg(InputCommand::Harness(
            virtual_seat::HarnessCommand::Plug {
                id: "event-mouse".to_owned(),
                device: VirtualDevice::mouse("Virtual mouse"),
                reply: plugged,
            },
        )));
        let (read, read_answer) = mpsc::channel();
        state.command(ChannelEvent::Msg(InputCommand::Harness(
            virtual_seat::HarnessCommand::Read { reply: read },
        )));
        assert!(state.seat.devices.is_empty());
        assert!(
            plug_answer.try_recv().is_err() && read_answer.try_recv().is_err(),
            "the libinput seat answered a harness"
        );
        assert!(matches!(reports.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert!(matches!(
            received.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }

    #[test]
    fn suspending_the_actual_input_owner_retires_its_source_epoch() {
        let event_loop = EventLoop::<State>::try_new().unwrap();
        let (wake, _source) = smithay::reexports::calloop::ping::make_ping().unwrap();
        let (calls, received) = mpsc::channel();
        let (events, _events) = mpsc::channel();
        let mut state = State {
            libinput: Libinput::new_from_path(NoDevices),
            pointer: Arc::new(SharedPointer::new(Vec::new())),
            activity: Arc::new(PhysicalActivity::default()),
            seat: Seat::new(Led::empty(), PointerPolicy::DeviceDefaults),
            pending_commands: Vec::new(),
            source_epoch: 7,
            input_source: InputSource::default(),
            pointer_press_sequence: 19,
            events,
            calls,
            wake,
            signal: event_loop.get_signal(),
            handle: event_loop.handle(),
        };
        state.command(ChannelEvent::Msg(InputCommand::Suspend));
        assert!(state.seat.suspended);
        assert_eq!(state.source_epoch, 8);
        assert_eq!(state.pointer_press_sequence, 19);
        assert!(matches!(
            received.try_recv(),
            Ok(InputCall::Completed(CommandOutcome::Completed(Ok(()))))
        ));
        state.command(ChannelEvent::Msg(InputCommand::Resume));
        assert!(!state.seat.suspended);
        assert_eq!(
            state.source_epoch, 8,
            "resumed events must use the new source epoch"
        );
        assert!(matches!(
            received.try_recv(),
            Ok(InputCall::Completed(CommandOutcome::Completed(Ok(()))))
        ));
    }

    /// These are exactly the libinput branches which call `note`: client
    /// drawing and synthetic Wayland events have no value in this enum and no
    /// route to the physical activity clock.
    #[test]
    fn every_real_input_activity_advances_the_content_free_serial() {
        let activity = PhysicalActivity::default();
        assert_eq!(activity.snapshot().serial, 0);
        for (index, kind) in [
            PhysicalActivityKind::Keyboard,
            PhysicalActivityKind::PointerMotion,
            PhysicalActivityKind::PointerButton,
            PhysicalActivityKind::PointerScroll,
            PhysicalActivityKind::Touch,
            PhysicalActivityKind::Gesture,
        ]
        .into_iter()
        .enumerate()
        {
            activity.note(kind);
            assert_eq!(
                activity.snapshot().serial,
                u64::try_from(index + 1).unwrap()
            );
        }
    }

    #[test]
    fn an_activity_serial_wrap_still_differs_from_the_reading_before_it() {
        let activity = PhysicalActivity::default();
        activity
            .reading
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .serial = u64::MAX;
        activity.note(PhysicalActivityKind::Keyboard);
        assert_eq!(activity.snapshot().serial, 0);
    }
}
