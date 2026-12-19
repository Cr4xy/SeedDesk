//! Services that cross a real desktop generation replacement.
//!
//! A launched program keeps its private bus, pending file question, locale
//! service and approved capture while the new generation rejoins its session.
//! Authentication callbacks belong to the generation that asked, so even a
//! refused replacement withdraws the half-typed prompt. Capture markers prove
//! descriptor continuity and pacing; rendered frames remain guest coverage.

use super::bus_client::BusClient;
use super::generations::Bundle;
use super::private_bus::launch_terminal;
use super::sound_server::SoundServer;
use super::*;
use crate::dbus::{Message, Value, PROPERTIES_INTERFACE};
use serde_json::json;

const WATCHER: &str = "org.kde.StatusNotifierWatcher";

fn start() -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(launches::StandIn::seedterm())
            .capture_logs(),
    )
}

fn microphone(session: &mut HeadlessSession, label: &str) {
    session.wait_for(label, |session| {
        !session
            .inventory()
            .all(|node| node.role == "button" && node.label == label)
            .is_empty()
    });
}

fn watcher_owner(
    session: &mut HeadlessSession,
    client: &mut BusClient,
    previous: Option<&str>,
) -> String {
    let mut owner = None;
    session.wait_for(
        "the generation's tray watcher on the standing private bus",
        |_| {
            owner = client.owner(WATCHER).flatten();
            owner
                .as_deref()
                .is_some_and(|owner| Some(owner) != previous)
        },
    );
    assert_eq!(
        client.call_ok(
            Message::call(
                WATCHER,
                "/StatusNotifierWatcher",
                PROPERTIES_INTERFACE,
                "Get"
            )
            .with_body(vec![
                Value::Str(WATCHER.into()),
                Value::Str("IsStatusNotifierHostRegistered".into())
            ])
        ),
        [Value::Variant(Box::new(Value::Bool(true)))],
        "the new watcher did not register the desktop as the tray host"
    );
    owner.expect("the watcher has an owner")
}

#[test]
fn a_replacement_rejoins_the_standing_private_bus_and_sound_server() {
    seeddesk_test_seal::seal_test!();
    let sound = SoundServer::start("Reload output", 40);
    let mut session = start();
    let launch = launch_terminal(&mut session);
    let bus = session.private_bus(&launch);
    let bus_pid = bus.process_id();
    let mut program = bus.client();
    program.watch_name(WATCHER);
    let old_owner = watcher_owner(&mut session, &mut program, None);
    microphone(
        &mut session,
        "Microphone: Headless microphone · nothing is recording",
    );
    let recording = sound.start_recording();
    microphone(
        &mut session,
        "Microphone: Headless microphone · 1 application recording",
    );
    let generation = session.generation_process_id();
    let candidate = session.reload_canonical_generation("service replacement", "");
    assert_eq!(session.runtime.active_generation.candidate_id, candidate);
    assert_ne!(session.generation_process_id(), generation);
    assert!(super::generations::process_exists(bus_pid));
    let owner = watcher_owner(&mut session, &mut program, Some(&old_owner));
    microphone(
        &mut session,
        "Microphone: Headless microphone · 1 application recording",
    );
    sound.stop_recording(recording);
    microphone(
        &mut session,
        "Microphone: Headless microphone · nothing is recording",
    );

    let generation = session.generation_process_id();
    let failures = session.logged("desktop_reload_failed").len();
    session.write_canonical_reference("invalid-service-replacement\n");
    session.press_reload();
    assert_eq!(session.logged("desktop_reload_failed").len(), failures + 1);
    assert_eq!(session.generation_process_id(), generation);
    assert_eq!(
        program.owner(WATCHER).flatten().as_deref(),
        Some(owner.as_str())
    );
    assert_eq!(bus.process_id(), bus_pid);
    let recording = sound.start_recording();
    microphone(
        &mut session,
        "Microphone: Headless microphone · 1 application recording",
    );
    sound.stop_recording(recording);
    microphone(
        &mut session,
        "Microphone: Headless microphone · nothing is recording",
    );
    assert_eq!(session.clock().elapsed(), Duration::ZERO);
}

/// Service admission validates kernel `peer` identity against the exact active generation and
/// resolves the delegated process from its private-bus launch.
pub(super) fn authentication_call(
    session: &mut HeadlessSession,
    peer: libc::pid_t,
    subject: u32,
    conversation: u64,
) -> ServiceCall {
    let mut ends = [0; 2];
    // SAFETY: the pair writes exactly two descriptors to this array.
    assert_eq!(
        unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                0,
                ends.as_mut_ptr(),
            )
        },
        0
    );
    // SAFETY: these descriptors have just been returned by socketpair.
    let (caller, connection) =
        unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    let start_ticks = process_start_ticks(subject).expect("the subject's process start");
    session
        .runtime
        .accept_desktop_service_request(IncomingServiceCall {
            connection,
            peer_pid: u32::try_from(peer).expect("a positive generation PID"),
            delegated_pid: Some(subject),
            delegated_process: None,
            register_principal_relay: false,
            register_launch_bus: false,
            thread_authority: false,
            active_desktop: true,
            body: serde_json::to_vec(&json!({
                "service": "polkit_authentication", "version": 1,
                "conversation": conversation, "process_pid": subject,
                "process_start_ticks": start_ticks, "action": "Change protected settings",
                "account": "seedtest", "prompt": "Password", "notes": [],
            }))
            .expect("an authentication call"),
            descriptor: None,
        });
    session.settle();
    ServiceCall { caller }
}

