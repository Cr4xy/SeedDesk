//! Startup policy crosses the real generation, broker launch route, service
//! relay and durable store here. Commands stand in for applications: the test
//! records a launch and writes the result that its helper would publish. The
//! real launcher environment and D-Bus activation remain in the VM.

use super::bus_client::BusClient;
use super::generations::Bundle;
use super::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::*;
use crate::dbus::{Message, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};
use crate::desktop_protocol::LaunchActivationSource;
use serde_json::{json, Value as Json};

/// The application whose Startup Applications page asks the startup service.
const CONTROL: &str = "settings";
const COMPANION: &str = "a.seeddesk.HeadlessAutostart";
const NATIVE: &str = "01-native.desktop";
const DUPLICATE: &str = "02-duplicate.desktop";
const FAILED: &str = "03-failed.desktop";
const SCRIPT: &str = "04-script.desktop";
const UNKNOWN: &str = "05-unknown.desktop";
const RUNNING: &str = "06-running.desktop";
const DISABLED: &str = "07-disabled.desktop";
const INELIGIBLE: &str = "08-hidden.desktop";
const SERVICE: &str = "a.seeddesk.HeadlessAutostart.desktop";

/// Only fixture processes: a bus with no activatable services and one process
/// whose exact argv the production observer recognizes. Both are reaped even
/// if an assertion fails.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Companion {
    _directory: tempfile::TempDir,
    _daemon: ChildGuard,
    _owner: BusClient,
    _running: ChildGuard,
}

