//! Global shortcuts a program asks for on its own private bus, end to end on
//! a headless session.
//!
//! A program asks the desktop portal on its launch's private bus
//! ([`HeadlessSession::private_bus`]) for a GlobalShortcuts session, binds
//! the actions it offers, and is told on that bus when a person presses and
//! lets go of the combination they approved. Here that program is a
//! [`BusClient`] of the test's own, speaking the public v2 interface as any
//! program does; the portal answering it is the generation's own, activated
//! by the bus; the portal reaches the desktop through the broker's
//! application-to-desktop service relay; and the generation decides, shows
//! the person the approval dialog, reads the keys the broker hands it and
//! streams the program its activations back through the portal. Keyboard
//! Control's half of the conversation — the requests its Application
//! shortcuts page and its keyboard layout list make — is stood in for with
//! its own requests over the relay, as a program of the launch the portal's
//! ConfigureShortcuts made.
//!
//! This is what the desktop VM layer's `application-shortcuts` case asserted
//! with a Python portal client in a real SeedTerm, the real Keyboard Control
//! and uinput keyboards, and it is asserted here on the session's own clock:
//! an absence — an activation a locked desktop, another layout or another
//! owner must not deliver — is proven behind the next activation the program
//! does receive on the same ordered stream, never by waiting a while.

use super::bus_client::BusClient;
use super::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::private_bus::{launch_terminal, PrivateBus};
use super::probe::*;
use super::*;
use crate::dbus::{Message, Value};
use serde_json::json;

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
const REQUEST: &str = "org.freedesktop.portal.Request";
const SESSION: &str = "org.freedesktop.portal.Session";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// The evdev codes these scenarios press.
const A: u32 = 30;
const Y: u32 = 21;
const Z: u32 = 44;
const F9: u32 = 67;
const F10: u32 = 68;
const F11: u32 = 87;

const TALK: &str = "talk";
const PUSH_TO_TALK: &str = "Push to talk";

const SETTINGS: &str = "settings";

/// A store an earlier session wrote: the German keyboard the VM case's
/// guest typed on, where the key marked Z types a y.
fn german_store() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schema": 2,
        "displays": [],
        "generation": {
            "hidden_bars": [],
            "pinned": [],
            "full_window_buttons": false,
            "keyboard": { "layout": "de", "variant": "", "options": "" },
        },
    }))
    .expect("a store document")
}

