//! A frame that paints only what an event changed has to be, pixel for pixel, the frame the whole
//! window painted again would be; and where little changed, little has to be painted.
use super::*;
use crate::test_support::{
    at, hold_work, open_window, plain_floating, tablet_event, AppearanceGuard, BLUE, RED,
};
use crate::view;
use crate::Paint;
use seeddesk_app_drawing::frames::Damage;
use seeddesk_app_window::shell::test::{TestWindow, CTRL, NONE, SHIFT};
use seeddesk_app_window::shell::{
    Keysym, TabletToolEventKind as Pen, TabletToolId, TabletToolType,
};

/// The frame as the last event left it against the window painted whole.
#[track_caller]
fn same_as_whole(window: &mut TestWindow<Paint>, when: &str) {
    let partial = window.frame();
    let whole = window.repaint();
    if partial == whole {
        return;
    }
    let differ: Vec<(i32, i32)> = (0..whole.height)
        .flat_map(|y| (0..whole.width).map(move |x| (x, y)))
        .filter(|(x, y)| partial.pixel(*x, *y) != whole.pixel(*x, *y))
        .collect();
    panic!(
        "{when}: {} pixels are stale, from {:?} to {:?}",
        differ.len(),
        differ.first(),
        differ.last()
    );
}

/// Something of every kind on the picture: colours, see-through parts and a hole.
fn scene() -> Image {
    let mut image = Image::new(800, 600, image::WHITE).unwrap();
    image
        .fill(Rect::new(100, 80, 300, 200), RED, image::Paint::Replace)
        .unwrap();
    image
        .fill(
            Rect::new(300, 200, 250, 250),
            0x6000_80ff,
            image::Paint::Replace,
        )
        .unwrap();
    image
        .fill(
            Rect::new(500, 100, 120, 300),
            image::TRANSPARENT,
            image::Paint::Replace,
        )
        .unwrap();
    image
        .ellipse(
            Rect::new(200, 300, 300, 200),
            20.0,
            5.0,
            BLUE,
            image::Paint::Over,
        )
        .unwrap();
    image
}

fn painting(tool: Tool, scale: i32) -> TestWindow<Paint> {
    let mut window = open_window();
    window.set_scale(scale);
    window.with(|paint, desk| {
        paint.app.image = scene();
        paint.app.choose_tool(tool);
        paint.app.settings.size = 16;
        desk.redraw(paint.window);
    });
    window
}

fn go(window: &mut TestWindow<Paint>, to: (i32, i32)) {
    let (x, y) = at(&window.app, to.0, to.1);
    window.move_to(x, y);
}

/// Whether the last frame painted a part of the window alone.
fn partial(window: &TestWindow<Paint>) -> bool {
    matches!(window.repainted(), Damage::Area(_))
}

/// Pull the tool in hand through `through`, looking at every frame on the way.
#[track_caller]
fn pulled(window: &mut TestWindow<Paint>, through: &[(i32, i32)], when: &str) {
    go(window, through[0]);
    same_as_whole(window, when);
    window.press(BTN_LEFT);
    same_as_whole(window, when);
    for to in &through[1..] {
        go(window, *to);
        assert!(
            partial(window),
            "{when}: a step to {to:?} painted everything"
        );
        same_as_whole(window, when);
    }
    window.release(BTN_LEFT);
    same_as_whole(window, when);
}

