use super::*;

/// Why a window's recovery primitive could not run. These are facts, never
/// evidence that the application is hung.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowRecoveryUnavailable {
    WindowGone,
    ConnectionChanged,
    Unsupported,
    ProbePending,
    InvalidToken,
    ProcessUnavailable,
    PermissionDenied,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum WindowProbeOutcome {
    /// A ping was sent, or the same original ping is still pending. This
    /// acknowledges admission, not responsiveness. Availability is rechecked
    /// at Force Quit; a process may have ended meanwhile.
    Sent {
        force_quit_available: bool,
    },
    Responded,
    Unavailable {
        reason: WindowRecoveryUnavailable,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case", deny_unknown_fields)]
pub enum WindowForceQuitOutcome {
    /// SIGKILL was delivered through the original socket peer's pidfd. This
    /// is not an assertion that all of its windows have already disappeared.
    Sent,
    Unavailable {
        reason: WindowRecoveryUnavailable,
    },
}

/// Maximum inlays reported at once; drawn above and hit-tested before shell art, so this DoS bound
/// stops a looping client from flooding desktop state and frame element lists.
pub const MAX_INLAYS: usize = 64;
/// Maximum logical pixels per side of a [`WindowFrame`]; far above any title bar or border while
/// preventing a generation from turning a window's whole rectangle into frame.
pub const MAX_WINDOW_FRAME: i32 = 128;

/// Maximum bytes per reported window title; travels with every desktop state, preventing untrusted
/// client strings (e.g. browser tab lists) from bloating per-pointer-motion serialization.
pub const MAX_WINDOW_TITLE_BYTES: usize = 256;

/// Maximum bytes for client-declared `app_id` / `WM_CLASS`; admits the Desktop Entry
/// Specification's 255-byte D-Bus identity while bounding state size.
pub const MAX_CLIENT_APP_ID_BYTES: usize = 255;
/// Maximum public parent handles one window may expose at once. Toolkits
/// ordinarily export one, but handles are revocable protocol objects and a
/// client can briefly overlap old and new exports.
pub const MAX_WINDOW_PARENT_HANDLES: usize = 8;
/// Maximum bytes in one standard external-parent identifier, including its
/// `wayland:` or `x11:` namespace.
pub const MAX_WINDOW_PARENT_HANDLE_BYTES: usize = 128;
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopWindow {
    pub id: u64,
    pub rectangle: Rect,
    pub mapped: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub application_id: Option<String>,
    /// Broker-authenticated launch/process scope; unlike `application_id`, this cannot repeat while
    /// the launch lives, so policy uses it to bind an external parent to a service request.
    #[serde(default, deserialize_with = "Option::deserialize")]
    pub application_instance: Option<DesktopApplicationInstance>,
    /// Broker-derived public parent handles (`wayland:<xdg-foreign handle>` or `x11:<hex XID>`);
    /// generations may only compare them, never create or edit them.
    #[serde(default)]
    pub external_parent_handles: Vec<String>,
    /// Opaque context from [`DesktopAction::LaunchApplication`] for this authenticated process tree
    /// (0 if uncorrelated); immutable, broker-assigned (never client-stated), and shared by all
    /// windows from that launch.
    #[serde(default)]
    pub launch_context: u64,
    /// Non-reused broker ID of the owning Wayland/X11 connection (0 if unattributed; read-only to
    /// generations). Distinct from `launch_context` because one launch can open multiple
    /// connections (e.g. forked helpers or Xwayland).
    #[serde(default)]
    pub client_connection: u64,
    /// Untrusted client-declared app_id/WM_CLASS (user content: never use for policy or log to
    /// journal/perf).
    pub client_app_id: String,
    /// Client-declared window menu entries in declaration order (via `seeddesk-window-menu-v1`);
    /// broker-owned so generations may show, ignore, or reorder them, never invent unoffered
    /// entries.
    pub menu_entries: Vec<WindowMenuEntry>,
    /// Client-set title (user content: never edit or log to journal/perf).
    pub title: String,
    /// Broker-owned decoration mode from `zxdg_decoration_manager_v1` (Wayland) or
    /// `_MOTIF_WM_HINTS` (X11); read-only to generations (a CSD client cannot be forced to stop),
    /// which respond via [`WindowPresentation::frame`].
    pub decoration: WindowDecoration,
    /// Read-only client-declared parent from `xdg_toplevel.set_parent`, `xdg-foreign-v2`, or
    /// `WM_TRANSIENT_FOR` (None if unset, self, or unmanaged); refreshed each state and grants no
    /// launch or input-control authority.
    #[serde(deserialize_with = "Option::deserialize")]
    pub parent: Option<u64>,
    /// Client-declared modal intent. It has an effect only with a live parent;
    /// it is neither input authority nor a request to block the desktop.
    /// The broker retains the Wayland hint; X11 modal expansion is separate.
    #[serde(default)]
    pub client_modal: bool,
    pub arrival: WindowArrival,
    /// Client-area size chosen before any desktop sizing (first xdg-shell commit after an unsized
    /// configure, or pre-map X11 size; excludes desktop frame). None if desktop-sized or undrawn;
    /// immutable once settled.
    #[serde(deserialize_with = "Option::deserialize")]
    pub client_size: Option<WindowSize>,
    /// Read-only min/max logical sizes from `WM_NORMAL_HINTS` (converted from X11 device pixels) or
    /// xdg_toplevel; unlike `client_size`, refreshed every state as clients may update them
    /// dynamically.
    #[serde(default)]
    pub size_limits: WindowSizeLimits,
    /// How the desktop presents this window. Everything above is what the
    /// broker knows about the client; this is what the generation decided.
    pub presentation: WindowPresentation,
}

/// How large a window is, in the desktop's own logical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowSize {
    pub width: i32,
    pub height: i32,
}

/// Max logical extent for client size limits or content sources; far above any display while
/// ensuring the sum of two extents never overflows `i32`.
pub const MAX_WINDOW_CONTENT_EXTENT: i32 = 16_384;

/// Client-declared min/max drawable size bounds; non-positive bounds or bounds exceeding
/// [`MAX_WINDOW_CONTENT_EXTENT`] are dropped as None by the broker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowSizeLimits {
    #[serde(default, deserialize_with = "Option::deserialize")]
    pub min: Option<WindowSize>,
    #[serde(default, deserialize_with = "Option::deserialize")]
    pub max: Option<WindowSize>,
}

