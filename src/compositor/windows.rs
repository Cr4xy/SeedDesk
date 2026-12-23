use super::*;

/// Keyboard recipient for a window. X11 clients need both Wayland event delivery and an X
/// window-manager focus transition so their private X server routes events to the right window.
#[derive(Clone, Debug, PartialEq)]
pub enum KeyboardFocusTarget {
    Wayland(WlSurface),
    X11 {
        window: Box<X11Surface>,
        surface: WlSurface,
    },
}

impl KeyboardFocusTarget {
    pub(super) fn surface(&self) -> &WlSurface {
        match self {
            Self::Wayland(surface) | Self::X11 { surface, .. } => surface,
        }
    }
}

impl IsAlive for KeyboardFocusTarget {
    fn alive(&self) -> bool {
        match self {
            Self::Wayland(surface) => surface.alive(),
            Self::X11 { window, surface } => window.alive() && surface.alive(),
        }
    }
}

impl WaylandFocus for KeyboardFocusTarget {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        Some(Cow::Borrowed(self.surface()))
    }
}

impl From<WlSurface> for KeyboardFocusTarget {
    fn from(surface: WlSurface) -> Self {
        Self::Wayland(surface)
    }
}

impl From<PopupKind> for KeyboardFocusTarget {
    fn from(popup: PopupKind) -> Self {
        Self::Wayland(popup.into())
    }
}

impl From<KeyboardFocusTarget> for WlSurface {
    fn from(target: KeyboardFocusTarget) -> Self {
        target.surface().clone()
    }
}

impl KeyboardTarget<WaylandState> for KeyboardFocusTarget {
    fn enter(
        &self,
        seat: &Seat<WaylandState>,
        data: &mut WaylandState,
        keys: Vec<KeysymHandle<'_>>,
        serial: Serial,
    ) {
        if seat == &data.seat {
            let pressed = keys.iter().map(KeysymHandle::raw_code).collect::<Vec<_>>();
            if data.resume_keyboard_enter(self, &pressed, serial) {
                return;
            }
        }
        if seat != &data.seat {
            let pressed = keys
                .iter()
                .flat_map(|key| (key.raw_code().raw() - 8).to_ne_bytes())
                .collect::<Vec<_>>();
            if let Self::X11 { window, .. } = self {
                KeyboardTarget::enter(window.as_ref(), seat, data, keys, serial);
            }
            data.deliver_keyboard_enter(self.surface(), &pressed, serial);
            return;
        }
        match self {
            Self::Wayland(surface) => KeyboardTarget::enter(surface, seat, data, keys, serial),
            Self::X11 { window, .. } => {
                KeyboardTarget::enter(window.as_ref(), seat, data, keys, serial)
            }
        }
    }

    fn leave(&self, seat: &Seat<WaylandState>, data: &mut WaylandState, serial: Serial) {
        if seat == &data.seat && data.retain_keyboard_leave(self, serial) {
            return;
        }
        if seat != &data.seat {
            if let Self::X11 { window, .. } = self {
                KeyboardTarget::leave(window.as_ref(), seat, data, serial);
            }
            data.deliver_keyboard_leave(self.surface(), serial);
            return;
        }
        match self {
            Self::Wayland(surface) => KeyboardTarget::leave(surface, seat, data, serial),
            Self::X11 { window, .. } => KeyboardTarget::leave(window.as_ref(), seat, data, serial),
        }
    }

    fn key(
        &self,
        seat: &Seat<WaylandState>,
        data: &mut WaylandState,
        key: KeysymHandle<'_>,
        state: KeyState,
        serial: Serial,
        time: u32,
    ) {
        // Only keys not intercepted by an input method or the desktop reach here; `heard` records
        // whether the focused client actually has a keyboard.
        let heard = data.client_has_keyboard(self.surface());
        note_seat_press(
            seat,
            key_press_source(state),
            serial,
            heard.then_some(self.surface()),
        );
        if seat == &data.seat {
            let code = key.raw_code();
            data.retained_input.keys.retain(|held| *held != code);
            if state == KeyState::Pressed {
                data.retained_input.keys.push(code);
            }
        }
        if seat != &data.seat {
            data.deliver_keyboard_key(self.surface(), key.raw_code(), state, serial, time);
            return;
        }
        match self {
            Self::Wayland(surface) => {
                KeyboardTarget::key(surface, seat, data, key, state, serial, time)
            }
            Self::X11 { window, .. } => {
                KeyboardTarget::key(window.as_ref(), seat, data, key, state, serial, time)
            }
        }
    }

    fn modifiers(
        &self,
        seat: &Seat<WaylandState>,
        data: &mut WaylandState,
        modifiers: ModifiersState,
        serial: Serial,
    ) {
        if seat == &data.seat {
            data.retained_input.modifiers = modifiers;
        }
        if seat != &data.seat {
            data.deliver_keyboard_modifiers(self.surface(), modifiers, serial);
            return;
        }
        match self {
            Self::Wayland(surface) => {
                KeyboardTarget::modifiers(surface, seat, data, modifiers, serial)
            }
            Self::X11 { window, .. } => {
                KeyboardTarget::modifiers(window.as_ref(), seat, data, modifiers, serial)
            }
        }
    }
}

/// Client-facing window abstraction (XDG toplevel or X11 surface); above this, stacking,
/// visibility, focus, and drawing are uniform generation policy.
#[derive(Clone, Debug)]
pub(super) enum WindowShell {
    Xdg(ToplevelSurface),
    /// One window of an application's own X server, managed by the broker as
    /// that server's window manager.
    X11(X11Surface),
}

