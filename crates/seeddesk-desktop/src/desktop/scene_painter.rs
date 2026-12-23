//! Lowers skin drawing to scene solids/images: plain boxes emit legacy face+4-band solids
//! (preserving Original and high-contrast recoloring); uncut shaped boxes go to the broker via
//! PlacementSink (single display, within budget) or the non-overlapping ScenePrimitive plane.
//! Otherwise draws on CPU via scene_primitives::reference (rectangles, or images for busy frames).

use super::*;
use crate::scene_primitives::reference::{draw_shaped_box, RgbaCanvas};
use seeddesk_core::desktop_protocol::{
    BackdropBlur, BoxCorner, BoxFill, BoxShadow, BoxShape, ScenePresentation, ScenePrimitive,
    ShapedBox, MAX_BLUR_RADIUS, MAX_PLACEMENT_CLIPS, MAX_SCENE_PRESENTATIONS,
};
pub(super) use seeddesk_core::renderer_protocol::WindowChromePart;
use seeddesk_shell_paint::primitives::scene_within;
use seeddesk_ui::appearance::icon_set::ink::polygon_covers;
use seeddesk_ui::appearance::icon_set::{Design as IconDesign, Style as IconStyle};
use seeddesk_ui::appearance::skin::geometry::polygon_bounds;
use seeddesk_ui::appearance::skin::{
    Align, Area, Corner, Corners, Fill, Icon, Image, Painter, Part, Point, Shaped, Text,
};
use seeddesk_ui::appearance::theme::Color;
use std::collections::HashMap;

pub(super) use seeddesk_shell_paint::text_geometry::*;
/// Per-composition shaped-box cap, well under half of `MAX_SHAPED_BOXES` because visible and
/// capture scenes both submit them and the broker rejects declarations over the limit; excess falls
/// back to CPU.
pub(super) const SHAPED_BOX_BUDGET: usize = 384;

/// Max backdrops per composition: each costs 1-2 display-sized textures per display and overrunning
/// the broker's budget rejects the whole declaration; excess draws as tint.
pub(super) const BACKDROP_BUDGET: usize = 1;

/// The largest display, in device bytes, a backdrop is handed to the broker
/// on: a display-sized texture past this would leave too little of the
/// broker's per-display texture budget for the scene and the capture copy.
const BACKDROP_DISPLAY_BYTES: u64 = 32 * 1024 * 1024;

/// Max placed backdrops per display per composition: each costs a behind-art texture plus a
/// per-frame blurred copy; excess draws as tint.
pub(super) const PLACED_BACKDROPS_PER_DISPLAY: usize = 1;

/// Max placed backdrops across all displays, kept well inside `MAX_BACKDROP_REGIONS` across
/// visible, capture, and older-plane scenes combined.
const PLACED_BACKDROP_BUDGET: usize = 8;

/// What a skin's drawing claims the pointer with, on behalf of the surface
/// it draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Claim {
    /// Nothing: decoration inside a surface that claims the pointer itself.
    Nothing,
    /// The ground of the control alone, as a panel's plate does; its outline
    /// and marks stay transparent to the pointer.
    Ground,
    /// Everything it draws, as a title bar's strip, buttons and line do.
    Everything,
}

thread_local! {
    /// The primitives the composition being built hands the broker, while
    /// [`compose_scene_at`] is building one; nothing at any other time, so a
    /// surface drawn outside a composition lays every box down itself.
    static PRIMITIVES: RefCell<Option<Vec<ScenePrimitive>>> = const { RefCell::new(None) };
}

// Opt-in workload evidence, absent during ordinary painting. Areas are matched
// to the fixture's actual surface layouts, rather than inferred from colours.
#[cfg(test)]
thread_local! {
    static FALLBACK_AREAS: RefCell<Option<Vec<Area>>> = const { RefCell::new(None) };
    /// How many solids those boxes were laid down as.
    static FALLBACK_SOLIDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn trace_fallbacks() {
    FALLBACK_AREAS.with(|areas| *areas.borrow_mut() = Some(Vec::new()));
    FALLBACK_SOLIDS.with(|solids| solids.set(0));
}

#[cfg(test)]
pub(super) fn take_fallbacks() -> Vec<Area> {
    FALLBACK_AREAS.with(|areas| areas.borrow_mut().take().unwrap_or_default())
}

/// How many solids the boxes drawn on the processor since
/// [`trace_fallbacks`] were laid down as.
#[cfg(test)]
pub(super) fn take_fallback_solids() -> usize {
    FALLBACK_SOLIDS.with(|solids| solids.replace(0))
}

/// A box or backdrop a skin placed among a composition's solids: how many of
/// them stood below it when it was placed, what it is, the display it stands
/// on, and the rectangles it is cut to (none when it is drawn whole).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Placed<T> {
    pub(super) behind: usize,
    pub(super) value: T,
    pub(super) output: Rect,
    pub(super) clip: Vec<SceneRect>,
}

/// Solid run drawn by the broker at its own presentation (`present_run`): `from`..`to` count
/// back-to-front in the composition's solids list, whereas the protocol range fills front-to-back.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct PresentedRun {
    pub(super) from: usize,
    pub(super) to: usize,
    pub(super) value: ScenePresentation,
}

/// How much of a composition was drawn at some moment: its solids, and the
/// boxes and backdrops placed among them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Drawn {
    pub(super) solids: usize,
    pub(super) boxes: usize,
    pub(super) backdrops: usize,
}

/// What was drawn between two moments as `part` of `window`'s chrome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct WindowChromeRun {
    pub(super) window: u64,
    pub(super) part: WindowChromePart,
    pub(super) from: Drawn,
    pub(super) to: Drawn,
}

/// What was drawn between two moments as the panel bar of the output at `output`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PanelBarRun {
    pub(super) output: u32,
    pub(super) from: Drawn,
    pub(super) to: Drawn,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Placements {
    /// Which of the art is a window's chrome, in painter order and none
    /// overlapping, so whoever moves or bends the window finds it again.
    pub(super) chrome: Vec<WindowChromeRun>,
    /// Which of the art is an output's panel bar, likewise, so a theme's
    /// decoration of its spare room is drawn at the bar's own depth.
    pub(super) bars: Vec<PanelBarRun>,
    pub(super) boxes: Vec<Placed<ShapedBox>>,
    pub(super) backdrops: Vec<Placed<BackdropBlur>>,
    pub(super) presentations: Vec<PresentedRun>,
    /// Where the run being drawn to be presented apart began, while one is:
    /// nothing placed in it may blur what stands behind it, because the
    /// broker draws the run in a texture of its own.
    run_from: Option<usize>,
    /// How many solids stood below the end of the last backdrop's tint, and
    /// that tint, so a veil laid in pieces with nothing between them blurs as
    /// one backdrop.
    joins_at: Option<(usize, [u8; 4])>,
    /// Whether boxes stay among the solids: over a desktop picture the broker
    /// holds, only backdrops are placed.
    backdrops_only: bool,
}

