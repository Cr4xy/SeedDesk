#[test]
fn the_arrow_edge_is_anti_aliased_and_stays_inside_its_box() {
    for scale_percent in scale_steps() {
        for growth in growth_steps() {
            let cursor = cursor_spans(scaled_grid(scale_percent), growth, PointerCursor::Default);
            let drawn = format!("at scale {scale_percent} grown {growth} steps");
            let overshoot = device_pixel_scene_units(1, scale_percent);
            let size = cursor_size(growth);
            let (left, top, right, bottom) =
                cursor_reach(PointerCursor::Default, scale_percent, growth);
            assert!(
                cursor.iter().any(|span| span.rgba[3] < 255),
                "a sloped arrow edge must carry partly covered pixels {drawn}"
            );
            assert!(
                cursor.iter().all(|span| span.rgba[3] > 0
                    && span.dx >= left
                    && span.dy >= top
                    && span.dx + span.width <= right
                    && span.dy + span.height <= bottom),
                "every span must be visible and inside the rasterized box {drawn}"
            );
            assert!(
                cursor.iter().all(|span| span.rgba[..3]
                    .iter()
                    .all(|channel| *channel <= span.rgba[3])),
                "a cursor span must be premultiplied, so no channel exceeds its alpha"
            );
            // Both colors have to survive the sampling as solid spans, or
            // the arrow is a silhouette in one of them with a fringe of the
            // other rather than a filled shape inside an outline.
            assert!(
                cursor.iter().any(|span| span.rgba == cursor_fill_rgba()),
                "the arrow must keep a solidly filled interior {drawn}"
            );
            assert!(
                cursor.iter().any(|span| span.rgba == cursor_outline_rgba()),
                "the arrow must keep a solid outline {drawn}"
            );
            // The outline is stroked around the tip, so it reaches back
            // past the hotspot on both axes; the fill's own tip sits on it.
            assert!(
                cursor.iter().map(|span| span.dx).min() < Some(0)
                    && cursor.iter().map(|span| span.dy).min() < Some(0),
                "the outline must reach past the tip {drawn}"
            );
            // The widest row reaches the base the silhouette is drawn to:
            // the polygon's own 12.6 pixels plus the outline stroked around
            // it, both grown by the size the arrow is drawn at.
            let widest = cursor
                .iter()
                .map(|span| span.dx + span.width)
                .max()
                .expect("the arrow has spans");
            let base = |pixels: f32| (pixels * size) as i32 * SCENE_UNITS_PER_PIXEL;
            assert!(
                (base(13.0)..=base(14.0) + overshoot).contains(&widest),
                "the arrow's base reached {widest} scene units {drawn}"
            );
        }
    }
}

fn every_drawn_cursor() -> Vec<PointerCursor> {
    PointerCursor::EVERY
        .iter()
        .copied()
        .filter(|cursor| *cursor != PointerCursor::Hidden)
        .collect()
}

#[test]
fn every_generation_cursor_is_drawn_in_the_pointers_own_hand() {
    for cursor in every_drawn_cursor() {
        for (scale_percent, growth) in [
            (MIN_DISPLAY_SCALE_PERCENT, 0),
            (MAX_DISPLAY_SCALE_PERCENT, CURSOR_SIZE_STEPS),
        ] {
            let spans = cursor_spans(scaled_grid(scale_percent), growth, cursor);
            let drawn = format!("{cursor:?} at scale {scale_percent} grown {growth} steps");
            if (scale_percent, growth) == (MAX_DISPLAY_SCALE_PERCENT, CURSOR_SIZE_STEPS) {
                // This is the largest sampling there is. Every smaller one
                // draws the same shape out of fewer device pixels, so this is
                // the most spans the cursor will ever cost.
                assert!(
                    spans.len() <= MAX_CURSOR_SPANS,
                    "{cursor:?} costs {} spans fully grown on the most scaled display, which the \
                     broker turns into that many render elements per frame — and refuses outright \
                     above {MAX_CURSOR_SPANS}, which would leave the desktop unable to draw at all",
                    spans.len()
                );
            }
            let (left, top, right, bottom) = cursor_reach(cursor, scale_percent, growth);
            assert!(!spans.is_empty(), "{drawn} must draw something");
            assert!(
                spans.iter().all(|span| span.rgba[3] > 0
                    && span.dx >= left
                    && span.dy >= top
                    && span.dx + span.width <= right
                    && span.dy + span.height <= bottom),
                "every span of {drawn} must be visible and inside its own reach"
            );
            // Every span must be premultiplied grey (fill, outline, or blend of the two,
            // r==g==b<=a), catching any cursor figure that introduces an unexpected color.
            assert!(
                spans.iter().all(|span| span.rgba[0] == span.rgba[1]
                    && span.rgba[1] == span.rgba[2]
                    && span.rgba[0] <= span.rgba[3]),
                "{drawn} must be drawn in the pointer's own two colours"
            );
            assert!(
                spans.iter().any(|span| span.rgba == cursor_fill_rgba()),
                "{drawn} must keep a solidly filled interior"
            );
            assert!(
                spans.iter().any(|span| span.rgba == cursor_outline_rgba()),
                "{drawn} must keep a solid outline around that fill"
            );
        }
    }
}

#[test]
fn a_hidden_pointer_is_one_span_nobody_can_see() {
    for scale_percent in scale_steps() {
        let spans = cursor_spans(scaled_grid(scale_percent), 0, PointerCursor::Hidden);
        assert_eq!(
            spans.len(),
            1,
            "hiding the pointer must still declare a cursor, because the broker refuses a \
             desktop that declares none"
        );
        let span = spans[0];
        assert!(
            span.rgba[3] == 1 && span.dx == 0 && span.dy == 0,
            "the hidden pointer must sit on its own hotspot at the lowest alpha there is, \
             not {span:?}"
        );
    }
}

