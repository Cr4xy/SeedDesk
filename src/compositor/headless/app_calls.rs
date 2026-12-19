//! App calls through Take Over, end to end on a headless session: the
//! broker authorizes each call against the chat's live grant, sends it to
//! the shared window's provider over the real inspector wire, and relays
//! exactly what that provider answers — or, when it never answers, that the
//! call's effect is unknown. The Mutator's presentation and the application
//! shell's meaning of a call are tested in their own crates.

use super::*;
use crate::window_access::{AppCallAnswer, AppCallFile};
use seeddesk_ui::app_calls::{self, Reply, Request};
use smithay::backend::input::{Axis, AxisSource};
use smithay::input::pointer::AxisFrame;
use std::sync::mpsc::{Receiver, TryRecvError};

fn describe() -> Request {
    Request::Describe
}

fn function(name: &str, arguments: serde_json::Value) -> Request {
    Request::Function {
        function: name.into(),
        arguments: arguments.as_object().unwrap().clone(),
    }
}

/// Start one call as the chat's control connection does, keeping its answer
/// channel open for the test.
fn begin(
    t: &mut TakeOver,
    chat: &str,
    window: u64,
    call: Request,
) -> Receiver<GenerationControlResponse> {
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    t.session.runtime.dispatch_window_session_request(
        chat,
        WindowSessionCommand::Operate {
            request: WindowOperation::AppCall {
                window,
                call,
                files: Vec::new(),
            },
        },
        sender,
    );
    receiver
}

fn answered(receiver: &Receiver<GenerationControlResponse>) -> WindowSessionReply {
    match receiver.try_recv() {
        Ok(GenerationControlResponse::WindowSession { reply, .. }) => reply,
        Ok(GenerationControlResponse::WindowSessionPicture { reply, picture, .. }) => {
            picture.attach(*reply)
        }
        Ok(GenerationControlResponse::Rejected { reason, .. }) => panic!("refused: {reason}"),
        Ok(_) => panic!("an app call was answered with another kind of response"),
        Err(error) => panic!("no answer yet: {error}"),
    }
}

fn rejected(receiver: &Receiver<GenerationControlResponse>) -> String {
    match receiver.try_recv() {
        Ok(GenerationControlResponse::Rejected { reason, .. }) => reason,
        Ok(GenerationControlResponse::WindowSession { reply, .. }) if reply.error.is_some() => {
            assert!(
                reply.app_call.is_none(),
                "a refused call reached the window"
            );
            reply.error.unwrap()
        }
        Ok(_) => panic!("the call was not refused"),
        Err(error) => panic!("no answer yet: {error}"),
    }
}

fn description() -> app_calls::Description {
    app_calls::Description {
        build_id: "unidentified-build".into(),
        commands: vec![app_calls::CommandInfo {
            command: 1,
            name: "Start".into(),
            group: String::new(),
            detail: String::new(),
            shortcut: "Space".into(),
            enabled: true,
            checked: false,
        }],
        functions: Vec::new(),
        controls: Vec::new(),
        controls_complete: true,
    }
}

/// Creates a window shared with CHAT and registers its provider after the grant (raising on
/// pick/Resume collects inventory from all providers; probes reply only when dispatched).
fn shared(t: &mut TakeOver, title: &str) -> (Probe, usize, u64) {
    let mut client = t.session.connect();
    let index = client.create_window(&mut t.session, title, (320, 240), None);
    let window = t.window_id(title);
    t.pick(CHAT, window);
    t.allow(CHAT).expect("the person grants the window");
    client.offer_app_calls(&mut t.session, index);
    (client, index, window)
}

