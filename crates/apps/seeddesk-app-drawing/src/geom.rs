//! One axis-aligned box in surface-local pixels, and the arithmetic every
//! part of the window is laid out with.

/// Whole surface-local i32 pixels so layout, painting, hit-testing, and Point-at inspection agree
/// to the exact pixel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub const EMPTY: Self = Self::new(0, 0, 0, 0);

    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// The box between two corners, in either order. This is what a drag
    /// produces: somebody pulling up and to the left still means a rectangle.
    pub fn between(first: (i32, i32), second: (i32, i32)) -> Self {
        let (left, right) = (first.0.min(second.0), first.0.max(second.0));
        let (top, bottom) = (first.1.min(second.1), first.1.max(second.1));
        Self::new(left, top, right - left, bottom - top)
    }

    /// Inclusive pixel-grid bounding box covering both endpoints (+1 on max edges, unlike
    /// between()).
    pub fn covering(first: (i32, i32), second: (i32, i32)) -> Self {
        Self::between(
            (first.0.min(second.0), first.1.min(second.1)),
            (first.0.max(second.0) + 1, first.1.max(second.1) + 1),
        )
    }

    pub const fn right(self) -> i32 {
        self.x + self.width
    }

    pub const fn bottom(self) -> i32 {
        self.y + self.height
    }

    pub const fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    pub const fn centre_x(self) -> i32 {
        self.x + self.width / 2
    }

    pub const fn centre_y(self) -> i32 {
        self.y + self.height / 2
    }

    /// Whether a pointer position stands on this box. The right and bottom
    /// edges belong to whatever comes after them, exactly as a pixel index
    /// does.
    pub fn holds(self, x: f64, y: f64) -> bool {
        !self.is_empty()
            && x >= f64::from(self.x)
            && x < f64::from(self.right())
            && y >= f64::from(self.y)
            && y < f64::from(self.bottom())
    }

    pub const fn holds_pixel(self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    pub const fn offset(self, dx: i32, dy: i32) -> Self {
        Self::new(self.x + dx, self.y + dy, self.width, self.height)
    }

    pub const fn inset(self, amount: i32) -> Self {
        Self::new(
            self.x + amount,
            self.y + amount,
            max(self.width - amount * 2, 0),
            max(self.height - amount * 2, 0),
        )
    }

    pub const fn inset_xy(self, horizontal: i32, vertical: i32) -> Self {
        Self::new(
            self.x + horizontal,
            self.y + vertical,
            max(self.width - horizontal * 2, 0),
            max(self.height - vertical * 2, 0),
        )
    }

    /// Take `amount` off the top, and answer the strip taken and the rest.
    pub const fn split_top(self, amount: i32) -> (Self, Self) {
        let taken = min(max(amount, 0), self.height);
        (
            Self::new(self.x, self.y, self.width, taken),
            Self::new(
                self.x,
                self.y + taken,
                self.width,
                max(self.height - taken, 0),
            ),
        )
    }

    /// Take `amount` off the bottom, and answer the rest and the strip taken.
    pub const fn split_bottom(self, amount: i32) -> (Self, Self) {
        let taken = min(max(amount, 0), self.height);
        (
            Self::new(self.x, self.y, self.width, max(self.height - taken, 0)),
            Self::new(self.x, self.bottom() - taken, self.width, taken),
        )
    }

    /// Take `amount` off the left, and answer the strip taken and the rest.
    pub const fn split_left(self, amount: i32) -> (Self, Self) {
        let taken = min(max(amount, 0), self.width);
        (
            Self::new(self.x, self.y, taken, self.height),
            Self::new(
                self.x + taken,
                self.y,
                max(self.width - taken, 0),
                self.height,
            ),
        )
    }

    /// Take `amount` off the right, and answer the rest and the strip taken.
    pub const fn split_right(self, amount: i32) -> (Self, Self) {
        let taken = min(max(amount, 0), self.width);
        (
            Self::new(self.x, self.y, max(self.width - taken, 0), self.height),
            Self::new(self.right() - taken, self.y, taken, self.height),
        )
    }

    /// Mirrors horizontally inside outer for RTL layout so LTR-computed boxes keep painting,
    /// hit-testing, and inspection aligned.
    #[must_use]
    pub const fn mirrored_in(self, outer: Self) -> Self {
        Self::new(
            outer.x + outer.right() - self.right(),
            self.y,
            self.width,
            self.height,
        )
    }

    #[must_use]
    pub fn directed_in(self, outer: Self) -> Self {
        if seeddesk_locale::presentation::layout_direction().is_right_to_left() {
            self.mirrored_in(outer)
        } else {
            self
        }
    }

    /// Take `amount` off the side a line starts on in the current layout
    /// direction, and answer the strip taken and the rest.
    #[must_use]
    pub fn split_start(self, amount: i32) -> (Self, Self) {
        if seeddesk_locale::presentation::layout_direction().is_right_to_left() {
            let (rest, taken) = self.split_right(amount);
            (taken, rest)
        } else {
            self.split_left(amount)
        }
    }

    /// Take `amount` off the side a line ends on in the current layout
    /// direction, and answer the rest and the strip taken.
    #[must_use]
    pub fn split_end(self, amount: i32) -> (Self, Self) {
        if seeddesk_locale::presentation::layout_direction().is_right_to_left() {
            let (taken, rest) = self.split_left(amount);
            (rest, taken)
        } else {
            self.split_right(amount)
        }
    }

    pub const fn intersect(self, other: Self) -> Self {
        let x = max(self.x, other.x);
        let y = max(self.y, other.y);
        let right = min(self.right(), other.right());
        let bottom = min(self.bottom(), other.bottom());
        Self::new(x, y, max(right - x, 0), max(bottom - y, 0))
    }

    /// The smallest box holding both of these. An empty box holds nothing, so
    /// it contributes nothing rather than dragging a corner to the origin.
    pub const fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x = min(self.x, other.x);
        let y = min(self.y, other.y);
        Self::new(
            x,
            y,
            max(self.right(), other.right()) - x,
            max(self.bottom(), other.bottom()) - y,
        )
    }

    pub fn overlap(self, other: Self) -> Option<Self> {
        let shared = self.intersect(other);
        (!shared.is_empty()).then_some(shared)
    }

    pub fn middle(self) -> (f64, f64) {
        (
            f64::from(self.x) + f64::from(self.width) / 2.0,
            f64::from(self.y) + f64::from(self.height) / 2.0,
        )
    }

    /// The largest box of the given width-to-height proportion that fits
    /// inside this one, centred — which is what letterboxing a picture into a
    /// panel means. A proportion that is no proportion fits nothing.
    pub fn fitted(self, ratio: f64) -> Self {
        if self.is_empty() || !ratio.is_finite() || ratio <= 0.0 {
            return Self::new(self.x, self.y, 0, 0);
        }
        let (width, height) = if f64::from(self.width) / f64::from(self.height) > ratio {
            ((f64::from(self.height) * ratio).round() as i32, self.height)
        } else {
            (self.width, (f64::from(self.width) / ratio).round() as i32)
        };
        let width = width.clamp(1, self.width);
        let height = height.clamp(1, self.height);
        Self::new(
            self.x + (self.width - width) / 2,
            self.y + (self.height - height) / 2,
            width,
            height,
        )
    }

    pub const fn centred_in(outer: Self, width: i32, height: i32) -> Self {
        Self::new(
            outer.x + (outer.width - width) / 2,
            outer.y + (outer.height - height) / 2,
            width,
            height,
        )
    }
}

