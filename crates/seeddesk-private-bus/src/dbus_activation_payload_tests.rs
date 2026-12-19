//! Holder payload tests with owned local daemons and acknowledged boundaries.

use super::*;
use crate::dbus::{MessageKind, Value};
use dbus_activation_payload::{
    decode, decode_arguments, encode, launch_arguments, launch_parameters, ActivationCall,
    ActivationPayload, MAX_PAYLOAD_BYTES,
};
use seeddesk_core::{
    application_activation as admission,
    clock::harness::HarnessClock,
    dbus::owned_value::OwnedValue,
    desktop_protocol::{
        validate_application_registry, validate_launch_parameters, ApplicationDisplayServer,
        ApplicationSource, ApplicationSpec, ApplicationValue, ApplicationWorkingDirectory,
        MAX_LAUNCH_PARAMETER_BYTES,
    },
    desktop_service,
    service_principal::DelegatedProcessIdentity,
};
use seeddesk_test_seal::process::{Birth, OwnedProcess, ProcessIdentity, ProcessSpec};
use serde::{Deserialize, Serialize};
use std::{
    io::Write,
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
};

const SERVICE: &str = "a.seeddesk.Activation-Target";
const HELPER: &str = "dbus_activation_payload_tests::activation_helper";
const ROLE: &str = "SEEDDESK_TEST_PAYLOAD_ROLE";
const PEER: &str = "SEEDDESK_TEST_PAYLOAD_PEER";
const INPUT: &str = "SEEDDESK_TEST_PAYLOAD_INPUT";
const MODE: &str = "SEEDDESK_TEST_PAYLOAD_MODE";
const REFUSED: &str = "SEEDDESK_TEST_PAYLOAD_REFUSED";
const CONFIG: &str = "SEEDDESK_TEST_PAYLOAD_CONFIG";
const ENDPOINT: &str = "SEEDDESK_TEST_PAYLOAD_ENDPOINT";
const SERVICE_CONTROL: &str = "SEEDDESK_TEST_PAYLOAD_SERVICE_CONTROL";
const GUARD: Duration = Duration::from_secs(30);

fn action(target: Option<Value>) -> ActivationPayload {
    ActivationPayload {
        call: ActivationCall::ActivateAction {
            action: "app.open-item".into(),
            target: target.map(|value| OwnedValue::from_value(&value).unwrap()),
        },
    }
}

/// Resolve the same slots the broker resolves: each runtime value is appended
/// to its declared literal prefix, in registry argument order.
fn arguments(payload: &ActivationPayload) -> Vec<OsString> {
    let parameters = launch_parameters(payload).unwrap();
    let mut arguments = vec![OsString::from(SERVICE)];
    arguments.extend(parameter_arguments(&parameters));
    arguments
}

fn parameter_arguments(parameters: &std::collections::BTreeMap<String, Vec<u8>>) -> Vec<OsString> {
    let mut arguments = Vec::new();
    for slot in launch_arguments() {
        let (name, prefix, suffix) = match slot {
            ApplicationValue::LaunchParameter {
                name,
                prefix,
                suffix,
            }
            | ApplicationValue::OptionalLaunchParameter {
                name,
                prefix,
                suffix,
            } => (name, prefix, suffix),
            _ => panic!("payload declaration must be a launch parameter"),
        };
        if let Some(value) = parameters.get(&name) {
            let mut bytes = prefix.into_bytes();
            bytes.extend_from_slice(value);
            bytes.extend_from_slice(suffix.as_bytes());
            arguments.push(OsString::from_vec(bytes));
        }
    }
    arguments
}

#[test]
fn open_preserves_opaque_uri_bytes_and_exact_signature_with_existing_slots() {
    let uris = vec![
        "mailto:one@example.org?cc=two%2Btag%40example.org&bcc=secret%40example.org&subject=%24%28text%29&body=%60ticks%60%0D%0A%F0%9F%93%A7&attachment=file%3A%2F%2F%2Ftmp%2Fraw%25FF".to_owned(),
        "custom+scheme:opaque%2f%2F%2520?keep=one&keep=two#part".to_owned(),
    ];
    let payload = ActivationPayload {
        call: ActivationCall::Open { uris: uris.clone() },
    };
    let (_, decoded) = payload_activation_arguments(&arguments(&payload)).unwrap();
    assert_eq!(decoded, payload);
    let platform = activation_platform_data(Some("open-proof"), Some("open-startup"));
    let (member, body) = decoded.application_call(platform.clone()).unwrap();
    assert_eq!(member, "Open");
    assert_eq!(
        body,
        vec![
            Value::Array {
                element: "s".into(),
                items: uris.into_iter().map(Value::Str).collect(),
            },
            platform
        ]
    );
    assert_eq!(
        body.iter().map(Value::signature).collect::<String>(),
        "asa{sv}"
    );
    Message::call(
        SERVICE,
        &dbus_application_object_path(SERVICE),
        APPLICATION_INTERFACE,
        member,
    )
    .with_body(body)
    .encode(1)
    .unwrap();

    let budget = dbus_activation_payload::MAX_SINGLE_OPEN_URI_BYTES;
    let payload = ActivationPayload {
        call: ActivationCall::Open {
            uris: vec![format!("mailto:{}", "x".repeat(budget - 7))],
        },
    };
    assert_eq!(encode(&payload).unwrap().len(), MAX_PAYLOAD_BYTES);
    assert_eq!(launch_parameters(&payload).unwrap().len(), 8);
    assert_eq!(
        payload_activation_arguments(&arguments(&payload))
            .unwrap()
            .1,
        payload
    );
    let mut too_large = payload;
    let ActivationCall::Open { uris } = &mut too_large.call else {
        unreachable!()
    };
    uris[0].push('x');
    assert!(encode(&too_large).is_err());
}

#[test]
fn invalid_open_payloads_are_refused_without_echoing_content_or_dropping_uris() {
    for uris in [
        vec![],
        vec!["private-content"],
        vec!["1bad:private-content"],
        vec!["mailto:valid@example.org", "mailto:private-content\n"],
        vec!["mailto:private-content\0"],
        vec!["mailto:private content"],
    ] {
        let payload = ActivationPayload {
            call: ActivationCall::Open {
                uris: uris.into_iter().map(str::to_owned).collect(),
            },
        };
        for error in [
            encode(&payload).unwrap_err(),
            decode(&serde_json::to_vec(&payload).unwrap()).unwrap_err(),
        ] {
            assert!(!error.to_string().contains("private-content"));
        }
    }
    for malformed in [
        br#"{"call":{"kind":"open","uris":["mailto:private-content"],"unix_fd":0}}"#.as_slice(),
        br#"{"call":{"kind":"open","uris":[{"unix_fd":0}]}}"#,
        br#"{"call":{"kind":"open","uris":["mailto:private-content"]},"token":"private-content"}"#,
    ] {
        assert!(!decode(malformed)
            .unwrap_err()
            .to_string()
            .contains("private-content"));
    }
    // Each quote needs JSON escaping; an unescaped-length budget is never
    // permission to exceed the envelope after serialization.
    let payload = ActivationPayload {
        call: ActivationCall::Open {
            uris: vec![format!("custom:{}", "\"".repeat(MAX_PAYLOAD_BYTES / 2))],
        },
    };
    assert!(encode(&payload).is_err());
}

#[test]
fn typed_targets_and_no_target_preserve_the_exact_application_call() {
    for target in [
        None,
        Some(Value::Array {
            element: "s".into(),
            items: vec![],
        }),
        Some(Value::Array {
            element: "{sv}".into(),
            items: vec![],
        }),
        Some(Value::Array {
            element: "(ii)".into(),
            items: vec![],
        }),
        Some(Value::Struct(vec![
            Value::Array {
                element: "u".into(),
                items: vec![],
            },
            Value::Bytes(vec![]),
            Value::Variant(Box::new(Value::Str(
                "a target with $(text) and `ticks`".into(),
            ))),
        ])),
    ] {
        let payload = action(target.clone());
        assert_eq!(decode(&encode(&payload).unwrap()).unwrap(), payload);
        let (_, decoded) = payload_activation_arguments(&arguments(&payload)).unwrap();
        assert_eq!(decoded, payload);
        let platform = activation_platform_data(Some("click-proof"), Some("startup-proof"));
        let (member, body) = decoded.application_call(platform.clone()).unwrap();
        assert_eq!(member, "ActivateAction");
        assert_eq!(body[0], Value::Str("app.open-item".into()));
        assert_eq!(
            body[1],
            Value::Array {
                element: "v".into(),
                items: target
                    .into_iter()
                    .map(|value| Value::Variant(Box::new(value)))
                    .collect(),
            }
        );
        assert_eq!(body[2], platform);
        Message::call(
            SERVICE,
            &dbus_application_object_path(SERVICE),
            APPLICATION_INTERFACE,
            member,
        )
        .with_body(body.clone())
        .encode(1)
        .unwrap();
        assert_eq!(
            body.iter().map(Value::signature).collect::<String>(),
            "sava{sv}"
        );
    }
    let payload = ActivationPayload {
        call: ActivationCall::Activate {},
    };
    let platform = activation_platform_data(None, None);
    assert_eq!(
        payload.application_call(platform.clone()).unwrap(),
        ("Activate", vec![platform])
    );
}