#[test]
fn an_app_call_reaches_only_the_shared_window_and_relays_its_answer() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start();
    let mut client = t.session.connect();
    let index = client.create_window(&mut t.session, "Editor", (320, 240), None);
    let window = t.window_id("Editor");

    let before = begin(&mut t, CHAT, window, describe());
    assert!(rejected(&before).contains("No window has been shared"));

    t.pick(CHAT, window);
    t.allow(CHAT).expect("the person grants the window");
    client.offer_app_calls(&mut t.session, index);
    let pending = begin(&mut t, CHAT, window, describe());
    assert!(
        matches!(pending.try_recv(), Err(TryRecvError::Empty)),
        "the broker answered before the window did"
    );
    let calls = client.app_calls(&mut t.session, index);
    assert_eq!(calls.len(), 1);
    let (query, request) = &calls[0];
    assert_eq!(
        serde_json::from_str::<Request>(request).unwrap(),
        Request::Describe
    );

    let second = begin(&mut t, CHAT, window, describe());
    assert!(rejected(&second).contains("still waiting"));

    let mut reply = Reply::done(serde_json::Value::Null);
    reply.description = Some(description());
    client.answer_app_call(
        &mut t.session,
        index,
        *query,
        &serde_json::to_string(&reply).unwrap(),
        None,
    );
    t.session.settle();
    let answer = answered(&pending);
    assert_eq!(answer.error, None);
    assert_eq!(*answer.app_call.unwrap().reply.unwrap(), reply);
    assert_eq!(answer.state.phase, "active");

    // A stale or repeated answer changes nothing and keeps the client.
    client.answer_app_call(
        &mut t.session,
        index,
        *query,
        &serde_json::to_string(&reply).unwrap(),
        None,
    );
    t.session.settle();

    let other = begin(&mut t, OTHER_CHAT, window, describe());
    assert!(rejected(&other).contains("No window has been shared"));
    assert_eq!(client.app_calls(&mut t.session, index).len(), 1);

    // A long call arrives whole, in as many parts as the wire needs.
    let code = "draw(frame) ".repeat(600);
    let long = function("apply_edit", serde_json::json!({ "code": code }));
    let pending = begin(&mut t, CHAT, window, long.clone());
    let calls = client.app_calls(&mut t.session, index);
    let (query, request) = calls.last().unwrap();
    assert_eq!(serde_json::from_str::<Request>(request).unwrap(), long);
    client.answer_app_call(
        &mut t.session,
        index,
        *query,
        r#"{"outcome":"done","message":"Applied."}"#,
        None,
    );
    t.session.settle();
    let reply = answered(&pending).app_call.unwrap().reply.unwrap();
    assert_eq!(reply.outcome, app_calls::Outcome::Done);
    assert_eq!(reply.message, "Applied.");
}

#[test]
fn a_window_without_app_calls_says_so_and_receives_nothing() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start();
    let mut client = t.session.connect();
    client.create_window(&mut t.session, "Plain", (320, 240), None);
    let window = t.window_id("Plain");
    t.pick(CHAT, window);
    t.allow(CHAT).unwrap();
    let pending = begin(&mut t, CHAT, window, describe());
    assert!(rejected(&pending).contains("does not offer app calls"));
}

fn answer_latest(
    t: &mut TakeOver,
    client: &mut Probe,
    index: usize,
    pending: &Receiver<GenerationControlResponse>,
) -> WindowSessionReply {
    let (query, request) = client
        .app_calls(&mut t.session, index)
        .last()
        .cloned()
        .expect("the call reached the window");
    let mut reply = Reply::done(serde_json::Value::Null);
    if serde_json::from_str::<Request>(&request).unwrap() == Request::Describe {
        reply.description = Some(description());
    }
    client.answer_app_call(
        &mut t.session,
        index,
        query,
        &serde_json::to_string(&reply).unwrap(),
        None,
    );
    t.session.settle();
    answered(pending)
}

fn command_and_press() -> [Request; 2] {
    [
        Request::Command { command: 1 },
        Request::Press {
            control: "start".into(),
            revision: "r1".into(),
        },
    ]
}

