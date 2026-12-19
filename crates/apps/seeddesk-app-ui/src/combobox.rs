//! Headless combobox state shared across custom-drawn apps so painting and hit-testing agree.
//! Opening highlights and scrolls to the selected item (so immediate Enter is a no-op), opens below
//! unless more room above (clamped to window), keys do not wrap, and wheel scrolling keeps the
//! highlight fixed.

/// A box in a window's logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Bounds {
    #[must_use]
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    #[must_use]
    pub const fn right(self) -> i32 {
        self.x.saturating_add(self.width)
    }

    #[must_use]
    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.height)
    }

    /// Whether a point is inside, counting the left and top edges and not the
    /// right and bottom ones, so two boxes that touch never share a point.
    #[must_use]
    pub fn holds(self, x: f64, y: f64) -> bool {
        x >= f64::from(self.x)
            && y >= f64::from(self.y)
            && x < f64::from(self.right())
            && y < f64::from(self.bottom())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListStyle {
    pub row_height: i32,
    /// The frame drawn round the rows, on every side.
    pub inset: i32,
    pub max_rows: usize,
    /// How wide the list wants to be. It is never narrower than its field.
    pub width: i32,
    /// The space kept between the field and the list.
    pub gap: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct List {
    pub frame: Bounds,
    pub first: usize,
    pub rows: usize,
    pub above: bool,
    row_height: i32,
    inset: i32,
    count: usize,
}

impl List {
    #[must_use]
    pub fn option(&self, index: usize) -> Option<Bounds> {
        if index < self.first || index >= self.first.saturating_add(self.rows) {
            return None;
        }
        let row = i32::try_from(index - self.first).ok()?;
        Some(Bounds::new(
            self.frame.x + self.inset,
            self.frame.y + self.inset + row.checked_mul(self.row_height)?,
            (self.frame.width - self.inset * 2).max(0),
            self.row_height,
        ))
    }

    pub fn shown(self) -> impl Iterator<Item = (usize, Bounds)> {
        (self.first..self.first.saturating_add(self.rows).min(self.count))
            .filter_map(move |index| self.option(index).map(|row| (index, row)))
    }

    #[must_use]
    pub fn option_at(&self, x: f64, y: f64) -> Option<usize> {
        (self.first..self.first.saturating_add(self.rows).min(self.count))
            .find(|index| self.option(*index).is_some_and(|option| option.holds(x, y)))
    }

    #[must_use]
    pub const fn scrolls(&self) -> bool {
        self.rows < self.count
    }

    #[must_use]
    pub const fn count(&self) -> usize {
        self.count
    }
}

/// Combobox key action; map window keys via seeddesk_app_commons::combobox::key so keypad keys
/// behave like the main block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    /// Enter or Space.
    Choose,
    /// Escape.
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Response {
    Unhandled,
    /// The highlight moved, or the key was taken without changing anything.
    Moved,
    Chosen(usize),
    Closed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Combobox {
    open: bool,
    highlighted: usize,
    first: usize,
}

impl Combobox {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            open: false,
            highlighted: 0,
            first: 0,
        }
    }

    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// The highlighted option. Meaningful only while the list is open.
    #[must_use]
    pub const fn highlighted(&self) -> usize {
        self.highlighted
    }

    pub fn open(&mut self, selected: usize, count: usize, visible: usize) {
        self.open = true;
        self.highlighted = selected.min(count.saturating_sub(1));
        self.first = self
            .highlighted
            .saturating_sub(visible.saturating_sub(1) / 2);
        self.clamp(count, visible);
    }

    pub fn close(&mut self) -> bool {
        std::mem::replace(&mut self.open, false)
    }

    pub fn toggle(&mut self, selected: usize, count: usize, visible: usize) {
        if self.open {
            self.open = false;
        } else {
            self.open(selected, count, visible);
        }
    }

    pub fn highlight(&mut self, index: usize, count: usize) -> bool {
        if !self.open || index >= count || index == self.highlighted {
            return false;
        }
        self.highlighted = index;
        true
    }

    pub fn key(&mut self, key: Key, count: usize, visible: usize) -> Response {
        if !self.open {
            return Response::Unhandled;
        }
        if count == 0 {
            self.open = false;
            return Response::Closed;
        }
        let page = visible.saturating_sub(1).max(1);
        let last = count - 1;
        self.highlighted = match key {
            Key::Up => self.highlighted.saturating_sub(1),
            Key::Down => (self.highlighted + 1).min(last),
            Key::PageUp => self.highlighted.saturating_sub(page),
            Key::PageDown => self.highlighted.saturating_add(page).min(last),
            Key::Home => 0,
            Key::End => last,
            Key::Choose => {
                self.open = false;
                return Response::Chosen(self.highlighted.min(last));
            }
            Key::Close => {
                self.open = false;
                return Response::Closed;
            }
        };
        let visible = visible.max(1);
        if self.highlighted < self.first {
            self.first = self.highlighted;
        } else if self.highlighted >= self.first + visible {
            self.first = self.highlighted + 1 - visible;
        }
        self.clamp(count, visible);
        Response::Moved
    }

    pub fn scroll(&mut self, rows: isize, count: usize, visible: usize) -> bool {
        if !self.open {
            return false;
        }
        let before = self.first;
        self.first = self.first.saturating_add_signed(rows);
        self.clamp(count, visible);
        self.first != before
    }

    fn clamp(&mut self, count: usize, visible: usize) {
        self.first = self.first.min(count.saturating_sub(visible.max(1)));
    }

    /// Places the list below field if all desired rows fit, otherwise on the roomier side, clamped
    /// inside within.
    /// Even when zero rows fit above or below, keeps a one-row list inside within rather than
    /// overflowing the window.
    #[must_use]
    pub fn list(&self, field: Bounds, count: usize, style: &ListStyle, within: Bounds) -> List {
        let row_height = style.row_height.max(1);
        let chrome = style.inset.max(0) * 2 + style.gap.max(0);
        let rows_in = |space: i32| usize::try_from((space - chrome) / row_height).unwrap_or(0);
        let wanted = count.min(style.max_rows.max(1)).max(1);
        let below = rows_in(within.bottom() - field.bottom());
        let above = rows_in(field.y - within.y);
        let (rows, upward) = if below >= wanted || below >= above {
            (wanted.min(below.max(1)), false)
        } else {
            (wanted.min(above), true)
        };
        let height = (i32::try_from(rows).unwrap_or(1) * row_height + style.inset.max(0) * 2)
            .min(within.height.max(0));
        let width = style.width.max(field.width).min(within.width.max(0));
        let x = field.x.min(within.right() - width).max(within.x);
        let y = if upward {
            field.y - style.gap.max(0) - height
        } else {
            field.bottom() + style.gap.max(0)
        };
        let y = y.min(within.bottom() - height).max(within.y);
        let first = self.first.min(count.saturating_sub(rows));
        List {
            frame: Bounds::new(x, y, width, height),
            first,
            rows: rows.min(count),
            above: upward,
            row_height,
            inset: style.inset.max(0),
            count,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Bounds, Combobox, Key, ListStyle, Response};

    const STYLE: ListStyle = ListStyle {
        row_height: 20,
        inset: 1,
        max_rows: 8,
        width: 240,
        gap: 2,
    };

    fn open(selected: usize, count: usize, visible: usize) -> Combobox {
        let mut combobox = Combobox::new();
        combobox.open(selected, count, visible);
        combobox
    }

    #[test]
    fn a_list_opens_below_its_field_inside_the_window_and_at_least_as_wide_as_it() {
        let window = Bounds::new(0, 0, 1000, 700);
        let field = Bounds::new(100, 100, 160, 22);
        let list = open(0, 5, 8).list(field, 5, &STYLE, window);
        assert!(!list.above);
        assert_eq!(list.rows, 5);
        assert_eq!(list.frame, Bounds::new(100, 124, 240, 102));
        assert_eq!(list.option(0), Some(Bounds::new(101, 125, 238, 20)));
        assert_eq!(list.option(4).map(Bounds::bottom), Some(225));
        assert_eq!(list.option(5), None);
        assert_eq!(list.option_at(150.0, 130.0), Some(0));
        assert_eq!(list.option_at(150.0, 124.5), None, "the frame is no option");
        assert!(!list.scrolls());

        let wide = Bounds::new(10, 100, 400, 22);
        assert_eq!(open(0, 5, 8).list(wide, 5, &STYLE, window).frame.width, 400);
        let right = Bounds::new(900, 100, 90, 22);
        let pulled = open(0, 5, 8).list(right, 5, &STYLE, window);
        assert_eq!(pulled.frame.right(), 1000);
    }

    #[test]
    fn a_list_opens_upward_only_when_there_is_more_room_above() {
        let window = Bounds::new(0, 0, 1000, 700);
        let low = Bounds::new(100, 640, 160, 22);
        let list = open(0, 5, 8).list(low, 5, &STYLE, window);
        assert!(list.above);
        assert_eq!(list.frame.bottom(), 638);
        assert_eq!(list.rows, 5);

        let short = Bounds::new(0, 0, 400, 200);
        let middle = Bounds::new(10, 60, 160, 22);
        let list = open(0, 12, 8).list(middle, 12, &STYLE, short);
        assert!(!list.above, "there is more room below");
        assert_eq!(list.rows, 5);
        assert!(list.scrolls());
        assert!(list.frame.bottom() <= short.bottom());
        let shown = list.shown().collect::<Vec<_>>();
        assert_eq!(
            shown.iter().map(|(index, _)| *index).collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4]
        );
        assert!(shown
            .iter()
            .all(|(index, row)| list.option(*index) == Some(*row)));
        let mut scrolled = open(11, 12, 5);
        assert!(!scrolled.scroll(1, 12, 5), "already at the end");
        let list = scrolled.list(middle, 12, &STYLE, short);
        assert_eq!(list.shown().map(|(index, _)| index).last(), Some(11));
        assert_eq!(list.shown().count(), list.rows);

        let tiny = Bounds::new(0, 0, 120, 30);
        let field = Bounds::new(0, 4, 120, 22);
        let list = open(0, 3, 8).list(field, 3, &STYLE, tiny);
        assert_eq!(list.rows, 1);
        assert!(list.frame.y >= tiny.y && list.frame.bottom() <= tiny.bottom());
        assert!(list.frame.right() <= tiny.right());
    }

    #[test]
    fn keys_move_the_highlight_stop_at_the_ends_and_keep_it_in_view() {
        let mut combobox = open(2, 12, 5);
        assert_eq!(combobox.highlighted(), 2);
        assert_eq!(combobox.key(Key::Up, 12, 5), Response::Moved);
        assert_eq!(combobox.key(Key::Up, 12, 5), Response::Moved);
        assert_eq!(combobox.key(Key::Up, 12, 5), Response::Moved);
        assert_eq!(combobox.highlighted(), 0, "the top is where Up stops");
        assert_eq!(combobox.key(Key::End, 12, 5), Response::Moved);
        assert_eq!(combobox.highlighted(), 11);
        assert_eq!(combobox.first, 7, "the last row is in view");
        assert_eq!(combobox.key(Key::Down, 12, 5), Response::Moved);
        assert_eq!(combobox.highlighted(), 11, "the bottom is where Down stops");
        assert_eq!(combobox.key(Key::PageUp, 12, 5), Response::Moved);
        assert_eq!(combobox.highlighted(), 7);
        assert_eq!(combobox.key(Key::Home, 12, 5), Response::Moved);
        assert_eq!((combobox.highlighted(), combobox.first), (0, 0));
        assert_eq!(combobox.key(Key::PageDown, 12, 5), Response::Moved);
        assert_eq!(combobox.highlighted(), 4);
        assert_eq!(combobox.key(Key::Choose, 12, 5), Response::Chosen(4));
        assert!(!combobox.is_open());
        assert_eq!(
            combobox.key(Key::Down, 12, 5),
            Response::Unhandled,
            "a closed list takes no keys"
        );

        let mut combobox = open(3, 4, 8);
        assert_eq!(combobox.key(Key::Close, 4, 8), Response::Closed);
        assert!(!combobox.is_open());
    }

    #[test]
    fn opening_shows_the_selected_option_and_a_wheel_scrolls_without_choosing() {
        let window = Bounds::new(0, 0, 1000, 700);
        let field = Bounds::new(0, 0, 100, 22);
        let combobox = open(10, 12, 5);
        let list = combobox.list(
            field,
            12,
            &ListStyle {
                max_rows: 5,
                ..STYLE
            },
            window,
        );
        assert!(list.option(10).is_some(), "the selected option is in view");

        let mut combobox = combobox;
        let before = combobox.highlighted();
        assert!(combobox.scroll(-100, 12, 5));
        assert_eq!(combobox.first, 0);
        assert_eq!(combobox.highlighted(), before, "a wheel chooses nothing");
        assert!(!combobox.scroll(-1, 12, 5), "and stops at the top");
        assert!(combobox.scroll(100, 12, 5));
        assert_eq!(combobox.first, 7);

        assert!(combobox.highlight(3, 12));
        assert!(
            !combobox.highlight(3, 12),
            "the same row again is no change"
        );
        assert!(!combobox.highlight(12, 12), "a row past the end is none");
        combobox.toggle(0, 12, 5);
        assert!(!combobox.is_open());
        assert!(
            !combobox.highlight(1, 12),
            "a closed list highlights nothing"
        );
        combobox.toggle(1, 12, 5);
        assert!(combobox.is_open() && combobox.highlighted() == 1);
        assert!(combobox.close());
        assert!(!combobox.close());
    }

    #[test]
    fn an_empty_list_closes_at_the_first_key() {
        let mut combobox = open(0, 0, 5);
        assert_eq!(combobox.key(Key::Down, 0, 5), Response::Closed);
        assert!(!combobox.is_open());
    }
}