impl WindowShell {
    /// Checks window identity; deliberately not `PartialEq` because Smithay's X11 equality returns
    /// false once either side is dead, whereas destruction arrives afterwards and identity must
    /// outlive the window for cleanup.
    pub(super) fn same_window(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Xdg(shell), Self::Xdg(other)) => shell == other,
            (Self::X11(shell), Self::X11(other)) => {
                shell.xwm_id() == other.xwm_id() && shell.window_id() == other.window_id()
            }
            _ => false,
        }
    }

    pub(super) fn alive(&self) -> bool {
        match self {
            Self::Xdg(toplevel) => toplevel.alive(),
            Self::X11(surface) => surface.alive(),
        }
    }

    /// Returns the `WlSurface` once one exists: xdg toplevels always have one, whereas X11 windows
    /// exist before Xwayland associates a surface (until then they cannot be drawn, hit-tested, or
    /// focused).
    pub(super) fn surface(&self) -> Option<WlSurface> {
        match self {
            Self::Xdg(toplevel) => Some(toplevel.wl_surface().clone()),
            Self::X11(surface) => surface.wl_surface(),
        }
    }

    pub(super) fn keyboard_focus_target(&self) -> Option<KeyboardFocusTarget> {
        match self {
            Self::Xdg(toplevel) => Some(toplevel.wl_surface().clone().into()),
            Self::X11(window) => window.wl_surface().map(|surface| KeyboardFocusTarget::X11 {
                window: Box::new(window.clone()),
                surface,
            }),
        }
    }

    pub(super) fn title(&self) -> String {
        let title = match self {
            Self::Xdg(toplevel) => compositor::with_states(toplevel.wl_surface(), |states| {
                states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .and_then(|data| data.lock().ok())
                    .and_then(|attributes| attributes.title.clone())
                    .unwrap_or_default()
            }),
            Self::X11(surface) => surface.title(),
        };
        bounded_window_title(&title)
    }

    /// Resolves title-bar ownership live (clients can change via xdg-decoration or
    /// `_MOTIF_WM_HINTS`). Semantics are inverted across shells: xdg defaults to client-side unless
    /// server-side is set, whereas X11 only opts out via hints so plain X11 windows want
    /// decorations.
    pub(super) fn decoration(&self) -> WindowDecoration {
        match self {
            Self::Xdg(toplevel) => {
                if toplevel.with_pending_state(|pending| pending.decoration_mode)
                    == Some(DecorationMode::ServerSide)
                {
                    WindowDecoration::Server
                } else {
                    WindowDecoration::Client
                }
            }
            Self::X11(surface) => {
                if surface.is_decorated() {
                    WindowDecoration::Client
                } else {
                    WindowDecoration::Server
                }
            }
        }
    }

    /// Reads the client's app ID live (may be set late). X11 has no single field: `WM_CLASS` class
    /// names the application, with instance used only as a fallback when class is unset.
    pub(super) fn client_app_id(&self) -> String {
        let declared = match self {
            Self::Xdg(toplevel) => compositor::with_states(toplevel.wl_surface(), |states| {
                states
                    .data_map
                    .get::<XdgToplevelSurfaceData>()
                    .and_then(|data| data.lock().ok())
                    .and_then(|attributes| attributes.app_id.clone())
                    .unwrap_or_default()
            }),
            Self::X11(surface) => {
                let class = surface.class();
                if class.is_empty() {
                    surface.instance()
                } else {
                    class
                }
            }
        };
        bounded_client_app_id(&declared)
    }

    /// The X server this window belongs to, if any. Every window one server
    /// shows belongs to the single application the broker started it for.
    pub(super) fn xwm_id(&self) -> Option<XwmId> {
        match self {
            Self::Xdg(_) => None,
            Self::X11(surface) => surface.xwm_id(),
        }
    }

    /// Reads client size limits live in logical pixels (Smithay already converts X11
    /// `WM_NORMAL_HINTS` from device pixels); an xdg bound of 0 means unbounded.
    pub(super) fn size_limits(&self) -> WindowSizeLimits {
        let stated = |size: Option<SmithaySize<i32, Logical>>| {
            size.map(|size| WindowSize {
                width: size.w,
                height: size.h,
            })
        };
        match self {
            Self::Xdg(toplevel) => compositor::with_states(toplevel.wl_surface(), |states| {
                let mut cached = states.cached_state.get::<SurfaceCachedState>();
                let current = cached.current();
                WindowSizeLimits::bounded(
                    stated(Some(current.min_size)),
                    stated(Some(current.max_size)),
                )
            }),
            Self::X11(surface) => {
                WindowSizeLimits::bounded(stated(surface.min_size()), stated(surface.max_size()))
            }
        }
    }

    /// Declares the size the generation gave this window to its client. An xdg
    /// toplevel collects it for the next configure; an X11 window is told
    /// straight away, because X has nothing to collect it into.
    pub(super) fn declare_geometry(&self, rectangle: Rect) {
        match self {
            Self::Xdg(toplevel) => toplevel.with_pending_state(|pending| {
                pending.size = Some((rectangle.width, rectangle.height).into());
            }),
            Self::X11(surface) => {
                if let Err(error) = surface.configure(SmithayRectangle::new(
                    (rectangle.x, rectangle.y).into(),
                    (rectangle.width, rectangle.height).into(),
                )) {
                    warn!(event = "x11_window_configure_failed", %error);
                }
            }
        }
    }

    /// Positions a content-fitted window while leaving sizing to the client: xdg toplevels receive
    /// no size (asking the client to pick), while X11 windows move to `origin` at their current or
    /// asked size.
    pub(super) fn declare_client_sized(
        &self,
        origin: (i32, i32),
        asked: Option<SmithaySize<i32, Logical>>,
    ) {
        match self {
            Self::Xdg(toplevel) => toplevel.with_pending_state(|pending| {
                pending.size = None;
            }),
            Self::X11(surface) => {
                let size = asked
                    .filter(|size| size.w > 0 && size.h > 0)
                    .unwrap_or_else(|| surface.geometry().size);
                if let Err(error) = surface.configure(SmithayRectangle::new(origin.into(), size)) {
                    warn!(event = "x11_window_configure_failed", %error);
                }
            }
        }
    }

    pub(super) fn declare_maximized(&self, maximized: bool) {
        match self {
            Self::Xdg(toplevel) => toplevel.with_pending_state(|pending| {
                if maximized {
                    pending.states.set(xdg_toplevel::State::Maximized);
                } else {
                    pending.states.unset(xdg_toplevel::State::Maximized);
                }
            }),
            Self::X11(surface) => {
                if let Err(error) = surface.set_maximized(maximized) {
                    warn!(event = "x11_window_maximize_failed", %error);
                }
            }
        }
    }

    pub(super) fn declare_fullscreen(&self, fullscreen: bool) {
        match self {
            Self::Xdg(toplevel) => toplevel.with_pending_state(|pending| {
                if fullscreen {
                    pending.states.set(xdg_toplevel::State::Fullscreen);
                } else {
                    pending.states.unset(xdg_toplevel::State::Fullscreen);
                }
            }),
            Self::X11(surface) => {
                if let Err(error) = surface.set_fullscreen(fullscreen) {
                    warn!(event = "x11_window_fullscreen_failed", %error);
                }
            }
        }
    }

    /// X11 clients wait for WM_STATE after requesting minimization. Xdg-shell
    /// has no corresponding state in its configure.
    pub(super) fn declare_minimized(&self, minimized: bool) {
        if let Self::X11(surface) = self {
            if let Err(error) = surface.set_minimized(minimized) {
                warn!(event = "x11_window_minimization_failed", %error);
            }
        }
    }

    pub(super) fn request_close(&self) {
        match self {
            Self::Xdg(toplevel) => toplevel.send_close(),
            // Smithay sends `WM_DELETE_WINDOW` to an X11 client that declared
            // it and closes the connection to one that did not, which is the
            // same ask spelled the only two ways X has for it.
            Self::X11(surface) => {
                if let Err(error) = surface.close() {
                    warn!(event = "x11_window_close_failed", %error);
                }
            }
        }
    }

    pub(super) fn declare_activated(&self, activated: bool) {
        match self {
            Self::Xdg(toplevel) => toplevel.with_pending_state(|pending| {
                if activated {
                    pending.states.set(xdg_toplevel::State::Activated);
                } else {
                    pending.states.unset(xdg_toplevel::State::Activated);
                }
            }),
            // Activation is client-visible window state. The seat's X11-aware
            // keyboard target separately moves the X server's input focus.
            Self::X11(surface) => {
                if let Err(error) = surface.set_activated(activated) {
                    warn!(event = "x11_window_activation_failed", %error);
                }
            }
        }
    }

    /// Sends everything declared since the last one as a single change. Only
    /// xdg-shell collects; an X11 window was told each part as it was stated.
    pub(super) fn flush(&self) {
        match self {
            // Smithay emits nothing when neither size nor state changed, so a
            // window with nothing pending costs a comparison.
            Self::Xdg(toplevel) => {
                toplevel.send_pending_configure();
            }
            Self::X11(_) => {}
        }
    }
}

