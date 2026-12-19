//! Plots curves (breaking at poles like `1/x`), fields, contours (marching squares), paths of `t`,
//! and complex domain colouring onto shared [`Chart`] and [`Strokes`]. Samples at screen resolution
//! with real coordinates (4x samples on 4K) so curves land between logical pixels.

use seeddesk_app_drawing::widget_source;
use seeddesk_app_widgets::chart::axis::Span;
use seeddesk_app_widgets::chart::readout::{self, Anchor, Readout, ReadoutBox, Row};
use seeddesk_app_widgets::chart::stroke::Strokes;
use seeddesk_app_widgets::chart::{Axis, Chart, Labels, Line, Ticks};
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Instant;

use crate::analysis::{Analysis, Drawing, EquationSide};
use crate::canvas::{mix, Canvas};
use crate::complex::Complex;
use crate::eval::Point;
use crate::expr::Var;
use crate::format;
use crate::geom::Rect;
use crate::solve;
use crate::text::Text;
use crate::theme;
use crate::zeros::{DomainSearch, Found, Located, Outcome, Unsettled};
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_widgets::zoom_pan::{Placed, ZoomPan};
use seeddesk_ui::stable_list::StableList;

/// How thick a drawn curve is, in logical pixels.
const CURVE_WIDTH: f64 = 1.8;
/// How wide a block of the coloured field is, in the screen's own pixels.
const FIELD_BLOCK: i32 = 3;

/// How wide one marching square is, in logical pixels. Small enough that a
/// circle is round and large enough that the whole grid is a few thousand
/// samples rather than a few hundred thousand.
const CELL: i32 = 5;
/// About how far apart the grid lines are asked to be, in logical pixels.
const GRID_SPACING: f64 = 90.0;
const HINT: &str =
    "drag to move \u{b7} wheel to zoom \u{b7} right-drag a box to zoom to it \u{b7} ctrl+9 to fit";
/// How many steps of `t` a path is first cut into.
const PATH_STEPS: u32 = 1_500;
/// How many times one of those steps may be halved where it moves too far
/// across the screen to be drawn as one stroke. Six halvings is a step of
/// `t` sixty-four times finer, where only a jump still moves far.
const PATH_HALVINGS: u32 = 6;
/// How wide, in logical pixels, the cells are that the zeros and poles of a
/// complex value are counted in: a little more than two zeros this close
/// together are still told apart, by the quarters of their cell.
const ZERO_CELL: i32 = 24;
/// How near the pointer, in logical pixels, a zero or pole is read out.
const ZERO_REACH: f64 = 10.0;
/// How many zeros, and how many poles, the note under the answer lists.
const ZEROS_LISTED: usize = 5;
/// How far apart, in logical pixels, two points of a path may be and still be
/// drawn as one stroke straight away.
const PATH_STROKE: f64 = 2.0;
/// How far apart two points of a path may still be once their step has been
/// halved as often as it may be. Further apart than this the path jumped
/// rather than moved, and is left with a gap there.
const PATH_JUMP: f64 = 24.0;

pub struct View<'a> {
    pub area: Rect,
    pub analysis: &'a Analysis,
    /// Where the plane is drawn: the shared zoom-and-pan view of it, laid
    /// over `area`.
    pub placed: Placed,
    pub pointer: Option<(i32, i32)>,
    pub backdrop: &'a Backdrop,
    /// Which analysis of the typed line `analysis` is: a new number whenever
    /// the line is worked out again.
    pub serial: u64,
    /// When refining what is painted has to hand the window back, so that a
    /// picture that takes seconds never takes the window with it. Nothing
    /// here paints every level in one go.
    pub deadline: Option<Instant>,
    /// How much of its time every flow in the line is run for: the time
    /// slider's share.
    pub along: f64,
}

/// Caches progressive coarse-to-fine field colour and contour/path strokes across pointer moves
/// until the line, camera, or size changes. When the GPU ([`crate::gpu`]) draws the backdrop
/// colour, this only handles overlays and the zeros/poles list.
#[derive(Debug, Default)]
pub struct Backdrop {
    kept: RefCell<Option<Kept>>,
    on_card: Cell<bool>,
    needs_magnitude: Cell<bool>,
    background: Cell<bool>,
    scene: RefCell<Option<Arc<Scene>>>,
    wanted: Cell<Option<Painted>>,
    busy_frames: Cell<u8>,
    /// The copyable marks on show, held still while the pointer rests on the
    /// plot or a press is down, so a click copies what it pressed.
    marks: RefCell<MarkLane>,
}

#[derive(Debug)]
struct Kept {
    key: Painted,
    drawing: Drawing,
    /// The typical size of a field's values, which its colours are scaled to.
    magnitude: f64,
    /// Unpublished magnitude samples and contour strokes, resumed next frame.
    preparing: Option<ContourPreparation>,
    /// The finest level finished so far.
    shown: Vec<(Rect, u32)>,
    /// True once the coarsest level finishes (even if shown is empty), letting finer levels yield.
    pictured: bool,
    working: Option<Working>,
    after: &'static [Level],
    strokes: Vec<[(f64, f64); 2]>,
    /// The strokes of a field of arrows, each in the colour of its speed.
    arrows: Vec<([(f64, f64); 2], u32)>,
    /// The search for the zeros and poles of a complex value in view, begun
    /// once the first level of its colour is there to be looked at, and
    /// carried on a slice at a time until it is done.
    search: Search,
    /// What the search has found so far, each under its own name.
    located: Vec<Located>,
    /// The same, as plain locations, once the search has begun.
    found: Option<Vec<Found>>,
    /// Where a curve is nought, or an equation's two sides meet, in view.
    solutions: Vec<f64>,
}

#[derive(Debug, Default)]
enum Search {
    #[default]
    NotStarted,
    Running {
        generation: u64,
        /// Holds at most one search; Vec keeps Search small and allows fallible allocation.
        search: Vec<DomainSearch>,
    },
    /// Put down when its request was cancelled; begun again if the same
    /// view is asked for.
    Aborted,
    Done {
        outcome: Outcome,
        non_isolated: bool,
    },
}

impl Search {
    fn running(generation: u64, view: &View) -> Self {
        let mut search = Vec::new();
        if search.try_reserve_exact(1).is_err() {
            return Self::Done {
                outcome: Outcome::Unavailable,
                non_isolated: false,
            };
        }
        search.push(domain_search(view));
        Self::Running { generation, search }
    }

    fn pending(&self) -> bool {
        matches!(self, Self::Running { .. } | Self::Aborted)
    }

    /// How far it has got, and whether the line is nought wherever it has a
    /// value; nothing before it has begun.
    fn outcome(&self) -> Option<(Outcome, bool)> {
        match self {
            Self::NotStarted => None,
            Self::Running { .. } | Self::Aborted => Some((Outcome::Pending, false)),
            Self::Done {
                outcome,
                non_isolated,
            } => Some((*outcome, *non_isolated)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    /// Blocks this many of the screen's own pixels wide, each the colour of
    /// the point in its middle.
    Blocks(i32),
    /// Single pixels, each the mean of four points inside it, which is what
    /// turns the speckle of an escape's edge into the edge.
    Smoothed,
    /// Lines this many of the screen's own pixels wide — columns for an
    /// orbit over `x`, rows for one over `y` — each holding the dots of the
    /// orbit at its middle.
    Lines(i32),
}

#[derive(Debug)]
struct Working {
    level: Level,
    blocks: Vec<(Rect, u32)>,
    /// The top of the next row to work out, in the screen's own pixels.
    next: i32,
}

const FIELD_LEVELS: &[Level] = &[
    Level::Blocks(12),
    Level::Blocks(6),
    Level::Blocks(FIELD_BLOCK),
];
const DOMAIN_LEVELS: &[Level] = &[
    Level::Blocks(12),
    Level::Blocks(6),
    Level::Blocks(FIELD_BLOCK),
    Level::Blocks(1),
];
const ORBIT_LEVELS: &[Level] = &[Level::Lines(4), Level::Lines(1)];
/// A flow from every point takes thousands of steps at each, so its picture
/// starts coarser than any other and is never smoothed.
const PHASE_LEVELS: &[Level] = &[
    Level::Blocks(32),
    Level::Blocks(16),
    Level::Blocks(8),
    Level::Blocks(FIELD_BLOCK),
];
/// How many of an orbit's dots in one pixel make it two thirds as bright as
/// it gets: one dot is plain to see, and a pixel an orbit keeps coming back
/// to stands out from one it passed once.
const ORBIT_HITS: f64 = 2.5;
const ESCAPE_LEVELS: &[Level] = &[
    Level::Blocks(16),
    Level::Blocks(8),
    Level::Blocks(4),
    Level::Blocks(2),
    Level::Blocks(1),
    Level::Smoothed,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Painted {
    serial: u64,
    camera: [u64; 4],
    area: Rect,
    scale: i32,
    on_card: bool,
    /// The time slider's share the flows in the line were run for.
    along: u64,
}

impl Painted {
    pub(crate) const fn running(self, along: f64) -> Self {
        Self {
            along: along.to_bits(),
            ..self
        }
    }
}

impl View<'_> {
    fn at_screen(&self, x: f64, y: f64) -> f64 {
        let (world_x, world_y) = self.placed.to_content((x, y));
        self.analysis.sample(Point::at(world_x, world_y))
    }
}

/// Builds the shared [`Chart`] whose axis spans match what `placed` maps to the plot's inner edges
/// inside the axis margins, keeping the linear map identical so curves land on the grid.
pub fn chart(placed: &Placed) -> Chart {
    let area = placed.area;
    let style = theme::plot_chart();
    let plot = Chart::lay_out(
        area,
        Axis::plain(Span::new(0.0, 1.0), "x"),
        Axis::plain(Span::new(0.0, 1.0), "y"),
        false,
        0,
        &style,
    )
    .plot;
    let (left, bottom) = placed.to_content((f64::from(plot.x), f64::from(plot.bottom())));
    let (right, top) = placed.to_content((f64::from(plot.right()), f64::from(plot.y)));
    let axis = |span: Span, name: &'static str| {
        Axis::plain(span, name)
            .ticked(Ticks::Numbers {
                spacing: GRID_SPACING,
            })
            .labelled(Labels::Along)
            .lined(Line::AtZero)
    };
    Chart::lay_out(
        area,
        axis(Span::new(left, right), "x"),
        axis(Span::new(bottom, top), "y"),
        false,
        0,
        &style,
    )
}

/// Make what the drawing paints under the crosshair current for `view` at
/// `scale` buffer pixels to the logical one, without refining its colour:
/// what the card needs to know before it draws the picture under the rest.
pub fn prepare(view: &View, scale: i32) {
    if view.backdrop.background.get() {
        return;
    }
    prepare_with(view, scale, &mut || {
        view.deadline
            .is_none_or(|deadline| Instant::now() < deadline)
    });
}

/// The same preparation with explicit work permits, so a test can stop at
/// any sample or cell without using a clock.
fn prepare_with(view: &View, scale: i32, permit: &mut impl FnMut() -> bool) {
    let Some(drawing) = view.analysis.drawing() else {
        return;
    };
    view.backdrop.require_magnitude(drawing == Drawing::Field);
    let mut key =
        identity(view.placed, view.serial, scale, view.backdrop.on_card.get()).running(view.along);
    key.area = view.area;
    let mut kept = view.backdrop.kept.borrow_mut();
    if kept.as_ref().is_none_or(|kept| kept.key != key) {
        *kept = Some(backdrop(view, drawing, key));
    }
    advance_preparation(kept.as_mut().expect("just prepared"), view, permit);
}

/// Draws the plot and returns `true` if finer refinement remains (requesting an immediate redraw
/// without the usual wait). When the GPU draws the backdrop, its underlying pixels are left
/// untouched.
pub fn draw(canvas: &mut Canvas, text: &Text, view: &View) -> bool {
    if view.backdrop.background.get() {
        return draw_scene(canvas, text, view);
    }
    draw_with(canvas, text, view, &mut || {
        view.deadline
            .is_none_or(|deadline| Instant::now() < deadline)
    })
}

fn draw_with(
    canvas: &mut Canvas,
    text: &Text,
    view: &View,
    permit: &mut impl FnMut() -> bool,
) -> bool {
    prepare_with(view, canvas.scale(), permit);
    let chart = chart(&view.placed);
    if view.backdrop.on_card() {
        chart.paint_frame_around_plot(canvas, text, None);
    } else {
        chart.paint_frame(canvas, text, None);
    }
    let Some(drawing) = view.analysis.drawing() else {
        return false;
    };
    let mut kept = view.backdrop.kept.borrow_mut();
    let kept = kept.as_mut().expect("prepared just above");
    if kept.preparing.is_none() {
        refine(kept, view);
    }
    search_on(kept, view, 0);
    let refining = kept.preparing.is_some() || kept.working.is_some() || kept.search.pending();
    // The colour goes under the grid, so the grid can still be read through
    // a field.
    canvas.clipped(chart.plot, |canvas| {
        for (block, colour) in &kept.shown {
            crate::work::checkpoint();
            canvas.fill_device(*block, *colour);
        }
        if let Some(working) = &kept.working {
            for (block, colour) in &working.blocks {
                crate::work::checkpoint();
                canvas.fill_device(*block, *colour);
            }
        }
    });
    chart.paint_scales(canvas, text);
    canvas.clipped(chart.plot, |canvas| match drawing {
        Drawing::Curve(var) => {
            curve(canvas, view, var, CurveSource::Expression, theme::CURVE);
        }
        Drawing::Equation(var) => {
            curve(
                canvas,
                view,
                var,
                CurveSource::Equation(EquationSide::Left),
                theme::CURVE,
            );
            curve(
                canvas,
                view,
                var,
                CurveSource::Equation(EquationSide::Right),
                theme::EQUATION_RIGHT,
            );
        }
        Drawing::Field | Drawing::Contour | Drawing::Path => {
            let colour = if drawing == Drawing::Path {
                theme::CURVE
            } else {
                theme::CONTOUR
            };
            stroked(canvas, &kept.strokes, colour);
        }
        Drawing::Vectors => {
            for ([from, to], colour) in &kept.arrows {
                crate::work::checkpoint();
                canvas.line(*from, *to, ARROW_WIDTH, *colour);
            }
            stroked(canvas, &kept.strokes, theme::CONTOUR);
        }
        Drawing::Family(var) => {
            let count = view.analysis.members.len();
            for index in 0..count {
                crate::work::checkpoint();
                curve(
                    canvas,
                    view,
                    var,
                    CurveSource::Member(index),
                    member_colour(index, count),
                );
            }
        }
        Drawing::Domain
        | Drawing::Escape
        | Drawing::Orbit(_)
        | Drawing::Cloud
        | Drawing::Phase
        | Drawing::Space
        | Drawing::Solid => {}
    });
    let found = kept.found.as_deref().unwrap_or_default();
    marks(canvas, &chart, view, drawing, found, &kept.solutions);
    pointer_readout(canvas, text, &chart, view, drawing, found, &kept.solutions);
    if view.pointer.is_none() {
        chart.paint_hint(canvas, text, crate::locale::text(HINT));
    }
    refining
}

/// Lay a drawing's kept strokes down as one shape, so a contour or a track
/// meets itself without a seam.
fn stroked(canvas: &mut Canvas, kept: &[[(f64, f64); 2]], colour: u32) {
    stroked_segments(canvas, kept.iter().copied(), colour);
}

fn stroked_segments(
    canvas: &mut Canvas,
    segments: impl IntoIterator<Item = [(f64, f64); 2]>,
    colour: u32,
) {
    let mut strokes = Strokes::new(CURVE_WIDTH);
    for [from, to] in segments {
        crate::work::checkpoint();
        strokes.segment(from, to);
    }
    strokes.draw(canvas, colour, 1.0);
}

/// A readout keeps its mathematical/inspection value and its owned UI wording separate.
#[derive(Clone, Debug)]
struct DisplayRow {
    raw: Row,
    name: Option<&'static str>,
    value: Option<seeddesk_app_services::regional::OwnedMessage>,
    numeric: Option<NumericReadout>,
}
#[derive(Clone, Debug)]
enum NumericReadout {
    Real(u64),
    Complex(u64, u64),
    Pair(u64, u64),
    Axis(&'static str, u64),
    Solution(&'static str, u64),
    Steps(u64),
}
impl NumericReadout {
    fn render(&self) -> String {
        match self {
            Self::Real(bits) => format::readout(f64::from_bits(*bits)),
            Self::Complex(re, im) => {
                format::complex_readout(f64::from_bits(*re), f64::from_bits(*im))
            }
            Self::Pair(across, up) => format!(
                "{}, {}",
                format::readout(f64::from_bits(*across)),
                format::readout(f64::from_bits(*up))
            ),
            Self::Axis(axis, bits) => format!("{axis} {}", format::readout(f64::from_bits(*bits))),
            Self::Solution(axis, bits) => {
                format!("{axis} = {}", format::number(f64::from_bits(*bits)))
            }
            Self::Steps(bits) => {
                let value = f64::from_bits(*bits);
                crate::locale::render(&crate::locale::owned(
                    "readout.steps",
                    &[("count", &format::readout(value))],
                    Some(value as u64),
                ))
            }
        }
    }
}
impl DisplayRow {
    fn fixed(name: &'static str, value: impl Into<String>) -> Self {
        Self {
            raw: Row::new(name, value),
            name: None,
            value: None,
            numeric: None,
        }
    }
    fn named(name: &'static str, value: impl Into<String>) -> Self {
        Self {
            raw: Row::new(name, value),
            name: Some(name),
            value: None,
            numeric: None,
        }
    }
    fn numerical(mut self, value: NumericReadout) -> Self {
        self.numeric = Some(value);
        self
    }
    fn rendered(&self) -> Row {
        let mut row = self.raw.clone();
        if let Some(key) = self.name {
            row.name = crate::locale::text(key).into();
        }
        if let Some(number) = &self.numeric {
            row.value = number.render();
        }
        if let Some(message) = &self.value {
            row.value = crate::locale::render(message);
        }
        row
    }
}

/// An immutable, fully keyed publication from the mathematical worker.
/// Partial colour levels remain partial; contour geometry and magnitude
/// become visible together only once their phase is complete.
#[derive(Debug)]
pub struct Scene {
    key: Painted,
    drawing: Drawing,
    magnitude: f64,
    magnitude_ready: bool,
    raster: Raster,
    strokes: Vec<[(f64, f64); 2]>,
    arrows: Vec<([(f64, f64); 2], u32)>,
    curves: Arc<Vec<PreparedCurve>>,
    marks: Arc<MarkSet>,
    note: Option<seeddesk_app_services::regional::OwnedMessage>,
    pointer: Option<(i32, i32)>,
    rows: Vec<DisplayRow>,
    dots: Vec<Mark>,
    probe: Option<[u64; 2]>,
    probe_rows: Vec<Row>,
    probe_values: Vec<(CurveSource, f64)>,
    pub refining: bool,
}
#[derive(Debug)]
struct PreparedCurve {
    var: Var,
    source: CurveSource,
    colour: u32,
    strokes: Vec<[(f64, f64); 2]>,
    boxes: Vec<Rect>,
}
#[derive(Debug)]
struct Mark {
    x: f64,
    y: f64,
    size: f64,
    colour: u32,
    width: f64,
    copied: Option<String>,
    id: Option<MarkId>,
}

/// Identifies a copyable mark: `Location` keeps a persistent `id` across discoveries, while
/// `Solution(usize)` indexes the fixed per-view solution list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MarkId {
    Location { id: u32, pole: bool },
    Solution(usize),
}

#[derive(Debug)]
struct MarkSet {
    key: Painted,
    marks: Vec<Mark>,
}

#[derive(Clone, Debug, PartialEq)]
struct PressedMark {
    key: Painted,
    id: MarkId,
    copied: String,
}

/// Manages shown vs pending marks: defers same-picture updates while hovering or pressed, and
/// applies new-picture sets immediately unless pressed. A press locks onto its initial target until
/// release.
#[derive(Debug, Default)]
struct MarkLane {
    list: StableList<Arc<MarkSet>, Option<PressedMark>>,
    /// Whether `list` shows new sets under a resting pointer.
    press_only: bool,
    held: bool,
    over: bool,
    /// Which way the next set is to be shown, once the press is let go.
    intended: Option<bool>,
    shown: Option<Arc<MarkSet>>,
}

impl MarkLane {
    fn show(&mut self, ready: Option<Arc<MarkSet>>) -> bool {
        ready.is_some_and(|ready| {
            self.shown = Some(ready);
            true
        })
    }

    fn offer(&mut self, set: Arc<MarkSet>) -> bool {
        let new_picture = self.shown.as_ref().is_none_or(|shown| shown.key != set.key);
        if self.held {
            // Never reset a held press to change display mode; defer until release.
            let _ = self.list.offer(set);
            self.intended = (new_picture != self.press_only).then_some(new_picture);
            return false;
        }
        if new_picture == self.press_only {
            let ready = self.list.offer(set);
            return self.show(ready);
        }
        self.switch(new_picture, Some(set))
    }

    fn switch(&mut self, press_only: bool, set: Option<Arc<MarkSet>>) -> bool {
        let pending = set.or_else(|| self.list.pending().cloned());
        self.list = if press_only {
            StableList::press_only()
        } else {
            StableList::default()
        };
        self.press_only = press_only;
        let ready = self.list.pointer(self.over);
        let mut changed = self.show(ready);
        if let Some(pending) = pending {
            let ready = self.list.offer(pending);
            changed |= self.show(ready);
        }
        changed
    }

    fn pointer(&mut self, over: bool) -> bool {
        self.over = over;
        let ready = self.list.pointer(over);
        self.show(ready)
    }

    fn press(&mut self, captured: Option<PressedMark>) {
        self.held = true;
        self.list.press(captured);
    }

    /// What the press took hold of, before anything waiting is shown.
    fn release(&mut self) -> Option<PressedMark> {
        self.held = false;
        self.list.release().flatten()
    }

    fn settle(&mut self) -> bool {
        if let Some(press_only) = self.intended.take() {
            self.switch(press_only, None)
        } else {
            let ready = self.list.take_ready();
            self.show(ready)
        }
    }

    fn waiting(&self) -> Option<&'static str> {
        self.list.pending()?;
        // Once the press is let go, the pointer resting on the plot still
        // holds them, unless they answer a newly typed line.
        let hover = self.over && !self.intended.unwrap_or(self.press_only);
        if hover {
            Some("newer finds are marked once the pointer leaves the plot")
        } else if self.held {
            Some("newer finds are marked once the button is let go")
        } else {
            None
        }
    }
}
pub(crate) fn identity(placed: Placed, serial: u64, scale: i32, on_card: bool) -> Painted {
    Painted {
        serial,
        camera: [
            placed.at().0.to_bits(),
            placed.at().1.to_bits(),
            placed.scale().0.to_bits(),
            placed.scale().1.to_bits(),
        ],
        area: placed.area,
        scale,
        on_card,
        along: 1.0_f64.to_bits(),
    }
}
/// Map cached logical screen geometry into the current plot camera. Colour
/// blocks are device rectangles; points marked on curves are already in world
/// coordinates and the chart projects them directly with its current camera.
#[derive(Clone, Copy)]
struct CameraDelta {
    scale: (f64, f64),
    offset: (f64, f64),
}
impl CameraDelta {
    fn between(key: Painted, current: Placed) -> Option<Self> {
        let old_scale = (f64::from_bits(key.camera[2]), f64::from_bits(key.camera[3]));
        let old_at = (f64::from_bits(key.camera[0]), f64::from_bits(key.camera[1]));
        let old = ZoomPan::new(crate::camera::SETUP)
            .showing(old_scale, old_at)
            .place(key.area, None);
        let scale = (
            current.scale().0 / old_scale.0,
            current.scale().1 / old_scale.1,
        );
        let mapped_anchor = current.to_window(old_at);
        let anchor = old.anchor();
        let delta = Self {
            scale,
            offset: (
                mapped_anchor.0 - anchor.0 * scale.0,
                mapped_anchor.1 - anchor.1 * scale.1,
            ),
        };
        (scale.0.is_finite()
            && scale.0 > 0.0
            && scale.1.is_finite()
            && scale.1 > 0.0
            && delta.offset.0.is_finite()
            && delta.offset.1.is_finite())
        .then_some(delta)
    }
    fn identity(self) -> bool {
        self.scale == (1.0, 1.0) && self.offset == (0.0, 0.0)
    }
    fn point(self, point: (f64, f64)) -> Option<(f64, f64)> {
        let point = (
            point.0.mul_add(self.scale.0, self.offset.0),
            point.1.mul_add(self.scale.1, self.offset.1),
        );
        (point.0.is_finite() && point.1.is_finite()).then_some(point)
    }
    fn segment(self, [from, to]: [(f64, f64); 2]) -> Option<[(f64, f64); 2]> {
        Some([self.point(from)?, self.point(to)?])
    }
    fn strokes(self, canvas: &mut Canvas, strokes: &[[(f64, f64); 2]], colour: u32) {
        if self.identity() {
            stroked(canvas, strokes, colour);
        } else {
            stroked_segments(
                canvas,
                strokes.iter().filter_map(|stroke| self.segment(*stroke)),
                colour,
            );
        }
    }
    /// The device pixel of a picture drawn at `source` scale whose middle
    /// is where device pixel `drawn` at `scale` is now, along one `axis`.
    fn back(self, drawn: i32, axis: usize, scale: i32, source: i32) -> f64 {
        let (zoom, offset) = if axis == 0 {
            (self.scale.0, self.offset.0)
        } else {
            (self.scale.1, self.offset.1)
        };
        let now = (f64::from(drawn) + 0.5) / f64::from(scale);
        ((now - offset) / zoom * f64::from(source)).floor()
    }
}

/// Top byte of each pixel encodes Canvas::fill_device high-contrast mode (0 = uncovered).
#[derive(Debug, Default)]
struct Raster {
    area: Rect,
    pixels: Vec<u32>,
}

/// What the top byte of a [`Raster`]'s pixel says about its block.
const EDGE_INK: u32 = 1;
const FILL_INK: u32 = 2;

impl Raster {
    /// `blocks`, in the device pixels of `scale`, laid into `area`.
    fn of<'a>(blocks: impl Iterator<Item = &'a (Rect, u32)>, area: Rect, scale: i32) -> Self {
        let (Ok(width), Ok(height)) = (usize::try_from(area.width), usize::try_from(area.height))
        else {
            return Self::default();
        };
        let mut pixels = vec![0_u32; width * height];
        for (block, colour) in blocks {
            crate::work::checkpoint();
            let ink = match seeddesk_ui::appearance::Ink::of_box(
                i64::from(block.width),
                i64::from(block.height),
                i64::from(2 * scale),
            ) {
                seeddesk_ui::appearance::Ink::Edge => EDGE_INK,
                _ => FILL_INK,
            };
            let kept = (colour & 0x00ff_ffff) | (ink << 24);
            let part = block.intersect(area);
            if part.is_empty() {
                continue;
            }
            // Inside the area, by the intersection above.
            #[allow(clippy::cast_sign_loss)]
            let (left, run) = ((part.x - area.x) as usize, part.width as usize);
            for y in part.y..part.bottom() {
                #[allow(clippy::cast_sign_loss)]
                let start = (y - area.y) as usize * width + left;
                pixels[start..start + run].fill(kept);
            }
        }
        Self { area, pixels }
    }

    /// Lay the picture into the plot's `clip`, moved by `delta` from where it
    /// was worked out at `source` scale: row by row where nothing moved, and
    /// a pixel from the middle of where each one was while the view moves.
    fn paint(&self, canvas: &mut Canvas, delta: CameraDelta, source: i32, clip: Rect) {
        if self.pixels.is_empty() {
            return;
        }
        let contrast = seeddesk_ui::appearance::high_contrast();
        let present = |kept: u32| {
            let ink = kept >> 24;
            if ink == 0 {
                return None;
            }
            let colour = (kept & 0x00ff_ffff) | (0xff << 24);
            let colour = if contrast {
                let ink = if ink == EDGE_INK {
                    seeddesk_ui::appearance::Ink::Edge
                } else {
                    seeddesk_ui::appearance::Ink::Fill
                };
                seeddesk_ui::appearance::presented_argb(colour, ink)
            } else {
                colour
            };
            Some(colour.to_le_bytes())
        };
        #[allow(clippy::cast_sign_loss)]
        let width = self.area.width as usize;
        let scale = canvas.scale();
        if delta.identity() && source == scale {
            let area = self.area.intersect(clip);
            for y in area.y..area.bottom() {
                crate::work::checkpoint();
                let Some((start, row)) = canvas.device_row(y, area.x, area.right()) else {
                    continue;
                };
                // Inside the area, by the intersection above.
                #[allow(clippy::cast_sign_loss)]
                let from = (y - self.area.y) as usize * width + (start - self.area.x) as usize;
                for (drawn, kept) in row.chunks_exact_mut(4).zip(&self.pixels[from..]) {
                    if let Some(bytes) = present(*kept) {
                        drawn.copy_from_slice(&bytes);
                    }
                }
            }
            return;
        }
        let within = |at: f64, start: i32, length: i32| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            (at >= f64::from(start) && at < f64::from(start + length))
                .then(|| (at as i64 - i64::from(start)) as usize)
        };
        let columns: Vec<Option<usize>> = (clip.x..clip.right())
            .map(|x| {
                within(
                    delta.back(x, 0, scale, source),
                    self.area.x,
                    self.area.width,
                )
            })
            .collect();
        for y in clip.y..clip.bottom() {
            crate::work::checkpoint();
            let Some(row_from) = within(
                delta.back(y, 1, scale, source),
                self.area.y,
                self.area.height,
            ) else {
                continue;
            };
            let Some((start, row)) = canvas.device_row(y, clip.x, clip.right()) else {
                continue;
            };
            #[allow(clippy::cast_sign_loss)]
            let skipped = (start - clip.x) as usize;
            let source_row = &self.pixels[row_from * width..(row_from + 1) * width];
            for (drawn, column) in row.chunks_exact_mut(4).zip(&columns[skipped..]) {
                if let Some(bytes) = column.and_then(|column| present(source_row[column])) {
                    drawn.copy_from_slice(&bytes);
                }
            }
        }
    }
}

