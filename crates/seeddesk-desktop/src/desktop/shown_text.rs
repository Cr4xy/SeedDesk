//! Records visible shell text in logical px via painters (`push_label`/`push_text`) and
//! pointer-covering plates into one `ShownText` (`TextSelection`) so all non-control text is
//! selectable by construction; plain presses hit shell controls first unless Alt is held, and
//! compositions changing a selected line wait until release.
//! Nothing is recorded while the session is locked or inside input fields (`lay_text_line`), and
//! the shell draws no secrets as text.

use super::*;
use seeddesk_ui::shown_text::{Area, ShownLine, ShownText, TextSelection};
use seeddesk_ui::text_layout::LineLayout;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

/// How far, in logical pixels, a press may wander and still be a click.
const CLICK_SLACK: f32 = 4.0;

/// How many shortened labels and wrap points are remembered before the
/// oldest are forgotten: far more than the shell shows at once.
const REMEMBERED_NOTES: usize = 4096;

/// Where a line can be seen until a painter cuts it: anywhere on the desktop.
const EVERYWHERE: Area = Area::new(-(1 << 28), -(1 << 28), 1 << 29, 1 << 29);

pub(super) const COPY_TEXT_LABEL: &str = "Copy text";

/// One thing a composition laid down that the shown text is made of, with
/// how many of its solid elements stood before it.
#[derive(Clone, Debug)]
pub(super) struct Drawn {
    solids: usize,
    what: Drawing,
}

#[derive(Clone, Debug)]
enum Drawing {
    Line(ShownLine),
    /// Something standing over what was drawn before it, which a press there
    /// reaches instead: a window over the desktop and the title bars under it.
    Cover(Area),
    /// A dialog or protected notice plate, in logical pixels
    /// ([`record_dialog`], [`record_notice`]).
    Dialog {
        plate: Rect,
        notice: bool,
    },
}

pub(super) type DrawnText = Vec<Drawn>;

/// Every recorded line in `drawn` with the solid-element insertion index
/// standing behind it when painted, for retained scene `GlyphRun` emission.
pub(super) fn drawn_lines(
    drawn: &[Drawn],
) -> impl Iterator<Item = (usize, &seeddesk_ui::shown_text::ShownLine)> {
    drawn.iter().filter_map(|entry| match &entry.what {
        Drawing::Line(line) => Some((entry.solids, line)),
        Drawing::Cover(_) | Drawing::Dialog { .. } => None,
    })
}

/// Every dialog plate `drawn` records, in logical pixels, in the order the
/// composition drew them.
pub(super) fn drawn_dialogs(drawn: &[Drawn]) -> impl Iterator<Item = Rect> + '_ {
    drawn.iter().filter_map(|entry| match entry.what {
        Drawing::Dialog { plate, .. } => Some(plate),
        _ => None,
    })
}

/// Where among the solids each non-notice dialog plate `drawn` holds begins.
pub(super) fn drawn_dialog_solids(drawn: &[Drawn]) -> impl Iterator<Item = usize> + '_ {
    drawn.iter().filter_map(|entry| match entry.what {
        Drawing::Dialog { notice: false, .. } => Some(entry.solids),
        _ => None,
    })
}

/// What the shell's shortening and wrapping did to text it was handed, so a
/// copy takes the whole of it.
#[derive(Default)]
struct Notes {
    /// A label shown shortened, and the whole value it stands for.
    shortened: HashMap<String, String>,
    /// Two rows wrapped from one paragraph, and what the wrap took out
    /// between them.
    wraps: HashMap<(String, String), String>,
}

#[derive(Default)]
struct ShellText {
    shown: ShownText,
    /// The identity of that composition: a desktop showing another one,
    /// such as a state the generation has only just been handed, shows text
    /// this has no record of.
    scene: Option<u64>,
    /// The last published composition included a private surface. Even
    /// the press dismissing it must not start a click animation.
    private_input: bool,
    /// The private surface of the last published composition was the
    /// shell's own — a dialog, a credential prompt, a trusted overlay — which
    /// pauses the shell's play on every display.
    shell_private: bool,
    /// A protected bar mark alone discloses no private geometry.
    status_only: bool,
    /// Locations of windows showing a SeedDesk card or private field in the last published
    /// composition: `None` if none, `Some(vec![])` when the broker could not place them (treated as
    /// covering every display).
    client_private: Option<Vec<Rect>>,
    theme_access: theme_access::Access,
    selection: TextSelection,
    /// While the selection's press is held: the shell as it stood when the
    /// press began, its control text marked, which the selection is worked
    /// out against.
    held: Option<ShownText>,
    /// The press the selection holds reached the shell first, which then has
    /// its release too.
    delivered: bool,
    /// The menu a right press on a control opened where the shell opened
    /// none of its own.
    menu: Option<CopyMenu>,
    /// The text a menu the shell opened at a right press offers to copy, by
    /// where that press landed.
    offer: Option<(Point, String)>,
    /// Snapshot of `GenerationState` taken before a plain primary press outside controls or a right
    /// press, used afterward to detect whether the shell's handling changed anything.
    pressing: Option<Rc<GenerationState>>,
}