pub(super) struct WindowRecord {
    /// Skip the surface state lock for clients that never declare a private
    /// field. Only the committed surface state decides what is visible.
    pub(super) tracks_sensitive_input: bool,
    /// The size of the window its client last showed: a commit changing it
    /// while the desktop presents the window apart is reported to the
    /// generation ([`DesktopEvent::WindowRedrawn`]).
    pub(super) drawn_size: Option<SmithaySize<i32, Logical>>,
    /// The ordinary parent witnessed at first map, excluding foreign visual
    /// relationships. Only this origin can extend a window-control family.
    pub(super) origin_parent: Option<Option<u64>>,
    /// Visual parentage from an import remains non-authoritative after parent
    /// promotion, even when the promoted edge no longer owns a live import.
    pub(super) parent_is_foreign: bool,
    pub(super) id: u64,
    pub(super) shell: WindowShell,
    pub(super) rectangle: Rect,
    /// Which sides of `rectangle` this window is drawn from while its client
    /// is still showing a different size, derived from the last change to the
    /// rectangle by [`window_anchor`].
    pub(super) anchor: WindowAnchor,
    pub(super) mapped: bool,
    /// Current-launch requests held until the client supplies its first buffer.
    pub(super) initial_maximized: bool,
    pub(super) initial_fullscreen: bool,
    pub(super) application: Option<String>,
    pub(super) application_instance: Option<DesktopApplicationInstance>,
    /// Opaque context supplied by the generation that launched this window's
    /// authenticated process tree.
    pub(super) launch_context: u64,
    /// Opaque identity of the live connection that owns this window. Assigned
    /// once when the window is adopted and reported unchanged afterwards.
    pub(super) client_connection: u64,
    /// Whether the desktop chose the rectangle this window was adopted on.
    /// Settled once, here, and reported unchanged for the window's whole life.
    pub(super) arrival: WindowArrival,
    /// Size the client requested before desktop placement, latched once received and `None` for
    /// desktop-sized windows.
    pub(super) client_size: Option<WindowSize>,
    /// Whether that answer is still owed. Nothing about this window's size is
    /// declared to its client while it is — a client asked how large it wants
    /// to be has to be left alone to answer.
    pub(super) awaiting_client_size: bool,
    /// What the generation last said about showing this window. The broker
    /// draws, hit-tests, and focuses only a window the desktop shows, and
    /// declares the rest of this to the client.
    pub(super) presentation: WindowPresentation,
    /// Stable element ID for a fitted window's black letterbox bars; persisted across frames so
    /// renderer damage tracking only repaints bars on move or resize.
    pub(super) letterbox: Id,
    /// True once drawn until the generation answers with placement, preventing a visible jump from
    /// the adoption rectangle; never held if the desktop generation has failed.
    pub(super) awaiting_placement: bool,
}

/// One live `xdg-foreign` export. Object destruction is revocation; retaining
/// the surface here lets the ordinary canonical-window snapshot expose the
/// handle without teaching the stable broker any portal policy.
pub(super) struct ExportedParentHandle {
    pub(super) object: ZxdgExportedV2,
    pub(super) surface: WlSurface,
    pub(super) handle: String,
}

/// Removes a canonical window and marks `windows_changed` so the generation recomposes its scene;
/// otherwise stale chrome from the removed window lingers.
pub(super) fn remove_canonical_window<T>(
    windows: &mut Vec<T>,
    windows_changed: &mut bool,
    state_revision: &mut u64,
    position: usize,
) -> T {
    let removed = windows.remove(position);
    *windows_changed = true;
    *state_revision = state_revision.saturating_add(1);
    removed
}

/// Returns a client's windows front-to-back with withheld windows ordered last; X11 servers
/// hit-test pointers by stacking order, so keeping hidden windows last stops them stealing clicks
/// from visible ones.
pub(super) fn client_windows_front_to_back<T>(
    bottom_to_top: &[T],
    of_client: impl Fn(&T) -> bool + Copy,
    shown: impl Fn(&T) -> bool + Copy,
) -> impl Iterator<Item = &T> {
    let mine = move |window: &&T| of_client(window);
    bottom_to_top
        .iter()
        .rev()
        .filter(mine)
        .filter(move |window| shown(window))
        .chain(
            bottom_to_top
                .iter()
                .rev()
                .filter(mine)
                .filter(move |window| !shown(window)),
        )
}

/// Immutable origin facts for a new window (authenticated launch, context, arrival, and
/// desktop-initiated flag), all settled before creation.
pub(super) struct WindowOrigin {
    /// The exact authenticated launch scope. An application ID can repeat;
    /// this cannot while the launch is alive, so it is what policy compares to
    /// associate a window with a service request.
    pub(super) application_instance: Option<DesktopApplicationInstance>,
    pub(super) launch_context: u64,
    pub(super) arrival: WindowArrival,
    pub(super) desktop_initiated: bool,
}

/// Client's initial size state; `asked` and `awaited` are separate because both desktop-sized and
/// still-pending windows have `asked: None`, while only `awaited` suppresses broker size
/// declarations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ClientSize {
    pub(super) asked: Option<WindowSize>,
    pub(super) awaited: bool,
}

impl ClientSize {
    /// A window the desktop sized: its client is told how large it is and is
    /// never asked.
    pub(super) const STATED: Self = Self {
        asked: None,
        awaited: false,
    };

    pub(super) const AWAITED: Self = Self {
        asked: None,
        awaited: true,
    };

    /// A window whose client had already said, which is every X11 window: an X
    /// client sizes its window before it asks for it to be mapped.
    pub(super) const fn asked(size: WindowSize) -> Self {
        Self {
            asked: Some(size),
            awaited: false,
        }
    }
}