impl Scene {
    fn matches(&self, view: &View) -> bool {
        let mut key = identity(
            view.placed,
            view.serial,
            self.key.scale,
            view.backdrop.on_card.get(),
        )
        .running(view.along);
        key.area = view.area;
        self.key == key
    }
    fn readout(&self, text: &Text, view: &View) -> Option<ReadoutBox> {
        let pointer = view.pointer?;
        if !chart(&view.placed).plot.holds_pixel(pointer.0, pointer.1) {
            return None;
        }
        Some(readout::lay_out(
            text,
            &Readout {
                heading: None,
                lead: None,
                rows: if self.rows.is_empty() {
                    let (x, y) = view
                        .placed
                        .to_content((f64::from(pointer.0), f64::from(pointer.1)));
                    vec![
                        Row::new("x", format::readout(x)),
                        Row::new("y", format::readout(y)),
                    ]
                } else {
                    self.rows.iter().map(DisplayRow::rendered).collect()
                },
            },
            Anchor::Corner {
                area: view.area,
                pointer,
            },
            theme::plot_readout(),
        ))
    }
}
impl Backdrop {
    /// Reveal a busy hint only after work remains pending across one frame.
    /// Replacing an outstanding request keeps an established marker steady.
    fn busy_feedback(&self, busy: bool) -> (bool, bool) {
        if !busy {
            self.busy_frames.set(0);
            return (false, false);
        }
        let frames = self.busy_frames.get();
        self.busy_frames.set(frames.saturating_add(1).min(2));
        (frames > 0, frames == 0)
    }
    pub fn background() -> Self {
        Self {
            background: Cell::new(true),
            ..Self::default()
        }
    }
    pub(crate) fn want(&self, key: Painted) {
        self.wanted.set(Some(key));
    }
    pub fn clear(&self) {
        self.wanted.set(None);
        self.busy_frames.set(0);
        self.scene.borrow_mut().take();
        let mut lane = self.marks.borrow_mut();
        let over = lane.over;
        *lane = MarkLane::default();
        lane.over = over;
    }

    /// A press on the plot: take hold of the copyable mark within reach of
    /// `pointer` among those on show for the picture of analysis `serial`,
    /// or of nothing, before anything newer can arrive.
    pub fn press_mark(&self, placed: Placed, pointer: (i32, i32), serial: u64) {
        let captured = self.marks.borrow().shown.as_ref().and_then(|shown| {
            if shown.key != identity(placed, serial, shown.key.scale, self.on_card.get()) {
                return None;
            }
            let pointer = (f64::from(pointer.0), f64::from(pointer.1));
            shown
                .marks
                .iter()
                .filter_map(|mark| {
                    let (x, y) = placed.to_window((mark.x, mark.y));
                    let distance = (x - pointer.0).hypot(y - pointer.1);
                    Some((distance, mark.id?, mark.copied.as_ref()?))
                })
                .filter(|(distance, _, _)| *distance <= ZERO_REACH)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, id, copied)| PressedMark {
                    key: shown.key,
                    id,
                    copied: copied.clone(),
                })
        });
        self.marks.borrow_mut().press(captured);
    }

    /// Releases a plot press and copies the captured mark only if the same picture and mark remain
    /// shown and release lands within reach of it—never copying a mark that arrived while pressed.
    pub fn release_mark(
        &self,
        analysis: &Analysis,
        placed: Placed,
        pointer: (i32, i32),
        serial: u64,
        click: bool,
    ) -> Option<String> {
        if !self.background.get() {
            return click
                .then(|| mark_near(self, analysis, placed, pointer, serial))
                .flatten();
        }
        let mut lane = self.marks.borrow_mut();
        let pressed = lane.release();
        let copied = pressed.filter(|_| click).and_then(|pressed| {
            let shown = lane.shown.as_ref()?;
            if shown.key != pressed.key
                || shown.key != identity(placed, serial, shown.key.scale, self.on_card.get())
            {
                return None;
            }
            let mark = shown.marks.iter().find(|mark| {
                mark.id == Some(pressed.id) && mark.copied.as_ref() == Some(&pressed.copied)
            })?;
            let (x, y) = placed.to_window((mark.x, mark.y));
            ((x - f64::from(pointer.0)).hypot(y - f64::from(pointer.1)) <= ZERO_REACH)
                .then_some(pressed.copied)
        });
        lane.settle();
        copied
    }

    /// The line was changed: a press under way copies nothing, whatever it
    /// held, and marks waiting to be shown belong to the old picture.
    pub fn forget_press(&self) {
        let mut lane = self.marks.borrow_mut();
        lane.held = false;
        lane.intended = None;
        lane.list.reset();
        let over = lane.over;
        let _ = lane.list.pointer(over);
    }

    /// The pointer came onto the plot or left it. Answers whether marks
    /// that waited for it to leave are now on show.
    pub fn pointer_over_plot(&self, over: bool) -> bool {
        let mut lane = self.marks.borrow_mut();
        if lane.over == over {
            return false;
        }
        lane.pointer(over)
    }

    /// A press that ends without being let go on the plot copies nothing.
    pub fn drop_press(&self) -> bool {
        let mut lane = self.marks.borrow_mut();
        if !lane.held {
            return false;
        }
        let _ = lane.release();
        lane.settle()
    }

    /// Prepare the drawing of picture `placed`/`serial` and leave a search
    /// of it running for work of `generation`, as a slice that ran out of
    /// time does.
    #[cfg(test)]
    pub(crate) fn search_running_for_test(
        &self,
        analysis: &Analysis,
        placed: Placed,
        serial: u64,
        generation: u64,
    ) {
        let view = View {
            area: placed.area,
            analysis,
            placed,
            pointer: None,
            backdrop: self,
            serial,
            deadline: None,
            along: 1.0,
        };
        prepare_with(&view, 1, &mut || false);
        let mut kept = self.kept.borrow_mut();
        let kept = kept.as_mut().expect("a complex value is drawn");
        begin_search(kept, &view, generation);
    }

    #[cfg(test)]
    pub(crate) fn search_for_test(&self) -> &'static str {
        match self.kept.borrow().as_ref().map(|kept| &kept.search) {
            None | Some(Search::NotStarted) => "not started",
            Some(Search::Running { .. }) => "running",
            Some(Search::Aborted) => "aborted",
            Some(Search::Done { .. }) => "done",
        }
    }

    /// The worker's own cleanup when the request for picture `key`, of this
    /// generation of its work, was cancelled: put down its search, and only
    /// its search, if the drawing kept is that picture's.
    pub(crate) fn abort_search(&self, key: Painted, generation: u64) {
        if let Some(kept) = self.kept.borrow_mut().as_mut() {
            if kept.key == key
                && matches!(kept.search, Search::Running { generation: owner, .. } if owner == generation)
            {
                kept.search = Search::Aborted;
            }
        }
    }

    /// Put down a search left waiting between slices for a request that
    /// newer work has since replaced.
    pub(crate) fn retire_search(&self, current: u64) {
        if let Some(kept) = self.kept.borrow_mut().as_mut() {
            if matches!(kept.search, Search::Running { generation, .. } if generation != current) {
                kept.search = Search::Aborted;
            }
        }
    }
    pub fn accept(&self, scene: Arc<Scene>) -> bool {
        if self.wanted.get() != Some(scene.key) {
            return false;
        }
        // Clear grace frame (1) on reply, but keep an active hint (>= 2) steady across
        // replacements.
        if self.busy_frames.get() == 1 {
            self.busy_frames.set(0);
        }
        self.marks.borrow_mut().offer(Arc::clone(&scene.marks));
        *self.scene.borrow_mut() = Some(scene);
        true
    }
    pub(crate) fn remember_computed(&self, scene: Arc<Scene>) {
        *self.scene.borrow_mut() = Some(scene);
    }
    #[cfg(test)]
    pub fn scene_for_test(&self) -> Option<Arc<Scene>> {
        self.scene.borrow().as_ref().map(Arc::clone)
    }
    #[cfg(test)]
    pub fn scene_key(&self) -> Option<Painted> {
        self.scene.borrow().as_ref().map(|scene| scene.key)
    }
}

/// Only the executor calls this: every numerical sample, root search and
/// expression-dependent readout is prepared here, outside the window loop.
#[allow(clippy::too_many_arguments)]
pub fn compute_scene(
    backdrop: &mut Backdrop,
    analysis: &Analysis,
    placed: Placed,
    serial: u64,
    scale: i32,
    on_card: bool,
    pointer: Option<(i32, i32)>,
    probe: Option<[u64; 2]>,
    generation: u64,
    along: f64,
) -> Scene {
    backdrop.draw_on_card(on_card);
    let view = View {
        area: placed.area,
        analysis,
        placed,
        pointer,
        backdrop,
        serial,
        deadline: Some(Instant::now() + crate::paint::REFINING),
        along,
    };
    let key = identity(placed, serial, scale, on_card).running(along);
    let previous = backdrop
        .scene
        .borrow()
        .as_ref()
        .filter(|scene| scene.key == key)
        .map(|scene| Arc::clone(&scene.curves));
    prepare(&view, scale);
    let mut held = backdrop.kept.borrow_mut();
    let kept = held.as_mut().expect("plot job has a drawing");
    if kept.preparing.is_none() {
        refine(kept, &view);
    }
    search_on(kept, &view, generation);
    let drawing = kept.drawing;
    let curves = previous.unwrap_or_else(|| {
        let sources: Vec<(Var, CurveSource, u32)> = match drawing {
            Drawing::Curve(var) => vec![(var, CurveSource::Expression, theme::CURVE)],
            Drawing::Equation(var) => vec![
                (var, CurveSource::Equation(EquationSide::Left), theme::CURVE),
                (
                    var,
                    CurveSource::Equation(EquationSide::Right),
                    theme::EQUATION_RIGHT,
                ),
            ],
            Drawing::Family(var) => (0..analysis.members.len())
                .map(|index| {
                    (
                        var,
                        CurveSource::Member(index),
                        member_colour(index, analysis.members.len()),
                    )
                })
                .collect(),
            _ => Vec::new(),
        };
        Arc::new(
            sources
                .into_iter()
                .map(|(var, source, colour)| {
                    crate::work::checkpoint();
                    let (low, high) = if var == Var::Y {
                        (view.area.y, view.area.bottom())
                    } else {
                        (view.area.x, view.area.right())
                    };
                    PreparedCurve {
                        var,
                        source,
                        colour,
                        strokes: curve_strokes(&view, var, source, scale),
                        boxes: curve_boxes(&view, var, source, low + (high - low) / 2, high - low),
                    }
                })
                .collect(),
        )
    });
    let mut marks = Vec::new();
    let mut add = |x, y, size, colour, width, copied: Option<(String, MarkId)>| {
        let (copied, id) = copied.unzip();
        marks.push(Mark {
            x,
            y,
            size,
            colour,
            width,
            copied,
            id,
        })
    };
    match drawing {
        Drawing::Curve(_) | Drawing::Equation(_) => {
            for (index, value) in analysis.marked().iter().chain(&kept.solutions).enumerate() {
                if let Some((x, y)) = solution_point(analysis, drawing, *value) {
                    add(
                        x,
                        y,
                        4.0,
                        theme::ROOT,
                        2.0,
                        Some((format::copied_number(*value), MarkId::Solution(index))),
                    );
                }
            }
        }
        Drawing::Domain => {
            for one in &kept.located {
                let found = one.found;
                add(
                    found.at.re,
                    found.at.im,
                    4.5,
                    theme::PLOT_BACKGROUND,
                    0.0,
                    None,
                );
                add(
                    found.at.re,
                    found.at.im,
                    3.5,
                    if found.pole {
                        theme::EQUATION_RIGHT
                    } else {
                        theme::ROOT
                    },
                    1.5,
                    Some((
                        found.copied(),
                        MarkId::Location {
                            id: one.id,
                            pole: found.pole,
                        },
                    )),
                );
            }
        }
        Drawing::Vectors => {
            for (x, y) in analysis.starts() {
                add(x, y, 4.0, theme::ROOT, 0.0, None);
            }
        }
        Drawing::Path => {
            if let Some((from, _)) = analysis.path_range() {
                let (x, y) = analysis.trace(from);
                add(x, y, 4.0, theme::ROOT, 0.0, None);
            }
        }
        _ => {}
    }
    let found = kept.found.as_deref().unwrap_or_default();
    let rows = pointer.map_or_else(Vec::new, |pointer| {
        readout_messages(
            &view,
            drawing,
            found,
            &kept.solutions,
            (f64::from(pointer.0), f64::from(pointer.1)),
        )
    });
    let mut dots = Vec::new();
    if let (Some(pointer), Drawing::Curve(var) | Drawing::Equation(var)) = (pointer, drawing) {
        let (x, y) = placed.to_content((f64::from(pointer.0), f64::from(pointer.1)));
        let along = if var == Var::X { x } else { y };
        let sources = if matches!(drawing, Drawing::Curve(_)) {
            vec![(CurveSource::Expression, theme::ROOT)]
        } else {
            vec![
                (CurveSource::Equation(EquationSide::Left), theme::CURVE),
                (
                    CurveSource::Equation(EquationSide::Right),
                    theme::EQUATION_RIGHT,
                ),
            ]
        };
        for (source, colour) in sources {
            crate::work::checkpoint();
            let value = source.sample(analysis, Point::of(var, along));
            if value.is_finite() {
                let (x, y) = if var == Var::X {
                    (along, value)
                } else {
                    (value, along)
                };
                dots.push(Mark {
                    x,
                    y,
                    size: 3.5,
                    colour,
                    width: 0.0,
                    copied: None,
                    id: None,
                });
            }
        }
    }
    let mut probe_values = Vec::new();
    let probe_rows = probe.map_or_else(Vec::new, |bits| {
        let at = (f64::from_bits(bits[0]), f64::from_bits(bits[1]));
        if let Drawing::Curve(var) | Drawing::Equation(var) = drawing {
            let (x, y) = placed.to_content(at);
            let along = if var == Var::X { x } else { y };
            for curve in curves.iter() {
                probe_values.push((
                    curve.source,
                    curve.source.sample(analysis, Point::of(var, along)),
                ));
            }
        }
        readout_rows(&view, drawing, found, &kept.solutions, at)
    });
    let magnitude_ready = kept
        .preparing
        .as_ref()
        .is_none_or(|preparing| preparing.sampled == MAGNITUDE_SAMPLES);
    let refining = kept.preparing.is_some() || kept.working.is_some() || kept.search.pending();
    let magnitude = kept.magnitude;
    let working = kept
        .working
        .as_ref()
        .map_or(&[][..], |working| &working.blocks);
    let raster = Raster::of(
        kept.shown.iter().chain(working),
        device_area(placed.area, scale),
        scale,
    );
    let strokes = kept.strokes.clone();
    let arrows = kept.arrows.clone();
    drop(held);
    Scene {
        key,
        drawing,
        magnitude,
        magnitude_ready,
        raster,
        strokes,
        arrows,
        curves,
        marks: Arc::new(MarkSet { key, marks }),
        note: backdrop.found_note_message(serial),
        pointer,
        rows,
        dots,
        probe,
        probe_rows,
        probe_values,
        refining,
    }
}

