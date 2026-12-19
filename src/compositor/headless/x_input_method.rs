//! Typing through the desktop's input method into an X11 program, end to
//! end on a headless session: the program finds its own X server's input
//! method the way Xlib does — the server list on the root window, the
//! selection that names its locales and transport, the connection handshake
//! — and creates a text field and focuses it. The bridge states that field to
//! the broker, the engine is activated for it and places its candidate list
//! at the program's text cursor, over the program's window, and what the
//! engine composes and commits reaches the program as XIM. A key the engine
//! hands back reaches the program as an ordinary key event.
//!
//! The XIM client here writes and reads exactly the bytes Xlib does, little
//! endian, carrying short messages in one client message and long ones in a
//! property, as Xlib's X transport does.

use super::input_method::{
    engine_events_since, engine_launches, keyboard, open_settings, Engine, EngineEvent,
    INPUT_METHOD,
};
use super::launches::StandIn;
use super::x_probe::*;
use super::*;
use ::wayland_client::Proxy as _;
use serde_json::json;
use smithay::reexports::x11rb::{
    connection::Connection as _,
    protocol::{
        xproto::{
            Atom, AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask,
            PropMode, Window, WindowClass,
        },
        Event,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME,
};
use smithay_client_toolkit::reexports::protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};

const XIM_CONNECT: u8 = 1;
const XIM_CONNECT_REPLY: u8 = 2;
const XIM_OPEN: u8 = 30;
const XIM_OPEN_REPLY: u8 = 31;
const XIM_CREATE_IC: u8 = 50;
const XIM_CREATE_IC_REPLY: u8 = 51;
const XIM_SET_IC_FOCUS: u8 = 58;
const XIM_UNSET_IC_FOCUS: u8 = 59;
const XIM_COMMIT: u8 = 63;
const XIM_PREEDIT_START: u8 = 73;
const XIM_PREEDIT_DRAW: u8 = 75;
const XIM_PREEDIT_DONE: u8 = 78;
/// `XIMPreeditCallbacks | XIMStatusNothing`: the program draws what is being
/// composed, as GTK's XIM module asks to.
const ON_THE_SPOT: u32 = 0x0402;
const VIRTUAL_KEYBOARD_GLOBAL: &str = "zwp_virtual_keyboard_manager_v1";

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn message(major: u8, mut body: Vec<u8>) -> Vec<u8> {
    body.resize(body.len().div_ceil(4) * 4, 0);
    let mut message = vec![major, 0];
    message.extend_from_slice(&u16::try_from(body.len() / 4).unwrap().to_le_bytes());
    message.extend(body);
    message
}

fn attribute(list: &mut Vec<u8>, id: u16, value: &[u8]) {
    list.extend_from_slice(&id.to_le_bytes());
    list.extend_from_slice(&u16::try_from(value.len()).unwrap().to_le_bytes());
    list.extend_from_slice(value);
    list.resize(list.len().div_ceil(4) * 4, 0);
}

#[derive(Clone, Copy)]
struct Atoms {
    servers: Atom,
    server: Atom,
    locales: Atom,
    transport: Atom,
    connect: Atom,
    protocol: Atom,
    data: Atom,
}

#[derive(Default)]
struct Received {
    messages: Vec<Vec<u8>>,
    /// The server's answer to the connection request: its window and the
    /// transport version.
    connected: Option<[u32; 4]>,
    selections: Vec<(Atom, Option<Vec<u8>>)>,
}

struct XimClient {
    connection: Arc<RustConnection>,
    root: Window,
    atoms: Atoms,
    /// The window the server talks to this client at.
    window: Window,
    /// The server's window for this client, once connected.
    server: Window,
    received: Received,
    /// Property data the server appended beyond the message being read.
    held: Vec<u8>,
}

/// Runs `work` on a thread of its own while the session turns: the server
/// may need the broker before it answers, and the bridge needs it too.
fn on_x<R: Send>(
    session: &mut HeadlessSession,
    what: &str,
    work: impl FnOnce() -> Result<R> + Send,
) -> R {
    let _guard = seeddesk_test_seal::hang_guard::StallGuard::start(what, HANG_GUARD);
    let answered = std::thread::scope(|scope| {
        let asking = std::thread::Builder::new()
            .name("headless-xim-client".to_owned())
            .spawn_scoped(scope, work)
            .expect("start the XIM client's request");
        session.wait_for(what, |_| asking.is_finished());
        asking.join()
    });
    answered
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        .unwrap_or_else(|error| panic!("the XIM client could not {what}: {error:#}"))
}

