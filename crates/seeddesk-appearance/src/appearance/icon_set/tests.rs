use super::ink::{polygon_border_distance, polygon_covers, segment_distance};
use super::raster::{byte, raster_layer, rasterized, sketch_mask, Frame, Pixels, Softening, ASKED};
use super::shell::*;
use super::sketch::{edge_coverage, layer_distance, outline_distance};
use super::*;
use crate::appearance::theme::{IconCorners, IconFill};

fn at(mask: &[u8], side: i32, x: i32, y: i32) -> u8 {
    mask[(y * side + x) as usize]
}

fn ink(mask: &[u8]) -> usize {
    mask.iter().filter(|value| **value > 0).count()
}

fn weight_of(mask: &[u8]) -> u64 {
    mask.iter().map(|value| u64::from(*value)).sum()
}

fn coverage(picture: &impl Picture, side: i32) -> Vec<u8> {
    let mut sketch = Sketch::under(Style::ORIGINAL);
    picture.sketch(&mut sketch);
    sketch_mask(&sketch, side)
}

const HEAVY: Style = Style::new(2.0, IconCorners::Drawn, IconFill::Solid);
const SQUARE: Style = Style::new(1.0, IconCorners::Square, IconFill::Solid);
const ROUND: Style = Style::new(1.0, IconCorners::Round, IconFill::Solid);
const CUT: Style = Style::new(1.0, IconCorners::Cut, IconFill::Solid);
const OUTLINED: Style = Style::new(1.0, IconCorners::Drawn, IconFill::Outline);
const EVERYTHING: Style = Style::new(1.6, IconCorners::Cut, IconFill::Outline);

// The tests the desktop drew each of these marks with before the set
// existed, kept here word for word as the reference the set's shapes are held
// to.

fn legacy_square_covers(dx: f32, dy: f32, cx: f32, cy: f32, half: f32) -> bool {
    (dx - cx).abs() <= half && (dy - cy).abs() <= half
}

fn legacy_square_frame_covers(dx: f32, dy: f32, cx: f32, cy: f32, half: f32) -> bool {
    legacy_square_covers(dx, dy, cx, cy, half)
        && !legacy_square_covers(dx, dy, cx, cy, half - TITLE_MARK_STROKE)
}

fn legacy_minimize(dx: f32, dy: f32) -> bool {
    dx.abs() <= TITLE_MARK_HALF && dy.abs() <= TITLE_MARK_STROKE / 2.0
}

fn legacy_maximize(dx: f32, dy: f32) -> bool {
    legacy_square_frame_covers(dx, dy, 0.0, 0.0, TITLE_MARK_HALF)
}

fn legacy_restore(dx: f32, dy: f32) -> bool {
    let (front_x, front_y) = (-RESTORE_MARK_OFFSET, RESTORE_MARK_OFFSET);
    let (back_x, back_y) = (RESTORE_MARK_OFFSET, -RESTORE_MARK_OFFSET);
    let front = legacy_square_frame_covers(dx, dy, front_x, front_y, RESTORE_MARK_HALF);
    let back = legacy_square_frame_covers(dx, dy, back_x, back_y, RESTORE_MARK_HALF);
    front || (back && !legacy_square_covers(dx, dy, front_x, front_y, RESTORE_MARK_HALF))
}

fn legacy_close(dx: f32, dy: f32) -> bool {
    [
        (
            (-CLOSE_MARK_REACH, -CLOSE_MARK_REACH),
            (CLOSE_MARK_REACH, CLOSE_MARK_REACH),
        ),
        (
            (-CLOSE_MARK_REACH, CLOSE_MARK_REACH),
            (CLOSE_MARK_REACH, -CLOSE_MARK_REACH),
        ),
    ]
    .iter()
    .any(|(start, end)| segment_distance(dx, dy, *start, *end) <= CLOSE_MARK_STROKE)
}

