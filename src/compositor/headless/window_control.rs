//! Take Over's window sessions, end to end on a headless session: the
//! broker's own window-session state machine, the real generation's window
//! picker and title bars, and real Wayland clients — the chat's Mutator, the
//! terminal it shares and the windows that terminal opens — with the person's
//! presses and keys injected where libinput's would arrive.
//!
//! The scripted client sends the chat host gateway's JSON over an actual
//! credential-checked Unix connection, through the production control
//! decoder and event-loop dispatcher. A refusal is the broker's wire reply:
//! the gateway reports exactly that to the agent as `refused`. What the
//! gateway itself adds — withholding status before any grant, dropping the
//! pending window from what the agent sees, the revoked flag — is the
//! Mutator's own unit tests'.
//!
//! This is what the `window-control` VM case asserted about the broker,
//! including its X11 family: the X programs of a controlled terminal's launch,
//! on the X server the broker gave that launch, asking to join, taking the
//! agent's keys, a dialog inheriting the grant and a popup nobody parented
//! joining what the agent sees only once the person allows it. What stays
//! there needs a real machine: real toolkits, the portal, captures of
//! scanned-out windows, the scoped paste into a real terminal, and the
//! sandboxed provider's own MCP wire.

use super::launches::StandIn;
use super::probe::*;
use super::x_probe::*;
use super::*;
use crate::window_access::{
    WindowGeometry, WindowInfo, WindowInput, WindowOperation, WindowSessionCommand,
    WindowSessionReply, WindowSessionStatus,
};

const CHAT: &str = "0000000000000000000000000000000a";
const OTHER_CHAT: &str = "0000000000000000000000000000000b";

struct TakeOver {
    session: HeadlessSession,
    control: HeadlessGenerationControl,
    mutator: Probe,
    mutator_window: usize,
    mutator_closed: bool,
}

impl TakeOver {
    fn start() -> Self {
        Self::start_with(HeadlessStart::single("Virtual-1", 1600, 1000))
    }

    fn start_with(start: HeadlessStart) -> Self {
        let mut session = HeadlessSession::start_with(start);
        let control = session.attach_generation_control();
        let (mutator, mutator_window) =
            session.open_window_as(ProbeIdentity::new("mutator", 100), "Mutator", (500, 400));
        Self {
            session,
            control,
            mutator,
            mutator_window,
            mutator_closed: false,
        }
    }

    /// The person closes the Mutator, whose chats' hosts stay.
    fn close_mutator(&mut self) {
        self.mutator
            .close_window(&mut self.session, self.mutator_window);
        self.mutator_closed = true;
        self.session.settle();
    }

    /// One chat's request, as its host's gateway makes it. The Mutator
    /// repaints whatever the answer changed, and that is the client traffic
    /// that carries a picker request on to the desktop.
    fn request(&mut self, chat: &str, command: WindowSessionCommand) -> Result<WindowSessionReply> {
        let reply = self.exchange(
            serde_json::json!({
                "version": GENERATION_CONTROL_VERSION,
                "command": "window_session", "session": chat, "request": command,
            }),
            self.session.runtime.application_session.uid,
        )?;
        if !self.mutator_closed {
            self.mutator.draw(&mut self.session, self.mutator_window);
        }
        ensure!(
            reply["version"] == GENERATION_CONTROL_VERSION,
            "wrong control protocol"
        );
        ensure!(
            reply["status"] != "rejected",
            "{}",
            reply["reason"].as_str().unwrap_or("no refusal reason")
        );
        ensure!(
            reply["status"] == "window_session",
            "wrong control reply: {reply}"
        );
        Ok(serde_json::from_value(reply["reply"].clone())?)
    }

    #[track_caller]
    fn exchange(&mut self, request: serde_json::Value, uid: u32) -> Result<serde_json::Value> {
        self.session.control_exchange(&self.control, &request, uid)
    }

    /// An exchange whose request carries `descriptors` with its first
    /// bytes, as the Mutator sends the files an app call passes.
    #[track_caller]
    fn exchange_with_descriptors(
        &mut self,
        request: serde_json::Value,
        descriptors: &[std::os::fd::BorrowedFd<'_>],
        uid: u32,
    ) -> Result<serde_json::Value> {
        self.session
            .control_exchange_with_descriptors(&self.control, &request, descriptors, uid)
    }

    fn operate(&mut self, chat: &str, operation: WindowOperation) -> Result<WindowSessionReply> {
        self.request(chat, WindowSessionCommand::Operate { request: operation })
    }

    fn inspect(&mut self, chat: &str) -> WindowSessionStatus {
        self.request(chat, WindowSessionCommand::Inspect)
            .expect("the person's Mutator may always inspect a session")
            .state
    }

    fn agent_status(&mut self, chat: &str) -> WindowSessionStatus {
        self.operate(chat, WindowOperation::Status)
            .expect("a live session answers its agent's status")
            .state
    }

    fn window_id(&self, title: &str) -> u64 {
        self.session.window_id(title)
    }

    fn client_rectangle(&self, window: u64) -> Rect {
        self.session.client_rectangle(window)
    }

    fn raise(&mut self, title: &str) {
        self.session.raise(title);
    }

    fn pick(&mut self, chat: &str, window: u64) {
        let title = self
            .session
            .runtime
            .wayland
            .windows
            .iter()
            .find(|record| record.id == window)
            .map(|record| record.shell.title())
            .expect("a live window");
        self.raise(&title);
        let reply = self
            .request(chat, WindowSessionCommand::Pick)
            .expect("Take Over opens its picker");
        assert_eq!(reply.state.phase, "picking");
        let point = middle(self.client_rectangle(window));
        self.session.click(point);
        let status = self.inspect(chat);
        assert_eq!(
            status.phase, "confirmation",
            "the pick did not reach confirmation"
        );
        assert_eq!(
            status.pending.as_ref().map(|info| info.window),
            Some(window)
        );
    }

    /// The person presses a Take Over control in their own Mutator window,
    /// which raises it and takes the keyboard there as any click does; the
    /// Mutator then sends the command the control stands for.
    fn press_in_mutator(&mut self) {
        self.raise("Mutator");
        let point = middle(self.client_rectangle(self.window_id("Mutator")));
        self.session.click(point);
        self.session.roundtrip(&mut self.mutator);
    }

    fn allow(&mut self, chat: &str) -> Result<WindowSessionReply> {
        let window = self
            .inspect(chat)
            .pending
            .as_ref()
            .expect("a window awaits confirmation")
            .window;
        self.press_in_mutator();
        self.request(
            chat,
            WindowSessionCommand::Confirm {
                window,
                label: String::new(),
                tint: 0,
            },
        )
    }

    fn resume(&mut self, chat: &str) -> Result<WindowSessionReply> {
        self.press_in_mutator();
        self.request(chat, WindowSessionCommand::Resume)
    }

    fn type_text(
        &mut self,
        chat: &str,
        window: u64,
        geometry: WindowGeometry,
        text: &str,
    ) -> Result<WindowSessionReply> {
        self.operate(
            chat,
            WindowOperation::TypeText {
                window,
                geometry,
                text: text.to_owned(),
            },
        )
    }

    fn input(
        &mut self,
        chat: &str,
        window: u64,
        geometry: WindowGeometry,
        events: Vec<WindowInput>,
    ) -> Result<WindowSessionReply> {
        self.operate(
            chat,
            WindowOperation::Input {
                window,
                geometry,
                events,
            },
        )
    }
}

fn refused(result: Result<WindowSessionReply>, what: &str) -> String {
    match result {
        Err(error) => format!("{error:#}"),
        Ok(reply)
            if reply.error.is_some()
                && reply
                    .delivery
                    .as_ref()
                    .is_none_or(|delivery| delivery.completed == 0) =>
        {
            reply.error.unwrap()
        }
        Ok(reply) => panic!("{what} was not refused: {:?}", reply.state),
    }
}

fn info(status: &WindowSessionStatus, window: u64) -> WindowInfo {
    status
        .windows
        .iter()
        .find(|info| info.window == window)
        .unwrap_or_else(|| panic!("window {window} is not in the session: {status:?}"))
        .clone()
}

fn windows(status: &WindowSessionStatus) -> Vec<u64> {
    status.windows.iter().map(|info| info.window).collect()
}

fn pressed(probe: &Probe) -> Vec<u32> {
    probe
        .keys()
        .into_iter()
        .filter_map(|(key, pressed)| pressed.then_some(key))
        .collect()
}

#[test]
fn a_locked_controlled_program_receives_its_first_relative_motion() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start();
    let mut game = t.session.connect_as(ProbeIdentity::new("game", 1));
    let game_window = game.create_window(&mut t.session, "Controlled game", (800, 600), None);
    let window = t.window_id("Controlled game");
    t.pick(CHAT, window);
    let grant = t.allow(CHAT).expect("the person grants the game");
    let geometry = info(&grant.state, window).geometry;
    t.input(
        CHAT,
        window,
        geometry,
        vec![
            WindowInput::Motion { x: 100, y: 100 },
            WindowInput::Button {
                button: 0x110,
                pressed: true,
            },
            WindowInput::Button {
                button: 0x110,
                pressed: false,
            },
        ],
    )
    .expect("the private pointer and keyboard reach the game");
    t.session.roundtrip(&mut game);
    game.lock_pointer(&mut t.session, game_window);
    t.session.settle();
    t.session.roundtrip(&mut game);
    assert!(
        game.state.events.contains(&ProbeEvent::PointerLocked),
        "the controlled game never received its lock acknowledgement"
    );
    game.forget_events(&mut t.session);
    let reply = t
        .input(
            CHAT,
            window,
            geometry,
            vec![WindowInput::RelativeMotion { dx: 10, dy: 8 }],
        )
        .expect("the first relative sample is delivered");
    assert_eq!(reply.delivery.as_ref().unwrap().completed, 1);
    t.session.roundtrip(&mut game);
    assert_eq!(
        game.relative_motions(),
        vec![(10.0, 8.0, 10.0, 8.0)],
        "the first private relative event after lock was lost or duplicated"
    );
}

