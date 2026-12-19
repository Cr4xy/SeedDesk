//! A link a person clicks in one program, shown by another program that is
//! already running, end to end on a headless session.
//!
//! A program opening an address — a link in a Mutator conversation, an
//! address in a terminal — hands it to a browser that is usually running
//! already: the address reaches the browser's own process, which shows it in
//! a window it already has. That window may come forward only with the token
//! the clicked program asked for on the strength of the click and handed on
//! through the opener. The clicked program cannot know which browser the
//! machine chooses, so its token names no program. Without such a token — a
//! browser asking for one itself from a window nobody is using, a program in
//! the background asking on an old press — nothing moves, and the person
//! keeps typing where they were.
//!
//! The probes stand in for the two programs; the opener between them is the
//! token passed from one to the other.

use super::probe::*;
use super::*;

const CLICKED: &str = "Conversation with a link";
const BROWSER: &str = "Browser already running";

struct Desktop {
    session: HeadlessSession,
    clicked: Probe,
    clicked_window: usize,
    clicked_id: u64,
    clicked_press: u32,
    browser: Probe,
    browser_window: usize,
    browser_id: u64,
    browser_press: u32,
}

impl Desktop {
    fn start() -> Self {
        let mut session = HeadlessSession::start_with(
            HeadlessStart::default_display().application(launches::StandIn::generation("mutator")),
        );
        let (mut browser, browser_window) =
            session.open_window_as(ProbeIdentity::new("web-browser", 1), BROWSER, (640, 480));
        let browser_id = session.click_window_titled(BROWSER);
        session.roundtrip(&mut browser);
        let browser_press = browser.last_press().expect("the press reached the browser");
        let (clicked, clicked_window) =
            session.open_window_as(ProbeIdentity::new("link-reader", 2), CLICKED, (480, 360));
        let clicked_id = session.window_id(CLICKED);
        let mut desktop = Self {
            session,
            clicked,
            clicked_window,
            clicked_id,
            clicked_press: 0,
            browser,
            browser_window,
            browser_id,
            browser_press,
        };
        desktop.clicked_press = desktop.press_in_clicked();
        desktop
    }

    fn press_in_clicked(&mut self) -> u32 {
        self.session.focus_window(&mut self.clicked, CLICKED)
    }

    /// Returns (browser, clicked) key delivery and acts as a sync barrier for prior activations
    /// after clearing previous events (presses included).
    fn typed_reaches(&mut self) -> (bool, bool) {
        self.browser.forget_events(&mut self.session);
        self.clicked.forget_events(&mut self.session);
        self.session.tap(45);
        self.session.roundtrip(&mut self.browser);
        self.session.roundtrip(&mut self.clicked);
        let heard = |probe: &Probe| probe.keys().contains(&(45, true));
        (heard(&self.browser), heard(&self.clicked))
    }

    fn browser_activates(&mut self, token: &str) {
        self.browser
            .activate(&mut self.session, self.browser_window, token);
        self.session.roundtrip(&mut self.clicked);
    }
}

/// A click hands the browser a token that names no program; redeemed on the
/// browser's existing window, behind the clicked one or minimized, it brings
/// that window to the front with the keyboard.
#[test]
fn a_token_handed_on_from_a_click_brings_a_running_programs_window_forward() {
    seeddesk_test_seal::seal_test!();
    let mut desktop = Desktop::start();
    assert!(desktop.session.in_front(desktop.clicked_id));
    assert!(!desktop.session.in_front(desktop.browser_id));
    assert_eq!(desktop.typed_reaches(), (false, true));

    let press = desktop.clicked_press;
    let token =
        desktop
            .clicked
            .activation_token(&mut desktop.session, desktop.clicked_window, press);
    desktop.browser_activates(&token);
    assert!(
        desktop.session.in_front(desktop.browser_id),
        "the browser's window did not come to the front"
    );
    assert_eq!(
        desktop.session.runtime.wayland.focused_window,
        Some(desktop.browser_id)
    );
    assert_eq!(
        desktop.typed_reaches(),
        (true, false),
        "the browser's window came forward without the keyboard"
    );

    let browser_window = desktop.browser_window;
    desktop
        .browser
        .minimize(&mut desktop.session, browser_window);
    let press = desktop.press_in_clicked();
    assert!(!desktop.session.in_front(desktop.browser_id));
    assert_eq!(desktop.typed_reaches(), (false, true));
    let token =
        desktop
            .clicked
            .activation_token(&mut desktop.session, desktop.clicked_window, press);
    desktop.browser_activates(&token);
    assert!(
        desktop.session.in_front(desktop.browser_id),
        "the minimized browser was not brought back to the front"
    );
    assert_eq!(desktop.typed_reaches(), (true, false));
}

