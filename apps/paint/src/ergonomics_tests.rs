//! How Paint is drawn with and looked at: held keys, the pen's button, what follows the pointer,
//! and the controls beside the picture, all through the real window.
use super::tests::{app, click, key, press_at, release_at};
use super::*;
use crate::test_support::{at, moved, named, open_window, tablet_event, AppearanceGuard, RED};
use crate::view::{self, PICTURE_VIEW};
use crate::Paint;
use seeddesk_app_window::shell::test::{TestWindow, ALT, CTRL, NONE, SHIFT};
use seeddesk_app_window::shell::{
    Keysym, TabletToolEventKind as Pen, TabletToolId, TabletToolType, BTN_MIDDLE,
};

const SPACE: Keysym = Keysym::space;
const STYLUS2: u32 = 332;

fn held(shift: bool, alt: bool) -> TextFieldModifiers {
    TextFieldModifiers {
        shift,
        alt,
        ..TextFieldModifiers::default()
    }
}

fn go(window: &mut TestWindow<Paint>, x: i32, y: i32) {
    let (x, y) = at(&window.app, x, y);
    window.move_to(x, y);
}

/// Pull the tool in hand from one picture pixel to another and hold it there.
fn pull(window: &mut TestWindow<Paint>, from: (i32, i32), to: (i32, i32)) {
    go(window, from.0, from.1);
    window.press(BTN_LEFT);
    go(window, to.0, to.1);
}

fn window_with(tool: Tool) -> TestWindow<Paint> {
    let mut window = open_window();
    window.with(|paint, desk| {
        paint.app.choose_tool(tool);
        paint.app.settings.size = 1;
        desk.redraw(paint.window);
    });
    window
}

fn shape_end(window: &TestWindow<Paint>) -> (i32, i32) {
    match window.app.drag {
        Some(Drag::Shape { end, .. }) => end,
        _ => panic!("nothing is being pulled out"),
    }
}

#[test]
fn shift_holds_a_line_to_every_fifteen_degrees() {
    let start = (400, 300);
    for (to, degrees) in [
        ((560, 304), 0.0),
        ((560, 340), 15.0),
        ((560, 395), 30.0),
        ((500, 395), 45.0),
        ((404, 420), 90.0),
        ((300, 290), 180.0),
        ((500, 205), -45.0),
    ] {
        let mut window = window_with(Tool::Line);
        pull(&mut window, start, to);
        assert_eq!(shape_end(&window), to, "free until Shift is held");
        // It follows the key at once, without the pointer moving.
        window.hold(SHIFT);
        let end = shape_end(&window);
        let (dx, dy) = (f64::from(end.0 - start.0), f64::from(end.1 - start.1));
        let turned = (dy.atan2(dx).to_degrees() - degrees).abs();
        let rounding = (1.0 / dx.hypot(dy)).atan().to_degrees();
        assert!(turned <= rounding, "{to:?} went to {end:?}, {turned} off");
        window.release(BTN_LEFT);
        assert!(window.app.can_undo());
        assert_eq!(window.app.image.pixel(end.0, end.1), 0xff00_0000);
        window.hold(NONE);
    }
    let mut window = window_with(Tool::Line);
    pull(&mut window, start, (500, 395));
    window.hold(SHIFT);
    let end = shape_end(&window);
    assert_eq!(
        end.0 - start.0,
        end.1 - start.1,
        "half a right angle exactly"
    );
    window.hold(NONE);
    assert_eq!(shape_end(&window), (500, 395), "and free again without it");
}

#[test]
fn shift_holds_boxes_square_whichever_way_they_are_pulled() {
    let start = (400, 300);
    for tool in [Tool::Rectangle, Tool::Ellipse, Tool::Star, Tool::Glow] {
        for (to, end) in [
            ((480, 310), (480, 380)),
            ((330, 310), (330, 370)),
            ((390, 250), (350, 250)),
            ((420, 220), (480, 220)),
        ] {
            let mut window = window_with(tool);
            window.hold(SHIFT);
            pull(&mut window, start, to);
            assert_eq!(shape_end(&window), end, "{tool:?} to {to:?}");
        }
    }
    let mut window = window_with(Tool::Select);
    pull(&mut window, (400, 300), (450, 310));
    assert_eq!(window.app.selection, Some(Rect::new(400, 300, 51, 11)));
    window.hold(SHIFT);
    assert_eq!(window.app.selection, Some(Rect::new(400, 300, 51, 51)));
    window.release(BTN_LEFT);
    assert_eq!(window.app.selection, Some(Rect::new(400, 300, 51, 51)));
    // Pulled against an edge it stays a square as large as the edge leaves room for.
    pull(&mut window, (700, 580), (790, 590));
    assert_eq!(window.app.selection, Some(Rect::new(700, 580, 20, 20)));
}

#[test]
fn shift_holds_a_polygons_next_side_and_the_corner_it_ends_in() {
    let mut window = window_with(Tool::Polygon);
    go(&mut window, 100, 100);
    window.press(BTN_LEFT).release(BTN_LEFT).hold(SHIFT);
    go(&mut window, 200, 104);
    assert_eq!(window.app.image.pixel(150, 100), 0xff00_0000, "level");
    assert_eq!(window.app.image.pixel(150, 102), image::WHITE);
    window.press(BTN_LEFT).release(BTN_LEFT);
    let corners = window.app.polygon.as_ref().unwrap().corners.clone();
    assert_eq!(corners, [(100, 100), (200, 100)]);
}