#[test]
fn the_brushes_outline_leaves_nothing_behind_wherever_the_pointer_goes() {
    for scale in [1, 2] {
        for size in [1, 16, 64] {
            let mut window = painting(Tool::Brush, scale);
            window.with(|paint, desk| {
                paint.app.settings.size = size;
                desk.redraw(paint.window);
            });
            let area = window.app.layout().canvas;
            // Across the picture, over its border into the room round it, over the column, the
            // palette and the status line, and back in somewhere else.
            let middle = area.middle();
            let stops = [
                middle,
                (middle.0 + 3.4, middle.1 + 0.6),
                (middle.0 + 90.0, middle.1 - 40.0),
                (f64::from(area.right()) - 2.0, middle.1),
                (f64::from(area.x) + 2.0, f64::from(area.y) + 2.0),
                (30.0, middle.1),
                (middle.0, f64::from(area.y) - 10.0),
                (middle.0, middle.1 + 120.0),
                (middle.0, f64::from(area.bottom()) + 20.0),
                (middle.0 - 70.0, f64::from(area.bottom()) - 1.0),
                (middle.0, f64::from(window.app.height) - 5.0),
                (middle.0 - 5.0, middle.1),
            ];
            for (x, y) in stops {
                window.move_to(x, y);
                same_as_whole(&mut window, &format!("{size} wide at {scale}x, to {x},{y}"));
            }
            window.leave();
            same_as_whole(&mut window, "the pointer gone");
        }
    }
}

#[test]
fn following_the_pointer_over_the_picture_paints_little_and_describes_nothing() {
    let mut window = painting(Tool::Brush, 1);
    window.screen_reader();
    go(&mut window, (300, 300));
    let described = window.described();
    let inventory = |window: &TestWindow<Paint>| {
        let paint = window.app();
        serde_json::to_value(crate::inspect::inventory(&paint.app, &paint.text, 4096)).unwrap()
    };
    let before = inventory(&window);
    let layout = window.app.layout();
    for to in [(310, 302), (420, 350), (90, 70), (560, 200)] {
        let was = view::mark_bounds(&window.app);
        go(&mut window, to);
        let now = view::mark_bounds(&window.app);
        let Damage::Area(painted) = window.repainted() else {
            panic!("a motion painted {:?}", window.repainted());
        };
        assert_eq!(painted, was.union(now).union(layout.status), "to {to:?}");
        assert_eq!(
            inventory(&window),
            before,
            "only the look of the window changed"
        );
    }
    assert_eq!(
        window.described(),
        described,
        "and nobody was told of it again"
    );
    assert!(view::pointer_readout(&window.app)
        .expect("the status line reads out the pixel all the same")
        .starts_with("x 560, y 200"));
}

#[test]
fn a_pointer_resting_or_pressed_on_plain_words_paints_nothing() {
    let mut window = painting(Tool::Brush, 1);
    go(&mut window, (300, 300));
    let painted = window.painted();
    go(&mut window, (300, 300));
    assert_eq!(window.painted(), painted, "a motion to where it was");
    // Beside the picture there is neither an outline nor a pixel to read.
    let area = window.app.layout().canvas;
    window.move_to(f64::from(area.x) + 3.0, f64::from(area.y) + 3.0);
    let painted = window.painted();
    window.move_to(f64::from(area.x) + 5.0, f64::from(area.y) + 4.0);
    assert_eq!(window.painted(), painted);
    // The palette's hint is words to select, and a press there changes nothing.
    let layout = window.app.layout();
    let (_, last) = layout
        .recent
        .last()
        .copied()
        .expect("room for recent colours");
    let hint = (
        f64::from(last.right()) + 60.0,
        f64::from(layout.palette.y + layout.palette.height / 2),
    );
    window.move_to(hint.0, hint.1);
    assert!(window.selects_text_at(hint.0, hint.1, false));
    let painted = window.painted();
    window.with(|paint, desk| {
        let modifiers = desk.modifiers();
        let press = PointerEventKind::Press {
            button: BTN_LEFT,
            serial: 1,
            time: 1,
        };
        paint.app.pointer_event(hint, &press, modifiers);
        assert_eq!(paint.app.repaint, Repaint::default());
    });
    assert_eq!(window.painted(), painted);
}

#[test]
fn strokes_of_every_freehand_tool_paint_only_where_they_go() {
    let way = [
        (150, 150),
        (190, 170),
        (260, 160),
        (330, 260),
        (331, 262),
        (520, 300),
    ];
    for scale in [1, 2] {
        for (tool, edge) in [
            (Tool::Brush, Edge::Hard),
            (Tool::Brush, Edge::Soft),
            (Tool::Brush, Edge::Highlight),
            (Tool::Eraser, Edge::Soft),
            (Tool::Spray, Edge::Hard),
        ] {
            let mut window = painting(tool, scale);
            window.with(|paint, desk| {
                paint.app.settings.edge = edge;
                paint.app.settings.opacity = 50;
                desk.redraw(paint.window);
            });
            pulled(&mut window, &way, &format!("{tool:?} {edge:?} at {scale}x"));
            assert!(window.app.can_undo());
        }
    }
}

