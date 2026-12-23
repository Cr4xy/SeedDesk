//! A desktop generation's whole lifecycle under the harness: the first one a
//! headless session starts, one the broker brings back after a failure, and
//! every candidate a reload tries, with the bundles a reload takes them from.
//!
//! A live broker starts each of them through the same path: it drops to the
//! desktop user, joins its own mount namespace and the login session's
//! control group, clears the environment, and bounds the whole replacement by
//! half the service manager's watchdog, which it pings as it goes. A headless
//! session is a sealed test (`seeddesk_test_seal`): it already runs as the
//! desktop user, alone in namespaces of its own, where there is no group to
//! drop, no namespace to join and no service manager to answer. What it gives
//! the broker instead is [`SessionHarness`], carried by the session's
//! [`ApplicationSession`] and by nothing a machine's broker is built with:
//!
//! - the generation's programs use the account broker's ordinary child route,
//!   and every generation is started
//!   with the session's homes and, above all, its clock
//!   ([`SessionHarness::prepare_generation`]) — a generation the broker
//!   restarted or reloaded with a cleared environment would read real time;
//! - the watchdog interval is the managed service's own, and each ping is
//!   counted rather than sent ([`SessionHarness::service_watchdog_interval`]);
//! - the fault the fault-injection broker injects is chosen for the session
//!   ([`HeadlessStart::fault`]) rather than read from the process's
//!   environment, which one test process shares between many sessions;
//! - in a session that asks for X servers, a launch's server is the
//!   checkout's pinned build, started through a launcher with no privilege
//!   to drop, and its window manager is named by the broker itself
//!   (`x_server.rs`);
//! - the VT in front is the one the test switched to
//!   ([`HeadlessSession::switch_away`]), not the machine's: the session owns
//!   no VT, and the one the machine has in front is the person's;
//! - in a session that asks for the machine's power services, the broker's
//!   power monitor talks to the logind and UPower stand-ins on the session's
//!   own system bus and reads the session's own backlight tree
//!   (`power_services.rs`), where a live broker reads the machine's system
//!   bus socket and `/sys/class/backlight`.
//!
//! A reload takes its candidate from the session's generation catalog, which
//! is the session's own directory: [`HeadlessSession::stage_generation`]
//! publishes a bundle there exactly as the controller lays one out — the
//! fault-injection generation, with bytes appended to give it a content
//! address of its own while it reports the same build, and beside it a
//! stand-in for every application artifact the bundle must carry, each
//! answering the build it is asked for and running nothing.
//! [`HeadlessSession::select_canonical`] points the canonical reference at a
//! bundle, and `Super+W` does the rest through the broker's own snapshot,
//! handshake, migration and commit.

use super::*;
use crate::compositor::application_x_server_waits::{XServerWait, XServerWaitsObserver};
use crate::desktop_protocol::{RepositoryCatalog, REPOSITORY_CATALOG_ARTIFACT};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicI32, AtomicU64};

/// The watchdog interval the managed service is given (`WatchdogSec=30s`),
/// of which the broker takes half as the longest one transaction may hold
/// its loop.
pub(in crate::compositor) const SERVICE_WATCHDOG_INTERVAL: Duration = Duration::from_secs(30);

type OutputClearObserver = Box<dyn FnOnce(&WaylandState) + Send>;
type PowerChangedObserver = Box<dyn FnOnce() + Send>;
type XWindowManagerObserver = Box<dyn FnOnce(&Arc<XServerWait>, XServerWaitsObserver) + Send>;

pub(super) const SOUNDS_PLAYED: &str = "sounds-played.jsonl";

pub(in crate::compositor) struct SessionHarness {
    pub(in crate::compositor) broker_credentials:
        Option<crate::broker_credentials::BrokerCredentials>,
    root: PathBuf,
    clock: PathBuf,
    /// Where every generation of the session writes its standard error, when
    /// the test reads it; otherwise it goes to the test's own.
    generation_log: Option<PathBuf>,
    watchdog_pings: AtomicU64,
    sounds: Option<PathBuf>,
    fault: Option<String>,
    /// The pinned X server the session's launches are given one of, when
    /// its test asked for X servers (`x_server.rs`).
    pub(super) x_server: Option<PathBuf>,
    active_vt: AtomicI32,
    /// Explicitly enabled deterministic pixels for a scenario's capture paths.
    pub(in crate::compositor) capture: super::virtual_capture::VirtualCapture,
    power_services: Option<super::power_services::ServicePaths>,
    before_output_clear: Mutex<Option<OutputClearObserver>>,
    before_power_changed: Mutex<Option<PowerChangedObserver>>,
    before_x_window_manager: Mutex<Option<XWindowManagerObserver>>,
}

