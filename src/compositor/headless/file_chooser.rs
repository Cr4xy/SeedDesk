//! The standard file chooser portal, end to end on a headless session: a
//! program asks on its private bus, the desktop starts File Explorer to put
//! the question, File Explorer's answer crosses the application-service
//! relay, and the portal answers the program with exactly what was chosen.
//!
//! These are the checks the desktop VM layer's `services` case made with a
//! real File Explorer driven by keys and a portal client started in a
//! terminal. Here the asking program is a test client on a SeedTerm
//! launch's private bus ([`HeadlessSession::private_bus`]), whose portal is
//! the generation's own, and the test speaks File Explorer's half of the
//! question (File Explorer's `portal_chooser`: claim, choose,
//! cancel) for the launch the desktop recorded. What File Explorer shows and
//! which keys choose what are its own tests'. What stays in the guest is what
//! needs a machine: a sandboxed caller's document grants, which the document
//! portal's FUSE mount serves, and the question placed over a real X11
//! parent window. The private bus explicitly refuses activation of external
//! document helpers; ordinary file paths need no document mount, while their
//! production classification, selection validation and URI response still run.

use super::bus_client::BusClient;
use super::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::private_bus::launch_terminal;
use super::probe::*;
use super::*;
use crate::dbus::{Message, Value};
use serde_json::{json, Value as Json};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const FILE_CHOOSER: &str = "org.freedesktop.portal.FileChooser";
const REQUEST: &str = "org.freedesktop.portal.Request";
const FILE_EXPLORER: &str = "file-explorer";

const SUCCESS: u32 = 0;
const CANCELLED: u32 = 1;

pub(super) fn entry(key: &str, value: Value) -> Value {
    Value::DictEntry(
        Box::new(Value::Str(key.to_owned())),
        Box::new(Value::Variant(Box::new(value))),
    )
}

fn options(entries: Vec<Value>) -> Value {
    Value::Array {
        element: "{sv}".to_owned(),
        items: entries,
    }
}

/// A path as the portal carries it: the bytes and a closing NUL.
pub(super) fn path_value(path: &Path) -> Value {
    Value::Array {
        element: "y".to_owned(),
        items: path
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .copied()
            .chain([0])
            .map(Value::Byte)
            .collect(),
    }
}

fn filter(label: &str, rules: &[(u32, &str)]) -> Value {
    Value::Struct(vec![
        Value::Str(label.to_owned()),
        Value::Array {
            element: "(us)".to_owned(),
            items: rules
                .iter()
                .map(|(kind, rule)| {
                    Value::Struct(vec![Value::Uint32(*kind), Value::Str((*rule).to_owned())])
                })
                .collect(),
        },
    ])
}

fn text_filter() -> Value {
    filter("Text documents", &[(0, "*.txt")])
}

fn image_filter() -> Value {
    filter("PNG images", &[(1, "image/png")])
}

/// The asking program: a client of its launch's private bus, subscribed to
/// the portal's answers.
pub(super) struct Asking {
    client: BusClient,
    tokens: u32,
}

impl Asking {
    pub(super) fn new(client: BusClient) -> Self {
        let mut asking = Self { client, tokens: 0 };
        asking.client.subscribe(&format!(
            "type='signal',interface='{REQUEST}',member='Response'"
        ));
        asking
    }

    pub(super) fn ask(
        &mut self,
        session: &mut HeadlessSession,
        method: &str,
        title: &str,
        entries: Vec<Value>,
    ) -> String {
        self.ask_parented(session, method, "", title, entries)
    }

    fn ask_parented(
        &mut self,
        session: &mut HeadlessSession,
        method: &str,
        parent: &str,
        title: &str,
        mut entries: Vec<Value>,
    ) -> String {
        self.tokens += 1;
        entries.push(entry(
            "handle_token",
            Value::Str(format!("ask{}", self.tokens)),
        ));
        let serial = self.client.begin_call(
            Message::call(PORTAL, PORTAL_PATH, FILE_CHOOSER, method).with_body(vec![
                Value::Str(parent.to_owned()),
                Value::Str(title.to_owned()),
                options(entries),
            ]),
        );
        let mut reply = None;
        session.wait_for("the portal to take the file question", |_| {
            reply = self.client.poll_reply(serial);
            reply.is_some()
        });
        let reply = reply
            .expect("the wait saw the reply")
            .unwrap_or_else(|error| panic!("the portal refused {method}: {error:#}"));
        match reply.body.first() {
            Some(Value::ObjectPath(path)) => path.clone(),
            other => panic!("{method} answered no request handle: {other:?}"),
        }
    }