fn draw_scene(canvas: &mut Canvas, text: &Text, view: &View) -> bool {
    let chart = chart(&view.placed);
    if view.backdrop.on_card() {
        chart.paint_frame_around_plot(canvas, text, None);
    } else {
        chart.paint_frame(canvas, text, None);
    }
    let scene = view.backdrop.scene.borrow();
    if let Some(scene) = scene.as_ref() {
        let delta = CameraDelta::between(scene.key, view.placed);
        canvas.clipped(chart.plot, |canvas| {
            if let Some(delta) = delta {
                let clip = device_area(chart.plot, canvas.scale());
                scene.raster.paint(canvas, delta, scene.key.scale, clip);
            }
        });
        chart.paint_scales(canvas, text);
        canvas.clipped(chart.plot, |canvas| {
            if let Some(delta) = delta {
                delta.strokes(
                    canvas,
                    &scene.strokes,
                    if scene.drawing == Drawing::Path {
                        theme::CURVE
                    } else {
                        theme::CONTOUR
                    },
                );
                for (segment, colour) in &scene.arrows {
                    if let Some([from, to]) = delta.segment(*segment) {
                        canvas.line(from, to, ARROW_WIDTH, *colour);
                    }
                }
                for curve in scene.curves.iter() {
                    delta.strokes(canvas, &curve.strokes, curve.colour);
                }
            }
            // The marks on show, which a press copies from: they may be of an
            // older slice of the search than the colour is.
            let lane = view.backdrop.marks.borrow();
            for mark in lane.shown.iter().flat_map(|shown| &shown.marks) {
                chart.paint_point(canvas, mark.x, mark.y, mark.size, mark.colour, mark.width);
            }
        });
        if let Some((x, y)) = view.pointer {
            if chart.plot.holds_pixel(x, y) {
                chart.paint_crosshair(canvas, x, y);
            }
        }
        canvas.clipped(chart.plot, |canvas| {
            if scene.pointer == view.pointer {
                for mark in &scene.dots {
                    chart.paint_point(canvas, mark.x, mark.y, mark.size, mark.colour, mark.width);
                }
            }
        });
        if let Some(reading) = scene.readout(text, view) {
            reading.paint(canvas, text);
        }
    } else {
        chart.paint_scales(canvas, text);
        if let Some((x, y)) = view.pointer {
            if chart.plot.holds_pixel(x, y) {
                chart.paint_crosshair(canvas, x, y);
            }
        }
    }
    let busy = scene.as_ref().is_none_or(|scene| {
        !scene.matches(view) || scene.pointer != view.pointer || scene.refining
    });
    let (show_busy, followup) = view.backdrop.busy_feedback(busy);
    if show_busy || view.pointer.is_none() {
        chart.paint_hint(
            canvas,
            text,
            if show_busy {
                crate::locale::text("Calculating…")
            } else {
                crate::locale::text(HINT)
            },
        );
    }
    followup
}

impl Backdrop {
    pub fn requested_on_card(&self) -> bool {
        self.on_card.get()
    }
    pub fn draw_on_card(&self, on_card: bool) {
        self.on_card.set(on_card);
    }

    pub fn on_card(&self) -> bool {
        self.on_card.get() && (!self.needs_magnitude.get() || self.magnitude_ready())
    }

    pub fn require_magnitude(&self, required: bool) {
        self.needs_magnitude.set(required);
    }
    #[cfg(test)]
    pub fn uses_worker(&self) -> bool {
        self.background.get()
    }
    pub fn retained_note(&self) -> Option<String> {
        self.scene
            .borrow()
            .as_ref()
            .and_then(|scene| scene.note.as_ref().map(crate::locale::render))
    }

    /// Whether the final magnitude is available for a GPU field. Until then
    /// its area is painted normally, without a temporary colour scale.
    pub fn magnitude_ready(&self) -> bool {
        if self.background.get() {
            return self
                .scene
                .borrow()
                .as_ref()
                .is_some_and(|scene| scene.magnitude_ready);
        }
        self.kept.borrow().as_ref().is_some_and(|kept| {
            kept.preparing
                .as_ref()
                .is_none_or(|preparing| preparing.sampled == MAGNITUDE_SAMPLES)
        })
    }

    /// The typical size of the values of the field kept, which its colours
    /// are scaled to, or one when there is none.
    pub fn magnitude(&self) -> f64 {
        if self.background.get() {
            return self
                .scene
                .borrow()
                .as_ref()
                .map_or(1.0, |scene| scene.magnitude);
        }
        self.kept
            .borrow()
            .as_ref()
            .map_or(1.0, |kept| kept.magnitude)
    }

    /// Note for under the answer about visible curve zeros, equation intersections, or complex
    /// zeros/poles when the kept drawing matches `serial` and searched for them.
    pub fn found_note_at(&self, serial: u64, placed: Placed) -> Option<String> {
        if self.background.get()
            && self.scene.borrow().as_ref().is_none_or(|scene| {
                scene.key != identity(placed, serial, scene.key.scale, self.on_card.get())
            })
        {
            return None;
        }
        let note = self.found_note_message(serial)?;
        // The list is the newest the search has found; the marks on show may
        // be older while the pointer rests on the plot.
        let waiting = self.marks.borrow().waiting();
        Some(crate::locale::render(&if let Some(waiting) = waiting {
            crate::locale::owned("{found}; {qualification}", &[], None)
                .with_message_argument("found", note)
                .with_message_argument("qualification", crate::locale::owned(waiting, &[], None))
        } else {
            note
        }))
    }
    #[cfg(test)]
    pub fn found_note(&self, serial: u64) -> Option<String> {
        self.found_note_message(serial)
            .as_ref()
            .map(crate::locale::render)
    }
    fn found_note_message(
        &self,
        serial: u64,
    ) -> Option<seeddesk_app_services::regional::OwnedMessage> {
        if self.background.get() {
            return self
                .scene
                .borrow()
                .as_ref()
                .filter(|scene| scene.key.serial == serial)
                .and_then(|scene| scene.note.clone());
        }
        let kept = self.kept.borrow();
        let kept = kept.as_ref()?;
        if kept.key.serial != serial {
            return None;
        }
        if let Drawing::Curve(var) | Drawing::Equation(var) = kept.drawing {
            let count = kept.solutions.len();
            if count == 0 {
                return None;
            }
            let written: Vec<String> = kept
                .solutions
                .iter()
                .take(ZEROS_LISTED)
                .map(|value| format::number(*value))
                .collect();
            let values = if count > ZEROS_LISTED {
                crate::locale::owned(
                    "readout.list_more",
                    &[("values", &written.join(", "))],
                    Some((count - ZEROS_LISTED) as u64),
                )
            } else {
                crate::locale::owned("{values}", &[("values", &written.join(", "))], None)
            };
            return Some(
                crate::locale::owned(
                    if matches!(kept.drawing, Drawing::Curve(_)) {
                        "view.zeros"
                    } else {
                        "view.solutions"
                    },
                    &[("variable", var.name())],
                    Some(count as u64),
                )
                .with_message_argument("values", values),
            );
        }
        if kept.drawing != Drawing::Domain {
            return None;
        }
        let found = kept.found.as_ref()?;
        let listed = |pole: bool| {
            let all: Vec<&Found> = found.iter().filter(|one| one.pole == pole).collect();
            let written: Vec<String> = all
                .iter()
                .take(ZEROS_LISTED)
                .map(|one| one.written())
                .collect();
            let values = if all.len() > ZEROS_LISTED {
                crate::locale::owned(
                    "readout.list_more",
                    &[("values", &written.join(", "))],
                    Some((all.len() - ZEROS_LISTED) as u64),
                )
            } else {
                crate::locale::owned("{values}", &[("values", &written.join(", "))], None)
            };
            (all.len(), values)
        };
        let (zeros, zeros_written) = listed(false);
        let (poles, poles_written) = listed(true);
        let (outcome, non_isolated) = kept.search.outcome()?;
        let nothing = zeros == 0 && poles == 0;
        let unresolved = matches!(outcome, Outcome::Unresolved { .. });
        let zeros = if zeros == 0 {
            crate::locale::owned(
                if non_isolated {
                    "nought wherever it has a value, so its zeros are not separate points"
                } else if unresolved && poles == 0 {
                    "the search could not resolve some locations in this view"
                } else {
                    "no zeros found in view"
                },
                &[],
                None,
            )
        } else {
            crate::locale::owned("view.domain.zeros", &[], Some(zeros as u64))
                .with_message_argument("values", zeros_written)
        };
        let found = if poles == 0 {
            zeros
        } else {
            crate::locale::owned("view.domain.poles", &[], Some(poles as u64))
                .with_message_argument("values", poles_written)
                .with_message_argument("zeros", zeros)
        };
        let qualification = match outcome {
            Outcome::ApproximateDone => return Some(found),
            Outcome::Unresolved { .. } if nothing => return Some(found),
            Outcome::Pending => "still searching",
            Outcome::Limited64 => "only the first 64 found are listed",
            Outcome::Unresolved {
                reason: Unsettled::Precision,
                ..
            } => "some locations could not be separated at this precision",
            Outcome::Unresolved {
                reason: Unsettled::Invalid,
                ..
            } => "some parts of this view could not be searched",
            Outcome::Unavailable => "this computer could not finish searching this view",
        };
        Some(
            crate::locale::owned("{found}; {qualification}", &[], None)
                .with_message_argument("found", found)
                .with_message_argument(
                    "qualification",
                    crate::locale::owned(qualification, &[], None),
                ),
        )
    }
}

fn domain_search(view: &View) -> DomainSearch {
    let area = view.area;
    let (left, top) = view
        .placed
        .to_content((f64::from(area.x), f64::from(area.y)));
    let (right, bottom) = view
        .placed
        .to_content((f64::from(area.right()), f64::from(area.bottom())));
    let cells = |pixels: i32| usize::try_from(pixels / ZERO_CELL).unwrap_or(0).max(1);
    DomainSearch::new(
        view.analysis
            .statement
            .as_ref()
            .map(|statement| (&statement.left, statement.right.as_ref())),
        view.analysis.angle,
        (left, bottom),
        (right, top),
        (cells(area.width), cells(area.height)),
    )
}

fn begin_search(kept: &mut Kept, view: &View, generation: u64) {
    let search = Search::running(generation, view);
    if matches!(
        search,
        Search::Done {
            outcome: Outcome::Unavailable,
            ..
        }
    ) {
        // Publish empty results immediately so allocation failure is visible before the first step.
        kept.located.clear();
        kept.found = Some(Vec::new());
    }
    kept.search = search;
}

/// Resumes complex zero/pole search until the view's deadline once the first colour level is ready
/// (or immediately when `on_card`); `generation` identifies the worker pass.
fn search_on(kept: &mut Kept, view: &View, generation: u64) {
    if kept.drawing != Drawing::Domain || !(kept.key.on_card || kept.pictured) {
        return;
    }
    if matches!(kept.search, Search::NotStarted | Search::Aborted) {
        begin_search(kept, view, generation);
    }
    let Search::Running {
        generation: owner,
        search,
    } = &mut kept.search
    else {
        return;
    };
    *owner = generation;
    let search = &mut search[0];
    let finished = search.advance(
        &|z| view.analysis.sample_complex(Point::at(z.re, z.im)),
        &mut || {
            view.deadline
                .is_none_or(|deadline| Instant::now() < deadline)
        },
    );
    kept.located = search.found();
    kept.found = Some(kept.located.iter().map(|one| one.found).collect());
    if finished {
        kept.search = Search::Done {
            outcome: search.outcome(),
            non_isolated: search.non_isolated(),
        };
    }
}

/// Start a cache for the drawing. An implicit contour is prepared in slices;
/// paths and arrow trajectories keep their existing whole preparation.
fn backdrop(view: &View, drawing: Drawing, key: Painted) -> Kept {
    let preparing =
        matches!(drawing, Drawing::Field | Drawing::Contour).then(ContourPreparation::default);
    let magnitude = 1.0;
    let (levels, strokes) = match drawing {
        // The card works out every level of a picture of the plane at once.
        Drawing::Field if key.on_card => (&[][..], Vec::new()),
        Drawing::Domain | Drawing::Escape | Drawing::Phase if key.on_card => (&[][..], Vec::new()),
        Drawing::Phase => (PHASE_LEVELS, Vec::new()),
        Drawing::Space | Drawing::Solid => (&[][..], Vec::new()),
        Drawing::Field => (FIELD_LEVELS, Vec::new()),
        Drawing::Contour => (&[][..], Vec::new()),
        Drawing::Domain => (DOMAIN_LEVELS, Vec::new()),
        Drawing::Escape => (ESCAPE_LEVELS, Vec::new()),
        Drawing::Orbit(_) => (ORBIT_LEVELS, Vec::new()),
        Drawing::Cloud => (&[][..], Vec::new()),
        Drawing::Path => (&[][..], path_strokes(view)),
        Drawing::Vectors => (&[][..], trajectories(view)),
        Drawing::Curve(_) | Drawing::Equation(_) | Drawing::Family(_) => (&[][..], Vec::new()),
    };
    let arrows = if drawing == Drawing::Vectors {
        arrows(view)
    } else {
        Vec::new()
    };
    let solutions = match drawing {
        Drawing::Curve(var) | Drawing::Equation(var) => solutions_in_view(view, var),
        _ => Vec::new(),
    };
    let device = device_area(view.area, key.scale);
    let (working, after) = match levels.split_first() {
        Some((first, after)) => (
            Some(Working {
                level: *first,
                blocks: Vec::new(),
                next: lines(drawing, device).0,
            }),
            after,
        ),
        None => (None, levels),
    };
    // Every point is already worked out, so the dots are counted whole.
    let shown = if drawing == Drawing::Cloud {
        cloud(view, key.scale)
    } else {
        Vec::new()
    };
    Kept {
        key,
        drawing,
        magnitude,
        preparing,
        shown,
        pictured: false,
        working,
        after,
        strokes,
        arrows,
        search: Search::NotStarted,
        located: Vec::new(),
        found: None,
        solutions,
    }
}

/// Where the lines of a level start and stop, in the screen's own pixels:
/// left to right for the columns of an orbit over `x`, and otherwise top to
/// bottom.
const fn lines(drawing: Drawing, device: Rect) -> (i32, i32) {
    if let Drawing::Orbit(Var::X) = drawing {
        (device.x, device.right())
    } else {
        (device.y, device.bottom())
    }
}

const fn device_area(area: Rect, scale: i32) -> Rect {
    Rect::new(
        area.x * scale,
        area.y * scale,
        area.width * scale,
        area.height * scale,
    )
}

/// Work the colour out further, a row at a time, until the view's deadline —
/// but never stop before the coarsest level is finished, so that there is
/// always a whole picture to show.
fn refine(kept: &mut Kept, view: &View) {
    let device = device_area(view.area, kept.key.scale);
    while let Some(working) = &mut kept.working {
        crate::work::checkpoint();
        if kept.pictured
            && view
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return;
        }
        let height = match working.level {
            Level::Blocks(size) | Level::Lines(size) => size,
            Level::Smoothed => 1,
        };
        row(
            kept.drawing,
            kept.magnitude,
            view,
            kept.key.scale,
            device,
            working,
        );
        working.next += height;
        let (first, last) = lines(kept.drawing, device);
        if working.next >= last {
            let finished = std::mem::take(&mut working.blocks);
            kept.shown = finished;
            kept.pictured = true;
            kept.working = kept.after.split_first().map(|(next, after)| {
                kept.after = after;
                Working {
                    level: *next,
                    blocks: Vec::new(),
                    next: first,
                }
            });
        }
    }
}

fn row(
    drawing: Drawing,
    magnitude: f64,
    view: &View,
    scale: i32,
    device: Rect,
    working: &mut Working,
) {
    let pixels = f64::from(scale);
    let at = |x: f64, y: f64| {
        let (world_x, world_y) = view.placed.to_content((x / pixels, y / pixels));
        colour_at(
            drawing,
            magnitude,
            view.analysis,
            Point::at(world_x, world_y).running(view.along),
        )
    };
    let top = working.next;
    match working.level {
        Level::Blocks(size) => {
            let half = f64::from(size) / 2.0;
            let mut left = device.x;
            while left < device.right() {
                crate::work::checkpoint();
                if let Some(colour) = at(f64::from(left) + half, f64::from(top) + half) {
                    working
                        .blocks
                        .push((Rect::new(left, top, size, size), colour));
                }
                left += size;
            }
        }
        Level::Smoothed => {
            for left in device.x..device.right() {
                crate::work::checkpoint();
                let (x, y) = (f64::from(left), f64::from(top));
                let corners = [
                    at(x + 0.25, y + 0.25),
                    at(x + 0.75, y + 0.25),
                    at(x + 0.25, y + 0.75),
                    at(x + 0.75, y + 0.75),
                ];
                if corners.iter().all(Option::is_none) {
                    continue;
                }
                let colour = mean_colour(
                    corners.map(|corner| corner.unwrap_or(theme::role_plot_background())),
                );
                working.blocks.push((Rect::new(left, top, 1, 1), colour));
            }
        }
        Level::Lines(size) => {
            if let Drawing::Orbit(var) = drawing {
                orbit_line(view, var, pixels, device, size, working);
            }
        }
    }
}

/// The dots of an orbit at the middle of one line of a level: every value it
/// settles into there, counted into the pixel across the line it falls in,
/// and each pixel as bright as how often it was come back to.
fn orbit_line(view: &View, var: Var, pixels: f64, device: Rect, size: i32, working: &mut Working) {
    let middle = (f64::from(working.next) + f64::from(size) / 2.0) / pixels;
    let (world_x, world_y) = view.placed.to_content((middle, middle));
    let along = match var {
        Var::X => world_x,
        Var::Y => world_y,
    };
    let (low, length) = match var {
        Var::X => (device.y, device.height),
        Var::Y => (device.x, device.width),
    };
    let mut hits = vec![0_u32; usize::try_from(length).unwrap_or(0)];
    for value in view.analysis.orbit(along) {
        crate::work::checkpoint();
        let across = match var {
            Var::X => view.placed.to_window((along, value)).1,
            Var::Y => view.placed.to_window((value, along)).0,
        };
        let index = (across * pixels).floor() - f64::from(low);
        if (0.0..f64::from(length)).contains(&index) {
            // Whole and inside the line, by the check above.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let index = index as usize;
            hits[index] += 1;
        }
    }
    for (index, count) in (low..).zip(hits) {
        crate::work::checkpoint();
        if count == 0 {
            continue;
        }
        let strength = 1.0 - (-f64::from(count) / ORBIT_HITS).exp();
        let colour = mix(theme::role_plot_background(), theme::CURVE, strength);
        let block = match var {
            Var::X => Rect::new(working.next, index, size, 1),
            Var::Y => Rect::new(index, working.next, 1, size),
        };
        working.blocks.push((block, colour));
    }
}