#[test]
fn shift_holds_a_gradient_to_the_same_angles() {
    let mut app = app();
    app.choose_tool(Tool::Gradient);
    app.settings.colour = RED;
    app.set_modifiers(held(true, false));
    let (from, to) = (at(&app, 100, 300), at(&app, 700, 340));
    press_at(&mut app, from);
    release_at(&mut app, to);
    app.tick(0);
    assert_ne!(app.image.pixel(150, 300), app.image.pixel(650, 300));
    for x in [150, 400, 650] {
        assert_eq!(
            app.image.pixel(x, 5),
            app.image.pixel(x, 595),
            "it changes only from left to right"
        );
    }
}

#[test]
fn shift_turns_about_which_handles_keep_a_pieces_proportions() {
    let from = Rect::new(100, 100, 80, 40);
    let pulled = |handle, by, shift| pulled_piece(handle, from, by, shift);
    assert_eq!(
        pulled(Handle::BottomRight, (40.0, 20.0), false),
        Rect::new(100, 100, 120, 60)
    );
    assert_eq!(
        pulled(Handle::BottomRight, (40.0, 0.0), true),
        Rect::new(100, 100, 120, 40),
        "a corner pulls each way by itself"
    );
    assert_eq!(
        pulled(Handle::TopLeft, (20.0, -10.0), true),
        Rect::new(120, 90, 60, 50)
    );
    assert_eq!(
        pulled(Handle::Right, (80.0, 0.0), false),
        Rect::new(100, 100, 160, 40)
    );
    assert_eq!(
        pulled(Handle::Right, (80.0, 0.0), true),
        Rect::new(100, 80, 160, 80),
        "an edge takes the other size with it, about its middle"
    );
    assert_eq!(
        pulled(Handle::Top, (0.0, -40.0), true),
        Rect::new(60, 60, 160, 80)
    );
}

#[test]
fn shift_and_a_click_carry_the_last_stroke_straight_on() {
    for (tool, marked) in [
        (Tool::Brush, 0xff00_0000),
        (Tool::Eraser, image::TRANSPARENT),
    ] {
        let mut window = window_with(tool);
        window.with(|paint, _| paint.app.settings.size = 4);
        pull(&mut window, (100, 100), (140, 100));
        window.release(BTN_LEFT).hold(SHIFT);
        let before = window.app.image.clone();
        go(&mut window, 140, 300);
        window.press(BTN_LEFT);
        assert_eq!(window.app.image.pixel(140, 200), marked, "{tool:?}");
        // Drawing on from the click bends nothing of the run that led to it.
        let straight: Vec<u32> = (100..290).map(|y| window.app.image.pixel(143, y)).collect();
        go(&mut window, 240, 300);
        window.release(BTN_LEFT);
        let after: Vec<u32> = (100..290).map(|y| window.app.image.pixel(143, y)).collect();
        assert_eq!(straight, after, "{tool:?}");
        assert_eq!(window.app.image.pixel(200, 300), marked);
        // One step takes the run and what followed it back, and leaves nothing to carry on.
        window.with(|paint, _| paint.app.run(Command::Undo));
        assert_eq!(window.app.image, before);
        go(&mut window, 300, 400);
        window.press(BTN_LEFT).release(BTN_LEFT);
        assert_eq!(window.app.image.pixel(300, 350), image::WHITE);
        assert_eq!(window.app.image.pixel(300, 400), marked);
    }
}

#[test]
fn a_stroke_is_carried_on_only_over_the_picture_and_with_the_tool_it_was_drawn_with() {
    type Change = fn(&mut App);
    let changes: [(&str, Change); 5] = [
        ("undo", |app| app.run(Command::Undo)),
        ("another tool and back", |app| {
            app.choose_tool(Tool::Line);
            app.choose_tool(Tool::Brush);
        }),
        ("a new picture", |app| {
            app.document.opened(Path::new("kept.png"));
            app.run(Command::New);
        }),
        ("another size", |app| {
            app.resize_to(700, 500);
            app.tick(0);
        }),
        ("turned over", |app| app.run(Command::FlipAcross)),
    ];
    for (name, change) in changes {
        let mut app = app();
        click(&mut app, 100, 100);
        assert_eq!(app.last_stroke, Some((100.5, 100.5)), "{name}");
        change(&mut app);
        assert_eq!(app.last_stroke, None, "{name}");
    }
    let mut app = app();
    app.choose_tool(Tool::Spray);
    click(&mut app, 100, 100);
    assert_eq!(app.last_stroke, None, "a spray has no line to carry on");
}

/// A red square in the top left corner of the white picture.
fn red_corner(window: &mut TestWindow<Paint>) {
    window.with(|paint, _| {
        let area = Rect::new(0, 0, 200, 200);
        paint
            .app
            .image
            .fill(area, RED, image::Paint::Replace)
            .unwrap();
    });
}

#[test]
fn alt_takes_colours_from_the_picture_with_any_tool_in_hand() {
    for tool in [Tool::Brush, Tool::Select, Tool::Fill, Tool::Rectangle] {
        let mut window = window_with(tool);
        red_corner(&mut window);
        let before = window.app.image.clone();
        window.hold(ALT);
        go(&mut window, 300, 300);
        window.press(BTN_LEFT);
        assert_eq!(window.app.settings.colour, image::WHITE, "{tool:?}");
        go(&mut window, 50, 50);
        assert_eq!(window.app.settings.colour, RED, "it follows the pointer");
        window.release(BTN_LEFT).press(BTN_RIGHT);
        assert_eq!(window.app.secondary, RED);
        go(&mut window, 300, 300);
        window.release(BTN_RIGHT);
        assert_eq!(window.app.secondary, image::WHITE);
        assert_eq!(window.app.tool, tool, "the tool stays in hand");
        assert_eq!(window.app.image, before, "and draws nothing");
        assert!(!window.app.can_undo() && window.app.selection.is_none());
        window.hold(NONE);
        go(&mut window, 60, 60);
        window.press(BTN_LEFT);
        assert!(!matches!(window.app.drag, Some(Drag::Pick { .. })));
    }
}