/// Guards against focus stealing by an unfocused browser self-requesting a token (when given none)
/// or a background program reusing a stale press serial.
#[test]
fn a_window_without_a_token_from_a_fresh_click_stays_where_it_is() {
    seeddesk_test_seal::seal_test!();
    let mut desktop = Desktop::start();
    let (browser_window, browser_press) = (desktop.browser_window, desktop.browser_press);
    let own = desktop
        .browser
        .activation_token(&mut desktop.session, browser_window, browser_press);
    desktop.browser_activates(&own);
    assert!(
        !desktop.session.in_front(desktop.browser_id),
        "a browser came forward on a token it asked for itself"
    );
    assert_eq!(
        desktop.typed_reaches(),
        (false, true),
        "a browser took the keyboard on a token it asked for itself"
    );

    desktop
        .session
        .raise_and_click(&mut desktop.browser, BROWSER);
    assert_eq!(desktop.typed_reaches(), (true, false));
    let (clicked_window, clicked_press) = (desktop.clicked_window, desktop.clicked_press);
    let stale =
        desktop
            .clicked
            .activation_token(&mut desktop.session, clicked_window, clicked_press);
    desktop
        .clicked
        .activate(&mut desktop.session, clicked_window, &stale);
    desktop.session.roundtrip(&mut desktop.browser);
    assert!(desktop.session.in_front(desktop.browser_id));
    assert_eq!(
        desktop.typed_reaches(),
        (true, false),
        "a program in the background took the keyboard on an old press"
    );
}

/// Tests launch handling of a retained capability across the broker boundary via a
/// pre-authenticated transport; admission and delegated identity are tested in service tests.
fn forward_through_launch(desktop: &mut Desktop, token: &str, pending: bool) -> Option<String> {
    use crate::desktop_protocol::{LaunchActivationSource, LaunchActivationTarget};
    let (caller, broker) = UnixStream::pair().unwrap();
    broker.set_nonblocking(true).unwrap();
    if pending {
        desktop
            .session
            .runtime
            .desktop_service_requests
            .push(PendingDesktopServiceRequest {
                ending_watch: None,
                request: 42,
                lifetime: DesktopServiceLifetime::Pending,
                subscription_needs_restore: false,
                application_id: "link-reader".into(),
                application_instance: DesktopApplicationInstance::Launch { serial: 2 },
                active_desktop: false,
                transport_retired: false,
                helper_process: DesktopApplicationInstance::Process {
                    pid: std::process::id(),
                    start_ticks: seeddesk_core::login_session::process_start_ticks(
                        std::process::id(),
                    )
                    .expect("the fixture's socket peer is alive"),
                },
                confined_caller: false,
                subject: None,
                connection: seeddesk_core::socket_end::EndOnDrop::new(OwnedFd::from(broker)),
                descriptor: None,
            });
    }
    desktop
        .session
        .runtime
        .spawn_application_with_executable(
            "mutator".into(),
            LaunchPlacement {
                rectangle: Rect {
                    x: 0,
                    y: 0,
                    width: 500,
                    height: 400,
                },
                size: crate::desktop_protocol::LaunchSize::Desktop,
                desktop_initiated: false,
                person_input: false,
            },
            BTreeMap::new(),
            LaunchActivationTarget::SystemSelectedApplication,
            LaunchActivationSource::DesktopServiceRequestWithToken {
                request: 42,
                token: token.into(),
            },
            0,
            Default::default(),
            false,
            false,
            None,
            None,
            Vec::new(),
        )
        .unwrap();
    if pending {
        desktop
            .session
            .runtime
            .desktop_service_requests
            .pop()
            .unwrap();
    }
    drop(caller);
    desktop
        .session
        .launches()
        .last()
        .and_then(launches::HeadlessLaunch::started)
        .expect("the helper launch was recorded")
        .activation_token
        .clone()
}

