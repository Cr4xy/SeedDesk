//! Translates deliberate drags in both directions for one application's own
//! X server, retaining one bridge for the server's lifetime.
//!
//! A Wayland drag and an X11 drag are two different protocols, and neither
//! server speaks the other. Xwayland translates windows, input, and the
//! clipboard, but it has no drag-and-drop of its own at all: an X client is
//! simply never told that something is being carried over it. So a person
//! dragging a file out of the Wayland file manager and onto an X11 media
//! player watched the drop do nothing, however correct both halves were.
//!
//! This program is the translation. It runs as the desktop user, because each
//! application's X server accepts that user and refuses the broker — the same
//! reason and the same helper as the one that names the X window manager. It
//! is two ordinary clients at once: a Wayland client the broker hands the drag
//! to, and an X client of the one server it was started for, which offers that
//! same drag to the X windows on it under XDND. Nothing here is privileged and
//! nothing here decides policy: the broker decides which server a drag stands
//! over, and the X client decides whether to take it.
//!
//! The broker gives this process a Wayland connection that is already open,
//! and this process makes one surface on it. While a drag stands over one of
//! that server's windows, the broker names that surface as what the pointer is
//! over, with the surface's origin declared as the desktop's own — so the
//! positions the ordinary drag-and-drop machinery delivers here are already
//! desktop positions, and this process needs no other channel to follow the
//! pointer.
//!
//! The same process is the server's input method ([`input_method`]): the one
//! X client every program on the server can reach for composed text, and an
//! ordinary Wayland text field the broker hands the desktop's engine.

mod input_method;
mod origin;
mod xim;

pub use input_method::X_INPUT_METHOD_NAME;