#[test]
fn many_steps_painted_one_over_another_still_add_up_to_the_whole_window() {
    let mut window = painting(Tool::Brush, 2);
    go(&mut window, (200, 200));
    window.press(BTN_LEFT);
    for step in 0..120 {
        let angle = f64::from(step) * 0.21;
        let reach = 40.0 + f64::from(step);
        go(
            &mut window,
            (
                reach.mul_add(angle.cos(), 400.0) as i32,
                reach.mul_add(angle.sin(), 300.0) as i32,
            ),
        );
        assert!(partial(&window));
    }
    same_as_whole(&mut window, "after a long stroke nobody looked at");
}

#[test]
fn a_shape_pulled_out_and_back_takes_its_measures_with_it() {
    let way = [
        (200, 150),
        (260, 220),
        (500, 420),
        (180, 120),
        (205, 400),
        (203, 152),
    ];
    for (tool, filled) in [
        (Tool::Rectangle, false),
        (Tool::Rectangle, true),
        (Tool::Ellipse, false),
        (Tool::Star, true),
        (Tool::Glow, true),
        (Tool::Line, false),
    ] {
        let mut window = painting(tool, 1);
        window.with(|paint, desk| {
            paint.app.settings.filled = filled;
            paint.app.settings.tilt = 15;
            desk.redraw(paint.window);
        });
        let base = window.app.image.clone();
        pulled(&mut window, &way, &format!("{tool:?}, filled {filled}"));
        // Only the last of them is on the picture.
        let mut expected = base.clone();
        let settings = window.app.settings;
        tool.shape(&mut expected, way[0], way[way.len() - 1], settings)
            .unwrap();
        assert!(window.app.image == expected, "{tool:?}");
        assert!(!partial(&window), "letting go says so in the whole window");
    }
    // Shift squares it at once, without the pointer moving.
    let mut window = painting(Tool::Rectangle, 1);
    go(&mut window, (200, 150));
    window.press(BTN_LEFT);
    go(&mut window, (400, 220));
    window.hold(SHIFT);
    same_as_whole(&mut window, "squared");
    window.hold(NONE);
    same_as_whole(&mut window, "and free again");
}

#[test]
fn a_polygons_next_side_follows_the_pointer_in_frames_of_its_own() {
    for tool in [Tool::Polygon, Tool::Curve] {
        let mut window = painting(tool, 1);
        window.with(|paint, desk| {
            paint.app.settings.filled = true;
            desk.redraw(paint.window);
        });
        for corner in [(150, 120), (420, 140), (480, 380), (200, 420)] {
            for by in [60, 25, 0] {
                go(&mut window, (corner.0 + by, corner.1 - by));
                same_as_whole(&mut window, &format!("{tool:?} on the way to {corner:?}"));
            }
            let (x, y) = at(&window.app, corner.0, corner.1);
            window.click(x, y);
            same_as_whole(
                &mut window,
                &format!("{tool:?} with a corner at {corner:?}"),
            );
        }
        // Over the first corner it shows itself closed, beside the picture it stays held, and
        // over a control there is no side to show.
        for (x, y) in [
            at(&window.app, 150, 120),
            at(&window.app, 300, 300),
            at(&window.app, -20, 300),
            (30.0, 300.0),
            at(&window.app, 350, 350),
        ] {
            window.move_to(x, y);
            same_as_whole(
                &mut window,
                &format!("{tool:?} with the pointer at {x},{y}"),
            );
        }
        go(&mut window, (340, 330));
        assert!(partial(&window));
        window.key(Keysym::BackSpace);
        same_as_whole(&mut window, "a corner taken back");
        window.key(Keysym::Return);
        same_as_whole(&mut window, "put down");
        assert!(window.app.can_undo());
    }
}

