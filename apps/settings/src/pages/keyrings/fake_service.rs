//! Runs a real dbus-daemon and Secret Service wire responder so signature or argument-order bugs
//! fail in tests instead of on user keyrings.
//! Mirrors the bus setup in crates/seeddesk-session-policy/src/keyring.rs.

use std::path::PathBuf;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use seeddesk_app_services::dbus::{
    daemon_listening, Connection, Message, Value, MESSAGE_TYPE_METHOD_CALL,
    MESSAGE_TYPE_METHOD_RETURN, MESSAGE_TYPE_SIGNAL,
};

use crate::pages::keyrings::secrets::{
    COLLECTION_INTERFACE, CONTENT_TYPE, DEFAULT_ALIAS, ITEM_ATTRIBUTES_PROPERTY, ITEM_INTERFACE,
    ITEM_LABEL_PROPERTY, NO_PROMPT, PROMPT_INTERFACE, PROPERTIES_INTERFACE, SERVICE,
    SERVICE_INTERFACE, SERVICE_PATH,
};

const BUS_SERVICE: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";
const BUS_INTERFACE: &str = "org.freedesktop.DBus";
/// A name request answered "you are the first owner of it".
const PRIMARY_OWNER: u64 = 1;

const PATIENCE: Duration = Duration::from_secs(20);
const SERVICE_TICK: Duration = Duration::from_millis(20);

/// The prompt path a refusing service hands back instead of doing the work.
pub const A_REAL_PROMPT: &str = "/org/freedesktop/secrets/prompt/p1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Behaviour {
    /// gnome-keyring: everything works, and nothing ever prompts.
    Ordinary,
    AlwaysPrompts,
}

#[derive(Clone, Debug)]
struct Collection {
    path: String,
    label: String,
    locked: bool,
    created: u64,
    modified: u64,
    items: Vec<Item>,
}

#[derive(Clone, Debug)]
struct Item {
    path: String,
    label: String,
    attributes: Vec<(String, String)>,
    secret: String,
    created: u64,
    modified: u64,
}

struct Service {
    collections: Vec<Collection>,
    default: Option<String>,
    behaviour: Behaviour,
    next_path: u64,
    /// Opened session paths, tracked so secret requests reject fabricated session paths.
    sessions: Vec<String>,
    /// Newly created item paths queued to broadcast as D-Bus signals, matching real Secret Service
    /// behavior.
    announced: Vec<String>,
}

impl Service {
    fn new(behaviour: Behaviour) -> Self {
        Self {
            collections: vec![
                Collection {
                    path: "/org/freedesktop/secrets/collection/login".to_owned(),
                    label: "Login".to_owned(),
                    locked: false,
                    created: 1_700_000_000,
                    modified: 1_700_000_100,
                    items: vec![
                        Item {
                            path: "/org/freedesktop/secrets/collection/login/1".to_owned(),
                            label: "Mail".to_owned(),
                            attributes: vec![
                                ("service".to_owned(), "mail.example.com".to_owned()),
                                ("username".to_owned(), "seeddesk".to_owned()),
                            ],
                            secret: "correct horse".to_owned(),
                            created: 1_700_000_200,
                            modified: 1_700_000_300,
                        },
                        Item {
                            path: "/org/freedesktop/secrets/collection/login/2".to_owned(),
                            label: "Router".to_owned(),
                            attributes: vec![("host".to_owned(), "192.0.2.1".to_owned())],
                            secret: "battery staple".to_owned(),
                            created: 1_700_000_400,
                            modified: 1_700_000_400,
                        },
                    ],
                },
                Collection {
                    path: "/org/freedesktop/secrets/collection/backups".to_owned(),
                    label: "Backups".to_owned(),
                    locked: true,
                    created: 1_700_000_500,
                    modified: 1_700_000_500,
                    items: Vec::new(),
                },
            ],
            default: Some("/org/freedesktop/secrets/collection/login".to_owned()),
            behaviour,
            next_path: 100,
            sessions: Vec::new(),
            announced: Vec::new(),
        }
    }