/// Under Take Over, windowless programs in the controlled launch (including pre-grant data devices)
/// read nothing from the person's clipboard and cannot replace it; other launches allowed unfocused
/// clipboard access (e.g. saved commands) still read the person's copy.
#[test]
fn a_controlled_launchs_programs_with_no_window_never_reach_the_persons_clipboard() {
    seeddesk_test_seal::seal_test!();
    check_controlled_data_control(super::clipboard_data_control::Protocol::Ext);
}

#[test]
fn a_controlled_launchs_wlroots_clipboard_programs_never_reach_the_persons_clipboard() {
    seeddesk_test_seal::seal_test!();
    check_controlled_data_control(super::clipboard_data_control::Protocol::Wlr);
}

/// Seeds the person's clipboard from a Notes window and waits for the broker backup.
#[track_caller]
fn seed_persons_clipboard(t: &mut TakeOver, secret: &[u8]) -> Probe {
    let (mut notes, _) =
        t.session
            .open_window_as(ProbeIdentity::new("notepad", 1), "Notes", (500, 400));
    let press = t.session.focus_window(&mut notes, "Notes");
    notes.set_selection(&mut t.session, press, "text/plain", secret);
    t.session
        .wait_for_clipboard_backup(&mut notes, "the desktop to retain the person's copy");
    notes
}

fn check_controlled_data_control(protocol: super::clipboard_data_control::Protocol) {
    use super::clipboard_data_control::DataControl;
    let mut t = TakeOver::start();
    let secret = b"the person's own copy";
    let mut notes = seed_persons_clipboard(&mut t, secret);

    let (mut terminal, _) = t.session.open_window_as(
        ProbeIdentity::new("seedterm", 2),
        "Shared terminal",
        (500, 400),
    );
    t.session.focus_window(&mut terminal, "Shared terminal");
    let mut early = t.session.connect_as(ProbeIdentity::new("seedterm", 2));
    let _early_device = DataControl::bind(&mut t.session, &mut early, protocol);
    assert!(early.state.data_control.selection.is_some());
    let window = t.window_id("Shared terminal");
    t.pick(CHAT, window);
    t.allow(CHAT).expect("the person grants the terminal");

    let early_selections = early.state.data_control.selections;
    let press = t.session.focus_window(&mut notes, "Notes");
    notes.set_selection(&mut t.session, press, "text/plain", secret);
    t.session
        .wait_for_clipboard_backup(&mut notes, "the desktop to retain the person's copy");
    t.session.roundtrip(&mut early);
    assert_eq!(
        early.state.data_control.selections, early_selections,
        "a controlled launch's earlier data-control device heard of a copy"
    );

    assert_eq!(
        DataControl::read(&mut t.session, &mut early, &mut notes, "text/plain").unwrap_or_default(),
        b"",
        "a controlled launch's program read the person's clipboard"
    );
    // The person's own key pauses control; what the agent started keeps
    // running, and still reads nothing of the person's.
    t.raise("Shared terminal");
    t.session.tap(45);
    assert_eq!(t.inspect(CHAT).phase, "paused");
    t.session.roundtrip(&mut early);
    assert_eq!(
        early.state.data_control.selections, early_selections,
        "a paused controlled launch's earlier data-control device heard of a copy"
    );
    assert_eq!(
        DataControl::read(&mut t.session, &mut early, &mut notes, "text/plain").unwrap_or_default(),
        b"",
        "a paused controlled launch's program read the person's clipboard"
    );
    let mut late = t.session.connect_as(ProbeIdentity::new("seedterm", 2));
    let late_device = DataControl::bind(&mut t.session, &mut late, protocol);
    assert!(
        late.state.data_control.selection.is_none(),
        "a controlled launch's program was offered the person's clipboard"
    );
    late_device.copy(&mut t.session, &mut late, "text/plain", b"the agent's copy");
    assert_eq!(late.state.data_control.cancelled, 1);
    assert!(late.state.data_control.requests.is_empty());

    let mut other = t.session.connect_as(ProbeIdentity {
        clipboard_without_focus: true,
        desktop_tools: false,
        ..ProbeIdentity::new("desktop-entry", 3)
    });
    let _other_device = DataControl::bind(&mut t.session, &mut other, protocol);
    assert_eq!(
        DataControl::paste(&mut t.session, &mut other, &mut notes, "text/plain"),
        secret,
        "the person's clipboard changed or became unreadable"
    );
}

/// Private clipboard isolation extends to hosted content (e.g. a tab loaned from another SeedTerm)
/// across tab switches, paused control, and person activity in the donor launch's other windows,
/// restoring person clipboard access only when control stops.
#[test]
fn a_tab_moved_to_a_controlled_window_never_reaches_the_persons_clipboard() {
    use super::clipboard_data_control::{DataControl, Protocol};
    use super::hosted_content::{show, Loan};
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start();
    let secret = b"the person's own copy";
    let mut notes = seed_persons_clipboard(&mut t, secret);

    let (mut giver, _) = t.session.open_window_as(
        ProbeIdentity::new("seedterm", 2),
        "Giving terminal",
        (500, 400),
    );
    let mut program = t.session.connect_as(ProbeIdentity::new("seedterm", 2));
    let _device = DataControl::bind(&mut t.session, &mut program, Protocol::Wlr);
    let (mut shared, window) = t.session.open_window_as(
        ProbeIdentity::new("seedterm", 3),
        "Shared terminal",
        (500, 400),
    );
    let loan = Loan::lend(&mut t.session, &mut giver);
    show(&mut t.session, &mut shared, window, Some(loan.token()));
    let id = t.window_id("Shared terminal");
    t.pick(CHAT, id);
    t.allow(CHAT).expect("the person grants the terminal");
    assert_eq!(
        DataControl::read(&mut t.session, &mut program, &mut notes, "text/plain")
            .unwrap_or_default(),
        b"",
        "the shown tab's program read the person's clipboard"
    );

    show(&mut t.session, &mut shared, window, None);
    t.raise("Giving terminal");
    t.session.click_window_titled("Giving terminal");
    t.session.roundtrip(&mut program);
    assert_eq!(
        DataControl::read(&mut t.session, &mut program, &mut notes, "text/plain")
            .unwrap_or_default(),
        b"",
        "what an agent may have started read the person's clipboard"
    );
    let mut late = t.session.connect_as(ProbeIdentity::new("seedterm", 2));
    let late_device = DataControl::bind(&mut t.session, &mut late, Protocol::Wlr);
    late_device.copy(&mut t.session, &mut late, "text/plain", b"the agent's copy");
    assert_eq!(late.state.data_control.cancelled, 1);

    show(&mut t.session, &mut shared, window, Some(loan.token()));
    t.raise("Shared terminal");
    t.session.click_window(id);
    t.session.tap(45);
    assert_eq!(t.inspect(CHAT).phase, "paused");
    t.session.roundtrip(&mut program);
    assert_eq!(
        DataControl::read(&mut t.session, &mut program, &mut notes, "text/plain")
            .unwrap_or_default(),
        b"",
        "a paused controlled window's tab read the person's clipboard"
    );

    show(&mut t.session, &mut giver, 0, Some(loan.token()));
    t.raise("Giving terminal");
    t.session.click_window_titled("Giving terminal");
    t.session.roundtrip(&mut program);
    assert_eq!(
        DataControl::paste(&mut t.session, &mut program, &mut notes, "text/plain"),
        secret,
        "the tab is back in its own uncontrolled window"
    );
}

/// A controlled launch's private copy is held to its limits by ignoring a
/// copy over them: the launch keeps the copy it had, still offered as the
/// same offer, and only the refused copy's source is cancelled.
#[test]
fn an_oversized_private_copy_keeps_the_launchs_previous_copy() {
    seeddesk_test_seal::seal_test!();
    check_oversized_private_copy(3);
}

/// The same for a program whose data device is older than version 3. There
/// `cancelled` means only that another source replaced the source, so the
/// refused one is told nothing, and the program stays connected.
#[test]
fn an_oversized_legacy_private_copy_keeps_the_previous_copy_without_a_cancellation() {
    seeddesk_test_seal::seal_test!();
    check_oversized_private_copy(2);
}

