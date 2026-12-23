use super::*;
use crate::shell::test::{TestWindow, CTRL, CTRL_SHIFT};
use crate::shell::{
    Application, Desk, Frame, Key as WindowKey, Keysym, PointerEvent, PointerEventKind, Window,
    WindowId, BTN_LEFT, BTN_RIGHT,
};
use crate::test_harness::{open_app, SingleField, MONO_10};
use crate::{geom::Rect, icon::Common, keys::Key, text::Text};

const BACKGROUND: u32 = 0xff10_2030;
const MARK: u32 = 0xffff_ffff;
const FIELD: Rect = Rect::new(10, 70, 200, 24);

struct Probe {
    field: SingleField,
    width: i32,
    enabled: bool,
    marked: bool,
    ran: Vec<u32>,
    keys: usize,
    /// The presses, releases and motion the window itself was given.
    pointed: Vec<(&'static str, u32)>,
}

impl Application for Probe {
    type Fields<'a> = &'a mut SingleField;

    fn fields(&mut self, _: WindowId) -> &mut SingleField {
        &mut self.field
    }

    fn resized(&mut self, _: &mut Desk<Self>, _: WindowId, width: i32, _: i32) {
        self.width = width;
    }

    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        let (width, height) = frame.logical();
        let mut canvas = frame.canvas();
        canvas.fill(Rect::new(0, 0, width, height), BACKGROUND);
        if self.marked {
            canvas.fill(Rect::new(10, 110, 20, 20), MARK);
        }
    }

    fn commands(&self, _: WindowId) -> Table<u32> {
        Table::new([
            Command::new(1, "Make mark", Common::New)
                .shortcut(Shortcut::letter('m').ctrl())
                .enabled(self.enabled)
                .toolbar(),
            Command::new(2, "Clear mark", Common::Delete)
                .shortcut(Shortcut::letter('l').ctrl())
                .toolbar(),
            Command::new(3, "Last action", Common::Open).toolbar(),
        ])
    }

    fn command_toolbar(&self, _: WindowId) -> Option<ToolbarArea> {
        Some(ToolbarArea {
            area: Rect::new(10, 10, self.width - 20, 32),
            icons_only: false,
        })
    }

    fn command(&mut self, _: &mut Desk<Self>, window: WindowId, action: u32) -> bool {
        if !self.commands(window).get(action).is_some_and(|c| c.enabled) {
            return false;
        }
        self.ran.push(action);
        match action {
            1 => self.marked = true,
            2 => self.marked = false,
            _ => {}
        }
        true
    }

    fn pointer(&mut self, _: &mut Desk<Self>, _: WindowId, event: &PointerEvent) -> bool {
        match event.kind {
            PointerEventKind::Press { button, .. } => self.pointed.push(("press", button)),
            PointerEventKind::Release { button, .. } => self.pointed.push(("release", button)),
            PointerEventKind::Motion { .. } => self.pointed.push(("motion", 0)),
            _ => {}
        }
        false
    }

    fn key(&mut self, desk: &mut Desk<Self>, window: WindowId, key: &WindowKey<'_>) -> bool {
        self.keys += 1;
        let action = self
            .commands(window)
            .matching(&key.press(), key.keysym())
            .map(|c| c.action);
        action.is_some_and(|action| self.command(desk, window, action))
    }
}

fn probe(width: i32) -> TestWindow<Probe> {
    open_app(
        "command-table-probe",
        Window::new("Commands", width, 360),
        Probe {
            field: SingleField::new(FIELD, 12.0, &MONO_10).focusable(),
            width,
            enabled: true,
            marked: false,
            ran: Vec::new(),
            keys: 0,
            pointed: Vec::new(),
        },
    )
}

#[test]
fn palette_paints_and_types_in_front_of_the_apps_field_then_runs_the_same_command() {
    let mut window = probe(640);
    window.click(15.0, 75.0).type_text("kept");
    let before = window.frame();
    let keys = window.app().keys;
    window.chord(CTRL_SHIFT, Keysym::p).type_text("make mark");
    assert_eq!(window.app().field.text(), "kept");
    assert_eq!(window.app().keys, keys);
    assert_ne!(
        window.frame(),
        before,
        "the shell painted its command palette"
    );
    let inspected = window
        .inspect(40.0, 100.0)
        .expect("the palette row is inspectable");
    assert!(inspected.to_string().contains("Make mark (Ctrl+M)"));
    window.press_key(Key::Enter);
    assert_eq!(window.app().ran, [1]);
    assert_eq!(window.frame().at(15, 115), MARK);
    window.chord(CTRL, Keysym::l);
    assert_eq!(window.app().ran, [1, 2]);
    assert_eq!(window.frame().at(15, 115), BACKGROUND);
}

#[test]
fn palette_rechecks_availability_and_shortcut_help_never_executes_a_command() {
    let mut window = probe(640);
    window.chord(CTRL_SHIFT, Keysym::p).type_text("make mark");
    window.app_mut().enabled = false;
    window.press_key(Key::Enter);
    assert!(window.app().ran.is_empty());
    assert_eq!(
        window.app().keys,
        0,
        "the disabled press stays in the palette"
    );
    window.press_key(Key::Escape);
    window.app_mut().enabled = true;
    window
        .chord(CTRL_SHIFT, Keysym::slash)
        .type_text("make mark");
    window.press_key(Key::Enter);
    assert!(window.app().ran.is_empty());
    window.press_key(Key::Escape).chord(CTRL, Keysym::m);
    assert_eq!(window.app().ran, [1]);
}

