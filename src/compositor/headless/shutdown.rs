//! The desktop's courteous shutdown, restart and log out, and what
//! Super+Escape does — ask first, power off at once, or nothing — end to end
//! on a headless session.
//!
//! A program with unsaved work stands on the desktop: a window of its own
//! that asks the person before it closes, and on its private session bus
//! ([`HeadlessSession::private_bus`]) a logout inhibitor taken through the
//! desktop portal and a registration with the desktop's
//! `org.gnome.SessionManager`, both the generation's own services. The broker
//! reads their records from the program's launch, as it reads a launched
//! program's, and a test build records the session directive it is finally
//! given instead of asking `systemctl` for it.
//!
//! These are the checks the desktop VM layer's `cleanup` case made on three
//! whole sessions of a guest, whose grace periods raced a starved guest's
//! clock. Here every grace period is timed on the session's clock, stepped as
//! a live session is woken, and ends on its exact millisecond. What stays in
//! the guest is only what needs a machine: the service really stopping and
//! the console being given back.

use super::bus_client::BusClient;
use super::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::private_bus::{launch_terminal, PrivateBus};
use super::probe::*;
use super::*;
use crate::dbus::{Message, Value};
use crate::session_control::{ParticipantState, INHIBIT_LOGOUT};
use serde_json::json;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_INHIBIT: &str = "org.freedesktop.portal.Inhibit";
const PORTAL_REQUEST: &str = "org.freedesktop.portal.Request";
const SESSION_MANAGER: &str = "org.gnome.SessionManager";
const SESSION_MANAGER_PATH: &str = "/org/gnome/SessionManager";
const CLIENT: &str = "org.gnome.SessionManager.ClientPrivate";

fn monitor_options(token: &str) -> Value {
    Value::Array {
        element: "{sv}".into(),
        items: vec![
            Value::DictEntry(
                Box::new(Value::Str("handle_token".into())),
                Box::new(Value::Variant(Box::new(Value::Str(token.into())))),
            ),
            Value::DictEntry(
                Box::new(Value::Str("session_handle_token".into())),
                Box::new(Value::Variant(Box::new(Value::Str(token.into())))),
            ),
        ],
    }
}

fn monitor_events(client: &mut BusClient) -> Vec<(Option<u32>, Option<bool>)> {
    client
        .take_signals(|signal| signal.is(PORTAL_INHIBIT, "StateChanged"))
        .into_iter()
        .map(|signal| {
            let mut state = (None, None);
            for field in signal.body[1].as_array().expect("monitor state dictionary") {
                let Value::DictEntry(key, value) = field else {
                    panic!("monitor dictionary entry");
                };
                match key.as_str() {
                    Some("session-state") => {
                        state.0 = value.as_i64().and_then(|value| u32::try_from(value).ok())
                    }
                    Some("screensaver-active") => {
                        let Value::Variant(value) = value.as_ref() else {
                            panic!("monitor boolean variant");
                        };
                        let Value::Bool(locked) = value.as_ref() else {
                            panic!("monitor locked state");
                        };
                        state.1 = Some(*locked);
                    }
                    _ => {}
                }
            }
            state
        })
        .collect()
}

