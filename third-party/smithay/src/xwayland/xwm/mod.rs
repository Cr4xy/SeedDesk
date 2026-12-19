//!
//! Xwayland Window Manager module
//!
//! Provides an [`X11Wm`] type, which will register itself as a window manager
//! for a previously spawned Xwayland instances, allowing
//! backwards-compatibility by seamlessly integrating X11 windows into a wayland
//! compositor.
//!
//! To use this functionality you must first spawn an
//! [`XWayland`](super::XWayland) instance to attach a [`X11Wm`] to.
//!
//! # Associating an [`X11Surface`] with a [`WlSurface`][wayland_server::protocol::wl_surface::WlSurface]
//!
//! When an X11 window is created, XWayland will associate it with a
//! `wl_surface` that it creates via the wayland connection. This happens in two
//! steps:
//!
//!  - Via the [xwayland shell](crate::wayland::xwayland_shell) protocol, a
//!    serial number is set on the surface, and it is given the
//!    "xwayland_shell" role.
//!  - Via the X11 connection, a matching `WL_SURFACE_SERIAL` atom is set on the
//!    X11 window, which can be queried with
//!    [`X11Surface::wl_surface_serial()`].
//!
//! Note that these two steps can happen in any order.
//!
//! # Example
//!
//! ```no_run
//! #  use smithay::wayland::xwayland_shell::{XWaylandShellHandler, XWaylandShellState};
//! #  use smithay::wayland::selection::SelectionTarget;
//! #  use smithay::xwayland::{XWayland, XWaylandEvent, X11Wm, X11Surface, XwmHandler, xwm::{XwmId, ResizeEdge, Reorder}};
//! #  use smithay::utils::{Rectangle, Logical};
//! #  use std::os::unix::io::OwnedFd;
//! #  use std::process::Stdio;
//! #
//! struct State { /* ... */ }
//! # impl XWaylandShellHandler for State {
//! #     fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
//! #         unreachable!()
//! #     }
//! # }
//! impl XwmHandler for State {
//!     fn xwm_state(&mut self, xwm: XwmId) -> &mut X11Wm {
//!         // ...
//! #       unreachable!()
//!     }
//!     fn new_window(&mut self, xwm: XwmId, window: X11Surface) { /* ... */ }
//!     fn new_override_redirect_window(&mut self, xwm: XwmId, window: X11Surface) { /* ... */ }
//!     fn map_window_request(&mut self, xwm: XwmId, window: X11Surface) { /* ... */ }
//!     fn mapped_override_redirect_window(&mut self, xwm: XwmId, window: X11Surface) { /* ... */ }
//!     fn unmapped_window(&mut self, xwm: XwmId, window: X11Surface) { /* ... */ }
//!     fn destroyed_window(&mut self, xwm: XwmId, window: X11Surface) { /* ... */ }
//!     fn configure_request(&mut self, xwm: XwmId, window: X11Surface, x: Option<i32>, y: Option<i32>, w: Option<u32>, h: Option<u32>, reorder: Option<Reorder>) { /* ... */ }
//!     fn configure_notify(&mut self, xwm: XwmId, window: X11Surface, geometry: Rectangle<i32, Logical>, above: Option<u32>) { /* ... */ }
//!     fn resize_request(&mut self, xwm: XwmId, window: X11Surface, button: u32, resize_edge: ResizeEdge) { /* ... */ }
//!     fn move_request(&mut self, xwm: XwmId, window: X11Surface, button: u32) { /* ... */ }
//!     fn send_selection(&mut self, xwm: XwmId, selection: SelectionTarget, mime_type: String, fd: OwnedFd) { /* ... */ }
//! }
//! #
//! # let dh = unreachable!();
//! # let handle: smithay::reexports::calloop::LoopHandle<'static, State> = unreachable!();
//!
//! let (xwayland, client) = XWayland::spawn(
//!     &dh,
//!     None,
//!     std::iter::empty::<(String, String)>(),
//!     true,
//!     Stdio::null(),
//!     Stdio::null(),
//!     |_| (),
//! )
//! .expect("failed to start XWayland");

//! let ret = handle.insert_source(xwayland, move |event, _, data| match event {
//!     XWaylandEvent::Ready {
//!         x11_socket,
//!         display_number: _,
//!     } => {
//!         let wm = X11Wm::start_wm(
//!             handle.clone(),
//!             x11_socket,
//!             client.clone(),
//!         )
//!         .expect("Failed to attach X11 Window Manager");
//!         
//!         // store the WM somewhere
//!     }
//!     XWaylandEvent::Error => eprintln!("XWayland failed to start!"),
//! }); if let Err(e) = ret { tracing::error!( "Failed to insert the
//! XWaylandSource into the event loop: {}", e ); }
//! ```

use crate::{
    output::Output,
    utils::{
        x11rb::{HeldEventRules, X11Source, MAX_HELD_X_EVENTS},
        Client, Logical, Point, Rectangle, Size,
    },
    wayland::{
        selection::SelectionTarget,
        xwayland_shell::{self, XWaylandShellHandler},
    },
};
use atomic_float::AtomicF64;
use calloop::{generic::Generic, Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use rustix::fs::OFlags;
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    fmt,
    os::unix::{
        io::{AsFd, BorrowedFd, OwnedFd},
        net::UnixStream,
    },
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tracing::{debug, debug_span, error, info, trace, warn};
use wayland_server::Resource;

pub use x11rb::protocol::xproto::Window as X11Window;
use x11rb::{
    connection::Connection as _,
    errors::{ReplyError, ReplyOrIdError},
    protocol::{
        composite::{ConnectionExt as _, Redirect},
        randr::{ConnectionExt, Notify, NotifyMask},
        render::{ConnectionExt as _, CreatePictureAux, PictureWrapper},
        xfixes::{ConnectionExt as _, SelectionEventMask},
        xproto::{
            Atom, AtomEnum, ChangeWindowAttributesAux, ConfigWindow, ConfigureNotifyEvent,
            ConfigureWindowAux, ConnectionExt as _, CreateGCAux, CreateWindowAux, CursorWrapper, EventMask,
            FontWrapper, GcontextWrapper, GetAtomNameReply, GetPropertyReply, ImageFormat, PixmapWrapper, PropMode, Property,
            QueryExtensionReply, Screen, SelectionNotifyEvent, SelectionRequestEvent, StackMode, WindowClass,
            CONFIGURE_NOTIFY_EVENT, SELECTION_NOTIFY_EVENT,
        },
        ErrorKind, Event,
    },
    rust_connection::{ConnectionError, DefaultStream, RustConnection},
    wrapper::ConnectionExt as _,
    COPY_DEPTH_FROM_PARENT,
};

pub mod settings;
use settings::{NameError, Value, XSettings};
mod surface;
pub use self::surface::*;
mod watched;
use watched::{Waiting, XwmConnection};
pub use watched::XwmServerWaits;

// copied from wlroots - docs say "maximum size can vary widely depending on the implementation"
// and there is no way to query the maximum size, you just get a non-descriptive `Length` error...
const INCR_CHUNK_SIZE: usize = 64 * 1024;

// A selection owner's TARGETS list is read in one request of at most this
// many atoms, and whatever follows is ignored. Every request here blocks the
// compositor's event loop until the X server answers, and an owner that kept
// appending to its TARGETS property could keep a read in batches going for
// ever. Programs offer a few dozen formats; 1024 sits far above that, costs
// at most 4 KiB in one reply and is as many as a Wayland data source may
// offer at all.
const MAX_SELECTION_TARGETS: u32 = 1024;

// The longest target name kept. X atom names may be 65535 bytes long, but
// each name is handed on as one `wl_data_offer.offer` message, which must fit
// a Wayland message and libwayland's far smaller connection buffer: a longer
// one breaks the receiving client's connection. Real MIME names stay under
// about 100 bytes. A longer name is left out, never shortened into another.
const MAX_SELECTION_TARGET_NAME_BYTES: usize = 1024;

// The most bytes of target names kept for one selection, in the owner's
// order; the names after the one that would pass it are left out. Up to 1024
// names of 1 KiB each would otherwise be held for as long as the selection
// stands and copied again to every handler, all on the event loop. Real
// lists stay under a few KiB, and a Wayland data source may offer no more
// than 64 KiB of names either.
const MAX_SELECTION_TARGET_NAMES_BYTES: usize = 64 * 1024;

// The most incoming transfers one selection keeps at once, so 32 for an XWM.
// A transfer whose owner never answers is otherwise kept for ever with its
// pipe and requestor window, and a reader that gave up is not noticed while
// the transfer waits for the owner. A paste reads one format and keeping a
// copy reads a handful, so 16 at once leaves room for several pastes beside
// a copy being kept; the oldest is given up for a new one past that.
const MAX_INCOMING_TRANSFERS: usize = 16;

// The most outgoing transfers one selection keeps at once, so 32 for an XWM.
// A requestor that never acknowledges an INCR chunk, or whose window is gone
// without the window manager hearing of it, otherwise keeps the transfer's
// pipe, event source and chunk of up to 64 KiB for ever, one per requestor
// window. A paste asks for one format at a time, so the bound incoming
// transfers have leaves room for several programs pasting at once.
const MAX_OUTGOING_TRANSFERS: usize = MAX_INCOMING_TRANSFERS;

// Selection data is read from the owner's property in slices of this many
// 32-bit units (256 KiB), and the next slice only once the previous one has
// been written to the reader's pipe. Reading the whole property at once asked
// the X server for up to 2 GiB in one reply, which the event loop had to
// receive and hold before any of it reached the reader. A transfer holds at
// most one slice, and even a picture of tens of megabytes takes only a few
// hundred round trips.
const SELECTION_SLICE_WORDS: u32 = 64 * 1024;

#[allow(missing_docs)]
mod atoms {
    x11rb::atom_manager! {
        /// Atoms used by the XWM and X11Surface types
        pub Atoms:
        AtomsCookie {
            // wayland-stuff
            WL_SURFACE_ID,
            WL_SURFACE_SERIAL,

            // private
            _SMITHAY_CLOSE_CONNECTION,

            // data formats
            UTF8_STRING,
            TEXT,

            // client -> server
            WM_HINTS,
            WM_PROTOCOLS,
            WM_TAKE_FOCUS,
            WM_DELETE_WINDOW,
            WM_CHANGE_STATE,
            _NET_WM_NAME,
            _NET_WM_MOVERESIZE,
            _NET_WM_FULLSCREEN_MONITORS,
            _NET_WM_PID,
            _NET_WM_WINDOW_TYPE,
            _NET_WM_WINDOW_TYPE_DROPDOWN_MENU,
            _NET_WM_WINDOW_TYPE_DIALOG,
            _NET_WM_WINDOW_TYPE_MENU,
            _NET_WM_WINDOW_TYPE_NOTIFICATION,
            _NET_WM_WINDOW_TYPE_NORMAL,
            _NET_WM_WINDOW_TYPE_POPUP_MENU,
            _NET_WM_WINDOW_TYPE_SPLASH,
            _NET_WM_WINDOW_TYPE_TOOLBAR,
            _NET_WM_WINDOW_TYPE_TOOLTIP,
            _NET_WM_WINDOW_TYPE_UTILITY,
            _NET_WM_STATE_MODAL,
            _MOTIF_WM_HINTS,
            _NET_STARTUP_ID,

            // server -> client
            WM_S0,
            WM_STATE,
            _NET_WM_CM_S0,
            _NET_SUPPORTED,
            _NET_ACTIVE_WINDOW,
            _NET_CLIENT_LIST,
            _NET_CLIENT_LIST_STACKING,
            _NET_WM_PING,
            _NET_WM_STATE,
            _NET_WM_STATE_MAXIMIZED_VERT,
            _NET_WM_STATE_MAXIMIZED_HORZ,
            _NET_WM_STATE_HIDDEN,
            _NET_WM_STATE_FULLSCREEN,
            _NET_WM_STATE_FOCUSED,
            _NET_SUPPORTING_WM_CHECK,
            _XSETTINGS_SETTINGS,

            // selection
            _WL_SELECTION,
            CLIPBOARD_MANAGER,
            CLIPBOARD,
            PRIMARY,
            TARGETS,
            TIMESTAMP,
            INCR,
            DELETE,
            _XSETTINGS_S0,
        }
    }
}
pub use self::atoms::Atoms;

use super::XWaylandClientData;

crate::utils::ids::id_gen!(xwm_id);

/// Id of an X11 WM
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct XwmId(usize);

/// Window asks to be re-stacked
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reorder {
    /// to the top of the stack
    Top,
    /// directly above the given window id
    Above(X11Window),
    /// directly below the given window id
    Below(X11Window),
    /// to the bottom of the stack
    Bottom,
}

enum StackingDirection {
    Downwards,
    Upwards,
}

impl StackingDirection {
    fn pos_comparator(&self, pos: usize, last_pos: usize) -> bool {
        match self {
            Self::Downwards => last_pos < pos,
            Self::Upwards => last_pos > pos,
        }
    }

    fn stack_mode(&self) -> StackMode {
        match self {
            Self::Downwards => StackMode::BELOW,
            Self::Upwards => StackMode::ABOVE,
        }
    }
}

/// Handler trait for X11Wm interactions
pub trait XwmHandler {
    /// [`X11Wm`] getter for a given ID.
    fn xwm_state(&mut self, xwm: XwmId) -> &mut X11Wm;

    /// Fallible [`X11Wm`] getter for a given ID.
    ///
    /// Returns `None` once the compositor has torn down or retired this window
    /// manager so disconnect cleanup and late transfer callbacks can exit
    /// cleanly instead of panicking on a missing state entry.
    fn try_xwm_state(&mut self, xwm: XwmId) -> Option<&mut X11Wm> {
        Some(self.xwm_state(xwm))
    }

    /// A new X11 window was created.
    ///
    /// New windows are not mapped yet, but various information is already accessible.
    /// In general new windows will either stay in this state, if they serve secondary purposes
    /// or request to be mapped shortly afterwards.
    fn new_window(&mut self, xwm: XwmId, window: X11Surface);
    /// A new X11 window with the override redirect flag.
    ///
    /// New override_redirect windows are not mapped yet, but can become any time.
    /// Window manager are not supposed to manage these windows and thus cannot intercept
    /// most operations (including mapping).
    ///
    /// It is best to replicate their state in smithay as faithfully as possible (e.g. positioning)
    /// and don't touch their state in any way.
    fn new_override_redirect_window(&mut self, xwm: XwmId, window: X11Surface);
    /// Window requests to be mapped.
    ///
    /// To grant the wish you have to call `X11Surface::set_mapped(true)` for the window to become visible.
    fn map_window_request(&mut self, xwm: XwmId, window: X11Surface);
    /// Notification a window was mapped sucessfully
    fn map_window_notify(&mut self, xwm: XwmId, window: X11Surface) {
        let _ = (xwm, window);
    }
    /// Override redirect window was mapped.
    ///
    /// This is a notification. The XWM cannot prohibit override redirect windows to become mapped.
    fn mapped_override_redirect_window(&mut self, xwm: XwmId, window: X11Surface);
    /// Window was unmapped.
    fn unmapped_window(&mut self, xwm: XwmId, window: X11Surface);
    /// Window was destroyed
    fn destroyed_window(&mut self, xwm: XwmId, window: X11Surface);

    /// Window asks to be positioned or sized differently.
    ///
    /// Requests can be granted by calling [`X11Surface::configure`] with updated values.
    #[allow(clippy::too_many_arguments)]
    fn configure_request(
        &mut self,
        xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        reorder: Option<Reorder>,
    );
    /// Window was reconfigured.
    ///
    /// This call will be done as a notification for both normal and override-redirect windows.
    /// Override-redirect windows can modify their size, position and stack order at any time and the compositor
    /// should properly reflect these new values to avoid bugs.
    fn configure_notify(
        &mut self,
        xwm: XwmId,
        window: X11Surface,
        geometry: Rectangle<i32, Logical>,
        above: Option<X11Window>,
    );
    /// A window property has changed.
    fn property_notify(&mut self, xwm: XwmId, window: X11Surface, property: WmWindowProperty) {
        let _ = (xwm, window, property);
    }
    /// Window requests to be maximized.
    fn maximize_request(&mut self, xwm: XwmId, window: X11Surface) {
        let _ = (xwm, window);
    }
    /// Window requests to be unmaximized.
    fn unmaximize_request(&mut self, xwm: XwmId, window: X11Surface) {
        let _ = (xwm, window);
    }
    /// Window requests to be fullscreened.
    fn fullscreen_request(&mut self, xwm: XwmId, window: X11Surface) {
        let _ = (xwm, window);
    }
    /// Window requests to be unfullscreened.
    fn unfullscreen_request(&mut self, xwm: XwmId, window: X11Surface) {
        let _ = (xwm, window);
    }
    /// Window requests to be minimized.
    fn minimize_request(&mut self, xwm: XwmId, window: X11Surface) {
        let _ = (xwm, window);
    }
    /// Window requests to be unminimized.
    fn unminimize_request(&mut self, xwm: XwmId, window: X11Surface) {
        let _ = (xwm, window);
    }

    /// Window requests to be resized.
    ///
    /// The window will be holding a grab on the mouse button provided and requests
    /// to be resized on the edges passed.
    fn resize_request(&mut self, xwm: XwmId, window: X11Surface, button: u32, resize_edge: ResizeEdge);
    /// Window requests to be moved.
    ///
    /// The window will be holding a grab on the mouse button provided.
    fn move_request(&mut self, xwm: XwmId, window: X11Surface, button: u32);

    /// Window requests access to the given selection.
    fn allow_selection_access(&mut self, xwm: XwmId, selection: SelectionTarget) -> bool {
        let _ = (xwm, selection);
        false
    }

    /// The given selection is being read by an X client and needs to be written to the provided file descriptor
    fn send_selection(&mut self, xwm: XwmId, selection: SelectionTarget, mime_type: String, fd: OwnedFd) {
        let _ = (xwm, selection, mime_type, fd);
        panic!("`allow_selection_access` returned true without `send_selection` implementation to handle transfers.");
    }

    /// A selection's XFixes owner changed, before asynchronous TARGETS discovery.
    /// Compositors retaining recipient transfers can retire the old source
    /// immediately, even when discovery fails or a new selection is refused.
    /// This generic lifetime callback is a candidate for upstream reporting.
    fn selection_owner_changed(&mut self, xwm: XwmId, selection: SelectionTarget) {
        let _ = (xwm, selection);
    }

    /// A new selection was set by an X client with provided mime_types
    fn new_selection(&mut self, xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        let _ = (xwm, selection, mime_types);
    }

    /// A proviously set selection of an X client got cleared
    fn cleared_selection(&mut self, xwm: XwmId, selection: SelectionTarget) {
        let _ = (xwm, selection);
    }

    /// A selection source disappeared because its window was destroyed or
    /// its client disconnected, rather than explicitly clearing ownership.
    /// Keeping the XFixes reason lets clipboard backups respect valid clears.
    fn selection_source_destroyed(&mut self, xwm: XwmId, selection: SelectionTarget) {
        self.cleared_selection(xwm, selection);
    }

    /// The primary output of the randr protocol state was updated
    fn randr_primary_output_change(&mut self, xwm: XwmId, output_name: Option<String>) {
        let _ = (xwm, output_name);
    }

    /// WM has lost connection to X server
    fn disconnected(&mut self, _xwm: XwmId) {}
}

/// The runtime state of an reparenting XWayland window manager.
#[derive(Debug)]
pub struct X11Wm {
    id: XwmId,
    conn: Arc<XwmConnection>,
    client_scale: Arc<AtomicF64>,
    focus: Arc<std::sync::Mutex<X11Focus>>,
    screen: Screen,
    wm_window: X11Window,
    atoms: Atoms,
    xsettings: XSettings,
    randr_primary: u32,

    pub(crate) unpaired_surfaces: HashMap<u64, X11Window>,
    sequences_to_ignore: BinaryHeap<Reverse<u16>>,

    // selections
    _xfixes_data: QueryExtensionReply,
    clipboard: XWmSelection,
    primary: XWmSelection,
    transfers_alive: Arc<AtomicBool>,

    pub(crate) windows: Vec<X11Surface>,
    // oldest mapped -> newest
    client_list: Vec<X11Window>,
    // bottom -> top
    client_list_stacking: Vec<X11Window>,

    /// SeedDesk patch: a window was refused for `MAX_TRACKED_WINDOWS` and
    /// none was admitted well below it since, so later refusals are not
    /// named at warn again.
    refusing_windows: bool,

    span: tracing::Span,
}

/// SeedDesk patch: most top-level X windows one window manager tracks. Every
/// tracked window is searched by every X event and by its own destruction,
/// so the count bounds that work; it is far above any program's use. A window
/// created past it is never managed. An ordinary one stays unmapped: its map
/// request finds no window and is ignored, as for any window the manager does
/// not know. An override-redirect one (a menu or tooltip its program places
/// itself) is still mapped by the X server, which Xwayland gives a surface
/// with a serial, but the desktop never pairs or shows it.
const MAX_TRACKED_WINDOWS: usize = 4096;

impl Drop for X11Wm {
    fn drop(&mut self) {
        self.transfers_alive.store(false, Ordering::Release);
        // TODO: Not really needed for Xwayland, but maybe cleanup set root properties?
        let _ = self.conn.destroy_window(self.wm_window);
        xwm_id::remove(self.id.0);
    }
}

#[derive(Debug)]
struct XWmSelection {
    atom: Atom,
    type_: SelectionTarget,

    conn: Arc<XwmConnection>,
    window: X11Window,
    owner: X11Window,
    mime_types: Vec<String>,
    external_targets: Vec<(String, Atom)>,
    discovery: Option<SelectionDiscovery>,
    timestamp: u32,

    incoming: Vec<IncomingTransfer>,
    outgoing: Vec<OutgoingTransfer>,
}

#[derive(Debug)]
struct SelectionDiscovery {
    owner: X11Window,
    requestor: X11Window,
    timestamp: u32,
}

impl SelectionDiscovery {
    fn matches(&self, owner: X11Window, event: &SelectionNotifyEvent, property: Atom) -> bool {
        self.owner == owner
            && self.requestor == event.requestor
            && self.timestamp == event.time
            && event.property == property
    }

    /// Whether `event` is the current owner's refusal of this discovery,
    /// whatever property and target the refusal names.
    fn refused_by(&self, owner: X11Window, event: &SelectionNotifyEvent) -> bool {
        self.matches(owner, event, event.property)
    }
}

struct IncomingTransfer {
    conn: Arc<XwmConnection>,
    token: Option<RegistrationToken>,
    window: X11Window,
    /// The reader's pipe, shared with the event source writing to it, so
    /// that a reader which gave up is noticed while the source is disabled.
    fd: Arc<OwnedFd>,

    /// Whether the owner has answered the conversion. Only its first answer
    /// is read: a repeated notification would read the property again.
    answered: bool,
    incr: bool,
    incr_chunk: IncrChunk,
    stream: SelectionStream,
    incr_done: bool,
}

impl fmt::Debug for IncomingTransfer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IncomingTransfer")
            .field("conn", &"...")
            .field("token", &self.token)
            .field("window", &self.window)
            .field("answered", &self.answered)
            .field("incr", &self.incr)
            .field("incr_chunk", &self.incr_chunk)
            .field("stream", &self.stream)
            .field("incr_done", &self.incr_done)
            .finish()
    }
}