fn legacy_power(dx: f32, dy: f32) -> bool {
    let distance = dx.hypot(dy);
    let ring = (4.5..=6.5).contains(&distance) && !(dy < 0.0 && dx.abs() <= 2.5);
    let stem = dx.abs() <= 1.5 && (-6.0_f32 - 0.5..-0.5).contains(&dy);
    ring || stem
}

fn legacy_search(dx: f32, dy: f32) -> bool {
    let distance = (dx - SEARCH_LENS_CENTER.0).hypot(dy - SEARCH_LENS_CENTER.1);
    let lens = (SEARCH_LENS_INNER..=SEARCH_LENS_OUTER).contains(&distance);
    let (start, end) = SEARCH_HANDLE;
    let handle = segment_distance(dx, dy, start, end) <= SEARCH_HANDLE_STROKE;
    lens || handle
}

fn legacy_screen(dx: f32, dy: f32) -> bool {
    dx.abs() <= WINDOW_ICON_SCREEN_HALF_WIDTH && dy.abs() <= WINDOW_ICON_SCREEN_HALF_HEIGHT
}

fn legacy_window_frame(dx: f32, dy: f32) -> bool {
    legacy_screen(dx, dy)
        && !(dx.abs() <= WINDOW_ICON_SCREEN_HALF_WIDTH - WINDOW_ICON_FRAME
            && dy.abs() <= WINDOW_ICON_SCREEN_HALF_HEIGHT - WINDOW_ICON_FRAME)
}

fn legacy_plain(dx: f32, dy: f32) -> bool {
    legacy_window_frame(dx, dy) || (legacy_screen(dx, dy) && dy <= PLAIN_ICON_TITLE_BOTTOM)
}

fn legacy_terminal(dx: f32, dy: f32) -> bool {
    let chevron = TERMINAL_ICON_CHEVRON.iter().any(|(x, y, tip_x, tip_y)| {
        segment_distance(dx, dy, (*x, *y), (*tip_x, *tip_y)) <= TERMINAL_ICON_STROKE
    });
    let (left, top, right, bottom) = TERMINAL_ICON_CURSOR;
    let cursor = (left..=right).contains(&dx) && (top..=bottom).contains(&dy);
    legacy_window_frame(dx, dy) || chevron || cursor
}

fn legacy_mutator(dx: f32, dy: f32) -> bool {
    let (across, down) = (dx.abs(), dy.abs());
    let rail = segment_distance(
        across,
        down,
        (MUTATOR_ICON_RAIL, MUTATOR_ICON_TWIST),
        (MUTATOR_ICON_RAIL, MUTATOR_ICON_END),
    ) <= MUTATOR_ICON_LINE;
    let strand = segment_distance(
        across,
        down,
        (-MUTATOR_ICON_RAIL, -MUTATOR_ICON_TWIST),
        (MUTATOR_ICON_RAIL, MUTATOR_ICON_TWIST),
    ) <= MUTATOR_ICON_STRAND;
    let paired =
        (dy - MUTATOR_ICON_PAIRED_RUNG).abs() <= MUTATOR_ICON_LINE && across <= MUTATOR_ICON_RAIL;
    let slipped = MUTATOR_ICON_SLIPPED_RUNG.iter().any(|(row, left, right)| {
        (dy - row).abs() <= MUTATOR_ICON_LINE && (*left..=*right).contains(&dx)
    });
    rail || strand || paired || slipped
}

fn legacy_warning(dx: f32, dy: f32) -> bool {
    polygon_covers(WARNING_BADGE_CORE, dx, dy)
        || polygon_border_distance(WARNING_BADGE_CORE, dx, dy) <= WARNING_BADGE_ROUNDING
}