#[test]
fn alt_takes_the_colour_shown_and_leaves_typed_words_alone() {
    let mut app = app();
    let piece = Image::new(40, 40, RED).unwrap();
    app.floating = Some(crate::test_support::plain_floating(piece, 100, 100));
    app.tool = Tool::Select;
    app.set_modifiers(held(false, true));
    click(&mut app, 120, 120);
    assert_eq!(app.settings.colour, RED, "of the piece above the picture");
    assert!(app.floating.is_some());

    let mut app = super::tests::app();
    app.choose_tool(Tool::Text);
    click(&mut app, 100, 100);
    app.set_modifiers(held(false, true));
    assert!(app.lettering.is_some() && !app.alt_picks());
}

#[test]
fn the_picker_follows_the_pointer_and_remembers_only_where_it_was_let_go() {
    let mut window = window_with(Tool::Picker);
    window.with(|paint, _| {
        for (x, colour) in [(10, 0xff12_3456), (20, 0xff65_4321), (30, 0xff0a_0b0c)] {
            paint.app.image.set(x, 10, colour);
        }
    });
    go(&mut window, 10, 10);
    window.press(BTN_LEFT);
    assert_eq!(window.app.settings.colour, 0xff12_3456);
    go(&mut window, 20, 10);
    assert_eq!(window.app.settings.colour, 0xff65_4321);
    assert!(window.app.recent.is_empty(), "nothing is chosen yet");
    go(&mut window, 30, 10);
    window.release(BTN_LEFT);
    assert_eq!(window.app.recent, [0xff0a_0b0c]);
    go(&mut window, 10, 10);
    assert_eq!(window.app.settings.colour, 0xff0a_0b0c, "let go of");
}

#[test]
fn the_space_bar_pushes_the_picture_about_for_as_long_as_it_is_held() {
    let mut window = window_with(Tool::Brush);
    window.with(|paint, _| paint.app.show_at(4.0));
    go(&mut window, 400, 300);
    let blank = window.app.image.clone();
    assert_eq!(window.cursor(), CursorShape::Default);
    window.key_down(SPACE);
    assert_eq!(window.cursor(), CursorShape::Grab, "before it moves at all");
    let before = window.app.placement().origin();
    let (x, y) = at(&window.app, 400, 300);
    window.press(BTN_LEFT);
    assert_eq!(window.cursor(), CursorShape::Grabbing);
    window.move_to(x + 30.0, y + 20.0);
    let after = window.app.placement().origin();
    assert_eq!((after.0 - before.0, after.1 - before.1), (30.0, 20.0));
    window.release(BTN_LEFT);
    assert_eq!(window.cursor(), CursorShape::Grab);
    window.key_up(SPACE);
    assert_eq!(window.cursor(), CursorShape::Default);
    assert_eq!(window.app.image, blank, "nothing was drawn");
    window.press(BTN_LEFT);
    assert_ne!(window.app.image, blank, "and now it draws again");
}

#[test]
fn held_keys_are_let_go_of_when_the_keyboard_goes_elsewhere() {
    let mut window = window_with(Tool::Brush);
    go(&mut window, 400, 300);
    window.key_down(SPACE);
    assert!(window.app.space_pans());
    window.focus(false);
    assert!(!window.app.space_pans());
    assert_eq!(window.cursor(), CursorShape::Default);
    window.focus(true);
    assert!(!window.app.space_pans(), "its release was never heard");
    window.hold(ALT);
    assert!(window.app.alt_picks());
    window.focus(false);
    assert!(!window.app.alt_picks());
}

#[test]
fn a_space_belongs_to_words_and_panels_where_there_are_any() {
    let mut window = window_with(Tool::Text);
    go(&mut window, 100, 100);
    window.press(BTN_LEFT).release(BTN_LEFT).type_text("a b");
    let typed = window.app.lettering.as_ref().unwrap().field.text();
    assert_eq!(typed, "a b");
    window.key_down(SPACE);
    assert!(!window.app.space_pans());
    window.key_up(SPACE);

    let mut window = window_with(Tool::Brush);
    window.with(|paint, _| paint.app.run(Command::Resize));
    window.key_down(SPACE);
    window.with(|paint, _| paint.app.dialog = None);
    assert!(!window.app.space_pans(), "it was the panel's press");
}

fn pen(window: &mut TestWindow<Paint>, kind: Pen, at: (f64, f64), tool: TabletToolType) {
    window.tablet_tool(tablet_event(TabletToolId(1), tool, kind, at, 1.0, None));
}

fn pen_button(window: &mut TestWindow<Paint>, button: u32, pressed: bool, at: (f64, f64)) {
    let kind = Pen::Button {
        serial: 9,
        button,
        pressed,
    };
    pen(window, kind, at, TabletToolType::Pen);
}

