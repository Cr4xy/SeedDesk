//! What a program's output and the cursor repaint, and that repainting a part
//! always leaves the pixels painting all of it would.

use seeddesk_app_drawing::frames::Damage;
use seeddesk_app_window::shell::test::TestWindow;

use crate::app::App;
use crate::geom::Rect;
use crate::layout;
use crate::screen::CursorShape;
use crate::{in_device, in_logical, paint, Terminal, BLINK};

fn feed(app: &mut App, bytes: &[u8]) {
    app.tab_mut().expect("a tab").screen.feed(bytes);
    app.output_changed = true;
}

fn area_of(damage: Damage) -> Rect {
    match damage {
        Damage::Area(area) => area,
        other => panic!("expected a part of the window, got {other:?}"),
    }
}

fn window(scale: i32) -> TestWindow<Terminal> {
    let mut window = crate::tests::window();
    window.set_scale(scale).focus(true).turn();
    assert!(!app(&window).redraw);
    window
}

fn app(window: &TestWindow<Terminal>) -> &App {
    &window.app().panes[0].app
}

/// Where the cursor is drawn, in the window's logical pixels.
fn cursor_box(app: &App) -> Rect {
    let layout = layout::compute(app);
    let screen = &app.tab().expect("a tab").screen;
    let cursor = screen.cursor_position();
    let row = cursor.row - screen.first_visible_row();
    in_logical(layout.cell_box(row, cursor.column, 1), app.scale)
}

#[test]
fn a_blink_repaints_the_cursor_alone() {
    for scale in [1, 2] {
        let mut window = window(scale);
        for _ in 0..4 {
            let painted = window.painted();
            window.advance(BLINK);
            assert_eq!(window.painted(), painted + 1);
            assert_eq!(
                window.repainted(),
                Damage::Area(cursor_box(app(&window))),
                "scale {scale}"
            );
            let shown = window.frame();
            assert!(shown == window.repaint(), "scale {scale}");
        }
    }
}

#[test]
fn painting_the_cursor_touches_no_other_pixel() {
    const UNTOUCHED: u8 = 0x5a;
    let mut app = App::for_test();
    app.resized(600, 400);
    feed(&mut app, b"prompt$ ");
    assert_eq!(app.take_damage(), Damage::Everything);
    let (width, height) = (app.width, app.height);
    let mut bytes = vec![UNTOUCHED; (width * height * 4) as usize];
    paint::frame(&mut paint::canvas(&mut bytes, width, height), &mut app);
    app.painted(true);
    assert!(app.blink());
    let area = area_of(app.take_damage());
    assert_eq!(area, layout::compute(&app).cell_box(0, 8, 1));
    bytes.fill(UNTOUCHED);
    paint::frame(
        &mut paint::damaged_canvas(&mut bytes, width, height, area),
        &mut app,
    );
    for y in 0..height {
        for x in 0..width {
            let at = ((y * width + x) * 4) as usize;
            let touched = bytes[at..at + 4] != [UNTOUCHED; 4];
            assert_eq!(touched, area.holds_pixel(x, y), "({x}, {y})");
        }
    }
}