    fn collection(&mut self, path: &str) -> Option<&mut Collection> {
        self.collections
            .iter_mut()
            .find(|collection| collection.path == path)
    }

    fn item(&mut self, path: &str) -> Option<&mut Item> {
        self.collections
            .iter_mut()
            .flat_map(|collection| collection.items.iter_mut())
            .find(|item| item.path == path)
    }

    fn fresh(&mut self, prefix: &str) -> String {
        self.next_path += 1;
        format!("{prefix}/{}", self.next_path)
    }
}

struct Bus {
    daemon: Child,
    directory: PathBuf,
    /// Where the daemon said it listens, kept open for as long as it runs.
    _said: Option<ChildStdout>,
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

pub struct FakeKeyring {
    _bus: Bus,
    socket: PathBuf,
    stop: Arc<AtomicBool>,
    served: Option<JoinHandle<()>>,
}

impl Drop for FakeKeyring {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(served) = self.served.take() {
            let _ = served.join();
        }
    }
}

impl FakeKeyring {
    pub fn start(behaviour: Behaviour) -> Self {
        Self::with_service(Some(behaviour), false)
    }

    /// A bus with nothing at all on the keyring's name, which is what a
    /// machine without a keyring looks like.
    pub fn without_service() -> Self {
        Self::with_service(None, false)
    }

    /// A bus with something holding the keyring's name that never answers a
    /// call, which is what a wedged service looks like.
    pub fn silent() -> Self {
        Self::with_service(None, true)
    }

    fn with_service(behaviour: Option<Behaviour>, silent: bool) -> Self {
        let bus = start_bus();
        let socket = bus.directory.join("socket");
        let stop = Arc::new(AtomicBool::new(false));
        let served = match (behaviour, silent) {
            (Some(behaviour), _) => {
                let (started, ready) = std::sync::mpsc::channel();
                let served = serve(socket.clone(), Arc::clone(&stop), started, Some(behaviour));
                ready
                    .recv_timeout(PATIENCE)
                    .expect("the fake keyring never took its name");
                Some(served)
            }
            (None, true) => {
                let (started, ready) = std::sync::mpsc::channel();
                let served = serve(socket.clone(), Arc::clone(&stop), started, None);
                ready
                    .recv_timeout(PATIENCE)
                    .expect("the silent holder never took its name");
                Some(served)
            }
            (None, false) => None,
        };
        Self {
            _bus: bus,
            socket,
            stop,
            served,
        }
    }

    pub fn connect(&self) -> Connection {
        let mut connection = Connection::connect(&self.socket).expect("join the test bus");
        connection
            .set_read_timeout(Duration::from_secs(10))
            .expect("bound the test's reads");
        connection
    }

    pub fn connect_impatiently(&self) -> Connection {
        let mut connection = Connection::connect(&self.socket).expect("join the test bus");
        connection
            .set_read_timeout(Duration::from_millis(250))
            .expect("bound the test's reads");
        connection
    }

    pub fn address(&self) -> String {
        format!("unix:path={}", self.socket.display())
    }
}