#[test]
fn a_magnified_pictures_grid_is_whole_round_every_step() {
    for scale in [1, 2] {
        let mut window = painting(Tool::Brush, scale);
        for zoom in [8.0, 13.7, 0.43] {
            window.with(|paint, desk| {
                paint.app.settings.size = 4;
                paint.app.show_at(zoom);
                desk.redraw(paint.window);
            });
            let (x, y) = window.app.placement().pixel(600.0, 300.0);
            pulled(
                &mut window,
                &[(x, y), (x + 3, y + 1), (x + 9, y + 8), (x - 4, y + 5)],
                &format!("{zoom} times at {scale}x"),
            );
        }
    }
}

#[test]
fn words_typed_over_the_picture_paint_their_own_line() {
    let mut window = painting(Tool::Text, 1);
    let (x, y) = at(&window.app, 150, 200);
    window.click(x, y);
    same_as_whole(&mut window, "nothing typed yet");
    for letter in ["W", "or", "ds", " j"] {
        window.type_text(letter);
        same_as_whole(&mut window, "typing");
        assert!(view::pointer_readout(&window.app).is_some());
    }
    window.key(Keysym::BackSpace);
    same_as_whole(&mut window, "a letter taken back");
    window.chord(CTRL, Keysym::a);
    same_as_whole(&mut window, "everything chosen");
    // What the window itself asks for is the line and no more than that.
    window.with(|paint, _| {
        paint.app.repaint.take();
        paint.app.lettering.as_mut().unwrap().field.insert("g");
        paint.app.redraw_lettering();
        assert!(!paint.app.repaint.is_whole());
        let (changed, _) = paint.app.repaint.take();
        let Damage::Area(line) = changed else {
            panic!("{changed:?}");
        };
        assert!(
            line.height < paint.app.layout().canvas.height / 2,
            "{line:?}"
        );
        paint.app.repaint.whole();
    });
    same_as_whole(&mut window, "typed over");
    window.advance(std::time::Duration::from_millis(650));
    same_as_whole(&mut window, "the caret between two blinks");
    window.key(Keysym::Return);
    same_as_whole(&mut window, "put down");
}

#[test]
fn a_callout_hovered_stamped_and_pointed_paints_only_where_it_goes() {
    let way = [
        (200, 150),
        (206, 152),
        (330, 260),
        (90, 70),
        (640, 200),
        (204, 149),
        (240, 420),
    ];
    for scale in [1, 2] {
        for size in crate::tool::CALLOUT_SIZES {
            let mut window = painting(Tool::Callout, scale);
            window.with(|paint, desk| {
                paint.app.settings.callout_size = size;
                paint.app.settings.opacity = 75;
                desk.redraw(paint.window);
            });
            let when = format!("{size} across at {scale}x");
            for to in [
                (120, 100),
                (124, 103),
                (400, 300),
                (0, 0),
                (799, 300),
                (200, 150),
            ] {
                go(&mut window, to);
                assert!(partial(&window), "{when}: hovering painted everything");
                same_as_whole(&mut window, &format!("{when}, hovering at {to:?}"));
            }
            pulled(&mut window, &way, &when);
            assert_eq!(window.app.next_callout, 2);
            window.chord(CTRL, Keysym::z);
            same_as_whole(&mut window, "taken back");
        }
    }
}

#[test]
fn hovering_a_callout_describes_nothing_again() {
    let mut window = painting(Tool::Callout, 1);
    window.screen_reader();
    go(&mut window, (300, 300));
    let described = window.described();
    for to in [(310, 302), (420, 350)] {
        go(&mut window, to);
    }
    assert_eq!(window.described(), described);
}