#[test]
fn malformed_oversized_payloads_actions_services_and_descriptors_are_refused() {
    for malformed in [
        b"".as_slice(),
        b"not json",
        b"{}",
        br#"{"call":{"kind":"activate","target":null}}"#,
        br#"{"call":{"kind":"activate"},"service":"private-content"}"#,
        br#"{"call":{"kind":"activate"},"token":"private-content"}"#,
        br#"{"call":{"kind":"unknown-private-content"}}"#,
        br#"{"call":{"kind":"activate_action","action":"open","target":{"unix_fd":0}}}"#,
    ] {
        let error = decode(malformed).unwrap_err().to_string();
        assert!(!error.contains("private-content"));
    }
    let mut padded = encode(&ActivationPayload {
        call: ActivationCall::Activate {},
    })
    .unwrap();
    padded.resize(MAX_PAYLOAD_BYTES, b' ');
    assert!(decode(&padded).is_ok());
    padded.push(b' ');
    assert!(decode(&padded).is_err());
    for name in [
        "",
        "bad/action",
        "bad_action",
        "line\nbreak",
        "é",
        &"a".repeat(129),
    ] {
        let payload = ActivationPayload {
            call: ActivationCall::ActivateAction {
                action: name.into(),
                target: None,
            },
        };
        assert!(encode(&payload).is_err());
        assert!(decode(&serde_json::to_vec(&payload).unwrap()).is_err());
    }
    let payload = ActivationPayload {
        call: ActivationCall::ActivateAction {
            action: "a".repeat(128),
            target: None,
        },
    };
    assert!(encode(&payload).is_ok());
    for fd in [
        Value::UnixFd(0),
        Value::Variant(Box::new(Value::UnixFd(0))),
        Value::Array {
            element: "h".into(),
            items: vec![],
        },
    ] {
        assert!(OwnedValue::from_value(&fd).is_err());
    }
    let payload = action(None);
    for service in [
        "",
        ":1.42",
        "org..Target",
        "org.example.7Target",
        "org.example.Target\n",
        &format!("a.{}", "x".repeat(254)),
    ] {
        let mut input = arguments(&payload);
        input[0] = service.into();
        assert!(payload_activation_arguments(&input).is_err());
    }
    assert!(payload_activation_arguments(&[]).is_err());
    assert!(payload_activation_arguments(&[SERVICE.into()]).is_err());
    let mut input = arguments(&payload);
    input[0] = OsString::from_vec(vec![0xff]);
    assert!(payload_activation_arguments(&input).is_err());
}

#[test]
fn launch_slots_fit_existing_bounds_and_reject_sparse_reordered_arguments() {
    let payload = action(Some(Value::Str("€".repeat(3500))));
    let slots = launch_arguments();
    assert_eq!(slots.len(), 8);
    let parameters = launch_parameters(&payload).unwrap();
    assert!(parameters.len() > 1);
    assert!(parameters
        .values()
        .all(|value| value.len() <= MAX_LAUNCH_PARAMETER_BYTES && !value.contains(&0)));
    let spec = ApplicationSpec {
        launcher: None,
        id: "payload-launch".into(),
        source: ApplicationSource::Bundled {
            artifact: "seeddesk-session-bus-holder".into(),
        },
        arguments: std::iter::once(ApplicationValue::Literal {
            text: DBUS_ACTIVATE_PAYLOAD_ARGUMENT.into(),
        })
        .chain(std::iter::once(ApplicationValue::Literal {
            text: SERVICE.into(),
        }))
        .chain(slots)
        .collect(),
        working_directory: ApplicationWorkingDirectory::SessionHome,
        environment: Default::default(),
        display_server: ApplicationDisplayServer::Wayland,
        background: None,
    };
    validate_application_registry(std::slice::from_ref(&spec)).unwrap();
    validate_launch_parameters(&spec, &parameters).unwrap();
    let input = arguments(&payload);
    assert_eq!(payload_activation_arguments(&input).unwrap().1, payload);
    let mut sparse = input.clone();
    sparse.remove(1);
    assert!(payload_activation_arguments(&sparse).is_err());
    let mut reordered = input.clone();
    reordered.swap(1, 2);
    assert!(payload_activation_arguments(&reordered).is_err());
    let mut repeated = input.clone();
    repeated[2] = repeated[1].clone();
    assert!(payload_activation_arguments(&repeated).is_err());
    let mut excessive = vec![OsString::from(SERVICE)];
    excessive.extend(std::iter::repeat_n(
        OsString::from("--activation-payload-0=x"),
        9,
    ));
    assert!(payload_activation_arguments(&excessive).is_err());
    assert!(decode_arguments(&[b"--activation-payload-0=".as_slice()]).is_err());
    assert!(decode_arguments(&[b"--activation-payload-0=\0".as_slice()]).is_err());
    let huge = format!(
        "--activation-payload-0={}",
        "x".repeat(MAX_LAUNCH_PARAMETER_BYTES + 1)
    );
    assert!(decode_arguments(&[huge.as_bytes()]).is_err());
}

fn guard_stream(stream: &UnixStream) {
    let remaining = seeddesk_test_seal::hang_guard::deadline(GUARD)
        .saturating_duration_since(seeddesk_test_seal::hang_guard::now());
    stream.set_read_timeout(Some(remaining)).unwrap();
    stream.set_write_timeout(Some(remaining)).unwrap();
}

fn read_row<T: for<'a> Deserialize<'a>>(peer: &mut UnixStream) -> T {
    // A fresh reader does not prefetch: each writer waits for an acknowledged
    // command before its next row, and no row has trailing control bytes.
    let mut row = String::new();
    BufReader::new(peer).read_line(&mut row).unwrap();
    assert!(!row.is_empty());
    serde_json::from_str(&row).unwrap()
}

fn write_row<T: Serialize>(peer: &mut UnixStream, row: &T) {
    writeln!(peer, "{}", serde_json::to_string(row).unwrap()).unwrap();
}

fn byte(peer: &mut UnixStream, expected: u8) {
    let mut actual = [0];
    peer.read_exact(&mut actual).unwrap();
    assert_eq!(actual, [expected]);
}