#[test]
fn names_meaning_the_same_thing_share_one_drawing_and_the_rest_do_not() {
    let art = |cursor| cursor_spans(scaled_grid(MIN_DISPLAY_SCALE_PERCENT), 0, cursor);
    // Cursor aliases (such as Default/ClientSurface or opposing resize edges) intentionally share
    // one drawing per axis because both ends represent the same drag.
    for family in [
        vec![PointerCursor::Default, PointerCursor::ClientSurface],
        vec![
            PointerCursor::EResize,
            PointerCursor::WResize,
            PointerCursor::EwResize,
            PointerCursor::ColResize,
        ],
        vec![
            PointerCursor::NResize,
            PointerCursor::SResize,
            PointerCursor::NsResize,
            PointerCursor::RowResize,
        ],
        vec![
            PointerCursor::NwResize,
            PointerCursor::SeResize,
            PointerCursor::NwseResize,
        ],
        vec![
            PointerCursor::NeResize,
            PointerCursor::SwResize,
            PointerCursor::NeswResize,
        ],
        vec![
            PointerCursor::Move,
            PointerCursor::AllScroll,
            PointerCursor::AllResize,
        ],
        vec![PointerCursor::Help, PointerCursor::DndAsk],
    ] {
        let first = art(family[0]);
        for cursor in &family[1..] {
            assert_eq!(
                art(*cursor),
                first,
                "{cursor:?} and {:?} mean the same thing to a person and must be drawn alike",
                family[0]
            );
        }
    }
    let distinct = [
        PointerCursor::Default,
        PointerCursor::Pointer,
        PointerCursor::Grab,
        PointerCursor::Grabbing,
        PointerCursor::Text,
        PointerCursor::VerticalText,
        PointerCursor::Crosshair,
        PointerCursor::Cell,
        PointerCursor::EwResize,
        PointerCursor::NsResize,
        PointerCursor::NwseResize,
        PointerCursor::NeswResize,
        PointerCursor::Move,
        PointerCursor::Wait,
        PointerCursor::Progress,
        PointerCursor::Help,
        PointerCursor::Copy,
        PointerCursor::Alias,
        PointerCursor::ContextMenu,
        PointerCursor::NoDrop,
        PointerCursor::NotAllowed,
        PointerCursor::ZoomIn,
        PointerCursor::ZoomOut,
    ];
    for (index, cursor) in distinct.iter().enumerate() {
        for other in &distinct[index + 1..] {
            assert_ne!(
                art(*cursor),
                art(*other),
                "{cursor:?} and {other:?} must not be drawn alike"
            );
        }
    }
}

#[test]
fn the_desktop_draws_the_cursor_the_program_under_the_pointer_asked_for() {
    let before = click_focus_state();
    let mut asked = click_focus_state();
    asked.pointer_cursor = PointerCursor::Text;
    let asked = migrated_for_a_change(asked);
    let grid = OutputGrid::under(&asked, asked.pointer);
    assert_eq!(
        asked.appearance.cursor,
        cursor_spans(grid, cursor_growth(&asked), PointerCursor::Text),
        "the desktop must declare the drawing of the name it was handed"
    );
    assert_ne!(
        asked.appearance.cursor,
        cursor_spans(grid, cursor_growth(&asked), PointerCursor::Default),
        "a program asking for the text beam must not be answered with the arrow"
    );
    assert_eq!(
        asked.appearance.cursor_presentation,
        CursorPresentation::Generation,
        "a standard name remains generation-owned art"
    );
    // The broker owns what the client asked for, so a desktop that answers
    // it must hand the very same ask back.
    let mut expected = before.clone();
    expected.pointer_cursor = PointerCursor::Text;
    validate_migration(&expected, &asked)
        .expect("answering a named cursor must pass broker migration validation");
}

#[test]
fn the_desktop_selects_a_clients_generic_cursor_surface() {
    let before = click_focus_state();
    let mut asked = before.clone();
    asked.pointer_cursor = PointerCursor::ClientSurface;
    let asked = migrated_for_a_change(asked);
    assert_eq!(
        asked.appearance.cursor_presentation,
        CursorPresentation::ClientSurface,
        "the broker-owned surface must remain selectable without an application identity"
    );
    assert!(
        !asked.appearance.cursor.is_empty(),
        "a client surface that is late, empty, or unimportable still needs a visible fallback"
    );

    let mut expected = before;
    expected.pointer_cursor = PointerCursor::ClientSurface;
    validate_migration(&expected, &asked)
        .expect("selecting the current client's surface must pass broker migration validation");
}

#[test]
fn the_shells_own_pointer_affordances_outrank_what_a_program_asked_for() {
    let mut state = click_focus_state();
    state.pointer_cursor = PointerCursor::ClientSurface;
    // Onto the window's own resize border, which is the shell's to answer:
    // the press about to be made there resizes the window rather than
    // reaching the program's text.
    let state = motion_to(state, 398.0, 250.0);
    assert!(resize_zone_at(&state).is_some());
    let grid = OutputGrid::under(&state, state.pointer);
    assert_eq!(
        state.appearance.cursor,
        resize_dot_cursor(grid),
        "a pointer inside a resize band wears the shell's own affordance, whatever the \
         program underneath asked for"
    );
    assert_eq!(
        state.appearance.cursor_presentation,
        CursorPresentation::Generation,
        "a client surface must not cover the shell affordance that owns this pointer position"
    );
}

#[test]
fn a_named_cursor_grows_with_the_shake_exactly_as_the_arrow_does() {
    let grid = scaled_grid(MIN_DISPLAY_SCALE_PERCENT);
    for cursor in [PointerCursor::Text, PointerCursor::Pointer] {
        let resting = cursor_spans(grid, 0, cursor);
        let grown = cursor_spans(grid, CURSOR_SIZE_STEPS, cursor);
        assert!(
            grown.len() > resting.len(),
            "a pointer lost over a program that named {cursor:?} must be findable by \
             shaking it, exactly as one lost over the desktop is"
        );
    }
}

/// The color the cursor shows at one point on the scene grid, or nothing
/// where it draws nothing there. The spans are handed to the broker front
/// to back, so the first one covering a point is the one seen at it.
fn cursor_colour_at(cursor: &[CursorSpan], x: i32, y: i32) -> Option<[u8; 4]> {
    cursor
        .iter()
        .find(|span| {
            (span.dx..span.dx + span.width).contains(&x)
                && (span.dy..span.dy + span.height).contains(&y)
        })
        .map(|span| span.rgba)
}