#[test]
fn service_forwarding_preserves_the_original_single_use_activation_capability() {
    seeddesk_test_seal::seal_test!();
    let mut desktop = Desktop::start();
    let press = desktop.clicked_press;
    let token =
        desktop
            .clicked
            .activation_token(&mut desktop.session, desktop.clicked_window, press);
    assert!(
        forward_through_launch(&mut desktop, &token, false).is_none(),
        "an absent service request forwarded authority"
    );
    let forwarded =
        forward_through_launch(&mut desktop, &token, true).expect("the live token is forwarded");
    assert_eq!(
        forwarded, token,
        "forwarding replaced the original capability"
    );
    desktop.browser_activates(&forwarded);
    assert!(desktop.session.in_front(desktop.browser_id));
    assert!(
        forward_through_launch(&mut desktop, &token, true).is_none(),
        "a spent token gained a replacement"
    );
    desktop.press_in_clicked();
    desktop.browser_activates(&forwarded);
    assert!(
        desktop.session.in_front(desktop.clicked_id),
        "a forwarded token was redeemed twice"
    );
    assert_eq!(desktop.typed_reaches(), (false, true));
}

/// A token a program asked for on its own window is fresh until the broker
/// hands it to a process; once a launch carried it, presenting it again finds
/// it handed on. A token the broker minted for a launch is never fresh.
#[test]
fn a_clients_token_is_fresh_only_until_a_launch_carries_it() {
    seeddesk_test_seal::seal_test!();
    let mut desktop = Desktop::start();
    let press = desktop.clicked_press;
    let token =
        desktop
            .clicked
            .activation_token(&mut desktop.session, desktop.clicked_window, press);
    let fresh = |desktop: &mut Desktop, token: &str| {
        desktop
            .session
            .runtime
            .wayland
            .forwarded_service_activation(token)
            .expect("the token is still queued")
            .is_fresh_client_token()
    };
    assert!(fresh(&mut desktop, &token), "a client's own token");
    let forwarded =
        forward_through_launch(&mut desktop, &token, true).expect("the live token is forwarded");
    assert_eq!(forwarded, token);
    assert!(
        !fresh(&mut desktop, &token),
        "a token a launch carried stayed fresh"
    );

    let minted = desktop
        .session
        .runtime
        .wayland
        .issue_prepared_activation_token(WaylandState::desktop_launch_activation(
            "mutator",
            crate::desktop_protocol::LaunchActivationTarget::RegisteredApplication,
        ));
    assert!(
        !fresh(&mut desktop, &minted),
        "a token minted for a launch counted as fresh"
    );
}

