//! In-memory UI test fixtures without D-Bus or threads; feeds Contents directly into App.
//! Tests needing a real D-Bus service live in crate::pages::keyrings::keyring using
//! crate::pages::keyrings::fake_service.

use seeddesk_app_drawing::text::Text;
use seeddesk_app_services::localtime::TimeZone;
use seeddesk_settings_ui::test_support::{Frame, PLAIN};

use crate::pages::keyrings::app::{App, Focus, Key, Target};
use crate::pages::keyrings::model::{Contents, Item, Keyring};

pub fn app() -> App {
    // A fixed zone rather than the machine's, so a test's times read the same
    // wherever the gate runs.
    App::new(Text::new().expect("the compiled-in font"), TimeZone::utc())
}

/// One open keyring (two items) and one locked keyring; kept in sync with
/// crate::pages::keyrings::fake_service so UI and protocol tests share the same shape.
pub fn contents() -> Contents {
    Contents {
        keyrings: vec![
            Keyring {
                path: "/c/login".to_owned(),
                label: "Login".to_owned(),
                locked: false,
                items: vec![
                    Item {
                        path: "/c/login/1".to_owned(),
                        label: "Mail".to_owned(),
                        attributes: vec![
                            ("service".to_owned(), "mail.example.com".to_owned()),
                            ("username".to_owned(), "seeddesk".to_owned()),
                        ],
                        created: 1_700_000_200,
                        modified: 1_700_000_300,
                    },
                    Item {
                        path: "/c/login/2".to_owned(),
                        label: "Router".to_owned(),
                        attributes: vec![("host".to_owned(), "192.0.2.1".to_owned())],
                        created: 1_700_000_400,
                        modified: 1_700_000_400,
                    },
                ],
                items_read: true,
            },
            Keyring {
                path: "/c/backups".to_owned(),
                label: "Backups".to_owned(),
                locked: true,
                items: Vec::new(),
                items_read: false,
            },
        ],
        default: Some("/c/login".to_owned()),
    }
}

pub fn filled() -> App {
    let mut app = app();
    app.selected_keyring = Some("/c/login".to_owned());
    app.apply(crate::pages::keyrings::keyring::Update::Contents(
        Box::new(contents()),
        false,
    ));
    app.commands.clear();
    app
}

pub fn many_items(count: usize) -> App {
    let mut contents = contents();
    contents.keyrings[0].items = (0..count)
        .map(|at| Item {
            path: format!("/c/login/{at}"),
            label: format!("Item {at}"),
            ..Item::default()
        })
        .collect();
    let mut app = app();
    app.selected_keyring = Some("/c/login".to_owned());
    app.apply(crate::pages::keyrings::keyring::Update::Contents(
        Box::new(contents),
        false,
    ));
    app.commands.clear();
    app
}

pub fn filled_item(index: usize) -> App {
    let mut app = filled();
    app.select_row(crate::pages::keyrings::app::Row::Item(index));
    app
}

pub fn paint_frame(app: &App, scale: i32) -> Frame {
    crate::test_support::keep_rendered(app.width * scale, app.height * scale, scale, |canvas| {
        crate::pages::keyrings::paint::frame(canvas, app);
    })
}

pub fn type_into(app: &mut App, target: Target, text: &str) {
    app.focus = match target {
        Target::Label => Focus::Label,
        Target::AttributeKey(at) => Focus::AttributeKey(at),
        Target::AttributeValue(at) => Focus::AttributeValue(at),
        Target::Secret => Focus::Secret,
        other => panic!("{other:?} is not a box to type into"),
    };
    for character in text.chars() {
        app.key(Key::Character, PLAIN, Some(&character.to_string()));
    }
}
