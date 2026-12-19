//! A shared control's face easing in an app's window, on the window's own
//! clock: the test moves it, and nothing else does.

use std::time::Duration;

use seeddesk_ui::appearance::skin::{self, Area, Family, Look, State};
use seeddesk_ui::appearance::theme::{named, Color, ThemeName};
use seeddesk_ui::appearance::{self, Snapshot};

use crate::frames::Damage;
use crate::geom::Rect;
use crate::shell::test::TestWindow;
use crate::shell::{PointerEventKind, Window};
use crate::test_harness::{open_app, TestApp};

const BUTTON: Rect = Rect {
    x: 40,
    y: 40,
    width: 120,
    height: 32,
};
const BACKGROUND: u32 = 0xff10_2030;
const REST: Color = Color::rgb(0x20, 0x20, 0x20);
const HOVER: Color = Color::rgb(0xc0, 0x60, 0x20);

fn probe(theme: &str, reduced_motion: bool) -> TestWindow<TestApp<bool>> {
    let app = TestApp::new(false)
        .on_paint(|hovered, _, frame| {
            let (width, height) = frame.logical();
            let mut canvas = frame.canvas();
            canvas.fill(Rect::new(0, 0, width, height), BACKGROUND);
            let look = Look::new(Family::Widgets).rest(REST).hover(HOVER);
            let state = State::REST.hovered(*hovered);
            crate::looks::paint(&mut canvas, 1.0, |canvas, theme| {
                skin::button(
                    canvas,
                    theme,
                    Area::new(BUTTON.x, BUTTON.y, BUTTON.width, BUTTON.height),
                    &look,
                    state,
                );
            });
        })
        .on_pointer(|hovered, desk, window, event| {
            let (x, y) = event.position;
            let now = match event.kind {
                PointerEventKind::Leave { .. } => false,
                _ => BUTTON.holds(x, y),
            };
            if now != *hovered {
                *hovered = now;
                desk.damage(window, Damage::area(BUTTON));
            }
            false
        });
    let mut window = open_app("motion-probe", Window::new("Probe", 240, 120), app);
    let mut snapshot = Snapshot::default();
    snapshot.preferences.theme = ThemeName::new(theme).expect("a theme name");
    snapshot.preferences.reduced_motion = reduced_motion;
    window.change_appearance(snapshot);
    window
}

fn middle() -> (f64, f64) {
    (
        f64::from(BUTTON.x + BUTTON.width / 2),
        f64::from(BUTTON.y + BUTTON.height / 2),
    )
}

fn face(window: &TestWindow<TestApp<bool>>) -> u32 {
    let (x, y) = middle();
    window.frame().at(x as i32, y as i32)
}

#[test]
fn a_button_s_face_eases_into_the_pointer_and_the_window_then_draws_nothing_more() {
    let hover = named("paper")
        .and_then(|paper| paper.motion.hover)
        .expect("Paper eases its faces");
    let mut window = probe("paper", false);
    assert_eq!(face(&window), REST.argb());
    let (x, y) = middle();
    window.move_to(x, y);
    assert_eq!(
        face(&window),
        REST.argb(),
        "the frame that sees the pointer arrive shows the face the button had"
    );
    window.advance(Duration::from_micros(hover.duration_micros() / 2));
    let halfway = face(&window);
    assert_ne!(halfway, REST.argb(), "it is on its way");
    assert_ne!(halfway, HOVER.argb(), "it has not arrived");
    window.advance(Duration::from_micros(hover.duration_micros()));
    assert_eq!(face(&window), HOVER.argb(), "it arrives at the hover face");
    let painted = window.painted();
    window.advance(Duration::from_secs(2));
    assert_eq!(
        window.painted(),
        painted,
        "a settled face draws nothing more"
    );
    appearance::adopt(Snapshot::default());
}

#[test]
fn under_original_and_under_reduced_motion_a_button_lights_at_once() {
    for (theme, reduced) in [("original", false), ("paper", true)] {
        let mut window = probe(theme, reduced);
        let (x, y) = middle();
        window.move_to(x, y);
        assert_eq!(face(&window), HOVER.argb(), "{theme}");
        let painted = window.painted();
        window.advance(Duration::from_secs(1));
        assert_eq!(window.painted(), painted, "{theme}: nothing more is drawn");
    }
    appearance::adopt(Snapshot::default());
}