#[derive(Clone, Debug)]
struct CopyMenu {
    output: usize,
    at: Point,
    text: String,
    lit: bool,
    pressed: bool,
}

thread_local! {
    static RECORDING: RefCell<Option<DrawnText>> = const { RefCell::new(None) };
    static UNRECORDED: Cell<u32> = const { Cell::new(0) };
    /// The highlights the composition being built lays behind the selected
    /// lines, by line identity.
    static HIGHLIGHTS: RefCell<Vec<(u64, Range<usize>)>> = const { RefCell::new(Vec::new()) };
    static NOTES: RefCell<Notes> = RefCell::new(Notes::default());
    /// Process-local, as every unfinished pointer gesture is: a reload
    /// forgets the selection.
    static SHELL_TEXT: RefCell<ShellText> = RefCell::new(ShellText::default());
}

pub(super) fn recording<T>(work: impl FnOnce() -> T) -> (T, DrawnText) {
    let outer = RECORDING.with(|recording| recording.replace(Some(Vec::new())));
    let result = work();
    let drawn = RECORDING
        .with(|recording| recording.replace(outer))
        .unwrap_or_default();
    (result, drawn)
}

pub(super) fn recording_into<T>(drawn: &mut DrawnText, work: impl FnOnce() -> T) -> T {
    let (result, more) = recording(work);
    drawn.extend(more);
    result
}

/// Records a line at logical `(x, y)` shaped as `line` from `text` after `solids` solid elements
/// (`whole` supplies the unshortened copy string).
/// Returns the selected range so the painter can draw the highlight behind the glyphs.
pub(super) fn record_line(
    line: &Arc<LineLayout>,
    (text, whole): (&str, Option<&str>),
    (x, y): (i32, i32),
    solids: usize,
) -> Vec<Rect> {
    if text.is_empty() || UNRECORDED.with(Cell::get) > 0 {
        return Vec::new();
    }
    RECORDING.with(|recording| {
        let mut recording = recording.borrow_mut();
        let Some(drawn) = recording.as_mut() else {
            return Vec::new();
        };
        let whole = whole
            .map(str::to_owned)
            .or_else(|| NOTES.with(|notes| notes.borrow().shortened.get(text).cloned()));
        let shown = ShownLine {
            layout: Arc::clone(line),
            text: text.into(),
            whole: whole.filter(|whole| whole != text).map(Into::into),
            left: x as f32,
            baseline: y as f32 + line.ascent,
            scale: 1.0,
            clip: EVERYWHERE,
            control: false,
            group: 0,
        };
        let key = shown.key();
        let highlight = HIGHLIGHTS.with(|highlights| {
            highlights
                .borrow()
                .iter()
                .filter(|(line, _)| *line == key)
                .flat_map(|(_, range)| shown.rectangles(range.clone()))
                .map(rect_of)
                .collect()
        });
        drawn.push(Drawn {
            solids,
            what: Drawing::Line(shown),
        });
        highlight
    })
}

/// Records a dialog plate in logical px after `solids` solid elements; called by the shared skin
/// painter's `dialog_plate` so the retained scene marks every dialog without a separate list.
pub(super) fn record_dialog(plate: Rect, solids: usize) {
    record_plate(plate, solids, false);
}

/// Record a protected shell notice plate (such as a bar warning, active
/// microphone or recording slot) so the renderer protects `plate` even when
/// the notice paints only rasters over the themed bar and contributes no
/// private dialog.
pub(super) fn record_notice(plate: Rect, solids: usize) {
    record_plate(plate, solids, true);
}

fn record_plate(plate: Rect, solids: usize, notice: bool) {
    if plate.width <= 0 || plate.height <= 0 {
        return;
    }
    RECORDING.with(|recording| {
        if let Some(drawn) = recording.borrow_mut().as_mut() {
            drawn.push(Drawn {
                solids,
                what: Drawing::Dialog { plate, notice },
            });
        }
    });
}

