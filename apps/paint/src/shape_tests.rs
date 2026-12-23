//! Boxes with rounded corners, broken outlines, and what chooses them beside the tools.
use super::*;
use crate::test_support::{at, open_window, RED};
use crate::tool::Corners;
use crate::view::Layout;
use crate::Paint;
use seeddesk_app_window::shell::test::{TestWindow, NONE};

const BOX: ((i32, i32), (i32, i32)) = ((20, 20), (119, 89));

fn drawn(tool: Tool, settings: Settings) -> Image {
    let mut image = Image::new(140, 110, image::WHITE).unwrap();
    let settings = Settings {
        colour: RED,
        ..settings
    };
    tool.shape(&mut image, BOX.0, BOX.1, settings).unwrap();
    image
}

fn inked(image: &Image) -> Vec<(i32, i32)> {
    (0..image.height())
        .flat_map(|y| (0..image.width()).map(move |x| (x, y)))
        .filter(|(x, y)| image.pixel(*x, *y) != image::WHITE)
        .collect()
}

#[test]
fn a_boxs_corners_are_rounded_as_far_as_chosen_filled_and_outlined_and_tilted() {
    for filled in [false, true] {
        for tilt in [0, 30] {
            let with = |corners| {
                drawn(
                    Tool::Rectangle,
                    Settings {
                        filled,
                        tilt,
                        corners,
                        ..Settings::default()
                    },
                )
            };
            let [sharp, slight, round] = Corners::ALL.map(with);
            if tilt == 0 {
                // What stands on the diagonal of the corner goes further in with each.
                let first = |image: &Image| {
                    (0..60)
                        .find(|step| image.pixel(18 + step, 18 + step) != image::WHITE)
                        .unwrap()
                };
                assert!(first(&sharp) < first(&slight) && first(&slight) < first(&round));
                assert!((4..=9).contains(&(first(&round) - first(&sharp))));
                // The middles of the sides stay where they are.
                for image in [&sharp, &slight, &round] {
                    assert_eq!(image.pixel(70, 20), RED);
                    assert_eq!(image.pixel(20, 55), RED);
                    assert_eq!(image.pixel(70, 55) == RED, filled);
                }
            }
            let count = [&sharp, &slight, &round].map(|image| inked(image).len());
            assert!(count[0] > count[1] && count[1] > count[2], "{count:?}");
        }
    }
}

#[test]
fn a_box_too_small_for_its_corners_is_rounded_into_a_pill_and_no_further() {
    let mut image = Image::new(60, 30, image::WHITE).unwrap();
    let settings = Settings {
        colour: RED,
        filled: true,
        corners: Corners::Round,
        ..Settings::default()
    };
    Tool::Rectangle
        .shape(&mut image, (10, 10), (49, 19), settings)
        .unwrap();
    assert_eq!(image.pixel(10, 10), image::WHITE);
    assert_eq!(image.pixel(10, 14), image.pixel(10, 15));
    assert_ne!(
        image.pixel(10, 14),
        image::WHITE,
        "the middle of its short side"
    );
    assert_eq!(image.pixel(30, 10), RED);
    let mut dot = Image::new(9, 9, image::WHITE).unwrap();
    Tool::Rectangle
        .shape(&mut dot, (4, 4), (4, 4), settings)
        .unwrap();
    assert_ne!(dot.pixel(4, 4), image::WHITE);
}