/// Every sample the desktop takes of a mark reaching `half` from its
/// center, at `scale_percent`: sixteen to a device pixel, each in logical
/// pixels from the mark's center, exactly as the shell's sampler takes them.
fn samples(half: (i32, i32), scale_percent: u32) -> Vec<(f32, f32)> {
    let scale = scale_percent as f32 / 100.0;
    let extent = |half: i32| ((half as f32 + 0.5) * scale).ceil() as i32;
    let (across, down) = (extent(half.0), extent(half.1));
    let step = 1.0 / raster::COVERAGE_SAMPLES as f32;
    let mut samples = Vec::new();
    for y in -down..=down {
        for x in -across..=across {
            for row in 0..raster::COVERAGE_SAMPLES {
                for column in 0..raster::COVERAGE_SAMPLES {
                    let sample_x = (column as f32 + 0.5).mul_add(step, x as f32);
                    let sample_y = (row as f32 + 0.5).mul_add(step, y as f32);
                    samples.push(((sample_x - 0.5) / scale, (sample_y - 0.5) / scale));
                }
            }
        }
    }
    samples
}

fn figure(icon: Icon, style: &Style) -> ink::Figure {
    match icon.design(style) {
        Design::Ink { figure, .. } => figure,
        Design::Sketch(_) => panic!("{icon:?} is written in the shell's way"),
    }
}

#[test]
fn every_shell_mark_drawn_as_designed_covers_exactly_the_samples_it_always_covered() {
    type Legacy = fn(f32, f32) -> bool;
    let marks: [(Icon, (i32, i32), Legacy); 10] = [
        (Icon::Minimize, (6, 6), legacy_minimize),
        (Icon::Maximize, (6, 6), legacy_maximize),
        (Icon::Restore, (6, 6), legacy_restore),
        (Icon::Close, (6, 6), legacy_close),
        (Icon::Power, (6, 6), legacy_power),
        (Icon::Search, (6, 6), legacy_search),
        (Icon::Program(ProgramMark::Plain), (9, 8), legacy_plain),
        (
            Icon::Program(ProgramMark::Terminal),
            (9, 8),
            legacy_terminal,
        ),
        (Icon::Program(ProgramMark::Mutator), (9, 8), legacy_mutator),
        (Icon::WarningBadge, (13, 11), legacy_warning),
    ];
    // Every render scale a display is driven at in steps of a quarter, and
    // some in between: 175 percent puts samples exactly on the half-pixel
    // edges the square marks are written along.
    let scales = [75, 100, 110, 125, 150, 175, 200, 225, 250, 300, 350, 400];
    for (icon, half, legacy) in marks {
        let drawn = figure(icon, &Style::ORIGINAL);
        for scale in scales {
            for (x, y) in samples(half, scale) {
                assert_eq!(
                    drawn.covers(x, y),
                    legacy(x, y),
                    "{icon:?} at {scale}% disagrees at ({x}, {y})"
                );
            }
        }
    }
}

#[test]
fn a_rectangle_mark_drawn_as_designed_is_its_rectangles_exactly() {
    // The marks the shell lays down as whole rectangles under Original are
    // the very figure every other style restyles: sampled on an unscaled
    // display, the figure covers exactly the samples the rectangles cover.
    for mark in PatchMark::ALL {
        if matches!(
            mark,
            PatchMark::Submenu | PatchMark::StepLeft | PatchMark::StepRight | PatchMark::CapsLock
        ) {
            // Drawn as their designed rows of pixels; any other style draws
            // the solid triangle those rows step out.
            continue;
        }
        let drawn = figure(Icon::Patch(mark), &Style::ORIGINAL);
        let (width, height) = mark.size();
        let (middle_x, middle_y) = (width as f32 / 2.0, height as f32 / 2.0);
        for y in 0..height * 4 {
            for x in 0..width * 4 {
                let (sample_x, sample_y) = ((x as f32 + 0.5) / 4.0, (y as f32 + 0.5) / 4.0);
                let designed = mark.rects().iter().any(|&(left, top, w, h)| {
                    sample_x >= left as f32
                        && sample_x <= (left + w) as f32
                        && sample_y >= top as f32
                        && sample_y <= (top + h) as f32
                });
                assert_eq!(
                    drawn.covers(sample_x - middle_x, sample_y - middle_y),
                    designed,
                    "{mark:?} at ({sample_x}, {sample_y})"
                );
            }
        }
    }
}

