//! Drag and Ctrl+Shift+arrow reordering where the caller owns items and only applies completed
//! moves (clicks, cancels, and invalid drops never mutate). Grid items drop onto one another to
//! exchange places ([Swap]) rather than using insertion lines.
use crate::{canvas::Canvas, geom::Rect, keys::Key, theme};
use seeddesk_ui::TextFieldModifiers;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Horizontal,
    Vertical,
}

/// `to` is the final index, after removing `from`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Move {
    pub from: usize,
    pub to: usize,
}
impl Move {
    #[must_use]
    pub fn before(from: usize, before: usize, count: usize) -> Option<Self> {
        if from >= count || before > count {
            return None;
        }
        let to = before.saturating_sub(usize::from(before > from));
        (to != from).then_some(Self { from, to })
    }
    /// Apply to any ordered slice. No allocation, including non-Clone items.
    pub fn apply<T>(self, items: &mut [T]) -> bool {
        if self.from >= items.len() || self.to >= items.len() || self.from == self.to {
            return false;
        }
        if self.from < self.to {
            items[self.from..=self.to].rotate_left(1);
        } else {
            items[self.to..=self.from].rotate_right(1);
        }
        true
    }
    /// Keep an index on the same item after applying this move.
    #[must_use]
    pub fn index(self, index: usize) -> usize {
        if index == self.from {
            self.to
        } else if self.from < self.to && (self.from + 1..=self.to).contains(&index) {
            index - 1
        } else if self.to < self.from && (self.to..self.from).contains(&index) {
            index + 1
        } else {
            index
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Swap {
    pub from: usize,
    pub onto: usize,
}
impl Swap {
    #[must_use]
    pub fn new(from: usize, onto: usize, count: usize) -> Option<Self> {
        (from < count && onto < count && from != onto).then_some(Self { from, onto })
    }
    /// Apply to any ordered slice. No allocation, including non-Clone items.
    pub fn apply<T>(self, items: &mut [T]) -> bool {
        if self.from >= items.len() || self.onto >= items.len() || self.from == self.onto {
            return false;
        }
        items.swap(self.from, self.onto);
        true
    }
    /// Keep an index on the same item after applying this swap.
    #[must_use]
    pub const fn index(self, index: usize) -> usize {
        if index == self.from {
            self.onto
        } else if index == self.onto {
            self.from
        } else {
            index
        }
    }
}

/// Read the item a drop that exchanges places lands on, using the same
/// geometry the caller paints: the one whose box holds the point. Gaps between
/// items and points outside the viewport land on nothing.
#[must_use]
pub fn landing_onto(view: Rect, items: &[Rect], x: f64, y: f64) -> Option<usize> {
    if !x.is_finite() || !y.is_finite() || !view.holds(x, y) {
        return None;
    }
    items.iter().position(|item| item.holds(x, y))
}

/// Read an insertion boundary using the same geometry the caller paints.
/// Empty stretches at either end are valid; points outside the viewport are not.
#[must_use]
pub fn landing(axis: Axis, view: Rect, rows: &[Rect], x: f64, y: f64) -> Option<usize> {
    if !view.holds(x, y) || !x.is_finite() || !y.is_finite() {
        return None;
    }
    let coordinate = match axis {
        Axis::Horizontal => x,
        Axis::Vertical => y,
    };
    Some(
        rows.iter()
            .position(|r| {
                coordinate
                    < f64::from(match axis {
                        Axis::Horizontal => r.centre_x(),
                        Axis::Vertical => r.centre_y(),
                    })
            })
            .unwrap_or(rows.len()),
    )
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reorder {
    held: Option<Held>,
}
#[derive(Clone, Debug, PartialEq)]
struct Held {
    from: usize,
    count: usize,
    origin: (f64, f64),
    dragging: bool,
    before: Option<usize>,
    onto: Option<usize>,
    threshold: f64,
}
impl Held {
    /// A press becomes a drag once the pointer is far enough from where it
    /// went down, and stays one.
    fn follow(&mut self, x: f64, y: f64) {
        if x.is_finite()
            && y.is_finite()
            && (x - self.origin.0).hypot(y - self.origin.1) >= self.threshold
        {
            self.dragging = true;
        }
    }
}
impl Reorder {
    pub fn press(&mut self, from: usize, count: usize, x: f64, y: f64) -> bool {
        self.press_with_threshold(from, count, x, y, f64::from(theme::role_drag_threshold()))
    }
    pub fn press_with_threshold(
        &mut self,
        from: usize,
        count: usize,
        x: f64,
        y: f64,
        threshold: f64,
    ) -> bool {
        self.cancel();
        if from >= count || !x.is_finite() || !y.is_finite() {
            return false;
        }
        self.held = Some(Held {
            from,
            count,
            origin: (x, y),
            dragging: false,
            before: None,
            onto: None,
            threshold: threshold.max(0.),
        });
        true
    }
    pub fn motion(&mut self, axis: Axis, view: Rect, rows: &[Rect], x: f64, y: f64) -> bool {
        let Some(held) = self.held.as_mut() else {
            return false;
        };
        if held.count != rows.len() {
            return self.cancel();
        }
        let previous = (held.dragging, held.before);
        held.follow(x, y);
        held.before = held
            .dragging
            .then(|| landing(axis, view, rows, x, y))
            .flatten();
        previous != (held.dragging, held.before)
    }
    /// [`Reorder::motion`] for items dropped onto one another rather than
    /// between them: the item under the pointer, other than the one held, is
    /// where the drop lands.
    pub fn motion_onto(&mut self, view: Rect, items: &[Rect], x: f64, y: f64) -> bool {
        let Some(held) = self.held.as_mut() else {
            return false;
        };
        if held.count != items.len() {
            return self.cancel();
        }
        let previous = (held.dragging, held.onto);
        held.follow(x, y);
        let from = held.from;
        held.onto = held
            .dragging
            .then(|| landing_onto(view, items, x, y))
            .flatten()
            .filter(|onto| *onto != from);
        previous != (held.dragging, held.onto)
    }
    /// Follow a drop over only the visible items of a scrolling grid. Their
    /// indices still name the complete list; no offscreen geometry is needed.
    pub fn motion_onto_indexed(
        &mut self,
        view: Rect,
        items: &[(usize, Rect)],
        count: usize,
        x: f64,
        y: f64,
    ) -> bool {
        let Some(held) = self.held.as_mut() else {
            return false;
        };
        if held.count != count {
            return self.cancel();
        }
        let previous = (held.dragging, held.onto);
        held.follow(x, y);
        held.onto = if held.dragging && x.is_finite() && y.is_finite() && view.holds(x, y) {
            items.iter().find_map(|(index, area)| {
                (*index < count && *index != held.from && area.holds(x, y)).then_some(*index)
            })
        } else {
            None
        };
        previous != (held.dragging, held.onto)
    }
    #[must_use]
    pub fn held(&self) -> bool {
        self.held.is_some()
    }
    #[must_use]
    pub fn dragging(&self) -> bool {
        self.held.as_ref().is_some_and(|held| held.dragging)
    }
    #[must_use]
    pub fn before(&self) -> Option<usize> {
        self.held
            .as_ref()
            .filter(|h| h.dragging)
            .and_then(|h| h.before)
    }
    #[must_use]
    pub fn dragged(&self) -> Option<usize> {
        self.held.as_ref().filter(|h| h.dragging).map(|h| h.from)
    }
    #[must_use]
    pub fn onto(&self) -> Option<usize> {
        self.held
            .as_ref()
            .filter(|h| h.dragging)
            .and_then(|h| h.onto)
    }
    pub fn release(&mut self, count: usize) -> Option<Move> {
        let h = self.held.take()?;
        if !h.dragging || h.count != count {
            return None;
        }
        Move::before(h.from, h.before?, count)
    }
    pub fn release_swap(&mut self, count: usize) -> Option<Swap> {
        let h = self.held.take()?;
        if !h.dragging || h.count != count {
            return None;
        }
        Swap::new(h.from, h.onto?, count)
    }
    pub fn cancel(&mut self) -> bool {
        self.held.take().is_some()
    }
    /// The insertion line, clipped to the viewport. Uses the original rows,
    /// so a moving item does not shift the destination underneath the pointer.
    #[must_use]
    pub fn marker(&self, axis: Axis, view: Rect, rows: &[Rect]) -> Option<Rect> {
        marker(axis, view, rows, self.before()?)
    }
    pub fn paint(&self, canvas: &mut Canvas, axis: Axis, view: Rect, rows: &[Rect]) {
        if let Some(marker) = self.marker(axis, view, rows) {
            canvas.fill(marker, crate::tabs::accent());
        }
    }
}
/// The item a drop would exchange places with: `ground`, the colour it stands
/// on, edged in the colour the insertion line is drawn in.
pub fn paint_onto(canvas: &mut Canvas, item: Rect, radius: i32, ground: u32) {
    canvas.fill_outlined(
        item,
        radius,
        seeddesk_ui::appearance::metric(2),
        crate::tabs::accent(),
        ground,
    );
}
#[must_use]
pub fn marker(axis: Axis, view: Rect, rows: &[Rect], before: usize) -> Option<Rect> {
    marker_with_thickness(axis, view, rows, before, seeddesk_ui::appearance::metric(2))
}
/// Device-pixel layouts can give the line their buffer-scaled thickness.
#[must_use]
pub fn marker_with_thickness(
    axis: Axis,
    view: Rect,
    rows: &[Rect],
    before: usize,
    thickness: i32,
) -> Option<Rect> {
    if before > rows.len() {
        return None;
    }
    let row = rows.get(before).or_else(|| rows.last()).unwrap_or(&view);
    let thickness = thickness.max(1);
    let area = match axis {
        Axis::Horizontal => Rect::new(
            if !rows.is_empty() && before == rows.len() {
                row.right()
            } else {
                row.x
            } - thickness / 2,
            view.y,
            thickness,
            view.height,
        ),
        Axis::Vertical => Rect::new(
            view.x,
            if !rows.is_empty() && before == rows.len() {
                row.bottom()
            } else {
                row.y
            } - thickness / 2,
            view.width,
            thickness,
        ),
    }
    .intersect(view);
    (!area.is_empty()).then_some(area)
}
#[must_use]
pub fn key(
    key: Key,
    modifiers: TextFieldModifiers,
    selected: usize,
    count: usize,
    axis: Axis,
) -> Option<Move> {
    if !modifiers.control || !modifiers.shift || modifiers.alt || selected >= count {
        return None;
    }
    let backwards = match (axis, key) {
        (Axis::Horizontal, Key::Left) | (Axis::Vertical, Key::Up) => true,
        (Axis::Horizontal, Key::Right) | (Axis::Vertical, Key::Down) => false,
        _ => return None,
    };
    let to = if backwards {
        selected.checked_sub(1)?
    } else {
        selected.checked_add(1).filter(|i| *i < count)?
    };
    Some(Move { from: selected, to })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn insertion_and_selection_follow_the_item() {
        for from in 0..4 {
            for before in 0..=4 {
                let mut items = [0, 1, 2, 3];
                if let Some(m) = Move::before(from, before, 4) {
                    assert!(m.apply(&mut items));
                    for original in 0..4 {
                        assert_eq!(items[m.index(original)], original);
                    }
                }
            }
        }
        assert_eq!(Move::before(4, 0, 4), None);
    }
    #[test]
    fn click_slack_cancel_and_outside_drops_never_move() {
        let rows = [Rect::new(0, 0, 100, 30), Rect::new(0, 30, 100, 30)];
        let view = Rect::new(0, 0, 100, 60);
        let mut r = Reorder::default();
        r.press(0, 2, 10., 10.);
        assert_eq!(r.release(2), None);
        r.press(0, 2, 10., 10.);
        r.motion(Axis::Vertical, view, &rows, 10., 50.);
        assert_eq!(r.before(), Some(2));
        assert!(r.marker(Axis::Vertical, view, &rows).is_some());
        assert_eq!(r.release(2), Some(Move { from: 0, to: 1 }));
        r.press(0, 2, 10., 10.);
        r.motion(Axis::Vertical, view, &rows, 110., 50.);
        assert_eq!(r.release(2), None);
        r.press(0, 2, 10., 10.);
        r.motion(Axis::Vertical, view, &rows[..1], 10., 50.);
        assert!(!r.held());
        r.press(0, 2, 10., 10.);
        assert!(r.cancel());
        assert_eq!(r.release(2), None);
    }
    #[test]
    fn a_drop_onto_another_item_exchanges_the_two_and_nothing_else_does() {
        // Two by two, with a gap between the columns that is nobody's.
        let items = [
            Rect::new(0, 0, 40, 40),
            Rect::new(60, 0, 40, 40),
            Rect::new(0, 40, 40, 40),
            Rect::new(60, 40, 40, 40),
        ];
        let view = Rect::new(0, 0, 100, 80);
        let mut r = Reorder::default();

        r.press(0, 4, 10., 10.);
        assert!(
            !r.motion_onto(view, &items, 11., 11.),
            "within the click slack"
        );
        assert_eq!((r.dragged(), r.onto()), (None, None));
        assert_eq!(r.release_swap(4), None, "a click exchanges nothing");

        r.press(0, 4, 10., 10.);
        assert!(r.motion_onto(view, &items, 30., 30.));
        assert_eq!(r.dragged(), Some(0));
        assert_eq!(r.onto(), None, "the item held is not somewhere to drop it");
        assert!(r.motion_onto(view, &items, 70., 60.));
        assert_eq!(r.onto(), Some(3));
        assert_eq!(r.marker(Axis::Vertical, view, &items), None);
        assert_eq!(r.release(4), None, "not an insertion");

        r.press(0, 4, 10., 10.);
        r.motion_onto(view, &items, 70., 60.);
        assert_eq!(r.release_swap(4), Some(Swap { from: 0, onto: 3 }));
        assert!(!r.held());

        for (x, y) in [(50., 20.), (150., 20.), (f64::NAN, 20.)] {
            r.press(0, 4, 10., 10.);
            r.motion_onto(view, &items, 70., 60.);
            r.motion_onto(view, &items, x, y);
            assert_eq!(r.onto(), None, "({x}, {y}) is on no item");
            assert_eq!(r.release_swap(4), None);
        }

        r.press(0, 4, 10., 10.);
        r.motion_onto(view, &items, 70., 60.);
        assert_eq!(r.release_swap(3), None, "the list changed under the drag");
        r.press(0, 4, 10., 10.);
        r.motion_onto(view, &items[..3], 70., 20.);
        assert!(!r.held(), "an item went away: the drag is over");

        let swap = Swap::new(3, 1, 4).expect("two items");
        let mut letters = ['a', 'b', 'c', 'd'];
        assert!(swap.apply(&mut letters));
        assert_eq!(letters, ['a', 'd', 'c', 'b']);
        for original in 0..4 {
            assert_eq!(
                letters[swap.index(original)],
                ['a', 'b', 'c', 'd'][original]
            );
        }
        assert_eq!(Swap::new(2, 2, 4), None);
        assert_eq!(Swap::new(0, 4, 4), None);
        assert!(!Swap { from: 0, onto: 9 }.apply(&mut letters));
    }
    #[test]
    fn keys_and_horizontal_geometry_share_move_semantics() {
        let modifiers = TextFieldModifiers {
            control: true,
            shift: true,
            ..Default::default()
        };
        assert_eq!(key(Key::Left, modifiers, 0, 2, Axis::Horizontal), None);
        assert_eq!(
            key(Key::Right, modifiers, 0, 2, Axis::Horizontal),
            Some(Move { from: 0, to: 1 })
        );
        let rows = [Rect::new(0, 0, 40, 20), Rect::new(40, 0, 60, 20)];
        assert_eq!(
            landing(Axis::Horizontal, Rect::new(0, 0, 100, 20), &rows, 65., 10.),
            Some(1)
        );
    }
    #[test]
    fn a_scrolled_grid_drop_keeps_the_complete_lists_indices() {
        let mut drag = Reorder::default();
        let view = Rect::new(0, 0, 200, 100);
        drag.press_with_threshold(75, 100, 20.0, 20.0, 1.0);
        assert!(drag.motion_onto_indexed(
            view,
            &[
                (75, Rect::new(0, 0, 100, 100)),
                (76, Rect::new(100, 0, 100, 100))
            ],
            100,
            150.0,
            20.0
        ));
        assert_eq!(drag.release_swap(100), Some(Swap { from: 75, onto: 76 }));
        drag.press_with_threshold(75, 100, 20.0, 20.0, 1.0);
        drag.motion_onto_indexed(view, &[(76, view)], 99, 150.0, 20.0);
        assert!(!drag.held(), "changing the list cancels the old gesture");
    }
}