fn prompt(session: &mut HeadlessSession) -> bool {
    !session.generation_state()["authentication"].is_null()
}

#[test]
fn a_refused_reload_withdraws_the_generations_half_typed_authentication() {
    seeddesk_test_seal::seal_test!();
    const SECRET: &str = "ReloadPartialCredential734";
    let mut session = start();
    let launch = launch_terminal(&mut session);
    let bus = session.private_bus(&launch);
    let subject = bus.process_id() as u32;
    let generation = session.generation_process_id();
    // An ordinary process claiming to be the active desktop is rejected by
    // the same production admission path this fixture uses.
    let forged = authentication_call(&mut session, std::process::id() as libc::pid_t, subject, 1);
    assert!(forged.answered());
    assert!(!prompt(&mut session));
    assert!(session.runtime.desktop_service_requests.is_empty());
    assert_eq!(
        session
            .logged("desktop_service_request_refused")
            .last()
            .map(|line| line["reason"].clone()),
        Some(json!("active_desktop_origin_mismatch"))
    );

    let damaged = session.stage_generation(Bundle {
        desktop: "damaged authentication replacement",
        applications: "",
    });
    session.damage_bundle(&damaged, "seeddesk-desktop");
    for (controlled, conversation_id) in [(true, 2), (false, 4)] {
        let conversation = authentication_call(&mut session, generation, subject, conversation_id);
        assert!(
            prompt(&mut session),
            "the generation's authentication call opened no prompt"
        );
        assert!(
            !conversation.answered(),
            "the prompt was answered before any input"
        );
        session.advance(Duration::from_millis(500));
        let empty_prompt = session.runtime.wayland.desktop_scene.clone();
        session.type_text(SECRET);
        let typed = session
            .runtime
            .wayland
            .desktop_scene
            .iter()
            .filter(|element| !empty_prompt.contains(element))
            .cloned()
            .collect::<Vec<_>>();
        assert!(
            !typed.is_empty(),
            "the masked field never showed the typed credential"
        );
        let requests = session
            .runtime
            .desktop_service_requests
            .iter()
            .filter(|request| request.active_desktop)
            .map(|request| request.request)
            .collect::<Vec<_>>();
        assert_eq!(requests.len(), 1);
        let failures = session.logged("desktop_reload_failed").len();
        if controlled {
            let answer = session.activate_bundle(&damaged);
            assert_eq!(answer["status"], "rejected", "{answer}");
        } else {
            session.select_canonical(&damaged);
            session.press_reload();
        }
        assert_eq!(session.logged("desktop_reload_failed").len(), failures + 1);
        assert_eq!(session.generation_process_id(), generation);
        assert!(session.broker_running());
        assert!(
            conversation.answered(),
            "the withdrawn authentication relay is still open"
        );
        let reply = crate::desktop_service::harness_answer(&conversation.caller);
        if controlled {
            assert!(
                reply.is_err(),
                "the retired callback delivered a response: {reply:?}"
            );
        } else {
            // The shell sees the broker-owned key before the broker prepares its
            // candidate. It positively cancels the prompt rather than leaving an
            // unanswered callback for the preparation boundary to close.
            let answer: serde_json::Value =
                serde_json::from_slice(&reply.expect("the reload key cancels the prompt"))
                    .expect("the prompt cancellation");
            assert_eq!(answer, json!({"answer": "cancel", "version": 1}));
        }
        assert!(
            !prompt(&mut session),
            "the refused reload left the half-typed prompt standing"
        );
        assert!(session
            .runtime
            .desktop_service_requests
            .iter()
            .all(|pending| !requests.contains(&pending.request)));
        if controlled {
            assert!(session
                .logged("desktop_service_request_closed")
                .iter()
                .any(
                    |line| line["request"] == requests[0] && line["reason"] == "generation_reload"
                ));
        }
        let inventory = session.ui_inventory();
        let state = format!(
            "{}{}{:?}{}",
            session.generation_state(),
            session.runtime.wayland.desktop_persistent_state,
            inventory,
            session.captured_logs()
        );
        assert!(
            !state.contains(SECRET),
            "the credential entered state, inventory or logs"
        );
        assert!(!session
            .stored()
            .unwrap_or_default()
            .to_string()
            .contains(SECRET));

        // A fresh prompt under the very same process is empty and can still be
        // cancelled. Its positive completion bounds the absence checks above.
        let fresh = authentication_call(&mut session, generation, subject, conversation_id + 1);
        assert!(prompt(&mut session));
        assert!(
            typed
                .iter()
                .all(|element| !session.runtime.wayland.desktop_scene.contains(element)),
            "the fresh prompt retained characters from the withdrawn one"
        );
        session.tap(keys::ESCAPE);
        let answer: serde_json::Value = session.answer_json(&fresh);
        assert_eq!(answer, json!({"answer": "cancel", "version": 1}));
        assert!(!prompt(&mut session));
    }
}