/// Converts losslessly to/from seeddesk_app_ui::combobox::Bounds (separate type due to crate
/// layering) for painter/hit-test alignment.
impl From<Rect> for seeddesk_app_ui::combobox::Bounds {
    fn from(rect: Rect) -> Self {
        Self::new(rect.x, rect.y, rect.width, rect.height)
    }
}

impl From<seeddesk_app_ui::combobox::Bounds> for Rect {
    fn from(bounds: seeddesk_app_ui::combobox::Bounds) -> Self {
        Self::new(bounds.x, bounds.y, bounds.width, bounds.height)
    }
}

/// `i32::max` is not a `const fn`, and every layout constant here wants to be
/// evaluated where it is written.
const fn max(left: i32, right: i32) -> i32 {
    if left > right {
        left
    } else {
        right
    }
}

const fn min(left: i32, right: i32) -> i32 {
    if left < right {
        left
    } else {
        right
    }
}

/// Signed distance to a rounded box (negative inside; half is half-extents), shared with icon_set
/// so app shapes and icons antialias identically.
pub use seeddesk_ui::appearance::icon_set::sketch::distance_to_rounded_box;

pub fn whole_pixel(value: f64) -> i32 {
    let floored = value
        .floor()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX));
    floored as i32
}

/// Pixel coverage (0..1) from signed edge distance (negative inside, 1 px transition), matching
/// shared canvas and icon antialiasing.
pub use seeddesk_ui::appearance::icon_set::sketch::edge_coverage;