/// Record that `rectangle` covers what was drawn before the `solids`th solid
/// element: a press there reaches what stands there instead of that text.
pub(super) fn cover(rectangle: Rect, solids: usize) {
    if rectangle.width <= 0 || rectangle.height <= 0 {
        return;
    }
    RECORDING.with(|recording| {
        if let Some(drawn) = recording.borrow_mut().as_mut() {
            drawn.push(Drawn {
                solids,
                what: Drawing::Cover(area_of(rectangle)),
            });
        }
    });
}

/// Clips solid elements added since `from` (remapped from `from + i` to `below[i]`, with
/// `*below.last()` giving the new count) to `visible` and restricts lines laid down with them to
/// the same bounds.
pub(super) fn cut(from: usize, below: &[usize], visible: &[SceneRect]) {
    let Some(bound) = visible
        .iter()
        .map(|rectangle| logical_area(*rectangle))
        .reduce(Area::union)
    else {
        return;
    };
    let Some(&end) = below.last() else {
        return;
    };
    RECORDING.with(|recording| {
        if let Some(drawn) = recording.borrow_mut().as_mut() {
            for drawn in drawn.iter_mut().filter(|drawn| drawn.solids >= from) {
                drawn.solids = below.get(drawn.solids - from).copied().unwrap_or(end);
                if let Drawing::Line(line) = &mut drawn.what {
                    line.clip = line.clip.intersect(bound);
                }
            }
        }
    });
}

pub(super) fn note_shortened(shown: &str, whole: &str) {
    if shown == whole || shown.is_empty() {
        return;
    }
    NOTES.with(|notes| {
        let mut notes = notes.borrow_mut();
        if notes.shortened.len() >= REMEMBERED_NOTES {
            notes.shortened.clear();
        }
        notes.shortened.insert(shown.to_owned(), whole.to_owned());
    });
}

/// `rows` are `source` broken into lines to fit a width: where two rows meet
/// without a line break of the source's own between them, a copy of both
/// joins them with what the break took out.
pub(super) fn note_wrapped(source: &str, rows: &[String]) {
    if rows.len() < 2 {
        return;
    }
    let mut breaks = Vec::new();
    let mut cursor = 0;
    for pair in rows.windows(2) {
        let Some(start) = source[cursor..].find(pair[0].as_str()) else {
            return;
        };
        let end = cursor + start + pair[0].len();
        let Some(gap) = source[end..].find(pair[1].as_str()) else {
            return;
        };
        let between = &source[end..end + gap];
        if !between.contains('\n') && !pair[0].is_empty() && !pair[1].is_empty() {
            breaks.push(((pair[0].clone(), pair[1].clone()), between.to_owned()));
        }
        cursor = end + gap;
    }
    NOTES.with(|notes| {
        let mut notes = notes.borrow_mut();
        if notes.wraps.len() + breaks.len() > REMEMBERED_NOTES {
            notes.wraps.clear();
        }
        notes.wraps.extend(breaks);
    });
}

fn rect_of(area: Area) -> Rect {
    Rect {
        x: area.x,
        y: area.y,
        width: area.width,
        height: area.height,
    }
}

fn area_of(rectangle: Rect) -> Area {
    Area::new(rectangle.x, rectangle.y, rectangle.width, rectangle.height)
}

fn logical_area(rectangle: SceneRect) -> Area {
    let unit = SCENE_UNITS_PER_PIXEL;
    let x = rectangle.x.div_euclid(unit);
    let y = rectangle.y.div_euclid(unit);
    let right = (rectangle.x + rectangle.width + unit - 1).div_euclid(unit);
    let bottom = (rectangle.y + rectangle.height + unit - 1).div_euclid(unit);
    Area::new(x, y, right - x, bottom - y)
}

/// The text of a desktop composed as `background` — what it laid down and
/// its solids, front to back as the broker is handed them — under `scene` —
/// what it laid down and its solids, back to front as they were laid.
pub(super) fn assemble(
    state: &DesktopState,
    background: (&[Drawn], &[SolidSceneElement]),
    scene: (&[Drawn], &[SolidSceneElement]),
) -> ShownText {
    let mut shown = ShownText::default();
    if generation_state(state).locked() {
        return shown;
    }
    interleave(&mut shown, background.0, background.1.iter().rev());
    interleave(&mut shown, scene.0, scene.1.iter());
    shown.finish();
    NOTES.with(|notes| {
        let notes = notes.borrow();
        if !notes.wraps.is_empty() {
            shown.soft_wraps(|row, next| {
                notes.wraps.get(&(row.to_owned(), next.to_owned())).cloned()
            });
        }
    });
    shown
}

