//! Real contact arbitration and the canonical text-input peer share one field path.
use super::pen;
use crate::{
    field::Field,
    field_input,
    geom::Rect,
    shell::{test::TestWindow, *},
    test_harness::{forward_tablet_as_pointer, open_app, MONO_10},
};

#[derive(Clone, Copy)]
enum Route {
    Ordinary,
    Forwarded,
    Canvas,
}
struct Form {
    fields: [Field; 2],
    active: Option<usize>,
    route: Route,
    resets: usize,
    releases: usize,
    pens: Vec<TabletToolEvent>,
}
impl field_input::Host for Form {
    fn text_field(&self) -> Option<field_input::View<'_>> {
        let index = self.active?;
        Some(field_input::View {
            field: &self.fields[index],
            text: &MONO_10,
            area: Rect::new(0, index as i32 * 40, 150, 40),
            size: 14.,
        })
    }
    fn text_field_mut(&mut self) -> Option<&mut Field> {
        self.active.map(|index| &mut self.fields[index])
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        self.active = (0..2)
            .find(|index| Rect::new(0, index * 40, 150, 40).holds(x, y))
            .map(|i| i as usize);
        self.active.is_some()
    }
}
impl Application for Form {
    type Fields<'a> = &'a mut Self;
    fn fields(&mut self, _: WindowId) -> &mut Self {
        self
    }
    fn paint(&mut self, _: WindowId, _: &mut Frame<'_>) {}
    fn pointer(&mut self, _: &mut Desk<Self>, _: WindowId, event: &PointerEvent) -> bool {
        if matches!(
            event.kind,
            PointerEventKind::Release {
                button: BTN_LEFT,
                ..
            }
        ) {
            self.releases += 1;
        }
        false
    }
    fn text_input_reset(&mut self, _: &mut Desk<Self>, _: WindowId) {
        self.resets += 1;
    }
    fn tablet_tool(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        event: TabletToolEvent,
    ) -> bool {
        self.pens.push(event);
        match self.route {
            Route::Ordinary => return false,
            Route::Canvas => return true,
            Route::Forwarded => forward_tablet_as_pointer(desk, window, &event, true),
        }
        true
    }
}
fn open(route: Route) -> TestWindow<Form> {
    open_app(
        "contact-composition-probe",
        Window::new("Fields", 200, 120),
        Form {
            fields: [Field::new("abcdefgh"), Field::new("second")],
            active: Some(0),
            route,
            resets: 0,
            releases: 0,
            pens: Vec::new(),
        },
    )
}
fn down(w: &mut TestWindow<Form>, route: Option<Route>, at: (f64, f64)) {
    if let Some(route) = route {
        w.route = route;
        let mut event = pen(TabletToolEventKind::ProximityIn { serial: 90 });
        event.sample.position = Some(at);
        w.tablet_tool(event);
        event.kind = TabletToolEventKind::Down { serial: 91 };
        w.tablet_tool(event);
    } else {
        w.touch(Touch::Down {
            id: 1,
            serial: 91,
            time: 10,
            position: at,
        });
    }
}
fn cancel(w: &mut TestWindow<Form>, tablet: bool) {
    if tablet {
        w.tablet_tool(pen(TabletToolEventKind::Cancel));
    } else {
        w.touch(Touch::Cancel);
    }
}
#[track_caller]
fn preedit(w: &mut TestWindow<Form>) {
    let serial = w.text_input_serial();
    w.text_input_preedit("候補", 0, 6).text_input_done(serial);
    assert_eq!(w.fields[0].preedit().unwrap().text, "候補");
}

#[test]
fn accepted_control_contacts_reset_composition_even_at_the_same_caret() {
    for route in [None, Some(Route::Ordinary), Some(Route::Forwarded)] {
        let mut w = open(route.unwrap_or(Route::Ordinary));
        w.fields[0].place_caret(2, false);
        w.turn();
        preedit(&mut w);
        let old = w.text_input_context().unwrap().target;
        let serial = w.text_input_serial();
        let resets = w.resets;
        w.text_input_commit("stale");
        down(&mut w, route, (24., 20.));
        assert_eq!(w.fields[0].caret(), 2);
        assert!(w.fields[0].preedit().is_none());
        assert_eq!(w.resets, resets + 1);
        let current = w.text_input_context().unwrap().target;
        assert_eq!(current.identity, old.identity);
        assert_ne!(current.revision, old.revision);
        assert_eq!(w.shell.desk.press_serial, Some(91));
        w.text_input_done(serial);
        assert_eq!(w.fields[0].text(), "abcdefgh");
        let serial = w.text_input_serial();
        w.text_input_commit("界").text_input_done(serial);
        assert_eq!(w.fields[0].text(), "ab界cdefgh");
        cancel(&mut w, route.is_some());
    }
}

#[test]
fn queued_composition_cannot_follow_a_contact_to_another_field_or_caret() {
    for route in [None, Some(Route::Ordinary), Some(Route::Forwarded)] {
        for at in [(64., 20.), (24., 60.)] {
            let mut w = open(route.unwrap_or(Route::Ordinary));
            preedit(&mut w);
            let serial = w.text_input_serial();
            w.text_input_commit("stale");
            down(&mut w, route, at);
            w.text_input_done(serial);
            assert_eq!(w.fields[0].text(), "abcdefgh");
            assert_eq!(w.fields[1].text(), "second");
            assert!(w.fields.iter().all(|f| f.preedit().is_none()));
            cancel(&mut w, route.is_some());
        }
    }
}

#[test]
fn cancelling_a_composing_contact_releases_selection_without_a_button_release() {
    for route in [None, Some(Route::Ordinary), Some(Route::Forwarded)] {
        let mut w = open(route.unwrap_or(Route::Ordinary));
        preedit(&mut w);
        down(&mut w, route, (24., 20.));
        if route.is_some() {
            let mut e = pen(TabletToolEventKind::Motion);
            e.sample.position = Some((64., 20.));
            w.tablet_tool(e);
        } else {
            w.touch(Touch::Motion {
                id: 1,
                time: 11,
                position: (64., 20.),
            });
        }
        assert!(w.fields[0].has_selection());
        cancel(&mut w, route.is_some());
        assert!(!w.fields[0].dragging());
        let selection = w.fields[0].selection();
        w.move_to(130., 20.);
        assert_eq!(w.fields[0].selection(), selection);
        assert_eq!(w.releases, 0);
        assert!(!w.shell.desk.primary_button_pressed());
    }
}

#[test]
fn blocked_mouse_and_rejected_rich_tool_cannot_reset_the_owners_composition() {
    let mut w = open(Route::Forwarded);
    down(&mut w, None, (24., 20.));
    preedit(&mut w);
    let target = w.text_input_context().unwrap().target;
    let resets = w.resets;
    let serial = w.text_input_serial();
    w.text_input_commit("界");
    w.move_to(64., 60.).press(BTN_LEFT);
    down(&mut w, Some(Route::Forwarded), (64., 60.));
    assert_eq!(w.text_input_context().unwrap().target, target);
    assert_eq!(w.resets, resets);
    assert_eq!(w.active, Some(0));
    assert_eq!(w.fields[0].preedit().unwrap().text, "候補");
    assert!(w.shell.desk.tablet_tool_input_suppressed(TabletToolId(9)));
    assert_eq!(w.pens.last().unwrap().sample.pressure, Some(0.7));
    w.text_input_done(serial);
    assert_eq!(w.fields[0].text(), "ab界cdefgh");
    w.touch(Touch::Cancel);
    let target = w.text_input_context().unwrap().target;
    let resets = w.resets;
    w.move_to(64., 60.).release(BTN_LEFT);
    w.tablet_tool(pen(TabletToolEventKind::Motion));
    assert_eq!(w.text_input_context().unwrap().target, target);
    assert_eq!(w.resets, resets);
    assert_eq!(w.active, Some(0));
    w.tablet_tool(pen(TabletToolEventKind::Cancel));
}

#[test]
fn rich_canvas_strokes_preserve_composition_until_focus_or_window_cleanup() {
    for close in [false, true] {
        let mut w = open(Route::Canvas);
        let own = w.window();
        let other = w.shell.desk.open(Window::new("Other", 200, 120)).unwrap();
        preedit(&mut w);
        let target = w.text_input_context().unwrap().target;
        down(&mut w, Some(Route::Canvas), (24., 20.));
        assert_eq!(w.text_input_context().unwrap().target, target);
        assert!(w.fields[0].preedit().is_some());
        assert!(w.shell.desk.tablet_tool_owns_input(TabletToolId(9)));
        let serial = w.text_input_serial();
        w.text_input_commit("stale");
        if close {
            w.shell.desk.close(own);
            w.turn();
            assert!(w.is_open(other));
        } else {
            w.focus(false);
        }
        assert!(w.text_input_context().is_none(), "close={close}");
        assert!(w.fields[0].preedit().is_none(), "close={close}");
        assert!(!w.shell.desk.pointer_input_occupied(), "close={close}");
        assert!(
            matches!(w.pens.last().unwrap().kind, TabletToolEventKind::Cancel),
            "close={close}"
        );
        w.text_input_done(serial);
        assert_eq!(w.fields[0].text(), "abcdefgh", "close={close}");
    }
}