/// Guards that user press/scroll holds agent commands and presses until Resume while
/// describe/function calls run; locking stops all calls and blocks queued waits from reaching the
/// window.
#[test]
fn the_persons_own_input_holds_commands_and_presses_but_not_function_calls() {
    seeddesk_test_seal::seal_test!();
    for way in ["press", "scroll"] {
        let mut t = TakeOver::start();
        let mut client = t.session.connect();
        let index = client.create_window(&mut t.session, "Editor", (320, 240), None);
        let window = t.window_id("Editor");
        t.pick(CHAT, window);
        t.allow(CHAT).expect("the person grants the window");

        t.raise("Editor");
        let point = middle(t.client_rectangle(window));
        if way == "press" {
            t.session.click(point);
        } else {
            t.session.move_pointer(point);
            let (time, _) = t.session.input_time();
            t.session.inject(InputMessage::PointerAxis {
                frame: AxisFrame::new(time)
                    .source(AxisSource::Wheel)
                    .value(Axis::Vertical, 15.0),
            });
        }
        let held = t.inspect(CHAT);
        assert_eq!(
            (held.phase.as_str(), held.input_paused),
            ("paused", true),
            "the person's {way} did not take the window's input back"
        );
        // The provider is registered once the person holds the window:
        // raising a window asks every provider for its inventory.
        client.offer_app_calls(&mut t.session, index);

        let pending = begin(&mut t, CHAT, window, describe());
        let described = answer_latest(&mut t, &mut client, index, &pending);
        assert_eq!(described.error, None, "{way}");
        assert!(described.state.input_paused, "{way}");
        let pending = begin(
            &mut t,
            CHAT,
            window,
            function("seek", serde_json::json!({ "seconds": 2.0 })),
        );
        assert_eq!(
            answer_latest(&mut t, &mut client, index, &pending).error,
            None,
            "{way}"
        );

        let sent = client.app_calls(&mut t.session, index).len();
        for call in command_and_press() {
            let reason = rejected(&begin(&mut t, CHAT, window, call));
            assert!(
                reason.contains("The person is using this window") && reason.contains("Resume"),
                "{way}: {reason}"
            );
        }

        // Locking stops every call, and the session is paused, not merely
        // in the person's hands.
        t.session.chord(&[keys::LEFT_META], keys::L);
        assert_eq!(
            t.session.runtime.wayland.desktop_appearance.scene_plane,
            ScenePlane::Exclusive
        );
        let locked = t.inspect(CHAT);
        assert_eq!(
            (locked.phase.as_str(), locked.input_paused),
            ("paused", false),
            "{way}"
        );
        for call in [describe(), function("seek", serde_json::json!({}))]
            .into_iter()
            .chain(command_and_press())
        {
            let reason = rejected(&begin(&mut t, CHAT, window, call));
            assert!(reason.contains("lock screen"), "{way}: {reason}");
        }
        assert_eq!(
            client.app_calls(&mut t.session, index).len(),
            sent,
            "a held or locked call reached the window"
        );
    }
}

/// A shared window the person put aside, minimized or left on another
/// workspace, stays live for its chat's calls. A press alone is refused
/// there, because it presses whatever actually stands under its point.
#[test]
fn hidden_shared_windows_answer_calls_and_refuse_presses() {
    seeddesk_test_seal::seal_test!();
    for way in ["minimized", "on another workspace"] {
        let mut t = TakeOver::start();
        let mut client = t.session.connect();
        let index = client.create_window(&mut t.session, "Editor", (320, 240), None);
        let window = t.window_id("Editor");
        t.pick(CHAT, window);
        t.allow(CHAT).expect("the person grants the window");
        if way == "minimized" {
            client.minimize(&mut t.session, index);
        } else {
            t.session.chord(&[keys::LEFT_META], keys::F2);
        }
        let record = t
            .session
            .runtime
            .wayland
            .windows
            .iter()
            .find(|record| record.id == window)
            .expect("a live window");
        assert!(
            record.mapped && !record.presentation.shown,
            "the window is not {way}"
        );
        assert_eq!(t.agent_status(CHAT).phase, "active", "{way}");
        client.offer_app_calls(&mut t.session, index);

        let pending = begin(&mut t, CHAT, window, describe());
        assert_eq!(
            answer_latest(&mut t, &mut client, index, &pending).error,
            None,
            "{way}"
        );
        let pending = begin(
            &mut t,
            CHAT,
            window,
            function("seek", serde_json::json!({ "seconds": 1.0 })),
        );
        assert_eq!(
            answer_latest(&mut t, &mut client, index, &pending).error,
            None,
            "{way}"
        );

        let sent = client.app_calls(&mut t.session, index).len();
        let [_, press] = command_and_press();
        let reason = rejected(&begin(&mut t, CHAT, window, press));
        assert!(reason.contains("The window is hidden"), "{way}: {reason}");
        assert_eq!(
            client.app_calls(&mut t.session, index).len(),
            sent,
            "a press reached a hidden window"
        );
    }
}