/// Use temp_dir (not OUT_DIR) to stay under the ~100-byte Unix socket path limit, keyed per-process
/// and per-call for concurrent gates and tests.
fn start_bus() -> Bus {
    static MADE: AtomicU64 = AtomicU64::new(0);
    let directory = std::env::temp_dir()
        .join("seeddesk-keyring-tests")
        .join(std::process::id().to_string())
        .join(MADE.fetch_add(1, Ordering::Relaxed).to_string());
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("a directory for a session bus");
    let socket = directory.join("socket");
    assert!(
        socket.as_os_str().len() < 100,
        "a unix socket path is bounded, and {} is already too long",
        socket.display()
    );
    // Omit service dirs so D-Bus never activates the host keyring; custom policy must allow
    // receiving or replies are silently dropped.
    let configuration = directory.join("bus.conf");
    seeddesk_atomic_file::write(
        &configuration,
        format!(
            "<!DOCTYPE busconfig PUBLIC \
             \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \
             \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n\
             <busconfig>\n\
             <type>session</type>\n\
             <listen>unix:path={}</listen>\n\
             <policy context=\"default\">\n\
             <allow send_destination=\"*\"/>\n\
             <allow send_type=\"signal\"/>\n\
             <allow receive_sender=\"*\"/>\n\
             <allow own=\"*\"/>\n\
             </policy>\n\
             </busconfig>\n",
            socket.display()
        ),
    )
    .expect("describe the test's own bus");
    let mut daemon = Command::new("/usr/bin/dbus-daemon")
        .args([
            "--nofork",
            "--nopidfile",
            "--print-address",
            &format!("--config-file={}", configuration.display()),
        ])
        .env("XDG_RUNTIME_DIR", &directory)
        .stdout(Stdio::piped())
        .spawn()
        .expect("SeedDesk requires dbus-daemon, and so does this test");
    let mut said = daemon.stdout.take();
    let listening = said.as_mut().is_some_and(|said| {
        let deadline = Instant::now() + PATIENCE;
        daemon_listening(said, &|| deadline.checked_duration_since(Instant::now()))
    });
    let bus = Bus {
        daemon,
        directory,
        _said: said,
    };
    assert!(listening, "the session bus never said it listens");
    bus
}

fn serve(
    socket: PathBuf,
    stop: Arc<AtomicBool>,
    started: std::sync::mpsc::Sender<()>,
    behaviour: Option<Behaviour>,
) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let mut connection = Connection::connect(&socket).expect("the service joins its bus");
        let owned = connection
            .call(
                Message::call(
                    BUS_SERVICE,
                    BUS_PATH,
                    BUS_INTERFACE,
                    "RequestName",
                    vec![Value::Str(SERVICE.to_owned()), Value::U32(0)],
                ),
                &mut seeddesk_app_services::dbus::NoCalls,
            )
            .expect("ask for the keyring's name");
        assert_eq!(
            owned.body.first().and_then(Value::as_u64),
            Some(PRIMARY_OWNER),
            "the fake keyring did not receive the name"
        );
        started.send(()).ok();

        let mut service = behaviour.map(Service::new);
        while !stop.load(Ordering::Relaxed) {
            let arrived = match connection.wait_for_message(SERVICE_TICK) {
                Ok(arrived) => arrived,
                Err(_) => return,
            };
            let Some(call) = arrived else { continue };
            if call.kind != MESSAGE_TYPE_METHOD_CALL {
                continue;
            }
            let Some(service) = service.as_mut() else {
                // The silent holder: the call is received and never answered,
                // which is exactly the failure this exists to reproduce.
                continue;
            };
            let answer = answer_call(service, &call);
            if connection.send(answer).is_err() {
                return;
            }
            // Broadcast item-creation signals on the bus like a real keyring so listening windows
            // see external changes.
            for made in std::mem::take(&mut service.announced) {
                let collection = collection_of(service, &made)
                    .map_or_else(|| SERVICE_PATH.to_owned(), |one| one.path.clone());
                let mut signal = Message::call(
                    "",
                    &collection,
                    COLLECTION_INTERFACE,
                    "ItemCreated",
                    vec![Value::ObjectPath(made)],
                );
                signal.kind = MESSAGE_TYPE_SIGNAL;
                signal.destination = None;
                if connection.send(signal).is_err() {
                    return;
                }
            }
        }
    })
}

