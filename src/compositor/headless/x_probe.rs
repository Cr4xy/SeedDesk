//! An X11 program of a headless session: an ordinary X client of one
//! launch's X server, in the test process, the way a [`Probe`] is an
//! ordinary Wayland program.
//!
//! An `XProbe` connects to the server a launch was given
//! ([`HeadlessSession::x_display`]), opens windows with the ICCCM input model
//! a scenario names, asks the window manager for what an X program asks it
//! for, and records every event its server sends it: focus, keys, buttons,
//! the pointer's crossings and motion, the window manager's offers of the
//! keyboard, and every change to the window manager's state for its windows.
//! It answers an offer of the keyboard (`WM_TAKE_FOCUS`) by taking it, as the
//! VM layer's `seeddesk-wayland-probe --x-focus` did.
//!
//! Every request that waits for a reply is made on a thread of its own while
//! the session turns ([`HeadlessSession::x_call`]): the server may need the
//! broker — its window manager, its Wayland connection — before it answers,
//! and the broker is the test's own loop. What the server sent before a
//! reply is read before that reply, so the events recorded after a call are
//! every event the server had generated for this client when it answered.
//!
//! The server reads input from its Wayland connection and serves its clients
//! in whatever order the machine lets it, so a reply says nothing about input
//! the broker has sent it but it has not read yet. A scenario therefore
//! proves an event absent only behind positive evidence that arrived after
//! it: a later key the client did see, whose events the server generated
//! after everything the broker sent before it.
//!
//! The probe turns its server's key repeat off when it connects. The server
//! repeats a held key on timers of its own, in real time, so on a starved
//! machine a key held across a few slow turns would come back as a stream of
//! presses no scenario asked for.

use super::probe::*;
use super::*;
use smithay::reexports::x11rb::{
    connection::{Connection as _, RequestConnection as _},
    errors::{ConnectionError, ReplyError},
    protocol::{
        randr::ConnectionExt as _,
        xfixes::{self, ConnectionExt as _, SelectionEventMask},
        xproto::{
            Atom, AtomEnum, AutoRepeatMode, ChangeKeyboardControlAux, ChangeWindowAttributesAux,
            ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, CreateGCAux,
            CreateWindowAux, EventMask, Gravity, InputFocus, PropMode, Property, Rectangle,
            SelectionNotifyEvent, SelectionRequestEvent, Window, WindowClass,
            SELECTION_NOTIFY_EVENT,
        },
        Event,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE,
};

/// How an X window takes the keyboard, in ICCCM's terms: whether the window
/// manager gives it the focus directly (`WM_HINTS` input), and whether it
/// offers it the focus to take for itself (`WM_TAKE_FOCUS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InputModel {
    /// Neither given nor offered the focus.
    NoInput,
    /// Given the focus, never offered it.
    Passive,
    /// Given the focus, and offered it as well.
    Local,
    /// Never given the focus, only offered it.
    Global,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum XEvent {
    FocusIn {
        window: Window,
    },
    FocusOut {
        window: Window,
    },
    /// A key, by X keycode (the evdev code plus eight), with the modifier
    /// state the server reported beside it.
    KeyPress {
        window: Window,
        keycode: u8,
        state: u16,
    },
    KeyRelease {
        window: Window,
        keycode: u8,
        state: u16,
    },
    /// A button, with where in the window the server says it was pressed,
    /// in the server's own pixels.
    ButtonPress {
        window: Window,
        button: u8,
        at: (i16, i16),
    },
    ButtonRelease {
        window: Window,
        button: u8,
        at: (i16, i16),
    },
    Map {
        window: Window,
    },
    /// A synthetic (root-relative) answer from the manager, including
    /// the last client request the server had processed when it arrived.
    Configured {
        window: Window,
        sequence: u16,
        rectangle: (i32, i32, u32, u32),
    },
    /// The server's root property was rewritten, even if the same value.
    ActiveWindowChanged,
    /// ICCCM state changed. Its position relative to keyboard events matters.
    WmStateChanged {
        window: Window,
    },
    /// The window was given a new parent: for a window its client places
    /// itself, the window manager putting it back on the root once it is
    /// hidden.
    Reparent {
        window: Window,
    },
    /// The answer to a request for the clipboard's contents: `None` when the
    /// server refused it, with nothing written.
    SelectionNotify {
        requestor: Window,
        target: Atom,
        property: Option<Atom>,
    },
    /// XFixes reported a `SetSelectionOwner` on `CLIPBOARD`.
    ClipboardOwnerChanged {
        owner: Window,
    },
    Enter {
        window: Window,
    },
    Leave {
        window: Window,
    },
    Motion {
        window: Window,
        at: (i16, i16),
    },
    TakeFocus {
        window: Window,
    },
    DragMessage {
        type_: Atom,
        data: [u32; 5],
    },
}

impl XEvent {
    /// X events carry the low 16 bits of the last request processed for
    /// this client. Exclude replies to an earlier placement across wrap.
    pub(super) fn configured_after(
        &self,
        window: Window,
        request: u16,
    ) -> Option<(i32, i32, u32, u32)> {
        match self {
            Self::Configured {
                window: client,
                sequence,
                rectangle,
            } if *client == window && sequence.wrapping_sub(request) <= u16::MAX / 2 => {
                Some(*rectangle)
            }
            _ => None,
        }
    }
}

/// One `ConfigureNotify`, in the order the program received it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct XConfigure {
    pub(super) window: Window,
    /// Whether the window manager sent it, with the window's place on the
    /// screen. The server's own names the place inside the window's parent.
    pub(super) by_manager: bool,
    pub(super) rectangle: (i32, i32, u32, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct XWindowState {
    /// Whether the server's own keyboard focus is the window.
    pub(super) input_focus: bool,
    /// Whether the window manager marks it the active window
    /// (`_NET_WM_STATE_FOCUSED`).
    pub(super) activated: bool,
    /// Whether the window manager marks it fullscreen
    /// (`_NET_WM_STATE_FULLSCREEN`).
    pub(super) fullscreen: bool,
    /// The window manager's EWMH indication of minimization.
    pub(super) hidden: bool,
    /// Whether the window manager marks it maximized either way
    /// (`_NET_WM_STATE_MAXIMIZED_VERT` or `_HORZ`).
    pub(super) maximized: bool,
}

#[derive(Clone, Copy, Debug)]
struct Atoms {
    wm_state: Atom,
    wm_change_state: Atom,
    wm_protocols: Atom,
    wm_take_focus: Atom,
    net_wm_name: Atom,
    utf8_string: Atom,
    net_active_window: Atom,
    net_wm_state: Atom,
    net_wm_state_focused: Atom,
    net_wm_state_fullscreen: Atom,
    net_wm_state_hidden: Atom,
    net_wm_state_maximized_vert: Atom,
    net_wm_state_maximized_horz: Atom,
    net_supporting_wm_check: Atom,
    wm_transient_for: Atom,
    clipboard: Atom,
    drag_selection: Atom,
    targets: Atom,
    incr: Atom,
    /// The property on its own window a read of the clipboard is answered in.
    paste: Atom,
}

/// What the probe holds the clipboard with: each representation by the atom
/// that names its media type, and the bytes it answers a read of it with.
#[derive(Clone, Debug)]
struct HeldSelection {
    representations: Vec<(Atom, Vec<u8>)>,
}

pub(super) struct XProbe {
    connection: Arc<RustConnection>,
    display: u32,
    root: Window,
    atoms: Atoms,
    /// A globally active client can decline the offer or take it later.
    pub(super) accept_focus: bool,
    pub(super) events: Vec<XEvent>,
    /// Every `ConfigureNotify`, the server's own as well as the manager's.
    pub(super) configures: Vec<XConfigure>,
    held: Option<HeldSelection>,
    held_drag: Option<HeldSelection>,
    /// The unmapped window this program owns the clipboard with, made the
    /// first time it needs one. Each paste gets a separate requestor.
    selection_window: Option<Window>,
    pub(super) hold_targets: bool,
    /// When set, the exact list a read of `TARGETS` is answered with in
    /// place of the formats held, as an owner listing more than it holds.
    pub(super) listed_targets: Option<Vec<Atom>>,
    target_requests: Vec<SelectionRequestEvent>,
    /// When set, a read of anything but `TARGETS` is never answered, as an
    /// owner that hung after copying.
    pub(super) silent: bool,
    /// When set, a read of anything but `TARGETS` is answered with an INCR
    /// announcement longer than the desktop reads at once, and no chunk ever
    /// follows.
    pub(super) oversized_incr: bool,
    /// When set, an INCR announcement carries no size hint, as xclip's does,
    /// where ICCCM asks for one.
    pub(super) incr_without_size_hint: bool,
    /// The requestor window of every read of anything but `TARGETS`, in the
    /// order they were asked.
    pub(super) data_requestors: Vec<Window>,
    pub(super) incr_chunk: usize,
    pub(super) incr_requests: usize,
    transfers: Vec<(Window, Atom, Atom, Vec<u8>, usize)>,
}

/// The longest piece of a copied representation written in one request.
const APPENDED_PIECE: usize = 64 * 1024;

/// ICCCM's `WM_SIZE_HINTS` stating `size` as both the smallest and the largest
/// size a window can be (`PMinSize | PMaxSize`), in the server's pixels.
fn fixed_size_hints(size: (u16, u16)) -> [u32; 18] {
    const P_MIN_SIZE: u32 = 16;
    const P_MAX_SIZE: u32 = 32;
    let (width, height) = (u32::from(size.0), u32::from(size.1));
    let mut hints = [0; 18];
    hints[0] = P_MIN_SIZE | P_MAX_SIZE;
    hints[5] = width;
    hints[6] = height;
    hints[7] = width;
    hints[8] = height;
    hints
}

/// Whether `title` is placed by the desktop (hidden windows still count as placed). Mapped windows
/// initially sit on the broker's adopted rectangle until configured; probing in between leaves a
/// resting pointer where the window is about to leave.
pub(super) fn placed(session: &HeadlessSession, title: &str) -> bool {
    session.runtime.wayland.windows.iter().any(|record| {
        record.mapped
            && record.shell.alive()
            && !record.awaiting_placement
            && record.shell.title() == title
    })
}

impl HeadlessSession {
    /// Connects an X program to the server on `display`, as a program the
    /// launch started would, and turns that server's key repeat off.
    pub(super) fn x_connect(&mut self, display: u32) -> XProbe {
        let name = format!(":{display}");
        let _guard =
            seeddesk_test_seal::hang_guard::StallGuard::start("X client connection", HANG_GUARD);
        let connected = std::thread::scope(|scope| {
            let connecting = std::thread::Builder::new()
                .name("headless-x-client".to_owned())
                .spawn_scoped(scope, || RustConnection::connect(Some(&name)))
                .expect("start the X client");
            self.wait_for("an X client to be let in", |_| connecting.is_finished());
            connecting.join()
        });
        let (connection, screen) = connected
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            .unwrap_or_else(|error| panic!("connect an X client to {name}: {error}"));
        let root = connection.setup().roots[screen].root;
        let connection = Arc::new(connection);
        let atoms = self.x_request(&connection, "the X client's atoms", |connection| {
            let atom = |name: &[u8]| -> Result<Atom> {
                Ok(connection.intern_atom(false, name)?.reply()?.atom)
            };
            let atoms = Atoms {
                wm_state: atom(b"WM_STATE")?,
                wm_change_state: atom(b"WM_CHANGE_STATE")?,
                wm_protocols: atom(b"WM_PROTOCOLS")?,
                wm_take_focus: atom(b"WM_TAKE_FOCUS")?,
                net_wm_name: atom(b"_NET_WM_NAME")?,
                utf8_string: atom(b"UTF8_STRING")?,
                net_active_window: atom(b"_NET_ACTIVE_WINDOW")?,
                net_wm_state: atom(b"_NET_WM_STATE")?,
                net_wm_state_focused: atom(b"_NET_WM_STATE_FOCUSED")?,
                net_wm_state_fullscreen: atom(b"_NET_WM_STATE_FULLSCREEN")?,
                net_wm_state_hidden: atom(b"_NET_WM_STATE_HIDDEN")?,
                net_wm_state_maximized_vert: atom(b"_NET_WM_STATE_MAXIMIZED_VERT")?,
                net_wm_state_maximized_horz: atom(b"_NET_WM_STATE_MAXIMIZED_HORZ")?,
                net_supporting_wm_check: atom(b"_NET_SUPPORTING_WM_CHECK")?,
                wm_transient_for: atom(b"WM_TRANSIENT_FOR")?,
                clipboard: atom(b"CLIPBOARD")?,
                drag_selection: atom(b"XdndSelection")?,
                targets: atom(b"TARGETS")?,
                incr: atom(b"INCR")?,
                paste: atom(b"SEEDDESK_HEADLESS_PASTE")?,
            };
            connection
                .change_keyboard_control(
                    &ChangeKeyboardControlAux::new().auto_repeat_mode(AutoRepeatMode::OFF),
                )?
                .check()?;
            // Learnt now, while the session turns: an incremental chunk
            // longer than a plain request is sent as a big request, and
            // learning the limit then would wait on the server from inside
            // the answer to a read.
            connection.maximum_request_bytes();
            Ok(atoms)
        });
        XProbe {
            connection,
            display,
            root,
            atoms,
            accept_focus: true,
            events: Vec::new(),
            configures: Vec::new(),
            held: None,
            held_drag: None,
            selection_window: None,
            hold_targets: false,
            listed_targets: None,
            target_requests: Vec::new(),
            silent: false,
            oversized_incr: false,
            incr_without_size_hint: false,
            data_requestors: Vec::new(),
            incr_chunk: 0,
            incr_requests: 0,
            transfers: Vec::new(),
        }
    }

    /// Makes one exchange with an X server on a thread of its own while the
    /// session turns, and returns its answer.
    fn x_request<R: Send>(
        &mut self,
        connection: &RustConnection,
        what: &str,
        request: impl FnOnce(&RustConnection) -> Result<R> + Send,
    ) -> R {
        let _guard = seeddesk_test_seal::hang_guard::StallGuard::start(what, HANG_GUARD);
        let answered = std::thread::scope(|scope| {
            let asking = std::thread::Builder::new()
                .name("headless-x-client".to_owned())
                .spawn_scoped(scope, || request(connection))
                .expect("start the X client's request");
            self.wait_for(what, |_| asking.is_finished());
            asking.join()
        });
        answered
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            .unwrap_or_else(|error| panic!("the X client could not ask for {what}: {error:#}"))
    }

    /// One exchange of `probe` with its server (see [`Self::x_request`]),
    /// after which every event the server sent before its answer is
    /// recorded.
    pub(super) fn x_call<R: Send>(
        &mut self,
        probe: &mut XProbe,
        what: &str,
        request: impl FnOnce(&RustConnection) -> Result<R> + Send,
    ) -> R {
        let connection = Arc::clone(&probe.connection);
        let answer = self.x_request(&connection, what, request);
        probe.record();
        answer
    }

    /// Makes round trips with `probe`'s server until `done` holds of what it
    /// has recorded, for what arrives in its own time.
    pub(super) fn x_wait(
        &mut self,
        probe: &mut XProbe,
        what: &str,
        mut done: impl FnMut(&mut Self, &mut XProbe) -> bool,
    ) {
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        loop {
            probe.sync(self);
            if done(self, probe) {
                return;
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the headless session hung waiting for {what}; the X client recorded {:?}\n{}",
                probe.events,
                crate::clock::harness::watchdog_report()
            );
            self.turn(Some(Duration::from_millis(10)));
        }
    }

    /// The colour at the top left of what `window`'s surface last showed,
    /// as `0xRRGGBB`: the X server draws a window into a shared-memory
    /// buffer, and this is the one the broker was last handed for it.
    pub(super) fn window_colour(&self, window: u64) -> Option<u32> {
        let surface = self
            .runtime
            .wayland
            .windows
            .iter()
            .find(|record| record.id == window)?
            .surface()?;
        surface_colour(&surface)
    }
}

/// The colour at the top left of the buffer `surface` last showed, as
/// `0xRRGGBB`: the buffer the broker was last handed for it, which is what it
/// draws.
pub(super) fn surface_colour(surface: &WlSurface) -> Option<u32> {
    compositor::with_states(surface, |states| {
        let state = states
            .data_map
            .get::<RendererSurfaceStateUserData>()?
            .lock()
            .ok()?;
        let buffer = state.buffer()?;
        smithay::wayland::shm::with_buffer_contents(buffer, |pointer, length, data| {
            let offset = usize::try_from(data.offset).ok()?;
            if length < offset + 4 {
                return None;
            }
            // SAFETY: the pool is at least `offset + 4` bytes long, and the
            // first pixel of the buffer is its first four bytes: blue, green,
            // red and an unused or alpha byte.
            let pixel = unsafe { std::slice::from_raw_parts(pointer.add(offset), 4) };
            Some(u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]))
        })
        .ok()
        .flatten()
    })
}

