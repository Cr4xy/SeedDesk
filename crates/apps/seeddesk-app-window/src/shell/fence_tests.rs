//! Window input waits in arrival order while a field awaits background line layout without laying
//! out on the window thread or blocking other windows; this suite steps background layout on the
//! test thread.

use super::test::TestWindow;
use super::{Application, Desk, Frame, Key, Keysym, Window, WindowId};
use crate::field::Field;
use crate::field_input;
use crate::geom::Rect;
use crate::test_harness::{open_app, open_with, FieldSlot};
use crate::text::Text;

const FIELD: Rect = Rect {
    x: 10,
    y: 10,
    width: 300,
    height: 30,
};

/// Holds this thread's background layouts until the test steps them.
struct Held;
impl Held {
    fn new() -> Self {
        field_input::hold_layouts_for_test(true);
        Self
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        while field_input::step_layout_for_test() {}
        field_input::hold_layouts_for_test(false);
    }
}

/// A window of fields, each in its own window or two in one.
struct Long {
    first: WindowId,
    second: Option<WindowId>,
    fields: Vec<Field>,
    /// Which field each window types into.
    active: [usize; 2],
    text: Text,
    /// Keys the window was left by its fields, with its first field's text
    /// at that moment.
    keys: Vec<(u32, String)>,
    before_commands: Vec<(u32, String)>,
    /// The first field's text when a close was asked for.
    closed_with: Option<String>,
    touches: Vec<super::Touch>,
    pens: Vec<super::TabletToolEventKind>,
    failures: Vec<String>,
}
impl Application for Long {
    type Fields<'a> = FieldSlot<'a>;
    fn fields(&mut self, window: WindowId) -> FieldSlot<'_> {
        let index = self.active[usize::from(window != self.first)];
        FieldSlot::some(&mut self.fields[index], &self.text, FIELD, 20.0)
    }
    fn paint(&mut self, window: WindowId, frame: &mut Frame<'_>) {
        let index = self.active[usize::from(window != self.first)];
        field_input::paint_line(
            &mut frame.canvas(),
            &self.text,
            &self.fields[index],
            FIELD,
            20.0,
            true,
            0xffffffff,
            0xff445566,
            0xffffffff,
        );
    }
    fn key_before_commands(&mut self, _: &mut Desk<Self>, _: WindowId, key: &Key<'_>) -> bool {
        self.before_commands
            .push((key.event.keysym.raw(), self.fields[0].text().to_owned()));
        false
    }
    fn key(&mut self, _: &mut Desk<Self>, _: WindowId, key: &Key<'_>) -> bool {
        self.keys
            .push((key.event.keysym.raw(), self.fields[0].text().to_owned()));
        false
    }
    fn touch(&mut self, _: &mut Desk<Self>, _: WindowId, event: super::Touch) -> bool {
        self.touches.push(event);
        true
    }
    fn tablet_tool(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        event: super::TabletToolEvent,
    ) -> bool {
        self.pens.push(event.kind);
        true
    }
    fn field_layout_failed(&mut self, _: &mut Desk<Self>, _: WindowId) {
        self.failures.push(self.fields[0].text().to_owned());
    }
    fn close_requested(&mut self, desk: &mut Desk<Self>, window: WindowId) {
        self.closed_with = Some(self.fields[0].text().to_owned());
        desk.close(window);
    }
}

fn line() -> String {
    "word ".repeat(1_400)
}

fn open(fields: Vec<Field>, second: bool) -> TestWindow<Long> {
    open_with(
        "fence-probe",
        Window::new("Long", 400, 120),
        move |desk, first| {
            let second = second.then(|| desk.open(Window::new("Other", 400, 120)).unwrap());
            Long {
                first,
                second,
                fields,
                active: [0, 1],
                text: Text::new().unwrap(),
                keys: Vec::new(),
                before_commands: Vec::new(),
                closed_with: None,
                touches: Vec::new(),
                pens: Vec::new(),
                failures: Vec::new(),
            }
        },
    )
}