fn await_owned_socket(descriptor: i32, owner: &mut OwnedProcess) {
    let guard = seeddesk_test_seal::hang_guard::deadline(GUARD);
    loop {
        let state = owner.snapshot().unwrap();
        assert!(
            state.exit_code.is_none() && !state.complete && !state.spawn_failed,
            "owned composition peer exited before its socket checkpoint: {state:?}"
        );
        let remaining = seeddesk_test_seal::hang_guard::remaining(guard)
            .expect("owned composition peer missed its socket checkpoint");
        let mut descriptors = [
            libc::pollfd {
                fd: descriptor,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: owner.reports().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: both descriptors remain owned through this bounded wait.
        let result = unsafe {
            libc::poll(
                descriptors.as_mut_ptr(),
                2,
                remaining.as_millis().clamp(1, i32::MAX as u128) as i32,
            )
        };
        if result < 0 {
            assert_eq!(
                std::io::Error::last_os_error().kind(),
                std::io::ErrorKind::Interrupted
            );
        } else if descriptors[0].revents & libc::POLLIN != 0 {
            return;
        }
    }
}

fn name(connection: &mut Connection, member: &str) {
    let mut body = vec![Value::Str(SERVICE.into())];
    if member == "RequestName" {
        body.push(Value::Uint32(0));
    }
    assert_eq!(
        bus_call(connection, member, body).unwrap().body,
        vec![Value::Uint32(1)]
    );
}

fn no_application_call(connection: &mut Connection) {
    // The bus's reply orders this observation after the already acknowledged
    // production boundary. Absence is never inferred from a silence interval.
    bus_call(connection, "GetId", vec![]).unwrap();
    assert!(!connection
        .receive()
        .unwrap()
        .iter()
        .any(|message| message.kind == MessageKind::MethodCall
            && message.interface.as_deref() == Some(APPLICATION_INTERFACE)));
}

fn call(connection: &mut Connection) -> Message {
    let guard = seeddesk_test_seal::hang_guard::deadline(GUARD);
    loop {
        let mut calls = connection
            .receive()
            .unwrap()
            .into_iter()
            .filter(|message| message.kind == MessageKind::MethodCall)
            .collect::<Vec<_>>();
        if !calls.is_empty() {
            assert_eq!(calls.len(), 1);
            return calls.remove(0);
        }
        assert!(
            !seeddesk_test_seal::hang_guard::passed(guard),
            "the payload activation never reached its fresh bus"
        );
        connection.wait(Some(
            seeddesk_test_seal::hang_guard::remaining(guard).unwrap_or_default(),
        ));
    }
}

#[derive(Serialize, Deserialize)]
struct ObservedCall {
    destination: String,
    path: String,
    interface: String,
    member: String,
    body: Vec<OwnedValue>,
}

struct ServiceFixture {
    peer: UnixStream,
    process: DelegatedProcessIdentity,
    unique_name: String,
    _owned: ProcessIdentity,
}

impl ServiceFixture {
    fn read_data(&mut self, path: &Path) -> Vec<u8> {
        self.peer.write_all(b"B").unwrap();
        write_row(&mut self.peer, &path.as_os_str().as_bytes());
        read_row(&mut self.peer)
    }
    fn checkpoint(&mut self, command: &[u8; 1]) {
        self.peer.write_all(command).unwrap();
        byte(&mut self.peer, command[0]);
    }

    fn receive(&mut self, refused: bool) -> ObservedCall {
        self.receive_with(if refused { b'E' } else { b'C' })
    }

    fn receive_with(&mut self, reply: u8) -> ObservedCall {
        self.peer.write_all(&[reply]).unwrap();
        read_row(&mut self.peer)
    }
}

struct Fixture {
    owner: OwnedProcess,
    peer: UnixStream,
    daemon: ProcessIdentity,
    address: String,
    listener: OwnedFd,
    services: UnixListener,
    completed: bool,
}

impl Fixture {
    fn start(directory: &Path, input: Vec<OsString>, refused: bool) -> Self {
        Self::start_with_mode(directory, input, refused, DBUS_ACTIVATE_PAYLOAD_ARGUMENT)
    }

    fn start_open(
        directory: &Path,
        identity: &application_open::Identity,
        payload: &ActivationPayload,
        refused: bool,
    ) -> Self {
        let mut input = vec![OsString::from_vec(identity.encode().unwrap())];
        input.extend(parameter_arguments(&launch_parameters(payload).unwrap()));
        Self::start_with_mode(directory, input, refused, application_open::ARGUMENT)
    }

    fn start_with_mode(directory: &Path, input: Vec<OsString>, refused: bool, mode: &str) -> Self {
        Self::start_held(directory, input, refused, mode, false)
    }

    /// With `awaited`, the holder also stops at every look for an answer it
    /// has not received.
    fn start_held(
        directory: &Path,
        input: Vec<OsString>,
        refused: bool,
        mode: &str,
        awaited: bool,
    ) -> Self {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
        let configuration = tests::bus_configuration(directory);
        let services = directory.join("services");
        fs::create_dir(&services).unwrap();
        let executable = env::current_exe()
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        seeddesk_atomic_file::write(services.join(format!("{SERVICE}.service")), format!(
            "[D-BUS Service]\nName={SERVICE}\nExec=/usr/bin/env {ROLE}=service \"{executable}\" --exact {HELPER} --ignored --nocapture\n"
        )).unwrap();
        let contents = fs::read_to_string(&configuration).unwrap().replace(
            "</busconfig>",
            &format!(
                "<servicedir>{}</servicedir></busconfig>",
                services.display()
            ),
        );
        seeddesk_atomic_file::write(&configuration, contents).unwrap();
        let control = directory.join("service-control");
        let services = UnixListener::bind(&control).unwrap();
        let endpoint = directory.join("admission");
        // This local transport double controls only the decision. The real
        // native relay registration, exact-process envelope and D-Bus preflight
        // all execute in the owned holder process, in the daemon's PID namespace.
        let listener =
            desktop_service::bind_listener(&endpoint, unsafe { libc::getuid() }).unwrap();
        let clock = HarnessClock::install(directory);
        let (mut peer, child) = UnixStream::pair().unwrap();
        guard_stream(&peer);
        let input = input
            .iter()
            .map(|item| item.as_bytes().to_vec())
            .collect::<Vec<_>>();
        let mut spec = ProcessSpec::new(env::current_exe().unwrap(), directory);
        if awaited {
            spec = spec.env(
                autostart_launch::component_tests::ANSWER_PEER,
                child.as_raw_fd().to_string(),
            );
        }
        let mut owner = OwnedProcess::spawn_held(
            spec.arg("--exact")
                .arg(HELPER)
                .arg("--ignored")
                .arg("--nocapture")
                .env(ROLE, "fresh-bus")
                .env(CONFIG, &configuration)
                .env(INPUT, serde_json::to_string(&input).unwrap())
                .env(MODE, mode)
                .env(REFUSED, if refused { "yes" } else { "no" })
                .env(ENDPOINT, &endpoint)
                .env(SERVICE_CONTROL, &control)
                .env(PEER, child.as_raw_fd().to_string())
                .env(
                    "SEEDDESK_AUTOSTART_NAME_PEER",
                    child.as_raw_fd().to_string(),
                )
                .env(
                    TEST_BUS_ADDRESS_OVERRIDE_ENVIRONMENT,
                    directory.join("fresh-bus"),
                )
                .env(seeddesk_core::clock::HARNESS_CLOCK_VARIABLE, clock.path())
                .env(
                    seeddesk_test_seal::SEALED_TEST_ENV,
                    env::var_os(seeddesk_test_seal::SEALED_TEST_ENV).unwrap(),
                )
                .env("XDG_ACTIVATION_TOKEN", "current-click-token")
                .env("DESKTOP_STARTUP_ID", "current-startup-id")
                .env("HOME", directory)
                .env("PATH", "/usr/bin:/bin")
                .pass_fd(child.into()),
        )
        .unwrap();
        owner.release().unwrap();
        let (pid, start_ticks, address): (u32, u64, String) = read_row(&mut peer);
        let daemon = owner.pin_descendant(Birth { pid, start_ticks }).unwrap();
        Self {
            owner,
            peer,
            daemon,
            address,
            listener,
            services,
            completed: false,
        }
    }

    fn connect(&self) -> Connection {
        // SAFETY: getuid has no preconditions.
        Connection::open(
            &unix_socket_from_bus_address(&self.address).unwrap(),
            unsafe { libc::getuid() },
        )
        .unwrap()
    }

    fn release(&mut self) {
        self.release_with_registration(true);
    }

    fn release_with_registration(&mut self, allowed: bool) {
        self.register_root(allowed);
        self.peer.write_all(b"P").unwrap();
    }

    fn register_root(&mut self, allowed: bool) {
        self.peer.write_all(b"R").unwrap();
        // The real root registers its original daemon before it can start a
        // recipient. Its later preflight registration must be the same peer.
        let registration = self.registration();
        desktop_service::answer_call(
            &registration.connection,
            if allowed {
                b"registered"
            } else {
                b"unverified"
            },
        )
        .unwrap();
        byte(&mut self.peer, b'O');
    }

    fn service(&self) -> ServiceFixture {
        let (mut peer, _) = self.services.accept().unwrap();
        guard_stream(&peer);
        let (process, unique_name): (DelegatedProcessIdentity, String) = read_row(&mut peer);
        let owned = self
            .owner
            .pin_descendant(Birth {
                pid: process.pid,
                start_ticks: process.start_ticks,
            })
            .unwrap();
        ServiceFixture {
            peer,
            process,
            unique_name,
            _owned: owned,
        }
    }

    fn registration(&mut self) -> desktop_service::IncomingServiceCall {
        let registration =
            desktop_service::accept_call(&self.listener, unsafe { libc::getuid() }).unwrap();
        assert!(registration.register_principal_relay);
        assert!(registration.body.is_empty() && registration.descriptor.is_none());
        assert!(registration.delegated_process.is_none() && !registration.active_desktop);
        let root = self.owner.snapshot().unwrap().principal.unwrap();
        assert_eq!(registration.peer_pid, root.pid);
        registration
    }

    fn query(&mut self, service: &mut ServiceFixture) -> desktop_service::IncomingServiceCall {
        let registration = self.registration();
        desktop_service::answer_call(&registration.connection, b"registered").unwrap();
        let request =
            desktop_service::accept_call(&self.listener, unsafe { libc::getuid() }).unwrap();
        assert_eq!(request.peer_pid, registration.peer_pid);
        assert_eq!(request.delegated_process, Some(service.process));
        assert!(
            request.descriptor.is_none()
                && !request.active_desktop
                && !request.register_principal_relay
        );
        assert_eq!(request.body, admission::REQUEST);
        admission::decode_request(&request.body, false).unwrap();
        // The activated process is already alive and owns the name. Production
        // has reached its real authorization transport, but has disclosed no
        // application method, retained target, action or current token.
        service.checkpoint(b"N");
        request
    }

    fn admit(&mut self, service: &mut ServiceFixture) {
        let request = self.query(service);
        desktop_service::answer_call(
            &request.connection,
            &admission::encode_reply(&admission::Reply::new(true)).unwrap(),
        )
        .unwrap();
    }

    fn observation(
        &mut self,
        service: &ServiceFixture,
        expected: application_handoff::Outcome,
        reply: &[u8],
    ) {
        let observation =
            desktop_service::accept_call(&self.listener, unsafe { libc::getuid() }).unwrap();
        let root = self.owner.snapshot().unwrap().principal.unwrap();
        assert_eq!(observation.peer_pid, root.pid);
        assert_eq!(observation.delegated_process, Some(service.process));
        assert!(!observation.active_desktop && !observation.register_principal_relay);
        assert!(observation.descriptor.is_none());
        assert_eq!(
            application_handoff::decode(&observation.body, false).unwrap(),
            expected
        );
        desktop_service::answer_call(&observation.connection, reply).unwrap();
    }

    fn held(&mut self) {
        byte(&mut self.peer, b'H');
        assert!(!self.owner.snapshot().unwrap().complete);
    }

    fn result(&mut self) {
        assert!(!self.completed);
        byte(&mut self.peer, b'F');
        self.completed = true;
    }

    fn finish(mut self) {
        if !self.completed {
            self.result();
        }
        self.peer.write_all(b"Q").unwrap();
        byte(&mut self.peer, b'D');
        self.daemon.wait_retired().unwrap();
        let terminal = self.owner.finish().unwrap();
        assert_eq!(terminal.exit_code, Some(0));
        assert!(terminal.complete && !terminal.cancelled);
    }
}

fn assert_call(request: ObservedCall, owner: &str, payload: &ActivationPayload) {
    let (member, body) = payload
        .application_call(activation_platform_data(
            Some("current-click-token"),
            Some("current-startup-id"),
        ))
        .unwrap();
    assert_eq!(
        request.destination, owner,
        "delivery must address the captured UNIQUE name"
    );
    assert_eq!(request.path, dbus_application_object_path(SERVICE));
    assert_eq!(request.interface, APPLICATION_INTERFACE);
    assert_eq!(request.member, member);
    assert_eq!(
        request
            .body
            .into_iter()
            .map(|value| value.to_value().unwrap())
            .collect::<Vec<_>>(),
        body
    );
}

#[test]
fn a_fresh_bus_roundtrips_targets_and_stays_alive_until_name_release() {
    seeddesk_test_seal::seal_test!();
    let clock_directory = tests::bus_test_directory();
    let clock = HarnessClock::install(clock_directory.path());
    for (index, payload) in [
        action(Some(Value::Struct(vec![
            Value::Array {
                element: "{sv}".into(),
                items: vec![],
            },
            Value::Bytes(vec![]),
        ]))),
        action(None),
        ActivationPayload {
            call: ActivationCall::Activate {},
        },
        ActivationPayload {
            call: ActivationCall::Open {
                uris: vec!["mailto:draft@example.org?body=%24%28opaque%29&attachment=file%3A%2F%2F%2Ftmp%2Fraw%25FF".into()],
            },
        },
    ]
    .into_iter()
    .enumerate()
    {
        let directory = tests::bus_test_directory();
        let mut fixture = Fixture::start(directory.path(), arguments(&payload), false);
        let mut service = if index == 1 {
            // Exercise StartServiceByName's already-running result as well as
            // its ordinary started result, on this same fresh private bus.
            fixture.register_root(true);
            let mut connection = fixture.connect();
            assert_eq!(
                bus_call(
                    &mut connection,
                    "StartServiceByName",
                    vec![Value::Str(SERVICE.into()), Value::Uint32(0)]
                )
                .unwrap()
                .body,
                vec![Value::Uint32(1)]
            );
            let service = fixture.service();
            fixture.peer.write_all(b"P").unwrap();
            service
        } else {
            fixture.release();
            fixture.service()
        };
        fixture.admit(&mut service);
        let request = service.receive(false);
        assert_call(request, &service.unique_name, &payload);
        if matches!(payload.call, ActivationCall::Open { .. }) {
            fixture.observation(&service, application_handoff::Outcome::Acknowledged,
                &application_handoff::encode_reply(true).unwrap());
        }
        fixture.held();
        clock.advance(Duration::from_secs(3600));
        assert!(!fixture.owner.snapshot().unwrap().complete);
        service.checkpoint(b"R");
        fixture.peer.write_all(b"X").unwrap();
        fixture.finish();
        assert!(!directory.path().join("fresh-bus").exists());
    }
}

#[test]
fn open_acknowledgement_is_strict_and_receipt_loss_keeps_the_live_recipient() {
    seeddesk_test_seal::seal_test!();
    let clock_directory = tests::bus_test_directory();
    let _clock = HarnessClock::install(clock_directory.path());
    for reply in *b"CEDF" {
        let directory = tests::bus_test_directory();
        let payload = ActivationPayload {
            call: ActivationCall::Open {
                uris: vec!["mailto:draft@example.org?body=opaque%20content".into()],
            },
        };
        let mut fixture = Fixture::start(directory.path(), arguments(&payload), false);
        fixture.release();
        let mut service = fixture.service();
        fixture.admit(&mut service);
        assert_call(service.receive_with(reply), &service.unique_name, &payload);
        fixture.observation(
            &service,
            if reply == b'C' {
                application_handoff::Outcome::Acknowledged
            } else {
                application_handoff::Outcome::Unconfirmed
            },
            b"malformed receipt",
        );
        // Receipt failure and a negative/malformed application reply end no
        // lifetime. The same process and unique owner survive until release.
        fixture.held();
        assert!(!service._owned.exited().unwrap());
        let mut observer = fixture.connect();
        assert_eq!(
            payload_name_owner(&mut observer, SERVICE).unwrap(),
            service.unique_name
        );
        no_application_call(&mut observer);
        service.checkpoint(b"R");
        fixture.peer.write_all(b"X").unwrap();
        fixture.finish();
    }
}

/// An application slow to answer an Open is reported as unconfirmed and stays
/// on the bus this launch keeps for it.
#[test]
fn an_unanswered_open_keeps_its_live_recipient_and_its_bus() {
    seeddesk_test_seal::seal_test!();
    let clock_directory = tests::bus_test_directory();
    let clock = HarnessClock::install(clock_directory.path());
    let directory = tests::bus_test_directory();
    let payload = ActivationPayload {
        call: ActivationCall::Open {
            uris: vec!["mailto:draft@example.org".into()],
        },
    };
    let mut fixture = Fixture::start(directory.path(), arguments(&payload), false);
    fixture.release();
    let mut service = fixture.service();
    fixture.admit(&mut service);
    assert_call(service.receive_with(b'U'), &service.unique_name, &payload);
    clock.advance(APPLICATION_ANSWER_WAIT);
    fixture.observation(
        &service,
        application_handoff::Outcome::Unconfirmed,
        &application_handoff::encode_reply(true).unwrap(),
    );
    fixture.held();
    assert!(!service._owned.exited().unwrap());
    service.checkpoint(b"L");
    service.checkpoint(b"R");
    fixture.peer.write_all(b"X").unwrap();
    fixture.finish();
}

/// Any other call is waited for however long its application takes.
#[test]
fn a_late_answer_to_a_payload_call_is_a_started_application() {
    use autostart_launch::component_tests::{release_until_name_held, require_awaited_answer};
    seeddesk_test_seal::seal_test!();
    let clock_directory = tests::bus_test_directory();
    let clock = HarnessClock::install(clock_directory.path());
    clock.opt_in_watchdog(seeddesk_core::clock::Watchdog::named("dbus.reply"));
    for payload in [
        action(None),
        ActivationPayload {
            call: ActivationCall::Activate {},
        },
    ] {
        let directory = tests::bus_test_directory();
        let mut fixture = Fixture::start_held(
            directory.path(),
            arguments(&payload),
            false,
            DBUS_ACTIVATE_PAYLOAD_ARGUMENT,
            true,
        );
        fixture.release();
        let mut service = fixture.service();
        fixture.admit(&mut service);
        assert_call(service.receive_with(b'U'), &service.unique_name, &payload);
        require_awaited_answer(&mut fixture.peer);
        clock.advance(Duration::from_secs(3600));
        service.checkpoint(b"W");
        fixture.peer.write_all(b"X").unwrap();
        require_awaited_answer(&mut fixture.peer);
        service.checkpoint(b"L");
        release_until_name_held(&mut fixture.peer);
        service.checkpoint(b"R");
        fixture.peer.write_all(b"X").unwrap();
        fixture.finish();
    }
}

fn staged_open_data(directory: &Path) -> (PathBuf, fs::File, application_open::Identity) {
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    let path = directory.join(OsStr::from_bytes(b"raw\xff &%.bin"));
    seeddesk_atomic_file::write(&path, b"attachment\0\xff exact bytes").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    let data = fs::File::open(&path).unwrap();
    let manifest =
        file_view::Manifest::capture(std::slice::from_ref(&path), std::slice::from_ref(&data))
            .unwrap()
            .encode()
            .unwrap();
    let manifest_path = directory.join("open-file-view.json");
    let mut file = fs::File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&manifest_path)
        .unwrap();
    file.write_all(&manifest).unwrap();
    file.set_permissions(fs::Permissions::from_mode(0o400))
        .unwrap();
    let reference = file_view::Reference::seal(&manifest_path, &file).unwrap();
    (
        path,
        data,
        application_open::Identity::new(SERVICE, Some(&reference)).unwrap(),
    )
}

#[test]
fn fresh_open_identity_keeps_exact_recipient_files_accessible_after_receipt_loss() {
    seeddesk_test_seal::seal_test!();
    let directory = tests::bus_test_directory();
    let clock = HarnessClock::install(directory.path());
    let (path, source, identity) = staged_open_data(directory.path());
    let attachment = file_uri(&path)
        .bytes()
        .map(|byte| format!("%{byte:02X}"))
        .collect::<String>();
    let payload = ActivationPayload { call: ActivationCall::Open { uris: vec![format!(
        "mailto:first@example.org?cc=copy%40example.org&bcc=secret%40example.org&subject=%24%28opaque%29&body=%F0%9F%93%A7%0D%0A%2520&attachment={attachment}"
    )] } };
    let mut fixture = Fixture::start_open(directory.path(), &identity, &payload, false);
    fixture.release();
    let mut service = fixture.service();
    fixture.admit(&mut service);
    assert_call(service.receive(false), &service.unique_name, &payload);
    fixture.observation(
        &service,
        application_handoff::Outcome::Acknowledged,
        b"lost receipt",
    );
    drop(source); // Neither source descriptors nor the result socket own these files.
    fixture.held();
    clock.advance(Duration::from_secs(3600));
    assert_eq!(service.read_data(&path), b"attachment\0\xff exact bytes");
    assert!(!service._owned.exited().unwrap());
    service.checkpoint(b"R");
    fixture.peer.write_all(b"X").unwrap();
    fixture.finish();
    // The fixture's session directory still owns the object after the holder,
    // name and view-proof FDs end. Only that directory's owner cleans it up.
    assert_eq!(fs::read(path).unwrap(), b"attachment\0\xff exact bytes");
}

#[test]
fn fresh_open_refuses_changed_staging_and_non_open_identity_payloads() {
    seeddesk_test_seal::seal_test!();
    let clock_directory = tests::bus_test_directory();
    let _clock = HarnessClock::install(clock_directory.path());
    for mutation in ["object", "manifest"] {
        let directory = tests::bus_test_directory();
        let (path, _source, identity) = staged_open_data(directory.path());
        let payload = ActivationPayload {
            call: ActivationCall::Open {
                uris: vec!["mailto:opaque@example.org".into()],
            },
        };
        let mut fixture = Fixture::start_open(directory.path(), &identity, &payload, true);
        fixture.release();
        let mut service = fixture.service();
        let query = fixture.query(&mut service);
        let path = if mutation == "object" {
            path
        } else {
            directory.path().join("open-file-view.json")
        };
        let bytes = fs::read(&path).unwrap();
        seeddesk_atomic_file::write(&path, bytes).unwrap(); // Same bytes, another object.
        fs::set_permissions(path, fs::Permissions::from_mode(0o400)).unwrap();
        desktop_service::answer_call(
            &query.connection,
            &admission::encode_reply(&admission::Reply::new(true)).unwrap(),
        )
        .unwrap();
        fixture.result();
        service.checkpoint(b"N");
        service.checkpoint(b"R");
        fixture.finish();
    }
    let directory = tests::bus_test_directory();
    let identity = application_open::Identity::new(SERVICE, None).unwrap();
    let mut fixture = Fixture::start_open(
        directory.path(),
        &identity,
        &ActivationPayload {
            call: ActivationCall::Activate {},
        },
        true,
    );
    let mut observer = fixture.connect();
    fixture.release();
    fixture.result();
    assert!(!dbus_name_has_owner(&mut observer, SERVICE).unwrap());
    fixture.finish();
}

#[test]
fn open_identity_is_strict_bounded_and_separate_from_opaque_uri_arguments() {
    let identity = application_open::Identity::new(SERVICE, None)
        .unwrap()
        .encode()
        .unwrap();
    assert_eq!(
        application_open::Identity::decode(&identity)
            .unwrap()
            .service(),
        SERVICE
    );
    for bytes in [
        br#"{"version":2,"service":"private-content"}"#.as_slice(),
        br#"{"version":1,"service":"a.seeddesk.Target","unix_fd":0}"#,
        br#"{"version":1,"service":"a.seeddesk.Target","service":"a.seeddesk.Other"}"#,
        br#"{"version":1,"service":"a.seeddesk.Target","file_view":{"unix_fd":0}}"#,
        b"private-content",
    ] {
        let error = application_open::Identity::decode(bytes)
            .err()
            .expect("refused identity");
        assert!(!error.to_string().contains("private-content"));
    }
    assert!(
        application_open::Identity::decode(&vec![b' '; MAX_LAUNCH_PARAMETER_BYTES + 1]).is_err()
    );
    for name in ["", ":1.9", "a..Target", "a.7Target", "a.private-content\n"] {
        assert!(application_open::Identity::new(name, None).is_err());
    }
    let program = vec![
        OsString::from("/proc/self/exe"),
        application_open::ARGUMENT.into(),
        OsString::from_vec(identity.clone()),
    ];
    assert_eq!(root_open_arguments(&program), Some(&program[2..]));
    let mut wrong = program;
    wrong[0] = "/other/executable".into();
    assert!(root_open_arguments(&wrong).is_none());
}

#[test]
fn handoff_observations_are_bounded_content_free_and_confer_no_authority() {
    use application_handoff as wire;
    for outcome in [
        wire::Outcome::Acknowledged,
        wire::Outcome::ExecAccepted,
        wire::Outcome::Unconfirmed,
    ] {
        let bytes = wire::encode(outcome).unwrap();
        assert_eq!(wire::decode(&bytes, false).unwrap(), outcome);
        assert!(wire::decode(&bytes, true).is_err());
    }
    for recorded in [false, true] {
        let bytes = wire::encode_reply(recorded).unwrap();
        assert_eq!(wire::decode_reply(&bytes, false).unwrap(), recorded);
        assert!(wire::decode_reply(&bytes, true).is_err());
    }
    for malformed in [b"".as_slice(), b"not json",
        br#"{"service":"application_handoff","version":2,"outcome":"acknowledged"}"#,
        br#"{"service":"application_handoff","version":1,"outcome":"private-content"}"#,
        br#"{"service":"application_handoff","version":1,"outcome":"acknowledged","token":"private-content"}"#,
        br#"{"service":"application_handoff","version":1,"outcome":"acknowledged","outcome":"unconfirmed"}"#,
    ] {
        assert!(!wire::decode(malformed, false).unwrap_err().to_string().contains("private-content"));
    }
    let mut oversized = wire::encode(wire::Outcome::Acknowledged).unwrap();
    oversized.resize(257, b' ');
    assert!(wire::decode(&oversized, false).is_err());
    assert!(wire::decode_reply(
        br#"{"version":1,"recorded":true,"token":"private-content"}"#,
        false
    )
    .is_err());
}

#[test]
fn native_argv_payload_preserves_bytes_and_refuses_invalid_whole_envelopes() {
    use native_application_payload::Payload;
    let input = vec![
        b"one argument $(text) `ticks` 'quotes' \"double\"".to_vec(),
        vec![],
        vec![b'/', b't', b'm', b'p', b'/', 0xff],
        b"mailto:a@example.org?body=%2520".to_vec(),
    ];
    let payload = Payload::new(input.clone()).unwrap();
    let chunks = parameter_arguments(&payload.parameters().unwrap())
        .into_iter()
        .map(OsString::into_vec)
        .collect::<Vec<_>>();
    let decoded =
        Payload::decode(&dbus_activation_payload::decode_argument_bytes(&chunks).unwrap()).unwrap();
    assert_eq!(
        decoded
            .arguments()
            .into_iter()
            .map(OsString::into_vec)
            .collect::<Vec<_>>(),
        input
    );
    let budget = Payload::final_uri_budget(&[]).unwrap();
    let payload = Payload::new(vec![
        format!("mailto:{}", "a".repeat(budget - 7)).into_bytes()
    ])
    .unwrap();
    assert_eq!(payload.encode().unwrap().len(), MAX_PAYLOAD_BYTES);
    assert_eq!(payload.parameters().unwrap().len(), 8);
    assert!(Payload::new(vec![vec![b'x'; budget + 1]])
        .unwrap()
        .encode()
        .is_err());
    assert!(Payload::new(vec![b"private\0content".to_vec()]).is_err());
    assert!(
        Payload::new(vec![vec![]; seeddesk_core::desktop_protocol::MAX_APPLICATION_ARGUMENTS])
            .is_err()
    );
    for bytes in [
        br#"{"version":1,"arguments":["private-content"],"unix_fd":0}"#.as_slice(),
        br#"{"version":1,"arguments":[{"unix_fd":0}]}"#,
        br#"{"version":1,"arguments":[[256]]}"#,
        br#"{"version":1,"arguments":["private-content"],"executable":"private-content"}"#,
        br#"{"version":2,"arguments":["private-content"]}"#,
    ] {
        assert!(!Payload::decode(bytes)
            .err()
            .expect("refused")
            .to_string()
            .contains("private-content"));
    }
    assert!(native_application_payload::root_arguments(&[
        OsString::from("/other/executable"),
        native_application_payload::ARGUMENT.into()
    ])
    .is_none());
    let revision: seeddesk_core::launch_image::ImageRevision = "a".repeat(64).parse().unwrap();
    let identity =
        native_application_payload::identity_parameter("/usr/bin/true", &revision).unwrap();
    assert!(identity.len() <= MAX_LAUNCH_PARAMETER_BYTES);
    for change in ["version", "unknown", "oversize"] {
        let mut value: serde_json::Value = serde_json::from_slice(&identity).unwrap();
        match change {
            "version" => value["version"] = 2.into(),
            "unknown" => value["private-content"] = "private-content".into(),
            _ => {
                value["executable"] = format!("/{}", "x".repeat(MAX_LAUNCH_PARAMETER_BYTES)).into()
            }
        }
        let mut arguments = vec![OsString::from_vec(serde_json::to_vec(&value).unwrap())];
        arguments.extend(parameter_arguments(&payload.parameters().unwrap()));
        let error = native_application_payload::Prepared::from_arguments(&arguments)
            .err()
            .expect("identity refused");
        assert!(!error.to_string().contains("private-content"));
    }
}

#[test]
fn native_argv_exec_observes_exact_bytes_image_and_peer_without_a_shell() {
    seeddesk_test_seal::seal_test!();
    use native_application_payload::Payload;
    let directory = tests::bus_test_directory();
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let clock = HarnessClock::install(directory.path());
    let endpoint = directory.path().join("native-receipt");
    let listener = desktop_service::bind_listener(&endpoint, unsafe { libc::getuid() }).unwrap();
    let control = directory.path().join("native-control");
    let services = UnixListener::bind(&control).unwrap();
    let mut opaque = vec![
        b"$(text) `ticks` 'quotes' \"double\"".to_vec(),
        vec![0xff, b'x'],
        b"mailto:a@example.org?attachment=file%3A%2F%2F%2Ftmp%2Fraw%25FF".to_vec(),
    ];
    let data_path = directory
        .path()
        .join(std::ffi::OsStr::from_bytes(b"native-data\xff"));
    let data_bytes = b"attachment\0\xff exact bytes";
    seeddesk_atomic_file::write(&data_path, data_bytes).unwrap();
    fs::set_permissions(&data_path, fs::Permissions::from_mode(0o400)).unwrap();
    let data = fs::File::open(&data_path).unwrap();
    let manifest = crate::file_view::Manifest::capture(
        std::slice::from_ref(&data_path),
        std::slice::from_ref(&data),
    )
    .unwrap()
    .encode()
    .unwrap();
    let manifest_path = directory.path().join("native-file-view.json");
    let mut manifest_file = fs::File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&manifest_path)
        .unwrap();
    manifest_file.write_all(&manifest).unwrap();
    manifest_file
        .set_permissions(fs::Permissions::from_mode(0o400))
        .unwrap();
    let view = crate::file_view::Reference::seal(&manifest_path, &manifest_file).unwrap();
    drop(manifest_file);
    opaque.push(data_path.as_os_str().as_bytes().to_vec());
    let mut argv = vec![b"-I".to_vec(), b"-c".to_vec(),
        b"import os,sys,socket,json; s=socket.socket(socket.AF_UNIX); s.connect(os.environ['SEEDDESK_TEST_PAYLOAD_SERVICE_CONTROL']); birth=int(open('/proc/self/stat').read().rsplit(')',1)[1].split()[19]); content=lambda:list(open(sys.argv[-1],'rb').read()); s.sendall(json.dumps([os.getpid(),birth,[list(os.fsencode(x)) for x in sys.argv[1:]],content()]).encode()+bytes([10])); assert s.recv(1)==b'R'; s.sendall(json.dumps(content()).encode()+bytes([10])); assert s.recv(1)==b'Q'".to_vec()];
    argv.extend(opaque.clone());
    let payload = Payload::new(argv).unwrap();
    let image =
        seeddesk_core::launch_image::PinnedSystemImage::open("/usr/bin/python3", None).unwrap();
    let mut input = vec![OsString::from_vec(
        native_application_payload::identity_with_view(
            "/usr/bin/python3",
            image.revision(),
            Some(&view),
        )
        .unwrap(),
    )];
    input.extend(parameter_arguments(&payload.parameters().unwrap()));
    let input = input
        .into_iter()
        .map(OsString::into_vec)
        .collect::<Vec<_>>();
    let (mut peer, child) = UnixStream::pair().unwrap();
    guard_stream(&peer);
    let mut owner = OwnedProcess::spawn_held(
        ProcessSpec::new(env::current_exe().unwrap(), directory.path())
            .arg("--exact")
            .arg(HELPER)
            .arg("--ignored")
            .arg("--nocapture")
            .env(ROLE, "native")
            .env(INPUT, serde_json::to_string(&input).unwrap())
            .env(PEER, child.as_raw_fd().to_string())
            .env(ENDPOINT, &endpoint)
            .env(SERVICE_CONTROL, &control)
            .env(seeddesk_core::clock::HARNESS_CLOCK_VARIABLE, clock.path())
            .pass_fd(child.into())
            .env(
                seeddesk_test_seal::SEALED_TEST_ENV,
                env::var_os(seeddesk_test_seal::SEALED_TEST_ENV).unwrap(),
            ),
    )
    .unwrap();
    owner.release().unwrap();
    await_owned_socket(services.as_raw_fd(), &mut owner);
    let (mut connection, _) = services.accept().unwrap();
    guard_stream(&connection);
    let (pid, start_ticks, observed, content): (u32, u64, Vec<Vec<u8>>, Vec<u8>) =
        read_row(&mut connection);
    let birth = Birth { pid, start_ticks };
    let target = owner.pin_descendant(birth).unwrap();
    assert_eq!(observed, opaque);
    assert_eq!(content, data_bytes);
    await_owned_socket(listener.as_raw_fd(), &mut owner);
    let registration = desktop_service::accept_call(&listener, unsafe { libc::getuid() }).unwrap();
    assert!(registration.register_principal_relay && registration.descriptor.is_none());
    desktop_service::answer_call(&registration.connection, b"registered").unwrap();
    await_owned_socket(listener.as_raw_fd(), &mut owner);
    let observation = desktop_service::accept_call(&listener, unsafe { libc::getuid() }).unwrap();
    assert_eq!(observation.peer_pid, registration.peer_pid);
    assert_eq!(
        observation.delegated_process,
        Some(DelegatedProcessIdentity {
            pid,
            start_ticks: birth.start_ticks
        })
    );
    assert!(observation.descriptor.is_none());
    assert_eq!(
        application_handoff::decode(&observation.body, false).unwrap(),
        application_handoff::Outcome::ExecAccepted
    );
    desktop_service::answer_call(&observation.connection, b"lost receipt").unwrap();
    byte(&mut peer, b'H');
    assert!(!target.exited().unwrap());
    drop(data);
    connection.write_all(b"R").unwrap();
    assert_eq!(read_row::<Vec<u8>>(&mut connection), data_bytes);
    connection.write_all(b"Q").unwrap();
    byte(&mut peer, b'D');
    target.wait_retired().unwrap();
    let terminal = owner.finish().unwrap();
    assert_eq!(terminal.exit_code, Some(0));
    assert!(terminal.complete && !terminal.cancelled);
}