fn answer_call(service: &mut Service, call: &Message) -> Message {
    assert_eq!(
        call.destination.as_deref(),
        Some(SERVICE),
        "a call reached the keyring addressed to something else"
    );
    let path = call.path.clone().unwrap_or_default();
    match call.addressed() {
        (SERVICE_INTERFACE, "OpenSession") => {
            assert_eq!(
                call.body,
                vec![
                    Value::Str("plain".to_owned()),
                    Value::Variant(Box::new(Value::Str(String::new()))),
                ],
                "the session was not asked for in plain"
            );
            let session = service.fresh("/org/freedesktop/secrets/session");
            service.sessions.push(session.clone());
            reply(
                call,
                vec![
                    Value::Variant(Box::new(Value::Str(String::new()))),
                    Value::ObjectPath(session),
                ],
            )
        }
        (SERVICE_INTERFACE, "ReadAlias") => {
            assert_eq!(call.body[0].as_str(), Some(DEFAULT_ALIAS));
            reply(
                call,
                vec![Value::ObjectPath(
                    service
                        .default
                        .clone()
                        .unwrap_or_else(|| NO_PROMPT.to_owned()),
                )],
            )
        }
        (SERVICE_INTERFACE, "SetAlias") => {
            assert_eq!(call.body[0].as_str(), Some(DEFAULT_ALIAS));
            let named = call.body[1].as_str().unwrap_or_default().to_owned();
            if service.collection(&named).is_none() {
                return missing(call);
            }
            service.default = Some(named);
            reply(call, Vec::new())
        }
        (SERVICE_INTERFACE, "Lock") => {
            let named: Vec<String> = call.body[0]
                .as_items()
                .expect("Lock takes an array of paths")
                .iter()
                .filter_map(|value| value.as_str().map(str::to_owned))
                .collect();
            if service.behaviour == Behaviour::AlwaysPrompts {
                return reply(
                    call,
                    vec![
                        Value::Array {
                            element: "o".to_owned(),
                            items: Vec::new(),
                        },
                        Value::ObjectPath(A_REAL_PROMPT.to_owned()),
                    ],
                );
            }
            let mut locked = Vec::new();
            for one in named {
                if let Some(collection) = service.collection(&one) {
                    collection.locked = true;
                    locked.push(Value::ObjectPath(one));
                }
            }
            reply(
                call,
                vec![
                    Value::Array {
                        element: "o".to_owned(),
                        items: locked,
                    },
                    Value::ObjectPath(NO_PROMPT.to_owned()),
                ],
            )
        }
        (PROPERTIES_INTERFACE, "GetAll") => properties(service, call, &path),
        (PROPERTIES_INTERFACE, "Get") => {
            let interface = call.body[0].as_str().unwrap_or_default().to_owned();
            let name = call.body[1].as_str().unwrap_or_default().to_owned();
            match (interface.as_str(), name.as_str()) {
                (SERVICE_INTERFACE, "Collections") => reply(
                    call,
                    vec![Value::Variant(Box::new(Value::Array {
                        element: "o".to_owned(),
                        items: service
                            .collections
                            .iter()
                            .map(|collection| Value::ObjectPath(collection.path.clone()))
                            .collect(),
                    }))],
                ),
                (COLLECTION_INTERFACE, "Items") => {
                    let Some(collection) = service.collection(&path) else {
                        return missing(call);
                    };
                    if collection.locked {
                        return locked(call);
                    }
                    let items = collection
                        .items
                        .iter()
                        .map(|item| Value::ObjectPath(item.path.clone()))
                        .collect();
                    reply(
                        call,
                        vec![Value::Variant(Box::new(Value::Array {
                            element: "o".to_owned(),
                            items,
                        }))],
                    )
                }
                _ => unknown(call),
            }
        }
        (PROPERTIES_INTERFACE, "Set") => {
            let interface = call.body[0].as_str().unwrap_or_default().to_owned();
            let name = call.body[1].as_str().unwrap_or_default().to_owned();
            let value = call.body[2].clone();
            match (interface.as_str(), name.as_str()) {
                (COLLECTION_INTERFACE, "Label") => {
                    let Some(collection) = service.collection(&path) else {
                        return missing(call);
                    };
                    if collection.locked {
                        return locked(call);
                    }
                    collection.label = value.as_str().unwrap_or_default().to_owned();
                    reply(call, Vec::new())
                }
                (ITEM_INTERFACE, "Label" | "Attributes") => {
                    if collection_of(service, &path).is_some_and(|collection| collection.locked) {
                        return locked(call);
                    }
                    let Some(item) = service.item(&path) else {
                        return missing(call);
                    };
                    if name == "Label" {
                        item.label = value.as_str().unwrap_or_default().to_owned();
                    } else {
                        item.attributes = value.as_pairs();
                    }
                    item.modified += 1;
                    reply(call, Vec::new())
                }
                _ => unknown(call),
            }
        }
        (COLLECTION_INTERFACE, "CreateItem") => {
            let properties = call.body[0].clone();
            let secret = call.body[1].clone();
            assert_eq!(
                call.body[2],
                Value::Bool(false),
                "an item this window makes never silently replaces another"
            );
            let label = properties
                .entry(ITEM_LABEL_PROPERTY)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let attributes = properties
                .entry(ITEM_ATTRIBUTES_PROPERTY)
                .map(Value::as_pairs)
                .unwrap_or_default();
            let text = text_of(service, &secret);
            if service.behaviour == Behaviour::AlwaysPrompts {
                return reply(
                    call,
                    vec![
                        Value::ObjectPath(NO_PROMPT.to_owned()),
                        Value::ObjectPath(A_REAL_PROMPT.to_owned()),
                    ],
                );
            }
            if service
                .collection(&path)
                .is_none_or(|collection| collection.locked)
            {
                return locked(call);
            }
            let made = service.fresh(&path);
            let collection = service
                .collection(&path)
                .expect("the keyring is still there");
            collection.items.push(Item {
                path: made.clone(),
                label,
                attributes,
                secret: text,
                created: 1_700_100_000,
                modified: 1_700_100_000,
            });
            service.announced.push(made.clone());
            reply(
                call,
                vec![
                    Value::ObjectPath(made),
                    Value::ObjectPath(NO_PROMPT.to_owned()),
                ],
            )
        }
        (COLLECTION_INTERFACE, "Delete") => {
            if service.behaviour == Behaviour::AlwaysPrompts {
                return reply(call, vec![Value::ObjectPath(A_REAL_PROMPT.to_owned())]);
            }
            let was = service.collections.len();
            service
                .collections
                .retain(|collection| collection.path != path);
            if service.collections.len() == was {
                return missing(call);
            }
            if service.default.as_deref() == Some(path.as_str()) {
                service.default = None;
            }
            reply(call, vec![Value::ObjectPath(NO_PROMPT.to_owned())])
        }
        (ITEM_INTERFACE, "GetSecret") => {
            let session = call.body[0].as_str().unwrap_or_default().to_owned();
            assert!(
                service.sessions.contains(&session),
                "a secret was asked for on a session nobody opened"
            );
            if collection_of(service, &path).is_some_and(|collection| collection.locked) {
                return locked(call);
            }
            let Some(item) = service.item(&path) else {
                return missing(call);
            };
            let text = item.secret.clone();
            reply(call, vec![secret_of(&session, &text)])
        }
        (ITEM_INTERFACE, "SetSecret") => {
            let text = text_of(service, &call.body[0]);
            if collection_of(service, &path).is_some_and(|collection| collection.locked) {
                return locked(call);
            }
            let Some(item) = service.item(&path) else {
                return missing(call);
            };
            item.secret = text;
            item.modified += 1;
            reply(call, Vec::new())
        }
        (ITEM_INTERFACE, "Delete") => {
            if service.behaviour == Behaviour::AlwaysPrompts {
                return reply(call, vec![Value::ObjectPath(A_REAL_PROMPT.to_owned())]);
            }
            let mut removed = false;
            for collection in &mut service.collections {
                let was = collection.items.len();
                collection.items.retain(|item| item.path != path);
                removed |= collection.items.len() != was;
            }
            if removed {
                reply(call, vec![Value::ObjectPath(NO_PROMPT.to_owned())])
            } else {
                missing(call)
            }
        }
        (PROMPT_INTERFACE, "Dismiss") => {
            assert_eq!(
                path, A_REAL_PROMPT,
                "a prompt nobody handed out was dismissed"
            );
            reply(call, Vec::new())
        }
        _ => unknown(call),
    }
}

