//! The machine's power services, stood in for inside a headless session's
//! seal.
//!
//! A live broker's power monitor (`hardware/power_service.rs`) connects to the
//! machine's system bus at `/run/dbus/system_bus_socket`, holds logind's sleep
//! delay, answers `PrepareForSleep`, asks logind whether and to sleep with
//! `CanSuspend` and `SuspendWithFlags` and their hibernation siblings, reads
//! the supply and the battery from UPower, reads the panel backlight below
//! `/sys/class/backlight` and the keyboard lights below `/sys/class/leds`, and
//! has logind set their brightness with the login's `SetBrightness`. A headless
//! session that asks for them ([`HeadlessStart::power_services`]) gets all of
//! it inside the seal, and nothing of the machine's:
//!
//! - **a system bus of its own**: the host's `dbus-daemon` with a
//!   configuration written here, listening in the session's directory and
//!   naming no service directory, so nothing on it is ever activated;
//! - **logind and UPower**, answered by one connection of the test process
//!   ([`PowerServices`]) that owns both names: `Inhibit` hands out the write
//!   end of a pipe whose read end the stand-in keeps, so a test reads whether
//!   the broker still holds its sleep delay from the descriptor itself, as the
//!   VM case's oracle did; every sleep request is recorded and refused,
//!   deferred or accepted, and every capability answered, as the test says;
//!   `PrepareForSleep` is sent when the test says;
//! - **the login the desktop runs inside**: logind keeps one session,
//!   [`LOGIN_ID`], whose object records every `SetLockedHint`, writes the
//!   level every `SetBrightness` asks for into the device's attribute in
//!   place, as the kernel keeps it, and sends `Lock` and `Unlock` when the
//!   test says;
//! - **the account's other logins**: `ListSessions` also names [`OTHERS`]:
//!   the desktop SeedDesk was started from, on the same seat, and logins the
//!   broker must leave alone — another account's on the seat, and one of
//!   this account's on no seat. Each records every `Lock` it is asked for;
//! - **a display manager**, when the test asks for one
//!   ([`HeadlessStart::display_manager`]): LightDM's seat at [`GREETER_SEAT`],
//!   which records every `SwitchToGreeter`;
//! - **a backlight tree**: one raw panel of a thousand steps at half
//!   brightness, and one keyboard light of two steps at one, in the
//!   session's directory.
//!
//! The broker is told where both are by the session's harness
//! (`SessionHarness::power_services`), which only a test build has; a live
//! broker still reads the machine's fixed paths. Nothing here waits on the
//! session's clock: the stand-in answers every call the moment it reads it,
//! and a test that waits for the monitor's thread waits under the hang guard.

use super::*;
use crate::dbus::{
    Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE,
    INTROSPECTABLE_INTERFACE, PROPERTIES_INTERFACE,
};
use std::os::fd::AsFd;
use std::thread::JoinHandle;

const DBUS_DAEMON: &str = "/usr/bin/dbus-daemon";
const LOGIN: &str = "org.freedesktop.login1";
const LOGIN_PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION: &str = "org.freedesktop.login1.Session";
const DISPLAY_MANAGER: &str = "org.freedesktop.DisplayManager";
const DISPLAY_MANAGER_SEAT: &str = "org.freedesktop.DisplayManager.Seat";
pub(in crate::compositor) const LOGIN_ID: &str = "c1";
const LOGIN_OBJECT: &str = "/org/freedesktop/login1/session/c1";
/// The other logins logind keeps beside [`LOGIN_ID`]: id, whether another
/// account owns it, and its seat.
const OTHERS: [(&str, bool, &str); 3] = [
    // The desktop SeedDesk was started from, left logged in on its own
    // virtual terminal.
    (STARTING_DESKTOP, false, "seat0"),
    (OTHER_ACCOUNT, true, "seat0"),
    (SEATLESS, false, ""),
];
pub(super) const STARTING_DESKTOP: &str = "c2";
pub(super) const OTHER_ACCOUNT: &str = "c3";
pub(super) const SEATLESS: &str = "c4";
pub(super) const GREETER_SEAT: &str = "/org/freedesktop/DisplayManager/Seat0";
const UPOWER: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";
const UPOWER_DEVICE: &str = "org.freedesktop.UPower.Device";
const DISPLAY_DEVICE: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
const PROFILES: &str = "org.freedesktop.UPower.PowerProfiles";
const PROFILES_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";

pub(super) const PANEL: &str = "panel";
pub(super) const PANEL_MAX: u32 = 1000;
pub(super) const PANEL_START: u32 = 500;