impl WindowRecord {
    /// Whether this window takes part in the desktop at all: its client has
    /// content and the generation is showing it. Everything the broker puts on
    /// screen or resolves the pointer against asks exactly this.
    pub(super) fn presented(&self) -> bool {
        self.shell.alive() && self.mapped && self.presentation.shown && !self.awaiting_placement
    }

    /// Logs `application_mapped` once placement is released rather than on first draw, so journal
    /// consumers get the real shown rectangle instead of the temporary adoption rectangle.
    pub(super) fn record_shown(&self) {
        // Logs both `surface_origin` and `rectangle` because client-side shadows or subsurface
        // title bars can place the surface tree origin outside or inside the window rectangle.
        let origin = self.surface_origin();
        info!(
            event = "application_mapped",
            application_id = self.application.as_deref().unwrap_or("unmanaged"),
            window = self.id,
            x = self.rectangle.x,
            y = self.rectangle.y,
            width = self.rectangle.width,
            height = self.rectangle.height,
            surface_x = origin.x,
            surface_y = origin.y
        );
    }

    pub(super) fn surface(&self) -> Option<WlSurface> {
        self.shell.surface()
    }

    /// Returns the client's drawable area inside generation-owned chrome; layout, pointer
    /// hit-testing, and resize edges use the outer `rectangle`, while client geometry uses this
    /// inset.
    pub(super) fn client_rectangle(&self) -> Rect {
        self.presentation.frame.inset(self.rectangle)
    }

    pub(super) fn content_picture(&self) -> Option<ContentPicture> {
        self.presentation
            .content_fit?
            .picture(self.client_rectangle())
    }

    /// Integer logical origin of the surface tree (equal to `rectangle` for X11/no-geometry
    /// windows); for scaled fitted windows this rounds to the nearest pixel for X11/menu anchors,
    /// whereas rendering uses `Self::placement`.
    pub(super) fn surface_origin(&self) -> SmithayPoint<i32, Logical> {
        if let Some(picture) = self.content_picture() {
            let corner = picture.surface_origin();
            return SmithayPoint::from((corner.x.round() as i32, corner.y.round() as i32));
        }
        let shown = self
            .surface()
            .as_ref()
            .map_or_else(ShownWindow::default, shown_window);
        window_surface_origin(self.client_rectangle(), self.anchor, shown)
    }

    pub(super) fn placement(&self) -> SurfacePlacement {
        match self.content_picture() {
            Some(picture) => {
                let corner = picture.surface_origin();
                SurfacePlacement {
                    origin: SmithayPoint::from((corner.x, corner.y)),
                    scale: picture.scale,
                    anchor: self.surface_origin(),
                }
            }
            None => {
                let origin = self.surface_origin();
                SurfacePlacement {
                    origin: origin.to_f64(),
                    scale: 1.0,
                    anchor: origin,
                }
            }
        }
    }

    pub(super) fn client_geometry(&self) -> ClientGeometry {
        let Some(fit) = self.presentation.content_fit else {
            return ClientGeometry::Rectangle(self.client_rectangle());
        };
        let anchor = self.surface_origin();
        match fit.client {
            Some(size) => ClientGeometry::Rectangle(Rect {
                x: anchor.x,
                y: anchor.y,
                width: size.width,
                height: size.height,
            }),
            None => ClientGeometry::ClientSized {
                anchor: (anchor.x, anchor.y),
            },
        }
    }

    /// Returns maximized/fullscreen states for the client, suppressed to default when `content_fit`
    /// is active; telling an X11 app (e.g. a game) it is fullscreen makes it resize its surface to
    /// screen size and break fitting.
    pub(super) fn client_states(&self) -> ClientStates {
        if self.presentation.content_fit.is_some() {
            return ClientStates::default();
        }
        ClientStates {
            maximized: self.presentation.maximized,
            fullscreen: self.presentation.fullscreen,
        }
    }

    pub(super) fn declare_client_geometry(&self, asked: Option<SmithaySize<i32, Logical>>) {
        match self.client_geometry() {
            ClientGeometry::Rectangle(rectangle) => self.shell.declare_geometry(rectangle),
            ClientGeometry::ClientSized { anchor } => {
                self.shell.declare_client_sized(anchor, asked);
            }
        }
    }

    /// Whether a desktop point reaches this window's client at all. A point on
    /// a fitted window's bars belongs to the window and reaches no program.
    pub(super) fn client_reaches(&self, point: crate::model::Point) -> bool {
        match self.content_picture() {
            Some(picture) => picture.contains(point),
            None => self.client_rectangle().contains(point),
        }
    }

