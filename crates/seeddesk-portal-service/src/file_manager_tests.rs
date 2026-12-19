//! FileManager1 over a real private bus: a program in a sandbox is refused
//! alike whatever it names, and programs outside a sandbox keep their answers.

use super::*;
use crate::test_dbus::{ask, current_uid, wait_for_name_owner, PolicyServer, TestDbusDaemon};
use std::sync::Mutex;

struct Helper {
    bus: Option<TestDbusDaemon>,
    confined: Arc<AtomicBool>,
    shown: Arc<Mutex<Vec<Request>>>,
    thread: Option<std::thread::JoinHandle<Result<()>>>,
    _desktop: PolicyServer,
}

impl Helper {
    fn start() -> Self {
        let bus = TestDbusDaemon::start();
        let shown = Arc::new(Mutex::new(Vec::new()));
        let recorded = shown.clone();
        let desktop = PolicyServer::start("file-manager", None, move |incoming| {
            // The helper's relay registration asks for no answer.
            if incoming.register_principal_relay {
                return;
            }
            let request: Request = serde_json::from_slice(&incoming.body).unwrap();
            assert!(matches!(request, Request::Show { .. }), "{request:?}");
            recorded.lock().unwrap().push(request);
            let reply = serde_json::to_vec(&Reply::Accepted {
                version: wire::VERSION,
                correlations: Vec::new(),
            })
            .unwrap();
            let _ = desktop_service::answer_call(&incoming.connection, &reply);
        });
        let confined = Arc::new(AtomicBool::new(true));
        let classifier = confined.clone();
        let socket = bus.socket();
        let policy = desktop.endpoint().path().to_path_buf();
        let thread = std::thread::spawn(move || {
            serve_on(
                &socket,
                current_uid(),
                &policy,
                || Ok(None),
                move |_| classifier.load(Ordering::Acquire),
            )
        });
        let mut client = bus.open();
        wait_for_name_owner(&mut client, NAME, Duration::from_secs(20));
        Self {
            bus: Some(bus),
            confined,
            shown,
            thread: Some(thread),
            _desktop: desktop,
        }
    }

    fn client(&self) -> Connection {
        self.bus.as_ref().unwrap().open()
    }

    fn shown(&self) -> usize {
        self.shown.lock().unwrap().len()
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // The helper ends when its bus goes away.
        drop(self.bus.take());
        if let Some(thread) = self.thread.take() {
            if !std::thread::panicking() {
                thread.join().unwrap().unwrap();
            }
        }
    }
}

fn show(client: &mut Connection, member: &str, uris: &[String]) -> Message {
    ask(
        client,
        NAME,
        PATH,
        INTERFACE,
        member,
        vec![
            Value::strings(uris.iter().cloned()),
            Value::Str(String::new()),
        ],
    )
}

fn uri(path: &Path) -> String {
    format!("file://{}", escaped(path))
}

fn escaped(path: &Path) -> String {
    path.as_os_str()
        .as_encoded_bytes()
        .iter()
        .map(|&byte| {
            if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn assert_error(answer: &Message, name: &str, text: &str) {
    assert_eq!(answer.kind, MessageKind::Error, "{answer:?}");
    assert_eq!(answer.error_name.as_deref(), Some(name), "{answer:?}");
    assert_eq!(answer.body, vec![Value::Str(text.to_owned())], "{answer:?}");
}

#[test]
fn a_program_in_a_sandbox_is_refused_alike_and_nothing_reaches_the_desktop() {
    seeddesk_test_seal::seal_test!();
    let clock = tempfile::tempdir().unwrap();
    seeddesk_core::clock::harness::HarnessClock::install(clock.path());
    let scratch = tempfile::tempdir().unwrap();
    let folder = scratch.path().join("shown");
    fs::create_dir(&folder).unwrap();
    let file = scratch.path().join("file");
    seeddesk_atomic_file::write(&file, b"data").unwrap();
    let missing = scratch.path().join("missing");
    let helper = Helper::start();
    let mut client = helper.client();

    let all_escaped = |path: &Path| {
        let bytes = path.as_os_str().as_encoded_bytes();
        let escaped = bytes[1..]
            .iter()
            .map(|byte| format!("%{byte:02x}"))
            .collect::<String>();
        format!("/{escaped}")
    };
    let text = escaped(&folder);
    let (parent, name) = (escaped(scratch.path()), "shown");
    let spellings = vec![
        uri(&folder),
        format!("file://localhost{text}"),
        format!("file://LOCALHOST{text}"),
        format!("FILE://{text}"),
        format!("file:{text}"),
        format!("file://{text}/"),
        format!("file:///{text}"),
        format!("file://{parent}/./{name}"),
        format!("file://{text}/."),
        format!("file://{text}/../{name}"),
        format!("file://{parent}/show%6e"),
        format!("file://{parent}/show%6E"),
        format!("file://{}", all_escaped(&folder)),
        format!("file://{text}//"),
        format!("file:///{}", text[1..].replace('/', "%2F")),
        format!("file://localhost{}", all_escaped(&folder)),
    ];
    assert_eq!(spellings.len(), 16);
    for uris in [
        vec![uri(&folder)],
        vec![uri(&missing)],
        vec![uri(&file)],
        spellings,
    ] {
        assert_error(&show(&mut client, "ShowFolders", &uris), DENIED, CONFINED);
    }
    assert_error(
        &show(&mut client, "ShowItems", &[uri(&missing.join("item"))]),
        DENIED,
        CONFINED,
    );

    // The same connection outside a sandbox: its answer arrives only after
    // the helper handled every earlier call, and none of them asked the
    // desktop.
    helper.confined.store(false, Ordering::Release);
    assert_error(
        &show(&mut client, "ShowFolders", &[uri(&missing)]),
        FAILED,
        NOT_SHOWN,
    );
    assert_eq!(helper.shown(), 0);
}

#[test]
fn a_program_outside_a_sandbox_keeps_its_answers() {
    seeddesk_test_seal::seal_test!();
    let clock = tempfile::tempdir().unwrap();
    seeddesk_core::clock::harness::HarnessClock::install(clock.path());
    let scratch = tempfile::tempdir().unwrap();
    let folder = scratch.path().join("shown");
    fs::create_dir(&folder).unwrap();
    let helper = Helper::start();
    helper.confined.store(false, Ordering::Release);
    let mut client = helper.client();

    assert_error(
        &show(
            &mut client,
            "ShowFolders",
            &[uri(&scratch.path().join("missing"))],
        ),
        FAILED,
        NOT_SHOWN,
    );
    assert_eq!(helper.shown(), 0);
    let answer = show(&mut client, "ShowFolders", &[uri(&folder)]);
    assert_eq!(answer.kind, MessageKind::MethodReturn, "{answer:?}");
    let shown = helper.shown.lock().unwrap().clone();
    let [Request::Show {
        kind: Kind::Folders,
        paths,
        ..
    }] = shown.as_slice()
    else {
        panic!("{shown:?}")
    };
    assert_eq!(paths, &[folder.as_os_str().as_encoded_bytes().to_vec()]);
}

#[test]
fn this_test_process_is_not_confined() {
    seeddesk_test_seal::seal_test!();
    assert!(!caller_is_confined(std::process::id()));
}