#[test]
fn a_broken_outline_has_gaps_and_lies_on_the_solid_one() {
    for tool in [Tool::Rectangle, Tool::Ellipse] {
        for corners in Corners::ALL {
            for tilt in [0, -15] {
                let with = |dashes| {
                    drawn(
                        tool,
                        Settings {
                            dashes,
                            corners,
                            tilt,
                            ..Settings::default()
                        },
                    )
                };
                let solid = with(Dashes::Solid);
                for dashes in [Dashes::Dashed, Dashes::Dotted] {
                    let broken = with(dashes);
                    let (all, some) = (inked(&solid).len(), inked(&broken).len());
                    assert!(
                        some * 10 < all * 9 && some * 4 > all,
                        "{tool:?} {corners:?} {tilt} {dashes:?}: {some} of {all}"
                    );
                    // Nothing of it strays more than a pixel from where the solid one is.
                    for (x, y) in inked(&broken) {
                        let near = (-1..=1).any(|dy| {
                            (-1..=1).any(|dx| solid.pixel(x + dx, y + dy) != image::WHITE)
                        });
                        assert!(near, "{tool:?} {corners:?} {tilt} {dashes:?} at {x},{y}");
                    }
                    // It goes all the way round.
                    for (x, y) in [(70, 20), (119, 55), (70, 89), (20, 55)] {
                        if tilt != 0 {
                            continue;
                        }
                        let near = (-12..=12).any(|by| {
                            broken.pixel(x + by, y) == RED || broken.pixel(x, y + by) == RED
                        });
                        assert!(near, "{tool:?} {corners:?} {dashes:?} round {x},{y}");
                    }
                }
                for ended in [Dashes::Fading, Dashes::Arrow] {
                    assert!(with(ended) == solid, "an outline has no end to {ended:?}");
                }
            }
        }
        let filled = |dashes| {
            drawn(
                tool,
                Settings {
                    dashes,
                    filled: true,
                    ..Settings::default()
                },
            )
        };
        assert!(filled(Dashes::Dashed) == filled(Dashes::Solid));
    }
}

fn window_with(tool: Tool) -> TestWindow<Paint> {
    let mut window = open_window();
    window.with(|paint, desk| {
        paint.app.choose_tool(tool);
        desk.redraw(paint.window);
    });
    window
}

#[test]
fn boxes_and_ovals_offer_the_outlines_they_can_have_and_boxes_their_corners() {
    let mut window = window_with(Tool::Line);
    let arrow = window.app.layout().area_of(Target::Dashes(Dashes::Arrow));
    window.click_in(arrow.expect("a line may be an arrow"));
    for tool in [Tool::Rectangle, Tool::Ellipse] {
        window.with(|paint, _| paint.app.choose_tool(tool));
        let layout = window.app.layout();
        let offered: Vec<Dashes> = layout.dashes.iter().map(|(dashes, _)| *dashes).collect();
        assert_eq!(offered, Dashes::ENDLESS);
        assert_eq!(layout.corners.is_empty(), tool == Tool::Ellipse);
        let top = layout.dashes[0].1.y;
        assert!(
            layout.dashes.iter().all(|(_, area)| area.y == top),
            "in one row"
        );
        assert_eq!(tool.dashes(window.app.settings), Dashes::Solid);
    }
    window.with(|paint, _| paint.app.choose_tool(Tool::Rectangle));
    let layout = window.app.layout();
    window.click_in(layout.area_of(Target::Dashes(Dashes::Dashed)).unwrap());
    for wanted in [
        Corners::Slight,
        Corners::Round,
        Corners::Sharp,
        Corners::Slight,
    ] {
        window.click_in(layout.corners);
        assert_eq!(window.app.settings.corners, wanted);
    }
    let (from, to) = (at(&window.app, 100, 100), at(&window.app, 300, 220));
    window.hold(NONE).drag(from, to, 4);
    let mut expected = Image::new(800, 600, image::WHITE).unwrap();
    let settings = window.app.settings;
    Tool::Rectangle
        .shape(&mut expected, (100, 100), (300, 220), settings)
        .unwrap();
    assert!(window.app.image == expected);
    assert_eq!(settings.dashes, Dashes::Dashed);
}

#[test]
fn pixelate_stands_by_crop_and_resize_on_the_toolbar_and_hides_what_is_chosen() {
    let order = |command| {
        Command::BAR
            .iter()
            .position(|other| *other == command)
            .expect("a button")
    };
    assert_eq!(order(Command::Pixelate), order(Command::Resize) + 1);
    assert_eq!(order(Command::Resize), order(Command::Crop) + 1);
    let mut window = open_window();
    let layout = Layout::of(1100, 760, Tool::Select);
    let button = layout.area_of(Target::Command(Command::Pixelate)).unwrap();
    window.with(|paint, desk| {
        for x in 0..60 {
            paint.app.image.set(100 + x, 100 + x % 40, RED);
        }
        desk.redraw(paint.window);
    });
    let before = window.app.image.clone();
    window.click_in(button);
    assert!(window.app.image == before, "nothing is chosen yet");
    window.with(|paint, desk| {
        paint.app.selection = Some(Rect::new(96, 96, 80, 60));
        desk.redraw(paint.window);
    });
    window.click_in(button);
    assert!(window.app.image != before);
    assert_ne!(window.app.image.pixel(110, 110), RED);
}
