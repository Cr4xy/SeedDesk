//! Draws box-drawing and block characters geometrically from the cell rect rather than font glyphs:
//! non-integer font advances leave seams between integer-pixel cells (visible in htop, mc, dialog,
//! and split vim), and font shade bitmaps scale poorly across sizes and output scales.

use crate::geom::Rect;
use seeddesk_app_drawing::canvas::Canvas;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stroke {
    None,
    Light,
    Heavy,
    Double,
}

use Stroke::{Double as D, Heavy as H, Light as L, None as N};

type Arms = [Stroke; 4];

const UP: usize = 0;
const DOWN: usize = 1;
const LEFT: usize = 2;
const RIGHT: usize = 3;

#[must_use]
pub fn covers(character: char) -> bool {
    arms_of(character).is_some() || block_of(character).is_some()
}

/// Draws one covered character in `area`; `thickness` matches underline stroke weight so line
/// characters and surrounding marks have equal weight.
pub fn draw(canvas: &mut Canvas, area: Rect, character: char, colour: u32, thickness: i32) {
    if let Some(block) = block_of(character) {
        block.draw(canvas, area, colour);
        return;
    }
    let Some(arms) = arms_of(character) else {
        return;
    };
    let light = thickness.max(1);
    if arms.contains(&D) {
        draw_double(canvas, area, arms, colour, light);
    } else {
        draw_plain(canvas, area, arms, colour, light);
    }
}

/// The middle of the cell: where the two centre lines are, given a stroke of
/// this thickness. Rounded the same way in both directions, so that a run of
/// crossings stays on one line across the whole window.
const fn centre(area: Rect, thickness: i32) -> (i32, i32) {
    (
        area.x + (area.width - thickness) / 2,
        area.y + (area.height - thickness) / 2,
    )
}

fn draw_plain(canvas: &mut Canvas, area: Rect, arms: Arms, colour: u32, light: i32) {
    let weight = |stroke: Stroke| match stroke {
        Stroke::None => 0,
        Stroke::Light | Stroke::Double => light,
        Stroke::Heavy => (light * 2).max(light + 1),
    };
    // The centre is placed for the heaviest arm on each axis, so that a light
    // arm meeting a heavy one joins its middle rather than its edge.
    let vertical = weight(arms[UP]).max(weight(arms[DOWN])).max(light);
    let horizontal = weight(arms[LEFT]).max(weight(arms[RIGHT])).max(light);
    let middle_x = area.x + (area.width - vertical) / 2;
    let middle_y = area.y + (area.height - horizontal) / 2;

    let arm = |canvas: &mut Canvas, stroke: Stroke, rect: Rect| {
        if stroke != Stroke::None {
            canvas.fill(rect, colour);
        }
    };
    let up = weight(arms[UP]);
    let down = weight(arms[DOWN]);
    let left = weight(arms[LEFT]);
    let right = weight(arms[RIGHT]);
    arm(
        canvas,
        arms[UP],
        Rect::new(
            area.x + (area.width - up) / 2,
            area.y,
            up,
            middle_y + horizontal - area.y,
        ),
    );
    arm(
        canvas,
        arms[DOWN],
        Rect::new(
            area.x + (area.width - down) / 2,
            middle_y,
            down,
            area.bottom() - middle_y,
        ),
    );
    arm(
        canvas,
        arms[LEFT],
        Rect::new(
            area.x,
            area.y + (area.height - left) / 2,
            middle_x + vertical - area.x,
            left,
        ),
    );
    arm(
        canvas,
        arms[RIGHT],
        Rect::new(
            middle_x,
            area.y + (area.height - right) / 2,
            area.right() - middle_x,
            right,
        ),
    );
}

