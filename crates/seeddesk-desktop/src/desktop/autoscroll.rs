//! Middle-button autoscroll (never middle-click paste): broker claims the button and holds the
//! pointer at the anchor so `DesktopAction::ScrollWindow` hits the initial target; non-travelled
//! presses return as `DesktopAction::ReturnPointerClick`.
use super::*;
use seeddesk_core::desktop_protocol::{valid_scroll_step, PointerHold};

/// evdev `BTN_MIDDLE`, the button this desktop keeps for scrolling.
pub(super) const AUTOSCROLL_BUTTON: u32 = 0x112;
/// Per-axis dead zone in logical pixels before scrolling begins; absorbs hand jitter so the user
/// can stop at the anchor, and distinguishes clicks (released inside) from scrolls.
pub(super) const AUTOSCROLL_DEAD_ZONE: f64 = 12.0;
/// How often a running scroll asks to be stepped: often enough that a page
/// glides at a high refresh rate rather than jumping between frames.
pub(super) const AUTOSCROLL_TICK_MICROS: u64 = 8_000;
/// The longest stretch of time one step may cover. A desktop that was busy
/// for a moment, or woken late for another animation's sake, carries on from
/// where it was rather than leaping to make up for the moment it lost.
pub(super) const AUTOSCROLL_MAX_STEP_MICROS: u64 = 32_000;
/// The fastest a window is ever scrolled, in logical pixels per second.
pub(super) const AUTOSCROLL_MAX_SPEED: f64 = 12_000.0;
/// The most button releases a gesture remembers as its own: more buttons
/// than any hand holds down at once. A release past that reaches the desktop
/// as an ordinary one, which a press it never answered makes harmless.
pub(super) const MAX_AUTOSCROLL_RELEASES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Autoscroll {
    pub(super) window: u64,
    /// Where the button went down, in desktop coordinates.
    pub(super) anchor: Point,
    pub(super) travelled: bool,
}

impl Autoscroll {
    fn offset(&self, pointer: Point) -> (f64, f64) {
        (pointer.x - self.anchor.x, pointer.y - self.anchor.y)
    }
}

/// Scroll speed in logical pixels/sec along one axis: zero inside the dead zone, then a slow-start
/// curve (line-by-line near the anchor, full-document speed further out).
pub(super) fn autoscroll_speed(offset: f64) -> f64 {
    let beyond = offset.abs() - AUTOSCROLL_DEAD_ZONE;
    if beyond <= 0.0 {
        return 0.0;
    }
    (beyond * 6.0 + beyond * beyond / 40.0)
        .min(AUTOSCROLL_MAX_SPEED)
        .copysign(offset)
}

pub(super) fn autoscroll_state(state: &DesktopState) -> Option<Autoscroll> {
    generation_state(state).autoscroll
}

/// The scroll a held button has become, if it has: until the pointer
/// travels, the press may yet be a click, and nothing of it shows or answers
/// for it.
pub(super) fn visible_autoscroll(state: &DesktopState) -> Option<Autoscroll> {
    autoscroll_state(state).filter(|autoscroll| autoscroll.travelled)
}

fn set_autoscroll(state: &mut DesktopState, autoscroll: Option<Autoscroll>) {
    if generation_state(state).autoscroll != autoscroll {
        update_generation_state(state, |generation| generation.autoscroll = autoscroll);
    }
}

fn scrollable_window(state: &DesktopState, window: u64) -> bool {
    state
        .windows
        .iter()
        .any(|candidate| candidate.id == window && candidate.mapped && candidate.presentation.shown)
}

fn pointer_free_for_autoscroll(state: &DesktopState) -> bool {
    !state.power.lock_required
        && !generation_state(state).locked()
        && InteractionRoute::of(state).pointer() == InteractionOwner::Shell
}

/// True if no lock, switcher, panel, drag, or resize owns the pointer; regional indicators above
/// windows intentionally do not block input outside their own region.
fn pointer_free_to_begin_autoscroll(state: &DesktopState) -> bool {
    let generation = generation_state(state);
    pointer_free_for_autoscroll(state)
        && switcher_panel(state).is_none()
        && !camera_awareness_claims(state, state.pointer)
        && !portal_indicator_claims(state, state.pointer)
        && !capture_indicator_claims(state, state.pointer)
        && generation.drag.is_none()
        && generation.pending_drag.is_none()
        && generation.resize.is_none()
        && generation.bar_drag.is_none()
}

/// Starts autoscroll for a press over `target_window` and reports if started; only app windows
/// start one, while shell bars, menus, and panels keep normal middle-button behavior.
pub(super) fn begin_autoscroll(
    state: &mut DesktopState,
    target_window: Option<u64>,
    button: u32,
) -> bool {
    let Some(window) = target_window else {
        return false;
    };
    if button != AUTOSCROLL_BUTTON
        || autoscroll_state(state).is_some()
        || !pointer_free_to_begin_autoscroll(state)
        || !scrollable_window(state, window)
    {
        return false;
    }
    set_autoscroll(
        state,
        Some(Autoscroll {
            window,
            anchor: state.pointer,
            travelled: false,
        }),
    );
    note_autoscroll_release(state, button);
    true
}