impl Companion {
    fn start() -> Self {
        let directory = tempfile::tempdir().expect("the companion fixture directory");
        let socket = PathBuf::from(format!("/run/user/{}/bus", unsafe { libc::getuid() }));
        let configuration = directory.path().join("bus.conf");
        seeddesk_atomic_file::write(
            &configuration,
            format!(
                "<busconfig><type>session</type><listen>unix:path={}</listen>\
             <auth>EXTERNAL</auth><policy context=\"default\">\
             <allow send_destination=\"*\"/><allow receive_sender=\"*\"/>\
             <allow own=\"*\"/></policy></busconfig>",
                socket.display()
            ),
        )
        .expect("the companion bus configuration");
        let mut daemon = ChildGuard(
            Command::new("/usr/bin/dbus-daemon")
                .args(["--nofork", "--nopidfile", "--print-address=1"])
                .arg(format!("--config-file={}", configuration.display()))
                .stdout(Stdio::piped())
                .spawn()
                .expect("start the fixture's private bus"),
        );
        super::private_bus::read_address(&mut daemon.0).expect("the companion bus is listening");
        let mut owner = BusClient::connect(&socket);
        assert_eq!(
            owner.call_ok(
                Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName")
                    .with_body(vec![Value::Str(COMPANION.into()), Value::Uint32(0)])
            ),
            vec![Value::Uint32(1)]
        );
        let running = ChildGuard(
            Command::new("/bin/cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .env("DISPLAY", ":77")
                .spawn()
                .expect("the companion-bound process stand-in"),
        );
        Self {
            _directory: directory,
            _daemon: daemon,
            _owner: owner,
            _running: running,
        }
    }
}

fn entry(name: &str, command: &str, extra: &str) -> String {
    format!("[Desktop Entry]\nType=Application\nName={name}\nExec={command}\n{extra}")
}

/// Copy binaries for distinct inodes so observer cannot confuse them with system utilities.
fn native_commands() -> tempfile::TempDir {
    let directory = tempfile::tempdir().expect("the startup command fixture directory");
    for name in ["true", "false"] {
        fs::copy(format!("/bin/{name}"), directory.path().join(name))
            .expect("copy the fixture's native executable");
    }
    directory
}

fn start(commands: &Path) -> HeadlessSession {
    let native = commands.join("true");
    let failed = commands.join("false");
    let mut start = HeadlessStart::default_display()
        .capture_logs()
        .application(StandIn::generation("desktop-autostart"))
        .application(StandIn::settings())
        .store(
            serde_json::to_vec(&json!({"schema": DESKTOP_STORE_SCHEMA,
            "displays": [], "generation": {"hidden_bars": [], "lock_after_seconds": 0,
                "autostart": {SCRIPT: "separate", DISABLED: "disabled"}}}))
            .unwrap(),
        );
    for (id, command, extra) in [
        (NATIVE, native.to_str().unwrap(), "NoDisplay=true\n"),
        (DUPLICATE, native.to_str().unwrap(), ""),
        (FAILED, failed.to_str().unwrap(), ""),
        (SCRIPT, "/bin/sh -c \"exit 0\"", "Path=/tmp\n"),
        (UNKNOWN, "/bin/sh -c \"exit 2\"", ""),
        (RUNNING, "/bin/cat", ""),
        (DISABLED, "/bin/echo disabled", ""),
        (INELIGIBLE, "/bin/echo hidden", "Hidden=true\n"),
        (SERVICE, "/bin/false", "DBusActivatable=true\n"),
    ] {
        start = start.config_file(format!("autostart/{id}"), entry(id, command, extra));
    }
    HeadlessSession::start_with(start)
}

/// Wait for the generation to consume its finite startup queue. This is a
/// positive completion barrier before any absence assertion, not a settle
/// duration. Only the manual clock moves the generation's scheduled wakes.
fn finish_startup(session: &mut HeadlessSession) {
    session.wait_for("the startup scan and launch queue to finish", |session| {
        session.advance(Duration::from_millis(200));
        let startup = &session.generation_state()["autostart"];
        startup["scanned"] == true && startup["pending"].as_array().is_some_and(Vec::is_empty)
    });
}

fn launches(session: &HeadlessSession) -> Vec<StartedLaunch> {
    session
        .launches()
        .iter()
        .filter_map(HeadlessLaunch::started)
        .filter(|launch| launch.application_id == "desktop-autostart")
        .cloned()
        .collect()
}

fn started_ids(session: &HeadlessSession) -> Vec<String> {
    launches(session)
        .iter()
        .map(|launch| {
            format!(
                "{}.desktop",
                launch
                    .service_context
                    .get("desktop_application")
                    .expect("the startup entry's identity")
            )
        })
        .collect()
}

fn open_control(session: &mut HeadlessSession) -> StartedLaunch {
    session.tap(keys::LEFT_META);
    session.type_text("settings");
    let target = session.start_menu_entry("Settings");
    session.click(target);
    session
        .launches()
        .iter()
        .filter_map(HeadlessLaunch::started)
        .find(|launch| launch.application_id == CONTROL)
        .expect("the menu launched Settings")
        .clone()
}

fn call(session: &mut HeadlessSession, control: &StartedLaunch, request: Json) -> Json {
    session.ask_desktop_service(control, &request)
}

fn query(session: &mut HeadlessSession, control: &StartedLaunch) -> Json {
    call(
        session,
        control,
        json!({"service":"autostart", "version":3, "operation":"query"}),
    )
}

fn scan(session: &mut HeadlessSession, control: &StartedLaunch, operation: &str) -> Json {
    let admitted = call(
        session,
        control,
        json!({"service":"autostart", "version":2, "operation":operation}),
    );
    assert_eq!(admitted["result"], "autostart_scan", "{admitted}");
    let reference = admitted["scan"]["reference"].clone();
    let mut completion = admitted["scan"].clone();
    session.wait_for("the requested startup inspection to complete", |session| {
        session.advance(Duration::from_millis(200));
        completion = call(
            session,
            control,
            json!({"service":"autostart", "version":2,
            "operation":"scan-result", "scan":reference}),
        )["scan"]
            .clone();
        completion["state"] != "pending"
    });
    assert_eq!(completion["state"], "succeeded", "{completion}");
    completion["view"].clone()
}

fn row<'a>(view: &'a Json, id: &str) -> &'a Json {
    view["rows"]
        .as_array()
        .expect("startup rows")
        .iter()
        .find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("startup entry {id:?} is absent from {view}"))
}