struct PlacementState {
    owner: usize,
    placed: Placements,
}
thread_local! {
    static PLACEMENTS: RefCell<Option<PlacementState>> = const { RefCell::new(None) };
    static CLIPPED_ART: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether a run on its way may be presented apart; false while a
    /// composition is drawn again because the broker's textures would not
    /// hold its presented runs ([`UnpresentedScope`]).
    static PRESENTING: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// Every surface on its way drawn as the shell's own moved solids, as before
/// runs could be presented apart, for as long as this is held.
pub(super) struct UnpresentedScope {
    outer: bool,
}
impl UnpresentedScope {
    pub(super) fn enter() -> Self {
        Self {
            outer: PRESENTING.with(|held| held.replace(false)),
        }
    }
}
impl Drop for UnpresentedScope {
    fn drop(&mut self) {
        PRESENTING.with(|held| held.set(self.outer));
    }
}

/// Whether a run drawn into `solids` from here on may be presented apart:
/// the composition is placing among these very solids, over the live
/// desktop, has room for another run, and has not given presenting up.
#[allow(clippy::ptr_arg)] // The Vec object's identity anchors insertion indices.
pub(super) fn presents_runs(solids: &Vec<SolidSceneElement>) -> bool {
    let anchor = std::ptr::from_ref(solids) as usize;
    PRESENTING.with(std::cell::Cell::get)
        && !CLIPPED_ART.with(std::cell::Cell::get)
        && PLACEMENTS.with(|held| {
            held.borrow().as_ref().is_some_and(|state| {
                state.owner == anchor
                    && !state.placed.backdrops_only
                    && state.placed.presentations.len() < MAX_SCENE_PRESENTATIONS
            })
        })
}

/// What `solids` holds now, if boxes are placed among these very solids.
#[allow(clippy::ptr_arg)] // The Vec object's identity anchors insertion indices.
pub(super) fn drawn_so_far(solids: &Vec<SolidSceneElement>) -> Option<Drawn> {
    let anchor = std::ptr::from_ref(solids) as usize;
    PLACEMENTS.with(|held| {
        held.borrow()
            .as_ref()
            .filter(|state| state.owner == anchor)
            .map(|state| Drawn {
                solids: solids.len(),
                boxes: state.placed.boxes.len(),
                backdrops: state.placed.backdrops.len(),
            })
    })
}

/// Names all `solids` took in since `from` as `part` of `window`'s chrome.
#[allow(clippy::ptr_arg)] // The Vec object's identity anchors insertion indices.
pub(super) fn claim_window_chrome(
    solids: &Vec<SolidSceneElement>,
    from: Option<Drawn>,
    window: u64,
    part: WindowChromePart,
) {
    let Some((from, to)) = from
        .zip(drawn_so_far(solids))
        .filter(|(from, to)| from != to)
    else {
        return;
    };
    PLACEMENTS.with(|held| {
        if let Some(state) = held.borrow_mut().as_mut() {
            state.placed.chrome.push(WindowChromeRun {
                window,
                part,
                from,
                to,
            });
        }
    });
}

/// Names all `solids` took in since `from` as the panel bar of the output at `output`.
#[allow(clippy::ptr_arg)] // The Vec object's identity anchors insertion indices.
pub(super) fn claim_panel_bar(solids: &Vec<SolidSceneElement>, from: Option<Drawn>, output: u32) {
    let Some((from, to)) = from
        .zip(drawn_so_far(solids))
        .filter(|(from, to)| from != to)
    else {
        return;
    };
    PLACEMENTS.with(|held| {
        if let Some(state) = held.borrow_mut().as_mut() {
            state.placed.bars.push(PanelBarRun { output, from, to });
        }
    });
}

/// Starts a run to present apart at `from` in `solids`: until it ends
/// ([`present_run`], [`abandon_run`]), a veil drawn in it lays its tint
/// rather than placing a backdrop, which the broker could not blur inside
/// the run's own texture.
#[allow(clippy::ptr_arg)] // The Vec object's identity anchors insertion indices.
pub(super) fn open_run(solids: &Vec<SolidSceneElement>, from: usize) {
    let anchor = std::ptr::from_ref(solids) as usize;
    PLACEMENTS.with(|held| {
        if let Some(state) = held
            .borrow_mut()
            .as_mut()
            .filter(|state| state.owner == anchor)
        {
            state.placed.run_from = Some(from);
        }
    });
}

/// Ends the run [`open_run`] started without presenting anything.
#[allow(clippy::ptr_arg)] // The Vec object's identity anchors insertion indices.
pub(super) fn abandon_run(solids: &Vec<SolidSceneElement>) {
    let anchor = std::ptr::from_ref(solids) as usize;
    PLACEMENTS.with(|held| {
        if let Some(state) = held
            .borrow_mut()
            .as_mut()
            .filter(|state| state.owner == anchor)
        {
            state.placed.run_from = None;
        }
    });
}

/// Hands the broker the solids `solids` holds from `from` on, which the
/// caller drew between two minimum-alpha markers, to draw at `value`. A run
/// that follows the one before it with nothing between them and moves just
/// as it does — notifications arriving together — joins it, so they cost
/// the broker's textures one run.
#[allow(clippy::ptr_arg)] // The Vec object's identity anchors insertion indices.
pub(super) fn present_run(solids: &Vec<SolidSceneElement>, from: usize, value: ScenePresentation) {
    let anchor = std::ptr::from_ref(solids) as usize;
    // The pivot of a run that is not scaled moves nothing.
    let moves_alike = |one: &ScenePresentation, other: &ScenePresentation| {
        one.opacity == other.opacity
            && one.scale == other.scale
            && one.translation == other.translation
            && one.track == other.track
            && one.effect == other.effect
            && ((one.scale == [1000, 1000]
                && one.track.as_ref().is_none_or(|track| {
                    track
                        .samples
                        .iter()
                        .all(|sample| sample.scale == [1000, 1000])
                }))
                || one.pivot == other.pivot)
    };
    PLACEMENTS.with(|held| {
        if let Some(state) = held
            .borrow_mut()
            .as_mut()
            .filter(|state| state.owner == anchor)
        {
            state.placed.run_from = None;
            state.placed.joins_at = None;
            let to = solids.len();
            match state.placed.presentations.last_mut() {
                Some(last) if last.to == from && moves_alike(&last.value, &value) => last.to = to,
                _ => state
                    .placed
                    .presentations
                    .push(PresentedRun { from, to, value }),
            }
        }
    });
}

/// Art that a caller clips after painting must remain in its solid list.
/// Otherwise the later clip cannot cut a box or rebase its insertion index.
pub(super) struct ClippedSkinScope {
    outer: bool,
}
impl ClippedSkinScope {
    pub(super) fn enter() -> Self {
        Self {
            outer: CLIPPED_ART.with(|held| held.replace(true)),
        }
    }
}
impl Drop for ClippedSkinScope {
    fn drop(&mut self) {
        CLIPPED_ART.with(|held| held.set(self.outer));
    }
}

thread_local! {
    /// How much the composition being drawn leaves the chrome of windows on
    /// their way ([`MovingChromeRung`]).
    static MOVING_CHROME: std::cell::Cell<MovingChrome> =
        const { std::cell::Cell::new(MovingChrome::Whole) };
    static IN_MOVING_CHROME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static MOVING_CHROME_DRAWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) struct MovingChromeRung {
    outer: MovingChrome,
}
impl MovingChromeRung {
    pub(super) fn enter(rung: MovingChrome) -> Self {
        Self {
            outer: MOVING_CHROME.with(|held| held.replace(rung)),
        }
    }
}
impl Drop for MovingChromeRung {
    fn drop(&mut self) {
        MOVING_CHROME.with(|held| held.set(self.outer));
    }
}

/// The chrome of a window on its way being drawn as solids that are moved
/// afterwards: its art stays among the solids ([`ClippedSkinScope`]), without
/// its glow where the composition gave that up.
pub(super) struct MovingChromeScope {
    outer: bool,
    _clipped: ClippedSkinScope,
}
impl MovingChromeScope {
    pub(super) fn enter() -> Self {
        MOVING_CHROME_DRAWN.with(|drawn| drawn.set(true));
        Self {
            outer: IN_MOVING_CHROME.with(|held| held.replace(true)),
            _clipped: ClippedSkinScope::enter(),
        }
    }
}
impl Drop for MovingChromeScope {
    fn drop(&mut self) {
        IN_MOVING_CHROME.with(|held| held.set(self.outer));
    }
}

pub(super) fn moving_chrome_gave_up_its_glow() -> bool {
    IN_MOVING_CHROME.with(std::cell::Cell::get) && !MOVING_CHROME.with(std::cell::Cell::get).glows()
}

pub(super) fn forget_moving_chrome() {
    MOVING_CHROME_DRAWN.with(|drawn| drawn.set(false));
}

pub(super) fn moving_chrome_was_drawn() -> bool {
    MOVING_CHROME_DRAWN.with(std::cell::Cell::get)
}

/// Anchors insertion indices to the composition's actual solid vector. Local
/// temporary lists cannot accidentally insert a box into another list.
pub(super) struct PlacementSink {
    outer: Option<PlacementState>,
}
impl PlacementSink {
    #[allow(clippy::ptr_arg)] // The Vec object's identity anchors insertion indices.
    pub(super) fn open(solids: &Vec<SolidSceneElement>) -> Self {
        Self::resume(solids, Placements::default())
    }

    /// Opens the sink again over a composition's solids with what was placed
    /// among them so far, which counts against the same budgets.
    #[allow(clippy::ptr_arg)] // The Vec object's identity anchors insertion indices.
    pub(super) fn resume(solids: &Vec<SolidSceneElement>, placed: Placements) -> Self {
        Self {
            outer: PLACEMENTS.with(|held| {
                held.borrow_mut().replace(PlacementState {
                    owner: std::ptr::from_ref(solids) as usize,
                    placed,
                })
            }),
        }
    }

    /// Opens the sink over the art drawn on a desktop picture the broker is
    /// holding, which takes backdrops alone: they blur that picture as they
    /// would the live desktop, and every box stays among the solids.
    #[allow(clippy::ptr_arg)] // The Vec object's identity anchors insertion indices.
    pub(super) fn over_held_picture(solids: &Vec<SolidSceneElement>) -> Self {
        Self::resume(
            solids,
            Placements {
                backdrops_only: true,
                ..Placements::default()
            },
        )
    }

    pub(super) fn close(self) -> Placements {
        PLACEMENTS.with(|held| {
            held.borrow_mut()
                .take()
                .map_or_else(Placements::default, |state| state.placed)
        })
    }
}
impl Drop for PlacementSink {
    fn drop(&mut self) {
        PLACEMENTS.with(|held| *held.borrow_mut() = self.outer.take());
    }
}

/// Paints among `solids` and keeps it only if `kept` accepts how many solids it came to. What is
/// refused is taken back whole: the solids, and everything a sink over these very solids placed
/// among them, which would otherwise stand behind solids no longer there.
pub(super) fn paint_if_kept(
    solids: &mut Vec<SolidSceneElement>,
    paint: impl FnOnce(&mut Vec<SolidSceneElement>),
    kept: impl FnOnce(usize) -> bool,
) -> bool {
    let anchor = std::ptr::from_ref(solids) as usize;
    let before = solids.len();
    let placed = PLACEMENTS.with(|held| {
        held.borrow()
            .as_ref()
            .filter(|state| state.owner == anchor)
            .map(|state| state.placed.clone())
    });
    paint(solids);
    if kept(solids.len() - before) {
        return true;
    }
    solids.truncate(before);
    if let Some(placed) = placed {
        PLACEMENTS.with(|held| {
            if let Some(state) = held.borrow_mut().as_mut() {
                state.placed = placed;
            }
        });
    }
    false
}

pub(super) struct PrimitiveSink {
    outer: Option<Vec<ScenePrimitive>>,
}

impl PrimitiveSink {
    pub(super) fn open() -> Self {
        #[cfg(test)]
        FALLBACK_AREAS.with(|areas| {
            if let Some(areas) = areas.borrow_mut().as_mut() {
                areas.clear();
            }
        });
        Self {
            outer: PRIMITIVES.with(|held| held.borrow_mut().replace(Vec::new())),
        }
    }

    pub(super) fn close(self) -> Vec<ScenePrimitive> {
        PRIMITIVES
            .with(|held| held.borrow_mut().take())
            .unwrap_or_default()
    }
}

impl Drop for PrimitiveSink {
    fn drop(&mut self) {
        let outer = self.outer.take();
        PRIMITIVES.with(|held| *held.borrow_mut() = outer);
    }
}

fn held_primitives(kind: impl Fn(&ScenePrimitive) -> bool) -> Option<usize> {
    PRIMITIVES.with(|held| {
        held.borrow().as_ref().map(|primitives| {
            primitives
                .iter()
                .filter(|primitive| kind(primitive))
                .count()
        })
    })
}

fn hand_over(primitives: impl IntoIterator<Item = ScenePrimitive>) {
    PRIMITIVES.with(|held| {
        if let Some(held) = held.borrow_mut().as_mut() {
            held.extend(primitives);
        }
    });
}

pub(super) struct ScenePainter<'a> {
    solids: &'a mut Vec<SolidSceneElement>,
    rasters: Option<&'a mut Vec<PendingRasterSceneElement>>,
    /// Whether this painter may hand the broker primitives: it sees every
    /// image composed under it, and a composition is open.
    lifts: bool,
    images: bool,
    grid: OutputGrid,
    claim: Claim,
    part: Part,
    clip: Option<&'a [Rect]>,
    /// Whether a plain box's outline is laid as a plate of the edge's colour
    /// with the face laid inside it, rather than as four bands over the face.
    edge_under_face: bool,
    /// What no shadow or glow may fall on ([`Painter::cast_outside`]).
    spared: Option<Area>,
    /// Whether what is worked out here is cut to the clip as well, down to
    /// the scene's own units.
    exact: bool,
}