fn start_with(store: Option<Vec<u8>>) -> HeadlessSession {
    let mut start = HeadlessStart::default_display()
        .application(StandIn::seedterm())
        .application(StandIn::settings())
        .capture_logs();
    if let Some(store) = store {
        start = start.store(store);
    }
    HeadlessSession::start_with(start)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Transition {
    Activated(String),
    Deactivated(String),
}

fn activated() -> Transition {
    Transition::Activated(TALK.to_owned())
}

fn deactivated() -> Transition {
    Transition::Deactivated(TALK.to_owned())
}

fn pressed_once() -> [Transition; 2] {
    [activated(), deactivated()]
}

/// A program on a launch's private bus asking the desktop portal for global
/// shortcuts, as an ordinary GlobalShortcuts v2 client does: it knows the
/// public interface and nothing of the desktop's keyboard or policy.
struct Program {
    client: BusClient,
    session: String,
    transitions: Vec<Transition>,
    /// The generation's input-clock timestamp for each transition. It lets a
    /// scenario distinguish an earlier forbidden press from a later allowed
    /// press, even when both name the same action.
    transition_times: Vec<u64>,
    accounted: usize,
    changed: Vec<Vec<(String, String)>>,
    changes_accounted: usize,
    closed: bool,
    /// Signals it was sent about any other session, which it must never be.
    foreign: Vec<Message>,
    tokens: u32,
}

impl Program {
    /// Connects to `bus` and reads the portal's interface version, which
    /// activates the portal.
    fn connect(session: &mut HeadlessSession, bus: &PrivateBus) -> Self {
        let mut client = bus.client();
        for interface in [SHORTCUTS, REQUEST, SESSION] {
            client.subscribe(&format!("type='signal',interface='{interface}'"));
        }
        let mut program = Self {
            client,
            session: String::new(),
            transitions: Vec::new(),
            transition_times: Vec::new(),
            accounted: 0,
            changed: Vec::new(),
            changes_accounted: 0,
            closed: false,
            foreign: Vec::new(),
            tokens: 0,
        };
        let version = program
            .call(
                session,
                Message::call(PORTAL, PORTAL_PATH, PROPERTIES, "Get").with_body(vec![
                    Value::Str(SHORTCUTS.to_owned()),
                    Value::Str("version".to_owned()),
                ]),
            )
            .expect("the portal says which GlobalShortcuts version it speaks");
        assert_eq!(
            version.first().and_then(Value::as_i64),
            Some(2),
            "the portal does not speak GlobalShortcuts v2: {version:?}"
        );
        program
    }

    fn create(session: &mut HeadlessSession, bus: &PrivateBus) -> Self {
        let mut program = Self::connect(session, bus);
        let request = program.request(session, "CreateSession", |token| {
            vec![options(&[
                ("handle_token", Value::Str(token.clone())),
                (
                    "session_handle_token",
                    Value::Str(format!("{token}_session")),
                ),
            ])]
        });
        let (code, results) = program.response(session, &request);
        assert_eq!(code, 0, "CreateSession was refused: {results:?}");
        program.session = results
            .entry("session_handle")
            .and_then(Value::as_str)
            .expect("CreateSession answered no session handle")
            .to_owned();
        program
    }

    fn token(&mut self) -> String {
        self.tokens += 1;
        format!("shortcuts{}", self.tokens)
    }

    /// Calls `call` and answers its reply's body, turning the session while
    /// it waits: the portal's answer may need the broker and the generation.
    fn call(&mut self, session: &mut HeadlessSession, call: Message) -> Result<Vec<Value>> {
        let member = call.member.clone().unwrap_or_default();
        let serial = self.client.begin_call(call);
        let mut reply = None;
        let client = &mut self.client;
        session.wait_for(&format!("the portal's answer to {member}"), |_| {
            reply = client.poll_reply(serial);
            reply.is_some()
        });
        reply
            .expect("the reply that ended the wait")
            .map(|message| message.body)
    }

    fn request(
        &mut self,
        session: &mut HeadlessSession,
        member: &str,
        body: impl FnOnce(&String) -> Vec<Value>,
    ) -> String {
        let token = self.token();
        let reply = self
            .call(
                session,
                Message::call(PORTAL, PORTAL_PATH, SHORTCUTS, member).with_body(body(&token)),
            )
            .unwrap_or_else(|error| panic!("{member} failed: {error:#}"));
        let request = reply
            .first()
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{member} answered no request: {reply:?}"))
            .to_owned();
        assert!(
            request.ends_with(&format!("/{token}")),
            "{member} answered a request that is not the one it was asked under: {request}"
        );
        request
    }

    fn response(&mut self, session: &mut HeadlessSession, request: &str) -> (u32, Value) {
        let mut answered = Vec::new();
        let client = &mut self.client;
        session.wait_for(&format!("the Response on {request}"), |_| {
            answered = client.take_signals(|signal| {
                signal.is(REQUEST, "Response") && signal.path.as_deref() == Some(request)
            });
            !answered.is_empty()
        });
        assert_eq!(answered.len(), 1, "{request} was answered twice");
        match answered.remove(0).body.as_slice() {
            [Value::Uint32(code), results] => (*code, results.clone()),
            other => panic!("a Response of the wrong shape: {other:?}"),
        }
    }

    fn responded(&mut self, request: &str) -> bool {
        self.client
            .signals()
            .iter()
            .any(|signal| signal.is(REQUEST, "Response") && signal.path.as_deref() == Some(request))
    }

    fn bind(&mut self, session: &mut HeadlessSession, id: &str, trigger: Option<&str>) -> String {
        let mut properties = vec![("description", Value::Str(PUSH_TO_TALK.to_owned()))];
        if let Some(trigger) = trigger {
            properties.push(("preferred_trigger", Value::Str(trigger.to_owned())));
        }
        let actions = Value::Array {
            element: "(sa{sv})".to_owned(),
            items: vec![Value::Struct(vec![
                Value::Str(id.to_owned()),
                options(&properties),
            ])],
        };
        let handle = Value::ObjectPath(self.session.clone());
        self.request(session, "BindShortcuts", |token| {
            vec![
                handle,
                actions,
                Value::Str(String::new()),
                options(&[("handle_token", Value::Str(token.clone()))]),
            ]
        })
    }

    /// Binds `id` and requires the binding answered at once, without the
    /// person being asked: what it answers the program with.
    fn bind_saved(
        &mut self,
        session: &mut HeadlessSession,
        trigger: Option<&str>,
    ) -> Vec<(String, String)> {
        let request = self.bind(session, TALK, trigger);
        let (code, results) = self.response(session, &request);
        assert_eq!(code, 0, "the binding was refused: {results:?}");
        bound(&results)
    }

    fn configure(&mut self, session: &mut HeadlessSession) {
        let handle = Value::ObjectPath(self.session.clone());
        self.call(
            session,
            Message::call(PORTAL, PORTAL_PATH, SHORTCUTS, "ConfigureShortcuts").with_body(vec![
                handle,
                Value::Str(String::new()),
                options(&[]),
            ]),
        )
        .expect("ConfigureShortcuts was refused");
    }

    fn close(&mut self, session: &mut HeadlessSession) {
        let path = self.session.clone();
        self.call(session, Message::call(PORTAL, &path, SESSION, "Close"))
            .expect("Session.Close was refused");
        let program = self;
        session.wait_for("the portal to close the session", |_| {
            program.pump();
            program.closed
        });
    }

    fn pump(&mut self) {
        for signal in self.client.take_signals(|signal| {
            signal.is(SHORTCUTS, "Activated")
                || signal.is(SHORTCUTS, "Deactivated")
                || signal.is(SHORTCUTS, "ShortcutsChanged")
                || signal.is(SESSION, "Closed")
        }) {
            if signal.is(SESSION, "Closed") {
                if signal.path.as_deref() == Some(self.session.as_str()) {
                    self.closed = true;
                } else {
                    self.foreign.push(signal);
                }
                continue;
            }
            let about = signal.body.first().and_then(Value::as_str);
            if about != Some(self.session.as_str()) {
                self.foreign.push(signal);
                continue;
            }
            let id = signal
                .body
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            if signal.is(SHORTCUTS, "Activated") || signal.is(SHORTCUTS, "Deactivated") {
                let timestamp = signal
                    .body
                    .get(2)
                    .and_then(Value::as_i64)
                    .and_then(|value| u64::try_from(value).ok())
                    .expect("a shortcut transition has a nonnegative timestamp");
                self.transition_times.push(timestamp);
            }
            if signal.is(SHORTCUTS, "Activated") {
                self.transitions.push(Transition::Activated(id));
            } else if signal.is(SHORTCUTS, "Deactivated") {
                self.transitions.push(Transition::Deactivated(id));
            } else {
                self.changed.push(bound_list(signal.body.get(1)));
            }
        }
        assert!(
            self.foreign.is_empty(),
            "the program was told about another program's session: {:?}",
            self.foreign
        );
    }

    /// Waits for expected transitions since accounted, failing if any unaccounted earlier
    /// transitions arrived from a prior action.
    fn told(&mut self, session: &mut HeadlessSession, expected: &[Transition], what: &str) {
        let want = self.accounted + expected.len();
        let program = &mut *self;
        session.wait_for(what, |_| {
            program.pump();
            program.transitions.len() >= want
        });
        assert_eq!(
            &self.transitions[self.accounted..],
            expected,
            "{what}: the program was told something else"
        );
        self.accounted = want;
    }

    /// Requires transitions to carry a generation input-clock timestamp after before, separating
    /// them from earlier forbidden presses despite async portal delivery.
    fn told_after(
        &mut self,
        session: &mut HeadlessSession,
        before: u64,
        expected: &[Transition],
        what: &str,
    ) {
        let from = self.accounted;
        self.told(session, expected, what);
        assert!(
            self.transition_times[from..]
                .iter()
                .all(|timestamp| *timestamp > before),
            "{what}: a transition belonged to earlier input (at or before {before}): {:?}",
            &self.transition_times[from..]
        );
    }

    /// Waits for a ShortcutsChanged matching expected since changes_accounted; an initial post-bind
    /// report may precede it, and later changes stay queued.
    fn told_bindings(
        &mut self,
        session: &mut HeadlessSession,
        expected: &[(String, String)],
        what: &str,
    ) {
        let from = self.changes_accounted;
        let mut found = None;
        let program = &mut *self;
        session.wait_for(what, |_| {
            program.pump();
            found = program.changed[from..]
                .iter()
                .position(|change| change == expected)
                .map(|index| from + index);
            found.is_some()
        });
        self.changes_accounted = found.expect("the change that ended the wait") + 1;
    }
}

fn options(entries: &[(&str, Value)]) -> Value {
    Value::Array {
        element: "{sv}".to_owned(),
        items: entries
            .iter()
            .map(|(key, value)| {
                Value::DictEntry(
                    Box::new(Value::Str((*key).to_owned())),
                    Box::new(Value::Variant(Box::new(value.clone()))),
                )
            })
            .collect(),
    }
}

fn bound(results: &Value) -> Vec<(String, String)> {
    bound_list(results.entry("shortcuts"))
}

fn bound_list(shortcuts: Option<&Value>) -> Vec<(String, String)> {
    shortcuts
        .and_then(Value::as_array)
        .unwrap_or_default()
        .iter()
        .map(|shortcut| {
            let fields = shortcut.as_struct().expect("a (sa{sv}) binding");
            (
                fields[0].as_str().expect("an action id").to_owned(),
                fields[1]
                    .entry("trigger_description")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            )
        })
        .collect()
}

fn talk(trigger: &str) -> Vec<(String, String)> {
    vec![(TALK.to_owned(), trigger.to_owned())]
}

fn press_ctrl(session: &mut HeadlessSession, key: u32) {
    session.chord(&[keys::LEFT_CTRL], key);
}

/// Advances the virtual input clock by 10ms (crossing public ms resolution with no real-time wait)
/// so late-delivered prior signals retain an earlier production timestamp.
fn after_prior_input(session: &mut HeadlessSession) -> u64 {
    let before = session.generation_state()["application_shortcuts"]["clock"]
        .as_u64()
        .expect("the shortcut input clock")
        / 1000;
    session.advance(Duration::from_millis(10));
    before
}

fn approval(session: &mut HeadlessSession) -> Option<Inventory> {
    let inventory = session.inventory();
    let dialogs = inventory.all(|node| {
        node.role == "dialog"
            && matches!(
                node.label.as_str(),
                "Application shortcuts" | "Desktop shortcut"
            )
    });
    match dialogs.len() {
        0 => None,
        1 => Some(inventory),
        _ => panic!("two approval dialogs stand over the desktop"),
    }
}

fn approval_text(session: &mut HeadlessSession) -> BTreeMap<String, String> {
    let inventory = approval(session).expect("an approval dialog");
    let (dialog, _) = inventory.one("the approval dialog", |node| {
        node.role == "dialog"
            && matches!(
                node.label.as_str(),
                "Application shortcuts" | "Desktop shortcut"
            )
    });
    inventory
        .all(|node| node.role == "text" && inventory.descends_from(node, dialog))
        .into_iter()
        .filter_map(|(_, node)| Some((node.control_id.clone()?, node.label.clone())))
        .collect()
}

fn line(text: &BTreeMap<String, String>, slot: &str) -> String {
    text.get(&format!("shortcut-prompt-{slot}"))
        .unwrap_or_else(|| panic!("the approval dialog has no {slot} line: {text:#?}"))
        .clone()
}

fn press_in_approval(session: &mut HeadlessSession, label: &str) {
    let inventory = approval(session).expect("an approval dialog");
    let (dialog, _) = inventory.one("the approval dialog", |node| {
        node.role == "dialog"
            && matches!(
                node.label.as_str(),
                "Application shortcuts" | "Desktop shortcut"
            )
    });
    let (_, button) = inventory.one(&format!("the approval dialog's {label}"), |node| {
        node.role == "button" && node.label == label && inventory.descends_from(node, dialog)
    });
    let point = centre(button);
    session.click(point);
}

/// Waits for the person to be asked: the program's request reaches the
/// desktop through the portal and the relay, on threads of their own.
fn wait_for_approval(session: &mut HeadlessSession) {
    session.wait_for("the approval dialog", |session| {
        approval_guard(session).is_some()
    });
}

/// How long the standing approval dialog still takes no press, as the
/// generation counts it down on its own wake-ups.
fn approval_guard(session: &mut HeadlessSession) -> Option<u64> {
    session.generation_state()["application_shortcuts"]["prompt"]["ready_micros"].as_u64()
}

/// Waits out the moment an approval dialog takes no press after it opens:
/// never less than half a second of the session's clock, and ended on one of
/// the generation's own wake-ups within the next.
fn let_the_approval_settle(session: &mut HeadlessSession) {
    wait_for_approval(session);
    let opened = session.clock().elapsed();
    let before = approval_text(session);
    press_in_approval(session, "Use suggestion");
    assert_eq!(
        approval_text(session),
        before,
        "the approval dialog accepted a press before its guard elapsed"
    );
    while approval_guard(session).expect("an approval dialog") != 0 {
        let waited = session.clock().elapsed() - opened;
        assert!(
            waited < Duration::from_secs(1),
            "the approval dialog still took no press after {waited:?}"
        );
        session.advance_through_wakes(Duration::from_millis(50));
    }
    let waited = session.clock().elapsed() - opened;
    assert!(
        waited >= Duration::from_millis(500),
        "the approval dialog took a press after only {waited:?}"
    );
}

fn approve_the_suggestion(session: &mut HeadlessSession, application: &str, trigger: &str) {
    let_the_approval_settle(session);
    let text = approval_text(session);
    assert_eq!(
        line(&text, "application"),
        format!("Application: {application}")
    );
    assert_eq!(
        line(&text, "action"),
        format!("Action 1 of 1: {PUSH_TO_TALK}")
    );
    press_in_approval(session, "Use suggestion");
    let text = approval_text(session);
    assert_eq!(line(&text, "assigned"), format!("Assigned: {trigger}"));
    assert_eq!(
        line(&text, "message"),
        "Combination selected. Save to apply these choices."
    );
    press_in_approval(session, "Save");
    assert!(approval(session).is_none(), "Save left the dialog standing");
}

fn capture_ctrl(session: &mut HeadlessSession, key: u32) {
    let_the_approval_settle(session);
    press_in_approval(session, "Press shortcut");
    press_ctrl(session, key);
}

#[test]
fn desktop_launch_bindings_capture_without_a_portal_and_survive_reload_boundaries() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(StandIn::seedterm())
            .application(StandIn::generation("desktop-entry"))
            .application(StandIn::settings())
            .home_file(
                ".local/share/applications/org.seeddesk.ShortcutLaunch.desktop",
                entry("Launch", false),
            )
            .capture_logs(),
    );
    let settings = launch_from_the_menu(&mut session, "Settings");
    session.keep_launch_running(&settings);
    let query = |operation: &str, id: &str| json!({"service":"application_shortcuts","version":1,"operation":operation,"application":"@desktop","id":id,"offset":0});
    assert_eq!(shortcut_sessions(&mut session), 0);
    // Change is answered once the dialog closes, with the row as saved.
    let change = settings_call(&mut session, &settings, &query("change", "app/seedterm"));
    assert_eq!(
        line(&approval_text(&mut session), "header"),
        "Desktop shortcut"
    );
    capture_ctrl(&mut session, F9);
    assert_eq!(
        line(&approval_text(&mut session), "assigned"),
        "Assigned: Ctrl+F9"
    );
    assert!(
        !change.answered(),
        "Change answered before the dialog closed"
    );
    press_in_approval(&mut session, "Save");
    assert!(approval(&mut session).is_none());
    let answer = settings_answer(&mut session, &change);
    assert!(answer["reason"].is_null(), "{answer}");
    assert_eq!(desktop_row(&answer, "app/seedterm")["trigger"], "Ctrl+F9");
    session.wait_for("the exact binding save receipt", |s| {
        s.generation_state()["desktop_shortcut_save"]["status"] == "saved"
    });
    assert_eq!(
        shortcut_sessions(&mut session),
        0,
        "a launcher created a portal session"
    );

    let before = session.launches().len();
    session.key(keys::LEFT_CTRL, true);
    session.key(F9, true);
    assert_eq!(session.launches().len(), before + 1);
    session.key(F9, true);
    assert_eq!(
        session.launches().len(),
        before + 1,
        "a repeated down launched another app"
    );
    session.key(keys::LEFT_CTRL, false);
    session.key(F9, false);
    let launch = match session.launches().last().unwrap() {
        HeadlessLaunch::Started(s) => s.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(launch.application_id, "seedterm");
    let mut terminal = terminal_window(&mut session, &launch);
    let terminal_id = session.window_id("Terminal");
    typing_reaches(
        &mut session,
        &mut terminal,
        "after the launch binding's modifier-first release",
    );

    let candidate = session.stage_generation(super::generations::Bundle {
        desktop: "canonical",
        applications: "first",
    });
    session.select_canonical(&candidate);
    let generation = session.generation_process_id();
    session.press_reload();
    assert_ne!(session.generation_process_id(), generation);
    let before = session.launches().len();
    press_ctrl(&mut session, F9);
    assert_eq!(session.launches().len(), before + 1);
    let before = session.launches().len();
    let generation = session.generation_process_id();
    session.write_canonical_reference("invalid-launcher-reload\n");
    session.press_reload();
    assert_eq!(session.generation_process_id(), generation);
    press_ctrl(&mut session, F9);
    assert_eq!(session.launches().len(), before + 1);
    assert_eq!(
        session.window_id("Terminal"),
        terminal_id,
        "reload lost the existing client"
    );

    session.chord(&[keys::LEFT_META], keys::L);
    assert!(session.locked());
    let before = session.launches().len();
    press_ctrl(&mut session, F9);
    assert_eq!(session.launches().len(), before);
    session.unlock();
    press_ctrl(&mut session, F9);
    assert_eq!(session.launches().len(), before + 1);

    let change = settings_call(
        &mut session,
        &settings,
        &query("change", "entry/org.seeddesk.ShortcutLaunch"),
    );
    capture_ctrl(&mut session, F10);
    press_in_approval(&mut session, "Save");
    let answer = settings_answer(&mut session, &change);
    assert!(answer["reason"].is_null(), "{answer}");
    assert_eq!(
        desktop_row(&answer, "entry/org.seeddesk.ShortcutLaunch")["trigger"],
        "Ctrl+F10"
    );
    let before = session.launches().len();
    press_ctrl(&mut session, F10);
    assert_eq!(session.launches().len(), before + 1);
    let launch = match session.launches().last().unwrap() {
        HeadlessLaunch::Started(s) => s,
        other => panic!("{other:?}"),
    };
    assert_eq!(launch.application_id, "desktop-entry");
    assert_eq!(
        launch
            .service_context
            .get("desktop_application")
            .map(String::as_str),
        Some("org.seeddesk.ShortcutLaunch")
    );
    assert_eq!(shortcut_sessions(&mut session), 0);
}