fn properties(service: &mut Service, call: &Message, path: &str) -> Message {
    let interface = call.body[0].as_str().unwrap_or_default().to_owned();
    if interface == COLLECTION_INTERFACE {
        let Some(collection) = service.collection(path) else {
            return missing(call);
        };
        return reply(
            call,
            vec![Value::options([
                ("Label".to_owned(), Value::Str(collection.label.clone())),
                ("Locked".to_owned(), Value::Bool(collection.locked)),
                ("Created".to_owned(), Value::U64(collection.created)),
                ("Modified".to_owned(), Value::U64(collection.modified)),
            ])],
        );
    }
    if interface == ITEM_INTERFACE {
        let shut = collection_of(service, path).is_some_and(|collection| collection.locked);
        let Some(item) = service.item(path) else {
            return missing(call);
        };
        if shut {
            return locked(call);
        }
        return reply(
            call,
            vec![Value::options([
                ("Label".to_owned(), Value::Str(item.label.clone())),
                (
                    "Attributes".to_owned(),
                    Value::pairs(item.attributes.iter().cloned()),
                ),
                ("Locked".to_owned(), Value::Bool(false)),
                ("Created".to_owned(), Value::U64(item.created)),
                ("Modified".to_owned(), Value::U64(item.modified)),
            ])],
        );
    }
    unknown(call)
}