#[test]
fn fresh_bus_mode_does_not_deliver_retained_targets_to_an_old_name_owner() {
    seeddesk_test_seal::seal_test!();
    let directory = tests::bus_test_directory();
    let socket = directory.path().join("earlier-bus");
    let (reader, writer) = UnixStream::pair().unwrap();
    guard_stream(&reader);
    let mut old = OwnedProcess::spawn_held(
        ProcessSpec::new(DBUS_DAEMON_PATH, directory.path())
            .arg("--session")
            .arg("--nofork")
            .arg("--nopidfile")
            .arg(format!("--address=unix:path={}", socket.display()))
            .arg("--print-address=1")
            .stdout(writer.into()),
    )
    .unwrap();
    old.release().unwrap();
    let mut address = String::new();
    BufReader::new(reader).read_line(&mut address).unwrap();
    let mut old_connection = Connection::open(&socket, unsafe { libc::getuid() }).unwrap();
    name(&mut old_connection, "RequestName");
    assert!(
        existing_dbus_application_bus(&directory.path().join("fresh-bus"), SERVICE, unsafe {
            libc::getuid()
        })
        .is_some()
    );
    let payload = action(Some(Value::Str("retained-private-target".into())));
    let mut fixture = Fixture::start(directory.path(), arguments(&payload), false);
    fixture.release();
    let mut service = fixture.service();
    fixture.admit(&mut service);
    assert_call(service.receive(false), &service.unique_name, &payload);
    fixture.held();
    service.checkpoint(b"R");
    fixture.peer.write_all(b"X").unwrap();
    fixture.finish();
    no_application_call(&mut old_connection);
    assert!(dbus_name_has_owner(&mut old_connection, SERVICE).unwrap());
    name(&mut old_connection, "ReleaseName");
    drop(old_connection);
    old.cancel().unwrap();
    assert!(old.finish().unwrap().complete);
}