fn settings_request(
    session: &mut HeadlessSession,
    launch: &StartedLaunch,
    request: &serde_json::Value,
) -> serde_json::Value {
    let call = settings_call(session, launch, request);
    settings_answer(session, &call)
}

fn settings_call(
    session: &mut HeadlessSession,
    launch: &StartedLaunch,
    request: &serde_json::Value,
) -> ServiceCall {
    session.call_desktop_service_json(launch, request)
}

fn settings_answer(session: &mut HeadlessSession, call: &ServiceCall) -> serde_json::Value {
    session.answer_json(call)
}

fn desktop_row<'a>(answer: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
    answer["rows"]
        .as_array()
        .expect("the page's rows")
        .iter()
        .find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("the answer shows no row {id}: {answer}"))
}

fn manage(
    session: &mut HeadlessSession,
    launch: &StartedLaunch,
    operation: &str,
    application: &str,
) -> serde_json::Value {
    let answer = settings_request(
        session,
        launch,
        &json!({
            "service": "application_shortcuts",
            "version": 1,
            "operation": operation,
            "application": application,
            "id": TALK,
            "offset": 0,
        }),
    );
    assert_eq!(
        answer["reason"],
        serde_json::Value::Null,
        "the desktop refused Settings' {operation}: {answer}"
    );
    answer
}

