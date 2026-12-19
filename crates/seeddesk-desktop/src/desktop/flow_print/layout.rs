//! Find printable line boxes in column order. English words are indivisible.
//! A crowded page ends on a word boundary, keeping a prefix of the same story.

use super::*;

pub(super) const MAX_ROWS: i32 = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Page {
    pub columns: [Rect; 2],
    pub pitch: i32,
    pub size: i32,
    pub gutter: i32,
}

impl Page {
    pub fn new(mut area: Rect, spec: FlowPrint) -> Option<Self> {
        let size = visual::metric(spec.size.into());
        let pitch = size + visual::metric(spec.leading.into());
        let gutter = visual::metric(spec.gutter.into());
        let measure = visual::metric(spec.measure.into());
        // Keep both running heads and folios inside the work area.
        let margin = gutter.max(32);
        area.width -= 2 * margin;
        area.height -= 2 * margin + 3 * pitch;
        if area.height < 4 * pitch || area.width < 10 * size {
            return None;
        }
        let spread = area.width > measure && area.width >= 20 * size + 2 * gutter;
        let width = measure.min(if spread {
            area.width / 2 - gutter
        } else {
            area.width
        });
        let height = (area.height / pitch).min(MAX_ROWS) * pitch;
        let first = Rect {
            x: area.x
                + margin
                + (area.width - if spread { 2 * (width + gutter) } else { width }) / 2,
            y: area.y + margin + 2 * pitch + (area.height - height) / 2,
            width,
            height,
        };
        let second = Rect {
            x: first.right() + 2 * gutter,
            width: if spread { width } else { 0 },
            ..first
        };
        Some(Self {
            columns: [first, second],
            pitch,
            size,
            gutter,
        })
    }

    pub fn columns(self) -> impl Iterator<Item = Rect> {
        self.columns.into_iter().filter(|column| column.width > 0)
    }

    /// Walk a sweep of the padded, x-sorted exclusions. Advancing the left
    /// edge to max(right) implicitly merges overlapping cuts, including a
    /// nested window or one crossing the spine.
    fn boxes(self, cuts: &[Rect]) -> Vec<Rect> {
        let mut boxes = Vec::new();
        for column in self.columns() {
            let mut y = column.y;
            while y + self.pitch <= column.bottom() {
                let mut left = column.x;
                let mut offer = |x: i32, end: i32| {
                    if end - x >= 9 * self.size {
                        boxes.push(Rect {
                            x,
                            y,
                            width: end - x,
                            height: self.pitch,
                        });
                    }
                };
                for cut in cuts {
                    if cut.x >= column.right() {
                        break;
                    }
                    if cut.y < y + self.pitch && cut.bottom() > y {
                        offer(left, cut.x);
                        left = left.max(cut.right());
                    }
                }
                offer(left, column.right());
                y += self.pitch;
            }
        }
        boxes
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Line {
    pub area: Rect,
    pub words: std::ops::Range<usize>,
}

#[derive(Default, Debug, Eq, PartialEq)]
pub(super) struct Layout {
    pub initial: Option<Rect>,
    pub lines: Vec<Line>,
}

pub(super) struct Word {
    pub width: i32,
    pub paragraph_end: bool,
}

pub(super) fn flow(
    page: Page,
    cuts: &[Rect],
    words: &[Word],
    space: i32,
    illuminated: bool,
) -> Layout {
    let mut layout = Layout::default();
    let mut boxes = page.boxes(cuts);
    // The editions start with a single-letter word. Keep its three-line
    // plate with the opening phrase, or print that word in the body face.
    if illuminated && boxes.len() >= 3 {
        let first = boxes[0];
        let side = 3 * page.pitch;
        let inset = side + page.size / 2;
        let opening_fits = words
            .get(1)
            .is_some_and(|word| word.width <= first.width - inset - 3);
        if opening_fits
            && boxes[..3].iter().enumerate().all(|(row, b)| {
                b.y == first.y + row as i32 * page.pitch
                    && b.x == first.x
                    && b.width >= inset + 6 * page.size
            })
        {
            layout.initial = Some(Rect {
                width: side,
                height: side,
                ..first
            });
            for b in &mut boxes[..3] {
                b.x += inset;
                b.width -= inset;
            }
        }
    }
    // Find the shortest pair of columns carrying the whole story for balanced depth, fitting the
    // full page first so balancing never drops a word. Binary search over 32 rows takes at most six
    // more passes over these boxes.
    let top = page.columns[0].y;
    let mut high = page.columns[0].height / page.pitch;
    let mut low = 3;
    let mut fit = |rows| {
        let bottom = top + rows * page.pitch;
        layout.lines.clear();
        // Although the drop-cap plate takes three physical rows, a shortened column must still
        // include its opening line; otherwise a high cut could push the opening phrase to the next
        // column and leave the capital orphaned.
        if layout.initial.is_some() && boxes[0].bottom() > bottom {
            return false;
        }
        let start = usize::from(layout.initial.is_some());
        fill(
            &mut layout.lines,
            boxes.iter().copied().filter(|b| b.bottom() <= bottom),
            words,
            start,
            space,
        )
    };
    if fit(high) && page.columns[1].width > 0 {
        while low < high {
            let mid = (low + high) / 2;
            if fit(mid) {
                high = mid;
            } else {
                low = mid + 1;
            }
        }
        fit(high);
    }
    layout
}

fn fill(
    lines: &mut Vec<Line>,
    boxes: impl Iterator<Item = Rect>,
    words: &[Word],
    mut next: usize,
    space: i32,
) -> bool {
    for area in boxes {
        if next == words.len() {
            break;
        }
        let start = next;
        let mut remaining = area.width - 3;
        while let Some(word) = words.get(next) {
            if remaining < word.width {
                break;
            }
            remaining -= word.width + space;
            next += 1;
            if word.paragraph_end {
                break;
            }
        }
        if next > start {
            // Keep the last two words of a paragraph together when possible.
            if next - start >= 3
                && !words[next - 1].paragraph_end
                && words.get(next).is_some_and(|word| word.paragraph_end)
            {
                next -= 1;
            }
            lines.push(Line {
                area,
                words: start..next,
            });
        }
    }
    next == words.len()
}