/// How long the stand-in's loop waits on its socket before it looks at the
/// test's requests again. It decides nothing: every answer is given the moment
/// its call is read.
const STEP: Duration = Duration::from_millis(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Inhibitor {
    pub(super) serial: u64,
    pub(super) what: String,
    pub(super) mode: String,
}

#[derive(Clone, Debug)]
struct Answers {
    sleep_refusal: Option<&'static str>,
    on_battery: bool,
    percentage: f64,
    profile: crate::desktop_protocol::PowerProfile,
    defer_sleep_reply: bool,
    /// What `CanHibernate` and `CanSuspendThenHibernate` answer.
    hibernation: &'static str,
    /// Whether another program blocks sleep: `BlockInhibited` says so, and the host's policy
    /// then reserves every sleep mode for an administrator.
    sleep_blocked: bool,
    /// The manager's methods whose answers the test holds back.
    held: Vec<&'static str>,
}

struct Shared {
    answers: Answers,
    /// Every inhibitor handed out, with the read end of its pipe.
    inhibitors: Vec<(Inhibitor, OwnedFd)>,
    /// The flags of every sleep request, in order.
    suspends: Vec<u64>,
    profile_choices: Vec<crate::desktop_protocol::PowerProfile>,
    sleep_modes: Vec<crate::desktop_protocol::SleepMode>,
    /// Sleep requests whose answer the test holds back.
    deferred: Vec<Message>,
    /// Every `SetBrightness` the login was asked for: subsystem, device and
    /// level, in order.
    brightness_requests: Vec<(String, String, u32)>,
    backlights: PathBuf,
    keyboard_leds: PathBuf,
    preparing: bool,
    /// The calls held back by [`PowerServices::hold_answers`], in order.
    held_calls: Vec<Message>,
    /// How often each of the manager's methods was called.
    calls: std::collections::BTreeMap<String, usize>,
    /// The test ended the bus, so its connection closing is no failure.
    ended: bool,
    locked_hints: Vec<bool>,
    others_locked: Vec<String>,
    greeter_switches: usize,
    failure: Option<String>,
}

enum Request {
    PrepareForSleep(bool, mpsc::SyncSender<()>),
    Login(&'static str, mpsc::SyncSender<()>),
    Profile(crate::desktop_protocol::PowerProfile, mpsc::SyncSender<()>),
    Restart(mpsc::SyncSender<()>),
    Manager(&'static str, Value, mpsc::SyncSender<()>),
}

#[derive(Clone, Debug)]
pub(in crate::compositor) struct ServicePaths {
    pub(in crate::compositor) bus: PathBuf,
    pub(in crate::compositor) backlights: PathBuf,
    pub(in crate::compositor) keyboard_leds: PathBuf,
    pub(in crate::compositor) greeter_seat: Option<String>,
}

/// Headless session system bus with logind/UPower stand-ins and backlight tree; outlives individual
/// brokers like real machine services across SeedDesk restarts.
/// Dropping it terminates the stand-in and bus.
pub(super) struct PowerServices {
    daemon: ServiceBus,
    socket: PathBuf,
    backlights: PathBuf,
    keyboard_leds: PathBuf,
    shared: Arc<Mutex<Shared>>,
    requests: mpsc::Sender<Request>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    display_manager: bool,
}

impl PowerServices {
    /// Starts the bus, stand-ins, and backlight tree, blocking until every D-Bus name is owned so a
    /// subsequent broker immediately sees logind, UPower, and optional display manager.
    pub(super) fn start(directory: &Path, display_manager: bool) -> Result<Self> {
        let root = directory.join("power-services");
        fs::create_dir_all(&root)?;
        let backlights = root.join("backlights");
        let panel = backlights.join(PANEL);
        fs::create_dir_all(&panel)?;
        for (name, value) in [
            ("type", "raw".to_owned()),
            ("max_brightness", PANEL_MAX.to_string()),
            ("brightness", PANEL_START.to_string()),
        ] {
            seeddesk_atomic_file::write(panel.join(name), value)?;
        }
        let keyboard_leds = root.join("leds");
        let keyboard = keyboard_leds.join("input1::kbd_backlight");
        fs::create_dir_all(&keyboard)?;
        for (name, value) in [("max_brightness", "2"), ("brightness", "1")] {
            seeddesk_atomic_file::write(keyboard.join(name), value)?;
        }

        let socket = root.join("system_bus_socket");
        let configuration = root.join("system-bus.conf");
        seeddesk_atomic_file::write(&configuration, bus_configuration(&socket))?;
        let mut command = Command::new(DBUS_DAEMON);
        command
            .arg("--nofork")
            .arg("--nopidfile")
            .arg(format!("--config-file={}", configuration.display()))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        // SAFETY: after fork and before exec this calls only prctl, which
        // touches no state shared with the parent.
        unsafe {
            command.pre_exec(|| {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        // The socket appearing is announced in its directory, and the daemon
        // ending by its pidfd; both are watched before the first attempt.
        let appearing =
            seeddesk_wait::Changes::of(socket.parent().context("the bus socket's directory")?)?;
        let mut daemon = ServiceBus(command.spawn().context("start the session's system bus")?);
        let ended = seeddesk_wait::Process::of_child(&daemon.0)?;
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        while UnixStream::connect(&socket).is_err() {
            if let Some(status) = daemon.0.try_wait()? {
                bail!("the session's system bus exited before it listened: {status}");
            }
            if socket.exists() {
                // Bound and about to listen: nothing announces the listen.
                #[allow(clippy::disallowed_methods)]
                // sleep: exempt a socket bound and not yet listening announces
                // nothing; the daemon's next call, listen, follows at once
                thread::sleep(Duration::from_millis(1));
                continue;
            }
            ensure!(
                seeddesk_wait::first_ready(
                    &[
                        (appearing.as_fd(), seeddesk_wait::Interest::Readable),
                        (ended.as_fd(), seeddesk_wait::Interest::Readable),
                    ],
                    &|| seeddesk_test_seal::hang_guard::remaining(guard),
                )?
                .is_some(),
                "the session's system bus never listened at {}",
                socket.display()
            );
            appearing.forget()?;
        }

        // SAFETY: getuid always succeeds.
        let mut connection = Connection::open(&socket, unsafe { libc::getuid() })
            .context("connect the power service stand-ins to the session's system bus")?;
        let names = [LOGIN, UPOWER, PROFILES]
            .into_iter()
            .chain(display_manager.then_some(DISPLAY_MANAGER));
        for name in names {
            let serial = connection.send(
                Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
                    .with_body(vec![Value::Str(name.to_owned()), Value::Uint32(0)]),
            )?;
            let reply = await_startup_reply(&mut connection, serial, name)?;
            ensure!(
                reply.body == [Value::Uint32(1)],
                "the power service stand-ins did not become the owner of {name}: {:?}",
                reply.body
            );
        }

        let shared = Arc::new(Mutex::new(Shared {
            answers: Answers {
                sleep_refusal: None,
                on_battery: true,
                percentage: 75.0,
                profile: crate::desktop_protocol::PowerProfile::Balanced,
                defer_sleep_reply: false,
                hibernation: "yes",
                sleep_blocked: false,
                held: Vec::new(),
            },
            inhibitors: Vec::new(),
            suspends: Vec::new(),
            profile_choices: Vec::new(),
            sleep_modes: Vec::new(),
            deferred: Vec::new(),
            brightness_requests: Vec::new(),
            backlights: backlights.clone(),
            keyboard_leds: keyboard_leds.clone(),
            preparing: false,
            held_calls: Vec::new(),
            calls: std::collections::BTreeMap::new(),
            ended: false,
            locked_hints: Vec::new(),
            others_locked: Vec::new(),
            greeter_switches: 0,
            failure: None,
        }));
        let (requests, received) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let shared = Arc::clone(&shared);
            let stop = Arc::clone(&stop);
            thread::Builder::new()
                .name("power-service-stand-ins".into())
                .spawn(move || {
                    if let Err(error) = serve(&mut connection, &shared, &received, &stop) {
                        let mut shared = shared.lock().unwrap();
                        if !shared.ended {
                            shared.failure = Some(format!("{error:#}"));
                        }
                    }
                })?
        };
        Ok(Self {
            daemon,
            socket,
            backlights,
            keyboard_leds,
            shared,
            requests,
            stop,
            thread: Some(thread),
            display_manager,
        })
    }

    pub(super) fn paths(&self) -> ServicePaths {
        ServicePaths {
            bus: self.socket.clone(),
            backlights: self.backlights.clone(),
            keyboard_leds: self.keyboard_leds.clone(),
            greeter_seat: self.display_manager.then(|| GREETER_SEAT.to_owned()),
        }
    }

    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> {
        let shared = self.shared.lock().unwrap();
        if let Some(failure) = &shared.failure {
            panic!("the power service stand-ins stopped answering: {failure}");
        }
        shared
    }

    /// Every inhibitor the broker took, in order, each with whether the
    /// broker still holds it: whether any process still holds the write end
    /// of its pipe, which is the descriptor logind itself watches.
    pub(super) fn inhibitors(&self) -> Vec<(Inhibitor, bool)> {
        self.shared()
            .inhibitors
            .iter()
            .map(|(inhibitor, read)| (inhibitor.clone(), still_held(read)))
            .collect()
    }

    pub(super) fn sleep_delays(&self) -> Vec<(u64, bool)> {
        self.inhibitors()
            .into_iter()
            .filter(|(inhibitor, _)| inhibitor.what == "sleep" && inhibitor.mode == "delay")
            .map(|(inhibitor, held)| (inhibitor.serial, held))
            .collect()
    }

    /// A handle on the sleep delays for another thread of the test, which
    /// has to watch them while the test's own thread is inside the broker.
    pub(super) fn watch(&self) -> DelayWatch {
        DelayWatch(Arc::clone(&self.shared))
    }

    /// The flags of every sleep the broker asked logind for, in order.
    pub(super) fn suspends(&self) -> Vec<u64> {
        self.shared().suspends.clone()
    }

    /// Every `SetBrightness` the broker asked logind for: subsystem, device
    /// and level, in order.
    pub(super) fn brightness_requests(&self) -> Vec<(String, String, u32)> {
        self.shared().brightness_requests.clone()
    }

    pub(super) fn profile_choices(&self) -> Vec<crate::desktop_protocol::PowerProfile> {
        self.shared().profile_choices.clone()
    }

    pub(super) fn sleep_modes(&self) -> Vec<crate::desktop_protocol::SleepMode> {
        self.shared().sleep_modes.clone()
    }

    /// Holds back logind's answer to every sleep request from now on, or
    /// answers those held back and every later one at once.
    pub(super) fn defer_sleep_reply(&self, deferred: bool) {
        self.shared().answers.defer_sleep_reply = deferred;
    }

    /// Makes CanHibernate and CanSuspendThenHibernate return `na` (unsupported) or `challenge`
    /// (host policy requires admin auth) from now on.
    pub(super) fn withhold_hibernation(&self, answer: &'static str) {
        self.shared().answers.hibernation = answer;
    }

    /// Holds back logind's answers to `methods` from now on, as a polkit that is slow to decide
    /// does, until [`Self::release_answers`].
    pub(super) fn hold_answers(&self, methods: &[&'static str]) {
        self.shared().answers.held = methods.to_vec();
    }

    /// Answers every call held back, and each later one at once.
    pub(super) fn release_answers(&self) {
        self.shared().answers.held.clear();
    }

    /// How many calls wait for [`Self::release_answers`].
    pub(super) fn held_calls(&self) -> usize {
        self.shared().held_calls.len()
    }

    /// How often the manager's `method` was called.
    pub(super) fn calls(&self, method: &str) -> usize {
        self.shared().calls.get(method).copied().unwrap_or_default()
    }

    /// Another program blocks sleep, or lets it go again.
    pub(super) fn block_sleep(&self, blocked: bool) {
        self.shared().answers.sleep_blocked = blocked;
    }

    /// logind goes away and comes back, as its restart has it: its name changes hands.
    pub(super) fn restart_logind(&self) {
        self.signal("restart of logind", Request::Restart);
    }

    /// Another login of this seat ended.
    pub(super) fn end_other_login(&self) {
        self.signal("SessionRemoved", |sent| {
            Request::Manager("SessionRemoved", Value::Str(OTHER_ACCOUNT.to_owned()), sent)
        });
    }

    /// Ends the bus itself, closing every connection to it.
    pub(super) fn end_bus(&mut self) {
        self.shared().ended = true;
        self.daemon.0.kill().expect("end the session's system bus");
    }

    /// An outside change is an observation, never a saved SeedDesk choice.
    pub(super) fn change_profile(&self, profile: crate::desktop_protocol::PowerProfile) {
        self.signal("profile change", |sent| Request::Profile(profile, sent));
    }

    pub(super) fn keyboard_brightness(&self) -> u32 {
        fs::read_to_string(self.keyboard_leds.join("input1::kbd_backlight/brightness"))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    /// Models a firmware write to the existing kernel attribute, preserving
    /// its identity so a refresh can distinguish observation from another write.
    pub(super) fn change_keyboard_brightness(&self, level: u32) {
        assert!(level <= 2);
        // atomic-write: exempt the fixture models an in-place kernel attribute.
        let mut attribute = fs::OpenOptions::new()
            .write(true)
            .open(self.keyboard_leds.join("input1::kbd_backlight/brightness"))
            .unwrap();
        writeln!(attribute, "{level}").unwrap();
    }

    pub(super) fn refuse_sleep(&self, error: &'static str) {
        self.shared().answers.sleep_refusal = Some(error);
    }

    /// From now on logind refuses every suspend as another program's
    /// inhibitor would make it.
    pub(super) fn refuse_suspend(&self) {
        self.refuse_sleep("org.freedesktop.login1.BlockedByInhibitorLock");
    }

    /// Has logind announce that the machine is about to sleep (`true`), or
    /// that it woke (`false`), and returns once the signal is on the bus.
    pub(super) fn prepare_for_sleep(&self, preparing: bool) {
        self.signal("PrepareForSleep", |sent| {
            Request::PrepareForSleep(preparing, sent)
        });
    }

    /// Emits logind's one-shot Lock signal and returns once on the bus.
    /// Waits for the monitor's initial locked hint (sent after signal subscription) first so the
    /// one-shot signal is not missed.
    pub(super) fn lock_login(&self) {
        self.signal("Lock", |sent| Request::Login("Lock", sent));
    }

    pub(super) fn unlock_login(&self) {
        self.signal("Unlock", |sent| Request::Login("Unlock", sent));
    }

    /// Restarts logind when called, from where the test cannot reach these services: another
    /// thread, or the broker's own code the test's thread is inside of.
    pub(super) fn logind_restarter(&self) -> impl FnOnce() + Send + 'static {
        let requests = self.requests.clone();
        let shared = Arc::clone(&self.shared);
        move || signal(&requests, &shared, "restart of logind", Request::Restart)
    }

    fn signal(&self, what: &str, request: impl FnOnce(mpsc::SyncSender<()>) -> Request) {
        signal(&self.requests, &self.shared, what, request);
    }

    pub(super) fn locked_hints(&self) -> Vec<bool> {
        self.shared().locked_hints.clone()
    }

    pub(super) fn others_locked(&self) -> Vec<String> {
        self.shared().others_locked.clone()
    }

    pub(super) fn greeter_switches(&self) -> usize {
        self.shared().greeter_switches
    }

    pub(super) fn brightness(&self) -> String {
        fs::read_to_string(self.backlights.join(PANEL).join("brightness"))
            .expect("read the panel's brightness")
            .trim()
            .to_owned()
    }
}

/// Sends the stand-ins one request and waits until they sent what it asks for.
fn signal(
    requests: &mpsc::Sender<Request>,
    shared: &Mutex<Shared>,
    what: &str,
    request: impl FnOnce(mpsc::SyncSender<()>) -> Request,
) {
    let (sent, done) = mpsc::sync_channel(1);
    requests
        .send(request(sent))
        .expect("the power service stand-ins are gone");
    let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
    loop {
        match done.recv_timeout(Duration::from_millis(10)) {
            Ok(()) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(failure) = &shared.lock().unwrap().failure {
                    panic!("the power service stand-ins stopped answering: {failure}");
                }
                panic!("the power service stand-ins dropped a {what}");
            }
        }
        assert!(
            !seeddesk_test_seal::hang_guard::passed(guard),
            "the power service stand-ins never sent {what}"
        );
    }
}

pub(super) struct DelayWatch(Arc<Mutex<Shared>>);

impl DelayWatch {
    /// Waits until the broker releases sleep delay `serial` (closing its pipe) or `bound` expires;
    /// returns whether it was released.
    pub(super) fn await_released(&self, serial: u64, bound: &impl seeddesk_wait::Bound) -> bool {
        let read = self
            .0
            .lock()
            .unwrap()
            .inhibitors
            .iter()
            .find(|(inhibitor, _)| {
                inhibitor.serial == serial && inhibitor.what == "sleep" && inhibitor.mode == "delay"
            })
            .map(|(_, read)| read.try_clone().expect("hold an inhibitor's pipe"));
        read.is_some_and(|read| {
            seeddesk_wait::ready(&read, seeddesk_wait::Interest::Readable, bound)
                .expect("wait on an inhibitor's pipe")
        })
    }

    pub(super) fn delay_held(&self, serial: u64) -> Option<bool> {
        self.0
            .lock()
            .unwrap()
            .inhibitors
            .iter()
            .find(|(inhibitor, _)| {
                inhibitor.serial == serial && inhibitor.what == "sleep" && inhibitor.mode == "delay"
            })
            .map(|(_, read)| still_held(read))
    }
}

impl Drop for PowerServices {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // End any outstanding socket write before joining the service thread.
        let _ = self.daemon.0.kill();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Owns the daemon from its first successful spawn, including failures while
/// connecting or taking the service names. This bus activates no children.
struct ServiceBus(Child);

impl Drop for ServiceBus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Taking a name is fixture setup, so a broken bus fails on the harness hang
/// guard even though the session's behaviour clock is stopped.
fn await_startup_reply(connection: &mut Connection, serial: u32, name: &str) -> Result<Message> {
    let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
    loop {
        connection.flush()?;
        for message in connection.receive()? {
            if message.reply_serial == Some(serial) {
                ensure!(
                    message.kind == MessageKind::MethodReturn,
                    "the session's system bus refused the name {name}: {:?}",
                    message.error_name
                );
                return Ok(message);
            }
        }
        ensure!(
            !connection.is_closed(),
            "the session's system bus closed while taking the name {name}"
        );
        ensure!(
            !seeddesk_test_seal::hang_guard::passed(guard),
            "the session's system bus never answered the request for {name}"
        );
        connection.wait(Some(STEP));
    }
}

/// Whether the write end of an inhibitor's pipe is still open somewhere: a
/// read end reports a hang-up only once every write end has been closed.
fn still_held(read: &OwnedFd) -> bool {
    let mut watched = libc::pollfd {
        fd: read.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one descriptor this stand-in holds; a zero timeout only looks.
    let ready = unsafe { libc::poll(&raw mut watched, 1, 0) };
    assert!(
        ready >= 0,
        "poll an inhibitor's pipe: {}",
        io::Error::last_os_error()
    );
    watched.revents & libc::POLLHUP == 0
}

/// A system bus that admits the test's own account, lets every connection own
/// and call anything, and names no service directory, so nothing on it is
/// ever activated.
fn bus_configuration(socket: &Path) -> String {
    format!(
        r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>system</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
        socket.display()
    )
}

fn serve(
    connection: &mut Connection,
    shared: &Mutex<Shared>,
    requests: &mpsc::Receiver<Request>,
    stop: &AtomicBool,
) -> Result<()> {
    let mut next_serial = 1;
    let mut login_requests = Vec::new();
    while !stop.load(Ordering::SeqCst) {
        let released = {
            let mut shared = shared.lock().unwrap();
            if shared.answers.defer_sleep_reply {
                Vec::new()
            } else {
                std::mem::take(&mut shared.deferred)
            }
        };
        for call in released {
            connection.send(sleep_answer(&call, &shared.lock().unwrap()))?;
        }
        let released = {
            let mut shared = shared.lock().unwrap();
            if shared.answers.held.is_empty() {
                std::mem::take(&mut shared.held_calls)
            } else {
                Vec::new()
            }
        };
        for call in released {
            if let Some(reply) = answer(&call, shared, &mut next_serial)? {
                connection.send(reply)?;
            }
        }
        while let Ok(request) = requests.try_recv() {
            match request {
                Request::PrepareForSleep(preparing, sent) => {
                    shared.lock().unwrap().preparing = preparing;
                    connection.send(
                        Message::signal(LOGIN_PATH, MANAGER, "PrepareForSleep")
                            .with_body(vec![Value::Bool(preparing)]),
                    )?;
                    flush_all(connection)?;
                    let _ = sent.send(());
                }
                Request::Login(member, sent) => {
                    login_requests.push((member, sent));
                }
                Request::Restart(sent) => {
                    for (method, arguments) in [
                        ("ReleaseName", vec![Value::Str(LOGIN.to_owned())]),
                        (
                            "RequestName",
                            vec![Value::Str(LOGIN.to_owned()), Value::Uint32(0)],
                        ),
                    ] {
                        connection.send(
                            Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, method)
                                .with_body(arguments),
                        )?;
                    }
                    flush_all(connection)?;
                    let _ = sent.send(());
                }
                Request::Manager(member, argument, sent) => {
                    connection.send(
                        Message::signal(LOGIN_PATH, MANAGER, member).with_body(vec![argument]),
                    )?;
                    flush_all(connection)?;
                    let _ = sent.send(());
                }
                Request::Profile(profile, sent) => {
                    shared.lock().unwrap().answers.profile = profile;
                    connection.send(
                        Message::signal(PROFILES_PATH, PROPERTIES_INTERFACE, "PropertiesChanged")
                            .with_body(vec![
                                Value::Str(PROFILES.to_owned()),
                                properties(&[(
                                    "ActiveProfile",
                                    Value::Str(profile.service_name().into()),
                                )]),
                                Value::Array {
                                    element: "s".into(),
                                    items: Vec::new(),
                                },
                            ]),
                    )?;
                    flush_all(connection)?;
                    let _ = sent.send(());
                }
            }
        }
        for call in connection.receive()? {
            if call.kind != MessageKind::MethodCall {
                continue;
            }
            if call.path.as_deref() == Some(LOGIN_PATH) {
                let method = call.member.clone().unwrap_or_default();
                let mut shared = shared.lock().unwrap();
                let held = shared.answers.held.contains(&method.as_str());
                *shared.calls.entry(method).or_default() += 1;
                if held {
                    shared.held_calls.push(call);
                    continue;
                }
            }
            let Some(reply) = answer(&call, shared, &mut next_serial)? else {
                continue;
            };
            if call.expects_reply() {
                connection.send(reply)?;
            }
        }
        // Wait for the monitor's initial SetLockedHint (sent after AddMatch) before emitting
        // Lock/Unlock signals.
        if !shared.lock().unwrap().locked_hints.is_empty() {
            for (member, sent) in login_requests.drain(..) {
                connection.send(Message::signal(LOGIN_OBJECT, SESSION, member))?;
                flush_all(connection)?;
                let _ = sent.send(());
            }
        }
        connection.flush()?;
        ensure!(
            !connection.is_closed(),
            "the session's system bus closed the stand-ins' connection"
        );
        connection.wait(Some(STEP));
    }
    Ok(())
}

#[cfg(test)]
#[path = "power_services_tests.rs"]
mod tests;

fn flush_all(connection: &mut Connection) -> Result<()> {
    let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
    connection.flush()?;
    while connection.wants_write() {
        ensure!(
            !seeddesk_test_seal::hang_guard::passed(guard),
            "the power service stand-ins never finished sending their reply"
        );
        connection.wait(Some(STEP));
        connection.flush()?;
    }
    Ok(())
}

fn sleep_answer(call: &Message, shared: &Shared) -> Message {
    match shared.answers.sleep_refusal {
        Some(error) => Message::error_to(call, error, "The fixture refused sleep"),
        None => Message::reply_to(call, Vec::new()),
    }
}

/// The sleep mode a logind call asks for or about, and whether it asks for it.
fn sleep_call(member: &str) -> Option<(crate::desktop_protocol::SleepMode, bool)> {
    use crate::desktop_protocol::SleepMode;
    Some(match member {
        "CanSuspend" => (SleepMode::Suspend, false),
        "CanHibernate" => (SleepMode::Hibernate, false),
        "CanSuspendThenHibernate" => (SleepMode::SuspendThenHibernate, false),
        "SuspendWithFlags" => (SleepMode::Suspend, true),
        "HibernateWithFlags" => (SleepMode::Hibernate, true),
        "SuspendThenHibernateWithFlags" => (SleepMode::SuspendThenHibernate, true),
        _ => return None,
    })
}

/// What logind does for the login's `SetBrightness`: the device's attribute
/// below the subsystem's tree takes the level in place, as the kernel's does.
fn set_brightness(shared: &mut Shared, call: &Message) -> Message {
    let [Value::Str(subsystem), Value::Str(name), Value::Uint32(level)] = call.body.as_slice()
    else {
        return Message::error_to(
            call,
            "org.freedesktop.DBus.Error.InvalidArgs",
            "SetBrightness takes a subsystem, a device and a level",
        );
    };
    let root = match subsystem.as_str() {
        "backlight" => &shared.backlights,
        "leds" => &shared.keyboard_leds,
        _ => {
            return Message::error_to(
                call,
                "org.freedesktop.DBus.Error.InvalidArgs",
                "Subsystem type not supported",
            )
        }
    };
    if name.is_empty() || name == "." || name == ".." || name.contains('/') {
        return Message::error_to(
            call,
            "org.freedesktop.DBus.Error.InvalidArgs",
            "Invalid device name",
        );
    }
    let device = root.join(name);
    let maximum = fs::read_to_string(device.join("max_brightness"))
        .ok()
        .and_then(|maximum| maximum.trim().parse::<u32>().ok());
    if maximum.is_none_or(|maximum| *level > maximum) {
        return Message::error_to(
            call,
            "org.freedesktop.DBus.Error.Failed",
            "Failed to write brightness",
        );
    }
    shared
        .brightness_requests
        .push((subsystem.clone(), name.clone(), *level));
    // atomic-write: exempt the stand-in models the kernel attribute logind writes in place.
    let written = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(device.join("brightness"))
        .and_then(|mut attribute| writeln!(attribute, "{level}"));
    match written {
        Ok(()) => Message::reply_to(call, Vec::new()),
        Err(_) => Message::error_to(
            call,
            "org.freedesktop.DBus.Error.Failed",
            "Failed to write brightness",
        ),
    }
}

/// The answer to one call made to logind or UPower, or none yet for a sleep
/// request whose answer the test holds back.
fn answer(
    call: &Message,
    shared: &Mutex<Shared>,
    next_serial: &mut u64,
) -> Result<Option<Message>> {
    let path = call.path.as_deref().unwrap_or_default();
    let interface = call.interface.as_deref().unwrap_or_default();
    let member = call.member.as_deref().unwrap_or_default();
    let mut shared = shared.lock().unwrap();
    if path == LOGIN_PATH && interface == MANAGER {
        if let Some((mode, request)) = sleep_call(member) {
            if !request {
                let answer = match mode {
                    _ if shared.answers.sleep_blocked => "challenge",
                    crate::desktop_protocol::SleepMode::Suspend => "yes",
                    _ => shared.answers.hibernation,
                };
                return Ok(Some(Message::reply_to(
                    call,
                    vec![Value::Str(answer.to_owned())],
                )));
            }
            let flags = match call.body.as_slice() {
                [Value::Uint64(flags)] => *flags,
                _ => u64::MAX,
            };
            shared.suspends.push(flags);
            shared.sleep_modes.push(mode);
            if shared.answers.defer_sleep_reply {
                shared.deferred.push(call.clone());
                return Ok(None);
            }
            return Ok(Some(sleep_answer(call, &shared)));
        }
    }
    Ok(Some(match (path, interface, member) {
        (LOGIN_PATH, MANAGER, "Inhibit") => {
            let [Value::Str(what), _, _, Value::Str(mode)] = call.body.as_slice() else {
                return Ok(Some(Message::error_to(
                    call,
                    "org.freedesktop.DBus.Error.InvalidArgs",
                    "Inhibit takes what, who, why and mode",
                )));
            };
            let mut ends = [0; 2];
            // SAFETY: `ends` has room for the two descriptors pipe2 writes.
            let made =
                unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) };
            ensure!(
                made == 0,
                "an inhibitor's pipe: {}",
                io::Error::last_os_error()
            );
            // SAFETY: pipe2 returned these two new descriptors.
            let (read, write) =
                unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
            let serial = *next_serial;
            *next_serial += 1;
            shared.inhibitors.push((
                Inhibitor {
                    serial,
                    what: what.clone(),
                    mode: mode.clone(),
                },
                read,
            ));
            let mut reply = Message::reply_to(call, Vec::new());
            let descriptor = reply.attach_unix_fd(write)?;
            reply.body = vec![descriptor];
            reply
        }
        (LOGIN_PATH, MANAGER, "GetSession") => match call.body.as_slice() {
            [Value::Str(id)] if id == LOGIN_ID => {
                Message::reply_to(call, vec![Value::ObjectPath(LOGIN_OBJECT.to_owned())])
            }
            _ => Message::error_to(
                call,
                "org.freedesktop.login1.NoSuchSession",
                "logind keeps no such session",
            ),
        },
        (LOGIN_PATH, MANAGER, "ListSessions") => {
            let uid = unsafe { libc::geteuid() };
            let login = |id: &str, uid: u32, seat: &str| {
                Value::Struct(vec![
                    Value::Str(id.to_owned()),
                    Value::Uint32(uid),
                    Value::Str("person".to_owned()),
                    Value::Str(seat.to_owned()),
                    Value::ObjectPath(format!("/org/freedesktop/login1/session/{id}")),
                ])
            };
            Message::reply_to(
                call,
                vec![Value::Array {
                    element: "(susso)".to_owned(),
                    items: std::iter::once(login(LOGIN_ID, uid, "seat0"))
                        .chain(OTHERS.iter().map(|(id, other_account, seat)| {
                            login(id, if *other_account { uid + 1 } else { uid }, seat)
                        }))
                        .collect(),
                }],
            )
        }
        (other, SESSION, "Lock")
            if OTHERS.iter().any(|(id, ..)| {
                other.strip_prefix("/org/freedesktop/login1/session/") == Some(*id)
            }) =>
        {
            let id = other.rsplit('/').next().unwrap_or_default().to_owned();
            shared.others_locked.push(id);
            Message::reply_to(call, Vec::new())
        }
        (LOGIN_OBJECT, SESSION, "SetBrightness") => set_brightness(&mut shared, call),
        (LOGIN_OBJECT, SESSION, "SetLockedHint") => match call.body.as_slice() {
            [Value::Bool(locked)] => {
                shared.locked_hints.push(*locked);
                Message::reply_to(call, Vec::new())
            }
            _ => Message::error_to(
                call,
                "org.freedesktop.DBus.Error.InvalidArgs",
                "SetLockedHint takes whether the session is locked",
            ),
        },
        (GREETER_SEAT, DISPLAY_MANAGER_SEAT, "SwitchToGreeter") => {
            shared.greeter_switches += 1;
            Message::reply_to(call, Vec::new())
        }
        (LOGIN_PATH, MANAGER, "ListInhibitors") => Message::reply_to(
            call,
            vec![Value::Array {
                element: "(ssssuu)".to_owned(),
                items: Vec::new(),
            }],
        ),
        (LOGIN_PATH, INTROSPECTABLE_INTERFACE, "Introspect") => Message::reply_to(
            call,
            vec![Value::Str(
                "<node><interface name=\"org.freedesktop.login1.Manager\">\
                 <method name=\"SuspendWithFlags\"><arg type=\"t\" direction=\"in\"/></method>\
                 <method name=\"HibernateWithFlags\"><arg type=\"t\" direction=\"in\"/></method>\
                 <method name=\"SuspendThenHibernateWithFlags\"><arg type=\"t\" direction=\"in\"/></method>\
                 </interface></node>"
                    .to_owned(),
            )],
        ),
        (LOGIN_PATH, PROPERTIES_INTERFACE, "GetAll") => Message::reply_to(
            call,
            vec![properties(&[
                ("LidClosed", Value::Bool(false)),
                ("Docked", Value::Bool(false)),
                ("PreparingForSleep", Value::Bool(shared.preparing)),
                (
                    "BlockInhibited",
                    Value::Str(if shared.answers.sleep_blocked {
                        "shutdown:sleep".to_owned()
                    } else {
                        String::new()
                    }),
                ),
            ])],
        ),
        (UPOWER_PATH, PROPERTIES_INTERFACE, "GetAll") => Message::reply_to(
            call,
            vec![properties(&[(
                "OnBattery",
                Value::Bool(shared.answers.on_battery),
            )])],
        ),
        (DISPLAY_DEVICE, PROPERTIES_INTERFACE, "GetAll")
            if call.body.first().and_then(Value::as_str) == Some(UPOWER_DEVICE) =>
        {
            Message::reply_to(
                call,
                vec![properties(&[
                    ("IsPresent", Value::Bool(true)),
                    ("Percentage", Value::Double(shared.answers.percentage)),
                    ("WarningLevel", Value::Uint32(1)),
                    (
                        "State",
                        Value::Uint32(if shared.answers.on_battery { 2 } else { 1 }),
                    ),
                ])],
            )
        }
        (UPOWER_PATH, UPOWER, "GetCriticalAction") => {
            Message::reply_to(call, vec![Value::Str("PowerOff".to_owned())])
        }
        (PROFILES_PATH, PROPERTIES_INTERFACE, "GetAll")
            if call.body.first().and_then(Value::as_str) == Some(PROFILES) =>
        {
            Message::reply_to(call, vec![properties(&[
                ("Profiles", Value::Array { element: "a{sv}".into(), items: ["power-saver", "balanced", "performance"].into_iter().map(|profile| properties(&[("Profile", Value::Str(profile.into()))])).collect() }),
                ("ActiveProfile", Value::Str(shared.answers.profile.service_name().into())),
                ("PerformanceDegraded", Value::Str(String::new())),
                ("ActiveProfileHolds", Value::Array { element: "a{sv}".into(), items: Vec::new() }),
            ])])
        }
        (PROFILES_PATH, PROPERTIES_INTERFACE, "Set") => {
            match call.body.as_slice() {
                [Value::Str(interface), Value::Str(property), Value::Variant(value)]
                    if interface == PROFILES && property == "ActiveProfile" =>
                {
                    let profile = value.as_str().and_then(crate::desktop_protocol::PowerProfile::from_service_name);
                    if let Some(profile) = profile {
                        shared.answers.profile = profile;
                        shared.profile_choices.push(profile);
                        Message::reply_to(call, Vec::new())
                    } else {
                        Message::error_to(call, "org.freedesktop.DBus.Error.InvalidArgs", "Unknown power profile")
                    }
                }
                _ => Message::error_to(call, "org.freedesktop.DBus.Error.InvalidArgs", "Set takes the profile interface, ActiveProfile and a string variant"),
            }
        }
        _ => Message::error_to(
            call,
            "org.freedesktop.DBus.Error.UnknownMethod",
            &format!("the power service stand-ins do not answer {interface}.{member} at {path}"),
        ),
    }))
}

fn properties(entries: &[(&str, Value)]) -> Value {
    Value::Array {
        element: "{sv}".to_owned(),
        items: entries
            .iter()
            .map(|(name, value)| {
                Value::DictEntry(
                    Box::new(Value::Str((*name).to_owned())),
                    Box::new(Value::Variant(Box::new(value.clone()))),
                )
            })
            .collect(),
    }
}
