//! Records every `[crate::text::Text]` line drawn during paint so the shell can select and copy
//! text (`[seeddesk_ui::shown_text]`) without per-view wiring, rejoining paragraphs broken by
//! `[crate::text::wrap]`.
//! `[control]` marks control text (plain click stays with control, right-click copies);
//! `[unrecorded]` omits editable fields and secrets.

use seeddesk_ui::shown_text::{Area, ShownLine, ShownText};
use seeddesk_ui::text_layout::LineLayout;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use crate::geom::Rect;

struct Recording {
    shown: ShownText,
    highlights: Vec<(u64, Range<usize>)>,
    /// The window's scale and size in buffer pixels, for text a window
    /// letters without a canvas ([`shown_without_canvas`]).
    scale: i32,
    size: (i32, i32),
    /// For a window presenting itself: how much of it the canvases over it
    /// painted.
    presenting: Option<Option<Rect>>,
}

/// Sends just the visibility bit to one window's own surface.
pub type InputMarker = Arc<dyn Fn(bool) + Send + Sync>;

thread_local! {
    static RECORDING: RefCell<Option<Recording>> = const { RefCell::new(None) };
    static PRIVATE_INPUT: Cell<bool> = const { Cell::new(false) };
    static WHOLE_INTERFACE: Cell<bool> = const { Cell::new(false) };
    static BEFORE_PRESENT: Cell<Option<InputMarker>> = const { Cell::new(None) };
    static CONTROLS: Cell<u32> = const { Cell::new(0) };
    static UNRECORDED: Cell<u32> = const { Cell::new(0) };
    /// The control being drawn now: lines drawn in one control share it.
    static GROUP: Cell<u64> = const { Cell::new(0) };
    /// Monotonic control group ID; never reused on this thread so merged window records never
    /// collide.
    static GROUPS: Cell<u64> = const { Cell::new(0) };
    /// What [`crate::text::wrap`] took out between two rows it broke one
    /// paragraph into, by the two rows.
    static WRAPS: RefCell<HashMap<(String, String), String>> = RefCell::new(HashMap::new());
}

