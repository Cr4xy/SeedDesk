use super::{test::TestWindow, *};
use crate::test_harness::{
    forward_tablet_as_pointer, open_app, SingleField, TestApp, TestHost, MONO_10,
};
#[path = "input_composition_tests.rs"]
mod composition;
#[derive(Default)]
struct Probe {
    pointers: Vec<(WindowId, PointerEventKind)>,
    positions: Vec<(WindowId, (f64, f64))>,
    touches: Vec<(WindowId, Touch)>,
    pens: Vec<TabletToolEvent>,
    pen_suppressed: Vec<bool>,
    rich: bool,
}
impl Probe {
    fn presses(&self) -> usize {
        self.pointers
            .iter()
            .filter(|(_, e)| matches!(e, PointerEventKind::Press { .. }))
            .count()
    }
    fn releases(&self) -> usize {
        self.pointers
            .iter()
            .filter(|(_, e)| matches!(e, PointerEventKind::Release { .. }))
            .count()
    }
}
fn touch_down(id: i32, serial: u32, time: u32, position: (f64, f64)) -> Touch {
    Touch::Down {
        id,
        serial,
        time,
        position,
    }
}
fn touch_up(id: i32, serial: u32, time: u32) -> Touch {
    Touch::Up { id, serial, time }
}
fn pen_btn(serial: u32, button: u32, pressed: bool) -> TabletToolEvent {
    pen(TabletToolEventKind::Button {
        serial,
        button,
        pressed,
    })
}
fn window(rich: bool) -> TestWindow<TestApp<Probe>> {
    open_app(
        "input-probe",
        Window::new("Input", 200, 100),
        TestApp::new(Probe {
            rich,
            ..Default::default()
        })
        .on_pointer(|s, _, w, event| {
            s.pointers.push((w, event.kind.clone()));
            s.positions.push((w, event.position));
            false
        })
        .on_touch(|s, _, w, event| {
            s.touches.push((w, event));
            s.rich
        })
        .on_tablet_tool(|s, desk, _, event| {
            s.pens.push(event);
            s.pen_suppressed
                .push(desk.tablet_tool_input_suppressed(event.tool));
            s.rich
        }),
    )
}
fn pen(kind: TabletToolEventKind) -> TabletToolEvent {
    TabletToolEvent {
        tool: TabletToolId(9),
        tool_type: TabletToolType::Eraser,
        capabilities: TabletCapabilities {
            pressure: true,
            tilt: true,
            ..Default::default()
        },
        hardware_serial: Some(0),
        hardware_id: None,
        time: 8,
        changed: TabletAxes {
            pressure: true,
            tilt: true,
            ..Default::default()
        },
        kind,
        sample: TabletToolSample {
            position: Some((10., 20.)),
            pressure: Some(0.7),
            tilt: Some((15., -20.)),
            proximity: true,
            down: true,
            ..Default::default()
        },
    }
}
#[test]
fn touch_cancel_and_surface_ownership_use_the_native_route() {
    let mut w = window(false);
    let first = w.window();
    w.touch(touch_down(1, 7, 1, (10., 20.)));
    let second = w.shell.desk.open(Window::new("Second", 100, 100)).unwrap();
    w.point_into(second).touch(Touch::Motion {
        id: 1,
        time: 2,
        position: (80., 90.),
    });
    assert!(w
        .shell
        .app
        .pointers
        .iter()
        .all(|(owner, _)| *owner == first));
    w.touch(Touch::Cancel).touch(touch_up(1, 8, 3));
    assert!(matches!(
        w.shell.app.pointers.last().unwrap().1,
        PointerEventKind::Leave { .. }
    ));
    assert_eq!(w.shell.app.releases(), 0);
}
#[test]
fn rich_claims_are_sticky_and_focus_cleanup_cannot_duplicate_strokes() {
    let mut w = window(true);
    w.touch(touch_down(1, 7, 1, (10., 20.)));
    w.shell.app.rich = false;
    w.touch(Touch::Motion {
        id: 1,
        time: 2,
        position: (30., 40.),
    })
    .touch(touch_up(1, 8, 3));
    assert!(w.shell.app.pointers.is_empty());
    w.shell.app.rich = true;
    w.tablet_tool(pen(TabletToolEventKind::ProximityIn { serial: 9 }));
    w.shell.app.rich = false;
    w.tablet_tool(pen(TabletToolEventKind::Down { serial: 10 }))
        .tablet_tool(pen_btn(11, 331, true))
        .tablet_tool(pen(TabletToolEventKind::Motion));
    assert_eq!(
        w.shell.app.pens.last().unwrap().sample.tilt,
        Some((15., -20.))
    );
    assert_eq!(w.shell.app.pens.last().unwrap().sample.pressure, Some(0.7));
    assert!(w.shell.app.pointers.is_empty());
    w.focus(true).focus(false);
    assert!(!w.shell.desk.pointer_input_occupied());
    assert!(matches!(
        w.shell.app.pens.last().unwrap().kind,
        TabletToolEventKind::Cancel
    ));
    w.tablet_tool(pen(TabletToolEventKind::Up));
    assert!(w.shell.app.pointers.is_empty());
}
#[test]
fn ordinary_pen_controls_get_exactly_one_press_and_release() {
    let mut w = window(false);
    w.tablet_tool(pen(TabletToolEventKind::ProximityIn { serial: 9 }));
    w.shell.app.rich = true; // A later response cannot switch an ordinary-control route.
    w.tablet_tool(pen(TabletToolEventKind::Down { serial: 10 }))
        .tablet_tool(pen(TabletToolEventKind::Motion))
        .tablet_tool(pen(TabletToolEventKind::Up))
        .tablet_tool(pen(TabletToolEventKind::ProximityOut));
    assert_eq!(w.shell.app.pens.len(), 1);
    assert_eq!(w.shell.app.presses(), 1);
    assert_eq!(w.shell.app.releases(), 1);
}