impl std::fmt::Debug for SessionHarness {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SessionHarness")
            .field("root", &self.root)
            .field("fault", &self.fault)
            .finish_non_exhaustive()
    }
}

impl SessionHarness {
    pub(super) fn new(
        root: &Path,
        clock: &Path,
        capture_logs: bool,
        fault: Option<String>,
        x_server: Option<PathBuf>,
        record_sounds: bool,
        power_services: Option<super::power_services::ServicePaths>,
    ) -> Self {
        Self {
            broker_credentials: None,
            root: root.to_path_buf(),
            clock: clock.to_path_buf(),
            generation_log: capture_logs.then(|| root.join("generation.log")),
            watchdog_pings: AtomicU64::new(0),
            sounds: record_sounds.then(|| root.join(SOUNDS_PLAYED)),
            fault,
            x_server,
            active_vt: AtomicI32::new(compositor_vt()),
            capture: super::virtual_capture::VirtualCapture::default(),
            power_services,
            before_output_clear: Mutex::new(None),
            before_power_changed: Mutex::new(None),
            before_x_window_manager: Mutex::new(None),
        }
    }

    /// System bus socket for the power monitor, backlight tree, and display manager seat when
    /// configured; otherwise None.
    pub(in crate::compositor) fn power_services(
        &self,
    ) -> Option<&super::power_services::ServicePaths> {
        self.power_services.as_ref()
    }

    /// Observe the next virtual output clear before it finishes. The broker
    /// remains inside its real power operation while the observer synchronizes
    /// with the service thread; no generation or power policy is replaced.
    pub(super) fn on_next_output_clear(
        &self,
        observe: impl FnOnce(&WaylandState) + Send + 'static,
    ) {
        let previous = self
            .before_output_clear
            .lock()
            .unwrap()
            .replace(Box::new(observe));
        assert!(
            previous.is_none(),
            "the previous output-clear observation was never reached"
        );
    }

    pub(in crate::compositor) fn before_output_clear(&self, state: &WaylandState) {
        let observe = self.before_output_clear.lock().unwrap().take();
        if let Some(observe) = observe {
            observe(state);
        }
    }

    /// Act at the next power poll that tells the generation the power state changed, after it read
    /// the power services and before the event is handed over: what the services do from here on,
    /// the poll meets while it talks to the generation.
    pub(super) fn on_next_power_changed(&self, act: impl FnOnce() + Send + 'static) {
        let previous = self
            .before_power_changed
            .lock()
            .unwrap()
            .replace(Box::new(act));
        assert!(
            previous.is_none(),
            "the previous power-change observation was never reached"
        );
    }

    pub(in crate::compositor) fn before_power_changed(&self) {
        let act = self.before_power_changed.lock().unwrap().take();
        if let Some(act) = act {
            act();
        }
    }

    /// Observe the next X server whose window manager starts, after the
    /// watcher took its waits and before the manager's first request: what
    /// the server does from here on, the manager meets while it starts.
    pub(super) fn on_next_x_window_manager(
        &self,
        observe: impl FnOnce(&Arc<XServerWait>, XServerWaitsObserver) + Send + 'static,
    ) {
        let previous = self
            .before_x_window_manager
            .lock()
            .unwrap()
            .replace(Box::new(observe));
        assert!(
            previous.is_none(),
            "the previous X window manager observation was never reached"
        );
    }

    pub(in crate::compositor) fn before_x_window_manager(
        &self,
        server: &Arc<XServerWait>,
        observer: XServerWaitsObserver,
    ) {
        let observe = self.before_x_window_manager.lock().unwrap().take();
        if let Some(observe) = observe {
            observe(server, observer);
        }
    }

    /// Sets generation homes, clock, and empty config path atop the broker's cleared env without a
    /// process-facts socket.
    /// Needs no own seal because it inherits the sealed test process's namespaces, /run, /proc, and
    /// withheld dirs.
    pub(in crate::compositor) fn prepare_generation(&self, command: &mut Command) {
        self.generation_environment(command);
        if let Some(sounds) = &self.sounds {
            command.env("SEEDDESK_TEST_SOUNDS_PLAYED", sounds);
        }
        if let Some(log) = &self.generation_log {
            let file = File::options()
                .create(true)
                .append(true)
                .open(log)
                .expect("open the generation's captured log");
            command.stderr(file);
        }
    }