    pub(super) fn response(
        &mut self,
        session: &mut HeadlessSession,
        request: &str,
    ) -> (u32, BTreeMap<String, Value>) {
        let mut found = None;
        session.wait_for("the portal to answer the file question", |_| {
            found = self
                .client
                .take_signals(|signal| {
                    signal.path.as_deref() == Some(request) && signal.is(REQUEST, "Response")
                })
                .into_iter()
                .next();
            found.is_some()
        });
        let signal = found.expect("the wait took the answer");
        let [Value::Uint32(code), Value::Array { items, .. }] = signal.body.as_slice() else {
            panic!("an answer of another shape: {:?}", signal.body);
        };
        let results = items
            .iter()
            .map(|item| match item {
                Value::DictEntry(key, value) => match (key.as_ref(), value.as_ref()) {
                    (Value::Str(key), Value::Variant(value)) => {
                        (key.clone(), value.as_ref().clone())
                    }
                    other => panic!("a result entry of another shape: {other:?}"),
                },
                other => panic!("a result of another shape: {other:?}"),
            })
            .collect();
        (*code, results)
    }

    fn answered(&mut self, request: &str) -> bool {
        self.client
            .signals()
            .iter()
            .any(|signal| signal.path.as_deref() == Some(request) && signal.is(REQUEST, "Response"))
    }
}

#[test]
fn a_parented_question_preserves_exact_x_crossings_focus_and_the_original_response() {
    use super::x_probe::{InputModel, XEvent};
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::single("Virtual-1", 1800, 1200)
            .x_servers()
            .application(StandIn::seedterm())
            .application(StandIn::file_explorer()),
    );
    let files = files(&session);
    let (launch, _terminal, display) = session.open_terminal();
    let mut parent = session.x_connect(display);
    let xid = parent.create_window(
        &mut session,
        "Chooser parent",
        (1400, 900),
        InputModel::Passive,
    );
    let parent_id = session.window_id("Chooser parent");
    let parent_rectangle = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|window| window.id == parent_id)
        .unwrap()
        .rectangle;
    let parent_client = session.client_rectangle(parent_id);
    let bus = session.private_bus_without_document_services(&launch);
    let mut asking = Asking::new(bus.client());
    // An unparented fallback would follow this pointer instead. The parent
    // placement must remain tied to the exported window's authenticated launch.
    session.move_pointer(crate::model::Point {
        x: 1790.0,
        y: 1190.0,
    });
    let before = session.launches().len();
    let request = asking.ask_parented(
        &mut session,
        "OpenFile",
        &format!("x11:{xid:x}"),
        "Exact parent",
        vec![entry("current_folder", path_value(&files.open))],
    );
    let mut chooser = Chooser::started(&mut session, before, &files.open);
    let chooser_id = session.window_id("File question");
    let placement = chooser.launch.rectangle;
    assert_eq!(middle(placement), middle(parent_rectangle));
    assert_eq!(chooser.claim(&mut session)["title"], "Exact parent");
    // The program opened this dialog by itself, so once its window puts the
    // question it settles before its client gets the pointer or a press.
    session.advance(Duration::from_millis(500));
    assert_eq!(session.runtime.wayland.focused_window, Some(chooser_id));
    assert!(!asking.answered(&request));

    let exposed = crate::model::Point {
        x: f64::from(parent_client.x + 24),
        y: f64::from(parent_client.y + parent_client.height / 2),
    };
    assert!(exposed.x + 16.0 < f64::from(placement.x));
    parent.sync(&mut session);
    let entered = parent.mark();
    session.move_pointer(exposed);
    session.x_wait(
        &mut parent,
        "the parent receiving the initial pointer",
        |_, parent| {
            parent
                .since(entered)
                .contains(&XEvent::Enter { window: xid })
        },
    );
    parent.sync(&mut session);
    let departed = parent.mark();
    chooser.probe.forget_events(&mut session);
    let delta = f64::from(placement.x + 24) - exposed.x;
    session.move_pointer_by(delta, 0.0);
    session.x_wait(&mut parent, "the exact parent departure", |_, parent| {
        parent
            .since(departed)
            .contains(&XEvent::Leave { window: xid })
    });
    session.roundtrip(&mut chooser.probe);
    assert!(
        chooser.probe.has_pointer_enter(chooser.window),
        "the destination client did not consume the crossing"
    );
    let returned = parent.mark();
    session.move_pointer_by(-delta, 0.0);
    session.x_wait(&mut parent, "the exact parent re-entry", |_, parent| {
        parent
            .since(returned)
            .contains(&XEvent::Enter { window: xid })
    });
    // No corrective motion between re-entry and this click: an unframed
    // departure delta must not displace the first press on return.
    let pressed = parent.mark();
    session.button(true);
    session.button(false);
    session.x_wait(
        &mut parent,
        "the exposed parent consuming the press",
        |_, parent| {
            parent.since(pressed).iter().any(|event| {
            matches!(event, XEvent::ButtonPress { window, button: 1, .. } if *window == xid)
        })
        },
    );
    assert_eq!(session.runtime.wayland.focused_window, Some(parent_id));
    assert!(
        !asking.answered(&request),
        "focusing the parent answered its pending question"
    );
    // The question stands in the place of the window it asks for, as a dialog
    // that window's program opened would: the press on the parent leaves it in
    // front, and a press on it gives it the keyboard back.
    assert!(
        session.in_front(chooser_id),
        "the press on the parent stood the parent in front of its question"
    );
    let question = middle(session.client_rectangle(chooser_id));
    session.click(question);
    assert_eq!(session.runtime.wayland.focused_window, Some(chooser_id));
    session.advance(Duration::from_secs(2));
    assert!(
        !asking.answered(&request),
        "elapsed observer time supplied a chooser answer"
    );
    chooser.choose(&mut session, &[&files.open.join("alpha.txt")], &[], 0);
    let (code, results) = asking.response(&mut session, &request);
    assert_eq!(code, SUCCESS);
    assert_eq!(
        strings(&results["uris"]),
        [uri(&files.open.join("alpha.txt"))]
    );
    chooser.probe.close_window(&mut session, chooser.window);
    parent.destroy(&mut session, xid);
    assert_eq!(session.launches().len(), before + 1);
}

