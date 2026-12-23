//! A form page in the real Settings window: which keys and wheel turns it takes, and that it rests
//! while another page is shown.
use super::*;
use seeddesk_app_window::shell::test::TestWindow;
use seeddesk_control_ui::{Action, Model, Row, View};
use smithay_client_toolkit::seat::keyboard::{Keysym, Modifiers};
use std::sync::mpsc::{self, Receiver, Sender};

#[derive(Debug, PartialEq, Eq)]
enum Did {
    Read,
    Pressed(String),
    Edited(String),
}

struct Told(Sender<Did>);

impl Model for Told {
    fn view(&self) -> View {
        View {
            title: String::new(),
            rows: vec![
                Row::button("press", "Press", true),
                Row::number("copies", "Copies", 5, (1, 9), ""),
                Row::button("last", "Last", true),
            ],
            notice: None,
        }
    }
    fn action(&mut self, action: Action) {
        let did = match action {
            Action::Activate { id, .. } => Did::Pressed(id),
            Action::Edit { value, .. } => Did::Edited(value),
        };
        let _ = self.0.send(did);
    }
    fn refresh(&mut self) {
        let _ = self.0.send(Did::Read);
    }
    fn refresh_within(&self) -> Option<std::time::Duration> {
        None
    }
}

/// The page's window, what its model did, and a word for every answer the form gave.
struct Open {
    window: TestWindow<Settings>,
    did: Receiver<Did>,
    answered: Receiver<()>,
}

fn open() -> Open {
    let (told, did) = mpsc::channel();
    let (answer, answered) = mpsc::channel();
    let window = test_support::open_page_window(
        900,
        700,
        PageId::Fun,
        Box::new(form::FormPage::new(
            Text::new().unwrap(),
            "Fun",
            Box::new(Told(told)),
            Box::new(move || {
                let _ = answer.send(());
            }),
        )),
        true,
    );
    assert_eq!(did.recv().unwrap(), Did::Read, "as the page opens");
    Open {
        window,
        did,
        answered,
    }
}

fn controls(window: &mut TestWindow<Settings>) -> &mut seeddesk_control_ui::form::App {
    window
        .app_mut()
        .shell
        .page_mut::<form::FormPage>(PageId::Fun)
        .expect("the page is open")
        .controls()
}

impl Open {
    fn focus(&mut self, row: &str) {
        controls(&mut self.window).focus = Some(row.into());
    }

    /// Until the form has the answer to everything sent: no button can be pressed before that.
    fn settle(&mut self) {
        while controls(&mut self.window).save_in_progress() {
            self.answered.recv().expect("the form answers");
            self.window.turn();
        }
    }

    /// What the model was told since the last time. Pressing the last button ends the list, as its
    /// press is told after everything before it.
    fn told(&mut self) -> Vec<Did> {
        self.settle();
        self.focus("last");
        self.window.key(Keysym::Return);
        self.settle();
        let mut told: Vec<_> = self.did.try_iter().collect();
        assert_eq!(told.pop(), Some(Did::Pressed("last".into())));
        told
    }
}

#[test]
fn space_alone_presses_a_button_and_never_a_number() {
    let mut page = open();
    page.window.key(Keysym::Tab);
    page.focus("press");
    page.window.key(Keysym::space);
    assert_eq!(
        page.told(),
        [Did::Pressed("press".into())],
        "space presses as Enter does"
    );
    for held in [
        Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
        Modifiers {
            alt: true,
            ..Modifiers::default()
        },
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
        Modifiers {
            logo: true,
            ..Modifiers::default()
        },
    ] {
        page.focus("press");
        page.window.chord(held, Keysym::space);
        assert_eq!(page.told(), [], "{held:?}");
    }
}

#[test]
fn the_wheel_changes_a_number_only_once_it_has_the_keyboard() {
    let mut page = open();
    page.window.key(Keysym::Tab);
    let place = shell::layout::page(&page.window.app().shell);
    let content = {
        let app = controls(&mut page.window);
        let (index, rect) = app.layout()[1];
        app.number_layout(&app.view.rows[index], rect)
            .expect("the number has a field")
            .content
    };
    let over = (
        f64::from(place.x + content.centre_x()),
        f64::from(place.y + content.centre_y()),
    );
    page.focus("press");
    page.window.move_to(over.0, over.1).wheel(-1, false);
    assert_eq!(page.told(), []);
    page.focus("copies");
    page.window.move_to(over.0, over.1).wheel(-1, false);
    assert_eq!(page.told(), [Did::Edited("6".into())]);
}

#[test]
fn a_page_coming_back_into_view_reads_again_at_once() {
    let mut page = open();
    page.window.app_mut().shell.install_page(
        PageId::Language,
        Box::new(form::FormPage::new(
            Text::new().unwrap(),
            "Language",
            Box::new(seeddesk_settings_ui::test_support::form_helpers::FrozenView(View::default())),
            Box::new(|| {}),
        )),
    );
    for section in ["language", "fun"] {
        page.window.with(|app, desk| {
            app.show(
                desk,
                activation::Show {
                    section: section.into(),
                    device: None,
                },
            )
        });
    }
    assert_eq!(page.window.app().shell.selected, PageId::Fun);
    assert_eq!(page.did.recv().unwrap(), Did::Read);
}
