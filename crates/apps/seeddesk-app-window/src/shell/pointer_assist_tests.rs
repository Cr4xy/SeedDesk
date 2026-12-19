//! The same owner entry point the v6 wire dispatch calls. No clocks or sleeps.
use super::*;
use crate::shell::{test::TestWindow, Frame, NoFields, Window};
use seeddesk_app_ui::stall::SeedDeskComponent;
use seeddesk_ui::accessibility::pointer::{PointerRectangle, POINTER_DRAG, POINTER_PRIMARY_CLICK};

#[derive(Default)]
struct Owner {
    incarnation: u64,
    revision: u64,
    clicks: usize,
    operations: Vec<PointerOperation>,
    real: Vec<bool>,
    refuse_motion: bool,
    control: PointerControl,
}
impl Application for Owner {
    type Fields<'a> = NoFields;
    fn fields(&mut self, _: WindowId) -> NoFields {
        NoFields
    }
    fn paint(&mut self, _: WindowId, _: &mut Frame<'_>) {}
    fn pointer(&mut self, _: &mut Desk<Self>, _: WindowId, event: &PointerEvent) -> bool {
        match event.kind {
            PointerEventKind::Press { .. } => self.real.push(true),
            PointerEventKind::Release { .. } => self.real.push(false),
            _ => {}
        }
        false
    }
    fn pointer_target(&self, _: WindowId, x: f64, y: f64) -> Option<PointerTarget> {
        let rectangle = PointerRectangle {
            x: 0,
            y: 0,
            width: 160,
            height: 120,
        };
        rectangle.contains(x, y).then(|| PointerTarget {
            identity: format!("control-{}", self.incarnation),
            revision: self.revision,
            rectangle,
            operations: POINTER_DRAG | POINTER_PRIMARY_CLICK,
            control: self.control,
        })
    }
    fn assist_pointer(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        source: Option<&PointerTarget>,
        target: &PointerTarget,
        operation: PointerOperation,
        _: (f64, f64),
    ) -> bool {
        if operation == PointerOperation::Motion && self.refuse_motion {
            return false;
        }
        if operation == PointerOperation::Drop && source.is_none() {
            return false;
        }
        assert!(!target.identity.is_empty());
        self.operations.push(operation);
        if operation == PointerOperation::PrimaryClick {
            self.clicks += 1;
        }
        true
    }
}
fn open() -> TestWindow<Owner> {
    TestWindow::open(
        SeedDeskComponent::from_id("pointer-assist-fixture").unwrap(),
        Window::new("Owner", 160, 120),
        |_, _| Owner {
            incarnation: 1,
            revision: 1,
            ..Owner::default()
        },
    )
}
fn action(
    window: &mut TestWindow<Owner>,
    token: u32,
    incarnation: u64,
    revision: u64,
    operation: PointerOperation,
) -> bool {
    let id = window.window();
    window.shell.assisted_pointer_action(
        id,
        token,
        &format!("control-{incarnation}"),
        revision,
        PointerControl::Ordinary,
        operation,
        (40.0, 40.0),
    )
}
#[test]
fn atomic_owner_rejects_replacement_and_old_observation_without_minting_input() {
    let mut window = open();
    let id = window.window();
    assert!(!action(
        &mut window,
        1,
        1,
        1,
        PointerOperation::PrimaryClick
    ));
    window.shell.observe_pointer_target(id, true, 1);
    window.move_to(40.0, 40.0);
    let pressed = window.shell.desk.pressed;
    assert!(action(&mut window, 1, 1, 1, PointerOperation::PrimaryClick));
    assert_eq!(window.app().clicks, 1);
    assert_eq!(window.shell.desk.pressed, pressed);
    assert!(window.shell.desk.press_serial.is_none());
    window.app_mut().incarnation = 2;
    window.app_mut().revision = 2;
    assert!(!action(
        &mut window,
        1,
        1,
        1,
        PointerOperation::PrimaryClick
    ));
    window.shell.observe_pointer_target(id, true, 2);
    window.move_to(40.0, 40.0);
    assert!(!action(
        &mut window,
        1,
        2,
        2,
        PointerOperation::PrimaryClick
    ));
    assert!(action(&mut window, 2, 2, 2, PointerOperation::PrimaryClick));
    window.shell.observe_pointer_target(id, false, 2);
    assert!(!action(
        &mut window,
        2,
        2,
        2,
        PointerOperation::PrimaryClick
    ));
    assert_eq!(window.app().clicks, 2);
}
#[test]
fn actual_real_press_cancels_assisted_hold_before_input_and_never_fabricates_drop() {
    for contact in [false, true] {
        let mut window = open();
        let id = window.window();
        window.move_to(40.0, 40.0);
        window.shell.observe_pointer_target(id, true, 7);
        window.move_to(40.0, 40.0);
        assert!(action(&mut window, 7, 1, 1, PointerOperation::BeginDrag));
        assert!(action(&mut window, 7, 1, 1, PointerOperation::Motion));
        if contact {
            window.touch(Touch::Down {
                id: 1,
                serial: 21,
                time: 1,
                position: (40.0, 40.0),
            });
        } else {
            window.press(BTN_LEFT);
        }
        assert_eq!(
            window.shell.desk.contact_buttons.contains(&BTN_LEFT),
            contact
        );
        assert_eq!(
            window.shell.desk.pointer_buttons.contains(&BTN_LEFT),
            !contact
        );
        assert_eq!(
            window.app().operations,
            [
                PointerOperation::BeginDrag,
                PointerOperation::Motion,
                PointerOperation::Cancel
            ]
        );
        assert_eq!(window.app().real, [true]);
        let held = window.shell.desk.press_serial;
        assert!(held.is_some());
        assert!(!action(&mut window, 7, 1, 1, PointerOperation::Drop));
        assert!(action(&mut window, 7, 1, 1, PointerOperation::Cancel));
        assert_eq!(
            window.shell.desk.press_serial, held,
            "cancellation cannot steal a real hold"
        );
        if contact {
            window.touch(Touch::Up {
                id: 1,
                serial: 22,
                time: 2,
            });
        } else {
            window.release(BTN_LEFT);
        }
        assert!(window.shell.desk.contact_buttons.is_empty());
        assert!(window.shell.desk.pointer_buttons.is_empty());
        assert!(window.shell.desk.press_serial.is_none());
        assert_eq!(window.app().real, [true, false]);
        assert!(!window.app().operations.contains(&PointerOperation::Drop));
    }
}
#[test]
fn refused_assisted_motion_and_observer_retirement_cancel_once() {
    let mut window = open();
    let id = window.window();
    window.shell.observe_pointer_target(id, true, 3);
    window.move_to(40.0, 40.0);
    assert!(action(&mut window, 3, 1, 1, PointerOperation::BeginDrag));
    window.app_mut().refuse_motion = true;
    assert!(!action(&mut window, 3, 1, 1, PointerOperation::Motion));
    window.shell.observe_pointer_target(id, false, 3);
    assert_eq!(
        window.app().operations,
        [PointerOperation::BeginDrag, PointerOperation::Cancel]
    );
    assert!(window.shell.desk.press_serial.is_none());
}

#[test]
fn owner_confirmation_includes_controller_classification() {
    let mut window = open();
    let id = window.window();
    window.shell.observe_pointer_target(id, true, 4);
    window.app_mut().control = PointerControl::Resume;
    window.move_to(40.0, 40.0);
    assert!(!action(
        &mut window,
        4,
        1,
        1,
        PointerOperation::PrimaryClick
    ));
    assert!(window.shell.assisted_pointer_action(
        id,
        4,
        "control-1",
        1,
        PointerControl::Resume,
        PointerOperation::PrimaryClick,
        (40.0, 40.0)
    ));
    assert_eq!(window.app().clicks, 1);
}