#[test]
fn portal_monitor_and_power_button_share_cancellable_shutdown_and_lock_state() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(StandIn::seedterm())
            .display_manager()
            .capture_logs(),
    );
    let launch = launch_terminal(&mut session);
    let mut editor = session.connect_launch(&launch);
    let window = editor.create_window(&mut session, "Unsaved document", (520, 300), None);
    let bus = session.private_bus(&launch);
    let mut client = bus.client();
    client.subscribe(&format!("type='signal',interface='{PORTAL_INHIBIT}'"));
    client.call_ok(
        Message::call(PORTAL, PORTAL_PATH, PORTAL_INHIBIT, "CreateMonitor").with_body(vec![
            Value::Str(String::new()),
            monitor_options("lifecycle"),
        ]),
    );
    let handle = format!(
        "{PORTAL_PATH}/session/{}/lifecycle",
        client
            .unique_name()
            .trim_start_matches(':')
            .replace('.', "_")
    );
    session.wait_for(
        "the portal monitor's authenticated registration",
        |session| {
            held(session) == (0, vec![(None, ParticipantState::Registered)])
                && session.runtime.wayland.desktop_power.power_key_owned
        },
    );

    // Bit 2 affects switching, never manual locking. The same caller can
    // release it and regain the greeter without ending its monitor.
    let inhibit = client.call_ok(
        Message::call(PORTAL, PORTAL_PATH, PORTAL_INHIBIT, "Inhibit").with_body(vec![
            Value::Str(String::new()),
            Value::Uint32(crate::session_control::INHIBIT_USER_SWITCH),
            monitor_options("switch"),
        ]),
    );
    let inhibit = inhibit[0].as_str().unwrap().to_owned();
    session.wait_for("the active-user inhibitor", |session| {
        !session.runtime.wayland.desktop_power.switch_user_available
            && session
                .runtime
                .wayland
                .desktop_application_session_control
                .inhibitors
                .iter()
                .any(|inhibitor| inhibitor.flags == crate::session_control::INHIBIT_USER_SWITCH)
    });
    client.take_signals(|signal| signal.is(PORTAL_INHIBIT, "StateChanged"));
    session.chord(&[keys::LEFT_META], keys::L);
    let mut heard = Vec::new();
    session.wait_for("the portal to observe the actual lock curtain", |session| {
        heard.extend(monitor_events(&mut client));
        session.runtime.wayland.desktop_appearance.lock_screen
            && heard.iter().any(|(_, locked)| *locked == Some(true))
    });
    session.runtime.switch_user(); // Revalidate even a previously admitted action.
    assert!(session.logged("switch_user_requested").is_empty());
    client.call_ok(Message::call(PORTAL, &inhibit, PORTAL_REQUEST, "Close"));
    session.wait_for("the released switch inhibitor", |session| {
        session.runtime.wayland.desktop_power.switch_user_available
    });
    session.power_services.as_ref().unwrap().unlock_login();
    session.wait_for("the portal to observe unlocking", |session| {
        heard.extend(monitor_events(&mut client));
        !session.runtime.wayland.desktop_appearance.lock_screen
            && heard.iter().any(|(_, locked)| *locked == Some(false))
    });
    heard.clear();

    session.tap(116); // Real broker key routing, with the logind inhibitor held.
    inventory(&mut session).one("power button confirmation", |node| {
        node.role == "dialog" && node.label == "Shutdown confirmation"
    });
    session.tap(keys::RIGHT);
    session.tap(keys::ENTER);
    session.wait_for(
        "the portal query and application close/save opportunity",
        |session| {
            heard.extend(monitor_events(&mut client));
            session.roundtrip(&mut editor);
            heard.iter().any(|(state, _)| *state == Some(2))
                && editor.state.windows[window].close_requested
                && held(session)
                    .1
                    .iter()
                    .any(|(_, state)| *state == ParticipantState::QueryPending)
        },
    );
    let transaction = held(&session).1[0].0.unwrap();
    let save = client.call_ok(
        Message::call(PORTAL, PORTAL_PATH, PORTAL_INHIBIT, "Inhibit").with_body(vec![
            Value::Str(String::new()),
            Value::Uint32(INHIBIT_LOGOUT),
            monitor_options("save"),
        ]),
    );
    let save = save[0].as_str().unwrap().to_owned();
    client.call_ok(
        Message::call(PORTAL, PORTAL_PATH, PORTAL_INHIBIT, "QueryEndResponse")
            .with_body(vec![Value::ObjectPath(handle.clone())]),
    );
    session.wait_for(
        "the acknowledged query with its saving inhibitor retained",
        |session| {
            held(session)
                == (
                    1,
                    vec![(Some(transaction), ParticipantState::QueryApproved)],
                )
        },
    );
    assert!(directives().is_empty());

    session.chord(&[keys::LEFT_META], 48); // Super+B, deliberately entering the named ring.
    session.tap(keys::ENTER); // Its only Grace-stage choice is Cancel shutdown.
    heard.clear();
    session.wait_for("cancellation to return the monitor to Running", |session| {
        heard.extend(monitor_events(&mut client));
        held(session) == (1, vec![(None, ParticipantState::Registered)])
            && heard.iter().any(|(state, _)| *state == Some(1))
    });
    assert!(directives().is_empty());

    client.call_ok(Message::call(PORTAL, &save, PORTAL_REQUEST, "Close"));
    editor.close_window(&mut session, window);
    session.tap(116);
    session.tap(keys::RIGHT);
    session.tap(keys::ENTER);
    heard.clear();
    session.wait_for("a fresh query after cancellation", |session| {
        heard.extend(monitor_events(&mut client));
        held(session).1.iter().any(|(current, state)| {
            current.is_some_and(|current| current != transaction)
                && *state == ParticipantState::QueryPending
        })
    });
    client.call_ok(
        Message::call(PORTAL, PORTAL_PATH, PORTAL_INHIBIT, "QueryEndResponse")
            .with_body(vec![Value::ObjectPath(handle)]),
    );
    session.wait_for("Ending followed by the final directive", |_| {
        heard.extend(monitor_events(&mut client));
        heard.iter().any(|(state, _)| *state == Some(3))
            && directives() == [SessionDirective::PowerOff]
    });
}

/// How far apart a live session wakes the desktop while a session end is
/// under way: the generation asks for a wake-up this often, and each one
/// carries the time that passed.
const WAKE: Duration = Duration::from_millis(100);

/// How long the desktop waits for programs before it asks the person.
const GRACE: Duration = Duration::from_secs(10);

fn inventory(session: &mut HeadlessSession) -> Inventory {
    session.inventory()
}

/// The colour the program paints its window, which nothing in front of the
/// lock screen may show.
const PROGRAM_COLOR: [u8; 4] = [183, 31, 49, 255];