impl<'a> ScenePainter<'a> {
    /// A painter over a surface that composes solid rectangles alone. It
    /// cannot see the images composed under it, so it can only hand over boxes
    /// while its vector is anchored by the active placement sink.
    pub(super) fn solids(solids: &'a mut Vec<SolidSceneElement>, grid: OutputGrid) -> Self {
        Self {
            solids,
            rasters: None,
            lifts: false,
            images: false,
            grid,
            claim: Claim::Nothing,
            part: Part::Ground,
            clip: None,
            edge_under_face: false,
            spared: None,
            exact: false,
        }
    }

    pub(super) fn layers(layers: &'a mut SceneLayers<'_>, grid: OutputGrid) -> Self {
        Self {
            solids: &mut *layers.solids,
            rasters: Some(&mut *layers.rasters),
            lifts: held_primitives(|_| false).is_some(),
            images: layers.images,
            grid,
            claim: Claim::Nothing,
            part: Part::Ground,
            clip: None,
            edge_under_face: false,
            spared: None,
            exact: false,
        }
    }

    pub(super) fn claiming(mut self, claim: Claim) -> Self {
        self.claim = claim;
        self
    }

    /// Emits plain-box outlines as an edge-colored plate with the face inside (2 rects instead of
    /// 5), matching legacy lock screen and session prompt scenes.
    pub(super) fn edge_under_face(mut self) -> Self {
        self.edge_under_face = true;
        self
    }

    /// The same painter, cutting every rectangle it lays down to `clip` —
    /// the displays, for a ring that may cross a screen's edge, or the
    /// visible spans of a clipped surface. Placed boxes carry that cut to the
    /// broker within [`MAX_PLACEMENT_CLIPS`]; the older plane cannot be cut.
    pub(super) fn clipped_to(mut self, clip: &'a [Rect]) -> Self {
        self.clip = Some(clip);
        self
    }

    /// Whether `self.clip` leaves nothing of `extent` anywhere.
    fn clipped_out(&self, extent: SceneRect) -> bool {
        self.clip.is_some_and(|clip| {
            clip.iter().all(|rectangle| {
                SceneRect::from_logical(*rectangle)
                    .intersection(extent)
                    .is_none()
            })
        })
    }

    /// Draws a box that casts something with `spared` cut out of everything
    /// it may be drawn on.
    fn shaped_around(&mut self, shaped: &Shaped, spared: Area) {
        let output = self.grid.output;
        let clip = self.clip.unwrap_or(std::slice::from_ref(&output));
        let mut around: Vec<Rect> = Vec::new();
        for (index, shown) in clip.iter().enumerate() {
            // The displays a ring is cut to name a mirrored one twice.
            if !clip[..index].contains(shown) {
                around.extend(rest_of(*shown, rect_of(spared)));
            }
        }
        ScenePainter {
            solids: &mut *self.solids,
            rasters: None,
            lifts: false,
            images: false,
            clip: Some(&around),
            spared: None,
            exact: true,
            ..*self
        }
        .shaped(shaped);
    }

    fn claims(&self) -> bool {
        match self.claim {
            Claim::Nothing => false,
            Claim::Ground => self.part == Part::Ground,
            Claim::Everything => true,
        }
    }

    fn push(&mut self, rectangle: Rect, rgba: [u8; 4], pointer_opaque: bool) {
        match self.clip {
            Some(clip) => push_clipped(self.solids, rectangle, rgba, pointer_opaque, clip),
            None => push_solid(self.solids, rectangle, rgba, pointer_opaque),
        }
    }

    /// Lays a face down, or — for one nobody could see that still claims the
    /// pointer — the invisible claim, since the broker refuses an element
    /// that draws nothing.
    fn face(&mut self, area: Area, color: Color, claims: bool) {
        if color.alpha() > 0 {
            self.push(rect_of(area), color.premultiplied(), claims);
        } else if claims {
            self.push(rect_of(area), POINTER_CLAIM_RGBA, true);
        }
    }

    fn plain(&mut self, shaped: &Shaped) {
        let Some(face) = shaped.fill.solid() else {
            return;
        };
        let claims = self.claims();
        if let (true, Some(edge)) = (self.edge_under_face, shaped.edge) {
            let width = edge.width as i32;
            self.face(shaped.area, edge.color, claims);
            let inside = shaped.area.inset(width);
            if !inside.is_empty() {
                self.face(inside, face, claims);
            }
            return;
        }
        self.face(shaped.area, face, claims);
        let Some(edge) = shaped.edge else {
            return;
        };
        let width = edge.width as i32;
        if width <= 0 || edge.color.alpha() == 0 {
            return;
        }
        let part = std::mem::replace(&mut self.part, Part::Edge);
        let claims = self.claims();
        for band in shaped.area.edges(width) {
            self.push(rect_of(band), edge.color.premultiplied(), claims);
        }
        self.part = part;
    }

    /// Returns `Some([])` when unclipped or inside one clip, `Some(pieces)` for disjoint clipped
    /// pieces, or `None` when empty or exceeding the broker's placement-cut limit.
    fn cut(&self, extent: SceneRect) -> Option<Vec<SceneRect>> {
        let Some(clip) = self.clip else {
            return Some(Vec::new());
        };
        if extent.fits(self.grid.output) && clip.iter().any(|rectangle| extent.fits(*rectangle)) {
            return Some(Vec::new());
        }
        let output = SceneRect::from_logical(self.grid.output);
        let mut pieces: Vec<SceneRect> = Vec::new();
        for (index, rectangle) in clip.iter().enumerate() {
            // The displays a ring is cut to name a mirrored one twice.
            if clip[..index].contains(rectangle) {
                continue;
            }
            if let Some(piece) = SceneRect::from_logical(*rectangle)
                .intersection(extent)
                .and_then(|piece| piece.intersection(output))
            {
                if pieces.iter().any(|other| other.overlaps(piece)) {
                    return None;
                }
                pieces.push(piece);
            }
        }
        (!pieces.is_empty() && pieces.len() <= MAX_PLACEMENT_CLIPS).then_some(pieces)
    }

    /// Emits a nearly invisible solid separating prior paint from a placement (claiming the pointer
    /// if `claims`), clipped like the placement and anchored even if the cut leaves `area` empty.
    fn marker(&mut self, area: SceneRect, claims: bool, cut: &[SceneRect]) {
        if cut.is_empty() {
            self.solids.push(SolidSceneElement {
                rectangle: area,
                rgba: POINTER_CLAIM_RGBA,
                pointer_opaque: claims,
            });
            return;
        }
        let before = self.solids.len();
        for piece in cut {
            if let Some(rectangle) = area.intersection(*piece) {
                self.solids.push(SolidSceneElement {
                    rectangle,
                    rgba: POINTER_CLAIM_RGBA,
                    pointer_opaque: claims,
                });
            }
        }
        if self.solids.len() == before {
            self.solids.push(SolidSceneElement {
                rectangle: cut[0],
                rgba: POINTER_CLAIM_RGBA,
                pointer_opaque: false,
            });
        }
    }

    fn lift(&mut self, shaped: &Shaped) -> bool {
        if CLIPPED_ART.with(|held| held.get()) {
            return false;
        }
        let Some(cut) = self.cut(drawn_extent(shaped)) else {
            return false;
        };
        let anchor = std::ptr::from_ref(&*self.solids) as usize;
        let boxes = shaped_boxes(shaped);
        let output = self.grid.output;
        let inserted = PLACEMENTS.with(|held| {
            let mut held = held.borrow_mut();
            let Some(placement) = held.as_mut().filter(|state| state.owner == anchor) else {
                return false;
            };
            // A box drawn whole stands on one display; a cut one is drawn on
            // the display its pieces are on, wherever it reaches past it.
            if placement.placed.backdrops_only
                || boxes.is_empty()
                || placement.placed.boxes.len()
                    + boxes.len()
                    + held_primitives(|p| matches!(p, ScenePrimitive::Box(_))).unwrap_or(0)
                    > SHAPED_BOX_BUDGET
                || !boxes
                    .iter()
                    .all(|b| b.shape.validate_placed(&cut, &[output]).is_ok())
            {
                return false;
            }
            // Separate this operation from preceding rasters. At the next slot
            // the box lies below later rasters, in the painter's exact order.
            let claims = self.claims();
            self.marker(SceneRect::from_logical(rect_of(shaped.area)), claims, &cut);
            let insertion = self.solids.len();
            placement
                .placed
                .boxes
                .extend(boxes.iter().cloned().map(|value| Placed {
                    behind: insertion,
                    value,
                    output,
                    clip: cut.clone(),
                }));
            placement.placed.joins_at = None;
            true
        });
        if inserted {
            return true;
        }
        // A temporary vector cannot see boxes already placed in the outer
        // composition. Lowering it onto the older plane could invert their
        // order even when its own solids and rasters do not overlap.
        if PLACEMENTS.with(|held| held.borrow().is_some()) {
            return false;
        }
        // The older plane cuts nothing.
        if !self.lifts || !cut.is_empty() {
            return false;
        }
        let Some(boxes_held) =
            held_primitives(|primitive| matches!(primitive, ScenePrimitive::Box(_)))
        else {
            return false;
        };
        let boxes = shaped_boxes(shaped);
        if boxes.is_empty()
            || boxes_held
                + boxes.len()
                + PLACEMENTS.with(|held| {
                    held.borrow()
                        .as_ref()
                        .map_or(0, |state| state.placed.boxes.len())
                })
                > SHAPED_BOX_BUDGET
        {
            return false;
        }
        if !boxes
            .iter()
            .all(|value| value.shape.rectangle.fits(self.grid.output))
        {
            return false;
        }
        if self.art_meets(drawn_extent(shaped)) {
            return false;
        }
        if self.claims() {
            self.push(rect_of(shaped.area), POINTER_CLAIM_RGBA, true);
        }
        hand_over(boxes.into_iter().map(ScenePrimitive::Box));
        true
    }

