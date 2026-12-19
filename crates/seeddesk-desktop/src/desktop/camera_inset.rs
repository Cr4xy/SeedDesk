//! Camera app windows act as always-on-top, all-desktops portrait insets with no keyboard focus,
//! titlebar, bar button, or window-walk entry, using desktop-owned pointer input (drag snaps to
//! corner; secondary opens menu) and 3 anchor-proportional size presets with persisted corner/size.
//! Recording-opened insets close when recording stops, whereas standalone user insets borrowed by a
//! recording return to their screen corner.
use super::*;
use seeddesk_core::desktop_protocol::PointerHold;

/// The Camera app's catalog identity. Every toplevel window it opens is an
/// inset: it opens one, and a second launch is a second picture of the camera.
pub(super) const CAMERA_APPLICATION_ID: &str = "camera";
/// The key a launch carries in its service context when the desktop itself
/// started the inset, so a toggle can tell that one is already on its way.
/// The broker never interprets it.
const CAMERA_INSET_LAUNCH_CONTEXT: &str = "camera_inset";
/// The gap kept between the inset and the edges of the area it is anchored
/// to, in logical pixels.
pub(super) const CAMERA_INSET_MARGIN: i32 = 40;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CameraInsetSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl CameraInsetSize {
    pub(super) fn smaller(self) -> Self {
        match self {
            Self::Small | Self::Medium => Self::Small,
            Self::Large => Self::Medium,
        }
    }

    pub(super) fn larger(self) -> Self {
        match self {
            Self::Small => Self::Medium,
            Self::Medium | Self::Large => Self::Large,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CameraInsetCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
}

impl CameraInsetCorner {
    fn left(self) -> bool {
        matches!(self, Self::TopLeft | Self::BottomLeft)
    }

    fn top(self) -> bool {
        matches!(self, Self::TopLeft | Self::TopRight)
    }

    fn of(left: bool, top: bool) -> Self {
        match (left, top) {
            (true, true) => Self::TopLeft,
            (false, true) => Self::TopRight,
            (true, false) => Self::BottomLeft,
            (false, false) => Self::BottomRight,
        }
    }
}

/// What this generation keeps about the inset while it lives. A generation
/// written before it existed leaves it out, which is none.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct CameraInset {
    /// The launch the desktop made for an inset, while its window is on its
    /// way.
    pub(super) launch: Option<u64>,
    pub(super) window: Option<u64>,
    /// The recording the inset stands in, and whether that recording opened
    /// it. Its end closes an inset it opened and sends a borrowed one back to
    /// its screen.
    pub(super) recording: Option<CameraInsetRecording>,
    /// The area the inset is anchored to: the recorded area while a recording
    /// holds it, otherwise the work area it was last placed in.
    pub(super) anchor: Option<Rect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CameraInsetRecording {
    pub(super) capture: u64,
    pub(super) opened: bool,
}

/// Whether `window` is a camera inset: a toplevel window of the Camera app.
/// The identity is the broker's launch identity, never what the client calls
/// itself.
pub(super) fn is_camera_inset(state: &DesktopState, window: u64) -> bool {
    state.windows.iter().any(|candidate| {
        candidate.id == window
            && candidate.parent.is_none()
            && candidate.application_id.as_deref() == Some(CAMERA_APPLICATION_ID)
    })
}

pub(super) fn camera_inset_window(state: &DesktopState) -> Option<u64> {
    generation_state(state)
        .camera_inset
        .window
        .filter(|window| is_camera_inset(state, *window))
}

fn inset_size(state: &DesktopState) -> CameraInsetSize {
    persistent_state(state)
        .camera_inset_size
        .unwrap_or_default()
}

fn inset_corner(state: &DesktopState) -> CameraInsetCorner {
    persistent_state(state)
        .camera_inset_corner
        .unwrap_or_default()
}

/// Computes 8:9 portrait inset dimensions at <1/5, 1/4, or 1/3 of anchor height so area coverage
/// stays constant across regions.
/// Caps reference height at what fits the largest size within anchor width (minus
/// 2*CAMERA_INSET_MARGIN) so all three presets scale together and stay distinct on tall narrow
/// areas.
pub(super) fn camera_inset_extent(anchor: Rect, size: CameraInsetSize) -> (i32, i32) {
    let mut reference = i64::from(anchor.height.max(1));
    let available = i64::from(anchor.width - 2 * CAMERA_INSET_MARGIN);
    if available > 0 && reference * 3 / 10 > available {
        reference = available * 10 / 3;
    }
    let height = match size {
        CameraInsetSize::Small => (reference * 9 + 25) / 50,
        CameraInsetSize::Medium => (reference + 2) / 4,
        CameraInsetSize::Large => (reference * 27 + 40) / 80,
    }
    .max(CAMERA_INSET_MIN_HEIGHT);
    let width = (height * 8 + 4) / 9;
    (
        i32::try_from(width).unwrap_or(i32::MAX),
        i32::try_from(height).unwrap_or(i32::MAX),
    )
}

/// The smallest height a preset produces: the Camera app's own minimum, so
/// a tiny region still shows a face and the program is never asked for less
/// than it draws.
const CAMERA_INSET_MIN_HEIGHT: i64 = 135;

/// Where the inset stands in `corner` of `anchor` at `size`, a margin in from
/// both edges, and never past the area's opposite edge's margin either.
pub(super) fn camera_inset_rectangle(
    anchor: Rect,
    size: CameraInsetSize,
    corner: CameraInsetCorner,
) -> Rect {
    let (width, height) = camera_inset_extent(anchor, size);
    let x = if corner.left() {
        anchor.x + CAMERA_INSET_MARGIN
    } else {
        (anchor.right() - width - CAMERA_INSET_MARGIN).max(anchor.x + CAMERA_INSET_MARGIN)
    };
    let y = if corner.top() {
        anchor.y + CAMERA_INSET_MARGIN
    } else {
        (anchor.bottom() - height - CAMERA_INSET_MARGIN).max(anchor.y + CAMERA_INSET_MARGIN)
    };
    Rect {
        x,
        y,
        width,
        height,
    }
}

fn work_area_at(state: &DesktopState, point: Point) -> Option<Rect> {
    let outputs = shell_outputs(state);
    outputs
        .iter()
        .find(|output| output.rectangle.contains(point))
        .or_else(|| outputs.first())
        .copied()
        .map(work_area)
}

/// The area a recording of `region` anchors the inset to: the region itself,
/// less the bar where a whole screen is recorded, so the inset does not cover
/// the bar's own corner.
pub(super) fn recording_anchor(state: &DesktopState, region: Rect) -> Rect {
    work_area_at(state, rectangle_middle(region))
        .and_then(|area| intersect(region, area))
        .unwrap_or(region)
}

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let right = a.right().min(b.right());
    let bottom = a.bottom().min(b.bottom());
    (right > x && bottom > y).then_some(Rect {
        x,
        y,
        width: right - x,
        height: bottom - y,
    })
}

/// The anchor the inset stands in now: the one kept, or the work area under
/// the pointer for one that has none yet.
fn current_anchor(state: &DesktopState) -> Option<Rect> {
    generation_state(state)
        .camera_inset
        .anchor
        .or_else(|| work_area_at(state, state.pointer))
}

fn place_camera_insets(state: &mut DesktopState) {
    let Some(anchor) = current_anchor(state) else {
        return;
    };
    let placed = camera_inset_rectangle(anchor, inset_size(state), inset_corner(state));
    for index in 0..state.windows.len() {
        if is_camera_inset(state, state.windows[index].id) {
            state.windows[index].rectangle = placed;
        }
    }
}

pub(super) fn toggle_camera_inset(state: &mut DesktopState) -> DesktopAction {
    if generation_state(state).locked() {
        return DesktopAction::None;
    }
    if let Some(window) = camera_inset_window(state) {
        return DesktopAction::RequestWindow {
            window,
            request: WindowRequest::Close,
        };
    }
    if camera_inset_starting(state) {
        return DesktopAction::None;
    }
    let anchor = work_area_at(state, state.pointer);
    update_generation_state(state, |generation| {
        generation.camera_inset.anchor = anchor;
        generation.camera_inset.recording = None;
    });
    start_camera_inset(state)
}

/// Whether the desktop's own inset launch is still on its way: registered,
/// and neither its window nor its end has come yet. Its launch has no frame
/// to wait in, so the launch itself is what is followed.
fn camera_inset_starting(state: &DesktopState) -> bool {
    generation_state(state).camera_inset.launch.is_some()
}

pub(super) fn camera_inset_launch_exited(state: &mut DesktopState, context: u64) {
    if generation_state(state).camera_inset.launch == Some(context) {
        update_generation_state(state, |generation| {
            generation.camera_inset.launch = None;
        });
    }
}

fn start_camera_inset(state: &mut DesktopState) -> DesktopAction {
    if !catalog_applications()
        .iter()
        .any(|application| application.id == CAMERA_APPLICATION_ID)
    {
        return DesktopAction::None;
    }
    let Some(anchor) = current_anchor(state) else {
        return DesktopAction::None;
    };
    let mut action = launch_application(
        CAMERA_APPLICATION_ID,
        camera_inset_rectangle(anchor, inset_size(state), inset_corner(state)),
        LaunchSize::Desktop,
        BTreeMap::new(),
    );
    let DesktopAction::LaunchApplication {
        service_context, ..
    } = &mut action
    else {
        return DesktopAction::None;
    };
    // The broker requires a nonempty value, even for a presence-only tag.
    service_context.insert(CAMERA_INSET_LAUNCH_CONTEXT.to_owned(), "true".to_owned());
    action
}

/// Records the context the desktop's inset launch was given, once launches
/// have been given theirs ([`register_application_launches`]).
pub(super) fn camera_inset_launch_registered(
    state: &mut DesktopState,
    service_context: &BTreeMap<String, String>,
    context: u64,
) {
    if service_context.contains_key(CAMERA_INSET_LAUNCH_CONTEXT) {
        update_generation_state(state, |generation| {
            generation.camera_inset.launch = Some(context);
        });
    }
}

/// Puts the inset into the recording that just started: an inset already
/// standing moves to the recorded area's corner, and otherwise one is opened
/// there. Its end is noticed by [`settle_camera_inset`].
pub(super) fn open_camera_inset_for_recording(
    state: &mut DesktopState,
    capture: u64,
    region: Rect,
) -> DesktopAction {
    let anchor = recording_anchor(state, region);
    let standing = camera_inset_window(state).is_some() || camera_inset_starting(state);
    update_generation_state(state, |generation| {
        generation.camera_inset.anchor = Some(anchor);
        generation.camera_inset.recording = Some(CameraInsetRecording {
            capture,
            opened: !standing,
        });
    });
    if standing {
        place_camera_insets(state);
        settle_reference_window_stacking(state);
        return DesktopAction::None;
    }
    start_camera_inset(state)
}

pub(super) fn resize_camera_inset(state: &mut DesktopState, larger: bool) -> DesktopAction {
    let size = inset_size(state);
    let next = if larger {
        size.larger()
    } else {
        size.smaller()
    };
    if next == size {
        return DesktopAction::None;
    }
    update_persistent_state(state, |persistent| {
        persistent.camera_inset_size = Some(next);
    });
    place_camera_insets(state);
    DesktopAction::SavePersistentState { request: None }
}

pub(super) fn camera_inset_can_resize(state: &DesktopState, larger: bool) -> bool {
    let size = inset_size(state);
    if larger {
        size.larger() != size
    } else {
        size.smaller() != size
    }
}

/// Snaps a let-go inset into the corner of its anchor nearest to where it was
/// dropped. On its own, it may be carried to another screen, whose work area
/// it then stands in; a recording keeps it inside the recorded area.
pub(super) fn drop_camera_inset(state: &mut DesktopState, window: u64) -> DesktopAction {
    let Some(rectangle) = state
        .windows
        .iter()
        .find(|candidate| candidate.id == window)
        .map(|candidate| candidate.rectangle)
    else {
        return DesktopAction::None;
    };
    let middle = rectangle_middle(rectangle);
    let anchor = if generation_state(state).camera_inset.recording.is_some() {
        current_anchor(state)
    } else {
        work_area_at(state, state.pointer)
    };
    let Some(anchor) = anchor else {
        return DesktopAction::None;
    };
    let centre = rectangle_middle(anchor);
    let corner = CameraInsetCorner::of(middle.x < centre.x, middle.y < centre.y);
    update_generation_state(state, |generation| {
        generation.camera_inset.anchor = Some(anchor);
    });
    let changed = inset_corner(state) != corner;
    if changed {
        update_persistent_state(state, |persistent| {
            persistent.camera_inset_corner = Some(corner);
        });
    }
    place_camera_insets(state);
    if changed {
        DesktopAction::SavePersistentState { request: None }
    } else {
        DesktopAction::None
    }
}

/// The topmost shown inset under the pointer, which a press there belongs to
/// whatever window the broker resolved: the inset's pointer input is
/// desktop-owned, so its program never hears that press.
pub(super) fn camera_inset_at_pointer(state: &DesktopState) -> Option<u64> {
    state
        .windows
        .iter()
        .rev()
        .find(|window| {
            window.mapped && window.presentation.shown && window.rectangle.contains(state.pointer)
        })
        .map(|window| window.id)
        .filter(|window| is_camera_inset(state, *window))
}

/// Answers a press on the inset: the primary button carries it and the
/// secondary opens its menu. Neither gives it the keyboard.
pub(super) fn press_camera_inset(
    state: &mut DesktopState,
    window: u64,
    button: u32,
    arm_drags: bool,
) -> DesktopAction {
    raise_window_stack(state, window);
    if !arm_drags {
        // The walk a release makes again: the press already answered.
        return DesktopAction::None;
    }
    if button == CONTEXT_MENU_BUTTON {
        let Some((output, _)) = pointer_or_first_output(state) else {
            return DesktopAction::None;
        };
        let at = state.pointer;
        update_generation_state(state, |generation| {
            generation.bar_open = None;
            generation.menu_output = None;
            generation.window_menu = Some(WindowMenu {
                output,
                target: BarTarget::Window(window),
                at: Some(at),
                whole_chip: false,
                scroll: None,
            });
        });
    } else if button == PRIMARY_POINTER_BUTTON {
        begin_window_drag(state, window, button, None, None);
    }
    DesktopAction::None
}

pub(super) fn camera_inset_menu_items(state: &DesktopState) -> Vec<WindowMenuItem> {
    let mut items = Vec::new();
    if camera_inset_can_resize(state, false) {
        items.push(WindowMenuItem::Row {
            action: WindowMenuAction::CameraSmaller,
            label: ui_text("Smaller"),
        });
    }
    if camera_inset_can_resize(state, true) {
        items.push(WindowMenuItem::Row {
            action: WindowMenuAction::CameraLarger,
            label: ui_text("Larger"),
        });
    }
    items.push(WindowMenuItem::Separator);
    items.push(WindowMenuItem::Row {
        action: WindowMenuAction::Close,
        label: ui_text("Close"),
    });
    items
}

/// The pointer hold an active camera-inset drag asks for: only while the
/// person is dragging a shown inset, so a standing inset does not claim
/// pointer buttons globally over unrelated windows.
pub(super) fn camera_inset_pointer_hold(state: &DesktopState) -> Option<PointerHold> {
    // The broker refuses any hold while the session is protected.
    if state.power.lock_required || generation_state(state).locked() {
        return None;
    }
    let drag = drag_state(state)?;
    if !is_camera_inset(state, drag.window) {
        return None;
    }
    state
        .windows
        .iter()
        .find(|window| window.id == drag.window && window.mapped && window.presentation.shown)
        .map(|window| PointerHold { window: window.id })
}

/// Runs after desktop membership and before arriving-window placement.
pub(super) fn settle_camera_inset(state: &mut DesktopState) {
    let held = generation_state(state).camera_inset.clone();
    let mut settled = held.clone();
    if settled
        .window
        .is_some_and(|window| !is_camera_inset(state, window))
    {
        settled.window = None;
    }
    let placed_windows = generation_state(state).placed_windows.clone();
    let arrivals = state
        .windows
        .iter()
        .filter(|window| is_camera_inset(state, window.id) && !placed_windows.contains(&window.id))
        .map(|window| window.id)
        .collect::<Vec<_>>();
    if settled.window.is_none() {
        settled.window = arrivals.first().copied();
        if settled.window.is_some() {
            settled.launch = None;
        }
    }
    let live_recording = generation_state(state)
        .recording
        .as_ref()
        .filter(|recording| !recording.finalizing)
        .map(|recording| recording.capture);
    let mut close = None;
    if let Some(recording) = settled.recording {
        if live_recording != Some(recording.capture) {
            if recording.opened {
                match settled.window {
                    Some(window) => {
                        close = Some(window);
                        settled.recording = None;
                    }
                    // The window is still on its way: it is closed when it
                    // arrives, by this same check.
                    None if settled.launch.is_some() => {}
                    None => settled.recording = None,
                }
            } else {
                settled.recording = None;
                settled.anchor = work_area_at(state, state.pointer);
            }
        }
    }
    let moved_home = held.recording.is_some() && settled.recording.is_none() && close.is_none();
    if settled != held || !arrivals.is_empty() {
        update_generation_state(state, |generation| {
            generation.camera_inset = settled;
            for window in &arrivals {
                // Its place is this module's to decide, not an ordinary
                // arrival's.
                generation.placed_windows.insert(*window);
                if let Some(membership) = generation.desktops.windows.get_mut(window) {
                    membership.keep_above = true;
                    membership.all_desktops = true;
                }
            }
            if let Some(window) = close {
                if !generation.closing.contains(&window) {
                    generation.closing.push_back(window);
                }
            }
        });
    }
    if !arrivals.is_empty() || moved_home {
        place_camera_insets(state);
        settle_reference_window_stacking(state);
    }
}
