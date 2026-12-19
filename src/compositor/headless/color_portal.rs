//! Attended PickColor across the real private bus, broker, generation and
//! software GLES source. Encoder work and delivery have separate boundaries;
//! absences follow a consumed worker answer and a bus roundtrip, never a delay.

use super::bus_client::BusClient;
use super::launches::{StandIn, StartedLaunch};
use super::private_bus::{launch_terminal, PrivateBus};
use super::probe::Probe;
use super::*;
use crate::dbus::{Message, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE, PEER_INTERFACE};
use serde_json::{json, Value as Json};

const OUTPUT: &str = "Virtual-1";
const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SCREENSHOT: &str = "org.freedesktop.portal.Screenshot";
const REQUEST: &str = "org.freedesktop.portal.Request";
const KNOWN: [u8; 4] = [23, 71, 127, 255]; // theme-ratchet: content
const NEW: [u8; 4] = [173, 43, 89, 255]; // theme-ratchet: content

fn call(
    session: &mut HeadlessSession,
    client: &mut BusClient,
    message: Message,
) -> Result<Message> {
    let serial = client.begin_call(message);
    let mut answer = None;
    session.wait_for("the color portal's method reply", |_| {
        answer = client.poll_reply(serial);
        answer.is_some()
    });
    answer.expect("the method replied")
}

fn responses(client: &mut BusClient, path: &str) -> Vec<Message> {
    client.take_signals(|m| m.path.as_deref() == Some(path) && m.is(REQUEST, "Response"))
}