#[test]
fn typing_a_window_key_and_a_close_wait_behind_a_pending_move_in_order() {
    let _held = Held::new();
    let line = line();
    let start = 3_500;
    let mut field = Field::new(line.as_str());
    field.place_caret(start, false);
    let mut window = open(vec![field], false);
    window.turn();
    let target = window.app().first;

    // The caret move waits for the line; the letter, Enter and the close
    // wait behind it, before the app sees any of them.
    window.key(Keysym::Left).type_text("x").key(Keysym::Return);
    window.ask_to_close();
    assert!(window.is_open(target));
    assert_eq!(window.app().fields[0].text(), line);
    assert!(window.app().keys.is_empty());
    assert_eq!(
        window.app().before_commands,
        [(Keysym::Left.raw(), line.clone())]
    );
    assert!(window.app().closed_with.is_none());

    assert!(field_input::step_layout_for_test());
    window.turn();
    let typed = format!("{}x{}", &line[..start - 1], &line[start - 1..]);
    assert_eq!(
        window.app().keys,
        [(Keysym::Return.raw(), typed.clone())],
        "Enter reached the window after the letter it followed"
    );
    assert_eq!(window.app().closed_with.as_deref(), Some(typed.as_str()));
    assert_eq!(
        window.app().before_commands.last(),
        Some(&(Keysym::Return.raw(), typed))
    );
    assert!(!window.is_open(target));
    assert_eq!(
        window.app().fields[0].inline_shapes_for_test(),
        0,
        "nothing was laid out whole on the window's thread"
    );
}

#[test]
fn letters_held_behind_a_move_follow_a_field_the_app_switched_to() {
    let _held = Held::new();
    let line = line();
    let mut field = Field::new(line.as_str());
    field.place_caret(2_000, false);
    let mut window = open(vec![field, Field::new("short"), Field::new("other")], false);
    window.turn();

    window.key(Keysym::Left).type_text("yz");
    assert_eq!(window.app().fields[1].text(), "short");
    window.app_mut().active[0] = 1;
    assert!(field_input::step_layout_for_test());
    window.turn();
    assert_eq!(
        window.app().fields[0].text(),
        line,
        "the move's field is left"
    );
    assert_eq!(
        window.app().fields[1].text(),
        "shortyz",
        "the letters typed after it are not lost"
    );
    assert_eq!(
        window.app().keys.first().map(|(key, _)| *key),
        Some(Keysym::Left.raw()),
        "the move its field never took is the window's"
    );
    assert_eq!(window.app().fields[0].inline_shapes_for_test(), 0);
}

#[test]
fn another_window_types_at_once_while_one_window_waits() {
    let _held = Held::new();
    let line = line();
    let mut field = Field::new(line.as_str());
    field.place_caret(2_000, false);
    let mut window = open(vec![field, Field::new("free")], true);
    window.turn();
    window.key(Keysym::Left).type_text("a");
    assert_eq!(window.app().fields[0].text(), line);

    let other = window.app().second.unwrap();
    window.point_into(other).resize(400, 120).focus(true);
    window.type_text("b");
    assert_eq!(window.app().fields[1].text(), "freeb", "not held");
    assert_eq!(window.app().fields[0].text(), line, "still waiting");

    assert!(field_input::step_layout_for_test());
    window.turn();
    assert_eq!(
        window.app().fields[0].text(),
        format!("{}a{}", &line[..1_999], &line[1_999..])
    );
    assert_eq!(window.app().fields[1].text(), "freeb");
}

#[test]
fn replay_stops_again_when_a_later_move_needs_the_edited_line() {
    let _held = Held::new();
    let line = line();
    let start = 3500;
    let mut field = Field::new(line.as_str());
    field.place_caret(start, false);
    let mut window = open(vec![field], false);
    window
        .key(Keysym::Left)
        .type_text("x")
        .key(Keysym::Left)
        .type_text("y")
        .key(Keysym::Return)
        .ask_to_close();
    assert!(field_input::step_layout_for_test());
    window.turn();
    let once = format!("{}x{}", &line[..start - 1], &line[start - 1..]);
    assert_eq!(window.app().fields[0].text(), once);
    assert!(window.app().closed_with.is_none());
    assert!(window.app().keys.is_empty());
    assert!(field_input::step_layout_for_test());
    window.turn();
    let twice = format!("{}yx{}", &line[..start - 1], &line[start - 1..]);
    assert_eq!(window.app().closed_with.as_deref(), Some(twice.as_str()));
    assert_eq!(window.app().keys, [(Keysym::Return.raw(), twice)]);
    assert_eq!(window.app().fields[0].inline_shapes_for_test(), 0);
}