/// Distance to a line segment (clamped to endpoints; point-safe), shared between canvas line
/// rasterization and pointer hit-testing.
pub use seeddesk_ui::appearance::icon_set::sketch::distance_to_segment;

pub fn distance_to_segment_f32(point: [f32; 2], from: [f32; 2], to: [f32; 2]) -> f32 {
    let wide = |at: [f32; 2]| (f64::from(at[0]), f64::from(at[1]));
    distance_to_segment(wide(point), wide(from), wide(to)) as f32
}

/// Returns (distance, t) to segment (t=0 at from, 1 at to; 0.0 if degenerate point segment).
pub use seeddesk_ui::appearance::icon_set::sketch::nearest_on_segment;

#[cfg(test)]
mod tests {
    use super::{
        distance_to_segment, distance_to_segment_f32, edge_coverage, nearest_on_segment,
        whole_pixel, Rect,
    };

    #[test]
    fn a_box_mirrors_across_its_container_and_logical_sides_follow_the_layout_direction() {
        use seeddesk_locale::{presentation::with_layout_direction, LayoutDirection::RightToLeft};
        let outer = Rect::new(10, 0, 100, 20);
        let first = Rect::new(10, 2, 30, 16);
        assert_eq!(first.mirrored_in(outer), Rect::new(80, 2, 30, 16));
        assert_eq!(first.mirrored_in(outer).mirrored_in(outer), first);
        assert_eq!(first.directed_in(outer), first);
        assert_eq!(outer.split_start(30), outer.split_left(30));
        assert_eq!(outer.split_end(30), outer.split_right(30));
        with_layout_direction(RightToLeft, || {
            assert_eq!(first.directed_in(outer), Rect::new(80, 2, 30, 16));
            assert_eq!(
                outer.split_start(30),
                (Rect::new(80, 0, 30, 20), Rect::new(10, 0, 70, 20))
            );
            assert_eq!(
                outer.split_end(30),
                (Rect::new(40, 0, 70, 20), Rect::new(10, 0, 30, 20))
            );
        });
    }

    #[test]
    fn a_pixel_is_covered_by_how_far_inside_the_edge_its_centre_is() {
        assert!((edge_coverage(0.0) - 0.5).abs() < 1.0e-12);
        assert!((edge_coverage(-0.25) - 0.75).abs() < 1.0e-12);
        assert!((edge_coverage(0.25) - 0.25).abs() < 1.0e-12);
        assert_eq!(edge_coverage(-0.5), 1.0);
        assert_eq!(edge_coverage(-40.0), 1.0, "deep inside is all of it");
        assert_eq!(edge_coverage(0.5), 0.0);
        assert_eq!(edge_coverage(40.0), 0.0, "far outside is none of it");
    }

    #[test]
    fn the_nearest_point_of_a_segment_says_how_far_along_it_is() {
        let (from, to) = ((0.0, 0.0), (10.0, 0.0));
        let (distance, along) = nearest_on_segment((2.5, 4.0), from, to);
        assert!((distance - 4.0).abs() < 1.0e-9);
        assert!((along - 0.25).abs() < 1.0e-9);
        assert_eq!(nearest_on_segment((-5.0, 0.0), from, to).1, 0.0);
        assert_eq!(nearest_on_segment((15.0, 0.0), from, to).1, 1.0);
        let (distance, along) = nearest_on_segment((3.0, 4.0), from, from);
        assert!((distance - 5.0).abs() < 1.0e-9);
        assert_eq!(along, 0.0);
    }

    #[test]
    fn a_single_precision_segment_is_measured_the_same_way() {
        let (from, to) = ([0.0_f32, 0.0], [10.0_f32, 0.0]);
        let close = |left: f32, right: f32| (left - right).abs() < 1.0e-4;
        assert!(close(distance_to_segment_f32([5.0, 3.0], from, to), 3.0));
        assert!(close(distance_to_segment_f32([-4.0, 0.0], from, to), 4.0));
        assert!(close(distance_to_segment_f32([14.0, 0.0], from, to), 4.0));
        assert!(close(
            distance_to_segment_f32([2.0, 2.0], from, from),
            8.0_f32.sqrt()
        ));
    }