#[test]
fn an_unanswered_call_reports_an_unknown_effect_and_never_a_result() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start();
    let (mut client, index, window) = shared(&mut t, "Editor");
    let unknown = |reply: WindowSessionReply| {
        assert_eq!(
            reply.app_call,
            Some(AppCallAnswer {
                reply: None,
                effect_unknown: true
            })
        );
        reply.error.unwrap()
    };

    let pending = begin(&mut t, CHAT, window, describe());
    t.session.advance(Duration::from_secs(21));
    t.session.settle();
    assert!(unknown(answered(&pending)).contains("did not answer in time"));

    t.operate(CHAT, WindowOperation::Status).unwrap();
    let pending = begin(&mut t, CHAT, window, describe());
    let (query, _) = *client.app_calls(&mut t.session, index).last().unwrap();
    client.answer_app_call(&mut t.session, index, query, r#"{"outcome":"done"}"#, None);
    t.session.settle();
    assert!(unknown(answered(&pending)).contains("not valid"));

    // The window declines without acting: a refusal, not an unknown effect.
    let pending = begin(&mut t, CHAT, window, describe());
    let (query, _) = *client.app_calls(&mut t.session, index).last().unwrap();
    client.app_call_unavailable(&mut t.session, index, query);
    t.session.settle();
    let declined = answered(&pending);
    assert!(declined.app_call.is_none());
    assert!(declined.error.unwrap().contains("did not act"));

    let pending = begin(&mut t, CHAT, window, describe());
    client.app_calls(&mut t.session, index);
    client.withdraw_widget_provider(&mut t.session, index);
    t.session.settle();
    assert!(unknown(answered(&pending)).contains("closed before it answered"));
}

fn sealed(bytes: &[u8], seal: bool) -> (std::os::fd::OwnedFd, u32) {
    use rustix::fs::{MemfdFlags, SealFlags};
    use std::io::Write;
    let fd = rustix::fs::memfd_create(
        "app-call-picture",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )
    .unwrap();
    let mut file = std::fs::File::from(fd);
    file.write_all(bytes).unwrap();
    let fd = std::os::fd::OwnedFd::from(file);
    if seal {
        rustix::fs::fcntl_add_seals(&fd, SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW)
            .unwrap();
    }
    (fd, bytes.len() as u32)
}

#[test]
fn a_picture_travels_as_a_sealed_memory_file_and_is_checked_against_its_reply() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start();
    let (mut client, index, window) = shared(&mut t, "Editor");
    let png = crate::png::encode_rgba(4, 3, &[200; 4 * 3 * 4]).unwrap();
    let call = || function("render_frame", serde_json::json!({ "seconds": 1.5 }));
    let picture = |width: u32, height: u32| {
        let mut reply = Reply::done(serde_json::Value::Null);
        reply.picture = Some(app_calls::Picture { width, height });
        serde_json::to_string(&reply).unwrap()
    };

    let pending = begin(&mut t, CHAT, window, call());
    let (query, _) = *client.app_calls(&mut t.session, index).last().unwrap();
    client.answer_app_call(
        &mut t.session,
        index,
        query,
        &picture(4, 3),
        Some(sealed(&png, true)),
    );
    t.session.settle();
    let reply = answered(&pending);
    assert_eq!(reply.error, None);
    assert_eq!(
        reply.image_png_base64.as_deref(),
        Some(crate::window_access::image_base64(&png).as_str())
    );

    let pending = begin(&mut t, CHAT, window, call());
    let (query, _) = *client.app_calls(&mut t.session, index).last().unwrap();
    client.answer_app_call(
        &mut t.session,
        index,
        query,
        &picture(8, 8),
        Some(sealed(&png, true)),
    );
    t.session.settle();
    let reply = answered(&pending);
    assert!(reply.image_png_base64.is_none());
    assert!(reply
        .error
        .unwrap()
        .contains("not a PNG of the size it declared"));

    // A file the client could still change is refused outright.
    let pending = begin(&mut t, CHAT, window, call());
    let (query, _) = *client.app_calls(&mut t.session, index).last().unwrap();
    client.answer_app_call(
        &mut t.session,
        index,
        query,
        &picture(4, 3),
        Some(sealed(&png, false)),
    );
    t.session.settle();
    let reply = answered(&pending);
    assert!(reply.image_png_base64.is_none());
    assert!(reply.app_call.unwrap().effect_unknown);

    let pending = begin(&mut t, CHAT, window, call());
    let (query, _) = *client.app_calls(&mut t.session, index).last().unwrap();
    client.answer_app_call(&mut t.session, index, query, &picture(4, 3), None);
    t.session.settle();
    assert!(answered(&pending).app_call.unwrap().effect_unknown);
}