#[test]
fn output_repaints_its_own_cells_and_everything_else_the_window() {
    let mut app = App::for_test();
    app.resized(900, 600);
    let layout = layout::compute(&app);
    let whole = |app: &mut App| {
        assert_eq!(app.take_damage(), Damage::Everything);
        app.painted(true);
        assert_eq!(app.take_damage(), Damage::Nothing);
    };
    whole(&mut app);

    feed(&mut app, b"l");
    let typed = area_of(app.take_damage());
    let cell = layout.cell;
    assert!(typed.height <= cell.height * 3 && typed.width <= cell.advance * 10);
    assert_eq!(
        typed.intersect(layout.cell_box(0, 0, 2)),
        layout.cell_box(0, 0, 2)
    );
    app.painted(false);

    feed(&mut app, b"\x1b7\x1b[12;3Hdone 40%\x1b8");
    let status = area_of(app.take_damage());
    assert!(status.height <= cell.height * 3 && status.width <= cell.advance * 14);
    assert_eq!(
        status.intersect(layout.cell_box(11, 2, 8)),
        layout.cell_box(11, 2, 8)
    );
    feed(&mut app, b"\x1b7\x1b[12;3Hdone 40%\x1b8");
    assert_eq!(app.take_damage(), Damage::Nothing);
    // Output of a tab that is not showing changes nothing either.
    app.open_detached_tab();
    whole(&mut app);
    app.tabs[0].screen.feed(b"elsewhere");
    app.output_changed = true;
    assert_eq!(app.take_damage(), Damage::Nothing);

    app.tabs[0].screen.feed(b"\x1b]0;a new title\x07");
    app.output_changed = true;
    assert_eq!(app.take_damage(), Damage::Everything);
    app.painted(true);
    app.select_tab(0);
    whole(&mut app);
    feed(&mut app, &b"\r\n".repeat(layout.rows));
    assert_eq!(app.take_damage(), Damage::Everything, "it scrolled");
    app.painted(true);
    feed(&mut app, b"\x1b[?5h");
    assert_eq!(app.take_damage(), Damage::Everything, "reverse video");
    app.painted(true);
    app.focus_changed(false);
    whole(&mut app);
    app.resized(880, 600);
    whole(&mut app);
    app.rescaled(2);
    whole(&mut app);
    app.open_search();
    whole(&mut app);
    feed(&mut app, b"while searching");
    assert_eq!(app.take_damage(), Damage::Everything);
}

/// Output a frame already shows although nobody was told of it is told of
/// after: the other frames do not show it.
#[test]
fn output_painted_before_it_was_told_of_is_repainted_everywhere() {
    let mut app = App::for_test();
    app.resized(600, 400);
    assert_eq!(app.take_damage(), Damage::Everything);
    app.painted(true);
    feed(&mut app, b"early");
    app.painted(false);
    assert_eq!(app.take_damage(), Damage::Everything);
    app.painted(true);
    assert_eq!(app.take_damage(), Damage::Nothing);
}

#[test]
fn text_typed_in_a_window_is_painted_as_a_whole_repaint_paints_it() {
    for scale in [1, 2] {
        let mut window = window(scale);
        let mut parts = 0;
        for text in [
            "g",
            "y",
            "\u{6f22}",
            "e\u{301}",
            "\x1b[1;3mjW\x1b[0m",
            "\u{1f3a8}",
            "\x1b[4mq\x1b[0m",
            "\u{8}\u{8}",
            "\x1b[K",
            "\u{2502}",
            "\x1b[41m \x1b[0m",
            "\r",
            "\x1b[3 q",
            "\x1b[5 q",
        ] {
            let painted = window.painted();
            window.with(|terminal, _| {
                terminal.panes[0].app.tabs[0].hold_output_for_test(text.as_bytes());
            });
            window.turn();
            if window.painted() > painted {
                parts += u32::from(matches!(window.repainted(), Damage::Area(_)));
            }
            let shown = window.frame();
            assert!(shown == window.repaint(), "{text:?} at scale {scale}");
        }
        assert!(parts >= 10, "{parts} partial frames at scale {scale}");
    }
}