    /// The homes, the clock and the empty configuration path a generation of
    /// the session is told, which a program's private bus is told as well so
    /// that every service it activates reads the session's clock.
    pub(in crate::compositor) fn generation_environment(&self, command: &mut Command) {
        let root = &self.root;
        let config_dirs = root.join("config-dirs");
        fs::create_dir_all(&config_dirs).expect("create the generation's empty configuration path");
        // No addressable drives or live audio/video devices by default. Tests
        // of host policy populate this tree; the collectors still perform the
        // real census, watches, and checks without observing the test host.
        let host_kernel = root.join("host-kernel");
        fs::create_dir_all(host_kernel.join("sys/block"))
            .expect("create the generation's host-policy fixture");
        fs::create_dir_all(host_kernel.join("dev"))
            .expect("create the generation's open-devices fixture");
        // An installed power policy by default. The real collector reads this
        // session's files, never the machine's setup.
        let host_power = root.join("host-power");
        if !host_power.exists() {
            // SAFETY: geteuid reads the sealed test's desktop identity.
            let uid = unsafe { libc::geteuid() };
            for path in [
                crate::locations::HOST_POWER_CONFIGURATION_RELATIVE_PATH,
                crate::locations::HOST_POWER_ATOMIC_FILE_RELATIVE_PATH,
                crate::locations::HOST_POWER_LOCK_CONTEXT_RELATIVE_PATH,
                crate::locations::HOST_POWER_POLKIT_RULE_RELATIVE_PATH,
            ] {
                let target = host_power.join(path);
                fs::create_dir_all(target.parent().unwrap()).unwrap();
                let bytes = if path.ends_with(".json") {
                    format!("{{\"version\":1,\"user\":\"fixture\",\"uid\":{uid}}}")
                } else {
                    String::new()
                };
                seeddesk_atomic_file::write(&target, bytes.as_bytes()).unwrap();
                fs::set_permissions(target, fs::Permissions::from_mode(0o644)).unwrap();
            }
        }
        // An available fixed service by default, independent of the host's
        // package installation. A test may replace this document to exercise
        // unavailable/repaired host setup through the real warning collector.
        let privileged_ready = root.join("privileged-service-ready");
        if !privileged_ready.exists() {
            seeddesk_atomic_file::write(&privileged_ready, b"1\n").unwrap();
        }
        command
            // This test runtime has no installed asset tree. Checked binaries
            // use the shared loader's explicit development source route.
            .env_remove(seeddesk_ui::text_layout::fonts::FONT_DIRECTORY_ENV)
            .env("SEEDDESK_HARNESS_CLOCK", &self.clock)
            .env("SEEDDESK_RUNTIME_LAYOUT", "account-v1")
            .env("SEEDDESK_TEST_RUNTIME_HOME", root.join("home"))
            .env("SEEDDESK_TEST_RUNTIME_DIRECTORY", root.join("runtime"))
            .env(
                "SEEDDESK_TEST_HOST_KEYBOARD",
                root.join("host-keyboard.json"),
            )
            // A session without a fixture advertises no locale or SSH agent.
            .env(
                "SEEDDESK_TEST_LOGIN_ENVIRONMENT",
                root.join("config/login-environment"),
            )
            .env("SEEDDESK_TEST_DESKTOP_STATE", root.join("desktop.json"))
            .env("SEEDDESK_TEST_HOST_KERNEL_ROOT", host_kernel)
            .env("SEEDDESK_TEST_HOST_POWER_ROOT", host_power)
            .env("SEEDDESK_TEST_PRIVILEGED_SERVICE_READY", privileged_ready)
            .env("HOME", root.join("home"))
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_CONFIG_DIRS", config_dirs)
            .env("XDG_STATE_HOME", root.join("state"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_RUNTIME_DIR", root.join("runtime"))
            .env("SEEDDESK_GENERATION_CONTROL", "")
            .env("RUST_BACKTRACE", "1");
    }

    /// Half the managed service's watchdog interval, as `WATCHDOG_USEC`
    /// gives it a live broker.
    pub(in crate::compositor) fn service_watchdog_interval(&self) -> Duration {
        SERVICE_WATCHDOG_INTERVAL / 2
    }

    pub(in crate::compositor) fn service_watchdog_pinged(&self) {
        self.watchdog_pings.fetch_add(1, Ordering::SeqCst);
    }

    pub(in crate::compositor) fn fault(&self) -> Option<String> {
        self.fault.clone()
    }

    pub(in crate::compositor) fn active_vt(&self) -> i32 {
        self.active_vt.load(Ordering::SeqCst)
    }

    /// Resolves the launch for delegated_pid via bus when the caller is the test process itself,
    /// since it belongs to no launch tree.
    /// Live programs and other processes are left to their own process tree.
    pub(in crate::compositor) fn bus_caller(
        &self,
        delegated_pid: u32,
        bus: &ApplicationConnectionIdentity,
    ) -> Option<ApplicationConnectionIdentity> {
        (delegated_pid == std::process::id()).then(|| bus.clone())
    }

    pub(super) fn switch_to(&self, vt: i32) {
        self.active_vt.store(vt, Ordering::SeqCst);
    }

    pub(super) fn watchdog_pings(&self) -> u64 {
        self.watchdog_pings.load(Ordering::SeqCst)
    }
}

/// Process-global JSON-lines log buffer installed once, capturing events from every broker thread
/// (loop, snapshot worker, credential check).
static BROKER_LOG: std::sync::OnceLock<Arc<seeddesk_wait::Shared<Vec<u8>>>> =
    std::sync::OnceLock::new();

pub(super) fn capture_broker_log() {
    BROKER_LOG.get_or_init(|| {
        let buffer = Arc::new(seeddesk_wait::Shared::new(Vec::new()));
        let writer = Arc::clone(&buffer);
        let subscriber = tracing_subscriber::fmt()
            .json()
            .flatten_event(true)
            // The formatter's own clock is the machine's, which no test owns,
            // and nothing here reads when an event was logged.
            .without_time()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || CapturedLog(Arc::clone(&writer)))
            .finish();
        tracing::subscriber::set_global_default(subscriber)
            .expect("a headless session capturing its logs is the process's first subscriber");
        buffer
    });
}

/// Waits until the broker logs event or bound expires, waking on every logged line.
/// Safe for a watcher thread to call while the test thread runs inside a broker loop turn.
pub(super) fn await_broker_log(event: &str, bound: &impl seeddesk_wait::Bound) -> bool {
    let Some(buffer) = BROKER_LOG.get() else {
        return false;
    };
    let needle = format!("\"event\":\"{event}\"");
    buffer
        .wait_until(bound, |log| String::from_utf8_lossy(log).contains(&needle))
        .is_some()
}

struct CapturedLog(Arc<seeddesk_wait::Shared<Vec<u8>>>);

impl io::Write for CapturedLog {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(|log| log.extend_from_slice(bytes));
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Differentiates a staged bundle from the fault-injection build by appending bytes to the desktop
/// binary and app stand-ins.
/// Changes content addresses while keeping the reported build identity unchanged.
#[derive(Clone, Copy, Debug)]
pub(super) struct Bundle {
    pub(super) desktop: &'static str,
    pub(super) applications: &'static str,
}

pub(super) fn answer(response: &GenerationControlResponse) -> serde_json::Value {
    serde_json::to_value(response).expect("a generation-control answer")
}

impl HeadlessSession {
    pub(super) fn harness(&self) -> &SessionHarness {
        self.runtime
            .application_session
            .harness
            .as_deref()
            .expect("a headless session carries its harness")
    }