    fn art_meets(&self, extent: SceneRect) -> bool {
        let meets = |rectangle: SceneRect| {
            i64::from(rectangle.x) < extent.right()
                && i64::from(extent.x) < rectangle.right()
                && i64::from(rectangle.y) < extent.bottom()
                && i64::from(extent.y) < rectangle.bottom()
        };
        self.solids
            .iter()
            .any(|solid| solid.rgba[3] > 0 && meets(solid.rectangle))
            || self
                .rasters
                .as_deref()
                .is_some_and(|rasters| rasters.iter().any(|raster| meets(raster.rectangle)))
    }

    fn drawn_here(&mut self, shaped: &Shaped) {
        #[cfg(test)]
        let traced = FALLBACK_AREAS.with(|areas| {
            let mut areas = areas.borrow_mut();
            let traced = areas.is_some();
            if let Some(areas) = areas.as_mut() {
                areas.push(shaped.area);
            }
            traced
        });
        #[cfg(test)]
        let before = self.solids.len();
        if self.claims() {
            self.push(rect_of(shaped.area), POINTER_CLAIM_RGBA, true);
        }
        let images = self.images && self.rasters.is_some();
        let art = processor_art(shaped, self.grid, images);
        let mut whole = Vec::new();
        for run in &art.runs {
            push_device_run(
                if self.exact {
                    &mut whole
                } else {
                    &mut *self.solids
                },
                self.grid,
                run.x,
                run.y,
                run.width,
                run.height,
                run.sample,
            );
        }
        for solid in whole {
            for shown in self.clip.unwrap_or_default() {
                if let Some(rectangle) = scene_within(solid.rectangle, *shown) {
                    self.solids.push(SolidSceneElement {
                        rectangle,
                        ..solid.clone()
                    });
                }
            }
        }
        #[cfg(test)]
        if traced {
            let laid = self.solids.len() - before;
            FALLBACK_SOLIDS.with(|solids| solids.set(solids.get() + laid));
        }
        if let Some(rasters) = self.rasters.as_deref_mut() {
            for (x, y, image) in &art.images {
                let rectangle = self.grid.device_rect(
                    *x,
                    *y,
                    i32::try_from(image.width).expect("a bounded tile fits i32"),
                    i32::try_from(image.height).expect("a bounded tile fits i32"),
                );
                if rectangle.fits(self.grid.output) {
                    rasters.push(PendingRasterSceneElement::new(
                        self.solids.len(),
                        rectangle,
                        Arc::clone(image),
                        false,
                    ));
                }
            }
        }
    }

    /// Lays down the pixels `covers` covers inside a box of device pixels, smoothed along its
    /// sides, on this display and inside the clip alone.
    fn covered(
        &mut self,
        (left, top, right, bottom): (i32, i32, i32, i32),
        color: Color,
        covers: impl Fn(f32, f32) -> bool,
    ) {
        let output = self.grid.output;
        let clip = self.clip.unwrap_or(std::slice::from_ref(&output));
        let side =
            |of: fn(&Rect) -> i32, pick: fn(i32, i32) -> i32| clip.iter().map(of).reduce(pick);
        let (Some(x), Some(y), Some(end), Some(foot)) = (
            side(|rect| rect.x, i32::min),
            side(|rect| rect.y, i32::min),
            side(|rect| rect.right(), i32::max),
            side(|rect| rect.bottom(), i32::max),
        ) else {
            return;
        };
        // A clip's side may fall inside a device pixel, so one more is measured around it.
        let bounds = (
            left.max(0)
                .max(self.grid.device_x(x.max(output.x)).saturating_sub(1)),
            top.max(0)
                .max(self.grid.device_y(y.max(output.y)).saturating_sub(1)),
            right.min(
                self.grid
                    .device_x(end.min(output.right()))
                    .saturating_add(1),
            ),
            bottom.min(
                self.grid
                    .device_y(foot.min(output.bottom()))
                    .saturating_add(1),
            ),
        );
        if color.alpha() == 0 || bounds.0 >= bounds.2 || bounds.1 >= bounds.3 {
            return;
        }
        let mut whole = Vec::new();
        for run in coverage_runs(bounds.0, bounds.1, bounds.2, bounds.3, covers) {
            let alpha = (u16::from(color.alpha()) * u16::from(run.sample) + 127) / 255;
            let Ok(alpha @ 1..) = u8::try_from(alpha) else {
                continue;
            };
            let rgba = color.with_alpha(alpha).premultiplied();
            let solids = if self.clip.is_some() {
                &mut whole
            } else {
                &mut *self.solids
            };
            push_device_run(solids, self.grid, run.x, run.y, run.width, run.height, rgba);
        }
        for solid in whole {
            for (index, shown) in clip.iter().enumerate() {
                // The displays a ring is cut to name a mirrored one twice.
                if clip[..index].contains(shown) {
                    continue;
                }
                if let Some(rectangle) = scene_within(solid.rectangle, *shown) {
                    self.solids.push(SolidSceneElement {
                        rectangle,
                        ..solid.clone()
                    });
                }
            }
        }
    }

    fn device_box(&self, area: Area) -> (i32, i32, i32, i32) {
        (
            self.grid.device_x(area.x),
            self.grid.device_y(area.y),
            self.grid.device_x(area.right()),
            self.grid.device_y(area.bottom()),
        )
    }
}