#[test]
fn raw_touch_and_tablet_callbacks_wait_before_app_hooks() {
    let _held = Held::new();
    let mut field = Field::new(line());
    field.place_caret(2000, false);
    let mut window = open(vec![field], false);
    window.key(Keysym::Left);
    let down = super::Touch::Down {
        id: 4,
        serial: 7,
        time: 1,
        position: (40.0, 20.0),
    };
    let motion = super::Touch::Motion {
        id: 4,
        time: 2,
        position: (60.0, 20.0),
    };
    window.touch(down).touch(motion).touch(super::Touch::Frame);
    window.tablet_tool(super::TabletToolEvent {
        tool: super::TabletToolId(9),
        tool_type: super::TabletToolType::Pen,
        capabilities: Default::default(),
        hardware_serial: None,
        hardware_id: None,
        time: 3,
        changed: Default::default(),
        kind: super::TabletToolEventKind::ProximityIn { serial: 8 },
        sample: super::TabletToolSample {
            position: Some((40.0, 20.0)),
            proximity: true,
            ..Default::default()
        },
    });
    assert!(window.app().touches.is_empty());
    assert!(window.app().pens.is_empty());
    assert!(field_input::step_layout_for_test());
    window.turn();
    assert_eq!(window.app().touches, [down, motion, super::Touch::Frame]);
    assert_eq!(
        window.app().pens,
        [super::TabletToolEventKind::ProximityIn { serial: 8 }]
    );
    assert_eq!(window.app().fields[0].inline_shapes_for_test(), 0);
}

#[test]
fn rich_tablet_cleanup_does_not_wait_for_pending_geometry() {
    use super::{
        TabletToolEvent, TabletToolEventKind, TabletToolId, TabletToolSample, TabletToolType,
    };

    for close in [false, true] {
        let _held = Held::new();
        let mut field = Field::new(line());
        field.place_caret(2_000, false);
        let mut window = open(vec![field, Field::new("other")], true);
        let first = window.window();
        let other = window.app().second.unwrap();
        let mut event = TabletToolEvent {
            tool: TabletToolId(9),
            tool_type: TabletToolType::Pen,
            capabilities: Default::default(),
            hardware_serial: None,
            hardware_id: None,
            time: 3,
            changed: Default::default(),
            kind: TabletToolEventKind::ProximityIn { serial: 8 },
            sample: TabletToolSample {
                position: Some((40.0, 20.0)),
                proximity: true,
                ..Default::default()
            },
        };
        window.tablet_tool(event);
        event.kind = TabletToolEventKind::Down { serial: 9 };
        event.sample.down = true;
        window.tablet_tool(event);
        assert!(
            window.desk().tablet_tool_owns_input(event.tool),
            "close={close}"
        );

        window.key(Keysym::Left);
        assert!(window.desk().input.holding(), "close={close}");
        event.kind = TabletToolEventKind::Motion;
        window.tablet_tool(event);
        assert_eq!(
            window.app().pens.len(),
            2,
            "raw motion waits, close={close}"
        );

        // Focus loss and destruction cancel a live stroke immediately,
        // before the pending line is prepared or raw motion is replayed.
        if close {
            window.with(|_, desk| desk.close(first));
            assert!(!window.is_open(first));
            assert!(window.is_open(other));
        } else {
            window.focus(false);
        }
        let cancelled = [
            TabletToolEventKind::ProximityIn { serial: 8 },
            TabletToolEventKind::Down { serial: 9 },
            TabletToolEventKind::Cancel,
        ];
        assert_eq!(window.app().pens, cancelled, "close={close}");
        assert!(
            !window.desk().tablet_tool_owns_input(event.tool),
            "close={close}"
        );
        assert!(!window.desk().pointer_input_occupied(), "close={close}");
        assert_eq!(
            window.app().fields[0].inline_shapes_for_test(),
            0,
            "close={close}"
        );

        while field_input::step_layout_for_test() {}
        window.turn();
        assert_eq!(
            window.app().pens,
            cancelled,
            "no stale or duplicate callback, close={close}"
        );
        assert!(!window.desk().pointer_input_occupied(), "close={close}");
        assert_eq!(
            window.app().fields[0].inline_shapes_for_test(),
            0,
            "close={close}"
        );
    }
}

#[test]
fn failed_move_is_reported_and_consumed_before_held_typing_and_close() {
    let _held = Held::new();
    let line = line();
    let start = 3500;
    let mut field = Field::new(line.as_str());
    field.place_caret(start, false);
    let mut window = open(vec![field], false);
    let target = window.window();
    window
        .key(Keysym::Left)
        .type_text("x")
        .key(Keysym::Return)
        .ask_to_close();
    assert!(window.is_open(target));
    assert_eq!(window.app().fields[0].text(), line);
    field_input::fail_layout_for_test();
    assert!(field_input::step_layout_for_test());
    window.turn();
    let typed = format!("{}x{}", &line[..start], &line[start..]);
    assert_eq!(
        window.app().failures,
        [line],
        "failure is reported before later typing"
    );
    assert_eq!(
        window.app().keys,
        [(Keysym::Return.raw(), typed.clone())],
        "the failed move cannot become a host command"
    );
    assert_eq!(window.app().closed_with.as_deref(), Some(typed.as_str()));
    assert!(!window.is_open(target));
    assert_eq!(window.app().fields[0].inline_shapes_for_test(), 0);
}