#[test]
fn a_pens_upper_button_pushes_the_picture_about_with_a_drawing_tool_in_hand() {
    for button in [STYLUS2, BTN_MIDDLE] {
        for tool in [Tool::Brush, Tool::Eraser] {
            let mut window = window_with(tool);
            window.with(|paint, _| paint.app.show_at(4.0));
            let blank = window.app.image.clone();
            let from = at(&window.app, 400, 300);
            let to = (from.0 + 40.0, from.1 - 25.0);
            let before = window.app.placement().origin();
            let nib = TabletToolType::Pen;
            pen(&mut window, Pen::ProximityIn { serial: 1 }, from, nib);
            pen_button(&mut window, button, true, from);
            assert!(window.app.view.is_panning(), "{tool:?} {button}");
            pen(&mut window, Pen::Motion, to, nib);
            let after = window.app.placement().origin();
            assert_eq!((after.0 - before.0, after.1 - before.1), (40.0, -25.0));
            // The tip put down meanwhile, as a hand pushing hard does, draws nothing.
            pen(&mut window, Pen::Down { serial: 2 }, to, nib);
            pen(&mut window, Pen::Motion, from, nib);
            pen(&mut window, Pen::Up, from, nib);
            assert_eq!(window.app.image, blank);
            pen_button(&mut window, button, false, from);
            assert!(!window.app.view.is_panning());
            pen(&mut window, Pen::Down { serial: 3 }, from, nib);
            assert_ne!(window.app.image, blank, "and then it draws");
            pen(&mut window, Pen::Up, from, nib);
        }
    }
}

#[test]
fn rubbing_out_leaves_nothing_whatever_share_the_brush_lays() {
    for tool in [Tool::Eraser, Tool::Brush] {
        let mut window = window_with(tool);
        window.with(|paint, _| {
            paint.app.settings.size = 20;
            paint.app.settings.opacity = 50;
            paint.app.settings.edge = Edge::Highlight;
        });
        if tool == Tool::Eraser {
            pull(&mut window, (100, 100), (200, 100));
            window.release(BTN_LEFT);
        } else {
            // A pen turned over, while a half strong highlighter is in hand.
            let (from, to) = (at(&window.app, 100, 100), at(&window.app, 200, 100));
            let end = TabletToolType::Eraser;
            pen(&mut window, Pen::ProximityIn { serial: 1 }, from, end);
            pen(&mut window, Pen::Down { serial: 2 }, from, end);
            pen(&mut window, Pen::Motion, to, end);
            pen(&mut window, Pen::Up, to, end);
        }
        let image = &window.app.image;
        for y in 92..=108 {
            assert_eq!(image.pixel(150, y), image::TRANSPARENT, "{tool:?} at {y}");
        }
        assert_eq!(image.pixel(150, 88), image::WHITE);
        assert_eq!(image.pixel(150, 112), image::WHITE);
    }
}

#[test]
fn the_eraser_rubs_out_with_a_soft_edge_of_its_own() {
    let rubbed = |edge| {
        let mut window = window_with(Tool::Eraser);
        window.with(|paint, _| {
            paint.app.settings.size = 40;
            paint.app.settings.edge = edge;
        });
        pull(&mut window, (100, 100), (200, 100));
        window.release(BTN_LEFT);
        (80..=100)
            .map(|y| window.app.image.pixel(150, y) >> 24)
            .collect::<Vec<u32>>()
    };
    let partly = |column: &[u32]| column.iter().filter(|a| (1..255).contains(*a)).count();
    assert!(partly(&rubbed(Edge::Hard)) <= 1);
    assert!(partly(&rubbed(Edge::Soft)) >= 8);
    let hazy = rubbed(Edge::Hazy);
    assert!(partly(&hazy) >= 16, "{hazy:?}");
    assert!(hazy.windows(2).all(|two| two[0] >= two[1]), "{hazy:?}");
    assert_eq!(hazy.last(), Some(&0), "gone along its middle");

    let window = window_with(Tool::Eraser);
    let offered: Vec<Edge> = window.app.layout().edges.iter().map(|(e, _)| *e).collect();
    assert_eq!(offered, [Edge::Hard, Edge::Soft, Edge::Hazy]);
}

/// How many pixels of a row of the window, from its middle outwards, `frame` shows otherwise than
/// `plain` does.
fn first_difference(
    frame: &seeddesk_app_window::shell::test::Picture,
    plain: &seeddesk_app_window::shell::test::Picture,
    (x, y): (i32, i32),
    from: i32,
) -> Option<i32> {
    (from..400).find(|out| frame.at(x + out, y) != plain.at(x + out, y))
}

#[test]
fn a_ring_shows_how_far_the_tool_in_hand_reaches_on_light_and_dark_alike() {
    for (tool, size, zoom, radius) in [
        (Tool::Brush, 32, 1.0, 16),
        (Tool::Eraser, 64, 1.0, 32),
        (Tool::Brush, 16, 4.0, 32),
        (Tool::Spray, 16, 1.0, 32),
        (Tool::Spray, 8, 2.0, 32),
    ] {
        for ground in [image::WHITE, 0xff00_0000] {
            let mut window = window_with(tool);
            window.with(|paint, desk| {
                let bounds = paint.app.image.bounds();
                let image = &mut paint.app.image;
                image.fill(bounds, ground, image::Paint::Replace).unwrap();
                paint.app.settings.size = size;
                paint.app.show_at(zoom);
                desk.redraw(paint.window);
            });
            let plain = window.repaint();
            let (x, y) = at(&window.app, 400, 300);
            window.move_to(x, y);
            let frame = window.frame();
            let middle = (x.floor() as i32, y.floor() as i32);
            let found = first_difference(&frame, &plain, middle, 0).expect("a ring");
            assert!(
                (radius - 2..=radius + 1).contains(&found),
                "{tool:?} {size} at {zoom}: {found}"
            );
            let apart = |out: i32| {
                let light = |colour: u32| (colour >> 8 & 0xff) as i32;
                (light(frame.at(middle.0 + out, middle.1)) - light(ground)).abs()
            };
            let most = (found..found + 4).map(apart).max();
            assert!(most > Some(140), "{tool:?} on {ground:08x}: {most:?}");
            window.leave();
            assert_eq!(view::mark_bounds(&window.app), Rect::EMPTY);
        }
    }
}