pub(super) const PORTAL_POLICY_WIRE_VERSION: u32 = 3;

pub(super) fn policy_call(
    session: &mut HeadlessSession,
    launch: &launches::StartedLaunch,
    call: serde_json::Value,
) -> ServiceCall {
    session.call_desktop_service_json(
        launch,
        &json!({"version": PORTAL_POLICY_WIRE_VERSION, "call": call}),
    )
}

pub(super) fn policy_answer(
    session: &mut HeadlessSession,
    call: &ServiceCall,
) -> serde_json::Value {
    let answer: serde_json::Value = session.answer_json(call);
    assert_eq!(answer["version"], PORTAL_POLICY_WIRE_VERSION);
    answer["reply"].clone()
}

fn scene_middle(rectangle: SceneRect) -> crate::model::Point {
    let unit = f64::from(crate::desktop_protocol::SCENE_UNITS_PER_PIXEL);
    crate::model::Point {
        x: (f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0) / unit,
        y: (f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0) / unit,
    }
}

/// Locates the screen-share picker's source card and Cancel/Share controls by composition and
/// relative geometry because the picker does not publish semantic nodes yet.
pub(super) fn approve_only_monitor(session: &mut HeadlessSession) {
    // The picker settles before it takes input, and draws its card and Share
    // inactive meanwhile.
    session.advance(Duration::from_millis(500));
    let mut controls = session
        .runtime
        .wayland
        .desktop_scene
        .iter()
        .filter(|element| {
            element.pointer_opaque && matches!(element.rgba, [44, 44, 44, 255] | [62, 62, 62, 255])
        })
        .map(|element| element.rectangle)
        .collect::<Vec<_>>();
    assert_eq!(
        controls.len(),
        3,
        "the one-monitor picker does not draw a source card and two buttons"
    );
    controls.sort_by_key(|rectangle| (rectangle.y, rectangle.x));
    let [source, _cancel, share] = controls.as_slice() else {
        unreachable!()
    };
    assert!(source.width > share.width && source.y < share.y);
    session.click(scene_middle(*source));
    assert_eq!(
        session.generation_state()["portal_picker"]["selected"],
        json!({"source": "monitor", "display": "Virtual-1"})
    );
    session.click(scene_middle(*share));
}

pub(super) fn begin_stream(
    session: &mut HeadlessSession,
    launch: &launches::StartedLaunch,
    handle: &str,
    capture: u64,
    destination: OwnedFd,
) -> ServiceCall {
    let mut ends = [0; 2];
    // SAFETY: the pair writes exactly two descriptors to this array.
    assert_eq!(
        unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
                0,
                ends.as_mut_ptr(),
            )
        },
        0
    );
    // SAFETY: these descriptors have just been returned by socketpair.
    let (caller, connection) =
        unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    session.runtime.accept_desktop_service_request_as(IncomingServiceCall {
        connection,
        peer_pid: std::process::id(),
        delegated_pid: None,
        delegated_process: None,
        register_principal_relay: false,
            register_launch_bus: false,
        thread_authority: false,
        active_desktop: false,
        body: serde_json::to_vec(&json!({"version": PORTAL_POLICY_WIRE_VERSION, "call": {"operation": "begin_stream", "session_handle": handle, "capture": capture}})).expect("a stream start"),
        descriptor: Some(destination),
    }, ApplicationConnectionIdentity {
        application_id: launch.application_id.clone(),
        launch_pid: launches::launch_pid(launch.serial),
        instance: DesktopApplicationInstance::Launch { serial: launch.serial },
        launch_context: launch.launch_context,
        clipboard_without_focus: launch.clipboard_without_focus,
        desktop_tools: launch.desktop_tools,
    });
    session.settle();
    ServiceCall { caller }
}

/// Receives exactly one frame from the actual descriptor writer. The wait is
/// only for that thread's work; the behavioral clock remains where the test
/// put it, and a missing frame fails the session's named hang guard.
fn frame(session: &mut HeadlessSession, reader: &mut UnixStream, length: usize, marker: [u8; 4]) {
    let mut bytes = Vec::with_capacity(length);
    session.wait_for("the approved capture's complete descriptor frame", |_| {
        let mut buffer = [0; 65536];
        while bytes.len() < length {
            let remaining = (length - bytes.len()).min(buffer.len());
            match reader.read(&mut buffer[..remaining]) {
                Ok(0) => panic!("the approved stream ended before its complete frame"),
                Ok(count) => bytes.extend_from_slice(&buffer[..count]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => panic!("read a capture frame: {error}"),
            }
        }
        bytes.len() == length
    });
    assert!(
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| *pixel == marker),
        "the continuing stream delivered an old or different capture's frame"
    );
}