    /// Every event of the given name the test process's broker logged, with
    /// its fields, in order. Only a session started with
    /// [`HeadlessStart::capture_logs`] has them.
    pub(super) fn logged(&self, event: &str) -> Vec<serde_json::Value> {
        self.broker_log()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|line| line["event"] == event)
            .collect()
    }

    /// Everything the broker logged, and everything every generation of the
    /// session wrote to its standard error, as the text a person reading the
    /// journal would read.
    pub(super) fn captured_logs(&self) -> String {
        let generation = fs::read(self.directory().join("generation.log")).unwrap_or_default();
        format!(
            "{}\n{}",
            self.broker_log(),
            String::from_utf8_lossy(&generation)
        )
    }

    fn broker_log(&self) -> String {
        let buffer = BROKER_LOG
            .get()
            .expect("the session was started with HeadlessStart::capture_logs");
        String::from_utf8_lossy(&buffer.lock()).into_owned()
    }

    /// Publishes a deterministic generation bundle (fault-injection desktop plus bundle.desktop,
    /// stamped app stand-ins, and catalog script) and returns its content address.
    /// Stand-ins run nothing; identical Bundle inputs produce the same bundle.
    pub(super) fn stage_generation(&self, bundle: Bundle) -> String {
        let mut desktop = fs::read(generation_executable().expect("the generation"))
            .expect("read the fault-injection generation");
        desktop.extend_from_slice(bundle.desktop.as_bytes());
        self.stage(&desktop, bundle.applications)
    }