#[test]
fn refused_or_malformed_activation_retires_its_daemon_without_leaking_children() {
    seeddesk_test_seal::seal_test!();
    let directory = tests::bus_test_directory();
    let payload = action(None);
    let mut fixture = Fixture::start(directory.path(), arguments(&payload), true);
    fixture.release();
    let mut service = fixture.service();
    fixture.admit(&mut service);
    assert_call(service.receive(true), &service.unique_name, &payload);
    fixture.result();
    service.checkpoint(b"R");
    fixture.finish();
    assert!(!directory.path().join("fresh-bus").exists());
    for input in [
        vec![
            OsString::from("bad..Service"),
            OsString::from("--activation-payload-0={}"),
        ],
        vec![
            OsString::from(SERVICE),
            OsString::from("--activation-payload-0=malformed"),
        ],
    ] {
        let directory = tests::bus_test_directory();
        let mut fixture = Fixture::start(directory.path(), input, true);
        fixture.release();
        fixture.finish();
        assert!(!directory.path().join("fresh-bus").exists());
    }
}

#[test]
fn unverified_relay_or_rejected_malformed_missing_or_fd_admission_discloses_no_payload() {
    seeddesk_test_seal::seal_test!();
    let clock_directory = tests::bus_test_directory();
    let _clock = HarnessClock::install(clock_directory.path());
    for mode in [
        "unverified",
        "reject",
        "malformed",
        "missing",
        "oversized",
        "fd",
    ] {
        let directory = tests::bus_test_directory();
        let payload = action(Some(Value::Str("retained-private-target".into())));
        let mut fixture = Fixture::start(directory.path(), arguments(&payload), true);
        fixture.release();
        let mut service = fixture.service();
        if mode == "unverified" {
            let registration = fixture.registration();
            service.checkpoint(b"N");
            desktop_service::answer_call(&registration.connection, b"unverified").unwrap();
        } else {
            let request = fixture.query(&mut service);
            let body = match mode {
                "reject" => admission::encode_reply(&admission::Reply::new(false)).unwrap(),
                "malformed" => {
                    br#"{"version":1,"allowed":true,"source":"private-content"}"#.to_vec()
                }
                "oversized" => {
                    let mut body = admission::encode_reply(&admission::Reply::new(true)).unwrap();
                    body.resize(257, b' ');
                    body
                }
                _ => admission::encode_reply(&admission::Reply::new(true)).unwrap(),
            };
            if mode == "fd" {
                let descriptor = OwnedFd::from(fs::File::open("/dev/null").unwrap());
                desktop_service::answer_call_with_descriptor(
                    &request.connection,
                    &body,
                    &descriptor,
                )
                .unwrap();
            } else if mode != "missing" {
                desktop_service::answer_call(&request.connection, &body).unwrap();
            }
            // Dropping the exact request socket is the deterministic query
            // failure. No timeout or wall-clock advance chooses the outcome.
            drop(request);
        }
        fixture.result();
        service.checkpoint(b"N");
        service.checkpoint(b"R");
        fixture.finish();
        assert!(!directory.path().join("fresh-bus").exists());
    }
}