fn report(session: &HeadlessSession, id: &str, outcome: &str) {
    let launched = launches(session)
        .into_iter()
        .rev()
        .find(|launch| {
            launch.service_context["desktop_application"] == id.trim_end_matches(".desktop")
        })
        .expect("the entry was launched");
    let plan: Json = serde_json::from_slice(&launched.parameters["plan"]).unwrap();
    seeddesk_atomic_file::write(
        plan["report"].as_str().expect("the launch's report"),
        outcome,
    )
    .expect("the stand-in publishes its launch result");
}

fn set(session: &mut HeadlessSession, control: &StartedLaunch, id: &str, mode: &str) -> Json {
    let view = query(session, control);
    let selected = row(&view, id);
    let admitted = call(
        session,
        control,
        json!({"service":"autostart", "version":3,
        "operation":"set", "id":id, "mode":mode,
        "entry":{"id":id,"incarnation":selected["incarnation"]}}),
    );
    assert_eq!(admitted["result"], "autostart_set", "{admitted}");
    let reference = admitted["set"]["reference"].clone();
    let mut completion = admitted["set"].clone();
    session.wait_for("the exact startup preference save to complete", |session| {
        completion = call(
            session,
            control,
            json!({"service":"autostart", "version":3,
            "operation":"set-result", "set":reference}),
        )["set"]
            .clone();
        completion["state"] != "pending"
    });
    assert_eq!(completion["state"], "succeeded", "{completion}");
    completion["view"].clone()
}

#[test]
fn startup_policy_reports_and_preferences_cross_the_real_service_and_store() {
    seeddesk_test_seal::seal_test!();
    let commands = native_commands();
    let companion = Companion::start();
    let mut session = start(commands.path());
    finish_startup(&mut session);
    assert_eq!(
        started_ids(&session),
        [NATIVE, FAILED, SCRIPT],
        "startup must honor absence, equivalence, separate, disabled and companion ownership: {} {}",
        session.generation_state()["autostart"],
        session.captured_logs()
    );
    for launch in launches(&session) {
        assert_eq!(launch.activation_source, LaunchActivationSource::Background);
        assert!(
            launch.activation_token.is_none(),
            "startup must not steal keyboard focus"
        );
    }
    let control = open_control(&mut session);
    report(&session, NATIVE, "success");
    report(&session, FAILED, "exit:1");
    report(&session, SCRIPT, "success");
    let view = scan(&mut session, &control, "refresh");
    for (id, fragment) in [
        (NATIVE, "finished successfully"),
        (FAILED, "failed (exit 1)"),
        (SCRIPT, "finished successfully"),
        (RUNNING, "Already running"),
        (SERVICE, "D-Bus service is owned"),
        (DUPLICATE, "equivalent startup command"),
        (UNKNOWN, "reliable duplicate check"),
    ] {
        assert!(
            row(&view, id)["status"]
                .as_str()
                .unwrap()
                .contains(fragment),
            "{id}: {view}"
        );
    }
    assert_eq!(row(&view, INELIGIBLE)["eligible"], false);
    let refused = call(
        &mut session,
        &control,
        json!({"service":"autostart", "version":3,
        "operation":"start", "id":INELIGIBLE,
        "entry":{"id":INELIGIBLE,"incarnation":row(&view, INELIGIBLE)["incarnation"]}}),
    );
    assert_eq!(refused["result"], "unavailable");
    assert!(refused["reason"].as_str().unwrap().contains("ineligible"));
    // A confirmation naming only a filename could launch a replacement.
    let legacy = call(
        &mut session,
        &control,
        json!({"service":"autostart", "version":2,
        "operation":"start", "id":RUNNING}),
    );
    assert_eq!(legacy["result"], "unavailable", "{legacy}");
    assert_eq!(started_ids(&session), [NATIVE, FAILED, SCRIPT]);

    for id in [RUNNING, SERVICE] {
        let view = set(&mut session, &control, id, "separate");
        assert_eq!(row(&view, id)["mode"], "separate");
        let answer = call(
            &mut session,
            &control,
            json!({"service":"autostart", "version":3,
            "operation":"start", "id":id,
            "entry":{"id":id,"incarnation":row(&view, id)["incarnation"]}}),
        );
        assert_eq!(answer["result"], "autostart", "{answer}");
        report(&session, id, "running");
    }
    assert_eq!(
        started_ids(&session),
        [NATIVE, FAILED, SCRIPT, RUNNING, SERVICE]
    );
    let view = scan(&mut session, &control, "refresh");
    for id in [RUNNING, SERVICE] {
        assert!(
            row(&view, id)["status"]
                .as_str()
                .unwrap()
                .starts_with("Started."),
            "{view}"
        );
    }
    let before = launches(&session);
    scan(&mut session, &control, "rescan");
    set(&mut session, &control, SCRIPT, "disabled");
    scan(&mut session, &control, "refresh");
    assert_eq!(
        launches(&session),
        before,
        "reading or saving repeated startup"
    );
    assert_eq!(
        session.stored().unwrap()["generation"]["autostart"][SCRIPT],
        "disabled"
    );

    // The next broker session reads the real durable preference. The companion
    // has ended; disable its service entry so this new startup proves only its
    // own policy and never asks the fixture service to run again.
    set(&mut session, &control, SERVICE, "disabled");
    set(&mut session, &control, RUNNING, "once");
    drop(companion);
    fs::remove_file(format!("/run/user/{}/bus", unsafe { libc::getuid() })).ok();
    session = session.restart();
    finish_startup(&mut session);
    assert_eq!(
        started_ids(&session),
        [NATIVE, FAILED, RUNNING],
        "a new session must run enabled entries and keep the saved disabled preference"
    );
    let control = open_control(&mut session);
    assert_eq!(
        row(&query(&mut session, &control), SCRIPT)["mode"],
        "disabled"
    );
}