fn row(answer: &serde_json::Value, application: &str) -> serde_json::Value {
    answer["rows"]
        .as_array()
        .expect("the page's rows")
        .iter()
        .find(|row| row["application"] == application && row["id"] == TALK)
        .unwrap_or_else(|| panic!("the page shows no row for {application}: {answer}"))
        .clone()
}

fn choose_layout(session: &mut HeadlessSession, launch: &StartedLaunch, layout: &str) {
    let answer = settings_request(
        session,
        launch,
        &json!({"operation": "set", "service": "keyboard", "version": 1,
                "layout": layout, "variant": "", "options": ""}),
    );
    assert_eq!(answer["result"], "keyboard", "{answer}");
    assert_eq!(answer["layout"], layout, "{answer}");
}

fn configured(
    session: &mut HeadlessSession,
    program: &mut Program,
    permission: &str,
) -> StartedLaunch {
    let before = session.launches().len();
    program.configure(session);
    match &session.launches()[before..] {
        [HeadlessLaunch::Started(launch)] if launch.application_id == SETTINGS => {
            assert_eq!(
                launch
                    .service_context
                    .get("shortcut_settings_application")
                    .map(String::as_str),
                Some(permission),
                "Settings was not opened for the program's permission"
            );
            launch.clone()
        }
        other => panic!("ConfigureShortcuts launched {other:?}, not Settings"),
    }
}