impl XimClient {
    fn connect(session: &mut HeadlessSession, display: u32) -> Self {
        let (connection, root, atoms, window) = on_x(session, "connect", || {
            let (connection, screen) = RustConnection::connect(Some(&format!(":{display}")))?;
            let root = connection.setup().roots[screen].root;
            let atom = |name: &[u8]| -> Result<Atom> {
                Ok(connection.intern_atom(false, name)?.reply()?.atom)
            };
            let atoms = Atoms {
                servers: atom(b"XIM_SERVERS")?,
                server: atom(b"@server=SeedDesk")?,
                locales: atom(b"LOCALES")?,
                transport: atom(b"TRANSPORT")?,
                connect: atom(b"_XIM_XCONNECT")?,
                protocol: atom(b"_XIM_PROTOCOL")?,
                data: atom(b"_client0")?,
            };
            let window = connection.generate_id()?;
            connection
                .create_window(
                    COPY_DEPTH_FROM_PARENT,
                    window,
                    root,
                    0,
                    0,
                    1,
                    1,
                    1,
                    WindowClass::INPUT_OUTPUT,
                    COPY_FROM_PARENT,
                    &CreateWindowAux::new(),
                )?
                .check()?;
            Ok((Arc::new(connection), root, atoms, window))
        });
        Self {
            connection,
            root,
            atoms,
            window,
            server: 0,
            received: Received::default(),
            held: Vec::new(),
        }
    }

    fn exchange(
        &mut self,
        session: &mut HeadlessSession,
        what: &str,
        request: impl FnOnce(&RustConnection) -> Result<()> + Send,
    ) {
        let connection = Arc::clone(&self.connection);
        let (window, atoms) = (self.window, self.atoms);
        let mut held = std::mem::take(&mut self.held);
        let (received, rest) = on_x(session, what, move || {
            request(&connection)?;
            connection.get_input_focus()?.reply()?;
            let mut received = Received::default();
            while let Some(event) = connection.poll_for_event()? {
                match event {
                    Event::ClientMessage(event)
                        if event.window == window && event.type_ == atoms.connect =>
                    {
                        let data = event.data.as_data32();
                        received.connected = Some([data[0], data[1], data[2], data[3]]);
                    }
                    Event::ClientMessage(event)
                        if event.window == window && event.type_ == atoms.protocol =>
                    {
                        let bytes = if event.format == 8 {
                            let data = event.data.as_data8();
                            let length = 4 + usize::from(le16(&data, 2)) * 4;
                            data[..length].to_vec()
                        } else {
                            let [length, property, ..] = event.data.as_data32();
                            let value = connection
                                .get_property(true, window, property, AtomEnum::ANY, 0, 1 << 16)?
                                .reply()?
                                .value;
                            held.extend(value);
                            held.drain(..length as usize).collect()
                        };
                        received.messages.push(bytes);
                    }
                    Event::SelectionNotify(event) if event.requestor == window => {
                        let value = if event.property == 0 {
                            None
                        } else {
                            Some(
                                connection
                                    .get_property(
                                        true,
                                        window,
                                        event.property,
                                        event.target,
                                        0,
                                        1 << 16,
                                    )?
                                    .reply()?
                                    .value,
                            )
                        };
                        received.selections.push((event.target, value));
                    }
                    Event::Error(error) => anyhow::bail!("the X server refused: {error:?}"),
                    _ => {}
                }
            }
            Ok((received, held))
        });
        self.held = rest;
        self.received.messages.extend(received.messages);
        self.received.connected = self.received.connected.or(received.connected);
        self.received.selections.extend(received.selections);
    }

    fn expect(&mut self, session: &mut HeadlessSession, major: u8) -> Vec<Vec<u8>> {
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        loop {
            if let Some(at) = self
                .received
                .messages
                .iter()
                .position(|message| message[0] == major)
            {
                return self.received.messages.drain(..=at).collect();
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the XIM client waited for message {major}; it received {:?}",
                self.received.messages
            );
            self.exchange(session, "read its server's messages", |_| Ok(()));
            session.turn(Some(Duration::from_millis(10)));
        }
    }