fn directives() -> Vec<SessionDirective> {
    super::super::service_background::RECORDED_SESSION_DIRECTIVES
        .with(|recorded| recorded.borrow().clone())
}

/// What the program answered, and was told, by the session manager.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Heard {
    Query(bool),
    End(bool),
    Cancel,
}

/// Simulates VM layer's `seeddesk-shutdown-probe`: holds a portal logout inhibitor, registers with
/// the session manager, and rejects EndSession queries until saved.
struct UnsavedWork {
    client: BusClient,
    /// The portal request that holds the inhibitor.
    request: String,
    /// The session manager's object for this program.
    registration: String,
    saved: bool,
    heard: Vec<Heard>,
}

impl UnsavedWork {
    fn open(bus: &PrivateBus) -> Self {
        let mut client = bus.client();
        client.subscribe(&format!("type='signal',interface='{CLIENT}'"));
        let options = Value::Array {
            element: "{sv}".to_owned(),
            items: vec![
                Value::DictEntry(
                    Box::new(Value::Str("handle_token".to_owned())),
                    Box::new(Value::Variant(Box::new(Value::Str("unsaved".to_owned())))),
                ),
                Value::DictEntry(
                    Box::new(Value::Str("reason".to_owned())),
                    Box::new(Value::Variant(Box::new(Value::Str(
                        "Unsaved work".to_owned(),
                    )))),
                ),
            ],
        };
        let request = client.call_ok(
            Message::call(PORTAL, PORTAL_PATH, PORTAL_INHIBIT, "Inhibit").with_body(vec![
                Value::Str(String::new()),
                Value::Uint32(INHIBIT_LOGOUT),
                options,
            ]),
        )[0]
        .as_str()
        .expect("the portal's request handle")
        .to_owned();
        let registration = client.call_ok(
            Message::call(
                SESSION_MANAGER,
                SESSION_MANAGER_PATH,
                SESSION_MANAGER,
                "RegisterClient",
            )
            .with_body(vec![
                Value::Str("unsaved-work".to_owned()),
                Value::Str(String::new()),
            ]),
        )[0]
        .as_str()
        .expect("the session manager's client object")
        .to_owned();
        Self {
            client,
            request,
            registration,
            saved: false,
            heard: Vec::new(),
        }
    }

    fn respond(&mut self, agree: bool) {
        self.client.send(
            Message::call(
                SESSION_MANAGER,
                &self.registration,
                CLIENT,
                "EndSessionResponse",
            )
            .with_body(vec![Value::Bool(agree), Value::Str(String::new())]),
        );
    }

    /// Answers whatever the session manager asked since the last look.
    fn pump(&mut self) {
        let registration = self.registration.clone();
        for signal in self.client.take_signals(|signal| {
            signal.interface.as_deref() == Some(CLIENT)
                && signal.path.as_deref() == Some(registration.as_str())
        }) {
            match signal.member.as_deref() {
                Some("QueryEndSession") => {
                    self.heard.push(Heard::Query(self.saved));
                    self.respond(self.saved);
                }
                Some("EndSession") => {
                    self.heard.push(Heard::End(self.saved));
                    self.respond(self.saved);
                }
                Some("CancelEndSession") => self.heard.push(Heard::Cancel),
                other => panic!("the session manager sent {other:?}"),
            }
        }
    }

    fn heard(&mut self) -> Vec<Heard> {
        self.pump();
        self.heard.clone()
    }

    /// The person saves: the program lets go of its inhibitor and agrees to
    /// the session ending, taking back the no it already gave.
    fn save(&mut self) {
        self.pump();
        self.saved = true;
        let request = self.request.clone();
        self.client
            .send(Message::call(PORTAL, &request, PORTAL_REQUEST, "Close"));
        if self.heard.last() == Some(&Heard::Query(false)) {
            self.respond(true);
        }
    }
}

/// The logout inhibitors and end-session participants the broker holds for
/// the desktop, as `(inhibitors, participants)`.
fn held(session: &HeadlessSession) -> (u32, Vec<(Option<u64>, ParticipantState)>) {
    let control = &session.runtime.wayland.desktop_application_session_control;
    (
        control
            .inhibitors
            .iter()
            .filter(|inhibitor| inhibitor.flags & INHIBIT_LOGOUT != 0)
            .map(|inhibitor| inhibitor.count)
            .sum(),
        control
            .participants
            .iter()
            .flat_map(|participant| {
                (0..participant.count).map(|_| (participant.transaction, participant.state))
            })
            .collect(),
    )
}

struct Stage {
    session: HeadlessSession,
    editor: Probe,
    window: usize,
    work: UnsavedWork,
    _bus: PrivateBus,
}

/// A session with Settings in its catalog as well as the terminal, so a test
/// can choose what Super+Escape does the way a person does.
fn start_with_settings() -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(StandIn::seedterm())
            .application(StandIn::settings()),
    )
}