    #[test]
    fn a_point_on_a_segment_is_no_distance_from_it() {
        let from = (0.0, 0.0);
        let to = (10.0, 0.0);
        assert!(distance_to_segment((5.0, 0.0), from, to) < 1.0e-9);
        assert!((distance_to_segment((5.0, 3.0), from, to) - 3.0).abs() < 1.0e-9);
        assert!((distance_to_segment((14.0, 0.0), from, to) - 4.0).abs() < 1.0e-9);
        assert!((distance_to_segment((-3.0, 4.0), from, to) - 5.0).abs() < 1.0e-9);
        assert!((distance_to_segment((1.0, 1.0), from, from) - 2.0_f64.sqrt()).abs() < 1.0e-9);
    }

    #[test]
    fn a_box_holds_its_own_pixels_and_not_the_edges_after_it() {
        let rect = Rect::new(10, 20, 30, 40);
        assert_eq!((rect.right(), rect.bottom()), (40, 60));
        assert!(rect.holds(10.0, 20.0));
        assert!(rect.holds(39.9, 59.9));
        assert!(!rect.holds(40.0, 30.0));
        assert!(!rect.holds(20.0, 60.0));
        assert!(!rect.holds(9.9, 30.0));
        assert!(!Rect::EMPTY.holds(0.0, 0.0), "nothing stands on nothing");
    }

    #[test]
    fn a_box_crosses_to_the_shared_combobox_and_back_unchanged() {
        use seeddesk_app_ui::combobox::Bounds;
        let rect = Rect::new(-3, 7, 120, 22);
        let bounds = Bounds::from(rect);
        assert_eq!(bounds, Bounds::new(-3, 7, 120, 22));
        assert_eq!(Rect::from(bounds), rect);
        for (x, y) in [(-3.0, 7.0), (116.9, 28.9), (117.0, 10.0), (0.0, 29.0)] {
            assert_eq!(rect.holds(x, y), bounds.holds(x, y), "({x}, {y})");
        }
    }

    #[test]
    fn splitting_a_box_keeps_every_pixel_exactly_once() {
        let rect = Rect::new(0, 0, 100, 50);
        let (top, rest) = rect.split_top(12);
        assert_eq!(top, Rect::new(0, 0, 100, 12));
        assert_eq!(rest, Rect::new(0, 12, 100, 38));

        let (body, bottom) = rect.split_bottom(20);
        assert_eq!(body, Rect::new(0, 0, 100, 30));
        assert_eq!(bottom, Rect::new(0, 30, 100, 20));

        let (left, right) = rect.split_left(40);
        assert_eq!(left.width + right.width, rect.width);
        assert_eq!(right.x, left.right());

        let (start, end) = rect.split_right(40);
        assert_eq!(start.width + end.width, rect.width);
        assert_eq!(end.x, start.right());
    }

    #[test]
    fn a_rounded_box_is_negative_inside_and_its_corners_are_outside() {
        use super::distance_to_rounded_box;
        let centre = (10.0, 20.0);
        let half = (4.0, 2.0);
        assert!((distance_to_rounded_box(centre, centre, half, 1.0) + 2.0).abs() < 1.0e-9);
        assert!((distance_to_rounded_box((17.0, 20.0), centre, half, 1.0) - 3.0).abs() < 1.0e-9);
        assert!((distance_to_rounded_box((10.0, 17.0), centre, half, 1.0) - 1.0).abs() < 1.0e-9);
        assert!(distance_to_rounded_box((13.9, 21.9), centre, half, 1.0) > 0.0);
        assert!(distance_to_rounded_box((13.9, 21.9), centre, half, 0.0) < 0.0);
    }

    #[test]
    fn a_split_larger_than_the_box_takes_all_of_it_and_no_more() {
        let rect = Rect::new(5, 5, 20, 10);
        let (taken, rest) = rect.split_top(999);
        assert_eq!(taken.height, 10);
        assert!(rest.is_empty());
        let (taken, rest) = rect.split_left(-4);
        assert_eq!(taken.width, 0, "a negative split takes nothing");
        assert_eq!(rest.width, 20);
    }