/// A window's paint pass. Only the presence of private input crosses the
/// widget boundary, including fields that have no text to record.
#[must_use]
pub struct InputFrame {
    previous: bool,
    previous_whole: bool,
    previous_present: Option<InputMarker>,
    thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl InputFrame {
    pub fn enter() -> Self {
        Self {
            previous: PRIVATE_INPUT.replace(false),
            previous_whole: WHOLE_INTERFACE.replace(false),
            previous_present: BEFORE_PRESENT.take(),
            thread: std::marker::PhantomData,
        }
    }

    #[must_use]
    pub fn sensitive(&self) -> bool {
        PRIVATE_INPUT.get()
    }

    /// Notifies the surface before the presenter's commit as soon as the first sensitive field is
    /// drawn, regardless of call order.
    pub fn before_present(&self, notify: InputMarker) {
        if self.sensitive() {
            notify(true);
        } else {
            BEFORE_PRESENT.set(Some(notify));
        }
    }

    /// Two disjoint partial paints can have a full bounding box while
    /// leaving the old private field visible between them.
    #[must_use]
    pub fn whole_interface(&self) -> bool {
        WHOLE_INTERFACE.get()
    }
}

impl Drop for InputFrame {
    fn drop(&mut self) {
        PRIVATE_INPUT.set(self.previous);
        WHOLE_INTERFACE.set(self.previous_whole);
        BEFORE_PRESENT.set(self.previous_present.take());
    }
}

/// Mark the current frame even inside an `unrecorded` scope.
pub fn mark_sensitive_input() {
    PRIVATE_INPUT.set(true);
    if let Some(notify) = BEFORE_PRESENT.take() {
        notify(true);
    }
}

/// How many wrap points are remembered before the oldest are forgotten:
/// far more rows than a window shows, few enough to cost nothing.
const REMEMBERED_WRAPS: usize = 4096;

/// Run `paint` recording every line it draws, laying `highlights` (line
/// identity and selected bytes) behind the lines they name. Answers what
/// `paint` answered and the lines it drew.
pub fn recording<T>(
    highlights: Vec<(u64, Range<usize>)>,
    (scale, size): (i32, (i32, i32)),
    paint: impl FnOnce() -> T,
) -> (T, ShownText) {
    let (result, shown, _) = record_while(highlights, scale, size, false, paint);
    (result, shown)
}

/// Like `[recording]` for a self-presenting window (`size` in buffer pixels), also returning the
/// buffer-pixel rect painted by overlay canvases (the region whose text record is replaced).
/// Returns `None` for the rect when no canvas over the whole window was painted.
pub fn presenting<T>(
    highlights: Vec<(u64, Range<usize>)>,
    (scale, size): (i32, (i32, i32)),
    paint: impl FnOnce() -> T,
) -> (T, ShownText, Option<Rect>) {
    record_while(highlights, scale, size, true, paint)
}

fn record_while<T>(
    highlights: Vec<(u64, Range<usize>)>,
    scale: i32,
    size: (i32, i32),
    presenting: bool,
    paint: impl FnOnce() -> T,
) -> (T, ShownText, Option<Rect>) {
    let outer = RECORDING.with(|r| {
        r.replace(Some(Recording {
            shown: ShownText::default(),
            highlights,
            scale: scale.max(1),
            size,
            presenting: presenting.then_some(None),
        }))
    });
    let result = paint();
    let recorded = RECORDING.with(|r| r.replace(outer));
    let painted = recorded.as_ref().and_then(|r| r.presenting).flatten();
    let mut shown = recorded.map(|r| r.shown).unwrap_or_default();
    shown.finish();
    WRAPS.with(|wraps| {
        let wraps = wraps.borrow();
        if !wraps.is_empty() {
            shown.soft_wraps(|row, next| wraps.get(&(row.to_owned(), next.to_owned())).cloned());
        }
    });
    (result, shown, painted)
}

/// A canvas over `size` buffer pixels was made to paint `clip` of them: what
/// a window presenting itself painted of its interface.
pub(crate) fn painting(size: (i32, i32), clip: Rect) {
    RECORDING.with(|recording| {
        if let Some(Recording {
            presenting: Some(painted),
            size: window,
            ..
        }) = recording.borrow_mut().as_mut()
        {
            if *window == size && !clip.is_empty() {
                if clip == Rect::new(0, 0, size.0, size.1) {
                    WHOLE_INTERFACE.set(true);
                }
                *painted = Some(painted.map_or(clip, |painted| painted.union(clip)));
            }
        }
    });
}

/// Note that `rows` are `source` broken into lines to fit a width: where two
/// rows meet without a line break of the source's own between them, a copy
/// of both joins them with what the break took out.
pub(crate) fn wrapped(source: &str, rows: &[String]) {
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
        if !between.contains(['\n', '\r']) && !pair[0].is_empty() && !pair[1].is_empty() {
            breaks.push(((pair[0].clone(), pair[1].clone()), between.to_owned()));
        }
        cursor = end + gap;
    }
    WRAPS.with(|wraps| {
        let mut wraps = wraps.borrow_mut();
        if wraps.len() + breaks.len() > REMEMBERED_WRAPS {
            wraps.clear();
        }
        wraps.extend(breaks);
    });
}

/// What is drawn while this lives is the text of the control standing in
/// `area`, in buffer pixels ([`crate::canvas::Canvas::control_area`]).
pub(crate) fn control_in(area: Rect) -> Scope {
    let scope = control();
    let group = GROUP.with(Cell::get);
    RECORDING.with(|recording| {
        if let Some(recording) = recording.borrow_mut().as_mut() {
            recording
                .shown
                .control_area(Area::new(area.x, area.y, area.width, area.height), group);
        }
    });
    scope
}

/// Marks text drawn during this scope as a control's: presses belong to the control unless Alt is
/// held.
/// Hold at the top of any painter for clickable/draggable controls (buttons, tabs, selectable
/// rows).
#[must_use = "the scope ends when this is dropped"]
pub fn control() -> Scope {
    let group = GROUPS.with(|groups| {
        groups.set(groups.get() + 1);
        groups.get()
    });
    let mut scope = Scope::enter(&CONTROLS);
    scope.1 = Some(GROUP.with(|current| current.replace(group)));
    scope
}