#[test]
fn a_live_x_parent_from_another_launch_cannot_place_or_open_a_question() {
    use super::x_probe::InputModel;
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .x_servers()
            .application(StandIn::seedterm())
            .application(StandIn::file_explorer()),
    );
    let files = files(&session);
    let (_, _terminal, display) = session.open_terminal_titled("Parent owner");
    let mut parent = session.x_connect(display);
    let xid = parent.create_window(
        &mut session,
        "Foreign parent",
        (500, 400),
        InputModel::Passive,
    );
    let (other, _other_terminal, _) = session.open_terminal_titled("Other caller");
    let bus = session.private_bus_without_document_services(&other);
    let mut asking = Asking::new(bus.client());
    let before = session.launches().len();
    let request = asking.ask_parented(
        &mut session,
        "OpenFile",
        &format!("x11:{xid:x}"),
        "Foreign question",
        vec![entry("current_folder", path_value(&files.open))],
    );
    let (code, results) = asking.response(&mut session, &request);
    assert_eq!((code, results.len()), (2, 0));
    // The exact refusal is the positive completion before this absence check.
    assert_eq!(session.launches().len(), before);
    parent.destroy(&mut session, xid);
}

/// File Explorer as the desktop started it to put one question: its launch,
/// the ticket its environment names and the window it opened.
pub(super) struct Chooser {
    pub(super) launch: StartedLaunch,
    ticket: String,
    pub(super) probe: Probe,
    pub(super) window: usize,
}