#[test]
fn the_ring_stays_on_the_canvas_and_away_from_tools_that_mark_nothing() {
    let mut window = window_with(Tool::Brush);
    window.with(|paint, desk| {
        paint.app.settings.size = 128;
        paint.app.show_at(4.0);
        desk.redraw(paint.window);
    });
    let plain = window.repaint();
    let canvas = window.app.layout().canvas;
    window.move_to(f64::from(canvas.x) + 4.0, f64::from(canvas.y) + 200.0);
    assert!(view::mark_bounds(&window.app).x < canvas.x);
    let frame = window.frame();
    for y in canvas.y..canvas.bottom() {
        for x in 0..canvas.x {
            assert_eq!(frame.at(x, y), plain.at(x, y), "({x}, {y})");
        }
    }
    // A mark too small for a ring is pointed out by a crosshair instead.
    window.with(|paint, _| paint.app.settings.size = 1);
    window.with(|paint, _| paint.app.show_at(1.0));
    go(&mut window, 400, 300);
    let (x, y) = at(&window.app, 400, 300);
    let frame = window.frame();
    assert_eq!(frame.at(x as i32 + 4, y as i32), image::WHITE);
    assert_ne!(frame.at(x as i32 + 4, y as i32 + 1), image::WHITE);
    for tool in [Tool::Select, Tool::Fill, Tool::Picker, Tool::Text] {
        window.with(|paint, _| paint.app.choose_tool(tool));
        assert_eq!(view::mark_bounds(&window.app), Rect::EMPTY, "{tool:?}");
    }
    // Nor does it stand there while a held key means something else.
    window.with(|paint, _| paint.app.choose_tool(Tool::Brush));
    assert!(!view::mark_bounds(&window.app).is_empty());
    window.hold(ALT);
    assert!(view::mark_bounds(&window.app).is_empty());
    window.hold(NONE).key_down(SPACE);
    assert!(view::mark_bounds(&window.app).is_empty());
}

#[test]
fn the_ring_follows_a_pen_held_over_the_tablet() {
    let mut window = window_with(Tool::Brush);
    window.with(|paint, _| paint.app.settings.size = 32);
    let plain = window.frame();
    let (here, there) = (at(&window.app, 300, 300), at(&window.app, 500, 300));
    let nib = TabletToolType::Pen;
    let ring = |window: &TestWindow<Paint>, (x, y): (f64, f64)| {
        let middle = (x as i32, y as i32);
        first_difference(&window.frame(), &plain, middle, 10).is_some_and(|out| out <= 16)
    };
    pen(&mut window, Pen::ProximityIn { serial: 1 }, here, nib);
    assert!(ring(&window, here));
    pen(&mut window, Pen::Motion, there, nib);
    assert!(
        ring(&window, there) && !ring(&window, here),
        "it moved along"
    );
    pen(&mut window, Pen::ProximityOut, there, nib);
    assert_eq!(window.frame().pixels, plain.pixels, "and leaves no trace");
}

#[test]
fn the_pointer_says_what_a_press_would_do_to_the_picture() {
    let mut window = window_with(Tool::Text);
    go(&mut window, 400, 300);
    assert_eq!(window.cursor(), CursorShape::Text);
    for (handle, shape) in [
        (Handle::Left, CursorShape::ColumnResize),
        (Handle::Right, CursorShape::ColumnResize),
        (Handle::Top, CursorShape::RowResize),
        (Handle::Bottom, CursorShape::RowResize),
        (Handle::TopLeft, CursorShape::Default),
    ] {
        let handles = window.app.placement().handles();
        let area = handles.iter().find(|(found, _)| *found == handle);
        window.hover(area.unwrap().1);
        assert_eq!(window.cursor(), shape, "{handle:?}");
    }
    let canvas = window.app.layout().canvas;
    window.move_to(f64::from(canvas.x) + 3.0, f64::from(canvas.y) + 3.0);
    assert_eq!(window.cursor(), CursorShape::Grab, "the margin is pushed");
    window.press(BTN_LEFT);
    assert_eq!(window.cursor(), CursorShape::Grabbing);
    window.release(BTN_LEFT);

    window.with(|paint, _| {
        let piece = Image::new(60, 60, RED).unwrap();
        paint.app.choose_tool(Tool::Select);
        paint.app.floating = Some(crate::test_support::plain_floating(piece, 100, 100));
    });
    go(&mut window, 130, 130);
    assert_eq!(window.cursor(), CursorShape::Grab);
    window.press(BTN_LEFT);
    go(&mut window, 150, 130);
    assert_eq!(window.cursor(), CursorShape::Grabbing);
    window.release(BTN_LEFT);
    let piece = window.app.piece().unwrap();
    let handles = window.app.placement().piece_handles(piece);
    let (_, right) = handles
        .iter()
        .find(|(handle, _)| *handle == Handle::Right)
        .unwrap();
    window.hover(*right);
    assert_eq!(window.cursor(), CursorShape::ColumnResize);
    window.hover(window.app.layout().tools[0].1);
    assert_eq!(window.cursor(), CursorShape::Hand, "a button is a button");
}