    pub(super) fn draws(&self, surface: &WlSurface) -> bool {
        self.shell.surface().as_ref() == Some(surface)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ClientStates {
    pub(super) maximized: bool,
    pub(super) fullscreen: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ClientGeometry {
    Rectangle(Rect),
    ClientSized { anchor: (i32, i32) },
}

/// Affine desktop-to-surface transform (`origin`, `scale`, integer `anchor`) unifying ordinary
/// (scale 1) and content-fitted windows for drawing, hit-testing, and pointer delivery.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SurfacePlacement {
    pub(super) origin: SmithayPoint<f64, Logical>,
    /// Desktop pixels per surface pixel: one for every ordinary window.
    pub(super) scale: f64,
    /// The whole desktop pixel the window's client is told it stands at, and
    /// that its X server measures its menus from.
    pub(super) anchor: SmithayPoint<i32, Logical>,
}

impl SurfacePlacement {
    pub(super) fn to_surface(self, point: crate::model::Point) -> SmithayPoint<f64, Logical> {
        SmithayPoint::from((
            (point.x - self.origin.x) / self.scale,
            (point.y - self.origin.y) / self.scale,
        ))
    }

    pub(super) fn to_desktop(
        self,
        point: SmithayPoint<f64, Logical>,
    ) -> SmithayPoint<f64, Logical> {
        SmithayPoint::from((
            self.origin.x + point.x * self.scale,
            self.origin.y + point.y * self.scale,
        ))
    }

    /// Computes a per-point synthetic origin (`point - local`) for one-shot hit tests/drags on
    /// scaled windows. Seats cannot retain this across pointer motion and use
    /// `WaylandState::seat_pointer_focus` instead.
    pub(super) fn delivery_origin(
        point: crate::model::Point,
        local: SmithayPoint<f64, Logical>,
    ) -> SmithayPoint<f64, Logical> {
        SmithayPoint::from((point.x - local.x, point.y - local.y))
    }

    pub(super) fn covering_rectangle(self, rectangle: SmithayRectangle<i32, Logical>) -> Rect {
        let top_left = self.to_desktop(rectangle.loc.to_f64());
        let bottom_right = self.to_desktop((rectangle.loc + rectangle.size).to_f64());
        let x = top_left.x.floor();
        let y = top_left.y.floor();
        Rect {
            x: x as i32,
            y: y as i32,
            width: (bottom_right.x.ceil() - x) as i32,
            height: (bottom_right.y.ceil() - y) as i32,
        }
    }
}

#[derive(Clone)]
pub(super) struct FittedPicture {
    pub(super) picture: ContentPicture,
    pub(super) scaling: ContentScaling,
    pub(super) letterbox: Id,
}

#[derive(Clone)]
pub(super) struct WindowSnapshot {
    pub(super) id: u64,
    /// Suppress effects for this presentation only. This bit conveys no
    /// authority to the client whose window is protected.
    pub(super) private_input: bool,
    pub(super) visual: Option<WindowVisualTransform>,
    pub(super) surface: WlSurface,
    /// Screen origin where the surface tree starts (differs from `rectangle` by any CSD shadow or
    /// subsurface frame offset).
    pub(super) origin: SmithayPoint<i32, Logical>,
    /// The complete window rectangle, including generation-owned chrome.
    pub(super) outer_rectangle: Rect,
    /// Client's effective window geometry (excluding generation chrome), used for layout, pointer
    /// hit-testing, and resize edges.
    pub(super) rectangle: Rect,
    /// Display clocking this surface tree (matching `wl_output.enter` and fractional scale); the
    /// first live output is a liveness fallback when temporarily off-output.
    pub(super) callback_output: Option<Output>,
    /// The window's own popups, topmost first, in the same screen space as
    /// `rectangle`.
    pub(super) popups: Vec<PopupSnapshot>,
    pub(super) placement: SurfacePlacement,
    pub(super) fitted: Option<FittedPicture>,
}

impl WindowSnapshot {
    pub(super) fn privately_reaches(&self, area: Rect) -> bool {
        self.private_input
            && std::iter::once(self.outer_rectangle)
                .chain(self.popups.iter().map(|popup| popup.rectangle))
                .any(|shown| rectangles_intersect(shown, area))
    }
}

/// What a window showing one of SeedDesk's decision cards or a private field
/// holds back while an Asset Repository theme is active, for one display's frame.
///
/// Built-in themes, Original and SeedDesk's own pointer effects (swing,
/// companion, pointer particles) keep running over cards and private fields
/// and pause only on exclusive surfaces and credential prompts. When a
/// repository theme is active, a card or field pauses the screen effect, the
/// background program and the scene's particles on the display showing it, and
/// withholds the pointer from theme programs across all displays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PrivateShown {
    /// A protected window shows on some display while a repository theme is active.
    pub(super) anywhere: bool,
    /// A protected window reaches this display while a repository theme is active.
    pub(super) on_display: bool,
}

impl PrivateShown {
    /// What `windows` hold back on the display covering `display` when
    /// `repository_theme` is active. A frame for no known display is held back
    /// as if every protected window showed on it.
    pub(super) fn of(
        windows: &[WindowSnapshot],
        display: Option<Rect>,
        repository_theme: bool,
    ) -> Self {
        if !repository_theme {
            return Self::default();
        }
        let anywhere = windows.iter().any(|window| window.private_input);
        Self {
            anywhere,
            on_display: display.map_or(anywhere, |display| {
                windows
                    .iter()
                    .any(|window| window.privately_reaches(display))
            }),
        }
    }
}

pub(super) struct ClientDndIcon {
    pub(super) surface: WlSurface,
    /// The sole output relationship announced to the surface. It follows the
    /// pointer hotspot rather than the icon's center, matching the output
    /// whose scale determines the cursor-associated surface.
    pub(super) output: Option<Output>,
}

#[derive(Clone)]
pub(super) struct ClientDndIconSnapshot {
    pub(super) surface: WlSurface,
    pub(super) origin: SmithayPoint<i32, Logical>,
    pub(super) rectangle: Rect,
    pub(super) callback_output: Option<Output>,
}

pub(super) struct ClientCursorSurface {
    pub(super) surface: WlSurface,
    /// Surface-local logical coordinates of the pixel the pointer names.
    pub(super) hotspot: SmithayPoint<i32, Logical>,
    /// The sole output relationship announced to this pointer-associated
    /// surface. It follows the hotspot, just like a drag icon's relationship.
    pub(super) output: Option<Output>,
}

#[derive(Clone)]
pub(super) struct ClientCursorSurfaceSnapshot {
    pub(super) surface: WlSurface,
    pub(super) origin: SmithayPoint<i32, Logical>,
    pub(super) rectangle: Rect,
    pub(super) callback_output: Option<Output>,
    /// True when the picture touches SeedDesk's foreground or pointer-opaque
    /// shell art on a plane above programs, so SeedDesk's arrow is drawn in
    /// its place while the surface still travels through the frame unseen.
    pub(super) withheld: bool,
}

#[derive(Clone)]
pub(super) struct PopupSnapshot {
    pub(super) surface: WlSurface,
    pub(super) origin: SmithayPoint<i32, Logical>,
    pub(super) rectangle: Rect,
}

/// Client surface offered to the shell (not a window); the broker holds the role name opaquely and
/// clips rendering to the generation's assigned box so clients cannot paint over the shell.
pub(super) struct InlayRecord {
    pub(super) id: u64,
    pub(super) resource: InlayResource,
    /// What a program asked of the panel it made with the standard layer
    /// shell, or `None` for a surface offered to the shell.
    pub(super) layer: Option<LayerFacts>,
    pub(super) surface: WlSurface,
    pub(super) role: String,
    pub(super) mapped: bool,
    pub(super) placement: Option<Rect>,
    /// The last size configured to the client, so an unchanged placement
    /// sends nothing. `None` until the first configure: an inlay must always
    /// be told a size once, including the zero one that means "nowhere".
    pub(super) configured: Option<(i32, i32)>,
}

#[derive(Clone, Debug)]
pub(super) enum InlayResource {
    /// A surface offered with `seeddesk_shell_v1.get_inlay`.
    Offered(SeeddeskInlayV1),
    /// A panel or overlay made with `zwlr_layer_shell_v1`.
    Layer(LayerSurface),
}

impl InlayResource {
    pub(super) fn is_alive(&self) -> bool {
        match self {
            Self::Offered(resource) => resource.is_alive(),
            Self::Layer(surface) => surface.alive(),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct LayerFacts {
    /// What the client asked, as the generation reads it. Its `placement` is
    /// always `None` here; the record's own placement is the answer.
    pub(super) request: crate::desktop_protocol::DesktopLayerSurface,
    /// Whether its launch may use panels. Until it may, the panel is neither
    /// configured nor reported to the generation.
    pub(super) allowed: bool,
}

impl InlayRecord {
    pub(super) fn presented(&self) -> Option<Rect> {
        self.placement
            .filter(|_| self.mapped && self.resource.is_alive() && self.surface.is_alive())
    }

    pub(super) fn level(&self) -> Option<crate::desktop_protocol::LayerLevel> {
        self.layer.as_ref().map(|layer| layer.request.level)
    }

    /// Whether this record is drawn and hit-tested where offered surfaces
    /// are: above the shell's own art. Overlay panels stand there too.
    pub(super) fn above_shell(&self) -> bool {
        matches!(
            self.level(),
            None | Some(crate::desktop_protocol::LayerLevel::Overlay)
        )
    }

    /// Sends the assigned box size (or 0x0 for unshown) to the client, suppressing repeats so
    /// pointer-motion layouts do not spam configures 60 times a second.
    pub(super) fn configure(&mut self) {
        let size = self
            .placement
            .map_or((0, 0), |placement| (placement.width, placement.height));
        if self.configured == Some(size) {
            return;
        }
        match &self.resource {
            InlayResource::Offered(resource) => {
                self.configured = Some(size);
                resource.configure(size.0, size.1);
            }
            // Only send real, allowed boxes to `zwlr_layer_shell_v1`: 0x0 tells a layer surface to
            // choose its own size, so hidden panels are simply left unconfigured with their last
            // buffer undrawn.
            InlayResource::Layer(surface) => {
                if self.placement.is_none()
                    || !self.layer.as_ref().is_some_and(|layer| layer.allowed)
                {
                    return;
                }
                self.configured = Some(size);
                surface.with_pending_state(|pending| {
                    pending.size = Some(SmithaySize::from(size));
                });
                surface.send_configure();
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct InlaySnapshot {
    pub(super) surface: WlSurface,
    pub(super) rectangle: Rect,
    pub(super) callback_output: Option<Output>,
    /// The stacking layer of a layer-shell panel, or `None` for an offered
    /// surface, which stands where an overlay panel does.
    pub(super) level: Option<crate::desktop_protocol::LayerLevel>,
}

pub(super) fn union_rect(bounds: Rect, rectangle: Rect) -> Rect {
    let x = bounds.x.min(rectangle.x);
    let y = bounds.y.min(rectangle.y);
    Rect {
        x,
        y,
        width: bounds.right().max(rectangle.right()) - x,
        height: bounds.bottom().max(rectangle.bottom()) - y,
    }
}

pub(super) fn output_bounds(outputs: &[Rect]) -> Option<Rect> {
    let first = *outputs.first()?;
    Some(outputs.iter().copied().skip(1).fold(first, union_rect))
}

/// Whether the point lies inside generation shell UI that owns the pointer.
/// A claimed point gives no client surface pointer focus, so shell clicks and
/// motion never leak into a window stacked underneath the shell element.
pub(super) fn point_claimed_by_shell(
    scene: &[SolidSceneElement],
    rasters: &[RasterSceneElement],
    point: crate::model::Point,
) -> bool {
    scene
        .iter()
        .any(|element| element.pointer_opaque && element.rectangle.contains(point))
        || rasters
            .iter()
            .any(|element| element.pointer_opaque && element.rectangle.contains(point))
}

/// Returns whether the topmost shell plane claims buttons/axes here: `Modal` and `Inspection` claim
/// pointer-opaque spans (`Inspection` keeps client pointer focus for hover UI), `Exclusive` claims
/// everywhere, `Chrome` claims nothing.
pub(super) fn modal_pointer_claim_at(
    scene_plane: ScenePlane,
    scene: &[SolidSceneElement],
    rasters: &[RasterSceneElement],
    point: crate::model::Point,
) -> bool {
    match scene_plane {
        ScenePlane::Exclusive => true,
        _ => scene_plane.above_clients() && point_claimed_by_shell(scene, rasters, point),
    }
}

/// Partitions every scroll into Claimed/Delivered/Dropped matching total scroll events, making
/// un-focused dropped scrolls observable since clients ignoring scrolls look identical.
pub(super) const fn pointer_scroll_outcome(modal_claim: bool, focused: bool) -> Counter {
    match (modal_claim, focused) {
        (true, _) => Counter::PointerScrollsClaimed,
        (false, true) => Counter::PointerScrollsDelivered,
        (false, false) => Counter::PointerScrollsUnfocused,
    }
}

/// Partitions both presses and releases to match physical `pointer_buttons` counts; a captured
/// press keeps its release claimed even if the capturing modal closes first.
pub(super) const fn pointer_button_outcome(modal_captured: bool, focused: bool) -> Counter {
    match (modal_captured, focused) {
        (true, _) => Counter::PointerButtonsClaimed,
        (false, true) => Counter::PointerButtonsDelivered,
        (false, false) => Counter::PointerButtonsUnfocused,
    }
}

/// Keep modal button capture paired. A release for the click that opened a
/// modal still belongs to the client that received its press; a release for a
/// press the modal swallowed stays swallowed even if the tool closed first.
pub(super) fn modal_pointer_button_captured(
    held: &mut Vec<u32>,
    modal_claim: bool,
    button: u32,
    state: ButtonState,
) -> bool {
    match state {
        ButtonState::Pressed if modal_claim => {
            note_pointer_button(held, button, state);
            true
        }
        ButtonState::Pressed => false,
        ButtonState::Released => {
            let captured = held.contains(&button);
            note_pointer_button(held, button, state);
            captured
        }
    }
}

pub(super) const fn session_directive_verb(directive: SessionDirective) -> Option<&'static str> {
    match directive {
        SessionDirective::PowerOff => Some("poweroff"),
        SessionDirective::Reboot => Some("reboot"),
        SessionDirective::EndSession => None,
    }
}

pub(super) fn valid_generation_rectangle(rectangle: Rect, outputs: &[Rect]) -> bool {
    if rectangle.width <= 0 || rectangle.height <= 0 {
        return false;
    }
    let Some(right) = rectangle.x.checked_add(rectangle.width) else {
        return false;
    };
    let Some(bottom) = rectangle.y.checked_add(rectangle.height) else {
        return false;
    };
    outputs.iter().any(|output| {
        rectangle.x >= output.x
            && rectangle.y >= output.y
            && right <= output.right()
            && bottom <= output.bottom()
    })
}

pub(super) fn root_surface(surface: &WlSurface) -> WlSurface {
    let mut root = surface.clone();
    while let Some(parent) = compositor::get_parent(&root) {
        root = parent;
    }
    root
}

/// Returns popups front-to-back with offsets from the window's surface origin (Smithay yields
/// nested popups before their parents). Positioners are relative to parent *window geometry*, so
/// parent offset is added and popup offset subtracted.
pub(super) fn window_popup_offsets(
    window_surface: &WlSurface,
) -> Vec<(WlSurface, SmithayPoint<i32, Logical>)> {
    let window_geometry = shown_window(window_surface).offset;
    PopupManager::popups_for_surface(window_surface)
        .map(|(popup, location)| {
            (
                popup.wl_surface().clone(),
                window_geometry + location - popup.geometry().loc,
            )
        })
        .collect()
}

/// Places the surface origin so client-declared window geometry (excluding CSD shadows) aligns with
/// `rectangle`, anchored to the edges `anchor` holds steady during resize so top/left drags don't
/// jitter before the client redraws.
pub(super) fn window_surface_origin(
    rectangle: Rect,
    anchor: WindowAnchor,
    shown: ShownWindow,
) -> SmithayPoint<i32, Logical> {
    let (width, height) = shown
        .size
        .map_or((rectangle.width, rectangle.height), |size| (size.w, size.h));
    let x = match anchor.horizontal {
        HorizontalAnchor::Left => rectangle.x,
        HorizontalAnchor::Right => rectangle.right() - width,
    };
    let y = match anchor.vertical {
        VerticalAnchor::Top => rectangle.y,
        VerticalAnchor::Bottom => rectangle.bottom() - height,
    };
    SmithayPoint::from((x - shown.offset.x, y - shown.offset.y))
}

/// Edges of `rectangle` held fixed while a client's drawn size still differs from the target size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct WindowAnchor {
    pub(super) horizontal: HorizontalAnchor,
    pub(super) vertical: VerticalAnchor,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum HorizontalAnchor {
    #[default]
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum VerticalAnchor {
    #[default]
    Top,
    Bottom,
}

/// Updates `WindowAnchor` across rectangle changes: single-edge resizes anchor the stationary
/// opposite edge, unchanged axis lengths preserve `current` (so moves mid-resize don't flip
/// anchors), and two-edge changes reset to top-left.
pub(super) fn window_anchor(previous: Rect, next: Rect, current: WindowAnchor) -> WindowAnchor {
    let horizontal = if next.width == previous.width {
        current.horizontal
    } else if next.x == previous.x {
        HorizontalAnchor::Left
    } else if next.right() == previous.right() {
        HorizontalAnchor::Right
    } else {
        HorizontalAnchor::Left
    };
    let vertical = if next.height == previous.height {
        current.vertical
    } else if next.y == previous.y {
        VerticalAnchor::Top
    } else if next.bottom() == previous.bottom() {
        VerticalAnchor::Bottom
    } else {
        VerticalAnchor::Top
    };
    WindowAnchor {
        horizontal,
        vertical,
    }
}

pub(super) fn surface_has_content(surface: &WlSurface) -> bool {
    compositor::with_states(surface, |states| {
        states
            .data_map
            .get::<RendererSurfaceStateUserData>()
            .and_then(|data| data.lock().ok().and_then(|state| state.view()))
            .is_some()
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SurfaceMappingChange {
    Mapped,
    Unmapped,
}

/// Detects visible map/unmap edges on commit; ignores the initial bufferless xdg configure
/// handshake so it is not treated as an unmap.
pub(super) const fn surface_mapping_change(
    previously_mapped: bool,
    has_content: bool,
) -> Option<SurfaceMappingChange> {
    match (previously_mapped, has_content) {
        (false, true) => Some(SurfaceMappingChange::Mapped),
        (true, false) => Some(SurfaceMappingChange::Unmapped),
        _ => None,
    }
}

/// Client's currently committed window bounds (`offset` and `size`), using declared geometry
/// clamped to the surface tree or full bounds if undeclared; `size` is `None` before first commit
/// (placed at `rectangle` regardless of anchor).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ShownWindow {
    /// The offset from the surface's own origin to the origin of the window,
    /// which is negative on an axis whose window begins above or left of the
    /// surface that owns it.
    pub(super) offset: SmithayPoint<i32, Logical>,
    pub(super) size: Option<SmithaySize<i32, Logical>>,
}

pub(super) fn shown_window(surface: &WlSurface) -> ShownWindow {
    let declared = compositor::with_states(surface, |states| {
        states
            .cached_state
            .get::<SurfaceCachedState>()
            .current()
            .geometry
    });
    drawn_window(effective_window_geometry(
        declared,
        bbox_from_surface_tree(surface, (0, 0)),
    ))
}

/// xdg-shell keeps the raw declaration, but clamps it to the current
/// committed surface tree each time the window is measured.
pub(super) fn effective_window_geometry(
    declared: Option<SmithayRectangle<i32, Logical>>,
    bounds: SmithayRectangle<i32, Logical>,
) -> SmithayRectangle<i32, Logical> {
    declared
        .filter(|geometry| geometry.size.w > 0 && geometry.size.h > 0)
        .and_then(|geometry| geometry.intersection(bounds))
        .unwrap_or(bounds)
}

/// Converts committed surface-tree bounding box (main surface + subsurfaces) to `ShownWindow`;
/// measuring only the main surface would miss subsurface title bars/borders and misplace maximized
/// windows.
pub(super) fn drawn_window(bounds: SmithayRectangle<i32, Logical>) -> ShownWindow {
    if bounds.size.w <= 0 || bounds.size.h <= 0 {
        return ShownWindow::default();
    }
    ShownWindow {
        offset: bounds.loc,
        size: Some(bounds.size),
    }
}

/// Picks a window's single owning output (containing its center, else first overlap) so straddling
/// windows still get one render scale and popup constraint screen.
pub(super) fn output_for_window_index(window: Rect, outputs: &[Rect]) -> Option<usize> {
    let center = crate::model::Point {
        x: f64::from(window.x) + f64::from(window.width) / 2.0,
        y: f64::from(window.y) + f64::from(window.height) / 2.0,
    };
    outputs
        .iter()
        .position(|output| output.contains(center))
        .or_else(|| {
            outputs
                .iter()
                .position(|output| rectangles_intersect(window, *output))
        })
}

/// The output carrying a pointer-associated surface. Unlike a window, a drag
/// icon belongs to its cursor hotspot even when most of the icon overlaps the
/// neighbouring display.
pub(super) fn output_for_point_index(
    point: crate::model::Point,
    outputs: &[Rect],
) -> Option<usize> {
    outputs.iter().position(|output| output.contains(point))
}

/// A drag icon's surface-local origin in logical desktop coordinates. Wayland
/// places its top-left corner on the pointer hotspot; buffer attach offsets
/// made after that are part of the surface tree geometry Smithay resolves.
pub(super) fn dnd_icon_origin(point: crate::model::Point) -> SmithayPoint<i32, Logical> {
    SmithayPoint::from((point.x.round() as i32, point.y.round() as i32))
}

/// Computes cursor surface top-left in logical desktop coordinates; Smithay already converts the
/// hotspot from client to logical units.
pub(super) fn cursor_surface_origin(
    point: crate::model::Point,
    hotspot: SmithayPoint<i32, Logical>,
) -> SmithayPoint<i32, Logical> {
    SmithayPoint::from((
        (point.x.round() as i32).saturating_sub(hotspot.x),
        (point.y.round() as i32).saturating_sub(hotspot.y),
    ))
}

/// Picks the output draining a surface's frame callbacks; falls back to the first live output for
/// off-output windows so they still get clocked to redraw back into view.
pub(super) fn callback_output_index(window: Rect, outputs: &[Rect]) -> Option<usize> {
    output_for_window_index(window, outputs).or_else(|| (!outputs.is_empty()).then_some(0))
}

pub(super) fn popup_constraint_output(window: Rect, outputs: &[Rect]) -> Option<Rect> {
    output_for_window_index(window, outputs).map(|index| outputs[index])
}

/// Expresses `output` in the popup parent's effective window-geometry space; `ancestors`
/// (`get_popup_toplevel_coords`) offsets submenus by parent menu positions so xdg-positioner
/// doesn't overstate room and place submenus off-screen.
pub(super) fn popup_constraint_target(
    output: Rect,
    window: Rect,
    ancestors: SmithayPoint<i32, Logical>,
) -> SmithayRectangle<i32, Logical> {
    SmithayRectangle::new(
        SmithayPoint::from((
            output
                .x
                .saturating_sub(window.x)
                .saturating_sub(ancestors.x),
            output
                .y
                .saturating_sub(window.y)
                .saturating_sub(ancestors.y),
        )),
        (output.width, output.height).into(),
    )
}

pub(super) fn logical_rect(rectangle: SmithayRectangle<i32, Logical>) -> Rect {
    Rect {
        x: rectangle.loc.x,
        y: rectangle.loc.y,
        width: rectangle.size.w,
        height: rectangle.size.h,
    }
}

pub(super) fn rectangles_intersect(left: Rect, right: Rect) -> bool {
    left.x < right.right()
        && left.right() > right.x
        && left.y < right.bottom()
        && left.bottom() > right.y
}

/// Max rectangles in a pointer-constraint region (scanned under the shared pointer lock on every
/// motion); exceeding this rejects or releases the constraint outright rather than truncating,
/// which could expose excluded holes.
pub(super) const POINTER_REGION_RECTS: usize = 256;

/// Maps a client pointer-constraint region to clipped desktop coordinates; `client_scale` converts
/// X11 device pixels to logical units (1 for Wayland) so scaled X11 regions aren't doubled,
/// returning empty above `POINTER_REGION_RECTS`.
pub(super) fn pointer_constraint_region(
    region: Option<&RegionAttributes>,
    origin: SmithayPoint<i32, Logical>,
    bounds: Rect,
    client_scale: f64,
) -> PointerRegion {
    let Some(region) = region else {
        return PointerRegion::inside(bounds);
    };
    if region.rects.len() > POINTER_REGION_RECTS {
        return PointerRegion::default();
    }
    let measured = |value: i32| client_measure(value, client_scale);
    let placed = |rectangle: SmithayRectangle<i32, Logical>| Rect {
        x: origin.x.saturating_add(measured(rectangle.loc.x)),
        y: origin.y.saturating_add(measured(rectangle.loc.y)),
        width: measured(rectangle.size.w),
        height: measured(rectangle.size.h),
    };
    let mut included = Vec::new();
    let mut excluded = Vec::new();
    for (kind, rectangle) in region.rects.iter() {
        match kind {
            RectangleKind::Add => {
                if let Some(inside) = logical_intersection(placed(*rectangle), bounds) {
                    included.push(inside);
                }
            }
            // Keep subtract holes unclipped: holes only remove area, whereas dropping one that
            // extends past `bounds` could expose an area the client excluded.
            RectangleKind::Subtract => excluded.push(placed(*rectangle)),
        }
    }
    PointerRegion::new(included, excluded)
}

/// Converts a client unit length to desktop logical units, returning `value` unchanged for
/// non-finite/non-positive `client_scale` to avoid NaN pointer coordinates.
fn client_measure(value: i32, client_scale: f64) -> i32 {
    if !client_scale.is_finite() || client_scale <= 0.0 {
        return value;
    }
    let measured = f64::from(value) / client_scale;
    if !measured.is_finite() {
        return value;
    }
    measured.round() as i32
}

/// Converts a pointer-unlock cursor-position hint into desktop coordinates; dividing by
/// `client_scale` prevents X11 device-pixel hints from jumping off the window or display by the
/// scale factor.
pub(super) fn released_pointer_position(
    origin: SmithayPoint<i32, Logical>,
    hint: SmithayPoint<f64, Logical>,
    client_scale: f64,
) -> crate::model::Point {
    let measured = |value: f64| {
        if !client_scale.is_finite() || client_scale <= 0.0 {
            return value;
        }
        let measured = value / client_scale;
        if measured.is_finite() {
            measured
        } else {
            value
        }
    };
    crate::model::Point {
        x: f64::from(origin.x) + measured(hint.x),
        y: f64::from(origin.y) + measured(hint.y),
    }
}

/// Grants a new pointer constraint only if the pointer is already inside `region` (avoiding warping
/// against the hand); once granted, it remains valid as long as `region` has non-empty area.
pub(super) fn pointer_constraint_may_be_granted(
    already_granted: bool,
    region: &PointerRegion,
    pointer: crate::model::Point,
) -> bool {
    !region.is_empty() && (already_granted || region.contains(pointer))
}

pub(super) fn logical_intersection(left: Rect, right: Rect) -> Option<Rect> {
    let x = left.x.max(right.x);
    let y = left.y.max(right.y);
    let right_edge = left.right().min(right.right());
    let bottom = left.bottom().min(right.bottom());
    (right_edge > x && bottom > y).then_some(Rect {
        x,
        y,
        width: right_edge - x,
        height: bottom - y,
    })
}

/// Checks if `covers` occludes `rectangle` via a sweep bounded by the canonical window limit,
/// avoiding rectangle-splitting algorithms whose regions blow up exponentially on fragmented
/// stacks.
pub(super) fn rectangle_is_fully_covered(rectangle: Rect, covers: &[Rect]) -> bool {
    if rectangle.width <= 0 || rectangle.height <= 0 {
        return true;
    }
    let mut x_edges = vec![rectangle.x, rectangle.right()];
    let clipped = covers
        .iter()
        .filter_map(|cover| logical_intersection(rectangle, *cover))
        .inspect(|cover| {
            x_edges.push(cover.x);
            x_edges.push(cover.right());
        })
        .collect::<Vec<_>>();
    x_edges.sort_unstable();
    x_edges.dedup();
    x_edges.windows(2).all(|slab| {
        let left = slab[0];
        let right = slab[1];
        if left == right {
            return true;
        }
        let mut intervals = clipped
            .iter()
            .filter(|cover| cover.x <= left && cover.right() >= right)
            .map(|cover| (cover.y, cover.bottom()))
            .collect::<Vec<_>>();
        intervals.sort_unstable();
        let mut covered_to = rectangle.y;
        for (top, bottom) in intervals {
            if top > covered_to {
                return false;
            }
            covered_to = covered_to.max(bottom);
            if covered_to >= rectangle.bottom() {
                return true;
            }
        }
        false
    })
}