/// Prints every cursor at resting size (# = solid fill, O = outline, shades = partial coverage) for
/// visual inspection before VM testing: cargo test -p seeddesk-desktop --bin seeddesk-desktop --
/// --ignored --nocapture cursor_gallery
#[test]
#[ignore = "prints the cursor gallery for a person to look at"]
fn cursor_gallery() {
    for &cursor in PointerCursor::EVERY {
        let figure = CursorFigure::new(cursor_ink(cursor));
        let (left, top, right, bottom) = figure.reach();
        let (l, t, r, b) = (
            left.floor() as i32,
            top.floor() as i32,
            right.ceil() as i32,
            bottom.ceil() as i32,
        );
        println!("--- {cursor:?} {}x{}", r - l, b - t);
        for y in t..b {
            let mut row = String::new();
            for x in l..r {
                let rgba = figure.pixel(x, y, 1.0);
                let (fill, alpha) = (255 - u32::from(rgba[0]), u32::from(rgba[3]));
                row.push(match (alpha, fill) {
                    (0, _) => ' ',
                    (a, f) if f * 255 / a.max(1) > 200 && a > 200 => '#',
                    (a, f) if f * 255 / a.max(1) > 100 => '*',
                    (a, _) if a > 200 => 'O',
                    (a, _) if a > 60 => 'o',
                    _ => '.',
                });
            }
            println!("{row}");
        }
    }
}

#[test]
fn every_crosshair_arm_shows_an_outline_of_its_own_around_its_fill() {
    let cursor = widget_crosshair_cursor();
    let arms: Vec<_> = cursor
        .iter()
        .filter(|span| span.rgba == cursor_fill_rgba())
        .collect();
    assert_eq!(arms.len(), 4, "the crosshair is drawn as four filled arms");
    // Half a logical pixel, which is how far out of an edge a probe has to
    // reach to be past it and how far in to be inside it.
    let step = SCENE_UNITS_PER_PIXEL / 2;
    for arm in arms {
        let (left, top) = (arm.dx, arm.dy);
        let (right, bottom) = (arm.dx + arm.width, arm.dy + arm.height);
        let drawn = format!("of the {}x{} arm at ({left}, {top})", arm.width, arm.height);
        // Walk both edges of the arm rather than probing one point of it,
        // so an outline that runs out partway along an arm — or one drawn
        // behind the fill, where nothing of it is ever seen — is caught.
        let ends = (top..bottom).step_by(step as usize).flat_map(|y| {
            [
                ((left + step, y), (left - step, y)),
                ((right - step, y), (right + step, y)),
            ]
        });
        let sides = (left..right).step_by(step as usize).flat_map(|x| {
            [
                ((x, top + step), (x, top - step)),
                ((x, bottom - step), (x, bottom + step)),
            ]
        });
        for (inside, outside) in ends.chain(sides) {
            assert_eq!(
                cursor_colour_at(&cursor, inside.0, inside.1),
                Some(cursor_fill_rgba()),
                "the fill must stand in front at {inside:?}, inside the edge {drawn}"
            );
            assert_eq!(
                cursor_colour_at(&cursor, outside.0, outside.1),
                Some(cursor_outline_rgba()),
                "the outline must show at {outside:?}, just outside the edge {drawn}"
            );
        }
    }
    // The hotspot is what the pointed pixel is read off, so the crosshair
    // keeps its own center clear: an arm's outline is grown outward, away
    // from it, rather than into the gap the four arms leave.
    for y in (-2 * SCENE_UNITS_PER_PIXEL..=2 * SCENE_UNITS_PER_PIXEL).step_by(step as usize) {
        for x in (-2 * SCENE_UNITS_PER_PIXEL..=2 * SCENE_UNITS_PER_PIXEL).step_by(step as usize) {
            assert_eq!(
                cursor_colour_at(&cursor, x, y),
                None,
                "the crosshair must draw nothing at ({x}, {y}), around its own hotspot"
            );
        }
    }
}

/// Must match CURSOR_TOP_ROW..=CURSOR_BOTTOM_ROW in tests/vm/vm_test.py (device pixels under
/// hotspot).
const MIRRORED_ARROW_ROWS: std::ops::RangeInclusive<i32> = 1..=11;

#[test]
fn the_arrow_under_its_tip_reads_the_same_however_large_it_is_drawn() {
    for growth in 0..=CURSOR_SIZE_STEPS {
        // The VM guest drives one unscaled display, so the size the arrow
        // is grown to is the whole of what it samples the shape at.
        let sampled = cursor_size(growth);
        let arrow = CursorFigure::new(cursor_ink(PointerCursor::Default));
        let drawn = format!("grown {growth} steps");
        for row in MIRRORED_ARROW_ROWS {
            assert_eq!(
                arrow.pixel(-1, row, sampled),
                cursor_outline_rgba(),
                "the outline column left of the fill must be solid on row {row} {drawn}"
            );
            for column in 0..row {
                assert_eq!(
                    arrow.pixel(column, row, sampled),
                    cursor_fill_rgba(),
                    "the fill must be solid at column {column} of row {row} {drawn}"
                );
            }
            assert_eq!(
                arrow.pixel(row + 1, row, sampled),
                cursor_outline_rgba(),
                "the outline must step right with the fill on row {row} {drawn}"
            );
        }
    }
}

/// Must match TEXT_BEAM_STEM_TOP and TEXT_BEAM_STEM_ROWS in tests/vm/vm_test.py (unscaled device
/// pixels around hotspot).
const MIRRORED_BEAM_ROWS: std::ops::Range<i32> = -5..5;

#[test]
fn the_text_beams_stem_reads_the_same_however_it_is_drawn() {
    let beam = CursorFigure::new(cursor_ink(PointerCursor::Text));
    for row in MIRRORED_BEAM_ROWS {
        // Checks the 4-column stem signature (outline, 2 fill, outline) used to identify the I-beam
        // in the VM layer so the widening arrow cursor cannot counterfeit it.
        for (column, colour, what) in [
            (-2, cursor_outline_rgba(), "the outline left of the stem"),
            (-1, cursor_fill_rgba(), "the stem's left column"),
            (0, cursor_fill_rgba(), "the stem's right column"),
            (1, cursor_outline_rgba(), "the outline right of the stem"),
        ] {
            assert_eq!(
                beam.pixel(column, row, 1.0),
                colour,
                "{what} must be solid on row {row} of the beam the VM layer mirrors"
            );
        }
    }
    // The serifs above and below are wider than the stem, so a mirror
    // stretched as far as them stops matching rather than quietly
    // matching something else.
    for row in [-9, -8, 7, 8] {
        assert_eq!(
            beam.pixel(-3, row, 1.0),
            cursor_fill_rgba(),
            "row {row} must be a serif rather than the stem the VM layer mirrors"
        );
    }
}