#[test]
fn magnified_pixels_are_outlined_one_by_one() {
    for (scale, zoom, shown) in [
        (1, 7.5, false),
        (1, 8.0, true),
        (2, 8.0, true),
        (1, 32.0, true),
    ] {
        let mut window = window_with(Tool::Select);
        window.set_scale(scale);
        window.with(|paint, desk| {
            paint.app.show_at(zoom);
            desk.redraw(paint.window);
        });
        let frame = window.frame();
        let placement = window.app.placement();
        let canvas = window.app.layout().canvas;
        let y = canvas.centre_y() * scale + 3;
        let start = (f64::from(canvas.x), f64::from(canvas.centre_y()));
        let first = placement.pixel(start.0, start.1).0 + 1;
        let mut lines = 0;
        let row = (f64::from(y) + 0.5) / f64::from(scale);
        let on_a_row = {
            let along = placement.image_point(start.0, row).1;
            let edge = (placement.window_point(0.0, along.round()).1 * f64::from(scale)).round();
            edge as i32 == y
        };
        assert!(!on_a_row, "the row looked along is itself a line");
        for pixel in first..first + 20 {
            let edge = placement.window_point(f64::from(pixel), 0.0).0 * f64::from(scale);
            let x = edge.round() as i32;
            let white = |x: i32| frame.pixel(x, y) == Some(image::WHITE);
            assert!(white(x + 2), "a pixel is as it was between its lines");
            assert!(white(x + 1) && white(x - 1), "one screen pixel wide");
            lines += i32::from(!white(x));
        }
        assert_eq!(lines, if shown { 20 } else { 0 }, "{zoom} at {scale}");
    }
    const { assert!(PICTURE_VIEW.most >= view::GRID_ZOOM) };
}

#[test]
fn what_is_pulled_out_says_how_large_it_is() {
    let says = |window: &TestWindow<Paint>, words: &str| {
        window.shown_lines().iter().any(|(line, _)| line == words)
    };
    for tool in [
        Tool::Select,
        Tool::Rectangle,
        Tool::Ellipse,
        Tool::Star,
        Tool::Glow,
    ] {
        let mut window = window_with(tool);
        pull(&mut window, (100, 100), (250, 180));
        assert!(says(&window, "151 × 81"), "{tool:?}");
        window.release(BTN_LEFT);
        assert!(!says(&window, "151 × 81"), "{tool:?} is done");
    }
    let mut window = window_with(Tool::Line);
    pull(&mut window, (100, 300), (220, 210));
    assert!(says(&window, "150 px, 37°"));
    go(&mut window, 100, 200);
    assert!(says(&window, "100 px, 90°"), "straight up");
}

#[test]
fn choosing_a_tool_moves_neither_the_tools_nor_the_picture() {
    for size in seeddesk_ui::appearance::TextSize::CHECKED {
        let appearance = AppearanceGuard::new();
        appearance.adopt_with(|s| s.preferences.text_size = size);
        for height in (420..=1000).step_by(20) {
            let layouts = Tool::ALL.map(|tool| Layout::of(1_100, height, tool));
            for (tool, layout) in Tool::ALL.into_iter().zip(&layouts) {
                assert_eq!(layout.canvas, layouts[0].canvas, "{tool:?} at {height}");
                assert_eq!(layout.tools, layouts[0].tools, "{tool:?} at {height}");
                assert!(
                    !layout.column_extent.scrolls() || layout.column_bar.track.width > 0,
                    "{tool:?} at {height} scrolls without a scrollbar"
                );
            }
        }
    }
}

#[test]
fn the_column_lines_up_and_stays_clear_of_the_line_beside_it() {
    let layout = Layout::of(1_100, 760, Tool::Rectangle);
    let left = layout.tools[0].1.x;
    let right = layout.tools[1].1.right();
    assert_eq!(
        left,
        layout.column.right() - right,
        "as much room each side"
    );
    assert!(right < layout.column.right() - 1, "the line down the side");
    assert_eq!((layout.filled.x, layout.corners.right()), (left, right));
    assert_eq!(layout.filled.width, layout.corners.width);
    assert_eq!(
        (layout.dashes[0].1.x, layout.dashes[2].1.right()),
        (left, right)
    );
    let oval = Layout::of(1_100, 760, Tool::Ellipse).filled;
    assert_eq!((oval.x, oval.right()), (left, right));
    for group in [&layout.sizes[..2], &layout.sizes[6..]] {
        assert_eq!((group[0].1.x, group[1].1.right()), (left, right));
    }
    assert_eq!(
        layout.opacities[4].1.right(),
        right,
        "a row of one fills it"
    );
}

#[test]
fn numbers_beside_the_tools_stay_whole_in_their_own_boxes_at_every_text_size() {
    use seeddesk_ui::appearance::TextSize;
    for size in TextSize::CHECKED.into_iter().chain([TextSize::LARGEST]) {
        let appearance = AppearanceGuard::new();
        appearance.adopt_with(|s| s.preferences.text_size = size);
        for tool in [Tool::Star, Tool::Brush] {
            let mut window = window_with(tool);
            window.resize(1_100, 1_400);
            let layout = window.app.layout();
            let boxes: Vec<(String, Rect)> = layout
                .sizes
                .iter()
                .map(|(value, area)| (value.to_string(), *area))
                .chain(
                    layout
                        .opacities
                        .iter()
                        .map(|(v, area)| (v.to_string(), *area)),
                )
                .chain(
                    layout
                        .star_points
                        .iter()
                        .map(|(v, area)| (v.to_string(), *area)),
                )
                .collect();
            let lines = window.shown_lines();
            for (number, one) in boxes {
                let found = lines.iter().any(|(line, area)| {
                    *line == number
                        && area.x >= one.x
                        && area.x + area.width <= one.right()
                        && area.y >= one.y
                        && area.y + area.height <= one.bottom()
                });
                assert!(
                    found,
                    "{number} of {tool:?} at {size:?} in {one:?}: {lines:?}"
                );
            }
        }
    }
}