/// These are the helper's own private destinations, never a URI or file
/// returned to the public caller. Only one color request runs in this fixture.
fn pixel_files(bus: &PrivateBus) -> Vec<PathBuf> {
    match fs::read_dir(bus.runtime_directory().join("seeddesk-screenshots")) {
        Ok(entries) => entries
            .map(|entry| entry.expect("a private pixel file").path())
            .collect(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("inspect the helper's private pixel directory: {error}"),
    }
}

/// A real caller and a second subscribed connection: a broadcast success or
/// a response redirected after caller loss cannot hide behind caller cleanup.
struct Desk {
    caller: Option<BusClient>,
    observer: BusClient,
    scene: Probe,
    bus: PrivateBus,
    launch: StartedLaunch,
    window: usize,
    id: u64,
    connection: u64,
    target: crate::model::Point,
    helper_pid: u32,
    consumed: u64,
    tokens: u32,
    session: HeadlessSession,
}

impl Desk {
    fn start() -> Self {
        Self::with_settings(false)
    }

    fn with_settings(settings: bool) -> Self {
        let mut start = HeadlessStart::single(OUTPUT, 1280, 800)
            .application(StandIn::seedterm())
            .capture_logs();
        if settings {
            start = start.application(StandIn::settings());
        }
        let mut session = HeadlessSession::start_with(start);
        session.enable_software_rendering();
        if settings {
            session.tap(keys::LEFT_META);
            session.type_text("settings");
            assert!(matches!(session.launch_start_menu_entry("Settings"),
                super::launches::HeadlessLaunch::Started(ref launch) if launch.application_id == "settings"));
        }
        let launch = launch_terminal(&mut session);
        let mut scene = session.connect_launch(&launch);
        let window = scene.create_window(&mut session, "Color source", (1000, 650), None);
        scene.set_fullscreen(&mut session, window);
        let id = session.window_id("Color source");
        let connection = session
            .runtime
            .wayland
            .windows
            .iter()
            .find(|w| w.id == id)
            .unwrap()
            .client_connection;
        let content = session.client_rectangle(id);
        let target = crate::model::Point {
            x: f64::from(content.x + content.width * 3 / 4),
            y: f64::from(content.y + content.height * 3 / 4),
        };
        let bus = session.private_bus_with_diagnostics(&launch);
        let mut caller = bus.client();
        let mut observer = bus.client();
        for client in [&mut caller, &mut observer] {
            client.subscribe(&format!(
                "type='signal',interface='{REQUEST}',member='Response'"
            ));
        }
        let mut desk = Self {
            caller: Some(caller),
            observer,
            scene,
            bus,
            launch,
            window,
            id,
            connection,
            target,
            helper_pid: 0,
            consumed: 0,
            tokens: 0,
            session,
        };
        desk.paint(KNOWN);
        let frame = desk.session.render_output(OUTPUT);
        assert_eq!(frame.pixel(target.x as u32, target.y as u32), KNOWN);
        desk
    }

    fn paint(&mut self, rgba: [u8; 4]) {
        self.scene.draw_solid(&mut self.session, self.window, rgba);
    }

    fn state(&mut self) -> Json {
        self.session.generation_state()["portal_color"].clone()
    }

    fn phase(&mut self, phase: &str) {
        self.session.wait_for("the color selection phase", |s| {
            s.generation_state()["portal_color"]["phase"] == phase
        });
    }

    fn control(&mut self, id: &str) -> WidgetInventoryNode {
        self.session
            .inventory()
            .one(id, |n| n.control_id.as_deref() == Some(id))
            .1
            .clone()
    }

    fn press(&mut self, id: &str) {
        let node = self.control(id);
        assert!(node.interaction.enabled, "{id} is disabled");
        self.session.click(centre(&node));
    }

    fn ask(&mut self) -> String {
        self.tokens += 1;
        let token = format!("color{}", self.tokens);
        let caller = self.caller.as_mut().expect("the caller is connected");
        let expected = format!(
            "{PATH}/request/{}/{token}",
            caller
                .unique_name()
                .trim_start_matches(':')
                .replace('.', "_")
        );
        let message = Message::call(PORTAL, PATH, SCREENSHOT, "PickColor").with_body(vec![
            Value::Str(String::new()),
            Value::Array {
                element: "{sv}".into(),
                items: vec![super::file_chooser::entry(
                    "handle_token",
                    Value::Str(token),
                )],
            },
        ]);
        assert_eq!(
            message
                .body
                .iter()
                .map(Value::signature)
                .collect::<String>(),
            "sa{sv}"
        );
        let reply =
            call(&mut self.session, caller, message).expect("PickColor returns its request handle");
        assert_eq!(reply.body, [Value::ObjectPath(expected.clone())]);
        let owner = reply.sender.expect("the bus identifies the portal helper");
        let pid = self.observer.call_ok(
            Message::call(
                BUS_SERVICE,
                BUS_PATH,
                BUS_INTERFACE,
                "GetConnectionUnixProcessID",
            )
            .with_body(vec![Value::Str(owner)]),
        );
        let [Value::Uint32(pid)] = pid.as_slice() else {
            panic!("no helper PID: {pid:?}")
        };
        self.helper_pid = *pid;
        self.consumed = self.consumed_answers();
        self.phase("question");
        assert_eq!(self.state()["request_handle"], expected);
        assert_eq!(
            self.state()["application_instance"],
            serde_json::to_value(DesktopApplicationInstance::Launch {
                serial: self.launch.serial
            })
            .unwrap()
        );
        assert_eq!(self.state()["frame"], 0);
        assert!(self.session.runtime.held_desktop.is_none());
        expected
    }

    fn begin(&mut self) {
        self.press("color-begin");
        self.phase("selecting");
        assert_eq!(self.state()["targeted"], false);
        assert!(!self.control("color-confirm").interaction.enabled);
        let color = self.state();
        assert_ne!(color["frame"], 0);
        assert_eq!(
            self.session.runtime.held_desktop.as_ref().unwrap().frame,
            color["frame"].as_u64().unwrap()
        );
    }

    fn target(&mut self) {
        self.session.move_pointer(self.target);
        assert_eq!(self.state()["targeted"], true);
        assert_eq!(
            self.state()["picker"]["target"],
            json!({"output":0,"x":self.target.x as i32,"y":self.target.y as i32})
        );
    }

    fn response(&mut self, request: &str, code: u32, rgb: Option<[u8; 4]>) {
        let caller = self.caller.as_mut().unwrap();
        let mut got = Vec::new();
        self.session.wait_for("the directed color Response", |_| {
            got.extend(responses(caller, request));
            !got.is_empty()
        });
        assert_eq!(got.len(), 1);
        let signal = &got[0];
        assert_eq!(signal.destination.as_deref(), Some(caller.unique_name()));
        let results = Value::Array {
            element: "{sv}".into(),
            items: rgb
                .map(|rgba| {
                    vec![super::file_chooser::entry(
                        "color",
                        Value::Struct(
                            rgba[..3]
                                .iter()
                                .map(|v| Value::Double(f64::from(*v) / 255.0))
                                .collect(),
                        ),
                    )]
                })
                .unwrap_or_default(),
        };
        assert_eq!(signal.body, [Value::Uint32(code), results]);
        self.drained();
        assert!(
            responses(self.caller.as_mut().unwrap(), request).is_empty(),
            "Response repeated after worker completion"
        );
        assert!(
            responses(&mut self.observer, request).is_empty(),
            "Response was broadcast to another caller"
        );
        self.retired();
    }

    fn consumed_answers(&self) -> u64 {
        self.bus
            .helper_diagnostics()
            .lines()
            .filter_map(|line| serde_json::from_str::<Json>(line).ok())
            .filter(|line| {
                line["event"] == "portal_worker_answer_consumed" && line["pid"] == self.helper_pid
            })
            .filter_map(|line| line["consumed"].as_u64())
            .max()
            .unwrap_or(0)
    }

    fn drained(&mut self) {
        let pid = self.helper_pid;
        let goal = self.consumed + 1;
        self.session
            .wait_for("this helper to consume the color worker answer", |_| {
                self.bus
                    .helper_diagnostics()
                    .lines()
                    .filter_map(|line| serde_json::from_str::<Json>(line).ok())
                    .any(|line| {
                        line["event"] == "portal_worker_answer_consumed"
                            && line["pid"] == pid
                            && line["consumed"].as_u64().is_some_and(|n| n >= goal)
                    })
            });
        let reply = call(
            &mut self.session,
            &mut self.observer,
            Message::call(PORTAL, PATH, PEER_INTERFACE, "Ping"),
        )
        .unwrap();
        assert!(reply.body.is_empty());
        self.consumed = goal;
        // Worker drops the private file guard before sending its reply, so consuming the reply
        // guarantees deletion.
        assert!(
            pixel_files(&self.bus).is_empty(),
            "the drained color worker retained its private pixel file"
        );
    }

    fn retired(&mut self) {
        self.session
            .wait_for("the color request and writer to retire", |s| {
                s.generation_state()["portal_color"].is_null()
                    && s.runtime.image_captures.is_empty()
                    && s.runtime.held_desktop.is_none()
            });
    }

    fn assert_client(&mut self) {
        let window = self
            .session
            .runtime
            .wayland
            .windows
            .iter()
            .find(|w| w.id == self.id)
            .expect("the original client window");
        assert_eq!(window.client_connection, self.connection);
        assert!(window.mapped);
        assert_eq!(self.session.launches().len(), 1);
        assert!(self.session.private_bus_registered(&self.bus));
        self.session.roundtrip(&mut self.scene);
        assert!(!self.scene.state.windows[self.window].close_requested);
    }
}

/// Replace only the loop's completion destination, leaving the real writer,
/// descriptor and public portal worker running. A receipt proves encoding
/// finished; delivering it later crosses the ordinary completion callback.
struct HeldCompletion {
    receiver: channel::Channel<FinishedImageCapture>,
    original: channel::Sender<FinishedImageCapture>,
    finished: Option<FinishedImageCapture>,
    capture: u64,
}

impl HeldCompletion {
    fn hold(session: &mut HeadlessSession) -> Self {
        let (sender, receiver) = channel::channel();
        let original = std::mem::replace(&mut session.runtime.image_completion_sender, sender);
        Self {
            receiver,
            original,
            finished: None,
            capture: 0,
        }
    }

    fn written(&mut self, desk: &mut Desk, expected: [u8; 4]) {
        desk.phase("writing");
        let color = desk.state();
        self.capture = color["capture"].as_u64().expect("the approved capture");
        desk.session
            .wait_for("the real one-pixel writer's held completion", |_| {
                self.finished = self.receiver.try_recv().ok();
                self.finished.is_some()
            });
        assert_eq!(
            desk.state(),
            color,
            "encoding cannot publish before delivery"
        );
        assert!(desk
            .session
            .runtime
            .image_captures
            .contains_key(&self.capture));
        let files = pixel_files(&desk.bus);
        assert_eq!(
            files.len(),
            1,
            "the held writer must own exactly one private destination"
        );
        let bytes = fs::read(&files[0]).expect("read the real writer's completed private PNG");
        let pixel = seeddesk_core::icon::decode_png_with_max_pixels(&bytes, 1)
            .expect("exactly one encoded pixel");
        assert_eq!((pixel.width, pixel.height), (1, 1));
        assert_eq!(
            pixel.pixels,
            [expected],
            "the completed writer encoded a different or live color"
        );
    }

    fn release(self, desk: &mut Desk, expected: &str) {
        desk.session.runtime.image_completion_sender = self.original;
        desk.session
            .runtime
            .image_completion_sender
            .send(self.finished.expect("a positively completed writer"))
            .unwrap();
        let capture = self.capture;
        desk.session.wait_for("the released image completion", |s| {
            s.logged("image_capture_finished")
                .iter()
                .any(|v| v["capture"] == capture)
        });
        let log = desk
            .session
            .logged("image_capture_finished")
            .into_iter()
            .find(|v| v["capture"] == capture)
            .unwrap();
        assert_eq!(log["outcome"], expected);
        assert_eq!(
            (log["width"].as_u64(), log["height"].as_u64()),
            (Some(1), Some(1))
        );
    }
}

#[test]
fn pick_color_returns_one_normalized_srgb_struct_after_deliberate_native_confirmation() {
    seeddesk_test_seal::seal_test!();
    let mut desk = Desk::start();
    let request = desk.ask();
    desk.begin();
    // A second press with no deliberate target cannot approve the default.
    let confirm = desk.control("color-confirm");
    desk.session.click(centre(&confirm));
    assert_eq!(desk.state()["phase"], "selecting");
    assert_eq!(desk.state()["targeted"], false);
    assert!(responses(desk.caller.as_mut().unwrap(), &request).is_empty());
    desk.paint(NEW);
    desk.target();
    let mut completion = HeldCompletion::hold(&mut desk.session);
    desk.press("color-confirm");
    completion.written(&mut desk, KNOWN);
    completion.release(&mut desk, "completed");
    desk.response(&request, 0, Some(KNOWN));
    desk.assert_client();

    let request = desk.ask();
    desk.session.tap(keys::TAB);
    desk.session.tap(keys::ENTER);
    desk.phase("selecting");
    desk.session.tap(keys::RIGHT);
    assert_eq!(desk.state()["targeted"], true);
    desk.session.tap(keys::ENTER);
    desk.response(&request, 0, Some(NEW));
    assert_eq!(desk.session.clock().elapsed(), Duration::ZERO);
}

#[test]
fn native_cancel_and_escape_return_empty_cancelled_responses_without_a_capture() {
    seeddesk_test_seal::seal_test!();
    let mut desk = Desk::start();
    let request = desk.ask();
    desk.press("color-cancel");
    desk.response(&request, 1, None);
    let request = desk.ask();
    desk.begin();
    desk.target();
    desk.session.tap(keys::ESCAPE);
    desk.response(&request, 1, None);
    assert!(desk.session.logged("image_capture_finished").is_empty());
    desk.assert_client();
    assert_eq!(desk.session.clock().elapsed(), Duration::ZERO);
}

#[test]
fn real_mouse_keys_cannot_begin_or_confirm_the_attended_color_selection() {
    seeddesk_test_seal::seal_test!();
    const KP5: u32 = 76;
    let mut desk = Desk::with_settings(true);
    let settings = desk
        .session
        .launches()
        .iter()
        .find_map(|launch| match launch {
            super::launches::HeadlessLaunch::Started(launch)
                if launch.application_id == "settings" =>
            {
                Some(launch.clone())
            }
            _ => None,
        })
        .expect("the Settings fixture launched before the fullscreen source");
    let change = desk.session.call_desktop_service_as(
        &settings,
        &serde_json::to_vec(&json!({
            "service": "accessibility", "version": 1,
            "change": {"kind": "mouse_keys", "on": true},
        }))
        .unwrap(),
    );
    let answer: Json = serde_json::from_slice(&desk.session.answer(&change)).unwrap();
    assert_eq!(answer["aids"]["mouse_keys"], true, "{answer}");
    assert!(desk.session.runtime.wayland.input_access.mouse_keys);

    // Background question owns its panel while the unrelated program's keyboard still routes
    // through MouseKeys (computed from focus, never edited in generation state). Unset fullscreen
    // via the client request so the bar raises the unrelated window instead of needing a hidden bar
    // button.
    desk.scene.unset_fullscreen(&mut desk.session, desk.window);
    desk.paint(KNOWN);
    let content = desk.session.client_rectangle(desk.id);
    desk.target = crate::model::Point {
        x: f64::from(content.x + content.width - 20),
        y: f64::from(content.y + content.height - 20),
    };
    let mut unrelated = desk.session.connect();
    let window = unrelated.create_window(&mut desk.session, "Unrelated keyboard", (320, 240), None);
    desk.session.raise("Unrelated keyboard");
    desk.session.roundtrip(&mut unrelated);
    assert_eq!(
        desk.session
            .render_output(OUTPUT)
            .pixel(desk.target.x as u32, desk.target.y as u32),
        KNOWN
    );
    let request = desk.ask();
    assert_eq!(desk.state()["keyboard_active"], false);
    let begin = desk.control("color-begin");
    desk.session.move_pointer(centre(&begin));
    let before = desk.state();
    let sequence = desk.session.runtime.keypad_press_sequence;
    // Keep this physical keypad key down, so the broker's real admission can
    // also produce a later synthesized click after selection has begun.
    desk.session.key(KP5, true);
    assert_eq!(
        desk.session.runtime.keypad_press_sequence,
        sequence - 1,
        "MouseKeys produced no click"
    );
    assert!(desk.session.runtime.synthetic_input.is_empty());
    assert_eq!(
        desk.state(),
        before,
        "a real synthesized click began the question"
    );
    assert!(responses(desk.caller.as_mut().unwrap(), &request).is_empty());

    desk.begin();
    desk.target();
    let confirm = desk.control("color-confirm");
    desk.session.move_pointer(centre(&confirm));
    let before = desk.state();
    let sequence = desk.session.runtime.keypad_press_sequence;
    // Selecting owns the keyboard, so MouseKeys no longer maps fresh keys.
    // Exercise its ordinary engine action against the genuinely retained
    // keypad press. The broker supplies the origin, time and input event.
    desk.session.runtime.handle_desktop_action_with_resources(
        DesktopAction::PointerButtonByKeys {
            button: PRIMARY_BUTTON,
            pressed: true,
            key_press: None,
        },
        &mut PreparedPreferenceWrite::untagged(),
        &mut PreparedExecutableResponse::empty(),
    );
    desk.session.wait_for(
        "the real synthesized confirm press to reach the broker",
        |s| {
            s.runtime.keypad_buttons.contains(&PRIMARY_BUTTON)
                && s.runtime
                    .wayland
                    .pressed_pointer_buttons
                    .contains(&PRIMARY_BUTTON)
        },
    );
    assert_eq!(desk.session.runtime.keypad_press_sequence, sequence - 1);
    assert_eq!(
        desk.session
            .runtime
            .wayland
            .held_pointer_presses
            .inferred_origin(PRIMARY_BUTTON),
        None,
        "a synthesized click must not create native pointer evidence",
    );
    assert_eq!(
        desk.state(),
        before,
        "the synthesized press armed color confirmation"
    );
    desk.session.runtime.handle_desktop_action_with_resources(
        DesktopAction::PointerButtonByKeys {
            button: PRIMARY_BUTTON,
            pressed: false,
            key_press: None,
        },
        &mut PreparedPreferenceWrite::untagged(),
        &mut PreparedExecutableResponse::empty(),
    );
    desk.session
        .wait_for("the actual synthesized confirm release", |s| {
            !s.runtime
                .wayland
                .pressed_pointer_buttons
                .contains(&PRIMARY_BUTTON)
                && s.runtime.synthetic_input.is_empty()
        });
    assert_eq!(
        desk.state(),
        before,
        "synthesized confirmation disclosed a color"
    );
    assert!(desk.session.runtime.image_captures.is_empty());
    assert!(responses(desk.caller.as_mut().unwrap(), &request).is_empty());
    desk.session.key(KP5, false);
    desk.press("color-confirm");
    desk.response(&request, 0, Some(KNOWN));
    unrelated.close_window(&mut desk.session, window);
    assert_eq!(desk.session.clock().elapsed(), Duration::ZERO);
}

#[test]
fn request_close_and_caller_loss_fence_real_late_work_without_a_response() {
    seeddesk_test_seal::seal_test!();
    let mut desk = Desk::start();
    let request = desk.ask();
    let before = desk.state();
    let error = call(
        &mut desk.session,
        &mut desk.observer,
        Message::call(PORTAL, &request, REQUEST, "Close"),
    )
    .expect_err("another bus owner cannot Close");
    assert!(error.to_string().contains("NotAllowed"), "{error:#}");
    assert_eq!(desk.state(), before);
    desk.begin();
    desk.target();
    let mut completion = HeldCompletion::hold(&mut desk.session);
    desk.press("color-confirm");
    completion.written(&mut desk, KNOWN);
    let reply = call(
        &mut desk.session,
        desk.caller.as_mut().unwrap(),
        Message::call(PORTAL, &request, REQUEST, "Close"),
    )
    .unwrap();
    assert!(reply.body.is_empty());
    desk.session
        .wait_for("Close to withdraw the writing request", |s| {
            s.generation_state()["portal_color"].is_null()
        });
    completion.release(&mut desk, "failed");
    desk.drained();
    desk.retired();
    assert!(responses(desk.caller.as_mut().unwrap(), &request).is_empty());
    assert!(responses(&mut desk.observer, &request).is_empty());

    let request = desk.ask();
    desk.begin();
    desk.target();
    let mut completion = HeldCompletion::hold(&mut desk.session);
    desk.press("color-confirm");
    completion.written(&mut desk, KNOWN);
    drop(desk.caller.take());
    desk.session
        .wait_for("owner loss to withdraw the writing request", |s| {
            s.generation_state()["portal_color"].is_null()
        });
    completion.release(&mut desk, "failed");
    desk.drained();
    desk.retired();
    assert!(responses(&mut desk.observer, &request).is_empty());
    desk.caller = Some(desk.bus.client());
    desk.caller.as_mut().unwrap().subscribe(&format!(
        "type='signal',interface='{REQUEST}',member='Response'"
    ));
    let fresh = desk.ask();
    desk.begin();
    desk.target();
    desk.press("color-confirm");
    desk.response(&fresh, 0, Some(KNOWN));
    desk.assert_client();
    assert_eq!(desk.session.clock().elapsed(), Duration::ZERO);
}

fn reload(desk: &mut Desk, phase: &'static str) {
    let before = desk.state();
    assert_eq!(before["phase"], phase);
    let source = desk
        .session
        .runtime
        .held_desktop
        .as_ref()
        .map(|held| held.rasters[0].image.clone());
    let generation = desk.session.generation_process_id();
    let candidate = desk.session.reload_canonical_generation(phase, "");
    assert_eq!(
        desk.session.runtime.active_generation.candidate_id,
        candidate
    );
    assert_ne!(desk.session.generation_process_id(), generation);
    assert_eq!(
        desk.state(),
        before,
        "reload changed phase, frame, caller or target"
    );
    desk.assert_client();
    let generation = desk.session.generation_process_id();
    let failures = desk.session.logged("desktop_reload_failed").len();
    desk.session
        .write_canonical_reference("invalid-color-replacement\n");
    desk.session.press_reload();
    assert_eq!(
        desk.session.logged("desktop_reload_failed").len(),
        failures + 1
    );
    assert_eq!(desk.session.generation_process_id(), generation);
    assert_eq!(
        desk.state(),
        before,
        "rejected reload changed color authority"
    );
    if let Some(source) = source {
        assert!(Arc::ptr_eq(
            &source,
            &desk.session.runtime.held_desktop.as_ref().unwrap().rasters[0].image
        ));
    }
    desk.assert_client();
}

#[test]
fn compatible_and_rejected_reloads_preserve_question_selection_and_pending_real_write() {
    seeddesk_test_seal::seal_test!();
    let mut desk = Desk::start();
    let request = desk.ask();
    reload(&mut desk, "question");
    desk.begin();
    desk.target();
    desk.paint(NEW);
    reload(&mut desk, "selecting");
    let mut completion = HeldCompletion::hold(&mut desk.session);
    desk.press("color-confirm");
    completion.written(&mut desk, KNOWN);
    reload(&mut desk, "writing");
    completion.release(&mut desk, "completed");
    desk.response(&request, 0, Some(KNOWN));
    desk.assert_client();
    assert_eq!(desk.session.clock().elapsed(), Duration::ZERO);
}

#[test]
fn lock_vt_geometry_and_output_reincarnation_withdraw_a_real_pending_color_write() {
    seeddesk_test_seal::seal_test!();
    let mut desk = Desk::start();
    for change in ["geometry", "reincarnation", "vt", "lock"] {
        let request = desk.ask();
        desk.begin();
        desk.target();
        let mut completion = HeldCompletion::hold(&mut desk.session);
        desk.press("color-confirm");
        completion.written(&mut desk, KNOWN);
        match change {
            "geometry" => {
                let original = desk.session.display_configurations();
                let mut changed = original.clone();
                changed[0].orientation = DisplayOrientation::Inverted;
                desk.session
                    .runtime
                    .apply_display_configuration(&changed)
                    .unwrap();
                desk.session.settle();
                desk.session
                    .runtime
                    .apply_display_configuration(&original)
                    .unwrap();
                desk.session.settle();
            }
            "reincarnation" => {
                let original = desk.session.display_configurations();
                desk.session
                    .runtime
                    .disconnect_output(OutputKey::Virtual(0));
                desk.session
                    .runtime
                    .connect_virtual_output(0, &VirtualDisplay::new(OUTPUT, 1280, 800))
                    .unwrap();
                desk.session.runtime.rebuild_output_layout().unwrap();
                assert_eq!(desk.session.display_configurations(), original);
            }
            "vt" => {
                desk.session.switch_away(AWAY_VT);
                desk.session.switch_back();
            }
            "lock" => desk.session.chord(&[keys::LEFT_META], keys::L),
            _ => unreachable!(),
        }
        completion.release(&mut desk, "failed");
        // Lock cancels; a withdrawn source is a non-success error. Neither
        // result can contain the tuple which the held writer already encoded.
        desk.response(&request, if change == "lock" { 1 } else { 2 }, None);
        desk.assert_client();
    }
    assert_eq!(desk.session.clock().elapsed(), Duration::ZERO);
}