/// Record `drawn` into `shown` in the order it was laid down among `solids`,
/// each solid that claims the pointer covering what was laid down before it.
fn interleave<'a>(
    shown: &mut ShownText,
    drawn: &[Drawn],
    solids: impl Iterator<Item = &'a SolidSceneElement>,
) {
    let mut order: Vec<&Drawn> = drawn.iter().collect();
    order.sort_by_key(|drawn| drawn.solids);
    let mut solids = solids.enumerate().peekable();
    let cover = |shown: &mut ShownText, solid: &SolidSceneElement| {
        if solid.pointer_opaque {
            shown.cover(logical_area(solid.rectangle));
        }
    };
    for drawn in order {
        while let Some((_, solid)) = solids.next_if(|(index, _)| *index < drawn.solids) {
            cover(shown, solid);
        }
        match &drawn.what {
            Drawing::Line(line) => shown.record(line.clone()),
            Drawing::Cover(area) => shown.cover(*area),
            Drawing::Dialog { .. } => {}
        }
    }
    for (_, solid) in solids {
        cover(shown, solid);
    }
}

/// A composition is about to be built: the highlights it lays behind the
/// selected lines.
pub(super) fn begin_composing() {
    let highlights = SHELL_TEXT.with(|text| {
        let text = text.borrow();
        text.selection
            .highlights(text.held.as_ref().unwrap_or(&text.shown))
    });
    HIGHLIGHTS.with(|held| *held.borrow_mut() = highlights);
}

pub(super) fn has_active_selection() -> bool {
    HIGHLIGHTS.with(|highlights| !highlights.borrow().is_empty())
        || SHELL_TEXT.with(|text| {
            let text = text.borrow();
            text.held.is_some()
                || !text
                    .selection
                    .highlights(text.held.as_ref().unwrap_or(&text.shown))
                    .is_empty()
        })
}

/// What the highlights the next composition lays down are, as one number:
/// a composition kept between events is laid down again when they change.
pub(super) fn highlights_key() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    HIGHLIGHTS.with(|highlights| {
        for (line, range) in highlights.borrow().iter() {
            line.hash(&mut hasher);
            range.hash(&mut hasher);
        }
    });
    hasher.finish()
}

/// Checks whether newly composed `shown` may be displayed: while a selection press is held,
/// compositions altering a selected line wait for release, except private input or theme-authority
/// changes retire old art immediately.
/// Keeps the active selection intact until its matching release.
pub(super) fn composed(
    shown: ShownText,
    private_input: bool,
    access: &theme_access::Access,
) -> bool {
    SHELL_TEXT.with(|text| {
        let text = &mut *text.borrow_mut();
        if let Some(held) = &text.held {
            let can_publish = (private_input && !text.private_input)
                || (text.theme_access.is_some() && &text.theme_access != access)
                || text.selection.ranges(held).into_iter().all(|(index, _)| {
                    let key = held.lines()[index].key();
                    shown.lines().iter().any(|line| line.key() == key)
                });
            if can_publish {
                text.shown = shown;
            }
            return can_publish;
        }
        let before = std::mem::replace(&mut text.shown, shown);
        text.selection.follow(&before, &text.shown);
        true
    })
}

/// Marks `scene` as the currently displayed composition and promotes the last composed text and
/// private-surface state (`private_input`, `shell_private`, `status_only`, `client_private`).
pub(super) fn published(
    scene: u64,
    private_input: bool,
    shell_private: bool,
    status_only: bool,
    client_private: Option<Vec<Rect>>,
    access: theme_access::Access,
) {
    SHELL_TEXT.with(|text| {
        let mut text = text.borrow_mut();
        text.scene = Some(scene);
        text.private_input = private_input;
        text.shell_private = shell_private;
        text.status_only = status_only;
        text.client_private = client_private;
        text.theme_access = access;
    });
}

/// Where windows showing a SeedDesk card or a private field stand, as the
/// broker reports them now: nothing while none shows, and no area when the
/// broker could not say where, which counts as every display.
pub(super) fn client_private_areas(state: &DesktopState) -> Option<Vec<Rect>> {
    let geometry = &state.target_geometry;
    (geometry.caret_sensitive || geometry.host_card_shown).then(|| geometry.private_areas.clone())
}

/// Whether a window showing a SeedDesk card or a private field is known to
/// stand somewhere without the broker saying where, so every display counts
/// as reached by it.
pub(super) fn client_private_unplaced(state: &DesktopState) -> bool {
    client_private_areas(state).is_some_and(|areas| areas.is_empty())
}