use std::{
    io::{Read, Write},
    os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use smithay::reexports::x11rb::{
    connection::{Connection as _, RequestConnection as _},
    protocol::{
        xfixes::{ConnectionExt as _, SelectionEventMask},
        xproto::{
            Atom, AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _,
            CreateWindowAux, EventMask, PropMode, Property, PropertyNotifyEvent,
            SelectionNotifyEvent, SelectionRequestEvent, Window, WindowClass,
            SELECTION_NOTIFY_EVENT,
        },
        Event,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
    CURRENT_TIME, NONE,
};
use tracing::{info, warn};
use wayland_client::{
    backend::WaylandError,
    event_created_child,
    globals::{registry_queue_init, GlobalListContents},
    protocol::{
        wl_compositor::WlCompositor,
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::{DndAction, WlDataDeviceManager},
        wl_data_offer::{self, WlDataOffer},
        wl_data_source::{self, WlDataSource},
        wl_registry::WlRegistry,
        wl_seat::WlSeat,
        wl_surface::WlSurface,
    },
    Connection, Dispatch, Proxy, QueueHandle,
};

/// The argument that runs this binary as the bridge below instead of as the
/// broker. Only the broker ever passes it.
pub const X_DRAG_BRIDGE_ARGUMENT: &str = "--seeddesk-bridge-x-drag";

/// The newest XDND revision this bridge speaks. Every toolkit written since
/// 2003 answers version 5, and an older target is met at its own version.
const XDND_VERSION: u32 = 5;

/// How many types an `XdndEnter` message carries inline. A drag offering more
/// than this states the whole list in a property instead, which is what the
/// spare bit in the same message tells the target.
const XDND_INLINE_TYPES: usize = 3;

/// Maximum bytes per drag transfer; bounds memory growth from an X client request well above
/// typical file lists or text.
const MAX_TRANSFER_BYTES: usize = 32 * 1024 * 1024;

/// How long the source of a drag has to write what it offered once an X client
/// asks for it. Exceeding it answers the X client with nothing rather than
/// leaving it waiting for a reply that never comes.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(10);

/// How long an X client that took a drop has to say it is finished with it.
/// The Wayland source is held open until it does, so this bounds how long a
/// silent client can keep a finished drag standing.
const DROP_TIMEOUT: Duration = Duration::from_secs(30);
const DROP_FINISH: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.x_drag_drop_finish");
const SERVER_TIMESTAMP: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.x_drag_server_timestamp");
const SOURCE_READ: crate::clock::Watchdog =
    crate::clock::Watchdog::named("broker.x_drag_source_read");

/// How long one wait on either connection lasts before the deadlines above are
/// examined again.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How deep into the window tree the search for a drop target descends. A
/// toolkit nests a handful of windows at most; the bound exists so that a
/// cycle a broken client could leave behind cannot spin here forever.
const MAX_WINDOW_DEPTH: usize = 64;

smithay::reexports::x11rb::atom_manager! {
    XdndAtoms: XdndAtomsCookie {
        XdndAware,
        XdndProxy,
        XdndSelection,
        XdndEnter,
        XdndPosition,
        XdndStatus,
        XdndLeave,
        XdndDrop,
        XdndFinished,
        XdndTypeList,
        XdndActionList,
        INCR,
        _SEEDDESK_DRAG_DATA,
        XdndActionCopy,
        XdndActionMove,
        XdndActionLink,
        XdndActionAsk,
        TARGETS,
        _SEEDDESK_DRAG_TIME,
    }
}

/// Runs the X drag bridge until its Wayland connection closes; device_scale (X pixels per logical
/// desktop pixel) is passed explicitly because the broker already sets it for this server.
pub fn run_x_drag_bridge(display_number: u32, device_scale: u32) -> Result<()> {
    crate::diagnostics::initialize_helper();
    let connection = Connection::connect_to_env()
        .context("connect to the Wayland display the broker opened for this bridge")?;
    run_x_drag_bridge_connection(display_number, device_scale, connection)
}

#[cfg(test)]
pub(crate) fn run_x_drag_bridge_stream(
    display_number: u32,
    device_scale: u32,
    stream: std::os::unix::net::UnixStream,
) -> Result<()> {
    run_x_drag_bridge_connection(
        display_number,
        device_scale,
        Connection::from_socket(stream)?,
    )
}

fn run_x_drag_bridge_connection(
    display_number: u32,
    device_scale: u32,
    connection: Connection,
) -> Result<()> {
    let (globals, mut queue) =
        registry_queue_init::<Bridge>(&connection).context("read the Wayland display's globals")?;
    let handle = queue.handle();
    let compositor: WlCompositor = globals
        .bind(&handle, 1..=1, ())
        .context("bind wl_compositor")?;
    let seat: WlSeat = globals.bind(&handle, 1..=9, ()).context("bind wl_seat")?;
    let manager: WlDataDeviceManager = globals
        .bind(&handle, 3..=3, ())
        .context("bind wl_data_device_manager")?;
    // Create data device before surface: broker treats surface creation as ready, and drags offered
    // before binding are lost.
    let device = manager.get_data_device(&seat, &handle, ());
    // Create text_input before surface for the same reason: broker grants focus as soon as it sees
    // the surface.
    let text_input = globals
        .bind::<input_method::TextInputManager, _, _>(&handle, 1..=1, ())
        .ok()
        .map(|manager| manager.get_text_input(&seat, &handle, ()));
    let surface = compositor.create_surface(&handle, ());

    let x = XSide::open(display_number).with_context(|| {
        format!("connect to the application's X server on :{display_number} as its drag bridge")
    })?;
    // A server whose programs cannot reach an input method still takes drags.
    let input_method = match input_method::InputMethod::start(&x, text_input) {
        Ok(input_method) => Some(input_method),
        Err(error) => {
            warn!(
                event = "x_input_method_unavailable",
                display_number,
                error = %format_args!("{error:#}"),
                "this application's X11 windows cannot be typed into through an input method"
            );
            None
        }
    };
    let mut bridge = Bridge {
        connection: connection.clone(),
        origin: origin::Origin::new(
            manager.clone(),
            device.clone(),
            surface.clone(),
            handle.clone(),
        ),
        x,
        input_method,
        scale: f64::from(device_scale.max(1)),
        pending: None,
        offer: None,
        pointer: (0.0, 0.0),
        drop_deadline: None,
        reported: None,
    };
    // Adopt any pre-existing XdndSelection owner on startup; later XFixes events carry exact
    // timestamps.
    let owner = bridge
        .x
        .connection
        .get_selection_owner(bridge.x.atoms.XdndSelection)?
        .reply()?
        .owner;
    bridge.origin.selection(&bridge.x, owner, CURRENT_TIME)?;
    // Everything the broker needs from this bridge exists once this round trip
    // returns: the surface it names as the drop target, and the data device
    // the drag is offered on.
    queue
        .roundtrip(&mut bridge)
        .context("announce this bridge's surface and data device")?;
    info!(
        event = "x_drag_bridge_ready",
        display_number,
        device_scale,
        surface = surface.id().protocol_id(),
        device = device.id().protocol_id()
    );

    // Loop exits only on normal teardown (Wayland disconnect or kill when the desktop exits or
    // replaces the bridge), so exit errors are logged rather than returned.
    let stopped = loop {
        if let Err(error) = queue.flush() {
            break format!("{error}");
        }
        if let Err(error) = bridge.drain_x_events() {
            break format!("{error:#}");
        }
        bridge.expire_drop();
        if let Err(error) = bridge.origin.pump(&bridge.x) {
            break format!("{error:#}");
        }
        if let Err(error) = bridge.x.connection.flush() {
            break format!("{error}");
        }
        // X messages may have produced a Wayland source or negotiation reply.
        // Flush before the event-driven idle wait, including a first X drag.
        if let Err(error) = queue.flush() {
            break format!("{error}");
        }
        let Some(guard) = queue.prepare_read() else {
            if let Err(error) = queue.dispatch_pending(&mut bridge) {
                break format!("{error}");
            }
            continue;
        };
        let wayland_fd = guard.connection_fd().as_raw_fd();
        let x_fd = bridge.x.connection.stream().as_raw_fd();
        let interval = if bridge.drop_deadline.is_some() || bridge.origin.busy() {
            POLL_INTERVAL
        } else {
            Duration::from_secs(86400)
        };
        if wayland_may_have_events(wayland_fd, x_fd, interval, &bridge.origin.writable_fds()) {
            match guard.read() {
                Ok(_) => {}
                // Ignore WouldBlock: multi-fd poll readiness or a compositor write race can wake
                // with nothing to read, and failing here would abort an active drag.
                Err(WaylandError::Io(error)) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(error) => break format!("{error}"),
            }
        } else {
            drop(guard);
        }
        if let Err(error) = queue.dispatch_pending(&mut bridge) {
            break format!("{error}");
        }
    };
    // Recorded rather than returned: a bridge that stops is not a desktop that
    // failed, and the reason is only ever wanted while diagnosing a drag that
    // did not arrive.
    warn!(event = "x_drag_bridge_stopped", display_number, %stopped);
    Ok(())
}

/// Polls Wayland, X, and writer fds up to interval, returning only Wayland readiness since X is
/// drained unconditionally each pass; poll errors (e.g. signals) safely return false to retry next
/// pass.
fn wayland_may_have_events(wayland: i32, x: i32, interval: Duration, writers: &[i32]) -> bool {
    let mut fds = vec![
        libc::pollfd {
            fd: wayland,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: x,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    fds.extend(writers.iter().map(|fd| libc::pollfd {
        fd: *fd,
        events: libc::POLLOUT,
        revents: 0,
    }));
    let milliseconds = i32::try_from(interval.as_millis()).unwrap_or(i32::MAX);
    let count = libc::nfds_t::try_from(fds.len()).unwrap_or(0);
    // SAFETY: `fds` is a live array of pollfd passed with its own length.
    let result = unsafe { libc::poll(fds.as_mut_ptr(), count, milliseconds) };
    let _ = x;
    result >= 0 && fds[0].revents != 0
}

/// A WlDataOffer announced by the compositor before its role (drag enter vs. clipboard selection)
/// is revealed by the subsequent event.
struct PendingOffer {
    offer: WlDataOffer,
    mime_types: Vec<String>,
    actions: DndAction,
}

struct Offer {
    offer: WlDataOffer,
    /// What the drag carries, in the order the source named it. The first is
    /// what this bridge accepts on the Wayland side; which one an X client
    /// actually asks for is that client's own choice.
    mime_types: Vec<String>,
    types: Vec<Atom>,
    actions: DndAction,
    /// The serial the compositor gave this drag when it arrived, which is what
    /// its acceptance is stated against.
    serial: u32,
    /// Set once the person let go. The offer outlives the drag itself: an X
    /// client asks for the bytes after the drop, and the Wayland source stays
    /// open until this bridge says the transfer finished.
    dropped: bool,
}

struct Bridge {
    connection: Connection,
    origin: origin::Origin,
    x: XSide,
    input_method: Option<input_method::InputMethod>,
    scale: f64,
    pending: Option<PendingOffer>,
    offer: Option<Offer>,
    /// The last position the compositor reported, in logical desktop pixels.
    pointer: (f64, f64),
    drop_deadline: Option<Instant>,
    /// Last drag acceptance sent to the compositor (None = unreported, Some(None) = refused),
    /// cached to avoid spamming wire replies on every pointer motion.
    reported: Option<Option<Atom>>,
}

impl Bridge {
    fn x_pointer(&self) -> (i32, i32) {
        (
            clamp_to_x_coordinate(self.pointer.0 * self.scale),
            clamp_to_x_coordinate(self.pointer.1 * self.scale),
        )
    }

    /// Reports the X target's drag acceptance to the Wayland compositor; explicit refusals are sent
    /// so a rejected drag never stays looking accepted.
    fn report(&mut self, accepted: Option<Atom>) {
        let Some(offer) = self.offer.as_ref() else {
            return;
        };
        if self.reported == Some(accepted) {
            return;
        }
        self.reported = Some(accepted);
        let action = accepted
            .and_then(|action| self.x.wayland_action(action))
            .filter(|_| !offer.mime_types.is_empty());
        info!(
            event = "x_drag_answered",
            accepted = action.is_some(),
            over_a_window = self.x.target.is_some()
        );
        match action {
            Some(action) => {
                offer
                    .offer
                    .accept(offer.serial, Some(offer.mime_types[0].clone()));
                if offer.offer.version() >= 3 {
                    offer.offer.set_actions(action, action);
                }
            }
            None => {
                offer.offer.accept(offer.serial, None);
                if offer.offer.version() >= 3 {
                    offer.offer.set_actions(DndAction::None, DndAction::None);
                }
            }
        }
    }

    fn drain_x_events(&mut self) -> Result<()> {
        for event in std::mem::take(&mut self.x.deferred) {
            self.handle_x_event(&event)?;
        }
        while let Some(event) = self
            .x
            .connection
            .poll_for_event()
            .context("read this bridge's X events")?
        {
            self.handle_x_event(&event)?;
        }
        Ok(())
    }

    fn handle_x_event(&mut self, event: &Event) -> Result<()> {
        if let Some(input_method) = self.input_method.as_mut() {
            match input_method.event(&self.x, self.scale, event) {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                // Non-fatal: a client may destroy a window mid-IME request; real X disconnect is
                // caught on the next read.
                Err(error) => {
                    warn!(
                        event = "x_input_method_request_failed",
                        error = %format_args!("{error:#}"),
                        "an X11 program's input-method request could not be answered"
                    );
                    return Ok(());
                }
            }
        }
        self.origin.event(&self.x, event)?;
        match event {
            Event::ConfigureNotify(notify) if notify.window == self.x.root => {
                self.x.connection.configure_window(
                    self.x.origin_window,
                    &smithay::reexports::x11rb::protocol::xproto::ConfigureWindowAux::new()
                        .width(u32::from(notify.width))
                        .height(u32::from(notify.height)),
                )?;
            }
            Event::XfixesSelectionNotify(notify)
                if notify.selection == self.x.atoms.XdndSelection =>
            {
                self.origin
                    .selection(&self.x, notify.owner, notify.selection_timestamp)?;
            }
            Event::ClientMessage(message) if self.origin.message(&self.x, message)? => {}
            Event::DestroyNotify(notify)
                if self
                    .x
                    .target
                    .is_some_and(|target| target.contains(notify.window)) =>
            {
                // The retained Wayland offer is the broker's resource lease.
                // Destroying it retires this exact target even after drop.
                self.finish_drop(DropOutcome::Cancelled);
            }
            Event::PropertyNotify(notify) => self.x.note_timestamp(notify),
            Event::ClientMessage(message) => self.handle_client_message(message),
            Event::SelectionRequest(request) => self.serve_transfer(request)?,
            Event::Error(error) => warn!(
                event = "x_drag_bridge_x_error",
                code = error.error_code,
                "the application's X server refused one request of its drag and input-method bridge"
            ),
            _ => {}
        }
        Ok(())
    }

    fn handle_client_message(&mut self, message: &ClientMessageEvent) {
        let Some(session) = self.x.session.as_mut() else {
            return;
        };
        let reply = session.reply(message, self.x.atoms.XdndStatus, self.x.atoms.XdndFinished);
        let data = message.data.as_data32();
        if let Some(DragReply::Status(action)) = reply {
            self.report(action);
        } else if reply == Some(DragReply::Finished) {
            if let Some(outcome) = finished_drop_outcome(
                self.offer.as_ref().map(|offer| offer.dropped),
                self.x.target.as_ref(),
                &data,
            ) {
                self.finish_drop(outcome);
            }
        }
    }

    fn serve_transfer(&mut self, request: &SelectionRequestEvent) -> Result<()> {
        if request.owner != self.x.window
            || request.selection != self.x.atoms.XdndSelection
            || request.property == NONE
        {
            return self.x.refuse_transfer(request);
        }
        let types = self
            .offer
            .as_ref()
            .map(|offer| offer.types.clone())
            .unwrap_or_default();
        if request.target == self.x.atoms.TARGETS {
            return self.x.answer_targets(request, &types);
        }
        let Some(index) = types.iter().position(|atom| *atom == request.target) else {
            return self.x.refuse_transfer(request);
        };
        let Some(offer) = self.offer.as_ref() else {
            return self.x.refuse_transfer(request);
        };
        let mime_type = offer.mime_types[index].clone();
        match read_offered_bytes(&self.connection, &offer.offer, &mime_type) {
            Ok(bytes) => {
                info!(event = "x_drag_transferred", %mime_type, bytes = bytes.len());
                self.x.answer_transfer(request, &bytes)
            }
            Err(error) => {
                warn!(
                    event = "x_drag_transfer_failed",
                    %mime_type,
                    error = %format_args!("{error:#}"),
                    "the X client that took this drop receives nothing"
                );
                self.x.refuse_transfer(request)
            }
        }
    }

    /// Releases the offer, reporting completion to its source only when the
    /// drop target explicitly finished successfully.
    fn finish_drop(&mut self, outcome: DropOutcome) {
        self.drop_deadline = None;
        let Some(offer) = self.offer.take() else {
            return;
        };
        outcome.release_offer(
            || {
                if offer.dropped && self.x.accepted().is_some() && offer.offer.version() >= 3 {
                    offer.offer.finish();
                }
            },
            || offer.offer.destroy(),
        );
        if offer.dropped {
            self.x.forget_target();
        } else {
            self.x.leave();
        }
    }

    fn expire_drop(&mut self) {
        if self
            .drop_deadline
            .is_some_and(|deadline| DROP_FINISH.expired(deadline))
        {
            warn!(
                event = "x_drag_drop_unfinished",
                "the X client that took this drop never reported finishing it"
            );
            self.finish_drop(DropOutcome::Cancelled);
        }
    }

    fn entered(&mut self, serial: u32, offer: &WlDataOffer) -> Result<()> {
        // A drop still waiting on its transfer is abandoned rather than kept
        // beside a new drag: one bridge carries one drag at a time, and the
        // client that took the old one has had its chance to ask.
        self.finish_drop(DropOutcome::Cancelled);
        let Some(pending) = self.pending.take().filter(|held| held.offer == *offer) else {
            return Ok(());
        };
        let types = intern_types(&self.x.connection, &pending.mime_types)?;
        let actions = pending.actions;
        self.offer = Some(Offer {
            offer: pending.offer,
            mime_types: pending.mime_types,
            types: types.clone(),
            actions,
            serial,
            dropped: false,
        });
        self.reported = None;
        info!(
            event = "x_drag_offered",
            types = types.len(),
            actions = actions.bits()
        );
        self.x.rotate_endpoint()?;
        self.x.take_selection()?;
        self.x.publish_type_list(&types)?;
        self.offer_here(&types, actions)
    }

    fn moved(&mut self) -> Result<()> {
        if self.offer.as_ref().is_some_and(|offer| offer.dropped) {
            return Ok(());
        }
        let Some((types, actions)) = self
            .offer
            .as_ref()
            .map(|offer| (offer.types.clone(), offer.actions))
        else {
            return Ok(());
        };
        self.offer_here(&types, actions)
    }

    /// Offers the drag at the pointer and defaults to reporting refusal to the compositor while
    /// over empty space or before a window replies.
    fn offer_here(&mut self, types: &[Atom], actions: DndAction) -> Result<()> {
        let (x, y) = self.x_pointer();
        let action = self.x.x_action(actions);
        self.x.offer_at(x, y, types, action)?;
        if self.x.accepted().is_none() {
            self.report(None);
        }
        Ok(())
    }

    fn left(&mut self) {
        if self.offer.as_ref().is_some_and(|offer| offer.dropped) {
            // Compositor sends leave as part of drop; keep the offer alive for the post-drop
            // transfer.
            return;
        }
        self.x.leave();
        if let Some(offer) = self.offer.take() {
            offer.offer.destroy();
        }
    }

    fn dropped(&mut self) -> Result<()> {
        let Some(offer) = self.offer.as_mut() else {
            return Ok(());
        };
        offer.dropped = true;
        let landed = self.x.drop_here()?;
        info!(event = "x_drag_let_go", landed);
        if !landed {
            self.finish_drop(DropOutcome::Cancelled);
            return Ok(());
        }
        self.drop_deadline = Some(DROP_FINISH.deadline(DROP_TIMEOUT));
        Ok(())
    }
}

struct XSide {
    connection: RustConnection,
    root: Window,
    /// The unmapped window this bridge owns the drag selection with and
    /// receives every reply on. It is never shown: the picture a drag carries
    /// is the desktop's to draw.
    window: Window,
    origin_window: Window,
    atoms: XdndAtoms,
    target: Option<XTarget>,
    /// What the current target last answered, and `None` while it refuses the
    /// drag or while there is no target at all.
    session: Option<DragSession>,
    /// The most recent time this server stated, which is what a selection and
    /// a drop have to be stamped with.
    timestamp: u32,
    /// X events read during synchronous waits (such as timestamp round trips) and replayed in
    /// drain_x_events so target replies or transfer requests are not lost.
    deferred: Vec<Event>,
}

#[derive(Clone, Copy)]
struct XTarget {
    logical: Window,
    /// Where the protocol's messages are addressed, which is the drag-aware
    /// window itself unless that window named a proxy.
    recipient: Window,
    version: u32,
}

impl XTarget {
    fn contains(self, window: Window) -> bool {
        self.logical == window || self.recipient == window
    }

    fn message(self, type_: Atom, data: [u32; 5]) -> ClientMessageEvent {
        ClientMessageEvent::new(32, self.logical, type_, data)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragPhase {
    Hover,
    Dropped,
}

struct DragSession {
    source: Window,
    logical: Window,
    recipient: Window,
    phase: DragPhase,
    accepted: Option<Atom>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragReply {
    Status(Option<Atom>),
    Finished,
}

impl DragSession {
    fn reply(
        &mut self,
        message: &ClientMessageEvent,
        status: Atom,
        finished: Atom,
    ) -> Option<DragReply> {
        if !self.matches(message) {
            return None;
        }
        let data = message.data.as_data32();
        if message.type_ == status && self.phase == DragPhase::Hover {
            self.accepted = ((data[1] & 1) != 0).then_some(data[4]);
            Some(DragReply::Status(self.accepted))
        } else if message.type_ == finished && self.phase == DragPhase::Dropped {
            Some(DragReply::Finished)
        } else {
            None
        }
    }

    fn matches(&self, message: &ClientMessageEvent) -> bool {
        message.format == 32
            && message.window == self.source
            && message.data.as_data32()[0] == self.logical
    }
}

impl XSide {
    fn open(display_number: u32) -> Result<Self> {
        let (connection, screen) = RustConnection::connect(Some(&format!(":{display_number}")))
            .context("connect as an ordinary client")?;
        let root = connection
            .setup()
            .roots
            .get(screen)
            .context("the server named a screen it does not have")?
            .root;
        let atoms = XdndAtoms::new(&connection)?.reply()?;
        let window = connection.generate_id()?;
        connection
            .create_window(
                smithay::reexports::x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                root,
                -1,
                -1,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                smithay::reexports::x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )?
            .check()
            .context("create the window this bridge owns the drag selection with")?;
        let origin_window = connection.generate_id()?;
        let geometry = connection.get_geometry(root)?.reply()?;
        // STRUCTURE_NOTIFY tracks root size for origin_window; SUBSTRUCTURE_NOTIFY tracks window
        // moves for the IME cursor.
        connection.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new()
                .event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_NOTIFY),
        )?;
        connection
            .create_window(
                0,
                origin_window,
                root,
                0,
                0,
                geometry.width,
                geometry.height,
                0,
                WindowClass::INPUT_ONLY,
                0,
                &CreateWindowAux::new()
                    .override_redirect(1)
                    .event_mask(EventMask::PROPERTY_CHANGE),
            )?
            .check()?;
        connection.change_property32(
            PropMode::REPLACE,
            origin_window,
            atoms.XdndAware,
            AtomEnum::ATOM,
            &[XDND_VERSION],
        )?;
        connection.xfixes_query_version(5, 0)?.reply()?;
        connection.xfixes_select_selection_input(
            origin_window,
            atoms.XdndSelection,
            SelectionEventMask::SET_SELECTION_OWNER
                | SelectionEventMask::SELECTION_WINDOW_DESTROY
                | SelectionEventMask::SELECTION_CLIENT_CLOSE,
        )?;
        let mut side = Self {
            connection,
            origin_window,
            root,
            window,
            atoms,
            target: None,
            session: None,
            timestamp: CURRENT_TIME,
            deferred: Vec::new(),
        };
        side.refresh_timestamp()?;
        Ok(side)
    }

    fn accepted(&self) -> Option<Atom> {
        self.session.as_ref().and_then(|session| session.accepted)
    }

    /// A fresh offer has its own reply address, even on the same target.
    /// Rotating only here preserves one address through target crossings.
    fn rotate_endpoint(&mut self) -> Result<()> {
        let window = self.connection.generate_id()?;
        self.connection
            .create_window(
                smithay::reexports::x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                self.root,
                -1,
                -1,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                smithay::reexports::x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )?
            .check()?;
        let previous = std::mem::replace(&mut self.window, window);
        self.connection.destroy_window(previous)?.check()?;
        self.timestamp = CURRENT_TIME;
        Ok(())
    }

    /// Obtains an X server timestamp via a zero-byte PropMode::APPEND PropertyNotify; CurrentTime
    /// cannot be ordered and some targets reject drops stamped with it.
    fn refresh_timestamp(&mut self) -> Result<()> {
        self.connection
            .change_property8(
                PropMode::APPEND,
                self.window,
                self.atoms._SEEDDESK_DRAG_TIME,
                AtomEnum::STRING,
                &[],
            )?
            .check()
            .context("ask the server for a timestamp")?;
        let answer = SERVER_TIMESTAMP.within(Duration::from_secs(1));
        while seeddesk_wait::Bound::remaining(&answer).is_some() {
            let Some(event) = self.connection.poll_for_event()? else {
                seeddesk_wait::ready(
                    self.connection.stream(),
                    seeddesk_wait::Interest::Readable,
                    &answer,
                )
                .context("wait for the server's timestamp")?;
                continue;
            };
            match event {
                Event::PropertyNotify(notify) => {
                    self.note_timestamp(&notify);
                    if notify.window == self.window && notify.atom == self.atoms._SEEDDESK_DRAG_TIME
                    {
                        return Ok(());
                    }
                }
                other => self.deferred.push(other),
            }
        }
        // A server that will not state a time still hosts windows a drag can
        // be offered to, so this is a bridge that lost its stamp rather than
        // no bridge at all.
        warn!(
            event = "x_drag_timestamp_unavailable",
            "this drag is stamped with the server's current time"
        );
        Ok(())
    }

    fn note_timestamp(&mut self, notify: &PropertyNotifyEvent) {
        if notify.window == self.window
            && notify.atom == self.atoms._SEEDDESK_DRAG_TIME
            && notify.state == Property::NEW_VALUE
        {
            self.timestamp = notify.time;
        }
    }

    fn take_selection(&mut self) -> Result<()> {
        self.refresh_timestamp()?;
        self.connection
            .set_selection_owner(self.window, self.atoms.XdndSelection, self.timestamp)?
            .check()
            .context("take the drag selection")?;
        Ok(())
    }

    fn publish_type_list(&self, types: &[Atom]) -> Result<()> {
        self.connection
            .change_property32(
                PropMode::REPLACE,
                self.window,
                self.atoms.XdndTypeList,
                AtomEnum::ATOM,
                types,
            )?
            .check()
            .context("publish what this drag carries")?;
        Ok(())
    }

    /// The XDND action this drag asks for, from the actions its source
    /// offered. A drag names one action at a time in both protocols.
    fn x_action(&self, actions: DndAction) -> Atom {
        if actions.contains(DndAction::Copy) {
            self.atoms.XdndActionCopy
        } else if actions.contains(DndAction::Move) {
            self.atoms.XdndActionMove
        } else if actions.contains(DndAction::Ask) {
            self.atoms.XdndActionAsk
        } else {
            self.atoms.XdndActionCopy
        }
    }

    /// Wayland has no link action; map XdndActionLink to Copy rather than refusing.
    fn wayland_action(&self, action: Atom) -> Option<DndAction> {
        if action == self.atoms.XdndActionCopy || action == self.atoms.XdndActionLink {
            Some(DndAction::Copy)
        } else if action == self.atoms.XdndActionMove {
            Some(DndAction::Move)
        } else if action == self.atoms.XdndActionAsk {
            Some(DndAction::Ask)
        } else {
            None
        }
    }

    /// Finds the XDND target at (x, y) by descending to the deepest child window and climbing back
    /// up: toolkits set XdndAware on managed windows rather than inner children, below WM frames.
    fn target_at(&self, x: i32, y: i32) -> Result<Option<XTarget>> {
        let Ok(x) = i16::try_from(x) else {
            return Ok(None);
        };
        let Ok(y) = i16::try_from(y) else {
            return Ok(None);
        };
        let mut candidate = self.root;
        for _ in 0..MAX_WINDOW_DEPTH {
            let reply = self
                .connection
                .translate_coordinates(self.root, candidate, x, y)?
                .reply()?;
            if reply.child == NONE {
                break;
            }
            candidate = reply.child;
        }
        for _ in 0..MAX_WINDOW_DEPTH {
            if candidate == NONE || candidate == self.root {
                break;
            }
            if let Some(target) = self.drag_target(candidate)? {
                return Ok(Some(target));
            }
            candidate = self.connection.query_tree(candidate)?.reply()?.parent;
        }
        Ok(None)
    }

    fn drag_target(&self, window: Window) -> Result<Option<XTarget>> {
        let recipient = self.proxy_of(window)?.unwrap_or(window);
        let Some(version) = self.aware_version(recipient)? else {
            return Ok(None);
        };
        Ok(Some(XTarget {
            logical: window,
            recipient,
            version: version.min(XDND_VERSION),
        }))
    }

    fn aware_version(&self, window: Window) -> Result<Option<u32>> {
        let Ok(reply) = self
            .connection
            .get_property(false, window, self.atoms.XdndAware, AtomEnum::ATOM, 0, 1)?
            .reply()
        else {
            // A window that went away between the search and this question is
            // simply not a target; a drag passing over one is ordinary.
            return Ok(None);
        };
        Ok(reply.value32().and_then(|mut values| values.next()))
    }

    /// Resolves XdndProxy; XDND requires the target proxy to also name itself so a stale property
    /// on a reused window cannot redirect drops.
    fn proxy_of(&self, window: Window) -> Result<Option<Window>> {
        let Some(named) = self.read_window_property(window, self.atoms.XdndProxy)? else {
            return Ok(None);
        };
        match self.read_window_property(named, self.atoms.XdndProxy)? {
            Some(confirmed) if confirmed == named => Ok(Some(named)),
            _ => Ok(None),
        }
    }

    fn read_window_property(&self, window: Window, property: Atom) -> Result<Option<Window>> {
        let Ok(reply) = self
            .connection
            .get_property(false, window, property, AtomEnum::WINDOW, 0, 1)?
            .reply()
        else {
            return Ok(None);
        };
        Ok(reply
            .value32()
            .and_then(|mut values| values.next())
            .filter(|window| *window != NONE))
    }

    fn message(&self, target: XTarget, type_: Atom, data: [u32; 5]) -> Result<()> {
        let event = target.message(type_, data);
        self.connection
            .send_event(false, target.recipient, EventMask::NO_EVENT, event)?;
        Ok(())
    }

    /// Updates the drag at (x, y); always sends XdndLeave to the prior target before XdndEnter on
    /// the new one so two windows never hold the drag simultaneously.
    fn offer_at(&mut self, x: i32, y: i32, types: &[Atom], action: Atom) -> Result<()> {
        let found = self.target_at(x, y)?;
        let same = match (self.target.as_ref(), found.as_ref()) {
            (Some(current), Some(found)) => {
                current.logical == found.logical && current.recipient == found.recipient
            }
            _ => false,
        };
        if !same {
            self.leave();
            if let Some(found) = found {
                // Keep target destruction observable after physical release.
                // Preserve this connection's other subscriptions on either the
                // logical window or a distinct XDND proxy.
                for window in [found.logical, found.recipient]
                    .into_iter()
                    .collect::<std::collections::BTreeSet<_>>()
                {
                    let attributes = self.connection.get_window_attributes(window)?.reply()?;
                    self.connection
                        .change_window_attributes(
                            window,
                            &ChangeWindowAttributesAux::new().event_mask(
                                attributes.your_event_mask | EventMask::STRUCTURE_NOTIFY,
                            ),
                        )?
                        .check()?;
                }
                let data = enter_message(self.window, found.version, types);
                self.session = Some(DragSession {
                    source: self.window,
                    logical: found.logical,
                    recipient: found.recipient,
                    phase: DragPhase::Hover,
                    accepted: None,
                });
                info!(
                    event = "x_drag_entered_window",
                    version = found.version,
                    types = types.len()
                );
                self.target = Some(found);
                self.message(found, self.atoms.XdndEnter, data)?;
            }
        }
        let Some(target) = self.target else {
            return Ok(());
        };
        let data = [self.window, 0, position_word(x, y), self.timestamp, action];
        self.message(target, self.atoms.XdndPosition, data)
    }

    fn drop_here(&mut self) -> Result<bool> {
        let Some(target) = self.target else {
            return Ok(false);
        };
        let data = [self.window, 0, self.timestamp, 0, 0];
        if let Some(session) = &mut self.session {
            debug_assert_eq!(session.recipient, target.recipient);
            session.phase = DragPhase::Dropped;
        }
        self.message(target, self.atoms.XdndDrop, data)?;
        Ok(true)
    }

    fn leave(&mut self) {
        let Some(target) = self.forget_target() else {
            return;
        };
        let data = [self.window, 0, 0, 0, 0];
        if let Err(error) = self.message(target, self.atoms.XdndLeave, data) {
            warn!(event = "x_drag_leave_failed", %error);
        }
    }

    /// Clear target state without sending XdndLeave; post-drop targets finish on their own terms.
    fn forget_target(&mut self) -> Option<XTarget> {
        self.session = None;
        self.target.take()
    }

    fn refuse_transfer(&self, request: &SelectionRequestEvent) -> Result<()> {
        self.notify_transfer(request, NONE)
    }

    fn notify_transfer(&self, request: &SelectionRequestEvent, property: Atom) -> Result<()> {
        let event = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property,
        };
        self.connection
            .send_event(false, request.requestor, EventMask::NO_EVENT, event)?;
        self.connection.flush()?;
        Ok(())
    }

    fn answer_targets(&self, request: &SelectionRequestEvent, types: &[Atom]) -> Result<()> {
        self.connection.change_property32(
            PropMode::REPLACE,
            request.requestor,
            request.property,
            AtomEnum::ATOM,
            types,
        )?;
        self.notify_transfer(request, request.property)
    }

    /// Writes selection data in chunks bounded by the X server's max request size via REPLACE then
    /// APPEND, sending SelectionNotify only after the final chunk.
    fn answer_transfer(&self, request: &SelectionRequestEvent, bytes: &[u8]) -> Result<()> {
        let limit = transfer_chunk_bytes(self.connection.maximum_request_bytes());
        self.connection.change_property8(
            PropMode::REPLACE,
            request.requestor,
            request.property,
            request.target,
            &[],
        )?;
        for chunk in bytes.chunks(limit) {
            self.connection.change_property8(
                PropMode::APPEND,
                request.requestor,
                request.property,
                request.target,
                chunk,
            )?;
        }
        self.notify_transfer(request, request.property)
    }
}

/// The most bytes one property request may carry, from what this server said
/// it accepts. The reserve covers the request's own header.
fn transfer_chunk_bytes(maximum_request_bytes: usize) -> usize {
    maximum_request_bytes.saturating_sub(1024).max(1024)
}

/// Clamps a desktop position into the range an X coordinate can state. A
/// position outside it is off every window, so a drag reported there finds no
/// target — which is exactly what a clamped edge produces too.
fn clamp_to_x_coordinate(value: f64) -> i32 {
    if value.is_nan() {
        return 0;
    }
    value
        .clamp(f64::from(i16::MIN), f64::from(i16::MAX))
        .round() as i32
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DropOutcome {
    Success,
    Cancelled,
}

impl DropOutcome {
    fn release_offer(self, finish: impl FnOnce(), destroy: impl FnOnce()) {
        if self == Self::Success {
            finish();
        }
        destroy();
    }
}

/// Only the current drop target can finish a dropped offer. Version 5
/// distinguishes failure; earlier versions report only that the drop ended.
fn finished_drop_outcome(
    dropped: Option<bool>,
    target: Option<&XTarget>,
    data: &[u32; 5],
) -> Option<DropOutcome> {
    let target = target.filter(|target| dropped == Some(true) && data[0] == target.logical)?;
    Some(if target.version < 5 || data[1] & 1 != 0 {
        DropOutcome::Success
    } else {
        DropOutcome::Cancelled
    })
}

fn enter_message(source: Window, version: u32, types: &[Atom]) -> [u32; 5] {
    let more = u32::from(types.len() > XDND_INLINE_TYPES);
    let mut data = [source, (version << 24) | more, 0, 0, 0];
    for (slot, atom) in data[2..].iter_mut().zip(types.iter()) {
        *slot = *atom;
    }
    data
}

/// The single word an `XdndPosition` states a root-relative position in.
fn position_word(x: i32, y: i32) -> u32 {
    let x = x.clamp(0, i32::from(u16::MAX)) as u32;
    let y = y.clamp(0, i32::from(u16::MAX)) as u32;
    (x << 16) | y
}

/// The type atoms for what a drag carries. XDND names a type by its media
/// type, so the name a Wayland source offered is the name this server interns.
fn intern_types(connection: &RustConnection, mime_types: &[String]) -> Result<Vec<Atom>> {
    let cookies = mime_types
        .iter()
        .map(|mime_type| connection.intern_atom(false, mime_type.as_bytes()))
        .collect::<Result<Vec<_>, _>>()
        .context("name what this drag carries on the application's X server")?;
    let mut atoms = Vec::with_capacity(cookies.len());
    for cookie in cookies {
        atoms.push(cookie.reply()?.atom);
    }
    Ok(atoms)
}

/// Reads offered data for one MIME type with a deadline; an unresponsive source app must not stall
/// the asking X client or bridge indefinitely.
fn read_offered_bytes(
    connection: &Connection,
    offer: &WlDataOffer,
    mime_type: &str,
) -> Result<seeddesk_core::authentication::PrivateBytes> {
    let (reader, writer) = new_pipe().context("create the transfer pipe")?;
    offer.receive(mime_type.to_owned(), writer.as_fd());
    // Flush receive() to the compositor and close the write fd so the source sees EOF.
    connection
        .flush()
        .context("ask the source for what it offered")?;
    drop(writer);
    read_until_end(reader, MAX_TRANSFER_BYTES, TRANSFER_TIMEOUT)
        .map(seeddesk_core::authentication::PrivateBytes)
}

fn new_pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut ends = [0_i32; 2];
    // SAFETY: `ends` is a live array of the two descriptors pipe2 writes.
    let result = unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) };
    if result != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: both descriptors were just created by pipe2 and are owned here.
    unsafe { Ok((OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1]))) }
}