fn open_settings(session: &mut HeadlessSession) -> StartedLaunch {
    session.tap(keys::LEFT_META);
    session.type_text("settings");
    match session.launch_start_menu_entry("Settings") {
        HeadlessLaunch::Started(launch) if launch.application_id == "settings" => launch,
        other => panic!("the Start menu did not open Settings: {other:?}"),
    }
}

fn choose_super_escape(session: &mut HeadlessSession, settings: &StartedLaunch, choice: &str) {
    let answer: serde_json::Value = session.ask_desktop_service(
        settings,
        &json!({
            "operation": "set",
            "service": "shutdown_shortcut",
            "version": 1,
            "choice": choice,
        }),
    );
    assert_eq!(
        answer,
        json!({"result": "shutdown_shortcut", "version": 1, "choice": choice}),
        "the desktop did not take the choice"
    );
}

fn stored_super_escape(session: &HeadlessSession) -> Option<serde_json::Value> {
    session
        .stored()
        .and_then(|stored| stored.pointer("/generation/shutdown_shortcut").cloned())
}

fn heard_escape(probe: &Probe) -> bool {
    probe.state.events.iter().any(|event| {
        matches!(
            event,
            ProbeEvent::Key {
                key: keys::ESCAPE,
                ..
            }
        )
    })
}

impl Stage {
    fn set() -> Self {
        Self::set_with(None)
    }

    fn choosing(choice: &str) -> Self {
        Self::set_with(Some(choice))
    }

    fn set_with(choice: Option<&str>) -> Self {
        let mut session = start_with_settings();
        if let Some(choice) = choice {
            let settings = open_settings(&mut session);
            choose_super_escape(&mut session, &settings, choice);
        }
        // The program is a launched terminal: its window and its bus are
        // the launch's, so its inhibitor and registration carry its name.
        let launch = launch_terminal(&mut session);
        let mut editor = session.connect_launch(&launch);
        let window = editor.create_window(&mut session, "Unsaved document", (520, 300), None);
        let bus = session.private_bus(&launch);
        let mut work = UnsavedWork::open(&bus);
        session.wait_for("the program's inhibitor and registration", |session| {
            work.pump();
            held(session) == (1, vec![(None, ParticipantState::Registered)])
        });
        let control = &session.runtime.wayland.desktop_application_session_control;
        assert!(
            control
                .inhibitors
                .iter()
                .map(|inhibitor| &inhibitor.application_id)
                .chain(
                    control
                        .participants
                        .iter()
                        .map(|participant| &participant.application_id)
                )
                .all(|application| *application == launch.application_id),
            "the broker did not hold the claims as the launch's: {control:?}"
        );
        Self {
            session,
            editor,
            window,
            work,
            _bus: bus,
        }
    }

    fn close_requested(&mut self) -> bool {
        self.session.roundtrip(&mut self.editor);
        self.editor.state.windows[self.window].close_requested
    }

    fn choose(&mut self, action: &str, confirmation: &str) {
        self.session.tap(keys::LEFT_META);
        let menu = inventory(&mut self.session);
        let (_, button) = menu.one(action, |node| node.role == "button" && node.label == action);
        self.session.click(centre(button));
        let sheet = inventory(&mut self.session);
        sheet.one("the confirmation", |node| {
            node.role == "dialog" && node.label == confirmation
        });
    }

    fn ask_with_super_escape(&mut self) {
        self.session.chord(&[keys::LEFT_META], keys::ESCAPE);
        inventory(&mut self.session).one("the confirmation", |node| {
            node.role == "dialog" && node.label == "Shutdown confirmation"
        });
    }

    fn asking(&mut self) -> bool {
        !inventory(&mut self.session)
            .all(|node| node.role == "dialog" && node.label == "Shutdown confirmation")
            .is_empty()
    }

    /// Selects the sheet's action and confirms it, as a person does with the
    /// keyboard: Cancel is what the sheet starts on.
    fn confirm(&mut self) {
        self.session.tap(keys::RIGHT);
        self.session.tap(keys::ENTER);
    }

    fn wait_for_the_refusal(&mut self, transaction: u64, heard: &[Heard]) {
        let Self {
            session,
            editor,
            window,
            work,
            ..
        } = self;
        session.wait_for("the program to refuse the query", |session| {
            session.roundtrip(editor);
            editor.state.windows[*window].close_requested
                && work.heard() == heard
                && held(session)
                    == (
                        1,
                        vec![(Some(transaction), ParticipantState::QueryRejected)],
                    )
        });
    }

    fn progress(&mut self, noun: &str) -> Option<Vec<String>> {
        let now = inventory(&mut self.session);
        now.all(|node| node.role == "panel" && node.label == format!("Safe {noun} progress"))
            .first()?;
        let mut buttons = now
            .all(|node| node.role == "button" && node.sources.first() == progress_source(&now))
            .into_iter()
            .map(|(_, node)| node.label.clone())
            .collect::<Vec<_>>();
        buttons.sort();
        Some(buttons)
    }