impl WindowSizeLimits {
    #[must_use]
    pub fn bounded(min: Option<WindowSize>, max: Option<WindowSize>) -> Self {
        let usable = |size: Option<WindowSize>| size.filter(|size| window_content_size_fits(*size));
        Self {
            min: usable(min),
            max: usable(max),
        }
    }

    #[must_use]
    pub fn fixed(self) -> Option<WindowSize> {
        self.min.filter(|min| Some(*min) == self.max)
    }

    #[must_use]
    pub fn is_bounded(self) -> bool {
        self == Self::bounded(self.min, self.max)
    }
}

#[must_use]
pub fn window_content_size_fits(size: WindowSize) -> bool {
    (1..=MAX_WINDOW_CONTENT_EXTENT).contains(&size.width)
        && (1..=MAX_WINDOW_CONTENT_EXTENT).contains(&size.height)
}

/// Generation-declared viewport fit: uniformly scales and centers `source` into the client area
/// with opaque black letterboxing; pointer input is inversely mapped and presses on black bars
/// reach no program.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowContentFit {
    /// Logical size told to client (None leaves sizing to client and honors X11 resize requests).
    /// Fitted windows never report maximized/fullscreen to the client so X11 programs do not resize
    /// to cover the screen.
    #[serde(deserialize_with = "Option::deserialize")]
    pub client: Option<WindowSize>,
    /// The part of the window's surface that is its picture, in that
    /// surface's own logical coordinates from its top-left corner. Whatever
    /// the surface holds outside it is not shown.
    pub source: Rect,
    pub scaling: ContentScaling,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentScaling {
    Smooth,
    Pixelated,
}

impl WindowContentFit {
    #[must_use]
    pub fn is_bounded(self) -> bool {
        let source = self.source;
        self.client.is_none_or(window_content_size_fits)
            && source.x >= 0
            && source.y >= 0
            && window_content_size_fits(WindowSize {
                width: source.width,
                height: source.height,
            })
            && source.x <= MAX_WINDOW_CONTENT_EXTENT - source.width
            && source.y <= MAX_WINDOW_CONTENT_EXTENT - source.height
    }

    #[must_use]
    pub fn picture(self, viewport: Rect) -> Option<ContentPicture> {
        if !self.is_bounded() || viewport.width <= 0 || viewport.height <= 0 {
            return None;
        }
        let source_width = f64::from(self.source.width);
        let source_height = f64::from(self.source.height);
        let scale = (f64::from(viewport.width) / source_width)
            .min(f64::from(viewport.height) / source_height);
        let width = source_width * scale;
        let height = source_height * scale;
        let picture = ContentPicture {
            source: self.source,
            viewport,
            x: f64::from(viewport.x) + (f64::from(viewport.width) - width) / 2.0,
            y: f64::from(viewport.y) + (f64::from(viewport.height) - height) / 2.0,
            width,
            height,
            scale,
        };
        (scale.is_finite() && scale > 0.0).then_some(picture)
    }
}

/// Resolved [`WindowContentFit`] geometry; drawing, hit testing, pointer delivery, and window
/// capture all read this single value so what is shown and what a press reaches cannot diverge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContentPicture {
    /// The part of the surface shown, in the surface's logical coordinates.
    pub source: Rect,
    /// The window's client area, which the picture and its black bars fill.
    pub viewport: Rect,
    /// The picture, in logical desktop coordinates.
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// Desktop logical pixels per surface logical pixel.
    pub scale: f64,
}

impl ContentPicture {
    #[must_use]
    pub fn contains(&self, point: Point) -> bool {
        point.x >= self.x
            && point.y >= self.y
            && point.x < self.x + self.width
            && point.y < self.y + self.height
    }

    #[must_use]
    pub fn to_surface(&self, point: Point) -> Point {
        Point {
            x: f64::from(self.source.x) + (point.x - self.x) / self.scale,
            y: f64::from(self.source.y) + (point.y - self.y) / self.scale,
        }
    }

    #[must_use]
    pub fn to_desktop(&self, point: Point) -> Point {
        Point {
            x: self.x + (point.x - f64::from(self.source.x)) * self.scale,
            y: self.y + (point.y - f64::from(self.source.y)) * self.scale,
        }
    }

    /// Where the surface's own top-left corner is shown, which may be off the
    /// picture when the source does not start at it.
    #[must_use]
    pub fn surface_origin(&self) -> Point {
        self.to_desktop(Point { x: 0.0, y: 0.0 })
    }