#[test]
fn mouse_press_blocked_by_touch_or_pen_stays_blocked_until_its_release() {
    for tablet in [false, true] {
        let mut w = window(false);
        w.move_to(30., 40.);
        if tablet {
            w.tablet_tool(pen(TabletToolEventKind::ProximityIn { serial: 9 }))
                .tablet_tool(pen(TabletToolEventKind::Down { serial: 10 }));
        } else {
            w.touch(touch_down(1, 10, 1, (10., 20.)));
        }
        let contact_serial = w.shell.desk.press_serial;
        w.press(BTN_LEFT);
        assert!(w.shell.desk.pointer_buttons.contains(&BTN_LEFT));
        assert_eq!(w.shell.desk.press_serial, contact_serial);
        if tablet {
            w.tablet_tool(pen(TabletToolEventKind::Up))
                .tablet_tool(pen(TabletToolEventKind::ProximityOut));
        } else {
            w.touch(touch_up(1, 11, 2));
        }
        let count = w.shell.app.pointers.len();
        // A fresh contact cannot take the still-held physical mouse button.
        w.touch(touch_down(2, 12, 3, (50., 60.)));
        assert_eq!(w.shell.app.pointers.len(), count);
        w.release(BTN_LEFT);
        assert!(w.shell.desk.pointer_buttons.is_empty());
        assert_eq!(w.shell.app.presses(), 1);
        assert_eq!(w.shell.app.releases(), 1);
        w.touch(touch_up(2, 13, 4));
        assert_eq!(w.shell.app.releases(), 1);
        // Once both physical lifetimes end, ordinary input works again.
        w.press(BTN_LEFT).release(BTN_LEFT);
        assert_eq!(w.shell.app.releases(), 2);
    }
}