    fn press(&mut self, label: &str) {
        let now = inventory(&mut self.session);
        let (_, button) = now.one(label, |node| node.role == "button" && node.label == label);
        self.session.click(centre(button));
    }
}

fn progress_source(inventory: &Inventory) -> Option<&crate::widget_inspection::WidgetSource> {
    inventory
        .all(|node| node.role == "panel" && node.label.starts_with("Safe "))
        .first()
        .and_then(|(_, node)| node.sources.first())
}

/// Cancelling the confirmation sheet with Escape changes nothing; once confirmed, restart waits
/// while the query gets "no", then proceeds only after saving, EndSession agreement, and window
/// close.
#[test]
fn restart_waits_for_a_program_with_unsaved_work_until_it_agrees() {
    seeddesk_test_seal::seal_test!();
    polite_end_waits_for_saved_work(
        "Restart",
        "Restart confirmation",
        "restart",
        SessionDirective::Reboot,
    );
}

#[test]
fn shut_down_waits_for_agreement_and_the_original_window_to_close() {
    seeddesk_test_seal::seal_test!();
    polite_end_waits_for_saved_work(
        "Shut down",
        "Shutdown confirmation",
        "shutdown",
        SessionDirective::PowerOff,
    );
}

fn polite_end_waits_for_saved_work(
    action: &str,
    confirmation: &str,
    noun: &str,
    directive: SessionDirective,
) {
    polite_end_opened_by(
        |stage| stage.choose(action, confirmation),
        action,
        confirmation,
        noun,
        directive,
    );
}

/// By default Super+Escape opens the same shutdown confirmation as the Start menu; confirming waits
/// on unsaved work and powers off only after agreement and window close.
#[test]
fn super_escape_asks_first_and_then_waits_for_unsaved_work() {
    seeddesk_test_seal::seal_test!();
    polite_end_opened_by(
        Stage::ask_with_super_escape,
        "Super+Escape",
        "Shutdown confirmation",
        "shutdown",
        SessionDirective::PowerOff,
    );
}

fn polite_end_opened_by(
    open: impl Fn(&mut Stage),
    action: &str,
    confirmation: &str,
    noun: &str,
    directive: SessionDirective,
) {
    let mut stage = Stage::set();

    open(&mut stage);
    stage.session.tap(keys::ESCAPE);
    assert!(
        inventory(&mut stage.session)
            .all(|node| node.role == "dialog" && node.label == confirmation)
            .is_empty(),
        "Escape left the confirmation up"
    );
    assert!(
        !stage.close_requested(),
        "a cancelled {action} asked the program to close"
    );
    assert_eq!(
        stage.work.heard(),
        [],
        "a cancelled {action} queried the program"
    );
    assert_eq!(
        held(&stage.session),
        (1, vec![(None, ParticipantState::Registered)])
    );
    assert_eq!(directives(), []);

    open(&mut stage);
    stage.confirm();
    stage.wait_for_the_refusal(1, &[Heard::Query(false)]);
    assert_eq!(
        stage.progress(noun),
        Some(vec![format!("Cancel {noun}")]),
        "the {noun} progress does not offer to cancel it"
    );
    assert_eq!(directives(), [], "{action} went ahead past a program's no");

    stage.work.save();
    let Stage {
        session,
        work,
        editor,
        window,
        ..
    } = &mut stage;
    session.wait_for("the program to be asked to end", |session| {
        work.heard() == [Heard::Query(false), Heard::End(true)]
            && held(session) == (0, vec![(Some(1), ParticipantState::EndApproved)])
    });
    assert_eq!(
        directives(),
        [],
        "{action} went ahead while the program's window was still open"
    );
    editor.close_window(session, *window);
    session.wait_for("the agreed session directive", |_| !directives().is_empty());
    assert_eq!(directives(), [directive]);
    if let Some(verb) = session_directive_verb(directive) {
        super::super::service_background::RECORDED_SESSION_COMMANDS.with(|recorded| {
            assert_eq!(
                recorded.borrow().last(),
                Some(&Ok(vec![
                    "--no-ask-password".to_owned(),
                    "--check-inhibitors=no".to_owned(),
                    verb.to_owned()
                ]))
            );
        });
    }
    assert_eq!(
        session.clock().elapsed(),
        Duration::ZERO,
        "{action} waited on a timer rather than on the program"
    );
}

