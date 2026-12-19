//! Personal input through the real Settings window and its form worker.
use super::*;
use seeddesk_app_window::shell::{test::TestWindow, PressesAre};
use seeddesk_control_ui::{Action, Model, Row, View};
use seeddesk_ui::app_calls::{Outcome, Request};
use smithay_client_toolkit::seat::{keyboard::Keysym, pointer::BTN_LEFT};
use std::sync::mpsc;

struct Choices(mpsc::Sender<String>);

impl Model for Choices {
    fn view(&self) -> View {
        let mut grant = Row::check("grant", "Follow the pointer", false, true).with_action("first");
        grant.personal = true;
        View {
            rows: vec![
                grant,
                Row::check("withdraw", "React to windows", true, true),
            ],
            ..View::default()
        }
    }

    fn action(&mut self, action: Action) {
        let Action::Activate { id, .. } = action else {
            panic!("expected an activation")
        };
        self.0.send(id).unwrap();
    }

    fn refresh(&mut self) {}
}

struct Form {
    window: TestWindow<Settings>,
    actions: mpsc::Receiver<String>,
    x: f64,
    y: f64,
    withdraw: u32,
}

fn open(origin: PressesAre) -> Form {
    let (send, actions) = mpsc::channel();
    let page = form::FormPage::new(
        Text::new().unwrap(),
        "",
        Box::new(Choices(send)),
        Box::new(|| {}),
    );
    let mut window = crate::test_support::open_page_window(
        900,
        700,
        PageId::AssetRepositories,
        Box::new(page),
        true,
    );
    window.focus(true).key(Keysym::Tab).key(Keysym::Tab);
    assert!(window.declares_host_card());
    let hit = window
        .app()
        .focus_geometry(window.window())
        .unwrap()
        .rectangle
        .unwrap();
    let x = f64::from(hit.x + hit.width / 2);
    let y = f64::from(hit.y + hit.height / 2);
    assert_eq!(
        window.app_mut().permission_form().unwrap().focus.as_deref(),
        Some("grant")
    );
    let description = window
        .app_call(&Request::Describe)
        .unwrap()
        .reply
        .description
        .unwrap();
    assert!(!description
        .commands
        .iter()
        .any(|c| c.name == "Follow the pointer"));
    assert!(!description
        .controls
        .iter()
        .any(|c| c.label == "Follow the pointer"));
    assert!(description
        .controls
        .iter()
        .any(|c| c.label == "React to windows"));
    let withdraw = description
        .commands
        .iter()
        .find(|c| c.name == "React to windows")
        .unwrap()
        .command;
    window.presses_are(origin);
    Form {
        window,
        actions,
        x,
        y,
        withdraw,
    }
}

impl Form {
    fn next(&self) -> String {
        self.actions
            .recv_timeout(Duration::from_secs(30))
            .expect("the form worker receives the action")
    }

    // A real withdrawal fences the worker queue. Any unexpected activation
    // would have reached the same receiver first.
    fn only_withdrawal(mut self) {
        let answer = self
            .window
            .app_call(&Request::Command {
                command: self.withdraw,
            })
            .unwrap();
        assert_eq!(answer.reply.outcome, Outcome::Done);
        assert_eq!(self.next(), "withdraw");
    }
}

#[test]
fn a_personal_grant_needs_the_answer_and_a_matching_release_in_either_order() {
    for answer_first in [true, false] {
        let mut form = open(PressesAre::Unanswered);
        form.window.move_to(form.x, form.y).press(BTN_LEFT);
        if answer_first {
            form.window
                .presses_are(PressesAre::ThePersons)
                .release(BTN_LEFT);
        } else {
            form.window
                .release(BTN_LEFT)
                .presses_are(PressesAre::ThePersons);
        }
        assert_eq!(form.next(), "first");
    }
    let mut form = open(PressesAre::ThePersons);
    form.window
        .move_to(form.x, form.y)
        .press(BTN_LEFT)
        .move_to(1.0, 1.0)
        .release(BTN_LEFT);
    form.only_withdrawal();
}

#[test]
fn personal_keys_can_grant_but_shared_or_unverified_input_can_only_revoke() {
    for key in [Keysym::Return, Keysym::space] {
        let mut form = open(PressesAre::ThePersons);
        form.window.key(key);
        assert_eq!(form.next(), "first");
    }
    for origin in [
        PressesAre::SomebodyElses,
        PressesAre::Unoffered,
        PressesAre::Unanswered,
    ] {
        for keyboard in [true, false] {
            let mut form = open(origin);
            if keyboard {
                form.window.key(Keysym::Return);
            } else {
                form.window.click(form.x, form.y);
            }
            let refusal = match origin {
                PressesAre::SomebodyElses => Some("repository.permissions.personal"),
                PressesAre::Unoffered => Some("repository.permissions.unverified"),
                PressesAre::Unanswered => None,
                PressesAre::ThePersons => unreachable!(),
            };
            let controls = form.window.app_mut().permission_form().unwrap();
            let unchanged = controls.view.clone();
            controls.rebuild_presentation(unchanged, None);
            assert_eq!(controls.notice_text(), refusal.map(service_locale::text));
            assert_eq!(controls.notice_layout().is_some(), refusal.is_some());
            form.only_withdrawal();
        }
    }
}

#[test]
fn an_answer_for_an_earlier_grant_cannot_authorize_a_replacement() {
    let mut form = open(PressesAre::Unanswered);
    form.window.click(form.x, form.y);
    let controls = form.window.app_mut().permission_form().unwrap();
    let mut changed = controls.view.clone();
    changed.rows[0].action_id = Some("another-commit".into());
    controls.rebuild_presentation(changed, None);
    form.window.presses_are(PressesAre::ThePersons);
    form.only_withdrawal();
}

#[test]
fn returning_to_the_same_row_does_not_restore_a_cancelled_press() {
    for pointer in [true, false] {
        let mut form = open(PressesAre::Unanswered);
        if pointer {
            form.window.click(form.x, form.y).focus(false).focus(true);
        } else {
            form.window
                .key(Keysym::Return)
                .key(Keysym::Down)
                .key(Keysym::Up);
        }
        form.window.presses_are(PressesAre::ThePersons);
        assert_eq!(
            form.window
                .app_mut()
                .permission_form()
                .unwrap()
                .focus
                .as_deref(),
            Some("grant")
        );
        form.only_withdrawal();
    }
}

#[test]
fn pointer_assistance_can_withdraw_but_cannot_grant() {
    let mut form = open(PressesAre::ThePersons);
    let id = form.window.window();
    form.window.app_mut().observe_pointer_assistance(id, true);
    assert!(form
        .window
        .app()
        .pointer_target(id, form.x, form.y)
        .is_none());
    form.window.key(Keysym::Down);
    let target = form
        .window
        .app()
        .focus_geometry(form.window.window())
        .unwrap()
        .rectangle
        .unwrap();
    let position = (
        f64::from(target.x + target.width / 2),
        f64::from(target.y + target.height / 2),
    );
    form.window.with(|settings, desk| {
        let withdrawal = settings.pointer_target(id, position.0, position.1).unwrap();
        let click = seeddesk_ui::accessibility::pointer::PointerOperation::PrimaryClick;
        assert!(!settings.assist_pointer(desk, id, None, &withdrawal, click, (form.x, form.y)));
        let current = settings.pointer_target(id, position.0, position.1).unwrap();
        assert!(settings.assist_pointer(desk, id, None, &current, click, position));
    });
    assert_eq!(form.next(), "withdraw");
}