/// The solid rows the full VM layer mirrors from the pointing hand on its
/// unscaled display. Together, the raised finger and wide palm cannot be
/// mistaken for the arrow or a glyph in the client below it.
#[test]
fn the_pointing_hand_reads_the_way_the_vm_layer_finds_it() {
    let hand = CursorFigure::new(cursor_ink(PointerCursor::Pointer));
    let gray_outline = |pixel: [u8; 4]| {
        pixel[3] == 255
            && pixel[..3].iter().max().unwrap() - pixel[..3].iter().min().unwrap() <= 2
            && (170..=245).contains(&pixel[0])
    };
    let dark = |pixel: [u8; 4]| pixel[3] == 255 && pixel[..3].iter().all(|channel| *channel <= 35);
    for row in 1..=5 {
        assert!(gray_outline(hand.pixel(-2, row, 1.0)));
        assert!(dark(hand.pixel(-1, row, 1.0)));
        assert!(dark(hand.pixel(0, row, 1.0)));
        assert!(gray_outline(hand.pixel(1, row, 1.0)));
    }
    assert!(gray_outline(hand.pixel(-6, 12, 1.0)));
    for column in -5..=9 {
        assert!(
            dark(hand.pixel(column, 12, 1.0)),
            "the palm must be dark at column {column}"
        );
    }
    assert!(gray_outline(hand.pixel(10, 12, 1.0)));
}

/// How often the broker delivers pointer motion: once per turn of its event
/// loop, whatever the mouse reports at.
const MOTION_INTERVAL: f64 = 1.0 / 60.0;

fn shake_after(steps: &[Point]) -> f64 {
    shake_while(steps).last().copied().unwrap_or(0.0)
}

/// Folds motion steps through the real shake-detection function against a manually stepped clock,
/// returning the running shake measure after each step.
fn shake_while(steps: &[Point]) -> Vec<f64> {
    let started = seeddesk_core::clock::behaviour();
    let mut position = Point { x: 0.0, y: 0.0 };
    let mut record = PointerMotionRecord {
        at: started,
        position,
        travel: 0.0,
        drift: Point { x: 0.0, y: 0.0 },
    };
    steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            position = pt(position.x + step.x, position.y + step.y);
            let at = started + Duration::from_secs_f64((index + 1) as f64 * MOTION_INTERVAL);
            record = fold_pointer_motion(&record, position, at);
            measured_shake(&record, 1.0)
        })
        .collect()
}

fn carried(speed: f64, seconds: f64, towards: Point) -> Vec<Point> {
    let length = towards.x.hypot(towards.y);
    let step = speed * MOTION_INTERVAL / length;
    vec![pt(towards.x * step, towards.y * step); (seconds / MOTION_INTERVAL) as usize]
}

fn shaken(amplitude: f64, hertz: f64, seconds: f64) -> Vec<Point> {
    let stroke = |at: f64| amplitude * (std::f64::consts::TAU * hertz * at).sin();
    (0..(seconds / MOTION_INTERVAL) as usize)
        .map(|step| {
            let at = step as f64 * MOTION_INTERVAL;
            pt(stroke(at + MOTION_INTERVAL) - stroke(at), 0.0)
        })
        .collect()
}

#[test]
fn the_arrow_grows_from_its_resting_size_to_a_fully_grown_one() {
    assert_eq!(
        cursor_size(0),
        1.0,
        "an unmoved pointer wears the arrow the polygon describes"
    );
    assert_eq!(cursor_size(CURSOR_SIZE_STEPS), CURSOR_LIVELY_SIZE);
    assert_eq!(
        cursor_size(CURSOR_SIZE_STEPS + 1),
        CURSOR_LIVELY_SIZE,
        "a size a foreign generation left behind must be bounded, not believed"
    );
    for growth in 1..=CURSOR_SIZE_STEPS {
        assert!(
            cursor_size(growth) > cursor_size(growth - 1),
            "every step of the growth must draw a larger arrow than the one below it"
        );
    }
    assert_eq!(cursor_growth_for(0.0), 0);
    assert_eq!(cursor_growth_for(CURSOR_RESTING_SHAKE), 0);
    assert_eq!(cursor_growth_for(CURSOR_LIVELY_SHAKE), CURSOR_SIZE_STEPS);
    assert_eq!(
        cursor_growth_for(CURSOR_LIVELY_SHAKE * 100.0),
        CURSOR_SIZE_STEPS,
        "a pointer shaken as hard as a hand can is still only fully grown"
    );
}

#[test]
fn carrying_the_pointer_never_grows_the_arrow_however_fast_it_is_carried() {
    // Every one of these crosses the desktop, and the last crosses it in a
    // blink. A measure of speed would call all of them a shake; what makes
    // a shake is that the ground covered goes nowhere.
    for speed in [600.0, 1500.0, 4000.0, 20_000.0] {
        for towards in [
            Point { x: 1.0, y: 0.0 },
            Point { x: 0.0, y: -1.0 },
            Point { x: 3.0, y: 7.0 },
        ] {
            let carried = shake_while(&carried(speed, 2.0, towards));
            let grown = carried.iter().copied().map(cursor_growth_for).max();
            assert_eq!(
                grown,
                Some(0),
                "carrying the pointer at {speed} pixels a second towards \
                 ({}, {}) must leave the arrow alone",
                towards.x,
                towards.y
            );
        }
    }
    // A single direction reversal briefly scores as a shake at the turn, then drains back to zero
    // as straight motion continues.
    let there_and_back = [
        carried(1500.0, 1.0, Point { x: 1.0, y: 0.0 }),
        carried(1500.0, 1.0, Point { x: -1.0, y: 0.0 }),
    ]
    .concat();
    assert_eq!(
        cursor_growth_for(shake_after(&there_and_back)),
        0,
        "a pointer that turned once and carried on is being carried again"
    );
}

#[test]
fn a_hand_merely_fidgeting_with_the_pointer_leaves_the_arrow_alone() {
    // Small back-and-forth motions (fidgeting, slider drags, window nudges) yield a real non-zero
    // shake measure, so CURSOR_RESTING_SHAKE suppresses growth until an intentional shake.
    for (amplitude, hertz) in [(5.0, 3.0), (10.0, 4.0), (15.0, 5.0), (8.0, 8.0)] {
        let fidget = shake_while(&shaken(amplitude, hertz, 1.5));
        let grown = fidget.iter().copied().map(cursor_growth_for).max();
        assert_eq!(
            grown,
            Some(0),
            "worrying the pointer {amplitude} logical pixels either way, \
             {hertz} times a second, must leave the arrow alone"
        );
    }
    // Overcome, though, it is a threshold and not a wall the growth stands
    // up against: the first shake past it moves the arrow by a step rather
    // than starting it part-grown.
    assert_eq!(cursor_growth_for(CURSOR_RESTING_SHAKE), 0);
    assert!(
        cursor_growth_for(CURSOR_RESTING_SHAKE * 1.05) <= 1,
        "a shake barely past the threshold must not jump the arrow"
    );
}