#[test]
fn service_forwarding_never_renews_expiry_or_drops_the_tokens_target() {
    seeddesk_test_seal::seal_test!();
    let mut desktop = Desktop::start();
    let press = desktop.clicked_press;
    let token =
        desktop
            .clicked
            .activation_token(&mut desktop.session, desktop.clicked_window, press);
    let forwarded = forward_through_launch(&mut desktop, &token, true).unwrap();
    desktop.session.advance(Duration::from_secs(5));
    desktop.browser_activates(&forwarded);
    assert!(
        desktop.session.in_front(desktop.clicked_id),
        "a forwarded token outlived its original expiry"
    );
    assert!(forward_through_launch(&mut desktop, &token, true).is_none());

    let press = desktop.press_in_clicked();
    let restricted = desktop.clicked.activation_token_for(
        &mut desktop.session,
        desktop.clicked_window,
        press,
        "org.example.Other",
    );
    let forwarded = forward_through_launch(&mut desktop, &restricted, true).unwrap();
    desktop.browser_activates(&forwarded);
    assert!(
        desktop.session.in_front(desktop.clicked_id),
        "forwarding discarded the intended application"
    );
    // Fresh input exists now. A supplied invalid token must not silently use
    // that separate evidence to mint a new foreground capability.
    desktop.press_in_clicked();
    assert!(forward_through_launch(&mut desktop, "unknown-capability", true).is_none());
    assert_eq!(desktop.typed_reaches(), (false, true));
}

/// Models the systemd login bus with an unlocked Secret Service reachable from SeedDesk private
/// buses only via the desktop's keyring bridge; Drop reaps both daemon and keyring on failure.
struct LoginKeyring {
    _directory: tempfile::TempDir,
    daemon: Child,
    keyring: super::bus_client::BusClient,
}

impl Drop for LoginKeyring {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

impl LoginKeyring {
    const SECRET_SERVICE: &'static str = "org.freedesktop.secrets";

    fn start() -> Self {
        use crate::dbus::{Message, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE};
        let directory = tempfile::tempdir().expect("the login bus fixture directory");
        // SAFETY: getuid always succeeds and reads nothing outside the caller.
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
        .expect("the login bus configuration");
        let mut daemon = Command::new("/usr/bin/dbus-daemon")
            .args(["--nofork", "--nopidfile", "--print-address=1"])
            .arg(format!("--config-file={}", configuration.display()))
            .stdout(Stdio::piped())
            .spawn()
            .expect("start the login bus");
        if let Err(error) = super::private_bus::read_address(&mut daemon) {
            let _ = daemon.kill();
            let _ = daemon.wait();
            panic!("the login bus is not listening: {error:#}");
        }
        let mut fixture = Self {
            _directory: directory,
            daemon,
            keyring: super::bus_client::BusClient::connect(&socket),
        };
        assert_eq!(
            fixture.keyring.call_ok(
                Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "RequestName").with_body(vec![
                    Value::Str(Self::SECRET_SERVICE.into()),
                    Value::Uint32(0)
                ])
            ),
            vec![Value::Uint32(1)],
            "the stand-in keyring owns the login session's Secret Service"
        );
        fixture
    }
}