#[test]
fn a_changed_unique_owner_is_refused_even_when_the_process_is_unchanged() {
    seeddesk_test_seal::seal_test!();
    let directory = tests::bus_test_directory();
    let payload = action(Some(Value::Str("retained-private-target".into())));
    let mut fixture = Fixture::start(directory.path(), arguments(&payload), true);
    fixture.release();
    let mut service = fixture.service();
    let query = fixture.query(&mut service);
    service.checkpoint(b"T");
    desktop_service::answer_call(
        &query.connection,
        &admission::encode_reply(&admission::Reply::new(true)).unwrap(),
    )
    .unwrap();
    fixture.result();
    // Both old and replacement connections are alive and observed after the
    // production result; neither can have received the target or token.
    service.checkpoint(b"N");
    service.checkpoint(b"R");
    fixture.finish();
}

#[test]
fn root_interception_requires_exact_self_mode_and_original_daemon_admission() {
    seeddesk_test_seal::seal_test!();
    let payload = action(Some(Value::Str("retained-private-target".into())));
    let mut program = vec![
        OsString::from("/proc/self/exe"),
        OsString::from(DBUS_ACTIVATE_PAYLOAD_ARGUMENT),
    ];
    let arguments = arguments(&payload);
    program.extend(arguments.clone());
    assert_eq!(root_payload_arguments(&program), Some(arguments.as_slice()));
    for (executable, flag) in [
        ("/proc/other/exe", DBUS_ACTIVATE_PAYLOAD_ARGUMENT),
        ("/usr/bin/program", DBUS_ACTIVATE_PAYLOAD_ARGUMENT),
        ("/proc/self/exe", DBUS_ACTIVATE_ARGUMENT),
        ("/proc/self/exe", "--other-payload"),
    ] {
        let mut other = program.clone();
        other[0] = OsString::from(executable);
        other[1] = OsString::from(flag);
        assert!(root_payload_arguments(&other).is_none());
    }
    let directory = tests::bus_test_directory();
    let mut fixture = Fixture::start(directory.path(), arguments, true);
    let mut observer = fixture.connect();
    bus_call(
        &mut observer,
        "AddMatch",
        vec![Value::Str(
            "type='method_call',member='StartServiceByName',eavesdrop='true'".into(),
        )],
    )
    .unwrap();
    fixture.release_with_registration(false);
    fixture.result();
    assert!(!dbus_name_has_owner(&mut observer, SERVICE).unwrap());
    bus_call(&mut observer, "GetId", vec![]).unwrap();
    assert!(!observer
        .receive()
        .unwrap()
        .iter()
        .any(|message| message.kind == MessageKind::MethodCall
            && message.member.as_deref() == Some("StartServiceByName")));
    fixture.finish();
}