#[test]
fn shaking_the_pointer_fills_the_growth_and_holds_it_through_the_turns() {
    // A hand shaking the pointer two hundred logical pixels either way, six
    // times a second: a shake meant as one, and one that stands still twice
    // per shake at the turns it reverses on.
    let growth: Vec<u32> = shake_while(&shaken(200.0, 6.0, 1.5))
        .into_iter()
        .map(cursor_growth_for)
        .collect();
    // The first strokes are the measure filling; what it settles into is
    // what the shake looks like.
    let settled = &growth[growth.len() / 3..];
    assert!(
        settled.contains(&CURSOR_SIZE_STEPS),
        "shaking the pointer must reach the fully grown arrow, not merely \
         approach it: {settled:?}"
    );
    assert!(
        settled
            .iter()
            .all(|growth| *growth * 2 >= CURSOR_SIZE_STEPS),
        "the arrow must stay grown through the turns of a shake: {settled:?}"
    );
    let gentle = cursor_growth_for(shake_after(&shaken(140.0, 4.0, 1.5)));
    assert!(
        (1..CURSOR_SIZE_STEPS).contains(&gentle),
        "a gentle shake must move the arrow without filling it: {gentle}"
    );
}

#[test]
fn a_pointer_put_down_shrinks_smoothly_rather_than_in_one_step() {
    let shaken = shake_after(&shaken(200.0, 6.0, 1.5));
    assert_eq!(cursor_growth_for(shaken), CURSOR_SIZE_STEPS);
    // The sizes the arrow is drawn at while nothing moves it, one per wake
    // the desktop asks for. An animation is what these have to be: every
    // step of the growth on the way down, and no jump between two of them.
    let animation_step = CURSOR_ANIMATION_MICROS as f64 / 1e6;
    let settling: Vec<u32> = (0..wakes_home_from(shaken))
        .map(|wake| {
            let elapsed = wake as f64 * animation_step;
            cursor_growth_for(shaken * pointer_measure_decay(elapsed))
        })
        .collect();
    assert!(
        settling.windows(2).all(|pair| pair[0] - pair[1] <= 1),
        "no wake may drop the arrow by more than one step: {settling:?}"
    );
    assert!(
        settling.len() >= CURSOR_SIZE_STEPS as usize,
        "an arrow that falls a step at a time from the top passes through \
         every one of them: {settling:?}"
    );
    // Long enough to be seen happening, short enough not to be waited for.
    let seen = settling.len() as f64 * animation_step;
    assert!(
        (0.2..=0.6).contains(&seen),
        "the arrow took {seen} seconds to shrink"
    );
    // And it is home well inside the second the wall-clock tick would have
    // taken to do it in one step.
    assert_eq!(
        cursor_growth_for(shaken * pointer_measure_decay(1.0)),
        0,
        "a second of standing still must leave the arrow at its resting size"
    );
}

fn wakes_home_from(shake: f64) -> usize {
    let animation_step = CURSOR_ANIMATION_MICROS as f64 / 1e6;
    (0..)
        .map(|wake| {
            let elapsed = f64::from(wake) * animation_step;
            cursor_growth_for(shake * pointer_measure_decay(elapsed))
        })
        .take_while(|growth| *growth > 0)
        .count()
}

#[test]
fn however_hard_the_pointer_is_shaken_the_arrow_starts_back_at_once() {
    // Without capping the shake measure, a vigorous shake would have to decay all the way back into
    // the growth range and stall at full size for nearly a second before shrinking.
    let hardest = shake_after(&shaken(1200.0, 8.0, 1.5));
    let barely = shake_after(&shaken(200.0, 6.0, 1.5));
    assert_eq!(cursor_growth_for(hardest), CURSOR_SIZE_STEPS);
    assert_eq!(cursor_growth_for(barely), CURSOR_SIZE_STEPS);
    assert_eq!(
        wakes_home_from(hardest),
        wakes_home_from(barely),
        "the way home must be the same length from every shake that filled \
         the growth"
    );
    // Held by its size and never by its shape: a carry the cap touched is
    // still a carry.
    let flung = shake_after(&carried(20_000.0, 1.0, Point { x: 1.0, y: 0.0 }));
    assert_eq!(cursor_growth_for(flung), 0);
}

#[test]
fn the_arrows_pace_holds_whatever_the_growth_is_tuned_to() {
    // CURSOR_ANIMATION_MICROS, CURSOR_SHAKE_HALF_LIFE, CURSOR_LIVELY_SHAKE, CURSOR_RESTING_SHAKE,
    // and CURSOR_SIZE_STEPS are coupled: retuning any one without keeping steps_per_wake <= 1
    // causes the shrink animation to skip steps.
    let per_wake = CURSOR_ANIMATION_MICROS as f64 / 1e6 / CURSOR_SHAKE_HALF_LIFE;
    let whole_growth = (CURSOR_LIVELY_SHAKE / CURSOR_RESTING_SHAKE).log2();
    let steps_per_wake = f64::from(CURSOR_SIZE_STEPS) * per_wake / whole_growth;
    assert!(
        steps_per_wake <= 1.0,
        "a wake moves the arrow {steps_per_wake} steps, so it is drawn at \
         fewer sizes than it has"
    );
}