fn check_oversized_private_copy(version: u32) {
    let mut t = TakeOver::start();
    let mut terminal = t.session.connect_as(ProbeIdentity::new("seedterm", 1));
    terminal.data_device_version(&mut t.session, version);
    terminal.create_window(&mut t.session, "Shared terminal", (500, 400), None);
    let window = t.window_id("Shared terminal");
    t.pick(CHAT, window);
    t.allow(CHAT).expect("the person grants the terminal");
    let geometry = info(&t.agent_status(CHAT), window).geometry;
    t.input(
        CHAT,
        window,
        geometry,
        vec![
            WindowInput::Motion { x: 50, y: 50 },
            WindowInput::Button {
                button: 0x110,
                pressed: true,
            },
            WindowInput::Button {
                button: 0x110,
                pressed: false,
            },
        ],
    )
    .expect("the agent clicks the terminal");
    t.session.roundtrip(&mut terminal);
    let press = terminal
        .last_press()
        .expect("the agent's press reached the terminal");

    let first = b"the agent's first copy";
    terminal.set_selection(&mut t.session, press, "text/plain", first);
    let copy = terminal.latest_data_source();
    let (offer, mime_types) = terminal
        .state
        .data
        .selection
        .clone()
        .expect("the launch's private copy was not offered to it");
    assert_eq!(mime_types, ["text/plain"]);

    // Seventeen names as stated, though they are all one name.
    terminal.set_selection_types(
        &mut t.session,
        press,
        &["text/plain"; 17],
        b"the oversized copy",
    );
    let refused = terminal.latest_data_source();
    t.session.roundtrip(&mut terminal);
    assert_eq!(
        told(&terminal, &refused),
        refusal_events(version),
        "the refused version {version} copy was told the wrong thing"
    );
    assert_keeps_private_copy(&mut t, &mut terminal, &copy, &offer, first);
}

/// Below wl_data_source v3, cancelled means replaced, so refused sources receive no event.
fn refusal_events(version: u32) -> &'static [&'static str] {
    if version >= 3 {
        &["cancelled"]
    } else {
        &[]
    }
}

fn told(
    probe: &Probe,
    source: &::wayland_client::protocol::wl_data_source::WlDataSource,
) -> Vec<&'static str> {
    probe
        .state
        .data
        .events_by_source
        .iter()
        .filter(|(known, _)| known == source)
        .map(|(_, event)| *event)
        .collect()
}

fn assert_keeps_private_copy(
    t: &mut TakeOver,
    program: &mut Probe,
    copy: &::wayland_client::protocol::wl_data_source::WlDataSource,
    offer: &::wayland_client::protocol::wl_data_offer::WlDataOffer,
    payload: &[u8],
) {
    assert!(
        told(program, copy).is_empty(),
        "the launch's previous copy was cancelled or read"
    );
    assert!(
        program
            .state
            .data
            .selection
            .as_ref()
            .is_some_and(|(current, _)| current == offer),
        "the launch's copy was withdrawn or offered again"
    );
    assert_eq!(
        program.paste_as(&mut t.session, "text/plain", |_| {}),
        payload,
        "the launch's private clipboard lost its previous copy"
    );
    assert!(t.session.broker_running());
}

/// Oversized drags are refused while keeping the client connected; below wl_data_device version 3,
/// no cancelled event is sent because pre-v3 cancelled means replacement by another source.
#[test]
fn an_oversized_scoped_drag_is_refused() {
    seeddesk_test_seal::seal_test!();
    check_oversized_scoped_drag(3);
}

#[test]
fn an_oversized_legacy_scoped_drag_is_refused_without_a_cancellation() {
    seeddesk_test_seal::seal_test!();
    check_oversized_scoped_drag(2);
}

fn check_oversized_scoped_drag(version: u32) {
    let mut t = TakeOver::start();
    let mut source = t.session.connect_as(ProbeIdentity::new("seedterm", 1));
    source.data_device_version(&mut t.session, version);
    let window = source.create_window(&mut t.session, "Scoped oversized source", (300, 200), None);
    let id = t.window_id("Scoped oversized source");
    t.pick(CHAT, id);
    t.allow(CHAT).expect("the person grants the source");
    let geometry = info(&t.agent_status(CHAT), id).geometry;
    t.input(
        CHAT,
        id,
        geometry,
        vec![
            WindowInput::Motion { x: 50, y: 50 },
            WindowInput::Button {
                button: 0x110,
                pressed: true,
            },
        ],
    )
    .expect("the agent presses on the source");
    t.session.roundtrip(&mut source);
    let press = source
        .last_press()
        .expect("the agent's press reached the source");
    // Seventeen names as stated, though they are all one name.
    source.start_drag_types(
        &mut t.session,
        window,
        press,
        &["text/uri-list"; 17],
        b"file:///scoped-oversized\n",
        ::wayland_client::protocol::wl_data_device_manager::DndAction::Copy,
    );
    let refused = source.latest_data_source();
    t.input(
        CHAT,
        id,
        geometry,
        vec![WindowInput::Button {
            button: 0x110,
            pressed: false,
        }],
    )
    .expect("the agent lets go");
    // The roundtrip fails on any protocol error or disconnection.
    t.session.roundtrip(&mut source);
    assert_eq!(
        told(&source, &refused),
        refusal_events(version),
        "the refused version {version} drag was told the wrong thing"
    );
    assert!(
        t.session.runtime.wayland.active_drag.is_none(),
        "the refused drag started as an ordinary one"
    );
    assert!(t.session.broker_running());
}

#[test]
fn an_oversized_x_copy_keeps_the_launchs_previous_private_copy() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start_with(
        HeadlessStart::single("Virtual-1", 1600, 1000)
            .x_servers()
            .application(StandIn::seedterm()),
    );
    let (_launch, mut terminal, display) = t.session.open_terminal();
    let terminal_id = t.window_id("SeedTerm");
    t.pick(CHAT, terminal_id);
    t.allow(CHAT).expect("Allow grants the terminal");
    let mut program = t.session.x_connect(display);
    program.create_window(
        &mut t.session,
        "Window control X11 copier",
        (260, 180),
        InputModel::Passive,
    );
    t.allow(CHAT).expect("Allow adds the X window");

    let geometry = info(&t.agent_status(CHAT), terminal_id).geometry;
    t.input(
        CHAT,
        terminal_id,
        geometry,
        vec![
            WindowInput::Motion { x: 50, y: 50 },
            WindowInput::Button {
                button: 0x110,
                pressed: true,
            },
            WindowInput::Button {
                button: 0x110,
                pressed: false,
            },
        ],
    )
    .expect("the agent clicks the terminal");
    t.session.roundtrip(&mut terminal);
    let press = terminal
        .last_press()
        .expect("the agent's press reached the terminal");
    let first = b"the terminal's copy";
    terminal.set_selection(&mut t.session, press, "text/plain", first);
    let copy = terminal.latest_data_source();
    let (offer, _) = terminal
        .state
        .data
        .selection
        .clone()
        .expect("the launch's private copy was not offered to the terminal");

    // Seventeen names, every one a media type the desktop keeps.
    let names = (0..17)
        .map(|n| format!("application/x-seeddesk-probe-{n}"))
        .collect::<Vec<_>>();
    let representations = names
        .iter()
        .map(|name| (name.as_str(), b"the oversized copy".as_slice()))
        .collect::<Vec<_>>();
    program.hold_targets = true;
    program.copy(&mut t.session, &representations);
    t.session.x_wait(
        &mut program,
        "the desktop to ask what the X program copied",
        |_, program| program.pending_targets() > 0,
    );
    // The desktop judges the copy in the step that records the formats the
    // answer names, so once they are recorded the copy has been judged.
    program.release_targets();
    t.session
        .wait_for("the desktop to read what the X program copied", |session| {
            let targets = super::x11_clipboard::xwm_on(session, display)
                .selection_targets(smithay::wayland::selection::SelectionTarget::Clipboard)
                .collect::<Vec<_>>();
            names.iter().all(|name| targets.contains(&name.as_str()))
        });
    t.session.roundtrip(&mut terminal);
    assert_keeps_private_copy(&mut t, &mut terminal, &copy, &offer, first);
}

#[test]
fn the_scripted_control_endpoint_requires_a_harness_session() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start();
    let production = ApplicationSession {
        harness: None,
        ..t.session.runtime.application_session.clone()
    };
    assert!(headless_generation_control_dispatcher(
        &mut t.session.event_loop,
        &production,
        &t.session.runtime.generation_catalog.directory
    )
    .err()
    .is_some_and(|error| error.to_string().contains("requires a harness session")));
}

#[test]
fn the_control_wire_refuses_a_peer_outside_the_desktop_account() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start();
    let request = serde_json::json!({"version": GENERATION_CONTROL_VERSION,
        "command": "window_session", "session": CHAT, "request": {"action": "pick"}});
    let error = t
        .exchange(
            request,
            t.session.runtime.application_session.uid.wrapping_add(1),
        )
        .expect_err("a foreign account entered the window-control dispatcher");
    assert!(
        error.to_string().contains("is not the desktop UID"),
        "{error:#}"
    );
    assert!(t.session.runtime.wayland.window_sessions.is_empty());
}

fn refused_wire_request(change: impl FnOnce(&mut serde_json::Value), reason: &str) {
    let mut t = TakeOver::start();
    let uid = t.session.runtime.application_session.uid;
    let mut request = serde_json::json!({"version": GENERATION_CONTROL_VERSION,
        "command": "window_session", "session": CHAT, "request": {"action": "pick"}});
    change(&mut request);
    let reply = t.exchange(request, uid).unwrap();
    assert_eq!(reply["status"], "rejected", "{reply}");
    assert!(
        reply["reason"].as_str().unwrap().contains(reason),
        "{reply}"
    );
    assert!(
        t.session.runtime.wayland.window_sessions.is_empty(),
        "a rejected request reached the broker's grant state"
    );
}

