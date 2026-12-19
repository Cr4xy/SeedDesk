//! Device page activation through the real Settings Application/TestWindow.
use super::*;

#[test]
fn tablet_section_opens_and_removed_keyboard_section_is_ignored() {
    // Retain the real Tablet form while explicitly isolating its
    // preferences and service calls from the running desktop.
    let mut window = crate::test_support::open_page_window(
        900,
        700,
        PageId::Tablet,
        Box::new(crate::form::FormPage::new(
            Text::new().unwrap(),
            crate::page::entry(PageId::Tablet).title,
            Box::new(crate::pages::tablet::adapter::Settings::controlled(|_| {
                Err(
                    seeddesk_app_services::desktop_service::NoAnswer::Unreachable(
                        "isolated tablet window fixture".into(),
                    ),
                )
            })),
            Box::new(|| {}),
        )),
        false,
    );
    window.with(|app, desk| {
        app.show(
            desk,
            activation::Show {
                section: "tablet".into(),
                device: None,
            },
        )
    });
    assert_eq!(window.app_mut().shell.selected, PageId::Tablet);
    window.with(|app, desk| {
        app.show(
            desk,
            activation::Show {
                section: "onscreen-keyboard".into(),
                device: None,
            },
        )
    });
    assert_eq!(window.app_mut().shell.selected, PageId::Tablet);
    assert_eq!(activation::page_of("tablet"), Some(PageId::Tablet));
    assert_eq!(activation::page_of("onscreen-keyboard"), None);
    window.ask_to_close();
    assert!(!window.is_open(window.window()));
}