impl Chooser {
    pub(super) fn started(session: &mut HeadlessSession, before: usize, folder: &Path) -> Self {
        session.wait_for(
            "the desktop to start File Explorer for the question",
            |session| session.launches().len() > before,
        );
        let launch = match &session.launches()[before..] {
            [HeadlessLaunch::Started(launch)] if launch.application_id == FILE_EXPLORER => {
                launch.clone()
            }
            other => panic!("the question started {other:?}, not one File Explorer"),
        };
        let ticket = launch
            .environment
            .get("SEEDDESK_DESKTOP_REQUEST")
            .and_then(|ticket| ticket.to_str())
            .expect("File Explorer was not told which question it puts")
            .to_owned();
        assert!(ticket.starts_with("file-chooser:"), "{ticket}");
        assert_eq!(
            launch
                .parameters
                .get(crate::desktop_protocol::REPOSITORY_APP_OPEN_PATH_PARAMETER)
                .map(Vec::as_slice),
            Some(folder.as_os_str().as_encoded_bytes()),
            "File Explorer was not opened in the folder asked for"
        );
        let mut probe = session.connect_launch(&launch);
        let window = probe.create_window(session, "File question", (720, 520), None);
        session.roundtrip(&mut probe);
        Self {
            launch,
            ticket,
            probe,
            window,
        }
    }

    pub(super) fn call(&self, session: &mut HeadlessSession, operation: Json) -> Json {
        session.ask_desktop_service(
            &self.launch,
            &json!({"service": "file_chooser", "version": 1,
                    "ticket": self.ticket, "operation": operation}),
        )
    }

    pub(super) fn claim(&self, session: &mut HeadlessSession) -> Json {
        let answer = self.call(session, json!({"operation": "claim"}));
        assert_eq!(answer["result"], json!("asked"), "{answer}");
        answer["question"].clone()
    }

    pub(super) fn choose(
        &self,
        session: &mut HeadlessSession,
        paths: &[&Path],
        choices: &[(&str, &str)],
        filter: usize,
    ) {
        let answer = self.call(
            session,
            json!({"operation": "choose",
                   "paths": paths.iter().map(|path| path.as_os_str().as_encoded_bytes()).collect::<Vec<_>>(),
                   "choices": choices,
                   "filter": filter,
                   "replacing": Vec::<Vec<u8>>::new()}),
        );
        assert_eq!(answer["result"], json!("accepted"), "{answer}");
    }

    fn asked_to_close(&mut self, session: &mut HeadlessSession) -> bool {
        session.roundtrip(&mut self.probe);
        self.probe.state.windows[self.window].close_requested
    }
}

pub(super) fn uri(path: &Path) -> String {
    format!("file://{}", path.display())
}

fn strings(value: &Value) -> Vec<String> {
    match value {
        Value::Array { items, .. } => items
            .iter()
            .map(|item| item.as_str().expect("a string").to_owned())
            .collect(),
        other => panic!("not a list of strings: {other:?}"),
    }
}

pub(super) struct Files {
    pub(super) open: PathBuf,
    pub(super) folder: PathBuf,
    pub(super) save: PathBuf,
}

pub(super) fn files(session: &HeadlessSession) -> Files {
    let root = session.directory().join("home/chooser");
    let files = Files {
        open: root.join("open"),
        folder: root.join("chosen-folder"),
        save: root.join("save"),
    };
    for directory in [&files.open, &files.folder, &files.save] {
        fs::create_dir_all(directory).expect("make a folder a question is asked about");
    }
    for (name, contents) in [
        ("alpha.txt", "alpha"),
        ("bravo.txt", "bravo"),
        ("photo.png", "png"),
    ] {
        seeddesk_atomic_file::write(files.open.join(name), contents)
            .expect("write a file a question is asked about");
    }
    files
}

pub(super) fn start() -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(StandIn::seedterm())
            .application(StandIn::file_explorer()),
    )
}