#[test]
fn boxes_with_round_corners_and_broken_outlines_take_their_last_step_back_whole() {
    use crate::tool::Corners;
    let way = [
        (200, 150),
        (260, 220),
        (500, 420),
        (180, 120),
        (203, 152),
        (420, 330),
    ];
    for (tool, dashes, filled) in [
        (Tool::Rectangle, Dashes::Solid, false),
        (Tool::Rectangle, Dashes::Solid, true),
        (Tool::Rectangle, Dashes::Dashed, false),
        (Tool::Ellipse, Dashes::Dotted, false),
    ] {
        for corners in [Corners::Slight, Corners::Round] {
            for tilt in [0, 30] {
                let mut window = painting(tool, 1);
                window.with(|paint, desk| {
                    paint.app.settings.filled = filled;
                    paint.app.settings.dashes = dashes;
                    paint.app.settings.corners = corners;
                    paint.app.settings.tilt = tilt;
                    desk.redraw(paint.window);
                });
                let mut expected = window.app.image.clone();
                let when = format!("{tool:?} {corners:?} {dashes:?} {tilt} filled {filled}");
                pulled(&mut window, &way, &when);
                let settings = window.app.settings;
                tool.shape(&mut expected, way[0], way[way.len() - 1], settings)
                    .unwrap();
                assert!(window.app.image == expected, "{when}");
            }
        }
    }
}

#[test]
fn lines_of_words_carried_by_their_frame_leave_nothing_behind() {
    for (scale, backed) in [(1, false), (1, true), (2, true)] {
        let mut window = painting(Tool::Text, scale);
        window.with(|paint, desk| {
            paint.app.settings.backed = backed;
            paint.app.settings.bold = backed;
            desk.redraw(paint.window);
        });
        let (x, y) = at(&window.app, 250, 250);
        window.click(x, y);
        window.type_text("first");
        window.chord(SHIFT, Keysym::Return);
        same_as_whole(&mut window, "another line begun");
        window.type_text("second line");
        same_as_whole(&mut window, "and typed");
        let frame = window.app.words_frame().expect("a frame");
        let (x, y) = (f64::from(frame.x), frame.middle().1);
        window.move_to(x, y).press(BTN_LEFT);
        for (across, down) in [
            (3.0, 1.0),
            (120.0, 60.0),
            (-90.0, -140.0),
            (-160.0, 10.0),
            (200.0, 0.0),
        ] {
            window.move_to(x + across, y + down);
            let when = format!("carried {across},{down} at {scale}x, on a box {backed}");
            assert!(partial(&window), "{when} painted everything");
            same_as_whole(&mut window, &when);
        }
        window.release(BTN_LEFT);
        same_as_whole(&mut window, "let go of");
        window.chord(CTRL, Keysym::Down);
        same_as_whole(&mut window, "nudged");
        window.key(Keysym::BackSpace);
        same_as_whole(&mut window, "a letter taken back");
        window.key(Keysym::Return);
        same_as_whole(&mut window, "put down");
    }
}

#[test]
fn pieces_handles_selections_and_panels_are_whole_after_every_event() {
    let mut window = painting(Tool::Select, 1);
    pulled_whole(
        &mut window,
        &[(120, 100), (300, 240), (420, 330)],
        "a selection",
    );
    pulled_whole(
        &mut window,
        &[(200, 200), (260, 230), (90, 400)],
        "carried off",
    );
    window.key(Keysym::Right);
    same_as_whole(&mut window, "nudged");
    let piece = window.app.piece().expect("the piece still floats");
    let handles = window.app.placement().piece_handles(piece);
    for (_, handle) in handles {
        let (x, y) = handle.middle();
        window.move_to(x, y).press(BTN_LEFT);
        window.move_to(x + 20.0, y + 15.0);
        same_as_whole(&mut window, "a piece pulled larger");
        window.release(BTN_LEFT);
        same_as_whole(&mut window, "and let go");
    }
    window.key(Keysym::Return);
    same_as_whole(&mut window, "put down");
    let (_, handle) = window.app.placement().handles()[7];
    let (x, y) = handle.middle();
    window.move_to(x, y).press(BTN_LEFT);
    for by in [10.0, 25.0, -30.0] {
        window.move_to(x + by, y + by);
        same_as_whole(&mut window, "the canvas pulled");
    }
    window.release(BTN_LEFT);
    same_as_whole(&mut window, "and let go");
    window.chord(CTRL, Keysym::r);
    assert!(window.app.dialog.is_some());
    same_as_whole(&mut window, "the resize panel");
    for (x, y) in [(400.0, 300.0), (550.0, 380.0), (620.0, 420.0)] {
        window.move_to(x, y);
        same_as_whole(&mut window, "the pointer over the resize panel");
    }
    window.key(Keysym::Escape);
    same_as_whole(&mut window, "the panel gone");
    let own = window.app.layout().primary;
    window.click_in(own);
    assert!(window.app.picking().is_some());
    for (x, y) in [(300.0, 400.0), (420.0, 500.0), (700.0, 300.0)] {
        window.move_to(x, y);
        same_as_whole(&mut window, "the pointer over the open picker");
    }
}