    #[test]
    fn insetting_stops_at_nothing_rather_than_turning_inside_out() {
        let rect = Rect::new(0, 0, 10, 6);
        assert_eq!(rect.inset(2), Rect::new(2, 2, 6, 2));
        assert!(rect.inset(40).is_empty());
        assert_eq!(rect.inset_xy(1, 2), Rect::new(1, 2, 8, 2));
    }

    #[test]
    fn a_union_grows_to_hold_both_boxes_and_ignores_an_empty_one() {
        let one = Rect::new(10, 10, 10, 10);
        let two = Rect::new(30, 5, 10, 30);
        assert_eq!(one.union(two), Rect::new(10, 5, 30, 30));
        assert_eq!(two.union(one), Rect::new(10, 5, 30, 30));
        assert_eq!(one.union(one), one);
        assert_eq!(
            one.union(Rect::EMPTY),
            one,
            "nothing changing changes nothing"
        );
        assert_eq!(Rect::EMPTY.union(one), one);
        assert_eq!(Rect::EMPTY.union(Rect::EMPTY), Rect::EMPTY);
    }

    #[test]
    fn intersection_and_centring_stay_inside_what_they_were_given() {
        let outer = Rect::new(0, 0, 100, 100);
        assert_eq!(
            outer.intersect(Rect::new(50, 50, 100, 100)),
            Rect::new(50, 50, 50, 50)
        );
        assert!(outer.intersect(Rect::new(200, 0, 10, 10)).is_empty());
        let centred = Rect::centred_in(outer, 40, 20);
        assert_eq!(centred, Rect::new(30, 40, 40, 20));
        assert_eq!(centred.centre_y(), outer.centre_y());
    }

    #[test]
    fn a_pointer_position_lands_on_the_pixel_it_is_over() {
        assert_eq!(whole_pixel(0.0), 0);
        assert_eq!(whole_pixel(3.99), 3);
        assert_eq!(whole_pixel(-0.5), -1);
        assert_eq!(whole_pixel(f64::INFINITY), i32::MAX);
        assert_eq!(whole_pixel(f64::NEG_INFINITY), i32::MIN);
    }

    #[test]
    fn two_boxes_overlap_in_what_they_share_and_not_at_all_when_they_only_touch() {
        let first = Rect::new(10, 20, 30, 40);
        assert_eq!(
            first.overlap(Rect::new(25, 5, 30, 40)),
            Some(Rect::new(25, 20, 15, 25))
        );
        assert_eq!(first.overlap(Rect::new(40, 20, 4, 4)), None, "touching");
        assert_eq!(first.overlap(Rect::new(-20, -20, 4, 4)), None, "apart");
    }

    #[test]
    fn the_middle_of_a_box_is_a_real_position() {
        assert_eq!(Rect::new(10, 20, 5, 4).middle(), (12.5, 22.0));
    }

    #[test]
    fn a_drag_makes_the_same_box_whichever_way_it_was_pulled() {
        let forward = Rect::between((2, 3), (10, 7));
        assert_eq!(forward, Rect::new(2, 3, 8, 4));
        assert_eq!(Rect::between((10, 7), (2, 3)), forward);
        assert_eq!(Rect::between((10, 3), (2, 7)), forward);
        assert_eq!(Rect::covering((9, 6), (2, 3)), Rect::new(2, 3, 8, 4));
        assert_eq!(Rect::covering((4, 4), (4, 4)), Rect::new(4, 4, 1, 1));
    }

    #[test]
    fn a_box_holds_its_own_pixels_and_moves_whole() {
        let rect = Rect::new(2, 3, 4, 5);
        assert!(rect.holds_pixel(2, 3) && rect.holds_pixel(5, 7));
        assert!(!rect.holds_pixel(6, 3) && !rect.holds_pixel(2, 8));
        assert_eq!(rect.offset(-2, 10), Rect::new(0, 13, 4, 5));
    }

    #[test]
    fn a_picture_is_letterboxed_into_the_largest_box_of_its_shape() {
        let panel = Rect::new(0, 0, 200, 100);
        assert_eq!(panel.fitted(1.0), Rect::new(50, 0, 100, 100), "pillarboxed");
        assert_eq!(panel.fitted(4.0), Rect::new(0, 25, 200, 50), "letterboxed");
        assert_eq!(panel.fitted(2.0), panel, "the same shape fills it");
        assert!(panel.fitted(f64::NAN).is_empty() && panel.fitted(0.0).is_empty());
        assert_eq!(panel.centre_x(), 100);
    }
}
