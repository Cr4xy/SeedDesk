//! The production Terminal/Shell input path over deterministic protocol events.
use super::*;
use crate::test_support::{pane_app, pane_app_mut, test_window};
use seeddesk_app_window::shell::test::{TestWindow, CTRL, CTRL_SHIFT};
use seeddesk_ui::composition::{Transaction, Update};
fn window() -> TestWindow<Terminal> {
    let mut window = test_window();
    pane_app_mut(&mut window).tab_mut().unwrap().capture_input();
    window
}
fn input(window: &TestWindow<Terminal>) -> &[u8] {
    pane_app(window).tab().unwrap().captured_input()
}
fn screen_text(window: &TestWindow<Terminal>) -> Vec<String> {
    let screen = &pane_app(window).tab().unwrap().screen;
    (0..screen.total_rows())
        .map(|row| screen.line(row).unwrap().text(0, screen.columns))
        .collect()
}
fn preedit(window: &mut TestWindow<Terminal>, text: &str) {
    let serial = window.text_input_serial();
    window
        .text_input_preedit(text, 0, text.len() as i32)
        .text_input_done(serial);
}
fn commit(window: &mut TestWindow<Terminal>, text: &str) {
    let serial = window.text_input_serial();
    window.text_input_commit(text).text_input_done(serial);
}
#[test]
fn cjk_preedit_is_local_and_committed_utf8_reaches_the_pty_once() {
    let mut window = window();
    let before = window.frame();
    let screen = screen_text(&window);
    assert!(window.text_input_context().unwrap().surrounding.is_none());
    assert_eq!(
        window.text_input_context().unwrap().purpose,
        seeddesk_ui::composition::Purpose::Terminal
    );
    preedit(&mut window, "にほん");
    assert!(input(&window).is_empty());
    assert_ne!(window.frame().pixels, before.pixels);
    assert_eq!(screen_text(&window), screen);
    let context = window.text_input_context().unwrap().clone();
    commit(&mut window, "日本e\u{301}👩\u{200d}💻");
    assert_eq!(input(&window), "日本e\u{301}👩\u{200d}💻".as_bytes());
    let duplicate = Transaction {
        target: context.target,
        serial: 1,
        update: Update {
            commit: Some("日本e\u{301}👩\u{200d}💻".into()),
            ..Update::default()
        },
    };
    assert!(!pane_app_mut(&mut window).composition_transaction(&duplicate));
    assert_eq!(input(&window), "日本e\u{301}👩\u{200d}💻".as_bytes());
    assert!(pane_app(&window).terminal_preedit().is_none());
}
#[test]
fn terminal_cannot_delete_screen_output_and_raw_shortcuts_keep_their_bytes() {
    let mut window = window();
    crate::test_support::write(pane_app_mut(&mut window), "東京 café אבג");
    window.turn();
    let serial = window.text_input_serial();
    window
        .text_input_delete(1, 0)
        .text_input_commit("lost")
        .text_input_done(serial);
    assert!(input(&window).is_empty());
    window
        .chord(CTRL, Keysym::c)
        .key(Keysym::Return)
        .key(Keysym::Left);
    assert_eq!(input(&window), b"\x03\r\x1b[D");
    window.chord(CTRL_SHIFT, Keysym::c);
    assert_eq!(input(&window), b"\x03\r\x1b[D");
}
#[test]
fn cancellation_focus_and_tab_changes_never_send_preedit_or_late_commits() {
    for operation in 0..3 {
        let mut window = window();
        preedit(&mut window, "候補");
        let context = window.text_input_context().unwrap().clone();
        match operation {
            0 => {
                window.text_input_leave();
            }
            1 => {
                window.focus(false).focus(true);
            }
            _ => {
                pane_app_mut(&mut window).open_detached_tab();
                window.turn();
            }
        }
        assert!(pane_app(&window).terminal_preedit().is_none());
        let stale = Transaction {
            target: context.target,
            serial: 1,
            update: Update {
                commit: Some("late".into()),
                ..Update::default()
            },
        };
        assert!(!pane_app_mut(&mut window).composition_transaction(&stale));
        assert!(pane_app(&window).tabs[0].captured_input().is_empty());
    }
}
#[test]
fn composition_to_routed_search_uses_shared_field_and_never_sends_terminal_bytes() {
    let mut window = window();
    crate::test_support::write(pane_app_mut(&mut window), "日本 café\r\n日本");
    window.chord(CTRL_SHIFT, Keysym::f);
    preedit(&mut window, "にほん");
    assert!(input(&window).is_empty());
    assert_eq!(pane_app(&window).search.bar.query(), "");
    commit(&mut window, "日本");
    assert_eq!(pane_app(&window).search.bar.query(), "日本");
    assert!(input(&window).is_empty());
    window.chord(CTRL, Keysym::z);
    assert_eq!(pane_app(&window).search.bar.query(), "");
    window.key(Keysym::Escape);
    commit(&mut window, "界");
    assert_eq!(input(&window), "界".as_bytes());
}
#[test]
fn search_candidate_rectangle_is_in_logical_surface_pixels_at_scale_two() {
    let mut window = window();
    window
        .set_scale(2)
        .chord(CTRL_SHIFT, Keysym::f)
        .type_text("界");
    let band = layout::compute(pane_app(&window)).search.unwrap();
    let context = window.text_input_context().unwrap();
    assert!(band.bar.query.text.holds(
        f64::from(context.cursor_rectangle.x),
        f64::from(context.cursor_rectangle.y)
    ));
    assert!(context.cursor_rectangle.height <= band.bar.query.text.height);
}
#[test]
fn terminal_bidi_output_and_wide_cells_keep_their_original_order_under_preedit() {
    let mut window = window();
    crate::test_support::write(pane_app_mut(&mut window), "אבג界X");
    window.turn();
    let before = screen_text(&window);
    preedit(&mut window, "候補");
    commit(&mut window, "漢");
    assert_eq!(screen_text(&window), before);
    let row = pane_app(&window)
        .tab()
        .unwrap()
        .screen
        .visible_line(0)
        .unwrap();
    assert!(row.cell(4).is_wide_tail());
    assert_eq!(row.text(0, 6), "אבג界X");
}