#[test]
fn rescans_reload_preview_and_rejection_retain_the_startup_ledger_and_clients() {
    seeddesk_test_seal::seal_test!();
    let commands = native_commands();
    let _companion = Companion::start();
    let mut session = start(commands.path());
    finish_startup(&mut session);
    let control = open_control(&mut session);
    report(&session, SCRIPT, "success");
    let mut client = session.connect_launch(&launches(&session)[0]);
    client.create_window(&mut session, "Startup stand-in", (400, 300), None);
    let window = session.window_id("Startup stand-in");
    // This is the startup launch's real process holder inside the seal. Its
    // private bus and the Wayland stand-in must both outlive every generation.
    let bus = session.private_bus(&launches(&session)[0]);
    let mut bus_client = bus.client();
    let before = launches(&session);
    for marker in ["canonical", "preview", "rejected"] {
        let candidate = session.stage_generation(Bundle {
            desktop: marker,
            applications: "autostart",
        });
        let previous = session.generation_process_id();
        if marker == "rejected" {
            session.damage_bundle(&candidate, "seeddesk-desktop");
            session.select_canonical(&candidate);
            let failures = session.logged("desktop_reload_failed").len();
            session.press_reload();
            assert_eq!(session.logged("desktop_reload_failed").len(), failures + 1);
            assert_eq!(session.generation_process_id(), previous);
        } else if marker == "preview" {
            let answer = session.activate_bundle(&candidate);
            assert_eq!(answer["status"], "activated", "{answer}");
            assert_ne!(session.generation_process_id(), previous);
        } else {
            session.select_canonical(&candidate);
            session.press_reload();
            assert_ne!(session.generation_process_id(), previous);
        }
        let view = scan(&mut session, &control, "rescan");
        assert!(row(&view, SCRIPT)["status"]
            .as_str()
            .unwrap()
            .contains("finished successfully"));
        finish_startup(&mut session);
        assert_eq!(
            launches(&session),
            before,
            "{marker} repeated a startup attempt"
        );
        session.roundtrip(&mut client);
        assert_eq!(session.window_id("Startup stand-in"), window);
        bus_client.call_ok(Message::call(
            BUS_SERVICE,
            BUS_PATH,
            BUS_INTERFACE,
            "ListNames",
        ));
        assert!(
            session.private_bus_registered(&bus),
            "{marker} retired the startup process"
        );
        assert!(session.broker_running());
    }
}