    /// The whole desktop pixels the picture covers completely, which is the
    /// area a pointer held to the picture may stand in.
    #[must_use]
    pub fn inner_rectangle(&self) -> Rect {
        let left = self.x.ceil();
        let top = self.y.ceil();
        let right = (self.x + self.width).floor();
        let bottom = (self.y + self.height).floor();
        Rect {
            x: left as i32,
            y: top as i32,
            width: ((right - left) as i32).max(1),
            height: ((bottom - top) as i32).max(1),
        }
    }
}

/// Broker-owned record of how a window was initially placed; immutable for the window's lifetime
/// regardless of subsequent moves, resizes, or state changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowArrival {
    /// First window of a placed [`DesktopAction::LaunchApplication`]; arrives at the named
    /// rectangle (using the program's requested size if the launch omitted size).
    Launched,
    /// Program-opened window (dialog, secondary window, palette); its initial rectangle is only a
    /// broker placeholder that the generation is expected to place.
    Opened,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowDecoration {
    /// The client draws them itself, inside the surface it hands over. This is
    /// what every toolkit does when nothing tells it otherwise, and what the
    /// broker reports for a client that never asked for anything else.
    Client,
    /// The client draws none, and expects whatever manages its window to. A
    /// window reported this way and left alone wears no title bar at all.
    Server,
}

/// Client-contributed window menu entry; `tag` is opaque to the broker/generation and must be
/// returned untouched in [`WindowRequest::ActivateMenuEntry`](WindowRequest::ActivateMenuEntry).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowMenuEntry {
    pub tag: u32,
    pub label: String,
}

#[must_use]
pub fn bounded_window_title(title: &str) -> String {
    bounded_client_text(title, MAX_WINDOW_TITLE_BYTES)
}

/// Truncates `client_app_id` without sanitization; untrusted client strings are not validated for
/// safe disk/desktop-entry lookups, which remains the generation's responsibility.
#[must_use]
pub fn bounded_client_app_id(app_id: &str) -> String {
    bounded_client_text(app_id, MAX_CLIENT_APP_ID_BYTES)
}

fn bounded_client_text(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut cut = limit;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text[..cut].to_owned()
}

/// Pointer routing for a presented window: `Application` delivers to the program, while `Desktop`
/// (e.g. for PiP insets) keeps motion, buttons, scrolls, and direct input in the shell without
/// falling through to windows behind it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowPointerInput {
    #[default]
    Application,
    Desktop,
}

/// Generation-owned window presentation decisions applied by the broker; distinct from broker-owned
/// `DesktopWindow::mapped` (buffer committed), which a migration may not contradict.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowPresentation {
    /// Keeps reported focus/activation when input leaves without granting actual input; only an
    /// already-focused window may start retention, and returning to its connection, hiding it, or
    /// an exclusive desktop ends it.
    #[serde(default)]
    pub retain_focus: bool,
    /// When false, keeps the client, buffers, rectangle, and stacking order intact, but skips
    /// drawing and hit-testing so the window cannot hold pointer or keyboard focus.
    pub shown: bool,
    /// Whether the client should consider itself minimized. A window on
    /// another desktop can be hidden without being minimized, and a minimized
    /// window can still be drawn during a transition or a preview.
    #[serde(default)]
    pub minimized: bool,
    /// Sent as the xdg-shell maximized state (so CSD clients drop floating shadows and show
    /// restore); never inferred from geometry by the broker.
    pub maximized: bool,
    /// Sent as xdg-shell fullscreen state and `_NET_WM_STATE_FULLSCREEN` (X11); purely a
    /// declaration—the broker neither infers it from screen coverage nor moves/resizes the window
    /// to fill an output.
    pub fullscreen: bool,
    /// Margins inset from the window's outer rectangle for generation-composed chrome; layout,
    /// resize, and hit-testing still use the outer rectangle, and the broker draws nothing in this
    /// margin.
    pub frame: WindowFrame,
    #[serde(default)]
    pub content_fit: Option<WindowContentFit>,
    #[serde(default)]
    pub pointer_input: WindowPointerInput,
}

impl Default for WindowPresentation {
    fn default() -> Self {
        Self {
            retain_focus: false,
            shown: true,
            minimized: false,
            maximized: false,
            fullscreen: false,
            frame: WindowFrame::NONE,
            content_fit: None,
            pointer_input: WindowPointerInput::Application,
        }
    }
}

/// How much of a window's rectangle the desktop keeps for itself, per side, in
/// logical pixels. Each side is at most [`MAX_WINDOW_FRAME`], and what is left
/// of the window must still be a window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowFrame {
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub left: i32,
}

impl WindowFrame {
    pub const NONE: Self = Self {
        top: 0,
        right: 0,
        bottom: 0,
        left: 0,
    };

    #[must_use]
    pub const fn top(height: i32) -> Self {
        Self {
            top: height,
            ..Self::NONE
        }
    }

    #[must_use]
    pub const fn is_none(self) -> bool {
        self.top == 0 && self.right == 0 && self.bottom == 0 && self.left == 0
    }

    /// What is left of `rectangle` for the client. The result is meaningless
    /// for a frame larger than the window it is taken out of, which is exactly
    /// what [`validate_migration`] refuses.
    #[must_use]
    pub const fn inset(self, rectangle: Rect) -> Rect {
        Rect {
            x: rectangle.x + self.left,
            y: rectangle.y + self.top,
            width: rectangle.width - self.left - self.right,
            height: rectangle.height - self.top - self.bottom,
        }
    }