fn passed(name: &str, size: u64) -> AppCallFile {
    AppCallFile {
        name: name.into(),
        size,
    }
}

fn opened(
    directory: &std::path::Path,
    contents: &str,
    options: &mut std::fs::OpenOptions,
) -> std::os::fd::OwnedFd {
    let path = directory.join("take.mp4");
    if !path.exists() {
        seeddesk_atomic_file::write(&path, contents).unwrap();
    }
    options.open(&path).unwrap().into()
}

/// Uses CLI args instead of env vars because Bubblewrap --clearenv clears the environment.
#[test]
fn read_only_view_sender_role() {
    use seeddesk_core::read_only_view::{send, READ_ONLY_VIEW_ARGUMENT};
    let arguments = std::env::args().collect::<Vec<_>>();
    if let Some(position) = arguments
        .iter()
        .position(|argument| argument == READ_ONLY_VIEW_ARGUMENT)
    {
        std::process::exit(send(&arguments[position + 1..]));
    }
    assert_ne!(send(&[]), 0);
}

/// The arguments that make this test executable run only its sender role.
fn view_sender_arguments() -> Vec<std::ffi::OsString> {
    let name = std::any::type_name_of_val(&read_only_view_sender_role);
    let (_crate, name) = name.split_once("::").unwrap();
    ["--exact", name, "--test-threads=1", "--"]
        .into_iter()
        .map(std::ffi::OsString::from)
        .collect()
}

fn import() -> Request {
    function("import_file", serde_json::json!({ "footage": 0 }))
}

fn app_call_request(window: u64, files: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "version": GENERATION_CONTROL_VERSION, "command": "window_session",
        "session": CHAT, "request": {"action": "operate", "request": {
            "operation": "app_call", "window": window,
            "call": import(), "files": files}},
    })
}