/// Whether a window showing a SeedDesk card or a private field reaches
/// `area`, now or in the composition last published.
pub(super) fn client_private_reaches(state: &DesktopState, area: Rect) -> bool {
    let reaches = |areas: &[Rect]| {
        areas.is_empty()
            || areas.iter().any(|shown| {
                shown.x < area.right()
                    && shown.right() > area.x
                    && shown.y < area.bottom()
                    && shown.bottom() > area.y
            })
    };
    client_private_areas(state).is_some_and(|areas| reaches(&areas))
        || SHELL_TEXT.with(|text| {
            let text = text.borrow();
            text.scene == Some(state.scene_id)
                && text.client_private.as_deref().is_some_and(reaches)
        })
}

/// Whether a window showing a SeedDesk card or a private field reaches a
/// display `area` stands on, or `area` itself when it stands on none.
pub(super) fn client_private_reaches_display_of(state: &DesktopState, area: Rect) -> bool {
    let mut displays = state.outputs.iter().copied().filter(|display| {
        display.x < area.right()
            && display.right() > area.x
            && display.y < area.bottom()
            && display.bottom() > area.y
    });
    let first = displays.next();
    match first {
        Some(first) => std::iter::once(first)
            .chain(displays)
            .any(|display| client_private_reaches(state, display)),
        None => client_private_reaches(state, area),
    }
}

/// Whether the shell shows a private surface of its own in the composition
/// last published, which pauses its play on every display.
fn shell_private_shown(state: &DesktopState) -> bool {
    SHELL_TEXT.with(|text| {
        let text = text.borrow();
        text.shell_private && text.scene == Some(state.scene_id)
    })
}

/// Returns whether shell animations around `point` must pause for private input: on every display
/// for shell private surfaces, on reached displays for client cards/private fields, or anywhere if
/// `point` is off-display while any such window shows.
pub(super) fn private_input_shown_at(state: &DesktopState, point: Point) -> bool {
    if shell_private_shown(state) {
        return true;
    }
    match state
        .outputs
        .iter()
        .copied()
        .find(|output| output.contains(point))
    {
        Some(display) => client_private_reaches(state, display),
        None => private_input_shown(state),
    }
}

pub(super) fn only_status_shown(state: &DesktopState) -> bool {
    !state.target_geometry.caret_sensitive
        && !state.target_geometry.host_card_shown
        && SHELL_TEXT.with(|text| {
            let text = text.borrow();
            text.scene == Some(state.scene_id) && text.status_only
        })
}

/// Consult the scene which received the input, including while a new
/// candidate waits for a text selection to end.
pub(super) fn private_input_shown(state: &DesktopState) -> bool {
    if state.target_geometry.caret_sensitive || state.target_geometry.host_card_shown {
        return true;
    }
    SHELL_TEXT.with(|text| {
        let text = text.borrow();
        text.private_input && text.scene == Some(state.scene_id)
    })
}

/// Whether theme effects must pause now: always on an exclusive plane or
/// credential prompt, and on any private surface while an Asset Repository
/// theme is active. Built-in themes and Original keep running over cards,
/// private fields, the On-screen Keyboard, ordinary dialogs and notices.
pub(super) fn theme_effects_paused(state: &DesktopState) -> bool {
    if super::exclusive_or_auth(state) {
        return true;
    }
    super::active_theme_is_repository() && private_input_shown(state)
}

/// Whether theme effects around `point` must pause now: always on an exclusive
/// plane or credential prompt, and on a private surface reaching `point` while
/// an Asset Repository theme is active.
pub(super) fn theme_effects_paused_at(state: &DesktopState, point: Point) -> bool {
    if super::exclusive_or_auth(state) {
        return true;
    }
    super::active_theme_is_repository() && private_input_shown_at(state, point)
}

/// What `state` shows of the text the shell recorded: nothing when it shows
/// a composition the record is not of.
fn shown_in(state: &DesktopState) -> ShownText {
    SHELL_TEXT.with(|text| {
        let text = text.borrow();
        if text.scene == Some(state.scene_id) {
            text.shown.clone()
        } else {
            ShownText::default()
        }
    })
}

fn text_at(state: &DesktopState, point: Point) -> bool {
    SHELL_TEXT.with(|text| {
        let text = text.borrow();
        text.scene == Some(state.scene_id) && line_at(&text.shown, point).is_some()
    })
}

pub(super) fn holding() -> bool {
    SHELL_TEXT.with(|text| text.borrow().held.is_some())
}

#[cfg(test)]
pub(super) fn reset() {
    SHELL_TEXT.with(|text| *text.borrow_mut() = ShellText::default());
}

