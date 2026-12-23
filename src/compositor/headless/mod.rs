//! The headless session: the real broker, the real desktop generation and
//! real Wayland clients, with no hardware and no real time.
//!
//! `HeadlessSession` builds the broker's own [`Runtime`] and drives it with
//! the broker's own loop turn ([`run_loop_turn`]). What it takes away is only
//! what a test cannot own:
//!
//! - **Displays** are virtual ([`VirtualDisplay`]). They have modes, a render
//!   scale, a place in the layout and a `wl_output` global, and they go
//!   through the same layout, display-transaction and recovery code as a KMS
//!   connector. By default nothing is drawn. An explicit software renderer
//!   (`software_rendering`) composes actual production GLES pixels and completes
//!   frames only when the test asks; it still owns no scanout device.
//! - **The seat** owns no VT and no device. Input is what the test injects,
//!   as the very [`InputMessage`]s the libinput thread would have sent, drained
//!   at the same point of the loop turn.
//! - **Time** is the harness's mocked clock (`crate::clock::harness`), which
//!   the broker in this process and the fault-injection build of
//!   `seeddesk-desktop` read alike. Nothing moves until
//!   [`HeadlessSession::advance`] does; wall time starts at
//!   `2026-01-01 12:00:00 UTC`, and every watchdog is switched off.
//! - **Credentials** are checked against a passphrase the harness chose
//!   ([`CredentialCheck::Scripted`]), through the broker's own
//!   prompt-and-respond exchange.
//! - **The session's services** — logind power, application cgroups and
//!   network counters, session filesystems, sound and HID grants — are the
//!   inert ones a machine without them would give a real session, unless a
//!   test asks for power services ([`HeadlessStart::power_services`]): then
//!   logind and UPower are stand-ins on a system bus of the session's own,
//!   and the backlight is a tree in its directory (`power_services.rs`).
//!
//! The generation is the real `seeddesk-desktop` program, spoken to over the
//! real `desktop_protocol` pipe, with every home and state directory in the
//! session's temporary directory.
//!
//! A session runs only in a test sealed off from the host (the
//! `seeddesk_test_seal` dev-dependency, which every scenario enters with
//! `seeddesk_test_seal::seal_test!()`): the broker, the generation and every
//! client run in user, mount, network and PID namespaces of the test's own,
//! so nothing a session
//! does reaches the person's own running desktop — not its Task Manager, its
//! broker's service socket, its polkit agent, its buses or its sound server —
//! and nothing installed or running on the machine changes what it does.
//!
//! Clients connect to a real listening socket ([`HeadlessSession::socket`])
//! and are adopted exactly as a session's own socket adopts them. A program's
//! helper reaches the application-to-desktop service relay the same way
//! ([`HeadlessSession::desktop_service_socket`]), read on the relay's own
//! thread and handed to the generation as a live session hands it.

use super::*;
use crate::desktop_protocol::InputTime;
use crate::input_thread::{VirtualDevice, VirtualSeatReading};
use crate::widget_inspection::{
    WidgetInventoryNode, WidgetModalState, WidgetValue, WidgetWorkState,
};

pub(super) mod actual_clients;

mod activation;
mod appearance;
mod automatic_display;
mod autoscroll;
mod autostart;
pub(in crate::compositor) mod background_daemon;
mod bend_tests;
mod broker_descriptors;
mod bus_client;
mod capture;
mod capture_sampling;
mod client;
mod client_protocols;
mod clients;
mod clipboard_conversion;
mod clipboard_data_control;
mod clipboard_history;
mod clipboard_preservation;
mod color_portal;
mod composition_tests;
pub(super) mod converters;
pub(super) mod credentials;
mod daemon_frames;
mod daemon_wake_tests;
mod desktop_settings;
mod desktop_tools;
mod dictation;
mod display_configuration;
mod display_configuration_rendering;
mod display_confirmation;
mod display_recovery;
mod dmabuf;
mod dynamic_launchers;
mod executable_lease_images;
mod file_chooser;
mod fitted_pictures;
mod flooding_programs;
mod focus_retention;
mod frame_presentation;
#[cfg(feature = "harness-clock")]
mod full_media;
mod full_protocols;
pub(super) mod generations;
mod global_shortcuts;
mod gpu_primitive_tests;
mod handed_activation;
mod helpers;
mod theme_background_tests;
use helpers::{logical, point};
mod host;
mod host_card;
mod hosted_content;
mod idle_lock;
mod input_delivery;
mod input_method;
pub(super) mod input_probe;
mod input_receipts;
mod input_routing;
mod insert_text;
mod keyboard_access;
mod keyboard_capture;
mod keyboard_choice;
mod keyboard_layout_memory;
mod keyboards;
mod launch_completion;
mod launch_descriptors;
mod launch_sockets;
mod launched;
pub(super) mod launches;
mod lock_cards;
mod lock_screen;
mod login_lock;
#[cfg(feature = "harness-clock")]
mod media_services;
mod menu_search;
mod notifications;
mod onscreen_keyboard;
mod opening_interoperability;
mod output_arrangement;
mod output_color;
mod output_discovery;
mod output_enable;
mod particle_tests;
mod physical_displays;
mod pinned;
mod placed_backdrop_tests;
mod pointer;
mod pointer_across_displays;
mod pointer_assistance;
mod pointing_devices;
mod popup_grabs;
mod power;
pub(super) mod power_services;
mod presentation_tests;
mod press_trigger;
mod print_scheduler;
mod printing;
mod printing_services;
mod private_bus;
mod private_performance;
mod probe;
mod protocols;
mod region_limits;
mod registry_images;
mod reload;
mod reload_services;
mod reload_warmup;
mod remote_input;
mod removable_media;
mod removable_services;
mod retained_intents;
mod retained_scene_reset;
mod sandboxed_requests;
mod service_sockets;
mod service_subscriptions;
mod session_activation;
mod shell;
mod shell_box_tests;
mod shell_rendering_tests;
mod shutdown;
mod smithay_robustness;
mod snipping;
pub(super) mod software_rendering;
mod software_rendering_tests;
mod sound_server;
mod source_color;
mod source_protocol;
mod stalled_generation;
mod system_status;
mod theme_world;
mod themed_shell;
mod time;
mod time_region;
mod transfer_receives;
mod trash_portal;
pub(super) mod trusted_launchers;
mod user_applications;
pub(super) mod virtual_capture;
mod widget_picker;
mod window_control;
mod window_menu;
mod window_motion;
mod window_process;
mod window_recovery;
mod window_relations;
mod windows;
mod x11_clipboard;
mod x11_cursor;
mod x11_drag;
mod x11_focus;
mod x11_scaled;
mod x11_stacking;
mod x11_window_gravity;
mod x_input_method;
mod x_probe;
pub(super) mod x_server;
mod x_server_held_up;
mod xwayland;

/// Safety bound so a hung deterministic wait aborts the test instead of stalling; never decides
/// test outcomes.
pub(in crate::compositor) const HANG_GUARD: Duration = Duration::from_secs(120);

/// Caller end of a desktop service relay call (`call_desktop_service_as`); dropping hangs up to
/// withdraw the call.
pub(super) struct ServiceCall {
    caller: OwnedFd,
}