#[test]
fn a_passed_file_reaches_the_window_before_its_call_as_the_descriptor_given() {
    seeddesk_test_seal::seal_test!();
    use std::io::Read;
    use std::os::fd::AsFd;
    let mut t = TakeOver::start();
    let (mut client, index, window) = shared(&mut t, "Editor");
    let directory = tempfile::tempdir().unwrap();
    let file = opened(
        directory.path(),
        "frames",
        std::fs::OpenOptions::new().read(true),
    );
    let view = seeddesk_core::read_only_view::make(
        &[std::fs::File::from(file)],
        std::fs::File::open("/proc/self/exe").unwrap(),
        &view_sender_arguments(),
        |command| command.status(),
    )
    .unwrap()
    .remove(0);

    let uid = t.session.runtime.application_session.uid;
    let pending = t
        .session
        .begin_control_exchange(
            &t.control,
            &app_call_request(window, serde_json::json!([passed("take.mp4", 6)])),
            &[view.as_fd()],
            uid,
        )
        .unwrap();
    // The connection's own thread delivers the call to the loop; the window
    // is asked only once the loop has sent it.
    t.session
        .wait_for("the loop to send the app call", |session| {
            !session.runtime.wayland.pending_app_calls.is_empty()
        });
    let calls = client.app_calls(&mut t.session, index);
    let (query, request) = calls.last().unwrap().clone();
    assert_eq!(serde_json::from_str::<Request>(&request).unwrap(), import());
    let mut files = client.app_call_files(&mut t.session, index);
    assert_eq!(files.len(), 1);
    let file = &mut files[0];
    assert_eq!(
        (file.query, file.index, file.size, file.name.as_str()),
        (query, 0, 6, "take.mp4")
    );
    let mut contents = String::new();
    file.file.read_to_string(&mut contents).unwrap();
    assert_eq!(contents, "frames");

    client.answer_app_call(
        &mut t.session,
        index,
        query,
        r#"{"outcome":"done","message":"Imported."}"#,
        None,
    );
    let reply = t.session.finish_control_exchange(pending).unwrap();
    assert_eq!(reply["version"], GENERATION_CONTROL_VERSION, "{reply}");
    assert_eq!(reply["status"], "window_session", "{reply}");
    let reply: WindowSessionReply = serde_json::from_value(reply["reply"].clone()).unwrap();
    assert_eq!(reply.app_call.unwrap().reply.unwrap().message, "Imported.");
}

#[test]
fn a_writable_directory_or_misdescribed_file_is_refused_before_the_window_sees_the_call() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start();
    let (mut client, index, window) = shared(&mut t, "Editor");
    let directory = tempfile::tempdir().unwrap();
    let read_only = || {
        opened(
            directory.path(),
            "frames",
            std::fs::OpenOptions::new().read(true),
        )
    };
    let cases: Vec<(Vec<AppCallFile>, std::os::fd::OwnedFd, &str)> = vec![
        (
            vec![passed("take.mp4", 6)],
            opened(
                directory.path(),
                "frames",
                std::fs::OpenOptions::new().read(true).write(true),
            ),
            "reading only",
        ),
        (
            vec![passed("take.mp4", 0)],
            std::fs::File::open(directory.path()).unwrap().into(),
            "not a regular file",
        ),
        (vec![passed("take.mp4", 7)], read_only(), "not the size"),
        // A regular file of the named size, opened for reading only, but on
        // a writable mount: not a read-only view.
        (
            vec![passed("take.mp4", 6)],
            read_only(),
            "is not a read-only view",
        ),
    ];
    use std::os::fd::AsFd;
    let uid = t.session.runtime.application_session.uid;
    for (named, descriptor, expected) in cases {
        let reply = t
            .exchange_with_descriptors(
                app_call_request(window, serde_json::to_value(named).unwrap()),
                &[descriptor.as_fd()],
                uid,
            )
            .unwrap();
        assert_eq!(reply["status"], "rejected", "{reply}");
        let reason = reply["reason"].as_str().unwrap();
        assert!(reason.contains(expected), "{reason}");
        assert!(reason.contains("not sent"), "{reason}");
    }
    assert!(
        client.app_calls(&mut t.session, index).is_empty(),
        "a refused file's call reached the window"
    );
    assert!(client.app_call_files(&mut t.session, index).is_empty());
}

#[test]
fn the_control_connection_takes_exactly_the_descriptors_a_call_names() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start();
    let (mut client, index, window) = shared(&mut t, "Editor");
    let directory = tempfile::tempdir().unwrap();
    let file = opened(
        directory.path(),
        "frames",
        std::fs::OpenOptions::new().read(true),
    );
    let request = |files: serde_json::Value| {
        serde_json::json!({
            "version": GENERATION_CONTROL_VERSION, "command": "window_session",
            "session": CHAT, "request": {"action": "operate", "request": {
                "operation": "app_call", "window": window,
                "call": import(), "files": files}},
        })
    };
    use std::os::fd::AsFd;
    let uid = t.session.runtime.application_session.uid;
    for (files, descriptors) in [
        (serde_json::json!([]), vec![file.as_fd()]),
        (serde_json::json!([{"name": "take.mp4", "size": 6}]), vec![]),
    ] {
        let reply = t
            .exchange_with_descriptors(request(files), &descriptors, uid)
            .unwrap();
        assert_eq!(reply["status"], "rejected", "{reply}");
    }
    assert!(client.app_calls(&mut t.session, index).is_empty());
}

