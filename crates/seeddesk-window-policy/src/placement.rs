//! Window placement and cross-display arrangement decisions over borrowed output geometry.
use crate::virtual_desktops::VIRTUAL_DESKTOP_COUNT;
use seeddesk_core::model::{Point, Rect};
use serde::{Deserialize, Serialize};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputArea {
    pub screen: Rect,
    pub work: Rect,
}
fn window_work_area(outputs: &[OutputArea], rectangle: Rect) -> Option<Rect> {
    let middle = rectangle_middle(rectangle);
    outputs
        .iter()
        .copied()
        .find(|output| output.screen.contains(middle))
        .or_else(|| {
            outputs
                .iter()
                .copied()
                .filter(|output| covered_area(rectangle, output.screen) > 0)
                .max_by_key(|output| covered_area(rectangle, output.screen))
        })
        .or_else(|| outputs.first().copied())
        .map(|output| output.work)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArrowDirection {
    Left,
    Right,
    Up,
    Down,
}

/// One axis band of a work area (`Whole`, before divider, or after divider). Halving an odd length
/// gives the second band the extra unit so two bands tile with no seam.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotBand {
    Whole,
    First,
    Second,
}

impl SlotBand {
    pub fn span(self, start: i32, length: i32, first: i32) -> (i32, i32) {
        match self {
            Self::Whole => (start, length),
            Self::First => (start, first),
            Self::Second => (start + first, length - first),
        }
    }
}

/// Shared split divider offsets per `(desktop, area)` for snapped halves/quarters; keying by
/// work-area `Rect` keeps dividers bound to their display if outputs move, resize, or disconnect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotDividers {
    pub desktop: u8,
    pub area: Rect,
    /// How wide the first column is, when it is not half the area.
    pub column: Option<i32>,
    /// How tall the first row is, when it is not half the area.
    pub row: Option<i32>,
}

/// The most divider records a desktop state may carry: one per work area on
/// each desktop, for more displays than anybody connects.
pub const MAX_SLOT_DIVIDERS: usize = VIRTUAL_DESKTOP_COUNT * 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DividedArea {
    pub area: Rect,
    pub column: i32,
    pub row: i32,
}

impl DividedArea {
    pub const fn even(area: Rect) -> Self {
        Self {
            area,
            column: area.width / 2,
            row: area.height / 2,
        }
    }

    /// The rectangle a slot fills of this area, if the area has room for
    /// every band it names: an area one pixel wide has no left half.
    pub fn slot(self, slot: WindowSlot) -> Option<Rect> {
        let (x, width) = slot.column.span(self.area.x, self.area.width, self.column);
        let (y, height) = slot.row.span(self.area.y, self.area.height, self.row);
        (width > 0 && height > 0).then_some(Rect {
            x,
            y,
            width,
            height,
        })
    }
}

/// The part of one work area an arranged window fills: a band across and a
/// band down. Both whole is a maximized window; a half column down the whole
/// height is a half; two real bands are a quarter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowSlot {
    pub column: SlotBand,
    pub row: SlotBand,
}

impl WindowSlot {
    pub const MAXIMIZED: Self = Self {
        column: SlotBand::Whole,
        row: SlotBand::Whole,
    };

    pub const fn half(column: SlotBand) -> Self {
        Self {
            column,
            row: SlotBand::Whole,
        }
    }

    pub fn rectangle(self, area: Rect) -> Option<Rect> {
        DividedArea::even(area).slot(self)
    }
}