#[test]
fn native_hover_target_and_enter_serial_survive_contact_and_focus_cleanup() {
    let mut w = window(false);
    let first = w.window();
    w.move_to(30., 40.)
        .focus(true)
        .touch(touch_down(1, 91, 1, (10., 20.)));
    let second = w.shell.desk.open(Window::new("Second", 100, 100)).unwrap();
    w.point_into(second).move_to(60., 70.).move_to(65., 75.);
    assert_eq!(w.shell.desk.pointed, Some(second));
    assert!(!w
        .shell
        .app
        .pointers
        .iter()
        .any(|(owner, event)| *owner == second && matches!(event, PointerEventKind::Enter { .. })));
    // Cancelling the original surface restores current native hover, with
    // the genuine mouse enter serial rather than the touch source serial.
    w.point_into(first).focus(false);
    let (owner, event) = w.shell.app.pointers.last().unwrap();
    assert_eq!(*owner, second);
    assert!(matches!(event, PointerEventKind::Enter { serial } if *serial != 91));
    assert_eq!(w.shell.desk.pointed, Some(second));
    assert_eq!(w.shell.desk.focus, None);
    assert_eq!(w.shell.app.positions.last(), Some(&(second, (65., 75.))));
}

fn field_window(id: &str, rich_only: bool) -> TestWindow<TestApp<SingleField>> {
    open_app(
        id,
        Window::new("Field", 200, 100),
        TestApp::new(
            SingleField::new(crate::geom::Rect::new(0, 0, 150, 40), 14., &MONO_10)
                .with_text("abcdefgh")
                .focusable(),
        )
        .on_fields(|f, _| TestHost::Single(f))
        .on_tablet_tool(move |_, desk, window, event| {
            if !rich_only {
                forward_tablet_as_pointer(desk, window, &event, false);
            }
            true
        }),
    )
}
#[test]
fn a_rich_tool_can_forward_control_actions_through_fields_and_cancel_the_hold() {
    let mut w = field_window("rich-field-probe", false);
    w.focus(true);
    let mut e = pen(TabletToolEventKind::ProximityIn { serial: 1 });
    e.sample.position = Some((24., 20.));
    w.tablet_tool(e);
    e.kind = TabletToolEventKind::Down { serial: 2 };
    w.tablet_tool(e);
    assert_eq!(w.field.caret(), 2);
    e.kind = TabletToolEventKind::Motion;
    e.sample.position = Some((64., 20.));
    w.tablet_tool(e);
    assert!(w.field.has_selection());
    e.kind = TabletToolEventKind::Cancel;
    w.tablet_tool(e);
    let selection = w.field.selection();
    w.move_to(90., 20.);
    assert_eq!(
        w.field.selection(),
        selection,
        "a cancelled tool cannot keep dragging the field"
    );
}

#[test]
fn rich_drawing_blocks_mouse_fields_and_competing_contacts_until_owned_holds_end() {
    let mut w = field_window("rich-drawing-field-probe", true);
    w.focus(true);
    let caret = w.field.caret();
    w.tablet_tool(pen(TabletToolEventKind::ProximityIn { serial: 1 }))
        .tablet_tool(pen(TabletToolEventKind::Down { serial: 2 }))
        .tablet_tool(pen(TabletToolEventKind::Button {
            serial: 3,
            button: BTN_RIGHT,
            pressed: true,
        }));
    assert!(w.shell.desk.tablet_tool_owns_input(TabletToolId(9)));
    w.move_to(24., 20.).press(BTN_LEFT);
    assert!(!w.active, "the blocked mouse cannot focus the shared field");
    assert_eq!(w.field.caret(), caret);
    w.touch(Touch::Down {
        id: 1,
        serial: 4,
        time: 2,
        position: (64., 20.),
    });
    assert!(!w.shell.desk.touches.owns_pointer());
    let mut competing = pen(TabletToolEventKind::ProximityIn { serial: 7 });
    competing.tool = TabletToolId(10);
    w.tablet_tool(competing);
    competing.kind = TabletToolEventKind::Down { serial: 8 };
    w.tablet_tool(competing);
    assert!(!w.shell.desk.tablet_tool_owns_input(competing.tool));
    w.tablet_tool(pen(TabletToolEventKind::Up));
    assert!(
        w.shell.desk.tablet_tool_owns_input(TabletToolId(9)),
        "barrel still owns its hold"
    );
    w.release(BTN_LEFT);
    assert!(!w.active);
    w.tablet_tool(pen(TabletToolEventKind::Button {
        serial: 5,
        button: BTN_RIGHT,
        pressed: false,
    }));
    assert!(!w.shell.desk.pointer_input_occupied());
    competing.kind = TabletToolEventKind::Motion;
    w.tablet_tool(competing);
    assert!(
        !w.shell.desk.pointer_input_occupied(),
        "a competing rich tool cannot promote on motion"
    );
    competing.kind = TabletToolEventKind::Removed;
    w.tablet_tool(competing);
    w.touch(Touch::Up {
        id: 1,
        serial: 6,
        time: 3,
    });
    w.move_to(24., 20.).press(BTN_LEFT).release(BTN_LEFT);
    assert!(w.active);
    assert_eq!(w.field.caret(), 2);
}