    /// Sends one message the way Xlib does: in a client message when it
    /// fits, otherwise appended to a property of the server's window.
    fn send(&mut self, session: &mut HeadlessSession, message: Vec<u8>) {
        let (server, atoms) = (self.server, self.atoms);
        self.exchange(session, "send a message", move |connection| {
            let event = if message.len() <= 20 {
                let mut data = [0; 20];
                data[..message.len()].copy_from_slice(&message);
                ClientMessageEvent::new(8, server, atoms.protocol, data)
            } else {
                connection.change_property8(
                    PropMode::APPEND,
                    server,
                    atoms.data,
                    AtomEnum::STRING,
                    &message,
                )?;
                ClientMessageEvent::new(
                    32,
                    server,
                    atoms.protocol,
                    [u32::try_from(message.len())?, atoms.data, 0, 0, 0],
                )
            };
            connection.send_event(false, server, EventMask::NO_EVENT, event)?;
            Ok(())
        });
    }

    fn convert(&mut self, session: &mut HeadlessSession, target: Atom) -> String {
        let (window, server) = (self.window, self.atoms.server);
        self.exchange(session, "ask the input method what it speaks", move |c| {
            c.convert_selection(window, server, target, target, CURRENT_TIME)?;
            Ok(())
        });
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        loop {
            if let Some(at) = self
                .received
                .selections
                .iter()
                .position(|(asked, _)| *asked == target)
            {
                let (_, value) = self.received.selections.remove(at);
                let value = value.expect("the input method answered the conversion");
                return String::from_utf8(value).expect("an answer in text");
            }
            assert!(!seeddesk_test_seal::hang_guard::passed(guard));
            self.exchange(session, "read the conversion", |_| Ok(()));
            session.turn(Some(Duration::from_millis(10)));
        }
    }

    fn open(&mut self, session: &mut HeadlessSession) -> Vec<u8> {
        let (root, atoms) = (self.root, self.atoms);
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        let owner = loop {
            let connection = Arc::clone(&self.connection);
            let found = on_x(session, "look for the input method", move || {
                let listed = connection
                    .get_property(false, root, atoms.servers, AtomEnum::ATOM, 0, 64)?
                    .reply()?;
                if !listed
                    .value32()
                    .is_some_and(|mut servers| servers.any(|atom| atom == atoms.server))
                {
                    return Ok(None);
                }
                Ok(Some(
                    connection.get_selection_owner(atoms.server)?.reply()?.owner,
                ))
            });
            if let Some(owner) = found.filter(|owner| *owner != 0) {
                break owner;
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the X server never listed its input method"
            );
            session.turn(Some(Duration::from_millis(10)));
        };
        let locales = self.convert(session, atoms.locales);
        assert!(
            locales.starts_with("@locale=") && locales[8..].split(',').any(|locale| locale == "C"),
            "{locales}"
        );
        assert_eq!(self.convert(session, atoms.transport), "@transport=X/");

        let window = self.window;
        self.exchange(session, "connect to the input method", move |c| {
            let event = ClientMessageEvent::new(32, owner, atoms.connect, [window, 0, 0, 0, 0]);
            c.send_event(false, owner, EventMask::NO_EVENT, event)?;
            Ok(())
        });
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        let connected = loop {
            if let Some(connected) = self.received.connected {
                break connected;
            }
            assert!(!seeddesk_test_seal::hang_guard::passed(guard));
            self.exchange(session, "read the connection's answer", |_| Ok(()));
            session.turn(Some(Duration::from_millis(10)));
        };
        assert_eq!(
            connected[1..],
            [0, 2, 20],
            "short messages travel in one event"
        );
        self.server = connected[0];

        self.send(
            session,
            message(XIM_CONNECT, vec![0x6c, 0, 1, 0, 0, 0, 0, 0]),
        );
        let reply = self.expect(session, XIM_CONNECT_REPLY).pop().unwrap();
        assert_eq!((le16(&reply, 4), le16(&reply, 6)), (1, 0));
        self.send(session, message(XIM_OPEN, vec![1, b'C']));
        self.expect(session, XIM_OPEN_REPLY).pop().unwrap()
    }
}