fn shortcut_sessions(session: &mut HeadlessSession) -> usize {
    session.generation_state()["application_shortcuts"]["sessions"]
        .as_array()
        .map_or(0, Vec::len)
}

fn terminal_window(session: &mut HeadlessSession, launch: &StartedLaunch) -> Probe {
    let mut terminal = session.connect_launch(launch);
    terminal.create_window(session, "Terminal", (800, 500), None);
    session.click_window_titled("Terminal");
    session.roundtrip(&mut terminal);
    terminal
}

fn typing_reaches(session: &mut HeadlessSession, terminal: &mut Probe, when: &str) {
    terminal.forget_events(session);
    session.tap(A);
    session.roundtrip(terminal);
    for pressed in [true, false] {
        assert!(
            terminal.has_key(A, pressed),
            "{when}, the terminal no longer hears what is typed: {:?}",
            terminal.state.events
        );
    }
}

/// Verifies private-bus session isolation (same-bus outsiders rejected), single-instance action
/// exclusivity, non-repeating hold activation ending on either key release, and no focus steal from
/// the active window.
#[test]
fn a_program_binds_its_shortcut_once_the_person_approves_it_and_holds_it_alone() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_with(Some(german_store()));
    let launch = launch_terminal(&mut session);
    let mut terminal = terminal_window(&mut session, &launch);
    let bus = session.private_bus(&launch);
    let mut program = Program::create(&mut session, &bus);

    let mut outsider = bus.client();
    let serial = outsider.begin_call(
        Message::call(PORTAL, PORTAL_PATH, SHORTCUTS, "ListShortcuts").with_body(vec![
            Value::ObjectPath(program.session.clone()),
            options(&[("handle_token", Value::Str("borrowed".to_owned()))]),
        ]),
    );
    let mut refusal = None;
    session.wait_for("the portal to answer the outsider", |_| {
        refusal = outsider.poll_reply(serial);
        refusal.is_some()
    });
    let refusal = refusal.expect("an answer");
    assert!(
        refusal
            .as_ref()
            .is_err_and(|error| format!("{error:#}").contains("NotAllowed")),
        "another sender used the program's shortcut session: {refusal:?}"
    );
    drop(outsider);

    let request = program.bind(&mut session, TALK, Some("CTRL+y"));
    wait_for_approval(&mut session);
    assert!(
        !program.responded(&request),
        "the binding was answered before anybody approved it"
    );
    approve_the_suggestion(&mut session, "SeedTerm (seedterm)", "Ctrl+y");
    let (code, results) = program.response(&mut session, &request);
    assert_eq!(code, 0, "the approved binding was refused: {results:?}");
    assert_eq!(bound(&results), talk("Ctrl+y"));

    let mut competitor = Program::create(&mut session, &bus);
    let competing = competitor.bind(&mut session, TALK, None);
    let (code, _) = competitor.response(&mut session, &competing);
    assert_eq!(
        code, 2,
        "a second instance registered an action the first holds"
    );
    session.wait_for("the portal to close the refused session", |_| {
        competitor.pump();
        competitor.closed
    });
    assert!(
        approval(&mut session).is_none(),
        "the refused instance asked the person anyway"
    );

    // On the German keyboard the key marked Z types the y the combination
    // names. Held, it activates once; let go of Ctrl first, and that ends it.
    session.key(keys::LEFT_CTRL, true);
    session.key(Z, true);
    program.told(&mut session, &[activated()], "Ctrl held with the y key");
    session.advance(Duration::from_millis(600));
    session.key(keys::LEFT_CTRL, false);
    program.told(
        &mut session,
        &[deactivated()],
        "Ctrl let go while the y key is held",
    );
    session.key(Z, false);
    press_ctrl(&mut session, Z);
    program.told(
        &mut session,
        &pressed_once(),
        "a second press after a long hold",
    );
    typing_reaches(
        &mut session,
        &mut terminal,
        "after the shortcut was pressed",
    );
    // Barrier call on the same D-Bus producer orders already-emitted signals ahead of the reply.
    competitor
        .call(
            &mut session,
            Message::call(PORTAL, PORTAL_PATH, PROPERTIES, "Get").with_body(vec![
                Value::Str(SHORTCUTS.to_owned()),
                Value::Str("version".to_owned()),
            ]),
        )
        .expect("the portal's reply after shortcut delivery");
    competitor.pump();
    assert!(
        competitor.transitions.is_empty(),
        "the refused instance was told of a press"
    );
}