impl Painter for ScenePainter<'_> {
    fn part(&mut self, part: Part) {
        self.part = part;
    }

    fn cast_outside(&mut self, inner: Option<Area>) {
        self.spared = inner;
    }

    fn settle(
        &mut self,
        kind: seeddesk_ui::appearance::skin::Kind,
        area: Area,
        look: &seeddesk_ui::appearance::skin::Look,
        state: seeddesk_ui::appearance::skin::State,
    ) -> seeddesk_ui::appearance::skin::Look {
        settle_shell_face(kind, area, look, state)
    }

    fn fill(&mut self, area: Area, color: Color) {
        let claims = self.claims();
        self.face(area, color, claims);
    }

    fn shaped(&mut self, shaped: &Shaped) {
        let shaped = if seeddesk_ui::appearance::high_contrast() {
            flattened(shaped)
        } else {
            *shaped
        };
        if let (Some(spared), true) = (self.spared, shaped.glow.is_some()) {
            self.shaped_around(&shaped, spared);
            return;
        }
        // A plain box is laid down exactly as the shell always laid one down,
        // empty or not; only a shaped one needs room to be shaped in.
        if shaped.is_plain() {
            self.plain(&shaped);
        } else if !shaped.area.is_empty()
            && !self.clipped_out(drawn_extent(&shaped))
            && !self.lift(&shaped)
        {
            self.drawn_here(&shaped);
        }
    }

    fn stroke(&mut self, from: Point, to: Point, width: f32, color: Color) {
        if ![from.x, from.y, to.x, to.y, width]
            .iter()
            .all(|value| value.is_finite())
        {
            return;
        }
        if from.x == to.x || from.y == to.y {
            let thickness = width.round().max(1.0);
            let half = thickness / 2.0;
            let (left, right) = (from.x.min(to.x), from.x.max(to.x));
            let (top, bottom) = (from.y.min(to.y), from.y.max(to.y));
            let area = if from.y == to.y {
                Area::new(
                    left.round() as i32,
                    (top - half).round() as i32,
                    (right - left).round() as i32,
                    thickness as i32,
                )
            } else {
                Area::new(
                    (left - half).round() as i32,
                    top.round() as i32,
                    thickness as i32,
                    (bottom - top).round() as i32,
                )
            };
            self.fill(area, color);
            return;
        }
        // Device pixels count from the display's own corner.
        let scale = self.grid.scale();
        let origin = self.grid.output;
        let device = |point: Point| {
            (
                (point.x - origin.x as f32) * scale,
                (point.y - origin.y as f32) * scale,
            )
        };
        let (start, end) = (device(from), device(to));
        let half = width * scale / 2.0;
        let reach = (half.ceil() as i32).saturating_add(1);
        let bounds = (
            (start.0.min(end.0).floor() as i32).saturating_sub(reach),
            (start.1.min(end.1).floor() as i32).saturating_sub(reach),
            (start.0.max(end.0).ceil() as i32).saturating_add(reach),
            (start.1.max(end.1).ceil() as i32).saturating_add(reach),
        );
        self.covered(bounds, color, |x, y| {
            segment_distance(x, y, start, end) <= half
        });
    }

    fn density(&self) -> f32 {
        self.grid.scale()
    }

    fn polygon(&mut self, points: &[Point], color: Color) {
        // Device pixels count from the display's own corner.
        let scale = self.grid.scale();
        let origin = self.grid.output;
        let points: Vec<Point> = points
            .iter()
            .map(|point| {
                Point::new(
                    (point.x - origin.x as f32) * scale,
                    (point.y - origin.y as f32) * scale,
                )
            })
            .collect();
        let (right, bottom) = (
            self.grid.device_x(origin.right()) as f32,
            self.grid.device_y(origin.bottom()) as f32,
        );
        let Some([left, top, right, bottom]) = polygon_bounds(&points, [0.0, 0.0, right, bottom])
        else {
            return;
        };
        let corners: Vec<(f32, f32)> = points.iter().map(|point| (point.x, point.y)).collect();
        self.covered((left, top, right, bottom), color, |x, y| {
            polygon_covers(&corners, x, y)
        });
    }

    fn dialog_plate(&mut self, area: Area) {
        shown_text::record_dialog(
            Rect {
                x: area.x,
                y: area.y,
                width: area.width,
                height: area.height,
            },
            self.solids.len(),
        );
    }

    fn text(&mut self, area: Area, text: &Text<'_>) {
        let font = ShellFont::of(text.face, text.style);
        let shown = fitted_text(font, text.text, area.width);
        if shown.is_empty() {
            return;
        }
        let width = text_width(font, &shown);
        let x = match text.align {
            Align::Start => area.x,
            Align::Center => area.x + (area.width - width) / 2,
            Align::End => area.right() - width,
        };
        let y = area.y + (area.height - font.line_height) / 2;
        let rgba = text.color.premultiplied();
        match self.rasters.as_deref_mut() {
            Some(rasters) if self.images => push_label(
                &mut SceneLayers {
                    solids: &mut *self.solids,
                    rasters,
                    images: true,
                },
                self.grid,
                font,
                &shown,
                x,
                y,
                rgba,
            ),
            _ => push_text(self.solids, self.grid, font, &shown, x, y, rgba),
        }
    }

    fn image(&mut self, area: Area, image: &Image<'_>) {
        let (left, top, right, bottom) = self.device_box(area);
        let (width, height) = (right - left, bottom - top);
        if width <= 0
            || height <= 0
            || image.width == 0
            || image.height == 0
            || image.pixels.len() != image.width as usize * image.height as usize * 4
        {
            return;
        }
        // Nearest sample of the picture under each device pixel's centre.
        let sample = |x: i32, y: i32| {
            let u = ((i64::from(x - left) * 2 + 1) * i64::from(image.width)
                / (2 * i64::from(width)))
            .clamp(0, i64::from(image.width) - 1) as usize;
            let v = ((i64::from(y - top) * 2 + 1) * i64::from(image.height)
                / (2 * i64::from(height)))
            .clamp(0, i64::from(image.height) - 1) as usize;
            let at = (v * image.width as usize + u) * 4;
            Color::rgba(
                image.pixels[at],
                image.pixels[at + 1],
                image.pixels[at + 2],
                image.pixels[at + 3],
            )
            .premultiplied()
        };
        if let (Some(rasters), true) = (self.rasters.as_deref_mut(), self.images) {
            let rectangle = self.grid.device_rect(left, top, width, height);
            if rectangle.fits(self.grid.output) {
                let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
                for y in top..bottom {
                    for x in left..right {
                        pixels.extend_from_slice(&sample(x, y));
                    }
                }
                rasters.push(PendingRasterSceneElement::new(
                    self.solids.len(),
                    rectangle,
                    Arc::new(raster_image(width as u32, height as u32, pixels)),
                    false,
                ));
                return;
            }
        }
        for run in color_runs(left, top, right, bottom, sample) {
            push_device_run(
                self.solids,
                self.grid,
                run.x,
                run.y,
                run.width,
                run.height,
                run.sample,
            );
        }
    }

    fn icon(&mut self, area: Area, icon: Icon, color: Color) {
        // A title bar's marks are the shell's own sampled runs, centred in
        // their button as the bar has always drawn them.
        let mark = match icon {
            Icon::Close => Some(TitleMark::Close),
            Icon::Minimize => Some(TitleMark::Minimize),
            Icon::Maximize => Some(TitleMark::Maximize),
            Icon::Restore => Some(TitleMark::Restore),
            _ => None,
        };
        if let Some(mark) = mark {
            push_title_mark(
                self.solids,
                self.grid,
                rect_of(area),
                mark,
                color.premultiplied(),
            );
            return;
        }
        // A mark designed as whole rectangles is laid down as them, centred
        // in its box, wherever the set is drawn as designed.
        if let Icon::Patch(mark) = icon {
            let (width, height) = mark.size();
            push_patch_mark(
                self.solids,
                self.grid,
                mark,
                area.x + (area.width - width) / 2,
                area.y + (area.height - height) / 2,
                color.premultiplied(),
            );
            return;
        }
        let bounds = self.device_box(area);
        let (left, top, right, bottom) = bounds;
        let (width, height) = ((right - left) as f32, (bottom - top) as f32);
        let side = width.min(height);
        if side <= 0.0 {
            return;
        }
        let (centre_x, centre_y) = (left as f32 + width / 2.0, top as f32 + height / 2.0);
        match icon.design(&IconStyle::current()) {
            IconDesign::Ink { figure, half } => {
                let unit = side / 2.0 / half.0.max(half.1);
                self.covered(bounds, color, |x, y| {
                    figure.covers((x - centre_x) / unit, (y - centre_y) / unit)
                });
            }
            IconDesign::Sketch(sketch) => {
                let sketch = sketch.styled();
                let (square_x, square_y) = (centre_x - side / 2.0, centre_y - side / 2.0);
                self.covered(bounds, color, |x, y| {
                    sketch.covers((
                        f64::from((x - square_x) / side),
                        f64::from((y - square_y) / side),
                    ))
                });
            }
        }
    }

    fn backdrop(&mut self, area: Area, corners: Corners, blur: f32, tint: Color) {
        let tinted = Shaped {
            corners,
            ..Shaped::plain(area, tint)
        };
        let shape = box_shape(area, corners);
        let radius = units(blur).clamp(0, MAX_BLUR_RADIUS as i32) as u32;
        let blurs = !area.is_empty() && self.may_blur(radius);
        if blurs
            && self.place_backdrop(SceneRect::from_logical(rect_of(area)), &shape, radius, tint)
        {
            return;
        }
        // The older plane stands under all of the shell's art, so it is
        // only for a backdrop over none of it, and never one a temporary
        // vector draws: that cannot see what the composition placed.
        let allowed = blurs
            && self.clip.is_none()
            && self.lifts
            && PLACEMENTS.with(|held| held.borrow().is_none())
            && shape.rectangle.fits(self.grid.output)
            && held_primitives(|primitive| matches!(primitive, ScenePrimitive::Backdrop(_)))
                .is_some_and(|held| held < BACKDROP_BUDGET)
            && !self.art_meets(shape.rectangle);
        if !allowed {
            self.shaped(&tinted);
            return;
        }
        if self.claims() {
            push_solid(self.solids, rect_of(area), POINTER_CLAIM_RGBA, true);
        }
        hand_over([ScenePrimitive::Backdrop(BackdropBlur {
            shape,
            blur_radius: radius,
            tint: tint.to_rgba(),
        })]);
    }
}

impl ScenePainter<'_> {
    /// Returns whether a blur radius can go to the broker: disabled in high contrast, under
    /// `ClippedSkinScope` (art clipped later cannot cut a backdrop), or on displays exceeding
    /// `BACKDROP_DISPLAY_BYTES`.
    fn may_blur(&self, radius: u32) -> bool {
        let output = self.grid.output;
        let device_bytes = u64::from(
            (self.grid.device_x(output.right()) - self.grid.device_x(output.x)).unsigned_abs(),
        )
        .saturating_mul(u64::from(
            (self.grid.device_y(output.bottom()) - self.grid.device_y(output.y)).unsigned_abs(),
        ))
        .saturating_mul(4);
        !seeddesk_ui::appearance::high_contrast()
            && !CLIPPED_ART.with(|held| held.get())
            && radius > 0
            && device_bytes <= BACKDROP_DISPLAY_BYTES
    }

    pub(super) fn place_square_backdrop(
        &mut self,
        rectangle: SceneRect,
        blur: f32,
        tint: Color,
    ) -> bool {
        let radius = units(blur).clamp(0, MAX_BLUR_RADIUS as i32) as u32;
        rectangle.width > 0
            && rectangle.height > 0
            && self.may_blur(radius)
            && self.place_backdrop(
                rectangle,
                &BoxShape {
                    rectangle,
                    corners: [BoxCorner::Square; 4],
                },
                radius,
                tint,
            )
    }

    fn lay_tint(&mut self, tinted: SceneRect, cut: &[SceneRect], tint: Color, claims: bool) {
        let pieces = if cut.is_empty() {
            vec![tinted]
        } else {
            cut.iter()
                .filter_map(|piece| tinted.intersection(*piece))
                .collect()
        };
        for rectangle in pieces {
            if tint.alpha() > 0 {
                self.solids.push(SolidSceneElement {
                    rectangle,
                    rgba: tint.premultiplied(),
                    pointer_opaque: claims,
                });
            } else if claims {
                self.solids.push(SolidSceneElement {
                    rectangle,
                    rgba: POINTER_CLAIM_RGBA,
                    pointer_opaque: true,
                });
            }
        }
    }

    /// Places a backdrop with a separator marker and (for square shapes) a separate front tint
    /// solid so `fitted_backdrops` can drop the blur on texture overflow without losing the tint;
    /// rounded backdrops are broker-tinted.
    /// Adjacent same-display square backdrops with matching blur/tint and no intervening art
    /// coalesce into one blur.
    fn place_backdrop(
        &mut self,
        tinted: SceneRect,
        shape: &BoxShape,
        radius: u32,
        tint: Color,
    ) -> bool {
        let Some(cut) = self.cut(shape.rectangle) else {
            return false;
        };
        if cut.is_empty() && !shape.rectangle.fits(self.grid.output) {
            return false;
        }
        let square = shape.corners == [BoxCorner::Square; 4];
        let rgba = tint.to_rgba();
        let anchor = std::ptr::from_ref(&*self.solids) as usize;
        let output = self.grid.output;
        let solids = self.solids.len();
        let placed = PLACEMENTS.with(|held| {
            let mut held = held.borrow_mut();
            let Some(state) = held
                .as_mut()
                .filter(|state| state.owner == anchor && state.placed.run_from.is_none())
            else {
                return false;
            };
            let placed = &mut state.placed;
            let pieces = if cut.is_empty() {
                vec![shape.rectangle]
            } else {
                cut.clone()
            };
            if let (true, Some((at, joined)), Some(last)) =
                (square, placed.joins_at, placed.backdrops.last_mut())
            {
                let clip = if last.clip.is_empty() {
                    vec![last.value.shape.rectangle]
                } else {
                    last.clip.clone()
                };
                if at == solids
                    && joined == rgba
                    && last.output == output
                    && last.value.blur_radius == radius
                    && clip.len() + pieces.len() <= MAX_PLACEMENT_CLIPS
                    && pieces
                        .iter()
                        .all(|piece| clip.iter().all(|other| !piece.overlaps(*other)))
                {
                    last.value.shape.rectangle =
                        bounding(last.value.shape.rectangle, shape.rectangle);
                    last.clip = clip.into_iter().chain(pieces).collect();
                    return true;
                }
            }
            if placed.backdrops.len() >= PLACED_BACKDROP_BUDGET
                || placed
                    .backdrops
                    .iter()
                    .filter(|backdrop| backdrop.output == output)
                    .count()
                    >= PLACED_BACKDROPS_PER_DISPLAY
            {
                return false;
            }
            self.marker(tinted, false, &cut);
            placed.backdrops.push(Placed {
                behind: self.solids.len(),
                value: BackdropBlur {
                    shape: shape.clone(),
                    blur_radius: radius,
                    tint: if square { [0; 4] } else { rgba },
                },
                output,
                clip: cut.clone(),
            });
            true
        });
        if !placed {
            return false;
        }
        let claims = self.claims();
        if square {
            self.lay_tint(tinted, &cut, tint, claims);
        } else if claims {
            self.marker(tinted, true, &cut);
        }
        let joins = square.then_some((self.solids.len(), rgba));
        PLACEMENTS.with(|held| {
            if let Some(state) = held.borrow_mut().as_mut() {
                state.placed.joins_at = joins;
            }
        });
        true
    }
}

