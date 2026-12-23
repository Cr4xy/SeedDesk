use super::super::bluez::pairing::{Code, Kind};
use super::*;
#[allow(unused_imports)]
use crate::pages::bluetooth::model::{
    DevicePresentation as _, KindPresentation as _, SnapshotPresentation as _,
    StatePresentation as _,
};
use seeddesk_app_widgets::{
    field::Field,
    field_input::{Host, View},
};
use seeddesk_app_window::shell::{
    test::{TestWindow, CTRL},
    Application, Desk, Frame, Key as WindowKey, PointerEvent, Window, WindowId,
};
use smithay_client_toolkit::seat::{
    keyboard::Keysym,
    pointer::{PointerEventKind, BTN_LEFT},
};

fn labels() -> Labels {
    Labels {
        title: "Pair with Test keyboard".into(),
        device: "11:22:33:44:55:66".into(),
        instruction: "Enter this code on the other device.".into(),
        progress: "3 of 6 keys entered".into(),
        field: "Pairing code".into(),
        code: "Pairing code".into(),
        invalid: "Check the code.".into(),
        cancel: "Cancel".into(),
        reject: "Does not match".into(),
        accept: "Numbers match".into(),
        accept_room: "Numbers match".into(),
    }
}
struct Harness {
    panel: Panel,
    text: Text,
    effects: Vec<Effect>,
    pairing_visible: bool,
}
impl Harness {
    fn effect(&mut self, effect: Option<Effect>) {
        self.effects.extend(effect);
    }
}
impl Host for Harness {
    fn text_field(&self) -> Option<View<'_>> {
        self.panel.field_view(&self.text)
    }
    fn text_field_mut(&mut self) -> Option<&mut Field> {
        (self.panel.form.needs_input() && self.panel.form.focus == Focus::Field)
            .then_some(&mut self.panel.form.field)
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        self.panel.field_at(&self.text, x, y)
    }
    fn insert_field_text(&mut self, text: &str) -> bool {
        self.panel.form.insert(text)
    }
    fn text_field_changed(&mut self) {
        self.panel.form.edited();
    }
}
impl Application for Harness {
    type Fields<'a> = &'a mut Self;
    fn fields(&mut self, _: WindowId) -> Self::Fields<'_> {
        self
    }
    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        let mut canvas = frame.canvas();
        canvas.clear(theme::role_background());
        if self.pairing_visible {
            self.panel.paint(&mut canvas, &self.text);
        }
    }
    fn resized(&mut self, _: &mut Desk<Self>, _: WindowId, width: i32, height: i32) {
        self.panel.resized(Rect::new(0, 0, width, height));
    }
    fn scale_changed(&mut self, _: &mut Desk<Self>, _: WindowId, scale: i32) {
        self.text.set_scale(scale);
    }
    fn keyboard_focus(&mut self, _: &mut Desk<Self>, _: WindowId, focused: bool) -> bool {
        if !focused {
            self.panel.revoke();
            self.effects.push(Effect::Cancel);
        }
        true
    }
    fn key_before_commands(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        key: &WindowKey<'_>,
    ) -> bool {
        self.panel.key_before_commands(&self.text, key)
    }
    fn key(&mut self, _: &mut Desk<Self>, _: WindowId, key: &WindowKey<'_>) -> bool {
        if !self.pairing_visible {
            self.pairing_visible = true;
            return true;
        }
        if let Some((key, _)) = key.pressed() {
            let effect = self.panel.key(&self.text, key, false);
            self.effect(effect);
        }
        true
    }
    fn pointer_before_fields(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        event: &PointerEvent,
    ) -> bool {
        self.panel.motion(event.position.0, event.position.1);
        false
    }
    fn pointer(&mut self, _: &mut Desk<Self>, _: WindowId, event: &PointerEvent) -> bool {
        match event.kind {
            PointerEventKind::Press {
                button: BTN_LEFT, ..
            } => self.panel.press(&self.text),
            PointerEventKind::Release {
                button: BTN_LEFT, ..
            } => {
                let effect = self.panel.release(&self.text);
                self.effect(effect);
            }
            PointerEventKind::Leave { .. } => self.panel.leave(),
            _ => {}
        }
        true
    }
}
fn prompt(serial: u32, kind: Kind) -> Prompt {
    Prompt {
        id: RequestId {
            operation: 1,
            serial,
        },
        kind,
    }
}