#[test]
fn a_position_that_is_not_a_number_leaves_no_measure_behind() {
    let unmeasurable = |travel: f64, drift: f64| PointerMotionRecord {
        at: seeddesk_core::clock::behaviour(),
        position: Point { x: 0.0, y: 0.0 },
        travel,
        drift: Point { x: drift, y: 0.0 },
    };
    assert_eq!(measured_shake(&unmeasurable(f64::NAN, 0.0), 1.0), 0.0);
    assert_eq!(measured_shake(&unmeasurable(0.0, f64::NAN), 1.0), 0.0);
    assert_eq!(measured_shake(&unmeasurable(1000.0, 0.0), f64::NAN), 0.0);
    // The drift can never exceed the travel it is measured from, but a
    // rounded hypotenuse must never read as a shake going backwards either.
    assert_eq!(measured_shake(&unmeasurable(10.0, 12.0), 1.0), 0.0);

    // A NaN motion must not permanently poison the shake measure; subsequent valid motions must
    // immediately become measurable again.
    let started = seeddesk_core::clock::behaviour();
    let nowhere = pt(f64::NAN, 0.0);
    let poisoned = fold_pointer_motion(&unmeasurable(0.0, 0.0), nowhere, started);
    assert_eq!(measured_shake(&poisoned, 1.0), 0.0);
    let recovered = fold_pointer_motion(
        &poisoned,
        Point { x: 400.0, y: 0.0 },
        started + Duration::from_secs_f64(MOTION_INTERVAL),
    );
    assert!(
        measured_shake(&recovered, 1.0).is_finite(),
        "a measurable motion after an unmeasurable one must measure"
    );
}

#[test]
fn shaking_the_pointer_grows_the_arrow_the_desktop_hands_the_broker() {
    forget_pointer_motion();
    fix_pointer_clock(seeddesk_core::clock::behaviour());
    let before = click_focus_state();
    let mut state = click_focus_state();
    // Sweeps across x=60..740 at y=480, staying clear of window borders whose resize affordance
    // would override the arrow cursor.
    for stroke in 0..5 {
        state = motion_to(state, if stroke % 2 == 0 { 60.0 } else { 740.0 }, 480.0);
    }
    let grid = OutputGrid::under(&state, state.pointer);
    let resting = cursor_spans(grid, 0, PointerCursor::Default);
    assert_eq!(cursor_growth(&state), CURSOR_SIZE_STEPS);
    assert_eq!(
        state.appearance.cursor,
        cursor_spans(grid, CURSOR_SIZE_STEPS, PointerCursor::Default),
        "the state must carry the grown arrow, not merely the size of one"
    );
    assert!(
        state.appearance.cursor.len() > resting.len(),
        "a grown arrow is drawn out of more of the display than a resting one"
    );
    assert_eq!(
        state.wake_after_micros,
        Some(CURSOR_ANIMATION_MICROS),
        "a grown arrow has somewhere left to go, so the desktop must ask to \
         be handed back to carry it there"
    );
    validate_migration(&before, &state)
        .expect("a grown arrow must pass broker migration validation");

    // A key pressed mid-shake composes a desktop too, and the broker holds
    // the wake-up of whatever state it was last handed: one that forgot to
    // ask again would strand the arrow at the size it had.
    let pressed = press_key(state.clone(), MOD_NONE, SPACE_EVDEV_CODE).0;
    assert_eq!(pressed.wake_after_micros, Some(CURSOR_ANIMATION_MICROS));

    forget_pointer_motion();
    let state = drag_event(
        state,
        DesktopEvent::Wake {
            elapsed_micros: CURSOR_ANIMATION_MICROS,
        },
    );
    assert_eq!(cursor_growth(&state), 0);
    assert_eq!(state.appearance.cursor, resting);
    assert_eq!(
        state.wake_after_micros, None,
        "an arrow at rest must leave the desktop as quiet as it found it"
    );
}

/// Samples the continuous broker render-scale range in 25% steps so shell art bounds are verified
/// across scales without iterating every whole percent.
const SCALE_SAMPLE_STEP: usize = 25;

fn scale_steps() -> Vec<u32> {
    (MIN_DISPLAY_SCALE_PERCENT..=MAX_DISPLAY_SCALE_PERCENT)
        .step_by(SCALE_SAMPLE_STEP)
        .collect()
}

fn growth_steps() -> Vec<u32> {
    vec![0, CURSOR_SIZE_STEPS / 2, CURSOR_SIZE_STEPS]
}

fn scaled_grid(scale_percent: u32) -> OutputGrid {
    OutputGrid {
        output: rect(0, 0, 1920, 1080),
        scale_percent,
    }
}

#[test]
fn the_cursor_and_resize_arrows_stay_small_enough_to_draw_every_frame() {
    for scale_percent in scale_steps() {
        // Every size, not a spread of them: the whole growth is walked
        // through on the way up and back down, and the largest arrow a
        // scaled display draws is the one this bound is really about.
        for growth in 0..=CURSOR_SIZE_STEPS {
            let spans = cursor_spans(scaled_grid(scale_percent), growth, PointerCursor::Default);
            assert!(
                spans.len() <= MAX_CURSOR_SPANS,
                "the arrow costs {} spans at scale {scale_percent} grown {growth} steps, \
                 which the broker turns into that many render elements per frame",
                spans.len()
            );
        }
    }
    for edges in [
        edges(Some(HorizontalResizeEdge::Left), None),
        edges(None, Some(VerticalResizeEdge::Top)),
        edges(
            Some(HorizontalResizeEdge::Left),
            Some(VerticalResizeEdge::Top),
        ),
        edges(
            Some(HorizontalResizeEdge::Right),
            Some(VerticalResizeEdge::Top),
        ),
    ] {
        for scale_percent in scale_steps() {
            let runs = resize_icon_runs(edges, scale_percent);
            assert!(
                !runs.is_empty() && runs.len() <= 4096,
                "{edges:?} rasterized to {} scene elements at scale {scale_percent}",
                runs.len()
            );
            assert!(
                runs.iter().any(|run| run.sample < 255),
                "{edges:?} must anti-alias its sloped edges at scale {scale_percent}"
            );
            assert!(
                runs.iter().all(|run| run.sample > 0),
                "{edges:?} must not emit fully transparent elements"
            );
        }
    }
}

fn adopt_pointer_theme(
    edit: impl FnOnce(
        &mut seeddesk_ui::appearance::Snapshot,
        &mut seeddesk_ui::appearance::theme::Theme,
    ),
) -> impl Drop {
    struct Restore(seeddesk_ui::appearance::Snapshot);
    impl Drop for Restore {
        fn drop(&mut self) {
            seeddesk_ui::appearance::adopt(self.0.clone());
        }
    }
    let restore = Restore(seeddesk_ui::appearance::current());
    let mut theme = seeddesk_ui::appearance::theme::Theme::original();
    let mut snapshot = seeddesk_ui::appearance::Snapshot::default();
    edit(&mut snapshot, &mut theme);
    theme
        .icons
        .validate()
        .expect("test pointer theme must validate");
    snapshot.theme = Some(std::sync::Arc::new(
        seeddesk_ui::appearance::theme::Published {
            accent: snapshot.preferences.accent,
            theme,
        },
    ));
    seeddesk_ui::appearance::adopt(snapshot);
    restore
}