#[test]
fn a_file_question_is_put_in_file_explorer_and_answered_with_exactly_what_it_chose() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let files = files(&session);
    let terminal = launch_terminal(&mut session);
    let bus = session.private_bus_without_document_services(&terminal);
    let mut asking = Asking::new(bus.client());

    let version = asking.client.call_ok(
        Message::call(
            PORTAL,
            PORTAL_PATH,
            "org.freedesktop.DBus.Properties",
            "Get",
        )
        .with_body(vec![
            Value::Str(FILE_CHOOSER.to_owned()),
            Value::Str("version".to_owned()),
        ]),
    );
    assert_eq!(version, [Value::Variant(Box::new(Value::Uint32(4)))]);

    let before = session.launches().len();
    let request = asking.ask(
        &mut session,
        "OpenFile",
        "Open documents",
        vec![
            entry("accept_label", Value::Str("_Take".to_owned())),
            entry("current_folder", path_value(&files.open)),
            entry("multiple", Value::Bool(true)),
            entry(
                "filters",
                Value::Array {
                    element: "(sa(us))".to_owned(),
                    items: vec![text_filter(), image_filter()],
                },
            ),
            entry("current_filter", text_filter()),
            entry(
                "choices",
                Value::Array {
                    element: "(ssa(ss)s)".to_owned(),
                    items: vec![
                        Value::Struct(vec![
                            Value::Str("encoding".to_owned()),
                            Value::Str("Encoding".to_owned()),
                            Value::Array {
                                element: "(ss)".to_owned(),
                                items: vec![
                                    Value::Struct(vec![
                                        Value::Str("utf8".to_owned()),
                                        Value::Str("Unicode".to_owned()),
                                    ]),
                                    Value::Struct(vec![
                                        Value::Str("latin1".to_owned()),
                                        Value::Str("Western".to_owned()),
                                    ]),
                                ],
                            },
                            Value::Str("utf8".to_owned()),
                        ]),
                        Value::Struct(vec![
                            Value::Str("readonly".to_owned()),
                            Value::Str("Read only".to_owned()),
                            Value::Array {
                                element: "(ss)".to_owned(),
                                items: Vec::new(),
                            },
                            Value::Str("false".to_owned()),
                        ]),
                    ],
                },
            ),
        ],
    );
    let mut chooser = Chooser::started(&mut session, before, &files.open);
    let question = chooser.claim(&mut session);
    assert_eq!(
        (
            &question["title"],
            &question["accept"],
            &question["asking"],
            &question["multiple"]
        ),
        (
            &json!("Open documents"),
            &json!("Take"),
            &json!("open_file"),
            &json!(true)
        ),
        "{question}"
    );
    assert_eq!(question["active_filter"], json!(0));
    assert_eq!(
        question["filters"],
        json!([
            {"label": "Text documents", "rules": [[0, "*.txt"]]},
            {"label": "PNG images", "rules": [[1, "image/png"]]},
        ])
    );
    let choices = question["choices"].as_array().expect("the chooser choices");
    assert_eq!(
        choices.len(),
        3,
        "two client choices and one owned access choice"
    );
    assert_eq!(
        choices[..2]
            .iter()
            .map(|choice| (choice["id"].clone(), choice["selected"].clone()))
            .collect::<Vec<_>>(),
        [
            (json!("encoding"), json!("utf8")),
            (json!("readonly"), json!("false"))
        ]
    );
    let access = &choices[2];
    let access_id = access["id"].as_str().expect("the owned access identity");
    let nonce = access_id
        .strip_prefix("seeddesk-open-access-")
        .expect("the desktop-owned choice has its own namespace");
    assert_eq!(nonce.len(), 32);
    assert!(nonce
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    assert_eq!(access["selected"], "read_only");
    assert_eq!(
        access["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option[0].clone())
            .collect::<Vec<_>>(),
        [json!("read_only"), json!("editable")]
    );
    assert!(
        !asking.answered(&request),
        "the program was answered before anything was chosen"
    );
    let (alpha, bravo) = (files.open.join("alpha.txt"), files.open.join("bravo.txt"));
    chooser.choose(
        &mut session,
        &[&alpha, &bravo],
        &[("encoding", "latin1"), ("readonly", "true")],
        0,
    );
    let (code, results) = asking.response(&mut session, &request);
    assert_eq!(code, SUCCESS);
    assert_eq!(strings(&results["uris"]), [uri(&alpha), uri(&bravo)]);
    assert_eq!(
        results["choices"],
        Value::Array {
            element: "(ss)".to_owned(),
            items: vec![
                Value::Struct(vec![
                    Value::Str("encoding".to_owned()),
                    Value::Str("latin1".to_owned())
                ]),
                Value::Struct(vec![
                    Value::Str("readonly".to_owned()),
                    Value::Str("true".to_owned())
                ]),
            ],
        }
    );
    assert_eq!(results["current_filter"], text_filter());
    // File Explorer closes its own window after the desktop accepts its
    // answer. Only withdrawal and revocation ask that window to close.
    let answered_window = session.window_id("File question");
    chooser.probe.close_window(&mut session, chooser.window);
    assert!(
        session
            .runtime
            .wayland
            .windows
            .iter()
            .all(|window| window.id != answered_window),
        "the answered chooser kept its destroyed window"
    );

    let before = session.launches().len();
    let request = asking.ask(
        &mut session,
        "OpenFile",
        "Open a picture",
        vec![
            entry("current_folder", path_value(&files.open)),
            entry(
                "filters",
                Value::Array {
                    element: "(sa(us))".to_owned(),
                    items: vec![text_filter(), image_filter()],
                },
            ),
            entry("current_filter", image_filter()),
        ],
    );
    let chooser = Chooser::started(&mut session, before, &files.open);
    assert_eq!(chooser.claim(&mut session)["active_filter"], json!(1));
    let photo = files.open.join("photo.png");
    chooser.choose(&mut session, &[&photo], &[], 1);
    let (code, results) = asking.response(&mut session, &request);
    assert_eq!(code, SUCCESS);
    assert_eq!(strings(&results["uris"]), [uri(&photo)]);
    assert_eq!(results["current_filter"], image_filter());

    let before = session.launches().len();
    let request = asking.ask(
        &mut session,
        "OpenFile",
        "Choose a folder",
        vec![
            entry("directory", Value::Bool(true)),
            entry("current_folder", path_value(&files.folder)),
        ],
    );
    let chooser = Chooser::started(&mut session, before, &files.folder);
    assert_eq!(chooser.claim(&mut session)["asking"], json!("open_folder"));
    chooser.choose(&mut session, &[&files.folder], &[], 0);
    let (code, results) = asking.response(&mut session, &request);
    assert_eq!(code, SUCCESS);
    assert_eq!(strings(&results["uris"]), [uri(&files.folder)]);

    let before = session.launches().len();
    let request = asking.ask(
        &mut session,
        "SaveFile",
        "Store the report",
        vec![
            entry("current_folder", path_value(&files.save)),
            entry("current_name", Value::Str("report.txt".to_owned())),
        ],
    );
    let chooser = Chooser::started(&mut session, before, &files.save);
    let question = chooser.claim(&mut session);
    assert_eq!(
        (&question["asking"], &question["name"]),
        (&json!("save_file"), &json!("report.txt")),
        "{question}"
    );
    let report = files.save.join("report.txt");
    chooser.choose(&mut session, &[&report], &[], 0);
    let (code, results) = asking.response(&mut session, &request);
    assert_eq!(code, SUCCESS);
    assert_eq!(strings(&results["uris"]), [uri(&report)]);

    let before = session.launches().len();
    let request = asking.ask(
        &mut session,
        "OpenFile",
        "Open nothing",
        vec![entry("current_folder", path_value(&files.open))],
    );
    let chooser = Chooser::started(&mut session, before, &files.open);
    chooser.claim(&mut session);
    let answer = chooser.call(&mut session, json!({"operation": "cancel"}));
    assert_eq!(answer["result"], json!("accepted"), "{answer}");
    let (code, results) = asking.response(&mut session, &request);
    assert_eq!((code, results.len()), (CANCELLED, 0));
    drop(bus);
}

#[test]
fn a_file_question_its_program_withdraws_or_leaves_sends_its_window_away() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let files = files(&session);
    let terminal = launch_terminal(&mut session);
    let bus = session.private_bus_without_document_services(&terminal);

    let mut asking = Asking::new(bus.client());
    let before = session.launches().len();
    let request = asking.ask(
        &mut session,
        "OpenFile",
        "Withdrawn",
        vec![entry("current_folder", path_value(&files.open))],
    );
    let mut chooser = Chooser::started(&mut session, before, &files.open);
    chooser.claim(&mut session);
    let serial = asking
        .client
        .begin_call(Message::call(PORTAL, &request, REQUEST, "Close"));
    let mut closed = None;
    session.wait_for("the portal to close the request", |_| {
        closed = asking.client.poll_reply(serial);
        closed.is_some()
    });
    closed
        .expect("the wait saw the reply")
        .expect("Request.Close is accepted");
    session.wait_for(
        "the withdrawn question's window to be asked to go",
        |session| chooser.asked_to_close(session),
    );
    let late = chooser.call(&mut session, json!({"operation": "cancel"}));
    assert_eq!(
        late["result"],
        json!("unavailable"),
        "a withdrawn question was still there to answer: {late}"
    );

    let mut leaving = Asking::new(bus.client());
    let before = session.launches().len();
    leaving.ask(
        &mut session,
        "OpenFile",
        "Left",
        vec![entry("current_folder", path_value(&files.open))],
    );
    let mut chooser = Chooser::started(&mut session, before, &files.open);
    chooser.claim(&mut session);
    drop(leaving);
    session.wait_for(
        "the window of a question whose program left to be asked to go",
        |session| chooser.asked_to_close(session),
    );
    drop(asking);
    drop(bus);
}