fn collection_of<'a>(service: &'a Service, item: &str) -> Option<&'a Collection> {
    service
        .collections
        .iter()
        .find(|collection| item.starts_with(&format!("{}/", collection.path)))
}

fn text_of(service: &Service, secret: &Value) -> String {
    let fields = secret.as_items().expect("a secret is a structure");
    assert_eq!(fields.len(), 4, "a secret has four fields");
    let session = fields[0].as_str().unwrap_or_default().to_owned();
    assert!(
        service.sessions.contains(&session),
        "a secret arrived on a session nobody opened"
    );
    assert_eq!(
        fields[1].as_bytes(),
        Some(Vec::new()),
        "a plain session sends no parameters"
    );
    assert_eq!(fields[3].as_str(), Some(CONTENT_TYPE));
    String::from_utf8(fields[2].as_bytes().expect("a secret's bytes")).expect("this test's text")
}

fn secret_of(session: &str, text: &str) -> Value {
    Value::Struct(vec![
        Value::ObjectPath(session.to_owned()),
        Value::bytes(&[]),
        Value::bytes(text.as_bytes()),
        Value::Str(CONTENT_TYPE.to_owned()),
    ])
}

fn reply(call: &Message, body: Vec<Value>) -> Message {
    let mut answer = Message::reply_to(call);
    answer.kind = MESSAGE_TYPE_METHOD_RETURN;
    answer.body = body;
    answer
}

fn missing(call: &Message) -> Message {
    Message::error_to(
        call,
        "org.freedesktop.Secret.Error.NoSuchObject",
        "no such object",
    )
}

fn locked(call: &Message) -> Message {
    Message::error_to(
        call,
        "org.freedesktop.Secret.Error.IsLocked",
        "the keyring is locked",
    )
}

fn unknown(call: &Message) -> Message {
    Message::error_to(
        call,
        "org.freedesktop.DBus.Error.UnknownMethod",
        "the fake keyring was asked something the real one is never asked",
    )
}
