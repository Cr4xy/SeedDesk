//! Exercise the production Terminal keyboard adapter, with detached tabs.
use super::*;
use crate::test_support::{pane_app, test_window};
use seeddesk_app_window::shell::test::{CTRL, CTRL_SHIFT};

fn window() -> shell::test::TestWindow<Terminal> {
    let mut window = test_window();
    window.with(|terminal, _| {
        let app = &mut terminal.panes[0].app;
        app.tab_mut().unwrap().screen.feed("café".as_bytes());
        app.open_search();
    });
    window.type_text("caf");
    window
}
fn query(window: &shell::test::TestWindow<Terminal>) -> &str {
    pane_app(window).search.bar.query()
}

#[test]
fn composition_reaches_find_once_without_clearing_its_phrase() {
    for commit in [Keysym::Return, Keysym::space, Keysym::KP_Enter] {
        let mut window = window();
        window.chord(CTRL_SHIFT, Keysym::U);
        assert_eq!(query(&window), "caf");
        window.type_text("e9");
        assert_eq!(query(&window), "caf");
        window.key(commit);
        assert_eq!(query(&window), "café");
        assert_eq!(window.app().panes[0].app.search.bar.matches().len(), 1);
        window.chord(CTRL, Keysym::z);
        assert_eq!(query(&window), "caf");
        window.chord(CTRL, Keysym::u);
        assert_eq!(query(&window), "");
    }
}

#[test]
fn composition_edits_cancel_and_invalid_input_preserve_the_query() {
    let mut window = window();
    window
        .chord(CTRL_SHIFT, Keysym::u)
        .type_text("e0")
        .key(Keysym::BackSpace)
        .type_text("9")
        .key(Keysym::Return);
    assert_eq!(query(&window), "café");
    for digits in ["", "d800", "110000", "1234567"] {
        window
            .chord(CTRL_SHIFT, Keysym::u)
            .type_text(digits)
            .key(Keysym::Return);
        assert_eq!(query(&window), "café");
    }
    window
        .chord(CTRL_SHIFT, Keysym::u)
        .type_text("e9")
        .key(Keysym::Escape);
    assert!(window.app().panes[0].app.search.bar.is_open());
    assert_eq!(query(&window), "café");
    window.chord(CTRL_SHIFT, Keysym::u).type_text("x");
    assert_eq!(query(&window), "caféx");
    window
        .chord(CTRL, Keysym::a)
        .chord(CTRL_SHIFT, Keysym::u)
        .type_text("e9")
        .key(Keysym::Return);
    assert_eq!(query(&window), "é");
}

#[test]
fn focus_loss_cancels_composition_before_another_pane_types() {
    let mut window = window();
    window.chord(CTRL_SHIFT, Keysym::u).type_text("e");
    window.focus(false).focus(true).type_text("9");
    assert_eq!(query(&window), "caf9");
    window.chord(CTRL_SHIFT, Keysym::u).type_text("e");
    window.with(|terminal, desk| terminal.keyboard_removed(desk));
    window.type_text("9");
    assert_eq!(query(&window), "caf99");
}

#[test]
fn changing_panes_cancels_the_first_panes_composition() {
    let mut window = window();
    let second = window.with(|terminal, desk| {
        let second = desk.open(new_window()).unwrap();
        let index = terminal.add_pane(second, faces().unwrap());
        terminal.panes[index].app.open_detached_tab();
        terminal.panes[index].app.open_search();
        terminal.panes[index]
            .app
            .search
            .bar
            .field_mut()
            .set("other");
        second
    });
    window.chord(CTRL_SHIFT, Keysym::u).type_text("e");
    window
        .point_into(second)
        .focus(true)
        .key(Keysym::End)
        .type_text("9");
    assert_eq!(window.app().panes[0].app.search.bar.query(), "caf");
    assert_eq!(window.app().panes[1].app.search.bar.query(), "other9");
}