/// What is drawn while this lives is never recorded: an editable field's
/// text, which selects its own, a field's hint, or a secret.
#[must_use = "the scope ends when this is dropped"]
pub fn unrecorded() -> Scope {
    Scope::enter(&UNRECORDED)
}

/// One of the scopes above, ended when dropped. A control scope also says
/// which control drew what is drawn in it, and gives the outer one back.
pub struct Scope(&'static std::thread::LocalKey<Cell<u32>>, Option<u64>);

impl Scope {
    fn enter(depth: &'static std::thread::LocalKey<Cell<u32>>) -> Self {
        depth.with(|d| d.set(d.get() + 1));
        Self(depth, None)
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        self.0.with(|d| d.set(d.get().saturating_sub(1)));
        if let Some(outer) = self.1 {
            GROUP.with(|current| current.set(outer));
        }
    }
}

/// Record that `area`, in buffer pixels, covers everything drawn before it.
pub(crate) fn cover(area: Rect) {
    RECORDING.with(|recording| {
        if let Some(recording) = recording.borrow_mut().as_mut() {
            recording
                .shown
                .cover(Area::new(area.x, area.y, area.width, area.height));
        }
    });
}

/// Records a line lettered without a canvas (`origin` is left edge + baseline, `clip` and returned
/// highlight rects are in logical pixels).
pub(crate) fn shown_without_canvas(
    origin: (f64, f64),
    clip: Rect,
    line: &Arc<LineLayout>,
    text: &str,
) -> Vec<Rect> {
    let Some((scale, size)) =
        RECORDING.with(|recording| recording.borrow().as_ref().map(|r| (r.scale, r.size)))
    else {
        return Vec::new();
    };
    let view = Rect::new(0, 0, size.0, size.1).intersect(Rect::new(
        clip.x * scale,
        clip.y * scale,
        clip.width * scale,
        clip.height * scale,
    ));
    // The layout is in logical pixels, as the line was lettered.
    record((origin.0, origin.1), scale, view, line, text, None)
        .into_iter()
        .map(|area| {
            let x = area.x.div_euclid(scale);
            let y = area.y.div_euclid(scale);
            Rect::new(
                x,
                y,
                (area.right() + scale - 1).div_euclid(scale) - x,
                (area.bottom() + scale - 1).div_euclid(scale) - y,
            )
        })
        .collect()
}

/// Record one line drawn with its left edge and baseline at `origin`, in
/// logical pixels of a canvas at `scale` whose view is `view`, in buffer
/// pixels. Answers where its highlight goes, in buffer pixels.
pub(crate) fn record(
    (x, baseline): (f64, f64),
    scale: i32,
    view: Rect,
    line: &Arc<LineLayout>,
    text: &str,
    whole: Option<&str>,
) -> Vec<Rect> {
    if UNRECORDED.with(Cell::get) > 0 {
        return Vec::new();
    }
    RECORDING.with(|recording| {
        let mut recording = recording.borrow_mut();
        let Some(recording) = recording.as_mut() else {
            return Vec::new();
        };
        let shown = ShownLine {
            layout: Arc::clone(line),
            text: text.into(),
            whole: whole.filter(|whole| *whole != text).map(Into::into),
            left: (x * f64::from(scale)).round() as f32,
            baseline: (baseline * f64::from(scale)).round() as f32,
            scale: scale as f32,
            clip: Area::new(view.x, view.y, view.width, view.height),
            control: CONTROLS.with(Cell::get) > 0,
            group: GROUP.with(Cell::get),
        };
        let key = shown.key();
        let areas = recording
            .highlights
            .iter()
            .filter(|(line, _)| *line == key)
            .flat_map(|(_, range)| shown.rectangles(range.clone()))
            .map(|area| Rect::new(area.x, area.y, area.width, area.height))
            .collect();
        recording.shown.record(shown);
        areas
    })
}