#[test]
fn narrow_toolbar_paints_more_and_its_overflow_runs_a_hidden_command() {
    let mut window = probe(200);
    let table = window.app().commands(window.window());
    let area = window.app().command_toolbar(window.window()).unwrap();
    let toolbar = table.toolbar(area.area, &Text::new().unwrap());
    assert_eq!(toolbar.buttons.len(), 1);
    assert_eq!(toolbar.overflow, [2, 3]);
    let more = toolbar.more.unwrap();
    assert!(window.frame().count_other_than(more, BACKGROUND) > 0);
    assert!(window
        .inspect(f64::from(more.centre_x()), f64::from(more.centre_y()))
        .unwrap()
        .to_string()
        .contains("More commands"));
    window
        .click_in(more)
        .press_key(Key::Down)
        .press_key(Key::Enter);
    assert_eq!(window.app().ran, [3]);
}

#[test]
fn idle_toolbar_help_paints_after_its_delay_and_disappears_on_motion() {
    use std::time::Duration;
    let mut window = probe(640);
    let table = window.app().commands(window.window());
    let area = window.app().command_toolbar(window.window()).unwrap();
    let button = table.toolbar(area.area, &Text::new().unwrap()).buttons[0].1;
    window.move_to(f64::from(button.centre_x()), f64::from(button.centre_y()));
    let before = window.frame();
    let painted = window.painted();
    window.advance(crate::tooltip::DELAY - Duration::from_millis(1));
    assert_eq!(window.painted(), painted, "help waits for the hover delay");
    window.advance(Duration::from_millis(1));
    assert!(window.painted() > painted, "an idle window paints the help");
    let shown = window.frame();
    assert_ne!(shown, before, "the help is visible in the new frame");
    let painted = window.painted();
    window.move_to(600.0, 200.0);
    assert!(
        window.painted() > painted,
        "motion paints the help dismissal"
    );
    assert_ne!(window.frame(), shown);
}

#[test]
fn moving_over_the_toolbar_repaints_the_buttons_it_crosses_and_says_nothing() {
    use crate::frames::Damage;
    let mut window = probe(640);
    window.screen_reader();
    let table = window.app().commands(window.window());
    let area = window.app().command_toolbar(window.window()).unwrap();
    let buttons = table.toolbar(area.area, &Text::new().unwrap()).buttons;
    let (first, second) = (buttons[0].1, buttons[1].1);
    window.hover(first);
    let lit = window.frame();
    let (painted, described) = (window.painted(), window.described());
    for x in first.x + 2..first.right() - 2 {
        window.move_to(f64::from(x), f64::from(first.centre_y()));
    }
    assert_eq!(window.painted(), painted, "the same button stays lit");
    window.hover(second);
    assert_eq!(window.painted(), painted + 1);
    assert_eq!(window.repainted(), Damage::Area(first.union(second)));
    assert_ne!(window.frame(), lit, "another button is lit");
    window.move_to(f64::from(second.centre_x()), 200.0);
    assert_eq!(
        window.repainted(),
        Damage::Area(second),
        "off the toolbar it goes out"
    );
    window.hover(first);
    window.leave();
    assert_eq!(window.repainted(), Damage::Area(first));
    assert_eq!(window.described(), described, "nothing new is read out");
    let shown = window.frame();
    assert_eq!(shown, window.repaint(), "and no light is left behind");
}

#[test]
fn a_press_in_the_window_is_the_windows_until_it_is_let_go_over_the_toolbar() {
    for button in [BTN_LEFT, BTN_RIGHT] {
        let mut window = probe(640);
        window.move_to(300.0, 200.0).press(button);
        window.app_mut().pointed.clear();
        window.move_to(15.0, 15.0).release(button);
        assert_eq!(
            window.app().pointed,
            [("motion", 0), ("release", button)],
            "the toolbar takes neither the drag nor its end"
        );
        assert!(window.app().ran.is_empty());
        // With nothing held the toolbar has the pointer again.
        window.app_mut().pointed.clear();
        window.move_to(16.0, 15.0).press(BTN_LEFT).release(BTN_LEFT);
        assert!(window.app().pointed.is_empty());
        assert_eq!(window.app().ran, [1]);
    }
}

#[test]
fn a_press_on_the_toolbar_never_reaches_the_window_under_its_release() {
    let mut window = probe(640);
    window.move_to(15.0, 15.0).press(BTN_LEFT);
    window.move_to(300.0, 200.0).release(BTN_LEFT);
    assert!(window
        .app()
        .pointed
        .iter()
        .all(|(event, _)| *event == "motion"));
    assert!(window.app().ran.is_empty());
}

#[test]
fn a_press_held_in_the_window_is_let_go_there_while_the_palette_is_open() {
    let mut window = probe(640);
    window.move_to(300.0, 200.0).press(BTN_LEFT);
    window.chord(CTRL_SHIFT, Keysym::p);
    window.app_mut().pointed.clear();
    window.release(BTN_LEFT);
    assert_eq!(window.app().pointed, [("release", BTN_LEFT)]);
}

#[test]
fn a_press_whose_release_went_elsewhere_costs_the_palette_no_click() {
    let mut window = probe(640);
    window.move_to(300.0, 200.0).press(BTN_LEFT);
    // Its release never comes, as when a drag between windows takes it.
    window.chord(CTRL_SHIFT, Keysym::p);
    window.app_mut().pointed.clear();
    window.press(BTN_LEFT).release(BTN_LEFT);
    assert!(
        window.app().pointed.is_empty(),
        "the next click is the palette's, release and all"
    );
}

#[test]
fn a_lost_mouse_leaves_nothing_held_over_the_toolbar() {
    let mut window = probe(640);
    window.move_to(300.0, 200.0).press(BTN_LEFT);
    window.remove_pointer();
    window.app_mut().pointed.clear();
    window.move_to(15.0, 15.0).move_to(16.0, 15.0);
    assert!(
        window.app().pointed.is_empty(),
        "the toolbar has the pointer"
    );
}