#[test]
fn a_recipient_exec_change_is_refused_with_the_same_owner_pid_and_birth() {
    seeddesk_test_seal::seal_test!();
    let directory = tests::bus_test_directory();
    let payload = action(Some(Value::Str("retained-private-target".into())));
    let mut fixture = Fixture::start(directory.path(), arguments(&payload), true);
    let mut observer = fixture.connect();
    bus_call(
        &mut observer,
        "AddMatch",
        vec![Value::Str(format!(
            "type='method_call',interface='{APPLICATION_INTERFACE}',eavesdrop='true'"
        ))],
    )
    .unwrap();
    fixture.release();
    let mut service = fixture.service();
    let query = fixture.query(&mut service);
    // Retain the exact D-Bus connection across a real exec. Owner, PID and
    // process birth still match; only independent executable proof changes.
    service.checkpoint(b"X");
    assert!(!service._owned.exited().unwrap());
    assert_eq!(
        payload_name_owner(&mut observer, SERVICE).unwrap(),
        service.unique_name
    );
    assert_eq!(
        payload_owner_pid(&mut observer, &service.unique_name).unwrap(),
        service.process.pid
    );
    desktop_service::answer_call(
        &query.connection,
        &admission::encode_reply(&admission::Reply::new(true)).unwrap(),
    )
    .unwrap();
    fixture.result();
    no_application_call(&mut observer);
    service.peer.write_all(b"Q").unwrap();
    fixture.finish();
}