/// Counts settled orbit points per pixel and maps brightness on a log scale relative to the peak
/// hit count so faint attractor threads stay visible beside dense folds.
fn cloud(view: &View, scale: i32) -> Vec<(Rect, u32)> {
    let points = view.analysis.points();
    let device = device_area(view.area, scale);
    let pixels = f64::from(scale);
    let width = usize::try_from(device.width).unwrap_or(0);
    let height = usize::try_from(device.height).unwrap_or(0);
    let mut hits = vec![0_u32; width * height];
    for point in points {
        crate::work::checkpoint();
        let (x, y) = view.placed.to_window((point.re, point.im));
        let column = (x * pixels).floor() - f64::from(device.x);
        let row = (y * pixels).floor() - f64::from(device.y);
        if (0.0..width as f64).contains(&column) && (0.0..height as f64).contains(&row) {
            // Whole and inside the plot, by the check above.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let index = row as usize * width + column as usize;
            hits[index] += 1;
        }
    }
    let most = f64::from(hits.iter().copied().max().unwrap_or(0)).ln_1p();
    // Few points are drawn as larger dots, which one pixel each would leave
    // too faint to make out the shape they make.
    let size = if points.len() < LARGE_DOTS_BELOW {
        2 * scale
    } else {
        1
    };
    let mut dots = Vec::new();
    for (index, count) in hits.into_iter().enumerate() {
        crate::work::checkpoint();
        if count == 0 {
            continue;
        }
        let (Ok(column), Ok(row)) = (i32::try_from(index % width), i32::try_from(index / width))
        else {
            continue;
        };
        let strength = f64::from(count).ln_1p() / most;
        dots.push((
            Rect::new(device.x + column, device.y + row, size, size).intersect(device),
            cloud_colour(strength),
        ));
    }
    dots
}

const LARGE_DOTS_BELOW: usize = 50_000;

/// The colour of a pixel of an orbit in the plane, from how often it was
/// come back to, between nought and the most any pixel was: a point passed
/// once is plain to see, and the busiest glow white.
fn cloud_colour(strength: f64) -> u32 {
    let strength = 0.35 + 0.65 * strength.clamp(0.0, 1.0);
    if strength < 0.8 {
        mix(theme::role_plot_background(), theme::CURVE, strength / 0.8)
    } else {
        mix(
            theme::CURVE,
            theme::role_text(),
            (strength - 0.8) / 0.2 * 0.7,
        )
    }
}

fn colour_at(drawing: Drawing, magnitude: f64, analysis: &Analysis, at: Point) -> Option<u32> {
    match drawing {
        Drawing::Field => field_colour(analysis.sample(at), magnitude),
        Drawing::Domain => domain_colour(analysis.sample_complex(at)),
        Drawing::Escape => escape_colour(analysis.sample(at)),
        Drawing::Phase => phase_colour(analysis.phase(at)),
        Drawing::Curve(_)
        | Drawing::Equation(_)
        | Drawing::Family(_)
        | Drawing::Vectors
        | Drawing::Contour
        | Drawing::Path
        | Drawing::Orbit(_)
        | Drawing::Cloud
        | Drawing::Space
        | Drawing::Solid => None,
    }
}

pub const PHASE_DRAW: WidgetSource = widget_source!(Draw);

/// Encodes flow endpoint `(first, second)` as angles: `first` maps to hue (0 = red) and `second` to
/// lightness (light at 0 to dark at π), separating smooth basins from chaotic/flipping regions.
fn phase_colour(ended: Option<(f64, f64)>) -> Option<u32> {
    let (first, second) = ended?;
    if !(first.is_finite() && second.is_finite()) {
        return None;
    }
    let hue = (first / std::f64::consts::TAU).rem_euclid(1.0);
    let lightness = 0.3f64.mul_add(second.cos(), 0.5);
    Some(hsl(hue, 0.8, lightness))
}

fn mean_colour(colours: [u32; 4]) -> u32 {
    let channel = |shift: u32| {
        let total: u32 = colours.iter().map(|colour| (colour >> shift) & 0xff).sum();
        ((total + 2) / 4) << shift
    };
    0xff00_0000 | channel(16) | channel(8) | channel(0) // theme-ratchet: content
}

/// Estimates field scale using the 75th percentile of sample magnitudes: high enough to avoid flat
/// colours on bounded fields (`sin`) and low enough to ignore poles (`1/(x*y)`).
#[cfg(test)]
fn typical_magnitude(view: &View) -> f64 {
    const ACROSS: i32 = 24;
    const DOWN: i32 = 16;
    let mut magnitudes = Vec::with_capacity((ACROSS * DOWN) as usize);
    for row in 0..DOWN {
        crate::work::checkpoint();
        for column in 0..ACROSS {
            crate::work::checkpoint();
            let x = f64::from(view.area.x)
                + f64::from(view.area.width) * (f64::from(column) + 0.5) / f64::from(ACROSS);
            let y = f64::from(view.area.y)
                + f64::from(view.area.height) * (f64::from(row) + 0.5) / f64::from(DOWN);
            let value = view.at_screen(x, y).abs();
            if value.is_finite() {
                magnitudes.push(value);
            }
        }
    }
    if magnitudes.is_empty() {
        return 1.0;
    }
    magnitudes.sort_by(|left, right| left.partial_cmp(right).expect("finite magnitudes"));
    let chosen = magnitudes[magnitudes.len() * 3 / 4];
    if chosen > 0.0 {
        chosen
    } else {
        1.0
    }
}

fn field_colour(value: f64, magnitude: f64) -> Option<u32> {
    if value.is_nan() {
        return None;
    }
    // A hyperbolic tangent because it is the one shape that keeps its detail
    // near zero and still says something about a value a thousand times the
    // typical one.
    let level = (value / magnitude).tanh();
    let towards = if level < 0.0 {
        theme::FIELD_COLD
    } else {
        theme::FIELD_WARM
    };
    Some(mix(
        theme::role_plot_background(),
        towards,
        level.abs() * 0.85,
    ))
}

pub const FIELD_DRAW: WidgetSource = widget_source!(Draw);

pub const DOMAIN_DRAW: WidgetSource = widget_source!(Draw);

/// Domain colouring: hue encodes phase (red on +real); brightness is mid-grey at |z|=1, darkens
/// toward 0 and brightens toward poles, with dips at each doubling of |z| to show growth rate.
fn domain_colour(value: Complex) -> Option<u32> {
    if value.is_nan() {
        return None;
    }
    let size = value.norm();
    if size.is_infinite() {
        return Some(0xfff4f6fa); // theme-ratchet: content
    }
    let hue = (value.arg() / std::f64::consts::TAU).rem_euclid(1.0);
    let rings = 0.72 + 0.28 * size.log2().rem_euclid(1.0);
    let lightness = (0.42 * (0.18 * size.ln()).tanh() + 0.5) * rings;
    Some(hsl(hue, 0.85, lightness))
}

pub const ESCAPE_DRAW: WidgetSource = widget_source!(Draw);

pub(crate) const ESCAPE_PERIOD: f64 = 12.0;

/// Cyclic escape-time palette (one turn per `ESCAPE_PERIOD` steps): deep blue, sky, white, gold,
/// near-black for high contrast between adjacent bands.
pub(crate) const ESCAPE_PALETTE: [(f64, [f64; 3]); 6] = [
    (0.0, [0.0, 7.0, 100.0]),
    (0.16, [32.0, 107.0, 203.0]),
    (0.42, [237.0, 255.0, 255.0]),
    (0.6425, [255.0, 170.0, 0.0]),
    (0.8575, [0.0, 2.0, 0.0]),
    (1.0, [0.0, 7.0, 100.0]),
];

/// The colour of a point that escapes after `steps`, counted smoothly; a
/// point that never escapes is left the colour of the plot, which is the
/// set itself.
fn escape_colour(steps: f64) -> Option<u32> {
    if !steps.is_finite() {
        return None;
    }
    let turn = (steps / ESCAPE_PERIOD).rem_euclid(1.0);
    let upper = ESCAPE_PALETTE
        .iter()
        .position(|(at, _)| *at >= turn)
        .unwrap_or(ESCAPE_PALETTE.len() - 1)
        .max(1);
    let (from, low) = ESCAPE_PALETTE[upper - 1];
    let (to, high) = ESCAPE_PALETTE[upper];
    let along = ((turn - from) / (to - from)).clamp(0.0, 1.0);
    let channel = |index: usize| {
        (high[index] - low[index])
            .mul_add(along, low[index])
            .round() as u32
    };
    Some(0xff00_0000 | (channel(0) << 16) | (channel(1) << 8) | channel(2)) // theme-ratchet: content
}

/// Maps family member `index` of `count` from curve blue through violet to answer gold so member
/// ordering can be read by colour.
pub(crate) fn member_colour(index: usize, count: usize) -> u32 {
    let along = if count > 1 {
        index as f64 / (count - 1) as f64
    } else {
        0.0
    };
    if along < 0.5 {
        mix(theme::CURVE, theme::EQUATION_RIGHT, along * 2.0)
    } else {
        mix(
            theme::EQUATION_RIGHT,
            theme::role_answer(),
            along * 2.0 - 1.0,
        )
    }
}

/// A colour from its hue, saturation and lightness, each from nought to one.
fn hsl(hue: f64, saturation: f64, lightness: f64) -> u32 {
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let sector = hue * 6.0;
    let second = chroma * (1.0 - (sector.rem_euclid(2.0) - 1.0).abs());
    let (red, green, blue) = match sector as u32 {
        0 => (chroma, second, 0.0),
        1 => (second, chroma, 0.0),
        2 => (0.0, chroma, second),
        3 => (0.0, second, chroma),
        4 => (second, 0.0, chroma),
        _ => (chroma, 0.0, second),
    };
    let lowest = lightness - chroma / 2.0;
    let channel = |value: f64| ((value + lowest).clamp(0.0, 1.0) * 255.0).round() as u32;
    0xff00_0000 | (channel(red) << 16) | (channel(green) << 8) | channel(blue) // theme-ratchet: content
}

pub const CURVE_DRAW: WidgetSource = widget_source!(Draw);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CurveSource {
    Expression,
    /// One side of an equation, sampled without subtracting the other side.
    Equation(EquationSide),
    Member(usize),
}

impl CurveSource {
    fn sample(self, analysis: &Analysis, at: Point) -> f64 {
        match self {
            Self::Expression => analysis.sample(at),
            Self::Equation(side) => analysis.side(side, at),
            Self::Member(index) => analysis.member(index, at),
        }
    }
}

/// How far a sample may sit from the straight run between the two either side
/// of it before that stretch is looked at more closely, in logical pixels.
const FLATNESS: f64 = 0.5;
/// How many times one pixel's stretch may be halved. Thirty-two samples
/// across the width of one pixel is where looking closer stops telling anyone
/// anything they could see.
const REFINEMENTS: u32 = 5;

struct Walk<'a, 'b> {
    view: &'a View<'b>,
    var: Var,
    source: CurveSource,
    /// Whether the curve is walked down the plot rather than across it, which
    /// is what `y` on its own is.
    sideways: bool,
    /// How far outside the plot two samples are still worth telling apart.
    /// Past this everything is off the picture, and a curve that left the top
    /// long ago need not be followed to find out how much further it went.
    band: (f64, f64),
}

/// Where the curve reaches inside one pixel, and where it enters and leaves.
struct Stretch {
    first: (f64, f64),
    last: (f64, f64),
    low: f64,
    high: f64,
}

impl<'a, 'b> Walk<'a, 'b> {
    fn new(view: &'a View<'b>, var: Var, source: CurveSource) -> Self {
        let sideways = var == Var::Y;
        let area = view.area;
        let (low, high, reach) = if sideways {
            (
                f64::from(area.x),
                f64::from(area.right()),
                f64::from(area.width),
            )
        } else {
            (
                f64::from(area.y),
                f64::from(area.bottom()),
                f64::from(area.height),
            )
        };
        Self {
            view,
            var,
            source,
            sideways,
            band: (low - reach, high + reach),
        }
    }

    fn at(&self, along: f64) -> Option<(f64, f64)> {
        match self.var {
            Var::X => {
                let (world_x, _) = self.view.placed.to_content((along, 0.0));
                let value = self
                    .source
                    .sample(self.view.analysis, Point::at(world_x, 0.0));
                value
                    .is_finite()
                    .then(|| (along, self.view.placed.to_window((world_x, value)).1))
            }
            Var::Y => {
                let (_, world_y) = self.view.placed.to_content((0.0, along));
                let value = self
                    .source
                    .sample(self.view.analysis, Point::at(0.0, world_y));
                value
                    .is_finite()
                    .then(|| (self.view.placed.to_window((value, world_y)).0, along))
            }
        }
    }

    /// The coordinate a curve's value moves along: down the plot for a curve
    /// in `x`, and across it for one in `y`.
    const fn across(&self, point: (f64, f64)) -> f64 {
        if self.sideways {
            point.0
        } else {
            point.1
        }
    }

    const fn point(&self, along: f64, across: f64) -> (f64, f64) {
        if self.sideways {
            (across, along)
        } else {
            (along, across)
        }
    }

    /// Returns samples over `(from, to]` in order, recursively halving whenever the midpoint
    /// deviates from linear interpolation so sub-pixel oscillations (e.g. `sin(1/x)`) are captured.
    fn refine(
        &self,
        from: (f64, Option<(f64, f64)>),
        to: (f64, Option<(f64, f64)>),
        depth: u32,
        samples: &mut Vec<Option<(f64, f64)>>,
    ) {
        if depth >= REFINEMENTS {
            samples.push(to.1);
            return;
        }
        let along = 0.5 * (from.0 + to.0);
        let middle = (along, self.at(along));
        if self.told_by_its_ends(from.1, middle.1, to.1) {
            samples.push(middle.1);
            samples.push(to.1);
            return;
        }
        self.refine(from, middle, depth + 1, samples);
        self.refine(middle, to, depth + 1, samples);
    }

    /// Checks if `middle` lies within `FLATNESS` of the chord `from..to` (clamped to `band` first
    /// so off-screen variation never triggers refinement).
    fn told_by_its_ends(
        &self,
        from: Option<(f64, f64)>,
        middle: Option<(f64, f64)>,
        to: Option<(f64, f64)>,
    ) -> bool {
        match (from, middle, to) {
            (Some(from), Some(middle), Some(to)) => {
                let held = |point: (f64, f64)| self.across(point).clamp(self.band.0, self.band.1);
                let straight = 0.5 * (held(from) + held(to));
                (straight - held(middle)).abs() <= FLATNESS
            }
            (None, None, None) => true,
            // An edge of where the curve has values at all, which is worth
            // putting in the right place.
            _ => false,
        }
    }

    /// Break one pixel's samples into the stretches of curve they are, with a
    /// break wherever a pole stands between two of them or the curve stops
    /// having values.
    fn stretches(&self, samples: &[Option<(f64, f64)>], mut with: impl FnMut(&Stretch)) {
        let mut open: Option<Stretch> = None;
        for sample in samples {
            crate::work::checkpoint();
            let Some(point) = *sample else {
                if let Some(stretch) = open.take() {
                    with(&stretch);
                }
                continue;
            };
            let joined = open.as_ref().is_some_and(|stretch| {
                !crosses_a_pole(stretch.last, point, self.view.area, self.sideways)
            });
            if !joined {
                if let Some(stretch) = open.take() {
                    with(&stretch);
                }
            }
            let across = self.across(point);
            match &mut open {
                Some(stretch) => {
                    stretch.last = point;
                    stretch.low = stretch.low.min(across);
                    stretch.high = stretch.high.max(across);
                }
                None => {
                    open = Some(Stretch {
                        first: point,
                        last: point,
                        low: across,
                        high: across,
                    });
                }
            }
        }
        if let Some(stretch) = open {
            with(&stretch);
        }
    }

    fn walk(&self, from: i32, to: i32, pixels: f64, mut with: impl FnMut(&Stretch, f64)) {
        let mut samples = Vec::with_capacity(1 << REFINEMENTS);
        let mut start = self.at(f64::from(from) / pixels);
        for step in from..to {
            crate::work::checkpoint();
            let (left, right) = (f64::from(step) / pixels, f64::from(step + 1) / pixels);
            let end = self.at(right);
            samples.clear();
            samples.push(start);
            self.refine((left, start), (right, end), 0, &mut samples);
            let middle = 0.5 * (left + right);
            self.stretches(&samples, |stretch| with(stretch, middle));
            start = end;
        }
    }
}

/// Draws sub-pixel curve extrema (so dense oscillations like `sin(1/x)` still reach ±1) into a
/// single `Strokes` shape so overlapping stroke joins are not double-blended.
fn curve(canvas: &mut Canvas, view: &View, var: Var, source: CurveSource, colour: u32) {
    stroked(
        canvas,
        &curve_strokes(view, var, source, canvas.scale()),
        colour,
    );
}

fn curve_strokes(view: &View, var: Var, source: CurveSource, scale: i32) -> Vec<[(f64, f64); 2]> {
    let walk = Walk::new(view, var, source);
    let device = device_area(view.area, scale);
    let (from, to) = if walk.sideways {
        (device.y, device.bottom())
    } else {
        (device.x, device.right())
    };
    let pixels = f64::from(scale);
    let mut strokes = Vec::new();
    walk.walk(from, to, pixels, |stretch, middle| {
        // When the curve turns inside a pixel beyond `enters..leaves` by >0.5 px, emit a stroke
        // spanning `[low, high]` to render the full sub-pixel reach.
        let (enters, leaves) = (walk.across(stretch.first), walk.across(stretch.last));
        if stretch.low < enters.min(leaves) - 0.5 || stretch.high > enters.max(leaves) + 0.5 {
            strokes.push([
                walk.point(middle, stretch.low),
                walk.point(middle, stretch.high),
            ]);
        } else if stretch.first != stretch.last {
            strokes.push([stretch.first, stretch.last]);
        }
    });
    strokes
}

/// Detects poles between adjacent samples (e.g. `tan x` jumping from top edge to bottom edge) so
/// they are not connected by a vertical line.
fn crosses_a_pole(from: (f64, f64), to: (f64, f64), area: Rect, sideways: bool) -> bool {
    let (start, end, low, high, reach) = if sideways {
        (
            from.0,
            to.0,
            f64::from(area.x),
            f64::from(area.right()),
            f64::from(area.width),
        )
    } else {
        (
            from.1,
            to.1,
            f64::from(area.y),
            f64::from(area.bottom()),
            f64::from(area.height),
        )
    };
    let before = low - reach;
    let after = high + reach;
    (start < before && end > after) || (start > after && end < before)
}

// Magnitude samples precede corner rows; only completed strokes are published to Kept.
const MAGNITUDE_ACROSS: usize = 24;
const MAGNITUDE_DOWN: usize = 16;
const MAGNITUDE_SAMPLES: usize = MAGNITUDE_ACROSS * MAGNITUDE_DOWN;

#[derive(Debug, Default)]
struct ContourPreparation {
    magnitudes: Vec<f64>,
    sampled: usize,
    grid: Option<ContourWork>,
}

#[derive(Debug)]
struct ContourWork {
    columns: i32,
    rows: i32,
    row: i32,
    column: i32,
    above: Vec<f64>,
    below: Vec<f64>,
    strokes: Vec<[(f64, f64); 2]>,
}

fn advance_preparation(kept: &mut Kept, view: &View, permit: &mut impl FnMut() -> bool) {
    let Some(preparing) = &mut kept.preparing else {
        return;
    };
    while preparing.sampled < MAGNITUDE_SAMPLES {
        crate::work::checkpoint();
        if !permit() {
            return;
        }
        let column = preparing.sampled % MAGNITUDE_ACROSS;
        let row = preparing.sampled / MAGNITUDE_ACROSS;
        let x = f64::from(view.area.x)
            + f64::from(view.area.width) * (column as f64 + 0.5) / MAGNITUDE_ACROSS as f64;
        let y = f64::from(view.area.y)
            + f64::from(view.area.height) * (row as f64 + 0.5) / MAGNITUDE_DOWN as f64;
        let value = view.at_screen(x, y).abs();
        if value.is_finite() {
            preparing.magnitudes.push(value);
        }
        preparing.sampled += 1;
    }
    let grid = preparing.grid.get_or_insert_with(|| {
        preparing.magnitudes.sort_by(f64::total_cmp);
        kept.magnitude = preparing
            .magnitudes
            .get(preparing.magnitudes.len() * 3 / 4)
            .copied()
            .filter(|value| *value > 0.0)
            .unwrap_or(1.0);
        ContourWork {
            columns: view.area.width / CELL + 2,
            rows: if view.area.is_empty() {
                0
            } else {
                view.area.height / CELL + 2
            },
            row: 1,
            column: 0,
            above: Vec::new(),
            below: Vec::new(),
            strokes: Vec::new(),
        }
    });
    let position = |column: i32, row: i32| {
        (
            f64::from(view.area.x + column * CELL),
            f64::from(view.area.y + row * CELL),
        )
    };
    while grid.row <= grid.rows {
        crate::work::checkpoint();
        let width = (grid.columns + 1) as usize;
        while grid.above.len() < width {
            crate::work::checkpoint();
            if !permit() {
                return;
            }
            let (x, y) = position(grid.above.len() as i32, 0);
            grid.above.push(view.at_screen(x, y));
        }
        while grid.below.len() < width {
            crate::work::checkpoint();
            if !permit() {
                return;
            }
            let (x, y) = position(grid.below.len() as i32, grid.row);
            grid.below.push(view.at_screen(x, y));
        }
        while grid.column < grid.columns {
            crate::work::checkpoint();
            if !permit() {
                return;
            }
            let index = grid.column as usize;
            let corners = [
                grid.above[index],
                grid.above[index + 1],
                grid.below[index + 1],
                grid.below[index],
            ];
            let (left, top) = position(grid.column, grid.row - 1);
            let (right, bottom) = position(grid.column + 1, grid.row);
            contour_cell(
                corners,
                [(left, top), (right, top), (right, bottom), (left, bottom)],
                kept.magnitude * 1e4,
                &mut grid.strokes,
            );
            grid.column += 1;
        }
        std::mem::swap(&mut grid.above, &mut grid.below);
        grid.below.clear();
        grid.column = 0;
        grid.row += 1;
    }
    kept.strokes = std::mem::take(&mut grid.strokes);
    kept.preparing = None;
}