    /// Expands a client rectangle by this frame (inverse of [`Self::inset`]) so laying chrome
    /// around a program-requested size returns the original client area after insetting.
    #[must_use]
    pub const fn outset(self, rectangle: Rect) -> Rect {
        Rect {
            x: rectangle.x.saturating_sub(self.left),
            y: rectangle.y.saturating_sub(self.top),
            width: rectangle
                .width
                .saturating_add(self.left)
                .saturating_add(self.right),
            height: rectangle
                .height
                .saturating_add(self.top)
                .saturating_add(self.bottom),
        }
    }

    pub(super) const fn sides(self) -> [i32; 4] {
        [self.top, self.right, self.bottom, self.left]
    }
}

/// Client surface embedded in shell furniture (e.g. tray icon); drawn above and hit-tested before
/// the generation's scene. All fields except generation-owned `placement` are broker facts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopInlay {
    pub id: u64,
    /// Bounded client-declared role identifier carried opaquely by the broker; immutable for the
    /// inlay's lifetime so a surface cannot change role underneath the shell that placed it.
    pub role: String,
    /// Whether the client has drawn into the inlay; placement precedes drawing (to supply size), so
    /// unplaced and unmapped are distinct states and only mapped inlays render.
    pub mapped: bool,
    /// Logical desktop rect where the shell shows this inlay (`None` if hidden/occluded/no room);
    /// the client is told this size and clipped to it so it cannot paint over shell UI.
    #[serde(deserialize_with = "Option::deserialize")]
    pub placement: Option<Rect>,
}
/// Validates generation updates to inlays: only `placement` may change, and order is checked
/// strictly (not as a set) because inlays have no stacking order and reordering would misbind
/// clients.
pub(super) fn validate_inlay_migration(before: &DesktopState, after: &DesktopState) -> Result<()> {
    if before.inlays.len() != after.inlays.len() {
        bail!(
            "desktop migration returned {} shell inlays against the {} it was given; a \
             generation may not invent or drop a client's offered surface",
            after.inlays.len(),
            before.inlays.len()
        );
    }
    for (prior, current) in before.inlays.iter().zip(&after.inlays) {
        if prior.id != current.id {
            bail!(
                "desktop migration returned shell inlay {} where inlay {} stood",
                current.id,
                prior.id
            );
        }
        if prior.role != current.role || prior.mapped != current.mapped {
            bail!(
                "desktop migration changed broker-owned facts of shell inlay {}: role {:?} and \
                 mapped {} became {:?} and {}",
                prior.id,
                prior.role,
                prior.mapped,
                current.role,
                current.mapped
            );
        }
        let Some(placement) = current.placement else {
            continue;
        };
        // An inlay is drawn above the shell's own art, so a box that reaches
        // off its display, or that no display holds at all, would put a
        // client's pixels somewhere no shell decided to make room.
        let fits = placement.width > 0
            && placement.height > 0
            && placement
                .x
                .checked_add(placement.width)
                .zip(placement.y.checked_add(placement.height))
                .is_some_and(|(right, bottom)| {
                    after.outputs.iter().any(|output| {
                        placement.x >= output.x
                            && placement.y >= output.y
                            && right <= output.right()
                            && bottom <= output.bottom()
                    })
                });
        if !fits {
            bail!(
                "desktop migration placed shell inlay {} at {placement:?}, which is not a \
                 positive box inside one of {:?}",
                current.id,
                after.outputs
            );
        }
    }
    Ok(())
}
/// Checks whether a window intersects an output (windows may span seams or overhang edges, but
/// wholly offscreen windows are rejected so none become unreachable); uses `i64` after `i32` edge
/// validation.
pub(super) fn rectangle_reaches(rectangle: Rect, output: Rect) -> bool {
    let left = i64::from(rectangle.x);
    let top = i64::from(rectangle.y);
    rectangle.width > 0
        && rectangle.height > 0
        && left < i64::from(output.right())
        && left + i64::from(rectangle.width) > i64::from(output.x)
        && top < i64::from(output.bottom())
        && top + i64::from(rectangle.height) > i64::from(output.y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::{display::display, state::state};

    const fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    const fn size(width: i32, height: i32) -> WindowSize {
        WindowSize { width, height }
    }

    const fn pt(x: f64, y: f64) -> Point {
        Point { x, y }
    }

    #[track_caller]
    fn reject(before: &DesktopState, mutate: impl FnOnce(&mut DesktopState)) {
        let mut after = before.clone();
        mutate(&mut after);
        assert!(validate_migration(before, &after).is_err());
    }

    #[track_caller]
    fn roundtrip_tagged<T>(value: &T, outer: &str, inner: &str)
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
    {
        let encoded = serde_json::to_string(value).unwrap();
        assert!(encoded.contains(outer));
        assert!(encoded.contains(inner));
        assert_eq!(serde_json::from_str::<T>(&encoded).unwrap(), *value);
    }

    #[test]
    fn canonical_window_wire_is_pinned_to_its_compatibility_identity() {
        // Pinned wire fixture (Rust round-trips miss defaulted fields); replace on intentional
        // schema bumps, never add a second file.
        let expected: serde_json::Value =
            serde_json::from_str(include_str!("tests/window-wire.json")).unwrap();
        assert_eq!(
            serde_json::json!({
                "api_version": DESKTOP_API_VERSION,
                "state_schema": DESKTOP_STATE_SCHEMA,
                "window": state().windows[0],
            }),
            expected,
            "canonical window wire changed: review and advance its compatibility identity"
        );
    }

    #[test]
    fn defaulting_old_window_input_does_not_make_the_response_backward_compatible() {
        // The window decoder before connection identity was added. Other
        // nested types did not change in that addition.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        #[allow(dead_code)]
        struct WindowBeforeConnectionIdentity {
            id: u64,
            rectangle: Rect,
            mapped: bool,
            application_id: Option<String>,
            application_instance: Option<DesktopApplicationInstance>,
            external_parent_handles: Vec<String>,
            launch_context: u64,
            client_app_id: String,
            menu_entries: Vec<WindowMenuEntry>,
            title: String,
            decoration: WindowDecoration,
            parent: Option<u64>,
            arrival: WindowArrival,
            client_size: Option<WindowSize>,
            presentation: WindowPresentation,
        }
        // This fixture is an old peer's wire on purpose; never update it.
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("tests/window-api48-schema33.json")).unwrap();
        let mut old_input = fixture["window"].clone();
        old_input
            .as_object_mut()
            .unwrap()
            .remove("client_connection");
        serde_json::from_value::<WindowBeforeConnectionIdentity>(old_input.clone()).unwrap();
        let current: DesktopWindow = serde_json::from_value(old_input).unwrap();
        assert_eq!(current.client_connection, 0);
        let response = serde_json::to_value(current).unwrap();
        let error = serde_json::from_value::<WindowBeforeConnectionIdentity>(response)
            .err()
            .expect("the old strict decoder must reject the new response field");
        assert!(error
            .to_string()
            .contains("unknown field `client_connection`"));

        let mut malformed = fixture["window"].clone();
        malformed["unrecognized_connection"] = serde_json::json!(1);
        assert!(serde_json::from_value::<DesktopWindow>(malformed).is_err());
    }

    #[test]
    fn migration_inlay_ownership_and_placement_bounds() {
        let before = DesktopState {
            inlays: vec![
                DesktopInlay {
                    id: 1,
                    role: "tray_icon".to_owned(),
                    mapped: true,
                    placement: None,
                },
                DesktopInlay {
                    id: 2,
                    role: "applet".to_owned(),
                    mapped: false,
                    placement: None,
                },
            ],
            captures: Vec::new(),
            service_sockets: Vec::new(),
            ..state()
        };
        validate_migration(&before, &before).unwrap();
        let mut after = before.clone();
        after.inlays[0].placement = Some(rect(1700, 1040, 20, 20));
        validate_migration(&before, &after).unwrap();

        let invalid_edits: [fn(&mut DesktopState); 5] = [
            |s| {
                s.inlays.push(DesktopInlay {
                    id: 3,
                    role: "tray_icon".to_owned(),
                    mapped: true,
                    placement: None,
                });
            },
            |s| {
                s.inlays.remove(0);
            },
            |s| s.inlays.swap(0, 1),
            |s| s.inlays[1].role = "tray_icon".to_owned(),
            |s| s.inlays[1].mapped = true,
        ];
        for mutate in invalid_edits {
            reject(&before, mutate);
        }
        for placement in [
            rect(1910, 1040, 20, 20),
            rect(-4, 1040, 20, 20),
            rect(100, 100, 0, 20),
            rect(i32::MAX - 4, 100, 20, 20),
        ] {
            reject(&before, |s| s.inlays[0].placement = Some(placement));
        }
    }

    #[test]
    fn migration_preserves_broker_owned_window_facts_and_redacts_identity() {
        type RejectCase = (&'static str, fn(&mut DesktopState), fn(&mut DesktopState));
        const PLAIN_CASES: &[RejectCase] = &[
            ("drop window", |_| {}, |s| s.windows.clear()),
            (
                "arrival",
                |s| assert_ne!(s.windows[0].arrival, WindowArrival::Opened),
                |s| s.windows[0].arrival = WindowArrival::Opened,
            ),
            (
                "invent client_size",
                |s| assert_eq!(s.windows[0].client_size, None),
                |s| s.windows[0].client_size = Some(size(400, 300)),
            ),
            (
                "rewrite client_size",
                |s| s.windows[0].client_size = Some(size(400, 300)),
                |s| s.windows[0].client_size = Some(size(900, 600)),
            ),
            (
                "client_connection",
                |_| {},
                |s| s.windows[0].client_connection = 4,
            ),
            (
                "decoration",
                |_| {},
                |s| s.windows[0].decoration = WindowDecoration::Server,
            ),
            (
                "focus withheld",
                |s| assert_eq!(s.focused_window, Some(s.windows[0].id)),
                |s| s.windows[0].presentation.shown = false,
            ),
            (
                "application_id",
                |_| {},
                |s| s.windows[0].application_id = Some("different-application".to_owned()),
            ),
            (
                "launch_context",
                |s| s.windows[0].launch_context = 7,
                |s| s.windows[0].launch_context = 8,
            ),
        ];
        for &(name, setup, mutate) in PLAIN_CASES {
            let mut before = state();
            setup(&mut before);
            let mut after = before.clone();
            mutate(&mut after);
            validate_migration(&before, &after).expect_err(name);
        }

        for mapped in [false, true] {
            let mut before = state();
            before.focused_window = None;
            before.windows[0].mapped = mapped;
            validate_migration(&before, &before).unwrap();
            let mut after = before.clone();
            after.windows[0].mapped = !mapped;
            assert!(validate_migration(&before, &after)
                .unwrap_err()
                .to_string()
                .contains("broker-owned mapping fact"));
        }

        type RedactCase = (fn(&mut DesktopState), &'static [&'static str]);
        const REDACT_CASES: &[RedactCase] = &[
            (
                |s| s.windows[0].title = "Something The Client Never Said".to_owned(),
                &["Test Window", "Something The Client Never Said"],
            ),
            (
                |s| s.windows[0].client_app_id = "org.example.SomethingElse".to_owned(),
                &["TestProgram", "SomethingElse"],
            ),
        ];
        for &(mutate, forbidden) in REDACT_CASES {
            let before = state();
            let mut after = before.clone();
            mutate(&mut after);
            let message = format!("{:#}", validate_migration(&before, &after).unwrap_err());
            for secret in forbidden {
                assert!(!message.contains(secret), "leaked {secret}: {message}");
            }
        }

        let mut with_menu = state();
        with_menu.windows[0].menu_entries = vec![WindowMenuEntry {
            tag: 3,
            label: "New chat".to_owned(),
        }];
        validate_migration(&with_menu, &with_menu).unwrap();
        for invented in [
            Vec::new(),
            vec![WindowMenuEntry {
                tag: 3,
                label: "Delete everything".to_owned(),
            }],
            vec![WindowMenuEntry {
                tag: 4,
                label: "New chat".to_owned(),
            }],
        ] {
            reject(&with_menu, |s| s.windows[0].menu_entries = invented);
        }

        let mut with_parent = state();
        with_parent.windows.push(DesktopWindow {
            id: 10,
            parent: Some(9),
            ..with_parent.windows[0].clone()
        });
        validate_migration(&with_parent, &with_parent).unwrap();
        reject(&with_parent, |s| s.windows[1].parent = None);
        reject(&with_parent, |s| s.windows[0].parent = Some(10));

        let mut asked = state();
        asked.windows[0].client_size = Some(size(400, 300));
        let mut placed = asked.clone();
        placed.windows[0].rectangle = rect(120, 140, 400, 332);
        validate_migration(&asked, &placed).unwrap();
    }

    #[test]
    fn migration_window_geometry_placement_and_frame_bounds() {
        let before = state();
        for rectangle in [
            rect(1, 0, i32::MAX, 100),
            rect(0, 1, 100, i32::MAX),
            rect(0, 0, 0, 100),
            rect(0, 0, 100, -1),
        ] {
            for outputs in [true, false] {
                let mut prior = before.clone();
                if !outputs {
                    prior.outputs.clear();
                    prior.displays.clear();
                }
                let mut after = prior.clone();
                after.windows[0].rectangle = rectangle;
                let error = validate_migration(&prior, &after).unwrap_err();
                assert!(error.to_string().contains("invalid rectangle"), "{error:#}");
            }
        }
        let mut max_rect = before.clone();
        max_rect.windows[0].rectangle = rect(0, 0, i32::MAX, i32::MAX);
        validate_migration(&before, &max_rect).unwrap();

        let mut dual = before.clone();
        dual.outputs.push(rect(1_920, 0, 1_920, 1_080));
        dual.displays.push(display("card0-DP-2", false));
        for (rectangle, allowed) in [
            (rect(1_600, 20, 900, 600), true),
            (rect(-880, 20, 900, 600), true),
            (rect(100, 900, 900, 600), true),
            (rect(-100, -100, 4_000, 2_000), true),
            (rect(3_840, 20, 900, 600), false),
            (rect(-900, 20, 900, 600), false),
            (rect(100, 1_080, 900, 600), false),
        ] {
            let mut after = dual.clone();
            after.windows[0].rectangle = rectangle;
            assert_eq!(
                validate_migration(&dual, &after).is_ok(),
                allowed,
                "{rectangle:?}"
            );
        }

        assert!(WindowFrame::NONE.is_none());
        assert_eq!(
            WindowFrame::NONE.inset(rect(4, 8, 300, 200)),
            rect(4, 8, 300, 200)
        );
        assert!(!WindowFrame::top(1).is_none());
        let mut framed = before.clone();
        framed.windows[0].presentation.frame = WindowFrame::top(32);
        validate_migration(&before, &framed).unwrap();
        let client = framed.windows[0]
            .presentation
            .frame
            .inset(framed.windows[0].rectangle);
        assert_eq!(
            (client.x, client.y, client.width, client.height),
            (10, 52, 900, 568)
        );

        for (rectangle, frame, must_contain) in [
            (
                before.windows[0].rectangle,
                WindowFrame {
                    left: i32::MIN,
                    ..WindowFrame::NONE
                },
                "every side",
            ),
            (
                before.windows[0].rectangle,
                WindowFrame {
                    top: i32::MAX,
                    bottom: i32::MAX,
                    ..WindowFrame::NONE
                },
                "every side",
            ),
            (
                rect(i32::MAX - 10, 0, 10, 100),
                WindowFrame {
                    left: 20,
                    ..WindowFrame::NONE
                },
                "every side",
            ),
            (
                rect(10, 20, 200, 150),
                WindowFrame::top(MAX_WINDOW_FRAME + 1),
                "",
            ),
            (rect(10, 20, 200, 150), WindowFrame::top(-1), ""),
            (
                rect(10, 20, 200, 150),
                WindowFrame {
                    top: 100,
                    bottom: 100,
                    ..WindowFrame::NONE
                },
                "",
            ),
            (
                rect(10, 20, 200, 150),
                WindowFrame {
                    left: 128,
                    right: 128,
                    ..WindowFrame::NONE
                },
                "",
            ),
        ] {
            let mut after = before.clone();
            after.windows[0].rectangle = rectangle;
            after.windows[0].presentation.frame = frame;
            let err = validate_migration(&before, &after).unwrap_err();
            assert!(err.to_string().contains(must_contain), "{err:#}");
        }
    }

    #[test]
    fn migration_window_presentation_restacking_and_focus_retention() {
        let mut before = state();
        before.windows[0].client_connection = 1;
        before.windows.push(DesktopWindow {
            id: 10,
            rectangle: rect(40, 60, 300, 200),
            application_id: Some("second-application".to_owned()),
            client_app_id: "com.example.SecondProgram".to_owned(),
            client_connection: 2,
            title: "Second Window".to_owned(),
            ..before.windows[0].clone()
        });
        let mut restacked = before.clone();
        restacked.windows.reverse();
        validate_migration(&before, &restacked).unwrap();

        let mut retained = before.clone();
        retained.windows[0].presentation.retain_focus = true;
        validate_migration(&before, &retained).unwrap();
        retained.focused_window = Some(10);
        validate_migration(&before, &retained).unwrap();

        for mutate in [
            |s: &mut DesktopState| s.windows[1].presentation.retain_focus = true,
            |s: &mut DesktopState| s.windows[0].presentation.shown = false,
            |s: &mut DesktopState| {
                s.appearance.scene_plane = ScenePlane::Exclusive;
                s.focused_window = None;
            },
        ] {
            let mut invalid = retained.clone();
            mutate(&mut invalid);
            assert!(validate_migration(&before, &invalid).is_err());
        }
        before.windows[1].client_connection = 1;
        retained.windows[1].client_connection = 1;
        assert!(validate_migration(&before, &retained).is_err());
        before.windows[0].client_connection = 0;
        reject(&before, |s| s.windows[0].presentation.retain_focus = true);

        let base = state();
        let mut withheld = base.clone();
        withheld.windows[0].presentation = WindowPresentation {
            shown: false,
            maximized: true,
            ..WindowPresentation::default()
        };
        withheld.focused_window = None;
        validate_migration(&base, &withheld).unwrap();
        assert!(base.windows[0].mapped && withheld.windows[0].mapped);

        let mut fullscreen = base.clone();
        fullscreen.windows[0].presentation = WindowPresentation {
            fullscreen: true,
            ..WindowPresentation::default()
        };
        fullscreen.windows[0].rectangle = base.outputs[0];
        validate_migration(&base, &fullscreen).unwrap();

        assert_eq!(
            base.windows[0].presentation.pointer_input,
            WindowPointerInput::Application
        );
        let mut desktop_ptr = base.clone();
        desktop_ptr.windows[0].presentation.pointer_input = WindowPointerInput::Desktop;
        validate_migration(&base, &desktop_ptr).unwrap();
        let encoded = serde_json::to_value(desktop_ptr.windows[0].presentation).unwrap();
        assert_eq!(encoded["pointer_input"], serde_json::json!("desktop"));
        assert_eq!(
            serde_json::from_value::<WindowPresentation>(encoded)
                .unwrap()
                .pointer_input,
            WindowPointerInput::Desktop
        );
    }

    #[test]
    fn window_requests_and_state_requests_round_trip_with_explicit_tags() {
        for (request, tag) in [
            (WindowStateRequest::Minimize, "minimize"),
            (WindowStateRequest::Maximize, "maximize"),
            (WindowStateRequest::Unmaximize, "unmaximize"),
            (WindowStateRequest::Fullscreen, "fullscreen"),
            (WindowStateRequest::Unfullscreen, "unfullscreen"),
        ] {
            roundtrip_tagged(
                &BrokerRequest::Event {
                    state: state(),
                    event: DesktopEvent::WindowStateRequested { window: 9, request },
                },
                "\"event\":\"window_state_requested\"",
                &format!("\"request\":\"{tag}\""),
            );
        }
        for (request, tag) in [
            (WindowRequest::Close, "close"),
            (WindowRequest::Probe { token: 13 }, "probe"),
            (
                WindowRequest::ForceQuit {
                    client_connection: 40,
                },
                "force_quit",
            ),
            (
                WindowRequest::ActivateMenuEntry { tag: 7 },
                "activate_menu_entry",
            ),
        ] {
            roundtrip_tagged(
                &DesktopAction::RequestWindow { window: 9, request },
                "\"action\":\"request_window\"",
                &format!("\"request\":\"{tag}\""),
            );
        }
    }

    #[test]
    fn window_title_and_client_app_id_bounds_preserve_utf8_boundaries() {
        let mut over_id = state();
        over_id.windows[0].client_app_id = "a".repeat(MAX_CLIENT_APP_ID_BYTES + 1);
        let mut ok_id = state();
        ok_id.windows[0].client_app_id = "a".repeat(MAX_CLIENT_APP_ID_BYTES);
        assert!(validate_migration(&over_id, &over_id).is_err());
        assert!(validate_migration(&ok_id, &ok_id).is_ok());

        let mut over_title = state();
        over_title.windows[0].title = "t".repeat(MAX_WINDOW_TITLE_BYTES + 1);
        let mut ok_title = state();
        ok_title.windows[0].title = "t".repeat(MAX_WINDOW_TITLE_BYTES);
        assert!(validate_migration(&over_title, &over_title).is_err());
        assert!(validate_migration(&ok_title, &ok_title).is_ok());

        assert_eq!(bounded_client_app_id("chromium"), "chromium");
        let long_id = "ä".repeat(MAX_CLIENT_APP_ID_BYTES);
        let cut_id = bounded_client_app_id(&long_id);
        assert!(cut_id.len() <= MAX_CLIENT_APP_ID_BYTES);
        assert_eq!(cut_id.chars().count(), MAX_CLIENT_APP_ID_BYTES / 2);
        assert!(long_id.starts_with(&cut_id));

        assert_eq!(bounded_window_title("Terminal"), "Terminal");
        let long_title = "ä".repeat(MAX_WINDOW_TITLE_BYTES);
        for (input, limit) in [
            (long_title.as_str(), MAX_WINDOW_TITLE_BYTES),
            (&format!("x{long_title}"), MAX_WINDOW_TITLE_BYTES),
        ] {
            let cut = bounded_window_title(input);
            assert!(cut.len() <= limit);
            assert_eq!(cut.chars().count(), limit / 2);
            assert!(input.starts_with(&cut));
        }
    }

    #[test]
    fn window_content_fit_picture_mapping_size_limits_and_wire_defaults() {
        let fit = |width: i32, height: i32| WindowContentFit {
            client: None,
            source: rect(0, 0, width, height),
            scaling: ContentScaling::Smooth,
        };

        let ultrawide = rect(0, 0, 3440, 1440);
        let picture = fit(1280, 720).picture(ultrawide).unwrap();
        assert_eq!(
            (
                picture.scale,
                picture.x,
                picture.y,
                picture.width,
                picture.height
            ),
            (2.0, 440.0, 0.0, 2560.0, 1440.0)
        );
        assert_eq!(picture.viewport, ultrawide);
        let filled = fit(1280, 720).picture(rect(3440, 0, 3840, 2160)).unwrap();
        assert_eq!(
            (
                filled.scale,
                filled.x,
                filled.y,
                filled.width,
                filled.height
            ),
            (3.0, 3440.0, 0.0, 3840.0, 2160.0)
        );
        let tall = fit(1280, 720).picture(rect(0, 0, 1280, 1000)).unwrap();
        assert_eq!((tall.x, tall.y, tall.height), (0.0, 140.0, 720.0));

        let mapped = WindowContentFit {
            client: Some(size(643, 376)),
            source: rect(16, 8, 640, 360),
            scaling: ContentScaling::Pixelated,
        }
        .picture(rect(100, 50, 1720, 720))
        .unwrap();
        assert_eq!(mapped.scale, 2.0);
        let top_left = pt(mapped.x, mapped.y);
        let middle = pt(
            mapped.x + mapped.width / 2.0,
            mapped.y + mapped.height / 2.0,
        );
        assert_eq!(mapped.to_surface(top_left), pt(16.0, 8.0));
        assert_eq!(mapped.to_surface(middle), pt(336.0, 188.0));
        assert_eq!(mapped.to_desktop(mapped.to_surface(middle)), middle);
        assert!(mapped.contains(top_left));
        assert!(!mapped.contains(pt(mapped.x - 1.0, middle.y)));
        assert!(!mapped.contains(pt(mapped.x + mapped.width, middle.y)));
        assert_eq!(
            mapped.surface_origin(),
            pt(mapped.x - 32.0, mapped.y - 16.0)
        );
        let inner = mapped.inner_rectangle();
        assert_eq!((inner.width, inner.height), (1280, 720));

        let fixed = size(640, 360);
        assert_eq!(
            WindowSizeLimits::bounded(Some(fixed), Some(fixed)).fixed(),
            Some(fixed)
        );
        assert_eq!(WindowSizeLimits::bounded(Some(fixed), None).fixed(), None);
        assert_eq!(
            WindowSizeLimits::bounded(Some(fixed), Some(size(641, 360))).fixed(),
            None
        );
        let absurd = size(0, MAX_WINDOW_CONTENT_EXTENT + 1);
        assert_eq!(
            WindowSizeLimits::bounded(Some(absurd), Some(absurd)),
            WindowSizeLimits::default()
        );

        let mut before = state();
        before.windows[0].size_limits = WindowSizeLimits::bounded(Some(fixed), Some(fixed));
        for accepted in [
            fit(640, 360),
            WindowContentFit {
                client: Some(fixed),
                ..fit(640, 360)
            },
        ] {
            let mut after = before.clone();
            after.windows[0].presentation.content_fit = Some(accepted);
            validate_migration(&before, &after).unwrap();
        }
        for refused in [
            fit(0, 360),
            fit(640, -1),
            fit(MAX_WINDOW_CONTENT_EXTENT + 1, 360),
            WindowContentFit {
                source: rect(-1, 0, 640, 360),
                ..fit(640, 360)
            },
            WindowContentFit {
                source: rect(i32::MAX - 10, 0, 640, 360),
                ..fit(640, 360)
            },
            WindowContentFit {
                client: Some(size(0, 360)),
                ..fit(640, 360)
            },
        ] {
            reject(&before, |s| {
                s.windows[0].presentation.content_fit = Some(refused)
            });
        }
        reject(&before, |s| {
            s.windows[0].size_limits = WindowSizeLimits::default()
        });

        let mut encoded = serde_json::to_value(&state().windows[0]).unwrap();
        let object = encoded.as_object_mut().unwrap();
        object.remove("size_limits");
        object["presentation"]
            .as_object_mut()
            .unwrap()
            .remove("content_fit");
        let window: DesktopWindow = serde_json::from_value(encoded).unwrap();
        assert_eq!(window.size_limits, WindowSizeLimits::default());
        assert_eq!(window.presentation.content_fit, None);
    }
}