/// One window with two shell-less tabs, each recording what is typed at it,
/// with the first on show and the keys on the terminal.
fn two_tabs() -> shell::test::TestWindow<Terminal> {
    let mut window = test_window();
    window.with(|terminal, _| {
        let app = &mut terminal.panes[0].app;
        app.tab_mut().unwrap().capture_input();
        app.open_detached_tab();
        app.tab_mut().unwrap().capture_input();
        app.select_tab(0);
    });
    window
}
fn typed(window: &shell::test::TestWindow<Terminal>, tab: usize) -> &[u8] {
    pane_app(window).tabs[tab].captured_input()
}
fn click_tab(window: &mut shell::test::TestWindow<Terminal>, tab: usize) {
    let area = layout::compute(pane_app(window)).tabs.slots[tab].visible;
    window.click_in(area);
    assert_eq!(pane_app(window).active, tab);
}

#[test]
fn an_entry_finishes_in_the_tab_it_was_begun_in() {
    let mut window = two_tabs();
    window
        .chord(CTRL_SHIFT, Keysym::u)
        .type_text("e9")
        .key(Keysym::Return);
    assert_eq!(typed(&window, 0), "é".as_bytes());
    assert!(typed(&window, 1).is_empty());
}

#[test]
fn a_pointer_switch_to_another_tab_gives_up_the_unfinished_entry() {
    for commit in [Keysym::Return, Keysym::space, Keysym::KP_Enter] {
        let mut window = two_tabs();
        window.chord(CTRL_SHIFT, Keysym::u).type_text("e");
        click_tab(&mut window, 1);
        window.type_text("9").key(commit);
        assert!(typed(&window, 0).is_empty());
        let other = typed(&window, 1);
        assert!(other.starts_with(b"9"), "{other:?}");
        assert!(!other.windows(2).any(|pair| pair == "é".as_bytes()));
    }
}

#[test]
fn switching_away_and_back_does_not_revive_an_unfinished_entry() {
    let mut window = two_tabs();
    window.chord(CTRL_SHIFT, Keysym::u).type_text("1b");
    click_tab(&mut window, 1);
    click_tab(&mut window, 0);
    window.key(Keysym::Return);
    // The composed scalar would have been ESC; what arrives is the ordinary
    // Enter, typed after the entry was given up.
    assert_eq!(typed(&window, 0), b"\r");
    assert!(typed(&window, 1).is_empty());
}

#[test]
fn reordering_the_strip_around_the_tab_on_show_keeps_the_entry() {
    let mut window = two_tabs();
    window.chord(CTRL_SHIFT, Keysym::u).type_text("e");
    window.with(|terminal, _| {
        let app = &mut terminal.panes[0].app;
        app.tabs.swap(0, 1);
        app.active = 1;
        app.settle_subjects();
    });
    window.type_text("9").key(Keysym::Return);
    assert_eq!(typed(&window, 1), "é".as_bytes());
    assert!(typed(&window, 0).is_empty());
}

#[test]
fn moving_the_keys_into_the_search_field_gives_up_a_terminal_entry() {
    let mut window = two_tabs();
    window.with(|terminal, _| {
        let app = &mut terminal.panes[0].app;
        app.open_search();
        app.search.bar.field_mut().set("caf");
        app.search.bar.give_keys(false);
    });
    window.chord(CTRL_SHIFT, Keysym::u).type_text("e9");
    let query = layout::compute(&window.app().panes[0].app)
        .search
        .unwrap()
        .bar
        .query
        .area;
    window.click_in(query);
    assert!(window.app().panes[0].app.search.bar.has_keys());
    window.key(Keysym::Return);
    assert_eq!(window.app().panes[0].app.search.bar.query(), "caf");
    assert!(typed(&window, 0).is_empty());
}

#[test]
fn closing_the_search_field_gives_up_an_entry_begun_in_it() {
    let mut window = two_tabs();
    window.with(|terminal, _| {
        let app = &mut terminal.panes[0].app;
        app.open_search();
        app.search.bar.field_mut().set("caf");
    });
    window.chord(CTRL_SHIFT, Keysym::u).type_text("1b");
    let close = layout::compute(&window.app().panes[0].app)
        .search
        .unwrap()
        .bar
        .close;
    window.click_in(close);
    assert!(!window.app().panes[0].app.search.bar.is_open());
    window.key(Keysym::Return);
    assert_eq!(typed(&window, 0), b"\r");
}