fn service_call_ends(
    body: &[u8],
    delegated_pid: Option<u32>,
    descriptor: Option<OwnedFd>,
) -> (OwnedFd, IncomingServiceCall) {
    let mut ends = [0; 2];
    // SAFETY: `ends` has room for the two descriptors socketpair writes.
    let made = unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
            0,
            ends.as_mut_ptr(),
        )
    };
    assert_eq!(
        made,
        0,
        "a service call's socket pair: {}",
        io::Error::last_os_error()
    );
    // SAFETY: socketpair returned these two new descriptors.
    let (caller, broker) =
        unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    // The broker's end, as the relay accepts one: it never blocks the
    // loop, however the caller behaves.
    // SAFETY: fcntl on a descriptor this function owns.
    unsafe {
        let flags = libc::fcntl(broker.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(broker.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    let call = IncomingServiceCall {
        connection: broker,
        peer_pid: std::process::id(),
        delegated_pid,
        delegated_process: None,
        register_principal_relay: false,
        register_launch_bus: false,
        thread_authority: false,
        active_desktop: false,
        body: body.to_vec(),
        descriptor,
    };
    (caller, call)
}

impl Drop for ServiceCall {
    fn drop(&mut self) {
        // Match the real relay client's lifetime even across a concurrent fork.
        desktop_service::shutdown_call(&self.caller);
    }
}

impl ServiceCall {
    fn answered(&self) -> bool {
        let mut watched = libc::pollfd {
            fd: self.caller.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one descriptor this call holds; a zero timeout only looks.
        unsafe { libc::poll(&raw mut watched, 1, 0) > 0 }
    }
}

/// Account-scoped service relay (`seeddesk::desktop_service::socket_path`), opened lazily on
/// `HeadlessSession::private_bus` in the seal's runtime dir for portal/bus helpers. Dropping stops
/// the thread and closes the listener so a restarted session can re-publish it.
pub(super) struct AccountRelay {
    /// Stops a reader already inside an accepted request.
    cancelled: Arc<AtomicBool>,
    /// Dropped to end the socket for every descriptor copy and stop the thread.
    stop: Option<crate::socket_end::EndOnDrop<UnixStream>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl AccountRelay {
    fn start(event_loop: &EventLoop<'static, Runtime>, uid: u32) -> Result<Self> {
        let listener =
            crate::desktop_service::bind_listener(&crate::desktop_service::socket_path(uid), uid)
                .context("publish the service relay under the account's name")?;
        let (sender, source) =
            channel::sync_channel::<IncomingServiceCall>(MAX_DESKTOP_SERVICE_REQUESTS);
        insert_desktop_service_source(event_loop, source)?;
        let (stop, stopped) = UnixStream::pair()?;
        let stop = crate::socket_end::EndOnDrop::new(stop);
        let cancelled = Arc::new(AtomicBool::new(false));
        let stopping = cancelled.clone();
        let thread = std::thread::Builder::new()
            .name("seeddesk-headless-account-relay".to_owned())
            .spawn(move || loop {
                let mut watched = [
                    libc::pollfd {
                        fd: listener.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: stopped.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                // SAFETY: two descriptors this thread holds, for the call. It
                // waits for a caller or for the session to go, and decides
                // nothing by time.
                let ready = unsafe { libc::poll(watched.as_mut_ptr(), 2, -1) };
                if ready < 0 {
                    if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return;
                }
                if watched[1].revents != 0 {
                    return;
                }
                // A call the product's reader refuses is closed, as the live
                // relay closes one.
                if watched[0].revents & libc::POLLIN != 0 {
                    if let Ok(call) =
                        crate::desktop_service::accept_call_cancellable(&listener, uid, &stopping)
                    {
                        if !queue_desktop_service_call(&sender, call) {
                            return;
                        }
                    }
                }
            })?;
        Ok(Self {
            cancelled,
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}

impl Drop for AccountRelay {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The keyboard the session's own `key`, `tap`, `chord` and `type_text` press
/// keys on, which no test plugs in: its keys arrive as a keyboard's would,
/// and nothing configures it.
const HEADLESS_KEYBOARD: &str = "headless-keyboard";

/// The VT in front of a session started with
/// [`HeadlessStart::awaiting_activation`]: another session's, as the person's
/// own graphical session is when they launch SeedDesk from its terminal.
pub(super) const AWAY_VT: i32 = 7;

pub(super) const HEADLESS_PASSPHRASE: &str = "headlesspassphrase";

#[derive(Clone, Debug)]
pub(super) struct VirtualDisplay {
    pub(super) name: &'static str,
    /// The modes it advertises, the first of them the one it starts in.
    pub(super) modes: Vec<VirtualMode>,
}

/// One mode a virtual display advertises: its size in device pixels and its
/// vertical refresh in whole hertz, from which the mode's pixel clock is
/// derived exactly as a connector's timings give it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct VirtualMode {
    pub(super) width: u16,
    pub(super) height: u16,
    pub(super) refresh_hz: u16,
}

impl VirtualDisplay {
    pub(super) fn new(name: &'static str, width: u16, height: u16) -> Self {
        Self::with_modes(name, &[(width, height, 60)])
    }

    /// A display advertising `modes`, each `(width, height, refresh_hz)`,
    /// the first of them the one it starts in.
    pub(super) fn with_modes(name: &'static str, modes: &[(u16, u16, u16)]) -> Self {
        assert!(!modes.is_empty(), "a display advertises at least one mode");
        Self {
            name,
            modes: modes
                .iter()
                .map(|(width, height, refresh_hz)| VirtualMode {
                    width: *width,
                    height: *height,
                    refresh_hz: *refresh_hz,
                })
                .collect(),
        }
    }
}

/// Initial state for a headless session (displays, durable store, home/config files, declared
/// apps), seeded before the broker or generation reads anything. With only displays set, models a
/// fresh first login.
#[derive(Clone, Debug)]
pub(super) struct HeadlessStart {
    broker_effective_uid: Option<u32>,
    displays: Vec<VirtualDisplay>,
    store: Option<Vec<u8>>,
    home: Vec<SeededFile>,
    config: Vec<SeededFile>,
    applications: Vec<launches::StandIn>,
    capture_logs: bool,
    fault: Option<String>,
    x_servers: bool,
    power_services: bool,
    display_manager: bool,
    host_keyboard: KeyboardPolicy,
    host_keyboard_root: Option<PathBuf>,
    background_work_group: Option<PathBuf>,
    passphrase: String,
    awaiting_activation: bool,
    /// The session directory's own name below the sealed `/tmp`, when the
    /// test shows it (the footage recorder); otherwise a random one.
    directory_name: Option<String>,
    /// The session account's name, when the test shows it (the footage
    /// recorder); otherwise the name of the account running the test.
    account_name: Option<String>,
    descriptor_limits: Option<DescriptorLimits>,
    record_sounds: bool,
    wall_start: Option<Duration>,
}

/// One file a session starts with, stamped as last written `age` before the
/// harness's wall clock stands at the session's start.
#[derive(Clone, Debug)]
struct SeededFile {
    path: PathBuf,
    contents: Vec<u8>,
    age: Duration,
}

impl HeadlessStart {
    pub(super) fn broker_effective_uid(mut self, uid: u32) -> Self {
        self.broker_effective_uid = Some(uid);
        self
    }
    pub(super) fn passphrase(mut self, passphrase: &str) -> Self {
        self.passphrase = passphrase.into();
        self
    }

    /// Pin the machine's keyboard configuration for this session and its reloads.
    pub(super) fn host_keyboard(mut self, layout: &str, variant: &str, options: &str) -> Self {
        self.host_keyboard.layout = layout.into();
        self.host_keyboard.variant = variant.into();
        self.host_keyboard.options = options.into();
        self
    }

    /// Discover the keyboard from a fixture host tree in the real generation.
    pub(super) fn host_keyboard_root(mut self, root: &Path) -> Self {
        self.host_keyboard_root = Some(root.to_owned());
        self
    }

    /// Validate background-work resource control against an explicit fixture
    /// cgroup directory on startup and on every Retry action.
    pub(super) fn background_work_group(mut self, group: impl Into<PathBuf>) -> Self {
        self.background_work_group = Some(group.into());
        self
    }

    pub(super) fn new(displays: &[VirtualDisplay]) -> Self {
        Self {
            broker_effective_uid: None,
            displays: displays.to_vec(),
            store: None,
            home: Vec::new(),
            config: Vec::new(),
            applications: vec![launches::StandIn::generation(launches::PICTURE_SAVER)],
            capture_logs: false,
            fault: None,
            x_servers: false,
            power_services: false,
            display_manager: false,
            passphrase: HEADLESS_PASSPHRASE.into(),
            host_keyboard_root: None,
            background_work_group: None,
            awaiting_activation: false,
            directory_name: None,
            account_name: None,
            descriptor_limits: None,
            record_sounds: false,
            wall_start: None,
            host_keyboard: KeyboardPolicy {
                layout: "de".into(),
                ..DesktopPolicy::default().keyboard
            },
        }
    }

    /// Enables sealed stand-in logind, UPower on a private system bus, and backlight tree
    /// (`power_services.rs`), polled each turn and surviving `restart` like real machine services.
    pub(super) fn power_services(mut self) -> Self {
        self.power_services = true;
        self
    }

    /// Stands in for a LightDM seat beside logind on the system bus (`power_services.rs`) so the
    /// greeter can show while login stays locked; implies `power_services`.
    pub(super) fn display_manager(mut self) -> Self {
        self.power_services = true;
        self.display_manager = true;
        self
    }

    /// Sets the session directory to `/tmp/<name>` instead of a random name; only one session at a
    /// time may use a given name.
    pub(super) fn directory_name(mut self, name: &str) -> Self {
        self.directory_name = Some(name.to_owned());
        self
    }

    /// The session account is named `name`, which the desktop shows (the
    /// Start menu names the account), instead of the account running the test.
    pub(super) fn account_name(mut self, name: &str) -> Self {
        self.account_name = Some(name.to_owned());
        self
    }

    pub(super) fn descriptor_limits(mut self, limits: DescriptorLimits) -> Self {
        self.descriptor_limits = Some(limits);
        self
    }

    /// Starts wall time at `since_epoch` after the Unix epoch instead of
    /// `crate::clock::HARNESS_WALL_START`; applies to the bar, seeded files, and every process in
    /// the session.
    pub(super) fn wall_start(mut self, since_epoch: Duration) -> Self {
        self.wall_start = Some(since_epoch);
        self
    }

    pub(super) fn awaiting_activation(mut self) -> Self {
        self.awaiting_activation = true;
        self
    }

    /// Every sound the generation asks to play, by name, theme and instant,
    /// is written down for the recorder to read
    /// ([`HeadlessSession::sounds_played`]); nothing is heard.
    pub(super) fn record_sounds(mut self) -> Self {
        self.record_sounds = true;
        self
    }

    /// Everything the broker logs, and everything each generation of the
    /// session writes to its standard error, is kept for the test to read
    /// ([`HeadlessSession::logged`], [`HeadlessSession::captured_logs`]).
    pub(super) fn capture_logs(mut self) -> Self {
        self.capture_logs = true;
        self
    }

    /// Spawns a per-launch X server (`build-xserver`, managed via `x_server.rs`) for declared apps
    /// requesting an X display; when unset, still records that one would have been used without
    /// starting it.
    pub(super) fn x_servers(mut self) -> Self {
        self.x_servers = true;
        self
    }

    /// The fault-injection broker injects `fault` (a value of the managed
    /// service's `SEEDDESK_FAULT`), in this session alone.
    pub(super) fn fault(mut self, fault: &str) -> Self {
        self.fault = Some(fault.to_owned());
        self
    }

    /// The broker's durable desktop store holds exactly `bytes` when the
    /// session starts, as a store an earlier session wrote does.
    pub(super) fn store(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.store = Some(bytes.into());
        self
    }

    pub(super) fn home_file(self, path: impl Into<PathBuf>, contents: impl Into<Vec<u8>>) -> Self {
        self.home_file_aged(path, contents, Duration::ZERO)
    }

    /// A file at `path` below the person's home, last written `age` before
    /// the session starts on the harness's wall clock.
    pub(super) fn home_file_aged(
        mut self,
        path: impl Into<PathBuf>,
        contents: impl Into<Vec<u8>>,
        age: Duration,
    ) -> Self {
        self.home
            .push(SeededFile::new(path.into(), contents.into(), age));
        self
    }

    pub(super) fn config_file(
        mut self,
        path: impl Into<PathBuf>,
        contents: impl Into<Vec<u8>>,
    ) -> Self {
        self.config.push(SeededFile::new(
            path.into(),
            contents.into(),
            Duration::ZERO,
        ));
        self
    }

    /// Registers a declared application (`launches::StandIn`) so launches of it are recorded as
    /// `HeadlessLaunch` without spawning it; launches of undeclared apps are recorded as refused.
    pub(super) fn application(mut self, application: launches::StandIn) -> Self {
        self.applications.push(application);
        self
    }
}

impl SeededFile {
    fn new(path: PathBuf, contents: Vec<u8>, age: Duration) -> Self {
        assert!(
            path.is_relative()
                && path
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_))),
            "a seeded file names a plain path below its directory: {}",
            path.display()
        );
        Self {
            path,
            contents,
            age,
        }
    }

    /// Writes the file below `directory`, stamped on the harness's wall
    /// clock: the kernel stamps a file with the machine's own time, which no
    /// test owns, so a file whose age the product decides on is stamped here.
    fn write(&self, directory: &Path) -> Result<()> {
        let path = directory.join(&self.path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        seeddesk_atomic_file::write(&path, &self.contents)
            .with_context(|| format!("seed {}", path.display()))?;
        let written = crate::clock::wall()
            .checked_sub(self.age)
            .context("a seeded file older than the epoch")?;
        File::options()
            .write(true)
            .open(&path)?
            .set_modified(written)
            .with_context(|| format!("stamp {}", path.display()))?;
        Ok(())
    }
}

/// The evdev codes a test types with.
pub(super) mod keys {
    pub(in crate::compositor) const ESCAPE: u32 = 1;
    pub(in crate::compositor) const A: u32 = 30;
    pub(in crate::compositor) const LEFT_CTRL: u32 = 29;
    pub(in crate::compositor) const LEFT_SHIFT: u32 = 42;
    pub(in crate::compositor) const Q: u32 = 16;
    pub(in crate::compositor) const X: u32 = 45;
    pub(in crate::compositor) const V: u32 = 47;
    pub(in crate::compositor) const ALT: u32 = 56;
    pub(in crate::compositor) const F4: u32 = 62;
    pub(in crate::compositor) const TAB: u32 = 15;
    pub(in crate::compositor) const ENTER: u32 = 28;
    pub(in crate::compositor) const LEFT_META: u32 = 125;
    pub(in crate::compositor) const L: u32 = 38;
    pub(in crate::compositor) const W: u32 = 17;
    pub(in crate::compositor) const F1: u32 = 59;
    pub(in crate::compositor) const F2: u32 = 60;
    pub(in crate::compositor) const UP: u32 = 103;
    pub(in crate::compositor) const LEFT: u32 = 105;
    pub(in crate::compositor) const RIGHT: u32 = 106;
    pub(in crate::compositor) const DOWN: u32 = 108;
}

pub(super) struct HeadlessSession {
    // Dropped in this order: the broker and its generation first, then the
    // observer watching the display, and the loop that owns the display last.
    pub(super) runtime: Runtime,
    _display_observer: WaylandDisplayObserver,
    event_loop: EventLoop<'static, Runtime>,
    clock: &'static crate::clock::harness::HarnessClock,
    /// When the bar clock is next due its tick, as the wall-clock tick source
    /// of a live session schedules it, once a test has asked for the ticks.
    pub(super) next_wall_tick: Option<std::time::SystemTime>,
    input: mpsc::Sender<InputMessage>,
    /// The virtual input devices plugged into the machine, by the name each
    /// is connected as. They stay plugged in across a restart, and the next
    /// broker's seat finds them there as libinput finds a machine's devices.
    plugged: Vec<(String, VirtualDevice)>,
    socket: PathBuf,
    desktop_service: PathBuf,
    account_relay: Option<AccountRelay>,
    input_micros: u64,
    press_sequence: u64,
    /// The serial of the last event the pointer reported as a live input
    /// thread reports a mouse's, once [`HeadlessSession::observe_the_pointer`]
    /// asked for it.
    observed_pointer: Option<u64>,
    /// What the session was started from, which a restart starts from again:
    /// the same displays and the same declared applications.
    start: HeadlessStart,
    /// How many times this session's broker has been started, so each
    /// incarnation listens on sockets of its own.
    incarnation: u32,
    /// Whether the test expects the generation to fail, so a turn that finds
    /// it failed is not the end of the test.
    generation_failures_expected: bool,
    /// Whether loop turns leave due capture frames alone, so a test can hand
    /// the broker a request at a later instant of the clock and have it
    /// answered before another capture frame is composed.
    capture_clock_held: bool,
    /// The launch completions the test registered itself
    /// ([`HeadlessSession::hold_launch_completion`]) and answers by name:
    /// every other one is a worker's, which `settle` waits for.
    held_launch_completions: Vec<RegistrationToken>,
    /// The machine's power services, when the test asked for them. Dropped
    /// after the broker, as a machine's outlive it.
    power_services: Option<power_services::PowerServices>,
    directory: tempfile::TempDir,
}

impl HeadlessSession {
    /// Starts a session on `displays` with the generation `seeddesk-desktop`
    /// this checkout's fault-injection build produced.
    #[track_caller]
    pub(super) fn start(displays: &[VirtualDisplay]) -> Self {
        Self::start_with(HeadlessStart::new(displays))
    }

    #[track_caller]
    pub(super) fn start_with(start: HeadlessStart) -> Self {
        Self::try_start(start).unwrap_or_else(|error| panic!("{error:#}"))
    }

    fn try_start(start: HeadlessStart) -> Result<Self> {
        seeddesk_test_seal::assert_sealed("a headless session");
        assert!(!start.displays.is_empty(), "a session needs a display");
        let directory = match &start.directory_name {
            Some(name) => tempfile::Builder::new()
                .prefix(name)
                .rand_bytes(0)
                .tempdir_in("/tmp"),
            None => tempfile::Builder::new()
                .prefix("seeddesk-headless-")
                .tempdir_in("/tmp"),
        }
        .context("create the headless session's directory")?;
        let root = directory.path().to_path_buf();
        for leaf in [
            "home",
            "config",
            "state",
            "data",
            "cache",
            "runtime",
            "active",
            "initial",
            "snapshots",
        ] {
            fs::create_dir(root.join(leaf))?;
        }
        fs::set_permissions(root.join("runtime"), fs::Permissions::from_mode(0o700))?;

        // Process-wide OnceLock so dropping one session does not unlink the clock before a later
        // generation reads it.
        static CLOCK_DIRECTORY: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
        let clock_directory = CLOCK_DIRECTORY.get_or_init(|| {
            tempfile::Builder::new()
                .prefix("seeddesk-headless-clock-")
                .tempdir_in("/tmp")
                .expect("create the sealed test's clock directory")
        });
        // Install before the broker's first reading and the generation's
        // first request, so seeded session state is stamped on this clock.
        let clock = crate::clock::harness::HarnessClock::install(clock_directory.path());
        if let Some(since_epoch) = start.wall_start {
            clock.set_wall_start(since_epoch);
        }
        if start.capture_logs {
            generations::capture_broker_log();
        }
        if let Some(store) = &start.store {
            seeddesk_atomic_file::write(root.join("desktop.json"), store)
                .context("seed the desktop store")?;
        }
        for file in &start.home {
            file.write(&root.join("home"))?;
        }
        for file in &start.config {
            file.write(&root.join("config"))?;
        }
        let power_services = start
            .power_services
            .then(|| power_services::PowerServices::start(&root, start.display_manager))
            .transpose()?;
        Self::build(directory, clock, start, 1, Vec::new(), power_services)
    }

    /// Stops the broker and generation, disconnecting all clients, and restarts both over the same
    /// displays, data directory, and process-wide harness clock (preserving durable store, home,
    /// and generation state; unlike `start_with`, which gets a fresh data dir).
    pub(super) fn restart(self) -> Self {
        let Self {
            runtime,
            _display_observer,
            event_loop,
            clock,
            start,
            incarnation,
            directory,
            plugged,
            account_relay,
            power_services,
            ..
        } = self;
        // The next incarnation publishes the relay under the account's name
        // again, which this one must have let go of first.
        drop(account_relay);
        drop(runtime);
        drop(_display_observer);
        drop(event_loop);
        Self::build(
            directory,
            clock,
            start,
            incarnation + 1,
            plugged,
            power_services,
        )
        .unwrap_or_else(|error| panic!("restart the headless session: {error:#}"))
    }

    fn build(
        directory: tempfile::TempDir,
        clock: &'static crate::clock::harness::HarnessClock,
        start: HeadlessStart,
        incarnation: u32,
        plugged: Vec<(String, VirtualDevice)>,
        power_services: Option<power_services::PowerServices>,
    ) -> Result<Self> {
        let root = directory.path().to_path_buf();
        let clock_path = clock.path().to_path_buf();
        let displays = &start.displays;

        let mut event_loop: EventLoop<'static, Runtime> = EventLoop::try_new()?;
        let display: Display<WaylandState> = Display::new()?;
        let display_handle = display.handle();
        let display_observer = WaylandDisplayObserver::install(&display_handle)?;
        let clients = display_observer.clients();

        let x_server = start
            .x_servers
            .then(x_server::pinned_x_server)
            .transpose()?;
        seeddesk_atomic_file::write(
            root.join("host-keyboard.json"),
            match &start.host_keyboard_root {
                Some(host) => serde_json::to_vec(&serde_json::json!({"root": host}))?,
                None => serde_json::to_vec(&start.host_keyboard)?,
            },
        )?;
        let mut harness = generations::SessionHarness::new(
            &root,
            &clock_path,
            start.capture_logs,
            start.fault.clone(),
            x_server,
            start.record_sounds,
            power_services
                .as_ref()
                .map(power_services::PowerServices::paths),
        );
        harness.broker_credentials = start
            .broker_effective_uid
            .map(crate::broker_credentials::BrokerCredentials::from_effective_uid);
        let power = PowerRuntime::headless(&harness);
        let session = headless_application_session(&root, harness, start.account_name.as_deref())?;
        let application_host = ApplicationHost {
            active_directory: root.join("active"),
            initial_directory: root.join("initial"),
            project_root: root.clone(),
        };
        // What `run` does before any application can ask for an X display,
        // with the same launcher and the same refusal, when the scenario asks
        // for X servers at all.
        let (xwayland_refusal, machine_x11_directory) = if start.x_servers {
            x_server::prepare(&session, &application_host)?
        } else {
            (
                Some(
                    "a headless session runs no X server unless its test asks for them".to_owned(),
                ),
                None,
            )
        };
        let generation = generation_executable()?;
        let desktop = DesktopWorker::start_headless(&generation, &session)
            .with_context(|| format!("start the desktop generation {}", generation.display()))?;

        // Catalogues and registers declared apps as stand-ins matching production lookup (repo apps
        // from catalog, others from generation registry); none are actually spawned.
        let (generation_repository_catalog, applications) =
            launches::stand_ins(&start.applications, &desktop.manifest, &root)?;
        // The stand-ins' registry is a directory of its own, which a reload
        // retires as it retires any registry it replaces.
        let mut application_registry = ApplicationRegistry {
            applications,
            directory: root.join("stand-ins"),
            user_layer: RegistryUserLayer::default(),
        };
        let store_path = root.join("desktop.json");
        // The user application layer an earlier session kept, laid over the
        // stand-ins exactly as a live broker lays it over its first registry.
        let mut user_applications =
            UserApplicationLayer::open(user_application_store_beside(&store_path));
        let repository_listing = RepositoryListingState::watching(&session.home);
        user_applications.listing = RepositoryListing::read(&session.home);
        let repository_catalog = lay_kept_user_applications(
            &mut application_registry,
            &mut user_applications,
            &generation_repository_catalog,
            &desktop.manifest,
            &session,
        );
        let load = read_desktop_store(&store_path);
        let desktop_store = DesktopStore::from_load(store_path, load);
        let (clipboard_capture_sender, clipboard_capture_source) = channel::channel();
        let mut wayland = WaylandState::new(
            display_handle.clone(),
            Arc::clone(&clients),
            event_loop.handle(),
            desktop,
            clipboard_capture_sender,
        )?;
        if let Some(limits) = start.descriptor_limits {
            wayland.descriptor_accounts.set_limits(limits);
        }
        wayland.clipboard_spool_directory = desktop_store
            .path
            .parent()
            .expect("settings directory")
            .join("clipboard-spool");
        let (clipboard_history_sender, clipboard_history_source) = channel::channel();
        // The history's disk bounds come from a fixed, roomy filesystem, so
        // what a session keeps never depends on the disk the test runs on.
        wayland.clipboard_history = ClipboardHistory::open_measured(
            desktop_store
                .path
                .parent()
                .expect("settings directory")
                .join("clipboard-history"),
            clipboard_history_sender,
            Arc::new(|_: &std::fs::File| {
                Ok(HistoryFilesystem {
                    size: 1 << 40,
                    available: 1 << 40,
                })
            }),
        );
        let (background_work_retry_sender, background_work_retry_source) = channel::channel();
        let background_work = if let Some(group) = start.background_work_group.clone() {
            let initial = adopt_background_work_control_group_with(
                &group,
                |_| {},
                validate_background_work_fixture_group,
            );
            BackgroundWorkController::new(
                initial,
                root.join("runtime"),
                background_work_retry_sender,
            )
            .with_group_override(group)
        } else {
            BackgroundWorkController::headless_available(
                root.join("runtime"),
                background_work_retry_sender,
            )
        };
        wayland.desktop_repository_catalog_id = repository_catalog_identity(&repository_catalog);
        wayland.desktop_background_work_unavailable = background_work.unavailable();
        wayland
            .desktop_persistent_state
            .clone_from(&desktop_store.contents.generation);
        let (input, injected) = InputThread::headless(
            wayland.keyboard.led_state(),
            wayland.desktop.manifest.policy.pointer,
            &plugged,
        );
        wayland.keyboard_led_sender = Some(input.keyboard_led_sender());
        let pointer = Arc::clone(&wayland.physical_pointer);

        let (generation_snapshot_sender, generation_snapshot_source) = channel::channel();
        let (authentication_sender, authentication_source) = channel::channel();
        let (capture_completion_sender, capture_completion_source) = channel::channel();
        let (background_job_completion_sender, _) = channel::channel();
        let (clipboard_conversion_sender, clipboard_conversion_source) = channel::channel();
        let (capture_encode_sender, capture_encode_source) = channel::channel();
        let (capture_started_sender, capture_started_source) = channel::channel();
        let (image_completion_sender, image_completion_source) = channel::channel();
        let (clipboard_read_sender, clipboard_read_source) = channel::channel();
        let open = |path: &Path| -> Result<OwnedFd> {
            Ok(OwnedFd::from(
                OpenOptions::new().read(true).open(path).with_context(|| {
                    format!("hold {} open for the headless session", path.display())
                })?,
            ))
        };
        let performance = performance::SnapshotWorker::create(&root.join("performance"))?;
        let desktop_service_limits = DesktopServiceLimits::load(&session.home)?;
        let mut runtime = Runtime {
            gpu_policy: hardware_gpu::GpuPolicy::default(),
            render_mode: hardware_render_mode::RenderModeState::default(),
            loop_handle: event_loop.handle(),
            wayland,
            session: SeatSession::Headless(HeadlessSeat),
            input,
            device_paths: HashMap::new(),
            devices: HashMap::new(),
            effects_disabled: false,
            virtual_world: None,
            background_steps_armed: false,
            cursor_sleep_armed: false,
            cursor_companion_steps_armed: false,
            virtual_outputs: BTreeMap::new(),
            software_rendering: None,
            held_desktop: None,
            retired_held_desktop: None,
            next_held_desktop_revision: 1,
            realtime_rest: Default::default(),
            hid_access: HidDeviceAccess::default(),
            model: CompositorModel::sharing(pointer),
            pressed_keys: HashMap::new(),
            input_routing: InputRouting::default(),
            headless_input_events: None,
            tablets: wayland_tablet::Tablets::default(),
            synthetic_input: VecDeque::new(),
            keypad_press_sequence: u64::MAX,
            keypad_buttons: Vec::new(),
            xwayland_refusal,
            x_server_waits: None,
            x_acceleration_notice_given: false,
            application_session: session,
            login_session: None,
            application_session_control_notify: PathBuf::new(),
            last_application_session_control_scan: crate::clock::behaviour(),
            // Opened with the session-control endpoint, the first time a
            // test asks for a program's private bus (`private_bus.rs`).
            application_idle_inhibitor_socket: PathBuf::new(),
            application_idle_inhibitor_connections: BTreeMap::new(),
            application_children: Vec::new(),
            application_network: ApplicationNetworkAccounting::unavailable(&root.join("runtime")),
            process_io: ProcessIoAccounting::unavailable(&root.join("runtime")),
            background_work,
            process_priority: None,
            application_crash_recorder: None,
            desktop_service_requests: Vec::new(),
            desktop_service_limits,
            transfer_mediations: transfer_mediation::TransferMediationRuntime::default(),
            input_streams: BTreeMap::new(),
            startup_service_calls: Vec::new(),
            service_principal_relays: service_principals::ServicePrincipalRelays::default(),
            thread_authorities: thread_authority::ThreadAuthorities::default(),
            next_desktop_service_request: 1,
            service_sockets: ServiceSockets::new(),
            capture_streams: Vec::new(),
            pending_capture_starts: BTreeMap::new(),
            image_captures: BTreeMap::new(),
            capture_encoder: CaptureEncoder::new(capture_encode_sender),
            capture_completion_sender,
            cooperation_host: None,
            background_jobs: Vec::new(),
            background_job_completion_sender,
            clipboard_conversions: Vec::new(),
            clipboard_conversion_sender,
            background_halves: BTreeMap::new(),
            pending_launch_registry_directories: Vec::new(),
            pending_launch_completions: Vec::new(),
            registry_image_lifecycle: RegistryImageLifecycle::default(),
            open_path_link_questions: OpenPathLinkQuestions::default(),
            harness_open_path_places: None,
            capture_started_sender,
            image_completion_sender,
            application_runtime_root: root.join("runtime"),
            session_filesystems: crate::session_filesystems::SessionFilesystems::unavailable(),
            wayland_accepting: WaylandAccepting::new(),
            machine_root: open(Path::new("/"))?,
            machine_x11_directory,
            broker_mount_namespace: open(Path::new("/proc/thread-self/ns/mnt"))?,
            next_application_runtime: 1,
            retired_application_directories: Vec::new(),
            application_host,
            application_registry,
            launch_stub: Some(launches::LaunchStub::new(&start.applications)),
            executable_leases: ExecutableLeasePool::new(&root.join("active"))?,
            executable_snapshot_changed: false,
            repository_catalog,
            generation_repository_catalog,
            user_applications,
            repository_listing,
            repository_preview_suppression: BTreeMap::new(),
            generation_catalog: GenerationCatalog {
                directory: File::open(&root)?,
                canonical_ref: root.join("canonical"),
                control_socket: root.join("control"),
                snapshot_directory: root.join("snapshots"),
            },
            desktop_store,
            display_trial: None,
            display_save: None,
            disabled_outputs: BTreeMap::new(),
            refused_virtual_enables: BTreeSet::new(),
            next_display_trial: 1,
            active_generation: ActiveGenerationIdentity {
                candidate_id: "headless".to_owned(),
                build_id: String::new(),
                activation_token: Uuid::new_v4().to_string(),
                renderer_executable: root.join(RENDERER_BUNDLE_ENTRY),
            },
            active_bundled_replacement: None,
            active_generation_snapshot: None,
            generation_snapshot_sender,
            application_registry_preparing: None,
            application_registry_prepared: None,
            application_registry_commit_held: false,
            power,
            authentication: SessionAuthentication::new(
                authentication_sender,
                CredentialCheck::Scripted {
                    passphrase: start.passphrase.clone(),
                    password: credentials::ScriptedPassword::default(),
                    devices: credentials::ScriptedDevices::default(),
                },
            ),
            clipboard_read_sender,
            reload_preparing: None,
            candidate_warmup_hold: None,
            reload_pending: None,
            desktop_recovery: None,
            desktop_recovery_state: DesktopRecoveryState::default(),
            pending_ui_inventory: None,
            next_ui_inventory_request: 1,
            running: Arc::new(AtomicBool::new(true)),
            logout_requested: false,
            recovery_lock: Arc::new(AccountRecoveryLock::new()),
            render_submission: RenderSubmissionState::new(true),
            input_suspended: start.awaiting_activation,
            seat_lost_at: None,
            desktop_motion_owed: false,
            input_consumption: InputConsumption::default(),
            input_generation: crate::desktop_observation::ObservedInputGeneration::NotRequired,
            ready_sent: false,
            desktop_restored: false,
            started: crate::clock::measurement(),
            frame_sample: crate::clock::measurement(),
            desktop_wake: None,
            desktop_wake_clock: None,
            desktop_work: DesktopWorkQueue::default(),
            retained_desktop_intents: super::retained_intents::RetainedDesktopIntents::default(),
            redeemed_desktop_intent: false,
            run_id: Uuid::new_v4().to_string(),
            performance,
        };
        for (index, display) in displays.iter().enumerate() {
            runtime.connect_virtual_output(u32::try_from(index)?, display)?;
        }

        event_loop
            .handle()
            .insert_source(authentication_source, |event, _, runtime| {
                if let ChannelEvent::Msg(finished) = event {
                    runtime.finish_session_authentication(finished);
                }
            })
            .map_err(|error| anyhow!("insert the credential check channel: {error}"))?;
        event_loop
            .handle()
            .insert_source(background_work_retry_source, |event, _, runtime| {
                if let ChannelEvent::Msg(state) = event {
                    runtime.finish_background_work_retry(state);
                }
            })
            .map_err(|error| anyhow!("insert the background-work retry channel: {error}"))?;
        event_loop
            .handle()
            .insert_source(clipboard_read_source, |event, _, runtime| {
                if let ChannelEvent::Msg(finished) = event {
                    runtime.finish_clipboard_read(finished);
                }
            })
            .map_err(|error| anyhow!("insert the clipboard read channel: {error}"))?;
        event_loop
            .handle()
            .insert_source(clipboard_capture_source, |event, _, runtime| {
                if let ChannelEvent::Msg(finished) = event {
                    runtime.finish_clipboard_capture(finished);
                }
            })
            .map_err(|error| anyhow!("insert the clipboard preservation channel: {error}"))?;
        insert_repository_listing_source(&event_loop.handle(), &mut runtime.repository_listing);
        event_loop
            .handle()
            .insert_source(clipboard_history_source, |event, _, runtime| {
                if let ChannelEvent::Msg(outcome) = event {
                    runtime.finish_clipboard_history_work(outcome);
                }
            })
            .map_err(|error| anyhow!("insert the clipboard history channel: {error}"))?;
        event_loop
            .handle()
            .insert_source(capture_completion_source, |event, _, runtime| {
                if let ChannelEvent::Msg(finished) = event {
                    runtime.finish_desktop_capture(finished);
                }
            })
            .map_err(|error| anyhow!("insert capture completion channel: {error}"))?;
        event_loop
            .handle()
            .insert_source(capture_started_source, |event, _, runtime| {
                if let ChannelEvent::Msg(capture) = event {
                    runtime.dispatch_desktop_event(DesktopEvent::DesktopCaptureStarted { capture });
                }
            })
            .map_err(|error| anyhow!("insert capture-start channel: {error}"))?;
        event_loop
            .handle()
            .insert_source(capture_encode_source, |event, _, runtime| {
                if let ChannelEvent::Msg(finished) = event {
                    runtime.finish_capture_encoding(finished);
                }
            })
            .map_err(|error| anyhow!("insert capture encoding completion: {error}"))?;
        event_loop
            .handle()
            .insert_source(image_completion_source, |event, _, runtime| {
                if let ChannelEvent::Msg(finished) = event {
                    runtime.finish_image_capture(finished);
                }
            })
            .map_err(|error| anyhow!("insert image-capture completion channel: {error}"))?;
        event_loop
            .handle()
            .insert_source(clipboard_conversion_source, |event, _, runtime| {
                if let ChannelEvent::Msg(finished) = event {
                    runtime.finish_clipboard_conversion(finished);
                }
            })
            .map_err(|error| anyhow!("insert the clipboard conversion channel: {error}"))?;
        // A reload's candidate is copied, identified and compared on a
        // thread of its own, and handed back here as a live session's is.
        event_loop
            .handle()
            .insert_source(generation_snapshot_source, |event, _, runtime| {
                if let ChannelEvent::Msg(finished) = event {
                    runtime.finish_generation_snapshot(finished);
                }
            })
            .map_err(|error| anyhow!("insert the generation snapshot channel: {error}"))?;
        // Unique per incarnation because an ended incarnation's relay thread still holds its
        // listener.
        let desktop_service = root.join(format!("runtime/desktop-service-{incarnation}"));
        insert_desktop_service_source(
            &event_loop,
            start_desktop_service_relay(&desktop_service, runtime.application_session.uid)?,
        )?;
        insert_wayland_display_source(&mut event_loop, display)?;
        let socket = root.join(format!("runtime/wayland-{incarnation}"));
        let listener = UnixListener::bind(&socket)?;
        listener.set_nonblocking(true)?;
        insert_wayland_listener(&event_loop.handle(), listener, WaylandSocketOrigin::Account)
            .context("insert the headless Wayland listener")?;

        // Mirrors `start_initial_session` after KMS connector scan, omitting sound/HID grants
        // absent on a headless seat; when `awaiting_activation` is set, defers handing off to the
        // generation until VT activation.
        runtime.restore_stored_output_enablement()?;
        runtime.rebuild_output_layout()?;
        if start.awaiting_activation {
            runtime
                .application_session
                .harness
                .as_deref()
                .expect("a headless session carries its harness")
                .switch_to(AWAY_VT);
        } else {
            runtime.model.activate();
            runtime.redraw_all();
            runtime.synchronize_active_desktop()?;
        }

        let mut session = Self {
            runtime,
            _display_observer: display_observer,
            event_loop,
            clock,
            next_wall_tick: None,
            input: injected,
            plugged,
            socket,
            desktop_service,
            account_relay: None,
            // Input a restarted session is handed goes on from where the clock
            // stands, as a device's timestamps do across a session restart.
            input_micros: u64::try_from(clock.elapsed().as_micros()).unwrap_or(u64::MAX),
            press_sequence: 0,
            observed_pointer: None,
            start,
            incarnation,
            generation_failures_expected: false,
            capture_clock_held: false,
            held_launch_completions: Vec::new(),
            power_services,
            directory,
        };
        session.settle();
        Ok(session)
    }

    /// The session's own directory: `home`, `config`, `state`, `data` and
    /// `cache` below it are the person's directories the generation is told.
    pub(super) fn directory(&self) -> &Path {
        self.directory.path()
    }

    /// Where a session started with [`HeadlessStart::record_sounds`] finds
    /// each sound its generation asked to play, a JSON line each; a session
    /// that played none has no such file.
    pub(super) fn sounds_played(&self) -> PathBuf {
        self.directory.path().join(generations::SOUNDS_PLAYED)
    }

    pub(super) fn launches(&self) -> &[launches::HeadlessLaunch] {
        &self
            .runtime
            .launch_stub
            .as_ref()
            .expect("a headless session records its launches")
            .launches
    }

    /// Registers a test-controlled launch completion excluded from `settle` waits; every other
    /// completion is treated as a broker worker that `settle` blocks on until answered.
    pub(super) fn hold_launch_completion<T: Send + 'static>(
        &mut self,
        registry: impl IntoIterator<Item = PathBuf>,
        complete: impl FnOnce(&mut Runtime, T) + 'static,
    ) -> Result<(channel::Sender<(BrokerLaunchSlot, T)>, RegistrationToken)> {
        let (sender, token) = self
            .runtime
            .register_launch_completion(registry, complete)?;
        self.held_launch_completions.push(token);
        Ok((sender, token))
    }

    /// True while a non-held launch/reconciliation/helper worker or the automatic capture encoder
    /// has an in-flight off-thread reply owed to the event loop.
    fn worker_answers_owed(&self) -> bool {
        let encoding =
            self.runtime.capture_encoder.occupied() && !self.runtime.capture_encoder.manual;
        encoding
            || self
                .runtime
                .pending_launch_completions
                .iter()
                .any(|token| !self.held_launch_completions.contains(token))
    }

    pub(super) fn broker_running(&self) -> bool {
        self.runtime.running.load(Ordering::SeqCst)
    }

    /// Drains loop turns—waiting via event-loop sleep, never guessed delays—until input, due
    /// wakeups, non-held workers, the capture encoder, and the input thread are all answered and a
    /// full turn makes no further state change.
    #[track_caller]
    pub(super) fn settle(&mut self) {
        let mut revision = None;
        for _ in 0..64 {
            self.turn(Some(Duration::ZERO));
            self.present();
            self.await_desktop_answers();
            self.held_launch_completions
                .retain(|token| self.runtime.pending_launch_completions.contains(token));
            if self.worker_answers_owed() {
                let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
                while self.worker_answers_owed() {
                    // Answers a test holds back are let go here, each
                    // turn, so one registered while waiting is too.
                    self.release_launch_answers();
                    assert!(
                        !seeddesk_test_seal::hang_guard::passed(guard),
                        "the headless session hung waiting for the broker's own workers to answer\n{}",
                        crate::clock::harness::watchdog_report()
                    );
                    self.turn(Some(Duration::from_millis(50)));
                }
            }
            // Sync with the headless input thread so async replies from this turn cannot leak past
            // settle.
            let (input_commands, released_input) =
                self.runtime.input.sync_headless_answers().unwrap_or((0, 0));
            let now = (
                self.runtime.wayland.state_revision,
                self.runtime.wayland.desktop_scene_revision,
                input_commands,
            );
            if released_input == 0 && revision == Some(now) {
                return;
            }
            revision = Some(now);
        }
        panic!("the headless session never settled: it changed on 64 turns in a row");
    }

    /// Waits via response-pipe wakeups (no guessed delays) until the generation finishes answering
    /// everything the broker sent; the broker itself never blocks on generation replies.
    pub(super) fn await_desktop_answers(&mut self) {
        if self.runtime.desktop_work_idle() {
            return;
        }
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        while !self.runtime.desktop_work_idle() {
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the headless session hung waiting for the desktop generation to answer\n{}",
                crate::clock::harness::watchdog_report()
            );
            self.turn(Some(Duration::from_millis(50)));
        }
    }

    /// Queries the standing generation's private state via the same export path a reload uses;
    /// panics if the generation cannot answer.
    pub(super) fn generation_state(&mut self) -> serde_json::Value {
        self.runtime
            .standing_generation_state()
            .expect("the standing generation refused to hand over its private state")
    }

    /// What the desktop's standing picker was asked to choose, as the
    /// generation records it (`widget`, `window_process`, `window_control`),
    /// once the request that opened it has reached the generation.
    pub(super) fn standing_picker_purpose(&mut self) -> String {
        self.wait_for("the desktop's picker to stand", |session| {
            !session.generation_state()["widget_picker"].is_null()
        });
        self.generation_state()["widget_picker"]["purpose"]
            .as_str()
            .expect("a standing picker names its purpose")
            .to_owned()
    }

    #[track_caller]
    pub(super) fn wait_for(&mut self, what: &str, done: impl FnMut(&mut Self) -> bool) {
        self.wait_for_within(what, HANG_GUARD, done);
    }

    /// Like `wait_for` with a custom `guard` instead of `HANG_GUARD`, for waits whose real time
    /// grows with client work (e.g. footage recorder rendering heavy frames) while the mocked clock
    /// stands still.
    #[track_caller]
    pub(super) fn wait_for_within(
        &mut self,
        what: &str,
        guard: Duration,
        mut done: impl FnMut(&mut Self) -> bool,
    ) {
        let guard = seeddesk_test_seal::hang_guard::deadline(guard);
        loop {
            self.settle();
            if done(self) {
                return;
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the headless session hung waiting for {what}\n{}",
                crate::clock::harness::watchdog_report()
            );
            self.turn(Some(Duration::from_millis(10)));
        }
    }

    /// Presents virtual frames immediately (no scanout/page-flip) and dispatches coalesced pointer
    /// motion without re-triggering `settle`. Smithay throttles frame callbacks to once per clock
    /// instant, so waiting for a client's next frame requires `advance_a_frame`.
    fn present(&mut self) {
        if self.runtime.software_rendering.is_none() {
            self.runtime.present_virtual_frame_callbacks();
        }
        self.runtime.flush_pending_desktop_motion();
    }

    fn turn(&mut self, timeout: Option<Duration>) {
        if !self.capture_clock_held {
            self.advance_capture_clock();
        }
        self.withhold_launch_answers();
        run_loop_turn(&mut self.event_loop, &mut self.runtime, timeout)
            .expect("run one headless broker loop turn");
        // A live loop takes the power monitor's news on a timer of its own
        // every tenth of a second; a session with power services takes it
        // after every turn instead, so nothing waits on real time for it.
        if self.power_services.is_some() {
            self.runtime.poll_power();
        }
        if let Some(error) = &self.runtime.wayland.desktop_error {
            assert!(
                self.generation_failures_expected,
                "the desktop generation failed: {error}"
            );
        }
    }

    /// From now on a generation that fails is something the test brings
    /// about and reads ([`HeadlessSession::generation_failure`]), rather than
    /// the end of the test.
    pub(super) fn expect_generation_failures(&mut self) {
        self.generation_failures_expected = true;
    }

    pub(super) fn generation_failure(&self) -> Option<&str> {
        self.runtime.wayland.desktop_error.as_deref()
    }

    /// Moves the shared clock forward by `by`, then lets the session answer
    /// whatever came due: the wake-ups the desktop asked for and, when a wall
    /// second has passed, the bar clock's tick.
    pub(super) fn advance(&mut self, by: Duration) {
        self.clock.advance(by);
        self.input_micros = self
            .input_micros
            .max(u64::try_from(self.clock.elapsed().as_micros()).unwrap_or(u64::MAX));
        self.settle();
        self.tick_wall_clock();
    }

    /// Fires at most one wall-clock tick for the current reading even after a multi-second jump
    /// (matching a late live timer), then schedules the next whole second.
    pub(super) fn tick_wall_clock(&mut self) {
        let now = crate::clock::wall();
        if self.next_wall_tick.is_none_or(|due| now < due) {
            return;
        }
        self.next_wall_tick = Some(next_wall_second(now));
        // The live tick reports the clock and then the frame statistics of
        // the interval that ends with it; the generation composes its scene
        // for both on the second.
        self.runtime.dispatch_wall_clock_tick(now);
        self.runtime.dispatch_frame_statistics_tick();
        self.settle();
    }

    /// Enables per-second wall-clock ticks on `advance` as in a live session; off by default
    /// because each tick redraws the bar and breaks whole-scene comparisons across time.
    pub(super) fn run_the_bar_clock(&mut self) {
        self.next_wall_tick = Some(next_wall_second(crate::clock::wall()));
    }

    /// The harness's hand on the session clock, for a test that opts a
    /// watchdog into mocked time or its measurements into real time.
    pub(super) fn clock(&self) -> &'static crate::clock::harness::HarnessClock {
        self.clock
    }

    /// Application-to-desktop service relay socket (portals, file choosers, settings), matching
    /// `seeddesk::desktop_service::socket_path` in a live session.
    pub(super) fn desktop_service_socket(&self) -> &Path {
        &self.desktop_service
    }

    pub(super) fn generation_process_id(&self) -> libc::pid_t {
        self.runtime
            .wayland
            .desktop
            .process_id()
            .expect("a headless session runs its generation as a process")
    }

    /// Advances the clock by `by`, stopping to fire each requested wake-up at its exact due
    /// instant. Unlike `advance` (one jump, starved-machine behavior), this lets generation
    /// wake-countdown deadlines progress step by step.
    pub(super) fn advance_through_wakes(&mut self, by: Duration) {
        let target = self.clock.elapsed() + by;
        loop {
            let elapsed = self.clock.elapsed();
            let next = self.runtime.desktop_wake.as_ref().map(|wake| {
                wake.deadline
                    .saturating_duration_since(crate::clock::behaviour())
            });
            match next {
                Some(until) if !until.is_zero() && elapsed + until < target => self.advance(until),
                _ => {
                    self.advance(target - elapsed);
                    return;
                }
            }
        }
    }

    pub(super) fn advance_a_frame(&mut self) {
        let refresh_mhz = self
            .displays()
            .first()
            .map(|display| display.mode.refresh_mhz)
            .expect("a session has a display");
        let refresh_mhz = u64::try_from(refresh_mhz).expect("a display refreshes");
        self.advance(Duration::from_nanos(1_000_000_000_000 / refresh_mhz));
    }

    /// Moves the clock in steps no longer than `step`, the way a live session
    /// is woken about every wake-up the desktop asks for, so a desktop that
    /// counts down in wake-ups sees each one.
    pub(super) fn advance_in_steps(&mut self, total: Duration, step: Duration) {
        let mut left = total;
        while !left.is_zero() {
            let now = left.min(step);
            self.advance(now);
            left -= now;
        }
    }

    fn input_time(&mut self) -> (u32, InputTime) {
        // Every event is stamped on the shared clock, one microsecond after
        // the last, so a press and its release are two events at one instant.
        self.input_micros += 1;
        (
            u32::try_from(self.input_micros / 1000 % u64::from(u32::MAX)).unwrap_or(0),
            InputTime {
                epoch: 1,
                micros: self.input_micros,
            },
        )
    }

    /// Plugs `device` as `id` (used as its libinput event-node name for reported events) and
    /// settles its arrival; persists across a restart.
    pub(super) fn plug(&mut self, id: &str, device: &VirtualDevice) {
        assert!(
            id != HEADLESS_KEYBOARD && !self.plugged.iter().any(|(plugged, _)| plugged == id),
            "{id} is already connected"
        );
        self.plugged.push((id.to_owned(), device.clone()));
        self.runtime.input.plug(id, device.clone());
        self.settle_input();
    }

    pub(super) fn unplug(&mut self, id: &str) {
        let before = self.plugged.len();
        self.plugged.retain(|(plugged, _)| plugged != id);
        assert!(self.plugged.len() < before, "{id} is not connected");
        self.runtime.input.unplug(id);
        self.settle_input();
    }

    pub(super) fn switch_away(&mut self, vt: i32) {
        assert_ne!(vt, compositor_vt(), "the session's own VT is not away");
        self.harness().switch_to(vt);
        self.runtime.pause_session();
        self.settle_input();
    }

    pub(super) fn switch_back(&mut self) {
        self.harness().switch_to(compositor_vt());
        self.runtime.activate_session();
        self.settle_input();
    }

    pub(super) fn virtual_seat(&self) -> VirtualSeatReading {
        self.runtime.input.read_virtual_seat()
    }

    /// Holds answers the headless input thread produces for broker commands
    /// until `settle` synchronizes with the thread or [`Self::release_input_answers`]
    /// lets them go, modelling a busy machine whose input thread answers late.
    pub(super) fn hold_input_answers(&mut self) {
        self.runtime.input.hold_headless_answers();
    }

    pub(super) fn release_input_answers(&mut self) {
        self.runtime.input.release_headless_answers();
    }

    /// Runs turns until both the broker and the separate headless input thread are idle; plain
    /// `settle` can return before the input thread finishes configuring devices or LEDs.
    pub(super) fn settle_input(&mut self) {
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        let mut carried_out = self.virtual_seat().commands;
        loop {
            // Whatever the thread reported before it answered is in the
            // broker's queue by now, and this turn drains it.
            self.settle();
            let now = self.virtual_seat().commands;
            if now == carried_out {
                return;
            }
            carried_out = now;
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the headless session and its input thread never settled"
            );
        }
    }

    fn inject(&mut self, message: InputMessage) {
        self.runtime.wayland.physical_activity.note_headless();
        self.input
            .send(message)
            .expect("the headless input thread is gone");
        self.settle();
    }

    pub(super) fn key(&mut self, evdev_code: u32, pressed: bool) {
        self.key_on(HEADLESS_KEYBOARD, evdev_code, pressed);
    }

    pub(super) fn key_on(&mut self, device: &str, evdev_code: u32, pressed: bool) {
        self.post_key_on(device, evdev_code, pressed);
        self.settle();
    }

    fn post_key_on(&mut self, device: &str, evdev_code: u32, pressed: bool) -> Keycode {
        let (time, _) = self.input_time();
        let key = Keycode::new(evdev_code + 8);
        self.runtime.wayland.physical_activity.note_headless();
        let press_sequence = if pressed {
            self.runtime.wayland.physical_activity.number_press()
        } else {
            0
        };
        self.input
            .send(InputMessage::Key {
                device: device.to_owned(),
                key,
                state: if pressed {
                    KeyState::Pressed
                } else {
                    KeyState::Released
                },
                time,
                press_sequence,
            })
            .expect("the headless input thread is gone");
        key
    }

    pub(super) fn chord(&mut self, modifiers: &[u32], evdev_code: u32) {
        for modifier in modifiers {
            self.key(*modifier, true);
        }
        self.key(evdev_code, true);
        self.key(evdev_code, false);
        for modifier in modifiers.iter().rev() {
            self.key(*modifier, false);
        }
    }

    pub(super) fn tap(&mut self, evdev_code: u32) {
        self.chord(&[], evdev_code);
    }

    pub(super) fn type_text(&mut self, text: &str) {
        for character in text.chars() {
            let (code, shifted) = evdev_for(character);
            if shifted {
                self.chord(&[42], code);
            } else {
                self.tap(code);
            }
        }
    }

    /// Emits observed device-arrival and motion events so pointer assistance (e.g. dwell click)
    /// treats moves as hand input.
    pub(super) fn observe_the_pointer(&mut self) {
        assert!(
            self.observed_pointer.is_none(),
            "the pointer is observed already"
        );
        self.observed_pointer = Some(0);
        let arrival = self.observed_pointer_message(
            crate::desktop_observation::ObservedInputKind::DeviceAdded,
            None,
            // The seat holds no device of the session's own, so it reports
            // none as this one arrives.
            InputMessage::PointerDevices {
                request: None,
                inventory: Default::default(),
                error: None,
            },
        );
        self.inject(arrival);
    }

    fn observed_pointer_message(
        &mut self,
        kind: crate::desktop_observation::ObservedInputKind,
        source_micros: Option<u64>,
        message: InputMessage,
    ) -> InputMessage {
        let Some(serial) = self.observed_pointer.as_mut() else {
            return message;
        };
        *serial += 1;
        InputMessage::Observed {
            event: crate::desktop_observation::ObservedInputEvent {
                source_epoch: 1,
                serial: *serial,
                device_incarnation: 1,
                device_serial: *serial,
                kernel_device: None,
                kernel_input_id: None,
                source_micros,
                kind,
            },
            messages: vec![message],
        }
    }

    pub(super) fn move_pointer(&mut self, point: crate::model::Point) {
        let (time, source_time) = self.input_time();
        let moved = self
            .runtime
            .wayland
            .physical_pointer
            .set_absolute(point.x, point.y);
        if let Some(moved) = moved {
            let message = self.observed_pointer_message(
                crate::desktop_observation::ObservedInputKind::PointerMotion,
                Some(source_time.micros),
                InputMessage::PointerMoved {
                    moved: Some(moved),
                    relative: None,
                    time,
                },
            );
            self.inject(message);
        }
    }

    /// Moves the pointer by `(dx, dy)`, as a mouse reporting that motion
    /// does: the hand's motion is reported whether or not the pointer could
    /// go anywhere, which is what a program holding the pointer reads.
    pub(super) fn move_pointer_by(&mut self, dx: f64, dy: f64) {
        let (time, source_time) = self.input_time();
        let moved = self.runtime.wayland.physical_pointer.move_by(dx, dy);
        let message = self.observed_pointer_message(
            crate::desktop_observation::ObservedInputKind::PointerMotion,
            Some(source_time.micros),
            InputMessage::PointerMoved {
                moved,
                relative: Some(crate::input_thread::RelativePointerMotion {
                    dx,
                    dy,
                    dx_unaccelerated: dx,
                    dy_unaccelerated: dy,
                    micros: source_time.micros,
                }),
                time,
            },
        );
        self.inject(message);
    }

    pub(super) fn click(&mut self, point: crate::model::Point) {
        self.move_pointer(point);
        self.button(true);
        self.button(false);
    }

    pub(super) fn button(&mut self, pressed: bool) {
        self.pointer_button(PRIMARY_BUTTON, pressed);
    }

    pub(super) fn middle_button(&mut self, pressed: bool) {
        self.pointer_button(MIDDLE_BUTTON, pressed);
    }

    pub(super) fn secondary_click(&mut self, point: crate::model::Point) {
        self.move_pointer(point);
        self.pointer_button(SECONDARY_BUTTON, true);
        self.pointer_button(SECONDARY_BUTTON, false);
    }

    /// Touches down in `slot` on `output`'s touchscreen at `[0, 1]` screen-local coordinates
    /// (unrotated, mapped via `SharedPointer::direct_position` like the libinput thread) and ends
    /// the frame.
    pub(super) fn touch_down(&mut self, slot: u32, output: &str, normalized: (f64, f64)) {
        let position = self.touch_position(output, normalized);
        let (time, _) = self.input_time();
        // Numbered as the input thread numbers a touch-down it receives.
        let press_sequence = self.runtime.wayland.physical_activity.number_press();
        self.inject_frame(vec![
            InputMessage::TouchDown {
                slot: Some(slot).into(),
                position,
                time,
                press_sequence,
            },
            InputMessage::TouchFrame,
        ]);
    }

    pub(super) fn touch_motion(&mut self, slot: u32, output: &str, normalized: (f64, f64)) {
        let position = self.touch_position(output, normalized);
        let (time, _) = self.input_time();
        self.inject_frame(vec![
            InputMessage::TouchMotion {
                slot: Some(slot).into(),
                position,
                time,
            },
            InputMessage::TouchFrame,
        ]);
    }

    pub(super) fn touch_up(&mut self, slot: u32) {
        let (time, _) = self.input_time();
        self.inject_frame(vec![
            InputMessage::TouchUp {
                slot: Some(slot).into(),
                time,
            },
            InputMessage::TouchFrame,
        ]);
    }

    fn touch_position(&self, output: &str, normalized: (f64, f64)) -> crate::model::Point {
        self.runtime
            .wayland
            .physical_pointer
            .direct_position(
                Some(output),
                crate::model::Point {
                    x: normalized.0,
                    y: normalized.1,
                },
            )
            .unwrap_or_else(|| panic!("no touchscreen maps onto a display named {output}"))
    }

    /// Hands the broker one device frame's messages together, as the libinput
    /// thread queues them, drained on one turn.
    fn inject_frame(&mut self, messages: Vec<InputMessage>) {
        self.runtime.wayland.physical_activity.note_headless();
        for message in messages {
            self.input
                .send(message)
                .expect("the headless input thread is gone");
        }
        self.settle();
    }

    pub(super) fn pointer_button(&mut self, button: u32, pressed: bool) {
        let message = self.pointer_button_message(button, pressed);
        self.inject(message);
    }

    pub(super) fn pointer_button_message(&mut self, button: u32, pressed: bool) -> InputMessage {
        let state = if pressed {
            ButtonState::Pressed
        } else {
            ButtonState::Released
        };
        let (time, source_time) = self.input_time();
        if pressed {
            // Numbered as the input thread numbers a device's press, from the
            // count pointer and key presses share.
            self.press_sequence = self.runtime.wayland.physical_activity.number_press();
        }
        let position = self.runtime.wayland.physical_pointer.position();
        InputMessage::PointerButton {
            origin: crate::desktop_protocol::PointerButtonOrigin::Native,
            position,
            button,
            state,
            time,
            source_time,
            press_sequence: self.press_sequence,
        }
    }

    /// One notch of a mouse wheel where the pointer is, down for a positive
    /// `notches`, as libinput reports a wheel: 15 units and 120 in its
    /// discrete count a notch.
    pub(in crate::compositor) fn pointer_wheel(&mut self, notches: i32) {
        let message = self.pointer_wheel_message(notches);
        self.inject(message);
    }

    pub(super) fn pointer_wheel_message(&mut self, notches: i32) -> InputMessage {
        use smithay::backend::input::{Axis, AxisSource};
        let (time, _) = self.input_time();
        InputMessage::PointerAxis {
            frame: smithay::input::pointer::AxisFrame::new(time)
                .source(AxisSource::Wheel)
                .value(Axis::Vertical, f64::from(notches) * 15.0)
                .v120(Axis::Vertical, notches * 120),
        }
    }

    /// The desktop's semantic UI inventory, collected through the broker's
    /// own controlled collection exactly as `seeddeskctl ui-inventory` is.
    pub(super) fn ui_inventory(&mut self) -> UiInventory {
        self.ui_inventory_between(|session| session.turn(Some(Duration::from_millis(10))))
    }

    /// Collects `ui_inventory` while running `between` (session turn / probe roundtrip). Retries on
    /// `UI_INVENTORY_SOURCES_CHANGED`, which the broker raises temporarily to prevent torn
    /// inventories when windows appear or vanish mid-collection.
    pub(super) fn ui_inventory_between(
        &mut self,
        mut between: impl FnMut(&mut Self),
    ) -> UiInventory {
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        loop {
            self.settle();
            let (received, _reader) = self.runtime.request_ui_inventory();
            loop {
                match received.try_recv() {
                    Ok(GenerationControlResponse::Inventory { inventory, .. }) => {
                        return inventory;
                    }
                    Ok(GenerationControlResponse::Rejected { reason, .. })
                        if reason
                            .ends_with(super::generation_control::UI_INVENTORY_SOURCES_CHANGED) =>
                    {
                        break;
                    }
                    Ok(GenerationControlResponse::Rejected { reason, .. }) => {
                        panic!("the semantic UI inventory was refused: {reason}")
                    }
                    Ok(_) => panic!("the semantic UI inventory was answered with something else"),
                    Err(mpsc::TryRecvError::Disconnected) => {
                        panic!("the semantic UI inventory collection was dropped")
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                assert!(
                    !seeddesk_test_seal::hang_guard::passed(guard),
                    "the headless session hung collecting its UI inventory\n{}",
                    crate::clock::harness::watchdog_report()
                );
                between(self);
            }
        }
    }

    pub(super) fn layout(&self) -> Vec<Rect> {
        self.runtime.model.outputs().to_vec()
    }

    pub(super) fn displays(&self) -> Vec<DesktopDisplay> {
        self.runtime.display_inventory()
    }

    /// Replaces only the virtual device's hardware observations. Confirmation
    /// must discover the changed facts just as it re-queries KMS at Keep.
    pub(super) fn set_physical_display_facts(
        &mut self,
        index: u32,
        monitor: crate::desktop_protocol::DisplayMonitorIdentity,
        capabilities: crate::desktop_protocol::DisplayHardwareCapabilities,
    ) {
        if let Some(surface) = self.runtime.virtual_outputs.get_mut(&index) {
            surface.update_physical_info(monitor, capabilities);
        } else {
            let disabled = self
                .runtime
                .disabled_outputs
                .values_mut()
                .find(|output| {
                    matches!(&output.connection,
                DisabledConnection::Virtual { index: owned, .. } if *owned == index)
                })
                .expect("known disabled virtual display");
            let DisabledConnection::Virtual {
                surface: Some(surface),
                ..
            } = &mut disabled.connection
            else {
                unreachable!();
            };
            if disabled
                .inventory
                .physical
                .as_ref()
                .map(|physical| &physical.monitor)
                != Some(&monitor)
            {
                disabled.color = None;
            }
            surface.update_physical_info(monitor, capabilities);
            disabled.inventory = surface.inventory_entry();
            disabled.inventory.primary = false;
            disabled.inventory.mirror_of = None;
            disabled.inventory.output_color = None;
        }
    }

    /// Sends a pending desktop-service call attributed to `launch` (explicit because test processes
    /// aren't in a real launch's process tree, like `connect_launch`); queue bounds, policy, reply,
    /// and retirement use the real broker path.
    pub(super) fn call_desktop_service_as(
        &mut self,
        launch: &launches::StartedLaunch,
        body: &[u8],
    ) -> ServiceCall {
        self.call_desktop_service_as_with_descriptor(launch, body, None)
    }

    pub(super) fn call_desktop_service_as_with_descriptor(
        &mut self,
        launch: &launches::StartedLaunch,
        body: &[u8],
        descriptor: Option<OwnedFd>,
    ) -> ServiceCall {
        self.desktop_service_call_with_response(launch, body, None, descriptor, false)
    }

    /// Admit a generic call through the broker while the scenario supplies
    /// policy completions. Ordinary calls still reach the real generation.
    pub(super) fn controlled_desktop_service_as(
        &mut self,
        launch: &launches::StartedLaunch,
        descriptor: Option<OwnedFd>,
    ) -> ServiceCall {
        self.desktop_service_call_with_response(launch, b"{}", None, descriptor, true)
    }

    /// Process association is a virtual fixture input, like the launch
    /// association above. The kernel still supplies PID/start information.
    pub(super) fn call_desktop_service_as_with_resources(
        &mut self,
        launch: &launches::StartedLaunch,
        body: &[u8],
        delegated_pid: Option<u32>,
        descriptor: Option<OwnedFd>,
    ) -> ServiceCall {
        self.desktop_service_call_with_response(launch, body, delegated_pid, descriptor, false)
    }

    fn desktop_service_call_with_response(
        &mut self,
        launch: &launches::StartedLaunch,
        body: &[u8],
        delegated_pid: Option<u32>,
        descriptor: Option<OwnedFd>,
        controlled: bool,
    ) -> ServiceCall {
        let (caller, call) = service_call_ends(body, delegated_pid, descriptor);
        let identity = ApplicationConnectionIdentity {
            application_id: launch.application_id.clone(),
            launch_pid: launches::launch_pid(launch.serial),
            instance: DesktopApplicationInstance::Launch {
                serial: launch.serial,
            },
            launch_context: launch.launch_context,
            clipboard_without_focus: launch.clipboard_without_focus,
            desktop_tools: launch.desktop_tools,
        };
        self.admit_service_call(call, identity, controlled, caller)
    }

    /// Sends a desktop-service call attributed to `application_id` without a recorded launch (e.g.,
    /// for the footage recorder to change appearance without opening Settings).
    pub(super) fn call_desktop_service_as_application(
        &mut self,
        application_id: &str,
        body: &[u8],
    ) -> ServiceCall {
        let (caller, call) = service_call_ends(body, None, None);
        // A serial far beyond any launch a session makes, still one the
        // harness names a connection's root by (`launch_pid`).
        let serial = u64::from(u32::MAX / 2);
        let identity = ApplicationConnectionIdentity {
            application_id: application_id.to_owned(),
            launch_pid: launches::launch_pid(serial),
            instance: DesktopApplicationInstance::Launch { serial },
            launch_context: 0,
            clipboard_without_focus: false,
            desktop_tools: false,
        };
        self.admit_service_call(call, identity, false, caller)
    }

    fn admit_service_call(
        &mut self,
        call: IncomingServiceCall,
        identity: ApplicationConnectionIdentity,
        controlled: bool,
        caller: OwnedFd,
    ) -> ServiceCall {
        if controlled {
            let _ = self
                .runtime
                .admit_controlled_desktop_service_request_as(call, identity);
        } else {
            self.runtime
                .accept_desktop_service_request_as(call, identity);
        }
        self.settle();
        ServiceCall { caller }
    }

    /// The desktop's answer to `call`, once it gives one: a call can wait on
    /// the durable store's writer, which answers on a thread of its own.
    #[track_caller]
    pub(super) fn answer(&mut self, call: &ServiceCall) -> Vec<u8> {
        self.wait_for("the desktop to answer a service call", |_| call.answered());
        crate::desktop_service::harness_answer(&call.caller).expect("the desktop's answer")
    }

    pub(super) fn stored(&self) -> Option<serde_json::Value> {
        match fs::read(&self.runtime.desktop_store.path) {
            Ok(bytes) => Some(serde_json::from_slice(&bytes).expect("a whole desktop store")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => panic!("read the headless desktop store: {error}"),
        }
    }

    pub(super) fn hold_store_writes(
        &self,
        release: std::sync::mpsc::Receiver<()>,
    ) -> HeldStoreWrites {
        self.runtime
            .desktop_store
            .hold_writes(release, HANG_GUARD / 4)
    }

    pub(super) fn display_change(&self) -> DisplayChange {
        self.runtime.wayland.desktop_display_change.clone()
    }

    pub(super) fn session_id(&self) -> &str {
        &self.runtime.run_id
    }

    /// Where a real client connects: hand it as `WAYLAND_DISPLAY`.
    pub(super) fn socket(&self) -> &Path {
        &self.socket
    }
}

fn next_wall_second(now: std::time::SystemTime) -> std::time::SystemTime {
    let since_epoch = now
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    std::time::UNIX_EPOCH + Duration::from_secs(since_epoch.as_secs() + 1)
}

pub(super) const PRIMARY_BUTTON: u32 = 0x110;
pub(super) const MIDDLE_BUTTON: u32 = 0x112;
pub(super) const SECONDARY_BUTTON: u32 = 0x111;

impl Runtime {
    /// Connects one virtual display, exactly where `connect_output` connects
    /// a KMS connector: remembered arrangement first, then an unscaled display
    /// the next layout rebuild places.
    fn connect_virtual_output(&mut self, index: u32, display: &VirtualDisplay) -> Result<()> {
        let modes = display
            .modes
            .iter()
            .map(|mode| virtual_mode(mode.width, mode.height, mode.refresh_hz))
            .collect::<Vec<_>>();
        let discovered = modes[0];
        let stored = stored_display_arrangement(
            self.desktop_store.display(display.name),
            &modes,
            discovered,
            display_mode_of,
        );
        let output = Output::new(
            display.name.to_owned(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: smithay::output::Subpixel::Unknown,
                make: "SeedDesk headless session".to_owned(),
                model: display.name.to_owned(),
            },
        );
        for mode in &modes {
            output.add_mode(OutputMode::from(*mode));
        }
        output.set_preferred(OutputMode::from(discovered));
        output.change_current_state(
            Some(OutputMode::from(stored.mode)),
            None,
            None,
            Some((0, 0).into()),
        );
        let size = OutputMode::from(stored.mode).size;
        self.virtual_outputs.insert(
            index,
            SurfaceRuntime {
                backing: OutputBacking::Virtual,
                sdr_baseline_owned: true,
                color_resume_inventory: None,
                physical: Some(virtual_physical_display_info()),
                output,
                global: None,
                model_index: 0,
                rectangle: Rect {
                    x: 0,
                    y: 0,
                    width: size.w,
                    height: size.h,
                },
                flip: FlipState::new(),
                modes: reportable_modes(&modes, stored.mode),
                mode: stored.mode,
                scale_percent: stored.scale_percent,
                orientation: stored.orientation,
                mirror_of: stored.mirror_of,
                adaptive_sync: {
                    let mut adaptive_sync = AdaptiveSync::default();
                    adaptive_sync.set_preference(stored.adaptive_sync);
                    adaptive_sync
                },
                mirror_grid: None,
                mirror_background: SolidColorBuffer::default(),
                primary: stored.primary,
                position: stored.position,
                effect_watchdog: EffectWatchdog::default(),
                background_layer: Default::default(),
                output_color: OutputColorStage::default(),
                scene_art: ShellArtState::scene(),
                background_art: ShellArtState::scene(),
                cursor_art: ShellArtState::cursor(),
                cursor_plane: CursorPlaneState::composited(),
                foreground_art: ShellArtState::scene(),
                overlay_art: ShellArtState::scene(),
                unmagnified_art: ShellArtState::unmagnified(),
                daemon_upload: None,
                daemon_background: Default::default(),
                overlay_planes: 0,
                cursor_planes: 0,
                scanout: None,
                displayed_client_buffers: Vec::new(),
                presentation_sequence: PresentationSequence::default(),
                frame_observation: frame_observation::OutputFrameObservation::default(),
                flip_cadence: FlipCadence::default(),
                pending_lock_frame: false,
                daemon_had_particles: false,
                daemon_owes_frame: false,
            },
        );
        Ok(())
    }
}

/// Builds a `DrmMode` with ordinary blanking whose pixel clock is rounded up to kernel kHz so the
/// client-reported refresh rate matches `refresh_hz`.
fn virtual_mode(width: u16, height: u16, refresh_hz: u16) -> DrmMode {
    /// The kernel's `struct drm_mode_modeinfo`, field for field.
    #[repr(C)]
    struct ModeInfo {
        clock: u32,
        hdisplay: u16,
        hsync_start: u16,
        hsync_end: u16,
        htotal: u16,
        hskew: u16,
        vdisplay: u16,
        vsync_start: u16,
        vsync_end: u16,
        vtotal: u16,
        vscan: u16,
        vrefresh: u32,
        flags: u32,
        kind: u32,
        name: [u8; 32],
    }
    const DRM_MODE_TYPE_PREFERRED: u32 = 1 << 3;
    const DRM_MODE_TYPE_DRIVER: u32 = 1 << 6;
    let htotal = width + 280;
    let vtotal = height + 45;
    let mut name = [0_u8; 32];
    let label = format!("{width}x{height}");
    name[..label.len()].copy_from_slice(label.as_bytes());
    let info = ModeInfo {
        clock: (u32::from(htotal) * u32::from(vtotal) * u32::from(refresh_hz)).div_ceil(1000),
        hdisplay: width,
        hsync_start: width + 88,
        hsync_end: width + 132,
        htotal,
        hskew: 0,
        vdisplay: height,
        vsync_start: height + 4,
        vsync_end: height + 9,
        vtotal,
        vscan: 0,
        vrefresh: u32::from(refresh_hz),
        flags: 0,
        kind: DRM_MODE_TYPE_PREFERRED | DRM_MODE_TYPE_DRIVER,
        name,
    };
    // SAFETY: `drm::control::Mode` is `repr(transparent)` over the kernel's
    // `drm_mode_modeinfo`, whose `repr(C)` layout `ModeInfo` repeats field for
    // field; `transmute` itself refuses a size that differs.
    unsafe { std::mem::transmute::<ModeInfo, DrmMode>(info) }
}

fn headless_application_session(
    root: &Path,
    harness: generations::SessionHarness,
    account_name: Option<&str>,
) -> Result<ApplicationSession> {
    // SAFETY: neither call can fail.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let user = match account_name {
        Some(name) => name.to_owned(),
        None => std::env::var("USER")
            .ok()
            .filter(|user| !user.is_empty())
            .unwrap_or_else(|| "seeddesk-headless".to_owned()),
    };
    let home = root.join("home");
    let layout =
        crate::locations::RuntimeLocations::test_account_at(uid, &home, &root.join("runtime"));
    fs::set_permissions(
        layout.xdg_runtime_directory(),
        fs::Permissions::from_mode(0o700),
    )?;
    crate::runtime_installation::prepare_storage(&layout)?;
    crate::runtime_installation::prepare_session_socket_directory(&layout)?;
    crate::runtime_installation::create_private_tree(
        &layout.resolve(crate::locations::ARTIFACT_DIRECTORY),
    )?;
    // The real activation verifies a complete runtime. These fixtures are
    // deliberately not programs: the launch stub owns every application.
    for executable in [
        crate::locations::TRUSTED_CONTROLLER_PATH,
        crate::locations::BROKER_PATH,
        crate::locations::DESKTOP_WORKER_PATH,
        crate::locations::X_SERVER_PATH,
        crate::locations::SESSION_PROGRAM_PATH,
    ] {
        let path = layout.resolve(executable);
        crate::runtime_installation::create_private_tree(
            path.parent().context("fixture executable parent")?,
        )?;
        seeddesk_atomic_file::write(&path, b"a headless session starts no program\n")?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    crate::runtime_installation::seed_fixture_installation_nonce(&layout)?;
    layout.publish_activation()?;
    Ok(ApplicationSession {
        runtime_export_launcher: Default::default(),
        layout,
        user,
        uid,
        gid,
        home,
        run_id: Uuid::new_v4().to_string(),
        harness: Some(Arc::new(harness)),
    })
}

/// Locates the headless desktop binary from `build-rust-desktop-all-features` (which reads its
/// clock from the harness), overridable via `SEEDDESK_HEADLESS_DESKTOP` for debug iteration.
pub(in crate::compositor) fn generation_executable() -> Result<PathBuf> {
    let path = std::env::var_os("SEEDDESK_HEADLESS_DESKTOP")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(".artifacts/fault-target/release/seeddesk-desktop")
        });
    if !path.is_file() {
        bail!(
            "the headless session runs the fault-injection build of the desktop generation, and \
             {} does not exist; run HeadlessSession tests with `make focused CMD='python3 -B \
             scripts/headless_test.py NAME...'`, which builds it and SeedDesk's Xwayland first",
            path.display()
        );
    }
    Ok(path)
}

/// The evdev code of one character on the default US layout, and whether it
/// needs Shift.
fn evdev_for(character: char) -> (u32, bool) {
    const LETTERS: [u32; 26] = [
        30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17,
        45, 21, 44,
    ];
    const DIGITS: [u32; 10] = [11, 2, 3, 4, 5, 6, 7, 8, 9, 10];
    match character {
        'a'..='z' => (LETTERS[(character as u8 - b'a') as usize], false),
        'A'..='Z' => (LETTERS[(character as u8 - b'A') as usize], true),
        '0'..='9' => (DIGITS[(character as u8 - b'0') as usize], false),
        '-' => (12, false),
        ' ' => (57, false),
        '.' => (52, false),
        _ => panic!("the headless keyboard does not type {character:?}"),
    }
}

pub(super) struct Inventory {
    pub(super) inventory: UiInventory,
}

impl Inventory {
    pub(super) fn desktop(&self) -> &[WidgetInventoryNode] {
        let source = self
            .inventory
            .sources
            .iter()
            .find(|source| source.window.is_none())
            .expect("the desktop's own inventory source");
        &source.nodes
    }

    #[track_caller]
    pub(super) fn one(
        &self,
        what: &str,
        matches: impl Fn(&WidgetInventoryNode) -> bool,
    ) -> (usize, &WidgetInventoryNode) {
        let found = self
            .desktop()
            .iter()
            .enumerate()
            .filter(|(_, node)| matches(node))
            .collect::<Vec<_>>();
        assert_eq!(
            found.len(),
            1,
            "the inventory holds {} of {what}: {:#?}",
            found.len(),
            found
                .iter()
                .map(|(_, node)| (&node.role, &node.label, &node.control_id))
                .collect::<Vec<_>>()
        );
        found[0]
    }

    pub(super) fn all(
        &self,
        matches: impl Fn(&WidgetInventoryNode) -> bool,
    ) -> Vec<(usize, &WidgetInventoryNode)> {
        self.desktop()
            .iter()
            .enumerate()
            .filter(|(_, node)| matches(node))
            .collect()
    }

    pub(super) fn descends_from(&self, node: &WidgetInventoryNode, ancestor: usize) -> bool {
        let nodes = self.desktop();
        let mut parent = node.parent;
        while let Some(index) = parent {
            if index == ancestor {
                return true;
            }
            parent = nodes[index].parent;
        }
        false
    }

    pub(super) fn outputs(&self) -> Vec<&WidgetInventoryNode> {
        self.desktop()
            .iter()
            .filter(|node| node.role == "output" && node.control_id.is_some())
            .collect()
    }

    /// What one output's scope says: whether it is complete, the modal
    /// standing over it and the work it owns.
    #[track_caller]
    pub(super) fn scope(
        node: &WidgetInventoryNode,
    ) -> (
        bool,
        Option<WidgetModalState>,
        Option<(String, WidgetWorkState)>,
    ) {
        match &node.value {
            Some(WidgetValue::Scope {
                complete,
                modal,
                work,
            }) => (
                *complete,
                modal.clone(),
                work.as_ref()
                    .map(|work| (work.identity.clone(), work.state)),
            ),
            other => panic!("an output node carries no scope: {other:?}"),
        }
    }
}

impl HeadlessSession {
    /// Selects `label` once usable (`start_menu_entry`) and presses Enter; `tap`'s settle waits for
    /// launch-worker replies, so the launch is recorded or refused upon return.
    pub(super) fn launch_start_menu_entry(&mut self, label: &str) -> launches::HeadlessLaunch {
        self.start_menu_entry(label);
        let before = self.launches().len();
        self.tap(keys::ENTER);
        match &self.launches()[before..] {
            [launch] => launch.clone(),
            other => panic!(
                "one Start menu activation of {label} recorded {} launches, not one: {other:?}",
                other.len()
            ),
        }
    }

    /// Wait for both presence and enabled state because desktop-entry scanning and catalog settling
    /// are asynchronous.
    pub(super) fn start_menu_entry(&mut self, label: &str) -> crate::model::Point {
        let mut target = None;
        self.wait_for(&format!("{label} in the Start menu"), |session| {
            let inventory = Inventory {
                inventory: session.ui_inventory(),
            };
            let found = inventory.all(|node| node.role == "menu_item" && node.label == label);
            target =
                (found.len() == 1 && found[0].1.interaction.enabled).then(|| centre(found[0].1));
            if found.len() == 1 && target.is_none() {
                session.advance_a_frame();
            }
            target.is_some()
        });
        target.expect("the Start menu offers the entry")
    }
}

#[track_caller]
pub(super) fn centre(node: &WidgetInventoryNode) -> crate::model::Point {
    let span = node
        .region
        .spans
        .iter()
        .find(|span| span.coverage > 0)
        .unwrap_or_else(|| panic!("{} has no region to press", node.label));
    let unit = f64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
    crate::model::Point {
        x: (f64::from(span.rectangle.x) + f64::from(span.rectangle.width) / 2.0) / unit,
        y: (f64::from(span.rectangle.y) + f64::from(span.rectangle.height) / 2.0) / unit,
    }
}