/// A window drawing into several frames in no particular order, over a long
/// run of everything a program and a person do: each frame, caught up by its
/// own stale part alone, is the picture painting all of it makes.
#[test]
fn any_run_of_partial_frames_ends_at_the_pixels_of_whole_ones() {
    for (seed, scale) in [(1_u32, 1), (2, 2), (3, 3), (4, 1)] {
        let mut app = App::for_test();
        app.rescaled(scale);
        app.resized(420 * scale, 260 * scale);
        let mut state = seed;
        let mut random = |below: u32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) % below
        };
        let mut frames: Vec<(Vec<u8>, Damage)> = Vec::new();
        let mut parts = 0;
        for step in 0..400 {
            let (width, height) = (app.width, app.height);
            for _ in 0..1 + random(3) {
                act(&mut app, &mut random);
            }
            let damage = match app.take_damage() {
                Damage::Area(area) => Damage::Area(in_logical(area, scale)),
                other => other,
            };
            assert_eq!((app.width, app.height), (width, height));
            for (_, stale) in &mut frames {
                *stale = stale.with(damage);
            }
            // A frame still with the compositor, and one drawn later.
            if random(4) == 0 {
                continue;
            }
            let index = random(3) as usize;
            while frames.len() <= index {
                let bytes = vec![0_u8; (width * height * 4) as usize];
                frames.push((bytes, Damage::Everything));
            }
            let (bytes, stale) = &mut frames[index];
            match std::mem::take(stale) {
                Damage::Nothing => {}
                Damage::Area(area) => {
                    parts += 1;
                    paint::frame(
                        &mut paint::damaged_canvas(bytes, width, height, in_device(area, scale)),
                        &mut app,
                    );
                    app.painted(false);
                }
                Damage::Everything => {
                    paint::frame(&mut paint::canvas(bytes, width, height), &mut app);
                    app.painted(true);
                }
            }
            let mut whole = vec![0_u8; bytes.len()];
            paint::frame(&mut paint::canvas(&mut whole, width, height), &mut app);
            assert!(*bytes == whole, "seed {seed}, step {step}");
        }
        assert!(parts > 60, "only {parts} frames were painted in part");
    }
}

fn act(app: &mut App, random: &mut impl FnMut(u32) -> u32) {
    const TEXT: [&str; 12] = [
        "a",
        "jgyq",
        "\u{6f22}\u{5b57}",
        "\u{1f3a8}",
        "e\u{301}\u{323}",
        "\u{c5}\u{1e9}",
        "WM@#",
        "\u{2502}\u{2500}\u{2588}",
        "\u{e0b0}",
        "  ",
        "\u{fb01}",
        "f\u{30a}",
    ];
    const STYLES: [&str; 8] = [
        "\x1b[0m",
        "\x1b[1m",
        "\x1b[3m",
        "\x1b[1;3m",
        "\x1b[4;9m",
        "\x1b[7m",
        "\x1b[42;31m",
        "\x1b[8m",
    ];
    match random(34) {
        0..=9 => {
            let text = TEXT[random(TEXT.len() as u32) as usize];
            feed(app, text.as_bytes());
        }
        10..=12 => feed(app, STYLES[random(STYLES.len() as u32) as usize].as_bytes()),
        13..=16 => {
            let (row, column) = (1 + random(16), 1 + random(60));
            feed(app, format!("\x1b[{row};{column}H").as_bytes());
        }
        17..=20 => {
            app.blink();
        }
        21 => feed(app, b"\x1b[K"),
        22 => feed(app, b"\x1b[2P\x1b[3@"),
        23 => feed(app, b"\x1b[4;9r\x1b[9;1H\n\x1b[r"),
        24 => feed(app, format!("\x1b[{} q", random(7)).as_bytes()),
        25 => feed(
            app,
            if random(2) == 0 {
                b"\x1b[?25l"
            } else {
                b"\x1b[?25h"
            },
        ),
        26 => feed(
            app,
            if random(2) == 0 {
                b"\x1b[?1049h"
            } else {
                b"\x1b[?1049l"
            },
        ),
        27 => feed(app, b"\r\n"),
        28 => feed(app, format!("\x1b]0;title {}\x07", random(3)).as_bytes()),
        29 => feed(app, b"\x1b[L\x1b[M"),
        30 => app.focus_changed(random(3) > 0),
        31 => {
            // Over part of a line, as a press and a drag leave one.
            let layout = layout::compute(app);
            let from = layout.cell_box(random(6) as usize, random(20) as usize, 1);
            app.pointer_moved(f64::from(from.x) + 1.0, f64::from(from.y) + 1.0);
            app.press(1 + random(3));
            app.release();
            app.redraw = true;
        }
        32 => {
            if let Some(tab) = app.tab_mut() {
                tab.screen.scroll_view(if random(2) == 0 { 2 } else { -2 });
            }
            app.redraw = true;
        }
        _ => {
            if let Some(tab) = app.tab_mut() {
                tab.screen.modes.cursor_shape =
                    [CursorShape::Block, CursorShape::Underline, CursorShape::Bar]
                        [random(3) as usize];
            }
            app.output_changed = true;
        }
    }
}