/// Cancelling from progress notifies the program; on retry, logout waits the full 10s grace
/// (prompting the user at 10s, never auto-forcing), Wait resets the full grace period, and Log out
/// anyway ends only the SeedDesk session.
#[test]
fn log_out_is_cancelled_or_waits_out_its_grace_and_is_forced_to_end_only_the_session() {
    seeddesk_test_seal::seal_test!();
    let mut stage = Stage::set();

    stage.choose("Log out", "Log out confirmation");
    stage.confirm();
    stage.wait_for_the_refusal(1, &[Heard::Query(false)]);
    stage.press("Cancel log out");
    let Stage { session, work, .. } = &mut stage;
    session.wait_for("the program to hear the log out was cancelled", |session| {
        work.heard() == [Heard::Query(false), Heard::Cancel]
            && held(session) == (1, vec![(None, ParticipantState::Registered)])
    });
    assert_eq!(
        stage.progress("logout"),
        None,
        "the cancelled log out's progress stayed"
    );
    assert_eq!(directives(), [], "a cancelled log out ended something");
    assert!(stage.session.runtime.running.load(Ordering::SeqCst));

    stage.editor.state.windows[stage.window].close_requested = false;
    stage.choose("Log out", "Log out confirmation");
    stage.confirm();
    stage.wait_for_the_refusal(
        2,
        &[Heard::Query(false), Heard::Cancel, Heard::Query(false)],
    );
    // The window goes, as the desktop asked; the program's no and its
    // inhibitor alone hold the session from here on.
    let Stage {
        session,
        editor,
        window,
        ..
    } = &mut stage;
    editor.close_window(session, *window);
    assert_eq!(
        directives(),
        [],
        "the log out went ahead once the window was gone"
    );
    let waiting = Some(vec!["Cancel log out".to_owned()]);
    let asking = Some(vec![
        "Cancel log out".to_owned(),
        "Log out anyway".to_owned(),
        "Wait".to_owned(),
    ]);
    assert_eq!(stage.progress("logout"), waiting);

    // Woken as a live session wakes it, the desktop counts the grace period
    // down to its last millisecond, and asks the person on the tenth second.
    let before_the_end = GRACE - WAKE;
    stage.session.advance_in_steps(before_the_end, WAKE);
    stage.session.advance(WAKE - Duration::from_millis(1));
    assert_eq!(
        stage.progress("logout"),
        waiting,
        "the log out stopped waiting before its grace period was over"
    );
    stage.session.advance(Duration::from_millis(1));
    assert_eq!(
        stage.progress("logout"),
        asking,
        "the log out did not ask the person when its grace period ended"
    );
    assert_eq!(
        directives(),
        [],
        "the log out forced itself when its grace ran out"
    );

    stage.press("Wait");
    assert_eq!(
        stage.progress("logout"),
        waiting,
        "Wait did not start waiting again"
    );
    stage.session.advance_in_steps(before_the_end, WAKE);
    stage.session.advance(WAKE - Duration::from_millis(1));
    assert_eq!(
        stage.progress("logout"),
        waiting,
        "Wait gave the program less than a whole grace period"
    );
    stage.session.advance(Duration::from_millis(1));
    assert_eq!(stage.progress("logout"), asking);
    assert_eq!(directives(), []);
    assert!(stage.session.runtime.running.load(Ordering::SeqCst));

    stage.press("Log out anyway");
    assert_eq!(
        directives(),
        [SessionDirective::EndSession],
        "Log out anyway did something other than end the session"
    );
    assert!(
        !stage.session.runtime.running.load(Ordering::SeqCst),
        "Log out anyway did not end the SeedDesk session"
    );
}

#[test]
fn super_escape_powers_off_at_once_past_an_inhibitor_and_unsaved_work() {
    seeddesk_test_seal::seal_test!();
    let mut stage = Stage::choosing("immediate");
    stage.session.chord(&[keys::LEFT_META], keys::ESCAPE);
    assert_eq!(directives(), [SessionDirective::PowerOff]);
    assert!(
        !stage.close_requested(),
        "the emergency power-off asked the program to close first"
    );
    assert_eq!(
        stage.work.heard(),
        [],
        "the emergency power-off queried the program first"
    );
    assert_eq!(
        held(&stage.session),
        (1, vec![(None, ParticipantState::Registered)]),
        "the program's inhibitor or registration did not stand throughout"
    );
}

/// Holding Super+Escape past key repeat or pressing Escape again under Super neither confirms nor
/// bypasses the prompt (no program query, no Escape leaked). Focus stays on Cancel so Enter
/// dismisses it and returns keyboard focus.
#[test]
fn holding_or_repeating_super_escape_never_answers_its_question() {
    seeddesk_test_seal::seal_test!();
    let mut stage = Stage::set();
    stage.session.roundtrip(&mut stage.editor);
    assert!(stage.editor.has_keyboard(stage.window));

    stage.session.key(keys::LEFT_META, true);
    stage.session.key(keys::ESCAPE, true);
    stage.session.advance(Duration::from_secs(3));
    inventory(&mut stage.session).one("the confirmation", |node| {
        node.role == "dialog" && node.label == "Shutdown confirmation"
    });
    stage.session.key(keys::ESCAPE, false);
    stage.session.key(keys::ESCAPE, true);
    stage.session.advance(Duration::from_secs(3));
    stage.session.key(keys::ESCAPE, false);
    stage.session.key(keys::LEFT_META, false);

    assert!(stage.asking(), "holding or repeating the chord answered it");
    assert_eq!(
        directives(),
        [],
        "holding or repeating the chord ended the session"
    );
    assert!(
        !stage.close_requested(),
        "holding or repeating the chord asked the program to close"
    );
    assert_eq!(stage.work.heard(), [], "the program was queried");
    stage.session.roundtrip(&mut stage.editor);
    assert!(
        !heard_escape(&stage.editor),
        "the chord reached the program behind the question"
    );

    stage.session.tap(keys::ENTER);
    assert!(!stage.asking(), "Enter left the question up");
    assert_eq!(directives(), [], "the question did not stand on Cancel");
    assert!(
        !stage.close_requested(),
        "the question did not stand on Cancel: the program was asked to close"
    );
    assert_eq!(stage.work.heard(), [], "the program was queried");
    stage.session.roundtrip(&mut stage.editor);
    assert!(
        stage.editor.has_keyboard(stage.window),
        "the program did not have its keyboard back"
    );
    assert!(
        !heard_escape(&stage.editor),
        "the program heard an Escape meant for the question"
    );
}

