//! Disposable D-Bus and libnm integration checks; no host bus or network is used.
use crate::{
    client::{Client, Command},
    enterprise::{Config, Method, Secret, Trust},
    enterprise_client::{Event, SavedEdit},
    enterprise_custody::{Envelope, Operation},
    nm,
};
use seeddesk_app_services::dbus::{Connection, Message, Value};
use seeddesk_app_services::test_support::Directory;
use std::os::unix::process::CommandExt;
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, Command as Process, Stdio},
    time::Duration,
};
pub const PROFILE: &str = "/org/freedesktop/NetworkManager/Settings/1";
// Bound this test suite to one private manager at a time, even when Cargo has many workers.
static FIXTURE_SLOT: std::sync::Mutex<()> = std::sync::Mutex::new(());
pub const STARTUP_BUDGET: Duration = Duration::from_secs(45);
pub struct Fixture {
    _slot: std::sync::MutexGuard<'static, ()>,
    child: Child,
    pub directory: Directory,
    pub client: Client,
}
// Starting a private manager is an explicit fixture operation, never an implicit default.
#[allow(clippy::new_without_default)]
impl Fixture {
    pub fn new() -> Self {
        Self::start(false)
            .unwrap_or_else(|directory| panic!("private fixture readiness: {:?}", directory.path))
    }
    pub fn start(inject_stop: bool) -> Result<Self, Directory> {
        let slot = FIXTURE_SLOT
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // PID namespaces can reuse the same process names in concurrent jobs.
        // The test runtime owns this scratch root until this test's process ends.
        let directory = Directory::new("eap-fixture");
        let socket = directory.join("bus");
        let mut process = Process::new("python3");
        process
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/nm_fixture.py"))
            .arg(&socket)
            .process_group(0)
            .stdout(Stdio::piped());
        if inject_stop {
            process.arg("--stop-during-startup");
        }
        let mut child = process.spawn().expect(
            "python3, PyGObject and libnm are required for the enterprise contract fixture",
        );
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut line = String::new();
            let result = BufReader::new(stdout).read_line(&mut line).map(|_| line);
            let _ = tx.send(result);
        });
        let ready = rx.recv_timeout(STARTUP_BUDGET);
        if !matches!(&ready,Ok(Ok(line)) if line.trim()=="READY") {
            stop_fixture_group(&mut child);
            let _ = reader.join();
            if !inject_stop {
                eprintln!("Private NetworkManager fixture readiness failed ({ready:?}). Startup stages: {}",std::fs::read_to_string(directory.join("startup.txt")).unwrap_or_else(|_|"Python did not publish a startup stage".into()));
            }
            return Err(directory);
        }
        reader.join().unwrap();
        let client = match Connection::connect(&socket).and_then(Client::from_connection) {
            Ok(client) => client,
            Err(error) => {
                stop_fixture_group(&mut child);
                panic!("Fixture client could not connect: {error}");
            }
        };
        Ok(Self {
            _slot: slot,
            child,
            directory,
            client,
        })
    }
    pub fn call(&mut self, member: &str, body: Vec<Value>) -> Message {
        self.client
            .call(Message::call(
                nm::SERVICE,
                "/fixture",
                "org.seeddesk.NetworkFixture",
                member,
                body,
            ))
            .unwrap()
    }
    pub fn scenario(&mut self, name: &str) {
        self.call("Scenario", vec![Value::Str(name.into())]);
    }
    pub fn written(&mut self) -> Value {
        self.call("Written", vec![]).body.remove(0)
    }
    pub fn calls(&mut self) -> Vec<String> {
        self.call("Calls", vec![]).body[0]
            .as_items()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    }
    pub fn events(&mut self) -> Vec<Event> {
        self.client.poll_enterprise().unwrap()
    }
    pub fn execute(&mut self, command: &Command) -> Vec<Event> {
        self.client.carry_out(command).unwrap();
        self.events()
    }
    pub fn certificates(&self) -> (String, String) {
        let cert = self.directory.join("client.pem");
        let key = self.directory.join("client.key");
        let mut child = Process::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-days",
                "1",
                "-subj",
                "/CN=fixture.example.test",
                "-passout",
                "stdin",
                "-out",
            ])
            .arg(&cert)
            .arg("-keyout")
            .arg(&key)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"fixture-key-passphrase\n")
            .unwrap();
        assert!(child.wait().unwrap().success());
        (
            std::fs::canonicalize(cert)
                .unwrap()
                .to_str()
                .unwrap()
                .into(),
            std::fs::canonicalize(key).unwrap().to_str().unwrap().into(),
        )
    }
}
fn stop_fixture_group(child: &mut Child) {
    // The still-unreaped child reserves this process-group identity. Kill its bus too.
    let _ = Process::new("kill")
        .args(["-KILL", "--", &format!("-{}", child.id())])
        .status();
    let _ = child.wait();
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.client.call(Message::call(
            nm::SERVICE,
            "/fixture",
            "org.seeddesk.NetworkFixture",
            "Quit",
            vec![],
        ));
        let _ = self.child.wait();
    }
}
pub fn config(method: Method, inner: Option<usize>) -> Config {
    Config {
        method: Some(method),
        inner,
        identity: "account@example.test".into(),
        anonymous: if method == Method::Tls {
            String::new()
        } else {
            "anonymous@example.test".into()
        },
        trust: Trust::System,
        domain: "radius.example.test".into(),
        ..Default::default()
    }
}
pub fn command(config: Config) -> Command {
    Command::Enterprise {
        token: 1,
        device: "/device/1".into(),
        access_point: "/ap/1".into(),
        name: "Campus".into(),
        ssid: b"Campus".to_vec(),
        config: Box::new(config),
        secret: Secret("fixture-password".into()),
        saved: None,
        custody: None,
    }
}
pub fn saved(events: &[Event]) -> SavedEdit {
    events
        .iter()
        .rev()
        .find_map(|e| {
            if let Event::Saved { saved, .. } = e {
                Some(saved.clone())
            } else {
                None
            }
        })
        .expect("saved profile event")
}
pub fn succeeded(events: &[Event]) {
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::Finished { result: Ok(_), .. })),
        "{events:?}"
    );
}
pub fn failed(events: &[Event]) {
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::Finished { result: Err(_), .. })),
        "{events:?}"
    );
}

pub fn admitted(fixture: &mut Fixture, config: Config) -> (Command, std::sync::Arc<Operation>) {
    let owner = fixture.client.network_manager_owner().unwrap();
    let operation = Operation::new(1, owner, b"Campus".to_vec());
    let mut cmd = command(config);
    if let Command::Enterprise { custody, .. } = &mut cmd {
        *custody = Some(Envelope::new(operation.clone()));
    }
    (cmd, operation)
}

impl Fixture {
    pub fn expire_custody(&mut self) {
        self.client
            .enterprise_custody
            .as_mut()
            .expect("admitted custody")
            .deadline = Some(std::time::Instant::now());
    }
    pub fn require_credentials(&mut self, profile: &str) {
        self.client.agent.notice = Some(profile.into());
    }
}