#[test]
fn the_control_wire_refuses_another_protocol_version() {
    seeddesk_test_seal::seal_test!();
    refused_wire_request(
        |request| request["version"] = serde_json::json!(GENERATION_CONTROL_VERSION + 1),
        "unsupported generation control version",
    );
}

#[test]
fn the_control_wire_refuses_a_malformed_session() {
    seeddesk_test_seal::seal_test!();
    refused_wire_request(
        |request| request["session"] = serde_json::json!("not-a-session"),
        "The window session is invalid",
    );
}

#[test]
fn the_control_wire_refuses_client_supplied_authority() {
    seeddesk_test_seal::seal_test!();
    refused_wire_request(
        |request| {
            request["request"] = serde_json::json!({
                "action": "confirm", "window": 1, "granted": true,
            })
        },
        "invalid generation control request",
    );
}

#[test]
fn a_grant_retires_on_its_clock_and_replayed_confirmation_never_restores_it() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start();
    let mut terminal = t.session.connect_as(ProbeIdentity::new("seedterm", 1));
    terminal.create_window(&mut t.session, "Terminal", (400, 300), None);
    let window = t.window_id("Terminal");
    t.pick(CHAT, window);
    let grant = t.allow(CHAT).expect("Allow grants the window");
    let geometry = info(&grant.state, window).geometry;
    terminal.forget_events(&mut t.session);
    t.input(
        CHAT,
        window,
        geometry,
        vec![WindowInput::Key {
            code: 29,
            pressed: true,
        }],
    )
    .expect("the grant can hold Ctrl");
    t.session.roundtrip(&mut terminal);
    assert_eq!(terminal.keys(), vec![(29, true)]);
    // Lease uses a strict > 30s boundary and is not refreshed between these readings.
    t.session.advance(Duration::from_secs(30));
    assert!(t
        .session
        .runtime
        .wayland
        .window_sessions
        .iter()
        .any(|session| session.id == CHAT));
    t.session.advance(Duration::from_millis(1));
    t.session.roundtrip(&mut terminal);
    assert!(!t
        .session
        .runtime
        .wayland
        .window_sessions
        .iter()
        .any(|session| session.id == CHAT));
    assert_eq!(
        terminal.keys(),
        vec![(29, true), (29, false)],
        "retirement kept a scoped key held"
    );
    refused(
        t.type_text(CHAT, window, geometry, "blocked"),
        "input after lease retirement",
    );
    t.session.roundtrip(&mut terminal);
    assert_eq!(terminal.keys(), vec![(29, true), (29, false)]);
    // The same confirmation sent again finds no session to restore and
    // starts none: only a new pick asks for the window again.
    let replayed = refused(
        t.request(
            CHAT,
            WindowSessionCommand::Confirm {
                window,
                label: String::new(),
                tint: 0,
            },
        ),
        "confirmation replayed after the grant retired",
    );
    assert!(replayed.contains("No window has been shared"), "{replayed}");
    assert!(
        !t.session
            .runtime
            .wayland
            .window_sessions
            .iter()
            .any(|session| session.id == CHAT),
        "a replayed confirmation started a session"
    );
    t.pick(CHAT, window);
    let pending = t.inspect(CHAT);
    assert!(pending.windows.is_empty() && pending.pending.is_some());
    t.allow(CHAT).expect("a new Allow grants the window again");
    terminal.disconnect(&mut t.session);
    let gone = t.inspect(CHAT);
    assert_eq!(gone.phase, "off");
    assert!(gone.windows.is_empty() && gone.pending.is_none());
    assert!(
        !t.session
            .runtime
            .wayland
            .window_sessions
            .iter()
            .any(|session| session.id == CHAT),
        "a disconnected client's grant survived retirement"
    );
}

#[test]
fn a_controlled_window_carries_its_chats_badge_and_reports_a_press_on_it() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start();
    let mut terminal = t.session.connect_as(ProbeIdentity::new("seedterm", 1));
    let _terminal_window = terminal.create_window(&mut t.session, "Terminal", (400, 300), None);
    let terminal_id = t.window_id("Terminal");
    let mutator_id = t.window_id("Mutator");
    t.pick(CHAT, terminal_id);
    t.press_in_mutator();
    let unreadable = refused(
        t.request(
            CHAT,
            WindowSessionCommand::Confirm {
                window: terminal_id,
                label: "Scene\none".to_owned(),
                tint: 3,
            },
        ),
        "a badge on two lines",
    );
    assert!(unreadable.contains("plain text"), "{unreadable}");
    t.press_in_mutator();
    let granted = t
        .request(
            CHAT,
            WindowSessionCommand::Confirm {
                window: terminal_id,
                label: "Scene one".to_owned(),
                tint: 3,
            },
        )
        .expect("Allow grants the terminal with the chat's badge");
    assert_eq!(windows(&granted.state), vec![terminal_id]);
    assert_eq!(
        (granted.state.label.as_str(), granted.state.tint),
        ("Scene one", 3)
    );
    t.request(
        CHAT,
        WindowSessionCommand::Label {
            label: "Scene two".to_owned(),
            tint: 3,
        },
    )
    .expect("a rename reaches the badge");
    let renamed = t.inspect(CHAT);
    assert_eq!((renamed.label.as_str(), renamed.tint), ("Scene two", 3));
    assert_eq!(renamed.badge_presses, 0);

    t.session.runtime.wayland.press_window_badge(terminal_id);
    assert_eq!(t.inspect(CHAT).badge_presses, 1);
    t.session.runtime.wayland.press_window_badge(mutator_id);
    assert_eq!(
        t.inspect(CHAT).badge_presses,
        1,
        "a window no chat controls has no badge to press"
    );
}

/// Where the badge of the controlled window `window` stands: the span of what
/// the title bar draws in the chat's `tint`, less the window's own frame,
/// which wears it too. Nothing without a badge.
fn badge_rectangle(session: &HeadlessSession, window: u64, tint: u8) -> Option<Rect> {
    const FRAME: i32 = 4;
    let rgba = seeddesk_ui::appearance::theme::shell::ShellPalette::ORIGINAL
        .remote_control_tint(tint)
        .premultiplied();
    let outer = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.id == window)
        .expect("a live window")
        .rectangle;
    let bar = SceneRect::from_logical(Rect {
        x: outer.x + FRAME,
        y: outer.y + FRAME,
        width: outer.width - 2 * FRAME,
        height: session.client_rectangle(window).y - outer.y - FRAME,
    });
    let drawn = session
        .runtime
        .wayland
        .desktop_scene
        .iter()
        .filter(|element| {
            element.rgba == rgba
                && element.rectangle.x >= bar.x
                && element.rectangle.y >= bar.y
                && element.rectangle.right() <= bar.right()
                && element.rectangle.bottom() <= bar.bottom()
        })
        .map(|element| element.rectangle)
        .collect::<Vec<_>>();
    let unit = SceneRect::from_logical(Rect {
        x: 1,
        y: 0,
        width: 1,
        height: 1,
    })
    .x;
    let left = drawn.iter().map(|part| part.x).min()? / unit;
    let top = drawn.iter().map(|part| part.y).min()? / unit;
    let right = i32::try_from(drawn.iter().map(|part| part.right()).max()?).unwrap() / unit;
    let bottom = i32::try_from(drawn.iter().map(|part| part.bottom()).max()?).unwrap() / unit;
    Some(Rect {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    })
}

#[test]
fn a_click_on_the_drawn_badge_is_counted_with_the_mutator_open_and_closed() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start_with(
        HeadlessStart::single("Virtual-1", 1600, 1000).application(StandIn::generation("mutator")),
    );
    let mut terminal = t.session.connect_as(ProbeIdentity::new("seedterm", 1));
    terminal.create_window(&mut t.session, "Terminal", (400, 300), None);
    let terminal_id = t.window_id("Terminal");
    let mutator_id = t.window_id("Mutator");
    t.pick(CHAT, terminal_id);
    t.press_in_mutator();
    t.request(
        CHAT,
        WindowSessionCommand::Confirm {
            window: terminal_id,
            label: "Scene".to_owned(),
            tint: 3,
        },
    )
    .expect("Allow grants the terminal with the chat's badge");
    t.raise("Terminal");
    t.session.settle();
    let named = badge_rectangle(&t.session, terminal_id, 3).expect("the bar wears the badge");

    t.request(
        CHAT,
        WindowSessionCommand::Label {
            label: "Scene two, the longer one".to_owned(),
            tint: 5,
        },
    )
    .expect("a rename reaches the broker");
    t.session.settle();
    assert_eq!(
        badge_rectangle(&t.session, terminal_id, 3),
        None,
        "the badge still wears the colour before the rename"
    );
    let renamed = badge_rectangle(&t.session, terminal_id, 5).expect("the bar wears the badge");
    assert!(
        renamed.width > named.width,
        "the badge still says the name before the rename: {named:?}, {renamed:?}"
    );

    assert!(t.session.in_front(terminal_id));
    t.session.click(middle(renamed));
    t.session.settle();
    assert_eq!(t.inspect(CHAT).badge_presses, 1);
    assert!(
        t.session.in_front(mutator_id),
        "the press did not bring the Mutator forward"
    );
    assert!(
        t.session.launches().is_empty(),
        "an open Mutator is not started"
    );

    t.close_mutator();
    let badge = badge_rectangle(&t.session, terminal_id, 5).expect("the badge stays");
    t.session.click(middle(badge));
    t.session.settle();
    assert_eq!(t.inspect(CHAT).badge_presses, 2);
    assert_eq!(
        t.session
            .launches()
            .iter()
            .map(|launch| launch
                .started()
                .map(|launch| launch.application_id.as_str()))
            .collect::<Vec<_>>(),
        [Some("mutator")],
        "a closed Mutator is started: {:?}",
        t.session.launches()
    );
}