#[test]
fn saving_several_files_preserves_names_and_replacement_requires_explicit_approval() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let files = files(&session);
    let terminal = launch_terminal(&mut session);
    let bus = session.private_bus_without_document_services(&terminal);
    let mut asking = Asking::new(bus.client());
    let before = session.launches().len();
    let request = asking.ask(
        &mut session,
        "SaveFiles",
        "Save both",
        vec![
            entry("current_folder", path_value(&files.save)),
            entry(
                "files",
                Value::Array {
                    element: "ay".into(),
                    items: vec![
                        path_value(Path::new("one.txt")),
                        path_value(Path::new("two.txt")),
                    ],
                },
            ),
        ],
    );
    let chooser = Chooser::started(&mut session, before, &files.save);
    let question = chooser.claim(&mut session);
    assert_eq!(question["asking"], json!("save_files"));
    assert_eq!(
        question["save_files"],
        json!([b"one.txt".to_vec(), b"two.txt".to_vec()])
    );
    chooser.choose(&mut session, &[&files.save], &[], 0);
    let (code, results) = asking.response(&mut session, &request);
    assert_eq!(code, SUCCESS);
    assert_eq!(
        strings(&results["uris"]),
        [
            uri(&files.save.join("one.txt")),
            uri(&files.save.join("two.txt"))
        ]
    );

    let existing = files.save.join("existing.txt");
    seeddesk_atomic_file::write(&existing, "original").expect("an existing destination");
    for approved in [false, true] {
        let before = session.launches().len();
        let request = asking.ask(
            &mut session,
            "SaveFile",
            "Replace",
            vec![entry("current_file", path_value(&existing))],
        );
        let chooser = Chooser::started(&mut session, before, &files.save);
        let question = chooser.claim(&mut session);
        assert_eq!(question["name"], json!("existing.txt"));
        let replacing = if approved {
            vec![existing.as_os_str().as_encoded_bytes()]
        } else {
            Vec::new()
        };
        let answer = chooser.call(
            &mut session,
            json!({
                "operation": "choose", "paths": [existing.as_os_str().as_encoded_bytes()],
                "choices": [], "filter": 0, "replacing": replacing,
            }),
        );
        assert_eq!(answer["result"], json!("accepted"));
        let (code, results) = asking.response(&mut session, &request);
        if approved {
            assert_eq!(code, SUCCESS, "an explicit replacement was refused");
            assert_eq!(strings(&results["uris"]), [uri(&existing)]);
        } else {
            assert_eq!(
                code, 2,
                "an existing file was released without replacement approval"
            );
            assert!(results.is_empty());
        }
        assert_eq!(
            fs::read_to_string(&existing).unwrap(),
            "original",
            "the chooser wrote the destination itself"
        );
    }
}