/// Draws double-line characters (two rails per axis); at corners, the outer rail runs past center
/// to meet the perpendicular outer rail while the inner rail stops short.
fn draw_double(canvas: &mut Canvas, area: Rect, arms: Arms, colour: u32, light: i32) {
    let gap = light.max(1);
    let (cx, cy) = centre(area, light);
    let (near_x, far_x) = (cx - gap, cx + gap);
    let (near_y, far_y) = (cy - gap, cy + gap);
    let present = |stroke: Stroke| stroke != Stroke::None;
    let (up, down, left, right) = (
        present(arms[UP]),
        present(arms[DOWN]),
        present(arms[LEFT]),
        present(arms[RIGHT]),
    );

    let horizontal_end = |outer: bool, forward: bool| -> i32 {
        let (near, far) = if forward {
            (far_x, near_x)
        } else {
            (near_x, far_x)
        };
        match (up, down) {
            (false, false) => cx,
            (false, true) => {
                if outer {
                    far
                } else {
                    near
                }
            }
            _ => {
                if outer {
                    near
                } else {
                    far
                }
            }
        }
    };
    let vertical_end = |outer: bool, downward: bool| -> i32 {
        let (near, far) = if downward {
            (far_y, near_y)
        } else {
            (near_y, far_y)
        };
        match (left, right) {
            (false, false) => cy,
            (false, true) => {
                if outer {
                    far
                } else {
                    near
                }
            }
            _ => {
                if outer {
                    near
                } else {
                    far
                }
            }
        }
    };

    let mut rail = |x: i32, y: i32, width: i32, height: i32| {
        if width > 0 && height > 0 {
            canvas.fill(Rect::new(x, y, width, height), colour);
        }
    };

    // The two horizontal rails. `outer` is the one above the middle.
    for (y, outer) in [(near_y, true), (far_y, false)] {
        if !left && !right {
            continue;
        }
        let start = if left {
            area.x
        } else {
            horizontal_end(outer, true)
        };
        let end = if right {
            area.right()
        } else {
            horizontal_end(outer, false)
        };
        // A crossing breaks the rail that the vertical arms run through.
        let broken = left && right && ((outer && up) || (!outer && down));
        if broken {
            rail(start, y, near_x - start, light);
            rail(far_x + light, y, end - (far_x + light), light);
        } else {
            rail(start, y, end - start, light);
        }
    }
    for (x, outer) in [(near_x, true), (far_x, false)] {
        if !up && !down {
            continue;
        }
        let start = if up {
            area.y
        } else {
            vertical_end(outer, true)
        };
        let end = if down {
            area.bottom()
        } else {
            vertical_end(outer, false)
        };
        let broken = up && down && ((outer && left) || (!outer && right));
        if broken {
            rail(x, start, light, near_y - start);
            rail(x, far_y + light, light, end - (far_y + light));
        } else {
            rail(x, start, light, end - start);
        }
    }

    // An arm that is single where the others are double is one stroke down the
    // middle, reaching the far rail so that the join is closed.
    if arms[UP] == L || arms[UP] == H {
        rail(cx, area.y, light, far_y + light - area.y);
    }
    if arms[DOWN] == L || arms[DOWN] == H {
        rail(cx, near_y, light, area.bottom() - near_y);
    }
    if arms[LEFT] == L || arms[LEFT] == H {
        rail(area.x, cy, far_x + light - area.x, light);
    }
    if arms[RIGHT] == L || arms[RIGHT] == H {
        rail(near_x, cy, area.right() - near_x, light);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Block {
    /// A fraction of the cell measured from one edge, in eighths.
    Bottom(i32),
    Top(i32),
    Left(i32),
    Right(i32),
    /// A shade, as a coverage out of eight.
    Shade(i32),
    /// One or more quadrants: upper-left, upper-right, lower-left, lower-right.
    Quadrants([bool; 4]),
}

impl Block {
    fn draw(self, canvas: &mut Canvas, area: Rect, colour: u32) {
        match self {
            Self::Bottom(eighths) => {
                let height = (area.height * eighths) / 8;
                canvas.fill(
                    Rect::new(area.x, area.bottom() - height, area.width, height),
                    colour,
                );
            }
            Self::Top(eighths) => {
                let height = (area.height * eighths) / 8;
                canvas.fill(Rect::new(area.x, area.y, area.width, height), colour);
            }
            Self::Left(eighths) => {
                let width = (area.width * eighths) / 8;
                canvas.fill(Rect::new(area.x, area.y, width, area.height), colour);
            }
            Self::Right(eighths) => {
                let width = (area.width * eighths) / 8;
                canvas.fill(
                    Rect::new(area.right() - width, area.y, width, area.height),
                    colour,
                );
            }
            Self::Shade(eighths) => {
                // A shade is coverage, so it is laid over whatever the cell's
                // background already is. Blending rather than stippling is
                // what keeps it even at every size.
                let alpha = f64::from(eighths) / 8.0;
                for y in area.y..area.bottom() {
                    for x in area.x..area.right() {
                        canvas.blend(x, y, colour, alpha);
                    }
                }
            }
            Self::Quadrants(quadrants) => {
                let half_width = area.width / 2;
                let half_height = area.height / 2;
                let boxes = [
                    Rect::new(area.x, area.y, half_width, half_height),
                    Rect::new(
                        area.x + half_width,
                        area.y,
                        area.width - half_width,
                        half_height,
                    ),
                    Rect::new(
                        area.x,
                        area.y + half_height,
                        half_width,
                        area.height - half_height,
                    ),
                    Rect::new(
                        area.x + half_width,
                        area.y + half_height,
                        area.width - half_width,
                        area.height - half_height,
                    ),
                ];
                for (wanted, rect) in quadrants.iter().zip(boxes) {
                    if *wanted {
                        canvas.fill(rect, colour);
                    }
                }
            }
        }
    }
}

fn block_of(character: char) -> Option<Block> {
    Some(match character {
        '\u{2580}' => Block::Top(4),
        '\u{2581}' => Block::Bottom(1),
        '\u{2582}' => Block::Bottom(2),
        '\u{2583}' => Block::Bottom(3),
        '\u{2584}' => Block::Bottom(4),
        '\u{2585}' => Block::Bottom(5),
        '\u{2586}' => Block::Bottom(6),
        '\u{2587}' => Block::Bottom(7),
        '\u{2588}' => Block::Bottom(8),
        '\u{2589}' => Block::Left(7),
        '\u{258a}' => Block::Left(6),
        '\u{258b}' => Block::Left(5),
        '\u{258c}' => Block::Left(4),
        '\u{258d}' => Block::Left(3),
        '\u{258e}' => Block::Left(2),
        '\u{258f}' => Block::Left(1),
        '\u{2590}' => Block::Right(4),
        '\u{2591}' => Block::Shade(2),
        '\u{2592}' => Block::Shade(4),
        '\u{2593}' => Block::Shade(6),
        '\u{2594}' => Block::Top(1),
        '\u{2595}' => Block::Right(1),
        '\u{2596}' => Block::Quadrants([false, false, true, false]),
        '\u{2597}' => Block::Quadrants([false, false, false, true]),
        '\u{2598}' => Block::Quadrants([true, false, false, false]),
        '\u{2599}' => Block::Quadrants([true, false, true, true]),
        '\u{259a}' => Block::Quadrants([true, false, false, true]),
        '\u{259b}' => Block::Quadrants([true, true, true, false]),
        '\u{259c}' => Block::Quadrants([true, true, false, true]),
        '\u{259d}' => Block::Quadrants([false, true, false, false]),
        '\u{259e}' => Block::Quadrants([false, true, true, false]),
        '\u{259f}' => Block::Quadrants([false, true, true, true]),
        _ => return None,
    })
}

/// Maps box-drawing characters to `[up, down, left, right]` arms; written as a table because
/// Unicode's block ordering is non-arithmetic (e.g. `┞` vs `┟`).
#[rustfmt::skip]
fn arms_of(character: char) -> Option<Arms> {
    Some(match character {
        '\u{2500}' => [N, N, L, L], '\u{2501}' => [N, N, H, H],
        '\u{2502}' => [L, L, N, N], '\u{2503}' => [H, H, N, N],

        '\u{250c}' => [N, L, N, L], '\u{250d}' => [N, L, N, H],
        '\u{250e}' => [N, H, N, L], '\u{250f}' => [N, H, N, H],
        '\u{2510}' => [N, L, L, N], '\u{2511}' => [N, L, H, N],
        '\u{2512}' => [N, H, L, N], '\u{2513}' => [N, H, H, N],
        '\u{2514}' => [L, N, N, L], '\u{2515}' => [L, N, N, H],
        '\u{2516}' => [H, N, N, L], '\u{2517}' => [H, N, N, H],
        '\u{2518}' => [L, N, L, N], '\u{2519}' => [L, N, H, N],
        '\u{251a}' => [H, N, L, N], '\u{251b}' => [H, N, H, N],

        '\u{251c}' => [L, L, N, L], '\u{251d}' => [L, L, N, H],
        '\u{251e}' => [H, L, N, L], '\u{251f}' => [L, H, N, L],
        '\u{2520}' => [H, H, N, L], '\u{2521}' => [H, L, N, H],
        '\u{2522}' => [L, H, N, H], '\u{2523}' => [H, H, N, H],
        '\u{2524}' => [L, L, L, N], '\u{2525}' => [L, L, H, N],
        '\u{2526}' => [H, L, L, N], '\u{2527}' => [L, H, L, N],
        '\u{2528}' => [H, H, L, N], '\u{2529}' => [H, L, H, N],
        '\u{252a}' => [L, H, H, N], '\u{252b}' => [H, H, H, N],

        '\u{252c}' => [N, L, L, L], '\u{252d}' => [N, L, H, L],
        '\u{252e}' => [N, L, L, H], '\u{252f}' => [N, L, H, H],
        '\u{2530}' => [N, H, L, L], '\u{2531}' => [N, H, H, L],
        '\u{2532}' => [N, H, L, H], '\u{2533}' => [N, H, H, H],
        '\u{2534}' => [L, N, L, L], '\u{2535}' => [L, N, H, L],
        '\u{2536}' => [L, N, L, H], '\u{2537}' => [L, N, H, H],
        '\u{2538}' => [H, N, L, L], '\u{2539}' => [H, N, H, L],
        '\u{253a}' => [H, N, L, H], '\u{253b}' => [H, N, H, H],

        '\u{253c}' => [L, L, L, L], '\u{253d}' => [L, L, H, L],
        '\u{253e}' => [L, L, L, H], '\u{253f}' => [L, L, H, H],
        '\u{2540}' => [H, L, L, L], '\u{2541}' => [L, H, L, L],
        '\u{2542}' => [H, H, L, L], '\u{2543}' => [H, L, H, L],
        '\u{2544}' => [H, L, L, H], '\u{2545}' => [L, H, H, L],
        '\u{2546}' => [L, H, L, H], '\u{2547}' => [H, L, H, H],
        '\u{2548}' => [L, H, H, H], '\u{2549}' => [H, H, H, L],
        '\u{254a}' => [H, H, L, H], '\u{254b}' => [H, H, H, H],

        '\u{2550}' => [N, N, D, D], '\u{2551}' => [D, D, N, N],
        '\u{2552}' => [N, L, N, D], '\u{2553}' => [N, D, N, L],
        '\u{2554}' => [N, D, N, D], '\u{2555}' => [N, L, D, N],
        '\u{2556}' => [N, D, L, N], '\u{2557}' => [N, D, D, N],
        '\u{2558}' => [L, N, N, D], '\u{2559}' => [D, N, N, L],
        '\u{255a}' => [D, N, N, D], '\u{255b}' => [L, N, D, N],
        '\u{255c}' => [D, N, L, N], '\u{255d}' => [D, N, D, N],
        '\u{255e}' => [L, L, N, D], '\u{255f}' => [D, D, N, L],
        '\u{2560}' => [D, D, N, D], '\u{2561}' => [L, L, D, N],
        '\u{2562}' => [D, D, L, N], '\u{2563}' => [D, D, D, N],
        '\u{2564}' => [N, L, D, D], '\u{2565}' => [N, D, L, L],
        '\u{2566}' => [N, D, D, D], '\u{2567}' => [L, N, D, D],
        '\u{2568}' => [D, N, L, L], '\u{2569}' => [D, N, D, D],
        '\u{256a}' => [L, L, D, D], '\u{256b}' => [D, D, L, L],
        '\u{256c}' => [D, D, D, D],

        // Rounded corners are intentionally drawn square for consistency with neighbouring cells.
        '\u{256d}' => [N, L, N, L], '\u{256e}' => [N, L, L, N],
        '\u{256f}' => [L, N, L, N], '\u{2570}' => [L, N, N, L],

        '\u{2574}' => [N, N, L, N], '\u{2575}' => [L, N, N, N],
        '\u{2576}' => [N, N, N, L], '\u{2577}' => [N, L, N, N],
        '\u{2578}' => [N, N, H, N], '\u{2579}' => [H, N, N, N],
        '\u{257a}' => [N, N, N, H], '\u{257b}' => [N, H, N, N],
        '\u{257c}' => [N, N, L, H], '\u{257d}' => [L, H, N, N],
        '\u{257e}' => [N, N, H, L], '\u{257f}' => [H, L, N, N],
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::{covers, draw};
    use crate::geom::Rect;
    use crate::test_support::CanvasBuffer;

    const INK: u32 = 0xffff_ffff;
    const PAPER: u32 = 0xff00_0000;

    #[track_caller]
    fn draw_cell(width: i32, height: i32, character: char) -> CanvasBuffer {
        let mut sheet = CanvasBuffer::cleared(width, height, PAPER);
        let mut canvas = sheet.canvas();
        draw(
            &mut canvas,
            Rect::new(0, 0, width, height),
            character,
            INK,
            2,
        );
        sheet
    }

    #[track_caller]
    fn row(characters: &[char], cell: (i32, i32), count: i32) -> CanvasBuffer {
        let (width, height) = cell;
        let mut sheet = CanvasBuffer::cleared(width * count, height, PAPER);
        let mut canvas = sheet.canvas();
        for index in 0..count {
            let character = characters[usize::try_from(index).unwrap_or(0) % characters.len()];
            draw(
                &mut canvas,
                Rect::new(index * width, 0, width, height),
                character,
                INK,
                2,
            );
        }
        sheet
    }

    #[test]
    fn the_characters_a_terminal_draws_itself_are_the_ones_it_says_it_does() {
        for character in [
            '\u{2500}', '\u{2502}', '\u{250c}', '\u{253c}', '\u{2550}', '\u{2588}', '\u{2591}',
        ] {
            assert!(covers(character), "{character:?} is not covered");
        }
        for character in ['a', ' ', '\u{2026}', '\u{25c6}', '\u{2592}'] {
            assert_eq!(
                covers(character),
                character == '\u{2592}',
                "{character:?} is covered when it should not be"
            );
        }
    }

    #[test]
    fn a_run_of_horizontal_lines_has_no_seam_between_two_cells() {
        for cell in [(7, 15), (9, 17), (10, 20), (13, 29), (19, 40)] {
            let sheet = row(&['\u{2500}'], cell, 6);
            let middle = (0..sheet.height)
                .find(|y| sheet.inked(0, *y, PAPER))
                .expect("the line was drawn");
            for x in 0..sheet.width {
                assert!(
                    sheet.inked(x, middle, PAPER),
                    "a {cell:?} cell leaves a seam at x={x}"
                );
            }
        }
    }

    #[test]
    fn a_column_of_vertical_lines_has_no_seam_either() {
        let (width, height) = (11, 21);
        let mut sheet = CanvasBuffer::cleared(width, height * 4, PAPER);
        {
            let mut canvas = sheet.canvas();
            for index in 0..4 {
                draw(
                    &mut canvas,
                    Rect::new(0, index * height, width, height),
                    '\u{2502}',
                    INK,
                    2,
                );
            }
        }
        let middle = (0..width)
            .find(|x| sheet.inked(*x, 0, PAPER))
            .expect("a line");
        for y in 0..height * 4 {
            assert!(sheet.inked(middle, y, PAPER), "a seam at y={y}");
        }
    }

    #[test]
    fn a_corner_reaches_the_two_edges_its_arms_point_at_and_no_others() {
        let (width, height) = (11, 21);
        let sheet = draw_cell(width, height, '\u{250c}');
        assert!(
            (0..height).any(|y| sheet.inked(width - 1, y, PAPER)),
            "no right arm"
        );
        assert!(
            (0..width).any(|x| sheet.inked(x, height - 1, PAPER)),
            "no bottom arm"
        );
        assert!(
            (0..height).all(|y| !sheet.inked(0, y, PAPER)),
            "a corner reached the left edge"
        );
        assert!(
            (0..width).all(|x| !sheet.inked(x, 0, PAPER)),
            "a corner reached the top edge"
        );
    }

    #[test]
    fn a_cross_reaches_all_four_edges() {
        let (width, height) = (11, 21);
        let sheet = draw_cell(width, height, '\u{253c}');
        assert!((0..height).any(|y| sheet.inked(0, y, PAPER)));
        assert!((0..height).any(|y| sheet.inked(width - 1, y, PAPER)));
        assert!((0..width).any(|x| sheet.inked(x, 0, PAPER)));
        assert!((0..width).any(|x| sheet.inked(x, height - 1, PAPER)));
    }

    #[test]
    fn a_heavy_line_carries_more_ink_than_a_light_one() {
        let light = draw_cell(11, 21, '\u{2500}');
        let heavy = draw_cell(11, 21, '\u{2501}');
        let full = Rect::new(0, 0, 11, 21);
        assert!(heavy.ink(full, PAPER) > light.ink(full, PAPER));
    }

    #[test]
    fn a_double_line_is_two_rails_with_a_gap_between_them() {
        let sheet = row(&['\u{2550}'], (11, 21), 3);
        let inked: Vec<i32> = (0..sheet.height)
            .filter(|y| sheet.inked(1, *y, PAPER))
            .collect();
        assert!(inked.len() >= 2, "a double line has two rails");
        let runs = inked
            .windows(2)
            .filter(|pair| pair[1] - pair[0] > 1)
            .count();
        assert_eq!(runs, 1, "the two rails were not separated: {inked:?}");
        for y in inked {
            for x in 0..sheet.width {
                assert!(
                    sheet.inked(x, y, PAPER),
                    "a double line has a seam at x={x}"
                );
            }
        }
    }

    #[test]
    fn a_double_corner_leaves_by_two_edges_only() {
        let (width, height) = (13, 25);
        let sheet = draw_cell(width, height, '\u{2554}');
        assert!((0..height).any(|y| sheet.inked(width - 1, y, PAPER)));
        assert!((0..width).any(|x| sheet.inked(x, height - 1, PAPER)));
        assert!((0..height).all(|y| !sheet.inked(0, y, PAPER)));
        assert!((0..width).all(|x| !sheet.inked(x, 0, PAPER)));
    }

    #[test]
    fn the_blocks_fill_the_part_of_the_cell_they_name() {
        let (width, height) = (12, 24);
        let sheet = draw_cell(width, height, '\u{2588}');
        assert!(
            (0..height).all(|y| (0..width).all(|x| sheet.inked(x, y, PAPER))),
            "the full block is not full"
        );

        let sheet = draw_cell(width, height, '\u{2584}');
        assert!(
            !sheet.inked(width / 2, 1, PAPER),
            "the lower half reached the top"
        );
        assert!(
            sheet.inked(width / 2, height - 1, PAPER),
            "the lower half is missing"
        );

        let sheet = draw_cell(width, height, '\u{258c}');
        assert!(sheet.inked(0, height / 2, PAPER));
        assert!(
            !sheet.inked(width - 1, height / 2, PAPER),
            "the left half reached the right"
        );
    }

    #[test]
    fn a_shade_is_coverage_over_whatever_the_cell_already_holds() {
        let (width, height) = (12, 24);
        let shade = draw_cell(width, height, '\u{2592}').pixel(width / 2, height / 2);
        assert_ne!(shade, PAPER, "the shade drew nothing");
        assert_ne!(shade, INK, "the shade is solid");
        let light = draw_cell(width, height, '\u{2591}').pixel(width / 2, height / 2);
        assert!(light < shade, "the lighter shade is not lighter");
    }

    #[test]
    fn every_covered_character_draws_something_and_stays_in_its_cell() {
        let (width, height) = (11, 21);
        for code in (0x2500_u32..=0x259f).chain(std::iter::empty()) {
            let Some(character) = char::from_u32(code) else {
                continue;
            };
            if !covers(character) {
                continue;
            }
            let mut sheet = CanvasBuffer::cleared(width * 3, height * 3, PAPER);
            let cell = Rect::new(width, height, width, height);
            draw(&mut sheet.canvas(), cell, character, INK, 2);
            let inside = sheet.ink(cell, PAPER);
            assert!(inside > 0, "{character:?} drew nothing");
            let total = sheet.ink(Rect::new(0, 0, width * 3, height * 3), PAPER);
            assert_eq!(total, inside, "{character:?} drew outside its own cell");
        }
    }
}