/// Whether the broker can cut what a skin placed to `visible`
/// ([`cut_solids_from`]): few enough rectangles, none overlapping another.
pub(super) fn cuttable(visible: &[Rect]) -> bool {
    let visible = visible
        .iter()
        .copied()
        .map(SceneRect::from_logical)
        .collect::<Vec<_>>();
    visible.len() <= MAX_PLACEMENT_CLIPS
        && visible.iter().enumerate().all(|(index, rectangle)| {
            visible[index + 1..]
                .iter()
                .all(|other| !rectangle.overlaps(*other))
        })
}

fn bounding(one: SceneRect, other: SceneRect) -> SceneRect {
    let left = one.x.min(other.x);
    let top = one.y.min(other.y);
    let right = one.right().max(other.right());
    let bottom = one.bottom().max(other.bottom());
    SceneRect {
        x: left,
        y: top,
        width: i32::try_from(right - i64::from(left)).unwrap_or(i32::MAX),
        height: i32::try_from(bottom - i64::from(top)).unwrap_or(i32::MAX),
    }
}

/// Keeps placed backdrops across `visible` and `capture` only while
/// `GpuScene::validate_texture_budget` fits them all; dropping them only loses blur since square
/// tints are separate solids.
pub(super) fn fitted_backdrops(
    scene: &mut seeddesk_core::desktop_protocol::GpuScene,
    outputs: &[Rect],
    displays: &[seeddesk_core::desktop_protocol::DesktopDisplay],
) {
    if (!scene.scene_backdrops.is_empty() || !scene.capture_backdrops.is_empty())
        && scene.validate_texture_budget(outputs, displays).is_err()
    {
        scene.scene_backdrops.clear();
        scene.capture_backdrops.clear();
    }
}

/// Clips solids and placements from `from` to `visible` (disjoint, `<= MAX_PLACEMENT_CLIPS`; finer
/// cuts use `ClippedSkinScope`). Re-emits any clipped-away placement marker unclaiming on the first
/// surviving piece so prior paint cannot move in front.
pub(super) fn cut_solids_from(
    solids: &mut Vec<SolidSceneElement>,
    from: usize,
    visible: &[SceneRect],
) {
    let anchor = std::ptr::from_ref(&*solids) as usize;
    let composed = solids.split_off(from);
    let below = PLACEMENTS.with(|held| {
        let mut held = held.borrow_mut();
        let mut state = held.as_mut().filter(|state| state.owner == anchor);
        let recut = |clip: &[SceneRect], reach: SceneRect, output: Rect| {
            let base = if clip.is_empty() {
                SceneRect::from_logical(output)
                    .intersection(reach)
                    .into_iter()
                    .collect::<Vec<_>>()
            } else {
                clip.to_vec()
            };
            let pieces = base
                .iter()
                .flat_map(|piece| visible.iter().filter_map(|span| piece.intersection(*span)))
                .collect::<Vec<_>>();
            // More pieces than the broker cuts to would have it refuse the
            // whole answer; a caller cutting that finely paints under a
            // ClippedSkinScope, so this drops nothing it drew.
            debug_assert!(pieces.len() <= MAX_PLACEMENT_CLIPS);
            if pieces.len() > MAX_PLACEMENT_CLIPS {
                Vec::new()
            } else {
                pieces
            }
        };
        let mut markers = Vec::new();
        if let Some(state) = state.as_deref_mut() {
            for placed in state
                .placed
                .boxes
                .iter_mut()
                .filter(|placed| placed.behind > from)
            {
                placed.clip = recut(&placed.clip, placed.value.drawn_extent(), placed.output);
                markers.push((placed.behind - 1, placed.clip.first().copied()));
            }
            for placed in state
                .placed
                .backdrops
                .iter_mut()
                .filter(|placed| placed.behind > from)
            {
                placed.clip = recut(&placed.clip, placed.value.shape.rectangle, placed.output);
                markers.push((placed.behind - 1, placed.clip.first().copied()));
            }
        }
        let mut below = Vec::with_capacity(composed.len() + 1);
        for (offset, element) in composed.into_iter().enumerate() {
            below.push(solids.len());
            let before = solids.len();
            for span in visible {
                if let Some(rectangle) = element.rectangle.intersection(*span) {
                    solids.push(SolidSceneElement {
                        rectangle,
                        ..element.clone()
                    });
                }
            }
            if solids.len() == before {
                if let Some(piece) = markers
                    .iter()
                    .find(|(marker, _)| *marker == from + offset)
                    .and_then(|(_, piece)| *piece)
                {
                    solids.push(SolidSceneElement {
                        rectangle: piece,
                        rgba: POINTER_CLAIM_RGBA,
                        pointer_opaque: false,
                    });
                }
            }
        }
        below.push(solids.len());
        if let Some(state) = state {
            let placed = &mut state.placed;
            placed
                .boxes
                .retain(|placed| placed.behind <= from || !placed.clip.is_empty());
            placed
                .backdrops
                .retain(|placed| placed.behind <= from || !placed.clip.is_empty());
            for behind in placed
                .boxes
                .iter_mut()
                .map(|placed| &mut placed.behind)
                .chain(placed.backdrops.iter_mut().map(|placed| &mut placed.behind))
                .chain(
                    placed
                        .presentations
                        .iter_mut()
                        .flat_map(|run| [&mut run.from, &mut run.to]),
                )
                .filter(|behind| **behind > from)
            {
                *behind = below[*behind - from];
            }
            placed.presentations.retain(|run| run.from < run.to);
            placed.joins_at = None;
        }
        below
    });
    // The text laid down with the cut solids is seen only where they are,
    // and stands among them where it stood.
    shown_text::cut(from, &below, visible);
}

/// What `hole` leaves of `whole`, in at most four pieces that meet nowhere.
fn rest_of(whole: Rect, hole: Rect) -> Vec<Rect> {
    let left = hole.x.clamp(whole.x, whole.right());
    let right = hole.right().clamp(left, whole.right());
    let top = hole.y.clamp(whole.y, whole.bottom());
    let bottom = hole.bottom().clamp(top, whole.bottom());
    if left == right || top == bottom {
        return vec![whole];
    }
    [
        Rect {
            height: top - whole.y,
            ..whole
        },
        Rect {
            y: bottom,
            height: whole.bottom() - bottom,
            ..whole
        },
        Rect {
            x: whole.x,
            y: top,
            width: left - whole.x,
            height: bottom - top,
        },
        Rect {
            x: right,
            y: top,
            width: whole.right() - right,
            height: bottom - top,
        },
    ]
    .into_iter()
    .filter(|piece| piece.width > 0 && piece.height > 0)
    .collect()
}

fn rect_of(area: Area) -> Rect {
    Rect {
        x: area.x,
        y: area.y,
        width: area.width,
        height: area.height,
    }
}

fn units(length: f32) -> i32 {
    (length * SCENE_UNITS_PER_PIXEL as f32).round() as i32
}

fn flattened(shaped: &Shaped) -> Shaped {
    let face = match shaped.fill {
        Fill::Solid(color) => color,
        Fill::Linear { colors, .. } | Fill::Radial { colors, .. } => colors[0],
    };
    Shaped {
        area: shaped.area,
        corners: Corners::SQUARE,
        fill: Fill::Solid(face),
        edge: shaped.edge.map(|edge| seeddesk_ui::appearance::skin::Edge {
            width: edge.width.round().max(1.0),
            ..edge
        }),
        glow: None,
    }
}