/// An unplugged mouse ends any active field selection drag (later mouse motion does not resume it),
/// whereas Leave with the button held keeps the drag alive until the pointer returns.
#[test]
fn losing_the_mouse_ends_a_field_selection_drag_and_leaving_does_not() {
    let mut w = field_window("mouse-loss-field-probe", false);
    w.focus(true);
    w.move_to(4., 20.).press(BTN_LEFT).move_to(40., 20.);
    assert!(w.field.dragging());
    w.leave();
    assert!(w.field.dragging(), "a held drag outlives an ordinary leave");
    w.move_to(60., 20.);
    assert!(w.field.dragging());
    let selection = w.field.selection();
    assert_ne!(selection.0, selection.1);

    w.remove_pointer();
    assert!(!w.field.dragging());
    assert_eq!(w.field.selection(), selection, "the selection stays");
    assert_eq!(w.field.text(), "abcdefgh");
    w.move_to(120., 20.).move_to(8., 20.);
    assert_eq!(
        w.field.selection(),
        selection,
        "later motion selects nothing"
    );
    w.press(BTN_LEFT).release(BTN_LEFT);
    assert!(!w.field.has_selection(), "a fresh press works as ever");
}

#[test]
fn a_rich_gesture_rejected_by_mouse_keeps_rejection_through_tip_and_barrel_release() {
    let mut w = window(true);
    w.move_to(30., 40.).press(BTN_LEFT);
    w.tablet_tool(pen(TabletToolEventKind::ProximityIn { serial: 1 }))
        .tablet_tool(pen(TabletToolEventKind::Down { serial: 2 }));
    assert!(!w.shell.desk.tablet_tool_owns_input(TabletToolId(9)));
    w.release(BTN_LEFT);
    assert!(w.shell.desk.tablet_tool_input_suppressed(TabletToolId(9)));
    w.tablet_tool(pen_btn(3, 331, true))
        .tablet_tool(pen(TabletToolEventKind::Up));
    assert_eq!(w.shell.app.pen_suppressed.last(), Some(&true));
    assert!(!w.shell.desk.pointer_input_occupied());
    w.tablet_tool(pen_btn(4, 331, false))
        .tablet_tool(pen(TabletToolEventKind::Down { serial: 5 }));
    assert!(w.shell.desk.tablet_tool_owns_input(TabletToolId(9)));
    w.tablet_tool(pen(TabletToolEventKind::Cancel));
    assert!(!w.shell.desk.pointer_input_occupied());
    assert_eq!(w.shell.app.presses(), 1);
    assert_eq!(w.shell.app.releases(), 1);
}