#[test]
fn losing_the_background_shaper_releases_held_typing_and_close_without_a_host_move() {
    struct MissingGlyph;
    impl crate::text::Fallback for MissingGlyph {
        fn glyph(&self, _: char, _: f32) -> Option<crate::text::Glyph> {
            None
        }
    }
    let _held = Held::new();
    let line = line();
    let start = 3500;
    let mut field = Field::new(line.as_str());
    field.place_caret(start, false);
    let mut window = open(vec![field], false);
    let target = window.window();
    window
        .key(Keysym::Left)
        .type_text("x")
        .key(Keysym::Return)
        .ask_to_close();
    assert!(window.is_open(target));
    assert_eq!(window.app().fields[0].text(), line);

    // A metrics change supersedes the pending worker with a provider that
    // cannot prepare the whole line off the window thread.
    let app = window.app_mut();
    app.text = std::mem::replace(&mut app.text, Text::new().unwrap()).with_fallback(MissingGlyph);
    window.turn();
    let typed = format!("{}x{}", &line[..start], &line[start..]);
    assert_eq!(
        window.app().failures.first(),
        Some(&line),
        "failure is reported before the held letter"
    );
    assert_eq!(
        window.app().keys,
        [(Keysym::Return.raw(), typed.clone())],
        "the impossible Left is consumed, never reinterpreted"
    );
    assert_eq!(window.app().closed_with.as_deref(), Some(typed.as_str()));
    assert!(!window.is_open(target));
    assert_eq!(window.app().fields[0].inline_shapes_for_test(), 0);
    assert!(
        !field_input::step_layout_for_test(),
        "the obsolete request was retired"
    );
}

#[test]
fn self_routed_admission_to_a_field_left_before_poll_releases_the_window_fence() {
    struct Early {
        fields: [Field; 2],
        active: usize,
        admit_other: bool,
        text: Text,
        keys: Vec<(u32, String)>,
        closed_with: Option<String>,
    }
    impl Application for Early {
        const ROUTES_ITS_OWN_FIELDS: bool = true;
        type Fields<'a> = FieldSlot<'a>;
        fn fields(&mut self, _: WindowId) -> FieldSlot<'_> {
            FieldSlot::some(&mut self.fields[self.active], &self.text, FIELD, 20.0)
        }
        fn paint(&mut self, _: WindowId, _: &mut Frame<'_>) {}
        fn poll(&mut self, desk: &mut Desk<Self>, now: std::time::Instant) {
            let mut slot = FieldSlot::some(&mut self.fields[self.active], &self.text, FIELD, 20.0);
            desk.fields().poll(&mut slot, now);
        }
        fn key(&mut self, desk: &mut Desk<Self>, _: WindowId, key: &Key<'_>) -> bool {
            // The host activates B for this key, then returns to A before
            // the first poll that could adopt B. A was already remembered.
            let switch = std::mem::take(&mut self.admit_other);
            if switch {
                self.active = 1;
            }
            let mut slot = FieldSlot::some(&mut self.fields[self.active], &self.text, FIELD, 20.0);
            let handled =
                desk.fields()
                    .key(&mut slot, key.command_keysym(), key.utf8(), key.modifiers);
            if switch {
                self.active = 0;
            }
            if !handled {
                self.keys
                    .push((key.event.keysym.raw(), self.fields[0].text().to_owned()));
            }
            handled
        }
        fn close_requested(&mut self, desk: &mut Desk<Self>, window: WindowId) {
            self.closed_with = Some(self.fields[0].text().to_owned());
            desk.close(window);
        }
    }
    let _held = Held::new();
    let source = line();
    let mut window = open_app(
        "fence-probe",
        Window::new("Self routed", 400, 120),
        Early {
            fields: [Field::new("before"), Field::new(source.as_str())],
            active: 0,
            admit_other: true,
            text: Text::new().unwrap(),
            keys: Vec::new(),
            closed_with: None,
        },
    );
    window.turn();
    let target = window.window();
    window.key(Keysym::Left);
    assert!(
        !window.desk().input.holding(),
        "the switched-away admission was retired"
    );
    assert_eq!(
        window.app().keys,
        [(Keysym::Left.raw(), "before".to_owned())]
    );
    window.type_text("x").key(Keysym::Return).ask_to_close();
    assert_eq!(
        window.app().keys,
        [
            (Keysym::Left.raw(), "before".to_owned()),
            (Keysym::Return.raw(), "beforex".to_owned()),
        ]
    );
    assert_eq!(window.app().closed_with.as_deref(), Some("beforex"));
    assert!(!window.is_open(target));
    assert_eq!(window.app().fields[1].text(), source);
    assert_eq!(window.app().fields[1].inline_shapes_for_test(), 0);
}