fn shell_owns_pointer(state: &DesktopState) -> bool {
    !generation_state(state).locked()
        && InteractionRoute::of(state).pointer() == InteractionOwner::Shell
}

/// The control the shell's own hit test presses at `point`, by its area, or
/// nothing where no control stands. A window's title bar, which a press
/// carries the window by, is one.
fn control_at(state: &mut DesktopState, point: Point) -> Option<Rect> {
    let pointer = state.pointer;
    state.set_pointer(point);
    // Labels inside controls (e.g. window title inside draggable title bar) resolve to the nearest
    // interactive ancestor while following visible Z-order so covering shell surfaces keep the
    // press.
    let found = shell_widget_inspection(state)
        .and_then(|inspection| {
            inspection
                .nodes
                .into_iter()
                .rev()
                .find(|node| node.interactive)
        })
        .and_then(|node| {
            node.region
                .spans
                .iter()
                .map(|span| logical_area(span.rectangle))
                .reduce(Area::union)
        })
        .map(rect_of);
    state.set_pointer(pointer);
    found
}

fn line_at(shown: &ShownText, point: Point) -> Option<usize> {
    shown.line_at(point.x as f32, point.y as f32)
}

/// What the shell shows now with its control text marked, as the shell's hit
/// test finds it: each line is a control's when the middle of it is.
fn classified(state: &mut DesktopState) -> ShownText {
    let mut shown = shown_in(state);
    let mut groups: Vec<Rect> = Vec::new();
    let middles: Vec<Point> = shown
        .lines()
        .iter()
        .map(|line| {
            let bounds = line.bounds();
            Point {
                x: f64::from(bounds.x) + f64::from(bounds.width) / 2.0,
                y: f64::from(bounds.y) + f64::from(bounds.height) / 2.0,
            }
        })
        .collect();
    let controls: Vec<Option<Rect>> = middles
        .into_iter()
        .map(|middle| control_at(state, middle))
        .collect();
    let mut index = 0;
    shown.mark_controls(|_| {
        let control = controls[index];
        index += 1;
        control.map(|area| {
            let group = groups
                .iter()
                .position(|known| *known == area)
                .unwrap_or_else(|| {
                    groups.push(area);
                    groups.len() - 1
                });
            group as u64 + 1
        })
    });
    shown
}

/// Intercepts shell pointer button events before shell policy runs, consuming Alt-presses on text,
/// their releases, and Copy-text menu presses/releases.
pub(super) fn before_button(
    state: &mut DesktopState,
    button: u32,
    pressed: bool,
    target_window: Option<u64>,
) -> Option<DesktopAction> {
    if let Some(answer) = copy_menu_button(state, button, pressed) {
        return Some(answer);
    }
    if pressed {
        SHELL_TEXT.with(|text| text.borrow_mut().pressing = None);
    }
    if button == SECONDARY_POINTER_BUTTON && pressed {
        if target_window.is_none() && shell_owns_pointer(state) {
            let before = generation_state(state);
            SHELL_TEXT.with(|text| text.borrow_mut().pressing = Some(before));
        }
        return None;
    }
    if button != PRIMARY_POINTER_BUTTON {
        return None;
    }
    if !pressed {
        let (released, delivered) = SHELL_TEXT.with(|text| {
            let text = &mut *text.borrow_mut();
            let Some(held) = text.held.take() else {
                return (false, false);
            };
            text.selection.release(&held);
            text.selection.follow(&held, &text.shown);
            (true, std::mem::take(&mut text.delivered))
        });
        // The shell had the press, so it has the release too; a press with
        // Alt was the selection's alone.
        return (released && !delivered).then_some(DesktopAction::None);
    }
    if target_window.is_some() || !shell_owns_pointer(state) {
        return None;
    }
    let point = state.pointer;
    if !text_at(state, point) {
        return None;
    }
    if !held_modifiers().alt {
        // Whether the press lands on a control is the shell as the person
        // saw it, before the press: a control the press takes away, such as
        // a panel's Close, leaves only stale text where it stood.
        if control_at(state, point).is_none() {
            let before = generation_state(state);
            SHELL_TEXT.with(|text| text.borrow_mut().pressing = Some(before));
        }
        return None;
    }
    let held = classified(state);
    start(held, point, true, false);
    Some(DesktopAction::None)
}

