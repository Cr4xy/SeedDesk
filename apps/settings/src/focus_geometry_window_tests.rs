//! The magnifier's "Follow keyboard focus" through the real Settings window:
//! the window says where the keys are, from the search field into a page and
//! along its rows, in the window's coordinates.
use super::*;
use seeddesk_control_ui::{Action, Model, Row, View};
use smithay_client_toolkit::seat::keyboard::Keysym;

struct Buttons;

impl Model for Buttons {
    fn view(&self) -> View {
        View {
            title: String::new(),
            rows: (0..3)
                .map(|row| Row::button(format!("row-{row}"), format!("Choice {row}"), true))
                .collect(),
            notice: None,
        }
    }
    fn action(&mut self, _: Action) {}
    fn refresh(&mut self) {}
}

#[test]
fn the_magnifier_follows_the_keys_from_the_search_into_a_page_and_along_it() {
    let mut window = test_support::open_page_window(
        900,
        700,
        PageId::Accessibility,
        Box::new(form::FormPage::new(
            Text::new().unwrap(),
            "Accessibility",
            Box::new(Buttons),
            Box::new(|| {}),
        )),
        true,
    );
    let id = window.window();
    window.focus(false);
    assert_eq!(
        window.app().focus_geometry(id),
        None,
        "a window without the keyboard has no focus to follow"
    );
    window.focus(true);
    let search = window
        .app()
        .focus_geometry(id)
        .expect("the search field has the keys");
    assert_eq!(search.target, "search");
    let area = search.rectangle.expect("the search field is on the screen");
    let search_box = shell::layout::search_box(&window.app().shell);
    assert_eq!(
        (area.x, area.y, area.width, area.height),
        (
            search_box.x,
            search_box.y,
            search_box.width,
            search_box.height
        )
    );

    // Tab hands the keys to the page, which has no row focused yet: there
    // is nothing on it to follow.
    window.key(Keysym::Tab);
    assert_eq!(window.app().focus_geometry(id), None);

    let page = shell::layout::page(&window.app().shell);
    let mut seen = Vec::new();
    for _ in 0..3 {
        window.key(Keysym::Tab);
        let geometry = window
            .app()
            .focus_geometry(id)
            .expect("the page says where its keys are");
        assert!(geometry.valid(), "{geometry:?}");
        assert!(
            geometry.target.starts_with("page-"),
            "the page's own target: {geometry:?}"
        );
        let area = geometry
            .rectangle
            .expect("the focused row is on the screen");
        assert!(
            page.holds(f64::from(area.x), f64::from(area.y))
                && area.x + area.width <= page.right()
                && area.y + area.height <= page.bottom(),
            "{area:?} lies on the page {page:?}, in the window's coordinates"
        );
        seen.push((geometry.target, area.y));
    }
    assert!(
        seen.windows(2)
            .all(|pair| pair[0].0 != pair[1].0 && pair[0].1 < pair[1].1),
        "each Tab moves the focus, and the magnifier with it, down a row: {seen:?}"
    );
}