    /// Publishes a bundle exactly as [`HeadlessSession::stage_generation`]
    /// does, whose desktop is the program at `program` rather than a
    /// generation: a bundle nothing is wrong with but what it runs.
    pub(super) fn stage_program_as_generation(&self, program: &str) -> String {
        self.stage(&fs::read(program).expect("read the program"), "")
    }

    fn stage(&self, desktop: &[u8], application_marker: &str) -> String {
        let manifest = &self.runtime.wayland.desktop.manifest;
        let build = manifest.build_id.clone();
        // The generation's own catalog: what the person installed beside it
        // is laid over whatever a bundle brings, and is no part of one.
        let catalog = RepositoryCatalog {
            build_id: build.clone(),
            ..self.runtime.generation_repository_catalog.clone()
        };
        let mut artifacts = manifest
            .applications
            .iter()
            .filter_map(|spec| match &spec.source {
                ApplicationSource::Bundled { artifact } => {
                    Some((artifact.clone(), application_stand_in(&build, "")))
                }
                ApplicationSource::System { .. } => None,
            })
            .collect::<BTreeMap<_, _>>();
        for application in &catalog.applications {
            artifacts.insert(
                application.artifact.clone(),
                application_stand_in(&build, application_marker),
            );
        }
        artifacts.insert(
            REPOSITORY_CATALOG_ARTIFACT.to_owned(),
            catalog_stand_in(&catalog).into_bytes(),
        );

        let root = self.directory();
        let staging = tempfile::Builder::new()
            .prefix("staging-")
            .tempdir_in(root)
            .expect("a directory to stage a generation bundle in");
        let applications = staging.path().join("applications");
        fs::create_dir(&applications).expect("the bundle's application directory");
        let mut entries = BTreeMap::new();
        entries.insert(
            DESKTOP_BUNDLE_ENTRY.to_owned(),
            write_executable(&staging.path().join(DESKTOP_BUNDLE_ENTRY), desktop),
        );
        let renderer = application_stand_in(&build, "");
        entries.insert(
            RENDERER_BUNDLE_ENTRY.to_owned(),
            write_executable(&staging.path().join(RENDERER_BUNDLE_ENTRY), &renderer),
        );
        for (artifact, contents) in &artifacts {
            entries.insert(
                crate::generation_bundle::application_bundle_entry(artifact),
                write_executable(&applications.join(artifact), contents),
            );
        }
        let id = generation_content_id(entries).expect("the bundle's content address");
        let published = root.join(&id);
        if !published.exists() {
            fs::rename(staging.keep(), &published).expect("publish the staged bundle");
        }
        id
    }

    /// Points the canonical reference — what `Super+W` reloads — at the
    /// bundle `id`.
    pub(super) fn select_canonical(&self, id: &str) {
        self.write_canonical_reference(&format!("{id}\n"));
    }

    pub(super) fn write_canonical_reference(&self, contents: &str) {
        seeddesk_atomic_file::write(self.directory().join("canonical"), contents)
            .expect("write the canonical reference");
    }

    /// Replaces the bytes of `entry` in the published bundle `id` — its
    /// desktop, or `applications/<artifact>` — with another program's, as
    /// something that damaged the bundle after it was published would.
    pub(super) fn damage_bundle(&self, id: &str, entry: &str) {
        let path = self.directory().join(id).join(entry);
        let other = fs::read("/bin/false").expect("read another program");
        seeddesk_atomic_file::write(&path, other).expect("damage the published bundle");
    }

    pub(super) fn press_reload(&mut self) {
        self.chord(&[keys::LEFT_META], keys::W);
        self.wait_for_reload();
    }

    /// Waits until no reload is armed or being prepared: the snapshot of its
    /// candidate is copied on a thread of its own, and the loop commits or
    /// refuses it on the turn after.
    pub(super) fn wait_for_reload(&mut self) {
        self.wait_for("the reload to be decided", |session| {
            session.runtime.reload_pending.is_none() && session.runtime.reload_preparing.is_none()
        });
    }