/// Handles a plain primary press after shell policy returned `action`: starts selection only if it
/// hit non-control text and left `GenerationState` unchanged; any other press ends the active
/// selection.
pub(super) fn after_press(
    state: &mut DesktopState,
    button: u32,
    action: &DesktopAction,
    target_window: Option<u64>,
) {
    if button != PRIMARY_POINTER_BUTTON || holding() {
        return;
    }
    let point = state.pointer;
    let selectable = unchanged_by_press(state)
        && *action == DesktopAction::None
        && target_window.is_none()
        && !gesture_held(state)
        && shell_owns_pointer(state)
        && text_at(state, point)
        && control_at(state, point).is_none();
    if !selectable {
        SHELL_TEXT.with(|text| text.borrow_mut().selection.clear());
        return;
    }
    let held = classified(state);
    start(held, point, false, true);
}

/// Whether the press [`before_button`] noted left the generation as it was:
/// a press that changed nothing asked for nothing to be drawn anew.
fn unchanged_by_press(state: &DesktopState) -> bool {
    let before = SHELL_TEXT.with(|text| text.borrow_mut().pressing.take());
    before.is_some_and(|before| {
        let after = generation_state(state);
        Rc::ptr_eq(&before, &after) || *before == *after
    })
}

/// Whether the press took hold of something for as long as the button stays
/// down: a window it carries or resizes, a bar button it drags.
fn gesture_held(state: &DesktopState) -> bool {
    let generation = generation_state(state);
    generation.drag.is_some()
        || generation.pending_drag.is_some()
        || generation.resize.is_some()
        || generation.bar_drag.is_some()
}

fn start(held: ShownText, point: Point, controls: bool, delivered: bool) {
    SHELL_TEXT.with(|text| {
        let text = &mut *text.borrow_mut();
        let taken = text.selection.press(
            &held,
            (point.x as f32, point.y as f32),
            controls,
            pointer_now(),
            CLICK_SLACK,
        );
        if taken {
            text.held = Some(held);
            text.delivered = delivered;
        }
    });
}

/// The pointer moved to where `state` says. Answers whether the selection
/// took the motion: while its press is held, the shell holds still.
pub(super) fn motion(state: &DesktopState) -> bool {
    let point = state.pointer;
    SHELL_TEXT.with(|text| {
        let text = &mut *text.borrow_mut();
        if let Some(menu) = text.menu.as_mut() {
            menu.lit = copy_menu_layout(state, menu)
                .and_then(|layout| menu_row_at(&layout, point).map(|_| ()))
                .is_some();
        }
        let Some(held) = &text.held else {
            return false;
        };
        text.selection
            .drag(held, (point.x as f32, point.y as f32), CLICK_SLACK);
        true
    })
}

/// The pointer's shape over the shell at `state`'s pointer, when it is the
/// text cursor: over text a press would select, or while selecting.
pub(super) fn cursor(state: &mut DesktopState) -> Option<PointerCursor> {
    if holding() {
        return Some(PointerCursor::Text);
    }
    if !shell_owns_pointer(state) {
        return None;
    }
    let point = state.pointer;
    if !text_at(state, point) {
        return None;
    }
    (held_modifiers().alt || control_at(state, point).is_none()).then_some(PointerCursor::Text)
}

/// A key for the shell's selection or its Copy text menu: Ctrl+C copies the
/// selection while there is one; Escape puts the menu away and Return copies
/// what it offers.
pub(super) fn key(key: KeyPress) -> Option<(DesktopAction, bool)> {
    if key.state != ShortcutKeyState::Pressed {
        return None;
    }
    let modifiers = key.modifiers;
    let menu = SHELL_TEXT.with(|text| text.borrow().menu.clone());
    if let Some(menu) = menu {
        if !modifiers.ctrl && !modifiers.alt && !modifiers.logo {
            match key.evdev_code {
                ESCAPE_EVDEV_CODE => {
                    close_copy_menu();
                    return Some((DesktopAction::None, true));
                }
                RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE => {
                    close_copy_menu();
                    return Some((copy_text_action(menu.text), true));
                }
                _ => {}
            }
        }
    }
    if key.evdev_code != COPY_EVDEV_CODE || !modifiers.ctrl || modifiers.alt || modifiers.logo {
        return None;
    }
    let copied = SHELL_TEXT.with(|text| {
        let text = text.borrow();
        text.selection
            .text(text.held.as_ref().unwrap_or(&text.shown))
    })?;
    Some((copy_text_action(copied), true))
}

#[cfg(test)]
pub(super) fn shown() -> ShownText {
    SHELL_TEXT.with(|text| text.borrow().shown.clone())
}