#[test]
fn take_over_grants_scopes_pauses_and_releases_exactly_the_confirmed_windows() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start();
    let mut terminal = t.session.connect_as(ProbeIdentity::new("seedterm", 1));
    let terminal_window = terminal.create_window(&mut t.session, "Terminal", (400, 300), None);
    let terminal_id = t.window_id("Terminal");
    let mutator_id = t.window_id("Mutator");

    refused(
        t.operate(CHAT, WindowOperation::Status),
        "status before Take Over",
    );
    let reply = t.request(CHAT, WindowSessionCommand::Pick).unwrap();
    assert_eq!(reply.state.phase, "picking");
    assert_eq!(
        t.session.standing_picker_purpose(),
        "window_control",
        "Take Over's picker was not asked for as one"
    );
    t.session.tap(keys::ESCAPE);
    let cancelled = t.inspect(CHAT);
    assert_eq!(
        (cancelled.phase.as_str(), cancelled.pending.as_ref()),
        ("off", None)
    );
    refused(
        t.operate(
            CHAT,
            WindowOperation::Snapshot {
                window: terminal_id,
            },
        ),
        "a snapshot after a cancelled pick",
    );

    t.pick(CHAT, terminal_id);
    let seen = t.agent_status(CHAT);
    assert_eq!(seen.phase, "confirmation");
    assert!(
        seen.windows.is_empty() && seen.pending.is_none(),
        "the agent saw a selected window: {seen:?}"
    );
    refused(
        t.operate(
            CHAT,
            WindowOperation::Snapshot {
                window: terminal_id,
            },
        ),
        "a snapshot before confirmation",
    );

    let other = refused(
        t.request(
            CHAT,
            WindowSessionCommand::Confirm {
                window: mutator_id,
                label: String::new(),
                tint: 0,
            },
        ),
        "a confirmation of another window",
    );
    assert!(
        other.contains("awaiting confirmation has changed"),
        "{other}"
    );
    assert_eq!(
        t.inspect(CHAT).pending.as_ref().map(|info| info.window),
        Some(terminal_id)
    );
    let granted = t.allow(CHAT).expect("Allow grants the terminal");
    assert_eq!(granted.state.phase, "active");
    assert_eq!(windows(&granted.state), vec![terminal_id]);
    assert!(
        granted.state.windows[0].input_ready,
        "the terminal has no usable input"
    );

    let geometry = info(&t.agent_status(CHAT), terminal_id).geometry;
    refused(
        t.operate(CHAT, WindowOperation::Snapshot { window: mutator_id }),
        "a snapshot of the Mutator",
    );
    terminal.forget_events(&mut t.session);
    let stale = WindowGeometry {
        width: geometry.width + 1,
        ..geometry
    };
    refused(
        t.type_text(CHAT, terminal_id, stale, "wrong"),
        "stale geometry",
    );
    t.session.roundtrip(&mut terminal);
    assert!(
        pressed(&terminal).is_empty(),
        "refused input reached the terminal"
    );
    t.type_text(CHAT, terminal_id, geometry, "ok")
        .expect("scoped text reaches the terminal");
    t.session.roundtrip(&mut terminal);
    assert_eq!(
        pressed(&terminal),
        vec![24, 37],
        "the terminal was not typed 'ok'"
    );

    t.pick(OTHER_CHAT, terminal_id);
    let taken = refused(t.allow(OTHER_CHAT), "a second chat's Allow");
    assert!(taken.contains("Another chat already controls"), "{taken}");
    t.request(
        OTHER_CHAT,
        WindowSessionCommand::Dismiss {
            window: terminal_id,
        },
    )
    .expect("the person dismisses the second pick");
    refused(
        t.operate(
            OTHER_CHAT,
            WindowOperation::Snapshot {
                window: terminal_id,
            },
        ),
        "the second chat's snapshot",
    );
    let kept = t.agent_status(CHAT);
    assert_eq!(
        (kept.phase.as_str(), windows(&kept)),
        ("active", vec![terminal_id])
    );

    // Minimizing the terminal with its own title bar is the desktop's, not
    // the program's: the grant stays active and the hidden terminal still
    // takes the agent's typing.
    minimize(&mut t, "Terminal");
    let hidden = t.agent_status(CHAT);
    assert_eq!(hidden.phase, "active", "minimizing paused control");
    assert!(
        info(&hidden, terminal_id).hidden,
        "the terminal is not reported hidden"
    );
    let geometry = info(&hidden, terminal_id).geometry;
    terminal.forget_events(&mut t.session);
    t.type_text(CHAT, terminal_id, geometry, "ls")
        .expect("the hidden terminal takes typing");
    t.session.roundtrip(&mut terminal);
    assert_eq!(pressed(&terminal), vec![38, 31]);

    let mut source = t.session.connect_as(ProbeIdentity::new("seedterm", 1));
    let source_window = source.create_window(&mut t.session, "Activation source", (360, 240), None);
    let source_id = t.window_id("Activation source");
    let asked = t.inspect(CHAT);
    assert_eq!(
        asked.phase, "confirmation",
        "an uncertain new window was not held back"
    );
    assert_eq!(
        asked.pending.as_ref().map(|info| info.window),
        Some(source_id)
    );
    assert!(
        !windows(&asked).contains(&source_id),
        "an uncertain new window inherited access"
    );
    t.allow(CHAT).expect("Allow adds the new window");
    let shared = t.agent_status(CHAT);
    assert_eq!(windows(&shared), vec![terminal_id, source_id]);
    assert!(info(&shared, source_id).input_ready);

    // A key the agent types there is a real input serial the program can
    // ask an activation token with, and the window it opens with that token
    // joins the family without asking again.
    let source_geometry = info(&shared, source_id).geometry;
    source.forget_events(&mut t.session);
    t.input(
        CHAT,
        source_id,
        source_geometry,
        vec![
            WindowInput::Key {
                code: 20,
                pressed: true,
            },
            WindowInput::Key {
                code: 20,
                pressed: false,
            },
        ],
    )
    .expect("scoped keys reach the source");
    t.session.roundtrip(&mut source);
    let (key, _, serial) = source
        .state
        .events
        .iter()
        .find_map(|event| match event {
            ProbeEvent::Key {
                key,
                pressed: true,
                serial,
            } => Some((*key, true, *serial)),
            _ => None,
        })
        .expect("the source was sent the agent's key");
    assert_eq!(key, 20);
    let token = source.activation_token(&mut t.session, source_window, serial);
    let mut child = t.session.connect_as(ProbeIdentity::new("seedterm", 1));
    let child_window =
        child.create_unmapped_window(&mut t.session, "Activation child", (300, 200), None);
    child.activate(&mut t.session, child_window, &token);
    child.draw(&mut t.session, child_window);
    let child_id = t.window_id("Activation child");
    let inherited = t.agent_status(CHAT);
    assert_eq!(
        inherited.phase, "active",
        "a verified activation child required another grant"
    );
    assert_eq!(windows(&inherited), vec![terminal_id, source_id, child_id]);

    let dialog_window = source.create_window(
        &mut t.session,
        "Activation probe parent-owned dialog",
        (240, 160),
        Some(source_window),
    );
    let dialog_id = t.window_id("Activation probe parent-owned dialog");
    let family = t.agent_status(CHAT);
    assert_eq!(family.phase, "active");
    assert_eq!(
        windows(&family),
        vec![terminal_id, source_id, child_id, dialog_id]
    );
    assert!(
        family.windows.iter().all(|info| info.input_ready),
        "{family:?}"
    );
    let dialog_geometry = info(&family, dialog_id).geometry;
    source.forget_events(&mut t.session);
    t.input(
        CHAT,
        dialog_id,
        dialog_geometry,
        vec![
            WindowInput::Key {
                code: 45,
                pressed: true,
            },
            WindowInput::Key {
                code: 45,
                pressed: false,
            },
        ],
    )
    .expect("scoped keys reach the dialog");
    t.session.roundtrip(&mut source);
    assert!(
        source.state.events.contains(&ProbeEvent::KeyboardEnter {
            window: dialog_window
        }),
        "the dialog never had the family's keyboard"
    );
    assert_eq!(pressed(&source), vec![45]);

    // The person's own key in a controlled window pauses the agent's input,
    // and a paused session observes nothing until the person resumes it.
    // The agent keeps its window numbers, because its app calls go on.
    t.raise("Activation source");
    t.session.tap(45);
    let paused = t.inspect(CHAT);
    assert_eq!(
        (paused.phase.as_str(), paused.input_paused),
        ("paused", true),
        "a physical key did not pause the agent's input"
    );
    let snapshot = refused(
        t.operate(
            CHAT,
            WindowOperation::Snapshot {
                window: terminal_id,
            },
        ),
        "a snapshot while paused",
    );
    assert!(
        snapshot.contains("The person is using this window"),
        "{snapshot}"
    );
    let told_agent = t.agent_status(CHAT);
    assert!(told_agent.input_paused);
    assert!(
        !told_agent.windows.is_empty() && told_agent.windows.iter().all(|info| !info.input_ready),
        "the agent lost its windows or kept input while the person used one"
    );
    t.resume(CHAT).expect("Resume returns control");
    let resumed = t.agent_status(CHAT);
    assert_eq!(resumed.phase, "active");
    assert!(resumed.windows.iter().all(|info| info.input_ready));

    t.raise("Terminal");
    let point = middle(t.client_rectangle(terminal_id));
    t.session.click(point);
    assert_eq!(
        t.inspect(CHAT).phase,
        "paused",
        "a physical press did not pause control"
    );
    t.resume(CHAT).expect("Resume returns control");

    // Locking suspends control even with the person's focus outside the
    // family, and a modifier the agent was holding does not survive it.
    source.forget_events(&mut t.session);
    let dialog_geometry = info(&t.agent_status(CHAT), dialog_id).geometry;
    t.input(
        CHAT,
        dialog_id,
        dialog_geometry,
        vec![WindowInput::Key {
            code: 29,
            pressed: true,
        }],
    )
    .expect("the agent holds its own Ctrl");
    assert_eq!(t.agent_status(CHAT).held_keys, vec![29]);
    t.raise("Mutator");
    t.session.chord(&[keys::LEFT_META], keys::L);
    assert_eq!(
        t.session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive,
        "Super+L did not lock"
    );
    assert_eq!(
        t.inspect(CHAT).phase,
        "paused",
        "locking did not pause control"
    );
    refused(
        t.operate(CHAT, WindowOperation::Snapshot { window: dialog_id }),
        "a snapshot while locked",
    );
    let locked = refused(
        t.request(OTHER_CHAT, WindowSessionCommand::Pick),
        "a pick behind the lock",
    );
    assert!(locked.contains("Unlock"), "{locked}");
    t.session.type_text(HEADLESS_PASSPHRASE);
    t.session.tap(keys::ENTER);
    t.session
        .wait_for("the lock screen to accept its passphrase", |session| {
            session.runtime.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive
        });
    t.resume(CHAT).expect("Resume after unlocking");
    let unlocked = t.agent_status(CHAT);
    assert!(
        unlocked.held_keys.is_empty(),
        "the lock kept the agent's Ctrl held"
    );
    let dialog_geometry = info(&unlocked, dialog_id).geometry;
    t.type_text(CHAT, dialog_id, dialog_geometry, "x")
        .expect("typing works again after the lock");
    t.session.roundtrip(&mut source);
    assert_eq!(
        source.keys(),
        vec![(29, true), (29, false), (45, true), (45, false)],
        "a held Ctrl survived the lock"
    );

    source.close_window(&mut t.session, dialog_window);
    source.close_window(&mut t.session, source_window);
    child.disconnect(&mut t.session);
    source.disconnect(&mut t.session);
    assert_eq!(windows(&t.agent_status(CHAT)), vec![terminal_id]);

    let mut drag_source = t.session.connect_as(ProbeIdentity::new("seedterm", 1));
    let drag_window = drag_source.create_window(
        &mut t.session,
        "SeedDesk drag source probe",
        (300, 200),
        None,
    );
    assert_eq!(t.inspect(CHAT).phase, "confirmation");
    t.allow(CHAT).expect("Allow adds the drag source");
    let mut drop_target = t.session.connect_as(ProbeIdentity::new("seedterm", 1));
    drop_target.create_window(
        &mut t.session,
        "SeedDesk drop target probe",
        (300, 200),
        None,
    );
    assert_eq!(t.inspect(CHAT).phase, "confirmation");
    t.allow(CHAT).expect("Allow adds the drop target");
    let family = t.agent_status(CHAT);
    assert_eq!(family.windows.len(), 3);
    assert!(family.windows.iter().all(|info| info.input_ready));
    let drag_id = t.window_id("SeedDesk drag source probe");
    let drop_id = t.window_id("SeedDesk drop target probe");
    let drag_geometry = info(&family, drag_id).geometry;
    let drop_geometry = info(&family, drop_id).geometry;
    t.input(
        CHAT,
        drag_id,
        drag_geometry,
        vec![
            WindowInput::Motion { x: 50, y: 50 },
            WindowInput::Button {
                button: 0x110,
                pressed: true,
            },
        ],
    )
    .expect("the agent presses in the drag source");
    t.session.roundtrip(&mut drag_source);
    let press = drag_source
        .last_press()
        .expect("the drag source saw the agent's press");
    let payload = b"file:///tmp/seeddesk-dnd%20payload.txt\n";
    drag_source.start_drag(&mut t.session, drag_window, press, payload);
    t.input(
        CHAT,
        drop_id,
        drop_geometry,
        vec![WindowInput::Motion { x: 50, y: 50 }],
    )
    .expect("the agent carries the drag over the target");
    t.session.roundtrip(&mut drop_target);
    assert!(
        drop_target.state.data.drag_entered.is_some(),
        "the family target was never entered by the scoped drag"
    );
    let enter_serial = drop_target
        .state
        .events
        .iter()
        .rev()
        .find_map(|event| match event {
            ProbeEvent::PointerEnter { serial, .. } => Some(*serial),
            _ => None,
        })
        .unwrap_or(0);
    drop_target.accept_drag(&mut t.session, enter_serial);
    t.input(
        CHAT,
        drop_id,
        drop_geometry,
        vec![WindowInput::Button {
            button: 0x110,
            pressed: false,
        }],
    )
    .expect("the agent drops on the target");
    t.session.roundtrip(&mut drop_target);
    t.session.roundtrip(&mut drag_source);
    assert!(
        drop_target.state.data.dropped,
        "nothing was dropped on the target"
    );
    let received = drop_target.receive_drop(&mut t.session, &mut drag_source);
    assert_eq!(
        received, payload,
        "the drop did not carry the exact URI list"
    );
    t.session.roundtrip(&mut drag_source);
    assert!(
        drag_source.state.data.source_dropped,
        "the source never heard its drop was performed"
    );
    drag_source.disconnect(&mut t.session);
    drop_target.disconnect(&mut t.session);
    assert_eq!(windows(&t.agent_status(CHAT)), vec![terminal_id]);

    // Release ends the grant even with a key held, and nothing the agent
    // sends afterwards reaches the program.
    let geometry = info(&t.agent_status(CHAT), terminal_id).geometry;
    t.input(
        CHAT,
        terminal_id,
        geometry,
        vec![WindowInput::Key {
            code: 29,
            pressed: true,
        }],
    )
    .expect("the agent holds Ctrl");
    let released = t.operate(CHAT, WindowOperation::Release).expect("release");
    assert_eq!(
        released.state.phase, "off",
        "release retained window authority"
    );
    terminal.forget_events(&mut t.session);
    refused(
        t.type_text(CHAT, terminal_id, geometry, "blocked"),
        "typing after release",
    );
    t.session.roundtrip(&mut terminal);
    assert!(
        pressed(&terminal).is_empty(),
        "a revoked operation reached the terminal"
    );

    terminal.close_window(&mut t.session, terminal_window);
    terminal.disconnect(&mut t.session);
    assert!(
        !t.session
            .runtime
            .wayland
            .windows
            .iter()
            .any(|record| record.id == terminal_id && record.shell.alive()),
        "the terminal's window outlived its program"
    );
}