#[test]
fn an_outline_being_clicked_follows_what_is_chosen_beside_the_tools() {
    let mut app = app();
    app.choose_tool(Tool::Polygon);
    app.settings.size = 1;
    for (x, y) in [(100, 100), (300, 100), (300, 300)] {
        click(&mut app, x, y);
    }
    let plain = |app: &App| (app.image.pixel(200, 106), app.image.pixel(200, 101));
    assert_eq!(plain(&app), (image::WHITE, image::WHITE));
    app.activate(Target::Size(16));
    assert_eq!(app.image.pixel(200, 106), 0xff00_0000, "as wide as chosen");
    app.activate(Target::Opacity(50));
    assert_ne!(app.image.pixel(200, 106), 0xff00_0000);
    app.activate(Target::Opacity(100));
    app.secondary = RED;
    app.swap_colours();
    assert_eq!(app.image.pixel(200, 106), RED);
    app.key(&key('[', false));
    assert_eq!(
        app.image.pixel(200, 106),
        image::WHITE,
        "and narrower again"
    );
    app.activate(Target::Filled);
    assert_eq!(app.image.pixel(280, 120), RED, "and filled");
    assert!(app.polygon.is_some());
}

#[test]
fn every_colour_of_the_palette_is_there_once() {
    for (index, colour) in PALETTE.iter().enumerate() {
        assert!(!PALETTE[..index].contains(colour), "{colour:08x} twice");
    }
}

#[test]
fn colours_are_named_under_a_resting_pointer_and_empty_room_takes_no_press() {
    let mut app = app();
    app.settings.colour = RED;
    app.secondary = 0xff12_3456;
    let mut time = 0;
    let mut tip_at = |app: &mut App, area: Rect| {
        app.pointer_moved(f64::from(area.centre_x()), f64::from(area.centre_y()));
        app.tick(time);
        app.tick(time + 5_000);
        time += 10_000;
        app.tip().map(|tip| tip.name)
    };
    let layout = app.layout();
    let name = tip_at(&mut app, layout.primary).expect("the first colour");
    assert!(name.contains("#ff0000"), "{name}");
    let name = tip_at(&mut app, layout.secondary).expect("the second colour");
    assert!(name.contains("#123456"), "{name}");
    let name = tip_at(&mut app, layout.swatches[14].1).expect("a swatch");
    assert!(name.contains("#008080"), "{name}");
    let empty = layout.recent[0].1;
    assert_eq!(tip_at(&mut app, empty), None);
    assert_eq!(app.hovered_button_state(), Some(ButtonState::Disabled));
    assert_eq!(app.cursor(), CursorShape::Default);
    app.keep_recent(0xff65_4321);
    let name = tip_at(&mut app, empty).expect("a colour mixed lately");
    assert!(name.contains("#654321"), "{name}");
    assert_eq!(app.cursor(), CursorShape::Hand);
}

#[test]
fn the_palettes_hint_is_copied_whole_however_little_of_it_shows() {
    let mut window = open_window();
    window.resize(900, 600);
    let whole = messages::text("Click a colour to draw with it, right-click to set the second, or click either colour on the left to mix any other");
    let palette = window.app.layout().palette;
    let text = &window.text;
    let room = window.app.layout().recent.last().unwrap().1.right();
    assert!(text.measure(whole, theme::text_size()) > palette.width - room);
    let middle = (f64::from(room) + 60.0, f64::from(palette.centre_y()));
    window
        .click(middle.0, middle.1)
        .double_click(middle.0, middle.1);
    window.chord(CTRL, Keysym::c);
    assert_eq!(window.copied_text().as_deref(), Some(whole));
}

fn paste(window: &mut TestWindow<Paint>, text: &str) {
    window.put_text_on_clipboard(text);
    window.chord(CTRL, Keysym::v);
    for _ in 0..4 {
        window.turn().settle_transfers();
    }
}

#[test]
fn a_whole_colour_pasted_into_the_picker_replaces_the_digits_there() {
    let mut window = open_window();
    window.click_in(window.app.layout().primary);
    window.press_key(Key::End);
    paste(&mut window, "  #12ab34 \n");
    let picking = window.app.picking().expect("the picker is open");
    assert_eq!(picking.digits.text(), "#12ab34");
    assert_eq!(window.app.settings.colour, 0xff12_ab34);
    paste(&mut window, "not a colour");
    assert_eq!(window.app.picking().unwrap().digits.text(), "#12ab34");
    assert!(window.app.status.is_trouble());

    let mut app = app();
    app.open_picker(Choosing::First);
    let _explorer = seeddesk_app_services::file_question::stand_in::answering(|_| None);
    app.document.opened(Path::new("kept.png"));
    app.touched();
    app.request_close();
    assert!(app.standing());
    let text = Text::new().unwrap();
    let mut host = FieldHost {
        app: &mut app,
        text: &text,
    };
    assert!(
        !host.paste_field_text("#12ab34"),
        "a question stands in front"
    );
}