#[test]
fn a_question_leaves_a_running_share_streaming_and_the_lock_still_ends_it() {
    seeddesk_test_seal::seal_test!();
    const HANDLE: &str = "/org/freedesktop/portal/desktop/session/1_2/question";
    let mut session = start();
    session.enable_virtual_capture();
    let launch = launch_terminal(&mut session);
    let create = policy_call(
        &mut session,
        &launch,
        json!({"operation": "create_session", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/create", "session_handle": HANDLE}),
    );
    assert_eq!(
        policy_answer(&mut session, &create),
        json!({"outcome": "accepted"})
    );
    let select = policy_call(
        &mut session,
        &launch,
        json!({"operation": "select_sources", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/select", "session_handle": HANDLE, "source_types": 1, "multiple": false, "cursor_mode": 1, "persist_mode": 0}),
    );
    assert_eq!(
        policy_answer(&mut session, &select),
        json!({"outcome": "accepted"})
    );
    let start = policy_call(
        &mut session,
        &launch,
        json!({"operation": "start", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/start", "session_handle": HANDLE}),
    );
    approve_only_monitor(&mut session);
    let approved = policy_answer(&mut session, &start);
    assert_eq!(approved["outcome"], "capture_approved", "{approved}");
    let capture = approved["capture"]
        .as_u64()
        .expect("the approved capture identity");
    let (mut reader, writer) = UnixStream::pair().expect("the portal's capture descriptor");
    reader
        .set_nonblocking(true)
        .expect("a nonblocking capture reader");
    let begun = begin_stream(&mut session, &launch, HANDLE, capture, writer.into());
    let started = policy_answer(&mut session, &begun);
    assert_eq!(started["outcome"], "stream_started", "{started}");
    let length = usize::try_from(
        started["width"].as_u64().unwrap() * started["height"].as_u64().unwrap() * 4,
    )
    .unwrap();
    let old_marker = [31, 67, 113, 255]; // theme-ratchet: content
    frame(&mut session, &mut reader, length, old_marker);
    let interval = Duration::from_micros(
        1_000_000 / u64::from(session.runtime.wayland.desktop_captures[0].frames_per_second),
    );

    let question = policy_call(
        &mut session,
        &launch,
        json!({"operation": "screenshot", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/shot", "interactive": true, "target": 1}),
    );
    assert!(!question.answered(), "an interactive screenshot asks first");
    session.advance(Duration::from_millis(500));
    // That half-second advance composed one frame in the old colour; drain it
    // before advancing again so the bounded queue stays empty.
    frame(&mut session, &mut reader, length, old_marker);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    assert_eq!(
        session.runtime.wayland.desktop_capture_scene_plane,
        ScenePlane::Modal
    );

    let new_marker = [41, 71, 127, 255]; // theme-ratchet: content
    session.set_capture_color(new_marker);
    session.advance(interval);
    frame(&mut session, &mut reader, length, new_marker);
    assert_eq!(session.runtime.capture_streams.len(), 1);
    assert!(session.logged("capture_stream_closing").is_empty());

    session.tap(keys::ESCAPE);
    assert_eq!(policy_answer(&mut session, &question)["outcome"], "refused");
    session.advance(interval);
    frame(&mut session, &mut reader, length, new_marker);

    session.chord(&[keys::LEFT_META], keys::L);
    session.wait_for("locking ends the running share", |session| {
        session.runtime.capture_streams.is_empty()
    });
}

#[test]
fn an_approved_capture_keeps_its_descriptor_and_source_across_reload_and_refusal() {
    seeddesk_test_seal::seal_test!();
    const HANDLE: &str = "/org/freedesktop/portal/desktop/session/1_2/reload";
    let mut session = start();
    session.enable_virtual_capture();
    let launch = launch_terminal(&mut session);
    let create = policy_call(
        &mut session,
        &launch,
        json!({"operation": "create_session", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/create", "session_handle": HANDLE}),
    );
    assert_eq!(
        policy_answer(&mut session, &create),
        json!({"outcome": "accepted"})
    );
    let select = policy_call(
        &mut session,
        &launch,
        json!({"operation": "select_sources", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/select", "session_handle": HANDLE, "source_types": 1, "multiple": false, "cursor_mode": 1, "persist_mode": 0}),
    );
    assert_eq!(
        policy_answer(&mut session, &select),
        json!({"outcome": "accepted"})
    );
    let start = policy_call(
        &mut session,
        &launch,
        json!({"operation": "start", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/start", "session_handle": HANDLE}),
    );
    approve_only_monitor(&mut session);
    let approved = policy_answer(&mut session, &start);
    assert_eq!(approved["outcome"], "capture_approved", "{approved}");
    let capture = approved["capture"]
        .as_u64()
        .expect("the approved capture identity");
    let (mut reader, writer) = UnixStream::pair().expect("the portal's capture descriptor");
    reader
        .set_nonblocking(true)
        .expect("a nonblocking capture reader");
    let begun = begin_stream(&mut session, &launch, HANDLE, capture, writer.into());
    let started = policy_answer(&mut session, &begun);
    assert_eq!(started["outcome"], "stream_started", "{started}");
    let length = usize::try_from(
        started["width"].as_u64().unwrap() * started["height"].as_u64().unwrap() * 4,
    )
    .unwrap();
    frame(&mut session, &mut reader, length, [31, 67, 113, 255]); // theme-ratchet: content
    assert_eq!(session.runtime.wayland.desktop_captures.len(), 1);
    let original = session.runtime.wayland.desktop_captures[0].clone();
    assert_eq!(original.capture, capture);
    assert_eq!(original.frames, 1);
    let interval = Duration::from_micros(1_000_000 / u64::from(original.frames_per_second));
    session.settle();
    assert_eq!(
        session.runtime.wayland.desktop_captures[0].frames, 1,
        "a frozen clock produced another frame"
    );
    session.advance(interval - Duration::from_micros(1));
    assert_eq!(
        session.runtime.wayland.desktop_captures[0].frames, 1,
        "the capture ran before its frame was due"
    );
    session.set_capture_color([41, 71, 127, 255]); // theme-ratchet: content
    session.advance(Duration::from_micros(1));
    assert_eq!(
        session.runtime.wayland.desktop_captures[0].frames, 2,
        "the capture did not run at its manual deadline"
    );
    frame(&mut session, &mut reader, length, [41, 71, 127, 255]); // theme-ratchet: content
    let approval = session.generation_state()["portal_sessions"].clone();
    let generation = session.generation_process_id();
    let candidate = session.reload_canonical_generation("capture replacement", "");
    assert_eq!(session.runtime.active_generation.candidate_id, candidate);
    assert_ne!(session.generation_process_id(), generation);
    let generation = session.generation_process_id();
    for (rejected, marker) in [
        (false, [53, 89, 139, 255]), // theme-ratchet: content
        (true, [67, 101, 151, 255]), // theme-ratchet: content
    ] {
        if rejected {
            let failures = session.logged("desktop_reload_failed").len();
            session.write_canonical_reference("invalid-capture-replacement\n");
            session.press_reload();
            assert_eq!(session.logged("desktop_reload_failed").len(), failures + 1);
            assert_eq!(session.generation_process_id(), generation);
        }
        assert_eq!(
            session.generation_state()["portal_sessions"],
            approval,
            "reload changed the exact approved session"
        );
        assert_eq!(session.runtime.wayland.desktop_captures.len(), 1);
        let mut standing = session.runtime.wayland.desktop_captures[0].clone();
        standing.frames = original.frames;
        assert_eq!(
            standing, original,
            "reload changed the broker-owned capture identity or source"
        );
        let frames = session.runtime.wayland.desktop_captures[0].frames;
        session.set_capture_color(marker);
        session.advance(interval);
        frame(&mut session, &mut reader, length, marker);
        assert_eq!(
            session.runtime.wayland.desktop_captures[0].frames,
            frames + 1
        );
    }
    let close = policy_call(
        &mut session,
        &launch,
        json!({"operation": "close_session", "session_handle": HANDLE}),
    );
    assert_eq!(
        policy_answer(&mut session, &close),
        json!({"outcome": "accepted"})
    );
    session.wait_for("the closed capture writer to finish", |session| {
        session.runtime.capture_streams.is_empty()
    });
    assert!(session.runtime.wayland.desktop_captures.is_empty());
}

fn locale(
    session: &mut HeadlessSession,
    launch: &launches::StartedLaunch,
    change: serde_json::Value,
) -> serde_json::Value {
    let answer: serde_json::Value = session.ask_desktop_service(
        launch,
        &json!({"service": "locale", "version": 1, "change": change}),
    );
    assert_eq!(answer["result"], "preferences", "{answer}");
    answer["preferences"].clone()
}

#[test]
fn a_standing_settings_window_can_change_the_region_after_reload_and_refusal() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(launches::StandIn::settings())
            .capture_logs(),
    );
    session.tap(keys::LEFT_META);
    session.type_text("Settings");
    let launch = match session.launch_start_menu_entry("Settings") {
        launches::HeadlessLaunch::Started(launch) if launch.application_id == "settings" => launch,
        other => panic!("the Start menu did not launch Settings: {other:?}"),
    };
    let mut program = session.connect_launch(&launch);
    let window = program.create_window(&mut session, "Settings", (1280, 800), None);
    let id = session.window_id("Settings");
    let connection = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|window| window.id == id)
        .unwrap()
        .client_connection;
    locale(
        &mut session,
        &launch,
        json!({"preference": "language", "value": "german"}),
    );
    locale(
        &mut session,
        &launch,
        json!({"preference": "show_seconds", "value": false}),
    );
    let before = locale(
        &mut session,
        &launch,
        json!({"preference": "region", "value": "germany"}),
    );
    assert_eq!(before["language"], "german");
    assert_eq!(before["language_selected"], true);
    assert_eq!(before["region"], "germany");
    assert_eq!(before["show_seconds"], false);
    let candidate = session.stage_generation(Bundle {
        desktop: "locale replacement",
        applications: "",
    });
    session.select_canonical(&candidate);
    let generation = session.generation_process_id();
    session.press_reload();
    assert_eq!(session.runtime.active_generation.candidate_id, candidate);
    assert_ne!(session.generation_process_id(), generation);
    let generation = session.generation_process_id();
    for rejected in [false, true] {
        if rejected {
            let failures = session.logged("desktop_reload_failed").len();
            session.write_canonical_reference("invalid-locale-replacement\n");
            session.press_reload();
            assert_eq!(session.logged("desktop_reload_failed").len(), failures + 1);
            assert_eq!(session.generation_process_id(), generation);
        }
        assert_eq!(
            locale(&mut session, &launch, serde_json::Value::Null),
            before
        );
        let mut changed = before.clone();
        changed["region"] = json!("united-kingdom");
        assert_eq!(
            locale(
                &mut session,
                &launch,
                json!({"preference": "region", "value": "united-kingdom"})
            ),
            changed
        );
        session.wait_for(
            "the surviving Settings window's region write to reach the durable store",
            |session| {
                session
                    .stored()
                    .is_some_and(|stored| stored["generation"]["locale"] == changed)
            },
        );
        assert_eq!(
            locale(
                &mut session,
                &launch,
                json!({"preference": "region", "value": "germany"})
            ),
            before
        );
        session.wait_for(
            "the surviving Settings window to restore only its region",
            |session| {
                session
                    .stored()
                    .is_some_and(|stored| stored["generation"]["locale"] == before)
            },
        );
        let standing = session
            .runtime
            .wayland
            .windows
            .iter()
            .find(|record| record.id == id)
            .expect("the original Settings window");
        assert_eq!(standing.client_connection, connection);
        assert!(standing.mapped);
        assert_eq!(
            session.launches().len(),
            1,
            "the locale service replaced the original app launch"
        );
    }
    program.close_window(&mut session, window);
    assert!(session
        .runtime
        .wayland
        .windows
        .iter()
        .all(|record| record.id != id));
}

#[test]
fn a_pending_file_question_keeps_its_window_and_answers_after_reload_and_refusal() {
    seeddesk_test_seal::seal_test!();
    use super::file_chooser::{entry, files, path_value, uri, Asking, Chooser};

    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(launches::StandIn::seedterm())
            .application(launches::StandIn::file_explorer())
            .capture_logs(),
    );
    let files = files(&session);
    let terminal = launch_terminal(&mut session);
    let bus = session.private_bus_without_document_services(&terminal);
    let bus_pid = bus.process_id();
    let mut asking = Asking::new(bus.client());
    let before = session.launches().len();
    let request = asking.ask(
        &mut session,
        "OpenFile",
        "Choose across replacement",
        vec![
            entry("directory", Value::Bool(true)),
            entry("current_folder", path_value(&files.folder)),
        ],
    );
    let mut chooser = Chooser::started(&mut session, before, &files.folder);
    let question = chooser.claim(&mut session);
    assert_eq!(question["asking"], "open_folder");
    assert_eq!(question["title"], "Choose across replacement");
    let pending = session.generation_state()["portal_file_chooser"].clone();
    assert!(!pending.is_null());
    let id = session.window_id("File question");
    let connection = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|window| window.id == id)
        .unwrap()
        .client_connection;
    let launch_count = session.launches().len();

    let generation = session.generation_process_id();
    let candidate = session.reload_canonical_generation("file question replacement", "");
    assert_eq!(session.runtime.active_generation.candidate_id, candidate);
    assert_ne!(session.generation_process_id(), generation);
    let generation = session.generation_process_id();
    for rejected in [false, true] {
        if rejected {
            let failures = session.logged("desktop_reload_failed").len();
            session.write_canonical_reference("invalid-file-question-replacement\n");
            session.press_reload();
            assert_eq!(session.logged("desktop_reload_failed").len(), failures + 1);
            assert_eq!(session.generation_process_id(), generation);
        }
        assert_eq!(session.generation_state()["portal_file_chooser"], pending);
        assert_eq!(
            chooser.claim(&mut session),
            question,
            "the original application relay could no longer claim its pending question"
        );
        let standing = session
            .runtime
            .wayland
            .windows
            .iter()
            .find(|window| window.id == id)
            .expect("the original chooser window");
        assert_eq!(standing.client_connection, connection);
        assert!(standing.mapped);
        assert_eq!(session.launches().len(), launch_count);
        assert!(super::generations::process_exists(bus_pid));
        session.roundtrip(&mut chooser.probe);
        assert!(
            !chooser.probe.state.windows[chooser.window].close_requested,
            "reload dismissed the still-pending question"
        );
    }

    chooser.choose(&mut session, &[&files.folder], &[], 0);
    let (code, results) = asking.response(&mut session, &request);
    assert_eq!(code, 0);
    assert_eq!(
        results["uris"],
        Value::Array {
            element: "s".to_owned(),
            items: vec![Value::Str(uri(&files.folder))],
        }
    );
    assert!(session.generation_state()["portal_file_chooser"].is_null());
    // Accepted choices are the app's completion: File Explorer closes its
    // own window after the service acknowledges its answer. Only withdrawal
    // asks the broker to close a question the app has not answered.
    chooser.probe.close_window(&mut session, chooser.window);
    assert!(session
        .runtime
        .wayland
        .windows
        .iter()
        .all(|window| window.id != id));
    assert_eq!(session.clock().elapsed(), Duration::ZERO);
}

/// A held capture clock composes no frame however far the clock moves, so a
/// test can hand the broker a request at a later instant before the overdue
/// frame exists; released, that frame is composed on the next turn.
#[test]
fn a_held_capture_clock_composes_no_frame_until_it_is_released() {
    seeddesk_test_seal::seal_test!();
    const HANDLE: &str = "/org/freedesktop/portal/desktop/session/1_2/held";
    let mut session = start();
    session.enable_virtual_capture();
    let launch = launch_terminal(&mut session);
    for call in [
        json!({"operation": "create_session", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/create", "session_handle": HANDLE}),
        json!({"operation": "select_sources", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/select", "session_handle": HANDLE, "source_types": 1, "multiple": false, "cursor_mode": 1, "persist_mode": 0}),
    ] {
        let call = policy_call(&mut session, &launch, call);
        assert_eq!(
            policy_answer(&mut session, &call),
            json!({"outcome": "accepted"})
        );
    }
    let start = policy_call(
        &mut session,
        &launch,
        json!({"operation": "start", "request_handle": "/org/freedesktop/portal/desktop/request/1_2/start", "session_handle": HANDLE}),
    );
    approve_only_monitor(&mut session);
    let approved = policy_answer(&mut session, &start);
    assert_eq!(approved["outcome"], "capture_approved", "{approved}");
    let capture = approved["capture"]
        .as_u64()
        .expect("the approved capture identity");
    let (reader, writer) = UnixStream::pair().expect("the portal's capture descriptor");
    let begun = begin_stream(&mut session, &launch, HANDLE, capture, writer.into());
    let started = policy_answer(&mut session, &begun);
    assert_eq!(started["outcome"], "stream_started", "{started}");
    let interval = session.runtime.capture_streams[0].interval;
    assert_eq!(session.runtime.capture_streams[0].frames, 1);

    session.hold_capture_clock();
    session.advance(interval * 3);
    assert_eq!(
        session.runtime.capture_streams[0].frames, 1,
        "a held capture clock composed a frame"
    );

    session.release_capture_clock();
    session.settle();
    assert_eq!(session.runtime.capture_streams[0].frames, 4);
    drop(reader);
}

#[test]
fn runtime_export_refresh_keeps_the_latest_declaration_during_preparation() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let uid = session.runtime.application_session.uid;
    let publication = PathBuf::from(format!("/run/user/{uid}/seeddesk/accepted-services"));
    let old = fs::read_link(&publication).unwrap();
    for version in [b"first".as_slice(), b"superseded", b"latest"] {
        // No loop dispatch occurs between these observations. Filesystem
        // preparation can finish, but only the broker's later callback can
        // commit, so this checkpoint is independent of thread scheduling.
        session
            .runtime
            .begin_runtime_export_refresh(
                publication.clone(),
                vec![seeddesk_core::activation_exports::RuntimeExport {
                    path: "observation".into(),
                    contents: seeddesk_core::activation_exports::ExportContents::File {
                        bytes: version.into(),
                    },
                }],
            )
            .unwrap();
    }
    assert_eq!(fs::read_link(&publication).unwrap(), old);
    session.wait_for("latest coalesced runtime declaration", |_| {
        fs::read(publication.join("observation")).ok().as_deref() == Some(b"latest")
    });
    assert!(!old.exists());
}

/// Stop at the real bound Restore checkpoint without accepting the candidate.
/// Both pre-existing daemons must keep discovering the accepted catalog; a
/// later accepted reload updates dormant activation while a live helper stays.
#[test]
fn runtime_exports_change_only_at_acceptance_and_keep_existing_helpers_alive() {
    seeddesk_test_seal::seal_test!();
    // Production brokers protect credentials, which also denies other
    // processes access to their /proc executable and descriptor links.
    authentication::protect_process_credentials().unwrap();
    assert!(!authentication::process_is_dumpable());
    let mut session = start();
    let manifest = &session.runtime.wayland.desktop.manifest;
    let declaration = manifest
        .repository_application_launcher
        .as_ref()
        .unwrap()
        .arguments
        .iter()
        .find_map(|argument| argument.strip_prefix("--cooperation-registry="))
        .expect("the planned cooperation declaration");
    let declared = fs::read(declaration).expect("bound initialization prepared the declared data");
    let registry: seeddesk_core::application_cooperation::CooperationRegistry =
        serde_json::from_slice(&declared).unwrap();
    registry.validate().unwrap();
    assert_eq!(
        manifest
            .repository_application_environment
            .get(seeddesk_core::application_cooperation::REGISTRY_ENVIRONMENT),
        Some(&ApplicationValue::Literal {
            text: declaration.to_owned()
        })
    );
    let launch = launch_terminal(&mut session);
    let bus = session.private_bus(&launch);
    let second_launch = launch_terminal(&mut session);
    let second_bus = session.private_bus(&second_launch);
    let mut first = bus.client();
    let mut second = second_bus.client();
    const PORTAL: &str = "org.freedesktop.portal.Desktop";
    let uid = session.runtime.application_session.uid;
    let publication = PathBuf::from(format!("/run/user/{uid}/seeddesk/accepted-services"));
    let before_refresh = fs::read_link(&publication).unwrap();
    session
        .runtime
        .queue_desktop_work(DesktopWork::RuntimeExports);
    session.wait_for("accepted runtime export refresh", |_| {
        fs::read_link(&publication).unwrap() != before_refresh
    });
    assert!(!before_refresh.exists());
    let accepted = fs::read_link(&publication).unwrap();
    let host = fs::read_link(publication.join("notification-host")).unwrap();
    let executable = session.runtime.wayland.desktop.path.clone();
    let mut candidate = DesktopWorker::start_with_deadline(
        &executable,
        &session.runtime.application_session,
        session.runtime.broker_mount_namespace.as_raw_fd(),
        None,
        None,
    )
    .unwrap();
    candidate.expect_runtime_export_epoch(session.runtime.wayland.desktop.runtime_export_epoch());
    let state = session.runtime.wayland.desktop_snapshot_for_generation();
    candidate
        .restore(&state, &session.runtime.repository_catalog)
        .unwrap();
    assert_eq!(fs::read_link(&publication).unwrap(), accepted);
    assert_eq!(
        fs::read_link(publication.join("notification-host")).unwrap(),
        host
    );
    let read = || {
        Message::call(
            PORTAL,
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
            "Read",
        )
        .with_body(vec![
            Value::Str("org.freedesktop.appearance".into()),
            Value::Str("color-scheme".into()),
        ])
    };
    assert_eq!(first.call_ok(read()).len(), 1);
    let owner = first.wait_for_owner(PORTAL, true).unwrap();
    let process = first.call_ok(
        Message::call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetConnectionUnixProcessID",
        )
        .with_body(vec![Value::Str(owner.clone())]),
    );
    let [Value::Uint32(pid)] = process.as_slice() else {
        panic!("portal process identity missing")
    };
    let old_pid = *pid;
    drop(candidate);
    assert_eq!(fs::read_link(&publication).unwrap(), accepted);
    assert_eq!(
        fs::read_link(publication.join("notification-host")).unwrap(),
        host
    );
    assert_eq!(first.call_ok(read()).len(), 1);
    assert_eq!(
        first.owner(PORTAL).unwrap().as_deref(),
        Some(owner.as_str())
    );
    assert!(second.wait_for_owner(PORTAL, false).is_none());

    let next = session.reload_canonical_generation("runtime catalog accepted", "");
    assert_eq!(session.runtime.active_generation.candidate_id, next);
    assert_ne!(fs::read_link(&publication).unwrap(), accepted);
    assert!(
        !accepted.exists(),
        "the retired catalog kept growing across reloads"
    );
    assert!(super::generations::process_exists(
        old_pid.try_into().unwrap()
    ));
    assert_eq!(
        first.owner(PORTAL).unwrap().as_deref(),
        Some(owner.as_str())
    );
    assert_eq!(first.call_ok(read()).len(), 1);
    // This daemon cached its service directory before replacement. Its first
    // lazy activation must still reach the accepted implementation.
    assert_eq!(second.call_ok(read()).len(), 1);
    let name = second.wait_for_owner(PORTAL, true).unwrap();
    let process = second.call_ok(
        Message::call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetConnectionUnixProcessID",
        )
        .with_body(vec![Value::Str(name)]),
    );
    let [Value::Uint32(pid)] = process.as_slice() else {
        panic!("portal process identity missing")
    };
    use std::os::unix::fs::MetadataExt;
    let running = fs::metadata(format!("/proc/{pid}/exe")).unwrap();
    let selected = fs::metadata(&session.runtime.wayland.desktop.path).unwrap();
    assert_eq!(
        (running.dev(), running.ino()),
        (selected.dev(), selected.ino())
    );
}