fn contour_cell(
    corners: [f64; 4],
    places: [(f64, f64); 4],
    too_large: f64,
    strokes: &mut Vec<[(f64, f64); 2]>,
) {
    if corners
        .iter()
        .any(|corner| !corner.is_finite() || corner.abs() > too_large)
    {
        return;
    }
    let mut crossings = [(0.0, 0.0); 4];
    let mut found = 0;
    for edge in 0..4 {
        crate::work::checkpoint();
        let next = (edge + 1) % 4;
        let (start, end) = (corners[edge], corners[next]);
        if (start < 0.0) == (end < 0.0) || start == end {
            continue;
        }
        let along = start / (start - end);
        crossings[found] = (
            (places[next].0 - places[edge].0).mul_add(along, places[edge].0),
            (places[next].1 - places[edge].1).mul_add(along, places[edge].1),
        );
        found += 1;
    }
    if found >= 2 {
        strokes.push([crossings[0], crossings[1]]);
    }
    if found == 4 {
        strokes.push([crossings[2], crossings[3]]);
    }
}

pub const CONTOUR_DRAW: WidgetSource = widget_source!(Draw);

/// Test reference marching-squares contour extractor for implicit `f(x, y) = 0` curves (handles
/// closed loops, multi-branch, and doubling-back curves).
#[cfg(test)]
fn contour(view: &View, magnitude: f64) -> Vec<[(f64, f64); 2]> {
    let area = view.area;
    let mut strokes = Vec::new();
    if area.is_empty() {
        return strokes;
    }
    let columns = area.width / CELL + 2;
    let rows = area.height / CELL + 2;
    let position = |column: i32, row: i32| {
        (
            f64::from(area.x + column * CELL),
            f64::from(area.y + row * CELL),
        )
    };
    let sample = |column: i32, row: i32| {
        let (x, y) = position(column, row);
        view.at_screen(x, y)
    };
    // A pole's two sides disagree about the sign without ever crossing zero,
    // so a square holding one is left alone rather than drawn as a wall.
    let too_large = magnitude * 1e4;
    let mut above: Vec<f64> = (0..=columns).map(|column| sample(column, 0)).collect();
    for row in 1..=rows {
        crate::work::checkpoint();
        let below: Vec<f64> = (0..=columns).map(|column| sample(column, row)).collect();
        for column in 0..columns {
            crate::work::checkpoint();
            let index = column as usize;
            let corners = [
                above[index],
                above[index + 1],
                below[index + 1],
                below[index],
            ];
            if corners
                .iter()
                .any(|corner| !corner.is_finite() || corner.abs() > too_large)
            {
                continue;
            }
            let (left, top) = position(column, row - 1);
            let (right, bottom) = position(column + 1, row);
            let places = [(left, top), (right, top), (right, bottom), (left, bottom)];
            let mut crossings = [(0.0, 0.0); 4];
            let mut found = 0;
            for edge in 0..4 {
                crate::work::checkpoint();
                let next = (edge + 1) % 4;
                let (start, end) = (corners[edge], corners[next]);
                if (start < 0.0) == (end < 0.0) || start == end {
                    continue;
                }
                let along = start / (start - end);
                crossings[found] = (
                    (places[next].0 - places[edge].0).mul_add(along, places[edge].0),
                    (places[next].1 - places[edge].1).mul_add(along, places[edge].1),
                );
                found += 1;
            }
            // Two crossings are one stroke through the square; four are a
            // saddle, whose two strokes are drawn in the order the edges were
            // walked.
            if found >= 2 {
                strokes.push([crossings[0], crossings[1]]);
            }
            if found == 4 {
                strokes.push([crossings[2], crossings[3]]);
            }
        }
        above = below;
    }
    strokes
}

/// Mark a standalone curve's zeros on its axis, an equation's solutions
/// where its two visible curves meet, where a path or the paths through a
/// field of arrows start, and the zeros and poles of a complex value.
fn marks(
    canvas: &mut Canvas,
    chart: &Chart,
    view: &View,
    drawing: Drawing,
    found: &[Found],
    solutions: &[f64],
) {
    match drawing {
        Drawing::Curve(_) | Drawing::Equation(_) => {}
        Drawing::Domain => {
            for one in found {
                crate::work::checkpoint();
                let colour = if one.pole {
                    theme::EQUATION_RIGHT
                } else {
                    theme::ROOT
                };
                // A ring of the plot's face round it, so a mark stands apart
                // from the colours it sits in.
                chart.paint_point(
                    canvas,
                    one.at.re,
                    one.at.im,
                    4.5,
                    theme::role_plot_background(),
                    0.0,
                );
                chart.paint_point(canvas, one.at.re, one.at.im, 3.5, colour, 1.5);
            }
            return;
        }
        Drawing::Vectors => {
            for (across, up) in view.analysis.starts() {
                crate::work::checkpoint();
                chart.paint_point(canvas, across, up, 4.0, theme::ROOT, 0.0);
            }
            return;
        }
        Drawing::Field
        | Drawing::Contour
        | Drawing::Escape
        | Drawing::Family(_)
        | Drawing::Orbit(_)
        | Drawing::Cloud
        | Drawing::Phase
        | Drawing::Space
        | Drawing::Solid => return,
        Drawing::Path => {
            if let Some((from, _)) = view.analysis.path_range() {
                let (x, y) = view.analysis.trace(from);
                chart.paint_point(canvas, x, y, 4.0, theme::ROOT, 0.0);
            }
            return;
        }
    }
    for value in view.analysis.marked().iter().chain(solutions) {
        crate::work::checkpoint();
        if let Some((x, y)) = solution_point(view.analysis, drawing, *value) {
            chart.paint_point(canvas, x, y, 4.0, theme::ROOT, 2.0);
        }
    }
}

/// The point of the plane where a curve's zero, or an equation's solution,
/// is marked: on the axis for a curve, and where the two sides meet for an
/// equation.
fn solution_point(analysis: &Analysis, drawing: Drawing, value: f64) -> Option<(f64, f64)> {
    let (var, across) = match drawing {
        Drawing::Curve(var) => (var, 0.0),
        Drawing::Equation(var) => {
            let at = Point::of(var, value);
            let left = analysis.side(EquationSide::Left, at);
            let right = analysis.side(EquationSide::Right, at);
            if !(left.is_finite() && right.is_finite()) {
                return None;
            }
            (var, left * 0.5 + right * 0.5)
        }
        _ => return None,
    };
    Some(match var {
        Var::X => (value, across),
        Var::Y => (across, value),
    })
}

fn solution_place(view: &View, drawing: Drawing, value: f64) -> Option<(f64, f64)> {
    let (x, y) = solution_point(view.analysis, drawing, value)?;
    Some(view.placed.to_window((x, y)))
}

/// Returns the formatted, pasteable value of the mark nearest `pointer` (within hit radius) when
/// the kept drawing matches analysis `serial`.
pub fn mark_near(
    backdrop: &Backdrop,
    analysis: &Analysis,
    placed: Placed,
    pointer: (i32, i32),
    serial: u64,
) -> Option<String> {
    if backdrop.background.get() {
        return backdrop
            .scene
            .borrow()
            .as_ref()
            .filter(|scene| {
                scene.key == identity(placed, serial, scene.key.scale, backdrop.on_card.get())
            })
            .and_then(|scene| {
                scene
                    .marks
                    .marks
                    .iter()
                    .filter_map(|mark| {
                        mark.copied.as_ref().map(|text| {
                            (
                                ((placed.to_window((mark.x, mark.y)).0 - f64::from(pointer.0))
                                    .hypot(
                                        placed.to_window((mark.x, mark.y)).1 - f64::from(pointer.1),
                                    )),
                                text,
                            )
                        })
                    })
                    .filter(|(distance, _)| *distance <= ZERO_REACH)
                    .min_by(|a, b| a.0.total_cmp(&b.0))
                    .map(|(_, text)| text.clone())
            });
    }
    let kept = backdrop.kept.borrow();
    let kept = kept.as_ref().filter(|kept| kept.key.serial == serial)?;
    let view = View {
        area: placed.area,
        analysis,
        placed,
        pointer: Some(pointer),
        backdrop,
        serial,
        deadline: None,
        along: 1.0,
    };
    let pointer = (f64::from(pointer.0), f64::from(pointer.1));
    let reach = |(x, y): (f64, f64)| (x - pointer.0).hypot(y - pointer.1);
    let nearest = |places: Vec<(f64, String)>| {
        places
            .into_iter()
            .filter(|(distance, _)| *distance <= ZERO_REACH)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, written)| written)
    };
    match kept.drawing {
        Drawing::Curve(_) | Drawing::Equation(_) => nearest(
            analysis
                .marked()
                .iter()
                .chain(&kept.solutions)
                .filter_map(|value| {
                    let place = solution_place(&view, kept.drawing, *value)?;
                    Some((reach(place), format::copied_number(*value)))
                })
                .collect(),
        ),
        Drawing::Domain => nearest(
            kept.found
                .iter()
                .flatten()
                .map(|one| {
                    let place = placed.to_window((one.at.re, one.at.im));
                    (reach(place), one.copied())
                })
                .collect(),
        ),
        _ => None,
    }
}

fn solutions_in_view(view: &View, var: Var) -> Vec<f64> {
    // A certificate owns both presence and absence. Sampling must not add
    // roots to it, or turn an unresolved projection into copyable numbers.
    if !matches!(
        &view.analysis.outcome,
        crate::analysis::Outcome::Curve {
            zeros: solve::Solution::Values { .. },
            ..
        } | crate::analysis::Outcome::Solved {
            solution: solve::Solution::Values { .. },
            ..
        }
    ) {
        return Vec::new();
    }
    let area = view.area;
    let (left, top) = view
        .placed
        .to_content((f64::from(area.x), f64::from(area.y)));
    let (right, bottom) = view
        .placed
        .to_content((f64::from(area.right()), f64::from(area.bottom())));
    let (from, to, pixels) = match var {
        Var::X => (left, right, area.width),
        Var::Y => (bottom, top, area.height),
    };
    solve::between(
        |value| view.analysis.sample(Point::of(var, value)),
        from,
        to,
        usize::try_from(pixels).unwrap_or(0).max(2),
    )
}

/// The crosshair under the pointer, the dot on each curve where it reads it,
/// and the readout that says what it reads.
fn pointer_readout(
    canvas: &mut Canvas,
    text: &Text,
    chart: &Chart,
    view: &View,
    drawing: Drawing,
    found: &[Found],
    solutions: &[f64],
) {
    let Some((pointer_x, pointer_y)) = view.pointer else {
        return;
    };
    if !chart.plot.holds_pixel(pointer_x, pointer_y) {
        return;
    }
    chart.paint_crosshair(canvas, pointer_x, pointer_y);
    let (world_x, world_y) = view
        .placed
        .to_content((f64::from(pointer_x), f64::from(pointer_y)));
    let sides: &[(CurveSource, u32)] = match drawing {
        Drawing::Curve(_) => &[(CurveSource::Expression, theme::ROOT)],
        Drawing::Equation(_) => &[
            (CurveSource::Equation(EquationSide::Left), theme::CURVE),
            (
                CurveSource::Equation(EquationSide::Right),
                theme::EQUATION_RIGHT,
            ),
        ],
        _ => &[],
    };
    if let Drawing::Curve(var) | Drawing::Equation(var) = drawing {
        let along = if var == Var::X { world_x } else { world_y };
        for (source, colour) in sides {
            crate::work::checkpoint();
            let value = source.sample(view.analysis, Point::of(var, along));
            if value.is_finite() {
                let (x, y) = match var {
                    Var::X => (along, value),
                    Var::Y => (value, along),
                };
                chart.paint_point(canvas, x, y, 3.5, *colour, 0.0);
            }
        }
    }
    if let Some(reading) = lay_out_readout(text, view, chart.plot, drawing, found, solutions) {
        reading.paint(canvas, text);
    }
}

pub const READOUT_DEFINITION: WidgetSource = widget_source!(Definition);

fn readout_rows(
    view: &View,
    drawing: Drawing,
    found: &[Found],
    solutions: &[f64],
    pointer: (f64, f64),
) -> Vec<Row> {
    readout_messages(view, drawing, found, solutions, pointer)
        .into_iter()
        .map(|row| row.raw)
        .collect()
}

fn readout_messages(
    view: &View,
    drawing: Drawing,
    found: &[Found],
    solutions: &[f64],
    (pointer_x, pointer_y): (f64, f64),
) -> Vec<DisplayRow> {
    let (world_x, world_y) = view.placed.to_content((pointer_x, pointer_y));
    let mut rows = vec![
        DisplayRow::fixed("x", format::readout(world_x))
            .numerical(NumericReadout::Real(world_x.to_bits())),
        DisplayRow::fixed("y", format::readout(world_y))
            .numerical(NumericReadout::Real(world_y.to_bits())),
    ];
    match drawing {
        Drawing::Curve(var) => {
            let along = if var == Var::X { world_x } else { world_y };
            let value = view.analysis.sample(Point::of(var, along));
            rows.push(
                DisplayRow::named(
                    if var == Var::X { "curve y" } else { "curve x" },
                    format::readout(value),
                )
                .numerical(NumericReadout::Real(value.to_bits())),
            );
        }
        Drawing::Equation(var) => {
            let along = if var == Var::X { world_x } else { world_y };
            let across = if var == Var::X { "y" } else { "x" };
            for (side, label) in [
                (EquationSide::Left, "left side"),
                (EquationSide::Right, "right side"),
            ] {
                let value = view.analysis.side(side, Point::of(var, along));
                rows.push(
                    DisplayRow::named(label, format!("{across} {}", format::readout(value)))
                        .numerical(NumericReadout::Axis(across, value.to_bits())),
                );
            }
        }
        _ => {}
    }
    // The zero or solution the pointer is on, to every digit it was found to.
    if let Drawing::Curve(var) | Drawing::Equation(var) = drawing {
        let pointer = (pointer_x, pointer_y);
        let nearest = view
            .analysis
            .marked()
            .iter()
            .chain(solutions)
            .filter_map(|value| {
                let (x, y) = solution_place(view, drawing, *value)?;
                Some((*value, (x - pointer.0).hypot(y - pointer.1)))
            })
            .filter(|(_, distance)| *distance <= ZERO_REACH)
            .min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((value, _)) = nearest {
            let label = if matches!(drawing, Drawing::Curve(_)) {
                "zero"
            } else {
                "solution"
            };
            rows.push(
                DisplayRow::named(label, format!("{} = {}", var.name(), format::number(value)))
                    .numerical(NumericReadout::Solution(var.name(), value.to_bits())),
            );
        }
    }
    match drawing {
        Drawing::Curve(_) | Drawing::Equation(_) => {}
        Drawing::Field | Drawing::Contour => {
            let value = view
                .analysis
                .sample(Point::at(world_x, world_y).running(view.along));
            rows.push(
                DisplayRow::named("value", format::readout(value))
                    .numerical(NumericReadout::Real(value.to_bits())),
            );
        }
        Drawing::Phase => {
            // A flow that broke or stuck on its way ended nowhere, and says
            // nothing here.
            if let Some((first, second)) = view
                .analysis
                .phase(Point::at(world_x, world_y).running(view.along))
            {
                rows.push(DisplayRow::named(
                    "ends at",
                    format!("{}, {}", format::readout(first), format::readout(second)),
                ));
            }
        }
        Drawing::Escape => {
            let steps = view.analysis.sample(Point::at(world_x, world_y));
            let mut row = DisplayRow::named(
                "escapes after",
                if steps.is_finite() {
                    format!("{} steps", format::readout(steps))
                } else {
                    "never".to_owned()
                },
            );
            if steps.is_finite() {
                row.numeric = Some(NumericReadout::Steps(steps.to_bits()));
            } else {
                row.value = Some(crate::locale::owned("never", &[], None));
            }
            rows.push(row);
        }
        Drawing::Domain => {
            let value = view.analysis.sample_complex(Point::at(world_x, world_y));
            rows.push(
                DisplayRow::named("value", format::complex_readout(value.re, value.im)).numerical(
                    NumericReadout::Complex(value.re.to_bits(), value.im.to_bits()),
                ),
            );
            let pointer = (pointer_x, pointer_y);
            let nearest = found
                .iter()
                .map(|one| {
                    let (x, y) = view.placed.to_window((one.at.re, one.at.im));
                    (one, (x - pointer.0).hypot(y - pointer.1))
                })
                .filter(|(_, distance)| *distance <= ZERO_REACH)
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((one, _)) = nearest {
                rows.push(DisplayRow::named(
                    if one.pole { "pole" } else { "zero" },
                    one.written(),
                ));
            }
        }
        Drawing::Vectors => {
            let (across, up) = view.analysis.arrow(Point::at(world_x, world_y));
            rows.push(
                DisplayRow::named(
                    "arrow",
                    format!("{}, {}", format::readout(across), format::readout(up)),
                )
                .numerical(NumericReadout::Pair(across.to_bits(), up.to_bits())),
            );
        }
        Drawing::Path
        | Drawing::Family(_)
        | Drawing::Orbit(_)
        | Drawing::Cloud
        | Drawing::Space
        | Drawing::Solid => {}
    }
    rows
}

/// Positions the readout in the corner opposite the pointer (so the inspected point stays
/// uncovered) and sizes width to the widest line so complex values never overlap their labels.
fn lay_out_readout(
    text: &Text,
    view: &View,
    plot: Rect,
    drawing: Drawing,
    found: &[Found],
    solutions: &[f64],
) -> Option<ReadoutBox> {
    let pointer = view.pointer?;
    if !plot.holds_pixel(pointer.0, pointer.1) {
        return None;
    }
    Some(readout::lay_out(
        text,
        &Readout {
            heading: None,
            lead: None,
            rows: readout_messages(
                view,
                drawing,
                found,
                solutions,
                (f64::from(pointer.0), f64::from(pointer.1)),
            )
            .iter()
            .map(DisplayRow::rendered)
            .collect(),
        },
        Anchor::Corner {
            area: view.area,
            pointer,
        },
        theme::plot_readout(),
    ))
}

/// The readout the plot of analysis `serial` shows while the pointer is over
/// it, laid out from what its drawing kept: what **Point at...** reports a
/// point on it as.
pub fn readout_box(text: &Text, view: &View) -> Option<ReadoutBox> {
    if view.backdrop.background.get() {
        let scene = view.backdrop.scene.borrow();
        return scene.as_ref().and_then(|scene| scene.readout(text, view));
    }
    let kept = view.backdrop.kept.borrow();
    let kept = kept.as_ref().filter(|kept| kept.key.serial == view.serial);
    lay_out_readout(
        text,
        view,
        chart(&view.placed).plot,
        view.analysis.drawing()?,
        kept.and_then(|kept| kept.found.as_deref())
            .unwrap_or_default(),
        kept.map(|kept| kept.solutions.as_slice())
            .unwrap_or_default(),
    )
}

pub const VECTORS_DRAW: WidgetSource = widget_source!(Draw);

/// How far apart, in logical pixels, the arrows of a field start.
const ARROW_SPACING: i32 = 26;
/// How many steps an arrow follows the flow for, and how long each is, in
/// logical pixels: long enough to bend with the flow, short enough that
/// neighbours do not run into each other.
const ARROW_STEPS: u32 = 8;
const ARROW_STEP: f64 = 2.4;
const ARROW_WIDTH: f64 = 1.3;

/// Builds curved fixed-screen-length arrow streamlines from grid cell centres (speed shown by
/// blue-to-gold colour vs view median) using the midpoint rule so vortex arrows do not spiral
/// outward.
fn arrows(view: &View) -> Vec<([(f64, f64); 2], u32)> {
    let area = view.area;
    let direction = |(x, y): (f64, f64)| {
        let (world_x, world_y) = view.placed.to_content((x, y));
        let (across, up) = view.analysis.arrow(Point::at(world_x, world_y));
        // On the screen, up is down and each axis has its own scale.
        let (across, down) = (across * view.placed.scale().0, -up * view.placed.scale().1);
        let length = across.hypot(down);
        (length.is_finite() && length > 0.0).then(|| (across / length, down / length))
    };
    let mut seeds = Vec::new();
    let mut y = area.y + ARROW_SPACING / 2;
    while y < area.bottom() {
        crate::work::checkpoint();
        let mut x = area.x + ARROW_SPACING / 2;
        while x < area.right() {
            crate::work::checkpoint();
            let at = (f64::from(x), f64::from(y));
            let (world_x, world_y) = view.placed.to_content((at.0, at.1));
            let (across, up) = view.analysis.arrow(Point::at(world_x, world_y));
            let speed = across.hypot(up);
            if speed.is_finite() {
                seeds.push((at, speed));
            }
            x += ARROW_SPACING;
        }
        y += ARROW_SPACING;
    }
    let mut speeds: Vec<f64> = seeds
        .iter()
        .map(|(_, speed)| *speed)
        .filter(|speed| *speed > 0.0)
        .collect();
    speeds.sort_by(f64::total_cmp);
    let typical = speeds.get(speeds.len() / 2).copied().unwrap_or(1.0);
    let mut strokes = Vec::new();
    for (seed, speed) in seeds {
        crate::work::checkpoint();
        let fast = if speed > 0.0 {
            0.5 + 0.5 * (speed / typical).ln().tanh()
        } else {
            0.0
        };
        let colour = speed_colour(fast);
        let mut at = seed;
        let mut last_direction = None;
        for _ in 0..ARROW_STEPS {
            crate::work::checkpoint();
            let Some(first) = direction(at) else {
                break;
            };
            let half = (
                first.0.mul_add(ARROW_STEP / 2.0, at.0),
                first.1.mul_add(ARROW_STEP / 2.0, at.1),
            );
            let Some(step) = direction(half) else {
                break;
            };
            let next = (
                step.0.mul_add(ARROW_STEP, at.0),
                step.1.mul_add(ARROW_STEP, at.1),
            );
            strokes.push(([at, next], colour));
            at = next;
            last_direction = Some(step);
        }
        if let Some((across, down)) = last_direction {
            for turn in [0.45_f64, -0.45] {
                crate::work::checkpoint();
                let (sin, cos) = (turn + std::f64::consts::PI).sin_cos();
                let back = (
                    across.mul_add(cos, -down * sin),
                    across.mul_add(sin, down * cos),
                );
                strokes.push((
                    [at, (back.0.mul_add(5.0, at.0), back.1.mul_add(5.0, at.1))],
                    colour,
                ));
            }
        }
    }
    strokes
}