/// Remembers that the release of `button` belongs to the gesture, whatever
/// becomes of the gesture before it arrives.
fn note_autoscroll_release(state: &mut DesktopState, button: u32) {
    let remember = {
        let generation = generation_state(state);
        let releases = &generation.autoscroll_releases;
        !releases.contains(&button) && releases.len() < MAX_AUTOSCROLL_RELEASES
    };
    if remember {
        update_generation_state(state, |generation| {
            generation.autoscroll_releases.push(button);
        });
    }
}

/// Handles pointer button events during autoscroll: any press cancels the gesture and swallows both
/// press and release (already withheld by broker); middle-button release ends scroll or returns an
/// un-travelled click.
pub(super) fn handle_autoscroll_button(
    state: &mut DesktopState,
    button: u32,
    pressed: bool,
) -> Option<DesktopAction> {
    if pressed {
        autoscroll_state(state)?;
        set_autoscroll(state, None);
        note_autoscroll_release(state, button);
        return Some(DesktopAction::None);
    }
    if !generation_state(state)
        .autoscroll_releases
        .contains(&button)
    {
        return None;
    }
    update_generation_state(state, |generation| {
        generation
            .autoscroll_releases
            .retain(|released| *released != button);
    });
    // Any other press ended the gesture as it went down, so a gesture still
    // running is the one this button started.
    let Some(autoscroll) = autoscroll_state(state).filter(|_| button == AUTOSCROLL_BUTTON) else {
        return Some(DesktopAction::None);
    };
    set_autoscroll(state, None);
    Some(if autoscroll.travelled {
        DesktopAction::None
    } else {
        DesktopAction::ReturnPointerClick {
            window: autoscroll.window,
            button,
        }
    })
}

pub(super) fn cancel_autoscroll(state: &mut DesktopState) -> bool {
    if autoscroll_state(state).is_none() {
        return false;
    }
    set_autoscroll(state, None);
    true
}

/// Ends a scroll from the keyboard, and says whether there was one. A press
/// that has not travelled is not one yet: nothing of it shows, so a key
/// pressed meanwhile is the program's as it always was.
pub(super) fn escape_autoscroll(state: &mut DesktopState) -> bool {
    visible_autoscroll(state).is_some() && cancel_autoscroll(state)
}

pub(super) fn note_autoscroll_pointer(state: &mut DesktopState) {
    let Some(autoscroll) = autoscroll_state(state) else {
        return;
    };
    let (x, y) = autoscroll.offset(state.pointer);
    if !autoscroll.travelled && (x.abs() > AUTOSCROLL_DEAD_ZONE || y.abs() > AUTOSCROLL_DEAD_ZONE) {
        set_autoscroll(
            state,
            Some(Autoscroll {
                travelled: true,
                ..autoscroll
            }),
        );
    }
}

pub(super) fn advance_autoscroll(state: &DesktopState, elapsed_micros: u64) -> DesktopAction {
    let Some(autoscroll) = autoscroll_state(state) else {
        return DesktopAction::None;
    };
    let seconds = elapsed_micros.min(AUTOSCROLL_MAX_STEP_MICROS) as f64 / 1_000_000.0;
    let (x, y) = autoscroll.offset(state.pointer);
    let horizontal = autoscroll_speed(x) * seconds;
    let vertical = autoscroll_speed(y) * seconds;
    if !valid_scroll_step(horizontal, vertical) {
        return DesktopAction::None;
    }
    DesktopAction::ScrollWindow {
        window: autoscroll.window,
        horizontal,
        vertical,
    }
}

pub(super) fn settle_autoscroll(state: &mut DesktopState) {
    if let Some(autoscroll) = autoscroll_state(state) {
        if !pointer_free_for_autoscroll(state) || !scrollable_window(state, autoscroll.window) {
            set_autoscroll(state, None);
        }
    }
    let autoscroll = autoscroll_state(state);
    if state.claimed_pointer_buttons != [AUTOSCROLL_BUTTON] {
        state.claimed_pointer_buttons = vec![AUTOSCROLL_BUTTON];
    }
    // Autoscroll takes priority for `PointerHold`; otherwise only an active camera-inset drag holds
    // the pointer globally (standing insets use desktop-owned window pointer input).
    let pointer_hold = autoscroll
        .map(|autoscroll| PointerHold {
            window: autoscroll.window,
        })
        .or_else(|| camera_inset_pointer_hold(state));
    if state.pointer_hold != pointer_hold {
        state.pointer_hold = pointer_hold;
    }
    let Some(autoscroll) = autoscroll else {
        return;
    };
    let (x, y) = autoscroll.offset(state.pointer);
    if autoscroll_speed(x) != 0.0 || autoscroll_speed(y) != 0.0 {
        request_wake(state, AUTOSCROLL_TICK_MICROS);
    }
}