/// Verifies dynamic layout remapping of bound shortcuts, immediate propagation of Settings changes,
/// and that disabling a held shortcut ends the active activation at once.
#[test]
fn settings_changes_the_layout_and_the_combination_and_disables_it_while_held() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_with(Some(german_store()));
    let launch = launch_terminal(&mut session);
    let bus = session.private_bus(&launch);
    let mut program = Program::create(&mut session, &bus);
    let request = program.bind(&mut session, TALK, Some("CTRL+y"));
    approve_the_suggestion(&mut session, "SeedTerm (seedterm)", "Ctrl+y");
    assert_eq!(program.response(&mut session, &request).0, 0);

    let settings = configured(&mut session, &mut program, "seedterm");
    let page = manage(&mut session, &settings, "query", "");
    let shown = row(&page, "seedterm");
    assert_eq!(shown["application_label"], "SeedTerm (seedterm)", "{shown}");
    assert_eq!(shown["description"], PUSH_TO_TALK, "{shown}");
    assert_eq!(shown["trigger"], "Ctrl+y", "{shown}");
    assert_eq!(shown["enabled"], true, "{shown}");
    assert_eq!(
        shown["live"], true,
        "the running program is not shown registered: {shown}"
    );

    // On the Spanish keyboard the y is the key marked Y, and the key marked
    // Z types a z: only the Y key reaches the program.
    choose_layout(&mut session, &settings, "es");
    press_ctrl(&mut session, Z);
    let before = after_prior_input(&mut session);
    press_ctrl(&mut session, Y);
    program.told_after(
        &mut session,
        before,
        &pressed_once(),
        "Ctrl+Y on the Spanish keyboard",
    );
    choose_layout(&mut session, &settings, "de");
    press_ctrl(&mut session, Y);
    let before = after_prior_input(&mut session);
    press_ctrl(&mut session, Z);
    program.told_after(
        &mut session,
        before,
        &pressed_once(),
        "Ctrl and the y key back on the German keyboard",
    );

    manage(&mut session, &settings, "change", "seedterm");
    wait_for_approval(&mut session);
    let text = approval_text(&mut session);
    assert_eq!(
        line(&text, "application"),
        "Application: SeedTerm (seedterm)"
    );
    capture_ctrl(&mut session, F9);
    let text = approval_text(&mut session);
    assert_eq!(line(&text, "assigned"), "Assigned: Ctrl+F9");
    press_in_approval(&mut session, "Save");
    program.told_bindings(
        &mut session,
        &talk("Ctrl+F9"),
        "the program told of its new combination",
    );
    press_ctrl(&mut session, Z);
    let before = after_prior_input(&mut session);
    press_ctrl(&mut session, F9);
    program.told_after(&mut session, before, &pressed_once(), "the new combination");

    session.key(keys::LEFT_CTRL, true);
    session.key(F9, true);
    program.told(&mut session, &[activated()], "the combination held");
    manage(&mut session, &settings, "disable", "seedterm");
    program.told(
        &mut session,
        &[deactivated()],
        "the held combination disabled",
    );
    program.told_bindings(&mut session, &[], "the program told it is disabled");
    session.key(F9, false);
    session.key(keys::LEFT_CTRL, false);
    manage(&mut session, &settings, "enable", "seedterm");
    program.told_bindings(
        &mut session,
        &talk("Ctrl+F9"),
        "the program told it is enabled again",
    );
    press_ctrl(&mut session, F9);
    program.told(
        &mut session,
        &pressed_once(),
        "the combination enabled again",
    );
}

/// Verifies a held shortcut is released and notified before generation replacement, the session
/// survives valid and refused reloads, the lock screen intercepts keys, and Close ends the session.
#[test]
fn a_programs_shortcut_session_outlives_every_reload_and_the_lock_takes_its_keys() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_with(None);
    let launch = launch_terminal(&mut session);
    let bus = session.private_bus(&launch);
    let mut program = Program::create(&mut session, &bus);
    let request = program.bind(&mut session, TALK, Some("CTRL+F9"));
    approve_the_suggestion(&mut session, "SeedTerm (seedterm)", "Ctrl+F9");
    assert_eq!(program.response(&mut session, &request).0, 0);
    let candidate = session.stage_generation(super::generations::Bundle {
        desktop: "canonical",
        applications: "first",
    });
    session.select_canonical(&candidate);
    let generation = session.generation_process_id();

    // Held across a reload: the reload waits, the program is told of the
    // release by the generation that saw the press, and only then is the
    // generation replaced.
    session.key(keys::LEFT_CTRL, true);
    session.key(F9, true);
    program.told(&mut session, &[activated()], "the combination held");
    let replies = session.request_activation(&candidate);
    session.advance(Duration::from_secs(1));
    assert!(
        session.runtime.reload_pending.is_some(),
        "the reload did not wait for the keys"
    );
    assert_eq!(session.generation_process_id(), generation);
    session.key(F9, false);
    program.told(
        &mut session,
        &[deactivated()],
        "the held combination let go before the reload",
    );
    session.key(keys::LEFT_CTRL, false);
    let mut reply = None;
    session.wait_for("the held reload to be answered", |_| {
        reply = replies.try_recv().ok();
        reply.is_some()
    });
    let reply = super::generations::answer(&reply.expect("an answer"));
    assert_eq!(reply["status"], "activated", "{reply}");
    assert_ne!(session.generation_process_id(), generation);
    press_ctrl(&mut session, F9);
    program.told(
        &mut session,
        &pressed_once(),
        "the combination after the reload",
    );

    let refusals = session.logged("desktop_reload_failed").len();
    let replaced = session.generation_process_id();
    session.write_canonical_reference("invalid-shortcut-reload\n");
    session.press_reload();
    assert_eq!(session.logged("desktop_reload_failed").len(), refusals + 1);
    assert_eq!(session.generation_process_id(), replaced);
    press_ctrl(&mut session, F9);
    program.told(
        &mut session,
        &pressed_once(),
        "the combination after a refused reload",
    );

    session.chord(&[keys::LEFT_META], keys::L);
    assert!(session.locked());
    press_ctrl(&mut session, F9);
    session.unlock();
    let before = after_prior_input(&mut session);
    press_ctrl(&mut session, F9);
    program.told_after(
        &mut session,
        before,
        &pressed_once(),
        "the combination after the lock screen went",
    );
    assert!(
        !program.closed,
        "a reload or the lock closed the program's session"
    );

    program.close(&mut session);
    session.wait_for("the desktop to forget the closed session", |session| {
        shortcut_sessions(session) == 0
    });
}

/// Verifies saved bindings override preferred_trigger without re-prompting, Settings tracks live
/// and dropped sessions, and withdrawing a pending bind closes the dialog and session.
#[test]
fn a_saved_combination_comes_back_to_a_new_instance_without_asking() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_with(None);
    let launch = launch_terminal(&mut session);
    let bus = session.private_bus(&launch);
    let mut first = Program::create(&mut session, &bus);
    let request = first.bind(&mut session, TALK, Some("CTRL+y"));
    capture_ctrl(&mut session, F9);
    press_in_approval(&mut session, "Save");
    let (code, results) = first.response(&mut session, &request);
    assert_eq!(code, 0);
    assert_eq!(bound(&results), talk("Ctrl+F9"));
    first.close(&mut session);

    let mut restored = Program::create(&mut session, &bus);
    assert_eq!(
        restored.bind_saved(&mut session, Some("CTRL+F8")),
        talk("Ctrl+F9")
    );
    press_ctrl(&mut session, F9);
    restored.told(&mut session, &pressed_once(), "the saved combination");

    let settings = configured(&mut session, &mut restored, "seedterm");
    assert_eq!(
        row(&manage(&mut session, &settings, "query", ""), "seedterm")["live"],
        true
    );
    drop(restored);
    session.wait_for(
        "the desktop to forget the vanished program's session",
        |session| shortcut_sessions(session) == 0,
    );
    let shown = row(&manage(&mut session, &settings, "query", ""), "seedterm");
    assert_eq!(
        shown["live"], false,
        "a program that went is shown registered: {shown}"
    );
    assert_eq!(shown["trigger"], "Ctrl+F9", "{shown}");
    assert_eq!(shown["enabled"], true, "{shown}");

    let mut withdrawing = Program::create(&mut session, &bus);
    let request = withdrawing.bind(&mut session, "new-action", None);
    wait_for_approval(&mut session);
    withdrawing
        .call(
            &mut session,
            Message::call(PORTAL, &request, REQUEST, "Close"),
        )
        .expect("Request.Close was refused");
    session.wait_for("the portal to close the withdrawn session", |_| {
        withdrawing.pump();
        withdrawing.closed
    });
    session.wait_for("the question to go with the request", |session| {
        shortcut_sessions(session) == 0
    });
    assert!(
        approval(&mut session).is_none(),
        "the withdrawn question still stands"
    );
    let shown = manage(&mut session, &settings, "query", "");
    assert!(
        shown["rows"]
            .as_array()
            .is_some_and(|rows| rows.iter().all(|row| row["id"] != "new-action")),
        "a withdrawn action was remembered: {shown}"
    );
}