/// `area` with `corners` on the scene grid, every corner held to half the
/// box's shorter side as the broker requires.
fn box_shape(area: Area, corners: Corners) -> BoxShape {
    let rectangle = SceneRect::from_logical(rect_of(area));
    let limit = rectangle.width.min(rectangle.height).max(0) as u32 / 2;
    let corner = |corner: Corner| match corner {
        Corner::Square => BoxCorner::Square,
        Corner::Round(size) if size > 0.0 => BoxCorner::Radius((units(size) as u32).min(limit)),
        Corner::Cut(size) if size > 0.0 => BoxCorner::Cut((units(size) as u32).min(limit)),
        Corner::Scoop(size) if size > 0.0 => BoxCorner::Scoop((units(size) as u32).min(limit)),
        Corner::Round(_) | Corner::Cut(_) | Corner::Scoop(_) => BoxCorner::Square,
    };
    BoxShape {
        rectangle,
        corners: corners.0.map(corner),
    }
}

/// A gradient's geometry on the 0..1024 square the broker measures a box's
/// fill across, held to the range it admits.
fn gradient_point(point: [f32; 2]) -> [i32; 2] {
    point.map(|value| ((value * 1024.0).round() as i32).clamp(-4096, 4096))
}

fn box_fill(fill: Fill) -> BoxFill {
    match fill {
        Fill::Solid(color) => BoxFill::Solid {
            rgba: color.to_rgba(),
        },
        Fill::Linear { from, to, colors } => {
            let start = gradient_point(from);
            let mut end = gradient_point(to);
            if start == end {
                end[1] += 1;
            }
            BoxFill::Linear {
                start,
                end,
                colors: colors.map(Color::to_rgba),
            }
        }
        Fill::Radial {
            center,
            radius,
            colors,
        } => BoxFill::Radial {
            center: gradient_point(center),
            radius: ((radius * 1024.0).round() as u32).clamp(1, 8192),
            colors: colors.map(Color::to_rgba),
        },
    }
}

/// The broker's boxes for one skin box: the box itself, and before it a
/// box carrying a shadow grown past it when the glow spreads, since the
/// broker's shadows do not spread.
fn shaped_boxes(shaped: &Shaped) -> Vec<ShapedBox> {
    if shaped.area.is_empty() {
        return Vec::new();
    }
    let shape = box_shape(shaped.area, shaped.corners);
    let limit = shape.rectangle.width.min(shape.rectangle.height).max(0) as u32 / 2;
    let (border_width, border_rgba) = shaped.edge.map_or((0, [0; 4]), |edge| {
        (
            (units(edge.width).max(0) as u32).min(limit),
            edge.color.to_rgba(),
        )
    });
    let shadow = shaped.glow.map(|glow| BoxShadow {
        rgba: glow.color.to_rgba(),
        blur_radius: units(glow.blur).clamp(0, MAX_BLUR_RADIUS as i32) as u32,
        offset: glow
            .offset
            .map(|offset| units(offset).clamp(-(MAX_BLUR_RADIUS as i32), MAX_BLUR_RADIUS as i32)),
    });
    let spread = shaped.glow.map_or(0, |glow| glow.spread.round() as i32);
    let mut boxes = Vec::with_capacity(2);
    let mut own_shadow = shadow.clone();
    if let (Some(shadow), true) = (shadow, spread != 0) {
        let grown = Area {
            x: shaped.area.x - spread,
            y: shaped.area.y - spread,
            width: shaped.area.width + 2 * spread,
            height: shaped.area.height + 2 * spread,
        };
        if !grown.is_empty() {
            let corners = Corners(shaped.corners.0.map(|corner| match corner {
                Corner::Round(size) if size > 0.0 => Corner::Round((size + spread as f32).max(0.0)),
                Corner::Cut(size) if size > 0.0 => Corner::Cut((size + spread as f32).max(0.0)),
                Corner::Scoop(size) if size > 0.0 => Corner::Scoop((size - spread as f32).max(0.0)),
                other => other,
            }));
            boxes.push(ShapedBox {
                shape: box_shape(grown, corners),
                fill: BoxFill::Solid { rgba: [0; 4] },
                border_width: 0,
                border_rgba: [0; 4],
                shadow: Some(shadow),
            });
        }
        own_shadow = None;
    }
    boxes.push(ShapedBox {
        shape,
        fill: box_fill(shaped.fill),
        border_width,
        border_rgba,
        shadow: own_shadow,
    });
    boxes
}

/// How far past a box `glow` can still be seen, in logical pixels: the
/// broker's shadow fades with a Gaussian whose deviation is a third of its
/// blur, and is gone well inside twice the blur.
pub(super) fn glow_extent(glow: seeddesk_ui::appearance::skin::Glow) -> i32 {
    (2.0 * glow.blur + glow.spread.max(0.0) + glow.offset[0].abs().max(glow.offset[1].abs())).ceil()
        as i32
        + 1
}

/// How far past a box its glow can still be seen, in logical pixels.
pub(super) fn glow_reach(shaped: &Shaped) -> i32 {
    shaped.glow.map_or(0, glow_extent)
}

fn drawn_extent(shaped: &Shaped) -> SceneRect {
    let reach = glow_reach(shaped);
    SceneRect::from_logical(Rect {
        x: shaped.area.x - reach,
        y: shaped.area.y - reach,
        width: shaped.area.width + 2 * reach,
        height: shaped.area.height + 2 * reach,
    })
}

fn raster_image(width: u32, height: u32, pixels: Vec<u8>) -> RasterImage {
    RasterImage {
        id: raster_image_identity(width, height, &pixels),
        width,
        height,
        pixels: Arc::from(pixels),
    }
}

/// One box drawn on the processor, on one display's device grid: rectangles
/// of one premultiplied colour, and whole images for the parts too busy to
/// draw as rectangles.
#[derive(Default)]
struct ProcessorArt {
    runs: Vec<ColorRun>,
    images: Vec<(i32, i32, Arc<RasterImage>)>,
}

/// The boxes drawn on the processor lately, by what they were drawn from. A
/// shell recomposes on every pointer motion, and a panel's frame is the same
/// frame each time.
type ProcessorArtCache = HashMap<Vec<u32>, Rc<ProcessorArt>>;

thread_local! {
    static PROCESSOR_ART: RefCell<ProcessorArtCache> = RefCell::new(HashMap::new());
}

/// How many boxes [`PROCESSOR_ART`] keeps before it starts again.
const PROCESSOR_ART_HELD: usize = 128;

fn processor_art_key(shaped: &Shaped, grid: OutputGrid, images: bool) -> Vec<u32> {
    let mut key = vec![
        grid.scale_percent,
        grid.output.x as u32,
        grid.output.y as u32,
        grid.output.width as u32,
        grid.output.height as u32,
        u32::from(images),
        shaped.area.x as u32,
        shaped.area.y as u32,
        shaped.area.width as u32,
        shaped.area.height as u32,
    ];
    for corner in shaped.corners.0 {
        key.extend(match corner {
            Corner::Square => [0, 0],
            Corner::Round(size) => [1, size.to_bits()],
            Corner::Cut(size) => [2, size.to_bits()],
            Corner::Scoop(size) => [3, size.to_bits()],
        });
    }
    match shaped.fill {
        Fill::Solid(color) => key.extend([0, color.argb()]),
        Fill::Linear { from, to, colors } => key.extend([
            1,
            from[0].to_bits(),
            from[1].to_bits(),
            to[0].to_bits(),
            to[1].to_bits(),
            colors[0].argb(),
            colors[1].argb(),
        ]),
        Fill::Radial {
            center,
            radius,
            colors,
        } => key.extend([
            2,
            center[0].to_bits(),
            center[1].to_bits(),
            radius.to_bits(),
            colors[0].argb(),
            colors[1].argb(),
        ]),
    }
    if let Some(edge) = shaped.edge {
        key.extend([1, edge.width.to_bits(), edge.color.argb()]);
    }
    if let Some(glow) = shaped.glow {
        key.extend([
            2,
            glow.offset[0].to_bits(),
            glow.offset[1].to_bits(),
            glow.blur.to_bits(),
            glow.spread.to_bits(),
            glow.color.argb(),
        ]);
    }
    key
}

fn processor_art(shaped: &Shaped, grid: OutputGrid, images: bool) -> Rc<ProcessorArt> {
    let key = processor_art_key(shaped, grid, images);
    if let Some(art) = PROCESSOR_ART.with(|held| held.borrow().get(&key).cloned()) {
        return art;
    }
    let art = Rc::new(draw_processor_art(shaped, grid, images));
    PROCESSOR_ART.with(|held| {
        let mut held = held.borrow_mut();
        if held.len() >= PROCESSOR_ART_HELD {
            held.clear();
        }
        held.insert(key, Rc::clone(&art));
    });
    art
}

/// A tile of a box's frame is drawn as an image rather than as rectangles
/// once its rectangles would outnumber one in this many of its pixels.
const BUSY_TILE: usize = 8;