#[test]
fn a_status_mark_drawn_as_designed_is_its_shapes_exactly() {
    let figure = figure(Icon::Status(StatusMark::Bluetooth), &Style::ORIGINAL);
    let layers: Vec<_> = figure.layers().collect();
    assert_eq!(
        layers.iter().map(|layer| layer.shapes.len()).sum::<usize>(),
        1
    );
    let ink::Shape::Stroke { half_width, .. } = &layers[0].shapes[0] else {
        panic!("the rune is one stroke");
    };
    assert_eq!(*half_width, 0.95);
}

fn styles() -> [Style; 7] {
    [
        Style::ORIGINAL,
        HEAVY,
        SQUARE,
        ROUND,
        CUT,
        OUTLINED,
        EVERYTHING,
    ]
}

fn assert_every_member_draws_something_under_style(style_index: usize) {
    const SIDE: i32 = 48;
    let all_styles = styles();
    assert_eq!(
        all_styles.len(),
        7,
        "update sharded style tests when styles() changes"
    );
    let style = &all_styles[style_index];
    let mut problems = Vec::new();
    for icon in Icon::all() {
        for softening in [Softening::Sampled, Softening::Distance] {
            let mask = raster::member_mask(icon, style, SIDE, softening);
            let drawn = ink(&mask);
            if drawn < 12 {
                problems.push(format!("{icon:?} under {style:?} draws almost nothing"));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn every_member_draws_something_under_original_style() {
    assert_every_member_draws_something_under_style(0);
}

#[test]
fn every_member_draws_something_under_heavy_style() {
    assert_every_member_draws_something_under_style(1);
}

#[test]
fn every_member_draws_something_under_square_style() {
    assert_every_member_draws_something_under_style(2);
}

#[test]
fn every_member_draws_something_under_round_style() {
    assert_every_member_draws_something_under_style(3);
}

#[test]
fn every_member_draws_something_under_cut_style() {
    assert_every_member_draws_something_under_style(4);
}

#[test]
fn every_member_draws_something_under_outlined_style() {
    assert_every_member_draws_something_under_style(5);
}

#[test]
fn every_member_draws_something_under_everything_style() {
    assert_every_member_draws_something_under_style(6);
}

#[test]
fn a_heavier_stroke_draws_heavier_lines_on_the_shell_and_in_the_applications() {
    for icon in [
        Icon::Close,
        Icon::Maximize,
        Icon::Minimize,
        Icon::Power,
        Icon::Search,
        Icon::Status(StatusMark::Bell),
        Icon::Status(StatusMark::Wireless),
        Icon::Status(StatusMark::Microphone),
        Icon::Program(ProgramMark::Terminal),
        Icon::Program(ProgramMark::Mutator),
        Icon::Check,
        Icon::Common(Common::Undo),
        Icon::Common(Common::Save),
        Icon::Common(Common::Command(CommandIcon::Settings)),
        Icon::Page(Page::Time),
    ] {
        for softening in [Softening::Sampled, Softening::Distance] {
            let designed = weight_of(&raster::member_mask(icon, &Style::ORIGINAL, 64, softening));
            let heavy = weight_of(&raster::member_mask(icon, &HEAVY, 64, softening));
            assert!(
                heavy > designed + designed / 5,
                "{icon:?} drawn twice as heavy lays down {heavy} against {designed}"
            );
        }
    }
}

#[test]
fn turning_the_corners_changes_the_marks_designed_round_and_the_marks_designed_square() {
    for (icon, style) in [
        // The bar's marks were designed round: square and cut pens change them.
        (Icon::Status(StatusMark::Bell), SQUARE),
        (Icon::Status(StatusMark::Bluetooth), CUT),
        (Icon::Status(StatusMark::Overflow), SQUARE),
        (Icon::Common(Common::Plus), SQUARE),
        (Icon::Common(Common::Grip), CUT),
        (Icon::Page(Page::Keyboard), SQUARE),
        // A title bar's were designed square: a round pen changes them.
        (Icon::Maximize, ROUND),
        (Icon::Minimize, ROUND),
        (Icon::Program(ProgramMark::Plain), CUT),
    ] {
        for softening in [Softening::Sampled, Softening::Distance] {
            let designed = raster::member_mask(icon, &Style::ORIGINAL, 64, softening);
            let turned = raster::member_mask(icon, &style, 64, softening);
            assert_ne!(designed, turned, "{icon:?} under {style:?}");
        }
    }
}

#[test]
fn outlining_hollows_the_solid_marks_and_leaves_the_lines_alone() {
    for icon in [
        Icon::Status(StatusMark::Speaker),
        Icon::Status(StatusMark::Dot),
        Icon::WarningBadge,
        Icon::Common(Common::TriangleUp),
        Icon::Common(Common::Command(CommandIcon::Stop)),
        Icon::Common(Common::Command(CommandIcon::Play)),
        Icon::ArrowRight,
        Icon::Dot,
        Icon::Program(ProgramMark::Plain),
    ] {
        for softening in [Softening::Sampled, Softening::Distance] {
            let designed = weight_of(&raster::member_mask(icon, &Style::ORIGINAL, 64, softening));
            let hollow = weight_of(&raster::member_mask(icon, &OUTLINED, 64, softening));
            assert!(
                hollow < designed,
                "{icon:?} outlined lays down {hollow} against {designed}"
            );
        }
    }
    // A mark made only of lines has nothing to hollow.
    for icon in [Icon::Close, Icon::Common(Common::Close)] {
        let designed = raster::member_mask(icon, &Style::ORIGINAL, 64, Softening::Distance);
        let hollow = raster::member_mask(icon, &OUTLINED, 64, Softening::Distance);
        assert_eq!(designed, hollow, "{icon:?}");
    }
}

#[test]
fn a_style_drawing_every_mark_as_designed_leaves_a_sketch_as_it_was_written() {
    let mut sketch = Sketch::under(Style::ORIGINAL);
    Common::Save.sketch(&mut sketch);
    assert!(matches!(sketch.styled(), std::borrow::Cow::Borrowed(_)));
    let mut cut = Sketch::under(CUT);
    Common::Save.sketch(&mut cut);
    assert!(matches!(cut.styled(), std::borrow::Cow::Owned(_)));
}

#[test]
fn every_picture_draws_something_and_none_of_it_reaches_its_own_edge() {
    // A picture covering nothing would be a blank button; one running to
    // its own edge would be cut by the button holding it.
    const SIDE: i32 = 40;
    let mut problems = Vec::new();
    for picture in Common::ALL {
        let mask = coverage(&picture, SIDE);
        let drawn = mask.iter().filter(|value| **value > 0).count();
        if drawn <= SIDE as usize {
            problems.push(format!("{picture:?} draws almost nothing ({drawn} pixels)"));
        }
        if drawn >= (SIDE * SIDE / 2) as usize {
            problems.push(format!("{picture:?} fills its square ({drawn} pixels)"));
        }
        if let Some((x, y)) = (0..SIDE)
            .flat_map(|along| [(along, 0), (along, SIDE - 1), (0, along), (SIDE - 1, along)])
            .find(|(x, y)| at(&mask, SIDE, *x, *y) != 0)
        {
            problems.push(format!("{picture:?} is clipped at {x},{y}"));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join(", "));
}

#[test]
fn no_two_pictures_are_the_same_picture() {
    let drawn: Vec<Vec<u8>> = Common::ALL
        .iter()
        .map(|picture| coverage(picture, 24))
        .collect();
    for (index, one) in drawn.iter().enumerate() {
        for (other, another) in drawn.iter().enumerate().skip(index + 1) {
            assert_ne!(
                one,
                another,
                "{:?} {:?}",
                Common::ALL[index],
                Common::ALL[other]
            );
        }
    }
}

fn turned(picture: Common, other: Common, side: i32, place: impl Fn(i32, i32) -> (i32, i32)) {
    let one = coverage(&picture, side);
    let two = coverage(&other, side);
    for y in 0..side {
        for x in 0..side {
            let (tx, ty) = place(x, y);
            let (here, there) = (at(&one, side, x, y), at(&two, side, tx, ty));
            assert!(
                here.abs_diff(there) <= 2,
                "{picture:?} at {x},{y} is {here}, {other:?} at {tx},{ty} is {there}"
            );
        }
    }
}

#[test]
fn the_chevrons_and_triangles_are_each_others_turns_and_reflections() {
    let side = 16;
    let last = side - 1;
    for (down, right, up, left) in [
        (
            Common::ChevronDown,
            Common::ChevronRight,
            Common::ChevronUp,
            Common::ChevronLeft,
        ),
        (
            Common::TriangleDown,
            Common::TriangleRight,
            Common::TriangleUp,
            Common::TriangleLeft,
        ),
    ] {
        turned(down, right, side, |x, y| (y, last - x));
        turned(down, up, side, |x, y| (x, last - y));
        turned(right, left, side, |x, y| (last - x, y));
    }
}

#[test]
fn undo_and_redo_are_one_drawing_and_its_mirror_image() {
    turned(Common::Undo, Common::Redo, 32, |x, y| (31 - x, y));
    turned(Common::Close, Common::Close, 18, |x, y| (17 - x, y));
    turned(Common::Close, Common::Close, 18, |x, y| (x, 17 - y));
}

#[test]
fn the_grip_is_three_rails_with_the_window_showing_between_them() {
    // Down the middle of the mark: ink, gap, ink, gap, ink. A grip whose
    // rails have run together is a smudge rather than something that says
    // "take hold of me", so the gaps are what this is about.
    for side in [12, 18, 24, 48] {
        let grip = coverage(&Common::Grip, side);
        let down: Vec<u8> = (0..side).map(|y| at(&grip, side, side / 2, y)).collect();
        let rails = down
            .windows(2)
            .filter(|pair| pair[0] < 128 && pair[1] >= 128)
            .count();
        assert_eq!(rails, 3, "at {side} pixels: {down:?}");
    }
}

#[test]
fn a_picture_drawn_larger_is_the_same_picture() {
    for picture in Common::ALL {
        let small = coverage(&picture, 16);
        let large = coverage(&picture, 64);
        for y in 0..16 {
            for x in 0..16 {
                if at(&small, 16, x, y) == 255 {
                    assert!(
                        at(&large, 64, x * 4 + 2, y * 4 + 2) > 250,
                        "{picture:?}'s ink at {x},{y} is ink at four times the size"
                    );
                }
            }
        }
    }
}

#[test]
fn every_page_mark_draws_something_of_its_own_clear_of_its_edge() {
    const SIDE: i32 = 40;
    let mut drawn: Vec<Vec<u8>> = Vec::new();
    for page in Page::ALL {
        for style in styles() {
            let mut sketch = Sketch::under(style);
            page.sketch(&mut sketch);
            let mask = sketch_mask(&sketch, SIDE);
            assert!(ink(&mask) > SIDE as usize, "{page:?} under {style:?}");
            assert!(
                ink(&mask) < (SIDE * SIDE * 2 / 3) as usize,
                "{page:?} under {style:?} fills its square"
            );
            if let Some((x, y)) = (0..SIDE)
                .flat_map(|along| [(along, 0), (along, SIDE - 1), (0, along), (SIDE - 1, along)])
                .find(|(x, y)| at(&mask, SIDE, *x, *y) != 0)
            {
                panic!("{page:?} under {style:?} is clipped at {x},{y}");
            }
        }
        let mask = coverage(&page, SIDE);
        assert!(!drawn.contains(&mask), "{page:?} looks like another page");
        drawn.push(mask);
    }
}

#[test]
fn an_outline_is_measured_by_a_signed_distance() {
    let triangle = [(0.0, 0.0), (1.0, 0.0), (0.5, 1.0)];
    assert!(outline_distance((0.5, 0.3), &triangle) < 0.0);
    assert!(outline_distance((0.5, -0.3), &triangle) > 0.0);
    assert!((outline_distance((0.5, -0.3), &triangle) - 0.3).abs() < 1e-9);
    assert!(outline_distance((0.05, 0.9), &triangle) > 0.0);
}

#[test]
fn measuring_only_what_a_part_can_reach_draws_what_measuring_everything_would() {
    // Exercises every shape kind—including arcs wrapping across 0 radians, ring holes, non-convex
    // fills, and cuts—requiring bounded-box rasterization to match full-square sampling
    // byte-for-byte.
    let mut sketch = Sketch::under(Style::ORIGINAL);
    sketch
        .ring((0.5, 0.5), 0.44, 0.07)
        .band((0.5, 0.5), 0.30, 5.5, 7.4, 0.08)
        .arc((0.3, 0.6), 0.12, 2.0, 4.5, 0.05)
        .stroke(&[(0.1, 0.1), (0.4, 0.25), (0.2, 0.45)], 0.04)
        .ellipse((0.65, 0.35), (0.2, 0.08), 0.03)
        .fill(&[
            (0.6, 0.6),
            (0.9, 0.62),
            (0.75, 0.7),
            (0.88, 0.9),
            (0.58, 0.85),
        ])
        .block((0.05, 0.75), (0.3, 0.95), 0.04)
        .disc((0.5, 0.5), 0.06)
        .cut(|sketch| {
            sketch.disc((0.72, 0.75), 0.06);
        });
    for side in [7, 24, 61, 128] {
        for (index, layer) in sketch.layers.iter().enumerate() {
            let culled = rasterized(&sketch, index, side);
            let span = f64::from(side);
            let everything: Vec<u8> = (0..side * side)
                .map(|pixel| {
                    let point = (
                        (f64::from(pixel % side) + 0.5) / span,
                        (f64::from(pixel / side) + 0.5) / span,
                    );
                    byte(edge_coverage(layer_distance(layer, point) * span))
                })
                .collect();
            assert_eq!(culled, everything, "at {side} pixels");
        }
    }
}

fn asked_about(draw: impl FnOnce()) -> u64 {
    ASKED.with(|asked| asked.set(0));
    draw();
    ASKED.with(std::cell::Cell::get)
}

#[test]
fn a_ring_measures_the_band_it_can_reach_rather_than_the_square_it_stands_in() {
    // The dial a 4K screen at twice the scale draws: the frame a stopwatch
    // was caught missing every one of.
    let mut ring = Sketch::under(Style::ORIGINAL);
    ring.ring((0.5, 0.5), 0.47, 0.04);
    let mut square = Sketch::under(Style::ORIGINAL);
    square.block((0.0, 0.0), (1.0, 1.0), 0.0);
    let whole = Pixels::new(0, 0, 400, 400);
    let frame = Frame::of(whole);
    let asked_ring = asked_about(|| raster_layer(&ring, 0, frame, whole, |_, _, _| {}));
    let asked_square = asked_about(|| raster_layer(&square, 0, frame, whole, |_, _, _| {}));
    assert!(asked_square >= 400 * 400);
    assert!(
        asked_square > asked_ring * 5,
        "the whole square is {asked_square} pixels and the ring asked about \
         {asked_ring}, which is not the saving a dial needs"
    );
    let corner = Pixels::new(0, 0, 80, 80);
    let asked_corner = asked_about(|| raster_layer(&ring, 0, frame, corner, |_, _, _| {}));
    assert!(
        asked_corner * 10 < asked_ring,
        "{asked_corner} of {asked_ring}"
    );
}