pub(super) fn validate_autoscroll(generation: &GenerationState) -> Result<()> {
    if generation.autoscroll_releases.len() > MAX_AUTOSCROLL_RELEASES {
        bail!("autoscroll remembers more button releases than a hand holds down");
    }
    if let Some(autoscroll) = generation.autoscroll {
        if !autoscroll.anchor.x.is_finite() || !autoscroll.anchor.y.is_finite() {
            bail!("autoscroll anchor is not a point");
        }
    }
    Ok(())
}

/// Returns the autoscroll cursor: an 8-heading travel arrow outside the dead zone, or a 4-way arrow
/// inside it.
pub(super) fn autoscroll_cursor(
    grid: OutputGrid,
    autoscroll: Autoscroll,
    pointer: Point,
) -> Vec<CursorSpan> {
    let (x, y) = autoscroll.offset(pointer);
    let heading = (autoscroll_speed(x) != 0.0 || autoscroll_speed(y) != 0.0)
        .then(|| autoscroll_heading(autoscroll_speed(x), autoscroll_speed(y)));
    let Some(heading) = heading else {
        return cursor_spans(grid, 0, PointerCursor::AllScroll);
    };
    let key = (heading, grid.scale_percent, PointerLook::current());
    if let Some(spans) = AUTOSCROLL_ARROWS.with(|cache| cache.borrow().get(&key).cloned()) {
        return spans.as_ref().clone();
    }
    let turn = f32::from(heading) * CURSOR_EIGHTH_TURN;
    let ink = vec![CursorInk::polygon(AUTOSCROLL_ARROW_POLYGON).placed(1.0, turn, (0.0, 0.0))];
    let sampled = grid.scale_percent as f32 / 100.0;
    let spans = Rc::new(cursor_spans_of(&ink_runs(ink, sampled), grid.scale_percent));
    AUTOSCROLL_ARROWS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= MAX_CURSOR_ART {
            cache.clear();
        }
        cache.insert(key, Rc::clone(&spans));
    });
    spans.as_ref().clone()
}

/// Which of eight headings, counted in eighth turns clockwise from the right,
/// a scroll at these two speeds is travelling in. Screen y grows downward, so
/// clockwise is the way the turn of the ink runs.
pub(super) fn autoscroll_heading(horizontal: f64, vertical: f64) -> u8 {
    let eighths = (vertical.atan2(horizontal) / std::f64::consts::FRAC_PI_4).round();
    eighths.rem_euclid(8.0) as u8
}

/// A single-headed arrow pointing right, centred on its hotspot.
pub(super) const AUTOSCROLL_ARROW_POLYGON: &[(f32, f32)] = &[
    (9.0, 0.0),
    (1.0, -7.0),
    (1.0, -2.5),
    (-8.0, -2.5),
    (-8.0, 2.5),
    (1.0, 2.5),
    (1.0, 7.0),
];

/// Sampled direction arrows, by heading, render scale and the pointer's
/// look.
type AutoscrollArrowCache = HashMap<(u8, u32, PointerLook), Rc<Vec<CursorSpan>>>;
/// Sampled anchors, by render scale and the pointer's look.
type AutoscrollAnchorCache = HashMap<(u32, PointerLook), Rc<Vec<ColorRun>>>;

thread_local! {
    static AUTOSCROLL_ARROWS: RefCell<AutoscrollArrowCache> = RefCell::new(HashMap::new());
    static AUTOSCROLL_ANCHORS: RefCell<AutoscrollAnchorCache> = RefCell::new(HashMap::new());
}

/// The anchor's drawing at one render scale, sampled once: every pointer
/// motion of a gesture composes the desktop again, and the anchor never
/// changes under it.
fn autoscroll_anchor_runs(scale_percent: u32) -> Rc<Vec<ColorRun>> {
    let key = (scale_percent, PointerLook::current());
    if let Some(runs) = AUTOSCROLL_ANCHORS.with(|cache| cache.borrow().get(&key).cloned()) {
        return runs;
    }
    let sampled = scale_percent as f32 / 100.0;
    let runs = Rc::new(ink_runs(cursor_ink(PointerCursor::AllScroll), sampled));
    AUTOSCROLL_ANCHORS.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= MAX_CURSOR_ART {
            cache.clear();
        }
        cache.insert(key, Rc::clone(&runs));
    });
    runs
}

/// Draws the anchor a running scroll scrolls from: the four-way arrow, where
/// the button went down, on top of everything the desktop draws.
pub(super) fn push_autoscroll_anchor(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    let Some(autoscroll) = visible_autoscroll(state) else {
        return;
    };
    let grid = OutputGrid::under(state, autoscroll.anchor);
    if !grid.output.contains(autoscroll.anchor) {
        return;
    }
    let center_x = grid.device_x(autoscroll.anchor.x.round() as i32);
    let center_y = grid.device_y(autoscroll.anchor.y.round() as i32);
    for run in autoscroll_anchor_runs(grid.scale_percent).iter() {
        push_device_run(
            elements,
            grid,
            center_x + run.x,
            center_y + run.y,
            run.width,
            run.height,
            run.sample,
        );
    }
}