fn draw_processor_art(shaped: &Shaped, grid: OutputGrid, images: bool) -> ProcessorArt {
    let boxes = shaped_boxes(shaped);
    let mut art = ProcessorArt::default();
    if boxes.is_empty() {
        return art;
    }
    let reach = glow_reach(shaped);
    let output = (
        grid.device_x(grid.output.x),
        grid.device_y(grid.output.y),
        grid.device_x(grid.output.right()),
        grid.device_y(grid.output.bottom()),
    );
    let extent = (
        grid.device_x(shaped.area.x - reach).max(output.0),
        grid.device_y(shaped.area.y - reach).max(output.1),
        grid.device_x(shaped.area.right() + reach).min(output.2),
        grid.device_y(shaped.area.bottom() + reach).min(output.3),
    );
    if extent.0 >= extent.2 || extent.1 >= extent.3 {
        return art;
    }
    // Where every pixel is the box's own opaque face, nothing about the
    // corners, the edge or the glow reaches: laid down as one rectangle
    // rather than sampled.
    let interior = match shaped.fill {
        Fill::Solid(face) if face.alpha() == u8::MAX => {
            let margin = shaped
                .corners
                .0
                .iter()
                .map(|corner| corner.size())
                .fold(0.0_f32, f32::max)
                + shaped.edge.map_or(0.0, |edge| edge.width.max(0.0));
            let margin = (margin * grid.scale()).ceil() as i32 + 1;
            let inside = (
                (grid.device_x(shaped.area.x) + margin).max(extent.0),
                (grid.device_y(shaped.area.y) + margin).max(extent.1),
                (grid.device_x(shaped.area.right()) - margin).min(extent.2),
                (grid.device_y(shaped.area.bottom()) - margin).min(extent.3),
            );
            (inside.0 < inside.2 && inside.1 < inside.3).then_some((inside, face.premultiplied()))
        }
        _ => None,
    };
    let tiles = match interior {
        Some(((left, top, right, bottom), face)) => {
            art.runs.push(ColorRun {
                x: left,
                y: top,
                width: right - left,
                height: bottom - top,
                sample: face,
            });
            vec![
                (extent.0, extent.1, extent.2, top),
                (extent.0, bottom, extent.2, extent.3),
                (extent.0, top, left, bottom),
                (right, top, extent.2, bottom),
            ]
        }
        None => vec![extent],
    };
    for (left, top, right, bottom) in tiles {
        if left >= right || top >= bottom {
            continue;
        }
        let (width, height) = ((right - left) as u32, (bottom - top) as u32);
        let mut pixels = vec![0_u8; width as usize * height as usize * 4];
        let mut canvas = RgbaCanvas {
            pixels: &mut pixels,
            size: [width, height],
            viewport: grid.device_rect(left, top, right - left, bottom - top),
            scale_percent: grid.scale_percent,
        };
        if boxes
            .iter()
            .any(|value| draw_shaped_box(&mut canvas, value).is_err())
        {
            continue;
        }
        let premultiplied = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[red, green, blue, alpha]| Color::rgba(red, green, blue, alpha).premultiplied())
            .collect::<Vec<_>>();
        let sample = |x: i32, y: i32| {
            premultiplied[(y - top) as usize * width as usize + (x - left) as usize]
        };
        let runs = color_runs(left, top, right, bottom, sample);
        if images && runs.len() * BUSY_TILE > width as usize * height as usize {
            let image = premultiplied.into_iter().flatten().collect::<Vec<_>>();
            art.images
                .push((left, top, Arc::new(raster_image(width, height, image))));
        } else {
            art.runs.extend(runs);
        }
    }
    art
}

/// Whether `placed` was painted on `grid` between the two positions. A placed
/// box stands behind the solids after its own marker solid, so one standing at
/// the first position was painted before it.
pub(super) fn box_in_range(
    placed: &Placed<ShapedBox>,
    grid: OutputGrid,
    (start, end): (SlotPosition, SlotPosition),
) -> bool {
    placed.output == grid.output && placed.behind > start.solids && placed.behind <= end.solids
}

/// Rasterizes ranges of a painter-ordered scene (solids, rasters and lifted
/// [`ShapedBox`]es), one above the other, over `clip` on `grid` into
/// premultiplied solid runs.
///
/// Compositing everything onto one canvas matches the broker's reference
/// drawing pixel for pixel without double-rounding translucent sheens and
/// smoothed corners.
pub(super) fn rasterize_scene_ranges(
    scene: &SceneComposition,
    grid: OutputGrid,
    clip: Rect,
    ranges: &[(SlotPosition, SlotPosition)],
) -> Vec<SolidSceneElement> {
    let origin_x = i64::from(grid.output.x) * i64::from(SCENE_UNITS_PER_PIXEL);
    let origin_y = i64::from(grid.output.y) * i64::from(SCENE_UNITS_PER_PIXEL);
    let clip_scene = SceneRect::from_logical(clip);
    let left = i32::try_from(scene_device_pixel(
        i64::from(clip_scene.x) - origin_x,
        grid.scale_percent,
    ))
    .unwrap_or(0);
    let top = i32::try_from(scene_device_pixel(
        i64::from(clip_scene.y) - origin_y,
        grid.scale_percent,
    ))
    .unwrap_or(0);
    let right = i32::try_from(scene_device_pixel(
        clip_scene.right() - origin_x,
        grid.scale_percent,
    ))
    .unwrap_or(0);
    let bottom = i32::try_from(scene_device_pixel(
        clip_scene.bottom() - origin_y,
        grid.scale_percent,
    ))
    .unwrap_or(0);
    if left >= right || top >= bottom {
        return Vec::new();
    }
    let (width, height) = ((right - left) as u32, (bottom - top) as u32);
    let mut pixels = vec![0_u8; width as usize * height as usize * 4];
    let blend = |pixels: &mut [u8], x: usize, y: usize, rgba: [u8; 4]| {
        let offset = (y * width as usize + x) * 4;
        let dst = &mut pixels[offset..offset + 4];
        for (to, from) in dst.iter_mut().zip(rgba) {
            *to = (u16::from(from) + (u16::from(*to) * u16::from(255 - rgba[3]) + 127) / 255)
                .min(255) as u8;
        }
    };
    let device_bounds = |rect: SceneRect| {
        let l = scene_device_pixel(i64::from(rect.x) - origin_x, grid.scale_percent);
        let t = scene_device_pixel(i64::from(rect.y) - origin_y, grid.scale_percent);
        let r = scene_device_pixel(rect.right() - origin_x, grid.scale_percent);
        let b = scene_device_pixel(rect.bottom() - origin_y, grid.scale_percent);
        (l, t, r, b)
    };
    for &(start, end) in ranges {
        let rasters = &scene.rasters[start.rasters..end.rasters];
        let mut raster_index = 0;
        for solid_index in start.solids..=end.solids {
            for placed in &scene.placements.boxes {
                if placed.behind != solid_index || !box_in_range(placed, grid, (start, end)) {
                    continue;
                }
                // Convert any semi-transparent pixels from premultiplied to straight
                // before `draw_shaped_box`, which operates on straight RGBA (opaque
                // pixels are unchanged).
                for px in pixels.as_chunks_mut::<4>().0 {
                    let a = u16::from(px[3]);
                    if a > 0 && a < 255 {
                        px[0] = ((u16::from(px[0]) * 255 + a / 2) / a).min(255) as u8;
                        px[1] = ((u16::from(px[1]) * 255 + a / 2) / a).min(255) as u8;
                        px[2] = ((u16::from(px[2]) * 255 + a / 2) / a).min(255) as u8;
                    }
                }
                let before = (!placed.clip.is_empty()).then(|| pixels.clone());
                let mut canvas = RgbaCanvas {
                    pixels: &mut pixels,
                    size: [width, height],
                    viewport: grid.device_rect(left, top, right - left, bottom - top),
                    scale_percent: grid.scale_percent,
                };
                let _ = draw_shaped_box(&mut canvas, &placed.value);
                if let Some(before) = before {
                    let kept = placed
                        .clip
                        .iter()
                        .map(|rect| {
                            let (l, t, r, b) = device_bounds(*rect);
                            (l, t, r.max(l + 1), b.max(t + 1))
                        })
                        .collect::<Vec<_>>();
                    for (index, (pixel, old)) in pixels
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .zip(before.as_chunks::<4>().0)
                        .enumerate()
                    {
                        let x = i64::from(left) + (index % width as usize) as i64;
                        let y = i64::from(top) + (index / width as usize) as i64;
                        if !kept
                            .iter()
                            .any(|&(kl, kt, kr, kb)| kl <= x && x < kr && kt <= y && y < kb)
                        {
                            *pixel = *old;
                        }
                    }
                }
                for px in pixels.as_chunks_mut::<4>().0 {
                    if px[3] > 0 && px[3] < 255 {
                        *px = Color::rgba(px[0], px[1], px[2], px[3]).premultiplied();
                    }
                }
            }
            while raster_index < rasters.len() && rasters[raster_index].solids_behind < solid_index
            {
                raster_index += 1;
            }
            while raster_index < rasters.len() && rasters[raster_index].solids_behind == solid_index
            {
                let raster = &rasters[raster_index];
                let (rl, rt, rr, rb) = device_bounds(raster.rectangle);
                let y0 = rt.max(i64::from(top));
                let y1 = rb.min(i64::from(bottom));
                let x0 = rl.max(i64::from(left));
                let x1 = rr.min(i64::from(right));
                let rw = raster.image.width as usize;
                let rpix = raster.image.pixels.as_chunks::<4>().0;
                for y in y0..y1 {
                    for x in x0..x1 {
                        let sx = (x - rl) as usize;
                        let sy = (y - rt) as usize;
                        if sx < rw && sy < raster.image.height as usize {
                            blend(
                                &mut pixels,
                                (x - i64::from(left)) as usize,
                                (y - i64::from(top)) as usize,
                                rpix[sy * rw + sx],
                            );
                        }
                    }
                }
                raster_index += 1;
            }
            if solid_index < end.solids {
                let solid = &scene.elements[solid_index];
                if solid.rgba[3] > 0 {
                    let (sl, st, sr, sb) = device_bounds(solid.rectangle);
                    let y0 = st.max(i64::from(top));
                    let y1 = sb.min(i64::from(bottom));
                    let x0 = sl.max(i64::from(left));
                    let x1 = sr.min(i64::from(right));
                    for y in y0..y1 {
                        for x in x0..x1 {
                            blend(
                                &mut pixels,
                                (x - i64::from(left)) as usize,
                                (y - i64::from(top)) as usize,
                                solid.rgba,
                            );
                        }
                    }
                }
            }
        }
    }
    let chunks = pixels.as_chunks::<4>().0;
    let runs = color_runs(left, top, right, bottom, |x, y| {
        chunks[(y - top) as usize * width as usize + (x - left) as usize]
    });
    let mut out = Vec::with_capacity(runs.len());
    for run in runs {
        if run.sample[3] == 0 {
            continue;
        }
        let rect = grid.device_rect(run.x, run.y, run.width, run.height);
        if let Some(rectangle) = scene_within(rect, clip) {
            out.push(SolidSceneElement {
                rectangle,
                rgba: run.sample,
                pointer_opaque: false,
            });
        }
    }
    out
}

#[cfg(test)]
pub(super) fn forget_processor_art() {
    PROCESSOR_ART.with(|held| held.borrow_mut().clear());
}