/// Lock revokes an already claimed question and refuses a later one without
/// launching a chooser over the lock curtain.
#[test]
fn locking_revokes_a_pending_file_question_and_refuses_new_questions() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let files = files(&session);
    let terminal = launch_terminal(&mut session);
    let bus = session.private_bus_without_document_services(&terminal);
    let mut asking = Asking::new(bus.client());
    let before = session.launches().len();
    let request = asking.ask(
        &mut session,
        "OpenFile",
        "Pending",
        vec![entry("current_folder", path_value(&files.open))],
    );
    let mut chooser = Chooser::started(&mut session, before, &files.open);
    chooser.claim(&mut session);
    session.chord(&[keys::LEFT_META], keys::L);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    let (code, results) = asking.response(&mut session, &request);
    assert_eq!((code, results.len()), (CANCELLED, 0));
    session.wait_for("the revoked chooser to close", |session| {
        chooser.asked_to_close(session)
    });
    let before = session.launches().len();
    let denied = asking.ask(
        &mut session,
        "OpenFile",
        "Locked",
        vec![entry("current_folder", path_value(&files.open))],
    );
    let (code, results) = asking.response(&mut session, &denied);
    assert_eq!((code, results.len()), (CANCELLED, 0));
    assert_eq!(
        session.launches().len(),
        before,
        "a request refused while locked launched a window"
    );
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
}