#[test]
fn ordinary_tablet_buttons_keep_logical_codes_and_source_serials() {
    let mut w = window(false);
    w.tablet_tool(pen(TabletToolEventKind::ProximityIn { serial: 1 }));
    w.tablet_tool(pen_btn(11, BTN_RIGHT, true));
    assert!(w.shell.app.pointers.iter().any(|(_, e)| matches!(
        e,
        PointerEventKind::Press {
            serial: 11,
            button: BTN_RIGHT,
            ..
        }
    )));
    w.tablet_tool(pen_btn(12, BTN_RIGHT, false));
    assert!(w.shell.app.pointers.iter().any(|(_, e)| matches!(
        e,
        PointerEventKind::Release {
            serial: 12,
            button: BTN_RIGHT,
            ..
        }
    )));
    assert_eq!(w.shell.desk.serial(), 12);
    let before = w.shell.app.pointers.len();
    w.tablet_tool(pen_btn(13, 331, true));
    assert_eq!(
        w.shell.app.pointers.len(),
        before,
        "unmapped hardware codes are not guessed locally"
    );
    assert_eq!(w.shell.app.pens.len(), 1);
}
#[test]
fn mapped_primary_barrel_and_tip_emit_one_effective_hold() {
    let mut w = window(false);
    w.tablet_tool(pen(TabletToolEventKind::ProximityIn { serial: 1 }));
    w.tablet_tool(pen_btn(11, BTN_LEFT, true));
    w.tablet_tool(pen(TabletToolEventKind::Down { serial: 12 }));
    w.tablet_tool(pen(TabletToolEventKind::Up));
    assert_eq!(
        w.shell
            .app
            .pointers
            .iter()
            .filter(|(_, e)| matches!(
                e,
                PointerEventKind::Press {
                    button: BTN_LEFT,
                    ..
                }
            ))
            .count(),
        1
    );
    assert_eq!(w.shell.app.releases(), 0);
    w.tablet_tool(pen_btn(13, BTN_LEFT, false));
    assert_eq!(
        w.shell
            .app
            .pointers
            .iter()
            .filter(|(_, e)| matches!(
                e,
                PointerEventKind::Release {
                    button: BTN_LEFT,
                    ..
                }
            ))
            .count(),
        1
    );
}
#[test]
fn tablet_button_cancel_removal_and_competing_sources_cannot_click_or_steal() {
    for terminal in [TabletToolEventKind::Cancel, TabletToolEventKind::Removed] {
        let mut w = window(false);
        w.tablet_tool(pen(TabletToolEventKind::ProximityIn { serial: 1 }));
        w.tablet_tool(pen_btn(11, BTN_LEFT, true));
        w.tablet_tool(pen(terminal));
        assert!(matches!(
            w.shell.app.pointers.last().unwrap().1,
            PointerEventKind::Leave { .. }
        ));
        assert_eq!(w.shell.app.releases(), 0);
        assert!(!w.shell.desk.primary_button_pressed());
    }
    for touch in [false, true] {
        let mut w = window(false);
        if touch {
            w.touch(touch_down(4, 1, 1, (10., 20.)));
        } else {
            w.move_to(10., 20.).press(BTN_MIDDLE);
        }
        let before = w.shell.app.pointers.len();
        w.tablet_tool(pen(TabletToolEventKind::ProximityIn { serial: 2 }));
        w.tablet_tool(pen_btn(3, BTN_RIGHT, true));
        w.tablet_tool(pen(TabletToolEventKind::Motion));
        assert_eq!(w.shell.app.pointers.len(), before);
        if touch {
            w.touch(touch_up(4, 4, 2));
        } else {
            w.release(BTN_MIDDLE);
        }
        let before = w.shell.app.pointers.len();
        w.tablet_tool(pen(TabletToolEventKind::Motion));
        w.tablet_tool(pen_btn(5, BTN_RIGHT, false));
        assert_eq!(
            w.shell.app.pointers.len(),
            before,
            "a held tool is not promoted when another source lets go"
        );
    }
}
#[test]
fn forwarding_outside_a_callback_cannot_reach_a_later_tool_or_other_window() {
    let mut w = window(true);
    let own = w.window();
    w.shell.desk.forward_pointer(
        own,
        PointerEvent {
            position: (10., 20.),
            kind: PointerEventKind::Press {
                serial: 44,
                time: 1,
                button: BTN_LEFT,
            },
        },
    );
    w.tablet_tool(pen(TabletToolEventKind::ProximityIn { serial: 1 }));
    assert!(w.shell.app.pointers.is_empty());
}