fn application_service() {
    assert!(env::var_os(XDG_ACTIVATION_TOKEN_ENVIRONMENT).is_none());
    assert!(env::var_os(DESKTOP_STARTUP_ID_ENVIRONMENT).is_none());
    assert!(
        env::var_os(INPUT).is_none(),
        "fixture payload leaked into the activation environment"
    );
    let mut peer = UnixStream::connect(env::var_os(SERVICE_CONTROL).unwrap()).unwrap();
    guard_stream(&peer);
    let socket =
        unix_socket_from_bus_address(&env::var(SESSION_BUS_ADDRESS_ENVIRONMENT).unwrap()).unwrap();
    let mut connection = Connection::open(&socket, unsafe { libc::getuid() }).unwrap();
    name(&mut connection, "RequestName");
    let birth = Birth::read(std::process::id()).unwrap();
    write_row(
        &mut peer,
        &(
            DelegatedProcessIdentity {
                pid: birth.pid,
                start_ticks: birth.start_ticks,
            },
            &connection.unique_name,
        ),
    );
    let mut replacement = None;
    let mut unanswered = None;
    loop {
        let mut command = [0];
        peer.read_exact(&mut command).unwrap();
        match command[0] {
            b'N' => {
                no_application_call(&mut connection);
                if let Some(connection) = replacement.as_mut() {
                    no_application_call(connection);
                }
                peer.write_all(b"N").unwrap();
            }
            b'L' => {
                connection
                    .send(Message::reply_to(unanswered.as_ref().unwrap(), vec![]))
                    .unwrap();
                connection.flush().unwrap();
                peer.write_all(b"L").unwrap();
            }
            b'W' => {
                autostart_launch::component_tests::wake_caller(
                    &mut connection,
                    unanswered.as_ref().unwrap(),
                );
                peer.write_all(b"W").unwrap();
            }
            b'C' | b'E' | b'D' | b'F' | b'U' => {
                let request = call(&mut connection);
                let observed = ObservedCall {
                    destination: request.destination.clone().unwrap(),
                    path: request.path.clone().unwrap(),
                    interface: request.interface.clone().unwrap(),
                    member: request.member.clone().unwrap(),
                    body: request
                        .body
                        .iter()
                        .map(|value| OwnedValue::from_value(value).unwrap())
                        .collect(),
                };
                if command[0] == b'U' {
                    write_row(&mut peer, &observed);
                    unanswered = Some(request);
                    continue;
                }
                let mut reply = if command[0] == b'E' {
                    Message::error_to(&request, "a.seeddesk.Refused", "synthetic refusal")
                } else if command[0] == b'D' {
                    Message::reply_to(&request, vec![Value::Str("private-content".into())])
                } else {
                    Message::reply_to(&request, vec![])
                };
                if command[0] == b'F' {
                    reply
                        .attach_unix_fd(fs::File::open("/dev/null").unwrap().into())
                        .unwrap();
                }
                connection.send(reply).unwrap();
                connection.flush().unwrap();
                write_row(&mut peer, &observed);
            }
            b'B' => {
                let path: Vec<u8> = read_row(&mut peer);
                let bytes = fs::read(PathBuf::from(OsString::from_vec(path))).unwrap();
                write_row(&mut peer, &bytes);
            }
            b'T' => {
                name(&mut connection, "ReleaseName");
                let mut next = Connection::open(&socket, unsafe { libc::getuid() }).unwrap();
                name(&mut next, "RequestName");
                assert_ne!(next.unique_name, connection.unique_name);
                replacement = Some(next);
                peer.write_all(b"T").unwrap();
            }
            b'X' => {
                use seeddesk_core::spawner::{ChildCommand, ChildValue, Program, SlotRange};
                use std::os::fd::AsFd;
                let slot = SlotRange::TEST_DESCRIPTORS.slot(0).unwrap();
                // SAFETY: the connection stays open until the exec below.
                let bus = unsafe { std::os::fd::BorrowedFd::borrow_raw(connection.as_raw_fd()) };
                let mut recipient = ChildCommand::new(Program::path("/usr/bin/python3"));
                recipient
                    .envs(env::vars_os())
                    .current_dir(env::current_dir().unwrap())
                    .args([
                        "-I", "-c",
                        "import os,sys; p=int(sys.argv[1]); os.write(p,b'X'); assert os.read(p,1)==b'Q'",
                    ])
                    .arg(ChildValue::number(slot))
                    .inherit(peer.as_fd(), slot)
                    // Holding the bus connection across the controlled exec
                    // keeps the same bus owner, within the owned process tree.
                    .keep(bus);
                let error = recipient.prepare().unwrap().exec();
                panic!("controlled recipient exec failed: {error}");
            }
            b'R' => {
                name(
                    replacement.as_mut().unwrap_or(&mut connection),
                    "ReleaseName",
                );
                peer.write_all(b"R").unwrap();
                return;
            }
            _ => panic!("invalid service fixture command"),
        }
    }
}

#[test]
#[ignore = "owned subprocess entry for activation payload component tests"]
fn activation_helper() {
    if env::var(ROLE).as_deref() == Ok("native") {
        let fd: i32 = env::var(PEER).unwrap().parse().unwrap();
        // SAFETY: the parent passed sole ownership of this control descriptor.
        let mut peer = unsafe { UnixStream::from_raw_fd(fd) };
        let input: Vec<Vec<u8>> = serde_json::from_str(&env::var(INPUT).unwrap()).unwrap();
        env::remove_var(INPUT);
        let input = input
            .into_iter()
            .map(OsString::from_vec)
            .collect::<Vec<_>>();
        let native = native_application_payload::Prepared::from_arguments(&input).unwrap();
        assert!(native
            .spawn(|command| {
                command.arg("unexpected");
            })
            .is_err());
        let mut child = native.spawn(|_| {}).unwrap();
        let (process, image) = native.pin_started(child.id()).unwrap();
        let endpoint = PathBuf::from(env::var_os(ENDPOINT).unwrap());
        assert!(
            desktop_service::register_principal_relay(&endpoint, Duration::from_secs(2)).unwrap()
        );
        let _ = observe_application_handoff(
            &endpoint,
            &image,
            process,
            application_handoff::Outcome::ExecAccepted,
        );
        peer.write_all(b"H").unwrap();
        assert!(child.wait().unwrap().success());
        peer.write_all(b"D").unwrap();
        return;
    }
    if env::var(ROLE).as_deref() == Ok("service") {
        application_service();
        return;
    }
    if env::var(ROLE).as_deref() != Ok("fresh-bus") {
        return;
    }
    let fd: i32 = env::var(PEER).unwrap().parse().unwrap();
    // SAFETY: ProcessSpec explicitly passed ownership of this descriptor.
    let mut peer = unsafe { UnixStream::from_raw_fd(fd) };
    guard_stream(&peer);
    let configuration = PathBuf::from(env::var_os(CONFIG).unwrap());
    let input: Vec<Vec<u8>> = serde_json::from_str(&env::var(INPUT).unwrap()).unwrap();
    let mode = env::var_os(MODE).unwrap();
    // The test envelope is private to the owned holder, as the real launch
    // arguments are. It must not reach a daemon-activated test application.
    env::remove_var(INPUT);
    env::remove_var(MODE);
    let activation = take_launch_activation();
    let mut bus = SessionBus::start(Some(&configuration), None).unwrap();
    let daemon = Birth::read(bus.child.id()).unwrap();
    let environment = fs::read(format!("/proc/{}/environ", bus.child.id())).unwrap();
    assert!(!environment
        .split(|byte| *byte == 0)
        .any(|row| row.starts_with(b"XDG_ACTIVATION_TOKEN=")
            || row.starts_with(b"DESKTOP_STARTUP_ID=")));
    write_row(
        &mut peer,
        &(
            daemon.pid,
            daemon.start_ticks,
            bus.address.to_str().unwrap(),
        ),
    );
    byte(&mut peer, b'R');
    let input = input
        .into_iter()
        .map(OsString::from_vec)
        .collect::<Vec<_>>();
    let endpoint = PathBuf::from(env::var_os(ENDPOINT).unwrap());
    let registered =
        desktop_service::register_principal_relay(&endpoint, Duration::from_secs(2)).unwrap();
    // The original daemon is now registered; an already-running-name fixture
    // may start its client here, without racing or preceding that proof.
    peer.write_all(b"O").unwrap();
    byte(&mut peer, b'P');
    let mut program = vec![OsString::from("/proc/self/exe"), mode];
    program.extend(input);
    // Execute the exact production root intercept, in this broker-launched
    // fixture root with its own direct daemon child. No nested payload helper
    // is spawned, and the token is never restored to the environment.
    let result = run_root_payload_program(&bus, &program, activation, registered, &endpoint);
    assert_eq!(result.is_err(), env::var(REFUSED).as_deref() == Ok("yes"));
    assert!(env::var_os(XDG_ACTIVATION_TOKEN_ENVIRONMENT).is_none());
    assert!(env::var_os(DESKTOP_STARTUP_ID_ENVIRONMENT).is_none());
    peer.write_all(b"F").unwrap();
    byte(&mut peer, b'Q');
    bus.stop();
    assert!(bus.child.try_wait().unwrap().is_some());
    peer.write_all(b"D").unwrap();
}