#[test]
fn paged_file_selection_crosses_the_authenticated_relay_and_retains_a_failed_attempt() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let files = files(&session);
    let terminal = launch_terminal(&mut session);
    let bus = session.private_bus_without_document_services(&terminal);
    let mut asking = Asking::new(bus.client());
    let before = session.launches().len();
    let request = asking.ask(
        &mut session,
        "OpenFile",
        "Paged selection",
        vec![
            entry("current_folder", path_value(&files.open)),
            entry("multiple", Value::Bool(true)),
        ],
    );
    let mut chooser = Chooser::started(&mut session, before, &files.open);
    chooser.claim(&mut session);
    assert_eq!(
        chooser.call(&mut session, json!({"operation":"capabilities"}))["paged_selection"],
        true
    );
    let paths: Vec<_> = (0..300)
        .map(|i| {
            use std::os::unix::ffi::OsStringExt;
            let mut name = format!("{i:03}-{}.txt", "a".repeat(180)).into_bytes();
            if i == 0 {
                name[4] = 0xff;
            }
            let path = files.open.join(std::ffi::OsString::from_vec(name));
            seeddesk_atomic_file::write(&path, b"selected").unwrap();
            path
        })
        .collect();
    // A failed preparation is an exceptional notice in the same chooser;
    // it does not answer the program or lose that window's selection.
    chooser.call(
        &mut session,
        json!({"operation":"begin","transfer":"failed","choices":[],"filter":0}),
    );
    chooser.call(&mut session,json!({"operation":"append","transfer":"failed","sequence":0,"paths":[files.open.join("missing").as_os_str().as_encoded_bytes()],"replacing":[]}));
    assert_eq!(
        chooser.call(
            &mut session,
            json!({"operation":"submit","transfer":"failed","pages":1})
        )["result"],
        "pending"
    );
    session.wait_for("preparation failure in the retained chooser", |session| {
        chooser.call(session, json!({"operation":"status","transfer":"failed"}))["result"]
            == "unavailable"
    });
    assert!(!asking.answered(&request));
    chooser.call(
        &mut session,
        json!({"operation":"begin","transfer":"corrected","choices":[],"filter":0}),
    );
    for (sequence, page) in paths.chunks(40).enumerate() {
        assert_eq!(chooser.call(&mut session,json!({"operation":"append","transfer":"corrected","sequence":sequence,"paths":page.iter().map(|p|p.as_os_str().as_encoded_bytes()).collect::<Vec<_>>(),"replacing":[]}))["result"],"acknowledged");
    }
    let pages = paths.len().div_ceil(40);
    assert_eq!(
        chooser.call(
            &mut session,
            json!({"operation":"submit","transfer":"corrected","pages":pages})
        )["result"],
        "pending"
    );
    let (code, results) = asking.response(&mut session, &request);
    assert_eq!(code, SUCCESS);
    let mut expected = paths.iter().map(|p| uri(p)).collect::<Vec<_>>();
    expected[0] = format!(
        "file://{}/000-%FF{}.txt",
        files.open.display(),
        "a".repeat(179)
    );
    assert_eq!(strings(&results["uris"]), expected);
    assert_eq!(
        chooser.call(
            &mut session,
            json!({"operation":"status","transfer":"corrected"})
        )["result"],
        "accepted"
    );
    chooser.probe.close_window(&mut session, chooser.window);
}