/// What an owner's answer to a conversion holds.
#[derive(Debug)]
enum SelectionAnswer {
    /// The first slice of the selection's bytes.
    Data(GetPropertyReply),
    /// An INCR announcement: the bytes follow in chunks.
    Incr,
    /// An INCR announcement longer than the slice read. The read does not
    /// delete it, so the owner would wait for that deletion while the
    /// transfer waited for a chunk.
    MalformedIncr,
}

// An INCR announcement contains a size hint, not selection bytes. Its
// contents are not checked: ICCCM makes it one CARD32, but xclip announces
// with no value at all. Only one too long to be read, and so deleted, whole
// would stall the handshake.
fn selection_answer(prop: GetPropertyReply, incr_atom: Atom) -> SelectionAnswer {
    if prop.type_ != incr_atom {
        SelectionAnswer::Data(prop)
    } else if prop.bytes_after == 0 {
        SelectionAnswer::Incr
    } else {
        SelectionAnswer::MalformedIncr
    }
}

/// A target of a selection owner's TARGETS list whose MIME name is either
/// known already or asked of the X server, its answer read later.
enum TargetName<'c> {
    Known(String, Atom),
    Asked(x11rb::cookie::Cookie<'c, XwmConnection, GetAtomNameReply>, Atom),
}

/// The distinct atoms of a TARGETS reply, in the owner's order and no more
/// than [`MAX_SELECTION_TARGETS`] of them, or `None` when the reply is no
/// list of atoms. An atom listed twice would only cost a second name lookup.
fn distinct_target_atoms(prop: &GetPropertyReply) -> Option<Vec<Atom>> {
    if prop.type_ != Atom::from(AtomEnum::ATOM) || prop.format != 32 {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    Some(
        prop.value32()?
            .take(MAX_SELECTION_TARGETS as usize)
            .filter(|atom| seen.insert(*atom))
            .collect(),
    )
}

/// The targets kept of an owner's resolved TARGETS names, in its order: those
/// that look like a MIME type and are no longer than
/// [`MAX_SELECTION_TARGET_NAME_BYTES`], until their total would pass
/// [`MAX_SELECTION_TARGET_NAMES_BYTES`]. `names` is not read past that point.
fn retained_targets<E>(
    names: impl IntoIterator<Item = Result<(String, Atom), E>>,
) -> Result<Vec<(String, Atom)>, E> {
    let mut targets = Vec::new();
    let mut bytes = 0_usize;
    for target in names {
        let (name, atom) = target?;
        // hopefully a mime-type
        if !name.contains('/') {
            continue;
        }
        if name.len() > MAX_SELECTION_TARGET_NAME_BYTES {
            debug!(bytes = name.len(), "Ignoring a selection target name too long to offer");
            continue;
        }
        bytes += name.len();
        if bytes > MAX_SELECTION_TARGET_NAMES_BYTES {
            debug!(
                limit = MAX_SELECTION_TARGET_NAMES_BYTES,
                "Ignoring the selection owner's target names beyond the limit"
            );
            break;
        }
        targets.push((name, atom));
    }
    Ok(targets)
}

/// One INCR property belongs to the buffered chunk until its bytes drain.
/// Deletion is its acknowledgement, so neither a queued notification nor a
/// repeated write callback may consume or acknowledge that property twice.
#[derive(Debug, Default)]
struct IncrChunk {
    buffered: bool,
}

impl IncrChunk {
    fn read(
        &mut self,
        read: impl FnOnce(bool) -> Result<Option<GetPropertyReply>, ReplyOrIdError>,
    ) -> Result<Option<GetPropertyReply>, ReplyOrIdError> {
        if self.buffered {
            return Ok(None);
        }
        let property = read(false)?;
        self.buffered = property.as_ref().is_some_and(|property| property.value_len != 0);
        Ok(property)
    }

    fn acknowledge(
        &mut self,
        delete: impl FnOnce() -> Result<(), ReplyOrIdError>,
    ) -> Result<(), ReplyOrIdError> {
        if self.buffered {
            delete()?;
            self.buffered = false;
        }
        Ok(())
    }
}

/// The bytes of one selection property on their way to a reader's pipe. The
/// property is read a slice at a time, the next slice only once the previous
/// one has drained, so a transfer holds at most one slice however large the
/// selection is, and the reader's pace sets how fast the owner is read.
#[derive(Default)]
struct SelectionStream {
    data: Vec<u8>,
    /// How many bytes of `data` the pipe has already taken.
    written: usize,
    /// Where the property continues, in 32-bit units, while the server
    /// reported more of it after the slice held.
    next_slice: Option<u32>,
}

impl fmt::Debug for SelectionStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SelectionStream")
            .field("pending_bytes", &(self.data.len() - self.written))
            .field("next_slice", &self.next_slice)
            .finish()
    }
}

/// One slice of the selection property on `window`, starting `offset` 32-bit
/// units into it. With `delete` the server deletes the property when this
/// slice reaches its end, as ICCCM asks of a requestor that has read it all.
fn read_selection_slice(
    conn: &XwmConnection,
    atoms: &Atoms,
    window: X11Window,
    offset: u32,
    delete: bool,
) -> Result<Option<GetPropertyReply>, ReplyOrIdError> {
    Ok(conn
        .get_property(
            delete,
            window,
            atoms._WL_SELECTION,
            AtomEnum::ANY,
            offset,
            SELECTION_SLICE_WORDS,
        )?
        .reply_unchecked()?)
}

impl SelectionStream {
    /// Holds the slice read `offset` 32-bit units into the property as what
    /// to write next. Called only once the previous slice has drained.
    fn accept(&mut self, offset: u32, reply: GetPropertyReply) {
        debug_assert!(self.is_drained(), "a slice replaced unwritten bytes");
        // More follows only after a full slice, whose length is whole units.
        self.next_slice = (reply.bytes_after != 0)
            .then(|| u32::try_from(reply.value.len() / 4).ok())
            .flatten()
            .filter(|&words| words != 0)
            .and_then(|words| offset.checked_add(words));
        self.data = reply.value;
        self.written = 0;
    }

    fn is_drained(&self) -> bool {
        self.written == self.data.len()
    }

    /// Writes what it holds to `fd`, answering whether all of it is written.
    fn write(&mut self, fd: BorrowedFd<'_>) -> std::io::Result<bool> {
        if !self.is_drained() {
            self.written += rustix::io::write(fd, &self.data[self.written..])?;
        }
        Ok(self.is_drained())
    }