/// Verifies file-opener uses the private bus with the keyring bridge and forwards the press token
/// (without the bridge, browsers like Brave find no Secret Service and wipe keyring-encrypted
/// cookies).
#[test]
fn a_web_address_the_mutator_opens_starts_the_browser_behind_the_keyring_bridge() {
    use crate::dbus::{Message, MessageKind, Value};
    use crate::desktop_protocol::{ApplicationSource, ApplicationValue, LaunchActivationTarget};
    seeddesk_test_seal::seal_test!();
    let mut login = LoginKeyring::start();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(launches::StandIn::generation("mutator"))
            .application(launches::StandIn::generation("file-opener")),
    );
    let uid = session.runtime.application_session.uid;

    let mut browser = session.connect_as(ProbeIdentity::new("web-browser", 1000));
    let browser_window = browser.create_window(&mut session, BROWSER, (640, 480), None);
    let browser_id = session.window_id(BROWSER);
    let mutator = session.launch_service_application("mutator", BTreeMap::new());
    let mut conversation = session.connect_launch(&mutator);
    let conversation_window = conversation.create_window(&mut session, CLICKED, (480, 360), None);
    let press = session.focus_window(&mut conversation, CLICKED);
    let token = conversation.activation_token(&mut session, conversation_window, press);
    assert!(!session.in_front(browser_id));

    let address = "https://auth.example.test/codex/device?code=AB12";
    let before = session.launches().len();
    let reply: serde_json::Value = session.ask_desktop_service(
        &mutator,
        &serde_json::json!({
            "service": "open_web_address",
            "version": 1,
            "address": address,
            "activation_token": token,
        }),
    );
    assert_eq!(reply, serde_json::json!({"result": "opened", "version": 1}));
    let opener = match &session.launches()[before..] {
        [launches::HeadlessLaunch::Started(opener)] => opener.clone(),
        other => panic!("the web address started {other:?}, not the desktop's file opener"),
    };
    assert_eq!(opener.application_id, "file-opener");
    assert_eq!(
        opener.parameters.get("path").map(Vec::as_slice),
        Some(address.as_bytes()),
        "the address reaches the opener whole"
    );
    assert_eq!(
        opener.activation_target,
        LaunchActivationTarget::SystemSelectedApplication,
        "the machine, not the desktop, chooses the browser"
    );
    assert_eq!(
        opener.activation_token.as_deref(),
        Some(token.as_str()),
        "the opener carries the token issued for the Mutator's press"
    );

    let spec = &session.runtime.application_registry.applications["file-opener"].spec;
    assert_eq!(
        spec.source,
        ApplicationSource::Bundled {
            artifact: "session-bus-holder".to_owned()
        },
        "the opener must start behind the session-bus holder"
    );
    let configuration =
        format!("--config-file=/run/user/{uid}/seeddesk/accepted-services/bus.conf");
    let holder_arguments = spec
        .arguments
        .iter()
        .map_while(|value| match value {
            ApplicationValue::Literal { text } if text != "--" => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    for required in [configuration.as_str(), "--session-services"] {
        assert!(
            holder_arguments.contains(&required),
            "the opener's holder lacks {required}: {holder_arguments:?}"
        );
    }

    let bus = session.private_bus(&opener);
    let mut browser_bus = bus.client();
    let asked = browser_bus.begin_call(
        Message::call(
            LoginKeyring::SECRET_SERVICE,
            "/org/freedesktop/secrets",
            "org.freedesktop.Secret.Service",
            "OpenSession",
        )
        .with_body(vec![
            Value::Str("plain".into()),
            Value::Variant(Box::new(Value::Str(String::new()))),
        ]),
    );
    let mut reached = None;
    session.wait_for(
        "the browser's keyring question to reach the login keyring",
        |_| {
            reached = login
                .keyring
                .take_calls()
                .into_iter()
                .find(|call| call.is("org.freedesktop.Secret.Service", "OpenSession"));
            reached.is_some()
        },
    );
    let reached = reached.expect("the wait observed the question");
    login.keyring.send(Message::reply_to(
        &reached,
        vec![
            Value::Variant(Box::new(Value::Str(String::new()))),
            Value::ObjectPath("/org/freedesktop/secrets/session/1".into()),
        ],
    ));
    let mut answer = None;
    session.wait_for("the login keyring's answer to reach the browser", |_| {
        answer = browser_bus.poll_reply(asked);
        answer.is_some()
    });
    let answer = answer
        .expect("the wait observed the answer")
        .expect("the keyring bridge forwards the login keyring's answer");
    assert_eq!(answer.kind, MessageKind::MethodReturn);
    assert_eq!(
        answer.body.get(1),
        Some(&Value::ObjectPath(
            "/org/freedesktop/secrets/session/1".into()
        ))
    );
    drop(browser_bus);
    drop(bus);

    browser.activate(&mut session, browser_window, &token);
    session.roundtrip(&mut conversation);
    assert!(
        session.in_front(browser_id),
        "the browser's window did not come forward for the Mutator's press"
    );
}