fn window(kind: Option<Kind>) -> TestWindow<Harness> {
    TestWindow::open(
        seeddesk_app_ui::stall::SeedDeskComponent::Application(
            seeddesk_app_ui::stall::ApplicationId::declared("settings"),
        ),
        Window::new("Pairing fixture", 800, 680),
        |_, _| {
            let pairing_visible = kind.is_some();
            let mut panel = Panel::new(1, Rect::new(0, 0, 800, 680), labels());
            panel.update(kind.map(|kind| prompt(10, kind)));
            Harness {
                panel,
                text: Text::new().unwrap(),
                effects: vec![],
                pairing_visible,
            }
        },
    )
}
#[test]
fn the_real_field_routing_masks_input_rejects_bad_pastes_and_submits_a_typed_passkey() {
    let mut window = window(Some(Kind::Passkey));
    window.type_text("000042");
    assert_eq!(window.app().panel.form.field.text(), "000042");
    window.chord(CTRL, Keysym::a).chord(CTRL, Keysym::c);
    assert!(window.copied_text().is_none());
    window
        .put_text_on_clipboard("1234567")
        .chord(CTRL, Keysym::v)
        .settle_transfers();
    assert_eq!(window.app().panel.form.field.text(), "000042");
    assert!(window.app().panel.form.invalid_edit);
    assert!(window.app().effects.is_empty());
    window.type_text("000009");
    window.key(Keysym::Return);
    assert_eq!(
        window.app().effects,
        [Effect::Answer(
            RequestId {
                operation: 1,
                serial: 10
            },
            Answer::Input(Code::entered_passkey("000009").unwrap())
        )]
    );
    assert!(window.app().panel.form.field.is_empty());
}
#[test]
fn a_displayed_code_is_painted_but_is_no_text_to_copy() {
    use seeddesk_app_drawing::shown_text;
    use seeddesk_settings_ui::test_support::Frame;
    let text = Text::new().unwrap();
    let code = || Code::number(40_917).unwrap();
    let painted = |kind: Kind| {
        let mut panel = Panel::new(1, Rect::new(0, 0, 800, 680), labels());
        panel.update(Some(prompt(10, kind)));
        shown_text::recording(Vec::new(), (1, (800, 680)), || {
            Frame::render(800, 680, 1, |canvas| panel.paint(canvas, &text))
        })
    };
    let blank = Panel::new(1, Rect::new(0, 0, 800, 680), labels()).field_area(&text);
    for kind in [
        Kind::Compare(code()),
        Kind::DisplayPin(code()),
        Kind::DisplayPasskey {
            code: code(),
            entered: 3,
        },
    ] {
        let (frame, shown) = painted(kind);
        assert!(frame.holds(blank, theme::role_text_strong()));
        let lines: Vec<_> = shown.lines().iter().map(|l| l.text.to_string()).collect();
        assert!(lines.iter().any(|line| line == "Pairing code"), "{lines:?}");
        assert!(
            lines.iter().all(|line| !line.contains("40917")),
            "{lines:?}"
        );
    }
}
#[test]
fn holding_enter_before_a_comparison_arrives_cannot_confirm_it() {
    let mut window = window(None);
    window.key_down(Keysym::Return);
    window.with(|app, _| {
        app.effects.clear();
        app.panel
            .update(Some(prompt(11, Kind::Compare(Code::number(42).unwrap()))));
    });
    window.advance(std::time::Duration::from_secs(2));
    assert!(window.app().effects.is_empty());
    window
        .key_up(Keysym::Return)
        .key(Keysym::Tab)
        .key(Keysym::Tab)
        .key(Keysym::Return);
    assert_eq!(
        window.app().effects,
        [Effect::Answer(
            RequestId {
                operation: 1,
                serial: 11
            },
            Answer::Confirm
        )]
    );
}
#[test]
fn a_held_press_cannot_answer_a_replacement_request_and_progress_keeps_buttons_still() {
    let mut window = window(Some(Kind::Compare(Code::number(42).unwrap())));
    let placed = window.app().panel.layout(&window.app().text);
    let (x, y) = seeddesk_settings_ui::test_support::rect_centre(placed.buttons[2]);
    window.move_to(x, y).press(BTN_LEFT);
    window.with(|app, _| {
        app.panel
            .update(Some(prompt(11, Kind::Compare(Code::number(43).unwrap()))));
    });
    window.release(BTN_LEFT);
    assert!(window.app().effects.is_empty());
    window.with(|app, _| {
        app.panel.update(Some(prompt(
            12,
            Kind::DisplayPasskey {
                code: Code::number(43).unwrap(),
                entered: 1,
            },
        )));
    });
    let before = window.app().panel.layout(&window.app().text).buttons;
    window.with(|app, _| {
        app.panel.update(Some(prompt(
            12,
            Kind::DisplayPasskey {
                code: Code::number(43).unwrap(),
                entered: 4,
            },
        )));
    });
    assert_eq!(
        window.app().panel.layout(&window.app().text).buttons,
        before
    );
}
#[test]
fn focus_loss_erases_input_and_prevents_delayed_pastes_and_answers() {
    let mut window = window(Some(Kind::Pin));
    window.type_text("private-canary");
    window
        .put_text_on_clipboard("later-code")
        .chord(CTRL, Keysym::v)
        .focus(false)
        .settle_transfers();
    assert!(window.app().panel.form.field.is_empty());
    assert!(window.app().panel.form.revoked);
    assert!(window
        .app()
        .effects
        .iter()
        .all(|effect| *effect == Effect::Cancel));
}
#[test]
fn layout_changes_and_wording_refresh_preserve_a_draft_but_cancel_held_presses() {
    let mut window = window(Some(Kind::Pin));
    window.type_text("00Ab");
    window.with(|app, _| {
        let mut labels = labels();
        labels.title = "Mit Testtastatur koppeln".into();
        labels.cancel = "Abbrechen".into();
        app.panel.relabel(labels);
    });
    window.resize(700, 600);
    assert_eq!(window.app().panel.form.field.text(), "00Ab");
    assert!(window.app().effects.is_empty());
    assert!(window.app().panel.form.field.inventory_value().is_none());
}
#[test]
fn a_numeric_comparison_cannot_be_accepted_when_its_code_has_no_room() {
    let mut window = window(Some(Kind::Compare(Code::number(42).unwrap())));
    window
        .resize(100, 90)
        .key(Keysym::Tab)
        .key(Keysym::Tab)
        .key(Keysym::Return);
    assert!(window.app().effects.is_empty());
}

#[test]
fn long_device_facts_scroll_in_the_native_dialog_without_changing_the_input() {
    let mut window = window(Some(Kind::Pin));
    window.type_text("00Ab7");
    window.with(|app, _| {
        let mut words = labels();
        words.device = "device fact ".repeat(1000);
        app.panel.relabel(words);
    });
    assert_eq!(
        window.app().panel.layout(&window.app().text).message_first,
        0
    );
    window.key(Keysym::Page_Down);
    assert!(window.app().panel.layout(&window.app().text).message_first > 0);
    assert_eq!(window.app().panel.form.field.text(), "00Ab7");
    assert!(window.app().effects.is_empty());
}
