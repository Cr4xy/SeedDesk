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
    /// Where the origin of what is drawn now stands in the window, in buffer
    /// pixels ([`translated`]).
    origin: (i32, i32),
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
    static VALUES: Cell<u32> = const { Cell::new(0) };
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
            origin: (0, 0),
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

/// What is drawn while this lives is drawn into a buffer of its own, whose top left corner the
/// window shows at logical `(dx, dy)` of the surface around it. Text, control and cover areas are
/// recorded where the window shows them, and highlights are answered where the buffer needs them.
/// Scopes nest: a buffer shown inside another adds its corner to the outer one's.
#[must_use = "the scope ends when this is dropped"]
pub fn translated(dx: i32, dy: i32) -> Translated {
    let outer = RECORDING.with(|recording| {
        recording.borrow_mut().as_mut().map(|recording| {
            let outer = recording.origin;
            // The window's own scale, whatever scale a canvas draws at meanwhile.
            recording.origin = (
                outer.0 + dx * recording.scale,
                outer.1 + dy * recording.scale,
            );
            outer
        })
    });
    Translated {
        outer,
        thread: std::marker::PhantomData,
    }
}

/// The scope of [`translated`], which gives the outer origin back when dropped.
pub struct Translated {
    /// Nothing while no window is recording.
    outer: Option<(i32, i32)>,
    thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl Drop for Translated {
    fn drop(&mut self) {
        let Some(outer) = self.outer else {
            return;
        };
        RECORDING.with(|recording| {
            if let Some(recording) = recording.borrow_mut().as_mut() {
                recording.origin = outer;
            }
        });
    }
}

/// `area` of the buffer being drawn, where the window shows it.
fn in_window(area: Rect, (dx, dy): (i32, i32)) -> Area {
    Area::new(area.x + dx, area.y + dy, area.width, area.height)
}

/// What is drawn while this lives is the text of the control standing in
/// `area`, in buffer pixels ([`crate::canvas::Canvas::control_area`]).
pub(crate) fn control_in(area: Rect) -> Scope {
    let scope = control();
    let group = GROUP.with(Cell::get);
    RECORDING.with(|recording| {
        if let Some(recording) = recording.borrow_mut().as_mut() {
            let area = in_window(area, recording.origin);
            recording.shown.control_area(area, group);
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

/// Marks text drawn during this scope as one value to read, such as a line of a file's properties:
/// a plain press and drag selects it like any text, and a right click that the window ignored
/// offers to copy the whole of it, over as many rows as it wraps.
#[must_use = "the scope ends when this is dropped"]
pub fn value() -> Scope {
    let group = GROUPS.with(|groups| {
        groups.set(groups.get() + 1);
        groups.get()
    });
    let outer = GROUP.with(|current| current.replace(group));
    let mut scope = Scope::enter(&VALUES);
    scope.1 = Some(outer);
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
            let area = in_window(area, recording.origin);
            recording.shown.cover(area);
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
    let Some((scale, size, origin_in_window)) = RECORDING.with(|recording| {
        recording
            .borrow()
            .as_ref()
            .map(|r| (r.scale, r.size, r.origin))
    }) else {
        return Vec::new();
    };
    let window = Rect::new(-origin_in_window.0, -origin_in_window.1, size.0, size.1);
    let view = window.intersect(Rect::new(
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
        let (dx, dy) = recording.origin;
        let shown = ShownLine {
            layout: Arc::clone(line),
            text: text.into(),
            whole: whole.filter(|whole| *whole != text).map(Into::into),
            left: (x * f64::from(scale)).round() as f32 + dx as f32,
            baseline: (baseline * f64::from(scale)).round() as f32 + dy as f32,
            scale: scale as f32,
            clip: in_window(view, recording.origin),
            control: CONTROLS.with(Cell::get) > 0,
            group: GROUP.with(Cell::get),
        };
        let key = shown.key();
        let areas = recording
            .highlights
            .iter()
            .filter(|(line, _)| *line == key)
            .flat_map(|(_, range)| shown.rectangles(range.clone()))
            .map(|area| Rect::new(area.x - dx, area.y - dy, area.width, area.height))
            .collect();
        recording.shown.record(shown);
        areas
    })
}

#[cfg(test)]
mod tests {
    use super::{recording, shown_without_canvas, translated};
    use crate::canvas::Canvas;
    use crate::geom::Rect;
    use crate::text::Text;
    use seeddesk_ui::shown_text::{Area, ShownText};

    const SCALE: i32 = 2;
    const WINDOW: (i32, i32) = (400, 300);
    const SIZE: f32 = 16.0;
    const INK: u32 = 0xff00_0000;

    /// Paint into a buffer of 100 by 60 logical pixels, at the window's scale.
    fn offscreen<T>(paint: impl FnOnce(&mut Canvas) -> T) -> (T, Vec<u8>) {
        let (width, height) = (100 * SCALE, 60 * SCALE);
        let mut bytes = vec![0; (width * height * 4) as usize];
        let result = paint(&mut Canvas::new(&mut bytes, width, height, SCALE));
        (result, bytes)
    }

    fn at(shown: &ShownText, text: &str) -> (f32, f32, Area) {
        let line = shown
            .lines()
            .iter()
            .find(|line| &*line.text == text)
            .unwrap_or_else(|| panic!("{text:?} was not recorded"));
        (line.left, line.baseline, line.clip)
    }

    #[test]
    fn nested_buffers_record_text_where_the_window_shows_it() {
        let text = Text::new().unwrap();
        let ((), shown) = recording(Vec::new(), (SCALE, WINDOW), || {
            let _ = offscreen(|canvas| {
                let page = translated(30, 20);
                text.draw(canvas, 4, 16, "page", SIZE, INK);
                {
                    let _tab = translated(0, 10);
                    let _ = offscreen(|canvas| text.draw(canvas, 4, 16, "tab", SIZE, INK));
                }
                text.draw(canvas, 4, 32, "page again", SIZE, INK);
                drop(page);
                text.draw(canvas, 4, 16, "window", SIZE, INK);
            });
        });
        assert_eq!(
            at(&shown, "page"),
            (68.0, 72.0, Area::new(60, 40, 200, 120))
        );
        assert_eq!(at(&shown, "tab"), (68.0, 92.0, Area::new(60, 60, 200, 120)));
        assert_eq!(
            at(&shown, "page again"),
            (68.0, 104.0, Area::new(60, 40, 200, 120))
        );
        assert_eq!(at(&shown, "window"), (8.0, 32.0, Area::new(0, 0, 200, 120)));
    }

    #[test]
    fn a_canvas_at_another_scale_keeps_the_buffers_place_in_the_window() {
        let text = Text::new().unwrap();
        let ((), shown) = recording(Vec::new(), (SCALE, WINDOW), || {
            let _page = translated(30, 20);
            let _ = offscreen(|canvas| {
                canvas.at_scale(1, |canvas| text.draw(canvas, 4, 16, "snapped", SIZE, INK));
            });
        });
        let (left, baseline, _) = at(&shown, "snapped");
        assert_eq!((left, baseline), (64.0, 56.0));
    }

    #[test]
    fn a_highlight_is_laid_in_the_buffer_behind_its_line() {
        let text = Text::new().unwrap();
        let paint = || {
            let _page = translated(30, 20);
            offscreen(|canvas| text.draw(canvas, 4, 16, "page", SIZE, INK)).1
        };
        let (plain, shown) = recording(Vec::new(), (SCALE, WINDOW), paint);
        let line = &shown.lines()[0];
        let [area] = line.rectangles(0..4)[..] else {
            panic!("one row has one highlight");
        };
        let (lit, _) = recording(vec![(line.key(), 0..4)], (SCALE, WINDOW), paint);
        let changed: Vec<(i32, i32)> = plain
            .chunks(4)
            .zip(lit.chunks(4))
            .enumerate()
            .filter(|(_, (before, after))| before != after)
            .map(|(index, _)| (index as i32 % 200, index as i32 / 200))
            .collect();
        let local = Rect::new(area.x - 60, area.y - 40, area.width, area.height);
        assert!(changed.contains(&(local.x, local.y)), "{local:?}");
        assert!(changed
            .iter()
            .all(|(x, y)| local.holds(f64::from(*x), f64::from(*y))));
    }

    #[test]
    fn controls_and_covers_stand_where_the_window_shows_them() {
        let text = Text::new().unwrap();
        let ((), shown) = recording(Vec::new(), (SCALE, WINDOW), || {
            let _page = translated(30, 20);
            let _ = offscreen(|canvas| {
                {
                    let _button = canvas.control_area(Rect::new(0, 0, 90, 24));
                    text.draw(canvas, 4, 16, "button", SIZE, INK);
                }
                text.draw(canvas, 4, 46, "hidden", SIZE, INK);
                canvas.cover(Rect::new(0, 30, 100, 30));
            });
        });
        // The right end of the button, which its own letters do not reach.
        assert_eq!(
            shown.control_text_at(230.0, 50.0).as_deref(),
            Some("button")
        );
        assert_eq!(shown.control_text_at(170.0, 10.0), None);
        let (left, baseline, _) = at(&shown, "hidden");
        assert!(
            !seeddesk_ui::shown_text::TextSelection::over_text(
                &shown,
                left + 4.0,
                baseline - 4.0,
                false
            ),
            "a cover of the buffer hides the buffer's text"
        );
    }

    #[test]
    fn a_value_is_selected_by_a_plain_drag_and_copied_whole_by_a_right_click() {
        use seeddesk_ui::shown_text::TextSelection;
        let text = Text::new().unwrap();
        let ((), shown) = recording(Vec::new(), (SCALE, WINDOW), || {
            let _ = offscreen(|canvas| {
                {
                    let _value = super::value();
                    text.draw(canvas, 4, 16, "Size: 5", SIZE, INK);
                    text.draw(canvas, 4, 32, "bytes", SIZE, INK);
                }
                text.draw(canvas, 4, 50, "plain", SIZE, INK);
            });
        });
        let place = |words: &str| {
            let (left, baseline, _) = at(&shown, words);
            (left + 4.0, baseline - 4.0)
        };
        let (x, y) = place("bytes");
        assert!(TextSelection::over_text(&shown, x, y, false));
        let copied = shown.control_text_at(x, y).unwrap();
        assert!(copied.starts_with("Size: 5") && copied.ends_with("bytes"));
        let (x, y) = place("plain");
        assert_eq!(shown.control_text_at(x, y), None);
    }

    #[test]
    fn text_lettered_without_a_canvas_moves_with_its_buffer() {
        let text = Text::new().unwrap();
        // The same shaped line a canvas draws.
        let ((), drawn) = recording(Vec::new(), (SCALE, WINDOW), || {
            let _ = offscreen(|canvas| text.draw(canvas, 4, 16, "row", SIZE, INK));
        });
        let layout = drawn.lines()[0].layout.clone();
        let paint = || {
            let _page = translated(30, 20);
            shown_without_canvas((4.0, 16.0), Rect::new(0, 0, 100, 60), &layout, "row")
        };
        let (none, shown) = recording(Vec::new(), (SCALE, WINDOW), paint);
        assert!(none.is_empty());
        assert_eq!(at(&shown, "row"), (68.0, 72.0, Area::new(60, 40, 200, 120)));
        let key = shown.lines()[0].key();
        let (lit, _) = recording(vec![(key, 0..3)], (SCALE, WINDOW), paint);
        assert_eq!(lit.len(), 1);
        assert!(lit[0].x >= 3 && lit[0].x <= 5, "{lit:?}");
        assert!(lit[0].y < 16 && lit[0].bottom() >= 16, "{lit:?}");
    }

    #[test]
    fn another_windows_recording_starts_at_its_own_corner() {
        let text = Text::new().unwrap();
        let draw = |words: &str| {
            let _ = offscreen(|canvas| text.draw(canvas, 4, 16, words, SIZE, INK));
        };
        let (inner, outer) = recording(Vec::new(), (SCALE, WINDOW), || {
            let _page = translated(30, 20);
            let ((), inner) = recording(Vec::new(), (SCALE, WINDOW), || draw("inner"));
            draw("outer");
            inner
        });
        assert_eq!(at(&inner, "inner").0, 8.0);
        assert_eq!(at(&outer, "outer").0, 68.0);
    }
}