/// The terminal stand-in's launch key: Super+Q.
const TERMINAL_KEY: u32 = keys::Q;

impl HeadlessSession {
    /// Opens `SeedTerm` via Super+Q with the pointer centered on the first display, returning the
    /// launch, probe, and X server display once identified. Any X program the terminal starts
    /// belongs to that launch.
    pub(super) fn open_terminal(&mut self) -> (super::launches::StartedLaunch, Probe, u32) {
        self.open_terminal_titled("SeedTerm")
    }

    pub(super) fn open_terminal_titled(
        &mut self,
        title: &str,
    ) -> (super::launches::StartedLaunch, Probe, u32) {
        let (launch, terminal) = self.launch_terminal_titled(title);
        let x_display = self.x_display(&launch);
        (launch, terminal, x_display)
    }

    /// [`Self::open_terminal_titled`] without waiting for the launch's X
    /// server, for a scenario in which that server may never say what it is.
    pub(super) fn launch_terminal_titled(
        &mut self,
        title: &str,
    ) -> (super::launches::StartedLaunch, Probe) {
        let display = self.layout()[0];
        self.move_pointer(middle(display));
        self.chord(&[keys::LEFT_META], TERMINAL_KEY);
        let launch = self
            .launches()
            .iter()
            .rev()
            .find_map(super::launches::HeadlessLaunch::started)
            .cloned()
            .unwrap_or_else(|| panic!("Super+Q launched nothing: {:?}", self.launches()));
        assert_eq!(launch.application_id, "seedterm");
        let mut terminal = self.connect_launch(&launch);
        terminal.create_window(self, title, (940, 620), None);
        (launch, terminal)
    }
}