#[test]
fn letting_go_inside_the_picker_reaches_nothing_behind_it() {
    let mut window = open_window();
    window.click_in(window.app.layout().primary);
    let places = window.app.layout().picker(Choosing::First).unwrap();
    let frame = places.digits;
    window.hover(frame);
    window.press(BTN_LEFT).release(BTN_LEFT);
    assert!(window.app.picking().is_some());
    assert_eq!(window.app.hover, None);
}

fn sizes(window: &TestWindow<Paint>) -> (String, String) {
    let dialog = window.app.dialog.as_ref().expect("the panel is open");
    let size = |index: usize| dialog.fields[index].text().to_owned();
    (size(0), size(1))
}

#[test]
fn a_size_typed_at_once_replaces_the_width() {
    let mut window = open_window();
    window.chord(CTRL, Keysym::r).type_text("400");
    assert_eq!(sizes(&window), ("400".to_owned(), "300".to_owned()));
}

#[test]
fn the_resize_panel_is_worked_with_the_keyboard_alone() {
    let mut window = open_window();
    window.chord(CTRL, Keysym::r);
    let focused = |window: &TestWindow<Paint>| window.app.dialog.as_ref().unwrap().focused();
    let stops = [
        Target::Field(0),
        Target::Field(1),
        Target::Keep,
        Target::Scale(25),
        Target::Scale(50),
        Target::Scale(200),
        Target::Cancel,
        Target::Confirm,
    ];
    for stop in stops.into_iter().chain([Target::Field(0)]) {
        assert_eq!(focused(&window), Some(stop));
        let inventory = crate::inspect::inventory(&window.app, &window.text, 256);
        let marked: Vec<_> = inventory
            .nodes
            .iter()
            .filter(|node| node.interaction.focused == Some(true))
            .collect();
        assert_eq!(marked.len(), 1, "{stop:?} is told of");
        window.press_key(Key::Tab);
    }
    for stop in [stops[0], stops[7], stops[6], stops[5]] {
        window.chord(SHIFT, Keysym::Tab);
        assert_eq!(focused(&window), Some(stop));
    }
    window.press_key(Key::Enter);
    assert_eq!(sizes(&window), ("1600".to_owned(), "1200".to_owned()));
    for _ in 0..3 {
        window.chord(SHIFT, Keysym::Tab);
    }
    assert_eq!(focused(&window), Some(Target::Keep));
    window.key(SPACE);
    assert!(!window.app.dialog.as_ref().unwrap().keep);
    window.chord(SHIFT, Keysym::Tab).type_text("500");
    assert_eq!(sizes(&window), ("1600".to_owned(), "500".to_owned()));
    // Kept again, the width follows the height just typed.
    window.press_key(Key::Tab).key(SPACE);
    assert!(window.app.dialog.as_ref().unwrap().keep);
    assert_eq!(sizes(&window), ("667".to_owned(), "500".to_owned()));
    for _ in 0..4 {
        window.press_key(Key::Tab);
    }
    assert_eq!(focused(&window), Some(Target::Cancel));
    window.press_key(Key::Enter);
    assert!(window.app.dialog.is_none());
    assert_eq!(window.app.image.width(), DEFAULT_WIDTH, "nothing resized");
}

#[test]
fn a_sizes_arrow_takes_the_keyboard_to_it() {
    let mut window = open_window();
    window.chord(CTRL, Keysym::r);
    let places = window.app.size_places(1).unwrap();
    window.click_in(places.up);
    assert_eq!(window.app.dialog.as_ref().unwrap().focus, 1);
    assert_eq!(sizes(&window), ("801".to_owned(), "601".to_owned()));
}

#[test]
fn bracket_keys_turn_the_picture_with_control_and_step_the_brush_without() {
    let mut window = open_window();
    window.with(|paint, _| {
        paint.app.image_work.executor = Some(Box::new(|job| {
            let (send, receive) = std::sync::mpsc::channel();
            send.send(work_image(job)).unwrap();
            receive
        }));
        paint.app.image.set(0, 0, RED);
    });
    let size = window.app.settings.size;
    window.chord(CTRL, Keysym::bracketright).turn();
    assert_eq!(
        (window.app.image.width(), window.app.image.height()),
        (600, 800)
    );
    assert_eq!(window.app.image.pixel(599, 0), RED, "clockwise");
    window.chord(CTRL, Keysym::bracketleft).turn();
    assert_eq!(window.app.image.pixel(0, 0), RED, "and back");
    assert_eq!(window.app.settings.size, size, "the brush is as it was");
    window.key(Keysym::bracketright);
    assert!(window.app.settings.size > size);
    window.key(Keysym::bracketleft);
    assert_eq!(window.app.settings.size, size);
    assert_eq!(window.app.image.width(), 800);
}

#[test]
fn escape_still_takes_back_what_the_space_bar_never_began() {
    let mut app = app();
    app.choose_tool(Tool::Polygon);
    click(&mut app, 100, 100);
    app.key(&key(' ', false));
    assert!(app.space_pans());
    moved(&mut app, 200, 200);
    press_at(&mut app, (500.0, 300.0));
    assert!(app.view.is_panning());
    release_at(&mut app, (520.0, 300.0));
    assert_eq!(app.polygon.as_ref().unwrap().corners.len(), 1);
    app.key_released(&key(' ', false));
    app.key(&named(Key::Escape));
    assert!(app.polygon.is_none());
}