/// Set to do nothing in Settings, Super+Escape is still the desktop's: it puts
/// nothing up, ends nothing, and the program holding the keyboard never hears
/// it.
#[test]
fn super_escape_set_to_off_reaches_nothing() {
    seeddesk_test_seal::seal_test!();
    let mut stage = Stage::choosing("off");
    stage.session.roundtrip(&mut stage.editor);
    assert!(
        stage.editor.has_keyboard(stage.window),
        "the program must hold the keyboard for this to prove anything"
    );
    stage.session.chord(&[keys::LEFT_META], keys::ESCAPE);
    stage.session.advance(Duration::from_secs(1));
    assert!(!stage.asking(), "Off put up the shutdown question");
    assert_eq!(directives(), [], "Off ended the session");
    assert!(!stage.close_requested(), "Off asked the program to close");
    assert_eq!(stage.work.heard(), [], "Off queried the program");
    stage.session.roundtrip(&mut stage.editor);
    assert!(
        !heard_escape(&stage.editor),
        "Off let the chord fall through to the program"
    );
    assert!(stage.editor.has_keyboard(stage.window));
}

/// Super+Escape defaults to asking; changing it in Settings persists immediately to the broker's
/// durable store, taking effect on the very next press and across restarts.
#[test]
fn the_super_escape_choice_is_kept_for_the_next_session() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_with_settings();
    session.chord(&[keys::LEFT_META], keys::ESCAPE);
    inventory(&mut session).one("the question a fresh session asks", |node| {
        node.role == "dialog" && node.label == "Shutdown confirmation"
    });
    session.tap(keys::ESCAPE);

    let settings = open_settings(&mut session);
    choose_super_escape(&mut session, &settings, "off");
    session.wait_for("the choice to reach the store", |session| {
        stored_super_escape(session) == Some(json!("off"))
    });
    session.chord(&[keys::LEFT_META], keys::ESCAPE);
    assert!(
        inventory(&mut session)
            .all(|node| node.role == "dialog" && node.label == "Shutdown confirmation")
            .is_empty(),
        "the choice did not answer the next press without a restart"
    );
    choose_super_escape(&mut session, &settings, "immediate");
    session.wait_for("the new choice to reach the store", |session| {
        stored_super_escape(session) == Some(json!("immediate"))
    });

    let mut session = session.restart();
    assert_eq!(directives(), []);
    session.chord(&[keys::LEFT_META], keys::ESCAPE);
    assert_eq!(
        directives(),
        [SessionDirective::PowerOff],
        "the next session forgot the choice"
    );
}