#[track_caller]
fn pulled_whole(window: &mut TestWindow<Paint>, through: &[(i32, i32)], when: &str) {
    go(window, through[0]);
    window.press(BTN_LEFT);
    for to in &through[1..] {
        go(window, *to);
        same_as_whole(window, when);
    }
    window.release(BTN_LEFT);
    same_as_whole(window, when);
}

#[test]
fn a_shape_chosen_in_a_magnified_picture_is_tinted_wherever_it_is_painted_again() {
    let mut window = painting(Tool::Select, 1);
    window.with(|paint, desk| {
        paint.app.settings.selecting = Selecting::Shape;
        desk.redraw(paint.window);
    });
    let (x, y) = at(&window.app, 130, 110);
    window.click(x, y);
    assert!(window.app.chosen_shape().is_some());
    same_as_whole(&mut window, "chosen");
    for zoom in [0.3, 1.0, 9.0] {
        window.with(|paint, desk| {
            paint.app.choose_tool(Tool::Brush);
            paint.app.settings.size = 8;
            paint.app.show_at(zoom);
            desk.redraw(paint.window);
        });
        let (x, y) = window.app.placement().pixel(600.0, 300.0);
        for to in [(x, y), (x + 4, y + 2), (x + 30, y + 40)] {
            go(&mut window, to);
            same_as_whole(&mut window, &format!("tinted at {zoom}"));
        }
    }
}

#[test]
fn a_floating_paste_and_every_theme_paint_the_same_in_part_as_in_whole() {
    use seeddesk_ui::appearance::{self, theme::ThemeName};
    let _appearance = AppearanceGuard::new();
    for name in ["original", "kintsugi", "sailcloth"] {
        for contrast in [false, true] {
            let theme = ThemeName::new(name).expect("a theme's name");
            assert!(theme.is_shipped(), "{name}");
            let mut window = painting(Tool::Rectangle, 1);
            let mut chosen = appearance::current();
            chosen.preferences.theme = theme;
            chosen.preferences.high_contrast = contrast;
            window.change_appearance(chosen);
            window.advance(std::time::Duration::from_secs(2));
            let when = format!("{name}, high contrast {contrast}");
            pulled_whole(&mut window, &[(200, 150), (420, 300), (330, 200)], &when);
            window.with(|paint, desk| {
                let piece = Image::new(90, 60, 0x8000_ff00).unwrap();
                paint.app.floating = Some(plain_floating(piece, 150, 120));
                paint.app.tool = Tool::Select;
                desk.redraw(paint.window);
            });
            pulled_whole(&mut window, &[(170, 140), (300, 260), (90, 330)], &when);
        }
    }
}

#[test]
fn a_pen_held_over_the_picture_only_changes_its_look() {
    let mut window = painting(Tool::Brush, 1);
    window.screen_reader();
    let pen = |window: &mut TestWindow<Paint>, kind, to: (i32, i32)| {
        let point = at(&window.app, to.0, to.1);
        window.tablet_tool(tablet_event(
            TabletToolId(1),
            TabletToolType::Pen,
            kind,
            point,
            0.6,
            None,
        ));
    };
    pen(&mut window, Pen::ProximityIn { serial: 1 }, (200, 200));
    let described = window.described();
    for to in [(230, 210), (300, 300), (420, 310)] {
        pen(&mut window, Pen::Motion, to);
        assert!(partial(&window), "{:?}", window.repainted());
        same_as_whole(&mut window, "a pen over the picture");
    }
    let repaints = window.described();
    // Only the whole repaints this test asks for itself were described.
    assert_eq!(repaints - described, 3);
    pen(&mut window, Pen::Down { serial: 2 }, (420, 310));
    for to in [(430, 320), (470, 380), (300, 390)] {
        pen(&mut window, Pen::Motion, to);
        assert!(partial(&window));
        same_as_whole(&mut window, "a pen drawing");
    }
    pen(&mut window, Pen::Up, (300, 390));
    same_as_whole(&mut window, "the pen lifted");
}