/// How far, in logical pixels, a path through a field moves in one step.
const TRAJECTORY_STEP: f64 = 1.5;
/// The most steps a path is followed for each way from where it starts.
const TRAJECTORY_STEPS: u32 = 6_000;

/// The strokes of the paths through a field of arrows, from each of the
/// points written after it, forwards and backwards in time.
fn trajectories(view: &View) -> Vec<[(f64, f64); 2]> {
    let mut strokes = Vec::new();
    for start in view.analysis.starts() {
        crate::work::checkpoint();
        for direction in [1.0, -1.0] {
            crate::work::checkpoint();
            let points = trajectory(view, start, direction);
            strokes.extend(points.windows(2).map(|pair| [pair[0], pair[1]]));
        }
    }
    strokes
}

/// Integrates one direction from `start` using RK4 with time step scaled to move ~`TRAJECTORY_STEP`
/// screen px, stopping at equilibria, plot bounds, or closed-orbit return.
fn trajectory(view: &View, start: (f64, f64), direction: f64) -> Vec<(f64, f64)> {
    let area = view.area;
    let camera = view.placed;
    let flow = |(x, y): (f64, f64)| {
        let (across, up) = view.analysis.arrow(Point::at(x, y));
        (across * direction, up * direction)
    };
    let screen = |(x, y): (f64, f64)| camera.to_window((x, y));
    let margin = 50.0;
    let outside = |(x, y): (f64, f64)| {
        x < f64::from(area.x) - margin
            || x > f64::from(area.right()) + margin
            || y < f64::from(area.y) - margin
            || y > f64::from(area.bottom()) + margin
    };
    let first = screen(start);
    let mut points = vec![first];
    let mut at = start;
    let mut left_home = false;
    for _ in 0..TRAJECTORY_STEPS {
        crate::work::checkpoint();
        let k1 = flow(at);
        let speed = (k1.0 * camera.scale().0).hypot(k1.1 * camera.scale().1);
        if !speed.is_finite() || speed < 1e-12 {
            break;
        }
        let dt = TRAJECTORY_STEP / speed;
        let along = |k: (f64, f64), by: f64| (k.0.mul_add(by, at.0), k.1.mul_add(by, at.1));
        let k2 = flow(along(k1, dt / 2.0));
        let k3 = flow(along(k2, dt / 2.0));
        let k4 = flow(along(k3, dt));
        let next = (
            (k1.0 + 2.0 * k2.0 + 2.0 * k3.0 + k4.0).mul_add(dt / 6.0, at.0),
            (k1.1 + 2.0 * k2.1 + 2.0 * k3.1 + k4.1).mul_add(dt / 6.0, at.1),
        );
        if !(next.0.is_finite() && next.1.is_finite()) {
            break;
        }
        let point = screen(next);
        points.push(point);
        at = next;
        let from_home = (point.0 - first.0).hypot(point.1 - first.1);
        if from_home > 10.0 * TRAJECTORY_STEP {
            left_home = true;
        } else if left_home && from_home <= TRAJECTORY_STEP {
            points.push(first);
            break;
        }
        if outside(point) {
            break;
        }
    }
    points
}

/// The colour of an arrow from nought, the slowest in view, to one, the
/// fastest: blue through violet to gold, as a family's members run.
fn speed_colour(fast: f64) -> u32 {
    let fast = fast.clamp(0.0, 1.0);
    if fast < 0.5 {
        mix(theme::CURVE, theme::EQUATION_RIGHT, fast * 2.0)
    } else {
        mix(
            theme::EQUATION_RIGHT,
            theme::role_answer(),
            fast * 2.0 - 1.0,
        )
    }
}

pub const PATH_DRAW: WidgetSource = widget_source!(Draw);

/// One point of a path: the `t` it was traced at, and where on the screen
/// it lands, when it lands anywhere.
type Traced = (f64, Option<(f64, f64)>);

/// Subdivides `PATH_STEPS` uniform `t` intervals in logical px whenever endpoints exceed a stroke
/// length or only one end is defined, locating domain edges and tight loops.
pub fn path_strokes(view: &View) -> Vec<[(f64, f64); 2]> {
    if view.backdrop.background.get() {
        return view
            .backdrop
            .scene
            .borrow()
            .as_ref()
            .filter(|scene| scene.matches(view))
            .map_or_else(Vec::new, |scene| scene.strokes.clone());
    }
    let Some((from, to)) = view.analysis.path_range() else {
        return Vec::new();
    };
    let place = |t: f64| {
        let (x, y) = view.analysis.trace(t);
        let (x, y) = view.placed.to_window((x, y));
        (x.is_finite() && y.is_finite()).then_some((x, y))
    };
    let mut strokes = Vec::new();
    let mut previous = (from, place(from));
    for step in 1..=PATH_STEPS {
        crate::work::checkpoint();
        let t = crate::fitting::part_way(from, to, f64::from(step) / f64::from(PATH_STEPS));
        let here = (t, place(t));
        stroke(
            view.area,
            &place,
            previous,
            here,
            PATH_HALVINGS,
            &mut strokes,
        );
        previous = here;
    }
    strokes
}

fn stroke(
    area: Rect,
    place: &impl Fn(f64) -> Option<(f64, f64)>,
    start: Traced,
    end: Traced,
    halvings: u32,
    strokes: &mut Vec<[(f64, f64); 2]>,
) {
    if let (Some(from), Some(to)) = (start.1, end.1) {
        let gap = (to.0 - from.0).hypot(to.1 - from.1);
        if gap <= PATH_STROKE || (halvings == 0 && gap <= PATH_JUMP) {
            strokes.push([from, to]);
            return;
        }
        // A step whose two ends are both well past the same edge is not
        // looked at more closely: nothing of it would be seen.
        let left = f64::from(area.x) - PATH_JUMP;
        let right = f64::from(area.right()) + PATH_JUMP;
        let top = f64::from(area.y) - PATH_JUMP;
        let bottom = f64::from(area.bottom()) + PATH_JUMP;
        if (from.0 < left && to.0 < left)
            || (from.0 > right && to.0 > right)
            || (from.1 < top && to.1 < top)
            || (from.1 > bottom && to.1 > bottom)
        {
            return;
        }
    } else if start.1.is_none() && end.1.is_none() {
        return;
    }
    if halvings == 0 {
        return;
    }
    let t = start.0.midpoint(end.0);
    let middle = (t, place(t));
    stroke(area, place, start, middle, halvings - 1, strokes);
    stroke(area, place, middle, end, halvings - 1, strokes);
}

fn round(value: f64) -> i32 {
    let rounded = value.round().clamp(-1e9, 1e9);
    rounded as i32
}

pub fn cached_curve_value(view: &View, source: CurveSource, at: (f64, f64)) -> Option<f64> {
    view.backdrop
        .scene
        .borrow()
        .as_ref()
        .filter(|scene| {
            scene.matches(view) && scene.probe == Some([at.0.to_bits(), at.1.to_bits()])
        })
        .and_then(|scene| scene.probe_values.iter().find(|(held, _)| *held == source))
        .map(|(_, value)| *value)
}
pub fn cached_reading(view: &View, at: (f64, f64), name: &str) -> Option<String> {
    view.backdrop
        .scene
        .borrow()
        .as_ref()
        .filter(|scene| {
            scene.matches(view) && scene.probe == Some([at.0.to_bits(), at.1.to_bits()])
        })
        .and_then(|scene| scene.probe_rows.iter().find(|row| row.name == name))
        .map(|row| row.value.clone())
}
pub fn cached_contour(view: &View, x: f64, y: f64, reach: f64) -> bool {
    view.backdrop
        .scene
        .borrow()
        .as_ref()
        .filter(|scene| scene.matches(view))
        .is_some_and(|scene| {
            scene.strokes.iter().any(|[from, to]| {
                let dx = to.0 - from.0;
                let dy = to.1 - from.1;
                let t = if dx == 0.0 && dy == 0.0 {
                    0.0
                } else {
                    ((x - from.0) * dx + (y - from.1) * dy) / (dx * dx + dy * dy)
                }
                .clamp(0.0, 1.0);
                (x - (from.0 + t * dx)).hypot(y - (from.1 + t * dy)) <= reach
            })
        })
}