fn attribute_id(open_reply: &[u8], name: &str) -> u16 {
    let im_length = usize::from(le16(open_reply, 6));
    let at = 8 + im_length;
    let length = usize::from(le16(open_reply, at));
    let list = &open_reply[at + 4..at + 4 + length];
    let mut at = 0;
    while at < list.len() {
        let name_length = usize::from(le16(list, at + 4));
        if &list[at + 6..at + 6 + name_length] == name.as_bytes() {
            return le16(list, at);
        }
        at += 6 + name_length + (4 - (2 + name_length) % 4) % 4;
    }
    panic!("the input method offers no attribute {name}");
}

#[test]
fn an_x11_program_types_through_the_desktops_input_method() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 1600, 1000)])
            .x_servers()
            .application(StandIn::seedterm())
            .application(StandIn::generation(INPUT_METHOD))
            .application(StandIn::settings()),
    );
    let control = open_settings(&mut session);
    let before = session.launches().len();
    keyboard(
        &mut session,
        &control,
        json!({"operation": "set_input_method", "service": "keyboard", "version": 1,
               "engine": "fcitx5"}),
    );
    let engine_launch = engine_launches(&session, before)
        .pop()
        .expect("the desktop started the engine");
    let mut engine_probe = session.connect_launch(&engine_launch);
    let mut engine = Engine::new(&mut session, &mut engine_probe);

    let (_launch, _terminal, display) = session.open_terminal();
    let mut program = session.x_connect(display);
    let field_window = program.create_window(
        &mut session,
        "X text field",
        (600, 400),
        InputModel::Passive,
    );
    let window_id = session.window_id("X text field");
    program.await_placed_on_server(&mut session, field_window, window_id);
    let window = session.client_rectangle(window_id);
    session.click(crate::model::Point {
        x: f64::from(window.x + 300),
        y: f64::from(window.y + 200),
    });
    session.x_wait(
        &mut program,
        "the X window takes the keyboard",
        |_, program| {
            program.events.iter().any(|event| {
                *event
                    == XEvent::FocusIn {
                        window: field_window,
                    }
            })
        },
    );

    let mut client = XimClient::connect(&mut session, display);
    let open_reply = client.open(&mut session);
    let method = le16(&open_reply, 4);
    let mut preedit = Vec::new();
    attribute(
        &mut preedit,
        attribute_id(&open_reply, "spotLocation"),
        &[20, 0, 30, 0],
    );
    let mut attributes = Vec::new();
    attribute(
        &mut attributes,
        attribute_id(&open_reply, "inputStyle"),
        &ON_THE_SPOT.to_le_bytes(),
    );
    attribute(
        &mut attributes,
        attribute_id(&open_reply, "clientWindow"),
        &field_window.to_le_bytes(),
    );
    attribute(
        &mut attributes,
        attribute_id(&open_reply, "focusWindow"),
        &field_window.to_le_bytes(),
    );
    attribute(
        &mut attributes,
        attribute_id(&open_reply, "preeditAttributes"),
        &preedit,
    );
    let mut body = method.to_le_bytes().to_vec();
    body.extend_from_slice(&u16::try_from(attributes.len()).unwrap().to_le_bytes());
    body.extend(attributes);
    client.send(&mut session, message(XIM_CREATE_IC, body));
    let reply = client
        .expect(&mut session, XIM_CREATE_IC_REPLY)
        .pop()
        .unwrap();
    let context = le16(&reply, 6);
    let ids = [method.to_le_bytes(), context.to_le_bytes()].concat();

    client.send(&mut session, message(XIM_SET_IC_FOCUS, ids.clone()));
    session.wait_for("the engine to be activated for the X field", |session| {
        session.roundtrip(&mut engine_probe);
        engine_probe
            .state
            .input_method
            .engine
            .contains(&EngineEvent::Activate)
    });
    assert!(
        session
            .runtime
            .wayland
            .observed_target_geometry()
            .caret_sensitive
    );
    let field_surface = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|window| window.id == window_id)
        .unwrap()
        .surface()
        .unwrap();
    assert!(session
        .runtime
        .wayland
        .window_snapshots()
        .iter()
        .any(|window| window.surface == field_surface && window.private_input));
    engine.grab_keyboard(&mut session, &mut engine_probe);

    // The candidate list stands directly below the program's text cursor,
    // which is 16 pixels tall above the spot, and is drawn over its window.
    engine.show_candidates(&mut session, &mut engine_probe, (200, 100));
    session.roundtrip(&mut engine_probe);
    assert_eq!(
        engine_probe.state.input_method.popup_cursor,
        Some((0, -16, 1, 16)),
        "the candidate list was not placed below the X program's text cursor"
    );
    let record = session
        .runtime
        .wayland
        .windows
        .iter()
        .find(|record| record.id == window_id)
        .expect("the X window's record");
    let surface = record.surface().expect("the X window's surface");
    let popups = session
        .runtime
        .wayland
        .x_input_method_popups(&surface, record.surface_origin());
    let (popup_surface, _) = engine.popup.as_ref().expect("the engine's candidate list");
    assert_eq!(
        popups
            .iter()
            .map(|(surface, offset)| {
                (
                    surface.id().protocol_id() == popup_surface.id().protocol_id(),
                    offset.x,
                    offset.y,
                )
            })
            .collect::<Vec<_>>(),
        [(true, 20, 30)],
        "the candidate list is not drawn over the window typed into, below its cursor"
    );

    engine.compose(&mut session, &mut engine_probe, "ni");
    let shown = client.expect(&mut session, XIM_PREEDIT_DRAW);
    assert_eq!(
        shown.iter().map(|message| message[0]).collect::<Vec<_>>(),
        [XIM_PREEDIT_START, XIM_PREEDIT_DRAW]
    );
    let draw = &shown[1];
    assert_eq!((le16(draw, 4), le16(draw, 6)), (method, context));
    assert_eq!(le16(draw, 24), 2);
    assert_eq!(&draw[26..28], b"ni");

    engine.commit(&mut session, &mut engine_probe, "你好");
    let committed = client.expect(&mut session, XIM_COMMIT);
    assert_eq!(
        committed
            .iter()
            .map(|message| message[0])
            .collect::<Vec<_>>(),
        [XIM_PREEDIT_DRAW, XIM_PREEDIT_DONE, XIM_COMMIT],
        "the composition did not give way to the committed text"
    );
    let commit = &committed[2];
    assert_eq!((le16(commit, 4), le16(commit, 6)), (method, context));
    let length = usize::from(le16(commit, 10));
    assert_eq!(
        &commit[12..12 + length],
        "\u{1b}%G你好\u{1b}%@".as_bytes(),
        "the committed text is not compound text Xlib reads"
    );

    let virtual_keyboard: ZwpVirtualKeyboardV1 = {
        let manager: ZwpVirtualKeyboardManagerV1 =
            engine_probe.bind_global(VIRTUAL_KEYBOARD_GLOBAL, 1);
        manager.create_virtual_keyboard(engine_probe.seat(), &engine_probe.handle(), ())
    };
    let keymap = engine_probe
        .state
        .input_method
        .grab_keymap
        .clone()
        .expect("the grab's keymap");
    let mut file = tempfile::tempfile().expect("a keymap file");
    file.write_all(keymap.as_bytes())
        .and_then(|()| file.write_all(&[0]))
        .expect("write the keymap");
    virtual_keyboard.keymap(
        1,
        file.as_fd(),
        u32::try_from(keymap.len() + 1).expect("a keymap of bounded size"),
    );
    let mark = program.mark();
    virtual_keyboard.key(0, keys::Q, 1);
    virtual_keyboard.key(0, keys::Q, 0);
    session.roundtrip(&mut engine_probe);
    let keycode = u8::try_from(keys::Q + 8).unwrap();
    session.x_wait(
        &mut program,
        "the handed-back key reaches the X program",
        |_, program| {
            program.since(mark).iter().any(|event| {
                matches!(event, XEvent::KeyRelease { window, keycode: code, .. }
                if *window == field_window && *code == keycode)
            })
        },
    );

    let seen = engine_probe.state.input_method.engine.len();
    client.send(&mut session, message(XIM_UNSET_IC_FOCUS, ids));
    session.wait_for("the engine to be deactivated", |session| {
        session.roundtrip(&mut engine_probe);
        engine_events_since(&engine_probe, seen).contains(&EngineEvent::Deactivate)
    });
    assert!(
        !session
            .runtime
            .wayland
            .observed_target_geometry()
            .caret_sensitive
    );
    assert!(session
        .runtime
        .wayland
        .window_snapshots()
        .iter()
        .all(|window| !window.private_input));
}