fn minimize(t: &mut TakeOver, title: &str) {
    t.raise(title);
    let inventory = t.session.inventory();
    let window = t.window_id(title);
    let rectangle = t
        .session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.id == window)
        .map(|record| record.rectangle)
        .expect("a live window");
    let unit = crate::desktop_protocol::SCENE_UNITS_PER_PIXEL;
    let button = inventory
        .one("the Minimize button", |node| {
            node.role == "button"
                && node.label == "Minimize"
                && node.region.spans.first().is_some_and(|span| {
                    let (x, y) = (span.rectangle.x / unit, span.rectangle.y / unit);
                    (rectangle.x..rectangle.x + rectangle.width).contains(&x)
                        && (rectangle.y..rectangle.y + rectangle.height).contains(&y)
                })
        })
        .1
        .clone();
    t.session.click(centre(&button));
}

/// For X11 programs on a controlled launch's X server, top-level windows and unparented popups are
/// hidden from the agent until confirmed (and unparented popups re-prompt each time they are shown
/// again), whereas owned dialogs auto-join.
#[test]
fn a_controlled_launchs_x_programs_ask_to_join_and_take_the_agents_keys() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start_with(
        HeadlessStart::single("Virtual-1", 1600, 1000)
            .x_servers()
            .application(StandIn::seedterm()),
    );
    let (_launch, _terminal, display) = t.session.open_terminal();
    let terminal_id = t.window_id("SeedTerm");
    t.pick(CHAT, terminal_id);
    t.allow(CHAT).expect("Allow grants the terminal");

    let mut program = t.session.x_connect(display);
    let main = program.create_window(
        &mut t.session,
        "Window control X11 probe",
        (260, 180),
        InputModel::Passive,
    );
    let main_id = t.window_id("Window control X11 probe");
    let asked = t.inspect(CHAT);
    assert_eq!(
        asked.phase, "confirmation",
        "an X window of the controlled launch was not held back"
    );
    assert_eq!(
        asked.pending.as_ref().map(|info| info.window),
        Some(main_id)
    );
    assert!(
        !windows(&asked).contains(&main_id),
        "an X window of the controlled launch inherited access unasked"
    );
    t.allow(CHAT).expect("Allow adds the X window");
    let shared = t.agent_status(CHAT);
    assert_eq!(windows(&shared), vec![terminal_id, main_id]);
    assert!(
        shared.windows.iter().all(|info| info.input_ready),
        "{shared:?}"
    );

    let geometry = info(&shared, main_id).geometry;
    let mark = program.mark();
    t.input(
        CHAT,
        main_id,
        geometry,
        vec![
            WindowInput::Key {
                code: 45,
                pressed: true,
            },
            WindowInput::Key {
                code: 45,
                pressed: false,
            },
        ],
    )
    .expect("scoped keys reach the X window");
    // X keycodes are the evdev codes plus eight.
    let x_key = 45 + 8;
    t.session.x_wait(&mut program, "the agent's key to reach the X window", |_, program| {
        program.since(mark).iter().any(|event| {
            matches!(event, XEvent::KeyRelease { window, keycode, .. } if *window == main && *keycode == x_key)
        })
    });
    let keys = program
        .since(mark)
        .iter()
        .filter_map(|event| match event {
            XEvent::KeyPress {
                window, keycode, ..
            } if *window == main => Some(("press", *keycode)),
            XEvent::KeyRelease {
                window, keycode, ..
            } if *window == main => Some(("release", *keycode)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(keys, [("press", x_key), ("release", x_key)]);

    let dialog =
        program.create_dialog(&mut t.session, "Window control X11 child", (260, 180), main);
    let dialog_id = t.window_id("Window control X11 child");
    let family = t.agent_status(CHAT);
    assert_eq!(
        family.phase, "active",
        "a dialog of a granted X window was held back"
    );
    assert_eq!(windows(&family), vec![terminal_id, main_id, dialog_id]);

    let popup_rectangle = Rect {
        x: 140,
        y: 120,
        width: 260,
        height: 180,
    };
    let popup = program.create_placed_window(&mut t.session, (140, 120), (260, 180));
    program.map(&mut t.session, popup);
    wait_for_x_popup(&mut t.session, display, popup);
    let held = t.inspect(CHAT);
    assert_eq!(
        held.phase, "confirmation",
        "an unparented popup was not held back"
    );
    assert!(
        seen_popups_now(&t.session, main_id).is_empty(),
        "an unparented popup joined what the agent sees before the person allowed it"
    );
    t.allow(CHAT).expect("Allow adds the popup");
    assert_eq!(t.inspect(CHAT).phase, "active");
    assert_eq!(
        seen_popups_now(&t.session, main_id),
        vec![popup_rectangle],
        "the allowed popup did not join what the agent sees of its X window"
    );

    let mark = program.mark();
    program.unmap(&mut t.session, popup);
    t.session.x_wait(
        &mut program,
        "the popup to be hidden",
        |session, program| {
            session.settle();
            program
                .since(mark)
                .contains(&XEvent::Reparent { window: popup })
                && seen_popups_now(session, main_id).is_empty()
        },
    );
    program.map(&mut t.session, popup);
    wait_for_x_popup(&mut t.session, display, popup);
    let again = t.inspect(CHAT);
    assert_eq!(
        again.phase, "confirmation",
        "a popup shown again was not asked for again"
    );
    let pending = again.pending.expect("the popup awaits the person").window;
    t.request(CHAT, WindowSessionCommand::Dismiss { window: pending })
        .expect("the person dismisses the popup");
    let dismissed = t.agent_status(CHAT);
    assert_eq!(dismissed.phase, "active");
    assert_eq!(windows(&dismissed), vec![terminal_id, main_id, dialog_id]);
    assert!(
        seen_popups_now(&t.session, main_id).is_empty(),
        "a dismissed popup joined what the agent sees"
    );

    program.destroy(&mut t.session, popup);
    program.destroy(&mut t.session, dialog);
    program.destroy(&mut t.session, main);
    t.session
        .wait_for("the X program's windows to leave the family", |session| {
            !session.runtime.wayland.windows.iter().any(|record| {
                (record.id == main_id || record.id == dialog_id) && record.shell.alive()
            })
        });
    assert_eq!(windows(&t.agent_status(CHAT)), vec![terminal_id]);
}

/// X MapNotify precedes Wayland surface association; wait for both before asserting grant policy.
fn wait_for_x_popup(session: &mut HeadlessSession, display: u32, window: u32) {
    session.wait_for(
        "the mapped X popup to acquire its Wayland surface",
        |session| {
            session
                .runtime
                .wayland
                .xwayland
                .iter()
                .filter(|instance| instance.display_number == display)
                .flat_map(|instance| &instance.override_redirect)
                .any(|popup| {
                    popup.window_id() == window
                        && popup.alive()
                        && popup.is_mapped()
                        && popup.wl_surface().is_some()
                })
        },
    );
}

fn seen_popups_now(session: &HeadlessSession, window: u64) -> Vec<Rect> {
    session
        .runtime
        .wayland
        .controlled_window_snapshot(window)
        .map(|snapshot| {
            snapshot
                .popups
                .into_iter()
                .map(|popup| popup.rectangle)
                .collect()
        })
        .unwrap_or_default()
}

macro_rules! scoped_drag_case {
    ($name:ident, $sv:literal, $tv:literal, $source:ident, $target:ident, $accept:literal, $mixed:literal, $success:literal) => {
        #[test]
        fn $name() {
            seeddesk_test_seal::seal_test!();
            use ::wayland_client::protocol::wl_data_device_manager::DndAction;
            check_scoped_drag(
                $sv,
                $tv,
                DndAction::$source,
                DndAction::$target,
                $accept,
                $mixed,
                $success,
            );
        }
    };
}
scoped_drag_case!(scoped_drag_v1_to_v1, 1, 1, Copy, Copy, true, false, true);
scoped_drag_case!(scoped_drag_v1_to_v2, 1, 2, Copy, Copy, true, false, true);
scoped_drag_case!(scoped_drag_v1_to_v3, 1, 3, Copy, Copy, true, false, true);
scoped_drag_case!(scoped_drag_v2_to_v1, 2, 1, Copy, Copy, true, false, true);
scoped_drag_case!(scoped_drag_v2_to_v2, 2, 2, Copy, Copy, true, false, true);
scoped_drag_case!(scoped_drag_v2_to_v3, 2, 3, Copy, Copy, true, false, true);
scoped_drag_case!(scoped_drag_v3_to_v1, 3, 1, Copy, Copy, true, false, true);
scoped_drag_case!(scoped_drag_v3_to_v2, 3, 2, Copy, Copy, true, false, true);
scoped_drag_case!(scoped_drag_v3_to_v3, 3, 3, Copy, Copy, true, false, true);
scoped_drag_case!(
    scoped_drag_v3_none_source,
    3,
    3,
    None,
    Copy,
    true,
    false,
    false
);
scoped_drag_case!(
    scoped_drag_v3_move_refused,
    3,
    3,
    Move,
    Copy,
    true,
    false,
    false
);
scoped_drag_case!(
    scoped_drag_v3_move_accepted,
    3,
    3,
    Move,
    Move,
    true,
    false,
    true
);
scoped_drag_case!(
    scoped_drag_v3_mime_refused,
    3,
    3,
    Copy,
    Copy,
    false,
    false,
    false
);
scoped_drag_case!(
    scoped_drag_v3_mixed_legacy,
    3,
    1,
    Copy,
    Copy,
    true,
    true,
    true
);
scoped_drag_case!(
    scoped_drag_v3_mixed_modern_none,
    3,
    3,
    None,
    Copy,
    true,
    true,
    false
);

fn check_scoped_drag(
    sv: u32,
    tv: u32,
    actions: ::wayland_client::protocol::wl_data_device_manager::DndAction,
    chosen: ::wayland_client::protocol::wl_data_device_manager::DndAction,
    accept: bool,
    mixed: bool,
    success: bool,
) {
    use ::wayland_client::Proxy;
    let mut t = TakeOver::start();
    let mut source = t.session.connect_as(ProbeIdentity::new("seedterm", 1));
    source.data_device_version(&mut t.session, sv);
    let sw = source.create_window(&mut t.session, "Scoped version source", (300, 200), None);
    let sid = t.window_id("Scoped version source");
    t.pick(CHAT, sid);
    t.allow(CHAT).unwrap();
    let mut target = t.session.connect_as(ProbeIdentity::new("seedterm", 1));
    target.data_device_version(&mut t.session, tv);
    let _extra = mixed.then(|| target.extra_data_device(if tv == 1 { 3 } else { 1 }));
    target.create_window(&mut t.session, "Scoped version target", (300, 200), None);
    t.allow(CHAT).unwrap();
    let tid = t.window_id("Scoped version target");
    let family = t.agent_status(CHAT);
    let sg = info(&family, sid).geometry;
    let tg = info(&family, tid).geometry;
    t.input(
        CHAT,
        sid,
        sg,
        vec![
            WindowInput::Motion { x: 50, y: 50 },
            WindowInput::Button {
                button: 0x110,
                pressed: true,
            },
        ],
    )
    .unwrap();
    t.session.roundtrip(&mut source);
    let press = source.last_press().unwrap();
    source.start_drag_actions(
        &mut t.session,
        sw,
        press,
        b"file:///scoped-matrix\n",
        actions,
    );
    t.input(CHAT, tid, tg, vec![WindowInput::Motion { x: 50, y: 50 }])
        .unwrap();
    t.session.roundtrip(&mut target);
    let unused = if mixed {
        let offers = target.drag_offers();
        let legacy = offers.iter().find(|o| o.version() == tv).unwrap().clone();
        let unused = offers.iter().find(|o| o.version() != tv).unwrap().clone();
        target.state.data.drag_offer = Some((legacy, vec!["text/uri-list".into()]));
        Some(unused)
    } else {
        None
    };
    let offer = target.state.data.drag_offer.as_ref().unwrap().0.clone();
    if offer.version() >= 3 {
        offer.set_actions(chosen, chosen);
    }
    offer.accept(0, accept.then(|| "text/uri-list".into()));
    t.session.roundtrip(&mut target);
    t.input(
        CHAT,
        tid,
        tg,
        vec![WindowInput::Button {
            button: 0x110,
            pressed: false,
        }],
    )
    .unwrap();
    t.session.roundtrip(&mut target);
    t.session.roundtrip(&mut source);
    assert_eq!(
        target.state.data.dropped, success,
        "source v{sv}, target v{tv}"
    );
    if let Some(unused) = unused {
        let before = (
            source.state.data.source_cancelled,
            source.state.data.source_finished,
        );
        unused.destroy();
        t.session.roundtrip(&mut target);
        t.session.roundtrip(&mut source);
        assert_eq!(
            (
                source.state.data.source_cancelled,
                source.state.data.source_finished
            ),
            before
        );
    }
    if success {
        assert_eq!(
            target.receive_drop(&mut t.session, &mut source),
            b"file:///scoped-matrix\n"
        );
        t.session.roundtrip(&mut source);
        assert!(!source.state.data.source_cancelled);
        assert_eq!(source.state.data.source_finished, sv >= 3);
    } else {
        assert!(source.state.data.source_cancelled);
        offer.destroy();
        t.session.roundtrip(&mut target);
    }
}

fn begin_held_snapshot(
    t: &mut TakeOver,
    window: u64,
) -> std::sync::mpsc::Receiver<GenerationControlResponse> {
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    t.session.runtime.dispatch_window_session_request(
        CHAT,
        WindowSessionCommand::Operate {
            request: WindowOperation::Snapshot { window },
        },
        sender,
    );
    assert!(matches!(
        receiver.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    receiver
}
#[test]
fn snapshot_encoding_keeps_status_serviceable_and_refuses_busy_requests_before_readback() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start();
    t.session.enable_virtual_capture();
    let mut client = t.session.connect();
    client.create_window(&mut t.session, "Snapshot target", (320, 240), None);
    let window = t.window_id("Snapshot target");
    t.pick(CHAT, window);
    t.allow(CHAT).unwrap();
    let geometry = t.agent_status(CHAT).windows[0].geometry;
    t.session.runtime.capture_encoder.manual = true;
    let pending = begin_held_snapshot(&mut t, window);
    assert_eq!(t.agent_status(CHAT).phase, "active");
    let delivered = t
        .operate(
            CHAT,
            WindowOperation::Input {
                window,
                geometry,
                events: vec![WindowInput::Motion { x: 40, y: 40 }],
            },
        )
        .unwrap();
    assert!(delivered.delivery.unwrap().complete);
    let readbacks = t.session.harness().capture.readbacks();
    let refused = t
        .operate(CHAT, WindowOperation::Snapshot { window })
        .unwrap_err();
    assert!(refused.to_string().contains("still being prepared"));
    assert_eq!(
        t.session.harness().capture.readbacks(),
        readbacks,
        "busy admission must precede pixel allocation/readback"
    );
    t.session.runtime.capture_encoder.complete_manually(None);
    t.session.settle();
    let GenerationControlResponse::WindowSession { reply, .. } = pending.try_recv().unwrap() else {
        panic!("a valid snapshot was refused")
    };
    assert_eq!(reply.captured, Some(window));
    assert_eq!(reply.state.windows[0].geometry, geometry);
    assert!(reply
        .image_png_base64
        .as_ref()
        .is_some_and(|bytes| !bytes.is_empty()));
    assert!(reply.timing.unwrap().succeeded);
    // A disconnected transport cannot keep the encoder admission occupied.
    let disconnected = begin_held_snapshot(&mut t, window);
    drop(disconnected);
    t.session.runtime.capture_encoder.complete_manually(None);
    t.session.settle();
    assert!(!t.session.runtime.capture_encoder.occupied());
}
#[test]
fn snapshots_never_release_pixels_after_release() {
    seeddesk_test_seal::seal_test!();
    check_snapshot_revocation(0);
}

#[test]
fn snapshots_never_release_pixels_after_physical_pause() {
    seeddesk_test_seal::seal_test!();
    check_snapshot_revocation(1);
}

#[test]
fn snapshots_never_release_pixels_after_lock() {
    seeddesk_test_seal::seal_test!();
    check_snapshot_revocation(2);
}

#[test]
fn snapshots_never_release_pixels_after_closure() {
    seeddesk_test_seal::seal_test!();
    check_snapshot_revocation(3);
}

#[test]
fn snapshots_never_release_pixels_after_resize() {
    seeddesk_test_seal::seal_test!();
    check_snapshot_revocation(4);
}

#[test]
fn snapshots_never_release_pixels_after_expiry() {
    seeddesk_test_seal::seal_test!();
    check_snapshot_revocation(5);
}

#[test]
fn snapshots_never_release_pixels_after_revocation_and_a_new_grant() {
    seeddesk_test_seal::seal_test!();
    check_snapshot_revocation(6);
}

// Sealed scenarios share one process-wide clock; use separate sessions instead of deleting the
// clock dir.
fn check_snapshot_revocation(revoke: usize) {
    let mut t = TakeOver::start();
    t.session.enable_virtual_capture();
    let mut client = t.session.connect();
    let handle = client.create_window(&mut t.session, "Snapshot target", (320, 240), None);
    let window = t.window_id("Snapshot target");
    t.pick(CHAT, window);
    t.allow(CHAT).unwrap();
    t.session.runtime.capture_encoder.manual = true;
    let pending = begin_held_snapshot(&mut t, window);
    match revoke {
        0 => {
            t.operate(CHAT, WindowOperation::Release).unwrap();
        }
        1 => {
            t.raise("Snapshot target");
            let region = t.client_rectangle(window);
            t.session.click(middle(region));
            assert_eq!(t.inspect(CHAT).phase, "paused");
        }
        2 => {
            t.session.chord(&[keys::LEFT_META], keys::L);
        }
        3 => client.close_window(&mut t.session, handle),
        4 => client.maximize(&mut t.session, handle),
        5 => t.session.advance(Duration::from_secs(31)),
        6 => {
            t.operate(CHAT, WindowOperation::Release).unwrap();
            t.pick(CHAT, window);
            t.allow(CHAT).unwrap();
            assert_eq!(t.agent_status(CHAT).phase, "active");
        }
        _ => unreachable!(),
    }
    t.session.runtime.capture_encoder.complete_manually(None);
    t.session.settle();
    assert!(
        matches!(
            pending.try_recv().unwrap(),
            GenerationControlResponse::Rejected { .. }
        ),
        "revocation {revoke} released a stale window image"
    );
    assert!(!t.session.runtime.capture_encoder.occupied());
}

#[test]
fn foreign_visual_children_never_join_take_over_without_confirmation() {
    seeddesk_test_seal::seal_test!();
    let mut t = TakeOver::start();
    let mut owner = t.session.connect_as(ProbeIdentity::new("seedterm", 1));
    let root = owner.create_window(&mut t.session, "Shared", (600, 400), None);
    let (_, handle) = owner.export_parent(&mut t.session, root, 0);
    let root_id = t.window_id("Shared");
    t.pick(CHAT, root_id);
    t.allow(CHAT).unwrap();
    let mut foreign = t.session.connect_as(ProbeIdentity::new("seedterm", 2));
    let child = foreign.create_unmapped_window(&mut t.session, "Foreign", (200, 100), None);
    let imported = foreign.import_parent(&mut t.session, &handle, 0);
    foreign.parent_imported_window(&mut t.session, &imported, child);
    foreign.draw(&mut t.session, child);
    let child_id = t.window_id("Foreign");
    assert_eq!(windows(&t.agent_status(CHAT)), vec![root_id]);
    let rectangle = t.client_rectangle(child_id);
    let geometry = WindowGeometry::for_canvas(1, rectangle, rectangle);
    let rejection = refused(
        t.type_text(
            CHAT,
            child_id,
            geometry,
            "must not reach the foreign window",
        ),
        "input to an unconfirmed foreign child",
    );
    assert!(
        rejection.contains("not currently shared for control"),
        "{rejection}"
    );
    t.session.roundtrip(&mut foreign);
    assert!(foreign.keys().is_empty());
    // Even an import from the same authenticated launch is visual evidence
    // only. The existing additional-window confirmation remains required.
    let local = owner.create_unmapped_window(&mut t.session, "Local import", (200, 100), None);
    let imported = owner.import_parent(&mut t.session, &handle, 1);
    owner.parent_imported_window(&mut t.session, &imported, local);
    owner.draw(&mut t.session, local);
    let status = t.agent_status(CHAT);
    assert_eq!(windows(&status), vec![root_id]);
    assert!(status.pending.is_none());
    assert_eq!(
        t.inspect(CHAT).pending.as_ref().map(|window| window.window),
        Some(t.window_id("Local import"))
    );
}

#[path = "app_calls.rs"]
mod app_calls;