impl XProbe {
    fn answer_selection_request(&mut self, event: SelectionRequestEvent) {
        let held = if event.selection == self.atoms.drag_selection {
            self.held_drag.as_ref()
        } else {
            self.held
                .as_ref()
                .filter(|_| event.selection == self.atoms.clipboard)
        };
        let written = match held {
            Some(held) if event.target == self.atoms.targets => {
                let targets = self.listed_targets.clone().unwrap_or_else(|| {
                    let mut targets = vec![self.atoms.targets];
                    targets.extend(held.representations.iter().map(|(atom, _)| *atom));
                    targets
                });
                self.connection
                    .change_property32(
                        PropMode::REPLACE,
                        event.requestor,
                        event.property,
                        AtomEnum::ATOM,
                        &targets,
                    )
                    .map(|_| true)
            }
            // One size hint more than the 65536 units the desktop reads of a
            // property at once, so its read cannot delete it.
            Some(_) if self.oversized_incr => self
                .connection
                .change_property32(
                    PropMode::REPLACE,
                    event.requestor,
                    event.property,
                    self.atoms.incr,
                    &vec![0; 64 * 1024 + 1],
                )
                .map(|_| true),
            Some(held) => match held
                .representations
                .iter()
                .find(|(atom, _)| *atom == event.target)
            {
                Some((atom, bytes)) if self.incr_chunk > 0 && bytes.len() > self.incr_chunk => {
                    self.connection
                        .change_window_attributes(
                            event.requestor,
                            &ChangeWindowAttributesAux::new()
                                .event_mask(EventMask::PROPERTY_CHANGE),
                        )
                        .unwrap();
                    self.transfers
                        .push((event.requestor, event.property, *atom, bytes.clone(), 0));
                    self.incr_requests += 1;
                    let hint = [u32::try_from(bytes.len()).unwrap()];
                    let announced: &[u32] = if self.incr_without_size_hint {
                        &[]
                    } else {
                        &hint
                    };
                    self.connection
                        .change_property32(
                            PropMode::REPLACE,
                            event.requestor,
                            event.property,
                            self.atoms.incr,
                            announced,
                        )
                        .map(|_| true)
                }
                // As Wine and older Xlib programs write a property longer
                // than one request: replaced with its first piece and then
                // appended to, all before the reader is told it is there.
                Some((atom, bytes)) => {
                    let mut pieces = bytes.chunks(APPENDED_PIECE);
                    let first = pieces.next().unwrap_or_default();
                    self.connection
                        .change_property8(
                            PropMode::REPLACE,
                            event.requestor,
                            event.property,
                            *atom,
                            first,
                        )
                        .and_then(|_| {
                            pieces.try_for_each(|piece| {
                                self.connection
                                    .change_property8(
                                        PropMode::APPEND,
                                        event.requestor,
                                        event.property,
                                        *atom,
                                        piece,
                                    )
                                    .map(|_| ())
                            })
                        })
                        .map(|()| true)
                }
                None => Ok(false),
            },
            None => Ok(false),
        }
        .unwrap_or_else(|error| panic!("the X client lost its server: {error}"));
        let property = if written { event.property } else { NONE };
        self.connection
            .send_event(
                false,
                event.requestor,
                EventMask::NO_EVENT,
                SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: event.time,
                    requestor: event.requestor,
                    selection: event.selection,
                    target: event.target,
                    property,
                },
            )
            .and_then(|_| self.connection.flush())
            .unwrap_or_else(|error| panic!("the X client lost its server: {error}"));
    }

    pub(super) fn pending_targets(&self) -> usize {
        self.target_requests.len()
    }

    pub(super) fn release_targets(&mut self) {
        self.hold_targets = false;
        for event in std::mem::take(&mut self.target_requests) {
            self.answer_selection_request(event);
        }
    }

    pub(super) fn send_stale_discovery(&self, old: &XProbe) {
        let current = self.target_requests.last().unwrap();
        let old = old.target_requests.last().unwrap();
        self.connection
            .send_event(
                false,
                current.requestor,
                EventMask::NO_EVENT,
                SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: old.time,
                    requestor: old.requestor,
                    selection: old.selection,
                    target: old.target,
                    property: old.property,
                },
            )
            .unwrap();
        self.connection.flush().unwrap();
    }

    /// Opens a window titled `title` of `size` with the input model `model`,
    /// and returns it once the desktop has it on screen.
    pub(super) fn create_window(
        &mut self,
        session: &mut HeadlessSession,
        title: &str,
        size: (u16, u16),
        model: InputModel,
    ) -> Window {
        self.create_managed_window(session, title, size, model, None)
    }

    /// Opens a window titled `title` of `size` that says it belongs to
    /// `parent` (ICCCM's `WM_TRANSIENT_FOR`), as a program's dialog does, and
    /// returns it once the desktop has it on screen.
    pub(super) fn create_dialog(
        &mut self,
        session: &mut HeadlessSession,
        title: &str,
        size: (u16, u16),
        parent: Window,
    ) -> Window {
        self.create_managed_window(session, title, size, InputModel::Passive, Some(parent))
    }

    fn create_managed_window(
        &mut self,
        session: &mut HeadlessSession,
        title: &str,
        size: (u16, u16),
        model: InputModel,
        parent: Option<Window>,
    ) -> Window {
        let window = self.unmapped_managed_window(session, title, size, model, parent);
        session.x_call(self, "the new window mapped", |connection| {
            connection.map_window(window)?.check()?;
            Ok(())
        });
        session.wait_for("the X window to be on the desktop", |session| {
            placed(session, title)
        });
        window
    }

    /// Opens a window whose program chose the window gravity `gravity` before
    /// showing it.
    pub(super) fn create_window_with_gravity(
        &mut self,
        session: &mut HeadlessSession,
        title: &str,
        size: (u16, u16),
        gravity: Gravity,
    ) -> Window {
        let window = self.unmapped_managed_window(session, title, size, InputModel::Passive, None);
        self.set_gravity(session, window, gravity);
        self.map(session, window);
        session.wait_for("the X window to be on the desktop", |session| {
            placed(session, title)
        });
        window
    }

    pub(super) fn set_gravity(
        &mut self,
        session: &mut HeadlessSession,
        window: Window,
        gravity: Gravity,
    ) {
        session.x_call(self, "another window gravity", |connection| {
            connection
                .change_window_attributes(
                    window,
                    &ChangeWindowAttributesAux::new().win_gravity(gravity),
                )?
                .check()?;
            Ok(())
        });
    }

    /// Asks for a place and a size, as `XMoveResizeWindow` does.
    pub(super) fn move_and_resize(
        &mut self,
        session: &mut HeadlessSession,
        window: Window,
        at: (i32, i32),
        size: (u32, u32),
    ) {
        session.x_call(self, "another place and size", |connection| {
            connection
                .configure_window(
                    window,
                    &ConfigureWindowAux::new()
                        .x(at.0)
                        .y(at.1)
                        .width(size.0)
                        .height(size.1),
                )?
                .check()?;
            Ok(())
        });
    }

    /// Where `window` stands inside the window manager's frame, and where
    /// that frame stands on the screen.
    #[allow(clippy::type_complexity)]
    pub(super) fn in_frame(
        &mut self,
        session: &mut HeadlessSession,
        window: Window,
    ) -> ((i32, i32, u32, u32), (i32, i32, u32, u32)) {
        let root = self.root;
        session.x_call(self, "the window inside its frame", |connection| {
            let frame = connection.query_tree(window)?.reply()?.parent;
            anyhow::ensure!(frame != root, "the window has no frame");
            let rectangle = |window| -> Result<(i32, i32, u32, u32)> {
                let geometry = connection.get_geometry(window)?.reply()?;
                Ok((
                    geometry.x.into(),
                    geometry.y.into(),
                    geometry.width.into(),
                    geometry.height.into(),
                ))
            };
            Ok((rectangle(window)?, rectangle(frame)?))
        })
    }

    /// Like `Self::create_window`, but returns after sending the map request without turning the
    /// session so callers can step through placement (`placed`). A refused map arrives as an error
    /// event rather than returning an error here.
    pub(super) fn map_window(
        &mut self,
        session: &mut HeadlessSession,
        title: &str,
        size: (u16, u16),
        model: InputModel,
    ) -> Window {
        let window = self.unmapped_managed_window(session, title, size, model, None);
        self.connection
            .map_window(window)
            .and_then(|_| self.connection.flush())
            .unwrap_or_else(|error| panic!("send the map request of {title}: {error}"));
        window
    }

    fn unmapped_managed_window(
        &mut self,
        session: &mut HeadlessSession,
        title: &str,
        size: (u16, u16),
        model: InputModel,
        parent: Option<Window>,
    ) -> Window {
        let (root, atoms) = (self.root, self.atoms);
        session.x_call(self, "a new window", |connection| {
            let window = connection.generate_id()?;
            connection
                .create_window(
                    COPY_DEPTH_FROM_PARENT,
                    window,
                    root,
                    0,
                    0,
                    size.0,
                    size.1,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    COPY_FROM_PARENT,
                    &CreateWindowAux::new()
                        .background_pixel(0x0020_60a0)
                        .event_mask(
                            EventMask::FOCUS_CHANGE
                                | EventMask::PROPERTY_CHANGE
                                | EventMask::KEY_PRESS
                                | EventMask::KEY_RELEASE
                                | EventMask::BUTTON_PRESS
                                | EventMask::BUTTON_RELEASE
                                | EventMask::ENTER_WINDOW
                                | EventMask::LEAVE_WINDOW
                                | EventMask::POINTER_MOTION
                                | EventMask::STRUCTURE_NOTIFY,
                        ),
                )?
                .check()?;
            connection.change_property8(
                PropMode::REPLACE,
                window,
                atoms.net_wm_name,
                atoms.utf8_string,
                title.as_bytes(),
            )?;
            connection.change_property8(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                title.as_bytes(),
            )?;
            // ICCCM's WM_HINTS: the input flag and the input field.
            connection.change_property32(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_HINTS,
                AtomEnum::WM_HINTS,
                &[
                    1,
                    u32::from(matches!(model, InputModel::Passive | InputModel::Local)),
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                    0,
                ],
            )?;
            if matches!(model, InputModel::Local | InputModel::Global) {
                connection.change_property32(
                    PropMode::REPLACE,
                    window,
                    atoms.wm_protocols,
                    AtomEnum::ATOM,
                    &[atoms.wm_take_focus],
                )?;
            }
            if let Some(parent) = parent {
                connection.change_property32(
                    PropMode::REPLACE,
                    window,
                    atoms.wm_transient_for,
                    AtomEnum::WINDOW,
                    &[parent],
                )?;
            }
            Ok(window)
        })
    }

    /// Models a Wine game window of `class` and `title`: `outer` holds a top-left drawing child of
    /// `picture` size with `WM_NORMAL_HINTS` fixed to `picture`, leaving the rest of `outer`
    /// undrawn. Returns `(outer, child)` once on screen.
    pub(super) fn create_fixed_picture_window(
        &mut self,
        session: &mut HeadlessSession,
        title: &str,
        class: &str,
        outer: (u16, u16),
        picture: (u16, u16),
    ) -> (Window, Window) {
        let (root, atoms) = (self.root, self.atoms);
        let windows = session.x_call(self, "a fixed-picture window", |connection| {
            let window = connection.generate_id()?;
            connection
                .create_window(
                    COPY_DEPTH_FROM_PARENT,
                    window,
                    root,
                    0,
                    0,
                    outer.0,
                    outer.1,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    COPY_FROM_PARENT,
                    &CreateWindowAux::new().background_pixel(0).event_mask(
                        EventMask::FOCUS_CHANGE
                            | EventMask::BUTTON_PRESS
                            | EventMask::BUTTON_RELEASE
                            | EventMask::STRUCTURE_NOTIFY,
                    ),
                )?
                .check()?;
            let child = connection.generate_id()?;
            connection
                .create_window(
                    COPY_DEPTH_FROM_PARENT,
                    child,
                    window,
                    0,
                    0,
                    picture.0,
                    picture.1,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    COPY_FROM_PARENT,
                    &CreateWindowAux::new()
                        .background_pixel(0x00c0_6020)
                        .event_mask(
                            EventMask::BUTTON_PRESS
                                | EventMask::BUTTON_RELEASE
                                | EventMask::ENTER_WINDOW
                                | EventMask::LEAVE_WINDOW,
                        ),
                )?
                .check()?;
            for (property, kind) in [
                (atoms.net_wm_name, atoms.utf8_string),
                (AtomEnum::WM_NAME.into(), AtomEnum::STRING.into()),
            ] {
                connection.change_property8(
                    PropMode::REPLACE,
                    window,
                    property,
                    kind,
                    title.as_bytes(),
                )?;
            }
            connection.change_property8(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_CLASS,
                AtomEnum::STRING,
                format!("{class}\0{class}\0").as_bytes(),
            )?;
            connection.change_property32(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_HINTS,
                AtomEnum::WM_HINTS,
                &[1, 1, 0, 0, 0, 0, 0, 0, 0],
            )?;
            connection.change_property32(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_NORMAL_HINTS,
                AtomEnum::WM_SIZE_HINTS,
                &fixed_size_hints(picture),
            )?;
            connection.map_window(child)?.check()?;
            connection.map_window(window)?.check()?;
            Ok((window, child))
        });
        session.wait_for("the fixed-picture window to be on the desktop", |session| {
            placed(session, title)
        });
        windows
    }

    /// Mirrors a game resolution switch on a `Self::create_fixed_picture_window` pair: updates
    /// `WM_NORMAL_HINTS` to the new picture size, asks the WM for the new outer size, and resizes
    /// the drawing child.
    pub(super) fn switch_resolution(
        &mut self,
        session: &mut HeadlessSession,
        (window, child): (Window, Window),
        outer: (u16, u16),
        picture: (u16, u16),
    ) {
        session.x_call(self, "another resolution", |connection| {
            connection.change_property32(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_NORMAL_HINTS,
                AtomEnum::WM_SIZE_HINTS,
                &fixed_size_hints(picture),
            )?;
            connection.configure_window(
                window,
                &ConfigureWindowAux::new()
                    .width(u32::from(outer.0))
                    .height(u32::from(outer.1)),
            )?;
            connection
                .configure_window(
                    child,
                    &ConfigureWindowAux::new()
                        .width(u32::from(picture.0))
                        .height(u32::from(picture.1)),
                )?
                .check()?;
            Ok(())
        });
    }

    /// Creates an unmapped override-redirect window of `size` at `at` (server pixels), matching
    /// toolkit menus so no WM places, frames, or resizes it. Show it later with `XProbe::map`.
    pub(super) fn create_placed_window(
        &mut self,
        session: &mut HeadlessSession,
        at: (i16, i16),
        size: (u16, u16),
    ) -> Window {
        let root = self.root;
        session.x_call(self, "a window placed by its program", |connection| {
            let window = connection.generate_id()?;
            connection
                .create_window(
                    COPY_DEPTH_FROM_PARENT,
                    window,
                    root,
                    at.0,
                    at.1,
                    size.0,
                    size.1,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    COPY_FROM_PARENT,
                    &CreateWindowAux::new()
                        .override_redirect(1)
                        .background_pixel(0x00a0_40b0)
                        .event_mask(EventMask::STRUCTURE_NOTIFY),
                )?
                .check()?;
            Ok(window)
        })
    }

    /// Creates `count` unmapped top-level windows in one exchange that ends
    /// with a round trip, so the server has told the window manager of each
    /// before this returns.
    pub(super) fn create_unmapped_windows(
        &mut self,
        session: &mut HeadlessSession,
        count: usize,
    ) -> Vec<Window> {
        let root = self.root;
        session.x_call(self, "many unmapped windows", |connection| {
            let mut windows = Vec::with_capacity(count);
            for _ in 0..count {
                let window = connection.generate_id()?;
                connection.create_window(
                    COPY_DEPTH_FROM_PARENT,
                    window,
                    root,
                    0,
                    0,
                    10,
                    10,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    COPY_FROM_PARENT,
                    &CreateWindowAux::new(),
                )?;
                windows.push(window);
            }
            connection.get_input_focus()?.reply()?;
            Ok(windows)
        })
    }

    pub(super) fn destroy_all(&mut self, session: &mut HeadlessSession, windows: &[Window]) {
        session.x_call(self, "many windows destroyed", |connection| {
            for window in windows {
                connection.destroy_window(*window)?;
            }
            connection.get_input_focus()?.reply()?;
            Ok(())
        });
    }

    pub(super) fn viewable(&mut self, session: &mut HeadlessSession, window: Window) -> bool {
        session.x_call(self, "a window's map state", |connection| {
            Ok(connection.get_window_attributes(window)?.reply()?.map_state
                == smithay::reexports::x11rb::protocol::xproto::MapState::VIEWABLE)
        })
    }

    /// ICCCM's pair of state and icon window, absent on an unmanaged window.
    pub(super) fn wm_state(
        &mut self,
        session: &mut HeadlessSession,
        window: Window,
    ) -> Option<[u32; 2]> {
        let wm_state = self.atoms.wm_state;
        session.x_call(self, "a window's WM_STATE", |connection| {
            let property = connection
                .get_property(false, window, wm_state, AtomEnum::ANY, 0, 2)?
                .reply()?;
            if property.type_ == NONE {
                return Ok(None);
            }
            assert_eq!(property.type_, wm_state);
            assert_eq!(property.bytes_after, 0);
            let values = property
                .value32()
                .expect("32-bit WM_STATE")
                .collect::<Vec<_>>();
            Ok(Some(values.try_into().expect("state and icon window")))
        })
    }

    pub(super) fn has_wm_state(&mut self, session: &mut HeadlessSession, window: Window) -> bool {
        self.wm_state(session, window).is_some()
    }

    /// Shows `window`, as its program does, and returns once the server has
    /// told the program it is shown.
    pub(super) fn map(&mut self, session: &mut HeadlessSession, window: Window) {
        let mark = self.mark();
        session.x_call(self, "the window shown", |connection| {
            connection.map_window(window)?.check()?;
            Ok(())
        });
        session.x_wait(self, "the server to show the window", |_, probe| {
            probe.since(mark).contains(&XEvent::Map { window })
        });
    }

    pub(super) fn unmap(&mut self, session: &mut HeadlessSession, window: Window) {
        session.x_call(self, "the window hidden", |connection| {
            connection.unmap_window(window)?.check()?;
            Ok(())
        });
    }

    /// Returns `(x, y, width, height)` in server pixels via root coordinate translation rather than
    /// reading the window's own coordinates, so a window inside a WM frame still reports its screen
    /// position.
    pub(super) fn root_rectangle(
        &mut self,
        session: &mut HeadlessSession,
        window: Window,
    ) -> (i32, i32, u32, u32) {
        let root = self.root;
        session.x_call(self, "where the window stands", |connection| {
            let translated = connection
                .translate_coordinates(window, root, 0, 0)?
                .reply()?;
            let geometry = connection.get_geometry(window)?.reply()?;
            Ok((
                i32::from(translated.dst_x),
                i32::from(translated.dst_y),
                u32::from(geometry.width),
                u32::from(geometry.height),
            ))
        })
    }

    /// Wait before moving the pointer so Xwayland does not map pointer coords against pre-move
    /// geometry.
    pub(super) fn await_placed_on_server(
        &mut self,
        session: &mut HeadlessSession,
        window: Window,
        id: u64,
    ) {
        let display = self.display;
        let scale = session
            .runtime
            .wayland
            .xwayland
            .iter()
            .find(|instance| instance.display_number == display)
            .expect("the program's X server")
            .device_scale;
        let scale = i32::try_from(scale).expect("a device scale fits i32");
        let client = session.client_rectangle(id);
        let size = |logical: i32| u32::try_from(logical * scale).expect("a positive size");
        let placed = (
            client.x * scale,
            client.y * scale,
            size(client.width),
            size(client.height),
        );
        session.x_wait(
            self,
            "the X server to hold the window where the desktop placed it",
            |session, program| program.root_rectangle(session, window) == placed,
        );
    }

    pub(super) fn primary_output(&mut self, session: &mut HeadlessSession) -> Option<String> {
        let root = self.root;
        session.x_call(self, "the XRandR primary output", |connection| {
            let output = connection.randr_get_output_primary(root)?.reply()?.output;
            if output == NONE {
                return Ok(None);
            }
            let resources = connection
                .randr_get_screen_resources_current(root)?
                .reply()?;
            let info = connection
                .randr_get_output_info(output, resources.config_timestamp)?
                .reply()?;
            Ok(Some(String::from_utf8_lossy(&info.name).into_owned()))
        })
    }

    /// Whether the X server places the pointer inside `window`, which is when
    /// it shows `window`'s cursor. It learns where the pointer is from the
    /// desktop in its own time, between the requests of its own clients.
    pub(super) fn pointer_inside(&mut self, session: &mut HeadlessSession, window: Window) -> bool {
        session.x_call(self, "where the pointer is", move |connection| {
            let pointer = connection.query_pointer(window)?.reply()?;
            let size = connection.get_geometry(window)?.reply()?;
            Ok(pointer.same_screen
                && (0..i32::from(size.width)).contains(&i32::from(pointer.win_x))
                && (0..i32::from(size.height)).contains(&i32::from(pointer.win_y)))
        })
    }

    /// Sets a 16x16 `colour` (`0xRRGGBB`) cursor with a centered hotspot on `window`. When `name`
    /// is given, names it via XFixes like an Xcursor-loaded themed cursor instead of an unnamed
    /// pixel-only cursor.
    pub(super) fn define_cursor(
        &mut self,
        session: &mut HeadlessSession,
        window: Window,
        colour: u32,
        name: Option<&str>,
    ) {
        let root = self.root;
        session.x_call(self, "a cursor of the window's own", |connection| {
            let shape = connection.generate_id()?;
            connection.create_pixmap(1, shape, root, 16, 16)?.check()?;
            let gc = connection.generate_id()?;
            connection.create_gc(gc, shape, &CreateGCAux::new().foreground(1))?;
            connection.poly_fill_rectangle(
                shape,
                gc,
                &[Rectangle {
                    x: 0,
                    y: 0,
                    width: 16,
                    height: 16,
                }],
            )?;
            connection.free_gc(gc)?;
            // X states a colour's channels in sixteen bits.
            let channel = |shift: u32| u16::try_from((colour >> shift) & 0xff).unwrap_or(0) * 257;
            let cursor = connection.generate_id()?;
            connection
                .create_cursor(
                    cursor,
                    shape,
                    shape,
                    channel(16),
                    channel(8),
                    channel(0),
                    0,
                    0,
                    0,
                    7,
                    7,
                )?
                .check()?;
            connection.free_pixmap(shape)?;
            if let Some(name) = name {
                connection.xfixes_query_version(5, 0)?.reply()?;
                connection
                    .xfixes_set_cursor_name(cursor, name.as_bytes())?
                    .check()?;
            }
            connection
                .change_window_attributes(window, &ChangeWindowAttributesAux::new().cursor(cursor))?
                .check()?;
            connection.free_cursor(cursor)?.check()?;
            Ok(())
        });
    }

    /// Copies: this program takes the clipboard with `window`, offering each
    /// of `representations` (a media type and its bytes), and answers every
    /// read of it from then on, as `xclip -selection clipboard -i` does.
    pub(super) fn copy(
        &mut self,
        session: &mut HeadlessSession,
        representations: &[(&str, &[u8])],
    ) {
        let window = self.selection_window(session);
        let clipboard = self.atoms.clipboard;
        let names = representations
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .collect::<Vec<_>>();
        let atoms = session.x_call(self, "the clipboard's media types", move |connection| {
            names
                .iter()
                .map(|name| {
                    Ok(connection
                        .intern_atom(false, name.as_bytes())?
                        .reply()?
                        .atom)
                })
                .collect::<Result<Vec<_>>>()
        });
        // Held before the clipboard is taken: the desktop asks what it holds
        // the moment it does, and may ask while the taking is answered.
        self.held = Some(HeldSelection {
            representations: atoms
                .into_iter()
                .zip(representations.iter().map(|(_, bytes)| bytes.to_vec()))
                .collect(),
        });
        session.x_call(self, "the clipboard taken", move |connection| {
            connection
                .set_selection_owner(window, clipboard, CURRENT_TIME)?
                .check()?;
            let owner = connection.get_selection_owner(clipboard)?.reply()?.owner;
            ensure!(
                owner == window,
                "the X server gave the clipboard to {owner}"
            );
            Ok(())
        });
    }

    /// Explicitly withdraws this client's current clipboard, unlike closing
    /// its X connection. The server's XFixes reason must preserve that intent.
    pub(super) fn clear_copy(&mut self, session: &mut HeadlessSession) {
        let clipboard = self.atoms.clipboard;
        session.x_call(
            self,
            "the clipboard explicitly cleared",
            move |connection| {
                connection
                    .set_selection_owner(smithay::reexports::x11rb::NONE, clipboard, CURRENT_TIME)?
                    .check()?;
                Ok(())
            },
        );
        self.held = None;
    }

    /// Requests the clipboard as `target` (or `TARGETS` for the format list), returning `None` if
    /// refused. Runs `serve` while awaiting the reply so the Wayland or other-X-server clipboard
    /// owner can answer.
    pub(super) fn paste(
        &mut self,
        session: &mut HeadlessSession,
        target: &str,
        mut serve: impl FnMut(&mut HeadlessSession),
    ) -> Option<Vec<u8>> {
        // Use a fresh requestor per paste so late cancellation or refusal of an older transfer
        // cannot collide.
        let window = self.create_selection_window(session);
        let (clipboard, paste) = (self.atoms.clipboard, self.atoms.paste);
        let target = target.to_owned();
        // Marked before asking: a refusal, or a copy the desktop holds
        // itself, can be answered while the asking is.
        let mark = self.mark();
        let target = session.x_call(self, "the clipboard asked for", move |connection| {
            let target = connection
                .intern_atom(false, target.as_bytes())?
                .reply()?
                .atom;
            connection
                .convert_selection(window, clipboard, target, paste, CURRENT_TIME)?
                .check()?;
            Ok(target)
        });
        let mut answer = None;
        session.x_wait(self, "the clipboard's answer", |session, probe| {
            serve(session);
            answer = probe.since(mark).iter().find_map(|event| match event {
                XEvent::SelectionNotify {
                    requestor,
                    target: answered,
                    property,
                } if *requestor == window && *answered == target => Some(*property),
                _ => None,
            });
            answer.is_some()
        });
        let Some(property) = answer.flatten() else {
            self.destroy(session, window);
            return None;
        };
        let targets = self.atoms.targets;
        let bytes = session.x_call(self, "what was pasted", move |connection| {
            let reply = connection
                .get_property(true, window, property, AtomEnum::ANY, 0, u32::MAX / 4)?
                .reply()?;
            if target != targets {
                return Ok(reply.value);
            }
            let mut names = Vec::new();
            for atom in reply.value32().into_iter().flatten() {
                let name = connection.get_atom_name(atom)?.reply()?.name;
                names.push(String::from_utf8_lossy(&name).into_owned());
            }
            Ok(names.join("\n").into_bytes())
        });
        self.destroy(session, window);
        Some(bytes)
    }

    /// The atoms the server names each of `names` with, all asked for
    /// before any answer is read.
    pub(super) fn intern_all(
        &mut self,
        session: &mut HeadlessSession,
        names: &[&str],
    ) -> Vec<Atom> {
        let names = names
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>();
        session.x_call(self, "atoms", move |connection| {
            let cookies = names
                .iter()
                .map(|name| connection.intern_atom(false, name.as_bytes()))
                .collect::<Result<Vec<_>, _>>()?;
            cookies
                .into_iter()
                .map(|cookie| Ok(cookie.reply()?.atom))
                .collect()
        })
    }

    pub(super) fn existing_windows(
        &mut self,
        session: &mut HeadlessSession,
        windows: &[Window],
    ) -> usize {
        let windows = windows.to_vec();
        session.x_call(self, "the windows still there", move |connection| {
            let cookies = windows
                .iter()
                .map(|window| connection.get_window_attributes(*window))
                .collect::<Result<Vec<_>, _>>()?;
            let mut existing = 0;
            for cookie in cookies {
                match cookie.reply() {
                    Ok(_) => existing += 1,
                    Err(ReplyError::X11Error(_)) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            Ok(existing)
        })
    }

    pub(super) fn holds_clipboard(&mut self, session: &mut HeadlessSession) -> bool {
        let Some(window) = self.selection_window else {
            return false;
        };
        let clipboard = self.atoms.clipboard;
        session.x_call(self, "the clipboard's owner", move |connection| {
            Ok(connection.get_selection_owner(clipboard)?.reply()?.owner == window)
        })
    }

    /// Subscribes to XFixes `SetSelectionOwnerNotify` events on `CLIPBOARD`,
    /// recording each one as [`XEvent::ClipboardOwnerChanged`].
    pub(super) fn watch_clipboard_owner(&mut self, session: &mut HeadlessSession) {
        let window = self.create_selection_window(session);
        let clipboard = self.atoms.clipboard;
        session.x_call(self, "the clipboard owner watch", move |connection| {
            connection.xfixes_query_version(5, 0)?.reply()?;
            connection
                .xfixes_select_selection_input(
                    window,
                    clipboard,
                    SelectionEventMask::SET_SELECTION_OWNER,
                )?
                .check()?;
            Ok(())
        });
    }

    /// Waits until this server's `CLIPBOARD` is owned by a window that is
    /// neither `NONE` nor this probe's own selection window (that is, the
    /// window manager's offer).
    pub(super) fn wait_for_offered_clipboard(&mut self, session: &mut HeadlessSession) {
        let own = self.selection_window;
        let clipboard = self.atoms.clipboard;
        session.x_wait(
            self,
            "the window manager to own this server's clipboard",
            |session, probe| {
                let owner = session.x_call(probe, "the clipboard's owner", move |connection| {
                    Ok(connection.get_selection_owner(clipboard)?.reply()?.owner)
                });
                owner != NONE && Some(owner) != own
            },
        );
    }

    /// Waits until a `TARGETS` read on this server's `CLIPBOARD` lists `form`.
    pub(super) fn wait_for_offered_form(&mut self, session: &mut HeadlessSession, form: &str) {
        session.x_wait(
            self,
            &format!("this server's clipboard to offer {form}"),
            |session, probe| {
                probe
                    .paste(session, "TARGETS", |_| {})
                    .is_some_and(|targets| {
                        String::from_utf8_lossy(&targets)
                            .lines()
                            .any(|line| line == form)
                    })
            },
        );
    }

    /// The unmapped window this program owns the clipboard with, made the
    /// first time it needs one: no window manager ever manages it.
    fn selection_window(&mut self, session: &mut HeadlessSession) -> Window {
        if let Some(window) = self.selection_window {
            return window;
        }
        let window = self.create_selection_window(session);
        self.selection_window = Some(window);
        window
    }

    fn create_selection_window(&mut self, session: &mut HeadlessSession) -> Window {
        let root = self.root;
        self.create_selection_window_in(session, root)
    }

    fn create_selection_window_in(
        &mut self,
        session: &mut HeadlessSession,
        parent: Window,
    ) -> Window {
        session.x_call(self, "a window to copy or paste with", |connection| {
            let window = connection.generate_id()?;
            connection
                .create_window(
                    COPY_DEPTH_FROM_PARENT,
                    window,
                    parent,
                    0,
                    0,
                    1,
                    1,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    COPY_FROM_PARENT,
                    &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
                )?
                .check()?;
            Ok(window)
        })
    }

    /// Destroys `window` and waits until the broker releases it too. Server confirmation alone
    /// completes before the XWM is told, so pressing whatever it uncovered would otherwise hit the
    /// destroyed window.
    pub(super) fn destroy(&mut self, session: &mut HeadlessSession, window: Window) {
        session.x_call(self, "the window destroyed", |connection| {
            connection.destroy_window(window)?.check()?;
            Ok(())
        });
        // Window numbers are each server's own, so another server's window
        // may carry this one's.
        let display = self.display;
        session.x_wait(
            self,
            "the broker to let the destroyed window go",
            |session, _| {
                let wayland = &session.runtime.wayland;
                !wayland.windows.iter().any(|record| {
                    record.mapped
                        && record.shell.alive()
                        && matches!(&record.shell, WindowShell::X11(surface)
                        if surface.window_id() == window
                            && surface
                                .xwm_id()
                                .and_then(|xwm| wayland.xwayland_display_number(xwm))
                                == Some(display))
                })
            },
        );
    }

    pub(super) fn send_non_utf8_client_message(
        &mut self,
        session: &mut HeadlessSession,
        window: Window,
    ) {
        let root = self.root;
        session.x_call(
            self,
            "a client message with arbitrary atom bytes",
            |connection| {
                let atom = connection.intern_atom(false, b"probe-\xff")?.reply()?.atom;
                connection
                    .send_event(
                        false,
                        root,
                        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                        ClientMessageEvent::new(32, window, atom, [0; 5]),
                    )?
                    .check()?;
                Ok(())
            },
        );
    }

    pub(super) fn send_raw_client_message(
        &mut self,
        session: &mut HeadlessSession,
        window: Window,
        atom: u32,
    ) {
        self.send_client_message_data(session, window, atom, [0; 5]);
    }

    /// The server's root window id.
    pub(super) fn root(&self) -> Window {
        self.root
    }

    /// Sends a format-32 client message carrying `data` to the root with
    /// `SubstructureRedirect | SubstructureNotify` and checks the request.
    pub(super) fn send_client_message_data(
        &mut self,
        session: &mut HeadlessSession,
        window: Window,
        atom: u32,
        data: [u32; 5],
    ) {
        let root = self.root;
        session.x_call(self, "a client message to the root", |connection| {
            connection
                .send_event(
                    false,
                    root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    ClientMessageEvent::new(32, window, atom, data),
                )?
                .check()?;
            Ok(())
        });
    }

    /// Sends a raw 32-byte X11 event to the root with
    /// `SubstructureRedirect | SubstructureNotify` and checks the request.
    pub(super) fn send_raw_event_to_root(
        &mut self,
        session: &mut HeadlessSession,
        event: [u8; 32],
    ) {
        let root = self.root;
        session.x_call(self, "a raw event to the root", move |connection| {
            connection
                .send_event(
                    false,
                    root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    event,
                )?
                .check()?;
            Ok(())
        });
    }

    /// The window manager's reparented frame for `window`, read from `QueryTree`.
    pub(super) fn window_frame(&mut self, session: &mut HeadlessSession, window: Window) -> Window {
        session.x_call(self, "the window's parent frame", move |connection| {
            Ok(connection.query_tree(window)?.reply()?.parent)
        })
    }

    /// Reads the root window's `_NET_CLIENT_LIST` property.
    pub(super) fn net_client_list(&mut self, session: &mut HeadlessSession) -> Vec<Window> {
        let root = self.root;
        session.x_call(self, "_NET_CLIENT_LIST", move |connection| {
            let atom = connection
                .intern_atom(false, b"_NET_CLIENT_LIST")?
                .reply()?
                .atom;
            let reply = connection
                .get_property(false, root, atom, AtomEnum::WINDOW, 0, u32::MAX / 4)?
                .reply()?;
            Ok(reply.value32().into_iter().flatten().collect())
        })
    }

    /// Creates an unmapped child window inside `parent`.
    pub(super) fn create_unmapped_child(
        &mut self,
        session: &mut HeadlessSession,
        parent: Window,
    ) -> Window {
        session.x_call(self, "an unmapped child window", move |connection| {
            let child = connection.generate_id()?;
            connection
                .create_window(
                    COPY_DEPTH_FROM_PARENT,
                    child,
                    parent,
                    0,
                    0,
                    10,
                    10,
                    0,
                    WindowClass::INPUT_OUTPUT,
                    COPY_FROM_PARENT,
                    &CreateWindowAux::new(),
                )?
                .check()?;
            Ok(child)
        })
    }

    /// Sends `count` client messages of `atom` to the root and flushes
    /// directly without turning the headless session, so the broker's loop
    /// handles none of them while the flood arrives. Stops cleanly if the
    /// broker ends the flooding X server while writes are still in flight.
    pub(super) fn flood_client_messages_without_turning(
        &self,
        window: Window,
        atom: Atom,
        count: usize,
    ) {
        let peer_closed = |err: &ConnectionError| {
            matches!(
                err,
                ConnectionError::IoError(io)
                    if matches!(
                        io.kind(),
                        std::io::ErrorKind::BrokenPipe
                            | std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::UnexpectedEof
                    )
            )
        };
        let event = ClientMessageEvent::new(32, window, atom, [0; 5]);
        for _ in 0..count {
            if let Err(err) = self.connection.send_event(
                false,
                self.root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                event,
            ) {
                if peer_closed(&err) {
                    return;
                }
                panic!("queue flood client message: {err:?}");
            }
        }
        if let Err(err) = self.connection.flush() {
            if !peer_closed(&err) {
                panic!("flush flood client messages: {err:?}");
            }
        }
    }

    /// Writes `count` distinct titles to both `WM_NAME` and `_NET_WM_NAME` on
    /// `window` and flushes directly without turning the headless session.
    pub(super) fn flood_titles_without_turning(&self, window: Window, count: usize) {
        for index in 0..count {
            let title = format!("Flood title {index}");
            self.connection
                .change_property8(
                    PropMode::REPLACE,
                    window,
                    AtomEnum::WM_NAME,
                    AtomEnum::STRING,
                    title.as_bytes(),
                )
                .expect("queue WM_NAME title change");
            self.connection
                .change_property8(
                    PropMode::REPLACE,
                    window,
                    self.atoms.net_wm_name,
                    self.atoms.utf8_string,
                    title.as_bytes(),
                )
                .expect("queue _NET_WM_NAME title change");
        }
        self.connection.flush().expect("flush title changes");
    }

    pub(super) fn intern_message_atom(&mut self, session: &mut HeadlessSession) -> u32 {
        session.x_call(self, "an unrecognized but defined atom", |connection| {
            Ok(connection
                .intern_atom(false, b"seeddesk-probe-unrecognized-message")?
                .reply()?
                .atom)
        })
    }

    /// Changes only ICCCM's urgency bit, preserving the client's input model
    /// and the rest of its WM_HINTS. The XWM receives a real PropertyNotify.
    pub(super) fn set_urgent(
        &mut self,
        session: &mut HeadlessSession,
        window: Window,
        urgent: bool,
    ) {
        session.x_call(self, "set the X window's urgency hint", move |connection| {
            let reply = connection
                .get_property(false, window, AtomEnum::WM_HINTS, AtomEnum::WM_HINTS, 0, 9)?
                .reply()?;
            let mut hints = reply
                .value32()
                .map(|values| values.collect::<Vec<_>>())
                .unwrap_or_default();
            hints.resize(9, 0);
            if urgent {
                hints[0] |= 1 << 8;
            } else {
                hints[0] &= !(1 << 8);
            }
            connection
                .change_property32(
                    PropMode::REPLACE,
                    window,
                    AtomEnum::WM_HINTS,
                    AtomEnum::WM_HINTS,
                    &hints,
                )?
                .check()?;
            Ok(())
        });
    }

    pub(super) fn request_fullscreen(&mut self, session: &mut HeadlessSession, window: Window) {
        self.set_fullscreen(session, window, true);
    }

    /// The message XIconifyWindow sends to the root, requesting IconicState.
    pub(super) fn request_minimize(&mut self, session: &mut HeadlessSession, window: Window) {
        let (root, atom) = (self.root, self.atoms.wm_change_state);
        session.x_call(self, "an X11 minimization request", |connection| {
            connection
                .send_event(
                    false,
                    root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    ClientMessageEvent::new(32, window, atom, [3, 0, 0, 0, 0]),
                )?
                .check()?;
            Ok(())
        });
    }

    pub(super) fn set_fullscreen(
        &mut self,
        session: &mut HeadlessSession,
        window: Window,
        fullscreen: bool,
    ) {
        let (root, atoms) = (self.root, self.atoms);
        session.x_call(self, "the whole display", |connection| {
            connection
                .send_event(
                    false,
                    root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    ClientMessageEvent::new(
                        32,
                        window,
                        atoms.net_wm_state,
                        [
                            u32::from(fullscreen),
                            atoms.net_wm_state_fullscreen,
                            0,
                            1,
                            0,
                        ],
                    ),
                )?
                .check()?;
            Ok(())
        });
    }

    pub(super) fn drawing_window(
        &mut self,
        session: &mut HeadlessSession,
        parent: Window,
    ) -> Window {
        session.x_call(self, "a drawing window", |connection| {
            let child = connection.generate_id()?;
            let size = connection.get_geometry(parent)?.reply()?;
            connection.create_window(
                COPY_DEPTH_FROM_PARENT,
                child,
                parent,
                0,
                0,
                size.width,
                size.height,
                0,
                WindowClass::INPUT_OUTPUT,
                COPY_FROM_PARENT,
                &CreateWindowAux::new().background_pixel(0).event_mask(
                    EventMask::BUTTON_PRESS
                        | EventMask::BUTTON_RELEASE
                        | EventMask::POINTER_MOTION
                        | EventMask::ENTER_WINDOW
                        | EventMask::LEAVE_WINDOW,
                ),
            )?;
            connection.map_window(child)?.check()?;
            Ok(child)
        })
    }

    pub(super) fn resize_drawing(
        &mut self,
        session: &mut HeadlessSession,
        child: Window,
        size: (u32, u32),
    ) {
        session.x_call(self, "resize the drawing window", |connection| {
            connection
                .configure_window(
                    child,
                    &ConfigureWindowAux::new().width(size.0).height(size.1),
                )?
                .check()?;
            Ok(())
        });
    }

    pub(super) fn take_focus(&mut self, session: &mut HeadlessSession, window: Window) {
        session.x_call(self, "set the client's own input focus", |connection| {
            connection
                .set_input_focus(InputFocus::NONE, window, CURRENT_TIME)?
                .check()?;
            Ok(())
        });
    }

    /// X round-trips do not fence the WM; wait for the WM to process a fresh title instead.
    pub(super) fn sync_manager(&mut self, session: &mut HeadlessSession, window: Window, id: u64) {
        let atoms = self.atoms;
        let title = session.x_call(self, "a fresh window title", |connection| {
            let sequence = connection.no_operation()?.sequence_number();
            let title = format!("X event barrier {sequence}");
            connection
                .change_property8(
                    PropMode::REPLACE,
                    window,
                    atoms.net_wm_name,
                    atoms.utf8_string,
                    title.as_bytes(),
                )?
                .check()?;
            Ok(title)
        });
        session.wait_for("the X manager to read the fresh title", |session| {
            session.window_record(id).shell.title() == title
        });
        self.sync(session);
    }

    pub(super) fn watch_activation(&mut self, session: &mut HeadlessSession) {
        let root = self.root;
        session.x_call(self, "watch the active window", |connection| {
            connection
                .change_window_attributes(
                    root,
                    &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
                )?
                .check()?;
            Ok(())
        });
    }

    pub(super) fn active_window(&mut self, session: &mut HeadlessSession) -> Window {
        let (root, atom) = (self.root, self.atoms.net_active_window);
        session.x_call(self, "the active client on this X server", |connection| {
            let reply = connection
                .get_property(false, root, atom, AtomEnum::WINDOW, 0, 1)?
                .reply()?;
            assert_eq!(reply.type_, u32::from(AtomEnum::WINDOW));
            assert_eq!(
                (reply.format, reply.value_len, reply.bytes_after),
                (32, 1, 0)
            );
            let active = reply.value32().unwrap().next().unwrap();
            Ok(active)
        })
    }

    pub(super) fn request_monitors(
        &mut self,
        session: &mut HeadlessSession,
        window: Window,
        edges: [u32; 4],
    ) -> u16 {
        let root = self.root;
        session.x_call(self, "fullscreen monitor edges", |connection| {
            let atom = connection
                .intern_atom(false, b"_NET_WM_FULLSCREEN_MONITORS")?
                .reply()?
                .atom;
            let [top, bottom, left, right] = edges;
            let request = connection.send_event(
                false,
                root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                ClientMessageEvent::new(32, window, atom, [top, bottom, left, right, 1]),
            )?;
            let sequence = request.sequence_number() as u16;
            request.check()?;
            Ok(sequence)
        })
    }

    pub(super) fn state(&mut self, session: &mut HeadlessSession, window: Window) -> XWindowState {
        let atoms = self.atoms;
        session.x_call(self, "the window's state", |connection| {
            let focus = connection.get_input_focus()?.reply()?.focus;
            let state = connection
                .get_property(false, window, atoms.net_wm_state, AtomEnum::ATOM, 0, 64)?
                .reply()?;
            let values = state
                .value32()
                .map(Iterator::collect::<Vec<_>>)
                .unwrap_or_default();
            Ok(XWindowState {
                input_focus: focus == window,
                activated: values.contains(&atoms.net_wm_state_focused),
                fullscreen: values.contains(&atoms.net_wm_state_fullscreen),
                hidden: values.contains(&atoms.net_wm_state_hidden),
                maximized: values.contains(&atoms.net_wm_state_maximized_vert)
                    || values.contains(&atoms.net_wm_state_maximized_horz),
            })
        })
    }

    pub(super) fn key_held(&mut self, session: &mut HeadlessSession, keycode: u8) -> bool {
        let keys = session.x_call(self, "the keys held", |connection| {
            Ok(connection.query_keymap()?.reply()?.keys)
        });
        keys[usize::from(keycode / 8)] & (1 << (keycode % 8)) != 0
    }

    /// Fills `window` with `colour` (`0xRRGGBB`), as a program drawing a
    /// frame does.
    pub(super) fn fill(&mut self, session: &mut HeadlessSession, window: Window, colour: u32) {
        session.x_call(self, "a frame drawn", |connection| {
            let geometry = connection.get_geometry(window)?.reply()?;
            let gc = connection.generate_id()?;
            connection.create_gc(gc, window, &CreateGCAux::new().foreground(colour))?;
            connection.poly_fill_rectangle(
                window,
                gc,
                &[Rectangle {
                    x: 0,
                    y: 0,
                    width: geometry.width,
                    height: geometry.height,
                }],
            )?;
            connection.free_gc(gc)?.check()?;
            Ok(())
        });
    }

    /// The server's own stacking order of `windows`, bottom to top: the
    /// order of the frames the window manager put them in, among the root
    /// window's children, which is what the server's hit test walks.
    pub(super) fn stacking(
        &mut self,
        session: &mut HeadlessSession,
        windows: &[Window],
    ) -> Vec<Window> {
        let root = self.root;
        let windows = windows.to_vec();
        session.x_call(self, "the server's stacking order", move |connection| {
            let mut frames = Vec::new();
            for window in &windows {
                // A managed window stands in the frame its window manager
                // reparented it into, which is the root's child.
                let mut standing = *window;
                loop {
                    let parent = connection.query_tree(standing)?.reply()?.parent;
                    if parent == root {
                        break;
                    }
                    standing = parent;
                }
                frames.push((standing, *window));
            }
            let children = connection.query_tree(root)?.reply()?.children;
            Ok(children
                .into_iter()
                .filter_map(|child| {
                    frames
                        .iter()
                        .find(|(frame, _)| *frame == child)
                        .map(|(_, window)| *window)
                })
                .collect())
        })
    }

    /// The name the window manager gives itself, on the window it publishes
    /// as its own (`_NET_SUPPORTING_WM_CHECK`).
    pub(super) fn window_manager_name(&mut self, session: &mut HeadlessSession) -> String {
        let (root, atoms) = (self.root, self.atoms);
        session.x_call(self, "the window manager's name", |connection| {
            let check = connection
                .get_property(
                    false,
                    root,
                    atoms.net_supporting_wm_check,
                    AtomEnum::WINDOW,
                    0,
                    1,
                )?
                .reply()?
                .value32()
                .and_then(|mut values| values.next())
                .context("the window manager published no window of its own")?;
            let name = connection
                .get_property(false, check, atoms.net_wm_name, atoms.utf8_string, 0, 256)?
                .reply()?;
            Ok(String::from_utf8_lossy(&name.value).into_owned())
        })
    }

    /// The X resource database the server's root window carries
    /// (`RESOURCE_MANAGER`), as the text Xlib parses when a client connects.
    pub(super) fn resource_database(&mut self, session: &mut HeadlessSession) -> String {
        let root = self.root;
        session.x_call(self, "the X resource database", |connection| {
            let database = connection
                .get_property(
                    false,
                    root,
                    AtomEnum::RESOURCE_MANAGER,
                    AtomEnum::STRING,
                    0,
                    u32::MAX / 4,
                )?
                .reply()?;
            Ok(String::from_utf8_lossy(&database.value).into_owned())
        })
    }

    /// A round trip with the server, after which every event it had sent
    /// this client is recorded.
    pub(super) fn sync(&mut self, session: &mut HeadlessSession) {
        session.x_call(self, "a round trip", |connection| {
            connection.get_input_focus()?.reply()?;
            Ok(())
        });
    }

    pub(super) fn mark(&self) -> usize {
        self.events.len()
    }

    pub(super) fn since(&self, mark: usize) -> &[XEvent] {
        &self.events[mark..]
    }

    /// Records every event already read from the server, and takes the
    /// keyboard when the window manager offers it.
    fn record(&mut self) {
        let connection = Arc::clone(&self.connection);
        loop {
            let event = connection
                .poll_for_event()
                .unwrap_or_else(|error| panic!("the X client lost its server: {error}"));
            let Some(event) = event else {
                break;
            };
            if let Event::ConfigureNotify(event) = &event {
                self.configures.push(XConfigure {
                    window: event.window,
                    by_manager: event.response_type & 0x80 != 0,
                    rectangle: (
                        event.x.into(),
                        event.y.into(),
                        event.width.into(),
                        event.height.into(),
                    ),
                });
            }
            let recorded = match event {
                Event::FocusIn(event) => XEvent::FocusIn {
                    window: event.event,
                },
                Event::FocusOut(event) => XEvent::FocusOut {
                    window: event.event,
                },
                Event::KeyPress(event) => XEvent::KeyPress {
                    window: event.event,
                    keycode: event.detail,
                    state: u16::from(event.state),
                },
                Event::KeyRelease(event) => XEvent::KeyRelease {
                    window: event.event,
                    keycode: event.detail,
                    state: u16::from(event.state),
                },
                Event::ButtonPress(event) => XEvent::ButtonPress {
                    window: event.event,
                    button: event.detail,
                    at: (event.event_x, event.event_y),
                },
                Event::ButtonRelease(event) => XEvent::ButtonRelease {
                    window: event.event,
                    button: event.detail,
                    at: (event.event_x, event.event_y),
                },
                Event::ConfigureNotify(event) if event.response_type & 0x80 != 0 => {
                    assert_eq!(event.event, event.window);
                    assert!(!event.override_redirect);
                    assert_eq!(event.border_width, 0);
                    XEvent::Configured {
                        window: event.window,
                        sequence: event.sequence,
                        rectangle: (
                            event.x.into(),
                            event.y.into(),
                            event.width.into(),
                            event.height.into(),
                        ),
                    }
                }
                Event::MapNotify(event) => XEvent::Map {
                    window: event.window,
                },
                Event::ReparentNotify(event) => XEvent::Reparent {
                    window: event.window,
                },
                Event::SelectionNotify(event) => XEvent::SelectionNotify {
                    requestor: event.requestor,
                    target: event.target,
                    property: (event.property != NONE).then_some(event.property),
                },
                Event::XfixesSelectionNotify(event)
                    if event.selection == self.atoms.clipboard
                        && event.subtype == xfixes::SelectionEvent::SET_SELECTION_OWNER =>
                {
                    XEvent::ClipboardOwnerChanged { owner: event.owner }
                }
                Event::SelectionRequest(event) => {
                    if event.target != self.atoms.targets {
                        self.data_requestors.push(event.requestor);
                    }
                    if self.hold_targets && event.target == self.atoms.targets {
                        self.target_requests.push(event);
                    } else if self.silent && event.target != self.atoms.targets {
                        // Never answered: the reader waits for ever.
                    } else {
                        self.answer_selection_request(event);
                    }
                    continue;
                }
                Event::PropertyNotify(event)
                    if event.window == self.root && event.atom == self.atoms.net_active_window =>
                {
                    XEvent::ActiveWindowChanged
                }
                Event::PropertyNotify(event) if event.atom == self.atoms.wm_state => {
                    XEvent::WmStateChanged {
                        window: event.window,
                    }
                }
                Event::PropertyNotify(event) if event.state == Property::DELETE => {
                    if let Some(index) =
                        self.transfers
                            .iter()
                            .position(|(window, property, _, _, _)| {
                                *window == event.window && *property == event.atom
                            })
                    {
                        let (window, property, atom, bytes, offset) = &mut self.transfers[index];
                        let end = (*offset + self.incr_chunk).min(bytes.len());
                        self.connection
                            .change_property8(
                                PropMode::REPLACE,
                                *window,
                                *property,
                                *atom,
                                &bytes[*offset..end],
                            )
                            .unwrap();
                        let done = *offset == bytes.len();
                        *offset = end;
                        if done {
                            self.transfers.remove(index);
                        }
                        self.connection.flush().unwrap();
                    }
                    continue;
                }
                Event::EnterNotify(event) => XEvent::Enter {
                    window: event.event,
                },
                Event::LeaveNotify(event) => XEvent::Leave {
                    window: event.event,
                },
                Event::MotionNotify(event) => XEvent::Motion {
                    window: event.event,
                    at: (event.event_x, event.event_y),
                },
                Event::ClientMessage(event)
                    if event.type_ == self.atoms.wm_protocols
                        && event.data.as_data32()[0] == self.atoms.wm_take_focus =>
                {
                    // ICCCM's answer: take the keyboard, at the time the
                    // offer was made.
                    let time = event.data.as_data32()[1];
                    if self.accept_focus {
                        connection
                            .set_input_focus(InputFocus::NONE, event.window, time)
                            .and_then(|_| connection.flush())
                            .unwrap_or_else(|error| {
                                panic!("the X client lost its server: {error}")
                            });
                    }
                    XEvent::TakeFocus {
                        window: event.window,
                    }
                }
                Event::ClientMessage(event) => XEvent::DragMessage {
                    type_: event.type_,
                    data: event.data.as_data32(),
                },
                Event::Error(error) => {
                    let transfers = self
                        .transfers
                        .iter()
                        .map(|(window, property, _, bytes, offset)| {
                            (*window, *property, bytes.len(), *offset)
                        })
                        .collect::<Vec<_>>();
                    panic!(
                        "the X server refused the X client: {error:?}; \
                         pending INCR transfers (window, property, length, sent): {transfers:?}"
                    );
                }
                _ => continue,
            };
            self.events.push(recorded);
        }
    }
}

impl XProbe {
    pub(super) fn start_incremental_paste(
        &mut self,
        session: &mut HeadlessSession,
        target: &str,
    ) -> Window {
        let window = self.create_selection_window(session);
        self.convert_incrementally(session, window, target);
        window
    }

    /// Like `XProbe::start_incremental_paste`, but uses a non-root child window so the WM
    /// (listening only on root's children) is never told it is destroyed.
    pub(super) fn start_incremental_paste_inside(
        &mut self,
        session: &mut HeadlessSession,
        target: &str,
    ) -> Window {
        let parent = self.create_selection_window(session);
        let window = self.create_selection_window_in(session, parent);
        self.convert_incrementally(session, window, target);
        window
    }

    fn convert_incrementally(
        &mut self,
        session: &mut HeadlessSession,
        window: Window,
        target: &str,
    ) {
        let clipboard = self.atoms.clipboard;
        let property = self.atoms.paste;
        let target = target.to_owned();
        session.x_call(self, "start a streaming paste", move |connection| {
            let target = connection
                .intern_atom(false, target.as_bytes())?
                .reply()?
                .atom;
            connection
                .convert_selection(window, clipboard, target, property, CURRENT_TIME)?
                .check()?;
            Ok(())
        });
    }
    pub(super) fn paste_property(
        &mut self,
        session: &mut HeadlessSession,
        window: Window,
        delete: bool,
    ) -> (bool, bool, Vec<u8>) {
        let property = self.atoms.paste;
        let incr = self.atoms.incr;
        session.x_call(
            self,
            "observe the streaming paste property",
            move |connection| {
                let reply = connection
                    .get_property(delete, window, property, AtomEnum::ANY, 0, u32::MAX / 4)?
                    .reply()?;
                Ok((reply.type_ != NONE, reply.type_ == incr, reply.value))
            },
        )
    }
}

/// Exact atoms and reply address of one controlled X11 source drag.
pub(super) struct XDrag {
    pub(super) owner: Window,
    pub(super) proxy: Window,
    pub(super) status: Atom,
    pub(super) finished: Atom,
    drop: Atom,
    leave: Atom,
    selection: Atom,
}
impl XProbe {
    pub(super) fn begin_drag(
        &mut self,
        session: &mut HeadlessSession,
        owner: Window,
        mime: &str,
        payload: &[u8],
    ) -> XDrag {
        let mime = mime.to_owned();
        let atoms = session.x_call(self, "the controlled drag's atoms", move |connection| {
            [
                "XdndAware",
                "XdndEnter",
                "XdndPosition",
                "XdndDrop",
                "XdndLeave",
                "XdndStatus",
                "XdndFinished",
                "XdndActionCopy",
                "XdndSelection",
                &mime,
            ]
            .iter()
            .map(|name| {
                Ok(connection
                    .intern_atom(false, name.as_bytes())?
                    .reply()?
                    .atom)
            })
            .collect::<Result<Vec<_>>>()
        });
        let selection = atoms[8];
        self.held_drag = Some(HeldSelection {
            representations: vec![(atoms[9], payload.to_vec())],
        });
        session.x_call(
            self,
            "the source takes its drag selection",
            move |connection| {
                connection
                    .set_selection_owner(owner, selection, CURRENT_TIME)?
                    .check()?;
                connection.flush()?;
                Ok(())
            },
        );
        let aware = atoms[0];
        let root = self.root;
        let mut proxy = NONE;
        session.x_wait(
            self,
            "the persistent bridge exposes the XDND proxy",
            |session, probe| {
                proxy = session.x_call(probe, "find the drag-only proxy", move |connection| {
                    for child in connection.query_tree(root)?.reply()?.children {
                        let attr = connection.get_window_attributes(child)?.reply()?;
                        if attr.class == WindowClass::INPUT_ONLY
                            && attr.map_state
                                == smithay::reexports::x11rb::protocol::xproto::MapState::VIEWABLE
                            && connection
                                .get_property(false, child, aware, AtomEnum::ATOM, 0, 1)?
                                .reply()?
                                .value32()
                                .is_some_and(|mut values| values.next().is_some())
                        {
                            return Ok(child);
                        }
                    }
                    Ok(NONE)
                });
                proxy != NONE
            },
        );
        let enter = atoms[1];
        let position = atoms[2];
        let mime = atoms[9];
        let copy = atoms[7];
        session.x_call(self, "the X source enters its bridge", move |connection| {
            connection.send_event(
                false,
                proxy,
                EventMask::NO_EVENT,
                ClientMessageEvent::new(32, proxy, enter, [owner, 5 << 24, mime, 0, 0]),
            )?;
            connection.send_event(
                false,
                proxy,
                EventMask::NO_EVENT,
                ClientMessageEvent::new(32, proxy, position, [owner, 0, 0, CURRENT_TIME, copy]),
            )?;
            connection.flush()?;
            Ok(())
        });
        XDrag {
            owner,
            proxy,
            status: atoms[5],
            finished: atoms[6],
            drop: atoms[3],
            leave: atoms[4],
            selection,
        }
    }

    pub(super) fn drop_drag(&mut self, session: &mut HeadlessSession, drag: &XDrag) {
        let (owner, proxy, type_) = (drag.owner, drag.proxy, drag.drop);
        session.x_call(
            self,
            "the source reports its real drop",
            move |connection| {
                connection.send_event(
                    false,
                    proxy,
                    EventMask::NO_EVENT,
                    ClientMessageEvent::new(32, proxy, type_, [owner, 0, CURRENT_TIME, 0, 0]),
                )?;
                connection.flush()?;
                Ok(())
            },
        );
    }

    pub(super) fn clear_drag(&mut self, session: &mut HeadlessSession, drag: &XDrag) {
        let (owner, proxy, type_, selection) = (drag.owner, drag.proxy, drag.leave, drag.selection);
        session.x_call(self, "the source retires its drag", move |connection| {
            connection.send_event(
                false,
                proxy,
                EventMask::NO_EVENT,
                ClientMessageEvent::new(32, proxy, type_, [owner, 0, 0, 0, 0]),
            )?;
            connection.set_selection_owner(NONE, selection, CURRENT_TIME)?;
            connection.flush()?;
            Ok(())
        });
        self.held_drag = None;
        session.x_wait(
            self,
            "the bridge retires its old source proxy",
            |session, probe| {
                session.x_call(probe, "the proxy's mapped state", move |connection| {
                    Ok(connection.get_window_attributes(proxy)?.reply()?.map_state
                        == smithay::reexports::x11rb::protocol::xproto::MapState::UNMAPPED)
                })
            },
        );
    }
}
