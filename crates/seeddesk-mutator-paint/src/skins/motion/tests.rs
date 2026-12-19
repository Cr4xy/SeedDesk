//! A control's face easing in the window, at moments the test names.

use super::*;
use crate::{Area, Canvas};
use seeddesk_ui::appearance::skin::Family;
use seeddesk_ui::appearance::theme::{named, Color, ThemeName};
use seeddesk_ui::appearance::{self, Snapshot};
use std::time::Duration;

struct Restore(Snapshot);
impl Drop for Restore {
    fn drop(&mut self) {
        appearance::adopt(self.0.clone());
    }
}

fn choosing(theme: &str, reduced_motion: bool) -> Restore {
    let previous = appearance::current();
    let mut snapshot = Snapshot::default();
    snapshot.preferences.theme = ThemeName::new(theme).expect("a theme name");
    snapshot.preferences.reduced_motion = reduced_motion;
    appearance::adopt(snapshot);
    Restore(previous)
}

const REST: Color = Color::rgb(0x20, 0x20, 0x20);
const HOVER: Color = Color::rgb(0xc0, 0x60, 0x20);

fn written(color: Color) -> [u8; 4] {
    let [red, green, blue, _] = color.to_rgba();
    [blue, green, red, 255]
}

fn frame(at: Instant, hovered: bool) -> [u8; 4] {
    let mut pixels = vec![0; 40 * 20 * 4];
    let mut canvas = Canvas::over(&mut pixels, 40, 20, 1.0);
    let look = Look::new(Family::Mutator).rest(REST).hover(HOVER);
    drawing(at, || {
        crate::skins::on(&mut canvas).button(
            Area {
                x: 0,
                y: 0,
                width: 40,
                height: 20,
            },
            &look,
            State::REST.hovered(hovered),
        );
    });
    let at = (10 * 40 + 20) * 4;
    [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
}

#[test]
fn a_button_eases_into_the_pointer_and_the_window_owes_frames_until_it_has_arrived() {
    let _theme = choosing("paper", false);
    let hover = named("paper")
        .and_then(|paper| paper.motion.hover)
        .expect("Paper eases its faces");
    let start = seeddesk_core::clock::behaviour();
    assert_eq!(frame(start, false), written(REST));
    assert!(!owes_a_frame(), "a face at rest owes nothing");
    assert_eq!(
        frame(start, true),
        written(REST),
        "the frame that sees the pointer arrive shows the face it had"
    );
    assert!(owes_a_frame());
    let halfway = frame(
        start + Duration::from_micros(hover.duration_micros() / 2),
        true,
    );
    assert_ne!(halfway, written(REST));
    assert_ne!(halfway, written(HOVER));
    assert!(owes_a_frame());
    assert_eq!(
        frame(start + Duration::from_micros(hover.duration_micros()), true),
        written(HOVER)
    );
    assert!(!owes_a_frame(), "an arrived face owes nothing");
}

#[test]
fn under_original_and_under_reduced_motion_a_face_shows_at_once() {
    for (theme, reduced) in [("original", false), ("paper", true)] {
        let _theme = choosing(theme, reduced);
        let start = seeddesk_core::clock::behaviour();
        frame(start, false);
        assert_eq!(frame(start, true), written(HOVER), "{theme}");
        assert!(!owes_a_frame(), "{theme}");
    }
}

#[test]
fn a_drawing_outside_a_frame_draws_every_look_as_it_is() {
    let _theme = choosing("paper", false);
    let look = Look::new(Family::Mutator).rest(REST).hover(HOVER);
    let area = seeddesk_ui::appearance::skin::Area::new(0, 0, 40, 20);
    let hovered = State::REST.hovered(true);
    assert_eq!(settle(Kind::Button, area, &look, hovered), look);
}