/// Prompt opens on its own curtain over the lock screen without exposing or focusing the hidden
/// program; Escape returns to the lock screen. Confirming runs courteous shutdown behind the
/// curtain, and cancelling never unlocks.
#[test]
fn super_escape_asks_in_front_of_the_lock_screen_and_keeps_it_shut() {
    seeddesk_test_seal::seal_test!();
    let mut stage = Stage::set();
    stage.session.enable_software_rendering();
    stage
        .editor
        .draw_solid(&mut stage.session, stage.window, PROGRAM_COLOR);
    let content = stage
        .session
        .client_rectangle(stage.session.window_id("Unsaved document"));
    let patch = (
        u32::try_from(content.x + 20).expect("on the display"),
        u32::try_from(content.y + 20).expect("on the display"),
    );
    let shown = |session: &mut HeadlessSession| {
        session.render_output("Virtual-1").pixel(patch.0, patch.1) == PROGRAM_COLOR
    };
    assert!(
        shown(&mut stage.session),
        "the check must see the program first"
    );

    stage.session.chord(&[keys::LEFT_META], keys::L);
    let Stage {
        session, editor, ..
    } = &mut stage;
    session.wait_for("the lock screen", |session| {
        session.runtime.wayland.desktop_appearance.scene_plane == ScenePlane::Exclusive
    });
    session.roundtrip(editor);
    let heard_before = editor.state.events.len();

    stage.ask_with_super_escape();
    assert!(
        !shown(&mut stage.session),
        "the program showed through the question in front of the lock"
    );
    assert_eq!(
        stage.session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    stage.session.tap(keys::ESCAPE);
    assert!(!stage.asking(), "Escape left the question up");
    inventory(&mut stage.session).one("the lock screen", |node| {
        node.role == "overlay" && node.label == "Lock screen"
    });
    assert!(
        !stage.close_requested(),
        "a cancelled question asked the program to close"
    );
    assert_eq!(stage.work.heard(), []);
    assert_eq!(directives(), []);

    stage.ask_with_super_escape();
    stage.confirm();
    stage.wait_for_the_refusal(1, &[Heard::Query(false)]);
    assert_eq!(
        stage.progress("shutdown"),
        Some(vec!["Cancel shutdown".to_owned()]),
        "the plate in front of the lock does not offer to cancel"
    );
    assert!(
        !shown(&mut stage.session),
        "the program showed through the lock while it was asked to close"
    );
    stage.press("Cancel shutdown");
    let Stage {
        session,
        work,
        editor,
        ..
    } = &mut stage;
    session.wait_for(
        "the program to hear the shutdown was cancelled",
        |session| {
            work.heard() == [Heard::Query(false), Heard::Cancel]
                && held(session) == (1, vec![(None, ParticipantState::Registered)])
        },
    );
    assert_eq!(directives(), []);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive,
        "cancelling lifted the lock"
    );
    session.roundtrip(editor);
    assert!(
        !editor.state.events[heard_before..]
            .iter()
            .any(|event| matches!(
                event,
                ProbeEvent::KeyboardEnter { .. } | ProbeEvent::Key { .. }
            )),
        "the program behind the lock was given the keyboard"
    );
}

/// A client refused during Query still protects its work through its window
/// and logout inhibitor; refusal cannot create an unanswered participant.
#[test]
fn log_out_refuses_late_registration_but_waits_for_the_late_window_and_inhibitor() {
    seeddesk_test_seal::seal_test!();
    let mut stage = Stage::set();
    stage.choose("Log out", "Log out confirmation");
    stage.confirm();
    stage.wait_for_the_refusal(1, &[Heard::Query(false)]);
    let mut late = stage._bus.client();
    let refused = late
        .call(
            Message::call(
                SESSION_MANAGER,
                SESSION_MANAGER_PATH,
                SESSION_MANAGER,
                "RegisterClient",
            )
            .with_body(vec![
                Value::Str("late application".into()),
                Value::Str(String::new()),
            ]),
        )
        .unwrap_err();
    assert!(refused
        .to_string()
        .starts_with("org.gnome.SessionManager.NotInRunning:"));
    let cookie = late.call_ok(
        Message::call(
            SESSION_MANAGER,
            SESSION_MANAGER_PATH,
            SESSION_MANAGER,
            "Inhibit",
        )
        .with_body(vec![
            Value::Str("late application".into()),
            Value::Uint32(0),
            Value::Str("Unsaved late work".into()),
            Value::Uint32(1),
        ]),
    )[0]
    .as_i64()
    .and_then(|cookie| u32::try_from(cookie).ok())
    .unwrap();
    let window = stage.editor.create_window(
        &mut stage.session,
        "Late unsaved document",
        (420, 240),
        None,
    );
    stage
        .session
        .wait_for("the late window to be asked to close", |session| {
            session.roundtrip(&mut stage.editor);
            stage.editor.state.windows[window].close_requested && held(session).0 == 2
        });
    assert_eq!(
        held(&stage.session).1.len(),
        1,
        "the refused client created no participant"
    );
    stage.work.save();
    stage.session.wait_for(
        "the original client to approve the query while the late inhibitor stands",
        |session| {
            stage.work.heard() == [Heard::Query(false)]
                && held(session) == (1, vec![(Some(1), ParticipantState::QueryApproved)])
        },
    );
    assert!(directives().is_empty());
    stage.editor.close_window(&mut stage.session, stage.window);
    assert_eq!(
        stage.work.heard(),
        [Heard::Query(false)],
        "the late logout inhibitor withholds End even after the original window closes"
    );
    assert!(directives().is_empty());
    late.call_ok(
        Message::call(
            SESSION_MANAGER,
            SESSION_MANAGER_PATH,
            SESSION_MANAGER,
            "Uninhibit",
        )
        .with_body(vec![Value::Uint32(cookie)]),
    );
    stage.session.wait_for(
        "End approval after the late inhibitor is released",
        |session| {
            stage.work.heard() == [Heard::Query(false), Heard::End(true)]
                && held(session) == (0, vec![(Some(1), ParticipantState::EndApproved)])
        },
    );
    assert!(
        directives().is_empty(),
        "the late window still holds logout for its save decision"
    );
    stage.editor.close_window(&mut stage.session, window);
    stage
        .session
        .wait_for("logout after the real blockers leave", |_| {
            !directives().is_empty()
        });
    assert_eq!(directives(), [SessionDirective::EndSession]);
    assert_eq!(stage.session.clock().elapsed(), Duration::ZERO);
}