fn ink_signature(ink: &[CursorInk]) -> Vec<(InkShape, bool)> {
    ink.iter()
        .map(|piece| (piece.shape.clone(), piece.cut))
        .collect()
}

#[test]
fn custom_cursor_pack_composes_badges_rotations_fallbacks_and_invalidates_wayland_cache() {
    use seeddesk_ui::appearance::theme::icons::CursorPack;

    let pack_a: CursorPack = serde_json::from_str(
        r#"{
            "line_style": "cut",
            "roles": {
                "arrow": {
                    "shapes": [
                        { "kind": "path", "d": "M 0 0 L 13 13 L 6 12 L 0 19 Z" }
                    ]
                },
                "text": {
                    "shapes": [
                        { "kind": "polygon", "points": [[-1.5, -8.0], [1.5, -8.0], [1.5, 8.0], [-1.5, 8.0]] }
                    ]
                },
                "double_arrow": {
                    "shapes": [
                        { "kind": "polygon", "points": [[-10.0, 0.0], [-5.0, -4.0], [-5.0, -1.5], [5.0, -1.5], [5.0, -4.0], [10.0, 0.0], [5.0, 4.0], [5.0, 1.5], [-5.0, 1.5], [-5.0, 4.0]] },
                        { "kind": "polygon", "points": [[-3.0, -0.6], [3.0, -0.6], [3.0, 0.6], [-3.0, 0.6]], "cut": true }
                    ]
                }
            }
        }"#,
    )
    .expect("pack A parses");
    let pack_b: CursorPack = serde_json::from_str(
        r#"{
            "line_style": "round",
            "roles": {
                "arrow": {
                    "shapes": [
                        { "kind": "path", "d": "M 0 0 L 15 10 L 6 11 L 0 20 Z" }
                    ]
                },
                "help": {
                    "shapes": [
                        { "kind": "circle", "center": [3.0, 3.0], "radius": 5.0 }
                    ]
                }
            }
        }"#,
    )
    .expect("pack B parses");
    pack_a.validate().expect("pack A validates");
    pack_b.validate().expect("pack B validates");

    // 1. VerticalText auto-rotates custom Text 90 deg.
    let expected_vtext = placed_ink(
        &cursor_ink_for_pack(PointerCursor::Text, &pack_a),
        1.0,
        CURSOR_QUARTER_TURN,
        (0.0, 0.0),
    );
    assert_eq!(
        ink_signature(&cursor_ink_for_pack(PointerCursor::VerticalText, &pack_a)),
        ink_signature(&expected_vtext)
    );

    // 2. Action badge cursors compose custom arrow with standard badges unless overridden.
    let custom_arrow = cursor_ink_for_pack(PointerCursor::Default, &pack_a);
    for badged in [
        PointerCursor::Progress,
        PointerCursor::Help,
        PointerCursor::DndAsk,
        PointerCursor::Copy,
        PointerCursor::Alias,
        PointerCursor::ContextMenu,
        PointerCursor::NoDrop,
    ] {
        let ink = cursor_ink_for_pack(badged, &pack_a);
        assert!(
            ink.len() > custom_arrow.len(),
            "{badged:?} must add its badge"
        );
        assert_eq!(
            ink_signature(&ink[..custom_arrow.len()]),
            ink_signature(&custom_arrow),
            "{badged:?} must start with the custom arrow"
        );
    }
    // Explicit `help` override in pack B replaces badge composition.
    let explicit_help = cursor_ink_for_pack(PointerCursor::Help, &pack_b);
    assert_eq!(explicit_help.len(), 1);
    assert!(matches!(explicit_help[0].shape, InkShape::Disc { .. }));

    // 3. Asymmetric cut in double_arrow emits BOTH 0 deg and 90 deg cuts in Move.
    let move_ink = cursor_ink_for_pack(PointerCursor::Move, &pack_a);
    let cut_count = move_ink.iter().filter(|piece| piece.cut).count();
    assert_eq!(
        cut_count, 2,
        "asymmetric double_arrow cut must cross in Move"
    );

    // 4. Unoverridden roles fall back to standard with line_style applied.
    assert_eq!(
        ink_signature(&cursor_ink_for_pack(PointerCursor::Pointer, &pack_a)),
        ink_signature(&cursor_ink_for_pack(
            PointerCursor::Pointer,
            &angular_cursor_pack()
        )),
        "unoverridden role in cut pack falls back to cut-styled standard"
    );
    assert_eq!(
        ink_signature(&cursor_ink_for_pack(PointerCursor::Pointer, &pack_b)),
        ink_signature(&cursor_ink_in(
            PointerCursor::Pointer,
            PointerShapes::Standard
        )),
        "unoverridden role in round pack falls back to standard"
    );

    // 5. Wayland cursor_art cache switches cleanly across Standard -> Pack A -> Pack B -> Standard.
    let grid = scaled_grid(100);
    let standard_spans = cursor_spans(grid, 0, PointerCursor::Default);
    let spans_a = {
        let _guard = adopt_pointer_theme(|_, theme| {
            theme.icons.pointer.pack = Some(pack_a.clone());
        });
        cursor_spans(grid, 0, PointerCursor::Default)
    };
    let spans_b = {
        let _guard = adopt_pointer_theme(|_, theme| {
            theme.icons.pointer.pack = Some(pack_b.clone());
        });
        cursor_spans(grid, 0, PointerCursor::Default)
    };
    let restored_standard = cursor_spans(grid, 0, PointerCursor::Default);
    assert_ne!(spans_a, standard_spans);
    assert_ne!(spans_b, standard_spans);
    assert_ne!(spans_a, spans_b);
    assert_eq!(restored_standard, standard_spans);
}