const SPACE: u32 = 57;

/// The serial of the last press `probe` received from a button, key or touch.
fn last_press(probe: &Probe) -> u32 {
    probe
        .state
        .events
        .iter()
        .rev()
        .find_map(|event| match event {
            ProbeEvent::Button {
                pressed: true,
                serial,
                ..
            }
            | ProbeEvent::Key {
                pressed: true,
                serial,
                ..
            }
            | ProbeEvent::TouchDown { serial, .. } => Some(*serial),
            _ => None,
        })
        .expect("a press reached the window")
}

#[test]
fn a_window_learns_which_presses_are_the_persons_and_which_an_agents() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start();
    let mut client = t.session.connect();
    let index = client.create_window(&mut t.session, "Editor", (320, 240), None);
    let window = t.window_id("Editor");
    t.pick(CHAT, window);
    t.allow(CHAT).expect("the person grants the window");
    // Out from behind the Mutator, before there is a provider that raising
    // it would ask.
    t.raise("Editor");
    client.offer_app_calls(&mut t.session, index);
    let geometry = t
        .agent_status(CHAT)
        .windows
        .iter()
        .find(|info| info.window == window)
        .expect("the shared window")
        .geometry;

    // The agent's button and key look like any other to the window, and the
    // desktop says they are not the person's, while held and afterwards.
    t.input(
        CHAT,
        window,
        geometry,
        vec![
            WindowInput::Motion { x: 100, y: 100 },
            WindowInput::Button {
                button: 272,
                pressed: true,
            },
        ],
    )
    .expect("the agent presses");
    t.session.roundtrip(&mut client);
    let button = last_press(&client);
    assert!(!client.press_is_own(&mut t.session, index, button));
    t.input(
        CHAT,
        window,
        geometry,
        vec![
            WindowInput::Button {
                button: 272,
                pressed: false,
            },
            WindowInput::Key {
                code: SPACE,
                pressed: true,
            },
            WindowInput::Key {
                code: SPACE,
                pressed: false,
            },
        ],
    )
    .expect("the agent types");
    t.session.roundtrip(&mut client);
    let key = last_press(&client);
    assert_ne!(key, button);
    assert!(!client.press_is_own(&mut t.session, index, key));

    let rectangle = t.client_rectangle(window);
    let inside = crate::model::Point {
        x: f64::from(rectangle.x) + 60.0,
        y: f64::from(rectangle.y) + 60.0,
    };
    t.session.move_pointer(inside);
    // Their first press takes the window back from the agent and reaches
    // nothing else; the ones after it are presses like any other.
    t.session.button(true);
    t.session.button(false);
    t.session.roundtrip(&mut client);
    assert_eq!(last_press(&client), key);
    t.session.button(true);
    t.session.roundtrip(&mut client);
    let held = last_press(&client);
    assert_ne!(held, key);
    assert!(client.press_is_own(&mut t.session, index, held));
    t.session.button(false);
    assert!(client.press_is_own(&mut t.session, index, held));
    t.session.key(SPACE, true);
    t.session.roundtrip(&mut client);
    let space = last_press(&client);
    assert_ne!(space, held);
    assert!(client.press_is_own(&mut t.session, index, space));
    t.session.key(SPACE, false);
    t.session
        .touch_down(0, "Virtual-1", (inside.x / 1600.0, inside.y / 1000.0));
    t.session.roundtrip(&mut client);
    let finger = last_press(&client);
    assert_ne!(finger, space);
    assert!(client.press_is_own(&mut t.session, index, finger));
    t.session.touch_up(0);

    assert!(!client.press_is_own(&mut t.session, index, held.wrapping_add(100_000)));
    let mut other = t.session.connect();
    let elsewhere = other.create_window(&mut t.session, "Other", (200, 150), None);
    other.offer_app_calls(&mut t.session, elsewhere);
    assert!(!other.press_is_own(&mut t.session, elsewhere, finger));
}