/// Verifies saved shortcuts persist across restarts, a killed generation ends held activations and
/// closes the session, and Super+W recovery lets the program rebind without prompting.
#[test]
fn a_restart_keeps_the_saved_combination_and_a_killed_generation_ends_the_session() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_with(None);
    let launch = launch_terminal(&mut session);
    let bus = session.private_bus(&launch);
    let mut first = Program::create(&mut session, &bus);
    let request = first.bind(&mut session, TALK, Some("CTRL+F9"));
    approve_the_suggestion(&mut session, "SeedTerm (seedterm)", "Ctrl+F9");
    assert_eq!(first.response(&mut session, &request).0, 0);
    drop(first);
    drop(bus);

    let mut session = session.restart();
    let launch = launch_terminal(&mut session);
    let bus = session.private_bus(&launch);
    let mut persisted = Program::create(&mut session, &bus);
    assert_eq!(persisted.bind_saved(&mut session, None), talk("Ctrl+F9"));
    press_ctrl(&mut session, F9);
    persisted.told(
        &mut session,
        &pressed_once(),
        "the combination after a restart",
    );

    drop(persisted);
    session.expect_generation_failures();
    session.spend_automatic_recovery_budget();
    let candidate = session.stage_generation(super::generations::Bundle {
        desktop: "canonical",
        applications: "first",
    });
    session.select_canonical(&candidate);
    let mut persisted = Program::create(&mut session, &bus);
    assert_eq!(persisted.bind_saved(&mut session, None), talk("Ctrl+F9"));
    session.key(keys::LEFT_CTRL, true);
    session.key(F9, true);
    persisted.told(&mut session, &[activated()], "the combination held");
    session.kill_generation();
    // The next thing the generation is asked — the keys let go — is what
    // finds it gone; the broker then hangs up on every call the generation
    // held, the program's event connection among them.
    session.key(F9, false);
    session.key(keys::LEFT_CTRL, false);
    session.wait_for(
        "the broker to stop consulting the killed generation",
        |session| {
            session.generation_failure().is_some() && session.runtime.desktop_recovery.is_none()
        },
    );
    persisted.told(
        &mut session,
        &[deactivated()],
        "the held combination when the generation died",
    );
    session.wait_for("the portal to close the program's session", |_| {
        persisted.pump();
        persisted.closed
    });
    session.press_reload();
    assert_eq!(
        session.generation_failure(),
        None,
        "Super+W brought no generation back"
    );

    let mut recovered = Program::create(&mut session, &bus);
    assert_eq!(recovered.bind_saved(&mut session, None), talk("Ctrl+F9"));
    press_ctrl(&mut session, F9);
    recovered.told(
        &mut session,
        &pressed_once(),
        "the combination after the generation came back",
    );
}

fn entry(name: &str, terminal: bool) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Shortcut {name}\nExec=/bin/sh\nTerminal={terminal}\nCategories=Utility;\n"
    )
}

fn launch_from_the_menu(session: &mut HeadlessSession, name: &str) -> StartedLaunch {
    session.tap(keys::LEFT_META);
    session.type_text(name);
    let point = session.start_menu_entry(name);
    let before = session.launches().len();
    session.click(point);
    match &session.launches()[before..] {
        [HeadlessLaunch::Started(launch)] => launch.clone(),
        other => panic!("{name} launched {other:?}"),
    }
}