/// The text of the control at `state`'s pointer, as a copy takes it: every
/// line standing on that control, joined as a copy joins them.
fn control_text(state: &mut DesktopState) -> Option<String> {
    let point = state.pointer;
    let control = control_at(state, point)?;
    let mut shown = shown_in(state);
    let bounds = area_of(control);
    shown.mark_controls(|line| {
        let line = line.bounds();
        let middle = (line.x + line.width / 2, line.y + line.height / 2);
        (middle.0 >= bounds.x
            && middle.0 < bounds.right()
            && middle.1 >= bounds.y
            && middle.1 < bounds.bottom())
        .then_some(1)
    });
    shown.control_area(bounds, 1);
    shown.control_text_at(point.x as f32, point.y as f32)
}

/// A right press the shell answered by opening `opened` — whether it opened a
/// menu of its own there. On a control with text, that menu offers Copy text,
/// and where the press changed nothing the Copy text menu opens.
pub(super) fn after_secondary_press(
    state: &mut DesktopState,
    button: u32,
    opened: bool,
    target_window: Option<u64>,
) {
    if button != SECONDARY_POINTER_BUTTON || target_window.is_some() || !shell_owns_pointer(state) {
        return;
    }
    // A right press that opened anything but one of the shell's own menus,
    // such as the clock's settings, was the control's alone.
    let unchanged = unchanged_by_press(state);
    if !opened && !unchanged {
        return;
    }
    let point = state.pointer;
    let Some(copied) = control_text(state) else {
        return;
    };
    if opened {
        SHELL_TEXT.with(|text| text.borrow_mut().offer = Some((point, copied)));
        return;
    }
    let Some(output) = shell_outputs(state)
        .iter()
        .position(|output| output.rectangle.contains(point))
    else {
        return;
    };
    SHELL_TEXT.with(|text| {
        text.borrow_mut().menu = Some(CopyMenu {
            output,
            at: point,
            text: copied,
            lit: false,
            pressed: false,
        });
    });
}

pub(super) fn offered_at(at: Point) -> Option<String> {
    SHELL_TEXT.with(|text| {
        text.borrow()
            .offer
            .as_ref()
            .filter(|(offered, _)| *offered == at)
            .map(|(_, copied)| copied.clone())
    })
}

fn copy_menu_items() -> Vec<PanelItem<()>> {
    vec![PanelItem::Row {
        action: (),
        label: ui_static(COPY_TEXT_LABEL).to_owned(),
    }]
}

fn copy_menu_layout(state: &DesktopState, menu: &CopyMenu) -> Option<MenuPanel<()>> {
    let output = shell_outputs(state).get(menu.output).copied()?;
    hung_menu_layout(
        output,
        menu.at,
        &copy_menu_items(),
        BAR_MENU_MIN_WIDTH,
        BAR_MENU_MAX_WIDTH,
    )
}

pub(super) fn open_copy_menu(state: &DesktopState) -> Option<(usize, MenuPanel<()>, bool)> {
    let menu = SHELL_TEXT.with(|text| text.borrow().menu.clone())?;
    copy_menu_layout(state, &menu).map(|layout| (menu.output, layout, menu.lit))
}

pub(super) fn close_copy_menu() {
    SHELL_TEXT.with(|text| text.borrow_mut().menu = None);
}

/// A button while the Copy text menu is open: the menu's when it is on it,
/// copying when the row is pressed and let go; a press anywhere else puts the
/// menu away and then means what it would have meant.
fn copy_menu_button(state: &DesktopState, button: u32, pressed: bool) -> Option<DesktopAction> {
    let menu = SHELL_TEXT.with(|text| text.borrow().menu.clone())?;
    let layout = copy_menu_layout(state, &menu);
    let on_menu = layout
        .as_ref()
        .is_some_and(|layout| layout.panel.contains(state.pointer));
    let on_row = layout
        .as_ref()
        .is_some_and(|layout| menu_row_at(layout, state.pointer).is_some());
    if pressed {
        if !on_menu {
            close_copy_menu();
            return None;
        }
        SHELL_TEXT.with(|text| {
            if let Some(menu) = text.borrow_mut().menu.as_mut() {
                menu.pressed = on_row && button == PRIMARY_POINTER_BUTTON;
            }
        });
        return Some(DesktopAction::None);
    }
    if menu.pressed && button == PRIMARY_POINTER_BUTTON {
        if on_row {
            close_copy_menu();
            return Some(copy_text_action(menu.text));
        }
        SHELL_TEXT.with(|text| {
            if let Some(menu) = text.borrow_mut().menu.as_mut() {
                menu.pressed = false;
            }
        });
        return Some(DesktopAction::None);
    }
    on_menu.then_some(DesktopAction::None)
}