#[test]
fn ordered_terminal_commit_precedes_raw_enter_and_tracks_preedit_cursor() {
    let mut window = window();
    window.set_scale(2);
    let source = window.text_input_context().unwrap().cursor_rectangle;
    let serial = window.text_input_serial();
    window
        .text_input_preedit("候補", 3, 6)
        .text_input_done(serial);
    let app = &window.app().panes[0].app;
    let line = app
        .composition_text
        .layout_line("候補", app.text_size as f32);
    let offset = line
        .caret_x(seeddesk_ui::text_layout::Caret {
            byte: 3,
            affinity: Default::default(),
        })
        .unwrap()
        .round() as i32;
    assert_eq!(
        window.text_input_context().unwrap().cursor_rectangle.x,
        source.x + offset
    );
    let serial = window.text_input_serial();
    window
        .text_input_commit("界")
        .text_input_done_in_dispatch(serial)
        .key(Keysym::Return);
    assert_eq!(input(&window), "界\r".as_bytes());
}

#[test]
fn terminal_geometry_changes_preserve_preedit_and_accept_same_epoch_commit_once() {
    let mut window = window();
    preedit(&mut window, "候補");
    let target = window.text_input_context().unwrap().target;
    window.resize(640, 400).set_scale(2);
    assert_eq!(window.text_input_context().unwrap().target, target);
    assert_eq!(
        window.app().panes[0].app.terminal_preedit().unwrap().text,
        "候補"
    );
    assert!(input(&window).is_empty());
    commit(&mut window, "界");
    assert_eq!(input(&window), "界".as_bytes());
}