/// Returns pixel boxes along the drawn curve near a column for `Point at...` hit-testing, reusing
/// the painter's `Walk` so hit regions match rendered strokes.
pub fn curve_boxes(
    view: &View,
    var: Var,
    source: CurveSource,
    around: i32,
    reach: i32,
) -> Vec<Rect> {
    if view.backdrop.background.get() {
        return view
            .backdrop
            .scene
            .borrow()
            .as_ref()
            .filter(|scene| scene.matches(view))
            .and_then(|scene| {
                scene
                    .curves
                    .iter()
                    .find(|curve| curve.var == var && curve.source == source)
            })
            .map_or_else(Vec::new, |curve| {
                curve
                    .boxes
                    .iter()
                    .copied()
                    .filter(|area| {
                        let (low, high) = if var == Var::Y {
                            (area.y, area.bottom())
                        } else {
                            (area.x, area.right())
                        };
                        low <= around.saturating_add(reach) && high >= around.saturating_sub(reach)
                    })
                    .collect()
            });
    }
    let walk = Walk::new(view, var, source);
    let (low, high) = if walk.sideways {
        (view.area.y, view.area.bottom())
    } else {
        (view.area.x, view.area.right())
    };
    let thickness = CURVE_WIDTH.ceil() as i32 + 1;
    let mut boxes = Vec::new();
    walk.walk(
        (around - reach).max(low),
        (around + reach).min(high),
        1.0,
        |stretch, middle| {
            // The pixel the stretch was drawn in, which is the one its middle
            // stands half a pixel along from.
            let along = round(middle - 0.5);
            let (from, to) = (round(stretch.low), round(stretch.high));
            let across = to - from + thickness;
            let box_of_stretch = if walk.sideways {
                Rect::new(from - thickness / 2, along, across, 1)
            } else {
                Rect::new(along, from - thickness / 2, 1, across)
            };
            let box_of_stretch = box_of_stretch.intersect(view.area);
            if !box_of_stretch.is_empty() {
                boxes.push(box_of_stretch);
            }
        },
    );
    boxes
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{
        crosses_a_pole, curve_boxes, draw, field_colour, typical_magnitude, Backdrop, CurveSource,
        Painted, Scene, View,
    };
    use crate::analysis::{Analysis, Drawing};
    use crate::camera::{starting, Shown, SETUP};
    use crate::expr::Var;
    use crate::geom::Rect;
    use crate::test_support::{analyse, text, with_all_regions, Surface};
    use crate::theme;
    use seeddesk_app_widgets::zoom_pan::{Placed, ZoomPan};

    const AREA: Rect = Rect::new(0, 0, 240, 160);

    fn view<'a>(analysis: &'a Analysis, placed: Placed, backdrop: &'a Backdrop) -> View<'a> {
        View {
            area: AREA,
            analysis,
            placed,
            pointer: None,
            backdrop,
            serial: 1,
            deadline: None,
            along: 1.0,
        }
    }

    fn draw_on(frame: &mut Surface, v: &View<'_>) -> bool {
        draw(&mut frame.canvas(), &text(), v)
    }

    fn draw_view(v: &View<'_>) -> (Surface, bool) {
        let mut frame = Surface::new(v.area.width, v.area.height);
        let refining = draw_on(&mut frame, v);
        (frame, refining)
    }

    fn px(camera: &Placed, at: (f64, f64)) -> (i32, i32) {
        let (x, y) = camera.to_window(at);
        (x.round() as i32, y.round() as i32)
    }

    fn prepare_slice(v: &View<'_>, scale: i32, allowance: usize) -> usize {
        let mut permits = allowance;
        super::prepare_with(v, scale, &mut || {
            if permits == 0 {
                false
            } else {
                permits -= 1;
                true
            }
        });
        allowance - permits
    }

    fn finish_scene(
        worker: &mut Backdrop,
        analysis: &Analysis,
        placed: Placed,
        on_card: bool,
        remember: bool,
    ) -> Arc<Scene> {
        loop {
            let scene = Arc::new(super::compute_scene(
                worker, analysis, placed, 1, 1, on_card, None, None, 0, 1.0,
            ));
            let refining = scene.refining;
            if remember {
                worker.remember_computed(Arc::clone(&scene));
            }
            if !refining {
                break scene;
            }
        }
    }

    fn background_marked(key: Painted, marks: &[(u32, (f64, f64), &str)]) -> Backdrop {
        let backdrop = Backdrop::background();
        backdrop.want(key);
        assert!(backdrop.accept(marked(key, marks)));
        backdrop
    }

    fn shown_marks(backdrop: &Backdrop) -> Option<(Painted, usize)> {
        backdrop
            .marks
            .borrow()
            .shown
            .as_ref()
            .map(|shown| (shown.key, shown.marks.len()))
    }

    #[test]
    fn the_odd_root_curve_readout_uses_the_same_real_value_as_sampling() {
        let analysis = analyse("x^(2/3)");
        let backdrop = Backdrop::default();
        let v = view(&analysis, starting().place(AREA, None), &backdrop);
        let at = v.placed.to_window((-8.0, 0.0));
        let rows = super::readout_rows(&v, Drawing::Curve(Var::X), &[], &[], at);
        assert_eq!(rows.last().unwrap().name, "curve y");
        assert_eq!(rows.last().unwrap().value, "4");
    }

    fn placed(shown: Shown) -> Placed {
        let mut view = starting();
        let start = view.place(AREA, None);
        view.fit(&start, shown.whole, shown.fit);
        let placed = view.place(AREA, None);
        let (seen, whole) = (placed.visible(), shown.whole);
        let slack = 1e-9 * (1.0 + whole.width.max(whole.height));
        assert!(
            seen.x <= whole.x + slack
                && seen.right() >= whole.right() - slack
                && seen.y <= whole.y + slack
                && seen.bottom() >= whole.bottom() - slack,
            "{seen:?} shows all of {whole:?}"
        );
        placed
    }

    fn view_of(placed: Placed) -> ZoomPan {
        ZoomPan::new(SETUP).showing(placed.scale(), placed.at())
    }

    fn looking_at(placed: Placed, centre: (f64, f64)) -> Placed {
        view_of(placed)
            .showing(placed.scale(), centre)
            .place(AREA, None)
    }

    fn panned(placed: Placed, dx: f64, dy: f64) -> Placed {
        let mut view = view_of(placed);
        view.pan_by(&placed, dx, dy);
        view.place(AREA, None)
    }

    fn painted(input: &str, camera: &Placed, pointer: Option<(i32, i32)>) -> Surface {
        let analysis = analyse(input);
        let backdrop = Backdrop::default();
        let (frame, _) = draw_view(&View {
            pointer,
            serial: 0,
            ..view(&analysis, *camera, &backdrop)
        });
        seeddesk_app_media::frame_png::keep(&frame.bytes, AREA.width, AREA.height, 1);
        frame
    }

    #[test]
    fn prepared_scenes_draw_the_same_finished_pixels_as_the_sampling_reference() {
        for input in [
            "x",
            "x^2=4",
            "family(k*x,k,1,3)",
            "(cos(t),sin(t))",
            "(y,-sin(x))",
            "z",
            "x*y",
            "x^2+y^2=9",
        ] {
            let analysis = analyse(input);
            assert!(analysis.drawing().is_some(), "{input}");
            let placed = super::identity(
                starting().place(Rect::new(0, 0, 128, 96), None),
                1,
                1,
                false,
            );
            let placed_view = starting().place(placed.area, None);
            let mut worker = Backdrop::default();
            let final_scene = finish_scene(&mut worker, &analysis, placed_view, false, true);
            let foreground = Backdrop::background();
            foreground.want(final_scene.key);
            assert!(foreground.accept(final_scene));
            let reference = Backdrop::default();
            let make = |backdrop| View {
                area: placed_view.area,
                ..view(&analysis, placed_view, backdrop)
            };
            let (actual, _) = draw_view(&make(&foreground));
            let (expected, _) = draw_view(&make(&reference));
            assert_eq!(actual.bytes, expected.bytes, "{input}");
        }
    }

    #[test]
    fn empty_domain_search_describes_only_what_it_found_in_view() {
        let analysis = analyse("exp(z)");
        let mut worker = Backdrop::default();
        let placed = starting().place(Rect::new(0, 0, 128, 96), None);
        let scene = finish_scene(&mut worker, &analysis, placed, true, false);
        assert_eq!(
            scene.note.as_ref().map(crate::locale::render).as_deref(),
            Some("no zeros found in view")
        );
    }

    #[test]
    fn a_partly_real_square_root_uses_complex_colour_in_the_whole_plane() {
        let analysis = analyse("sqrt(9 - z*conj(z))");
        assert_eq!(analysis.drawing(), Some(Drawing::Domain));
        for (x, y) in [(0.0, 0.0), (2.0, 2.0), (4.0, 0.0), (8.0, 6.0)] {
            let at = crate::eval::Point::at(x, y);
            let value = analysis.sample_complex(at);
            let expected = super::domain_colour(value).expect("a defined complex value has colour");
            assert_eq!(
                super::colour_at(Drawing::Domain, 1.0, &analysis, at),
                Some(expected)
            );
            if x * x + y * y > 9.0 {
                assert!(value.im > 0.0);
            }
        }
        for line in [
            "z*conj(z)",
            "(z+conj(z))/2",
            "(z-conj(z))/(2i)",
            "abs(z)",
            "ln(abs(z))",
            "sqrt(abs(z))",
        ] {
            assert_eq!(analyse(line).drawing(), Some(Drawing::Field), "{line}");
        }
    }

    #[test]
    fn contour_preparation_resumes_at_samples_and_cells_and_matches_the_whole_grid() {
        for input in [
            "x^2+y^2=9",
            "x*y=0",
            "1/(x*y)=0",
            "sin(x)*sin(y)",
            "sum(sin(k*x)*cos(y)/k,k,1,2000)=0",
        ] {
            let analysis = analyse(input);
            let backdrop = Backdrop::default();
            backdrop.draw_on_card(true);
            let v = view(&analysis, placed(Shown::square(20.0)), &backdrop);
            let expected_magnitude = super::typical_magnitude(&v);
            let expected = super::contour(&v, expected_magnitude);
            let mut total = 0;
            // Single permits cross each boundary, then larger slices drain the
            // expensive series without relying on how fast this host is.
            loop {
                total += prepare_slice(&v, 1, if total < 500 { 1 } else { 113 });
                let held = backdrop.kept.borrow();
                let held = held.as_ref().unwrap();
                if held.preparing.is_none() {
                    assert_eq!(held.magnitude, expected_magnitude, "{input}");
                    assert_eq!(held.strokes, expected, "{input}: order and interpolation");
                    break;
                }
                assert!(
                    held.strokes.is_empty(),
                    "unfinished strokes stay unpublished"
                );
                assert_eq!(
                    held.preparing.as_ref().unwrap().sampled,
                    total.min(super::MAGNITUDE_SAMPLES)
                );
                assert!(total < 10000, "finite work to drain");
            }
            let columns = AREA.width / super::CELL + 2;
            let rows = AREA.height / super::CELL + 2;
            assert_eq!(
                total,
                super::MAGNITUDE_SAMPLES + ((columns + 1) * (rows + 1) + columns * rows) as usize
            );
        }
    }

    #[test]
    fn pending_contours_draw_the_grid_and_request_more_work_without_publishing_strokes() {
        let analysis = analyse("x^2+y^2=9");
        let backdrop = Backdrop::default();
        let font = text();
        let mut frame = Surface::new(AREA.width, AREA.height);
        let v = view(&analysis, placed(Shown::square(20.0)), &backdrop);
        assert!(super::draw_with(
            &mut frame.canvas(),
            &font,
            &v,
            &mut || false
        ));
        assert_eq!(frame.count(theme::CONTOUR), 0);
        assert!(frame.count(theme::role_plot_background()) > 100);
        assert!(backdrop.kept.borrow().as_ref().unwrap().preparing.is_some());
        assert!(!super::draw_with(
            &mut frame.canvas(),
            &font,
            &v,
            &mut || true
        ));
        assert!(frame.count(theme::CONTOUR) > 0);
    }

    #[test]
    fn unfinished_contours_follow_cache_identity_and_gpu_fields_wait_for_magnitude() {
        let analysis = analyse("sin(x)*sin(y)");
        let backdrop = Backdrop::default();
        backdrop.draw_on_card(true);
        let mut v = view(&analysis, placed(Shown::square(20.0)), &backdrop);
        prepare_slice(&v, 1, 17);
        assert!(!backdrop.magnitude_ready());
        assert!(!backdrop.on_card());
        v.pointer = Some((30, 40));
        prepare_slice(&v, 1, 0);
        assert_eq!(
            backdrop
                .kept
                .borrow()
                .as_ref()
                .unwrap()
                .preparing
                .as_ref()
                .unwrap()
                .sampled,
            17
        );
        prepare_slice(&v, 1, super::MAGNITUDE_SAMPLES - 17);
        assert!(backdrop.magnitude_ready());
        assert!(backdrop.on_card());
        assert!(backdrop.kept.borrow().as_ref().unwrap().strokes.is_empty());
        // Each component of the cache identity throws away unpublished work.
        for change in 0..5 {
            prepare_slice(&v, 1, 17);
            match change {
                0 => v.serial += 1,
                1 => v.placed = panned(v.placed, 10.0, 0.0),
                2 => v.area = Rect::new(1, 2, 200, 100),
                3 => {} // buffer scale below
                _ => backdrop.draw_on_card(false),
            }
            prepare_slice(&v, if change == 3 { 2 } else { 1 }, 0);
            let held = backdrop.kept.borrow();
            let held = held.as_ref().unwrap();
            assert_eq!(held.preparing.as_ref().unwrap().sampled, 0);
            assert!(held.strokes.is_empty());
        }
    }

    #[test]
    fn a_curve_that_turns_inside_one_pixel_is_drawn_to_the_whole_reach_of_it() {
        let camera = placed(Shown::spanning((-1.0, 1.0), (-1.2, 1.2)));
        let frame = painted("sin(1/x)", &camera, None);
        let one = camera.to_window((0.0, 1.0)).1.round() as i32;
        let minus_one = camera.to_window((0.0, -1.0)).1.round() as i32;
        let drawn_near = |column: i32, row: i32| {
            ((row - 3)..=(row + 3)).any(|y| frame.pixel(column, y) == theme::CURVE)
        };
        for column in 114..=125 {
            assert!(
                drawn_near(column, one),
                "the hills in column {column} never reach one"
            );
            assert!(
                drawn_near(column, minus_one),
                "the valleys in column {column} never reach minus one"
            );
            assert_ne!(
                frame.pixel(column, 4),
                theme::CURVE,
                "column {column} is drawn above where the curve can reach"
            );
        }
    }

    #[test]
    fn a_curve_is_drawn_across_the_plot() {
        let frame = painted("x", &placed(Shown::square(20.0)), None);
        assert!(frame.count(theme::CURVE) > 40, "the line y = x is drawn");
        // The line runs corner to corner: three units to the right of the
        // middle it is three units up from it.
        assert_ne!(frame.pixel(156, 44), theme::role_plot_background());
        assert_eq!(
            frame.pixel(156, 60),
            theme::role_plot_background(),
            "and nowhere the line does not go"
        );
    }

    #[test]
    fn a_curve_of_the_other_name_is_drawn_the_other_way_round() {
        // `y^2` is a parabola opening to the right, which no sampler that only
        // walks columns could draw at all.
        let sideways = painted("y^2", &placed(Shown::square(20.0)), None);
        assert!(sideways.count(theme::CURVE) > 80);
        let ink_left = sideways.count_in(Rect::new(0, 0, 120, AREA.height), theme::CURVE);
        let ink_right = sideways.count_in(
            Rect::new(120, 0, AREA.width - 120, AREA.height),
            theme::CURVE,
        );
        assert!(
            ink_right > ink_left * 4,
            "a parabola in y opens to the right: {ink_left} left, {ink_right} right"
        );
    }

    #[test]
    fn an_equation_in_two_names_is_drawn_as_the_curve_it_describes() {
        let circle = painted("x^2 + y^2 = 25", &placed(Shown::square(20.0)), None);
        assert!(circle.count(theme::CONTOUR) > 100, "a circle is drawn");
        // The square camera fits twenty units into the shorter way across, so
        // one unit is eight pixels and the circle of five stands forty out.
        let on_the_circle = (0..AREA.width)
            .flat_map(|x| (0..AREA.height).map(move |y| (x, y)))
            .filter(|&(x, y)| circle.pixel(x, y) == theme::CONTOUR)
            .all(|(x, y)| {
                let radius = f64::from(x - 120).hypot(f64::from(y - 80));
                (radius - 40.0).abs() < 6.0
            });
        assert!(on_the_circle, "and every part of it is the same way out");
    }

    #[test]
    fn a_one_name_equation_draws_both_sides_and_marks_their_intersection() {
        // Put y = 10 through pixel centres so the exact-colour count sees the
        // solid middle of the anti-aliased horizontal stroke.
        let camera = looking_at(placed(Shown::square(40.0)), (0.0, 0.125));
        let frame = painted("3x = 10", &camera, None);
        assert!(
            frame.count(theme::CURVE) > 40,
            "the left side is its own line"
        );
        assert!(
            frame.count(theme::EQUATION_RIGHT) > 100,
            "and the constant right side is a horizontal line"
        );

        let root_pixels_around =
            |(x, y): (i32, i32)| frame.count_in(Rect::new(x - 5, y - 5, 11, 11), theme::ROOT);
        assert!(
            root_pixels_around(px(&camera, (10.0 / 3.0, 10.0))) > 8,
            "the solution is marked where the two lines meet"
        );
        assert_eq!(
            root_pixels_around(px(&camera, (10.0 / 3.0, 0.0))),
            0,
            "it is not marked as a root of a subtracted curve on the axis"
        );
    }

    #[test]
    fn a_field_paints_the_whole_plot_and_takes_its_sign_from_the_value() {
        let frame = painted("x*y", &placed(Shown::square(20.0)), None);
        assert!(
            frame.count(theme::role_plot_background()) < (AREA.width * AREA.height / 4) as usize,
            "a field covers the plot rather than leaving it empty"
        );
        // Up and to the right of the origin, x*y is positive, so it is warm;
        // up and to the left it is negative, so it is cold. Both places are
        // picked away from the grid lines, which are drawn over the field.
        let warm = frame.pixel(190, 30);
        let cold = frame.pixel(50, 30);
        let red = |colour: u32| (colour >> 16) & 0xff;
        let blue = |colour: u32| colour & 0xff;
        assert!(red(warm) > blue(warm), "above zero is warm");
        assert!(blue(cold) > red(cold), "below zero is cold");
    }

    #[test]
    fn a_pole_breaks_the_curve_rather_than_drawing_a_wall_through_it() {
        let frame = painted("1/x", &placed(Shown::square(20.0)), None);
        let drawn_down_the_pole = frame.count_in(Rect::new(120, 0, 1, AREA.height), theme::CURVE);
        assert!(
            drawn_down_the_pole < 4,
            "{drawn_down_the_pole} pixels were drawn down the pole at zero"
        );
    }

    #[test]
    fn two_samples_on_opposite_sides_of_a_pole_are_not_joined_up() {
        let area = Rect::new(0, 0, 100, 100);
        assert!(crosses_a_pole((10.0, -400.0), (11.0, 500.0), area, false));
        assert!(crosses_a_pole((10.0, 500.0), (11.0, -400.0), area, false));
        assert!(
            !crosses_a_pole((10.0, 20.0), (11.0, 80.0), area, false),
            "an ordinary steep stretch is still one curve"
        );
        assert!(
            !crosses_a_pole((10.0, -400.0), (11.0, -390.0), area, false),
            "and so are two samples that are both off the top"
        );
        assert!(crosses_a_pole((-400.0, 10.0), (500.0, 11.0), area, true));
    }

    #[test]
    fn the_solutions_of_an_equation_are_marked_on_the_plot() {
        let frame = painted("x^2 - 4 = 0", &placed(Shown::square(20.0)), None);
        assert!(frame.count(theme::ROOT) > 10, "the two roots are marked");
        // Two units at eight pixels is sixteen pixels either side of the
        // middle, and the mark is a ring three pixels across.
        assert_eq!(frame.pixel(104, 77), theme::ROOT);
        assert_eq!(frame.pixel(136, 77), theme::ROOT);
        assert_eq!(
            frame.pixel(104, 80),
            theme::role_plot_background(),
            "and it is a ring rather than a blob, so the curve stays visible"
        );
    }

    #[test]
    fn the_pointer_is_read_out_where_it_stands() {
        let frame = painted("x^2", &placed(Shown::square(20.0)), Some((80, 40)));
        assert!(
            frame.count(theme::role_crosshair()) > 200,
            "a crosshair is drawn through the pointer"
        );
        assert!(
            frame.count(theme::role_readout()) > 400,
            "and a box reads it"
        );
        assert_eq!(
            frame.pixel(80, 100),
            theme::role_crosshair(),
            "down the pointer"
        );
        assert_eq!(
            frame.pixel(20, 40),
            theme::role_crosshair(),
            "and across it"
        );
    }

    #[test]
    fn a_line_that_is_not_a_drawing_leaves_the_plot_empty() {
        let frame = painted("2 + 2", &starting().place(AREA, None), None);
        assert_eq!(
            frame.count(theme::role_plot_background()),
            ((AREA.width - 2) * (AREA.height - 2)) as usize,
            "everything but the one-pixel edge"
        );
    }

    #[test]
    fn the_typical_size_of_a_field_is_what_its_colours_are_scaled_to() {
        let camera = placed(Shown::square(20.0));
        let magnitude = |input: &str| {
            let analysis = analyse(input);
            let backdrop = Backdrop::default();
            typical_magnitude(&View {
                serial: 0,
                ..view(&analysis, camera, &backdrop)
            })
        };
        assert!(magnitude("sin(x)*sin(y)") < 1.0);
        assert!(magnitude("100*x*y") > 100.0);
        assert!(
            magnitude("0") > 0.0,
            "a field that is zero everywhere still has a scale to divide by"
        );
    }

    #[test]
    fn a_value_with_no_answer_leaves_the_field_alone() {
        assert_eq!(field_colour(f64::NAN, 1.0), None);
        let warm = field_colour(5.0, 1.0).expect("a colour");
        let cold = field_colour(-5.0, 1.0).expect("a colour");
        assert_ne!(warm, cold);
        assert_eq!(
            field_colour(0.0, 1.0),
            Some(theme::role_plot_background()),
            "and zero is the plot's own colour"
        );
    }

    #[test]
    fn the_boxes_reported_for_a_curve_are_the_pixels_it_was_drawn_through() {
        let analysis = analyse("x");
        let backdrop = Backdrop::default();
        let v = View {
            serial: 0,
            ..view(&analysis, placed(Shown::square(20.0)), &backdrop)
        };
        let boxes = curve_boxes(&v, Var::X, CurveSource::Expression, 120, 8);
        assert_eq!(boxes.len(), 16);
        for box_of_curve in &boxes {
            assert!(box_of_curve.width > 0 && box_of_curve.height > 0);
            assert_eq!(
                box_of_curve.intersect(AREA),
                *box_of_curve,
                "a reported box never leaves the plot"
            );
        }
        let middle = boxes[8];
        assert!((middle.y - 80).abs() <= 3, "the curve is at {middle:?}");

        let outside = curve_boxes(&v, Var::X, CurveSource::Expression, -400, 8);
        assert!(outside.is_empty(), "and nothing is reported off the plot");
    }

    #[test]
    fn a_path_is_drawn_along_its_whole_track_and_round_when_it_is_a_circle() {
        let camera = placed(Shown::square_around((-1.2, 1.2), (-1.2, 1.2)));
        let frame = painted("(cos t, sin t)", &camera, None);
        // Where t starts, at the angle of nothing, is marked over the track.
        for step in 1..16 {
            let angle = std::f64::consts::TAU * f64::from(step) / 16.0;
            let (x, y) = px(&camera, (angle.cos(), angle.sin()));
            assert!(
                frame.has_near(x, y, 2, theme::CURVE),
                "the circle passes by {angle}"
            );
        }
        let (cx, cy) = px(&camera, (0.0, 0.0));
        assert_ne!(
            frame.pixel(cx, cy),
            theme::CURVE,
            "and not through its middle"
        );
    }

    #[test]
    fn a_path_that_jumps_is_drawn_with_a_gap_where_it_jumps() {
        // A staircase: flat runs with a jump of one between them, which no
        // halving of t closes.
        let camera = placed(Shown::square_around((-0.5, 3.5), (-0.5, 3.5)));
        // Offset by 0.5 px so horizontal steps hit pixel centres: single-pass track rendering
        // splits an edge-aligned stroke into two 0.9-alpha rows instead of full colour.
        let camera = looking_at(
            camera,
            (camera.at().0, camera.at().1 + 0.5 / camera.scale().1),
        );
        let frame = painted("(t, floor t), 0 <= t <= 2.99", &camera, None);
        let (x, _) = camera.to_window((1.0, 0.0));
        let (_, middle) = camera.to_window((0.0, 0.5));
        let riser = ((x.round() as i32 - 1)..=(x.round() as i32 + 1))
            .any(|column| frame.pixel(column, middle.floor() as i32) == theme::CURVE);
        assert!(!riser, "the jump at one is not drawn as a wall");
        let (x, y) = camera.to_window((0.5, 0.0));
        assert_eq!(
            frame.pixel(x.round() as i32, y.floor() as i32),
            theme::CURVE,
            "but the steps are"
        );
    }

    #[test]
    fn a_path_with_far_ends_on_either_side_of_nought_is_drawn_along_its_track() {
        // `t` from -1e308 to 1e308 is too far across to subtract, but the
        // track it scales down to runs from -1 to 1 like an ordinary one.
        let analysis = analyse("(t/1e308, 0), -1e308 <= t <= 1e308");
        let backdrop = Backdrop::default();
        let v = View {
            serial: 0,
            ..view(
                &analysis,
                placed(Shown::square_around((-1.2, 1.2), (-1.2, 1.2))),
                &backdrop,
            )
        };
        let strokes = super::path_strokes(&v);
        assert!(
            strokes
                .iter()
                .flatten()
                .all(|point| point.0.is_finite() && point.1.is_finite()),
            "every stroke is somewhere"
        );
        assert!(
            strokes.windows(2).all(|pair| pair[0][1] == pair[1][0])
                && strokes.iter().all(|[start, end]| start.0 <= end.0),
            "the strokes run on from each other, left to right"
        );
        let (first, last) = (strokes.first(), strokes.last());
        let (start, end) = (
            v.placed.to_window((-1.0, 0.0)),
            v.placed.to_window((1.0, 0.0)),
        );
        let near = |at: (f64, f64), to: (f64, f64)| (at.0 - to.0).hypot(at.1 - to.1) < 0.5;
        assert!(
            first.is_some_and(|[at, _]| near(*at, start))
                && last.is_some_and(|[_, at]| near(*at, end)),
            "the track runs from {start:?} to {end:?}: {first:?} … {last:?}"
        );
    }

    #[test]
    fn a_path_that_stands_still_is_still_marked_where_it_stands() {
        let camera = placed(Shown::square_around((0.0, 4.0), (0.0, 4.0)));
        let frame = painted("(1, 2)", &camera, None);
        let (x, y) = px(&camera, (1.0, 2.0));
        assert_eq!(frame.pixel(x, y), theme::ROOT);
    }

    #[test]
    fn a_complex_value_is_coloured_by_its_direction_and_its_size() {
        use super::domain_colour;
        use crate::complex::Complex;
        let red = domain_colour(Complex::real(1.0)).expect("a colour");
        assert!(
            (red >> 16) & 0xff > (red >> 8) & 0xff && (red >> 16) & 0xff > red & 0xff,
            "the positive real line is red: {red:08x}"
        );
        let cyan = domain_colour(Complex::real(-1.0)).expect("a colour");
        assert!(
            cyan & 0xff > (cyan >> 16) & 0xff,
            "and the negative one cyan"
        );
        let brightness =
            |colour: u32| (colour >> 16 & 0xff) + (colour >> 8 & 0xff) + (colour & 0xff);
        let small = domain_colour(Complex::real(0.01)).expect("a colour");
        let large = domain_colour(Complex::real(100.0)).expect("a colour");
        assert!(brightness(small) < brightness(red) && brightness(red) < brightness(large));
        assert_eq!(domain_colour(Complex::new(f64::NAN, 0.0)), None);
        let camera = placed(Shown::square_around((-2.0, 2.0), (-2.0, 2.0)));
        let frame = painted("z^3 - 1", &camera, None);
        let (rx, ry) = px(&camera, (1.0, 0.0));
        let (fx, fy) = px(&camera, (-1.8, 1.8));
        assert!(
            brightness(frame.pixel(rx, ry)) < brightness(frame.pixel(fx, fy)),
            "dark at a zero, bright far from it"
        );
    }

    #[test]
    fn the_zeros_and_poles_of_a_complex_value_in_view_are_marked_and_listed() {
        let analysis = analyse("(z^2 + 1)/(z - 1)");
        let camera = placed(Shown::square_around((-2.0, 2.0), (-2.0, 2.0)));
        let backdrop = Backdrop::default();
        let (frame, _) = draw_view(&View {
            serial: 3,
            ..view(&analysis, camera, &backdrop)
        });
        assert_eq!(
            backdrop.found_note(3).as_deref(),
            Some("zeros in view: \u{2212}i, i \u{2014} pole: 1")
        );
        assert_eq!(
            backdrop.found_note(4),
            None,
            "only for the line they were found for"
        );
        assert!(frame.count(theme::ROOT) > 0, "the zeros are marked");
    }

    #[test]
    fn an_orbit_is_drawn_as_dots_brightest_where_it_comes_back() {
        let analysis = analyse("orbit(x w (1 - w), w, 0.5, 400)");
        let camera = placed(Shown::spanning((2.5, 4.0), (0.0, 1.0)));
        let backdrop = Backdrop::default();
        draw_view(&view(&analysis, camera, &backdrop));
        let kept = backdrop.kept.borrow();
        let kept = kept.as_ref().expect("a drawing");
        assert!(kept.working.is_none(), "worked out to its finest");
        // Where it settles on one value, every dot of a column falls in one
        // pixel, which is as bright as a dot gets.
        let (x, y) = camera.to_window((2.8, 1.0 - 1.0 / 2.8));
        let column: Vec<u32> = kept
            .shown
            .iter()
            .filter(|(block, _)| block.x <= x as i32 && x as i32 <= block.right())
            .map(|(_, colour)| *colour)
            .collect();
        assert!(!column.is_empty(), "the column at r = 2.8 has dots");
        assert!(
            kept.shown.iter().any(|(block, colour)| {
                *colour == theme::CURVE && (f64::from(block.y) - y).abs() <= 1.0
            }),
            "its one value is drawn at its brightest"
        );
    }

    #[test]
    fn an_orbit_in_the_plane_is_drawn_brightest_where_it_comes_back() {
        let analysis = analyse("orbit(1 - 1.4re(w)^2 + im(w) + 0.3*re(w)*i, w, 0, 20000)");
        let camera = placed(Shown::square_around((-1.5, 1.5), (-0.5, 0.5)));
        let backdrop = Backdrop::default();
        draw_view(&view(&analysis, camera, &backdrop));
        let kept = backdrop.kept.borrow();
        let shown = &kept.as_ref().expect("a drawing").shown;
        assert!(
            shown.len() > 100,
            "a cloud of dots, {} of them",
            shown.len()
        );
        let brightest = super::cloud_colour(1.0);
        assert!(
            shown.iter().any(|(_, colour)| *colour == brightest),
            "the pixel come back to most glows"
        );
    }

    #[test]
    fn solution_marks_copy_fixed_numbers_in_every_region() {
        with_all_regions(|_| {
            let analysis = analyse("x=1.5");
            let camera = placed(Shown::square(20.0));
            let backdrop = Backdrop::default();
            super::prepare(&view(&analysis, camera, &backdrop), 1);
            assert_eq!(
                super::mark_near(&backdrop, &analysis, camera, px(&camera, (1.5, 1.5)), 1)
                    .as_deref(),
                Some("1.5e0")
            );
            let found = crate::zeros::Found {
                at: crate::complex::Complex::new(1234.5, 1.5),
                pole: false,
            };
            assert_eq!(found.copied(), "1.2345e3 + 1.5e0i");
        });
    }

    #[test]
    fn sampled_plot_marks_never_replace_a_certificate_or_an_unresolved_answer() {
        let camera = placed(Shown::square_around((-3.0, 3.0), (-3.0, 3.0)));
        for input in [
            "(x^2-1)^2 + 1e-15 = 0",
            "(x-1)^2 = 2^-200",
            "(x^2-2)/(x-sqrt(2)) = 0",
            "x = 1",
            "sin(x) = 0",
        ] {
            let analysis = analyse(input);
            let backdrop = Backdrop::default();
            super::prepare(&view(&analysis, camera, &backdrop), 1);
            {
                let kept = backdrop.kept.borrow();
                let kept = kept.as_ref().expect("the equation is drawn");
                if input == "sin(x) = 0" {
                    assert!(
                        !kept.solutions.is_empty(),
                        "sampled searches still find marks"
                    );
                } else {
                    assert!(kept.solutions.is_empty(), "{input}: no sampled additions");
                }
            }
            if input == "x = 1" {
                assert_eq!(
                    super::mark_near(&backdrop, &analysis, camera, px(&camera, (1.0, 1.0)), 1)
                        .as_deref(),
                    Some("1")
                );
            } else if input != "sin(x) = 0" {
                assert!(analysis.marked().is_empty());
                for x in [1.0, std::f64::consts::SQRT_2] {
                    assert_eq!(
                        super::mark_near(&backdrop, &analysis, camera, px(&camera, (x, 0.0)), 1),
                        None,
                        "{input}: an unrepresented root cannot be copied"
                    );
                }
            }
        }
    }

    #[test]
    fn a_click_on_a_mark_copies_the_value_it_marks() {
        let analysis = analyse("x^2 = 2");
        let camera = placed(Shown::square_around((-3.0, 3.0), (-3.0, 3.0)));
        let backdrop = Backdrop::default();
        draw_view(&View {
            serial: 5,
            ..view(&analysis, camera, &backdrop)
        });
        let (x, y) = px(&camera, (std::f64::consts::SQRT_2, 2.0));
        let at = (x + 2, y - 1);
        assert_eq!(
            super::mark_near(&backdrop, &analysis, camera, at, 5).as_deref(),
            Some("1.4142135623730951e0")
        );
        assert_eq!(
            super::mark_near(&backdrop, &analysis, camera, (5, 5), 5),
            None,
            "nowhere near a mark"
        );
        assert_eq!(
            super::mark_near(&backdrop, &analysis, camera, at, 6),
            None,
            "nor for another line"
        );
    }

    #[test]
    fn a_scene_lays_its_blocks_into_one_picture_that_paints_as_they_did() {
        use super::{CameraDelta, Raster};
        let area = Rect::new(4, 2, 40, 30);
        let colour = |index: u32| theme::CURVE.wrapping_add(index * 7919);
        // Single pixels as a cloud has, larger blocks as a coarse level
        // has, overlapping and running past the plot's edge.
        let mut blocks: Vec<(Rect, u32)> = (0..300_u32)
            .map(|index| {
                let x = i32::try_from(index * 37 % 44).unwrap();
                let y = i32::try_from(index * 11 % 34).unwrap();
                (Rect::new(x, y, 1, 1), colour(index))
            })
            .collect();
        blocks.push((Rect::new(10, 10, 8, 8), colour(301)));
        blocks.push((Rect::new(38, 28, 8, 8), colour(302)));
        let raster = Raster::of(blocks.iter(), area, 1);
        let mut expected = Surface::new(48, 36);
        expected.canvas().clipped(area, |canvas| {
            for (block, colour) in &blocks {
                canvas.fill_device(*block, *colour);
            }
        });
        let mut painted = Surface::new(48, 36);
        let unmoved = CameraDelta {
            scale: (1.0, 1.0),
            offset: (0.0, 0.0),
        };
        painted
            .canvas()
            .clipped(area, |canvas| raster.paint(canvas, unmoved, 1, area));
        assert!(
            painted.bytes == expected.bytes,
            "copied rows are the blocks painted one by one"
        );

        let moved = CameraDelta {
            scale: (1.0, 1.0),
            offset: (2.0, 0.0),
        };
        let mut dragged = Surface::new(48, 36);
        dragged
            .canvas()
            .clipped(area, |canvas| raster.paint(canvas, moved, 1, area));
        assert_eq!(dragged.pixel(14, 12), expected.pixel(12, 12));
        assert_eq!(dragged.pixel(4, 12), 0, "nothing was worked out there yet");
    }

    /// A picture from the worker holding only these copyable marks, each a
    /// location's name, where it is and what it copies.
    fn marked(key: Painted, marks: &[(u32, (f64, f64), &str)]) -> Arc<Scene> {
        Arc::new(Scene {
            key,
            drawing: Drawing::Domain,
            magnitude: 1.0,
            magnitude_ready: true,
            raster: super::Raster::default(),
            strokes: Vec::new(),
            arrows: Vec::new(),
            curves: Arc::new(Vec::new()),
            marks: Arc::new(super::MarkSet {
                key,
                marks: marks
                    .iter()
                    .map(|(id, (x, y), copied)| super::Mark {
                        x: *x,
                        y: *y,
                        size: 3.5,
                        colour: theme::ROOT,
                        width: 1.5,
                        copied: Some((*copied).to_owned()),
                        id: Some(super::MarkId::Location {
                            id: *id,
                            pole: false,
                        }),
                    })
                    .collect(),
            }),
            note: None,
            pointer: None,
            rows: Vec::new(),
            dots: Vec::new(),
            probe: None,
            probe_rows: Vec::new(),
            probe_values: Vec::new(),
            refining: true,
        })
    }

    #[test]
    fn a_held_press_copies_the_mark_it_took_hold_of_whatever_arrives_meanwhile() {
        let analysis = analyse("z");
        let camera = placed(Shown::square_around((-2.0, 2.0), (-2.0, 2.0)));
        let key = super::identity(camera, 7, 1, false);
        let at = px(&camera, (0.5, 0.5));
        let backdrop = background_marked(key, &[(0, (0.5, 0.5), "a")]);
        // The pointer comes onto the plot and presses on the mark; a newer
        // slice of the search puts another location exactly there.
        backdrop.pointer_over_plot(true);
        backdrop.press_mark(camera, at, 7);
        assert!(backdrop.accept(marked(key, &[(1, (0.5, 0.5), "b"), (0, (0.6, 0.5), "a")])));
        // Let go now, the pointer resting on the plot would still hold them.
        assert_eq!(
            backdrop.marks.borrow().waiting(),
            Some("newer finds are marked once the pointer leaves the plot")
        );
        assert_eq!(
            backdrop
                .release_mark(&analysis, camera, at, 7, true)
                .as_deref(),
            Some("a"),
            "the press copies what it pressed"
        );
        assert_eq!(shown_marks(&backdrop).map(|(_, n)| n), Some(1));
        assert!(backdrop.marks.borrow().waiting().is_some());
        assert!(backdrop.pointer_over_plot(false), "shown once it leaves");
        assert_eq!(shown_marks(&backdrop).map(|(_, n)| n), Some(2));

        // A press on nothing copies nothing, even when a mark arrives under it
        // before it is let go.
        let backdrop = background_marked(key, &[]);
        backdrop.pointer_over_plot(true);
        backdrop.press_mark(camera, at, 7);
        assert!(backdrop.accept(marked(key, &[(0, (0.5, 0.5), "a")])));
        assert_eq!(backdrop.release_mark(&analysis, camera, at, 7, true), None);

        // Nor does a press on a mark that is let go out of its reach, or after
        // the picture changed, or that was a drag rather than a click.
        let backdrop = background_marked(key, &[(0, (0.5, 0.5), "a")]);
        for (release_at, serial, clicked, expected) in [
            (px(&camera, (1.5, 1.5)), 7, true, None),
            (at, 8, true, None),
            (at, 7, false, None),
            (at, 7, true, Some("a")),
        ] {
            backdrop.press_mark(camera, at, 7);
            assert_eq!(
                backdrop
                    .release_mark(&analysis, camera, release_at, serial, clicked)
                    .as_deref(),
                expected
            );
        }
    }

    #[test]
    fn a_search_is_put_down_only_for_its_own_cancelled_or_replaced_work() {
        let analysis = analyse("z^6 - 0.2^6");
        let camera = placed(Shown::square_around((-2.0, 2.0), (-2.0, 2.0)));
        let backdrop = Backdrop::default();
        let key = super::identity(camera, 1, 1, false);
        backdrop.search_running_for_test(&analysis, camera, 1, 5);
        backdrop.retire_search(5);
        backdrop.abort_search(super::identity(camera, 2, 1, false), 5);
        backdrop.abort_search(key, 4);
        assert_eq!(backdrop.search_for_test(), "running", "not for other work");
        backdrop.abort_search(key, 5);
        assert_eq!(backdrop.search_for_test(), "aborted");
        backdrop.search_running_for_test(&analysis, camera, 1, 5);
        backdrop.retire_search(6);
        assert_eq!(
            backdrop.search_for_test(),
            "aborted",
            "replaced by newer work"
        );
        draw_view(&view(&analysis, camera, &backdrop));
        assert_eq!(backdrop.search_for_test(), "done");
        let note = backdrop.found_note(1).expect("a note");
        assert!(note.starts_with("zeros in view: "), "{note}");
        assert!(
            note.ends_with(", … 1 more"),
            "six of them, five listed: {note}"
        );
    }

    #[test]
    fn changing_the_line_lets_go_of_a_press_on_a_mark() {
        let analysis = analyse("z");
        let camera = placed(Shown::square_around((-2.0, 2.0), (-2.0, 2.0)));
        let key = super::identity(camera, 7, 1, false);
        let at = px(&camera, (0.5, 0.5));
        let backdrop = background_marked(key, &[(0, (0.5, 0.5), "a")]);
        // Held on a mark, the line is changed before its new analysis is on
        // show: the release copies nothing, though the picture is the same.
        backdrop.press_mark(camera, at, 7);
        backdrop.forget_press();
        assert_eq!(backdrop.release_mark(&analysis, camera, at, 7, true), None);
        // A key the line takes — a caret move — lets go of the press too, but
        // marks waiting for the pointer to leave still wait.
        backdrop.pointer_over_plot(true);
        backdrop.press_mark(camera, at, 7);
        assert!(backdrop.accept(marked(key, &[(0, (0.5, 0.5), "a"), (1, (1.0, 1.0), "b")])));
        backdrop.drop_press();
        assert!(backdrop.marks.borrow().waiting().is_some());
        assert_eq!(backdrop.release_mark(&analysis, camera, at, 7, true), None);
        assert!(backdrop.pointer_over_plot(false), "shown once it leaves");
        // A press on nothing, with newer marks waiting under the pointer: the
        // change lets go of the press and of the marks for the old line.
        let empty = background_marked(key, &[]);
        empty.pointer_over_plot(true);
        empty.press_mark(camera, at, 7);
        assert!(empty.accept(marked(key, &[(0, (0.5, 0.5), "a")])));
        empty.forget_press();
        assert!(empty.marks.borrow().waiting().is_none());
        assert_eq!(empty.release_mark(&analysis, camera, at, 7, true), None);
        assert_eq!(shown_marks(&empty).map(|(_, n)| n), Some(0));
    }

    #[test]
    fn a_new_picture_is_marked_at_once_under_a_resting_pointer() {
        let camera = placed(Shown::square_around((-2.0, 2.0), (-2.0, 2.0)));
        let first = super::identity(camera, 1, 1, false);
        let backdrop = background_marked(first, &[(0, (0.5, 0.5), "a")]);
        backdrop.pointer_over_plot(true);
        // Another slice of the same picture waits for the pointer...
        assert!(backdrop.accept(marked(first, &[(0, (0.5, 0.5), "a"), (1, (1.0, 1.0), "b")])));
        assert_eq!(shown_marks(&backdrop), Some((first, 1)));
        // ...but a line typed anew is the answer asked for, shown at once.
        let second = super::identity(camera, 2, 1, false);
        backdrop.want(second);
        assert!(backdrop.accept(marked(second, &[(0, (-1.0, 0.0), "c")])));
        assert_eq!(shown_marks(&backdrop), Some((second, 1)));
    }

    #[test]
    fn every_zero_of_a_curve_in_view_is_found_not_only_the_nearest() {
        let note = |input: &str, camera: &Placed| {
            let analysis = analyse(input);
            let backdrop = Backdrop::default();
            draw_view(&view(&analysis, *camera, &backdrop));
            backdrop.found_note(1)
        };
        // Far out along the line, where the answer's eight nearest zero are
        // all out of view.
        let far = placed(Shown::square_around((100.0, 110.0), (-2.0, 2.0)));
        // A pace of two units, so no two zeros of the sine share one.
        let many = placed(Shown::square_around((0.5, 500.5), (-2.0, 2.0)));
        let crowded = note("sin(x)", &many).expect("zeros in view");
        assert!(
            crowded.ends_with("\u{2026} 154 more"),
            "every one of the 159 zeros in view, not the first 64: {crowded}"
        );
        let sine = note("sin(x)", &far).expect("zeros in view");
        assert!(
            sine.starts_with("zeros in view: x = 100.530964915, 103.672557568"),
            "{sine}"
        );
        let square = note(
            "x^2 = 2",
            &placed(Shown::square_around((-3.0, 3.0), (-3.0, 3.0))),
        );
        assert_eq!(
            square.as_deref(),
            None,
            "the certificate owns its roots; sampled view searches add none"
        );
        assert_eq!(
            analyse("x^2 = 2").marked(),
            &[-std::f64::consts::SQRT_2, std::f64::consts::SQRT_2]
        );
        assert_eq!(
            note("x^2 + 1", &far),
            None,
            "nothing to say where there is nothing"
        );
    }

    #[test]
    fn what_a_drawing_painted_is_kept_while_only_the_pointer_moves() {
        let analysis = analyse("sin(x y)");
        let camera = placed(Shown::square_around((-3.0, 3.0), (-3.0, 3.0)));
        let backdrop = Backdrop::default();
        let mut frame = Surface::new(AREA.width, AREA.height);
        let paint =
            |frame: &mut Surface, serial: u64, pointer: Option<(i32, i32)>, camera: &Placed| {
                draw_on(
                    frame,
                    &View {
                        serial,
                        pointer,
                        ..view(&analysis, *camera, &backdrop)
                    },
                );
            };
        paint(&mut frame, 1, None, &camera);
        let first = backdrop
            .kept
            .borrow()
            .as_ref()
            .map(|kept| kept.shown.as_ptr());
        paint(&mut frame, 1, Some((40, 40)), &camera);
        let again = backdrop
            .kept
            .borrow()
            .as_ref()
            .map(|kept| kept.shown.as_ptr());
        assert_eq!(first, again, "moving the pointer paints from what was kept");
        let moved = panned(camera, 10.0, 0.0);
        paint(&mut frame, 1, None, &moved);
        let key = backdrop.kept.borrow().as_ref().map(|kept| kept.key);
        assert_eq!(
            key.map(|key| key.camera[0]),
            Some(moved.at().0.to_bits()),
            "moving the plane paints it again"
        );
        paint(&mut frame, 2, None, &moved);
        assert_eq!(
            backdrop.kept.borrow().as_ref().map(|kept| kept.key.serial),
            Some(2),
            "and so does a line worked out again"
        );
    }

    #[test]
    fn an_escape_is_banded_and_the_set_that_stays_is_left_dark() {
        use super::escape_colour;
        assert_eq!(escape_colour(f64::NAN), None);
        let blue = escape_colour(0.0).expect("a colour");
        assert_eq!(blue, 0xff00_0764, "a turn starts deep blue");
        assert_eq!(
            escape_colour(12.0),
            Some(blue),
            "and starts again a turn later"
        );
        let white = escape_colour(12.0 * 0.42).expect("a colour");
        assert_eq!(white, 0xffed_ffff);
        let between = escape_colour(12.0 * 0.29).expect("a colour");
        assert!(between != blue && between != white, "the bands blend");
        let camera = placed(Shown::square_around((-2.2, 0.8), (-1.5, 1.5)));
        let frame = painted("escape(w^2 + z, w, 0, 60)", &camera, None);
        // Off the axis, whose line is drawn over the set.
        let (ix, iy) = px(&camera, (-0.2, 0.15));
        assert_eq!(
            frame.pixel(ix, iy),
            theme::role_plot_background(),
            "inside the Mandelbrot set nothing escapes"
        );
        let (ox, oy) = px(&camera, (0.6, 1.2));
        assert_ne!(frame.pixel(ox, oy), theme::role_plot_background());
    }

    #[test]
    fn a_picture_is_refined_coarse_to_fine_and_hands_the_window_back_between() {
        let analysis = analyse("escape(w^2 + z, w, 0, 60)");
        let camera = placed(Shown::square_around((-2.2, 0.8), (-1.5, 1.5)));
        let backdrop = Backdrop::default();
        let mut frame = Surface::new(AREA.width, AREA.height);
        // A deadline already past: only the coarsest level, which is never
        // left unfinished, is painted, and the plot asks to be painted again.
        let past = std::time::Instant::now();
        let paint = |frame: &mut Surface, deadline| {
            draw_on(
                frame,
                &View {
                    deadline,
                    ..view(&analysis, camera, &backdrop)
                },
            )
        };
        assert!(paint(&mut frame, Some(past)), "more to come");
        let coarse = backdrop.kept.borrow().as_ref().map(|kept| kept.shown.len());
        assert!(
            coarse.is_some_and(|blocks| blocks > 0),
            "a whole first picture"
        );
        assert_eq!(
            backdrop
                .kept
                .borrow()
                .as_ref()
                .and_then(|kept| kept.working.as_ref().map(|working| working.level)),
            Some(super::Level::Blocks(8)),
            "the next level is under way"
        );
        assert!(!paint(&mut frame, None), "and with no deadline it finishes");
        let finest = backdrop.kept.borrow().as_ref().map(|kept| kept.shown.len());
        assert!(
            finest > coarse,
            "with far more of it: {finest:?} after {coarse:?}"
        );
    }

    #[test]
    fn a_picture_with_nothing_to_colour_still_hands_the_window_back_between_levels() {
        // Starts at `w=0` so no point escapes (`w^2*z = 0`), forcing all 200 iterations per point
        // to verify only the coarsest level finishes in one frame and finer levels yield.
        let analysis = analyse("escape(w ^2  z, w, 0, 200)");
        assert_eq!(analysis.drawing(), Some(Drawing::Escape));
        let camera = placed(Shown::square_around((-3.0, 3.0), (-3.0, 3.0)));
        let backdrop = Backdrop::default();
        let (_, refining) = draw_view(&View {
            deadline: Some(std::time::Instant::now()),
            ..view(&analysis, camera, &backdrop)
        });
        let kept = backdrop.kept.borrow();
        let kept = kept.as_ref().expect("a drawing");
        assert!(
            kept.shown.is_empty(),
            "nothing escapes, so nothing is coloured"
        );
        assert_eq!(
            kept.working.as_ref().map(|working| working.level),
            Some(super::Level::Blocks(8)),
            "the coarsest level is finished and the next is left for later"
        );
        assert!(refining, "more to come");
    }

    #[test]
    fn a_smoothed_pixel_is_the_mean_of_the_points_inside_it() {
        use super::mean_colour;
        assert_eq!(
            mean_colour([0xff00_0000, 0xffff_ffff, 0xff00_0000, 0xffff_ffff]),
            0xff80_8080
        );
        assert_eq!(mean_colour([0xff12_3456; 4]), 0xff12_3456);
    }

    #[test]
    fn every_member_of_a_family_is_drawn_in_its_own_colour() {
        use super::member_colour;
        assert_eq!(member_colour(0, 5), theme::CURVE);
        assert_eq!(member_colour(4, 5), theme::role_answer());
        assert_eq!(member_colour(2, 5), theme::EQUATION_RIGHT);
        assert_eq!(member_colour(0, 1), theme::CURVE);
        let camera = placed(Shown::spanning((-3.0, 3.0), (-4.0, 4.0)));
        let frame = painted("family(n x, n, 1, 3)", &camera, None);
        for (slope, colour) in [(1.0, member_colour(0, 3)), (3.0, member_colour(2, 3))] {
            let (col, row) = px(&camera, (1.0, slope));
            assert!(
                frame.has_near(col, row, 2, colour),
                "the line of slope {slope} in its own colour"
            );
        }
    }

    #[test]
    fn a_field_of_arrows_follows_the_flow_and_is_coloured_by_its_speed() {
        use super::speed_colour;
        assert_eq!(speed_colour(0.0), theme::CURVE);
        assert_eq!(speed_colour(1.0), theme::role_answer());
        // A whirl round the origin: arrows go round it anticlockwise, so
        // just to its right they point up the screen.
        let camera = placed(Shown::square_around((-3.0, 3.0), (-3.0, 3.0)));
        let frame = painted("(-y, x)", &camera, None);
        let painted = frame.count_other_in(AREA, theme::role_plot_background());
        assert!(painted > 1_000, "arrows all over: {painted} pixels");
        assert_eq!(
            analyse("(-y, x)").arrow(crate::eval::Point::at(1.0, 0.0)),
            (-0.0, 1.0)
        );
    }

    #[test]
    fn a_path_through_a_field_follows_the_flow_from_where_it_starts() {
        // A pendulum let go at 2.5 radians swings out to minus 2.5 and back:
        // its path is a closed loop through both.
        let camera = placed(Shown::square_around((-4.0, 4.0), (-4.0, 4.0)));
        let backdrop = Backdrop::default();
        let make = |analysis| View {
            serial: 0,
            ..view(analysis, camera, &backdrop)
        };
        let swinging = analyse("(y, -sin x), (2.5, 0)");
        let path = super::trajectory(&make(&swinging), (2.5, 0.0), 1.0);
        let far = camera.to_window((-2.5, 0.0));
        assert!(
            path.iter()
                .any(|point| (point.0 - far.0).hypot(point.1 - far.1) < 2.0),
            "out to the other side"
        );
        let edge = camera.to_window((2.6, 0.0)).0;
        assert!(
            path.iter().all(|point| point.0 <= edge),
            "and never past where it was let go"
        );
        assert_eq!(
            path.last(),
            path.first(),
            "a loop is drawn once, back to its start"
        );
        // Pushed hard enough it goes over the top and on round, out of view.
        let spinning = analyse("(y, -sin x), (0, 2.5)");
        let path = super::trajectory(&make(&spinning), (0.0, 2.5), 1.0);
        let last = path.last().copied().expect("a path");
        assert!(
            last.0 > f64::from(AREA.right()),
            "off to the right: {last:?}"
        );
        // A pendulum at rest stays where it is.
        assert_eq!(
            super::trajectory(&make(&swinging), (0.0, 0.0), 1.0).len(),
            1
        );
    }
}