    /// Once drained, reads the property's next slice with `read`, answering
    /// whether one was read and now waits to be written. A property that
    /// vanished or shrank in between has been read as far as it goes.
    fn read_next(
        &mut self,
        read: impl FnOnce(u32) -> Result<Option<GetPropertyReply>, ReplyOrIdError>,
    ) -> Result<bool, ReplyOrIdError> {
        if !self.is_drained() {
            return Ok(false);
        }
        let Some(offset) = self.next_slice.take() else {
            return Ok(false);
        };
        match read(offset)? {
            Some(reply) if !reply.value.is_empty() => {
                self.accept(offset, reply);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

impl IncomingTransfer {
    fn destroy<D>(mut self, handle: &LoopHandle<'_, D>) {
        if let Some(token) = self.token.take() {
            handle.remove(token);
        }
    }

    /// Whether the reader has closed its end, so nothing written would ever
    /// be read.
    fn reader_hung_up(&self) -> bool {
        peer_hung_up(self.fd.as_fd())
    }
}

/// Whether the other end of the pipe or socket `fd` is one end of is
/// closed, asked without waiting.
fn peer_hung_up(fd: BorrowedFd<'_>) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec};
    // A hang-up and an error are reported whatever is asked for.
    let mut fds = [PollFd::new(&fd, PollFlags::empty())];
    let now = Timespec { tv_sec: 0, tv_nsec: 0 };
    rustix::event::poll(&mut fds, Some(&now)).is_ok()
        && fds[0].revents().intersects(PollFlags::ERR | PollFlags::HUP)
}

impl Drop for IncomingTransfer {
    fn drop(&mut self) {
        let _ = self.conn.destroy_window(self.window);
        if self.token.is_some() {
            tracing::warn!(
                ?self,
                "IncomingTransfer freed before being removed from EventLoop"
            );
        }
    }
}

mod outgoing;
use outgoing::{OutgoingStream, Step as OutgoingStep};

struct OutgoingTransfer {
    conn: Arc<XwmConnection>,
    token: Option<RegistrationToken>,
    /// The writer's pipe, shared with the event source reading it, so that a
    /// writer which finished or gave up is noticed while the source is
    /// disabled.
    fd: Arc<OwnedFd>,
    stream: OutgoingStream,
    request: SelectionRequestEvent,
}
impl fmt::Debug for OutgoingTransfer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutgoingTransfer")
            .field("token", &self.token)
            .field("stream", &self.stream)
            .field("request", &self.request)
            .finish()
    }
}
impl OutgoingTransfer {
    fn flush_data(&mut self) -> Result<(), ReplyOrIdError> {
        self.conn.change_property8(
            PropMode::REPLACE,
            self.request.requestor,
            self.request.property,
            self.request.target,
            &self.stream.data,
        )?;
        self.conn.flush()?;
        self.stream.data.clear();
        Ok(())
    }
    fn destroy<D>(mut self, handle: &LoopHandle<'_, D>) {
        if let Some(token) = self.token.take() {
            handle.remove(token);
        }
    }

    /// Whether the writer has closed its end, so the transfer waits only
    /// for its requestor.
    fn writer_hung_up(&self) -> bool {
        peer_hung_up(self.fd.as_fd())
    }
}

impl Drop for OutgoingTransfer {
    fn drop(&mut self) {
        if self.token.is_some() {
            tracing::warn!(
                ?self,
                "OutgoingTransfer freed before being removed from EventLoop"
            );
        }
    }
}

impl XWmSelection {
    /// Makes room for one more incoming transfer: gives up those whose
    /// reader has closed its end, then the oldest while
    /// [`MAX_INCOMING_TRANSFERS`] are kept. Each given up closes its pipe and
    /// destroys its requestor window, which tells the owner, if it is still
    /// answering, that nobody reads it any more.
    fn retire_incoming<D>(&mut self, handle: &LoopHandle<'_, D>) {
        self.retire_incoming_to(handle, MAX_INCOMING_TRANSFERS.saturating_sub(1));
    }

    fn retire_incoming_to<D>(&mut self, handle: &LoopHandle<'_, D>, max_keep: usize) {
        if max_keep == 0 {
            for transfer in self.incoming.drain(..) {
                transfer.destroy(handle);
            }
            return;
        }
        let mut i = 0;
        while i < self.incoming.len() {
            if self.incoming[i].reader_hung_up() {
                debug!(window = self.incoming[i].window, "Forgetting a transfer nobody reads");
                self.incoming.remove(i).destroy(handle);
            } else {
                i += 1;
            }
        }
        while self.incoming.len() > max_keep {
            let oldest = self.incoming.remove(0);
            debug!(
                window = oldest.window,
                limit = MAX_INCOMING_TRANSFERS,
                "Giving up the oldest incoming transfer for a new one"
            );
            oldest.destroy(handle);
        }
    }

    /// Makes room for one more outgoing transfer while
    /// [`MAX_OUTGOING_TRANSFERS`] are kept: gives up one whose writer has
    /// closed its end, or else the oldest, until there is room. Giving one up
    /// closes its pipe and drops the chunk it holds. A requestor not yet
    /// answered is refused; one in the middle of INCR keeps its property,
    /// which is the requestor's own.
    fn retire_outgoing<D>(&mut self, handle: &LoopHandle<'_, D>) {
        self.retire_outgoing_to(handle, MAX_OUTGOING_TRANSFERS.saturating_sub(1), true);
    }

    fn retire_outgoing_to<D>(
        &mut self,
        handle: &LoopHandle<'_, D>,
        max_keep: usize,
        notify_refusal: bool,
    ) {
        if max_keep == 0 {
            for transfer in self.outgoing.drain(..) {
                if notify_refusal && !transfer.stream.incr {
                    let _ = send_selection_notify_resp(&transfer.conn, &transfer.request, false);
                }
                transfer.destroy(handle);
            }
            return;
        }
        while self.outgoing.len() > max_keep {
            let pos = self
                .outgoing
                .iter()
                .position(OutgoingTransfer::writer_hung_up)
                .unwrap_or(0);
            let transfer = self.outgoing.remove(pos);
            debug!(
                requestor = transfer.request.requestor,
                limit = MAX_OUTGOING_TRANSFERS,
                "Giving up an outgoing transfer for a new one"
            );
            // Only INCR answers before the writer's last byte is read.
            if notify_refusal && !transfer.stream.incr {
                let _ = send_selection_notify_resp(&transfer.conn, &transfer.request, false);
            }
            transfer.destroy(handle);
        }
    }

    /// Idempotently retires and removes every active incoming and outgoing
    /// selection transfer registered on `handle`.
    fn shutdown_transfers<D>(&mut self, handle: &LoopHandle<'_, D>) {
        self.retire_incoming_to(handle, 0);
        self.retire_outgoing_to(handle, 0, false);
    }

    fn clear_external_targets(&mut self) {
        self.external_targets.clear();
        if let Some(discovery) = self.discovery.take() {
            let _ = self.conn.destroy_window(discovery.requestor);
        }
    }

    fn new(
        conn: &Arc<XwmConnection>,
        screen: &Screen,
        atoms: &Atoms,
        atom: Atom,
    ) -> Result<Self, ReplyOrIdError> {
        let window = conn.generate_id()?;
        conn.create_window(
            screen.root_depth,
            window,
            screen.root,
            0,
            0,
            10,
            10,
            0,
            WindowClass::INPUT_OUTPUT,
            screen.root_visual,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?;

        if atom == atoms.CLIPBOARD {
            conn.set_selection_owner(window, atoms.CLIPBOARD_MANAGER, x11rb::CURRENT_TIME)?;
        }
        conn.xfixes_select_selection_input(
            window,
            atom,
            SelectionEventMask::SET_SELECTION_OWNER
                | SelectionEventMask::SELECTION_WINDOW_DESTROY
                | SelectionEventMask::SELECTION_CLIENT_CLOSE,
        )?;
        conn.flush()?;

        let selection = match atom {
            x if x == atoms.CLIPBOARD => SelectionTarget::Clipboard,
            x if x == atoms.PRIMARY => SelectionTarget::Primary,
            _ => unreachable!(),
        };

        debug!(
            selection_window = ?window,
            ?selection,
            ?atom,
            "Selection init",
        );

        Ok(XWmSelection {
            atom,
            type_: selection,
            conn: conn.clone(),
            window,
            owner: window,
            mime_types: Vec::new(),
            external_targets: Vec::new(),
            discovery: None,
            timestamp: x11rb::CURRENT_TIME,
            incoming: Vec::new(),
            outgoing: Vec::new(),
        })
    }
}

impl Drop for XWmSelection {
    fn drop(&mut self) {
        self.clear_external_targets();
        let _ = self.conn.destroy_window(self.window);
    }
}

/// Edge values for resizing
///
// These values are used to indicate which edge of a surface is being dragged in a resize operation.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum ResizeEdge {
    Top,
    Bottom,
    Left,
    TopLeft,
    BottomLeft,
    Right,
    TopRight,
    BottomRight,
}

/// Errors generated working with Xwm Selections
#[derive(thiserror::Error, Debug)]
pub enum SelectionError {
    /// X11 Error occured setting the selection
    #[error(transparent)]
    X11Error(#[from] ReplyOrIdError),
    /// Calloop error occured trying to register transfer with event loop
    #[error(transparent)]
    Calloop(#[from] calloop::Error),
    /// Unable to determine internal Atom for given mime-type
    #[error("Unable to determine ATOM matching mime-type")]
    UnableToDetermineAtom,
}

impl From<ConnectionError> for SelectionError {
    #[inline]
    fn from(err: ConnectionError) -> Self {
        SelectionError::X11Error(err.into())
    }
}

/// Errors generated updating XSETTINGS
#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    /// X11 Error occured updating XSETTINGS
    #[error(transparent)]
    X11Error(#[from] ConnectionError),
    /// A provided name isn't allowed
    #[error("Name '{name}' isn't valid: {error}")]
    NameError {
        /// Name that failed to parse
        name: String,
        #[source]
        /// Validation error
        error: NameError,
    },
}

/// Errors generated updating the primary output
#[derive(Debug, thiserror::Error)]
pub enum PrimaryOutputError {
    /// X11 Error occured updating xrandr primary output
    #[error(transparent)]
    X11Error(#[from] ReplyError),
    /// The output was unknown to Xwayland
    #[error("The provided output wasn't known to Xwayland")]
    OutputUnknown,
}

impl From<ConnectionError> for PrimaryOutputError {
    fn from(value: ConnectionError) -> Self {
        PrimaryOutputError::X11Error(value.into())
    }
}

impl X11Wm {
    /// Start a new window manager for a given Xwayland connection
    ///
    /// ## Arguments
    /// - `handle` is an eventloop handle used to queue up and handle incoming X11 events
    /// - `dh` is the corresponding display handle to the wayland connection of the Xwayland instance
    /// - `connection` is the corresponding x11 client connection of the Xwayland instance
    /// - `client` is the wayland client instance of the Xwayland instance
    pub fn start_wm<D>(
        handle: LoopHandle<'static, D>,
        connection: UnixStream,
        client: wayland_server::Client,
    ) -> Result<Self, Box<dyn std::error::Error>>
    where
        D: XwmHandler,
        D: xwayland_shell::XWaylandShellHandler,
        D: 'static,
    {
        Self::start(handle, connection, client, None)
    }

    /// [`Self::start_wm`], telling `waits` whenever the window manager begins
    /// and ends a call that can wait for its X server, from its first request
    /// to its last: the connection's setup, every request, flush and reply.
    pub fn start_wm_observed<D>(
        handle: LoopHandle<'static, D>,
        connection: UnixStream,
        client: wayland_server::Client,
        waits: Arc<dyn XwmServerWaits>,
    ) -> Result<Self, Box<dyn std::error::Error>>
    where
        D: XwmHandler,
        D: xwayland_shell::XWaylandShellHandler,
        D: 'static,
    {
        Self::start(handle, connection, client, Some(waits))
    }

    fn start<D>(
        handle: LoopHandle<'static, D>,
        connection: UnixStream,
        client: wayland_server::Client,
        waits: Option<Arc<dyn XwmServerWaits>>,
    ) -> Result<Self, Box<dyn std::error::Error>>
    where
        D: XwmHandler,
        D: xwayland_shell::XWaylandShellHandler,
        D: 'static,
    {
        let id = XwmId(xwm_id::next());
        let span = debug_span!("xwayland_wm", id = id.0);
        let _guard = span.enter();

        // Create an X11 connection. XWayland only uses screen 0.
        let screen = 0;
        let stream = DefaultStream::from_unix_stream(connection)?.0;
        let conn = {
            let _waiting = waits.as_deref().map(Waiting::begin);
            RustConnection::connect_to_stream(stream, screen)?
        };
        let source_waits = waits.clone();
        let conn = XwmConnection::new(conn, waits);
        let atoms = Atoms::new(&conn)?.reply()?;
        let screen = conn.setup().roots[0].clone();
        let randr_primary = conn.randr_get_output_primary(screen.root)?.reply()?.output;

        {
            let font = FontWrapper::open_font(&conn, "cursor".as_bytes())?;
            let cursor = CursorWrapper::create_glyph_cursor(
                &conn,
                font.font(),
                font.font(),
                68,
                69,
                0,
                0,
                0,
                u16::MAX,
                u16::MAX,
                u16::MAX,
            )?;

            // Actually become the WM by redirecting some operations
            conn.change_window_attributes(
                screen.root,
                &ChangeWindowAttributesAux::default()
                    .event_mask(
                        EventMask::SUBSTRUCTURE_REDIRECT
                            | EventMask::SUBSTRUCTURE_NOTIFY
                            | EventMask::PROPERTY_CHANGE,
                    )
                    // and also set a default root cursor in case downstream doesn't
                    .cursor(cursor.cursor()),
            )?;
            // Watch for primary output changes
            conn.randr_select_input(screen.root, NotifyMask::OUTPUT_CHANGE)?;
        }

        // Tell XWayland that we are the WM by acquiring the WM_S0 selection. No X11 clients are accepted before this.
        let win = conn.generate_id()?;
        conn.create_window(
            screen.root_depth,
            win,
            screen.root,
            // x, y, width, height, border width
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &Default::default(),
        )?;
        conn.set_selection_owner(win, atoms.WM_S0, x11rb::CURRENT_TIME)?;
        conn.set_selection_owner(win, atoms._NET_WM_CM_S0, x11rb::CURRENT_TIME)?;
        conn.composite_redirect_subwindows(screen.root, Redirect::MANUAL)?;

        // Set some EWMH properties
        conn.change_property32(
            PropMode::REPLACE,
            screen.root,
            atoms._NET_SUPPORTED,
            AtomEnum::ATOM,
            &[
                atoms._NET_WM_STATE,
                atoms._NET_WM_STATE_MAXIMIZED_HORZ,
                atoms._NET_WM_STATE_MAXIMIZED_VERT,
                atoms._NET_WM_STATE_HIDDEN,
                atoms._NET_WM_STATE_FULLSCREEN,
                atoms._NET_WM_STATE_MODAL,
                atoms._NET_WM_STATE_FOCUSED,
                atoms._NET_ACTIVE_WINDOW,
                atoms._NET_WM_MOVERESIZE,
                atoms._NET_CLIENT_LIST,
                atoms._NET_CLIENT_LIST_STACKING,
            ],
        )?;
        conn.change_property32(
            PropMode::REPLACE,
            screen.root,
            atoms._NET_CLIENT_LIST,
            AtomEnum::WINDOW,
            &[],
        )?;
        conn.change_property32(
            PropMode::REPLACE,
            screen.root,
            atoms._NET_CLIENT_LIST_STACKING,
            AtomEnum::WINDOW,
            &[],
        )?;
        conn.change_property32(
            PropMode::REPLACE,
            screen.root,
            atoms._NET_ACTIVE_WINDOW,
            AtomEnum::WINDOW,
            &[0],
        )?;
        conn.change_property32(
            PropMode::REPLACE,
            screen.root,
            atoms._NET_SUPPORTING_WM_CHECK,
            AtomEnum::WINDOW,
            &[win],
        )?;
        conn.change_property32(
            PropMode::REPLACE,
            win,
            atoms._NET_SUPPORTING_WM_CHECK,
            AtomEnum::WINDOW,
            &[win],
        )?;
        conn.change_property8(
            PropMode::REPLACE,
            win,
            atoms._NET_WM_NAME,
            atoms.UTF8_STRING,
            "Smithay X WM".as_bytes(),
        )?;
        debug!(window = win, "Created WM Window");
        let xsettings = XSettings::new(&conn, screen.root_depth, screen.root, &atoms)?;
        conn.flush()?;

        let conn = Arc::new(conn);
        // SeedDesk patch: bound held X events per X server, coalesce repeated
        // trailing property notifications, and report overflows before closing.
        let (limit, on_overflow) = match source_waits {
            Some(waits) => {
                let limit = waits.held_event_limit();
                let callback: Box<dyn FnOnce() + Send> = Box::new(move || waits.overflowed(limit));
                (limit, Some(callback))
            }
            None => (MAX_HELD_X_EVENTS, None),
        };
        let wl_selection = atoms._WL_SELECTION;
        let source = X11Source::with_rules(
            Arc::clone(conn.inner()),
            win,
            atoms._SMITHAY_CLOSE_CONNECTION,
            HeldEventRules {
                limit,
                repeats: Box::new(move |event| repeatable_property_change(event, wl_selection)),
                on_overflow,
            },
        )?;

        let client_data = client.get_data::<XWaylandClientData>().unwrap();
        let client_scale = client_data.compositor_state.clone_client_scale();

        // We need this for the commit hook.
        client_data.user_data().insert_if_missing(|| id);

        let _xfixes_data = conn
            .query_extension(x11rb::protocol::xfixes::X11_EXTENSION_NAME.as_bytes())?
            .reply_unchecked()?
            .ok_or(ConnectionError::UnsupportedExtension)?;
        if !_xfixes_data.present {
            return Err(ConnectionError::UnsupportedExtension.into());
        }
        conn.xfixes_query_version(1, 0)?.reply_unchecked()?; // we just need version 1 for clipboard monitoring

        let clipboard = XWmSelection::new(&conn, &screen, &atoms, atoms.CLIPBOARD)?;
        let primary = XWmSelection::new(&conn, &screen, &atoms, atoms.PRIMARY)?;

        drop(_guard);
        let wm = Self {
            id,
            conn,
            client_scale,
            focus: Default::default(),
            screen,
            atoms,
            xsettings,
            randr_primary,
            wm_window: win,
            _xfixes_data,
            clipboard,
            primary,
            transfers_alive: Arc::new(AtomicBool::new(true)),
            refusing_windows: false,
            unpaired_surfaces: Default::default(),
            sequences_to_ignore: Default::default(),
            windows: Vec::new(),
            client_list: Vec::new(),
            client_list_stacking: Vec::new(),
            span,
        };

        let event_handle = handle.clone();
        handle.insert_source(source, move |event, _, data| match event {
            calloop::channel::Event::Msg(event) => {
                if let Err(err) = handle_event(&event_handle, data, id, event) {
                    warn!(id = id.0, err = ?err, "Failed to handle X11 event");
                }
            }
            calloop::channel::Event::Closed => {
                handle_disconnected(&event_handle, data, id);
            }
        })?;
        Ok(wm)
    }

    /// Id of this X11 WM
    pub fn id(&self) -> XwmId {
        self.id
    }

    /// Number of Xwayland surfaces waiting for their Wayland commit (for the
    /// broker's tests).
    #[doc(hidden)]
    pub fn unpaired_surface_count(&self) -> usize {
        self.unpaired_surfaces.len()
    }

    /// Idempotently retires and removes all active incoming and outgoing
    /// clipboard and primary-selection transfer event sources registered on
    /// `handle`.
    ///
    /// Once called, no new selection transfer sources are started for this
    /// window manager and any late transfer callback exits cleanly with removal.
    pub fn shutdown_transfers<D>(&mut self, handle: &LoopHandle<'_, D>) {
        self.transfers_alive.store(false, Ordering::Release);
        self.clipboard.shutdown_transfers(handle);
        self.primary.shutdown_transfers(handle);
    }

    /// Raises a window in the internal X11 state
    ///
    /// Needs to be called to match raising of windows inside the compositor to keep the stacking order
    /// in sync with the compositor to avoid erroneous behavior.
    pub fn raise_window<'a, W: X11Relatable + 'a>(&mut self, window: &'a W) -> Result<(), ConnectionError> {
        if let Some(elem) = self.windows.iter().find(|s| window.is_window(s)) {
            if self.client_list_stacking.last() == Some(&elem.window_id()) {
                return Ok(());
            }

            let _guard = scopeguard::guard((), |_| {
                let _ = self.conn.ungrab_server();
                let _ = self.conn.flush();
            });
            self.conn.grab_server()?;
            self.conn.configure_window(
                elem.mapped_window_id().unwrap_or_else(|| elem.window_id()),
                &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
            )?;
            self.client_list_stacking.retain(|e| *e != elem.window_id());
            self.client_list_stacking.push(elem.window_id());
            self.conn.change_property32(
                PropMode::REPLACE,
                self.screen.root,
                self.atoms._NET_CLIENT_LIST_STACKING,
                AtomEnum::WINDOW,
                &self.client_list_stacking,
            )?;
        }
        Ok(())
    }

    fn update_stacking_order_impl<'a, W: X11Relatable + 'a>(
        &mut self,
        order: impl Iterator<Item = &'a W>,
        direction: StackingDirection,
    ) -> Result<(), ConnectionError> {
        let _guard = scopeguard::guard((), |_| {
            let _ = self.conn.ungrab_server();
            let _ = self.conn.flush();
        });
        self.conn.grab_server()?;

        let mut last_pos = None;
        let mut changed = false;

        for relatable in order {
            let stacking_ordered_elems: Vec<&X11Surface> = self
                .client_list_stacking
                .iter()
                .filter_map(|w| self.windows.iter().find(|s| s.window_id() == *w))
                .collect();
            let pos = stacking_ordered_elems.iter().position(|w| relatable.is_window(w));
            if let (Some(pos), Some(last_pos)) = (pos, last_pos) {
                if direction.pos_comparator(pos, last_pos) {
                    let sibling = stacking_ordered_elems[last_pos];
                    let sibling_id = self.client_list_stacking[last_pos];
                    let elem = stacking_ordered_elems[pos];
                    let elem_id = self.client_list_stacking.remove(pos);
                    self.conn.configure_window(
                        elem.mapped_window_id().unwrap_or(elem_id),
                        &ConfigureWindowAux::new()
                            .sibling(sibling.mapped_window_id().unwrap_or(sibling_id))
                            .stack_mode(direction.stack_mode()),
                    )?;
                    self.client_list_stacking.insert(last_pos, elem_id);
                    changed = true;
                    continue;
                }
            }

            if pos.is_some() {
                last_pos = pos;
            }
        }

        if changed {
            self.conn.change_property32(
                PropMode::REPLACE,
                self.screen.root,
                self.atoms._NET_CLIENT_LIST_STACKING,
                AtomEnum::WINDOW,
                &self.client_list_stacking,
            )?;
        }
        Ok(())
    }

    /// Updates the stacking order by matching provided windows downwards.
    ///
    /// This function reorders provided x11 windows in such a way,
    /// that windows inside the internal X11 stack follow the provided `order`
    /// without moving other windows around as much as possible. The internal stack
    /// stores windows bottom -> top, so order here is also bottom -> top.
    ///
    /// Window IDs unknown to this XWM will be ignored.
    /// The first window in `order` found will not be moved.
    ///
    /// If a window is encountered in `order` that is stacked below the first window,
    /// it will be moved to be directly above the previous window in `order`.
    /// E.g. Windows `C -> A -> B -> E` given in order with an internal stack of `D -> A -> B -> C`,
    /// will be reordered as `D -> C -> A -> B`. First `A` is moved to be directly
    /// above `C`, then `B`is moved to be directly above `A`.
    ///
    /// Windows in the internal stack, that are not present in `order`
    /// will be skipped over in the process.
    ///
    /// So if windows `A -> C` are given in order and the internal stack is `A -> B -> C`,
    /// no reordering will occur.
    ///
    /// See [`X11Wm::update_stacking_order_upwards`] for a variant of this algorithm,
    /// which works from the bottom up or [`X11Wm::raise_window`] for an easier but
    /// much more limited way to reorder.
    pub fn update_stacking_order_downwards<'a, W: X11Relatable + 'a>(
        &mut self,
        order: impl Iterator<Item = &'a W>,
    ) -> Result<(), ConnectionError> {
        self.update_stacking_order_impl(order, StackingDirection::Downwards)
    }

    /// Updates the stacking order by moving provided windows upwards.
    ///
    /// This function reorders provided x11 windows in such a way,
    /// that windows inside the internal X11 stack follow the provided `order`
    /// in reverse without moving other windows around as much as possible. The
    /// internal stack stores windows bottom -> top, so due to the reversal, order
    /// here is top -> bottom.
    ///
    /// Window IDs unknown to this XWM will be ignored.
    /// The first window in `order` found will not be moved.
    ///
    /// If a window is encountered in `order` that is stacked above the first window,
    /// it will be moved to be directly below the previous window in `order`.
    /// E.g. Windows C -> A -> B given in order with an internal stack of `D -> A -> B -> C`,
    /// will be reordered as `D -> B -> A -> C`. `A` is below `C`, so it isn't moved,
    /// then `B` is moved to be directly below `A`.
    ///
    /// Windows in the internal stack, that are not present in `order`
    /// will be skipped over in the process.
    ///
    /// So if windows `A -> C` are given in order and the internal stack is `C -> B -> A`,
    /// no reordering will occur.
    ///  
    /// See [`X11Wm::update_stacking_order_downwards`] for a variant of this algorithm,
    /// which works from the top down or [`X11Wm::raise_window`] for an easier but
    /// much more limited way to reorder.
    pub fn update_stacking_order_upwards<'a, W: X11Relatable + 'a>(
        &mut self,
        order: impl Iterator<Item = &'a W>,
    ) -> Result<(), ConnectionError> {
        self.update_stacking_order_impl(order, StackingDirection::Upwards)
    }

    /// Set the default cursor used by X clients.
    ///
    /// `pixels` is expected to be in `rgba`-format with each channel encoded as an u8.
    ///
    /// This function will panic, if `pixels` is not at least `size.w * size.h * 4` long.
    pub fn set_cursor(
        &mut self,
        pixels: &[u8],
        size: Size<u16, Logical>,
        hotspot: Point<u16, Logical>,
    ) -> Result<(), ReplyOrIdError> {
        assert!(pixels.len() >= size.w as usize * size.h as usize * 4usize);
        let pixmap = PixmapWrapper::create_pixmap(&*self.conn, 32, self.screen.root, size.w, size.h)?;
        let Some(render_format) = self
            .conn
            .render_query_pict_formats()?
            .reply_unchecked()?
            .unwrap_or_default()
            .formats
            .into_iter()
            .filter(|f| f.depth == 32)
            .map(|f| f.id)
            .next()
        else {
            return Err(ReplyOrIdError::ConnectionError(ConnectionError::UnknownError));
            // TODO proper error type
        };
        let picture = PictureWrapper::create_picture(
            &*self.conn,
            pixmap.pixmap(),
            render_format,
            &CreatePictureAux::new(),
        )?;
        {
            let gc = GcontextWrapper::create_gc(&*self.conn, pixmap.pixmap(), &CreateGCAux::new())?;
            self.conn.put_image(
                ImageFormat::Z_PIXMAP,
                pixmap.pixmap(),
                gc.gcontext(),
                size.w,
                size.h,
                0,
                0,
                0,
                32,
                pixels,
            )?;
        }
        let cursor = self.conn.generate_id()?;
        self.conn
            .render_create_cursor(cursor, picture.picture(), hotspot.x, hotspot.y)?;
        self.conn
            .change_window_attributes(self.screen.root, &ChangeWindowAttributesAux::new().cursor(cursor))?;
        let _ = self.conn.free_cursor(cursor);
        Ok(())
    }

    /// Notify Xwayland of a new selection.
    ///
    /// `mime_types` being `None` indicate there is no active selection anymore.
    pub fn new_selection(
        &mut self,
        selection: SelectionTarget,
        mime_types: Option<Vec<String>>,
    ) -> Result<(), ReplyOrIdError> {
        let selection = match selection {
            SelectionTarget::Clipboard => &mut self.clipboard,
            SelectionTarget::Primary => &mut self.primary,
        };

        selection.clear_external_targets();
        if let Some(mime_types) = mime_types {
            selection.mime_types = mime_types;
            self.conn
                .set_selection_owner(selection.window, selection.atom, x11rb::CURRENT_TIME)?;
        } else if selection.owner == selection.window {
            selection.mime_types = Vec::new();
            self.conn
                .set_selection_owner(x11rb::NONE, selection.atom, selection.timestamp)?;
        }

        Ok(())
    }

    /// Request to transfer the active `selection` for the provided `mime_type` to the provided file descriptor.
    pub fn send_selection<D>(
        &mut self,
        selection: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        loop_handle: LoopHandle<'_, D>,
    ) -> Result<(), SelectionError>
    where
        D: XwmHandler + 'static,
    {
        if !self.transfers_alive.load(Ordering::Acquire) {
            return Err(ConnectionError::IoError(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "X11 window manager transfers have shut down",
            ))
            .into());
        }

        let xwm_id = self.id();
        let transfers_alive = self.transfers_alive.clone();
        let selection = match selection {
            SelectionTarget::Clipboard => &mut self.clipboard,
            SelectionTarget::Primary => &mut self.primary,
        };

        info!(
            selection = ?selection.type_,
            ?mime_type,
            "Send request from XWayland",
        );

        let atom = match &*mime_type {
            "text/plain;charset=utf-8" => self.atoms.UTF8_STRING,
            "text/plain" => self.atoms.TEXT,
            x => selection
                .external_targets
                .iter()
                .find_map(|(name, atom)| (name == x).then_some(*atom))
                .ok_or(SelectionError::UnableToDetermineAtom)?,
        };

        debug!("Mime-type {:?} / Atom {:?}", mime_type, atom);

        selection.retire_incoming(&loop_handle);
        let incoming_window = self.conn.generate_id()?;
        self.conn.create_window(
            self.screen.root_depth,
            incoming_window,
            self.screen.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            self.screen.root_visual,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?;
        self.conn.convert_selection(
            incoming_window,
            selection.atom,
            atom,
            self.atoms._WL_SELECTION,
            x11rb::CURRENT_TIME,
        )?;

        if let Err(err) = rustix::fs::fcntl_setfl(&fd, OFlags::WRONLY | OFlags::NONBLOCK) {
            warn!(?err, "Failed to restrict wl file descriptor");
        }

        let fd = Arc::new(fd);
        let selection_type = selection.type_;
        let token = loop_handle
            .insert_source(
                Generic::new(fd.clone(), Interest::WRITE, Mode::Level),
                move |_, fd, data| {
                    Ok(dispatch_incoming_transfer(
                        data,
                        xwm_id,
                        &transfers_alive,
                        selection_type,
                        incoming_window,
                        fd,
                    ))
                },
            )
            .map_err(|err| err.error)?;
        if let Err(err) = loop_handle.disable(&token) {
            loop_handle.remove(token);
            return Err(err.into());
        }

        let transfer = IncomingTransfer {
            conn: self.conn.clone(),
            token: Some(token),
            window: incoming_window,
            fd,
            answered: false,
            incr: false,
            incr_chunk: IncrChunk::default(),
            stream: SelectionStream::default(),
            incr_done: false,
        };
        selection.incoming.push(transfer);

        self.conn.flush()?;
        Ok(())
    }

    /// How many transfers [`Self::send_selection`] started are still kept,
    /// each with its pipe and requestor window, across both selections.
    pub fn incoming_selection_transfers(&self) -> usize {
        self.clipboard.incoming.len() + self.primary.incoming.len()
    }

    /// How many transfers X clients asked for, each answered from
    /// [`XwmHandler::send_selection`]'s pipe, are still kept, across both
    /// selections.
    pub fn outgoing_selection_transfers(&self) -> usize {
        self.clipboard.outgoing.len() + self.primary.outgoing.len()
    }

    /// The names the X client owning `selection` offers, as read from its
    /// `TARGETS` answer in the step that hands them to
    /// [`XwmHandler::new_selection`].
    pub fn selection_targets(&self, selection: SelectionTarget) -> impl Iterator<Item = &str> {
        match selection {
            SelectionTarget::Clipboard => &self.clipboard,
            SelectionTarget::Primary => &self.primary,
        }
        .external_targets
        .iter()
        .map(|(name, _)| name.as_str())
    }

    /// Updates XSETTINGS with the newly provided name/value-pairs.
    pub fn set_xsettings(
        &mut self,
        settings: impl Iterator<Item = (String, Value)>,
    ) -> Result<(), SettingsError> {
        for (name, value) in settings {
            self.xsettings
                .set(name.clone(), value)
                .map_err(move |error| SettingsError::NameError { name, error })?;
        }

        self.xsettings.update(&self.conn)?;
        self.conn.flush()?;

        Ok(())
    }

    /// Replaces the X resource database (`RESOURCE_MANAGER` on the root
    /// window) with the provided text, or removes it when the text is empty.
    ///
    /// Xlib reads this property once, when a client opens its connection, so
    /// only clients that connect afterwards see the new database.
    pub fn set_resource_database(&mut self, database: &str) -> Result<(), ConnectionError> {
        if database.is_empty() {
            self.conn
                .delete_property(self.screen.root, AtomEnum::RESOURCE_MANAGER.into())?;
        } else {
            self.conn.change_property8(
                PropMode::REPLACE,
                self.screen.root,
                AtomEnum::RESOURCE_MANAGER,
                AtomEnum::STRING,
                database.as_bytes(),
            )?;
        }
        self.conn.flush()?;
        Ok(())
    }

    /// Whether this window manager's X server offers the protocol extension
    /// `name`. The answer is asked once per extension and remembered.
    pub fn offers_extension(&self, name: &'static str) -> Result<bool, ConnectionError> {
        use x11rb::connection::RequestConnection;
        Ok(self.conn.extension_information(name)?.is_some())
    }

    /// Gets the current primary output as advertised by xrandr
    pub fn get_randr_primary_output(&self) -> Result<Option<String>, ReplyError> {
        let current_primary = self
            .conn
            .randr_get_output_primary(self.screen.root)?
            .reply()?
            .output;
        if current_primary == x11rb::NONE {
            return Ok(None);
        }

        let res = self
            .conn
            .randr_get_screen_resources_current(self.screen.root)?
            .reply()?;
        let info = self
            .conn
            .randr_get_output_info(current_primary, res.config_timestamp)?
            .reply()?;
        Ok(Some(
            std::str::from_utf8(&info.name)
                .expect("X11 protocol violation, output name not utf-8")
                .to_string(),
        ))
    }

    /// Updates the primary output as advertised by xrandr
    pub fn set_randr_primary_output(&mut self, output: Option<&Output>) -> Result<(), PrimaryOutputError> {
        let current_primary = self
            .conn
            .randr_get_output_primary(self.screen.root)?
            .reply()?
            .output;
        let Some(output) = output else {
            if current_primary != x11rb::NONE {
                let cookie = self
                    .conn
                    .randr_set_output_primary(self.screen.root, x11rb::NONE)?;
                self.sequences_to_ignore
                    .push(Reverse(cookie.sequence_number() as u16));
            }
            return Ok(());
        };

        let res = self
            .conn
            .randr_get_screen_resources_current(self.screen.root)?
            .reply()?;
        for output_xid in res.outputs {
            let info = self
                .conn
                .randr_get_output_info(output_xid, res.config_timestamp)?
                .reply()?;
            let name =
                std::str::from_utf8(&info.name).expect("X11 protocol violation, output name not utf-8");
            if name == output.name() {
                // we got our output
                if output_xid != current_primary {
                    let cookie = self.conn.randr_set_output_primary(self.screen.root, output_xid)?;
                    self.sequences_to_ignore
                        .push(Reverse(cookie.sequence_number() as u16));
                    return Ok(());
                }
            }
        }

        Err(PrimaryOutputError::OutputUnknown)
    }
}

// SeedDesk patch: identify server-made property notifications whose handler
// always reads the property's present value (`update_property` in `surface.rs`)
// and ignores unknown properties. An earlier queued notification is handled
// after any later change has already landed on the server, so its single read
// observes the newest value.
//
// Exceptions that must never be coalesced:
// - `_WL_SELECTION`: each `NEW_VALUE` on a transfer window delivers the next
//   chunk of an incremental clipboard transfer.
// - `Property::DELETE`: each deletion acknowledges a chunk of an outgoing
//   selection transfer.
// - Client-sent `PropertyNotify` (`response_type & 0x80 != 0`): dropped by
//   `handle_event`, so it must never stand in for a real server-made change.
//
// Only the unbroken trailing run in `HeldEvents` is coalesced, so any event
// that depends on ordering (such as `WM_HINTS` urgency across a `MapRequest`)
// breaks the run. Any future `PropertyNotify` arm that depends on every
// individual new value rather than the property's present value must except its
// atom here, as `_WL_SELECTION` is.
fn repeatable_property_change(event: &Event, wl_selection: Atom) -> Option<(X11Window, Atom)> {
    match event {
        Event::PropertyNotify(n)
            if n.response_type & 0x80 == 0 && n.state == Property::NEW_VALUE && n.atom != wl_selection =>
        {
            Some((n.window, n.atom))
        }
        _ => None,
    }
}

fn handle_event<D>(
    loop_handle: &LoopHandle<'_, D>,
    state: &mut D,
    xwm_id: XwmId,
    event: Event,
) -> Result<(), ReplyOrIdError>
where
    D: XwmHandler,
    D: xwayland_shell::XWaylandShellHandler,
    D: 'static,
{
    // SeedDesk patch: only the X server makes events outside the ICCCM/EWMH
    // conventions below; a client that sends any other kind with `SendEvent`
    // would make the window manager act on state that does not exist. Any new
    // arm that must accept a client-sent event kind must be added here on
    // purpose.
    if event.sent_event()
        && !matches!(
            event,
            Event::ClientMessage(_)
                | Event::UnmapNotify(_)
                | Event::ConfigureRequest(_)
                | Event::SelectionNotify(_)
        )
    {
        trace!(
            response_type = event.raw_response_type(),
            "ignoring client-sent X11 event"
        );
        return Ok(());
    }

    let changed = if let Event::XfixesSelectionNotify(notify) = &event {
        let Some(xwm) = state.try_xwm_state(xwm_id) else {
            return Ok(());
        };
        if notify.selection == xwm.atoms.CLIPBOARD {
            Some(SelectionTarget::Clipboard)
        } else if notify.selection == xwm.atoms.PRIMARY {
            Some(SelectionTarget::Primary)
        } else {
            None
        }
    } else {
        None
    };
    if let Some(selection) = changed {
        state.selection_owner_changed(xwm_id, selection);
    }
    let Some(xwm) = state.try_xwm_state(xwm_id) else {
        return Ok(());
    };
    let _guard = xwm.span.enter();
    let conn = xwm.conn.clone();

    let mut should_ignore = false;
    if let Some(seqno) = event.wire_sequence_number() {
        // Check sequences_to_ignore and remove entries with old (=smaller) numbers.
        while let Some(&Reverse(to_ignore)) = xwm.sequences_to_ignore.peek() {
            // Sequence numbers can wrap around, so we cannot simply check for
            // "to_ignore <= seqno". This is equivalent to "to_ignore - seqno <= 0", which is what we
            // check instead. Since sequence numbers are unsigned, we need a trick: We decide
            // that values from [MAX/2, MAX] count as "<= 0" and the rest doesn't.
            if to_ignore.wrapping_sub(seqno) <= u16::MAX / 2 {
                // SeedDesk patch: `sequences_to_ignore` covers events caused by
                // the manager's own create, reparent and set-primary requests;
                // never skip a property change, which may be the only coalesced
                // notification held for that property.
                should_ignore = to_ignore == seqno && !matches!(event, Event::PropertyNotify(_));
                break;
            }
            xwm.sequences_to_ignore.pop();
        }
    }

    debug!(
        event = ?event,
        should_ignore = should_ignore,
        "Got X11 event",
    );
    if should_ignore {
        return Ok(());
    }

    match event {
        Event::CreateNotify(n) => {
            if n.window == xwm.wm_window
                || n.window == xwm.xsettings.window
                || n.window == xwm.clipboard.window
                || xwm.clipboard.incoming.iter().any(|i| n.window == i.window)
                || n.window == xwm.primary.window
                || xwm.primary.incoming.iter().any(|i| n.window == i.window)
            {
                return Ok(());
            }

            // SeedDesk patch: see `MAX_TRACKED_WINDOWS`. The frame the manager
            // made for a window it tracks is not a new window. Named once at
            // warn per run of refusals; Smithay's lines pass the broker's
            // default filter only at warn, so later refusals cost no journal
            // line.
            if xwm.windows.len() >= MAX_TRACKED_WINDOWS
                && !xwm.windows.iter().any(|s| s.mapped_window_id() == Some(n.window))
            {
                if std::mem::replace(&mut xwm.refusing_windows, true) {
                    debug!(
                        event = "xwm_window_over_tracking_limit",
                        limit = MAX_TRACKED_WINDOWS,
                        "Not managing an X window past the tracking limit"
                    );
                } else {
                    warn!(
                        event = "xwm_window_over_tracking_limit",
                        limit = MAX_TRACKED_WINDOWS,
                        "Not managing an X window past the tracking limit"
                    );
                }
                return Ok(());
            }
            if xwm.windows.len() <= MAX_TRACKED_WINDOWS / 2 {
                xwm.refusing_windows = false;
            }

            xwm.conn.change_window_attributes(
                n.window,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )?;
            xwm.conn.flush()?;

            if xwm.windows.iter().any(|s| s.mapped_window_id() == Some(n.window)) {
                return Ok(());
            }

            let geo = conn.get_geometry(n.window)?.reply()?;
            let geometry = Rectangle::<i32, Client>::new(
                (geo.x as i32, geo.y as i32).into(),
                (geo.width as i32, geo.height as i32).into(),
            )
            .to_logical(xwm.client_scale.load(Ordering::Acquire) as i32);

            let surface = X11Surface::new(
                Some(xwm),
                n.window,
                n.override_redirect,
                Arc::downgrade(&conn),
                xwm.atoms,
                geometry,
            );
            surface.update_properties()?;
            xwm.windows.push(surface.clone());

            drop(_guard);
            if n.override_redirect {
                state.new_override_redirect_window(xwm_id, surface);
            } else {
                state.new_window(xwm_id, surface);
            }
        }
        Event::MapRequest(r) => {
            if let Some(surface) = xwm.windows.iter().find(|x| x.window_id() == r.window).cloned() {
                if surface.state.lock().unwrap().mapped_onto.is_none() {
                    // we reparent windows, because a lot of stuff expects, that we do
                    let geo = conn.get_geometry(r.window)?.reply()?;
                    let win = r.window;
                    let frame_win = conn.generate_id()?;
                    let win_aux = CreateWindowAux::new().event_mask(
                        EventMask::SUBSTRUCTURE_NOTIFY
                            | EventMask::SUBSTRUCTURE_REDIRECT
                            | EventMask::PROPERTY_CHANGE,
                    );

                    {
                        let _guard = scopeguard::guard((), |_| {
                            let _ = conn.ungrab_server();
                        });

                        conn.grab_server()?;
                        let cookie1 = conn.create_window(
                            COPY_DEPTH_FROM_PARENT,
                            frame_win,
                            xwm.screen.root,
                            geo.x,
                            geo.y,
                            geo.width,
                            geo.height,
                            0,
                            WindowClass::INPUT_OUTPUT,
                            x11rb::COPY_FROM_PARENT,
                            &win_aux,
                        )?;
                        let cookie2 = conn.reparent_window(win, frame_win, 0, 0)?;
                        conn.map_window(win)?;

                        // Ignore all events caused by reparent_window(). All those events have the sequence number
                        // of the reparent_window() request, thus remember its sequence number. The
                        // grab_server()/ungrab_server() is done so that the server does not handle other clients
                        // in-between, which could cause other events to get the same sequence number.
                        xwm.sequences_to_ignore
                            .push(Reverse(cookie1.sequence_number() as u16));
                        xwm.sequences_to_ignore
                            .push(Reverse(cookie2.sequence_number() as u16));
                    }

                    // Focus events on the root name the root, and a switch between
                    // two clients of this server need not cross it at all.
                    conn.change_window_attributes(
                        win,
                        &ChangeWindowAttributesAux::new()
                            .event_mask(EventMask::PROPERTY_CHANGE | EventMask::FOCUS_CHANGE),
                    )?;
                    surface.state.lock().unwrap().mapped_onto = Some(frame_win);

                    // A MapRequest can only happen when an X11 window does not have the
                    // override-redirect flag set. It's possible for a window to be created as
                    // override-redirect and later set the flag to false before mapping.
                    // In that case, we set the X11Surface's override-redirect state to false here
                    // to prevent `set_mapped` and `configure` from failing.
                    surface.state.lock().unwrap().override_redirect = false;

                    drop(_guard);
                    state.map_window_request(xwm_id, surface);
                }
            }
        }
        Event::MapNotify(n) => {
            trace!(window = ?n.window, "mapped X11 Window");
            if let Some(surface) = xwm
                .windows
                .iter()
                .find(|x|
                      // don't include the reparenting windows
                      (x.window_id() == n.window && n.override_redirect) ||
                      x.mapped_window_id() == Some(n.window))
                .cloned()
            {
                // Client may have changed override-redirect flag since window creation
                surface.state.lock().unwrap().override_redirect = n.override_redirect;

                if n.override_redirect {
                    drop(_guard);
                    state.mapped_override_redirect_window(xwm_id, surface);
                } else {
                    xwm.client_list.push(surface.window_id());
                    xwm.client_list_stacking.push(surface.window_id());
                    conn.change_property32(
                        PropMode::APPEND,
                        xwm.screen.root,
                        xwm.atoms._NET_CLIENT_LIST,
                        AtomEnum::WINDOW,
                        &[surface.window_id()],
                    )?;
                    conn.change_property32(
                        PropMode::APPEND,
                        xwm.screen.root,
                        xwm.atoms._NET_CLIENT_LIST_STACKING,
                        AtomEnum::WINDOW,
                        &[surface.window_id()],
                    )?;
                    drop(_guard);
                    state.map_window_notify(xwm_id, surface);
                }
            }
        }
        Event::ConfigureRequest(r) => {
            if let Some(surface) = xwm.windows.iter().find(|x| x.window_id() == r.window).cloned() {
                drop(_guard);

                let client_scale = xwm.client_scale.load(Ordering::Acquire);

                // Pass the request to downstream to decide
                state.configure_request(
                    xwm_id,
                    surface.clone(),
                    if u16::from(r.value_mask) & u16::from(ConfigWindow::X) != 0 {
                        Some(((r.x as f64) / client_scale).round() as i32)
                    } else {
                        None
                    },
                    if u16::from(r.value_mask) & u16::from(ConfigWindow::Y) != 0 {
                        Some(((r.y as f64) / client_scale).round() as i32)
                    } else {
                        None
                    },
                    if u16::from(r.value_mask) & u16::from(ConfigWindow::WIDTH) != 0 {
                        Some(((r.width as f64) / client_scale).round() as u32)
                    } else {
                        None
                    },
                    if u16::from(r.value_mask) & u16::from(ConfigWindow::HEIGHT) != 0 {
                        Some(((r.height as f64) / client_scale).round() as u32)
                    } else {
                        None
                    },
                    if u16::from(r.value_mask) & u16::from(ConfigWindow::STACK_MODE) != 0 {
                        match r.stack_mode {
                            StackMode::ABOVE => {
                                if u16::from(r.value_mask) & u16::from(ConfigWindow::SIBLING) != 0 {
                                    Some(Reorder::Above(r.sibling))
                                } else {
                                    Some(Reorder::Top)
                                }
                            }
                            StackMode::BELOW => {
                                if u16::from(r.value_mask) & u16::from(ConfigWindow::SIBLING) != 0 {
                                    Some(Reorder::Below(r.sibling))
                                } else {
                                    Some(Reorder::Bottom)
                                }
                            }
                            _ => None,
                        }
                    } else {
                        None
                    },
                );
                // Synthetic event
                surface.configure(None).map_err(|err| match err {
                    X11SurfaceError::Connection(err) => err,
                    X11SurfaceError::UnsupportedForOverrideRedirect => unreachable!(),
                })?;
            }
        }
        Event::ConfigureNotify(n) => {
            trace!(window = ?n, "configured X11 Window");

            let client_scale = xwm.client_scale.load(Ordering::Acquire);
            let geometry = Rectangle::<i32, Client>::new(
                (n.x as i32, n.y as i32).into(),
                (n.width as i32, n.height as i32).into(),
            )
            .to_f64()
            .to_logical(client_scale)
            .to_i32_round();

            if let Some(surface) = xwm
                .windows
                .iter()
                .find(|x| x.mapped_window_id() == Some(n.window))
                .cloned()
            {
                drop(_guard);
                state.configure_notify(
                    xwm_id,
                    surface,
                    geometry,
                    if n.above_sibling == x11rb::NONE {
                        None
                    } else {
                        Some(n.above_sibling)
                    },
                );
            } else if let Some(surface) = xwm.windows.iter().find(|x| x.window_id() == n.window).cloned() {
                if surface.is_override_redirect() {
                    surface.state.lock().unwrap().geometry = geometry;
                    drop(_guard);
                    state.configure_notify(
                        xwm_id,
                        surface,
                        geometry,
                        if n.above_sibling == x11rb::NONE {
                            None
                        } else {
                            Some(n.above_sibling)
                        },
                    );
                }
            }
        }
        Event::UnmapNotify(n) => {
            if let Some(surface) = xwm.windows.iter().find(|x| x.window_id() == n.window).cloned() {
                surface.update_focus(&conn, FocusChange::Leave)?;
                xwm.client_list.retain(|w| *w != surface.window_id());
                xwm.client_list_stacking.retain(|w| *w != surface.window_id());
                {
                    let _guard = scopeguard::guard((), |_| {
                        let _ = conn.ungrab_server();
                    });
                    conn.grab_server()?;
                    conn.change_property32(
                        PropMode::REPLACE,
                        xwm.screen.root,
                        xwm.atoms._NET_CLIENT_LIST,
                        AtomEnum::WINDOW,
                        &xwm.client_list,
                    )?;
                    conn.change_property32(
                        PropMode::REPLACE,
                        xwm.screen.root,
                        xwm.atoms._NET_CLIENT_LIST_STACKING,
                        AtomEnum::WINDOW,
                        &xwm.client_list_stacking,
                    )?;
                    {
                        let mut state = surface.state.lock().unwrap();
                        conn.reparent_window(
                            n.window,
                            xwm.screen.root,
                            state.geometry.loc.x as i16,
                            state.geometry.loc.y as i16,
                        )?;
                        if let Some(frame) = state.mapped_onto.take() {
                            conn.destroy_window(frame)?;
                        }
                    }
                }
                drop(_guard);
                state.unmapped_window(xwm_id, surface.clone());
                {
                    let mut state = surface.state.lock().unwrap();
                    state.wl_surface = None;
                }
            }
        }
        Event::DestroyNotify(n) => {
            if let Some(selection) = if xwm.clipboard.incoming.iter().any(|t| t.window == n.window)
                || xwm
                    .clipboard
                    .outgoing
                    .iter()
                    .any(|t| t.request.requestor == n.window)
            {
                Some(&mut xwm.clipboard)
            } else if xwm.primary.incoming.iter().any(|t| t.window == n.window)
                || xwm
                    .primary
                    .outgoing
                    .iter()
                    .any(|t| t.request.requestor == n.window)
            {
                Some(&mut xwm.primary)
            } else {
                None
            } {
                // TODO: drain_filter
                let mut i = 0;
                while i < selection.incoming.len() {
                    if selection.incoming[i].window == n.window {
                        selection.incoming.remove(i).destroy(loop_handle);
                    } else {
                        i += 1;
                    }
                }
                let mut i = 0;
                while i < selection.outgoing.len() {
                    if selection.outgoing[i].request.requestor == n.window {
                        selection.outgoing.remove(i).destroy(loop_handle);
                    } else {
                        i += 1;
                    }
                }
            }

            if let Some(pos) = xwm.windows.iter().position(|x| x.window_id() == n.window) {
                let surface = xwm.windows.remove(pos);
                surface.update_focus(&conn, FocusChange::Leave)?;
                surface.state.lock().unwrap().alive = false;
                drop(_guard);
                state.destroyed_window(xwm_id, surface);
            }
        }
        Event::XfixesSelectionNotify(n) => {
            let selection = match n.selection {
                x if x == xwm.atoms.CLIPBOARD => &mut xwm.clipboard,
                x if x == xwm.atoms.PRIMARY => &mut xwm.primary,
                _ => return Ok(()),
            };

            selection.clear_external_targets();
            selection.owner = n.owner;
            if selection.owner == selection.window {
                selection.timestamp = n.timestamp;
                return Ok(());
            }

            if n.owner == x11rb::NONE && selection.owner != selection.window {
                // A real X clients selection went away, not our proxy
                let selection = selection.type_;
                drop(_guard);
                if matches!(
                    n.subtype,
                    x11rb::protocol::xfixes::SelectionEvent::SELECTION_WINDOW_DESTROY
                        | x11rb::protocol::xfixes::SelectionEvent::SELECTION_CLIENT_CLOSE
                ) {
                    state.selection_source_destroyed(xwm_id, selection);
                } else {
                    state.cleared_selection(xwm_id, selection);
                }
                return Ok(());
            }

            // Use a fresh requestor for each owner discovery so even owner
            // changes with equal X timestamps cannot accept a stale reply.
            let requestor = conn.generate_id()?;
            conn.create_window(
                xwm.screen.root_depth,
                requestor,
                xwm.screen.root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                xwm.screen.root_visual,
                &CreateWindowAux::new(),
            )?;
            selection.discovery = Some(SelectionDiscovery {
                owner: n.owner,
                requestor,
                timestamp: n.timestamp,
            });
            conn.convert_selection(
                requestor,
                selection.atom,
                xwm.atoms.TARGETS,
                xwm.atoms._WL_SELECTION,
                n.timestamp,
            )?;
        }
        Event::SelectionNotify(n) => {
            let selection = match n.selection {
                x if x == xwm.atoms.CLIPBOARD => &mut xwm.clipboard,
                x if x == xwm.atoms.PRIMARY => &mut xwm.primary,
                _ => return Ok(()),
            };

            // ICCCM 2.2: an owner refuses a conversion by answering with
            // property None and the target it was asked for, so a refused
            // TARGETS discovery still names TARGETS. A target of None is
            // treated as a refusal too, for owners that send it.
            if n.property == x11rb::NONE || n.target == u32::from(AtomEnum::NONE) {
                // A refused discovery has no map and owns no lasting window.
                if selection
                    .discovery
                    .as_ref()
                    .is_some_and(|pending| pending.refused_by(selection.owner, &n))
                {
                    let discovery = selection.discovery.take().unwrap();
                    conn.destroy_window(discovery.requestor)?;
                }
                // The transfer failed. Only the owner's first answer counts,
                // as for one that converted.
                if let Some(pos) = selection
                    .incoming
                    .iter()
                    .position(|t| t.window == n.requestor && !t.answered)
                {
                    selection.incoming.remove(pos).destroy(loop_handle);
                }
                return Ok(());
            }

            match n.target {
                x if x == xwm.atoms.TARGETS => {
                    if !selection
                        .discovery
                        .as_ref()
                        .is_some_and(|pending| pending.matches(selection.owner, &n, xwm.atoms._WL_SELECTION))
                    {
                        return Ok(());
                    }
                    let discovery = selection.discovery.take().unwrap();
                    // One bounded read: an owner still appending to its
                    // TARGETS cannot keep discovery going, and what it lists
                    // beyond the limit is ignored rather than refused.
                    let prop = conn
                        .get_property(
                            true,
                            discovery.requestor,
                            xwm.atoms._WL_SELECTION,
                            AtomEnum::ANY,
                            0,
                            MAX_SELECTION_TARGETS,
                        )?
                        .reply_unchecked()?;
                    conn.destroy_window(discovery.requestor)?;
                    if let Some(target_atoms) = prop.as_ref().and_then(distinct_target_atoms) {
                        if prop.as_ref().is_some_and(|prop| prop.bytes_after != 0) {
                            debug!(
                                limit = MAX_SELECTION_TARGETS,
                                "Ignoring the selection owner's targets beyond the limit"
                            );
                        }
                        // Every name is asked for before any answer is read,
                        // so discovery costs one round trip, not one per atom.
                        let lookups = target_atoms
                            .into_iter()
                            .filter_map(|val| match val {
                                val if val == xwm.atoms.UTF8_STRING => Some(Ok(TargetName::Known(
                                    String::from("text/plain;charset=utf-8"),
                                    val,
                                ))),
                                val if val == xwm.atoms.TEXT => {
                                    Some(Ok(TargetName::Known(String::from("text/plain"), val)))
                                }
                                val if val == xwm.atoms.TARGETS || val == xwm.atoms.TIMESTAMP => None,
                                val => Some(
                                    (*conn)
                                        .get_atom_name(val)
                                        .map(|cookie| TargetName::Asked(cookie, val)),
                                ),
                            })
                            .collect::<Result<Vec<_>, _>>()?;
                        // Answers are read only as far as the names are
                        // kept; the cookies left over are discarded unread.
                        let targets = retained_targets(lookups.into_iter().filter_map(|lookup| match lookup {
                            TargetName::Known(name, val) => Some(Ok((name, val))),
                            TargetName::Asked(cookie, val) => match cookie.reply_unchecked() {
                                Ok(reply) => reply
                                    .and_then(|reply| String::from_utf8(reply.name).ok())
                                    .map(|name| Ok((name, val))),
                                Err(err) => Some(Err(err)),
                            },
                        }))?;

                        let mime_types = targets.iter().map(|(name, _)| name.clone()).collect();
                        // Preservation may request data from inside
                        // new_selection; publish the complete map first.
                        selection.external_targets = targets;
                        let selection = selection.type_;
                        drop(_guard);
                        state.new_selection(xwm_id, selection, mime_types);
                    }
                }
                _ => {
                    let Some(transfer) = selection.incoming.iter_mut().find(|t| t.window == n.requestor)
                    else {
                        return Ok(());
                    };

                    if transfer.answered {
                        return Ok(());
                    }
                    // The first slice only; the write callback reads the rest
                    // as the reader takes it. The server deletes the property
                    // with its last slice, and an INCR announcement at once,
                    // which starts the owner's incremental transfer.
                    if let Some(prop) = read_selection_slice(&conn, &xwm.atoms, transfer.window, 0, true)? {
                        transfer.answered = true;
                        let prop = match selection_answer(prop, xwm.atoms.INCR) {
                            SelectionAnswer::Data(prop) => prop,
                            SelectionAnswer::Incr => {
                                transfer.incr = true;
                                return Ok(());
                            }
                            SelectionAnswer::MalformedIncr => {
                                // Given up whole: the property deleted as
                                // read, the reader's pipe closed and the
                                // requestor window destroyed.
                                debug!(?transfer, "Abandoning a transfer with a malformed INCR announcement");
                                conn.delete_property(transfer.window, xwm.atoms._WL_SELECTION)?;
                                if let Some(pos) =
                                    selection.incoming.iter().position(|t| t.window == n.requestor)
                                {
                                    selection.incoming.remove(pos).destroy(loop_handle);
                                }
                                // The owner waits for the deletion: send it now.
                                conn.flush()?;
                                return Ok(());
                            }
                        };
                        transfer.stream.accept(0, prop);
                        if let Some(token) = transfer.token.as_ref() {
                            let _ = loop_handle.enable(token);
                        } else if let Some(pos) =
                            selection.incoming.iter().position(|t| t.window == n.requestor)
                        {
                            selection.incoming.remove(pos);
                        }
                    }
                }
            }
        }
        Event::SelectionRequest(n) => {
            let selection_type = match n.selection {
                x if x == xwm.atoms.CLIPBOARD => xwm.clipboard.type_,
                x if x == xwm.atoms.PRIMARY => xwm.primary.type_,
                _ => {
                    warn!(
                        target = ?n.selection,
                        "Got SelectionRequest for unknown Target",
                    );
                    send_selection_notify_resp(&conn, &n, false)?;
                    return Ok(());
                }
            };

            // work around borrowing
            drop(_guard);
            let allow_access = state.allow_selection_access(xwm_id, selection_type);
            let Some(xwm) = state.try_xwm_state(xwm_id) else {
                return Ok(());
            };
            let transfers_alive = xwm.transfers_alive.clone();
            let selection = match selection_type {
                SelectionTarget::Clipboard => &mut xwm.clipboard,
                SelectionTarget::Primary => &mut xwm.primary,
            };

            let _guard = xwm.span.enter();
            if n.requestor == selection.window {
                warn!("Got SelectionRequest from our own selection window.");
                send_selection_notify_resp(&conn, &n, false)?;
                return Ok(());
            }

            if selection.window != n.owner {
                if n.time != x11rb::CURRENT_TIME && n.time < selection.timestamp {
                    warn!(
                        got = n.time,
                        expected = selection.timestamp,
                        "Ignoring request with too old timestamp",
                    );
                    send_selection_notify_resp(&conn, &n, false)?;
                }

                // dont fail requests, when we are not the owner anymore
                return Ok(());
            }

            if allow_access {
                match n.target {
                    x if x == xwm.atoms.TARGETS => {
                        if selection.mime_types.is_empty() {
                            send_selection_notify_resp(&conn, &n, false)?;
                            return Ok(());
                        }

                        let targets = [xwm.atoms.TARGETS, xwm.atoms.TIMESTAMP]
                            .iter()
                            .copied()
                            .chain(selection.mime_types.iter().filter_map(|mime| {
                                Some(match &**mime {
                                    "text/plain" => xwm.atoms.TEXT,
                                    "text/plain;charset=utf-8" => xwm.atoms.UTF8_STRING,
                                    mime => {
                                        conn.intern_atom(false, mime.as_bytes())
                                            .ok()?
                                            .reply_unchecked()
                                            .ok()??
                                            .atom
                                    }
                                })
                            }))
                            .collect::<Vec<u32>>();
                        trace!(requstor = n.requestor, ?targets, "Sending TARGETS");
                        conn.change_property32(
                            PropMode::REPLACE,
                            n.requestor,
                            n.property,
                            AtomEnum::ATOM,
                            &targets,
                        )?;
                        send_selection_notify_resp(&conn, &n, true)?;
                    }
                    x if x == xwm.atoms.TIMESTAMP => {
                        trace!(
                            requestor = n.requestor,
                            timestamp = selection.timestamp,
                            "Sending TIMESTAMP",
                        );
                        conn.change_property32(
                            PropMode::REPLACE,
                            n.requestor,
                            n.property,
                            AtomEnum::INTEGER,
                            &[selection.timestamp],
                        )?;
                        send_selection_notify_resp(&conn, &n, true)?;
                    }
                    x if x == xwm.atoms.DELETE => {
                        send_selection_notify_resp(&conn, &n, true)?;
                    }
                    target => {
                        if !transfers_alive.load(Ordering::Acquire) {
                            return Ok(());
                        }
                        let mime_type = match target {
                            x if x == xwm.atoms.TEXT => "text/plain".to_string(),
                            x if x == xwm.atoms.UTF8_STRING => "text/plain;charset=utf-8".to_string(),
                            x => {
                                let Some(mime) = conn
                                    .get_atom_name(x)?
                                    .reply_unchecked()?
                                    .and_then(|reply| String::from_utf8(reply.name).ok())
                                else {
                                    debug!("Unable to determine mime type from atom: {}", x);
                                    send_selection_notify_resp(&conn, &n, false)?;
                                    return Ok(());
                                };

                                if !selection.mime_types.contains(&mime) {
                                    warn!(mime, "Mime type requested by X client not offered",);
                                    send_selection_notify_resp(&conn, &n, false)?;
                                    return Ok(());
                                }

                                mime
                            }
                        };

                        let (recv_fd, send_fd) = rustix::pipe::pipe_with(
                            rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK,
                        )
                        .map_err(|err| ConnectionError::IoError(std::io::Error::from(err)))?;

                        // It seems that if we ever try to reply to a selection request after
                        // another has been sent by the same requestor, the requestor never reads
                        // from it. It appears to only ever read from the latest, so purge stale
                        // transfers to prevent clipboard hangs.

                        // TODO: Drain filter
                        let mut i = 0;
                        while i < selection.outgoing.len() {
                            let transfer = &mut selection.outgoing[i];
                            if transfer.request.requestor == n.requestor {
                                debug!(
                                    requestor = transfer.request.requestor,
                                    "Destroying stale transfer",
                                );
                                let response =
                                    send_selection_notify_resp(&transfer.conn, &transfer.request, false);
                                selection.outgoing.remove(i).destroy(loop_handle);
                                response?;
                            } else {
                                i += 1;
                            }
                        }

                        selection.retire_outgoing(loop_handle);

                        let requestor = n.requestor;
                        let recv_fd = Arc::new(recv_fd);

                        let token = loop_handle.insert_source(
                            Generic::new(recv_fd.clone(), Interest::READ, Mode::Level),
                            move |_, fd, data| {
                                Ok(dispatch_outgoing_transfer(
                                    data,
                                    xwm_id,
                                    &transfers_alive,
                                    selection_type,
                                    requestor,
                                    fd,
                                ))
                            },
                        );

                        let token = match token {
                            Ok(token) => token,
                            Err(err) => {
                                warn!(
                                    err = ?err.error,
                                    "Failed to initialize event loop source for clipboard transfer",

                                );
                                send_selection_notify_resp(&conn, &n, false)?;
                                return Ok(());
                            }
                        };

                        debug!(
                            selection = ?selection.type_,
                            requestor = n.requestor,
                            ?mime_type,
                            "Created outgoing transfer",
                        );
                        let transfer = OutgoingTransfer {
                            conn: conn.clone(),
                            token: Some(token),
                            fd: recv_fd,
                            stream: OutgoingStream::default(),
                            request: n,
                        };
                        selection.outgoing.push(transfer);

                        let selection_type = selection.type_;
                        drop(_guard);
                        state.send_selection(xwm_id, selection_type, mime_type, send_fd);
                    }
                }
            } else {
                // selection was denied
                send_selection_notify_resp(&conn, &n, false)?;
            }
        }
        Event::PropertyNotify(n) => {
            if n.state == Property::NEW_VALUE && n.atom == xwm.atoms._WL_SELECTION {
                if let Some(selection) = if xwm.clipboard.incoming.iter().any(|t| t.window == n.window) {
                    Some(&mut xwm.clipboard)
                } else if xwm.primary.incoming.iter().any(|t| t.window == n.window) {
                    Some(&mut xwm.primary)
                } else {
                    None
                } {
                    let transfer = selection
                        .incoming
                        .iter_mut()
                        .find(|t| t.window == n.window)
                        .unwrap();
                    if transfer.incr {
                        // A chunk is read in slices too, all before the
                        // acknowledgement that asks the owner for the next.
                        let window = transfer.window;
                        if let Some(prop) = transfer
                            .incr_chunk
                            .read(|delete| read_selection_slice(&conn, &xwm.atoms, window, 0, delete))?
                        {
                            if prop.value_len == 0 {
                                debug!(?transfer, "Incr Transfer complete!");
                                if transfer.stream.is_drained() {
                                    if let Some(pos) =
                                        selection.incoming.iter().position(|t| t.window == n.window)
                                    {
                                        selection.incoming.remove(pos).destroy(loop_handle);
                                    }
                                } else {
                                    transfer.incr_done = true;
                                }
                            } else {
                                transfer.stream.accept(0, prop);
                                if let Some(token) = transfer.token.as_ref() {
                                    let _ = loop_handle.enable(token);
                                } else if let Some(pos) =
                                    selection.incoming.iter().position(|t| t.window == n.window)
                                {
                                    selection.incoming.remove(pos);
                                }
                            }
                        }
                    }
                }
            }

            if n.state == Property::DELETE {
                if let Some(selection) =
                    if xwm.clipboard.outgoing.iter().any(|t| {
                        t.stream.incr && t.request.requestor == n.window && t.request.property == n.atom
                    }) {
                        Some(&mut xwm.clipboard)
                    } else if xwm.primary.outgoing.iter().any(|t| {
                        t.stream.incr && t.request.requestor == n.window && t.request.property == n.atom
                    }) {
                        Some(&mut xwm.primary)
                    } else {
                        None
                    }
                {
                    let pos = selection
                        .outgoing
                        .iter()
                        .position(|t| {
                            t.stream.incr && t.request.requestor == n.window && t.request.property == n.atom
                        })
                        .unwrap();
                    let transfer = &mut selection.outgoing[pos];
                    let result: Result<bool, ReplyOrIdError> = match transfer.stream.acknowledge() {
                        OutgoingStep::Publish => transfer.flush_data().map(|()| false),
                        OutgoingStep::Read => transfer
                            .token
                            .as_ref()
                            .map(|token| loop_handle.enable(token))
                            .transpose()
                            .map(|_| false)
                            .map_err(|err| ConnectionError::IoError(std::io::Error::other(err)).into()),
                        OutgoingStep::Done => Ok(true),
                        _ => Ok(false),
                    };
                    match result {
                        Ok(false) => {}
                        Ok(true) => selection.outgoing.remove(pos).destroy(loop_handle),
                        Err(err) => {
                            selection.outgoing.remove(pos).destroy(loop_handle);
                            return Err(err);
                        }
                    }
                }
            }

            if let Some(surface) = xwm.windows.iter().find(|x| x.window_id() == n.window).cloned() {
                if let Some(property) = surface.update_property(n.atom)? {
                    drop(_guard);
                    state.property_notify(xwm_id, surface, property);
                }
            }
        }
        Event::FocusIn(n) | Event::FocusOut(n) => {
            use x11rb::protocol::xproto::{NotifyDetail, NotifyMode, FOCUS_IN_EVENT};

            // Only real changes to core focus count. Grabs and pointer
            // crossings are temporary, and moving into or out of a child
            // keeps the same managed client. Virtual crossings do count
            // when a client takes focus directly on one of its children.
            if n.response_type & 0x80 == 0
                && matches!(n.mode, NotifyMode::NORMAL | NotifyMode::WHILE_GRABBED)
                && matches!(
                    n.detail,
                    NotifyDetail::ANCESTOR
                        | NotifyDetail::VIRTUAL
                        | NotifyDetail::NONLINEAR
                        | NotifyDetail::NONLINEAR_VIRTUAL
                )
            {
                if let Some(surface) = xwm.windows.iter().find(|s| s.window_id() == n.event) {
                    if surface.mapped_window_id().is_some() && !surface.is_override_redirect() {
                        surface.update_focus(&conn, FocusChange::Server(n.response_type == FOCUS_IN_EVENT))?;
                    }
                }
            }
        }
        Event::ClientMessage(msg) => {
            // SeedDesk patch: log client messages without an X11 GetAtomName round trip.
            debug!(
                atom = msg.type_,
                window = msg.window,
                format = msg.format,
                "got X11 client event message",
            );
            match msg.type_ {
                x if x == xwm.atoms.WL_SURFACE_ID => {
                    // SeedDesk patch: only Xwayland sends pairing messages
                    // (without the send-event bit); ignore client-sent copies.
                    if msg.response_type & 0x80 != 0 {
                        return Ok(());
                    }
                    let wid = msg.data.as_data32()[0];
                    info!(
                        window = ?msg.window,
                        surface = ?wid,
                        "mapped X11 window to surface",
                    );
                    if let Some(surface) = xwm
                        .windows
                        .iter_mut()
                        .find(|x| x.window_id() == msg.window || x.mapped_window_id() == Some(msg.window))
                    {
                        // This is the old, deprecated method for associating a
                        // wl_surface with an X11 window. It can race with the
                        // lifecycle of the wl_surface. Still, we can make it
                        // available to compositors who want to support old
                        // versions of xwayland by manually matching on ID in an
                        // idle callback.
                        surface.state.lock().unwrap().wl_surface_id = Some(wid);
                    }
                }
                x if x == xwm.atoms.WL_SURFACE_SERIAL => {
                    // SeedDesk patch: only Xwayland sends pairing messages
                    // (without the send-event bit); ignore client-sent copies.
                    if msg.response_type & 0x80 != 0 {
                        return Ok(());
                    }
                    // This handles the case that the serial was already set on
                    // the wayland side. For the reverse order, we have a commit
                    // hook.
                    if let Some(xsurface) = xwm
                        .windows
                        .iter_mut()
                        .find(|x| x.window_id() == msg.window || x.mapped_window_id() == Some(msg.window))
                        .cloned()
                    {
                        drop(_guard);

                        let serial_lo = msg.data.as_data32()[0];
                        let serial_hi = msg.data.as_data32()[1];
                        let serial = u64::from(serial_lo) | (u64::from(serial_hi) << 32);

                        let surface_state = xsurface.state.clone();
                        let mut guard = surface_state.lock().unwrap();
                        guard.wl_surface_serial = Some(serial);

                        if let Some(wl_surface) =
                            xwayland_shell::XWaylandShellHandler::xwayland_shell_state(state)
                                .surface_for_serial(serial)
                                .clone()
                        {
                            debug!(
                                window = ?xsurface.window_id(),
                                wl_surface = ?wl_surface.id().protocol_id(),
                                "associated X11 window to wl_surface",
                            );

                            guard.wl_surface = Some(wl_surface.clone());
                            std::mem::drop(guard);
                            XWaylandShellHandler::surface_associated(state, xwm_id, wl_surface, xsurface);
                        } else {
                            debug!(
                                window = ?msg.window,
                                serial = serial,
                                "no matching wl_surface for X11 window",
                            );
                            if let Some(xwm) = state.try_xwm_state(xwm_id) {
                                xwm.unpaired_surfaces.insert(serial, xsurface.window_id());
                            }
                            guard.wl_surface = None;
                        }
                    }
                }
                x if x == xwm.atoms.WM_CHANGE_STATE => {
                    let data = msg.data.as_data32();
                    if let Some(surface) = xwm.windows.iter().find(|x| x.window_id() == msg.window).cloned() {
                        drop(_guard);
                        match data[0] {
                            1 => state.unminimize_request(xwm_id, surface),
                            3 => state.minimize_request(xwm_id, surface),
                            _ => {}
                        }
                    }
                }
                x if x == xwm.atoms._NET_WM_FULLSCREEN_MONITORS && msg.format == 32 => {
                    // The desktop chooses fullscreen placement. Do not advertise
                    // monitor spanning or echo requested Xinerama edges as granted.
                    // A client already in fullscreen may be waiting for the new
                    // geometry even when we keep the old one. Confirm it without
                    // moving, resizing or restacking either the frame or the client.
                    if let Some(surface) = xwm.windows.iter().find(|s| s.window_id() == msg.window) {
                        if surface.mapped_window_id().is_some()
                            && !surface.is_override_redirect()
                            && surface.is_fullscreen()
                        {
                            let location = conn.translate_coordinates(msg.window, xwm.screen.root, 0, 0)?;
                            let size = conn.get_geometry(msg.window)?;
                            let location = location.reply()?;
                            let size = size.reply()?;
                            let geometry = Rectangle::<i32, Client>::new(
                                (i32::from(location.dst_x), i32::from(location.dst_y)).into(),
                                (i32::from(size.width), i32::from(size.height)).into(),
                            );
                            send_configure_notify(&conn, &msg.window, geometry, false)?;
                        }
                    }
                }
                x if x == xwm.atoms._NET_WM_STATE => {
                    let data = msg.data.as_data32();
                    debug!(
                        "X11: Got _NET_WM_STATE change request to ({:?}): {:?} / {:?}",
                        match &data[0] {
                            0 => "REMOVE",
                            1 => "SET",
                            2 => "TOGGLE",
                            _ => "Unknown",
                        },
                        conn.get_atom_name(data[1])?
                            .reply_unchecked()?
                            .map(|reply| String::from_utf8(reply.name)),
                        conn.get_atom_name(data[2])?
                            .reply_unchecked()?
                            .map(|reply| String::from_utf8(reply.name)),
                    );
                    if let Some(surface) = xwm.windows.iter().find(|x| x.window_id() == msg.window).cloned() {
                        drop(_guard);
                        match &data[1..=2] {
                            &[x, y]
                                if (x == xwm.atoms._NET_WM_STATE_MAXIMIZED_HORZ
                                    && y == xwm.atoms._NET_WM_STATE_MAXIMIZED_VERT)
                                    || (x == xwm.atoms._NET_WM_STATE_MAXIMIZED_VERT
                                        && y == xwm.atoms._NET_WM_STATE_MAXIMIZED_HORZ) =>
                            {
                                match data[0] {
                                    0 => {
                                        if surface.is_maximized() {
                                            state.unmaximize_request(xwm_id, surface)
                                        }
                                    }
                                    1 => {
                                        if !surface.is_maximized() {
                                            state.maximize_request(xwm_id, surface)
                                        }
                                    }
                                    2 => {
                                        if surface.is_maximized() {
                                            state.unmaximize_request(xwm_id, surface)
                                        } else {
                                            state.maximize_request(xwm_id, surface)
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            actions if actions.contains(&xwm.atoms._NET_WM_STATE_FULLSCREEN) => {
                                match data[0] {
                                    0 => state.unfullscreen_request(xwm_id, surface),
                                    1 => state.fullscreen_request(xwm_id, surface),
                                    2 => {
                                        if surface.is_fullscreen() {
                                            state.unfullscreen_request(xwm_id, surface)
                                        } else {
                                            state.fullscreen_request(xwm_id, surface)
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            _ => {}
                        }
                    }
                }
                x if x == xwm.atoms._NET_WM_MOVERESIZE => {
                    if let Some(surface) = xwm.windows.iter().find(|x| x.window_id() == msg.window).cloned() {
                        drop(_guard);
                        let data = msg.data.as_data32();
                        match data[2] {
                            x @ 0..=7 => {
                                let resize_edge = match x {
                                    0 => ResizeEdge::TopLeft,
                                    1 => ResizeEdge::Top,
                                    2 => ResizeEdge::TopRight,
                                    3 => ResizeEdge::Right,
                                    4 => ResizeEdge::BottomRight,
                                    5 => ResizeEdge::Bottom,
                                    6 => ResizeEdge::BottomLeft,
                                    7 => ResizeEdge::Left,
                                    _ => unreachable!(),
                                };
                                state.resize_request(xwm_id, surface, data[3], resize_edge);
                            }
                            8 => state.move_request(xwm_id, surface, data[3]),
                            _ => {} // ignore keyboard moves/resizes for now
                        }
                    }
                }
                x => {
                    // Undefined client-supplied atoms have no name reply;
                    // logging must remain inert. An upstream report would make sense.
                    debug!(
                        event = "x11_unhandled_client_message",
                        atom = x,
                        "Unhandled X11 client message"
                    )
                }
            }
        }
        Event::RandrNotify(n) => {
            if n.sub_code == Notify::OUTPUT_CHANGE {
                let current_primary = xwm
                    .conn
                    .randr_get_output_primary(xwm.screen.root)?
                    .reply()?
                    .output;
                if current_primary != xwm.randr_primary {
                    // SeedDesk patch: propagate a lost connection as an error
                    // instead of panicking, and record the new primary only
                    // after its name lookup succeeds.
                    let primary_name = xwm.get_randr_primary_output()?;
                    xwm.randr_primary = current_primary;
                    drop(_guard);

                    state.randr_primary_output_change(xwm_id, primary_name);
                }
            }
        }
        Event::Error(err) => {
            info!(?err, "Got X11 Error");
            // A requestor window that is gone fails what the transfer writes
            // to it. Its DestroyNotify reaches the window manager only for a
            // child of the root, so without this a transfer to any other
            // window would wait for its acknowledgement for ever.
            if err.error_kind == ErrorKind::Window {
                for selection in [&mut xwm.clipboard, &mut xwm.primary] {
                    let mut i = 0;
                    while i < selection.outgoing.len() {
                        if selection.outgoing[i].request.requestor == err.bad_value {
                            debug!(requestor = err.bad_value, "Forgetting a transfer to a window that is gone");
                            selection.outgoing.remove(i).destroy(loop_handle);
                        } else {
                            i += 1;
                        }
                    }
                }
            }
        }
        _ => {}
    }
    conn.flush()?;
    Ok(())
}

fn handle_disconnected<D: XwmHandler>(loop_handle: &LoopHandle<'_, D>, data: &mut D, id: XwmId) {
    if let Some(xwm) = data.try_xwm_state(id) {
        xwm.shutdown_transfers(loop_handle);
    }
    data.disconnected(id);
}

fn dispatch_incoming_transfer<D: XwmHandler>(
    data: &mut D,
    xwm_id: XwmId,
    transfers_alive: &AtomicBool,
    selection_type: SelectionTarget,
    incoming_window: X11Window,
    fd: &Arc<OwnedFd>,
) -> PostAction {
    if !transfers_alive.load(Ordering::Acquire) {
        return PostAction::Remove;
    }
    let Some(xwm) = data.try_xwm_state(xwm_id) else {
        return PostAction::Remove;
    };
    if !xwm.transfers_alive.load(Ordering::Acquire) {
        return PostAction::Remove;
    }
    let conn = &xwm.conn;
    let atoms = &xwm.atoms;
    let selection = match selection_type {
        SelectionTarget::Clipboard => &mut xwm.clipboard,
        SelectionTarget::Primary => &mut xwm.primary,
    };
    if let Some(pos) = selection
        .incoming
        .iter()
        .position(|t| t.window == incoming_window && Arc::ptr_eq(&t.fd, fd))
    {
        let transfer = &mut selection.incoming[pos];
        match write_selection_callback(fd.as_fd(), conn, atoms, transfer) {
            Ok(IncomingAction::WaitForWritable) => return PostAction::Continue,
            Ok(IncomingAction::WaitForProperty) if !transfer.incr_done => return PostAction::Disable,
            Ok(_) | Err(_) => {
                // This callback removes its own source; retirement owns no token.
                let mut transfer = selection.incoming.remove(pos);
                transfer.token.take();
            }
        }
    }
    PostAction::Remove
}

fn dispatch_outgoing_transfer<D: XwmHandler>(
    data: &mut D,
    xwm_id: XwmId,
    transfers_alive: &AtomicBool,
    selection_type: SelectionTarget,
    requestor: X11Window,
    fd: &Arc<OwnedFd>,
) -> PostAction {
    if !transfers_alive.load(Ordering::Acquire) {
        return PostAction::Remove;
    }
    let Some(xwm) = data.try_xwm_state(xwm_id) else {
        return PostAction::Remove;
    };
    if !xwm.transfers_alive.load(Ordering::Acquire) {
        return PostAction::Remove;
    }
    let selection = match selection_type {
        SelectionTarget::Clipboard => &mut xwm.clipboard,
        SelectionTarget::Primary => &mut xwm.primary,
    };
    if let Some(pos) = selection
        .outgoing
        .iter()
        .position(|t| t.request.requestor == requestor && Arc::ptr_eq(&t.fd, fd))
    {
        let transfer = &mut selection.outgoing[pos];
        match read_selection_callback(&xwm.conn, &xwm.atoms, fd.as_fd(), transfer) {
            Ok(OutgoingAction::WaitForReadable) => return PostAction::Continue,
            Ok(OutgoingAction::WaitForProperty) => return PostAction::Disable,
            Ok(OutgoingAction::Done) => {}
            Err(err) => {
                warn!(?err, "Transfer aborted");
            }
        }
        // This callback removes its own source; retirement owns no token.
        let mut transfer = selection.outgoing.remove(pos);
        transfer.token.take();
    }
    PostAction::Remove
}

enum OutgoingAction {
    Done,
    WaitForReadable,
    WaitForProperty,
}

fn read_selection_callback(
    conn: &XwmConnection,
    atoms: &Atoms,
    fd: BorrowedFd<'_>,
    transfer: &mut OutgoingTransfer,
) -> Result<OutgoingAction, ReplyOrIdError> {
    let step = match transfer
        .stream
        .read(|buf| rustix::io::read(fd, buf).map_err(Into::into))
    {
        Ok(step) => step,
        Err(err) => {
            debug!(?err, "File descriptor failed, aborting transfer.");
            send_selection_notify_resp(conn, &transfer.request, false)?;
            return Ok(OutgoingAction::Done);
        }
    };
    match step {
        OutgoingStep::Announce => {
            conn.change_property32(
                PropMode::REPLACE,
                transfer.request.requestor,
                transfer.request.property,
                atoms.INCR,
                &[INCR_CHUNK_SIZE as u32],
            )?;
            send_selection_notify_resp(conn, &transfer.request, true)?;
            conn.flush()?;
            Ok(OutgoingAction::WaitForProperty)
        }
        OutgoingStep::Publish => {
            transfer.flush_data()?;
            if transfer.stream.incr {
                Ok(OutgoingAction::WaitForProperty)
            } else {
                send_selection_notify_resp(conn, &transfer.request, true)?;
                Ok(OutgoingAction::Done)
            }
        }
        OutgoingStep::Wait => Ok(OutgoingAction::WaitForProperty),
        OutgoingStep::Read => Ok(OutgoingAction::WaitForReadable),
        OutgoingStep::Done => Ok(OutgoingAction::Done),
    }
}

enum IncomingAction {
    Done,
    WaitForProperty,
    WaitForWritable,
}

fn write_selection_callback(
    fd: BorrowedFd<'_>,
    conn: &XwmConnection,
    atoms: &Atoms,
    transfer: &mut IncomingTransfer,
) -> Result<IncomingAction, ReplyOrIdError> {
    match transfer.stream.write(fd) {
        Ok(true) => {
            // The property held more than one slice: read the next now that
            // its predecessor has drained. A plain property is deleted by the
            // server with its last slice, an INCR chunk only when it is
            // acknowledged below.
            let (window, delete) = (transfer.window, !transfer.incr);
            if transfer
                .stream
                .read_next(|offset| read_selection_slice(conn, atoms, window, offset, delete))?
            {
                return Ok(IncomingAction::WaitForWritable);
            }
            if transfer.incr {
                transfer.incr_chunk.acknowledge(|| {
                    conn.delete_property(transfer.window, atoms._WL_SELECTION)?;
                    conn.flush()?;
                    Ok(())
                })?;
                Ok(IncomingAction::WaitForProperty)
            } else {
                debug!(?transfer, "Non-Incr Transfer complete!");
                Ok(IncomingAction::Done)
            }
        }
        Ok(false) => Ok(IncomingAction::WaitForWritable),
        Err(err) => {
            warn!(?err, "Transfer errored");
            if transfer.incr {
                // even if it failed, we still need to drain the incr transfer
                transfer.incr_chunk.acknowledge(|| {
                    conn.delete_property(transfer.window, atoms._WL_SELECTION)?;
                    conn.flush()?;
                    Ok(())
                })?;
            }
            Ok(IncomingAction::Done)
        }
    }
}

fn send_selection_notify_resp(
    conn: &XwmConnection,
    req: &SelectionRequestEvent,
    success: bool,
) -> Result<(), ReplyOrIdError> {
    conn.send_event(
        false,
        req.requestor,
        EventMask::NO_EVENT,
        SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: req.time,
            requestor: req.requestor,
            selection: req.selection,
            target: req.target,
            property: if success {
                req.property
            } else {
                AtomEnum::NONE.into()
            },
        },
    )?;
    conn.flush()?;
    Ok(())
}

fn send_configure_notify(
    conn: &XwmConnection,
    win: &X11Window,
    geometry: Rectangle<i32, Client>,
    override_redirect: bool,
) -> Result<(), ConnectionError> {
    conn.send_event(
        false,
        *win,
        EventMask::STRUCTURE_NOTIFY,
        ConfigureNotifyEvent {
            response_type: CONFIGURE_NOTIFY_EVENT,
            sequence: 0,
            event: *win,
            window: *win,
            above_sibling: x11rb::NONE,
            x: geometry.loc.x as i16,
            y: geometry.loc.y as i16,
            width: geometry.size.w as u16,
            height: geometry.size.h as u16,
            border_width: 0,
            override_redirect,
        },
    )?;
    conn.flush()?;
    Ok(())
}

#[cfg(test)]
mod robustness_tests {
    use super::*;
    fn property(type_: Atom, value: &[u8]) -> GetPropertyReply {
        GetPropertyReply {
            format: 32,
            sequence: 0,
            length: value.len().div_ceil(4) as u32,
            type_,
            bytes_after: 0,
            value_len: value.len() as u32 / 4,
            value: value.to_vec(),
        }
    }
    #[test]
    fn targets_discovery_accepts_only_the_current_owner_requestor_timestamp_and_property() {
        let pending = SelectionDiscovery {
            owner: 10,
            requestor: 20,
            timestamp: 30,
        };
        let event = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: 30,
            requestor: 20,
            selection: 40,
            target: 50,
            property: 60,
        };
        assert!(pending.matches(10, &event, 60));
        assert!(!pending.matches(11, &event, 60));
        assert!(!pending.matches(
            10,
            &SelectionNotifyEvent {
                requestor: 19,
                ..event
            },
            60
        ));
        assert!(!pending.matches(10, &SelectionNotifyEvent { time: 29, ..event }, 60));
        assert!(!pending.matches(10, &SelectionNotifyEvent { property: 0, ..event }, 60));
    }
    #[test]
    fn incr_selection_notify_does_not_forward_the_size_announcement() {
        let incr = 42;
        let announcement = property(incr, &1234_u32.to_ne_bytes());
        assert!(matches!(selection_answer(announcement, incr), SelectionAnswer::Incr));
        let payload = b"real clipboard payload";
        let SelectionAnswer::Data(data) = selection_answer(property(43, payload), incr) else {
            panic!("plain data is not an announcement");
        };
        assert_eq!(data.value, payload);
    }

    #[test]
    fn only_an_incr_announcement_too_long_to_read_whole_is_malformed() {
        let incr = 42;
        // Longer than the slice read: the read leaves it undeleted.
        let mut oversized = property(incr, &[0; 8]);
        oversized.value.truncate(4);
        oversized.value_len = 1;
        oversized.bytes_after = 4;
        assert!(matches!(
            selection_answer(oversized, incr),
            SelectionAnswer::MalformedIncr
        ));
        // Read whole, any announcement starts the transfer: ICCCM's one size
        // hint, xclip's empty one, two hints and an 8-bit one.
        assert!(matches!(
            selection_answer(property(incr, &1234_u32.to_ne_bytes()), incr),
            SelectionAnswer::Incr
        ));
        assert!(matches!(selection_answer(property(incr, &[]), incr), SelectionAnswer::Incr));
        assert!(matches!(
            selection_answer(property(incr, &[0; 8]), incr),
            SelectionAnswer::Incr
        ));
        let mut bytes = property(incr, &1234_u32.to_ne_bytes());
        bytes.format = 8;
        bytes.value_len = 4;
        assert!(matches!(selection_answer(bytes, incr), SelectionAnswer::Incr));
    }

    #[test]
    fn queued_incr_notifications_cannot_read_or_acknowledge_a_buffered_chunk_twice() {
        let mut chunk = IncrChunk::default();
        let mut deletes = 0;
        for bytes in [b"first chunk".as_slice(), b"next chunk".as_slice()] {
            let received = chunk
                .read(|delete| {
                    assert!(!delete, "reading must not request the next chunk yet");
                    Ok(Some(property(43, bytes)))
                })
                .unwrap()
                .unwrap();
            assert_eq!(received.value, bytes);
            // NEW_VALUE is already queued while the pipe still holds this
            // chunk. Handling it must neither reread nor delete the property.
            assert!(chunk
                .read(|_| panic!("the buffered property was reread"))
                .unwrap()
                .is_none());
            assert_eq!(deletes, if bytes == b"first chunk" { 0 } else { 1 });
            // The actual write callback calls this only after its bytes have
            // drained. A repeated callback cannot delete the next property.
            chunk
                .acknowledge(|| {
                    deletes += 1;
                    Ok(())
                })
                .unwrap();
            chunk
                .acknowledge(|| panic!("the next property was deleted twice"))
                .unwrap();
        }
        assert_eq!(deletes, 2);
        assert!(chunk
            .read(|_| Ok(Some(property(43, b""))))
            .unwrap()
            .unwrap()
            .value
            .is_empty());
        assert!(!chunk.buffered, "the final empty chunk owes no data write");
    }

    fn atom_list(atoms: &[Atom]) -> GetPropertyReply {
        let bytes = atoms.iter().flat_map(|atom| atom.to_ne_bytes()).collect::<Vec<_>>();
        property(AtomEnum::ATOM.into(), &bytes)
    }

    #[test]
    fn targets_beyond_the_limit_are_ignored_and_duplicates_looked_up_once() {
        // An owner lists one real format twice, then far more entries than
        // the limit, and a last format beyond it.
        let mut listed = vec![500, 501, 500];
        listed.extend((0..MAX_SELECTION_TARGETS).map(|index| 1000 + index % 7));
        listed.push(502);
        let mut reply = atom_list(&listed);
        // What the server answers a read capped at the limit.
        reply.value.truncate(MAX_SELECTION_TARGETS as usize * 4);
        reply.value_len = MAX_SELECTION_TARGETS;
        reply.bytes_after = (listed.len() as u32 - MAX_SELECTION_TARGETS) * 4;
        let distinct = distinct_target_atoms(&reply).unwrap();
        assert_eq!(distinct, [500, 501, 1000, 1001, 1002, 1003, 1004, 1005, 1006]);
        // Even a reply longer than asked for is read no further than the limit.
        let unbounded = atom_list(&listed);
        let distinct = distinct_target_atoms(&unbounded).unwrap();
        assert!(!distinct.contains(&502), "an entry beyond the limit is ignored");
        assert_eq!(distinct.len(), 9);
        // A reply that is no list of atoms offers nothing.
        assert!(distinct_target_atoms(&property(31, &500_u32.to_ne_bytes())).is_none());
    }

    #[test]
    fn target_names_too_long_to_offer_are_left_out_and_the_others_kept() {
        let long = format!("application/{}", "x".repeat(60_000));
        let longest = format!("a/{}", "x".repeat(MAX_SELECTION_TARGET_NAME_BYTES - 2));
        let names = [
            ("text/plain".to_owned(), 1),
            (long, 2),
            ("STRING".to_owned(), 3),
            (longest.clone(), 4),
            (format!("{longest}x"), 5),
            ("image/png".to_owned(), 6),
        ];
        let kept = retained_targets(names.map(Ok::<_, ()>)).unwrap();
        assert_eq!(
            kept,
            [("text/plain".to_owned(), 1), (longest, 4), ("image/png".to_owned(), 6)],
            "a name over the limit is skipped, never shortened, and the rest keep their order"
        );
    }

    #[test]
    fn retained_target_names_stay_within_their_budget_and_are_read_no_further() {
        // As many names as a TARGETS reply is read for, 1000 bytes each.
        let names = (0..MAX_SELECTION_TARGETS)
            .map(|index| (format!("application/x-{index:04}-{}", "y".repeat(981)), index));
        let mut read = 0;
        let kept = retained_targets(names.inspect(|_| read += 1).map(Ok::<_, ()>)).unwrap();
        assert!(kept.iter().all(|(name, _)| name.len() == 1000));
        assert!(kept.iter().map(|(name, _)| name.len()).sum::<usize>() <= MAX_SELECTION_TARGET_NAMES_BYTES);
        assert_eq!(kept.len(), MAX_SELECTION_TARGET_NAMES_BYTES / 1000);
        assert!(
            kept.iter().zip(0..).all(|((_, atom), index)| *atom == index),
            "the names listed first are kept"
        );
        assert_eq!(read, kept.len() + 1, "no answer is read past the first one over the budget");
    }

    #[test]
    fn a_reader_closing_its_end_is_noticed_without_writing_to_it() {
        let (reader, writer) = rustix::pipe::pipe().unwrap();
        assert!(!peer_hung_up(writer.as_fd()));
        drop(reader);
        assert!(peer_hung_up(writer.as_fd()));
        let (reader, writer) = UnixStream::pair().unwrap();
        assert!(!peer_hung_up(writer.as_fd()));
        drop(reader);
        assert!(peer_hung_up(writer.as_fd()));
    }

    #[test]
    fn a_writer_closing_its_end_is_noticed_without_reading_what_it_left() {
        let (reader, writer) = rustix::pipe::pipe().unwrap();
        assert!(!peer_hung_up(reader.as_fd()));
        rustix::io::write(&writer, b"unread").unwrap();
        drop(writer);
        assert!(peer_hung_up(reader.as_fd()));
    }

    /// A property of `data` as the X server answers a read of `length`
    /// 32-bit units at `offset` of it.
    fn slice_of(data: &[u8], offset: u32, length: u32) -> GetPropertyReply {
        let start = (offset as usize * 4).min(data.len());
        let end = (start + length as usize * 4).min(data.len());
        GetPropertyReply {
            format: 8,
            sequence: 0,
            length: (end - start).div_ceil(4) as u32,
            type_: 31,
            bytes_after: (data.len() - end) as u32,
            value_len: (end - start) as u32,
            value: data[start..end].to_vec(),
        }
    }

    #[test]
    fn a_property_larger_than_a_slice_streams_in_order_one_drained_slice_at_a_time() {
        use std::io::Read;
        let slice_bytes = SELECTION_SLICE_WORDS as usize * 4;
        let data = (0..3 * slice_bytes + 1234)
            .map(|index| (index % 251) as u8)
            .collect::<Vec<_>>();
        let (mut reader, writer) = std::os::unix::net::UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        writer.set_nonblocking(true).unwrap();
        let mut received = Vec::new();
        let mut reads = vec![0];
        let mut stream = SelectionStream::default();
        stream.accept(0, slice_of(&data, 0, SELECTION_SLICE_WORDS));
        loop {
            assert!(stream.data.len() <= slice_bytes, "a transfer holds one slice at most");
            let drained = stream.write(writer.as_fd()).unwrap();
            // The reader takes everything that arrived, so the pipe has room
            // again for the next write.
            let mut buffer = [0; 64 * 1024];
            loop {
                match reader.read(&mut buffer) {
                    Ok(read) => received.extend_from_slice(&buffer[..read]),
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(err) => panic!("{err}"),
                }
            }
            if !drained {
                assert!(
                    !stream.read_next(|_| panic!("read ahead of the reader")).unwrap(),
                    "an undrained slice is never replaced"
                );
                continue;
            }
            let more = stream
                .read_next(|offset| {
                    assert_eq!(
                        received.len(),
                        offset as usize * 4,
                        "the next slice is read only once everything before it was written"
                    );
                    reads.push(offset);
                    Ok(Some(slice_of(&data, offset, SELECTION_SLICE_WORDS)))
                })
                .unwrap();
            if !more {
                break;
            }
        }
        assert_eq!(
            reads,
            [0, SELECTION_SLICE_WORDS, 2 * SELECTION_SLICE_WORDS, 3 * SELECTION_SLICE_WORDS]
        );
        assert!(received == data, "every byte arrives, in order");
    }

    #[test]
    fn a_property_that_vanishes_or_answers_nothing_ends_the_stream() {
        let data = vec![7; SELECTION_SLICE_WORDS as usize * 4 + 8];
        let mut stream = SelectionStream::default();
        stream.accept(0, slice_of(&data, 0, SELECTION_SLICE_WORDS));
        stream.written = stream.data.len();
        assert!(!stream.read_next(|_| Ok(None)).unwrap());
        assert!(!stream.read_next(|_| panic!("read again")).unwrap());
        // A reply claiming more after an empty slice cannot loop for ever.
        let mut empty = slice_of(&data, 0, 0);
        empty.bytes_after = 8;
        stream.accept(0, empty);
        assert!(!stream.read_next(|_| panic!("an empty slice has no successor")).unwrap());
    }

    fn test_xwm_connection() -> (Arc<XwmConnection>, UnixStream) {
        use std::io::Write;
        use x11rb::protocol::xproto::{BackingStore, ImageOrder, Screen, Setup};
        use x11rb::x11_utils::Serialize;

        let (client_stream, mut server_stream) = UnixStream::pair().expect("create unix stream pair");
        let screen = Screen {
            root: 1,
            default_colormap: 2,
            white_pixel: 0x00ff_ffff,
            black_pixel: 0,
            current_input_masks: EventMask::NO_EVENT,
            width_in_pixels: 800,
            height_in_pixels: 600,
            width_in_millimeters: 200,
            height_in_millimeters: 150,
            min_installed_maps: 1,
            max_installed_maps: 1,
            root_visual: 3,
            backing_stores: BackingStore::NOT_USEFUL,
            save_unders: false,
            root_depth: 24,
            allowed_depths: Vec::new(),
        };
        let setup = Setup {
            status: 1,
            protocol_major_version: 11,
            protocol_minor_version: 0,
            length: 0,
            release_number: 0,
            resource_id_base: 0x0020_0000,
            resource_id_mask: 0x001f_ffff,
            motion_buffer_size: 0,
            maximum_request_length: u16::MAX,
            image_byte_order: ImageOrder::LSB_FIRST,
            bitmap_format_bit_order: ImageOrder::LSB_FIRST,
            bitmap_format_scanline_unit: 32,
            bitmap_format_scanline_pad: 32,
            min_keycode: 8,
            max_keycode: 255,
            vendor: Vec::new(),
            pixmap_formats: Vec::new(),
            roots: vec![screen],
        };
        let mut bytes = setup.serialize();
        let body_words = u16::try_from((bytes.len() - 8) / 4).expect("setup fits in u16 words");
        bytes[6..8].copy_from_slice(&body_words.to_ne_bytes());
        server_stream
            .write_all(&bytes)
            .expect("write fake X11 setup reply");

        let stream = DefaultStream::from_unix_stream(client_stream)
            .expect("wrap client unix stream")
            .0;
        let conn = RustConnection::connect_to_stream(stream, 0).expect("connect fake X11 stream");
        (Arc::new(XwmConnection::new(conn, None)), server_stream)
    }

    fn test_atoms() -> Atoms {
        Atoms {
            WL_SURFACE_ID: 100,
            WL_SURFACE_SERIAL: 101,
            _SMITHAY_CLOSE_CONNECTION: 102,
            UTF8_STRING: 103,
            TEXT: 104,
            WM_HINTS: 105,
            WM_PROTOCOLS: 106,
            WM_TAKE_FOCUS: 107,
            WM_DELETE_WINDOW: 108,
            WM_CHANGE_STATE: 109,
            _NET_WM_NAME: 110,
            _NET_WM_MOVERESIZE: 111,
            _NET_WM_FULLSCREEN_MONITORS: 152,
            _NET_WM_PID: 112,
            _NET_WM_WINDOW_TYPE: 113,
            _NET_WM_WINDOW_TYPE_DROPDOWN_MENU: 114,
            _NET_WM_WINDOW_TYPE_DIALOG: 115,
            _NET_WM_WINDOW_TYPE_MENU: 116,
            _NET_WM_WINDOW_TYPE_NOTIFICATION: 117,
            _NET_WM_WINDOW_TYPE_NORMAL: 118,
            _NET_WM_WINDOW_TYPE_POPUP_MENU: 119,
            _NET_WM_WINDOW_TYPE_SPLASH: 120,
            _NET_WM_WINDOW_TYPE_TOOLBAR: 121,
            _NET_WM_WINDOW_TYPE_TOOLTIP: 122,
            _NET_WM_WINDOW_TYPE_UTILITY: 123,
            _NET_WM_STATE_MODAL: 124,
            _MOTIF_WM_HINTS: 125,
            _NET_STARTUP_ID: 126,
            WM_S0: 127,
            WM_STATE: 128,
            _NET_WM_CM_S0: 129,
            _NET_SUPPORTED: 130,
            _NET_ACTIVE_WINDOW: 131,
            _NET_CLIENT_LIST: 132,
            _NET_CLIENT_LIST_STACKING: 133,
            _NET_WM_PING: 134,
            _NET_WM_STATE: 135,
            _NET_WM_STATE_MAXIMIZED_VERT: 136,
            _NET_WM_STATE_MAXIMIZED_HORZ: 137,
            _NET_WM_STATE_HIDDEN: 138,
            _NET_WM_STATE_FULLSCREEN: 139,
            _NET_WM_STATE_FOCUSED: 140,
            _NET_SUPPORTING_WM_CHECK: 141,
            _XSETTINGS_SETTINGS: 142,
            _WL_SELECTION: 143,
            CLIPBOARD_MANAGER: 144,
            CLIPBOARD: 145,
            PRIMARY: 146,
            TARGETS: 147,
            TIMESTAMP: 148,
            INCR: 149,
            DELETE: 150,
            _XSETTINGS_S0: 151,
        }
    }

    fn test_xwm() -> (X11Wm, UnixStream) {
        let (conn, server_stream) = test_xwm_connection();
        let atoms = test_atoms();
        let screen = conn.setup().roots[0].clone();
        let wm_window = conn.generate_id().expect("wm window id");
        let xsettings =
            XSettings::new(&conn, screen.root_depth, screen.root, &atoms).expect("create xsettings");
        let make_selection = |atom, type_| {
            let window = conn.generate_id().expect("selection window id");
            XWmSelection {
                atom,
                type_,
                conn: conn.clone(),
                window,
                owner: window,
                mime_types: vec!["text/plain;charset=utf-8".to_owned()],
                external_targets: vec![("text/plain;charset=utf-8".to_owned(), atoms.UTF8_STRING)],
                discovery: None,
                timestamp: 0,
                incoming: Vec::new(),
                outgoing: Vec::new(),
            }
        };
        let id = XwmId(xwm_id::next());
        let wm = X11Wm {
            id,
            conn: conn.clone(),
            client_scale: Arc::new(AtomicF64::new(1.0)),
            focus: Default::default(),
            screen,
            wm_window,
            atoms,
            xsettings,
            randr_primary: 0,
            unpaired_surfaces: HashMap::new(),
            sequences_to_ignore: BinaryHeap::new(),
            _xfixes_data: QueryExtensionReply {
                sequence: 0,
                length: 0,
                present: true,
                major_opcode: 128,
                first_event: 64,
                first_error: 128,
            },
            clipboard: make_selection(atoms.CLIPBOARD, SelectionTarget::Clipboard),
            primary: make_selection(atoms.PRIMARY, SelectionTarget::Primary),
            transfers_alive: Arc::new(AtomicBool::new(true)),
            refusing_windows: false,
            windows: Vec::new(),
            client_list: Vec::new(),
            client_list_stacking: Vec::new(),
            span: debug_span!("test_xwm", id = id.0),
        };
        (wm, server_stream)
    }

    struct TestXwmHandler {
        xwm: Option<X11Wm>,
        shell_state: xwayland_shell::XWaylandShellState,
        compositor: Option<crate::wayland::compositor::CompositorState>,
        loop_handle: LoopHandle<'static, Self>,
        disconnected_calls: usize,
        incoming_at_disconnect: Option<usize>,
        outgoing_at_disconnect: Option<usize>,
        alive_at_disconnect: Option<bool>,
        drop_on_disconnect: bool,
        send_selection_calls: usize,
    }

    impl xwayland_shell::XWaylandShellHandler for TestXwmHandler {
        fn xwayland_shell_state(&mut self) -> &mut xwayland_shell::XWaylandShellState {
            &mut self.shell_state
        }
    }

    crate::delegate_xwayland_shell!(TestXwmHandler);

    impl crate::wayland::compositor::CompositorHandler for TestXwmHandler {
        fn compositor_state(&mut self) -> &mut crate::wayland::compositor::CompositorState {
            self.compositor.as_mut().expect("a test with surfaces creates a compositor")
        }
        fn client_compositor_state<'a>(
            &self,
            client: &'a wayland_server::Client,
        ) -> &'a crate::wayland::compositor::CompositorClientState {
            &client
                .get_data::<crate::xwayland::XWaylandClientData>()
                .unwrap()
                .compositor_state
        }
        fn commit(&mut self, _surface: &wayland_server::protocol::wl_surface::WlSurface) {}
    }
    crate::delegate_compositor!(TestXwmHandler);

    impl XwmHandler for TestXwmHandler {
        fn xwm_state(&mut self, xwm: XwmId) -> &mut X11Wm {
            self.try_xwm_state(xwm)
                .expect("xwm_state must not be called for a torn-down X11Wm")
        }

        fn try_xwm_state(&mut self, xwm: XwmId) -> Option<&mut X11Wm> {
            self.xwm.as_mut().filter(|wm| wm.id() == xwm)
        }

        fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}
        fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}
        fn map_window_request(&mut self, _xwm: XwmId, _window: X11Surface) {}
        fn mapped_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}
        fn unmapped_window(&mut self, _xwm: XwmId, _window: X11Surface) {}
        fn destroyed_window(&mut self, _xwm: XwmId, _window: X11Surface) {}
        fn configure_request(
            &mut self,
            _xwm: XwmId,
            _window: X11Surface,
            _x: Option<i32>,
            _y: Option<i32>,
            _w: Option<u32>,
            _h: Option<u32>,
            _reorder: Option<Reorder>,
        ) {
        }
        fn configure_notify(
            &mut self,
            _xwm: XwmId,
            _window: X11Surface,
            _geometry: Rectangle<i32, Logical>,
            _above: Option<X11Window>,
        ) {
        }
        fn resize_request(
            &mut self,
            _xwm: XwmId,
            _window: X11Surface,
            _button: u32,
            _resize_edge: ResizeEdge,
        ) {
        }
        fn move_request(&mut self, _xwm: XwmId, _window: X11Surface, _button: u32) {}
        fn allow_selection_access(&mut self, _xwm: XwmId, _selection: SelectionTarget) -> bool {
            true
        }
        fn send_selection(
            &mut self,
            _xwm: XwmId,
            _selection: SelectionTarget,
            _mime_type: String,
            _fd: OwnedFd,
        ) {
            self.send_selection_calls += 1;
        }
        fn disconnected(&mut self, xwm: XwmId) {
            self.disconnected_calls += 1;
            let loop_handle = self.loop_handle.clone();
            let snapshot = self.try_xwm_state(xwm).map(|manager| {
                let incoming = manager.incoming_selection_transfers();
                let outgoing = manager.outgoing_selection_transfers();
                let alive = manager.transfers_alive.load(Ordering::Acquire);
                // Calling shutdown_transfers again during disconnect must be idempotent.
                manager.shutdown_transfers(&loop_handle);
                (incoming, outgoing, alive)
            });
            if let Some((incoming, outgoing, alive)) = snapshot {
                self.incoming_at_disconnect = Some(incoming);
                self.outgoing_at_disconnect = Some(outgoing);
                self.alive_at_disconnect = Some(alive);
            }
            if self.drop_on_disconnect && self.xwm.as_ref().is_some_and(|wm| wm.id() == xwm) {
                self.xwm.take();
            }
        }
    }

    fn insert_test_incoming(
        xwm: &mut X11Wm,
        loop_handle: &LoopHandle<'static, TestXwmHandler>,
        selection_type: SelectionTarget,
        window: X11Window,
        enabled: bool,
    ) -> (OwnedFd, Arc<OwnedFd>, Arc<AtomicBool>) {
        let (read_fd, write_fd) = rustix::pipe::pipe_with(
            rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK,
        )
        .expect("create incoming transfer pipe");
        let write_fd = Arc::new(write_fd);
        let xwm_id = xwm.id();
        let transfers_alive = xwm.transfers_alive.clone();
        let cb_alive = transfers_alive.clone();
        let token = loop_handle
            .insert_source(
                Generic::new(write_fd.clone(), Interest::WRITE, Mode::Level),
                move |_, fd, data| {
                    Ok(dispatch_incoming_transfer(
                        data,
                        xwm_id,
                        &cb_alive,
                        selection_type,
                        window,
                        fd,
                    ))
                },
            )
            .expect("insert incoming transfer source");
        if !enabled {
            loop_handle.disable(&token).expect("disable incoming source");
        }
        let transfer = IncomingTransfer {
            conn: xwm.conn.clone(),
            token: Some(token),
            window,
            fd: write_fd.clone(),
            answered: false,
            incr: false,
            incr_chunk: IncrChunk::default(),
            stream: SelectionStream::default(),
            incr_done: false,
        };
        match selection_type {
            SelectionTarget::Clipboard => xwm.clipboard.incoming.push(transfer),
            SelectionTarget::Primary => xwm.primary.incoming.push(transfer),
        }
        (read_fd, write_fd, transfers_alive)
    }

    fn insert_test_outgoing(
        xwm: &mut X11Wm,
        loop_handle: &LoopHandle<'static, TestXwmHandler>,
        selection_type: SelectionTarget,
        requestor: X11Window,
    ) -> (OwnedFd, Arc<OwnedFd>, Arc<AtomicBool>) {
        let (recv_fd, send_fd) = rustix::pipe::pipe_with(
            rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK,
        )
        .expect("create outgoing transfer pipe");
        let recv_fd = Arc::new(recv_fd);
        let xwm_id = xwm.id();
        let transfers_alive = xwm.transfers_alive.clone();
        let cb_alive = transfers_alive.clone();
        let token = loop_handle
            .insert_source(
                Generic::new(recv_fd.clone(), Interest::READ, Mode::Level),
                move |_, fd, data| {
                    Ok(dispatch_outgoing_transfer(
                        data,
                        xwm_id,
                        &cb_alive,
                        selection_type,
                        requestor,
                        fd,
                    ))
                },
            )
            .expect("insert outgoing transfer source");
        let selection_atom = match selection_type {
            SelectionTarget::Clipboard => xwm.atoms.CLIPBOARD,
            SelectionTarget::Primary => xwm.atoms.PRIMARY,
        };
        let owner_window = match selection_type {
            SelectionTarget::Clipboard => xwm.clipboard.window,
            SelectionTarget::Primary => xwm.primary.window,
        };
        let transfer = OutgoingTransfer {
            conn: xwm.conn.clone(),
            token: Some(token),
            fd: recv_fd.clone(),
            stream: OutgoingStream::default(),
            request: SelectionRequestEvent {
                response_type: 0,
                sequence: 0,
                time: 0,
                owner: owner_window,
                requestor,
                selection: selection_atom,
                target: xwm.atoms.UTF8_STRING,
                property: xwm.atoms._WL_SELECTION,
            },
        };
        match selection_type {
            SelectionTarget::Clipboard => xwm.clipboard.outgoing.push(transfer),
            SelectionTarget::Primary => xwm.primary.outgoing.push(transfer),
        }
        (send_fd, recv_fd, transfers_alive)
    }

    fn test_handler(
        xwm: X11Wm,
        loop_handle: LoopHandle<'static, TestXwmHandler>,
        drop_on_disconnect: bool,
    ) -> TestXwmHandler {
        let display = wayland_server::Display::<TestXwmHandler>::new().expect("create test display");
        let shell_state = xwayland_shell::XWaylandShellState::new::<TestXwmHandler>(&display.handle());
        TestXwmHandler {
            xwm: Some(xwm),
            shell_state,
            compositor: None,
            loop_handle,
            disconnected_calls: 0,
            incoming_at_disconnect: None,
            outgoing_at_disconnect: None,
            alive_at_disconnect: None,
            drop_on_disconnect,
            send_selection_calls: 0,
        }
    }

    #[test]
    fn disconnect_drains_clipboard_and_primary_transfers_idempotently_before_handler_callback() {
        let mut event_loop = calloop::EventLoop::<TestXwmHandler>::try_new().expect("create event loop");
        let loop_handle = event_loop.handle();
        let (mut xwm, _server_stream) = test_xwm();
        let id = xwm.id();

        let (in_clip_reader, _, _) =
            insert_test_incoming(&mut xwm, &loop_handle, SelectionTarget::Clipboard, 5001, true);
        let (in_prim_reader, _, _) =
            insert_test_incoming(&mut xwm, &loop_handle, SelectionTarget::Primary, 5002, false);
        let (out_clip_writer, _, _) =
            insert_test_outgoing(&mut xwm, &loop_handle, SelectionTarget::Clipboard, 6001);
        let (out_prim_writer, _, _) =
            insert_test_outgoing(&mut xwm, &loop_handle, SelectionTarget::Primary, 6002);

        assert_eq!(xwm.incoming_selection_transfers(), 2);
        assert_eq!(xwm.outgoing_selection_transfers(), 2);
        assert!(!peer_hung_up(in_clip_reader.as_fd()));
        assert!(!peer_hung_up(in_prim_reader.as_fd()));
        assert!(!peer_hung_up(out_clip_writer.as_fd()));
        assert!(!peer_hung_up(out_prim_writer.as_fd()));

        let mut handler = test_handler(xwm, loop_handle.clone(), true);

        handle_disconnected(&loop_handle, &mut handler, id);

        assert_eq!(handler.disconnected_calls, 1);
        assert_eq!(
            handler.incoming_at_disconnect,
            Some(0),
            "incoming transfers must be drained before disconnected(id)"
        );
        assert_eq!(
            handler.outgoing_at_disconnect,
            Some(0),
            "outgoing transfers must be drained before disconnected(id)"
        );
        assert_eq!(
            handler.alive_at_disconnect,
            Some(false),
            "transfers_alive must be false before disconnected(id)"
        );
        assert!(handler.xwm.is_none());

        // Calling handle_disconnected again after X11Wm has been dropped must be safe.
        handle_disconnected(&loop_handle, &mut handler, id);
        assert_eq!(handler.disconnected_calls, 2);

        // Make outgoing peers readable and dispatch the loop; removed sources must neither fire nor panic.
        let _ = rustix::io::write(&out_clip_writer, b"late");
        let _ = rustix::io::write(&out_prim_writer, b"late");
        event_loop
            .dispatch(Some(std::time::Duration::ZERO), &mut handler)
            .expect("dispatch event loop after disconnect");

        assert!(
            peer_hung_up(in_clip_reader.as_fd()),
            "incoming clipboard transfer source and pipe must be closed"
        );
        assert!(
            peer_hung_up(in_prim_reader.as_fd()),
            "incoming primary transfer source and pipe must be closed"
        );
        assert!(
            peer_hung_up(out_clip_writer.as_fd()),
            "outgoing clipboard transfer source and pipe must be closed"
        );
        assert!(
            peer_hung_up(out_prim_writer.as_fd()),
            "outgoing primary transfer source and pipe must be closed"
        );
    }

    #[test]
    fn late_and_retired_transfer_callbacks_remove_cleanly_without_panicking() {
        let mut event_loop = calloop::EventLoop::<TestXwmHandler>::try_new().expect("create event loop");
        let loop_handle = event_loop.handle();
        let (mut xwm, _server_stream) = test_xwm();
        let id = xwm.id();

        let (_in_reader, in_fd, in_alive) =
            insert_test_incoming(&mut xwm, &loop_handle, SelectionTarget::Clipboard, 7001, true);
        let (_out_writer, out_fd, out_alive) =
            insert_test_outgoing(&mut xwm, &loop_handle, SelectionTarget::Primary, 7002);

        // Case 1: transfer retired/replaced on the same requestor while X11Wm stays live.
        let (_replacement_writer, _replacement_fd, _) =
            insert_test_outgoing(&mut xwm, &loop_handle, SelectionTarget::Primary, 7002);
        xwm.primary.outgoing.remove(0).destroy(&loop_handle);
        xwm.clipboard.incoming.remove(0).destroy(&loop_handle);

        let mut handler = test_handler(xwm, loop_handle.clone(), false);
        assert_eq!(
            dispatch_incoming_transfer(
                &mut handler,
                id,
                &in_alive,
                SelectionTarget::Clipboard,
                7001,
                &in_fd,
            ),
            PostAction::Remove
        );
        assert_eq!(
            dispatch_outgoing_transfer(
                &mut handler,
                id,
                &out_alive,
                SelectionTarget::Primary,
                7002,
                &out_fd,
            ),
            PostAction::Remove
        );
        assert_eq!(
            handler.xwm.as_ref().unwrap().outgoing_selection_transfers(),
            1,
            "a stale callback for a retired transfer must not touch a replacement transfer"
        );

        // Case 2: shutdown_transfers ran while X11Wm is still present.
        handler.xwm.as_mut().unwrap().shutdown_transfers(&loop_handle);
        assert_eq!(
            dispatch_incoming_transfer(
                &mut handler,
                id,
                &in_alive,
                SelectionTarget::Clipboard,
                7001,
                &in_fd,
            ),
            PostAction::Remove
        );
        assert_eq!(
            dispatch_outgoing_transfer(
                &mut handler,
                id,
                &out_alive,
                SelectionTarget::Primary,
                7002,
                &out_fd,
            ),
            PostAction::Remove
        );

        // Case 3: X11Wm already removed/dropped (try_xwm_state returns None), even with an active flag.
        handler.xwm.take();
        let still_true = AtomicBool::new(true);
        assert_eq!(
            dispatch_incoming_transfer(
                &mut handler,
                id,
                &still_true,
                SelectionTarget::Clipboard,
                7001,
                &in_fd,
            ),
            PostAction::Remove
        );
        assert_eq!(
            dispatch_outgoing_transfer(
                &mut handler,
                id,
                &still_true,
                SelectionTarget::Primary,
                7002,
                &out_fd,
            ),
            PostAction::Remove
        );

        // Case 4: X11Wm dropped without shutdown_transfers and another X11Wm reuses the same XwmId.
        let (mut dropped_xwm, _s1) = test_xwm();
        let reused_id = dropped_xwm.id();
        let (_stale_in_reader, stale_in_fd, stale_in_alive) = insert_test_incoming(
            &mut dropped_xwm,
            &loop_handle,
            SelectionTarget::Clipboard,
            8001,
            true,
        );
        let (stale_out_writer, stale_out_fd, stale_out_alive) = insert_test_outgoing(
            &mut dropped_xwm,
            &loop_handle,
            SelectionTarget::Clipboard,
            8002,
        );
        // Drop without calling shutdown_transfers so the calloop sources remain armed and ready.
        drop(dropped_xwm);
        rustix::io::write(&stale_out_writer, b"trigger-read").expect("make stale outgoing fd readable");

        // Simulate a replacement X11Wm reusing the freed XwmId deterministically
        // without depending on global id_gen scheduling across parallel tests.
        let (mut replacement_xwm, _s2) = test_xwm();
        let replacement_real_id = replacement_xwm.id;
        replacement_xwm.id = reused_id;
        let (_fresh_reader, _fresh_fd, _) = insert_test_incoming(
            &mut replacement_xwm,
            &loop_handle,
            SelectionTarget::Clipboard,
            8001,
            false,
        );
        handler.xwm = Some(replacement_xwm);

        // Dispatching the event loop runs the armed stale sources; both must remove themselves cleanly.
        event_loop
            .dispatch(Some(std::time::Duration::ZERO), &mut handler)
            .expect("dispatch stale sources after drop");
        assert!(!stale_in_alive.load(Ordering::Acquire));
        assert!(!stale_out_alive.load(Ordering::Acquire));
        assert_eq!(
            dispatch_incoming_transfer(
                &mut handler,
                reused_id,
                &stale_in_alive,
                SelectionTarget::Clipboard,
                8001,
                &stale_in_fd,
            ),
            PostAction::Remove
        );
        assert_eq!(
            dispatch_outgoing_transfer(
                &mut handler,
                reused_id,
                &stale_out_alive,
                SelectionTarget::Clipboard,
                8002,
                &stale_out_fd,
            ),
            PostAction::Remove
        );
        assert_eq!(
            handler.xwm.as_ref().unwrap().incoming_selection_transfers(),
            1,
            "stale callbacks from a dropped X11Wm must not disturb a new X11Wm reusing the same XwmId"
        );
        let replacement = handler.xwm.as_mut().unwrap();
        replacement.shutdown_transfers(&loop_handle);
        replacement.id = replacement_real_id;
    }

    #[test]
    fn shutdown_transfers_prevents_starting_new_incoming_or_outgoing_transfers() {
        let event_loop = calloop::EventLoop::<TestXwmHandler>::try_new().expect("create event loop");
        let loop_handle = event_loop.handle();
        let (mut xwm, _server_stream) = test_xwm();
        let id = xwm.id();
        let clipboard_atom = xwm.atoms.CLIPBOARD;
        let clipboard_window = xwm.clipboard.window;
        let utf8_atom = xwm.atoms.UTF8_STRING;
        let wl_selection_atom = xwm.atoms._WL_SELECTION;

        xwm.shutdown_transfers(&loop_handle);

        let (reader, writer) = rustix::pipe::pipe().expect("create selection pipe");
        let err = xwm
            .send_selection(
                SelectionTarget::Clipboard,
                "text/plain;charset=utf-8".to_owned(),
                writer,
                loop_handle.clone(),
            )
            .expect_err("send_selection must fail after shutdown_transfers");
        assert!(matches!(err, SelectionError::X11Error(_)));
        assert!(peer_hung_up(reader.as_fd()), "rejected send_selection must close the fd");
        assert_eq!(xwm.incoming_selection_transfers(), 0);

        let mut handler = test_handler(xwm, loop_handle.clone(), false);
        handle_event(
            &loop_handle,
            &mut handler,
            id,
            Event::SelectionRequest(SelectionRequestEvent {
                response_type: 0,
                sequence: 0,
                time: 0,
                owner: clipboard_window,
                requestor: 9001,
                selection: clipboard_atom,
                target: utf8_atom,
                property: wl_selection_atom,
            }),
        )
        .expect("selection request after shutdown must return cleanly");
        assert_eq!(handler.send_selection_calls, 0);
        assert_eq!(handler.xwm.as_ref().unwrap().outgoing_selection_transfers(), 0);
    }

    /// Every request the fake server received since the last call, as
    /// (opcode, first word after the header) pairs.
    fn sent_requests(conn: &XwmConnection, server: &mut UnixStream) -> Vec<(u8, u32)> {
        use std::io::Read;
        conn.flush().expect("flush test connection");
        server.set_nonblocking(true).expect("nonblocking fake server");
        let mut bytes = Vec::new();
        let mut block = [0; 4096];
        loop {
            match server.read(&mut block) {
                Ok(0) => break,
                Ok(n) => bytes.extend_from_slice(&block[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("read fake server: {e}"),
            }
        }
        let mut requests = Vec::new();
        let mut remaining = bytes.as_slice();
        while remaining.len() >= 8 {
            let length = usize::from(u16::from_ne_bytes([remaining[2], remaining[3]])) * 4;
            let word = u32::from_ne_bytes(remaining[4..8].try_into().unwrap());
            requests.push((remaining[0], word));
            remaining = &remaining[length..];
        }
        requests
    }

    #[test]
    fn a_refused_targets_discovery_or_transfer_is_retired_without_reading_a_property() {
        use std::io::Read;
        const DESTROY_WINDOW: u8 = 4;
        let event_loop = calloop::EventLoop::<TestXwmHandler>::try_new().expect("create event loop");
        let loop_handle = event_loop.handle();
        let (mut xwm, mut server) = test_xwm();
        let id = xwm.id();
        let conn = xwm.conn.clone();
        // The setup request and the window manager's own windows.
        conn.flush().expect("flush setup");
        server.set_nonblocking(true).expect("nonblocking fake server");
        let mut setup = [0; 4096];
        while server.read(&mut setup).is_ok_and(|n| n > 0) {}
        let (clipboard, targets, utf8) = (xwm.atoms.CLIPBOARD, xwm.atoms.TARGETS, xwm.atoms.UTF8_STRING);
        xwm.clipboard.owner = 300;
        xwm.clipboard.discovery = Some(SelectionDiscovery {
            owner: 300,
            requestor: 400,
            timestamp: 30,
        });
        let (reader, _, _) = insert_test_incoming(&mut xwm, &loop_handle, SelectionTarget::Clipboard, 5001, false);
        let mut handler = test_handler(xwm, loop_handle.clone(), false);

        // ICCCM 2.2: the refusal names the requested target, TARGETS.
        let refusal = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: 30,
            requestor: 400,
            selection: clipboard,
            target: targets,
            property: x11rb::NONE,
        };
        handle_event(&loop_handle, &mut handler, id, Event::SelectionNotify(refusal)).unwrap();
        assert!(handler.xwm.as_ref().unwrap().clipboard.discovery.is_none());
        assert_eq!(sent_requests(&conn, &mut server), vec![(DESTROY_WINDOW, 400)]);

        // A refused data conversion is given up at once; reading its
        // property would wait for a server answer that never comes.
        let failed = SelectionNotifyEvent {
            requestor: 5001,
            target: utf8,
            ..refusal
        };
        handle_event(&loop_handle, &mut handler, id, Event::SelectionNotify(failed)).unwrap();
        assert_eq!(handler.xwm.as_ref().unwrap().incoming_selection_transfers(), 0);
        assert!(peer_hung_up(reader.as_fd()));
        assert_eq!(sent_requests(&conn, &mut server), vec![(DESTROY_WINDOW, 5001)]);

        // A target of None, even naming a property, is a refusal as well.
        let xwm = handler.xwm.as_mut().unwrap();
        xwm.clipboard.discovery = Some(SelectionDiscovery {
            owner: 300,
            requestor: 401,
            timestamp: 31,
        });
        let nonstandard = SelectionNotifyEvent {
            time: 31,
            requestor: 401,
            target: x11rb::NONE,
            property: xwm.atoms._WL_SELECTION,
            ..refusal
        };
        handle_event(&loop_handle, &mut handler, id, Event::SelectionNotify(nonstandard)).unwrap();
        assert!(handler.xwm.as_ref().unwrap().clipboard.discovery.is_none());
        assert_eq!(sent_requests(&conn, &mut server), vec![(DESTROY_WINDOW, 401)]);
    }

    #[test]
    fn a_surface_committing_after_its_window_manager_was_torn_down_is_ignored() {
        use std::io::Write;
        use wayland_protocols::xwayland::shell::v1::server::xwayland_shell_v1::XwaylandShellV1;
        use wayland_server::protocol::wl_compositor::WlCompositor;
        let event_loop = calloop::EventLoop::<TestXwmHandler>::try_new().expect("create event loop");
        let (xwm, _server) = test_xwm();
        let id = xwm.id();
        let mut handler = test_handler(xwm, event_loop.handle(), false);
        let mut display = wayland_server::Display::<TestXwmHandler>::new().expect("create test display");
        let dh = display.handle();
        handler.shell_state = xwayland_shell::XWaylandShellState::new::<TestXwmHandler>(&dh);
        handler.compositor = Some(crate::wayland::compositor::CompositorState::new::<TestXwmHandler>(&dh));
        let (mut peer, server) = UnixStream::pair().expect("create unix stream pair");
        let data = Arc::new(crate::xwayland::XWaylandClientData::without_process());
        data.user_data().insert_if_missing(|| id);
        let client = dh.clone().insert_client(server, data).expect("insert Xwayland client");
        let compositor = client
            .create_resource::<WlCompositor, _, TestXwmHandler>(&dh, 6, ())
            .unwrap()
            .id()
            .protocol_id();
        let shell = client
            .create_resource::<XwaylandShellV1, _, TestXwmHandler>(&dh, 1, ())
            .unwrap()
            .id()
            .protocol_id();
        let mut request = |handler: &mut TestXwmHandler, object: u32, opcode: u16, payload: &[u32]| {
            let mut bytes = Vec::new();
            bytes.extend(object.to_ne_bytes());
            bytes.extend((((8 + payload.len() * 4) as u32) << 16 | u32::from(opcode)).to_ne_bytes());
            for word in payload {
                bytes.extend(word.to_ne_bytes());
            }
            peer.write_all(&bytes).expect("send request");
            display.dispatch_clients(handler).expect("dispatch request");
        };
        let (surface, xwayland_surface) = (2, 3);
        request(&mut handler, compositor, 0, &[surface]);
        request(&mut handler, shell, 1, &[xwayland_surface, surface]);
        request(&mut handler, xwayland_surface, 0, &[7, 0]);
        // The window manager goes away before the surface's first commit.
        handler.xwm.take();
        request(&mut handler, surface, 6, &[]);
        assert!(handler.try_xwm_state(id).is_none());
    }

    #[test]
    fn repeatable_property_change_matches_only_server_made_new_values_except_wl_selection() {
        use x11rb::protocol::xproto::{
            MapRequestEvent, PropertyNotifyEvent, MAP_REQUEST_EVENT, PROPERTY_NOTIFY_EVENT,
        };
        let atoms = test_atoms();
        let wm_name = AtomEnum::WM_NAME.into();
        let server_wm_name = Event::PropertyNotify(PropertyNotifyEvent {
            response_type: PROPERTY_NOTIFY_EVENT,
            sequence: 1,
            window: 42,
            atom: wm_name,
            time: 0,
            state: Property::NEW_VALUE,
        });
        assert_eq!(
            repeatable_property_change(&server_wm_name, atoms._WL_SELECTION),
            Some((42, wm_name))
        );

        let sent_wm_name = Event::PropertyNotify(PropertyNotifyEvent {
            response_type: PROPERTY_NOTIFY_EVENT | 0x80,
            sequence: 1,
            window: 42,
            atom: wm_name,
            time: 0,
            state: Property::NEW_VALUE,
        });
        assert_eq!(repeatable_property_change(&sent_wm_name, atoms._WL_SELECTION), None);

        let deleted_wm_name = Event::PropertyNotify(PropertyNotifyEvent {
            response_type: PROPERTY_NOTIFY_EVENT,
            sequence: 1,
            window: 42,
            atom: wm_name,
            time: 0,
            state: Property::DELETE,
        });
        assert_eq!(
            repeatable_property_change(&deleted_wm_name, atoms._WL_SELECTION),
            None
        );

        let wl_selection = Event::PropertyNotify(PropertyNotifyEvent {
            response_type: PROPERTY_NOTIFY_EVENT,
            sequence: 1,
            window: 42,
            atom: atoms._WL_SELECTION,
            time: 0,
            state: Property::NEW_VALUE,
        });
        assert_eq!(repeatable_property_change(&wl_selection, atoms._WL_SELECTION), None);

        let map_request = Event::MapRequest(MapRequestEvent {
            response_type: MAP_REQUEST_EVENT,
            sequence: 1,
            parent: 1,
            window: 42,
        });
        assert_eq!(repeatable_property_change(&map_request, atoms._WL_SELECTION), None);
    }

    #[test]
    fn property_notify_with_ignored_sequence_is_still_handled() {
        use x11rb::protocol::xproto::{PropertyNotifyEvent, PROPERTY_NOTIFY_EVENT};
        let event_loop = calloop::EventLoop::<TestXwmHandler>::try_new().expect("create event loop");
        let loop_handle = event_loop.handle();
        let (mut xwm, server) = test_xwm();
        let id = xwm.id();
        let window = 0x0040_0001;
        let surface = X11Surface::new(
            Some(&xwm),
            window,
            false,
            Arc::downgrade(&xwm.conn),
            xwm.atoms,
            Rectangle::default(),
        );
        xwm.windows.push(surface);
        xwm.sequences_to_ignore.push(Reverse(17));
        let mut handler = test_handler(xwm, loop_handle.clone(), false);

        // Close the server end so attempting the title read returns Err;
        // skipping the event by sequence number would return Ok(()).
        drop(server);
        let event = Event::PropertyNotify(PropertyNotifyEvent {
            response_type: PROPERTY_NOTIFY_EVENT,
            sequence: 17,
            window,
            atom: AtomEnum::WM_NAME.into(),
            time: 0,
            state: Property::NEW_VALUE,
        });
        assert!(
            handle_event(&loop_handle, &mut handler, id, event).is_err(),
            "property change was skipped by sequences_to_ignore instead of reading the title"
        );
    }

    #[test]
    fn randr_notify_returns_error_when_connection_closes_between_primary_queries() {
        use std::io::{Read, Write};
        use x11rb::protocol::{
            randr::{NotifyData, NotifyEvent, GET_OUTPUT_PRIMARY_REQUEST},
            xproto::QUERY_EXTENSION_REQUEST,
        };
        use x11rb::x11_utils::TryParse;

        const RANDR_MAJOR_OPCODE: u8 = 140;
        const RANDR_FIRST_EVENT: u8 = 89;
        const RANDR_FIRST_ERROR: u8 = 147;

        let event_loop = calloop::EventLoop::<TestXwmHandler>::try_new().expect("create event loop");
        let loop_handle = event_loop.handle();
        let (xwm, mut server) = test_xwm();
        let id = xwm.id();
        let mut handler = test_handler(xwm, loop_handle.clone(), false);

        let fake_server = std::thread::spawn(move || {
            // Read the 12-byte X11 connection setup request.
            let mut setup = [0u8; 12];
            server.read_exact(&mut setup).expect("read X11 setup request");
            let mut seq: u16 = 0;
            let mut primary_queries = 0usize;
            loop {
                let mut hdr = [0u8; 4];
                if server.read_exact(&mut hdr).is_err() {
                    break;
                }
                seq = seq.wrapping_add(1);
                let length_words = usize::from(u16::from_ne_bytes([hdr[2], hdr[3]]));
                let body_len = length_words.saturating_sub(1) * 4;
                let mut body = vec![0u8; body_len];
                if !body.is_empty() && server.read_exact(&mut body).is_err() {
                    break;
                }
                match hdr[0] {
                    QUERY_EXTENSION_REQUEST => {
                        let mut reply = [0u8; 32];
                        reply[0] = 1; // Reply
                        reply[2..4].copy_from_slice(&seq.to_ne_bytes());
                        reply[8] = 1; // present
                        reply[9] = RANDR_MAJOR_OPCODE;
                        reply[10] = RANDR_FIRST_EVENT;
                        reply[11] = RANDR_FIRST_ERROR;
                        server.write_all(&reply).expect("write QueryExtension reply");
                    }
                    RANDR_MAJOR_OPCODE if hdr[1] == GET_OUTPUT_PRIMARY_REQUEST => {
                        primary_queries += 1;
                        if primary_queries == 1 {
                            let mut reply = [0u8; 32];
                            reply[0] = 1; // Reply
                            reply[2..4].copy_from_slice(&seq.to_ne_bytes());
                            reply[8..12].copy_from_slice(&7u32.to_ne_bytes());
                            server.write_all(&reply).expect("write first GetOutputPrimary reply");
                        } else {
                            // Close the socket on the second query inside get_randr_primary_output.
                            drop(server);
                            break;
                        }
                    }
                    _ => {}
                }
            }
        });

        let (notify_data, _) = NotifyData::try_parse(&[0u8; 28]).expect("zeroed NotifyData");
        let event = Event::RandrNotify(NotifyEvent {
            response_type: RANDR_FIRST_EVENT + 1,
            sub_code: Notify::OUTPUT_CHANGE,
            sequence: 0,
            u: notify_data,
        });
        let result = handle_event(&loop_handle, &mut handler, id, event);
        fake_server.join().expect("fake X server thread");
        assert!(
            result.is_err(),
            "closing the connection between RandR primary queries should return Err, not Ok"
        );
        assert_eq!(handler.xwm.as_ref().unwrap().randr_primary, 0);
    }
}