#[test]
fn custom_cursor_pack_preserves_visibility_and_contrast_under_high_contrast() {
    let pack = cathedral_cursor_pack();
    let grid = scaled_grid(100);

    // Even when a theme requests a zero outline in normal mode, enabling High Contrast enforces
    // at least the standard visible outline so fill + outline contrast survives on any background.
    let look_normal = {
        let _guard = adopt_pointer_theme(|snapshot, theme| {
            snapshot.preferences.high_contrast = false;
            theme.icons.pointer.outline = 0.0;
            theme.icons.pointer.pack = Some(pack.clone());
        });
        assert_eq!(cursor_outline(), 0.0);
        PointerLook::current()
    };

    let _guard = adopt_pointer_theme(|snapshot, theme| {
        snapshot.preferences.high_contrast = true;
        theme.icons.pointer.outline = 0.0;
        theme.icons.pointer.pack = Some(pack.clone());
    });
    let look_hc = PointerLook::current();
    assert!(
        look_hc.outline() >= seeddesk_ui::appearance::theme::icons::Pointer::ORIGINAL.outline,
        "High Contrast must keep a visible cursor outline (got {})",
        look_hc.outline()
    );
    assert_ne!(
        look_hc, look_normal,
        "High Contrast outline floor must produce a distinct PointerLook cache key"
    );

    let fill = cursor_fill_rgba();
    let outline = cursor_outline_rgba();
    for cursor in every_drawn_cursor() {
        let spans = cursor_spans(grid, 0, cursor);
        assert!(
            !spans.is_empty(),
            "{cursor:?} must draw under High Contrast"
        );
        assert!(
            spans.iter().any(|span| span.rgba == fill),
            "{cursor:?} must keep solid fill pixels under High Contrast"
        );
        assert!(
            spans.iter().any(|span| span.rgba == outline),
            "{cursor:?} must keep solid contrasting outline pixels under High Contrast"
        );
    }
}

#[test]
fn hostile_zigzag_and_wide_pack_at_max_scale_never_refuse_broker_migration() {
    use seeddesk_ui::appearance::theme::icons::{
        CursorDrawing, CursorLineStyle, CursorPack, CursorRole, CursorShape,
    };
    use seeddesk_ui::appearance::CursorSize;

    // 1. Valid multi-bar slanted grating pack that passes CursorPack validation (20 vertices,
    // 23.7 x 24.5 px with outline, bar 2 covering (0, 0) hotspot, clear of badge core), yet its
    // 3.3 px gaps keep outlines separated so 400% display scale x 300% cursor size x 3x shake
    // generates >> MAX_CURSOR_SPANS (8192) raw spans and exercises cursor_art's runtime fallback.
    let slanted_bars: Vec<CursorShape> = (0..5)
        .map(|index| {
            let x0 = -10.0 + index as f32 * 4.5;
            CursorShape::Polygon {
                points: vec![
                    [x0, 0.0],
                    [x0 + 1.2, 0.0],
                    [x0 + 3.2, 22.0],
                    [x0 + 2.0, 22.0],
                ],
                cut: false,
            }
        })
        .collect();
    let zigzag_pack = CursorPack {
        line_style: CursorLineStyle::Round,
        roles: std::collections::BTreeMap::from([(
            CursorRole::Arrow,
            CursorDrawing {
                hotspot: [0.0, 0.0],
                shapes: slanted_bars,
            },
        )]),
    };
    zigzag_pack
        .validate_with_outline(1.25)
        .expect("slanted grating pack within 28x28 bounds validates");

    let max_grid = scaled_grid(MAX_DISPLAY_SCALE_PERCENT);
    {
        let _guard = adopt_pointer_theme(|snapshot, theme| {
            snapshot.preferences.cursor_size =
                CursorSize::from_percent(CursorSize::MAXIMUM_PERCENT);
            theme.icons.pointer.pack = Some(zigzag_pack.clone());
        });
        let raw_sampled = cursor_sampling(MAX_DISPLAY_SCALE_PERCENT, CURSOR_SIZE_STEPS);
        let raw_spans = cursor_spans_of(
            &ink_runs_in(
                cursor_ink_for_pack(PointerCursor::Default, &zigzag_pack),
                raw_sampled,
                PointerLook::current(),
            ),
            MAX_DISPLAY_SCALE_PERCENT,
        );
        assert!(
            !cursor_spans_valid_for_broker(&raw_spans),
            "hostile zigzag must actually exceed broker limits ({} spans) to test runtime fallback",
            raw_spans.len()
        );

        let safe_spans = cursor_spans(max_grid, CURSOR_SIZE_STEPS, PointerCursor::Default);
        assert!(
            cursor_spans_valid_for_broker(&safe_spans),
            "cursor_art must fall back cleanly to broker-valid spans ({} spans)",
            safe_spans.len()
        );
        let before = click_focus_state();
        let mut after = before.clone();
        after.appearance.cursor = safe_spans;
        validate_migration(&before, &after)
            .expect("runtime fallback spans must pass broker migration validation");
    }

    // 2. Unvalidated wide-bar pack injected directly (bypassing parse validation) still falls
    // back cleanly when span width exceeds MAX_CURSOR_EXTENT (256 logical px) at 9x scale.
    let wide_bar_pack = CursorPack {
        line_style: CursorLineStyle::Round,
        roles: std::collections::BTreeMap::from([(
            CursorRole::Arrow,
            CursorDrawing {
                hotspot: [0.0, 0.0],
                shapes: vec![CursorShape::Polygon {
                    points: vec![[-25.0, -2.0], [25.0, -2.0], [25.0, 2.0], [-25.0, 2.0]],
                    cut: false,
                }],
            },
        )]),
    };
    assert!(
        wide_bar_pack.validate().is_err(),
        "50 px wide bar must be rejected at validation too"
    );
    struct Restore(seeddesk_ui::appearance::Snapshot);
    impl Drop for Restore {
        fn drop(&mut self) {
            seeddesk_ui::appearance::adopt(self.0.clone());
        }
    }
    let _restore = Restore(seeddesk_ui::appearance::current());
    let mut theme = seeddesk_ui::appearance::theme::Theme::original();
    theme.icons.pointer.pack = Some(wide_bar_pack);
    let mut snapshot = seeddesk_ui::appearance::Snapshot::default();
    snapshot.preferences.cursor_size = CursorSize::from_percent(CursorSize::MAXIMUM_PERCENT);
    snapshot.theme = Some(std::sync::Arc::new(
        seeddesk_ui::appearance::theme::Published {
            accent: snapshot.preferences.accent,
            theme,
        },
    ));
    seeddesk_ui::appearance::adopt(snapshot);

    let safe_wide_spans = cursor_spans(max_grid, CURSOR_SIZE_STEPS, PointerCursor::Default);
    assert!(cursor_spans_valid_for_broker(&safe_wide_spans));
    let before = click_focus_state();
    let mut after = before.clone();
    after.appearance.cursor = safe_wide_spans;
    validate_migration(&before, &after)
        .expect("wide-bar runtime fallback must pass broker migration validation");
}