/// Verifies per-desktop-entry permission isolation, conflict-owner display and revocation on
/// reassignment (via prompt or Settings), and that Terminal=true entries keep their own identity
/// inside the terminal.
#[test]
fn desktop_entries_keep_their_own_permissions_and_a_combination_reaches_only_its_owner() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(StandIn::seedterm())
            .application(StandIn::generation("desktop-entry"))
            .application(StandIn::settings())
            .home_file(
                ".local/share/applications/org.seeddesk.ShortcutAmber.desktop",
                entry("Amber", false),
            )
            .home_file(
                ".local/share/applications/org.seeddesk.ShortcutBlue.desktop",
                entry("Blue", false),
            )
            .home_file(
                ".local/share/applications/org.seeddesk.ShortcutCobalt.desktop",
                entry("Cobalt", true),
            ),
    );
    let amber_label = "Shortcut Amber (org.seeddesk.ShortcutAmber)";
    let blue_label = "Shortcut Blue (org.seeddesk.ShortcutBlue)";

    let amber_launch = launch_from_the_menu(&mut session, "Shortcut Amber");
    assert_eq!(amber_launch.application_id, "desktop-entry");
    let amber_bus = session.private_bus(&amber_launch);
    let mut amber = Program::create(&mut session, &amber_bus);
    let request = amber.bind(&mut session, TALK, Some("CTRL+F10"));
    approve_the_suggestion(&mut session, amber_label, "Ctrl+F10");
    assert_eq!(amber.response(&mut session, &request).0, 0);

    let blue_launch = launch_from_the_menu(&mut session, "Shortcut Blue");
    let blue_bus = session.private_bus(&blue_launch);
    let mut blue = Program::create(&mut session, &blue_bus);
    let request = blue.bind(&mut session, TALK, Some("CTRL+F10"));
    let_the_approval_settle(&mut session);
    assert_eq!(
        line(&approval_text(&mut session), "application"),
        format!("Application: {blue_label}")
    );
    press_in_approval(&mut session, "Use suggestion");
    assert_eq!(
        line(&approval_text(&mut session), "message"),
        format!("This combination is assigned to {PUSH_TO_TALK} in {amber_label}.")
    );
    press_in_approval(&mut session, "Reassign");
    assert_eq!(
        line(&approval_text(&mut session), "assigned"),
        "Assigned: Ctrl+F10"
    );
    press_in_approval(&mut session, "Save");
    let (code, results) = blue.response(&mut session, &request);
    assert_eq!(code, 0);
    assert_eq!(bound(&results), talk("Ctrl+F10"));
    amber.told_bindings(
        &mut session,
        &[],
        "the first program told it lost its combination",
    );
    press_ctrl(&mut session, F10);
    blue.told(&mut session, &pressed_once(), "the reassigned combination");
    blue.close(&mut session);

    let settings = configured(
        &mut session,
        &mut amber,
        "desktop:org.seeddesk.ShortcutAmber",
    );
    let page = manage(&mut session, &settings, "query", "");
    let shown = row(&page, "desktop:org.seeddesk.ShortcutAmber");
    assert_eq!(shown["application_label"], amber_label, "{shown}");
    assert_eq!(
        (shown["enabled"].clone(), shown["live"].clone()),
        (json!(false), json!(true)),
        "{shown}"
    );
    manage(
        &mut session,
        &settings,
        "change",
        "desktop:org.seeddesk.ShortcutAmber",
    );
    capture_ctrl(&mut session, F10);
    assert_eq!(
        line(&approval_text(&mut session), "message"),
        format!("This combination is assigned to {PUSH_TO_TALK} in {blue_label}.")
    );
    press_in_approval(&mut session, "Reassign");
    press_in_approval(&mut session, "Save");
    amber.told_bindings(
        &mut session,
        &talk("Ctrl+F10"),
        "the first program told it has it back",
    );
    let before = after_prior_input(&mut session);
    press_ctrl(&mut session, F10);
    amber.told_after(
        &mut session,
        before,
        &pressed_once(),
        "the combination moved back",
    );
    let page = manage(&mut session, &settings, "query", "");
    let shown = row(&page, "desktop:org.seeddesk.ShortcutAmber");
    assert_eq!(
        (shown["enabled"].clone(), shown["live"].clone()),
        (json!(true), json!(true)),
        "{shown}"
    );
    let shown = row(&page, "desktop:org.seeddesk.ShortcutBlue");
    assert_eq!(shown["application_label"], blue_label, "{shown}");
    assert_eq!(
        (shown["enabled"].clone(), shown["live"].clone()),
        (json!(false), json!(false)),
        "{shown}"
    );
    amber.close(&mut session);

    // A terminal entry opens the terminal, and a program in it speaks as
    // the entry.
    let cobalt_launch = launch_from_the_menu(&mut session, "Shortcut Cobalt");
    assert_eq!(cobalt_launch.application_id, "seedterm");
    let cobalt_bus = session.private_bus(&cobalt_launch);
    let mut cobalt = Program::create(&mut session, &cobalt_bus);
    let request = cobalt.bind(&mut session, TALK, Some("CTRL+F11"));
    approve_the_suggestion(
        &mut session,
        "Shortcut Cobalt (org.seeddesk.ShortcutCobalt)",
        "Ctrl+F11",
    );
    assert_eq!(
        bound(&cobalt.response(&mut session, &request).1),
        talk("Ctrl+F11")
    );
    press_ctrl(&mut session, F11);
    cobalt.told(
        &mut session,
        &pressed_once(),
        "the terminal entry's combination",
    );
}

/// Verifies seat-wide refcounting across multiple keyboards, and that unplugging a holding keyboard
/// or switching VTs ends the activation cleanly.
#[test]
fn a_combination_held_on_two_keyboards_ends_only_when_the_last_lets_it_go() {
    seeddesk_test_seal::seal_test!();
    let mut session = start_with(None);
    let first_keyboard = VirtualDevice::keyboard("Shortcut keyboard 1");
    let second_keyboard = VirtualDevice::keyboard("Shortcut keyboard 2");
    session.plug("event-shortcut-1", &first_keyboard);
    session.plug("event-shortcut-2", &second_keyboard);
    let launch = launch_terminal(&mut session);
    let bus = session.private_bus(&launch);
    let mut program = Program::create(&mut session, &bus);
    let request = program.bind(&mut session, TALK, Some("CTRL+F10"));
    approve_the_suggestion(&mut session, "SeedTerm (seedterm)", "Ctrl+F10");
    assert_eq!(program.response(&mut session, &request).0, 0);

    let hold = |session: &mut HeadlessSession, keyboard: &str, pressed: bool| {
        if pressed {
            session.key_on(keyboard, keys::LEFT_CTRL, true);
            session.key_on(keyboard, F10, true);
        } else {
            session.key_on(keyboard, F10, false);
            session.key_on(keyboard, keys::LEFT_CTRL, false);
        }
        session.settle_input();
    };
    hold(&mut session, "event-shortcut-1", true);
    program.told(
        &mut session,
        &[activated()],
        "the combination held on the first keyboard",
    );
    hold(&mut session, "event-shortcut-2", true);
    hold(&mut session, "event-shortcut-1", false);
    let before = after_prior_input(&mut session);
    session.key_on("event-shortcut-2", keys::LEFT_CTRL, false);
    session.settle_input();
    program.told_after(
        &mut session,
        before,
        &[deactivated()],
        "Ctrl let go on the last keyboard holding it, and not before",
    );
    session.key_on("event-shortcut-2", F10, false);
    session.settle_input();

    hold(&mut session, "event-shortcut-1", true);
    program.told(&mut session, &[activated()], "the combination held again");
    session.unplug("event-shortcut-1");
    program.told(
        &mut session,
        &[deactivated()],
        "the keyboard holding it gone",
    );
    hold(&mut session, "event-shortcut-2", true);
    hold(&mut session, "event-shortcut-2", false);
    program.told(
        &mut session,
        &pressed_once(),
        "a press on the remaining keyboard",
    );

    hold(&mut session, "event-shortcut-2", true);
    program.told(
        &mut session,
        &[activated()],
        "the combination held before switching away",
    );
    session.switch_away(3);
    program.told(
        &mut session,
        &[deactivated()],
        "the session switched away while it was held",
    );
    session.switch_back();
    hold(&mut session, "event-shortcut-2", true);
    hold(&mut session, "event-shortcut-2", false);
    program.told(&mut session, &pressed_once(), "a press after coming back");
}