fn read_until_end(reader: OwnedFd, limit: usize, timeout: Duration) -> Result<Vec<u8>> {
    let deadline = SOURCE_READ.deadline(timeout);
    let mut file = std::fs::File::from(reader);
    let mut collected = seeddesk_core::authentication::PrivateBytes(Vec::new());
    let mut buffer = seeddesk_core::authentication::PrivateBytes(vec![0; 16 * 1024]);
    loop {
        if SOURCE_READ.expired(deadline) {
            bail!("the drag's source did not finish writing in time");
        }
        let mut poll = libc::pollfd {
            fd: file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let milliseconds = i32::try_from(POLL_INTERVAL.as_millis()).unwrap_or(i32::MAX);
        // SAFETY: one live pollfd is passed with its own length.
        let ready = unsafe { libc::poll(&mut poll, 1, milliseconds) };
        if ready < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error).context("wait for the drag's source");
        }
        if ready == 0 {
            continue;
        }
        match file.read(&mut buffer) {
            Ok(0) => return Ok(std::mem::take(&mut collected.0)),
            Ok(read) => {
                if collected.len() + read > limit {
                    bail!("the drag offered more than {limit} bytes");
                }
                collected.write_all(&buffer[..read])?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error).context("read what the drag's source wrote"),
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Bridge {
    fn event(
        _state: &mut Self,
        _proxy: &WlRegistry,
        _event: <WlRegistry as Proxy>::Event,
        _data: &GlobalListContents,
        _connection: &Connection,
        _handle: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlDataDevice, ()> for Bridge {
    fn event(
        state: &mut Self,
        _proxy: &WlDataDevice,
        event: wl_data_device::Event,
        _data: &(),
        _connection: &Connection,
        _handle: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::DataOffer { id } => {
                if let Some(replaced) = state.pending.replace(PendingOffer {
                    offer: id,
                    mime_types: Vec::new(),
                    actions: DndAction::None,
                }) {
                    replaced.offer.destroy();
                }
            }
            wl_data_device::Event::Enter {
                serial, x, y, id, ..
            } => {
                let Some(offer) = id else {
                    // A drag with nothing behind it is one its source started
                    // for its own windows only. There is nothing to carry.
                    return;
                };
                if state.origin.is_source() {
                    state.pending = None;
                    offer.destroy();
                    return;
                }
                state.pointer = (x, y);
                if let Err(error) = state.entered(serial, &offer) {
                    state.finish_drop(DropOutcome::Cancelled);
                    warn!(
                        event = "x_drag_enter_failed",
                        error = %format_args!("{error:#}")
                    );
                }
            }
            wl_data_device::Event::Motion { x, y, .. } => {
                state.pointer = (x, y);
                if let Err(error) = state.moved() {
                    state.finish_drop(DropOutcome::Cancelled);
                    warn!(
                        event = "x_drag_motion_failed",
                        error = %format_args!("{error:#}")
                    );
                }
            }
            wl_data_device::Event::Leave => state.left(),
            wl_data_device::Event::Drop => {
                if let Err(error) = state.dropped() {
                    state.finish_drop(DropOutcome::Cancelled);
                    warn!(
                        event = "x_drag_drop_failed",
                        error = %format_args!("{error:#}")
                    );
                }
            }
            // Bridge handles no clipboard (the broker does); destroy unused selection offers.
            wl_data_device::Event::Selection { id: Some(offer) } => {
                if state
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.offer == offer)
                {
                    state.pending = None;
                }
                offer.destroy();
            }
            _ => {}
        }
    }

    event_created_child!(Bridge, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Dispatch<WlDataOffer, ()> for Bridge {
    fn event(
        state: &mut Self,
        proxy: &WlDataOffer,
        event: wl_data_offer::Event,
        _data: &(),
        _connection: &Connection,
        _handle: &QueueHandle<Self>,
    ) {
        let Some(pending) = state
            .pending
            .as_mut()
            .filter(|pending| pending.offer == *proxy)
        else {
            return;
        };
        match event {
            wl_data_offer::Event::Offer { mime_type } => pending.mime_types.push(mime_type),
            wl_data_offer::Event::SourceActions { source_actions } => {
                pending.actions = source_actions.into_result().unwrap_or(DndAction::None);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlDataSource, ()> for Bridge {
    fn event(
        state: &mut Self,
        source: &WlDataSource,
        event: wl_data_source::Event,
        _data: &(),
        _connection: &Connection,
        _handle: &QueueHandle<Self>,
    ) {
        if let Err(error) = state.origin.source_event(&state.x, source, event) {
            warn!(event = "x_drag_source_failed", error = %format_args!("{error:#}"));
        }
    }
}

wayland_client::delegate_noop!(Bridge: ignore WlCompositor);
wayland_client::delegate_noop!(Bridge: ignore WlSurface);
wayland_client::delegate_noop!(Bridge: ignore WlSeat);
wayland_client::delegate_noop!(Bridge: ignore WlDataDeviceManager);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_belong_to_one_source_logical_target_and_phase() {
        let status = 10;
        let finished = 11;
        let mut session = DragSession {
            source: 20,
            logical: 30,
            recipient: 40,
            phase: DragPhase::Hover,
            accepted: None,
        };
        let reply =
            |source, target, atom| ClientMessageEvent::new(32, source, atom, [target, 1, 0, 0, 50]);
        for event in [
            reply(19, 30, status),
            reply(20, 31, status),
            reply(20, 40, status),
            reply(20, 30, finished),
            ClientMessageEvent::new(8, 20, status, [0_u8; 20]),
        ] {
            assert_eq!(session.reply(&event, status, finished), None);
            assert_eq!(session.accepted, None);
        }
        assert_eq!(
            session.reply(&reply(20, 30, status), status, finished),
            Some(DragReply::Status(Some(50)))
        );
        session.phase = DragPhase::Dropped;
        assert_eq!(
            session.reply(&reply(20, 30, status), status, finished),
            None
        );
        assert_eq!(session.accepted, Some(50));
        assert_eq!(
            session.reply(&reply(20, 30, finished), status, finished),
            Some(DragReply::Finished)
        );
        session.source = 21;
        assert_eq!(
            session.reply(&reply(20, 30, finished), status, finished),
            None,
            "an earlier offer to the same target cannot finish a fresh endpoint"
        );
        let target = XTarget {
            logical: 30,
            recipient: 40,
            version: 5,
        };
        assert_eq!(
            target.message(status, [20, 0, 0, 0, 0]).window,
            30,
            "proxy delivery names the logical target in the event"
        );
    }

    #[test]
    fn a_finished_message_only_applies_to_the_current_dropped_offer_and_target() {
        let target = XTarget {
            logical: 7,
            recipient: 7,
            version: 5,
        };
        assert_eq!(
            finished_drop_outcome(None, Some(&target), &[7, 1, 0, 0, 0]),
            None
        );
        assert_eq!(
            finished_drop_outcome(Some(false), Some(&target), &[7, 1, 0, 0, 0]),
            None
        );
        assert_eq!(
            finished_drop_outcome(Some(true), None, &[7, 1, 0, 0, 0]),
            None
        );
        assert_eq!(
            finished_drop_outcome(Some(true), Some(&target), &[8, 1, 0, 0, 0]),
            None
        );
        assert_eq!(
            finished_drop_outcome(Some(true), Some(&target), &[7, 1, 0, 0, 0]),
            Some(DropOutcome::Success)
        );
    }

    #[test]
    fn finished_success_depends_on_the_negotiated_protocol_version() {
        for version in 2..=5 {
            let target = XTarget {
                logical: 7,
                recipient: 7,
                version,
            };
            for flags in [0, 1, 2, 3] {
                let expected = if version < 5 || flags & 1 != 0 {
                    DropOutcome::Success
                } else {
                    DropOutcome::Cancelled
                };
                assert_eq!(
                    finished_drop_outcome(Some(true), Some(&target), &[7, flags, 0, 0, 0]),
                    Some(expected)
                );
            }
        }
    }

    #[test]
    fn cancellation_destroys_the_offer_without_finishing_the_wayland_source() {
        for outcome in [DropOutcome::Success, DropOutcome::Cancelled] {
            let requests = std::cell::RefCell::new(Vec::new());
            outcome.release_offer(
                || requests.borrow_mut().push("finish"),
                || requests.borrow_mut().push("destroy"),
            );
            assert_eq!(
                requests.into_inner(),
                match outcome {
                    DropOutcome::Success => vec!["finish", "destroy"],
                    DropOutcome::Cancelled => vec!["destroy"],
                }
            );
        }
    }

    fn next_x_event(connection: &RustConnection, deadline: std::time::Instant) -> Option<Event> {
        loop {
            if let Some(event) = connection.poll_for_event().unwrap() {
                return Some(event);
            }
            if !seeddesk_wait::ready(
                connection.stream(),
                seeddesk_wait::Interest::Readable,
                &|| seeddesk_test_seal::hang_guard::remaining(deadline),
            )
            .unwrap()
            {
                return None;
            }
        }
    }

    /// A drag carrying three types or fewer states them in the message
    /// itself, and one carrying more says so instead. A target reads the
    /// spare bit to decide which, so the two must never disagree.
    #[test]
    fn an_enter_message_states_its_types_inline_only_while_they_fit() {
        assert_eq!(
            enter_message(7, 5, &[11, 12]),
            [7, 5 << 24, 11, 12, 0],
            "two types fit and the list bit stays clear"
        );
        assert_eq!(
            enter_message(7, 5, &[11, 12, 13]),
            [7, 5 << 24, 11, 12, 13],
            "exactly three types still fit"
        );
        assert_eq!(
            enter_message(7, 5, &[11, 12, 13, 14]),
            [7, (5 << 24) | 1, 11, 12, 13],
            "a fourth type sends the target to the published list"
        );
        assert_eq!(
            enter_message(7, 3, &[]),
            [7, 3 << 24, 0, 0, 0],
            "a target speaking an older version is met at its own"
        );
    }

    #[test]
    fn a_position_packs_both_halves_of_where_the_pointer_is() {
        assert_eq!(position_word(0, 0), 0);
        assert_eq!(position_word(1, 2), (1 << 16) | 2);
        assert_eq!(position_word(3840, 2160), (3840 << 16) | 2160);
        assert_eq!(
            position_word(-5, -5),
            0,
            "a position off the top left is the corner rather than a wrapped one"
        );
        assert_eq!(
            position_word(100_000, 100_000),
            (u32::from(u16::MAX) << 16) | u32::from(u16::MAX),
            "a position past what the message can state stays at its edge"
        );
    }

    /// Every desktop position has to become an X coordinate, including the
    /// ones a floating-point pointer can hold and X cannot state.
    #[test]
    fn a_desktop_position_becomes_a_coordinate_this_server_can_hold() {
        assert_eq!(clamp_to_x_coordinate(0.0), 0);
        assert_eq!(clamp_to_x_coordinate(1920.4), 1920);
        assert_eq!(clamp_to_x_coordinate(1920.6), 1921);
        assert_eq!(clamp_to_x_coordinate(-1.0), -1);
        assert_eq!(clamp_to_x_coordinate(f64::NAN), 0);
        assert_eq!(clamp_to_x_coordinate(f64::INFINITY), i32::from(i16::MAX));
        assert_eq!(
            clamp_to_x_coordinate(f64::NEG_INFINITY),
            i32::from(i16::MIN)
        );
    }

    /// Manual Xvfb integration test (cargo test -- --ignored a_drag_reaches_an_x_window) verifying
    /// target discovery, XDND exchange, and selection transfer against a real X server; excluded
    /// from the mandatory gate, while VM tests cover Wayland-to-X end-to-end.
    #[test]
    #[ignore = "manual X11 drag diagnostic; run by hand with the private X server described above"]
    fn a_drag_reaches_an_x_window_that_speaks_the_protocol() {
        use smithay::reexports::x11rb::protocol::xproto::{
            ConfigureWindowAux, EventMask as Mask, MapState,
        };

        const PAYLOAD: &[u8] = b"file:///tmp/seeddesk%20drag.txt\r\n";
        const MIME: &str = "text/uri-list";

        let display = 71;
        let mut server = std::process::Command::new("Xvfb")
            .args([
                &format!(":{display}"),
                "-screen",
                "0",
                "1280x1024x24",
                "-nolisten",
                "tcp",
                // Disable GLX to avoid real-driver initialization failures under headless Xvfb.
                "-extension",
                "GLX",
            ])
            // Written once the server accepts connections: its readiness.
            .args(["-displayfd", "1"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("Xvfb starts");
        let mut announced = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(server.stdout.take().expect("Xvfb's announcement")),
            &mut announced,
        )
        .expect("read the test X server's display");
        assert_eq!(
            announced.trim(),
            display.to_string(),
            "the test X server never accepted a connection"
        );
        let target = RustConnection::connect(Some(&format!(":{display}")))
            .expect("the test X server accepts a connection");
        let (target, screen) = target;
        let root = target.setup().roots[screen].root;
        let atoms = XdndAtoms::new(&target).unwrap().reply().unwrap();
        let mime = target
            .intern_atom(false, MIME.as_bytes())
            .unwrap()
            .reply()
            .unwrap()
            .atom;
        let property = target
            .intern_atom(false, b"SEEDDESK_DROP")
            .unwrap()
            .reply()
            .unwrap()
            .atom;

        let window = target.generate_id().unwrap();
        target
            .create_window(
                smithay::reexports::x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                root,
                100,
                100,
                400,
                300,
                0,
                WindowClass::INPUT_OUTPUT,
                smithay::reexports::x11rb::COPY_FROM_PARENT,
                &CreateWindowAux::new().event_mask(Mask::STRUCTURE_NOTIFY),
            )
            .unwrap()
            .check()
            .unwrap();
        target
            .change_property32(
                PropMode::REPLACE,
                window,
                atoms.XdndAware,
                AtomEnum::ATOM,
                &[5],
            )
            .unwrap()
            .check()
            .unwrap();
        target.map_window(window).unwrap().check().unwrap();
        target
            .configure_window(window, &ConfigureWindowAux::new().x(100).y(100))
            .unwrap()
            .check()
            .unwrap();
        let mapped = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(30));
        while target
            .get_window_attributes(window)
            .unwrap()
            .reply()
            .unwrap()
            .map_state
            != MapState::VIEWABLE
        {
            assert!(
                next_x_event(&target, mapped).is_some(),
                "the drop target never became viewable"
            );
        }

        let mut side = XSide::open(display).expect("the bridge reaches the test server");
        let types = intern_types(&side.connection, &[MIME.to_owned()]).unwrap();
        assert_eq!(types, vec![mime], "a media type is its own atom name");
        side.take_selection().unwrap();
        side.publish_type_list(&types).unwrap();

        side.offer_at(200, 200, &types, side.atoms.XdndActionCopy)
            .unwrap();
        side.connection.flush().unwrap();
        assert!(
            side.target.is_some(),
            "the drag found no drag-aware window under a point inside one"
        );

        let next = |connection: &RustConnection, what: &str| -> Event {
            let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
            loop {
                let Some(event) = next_x_event(connection, deadline) else {
                    panic!("waiting for {what} timed out");
                };
                match event {
                    // The bookkeeping either side does around a drag —
                    // mapping a window, stamping a property, taking a
                    // selection — is not what is being read here.
                    Event::ConfigureNotify(_)
                    | Event::MapNotify(_)
                    | Event::PropertyNotify(_)
                    | Event::SelectionClear(_) => continue,
                    event => return event,
                }
            }
        };
        let Event::ClientMessage(entered) = next(&target, "the drag to arrive") else {
            panic!("the drop target was sent something other than a drag message");
        };
        assert_eq!(entered.type_, atoms.XdndEnter);
        let data = entered.data.as_data32();
        assert_eq!(
            data[0], side.window,
            "the drag names the window offering it"
        );
        assert_eq!(data[1] >> 24, 5, "both sides speak the same version");
        assert_eq!(data[1] & 1, 0, "one type is stated in the message itself");
        assert_eq!(data[2], mime);

        let Event::ClientMessage(position) = next(&target, "the drag's position") else {
            panic!("the drop target was sent something other than a drag message");
        };
        assert_eq!(position.type_, atoms.XdndPosition);
        let data = position.data.as_data32();
        assert_eq!(
            data[2],
            position_word(200, 200),
            "the drag stands where the pointer does"
        );
        assert_eq!(data[4], atoms.XdndActionCopy);

        let status = ClientMessageEvent::new(
            32,
            side.window,
            atoms.XdndStatus,
            [window, 1, 0, 0, atoms.XdndActionCopy],
        );
        target
            .send_event(false, side.window, EventMask::NO_EVENT, status)
            .unwrap();
        target.flush().unwrap();
        let Event::ClientMessage(answer) = next(&side.connection, "the target's answer") else {
            panic!("the bridge was sent something other than a drag message");
        };
        assert_eq!(answer.type_, atoms.XdndStatus);
        assert_eq!(answer.data.as_data32()[1] & 1, 1);

        assert!(
            side.drop_here().unwrap(),
            "the drop had a window to land on"
        );
        side.connection.flush().unwrap();
        let Event::ClientMessage(dropped) = next(&target, "the drop") else {
            panic!("the drop target was sent something other than a drag message");
        };
        assert_eq!(dropped.type_, atoms.XdndDrop);
        assert_ne!(
            dropped.data.as_data32()[2],
            CURRENT_TIME,
            "a drop carries a time the server itself stated"
        );

        target
            .convert_selection(
                window,
                atoms.XdndSelection,
                mime,
                property,
                dropped.data.as_data32()[2],
            )
            .unwrap();
        target.flush().unwrap();
        let Event::SelectionRequest(request) = next(&side.connection, "the transfer request")
        else {
            panic!("the bridge was asked for something other than the drag");
        };
        assert_eq!(request.target, mime);
        side.answer_transfer(&request, PAYLOAD).unwrap();
        let Event::SelectionNotify(notify) = next(&target, "the transfer") else {
            panic!("the drop target was answered with something other than the drag");
        };
        assert_eq!(notify.property, property, "the transfer was refused");
        let carried = target
            .get_property(true, window, property, mime, 0, u32::MAX / 4)
            .unwrap()
            .reply()
            .unwrap();
        assert_eq!(
            carried.value, PAYLOAD,
            "the X client received exactly what the drag carried"
        );

        let _ = server.kill();
        let _ = server.wait();
    }

    /// A transfer is written in chunks the server will accept, and a server
    /// that reports an implausibly small limit still gets whole chunks rather
    /// than none.
    #[test]
    fn a_transfer_is_chunked_to_what_the_server_accepts() {
        assert_eq!(transfer_chunk_bytes(262_144), 261_120);
        assert_eq!(transfer_chunk_bytes(2048), 1024);
        assert_eq!(transfer_chunk_bytes(0), 1024);
    }

    #[test]
    fn a_transfer_is_read_to_its_end_and_refused_past_its_ceiling() {
        let write = |bytes: &[u8]| {
            let (reader, writer) = new_pipe().expect("a pipe");
            let payload = bytes.to_vec();
            let thread = std::thread::spawn(move || {
                use std::io::Write as _;
                let mut file = std::fs::File::from(writer);
                let _ = file.write_all(&payload);
            });
            (reader, thread)
        };

        let (reader, thread) = write(b"file:///tmp/one\r\n");
        let read = read_until_end(reader, 1024, Duration::from_secs(5)).expect("a short transfer");
        thread.join().expect("the writer");
        assert_eq!(read, b"file:///tmp/one\r\n");

        let large = vec![b'u'; 128 * 1024];
        let (reader, thread) = write(&large);
        let read = read_until_end(reader, 1024 * 1024, Duration::from_secs(5))
            .expect("a transfer larger than one read");
        thread.join().expect("the writer");
        assert_eq!(read, large);

        let (reader, thread) = write(&large);
        let refused = read_until_end(reader, 1024, Duration::from_secs(5));
        let _ = thread.join();
        assert!(
            refused.is_err(),
            "a transfer past its ceiling is refused rather than collected"
        );
    }
}