#[test]
fn a_sign_of_work_turns_at_the_displays_refresh_and_by_itself() {
    let mut window = painting(Tool::Brush, 1);
    window.set_refresh(Some(144_000));
    let held = hold_work(&mut window.app_mut().app.image_work);
    window.with(|paint, _| paint.app.run(Command::RotateClockwise));
    assert!(window.app.resizing_picture());
    let frame = seeddesk_app_widgets::animation::frame();
    assert!(frame < std::time::Duration::from_millis(7), "{frame:?}");
    let now = window.now();
    assert!(window.app.wait(0).is_some_and(|wait| wait <= frame));
    same_as_whole(&mut window, "the sign appears");
    let painted = window.painted();
    window.advance(std::time::Duration::from_millis(100));
    assert!(window.now() > now);
    let turns = window.painted() - painted;
    assert!(
        (13..=16).contains(&turns),
        "{turns} frames in a tenth of a second"
    );
    let Damage::Area(sign) = window.repainted() else {
        panic!("{:?}", window.repainted());
    };
    assert!(sign.width < 200 && sign.height <= window.app.layout().status.height);
    same_as_whole(&mut window, "the sign turned");
    let (job, send) = held.borrow_mut().remove(0);
    send.send(work_image(job)).unwrap();
    window.turn();
    same_as_whole(&mut window, "the work done");
    window.advance(std::time::Duration::from_secs(5));
    assert!(!window.app.resizing_picture());
}

#[test]
fn work_nothing_is_shown_for_keeps_no_clock_running() {
    let mut window = painting(Tool::Brush, 1);
    window.advance(std::time::Duration::from_secs(5));
    let idle = window.app.wait(5_000);
    let held = hold_work(&mut window.app_mut().app.copy_work);
    window.chord(CTRL, Keysym::c);
    assert!(window.app.copy_work.busy());
    assert_eq!(
        window.app.wait(5_000),
        idle,
        "the worker rings when it is done, so nothing looks in on it"
    );
    let (job, send) = held.borrow_mut().remove(0);
    send.send(work_copy(job)).unwrap();
    window.turn();
    assert!(!window.app.copy_work.busy());
    assert_eq!(
        window.app.status.text(),
        "Copied 800 × 600 to the clipboard"
    );
}

#[test]
fn the_layout_is_kept_until_something_it_depends_on_changes() {
    let _appearance = AppearanceGuard::new();
    let mut app = super::tests::app();
    let kept = app.layout();
    assert!(Rc::ptr_eq(&kept, &app.layout()));
    app.pointer_moved(500.0, 400.0);
    assert!(Rc::ptr_eq(&kept, &app.layout()));
    app.choose_tool(Tool::Star);
    let starred = app.layout();
    assert!(!Rc::ptr_eq(&kept, &starred));
    assert!(!starred.star_points.is_empty());
    app.resized(900, 700, 1);
    assert_eq!(app.layout().window, Rect::new(0, 0, 900, 700));
    let mut larger = seeddesk_ui::appearance::current();
    larger.preferences.text_size = seeddesk_ui::appearance::TextSize::LARGEST;
    let before = app.layout();
    seeddesk_ui::appearance::adopt(larger);
    assert!(app.layout().toolbar.height > before.toolbar.height);
    assert_eq!(
        *app.layout(),
        Layout::scrolled(app.width, app.height, app.tool, app.column_scroll)
    );
}