/// MAXIMIZED must come first so an area too small to halve matches maximized rather than a half.
pub const WINDOW_SLOTS: [WindowSlot; 7] = [
    WindowSlot::MAXIMIZED,
    WindowSlot::half(SlotBand::First),
    WindowSlot::half(SlotBand::Second),
    WindowSlot {
        column: SlotBand::First,
        row: SlotBand::First,
    },
    WindowSlot {
        column: SlotBand::First,
        row: SlotBand::Second,
    },
    WindowSlot {
        column: SlotBand::Second,
        row: SlotBand::First,
    },
    WindowSlot {
        column: SlotBand::Second,
        row: SlotBand::Second,
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrangement {
    Fill(Rect, WindowSlot),
    Fullscreen,
    /// Give that screen back, standing as the window stood before it took one.
    Unfullscreen,
    TakeScreen(OutputArea),
    Carry(Rect),
    /// Stop being arranged, back at the rectangle the window stood free at.
    Release,
    Minimize,
    Stay,
}

/// What is left of `rectangle` once `cut` is taken out of it, as up to four
/// rectangles: the bands above and below the cut, and what the cut leaves
/// beside it on the rows they share.
pub fn subtract_rectangle(rectangle: Rect, cut: Rect) -> Vec<Rect> {
    let left = rectangle.x.max(cut.x);
    let right = rectangle.right().min(cut.right());
    let top = rectangle.y.max(cut.y);
    let bottom = rectangle.bottom().min(cut.bottom());
    if left >= right || top >= bottom {
        return vec![rectangle];
    }
    let band = |y: i32, height: i32| Rect {
        y,
        height,
        ..rectangle
    };
    let beside = |x: i32, width: i32| Rect {
        x,
        y: top,
        width,
        height: bottom - top,
    };
    [
        band(rectangle.y, top - rectangle.y),
        band(bottom, rectangle.bottom() - bottom),
        beside(rectangle.x, left - rectangle.x),
        beside(right, rectangle.right() - right),
    ]
    .into_iter()
    .filter(|part| part.width > 0 && part.height > 0)
    .collect()
}
pub fn rectangle_intersection(left: Rect, right: Rect) -> Option<Rect> {
    let x = left.x.max(right.x);
    let y = left.y.max(right.y);
    let far_x = left.right().min(right.right());
    let far_y = left.bottom().min(right.bottom());
    (x < far_x && y < far_y).then_some(Rect {
        x,
        y,
        width: far_x - x,
        height: far_y - y,
    })
}
pub fn covered_area(rectangle: Rect, other: Rect) -> i128 {
    i128::from(span_overlap(
        rectangle.x,
        rectangle.width,
        other.x,
        other.width,
    )) * i128::from(span_overlap(
        rectangle.y,
        rectangle.height,
        other.y,
        other.height,
    ))
}
pub fn carried_rectangle(rectangle: Rect, from: Rect, to: Rect) -> Rect {
    let width = rectangle.width.min(to.width);
    let height = rectangle.height.min(to.height);
    let x = to.x.saturating_add(rectangle.x.saturating_sub(from.x));
    let y = to.y.saturating_add(rectangle.y.saturating_sub(from.y));
    Rect {
        x: x.clamp(to.x, to.right() - width),
        y: y.clamp(to.y, to.bottom() - height),
        width,
        height,
    }
}
/// Infers arrangement directly from the window's rectangle rather than storing slot state, so
/// visual appearance and arrangement never diverge and stale state cannot outlive an output; only
/// [`SlotDividers`] is persisted.
pub fn window_arrangement(areas: &[DividedArea], rectangle: Rect) -> Option<(Rect, WindowSlot)> {
    areas.iter().copied().find_map(|area| {
        WINDOW_SLOTS
            .iter()
            .copied()
            .find(|slot| area.slot(*slot) == Some(rectangle))
            .map(|slot| (area.area, slot))
    })
}
/// How far one span reaches into another, in logical pixels, and never below
/// zero. Both spans are read as `i64` so that a window reaching far past the
/// desktop is measured rather than wrapped.
pub fn span_overlap(start: i32, length: i32, other: i32, other_length: i32) -> i64 {
    let low = i64::from(start).max(i64::from(other));
    let high =
        (i64::from(start) + i64::from(length)).min(i64::from(other) + i64::from(other_length));
    (high - low).max(0)
}
pub fn rectangle_middle(rectangle: Rect) -> Point {
    Point {
        x: f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0,
        y: f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0,
    }
}
pub fn stepped_arrangement(
    outputs: &[OutputArea],
    rectangle: Rect,
    arrangement: Option<(Rect, WindowSlot)>,
    direction: ArrowDirection,
) -> Arrangement {
    let Some((area, slot)) = arrangement else {
        // A window standing free takes a half of its screen, fills it, or goes
        // away; there is no smaller step down from standing free.
        return match direction {
            ArrowDirection::Left => {
                own_area_slot(outputs, rectangle, WindowSlot::half(SlotBand::First))
            }
            ArrowDirection::Right => {
                own_area_slot(outputs, rectangle, WindowSlot::half(SlotBand::Second))
            }
            ArrowDirection::Up => own_area_slot(outputs, rectangle, WindowSlot::MAXIMIZED),
            ArrowDirection::Down => Arrangement::Minimize,
        };
    };
    match direction {
        ArrowDirection::Left | ArrowDirection::Right => {
            let (toward, away) = match direction {
                ArrowDirection::Left => (SlotBand::First, SlotBand::Second),
                _ => (SlotBand::Second, SlotBand::First),
            };
            if slot.column == toward {
                // Already against the edge the key points at: the next screen
                // along takes the window, entering by its opposite edge.
                adjacent_work_area(outputs, area, direction).map_or(Arrangement::Stay, |next| {
                    Arrangement::Fill(
                        next,
                        WindowSlot {
                            column: away,
                            row: slot.row,
                        },
                    )
                })
            } else {
                Arrangement::Fill(
                    area,
                    WindowSlot {
                        column: toward,
                        row: slot.row,
                    },
                )
            }
        }
        ArrowDirection::Up => match slot.row {
            SlotBand::Second => Arrangement::Fill(
                area,
                WindowSlot {
                    row: SlotBand::Whole,
                    ..slot
                },
            ),
            // A maximized window has one step left above it: the work area it
            // fills gives way to the whole screen, bar included.
            SlotBand::Whole if slot.column == SlotBand::Whole => Arrangement::Fullscreen,
            SlotBand::Whole => Arrangement::Fill(
                area,
                WindowSlot {
                    row: SlotBand::First,
                    ..slot
                },
            ),
            SlotBand::First => Arrangement::Fill(area, WindowSlot::MAXIMIZED),
        },
        ArrowDirection::Down => match slot.row {
            SlotBand::First => Arrangement::Fill(
                area,
                WindowSlot {
                    row: SlotBand::Whole,
                    ..slot
                },
            ),
            SlotBand::Whole if slot.column == SlotBand::Whole => Arrangement::Release,
            SlotBand::Whole => Arrangement::Fill(
                area,
                WindowSlot {
                    row: SlotBand::Second,
                    ..slot
                },
            ),
            SlotBand::Second => Arrangement::Release,
        },
    }
}
/// Arrow-key policy for a fullscreen window: left/right moves fullscreen to the adjacent screen if
/// one exists, down exits fullscreen, and `carry` never leaves fullscreen.
pub fn fullscreen_arrangement(
    outputs: &[OutputArea],
    screen: Rect,
    direction: ArrowDirection,
    carry: bool,
) -> Arrangement {
    match direction {
        ArrowDirection::Left | ArrowDirection::Right => adjacent_output(outputs, screen, direction)
            .map_or(Arrangement::Stay, Arrangement::TakeScreen),
        ArrowDirection::Down if !carry => Arrangement::Unfullscreen,
        ArrowDirection::Up | ArrowDirection::Down => Arrangement::Stay,
    }
}
/// Carries a window to the next screen along as it stands: an arranged window
/// takes the same part of the screen it arrives on, and a free one keeps its
/// size and its place within the work area as far as the new one has room.
pub fn carried_arrangement(
    outputs: &[OutputArea],
    rectangle: Rect,
    arrangement: Option<(Rect, WindowSlot)>,
    direction: ArrowDirection,
) -> Arrangement {
    let Some(from) = arrangement
        .map(|(area, _)| area)
        .or_else(|| window_work_area(outputs, rectangle))
    else {
        return Arrangement::Stay;
    };
    let Some(next) = adjacent_work_area(outputs, from, direction) else {
        return Arrangement::Stay;
    };
    arrangement.map_or_else(
        || Arrangement::Carry(carried_rectangle(rectangle, from, next)),
        |(_, slot)| Arrangement::Fill(next, slot),
    )
}
pub fn own_area_slot(outputs: &[OutputArea], rectangle: Rect, slot: WindowSlot) -> Arrangement {
    window_work_area(outputs, rectangle)
        .map_or(Arrangement::Stay, |area| Arrangement::Fill(area, slot))
}
pub fn adjacent_work_area(
    outputs: &[OutputArea],
    from: Rect,
    direction: ArrowDirection,
) -> Option<Rect> {
    adjacent_output(outputs, from, direction).map(|output| output.work)
}
/// The screen next to this one the way the key points: the nearest one starting
/// beyond it that way, and among equals the one standing closest to it down the
/// desktop.
pub fn adjacent_output(
    outputs: &[OutputArea],
    from: Rect,
    direction: ArrowDirection,
) -> Option<OutputArea> {
    outputs
        .iter()
        .copied()
        .filter_map(|output| {
            let across = i64::from(output.screen.x) - i64::from(from.x);
            let toward = match direction {
                ArrowDirection::Left => -across,
                ArrowDirection::Right => across,
                ArrowDirection::Up | ArrowDirection::Down => return None,
            };
            let down = (i64::from(output.screen.y) - i64::from(from.y)).abs();
            (toward > 0).then_some((toward, down, output))
        })
        .min_by_key(|(toward, down, _)| (*toward, *down))
        .map(|(_, _, output)| output)
}