    /// Asks the broker to activate the bundle `id` as the controller's
    /// `activate-bundle` does — the request as the broker's loop receives it
    /// from its generation-control socket — and answers what it replied.
    pub(super) fn activate_bundle(&mut self, id: &str) -> serde_json::Value {
        let replies = self.request_activation(id);
        let mut reply = None;
        self.wait_for("the broker to answer the activation", |_| {
            reply = replies.try_recv().ok();
            reply.is_some()
        });
        answer(&reply.expect("an answered activation"))
    }

    pub(super) fn request_activation(
        &mut self,
        id: &str,
    ) -> mpsc::Receiver<GenerationControlResponse> {
        let (sender, replies) = mpsc::sync_channel(1);
        self.runtime.arm_generation_reload(
            GenerationTarget::Candidate(id.to_owned()),
            Some(ControlledReloadResponse {
                sender,
                lifecycle: Arc::new(std::sync::atomic::AtomicU8::new(CONTROL_RELOAD_PENDING)),
            }),
        );
        self.settle();
        replies
    }

    pub(super) fn confirm_active(&mut self, id: &str, token: &str) -> serde_json::Value {
        self.settle();
        answer(&self.runtime.confirm_active_generation(id, token))
    }

    pub(super) fn kill_generation(&mut self) {
        let generation = self.generation_process_id();
        // SAFETY: the generation is this test's own child, in this test's
        // own PID namespace.
        assert_eq!(
            unsafe { libc::kill(generation, libc::SIGKILL) },
            0,
            "kill the generation"
        );
    }

    /// Exhausts MAX_AUTOMATIC_DESKTOP_RECOVERIES by repeatedly killing the generation and letting
    /// each recovery commit.
    /// Leaves a live recovered worker whose next failure stops automatic recovery.
    pub(super) fn spend_automatic_recovery_budget(&mut self) {
        while self.runtime.desktop_recovery_state.attempts_in_burst()
            < MAX_AUTOMATIC_DESKTOP_RECOVERIES
        {
            let pid = self.generation_process_id();
            self.kill_generation();
            self.wait_for(
                "an automatic recovery worker to replace the killed one",
                |session| {
                    session.runtime.desktop_recovery.is_none()
                        && session.generation_failure().is_none()
                        && session.generation_process_id() != pid
                },
            );
        }
    }
}

impl HeadlessSession {
    /// Checks /proc/<pid>/environ for SEEDDESK_HARNESS_CLOCK to verify the broker did not launch
    /// the generation with a bare cleared env (which falls back to machine time).
    pub(super) fn generation_runs_on_the_harness_clock(&self) -> bool {
        let environment = fs::read(format!("/proc/{}/environ", self.generation_process_id()))
            .expect("read the generation's environment");
        let expected = format!("SEEDDESK_HARNESS_CLOCK={}", self.clock().path().display());
        environment
            .split(|byte| *byte == 0)
            .any(|entry| entry == expected.as_bytes())
    }
}

/// Whether a process of the test's PID namespace is still there to signal: a
/// process that ended and was reaped is not.
pub(super) fn process_exists(process: libc::pid_t) -> bool {
    // SAFETY: signal 0 only asks whether the process could be signalled.
    unsafe { libc::kill(process, 0) == 0 }
}

/// Creates a non-runnable app stand-in carrying build in its required build identity slot.
/// Appends marker after the image so differing markers produce distinct artifacts.
pub(super) fn application_stand_in(build: &str, marker: &str) -> Vec<u8> {
    let mut image = crate::build_identity::stamped_executable_image(build);
    image.extend_from_slice(marker.as_bytes());
    image
}

/// A script standing in for a bundle's catalog program: it answers the
/// catalog and runs nothing else. It reserves no build identity slot, so the
/// build its catalog names is its build.
fn catalog_stand_in(catalog: &RepositoryCatalog) -> String {
    format!(
        "#!/bin/sh\n# A headless session's stand-in: it answers its catalog and runs nothing.\n\
         case \"$1\" in\n  --seeddesk-app-catalog) cat <<'CATALOG'\n{}\nCATALOG\n  ;;\n  *) exit 2 ;;\nesac\n",
        serde_json::to_string(catalog).expect("a catalog document")
    )
}

/// Writes one executable of a bundle and answers what the bundle's content
/// address counts of it.
fn write_executable(path: &Path, contents: &[u8]) -> (u64, [u8; 32]) {
    seeddesk_atomic_file::write(path, contents).expect("write a bundle entry");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("make it executable");
    (
        u64::try_from(contents.len()).expect("a bundle entry's length"),
        Sha256::digest(contents).into(),
    )
}
